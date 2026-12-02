// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The interpreter's frames, its calls and the loop that runs them.

use super::threaded;
use std::rc::Rc;

use smallvec::SmallVec;

use crate::bytecode::{Cache, Code, CodeFlags, Constant, Instr, Learned, Pc};
use crate::engine::{Engine, Frame, JsResult};
use crate::function::{CodeId, FunctionKind, ThisMode};
use crate::heap::object::{ElementsRef, ObjectData, ObjectId, PropertyKey};
use crate::heap::scope::ScopeId;
use crate::heap::shape::Attributes;
use crate::heap::string::StringId;
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::NativeError;
use crate::runtime::{Access, Binding};
use crate::value::Value;

/// How many arguments fit on the Rust stack before a call has to allocate.
pub(crate) type Args = SmallVec<[Value; 8]>;

/// Immutable call metadata, every handle rooted by the function itself.
///
/// Nothing of it is retained across a call or a collection.
#[derive(Clone, Copy, Debug)]
pub(super) struct JsCall {
    pub(super) function: ObjectId,
    pub(super) code: CodeId,
    pub(super) scope: ScopeId,
    pub(super) realm: u32,
    pub(super) this_mode: ThisMode,
    pub(super) flags: CodeFlags,
}

/// A callback a native operation calls repeatedly, classified once.
///
/// Special callables keep the ordinary dispatch path. Its root lasts until the native boundary.
#[derive(Debug)]
pub(crate) struct PreparedCallback {
    pub(super) callee: Value,
    pub(super) js: Option<JsCall>,
}

/// How deeply the interpreter may be re-entered from native code.
///
/// Each re-entry holds a real machine frame, so the stack budget decides, this only bounds it.
pub(crate) const MAX_NATIVE_DEPTH: usize = 20_000;

/// The receiver and argument words [`Engine::enter_compiled_call`] lays out itself.
pub(super) const ENTER_WORDS: usize = 16;

/// The compile no budget refuses, so a program over a tiny budget still parses its next line and
/// meets the heap's error where it runs.
const COMPILE_FLOOR: usize = 16 << 20;

/// The values on the engine's stack from which a call weighs their bytes against the budgets
/// ([`Engine::check_call_entry`]), half a megabyte, so a shallow program pays one compare.
const DEEP_STACK: usize = 1 << 16;

impl Engine {
    /// `key in object`, a `TypeError` for a non-object right side.
    ///
    /// Both are rooted while the key is made, which may run a program.
    pub(crate) fn in_operator(&mut self, key_value: Value, object: Value) -> JsResult<bool> {
        if !object.is_object() {
            let (key, shown) = (self.describe(key_value), self.describe(object));
            return self.throw_type_error(Message::InvalidInOperatorUse, &[&key, &shown]);
        }
        let guard = self.root(object);
        self.root(key_value);
        let key = self.to_property_key(key_value);
        let has = key.and_then(|key| {
            let has = self.has_property(ObjectId::from_raw(object.as_handle()), key)?;
            // What was found is written where compiled `in` reads it (`Op::HasMegamorphic`).
            self.remember_read(object, key);
            Ok(has)
        });
        self.unroot(guard);
        has
    }

    /// A numeric unary operator on any value, `ToNumeric` first, then its form.
    ///
    /// Operators but `-`, `~`, `++` and `--` answer the numeric value itself.
    pub(crate) fn unary_slow(&mut self, kind: crate::jit::decode::Unary, value: Value) -> JsResult {
        use crate::jit::decode::Unary as U;
        if kind == U::Pos {
            // Unary `+` is the one numeric operator with no BigInt form, it is `ToNumber`, and a
            // `BigInt` is refused as `ToNumber` refuses one.
            if value.is_bigint() {
                return self.throw_type_error(Message::BigIntToNumber, &[]);
            }
            return Ok(Value::number(self.to_number(value)?));
        }
        let numeric = if value.is_number() {
            value
        } else {
            self.to_numeric(value)?
        };
        if !matches!(kind, U::Neg | U::BitNot | U::Inc | U::Dec) {
            return Ok(numeric);
        }
        if numeric.is_bigint() {
            let held = self.bigint_of(numeric);
            let made = match kind {
                U::Neg => held.negate(),
                U::BitNot => held.not(),
                U::Inc => held.add(&crate::heap::bigint::BigInt::from_i64(1)),
                _ => held.sub(&crate::heap::bigint::BigInt::from_i64(1)),
            };
            return Ok(self.new_bigint(&made));
        }
        let number = self.to_number(numeric)?;
        Ok(match kind {
            U::Neg => Value::number(-number),
            U::BitNot => Value::int(!self.to_int32(numeric)?),
            U::Inc => Value::number(number + 1.0),
            _ => Value::number(number - 1.0),
        })
    }

    /// A binary operator on any two values, as the instruction would do it.
    ///
    /// What compiled code asks for at a site that meets something other than numbers.
    pub(crate) fn binary_slow(
        &mut self,
        kind: crate::jit::decode::Binary,
        left: Value,
        right: Value,
    ) -> JsResult {
        use crate::jit::decode::Binary as B;
        let instr = match kind {
            B::Add => return self.add(left, right),
            B::Sub => Instr::Sub,
            B::Mul => Instr::Mul,
            B::Div => Instr::Div,
            B::Rem => Instr::Rem,
            B::Pow => Instr::Pow,
            B::BitAnd => Instr::BitAnd,
            B::BitOr => Instr::BitOr,
            B::BitXor => Instr::BitXor,
            B::Shl => Instr::Shl,
            B::Shr => Instr::Shr,
            B::UShr => Instr::UShr,
        };
        let (left, right) = self.both_numeric(left, right)?;
        if kind == B::UShr {
            if left.is_bigint() || right.is_bigint() {
                let error = self.unsigned_shift_of_bigint(left, right);
                return Err(error);
            }
            let x = self.to_uint32(left)?;
            let y = self.to_uint32(right)? & 31;
            return Ok(Value::from(x >> y));
        }
        if let Some(value) = self.try_bigint_arithmetic(instr, left, right)? {
            return Ok(value);
        }
        match kind {
            B::Sub | B::Mul | B::Div | B::Rem | B::Pow => {
                let x = self.to_number(left)?;
                let y = self.to_number(right)?;
                Ok(Value::number(match kind {
                    B::Sub => x - y,
                    B::Mul => x * y,
                    B::Div => x / y,
                    B::Rem => js_remainder(x, y),
                    _ => js_pow(x, y),
                }))
            }
            B::BitAnd | B::BitOr | B::BitXor => {
                let x = self.to_int32(left)?;
                let y = self.to_int32(right)?;
                Ok(Value::int(match kind {
                    B::BitAnd => x & y,
                    B::BitOr => x | y,
                    _ => x ^ y,
                }))
            }
            _ => {
                let x = self.to_int32(left)?;
                let y = self.to_uint32(right)? & 31;
                Ok(Value::int(if kind == B::Shl { x << y } else { x >> y }))
            }
        }
    }

    /// Joins `count` stack values from `start` into one, as `+` would.
    ///
    /// Strings in one go ([`Strings::concat_parts`]), others pairwise. The values stay rooted on
    /// the stack.
    ///
    /// [`Strings::concat_parts`]: crate::heap::string::Strings::concat_parts
    pub(crate) fn concat_values(&mut self, start: usize, count: usize) -> JsResult {
        let end = start + count;
        if self.stack[start..end].iter().all(|value| value.is_string()) {
            let parts: SmallVec<[StringId; 8]> = self.stack[start..end]
                .iter()
                .map(|value| StringId::from_raw(value.as_handle()))
                .collect();
            let joined = self.strings.concat_parts(&parts);
            let Some(joined) = joined else {
                return self.throw_range_error(Message::InvalidStringLength, &[]);
            };
            return Ok(Value::string(joined.raw()));
        }
        let mut joined = self.stack[start];
        for at in start + 1..end {
            let right = self.stack[at];
            joined = self.add(joined, right)?;
        }
        Ok(joined)
    }

    /// The unchecked half of [`Api::run_script`](crate::Api::run_script).
    pub(crate) fn run_script(&mut self, code: CodeId) -> JsResult {
        // A script's `this` is the realm's global `this` value, the global object, or the proxy a
        // browser puts in front of it (`host::global`).
        let global = self.realm.global_this;
        let entry = self.frames.len();
        // A script frame still records where its arguments would be, where returns cut back to.
        let args_base = self.stack_top + 2;
        self.reserve(2);
        // Written, not stepped over, since the collector follows these two slots.
        self.stack[args_base - 2] = Value::UNDEFINED;
        self.stack[args_base - 1] = Value::UNDEFINED;
        self.stack_top = args_base;
        let realm = self.realm_index;
        self.push_frame(
            code,
            global,
            ObjectId::NONE,
            ScopeId::NONE,
            Value::UNDEFINED,
            args_base,
            0,
            realm,
        );
        // A script is no native, whichever one asked for it to run.
        let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
        let result = self.execute(entry);
        self.running_native = running;
        // The microtask checkpoint, not the event loop, and only with nothing beneath or watching.
        let held = self.root(match result {
            Ok(value) | Err(value) => value,
        });
        if !self.host_checkpoint && entry == 0 && !self.draining && self.effects.is_none() {
            self.run_microtasks();
        }
        self.unroot(held);
        result
    }

    /// Both sides of an arithmetic operator, each converted to a numeric exactly once, left first.
    ///
    /// # Errors
    /// Whatever the conversions throw.
    pub(super) fn both_numeric(&mut self, left: Value, right: Value) -> JsResult<(Value, Value)> {
        // The overwhelmingly common case, and one that converts nothing.
        if !left.is_object() && !right.is_object() {
            return Ok((left, right));
        }
        // Only an object brings a `valueOf`, and only a `valueOf` can collect. One is here, so the
        // pair is held down while it runs, both came off the stack and neither is on it now.
        let guard = self.root(left);
        self.root(right);
        let both = self.numeric_pair(left, right);
        self.unroot(guard);
        both
    }

    /// Both operands converted, left first, with the first result held while the second converts.
    ///
    /// # Errors
    /// Whatever the conversions throw.
    pub(super) fn numeric_pair(&mut self, left: Value, right: Value) -> JsResult<(Value, Value)> {
        let left = self.to_numeric(left)?;
        self.root(left);
        let right = self.to_numeric(right)?;
        Ok((left, right))
    }

    /// `{a, ...rest}`, a fresh object holding every own enumerable property a pattern did not name.
    ///
    /// # Errors
    /// Whatever the getters throw, and a `TypeError` for a source with no properties at all.
    pub(crate) fn object_rest(&mut self, source: Value, taken: Value) -> JsResult<Value> {
        let fresh = self.new_ordinary_object();
        self.root_object(fresh);
        if source.is_nullish() {
            return self.throw_type_error(Message::UndefinedOrNullToObject, &[]);
        }
        let from = self.to_object(source)?;
        self.root_object(from);
        let excluded: SmallVec<[Value; 4]> = if taken.is_object() {
            self.objects
                .get(ObjectId::from_raw(taken.as_handle()))
                .elements
                .dense_values()
                .map_or_else(SmallVec::new, SmallVec::from_slice)
        } else {
            SmallVec::new()
        };
        let mut skip: SmallVec<[PropertyKey; 4]> = SmallVec::new();
        for key in excluded {
            if key.is_empty() {
                continue;
            }
            skip.push(self.to_property_key(key)?);
        }
        // `CopyDataProperties` with the names taken left out, as `{...x}` copies, so a source
        // whose layout says what it holds is copied slot by slot.
        self.copy_own_enumerable(Value::object(from.raw()), fresh, &skip, false)?;
        Ok(Value::object(fresh.raw()))
    }

    /// The running frame's own `this`, empty where a derived constructor has not bound one.
    pub(crate) fn this_value(&self) -> Value {
        self.frames
            .last()
            .map_or(Value::UNDEFINED, |frame| frame.this)
    }

    /// Runs the body of a direct `eval` in the frame that called it.
    ///
    /// `this`, the function, the scope chain and `new.target` are the caller's.
    ///
    /// # Errors
    /// Whatever the body throws.
    pub(crate) fn run_direct_eval(&mut self, code: CodeId) -> JsResult {
        // A debugger's own `eval` names its frame, an `eval` inside it runs where it is written.
        let Some(at) = self
            .eval_frame
            .take()
            .or_else(|| self.frames.len().checked_sub(1))
        else {
            return self.run_script(code);
        };
        let Some(caller) = self.frames.get(at) else {
            return self.run_script(code);
        };
        // The caller's, read by the text's top level, or by name inside a function.
        let (this, function, scope, new_target, caller_code) = (
            caller.this,
            caller.function,
            caller.scope,
            caller.new_target,
            caller.code,
        );
        // A setter's or a trap's mark is its own frame's, the text's return is not theirs.
        let new_target = if new_target.is_mark() {
            Value::UNDEFINED
        } else {
            new_target
        };
        let entry = self.frames.len();
        let args_base = self.stack_top + 2;
        self.reserve(2);
        // Written, not stepped over, since the collector follows these two slots.
        self.stack[args_base - 2] = Value::UNDEFINED;
        self.stack[args_base - 1] = Value::UNDEFINED;
        self.stack_top = args_base;
        let realm = self.function_realm(function);
        // A top-level arrow has no `this` to capture, so the text reads the program's.
        let this = {
            let body = self.codes.get(caller_code);
            if body.flags.contains(CodeFlags::ARROW) && !body.flags.contains(CodeFlags::IN_FUNCTION)
            {
                if body.module.get() == crate::module::NO_MODULE {
                    self.realm_at(realm)
                        .map_or(Value::UNDEFINED, |held| held.global_this)
                } else {
                    Value::UNDEFINED
                }
            } else {
                this
            }
        };
        self.push_frame(code, this, function, scope, new_target, args_base, 0, realm);
        let result = self.execute(entry);
        // The checkpoint as in `run_script`, only where nothing runs beneath.
        if !self.host_checkpoint && entry == 0 && !self.draining {
            self.run_microtasks();
        }
        result
    }

    /// A write through a reference to a `var` a direct `eval` added, deletable.
    ///
    /// One a `delete` took away after the reference was made is made again.
    pub(super) fn write_added_binding(
        &mut self,
        scope: ScopeId,
        at: u32,
        key: PropertyKey,
        value: Value,
        strict: bool,
    ) -> JsResult<Step> {
        let held = self.scopes.get(scope);
        let gone = held.extra()[at as usize - held.values.len()].0 == StringId::NONE;
        if !gone {
            self.scopes.get_mut(scope).set_at(at, value);
            return Ok(Step::Next);
        }
        let PropertyKey::Name(name) = key else {
            return Ok(Step::Next);
        };
        if strict {
            let text = self.key_text(key);
            return Err(self.error_from(NativeError::Reference, Message::NotDefined, &[&text]));
        }
        let scope = self.scopes.get_mut(scope);
        let index = scope.declare(name, Value::UNDEFINED);
        scope.set_at(index, value);
        Ok(Step::Next)
    }

    /// The getter a site's line found, to call, or `undefined` for a setter-only accessor.
    pub(super) fn found_getter(&mut self, getter: Value, receiver: Value) -> Found {
        if !getter.is_object() {
            self.push(Value::UNDEFINED);
            return Found::Value;
        }
        // A host getter with a fast path is read here, as compiled code reads it.
        if let Some(value) =
            self.fast_host_run(ObjectId::from_raw(getter.as_handle()), receiver, &[])
        {
            self.push(value);
            return Found::Value;
        }
        Found::Getter { getter, receiver }
    }

    /// The `ReferenceError` of a binding read or written in its dead zone, naming it.
    pub(super) fn uninitialized_name(&mut self, key: PropertyKey) -> Value {
        let text = self.key_text(key);
        self.error_from(
            NativeError::Reference,
            Message::AccessedUninitializedVariable,
            &[&text],
        )
    }

    /// A direct `eval` gave a scope this name, so global `GetName` sites ask again.
    ///
    /// By the epoch and its compiled copy (`Op::CheckNameEpoch`, [`Engine::names_added`]).
    pub(super) fn name_added(&mut self, name: StringId) {
        self.names_added.insert(name);
        self.name_epoch = self.name_epoch.wrapping_add(1);
        self.publish_name_epoch();
    }

    /// The unchecked half of [`Api::call`](crate::Api::call), for the engine's own callers.
    pub(crate) fn call(&mut self, callee: Value, this: Value, args: &[Value]) -> JsResult {
        // A terminated engine runs nothing, so a loop-free function is stopped here too.
        if !self.nothing_to_poll() && self.poll_interrupt() {
            return Err(Value::UNDEFINED);
        }
        // A native calling back, counted against the native for the report. What it calls runs as
        // no native, so that the calls *that* makes are not counted against this one too.
        if crate::jit::reporting() && self.running_native.is_some() {
            self.jit.note_slow(
                crate::jit::Slow::Callback,
                u32::MAX,
                self.running_native.raw(),
            );
        }
        // A host's call or a job's, no native running and none forwarded, has nothing to note or
        // put back, and a compiled callee is entered at once.
        if self.running_native.is_none() && self.forwarded_incumbent.is_none() {
            let plain = self.plain_js_call(callee);
            let result = if self.jit.enabled
                && let Some(call) = &plain
                && let Some(result) = self.enter_compiled_call(callee, call, this, args)
            {
                result
            } else {
                self.call_not_compiled(callee, this, args, plain)
            };
            debug_assert!(
                self.running_native.is_none() && self.forwarded_incumbent.is_none(),
                "a call left a native running or an incumbent forwarded behind it"
            );
            return result;
        }
        let waiting = self.wait_on_callback();
        let forwarded = self.forward_incumbent(callee);
        let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
        let result = self.call_as_no_native(callee, this, args);
        self.running_native = running;
        self.forwarded_incumbent = forwarded;
        if waiting {
            self.stacks.natives.pop();
        }
        result
    }

    /// Runs a built-in that calls back into JavaScript, noted as waiting once for the run.
    ///
    /// # Errors
    /// Whatever the run throws.
    pub(crate) fn waiting_on_callbacks<T>(
        &mut self,
        run: impl FnOnce(&mut Self) -> JsResult<T>,
    ) -> JsResult<T> {
        let waiting = self.wait_on_callback();
        let result = run(self);
        if waiting {
            self.stacks.natives.pop();
        }
        result
    }

    /// Notes the running native as waiting on a callback, for a trace taken inside it.
    ///
    /// Answers whether it did, which is whether the caller pops it again.
    #[inline(always)]
    pub(super) fn wait_on_callback(&mut self) -> bool {
        if self.running_native.is_none()
            || self.stacks.natives.last().is_some_and(|noted| {
                noted.below == self.frames.len() && noted.function == self.running_native
            })
        {
            return false;
        }
        self.stacks.natives.push(crate::engine::NativeFrame {
            below: self.frames.len(),
            function: self.running_native,
            this: self.native_this,
            new_target: self.native_new_target,
            sp: crate::trace::stack_position(),
        });
        true
    }

    /// [`Engine::call`] without the interrupt poll and the running native, for the job queue.
    ///
    /// # Errors
    /// As [`Engine::call`].
    pub(crate) fn call_as_no_native(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> JsResult {
        // What kind of function it is, asked once for both plain ways in.
        let plain = self.plain_js_call(callee);
        // The ordinary case first, a compiled bytecode function entered without a packet.
        if self.jit.enabled
            && let Some(call) = &plain
            && let Some(result) = self.enter_compiled_call(callee, call, this, args)
        {
            return result;
        }
        self.call_not_compiled(callee, this, args, plain)
    }

    /// The rest of [`Engine::call_as_no_native`], a callee with no compiled code to enter.
    ///
    /// `plain` is what [`Engine::plain_js_call`] said of it.
    #[inline(never)]
    fn call_not_compiled(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
        plain: Option<JsCall>,
    ) -> JsResult {
        if plain.is_none() && !self.is_callable(callee) {
            // A built-in's call, which cannot be placed in the program either, the value written as
            // `number 1 is not a function`.
            let site = self.default_call_site(callee);
            return self.throw_type_error(Message::CalledNonCallable, &[&site]);
        }
        let base = self.stack_top;
        self.reserve(args.len() + 2);
        self.stack[base] = callee;
        self.stack[base + 1] = this;
        for (n, &argument) in args.iter().enumerate() {
            self.stack[base + 2 + n] = argument;
        }
        self.stack_top = base + 2 + args.len();
        // A proxy trap lookup can call JavaScript before the target's frame exists. Keep
        // the same complete packet visible to the collector for either dispatch path.
        let result = if plain.is_none()
            && let Some(proxy) = self.proxy_of(ObjectId::from_raw(callee.as_handle()))
        {
            self.in_root_scope(|engine| {
                // A getter can revoke the proxy and detach the captured call state. Keep
                // that state alive until this operation ends, including a found trap.
                if !proxy.revoked() {
                    engine.root_object(proxy.target);
                    engine.root_object(proxy.handler);
                }
                engine.proxy_call(proxy, this, args)
            })
        } else if let Some(call) = plain
            && self.plain_body(&call)
        {
            // A plain body the interpreter runs as it stands, and what the general activation would
            // ask of it again, its kind, its flags, whether it is compiled, was asked a line ago.
            match self.check_call_entry() {
                Ok(()) => self.call_plain_on_stack(&call, this, base + 2, args.len()),
                Err(error) => Err(error),
            }
        } else {
            self.call_on_stack(base + 2, args.len(), Value::UNDEFINED)
        };
        self.stack_top = base;
        result
    }

    /// A getter whose whole body is one guarded read needs no activation.
    ///
    /// Anything else takes the ordinary call path and teaches the body's caches.
    pub(crate) fn call_getter(&mut self, getter: Value, receiver: Value) -> JsResult {
        // A host getter with a fast path, a DOM node's `nodeType`, a canvas's `width`, read as
        // compiled code reads it, the receiver's class checked and one word taken out of it.
        let answered = if getter.is_object()
            && let Some(value) =
                self.fast_host_run(ObjectId::from_raw(getter.as_handle()), receiver, &[])
        {
            Some(value)
        } else {
            self.leaf_getter_value(getter, receiver)
        };
        if let Some(value) = answered {
            // The call's limits and its safepoint, which may collect. No frame holds the receiver
            // or the answer as an ordinary call's would, and the caller reads on in the receiver.
            let guard = self.root(receiver);
            self.root(value);
            let entered = self.check_call_entry();
            self.unroot(guard);
            entered?;
            return Ok(value);
        }
        self.call(getter, receiver, &[])
    }

    pub(super) fn leaf_getter_value(&self, getter: Value, receiver: Value) -> Option<Value> {
        if !getter.is_object() || !receiver.is_object() {
            return None;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(getter.as_handle()))
            .data()
        else {
            return None;
        };
        let state = self.functions.get(state);
        if state.realm != self.realm_index
            || state.this_mode == ThisMode::Lexical
            || !matches!(
                state.constructor,
                crate::function::ConstructorKind::None | crate::function::ConstructorKind::Base
            )
        {
            return None;
        }
        let FunctionKind::Js { code, .. } = state.kind else {
            return None;
        };
        let code = self.codes.get(code);
        if code.flags.intersects(
            CodeFlags::GENERATOR
                .union(CodeFlags::ASYNC)
                .union(CodeFlags::LAZY),
        ) {
            return None;
        }
        match code.instrs.get(code.entry as usize..)? {
            [Instr::GetThisProp(cache), Instr::Return, ..] => {
                let entry = code.caches.get(*cache as usize)?.get();
                let object = self.objects.get(ObjectId::from_raw(receiver.as_handle()));
                self.cached_read(entry, object).or_else(|| {
                    // A compiled getter can already know several layouts while its bytecode
                    // line still names only one. Use the same guarded shared cases as a read.
                    let (holder, slot) = self.remembered(object.shape, entry.key)?;
                    let object = if holder.is_none() {
                        object
                    } else {
                        self.objects.get(holder)
                    };
                    Some(object.slot(slot))
                })
            }
            [Instr::GetThis, Instr::Return, ..] => Some(receiver),
            [Instr::PushUndefined, Instr::Return, ..] | [Instr::ReturnUndefined, ..] => {
                Some(Value::UNDEFINED)
            }
            [Instr::PushNull, Instr::Return, ..] => Some(Value::NULL),
            [Instr::PushTrue, Instr::Return, ..] => Some(Value::TRUE),
            [Instr::PushFalse, Instr::Return, ..] => Some(Value::FALSE),
            [Instr::PushInt(value), Instr::Return, ..] => Some(Value::int(*value)),
            [Instr::PushConst(index), Instr::Return, ..] => {
                match code.constants.get(*index as usize)? {
                    Constant::Number(value) => Some(Value::number(*value)),
                    Constant::String(id) => Some(Value::string(id.raw())),
                    Constant::BigInt(id) => Some(Value::bigint(id.raw())),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    /// Prepares a callback after the native's callable check, running nothing.
    ///
    /// Checks that can change, a class callee or a revoked proxy, stay per call.
    pub(super) fn plain_js_call(&self, callee: Value) -> Option<JsCall> {
        if !callee.is_object() {
            return None;
        }
        let function = ObjectId::from_raw(callee.as_handle());
        // The function and its state read once, since every host call into a script asks.
        let ObjectData::Function { state, scope, .. } = *self.objects.get(function).data() else {
            return None;
        };
        let held = self.functions.get(state);
        if !matches!(
            held.constructor,
            crate::function::ConstructorKind::None | crate::function::ConstructorKind::Base
        ) {
            return None;
        }
        let FunctionKind::Js { code, .. } = held.kind else {
            return None;
        };
        Some(JsCall {
            function,
            code,
            scope,
            realm: held.realm,
            this_mode: held.this_mode,
            flags: self.codes.get(code).flags,
        })
    }

    pub(crate) fn prepare_callback(&mut self, callee: Value) -> PreparedCallback {
        let callback = self.prepare_rooted_callback(callee);
        self.root(callee);
        callback
    }

    /// Classifies a callback the caller already roots, adding no root of its own.
    pub(crate) fn prepare_rooted_callback(&self, callee: Value) -> PreparedCallback {
        let js = if callee.is_object() {
            let function = ObjectId::from_raw(callee.as_handle());
            if let ObjectData::Function { state, .. } = *self.objects.get(function).data() {
                let held = self.functions.get(state);
                // An arrow is prepared like any function, its `this` and `new.target` from the
                // metadata.
                if matches!(
                    held.constructor,
                    crate::function::ConstructorKind::None | crate::function::ConstructorKind::Base
                ) {
                    self.js_call_metadata(function, state).filter(|call| {
                        !call
                            .flags
                            .intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC))
                    })
                } else {
                    None
                }
            } else {
                None
            }
        } else {
            None
        };
        PreparedCallback { callee, js }
    }

    /// Invokes a prepared callback with `call`'s argument and root boundary.
    ///
    /// Only immutable classification was hoisted.
    pub(crate) fn call_prepared_callback(
        &mut self,
        callback: &PreparedCallback,
        this: Value,
        args: &[Value],
    ) -> JsResult {
        let Some(call) = callback.js else {
            let result = self.call(callback.callee, this, args);
            return result;
        };
        // The callee runs as no native, the native noted as waiting once for all calls.
        let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
        // Installed compiled code is entered without a packet on the stack.
        if self.jit.enabled
            && let Some(result) = self.enter_compiled_call(callback.callee, &call, this, args)
        {
            self.running_native = running;
            return result;
        }
        let base = self.stack_top;
        self.reserve(args.len() + 2);
        self.stack[base] = callback.callee;
        self.stack[base + 1] = this;
        // One store each for the few a built-in passes, a value, an index, the array, an
        // accumulator, rather than the call to `memcpy` a slice copy becomes.
        for (at, &value) in args.iter().enumerate().take(4) {
            self.stack[base + 2 + at] = value;
        }
        if args.len() > 4 {
            self.stack[base + 6..base + 2 + args.len()].copy_from_slice(&args[4..]);
        }
        self.stack_top = base + 2 + args.len();
        let result = match self.check_call_entry() {
            Ok(()) if self.plain_body(&call) => {
                self.call_plain_on_stack(&call, this, base + 2, args.len())
            }
            Ok(()) => self.call_js_on_stack(call, this, base + 2, args.len(), Value::UNDEFINED),
            Err(error) => Err(error),
        };
        self.running_native = running;
        self.stack_top = base;
        result
    }

    /// Whether a callee's body runs as plain bytecode from its first instruction.
    ///
    /// With the compiler on, a body pays for the call out of its heat, as `h_call` decides.
    #[inline]
    pub(super) fn plain_body(&self, call: &JsCall) -> bool {
        if call.flags.intersects(
            CodeFlags::LAZY
                .union(CodeFlags::GENERATOR)
                .union(CodeFlags::ASYNC)
                .union(CodeFlags::NEVER_AWAITS),
        ) {
            return false;
        }
        if !self.jit.enabled {
            return true;
        }
        let body = self.codes.get(call.code);
        if !body.tierable.get() {
            return true;
        }
        let Some(paid) = body.heat.get().pay(body.instrs.len() as i64) else {
            return false;
        };
        body.heat.set(paid);
        true
    }

    /// Calls a plain body from Rust, entry checks made ([`Engine::execute_entered`]).
    pub(super) fn call_plain_on_stack(
        &mut self,
        call: &JsCall,
        this: Value,
        args_base: usize,
        argc: usize,
    ) -> JsResult {
        let held = self.enter_realm(call.realm);
        // An arrow reads its function's `this` as a captured binding. The receiver is kept for the
        // trace, which names the call by it.
        let this = if call.this_mode == ThisMode::Lexical {
            this
        } else {
            self.coerce_this(this, call.this_mode)
        };
        let entry = self.frames.len();
        self.push_frame(
            call.code,
            this,
            call.function,
            call.scope,
            Value::UNDEFINED,
            args_base,
            argc,
            call.realm,
        );
        let out = self.execute_entered(entry);
        self.enter_realm(held);
        out
    }

    /// Pushes a reaction handler's frame where the checkpoint's loop just popped one.
    ///
    /// `false` where the handler is not a plain bytecode function.
    pub(crate) fn push_job_frame(&mut self, callee: Value, argument: Value) -> bool {
        let Some(call) = self.plain_js_call(callee) else {
            return false;
        };
        if !self.plain_body(&call) || self.check_call_entry().is_err() {
            return false;
        }
        let base = self.stack_top;
        self.reserve(3);
        self.stack[base] = callee;
        self.stack[base + 1] = Value::UNDEFINED;
        self.stack[base + 2] = argument;
        self.stack_top = base + 3;
        let this = if call.this_mode == ThisMode::Lexical {
            Value::UNDEFINED
        } else {
            self.coerce_this(Value::UNDEFINED, call.this_mode)
        };
        self.enter_realm(call.realm);
        self.push_frame(
            call.code,
            this,
            call.function,
            call.scope,
            Value::UNDEFINED,
            base + 2,
            1,
            call.realm,
        );
        true
    }

    /// A call from Rust into installed compiled code, for a callee of known kind.
    ///
    /// The receiver and arguments go straight into the thunk's words. `None` for any other call.
    pub(super) fn enter_compiled_call(
        &mut self,
        callee: Value,
        call: &JsCall,
        this: Value,
        args: &[Value],
    ) -> Option<JsResult> {
        // A never-awaiting async function enters by the way that makes its promise.
        let suspends = call
            .flags
            .intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC))
            && !call.flags.contains(CodeFlags::NEVER_AWAITS);
        let argc = args.len();
        if argc >= ENTER_WORDS
            || suspends
            || call.flags.contains(CodeFlags::DERIVED)
            || call.realm != self.realm_index
        {
            return None;
        }
        let entry = self.jit.compiled_entry(call.code)?;
        // A due collection takes the way in that collects at the call's entry, with the arguments
        // on the stack, since a loop-free body would never reach another safepoint. A native loop
        // calling one would fill the heap.
        if self.frames.len() >= self.call_gate || !self.stack_left() || self.gc_pending {
            return None;
        }
        let this = match call.this_mode {
            ThisMode::Strict | ThisMode::Lexical => this,
            ThisMode::Global if this.is_object() => this,
            ThisMode::Global if this.is_nullish() => self.realm.global_this,
            ThisMode::Global => return None,
        };
        let mut words = [std::mem::MaybeUninit::<u64>::uninit(); ENTER_WORDS];
        words[0].write(this.bits());
        for (at, value) in args.iter().enumerate() {
            words[at + 1].write(value.bits());
        }
        // SAFETY: the first `argc + 1` words, the receiver and the arguments, were written above.
        let words = unsafe { std::slice::from_raw_parts(words.as_ptr().cast::<u64>(), argc + 1) };
        let base = self.stack_top;
        self.reserve(1);
        self.stack[base] = callee;
        self.stack_top = base + 1;
        self.jit.entered += 1;
        let result = self.jit_enter(entry, callee, argc, words, Value::UNDEFINED);
        self.stack_top = base;
        Some(self.checked_answer(result, callee, "enter_compiled_call"))
    }

    /// Whether a function is a derived class with a written constructor.
    pub(super) fn derived_with_body(&self, function: ObjectId) -> bool {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        self.functions.get(state).constructor == crate::function::ConstructorKind::Derived
    }

    /// The `this` a `super()` enters a JavaScript base constructor with.
    ///
    /// Made for `new.target`. `None` for a derived one with a body, whose own `super()` makes it.
    ///
    /// # Errors
    /// The `TypeError` for a parent that is no constructor, and what making the instance throws.
    pub(super) fn super_this_in_chain(
        &mut self,
        parent: Value,
        new_target: Value,
    ) -> JsResult<Option<Value>> {
        if !self.is_constructor(parent) {
            let error = self.not_super_constructor(parent);
            return Err(error);
        }
        let function = ObjectId::from_raw(parent.as_handle());
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return Ok(None);
        };
        let held = self.functions.get(state);
        if !matches!(held.kind, FunctionKind::Js { .. }) {
            return Ok(None);
        }
        Ok(match held.constructor {
            crate::function::ConstructorKind::Derived => Some(Value::EMPTY),
            crate::function::ConstructorKind::DefaultDerived => None,
            _ => {
                let made = self.make_this_for(function, new_target)?;
                let guard = self.root(made);
                let done = self.install_private_methods(function, made);
                self.unroot(guard);
                done?;
                Some(made)
            }
        })
    }

    /// The unchecked half of [`Api::construct`](crate::Api::construct).
    ///
    /// A native constructing a script's class is noted as waiting on it, as for a call.
    pub(crate) fn construct(
        &mut self,
        callee: Value,
        args: &[Value],
        new_target: Value,
    ) -> JsResult {
        let waiting = self.running_native.is_some()
            && self.is_script_function(callee)
            && self.wait_on_callback();
        let forwarded = self.forward_incumbent(callee);
        let running = std::mem::replace(&mut self.running_native, ObjectId::NONE);
        // Reading `new.target.prototype`, a proxy's trap and a built-in's own first reads run the
        // program before the arguments are in a frame, and a list made for the call, a spread's or
        // `Reflect.construct`'s, is all that holds them.
        let depth = self.roots.len();
        self.roots.extend_from_slice(args);
        self.roots.extend_from_slice(&[callee, new_target]);
        let result = self.construct_noted(callee, args, new_target);
        self.roots.truncate(depth);
        self.running_native = running;
        self.forwarded_incumbent = forwarded;
        if waiting {
            self.stacks.natives.pop();
        }
        result
    }

    /// Notes the running native's caller realm for a native `callee` it is about to call.
    ///
    /// So `callee`'s [`Engine::run_native`] takes it as its caller's
    /// ([`Engine::incumbent_for_native`]). Returns what was noted before, to put back after.
    pub(super) fn forward_incumbent(&mut self, callee: Value) -> Option<u32> {
        let forwarded = (self.running_native.is_some() && self.is_native_function(callee))
            .then_some(self.native_caller_realm);
        std::mem::replace(&mut self.forwarded_incumbent, forwarded)
    }

    /// Whether `value` is a function of the engine's or the host's own, not of bytecode.
    pub(super) fn is_native_function(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(value.as_handle()))
            .data()
        else {
            return false;
        };
        matches!(self.functions.get(state).kind, FunctionKind::Native { .. })
    }

    /// Whether a value is a function written in JavaScript, a class among them.
    pub(crate) fn is_script_function(&self, value: Value) -> bool {
        if !value.is_object() {
            return false;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(value.as_handle()))
            .data()
        else {
            return false;
        };
        matches!(self.functions.get(state).kind, FunctionKind::Js { .. })
    }

    pub(super) fn construct_noted(
        &mut self,
        callee: Value,
        args: &[Value],
        new_target: Value,
    ) -> JsResult {
        if !self.is_constructor(callee) {
            let shown = self.describe(callee);
            return self.throw_type_error(Message::NotConstructor, &[&shown]);
        }
        let function = ObjectId::from_raw(callee.as_handle());
        if let Some(proxy) = self.proxy_of(function) {
            let new_target = if new_target.is_undefined() {
                callee
            } else {
                new_target
            };
            return self.proxy_construct(proxy, args, new_target);
        }
        // A built-in constructed by a plain `new`, or one building its own instance however it is
        // reached, `super()` too, is entered without the class questions.
        if let Some(built) = self.construct_builtin(function, args, callee, new_target) {
            return built;
        }
        // A default derived class forwards to its parent with the original `new.target`.
        if self.is_default_derived(function) {
            // Each class with fields constructs its parent from here, a native frame a level.
            if !self.stack_left() {
                let error = self.stack_overflow();
                return Err(error);
            }
            let parent = self.get_prototype_of(function)?;
            let parent_value = if parent.is_none() {
                Value::NULL
            } else {
                Value::object(parent.raw())
            };
            if !self.is_constructor(parent_value) {
                let error = self.not_super_constructor_of(parent_value, function);
                return Err(error);
            }
            // Parents that only pass the construction on are passed over, however long the run.
            let mut parent = parent;
            while self.only_forwards(parent) {
                let above = self.ordinary_prototype_of(parent);
                if above.is_none() || !self.is_constructor(Value::object(above.raw())) {
                    break;
                }
                parent = above;
            }
            let target = if new_target.is_undefined() {
                callee
            } else {
                new_target
            };
            // The class and its `new.target` are rooted, since nothing else may hold them.
            let held = self.root(callee);
            if target != callee {
                self.root(target);
            }
            // A class with fields or private methods runs a constructor of its own, which a trace
            // shows (`new B`). One without is skipped over.
            let framed = self.note_default_constructor(function, target);
            let built = (|| {
                let instance = self.construct(Value::object(parent.raw()), args, target)?;
                // The instance is held by nothing but this local while its fields are initialized,
                // and every initializer is a program.
                let guard = self.root(instance);
                let done = self.run_field_initializers(function, instance);
                self.unroot(guard);
                done?;
                Ok(instance)
            })();
            if framed {
                self.stacks.natives.pop();
            }
            self.unroot(held);
            return built;
        }
        // A derived constructor's `this` is whatever its `super()` builds, so there is nothing to
        // make here, and the empty value is what makes reading it before then an error.
        // A bound function's `[[Construct]]` is its target's, which makes the instance.
        let this = if self.is_derived(function)
            || self.builds_its_own(function)
            || self.is_bound(function)
        {
            Value::EMPTY
        } else {
            let made = self.make_this_for(function, new_target)?;
            let guard = self.root(made);
            let done = self.install_private_methods(function, made);
            self.unroot(guard);
            done?;
            made
        };
        let base = self.stack_top;
        self.reserve(args.len() + 2);
        self.stack[base] = callee;
        self.stack[base + 1] = this;
        for (n, &argument) in args.iter().enumerate() {
            self.stack[base + 2 + n] = argument;
        }
        self.stack_top = base + 2 + args.len();
        let result = self.call_on_stack(base + 2, args.len(), new_target);
        self.stack_top = base;
        // A constructor that returns a primitive returns the object that was made instead.
        let value = result?;
        Ok(if value.is_object() { value } else { this })
    }

    /// [`Engine::construct_noted`] for a built-in's own constructor, run on a new instance, or for
    /// a built-in that makes its own for any `new.target`.
    ///
    /// `None`, with nothing done, for anything else. The instance and arguments stay on the stack.
    pub(super) fn construct_builtin(
        &mut self,
        function: ObjectId,
        args: &[Value],
        callee: Value,
        new_target: Value,
    ) -> Option<JsResult> {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return None;
        };
        let held = self.functions.get(state);
        let FunctionKind::Native {
            call,
            construct,
            host: None,
            ..
        } = held.kind
        else {
            return None;
        };
        let (native, realm) = (construct.unwrap_or(call), held.realm);
        match held.constructor {
            crate::function::ConstructorKind::Base if new_target == callee => {}
            crate::function::ConstructorKind::SelfBuilding => {
                return self
                    .effects
                    .is_none()
                    .then(|| self.build_own(native, realm, function, args, new_target));
            }
            _ => return None,
        }
        if self.effects.is_some() {
            return None;
        }
        let this = Value::object(self.new_object_for_builtin(function)?.raw());
        let base = self.stack_top;
        self.reserve(args.len() + 1);
        self.stack[base] = this;
        self.stack[base + 1..base + 1 + args.len()].copy_from_slice(args);
        self.stack_top = base + 1 + args.len();
        let result = self.run_native(native, realm, function, this, args, new_target);
        self.stack_top = base;
        Some(result.map(|value| if value.is_object() { value } else { this }))
    }

    /// A built-in that makes its own instance, run with no `this`, what `call_on_stack` comes to
    /// for one without its dispatch.
    ///
    /// # Errors
    /// A `RangeError` past the deepest call, and whatever the built-in throws.
    fn build_own(
        &mut self,
        native: crate::function::NativeFn,
        realm: u32,
        function: ObjectId,
        args: &[Value],
        new_target: Value,
    ) -> JsResult {
        let base = self.stack_top;
        self.reserve(args.len() + 2);
        self.stack[base] = Value::object(function.raw());
        self.stack[base + 1] = Value::EMPTY;
        self.stack[base + 2..base + 2 + args.len()].copy_from_slice(args);
        self.stack_top = base + 2 + args.len();
        let result = match self.check_call_entry() {
            Ok(()) => self.run_native(native, realm, function, Value::EMPTY, args, new_target),
            Err(error) => Err(error),
        };
        self.stack_top = base;
        result
    }

    /// Whether a frame is a constructor's, which is what makes a returned primitive give `this`.
    ///
    /// An arrow *has* a `new.target`, the one where it was written, and is not a constructor,
    /// `function F() { this.f = () => 1 }` gives a function that answers 1, not the instance.
    pub(super) fn constructing(&self, frame: &Frame) -> bool {
        if frame.new_target.is_undefined() || frame.function.is_none() {
            return false;
        }
        let ObjectData::Function { state, .. } = *self.objects.get(frame.function).data() else {
            return false;
        };
        self.functions.get(state).constructor != crate::function::ConstructorKind::None
    }

    /// Whether `new` makes an ordinary object for `function`, as bytecode and classes do.
    pub(crate) fn makes_ordinary_instances(&self, function: ObjectId) -> bool {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        let held = self.functions.get(state);
        matches!(held.kind, FunctionKind::Js { .. })
            || held.constructor == crate::function::ConstructorKind::ClassBase
    }

    /// Whether `function` is a bound function.
    pub(crate) fn is_bound(&self, function: ObjectId) -> bool {
        self.bound_target(function).is_some()
    }

    /// What `function` is bound to, where it is a bound function.
    pub(crate) fn bound_target(&self, function: ObjectId) -> Option<ObjectId> {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return None;
        };
        match self.functions.get(state).kind {
            FunctionKind::Bound { target, .. } => Some(target),
            _ => None,
        }
    }

    /// Whether a native constructor makes its own instance rather than being handed one.
    pub(crate) fn builds_its_own(&self, function: ObjectId) -> bool {
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return false;
        };
        self.functions.get(state).constructor == crate::function::ConstructorKind::SelfBuilding
    }

    /// The object `new` hands a constructor as its `this`.
    ///
    /// A built-in's is a full record for its internal slot, a bytecode constructor's a compact one.
    pub(crate) fn make_this_for(&mut self, function: ObjectId, new_target: Value) -> JsResult {
        let target = if new_target.is_object() {
            ObjectId::from_raw(new_target.as_handle())
        } else {
            function
        };
        let ours = self.makes_ordinary_instances(function);
        let made = if ours {
            self.new_constructor_object(target)
        } else {
            self.new_object_for_builtin(target)
        };
        if let Some(object) = made {
            return Ok(Value::object(object.raw()));
        }
        let key = self.realm.keys.prototype;
        let prototype = self.get(target, key)?;
        // A function's `prototype` is made the first time it is read, the one just made is an own
        // data property now, and its instances are sized as every later one is.
        if prototype.is_object()
            && let Some(object) = if ours {
                self.new_constructor_object(target)
            } else {
                self.new_object_for_builtin(target)
            }
        {
            return Ok(Value::object(object.raw()));
        }
        let proto = if prototype.is_object() {
            ObjectId::from_raw(prototype.as_handle())
        } else {
            // The fallback is the intrinsic of `new.target`'s realm, a revoked proxy a `TypeError`.
            if self.revoked_on_the_way_to_a_realm(target) {
                return self.throw_type_error(Message::ProxyRevoked, &[]);
            }
            let here = self.intrinsic_prototype_of(function);
            let (from, to) = (self.function_realm(function), self.function_realm(target));
            self.same_intrinsic_in(from, to, here)
        };
        let object = self.new_object(proto);
        Ok(Value::object(object.raw()))
    }

    /// Whether [`Engine::function_realm`]'s walk from `function` meets a revoked proxy.
    pub(super) fn revoked_on_the_way_to_a_realm(&self, function: ObjectId) -> bool {
        let mut at = function;
        loop {
            if let Some(proxy) = self.proxy_of(at) {
                if proxy.revoked() {
                    return true;
                }
                at = proxy.target;
                continue;
            }
            let ObjectData::Function { state, .. } = *self.objects.get(at).data() else {
                return false;
            };
            match self.functions.get(state).kind {
                FunctionKind::Bound { target, .. } => at = target,
                _ => return false,
            }
        }
    }

    /// The prototype a built-in constructor's instances get when `new.target` cannot say.
    ///
    /// In the constructor's own realm, whichever one is running.
    pub(super) fn intrinsic_prototype_of(&mut self, function: ObjectId) -> ObjectId {
        let ordinary = self
            .realm_at(self.function_realm(function))
            .map_or(self.realm.object_prototype, |realm| realm.object_prototype);
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return ordinary;
        };
        // A supplied class constructor has no intrinsic, so `Object.prototype` is the fallback.
        let held = self.functions.get(state);
        if !matches!(held.kind, FunctionKind::Native { .. }) || held.constructor.is_class() {
            return ordinary;
        }
        let key = self.realm.keys.prototype;
        match self.get(function, key) {
            Ok(value) if value.is_object() => ObjectId::from_raw(value.as_handle()),
            _ => ordinary,
        }
    }

    /// Room for `extra` more values above the stack's top, which it almost always has.
    #[inline]
    pub(crate) fn reserve(&mut self, extra: usize) {
        let wanted = self.stack_top + extra;
        if self.stack.len() < wanted {
            self.grow_stack(wanted);
        }
    }

    /// [`Engine::reserve`] where the stack is shorter than `wanted`, grown to a power of two.
    #[cold]
    #[inline(never)]
    fn grow_stack(&mut self, wanted: usize) {
        self.stack
            .resize(wanted.next_power_of_two(), Value::UNDEFINED);
    }

    /// Calls whatever is at `args_base - 2`, with the arguments already on the stack.
    ///
    /// Dispatches calls whose target has not been prepared by a native operation. Both routes
    /// share invocation-time checks and the same JavaScript activation implementation.
    pub(crate) fn call_on_stack(
        &mut self,
        args_base: usize,
        argc: usize,
        new_target: Value,
    ) -> JsResult {
        let callee = self.stack[args_base - 2];
        let this = self.stack[args_base - 1];
        let function = ObjectId::from_raw(callee.as_handle());
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            let site = self.default_call_site(callee);
            return self.throw_type_error(Message::CalledNonCallable, &[&site]);
        };
        // Asked of the state in hand, not of the object again.
        let class_constructor = matches!(
            self.functions.get(state).constructor,
            crate::function::ConstructorKind::ClassBase
                | crate::function::ConstructorKind::Derived
                | crate::function::ConstructorKind::DefaultDerived
        );
        if new_target.is_undefined() && class_constructor {
            // The refusal is the *callee's* `TypeError`, by then its own context is the running
            // one.
            let held = self.enter_realm(self.functions.get(state).realm);
            let error = self.class_called_without_new(function);
            self.enter_realm(held);
            return Err(error);
        }

        self.check_call_entry()?;

        match &self.functions.get(state).kind {
            FunctionKind::Native { .. } => {
                self.call_native(function, state, this, args_base, argc, new_target)
            }
            FunctionKind::Bound { .. } => {
                let (callee, bound_this, all, onward) =
                    self.through_bound(function, args_base, argc, new_target);
                if new_target.is_undefined() {
                    self.call(callee, bound_this, &all)
                } else {
                    self.construct(callee, &all, onward)
                }
            }
            FunctionKind::Js { .. } => {
                let call = self
                    .js_call_metadata(function, state)
                    .expect("the JavaScript kind was checked");
                self.call_js_on_stack(call, this, args_base, argc, new_target)
            }
        }
    }

    /// The call a chain of bound functions from `function` stands for, its innermost target, the
    /// `this` bound last, every bound argument before the ones its outer functions bound and the
    /// stack's after them, and the `new.target` handed on.
    ///
    /// A `new.target` that is a bound function of the chain becomes its target, as each one's
    /// `[[Construct]]` hands it on, so a long chain is walked once and not by one call each.
    fn through_bound(
        &self,
        function: ObjectId,
        args_base: usize,
        argc: usize,
        new_target: Value,
    ) -> (Value, Value, Args, Value) {
        let (mut at, mut this, mut onward) = (function, Value::UNDEFINED, new_target);
        let mut chain: SmallVec<[_; 4]> = SmallVec::new();
        while let ObjectData::Function { state, .. } = *self.objects.get(at).data()
            && let FunctionKind::Bound {
                target,
                this: bound_this,
                ..
            } = self.functions.get(state).kind
        {
            chain.push(state);
            if onward == Value::object(at.raw()) {
                onward = Value::object(target.raw());
            }
            (at, this) = (target, bound_this);
        }
        let mut all = Args::new();
        for &state in chain.iter().rev() {
            if let FunctionKind::Bound { args, .. } = &self.functions.get(state).kind {
                all.extend(args.iter().copied());
            }
        }
        all.extend(self.stack[args_base..args_base + argc].iter().copied());
        (Value::object(at.raw()), this, all, onward)
    }

    /// Whether the engine's stack holds more than the budgets allow, asked where a call may grow it.
    ///
    /// It holds every interpreted frame's slots, which the machine stack does not see, so a
    /// recursion of large frames is held to the stack's budget by their bytes too, and to the
    /// heap's where that is less. A frame that grows it comes through [`Engine::check_call_entry`]
    /// or [`Engine::begin_call`].
    #[inline]
    fn engine_stack_full(&self) -> bool {
        self.stack_top > DEEP_STACK
            && self.stack_top.saturating_mul(size_of::<Value>())
                > self.stack_budget.min(self.memory_budget())
    }

    /// The invocation-time checks shared by ordinary and prepared calls.
    ///
    /// The callee, receiver and arguments must already be on the shared stack.
    #[inline]
    pub(super) fn check_call_entry(&mut self) -> JsResult<()> {
        if self.frames.len() >= self.max_call_depth {
            let error = self.stack_overflow();
            return Err(error);
        }
        if self.engine_stack_full() {
            let error = self.stack_overflow();
            return Err(error);
        }
        // A native calling a native is Rust calling Rust, so the machine stack is checked.
        if !self.stack_left() {
            let error = self.stack_overflow();
            return Err(error);
        }

        self.call_safepoint();
        Ok(())
    }

    /// A call's safepoint, where everything the call needs is on the stack.
    ///
    /// A program without loops collects here, its calls being its only safepoints.
    #[inline]
    pub(crate) fn call_safepoint(&mut self) {
        if self.safepoint_due() {
            self.safepoint();
        }
    }

    #[inline(always)]
    pub(super) fn js_call_metadata(
        &self,
        function: ObjectId,
        state: crate::function::FunctionId,
    ) -> Option<JsCall> {
        let ObjectData::Function { scope, .. } = *self.objects.get(function).data() else {
            return None;
        };
        let held = self.functions.get(state);
        let FunctionKind::Js { code, .. } = held.kind else {
            return None;
        };
        Some(JsCall {
            function,
            code,
            scope,
            realm: held.realm,
            this_mode: held.this_mode,
            flags: self.codes.get(code).flags,
        })
    }

    /// The common JavaScript activation path, rechecking tier state on every call.
    #[inline(always)]
    pub(super) fn call_js_on_stack(
        &mut self,
        call: JsCall,
        this: Value,
        args_base: usize,
        argc: usize,
        new_target: Value,
    ) -> JsResult {
        let JsCall {
            function,
            code,
            scope,
            realm: callee_realm,
            this_mode,
            flags,
        } = call;
        // A stub is compiled at its first call, and the flags its body decides are read after.
        let flags = if flags.contains(CodeFlags::LAZY) {
            self.compile_lazy(code)?;
            self.codes.get(code).flags
        } else {
            flags
        };
        let held = self.enter_realm(callee_realm);
        // An arrow reads its function's `this` and `new.target` as captured bindings, and has no
        // use for the receiver it is called with, which a trace names the call by all the same.
        let (this, new_target) = if this_mode == ThisMode::Lexical {
            (this, Value::UNDEFINED)
        } else {
            let passed = this;
            let this = self.coerce_this(passed, this_mode);
            self.hold_wrapper(passed, this, args_base);
            (this, new_target)
        };
        if flags.contains(CodeFlags::NEVER_AWAITS) {
            let made = self.call_async_plain(
                code,
                this,
                function,
                scope,
                new_target,
                callee_realm,
                args_base,
                argc,
            );
            self.enter_realm(held);
            return made;
        }
        // Calling a generator function runs none of its body, it lays out the frame the body *will*
        // run in, hands back an object holding it, and stops.
        if flags.intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC)) {
            let made = self.make_suspendable(code, this, function, scope, args_base, argc);
            self.enter_realm(held);
            return made;
        }
        let entry = self.frames.len();
        // Compiled code, where this body has some, a callee reached from a built-in is as hot as
        // one reached from the dispatch loop.
        if self.codes.get(code).tierable.get() {
            match self.jit_run(
                code,
                this,
                function,
                new_target,
                callee_realm,
                args_base,
                argc,
            ) {
                crate::jit::Ran::Answered(value) => {
                    self.enter_realm(held);
                    return Ok(value);
                }
                crate::jit::Ran::Threw(error) => {
                    self.enter_realm(held);
                    return Err(error);
                }
                crate::jit::Ran::No => {}
            }
        }
        // The realm is the one already entered, for an ordinary function it is what
        // `function_realm` would walk the object graph to find.
        self.push_frame(
            code,
            this,
            function,
            scope,
            new_target,
            args_base,
            argc,
            callee_realm,
        );
        let out = self.execute(entry);
        self.enter_realm(held);
        out
    }

    /// Calls an async function without `await` ([`CodeFlags::NEVER_AWAITS`]) plainly.
    ///
    /// The promise it answers settles with what the body returned or threw, with no generator.
    #[expect(
        clippy::too_many_arguments,
        reason = "the frame it runs, field by field, as `push_frame` takes it"
    )]
    pub(super) fn call_async_plain(
        &mut self,
        code: CodeId,
        this: Value,
        function: ObjectId,
        scope: ScopeId,
        new_target: Value,
        realm: u32,
        args_base: usize,
        argc: usize,
    ) -> JsResult {
        // Compiled, its way in makes and settles the promise (`async_plain_thunk`).
        if self.codes.get(code).tierable.get() {
            match self.jit_run(code, this, function, new_target, realm, args_base, argc) {
                crate::jit::Ran::Answered(promise) => return Ok(promise),
                crate::jit::Ran::Threw(error) => return Err(error),
                crate::jit::Ran::No => {}
            }
        }
        let promise = crate::builtins::promise::new_promise(self);
        let depth = self.roots.len();
        self.root_object(promise);
        let entry = self.frames.len();
        self.push_frame(
            code, this, function, scope, new_target, args_base, argc, realm,
        );
        let ran = self.execute(entry);
        // Where a return from the body's own frame leaves it, whichever way it ended.
        self.stack_top = args_base.saturating_sub(2);
        let answer = match ran {
            Ok(value) => {
                crate::builtins::promise::resolve_promise(self, promise, value);
                Ok(Value::object(promise.raw()))
            }
            Err(error) if self.terminating => Err(error),
            Err(error) => {
                crate::builtins::promise::reject_promise(self, promise, error);
                Ok(Value::object(promise.raw()))
            }
        };
        self.roots.truncate(depth);
        answer
    }

    /// Puts the wrapper of a sloppy function's primitive receiver where the receiver stood.
    ///
    /// Rooted there, since compiled code keeps `this` only in a register.
    #[inline]
    pub(super) fn hold_wrapper(&mut self, passed: Value, this: Value, args_base: usize) {
        if this.bits() != passed.bits()
            && args_base > 0
            && self.stack[args_base - 1].bits() == passed.bits()
        {
            self.stack[args_base - 1] = this;
        }
    }

    /// What `this` becomes inside a function, which depends only on how the function was written.
    pub(crate) fn coerce_this(&mut self, this: Value, mode: ThisMode) -> Value {
        match mode {
            // Strict code sees exactly what the caller passed, `undefined` included.
            ThisMode::Strict => this,
            // An arrow has no `this` of its own. The one it captured when it was made is used, and
            // the caller's is ignored entirely.
            ThisMode::Lexical => this,
            ThisMode::Global => {
                if this.is_nullish() {
                    return self.realm.global_this;
                }
                if this.is_object() {
                    return this;
                }
                // Sloppy mode wraps a primitive `this`, which is why `"x".big()` works.
                match self.to_object(this) {
                    Ok(object) => Value::object(object.raw()),
                    Err(_) => this,
                }
            }
        }
    }

    /// Names a function from its computed key, `SetFunctionName`, prefixing `get` or `set`.
    ///
    /// # Errors
    /// `RangeError: Invalid string length`, and whatever converting the key throws.
    pub(crate) fn name_from_key(
        &mut self,
        function: ObjectId,
        key: Value,
        kind: u32,
    ) -> JsResult<()> {
        let (opening, text, closing) = if key.is_symbol() {
            let id = crate::heap::object::SymbolId::from_raw(key.as_handle());
            match self.symbols.get(id).description {
                Some(text) => ("[", text, "]"),
                None => ("", self.strings.empty(), ""),
            }
        } else {
            ("", self.to_string_value(key)?, "")
        };
        let prefix = match kind {
            1 => "get ",
            2 => "set ",
            _ => "",
        };
        let name = if prefix.is_empty() && opening.is_empty() {
            text
        } else {
            let before = self.string(&format!("{prefix}{opening}"));
            let after = self.string(closing);
            // Joined as `+` joins, a long key shared and not copied. A thousand getters named by
            // one megabyte held a gigabyte of copies of it.
            let Some(joined) = self
                .strings
                .concat(before, text)
                .and_then(|joined| self.strings.concat(joined, after))
            else {
                return self.throw_range_error(Message::InvalidStringLength, &[]);
            };
            joined
        };
        let property = Property::data(Value::string(name.raw()), Attributes::CONFIGURABLE);
        self.define_own_property(function, self.realm.keys.name, property)?;
        Ok(())
    }

    /// Calls a native function with the arguments on the stack from `args_base`.
    ///
    /// Its realm, `new.target` and running native are set and put back here.
    pub(crate) fn call_native(
        &mut self,
        function: ObjectId,
        state: crate::function::FunctionId,
        this: Value,
        args_base: usize,
        argc: usize,
        new_target: Value,
    ) -> JsResult {
        // One read of the state for its kind, intrinsic and realm.
        let (call, construct, host, arithmetic, native_realm) = {
            let held = self.functions.get(state);
            let FunctionKind::Native {
                call,
                construct,
                host,
                ..
            } = held.kind
            else {
                return self.throw_type("not a native function");
            };
            (call, construct, host, held.arithmetic, held.realm)
        };
        // An evaluation watched for side effects asks each native what it may change.
        if self.effects.is_some()
            && let Some(refused) = self.refused_native(state, this)
        {
            return Err(refused);
        }
        if new_target.is_undefined()
            && arithmetic.is_some_and(|held| held.kind == crate::function::Arithmetic::NUMBER)
        {
            if argc == 0 {
                return Ok(Value::int(0));
            }
            if let Some(number) = self.primitive_number(self.stack[args_base]) {
                return Ok(number);
            }
        }
        let native = if new_target.is_undefined() {
            call
        } else {
            construct.unwrap_or(call)
        };
        // A host function's fast path, the one word a DOM getter reads.
        if new_target.is_undefined()
            && let Some(slot) = host
            && let Some(answer) = self.fast_host_at(
                slot,
                function,
                this,
                &self.stack[args_base..args_base + argc],
            )
        {
            return Ok(answer);
        }
        // A native's few arguments are stored one by one, with no `memcpy` call.
        if argc <= 4 {
            let held = few_arguments(&self.stack[args_base..args_base + argc]);
            return self.run_native(
                native,
                native_realm,
                function,
                this,
                &held[..argc],
                new_target,
            );
        }
        // `from_slice` copies the contiguous arguments without growing per element.
        let args = Args::from_slice(&self.stack[args_base..args_base + argc]);
        self.run_native(native, native_realm, function, this, &args, new_target)
    }

    /// A native's call through its call record, its state not read again.
    ///
    /// [`CallRecord::LEAN`].
    ///
    /// [`CallRecord::LEAN`]: crate::vm::threaded::CallRecord::LEAN
    #[inline]
    pub(crate) fn call_native_recorded(
        &mut self,
        record: &threaded::CallRecord,
        function: ObjectId,
        this: Value,
        args_base: usize,
        argc: usize,
    ) -> JsResult {
        if record.about & threaded::CallRecord::LEAN == 0 || self.effects.is_some() || argc > 4 {
            return self.call_native(
                function,
                record.native,
                this,
                args_base,
                argc,
                Value::UNDEFINED,
            );
        }
        // SAFETY: a lean record's body is its native's function (`Engine::call_way`).
        let native: crate::function::NativeFn = unsafe {
            std::mem::transmute::<*const (), crate::function::NativeFn>(record.body.cast())
        };
        let held = few_arguments(&self.stack[args_base..args_base + argc]);
        self.run_native(
            native,
            record.entry,
            function,
            this,
            &held[..argc],
            Value::UNDEFINED,
        )
    }

    /// A native called from compiled code, its arguments read where the caller left them.
    ///
    /// `None` where the callee is not a native.
    pub(crate) fn call_native_from(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> Option<JsResult> {
        let (function, state) = self.function_state_of(callee)?;
        self.call_native_in(function, state, this, args)
    }

    /// The function object a callee is, and its state.
    #[inline(always)]
    pub(super) fn function_state_of(
        &self,
        callee: Value,
    ) -> Option<(ObjectId, crate::function::FunctionId)> {
        if !callee.is_object() {
            return None;
        }
        let function = ObjectId::from_raw(callee.as_handle());
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return None;
        };
        Some((function, state))
    }

    /// Compiled code's generic call without the engine's general call.
    ///
    /// A native run straight ([`Engine::call_native_from`]) or a bound function taken apart
    /// ([`Engine::call_bound_from`]).
    #[inline]
    pub(crate) fn call_leaf_from(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> Option<JsResult> {
        let (function, state) = self.function_state_of(callee)?;
        match self.functions.get(state).kind {
            FunctionKind::Native { .. } => self.call_native_in(function, state, this, args),
            FunctionKind::Bound { .. } => self.call_bound_from(callee, args),
            FunctionKind::Js { .. } => None,
        }
    }

    #[inline(always)]
    pub(super) fn call_native_in(
        &mut self,
        function: ObjectId,
        state: crate::function::FunctionId,
        this: Value,
        args: &[Value],
    ) -> Option<JsResult> {
        let held = self.functions.get(state);
        let FunctionKind::Native { call, host, .. } = held.kind else {
            return None;
        };
        // A class's supplied constructor is a native, and a call of it without `new` is the
        // `TypeError` the general call throws, not a run of it.
        if held.constructor.is_class() {
            return None;
        }
        let realm = held.realm;
        if held
            .arithmetic
            .is_some_and(|held| held.kind == crate::function::Arithmetic::NUMBER)
        {
            return None;
        }
        // A fast path here as well, a site compiled code could not write the path into, one that
        // has seen more than this callee, still reaches it without the closure.
        if let Some(slot) = host
            && let Some(answer) = self.fast_host_at(slot, function, this, args)
        {
            return Some(Ok(answer));
        }
        // The caller's words as they are, compiled code's outgoing area stays where it is for the
        // length of the call, and nothing a native does can write into it.
        Some(self.run_native(call, realm, function, this, args, Value::UNDEFINED))
    }

    /// A bound function called from compiled code, taken apart where it stands.
    ///
    /// Its target, `this` and bound arguments, through every level of binding.
    pub(crate) fn call_bound_from(&mut self, callee: Value, args: &[Value]) -> Option<JsResult> {
        let (mut callee, mut this, mut front): (Value, Value, Option<Args>) =
            (callee, Value::UNDEFINED, None);
        for depth in 0..8 {
            let Some((target, bound_this, bound)) = self.bound_parts(callee) else {
                // Nothing was unwrapped when the callee is the one the caller passed.
                if depth == 0 {
                    return None;
                }
                let args = match &mut front {
                    Some(front) => {
                        front.extend_from_slice(args);
                        &**front
                    }
                    None => args,
                };
                return Some(match self.call_native_from(callee, this, args) {
                    Some(result) => result,
                    None => self.call(callee, this, args),
                });
            };
            if let Some(bound) = bound {
                front = Some(match front.take() {
                    Some(outer) => bound.into_iter().chain(outer).collect(),
                    None => bound,
                });
            }
            (callee, this) = (Value::object(target.raw()), bound_this);
        }
        None
    }

    /// What a bound function is bound to, its target, `this` and arguments.
    #[inline]
    pub(super) fn bound_parts(&self, callee: Value) -> Option<(ObjectId, Value, Option<Args>)> {
        if !callee.is_object() {
            return None;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(callee.as_handle()))
            .data()
        else {
            return None;
        };
        let FunctionKind::Bound { target, this, args } = &self.functions.get(state).kind else {
            return None;
        };
        Some((
            *target,
            *this,
            (!args.is_empty()).then(|| args.iter().copied().collect()),
        ))
    }

    /// The native itself, inside its realm, its roots released when it returns.
    #[inline]
    pub(crate) fn run_native(
        &mut self,
        native: crate::function::NativeFn,
        native_realm: u32,
        function: ObjectId,
        this: Value,
        args: &[Value],
        new_target: Value,
    ) -> JsResult {
        // Asked before the native is marked running, which would make every caller one.
        let incumbent = self.incumbent_for_native();
        let saved = std::mem::replace(&mut self.native_new_target, new_target);
        let running = std::mem::replace(&mut self.running_native, function);
        let receiver = std::mem::replace(&mut self.native_this, this);
        // The realm of the code that made the call, compiled code pushes no frame to say so, for a
        // host asking whose script is incumbent (`Engine::incumbent_realm`).
        let caller = std::mem::replace(&mut self.native_caller_realm, incumbent);
        let held = self.enter_realm(native_realm);
        // Where a native's roots end, released on every way out.
        let rooted = self.roots.len();
        let result = native(self, this, args);
        self.roots.truncate(rooted);
        self.enter_realm(held);
        self.native_new_target = saved;
        self.running_native = running;
        self.native_this = receiver;
        self.native_caller_realm = caller;
        self.stopped_or(result)
    }

    /// A native's result, or the termination where the native stopped the engine.
    ///
    /// Its caller must not run on to the next safepoint, which may be past a `finally` or another
    /// native with effects.
    ///
    /// A termination or a callback the host asked for while the native ran makes the next step
    /// look. The polls come every few thousand steps, and a loop around a long native would make
    /// as many calls before one.
    #[inline(always)]
    fn stopped_or(&mut self, result: JsResult) -> JsResult {
        if self.terminating {
            return Err(Value::UNDEFINED);
        }
        if let Some(interrupt) = &self.interrupt
            && interrupt.wants_more_than_a_sample()
        {
            self.look_at_next_step();
        }
        result
    }

    /// Makes the next back edge and the next built-in's step poll.
    #[cold]
    #[inline(never)]
    fn look_at_next_step(&mut self) {
        self.check_at = self.steps;
        self.native_check_at = self.steps;
    }

    /// The realm whose script calls a native about to run, past forwarding built-ins.
    ///
    /// Built-ins written in JavaScript (`twins.js`) have frames and count as script.
    #[inline(always)]
    pub(super) fn incumbent_for_native(&mut self) -> u32 {
        if self.running_native.is_some() {
            return self.native_caller_realm;
        }
        self.forwarded_incumbent.take().unwrap_or(self.realm_index)
    }

    /// [`Engine::run_native`] around any body, the native's function, receiver and realm set.
    ///
    /// Its roots are let go of when it is done.
    #[inline(always)]
    pub(crate) fn run_native_with(
        &mut self,
        native_realm: u32,
        function: ObjectId,
        this: Value,
        new_target: Value,
        body: impl FnOnce(&mut Self) -> JsResult,
    ) -> JsResult {
        // Asked before the native is marked running, which would make every caller one.
        let incumbent = self.incumbent_for_native();
        let saved = std::mem::replace(&mut self.native_new_target, new_target);
        let running = std::mem::replace(&mut self.running_native, function);
        let receiver = std::mem::replace(&mut self.native_this, this);
        // The realm of the code that made the call, compiled code pushes no frame to say so, for a
        // host asking whose script is incumbent (`Engine::incumbent_realm`).
        let caller = std::mem::replace(&mut self.native_caller_realm, incumbent);
        let held = self.enter_realm(native_realm);
        // Where a native's roots end, released on every way out.
        let rooted = self.roots.len();
        let result = body(self);
        self.roots.truncate(rooted);
        self.enter_realm(held);
        self.native_new_target = saved;
        self.running_native = running;
        self.native_this = receiver;
        self.native_caller_realm = caller;
        self.stopped_or(result)
    }

    /// Pushes a frame that is already built, and remembers the scope it is in.
    ///
    /// The generator machinery and the second tier both build a `Frame` themselves. They push it
    /// here rather than onto the vector, so that [`Engine::scope_now`] cannot fall behind.
    pub(crate) fn enter_frame(&mut self, frame: Frame) {
        self.scope_now = frame.scope;
        self.frames.push(frame);
    }

    /// Pops the running frame and remembers the scope the one beneath it is in.
    pub(crate) fn drop_frame(&mut self) -> Option<Frame> {
        let gone = self.frames.pop();
        self.scope_now = self
            .frames
            .last()
            .map_or(ScopeId::NONE, |frame| frame.scope);
        gone
    }

    /// Cuts the frame stack back, as an unwind does, and remembers the scope there.
    pub(crate) fn cut_frames(&mut self, to: usize) {
        self.frames.truncate(to);
        self.scope_now = self
            .frames
            .last()
            .map_or(ScopeId::NONE, |frame| frame.scope);
    }

    /// Puts the running frame in a different scope, what `PushScope` and `PopScope` do.
    pub(crate) fn set_scope(&mut self, scope: ScopeId) {
        self.scope_now = scope;
        if let Some(frame) = self.frames.last_mut() {
            frame.scope = scope;
        }
    }

    /// Opens a frame and lays out its slots.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a field of the frame it opens, in a register on every call"
    )]
    #[expect(
        clippy::needless_range_loop,
        reason = "over a slice the loop becomes a call to `memset_pattern16`, the wrong shape for a handful of slots"
    )]
    pub(crate) fn push_frame(
        &mut self,
        code: CodeId,
        this: Value,
        function: ObjectId,
        scope: ScopeId,
        new_target: Value,
        args_base: usize,
        argc: usize,
        realm: u32,
    ) {
        let id = code;
        let (locals, param_count, max_stack, start, unfed) = {
            let code = self.codes.get(code);
            code.invoked.set(code.invoked.get().saturating_add(1));
            #[cfg(feature = "interp-states")]
            crate::jit::states::called(code);
            code.age.set(0);
            let unfed = !code.caches.is_made() && code.invoked.get() >= self.feed_at(code);
            (
                code.locals,
                code.param_count,
                code.max_stack,
                code.entry,
                unfed,
            )
        };
        if unfed {
            self.feed(id);
        }
        let base = self.stack_top;
        self.reserve(locals as usize + max_stack as usize + 8);
        // The parameters are copied in two plain loops, extra arguments left in place.
        let locals = locals as usize;
        let copied = (param_count as usize).min(argc).min(locals);
        // Eight slots or fewer in two fixed runs of four, which unroll to stores.
        if locals <= 8 {
            let fill = |engine: &mut Self, slot: usize| {
                let value = if slot < copied {
                    engine.stack[args_base + slot]
                } else {
                    Value::UNDEFINED
                };
                engine.stack[base + slot] = value;
            };
            for slot in 0..4 {
                fill(self, slot);
            }
            if locals > 4 {
                for slot in 4..8 {
                    fill(self, slot);
                }
            }
        } else {
            for slot in 0..copied {
                let value = self.stack[args_base + slot];
                self.stack[base + slot] = value;
            }
            for slot in base + copied..base + locals {
                self.stack[slot] = Value::UNDEFINED;
            }
        }
        self.stack_top = base + locals;
        self.scope_now = scope;
        let frame = Frame {
            code,
            pc: start,
            realm,
            base,
            stack_base: self.stack_top,
            this,
            function,
            scope,
            new_target,
            arguments: Value::EMPTY,
            scope_depth: 0,
            args_base,
            argc: argc as u32,
            generator: ObjectId::NONE,
        };
        // Written in place, as `h_call` does, without `Vec::push`'s growth branch.
        let depth = self.frames.len();
        match self.frames.spare_capacity_mut().first_mut() {
            Some(place) => {
                place.write(frame);
                // SAFETY: the slot at `depth` was just initialized, and it was there to be.
                unsafe { self.frames.set_len(depth + 1) };
            }
            None => self.frames.push(frame),
        }
    }

    /// What a parse's tree or a body's bytecode may grow to, under a host's budget the budget but
    /// never less than [`COMPILE_FLOOR`], zero for no bound.
    pub(crate) fn compile_allowance(&self) -> usize {
        if self.budget_from_host() {
            self.memory_budget().max(COMPILE_FLOOR)
        } else {
            0
        }
    }

    /// Records how far down the machine stack the engine may go from its entry.
    ///
    /// The parser, compiler and interpreter share one floor taken at the outermost entry, armed
    /// before parsing as well.
    pub(crate) fn arm_stack_floor(&mut self) {
        if self.native_depth == 0 {
            // What the last run threw went to the host, which is not carrying it on.
            if self.frames.is_empty() {
                self.forget_thrown();
            }
            let floor = crate::os::stack_floor(rockjumper_syntax::stack_here(), self.stack_budget);
            rockjumper_syntax::set_stack_floor(floor);
            self.stack_floor = floor;
            // A host's budget holds what a parse grows to as well, no tree past it.
            rockjumper_syntax::set_tree_allowance(self.compile_allowance());
        }
    }

    /// Runs until the frame at `entry` returns.
    ///
    /// # Errors
    /// Whatever the code throws and does not catch.
    pub(crate) fn execute(&mut self, entry: usize) -> JsResult {
        // The outermost entry takes the stack floor that every re-entry below shares.
        self.arm_stack_floor();
        // Each re-entry is a Rust frame that stays until this one returns, so what says how many
        // there may be is the stack. The count is the backstop for a host that gave no budget.
        if self.native_depth >= MAX_NATIVE_DEPTH || !self.stack_left() {
            let error = self.stack_overflow();
            self.cut_frames(entry);
            return Err(error);
        }
        // The outermost way in and out, where a CPU profile copies samples (`os::sampler`), the way
        // out asked anew, for a profile begun inside.
        #[cfg(any(unix, windows))]
        let watched =
            self.native_depth == 0 && self.compiled_stack_top == 0 && self.profiler.is_some();
        #[cfg(any(unix, windows))]
        if watched {
            self.profile_entering(rockjumper_syntax::stack_here());
        }
        self.native_depth += 1;
        let held = self.realm_index;
        // The frame is already on, whatever realm it belongs to is the one it starts in.
        let frame_realm = self.frames.last().map_or(held, |frame| frame.realm);
        self.enter_realm(frame_realm);
        #[cfg(any(unix, windows))]
        let out = if watched {
            self.execute_watched(entry)
        } else {
            self.execute_threaded(entry)
        };
        #[cfg(not(any(unix, windows)))]
        let out = self.execute_threaded(entry);
        self.native_depth -= 1;
        #[cfg(any(unix, windows))]
        if self.native_depth == 0 && self.profiler.is_some() {
            self.profile_leaving();
        }
        self.enter_realm(held);
        out
    }

    /// The same for a frame a call from Rust just opened ([`Engine::check_call_entry`]).
    pub(crate) fn execute_entered(&mut self, entry: usize) -> JsResult {
        if self.native_depth >= MAX_NATIVE_DEPTH {
            let error = self.stack_overflow();
            self.cut_frames(entry);
            return Err(error);
        }
        #[cfg(any(unix, windows))]
        let watched =
            self.native_depth == 0 && self.compiled_stack_top == 0 && self.profiler.is_some();
        #[cfg(any(unix, windows))]
        if watched {
            self.profile_entering(rockjumper_syntax::stack_here());
        }
        self.native_depth += 1;
        #[cfg(any(unix, windows))]
        let out = if watched {
            self.execute_watched(entry)
        } else {
            self.execute_threaded(entry)
        };
        #[cfg(not(any(unix, windows)))]
        let out = self.execute_threaded(entry);
        self.native_depth -= 1;
        #[cfg(any(unix, windows))]
        if self.native_depth == 0 && self.profiler.is_some() {
            self.profile_leaving();
        }
        out
    }

    /// The outermost run while a CPU profile copies samples, ending the copy on a panic.
    #[cfg(any(unix, windows))]
    #[cold]
    #[inline(never)]
    pub(super) fn execute_watched(&mut self, entry: usize) -> JsResult {
        let shared = self
            .profiler
            .as_ref()
            .and_then(|profiler| profiler.raw.clone());
        match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.execute_threaded(entry)
        })) {
            Ok(out) => out,
            Err(panic) => {
                if let Some(shared) = shared {
                    shared.leave();
                }
                std::panic::resume_unwind(panic)
            }
        }
    }

    /// The layout a value has, if it is an object at all.
    #[inline]
    pub(crate) fn shape_of(&self, value: Value) -> crate::heap::shape::ShapeId {
        if value.is_object() {
            self.objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
        } else {
            crate::heap::shape::ShapeId::NONE
        }
    }

    /// What a site's learned answer gives for the object in front of it, or `None`.
    ///
    /// One function, so every instruction agrees what a line means. Always inlined into the
    /// dispatch.
    #[inline(always)]
    pub(crate) fn cached_read(
        &self,
        entry: Cache,
        object: &crate::heap::object::Object,
    ) -> Option<Value> {
        if entry.shape == object.shape {
            // The object's own. A shape *is* the layout, so a matching shape is a matching slot.
            if entry.holder.is_none() {
                return Some(object.slot(entry.slot));
            }
            // Inherited, covered by the shape for the receiver and the counter above it.
            if entry.generation == self.protos {
                return Some(self.objects.get(entry.holder).slot(entry.slot));
            }
            return None;
        }
        self.cached_length(entry.learned, object).map(Value::from)
    }

    /// The count a site learned to expect, an array's or a boxed string's `length`.
    ///
    /// A tag check, the object's own tag checked since one site may see both.
    #[inline]
    pub(super) fn cached_length(
        &self,
        learned: Learned,
        object: &crate::heap::object::Object,
    ) -> Option<u32> {
        match (learned, object.data()) {
            (Learned::ArrayLength | Learned::Length, ObjectData::Array { length }) => Some(*length),
            (Learned::StringLength | Learned::Length, ObjectData::Primitive(value))
                if value.is_string() =>
            {
                Some(self.strings.len_of(StringId::from_raw(value.as_handle())))
            }
            _ => None,
        }
    }

    /// Reads a name that lives on the global object, or in the realm's lexical record.
    ///
    /// # Errors
    /// A `ReferenceError` for a name that is nowhere or read before its declaration, `undefined`
    /// instead where `or_undefined`, and whatever a getter on the global object throws.
    pub(crate) fn read_global(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        or_undefined: bool,
    ) -> JsResult {
        let global = self.realm.global;
        // A contextified realm's global is a proxy, so no layout is learned from it.
        let exotic = self.realm.exotic_global;
        if !exotic {
            let entry = code.caches.line(index as usize);
            if let Some(value) = self.cached_read(entry, self.objects.get(global)) {
                return Ok(value);
            }
            // A global getter, as a window's `document`, called where the line found it.
            let object = self.objects.get(global);
            let getter = match entry.learned {
                Learned::OwnAccessor if entry.next == object.shape => Some(object.slot(entry.slot)),
                Learned::Getter
                    if entry.next == object.shape && entry.generation == self.protos =>
                {
                    Some(self.objects.get(entry.holder).slot(entry.slot))
                }
                _ => None,
            };
            if let Some(getter) = getter.filter(|getter| getter.is_object()) {
                let receiver = Value::object(global.raw());
                if let Some(value) =
                    self.fast_host_run(ObjectId::from_raw(getter.as_handle()), receiver, &[])
                {
                    return Ok(value);
                }
                return self.call(getter, receiver, &[]);
            }
        }
        let key = self.site_key(code, index);
        if let Some(value) = self.global_lexical(key)? {
            // Taught to the line, for the handler to read where it is the next time
            // ([`Learned::Lexical`]), the binding is the realm's for good.
            if let Some((scope, slot)) = self.global_lexical_slot(key) {
                let entry = code.caches.line(index as usize);
                code.caches.set(
                    index as usize,
                    Cache {
                        key,
                        shape: crate::heap::shape::ShapeId::NONE,
                        generation: scope.raw(),
                        slot,
                        learned: Learned::Lexical,
                        ..entry
                    },
                );
            }
            return Ok(value);
        }
        let Some(value) = self.global_name(key)? else {
            if or_undefined {
                return Ok(Value::UNDEFINED);
            }
            let text = self.key_text(key);
            let error = self.error_from(NativeError::Reference, Message::NotDefined, &[&text]);
            return Err(error);
        };
        // A getter may have declared a lexical while answering this object binding.
        // Keep its answer, but do not teach the next read to bypass that new binding.
        if !exotic && self.global_lexical_slot(key).is_none() {
            self.learn_site(code, index, Value::object(global.raw()), key);
        }
        Ok(value)
    }

    /// Writes a name that lives on the global object, or in the realm's lexical record.
    ///
    /// # Errors
    /// A `ReferenceError` for a name strict code never declared, a `TypeError` for a refused write,
    /// and whatever a setter on the global object throws.
    pub(crate) fn store_global(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        value: Value,
    ) -> JsResult<()> {
        let global = self.realm.global;
        // As `read_global`, writing into a slot of the proxy's target would put the value somewhere
        // the sandbox never sees, which is the opposite of what a live context is.
        let entry = code.caches.line(index as usize);
        if !self.realm.exotic_global
            && entry.shape == self.objects.get(global).shape
            && self.line_stores(entry, value)
        {
            self.objects.get_mut(global).set_slot(entry.slot, value);
            return Ok(());
        }
        // A constant slot written its own value again needs nothing written or learned.
        if !self.realm.exotic_global
            && entry.learned == Learned::Slot
            && entry.shape == self.objects.get(global).shape
            && self.objects.get(global).slot(entry.slot).bits() == value.bits()
            && self
                .watches
                .with(|watches| watches.constant(global.raw(), entry.slot))
            && self
                .shapes
                .lookup(entry.shape, entry.key)
                .is_some_and(|at| {
                    at.slot == entry.slot
                        && at.attributes.is_direct_data()
                        && at.attributes.is_writable()
                })
        {
            return Ok(());
        }
        let name = self.constant_string(code, index);
        let key = self.site_key(code, index);
        // Another script's top-level `let` or `const` is a realm binding, asked first.
        if let Some((scope, slot)) = self.global_lexical_slot(key) {
            let held = self.scopes.get(scope).value_at(slot);
            if held.is_empty() {
                let text = self.strings.to_rust_string(name);
                let error = self.error_from(
                    NativeError::Reference,
                    Message::AccessedUninitializedVariable,
                    &[&text],
                );
                return Err(error);
            }
            if let PropertyKey::Name(id) = key
                && self.scopes.get(scope).info().immutability(id).is_some()
            {
                return self.throw_type_error(Message::ConstAssign, &[]);
            }
            self.scopes.get_mut(scope).set_at(slot, value);
            // As `read_global` teaches a read, a `let` is written where it is from now on.
            code.caches.set(
                index as usize,
                Cache {
                    key,
                    shape: crate::heap::shape::ShapeId::NONE,
                    generation: scope.raw(),
                    slot,
                    learned: Learned::Lexical,
                    ..entry
                },
            );
            return Ok(());
        }
        // Strict mode has no implicit globals, assigning to a name nothing declared is a
        // `ReferenceError`, and it is that rule, not the typo, that the mode exists for.
        if code.flags.contains(CodeFlags::STRICT) && !self.has_property(global, key)? {
            let text = self.strings.to_rust_string(name);
            let error = self.error_from(NativeError::Reference, Message::NotDefined, &[&text]);
            return Err(error);
        }
        let ok = self.set(global, key, value)?;
        if !self.realm.exotic_global && self.global_lexical_slot(key).is_none() {
            self.learn_site(code, index, Value::object(global.raw()), key);
        }
        if !ok && code.flags.contains(CodeFlags::STRICT) {
            return self.refuse_name_assign(global, key);
        }
        Ok(())
    }

    /// `...rest` in an array destructuring, every value the iterator has left, nothing where it
    /// had finished.
    ///
    /// The caller records the iterator done first, as every way out leaves it, a throw too.
    ///
    /// # Errors
    /// Whatever the iterator's `next` throws, a `TypeError` for a result that is no object, or the
    /// budget's stop.
    pub(crate) fn iterator_rest(
        &mut self,
        iterator: Value,
        next: Value,
        done: bool,
    ) -> JsResult<Value> {
        let mut values = Vec::new();
        if done {
            return Ok(Value::object(self.new_array(values).raw()));
        }
        // As `IteratorNext`, an intact array iterator is walked without building a result object
        // per element.
        if let Some(held) = self.intrinsic_array_iterator(iterator, next) {
            loop {
                let rooted = self.roots.len();
                let outcome = crate::builtins::array::array_iterator_step(self, held);
                self.roots.truncate(rooted);
                match outcome? {
                    Some(value) => values.push(value),
                    None => break,
                }
                self.count_step()?;
            }
            return Ok(Value::object(self.new_array(values).raw()));
        }
        // Each `next` is a call that may collect, so what was gathered is rooted until the array
        // holds it, and the walk is counted and held to the budget, as an iterator may never end.
        let array = self.in_root_scope(|engine| {
            loop {
                engine
                    .count_step()
                    .and_then(|()| engine.gathered(values.len()))?;
                let result = engine.call(next, iterator, &[])?;
                if !result.is_object() {
                    let shown = engine.describe(result);
                    return engine.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
                }
                let object = ObjectId::from_raw(result.as_handle());
                let done_key = engine.realm.keys.done;
                let done = engine.get(object, done_key)?;
                if engine.to_boolean(done) {
                    break;
                }
                let value_key = engine.realm.keys.value;
                let value = engine.get(object, value_key)?;
                engine.push_rooted(&mut values, value);
            }
            Ok(engine.new_array(values))
        })?;
        Ok(Value::object(array.raw()))
    }

    /// `obj.name` with the object on top of the stack, replaced by what it holds.
    ///
    /// # Errors
    /// Whatever a getter or a proxy trap throws, and a `TypeError` for a nullish object.
    /// The array iterator a pair of stack values names, when walking it cannot be observed.
    ///
    /// Two conditions, and they are the whole of it, the `next` the loop is holding is still the
    /// function the realm made, and what it will be called on is an object. Everything else, the
    /// three slots, the target, the element and its getters, `array_iterator_step` checks for
    /// itself, exactly as the built-in does, and an object that is not an array iterator gets the
    /// same `TypeError` from the same place.
    ///
    /// `next` is compared by identity, so replacing `%ArrayIteratorPrototype%.next`, or handing a
    /// loop an iterator of another realm, takes the ordinary path. So does, under a watch for side
    /// effects, an iterator the watched evaluation did not make, stepping it changes it, and its
    /// `next` asks first ([`Effects::Receiver`]). The same for the string's, the
    /// generator's and a collection's below.
    ///
    /// [`Effects::Receiver`]: crate::function::Effects::Receiver
    pub(crate) fn intrinsic_array_iterator(
        &self,
        iterator: Value,
        next: Value,
    ) -> Option<ObjectId> {
        if self.effects.is_some() && !self.temporary(iterator) {
            return None;
        }
        let intrinsic = self.realm.array_iterator_next;
        if intrinsic.is_none() || !next.is_object() || next.as_handle() != intrinsic.raw() {
            return None;
        }
        iterator
            .is_object()
            .then(|| ObjectId::from_raw(iterator.as_handle()))
    }

    /// The string iterator a pair of stack values names, where its `next` is the realm's.
    pub(crate) fn intrinsic_string_iterator(
        &self,
        iterator: Value,
        next: Value,
    ) -> Option<ObjectId> {
        if self.effects.is_some() && !self.temporary(iterator) {
            return None;
        }
        let intrinsic = self.realm.string_iterator_next;
        if intrinsic.is_none() || !next.is_object() || next.as_handle() != intrinsic.raw() {
            return None;
        }
        iterator
            .is_object()
            .then(|| ObjectId::from_raw(iterator.as_handle()))
    }

    /// The generator behind an iterator whose `next` is still `%GeneratorPrototype%.next`.
    ///
    /// So a `for…of` resumes it without building the `{value, done}` wrapper.
    pub(crate) fn intrinsic_generator(&self, iterator: Value, next: Value) -> Option<ObjectId> {
        if self.effects.is_some() && !self.temporary(iterator) {
            return None;
        }
        let intrinsic = self.realm.generator_next;
        if intrinsic.is_none() || !next.is_object() || next.as_handle() != intrinsic.raw() {
            return None;
        }
        // It has to be a generator, and not merely something with that `next` on its chain, the
        // built-in throws for anything else, and this must throw where it throws.
        let object = iterator
            .is_object()
            .then(|| ObjectId::from_raw(iterator.as_handle()))?;
        self.generator(object)
            .filter(|(flags, _)| !flags.has(crate::generator::Flags::ASYNC))
            .map(|_| object)
    }

    /// `GetIterator` at a site ([`Instr::GetIterator`]), both names read through lines.
    ///
    /// # Errors
    /// As [`Engine::open_iterator`], and whatever a getter on either name throws.
    pub(crate) fn open_iterator_at(&mut self, code: &Rc<Code>, line: u32) -> JsResult<()> {
        let iterable = self.peek(0);
        self.push(iterable);
        self.read_property(code, line)?;
        let (iterable, method) = (self.peek(1), self.peek(0));
        let iterator = self.iterator_from(iterable, method)?;
        self.pop();
        let top = self.stack_top;
        self.stack[top - 1] = iterator;
        self.push(iterator);
        self.read_property(code, line + 1)
    }

    /// `GetAsyncIterator` at a site, as [`Engine::open_iterator_at`] opens one.
    ///
    /// [`Instr::GetAsyncIterator`].
    ///
    /// # Errors
    /// As [`Engine::open_async_iterator`], and whatever a getter on either name throws.
    pub(crate) fn open_async_iterator_at(&mut self, code: &Rc<Code>, line: u32) -> JsResult<()> {
        let iterable = self.peek(0);
        self.push(iterable);
        self.read_property(code, line)?;
        let (iterable, method) = (self.peek(1), self.peek(0));
        let (iterator, next) = self.async_iterator_from(iterable, method)?;
        self.pop();
        let top = self.stack_top;
        self.stack[top - 1] = iterator;
        if let Some(next) = next {
            self.push(next);
            Ok(())
        } else {
            self.push(iterator);
            self.read_property(code, line + 1)
        }
    }

    pub(crate) fn read_property(&mut self, code: &Rc<Code>, index: u32) -> JsResult<()> {
        match self.find_property(code, index)? {
            Found::Value => {}
            Found::Getter { getter, receiver } => {
                let value = self.call(getter, receiver, &[])?;
                self.push(value);
            }
            Found::Trap {
                proxy,
                key,
                receiver,
            } => {
                let value = self.proxy_get(proxy, key, receiver)?;
                self.push(value);
            }
        }
        Ok(())
    }

    /// `object.#name` through the site's line, pushed, the line learning the layout it found.
    ///
    /// The public read's fast path first, a layout being its keys, private ones included.
    fn read_private(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        object: Value,
        name: Value,
    ) -> JsResult<()> {
        if object.is_object() {
            let entry = code.caches.line(index as usize);
            let held = self.objects.get(ObjectId::from_raw(object.as_handle()));
            if entry.learned == Learned::Slot
                && entry.holder.is_none()
                && entry.shape == held.shape
                && entry.key == Self::private_key(name)
            {
                let value = held.slot(entry.slot);
                self.push(value);
                return Ok(());
            }
        }
        let value = self.get_private(object, name)?;
        if object.is_object() {
            let key = Self::private_key(name);
            self.learn_site(code, index, object, key);
        }
        self.push(value);
        Ok(())
    }

    /// A read that ends its instruction, a found getter called in the dispatch chain.
    pub(super) fn read_property_last(&mut self, code: &Rc<Code>, index: u32) -> JsResult<Step> {
        Ok(match self.find_property(code, index)? {
            Found::Value => Step::Next,
            Found::Getter { getter, receiver } => {
                let at = self.stack_top;
                self.push(getter);
                self.push(receiver);
                self.enter(at + 2, 0, Value::UNDEFINED)
            }
            Found::Trap {
                proxy,
                key,
                receiver,
            } => self.call_get_trap(proxy, key, receiver, Value::EMPTY)?,
        })
    }

    /// A method read that ends its instruction, a proxy trap called in the chain.
    pub(super) fn read_method_last(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        receiver: Value,
    ) -> JsResult<Step> {
        match self.find_property(code, index)? {
            Found::Value => {}
            // A getter read for a call is called in the chain with [`Value::KEEP`].
            Found::Getter {
                getter,
                receiver: object,
            } if object.bits() == receiver.bits() => {
                let at = self.stack_top;
                self.push(getter);
                self.push(object);
                return Ok(self.enter(at + 2, 0, Value::KEEP));
            }
            Found::Getter {
                getter,
                receiver: object,
            } => {
                let value = self.call(getter, object, &[])?;
                self.push(value);
            }
            Found::Trap {
                proxy,
                key,
                receiver: object,
            } => return self.call_get_trap(proxy, key, object, receiver),
        }
        self.push(receiver);
        Ok(Step::Next)
    }

    /// The method read a compiled body's `GetGlobalPropForCall` still owed when it handed back
    /// halfway, of the global's value on top of the stack, the receiver put back on top.
    ///
    /// A getter or a trap is called here and not in the dispatch chain, which a hand-back has not
    /// entered yet. A copy of the receiver stays below the read through any call it makes.
    pub(crate) fn finish_method_read(&mut self, code: &Rc<Code>, index: u32) -> JsResult<()> {
        let receiver = self.peek(0);
        self.push(receiver);
        match self.find_property(code, index)? {
            Found::Value => {}
            Found::Getter {
                getter,
                receiver: object,
            } => {
                let value = self.call(getter, object, &[])?;
                self.push(value);
            }
            Found::Trap {
                key,
                receiver: object,
                ..
            } => {
                let value =
                    self.get_property(ObjectId::from_raw(object.as_handle()), key, object)?;
                self.push(value);
            }
        }
        let top = self.stack_top;
        self.stack.swap(top - 2, top - 1);
        Ok(())
    }

    /// A setter called in the dispatch chain, as a getter is, with [`Value::DISCARD`].
    pub(super) fn call_setter(
        &mut self,
        setter: Value,
        receiver: Value,
        value: Value,
        leaves: bool,
    ) -> Step {
        if leaves {
            self.push(value);
        }
        let at = self.stack_top;
        self.push(setter);
        self.push(receiver);
        self.push(value);
        self.enter(at + 2, 1, Value::DISCARD)
    }

    /// A proxy of the running realm, told by the realm's proxy layout alone.
    pub(super) fn proxy_of_realm(&self, value: Value) -> Option<crate::heap::table::Proxy> {
        if !self.proxy_shaped(value) {
            return None;
        }
        self.proxy_of(ObjectId::from_raw(value.as_handle()))
    }

    /// Whether a value has the running realm's proxy layout.
    #[inline]
    pub(super) fn proxy_shaped(&self, value: Value) -> bool {
        value.is_object()
            && self
                .objects
                .get(ObjectId::from_raw(value.as_handle()))
                .shape
                == self.realm.proxy_shape
    }

    /// A proxy's `get` trap called in the dispatch chain, as a getter is.
    pub(super) fn call_get_trap(
        &mut self,
        proxy: crate::heap::table::Proxy,
        key: PropertyKey,
        receiver: Value,
        then: Value,
    ) -> JsResult<Step> {
        // A private symbol is never handed to a trap, and a proxy holds none (`hidden_symbol`).
        if self.hidden_symbol(key) {
            self.push(Value::UNDEFINED);
            if !then.is_empty() {
                self.push(then);
            }
            return Ok(Step::Next);
        }
        // A key converted from an object is held by nothing else, and the lookup may be a program.
        self.root_key(key);
        let Some(trap) = self.trap(proxy, crate::ops::proxy::Trap::Get)? else {
            let value = self.get_property(proxy.target, key, receiver)?;
            self.push(value);
            if !then.is_empty() {
                self.push(then);
            }
            return Ok(Step::Next);
        };
        Ok(self.enter_get_trap(proxy, trap, key, receiver, then))
    }

    /// The call of a `get` trap already found, laid as [`Engine::call_get_trap`] lays it.
    pub(crate) fn enter_get_trap(
        &mut self,
        proxy: crate::heap::table::Proxy,
        trap: Value,
        key: PropertyKey,
        receiver: Value,
        then: Value,
    ) -> Step {
        let target = Value::object(proxy.target.raw());
        let at = self.stack_top;
        self.push(target);
        self.push(Self::word_of_key(key));
        self.push(then);
        self.push(trap);
        self.push(Value::object(proxy.handler.raw()));
        self.push(target);
        // Spelling an index makes a string, what the call needs is on the stack by now.
        let name = self.key_to_string(key);
        self.push(name);
        self.push(receiver);
        self.enter(at + 5, 3, Value::TRAP)
    }

    /// A property read by its site, pushing the value or finding a getter to call.
    pub(super) fn find_property(&mut self, code: &Rc<Code>, index: u32) -> JsResult<Found> {
        let object = self.pop();
        // The fast path, the same layout as last time, so the same slot as last time.
        if object.is_object() {
            let id = ObjectId::from_raw(object.as_handle());
            let entry = code.caches.line(index as usize);
            let held = self.objects.get(id);
            if let Some(value) = self.cached_read(entry, held) {
                #[cfg(feature = "instr-profile")]
                crate::profile::note_found(
                    "line",
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                self.push(value);
                return Ok(Found::Value);
            }
            // An inherited getter whose place the site learned, called without a walk.
            if entry.learned == Learned::Getter
                && entry.next == held.shape
                && entry.generation == self.protos
            {
                let getter = self.objects.get(entry.holder).slot(entry.slot);
                #[cfg(feature = "instr-profile")]
                crate::profile::note_found(
                    "line getter",
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                return Ok(self.found_getter(getter, object));
            }
            // An own getter, read out of the receiver itself, the layout says where it is.
            if entry.learned == Learned::OwnAccessor && entry.next == held.shape {
                let getter = held.slot(entry.slot);
                #[cfg(feature = "instr-profile")]
                crate::profile::note_found(
                    "line own getter",
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                return Ok(self.found_getter(getter, object));
            }
            // Another layout than the site's, so the shared table is asked before the walk.
            let shape = held.shape;
            let key = self.site_key(code, index);
            // A dictionary's own property, which no line or table entry may know.
            if let Some(value) = self.dictionary_get(id, key) {
                self.push(value);
                return Ok(Found::Value);
            }
            // A proxy of this realm answers with its `get` trap, a private name excepted.
            if !matches!(key, PropertyKey::Private(_))
                && let Some(proxy) = self.proxy_of_realm(object)
            {
                self.root(object);
                // What a site learns of a proxy, its trap where it met nothing else first.
                if self.jit.enabled {
                    self.learn_proxy_trap(code, index, proxy, shape);
                }
                #[cfg(feature = "instr-profile")]
                crate::profile::note_found(
                    "proxy trap",
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                return Ok(Found::Trap {
                    proxy,
                    key,
                    receiver: object,
                });
            }
            if let Some((holder, slot)) = self.remembered(shape, key) {
                #[cfg(feature = "instr-profile")]
                crate::profile::note_found(
                    if self.objects.get(id).data().names_in_layout() {
                        "table, ordinary"
                    } else {
                        "table, exotic"
                    },
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                let from = if holder.is_none() { id } else { holder };
                let value = self.objects.get(from).slot(slot);
                self.push(value);
                // The line takes the layout it just saw.
                let held = code.caches.line(index as usize);
                code.relearn(
                    index,
                    Cache {
                        key,
                        slot,
                        holder,
                        generation: self.protos,
                        store: 0,
                        learned: Learned::Slot,
                        ..held.with_shape(shape)
                    },
                );
                return Ok(Found::Value);
            }
            // The same table for a getter each class defines itself.
            if let Some((holder, slot)) = self.remembered_getter(shape, key) {
                #[cfg(feature = "instr-profile")]
                crate::profile::note_found(
                    "table getter",
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                // The line takes the layout too, a site that settles on one is answered by its own
                // line from the next read on, and by the second tier without a shim at all.
                let held = code.caches.line(index as usize);
                code.relearn(
                    index,
                    Cache {
                        key,
                        next: shape,
                        holder,
                        slot,
                        generation: self.protos,
                        store: 0,
                        learned: Learned::Getter,
                        shape: crate::heap::shape::ShapeId::NONE,
                        ..held
                    },
                );
                let getter = self.objects.get(holder).slot(slot);
                return Ok(Found::Getter {
                    getter,
                    receiver: object,
                });
            }
            // An own getter at a site of many layouts, placed by the layout.
            let held = self.objects.get(id);
            if self.layout_holds(id, key)
                && let Some(location) = self.shapes.lookup(shape, key)
                && location.attributes.is_accessor()
                && let getter = held.slot(location.slot)
                && self.is_callable(getter)
            {
                #[cfg(feature = "instr-profile")]
                crate::profile::note_found(
                    "own getter by layout",
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                self.learn_site(code, index, object, key);
                return Ok(Found::Getter {
                    getter,
                    receiver: object,
                });
            }
            #[cfg(feature = "instr-profile")]
            {
                let kind = match *self.objects.get(id).data() {
                    ObjectData::Ordinary { .. } => "walk, ordinary",
                    ObjectData::Function { .. } => "walk, function",
                    ObjectData::Array { .. } => "walk, array",
                    _ => "walk, exotic",
                };
                crate::profile::note_found(
                    kind,
                    self.frames.last().and_then(|frame| {
                        code.instrs
                            .get(frame.pc.saturating_sub(1) as usize)
                            .copied()
                    }),
                );
                // Which names the walks were for, by the kind of object, what a cache would have to
                // hold to answer them.
                let data = format!("{:?}", self.objects.get(id).data());
                let data = data.split(['(', ' ', '{']).next().unwrap_or("");
                crate::profile::note_walk(format!("{data} .{}", self.key_text(key)));
            }
            #[cfg(feature = "instr-profile")]
            crate::profile::note_reason(self.table_state(shape, key));
            let value = self.get_on_value(object, key)?;
            #[cfg(feature = "instr-profile")]
            {
                let reason = if self.exotic_own_property(id, key).is_some() {
                    3
                } else if self
                    .shapes
                    .lookup(self.objects.get(id).shape, key)
                    .is_some()
                {
                    1
                } else if value.is_undefined() {
                    0
                } else {
                    2
                };
                crate::profile::note_reason(reason);
            }
            self.learn_site(code, index, object, key);
            #[cfg(feature = "instr-profile")]
            if self
                .objects
                .try_get(id)
                .is_some_and(|held| held.shape == shape)
                && self.remembered_or_absent(shape, key).is_none()
                && self.remembered_getter(shape, key).is_none()
            {
                crate::profile::note_reason(7);
            }
            self.push(value);
            return Ok(Found::Value);
        }
        let key = self.site_key(code, index);
        #[cfg(feature = "instr-profile")]
        crate::profile::note_found(
            if object.is_string() {
                "primitive, string"
            } else if object.is_number() {
                "primitive, number"
            } else {
                "primitive, other"
            },
            self.frames.last().and_then(|frame| {
                code.instrs
                    .get(frame.pc.saturating_sub(1) as usize)
                    .copied()
            }),
        );
        let value = self.get_on_value(object, key)?;
        self.learn_site(code, index, object, key);
        self.push(value);
        Ok(Found::Value)
    }

    /// Which realm a function object belongs to, or the running one for anything else.
    ///
    /// `GetFunctionRealm`, a bound function's realm is its target's, and a proxy's is that of what
    /// it wraps.
    pub(crate) fn function_realm(&self, function: ObjectId) -> u32 {
        let mut at = function;
        // A chain of proxies and bound functions ends, each one made after what it wraps.
        loop {
            if at.is_none() {
                return self.realm_index;
            }
            if let Some(proxy) = self.proxy_of(at) {
                at = proxy.target;
                continue;
            }
            let ObjectData::Function { state, .. } = *self.objects.get(at).data() else {
                return self.realm_index;
            };
            match self.functions.get(state).kind {
                FunctionKind::Bound { target, .. } => at = target,
                _ => return self.functions.get(state).realm,
            }
        }
    }

    /// `GetFunctionRealm`, a revoked proxy on the way being a `TypeError` naming `operation`.
    ///
    /// # Errors
    /// The `TypeError` of a revoked proxy.
    pub(crate) fn function_realm_or_throw(
        &mut self,
        function: ObjectId,
        operation: &str,
    ) -> JsResult<u32> {
        let mut at = function;
        loop {
            if let Some(proxy) = self.proxy_of(at) {
                if proxy.handler.is_none() {
                    return self.throw_type_error(Message::ProxyRevoked, &[operation]);
                }
                at = proxy.target;
                continue;
            }
            if let ObjectData::Function { state, .. } = *self.objects.get(at).data()
                && let FunctionKind::Bound { target, .. } = self.functions.get(state).kind
            {
                at = target;
                continue;
            }
            return Ok(self.function_realm(at));
        }
    }

    /// Counts one turn of a loop, and says whether the program may keep going.
    ///
    /// `false` means the step limit ran out and the caller should unwind.
    #[inline]
    pub(crate) fn take_turn(&mut self, pc: usize) -> bool {
        // `strings.grown()` is checked here, since text garbage escapes the collector's count.
        if self.steps + 1 < self.check_at
            && !self.gc_pending
            && !self.heap_full
            && !self.strings.grown()
        {
            self.steps += 1;
            return true;
        }
        // A collection needs every live value reachable from a root, which is true here and is
        // why the frame's `pc` is written down first.
        let frame = self.frames.last_mut().expect("a frame is running");
        frame.pc = pc as Pc;
        // A loop the slow path turns feeds its body as `h_turn` does (`bytecode::LazyTable`).
        let code = frame.code;
        self.feed(code);
        // A poll, answered and carried on from, but for an uncatchable termination.
        if self.steps + 1 >= self.check_at && self.steps + 1 < self.max_steps {
            self.steps += 1;
            if self.poll_interrupt() {
                return false;
            }
            self.refresh_budget();
            self.safepoint();
            if self.heap_full && self.heap_still_full() {
                return false;
            }
            // A loop that keeps turning in a body that is not compiled, the new compiler takes the
            // rest of the activation, and says so by stopping the turn with its answer held.
            if self.jit.enabled && self.jit_loop(self.turn_target as Pc) {
                return false;
            }
            return true;
        }
        if self.steps + 1 >= self.max_steps {
            // An agent's budget is a slice, spinning while its starter still listens.
            if self.waits_for_others && !self.cluster_ended() {
                self.steps = 0;
                self.safepoint();
                return true;
            }
            return false;
        }
        self.steps += 1;
        self.safepoint();
        // A collection may have found the heap over budget, so the back edge stops the loop.
        !(self.heap_full && self.heap_still_full())
    }

    /// A catch as a turn of a loop, [`Engine::take_turn`] where no collection may run, the thrown
    /// value held by nothing else. A step counted against a budget, and the host heard, a callback
    /// left for the next safepoint. `false` where the program is to stop.
    fn turn_at_catch(&mut self) -> bool {
        // Without a budget the steps are the compiler's clock for loops, which a catch leaves
        // alone, so only the host is asked, a load.
        if self.max_steps == u64::MAX {
            return !self
                .interrupt
                .as_ref()
                .is_some_and(crate::host::Interrupt::wants_more_than_a_sample)
                || !self.poll_interrupt_in_native();
        }
        if self.steps + 1 < self.check_at {
            self.steps += 1;
            return true;
        }
        if self.steps + 1 >= self.max_steps {
            // An agent's budget is a slice, spinning while its starter still listens.
            if self.waits_for_others && !self.cluster_ended() {
                self.steps = 0;
                return true;
            }
            return false;
        }
        self.steps += 1;
        if self.poll_interrupt_in_native() {
            return false;
        }
        self.refresh_budget();
        true
    }

    /// The error a program that ran too long, or too large, is stopped with.
    pub(crate) fn step_limit_error(&mut self) -> Value {
        // A termination travels as an ordinary error, built without allocating.
        if self.terminating {
            return Value::UNDEFINED;
        }
        if self.heap_full && self.heap_still_full() {
            return self.heap_limit_error();
        }
        self.run_out_of_steps()
    }

    /// Closes a `for await`'s iterator, calling `return` and leaving its answer to await.
    ///
    /// # Errors
    /// Whatever `return` throws, unless quiet, where an error of its own is leaving.
    pub(super) fn async_close_begin(&mut self, quiet: bool, skip: Pc) -> JsResult<Step> {
        let done = self.pop();
        self.pop();
        let iterator = self.pop();
        // Off the stack, and everything below runs a program.
        self.root(iterator);
        if self.to_boolean(done) {
            return Ok(Step::Jump(skip));
        }
        let key = self.realm.keys.return_key;
        let method = match self.get_on_value(iterator, key) {
            Ok(method) => method,
            Err(error) if quiet => {
                let _ = error;
                return Ok(Step::Jump(skip));
            }
            Err(error) => return Err(error),
        };
        if method.is_undefined() || method.is_null() {
            return Ok(Step::Jump(skip));
        }
        if !self.is_callable(method) {
            if quiet {
                return Ok(Step::Jump(skip));
            }
            // Called, by nobody it can name.
            let site = self.default_call_site(method);
            return self.throw_type_error(Message::CalledNonCallable, &[&site]);
        }
        match self.call(method, iterator, &[]) {
            Ok(result) => self.push(result),
            Err(error) if quiet => {
                let _ = error;
                return Ok(Step::Jump(skip));
            }
            Err(error) => return Err(error),
        }
        Ok(Step::Next)
    }

    /// What a derived constructor's `return` amounts to.
    ///
    /// A returned object wins, `undefined` gives what `super()` bound.
    ///
    /// # Errors
    /// A `TypeError` for a returned primitive, and a `ReferenceError` for a `super()` that never
    /// ran.
    #[inline(never)]
    pub(super) fn derived_return(&mut self, frame: &Frame, value: Value) -> JsResult {
        if value.is_object() {
            return Ok(value);
        }
        self.stack_top = frame.args_base.saturating_sub(2);
        if !value.is_undefined() {
            return self.throw_type_error(Message::DerivedConstructorReturnedNonObject, &[]);
        }
        let this = self.derived_this(frame);
        if this.is_empty() {
            return self.throw_reference_error(Message::SuperNotCalled, &[]);
        }
        Ok(this)
    }

    /// A derived constructor's own `this` as its frame ends, from its frame or scope.
    pub(super) fn derived_this(&mut self, frame: &Frame) -> Value {
        if !frame.this.is_empty() || frame.scope_depth == 0 {
            return frame.this;
        }
        let mut scope = frame.scope;
        for _ in 1..frame.scope_depth {
            scope = self.scopes.get(scope).parent;
        }
        let name = self.atom_string(rockjumper_syntax::Atom::THIS);
        match self.scopes.get(scope).index_of(name) {
            Some(slot) => self.scopes.get(scope).values[slot as usize],
            None => frame.this,
        }
    }

    /// Where an error lands, the handler's frame, entered, with its code to carry on in.
    ///
    /// `None` means it left the entry frame. Out of line, since no working path takes it.
    ///
    /// # Errors
    /// Whatever unwinding itself throws, a `finally` that threw of its own.
    #[inline(never)]
    pub(super) fn land(
        &mut self,
        entry: usize,
        error: Value,
        pc: &mut usize,
    ) -> JsResult<Option<(Rc<Code>, usize)>> {
        let Some(landed) = self.unwind(entry, error, pc)? else {
            return Ok(None);
        };
        let frame = self.frames.last().expect("a frame is running");
        let base = frame.base;
        let realm = frame.realm;
        self.enter_realm(realm);
        Ok(Some((landed, base)))
    }

    /// Lands an error thrown in compiled code in the deopt's frame at `entry`.
    ///
    /// `true` where a handler of that frame takes it and the frame carries on there.
    ///
    /// # Errors
    /// Whatever unwinding itself throws.
    pub(crate) fn land_in(&mut self, entry: usize, error: Value, pc: &mut usize) -> JsResult<bool> {
        Ok(self.land(entry, error, pc)?.is_some())
    }

    /// Whether the frame at `depth` has a handler covering its instruction.
    pub(crate) fn catches_at(&self, depth: usize) -> bool {
        let frame = &self.frames[depth];
        !self.terminating
            && self
                .codes
                .get(frame.code)
                .handler_at(frame.pc.saturating_sub(1))
                .is_some()
    }

    /// Looks for a handler for `error`, unwinding frames until one is found.
    ///
    /// Hands back the code the handler is in, or `None` when the error left the entry frame.
    pub(super) fn unwind(
        &mut self,
        entry: usize,
        error: Value,
        pc: &mut usize,
    ) -> JsResult<Option<Rc<Code>>> {
        // A terminating engine has no handlers, so no program can catch its own termination.
        let mut terminating = self.terminating;
        // A catch turns a program round as a back edge does. One that calls again from its catch,
        // a stack overflow at each leaf, makes work without a loop, and is heard here.
        if !terminating && !self.turn_at_catch() {
            if !self.terminating {
                self.run_out_of_steps();
            }
            terminating = true;
        }
        // Before the search, since pause on uncaught exceptions asks exactly that.
        if self.debug.is_some() {
            self.debug_thrown(error);
        }
        loop {
            // The entry frame gone, the error is its caller's to catch.
            if self.frames.len() <= entry {
                return Ok(None);
            }
            let Some(frame) = self.frames.last() else {
                return Ok(None);
            };
            let frame_code = Rc::clone(self.codes.get(frame.code));
            let at = frame.pc.saturating_sub(1);
            let base = frame.base;
            let stack_base = frame.stack_base;

            let handler = (!terminating)
                .then(|| frame_code.handler_at(at).copied())
                .flatten();

            if let Some(handler) = handler {
                frame_code.caught.set(true);
                // A `catch` takes the exception, a `finally` or a reporting `catch` carries it on.
                if self.debug.is_some()
                    && !handler.rethrows()
                    && !self.reports_uncaught(self.frame().function)
                {
                    self.forget_thrown();
                }
                self.stack_top = stack_base + handler.stack_depth as usize;
                // Leaving a block by throwing still closes every scope the guarded region opened.
                while self.frame().scope_depth > handler.scope_depth {
                    let parent = self.scopes.get(self.frame().scope).parent;
                    self.set_scope(parent);
                    self.frame_mut().scope_depth -= 1;
                }
                let _ = base;
                self.push(error);
                *pc = handler.catch as usize;
                self.frames.last_mut().expect("a frame is running").pc = handler.catch;
                return Ok(Some(frame_code));
            }

            if self.frames.len() <= entry {
                return Ok(None);
            }
            let frame = self.drop_frame().expect("checked above");
            self.stack_top = frame.args_base.saturating_sub(2);
            if self.frames.len() == entry {
                return Ok(None);
            }
        }
    }

    /// Sets a call going.
    ///
    /// `Ok(None)` means a JavaScript frame was pushed and the loop should carry on in it.
    /// `Ok(Some(value))` means a native function has already produced the answer.
    pub(super) fn begin_call(
        &mut self,
        args_base: usize,
        mut argc: usize,
        new_target: Value,
    ) -> JsResult<Option<Value>> {
        // `f.call(x, …)` is unwrapped into the plain call it stands for, bounded.
        while new_target.is_undefined() && argc > 0 {
            let callee = self.stack[args_base - 2];
            if !callee.is_object()
                || ObjectId::from_raw(callee.as_handle()) != self.realm.function_call
            {
                break;
            }
            let target = self.stack[args_base - 1];
            if !self.is_callable(target) {
                return Err(self.target_non_function("Function.prototype.call", target));
            }
            self.stack[args_base - 2] = self.stack[args_base - 1];
            self.stack[args_base - 1] = self.stack[args_base];
            for at in 0..argc - 1 {
                self.stack[args_base + at] = self.stack[args_base + at + 1];
            }
            argc -= 1;
            self.stack_top -= 1;
        }
        // `f.call()` with nothing at all, the receiver is `undefined` and there are no arguments.
        if new_target.is_undefined()
            && argc == 0
            && self.stack[args_base - 2].is_object()
            && ObjectId::from_raw(self.stack[args_base - 2].as_handle()) == self.realm.function_call
        {
            let target = self.stack[args_base - 1];
            if !self.is_callable(target) {
                return Err(self.target_non_function("Function.prototype.call", target));
            }
            self.stack[args_base - 2] = self.stack[args_base - 1];
            self.stack[args_base - 1] = Value::UNDEFINED;
        }
        let callee = self.stack[args_base - 2];
        // One look at the object for what a callee is.
        let function = if callee.is_object() {
            ObjectId::from_raw(callee.as_handle())
        } else {
            let error = self.called_non_callable(callee);
            return Err(error);
        };
        let ObjectData::Function {
            state,
            scope: state_scope,
            ..
        } = *self.objects.get(function).data()
        else {
            // A proxy over a function is the only other thing that may be called, and it is rare
            // enough to be worth nothing on the path that is not it.
            if let Some(proxy) = self.proxy_of(function)
                && proxy.callable
            {
                let this = self.stack[args_base - 1];
                let args: Vec<Value> = self.stack[args_base..args_base + argc].to_vec();
                let value = if new_target.is_undefined() {
                    self.proxy_call(proxy, this, &args)?
                } else {
                    self.proxy_construct(proxy, &args, new_target)?
                };
                return Ok(Some(value));
            }
            let error = self.called_non_callable(callee);
            return Err(error);
        };
        // An arithmetic native whose argument is a number is computed in place.
        // What the site called, noted only for a compiler, as the chain notes it. Without one the
        // chain's own `apply` calls the target here and would name it where compiled code names
        // `apply`.
        if self.jit.enabled
            && let Some(frame) = self.frames.last()
        {
            // The frame's pc is already past the call instruction, which is one long.
            let here = frame.pc.saturating_sub(1);
            let code = self.codes.get(frame.code);
            if code
                .instrs
                .get(here as usize)
                .is_some_and(|&instr| Code::is_call(instr))
                && code.note_call(here, function.raw())
            {
                self.callees_noted(frame.code);
            }
        }
        let held_state = self.functions.get(state);
        let state_arithmetic = held_state.arithmetic;
        let state_constructor = held_state.constructor;
        let state_realm = held_state.realm;
        let state_this_mode = held_state.this_mode;
        if argc == 1
            && new_target.is_undefined()
            && let Some(arithmetic) = state_arithmetic.and_then(|held| held.unary)
        {
            let argument = self.stack[args_base];
            if argument.is_number() {
                return Ok(Some(Value::number(arithmetic(argument.as_number()))));
            }
        }
        // A class constructor is not a function that happens to be used with `new`, it refuses to
        // run any other way, whatever `this` it is handed. Asked of the state already in hand.
        let class_constructor = matches!(
            state_constructor,
            crate::function::ConstructorKind::ClassBase
                | crate::function::ConstructorKind::Derived
                | crate::function::ConstructorKind::DefaultDerived
        );
        if new_target.is_undefined() && class_constructor {
            // The refusal is the *callee's* `TypeError`, by then its own context is the running
            // one.
            let held = self.enter_realm(state_realm);
            let error = self.class_called_without_new(function);
            self.enter_realm(held);
            return Err(error);
        }
        if self.frames.len() >= self.max_call_depth || self.engine_stack_full() {
            let error = self.stack_overflow();
            return Err(error);
        }
        // And the machine stack, for the same reason `call_on_stack` asks, a native that calls a
        // native is counted by nothing else.
        if !self.stack_left() {
            let error = self.stack_overflow();
            return Err(error);
        }
        // The safepoint `check_call_entry` has, the callee, receiver and arguments on the stack.
        self.call_safepoint();
        if let FunctionKind::Js { code, .. } = &self.functions.get(state).kind {
            let (code, scope) = (*code, state_scope);
            // A stub is compiled at its first call, before anything asks what its body is.
            if self.codes.get(code).flags.contains(CodeFlags::LAZY) {
                self.compile_lazy(code)?;
            }
            // The callee's realm, for as long as its frame is on, the frame records which one it
            // belongs to, and the dispatch loop enters it again on every return into it.
            let callee_realm = state_realm;
            let held = self.enter_realm(callee_realm);
            let this_mode = state_this_mode;
            // An arrow reads its function's `this` and `new.target` as captured bindings.
            let (this, new_target) = if this_mode == ThisMode::Lexical {
                (self.stack[args_base - 1], Value::UNDEFINED)
            } else {
                let passed = self.stack[args_base - 1];
                let this = self.coerce_this(passed, this_mode);
                self.hold_wrapper(passed, this, args_base);
                (this, new_target)
            };
            let (flags, tierable) = {
                let held = self.codes.get(code);
                (held.flags, held.tierable.get())
            };
            if flags.contains(CodeFlags::NEVER_AWAITS) {
                let made = self.call_async_plain(
                    code,
                    this,
                    function,
                    scope,
                    new_target,
                    callee_realm,
                    args_base,
                    argc,
                );
                self.enter_realm(held);
                return made.map(Some);
            }
            if flags.intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC)) {
                let made = self.make_suspendable(code, this, function, scope, args_base, argc);
                self.enter_realm(held);
                return made.map(Some);
            }
            // Compiled code, where this body has some.
            if tierable {
                let ran = self.jit_run(
                    code,
                    this,
                    function,
                    new_target,
                    callee_realm,
                    args_base,
                    argc,
                );
                if !matches!(ran, crate::jit::Ran::No) {
                    self.jit.note_route(if this_mode == ThisMode::Lexical {
                        "interpreter to compiled, general way: an arrow"
                    } else if !new_target.is_undefined() {
                        "interpreter to compiled, general way: a construct"
                    } else {
                        "interpreter to compiled, general way: other"
                    });
                }
                match ran {
                    crate::jit::Ran::Answered(value) => {
                        self.enter_realm(held);
                        return Ok(Some(value));
                    }
                    // A call the compiled body made threw, so the error is the caller's.
                    crate::jit::Ran::Threw(error) => {
                        self.enter_realm(held);
                        return Err(error);
                    }
                    crate::jit::Ran::No => {}
                }
            }
            self.push_frame(
                code,
                this,
                function,
                scope,
                new_target,
                args_base,
                argc,
                callee_realm,
            );
            Ok(None)
        } else {
            let this = self.stack[args_base - 1];
            // A native is where most of these go, already asked everything `call_on_stack` would.
            let native = matches!(self.functions.get(state).kind, FunctionKind::Native { .. });
            let value = if native {
                // Not `check_call_entry`, its refusals and its safepoint were taken above.
                self.call_native(function, state, this, args_base, argc, new_target)?
            } else {
                self.call_on_stack(args_base, argc, new_target)?
            };
            // `new Number(5)` is an object even though `Number(5)` is a number, a constructor that
            // hands back a primitive gets the object that was made for it instead.
            let value = if new_target.is_undefined() || value.is_object() {
                value
            } else {
                this
            };
            Ok(Some(value))
        }
    }

    #[inline]
    pub(crate) fn push(&mut self, value: Value) {
        if self.stack_top >= self.stack.len() {
            self.reserve(64);
        }
        self.stack[self.stack_top] = value;
        self.stack_top += 1;
    }

    #[inline]
    pub(super) fn pop(&mut self) -> Value {
        self.stack_top -= 1;
        self.stack[self.stack_top]
    }

    /// One `for…in` step, the next remaining name pushed, or `true` at the end.
    pub(crate) fn for_in_next(&mut self) -> JsResult<bool> {
        let mut index = self.peek(0).as_int_unchecked();
        // The names `ForInStart` collected are checked to be an array, as a cache may lie.
        let names = self.peek(1);
        if !names.is_object() {
            return Err(self.type_error("a `for…in` has lost the names it was walking"));
        }
        let array = ObjectId::from_raw(names.as_handle());
        let subject = self.peek(2);
        let length = match self.objects.get(array).elements.view() {
            ElementsRef::Dense(values) => values.len() as i32,
            _ => 0,
        };
        let value = loop {
            if index < 0 || index >= length {
                let top = self.stack_top;
                self.stack[top - 1] = Value::int(index);
                return Ok(true);
            }
            let value = match self.objects.get(array).elements.view() {
                ElementsRef::Dense(values) => values[index as usize],
                _ => Value::UNDEFINED,
            };
            index += 1;
            // Still there, unless the layout answers for it.
            let [keys, holder, shape] = self.jit.for_in();
            if subject.is_object()
                && !(keys == array.raw()
                    && holder == subject.as_handle()
                    && self.objects.get(ObjectId::from_raw(holder)).shape.raw() == shape)
            {
                let object = ObjectId::from_raw(subject.as_handle());
                // An array's walk holds its indices as numbers ([`Engine::for_in_indices_of`]). An
                // element still in its run is there, and anything else is asked the long way.
                if let Some(at) = value.as_int() {
                    if self.dense_element(object, at as u64).is_none()
                        && !self.for_in_still_has(object, PropertyKey::Index(at as u32))?
                    {
                        continue;
                    }
                } else {
                    let key = self.to_property_key(value)?;
                    if !self.for_in_still_has(object, key)? {
                        continue;
                    }
                }
            }
            break value;
        };
        // The text of an index is made for the name that is given, not for every one that was
        // listed.
        let value = match value.as_int() {
            Some(at) => self.key_to_string(PropertyKey::Index(at as u32)),
            None => value,
        };
        let top = self.stack_top;
        self.stack[top - 1] = Value::int(index);
        self.push(value);
        Ok(false)
    }

    /// Whether a collected `for…in` name is still to be visited.
    ///
    /// # Errors
    /// Whatever a trap throws.
    pub(super) fn for_in_still_has(
        &mut self,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<bool> {
        // A name still waiting is still there, and asking the long way would make it.
        if self.lazy_name(object, key) {
            return Ok(true);
        }
        if self.proxy_of(object).is_none() {
            return self.has_property(object, key);
        }
        let mut at = object;
        let mut hops = 0;
        while at.is_some() {
            if self.proxy_of(at).is_none() {
                return self.has_property(at, key);
            }
            if let Some(property) = self.get_own_property(at, key)? {
                return Ok(property.attributes.is_enumerable());
            }
            at = self.prototype_step(at, &mut hops)?;
        }
        Ok(false)
    }

    /// One `for…of` step, the next value pushed, or `true` where it is done.
    pub(crate) fn iterator_next(&mut self) -> JsResult<bool> {
        let next = self.peek(1);
        let iterator = self.peek(2);
        match self.iterator_next_value(iterator, next)? {
            Some(value) => {
                self.push(value);
                Ok(false)
            }
            None => Ok(true),
        }
    }

    /// One step of the iterator, its element, or `None` at its end.
    ///
    /// The `for…of`'s done flag is set at the end and where the step throws.
    pub(crate) fn iterator_next_value(
        &mut self,
        iterator: Value,
        next: Value,
    ) -> JsResult<Option<Value>> {
        self.iterator_step_of::<true>(iterator, next)
    }

    /// [`Engine::iterator_next_value`] for a built-in's own loop over an iterator.
    ///
    /// The step reads and sets a `for…of`'s done flag on the top of the stack, which under a
    /// built-in is its caller's word, so the step is given a word of its own.
    pub(crate) fn builtin_iterator_step(
        &mut self,
        iterator: Value,
        next: Value,
    ) -> JsResult<Option<Value>> {
        let top = self.stack_top;
        self.reserve(1);
        self.stack[top] = Value::FALSE;
        self.stack_top = top + 1;
        let outcome = self.iterator_next_value(iterator, next);
        self.stack_top = top;
        outcome
    }

    /// What the step of this iterator is, for the compiler ([`Code::note`]).
    pub(super) fn step_seen(&self, iterator: Value, next: Value) -> u8 {
        let array_step = self
            .intrinsic_array_iterator(iterator, next)
            .is_some_and(|held| {
                let shape = self.realm.array_iterator_shape;
                let object = self.objects.get(held);
                shape.is_some()
                    && object.shape == shape
                    && object.slot(2).as_int() == Some(crate::builtins::array::KIND_VALUE)
                    && object.slot(0).is_object()
                    && matches!(
                        *self
                            .objects
                            .get(ObjectId::from_raw(object.slot(0).as_handle()))
                            .data(),
                        ObjectData::Array { .. }
                    )
            });
        if array_step {
            Code::SAW_ARRAY_STEP
        } else if self.intrinsic_generator(iterator, next).is_some() {
            Code::SAW_GENERATOR_STEP
        } else if let Some((_, kind)) = self.intrinsic_table_iterator(iterator, next) {
            let step = if next.as_handle() == self.realm.set_iterator_next.raw() {
                Code::SAW_SET_STEP
            } else {
                Code::SAW_MAP_STEP
            };
            step | crate::bytecode::saw_kind(kind)
        } else {
            Code::SAW_OTHER_STEP
        }
    }

    /// The element classes an array step at `pc` walks ([`Code::note_dense_at`]).
    pub(super) fn note_step_classes(&self, code: &Code, pc: u32, iterator: Value, next: Value) {
        let Some(held) = self.intrinsic_array_iterator(iterator, next) else {
            return;
        };
        let array = self.objects.get(held).slot(0);
        if array.is_object()
            && let array = self.objects.get(ObjectId::from_raw(array.as_handle()))
            && array.data().is_array()
        {
            code.note_dense_at(
                pc,
                crate::heap::object::kind::classes(array.elements_kind()),
            );
        }
    }

    /// A step for an element nobody asked for, an array pattern's hole, reading no `value`.
    pub(crate) fn iterator_skip_value(&mut self, iterator: Value, next: Value) -> JsResult<()> {
        self.iterator_step_of::<false>(iterator, next).map(drop)
    }

    /// `iterator_next_value`'s body, without the `value` read where `VALUE` is false.
    pub(super) fn iterator_step_of<const VALUE: bool>(
        &mut self,
        iterator: Value,
        next: Value,
    ) -> JsResult<Option<Value>> {
        // The flag is the record's `[[Done]]`, so a finished iterator is not called again.
        if self.stack[self.stack_top - 1] == Value::TRUE {
            return Ok(None);
        }
        // An intact array iterator is stepped directly, no `{ value, done }` built.
        if let Some(held) = self.intrinsic_array_iterator(iterator, next) {
            // The native boundary is what normally lets a built-in's roots go. Reached this way,
            // the step's own roots are this function's to release.
            let rooted = self.roots.len();
            let outcome = crate::builtins::array::array_iterator_step(self, held);
            self.roots.truncate(rooted);
            return if let Some(value) = self.step_or_finish(outcome)? {
                Ok(Some(value))
            } else {
                let top = self.stack_top;
                self.stack[top - 1] = Value::TRUE;
                Ok(None)
            };
        }
        // A string's, likewise, the next code point, and no `{value, done}`.
        if let Some(held) = self.intrinsic_string_iterator(iterator, next) {
            if let Some(piece) = crate::builtins::string::narrow_step(self, held) {
                return Ok(Some(piece));
            }
            let rooted = self.roots.len();
            let outcome = crate::builtins::string::string_iterator_step(self, held);
            self.roots.truncate(rooted);
            return if let Some(value) = self.step_or_finish(outcome)? {
                Ok(Some(value))
            } else {
                let top = self.stack_top;
                self.stack[top - 1] = Value::TRUE;
                Ok(None)
            };
        }
        // A map's or a set's iterator stepped by the realm's own `next`, the table's step, with no
        // `{value, done}` in a `for…of`.
        if let Some((held, kind)) = self.intrinsic_table_iterator(iterator, next) {
            return if let Some(item) = self.table_iterator_item(held, kind) {
                Ok(Some(item))
            } else {
                let top = self.stack_top;
                self.stack[top - 1] = Value::TRUE;
                Ok(None)
            };
        }
        // A generator stepped by its own `next`, the resume says both what the step produced and
        // whether the body finished, which is exactly what the `{value, done}` would have carried.
        if let Some(generator) = self.intrinsic_generator(iterator, next) {
            let rooted = self.roots.len();
            let outcome =
                self.resume_generator(generator, Value::UNDEFINED, crate::generator::Resume::Next);
            self.roots.truncate(rooted);
            let (value, why) = self.step_or_finish(outcome)?;
            // `yield*` hands out the inner result object, read the ordinary way.
            if why != crate::generator::Suspend::YieldResult {
                if why == crate::generator::Suspend::Done {
                    let top = self.stack_top;
                    self.stack[top - 1] = Value::TRUE;
                    return Ok(None);
                }
                return Ok(Some(value));
            }
            return self.inspect_result::<VALUE>(value);
        }
        // A `matchAll` iterator stepped by the realm's own `next`, its match and no `{value, done}`.
        if let Some(held) = crate::builtins::intrinsic_match_iterator(self, iterator, next) {
            let rooted = self.roots.len();
            let outcome = crate::builtins::match_iterator_step(self, held);
            self.roots.truncate(rooted);
            return if let Some(value) = self.step_or_finish(outcome)? {
                Ok(Some(value))
            } else {
                let top = self.stack_top;
                self.stack[top - 1] = Value::TRUE;
                Ok(None)
            };
        }
        // An iterator whose step throws is finished and owed no `return()`.
        let outcome = self.call(next, iterator, &[]);
        let result = self.step_or_finish(outcome)?;
        self.inspect_result::<VALUE>(result)
    }

    /// `done` then `value` off what `next` answered, either possibly a throwing getter.
    pub(crate) fn inspect_iter_result(&mut self, result: Value) -> JsResult<Option<Value>> {
        self.inspect_result::<true>(result)
    }

    /// [`Engine::inspect_iter_result`], or, where `VALUE` is false, only its `done` half.
    pub(super) fn inspect_result<const VALUE: bool>(
        &mut self,
        result: Value,
    ) -> JsResult<Option<Value>> {
        if !result.is_object() {
            let top = self.stack_top;
            self.stack[top - 1] = Value::TRUE;
            let shown = self.describe(result);
            return self.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
        }
        let object = ObjectId::from_raw(result.as_handle());
        // A result the realm made holds `value` and `done` as its own two fields, read off them.
        let held = self.objects.get(object);
        let (done, value) = if held.shape.is_some() && held.shape == self.realm.iter_result_shape {
            (held.slot(1), Some(held.slot(0)))
        } else {
            let done_key = self.realm.keys.done;
            let outcome = self.get(object, done_key);
            (self.step_or_finish(outcome)?, None)
        };
        if self.to_boolean(done) {
            // The flag is what `IteratorClose` reads, an iterator that said it was done must not
            // then be told to return.
            let top = self.stack_top;
            self.stack[top - 1] = Value::TRUE;
            return Ok(None);
        }
        if !VALUE {
            return Ok(Some(Value::UNDEFINED));
        }
        if let Some(value) = value {
            return Ok(Some(value));
        }
        let value_key = self.realm.keys.value;
        let outcome = self.get(object, value_key);
        let value = self.step_or_finish(outcome)?;
        Ok(Some(value))
    }

    /// Reads `{ value, done }` off a result on the stack, for the async form after `Await`.
    pub(crate) fn iterator_step(&mut self) -> JsResult<bool> {
        let result = self.pop();
        if !result.is_object() {
            let top = self.stack_top;
            self.stack[top - 1] = Value::TRUE;
            let shown = self.describe(result);
            return self.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
        }
        let object = ObjectId::from_raw(result.as_handle());
        let done_key = self.realm.keys.done;
        let outcome = self.get(object, done_key);
        let done = self.step_or_finish(outcome)?;
        if self.to_boolean(done) {
            let top = self.stack_top;
            self.stack[top - 1] = Value::TRUE;
            return Ok(true);
        }
        let value_key = self.realm.keys.value;
        let outcome = self.get(object, value_key);
        let value = self.step_or_finish(outcome)?;
        self.push(value);
        Ok(false)
    }

    pub(super) fn step_or_finish<T>(&mut self, outcome: JsResult<T>) -> JsResult<T> {
        if outcome.is_err() {
            let top = self.stack_top;
            self.stack[top - 1] = Value::TRUE;
        }
        outcome
    }

    #[inline]
    pub(super) fn peek(&self, back: usize) -> Value {
        self.stack[self.stack_top - 1 - back]
    }

    #[inline]
    pub(super) fn frame(&self) -> &Frame {
        self.frames.last().expect("a frame is running")
    }

    #[inline]
    pub(super) fn frame_mut(&mut self) -> &mut Frame {
        self.frames.last_mut().expect("a frame is running")
    }
}

/// What a call or a return left for the loop.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Pending {
    /// Where a call's arguments start on the shared stack.
    pub(crate) args_base: u32,
    /// How many there are.
    pub(crate) argc: u32,
    /// `new.target` for a call, `undefined` for an ordinary one, or a return's value.
    pub value: Value,
}

impl Pending {
    /// Nothing pending.
    pub(crate) const EMPTY: Self = Self {
        args_base: 0,
        argc: 0,
        value: Value::UNDEFINED,
    };
}

/// What a property read found ([`Engine::find_property`]), a value or a getter to call.
pub(crate) enum Found {
    Value,
    Getter {
        getter: Value,
        receiver: Value,
    },
    /// A proxy, whose `get` trap answers for it.
    Trap {
        proxy: crate::heap::table::Proxy,
        key: PropertyKey,
        receiver: Value,
    },
}

/// What one instruction decided.
///
/// The payloads live elsewhere, since every instruction returns this through a `Result`.
#[derive(Clone, Copy)]
#[expect(
    variant_size_differences,
    reason = "a jump's target is four bytes and a stop's reason one, the step is eight bytes either way"
)]
pub(crate) enum Step {
    /// Carry on.
    Next,
    /// Jump.
    Jump(Pc),
    /// Call whatever is on the stack. The details are in [`Engine::pending`].
    Call,
    /// Leave this frame, with [`Pending::value`] as the result.
    Return,
    /// Stop this frame for this reason, hand [`Pending::value`] back, and keep it to resume.
    Yield(crate::generator::Suspend),
}

impl Engine {
    /// Rewrites the call's operands as a call with the frame's original arguments.
    ///
    /// Only for an unchanged binding of a body that may forward (`can_forward_arguments`).
    pub(crate) fn forward_call_arguments(
        &mut self,
        at: usize,
        source: usize,
        count: usize,
    ) -> usize {
        self.stack[at] = self.stack[at + 1];
        self.stack[at + 1] = self.stack[at + 2];
        let args_base = at + 2;
        self.stack_top = args_base;
        self.reserve(count + 8);
        self.stack.copy_within(source..source + count, args_base);
        self.stack_top = args_base + count;
        args_base
    }

    /// Prepares direct forwarding or the ordinary two-argument call.
    ///
    /// An exposed arguments object keeps its elements, length, accessors and identity.
    pub(super) fn prepare_arguments_call(&mut self) -> (usize, usize) {
        let at = self.stack_top - 3;
        let callee = self.stack[at];
        let frame = self.frame();
        // Only a function is forwarded to, anything else is `apply`'s own refusal to make, which
        // the ordinary call of it does.
        if callee == Value::object(self.realm.function_apply.raw())
            && frame.arguments.is_empty()
            && self.is_callable(self.stack[at + 1])
        {
            let (source, count) = (frame.args_base, frame.argc as usize);
            (self.forward_call_arguments(at, source, count), count)
        } else {
            let arguments = self.build_arguments();
            self.push(arguments);
            (at + 2, 2)
        }
    }

    /// The same for a call of two arguments and then `arguments`.
    ///
    /// The built-in `Reflect.apply` of a function is the call of that function, its first
    /// argument, with its second as the receiver and the caller's words as the arguments.
    pub(super) fn prepare_reflect_arguments_call(&mut self) -> (usize, usize) {
        let at = self.stack_top - 4;
        let callee = self.stack[at];
        let frame = self.frame();
        if callee == Value::object(self.realm.reflect_apply.raw())
            && frame.arguments.is_empty()
            && self.is_callable(self.stack[at + 2])
        {
            let (source, count) = (frame.args_base, frame.argc as usize);
            // The function and the receiver move to where `apply`'s stand, which forwarding
            // moves down in turn.
            self.stack[at + 1] = self.stack[at + 2];
            self.stack[at + 2] = self.stack[at + 3];
            (self.forward_call_arguments(at, source, count), count)
        } else {
            let arguments = self.build_arguments();
            self.push(arguments);
            (at + 2, 3)
        }
    }

    /// Records a call for the loop to make, and says so.
    #[inline]
    pub(super) fn enter(&mut self, args_base: usize, argc: usize, new_target: Value) -> Step {
        self.pending = Pending {
            args_base: args_base as u32,
            argc: argc as u32,
            value: new_target,
        };
        Step::Call
    }

    /// The same for a return.
    #[inline]
    pub(super) fn leave(&mut self, value: Value) -> Step {
        self.pending.value = value;
        Step::Return
    }

    /// Runs one instruction.
    ///
    /// Everything it roots is let go of again on the way out.
    pub(crate) fn step(
        &mut self,
        instr: Instr,
        code: &Rc<Code>,
        pc: &mut usize,
        base: usize,
    ) -> JsResult<Step> {
        let depth = self.roots.len();
        let out = self.step_inner(instr, code, pc, base);
        self.roots.truncate(depth);
        out
    }

    /// Where an instruction's answer goes.
    ///
    /// A `…ToLocal` instruction is an expression and the store that follows it in one, so its slow
    /// path ends in a frame slot rather than on the operand stack. Everything else pushes.
    pub(super) fn place(&mut self, instr: Instr, base: usize, value: Value) {
        let slot = match instr {
            Instr::AddLocalsToLocal { out, .. }
            | Instr::SubLocalsToLocal { out, .. }
            | Instr::MulLocalsToLocal { out, .. }
            | Instr::AddLocalNumberToLocal { out, .. }
            | Instr::SubLocalNumberToLocal { out, .. }
            | Instr::GetLocalElemToLocal { out, .. }
            | Instr::AddLocalPropToLocal { out, .. }
            | Instr::SubLocalPropToLocal { out, .. }
            | Instr::MulLocalPropToLocal { out, .. }
            | Instr::AddMulLocalsToLocal { out, .. }
            | Instr::SubMulLocalsToLocal { out, .. }
            | Instr::GetLocalPropToLocal { out, .. } => out,
            Instr::DivToLocal(out) => {
                self.stack[base + out as usize] = value;
                return;
            }
            _ => {
                self.push(value);
                return;
            }
        };
        self.stack[base + slot as usize] = value;
    }

    /// The object a field is defined on, the literal's or the initializer's `this`.
    ///
    /// # Errors
    /// A `TypeError` for anything but an object.
    pub(crate) fn field_target(&mut self, target: Value) -> JsResult<ObjectId> {
        if target.is_object() {
            return Ok(ObjectId::from_raw(target.as_handle()));
        }
        Err(self.type_error("a field can only be defined on an object"))
    }

    /// Defines one object literal field named by the `index`th site, for both tiers.
    ///
    /// The site remembers the transition, so the next time is a check and two stores.
    pub(crate) fn define_literal_field(
        &mut self,
        code: &Rc<Code>,
        index: u32,
        object: ObjectId,
        value: Value,
    ) -> JsResult<()> {
        let entry = code.caches.line(index as usize);
        let held = self.objects.get(object);
        // Extensible, because a class field may land on an object its constructor returned, frozen,
        // say, whose layout is one the site learned on a fresh instance.
        if entry.learned == Learned::Definition
            && entry.shape == held.shape
            && held.extensible()
            && matches!(*held.data(), ObjectData::Ordinary { .. })
        {
            let (slot, next) = (entry.slot as usize, entry.next);
            self.note_reshape(object);
            self.fit_field(next, value);
            let target = self.objects.get_mut(object);
            target.shape = next;
            if target.slots().len() <= slot {
                target
                    .slots_mut()
                    .resize(self.shapes.room_after(next, slot + 1), Value::UNDEFINED);
            }
            target.slots_mut()[slot] = value;
            return Ok(());
        }
        let key = self.site_key(code, index);
        self.unpristine(object);
        let held = self.objects.get(object);
        let (shape, plain) = (
            held.shape,
            held.extensible() && matches!(*held.data(), ObjectData::Ordinary { .. }),
        );
        // A name, and not an index, `{ 2: 1 }` is an *element*, kept in the run the specification
        // enumerates before the names and not in the layout at all.
        if plain && matches!(key, PropertyKey::Name(_)) && self.shapes.lookup(shape, key).is_none()
        {
            self.note_reshape(object);
            let next = self.add_field(shape, key, Attributes::DEFAULT, value);
            let (slot, count) = {
                let named = self.shapes.get(next);
                (named.location.slot as usize, named.slot_count as usize)
            };
            let target = self.objects.get_mut(object);
            target.shape = next;
            if target.slots().len() < count {
                target
                    .slots_mut()
                    .resize(self.shapes.room_after(next, count), Value::UNDEFINED);
            }
            target.slots_mut()[slot] = value;
            // Learned only where the new property is the last slot.
            if count == slot + 1 {
                let entry = code.caches.line(index as usize);
                code.relearn(
                    index,
                    Cache {
                        shape,
                        slot: slot as u32,
                        next,
                        learned: Learned::Definition,
                        ..entry
                    },
                );
            }
        } else {
            // Or throws, a class field defined on a frozen object is a `TypeError`, and an object
            // literal's own object is never one.
            self.create_data_property_or_throw(object, key, value)?;
        }
        Ok(())
    }

    /// Names a body with a newly noted callee for the next minor collection.
    #[cold]
    pub(crate) fn callees_noted(&self, code: CodeId) {
        self.fresh_callees.borrow_mut().push(code);
    }

    /// The same for the body the running frame runs.
    #[cold]
    pub(crate) fn running_callees_noted(&self) {
        if let Some(frame) = self.frames.last() {
            self.callees_noted(frame.code);
        }
    }

    #[expect(
        clippy::needless_pass_by_ref_mut,
        reason = "changes the threaded loop's code, by value, its frame loses the slot `pc` points at"
    )]
    pub(super) fn step_inner(
        &mut self,
        instr: Instr,
        code: &Rc<Code>,
        pc: &mut usize,
        base: usize,
    ) -> JsResult<Step> {
        match instr {
            // constants
            Instr::PushUndefined => self.push(Value::UNDEFINED),
            Instr::PushNull => self.push(Value::NULL),
            Instr::PushTrue => self.push(Value::TRUE),
            Instr::PushFalse => self.push(Value::FALSE),
            Instr::PushEmpty => self.push(Value::EMPTY),
            Instr::PushInt(value) => self.push(Value::int(value)),
            Instr::PushIntrinsic(id) => {
                let native = self.realm.privileged_natives[id as usize];
                self.push(Value::object(native.raw()));
            }
            Instr::PushConst(index) => {
                let value = Self::materialize(code, index);
                self.push(value);
            }

            // the stack
            Instr::Pop => {
                self.pop();
            }
            Instr::PopN(n) => self.stack_top -= n as usize,
            Instr::Dup => {
                let value = self.peek(0);
                self.push(value);
            }
            Instr::DupSecond => {
                let value = self.peek(1);
                self.push(value);
            }
            Instr::Peek(n) => {
                let value = self.peek(n as usize);
                self.push(value);
            }
            Instr::Swap => {
                let top = self.stack_top;
                self.stack.swap(top - 1, top - 2);
            }
            Instr::Rot3Down => {
                let top = self.stack_top;
                // `a b c` to `b c a`
                let a = self.stack[top - 3];
                self.stack[top - 3] = self.stack[top - 2];
                self.stack[top - 2] = self.stack[top - 1];
                self.stack[top - 1] = a;
            }

            // frame slots
            Instr::GetLocal(slot) => {
                let value = self.stack[base + slot as usize];
                self.push(value);
            }

            Instr::GetLocalChecked(slot) => {
                let value = self.stack[base + slot as usize];
                if value.is_empty() {
                    let error = self.uninitialized_binding();
                    return Err(error);
                }
                self.push(value);
            }
            Instr::SetLocal(slot) | Instr::InitLocal(slot) | Instr::SetLocalConst(slot) => {
                let value = self.pop();
                self.stack[base + slot as usize] = value;
            }
            Instr::ClearLocal(slot) => self.stack[base + slot as usize] = Value::EMPTY,
            Instr::ClearLocals { from, count } => {
                for slot in 0..count as usize {
                    self.stack[base + from as usize + slot] = Value::EMPTY;
                }
            }
            Instr::IntLocal { number, local } => {
                self.push(Value::int(i32::from(number)));
                let value = self.stack[base + local as usize];
                self.push(value);
            }
            Instr::IntLocalChecked { number, local } => {
                let value = self.stack[base + local as usize];
                if value.is_empty() {
                    let error = self.uninitialized_binding();
                    return Err(error);
                }
                self.push(Value::int(i32::from(number)));
                self.push(value);
            }
            Instr::StrictEqIntLocalChecked { local, number } => {
                let value = self.stack[base + local as usize];
                if value.is_empty() {
                    let error = self.uninitialized_binding();
                    return Err(error);
                }
                let equal = self.strict_equals(value, Value::int(i32::from(number)));
                self.push(Value::bool(equal));
            }
            Instr::StrictEqIntLocal { number, local } => {
                let value = self.stack[base + local as usize];
                let equal = self.strict_equals(Value::int(i32::from(number)), value);
                self.push(Value::bool(equal));
            }
            Instr::IntLocalProp {
                number,
                local,
                prop,
            } => {
                self.push(Value::int(i32::from(number)));
                let object = self.stack[base + local as usize];
                self.push(object);
                return self.read_property_last(code, u32::from(prop));
            }
            Instr::GetVarForCallLocalChecked {
                depth,
                index,
                local,
            } => {
                let value = self.stack[base + local as usize];
                if value.is_empty() {
                    let error = self.uninitialized_binding();
                    return Err(error);
                }
                let scope = self.scope_at(depth);
                let (scope, index) = self.follow_link(scope, u32::from(index));
                let callee = self.scopes.get(scope).values[index as usize];
                self.push(if callee.is_empty() {
                    Value::UNDEFINED
                } else {
                    callee
                });
                self.push(Value::UNDEFINED);
                self.push(value);
            }
            Instr::GetVarForCallLocal {
                depth,
                index,
                local,
            } => {
                let scope = self.scope_at(depth);
                let (scope, index) = self.follow_link(scope, u32::from(index));
                let value = self.scopes.get(scope).values[index as usize];
                self.push(if value.is_empty() {
                    Value::UNDEFINED
                } else {
                    value
                });
                self.push(Value::UNDEFINED);
                let argument = self.stack[base + local as usize];
                self.push(argument);
            }
            Instr::SetLocalChecked(slot) => {
                let value = self.pop();
                if self.stack[base + slot as usize].is_empty() {
                    let error = self.uninitialized_binding();
                    return Err(error);
                }
                self.stack[base + slot as usize] = value;
            }
            Instr::StoreLocal(slot) => {
                let value = self.peek(0);
                self.stack[base + slot as usize] = value;
            }

            // scopes
            Instr::PushScope(index) => {
                let (parent, code) = (self.frame().scope, self.frame().code);
                let scope = self.new_scope(parent, code, index);
                self.set_scope(scope);
                self.frame_mut().scope_depth += 1;
            }
            Instr::PopScope => {
                let scope = self.frame().scope;
                let parent = self.scopes.get(scope).parent;
                self.set_scope(parent);
                let frame = self.frame_mut();
                frame.scope_depth = frame.scope_depth.saturating_sub(1);
            }
            Instr::PushWith => {
                let value = self.pop();
                let object = self.to_object(value)?;
                let parent = self.frame().scope;
                let scope = self.new_with_scope(parent, object);
                self.set_scope(scope);
                self.frame_mut().scope_depth += 1;
            }
            Instr::CopyScope => {
                let scope = self.frame().scope;
                let fresh = self.copy_scope(scope);
                self.set_scope(fresh);
            }
            Instr::GetVar { depth, index }
            | Instr::GetVarChecked { depth, index }
            | Instr::GetImport { depth, index }
            | Instr::GetVarForCall { depth, index } => {
                let scope = self.scope_at(depth);
                let (scope, index) = self.follow_link(scope, index);
                let value = self.scopes.get(scope).values[index as usize];
                if value.is_empty()
                    && matches!(instr, Instr::GetVarChecked { .. } | Instr::GetImport { .. })
                {
                    let error = self.uninitialized_binding();
                    return Err(error);
                }
                self.push(if value.is_empty() {
                    Value::UNDEFINED
                } else {
                    value
                });
                if matches!(instr, Instr::GetVarForCall { .. }) {
                    self.push(Value::UNDEFINED);
                }
            }
            Instr::SetVarChecked { depth, index } => {
                let value = self.pop();
                let scope = self.scope_at(depth);
                let (scope, index) = self.follow_link(scope, index);
                if self.scopes.get(scope).values[index as usize].is_empty() {
                    let error = self.uninitialized_binding();
                    return Err(error);
                }
                self.scopes.get_mut(scope).values[index as usize] = value;
            }
            Instr::SetVar { depth, index } | Instr::InitVar { depth, index } => {
                let value = self.pop();
                let scope = self.scope_at(depth);
                self.scopes.get_mut(scope).values[index as usize] = value;
            }
            Instr::StoreVar { depth, index } => {
                let value = self.peek(0);
                let scope = self.scope_at(depth);
                self.scopes.get_mut(scope).values[index as usize] = value;
            }

            // globals
            Instr::GetName(index) | Instr::TypeOfName(index) | Instr::GetNameForCall(index) => {
                // The scope chain first, by name, as a direct `eval` or a `with` needs.
                let key = self.site_key(code, index);
                let receiver = matches!(instr, Instr::GetNameForCall(_));
                let found = self.lookup_name(key)?;
                #[cfg(feature = "instr-profile")]
                {
                    let how = match found {
                        Some(Binding::Slot(..)) => "slot",
                        Some(Binding::With(_)) => "with",
                        None => "global",
                    };
                    crate::profile::note_name(&format!("{how} {}", self.key_text(key)));
                }
                match found {
                    Some(Binding::Slot(scope, slot)) => {
                        if let Some(from) = self.frames.last().map(|frame| frame.scope) {
                            self.learn_name_slot(code, index, from, scope, slot, key);
                        }
                        // A module's imported binding is followed to the exporting module's slot.
                        let (held, at) = self.follow_link(scope, slot);
                        let value = self.scopes.get(held).value_at(at);
                        if value.is_empty() {
                            let text = self.key_text(key);
                            let error = self.error_from(
                                NativeError::Reference,
                                Message::AccessedUninitializedVariable,
                                &[&text],
                            );
                            return Err(error);
                        }
                        self.push(value);
                        if receiver {
                            self.push(Value::UNDEFINED);
                        }
                        return Ok(Step::Next);
                    }
                    Some(Binding::With(object)) => {
                        // Asked again, since the `Symbol.unscopables` lookup could have deleted it.
                        if !self.has_property(object, key)? {
                            if matches!(instr, Instr::TypeOfName(_))
                                || !code.flags.contains(CodeFlags::STRICT)
                            {
                                self.push(Value::UNDEFINED);
                                if receiver {
                                    self.push(Value::object(object.raw()));
                                }
                                return Ok(Step::Next);
                            }
                            let text = self.key_text(key);
                            let error = self.error_from(
                                NativeError::Reference,
                                Message::NotDefined,
                                &[&text],
                            );
                            return Err(error);
                        }
                        let value = self.get(object, key)?;
                        self.push(value);
                        if receiver {
                            self.push(Value::object(object.raw()));
                        }
                        return Ok(Step::Next);
                    }
                    None => {}
                }
                let global = self.realm.global;
                let Some(value) = self.global_name(key)? else {
                    if matches!(instr, Instr::TypeOfName(_)) {
                        self.push(Value::UNDEFINED);
                        return Ok(Step::Next);
                    }
                    let text = self.key_text(key);
                    let error =
                        self.error_from(NativeError::Reference, Message::NotDefined, &[&text]);
                    return Err(error);
                };
                // The global's, which the site may learn ([`Learned::NameGlobal`]).
                if !self.realm.exotic_global
                    && !self.name_ever_added(key)
                    && let Some(frame) = self.frames.last()
                    && !self.chain_has_with(frame.scope)
                    && let shape = self.objects.get(global).shape
                    && let Some(location) = self.shapes.lookup(shape, key)
                    && location.attributes.is_direct_data()
                {
                    let entry = code.caches.line(index as usize);
                    code.caches.set(
                        index as usize,
                        Cache {
                            key,
                            shape,
                            slot: location.slot,
                            holder: ObjectId::NONE,
                            generation: self.name_epoch,
                            store: 0,
                            learned: Learned::NameGlobal,
                            ..entry
                        },
                    );
                }
                self.push(value);
                if receiver {
                    self.push(Value::UNDEFINED);
                }
            }
            Instr::ResolveName(index) => {
                // Where the name is, so the write goes wherever it was before `f()` ran.
                let key = self.site_key(code, index);
                match self.lookup_name(key)? {
                    Some(Binding::Slot(scope, slot)) => {
                        self.push(Value::from(scope.raw() as usize));
                        self.push(Value::from(slot as usize));
                    }
                    Some(Binding::With(object)) => {
                        self.push(Value::object(object.raw()));
                        self.push(Value::EMPTY);
                    }
                    None => {
                        let global = self.realm.global;
                        self.push(Value::object(global.raw()));
                        self.push(Value::EMPTY);
                    }
                }
            }
            Instr::CheckResolvable(index) => {
                // Only the question, since `PutValue` is what refuses an unresolvable reference.
                let key = self.site_key(code, index);
                let resolved = if self.lookup_name(key)?.is_some() {
                    true
                } else {
                    let global = self.realm.global;
                    self.has_property(global, key)?
                };
                self.push(Value::bool(resolved));
            }
            Instr::NewDisposal(slot) => {
                let list = self.new_disposal();
                self.stack[base + slot as usize] = list;
            }
            Instr::AddDisposable { slot, waiting } => {
                let list = self.stack[base + slot as usize];
                let value = self.peek(0);
                let hint = if waiting == 1 {
                    crate::ops::dispose::Hint::Async
                } else {
                    crate::ops::dispose::Hint::Sync
                };
                self.add_disposable(list, value, hint)?;
            }
            Instr::DisposeNormal(slot) => {
                let list = self.stack[base + slot as usize];
                self.dispose_resources(list, None)?;
            }
            Instr::DisposeThrow(slot) => {
                let error = self.pop();
                let list = self.stack[base + slot as usize];
                let outcome = self.dispose_resources(list, Some(error));
                return match outcome {
                    Ok(()) => Err(error),
                    Err(error) => Err(error),
                };
            }
            Instr::DisposeSeed(slot) => {
                let error = self.pop();
                let list = self.stack[base + slot as usize];
                self.seed_disposal(list, error);
            }
            Instr::DisposeStep(slot) => {
                let list = self.stack[base + slot as usize];
                if let Some(awaited) = self.dispose_step(list) {
                    self.push(awaited);
                    self.push(Value::TRUE);
                } else {
                    self.push(Value::UNDEFINED);
                    self.push(Value::FALSE);
                }
            }
            Instr::DisposeFail(slot) => {
                let error = self.pop();
                let list = self.stack[base + slot as usize];
                self.record_disposal_failure(list, error);
            }
            Instr::DisposeFinish(slot) => {
                let list = self.stack[base + slot as usize];
                self.finish_disposal(list)?;
            }
            Instr::DisposeRethrow(slot) => {
                // Seeded with the error it leaves with, so there is always one to throw.
                let list = self.stack[base + slot as usize];
                let Err(error) = self.finish_disposal(list) else {
                    unreachable!("a rethrow was not seeded")
                };
                return Err(error);
            }
            Instr::GetNameOrArguments(index) => {
                let key = self.site_key(code, index);
                let value = match self.lookup_name(key)? {
                    Some(Binding::Slot(scope, slot)) => {
                        let (scope, slot) = self.follow_link(scope, slot);
                        let held = self.scopes.get(scope).value_at(slot);
                        if held.is_empty() {
                            let text = self.key_text(key);
                            let error = self.error_from(
                                NativeError::Reference,
                                Message::AccessedUninitializedVariable,
                                &[&text],
                            );
                            return Err(error);
                        }
                        held
                    }
                    Some(Binding::With(object)) => self.get(object, key)?,
                    // Nothing in the chain has the name, so it is the frame's own, which is what it
                    // almost always is.
                    None => self.build_arguments(),
                };
                self.push(value);
            }
            Instr::GetNameRef(index) => {
                let key = self.site_key(code, index);
                match self.lookup_name(key)? {
                    Some(Binding::Slot(scope, slot)) => {
                        // Read through a module's forwarding address, the place found pushed.
                        let (held, at) = self.follow_link(scope, slot);
                        let value = self.scopes.get(held).value_at(at);
                        if value.is_empty() {
                            let text = self.key_text(key);
                            let error = self.error_from(
                                NativeError::Reference,
                                Message::AccessedUninitializedVariable,
                                &[&text],
                            );
                            return Err(error);
                        }
                        // Where it was found, so the write goes there even if an `eval` shadows it.
                        self.push(Value::from(scope.raw() as usize));
                        self.push(Value::from(slot as usize));
                        self.push(value);
                    }
                    Some(Binding::With(object)) => {
                        if !self.has_property(object, key)?
                            && code.flags.contains(CodeFlags::STRICT)
                        {
                            let text = self.key_text(key);
                            let error = self.error_from(
                                NativeError::Reference,
                                Message::NotDefined,
                                &[&text],
                            );
                            return Err(error);
                        }
                        self.push(Value::object(object.raw()));
                        self.push(Value::EMPTY);
                        let value = self.get(object, key)?;
                        self.push(value);
                    }
                    None => {
                        let global = self.realm.global;
                        let Some(value) = self.global_name(key)? else {
                            let text = self.key_text(key);
                            let error = self.error_from(
                                NativeError::Reference,
                                Message::NotDefined,
                                &[&text],
                            );
                            return Err(error);
                        };
                        self.push(Value::object(global.raw()));
                        self.push(Value::EMPTY);
                        self.push(value);
                    }
                }
            }
            Instr::SetNameRef(index) => {
                let value = self.pop();
                let slot = self.pop();
                let base = self.pop();
                self.push(value);
                let key = self.site_key(code, index);
                // The scope and slot under the value are checked, not assumed.
                let declarative = !slot.is_empty();
                let scope = ScopeId::from_raw(base.to_number().unwrap_or(-1.0) as u32);
                let at = slot.to_number().unwrap_or(-1.0) as u32;
                let resolved = if declarative {
                    base.is_number()
                        && self.scopes.holds(scope)
                        && (at as usize)
                            < self.scopes.get(scope).values.len()
                                + self.scopes.get(scope).extra().len()
                } else {
                    base.is_object()
                };
                if !resolved {
                    return self.throw_type("this assignment has no reference to write through");
                }
                if declarative {
                    // A declarative binding is written back where the read found it.
                    if self.scopes.get(scope).is_extra(at) {
                        return self.write_added_binding(
                            scope,
                            at,
                            key,
                            value,
                            code.flags.contains(CodeFlags::STRICT),
                        );
                    }
                    if self.scopes.get(scope).value_at(at).is_empty() {
                        return Err(self.uninitialized_name(key));
                    }
                    if let PropertyKey::Name(name) = key
                        && let Some(soft) = self.scopes.get(scope).info().immutability(name)
                    {
                        if soft && !code.flags.contains(CodeFlags::STRICT) {
                            return Ok(Step::Next);
                        }
                        return self.throw_type_error(Message::ConstAssign, &[]);
                    }
                    self.scopes.get_mut(scope).set_at(at, value);
                    return Ok(Step::Next);
                }
                let object = ObjectId::from_raw(base.as_handle());
                let strict = code.flags.contains(CodeFlags::STRICT);
                // `SetMutableBinding` on an object environment asks again whether the name is
                // there.
                if !self.has_property(object, key)? && strict {
                    let text = self.key_text(key);
                    let error =
                        self.error_from(NativeError::Reference, Message::NotDefined, &[&text]);
                    return Err(error);
                }
                if !self.set(object, key, value)? && strict {
                    return self
                        .refuse_name_assign(object, key)
                        .map(|_: Value| Step::Next);
                }
            }
            Instr::SetName(index) | Instr::SetNameOrArguments(index) => {
                let value = self.pop();
                let key = self.site_key(code, index);
                let strict_code = code.flags.contains(CodeFlags::STRICT);
                // Nothing in the chain holds the name, and this is the write an `eval` makes to
                // `arguments`, the frame's own is what it means, exactly as it would outside one.
                if matches!(instr, Instr::SetNameOrArguments(_)) && self.lookup_name(key)?.is_none()
                {
                    let value = if value.is_empty() {
                        Value::UNDEFINED
                    } else {
                        value
                    };
                    self.frame_mut().arguments = value;
                    return Ok(Step::Next);
                }
                match self.lookup_name(key)? {
                    Some(Binding::Slot(scope, slot)) => {
                        // Still in its dead zone, it is a `ReferenceError` first.
                        if self.scopes.get(scope).value_at(slot).is_empty() {
                            return Err(self.uninitialized_name(key));
                        }
                        // A `const` refuses the write, and a function expression's own name
                        // quietly.
                        if let PropertyKey::Name(name) = key
                            && !self.scopes.get(scope).is_extra(slot)
                            && let Some(soft) = self.scopes.get(scope).info().immutability(name)
                        {
                            if soft && !strict_code {
                                return Ok(Step::Next);
                            }
                            return self.throw_type_error(Message::ConstAssign, &[]);
                        }
                        self.scopes.get_mut(scope).set_at(slot, value);
                        return Ok(Step::Next);
                    }
                    Some(Binding::With(object)) => {
                        // `SetMutableBinding` asks again, a gone name a strict `ReferenceError`.
                        if !self.has_property(object, key)? && strict_code {
                            let text = self.key_text(key);
                            let error = self.error_from(
                                NativeError::Reference,
                                Message::NotDefined,
                                &[&text],
                            );
                            return Err(error);
                        }
                        if !self.set(object, key, value)? && strict_code {
                            return self
                                .refuse_name_assign(object, key)
                                .map(|_: Value| Step::Next);
                        }
                        return Ok(Step::Next);
                    }
                    None => {}
                }
                let global = self.realm.global;
                let strict = code.flags.contains(CodeFlags::STRICT);
                if strict && !self.has_property(global, key)? {
                    let text = self.key_text(key);
                    let error =
                        self.error_from(NativeError::Reference, Message::NotDefined, &[&text]);
                    return Err(error);
                }
                if !self.set(global, key, value)? && strict {
                    return self
                        .refuse_name_assign(global, key)
                        .map(|_: Value| Step::Next);
                }
            }
            Instr::DeclareEvalVar(index) | Instr::DeclareEvalFunction(index) => {
                let value = if matches!(instr, Instr::DeclareEvalFunction(_)) {
                    self.pop()
                } else {
                    Value::UNDEFINED
                };
                let key = self.site_key(code, index);
                let PropertyKey::Name(name) = key else {
                    return Ok(Step::Next);
                };
                // A `var` may not be declared over a `let` anywhere up to the var scope.
                let mut walk = self.frame().scope;
                loop {
                    if walk.is_none() {
                        break;
                    }
                    let held = self.scopes.get(walk);
                    let (found, stop) = (
                        held.info().lexical.contains(&name),
                        held.variable_environment(),
                    );
                    if found {
                        let text = self.strings.to_rust_string(name);
                        let error = self.error_from(
                            NativeError::Syntax,
                            Message::VarRedeclaration,
                            &[&text],
                        );
                        return Err(error);
                    }
                    if stop {
                        break;
                    }
                    walk = self.scopes.get(walk).parent;
                }
                // The nearest *variable* environment, which is the calling function's, not the
                // block the `eval` happens to sit in.
                let mut scope = self.frame().scope;
                while scope.is_some() && !self.scopes.get(scope).variable_environment() {
                    scope = self.scopes.get(scope).parent;
                }
                if scope.is_none() {
                    // An eval at the top level of a script, its `var` is a global, as it would be
                    // if the text had been written there.
                    let global = self.realm.global;
                    if matches!(instr, Instr::DeclareEvalFunction(_)) {
                        self.create_global_function(global, key, value, code)?;
                    } else if self.get_own_property(global, key)?.is_none() {
                        // `HasOwnProperty`, so a top-level `var` defines over an inherited name.
                        let property = Property::data(value, global_var_attributes(code));
                        self.define_own_property(global, key, property)?;
                    }
                    return Ok(Step::Next);
                }
                let at = self.scopes.get_mut(scope).declare(name, Value::UNDEFINED);
                // A scope gained a name a `GetName` site may have learned was the global's.
                self.name_added(name);
                // A repeated `var` keeps what is there. A function declaration replaces it.
                if matches!(instr, Instr::DeclareEvalFunction(_)) {
                    self.scopes.get_mut(scope).set_at(at, value);
                } else if self.scopes.get(scope).value_at(at).is_empty() {
                    self.scopes.get_mut(scope).set_at(at, Value::UNDEFINED);
                }
            }
            Instr::SetEvalVar(index) => {
                let value = self.pop();
                let key = self.site_key(code, index);
                let PropertyKey::Name(name) = key else {
                    return Ok(Step::Next);
                };
                let mut scope = self.frame().scope;
                while scope.is_some() && !self.scopes.get(scope).variable_environment() {
                    scope = self.scopes.get(scope).parent;
                }
                if scope.is_none() {
                    let global = self.realm.global;
                    self.set(global, key, value)?;
                    return Ok(Step::Next);
                }
                let at = self.scopes.get_mut(scope).declare(name, value);
                self.name_added(name);
                self.scopes.get_mut(scope).set_at(at, value);
            }
            Instr::DeleteName(index) => {
                let key = self.site_key(code, index);
                // A binding in a scope is not a property and cannot be deleted. One a `with` is
                // holding is a property of that object, and a global is a property too.
                match self.lookup_name(key)? {
                    Some(Binding::Slot(scope, _)) => {
                        // Unless a direct `eval` is what declared it, those are created as
                        // deletable bindings, and taking one away is what `delete` does to it.
                        let gone = match key {
                            PropertyKey::Name(name) => self.scopes.get_mut(scope).undeclare(name),
                            _ => false,
                        };
                        self.push(Value::bool(gone));
                        return Ok(Step::Next);
                    }
                    Some(Binding::With(object)) => {
                        let gone = self.delete_property(object, key)?;
                        if !gone && code.flags.contains(CodeFlags::STRICT) {
                            return self.refuse_delete(object, key);
                        }
                        self.push(Value::bool(gone));
                        return Ok(Step::Next);
                    }
                    None => {
                        // Reached for `arguments` from inside a `with` that did not hold one.
                        let own = self.key("arguments");
                        if key == own && !code.flags.contains(CodeFlags::SCRIPT) {
                            self.push(Value::FALSE);
                            return Ok(Step::Next);
                        }
                    }
                }
                let global = self.realm.global;
                let gone = self.delete_property(global, key)?;
                if !gone && code.flags.contains(CodeFlags::STRICT) {
                    return self.refuse_delete(global, key);
                }
                self.push(Value::bool(gone));
            }
            Instr::GetLocalForCall(slot) => {
                let value = self.stack[self.frame().base + slot as usize];
                self.push(value);
                self.push(Value::UNDEFINED);
            }
            Instr::GetGlobal(index) | Instr::GetGlobalForCall(index) => {
                let value = self.read_global(code, index, false)?;
                self.push(value);
                if matches!(instr, Instr::GetGlobalForCall(_)) {
                    self.push(Value::UNDEFINED);
                }
            }
            Instr::GetGlobalOrUndefined(index) => {
                let global = self.realm.global;
                let entry = code.caches.line(index as usize);
                if !self.realm.exotic_global
                    && let Some(value) = self.cached_read(entry, self.objects.get(global))
                {
                    self.push(value);
                    return Ok(Step::Next);
                }
                let key = self.site_key(code, index);
                if let Some(value) = self.global_lexical(key)? {
                    self.push(value);
                    return Ok(Step::Next);
                }
                let value = self.global_name(key)?.unwrap_or(Value::UNDEFINED);
                if !self.realm.exotic_global && self.global_lexical_slot(key).is_none() {
                    self.learn_site(code, index, Value::object(global.raw()), key);
                }
                self.push(value);
            }
            Instr::SetGlobal(index) => {
                let value = self.pop();
                self.store_global(code, index, value)?;
            }
            // The write half of a reference taken before the right-hand side ran.
            Instr::SetGlobalChecked(index) => {
                let value = self.pop();
                let resolved = self.pop();
                self.push(value);
                if resolved == Value::FALSE {
                    let key = self.site_key(code, index);
                    let text = self.key_text(key);
                    let error =
                        self.error_from(NativeError::Reference, Message::NotDefined, &[&text]);
                    return Err(error);
                }
                self.store_global(code, index, value)?;
            }
            Instr::CheckGlobalLexical(index) => {
                // `GlobalDeclarationInstantiation` refuses a name already lexical or non-removable.
                let name = self.constant_string(code, index);
                let key = self.key_from_string(name);
                let global = self.realm.global;
                let restricted = self
                    .get_own_property(global, key)?
                    .is_some_and(|property| !property.attributes.is_configurable());
                if self.realm.global_lexicals.contains_key(&name) || restricted {
                    let text = self.strings.to_rust_string(name);
                    let error =
                        self.error_from(NativeError::Syntax, Message::VarRedeclaration, &[&text]);
                    return Err(error);
                }
            }
            Instr::DeclareGlobalLexical(index) => {
                let name = self.constant_string(code, index);
                let scope = self.frame().scope;
                if let Some(slot) = self.scopes.get(scope).index_of(name) {
                    std::sync::Arc::make_mut(&mut self.realm.global_lexicals)
                        .insert(name, (scope, slot));
                    self.watches
                        .with(|watches| watches.declared_lexical(scope.raw(), slot));
                    // A console's, which a later evaluation in REPL mode may declare again as
                    // what it is ([`Instr::InitReplLexical`]).
                    if code.flags.contains(CodeFlags::REPL) {
                        let constant = self
                            .scopes
                            .get(scope)
                            .info()
                            .immutable
                            .iter()
                            .any(|&(fixed, _)| fixed == name);
                        std::sync::Arc::make_mut(&mut self.realm.repl_lexicals)
                            .insert(name, constant);
                    }
                    // The binding exists now, so old global caches must miss before any
                    // initializer.
                    let global = self.realm.global;
                    // Bodies that folded the global property of this name fall with its slot's
                    // watch.
                    let key = self.key_from_string(name);
                    let held = self.objects.get(global);
                    if let Some(location) = self.shapes.lookup(held.shape, key)
                        && location.attributes.is_direct_data()
                    {
                        crate::heap::watch::note_written(
                            std::ptr::from_ref(held).cast(),
                            location.slot,
                            held.slot(location.slot),
                        );
                    }
                    let shape = self.objects.get(global).shape;
                    let fresh = self.shapes.fresh_unique(shape);
                    self.note_reshape(global);
                    self.objects.get_mut(global).shape = fresh;
                }
            }
            Instr::InitReplLexical(index) => {
                // A REPL redeclaration is written into the earlier binding.
                let value = self.pop();
                let name = self.constant_string(code, index);
                let Some(&(scope, slot)) = self.realm.global_lexicals.get(&name) else {
                    let text = self.strings.to_rust_string(name);
                    return Err(self.error_from(
                        NativeError::Reference,
                        Message::NotDefined,
                        &[&text],
                    ));
                };
                self.scopes.get_mut(scope).values[slot as usize] = value;
            }
            Instr::CheckGlobalVar(index) | Instr::CheckGlobalFunction(index) => {
                // Only an `eval` declaring into the global object must ask.
                if !self.declares_globally(code) {
                    return Ok(Step::Next);
                }
                let name = self.constant_string(code, index);
                // A `var` cannot be declared over one of the realm's own lexical names either.
                if self.realm.global_lexicals.contains_key(&name) {
                    let text = self.strings.to_rust_string(name);
                    let error =
                        self.error_from(NativeError::Syntax, Message::VarRedeclaration, &[&text]);
                    return Err(error);
                }
                let key = self.key_from_string(name);
                let global = self.realm.global;
                let existing = self.get_own_property(global, key)?;
                // `CanDeclareGlobalVar` and the stricter `CanDeclareGlobalFunction`.
                let allowed = match existing {
                    None => self.objects.get(global).extensible(),
                    Some(_) if matches!(instr, Instr::CheckGlobalVar(_)) => true,
                    Some(property) => {
                        property.attributes.is_configurable()
                            || (!property.attributes.is_accessor()
                                && property.attributes.is_writable()
                                && property.attributes.is_enumerable())
                    }
                };
                if !allowed {
                    let text = self.strings.to_rust_string(name);
                    return self.throw_type_error(Message::VarRedeclaration, &[&text]);
                }
            }
            Instr::DeclareGlobalVar(index) => {
                let name = self.constant_string(code, index);
                let key = self.key_from_string(name);
                let global = self.realm.global;
                // `HasOwnProperty`, so `var __proto__` defines an own property.
                if self.get_own_property(global, key)?.is_none() {
                    let property = Property::data(Value::UNDEFINED, global_var_attributes(code));
                    self.define_own_property(global, key, property)?;
                }
            }
            Instr::DeclareGlobalFunction(index) => {
                let value = self.pop();
                let name = self.constant_string(code, index);
                let key = self.key_from_string(name);
                let global = self.realm.global;
                // An existing non-configurable property keeps its attributes and takes the value.
                self.create_global_function(global, key, value, code)?;
            }

            // The object is already on the stack, the second half of one instruction.
            Instr::GetLocalProp { prop, .. } | Instr::GetLocalPropKeep { prop, .. } => {
                return self.read_property_last(code, u32::from(prop));
            }
            Instr::GetLocalPropToLocal { prop, .. } => {
                self.read_property(code, u32::from(prop))?;
                let value = self.pop();
                self.place(instr, base, value);
            }
            // Both halves, the dispatch loop hands on the property read alone ([`Instr::GetProp`])
            // where it has read the name.
            Instr::GetVarProp { depth, index, prop } => {
                let scope = self.scope_at(depth);
                let (scope, index) = self.follow_link(scope, u32::from(index));
                let value = self.scopes.get(scope).values[index as usize];
                self.push(if value.is_empty() {
                    Value::UNDEFINED
                } else {
                    value
                });
                return self.read_property_last(code, u32::from(prop));
            }
            Instr::GetProp(index) => {
                return self.read_property_last(code, index);
            }
            // The two halves of `this.x` written out, the receiver, then the ordinary read of it.
            Instr::GetThisProp(index) => {
                let this = self.this_value();
                if this.is_empty() {
                    return self.throw_reference_error(Message::SuperNotCalled, &[]);
                }
                self.push(this);
                return self.read_property_last(code, index);
            }
            Instr::GetThisPropForCall(index) => {
                let this = self.this_value();
                if this.is_empty() {
                    return self.throw_reference_error(Message::SuperNotCalled, &[]);
                }
                self.push(this);
                return self.read_method_last(code, index, this);
            }
            // The receiver is on the stack already for the local form. For the global one it may
            // not be, because the global's own read can miss too.
            Instr::GetGlobalPropForCall { global, prop } => {
                // The global's own read, whole, it may be a lexical binding, it may be missing
                // altogether, and both of those are its own instruction's answers.
                let mut ignored = 0usize;
                self.step(
                    Instr::GetGlobal(u32::from(global)),
                    code,
                    &mut ignored,
                    base,
                )?;
                let object = self.peek(0);
                return self.read_method_last(code, u32::from(prop), object);
            }
            Instr::GetLocalPropForCall { prop, .. } => {
                let object = self.peek(0);
                return self.read_method_last(code, u32::from(prop), object);
            }
            // The object is still on the stack, so the read is the ordinary one. What this adds is
            // putting the receiver back on top of what it found.
            Instr::GetPropForCall(index) => {
                let object = self.peek(0);
                return self.read_method_last(code, index, object);
            }
            // The slot does not hold a number, so the step is the four instructions written out,
            // coerce, add, store, and a `BigInt` or an object with a `valueOf` goes through here.
            Instr::PostStepLocal { slot, up } => {
                let at = base + slot as usize;
                let value = self.stack[at];
                if !value.is_number() {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                // The coercion happens before the step and its answer is what the expression is,
                // `let s = "1"; s++` hands back the number one and leaves two behind.
                let numeric = self.to_numeric(value)?;
                let stepped = if numeric.is_bigint() {
                    let one = crate::heap::bigint::BigInt::from_i64(1);
                    let current = self.bigint_of(numeric);
                    let next = if up == 1 {
                        current.add(&one)
                    } else {
                        current.sub(&one)
                    };
                    self.new_bigint(&next)
                } else {
                    let number = self.to_number(numeric)?;
                    Value::number(if up == 1 { number + 1.0 } else { number - 1.0 })
                };
                self.stack[base + slot as usize] = stepped;
                self.push(numeric);
            }
            Instr::StepLocal { slot, up } => {
                let at = base + slot as usize;
                let value = self.stack[at];
                if !value.is_number() {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                let numeric = self.to_numeric(value)?;
                let stepped = if numeric.is_bigint() {
                    let one = crate::heap::bigint::BigInt::from_i64(1);
                    let current = self.bigint_of(numeric);
                    let next = if up == 1 {
                        current.add(&one)
                    } else {
                        current.sub(&one)
                    };
                    self.new_bigint(&next)
                } else {
                    let number = self.to_number(numeric)?;
                    Value::number(if up == 1 { number + 1.0 } else { number - 1.0 })
                };
                self.stack[at] = stepped;
            }
            // The same for a global, where the fast path could not do it, a `var` that is still a
            // string, one the cache has not learned yet, or one behind a setter.
            Instr::StepGlobal { index, up } => {
                let index = u32::from(index);
                let value = self.read_global(code, index, false)?;
                let numeric = self.to_numeric(value)?;
                let stepped = if numeric.is_bigint() {
                    let one = crate::heap::bigint::BigInt::from_i64(1);
                    let current = self.bigint_of(numeric);
                    let next = if up == 1 {
                        current.add(&one)
                    } else {
                        current.sub(&one)
                    };
                    self.new_bigint(&next)
                } else {
                    let number = self.to_number(numeric)?;
                    Value::number(if up == 1 { number + 1.0 } else { number - 1.0 })
                };
                self.store_global(code, index, stepped)?;
            }
            // The object and key are already on the stack for both forms.
            Instr::GetElem | Instr::GetLocalElem { .. } | Instr::GetLocalElemToLocal { .. } => {
                let key_value = self.pop();
                let object = self.pop();
                // Compiled code also enters `step` directly. Use the same non-allocating
                // indexed read as the dispatch loop before constructing a property access.
                if let Some(value) = self
                    .keyed_element(object, key_value)
                    .or_else(|| self.element_by_text(object, key_value))
                {
                    self.place(instr, base, value);
                    return Ok(Step::Next);
                }
                self.require_coercible(object, key_value, Access::Read)?;
                // Converting the key is a program, `o[{ toString() {…} }]`, and both operands are
                // off the stack by now. The scope this instruction runs in is what holds them.
                self.root(object);
                self.root(key_value);
                let key = self.to_property_key(key_value)?;
                // A proxy's `get` trap is called in the dispatch chain ([`Engine::call_get_trap`]).
                if !matches!(instr, Instr::GetLocalElemToLocal { .. })
                    && let Some(proxy) = self.proxy_of_realm(object)
                {
                    // The site tells the compiler it met a proxy, which no layout describes, and
                    // the trap it met it with where the site serves one name or symbol.
                    self.learn_keyed_read(code, *pc as u32 - 1, object, key_value, Some(proxy));
                    return self.call_get_trap(proxy, key, object, Value::EMPTY);
                }
                let value = self.get_on_value(object, key)?;
                self.learn_keyed_read(code, *pc as u32 - 1, object, key_value, None);
                self.place(instr, base, value);
            }
            // The same, where the fast path could not do it, a string, a `BigInt`, an accessor.
            Instr::AddIntoProp(index) | Instr::SubIntoProp(index) | Instr::MulIntoProp(index) => {
                let right = self.pop();
                let left = self.pop();
                let value = if matches!(instr, Instr::AddIntoProp(_)) {
                    if !left.is_number() || !right.is_number() {
                        code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                    }
                    self.add(left, right)?
                } else {
                    let (left, right) = self.both_numeric(left, right)?;
                    let kind = if matches!(instr, Instr::SubIntoProp(_)) {
                        Instr::Sub
                    } else {
                        Instr::Mul
                    };
                    if let Some(value) = self.try_bigint_arithmetic(kind, left, right)? {
                        value
                    } else {
                        let x = self.to_number(left)?;
                        let y = self.to_number(right)?;
                        Value::number(if matches!(kind, Instr::Sub) {
                            x - y
                        } else {
                            x * y
                        })
                    }
                };
                let object = self.pop();
                let key = self.site_key(code, index);
                self.set_on_value(object, key, value, code.strict_at(*pc - 1))?;
                self.learn_site(code, index, object, key);
            }
            // Both store forms share conversion, rooting and the direct indexed-element path.
            Instr::SetElem | Instr::SetElemDrop => {
                let value = self.pop();
                let key_value = self.pop();
                let object = self.pop();
                // The shared helper writes only existing writable dense entries or numeric
                // typed elements. Coercions, holes and descriptors belong to the rooted path.
                if self.set_keyed_element(object, key_value, value) {
                    if matches!(instr, Instr::SetElem) {
                        self.push(value);
                    }
                    return Ok(Step::Next);
                }
                self.require_coercible(object, key_value, Access::Write)?;
                self.root(object);
                self.root(key_value);
                self.root(value);
                let key = self.to_property_key(key_value)?;
                let before = self.shape_of(object);
                self.set_on_value(object, key, value, code.strict_at(*pc - 1))?;
                // An addition by name is taught to the shared table (`Engine::set_named_element`),
                // and to the site's line where it has one.
                if !self.learn_keyed_write(code, *pc as u32 - 1, object, key_value, before) {
                    self.remember_write(object, key, before);
                }
                if matches!(instr, Instr::SetElem) {
                    self.push(value);
                }
            }
            Instr::SetPropDrop(index) => {
                let value = self.pop();
                let object = self.pop();
                let key = self.site_key(code, index);
                if self.add_remembered_at(code, index, object, key, value) {
                    return Ok(Step::Next);
                }
                // An own writable field teaches the table and the line.
                if self.write_own_writable(object, key, value) {
                    self.learn_site(code, index, object, key);
                    return Ok(Step::Next);
                }
                if object.is_object()
                    && let Some(setter) =
                        self.setter_of(ObjectId::from_raw(object.as_handle()), key)
                {
                    self.learn_site(code, index, object, key);
                    self.learn_setter_alone(
                        code,
                        index,
                        ObjectId::from_raw(object.as_handle()),
                        key,
                    );
                    return Ok(self.call_setter(setter, object, value, false));
                }
                let before = self.shape_of(object);
                self.set_on_value(object, key, value, code.strict_at(*pc - 1))?;
                self.learn_site(code, index, object, key);
                self.learn_addition(code, index, object, key, before);
            }
            Instr::SetProp(index) => {
                let value = self.pop();
                let object = self.pop();
                if object.is_object() {
                    let id = ObjectId::from_raw(object.as_handle());
                    let entry = code.caches.line(index as usize);
                    // Writable, because a slot that is there is not a slot that may be written to,
                    // and the layout says which, so the guard is the same one the read uses.
                    if entry.shape == self.objects.get(id).shape && self.line_stores(entry, value) {
                        self.objects.get_mut(id).set_slot(entry.slot, value);
                        self.push(value);
                        return Ok(Step::Next);
                    }
                }
                let key = self.site_key(code, index);
                if self.add_remembered_at(code, index, object, key, value) {
                    self.push(value);
                    return Ok(Step::Next);
                }
                if self.write_own_writable(object, key, value) {
                    self.learn_site(code, index, object, key);
                    self.push(value);
                    return Ok(Step::Next);
                }
                if object.is_object()
                    && let Some(setter) =
                        self.setter_of(ObjectId::from_raw(object.as_handle()), key)
                {
                    self.learn_site(code, index, object, key);
                    self.learn_setter_alone(
                        code,
                        index,
                        ObjectId::from_raw(object.as_handle()),
                        key,
                    );
                    return Ok(self.call_setter(setter, object, value, true));
                }
                let before = self.shape_of(object);
                self.set_on_value(object, key, value, code.strict_at(*pc - 1))?;
                self.learn_site(code, index, object, key);
                self.learn_addition(code, index, object, key, before);
                self.push(value);
            }
            Instr::DeleteProp(index) => {
                // Left on the stack until the delete is done, since a trap may collect.
                let object = self.peek(0);
                let key = self.site_key(code, index);
                let target = self.to_object(object)?;
                let ok = self.delete_property(target, key)?;
                self.pop();
                if !ok && code.strict_at(*pc - 1) {
                    return self.refuse_delete(target, key);
                }
                self.push(Value::bool(ok));
            }
            Instr::DeleteElem => {
                let key_value = self.pop();
                let object = self.pop();
                self.require_coercible(object, key_value, Access::Delete)?;
                self.root(object);
                self.root(key_value);
                let key = self.to_property_key(key_value)?;
                let target = self.to_object(object)?;
                let ok = self.delete_property(target, key)?;
                if !ok && code.strict_at(*pc - 1) {
                    return self.refuse_delete(target, key);
                }
                self.push(Value::bool(ok));
            }

            // building
            Instr::NewObject => {
                let object = self.new_literal_object();
                self.push(Value::object(object.raw()));
            }
            Instr::NewObjectConst(index) => {
                let object = self.object_from_constant(code, index);
                self.push(Value::object(object.raw()));
            }
            Instr::InitProp { slot, site } => {
                let value = self.pop();
                let object = ObjectId::from_raw(self.peek(0).as_handle());
                self.init_literal_field(code, site, object, slot, value);
            }
            Instr::NewArray(capacity) => {
                let array = self.new_literal_at_site(code, *pc as u32 - 1, capacity as usize);
                self.push(Value::object(array.raw()));
            }
            Instr::NewArrayConst(index) => {
                let array = self.array_from_constant(code, index, code.instrs.get(*pc).copied());
                self.push(Value::object(array.raw()));
            }
            Instr::DefineProp(index) => {
                let value = self.pop();
                // The literal's object or an initializer's `this`, checked by `field_target`.
                let object = self.field_target(self.peek(0))?;
                self.define_literal_field(code, index, object, value)?;
            }
            Instr::DefineComputed => {
                // The key is converted first while all three are still on the stack.
                let key_value = self.peek(1);
                let key = self.to_property_key(key_value)?;
                let value = self.pop();
                self.pop();
                let object = self.field_target(self.peek(0))?;
                self.create_data_property_or_throw(object, key, value)?;
            }
            Instr::AppendElem => {
                let value = self.pop();
                let array = ObjectId::from_raw(self.peek(0).as_handle());
                self.array_push(array, value);
            }
            Instr::AppendValues(count) => {
                let start = self.stack_top - count as usize;
                let array = ObjectId::from_raw(self.stack[start - 1].as_handle());
                self.append_array_values(array, start, count as usize);
                self.stack_top = start;
            }
            Instr::AppendSpread => {
                let iterable = self.pop();
                let array = ObjectId::from_raw(self.peek(0).as_handle());
                // Compiled code passes a plain array's elements to the call as they are, and a site
                // that has spread anything else gathers them into a list as it did.
                if !iterable.is_object()
                    || self
                        .objects
                        .get(ObjectId::from_raw(iterable.as_handle()))
                        .shape
                        != self.realm.array_shape
                {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                let values = self.iterate_to_vec(iterable)?;
                self.array_extend(array, &values);
            }
            Instr::ObjectSpread => {
                let source = self.pop();
                let target = ObjectId::from_raw(self.peek(0).as_handle());
                self.copy_own_enumerable(source, target, &[], false)?;
            }
            Instr::SetProto => {
                let value = self.pop();
                let object = ObjectId::from_raw(self.peek(0).as_handle());
                if value.is_object() {
                    self.set_unreached_prototype(object, ObjectId::from_raw(value.as_handle()));
                } else if value.is_null() {
                    self.set_unreached_prototype(object, ObjectId::NONE);
                }
            }
            Instr::DefineGetter(index) | Instr::DefineSetter(index) => {
                let function = self.pop();
                let object = ObjectId::from_raw(self.peek(0).as_handle());
                let key = self.site_key(code, index);
                self.define_accessor(
                    object,
                    key,
                    function,
                    matches!(instr, Instr::DefineGetter(_)),
                    true,
                )?;
            }
            Instr::DefineComputedGetter | Instr::DefineComputedSetter => {
                let function = self.pop();
                let key_value = self.pop();
                let object = ObjectId::from_raw(self.peek(0).as_handle());
                self.root(function);
                self.root(key_value);
                let key = self.to_property_key(key_value)?;
                self.define_accessor(
                    object,
                    key,
                    function,
                    matches!(instr, Instr::DefineComputedGetter),
                    true,
                )?;
            }

            // calls
            Instr::Call(argc) => {
                let args_base = self.stack_top - argc as usize;
                return Ok(self.enter(args_base, argc as usize, Value::UNDEFINED));
            }
            Instr::CallArguments => {
                let (args_base, argc) = self.prepare_arguments_call();
                return Ok(self.enter(args_base, argc, Value::UNDEFINED));
            }
            Instr::ReflectArguments => {
                let (args_base, argc) = self.prepare_reflect_arguments_call();
                return Ok(self.enter(args_base, argc, Value::UNDEFINED));
            }
            Instr::New(argc) => {
                // `new` has no `this` on the stack, so one is made and slotted in.
                let args_base = self.stack_top - argc as usize;
                let callee = self.stack[args_base - 1];
                if !self.is_constructor(callee) {
                    let error = self.constructed_non_constructable(callee);
                    return Err(error);
                }
                let function = ObjectId::from_raw(callee.as_handle());
                // Nor a proxy, whose `[[Construct]]` is its trap's, nor a bound function, whose is
                // its target's.
                if self.proxy_of(function).is_some() || self.is_bound(function) {
                    let args: Vec<Value> = self.stack[args_base..self.stack_top].to_vec();
                    self.root_all(&args);
                    self.stack_top = args_base - 1;
                    let result = self.construct(callee, &args, callee)?;
                    self.push(result);
                    return Ok(Step::Next);
                }
                // A derived class goes the long way round, its `this` made by `super()`.
                if self.is_derived(function) {
                    // What the site constructs is noted, so a derived `new` can be inlined.
                    if self.jit.enabled
                        && code.note_call((*pc).saturating_sub(1) as u32, function.raw())
                    {
                        self.running_callees_noted();
                    }
                    // A derived class with its own constructor is entered in the chain without a
                    // `this`.
                    if self.derived_with_body(function) {
                        self.reserve(1);
                        for n in (0..argc as usize).rev() {
                            self.stack[args_base + n + 1] = self.stack[args_base + n];
                        }
                        self.stack[args_base] = Value::EMPTY;
                        self.stack_top += 1;
                        return Ok(self.enter(args_base + 1, argc as usize, callee));
                    }
                    let args: Vec<Value> = self.stack[args_base..self.stack_top].to_vec();
                    self.stack_top = args_base - 1;
                    let result = self.construct(callee, &args, callee)?;
                    self.push(result);
                    return Ok(Step::Next);
                }
                let this = self.make_this_for(function, callee)?;
                let guard = self.root(this);
                let done = self.install_private_methods(function, this);
                self.unroot(guard);
                done?;
                // Shift the arguments up by one to make room for `this`.
                self.reserve(1);
                for n in (0..argc as usize).rev() {
                    self.stack[args_base + n + 1] = self.stack[args_base + n];
                }
                self.stack[args_base] = this;
                self.stack_top += 1;
                return Ok(self.enter(args_base + 1, argc as usize, callee));
            }
            Instr::CallSpread => {
                let array = self.pop();
                // The compiler's own spread array, whose dense elements go straight onto the stack.
                if array.is_object() {
                    let object = ObjectId::from_raw(array.as_handle());
                    let held = self.objects.get(object);
                    if held.data().is_array() && held.elements.is_dense() {
                        let count = self.objects.get(object).elements.len() as usize;
                        self.arguments_fit(count)?;
                        let base = self.stack_top;
                        self.reserve(count);
                        for n in 0..count {
                            // A hole spreads as `undefined`, which is what the iterator would have
                            // given, `[, 1]` has a first element and it is absent.
                            let value = self
                                .dense_element(object, n as u64)
                                .unwrap_or(Value::UNDEFINED);
                            self.stack[base + n] = value;
                        }
                        self.stack_top = base + count;
                        return Ok(self.enter(base, count, Value::UNDEFINED));
                    }
                }
                let args = self.spread_arguments(array);
                self.arguments_fit(args.len())?;
                let base = self.stack_top;
                self.reserve(args.len());
                for (n, &value) in args.iter().enumerate() {
                    self.stack[base + n] = value;
                }
                self.stack_top = base + args.len();
                return Ok(self.enter(base, args.len(), Value::UNDEFINED));
            }
            Instr::NewSpread => {
                let array = self.pop();
                let args = self.spread_arguments(array);
                self.arguments_fit(args.len())?;
                let callee = self.pop();
                // The callee named as written, once the spread has run as the call's arguments.
                if !self.is_constructor(callee) {
                    return Err(self.constructed_non_constructable(callee));
                }
                let result = self.construct(callee, &args, callee)?;
                self.push(result);
            }
            Instr::Return => {
                let value = self.pop();
                return Ok(self.leave(value));
            }
            Instr::ReturnLocal(slot) => {
                let value = self.stack[base + slot as usize];
                return Ok(self.leave(value));
            }
            Instr::ReturnUndefined => return Ok(self.leave(Value::UNDEFINED)),

            // The operands are already on the stack, the object on top.
            Instr::AddLocalProp { prop, .. }
            | Instr::SubLocalProp { prop, .. }
            | Instr::MulLocalProp { prop, .. }
            | Instr::AddLocalsProp { prop, .. }
            | Instr::SubLocalsProp { prop, .. }
            | Instr::MulLocalsProp { prop, .. }
            | Instr::AddLocalPropToLocal { prop, .. }
            | Instr::SubLocalPropToLocal { prop, .. }
            | Instr::MulLocalPropToLocal { prop, .. } => {
                self.read_property(code, u32::from(prop))?;
                let right = self.pop();
                let left = self.pop();
                let value = if matches!(
                    instr,
                    Instr::AddLocalProp { .. }
                        | Instr::AddLocalsProp { .. }
                        | Instr::AddLocalPropToLocal { .. }
                ) {
                    if !left.is_number() || !right.is_number() {
                        code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                    }
                    self.add(left, right)?
                } else {
                    let (left, right) = self.both_numeric(left, right)?;
                    let kind = if matches!(
                        instr,
                        Instr::SubLocalProp { .. }
                            | Instr::SubLocalsProp { .. }
                            | Instr::SubLocalPropToLocal { .. }
                    ) {
                        Instr::Sub
                    } else {
                        Instr::Mul
                    };
                    if let Some(value) = self.try_bigint_arithmetic(kind, left, right)? {
                        value
                    } else {
                        let x = self.to_number(left)?;
                        let y = self.to_number(right)?;
                        Value::number(if matches!(kind, Instr::Sub) {
                            x - y
                        } else {
                            x * y
                        })
                    }
                };
                self.place(instr, base, value);
            }
            // Three operands, the multiply happens first, which is also the order the source has,
            // because `+` does not look at either side until its right operand is a value.
            Instr::AddMulLocals { .. }
            | Instr::SubMulLocals { .. }
            | Instr::AddMulLocalsToLocal { .. }
            | Instr::SubMulLocalsToLocal { .. } => {
                let right = self.pop();
                let left = self.pop();
                let (left, right) = self.both_numeric(left, right)?;
                let product =
                    if let Some(value) = self.try_bigint_arithmetic(Instr::Mul, left, right)? {
                        value
                    } else {
                        let x = self.to_number(left)?;
                        let y = self.to_number(right)?;
                        Value::number(x * y)
                    };
                let sum = self.pop();
                let value = if matches!(
                    instr,
                    Instr::AddMulLocals { .. } | Instr::AddMulLocalsToLocal { .. }
                ) {
                    if !sum.is_number() || !product.is_number() {
                        code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                    }
                    self.add(sum, product)?
                } else {
                    let (sum, product) = self.both_numeric(sum, product)?;
                    if let Some(value) = self.try_bigint_arithmetic(Instr::Sub, sum, product)? {
                        value
                    } else {
                        let x = self.to_number(sum)?;
                        let y = self.to_number(product)?;
                        Value::number(x - y)
                    }
                };
                self.place(instr, base, value);
            }
            Instr::Add
            | Instr::AddLocals { .. }
            | Instr::AddLocal { .. }
            | Instr::AddLocalNumber { .. }
            | Instr::AddLocalsToLocal { .. }
            | Instr::AddLocalNumberToLocal { .. } => {
                let right = self.pop();
                let left = self.pop();
                if !left.is_number() || !right.is_number() {
                    // Which join it was, for the compiler's bet ([`Code::SAW_JOIN`]).
                    code.note(
                        pc.saturating_sub(1) as u32,
                        crate::observations::addition(left, right),
                    );
                }
                let value = self.add(left, right)?;
                self.place(instr, base, value);
            }
            Instr::Sub
            | Instr::Mul
            | Instr::Div
            | Instr::Rem
            | Instr::Pow
            | Instr::SubLocals { .. }
            | Instr::MulLocals { .. }
            | Instr::SubLocal { .. }
            | Instr::MulLocal { .. }
            | Instr::SubLocalNumber { .. }
            | Instr::MulLocalNumber { .. }
            | Instr::SubLocalsToLocal { .. }
            | Instr::MulLocalsToLocal { .. }
            | Instr::SubLocalNumberToLocal { .. }
            | Instr::DivToLocal(_) => {
                let right = self.pop();
                let left = self.pop();
                // An oddball operand is `SAW_ODDBALL`, which a number bet converts in place.
                if !left.is_number() || !right.is_number() {
                    code.note(pc.saturating_sub(1) as u32, operand_kinds(left, right));
                }
                // Both sides become numeric, each converted once, before their kinds are compared.
                let (left, right) = self.both_numeric(left, right)?;
                if let Some(value) = self.try_bigint_arithmetic(instr, left, right)? {
                    self.place(instr, base, value);
                    return Ok(Step::Next);
                }
                let x = self.to_number(left)?;
                let y = self.to_number(right)?;
                let value = match instr {
                    Instr::Sub
                    | Instr::SubLocals { .. }
                    | Instr::SubLocal { .. }
                    | Instr::SubLocalNumber { .. }
                    | Instr::SubLocalsToLocal { .. }
                    | Instr::SubLocalNumberToLocal { .. } => x - y,
                    Instr::Mul
                    | Instr::MulLocals { .. }
                    | Instr::MulLocal { .. }
                    | Instr::MulLocalNumber { .. }
                    | Instr::MulLocalsToLocal { .. } => x * y,
                    Instr::Div | Instr::DivToLocal(_) => x / y,
                    Instr::Rem => js_remainder(x, y),
                    Instr::Pow => js_pow(x, y),
                    // Named, so a new fused form cannot fall through to the wrong operator.
                    _ => unreachable!("every arithmetic instruction names its operator"),
                };
                self.place(instr, base, Value::number(value));
            }
            Instr::BitAnd | Instr::BitOr | Instr::BitXor => {
                let right = self.pop();
                let left = self.pop();
                let seen = operand_kinds(left, right);
                if seen != 0 {
                    code.note(pc.saturating_sub(1) as u32, seen);
                }
                let (left, right) = self.both_numeric(left, right)?;
                if let Some(value) = self.try_bigint_arithmetic(instr, left, right)? {
                    self.push(value);
                    return Ok(Step::Next);
                }
                let x = self.to_int32(left)?;
                let y = self.to_int32(right)?;
                let value = match instr {
                    Instr::BitAnd => x & y,
                    Instr::BitOr => x | y,
                    _ => x ^ y,
                };
                self.push(Value::int(value));
            }
            Instr::Shl | Instr::Shr => {
                let right = self.pop();
                let left = self.pop();
                let seen = operand_kinds(left, right);
                if seen != 0 {
                    code.note(pc.saturating_sub(1) as u32, seen);
                }
                let (left, right) = self.both_numeric(left, right)?;
                if let Some(value) = self.try_bigint_arithmetic(instr, left, right)? {
                    self.push(value);
                    return Ok(Step::Next);
                }
                let x = self.to_int32(left)?;
                let y = self.to_uint32(right)? & 31;
                let value = if matches!(instr, Instr::Shl) {
                    x << y
                } else {
                    x >> y
                };
                self.push(Value::int(value));
            }
            Instr::UShr => {
                let right = self.pop();
                let left = self.pop();
                let seen = operand_kinds(left, right);
                if seen != 0 {
                    code.note(pc.saturating_sub(1) as u32, seen);
                }
                let (left, right) = self.both_numeric(left, right)?;
                if left.is_bigint() || right.is_bigint() {
                    let error = self.unsigned_shift_of_bigint(left, right);
                    return Err(error);
                }
                let x = self.to_uint32(left)?;
                let y = self.to_uint32(right)? & 31;
                self.push(Value::from(x >> y));
            }
            Instr::EqNull | Instr::NeNull => {
                let value = self.pop();
                let nullish = value.is_nullish() || self.is_html_dda(value);
                self.push(Value::bool(nullish == matches!(instr, Instr::EqNull)));
            }
            Instr::LooseEq | Instr::LooseNe => {
                let right = self.pop();
                let left = self.pop();
                let equal = self.loose_equals(left, right)?;
                self.push(Value::bool(equal == matches!(instr, Instr::LooseEq)));
            }
            Instr::StrictEq | Instr::StrictNe => {
                let right = self.pop();
                let left = self.pop();
                let equal = self.strict_equals(left, right);
                self.push(Value::bool(equal == matches!(instr, Instr::StrictEq)));
            }
            Instr::Lt | Instr::Le | Instr::Gt | Instr::Ge => {
                let right = self.pop();
                let left = self.pop();
                let seen = operand_kinds(left, right);
                if seen != 0 {
                    code.note(pc.saturating_sub(1) as u32, seen);
                }
                let answer = match instr {
                    Instr::Lt => self.is_less_than(left, right, true)?.unwrap_or(false),
                    Instr::Gt => self.is_less_than(right, left, false)?.unwrap_or(false),
                    Instr::Le => !self.is_less_than(right, left, false)?.unwrap_or(true),
                    _ => !self.is_less_than(left, right, true)?.unwrap_or(true),
                };
                self.push(Value::bool(answer));
            }
            Instr::In => {
                let object = self.pop();
                let key_value = self.pop();
                // What answers an index, for a compiled `in` that answers from the run. That is
                // its classes, or that no run does, as for a map of ids or a typed array, which
                // no bet on a run's kind would ever pass.
                if key_value.as_int().is_some_and(|at| at >= 0) && object.is_object() {
                    let held = self.objects.get(ObjectId::from_raw(object.as_handle()));
                    let at = pc.saturating_sub(1) as u32;
                    if held.elements.is_dense() {
                        code.note_dense_at(
                            at,
                            crate::heap::object::kind::classes(held.elements_kind()),
                        );
                    } else {
                        code.note(at, Code::SAW_EXOTIC);
                    }
                }
                let has = self.in_operator(key_value, object)?;
                self.push(Value::bool(has));
            }
            Instr::InstanceOf => {
                let constructor = self.pop();
                let value = self.pop();
                let answer = self.instance_of(value, constructor)?;
                self.push(Value::bool(answer));
            }
            Instr::Neg => {
                let value = self.pop();
                if !value.is_number() {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                let value = self.to_numeric(value)?;
                if value.is_bigint() {
                    let negated = self.bigint_of(value).negate();
                    let made = self.new_bigint(&negated);
                    self.push(made);
                    return Ok(Step::Next);
                }
                let number = self.to_number(value)?;
                let answer = Value::number(-number);
                // `-0` and the least integer's negation are doubles (`Engine::h_neg`).
                if answer.as_int().is_none() {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_DOUBLE);
                }
                self.push(answer);
            }
            Instr::ToNumeric => {
                let value = self.pop();
                // Objects can produce BigInt as well as Number. Preserve that result for
                // update expressions, including the old value retained by postfix forms.
                let numeric = self.to_numeric(value)?;
                self.push(numeric);
            }
            Instr::Pos => {
                let value = self.pop();
                // What compiled code bets on, a digit string read in place where strings came.
                let seen = crate::observations::operands(value, value);
                if seen != 0 {
                    code.note(pc.saturating_sub(1) as u32, seen);
                }
                // Unary `+` is the one numeric operator with no BigInt form, it is `ToNumber`.
                if value.is_bigint() {
                    return self.throw_type_error(Message::BigIntToNumber, &[]);
                }
                let number = self.to_number(value)?;
                self.push(Value::number(number));
            }
            Instr::Not => {
                let value = self.pop();
                let truthy = self.to_boolean(value);
                self.push(Value::bool(!truthy));
            }
            Instr::BitNot => {
                let value = self.pop();
                if !value.is_number() {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                // `ToNumeric` first, so an object whose `valueOf` gives a bigint is one,
                // `~{ valueOf() { return 1n } }` is `-2n`, not a `TypeError`.
                let numeric = self.to_numeric(value)?;
                if numeric.is_bigint() {
                    let flipped = self.bigint_of(numeric).not();
                    let made = self.new_bigint(&flipped);
                    self.push(made);
                    return Ok(Step::Next);
                }
                let number = self.to_int32(numeric)?;
                self.push(Value::int(!number));
            }
            Instr::TypeOf => {
                let value = self.pop();
                let names = self.type_of_strings();
                let at = match value.type_of_index() {
                    Some(at) => at as usize,
                    // The one object that answers `"undefined"`, which is what an
                    // `[[IsHTMLDDA]]` slot means.
                    None if self.is_html_dda(value) => 0,
                    // An object, `"function"` if it is callable, and the famous `"object"` if not.
                    None if self.is_callable(value) => 7,
                    None => 1,
                };
                if self.jit.enabled {
                    code.note(pc.saturating_sub(1) as u32, 1 << at);
                }
                self.push(Value::string(names[at].raw()));
            }
            Instr::Void => {
                self.pop();
                self.push(Value::UNDEFINED);
            }
            Instr::Inc | Instr::Dec if self.peek(0).is_bigint() => {
                code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                let value = self.pop();
                let one = crate::heap::bigint::BigInt::from_i64(1);
                let current = self.bigint_of(value);
                let stepped = if matches!(instr, Instr::Inc) {
                    current.add(&one)
                } else {
                    current.sub(&one)
                };
                let made = self.new_bigint(&stepped);
                self.push(made);
            }
            Instr::Inc | Instr::Dec => {
                let value = self.pop();
                if !value.is_number() {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                // The coercion belongs to the step, so an unwanted `i++` is three instructions.
                let value = if value.is_number() {
                    value
                } else {
                    self.to_numeric(value)?
                };
                if value.is_bigint() {
                    let one = crate::heap::bigint::BigInt::from_i64(1);
                    let current = self.bigint_of(value);
                    let stepped = if matches!(instr, Instr::Inc) {
                        current.add(&one)
                    } else {
                        current.sub(&one)
                    };
                    let made = self.new_bigint(&stepped);
                    self.push(made);
                    return Ok(Step::Next);
                }
                let one = if matches!(instr, Instr::Inc) {
                    1.0
                } else {
                    -1.0
                };
                self.push(Value::number(value.as_number() + one));
            }
            Instr::RequireCoercible => {
                let value = self.peek(0);
                if value.is_nullish() {
                    let error = self.not_destructurable(value);
                    return Err(error);
                }
            }
            Instr::ToPropertyKey => {
                let value = self.pop();
                // The object under the key is checked first, before the key's `toString` can run.
                let base = self.peek(0);
                // What compiled code bets on is a primitive key for an object, note anything else.
                if value.is_object() || !base.is_object() {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                self.require_coercible(base, value, Access::Read)?;
                let key = self.to_property_key(value)?;
                let as_value = Self::key_to_value(key);
                self.push(as_value);
            }
            Instr::ToStringOp => {
                let value = self.pop();
                let text = self.to_js_string(value)?;
                self.push(text);
            }
            // A template literal's parts joined in one pass, falling back on `add`.
            Instr::Concat(count) => {
                let start = self.stack_top - count as usize;
                let joined = self.concat_values(start, count as usize)?;
                self.stack_top = start;
                self.push(joined);
            }
            Instr::ToObject => {
                let value = self.pop();
                let object = self.to_object(value)?;
                self.push(Value::object(object.raw()));
            }

            // control flow
            Instr::Jump(target) => return Ok(Step::Jump(target)),
            Instr::JumpIfTrue(target) | Instr::JumpIfFalse(target) => {
                let value = self.pop();
                let truthy = self.to_boolean(value);
                if truthy == matches!(instr, Instr::JumpIfTrue(_)) {
                    return Ok(Step::Jump(target));
                }
            }
            // The fused comparison, where the fast path could not do it, a string against a string,
            // or an object with a `valueOf` that has to run.
            Instr::JumpIfLt(target)
            | Instr::JumpIfLe(target)
            | Instr::JumpIfGt(target)
            | Instr::JumpIfGe(target)
            | Instr::JumpIfNotLt(target)
            | Instr::JumpIfNotLe(target)
            | Instr::JumpIfNotGt(target)
            | Instr::JumpIfNotGe(target) => {
                let right = self.pop();
                let left = self.pop();
                let seen = operand_kinds(left, right);
                if seen != 0 {
                    code.note(pc.saturating_sub(1) as u32, seen);
                }
                let holds = match instr {
                    Instr::JumpIfLt(_) => self.is_less_than(left, right, true)?.unwrap_or(false),
                    Instr::JumpIfGt(_) => self.is_less_than(right, left, false)?.unwrap_or(false),
                    Instr::JumpIfLe(_) => !self.is_less_than(right, left, false)?.unwrap_or(true),
                    Instr::JumpIfGe(_) => !self.is_less_than(left, right, true)?.unwrap_or(true),
                    // The same four again, each jumping when its comparison does not hold. The
                    // comparison itself is the same one, only what is done with the answer differs.
                    Instr::JumpIfNotLt(_) => {
                        !self.is_less_than(left, right, true)?.unwrap_or(false)
                    }
                    Instr::JumpIfNotGt(_) => {
                        !self.is_less_than(right, left, false)?.unwrap_or(false)
                    }
                    Instr::JumpIfNotLe(_) => self.is_less_than(right, left, false)?.unwrap_or(true),
                    _ => self.is_less_than(left, right, true)?.unwrap_or(true),
                };
                if holds {
                    return Ok(Step::Jump(target));
                }
            }
            Instr::JumpIfTrueElsePop(target) | Instr::JumpIfFalseElsePop(target) => {
                let value = self.peek(0);
                let truthy = self.to_boolean(value);
                if truthy == matches!(instr, Instr::JumpIfTrueElsePop(_)) {
                    return Ok(Step::Jump(target));
                }
                self.pop();
            }
            Instr::JumpIfNullishElsePop(target) => {
                if self.peek(0).is_nullish() {
                    self.pop();
                } else {
                    return Ok(Step::Jump(target));
                }
            }
            Instr::JumpIfNullish(target) => {
                if self.peek(0).is_nullish() {
                    self.pop();
                    return Ok(Step::Jump(target));
                }
            }
            Instr::JumpIfStrictEq(target) | Instr::JumpIfNotStrictEq(target) => {
                let right = self.pop();
                let left = self.pop();
                let same = self.strict_equals(left, right);
                if same == matches!(instr, Instr::JumpIfStrictEq(_)) {
                    return Ok(Step::Jump(target));
                }
            }
            // The discriminant stays for the statement's own `Pop`, as the chain leaves it.
            Instr::Switch(index) => {
                let jumps = &code.switches[index as usize];
                if jumps.bindings.is_empty() {
                    return Ok(Step::Jump(jumps.target(self.peek(0))));
                }
            }

            // exceptions
            Instr::Throw => {
                let value = self.pop();
                // Where it was thrown, for a report of it should nothing catch it, an error says
                // where it was made, any other value only here (`crate::host::report`).
                if let Some(frame) = self.frames.last() {
                    let (code, at) = (frame.code, frame.pc.saturating_sub(1));
                    self.note_throw(code, at, value);
                }
                return Err(value);
            }
            Instr::TryStart { .. } | Instr::TryEnd | Instr::FinallyEnd | Instr::Nop => {}
            Instr::CountBlock(slot) => self.count_block(slot),
            // A statement under a debugger, or a `debugger;` statement.
            Instr::Debugger(keyword) => {
                let frame = self.frames.last().expect("a frame is running");
                let code_id = frame.code;
                // Written down before the host is handed the engine, the callback reads the stack,
                // and a frame whose position is stale would be described in the wrong place.
                self.frames.last_mut().expect("a frame is running").pc = *pc as Pc;
                if keyword {
                    self.debug_keyword();
                } else {
                    self.debug_statement(code_id, *pc as u32);
                }
                // A host that stopped the program while it was paused stops it here.
                if self.terminating {
                    return Err(Value::UNDEFINED);
                }
            }
            Instr::ThrowType(index) => {
                let message = self.constant_string(code, index);
                let text = self.strings.to_rust_string(message);
                let error = self.type_error(&text);
                return Err(error);
            }
            Instr::ThrowReference(index) => {
                let message = self.constant_string(code, index);
                let text = self.strings.to_rust_string(message);
                let error = self.reference_error(&text);
                return Err(error);
            }

            // iteration
            Instr::GetIterator(line) => {
                // What was opened, for the compiler, its layout asked before `next` may collect.
                let iterable = self.peek(0);
                let plain = self.array_shape();
                let plain_array = iterable.is_object()
                    && self
                        .objects
                        .get(ObjectId::from_raw(iterable.as_handle()))
                        .shape
                        == plain;
                self.open_iterator_at(code, line)?;
                let (iterator, next) = (self.peek(1), self.peek(0));
                let array_open = plain_array
                    && self.intrinsic_array_iterator(iterator, next).is_some()
                    && self.realm.array_iterator_shape.is_some()
                    && self
                        .objects
                        .get(ObjectId::from_raw(iterator.as_handle()))
                        .shape
                        == self.realm.array_iterator_shape;
                let seen = if array_open {
                    Code::SAW_ARRAY_STEP
                } else {
                    Code::SAW_OTHER_STEP
                };
                code.note(pc.saturating_sub(1) as u32, seen);
                self.push(Value::FALSE);
            }
            Instr::GetAsyncIterator(line) => {
                self.open_async_iterator_at(code, line)?;
                self.push(Value::FALSE);
            }
            Instr::IteratorNextRaw => {
                let next = self.peek(1);
                let iterator = self.peek(2);
                // One of the realm's async generators is asked directly, and answers this body.
                let body = self.frame().generator;
                let result =
                    match crate::builtins::asyncgen::ask_for_await(self, body, iterator, next) {
                        Some(answer) => answer,
                        None => self.call(next, iterator, &[])?,
                    };
                self.push(result);
            }
            Instr::IteratorSkip => {
                let (next, iterator) = (self.peek(1), self.peek(2));
                code.note(pc.saturating_sub(1) as u32, self.step_seen(iterator, next));
                self.note_step_classes(code, pc.saturating_sub(1) as u32, iterator, next);
                self.iterator_skip_value(iterator, next)?;
            }
            Instr::IteratorStep(done_target) => {
                if self.iterator_step()? {
                    return Ok(Step::Jump(done_target));
                }
            }
            Instr::IteratorNext(done_target) => {
                // What the step is, for the compiler.
                if self.jit.enabled {
                    let seen = self.step_seen(self.peek(2), self.peek(1));
                    code.note(pc.saturating_sub(1) as u32, seen);
                    self.note_step_classes(
                        code,
                        pc.saturating_sub(1) as u32,
                        self.peek(2),
                        self.peek(1),
                    );
                    // A program's own `next` is the site's callee, as a call's is, for the compiler
                    // to write out, the step calls it through `Engine::call`, which notes nothing.
                    let next = self.peek(1);
                    if self.jit.enabled
                        && seen == Code::SAW_OTHER_STEP
                        && next.is_object()
                        && code.note_call(pc.saturating_sub(1) as u32, next.as_handle())
                        && let Some(frame) = self.frames.last()
                    {
                        self.callees_noted(frame.code);
                    }
                }
                if self.iterator_next()? {
                    return Ok(Step::Jump(done_target));
                }
                // Past the `IteratorStep` a `for…of` pairs with its step, which is compiled code's
                // continuation of a call of `next` and has nothing left to do here.
                if matches!(code.instrs.get(*pc), Some(&Instr::IteratorStep(target)) if target == done_target)
                {
                    return Ok(Step::Jump(*pc as Pc + 1));
                }
            }
            Instr::IteratorRest => {
                let next = self.peek(1);
                let iterator = self.peek(2);
                let done = self.peek(0) == Value::TRUE;
                // Every way out leaves the iterator done, a throw too, as its own error would.
                let top = self.stack_top;
                self.stack[top - 1] = Value::TRUE;
                let array = self.iterator_rest(iterator, next, done)?;
                self.push(array);
            }
            Instr::IteratorClose => {
                let done = self.pop();
                self.pop();
                let iterator = self.pop();
                if !self.to_boolean(done) {
                    // Whether its layout has a `return` anywhere on its chain, written where the
                    // handler looks before it asks again (`Engine::h_iterator_close`).
                    let return_key = self.realm.keys.return_key;
                    self.remember_read(iterator, return_key);
                    // Off the stack already, and `return` is a program.
                    let guard = self.root(iterator);
                    let closed = self.close_iterator(iterator);
                    self.unroot(guard);
                    closed?;
                }
            }
            Instr::AsyncCloseBegin(skip) | Instr::AsyncCloseQuiet(skip) => {
                let quiet = matches!(instr, Instr::AsyncCloseQuiet(_));
                return self.in_root_scope(|engine| engine.async_close_begin(quiet, skip));
            }
            Instr::AsyncCloseCheck => {
                let result = self.pop();
                if !result.is_object() {
                    let shown = self.describe(result);
                    return self.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
                }
            }
            Instr::IteratorCloseThrow => {
                let error = self.pop();
                let done = self.pop();
                self.pop();
                let iterator = self.pop();
                if !self.to_boolean(done) {
                    // Both are rooted, since closing the iterator runs its `return`.
                    let guard = self.root(error);
                    self.root(iterator);
                    self.close_iterator_quietly(iterator);
                    self.unroot(guard);
                }
                return Err(error);
            }
            Instr::ForInStart => {
                let value = self.pop();
                let (array, own_only) = self.for_in_names_of(value)?;
                // The subject stays on the stack too, the names were collected up front, and a name
                // the body deletes before its turn comes is not visited.
                self.push(value);
                self.push(Value::object(array.raw()));
                self.push(Value::int(0));
                // What this walk may assume (`Engine::for_in`), noted after the pushes keep it
                // rooted.
                self.note_for_in(value, own_only, array);
            }
            Instr::ForInNext(done_target) => {
                if self.for_in_next()? {
                    return Ok(Step::Jump(done_target));
                }
            }

            // functions
            Instr::Closure(index) => {
                let Constant::Function(body) = code.constants[index as usize] else {
                    return self.throw_type("this constant is not a function");
                };
                let scope = self.frame().scope;
                let function = self.make_closure(body, scope);
                self.push(Value::object(function.raw()));
            }
            Instr::NewRegExp(index) => {
                // A literal builds a fresh regular expression each time, its compiled pattern
                // shared.
                let Constant::RegExp { ref compiled, .. } = code.constants[index as usize] else {
                    return self.throw_type("this constant is not a regular expression");
                };
                let value = self
                    .new_regexp_from(compiled_pattern(compiled), &code.constants[index as usize])?;
                self.push(value);
            }
            Instr::DirectEvalSpread(strict_here) => {
                let list = self.pop();
                let receiver = self.pop();
                let callee = self.pop();
                let array = ObjectId::from_raw(list.as_handle());
                let length = self.length_of(array)?;
                // A root scope of its own, the interpreter is not behind a native-call boundary, so
                // what the gathering roots would otherwise stay rooted for the rest of the run.
                let value = self.in_root_scope(|engine| {
                    let mut args = Vec::with_capacity(length as usize);
                    for index in 0..length {
                        let key = engine.index_key(index);
                        let item = engine.get(array, key)?;
                        engine.push_rooted(&mut args, item);
                    }
                    engine.direct_eval(callee, receiver, code, *pc, strict_here, &args)
                })?;
                self.push(value);
            }
            Instr::DirectEval(operand) => {
                let (argc, strict_here) = (
                    operand & !Instr::EVAL_STRICT,
                    operand & Instr::EVAL_STRICT != 0,
                );
                let base = self.stack_top - argc as usize;
                let args: Vec<Value> = self.stack[base..self.stack_top].to_vec();
                self.stack_top = base;
                let receiver = self.pop();
                let callee = self.pop();
                let value = self.direct_eval(callee, receiver, code, *pc, strict_here, &args)?;
                self.push(value);
            }
            Instr::ObjectRest => {
                // `{a, ...rest}`, the operands rooted while each property's getter runs.
                let taken = self.pop();
                let source = self.pop();
                let guard = self.root(source);
                self.root(taken);
                let rest = self.object_rest(source, taken);
                self.unroot(guard);
                self.push(rest?);
            }
            Instr::Yield => {
                self.pending.value = self.pop();
                return Ok(Step::Yield(crate::generator::Suspend::Yield));
            }
            Instr::YieldResult => {
                self.pending.value = self.pop();
                return Ok(Step::Yield(crate::generator::Suspend::YieldResult));
            }
            Instr::Await => {
                self.pending.value = self.pop();
                return Ok(Step::Yield(crate::generator::Suspend::Await));
            }
            Instr::GeneratorStart => {
                self.pending.value = Value::UNDEFINED;
                return Ok(Step::Yield(crate::generator::Suspend::Start));
            }
            Instr::ResumeCheck(on_return) => {
                // The sent value is on the stack. How it was sent decides what happens to it.
                let mode = self.take_resume_mode();
                match mode {
                    crate::generator::Resume::Throw => {
                        let thrown = self.pop();
                        return Err(thrown);
                    }
                    // `return(v)` unwinds from the `yield` through `on_return`, running its
                    // `finally`.
                    crate::generator::Resume::Return if on_return != Pc::MAX => {
                        return Ok(Step::Jump(on_return));
                    }
                    _ => {}
                }
            }
            Instr::ImportCall { argc, phase } => {
                let options = if argc == 2 {
                    self.pop()
                } else {
                    Value::UNDEFINED
                };
                let specifier = self.pop();
                let referrer = self.module_of_code(self.frame().code);
                let value = self.dynamic_import(referrer, specifier, options, phase);
                self.push(value);
            }
            Instr::ImportMeta => {
                let module = self.module_of_code(self.frame().code);
                let value = self.import_meta(module)?;
                self.push(value);
            }
            Instr::ResumeIgnore => {
                // The resumed value is discarded either way, only a rejection is kept from
                // throwing.
                self.set_resume_mode(crate::generator::Resume::Next);
            }
            Instr::DelegateCall(base_slot) => {
                let mode = self.stack[base + base_slot as usize];
                let sent = self.stack[base + base_slot as usize + 1];
                let next = self.peek(1);
                let iterator = self.peek(2);
                match mode.as_int_unchecked() {
                    // A normal resume, ask the inner iterator for the next value, noted, for the
                    // compiler, where that is a generator's own `next`.
                    0 => {
                        let generator = self.intrinsic_generator(iterator, next);
                        let seen = if generator.is_some() {
                            Code::SAW_GENERATOR_STEP
                        } else {
                            Code::SAW_OTHER_STEP
                        };
                        code.note(pc.saturating_sub(1) as u32, seen);
                        // A generator stepped by its own `next` is resumed here as the built-in
                        // would.
                        let result = match generator {
                            Some(generator) => {
                                let rooted = self.roots.len();
                                let resumed = self.resume_generator(
                                    generator,
                                    sent,
                                    crate::generator::Resume::Next,
                                );
                                self.roots.truncate(rooted);
                                let (value, why) = resumed?;
                                if why == crate::generator::Suspend::YieldResult {
                                    value
                                } else {
                                    self.iter_result(value, why == crate::generator::Suspend::Done)
                                }
                            }
                            None => self.call(next, iterator, &[sent])?,
                        };
                        self.push(result);
                        self.push(Value::int(crate::bytecode::DELEGATE_STEP));
                    }
                    // A `return`, hand it to the inner iterator, or, if it has none, finish here.
                    1 => {
                        let key = self.realm.keys.return_key;
                        let method = self.get_on_value(iterator, key)?;
                        if method.is_undefined() || method.is_null() {
                            self.push(sent);
                            self.push(Value::int(crate::bytecode::DELEGATE_FINISH));
                        } else {
                            if !self.is_callable(method) {
                                let site = self.default_call_site(method);
                                return self.throw_type_error(Message::CalledNonCallable, &[&site]);
                            }
                            let result = self.call(method, iterator, &[sent])?;
                            self.push(result);
                            self.push(Value::int(crate::bytecode::DELEGATE_STEP_RETURN));
                        }
                    }
                    // A `throw`, hand it on. An iterator with no `throw` is a `TypeError`, but it
                    // is closed first, which is why this reports rather than throwing.
                    _ => {
                        let key = self.key("throw");
                        let method = self.get_on_value(iterator, key)?;
                        if method.is_undefined() || method.is_null() {
                            self.push(Value::UNDEFINED);
                            self.push(Value::int(crate::bytecode::DELEGATE_NO_THROW));
                        } else {
                            if !self.is_callable(method) {
                                let site = self.default_call_site(method);
                                return self.throw_type_error(Message::CalledNonCallable, &[&site]);
                            }
                            let result = self.call(method, iterator, &[sent])?;
                            self.push(result);
                            self.push(Value::int(crate::bytecode::DELEGATE_STEP));
                        }
                    }
                }
            }
            Instr::DelegateResult(done_target) => {
                let result = self.pop();
                if !result.is_object() {
                    let shown = self.describe(result);
                    return self.throw_type_error(Message::IteratorResultNotAnObject, &[&shown]);
                }
                let object = ObjectId::from_raw(result.as_handle());
                let done_key = self.realm.keys.done;
                let done = self.get(object, done_key)?;
                let finished = self.to_boolean(done);
                if finished {
                    let value_key = self.realm.keys.value;
                    let value = self.get(object, value_key)?;
                    self.push(value);
                    return Ok(Step::Jump(done_target));
                }
                // Not done, an async generator hands the value on, having already waited for it. A
                // sync one hands the whole object on and never looks inside.
                if code.flags.contains(CodeFlags::ASYNC) {
                    let value_key = self.realm.keys.value;
                    let value = self.get(object, value_key)?;
                    self.push(value);
                } else {
                    self.push(result);
                }
            }
            Instr::DelegateResume(base_slot) => {
                let sent = self.pop();
                let mode = match self.take_resume_mode() {
                    crate::generator::Resume::Next => 0,
                    crate::generator::Resume::Return => 1,
                    crate::generator::Resume::Throw => 2,
                };
                self.stack[base + base_slot as usize] = Value::int(mode);
                self.stack[base + base_slot as usize + 1] = sent;
            }
            Instr::TemplateObject(index) => {
                let code_id = self.frame().code;
                let value = self.template_object(code, code_id, index)?;
                self.push(value);
            }
            Instr::SetFunctionName(index) => {
                let value = self.peek(0);
                if value.is_object() {
                    let name = self.constant_string(code, index);
                    self.name_function(ObjectId::from_raw(value.as_handle()), name)?;
                }
            }
            Instr::InferClassName(index) => {
                let class = self.peek(0);
                if class.is_object() {
                    let name = self.constant_string(code, index);
                    self.keep_inferred_name(ObjectId::from_raw(class.as_handle()), name);
                }
            }
            Instr::NameLikeCallee => {
                let value = self.peek(0);
                if value.is_object() {
                    let callee = self.frame().function;
                    let key = self.realm.keys.name;
                    let name = if callee.is_none() {
                        Value::string(self.strings.empty().raw())
                    } else {
                        self.get(callee, key)?
                    };
                    let object = ObjectId::from_raw(value.as_handle());
                    let property = Property::data(name, Attributes::CONFIGURABLE);
                    self.define_own_property(object, key, property)?;
                }
            }
            Instr::NameFromKey(kind) => {
                let value = self.peek(0);
                let key = self.peek(1);
                if value.is_object() {
                    self.name_from_key(ObjectId::from_raw(value.as_handle()), key, kind)?;
                }
            }
            Instr::GetHome => {
                let home = self.current_home();
                self.push(if home.is_none() {
                    Value::UNDEFINED
                } else {
                    Value::object(home.raw())
                });
            }
            Instr::GetSuperBase => {
                let home = self.pop();
                let base = self.super_base(home)?;
                self.push(base);
            }
            // The lookup starts above the home object. The *receiver* is `this`, on top, so a
            // getter found up there runs against the instance and not against the prototype.
            Instr::GetPropSuper(index) => {
                let this = self.pop();
                let base = self.pop();
                let key = self.site_key(code, index);
                let value = self.get_super(base, key, this)?;
                self.push(value);
            }
            Instr::GetElemSuper => {
                let this = self.pop();
                let key_value = self.pop();
                let base = self.pop();
                self.root(this);
                self.root(base);
                self.root(key_value);
                let key = self.to_property_key(key_value)?;
                let value = self.get_super(base, key, this)?;
                self.push(value);
            }
            Instr::SetPropSuper(index) => {
                let this = self.pop();
                let value = self.pop();
                let base = self.pop();
                let key = self.site_key(code, index);
                self.set_super(base, key, value, this, code.strict_at(*pc - 1))?;
                self.push(value);
            }
            Instr::SetElemSuper => {
                let this = self.pop();
                let value = self.pop();
                let key_value = self.pop();
                let base = self.pop();
                self.root(this);
                self.root(base);
                self.root(key_value);
                self.root(value);
                let key = self.to_property_key(key_value)?;
                self.set_super(base, key, value, this, code.strict_at(*pc - 1))?;
                self.push(value);
            }
            Instr::GetSuperConstructor => {
                let function = self.peek(0);
                let parent = self.super_constructor(function)?;
                self.push(parent);
            }
            Instr::SuperCall(argc) => {
                let new_target = self.pop();
                let base = self.stack_top - argc as usize;
                // A JavaScript parent constructor is entered in the chain, its answer where it was.
                let parent = self.stack[base - 1];
                if new_target != self.stack[base - 2] {
                    code.note(pc.saturating_sub(1) as u32, Code::SAW_OTHER);
                }
                self.root(new_target);
                if let Some(this) = self.super_this_in_chain(parent, new_target)? {
                    self.reserve(1);
                    for n in (0..argc as usize).rev() {
                        self.stack[base + n + 1] = self.stack[base + n];
                    }
                    self.stack[base] = this;
                    self.stack_top += 1;
                    return Ok(self.enter(base + 1, argc as usize, new_target));
                }
                let args: Vec<Value> = self.stack[base..self.stack_top].to_vec();
                self.stack_top = base;
                let parent = self.pop();
                let instance = self.super_call(parent, &args, new_target)?;
                self.push(instance);
            }
            Instr::SuperCallSpread => {
                let new_target = self.pop();
                let array = self.pop();
                let parent = self.pop();
                self.root(new_target);
                self.root(parent);
                let args = self.spread_arguments(array);
                self.arguments_fit(args.len())?;
                let instance = self.super_call(parent, &args, new_target)?;
                self.push(instance);
            }
            Instr::BindThis => {
                let instance = self.peek(0);
                if !self.frame().this.is_empty() {
                    return self.throw_reference_error(Message::SuperAlreadyCalled, &[]);
                }
                self.frame_mut().this = instance;
            }
            Instr::BindThisVar { depth, index } => {
                let instance = self.peek(0);
                let scope = self.scope_at(depth);
                if !self.scopes.get(scope).values[index as usize].is_empty() {
                    return self.throw_reference_error(Message::SuperAlreadyCalled, &[]);
                }
                self.scopes.get_mut(scope).values[index as usize] = instance;
            }
            Instr::BindThisImplicit => {
                let instance = self.peek(0);
                self.bind_implicit_this(instance)?;
            }
            Instr::InitializeInstance => {
                let instance = self.pop();
                let function = self.pop();
                // Only a function has fields, and a cache may hand anything here.
                if !function.is_object() {
                    self.push(instance);
                    return Ok(Step::Next);
                }
                let function = ObjectId::from_raw(function.as_handle());
                self.root(instance);
                self.install_private_methods(function, instance)?;
                self.push(instance);
                // The fields' initializer entered in the chain, its answer discarded.
                let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
                    return Ok(Step::Next);
                };
                let initializer = self.functions.get(state).initializer;
                if initializer.is_none() {
                    return Ok(Step::Next);
                }
                let at = self.stack_top;
                self.push(Value::object(initializer.raw()));
                self.push(instance);
                return Ok(self.enter(at + 2, 0, Value::DISCARD));
            }
            Instr::GetGlobalThis => {
                let this = self.realm.global_this;
                self.push(this);
            }
            Instr::GetImplicit(index) => {
                let value = self.implicit_binding(code, index)?;
                self.push(value);
            }
            Instr::GetThis => {
                let this = self.this_value();
                if this.is_empty() {
                    return self.throw_reference_error(Message::SuperNotCalled, &[]);
                }
                self.push(this);
            }
            Instr::GetNewTarget => {
                let target = self.frame().new_target;
                self.push(if target.is_mark() {
                    Value::UNDEFINED
                } else {
                    target
                });
            }
            Instr::GetArguments => {
                let value = self.build_arguments();
                self.push(value);
            }
            Instr::GetCallee => {
                let function = self.frame().function;
                self.push(Value::object(function.raw()));
            }
            Instr::SetArguments => {
                let value = self.pop();
                // Never empty afterwards, so the object is never built again, the name means this
                // for the rest of the call.
                let value = if value.is_empty() {
                    Value::UNDEFINED
                } else {
                    value
                };
                self.frame_mut().arguments = value;
            }
            Instr::GetArg(index) => {
                let frame = self.frame();
                let (args_base, argc) = (frame.args_base, frame.argc as usize);
                let value = if (index as usize) < argc {
                    self.stack[args_base + index as usize]
                } else {
                    Value::UNDEFINED
                };
                self.push(value);
            }
            Instr::RestArgs(from) => {
                let frame = self.frame();
                let (args_base, argc) = (frame.args_base, frame.argc as usize);
                let mut values = Vec::new();
                for n in from as usize..argc {
                    values.push(self.stack[args_base + n]);
                }
                let array = self.new_array(values);
                self.push(Value::object(array.raw()));
            }
            Instr::MakeClassPair => {
                let constructor = self.pop();
                let heritage = self.pop();
                let scope = self.frame().scope;
                let at = self.frame().pc.saturating_sub(1);
                let (class, prototype) =
                    self.make_class_pair(code, at, constructor, heritage, scope)?;
                self.push(class);
                self.push(prototype);
            }
            Instr::NewPrivateName(index) => {
                let name = self.new_private_name(code, index);
                self.push(name);
            }
            Instr::DefineField(kind) => {
                let value = self.pop();
                let key = self.pop();
                // The pair is `ctor proto`, and stays for the members after.
                let prototype = self.peek(0);
                let constructor = self.peek(1);
                self.define_class_field(constructor, prototype, kind, key, value);
            }
            Instr::SetInitializer => {
                let initializer = self.pop();
                let prototype = self.peek(0);
                let class = ObjectId::from_raw(self.peek(1).as_handle());
                self.set_initializer(class, prototype, initializer);
            }
            Instr::GetInitializer => {
                let function = self
                    .frames
                    .last()
                    .map_or(ObjectId::NONE, |frame| frame.function);
                let initializer = match *self.objects.get(function).data() {
                    ObjectData::Function { state, .. } if !function.is_none() => {
                        self.functions.get(state).initializer
                    }
                    _ => ObjectId::NONE,
                };
                self.push(if initializer.is_none() {
                    Value::UNDEFINED
                } else {
                    Value::object(initializer.raw())
                });
            }
            Instr::FieldKey(n) => {
                let function = self
                    .frames
                    .last()
                    .map_or(ObjectId::NONE, |frame| frame.function);
                let key = self.field_key(function, n);
                self.push(key);
            }
            Instr::DefinePrivate(index) => {
                let value = self.pop();
                let name = self.pop();
                let object = self.field_target(self.peek(0))?;
                self.define_private_field(code, index, object, name, value)?;
            }
            Instr::GetPrivate(index) => {
                let name = self.pop();
                let object = self.pop();
                self.read_private(code, index, object, name)?;
            }
            Instr::GetThisPrivate { depth, index, site } => {
                let this = self.this_value();
                if this.is_empty() {
                    return self.throw_reference_error(Message::SuperNotCalled, &[]);
                }
                let scope = self.scope_at(depth);
                let (scope, index) = self.follow_link(scope, u32::from(index));
                let name = self.scopes.get(scope).values[index as usize];
                self.read_private(code, u32::from(site), this, name)?;
            }
            Instr::SetPrivate(index) => {
                let value = self.pop();
                let name = self.pop();
                let object = self.pop();
                if object.is_object() {
                    let id = ObjectId::from_raw(object.as_handle());
                    let entry = code.caches.line(index as usize);
                    if entry.learned == Learned::Slot
                        && entry.holder.is_none()
                        && self.line_stores(entry, value)
                        && entry.shape == self.objects.get(id).shape
                        && entry.key == Self::private_key(name)
                    {
                        self.objects.get_mut(id).set_slot(entry.slot, value);
                        self.push(value);
                        return Ok(Step::Next);
                    }
                }
                self.set_private(object, name, value)?;
                if object.is_object() {
                    let key = Self::private_key(name);
                    self.learn_site(code, index, object, key);
                }
                self.push(value);
            }
            Instr::HasPrivate(index) => {
                let name = self.pop();
                let object = self.pop();
                // `#x in 0` is a `TypeError`, not `false`, a private name is a brand check, and
                // there is nothing on a primitive for it to have found.
                if !object.is_object() {
                    let (key, shown) = (
                        self.describe_key(Self::private_key(name)),
                        self.describe(object),
                    );
                    return self.throw_type_error(Message::InvalidInOperatorUse, &[&key, &shown]);
                }
                let key = Self::private_key(name);
                let target = ObjectId::from_raw(object.as_handle());
                // A layout the name's line found it in has it, as a read of the name trusts.
                let entry = code.caches.line(index as usize);
                if entry.learned == Learned::Slot
                    && entry.holder.is_none()
                    && entry.key == key
                    && entry.shape == self.objects.get(target).shape
                {
                    self.push(Value::bool(true));
                    return Ok(Step::Next);
                }
                self.check_private_access(target)?;
                let answer = self.ordinary_own_property(target, key).is_some();
                self.learn_private_in(code, index, target, key, answer);
                self.push(Value::bool(answer));
            }
            Instr::DeferStatic(slot) => {
                let held = self.pop();
                let key = self.pop();
                let constructor = self.peek(1);
                let base = self.frame().base;
                let list = self.stack[base + slot as usize];
                self.defer_static(constructor, list, key, held)?;
            }
            Instr::RunStatics(slot) => {
                let constructor = self.peek(1);
                let base = self.frame().base;
                let list = self.stack[base + slot as usize];
                self.run_statics(constructor, list)?;
            }
            Instr::SetHome(depth) => {
                let function = self.peek(0);
                let home = self.peek(depth as usize);
                if home.is_object() {
                    self.set_home_object(function, ObjectId::from_raw(home.as_handle()));
                }
            }
            Instr::DefineMethod(kind) => {
                let function = self.pop();
                let key = self.pop();
                let target = self.peek(0);
                self.define_method(kind, target, key, function)?;
            }

            // not yet
            other => {
                let message = format!("this instruction is not implemented yet: {other:?}");
                return self.throw_type(&message);
            }
        }
        let _ = pc;
        Ok(Step::Next)
    }
}

impl Engine {
    /// Whether a `var` written here becomes a property of the global object.
    ///
    /// For an ordinary script, always. For a direct `eval`, only when the function it was called
    /// from is not there, an `eval` inside a function declares into *that* function.
    pub(super) fn declares_globally(&self, code: &Code) -> bool {
        if !code.flags.contains(CodeFlags::EVAL) {
            return true;
        }
        let Some(frame) = self.frames.last() else {
            return true;
        };
        let mut scope = frame.scope;
        while scope.is_some() && !self.scopes.get(scope).variable_environment() {
            scope = self.scopes.get(scope).parent;
        }
        scope.is_none()
    }

    /// `CreateGlobalFunctionBinding`.
    ///
    /// A non-configurable property keeps its attributes and takes only the new value.
    pub(super) fn create_global_function(
        &mut self,
        global: ObjectId,
        key: PropertyKey,
        value: Value,
        code: &Code,
    ) -> JsResult<()> {
        let existing = self.get_own_property(global, key)?;
        if existing.is_none_or(|property| property.attributes.is_configurable()) {
            let property = Property::data(value, global_var_attributes(code));
            self.define_own_property(global, key, property)?;
        } else {
            let descriptor = crate::ops::property::Descriptor {
                value: Some(value),
                ..crate::ops::property::Descriptor::default()
            };
            self.define_property_from_descriptor(global, key, &descriptor)?;
            self.set(global, key, value)?;
        }
        Ok(())
    }
}

/// The pattern a regular expression literal compiled to, where asked before.
#[inline(always)]
pub(crate) fn compiled_pattern(compiled: &std::sync::atomic::AtomicU32) -> Option<u32> {
    let held = compiled.load(std::sync::atomic::Ordering::Relaxed);
    (held != Constant::NOT_COMPILED).then_some(held)
}

/// The attributes of what a `var` or hoisted function declares on the global object.
///
/// A script's is permanent, an `eval`'s configurable, so `delete` can undo it.
pub(super) fn global_var_attributes(code: &Code) -> Attributes {
    let ordinary = Attributes::WRITABLE.with(Attributes::ENUMERABLE);
    if code.flags.contains(CodeFlags::EVAL) {
        ordinary.with(Attributes::CONFIGURABLE)
    } else {
        ordinary
    }
}

/// `%`, which is not Rust's `%` for the infinite and zero cases.
#[inline(always)]
pub(crate) fn js_remainder(x: f64, y: f64) -> f64 {
    if x.is_nan() || y.is_nan() || x.is_infinite() || y == 0.0 {
        return f64::NAN;
    }
    if y.is_infinite() || x == 0.0 {
        return x;
    }
    whole_remainder(x, y).unwrap_or_else(|| library_remainder(x, y))
}

/// The remainder of two positive integers below 2^53 held as doubles, exact.
///
/// Cheaper than the library's `fmod`, which loops over the exponents' difference.
#[inline(always)]
pub(super) fn whole_remainder(x: f64, y: f64) -> Option<f64> {
    const WHOLE: i64 = 1 << 53;
    // A cast saturates and takes `NaN` to zero, neither passes the comparisons.
    let (dividend, divisor) = (x as i64, y as i64);
    let whole = dividend > 0
        && divisor > 0
        && dividend < WHOLE
        && divisor < WHOLE
        && dividend as f64 == x
        && divisor as f64 == y;
    whole.then(|| (dividend % divisor) as f64)
}

/// C's `fmod`, out of line, so the integer short cut is not paid twice.
#[inline(never)]
pub(super) fn library_remainder(x: f64, y: f64) -> f64 {
    x % y
}

/// `%` of two doubles, C's `fmod` exactly, callable from compiled code.
#[rockjumper_jit::jit_abi]
pub(crate) fn js_fmod(x: f64, y: f64) -> f64 {
    whole_remainder(x, y).unwrap_or_else(|| library_remainder(x, y))
}

/// `**` and `Math.pow`, unlike Rust's `powf` for `NaN ** 0` and `1 ** NaN`.
///
/// C-callable, so that a compiled body can call it.
#[rockjumper_jit::jit_abi]
pub(crate) fn js_pow(x: f64, y: f64) -> f64 {
    if y.is_nan() {
        return f64::NAN;
    }
    if y == 0.0 {
        return 1.0;
    }
    if x.abs() == 1.0 && y.is_infinite() {
        return f64::NAN;
    }
    // A square is one rounding of the exact product, which the system's `pow` misses for about
    // one integer in a hundred past 2^26, `113735349 ** 2`.
    if y == 2.0 {
        return x * x;
    }
    power(x, y)
}

/// The system's `pow`.
#[cfg(not(all(windows, target_arch = "aarch64")))]
#[inline(always)]
fn power(x: f64, y: f64) -> f64 {
    x.powf(y)
}

/// fdlibm's `pow`, as the wasm targets' standard library has it.
///
/// Windows' C runtime on arm64 answers some powers a bit off and flushes a subnormal one to zero,
/// `0.5 ** 1024` to `0`.
#[cfg(all(windows, target_arch = "aarch64"))]
#[inline(always)]
fn power(x: f64, y: f64) -> f64 {
    libm::pow(x, y)
}

#[cfg(test)]
mod prepared_callback_tests {

    use super::*;

    #[test]
    fn callback_preparation_admits_only_ordinary_javascript() {
        let mut engine = Engine::new();
        for source in [
            "(function(value) { return value + 1; })",
            "(function(value) { 'use strict'; return value + 1; })",
            // An arrow too, whose `this` and `new.target` come from the metadata.
            "value => value + 1",
        ] {
            let callee = engine.eval(source).unwrap();
            assert!(engine.prepare_callback(callee).js.is_some(), "{source}");
        }
        for source in [
            "(class {})",
            "(function*(value) { yield value; })",
            "(async function(value) { return value; })",
            "Math.abs",
            "(function(value) { return value; }).bind(null)",
            "new Proxy(function(value) { return value; }, {})",
        ] {
            let callee = engine.eval(source).unwrap();
            assert!(engine.prepare_callback(callee).js.is_none(), "{source}");
        }
    }

    #[test]
    fn prepared_callback_roots_its_actual_function_and_captured_values() {
        for interpreted in [true, false] {
            let mut engine = Engine::new();
            engine.set_compiling(!interpreted);
            engine.stress_jit(1);
            let callee = engine.eval(r"
                (function() {
                    var state = { total: 7 };
                    return function(value) {
                        if (arguments.callee !== arguments[2] || arguments.length !== 3 || this !== globalThis)
                            throw new Error('callback activation');
                        state.total += value;
                        return state.total;
                    };
                })()
            ").unwrap();
            // No JavaScript binding holds this function. The native-operation root is what
            // keeps its identity, code and captured object alive across both collections.
            let callback = engine.prepare_callback(callee);
            assert!(callback.js.is_some());
            engine.stress_gc(1);
            let base = engine.stack_top;
            for (input, expected) in [(3, 10), (4, 14)] {
                engine.collect();
                let result = engine
                    .call_prepared_callback(
                        &callback,
                        Value::NULL,
                        &[Value::int(input), Value::UNDEFINED, callee],
                    )
                    .unwrap();
                assert_eq!(result, Value::int(expected));
                assert_eq!(engine.stack_top, base);
            }
            // Invocation-time limits can change after preparation and still reject the call
            // without leaving its argument packet or a frame visible to the caller.
            let frames = engine.frames.len();
            engine.set_max_call_depth(frames);
            engine
                .call_prepared_callback(&callback, Value::NULL, &[Value::int(1)])
                .expect_err("the call depth limit rejects the call");
            assert_eq!((engine.stack_top, engine.frames.len()), (base, frames));
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn prepared_callback_enters_compiled_code_with_its_actual_captured_scope() {
        let mut engine = Engine::new();
        engine.set_compiling(true);
        engine.stress_jit(1);
        let callee = engine
            .eval(
                r"
            function makePrepared(state) {
                return function(value) { state.total += value; return state.total; };
            }
            var warmPrepared = makePrepared({total: 0});
            for (var warm = 0; warm < 1500; warm++) [1].map(warmPrepared);
            makePrepared({total: 40});
        ",
            )
            .unwrap();
        assert!(
            engine.jit_counters().entered > 0,
            "synchronous callback warmup compiled a body"
        );
        let roots = engine.roots.len();
        let base = engine.stack_top;
        let frames = engine.frames.len();
        let realm = engine.realm_index;
        let result = engine
            .in_root_scope(|engine| {
                // The new closure has no JavaScript binding. This operation owns its root.
                let callback = engine.prepare_callback(callee);
                let actual = callback.js.expect("ordinary captured callback");
                let warm = engine.eval("warmPrepared")?;
                let warmed = engine
                    .prepare_callback(warm)
                    .js
                    .expect("ordinary warmed callback");
                assert_eq!(actual.code, warmed.code);
                assert!(actual.scope.is_some());
                assert_ne!(actual.scope, warmed.scope);
                engine.stress_gc(1);
                engine.collect();
                let compiled = engine.jit_counters().entered;
                // There is no JavaScript call inside this body. An increased counter therefore
                // proves this one prepared invocation completed through the compiled entry.
                let result =
                    engine.call_prepared_callback(&callback, Value::UNDEFINED, &[Value::int(2)])?;
                assert!(
                    engine.jit_counters().entered > compiled,
                    "prepared callback completed in compiled code"
                );
                Ok(result)
            })
            .unwrap();
        // Compiled arithmetic may return an untagged double for the same Number value.
        assert!(
            engine.same_value(result, Value::int(42)),
            "prepared result: {result:?}"
        );
        assert_eq!(engine.roots.len(), roots);
        assert_eq!(
            (engine.stack_top, engine.frames.len(), engine.realm_index),
            (base, frames, realm)
        );
    }

    #[test]
    fn prepared_callback_restores_the_callers_realm_on_success_and_throw() {
        let mut engine = Engine::new();
        let remote = engine.create_realm();
        let callee = engine.in_realm(remote, |engine| {
            engine
                .eval(
                    r"
            (function(value) {
                if (value < 0) throw value;
                return this === globalThis ? value + 1 : 0;
            })
        ",
                )
                .unwrap()
        });
        let callback = engine.prepare_callback(callee);
        assert!(callback.js.is_some());
        engine.stress_gc(1);
        engine.collect();
        let realm = engine.realm_index;
        let base = engine.stack_top;
        assert_eq!(
            engine.call_prepared_callback(&callback, Value::NULL, &[Value::int(9)]),
            Ok(Value::int(10))
        );
        assert_eq!((engine.realm_index, engine.stack_top), (realm, base));
        assert_eq!(
            engine.call_prepared_callback(&callback, Value::NULL, &[Value::int(-1)]),
            Err(Value::int(-1))
        );
        assert_eq!((engine.realm_index, engine.stack_top), (realm, base));
    }

    #[test]
    fn prepared_array_callbacks_preserve_observable_iteration_semantics() {
        const SOURCE: &str = r"// What prepared array callbacks must still let a program observe.
function check(condition, message) { if (!condition) throw new Error(message); }
var mapped = [1, 2, 3].map(function(value, index, array) {
  'use strict';
  check(this === 7 && arguments.length === 3 && array.length === 3, 'map arguments');
  return value + index;
}, 7);
check(mapped.join() === '1,3,5', 'map result');
check(mapped.filter(function(value) { return value > 1; }).join() === '3,5', 'filter');
check(mapped.reduce(function(total, value) { return total + value; }, 0) === 9, 'reduce');
check(mapped.reduceRight(function(total, value) { return total * 10 + value; }, 0) === 531, 'reduceRight');

var receivers = [1, 2].map(function() { return this; }, 7);
check(receivers[0] !== receivers[1] && receivers[0].valueOf() === 7 && receivers[1].valueOf() === 7,
  'sloppy primitive receivers must be fresh');
var identities = [];
function identify(value, index, array) {
  identities.push(arguments.callee === identify && arguments.length === 3 && arguments[2] === array);
  return value;
}
[1, 2].forEach(identify);
check(identities.join() === 'true,true', 'actual function identity');

var trace = [];
var source = [1, 2];
source.constructor = { [Symbol.species]: function(length) {
  trace.push('species:' + length);
  return new Array(length);
} };
Object.defineProperty(source, '0', { get: function() { trace.push('get:0'); return 3; } });
var result = source.map(function(value, index) { trace.push('call:' + index); return value * 2; });
check(trace.join() === 'species:2,get:0,call:0,call:1' && result.join() === '6,4', 'species/getter order');
class NoCall {}
check([].map(NoCall).length === 0 && [].reduce(NoCall, 8) === 8, 'empty class callback');
var visited = false;
var classSource = { length: 1, get 0() { visited = true; return 1; } };
try { Array.prototype.map.call(classSource, NoCall); throw new Error('class callback accepted'); }
catch (error) { check(error instanceof TypeError && visited, 'class error order'); }

var changing = [1, , 3];
var changed = changing.map(function(value, index, array) {
  if (index === 0) { array[1] = 2; delete array[2]; array.push(4); }
  return value * 2;
});
check(changed.length === 3 && changed[0] === 2 && changed[1] === 4 && !(2 in changed), 'mutations and holes');
var predicateTrace = [];
check([1, 2, 3].some(function(value) { predicateTrace.push(value); return value === 2; }), 'some');
check(predicateTrace.join() === '1,2', 'some stops');
check([1, 2].every(function(value) { return value > 0; }), 'every');
var searchTrace = [];
check([, 2].findIndex(function(value, index) { searchTrace.push(index); return value === 2; }) === 1,
  'findIndex');
check(searchTrace.join() === '0,1', 'find visits holes');
check([1, 2, 3].findLast(function(value) { return value < 3; }) === 2, 'findLast');

var nested = [1, 2].map(function(extra) {
  return [1, 2].reduce(function(total, value) { return total + value + extra; }, 0);
});
check(nested.join() === '5,7', 'recursive callback entry');
var thrown = { token: 73 };
var caught;
try { [1, 2].map(function(value) { if (value === 2) throw thrown; return value; }); }
catch (error) { caught = error; }
check(caught === thrown, 'throw identity');

var proxyCalls = 0;
var revocable = Proxy.revocable(function(value) { return value + 1; }, {
  apply: function(target, receiver, args) {
    proxyCalls++;
    revocable.revoke();
    return Reflect.apply(target, receiver, args);
  }
});
try { [1, 2].map(revocable.proxy); throw new Error('revoked callback accepted'); }
catch (error) { check(error instanceof TypeError && proxyCalls === 1, 'proxy invocation checks'); }
check([1, 2].map(function(prefix, value) { return prefix + value; }.bind(null, 7)).join() === '8,9', 'bound callback');
check([-1, -2].map(Math.abs).join() === '1,2', 'native callback');
var arrowOwner = { value: 9, run: function() { return [1].map(value => this.value + value); } };
check(arrowOwner.run()[0] === 10, 'arrow receiver');
var generatorCalls = 0;
var generator = [1].map(function*(value) { generatorCalls++; yield value + 1; })[0];
check(generatorCalls === 0 && generator.next().value === 2 && generatorCalls === 1, 'generator callback');
var asyncCalls = 0;
var promise = [1].map(async function(value) { asyncCalls++; return value + 1; })[0];
check(promise instanceof Promise && asyncCalls === 1, 'async callback');

var typed = new Uint32Array([1, 2, 3]);
var typedMap = typed.map(function(value, index, array) {
  check(arguments.length === 3 && array === typed, 'typed callback arguments');
  return value + index;
});
check(typedMap.join() === '1,3,5', 'typed map');
check(typedMap.filter(function(value) { return value > 1; }).join() === '3,5', 'typed filter');
check(typedMap.reduce(function(total, value) { return total + value; }, 0) === 9, 'typed reduce');
check(typedMap.reduceRight(function(total, value) { return total * 10 + value; }, 0) === 531, 'typed reduceRight');
check(new Uint8Array().map(NoCall).length === 0, 'empty typed class callback');
'ok';
";
        for interpreted in [true, false] {
            let mut engine = Engine::new();
            engine.set_compiling(!interpreted);
            engine.stress_jit(1);
            engine.stress_gc(1);
            let roots = engine.roots.len();
            assert_eq!(
                engine.eval_to_string(SOURCE).unwrap().trim_matches('"'),
                "'ok'"
            );
            assert_eq!(
                engine.roots.len(),
                roots,
                "native boundaries release callback roots"
            );
        }
    }
}

#[cfg(test)]
mod native_call_roots_tests {
    use std::cell::{Cell, RefCell};

    use crate::heap::bigint::BigInt;
    use crate::heap::object::{ObjectId, PropertyKey};
    use crate::value::Value;
    use crate::{Engine, JsResult};

    #[test]
    fn script_completions_survive_collecting_microtasks_on_success_and_throw() {
        for jit in [false, true] {
            for throwing in [false, true] {
                for (expression, expected) in [
                    ("({stamp: 29})", "{ stamp: 29 }"),
                    ("['completion', ' value'].join('')", "'completion value'"),
                ] {
                    let mut engine = Engine::new();
                    engine.set_compiling(jit);
                    engine.stress_jit(1);
                    engine.stress_gc(1);
                    engine.define_host_function("collectCompletion", 0, |engine, _, _| {
                        engine.collect();
                        Ok(Value::UNDEFINED)
                    });
                    let source = format!(
                        "Promise.resolve().then(function () {{ collectCompletion(); }}); {}{};",
                        if throwing { "throw " } else { "" },
                        expression,
                    );
                    let roots = engine.roots.len();
                    let before = engine.collections;
                    let result = engine.eval_to_string(&source);
                    if throwing {
                        assert_eq!(result.unwrap_err(), expected);
                    } else {
                        assert_eq!(result, Ok(expected.to_string()));
                    }
                    assert!(engine.collections > before);
                    assert_eq!(
                        engine.roots.len(),
                        roots,
                        "the checkpoint must release its completion root"
                    );
                }
            }
        }
    }

    thread_local! {
        // These test observations are deliberately not engine roots. Each getter checks
        // the engine's own published root contract before it is allowed to collect.
        static ACCUMULATOR: Cell<(usize, usize, u8, usize, i32)> = const { Cell::new((0, 0, 0, 0, 0)) };
        static PACKET: RefCell<(usize, Vec<Value>, u8, Value, usize)> =
            const { RefCell::new((0, Vec::new(), 0, Value::UNDEFINED, 0)) };
    }

    fn collecting_element(engine: &mut Engine, _: Value, _: &[Value]) -> JsResult {
        let (slot, end, kind, seen, start) = ACCUMULATOR.with(Cell::get);
        assert_eq!(
            engine.roots.len(),
            end,
            "fixed operation roots with one replaceable accumulator slot"
        );
        let accumulator = engine.roots[slot];
        match kind {
            0 => {
                assert!(accumulator.is_object());
                let key = engine.key("n");
                let actual = engine.get(ObjectId::from_raw(accumulator.as_handle()), key)?;
                assert!(engine.same_value(actual, Value::int(start + seen as i32)));
            }
            1 => assert_eq!(engine.to_rust_string(accumulator)?, "1".repeat(seen)),
            2 => {
                assert!(accumulator.is_bigint());
                assert_eq!(
                    engine.to_rust_string(accumulator)?,
                    (start + seen as i32).to_string()
                );
            }
            _ => unreachable!(),
        }
        // Fail safely on a missing or stale slot before running the collector.
        engine.collect();
        assert_eq!(engine.roots[slot], accumulator);
        ACCUMULATOR.with(|state| state.set((slot, end, kind, seen + 1, start)));
        Ok(Value::int(1))
    }

    fn collecting_input(engine: &mut Engine) -> ObjectId {
        let input = engine.new_array_of_length(3);
        engine.root_object(input);
        for index in 0..3 {
            let getter = engine.make_native("get element", 0, collecting_element);
            engine
                .define_accessor(
                    input,
                    PropertyKey::Index(index),
                    Value::object(getter.raw()),
                    true,
                    true,
                )
                .unwrap();
        }
        input
    }

    #[test]
    fn reducers_hold_current_object_string_and_bigint_across_collecting_reads() {
        for interpreted in [true, false] {
            for method in ["reduce", "reduceRight"] {
                for (kind, callback, initial, expected) in [
                    (
                        0,
                        "(function (acc, value) { return {n: acc.n + value}; })",
                        "({n: 0})",
                        "3",
                    ),
                    (
                        1,
                        "(function (acc, value) { return acc + value; })",
                        "''",
                        "111",
                    ),
                    (
                        2,
                        "(function (acc, value) { return acc + BigInt(value); })",
                        "0n",
                        "3",
                    ),
                ] {
                    let mut engine = Engine::new();
                    engine.set_compiling(!interpreted);
                    engine.stress_jit(1);
                    engine
                        .in_root_scope(|engine| {
                            use rockjumper_jit::abi::operation::{
                                ARRAY_OPERATION_VALUES, ArrayOperationSlot,
                            };
                            let callback = engine.eval(callback)?;
                            engine.root(callback);
                            let reduce = engine.eval(&format!("Array.prototype.{method}"))?;
                            engine.root(reduce);
                            let initial = engine.eval(initial)?;
                            engine.root(initial);
                            let input = collecting_input(engine);
                            let roots = engine.roots.len();
                            let stack = engine.stack_top;
                            ACCUMULATOR.with(|state| {
                                state.set((
                                    roots + ArrayOperationSlot::Result as usize,
                                    roots + ARRAY_OPERATION_VALUES,
                                    kind,
                                    0,
                                    0,
                                ));
                            });
                            let result = engine.call(
                                reduce,
                                Value::object(input.raw()),
                                &[callback, initial],
                            )?;
                            assert_eq!(ACCUMULATOR.with(Cell::get).3, 3);
                            assert_eq!(
                                engine.roots.len(),
                                roots,
                                "native return releases its accumulator slot"
                            );
                            assert_eq!(engine.stack_top, stack);
                            engine.root(result);
                            engine.collect();
                            let result = if kind == 0 {
                                let key = engine.key("n");
                                engine.get(ObjectId::from_raw(result.as_handle()), key)?
                            } else {
                                result
                            };
                            assert_eq!(engine.to_rust_string(result)?, expected);
                            Ok(())
                        })
                        .unwrap();
                }
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn reducer_roots_results_of_actual_compiled_callbacks_before_collection() {
        let mut engine = Engine::new();
        engine.stress_jit(1);
        engine
            .eval(
                r"
            function rootedReduce(acc, value) { return {n: acc.n + value}; }
            for (let warm = 0; warm < 1500; warm++) [1].reduce(rootedReduce, {n: 0});
        ",
            )
            .unwrap();
        assert!(engine.jit_counters().entered > 0);
        engine
            .in_root_scope(|engine| {
                use rockjumper_jit::abi::operation::{ARRAY_OPERATION_VALUES, ArrayOperationSlot};
                let callback = engine.eval("rootedReduce")?;
                engine.root(callback);
                let reduce = engine.eval("Array.prototype.reduce")?;
                engine.root(reduce);
                let initial = engine.eval("({n: 40})")?;
                engine.root(initial);
                let input = collecting_input(engine);
                let roots = engine.roots.len();
                ACCUMULATOR.with(|state| {
                    state.set((
                        roots + ArrayOperationSlot::Result as usize,
                        roots + ARRAY_OPERATION_VALUES,
                        0,
                        0,
                        40,
                    ));
                });
                let compiled = engine.jit_counters().entered;
                let result =
                    engine.call(reduce, Value::object(input.raw()), &[callback, initial])?;
                // The getters are native and this callback contains no calls. These completions
                // belong to the three actual callback activations, not a warmed outer function.
                assert!(engine.jit_counters().entered >= compiled + 3);
                assert_eq!(ACCUMULATOR.with(Cell::get).3, 3);
                assert_eq!(engine.roots.len(), roots);
                let key = engine.key("n");
                let actual = engine.get(ObjectId::from_raw(result.as_handle()), key)?;
                assert!(engine.same_value(actual, Value::int(43)));
                Ok(())
            })
            .unwrap();
    }

    fn inspect_apply_lookup(engine: &mut Engine, _: Value, _: &[Value]) -> JsResult {
        let (mode, trap) = PACKET.with(|state| {
            let mut state = state.borrow_mut();
            let (base, values, mode, trap, visits) = &mut *state;
            assert!(engine.stack_top >= *base + values.len());
            assert_eq!(
                &engine.stack[*base..*base + values.len()],
                values.as_slice()
            );
            *visits += 1;
            (*mode, *trap)
        });
        if mode == 3 {
            let callee = PACKET.with(|state| state.borrow().1[0]);
            let object = ObjectId::from_raw(callee.as_handle());
            let captured = engine.proxy_of(object).expect("callable proxy");
            let held = &engine.roots[engine.roots.len() - 2..];
            assert_eq!(
                held,
                &[
                    Value::object(captured.target.raw()),
                    Value::object(captured.handler.raw()),
                ],
                "captured state has its own operation roots before revocation"
            );
            engine.revoke_proxy(object);
        }
        // Both the packet and any detached call state are verified before collection.
        engine.collect();
        if mode == 1 {
            engine.throw_type("apply lookup failed")
        } else {
            Ok(if mode == 2 { Value::UNDEFINED } else { trap })
        }
    }

    fn inspect_apply_arguments(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
        let expected = PACKET.with(|state| state.borrow().1.clone());
        assert_eq!(args[1], expected[1]);
        let list = ObjectId::from_raw(args[2].as_handle());
        for (index, value) in expected[2..].iter().enumerate() {
            assert_eq!(engine.get(list, PropertyKey::Index(index as u32))?, *value);
        }
        Ok(Value::int(37))
    }

    #[test]
    fn proxy_lookup_sees_full_call_packet_and_common_exit_restores_it() {
        for mode in [0, 1, 2, 3] {
            let mut engine = Engine::new();
            engine
                .in_root_scope(|engine| {
                    let trap = engine.make_native("apply", 3, inspect_apply_arguments);
                    let trap = Value::object(trap.raw());
                    engine.root(trap);
                    let handler = engine.new_ordinary_object();
                    engine.root_object(handler);
                    engine.getter(handler, "apply", inspect_apply_lookup);
                    let key = engine.key("packetHandler");
                    engine.define_builtin(engine.realm.global, key, Value::object(handler.raw()));
                    let error_proto = engine.eval("TypeError.prototype")?;
                    let proxy =
                        engine.eval("new Proxy(function () { return 37; }, packetHandler)")?;
                    let this = Value::object(engine.new_ordinary_object().raw());
                    let text = engine.string_value("packet-only string");
                    let integer = engine.new_bigint(&BigInt::from_i64(123));
                    let object = Value::object(engine.new_ordinary_object().raw());
                    let base = engine.stack_top;
                    let roots = engine.roots.len();
                    let frames = engine.frames.len();
                    let realm = engine.realm.global;
                    PACKET.with(|state| {
                        *state.borrow_mut() = (
                            base,
                            vec![proxy, this, text, integer, object],
                            mode,
                            trap,
                            0,
                        );
                    });
                    let result = engine.call(proxy, this, &[text, integer, object]);
                    assert_eq!(PACKET.with(|state| state.borrow().4), 1);
                    assert_eq!(engine.stack_top, base);
                    assert_eq!(
                        engine.roots.len(),
                        roots,
                        "operation roots end on every result"
                    );
                    assert_eq!(engine.frames.len(), frames);
                    assert_eq!(engine.realm.global, realm);
                    if mode == 1 {
                        let error = result.unwrap_err();
                        let actual =
                            engine.get_prototype_of(ObjectId::from_raw(error.as_handle()))?;
                        assert_eq!(actual.raw(), error_proto.as_handle());
                    } else {
                        assert!(engine.same_value(result?, Value::int(37)));
                    }
                    PACKET.with(|state| {
                        *state.borrow_mut() = (0, Vec::new(), 0, Value::UNDEFINED, 0);
                    });
                    Ok(())
                })
                .unwrap();
        }
    }
}

#[cfg(test)]
mod leaf_getter_tests {

    use super::*;

    #[test]
    fn guarded_getter_reads_share_current_values_and_keep_call_limits() {
        let mut engine = Engine::new();
        // Its premise is where collections fall, which `ROCKJUMPER_GC_STRESS` puts at every
        // allocation.
        if engine.stressing_gc() {
            return;
        }
        engine.set_compiling(false);
        let getter = engine
            .eval(
                r"
            globalThis.subject = {a: 0, b: 0, c: 0, value: {answer: 42}};
            globalThis.getter = function() { return this.value; };
            for (let i = 0; i < 8; i++) getter.call(subject);
            getter
        ",
            )
            .unwrap();
        let receiver = engine.eval("subject").unwrap();
        let expected = engine.eval("subject.value").unwrap();
        assert_eq!(
            engine.leaf_getter_value(getter, receiver),
            Some(expected),
            "the body must reach the guarded leaf path"
        );
        assert_eq!(engine.call_getter(getter, receiver).unwrap(), expected);
        let other = engine
            .eval("globalThis.other = {value: 83, extra: true}; other.value; other")
            .unwrap();
        assert_eq!(
            engine.leaf_getter_value(getter, other),
            Some(Value::int(83)),
            "shared data cases cover another receiver layout"
        );
        engine.set_max_call_depth(0);
        assert!(
            engine.call_getter(getter, receiver).is_err(),
            "leaf calls retain the invocation limit"
        );
        engine.set_max_call_depth(12000);
        engine.stress_gc(1);
        engine.gc_pending = true;
        assert_eq!(
            engine.leaf_getter_value(getter, receiver),
            Some(expected),
            "a pending stress collection reads the leaf too, its safepoint holding what it read"
        );
        let collections = engine.collections;
        assert_eq!(engine.call_getter(getter, receiver).unwrap(), expected);
        assert!(engine.collections > collections);
        engine.eval("subject.value = 'new value'; 0").unwrap();
        let value = engine.call_getter(getter, receiver).unwrap();
        assert_eq!(engine.to_rust_string(value).unwrap(), "new value");
    }

    #[test]
    fn getter_leaves_observe_receivers_overrides_and_inner_property_changes() {
        let source = r"
            class Box {
                constructor(value) { this.value = value; }
                get read() { return this.value; }
                get self() { return this; }
                get yes() { return true; }
                get integer() { return 42; }
                get number() { return 1.25; }
                get text() { return 'leaf'; }
                get big() { return 123n; }
                get nil() { return null; }
                get missing() { return undefined; }
                get empty() { }
                get fresh() { return []; }
            }
            function read(box) { return box.read; }
            const box = new Box(1), other = new Box(2);
            for (let i = 0; i < 600; i++) {
                if (read(i & 1 ? box : other) !== (i & 1 ? 1 : 2) || box.self !== box
                    || !box.yes || box.integer !== 42 || box.number !== 1.25 || box.text !== 'leaf'
                    || box.big !== 123n || box.nil !== null || box.missing !== undefined
                    || box.empty !== undefined || box.fresh === box.fresh) throw new Error('leaf value');
            }
            if (Reflect.get(box, 'read', other) !== 2 || Reflect.get(box, 'self', null) !== null) throw new Error('receiver');
            let hits = 0;
            Object.defineProperty(box, 'value', {configurable: true, get() { hits++; return {answer: hits}; }});
            if (read(box).answer !== 1 || read(box).answer !== 2 || hits !== 2) throw new Error('nested accessor');
            Object.defineProperty(box, 'value', {value: 'changed', writable: true, configurable: true});
            if (read(box) !== 'changed') throw new Error('data restored');
            delete box.value;
            Box.prototype.value = 'inherited';
            if (read(box) !== 'inherited') throw new Error('prototype data');
            Box.prototype.value = 'updated';
            if (read(box) !== 'updated') throw new Error('prototype update');
            Object.defineProperty(Box.prototype, 'value', {get() { hits++; return 73; }, configurable: true});
            if (read(box) !== 73 || hits !== 3) throw new Error('prototype accessor');
            const proxy = new Proxy(other, {get(target, key, receiver) {
                if (key === 'value') { hits++; return 81; }
                return Reflect.get(target, key, receiver);
            }});
            if (Reflect.get(other, 'read', proxy) !== 81 || hits !== 4) throw new Error('proxy receiver');
            const revoked = Proxy.revocable(other, {}); revoked.revoke();
            let threw = false;
            try { Reflect.get(other, 'read', revoked.proxy); } catch (e) { threw = e instanceof TypeError; }
            if (!threw) throw new Error('revoked receiver');
            Object.defineProperty(Box.prototype, 'read', {get() { return 99; }});
            if (read(other) !== 99) throw new Error('getter replacement');
            true
        ";
        for mode in 0..4 {
            let mut engine = Engine::new();
            engine.set_compiling(mode != 0);
            if mode == 2 {
                engine.stress_gc(1);
                engine.stress_jit(1);
            }
            if mode == 3 {
                engine.stress_jit(1);
            }
            assert_eq!(engine.eval_to_string(source).unwrap(), "true");
        }
    }

    #[test]
    fn getter_leaves_preserve_special_call_kinds_and_parameter_effects() {
        let source = r"
            let hits = 0;
            const receiver = {value: 7};
            const obj = {};
            const ordinary = function() { return this.value; };
            const arrow = (() => { const make = function() { return () => this.value; }; return make.call({value: 31}); })();
            const getters = [
                function(x = ++hits) { return this.value; },
                ordinary.bind({value: 23}), arrow,
                function*() { return this.value; },
                async function() { return this.value; },
                class CannotCall { }
            ];
            for (let i = 0; i < 200; i++) {
                for (let j = 0; j < getters.length; j++) {
                    Object.defineProperty(obj, 'x', {get: getters[j], configurable: true});
                    if (j === 5) {
                        let threw = false;
                        try { Reflect.get(obj, 'x', receiver); } catch (e) { threw = e instanceof TypeError; }
                        if (!threw) throw new Error('class call');
                        continue;
                    }
                    const value = Reflect.get(obj, 'x', receiver);
                    if (j === 0 && value !== 7 || j === 1 && value !== 23 || j === 2 && value !== 31
                        || j === 3 && value.next().value !== 7 || j === 4 && !(value instanceof Promise)) throw new Error('call kind');
                }
            }
            if (hits !== 200) throw new Error('parameter side effect');
            const sloppy = Function('return this');
            Object.defineProperty(obj, 'x', {get: sloppy, configurable: true});
            if (Reflect.get(obj, 'x', null) !== globalThis || Reflect.get(obj, 'x', 3).valueOf() !== 3) throw new Error('boxing');
            true
        ";
        for stress in [false, true] {
            let mut engine = Engine::new();
            engine.stress_jit(1);
            if stress {
                engine.stress_gc(1);
            }
            assert_eq!(engine.eval_to_string(source).unwrap(), "true");
        }
    }

    #[test]
    fn a_getter_read_without_an_activation_keeps_its_receiver_through_the_safepoint() {
        // A `for…of` asks a result's `done` through such a getter, and the call's safepoint came
        // with the result held only by the caller. A collection there freed the result whose
        // `value` was read next.
        for (stress, turns) in [(false, 300_000), (true, 300)] {
            let mut engine = Engine::new();
            engine.set_compiling(false);
            if stress {
                engine.stress_gc(1);
            }
            let sum = engine
                .eval_to_string(&format!(
                    "const it = {{ [Symbol.iterator]() {{ return {{ next() {{ return {{ get done() {{ return false; }}, value: 1 }}; }} }}; }} }};\
                     let turns = 0, sum = 0;\
                     for (const v of it) {{ sum += v; if (++turns >= {turns}) break; }}\
                     String(sum)"
                ))
                .unwrap();
            assert_eq!(sum.trim_matches('\''), turns.to_string(), "stress {stress}");
        }
    }

    #[test]
    fn getter_leaves_keep_foreign_call_realms() {
        let mut engine = Engine::new();
        let remote = engine.create_realm();
        let getter = engine
            .in_realm(remote, |engine| {
                engine.eval("globalThis.getter = function() { return true; }; getter")
            })
            .unwrap();
        let receiver = Value::object(engine.new_ordinary_object().raw());
        let realm = engine.realm_index;
        assert_eq!(engine.leaf_getter_value(getter, receiver), None);
        assert_eq!(engine.call_getter(getter, receiver).unwrap(), Value::TRUE);
        assert_eq!(engine.realm_index, realm);
    }
}

/// What a bitwise, ordering or non-`+` arithmetic operator's operands say about its site.
///
/// Nothing for two numbers, [`Code::SAW_ODDBALL`] where only oddballs join them.
///
/// [`Code::SAW_ODDBALL`]: crate::bytecode::Code::SAW_ODDBALL
pub(super) fn operand_kinds(left: Value, right: Value) -> u8 {
    crate::observations::operands(left, right)
}

/// Up to four arguments in room of the call's own, one store each, no `memcpy`.
#[inline(always)]
pub(super) fn few_arguments(passed: &[Value]) -> [Value; 4] {
    let at = |n: usize| passed.get(n).copied().unwrap_or(Value::UNDEFINED);
    [at(0), at(1), at(2), at(3)]
}
