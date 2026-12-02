// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Statements and declarations.
//!
//! `let` followed by `[`, `{` or a name starts a declaration, any other `let` is a variable. The
//! five `for` heads share their first tokens, so the common part is parsed first, with `in`
//! disabled, and the next token decides.

use crate::ast::{DeclKind, Node, NodeId};
use crate::atom::Atom;
use crate::message::Message;
use crate::token::{Kind, Span};

use super::{Ctx, LabelOn, Parser};

impl Parser<'_> {
    /// The top level of a script, statements and declarations, with a directive prologue.
    pub(super) fn parse_script_body(&mut self) -> crate::ast::NodeList {
        let stmts = self.list_mark();
        self.parse_directives();
        while !self.at(Kind::Eof) {
            let before = self.cur.span().start;
            let stmt = self.parse_statement_list_item();
            self.list.push(stmt);
            self.assert_progress(before);
        }
        self.finish_private_names();
        self.finish_list(stmts)
    }

    /// Guards against a recovery path that consumes nothing.
    ///
    /// Every error path should consume a token, so this turns a would-be endless loop into a bump.
    fn assert_progress(&mut self, before: u32) {
        if self.cur.span().start <= before && !self.at(Kind::Eof) {
            self.bump();
        }
    }

    /// `StatementListItem`, a statement or a declaration.
    pub(super) fn parse_statement_list_item(&mut self) -> NodeId {
        // The declarations starting with a contextual keyword need a token of lookahead, which a
        // match guard cannot do.
        if self.at(Kind::Ident) {
            if self.at_lexical_let() {
                return self.parse_lexical_declaration(DeclKind::Let);
            }
            // `async function` is a declaration, so `if (a) async function f() {}` is refused, not
            // parsed as an expression.
            if self.at_async_function() {
                let id = self.parse_function_declaration(true);
                self.declare_function(id);
                return id;
            }
            // Not at a script's top level, where `using` is a name.
            if !self.ctx.has(Ctx::SCRIPT_TOP) {
                if self.at_using_declaration() {
                    return self.parse_using_declaration(false);
                }
                if self.at_await_using_declaration() {
                    return self.parse_using_declaration(true);
                }
            }
        }
        match self.cur.kind() {
            Kind::Function => {
                let id = self.parse_function_declaration(false);
                self.declare_function(id);
                id
            }
            Kind::Class => self.parse_class_declaration(),
            Kind::Const => self.parse_lexical_declaration(DeclKind::Const),
            // Only at the module's top level. `function f() { export default 1 }` falls through to
            // the expression path, which reports the error.
            Kind::Import if self.ctx.has(Ctx::MODULE_TOP) => self.parse_import_declaration(),
            Kind::Export if self.ctx.has(Ctx::MODULE_TOP) => self.parse_export_declaration(),
            _ => self.parse_statement(),
        }
    }

    /// Whether `let` here starts a declaration instead of naming a variable.
    fn at_lexical_let(&mut self) -> bool {
        if !self.at_contextual(Atom::LET) {
            return false;
        }
        let next = self.peek();
        match next.kind() {
            Kind::LBracket | Kind::LBrace | Kind::Ident => true,
            // `let` cannot be followed by `let` in either reading, so calling it a declaration
            // gives the better error.
            _ => false,
        }
    }

    /// Whether `async function` starts here without a line break between.
    ///
    /// An escaped `async` is the same token and is refused
    /// ([`Parser::parse_function_declaration`]).
    pub(super) fn at_async_function(&mut self) -> bool {
        if !self.at(Kind::Ident) || self.cur_atom() != Atom::ASYNC {
            return false;
        }
        let next = self.peek();
        next.kind() == Kind::Function && !next.newline_before()
    }

    /// Whether `using x = …` starts here.
    ///
    /// The lookahead `let` needs, stricter, since only a plain name may follow on the same line.
    fn at_using_declaration(&mut self) -> bool {
        if self.at_contextual(Atom::USING) {
            let next = self.peek();
            return next.kind() == Kind::Ident && !next.newline_before();
        }
        false
    }

    /// Whether the head is `using of …`, which is no declaration.
    ///
    /// The restriction covers only `for ( LeftHandSideExpression of …)`, so `for (using of of [1])`
    /// iterates.
    fn at_using_of(&mut self) -> bool {
        let worth = self.lexer.put_aside();
        let mark = self.lexer.checkpoint();
        let second = self.lexer.next_token();
        let second_atom = self.lexer.atom();
        let third = self.lexer.next_token();
        self.lexer.reset(mark);
        self.lexer.put_back(worth);
        second.kind() == Kind::Ident && second_atom == Atom::OF && third.kind() != Kind::Eq
    }

    /// Whether `await using x = …` starts here.
    fn at_await_using_declaration(&mut self) -> bool {
        if !self.at_contextual(Atom::AWAIT) || !self.ctx.has(Ctx::AWAIT) {
            return false;
        }
        let mark = self.save();
        self.bump();
        let found = self.at_using_declaration();
        self.restore(mark);
        found
    }

    /// `Statement`.
    pub(super) fn parse_statement(&mut self) -> NodeId {
        if !self.enter() {
            let span = self.cur.span();
            self.bump();
            return self.ast.push(Node::Empty, span);
        }
        let id = self.parse_statement_inner();
        self.leave();
        id
    }

    fn parse_statement_inner(&mut self) -> NodeId {
        match self.cur.kind() {
            Kind::LBrace => self.parse_block(),
            Kind::Semi => {
                let span = self.bump().span();
                self.ast.push(Node::Empty, span)
            }
            Kind::Var => self.parse_lexical_declaration(DeclKind::Var),
            Kind::If => self.parse_if(),
            Kind::Do => self.parse_do_while(),
            Kind::While => self.parse_while(),
            Kind::For => self.parse_for(),
            Kind::Continue | Kind::Break => self.parse_break_or_continue(),
            Kind::Return => self.parse_return(),
            Kind::With => self.parse_with(),
            Kind::Switch => self.parse_switch(),
            Kind::Throw => self.parse_throw(),
            Kind::Try => self.parse_try(),
            Kind::Debugger => {
                let start = self.bump().span().start;
                self.semicolon();
                self.ast
                    .push(Node::Debugger, Span::new(start, self.prev.end))
            }
            // A statement cannot start with any of these, so a declaration where only a statement
            // is allowed is refused.
            Kind::Function => {
                let message = if self.ctx.has(Ctx::STRICT) {
                    Message::StrictFunction
                } else {
                    Message::SloppyFunction
                };
                self.error_here(message);
                self.parse_function_declaration(false)
            }
            Kind::Class => {
                self.unexpected();
                self.parse_class_declaration()
            }
            Kind::Ident => {
                // Annex B allows a plain function declaration as a statement, but not an async one.
                if self.at_async_function() {
                    self.error_here(Message::AsyncFunctionInSingleStatementContext);
                    return self.parse_function_declaration(true);
                }
                // `let [`, `let {` or `let x` on one line is a misplaced lexical declaration, any
                // other `let` a name.
                if self.at_contextual(Atom::LET) && self.at_lexical_declaration_head() {
                    self.error_here(Message::UnexpectedLexicalDeclaration);
                    return self.parse_lexical_declaration(DeclKind::Let);
                }
                self.parse_expression_or_labeled()
            }
            _ => self.parse_expression_statement(),
        }
    }

    /// Whether this `let` starts what reads as a misplaced lexical declaration, a `let` before `[`,
    /// or before `{` or a name on the same line.
    fn at_lexical_declaration_head(&mut self) -> bool {
        let (next, atom) = self.peek_with_atom();
        match next.kind() {
            Kind::LBracket => true,
            Kind::LBrace => !next.newline_before(),
            Kind::Ident => !next.newline_before() && !atom.has_token_of_its_own(),
            _ => false,
        }
    }

    /// A statement starting with a name, an expression, or a label before `:`.
    ///
    /// A name right before `:` is a label. Anything else is parsed as an expression first and the
    /// `:` checked after, as `yield:` is a label where `yield` is a name.
    fn parse_expression_or_labeled(&mut self) -> NodeId {
        if self.at(Kind::Ident) && self.peek().kind() == Kind::Colon {
            let first = self.parse_label_identifier();
            return self.parse_labeled_from(first);
        }
        let start = self.cur.span().start;
        let mark = self.resolver.mark();
        let expr = self.parse_expression();
        if self.at(Kind::Colon)
            && let Some(Node::Ident(label)) = self.ast.get(expr)
            && !self.ast.is_parenthesized(expr)
        {
            // Not a mention after all.
            self.resolver.rewind(mark);
            let span = self.ast.span(expr);
            return self.parse_labeled_from((label, span));
        }
        self.semicolon();
        self.ast
            .push(Node::ExprStatement(expr), Span::new(start, self.prev.end))
    }

    /// The body of an `if`, a loop or a `with`.
    ///
    /// Annex B allows a plain function declaration as an `if` body in sloppy code, nothing else.
    fn parse_nested_statement(&mut self, annex_b_function: bool) -> NodeId {
        if annex_b_function && !self.ctx.has(Ctx::STRICT) && self.at(Kind::Function) {
            let star = self.peek();
            if star.kind() == Kind::Star {
                self.error(star.span(), Message::GeneratorInSingleStatementContext);
            }
            return self.parse_function_declaration(false);
        }
        let id = self.parse_statement();
        if let Some(function) = self.labelled_function(id) {
            let start = self.ast.span(function).start;
            let message = if self.ctx.has(Ctx::STRICT) {
                Message::StrictFunction
            } else {
                Message::SloppyFunction
            };
            self.error(Span::new(start, start + "function".len() as u32), message);
        }
        id
    }

    /// The function declaration a statement is, behind one or more labels.
    fn labelled_function(&self, id: NodeId) -> Option<NodeId> {
        let mut at = id;
        loop {
            match self.ast.get(at) {
                Some(Node::Labeled { body, .. }) => at = body,
                Some(Node::Function(_)) if at != id => return Some(at),
                _ => return None,
            }
        }
    }

    /// `{ … }` as a statement, in a scope of its own.
    pub(super) fn parse_block(&mut self) -> NodeId {
        self.resolver.open_block(crate::scope::ScopeKind::Block);
        let block = self.parse_block_in_scope();
        self.resolver.close();
        block
    }

    /// `{ … }` in the scope already open, as a `catch` block shares its parameter's scope.
    fn parse_block_in_scope(&mut self) -> NodeId {
        let start = self.cur.span().start;
        self.expect(Kind::LBrace);
        let outer = self.ctx;
        self.ctx = self.ctx.without(Ctx::MODULE_TOP).without(Ctx::SCRIPT_TOP);
        let stmts = self.list_mark();
        let tree = self.ast.mark();
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            let before = self.cur.span().start;
            let stmt = self.parse_statement_list_item();
            self.list.push(stmt);
            self.statement_read(tree);
            self.assert_progress(before);
        }
        self.expect(Kind::RBrace);
        self.ctx = outer;
        let list = self.finish_list(stmts);
        self.ast
            .push(Node::Block(list), Span::new(start, self.prev.end))
    }

    /// An expression used as a statement.
    fn parse_expression_statement(&mut self) -> NodeId {
        let start = self.cur.span().start;
        let expr = self.parse_expression();
        self.semicolon();
        self.ast
            .push(Node::ExprStatement(expr), Span::new(start, self.prev.end))
    }

    /// `label: statement`, and every further label before the same statement.
    ///
    /// The chain is one label set passed to the loop, so `continue` may name any of them. The first
    /// label and its `:` are already read ([`Parser::parse_expression_or_labeled`]).
    fn parse_labeled_from(&mut self, first: (Atom, Span)) -> NodeId {
        let mut chain: Vec<(Atom, Span)> = Vec::new();
        // The labels this chain added to the set, without redeclared ones.
        let mut added: Vec<Atom> = Vec::new();
        let mut next = Some(first);
        loop {
            let (label, span) = match next.take() {
                Some(first) => first,
                None => self.parse_label_identifier(),
            };
            self.expect(Kind::Colon);
            if self.label_set.insert(label) {
                added.push(label);
            } else {
                let word = self.word(label);
                self.error_with(span, Message::LabelRedeclaration, &word);
            }
            chain.push((label, span));
            if !(self.at(Kind::Ident) && self.peek().kind() == Kind::Colon) {
                break;
            }
        }
        // The statement the set labels, which is the current token.
        let on = match self.cur.kind() {
            Kind::For | Kind::While | Kind::Do => LabelOn::Loop,
            Kind::LBrace | Kind::Switch | Kind::Try | Kind::If | Kind::With => LabelOn::Breakable,
            _ => LabelOn::Plain,
        };
        for &(label, _) in &chain {
            self.labels.push((label, on));
        }
        // A labeled function declaration is Annex B, allowed in sloppy mode, never in strict mode.
        let body = if self.at(Kind::Function) {
            if self.ctx.has(Ctx::STRICT) {
                self.error_here(Message::StrictFunction);
            }
            // A generator here is an error in every mode, at its `*`.
            let star = self.peek();
            if star.kind() == Kind::Star {
                self.error(star.span(), Message::GeneratorInSingleStatementContext);
            }
            let id = self.parse_function_declaration(false);
            self.declare_function(id);
            id
        } else {
            self.parse_statement()
        };
        for _ in &chain {
            self.labels.pop();
        }
        for label in added {
            self.label_set.remove(&label);
        }
        // Innermost first. The tree keeps one node per label, which a `break label` from the middle
        // of a chain needs.
        let mut node = body;
        for &(label, span) in chain.iter().rev() {
            node = self.ast.push(
                Node::Labeled { label, body: node },
                Span::new(span.start, self.prev.end),
            );
        }
        node
    }

    /// `var`, `let` and `const`.
    pub(super) fn parse_lexical_declaration(&mut self, kind: DeclKind) -> NodeId {
        let start = self.cur.span().start;
        self.bump();
        let id = self.parse_declarator_list(kind, start, Head::Statement);
        self.semicolon();
        id
    }

    /// `using x = a` and `await using x = a`, binding a resource to its block.
    ///
    /// A script's top level is no block, so callers parse one there as an expression.
    fn parse_using_declaration(&mut self, is_await: bool) -> NodeId {
        let start = self.cur.span().start;
        if is_await {
            self.bump();
        }
        self.bump();
        let kind = if is_await {
            DeclKind::AwaitUsing
        } else {
            DeclKind::Using
        };
        let id = self.parse_declarator_list(kind, start, Head::Statement);
        self.semicolon();
        id
    }

    /// The comma-separated part of a declaration, shared with a `for` head.
    ///
    /// Gives up on a strict-reserved name.
    fn parse_declarator_list(&mut self, kind: DeclKind, start: u32, head: Head) -> NodeId {
        let declarations = self.list_mark();
        let mut first = true;
        loop {
            let decl_start = self.cur.span().start;
            let errors = self.lexer.errors.len();
            let binding = self.parse_binding_target();
            // `let let` is banned in every mode, as is a `let` anywhere in a lexical pattern.
            if kind.is_lexical() {
                let mut names = Vec::new();
                self.collect_bound_names(binding, &mut names);
                if let Some(&(_, span)) = names.iter().find(|&&(atom, _)| atom == Atom::LET) {
                    self.error(span, Message::LetInLexicalBinding);
                }
            }
            // A `using` binds only a plain identifier.
            if matches!(kind, DeclKind::Using | DeclKind::AwaitUsing)
                && !matches!(self.ast.node(binding), Node::Ident(_))
            {
                let at = self.ast.span(binding).start;
                self.error_with(
                    Span::new(at, at + 1),
                    Message::DeclarationMissingInitializer,
                    "using",
                );
            }
            let binding_kind = match kind {
                DeclKind::Var => crate::scope::BindingKind::Var,
                DeclKind::Let => crate::scope::BindingKind::Let,
                DeclKind::Const => crate::scope::BindingKind::Const,
                DeclKind::Using | DeclKind::AwaitUsing => crate::scope::BindingKind::Using,
            };
            self.declare_pattern(binding, binding_kind);
            if head == Head::ForAwait && first {
                let name = match self.ast.node(binding) {
                    Node::Ident(atom) => Some(atom),
                    _ => None,
                };
                let refused_name =
                    self.ctx.has(Ctx::STRICT) && matches!(name, Some(Atom::EVAL | Atom::ARGUMENTS));
                let needs_initializer =
                    name.is_none() || !matches!(kind, DeclKind::Var | DeclKind::Let);
                let reads_on =
                    self.at(Kind::Eq) || self.at(Kind::In) || self.at_contextual(Atom::OF);
                // A name a pattern binds twice is refused at the second, without waiting for the
                // scope to close.
                let mut names = Vec::new();
                self.collect_bound_names(binding, &mut names);
                let mut seen = rustc_hash::FxHashSet::default();
                let repeated =
                    kind.is_lexical() && !names.iter().all(|&(atom, _)| seen.insert(atom));
                let went_wrong = self.lexer.errors.len() > errors || repeated;
                if refused_name || (needs_initializer && (went_wrong || !reads_on)) {
                    self.error_with(
                        Span::NOWHERE,
                        Message::ForInOfLoopMultiBindings,
                        "for-await-of",
                    );
                }
            }
            first = false;
            let init = if self.eat(Kind::Eq) {
                self.parse_assignment()
            } else {
                if head == Head::Statement {
                    self.missing_initializer(binding, kind);
                }
                NodeId::NONE
            };
            let span = Span::new(decl_start, self.prev.end);
            let declarator = self
                .ast
                .push(Node::VarDeclarator { id: binding, init }, span);
            self.list.push(declarator);
            if !self.eat(Kind::Comma) {
                break;
            }
        }
        let list = self.finish_list(declarations);
        self.ast.push(
            Node::VarDecl {
                kind,
                declarations: list,
            },
            Span::new(start, self.prev.end),
        )
    }

    /// Reports a declaration missing its initializer.
    ///
    /// A pattern's is named `destructuring`, placed from the binding to the last token read.
    fn missing_initializer(&mut self, binding: NodeId, kind: DeclKind) {
        if self.stopped_before(self.cur.span().start) {
            return;
        }
        let what = if matches!(self.ast.node(binding), Node::Ident(_)) {
            match kind {
                DeclKind::Const => "const",
                DeclKind::Using => "using",
                DeclKind::AwaitUsing => "await using",
                DeclKind::Var | DeclKind::Let => return,
            }
        } else {
            "destructuring"
        };
        self.error_with(
            self.ast.span(binding),
            Message::DeclarationMissingInitializer,
            what,
        );
    }

    fn parse_if(&mut self) -> NodeId {
        let start = self.bump().span().start;
        self.expect(Kind::LParen);
        let test = self.parse_paren_expression();
        let consequent = self.parse_nested_statement(true);
        let alternate = if self.eat(Kind::Else) {
            self.parse_nested_statement(true)
        } else {
            NodeId::NONE
        };
        self.ast.push(
            Node::If {
                test,
                consequent,
                alternate,
            },
            Span::new(start, self.prev.end),
        )
    }

    /// The `( expression )` heading `if`, `while`, `switch` and `with`.
    fn parse_paren_expression(&mut self) -> NodeId {
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let expr = self.parse_expression();
        self.ctx = outer;
        self.expect(Kind::RParen);
        expr
    }

    fn parse_while(&mut self) -> NodeId {
        let start = self.bump().span().start;
        self.expect(Kind::LParen);
        let test = self.parse_paren_expression();
        let body = self.parse_loop_body();
        self.ast
            .push(Node::While { test, body }, Span::new(start, self.prev.end))
    }

    fn parse_do_while(&mut self) -> NodeId {
        let start = self.bump().span().start;
        let body = self.parse_loop_body();
        self.expect(Kind::While);
        self.expect(Kind::LParen);
        let test = self.parse_paren_expression();
        // `do x; while (y) z` is valid, as the semicolon after a `do` is always inserted, the one
        // place the rule is unconditional.
        self.eat(Kind::Semi);
        self.ast.push(
            Node::DoWhile { body, test },
            Span::new(start, self.prev.end),
        )
    }

    /// A loop's body, where `break` and `continue` are allowed.
    fn parse_loop_body(&mut self) -> NodeId {
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ITERATION);
        let body = self.parse_nested_statement(false);
        self.ctx = outer;
        body
    }

    fn parse_for(&mut self) -> NodeId {
        let start = self.bump().span().start;
        let is_await = self.ctx.has(Ctx::AWAIT) && self.eat_contextual(Atom::AWAIT);
        self.expect(Kind::LParen);

        // The head is parsed with `in` off, so an `in` operator cannot swallow the token that makes
        // this a `for…in`.
        let outer = self.ctx;
        self.ctx = self.ctx.without(Ctx::ALLOW_IN);

        if self.at(Kind::Semi) && !is_await {
            self.ctx = outer;
            return self.parse_for_classic(start, NodeId::NONE);
        }

        let decl_kind = if self.at(Kind::Var) {
            Some(DeclKind::Var)
        } else if self.at(Kind::Const) {
            Some(DeclKind::Const)
        } else if self.at_lexical_let() {
            Some(DeclKind::Let)
        } else if self.at_using_declaration() && !self.at_using_of() {
            Some(DeclKind::Using)
        } else if self.at_await_using_declaration() {
            Some(DeclKind::AwaitUsing)
        } else {
            None
        };

        if let Some(kind) = decl_kind {
            let decl_start = self.cur.span().start;
            if kind == DeclKind::AwaitUsing {
                self.bump();
            }
            self.bump();
            // `for (let i …)` gives the loop its own scope, so a closure in the body sees its own
            // turn's `i`.
            let lexical = kind.is_lexical();
            if lexical {
                self.resolver.open_block(crate::scope::ScopeKind::Block);
            }
            let head = if is_await { Head::ForAwait } else { Head::For };
            let init = self.parse_declarator_list(kind, decl_start, head);
            self.ctx = outer;
            // A `for await` only has the `of` form, which it expects whatever follows.
            let in_or_of = (self.at(Kind::In) || self.at_contextual(Atom::OF))
                && !self.stopped_before(self.cur.span().start);
            let id = if is_await || in_or_of {
                // `for (using x of y)` is the only form of `using` in a `for` head. There is no
                // `for…in` form.
                if !is_await
                    && matches!(kind, DeclKind::Using | DeclKind::AwaitUsing)
                    && self.at(Kind::In)
                {
                    self.error_here(Message::InvalidUsingInForInLoop);
                }
                self.check_for_in_of_declaration(init, kind, is_await);
                self.parse_for_in_of(start, init, is_await, lexical)
            } else {
                self.check_for_classic_declaration(init, kind);
                self.parse_for_classic(start, init)
            };
            if lexical {
                self.resolver.close();
            }
            return id;
        }

        // The head of a `for await` is a left-hand side only, and `let` cannot start one. The `of`
        // must follow.
        if is_await {
            if self.at_contextual(Atom::LET) {
                self.error_here(Message::ForOfLet);
            }
            let head = self.cur;
            self.cover_depth += 1;
            let left = self.parse_lhs_expression(true);
            self.cover_depth -= 1;
            self.ctx = outer;
            let target = Span::new(head.span().start, self.prev.end);
            self.reinterpret_as_target(left, target, true);
            return self.parse_for_in_of(start, left, true, false);
        }

        // The head may still be a pattern, as `for ({x = 1} of a)` writes a default, so the cover
        // grammar notes wait for the `of` or `in`.
        let head = self.cur;
        self.cover_depth += 1;
        let left = self.parse_expression();
        self.cover_depth -= 1;
        self.ctx = outer;
        let target = Span::new(head.span().start, self.prev.end);
        if (self.at(Kind::In) || self.at_contextual(Atom::OF))
            && !self.stopped_before(self.cur.span().start)
        {
            // `for (let.x of y)` and `for (async of …)` are refused explicitly.
            if self.at_contextual(Atom::OF) {
                let starts_with_let = head.kind() == Kind::Ident
                    && !head.escaped()
                    && self.lexer.slice(head.span()) == b"let";
                let ends_with_async = self.lexer.slice(self.prev) == b"async";
                if starts_with_let {
                    self.error(head.span(), Message::ForOfLet);
                } else if ends_with_async {
                    self.error(head.span(), Message::ForOfAsync);
                }
            }
            self.reinterpret_as_target(left, target, true);
            return self.parse_for_in_of(start, left, is_await, false);
        }
        self.parse_for_classic(start, left)
    }

    /// `for (a; b; c)` once the head's first part is known.
    fn parse_for_classic(&mut self, start: u32, init: NodeId) -> NodeId {
        self.expect(Kind::Semi);
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let test = if self.at(Kind::Semi) {
            NodeId::NONE
        } else {
            self.parse_expression()
        };
        self.expect(Kind::Semi);
        let update = if self.at(Kind::RParen) {
            NodeId::NONE
        } else {
            self.parse_expression()
        };
        self.ctx = outer;
        self.expect(Kind::RParen);
        let body = self.parse_loop_body();
        self.ast.push(
            Node::For {
                init,
                test,
                update,
                body,
            },
            Span::new(start, self.prev.end),
        )
    }

    /// `for (a in b)` and `for (a of b)`, a lexical head's right side evaluated outside its scope.
    ///
    /// A `for await` expects its `of` (`ExpectContextualKeyword`), and an escaped one is refused.
    fn parse_for_in_of(
        &mut self,
        start: u32,
        left: NodeId,
        is_await: bool,
        lexical: bool,
    ) -> NodeId {
        let of = self.at(Kind::Ident)
            && self.cur_atom() == Atom::OF
            && (is_await || !self.cur.escaped());
        if is_await && !of {
            self.unexpected();
        } else if is_await && self.cur.escaped() {
            self.error_here(Message::InvalidEscapedReservedWord);
        }
        self.bump();
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        // `for (a of b, c)` is an error, since the right side of `of` is a single assignment
        // expression, unlike that of `in`.
        let held = lexical.then(|| self.resolver.mention_outside());
        let right = if of {
            self.parse_assignment()
        } else {
            self.parse_expression()
        };
        if let Some(held) = held {
            self.resolver.mention_here(held);
        }
        self.ctx = outer;
        self.expect(Kind::RParen);
        let body = self.parse_loop_body();
        let span = Span::new(start, self.prev.end);
        self.ast.push(
            Node::ForInOf {
                left,
                right,
                body,
                of,
                is_await,
            },
            span,
        )
    }

    /// Checks that the head of a `for…in` or `for…of` declares one uninitialized name.
    ///
    /// `ParseForEachStatementWithDeclarations`, naming the loop in its messages, with one Annex B
    /// exception.
    fn check_for_in_of_declaration(&mut self, decl: NodeId, kind: DeclKind, is_await: bool) {
        let Node::VarDecl { declarations, .. } = self.ast.node(decl) else {
            return;
        };
        let ids: Vec<NodeId> = self.ast.list(declarations).to_vec();
        let loop_name = match (is_await, self.at(Kind::In)) {
            (true, _) => "for-await-of",
            (false, true) => "for-in",
            (false, false) => "for-of",
        };
        if ids.len() != 1 {
            let span = Span::new(
                self.ast.span(ids[0]).start,
                self.ast.span(ids[ids.len() - 1]).end,
            );
            self.error_with(span, Message::ForInOfLoopMultiBindings, loop_name);
            return;
        }
        let Node::VarDeclarator { id: binding, init } = self.ast.node(ids[0]) else {
            return;
        };
        if init.is_some() {
            // `for (var x = 1 in y)` is Annex B, for sloppy mode, `var`, `in` and a plain name.
            let annex_b = kind == DeclKind::Var
                && !self.ctx.has(Ctx::STRICT)
                && !is_await
                && self.at(Kind::In)
                && matches!(self.ast.node(binding), Node::Ident(_));
            if !annex_b {
                let binding_end = self.ast.span(binding).end;
                let last = self.last_token_before(binding_end);
                let span = Span::new(last, self.ast.span(init).end);
                self.error_with(span, Message::ForInOfLoopInitializer, loop_name);
            }
        }
    }

    /// Where the last token ending at `end` starts, a pattern's closing bracket or a name.
    fn last_token_before(&self, end: u32) -> u32 {
        if let Some(b']' | b'}') = self.lexer.byte_at(end.saturating_sub(1)) {
            end - 1
        } else {
            let mut start = end;
            while start > 0
                && self.lexer.byte_at(start - 1).is_some_and(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\') || b >= 0x80
                })
            {
                start -= 1;
            }
            start
        }
    }

    /// Checks that every declaration of a classic `for` head that needs an initializer has one.
    fn check_for_classic_declaration(&mut self, decl: NodeId, kind: DeclKind) {
        let Node::VarDecl { declarations, .. } = self.ast.node(decl) else {
            return;
        };
        let ids: Vec<NodeId> = self.ast.list(declarations).to_vec();
        for id in ids {
            let Node::VarDeclarator { id: binding, init } = self.ast.node(id) else {
                continue;
            };
            if init.is_none() {
                self.missing_initializer(binding, kind);
            }
        }
    }

    fn parse_break_or_continue(&mut self) -> NodeId {
        let is_break = self.at(Kind::Break);
        let start = self.bump().span().start;
        // A newline after `break` or `continue` ends the statement.
        let label = if !self.cur.newline_before()
            && !matches!(self.cur.kind(), Kind::Semi | Kind::RBrace | Kind::Eof)
        {
            let (atom, span) = self.parse_label_identifier();
            let word = self.word(atom);
            match self.labels.iter().find(|&&(l, _)| l == atom) {
                None => self.error_with(span, Message::UnknownLabel, &word),
                // A `break` may leave any labeled statement, `continue` only a loop.
                Some(&(_, on)) if !is_break && on != LabelOn::Loop => {
                    let message = if on == LabelOn::Plain {
                        Message::UnknownLabel
                    } else {
                        Message::IllegalContinue
                    };
                    self.error_with(span, message, &word);
                }
                Some(_) => {}
            }
            atom
        } else {
            if is_break && !self.ctx.any(Ctx::ITERATION.with(Ctx::SWITCH)) {
                self.error(self.prev, Message::IllegalBreak);
            }
            if !is_break && !self.ctx.has(Ctx::ITERATION) {
                self.error(self.prev, Message::NoIterationStatement);
            }
            Atom::EMPTY
        };
        self.semicolon();
        let span = Span::new(start, self.prev.end);
        let node = if is_break {
            Node::Break(label)
        } else {
            Node::Continue(label)
        };
        self.ast.push(node, span)
    }

    fn parse_return(&mut self) -> NodeId {
        let start = self.bump().span().start;
        if !self.ctx.has(Ctx::ALLOW_RETURN) {
            self.error(self.prev, Message::IllegalReturn);
        }
        // A restricted production, a line terminator after `return` ends the statement.
        let argument =
            if self.cur.newline_before() || !self.starts_expression() || self.at(Kind::Semi) {
                NodeId::NONE
            } else {
                let outer = self.ctx;
                self.ctx = self.ctx.with(Ctx::ALLOW_IN);
                let expr = self.parse_expression();
                self.ctx = outer;
                expr
            };
        self.semicolon();
        self.ast
            .push(Node::Return(argument), Span::new(start, self.prev.end))
    }

    fn parse_throw(&mut self) -> NodeId {
        let start = self.bump().span().start;
        if self.cur.newline_before() {
            // Unlike `return`, `throw` has no statement to fall back on.
            self.error(self.prev, Message::NewlineAfterThrow);
        }
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let argument = self.parse_expression();
        self.ctx = outer;
        self.semicolon();
        self.ast
            .push(Node::Throw(argument), Span::new(start, self.prev.end))
    }

    fn parse_with(&mut self) -> NodeId {
        let start = self.bump().span().start;
        if self.ctx.has(Ctx::STRICT) {
            self.error(self.prev, Message::StrictWith);
        }
        // An object on the scope chain, so names inside cannot be resolved by the compiler.
        self.resolver.mention_eval();
        self.expect(Kind::LParen);
        let object = self.parse_paren_expression();
        let body = self.parse_nested_statement(false);
        self.ast
            .push(Node::With { object, body }, Span::new(start, self.prev.end))
    }

    fn parse_switch(&mut self) -> NodeId {
        let start = self.bump().span().start;
        self.expect(Kind::LParen);
        let discriminant = self.parse_paren_expression();
        self.expect(Kind::LBrace);

        let outer = self.ctx;
        self.ctx = self
            .ctx
            .with(Ctx::SWITCH)
            .with(Ctx::ALLOW_IN)
            .without(Ctx::MODULE_TOP)
            .without(Ctx::SCRIPT_TOP);
        // The whole body is one block for all clauses, so `case 1: let a; case 2: let a;` collides.
        self.resolver.open_block(crate::scope::ScopeKind::Block);
        let cases = self.list_mark();
        let mut seen_default = false;
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            let case_start = self.cur.span().start;
            let test = if self.eat(Kind::Case) {
                let expr = self.parse_expression();
                self.expect(Kind::Colon);
                expr
            } else if self.at(Kind::Default) {
                let span = self.bump().span();
                if seen_default {
                    self.error(span, Message::MultipleDefaultsInSwitch);
                }
                seen_default = true;
                self.expect(Kind::Colon);
                NodeId::NONE
            } else {
                self.unexpected();
                self.bump();
                continue;
            };
            let body = self.list_mark();
            let tree = self.ast.mark();
            while !matches!(
                self.cur.kind(),
                Kind::Case | Kind::Default | Kind::RBrace | Kind::Eof
            ) {
                let before = self.cur.span().start;
                // A `using` in a case clause is parsed as an expression.
                let using = self.at_using_declaration() || self.at_await_using_declaration();
                let stmt = if using {
                    self.parse_statement()
                } else {
                    self.parse_statement_list_item()
                };
                self.list.push(stmt);
                self.statement_read(tree);
                self.assert_progress(before);
            }
            let list = self.finish_list(body);
            let span = Span::new(case_start, self.prev.end);
            let case = self.ast.push(
                Node::SwitchCase {
                    test,
                    consequent: list,
                },
                span,
            );
            self.list.push(case);
        }
        self.resolver.close();
        self.ctx = outer;
        self.expect(Kind::RBrace);
        let cases = self.finish_list(cases);
        self.ast.push(
            Node::Switch {
                discriminant,
                cases,
            },
            Span::new(start, self.prev.end),
        )
    }

    fn parse_try(&mut self) -> NodeId {
        let start = self.bump().span().start;
        let block = self.parse_block();

        let handler = if self.at(Kind::Catch) {
            let catch_start = self.bump().span().start;
            // The parameter and the block's declarations are one scope for the errors, so
            // `catch (e) { let e }` collides, where a block inside would shadow.
            self.resolver.open_block(crate::scope::ScopeKind::Catch);
            // `catch { }` without a binding is valid since ES2019.
            let param = if self.eat(Kind::LParen) {
                let target = self.parse_binding_target();
                self.expect(Kind::RParen);
                let kind = if matches!(self.ast.get(target), Some(Node::Ident(_))) {
                    crate::scope::BindingKind::CatchParam
                } else {
                    crate::scope::BindingKind::CatchPattern
                };
                self.declare_pattern(target, kind);
                target
            } else {
                NodeId::NONE
            };
            let body = self.parse_block_in_scope();
            self.resolver.close();
            let span = Span::new(catch_start, self.prev.end);
            self.check_catch_param(param);
            self.ast.push(Node::CatchClause { param, body }, span)
        } else {
            NodeId::NONE
        };

        // A `try` with neither is refused at the `}` of its block.
        if !self.at(Kind::Catch) && !self.at(Kind::Finally) && handler.is_none() {
            self.error(self.prev, Message::NoCatchOrFinally);
        }
        let finalizer = if self.eat(Kind::Finally) {
            self.parse_block()
        } else {
            NodeId::NONE
        };
        self.ast.push(
            Node::Try {
                block,
                handler,
                finalizer,
            },
            Span::new(start, self.prev.end),
        )
    }

    /// Checks that a `catch` binding repeats no name, its names declared as `let`s.
    fn check_catch_param(&mut self, param: NodeId) {
        if param.is_none() {
            return;
        }
        let mut names = Vec::new();
        self.collect_bound_names(param, &mut names);
        let mut seen = rustc_hash::FxHashSet::default();
        for (atom, span) in names {
            if atom != Atom::EMPTY && !seen.insert(atom) {
                let word = self.word(atom);
                self.error_with(span, Message::VarRedeclaration, &word);
            }
        }
    }
}

/// What a declaration list heads, a statement or a `for` head.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Head {
    Statement,
    For,
    ForAwait,
}
