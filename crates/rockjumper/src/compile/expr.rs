// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Expressions.
//!
//! Every expression leaves exactly one value, which keeps the operand depth
//! [`FunctionCtx::track`](super::FunctionCtx::track) records exact, and an unwind relies on it.
//! `a || b` leaves `a` itself when it is truthy, so the test peeks rather than pops
//! ([`Instr::JumpIfTrueElsePop`]).

use rockjumper_syntax::ast::{
    AssignOp, BinaryOp, FuncFlags, LogicalOp, Node, NodeId, NodeList, PropKind, UnaryOp, UpdateOp,
};
use rockjumper_syntax::{Atom, Message, Span};

use crate::bytecode::{CodeFlags, Constant, Instr, Pc};
use crate::heap::object::PropertyKey;
use crate::value::Value;

use super::{Compiler, FunctionCtx};

impl Compiler<'_> {
    /// Emits an expression, leaving one value on the stack.
    pub(super) fn expression(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        if id.is_none() {
            let span = Span::default();
            ctx.emit(Instr::PushUndefined, span);
            return;
        }
        // A long operator chain is walked by a loop rather than one Rust frame per level.
        if self.long_chain(id) {
            if !self.string_chain(ctx, id) {
                self.chain(ctx, id);
            }
            return;
        }
        if self.long_conditional(id) {
            self.conditional_chain(ctx, id);
            return;
        }
        if !self.enter() {
            let span = self.ast.span(id);
            ctx.emit(Instr::PushUndefined, span);
            self.leave();
            return;
        }
        self.expression_inner(ctx, id);
        self.leave();
    }

    /// Whether this node begins an operator chain too long to walk down.
    fn long_chain(&self, id: NodeId) -> bool {
        const LONG: usize = 64;
        let mut links = 0;
        let mut at = id;
        while let Some((left, _, _)) = self.chain_operands(at) {
            links += 1;
            if links > LONG {
                return true;
            }
            at = left;
        }
        false
    }

    /// Joins a `+` chain that turns string at some operand in one, as `op_strcat`.
    ///
    /// Each operand converted as `+` would, at its place. Answers whether it emitted the chain.
    fn string_chain(&mut self, ctx: &mut FunctionCtx, id: NodeId) -> bool {
        const LEAST: usize = 4;
        let add = |compiler: &Self, at: NodeId| match compiler.ast.get(at) {
            Some(Node::Binary {
                op: BinaryOp::Add,
                left,
                right,
                position,
            }) if !at.is_none() => Some((left, right, position)),
            _ => None,
        };
        // The spine, outermost first, each link's whole node, its right operand and its operator.
        let mut links: Vec<(NodeId, NodeId, u32)> = Vec::new();
        let mut at = id;
        while let Some((left, right, position)) = add(self, at) {
            links.push((at, right, position));
            at = left;
        }
        if links.len() < LEAST - 1 {
            return false;
        }
        links.reverse();
        let written = |compiler: &Self, operand: NodeId| {
            matches!(
                compiler.ast.get(operand),
                Some(Node::Str(_) | Node::Template { .. })
            )
        };
        // The operands are `at`, then each link's right one. `first` counts from `at`.
        let Some(first) = std::iter::once(at)
            .chain(links.iter().map(|link| link.1))
            .position(|operand| written(self, operand))
        else {
            return false;
        };
        let pieces = links.len() + 1 - first;
        if pieces < LEAST {
            return false;
        }
        let span = self.ast.span(id);
        let empty = self.engine.strings.empty();
        let as_string =
            |compiler: &mut Self, ctx: &mut FunctionCtx, operand: NodeId, at_operator: Span| {
                if written(compiler, operand) {
                    compiler.expression(ctx, operand);
                } else {
                    let constant = ctx.constant(Constant::String(empty));
                    ctx.emit(Instr::PushConst(constant), at_operator);
                    compiler.expression(ctx, operand);
                    ctx.emit(Instr::Add, at_operator);
                }
            };
        // What stands before the first written string, the operand itself, or the chain so far.
        if first > 0 {
            let (before, operator) = if first == 1 {
                (at, links[0].2)
            } else {
                (links[first - 2].0, links[first - 1].2)
            };
            as_string(self, ctx, before, Span::new(operator, span.end));
        }
        for index in first..=links.len() {
            let (operand, operator) = if index == 0 {
                (at, links[0].2)
            } else {
                (links[index - 1].1, links[index - 1].2)
            };
            as_string(self, ctx, operand, Span::new(operator, span.end));
        }
        ctx.emit(Instr::Concat(pieces as u32), span);
        if first > 0 {
            ctx.emit(Instr::Add, Span::new(links[first - 1].2, span.end));
        }
        true
    }

    /// Whether this begins a run of nested conditionals too long to walk down.
    fn long_conditional(&self, id: NodeId) -> bool {
        const LONG: usize = 64;
        let mut at = id;
        for _ in 0..=LONG {
            match self.ast.get(at) {
                Some(Node::Conditional { alternate, .. }) => at = alternate,
                _ => return false,
            }
        }
        true
    }

    /// A run of conditionals emitted by a loop, laid out as the recursion would.
    fn conditional_chain(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        let mut ends = Vec::new();
        let mut at = id;
        while let Some(Node::Conditional {
            test,
            consequent,
            alternate,
        }) = self.ast.get(at)
        {
            let span = self.ast.span(at);
            let to_else = self.condition(ctx, test, false, span);
            // V8's ranges start at the `?` and at the `:`.
            let then = self.operator_range(self.ast.span(test), self.ast.span(consequent));
            self.cover(ctx, then);
            self.expression(ctx, consequent);
            ends.push(ctx.emit_jump(Instr::Jump, span));
            for jump in to_else {
                ctx.patch(jump);
            }
            // Both arms leave one value, so the depth after the join is the depth after one.
            ctx.depth -= 1;
            let other = self.operator_range(self.ast.span(consequent), self.ast.span(alternate));
            self.cover(ctx, other);
            at = alternate;
        }
        self.expression(ctx, at);
        for end in ends {
            ctx.patch(end);
        }
    }

    /// One link of an operator chain, its left operand, its right, and whether it short-circuits.
    fn chain_operands(&self, id: NodeId) -> Option<(NodeId, NodeId, Option<LogicalOp>)> {
        if id.is_none() {
            return None;
        }
        match self.ast.get(id)? {
            Node::Binary { left, right, .. } => Some((left, right, None)),
            Node::Logical { op, left, right } => Some((left, right, Some(op))),
            _ => None,
        }
    }

    /// A chain emitted by a loop rather than by descending, in the same order.
    fn chain(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        let mut spine: Vec<NodeId> = Vec::new();
        let mut at = id;
        while let Some((left, _, _)) = self.chain_operands(at) {
            spine.push(at);
            at = left;
        }
        self.expression(ctx, at);
        let mut exits = Vec::new();
        for node in spine.into_iter().rev() {
            let mut span = self.ast.span(node);
            // An operator is placed at the operator.
            if let Some(Node::Binary { position, .. }) = self.ast.get(node) {
                span = Span::new(position, span.end);
            }
            let (left, right, logical) = self.chain_operands(node).expect("collected as a link");
            if let Some(op) = logical {
                // The same instruction the two-operand form uses, it keeps the left operand and
                // jumps, or pops it and falls through to the next one.
                let make = match op {
                    LogicalOp::And => Instr::JumpIfFalseElsePop,
                    LogicalOp::Or => Instr::JumpIfTrueElsePop,
                    LogicalOp::Nullish => Instr::JumpIfNullishElsePop,
                };
                exits.push(ctx.emit_jump(make, span));
                let range = self.operator_range(self.ast.span(left), self.ast.span(right));
                self.cover(ctx, range);
                self.expression(ctx, right);
            } else {
                let Some(Node::Binary { op, .. }) = self.ast.get(node) else {
                    unreachable!("a link with no logical operator is a binary one")
                };
                self.expression(ctx, right);
                ctx.emit(binary_instr(op), span);
            }
        }
        for exit in exits {
            ctx.patch(exit);
        }
    }

    fn expression_inner(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        let span = self.ast.span(id);
        match self.ast.node(id) {
            Node::SmallInt(value) => {
                ctx.emit(Instr::PushInt(value), span);
            }
            Node::Number(index) => {
                let value = self.ast.number(index);
                Self::emit_number(ctx, value, span);
            }
            Node::Str(index) => {
                let ast = self.ast;
                let constant = self.string_constant(ctx, ast.text(index));
                ctx.emit(Instr::PushConst(constant), span);
            }
            Node::Bool(value) => {
                ctx.emit(
                    if value {
                        Instr::PushTrue
                    } else {
                        Instr::PushFalse
                    },
                    span,
                );
            }
            Node::Null => {
                ctx.emit(Instr::PushNull, span);
            }
            Node::This => self.emit_this(ctx, span),
            Node::Ident(name) => self.emit_load(ctx, name, span),
            Node::Array(list) => self.array_literal(ctx, list, span),
            Node::Object(list) => self.object_literal(ctx, list, span),
            Node::Template { quasis, exprs } => self.template(ctx, quasis, exprs, span),
            Node::Sequence(list) => {
                let items: Vec<NodeId> = self.ast.list(list).to_vec();
                for (n, item) in items.iter().enumerate() {
                    self.expression(ctx, *item);
                    if n + 1 < items.len() {
                        ctx.emit(Instr::Pop, span);
                    }
                }
            }
            Node::Unary { op, argument } => self.unary(ctx, op, argument, span),
            Node::Update {
                op,
                prefix,
                argument,
                position,
            } => self.update(ctx, op, prefix, argument, Span::new(position, span.end)),
            Node::Binary {
                op,
                left,
                right,
                position,
            } => {
                // At the operator, where an error of the operation shows.
                let span = Span::new(position, span.end);
                // `#x in obj` asks whether the object was made by the class that declared `#x`. It
                // is not a property lookup, and there is no key a program could write for it.
                if let Some(Node::PrivateName(atom)) = self.ast.get(left) {
                    self.expression(ctx, right);
                    let name = self.private_atom(atom);
                    self.emit_load(ctx, name, span);
                    let line = self.name_constant(ctx, name);
                    ctx.emit(Instr::HasPrivate(line), span);
                    return;
                }
                // A chain of `+` with a string written in it is one join of its pieces.
                if op == BinaryOp::Add && self.string_chain(ctx, id) {
                    return;
                }
                // A power of two numbers written in the source, `2 ** 32`, is worked out here,
                // since compiled code calls out for every power it meets.
                if op == BinaryOp::Pow
                    && let (Some(base), Some(exponent)) =
                        (self.literal_number(left), self.literal_number(right))
                {
                    Self::emit_number(ctx, crate::vm::js_pow(base, exponent), span);
                    return;
                }
                // Both operands in frame slots is the shape of arithmetic on named values, and
                // the operator can read them itself rather than have them handed over.
                if let Some(fused) = self.binary_locals(ctx, op, left, right) {
                    ctx.emit(fused, span);
                    return;
                }
                // A name and a number written in the source, which is most of the arithmetic in a
                // program, `n - 1`, `i + 1`, `x * 2`.
                if let Some(fused) = self.binary_local_number(ctx, op, left, right) {
                    ctx.emit(fused, span);
                    return;
                }
                // A name and a property of a name, which is the shape of arithmetic that reaches
                // through objects, `dx * b.mass`, `a.x - b.x` once the left has a slot of its own.
                if let Some(fused) = self.binary_local_prop(ctx, op, left, right) {
                    ctx.emit(fused, span);
                    return;
                }
                self.expression(ctx, left);
                // A product added to what is already there. Left-associativity makes a sum of
                // three products two of these and one plain multiply.
                if let Some(fused) = self.binary_right_product(ctx, op, right) {
                    ctx.emit(fused, span);
                    return;
                }
                if let Some(fused) = self.binary_right_local(ctx, op, right) {
                    ctx.emit(fused, span);
                    return;
                }
                // The right operand a property of a named value, which is the other half of the
                // same shape, `dx * b.mass` is a read whose only purpose is to be taken back.
                if let Some(fused) = self.binary_right_prop(ctx, op, right) {
                    ctx.emit(fused, span);
                    return;
                }
                self.expression(ctx, right);
                ctx.emit(binary_instr(op), span);
            }
            Node::Logical { op, left, right } => self.logical(ctx, op, left, right, span),
            Node::Conditional {
                test,
                consequent,
                alternate,
            } => {
                let to_else = self.condition(ctx, test, false, span);
                let then = self.operator_range(self.ast.span(test), self.ast.span(consequent));
                self.cover(ctx, then);
                self.expression(ctx, consequent);
                let to_end = ctx.emit_jump(Instr::Jump, span);
                for jump in to_else {
                    ctx.patch(jump);
                }
                // Both arms leave one value, so the depth after the join is the depth after one.
                ctx.depth -= 1;
                let other =
                    self.operator_range(self.ast.span(consequent), self.ast.span(alternate));
                self.cover(ctx, other);
                self.expression(ctx, alternate);
                ctx.patch(to_end);
            }
            Node::Assign {
                op,
                target,
                value,
                position,
            } => self.assignment(ctx, op, target, value, Span::new(position, span.end)),
            Node::Member { .. } => self.member(ctx, id, span),
            // What is called or passed is not named for what the call is assigned to, but a class
            // among its arguments has its computed members named for the callee, as V8 has it.
            Node::Call { callee, .. } => {
                let before = self.begin_arguments(callee);
                self.call(ctx, id, span);
                self.infer.truncate(before);
            }
            Node::New { callee, arguments } => {
                let before = self.begin_arguments(callee);
                self.new_expression(ctx, callee, arguments, span);
                self.infer.truncate(before);
            }
            Node::OptionalChain(inner) => self.optional_chain(ctx, inner, span),
            Node::Function(func) => self.emit_closure(ctx, func, span),
            Node::Class(class) => self.emit_class(ctx, class, span),
            Node::Regex(pattern, flags) => {
                let ast = self.ast;
                // Canonical, so a literal compiled again finds its compiled pattern.
                let pattern_id = self.engine.strings.from_ref(ast.text(pattern));
                let pattern_id = self.engine.strings.intern(pattern_id);
                let flags_id = self.engine.strings.from_ref(ast.text(flags));
                let flags_id = self.engine.strings.intern(flags_id);
                let constant = ctx.constant(Constant::regexp(pattern_id, flags_id));
                ctx.emit(Instr::NewRegExp(constant), span);
            }
            Node::BigInt(digits, radix) => {
                let text = self.ast.text(digits).to_string();
                let parsed = crate::heap::bigint::BigInt::parse(&text, u32::from(radix))
                    .unwrap_or_else(crate::heap::bigint::BigInt::zero);
                let value = self.engine.new_bigint(&parsed);
                let id = crate::heap::bigint::BigIntId::from_raw(value.as_handle());
                let constant = ctx.constant(Constant::BigInt(id));
                ctx.emit(Instr::PushConst(constant), span);
            }
            Node::TaggedTemplate { tag, quasi } => self.tagged_template(ctx, tag, quasi, span),
            Node::MetaProperty { meta, .. } if meta == Atom::NEW => {
                self.emit_implicit(ctx, Atom::NEW_TARGET, span);
            }
            Node::MetaProperty { meta, .. } if meta == Atom::IMPORT => {
                ctx.emit(Instr::ImportMeta, span);
            }
            Node::ImportCall {
                source,
                options,
                phase,
            } => {
                self.expression(ctx, source);
                let argc = if options.is_some() {
                    self.expression(ctx, options);
                    2
                } else {
                    1
                };
                ctx.emit(Instr::ImportCall { argc, phase }, span);
            }
            Node::Super => {
                self.emit_super_base(ctx, span);
            }
            Node::Yield { argument, delegate } => {
                if delegate {
                    // `yield*` is written out as a loop, open, step, yield, repeat.
                    self.yield_delegate(ctx, argument, span);
                    let after = self.after_suspend(span.end);
                    self.cover_after(ctx, after, true);
                    return;
                }
                if argument.is_some() {
                    self.expression(ctx, argument);
                } else {
                    ctx.emit(Instr::PushUndefined, span);
                }
                // `yield v` in an async generator awaits `v` first.
                if Self::is_async(ctx) {
                    ctx.emit(Instr::Await, span);
                    ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
                }
                ctx.emit(Instr::Yield, span);
                self.resume_check(ctx, None, span);
                // What follows runs only once the generator is resumed.
                let after = self.after_suspend(span.end);
                self.cover_after(ctx, after, true);
            }
            Node::Await(argument) => {
                // `await` is a yield its driver resolves and resumes.
                self.expression(ctx, argument);
                // An `await` is never resumed with a return completion, the driver sends a value or
                // an error and nothing else. So there is no unwinding block to jump to.
                ctx.emit(Instr::Await, span);
                ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
                let after = self.after_suspend(span.end);
                self.cover_after(ctx, after, true);
            }
            other => {
                self.fail(format!("this expression is not supported yet: {other:?}"));
                ctx.emit(Instr::PushUndefined, span);
            }
        }
    }

    /// Emits an expression, naming an anonymous function or class after its binding.
    pub(super) fn expression_named(
        &mut self,
        ctx: &mut FunctionCtx,
        value: NodeId,
        target: NodeId,
    ) {
        // Only a bare identifier lends its name, not a parenthesised one.
        let lends = !self.ast.is_parenthesized(target);
        // A class takes its inferred name while it is being built, because a `static name` member
        // is defined afterwards and replaces it.
        if let (Some(Node::Class(class)), Some(Node::Ident(name))) =
            (self.ast.get(value), self.ast.get(target))
            && lends
            && self.ast.class(class).name == Atom::EMPTY
        {
            let span = self.ast.span(value);
            self.emit_class_named(ctx, class, name, span);
            return;
        }
        if let Some(Node::Ident(name)) = self.ast.get(target)
            && lends
        {
            self.named_by = self.anonymous_function(value).then_some(name);
        }
        self.expression(ctx, value);
        self.named_by = None;
        let anonymous = match self.ast.get(value) {
            Some(Node::Function(func)) => self.ast.func(func).name == Atom::EMPTY,
            Some(Node::Class(class)) => self.ast.class(class).name == Atom::EMPTY,
            _ => false,
        };
        if !anonymous {
            return;
        }
        if let Some(Node::Ident(name)) = self.ast.get(target)
            && lends
        {
            let constant = self.name_constant(ctx, name);
            let span = self.ast.span(target);
            ctx.emit(Instr::SetFunctionName(constant), span);
        }
    }

    /// Stacks a call's callee and the start of its arguments for the inferrer, answering what to
    /// cut back to.
    fn begin_arguments(&mut self, callee: NodeId) -> usize {
        let before = self.infer.len();
        self.infer.push(super::Inferred::Callee(callee));
        self.infer.push(super::Inferred::Arguments);
        before
    }

    /// Whether `value` is itself a function without a name, which the binding or key names.
    pub(super) fn anonymous_function(&self, value: NodeId) -> bool {
        matches!(self.ast.get(value), Some(Node::Function(func)) if self.ast.func(func).name == Atom::EMPTY)
    }

    fn array_literal(&mut self, ctx: &mut FunctionCtx, list: NodeList, span: Span) {
        let items: Vec<NodeId> = self.ast.list(list).to_vec();
        self.array_items(ctx, &items, span, None);
    }

    /// Fills an unpublished array in bounded groups of live operands.
    ///
    /// `call` places a spread's iteration where its error shows ([`message::callsite`]).
    ///
    /// [`message::callsite`]: crate::message::callsite
    fn array_items(
        &mut self,
        ctx: &mut FunctionCtx,
        items: &[NodeId],
        span: Span,
        call: Option<u32>,
    ) {
        const GROUP: usize = 64;
        let constants = items
            .iter()
            .take_while(|&&item| {
                item.is_none()
                    || matches!(
                        self.ast.node(item),
                        Node::SmallInt(_)
                            | Node::Number(_)
                            | Node::Str(_)
                            | Node::Bool(_)
                            | Node::Null
                    )
            })
            .count();
        // One scalar costs less bytecode storage than a descriptor and its pool/cache entry.
        let initial = if constants >= 2 { constants } else { 0 };
        if initial != 0 {
            let values: Box<[Value]> = items[..initial]
                .iter()
                .map(|&item| {
                    if item.is_none() {
                        return Value::EMPTY;
                    }
                    match self.ast.node(item) {
                        Node::SmallInt(value) => Value::int(value),
                        Node::Number(index) => Value::number(self.ast.number(index)),
                        // Interned as every literal is (`Compiler::string_constant`).
                        Node::Str(index) => {
                            let ast = self.ast;
                            let text = self.engine.strings.from_ref(ast.text(index));
                            Value::string(self.engine.strings.intern(text).raw())
                        }
                        Node::Bool(value) => Value::bool(value),
                        Node::Null => Value::NULL,
                        _ => unreachable!("the constant prefix contains only primitive literals"),
                    }
                })
                .collect();
            let kind = crate::heap::object::kind::of_all(&values);
            let index = ctx.constant(Constant::Array(Box::new(
                crate::bytecode::ArrayConstant::new(values, items.len() as u32, kind),
            )));
            ctx.emit(Instr::NewArrayConst(index), span);
        } else {
            ctx.emit(Instr::NewArray(items.len() as u32), span);
        }
        let spreads = items
            .iter()
            .filter(|&&item| matches!(self.ast.get(item), Some(Node::Spread(_))))
            .count();
        let mut at = initial;
        while at < items.len() {
            if let Some(Node::Spread(argument)) = self.ast.get(items[at]) {
                self.expression(ctx, argument);
                let place = match call {
                    None => crate::message::callsite::v8_position(self.ast, argument),
                    Some(call) if spreads == 1 && at + 1 == items.len() => call,
                    Some(_) => self.ast.span(items[at]).start,
                };
                ctx.emit(Instr::AppendSpread, Span::new(place, span.end));
                at += 1;
                continue;
            }
            let count = items[at..]
                .iter()
                .take(GROUP)
                .take_while(|&&item| !matches!(self.ast.get(item), Some(Node::Spread(_))))
                .count();
            for &item in &items[at..at + count] {
                if item.is_none() {
                    ctx.emit(Instr::PushEmpty, span);
                } else {
                    self.expression(ctx, item);
                }
            }
            ctx.emit(
                if count == 1 {
                    Instr::AppendElem
                } else {
                    Instr::AppendValues(count as u32)
                },
                span,
            );
            at += count;
        }
    }

    fn object_literal(&mut self, ctx: &mut FunctionCtx, list: NodeList, span: Span) {
        let items: Vec<NodeId> = self.ast.list(list).to_vec();
        if self.data_object_literal(ctx, &items, span) {
            return;
        }
        ctx.emit(Instr::NewObject, span);
        for item in items {
            let item_span = self.ast.span(item);
            match self.ast.node(item) {
                Node::Spread(argument) => {
                    self.expression(ctx, argument);
                    ctx.emit(Instr::ObjectSpread, item_span);
                }
                Node::Property {
                    key,
                    value,
                    kind,
                    computed,
                    ..
                } => {
                    if computed {
                        self.expression(ctx, key);
                        ctx.emit(Instr::ToPropertyKey, item_span);
                        // An anonymous class takes the key's name while it is built, before its
                        // static fields run. Anything else once it is made.
                        let class_from_key = kind == PropKind::Init
                            && matches!(self.ast.get(value), Some(Node::Class(class)) if self.ast.class(class).name == Atom::EMPTY);
                        if class_from_key {
                            self.class_naming = super::ClassNaming::FromKey;
                        }
                        self.expression(ctx, value);
                        self.class_naming = super::ClassNaming::Known;
                        // An anonymous function takes its name from the key, whatever the key
                        // turns out to be. A method has no name of its own, so it always does.
                        if !class_from_key && (kind != PropKind::Init || self.is_anonymous(value)) {
                            let which = match kind {
                                PropKind::Get => 1,
                                PropKind::Set => 2,
                                _ => 0,
                            };
                            ctx.emit(Instr::NameFromKey(which), item_span);
                        }
                        if kind != PropKind::Init && self.needs_home(value) {
                            // `object key function`, the object is two down.
                            ctx.emit(Instr::SetHome(2), item_span);
                        }
                        let instr = match kind {
                            PropKind::Get => Instr::DefineComputedGetter,
                            PropKind::Set => Instr::DefineComputedSetter,
                            _ => Instr::DefineComputed,
                        };
                        ctx.emit(instr, item_span);
                        continue;
                    }
                    let name = self.property_name(key);
                    // `{__proto__: x}` sets the prototype rather than defining a property, but only
                    // in exactly this form, not shorthand, not a method, not computed.
                    if kind == PropKind::Init
                        && name == Atom::DUNDER_PROTO
                        && !self.is_shorthand(item)
                    {
                        self.expression(ctx, value);
                        ctx.emit(Instr::SetProto, item_span);
                        continue;
                    }
                    let constant = self.name_constant(ctx, name);
                    self.infer.push(super::Inferred::Key(name));
                    if kind != PropKind::Init || !self.class_named_by_key(ctx, value, name) {
                        if kind == PropKind::Init {
                            self.named_by = self.anonymous_function(value).then_some(name);
                        }
                        self.expression(ctx, value);
                        self.named_by = None;
                        if matches!(kind, PropKind::Init | PropKind::Method)
                            && self.is_anonymous(value)
                        {
                            ctx.emit(Instr::SetFunctionName(constant), item_span);
                        }
                    }
                    self.infer.pop();
                    // An accessor is named for what it does as well as for what it is on,
                    // `({ get id() {} })`'s getter is `"get id"`.
                    if matches!(kind, PropKind::Get | PropKind::Set) {
                        let text = self.engine.interner.resolve(name).to_string();
                        let word = if kind == PropKind::Get { "get" } else { "set" };
                        let named = self.name_constant_text(ctx, &format!("{word} {text}"));
                        ctx.emit(Instr::SetFunctionName(named), item_span);
                    }
                    if kind != PropKind::Init && self.needs_home(value) {
                        // Only a method form gets a home, `{m: function(){}}` having no `super`.
                        ctx.emit(Instr::SetHome(1), item_span);
                    }
                    let instr = match kind {
                        PropKind::Get => Instr::DefineGetter(constant),
                        PropKind::Set => Instr::DefineSetter(constant),
                        _ => Instr::DefineProp(constant),
                    };
                    ctx.emit(instr, item_span);
                }
                _ => self.fail("this cannot be part of an object literal"),
            }
        }
    }

    /// A fresh literal's data layout allocated once, values and duplicates in source order.
    fn data_object_literal(&mut self, ctx: &mut FunctionCtx, items: &[NodeId], span: Span) -> bool {
        if items.is_empty() {
            return false;
        }
        let mut keys = Vec::new();
        let mut fields = Vec::with_capacity(items.len());
        for &item in items {
            let Node::Property {
                key,
                value,
                kind: kind @ (PropKind::Init | PropKind::Method),
                computed: false,
                ..
            } = self.ast.node(item)
            else {
                return false;
            };
            let name = self.property_name(key);
            if name == Atom::DUNDER_PROTO && !self.is_shorthand(item) {
                return false;
            }
            let PropertyKey::Name(key) = self.engine.atom_key(name) else {
                return false;
            };
            let slot = if let Some(slot) = keys.iter().position(|&held| held == key) {
                slot
            } else {
                if keys.len() >= crate::heap::shape::DICTIONARY_THRESHOLD as usize {
                    return false;
                }
                let slot = keys.len();
                keys.push(key);
                slot
            };
            fields.push((self.ast.span(item), value, key, slot as u32, name, kind));
        }
        let index = ctx.constant(Constant::Object {
            keys: keys.into_boxed_slice(),
        });
        ctx.emit(Instr::NewObjectConst(index), span);
        for (item_span, value, key, slot, name, kind) in fields {
            self.infer.push(super::Inferred::Key(name));
            if kind == PropKind::Method || !self.class_named_by_key(ctx, value, name) {
                if kind == PropKind::Init {
                    self.named_by = self.anonymous_function(value).then_some(name);
                }
                self.expression(ctx, value);
                self.named_by = None;
                if self.is_anonymous(value) {
                    let name = ctx.constant(Constant::String(key));
                    ctx.emit(Instr::SetFunctionName(name), item_span);
                }
            }
            self.infer.pop();
            if kind == PropKind::Method && self.needs_home(value) {
                // `object function`, the object is one down.
                ctx.emit(Instr::SetHome(1), item_span);
            }
            // Below the dictionary threshold, so sixteen bits.
            let slot =
                u16::try_from(slot).expect("a literal's layout stops short of a dictionary's");
            ctx.emit(Instr::InitProp { slot, site: index }, item_span);
        }
        true
    }

    /// Whether a property was written in the shorthand form.
    fn is_shorthand(&self, item: NodeId) -> bool {
        matches!(
            self.ast.get(item),
            Some(Node::Property {
                shorthand: true,
                ..
            })
        )
    }

    /// An anonymous class named by its key while it is built.
    fn class_named_by_key(&mut self, ctx: &mut FunctionCtx, value: NodeId, name: Atom) -> bool {
        let Some(Node::Class(class)) = self.ast.get(value) else {
            return false;
        };
        if self.ast.class(class).name != Atom::EMPTY {
            return false;
        }
        let span = self.ast.span(value);
        self.emit_class_named(ctx, class, name, span);
        true
    }

    /// Whether a method reads its home object, by `super.x` or a direct `eval` that may.
    fn needs_home(&self, value: NodeId) -> bool {
        match self.ast.get(value) {
            Some(Node::Function(func)) => self
                .ast
                .func(func)
                .flags
                .intersects(FuncFlags::USES_SUPER.union(FuncFlags::ENCLOSES_EVAL)),
            _ => true,
        }
    }

    /// Whether a value is a function or class with no name of its own.
    pub(super) fn is_anonymous(&self, value: NodeId) -> bool {
        match self.ast.get(value) {
            Some(Node::Function(func)) => self.ast.func(func).name == Atom::EMPTY,
            Some(Node::Class(class)) => self.ast.class(class).name == Atom::EMPTY,
            _ => false,
        }
    }

    /// The atom a non-computed property key spells, whatever kind of literal it was written as.
    pub(super) fn property_name(&mut self, key: NodeId) -> Atom {
        match self.ast.node(key) {
            Node::Ident(atom) | Node::PrivateName(atom) => atom,
            Node::Str(index) => {
                let ast = self.ast;
                self.engine.interner.intern_ref(ast.text(index))
            }
            Node::SmallInt(value) => {
                let text = value.to_string();
                self.engine.interner.intern(&text)
            }
            Node::Number(index) => {
                let text = crate::numeric::to_string(self.ast.number(index));
                self.engine.interner.intern(&text)
            }
            // `{ 1n: "a" }` names the property "1", a numeric literal key is the *string* the value
            // converts to, and a bigint's is its digits without the `n`.
            Node::BigInt(digits, radix) => {
                let text = self.ast.text(digits).clone().to_string();
                let parsed = crate::heap::bigint::BigInt::parse(&text, u32::from(radix))
                    .unwrap_or_else(crate::heap::bigint::BigInt::zero);
                self.engine.interner.intern(&parsed.to_string_radix(10))
            }
            _ => Atom::EMPTY,
        }
    }

    /// `` tag`a${b}c` ``, the tag is called with the literal parts and then the substitutions.
    fn tagged_template(&mut self, ctx: &mut FunctionCtx, tag: NodeId, quasi: NodeId, span: Span) {
        let Node::Template { quasis, exprs } = self.ast.node(quasi) else {
            return;
        };

        // A method tag keeps its receiver, `` obj.tag`x` `` runs with `this` set to `obj`.
        if let Some(Node::Member {
            object,
            property,
            computed,
            ..
        }) = self.ast.get(tag)
        {
            self.expression(ctx, object);
            ctx.emit(Instr::Dup, span);
            if computed {
                self.expression(ctx, property);
                ctx.emit(Instr::GetElem, span);
            } else {
                let name = self.property_name(property);
                let constant = self.name_constant(ctx, name);
                ctx.emit(Instr::GetProp(constant), span);
            }
            ctx.emit(Instr::Swap, span);
        } else {
            self.expression(ctx, tag);
            ctx.emit(Instr::PushUndefined, span);
        }

        let parts: Vec<NodeId> = self.ast.list(quasis).to_vec();
        let mut cooked = Vec::with_capacity(parts.len());
        let mut raw = Vec::with_capacity(parts.len());
        for part in parts {
            let Node::TemplateElement {
                cooked: value,
                raw: source,
            } = self.ast.node(part)
            else {
                continue;
            };
            cooked.push(if value.is_some() {
                let ast = self.ast;
                self.engine.strings.from_ref(ast.text(value))
            } else {
                crate::heap::string::StringId::NONE
            });
            let ast = self.ast;
            raw.push(self.engine.strings.from_ref(ast.text(source)));
        }
        let constant = ctx.constant(Constant::TemplateStrings(Box::new(
            crate::bytecode::TemplateConstant { cooked, raw },
        )));
        ctx.emit(Instr::TemplateObject(constant), span);

        let values: Vec<NodeId> = self.ast.list(exprs).to_vec();
        for value in &values {
            self.expression(ctx, *value);
        }
        // The call is where its template is.
        ctx.emit(
            Instr::Call(values.len() as u32 + 1),
            Span::new(self.ast.span(quasi).start, span.end),
        );
    }

    fn template(&mut self, ctx: &mut FunctionCtx, quasis: NodeList, exprs: NodeList, span: Span) {
        let parts: Vec<NodeId> = self.ast.list(quasis).to_vec();
        let values: Vec<NodeId> = self.ast.list(exprs).to_vec();
        // Every part is pushed and joined by one instruction, each converted in order.
        let mut count = 0u32;
        for (n, &part) in parts.iter().enumerate() {
            let Node::TemplateElement { cooked, .. } = self.ast.node(part) else {
                continue;
            };
            if cooked.is_some() {
                let ast = self.ast;
                let text = ast.text(cooked);
                if !text.is_empty() || (count == 0 && parts.len() == 1) {
                    let constant = self.string_constant(ctx, text);
                    ctx.emit(Instr::PushConst(constant), span);
                    count += 1;
                }
            }
            if let Some(&value) = values.get(n) {
                self.expression(ctx, value);
                ctx.emit(Instr::ToStringOp, span);
                count += 1;
            }
        }
        match count {
            0 => {
                let empty = self.engine.strings.empty();
                let constant = ctx.constant(Constant::String(empty));
                ctx.emit(Instr::PushConst(constant), span);
            }
            1 => {}
            _ => {
                ctx.emit(Instr::Concat(count), span);
            }
        }
    }

    /// A run of prefix operators, compiled in a loop from the innermost out, so a long one nests no
    /// deeper than one.
    ///
    /// A `delete` ends the run, its operand is a reference rather than a value.
    fn unary(&mut self, ctx: &mut FunctionCtx, op: UnaryOp, argument: NodeId, span: Span) {
        let (mut op, mut argument, mut span) = (op, argument, span);
        let mut outer: Vec<(UnaryOp, Span)> = Vec::new();
        while op != UnaryOp::Delete
            && let Some(Node::Unary {
                op: inner,
                argument: inner_argument,
            }) = self.ast.get(argument)
            && inner != UnaryOp::Delete
        {
            outer.push((op, span));
            span = self.ast.span(argument);
            (op, argument) = (inner, inner_argument);
        }
        self.unary_one(ctx, op, argument, span);
        for &(op, span) in outer.iter().rev() {
            let instr = match op {
                UnaryOp::Neg => Instr::Neg,
                UnaryOp::Plus => Instr::Pos,
                UnaryOp::Not => Instr::Not,
                UnaryOp::BitNot => Instr::BitNot,
                UnaryOp::Void => Instr::Void,
                UnaryOp::Typeof => Instr::TypeOf,
                UnaryOp::Delete => unreachable!("a delete ends the run"),
            };
            ctx.emit(instr, span);
        }
    }

    /// One prefix operator and its operand.
    fn unary_one(&mut self, ctx: &mut FunctionCtx, op: UnaryOp, argument: NodeId, span: Span) {
        match op {
            // `typeof nothing` does not throw, so an unbound name is read the forgiving way.
            UnaryOp::Typeof => {
                if let Some(Node::Ident(name)) = self.ast.get(argument)
                    && (self.resolve_visible(ctx, name).is_none() || self.shadowable(ctx, name))
                    && !self.means_arguments(ctx, name)
                {
                    let constant = self.name_constant(ctx, name);
                    let instr = if self.dynamic_names {
                        Instr::TypeOfName(constant)
                    } else {
                        Instr::GetGlobalOrUndefined(constant)
                    };
                    ctx.emit(instr, span);
                    ctx.emit(Instr::TypeOf, span);
                    return;
                }
                self.expression(ctx, argument);
                ctx.emit(Instr::TypeOf, span);
            }
            UnaryOp::Delete => self.delete(ctx, argument, span),
            // A negative literal is a constant, `i !== -1` compared with `-1`, not with `1` negated
            // at every run. `-0` stays the double it is.
            UnaryOp::Neg if self.ast.numeric_value(argument).is_some() => {
                let value = self.ast.numeric_value(argument).expect("checked above");
                Self::emit_number(ctx, -value, span);
            }
            _ => {
                self.expression(ctx, argument);
                let instr = match op {
                    UnaryOp::Neg => Instr::Neg,
                    UnaryOp::Plus => Instr::Pos,
                    UnaryOp::Not => Instr::Not,
                    UnaryOp::BitNot => Instr::BitNot,
                    UnaryOp::Void => Instr::Void,
                    UnaryOp::Typeof | UnaryOp::Delete => unreachable!("handled above"),
                };
                ctx.emit(instr, span);
            }
        }
    }

    fn delete(&mut self, ctx: &mut FunctionCtx, argument: NodeId, span: Span) {
        // `delete a?.b` is `true` where the chain short-circuits, the object part is evaluated as a
        // chain is, and each of its short circuits lands on `true` rather than the delete.
        if let Some(Node::OptionalChain(chain)) = self.ast.get(argument)
            && let Some(Node::Member {
                object,
                property,
                computed,
                optional,
                ..
            }) = self.ast.get(chain)
            && !self.is_super(object)
        {
            let mut shorts = Chain::default();
            self.chain_link(ctx, object, &mut shorts);
            if optional {
                shorts.plain.push(ctx.emit_jump(Instr::JumpIfNullish, span));
                self.cover_link(ctx, object, self.ast.span(chain));
            }
            if computed {
                self.expression(ctx, property);
                ctx.emit(Instr::DeleteElem, span);
            } else {
                let name = self.property_name(property);
                let constant = self.name_constant(ctx, name);
                ctx.emit(Instr::DeleteProp(constant), span);
            }
            Self::short_circuits(ctx, shorts, Instr::PushTrue, span);
            return;
        }
        let inner = match self.ast.get(argument) {
            Some(Node::OptionalChain(chain)) => chain,
            _ => argument,
        };
        match self.ast.get(inner) {
            // `delete super.x` is a run-time `ReferenceError`, after `this` and the key are read.
            Some(Node::Member {
                object,
                property,
                computed,
                ..
            }) if self.is_super(object) => {
                self.emit_this(ctx, span);
                ctx.emit(Instr::Pop, span);
                if computed {
                    self.expression(ctx, property);
                    ctx.emit(Instr::Pop, span);
                }
                let index = self.constant_message(ctx, crate::message::Message::UnsupportedSuper);
                ctx.emit(Instr::ThrowReference(index), span);
                ctx.emit(Instr::PushUndefined, span);
            }
            Some(Node::Member {
                object,
                property,
                computed,
                ..
            }) => {
                self.expression(ctx, object);
                if computed {
                    self.expression(ctx, property);
                    ctx.emit(Instr::DeleteElem, span);
                } else {
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    ctx.emit(Instr::DeleteProp(constant), span);
                }
            }
            // `delete x` on a binding answers `false` without evaluating anything.
            Some(Node::Ident(name))
                if !self.shadowable(ctx, name) && self.resolve_visible(ctx, name).is_some() =>
            {
                ctx.emit(Instr::PushFalse, span);
            }
            // Undeletable, unless a `with` above is holding a property of that name, which only the
            // run time knows, so the question is asked there.
            Some(Node::Ident(name))
                if self.means_arguments(ctx, name) && !self.behind_with(name) =>
            {
                ctx.emit(Instr::PushFalse, span);
            }
            // Anything else is looked for at run time.
            Some(Node::Ident(name)) => {
                let constant = self.name_constant(ctx, name);
                ctx.emit(Instr::DeleteName(constant), span);
            }
            _ => {
                // `delete x` on anything that is not a reference is `true`, having evaluated it, as
                // the chain it is, where it is one, `delete undefined?.()` calls nothing.
                self.expression(ctx, argument);
                ctx.emit(Instr::Pop, span);
                ctx.emit(Instr::PushTrue, span);
            }
        }
    }

    /// Emits an expression whose value nobody wants, leaving the stack as it was.
    pub(super) fn effect(&mut self, ctx: &mut FunctionCtx, id: NodeId, span: Span) {
        if id.is_none() {
            return;
        }
        match self.ast.node(id) {
            Node::Update {
                op,
                prefix,
                argument,
                position,
            } => {
                self.update_form(
                    ctx,
                    op,
                    prefix,
                    argument,
                    Span::new(position, span.end),
                    false,
                );
                return;
            }
            Node::Assign {
                op: AssignOp::Assign,
                target,
                value,
                position,
            } => {
                let span = Span::new(position, span.end);
                match self.ast.node(target) {
                    Node::ArrayPattern(_) | Node::ObjectPattern(_) => {
                        self.expression(ctx, value);
                        self.destructure(ctx, target, None, span);
                    }
                    // A name is the only target worth a shortcut, its reference costing nothing.
                    Node::Ident(name) if !self.is_by_name(ctx, name) => {
                        self.expression_inferred(ctx, value, target);
                        self.assign_to(ctx, target, span);
                    }
                    _ => {
                        self.assignment(ctx, AssignOp::Assign, target, value, span);
                        ctx.emit(Instr::Pop, span);
                    }
                }
                return;
            }
            // The value of `a, b` is `b`, so only the last one is the one being discarded, but
            // every one of them is evaluated, and the earlier ones were already for effect.
            Node::Sequence(list) => {
                let items: Vec<NodeId> = self.ast.list(list).to_vec();
                for item in items {
                    let item_span = self.ast.span(item);
                    self.effect_deeper(ctx, item, item_span);
                }
                return;
            }
            _ => {}
        }
        self.expression(ctx, id);
        // An unused property assignment drops the value where written, where nothing jumps between.
        let plain = matches!(
            self.ast.get(id),
            Some(Node::Assign { op, .. })
                if !matches!(op, AssignOp::And | AssignOp::Or | AssignOp::Nullish)
        );
        if plain {
            // An unused compound member assignment fuses the operator and the write, depth
            // recounted.
            let count = ctx.code.instrs.len();
            if count >= 2
                && let Some(Instr::SetProp(index)) = ctx.code.instrs.last().copied()
                && let Some((read, fused)) = match ctx.code.instrs[count - 2] {
                    Instr::Add => Some((None, Instr::AddIntoProp(index))),
                    Instr::Sub => Some((None, Instr::SubIntoProp(index))),
                    Instr::Mul => Some((None, Instr::MulIntoProp(index))),
                    Instr::AddLocal { b } => Some((Some(b), Instr::AddIntoProp(index))),
                    Instr::SubLocal { b } => Some((Some(b), Instr::SubIntoProp(index))),
                    Instr::MulLocal { b } => Some((Some(b), Instr::MulIntoProp(index))),
                    _ => None,
                }
            {
                debug_assert!(
                    ctx.jumps.last().is_none_or(|&at| (at as usize) < count - 2),
                    "a jump taken back"
                );
                let read_at = ctx.code.spans.building()[count - 2];
                ctx.code.instrs.truncate(count - 2);
                ctx.code.spans.building().truncate(count - 2);
                // The object, old value and right side are back on the stack.
                match read {
                    None => ctx.depth += 2,
                    Some(local) => {
                        ctx.depth += 1;
                        ctx.emit(
                            Instr::GetLocal(u32::from(local)),
                            Span::new(read_at, read_at),
                        );
                    }
                }
                ctx.emit(fused, span);
                return;
            }
            match ctx.code.instrs.last().copied() {
                Some(Instr::SetProp(index)) => {
                    *ctx.code.instrs.last_mut().expect("just looked") = Instr::SetPropDrop(index);
                    // The write left the value behind, and the dropping one does not.
                    ctx.depth -= 1;
                    return;
                }
                Some(Instr::SetElem) => {
                    *ctx.code.instrs.last_mut().expect("just looked") = Instr::SetElemDrop;
                    ctx.depth -= 1;
                    return;
                }
                _ => {}
            }
        }
        ctx.emit(Instr::Pop, span);
    }

    /// [`Compiler::effect`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    fn effect_deeper(&mut self, ctx: &mut FunctionCtx, id: NodeId, span: Span) {
        if self.room() {
            self.effect(ctx, id, span);
        }
    }

    fn update(
        &mut self,
        ctx: &mut FunctionCtx,
        op: UpdateOp,
        prefix: bool,
        argument: NodeId,
        span: Span,
    ) {
        self.update_form(ctx, op, prefix, argument, span, true);
    }

    /// Annex B, `f() = 1` calls then refuses the assignment in sloppy code.
    fn refused_call_target(
        &mut self,
        ctx: &mut FunctionCtx,
        target: NodeId,
        span: Span,
        message: Message,
    ) -> bool {
        if ctx.code.flags.contains(CodeFlags::STRICT)
            || !matches!(self.ast.node(target), Node::Call { .. })
        {
            return false;
        }
        self.expression(ctx, target);
        ctx.emit(Instr::Pop, span);
        let text = self.engine.string(message.template());
        let index = ctx.constant(Constant::String(text));
        ctx.emit(Instr::ThrowReference(index), span);
        // The tracked depth goes on as the expression would have left it.
        true
    }

    fn update_form(
        &mut self,
        ctx: &mut FunctionCtx,
        op: UpdateOp,
        prefix: bool,
        argument: NodeId,
        span: Span,
        used: bool,
    ) {
        // The old value has to be `ToNumeric`d before it is handed back, so that `x++` on `"1"`
        // gives `1` and not `"1"`.
        match self.ast.node(argument) {
            Node::Ident(name) => {
                // As for a compound assignment, a name looked up at run time is resolved once, so
                // that a getter which deletes the property cannot send the write elsewhere.
                let step = if op == UpdateOp::Inc {
                    Instr::Inc
                } else {
                    Instr::Dec
                };
                if self.is_by_name(ctx, name) {
                    let index = self.name_constant(ctx, name);
                    ctx.emit(Instr::GetNameRef(index), span);
                    // The base is underneath the value all the way to the write, so a postfix's
                    // answer, the old value, goes into a local rather than being juggled past it.
                    let held = if used && !prefix {
                        ctx.emit(Instr::ToNumeric, span);
                        ctx.emit(Instr::Dup, span);
                        let slot = ctx.locals;
                        ctx.locals += 1;
                        ctx.emit(Instr::SetLocal(slot), span);
                        Some(slot)
                    } else {
                        if used {
                            ctx.emit(Instr::ToNumeric, span);
                        }
                        None
                    };
                    ctx.emit(step, span);
                    ctx.emit(Instr::SetNameRef(index), span);
                    match held {
                        Some(slot) => {
                            ctx.emit(Instr::Pop, span);
                            ctx.emit(Instr::GetLocal(slot), span);
                        }
                        None if !used => {
                            ctx.emit(Instr::Pop, span);
                        }
                        None => {}
                    }
                    return;
                }
                // An unused frame-slot step is one in-place instruction.
                if !used && let Some(slot) = self.plain_local(ctx, name) {
                    let up = u16::from(op == UpdateOp::Inc);
                    ctx.emit(Instr::StepLocal { slot, up }, span);
                    return;
                }
                // A used frame-slot postfix step is one instruction too.
                if used
                    && !prefix
                    && let Some(slot) = self.plain_local(ctx, name)
                {
                    let up = u16::from(op == UpdateOp::Inc);
                    ctx.emit(Instr::PostStepLocal { slot, up }, span);
                    return;
                }
                // The same for a top-level script `var`.
                if !used
                    && Self::narrow_room(ctx, 1)
                    && let Some(index) = self.plain_global(ctx, name)
                    && let Ok(index) = u16::try_from(index)
                {
                    let up = u16::from(op == UpdateOp::Inc);
                    ctx.emit(Instr::StepGlobal { index, up }, span);
                    return;
                }
                self.emit_load(ctx, name, span);
                // The old value is coerced before it is handed back.
                if used {
                    ctx.emit(Instr::ToNumeric, span);
                    if !prefix {
                        ctx.emit(Instr::Dup, span);
                    }
                }
                ctx.emit(step, span);
                if used && prefix {
                    ctx.emit(Instr::Dup, span);
                }
                self.emit_store(ctx, name, span);
            }
            Node::Member {
                object, property, ..
            } if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                    return;
                };
                let step = if op == UpdateOp::Inc {
                    Instr::Inc
                } else {
                    Instr::Dec
                };
                let name = self.private_atom(atom);
                self.expression(ctx, object);
                self.emit_load(ctx, name, span);
                ctx.emit(Instr::DupSecond, span);
                ctx.emit(Instr::DupSecond, span);
                let line = self.name_constant(ctx, name);
                ctx.emit(Instr::GetPrivate(line), self.at_property(property, span));
                ctx.emit(Instr::ToNumeric, span);
                // The prefix shape where nobody wants the answer, the old value needing no
                // carrying.
                if prefix || !used {
                    ctx.emit(step, span);
                    let line = self.name_constant(ctx, name);
                    ctx.emit(Instr::SetPrivate(line), self.at_property(property, span));
                    if !used {
                        ctx.emit(Instr::Pop, span);
                    }
                } else {
                    // `object name old` to `old object name`, two rotations of three.
                    ctx.emit(Instr::Rot3Down, span);
                    ctx.emit(Instr::Rot3Down, span);
                    ctx.emit(Instr::Peek(2), span);
                    ctx.emit(step, span);
                    let line = self.name_constant(ctx, name);
                    ctx.emit(Instr::SetPrivate(line), self.at_property(property, span));
                    ctx.emit(Instr::Pop, span);
                }
            }
            // `super.x++` reads and writes above the home object, `this` the receiver.
            Node::Member {
                object,
                property,
                computed,
                ..
            } if self.is_super(object) => {
                let step = if op == UpdateOp::Inc {
                    Instr::Inc
                } else {
                    Instr::Dec
                };
                if computed {
                    self.emit_super_key_first(ctx, property, span);
                    ctx.emit(Instr::ToPropertyKey, span);
                    ctx.emit(Instr::DupSecond, span);
                    ctx.emit(Instr::DupSecond, span);
                    self.emit_super_op(ctx, Instr::GetElemSuper, span);
                    ctx.emit(Instr::ToNumeric, span);
                    // The prefix shape where nobody wants the answer, the old value needing no
                    // carrying.
                    if prefix || !used {
                        ctx.emit(step, span);
                        self.emit_super_op(ctx, Instr::SetElemSuper, span);
                        if !used {
                            ctx.emit(Instr::Pop, span);
                        }
                    } else {
                        ctx.emit(Instr::Rot3Down, span);
                        ctx.emit(Instr::Rot3Down, span);
                        ctx.emit(Instr::Peek(2), span);
                        ctx.emit(step, span);
                        self.emit_super_op(ctx, Instr::SetElemSuper, span);
                        ctx.emit(Instr::Pop, span);
                    }
                } else {
                    self.emit_super_base(ctx, span);
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    // The write's own line, as the plain form's below.
                    let write = self.name_constant(ctx, name);
                    ctx.emit(Instr::Dup, span);
                    self.emit_super_op(ctx, Instr::GetPropSuper(constant), span);
                    ctx.emit(Instr::ToNumeric, span);
                    // The prefix shape where nobody wants the answer, the old value needing no
                    // carrying.
                    if prefix || !used {
                        ctx.emit(step, span);
                        self.emit_super_op(ctx, Instr::SetPropSuper(write), span);
                        if !used {
                            ctx.emit(Instr::Pop, span);
                        }
                    } else {
                        ctx.emit(Instr::Swap, span);
                        ctx.emit(Instr::DupSecond, span);
                        ctx.emit(step, span);
                        self.emit_super_op(ctx, Instr::SetPropSuper(write), span);
                        ctx.emit(Instr::Pop, span);
                    }
                }
            }
            Node::Member {
                object,
                property,
                computed,
                ..
            } => {
                // The postfix old value waits under the reference.
                let step = if op == UpdateOp::Inc {
                    Instr::Inc
                } else {
                    Instr::Dec
                };
                self.expression(ctx, object);
                if computed {
                    self.expression(ctx, property);
                    ctx.emit(Instr::ToPropertyKey, span);
                    ctx.emit(Instr::DupSecond, span);
                    ctx.emit(Instr::DupSecond, span);
                    ctx.emit(Instr::GetElem, span);
                    ctx.emit(Instr::ToNumeric, span);
                    // The prefix shape where nobody wants the answer, the old value needing no
                    // carrying.
                    if prefix || !used {
                        ctx.emit(step, span);
                        ctx.emit(Instr::SetElem, span);
                        if !used {
                            ctx.emit(Instr::Pop, span);
                        }
                    } else {
                        // `object key old` to `old object key`, two rotations of three.
                        ctx.emit(Instr::Rot3Down, span);
                        ctx.emit(Instr::Rot3Down, span);
                        ctx.emit(Instr::Peek(2), span);
                        ctx.emit(step, span);
                        ctx.emit(Instr::SetElem, span);
                        ctx.emit(Instr::Pop, span);
                    }
                } else {
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    // The write's own cache line, separate from the read's.
                    let write = self.name_constant(ctx, name);
                    ctx.emit(Instr::Dup, span);
                    ctx.emit(Instr::GetProp(constant), span);
                    ctx.emit(Instr::ToNumeric, span);
                    // The prefix shape where nobody wants the answer, the old value needing no
                    // carrying.
                    if prefix || !used {
                        ctx.emit(step, span);
                        ctx.emit(Instr::SetProp(write), span);
                        if !used {
                            ctx.emit(Instr::Pop, span);
                        }
                    } else {
                        // `object old` to `old object`.
                        ctx.emit(Instr::Swap, span);
                        ctx.emit(Instr::DupSecond, span);
                        ctx.emit(step, span);
                        ctx.emit(Instr::SetProp(write), span);
                        ctx.emit(Instr::Pop, span);
                    }
                }
            }
            _ => {
                let message = if prefix {
                    Message::InvalidLhsInPrefixOp
                } else {
                    Message::InvalidLhsInPostfixOp
                };
                if !self.refused_call_target(ctx, argument, span, message) {
                    self.fail("this cannot be the operand of `++` or `--`");
                }
                ctx.emit(Instr::PushUndefined, span);
            }
        }
    }

    fn logical(
        &mut self,
        ctx: &mut FunctionCtx,
        op: LogicalOp,
        left: NodeId,
        right: NodeId,
        span: Span,
    ) {
        self.expression(ctx, left);
        let make = match op {
            LogicalOp::And => Instr::JumpIfFalseElsePop,
            LogicalOp::Or => Instr::JumpIfTrueElsePop,
            LogicalOp::Nullish => Instr::JumpIfNullishElsePop,
        };
        // The short circuit leaves the left operand, both paths ending one deep.
        let out = ctx.emit_jump(make, span);
        let range = self.operator_range(self.ast.span(left), self.ast.span(right));
        self.cover(ctx, range);
        self.expression(ctx, right);
        ctx.patch(out);
    }

    /// The value of `init`, named and inferred for its binding ([`Compiler::inference_for`]).
    pub(super) fn expression_inferred(
        &mut self,
        ctx: &mut FunctionCtx,
        init: NodeId,
        target: NodeId,
    ) {
        let before = self.begin_inference(target);
        self.expression_named(ctx, init, target);
        self.end_inference(before);
    }

    fn assignment(
        &mut self,
        ctx: &mut FunctionCtx,
        op: AssignOp,
        target: NodeId,
        value: NodeId,
        span: Span,
    ) {
        let before = self.begin_inference(target);
        self.assignment_inner(ctx, op, target, value, span);
        self.end_inference(before);
    }

    fn assignment_inner(
        &mut self,
        ctx: &mut FunctionCtx,
        op: AssignOp,
        target: NodeId,
        value: NodeId,
        span: Span,
    ) {
        // `(x = y) = 1` is refused.
        if matches!(
            self.ast.node(target),
            Node::Assign {
                op: AssignOp::Assign,
                ..
            } | Node::AssignPattern { .. }
        ) {
            self.fail("this cannot be assigned to");
            ctx.emit(Instr::PushUndefined, span);
            return;
        }
        if op == AssignOp::Assign {
            // Annex B again, the call on the left is made, the assignment is refused, and nothing
            // on the right is evaluated at all, which is the order the web depends on.
            if self.refused_call_target(ctx, target, span, Message::InvalidLhsInAssignment) {
                ctx.emit(Instr::PushUndefined, span);
                return;
            }
            match self.ast.node(target) {
                Node::ArrayPattern(_) | Node::ObjectPattern(_) => {
                    self.expression(ctx, value);
                    ctx.emit(Instr::Dup, span);
                    self.destructure(ctx, target, None, span);
                    return;
                }
                // A member target's reference is evaluated before the right-hand side.
                Node::Member {
                    object, property, ..
                } if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                    let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                        return;
                    };
                    let name = self.private_atom(atom);
                    self.expression(ctx, object);
                    self.emit_load(ctx, name, span);
                    self.expression(ctx, value);
                    let line = self.name_constant(ctx, name);
                    ctx.emit(
                        Instr::SetPrivate(line),
                        self.private_write_at(name, property, span),
                    );
                    return;
                }
                Node::Member {
                    object,
                    property,
                    computed,
                    ..
                } if self.is_super(object) => {
                    if computed {
                        self.emit_super_key_first(ctx, property, span);
                        self.expression(ctx, value);
                        self.emit_super_op(ctx, Instr::SetElemSuper, span);
                    } else {
                        self.emit_super_base(ctx, span);
                        let name = self.property_name(property);
                        let constant = self.name_constant(ctx, name);
                        self.expression(ctx, value);
                        self.emit_super_op(ctx, Instr::SetPropSuper(constant), span);
                    }
                    return;
                }
                Node::Member {
                    object,
                    property,
                    computed,
                    ..
                } => {
                    // A property of `this`, what a constructor's instances are sized by.
                    if matches!(self.ast.node(object), Node::This) {
                        ctx.code.expected_properties =
                            ctx.code.expected_properties.saturating_add(1);
                    }
                    self.expression(ctx, object);
                    if computed {
                        self.expression(ctx, property);
                        self.expression(ctx, value);
                        ctx.emit(Instr::SetElem, span);
                    } else {
                        let name = self.property_name(property);
                        let constant = self.name_constant(ctx, name);
                        self.expression(ctx, value);
                        ctx.emit(Instr::SetProp(constant), span);
                    }
                    return;
                }
                // A run-time name is resolved before the value is worked out.
                Node::Ident(name) if self.is_by_name(ctx, name) => {
                    let index = self.name_constant(ctx, name);
                    ctx.emit(Instr::ResolveName(index), span);
                    self.expression_named(ctx, value, target);
                    ctx.emit(Instr::SetNameRef(index), span);
                    return;
                }
                // In strict code a reference to nothing refuses the write.
                Node::Ident(name)
                    if (ctx.code.flags.contains(CodeFlags::STRICT) || self.class_strict)
                        && self.is_free_global(ctx, name) =>
                {
                    let index = self.name_constant(ctx, name);
                    ctx.emit(Instr::CheckResolvable(index), span);
                    self.expression_named(ctx, value, target);
                    ctx.emit(Instr::SetGlobalChecked(index), span);
                    return;
                }
                _ => {
                    self.expression_named(ctx, value, target);
                    ctx.emit(Instr::Dup, span);
                    self.assign_to(ctx, target, span);
                    return;
                }
            }
        }

        if op.is_logical() {
            self.logical_assignment(ctx, op, target, value, span);
            return;
        }

        let binary = op.to_binary().expect("every remaining operator has one");
        match self.ast.node(target) {
            Node::Ident(name) => {
                // A run-time name is resolved once, the write going back through it.
                if self.is_by_name(ctx, name) {
                    let index = self.name_constant(ctx, name);
                    ctx.emit(Instr::GetNameRef(index), span);
                    self.expression(ctx, value);
                    ctx.emit(binary_instr(binary), span);
                    ctx.emit(Instr::SetNameRef(index), span);
                    return;
                }
                self.emit_load(ctx, name, span);
                self.expression(ctx, value);
                ctx.emit(binary_instr(binary), span);
                ctx.emit(Instr::Dup, span);
                self.emit_store(ctx, name, span);
            }
            Node::Member {
                object, property, ..
            } if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                    return;
                };
                let name = self.private_atom(atom);
                self.expression(ctx, object);
                self.emit_load(ctx, name, span);
                ctx.emit(Instr::DupSecond, span);
                ctx.emit(Instr::DupSecond, span);
                let line = self.name_constant(ctx, name);
                ctx.emit(Instr::GetPrivate(line), self.at_property(property, span));
                self.expression(ctx, value);
                ctx.emit(binary_instr(binary), span);
                let line = self.name_constant(ctx, name);
                ctx.emit(Instr::SetPrivate(line), self.at_property(property, span));
            }
            Node::Member {
                object,
                property,
                computed,
                ..
            } if self.is_super(object) => {
                if computed {
                    self.emit_super_key_first(ctx, property, span);
                    ctx.emit(Instr::ToPropertyKey, span);
                    ctx.emit(Instr::DupSecond, span);
                    ctx.emit(Instr::DupSecond, span);
                    self.emit_super_op(ctx, Instr::GetElemSuper, span);
                    self.expression(ctx, value);
                    ctx.emit(binary_instr(binary), span);
                    self.emit_super_op(ctx, Instr::SetElemSuper, span);
                } else {
                    self.emit_super_base(ctx, span);
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    // The write's own line, as an update's.
                    let write = self.name_constant(ctx, name);
                    ctx.emit(Instr::Dup, span);
                    self.emit_super_op(ctx, Instr::GetPropSuper(constant), span);
                    self.expression(ctx, value);
                    ctx.emit(binary_instr(binary), span);
                    self.emit_super_op(ctx, Instr::SetPropSuper(write), span);
                }
            }
            Node::Member {
                object,
                property,
                computed,
                ..
            } => {
                if computed {
                    self.expression(ctx, object);
                    self.expression(ctx, property);
                    ctx.emit(Instr::ToPropertyKey, span);
                    ctx.emit(Instr::DupSecond, span);
                    ctx.emit(Instr::DupSecond, span);
                    ctx.emit(Instr::GetElem, span);
                    self.expression(ctx, value);
                    ctx.emit(binary_instr(binary), span);
                    ctx.emit(Instr::SetElem, span);
                } else {
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    // `x.p op= v` where `x` is a slot fuses three instructions.
                    let folded = match self.ast.node(object) {
                        Node::Ident(base) => self.plain_local(ctx, base),
                        _ => None,
                    };
                    if let (Some(local), Some(prop)) = (folded, u16::try_from(constant).ok()) {
                        ctx.emit(Instr::GetLocalPropKeep { local, prop }, span);
                    } else {
                        self.expression(ctx, object);
                        ctx.emit(Instr::Dup, span);
                        ctx.emit(Instr::GetProp(constant), span);
                    }
                    self.expression(ctx, value);
                    ctx.emit(binary_instr(binary), span);
                    // The write's own line, as an update's.
                    let write = self.name_constant(ctx, name);
                    ctx.emit(Instr::SetProp(write), span);
                }
            }
            _ => {
                if self.refused_call_target(ctx, target, span, Message::InvalidLhsInAssignment) {
                    ctx.emit(Instr::PushUndefined, span);
                } else {
                    self.fail("this cannot be assigned to");
                }
            }
        }
    }

    /// `a ||= b`, which assigns nothing when it short-circuits.
    fn logical_assignment(
        &mut self,
        ctx: &mut FunctionCtx,
        op: AssignOp,
        target: NodeId,
        value: NodeId,
        span: Span,
    ) {
        let make = match op {
            AssignOp::And => Instr::JumpIfFalseElsePop,
            AssignOp::Or => Instr::JumpIfTrueElsePop,
            _ => Instr::JumpIfNullishElsePop,
        };
        match self.ast.node(target) {
            Node::Ident(name) => {
                self.emit_load(ctx, name, span);
                let out = ctx.emit_jump(make, span);
                self.expression_named(ctx, value, target);
                ctx.emit(Instr::Dup, span);
                self.emit_store(ctx, name, span);
                ctx.patch(out);
            }
            // Annex B's licence covers `=`, `+=` and `++`. `&&=` and its two siblings are newer
            // than it and were never given one.
            Node::Call { .. } => self.fail("this cannot be assigned to"),
            Node::Member {
                object, property, ..
            } if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                // The same shape as the ordinary member below, but with the private name in place
                // of the key and the private instructions in place of the element ones.
                let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                    return;
                };
                let name = self.private_atom(atom);
                self.expression(ctx, object);
                self.emit_load(ctx, name, span);
                ctx.emit(Instr::DupSecond, span);
                ctx.emit(Instr::DupSecond, span);
                let line = self.name_constant(ctx, name);
                ctx.emit(Instr::GetPrivate(line), self.at_property(property, span));
                let out = ctx.emit_jump(make, span);
                // The jump keeps the value it tested, which the tracked depth counts as popped.
                let short = ctx.depth + 1;
                self.expression(ctx, value);
                let line = self.name_constant(ctx, name);
                ctx.emit(Instr::SetPrivate(line), self.at_property(property, span));
                let past = ctx.emit_jump(Instr::Jump, span);
                ctx.patch(out);
                // The short-circuit path still has the object and the name underneath, and its
                // depth is the jump's, not the one the assignment above left.
                ctx.depth = short;
                ctx.emit(Instr::Swap, span);
                ctx.emit(Instr::Pop, span);
                ctx.emit(Instr::Swap, span);
                ctx.emit(Instr::Pop, span);
                ctx.patch(past);
            }
            Node::Member {
                object,
                property,
                computed,
                ..
            } => {
                let super_reference = self.is_super(object);
                self.expression(ctx, object);
                if computed {
                    self.expression(ctx, property);
                    ctx.emit(Instr::ToPropertyKey, span);
                } else {
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    let index = ctx.constant(Constant::String(self.engine.atom_string(name)));
                    let _ = constant;
                    ctx.emit(Instr::PushConst(index), span);
                }
                ctx.emit(Instr::DupSecond, span);
                ctx.emit(Instr::DupSecond, span);
                if super_reference {
                    self.emit_super_op(ctx, Instr::GetElemSuper, span);
                } else {
                    ctx.emit(Instr::GetElem, span);
                }
                let out = ctx.emit_jump(make, span);
                // The jump keeps the value it tested, which the tracked depth counts as popped.
                let short = ctx.depth + 1;
                self.expression(ctx, value);
                if super_reference {
                    self.emit_super_op(ctx, Instr::SetElemSuper, span);
                } else {
                    ctx.emit(Instr::SetElem, span);
                }
                let past = ctx.emit_jump(Instr::Jump, span);
                ctx.patch(out);
                // The short-circuit path still has the object and the key underneath, and its
                // depth is the jump's, not the one the assignment above left.
                ctx.depth = short;
                ctx.emit(Instr::Swap, span);
                ctx.emit(Instr::Pop, span);
                ctx.emit(Instr::Swap, span);
                ctx.emit(Instr::Pop, span);
                ctx.patch(past);
            }
            _ => {
                if !self.refused_call_target(ctx, target, span, Message::InvalidLhsInAssignment) {
                    self.fail("this cannot be assigned to");
                }
            }
        }
    }

    /// A private member's access placed at its name.
    fn at_property(&self, property: NodeId, span: Span) -> Span {
        Span::new(self.ast.span(property).start, span.end)
    }

    /// Writes the value on the stack into a target, popping it.
    pub(super) fn assign_to(&mut self, ctx: &mut FunctionCtx, target: NodeId, span: Span) {
        match self.ast.node(target) {
            Node::Ident(name) => self.emit_store(ctx, name, span),
            Node::Member {
                object, property, ..
            } if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                // The value is on top. The object and the name go under it.
                let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                    return;
                };
                let name = self.private_atom(atom);
                self.expression(ctx, object);
                self.emit_load(ctx, name, span);
                // value object name to object name value
                ctx.emit(Instr::Rot3Down, span);
                let line = self.name_constant(ctx, name);
                // The write is placed at an assignment's `=`.
                ctx.emit(
                    Instr::SetPrivate(line),
                    self.private_write_at(name, property, span),
                );
                ctx.emit(Instr::Pop, span);
            }
            Node::Member {
                object,
                property,
                computed,
                ..
            } if self.is_super(object) => {
                // The value is on top and the write goes to `this`, through whatever accessor sits
                // above the home object.
                if computed {
                    self.emit_super_key_first(ctx, property, span);
                    ctx.emit(Instr::ToPropertyKey, span);
                    // value base key to base key value
                    ctx.emit(Instr::Rot3Down, span);
                    self.emit_super_op(ctx, Instr::SetElemSuper, span);
                } else {
                    self.emit_super_base(ctx, span);
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    ctx.emit(Instr::Swap, span);
                    self.emit_super_op(ctx, Instr::SetPropSuper(constant), span);
                }
                ctx.emit(Instr::Pop, span);
            }
            Node::Member {
                object,
                property,
                computed,
                ..
            } => {
                // The value is on top. The object and key have to go under it.
                self.expression(ctx, object);
                if computed {
                    self.expression(ctx, property);
                    ctx.emit(Instr::ToPropertyKey, span);
                    // value obj key to obj key value
                    ctx.emit(Instr::Rot3Down, span);
                    ctx.emit(Instr::SetElem, span);
                } else {
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    ctx.emit(Instr::Swap, span);
                    ctx.emit(Instr::SetProp(constant), span);
                }
                ctx.emit(Instr::Pop, span);
            }
            Node::ArrayPattern(_) | Node::ObjectPattern(_) | Node::Array(_) | Node::Object(_) => {
                self.destructure(ctx, target, None, span);
            }
            Node::AssignPattern { left, right } => {
                ctx.emit(Instr::Dup, span);
                ctx.emit(Instr::PushUndefined, span);
                ctx.emit(Instr::StrictEq, span);
                let skip = ctx.emit_jump(Instr::JumpIfFalse, span);
                ctx.emit(Instr::Pop, span);
                self.expression(ctx, right);
                ctx.patch(skip);
                self.assign_to_deeper(ctx, left, span);
            }
            _ => {
                // The value it was to be given is still there, and is what this was to pop. A call
                // is reached here only as the head of a `for…in` or `for…of`.
                if self.refused_call_target(ctx, target, span, Message::InvalidLhsInFor) {
                    ctx.emit(Instr::Pop, span);
                } else {
                    self.fail("this cannot be assigned to");
                }
            }
        }
    }

    /// [`Compiler::assign_to`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    pub(super) fn assign_to_deeper(&mut self, ctx: &mut FunctionCtx, target: NodeId, span: Span) {
        if self.room() {
            self.assign_to(ctx, target, span);
        }
    }

    // Member access and calls

    fn member(&mut self, ctx: &mut FunctionCtx, id: NodeId, span: Span) {
        let Node::Member {
            object,
            property,
            computed,
            position,
            ..
        } = self.ast.node(id)
        else {
            return;
        };
        // The read is placed at the name, or at the `[`.
        let span = Span::new(position, span.end);
        // `super.x` reads above the home object with `this` the receiver.
        if let Some(Node::PrivateName(atom)) = self.ast.get(property) {
            self.expression(ctx, object);
            let name = self.private_atom(atom);
            self.emit_load(ctx, name, span);
            let line = self.name_constant(ctx, name);
            ctx.emit(Instr::GetPrivate(line), self.at_property(property, span));
            return;
        }
        if self.is_super(object) {
            if computed {
                self.emit_super_key_first(ctx, property, span);
                self.emit_super_op(ctx, Instr::GetElemSuper, span);
            } else {
                self.emit_super_base(ctx, span);
                let name = self.property_name(property);
                let constant = self.name_constant(ctx, name);
                self.emit_super_op(ctx, Instr::GetPropSuper(constant), span);
            }
            return;
        }
        if !computed
            && let Node::Ident(base) = self.ast.node(object)
            && let Some(local) = self.plain_local(ctx, base)
            && Self::narrow_room(ctx, 1)
        {
            let name = self.property_name(property);
            let constant = self.name_constant(ctx, name);
            if let Ok(prop) = u16::try_from(constant) {
                ctx.emit(Instr::GetLocalProp { local, prop }, span);
                return;
            }
        }
        // `list[i]`, where both halves are named values, the two pushes exist only to be popped
        // again by the read that follows them.
        if computed
            && let Node::Ident(base) = self.ast.node(object)
            && let Node::Ident(key) = self.ast.node(property)
            && let Some(array) = self.plain_local(ctx, base)
            && let Some(index) = self.plain_local(ctx, key)
        {
            ctx.emit(Instr::GetLocalElem { array, index }, span);
            return;
        }
        self.expression(ctx, object);
        if computed {
            self.expression(ctx, property);
            ctx.emit(Instr::GetElem, span);
        } else {
            let name = self.property_name(property);
            let constant = self.name_constant(ctx, name);
            ctx.emit(Instr::GetProp(constant), span);
        }
    }

    /// The three instructions after a `yield` that decide what a resume means.
    ///
    /// `closing` is `Some` inside a `yield*`, closing the inner iterator on the way out.
    fn resume_check(&mut self, ctx: &mut FunctionCtx, closing: Option<()>, span: Span) {
        let on_return = ctx.emit_jump(Instr::ResumeCheck, span);
        let past = ctx.emit_jump(Instr::Jump, span);
        ctx.patch(on_return);
        // `AsyncGeneratorUnwrapYieldResumption`, a `return(v)` waiting for `v`.
        if Self::is_async(ctx) {
            ctx.emit(Instr::Await, span);
            ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
        }
        if closing.is_some() {
            // The stack is `iterator next flag sent`, and the close wants the top three. The sent
            // value goes into a slot rather than being juggled underneath them.
            let slot = ctx.locals;
            ctx.locals += 1;
            ctx.emit(Instr::SetLocal(slot), span);
            ctx.emit(Instr::IteratorClose, span);
            ctx.emit(Instr::GetLocal(slot), span);
            ctx.depth += 1;
        }
        // A `return()` delivered here leaves everything an ordinary `return` would leave.
        self.return_value(ctx, span);
        ctx.patch(past);
        // Both arms leave the same one value. The depth the fall-through has is the true one.
        ctx.depth += 1;
    }

    /// Whether the function being compiled is an async one.
    pub(super) fn is_async(ctx: &FunctionCtx) -> bool {
        ctx.code.flags.contains(CodeFlags::ASYNC)
    }

    /// `yield* inner`, forwarding every resume's completion to the inner iterator.
    fn yield_delegate(&mut self, ctx: &mut FunctionCtx, argument: NodeId, span: Span) {
        let asynchronous = Self::is_async(ctx);
        // Three consecutive locals, the mode, the value that came with it, and a scratch slot that
        // holds first the tag and then the value being handed out.
        let base = ctx.locals;
        ctx.locals += 3;

        self.expression(ctx, argument);
        let lines = self.iterator_lines(ctx, asynchronous);
        let open = if asynchronous {
            Instr::GetAsyncIterator(lines)
        } else {
            Instr::GetIterator(lines)
        };
        // Positioned where its error shows.
        let positioned = matches!(
            self.ast.get(argument),
            Some(
                Node::Call { .. }
                    | Node::New { .. }
                    | Node::Member { .. }
                    | Node::TaggedTemplate { .. }
            )
        );
        let at = if positioned {
            crate::message::callsite::v8_position(self.ast, argument)
        } else {
            span.start
        };
        ctx.emit(open, Span::new(at, span.end));
        ctx.emit(Instr::PushInt(0), span);
        ctx.emit(Instr::SetLocal(base), span);
        ctx.emit(Instr::PushUndefined, span);
        ctx.emit(Instr::SetLocal(base + 1), span);
        let outer = ctx.depth;

        let top = ctx.here();
        ctx.emit(Instr::DelegateCall(base), span);

        // The inner iterator has no `return`, so the outer generator's `return` finishes it here.
        ctx.emit(Instr::Dup, span);
        ctx.emit(Instr::PushInt(crate::bytecode::DELEGATE_FINISH), span);
        ctx.emit(Instr::StrictEq, span);
        let not_finish = ctx.emit_jump(Instr::JumpIfFalse, span);
        ctx.emit(Instr::Pop, span);
        if asynchronous {
            ctx.emit(Instr::Await, span);
            ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
        }
        let to_return = ctx.emit_jump(Instr::Jump, span);

        // The inner iterator has no `throw`, which is a protocol violation, but it is closed before
        // it is reported as one.
        ctx.patch(not_finish);
        ctx.depth = outer + 2;
        ctx.emit(Instr::Dup, span);
        ctx.emit(Instr::PushInt(crate::bytecode::DELEGATE_NO_THROW), span);
        ctx.emit(Instr::StrictEq, span);
        let stepping = ctx.emit_jump(Instr::JumpIfFalse, span);
        ctx.emit(Instr::PopN(2), span);
        Self::emit_iterator_close(ctx, asynchronous, span);
        let index = self.constant_message(ctx, crate::message::Message::ThrowMethodMissing);
        ctx.emit(Instr::ThrowType(index), span);

        // Otherwise, wait for what the inner method gave back, and look inside it.
        ctx.patch(stepping);
        ctx.depth = outer + 2;
        ctx.emit(Instr::SetLocal(base + 2), span);
        if asynchronous {
            ctx.emit(Instr::Await, span);
            ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
        }
        let finished = ctx.emit_jump(Instr::DelegateResult, span);

        // Not done, so the value is handed out unwaited.
        ctx.emit(
            if asynchronous {
                Instr::Yield
            } else {
                Instr::YieldResult
            },
            span,
        );
        ctx.emit(Instr::DelegateResume(base), span);
        if asynchronous {
            // A `return(v)` arriving at this `yield` waits for `v` before it is forwarded.
            ctx.emit(Instr::GetLocal(base), span);
            ctx.emit(Instr::PushInt(1), span);
            ctx.emit(Instr::StrictEq, span);
            let go_round = ctx.emit_jump(Instr::JumpIfFalse, span);
            ctx.emit(Instr::GetLocal(base + 1), span);
            ctx.emit(Instr::Await, span);
            ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
            ctx.emit(Instr::SetLocal(base + 1), span);
            ctx.patch(go_round);
        }
        let back = ctx.emit_jump(Instr::Jump, span);
        ctx.patch_to(back, top);

        // Done. Whether that ends the expression or the whole function depends on which method was
        // called, `next` and `throw` produce the expression's value, `return` produces a return.
        ctx.patch(finished);
        ctx.depth = outer + 1;
        ctx.emit(Instr::GetLocal(base + 2), span);
        ctx.emit(Instr::PushInt(crate::bytecode::DELEGATE_STEP_RETURN), span);
        ctx.emit(Instr::StrictEq, span);
        let plain = ctx.emit_jump(Instr::JumpIfFalse, span);
        let also_return = ctx.emit_jump(Instr::Jump, span);

        // The value of the expression, with the triple underneath it dropped.
        ctx.patch(plain);
        ctx.depth = outer + 1;
        ctx.emit(Instr::SetLocal(base + 2), span);
        ctx.emit(Instr::PopN(3), span);
        ctx.emit(Instr::GetLocal(base + 2), span);
        let out = ctx.emit_jump(Instr::Jump, span);

        // A return completion, the same value, and then every `finally` between here and the top.
        ctx.patch(to_return);
        ctx.patch(also_return);
        ctx.depth = outer + 1;
        ctx.emit(Instr::SetLocal(base + 2), span);
        ctx.emit(Instr::PopN(3), span);
        ctx.emit(Instr::GetLocal(base + 2), span);
        self.return_value(ctx, span);

        ctx.patch(out);
        ctx.depth = outer - 2;
    }

    /// Closes an iterator still open, waiting for an async one's close.
    pub(super) fn emit_iterator_close(ctx: &mut FunctionCtx, asynchronous: bool, span: Span) {
        if !asynchronous {
            ctx.emit(Instr::IteratorClose, span);
            return;
        }
        let skip = ctx.emit_jump(Instr::AsyncCloseBegin, span);
        ctx.emit(Instr::Await, span);
        ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
        ctx.emit(Instr::AsyncCloseCheck, span);
        ctx.patch(skip);
    }

    /// Whether a node is the `super` keyword.
    pub(super) fn is_super(&self, node: NodeId) -> bool {
        matches!(self.ast.get(node), Some(Node::Super))
    }

    /// The base of a `super.x` reference, the home object's prototype.
    pub(super) fn emit_super_key_first(
        &mut self,
        ctx: &mut FunctionCtx,
        property: NodeId,
        span: Span,
    ) {
        if self.super_call_context {
            self.emit_this(ctx, span);
            ctx.emit(Instr::Pop, span);
        }
        self.expression(ctx, property);
        self.emit_implicit(ctx, Atom::SUPER, span);
        ctx.emit(Instr::GetSuperBase, span);
        ctx.emit(Instr::Swap, span);
    }

    pub(super) fn emit_super_base(&mut self, ctx: &mut FunctionCtx, span: Span) {
        if self.super_call_context {
            self.emit_this(ctx, span);
            ctx.emit(Instr::Pop, span);
        }
        self.emit_implicit(ctx, Atom::SUPER, span);
        ctx.emit(Instr::GetSuperBase, span);
    }

    /// A read or write through a `super` reference, `this` its receiver.
    fn emit_super_op(&mut self, ctx: &mut FunctionCtx, instr: Instr, span: Span) {
        self.emit_this(ctx, span);
        ctx.emit(instr, span);
    }

    fn call(&mut self, ctx: &mut FunctionCtx, id: NodeId, span: Span) {
        let Node::Call {
            callee,
            arguments,
            position,
            ..
        } = self.ast.node(id)
        else {
            return;
        };
        // Where a trace says the call is, see `Node::Call::position`.
        let at = Span::new(position, span.end);
        let args: Vec<NodeId> = self.ast.list(arguments).to_vec();
        let spread = args
            .iter()
            .any(|&arg| matches!(self.ast.get(arg), Some(Node::Spread(_))));

        // A direct `eval` is a call written exactly as `eval(…)`.
        let direct_eval =
            matches!(self.ast.get(callee), Some(Node::Ident(name)) if name == Atom::EVAL);

        // `super(...)` constructs with the parent, passing `new.target`, then binds `this`.
        if self.is_super(callee) {
            // The parent is found first, before the arguments are evaluated, an argument that
            // changes the class's prototype does not change what this call reaches.
            self.emit_implicit(ctx, Atom::ACTIVE_FUNCTION, span);
            ctx.emit(Instr::GetSuperConstructor, span);
            if spread {
                self.spread_arguments(ctx, &args, span, span.start);
                self.emit_implicit(ctx, Atom::NEW_TARGET, span);
                ctx.emit(Instr::SuperCallSpread, span);
            } else {
                for &argument in &args {
                    self.expression(ctx, argument);
                }
                self.emit_implicit(ctx, Atom::NEW_TARGET, span);
                ctx.emit(Instr::SuperCall(args.len() as u32), span);
            }
            // `super()` is a statement in every practical sense, but it is an expression in the
            // grammar and its value is `this`, the object made, left on the stack by both.
            self.emit_bind_this(ctx, span);
            ctx.emit(Instr::InitializeInstance, span);
            return;
        }

        // A method call's `this` is the object the method was found on, so the object is evaluated
        // once and used twice.
        match self.ast.get(callee) {
            // `(a?.b)()` keeps its receiver, a short-circuited chain leaving `undefined`.
            Some(Node::OptionalChain(chain))
                if matches!(self.ast.get(chain), Some(Node::Member { .. })) =>
            {
                let mut shorts = Chain::default();
                let Some(Node::Member {
                    object,
                    property,
                    computed,
                    optional,
                    position,
                }) = self.ast.get(chain)
                else {
                    return;
                };
                let link_span = self.ast.span(chain);
                let load_span = Span::new(position, link_span.end);
                self.chain_link(ctx, object, &mut shorts);
                if optional {
                    shorts
                        .plain
                        .push(ctx.emit_jump(Instr::JumpIfNullish, link_span));
                    self.cover_link(ctx, object, link_span);
                }
                ctx.emit(Instr::Dup, link_span);
                if computed {
                    self.expression(ctx, property);
                    ctx.emit(Instr::GetElem, load_span);
                } else if let Some(Node::PrivateName(atom)) = self.ast.get(property) {
                    // `(C?.#m)()`, a private name is looked up as one, as in `C.#m()`.
                    let name = self.private_atom(atom);
                    self.emit_load(ctx, name, link_span);
                    let line = self.name_constant(ctx, name);
                    ctx.emit(
                        Instr::GetPrivate(line),
                        self.at_property(property, link_span),
                    );
                } else {
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    ctx.emit(Instr::GetProp(constant), load_span);
                }
                ctx.emit(Instr::Swap, link_span);
                let after = ctx.depth;
                let past = ctx.emit_jump(Instr::Jump, span);
                if !shorts.holding.is_empty() {
                    for at in shorts.holding {
                        ctx.patch(at);
                    }
                    ctx.depth = after;
                    ctx.emit(Instr::Pop, span);
                }
                for at in shorts.plain {
                    ctx.patch(at);
                }
                ctx.depth = after - 2;
                ctx.emit(Instr::PushUndefined, span);
                ctx.emit(Instr::PushUndefined, span);
                ctx.patch(past);
                ctx.depth = after;
            }
            Some(Node::Member {
                object, property, ..
            }) if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                    return;
                };
                let name = self.private_atom(atom);
                self.expression(ctx, object);
                ctx.emit(Instr::Dup, span);
                self.emit_load(ctx, name, span);
                let line = self.name_constant(ctx, name);
                ctx.emit(Instr::GetPrivate(line), self.at_property(property, span));
                // object function to function object
                ctx.emit(Instr::Swap, span);
            }
            Some(Node::Member {
                object,
                property,
                computed,
                ..
            }) if self.is_super(object) => {
                // `super.m()` is found above the home object and called on `this`.
                if computed {
                    self.emit_super_key_first(ctx, property, span);
                    self.emit_super_op(ctx, Instr::GetElemSuper, span);
                } else {
                    self.emit_super_base(ctx, span);
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    self.emit_super_op(ctx, Instr::GetPropSuper(constant), span);
                }
                self.emit_this(ctx, span);
            }
            Some(Node::Member {
                object,
                property,
                computed,
                position,
                ..
            }) => {
                // The read of the method is placed at its name.
                let span = Span::new(position, span.end);
                // `x.m()` and `Math.m()`, where the receiver is a named value, the push that moves
                // it out of its own way is what the fused forms save.
                let fused = if computed {
                    None
                } else {
                    self.member_call(ctx, object, property)
                };
                if let Some(fused) = fused {
                    ctx.emit(fused, span);
                } else {
                    self.expression(ctx, object);
                    if computed {
                        ctx.emit(Instr::Dup, span);
                        self.expression(ctx, property);
                        ctx.emit(Instr::GetElem, span);
                        // obj fn to fn obj
                        ctx.emit(Instr::Swap, span);
                    } else {
                        let name = self.property_name(property);
                        let constant = self.name_constant(ctx, name);
                        ctx.emit(Instr::GetPropForCall(constant), span);
                    }
                }
            }
            // A method found on a `with` object is called on it, decided at run time.
            Some(Node::Ident(name)) if self.behind_with(name) => {
                let constant = self.name_constant(ctx, name);
                ctx.emit(Instr::GetNameForCall(constant), span);
            }
            // `%Call(f, this, …)` in privileged source, the engine operation, called with no
            // receiver of its own (`builtins::twins`).
            Some(Node::Ident(name))
                if self.plain_local(ctx, name).is_none() && self.intrinsic(name).is_some() =>
            {
                let id = self.intrinsic(name).expect("just asked");
                ctx.emit(Instr::PushIntrinsic(id), span);
                ctx.emit(Instr::PushUndefined, span);
            }
            // `f(x)` where `f` is a plain name, the load and the receiver a call wants after it are
            // one instruction, and which one depends on where the name lives.
            Some(Node::Ident(name)) => {
                if let Some(slot) = self.plain_local(ctx, name) {
                    ctx.emit(Instr::GetLocalForCall(u32::from(slot)), span);
                } else if let Some(index) = self.plain_global(ctx, name) {
                    ctx.emit(Instr::GetGlobalForCall(index), span);
                } else if self.is_by_name(ctx, name) && !self.means_arguments(ctx, name) {
                    // Looked up at run time, the receiver coming from where it is found.
                    let constant = self.name_constant(ctx, name);
                    ctx.emit(Instr::GetNameForCall(constant), span);
                } else {
                    self.expression(ctx, callee);
                    ctx.emit(Instr::PushUndefined, span);
                }
            }
            _ => {
                self.expression(ctx, callee);
                ctx.emit(Instr::PushUndefined, span);
            }
        }

        // Strict where the code is not, inside a class, see `Instr::EVAL_STRICT`.
        let strict_here = self.class_depth > 0 && !ctx.code.flags.contains(CodeFlags::STRICT);
        if spread {
            self.spread_arguments(ctx, &args, span, position);
            ctx.emit(
                if direct_eval {
                    Instr::DirectEvalSpread(strict_here)
                } else {
                    Instr::CallSpread
                },
                at,
            );
            return;
        }
        for &argument in &args {
            self.expression(ctx, argument);
        }
        let argc = args.len() as u32;
        let operand = if strict_here {
            argc | Instr::EVAL_STRICT
        } else {
            argc
        };
        ctx.emit(
            if direct_eval {
                Instr::DirectEval(operand)
            } else {
                Instr::Call(argc)
            },
            at,
        );
    }

    fn new_expression(
        &mut self,
        ctx: &mut FunctionCtx,
        callee: NodeId,
        arguments: NodeList,
        span: Span,
    ) {
        let args: Vec<NodeId> = self.ast.list(arguments).to_vec();
        let spread = args
            .iter()
            .any(|&arg| matches!(self.ast.get(arg), Some(Node::Spread(_))));
        // A name that is not there is reported at the `new`, its load recording no position of its
        // own.
        if let Some(Node::Ident(name)) = self.ast.get(callee) {
            self.emit_load(ctx, name, span);
        } else {
            self.expression(ctx, callee);
        }
        if spread {
            self.spread_arguments(ctx, &args, span, span.start);
            ctx.emit(Instr::NewSpread, span);
            return;
        }
        for &argument in &args {
            self.expression(ctx, argument);
        }
        ctx.emit(Instr::New(args.len() as u32), span);
    }

    /// Builds a spread call's argument list as an array ([`Self::array_items`]).
    fn spread_arguments(&mut self, ctx: &mut FunctionCtx, args: &[NodeId], span: Span, call: u32) {
        self.array_items(ctx, args, span, Some(call));
    }

    /// `a?.b.c`, the whole chain short-circuits together, so every link jumps to one place.
    fn optional_chain(&mut self, ctx: &mut FunctionCtx, inner: NodeId, span: Span) {
        let mut shorts = Chain::default();
        self.chain_link(ctx, inner, &mut shorts);
        Self::short_circuits(ctx, shorts, Instr::PushUndefined, span);
    }

    /// Where a chain's short circuits land, the chain's answer in place.
    fn short_circuits(ctx: &mut FunctionCtx, shorts: Chain, answer: Instr, span: Span) {
        if shorts.plain.is_empty() && shorts.holding.is_empty() {
            return;
        }
        let after = ctx.depth;
        let past = ctx.emit_jump(Instr::Jump, span);
        // A call that short-circuits leaves the receiver it had already pushed. A member access
        // leaves nothing. The first pad drops the one and falls into the second.
        if !shorts.holding.is_empty() {
            for at in shorts.holding {
                ctx.patch(at);
            }
            ctx.depth = after;
            ctx.emit(Instr::Pop, span);
        }
        for at in shorts.plain {
            ctx.patch(at);
        }
        // Nothing is left of a chain whose inner link the floor stopped, which fails the compile.
        ctx.depth = after.saturating_sub(1);
        ctx.emit(answer, span);
        ctx.patch(past);
        ctx.depth = after;
    }

    /// Whether a callee is `super.x` or `super[x]`, whose call has a receiver of its own.
    fn is_super_member(&self, callee: NodeId) -> bool {
        matches!(self.ast.get(callee), Some(Node::Member { object, .. }) if self.is_super(object))
    }

    /// One link of an optional chain, collecting the short-circuit jumps.
    fn chain_link(&mut self, ctx: &mut FunctionCtx, id: NodeId, shorts: &mut Chain) {
        let span = self.ast.span(id);
        match self.ast.node(id) {
            Node::Member {
                object,
                property,
                optional,
                ..
            } if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                self.chain_link_deeper(ctx, object, shorts);
                if optional {
                    shorts.plain.push(ctx.emit_jump(Instr::JumpIfNullish, span));
                    self.cover_link(ctx, object, span);
                }
                let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                    return;
                };
                let name = self.private_atom(atom);
                self.emit_load(ctx, name, span);
                let line = self.name_constant(ctx, name);
                ctx.emit(Instr::GetPrivate(line), self.at_property(property, span));
            }
            Node::Member {
                object,
                property,
                computed,
                optional,
                position,
            } => {
                self.chain_link_deeper(ctx, object, shorts);
                if optional {
                    shorts.plain.push(ctx.emit_jump(Instr::JumpIfNullish, span));
                    self.cover_link(ctx, object, span);
                }
                let load = Span::new(position, span.end);
                if computed {
                    self.expression(ctx, property);
                    ctx.emit(Instr::GetElem, load);
                } else {
                    let name = self.property_name(property);
                    let constant = self.name_constant(ctx, name);
                    ctx.emit(Instr::GetProp(constant), load);
                }
            }
            Node::Call {
                callee,
                arguments,
                position,
                optional,
            } => {
                // `super()` and `super.m()` are not ordinary calls and never optional themselves,
                // so the whole link is handed to the code that knows about them.
                if !optional && (self.is_super(callee) || self.is_super_member(callee)) {
                    self.call(ctx, id, span);
                    return;
                }
                // The receiver has to survive, so a method call inside a chain keeps the object,
                // and so does one written `(a?.b)?.()`, where the parentheses change nothing.
                let member = match self.ast.get(callee) {
                    Some(Node::Member { .. }) => callee,
                    Some(Node::OptionalChain(inner))
                        if matches!(self.ast.get(inner), Some(Node::Member { .. })) =>
                    {
                        inner
                    }
                    _ => NodeId::NONE,
                };
                match self.ast.get(member) {
                    // `o?.#m()` keeps its receiver too, and the name is a private one.
                    Some(Node::Member {
                        object,
                        property,
                        optional: link,
                        ..
                    }) if matches!(self.ast.get(property), Some(Node::PrivateName(_))) => {
                        self.chain_link_deeper(ctx, object, shorts);
                        if link {
                            shorts.plain.push(ctx.emit_jump(Instr::JumpIfNullish, span));
                            self.cover_link(ctx, object, self.ast.span(member));
                        }
                        let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                            return;
                        };
                        let name = self.private_atom(atom);
                        ctx.emit(Instr::Dup, span);
                        self.emit_load(ctx, name, span);
                        let line = self.name_constant(ctx, name);
                        ctx.emit(Instr::GetPrivate(line), self.at_property(property, span));
                        ctx.emit(Instr::Swap, span);
                    }
                    // `super.m?.()` is found above the home object and called on `this`, exactly as
                    // `super.m()` is. The `?.` only asks whether it is there.
                    Some(Node::Member {
                        object,
                        property,
                        computed,
                        ..
                    }) if self.is_super(object) => {
                        if computed {
                            self.emit_super_key_first(ctx, property, span);
                            self.emit_super_op(ctx, Instr::GetElemSuper, span);
                        } else {
                            self.emit_super_base(ctx, span);
                            let name = self.property_name(property);
                            let constant = self.name_constant(ctx, name);
                            self.emit_super_op(ctx, Instr::GetPropSuper(constant), span);
                        }
                        self.emit_this(ctx, span);
                    }
                    Some(Node::Member {
                        object,
                        property,
                        computed,
                        optional: link,
                        position,
                    }) => {
                        self.chain_link_deeper(ctx, object, shorts);
                        if link {
                            shorts.plain.push(ctx.emit_jump(Instr::JumpIfNullish, span));
                            self.cover_link(ctx, object, self.ast.span(member));
                        }
                        ctx.emit(Instr::Dup, span);
                        let load = Span::new(position, span.end);
                        if computed {
                            self.expression(ctx, property);
                            ctx.emit(Instr::GetElem, load);
                        } else {
                            let name = self.property_name(property);
                            let constant = self.name_constant(ctx, name);
                            ctx.emit(Instr::GetProp(constant), load);
                        }
                        ctx.emit(Instr::Swap, span);
                    }
                    _ => {
                        self.chain_link_deeper(ctx, callee, shorts);
                        ctx.emit(Instr::PushUndefined, span);
                    }
                }
                if optional {
                    // The callee is under the receiver, so the test looks one deeper, and the jump
                    // takes the callee with it, leaving the receiver for the pad to drop.
                    ctx.emit(Instr::Swap, span);
                    shorts
                        .holding
                        .push(ctx.emit_jump(Instr::JumpIfNullish, span));
                    ctx.emit(Instr::Swap, span);
                    self.cover_link(ctx, callee, span);
                }
                let args: Vec<NodeId> = self.ast.list(arguments).to_vec();
                let spread = args
                    .iter()
                    .any(|&item| matches!(self.ast.get(item), Some(Node::Spread(_))));
                // Where a trace says the call is, see `Node::Call::position`.
                let at = Span::new(position, span.end);
                if spread {
                    self.spread_arguments(ctx, &args, span, position);
                    ctx.emit(Instr::CallSpread, at);
                } else {
                    for &argument in &args {
                        self.expression(ctx, argument);
                    }
                    ctx.emit(Instr::Call(args.len() as u32), at);
                }
            }
            _ => self.expression(ctx, id),
        }
    }

    /// [`Compiler::chain_link`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    fn chain_link_deeper(&mut self, ctx: &mut FunctionCtx, id: NodeId, shorts: &mut Chain) {
        if self.room() {
            self.chain_link(ctx, id, shorts);
        }
    }
}

impl Compiler<'_> {
    /// A counter for an optional link that ran, V8's range from its `?.` to the link's end.
    fn cover_link(&mut self, ctx: &mut FunctionCtx, before: NodeId, link: Span) {
        if self.covering() {
            let end = Span::new(link.end, link.end);
            let range = self.operator_range(self.ast.span(before), end);
            self.cover(ctx, range);
        }
    }
}

/// Where an optional chain's short circuits jump from, by what they leave behind.
#[derive(Default)]
struct Chain {
    /// Jumps taken with nothing of the chain still on the stack.
    plain: Vec<Pc>,
    /// Jumps taken with the receiver of a call still there.
    holding: Vec<Pc>,
}

/// The instruction one binary operator becomes.
impl Compiler<'_> {
    /// The one-instruction form of `a + b` when both are plain frame slots, if there is one.
    fn binary_locals(
        &self,
        ctx: &FunctionCtx,
        op: BinaryOp,
        left: NodeId,
        right: NodeId,
    ) -> Option<Instr> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) {
            return None;
        }
        let (Some(Node::Ident(first)), Some(Node::Ident(second))) =
            (self.ast.get(left), self.ast.get(right))
        else {
            return None;
        };
        let a = self.plain_local(ctx, first)?;
        let b = self.plain_local(ctx, second)?;
        Some(match op {
            BinaryOp::Add => Instr::AddLocals { a, b },
            BinaryOp::Sub => Instr::SubLocals { a, b },
            _ => Instr::MulLocals { a, b },
        })
    }

    /// The value of a number written in the source, as an operand.
    fn literal_number(&self, id: NodeId) -> Option<f64> {
        match self.ast.get(id)? {
            Node::SmallInt(value) => Some(f64::from(value)),
            Node::Number(index) => Some(self.ast.number(index)),
            _ => None,
        }
    }

    /// The one-instruction form of `x op 1.5`, if there is one.
    fn binary_local_number(
        &self,
        ctx: &mut FunctionCtx,
        op: BinaryOp,
        left: NodeId,
        right: NodeId,
    ) -> Option<Instr> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) {
            return None;
        }
        let Some(Node::Ident(name)) = self.ast.get(left) else {
            return None;
        };
        let value = self.literal_number(right)?;
        let a = self.plain_local(ctx, name)?;
        if !Self::narrow_room(ctx, 1) {
            return None;
        }
        let number = u16::try_from(ctx.constant(Constant::Number(value))).ok()?;
        Some(match op {
            BinaryOp::Add => Instr::AddLocalNumber { a, number },
            BinaryOp::Sub => Instr::SubLocalNumber { a, number },
            _ => Instr::MulLocalNumber { a, number },
        })
    }

    /// The same where only the right operand is a frame slot, the commoner half.
    fn binary_right_local(&self, ctx: &FunctionCtx, op: BinaryOp, right: NodeId) -> Option<Instr> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) {
            return None;
        }
        let Some(Node::Ident(name)) = self.ast.get(right) else {
            return None;
        };
        let b = self.plain_local(ctx, name)?;
        Some(match op {
            BinaryOp::Add => Instr::AddLocal { b },
            BinaryOp::Sub => Instr::SubLocal { b },
            _ => Instr::MulLocal { b },
        })
    }
}

impl Compiler<'_> {
    /// The constant a fused instruction names a property by, never a private name.
    fn fused_property(&mut self, ctx: &mut FunctionCtx, property: NodeId) -> Option<u16> {
        if matches!(self.ast.get(property), Some(Node::PrivateName(_)))
            || !Self::narrow_room(ctx, 1)
        {
            return None;
        }
        let name = self.property_name(property);
        let constant = self.name_constant(ctx, name);
        u16::try_from(constant).ok()
    }

    /// The one-instruction form of `x.name(…)`'s callee, if there is one.
    fn member_call(
        &mut self,
        ctx: &mut FunctionCtx,
        object: NodeId,
        property: NodeId,
    ) -> Option<Instr> {
        let Node::Ident(base) = self.ast.get(object)? else {
            return None;
        };
        // The base is settled first, so a base neither form takes leaves no name made for it.
        if let Some(local) = self.plain_local(ctx, base) {
            let prop = self.fused_property(ctx, property)?;
            return Some(Instr::GetLocalPropForCall { local, prop });
        }
        if !self.is_plain_global(ctx, base) || !Self::narrow_room(ctx, 2) {
            return None;
        }
        let prop = self.fused_property(ctx, property)?;
        let global = u16::try_from(self.name_constant(ctx, base)).ok()?;
        Some(Instr::GetGlobalPropForCall { global, prop })
    }

    /// The one-instruction form of `x + b.name`, if there is one.
    fn binary_right_prop(
        &mut self,
        ctx: &mut FunctionCtx,
        op: BinaryOp,
        right: NodeId,
    ) -> Option<Instr> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) {
            return None;
        }
        let Node::Member {
            object,
            property,
            computed,
            optional,
            ..
        } = self.ast.node(right)
        else {
            return None;
        };
        if computed || optional {
            return None;
        }
        let Node::Ident(base) = self.ast.get(object)? else {
            return None;
        };
        let local = u8::try_from(self.plain_local(ctx, base)?).ok()?;
        let prop = self.fused_property(ctx, property)?;
        Some(match op {
            BinaryOp::Add => Instr::AddLocalProp { local, prop },
            BinaryOp::Sub => Instr::SubLocalProp { local, prop },
            _ => Instr::MulLocalProp { local, prop },
        })
    }

    /// The one-instruction form of `a + b.name`, if there is one.
    fn binary_local_prop(
        &mut self,
        ctx: &mut FunctionCtx,
        op: BinaryOp,
        left: NodeId,
        right: NodeId,
    ) -> Option<Instr> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub | BinaryOp::Mul) {
            return None;
        }
        let Some(Node::Ident(first)) = self.ast.get(left) else {
            return None;
        };
        let a = u8::try_from(self.plain_local(ctx, first)?).ok()?;
        let Node::Member {
            object,
            property,
            computed,
            optional,
            ..
        } = self.ast.node(right)
        else {
            return None;
        };
        if computed || optional {
            return None;
        }
        let Node::Ident(base) = self.ast.get(object)? else {
            return None;
        };
        let local = u8::try_from(self.plain_local(ctx, base)?).ok()?;
        let prop = self.fused_property(ctx, property)?;
        Some(match op {
            BinaryOp::Add => Instr::AddLocalsProp { a, local, prop },
            BinaryOp::Sub => Instr::SubLocalsProp { a, local, prop },
            _ => Instr::MulLocalsProp { a, local, prop },
        })
    }

    /// The one-instruction form of `x + a * b`, if there is one.
    ///
    /// Only `+` and `-` take one, `a * b * c` is already two multiplies whichever way it is
    /// written, and a division has no fused form to fall back to.
    fn binary_right_product(
        &self,
        ctx: &FunctionCtx,
        op: BinaryOp,
        right: NodeId,
    ) -> Option<Instr> {
        if !matches!(op, BinaryOp::Add | BinaryOp::Sub) {
            return None;
        }
        let Node::Binary {
            op: BinaryOp::Mul,
            left: factor,
            right: other,
            ..
        } = self.ast.node(right)
        else {
            return None;
        };
        let (Some(Node::Ident(first)), Some(Node::Ident(second))) =
            (self.ast.get(factor), self.ast.get(other))
        else {
            return None;
        };
        let a = self.plain_local(ctx, first)?;
        let b = self.plain_local(ctx, second)?;
        Some(match op {
            BinaryOp::Add => Instr::AddMulLocals { a, b },
            _ => Instr::SubMulLocals { a, b },
        })
    }
}

fn binary_instr(op: BinaryOp) -> Instr {
    match op {
        BinaryOp::Add => Instr::Add,
        BinaryOp::Sub => Instr::Sub,
        BinaryOp::Mul => Instr::Mul,
        BinaryOp::Div => Instr::Div,
        BinaryOp::Rem => Instr::Rem,
        BinaryOp::Pow => Instr::Pow,
        BinaryOp::BitAnd => Instr::BitAnd,
        BinaryOp::BitOr => Instr::BitOr,
        BinaryOp::BitXor => Instr::BitXor,
        BinaryOp::Shl => Instr::Shl,
        BinaryOp::Shr => Instr::Shr,
        BinaryOp::UShr => Instr::UShr,
        BinaryOp::EqEq => Instr::LooseEq,
        BinaryOp::NotEq => Instr::LooseNe,
        BinaryOp::EqEqEq => Instr::StrictEq,
        BinaryOp::NotEqEq => Instr::StrictNe,
        BinaryOp::Lt => Instr::Lt,
        BinaryOp::LtEq => Instr::Le,
        BinaryOp::Gt => Instr::Gt,
        BinaryOp::GtEq => Instr::Ge,
        BinaryOp::In => Instr::In,
        BinaryOp::Instanceof => Instr::InstanceOf,
    }
}
