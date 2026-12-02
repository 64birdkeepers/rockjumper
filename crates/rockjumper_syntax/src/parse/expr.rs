// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Expressions.
//!
//! Precedence climbing for the binary operators, recursive descent for the rest, and three places
//! where the tree is rewritten afterwards (see the `parse` module).

use crate::ast::{
    AssignOp, BinaryOp, FuncFlags, ImportPhase, LogicalOp, Node, NodeId, NodeList, PropKind, StrId,
    UnaryOp, UpdateOp,
};
use crate::atom::Atom;
use crate::message::Message;
use crate::text::{Text, TextRef};
use crate::token::{Kind, Span, Token, TokenFlags};

use super::{Ctx, Parser};

/// How tightly a binary operator binds, higher binding tighter.
///
/// The values follow the specification's layers, from `CoalesceExpression` to
/// `ExponentiationExpression`. Only their order matters.
const PREC_NULLISH: u8 = 1;
const PREC_OR: u8 = 2;
const PREC_AND: u8 = 3;
const PREC_BITWISE_OR: u8 = 4;
const PREC_RELATIONAL: u8 = 8;
const PREC_EXPONENT: u8 = 12;

/// The result of a conditional's alternate ([`Parser::parse_alternate`]).
enum Alternate {
    /// A whole assignment expression.
    Whole(NodeId),
    /// The test of a nested conditional, its `?` still to read.
    Test(NodeId),
}

impl Parser<'_> {
    /// `Expression`, one or more assignment expressions separated by commas.
    pub(super) fn parse_expression(&mut self) -> NodeId {
        let first = self.parse_expression_part();
        if !self.at(Kind::Comma) {
            return first;
        }
        let start = self.ast.span(first).start;
        let parts = self.list_mark();
        self.list.push(first);
        while self.eat(Kind::Comma) {
            let part = self.parse_expression_part();
            self.list.push(part);
        }
        let list = self.finish_list(parts);
        self.ast
            .push(Node::Sequence(list), Span::new(start, self.prev.end))
    }

    /// One part of a comma expression. A `...` is only an arrow's last parameter.
    ///
    /// A parenthesized list parses its own.
    fn parse_expression_part(&mut self) -> NodeId {
        if !self.at(Kind::DotDotDot) {
            return self.parse_assignment();
        }
        let ellipsis = self.bump().span();
        let target = self.parse_binding_target();
        if self.at(Kind::Eq) {
            self.error(self.prev, Message::RestDefaultInitializer);
        } else if self.at(Kind::Comma) {
            self.error(self.prev, Message::ParamAfterRest);
        } else {
            self.error_with(ellipsis, Message::UnexpectedToken, "...");
        }
        target
    }

    /// `AssignmentExpression`.
    pub(super) fn parse_assignment(&mut self) -> NodeId {
        if let Some(id) = self.lone_operand() {
            return id;
        }
        if !self.enter() {
            let span = self.cur.span();
            self.bump();
            return self.ast.push(Node::Null, span);
        }
        let id = self.parse_assignment_inner();
        self.leave();
        id
    }

    /// An expression of one token, a literal or name before a closing token.
    ///
    /// Before `,`, `]`, `}`, `)` or `;`, which start no operator or call, so eight grammar levels
    /// are skipped.
    #[inline]
    fn lone_operand(&mut self) -> Option<NodeId> {
        let simple = match self.cur.kind() {
            Kind::Num | Kind::Str | Kind::True | Kind::False | Kind::Null | Kind::This => true,
            Kind::Ident => !matches!(self.cur_atom(), Atom::YIELD | Atom::AWAIT | Atom::ASYNC),
            _ => false,
        };
        if simple
            && matches!(
                self.lexer.byte_at(self.cur.span().end),
                Some(b',' | b']' | b'}' | b')' | b';')
            )
        {
            return Some(self.parse_primary());
        }
        None
    }

    fn parse_assignment_inner(&mut self) -> NodeId {
        match self.assignment_or_test(false) {
            Alternate::Whole(id) | Alternate::Test(id) => id,
        }
    }

    /// An `AssignmentExpression`, or with `in_chain` only up to a nested conditional's test.
    ///
    /// [`Parser::conditional_chain`] continues from its `?`.
    fn assignment_or_test(&mut self, in_chain: bool) -> Alternate {
        // `yield` is an operator only inside a generator, also when escaped, which is then an error
        // ([`Parser::parse_yield`]).
        if self.ctx.has(Ctx::YIELD) && self.at(Kind::Ident) && self.cur_atom() == Atom::YIELD {
            return Alternate::Whole(self.parse_yield());
        }
        // Where an arrow's head would start, if a `=>` follows.
        let head_start = self.cur.span().start;
        self.arrow_head = head_start;
        let scopes = self.resolver.mark();

        // A single-parameter arrow is parsed by the general path, the `=>` rewriting the name.
        if let Some(arrow) = self.try_parse_async_arrow() {
            return Alternate::Whole(arrow);
        }

        let left = if in_chain {
            let test = self.parse_binary(0);
            if self.at(Kind::Question) && !self.after_arrow() {
                return Alternate::Test(test);
            }
            test
        } else {
            self.parse_conditional()
        };
        // An arrow parsed whole is the whole expression.
        if self.after_arrow() {
            return Alternate::Whole(left);
        }

        // `(a, b) => c`, the parenthesized expression just parsed was a parameter list, unless
        // parsing stopped before the `=>`.
        if self.at(Kind::Arrow)
            && !self.cur.newline_before()
            && !self.stopped_before(self.cur.span().start)
        {
            let start = self.ast.span(left).start;
            // The head is the name just read, and the tree held nothing of it before its node.
            let mut mark = self.arrow_mark(head_start);
            mark.scopes = scopes;
            mark.tree = self.ast.mark_before(left);
            let params = self.reinterpret_arrow_head(left);
            return Alternate::Whole(self.parse_arrow_body(params, start, false, mark));
        }

        if let Some(op) = assign_op(self.cur.kind())
            && !self.stopped_before(self.cur.span().start)
        {
            // An invalid target is placed from the start of the expression, parentheses included,
            // to the token before the operator.
            let target_span = Span::new(head_start, self.prev.end);
            let position = self.cur.span().start;
            self.bump();
            if op == AssignOp::Assign {
                self.reinterpret_as_target(left, target_span, false);
                // A destructuring assignment settles the shorthand-initializer note before its
                // right side is parsed.
                self.pending.settle(target_span);
            } else {
                // `f() &&= 1` is a syntax error where `f() += 1` is a runtime one. Old code needs
                // the older operators to load, the logical ones are new enough to be strict about.
                self.check_simple_target(
                    left,
                    target_span,
                    Message::InvalidLhsInAssignment,
                    op.is_logical(),
                );
            }
            let target = left;
            let value = self.parse_assignment();
            let span = Span::new(self.ast.span(target).start, self.prev.end);
            self.report_pending();
            return Alternate::Whole(self.ast.push(
                Node::Assign {
                    op,
                    target,
                    value,
                    position,
                },
                span,
            ));
        }

        self.report_pending();
        Alternate::Whole(left)
    }

    /// Reports any outstanding cover-grammar errors, once the reading is settled.
    ///
    /// While `cover_depth` is above zero it is not, as an enclosing literal may still become a
    /// pattern, which removes the note.
    fn report_pending(&mut self) {
        if self.cover_depth > 0 || self.pending.is_clear() {
            return;
        }
        let pending = std::mem::take(&mut self.pending);
        self.error(pending.shorthand_init, Message::InvalidCoverInitializedName);
    }

    /// `ConditionalExpression`.
    fn parse_conditional(&mut self) -> NodeId {
        let test = self.parse_binary(0);
        if !self.at(Kind::Question) || self.after_arrow() {
            return test;
        }
        self.conditional_chain(test)
    }

    /// A conditional and its nested alternates, `a ? b : c ? d : … : z`, parsed in a loop.
    ///
    /// `test` is the first one's, already read, with the `?` next.
    fn conditional_chain(&mut self, mut test: NodeId) -> NodeId {
        let mut arms: Vec<(NodeId, NodeId)> = Vec::new();
        let last = loop {
            self.bump();
            // The branches are `AssignmentExpression[+In]`, so `for (a ? b in c : d;;)` is valid,
            // the `in` being inside the conditional, not the `for` head.
            let outer = self.ctx;
            self.ctx = self.ctx.with(Ctx::ALLOW_IN);
            let consequent = self.parse_assignment();
            self.ctx = outer;
            self.expect(Kind::Colon);
            arms.push((test, consequent));
            match self.parse_alternate() {
                Alternate::Whole(alternate) => break alternate,
                Alternate::Test(next) => test = next,
            }
        };
        let mut alternate = last;
        for (test, consequent) in arms.into_iter().rev() {
            let span = Span::new(self.ast.span(test).start, self.prev.end);
            alternate = self.ast.push(
                Node::Conditional {
                    test,
                    consequent,
                    alternate,
                },
                span,
            );
        }
        alternate
    }

    /// The alternate of a conditional, stopping after a nested conditional's test.
    ///
    /// Otherwise [`Parser::parse_assignment`] ([`Parser::assignment_or_test`]).
    fn parse_alternate(&mut self) -> Alternate {
        if let Some(id) = self.lone_operand() {
            return Alternate::Whole(id);
        }
        if !self.enter() {
            let span = self.cur.span();
            self.bump();
            return Alternate::Whole(self.ast.push(Node::Null, span));
        }
        let read = self.assignment_or_test(true);
        self.leave();
        read
    }

    /// Binary and logical operators by precedence climbing.
    ///
    /// Refuses `??` mixed with `&&` or `||` without parentheses.
    fn parse_binary(&mut self, min_prec: u8) -> NodeId {
        if !self.enter() {
            let span = self.cur.span();
            self.bump();
            return self.ast.push(Node::Null, span);
        }
        let mut left = self.parse_unary();
        while !self.after_arrow()
            && let Some((prec, op)) = self.binary_op()
        {
            if prec < min_prec {
                break;
            }
            // `**` is the only right-associative operator, so it recurses at its own precedence
            // instead of one above.
            let next_min = match op {
                BinOrLogical::Logical(LogicalOp::Nullish) => PREC_BITWISE_OR,
                _ if prec == PREC_EXPONENT => prec,
                _ => prec + 1,
            };
            if let BinOrLogical::Logical(logical) = op
                && self.mixes_coalesce(left, logical)
            {
                self.unexpected();
            }
            let position = self.cur.span().start;
            self.bump();
            let right = self.parse_binary(next_min);
            let span = Span::new(self.ast.span(left).start, self.prev.end);
            left = match op {
                BinOrLogical::Logical(logical) => self.ast.push(
                    Node::Logical {
                        op: logical,
                        left,
                        right,
                    },
                    span,
                ),
                BinOrLogical::Binary(binary) => {
                    self.check_private_operands(binary, left, right);
                    self.ast.push(
                        Node::Binary {
                            op: binary,
                            left,
                            right,
                            position,
                        },
                        span,
                    )
                }
            };
        }
        self.leave();
        left
    }

    /// Whether `left` mixes `??` with `&&` or `||` without the required parentheses.
    fn mixes_coalesce(&self, left: NodeId, op: LogicalOp) -> bool {
        let Some(Node::Logical { op: inner, .. }) = self.ast.get(left) else {
            return false;
        };
        (inner == LogicalOp::Nullish) != (op == LogicalOp::Nullish)
            && !self.ast.is_parenthesized(left)
    }

    /// `#x in obj` is the only place a private name may be an operand.
    ///
    /// On the left of `in`, before a `ShiftExpression`, and nowhere else.
    fn check_private_operands(&mut self, op: BinaryOp, left: NodeId, right: NodeId) {
        if let Some(Node::PrivateName(atom)) = self.ast.get(right) {
            let name = format!("#{}", self.word(atom));
            let span = self.ast.span(right);
            self.error_with(span, Message::UnexpectedTokenIdentifier, &name);
            return;
        }
        if op != BinaryOp::In || !matches!(self.ast.get(left), Some(Node::PrivateName(_))) {
            return;
        }
        let arrow = match self.ast.get(right) {
            Some(Node::Function(func)) => self.ast.func(func).flags.contains(FuncFlags::ARROW),
            _ => false,
        };
        if arrow && !self.ast.is_parenthesized(right) {
            let span = Span::new(self.ast.span(left).start, self.ast.span(right).start);
            self.error(span, Message::MalformedArrowFunParamList);
        }
    }

    /// The operator at the current token and its precedence.
    fn binary_op(&self) -> Option<(u8, BinOrLogical)> {
        use BinOrLogical::{Binary, Logical};
        let pair = match self.cur.kind() {
            Kind::QuestionQuestion => (PREC_NULLISH, Logical(LogicalOp::Nullish)),
            Kind::PipePipe => (PREC_OR, Logical(LogicalOp::Or)),
            Kind::AmpAmp => (PREC_AND, Logical(LogicalOp::And)),
            Kind::Pipe => (PREC_BITWISE_OR, Binary(BinaryOp::BitOr)),
            Kind::Caret => (5, Binary(BinaryOp::BitXor)),
            Kind::Amp => (6, Binary(BinaryOp::BitAnd)),
            Kind::EqEq => (7, Binary(BinaryOp::EqEq)),
            Kind::NotEq => (7, Binary(BinaryOp::NotEq)),
            Kind::EqEqEq => (7, Binary(BinaryOp::EqEqEq)),
            Kind::NotEqEq => (7, Binary(BinaryOp::NotEqEq)),
            Kind::Lt => (PREC_RELATIONAL, Binary(BinaryOp::Lt)),
            Kind::Gt => (PREC_RELATIONAL, Binary(BinaryOp::Gt)),
            Kind::LtEq => (PREC_RELATIONAL, Binary(BinaryOp::LtEq)),
            Kind::GtEq => (PREC_RELATIONAL, Binary(BinaryOp::GtEq)),
            Kind::Instanceof => (PREC_RELATIONAL, Binary(BinaryOp::Instanceof)),
            // `in` is a grammar parameter, not an operator that is sometimes missing. In a `for`
            // head it must end the head instead of continuing the expression.
            Kind::In if self.ctx.has(Ctx::ALLOW_IN) => (PREC_RELATIONAL, Binary(BinaryOp::In)),
            Kind::Shl => (9, Binary(BinaryOp::Shl)),
            Kind::Shr => (9, Binary(BinaryOp::Shr)),
            Kind::UShr => (9, Binary(BinaryOp::UShr)),
            Kind::Plus => (10, Binary(BinaryOp::Add)),
            Kind::Minus => (10, Binary(BinaryOp::Sub)),
            Kind::Star => (11, Binary(BinaryOp::Mul)),
            Kind::Slash => (11, Binary(BinaryOp::Div)),
            Kind::Percent => (11, Binary(BinaryOp::Rem)),
            Kind::StarStar => (PREC_EXPONENT, Binary(BinaryOp::Pow)),
            _ => return None,
        };
        Some(pair)
    }

    /// `UnaryExpression`.
    fn parse_unary(&mut self) -> NodeId {
        match self.cur.kind() {
            Kind::Minus
            | Kind::Plus
            | Kind::Bang
            | Kind::Tilde
            | Kind::Typeof
            | Kind::Void
            | Kind::Delete => self.parse_prefix_run(),
            Kind::PlusPlus | Kind::MinusMinus => {
                let op = if self.at(Kind::PlusPlus) {
                    UpdateOp::Inc
                } else {
                    UpdateOp::Dec
                };
                let start = self.bump().span().start;
                let operand = self.cur.span().start;
                let argument = self.parse_unary_nested();
                let target = Span::new(operand, self.prev.end);
                self.check_simple_target(argument, target, Message::InvalidLhsInPrefixOp, false);
                let span = Span::new(start, self.prev.end);
                let position = self.prev.start;
                self.ast.push(
                    Node::Update {
                        op,
                        prefix: true,
                        argument,
                        position,
                    },
                    span,
                )
            }
            // `await` is an operator where the context says so, and an escaped one is an error.
            Kind::Ident if self.ctx.has(Ctx::AWAIT) && self.cur_atom() == Atom::AWAIT => {
                let token = self.bump();
                let start = token.span().start;
                if self.in_params {
                    self.error(token.span(), Message::AwaitExpressionFormalParameter);
                }
                if token.escaped() {
                    self.error(token.span(), Message::InvalidEscapedReservedWord);
                }
                let argument = self.parse_unary_nested();
                let span = Span::new(start, self.prev.end);
                self.await_seen = token.span();
                let id = self.ast.push(Node::Await(argument), span);
                self.reject_exponent_after_unary(start);
                id
            }
            _ => self.parse_postfix(),
        }
    }

    /// The operand of `++`, `--` or `await`, parsed by recursion, so each counts as a level as a
    /// parenthesis does and a long chain stops at the nesting limit, not past the stack.
    fn parse_unary_nested(&mut self) -> NodeId {
        if !self.enter() {
            let span = self.cur.span();
            self.bump();
            return self.ast.push(Node::Null, span);
        }
        let id = self.parse_unary();
        self.leave();
        id
    }

    /// The operator at the current token, if it is one of the prefix operators
    /// [`Parser::parse_prefix_run`] reads, all except `++`, `--` and `await`.
    fn plain_prefix(&self) -> Option<UnaryOp> {
        Some(match self.cur.kind() {
            Kind::Minus => UnaryOp::Neg,
            Kind::Plus => UnaryOp::Plus,
            Kind::Bang => UnaryOp::Not,
            Kind::Tilde => UnaryOp::BitNot,
            Kind::Typeof => UnaryOp::Typeof,
            Kind::Void => UnaryOp::Void,
            Kind::Delete => UnaryOp::Delete,
            _ => return None,
        })
    }

    /// A run of prefix operators and their operand, read in a loop, so a long run nests no deeper
    /// than one operator.
    ///
    /// The nodes are made from the innermost out, each spanning its operator to the operand's end.
    #[inline(never)]
    fn parse_prefix_run(&mut self) -> NodeId {
        let first = self.plain_prefix().expect("a prefix operator begins a run");
        let first = (first, self.prefix_operator(first));
        // Only a run of more than one operator lists the rest.
        let mut more: Vec<(UnaryOp, u32)> = Vec::new();
        while let Some(op) = self.plain_prefix() {
            more.push((op, self.prefix_operator(op)));
        }
        let mut argument = self.parse_unary();
        for &(op, start) in more.iter().rev().chain(std::iter::once(&first)) {
            let span = Span::new(start, self.prev.end);
            if op == UnaryOp::Delete {
                self.check_delete_target(argument);
            }
            argument = self.ast.push(Node::Unary { op, argument }, span);
            self.reject_exponent_after_unary(start);
        }
        argument
    }

    /// Reads a prefix operator of a run and returns where it starts.
    fn prefix_operator(&mut self, op: UnaryOp) -> u32 {
        let start = self.bump().span().start;
        // `!function () { … }()` is the other common way to wrap a module.
        if op == UnaryOp::Not && self.lazy && self.at(Kind::Function) {
            self.likely_called = true;
        }
        start
    }

    /// Refuses `-a ** b`, which needs parentheses, the error spanning the operator to `**`.
    fn reject_exponent_after_unary(&mut self, start: u32) {
        if self.at(Kind::StarStar) {
            let span = Span::new(start, self.cur.span().end);
            self.error(span, Message::UnexpectedTokenUnaryExponentiation);
        }
    }

    /// Refuses `delete` of a variable in strict mode, and of a private field always.
    fn check_delete_target(&mut self, argument: NodeId) {
        let inner = self.unwrap_chain(argument);
        match self.ast.node(inner) {
            Node::Ident(_) if self.ctx.has(Ctx::STRICT) => {
                self.error(self.prev, Message::StrictDelete);
            }
            Node::Member { property, .. }
                if matches!(self.ast.get(property), Some(Node::PrivateName(_))) =>
            {
                self.error(self.prev, Message::DeletePrivateField);
            }
            _ => {}
        }
    }

    /// The expression inside an optional chain, or the node itself.
    fn unwrap_chain(&self, id: NodeId) -> NodeId {
        match self.ast.get(id) {
            Some(Node::OptionalChain(inner)) => inner,
            _ => id,
        }
    }

    /// `UpdateExpression`, the postfix part.
    fn parse_postfix(&mut self) -> NodeId {
        let start = self.cur.span().start;
        let argument = self.parse_lhs_expression(true);
        if !matches!(self.cur.kind(), Kind::PlusPlus | Kind::MinusMinus)
            || self.cur.newline_before()
            || self.after_arrow()
        {
            return argument;
        }
        // A line terminator between the operand and the operator means no postfix operator, and a
        // semicolon is inserted instead.
        let op = if self.at(Kind::PlusPlus) {
            UpdateOp::Inc
        } else {
            UpdateOp::Dec
        };
        let target = Span::new(start, self.prev.end);
        let position = self.cur.span().start;
        self.bump();
        self.check_simple_target(argument, target, Message::InvalidLhsInPostfixOp, false);
        let span = Span::new(self.ast.span(argument).start, self.prev.end);
        self.ast.push(
            Node::Update {
                op,
                prefix: false,
                argument,
                position,
            },
            span,
        )
    }

    /// `LeftHandSideExpression`, a primary expression with member accesses and calls.
    ///
    /// `allow_call` is off in the callee of a `new`, which distinguishes `new a.b()`, constructing
    /// `a.b` without arguments, from `new a.b` followed by a call.
    pub(super) fn parse_lhs_expression(&mut self, allow_call: bool) -> NodeId {
        let start = self.cur.span().start;
        let mut expr = if self.at(Kind::New) {
            self.parse_new()
        } else {
            self.parse_primary()
        };
        // An arrow just parsed without parentheses is no left-hand side, and what follows is not
        // its call or member.
        if self.after_arrow() {
            return expr;
        }
        let mut optional_anywhere = false;
        // The same left-leaning tree a binary chain builds, `a.b.c` a member of a member and
        // `f()()` a call of a call.
        let mut links = 0;
        loop {
            if !matches!(
                self.cur.kind(),
                Kind::Dot | Kind::QuestionDot | Kind::LBracket | Kind::LParen
            ) && !matches!(self.cur.kind(), Kind::TemplateNoSub | Kind::TemplateHead)
            {
                break;
            }
            if !self.enter_link(&mut links) {
                break;
            }
            match self.cur.kind() {
                Kind::Dot => {
                    self.bump();
                    expr = self.parse_member_tail(expr, start, false, false);
                }
                // `new a?.b` is invalid, the error pointing at the `?.`.
                Kind::QuestionDot if !allow_call => {
                    self.error_here(Message::OptionalChainingNoNew);
                    break;
                }
                Kind::QuestionDot => {
                    self.bump();
                    optional_anywhere = true;
                    expr = match self.cur.kind() {
                        // A template cannot be a link of a chain (`OptionalChainingNoTemplate`).
                        Kind::TemplateNoSub | Kind::TemplateHead => {
                            self.error_here(Message::OptionalChainingNoTemplate);
                            let quasi = self.parse_template(true);
                            let span = Span::new(start, self.prev.end);
                            self.ast
                                .push(Node::TaggedTemplate { tag: expr, quasi }, span)
                        }
                        Kind::LParen if allow_call => {
                            self.note_eval_callee(expr);
                            // After `?.` the call is placed at its `(`, as the token before is no
                            // name.
                            let position = self.cur.span().start;
                            let arguments = self.parse_arguments();
                            let span = Span::new(start, self.prev.end);
                            self.ast.push(
                                Node::Call {
                                    callee: expr,
                                    arguments,
                                    position,
                                    optional: true,
                                },
                                span,
                            )
                        }
                        Kind::LBracket => {
                            self.bump();
                            self.parse_computed_tail(expr, start, true)
                        }
                        _ => self.parse_member_tail(expr, start, false, true),
                    };
                }
                Kind::LBracket => {
                    self.bump();
                    expr = self.parse_computed_tail(expr, start, false);
                }
                Kind::LParen if allow_call => {
                    self.note_eval_callee(expr);
                    let position = self.call_position(expr);
                    let arguments = self.parse_arguments();
                    let span = Span::new(start, self.prev.end);
                    self.refuse_spread_into_native(expr, arguments);
                    expr = self.ast.push(
                        Node::Call {
                            callee: expr,
                            arguments,
                            position,
                            optional: false,
                        },
                        span,
                    );
                }
                Kind::TemplateNoSub | Kind::TemplateHead => {
                    if optional_anywhere {
                        self.error_here(Message::OptionalChainingNoTemplate);
                    }
                    let quasi = self.parse_template(true);
                    let span = Span::new(start, self.prev.end);
                    expr = self
                        .ast
                        .push(Node::TaggedTemplate { tag: expr, quasi }, span);
                }
                _ => break,
            }
        }
        self.unwind(links);
        if optional_anywhere {
            let span = Span::new(start, self.prev.end);
            expr = self.ast.push(Node::OptionalChain(expr), span);
        }
        expr
    }

    /// Records a call whose callee is written `eval`, a direct `eval` that can name any binding.
    ///
    /// The name is enough, at the cost of heap slots where it is not the real `eval`.
    fn note_eval_callee(&mut self, callee: NodeId) {
        if matches!(self.ast.get(callee), Some(Node::Ident(name)) if name == Atom::EVAL) {
            self.resolver.mention_eval();
        }
    }

    /// The `.name` or `.#name` after a dot, and the call's position for stack traces.
    fn call_position(&self, callee: NodeId) -> u32 {
        let open = self.cur.span().start;
        let span = self.ast.span(callee);
        // A callee in parentheses ends before the last token, a `)`.
        if span.end != self.prev.end {
            return open;
        }
        let name = match self.ast.get(callee) {
            Some(Node::Ident(_) | Node::Super) => return span.start,
            // A key in brackets read as a name is placed at the `(`, as a computed one.
            Some(Node::Member {
                property,
                computed: false,
                position,
                ..
            }) if position == self.ast.span(property).start => property,
            _ => return open,
        };
        match self.ast.get(name) {
            // A reserved word is a keyword to the lexer even after a dot, so no name, except
            // `super`.
            Some(Node::Ident(atom)) if !atom.is_reserved_word() || atom == Atom::SUPER => {
                self.ast.span(name).start
            }
            _ => open,
        }
    }

    fn parse_member_tail(
        &mut self,
        object: NodeId,
        start: u32,
        computed: bool,
        optional: bool,
    ) -> NodeId {
        let property = if self.at(Kind::PrivateIdent) {
            let atom = self.cur_atom();
            // An unresolvable private name is placed at the `.` before it.
            let dot = Span::new(self.prev.start, self.prev.start + 1);
            let span = self.bump().span();
            self.mention_private(atom);
            if !self.outer_privates.contains(&atom) && !self.stopped_before(span.start) {
                self.private_refs.push((atom, dot));
                if !self.ctx.has(Ctx::CLASS_BODY) {
                    let name = format!("#{}", self.word(atom));
                    self.error_with(dot, Message::InvalidPrivateFieldResolution, &name);
                }
            }
            if matches!(self.ast.get(object), Some(Node::Super)) {
                self.error(span, Message::UnexpectedPrivateField);
            }
            // A mention of the bare name, as the compiler's scopes hold it.
            self.resolver.mention(atom);
            self.ast.push(Node::PrivateName(atom), span)
        } else {
            let (atom, span) = self.parse_identifier_name();
            self.ast.push(Node::Ident(atom), span)
        };
        let span = Span::new(start, self.prev.end);
        let position = self.ast.span(property).start;
        self.ast.push(
            Node::Member {
                object,
                property,
                computed,
                optional,
                position,
            },
            span,
        )
    }

    /// The `[expr]` after an opening bracket.
    fn parse_computed_tail(&mut self, object: NodeId, start: u32, optional: bool) -> NodeId {
        // The `[` was just consumed.
        let position = self.prev.start;
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let property = self.parse_expression();
        self.ctx = outer;
        self.expect(Kind::RBracket);
        let span = Span::new(start, self.prev.end);
        // `o['key']` is read as `o.key`, a string key being the name it spells. One that looks like
        // a number stays computed, an array index or a typed array element.
        let (property, computed) = match self.ast.get(property) {
            Some(Node::Str(id)) if named_key(self.ast.text(id)) => {
                let atom = self.lexer.interner_mut().intern_ref(self.ast.text(id));
                let at = self.ast.span(property);
                (self.ast.push(Node::Ident(atom), at), false)
            }
            _ => (property, true),
        };
        self.ast.push(
            Node::Member {
                object,
                property,
                computed,
                optional,
                position,
            },
            span,
        )
    }

    /// `new C(a)`, `new new C()()` and `new.target`.
    fn parse_new(&mut self) -> NodeId {
        let start = self.cur.span().start;
        self.bump();

        if self.at(Kind::Dot) {
            self.bump();
            let property = self.parse_meta_property(start, Atom::TARGET, "new.target");
            if !self.ctx.has(Ctx::NEW_TARGET) {
                self.error(self.prev, Message::UnexpectedNewTarget);
            }
            let whole = Span::new(start, self.prev.end);
            self.resolver.mention_new_target();
            return self.ast.push(
                Node::MetaProperty {
                    meta: Atom::NEW,
                    property,
                },
                whole,
            );
        }

        // The callee of a `new` stops before a call, so `new f()` is one construction, not one of
        // `f()`'s result. A nested `new` is parsed by recursion, each counting as a level.
        if !self.enter() {
            let span = self.cur.span();
            self.bump();
            return self.ast.push(Node::Null, span);
        }
        let callee = self.parse_lhs_expression(false);
        self.leave();
        // `new super()` is invalid, `super()` is a call or nothing.
        if matches!(self.ast.get(callee), Some(Node::Super)) && self.at(Kind::LParen) {
            self.error_at_node(callee, Message::UnexpectedSuper);
        }
        // `new import("m")` is refused, as a dynamic import is a call expression.
        let mut base = callee;
        loop {
            if self.ast.is_parenthesized(base) {
                break;
            }
            match self.ast.get(base) {
                Some(Node::ImportCall { .. }) => {
                    let end = self.ast.span(base).end;
                    self.error(Span::new(end - 1, end), Message::ImportCallNotNewExpression);
                    break;
                }
                Some(Node::Member { object, .. }) => base = object,
                _ => break,
            }
        }
        let arguments = if self.at(Kind::LParen) {
            self.parse_arguments()
        } else {
            NodeList::EMPTY
        };
        let span = Span::new(start, self.prev.end);
        self.ast.push(Node::New { callee, arguments }, span)
    }

    /// The name after `new.` or `import.`, refused if escaped.
    fn parse_meta_property(&mut self, start: u32, name: Atom, full: &str) -> Atom {
        if !self.at(Kind::Ident) || self.cur_atom() != name {
            self.unexpected();
            if self.at(Kind::Ident) || self.cur.kind().is_reserved_word() {
                self.bump();
            }
            return Atom::EMPTY;
        }
        if self.bump().escaped() {
            self.error_with(
                Span::new(start, self.prev.end),
                Message::InvalidEscapedMetaProperty,
                full,
            );
        }
        name
    }

    /// Refuses a spread in a native's call, `%Foo(...xs)`.
    fn refuse_spread_into_native(&mut self, callee: NodeId, arguments: NodeList) {
        if !crate::natives_allowed() {
            return;
        }
        let Some(Node::Ident(name)) = self.ast.get(callee) else {
            return;
        };
        if !self
            .lexer
            .interner()
            .resolve_ascii(name)
            .is_some_and(|text| text.starts_with('%'))
        {
            return;
        }
        if let Some(&spread) = self
            .ast
            .list(arguments)
            .iter()
            .find(|&&id| matches!(self.ast.get(id), Some(Node::Spread(_))))
        {
            self.error(
                self.ast.span(spread),
                "Intrinsic calls do not support spread arguments",
            );
        }
    }

    pub(super) fn parse_arguments(&mut self) -> NodeList {
        self.expect(Kind::LParen);
        let mut spread_comma = Span::default();
        let mut spread_default = Span::default();
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let args = self.list_mark();
        while !self.at(Kind::RParen) {
            if self.at(Kind::DotDotDot) {
                let start = self.bump().span().start;
                let argument = self.parse_assignment();
                if matches!(self.ast.node(argument), Node::Assign { .. }) {
                    spread_default = self.prev;
                }
                let span = Span::new(start, self.prev.end);
                let id = self.ast.push(Node::Spread(argument), span);
                self.list.push(id);
                // A call may write `f(...xs,)`, but the same text as arrow parameters may not.
                // Which it is is not known yet, so the comma is recorded for later.
                if self.at(Kind::Comma) && spread_comma.is_empty() {
                    spread_comma = self.cur.span();
                }
            } else {
                let argument = self.parse_assignment();
                self.list.push(argument);
            }
            if !self.eat(Kind::Comma) {
                break;
            }
        }
        self.ctx = outer;
        self.spread_comma = spread_comma;
        self.spread_default = spread_default;
        if !self.eat(Kind::RParen) {
            self.error(self.prev, Message::UnterminatedArgList);
        }
        // The most arguments a call takes, the receiver included.
        if self.list.len() - args + 1 > super::MAX_ARGUMENTS {
            self.error(self.prev, Message::TooManyArguments);
        }
        self.finish_list(args)
    }

    /// `PrimaryExpression`.
    fn parse_primary(&mut self) -> NodeId {
        match self.cur.kind() {
            Kind::Num => {
                let value = self.cur_number();
                self.legacy_octal();
                let token = self.bump();
                self.push_number(value, token.span())
            }
            Kind::BigInt => {
                let radix = self.cur_radix();
                let digits = self.take_text();
                let token = self.bump();
                let id = self.push_literal(&digits);
                self.ast.push(Node::BigInt(id, radix), token.span())
            }
            Kind::Str => {
                let text = self.take_text();
                self.legacy_octal();
                let token = self.bump();
                let id = self.push_literal(&text);
                self.ast.push(Node::Str(id), token.span())
            }
            Kind::True | Kind::False => {
                let value = self.at(Kind::True);
                let span = self.bump().span();
                self.ast.push(Node::Bool(value), span)
            }
            Kind::Null => {
                let span = self.bump().span();
                self.ast.push(Node::Null, span)
            }
            Kind::This => {
                let span = self.bump().span();
                self.resolver.mention_this();
                self.ast.push(Node::This, span)
            }
            Kind::LBracket => self.parse_array_literal(),
            Kind::LBrace => self.parse_object_literal(),
            Kind::LParen => self.parse_paren_or_arrow(),
            Kind::TemplateNoSub | Kind::TemplateHead => self.parse_template(false),
            Kind::Function => self.parse_function_expression(false),
            Kind::Class => self.parse_class_expression(),
            Kind::Super => self.parse_super(),
            Kind::Import => self.parse_import_expression(),
            // A `/` here can only be a regular expression, since a division needs a left operand.
            Kind::Slash | Kind::SlashEq => self.parse_regex(),
            // As can a `%` under `--allow-natives-syntax`, where it starts a native's name.
            Kind::Percent if self.rescan_native() => self.parse_primary(),
            Kind::PrivateIdent => {
                // `#x in obj` is the one place a private name stands alone. An unresolved one is
                // placed before it.
                let atom = self.cur_atom();
                let before = Span::new(self.prev.start, self.prev.start + 1);
                let token = self.cur;
                self.bump();
                self.mention_private(atom);
                if !self.outer_privates.contains(&atom) && !self.stopped_before(token.span().start)
                {
                    self.private_refs.push((atom, before));
                    if !self.ctx.has(Ctx::CLASS_BODY) {
                        let name = format!("#{}", self.word(atom));
                        self.error_with(before, Message::InvalidPrivateFieldResolution, &name);
                    }
                }
                // An `in` that is no operator here, as in a `for` head, cannot follow it.
                if !self.at(Kind::In) || !self.ctx.has(Ctx::ALLOW_IN) {
                    self.unexpected_token(token, atom);
                }
                self.resolver.mention(atom);
                self.ast.push(Node::PrivateName(atom), token.span())
            }
            Kind::Ident => {
                // `async function` continues through member access and operators like any primary
                // expression.
                if self.at_contextual(Atom::ASYNC) {
                    let next = self.peek();
                    if next.kind() == Kind::Function && !next.newline_before() {
                        return self.parse_function_expression(true);
                    }
                }
                let (atom, span) = self.parse_identifier_reference();
                self.resolver.mention(atom);
                self.ast.push(Node::Ident(atom), span)
            }
            _ => {
                self.unexpected();
                let span = self.cur.span();
                // Consume it, so a caller in a loop cannot spin on the same token.
                if !self.at(Kind::Eof) {
                    self.bump();
                }
                self.ast.push(Node::Null, span)
            }
        }
    }

    /// Reports a legacy octal in strict code, placed by [`Lexer::note`].
    ///
    /// [`Lexer::note`]: crate::lex::Lexer::note
    pub(super) fn legacy_octal(&mut self) {
        if self.ctx.has(Ctx::STRICT) && self.cur.flags().contains(TokenFlags::LEGACY_OCTAL) {
            let (span, message) = self.lexer.note();
            self.error(span, message);
        }
    }

    /// Stores a numeric literal, inline if it fits.
    fn push_number(&mut self, value: f64, span: Span) -> NodeId {
        // `as` saturates an out-of-range float, so the round trip proves it fits.
        let small = value as i32;
        if f64::from(small) == value && value.is_sign_positive() {
            return self.ast.push(Node::SmallInt(small), span);
        }
        let id = self.ast.push_number(value);
        self.ast.push(Node::Number(id), span)
    }

    /// Reads a `%` starting a primary expression as a native's name, where natives are allowed.
    fn rescan_native(&mut self) -> bool {
        if !crate::natives_allowed() {
            return false;
        }
        let Some(token) = self.lexer.rescan_as_native(self.cur) else {
            return false;
        };
        self.replace_current(token);
        true
    }

    /// A regular expression literal, with its flags and pattern checked.
    ///
    /// A bad flag is refused at the `/`, `u` with `v` and a bad pattern at the literal.
    fn parse_regex(&mut self) -> NodeId {
        let slash = self.cur.span();
        let token = self.lexer.rescan_as_regex(self.cur);
        let (pattern_span, flags_span) = self.lexer.regex_parts(token.span());
        let pattern_text = self.lexer.slice(pattern_span);
        let flags_text = self.lexer.slice(flags_span);

        // Both are checked here, not by the regular expression compiler, since both are syntax
        // errors. `/x/gg` and `/a{2,1}/` do not parse.
        if let Ok(flags) = crate::regexp::Flags::parse(&String::from_utf8_lossy(flags_text)) {
            let errors = crate::regexp::check(pattern_text, flags, self.lexer.interner_mut());
            match errors.first() {
                // A stack overflow, whatever the parser was reading.
                Some(error) if error.is_stack_overflow() => {
                    self.lexer.errors.overflow(token.span());
                }
                Some(error) => {
                    let pattern = String::from_utf8_lossy(pattern_text);
                    let letters = String::from_utf8_lossy(flags_text);
                    let message =
                        Message::MalformedRegExp.format(&[&pattern, &letters, error.message()]);
                    self.error(token.span(), message);
                }
                None => {}
            }
        } else {
            let mut seen = 0u32;
            let letters_read = flags_text.iter().all(|&letter| {
                let bit = b"dgimsuvy"
                    .iter()
                    .position(|&flag| flag == letter)
                    .map_or(0, |at| 1 << at);
                let fresh = bit != 0 && seen & bit == 0;
                seen |= bit;
                fresh
            });
            let span = if letters_read { token.span() } else { slash };
            self.error(span, Message::MalformedRegExpFlags);
        }

        // The source's own bytes where they are ASCII, as they nearly always are.
        let owned = |bytes: &[u8]| (!bytes.is_ascii()).then(|| Text::from_wtf8(bytes));
        let (pattern_made, flags_made) = (owned(pattern_text), owned(flags_text));
        // Put the rescanned token in place and move past it.
        self.replace_current(token);
        self.bump();
        let pattern = self.push_text(
            pattern_made
                .as_ref()
                .map_or(TextRef::Latin1(pattern_text), Text::as_ref),
        );
        let flags = self.push_text(
            flags_made
                .as_ref()
                .map_or(TextRef::Latin1(flags_text), Text::as_ref),
        );
        self.ast.push(Node::Regex(pattern, flags), token.span())
    }

    /// `super`, a method's property access or a derived constructor's call.
    ///
    /// Anywhere else it is unexpected at the keyword.
    fn parse_super(&mut self) -> NodeId {
        let span = self.bump().span();
        self.resolver.mention_super(self.at(Kind::LParen));
        let node = self.ast.push(Node::Super, span);
        let allowed = match self.cur.kind() {
            Kind::LParen => self.ctx.has(Ctx::SUPER_CALL),
            Kind::Dot | Kind::LBracket => self.ctx.has(Ctx::SUPER_PROPERTY),
            _ => false,
        };
        if !allowed {
            self.error(span, Message::UnexpectedSuper);
        }
        node
    }

    /// `import(…)`, with its phases, and `import.meta`.
    fn parse_import_expression(&mut self) -> NodeId {
        let start = self.cur.span().start;
        let keyword = self.bump().span();
        let mut phase = ImportPhase::Evaluation;
        if self.eat(Kind::Dot) {
            let phased = self.at(Kind::Ident)
                && !self.cur.escaped()
                && matches!(self.cur_atom(), Atom::DEFER | Atom::SOURCE);
            if phased {
                phase = if self.cur_atom() == Atom::DEFER {
                    ImportPhase::Defer
                } else {
                    ImportPhase::Source
                };
                self.bump();
            } else {
                let property = self.parse_meta_property(start, Atom::META, "import.meta");
                if !self.ctx.has(Ctx::MODULE) {
                    self.error(self.prev, Message::ImportMetaOutsideModule);
                }
                let whole = Span::new(start, self.prev.end);
                return self.ast.push(
                    Node::MetaProperty {
                        meta: Atom::IMPORT,
                        property,
                    },
                    whole,
                );
            }
        }
        if !self.at(Kind::LParen) {
            if self.ctx.has(Ctx::MODULE) {
                self.unexpected();
            } else {
                self.error(keyword, Message::ImportOutsideModule);
            }
        }
        self.expect(Kind::LParen);
        if self.at(Kind::RParen) {
            self.error(self.prev, Message::ImportMissingSpecifier);
        }
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let source = self.parse_assignment();
        let mut options = NodeId::NONE;
        if phase != ImportPhase::Source && self.eat(Kind::Comma) && !self.at(Kind::RParen) {
            options = self.parse_assignment();
            self.eat(Kind::Comma);
        }
        self.ctx = outer;
        self.expect(Kind::RParen);
        let span = Span::new(start, self.prev.end);
        self.ast.push(
            Node::ImportCall {
                source,
                options,
                phase,
            },
            span,
        )
    }

    /// `[1, , ...rest]`.
    fn parse_array_literal(&mut self) -> NodeId {
        let start = self.bump().span().start;
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        // Every element could still be in a pattern, so the depth is raised for the whole literal.
        self.cover_depth += 1;
        let elements = self.list_mark();
        let read = self.ast.mark();
        let mut refused = None;
        let mut forgot = false;
        let mut rest_then_comma = false;
        while !self.at(Kind::RBracket) && !self.at(Kind::Eof) {
            if self.at(Kind::Comma) {
                // A hole. `[,]` and `[1,]` both have one element. The difference is whether the
                // comma came first.
                self.bump();
                self.list.push(NodeId::NONE);
                continue;
            }
            if self.at(Kind::DotDotDot) {
                let spread_start = self.bump().span().start;
                let argument = self.parse_assignment_cover();
                let span = Span::new(spread_start, self.prev.end);
                let spread = self.ast.push(Node::Spread(argument), span);
                self.list.push(spread);
                rest_then_comma |= self.at(Kind::Comma);
            } else if self.cur.kind() == Kind::Num
                && !self.cur.flags().contains(TokenFlags::LEGACY_OCTAL)
                && self.lexer.byte_at(self.cur.span().end) == Some(b',')
            {
                self.number_run();
            } else {
                let element = self.parse_assignment_cover();
                self.list.push(element);
            }
            if self.dropping {
                forgot |= self.literal_read(elements, read, &mut refused);
            }
            if !self.eat(Kind::Comma) {
                break;
            }
        }
        self.cover_depth -= 1;
        self.ctx = outer;
        self.expect(Kind::RBracket);
        let span = Span::new(start, self.prev.end);
        if let Some(refused) = refused
            && (forgot || !self.at_target_end())
        {
            self.list.truncate(elements);
            return self.ast.push(Node::Null, refused);
        }
        let list = self.finish_list(elements);
        let id = self.ast.push(Node::Array(list), span);
        if rest_then_comma {
            self.rest_then_comma.insert(id);
        }
        id
    }

    /// What a literal in a dropped body keeps once an element is a value.
    ///
    /// Nothing, since no pattern can reuse it, or a `null` where it is refused as one
    /// ([`Parser::target_refusal`]). One that turns out a target is kept
    /// ([`Parser::at_target_end`]).
    #[inline]
    fn literal_read(
        &mut self,
        elements: usize,
        read: crate::ast::AstMark,
        refused: &mut Option<Span>,
    ) -> bool {
        if refused.is_none() {
            let element = self.list[self.list.len() - 1];
            if self.may_be_target(element) {
                return false;
            }
            *refused = Some(self.target_refusal(element));
        }
        if self.ast.grown_since(read) > 1024 {
            self.list.truncate(elements);
            self.forget_after(read);
            return true;
        }
        false
    }

    /// Where a literal's element parsed as a pattern is refused.
    fn target_refusal(&self, element: NodeId) -> Span {
        match self.ast.node(element) {
            Node::Property { key, kind, .. } if kind != PropKind::Init => {
                Span::new(self.ast.span(element).start, self.ast.span(key).end)
            }
            Node::Property { value, .. } => self.ast.span(value),
            Node::Spread(argument) => self.ast.span(argument),
            _ => self.ast.span(element),
        }
    }

    /// Whether the token after a literal makes it a target, an `=`, `in` or `of`.
    fn at_target_end(&self) -> bool {
        self.at(Kind::Eq) || self.at(Kind::In) || self.at_contextual(Atom::OF)
    }

    /// Whether an element of a literal could be part of a pattern.
    fn may_be_target(&self, element: NodeId) -> bool {
        if element.is_none() {
            return true;
        }
        match self.ast.node(element) {
            Node::SmallInt(_)
            | Node::Number(_)
            | Node::Str(_)
            | Node::BigInt(..)
            | Node::Bool(_)
            | Node::Null
            | Node::Regex(..)
            | Node::Template { .. }
            | Node::This
            | Node::Unary { .. }
            | Node::Binary { .. }
            | Node::Update { .. } => false,
            Node::Property { kind, value, .. } => {
                kind == PropKind::Init && self.may_be_target(value)
            }
            _ => true,
        }
    }

    /// A run of plain numbers in an array literal, as in minified data tables.
    ///
    /// Each after the first is read straight from the text ([`Lexer::plain_number_after_comma`]),
    /// without a token or grammar in between.
    ///
    /// [`Lexer::plain_number_after_comma`]: crate::Lexer::plain_number_after_comma
    fn number_run(&mut self) {
        let first = self.push_number(self.cur_number(), self.cur.span());
        self.list.push(first);
        let file = !self.dropping;
        while let Some((value, span)) = self.lexer.plain_number_after_comma(self.cur.span().end) {
            self.cur = Token::new(Kind::Num, TokenFlags::empty(), span);
            if file {
                let id = self.push_number(value, span);
                self.list.push(id);
            }
        }
        self.bump();
    }

    /// `{ a: 1, b, [c]: d, get e() {}, ...f }`.
    fn parse_object_literal(&mut self) -> NodeId {
        let start = self.bump().span().start;
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        self.cover_depth += 1;
        let members = self.list_mark();
        let read = self.ast.mark();
        let mut refused = None;
        let mut forgot = false;
        let mut rest_then_comma = false;
        let mut proto_span: Option<Span> = None;
        // A duplicate `__proto__` waits until the parse ends, as it is an error only for a literal.
        let mut duplicate_proto: Option<Span> = None;
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            if self.at(Kind::DotDotDot) {
                let spread_start = self.bump().span().start;
                let argument = self.parse_assignment_cover();
                let span = Span::new(spread_start, self.prev.end);
                let spread = self.ast.push(Node::Spread(argument), span);
                self.list.push(spread);
                rest_then_comma |= self.at(Kind::Comma);
            } else {
                let member = self.parse_object_member(&mut proto_span, &mut duplicate_proto);
                self.list.push(member);
            }
            if self.dropping {
                forgot |= self.literal_read(members, read, &mut refused);
            }
            if !self.eat(Kind::Comma) {
                break;
            }
        }
        self.cover_depth -= 1;
        self.ctx = outer;
        self.expect(Kind::RBrace);
        let span = Span::new(start, self.prev.end);
        if let Some(refused) = refused
            && (forgot || !self.at_target_end())
        {
            self.list.truncate(members);
            // No pattern can withdraw the error now.
            if let Some(at) = duplicate_proto {
                self.error(at, Message::DuplicateProto);
            }
            return self.ast.push(Node::Null, refused);
        }
        let list = self.finish_list(members);
        let id = self.ast.push(Node::Object(list), span);
        if rest_then_comma {
            self.rest_then_comma.insert(id);
        }
        if let Some(span) = duplicate_proto {
            self.duplicate_proto.insert(id, span);
        }
        id
    }

    /// One member of an object literal.
    fn parse_object_member(
        &mut self,
        proto_span: &mut Option<Span>,
        duplicate: &mut Option<Span>,
    ) -> NodeId {
        let start = self.cur.span().start;

        // `get`, `set`, `async` and `*` introduce a method, unless the next token shows the word
        // was the property name, as in `{ get: 1 }` or `{ async }`.
        if let Some(member) = self.try_parse_method_member(start) {
            return member;
        }

        let (key_token, key_word) = (self.cur, self.cur_atom());
        let (key, computed, key_atom) = self.parse_property_key();

        if self.eat(Kind::Colon) {
            let value = self.parse_assignment_cover();
            // `{__proto__: a, __proto__: b}` is an error only in exactly this form. A computed key,
            // a shorthand or a method named `__proto__` is fine.
            if !computed && key_atom == Atom::DUNDER_PROTO {
                let span = self.ast.span(key);
                if proto_span.is_some() {
                    duplicate.get_or_insert(span);
                } else {
                    *proto_span = Some(span);
                }
            }
            let span = Span::new(start, self.prev.end);
            let kind = PropKind::Init;
            return self.ast.push(
                Node::Property {
                    key,
                    value,
                    kind,
                    computed,
                    shorthand: false,
                },
                span,
            );
        }

        if self.at(Kind::LParen) {
            let func =
                self.parse_method_with_shape(key_atom, start, super::func::MethodShape::default());
            let span = Span::new(start, self.prev.end);
            let kind = PropKind::Method;
            return self.ast.push(
                Node::Property {
                    key,
                    value: func,
                    kind,
                    computed,
                    shorthand: false,
                },
                span,
            );
        }

        // A shorthand, `{ a }` and the cover grammar's `{ a = 1 }`, the key followed only by `,`,
        // `}` or `=`.
        if !matches!(self.cur.kind(), Kind::Comma | Kind::RBrace | Kind::Eq) {
            self.unexpected();
        } else if computed {
            self.error_with(self.prev, Message::UnexpectedToken, "[");
        } else if key_token.kind() == Kind::Ident {
            self.check_name(key_word, key_token);
        } else {
            self.unexpected_token(key_token, key_word);
        }
        let name_span = self.ast.span(key);
        let value = self.ast.push(Node::Ident(key_atom), name_span);
        self.resolver.mention(key_atom);
        if self.at(Kind::Eq) {
            self.bump();
            let default = self.parse_assignment();
            if self.pending.shorthand_init.is_empty() {
                self.pending.shorthand_init = Span::new(start, self.prev.end);
            }
            let span = Span::new(start, self.prev.end);
            let pattern = self.ast.push(
                Node::AssignPattern {
                    left: value,
                    right: default,
                },
                span,
            );
            let kind = PropKind::Init;
            return self.ast.push(
                Node::Property {
                    key,
                    value: pattern,
                    kind,
                    computed,
                    shorthand: true,
                },
                span,
            );
        }
        let span = Span::new(start, self.prev.end);
        let kind = PropKind::Init;
        self.ast.push(
            Node::Property {
                key,
                value,
                kind,
                computed,
                shorthand: true,
            },
            span,
        )
    }

    /// A property name in any of its four forms.
    ///
    /// Returns the key node, whether it was computed, and for the three that have one, the atom the
    /// name interns to, which the duplicate and `__proto__` checks compare.
    pub(super) fn parse_property_key(&mut self) -> (NodeId, bool, Atom) {
        match self.cur.kind() {
            Kind::LBracket => {
                self.bump();
                let outer = self.ctx;
                self.ctx = self.ctx.with(Ctx::ALLOW_IN);
                let key = self.parse_assignment();
                self.ctx = outer;
                self.expect(Kind::RBracket);
                (key, true, Atom::EMPTY)
            }
            Kind::Str => {
                let text = self.take_text();
                self.legacy_octal();
                let token = self.bump();
                let atom = {
                    let view = self.lexer.literal(&text);
                    self.lexer.interner_mut().intern_ref(view)
                };
                let id = self.push_literal(&text);
                (self.ast.push(Node::Str(id), token.span()), false, atom)
            }
            Kind::Num => {
                let value = self.cur_number();
                self.legacy_octal();
                let token = self.bump();
                // The key is the number's string form, so `{1: a, 1.0: b}` is a duplicate, both
                // naming `"1"`.
                let atom = self.intern_number_key(value);
                (self.push_number(value, token.span()), false, atom)
            }
            Kind::BigInt => {
                let radix = self.cur_radix();
                let digits = self.take_text();
                let token = self.bump();
                let atom = {
                    let view = self.lexer.literal(&digits);
                    self.lexer.interner_mut().intern_ref(view)
                };
                let id = self.push_literal(&digits);
                let _ = radix;
                (
                    self.ast.push(Node::BigInt(id, radix), token.span()),
                    false,
                    atom,
                )
            }
            // No name in an object literal, reported there and skipped as one, so what follows
            // parses as after a name.
            Kind::PrivateIdent => {
                self.unexpected();
                let atom = self.cur_atom();
                let span = self.bump().span();
                (self.ast.push(Node::Ident(atom), span), false, atom)
            }
            _ => {
                let (atom, span) = self.parse_identifier_name();
                (self.ast.push(Node::Ident(atom), span), false, atom)
            }
        }
    }

    /// The atom for a numeric property key, the number's `ToString`.
    fn intern_number_key(&mut self, value: f64) -> Atom {
        // Only integers matter for the duplicate checks, and only for them is cheap formatting
        // exact.
        let text = if value.fract() == 0.0 && value.abs() < 1e21 {
            format!("{value:.0}")
        } else {
            format!("{value}")
        };
        self.lexer.interner_mut().intern(&text)
    }

    /// `` `a${b}c` ``.
    pub(super) fn parse_template(&mut self, tagged: bool) -> NodeId {
        if tagged {
            self.ast.note_tagged_template();
        }
        let start = self.cur.span().start;
        let mut quasis = Vec::new();
        let mut exprs = Vec::new();

        let mut token = self.cur;
        loop {
            let cooked = if token.flags().contains(TokenFlags::BAD_ESCAPE) {
                // Only a tag sees the raw text, so only a tagged template may have a part without a
                // cooked value.
                if !tagged {
                    let (span, message) = self.lexer.note();
                    self.error(span, message);
                }
                StrId::NONE
            } else {
                let text = self.take_text();
                self.push_literal(&text)
            };
            let raw_text = self.lexer.template_raw(token.kind(), token.span());
            let raw = self.push_literal(&raw_text);
            quasis.push(
                self.ast
                    .push(Node::TemplateElement { cooked, raw }, token.span()),
            );

            if matches!(token.kind(), Kind::TemplateNoSub | Kind::TemplateTail) {
                self.bump();
                break;
            }

            // Past the `${`.
            self.bump();
            let expression_start = self.cur.span().start;
            let outer = self.ctx;
            self.ctx = self.ctx.with(Ctx::ALLOW_IN);
            exprs.push(self.parse_expression());
            self.ctx = outer;

            // A substitution not ending at its `}` is reported from its start to the token that is
            // not the `}`.
            if !self.at(Kind::RBrace) {
                let span = Span::new(expression_start, self.cur.span().start);
                self.error(span, Message::UnterminatedTemplateExpr);
                break;
            }
            // The `}` is read again. As a token it closes a block, here it resumes a template,
            // which only the parser knows.
            token = self.lexer.rescan_template_part(self.cur);
            self.replace_current(token);
        }

        let quasis = self.ast.push_list(&quasis);
        let exprs = self.ast.push_list(&exprs);
        let span = Span::new(start, self.prev.end);
        self.ast.push(Node::Template { quasis, exprs }, span)
    }

    /// `yield`, `yield x` or `yield* x`.
    ///
    /// Escaped it is still the operator, refused as an escaped keyword, and a parameter's default
    /// may not contain one.
    fn parse_yield(&mut self) -> NodeId {
        let token = self.bump();
        let start = token.span().start;
        if self.in_params {
            self.error(token.span(), Message::YieldInParameter);
        }
        if token.escaped() {
            self.error(token.span(), Message::InvalidEscapedReservedWord);
        }
        // `yield\n* x` is a `yield` followed by a statement starting with `*`, which does not
        // exist. The newline ends the expression before the `*` makes it a delegation.
        let delegate = !self.cur.newline_before() && self.eat(Kind::Star);
        // `yield\n x` yields nothing and then evaluates `x`, as the newline ends the expression.
        let argument = if delegate {
            self.parse_assignment()
        } else if self.cur.newline_before() || !self.starts_expression() {
            NodeId::NONE
        } else {
            self.parse_assignment()
        };
        let span = Span::new(start, self.prev.end);
        self.yield_seen = token.span();
        self.ast.push(Node::Yield { argument, delegate }, span)
    }

    /// Whether the current token could start an expression.
    ///
    /// Used only where an operand is optional, after `yield` and `return`, so it errs toward
    /// `false` for anything that could also end a statement.
    pub(super) fn starts_expression(&self) -> bool {
        match self.cur.kind() {
            Kind::Eof
            | Kind::RBrace
            | Kind::RParen
            | Kind::RBracket
            | Kind::Semi
            | Kind::Comma
            | Kind::Colon
            | Kind::In
            | Kind::Instanceof => false,
            // `return /=/.test(a)`, where an operand may start, `/=` starts a regex.
            Kind::SlashEq => true,
            kind if kind.is_assign_op() => false,
            _ => true,
        }
    }

    /// Checks a target of `op=`, `++` or `--`, which must be a reference.
    ///
    /// `f() = 1` stays a runtime `ReferenceError` in sloppy code, as old code needs, but logical
    /// assignments and strict code refuse it at once.
    fn check_simple_target(&mut self, id: NodeId, span: Span, message: Message, logical: bool) {
        match self.ast.node(id) {
            Node::Ident(atom) => {
                if self.ctx.has(Ctx::STRICT) && matches!(atom, Atom::EVAL | Atom::ARGUMENTS) {
                    self.error(span, Message::StrictEvalArguments);
                }
                self.resolver.assign(atom);
            }
            Node::Member {
                optional: false, ..
            } => {}
            Node::Call {
                optional: false, ..
            } => {
                if logical || self.ctx.has(Ctx::STRICT) {
                    self.error(span, message);
                }
            }
            _ => self.error(span, message),
        }
    }

    /// Rewrites an expression in place as an assignment or `for` head target.
    ///
    /// An array or object literal becomes a pattern, anything else must be a reference.
    pub(super) fn reinterpret_as_target(&mut self, id: NodeId, span: Span, for_each: bool) {
        match self.ast.node(id) {
            Node::Array(_) | Node::ArrayPattern(_) | Node::Object(_) | Node::ObjectPattern(_) => {
                if self.ast.is_parenthesized(id) {
                    let message = if for_each {
                        Message::InvalidDestructuringTarget
                    } else {
                        Message::InvalidLhsInAssignment
                    };
                    self.error(span, message);
                }
                self.reinterpret_as_pattern(id);
            }
            _ => {
                let message = if for_each {
                    Message::InvalidLhsInFor
                } else {
                    Message::InvalidLhsInAssignment
                };
                self.check_simple_target(id, span, message, false);
            }
        }
    }

    /// Rewrites an array or object literal in place as a pattern.
    fn reinterpret_as_pattern(&mut self, id: NodeId) {
        // Turning a literal into a pattern makes a `{a = 1}` inside it valid, so the note is
        // settled here, not at the assignment.
        self.pending.settle(self.ast.span(id));
        let trailing_comma = self.rest_then_comma.contains(&id);
        match self.ast.node(id) {
            Node::Array(list) | Node::ArrayPattern(list) => {
                let children: Vec<NodeId> = self.ast.list(list).to_vec();
                for (n, &child) in children.iter().enumerate() {
                    if child.is_none() {
                        continue;
                    }
                    // Already a rest element, when a pattern is rewritten again, as `[[...x] = v] =
                    // w` rewrote the inner one at its own `=`.
                    if let Node::Spread(argument) | Node::RestElement(argument) =
                        self.ast.node(child)
                    {
                        self.pattern_element(argument);
                        let rest =
                            Span::new(self.ast.span(child).start, self.ast.span(argument).end);
                        if matches!(self.ast.get(argument), Some(Node::AssignPattern { .. })) {
                            self.error(rest, Message::InvalidDestructuringTarget);
                        }
                        if n + 1 != children.len() || trailing_comma {
                            self.error(rest, Message::ElementAfterRest);
                        }
                        self.ast.replace(child, Node::RestElement(argument));
                    } else {
                        self.pattern_element(child);
                    }
                }
                self.ast.replace(id, Node::ArrayPattern(list));
            }
            Node::Object(list) | Node::ObjectPattern(list) => {
                // A pattern may name `__proto__` twice, only a literal may not.
                self.duplicate_proto.remove(&id);
                let children: Vec<NodeId> = self.ast.list(list).to_vec();
                for (n, &child) in children.iter().enumerate() {
                    match self.ast.node(child) {
                        Node::Spread(argument) | Node::RestElement(argument) => {
                            // `{...a.b} = c` is valid and `{...[a]} = c` is not, the rest parsed as
                            // an element first.
                            let reference = match self.ast.node(argument) {
                                Node::Ident(atom) => {
                                    self.resolver.assign(atom);
                                    !self.ctx.has(Ctx::STRICT)
                                        || !matches!(atom, Atom::EVAL | Atom::ARGUMENTS)
                                }
                                Node::Member { optional, .. } => !optional,
                                _ => false,
                            };
                            if !reference {
                                let shaped = matches!(
                                    self.ast.node(argument),
                                    Node::Array(_)
                                        | Node::ArrayPattern(_)
                                        | Node::Object(_)
                                        | Node::ObjectPattern(_)
                                        | Node::Assign { .. }
                                        | Node::AssignPattern { .. }
                                );
                                let message = if shaped && !self.ast.is_parenthesized(argument) {
                                    Message::InvalidRestAssignmentPattern
                                } else {
                                    Message::InvalidDestructuringTarget
                                };
                                self.error_at_node(argument, message);
                            }
                            if n + 1 != children.len() || trailing_comma {
                                self.error_at_node(argument, Message::ElementAfterRest);
                            }
                            self.ast.replace(child, Node::RestElement(argument));
                        }
                        Node::Property {
                            key,
                            value,
                            kind,
                            computed,
                            shorthand,
                        } => {
                            // A method is no target, reported from its first token to the end of
                            // its name.
                            if kind != PropKind::Init {
                                let span =
                                    Span::new(self.ast.span(child).start, self.ast.span(key).end);
                                self.error(span, Message::InvalidDestructuringTarget);
                            } else if shorthand && let Node::Ident(atom) = self.ast.node(value) {
                                if self.ctx.has(Ctx::STRICT)
                                    && matches!(atom, Atom::EVAL | Atom::ARGUMENTS)
                                {
                                    self.error_at_node(value, Message::StrictEvalArguments);
                                }
                                self.resolver.assign(atom);
                            } else {
                                self.pattern_element(value);
                            }
                            let node = Node::Property {
                                key,
                                value,
                                kind,
                                computed,
                                shorthand,
                            };
                            self.ast.replace(child, node);
                        }
                        _ => self.error_at_node(child, Message::InvalidDestructuringTarget),
                    }
                }
                self.ast.replace(id, Node::ObjectPattern(list));
            }
            _ => {}
        }
    }

    /// One element of a pattern.
    ///
    /// A reference or a nested pattern, possibly with a default. Anything else, parenthesized or
    /// not, is no target.
    fn pattern_element(&mut self, id: NodeId) {
        let parenthesized = self.ast.is_parenthesized(id);
        match self.ast.node(id) {
            Node::Array(_) | Node::ArrayPattern(_) | Node::Object(_) | Node::ObjectPattern(_) => {
                if parenthesized {
                    self.error_at_node(id, Message::InvalidDestructuringTarget);
                }
                self.reinterpret_as_pattern(id);
            }
            // `[a = 1] = b`, the default being a pattern, so a call there is no runtime error.
            Node::Assign {
                op: AssignOp::Assign,
                target,
                value,
                ..
            } => {
                if parenthesized {
                    self.error_at_node(id, Message::InvalidDestructuringTarget);
                }
                self.pattern_element(target);
                self.ast.replace(
                    id,
                    Node::AssignPattern {
                        left: target,
                        right: value,
                    },
                );
            }
            // A shorthand with a default, `{a = 1}`, which was a pattern all along.
            Node::AssignPattern { left, .. } => {
                if let Node::Ident(atom) = self.ast.node(left) {
                    if self.ctx.has(Ctx::STRICT) && matches!(atom, Atom::EVAL | Atom::ARGUMENTS) {
                        self.error_at_node(left, Message::StrictEvalArguments);
                    }
                    self.resolver.assign(atom);
                }
            }
            Node::Ident(atom) => {
                if self.ctx.has(Ctx::STRICT) && matches!(atom, Atom::EVAL | Atom::ARGUMENTS) {
                    self.error_at_node(id, Message::InvalidDestructuringTarget);
                }
                self.resolver.assign(atom);
            }
            Node::Member {
                optional: false, ..
            } => {}
            _ => self.error_at_node(id, Message::InvalidDestructuringTarget),
        }
    }
}

/// Either kind of infix operator, so the precedence table holds one type.
#[derive(Clone, Copy)]
enum BinOrLogical {
    Binary(BinaryOp),
    Logical(LogicalOp),
}

/// The assignment operator a token spells, if any.
fn assign_op(kind: Kind) -> Option<AssignOp> {
    Some(match kind {
        Kind::Eq => AssignOp::Assign,
        Kind::PlusEq => AssignOp::Add,
        Kind::MinusEq => AssignOp::Sub,
        Kind::StarEq => AssignOp::Mul,
        Kind::SlashEq => AssignOp::Div,
        Kind::PercentEq => AssignOp::Rem,
        Kind::StarStarEq => AssignOp::Pow,
        Kind::ShlEq => AssignOp::Shl,
        Kind::ShrEq => AssignOp::Shr,
        Kind::UShrEq => AssignOp::UShr,
        Kind::PipeEq => AssignOp::BitOr,
        Kind::CaretEq => AssignOp::BitXor,
        Kind::AmpEq => AssignOp::BitAnd,
        Kind::AmpAmpEq => AssignOp::And,
        Kind::PipePipeEq => AssignOp::Or,
        Kind::QuestionQuestionEq => AssignOp::Nullish,
        _ => return None,
    })
}

/// Whether a key written as a string names a property by its text alone.
///
/// Not one starting with a digit, a sign, or the `I` and `N` of `Infinity` and `NaN`, which may
/// be an index or a typed array's canonical number.
fn named_key(text: TextRef<'_>) -> bool {
    let first = match text {
        TextRef::Latin1(bytes) => bytes.first().map(|&byte| u16::from(byte)),
        TextRef::Utf16(units) => units.first().copied(),
    };
    !first.is_some_and(|unit| matches!(unit, 0x30..=0x39 | 0x2d | 0x49 | 0x4e))
}
