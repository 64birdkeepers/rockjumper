// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Direct serialization of ordinary data, borrowing the heap without executing JavaScript.
//!
//! A plan caches enumerable data slots and quoted names for each shared shape, kept by the engine
//! from one call to the next ([`Plans`]). Hooks, accessors, exotic objects and unsupported storage
//! return to the general serializer. No observable work has happened on that path, so restarting
//! preserves callback order.

use std::rc::Rc;
use std::sync::atomic::Ordering;

use rustc_hash::{FxHashMap, FxHashSet};

use crate::builtins::json::out::Out;
use crate::engine::Engine;
use crate::heap::object::{ElementsRef, ObjectData, ObjectId, PropertyKey};
use crate::heap::shape::ShapeId;
use crate::heap::string::StringId;
use crate::value::Value;

struct Member {
    slot: u32,
    /// The name, quoted, and the colon after it.
    quoted: Out,
}

type Plan = Rc<[Member]>;

/// The plans of shared layouts, kept from one `JSON.stringify` to the next.
///
/// A plan says no `toJSON` is on the chain, kept under [`Engine::protos`] and forgotten at every
/// collection.
#[derive(Default)]
pub(crate) struct Plans {
    protos: u32,
    by_shape: FxHashMap<ShapeId, Plan>,
}

/// As many layouts as the plans remember between collections.
const PLANS: usize = 1024;

impl Plans {
    pub(crate) fn clear(&mut self) {
        self.by_shape.clear();
    }

    fn keep(&mut self, protos: u32, fresh: FxHashMap<ShapeId, Plan>) {
        if self.protos != protos {
            self.by_shape.clear();
            self.protos = protos;
        }
        for (shape, plan) in fresh {
            if self.by_shape.len() >= PLANS {
                break;
            }
            self.by_shape.insert(shape, plan);
        }
    }
}

/// `GAP` for a text with a gap, so a text without one runs no test of it per value.
struct Writer<'a, const GAP: bool> {
    engine: &'a Engine,
    /// `JSON.stringify`'s gap, written once a level before every element and member.
    gap: &'a Out,
    /// `toJSON`, looked up only when planning a layout, absent from the names.
    hook: Option<Option<PropertyKey>>,
    /// The engine's, where they still hold.
    kept: Option<&'a FxHashMap<ShapeId, Plan>>,
    /// Planned in this call, for the engine to keep after it.
    plans: FxHashMap<ShapeId, Plan>,
    /// The layout planned last and its plan.
    ///
    /// An array of objects of one kind finds it again without a hash.
    last: Option<(ShapeId, Plan)>,
    stack: Vec<ObjectId>,
    /// How many of [`Writer::stack`]'s objects fall in each of 64 buckets by id.
    ///
    /// An object whose bucket is empty is not on the path, which is then not searched.
    on_path: [u16; 64],
    out: Out,
    steps: u64,
    budget: u64,
    /// The step at which [`Writer::turn`] looks next.
    check_at: u64,
    /// Whether the walk was refused for its depth alone, so a loop of its own may write it
    /// ([`Writer::deep`]).
    deep: bool,
}

/// `JSON.stringify` of `value` on the fast path, `None` asking for the general one.
///
/// A success may still be `undefined`. The planned layouts are kept for the next call.
pub(super) fn stringify(
    engine: &mut Engine,
    value: Value,
    gap: &Out,
) -> Option<(Option<Out>, u64)> {
    if gap.is_empty() {
        write::<false>(engine, value, gap)
    } else {
        write::<true>(engine, value, gap)
    }
}

fn write<const GAP: bool>(
    engine: &mut Engine,
    value: Value,
    gap: &Out,
) -> Option<(Option<Out>, u64)> {
    let protos = engine.protos;
    let mut writer = Writer::<GAP> {
        engine,
        gap,
        hook: None,
        kept: (engine.json_plans.protos == protos).then_some(&engine.json_plans.by_shape),
        plans: FxHashMap::default(),
        last: None,
        stack: Vec::new(),
        on_path: [0; 64],
        // As long as the last text, since programs repeat value kinds, a long one an eighth longer,
        // given back in place where the text ends shorter.
        out: Out::with_capacity(if engine.json_written > 64 << 10 {
            engine.json_written + engine.json_written / 8
        } else {
            engine.json_written
        }),
        steps: 0,
        budget: engine.max_steps.saturating_sub(engine.steps),
        check_at: engine.max_steps.saturating_sub(engine.steps).min(POLL),
        deep: false,
    };
    let mut wrote = writer.value(value);
    // Deeper than the recursion writes, the same value again by a loop over a stack of its own,
    // which writes no gap.
    if !GAP && wrote.is_none() && writer.deep {
        writer.out.truncate(0);
        writer.steps = 0;
        wrote = writer.deep(value);
    }
    let (out, steps, fresh) = (writer.out, writer.steps, writer.plans);
    engine.json_plans.keep(protos, fresh);
    // Refused here, where the general path would write the same text again to the same length.
    if out.is_too_long() {
        return Some((Some(out), steps));
    }
    Some((wrote?.then_some(out), steps))
}

/// How many steps the writer takes between two looks ([`Writer::turn`]).
const POLL: u64 = crate::host::interrupt::POLL;

impl<const GAP: bool> Writer<'_, GAP> {
    /// How deep the fast path writes, past which [`Writer::on_path`]'s buckets are all taken.
    const DEEPEST: usize = 64;

    /// Whether the walk goes on at a step that reached [`Writer::check_at`]. Not past the budget,
    /// whose error the general path reports, nor a text the length of a string refused, nor once
    /// the host asked to terminate, which the general path's next step hears.
    #[cold]
    #[inline(never)]
    fn turn(&mut self) -> bool {
        if self.steps >= self.budget
            || self.out.is_too_long()
            || self
                .engine
                .interrupt
                .as_ref()
                .is_some_and(|interrupt| interrupt.stop_atomic().load(Ordering::Relaxed) != 0)
        {
            return false;
        }
        self.check_at = self.budget.min(self.steps.saturating_add(POLL));
        true
    }

    /// A new line and the gap `depth` times, where there is a gap.
    #[inline(always)]
    fn line(&mut self, depth: usize) {
        if !GAP {
            return;
        }
        self.out.byte(b'\n');
        for _ in 0..depth {
            self.out.append(self.gap);
        }
    }

    fn plan(&mut self, shape: ShapeId) -> Option<Plan> {
        if let Some((last, plan)) = &self.last
            && *last == shape
        {
            return Some(Rc::clone(plan));
        }
        if let Some(plan) = self
            .kept
            .and_then(|kept| kept.get(&shape))
            .or_else(|| self.plans.get(&shape))
        {
            let plan = Rc::clone(plan);
            self.last = Some((shape, Rc::clone(&plan)));
            return Some(plan);
        }
        // Absence is enough, even a non-callable hook could be an observable getter. Nothing can
        // mutate this chain while the writer holds only an immutable Engine.
        let hook = *self.hook.get_or_insert_with(|| {
            self.engine
                .strings
                .lookup_str("toJSON")
                .map(PropertyKey::Name)
        });
        let mut at = shape;
        loop {
            if hook.is_some_and(|hook| self.engine.shapes.has(at, hook)) {
                return None;
            }
            let proto = self.engine.shapes.get(at).proto;
            if proto.is_none() {
                break;
            }
            let object = self.engine.objects.get(proto);
            // A prototype with names declared lazily may have a `toJSON` waiting.
            if !matches!(
                *object.data(),
                ObjectData::Ordinary { .. } | ObjectData::Array { .. }
            ) || object.lazy()
            {
                return None;
            }
            at = object.shape;
        }
        let mut members = Vec::new();
        for (key, location) in self.engine.shapes.properties_of(shape) {
            // Raw JSON carries a private marker. Other internal/private layouts also use the
            // general path. Symbols and non-enumerable ordinary fields are omitted.
            if key.is_private() {
                return None;
            }
            if key.is_symbol() || !location.attributes.is_enumerable() {
                continue;
            }
            if location.attributes.is_accessor() {
                return None;
            }
            let PropertyKey::Name(name) = key else {
                return None;
            };
            let mut quoted = Out::new();
            quoted.quote(self.engine.strings.flat_of(name)?);
            quoted.byte(b':');
            // A name too long to write is the general path's to refuse.
            if quoted.is_too_long() {
                return None;
            }
            members.push(Member {
                slot: location.slot,
                quoted,
            });
        }
        let plan: Plan = members.into();
        if !self.engine.shapes.get(shape).unique() {
            self.plans.insert(shape, Rc::clone(&plan));
            self.last = Some((shape, Rc::clone(&plan)));
        }
        Some(plan)
    }

    /// One value written, a primitive here, inlined into the element and member loops.
    ///
    /// An object or array goes to [`Writer::compound`]. `Some(false)` for a value JSON leaves out.
    #[inline(always)]
    fn value(&mut self, value: Value) -> Option<bool> {
        if value.is_string() {
            let id = StringId::from_raw(value.as_handle());
            self.out.quote(self.engine.strings.flat_of(id)?);
            return Some(true);
        }
        // An int32 written as it is, without the double's integer test.
        if let Some(integer) = value.as_int() {
            self.out.integer(integer);
            return Some(true);
        }
        if value.is_number() {
            let number = value.as_number();
            if number.is_finite() {
                self.out.number(number);
            } else {
                self.out.latin1(b"null");
            }
            return Some(true);
        }
        self.compound(value)
    }

    /// A value too deep for [`Writer::value`]'s recursion, written by a loop over a stack of its
    /// own, as far as memory goes.
    ///
    /// Arrays of values or doubles and objects of planned fields alone, anything else the general
    /// path's, as [`Writer::compound`] refuses it. `Some(false)` for a value JSON leaves out.
    #[cold]
    #[inline(never)]
    fn deep(&mut self, value: Value) -> Option<bool> {
        enum Frame {
            Array {
                id: ObjectId,
                at: usize,
            },
            Object {
                id: ObjectId,
                plan: Plan,
                at: usize,
                first: bool,
            },
        }
        /// Where the value about to be written goes, and what leaving it out means there.
        #[derive(Clone, Copy)]
        enum Place {
            Root,
            Element,
            Member { start: usize, was_first: bool },
        }
        let mut frames: Vec<Frame> = Vec::new();
        let mut path: FxHashSet<ObjectId> = FxHashSet::default();
        let mut next = Some((value, Place::Root));
        let mut root = true;
        loop {
            if let Some((value, place)) = next.take() {
                let wrote = if value.is_object() {
                    let id = ObjectId::from_raw(value.as_handle());
                    if !path.insert(id) {
                        return None;
                    }
                    let object = self.engine.objects.get(id);
                    match *object.data() {
                        ObjectData::Array { length } => match object.elements.view() {
                            ElementsRef::None if length == 0 => {
                                self.out.latin1(b"[]");
                                path.remove(&id);
                            }
                            ElementsRef::Dense(values) if values.len() == length as usize => {
                                self.out.byte(b'[');
                                frames.push(Frame::Array { id, at: 0 });
                            }
                            ElementsRef::Doubles(words) if words.len() == length as usize => {
                                if !self.doubles(words, 1) {
                                    return None;
                                }
                                path.remove(&id);
                            }
                            _ => return None,
                        },
                        ObjectData::Ordinary { .. } => {
                            // Names declared lazily are not what the layout says.
                            if !matches!(object.elements.view(), ElementsRef::None) || object.lazy()
                            {
                                return None;
                            }
                            let plan = self.plan(object.shape)?;
                            self.out.byte(b'{');
                            frames.push(Frame::Object {
                                id,
                                plan,
                                at: 0,
                                first: true,
                            });
                        }
                        _ => return None,
                    }
                    true
                } else if value.is_bigint() {
                    return None;
                } else {
                    self.value(value)?
                };
                match place {
                    Place::Root => root = wrote,
                    Place::Element if !wrote => self.out.latin1(b"null"),
                    // A value left out is no compound, so its object is the frame on top.
                    Place::Member { start, was_first } if !wrote => {
                        self.out.truncate(start);
                        if let Some(Frame::Object { first, .. }) = frames.last_mut() {
                            *first = was_first;
                        }
                    }
                    Place::Element | Place::Member { .. } => {}
                }
            }
            let Some(frame) = frames.last_mut() else {
                return Some(root);
            };
            match frame {
                Frame::Array { id, at } => {
                    let object = self.engine.objects.get(*id);
                    let ElementsRef::Dense(values) = object.elements.view() else {
                        return None;
                    };
                    if *at == values.len() {
                        self.out.byte(b']');
                        path.remove(id);
                        frames.pop();
                        continue;
                    }
                    let item = values[*at];
                    if item.is_empty() {
                        return None;
                    }
                    if *at != 0 {
                        self.out.byte(b',');
                    }
                    *at += 1;
                    self.steps += 1;
                    if self.steps >= self.check_at && !self.turn() {
                        return None;
                    }
                    next = Some((item, Place::Element));
                }
                Frame::Object {
                    id,
                    plan,
                    at,
                    first,
                } => {
                    if *at == plan.len() {
                        self.out.byte(b'}');
                        path.remove(id);
                        frames.pop();
                        continue;
                    }
                    let member = &plan[*at];
                    *at += 1;
                    let start = self.out.len();
                    let was_first = *first;
                    if !was_first {
                        self.out.byte(b',');
                    }
                    *first = false;
                    self.out.append(&member.quoted);
                    let value = self.engine.objects.get(*id).slot(member.slot);
                    next = Some((value, Place::Member { start, was_first }));
                }
            }
        }
    }

    /// [`Writer::value`] for everything but a string and a number.
    #[inline(never)]
    /// An array's run of doubles, `false` for a hole, which may read a prototype's property.
    fn doubles(&mut self, words: &[u64], depth: usize) -> bool {
        if words.contains(&crate::heap::object::HOLE_NAN) {
            return false;
        }
        self.out.byte(b'[');
        // Each element is a step, as in a run of values, counted a stretch between looks at a time.
        for (stretch, words) in words.chunks(POLL as usize).enumerate() {
            self.steps = self.steps.saturating_add(words.len() as u64);
            if self.steps >= self.check_at && !self.turn() {
                return false;
            }
            let Some((&first, rest)) = words.split_first() else {
                continue;
            };
            if stretch != 0 {
                self.out.byte(b',');
            }
            self.double(first, depth);
            for &word in rest {
                self.out.byte(b',');
                self.double(word, depth);
            }
        }
        if !words.is_empty() {
            self.line(depth - 1);
        }
        self.out.byte(b']');
        true
    }

    /// One element of a run of doubles, on its line.
    #[inline(always)]
    fn double(&mut self, word: u64, depth: usize) {
        self.line(depth);
        let number = f64::from_bits(word);
        if number.is_finite() {
            self.out.number(number);
        } else {
            self.out.latin1(b"null");
        }
    }

    fn compound(&mut self, value: Value) -> Option<bool> {
        if value.is_null() {
            self.out.latin1(b"null");
        } else if value.is_bool() {
            self.out
                .latin1(if value.as_bool() { b"true" } else { b"false" });
        } else if value.is_bigint() {
            return None;
        } else if value.is_object() {
            let id = ObjectId::from_raw(value.as_handle());
            let bucket = id.raw() as usize % 64;
            // A path deeper than the buckets tell apart is searched whole at every object, so a
            // deep value is the general path's, whose search is a set's.
            if !self.engine.stack_left() || self.stack.len() >= Self::DEEPEST {
                self.deep = true;
                return None;
            }
            if self.on_path[bucket] != 0 && self.stack.contains(&id) {
                return None;
            }
            let engine = self.engine;
            let object = engine.objects.get(id);
            if !matches!(
                *object.data(),
                ObjectData::Ordinary { .. } | ObjectData::Array { .. }
            ) || object.lazy()
            {
                return None;
            }
            let plan = self.plan(object.shape)?;
            self.stack.push(id);
            self.on_path[bucket] += 1;
            let depth = self.stack.len();
            match *object.data() {
                ObjectData::Array { length } => {
                    let values = match object.elements.view() {
                        ElementsRef::None if length == 0 => &[][..],
                        ElementsRef::Dense(values) if values.len() == length as usize => values,
                        // A run of doubles holds numbers alone, written straight from its words.
                        ElementsRef::Doubles(words) if words.len() == length as usize => {
                            if !self.doubles(words, depth) {
                                return None;
                            }
                            self.stack.pop();
                            self.on_path[bucket] -= 1;
                            return Some(true);
                        }
                        _ => return None,
                    };
                    self.out.byte(b'[');
                    for (index, &item) in values.iter().enumerate() {
                        // A hole may read a property on the prototype, including a getter.
                        if item.is_empty() {
                            return None;
                        }
                        if index != 0 {
                            self.out.byte(b',');
                        }
                        self.line(depth);
                        if !self.value(item)? {
                            self.out.latin1(b"null");
                        }
                        self.steps += 1;
                        if self.steps >= self.check_at && !self.turn() {
                            return None;
                        }
                    }
                    if !values.is_empty() {
                        self.line(depth - 1);
                    }
                    self.out.byte(b']');
                }
                ObjectData::Ordinary { .. } => {
                    self.out.byte(b'{');
                    let mut first = true;
                    match object.elements.view() {
                        ElementsRef::None => {}
                        // A double run's words are no values yet, the general path makes them.
                        ElementsRef::Doubles(_) => return None,
                        ElementsRef::Dense(values) => {
                            for (index, &item) in values.iter().enumerate() {
                                if item.is_empty() {
                                    continue;
                                }
                                let start = self.out.len();
                                if !first {
                                    self.out.byte(b',');
                                }
                                self.line(depth);
                                self.out.byte(b'"');
                                self.out.number(index as f64);
                                self.out.latin1(b"\":");
                                if GAP {
                                    self.out.byte(b' ');
                                }
                                if self.value(item)? {
                                    first = false;
                                } else {
                                    self.out.truncate(start);
                                }
                                self.steps += 1;
                                if self.steps >= self.check_at && !self.turn() {
                                    return None;
                                }
                            }
                        }
                        ElementsRef::Sparse(_) => return None,
                    }
                    for member in plan.iter() {
                        let start = self.out.len();
                        if !first {
                            self.out.byte(b',');
                        }
                        self.line(depth);
                        self.out.append(&member.quoted);
                        if GAP {
                            self.out.byte(b' ');
                        }
                        if self.value(object.slot(member.slot))? {
                            first = false;
                        } else {
                            self.out.truncate(start);
                        }
                    }
                    if !first {
                        self.line(depth - 1);
                    }
                    self.out.byte(b'}');
                }
                _ => unreachable!("checked ordinary object or array"),
            }
            self.stack.pop();
            self.on_path[bucket] -= 1;
        } else {
            return Some(false);
        }
        Some(true)
    }
}
