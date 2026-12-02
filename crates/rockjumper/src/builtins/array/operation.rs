// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shared kernel that runs and resumes callback array methods, such as `map` and `reduce`.
//!
//! Each completed action publishes the next phase before a fallback can run, so a saved read,
//! callback or write finishes without redoing an earlier action.

use rockjumper_jit::abi::operation::{
    ARRAY_OPERATION_VALUES, ArrayOperationFrame, ArrayOperationKind as Kind,
    ArrayOperationPhase as Phase, ArrayOperationSlot as Slot, HAS_ACCUMULATOR, PRIVATE_OUTPUT,
    SKIPPED_ELEMENT,
};

use crate::heap::object::ObjectId;
use crate::message::Message;
use crate::runtime::ArraySpeciesResult;
use crate::vm::PreparedCallback;
use crate::{Engine, JsResult, RootGuard, Value};

/// This state is owned by one root scope. It contains no arena borrow or code pointer.
#[derive(Debug)]
struct Operation {
    frame: ArrayOperationFrame,
    roots: [RootGuard; ARRAY_OPERATION_VALUES],
    callback: PreparedCallback,
}

impl Operation {
    fn prepare<const KIND: usize>(
        engine: &mut Engine,
        this: Value,
        args: &[Value],
    ) -> JsResult<Self> {
        let kind = match KIND {
            0 => Kind::ForEach,
            1 => Kind::Map,
            2 => Kind::Filter,
            3 => Kind::Reduce,
            4 => Kind::ReduceRight,
            _ => unreachable!("unknown array operation"),
        };
        let source = super::this_array_like(engine, this)?;
        let mut frame = ArrayOperationFrame {
            values: [Value::UNDEFINED.bits(); ARRAY_OPERATION_VALUES],
            length: 0,
            cursor: 0,
            kept: 0,
            realm: engine.realm_index,
            kind,
            phase: Phase::Read,
            flags: 0,
        };
        frame.values[Slot::Source as usize] = Value::object(source.raw()).bits();
        frame.values[Slot::Callback as usize] = Engine::arg(args, 0).bits();
        frame.values[Slot::Receiver as usize] = if KIND >= 3 {
            Value::UNDEFINED
        } else {
            Engine::arg(args, 1)
        }
        .bits();
        if KIND >= 3 && args.len() > 1 {
            frame.values[Slot::Result as usize] = args[1].bits();
            frame.flags |= HAS_ACCUMULATOR;
        }
        // Root the wrapper/source before length access, which may call a getter and collect.
        let roots = frame.values.map(|bits| engine.root(Value::from_bits(bits)));
        frame.length = engine.length_of(source)?;
        let callee = Value::from_bits(frame.values[Slot::Callback as usize]);
        if !engine.is_callable(callee) {
            return Err(super::callback_not_callable(engine, callee));
        }
        let callback = engine.prepare_rooted_callback(callee);
        let mut operation = Self {
            frame,
            roots,
            callback,
        };
        let output = match KIND {
            1 => Some(engine.array_species_result(source, operation.frame.length)?),
            2 => Some(
                engine
                    .array_species_result(source, 0)?
                    .in_kind_of(engine, source),
            ),
            _ => None,
        };
        if let Some(output) = output {
            operation.set(engine, Slot::Output, Value::object(output.object().raw()));
            if output.is_private() {
                operation.frame.flags |= PRIVATE_OUTPUT;
            }
        }
        Ok(operation)
    }

    #[inline]
    fn value(&self, slot: Slot) -> Value {
        Value::from_bits(self.frame.values[slot as usize])
    }

    #[inline]
    fn set(&mut self, engine: &mut Engine, slot: Slot, value: Value) {
        self.frame.values[slot as usize] = value.bits();
        engine.replace_root(self.roots[slot as usize], value);
    }

    #[inline]
    fn source(&self) -> ObjectId {
        ObjectId::from_raw(self.value(Slot::Source).as_handle())
    }

    #[inline]
    fn index<const KIND: usize>(&self) -> u64 {
        if KIND == 4 {
            self.frame.length - 1 - self.frame.cursor
        } else {
            self.frame.cursor
        }
    }

    #[inline]
    fn advance<const KIND: usize>(&mut self, engine: &mut Engine) {
        self.frame.cursor += 1;
        self.set(engine, Slot::Input, Value::UNDEFINED);
        if KIND < 3 {
            self.set(engine, Slot::Result, Value::UNDEFINED);
        }
        self.frame.phase = Phase::Read;
    }

    /// Past the holes after one, where none can answer for anything ([`Engine::element_from`]).
    ///
    /// A hole only skips its position, so passing many at once is the same walk, and the next
    /// element is looked for again after every callback, which may have made or removed one.
    #[inline]
    fn pass_holes<const KIND: usize>(&mut self, engine: &Engine) {
        let length = self.frame.length;
        if self.frame.cursor >= length {
            return;
        }
        let index = self.index::<KIND>();
        self.frame.cursor = if KIND == 4 {
            engine
                .element_down_from(self.source(), index)
                .map_or(length, |at| length - 1 - at)
        } else {
            engine.element_from(self.source(), index, length)
        };
    }

    /// `HasProperty` and `Get` complete before the call is published.
    ///
    /// Holes and a fold's seed complete a position without the callback, storage reloaded at every
    /// read.
    #[inline]
    fn read<const KIND: usize>(&mut self, engine: &mut Engine) -> JsResult<bool> {
        debug_assert_eq!(
            self.frame.phase,
            Phase::Read,
            "the operation reads only in its read phase"
        );
        engine.count_step()?;
        self.frame.phase = Phase::Reading;
        let source = self.source();
        let index = self.index::<KIND>();
        let value = engine.element_at(source, index);
        let Some(value) = value? else {
            self.frame.flags |= SKIPPED_ELEMENT;
            self.advance::<KIND>(engine);
            self.pass_holes::<KIND>(engine);
            return Ok(false);
        };
        if KIND >= 3 && self.frame.flags & HAS_ACCUMULATOR == 0 {
            self.set(engine, Slot::Result, value);
            self.frame.flags |= HAS_ACCUMULATOR;
            self.advance::<KIND>(engine);
            return Ok(false);
        }
        self.set(engine, Slot::Input, value);
        self.frame.phase = Phase::Call;
        Ok(true)
    }

    #[inline]
    fn call<const KIND: usize>(&mut self, engine: &mut Engine) -> JsResult<()> {
        debug_assert_eq!(
            self.frame.phase,
            Phase::Call,
            "the operation calls only in its call phase"
        );
        self.frame.phase = Phase::Calling;
        let source = self.value(Slot::Source);
        let input = self.value(Slot::Input);
        let index = Value::from(self.index::<KIND>());
        let result = if KIND >= 3 {
            engine.call_prepared_callback(
                &self.callback,
                Value::UNDEFINED,
                &[self.value(Slot::Result), input, index, source],
            )?
        } else {
            engine.call_prepared_callback(
                &self.callback,
                self.value(Slot::Receiver),
                &[input, index, source],
            )?
        };
        self.set(engine, Slot::Result, result);
        self.frame.phase = Phase::Write;
        Ok(())
    }

    #[inline]
    fn write<const KIND: usize>(&mut self, engine: &mut Engine) -> JsResult<()> {
        debug_assert_eq!(
            self.frame.phase,
            Phase::Write,
            "the operation writes only in its write phase"
        );
        self.frame.phase = Phase::Writing;
        if KIND == 1 || KIND == 2 && engine.to_boolean(self.value(Slot::Result)) {
            let output = ArraySpeciesResult::from_operation(
                ObjectId::from_raw(self.value(Slot::Output).as_handle()),
                self.frame.flags & PRIVATE_OUTPUT != 0,
            );
            let index = if KIND == 1 {
                self.index::<KIND>()
            } else {
                self.frame.kept
            };
            let value = self.value(if KIND == 1 { Slot::Result } else { Slot::Input });
            output.create_data_property(engine, index, value)?;
            if KIND == 2 {
                self.frame.kept += 1;
            }
        }
        self.advance::<KIND>(engine);
        Ok(())
    }

    fn finish<const KIND: usize>(&mut self, engine: &mut Engine) -> JsResult {
        let result = match KIND {
            1 | 2 => {
                let output = self.value(Slot::Output);
                if KIND == 1 && self.frame.flags & SKIPPED_ELEMENT == 0 {
                    engine
                        .objects
                        .get_mut(ObjectId::from_raw(output.as_handle()))
                        .pack_full_run();
                }
                output
            }
            3 | 4 if self.frame.flags & HAS_ACCUMULATOR == 0 => {
                return engine.throw_type_error(Message::ReduceNoInitial, &[]);
            }
            3 | 4 => self.value(Slot::Result),
            _ => Value::UNDEFINED,
        };
        self.set(engine, Slot::Result, result);
        self.frame.phase = Phase::Done;
        Ok(result)
    }

    /// Resumes only at a completed action boundary.
    ///
    /// A thrown read, callback or write is a terminal failure that asking again cannot repeat.
    fn resume<const KIND: usize>(&mut self, engine: &mut Engine) -> JsResult {
        let realm = engine.enter_realm(self.frame.realm);
        let result = self.resume_inner::<KIND>(engine);
        if let Err(error) = result {
            self.set(engine, Slot::Failure, error);
            self.frame.phase = Phase::Failed;
        }
        engine.enter_realm(realm);
        result
    }

    fn resume_inner<const KIND: usize>(&mut self, engine: &mut Engine) -> JsResult {
        match self.frame.phase {
            Phase::Done => return Ok(self.value(Slot::Result)),
            Phase::Failed => return Err(self.value(Slot::Failure)),
            Phase::Call => {
                self.call::<KIND>(engine)?;
                self.write::<KIND>(engine)?;
            }
            Phase::Write => self.write::<KIND>(engine)?,
            Phase::Read => {}
            Phase::Reading | Phase::Calling | Phase::Writing => {
                unreachable!("cannot replay an action still on the stack")
            }
        }
        // `KIND` is a constant, so each kind's loop is one straight read, call and write.
        while self.frame.cursor < self.frame.length {
            if self.read::<KIND>(engine)? {
                self.call::<KIND>(engine)?;
                self.write::<KIND>(engine)?;
            }
        }
        self.finish::<KIND>(engine)
    }
}

pub(super) fn start<const KIND: usize>(
    engine: &mut Engine,
    this: Value,
    args: &[Value],
) -> JsResult {
    if let Some(done) = crate::builtins::twins::instead(engine, this, args) {
        return done;
    }
    engine.in_root_scope(|engine| {
        Operation::prepare::<KIND>(engine, this, args)?.resume::<KIND>(engine)
    })
}

#[cfg(test)]
std::thread_local! {
    static TWIN_HANDOVERS: std::cell::Cell<[usize; 5]> = const { std::cell::Cell::new([0; 5]) };
    pub(in crate::builtins) static TWIN_MODE_CHECKS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Adopts an already prepared privileged loop after its callback.
///
/// All earlier validation and observable actions have completed and may not run again. The caller
/// supplies tagged words only.
pub(in crate::builtins) fn resume_twin(engine: &mut Engine, args: &[Value]) -> JsResult {
    // Native call-site functions can be inspected by stack extensions. Even a leaked/bound
    // helper used as an array callback must not be allowed to manufacture a trusted frame.
    let reentering = engine.stacks.natives.iter().any(|native| {
        native.function == engine.running_native && native.below == engine.frames.len()
    });
    let authorized = !engine.running_compiled_code()
        && !reentering
        && engine.frames.last().is_some_and(|frame| {
            let code = engine.codes.get(frame.code);
            code.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED)
                && frame
                    .pc
                    .checked_sub(1)
                    .and_then(|pc| code.instrs.get(pc as usize))
                    .is_some_and(|&instruction| {
                        crate::jit::decode::decode(instruction).iter().any(|micro| {
                            matches!(micro, crate::jit::decode::Micro::Call { argc: 10 })
                        })
                    })
        });
    let integers = [0, 5, 6, 7].into_iter().all(|index| {
        let value = Engine::arg(args, index);
        value.is_number() && {
            let number = value.as_number();
            (0.0..=9_007_199_254_740_991.0).contains(&number) && number.fract() == 0.0
        }
    });
    if !authorized || args.len() != 10 || !integers || !Engine::arg(args, 1).is_object() {
        return engine.throw_type("Invalid operation continuation");
    }
    let kind = Engine::arg(args, 0).as_number() as usize;
    let length = Engine::arg(args, 5).as_number() as u64;
    let cursor = Engine::arg(args, 6).as_number() as u64;
    if kind > 4
        || cursor > length
        || kind < 3 && cursor == length
        || matches!(kind, 1 | 2) && !Engine::arg(args, 2).is_object()
    {
        return engine.throw_type("Invalid operation continuation");
    }
    let operation = match kind {
        0 => Kind::ForEach,
        1 => Kind::Map,
        2 => Kind::Filter,
        3 => Kind::Reduce,
        4 => Kind::ReduceRight,
        _ => unreachable!("invalid privileged operation kind"),
    };
    let frame = ArrayOperationFrame {
        values: [
            Engine::arg(args, 1).bits(),
            Engine::arg(args, 2).bits(),
            Engine::arg(args, 3).bits(),
            Engine::arg(args, 4).bits(),
            Engine::arg(args, 8).bits(),
            Engine::arg(args, 9).bits(),
            Value::UNDEFINED.bits(),
        ],
        length,
        cursor,
        kept: Engine::arg(args, 7).as_number() as u64,
        realm: engine.realm_index,
        kind: operation,
        phase: if kind < 3 { Phase::Write } else { Phase::Read },
        // Privileged ArraySpeciesCreate returns a value, without a private provenance token.
        // Its writer stays generic. A twin map also preserves its original holey result kind.
        flags: if kind >= 3 {
            HAS_ACCUMULATOR
        } else if kind == 1 {
            SKIPPED_ELEMENT
        } else {
            0
        },
    };
    debug_assert!(
        frame.cursor <= frame.length,
        "the cursor never passes the length it walks"
    );
    #[cfg(test)]
    TWIN_HANDOVERS.with(|counts| {
        let mut held = counts.get();
        held[kind] += 1;
        counts.set(held);
    });
    engine.in_root_scope(|engine| {
        let roots = frame.values.map(|bits| engine.root(Value::from_bits(bits)));
        let callback =
            engine.prepare_rooted_callback(Value::from_bits(frame.values[Slot::Callback as usize]));
        let mut operation = Operation {
            frame,
            roots,
            callback,
        };
        engine.waiting_on_callbacks(|engine| match kind {
            0 => operation.resume::<0>(engine),
            1 => operation.resume::<1>(engine),
            2 => operation.resume::<2>(engine),
            3 => operation.resume::<3>(engine),
            4 => operation.resume::<4>(engine),
            _ => unreachable!(),
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn collecting_engine() -> Engine {
        let mut engine = Engine::new();
        engine.set_compiling(false);
        engine.define_host_function("collectOperation", 0, |engine, _, _| {
            engine.collect_major();
            Ok(Value::UNDEFINED)
        });
        engine
    }

    fn text(engine: &mut Engine, script: &str) -> String {
        let value = engine.eval(script).unwrap();
        engine.to_rust_string(value).unwrap()
    }

    #[test]
    fn map_write_handover_roots_result_and_never_repeats_completed_actions() {
        let mut engine = collecting_engine();
        let source = engine
            .eval(
                r"
            var events = '';
            class Source extends Array {
                static get [Symbol.species]() {
                    events += 'S';
                    return function() {
                        events += 'N';
                        return new Proxy({}, {defineProperty(target, key, descriptor) {
                            events += 'W' + key; collectOperation();
                            return Reflect.defineProperty(target, key, descriptor);
                        }});
                    };
                }
            }
            var source = new Source(2);
            Object.defineProperty(source, '0', {get() { events += 'G0'; return {n: 3}; }});
            Object.defineProperty(source, '1', {get() { events += 'G1'; return {n: 4}; }});
            function callback(value, index) {
                events += 'C' + index;
                [1].map(function(x) { collectOperation(); return x; });
                return {n: value.n * 2};
            }
            source;
        ",
            )
            .unwrap();
        let callback = engine.eval("callback").unwrap();
        let depth = engine.roots.len();
        engine
            .in_root_scope(|engine| {
                let mut operation = Operation::prepare::<1>(engine, source, &[callback])?;
                assert!(operation.read::<1>(engine)?);
                operation.call::<1>(engine)?;
                assert_eq!(operation.frame.phase, Phase::Write);
                assert_eq!(text(engine, "events"), "SNG0C0");
                engine.collect_major();
                let result = operation.resume::<1>(engine)?;
                let object = ObjectId::from_raw(result.as_handle());
                for (index, number) in [(0, 6), (1, 8)] {
                    let index_key = engine.index_key(index);
                    let value = engine.get(object, index_key)?;
                    let key = engine.key("n");
                    assert_eq!(
                        engine.get(ObjectId::from_raw(value.as_handle()), key)?,
                        Value::int(number)
                    );
                }
                assert_eq!(text(engine, "events"), "SNG0C0W0G1C1W1");
                assert_eq!(operation.resume::<1>(engine)?, result);
                assert_eq!(text(engine, "events"), "SNG0C0W0G1C1W1");
                Ok(Value::UNDEFINED)
            })
            .unwrap();
        assert_eq!(engine.roots.len(), depth);
    }

    #[test]
    fn filter_call_handover_preserves_input_and_reloads_after_shrink_and_promotion() {
        let mut engine = collecting_engine();
        let source = engine
            .eval(
                r"
            var events = '';
            var source = [{n: 1}, {n: 2}, {n: 3}];
            function callback(value, index) {
                events += 'C' + index;
                if (index === 0) {
                    source[0] = {n: 9}; source.length = 1;
                    Object.defineProperty(Array.prototype, '1', {configurable: true, get() {
                        events += 'G1'; collectOperation(); return {n: 4};
                    }});
                }
                collectOperation(); return true;
            }
            source;
        ",
            )
            .unwrap();
        let callback = engine.eval("callback").unwrap();
        engine
            .in_root_scope(|engine| {
                let mut operation = Operation::prepare::<2>(engine, source, &[callback])?;
                assert!(operation.read::<2>(engine)?);
                assert_eq!(operation.frame.phase, Phase::Call);
                engine.collect_major();
                let result = operation.resume::<2>(engine)?;
                assert_eq!(text(engine, "events"), "C0G1C1");
                engine.eval("delete Array.prototype[1]")?;
                let output = ObjectId::from_raw(result.as_handle());
                assert_eq!(engine.length_of(output)?, 2);
                for (index, number) in [(0, 1), (1, 4)] {
                    let index_key = engine.index_key(index);
                    let value = engine.get(output, index_key)?;
                    let key = engine.key("n");
                    assert_eq!(
                        engine.get(ObjectId::from_raw(value.as_handle()), key)?,
                        Value::int(number)
                    );
                }
                Ok(Value::UNDEFINED)
            })
            .unwrap();
    }

    fn fold_handover<const KIND: usize>(expected: &str) {
        let mut engine = collecting_engine();
        let source = engine
            .eval(
                r"
            var events = '';
            var source = [{n: 1}, , {n: 3}, {n: 4}];
            function callback(accumulator, value, index) {
                events += index; collectOperation();
                return {n: accumulator.n + value.n};
            }
            source;
        ",
            )
            .unwrap();
        let callback = engine.eval("callback").unwrap();
        engine
            .in_root_scope(|engine| {
                let mut operation = Operation::prepare::<KIND>(engine, source, &[callback])?;
                assert!(!operation.read::<KIND>(engine)?); // seed, never a callback
                if KIND == 3 {
                    assert!(!operation.read::<KIND>(engine)?);
                } // hole
                assert!(operation.read::<KIND>(engine)?);
                operation.call::<KIND>(engine)?;
                engine.collect_major();
                let result = operation.resume::<KIND>(engine)?;
                let key = engine.key("n");
                assert_eq!(
                    engine.get(ObjectId::from_raw(result.as_handle()), key)?,
                    Value::int(8)
                );
                assert_eq!(text(engine, "events"), expected);
                Ok(Value::UNDEFINED)
            })
            .unwrap();
    }

    #[test]
    fn fold_handover_keeps_accumulator_and_both_original_iteration_orders() {
        fold_handover::<3>("23");
        fold_handover::<4>("20");
    }

    #[test]
    fn thrown_read_callback_and_write_are_terminal_rooted_failures() {
        for action in ["read", "call", "write"] {
            let mut engine = collecting_engine();
            let script = format!(
                r"
                var action = '{action}', events = '';
                class Source extends Array {{
                    static get [Symbol.species]() {{ return function() {{
                        return new Proxy({{}}, {{defineProperty(target, key, descriptor) {{
                            events += 'W'; collectOperation();
                            if (action === 'write') throw new Error('write');
                            return Reflect.defineProperty(target, key, descriptor);
                        }}}});
                    }}; }}
                }}
                var source = new Source(1);
                Object.defineProperty(source, '0', {{get() {{
                    events += 'G'; collectOperation();
                    if (action === 'read') throw new Error('read');
                    return {{n: 1}};
                }}}});
                function callback(value) {{
                    events += 'C'; collectOperation();
                    if (action === 'call') throw new Error('call');
                    return value;
                }}
                source;
            "
            );
            let source = engine.eval(&script).unwrap();
            let callback = engine.eval("callback").unwrap();
            engine
                .in_root_scope(|engine| {
                    let mut operation = Operation::prepare::<1>(engine, source, &[callback])?;
                    let error = operation.resume::<1>(engine).unwrap_err();
                    assert_eq!(operation.frame.phase, Phase::Failed);
                    let before = text(engine, "events");
                    engine.collect_major();
                    assert_eq!(operation.resume::<1>(engine), Err(error));
                    assert_eq!(text(engine, "events"), before);
                    let key = engine.key("message");
                    let message = engine.get(ObjectId::from_raw(error.as_handle()), key)?;
                    assert_eq!(engine.to_rust_string(message)?, action);
                    Ok(Value::UNDEFINED)
                })
                .unwrap();
        }
    }

    #[test]
    fn native_operations_release_roots_on_success_and_throw_and_distinguish_explicit_undefined() {
        let mut engine = collecting_engine();
        let source = engine
            .eval("var source = [1, , 3]; function sum(a, b) { return a + b; } source")
            .unwrap();
        let callback = engine.eval("sum").unwrap();
        let depth = engine.roots.len();
        assert_eq!(
            start::<3>(&mut engine, source, &[callback]).unwrap(),
            Value::int(4)
        );
        assert_eq!(engine.roots.len(), depth);
        let result = start::<3>(&mut engine, source, &[callback, Value::UNDEFINED]).unwrap();
        assert!(result.as_number().is_nan());
        assert_eq!(engine.roots.len(), depth);
        start::<1>(&mut engine, source, &[Value::int(1)]).expect_err("the callback throws");
        assert_eq!(engine.roots.len(), depth);
    }

    #[test]
    fn callbacks_keep_their_actual_closure_scope_and_fresh_sloppy_receiver() {
        let mut engine = collecting_engine();
        engine.set_compiling(true);
        let source = engine
            .eval(
                r"
            var armed = false, receivers = [];
            function make(offset) {
                return function(value) {
                    if (armed) { receivers.push(this); collectOperation(); }
                    return value + offset;
                };
            }
            var a = make(10), b = make(20), source = [1, 2];
            for (var i = 0; i < 1500; i++) { a(0); b(0); }
            armed = true;
            source;
        ",
            )
            .unwrap();
        for (name, expected) in [("a", "11,12"), ("b", "21,22")] {
            let callback = engine.eval(name).unwrap();
            engine
                .in_root_scope(|engine| {
                    let mut operation =
                        Operation::prepare::<1>(engine, source, &[callback, Value::int(7)])?;
                    assert!(operation.read::<1>(engine)?);
                    operation.call::<1>(engine)?;
                    engine.collect_major();
                    let result = operation.resume::<1>(engine)?;
                    let output = ObjectId::from_raw(result.as_handle());
                    let join = engine.key("join");
                    let join = engine.get(output, join)?;
                    let value = engine.call(join, result, &[])?;
                    assert_eq!(engine.to_rust_string(value)?, expected);
                    Ok(Value::UNDEFINED)
                })
                .unwrap();
        }
        assert_eq!(
            text(
                &mut engine,
                "receivers.length + ':' + receivers.every(x => typeof x === 'object' && x.valueOf() === 7) + ':' + (new Set(receivers).size)"
            ),
            "4:true:4"
        );
    }

    #[test]
    fn handover_preserves_operation_callback_and_callers_realms_on_return_and_throw() {
        let mut engine = collecting_engine();
        let source = engine.eval("[1, 2]").unwrap();
        let array_prototype = engine.eval("Array.prototype").unwrap();
        let error_prototype = engine.eval("TypeError.prototype").unwrap();
        let other = engine.create_realm_handle();
        let foreign = other.index() as u32;
        let home = engine.enter_realm(foreign);
        let callback = engine.eval("function callback(v) { if (this !== globalThis) throw 1; return v + 10; } callback").unwrap();
        engine.enter_realm(home);
        engine
            .in_root_scope(|engine| {
                let mut operation = Operation::prepare::<1>(engine, source, &[callback])?;
                assert!(operation.read::<1>(engine)?);
                operation.call::<1>(engine)?;
                engine.enter_realm(foreign);
                engine.collect_major();
                let result = operation.resume::<1>(engine)?;
                assert_eq!(engine.realm_index, foreign);
                let output = ObjectId::from_raw(result.as_handle());
                assert_eq!(
                    engine.get_prototype_of(output)?.raw(),
                    array_prototype.as_handle()
                );
                let key = engine.index_key(1);
                assert_eq!(engine.get(output, key)?, Value::int(12));
                engine.enter_realm(home);
                let empty = engine.eval("[]")?;
                let mut operation = Operation::prepare::<3>(engine, empty, &[callback])?;
                engine.enter_realm(foreign);
                let error = operation.resume::<3>(engine).unwrap_err();
                assert_eq!(engine.realm_index, foreign);
                assert_eq!(
                    engine
                        .get_prototype_of(ObjectId::from_raw(error.as_handle()))?
                        .raw(),
                    error_prototype.as_handle()
                );
                engine.enter_realm(home);
                Ok(Value::UNDEFINED)
            })
            .unwrap();
    }

    fn twin(engine: &mut Engine, name: &str, argc: u32) -> Value {
        let key = engine.key(name);
        let native = engine.get(engine.realm.array_prototype, key).unwrap();
        Value::object(
            engine
                .twin_for(ObjectId::from_raw(native.as_handle()), argc)
                .unwrap()
                .raw(),
        )
    }

    #[test]
    fn interpreted_privileged_loops_adopt_completed_callbacks_for_all_five_operations() {
        for (kind, name, expected, order) in [
            (0, "forEach", "undefined", "023"),
            (1, "map", "[10,null,30,40]", "023"),
            (2, "filter", "[3,4]", "023"),
            (3, "reduce", "8", "023"),
            (4, "reduceRight", "8", "320"),
        ] {
            let mut engine = collecting_engine();
            engine
                .eval(&format!(
                    r"
                var kind = {kind}, events = '', source = [1, , 3, 4];
                function callback(a, b, index) {{
                    events += kind < 3 ? b : index;
                    collectOperation();
                    if (kind === 2) return a > 1;
                    return kind < 3 ? a * 10 : a + b;
                }}
            "
                ))
                .unwrap();
            let callback = engine.eval("callback").unwrap();
            let source = engine.eval("source").unwrap();
            engine
                .in_root_scope(|engine| {
                    let args = if kind >= 3 {
                        vec![callback, Value::int(0)]
                    } else {
                        vec![callback]
                    };
                    let function = twin(engine, name, args.len() as u32);
                    TWIN_HANDOVERS.with(|counts| counts.set([0; 5]));
                    let result = engine.call(function, source, &args)?;
                    engine.root(result);
                    engine.collect_major();
                    assert_eq!(TWIN_HANDOVERS.with(|counts| counts.get()[kind]), 1);
                    assert_eq!(text(engine, "events"), order);
                    let result = if result.is_undefined() {
                        "undefined".to_string()
                    } else {
                        let stringify = engine.eval("JSON.stringify")?;
                        let value = engine.call(stringify, Value::UNDEFINED, &[result])?;
                        engine.to_rust_string(value)?
                    };
                    assert_eq!(result, expected);
                    Ok(Value::UNDEFINED)
                })
                .unwrap();
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn compiled_loop_folds_mode_check_and_real_deopt_adopts_the_remaining_operation() {
        let mut engine = collecting_engine();
        engine.set_compiling(true);
        engine.stress_jit(1);
        engine
            .eval(
                r"
            var warm = [1, 2, 3, 4]; warm.events = [];
            function callback(value, index, source) {
                source.events.push(index);
                if (index === 0 && source.length === 5) {
                    Object.defineProperty(source, '1', {get() {
                        source.events.push(100); collectOperation(); return {v: 20};
                    }});
                    collectOperation();
                }
                return typeof value === 'number' ? value + 1 : value.v + 1;
            }
        ",
            )
            .unwrap();
        let callback = engine.eval("callback").unwrap();
        let warm = engine.eval("warm").unwrap();
        engine
            .in_root_scope(|engine| {
                let function = twin(engine, "map", 1);
                for _ in 0..150 {
                    engine.call(function, warm, &[callback])?;
                }
                let code = engine.code_of_function(function).unwrap();
                assert!(
                    engine.jit.compiled_entry(code).is_some(),
                    "the privileged loop must really be installed"
                );
                let checks = TWIN_MODE_CHECKS.with(std::cell::Cell::get);
                let resumes = TWIN_HANDOVERS.with(std::cell::Cell::get);
                let entered = engine.jit_counters().entered;
                engine.call(function, warm, &[callback])?;
                assert!(engine.jit_counters().entered > entered);
                assert_eq!(
                    TWIN_MODE_CHECKS.with(std::cell::Cell::get),
                    checks,
                    "compiled mode checks emit no native call"
                );
                assert_eq!(TWIN_HANDOVERS.with(std::cell::Cell::get), resumes);
                let input = engine.eval("var input = [1, 2, 3, 4, 5]; input.events = []; input")?;
                let deopts = engine.jit_counters().deopts;
                TWIN_HANDOVERS.with(|counts| counts.set([0; 5]));
                let result = engine.call(function, input, &[callback])?;
                engine.root(result);
                assert!(
                    engine.jit_counters().deopts > deopts,
                    "a real compiled representation/branch bet must be lost"
                );
                assert_eq!(TWIN_HANDOVERS.with(|counts| counts.get()[1]), 1);
                let stringify = engine.eval("JSON.stringify")?;
                let value = engine.call(stringify, Value::UNDEFINED, &[result])?;
                assert_eq!(engine.to_rust_string(value)?, "[2,21,4,5,6]");
                assert_eq!(text(engine, "input.events.join(',')"), "0,100,1,2,3,4");
                Ok(Value::UNDEFINED)
            })
            .unwrap();
    }

    #[test]
    fn privileged_handover_adapters_are_hidden_and_cannot_be_used_as_callbacks() {
        let mut engine = collecting_engine();
        engine.eval(r"
            var source = [1, 2, 3];
            Error.prepareStackTrace = function(error, frames) {
                return frames.map(function(frame) { return frame.getFunctionName() + ':' + frame.isNative(); }).join('|');
            };
            function callback() {
                if (callback.caller !== null) throw new Error('exposed caller');
                return new Error().stack;
            }
        ").unwrap();
        let source = engine.eval("source").unwrap();
        let callback = engine.eval("callback").unwrap();
        engine
            .in_root_scope(|engine| {
                let function = twin(engine, "map", 1);
                let result = engine.call(function, source, &[callback])?;
                engine.root(result);
                for index in 0..3 {
                    let key = engine.index_key(index);
                    let value = engine.get(ObjectId::from_raw(result.as_handle()), key)?;
                    let stack = engine.to_rust_string(value)?;
                    assert_eq!(stack.matches("map:").count(), 1, "{stack}");
                    assert!(
                        !stack.contains('%'),
                        "private adapters must not appear: {stack}"
                    );
                }
                let adapter = *engine.realm.privileged_natives.last().unwrap();
                let adapter = Value::object(adapter.raw());
                engine
                    .call(adapter, Value::UNDEFINED, &[])
                    .expect_err("the adapter throws");
                let method = engine.key("map");
                let method = engine.get(engine.realm.array_prototype, method)?;
                engine
                    .call(method, source, &[adapter])
                    .expect_err("the callback throws");
                let arguments = [
                    Value::int(0),
                    source,
                    Value::UNDEFINED,
                    callback,
                    Value::UNDEFINED,
                    Value::int(3),
                    Value::int(0),
                    Value::int(0),
                    Value::UNDEFINED,
                    Value::UNDEFINED,
                ];
                engine
                    .call(adapter, Value::UNDEFINED, &arguments)
                    .expect_err("the adapter throws");
                let bind = engine.key("bind");
                let bind = engine.get(ObjectId::from_raw(adapter.as_handle()), bind)?;
                let bound = engine.call(
                    bind,
                    adapter,
                    &[
                        Value::UNDEFINED,
                        Value::int(0),
                        source,
                        Value::UNDEFINED,
                        callback,
                        Value::UNDEFINED,
                        Value::int(3),
                        Value::int(0),
                    ],
                )?;
                engine.root(bound);
                assert!(
                    engine.call(function, source, &[bound]).is_err(),
                    "a bound callback is not an authorized continuation site"
                );
                Ok(Value::UNDEFINED)
            })
            .unwrap();
    }

    #[test]
    fn resumed_foreign_callback_trace_keeps_the_original_builtin_realm() {
        let mut engine = collecting_engine();
        let source = engine.eval("[1, 2]").unwrap();
        // Rooted, since the realm's script below may collect.
        engine.root(source);
        let other = engine.create_realm_handle();
        engine.set_security_token(0, 42);
        engine.set_security_token(other.index(), 42);
        let home = engine.enter_realm(other.index() as u32);
        let callback = engine
            .eval(
                r"
            Error.prepareStackTrace = function(error, frames) {
                return frames.map(function(frame) { return frame.getFunctionName(); }).join('|');
            };
            function callback() { return new Error().stack; }
            callback;
        ",
            )
            .unwrap();
        engine.enter_realm(home);
        engine
            .in_root_scope(|engine| {
                let function = twin(engine, "map", 1);
                let result = engine.call(function, source, &[callback])?;
                engine.root(result);
                for index in 0..2 {
                    let key = engine.index_key(index);
                    let value = engine.get(ObjectId::from_raw(result.as_handle()), key)?;
                    let stack = engine.to_rust_string(value)?;
                    assert_eq!(
                        stack.split('|').filter(|&name| name == "map").count(),
                        1,
                        "{stack}"
                    );
                    assert!(!stack.contains('%'));
                }
                Ok(Value::UNDEFINED)
            })
            .unwrap();
    }

    #[test]
    fn a_callback_cannot_reenter_its_parked_privileged_continuation_site() {
        let mut engine = collecting_engine();
        engine.define_host_function("callback", 3, |engine, _, args| {
            if Engine::arg(args, 1) == Value::int(0) {
                return Ok(Value::int(0));
            }
            let adapter = Value::object(engine.realm.privileged_natives.last().unwrap().raw());
            let callback = engine.eval("callback")?;
            let fake = [
                Value::int(0),
                Engine::arg(args, 2),
                Value::UNDEFINED,
                callback,
                Value::UNDEFINED,
                Value::int(3),
                Value::int(0),
                Value::int(0),
                Value::UNDEFINED,
                Value::UNDEFINED,
            ];
            engine.call(adapter, Value::UNDEFINED, &fake)
        });
        let source = engine.eval("[0, 1, 2]").unwrap();
        // Rooted, since the next script may collect.
        engine.root(source);
        let callback = engine.eval("callback").unwrap();
        engine
            .in_root_scope(|engine| {
                let function = twin(engine, "map", 1);
                let error = engine.call(function, source, &[callback]).unwrap_err();
                engine.root(error);
                let message = engine.key("message");
                let value = engine.get(ObjectId::from_raw(error.as_handle()), message)?;
                assert_eq!(
                    engine.to_rust_string(value)?,
                    "Invalid operation continuation"
                );
                Ok(Value::UNDEFINED)
            })
            .unwrap();
    }
}
