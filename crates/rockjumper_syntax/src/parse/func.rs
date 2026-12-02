// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Functions, parameters, binding patterns, and the parenthesis that may be a parameter list.
//!
//! `(a, b)` and `(a, b) => c` diverge at a token arbitrarily far away, so
//! [`Parser::parse_paren_or_arrow`] parses the contents once as the union of both readings. If
//! `=>` follows, the tree is rewritten into parameters, otherwise the arrow-only parts are
//! reported. That stays linear, unlike backtracking.

use crate::ast::{Func, FuncFlags, Node, NodeId, NodeList, PropKind, Skip};
use crate::atom::Atom;
use crate::message::Message;
use crate::token::{Kind, Span};

use super::{Ctx, MAX_ARGUMENTS, Parser};

/// Up to this many parameter names, duplicates are found by comparing every pair.
const PAIRWISE_NAMES: usize = 32;

/// The three modifiers a method can have, collected before its name is read.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct MethodShape {
    /// `async m() {}`
    pub(crate) async_: bool,
    /// `*m() {}`
    pub(crate) generator: bool,
    /// Getter, setter or neither.
    pub(crate) kind: Option<MethodKindTag>,
}

/// The two accessor kinds of [`PropKind`], as [`MethodShape::kind`] holds them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum MethodKindTag {
    /// `get`
    Get,
    /// `set`
    Set,
}

/// Where an arrow's head began ([`Parser::arrow_mark`]).
#[derive(Clone, Copy, Debug)]
pub(super) struct ArrowMark {
    pub(crate) scopes: crate::scope::Mark,
    pub(crate) tree: crate::ast::AstMark,
    pub(crate) likely: bool,
    /// How many skip records the program had, where the arrow's own record goes.
    pub(crate) skips: u32,
    /// The next skip record while a function is parsed again.
    pub(crate) skip_at: u32,
}

/// Where an arrow function without parentheses started.
#[derive(Clone, Copy, Debug)]
pub(super) struct ArrowStart {
    /// Whether it was written `async x => …`.
    pub(crate) async_: bool,
    /// The first token of the whole arrow.
    pub(crate) span: Span,
}

/// Why an arrow's head is refused, if `=>` shows it was one.
///
/// The last declaration error wins over the first pattern error (`ValidateAndCreateScope`).
#[derive(Clone, Copy, Default)]
struct HeadErrors {
    declaration: Option<(Span, Message)>,
    pattern: Option<(Span, Message)>,
}

impl HeadErrors {
    /// A declaration error, which replaces one before it.
    fn declaration(&mut self, span: Span, message: Message) {
        if self
            .declaration
            .is_none_or(|(held, _)| held.start <= span.start)
        {
            self.declaration = Some((span, message));
        }
    }

    /// A pattern error, kept only if it is the first.
    fn pattern(&mut self, span: Span, message: Message) {
        self.pattern.get_or_insert((span, message));
    }
}

impl Parser<'_> {
    /// `function f() {}` and `async function f() {}` as statements.
    ///
    /// An escaped `async` is refused.
    pub(super) fn parse_function_declaration(&mut self, async_: bool) -> NodeId {
        let start = self.cur.span().start;
        if async_ {
            let token = self.bump();
            if token.escaped() {
                self.error(token.span(), Message::InvalidEscapedReservedWord);
            }
        }
        self.expect(Kind::Function);
        let generator = self.eat(Kind::Star);
        let mut flags = FuncFlags::DECLARATION;
        flags.insert(FuncFlags::empty());
        self.parse_function_rest(start, async_, generator, true)
    }

    /// `function () {}` and `async function () {}` as expressions.
    pub(super) fn parse_function_expression(&mut self, async_: bool) -> NodeId {
        let start = self.cur.span().start;
        if async_ {
            self.bump();
        }
        self.expect(Kind::Function);
        let generator = self.eat(Kind::Star);
        self.parse_function_rest(start, async_, generator, false)
    }

    /// Everything after `function` and its `*`.
    fn parse_function_rest(
        &mut self,
        start: u32,
        async_: bool,
        generator: bool,
        declaration: bool,
    ) -> NodeId {
        let mut flags = FuncFlags::empty();
        flags.insert(if async_ {
            FuncFlags::ASYNC
        } else {
            FuncFlags::empty()
        });
        flags.insert(if generator {
            FuncFlags::GENERATOR
        } else {
            FuncFlags::empty()
        });
        flags.insert(if declaration {
            FuncFlags::DECLARATION
        } else {
            FuncFlags::empty()
        });

        // A declaration's name is read in the enclosing context, an expression's name in its own.
        let outer = self.ctx;
        let (name, name_span) = if self.at(Kind::Ident) {
            if !declaration {
                // A function expression's name takes the new function's grammar parameters, leaving
                // a static block.
                self.ctx = self
                    .ctx
                    .set(Ctx::YIELD, generator)
                    .set(Ctx::AWAIT, async_)
                    .without(Ctx::STATIC_BLOCK)
                    .without(Ctx::CLASS_FIELD);
            }
            let pair = self.parse_binding_identifier();
            self.ctx = outer;
            pair
        } else {
            // A declaration's name is expected where its `(` is, anything else there is unexpected.
            if declaration && !self.ctx.has(Ctx::DEFAULT) {
                if self.at(Kind::LParen) {
                    self.error(self.prev, Message::MissingFunctionName);
                } else {
                    self.unexpected();
                }
            }
            (Atom::EMPTY, Span::new(start, start))
        };

        let id = self.parse_function_tail(start, name, name_span, flags);
        self.ctx = outer;
        id
    }

    /// Parameters and body in a fresh context, shared by every form of function.
    pub(super) fn parse_function_tail(
        &mut self,
        start: u32,
        name: Atom,
        name_span: Span,
        flags: FuncFlags,
    ) -> NodeId {
        let outer = self.ctx;
        let likely = std::mem::take(&mut self.likely_called);
        let keep = !self.lazy || start == self.root_start || (likely && !self.dropping);
        if let Some(index) = self.skip_record(start) {
            if !keep {
                return self.skip_function(index);
            }
            self.enter_recorded(index);
        }
        let mark = self.ast.mark();
        // Its record, reserved before those of the functions inside it, so records are in the order
        // the functions start.
        let slot = (!keep && self.skipping.is_none()).then(|| self.reserve_skip(None));
        let was_dropping = std::mem::replace(&mut self.dropping, !keep);
        // A function in a parameter list has its own body, where `await` and `yield` are its own,
        // as in `async function* f(a = async function*() { await 1 }) {}`.
        let was_in_params = std::mem::replace(&mut self.in_params, false);
        let arrow = flags.contains(FuncFlags::ARROW);
        self.ctx = self
            .ctx
            .with(Ctx::ALLOW_IN)
            .with(Ctx::ALLOW_RETURN)
            .with(Ctx::FUNCTION)
            .set(Ctx::YIELD, flags.contains(FuncFlags::GENERATOR))
            .set(Ctx::AWAIT, flags.contains(FuncFlags::ASYNC))
            .without(Ctx::ITERATION)
            .without(Ctx::SWITCH)
            .without(Ctx::DEFAULT)
            .without(Ctx::CLASS_FIELD)
            .without(Ctx::STATIC_BLOCK);
        if !arrow {
            // An arrow uses the enclosing `this`, `arguments` and `new.target`, so the flags stay.
            self.ctx = self.ctx.with(Ctx::NEW_TARGET);
            if !flags.intersects(FuncFlags::METHOD.union(FuncFlags::CONSTRUCTOR)) {
                self.ctx = self
                    .ctx
                    .without(Ctx::SUPER_PROPERTY)
                    .without(Ctx::SUPER_CALL);
            }
        }

        // A function expression's name is its own binding inside it. Declarations', methods' and
        // accessors' names are not.
        let binds_own_name = !flags.intersects(
            FuncFlags::DECLARATION
                .union(FuncFlags::METHOD)
                .union(FuncFlags::GETTER)
                .union(FuncFlags::SETTER)
                .union(FuncFlags::CONSTRUCTOR),
        );
        self.resolver.enter_function(
            if binds_own_name { name } else { Atom::EMPTY },
            false,
            outer.has(Ctx::STRICT),
        );
        // An `await` named inside this function is not one an enclosing async arrow's head holds.
        let outer_await_name = self.await_name_seen;
        let params_start = self.cur.span().start;
        let (params, arity, simple) = self.parse_params(flags);
        let params_span = Span::new(params_start, self.prev.end);
        self.declare_params(params);
        self.resolver.enter_body();

        let mut flags = flags;
        if simple {
            flags.insert(FuncFlags::SIMPLE_PARAMS);
        }

        let (body, directive) = self.parse_function_body(&mut flags);
        self.await_name_seen = outer_await_name;
        self.dropping = was_dropping;
        self.in_params = was_in_params;
        let settled = self.settle_body();
        flags.insert(settled.flags);
        if directive.is_some() {
            flags.insert(FuncFlags::STRICT);
        }
        if self.ctx.has(Ctx::STRICT) {
            flags.insert(FuncFlags::STRICT);
        }

        // Strictness is known only after the directive prologue, so parameters are checked here.
        self.check_params(params, flags);
        if let Some(directive) = directive
            && !simple
        {
            self.error_with(
                directive,
                Message::IllegalLanguageModeDirective,
                "use strict",
            );
        }
        // A method's name binds nothing, so any reserved word may be one.
        let binds_its_name = !flags.intersects(
            FuncFlags::METHOD
                .union(FuncFlags::GETTER)
                .union(FuncFlags::SETTER)
                .union(FuncFlags::CONSTRUCTOR),
        );
        if name != Atom::EMPTY && binds_its_name && flags.contains(FuncFlags::STRICT) {
            self.check_strict_name(name, name_span);
        }

        self.ctx = outer;
        let span = Span::new(start, self.prev.end);
        let func = Func {
            name,
            name_span,
            params,
            body,
            flags,
            span,
            params_span,
            arity,
            captured: settled.captured,
            free: settled.free,
            param_count: params.len() as u32,
            ctx: outer.bits(),
            skip: u32::MAX,
        };
        self.finish_function(func, keep, mark, slot)
    }

    /// Stores a closed function, whole or as its record alone when not compiled now.
    ///
    /// A dropped body's arenas are truncated back ([`Ast::truncate`]), its record keeping its free
    /// names, header and grammar parameters.
    ///
    /// [`Ast::truncate`]: crate::ast::Ast::truncate
    fn finish_function(
        &mut self,
        mut func: Func,
        keep: bool,
        mark: crate::ast::AstMark,
        slot: Option<u32>,
    ) -> NodeId {
        let span = func.span;
        if !keep {
            let mut atoms = std::mem::take(&mut self.atoms);
            atoms.clear();
            atoms.extend_from_slice(self.ast.names(func.free));
            self.forget_after(mark);
            func.free = self.ast.push_names(&atoms);
            func.captured = self.ast.push_names(&[]);
            func.params = NodeList::EMPTY;
            func.body = NodeId::NONE;
            // Its record, by which the first parse of the enclosing function skips it.
            if let Some(slot) = slot {
                let written = self.ast.skips_mut();
                let name_start = written.names.len() as u32;
                written.names.extend_from_slice(&atoms);
                let inside = written.records.len() as u32 - slot - 1;
                written.records[slot as usize] = Skip {
                    span,
                    params_start: func.params_span.start,
                    name: func.name,
                    name_span: func.name_span,
                    flags: func.flags,
                    ctx: func.ctx,
                    arity: func.arity,
                    param_count: func.param_count,
                    free: (name_start, atoms.len() as u32),
                    inside,
                };
                func.skip = slot;
            }
            self.atoms = atoms;
        }
        let func_id = self.ast.push_func(func);
        self.ast.push(Node::Function(func_id), span)
    }

    /// Drops everything the tree gained since `mark`, turning a pending cover note into an error.
    pub(super) fn forget_after(&mut self, mark: crate::ast::AstMark) {
        if !self.duplicate_proto.is_empty() {
            let mut final_ = Vec::new();
            for (&id, &at) in &self.duplicate_proto {
                if mark.holds(id) {
                    final_.push(at);
                }
            }
            for at in final_ {
                self.error(at, Message::DuplicateProto);
            }
            self.duplicate_proto.retain(|&id, _| !mark.holds(id));
        }
        if !self.rest_then_comma.is_empty() {
            self.rest_then_comma.retain(|&id| !mark.holds(id));
        }
        self.ast.truncate(mark);
    }

    /// The record of a nested function starting at `start`, while a function is parsed again.
    fn skip_record(&mut self, start: u32) -> Option<u32> {
        let skips = self.skipping?;
        while self.skip_at < self.skip_end {
            let record = skips.records[self.skip_at as usize];
            if record.span.start == start {
                return Some(self.skip_at);
            }
            if record.span.start > start {
                return None;
            }
            self.skip_at += 1 + record.inside;
        }
        None
    }

    /// Parses a function with a record whole anyway, as it is likely called.
    fn enter_recorded(&mut self, index: u32) {
        self.skip_at = index + 1;
    }

    /// Records a function about to be dropped at `at`, filled in when it closes.
    fn reserve_skip(&mut self, at: Option<u32>) -> u32 {
        let empty = Skip {
            span: Span::default(),
            params_start: 0,
            name: Atom::EMPTY,
            name_span: Span::default(),
            flags: FuncFlags::empty(),
            ctx: 0,
            arity: 0,
            param_count: 0,
            free: (0, 0),
            inside: 0,
        };
        let records = &mut self.ast.skips_mut().records;
        if let Some(at) = at {
            records.insert(at as usize, empty);
            at
        } else {
            records.push(empty);
            records.len() as u32 - 1
        }
    }

    /// Skips a function by its record, stored as the first parse left it.
    fn skip_function(&mut self, index: u32) -> NodeId {
        let skips = self.skipping.expect("skipping");
        let record = skips.records[index as usize];
        self.skip_at = index + 1 + record.inside;
        let free_names = skips.names_of(record.free);
        let end = record.span.end;
        let at = self.lexer.checkpoint_at(end);
        self.restore((at, Span::new(end - 1, end)));
        self.resolver.adopt_skipped(free_names, record.flags);
        let free = self.ast.push_names(free_names);
        let captured = self.ast.push_names(&[]);
        let func = Func {
            name: record.name,
            name_span: record.name_span,
            params: NodeList::EMPTY,
            body: NodeId::NONE,
            flags: record.flags,
            span: record.span,
            params_span: Span::new(record.params_start, record.params_start),
            arity: record.arity,
            captured,
            free,
            param_count: record.param_count,
            ctx: record.ctx,
            skip: index,
        };
        let func_id = self.ast.push_func(func);
        self.ast.push(Node::Function(func_id), record.span)
    }

    /// Where an arrow's head starts, for [`Parser::parse_arrow_body`], and whether it is called at
    /// once.
    pub(super) fn arrow_mark(&self, head_start: u32) -> ArrowMark {
        ArrowMark {
            scopes: self.resolver.mark(),
            tree: self.ast.mark(),
            likely: head_start == self.paren_open_at,
            skips: self.ast.skips().records.len() as u32,
            skip_at: self.skip_at,
        }
    }

    /// Declares a parameter list's names in the function just entered.
    fn declare_params(&mut self, params: NodeList) {
        for at in 0..params.len() {
            let param = self.ast.list(params)[at];
            self.declare_pattern(param, crate::scope::BindingKind::Param);
        }
    }

    /// Names strict mode forbids for a function's own name.
    fn check_strict_name(&mut self, name: Atom, span: Span) {
        if name == Atom::EVAL || name == Atom::ARGUMENTS {
            self.error(span, Message::StrictEvalArguments);
        } else if name.is_strict_reserved_word() || name == Atom::YIELD {
            self.error(span, Message::UnexpectedStrictReserved);
        }
    }

    /// `(a, {b}, c = 1, ...rest)`.
    ///
    /// Returns the parameters, the arity `Function.prototype.length` reports, and whether the list
    /// is simple, plain identifiers only.
    fn parse_params(&mut self, flags: FuncFlags) -> (NodeList, u32, bool) {
        let open = self.cur.span().start;
        let close = std::mem::replace(&mut self.params_close, u32::MAX);
        self.expect(Kind::LParen);
        let was_in_params = self.in_params;
        self.in_params = true;
        let params = self.list_mark();
        let mut arity = 0u32;
        let mut simple = true;
        let mut counting = true;
        let mut rest_span: Option<Span> = None;
        let mut trailing_comma = false;

        while !self.at(Kind::RParen) && !self.at(Kind::Eof) {
            if rest_span.is_some() {
                break;
            }
            if self.at(Kind::DotDotDot) {
                let start = self.bump().span().start;
                let target = self.parse_binding_target();
                let span = Span::new(start, self.prev.end);
                // A default is refused at its `=`.
                if self.at(Kind::Eq) {
                    self.error_here(Message::RestDefaultInitializer);
                }
                rest_span = Some(span);
                simple = false;
                counting = false;
                let rest = self.ast.push(Node::RestElement(target), span);
                self.list.push(rest);
                // Nothing may follow a rest parameter, not even the trailing comma other parameter
                // lists allow.
                if self.at(Kind::Comma) {
                    self.error_here(Message::ParamAfterRest);
                }
            } else {
                let param = self.parse_binding_element();
                if !matches!(self.ast.node(param), Node::Ident(_)) {
                    simple = false;
                }
                // A pattern counts toward `length`, only a default and a rest end the count, so
                // `function ([a, b], c) {}` reports two.
                if matches!(self.ast.node(param), Node::AssignPattern { .. }) {
                    counting = false;
                } else if counting {
                    arity += 1;
                }
                self.list.push(param);
            }
            if !self.eat(Kind::Comma) {
                break;
            }
            trailing_comma = self.at(Kind::RParen);
        }
        // A list ending anywhere but where `new Function` put its end is refused.
        if close != u32::MAX {
            let at = self.cur.span().start;
            if at < close {
                self.error(
                    Span::new(at, at + 1),
                    Message::ArgStringTerminatesParametersEarly,
                );
            } else if at > close {
                self.error(
                    Span::new(close - 2, close),
                    Message::UnexpectedEndOfArgString,
                );
            }
        }
        self.expect(Kind::RParen);
        self.in_params = was_in_params;

        // An accessor's arity, refused at the whole parameter list.
        let count = self.list.len() - params;
        let list = Span::new(open, self.prev.end);
        // The most arguments a call takes, the receiver included, as a frame has room for no more.
        if count + 1 > MAX_ARGUMENTS {
            self.error(self.prev, Message::TooManyParameters);
        }
        if flags.contains(FuncFlags::GETTER) && count != 0 {
            self.error(list, Message::BadGetterArity);
        }
        if flags.contains(FuncFlags::SETTER) {
            if count != 1 {
                self.error(list, Message::BadSetterArity);
            }
            if rest_span.is_some() {
                self.error(list, Message::BadSetterRestParameter);
            } else if count == 1 && trailing_comma {
                // `PropertySetParameterList : FormalParameter`, so no comma may follow.
                self.error(self.prev, Message::UnexpectedToken.format(&[")"]));
            }
        }

        (self.finish_list(params), arity, simple)
    }

    /// One parameter or pattern element, a target and an optional default.
    fn parse_binding_element(&mut self) -> NodeId {
        let start = self.cur.span().start;
        let target = self.parse_binding_target();
        if !self.eat(Kind::Eq) {
            return target;
        }
        let right = self.parse_assignment();
        let span = Span::new(start, self.prev.end);
        self.ast.push(
            Node::AssignPattern {
                left: target,
                right,
            },
            span,
        )
    }

    /// A name, an array pattern or an object pattern.
    pub(super) fn parse_binding_target(&mut self) -> NodeId {
        if !matches!(self.cur.kind(), Kind::LBracket | Kind::LBrace) {
            let (atom, span) = self.parse_binding_identifier();
            return self.ast.push(Node::Ident(atom), span);
        }
        // A nested pattern is a level like any other, so deep nesting is refused instead of
        // overflowing the stack.
        if !self.enter() {
            let span = self.cur.span();
            self.bump();
            return self.ast.push(Node::Null, span);
        }
        let pattern = if self.at(Kind::LBracket) {
            self.parse_array_binding_pattern()
        } else {
            self.parse_object_binding_pattern()
        };
        self.leave();
        pattern
    }

    /// `[a, , b = 1, ...rest]` as a binding.
    fn parse_array_binding_pattern(&mut self) -> NodeId {
        let start = self.bump().span().start;
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let elements = self.list_mark();
        let mut rest_seen = false;
        while !self.at(Kind::RBracket) && !self.at(Kind::Eof) {
            if rest_seen {
                break;
            }
            if self.at(Kind::Comma) {
                self.bump();
                self.list.push(NodeId::NONE);
                continue;
            }
            if self.at(Kind::DotDotDot) {
                // A rest element with a default or a comma after it is refused.
                let rest_start = self.bump().span().start;
                let target = self.parse_pattern_element(Kind::RBracket);
                let span = Span::new(rest_start, self.prev.end);
                if matches!(self.ast.node(target), Node::AssignPattern { .. }) {
                    self.error(span, Message::InvalidDestructuringTarget);
                }
                rest_seen = true;
                let rest = self.ast.push(Node::RestElement(target), span);
                self.list.push(rest);
                if self.at(Kind::Comma) {
                    self.error(span, Message::ElementAfterRest);
                }
            } else {
                let element = self.parse_pattern_element(Kind::RBracket);
                self.list.push(element);
            }
            if !self.eat(Kind::Comma) {
                break;
            }
        }
        self.ctx = outer;
        self.expect(Kind::RBracket);
        let list = self.finish_list(elements);
        let span = Span::new(start, self.prev.end);
        self.ast.push(Node::ArrayPattern(list), span)
    }

    /// `{a, b: c, [k]: d, e = 1, ...rest}` as a binding.
    fn parse_object_binding_pattern(&mut self) -> NodeId {
        let start = self.bump().span().start;
        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let members = self.list_mark();
        let mut rest_seen = false;
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            if rest_seen {
                break;
            }
            if self.at(Kind::DotDotDot) {
                let rest_start = self.bump().span().start;
                // An object rest binds only a plain name, `{...{a}}` binds nothing.
                let target_start = self.cur.span().start;
                let target = if self.at(Kind::Ident) {
                    self.parse_pattern_element(Kind::RBrace)
                } else {
                    self.parse_assignment()
                };
                if !matches!(self.ast.node(target), Node::Ident(_)) {
                    let span = Span::new(target_start, self.prev.end);
                    self.error(span, Message::InvalidRestBindingPattern);
                }
                let span = Span::new(rest_start, self.prev.end);
                rest_seen = true;
                let rest = self.ast.push(Node::RestElement(target), span);
                self.list.push(rest);
                // The error points at the rest element's last token.
                if self.at(Kind::Comma) {
                    self.error(self.prev, Message::ElementAfterRest);
                }
            } else {
                let member_start = self.cur.span().start;
                // A method is no binding.
                let shape = self.peek_method_shape();
                let (key_token, key_word) = (self.cur, self.cur_atom());
                let (key, computed, key_atom) = self.parse_property_key();
                if shape.is_some() || self.at(Kind::LParen) {
                    self.error(
                        Span::new(member_start, self.prev.end),
                        Message::InvalidDestructuringTarget,
                    );
                    let func = self.parse_method_with_shape(
                        key_atom,
                        member_start,
                        shape.unwrap_or_default(),
                    );
                    let span = Span::new(member_start, self.prev.end);
                    let member = Node::Property {
                        key,
                        value: func,
                        kind: PropKind::Method,
                        computed,
                        shorthand: false,
                    };
                    let member = self.ast.push(member, span);
                    self.list.push(member);
                    if !self.eat(Kind::Comma) {
                        break;
                    }
                    continue;
                }
                let value = if self.eat(Kind::Colon) {
                    self.parse_pattern_element(Kind::RBrace)
                } else {
                    // A shorthand binds its key, which must be a bindable name, followed only by
                    // `,`, `}` or `=`.
                    if !matches!(self.cur.kind(), Kind::Comma | Kind::RBrace | Kind::Eq) {
                        self.unexpected();
                    } else if computed {
                        self.error_with(self.prev, Message::UnexpectedToken, "[");
                    } else if key_token.kind() == Kind::Ident {
                        self.check_binding_name(key_word, key_token);
                    } else {
                        self.unexpected_token(key_token, key_word);
                    }
                    let name_span = self.ast.span(key);
                    let name = self.ast.push(Node::Ident(key_atom), name_span);
                    if self.eat(Kind::Eq) {
                        let right = self.parse_assignment();
                        let span = Span::new(member_start, self.prev.end);
                        self.ast
                            .push(Node::AssignPattern { left: name, right }, span)
                    } else {
                        name
                    }
                };
                let shorthand =
                    !computed && matches!(self.ast.node(key), Node::Ident(a) if a == key_atom);
                let span = Span::new(member_start, self.prev.end);
                let kind = PropKind::Init;
                let member = self.ast.push(
                    Node::Property {
                        key,
                        value,
                        kind,
                        computed,
                        shorthand,
                    },
                    span,
                );
                self.list.push(member);
            }
            if !self.eat(Kind::Comma) {
                break;
            }
        }
        self.ctx = outer;
        self.expect(Kind::RBrace);
        let list = self.finish_list(members);
        let span = Span::new(start, self.prev.end);
        self.ast.push(Node::ObjectPattern(list), span)
    }

    /// One element of a binding pattern, parsed as an expression.
    ///
    /// `ParsePossibleDestructuringSubPattern`. A non-binding is parsed whole and refused. `closer`
    /// is the pattern's closing bracket.
    fn parse_pattern_element(&mut self, closer: Kind) -> NodeId {
        let start = self.cur.span().start;
        // A bare `eval` or `arguments` is no reference in strict code, and as an expression no
        // target either. With a default it is the assignment's, refused as one.
        if self.ctx.has(Ctx::STRICT)
            && self.at(Kind::Ident)
            && matches!(self.cur_atom(), Atom::EVAL | Atom::ARGUMENTS)
        {
            let next = self.peek().kind();
            if next == Kind::Comma || next == closer {
                self.error_here(Message::InvalidDestructuringTarget);
            }
        }
        let mut binding_end = None;
        if matches!(self.cur.kind(), Kind::Ident | Kind::LBracket | Kind::LBrace) {
            // Parsed as a binding first, which nearly every element is. One that continues as an
            // expression is parsed again as one, and the first reading is undone.
            let (mark, recorded, scopes) =
                (self.save(), self.lexer.errors.len(), self.resolver.mark());
            let element = self.parse_binding_element();
            if matches!(self.cur.kind(), Kind::Comma | Kind::Eof) || self.at(closer) {
                return element;
            }
            binding_end = Some(self.prev.end);
            self.restore(mark);
            self.lexer.errors.truncate(recorded);
            self.resolver.rewind(scopes);
        }
        let expression = self.parse_assignment();
        // An expression that ends where the binding did is the binding, and what follows is for the
        // pattern to refuse, as the `y` of `[x y]` is the unexpected token.
        if binding_end == Some(self.prev.end) {
            return expression;
        }
        let span = Span::new(start, self.prev.end);
        let target = match self.ast.node(expression) {
            Node::Assign { target, .. } => target,
            _ => expression,
        };
        if matches!(
            self.ast.node(target),
            Node::Member {
                optional: false,
                ..
            }
        ) {
            self.error(span, Message::InvalidPropertyBindingPattern);
        } else {
            self.error(span, Message::InvalidDestructuringTarget);
        }
        expression
    }

    /// The parameter checks that wait for strictness.
    fn check_params(&mut self, params: NodeList, flags: FuncFlags) {
        let strict = flags.contains(FuncFlags::STRICT);
        let simple = flags.contains(FuncFlags::SIMPLE_PARAMS);
        // Duplicates are valid only in a sloppy plain function with simple parameters.
        let unique = strict
            || !simple
            || flags.intersects(
                FuncFlags::ARROW
                    .union(FuncFlags::METHOD)
                    .union(FuncFlags::GETTER)
                    .union(FuncFlags::SETTER),
            );
        if params.is_empty() || !(strict || unique) {
            return;
        }

        // The names, in a list the parser keeps.
        let mut names = std::mem::take(&mut self.names);
        names.clear();
        for at in 0..params.len() {
            let id = self.ast.list(params)[at];
            self.collect_bound_names(id, &mut names);
        }

        if unique {
            // For a few names, comparing every pair is faster than hashing. Beyond that a set keeps
            // it linear.
            if names.len() <= PAIRWISE_NAMES {
                for (at, &(atom, span)) in names.iter().enumerate() {
                    if atom != Atom::EMPTY
                        && names[..at].iter().any(|&(earlier, _)| earlier == atom)
                    {
                        self.error(span, Message::ParamDupe);
                    }
                }
            } else {
                let mut seen = std::collections::HashSet::with_capacity(names.len());
                for &(atom, span) in &names {
                    if atom != Atom::EMPTY && !seen.insert(atom) {
                        self.error(span, Message::ParamDupe);
                    }
                }
            }
        }

        if strict {
            for &(atom, span) in &names {
                if atom == Atom::EVAL || atom == Atom::ARGUMENTS {
                    self.error(span, Message::StrictEvalArguments);
                } else if atom.is_strict_reserved_word() || atom == Atom::YIELD {
                    self.error(span, Message::UnexpectedStrictReserved);
                }
            }
        }
        self.names = names;
    }

    /// Every name a binding introduces, in source order.
    pub(super) fn collect_bound_names(&self, id: NodeId, out: &mut Vec<(Atom, Span)>) {
        if id.is_none() {
            return;
        }
        match self.ast.node(id) {
            Node::Ident(atom) => out.push((atom, self.ast.span(id))),
            Node::AssignPattern { left, .. } => self.collect_bound_names(left, out),
            Node::RestElement(inner) => self.collect_bound_names(inner, out),
            Node::ArrayPattern(list) => {
                for &child in self.ast.list(list) {
                    self.collect_bound_names(child, out);
                }
            }
            Node::ObjectPattern(list) => {
                for &child in self.ast.list(list) {
                    match self.ast.node(child) {
                        Node::Property { value, .. } => self.collect_bound_names(value, out),
                        Node::RestElement(inner) => self.collect_bound_names(inner, out),
                        _ => {}
                    }
                }
            }
            Node::VarDeclarator { id: binding, .. } => self.collect_bound_names(binding, out),
            Node::VarDecl { declarations, .. } => {
                for &child in self.ast.list(declarations) {
                    self.collect_bound_names(child, out);
                }
            }
            Node::Function(func) => {
                let func = self.ast.func(func);
                if func.name != Atom::EMPTY {
                    out.push((func.name, func.name_span));
                }
            }
            Node::Class(class) => {
                let class = self.ast.class(class);
                if class.name != Atom::EMPTY {
                    out.push((class.name, class.name_span));
                }
            }
            _ => {}
        }
    }

    /// `{ … }` as a function body, and the `"use strict"` that made it strict, if any.
    fn parse_function_body(&mut self, _flags: &mut FuncFlags) -> (NodeId, Option<Span>) {
        let start = self.cur.span().start;
        // Nested functions count toward the depth limit, so a deep parse stops before the stack
        // does.
        if !self.enter() {
            let span = Span::new(start, self.prev.end);
            let list = self.ast.push_list(&[]);
            return (self.ast.push(Node::Block(list), span), None);
        }
        self.expect(Kind::LBrace);
        // A host's body, whose input ends where the body does, its first token read again.
        let wrapped = std::mem::replace(&mut self.body_close, u32::MAX);
        if wrapped != u32::MAX {
            self.lexer.end_at(wrapped);
            let here = self.save();
            self.restore(here);
        }
        // Inside a function body the module's top level is over, so `import x from "m"` is a syntax
        // error here, though `import(x)` and `import.meta` are still expressions.
        let outer = self.ctx;
        self.ctx = self.ctx.without(Ctx::MODULE_TOP).without(Ctx::SCRIPT_TOP);
        // A `yield` or `await` inside this body is not part of an enclosing arrow head, so the
        // earlier state is restored on the way out.
        let (outer_yield, outer_await) = (self.yield_seen, self.await_seen);
        // Labels do not cross a function boundary, the enclosing ones are restored on the way out.
        let outer_labels = std::mem::take(&mut self.labels);
        let outer_label_set = std::mem::take(&mut self.label_set);
        let stmts = self.list_mark();
        let directive = self.parse_directives();
        let tree = self.ast.mark();
        while !self.at(Kind::RBrace) && !self.at(Kind::Eof) {
            let stmt = self.parse_statement_list_item();
            self.list.push(stmt);
            self.statement_read(tree);
        }
        self.ctx = outer;
        (self.yield_seen, self.await_seen) = (outer_yield, outer_await);
        self.labels = outer_labels;
        self.label_set = outer_label_set;
        if wrapped != u32::MAX {
            // A body brace closing the function where V8 finds no place for it.
            if self.at(Kind::RBrace) {
                self.unexpected();
            }
            self.lexer.lift_end();
            let here = self.save();
            self.restore(here);
        }
        self.expect(Kind::RBrace);
        self.leave();
        let list = self.finish_list(stmts);
        let span = Span::new(start, self.prev.end);
        (self.ast.push(Node::Block(list), span), directive)
    }

    /// `x => …` with one parameter without parentheses, parsed in the arrow's enclosing context, so
    /// `async await => 1` is refused.
    pub(super) fn parse_arrow_from_single_param(&mut self, start: ArrowStart) -> NodeId {
        let mark = self.arrow_mark(start.span.start);
        let (atom, span) = self.parse_binding_identifier();
        if start.async_ && atom == Atom::AWAIT {
            self.error(span, Message::AwaitBindingIdentifier);
        }
        let param = self.ast.push(Node::Ident(atom), span);
        let params = self.ast.push_list(&[param]);
        self.parse_arrow_body(params, start.span.start, start.async_, mark)
    }

    /// The `=> …` part. Everything scope analysis recorded since `mark` is the arrow's.
    pub(super) fn parse_arrow_body(
        &mut self,
        params: NodeList,
        start: u32,
        async_: bool,
        mark: ArrowMark,
    ) -> NodeId {
        // The same room as a function's frame, the receiver included.
        if params.len() + 1 > MAX_ARGUMENTS {
            self.error(self.prev, Message::TooManyParameters);
        }
        let outer_ctx = self.ctx;
        let likely = std::mem::take(&mut self.likely_called) || mark.likely;
        let keep = !self.lazy || start == self.root_start || (likely && !self.dropping);
        if let Some(index) = self.skip_record(start) {
            if !keep {
                // The head was parsed as an expression before the `=>` showed what it was. It is
                // the arrow's, and the arrow is skipped whole.
                self.resolver.rewind(mark.scopes);
                self.forget_after(mark.tree);
                let skipped = self.skip_function(index);
                self.arrow_end = self.prev.end;
                return skipped;
            }
            self.enter_recorded(index);
        }
        let slot = (!keep && self.skipping.is_none()).then(|| self.reserve_skip(Some(mark.skips)));
        let was_dropping = std::mem::replace(&mut self.dropping, !keep);
        // The arrow's body is its own, as any function's ([`Parser::parse_function_tail`]).
        let was_in_params = std::mem::replace(&mut self.in_params, false);
        self.resolver
            .adopt_arrow(mark.scopes, self.ctx.has(Ctx::STRICT));
        self.declare_params(params);
        self.resolver.enter_body();
        // No line terminator before `=>`, or automatic semicolon insertion would have ended the
        // statement.
        if !self.at(Kind::Arrow) || self.cur.newline_before() {
            self.unexpected();
        }
        self.eat(Kind::Arrow);

        let mut flags = FuncFlags::ARROW;
        if async_ {
            flags.insert(FuncFlags::ASYNC);
        }
        let outer = self.ctx;
        // An arrow's body is `[~Yield]` whatever encloses it, so `yield` there is a name, not an
        // operator.
        self.ctx = self
            .ctx
            .without(Ctx::YIELD)
            .set(Ctx::AWAIT, async_)
            .with(Ctx::ALLOW_IN)
            .with(Ctx::ALLOW_RETURN)
            .with(Ctx::FUNCTION)
            .without(Ctx::ITERATION)
            .without(Ctx::SWITCH)
            .without(Ctx::DEFAULT)
            // Every nested function, arrows included, gets its own binding scope, so `class await
            // {}` inside one is valid even directly in a `static { }` block.
            .without(Ctx::STATIC_BLOCK);

        let (body, directive, expression) = if self.at(Kind::LBrace) {
            let (body, directive) = self.parse_function_body(&mut flags);
            (body, directive, false)
        } else {
            // A concise body is `ConciseBody[?In]`, so in a `for` head `in` is no operator there
            // either.
            self.ctx = self.ctx.set(Ctx::ALLOW_IN, outer.has(Ctx::ALLOW_IN));
            (self.parse_assignment(), None, true)
        };
        self.dropping = was_dropping;
        self.in_params = was_in_params;
        self.ctx = outer;
        let settled = self.settle_body();
        flags.insert(settled.flags);

        if expression {
            flags.insert(FuncFlags::EXPRESSION_BODY);
        }
        if directive.is_some() || self.ctx.has(Ctx::STRICT) {
            flags.insert(FuncFlags::STRICT);
        }

        let (arity, simple) = self.arity_of(params);
        if simple {
            flags.insert(FuncFlags::SIMPLE_PARAMS);
        }
        let span = Span::new(start, self.prev.end);
        let params_span = span;
        self.check_params(params, flags);
        if let Some(directive) = directive
            && !simple
        {
            self.error_with(
                directive,
                Message::IllegalLanguageModeDirective,
                "use strict",
            );
        }

        let func = Func {
            name: Atom::EMPTY,
            name_span: Span::new(start, start),
            params,
            body,
            flags,
            span,
            params_span,
            arity,
            captured: settled.captured,
            free: settled.free,
            param_count: params.len() as u32,
            ctx: outer_ctx.bits(),
            skip: u32::MAX,
        };
        let arrow = self.finish_function(func, keep, mark.tree, slot);
        self.arrow_end = self.prev.end;
        arrow
    }

    /// `Function.prototype.length` and simplicity, recomputed for a rewritten arrow head.
    fn arity_of(&self, params: NodeList) -> (u32, bool) {
        let mut arity = 0;
        let mut simple = true;
        let mut counting = true;
        for &param in self.ast.list(params) {
            match self.ast.get(param) {
                Some(Node::Ident(_)) => {
                    if counting {
                        arity += 1;
                    }
                }
                Some(Node::AssignPattern { .. } | Node::RestElement(_)) => {
                    simple = false;
                    counting = false;
                }
                _ => {
                    simple = false;
                    if counting {
                        arity += 1;
                    }
                }
            }
        }
        (arity, simple)
    }

    /// `(`, a parenthesized expression or an arrow function's parameter list.
    pub(super) fn parse_paren_or_arrow(&mut self) -> NodeId {
        let start = self.cur.span().start;
        let at_head = start == self.arrow_head;
        let mark = self.arrow_mark(start);
        self.bump();
        // A function after `(` is likely called at once, so it is not dropped.
        self.paren_open_at = self.cur.span().start;
        if self.lazy && (self.at(Kind::Function) || self.at_async_function()) {
            self.likely_called = true;
        }

        let outer = self.ctx;
        self.ctx = self.ctx.with(Ctx::ALLOW_IN);
        let items = self.list_mark();
        // The two things that make the contents an arrow head only.
        let mut rest_span = Span::default();
        let mut trailing_comma = Span::default();

        while !self.at(Kind::RParen) && !self.at(Kind::Eof) {
            if self.at(Kind::DotDotDot) {
                let rest_start = self.bump().span().start;
                let target = self.parse_binding_target();
                let span = Span::new(rest_start, self.prev.end);
                // Nothing may follow a rest element in either reading, and it has no default.
                if self.at(Kind::Eq) {
                    self.error(self.prev, Message::RestDefaultInitializer);
                } else if self.at(Kind::Comma) {
                    self.error(self.prev, Message::ParamAfterRest);
                }
                if rest_span.is_empty() {
                    rest_span = Span::new(rest_start, rest_start + 3);
                }
                let rest = self.ast.push(Node::RestElement(target), span);
                self.list.push(rest);
                break;
            }
            let item = self.parse_assignment_cover();
            self.list.push(item);
            if !self.eat(Kind::Comma) {
                break;
            }
            if self.at(Kind::RParen) {
                trailing_comma = Span::new(self.prev.end - 1, self.prev.end);
            }
        }
        self.ctx = outer;
        let close = self.expect(Kind::RParen);
        let _ = close;

        // A `=>` past the stopping point does not count, nor one after a list that does not start
        // its assignment expression.
        let is_arrow = at_head
            && self.at(Kind::Arrow)
            && !self.cur.newline_before()
            && !self.stopped_before(self.cur.span().start);
        if is_arrow {
            let mut errors = HeadErrors::default();
            self.check_arrow_head(Span::new(start, self.prev.end), false, &mut errors);
            for at in items..self.list.len() {
                let param = self.list[at];
                self.arrow_param(param, false, &mut errors);
            }
            self.report_head(errors);
            let params = self.finish_list(items);
            self.pending.settle(Span::new(start, self.prev.end));
            return self.parse_arrow_body(params, start, false, mark);
        }

        // Without `=>` there is no parameter list, so what only a parameter list may hold is
        // refused.
        if self.at(Kind::Arrow) {
            if self.cur.newline_before() {
                self.error_with(self.cur.span(), Message::UnexpectedToken, "=>");
            }
        } else {
            if self.list.len() == items {
                self.error_with(self.prev, Message::UnexpectedToken, ")");
            }
            if !rest_span.is_empty() {
                self.error_with(rest_span, Message::UnexpectedToken, "...");
            }
            if !trailing_comma.is_empty() {
                self.error_with(self.prev, Message::UnexpectedToken, ")");
            }
        }
        if self.list.len() == items {
            return self.ast.push(Node::Null, Span::new(start, self.prev.end));
        }

        let span = Span::new(start, self.prev.end);
        let inner = if self.list.len() - items == 1 {
            let only = self.list[items];
            self.list.truncate(items);
            only
        } else {
            let list = self.finish_list(items);
            self.ast.push(Node::Sequence(list), span)
        };
        // The parentheses are no node, but three early errors need to know they were there.
        self.ast.set_parenthesized(inner);
        inner
    }

    /// Checks that an arrow's parameters hold no `yield` or `await`, and an async arrow's no
    /// `await` name.
    ///
    /// The head was parsed as an expression, so this undoes that reading, except in nested bodies.
    fn check_arrow_head(&self, head: Span, async_: bool, errors: &mut HeadErrors) {
        let within =
            |at: Span| at != Span::default() && at.start >= head.start && at.start <= head.end;
        if within(self.yield_seen) {
            errors.declaration(self.yield_seen, Message::YieldInParameter);
        }
        if within(self.await_seen) {
            errors.declaration(self.await_seen, Message::AwaitExpressionFormalParameter);
        }
        if async_ && within(self.await_name_seen) {
            errors.declaration(self.await_name_seen, Message::AwaitBindingIdentifier);
        }
    }

    /// Reports why an arrow's head was refused.
    ///
    /// A repeated name is for [`Parser::check_params`].
    fn report_head(&mut self, errors: HeadErrors) {
        if let Some((span, message)) = errors.declaration.or(errors.pattern) {
            self.error(span, message);
        }
    }

    /// Rewrites what came before a `=>` as a parameter list.
    ///
    /// A single name, a malformed list, or anything else without parentheses.
    pub(super) fn reinterpret_arrow_head(&mut self, id: NodeId) -> NodeList {
        self.pending.settle(self.ast.span(id));
        let mut errors = HeadErrors::default();
        // An arrow's parameters may hold neither `yield` nor `await`, undoing the expression
        // reading.
        self.check_arrow_head(self.ast.span(id), false, &mut errors);
        if let Node::Sequence(list) = self.ast.node(id) {
            for at in 0..list.len() {
                let param = self.ast.list(list)[at];
                self.arrow_param(param, false, &mut errors);
            }
            self.report_head(errors);
            return list;
        }
        if !matches!(self.ast.node(id), Node::Ident(_)) && !self.ast.is_parenthesized(id) {
            self.error(
                Span::new(self.ast.span(id).start, self.prev.start),
                Message::MalformedArrowFunParamList,
            );
        } else {
            self.arrow_param(id, false, &mut errors);
            self.report_head(errors);
        }
        self.ast.push_list(&[id])
    }

    /// Rewrites one arrow parameter in place.
    ///
    /// `async_` marks an async arrow's head, whose parameter may not be named `await`.
    fn arrow_param(&mut self, id: NodeId, async_: bool, errors: &mut HeadErrors) {
        let span = self.ast.span(id);
        if self.ast.is_parenthesized(id) {
            errors.declaration(span, Message::InvalidDestructuringTarget);
        }
        match self.ast.node(id) {
            Node::Ident(atom) => {
                if async_ && atom == Atom::AWAIT {
                    errors.declaration(span, Message::AwaitBindingIdentifier);
                }
            }
            Node::Array(_) | Node::ArrayPattern(_) | Node::Object(_) | Node::ObjectPattern(_) => {
                self.binding_pattern(id, async_, errors);
            }
            Node::Assign {
                op: crate::ast::AssignOp::Assign,
                target,
                value,
                ..
            } => {
                self.default_target(target, async_, errors);
                self.ast.replace(
                    id,
                    Node::AssignPattern {
                        left: target,
                        right: value,
                    },
                );
            }
            Node::AssignPattern { left, .. } => self.default_target(left, async_, errors),
            // `(...a) =>`, parsed as a binding where it was written.
            Node::RestElement(_) => {}
            _ => errors.declaration(span, Message::InvalidDestructuringTarget),
        }
    }

    /// The target of a default, `(a = 1) =>`.
    ///
    /// A property or a parenthesized name is no binding, nor a call sloppy code may assign to.
    fn default_target(&mut self, target: NodeId, async_: bool, errors: &mut HeadErrors) {
        let span = self.ast.span(target);
        match self.ast.node(target) {
            Node::Ident(atom) => {
                if self.ast.is_parenthesized(target) {
                    errors.declaration(span, Message::InvalidDestructuringTarget);
                }
                if async_ && atom == Atom::AWAIT {
                    errors.declaration(span, Message::AwaitBindingIdentifier);
                }
            }
            Node::Member {
                optional: false, ..
            } => errors.declaration(span, Message::InvalidPropertyBindingPattern),
            Node::Array(_) | Node::ArrayPattern(_) | Node::Object(_) | Node::ObjectPattern(_) => {
                self.binding_pattern(target, async_, errors);
            }
            _ => errors.declaration(span, Message::InvalidDestructuringTarget),
        }
    }

    /// Rewrites an arrow parameter pattern in place as a binding.
    fn binding_pattern(&mut self, id: NodeId, async_: bool, errors: &mut HeadErrors) {
        let trailing_comma = self.rest_then_comma.contains(&id);
        match self.ast.node(id) {
            Node::Array(list) | Node::ArrayPattern(list) => {
                let children: Vec<NodeId> = self.ast.list(list).to_vec();
                for (n, &child) in children.iter().enumerate() {
                    if child.is_none() {
                        continue;
                    }
                    match self.ast.node(child) {
                        Node::Spread(argument) | Node::RestElement(argument) => {
                            self.binding_element(argument, async_, errors);
                            let rest =
                                Span::new(self.ast.span(child).start, self.ast.span(argument).end);
                            // `([...x = []]) => …`, a rest element always collects something, so it
                            // takes no default.
                            if matches!(
                                self.ast.node(argument),
                                Node::Assign { .. } | Node::AssignPattern { .. }
                            ) {
                                errors.pattern(rest, Message::InvalidDestructuringTarget);
                            }
                            if n + 1 != children.len() || trailing_comma {
                                errors.pattern(rest, Message::ElementAfterRest);
                            }
                            self.ast.replace(child, Node::RestElement(argument));
                        }
                        _ => self.binding_element(child, async_, errors),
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
                        // An object rest binds a plain name, `{...{a}}` binds nothing. It was
                        // parsed as an assignment target first when the pattern was `({...r} = x)`.
                        Node::Spread(argument) | Node::RestElement(argument) => {
                            let span = self.ast.span(argument);
                            match self.ast.node(argument) {
                                Node::Ident(_) => self.binding_element(argument, async_, errors),
                                Node::Member {
                                    optional: false, ..
                                } => {
                                    errors
                                        .declaration(span, Message::InvalidPropertyBindingPattern);
                                }
                                _ => {
                                    errors.declaration(span, Message::InvalidRestBindingPattern);
                                    errors.pattern(span, Message::InvalidRestAssignmentPattern);
                                }
                            }
                            if n + 1 != children.len() || trailing_comma {
                                errors.pattern(span, Message::ElementAfterRest);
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
                            if kind != PropKind::Init {
                                let span =
                                    Span::new(self.ast.span(child).start, self.ast.span(key).end);
                                errors.pattern(span, Message::InvalidDestructuringTarget);
                            } else if shorthand && let Node::Ident(atom) = self.ast.node(value) {
                                let span = self.ast.span(value);
                                if self.ctx.has(Ctx::STRICT)
                                    && matches!(atom, Atom::EVAL | Atom::ARGUMENTS)
                                {
                                    errors.pattern(span, Message::StrictEvalArguments);
                                }
                                if async_ && atom == Atom::AWAIT {
                                    errors.declaration(span, Message::AwaitBindingIdentifier);
                                }
                            } else {
                                self.binding_element(value, async_, errors);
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
                        _ => errors
                            .pattern(self.ast.span(child), Message::InvalidDestructuringTarget),
                    }
                }
                self.ast.replace(id, Node::ObjectPattern(list));
            }
            _ => {}
        }
    }

    /// One element of an arrow parameter pattern, possibly with a default.
    fn binding_element(&mut self, id: NodeId, async_: bool, errors: &mut HeadErrors) {
        let span = self.ast.span(id);
        let parenthesized = self.ast.is_parenthesized(id);
        match self.ast.node(id) {
            Node::Ident(atom) => {
                if parenthesized {
                    errors.declaration(span, Message::InvalidDestructuringTarget);
                }
                if async_ && atom == Atom::AWAIT {
                    errors.declaration(span, Message::AwaitBindingIdentifier);
                }
            }
            Node::Member {
                optional: false, ..
            } => errors.declaration(span, Message::InvalidPropertyBindingPattern),
            Node::Array(_) | Node::ArrayPattern(_) | Node::Object(_) | Node::ObjectPattern(_) => {
                if parenthesized {
                    errors.pattern(span, Message::InvalidDestructuringTarget);
                }
                self.binding_pattern(id, async_, errors);
            }
            Node::Assign {
                op: crate::ast::AssignOp::Assign,
                target,
                value,
                ..
            } => {
                if parenthesized {
                    errors.pattern(span, Message::InvalidDestructuringTarget);
                }
                self.default_target(target, async_, errors);
                self.ast.replace(
                    id,
                    Node::AssignPattern {
                        left: target,
                        right: value,
                    },
                );
            }
            Node::AssignPattern { left, .. } => self.default_target(left, async_, errors),
            _ => errors.pattern(span, Message::InvalidDestructuringTarget),
        }
    }

    /// `async x => …` and `async (a, b) => …`, calls to `async` until the arrow proves otherwise.
    pub(super) fn try_parse_async_arrow(&mut self) -> Option<NodeId> {
        if !self.at_contextual(Atom::ASYNC) {
            return None;
        }
        let start = self.cur.span();
        let next = self.peek();
        // `async\nx => 1` is `async; x => 1`, as a line terminator ends the `async`.
        if next.newline_before() {
            return None;
        }
        match next.kind() {
            Kind::Ident => {
                // `async x => …` is an arrow and `async of [1]` is the name `async` followed by the
                // rest of a `for await` head, so the token after the name decides.
                let mark = self.save();
                self.bump();
                if self.peek().kind() != Kind::Arrow {
                    self.restore(mark);
                    return None;
                }
                Some(self.parse_arrow_from_single_param(ArrowStart {
                    async_: true,
                    span: start,
                }))
            }
            Kind::LParen => {
                // The contents are parsed once, as parameters if `=>` follows, else as a call's
                // arguments.
                let mark = self.save();
                let recorded = self.lexer.errors.len();
                let held = std::mem::take(&mut self.pending);
                let scopes = self.arrow_mark(start.start);
                self.bump();
                // Parsed as a call's arguments in the enclosing context, rewound with its errors if
                // no `=>` follows.
                self.cover_depth += 1;
                let args = self.parse_arguments();
                self.cover_depth -= 1;
                if self.at(Kind::Arrow) && !self.cur.newline_before() {
                    // Each argument is rewritten in place into its parameter.
                    let mut errors = HeadErrors::default();
                    self.check_arrow_head(Span::new(start.start, self.prev.end), true, &mut errors);
                    for at in 0..args.len() {
                        let item = self.ast.list(args)[at];
                        match self.ast.node(item) {
                            Node::Spread(argument) => {
                                self.arrow_param(argument, true, &mut errors);
                                self.ast.replace(item, Node::RestElement(argument));
                            }
                            _ => self.arrow_param(item, true, &mut errors),
                        }
                    }
                    if !self.spread_default.is_empty() {
                        errors.declaration(self.spread_default, Message::RestDefaultInitializer);
                    }
                    if !self.spread_comma.is_empty() {
                        errors.declaration(self.spread_comma, Message::ParamAfterRest);
                    }
                    self.report_head(errors);
                    // What was noted before the head is still due, and came first.
                    self.pending.settle(Span::new(start.start, self.prev.end));
                    if !held.is_clear() {
                        self.pending = held;
                    }
                    return Some(self.parse_arrow_body(args, start.start, true, scopes));
                }
                // Not an arrow, so the normal path rebuilds the call and reports its errors once.
                self.restore(mark);
                self.lexer.errors.truncate(recorded);
                self.resolver.rewind(scopes.scopes);
                // And the records of the functions in the arguments, as the parse is done again.
                if self.skipping.is_none() {
                    self.ast.skips_mut().records.truncate(scopes.skips as usize);
                } else {
                    self.skip_at = scopes.skip_at;
                }
                self.pending = held;
                None
            }
            _ => None,
        }
    }

    /// A method in an object literal, if the current token starts one.
    pub(super) fn try_parse_method_member(&mut self, start: u32) -> Option<NodeId> {
        let shape = self.peek_method_shape()?;
        let (key, computed, key_atom) = self.parse_property_key();
        let func = self.parse_method_with_shape(key_atom, start, shape);
        let kind = match shape.kind {
            Some(MethodKindTag::Get) => PropKind::Get,
            Some(MethodKindTag::Set) => PropKind::Set,
            None => PropKind::Method,
        };
        let span = Span::new(start, self.prev.end);
        Some(self.ast.push(
            Node::Property {
                key,
                value: func,
                kind,
                computed,
                shorthand: false,
            },
            span,
        ))
    }

    /// Consumes `get`, `set`, `async` and `*` when they really are modifiers.
    ///
    /// The next token decides, as `,`, `:`, `}` or `(` makes the word the name. An escaped modifier
    /// is refused.
    pub(super) fn peek_method_shape(&mut self) -> Option<MethodShape> {
        let mut shape = MethodShape::default();
        if self.at_contextual(Atom::ASYNC) {
            let next = self.peek();
            let is_modifier = !next.newline_before()
                && !matches!(
                    next.kind(),
                    Kind::LParen | Kind::Colon | Kind::Comma | Kind::RBrace | Kind::Eq | Kind::Semi
                );
            if is_modifier {
                self.bump();
                shape.async_ = true;
            }
        }
        if self.at(Kind::Star) {
            self.bump();
            shape.generator = true;
            return Some(shape);
        }
        if shape.async_ {
            return Some(shape);
        }
        for (atom, tag) in [
            (Atom::GET, MethodKindTag::Get),
            (Atom::SET, MethodKindTag::Set),
        ] {
            if self.at_contextual(atom) {
                // What follows decides, so `class A { get\n*a() {} }` has a method named `get`.
                let next = self.peek();
                let starts_a_name = next.kind() == Kind::Ident
                    || next.kind().is_reserved_word()
                    || matches!(
                        next.kind(),
                        Kind::Str | Kind::Num | Kind::BigInt | Kind::LBracket | Kind::PrivateIdent
                    );
                if starts_a_name {
                    self.bump();
                    shape.kind = Some(tag);
                    return Some(shape);
                }
            }
        }
        None
    }

    /// The parameters and body of a method, once its modifiers and name are known.
    pub(super) fn parse_method_with_shape(
        &mut self,
        name: Atom,
        start: u32,
        shape: MethodShape,
    ) -> NodeId {
        let mut flags = FuncFlags::METHOD;
        if shape.async_ {
            flags.insert(FuncFlags::ASYNC);
        }
        if shape.generator {
            flags.insert(FuncFlags::GENERATOR);
        }
        match shape.kind {
            Some(MethodKindTag::Get) => flags.insert(FuncFlags::GETTER),
            Some(MethodKindTag::Set) => flags.insert(FuncFlags::SETTER),
            None => {}
        }
        let outer = self.ctx;
        // Every method may use `super.x`, inside a class or not.
        self.ctx = self.ctx.with(Ctx::SUPER_PROPERTY);
        let id = self.parse_function_tail(start, name, Span::new(start, start), flags);
        self.ctx = outer;
        id
    }
}
