// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whole `Object.assign` copies whose source and target layouts admit no script or refusal.
//!
//! Plans keep slots and field owners, never values or roots. Prototype changes invalidate them. A
//! major sweep releases the bounded table before a layout ID can be reused.

use std::rc::Rc;

use crate::Engine;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::{Attributes, PlainProperty, ShapeId};
use crate::value::Value;

const ENTRIES: usize = 16;
const FIELDS: usize = 128;

struct Field {
    from: u32,
    to: u32,
    owner: ShapeId,
}

struct Plan {
    source: ShapeId,
    target: ShapeId,
    protos: u32,
    final_shape: ShapeId,
    slots: u32,
    fields: Box<[Field]>,
}

/// What a table way holds for a pair of layouts under one prototype generation.
///
/// A plan, or a pair whose copy cannot be planned, not proved again at every copy. A plan is made
/// at a pair's first copy.
enum Entry {
    Refused(ShapeId, ShapeId, u32),
    Ready(Rc<Plan>),
}

/// At most sixteen plans of at most 128 fields. An engine that never copies allocates none.
pub(crate) struct CopyPlans {
    entries: [Option<Entry>; ENTRIES],
}

impl CopyPlans {
    pub(crate) fn memory(&self) -> usize {
        size_of::<Self>()
            + self
                .entries
                .iter()
                .flatten()
                .map(|entry| match entry {
                    Entry::Ready(plan) => {
                        size_of::<Plan>()
                            + 2 * size_of::<usize>()
                            + plan.fields.len() * size_of::<Field>()
                    }
                    Entry::Refused(..) => 0,
                })
                .sum::<usize>()
    }

    fn way(source: ShapeId, target: ShapeId) -> usize {
        let mixed = (u64::from(source.raw()) << 32 ^ u64::from(target.raw()))
            .wrapping_mul(0x9e37_79b9_7f4a_7c15);
        (mixed >> (64 - ENTRIES.trailing_zeros())) as usize
    }
}

impl Engine {
    /// Copies all enumerable fields after proving every write is ordinary data storage.
    ///
    /// A refusal changes neither object. Setters, partial failures, watched objects and prototypes
    /// keep the per-key path.
    pub(super) fn copy_plain_plan(
        &mut self,
        from: ObjectId,
        target: ObjectId,
        run: &[PlainProperty],
    ) -> bool {
        let held = self.objects.get(target);
        let source = self.objects.get(from);
        // A source with a layout to itself gets no plan, unless watched, as compiled code's
        // constant defaults objects are.
        if from == target
            || self.shapes.get(source.shape).unique() && !source.watched()
            || !(2..=FIELDS).contains(&run.len())
            || !matches!(*held.data(), ObjectData::Ordinary { .. })
            || held.lazy()
            || !held.extensible()
            || held.watched()
            || held.prototype()
            || held.pristine_any()
            || self.shapes.get(held.shape).unique()
        {
            return false;
        }
        let target_shape = held.shape;
        let source_shape = self.objects.get(from).shape;
        let way = CopyPlans::way(source_shape, target_shape);
        let protos = self.protos;
        let plans = self.shapes.copies.get_or_insert_with(|| {
            Box::new(CopyPlans {
                entries: std::array::from_fn(|_| None),
            })
        });
        let plan = match &plans.entries[way] {
            Some(Entry::Ready(plan))
                if plan.source == source_shape
                    && plan.target == target_shape
                    && plan.protos == protos =>
            {
                Rc::clone(plan)
            }
            Some(Entry::Refused(from, to, at))
                if (*from, *to, *at) == (source_shape, target_shape, protos) =>
            {
                return false;
            }
            _ => {
                let made = self.make_copy_plan(from, target, run).map(Rc::new);
                let plans = self
                    .shapes
                    .copies
                    .as_mut()
                    .expect("the table was made above");
                plans.entries[way] = Some(match &made {
                    Some(plan) => Entry::Ready(Rc::clone(plan)),
                    None => Entry::Refused(source_shape, target_shape, protos),
                });
                let Some(plan) = made else { return false };
                plan
            }
        };
        // No callback or allocation happens before the last store, each field fitted through its
        // owner first, the arena access recording the write barrier.
        for field in &plan.fields {
            let value = self.objects.get(from).slot(field.from);
            self.fit_field(field.owner, value);
        }
        let held = self.objects.get_mut(target);
        held.slots_mut()
            .resize(plan.slots as usize, Value::UNDEFINED);
        held.shape = plan.final_shape;
        for field in &plan.fields {
            let value = self.objects.get(from).slot(field.from);
            self.objects.get_mut(target).slots_mut()[field.to as usize] = value;
        }
        true
    }

    fn make_copy_plan(
        &mut self,
        from: ObjectId,
        target: ObjectId,
        run: &[PlainProperty],
    ) -> Option<Plan> {
        let target_shape = self.objects.get(target).shape;
        let mut properties = Vec::with_capacity(run.len());
        // Prove the whole copy first, a later setter or refusal must not see earlier writes folded
        // into the final layout, or lose the partial effects the ordinary path leaves.
        for property in run {
            if !property.enumerable
                || matches!(property.key, PropertyKey::Symbol(symbol) if self.symbols.get(symbol).private)
            {
                continue;
            }
            let own = self.shapes.lookup(target_shape, property.key);
            // A target name that is anything but a plain data property is not planned, so one plan
            // serves both assignment and spread.
            if let Some(location) = own {
                if location.attributes != Attributes::DEFAULT {
                    return None;
                }
            } else if !self.copy_addition_is_plain(target, property.key) {
                return None;
            }
            properties.push((property.key, property.slot, own));
        }
        let mut shape = target_shape;
        let mut fields = Vec::with_capacity(properties.len());
        for (key, from_slot, own) in properties {
            let (slot, owner) = if let Some(location) = own {
                (location.slot, self.shapes.owner(target_shape, key)?)
            } else {
                shape = self.add_field(
                    shape,
                    key,
                    Attributes::DEFAULT,
                    self.objects.get(from).slot(from_slot),
                );
                (self.shapes.get(shape).location.slot, shape)
            };
            fields.push(Field {
                from: from_slot,
                to: slot,
                owner,
            });
        }
        if self.shapes.get(shape).unique() {
            return None;
        }
        Some(Plan {
            source: self.objects.get(from).shape,
            target: target_shape,
            protos: self.protos,
            final_shape: shape,
            slots: self.shapes.get(shape).slot_count,
            fields: fields.into_boxed_slice(),
        })
    }

    fn copy_addition_is_plain(&self, target: ObjectId, key: PropertyKey) -> bool {
        let mut at = self.ordinary_prototype_of(target);
        for _ in 0..super::PROTOTYPE_WALK {
            if at.is_none() {
                return true;
            }
            let proto = self.objects.get(at);
            if !matches!(*proto.data(), ObjectData::Ordinary { .. })
                || proto.lazy() && self.lazies.waits(at, key)
            {
                return false;
            }
            if let Some(location) = self.shapes.lookup(proto.shape, key) {
                return location.attributes.is_direct_data() && location.attributes.is_writable();
            }
            at = self.ordinary_prototype_of(at);
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::Entry;
    use crate::Engine;
    use crate::value::Value;

    fn entries(engine: &Engine) -> (usize, usize) {
        let plans = engine
            .shapes
            .copies
            .as_ref()
            .expect("a copy made the table");
        plans
            .entries
            .iter()
            .flatten()
            .fold((0, 0), |(ready, refused), entry| match entry {
                Entry::Ready(_) => (ready + 1, refused),
                Entry::Refused(..) => (ready, refused + 1),
            })
    }

    #[test]
    fn copy_plans_keep_a_pairs_refusal() {
        let mut engine = Engine::new();
        engine
            .eval("var s = {a: 1, b: 2}; var once = Object.assign({}, s);")
            .unwrap();
        assert_eq!(entries(&engine), (1, 0), "the copy made no plan");
        assert_eq!(
            engine.eval("once.a === 1 && once.b === 2").unwrap(),
            Value::TRUE
        );
        let refused = r"
            var p = {set a(v) { this.got = v; }};
            var copies = [];
            for (let i = 0; i < 3; i++) copies.push(Object.assign(Object.create(p), s));
            copies.every((c) => c.got === 1 && !Object.hasOwn(c, 'a') && c.b === 2)
        ";
        assert_eq!(
            engine.eval(refused).unwrap(),
            Value::TRUE,
            "a setter was skipped"
        );
        assert_eq!(entries(&engine).1, 1, "the refusal was not kept");
    }

    #[test]
    fn a_spread_copies_by_plan_and_defines_where_assignment_would_not() {
        let mut engine = Engine::new();
        engine
            .eval("var s = {a: 1, b: 2}; var assigned = Object.assign({}, s); var spread = {...s};")
            .unwrap();
        assert_eq!(
            entries(&engine),
            (1, 0),
            "the spread made a plan of its own"
        );
        assert_eq!(
            engine.eval("spread.a === 1 && spread.b === 2").unwrap(),
            Value::TRUE
        );
        let defined = r"
            var calls = 0;
            Object.defineProperty(Object.prototype, 'b', {set(v) { calls++; }, configurable: true});
            var past = {...s};
            delete Object.prototype.b;
            var over = {get a() { return 9; }, ...s};
            var held = Object.getOwnPropertyDescriptor(over, 'a');
            calls === 0 && past.b === 2 && Object.hasOwn(past, 'b') && held.value === 1 && held.enumerable
        ";
        assert_eq!(
            engine.eval(defined).unwrap(),
            Value::TRUE,
            "the spread assigned"
        );
    }

    #[test]
    fn a_watched_source_is_copied_by_a_plan_of_its_own_layout() {
        let mut engine = Engine::new();
        engine.eval("var defaults = {a: 1, b: 2, c: 3};").unwrap();
        let global = engine.realm.global;
        let key = engine.key("defaults");
        let held = engine.get(global, key).unwrap();
        let source = crate::heap::object::ObjectId::from_raw(held.as_handle());
        engine.watch(source);
        assert!(
            engine.shapes.get(engine.objects.get(source).shape).unique(),
            "watching gave it a layout of its own"
        );
        assert!(
            engine.plain_source(source).is_some(),
            "copied off the layout"
        );
        let copies = r"
            var first = Object.assign({}, defaults);
            delete defaults.b; defaults.d = 4;
            var second = Object.assign({}, defaults);
            var spread = {...defaults};
            Object.defineProperty(defaults, 'x', {value: 9, enumerable: false, writable: true, configurable: true});
            var hidden = Object.assign({}, defaults);
            Object.defineProperty(defaults, 'x', {enumerable: true});
            var shown = {...defaults};
            Object.defineProperty(defaults, 'x', {enumerable: false});
            JSON.stringify([first, second, spread, hidden, shown, Object.assign({}, defaults)])
        ";
        assert_eq!(
            engine.eval_to_string(copies).unwrap().trim_matches('\''),
            r#"[{"a":1,"b":2,"c":3},{"a":1,"c":3,"d":4},{"a":1,"c":3,"d":4},{"a":1,"c":3,"d":4},{"a":1,"c":3,"d":4,"x":9},{"a":1,"c":3,"d":4}]"#
        );
        let source_shape = engine.objects.get(source).shape;
        let plans = engine.shapes.copies.as_ref().map_or(0, |plans| {
            plans
                .entries
                .iter()
                .flatten()
                .filter(|entry| matches!(entry, Entry::Ready(plan) if plan.source == source_shape))
                .count()
        });
        assert_eq!(plans, 1, "a plan kept for the source's layout as it is now");
    }

    #[test]
    fn copy_plans_preserve_setters_source_changes_and_partial_failures() {
        let mut engine = Engine::new();
        assert_eq!(
            engine
                .eval(
                    r"
            const proto = {};
            const source = {a: 1, b: 2, c: 3};
            const make = () => Object.create(proto);
            for (let i = 0; i < 100; i++) Object.assign(make(), source);
            true
        "
                )
                .unwrap(),
            Value::TRUE
        );
        assert!(
            engine.shapes.copies.is_some(),
            "the ordinary copy warmed a plan"
        );
        assert_eq!(engine.eval(r"
            let calls = [];
            Object.defineProperty(proto, 'b', {configurable: true, set(value) {
                calls.push(value);
                source.c = 9;
                delete source.a;
            }});
            const assigned = Object.assign(make(), source);
            if (assigned.a !== 1 || assigned.c !== 9 || calls.join() !== '2' || Object.hasOwn(assigned, 'b')) throw Error('setter');
            delete proto.b;
            source.a = 4;
            const refused = make();
            Object.defineProperty(proto, 'c', {configurable: true, writable: false, value: 0});
            let threw = false;
            try { Object.assign(refused, source); } catch (e) { threw = e instanceof TypeError; }
            if (!threw || refused.b !== 2 || Object.hasOwn(refused, 'a') || Object.hasOwn(refused, 'c')) throw Error('partial');
            delete proto.c;
            const own = Object.assign(make(), source);
            Object.defineProperty(own, 'c', {writable: false});
            source.b = 7;
            threw = false;
            try { Object.assign(own, source); } catch (e) { threw = e instanceof TypeError; }
            threw && own.b === 7 && own.c === 9
        ").unwrap(), Value::TRUE);
    }

    #[test]
    fn copy_plans_preserve_key_order_symbols_attributes_and_proto_setters() {
        let mut engine = Engine::new();
        assert_eq!(engine.eval(r#"
            const first = Symbol('first'), last = Symbol('last');
            const source = {a: 1, [first]: 2, b: 3, [last]: 4};
            Object.defineProperty(source, 'hidden', {value: 8});
            const make = () => {
                const target = {b: 0, z: 7};
                Object.defineProperty(target, 'b', {enumerable: false, configurable: false});
                return target;
            };
            for (let i = 0; i < 100; i++) {
                const target = Object.assign(make(), source);
                const keys = Reflect.ownKeys(target);
                if (keys.length !== 5 || keys[0] !== 'b' || keys[1] !== 'z' || keys[2] !== 'a'
                    || keys[3] !== first || keys[4] !== last || target[first] !== 2 || target[last] !== 4
                    || Object.getOwnPropertyDescriptor(target, 'b').enumerable !== false
                    || Object.getOwnPropertyDescriptor(target, 'b').configurable !== false) throw Error('keys or attributes');
            }
            const changedProto = {p: 1};
            const withProto = JSON.parse('{"__proto__":null,"a":2}');
            withProto.__proto__ = changedProto;
            const assigned = Object.assign({}, withProto);
            const spread = {...withProto};
            Object.getPrototypeOf(assigned) === changedProto && !Object.hasOwn(assigned, '__proto__')
                && Object.hasOwn(spread, '__proto__') && spread.__proto__ === changedProto
        "#).unwrap(), Value::TRUE);
        assert!(engine.shapes.copies.is_some());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn copy_plans_widen_shared_fields_before_compiled_reads() {
        let mut engine = Engine::new();
        engine.stress_jit(1);
        assert_eq!(
            engine
                .eval(
                    r"
            function read(o) { return o.a; }
            let target;
            for (let i = 0; i < 1000; i++) {
                target = Object.assign({}, {a: i, b: i + 1});
                if (read(target) !== i) throw Error('warm read');
            }
            Object.assign(target, {a: 'widened', b: {answer: 42}});
            if (read(target) !== 'widened') throw Error('string');
            const value = {answer: 7};
            Object.assign(target, {a: value, b: false});
            read(target) === value && target.b === false
        "
                )
                .unwrap(),
            Value::TRUE
        );
        assert!(engine.shapes.copies.is_some());
        assert!(
            engine.jit_counters().entered > 0,
            "the read entered compiled code"
        );
    }

    #[test]
    fn copy_plans_keep_young_values_in_old_targets_and_release_cache_memory() {
        let mut engine = Engine::new();
        engine
            .eval("globalThis.target = Object.assign({}, {a: null, b: null});")
            .unwrap();
        engine.collect_major();
        assert!(
            engine.shapes.copies.is_none(),
            "major GC releases the weak cache allocation"
        );
        engine
            .eval("Object.assign(target, {a: {answer: 42}, b: {answer: 7}}); 0")
            .unwrap();
        engine.eval("0").unwrap();
        engine.run_microtasks();
        engine.collect();
        assert_eq!(
            engine.eval("target.a.answer + target.b.answer").unwrap(),
            Value::int(49)
        );
        engine.collect_major();
        assert!(engine.shapes.copies.is_none());
    }

    #[test]
    fn copy_plans_do_not_keep_dead_realms_or_reused_layouts() {
        let mut engine = Engine::new();
        let before = engine.live_realm_count();
        for turn in 0..3 {
            let handle = engine.create_realm_handle();
            let index = handle.index();
            engine.in_realm(index, |engine| {
                let value = engine.eval("Object.assign({}, {a: 1, b: 2})").unwrap();
                assert!(engine.shapes.copies.is_some());
                let weak = engine.persist_weak(value);
                engine.eval("0").unwrap();
                engine.run_microtasks();
                engine.collect_major();
                assert!(weak.get().is_none());
            });
            drop(handle);
            engine.eval("0").unwrap();
            engine.run_microtasks();
            engine.collect_major();
            engine.collect_major();
            assert!(!engine.realm_is_alive(index), "turn {turn}");
            assert_eq!(engine.live_realm_count(), before);
        }
    }
}
