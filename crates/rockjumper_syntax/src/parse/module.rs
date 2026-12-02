// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `import` and `export`.
//!
//! Only in module code. In a script `import` is `import(…)` or a syntax error, and `export` is a
//! reserved word without a production, so both are dispatched on [`Ctx::MODULE`], not on the
//! token.

use crate::ast::{DeclKind, FuncFlags, ImportPhase, ModuleDecl, Node, NodeId, NodeList};
use crate::atom::Atom;
use crate::message::Message;
use crate::token::{Kind, Span, Token};

use super::{Ctx, Parser};

impl Parser<'_> {
    /// The top level of a module.
    pub(super) fn parse_module_body(&mut self) -> NodeList {
        let stmts = self.list_mark();
        // A module is strict from its first token. A `"use strict"` at the top is an ordinary
        // string statement.
        self.parse_directives();
        while !self.at(Kind::Eof) {
            let before = self.cur.span().start;
            let stmt = self.parse_statement_list_item();
            self.list.push(stmt);
            if self.cur.span().start <= before && !self.at(Kind::Eof) {
                self.bump();
            }
        }
        self.finish_private_names();
        self.finish_list(stmts)
    }

    /// `import …`.
    pub(super) fn parse_import_declaration(&mut self) -> NodeId {
        let start = self.cur.span().start;
        // `import(` and `import.meta` are expressions, not declarations, and are allowed here.
        let next = self.peek();
        if matches!(next.kind(), Kind::LParen | Kind::Dot) {
            return self.parse_statement();
        }
        self.bump();

        let mut specifiers = Vec::new();
        // `import "m";`, the form with no bindings.
        if self.at(Kind::Str) {
            let source = self.parse_module_specifier();
            let attributes = self.parse_with_clause();
            self.semicolon();
            let decl = ModuleDecl {
                source,
                attributes,
                ..ModuleDecl::default()
            };
            let id = self.ast.push_module_decl(decl);
            return self
                .ast
                .push(Node::Import(id), Span::new(start, self.prev.end));
        }

        // `import defer * as ns from "m"`, only before a `*`, so `import defer from "m"` still
        // binds a default export named `defer`.
        let mut phase = ImportPhase::Evaluation;
        if self.at_contextual(Atom::DEFER) && self.peek().kind() == Kind::Star {
            phase = ImportPhase::Defer;
            self.bump();
        } else if self.at_contextual(Atom::SOURCE) && self.starts_source_phase() {
            phase = ImportPhase::Source;
            self.bump();
        }

        if self.at(Kind::Ident) {
            let (local, span) = self.parse_binding_identifier();
            self.resolver
                .declare(local, crate::scope::BindingKind::Import, span);
            let node = Node::ImportSpecifier {
                imported: Atom::DEFAULT,
                local,
                default: true,
                namespace: false,
            };
            specifiers.push(self.ast.push(node, span));
            if self.at(Kind::Comma) {
                self.bump();
                // The `,` is unexpected if no `*` or `{` follows it.
                if !self.at(Kind::Star) && !self.at(Kind::LBrace) {
                    self.error_with(self.prev, Message::UnexpectedToken, ",");
                }
            } else {
                return self.parse_from_clause_and_finish(start, &specifiers, phase);
            }
        }

        if self.at(Kind::Star) {
            let star = self.bump().span();
            self.expect_contextual(Atom::AS, "as");
            let (local, span) = self.parse_binding_identifier();
            self.resolver
                .declare(local, crate::scope::BindingKind::Import, span);
            let node = Node::ImportSpecifier {
                imported: Atom::EMPTY,
                local,
                default: false,
                namespace: true,
            };
            specifiers.push(self.ast.push(node, star.to(span)));
        } else if self.at(Kind::LBrace) {
            self.bump();
            while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
                let spec_start = self.cur.span().start;
                let imported_token = self.cur;
                let imported = self.parse_module_export_name();
                let (token, local) = if self.eat_contextual(Atom::AS) {
                    (self.cur, self.parse_identifier_name().0)
                } else {
                    (imported_token, imported)
                };
                // The bound name must be a valid strict binding, so not `default`, `eval` or
                // `arguments`.
                if !Self::binds_in_a_module(token, local) {
                    self.error(token.span(), Message::UnexpectedReserved);
                } else if matches!(local, Atom::EVAL | Atom::ARGUMENTS) {
                    self.error(token.span(), Message::StrictEvalArguments);
                }
                let node = Node::ImportSpecifier {
                    imported,
                    local,
                    default: false,
                    namespace: false,
                };
                let span = Span::new(spec_start, self.prev.end);
                // At the name it binds.
                self.resolver
                    .declare(local, crate::scope::BindingKind::Import, token.span());
                specifiers.push(self.ast.push(node, span));
                if !self.eat(Kind::Comma) {
                    break;
                }
            }
            self.expect(Kind::RBrace);
        } else if specifiers.is_empty() {
            self.unexpected();
        }

        self.parse_from_clause_and_finish(start, &specifiers, phase)
    }

    /// Whether what follows `import source` is a binding and not the `from` of a default import.
    ///
    /// `import source from from "m"` binds `m`'s source to `from`, so the second token decides.
    fn starts_source_phase(&mut self) -> bool {
        let (first, second) = self.peek_two();
        if !matches!(first.kind(), Kind::Ident) {
            return false;
        }
        // `import source from "m"`, the only form where `from` is followed by the module.
        !(second.kind() == Kind::Str && self.text_is(first, "from"))
    }

    /// The `from "m" with { … };` that ends every binding form of `import`.
    fn parse_from_clause_and_finish(
        &mut self,
        start: u32,
        specifiers: &[NodeId],
        phase: ImportPhase,
    ) -> NodeId {
        self.expect_contextual(Atom::FROM, "from");
        let source = self.parse_module_specifier();
        let attributes = self.parse_with_clause();
        self.semicolon();
        let specifiers = self.ast.push_list(specifiers);
        let decl = ModuleDecl {
            specifiers,
            source,
            attributes,
            phase,
            ..ModuleDecl::default()
        };
        let id = self.ast.push_module_decl(decl);
        self.ast
            .push(Node::Import(id), Span::new(start, self.prev.end))
    }

    /// `export …`.
    pub(super) fn parse_export_declaration(&mut self) -> NodeId {
        let start = self.cur.span().start;
        self.bump();

        // An escaped keyword is none of the words an export may continue with, so the `export` is
        // unexpected.
        if self.at(Kind::Default) && !self.cur.escaped() {
            self.bump();
            let outer = self.ctx;
            self.ctx = self.ctx.with(Ctx::DEFAULT).with(Ctx::ALLOW_IN);
            let async_function =
                self.at_contextual(Atom::ASYNC) && self.peek().kind() == Kind::Function;
            let value = if async_function {
                let id = self.parse_function_declaration(true);
                self.declare_function(id);
                id
            } else {
                match self.cur.kind() {
                    Kind::Function => {
                        let id = self.parse_function_declaration(false);
                        self.declare_function(id);
                        id
                    }
                    Kind::Class => self.parse_class_declaration(),
                    _ => {
                        let expr = self.parse_assignment();
                        self.semicolon();
                        expr
                    }
                }
            };
            self.ctx = outer;
            return self
                .ast
                .push(Node::ExportDefault(value), Span::new(start, self.prev.end));
        }

        if self.at(Kind::Star) {
            let star = self.cur.span();
            self.bump();
            let exported = if self.eat_contextual(Atom::AS) {
                self.parse_module_export_name()
            } else {
                Atom::EMPTY
            };
            self.expect_contextual(Atom::FROM, "from");
            let source = self.parse_module_specifier();
            let attributes = self.parse_with_clause();
            self.semicolon();
            let decl = ModuleDecl {
                source,
                attributes,
                exported,
                star,
                ..ModuleDecl::default()
            };
            let id = self.ast.push_module_decl(decl);
            return self
                .ast
                .push(Node::ExportAll(id), Span::new(start, self.prev.end));
        }

        if self.at(Kind::LBrace) {
            self.bump();
            let mut specifiers = Vec::new();
            // A string `local` names another module's export, so only a re-export with `from` may
            // have one, and no reserved word.
            let mut string_local = Span::default();
            let mut reserved_local = Span::default();
            while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
                let spec_start = self.cur.span().start;
                let (token, word) = (self.cur, self.cur_atom());
                let local = self.parse_module_export_name();
                if token.kind() == Kind::Str {
                    if string_local == Span::default() {
                        string_local = token.span();
                    }
                } else if reserved_local == Span::default() && !Self::binds_in_a_module(token, word)
                {
                    reserved_local = token.span();
                }
                let exported = if self.eat_contextual(Atom::AS) {
                    self.parse_module_export_name()
                } else {
                    local
                };
                let span = Span::new(spec_start, self.prev.end);
                specifiers.push(
                    self.ast
                        .push(Node::ExportSpecifier { local, exported }, span),
                );
                if !self.eat(Kind::Comma) {
                    break;
                }
            }
            self.expect(Kind::RBrace);
            // A `from` past the stopping point does not count.
            if !self.at_contextual(Atom::FROM) || self.stopped_before(self.cur.span().start) {
                if reserved_local != Span::default() {
                    self.error(reserved_local, Message::UnexpectedReserved);
                } else if string_local != Span::default() {
                    self.error(string_local, Message::ModuleExportNameWithoutFromClause);
                }
            }
            let (source, attributes) = if self.eat_contextual(Atom::FROM) {
                (self.parse_module_specifier(), self.parse_with_clause())
            } else {
                (NodeId::NONE, NodeList::EMPTY)
            };
            self.semicolon();
            // Without a `from`, every exported name must be a binding of this module, checked once
            // the whole module is known.
            let specifiers = self.ast.push_list(&specifiers);
            let decl = ModuleDecl {
                specifiers,
                source,
                attributes,
                ..ModuleDecl::default()
            };
            let id = self.ast.push_module_decl(decl);
            return self
                .ast
                .push(Node::ExportNamed(id), Span::new(start, self.prev.end));
        }

        // Anything else is unexpected at the `export`, except an `async` that starts no function,
        // which is reported at the `async`.
        let declaration = match self.cur.kind() {
            kind if self.cur.escaped() && kind.is_reserved_word() => {
                self.error_with(self.prev, Message::UnexpectedToken, "export");
                NodeId::NONE
            }
            Kind::Var | Kind::Const | Kind::Function | Kind::Class => {
                self.parse_statement_list_item()
            }
            // A `let` here declares, whatever follows it.
            Kind::Ident if self.at_contextual(Atom::LET) => {
                self.parse_lexical_declaration(DeclKind::Let)
            }
            Kind::Ident if self.at_async_function() => self.parse_statement_list_item(),
            Kind::Ident if self.cur_atom() == Atom::ASYNC => {
                let token = self.bump();
                self.error_with(token.span(), Message::UnexpectedToken, "async");
                NodeId::NONE
            }
            _ => {
                self.error_with(self.prev, Message::UnexpectedToken, "export");
                NodeId::NONE
            }
        };
        let decl = ModuleDecl {
            declaration,
            ..ModuleDecl::default()
        };
        let id = self.ast.push_module_decl(decl);
        self.ast
            .push(Node::ExportNamed(id), Span::new(start, self.prev.end))
    }

    /// The token at or after `at`, past spaces and comments.
    fn token_from(&self, mut at: u32) -> Span {
        let byte = |at: u32| self.lexer.byte_at(at);
        loop {
            match byte(at) {
                Some(b' ' | b'\t' | b'\n' | b'\r') => at += 1,
                Some(b'/') if byte(at + 1) == Some(b'/') => {
                    while !matches!(byte(at), None | Some(b'\n')) {
                        at += 1;
                    }
                }
                Some(b'/') if byte(at + 1) == Some(b'*') => {
                    at += 2;
                    while byte(at).is_some()
                        && !(byte(at) == Some(b'*') && byte(at + 1) == Some(b'/'))
                    {
                        at += 1;
                    }
                    at += 2;
                }
                _ => break,
            }
        }
        let start = at;
        match byte(at) {
            Some(quote @ (b'"' | b'\'')) => {
                at += 1;
                while let Some(b) = byte(at) {
                    at += if b == b'\\' { 2 } else { 1 };
                    if b == quote {
                        break;
                    }
                }
            }
            Some(b'*') => at += 1,
            _ => {
                while byte(at).is_some_and(|b| {
                    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'$' | b'\\') || b >= 0x80
                }) {
                    at += 1;
                }
            }
        }
        Span::new(start, at)
    }

    /// Whether a module may bind this name, a plain identifier that strict code and modules do not
    /// reserve.
    fn binds_in_a_module(token: Token, word: Atom) -> bool {
        token.kind() == Kind::Ident
            && !word.is_strict_reserved_word()
            && !matches!(word, Atom::YIELD | Atom::AWAIT)
    }

    /// A contextual keyword the grammar requires here.
    ///
    /// Anything else is out of place, and the keyword may not be escaped.
    fn expect_contextual(&mut self, name: Atom, word: &str) {
        if !self.at(Kind::Ident) || self.cur_atom() != name {
            self.unexpected();
            return;
        }
        if self.bump().escaped() {
            self.error_with(self.prev, Message::InvalidEscapedMetaProperty, word);
        }
    }

    /// A `ModuleExportName`, an identifier or, since ES2022, a string literal for names no
    /// identifier can spell.
    fn parse_module_export_name(&mut self) -> Atom {
        if self.at(Kind::Str) {
            let text = self.take_text();
            let span = self.bump().span();
            if self.lexer.literal(&text).to_rust_string().is_none() {
                self.error(span, Message::InvalidModuleExportName);
            }
            return {
                let view = self.lexer.literal(&text);
                self.lexer.interner_mut().intern_ref(view)
            };
        }
        self.parse_identifier_name().0
    }

    /// The `"m"` of a `from` clause.
    fn parse_module_specifier(&mut self) -> NodeId {
        if !self.at(Kind::Str) {
            self.unexpected();
            return NodeId::NONE;
        }
        let text = self.take_text();
        let span = self.bump().span();
        let id = self.push_literal(&text);
        self.ast.push(Node::Str(id), span)
    }

    /// `with { type: "json" }`.
    fn parse_with_clause(&mut self) -> NodeList {
        // The older `assert` keyword was removed from the language.
        if !self.at(Kind::With) {
            return NodeList::EMPTY;
        }
        self.bump();
        self.expect(Kind::LBrace);
        let mut attributes = Vec::new();
        let mut seen = rustc_hash::FxHashSet::default();
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            let attr_start = self.cur.span().start;
            let key = if self.at(Kind::Str) {
                let text = self.take_text();
                self.bump();
                {
                    let view = self.lexer.literal(&text);
                    self.lexer.interner_mut().intern_ref(view)
                }
            } else {
                self.parse_identifier_name().0
            };
            self.expect(Kind::Colon);
            let value = if self.at(Kind::Str) {
                let text = self.take_text();
                self.bump();
                self.push_literal(&text)
            } else {
                self.unexpected();
                self.bump();
                crate::ast::StrId::NONE
            };
            let span = Span::new(attr_start, self.prev.end);
            if !seen.insert(key) {
                let word = self.word(key);
                self.error_with(span, Message::ImportAttributesDuplicateKey, &word);
            }
            attributes.push(self.ast.push(Node::ImportAttribute { key, value }, span));
            if !self.eat(Kind::Comma) {
                break;
            }
        }
        self.expect(Kind::RBrace);
        self.ast.push_list(&attributes)
    }

    /// Checks that a module exports each name once, and only names it has.
    ///
    /// Checked once the whole module is known, as `export { a }` may come before `a`.
    pub(super) fn check_module_names(&mut self, body: NodeList) {
        let mut exported: rustc_hash::FxHashMap<Atom, Span> = rustc_hash::FxHashMap::default();
        let mut local_exports: Vec<(Atom, Span)> = Vec::new();
        let mut names: Vec<(Atom, Span)> = Vec::new();
        // A default export without its own name is bound to a variable called `.default`, so a
        // second one declares it again.
        let mut unnamed_default = false;
        for at in 0..body.len() {
            let item = self.ast.list(body)[at];
            match self.ast.node(item) {
                Node::ExportDefault(value) => {
                    let named = match self.ast.node(value) {
                        Node::Function(func) => {
                            let func = self.ast.func(func);
                            func.flags.contains(FuncFlags::DECLARATION) && func.name != Atom::EMPTY
                        }
                        Node::Class(class) => {
                            let class = self.ast.class(class);
                            class.declaration && class.name != Atom::EMPTY
                        }
                        _ => false,
                    };
                    // An error with one is placed from its `default` to the end of its declaration,
                    // and at the `default` alone.
                    let default = self.token_from(self.ast.span(item).start + 6);
                    if !named && std::mem::replace(&mut unnamed_default, true) {
                        let span = Span::new(default.start, self.ast.span(value).end);
                        self.error_with(span, Message::VarRedeclaration, ".default");
                        return;
                    }
                    names.push((Atom::DEFAULT, default));
                }
                Node::ExportAll(decl) => {
                    let exported = self.ast.module_decl(decl).exported;
                    if exported != Atom::EMPTY {
                        // At the name, after `*` and `as`.
                        let star = self.token_from(self.ast.span(item).start + 6);
                        let as_ = self.token_from(star.end);
                        names.push((exported, self.token_from(as_.end)));
                    }
                }
                Node::ExportNamed(decl) => {
                    let decl = self.ast.module_decl(decl);
                    let (from_other_module, declaration, specifiers) =
                        (decl.source.is_some(), decl.declaration, decl.specifiers);
                    for &specifier in self.ast.list(specifiers) {
                        if let Node::ExportSpecifier { local, exported } = self.ast.node(specifier)
                        {
                            names.push((exported, self.ast.span(specifier)));
                            // `export { a } from "m"` re-exports another module's `a`. Without the
                            // `from` it must be a name this module declares.
                            if !from_other_module {
                                local_exports.push((local, self.ast.span(specifier)));
                            }
                        }
                    }
                    // A declaration's names are placed at the whole declaration.
                    if declaration.is_some() {
                        let whole =
                            Span::new(self.ast.span(declaration).start, self.ast.span(item).end);
                        let from = names.len();
                        self.collect_bound_names(declaration, &mut names);
                        for entry in &mut names[from..] {
                            entry.1 = whole;
                        }
                    }
                }
                _ => {}
            }
        }
        // A name exported twice is reported at the last such export, and only if there is none, a
        // name exported but not declared.
        let mut duplicate: Option<(Atom, Span)> = None;
        for (name, span) in names {
            if name != Atom::EMPTY && exported.insert(name, span).is_some() {
                duplicate = Some((name, span));
            }
        }
        if let Some((name, span)) = duplicate {
            let word = self.word(name);
            self.error_with(span, Message::DuplicateExport, &word);
            return;
        }
        for (name, span) in local_exports {
            if !self.resolver.declares_at_top(name) {
                let word = self.word(name);
                self.error_with(span, Message::ModuleExportUndefined, &word);
                return;
            }
        }
    }
}
