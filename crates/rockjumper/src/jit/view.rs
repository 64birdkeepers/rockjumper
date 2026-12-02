// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the second tier's builder reads of the engine, through a [`View`].
//!
//! Every read `build`, `plan` and `feedback` make passes through it, under the names used on the
//! engine itself. On the engine's thread the view is the engine, and later stages read a snapshot
//! whose contents are listed in one place.

use rustc_hash::FxHashMap;

use crate::Engine;
use crate::bytecode::{Code, Feedback, FeedbackCopy};
use crate::function::{CodeId, FunctionState};
use crate::heap::object::{Object, ObjectData, ObjectId, PropertyKey};
use crate::heap::scope::{Scope, ScopeId};
use crate::heap::shape::{Location, Shape, ShapeId};
use crate::heap::string::StringId;
use crate::value::Value;

/// A builder-thread build stopped at a read it may not make there, by record class.
///
/// `ROCKJUMPER_JIT_CONCURRENT_GRAPH`. Raised with `resume_unwind`, running no panic hook.
#[derive(Debug)]
pub(crate) struct Aborted(
    pub(crate) &'static str,
    pub(crate) &'static std::panic::Location<'static>,
    pub(crate) Option<u32>,
    /// The layout and name of a transition the copies lacked ([`FRESH_TRANSITION`]).
    pub(crate) Option<(u32, PropertyKey)>,
);

/// Stops a build on the builder's thread at a read of `kind` ([`Aborted`]).
///
/// # Panics
/// In a binary that aborts on a panic, which builds nothing on that thread, so a stop there is a
/// fault, said aloud rather than ended without a word as an unwinding there would be.
#[cold]
#[track_caller]
pub(crate) fn abort(kind: &'static str) -> ! {
    if cfg!(panic = "unwind") {
        std::panic::resume_unwind(Box::new(Aborted(
            kind,
            std::panic::Location::caller(),
            None,
            None,
        )))
    }
    panic!("a build stopped at a read of {kind} in a binary that cannot unwind")
}

/// The stop of a build at a body its copies lacked, the body with it.
///
/// A body the request's walk of the root's callees did not reach, a closure made deeper down or
/// a callee the plan weighed later. Asked again once with the body copied, as every request of the
/// same root copies it from then on ([`Jit::remember_body`]).
///
/// [`Jit::remember_body`]: super::driver::Jit::remember_body
pub(crate) const FRESH_BODY: &str = "fresh body";

/// The stop of a build at a layout's transition its copies lacked, the layout and name with it.
///
/// A store the builder knows the receiver's layout of, a base class's constructor written out in a
/// subclass's, adds under a layout the site's line never held. Asked again once with the
/// transition copied, as every request copies it from then on ([`Jit::remember_transition`]).
///
/// [`Jit::remember_transition`]: super::driver::Jit::remember_transition
pub(crate) const FRESH_TRANSITION: &str = "fresh transition";

/// [`abort`] at a transition the copies lacked ([`FRESH_TRANSITION`]).
#[cold]
#[track_caller]
fn abort_transition(shape: u32, key: PropertyKey) -> ! {
    if cfg!(panic = "unwind") {
        std::panic::resume_unwind(Box::new(Aborted(
            FRESH_TRANSITION,
            std::panic::Location::caller(),
            None,
            Some((shape, key)),
        )))
    }
    panic!("a build stopped at a read of {FRESH_TRANSITION} in a binary that cannot unwind")
}

/// The stop of a build at a constant view's window its copies lacked, the slot with it.
///
/// It starts as a fresh record's does, so the build is asked again once with fresh copies.
pub(crate) const FRESH_WINDOW: &str = "fresh window";

/// [`abort`] at a record the copies lacked, a watched object walked from next ([`Named::realm`])
/// or a window's slot ([`FRESH_WINDOW`]).
#[cold]
#[track_caller]
fn abort_at(kind: &'static str, object: u32) -> ! {
    if cfg!(panic = "unwind") {
        std::panic::resume_unwind(Box::new(Aborted(
            kind,
            std::panic::Location::caller(),
            Some(object),
            None,
        )))
    }
    panic!("a build stopped at a read of {kind} in a binary that cannot unwind")
}

/// The engine where a build may read it, on the engine's thread alone.
///
/// One word, the engine's address or the places' with the low bit set.
#[derive(Clone, Copy)]
pub(crate) struct Live<'a>(std::ptr::NonNull<u8>, std::marker::PhantomData<&'a Engine>);

/// The records a request names that the engine's thread changes in place.
#[derive(Debug, Default)]
pub(crate) struct Named {
    own: FxHashMap<u32, crate::heap::shape::OwnTable>,
    watched: FxHashMap<u32, Option<Box<[u64]>>>,
    /// Each object's layout as the walk found it, to check the realm's part still holds.
    layouts: Vec<(ObjectId, ShapeId)>,
    /// The objects the realm's part holds in its watched objects' unwritten slots.
    held: Vec<u32>,
    /// What the realm's lexicals held when the part was made.
    lexicals: Vec<ObjectId>,
}

/// The most objects in a watched object's unwritten slots the realm's part walks to.
const HELD_MOST: usize = 1024;

impl Named {
    /// The realm's part, the global object, prototypes and what folds off them.
    pub(crate) fn realm(engine: &Engine) -> std::rc::Rc<Self> {
        let moves = engine.watches.with(|watches| watches.realm_moves());
        let global = engine.realm.global.raw();
        // What a script's lexical bindings hold, which a build reads as constants.
        let lexicals: Vec<ObjectId> = engine
            .realm
            .global_lexicals
            .values()
            .filter_map(|&(scope, slot)| {
                engine
                    .scopes
                    .try_get(scope)?
                    .values
                    .get(slot as usize)?
                    .as_object()
            })
            .collect();
        let mut cache = engine.jit.realm_named.borrow_mut();
        if let Some((held, named)) = cache.get(&global)
            && *held == moves
            && named.lexicals == lexicals
            && named.layouts.iter().all(|&(object, shape)| {
                engine
                    .objects
                    .try_get(object)
                    .is_some_and(|held| held.shape == shape)
            })
        {
            return std::rc::Rc::clone(named);
        }
        let realm = &engine.realm;
        let mut named = Self::default();
        // The array iterator's prototype too, which every array spread checks.
        let prototypes = [
            realm.global,
            realm.object_prototype,
            realm.function_prototype,
            realm.array_prototype,
            realm.regexp_prototype,
            realm.array_iterator_prototype,
        ];
        // And from every object a build stopped at for want of its watches, all the way down.
        let wanted: Vec<ObjectId> = engine
            .jit
            .realm_wanted
            .borrow()
            .iter()
            .map(|&object| ObjectId::from_raw(object))
            .collect();
        named.walk(
            engine,
            prototypes
                .into_iter()
                .chain(wanted)
                .chain(lexicals.iter().copied()),
            [],
            None,
        );
        named.lexicals = lexicals;
        engine.watches.with(|watches| {
            watches.read_by_realm(
                named
                    .watched
                    .keys()
                    .copied()
                    .chain(named.held.iter().copied()),
            );
        });
        let named = std::rc::Rc::new(named);
        // Read now, after what the walk registered, the part holds from this count on.
        let moves = engine.watches.with(|watches| watches.realm_moves());
        cache.insert(global, (moves, std::rc::Rc::clone(&named)));
        named
    }

    /// Walks from `objects` and `shapes`, past nothing `below` holds.
    fn walk(
        &mut self,
        engine: &Engine,
        objects: impl IntoIterator<Item = ObjectId>,
        shapes: impl IntoIterator<Item = ShapeId>,
        below: Option<&Self>,
    ) {
        let mut seen_shapes = rustc_hash::FxHashSet::default();
        let mut copied = 0usize;
        let mut shapes: Vec<ShapeId> = shapes.into_iter().collect();
        let mut objects: Vec<ObjectId> = objects.into_iter().collect();
        // The objects past the first ones, which the realm's part walks the layouts of but does not
        // go down from.
        let mut deep = rustc_hash::FxHashSet::default();
        loop {
            if let Some(object) = objects.pop() {
                let leaf = below.is_none() && deep.contains(&object.raw());
                if object.is_none()
                    || self.watched.contains_key(&object.raw())
                    || below.is_some_and(|below| below.watched.contains_key(&object.raw()))
                {
                    continue;
                }
                let Some(held) = engine.objects.try_get(object) else {
                    continue;
                };
                let written = if held.watched() {
                    engine
                        .watches
                        .with(|watches| watches.written_of(object.raw()))
                } else {
                    None
                };
                // What the builder folds off it is watched too, where it can be folded.
                let few = |bits: &[u64]| {
                    let slots = engine.shapes.get(held.shape).slot_count;
                    let unwritten = |slot: u32| {
                        bits.get(slot as usize / 64)
                            .is_none_or(|word| word >> (slot % 64) & 1 == 0)
                    };
                    below.is_some()
                        || (0..slots)
                            .filter(|&slot| unwritten(slot) && held.slot(slot).is_object())
                            .take(HELD_MOST + 1)
                            .count()
                            <= HELD_MOST
                };
                if let Some(bits) = &written
                    && !leaf
                    && few(bits)
                {
                    let unwritten = |slot: u32| {
                        bits.get(slot as usize / 64)
                            .is_none_or(|word| word >> (slot % 64) & 1 == 0)
                    };
                    let slots = engine.shapes.get(held.shape).slot_count;
                    if below.is_none() {
                        self.held.extend(
                            (0..slots)
                                .filter(|&slot| unwritten(slot))
                                .filter_map(|slot| held.slot(slot).as_object())
                                .map(ObjectId::raw),
                        );
                    }
                    let before = objects.len();
                    objects.extend(
                        (0..slots)
                            .filter(|&slot| unwritten(slot))
                            .filter_map(|slot| held.slot(slot).as_object())
                            .filter(|&value| {
                                engine.objects.try_get(value).is_some_and(Object::watched)
                            }),
                    );
                    if below.is_none() {
                        deep.extend(objects[before..].iter().map(|object| object.raw()));
                    }
                }
                // An unwatched object is asked nothing of the watches.
                if below.is_none() {
                    if !held.prototype() {
                        self.layouts.push((object, held.shape));
                    }
                    self.watched.insert(object.raw(), written);
                } else if written.is_some() {
                    self.watched.insert(object.raw(), written);
                }
                shapes.push(held.shape);
                continue;
            }
            let Some(shape) = shapes.pop() else { break };
            if shape.is_none()
                || !seen_shapes.insert(shape)
                || below.is_some_and(|below| below.own.contains_key(&shape.raw()))
            {
                continue;
            }
            let Some(held) = engine.shapes.try_get(shape) else {
                continue;
            };
            // Each own table is made whole for the copy, so the walk copies none past a budget of
            // properties, and a build that reads a layout left out stops, to be built again from
            // the engine's own tables. A table larger than what is left is passed over, not the
            // small ones after it.
            if held.unique() && copied + held.count as usize <= OWN_PROPERTIES_MOST {
                copied += held.count as usize;
                self.own.insert(shape.raw(), engine.shapes.own_table(shape));
            }
            objects.push(held.proto);
        }
    }
}

/// The properties of own layouts one walk copies before it copies no more ([`Named::walk`]).
pub(crate) const OWN_PROPERTIES_MOST: usize = 1 << 16;

/// For a test, every builder-thread read a little late, so the engine collects meanwhile.
#[cfg(test)]
pub(crate) static SLOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// What stops builder-thread builds before the engine collects (`ROCKJUMPER_JIT_CONCURRENT_GRAPH`).
#[derive(Debug, Default)]
pub(crate) struct Gate {
    pub(crate) epoch: std::sync::atomic::AtomicU32,
    busy: [std::sync::atomic::AtomicBool; BUILDERS_MOST],
}

/// The most builders' threads an engine's thread has.
pub(crate) const BUILDERS_MOST: usize = 4;

thread_local! {
    /// Which [`Gate`] flag this thread is, set when a builder starts.
    static BUILDER_SLOT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Makes this thread the builder that [`Gate`]'s flag `slot` stands for.
pub(crate) fn builder_slot(slot: usize) {
    debug_assert!(slot < BUILDERS_MOST, "a builder's slot within the gate's");
    BUILDER_SLOT.with(|held| held.set(slot));
}

impl Gate {
    /// This builder reads the engine's records from now on, until [`Gate::leave`].
    pub(crate) fn enter(&self) {
        BUILDER_SLOT
            .with(|slot| self.busy[slot.get()].store(true, std::sync::atomic::Ordering::SeqCst));
    }

    /// This builder reads nothing of the engine's any more.
    pub(crate) fn leave(&self) {
        BUILDER_SLOT
            .with(|slot| self.busy[slot.get()].store(false, std::sync::atomic::Ordering::SeqCst));
    }

    /// Whether any builder is reading the engine's records.
    pub(crate) fn busy(&self) -> bool {
        self.busy
            .iter()
            .any(|held| held.load(std::sync::atomic::Ordering::SeqCst))
    }
}

/// Where the engine's records are, as the builder's thread reaches them at the request.
#[derive(Debug)]
pub(crate) struct Places {
    objects: *mut u8,
    scopes: *mut u8,
    /// A pinned slab's start and its slot count at the request.
    functions: (*const FunctionState, u32),
    shapes: (*const Shape, u32),
    /// The layouts' bases (`Shapes::base`), pinned with their slab, and how many at the request.
    bases: (*const std::sync::atomic::AtomicU32, u32),
    /// And how many layouts each has been the base of (`Shapes::width`).
    widths: (*const std::sync::atomic::AtomicU32, u32),
    /// The realm's roots that most builder allocations start from ([`Shapes::root_of`]).
    roots: [(ObjectId, rockjumper_jit::layout::Capacity, Option<ShapeId>); 6],
    /// The realm's plain array's layout ([`Shapes::array_root_of`]), by its prototype.
    array_root: (ObjectId, Option<ShapeId>),
    strings: crate::heap::string::Reader,
    /// What tells a cell made since the request in each cage ([`Fresh`]).
    ///
    /// [`Fresh`]: crate::heap::cage::Fresh
    fresh_objects: crate::heap::cage::Fresh,
    fresh_scopes: crate::heap::cage::Fresh,
    fresh_strings: crate::heap::cage::Fresh,
    fresh_runs: (crate::heap::cage::Fresh, *mut u8),
    /// The engine's gate and its epoch at the request ([`Gate`]).
    gate: std::sync::Arc<Gate>,
    epoch: u32,
    /// The own layouts and watches of the objects the request names ([`Places::named`]).
    named: Named,
    /// The realm's part of it, shared by every request while it holds ([`Named::realm`]).
    realm: std::rc::Rc<Named>,
    layouts_changed: u32,
    /// The names some body writes, as at the request.
    ///
    /// [`Watches::lexicals_written`].
    ///
    /// [`Watches::lexicals_written`]: crate::heap::watch::Watches::lexicals_written
    lexicals_written: Option<std::sync::Arc<rustc_hash::FxHashSet<u32>>>,
    /// The layout a plain data addition to a named layout gives ([`Shapes::transition`]).
    transitions: FxHashMap<(u32, PropertyKey), Option<ShapeId>>,
    /// The slots objects of an addition's layout go on to have ([`Shapes::room_after`]).
    rooms: FxHashMap<u32, usize>,
}

impl Places {
    /// Boxed where it is made, a request moves it no more.
    fn of(engine: &Engine) -> Box<Self> {
        use crate::heap::object::capacity;
        let root = |proto: ObjectId, capacity: rockjumper_jit::layout::Capacity| {
            (proto, capacity, engine.shapes.root_of(proto, capacity))
        };
        Box::new(Self {
            objects: engine.objects.base(),
            scopes: engine.scopes.base(),
            functions: engine.functions.slab(),
            shapes: engine.shapes.slab(),
            bases: engine.shapes.bases(),
            widths: engine.shapes.widths(),
            // And the ones `Object.create(null)` and a map's or a set's iterator are made under, a
            // build that asked for one stopped and was made again on the engine's thread.
            array_root: (
                engine.realm.array_prototype,
                engine.shapes.array_root_of(engine.realm.array_prototype),
            ),
            roots: [
                root(engine.realm.object_prototype, capacity::ORDINARY),
                root(ObjectId::NONE, capacity::ORDINARY),
                root(engine.realm.map_iterator_prototype, capacity::ORDINARY),
                root(engine.realm.set_iterator_prototype, capacity::ORDINARY),
                root(ObjectId::NONE, capacity::ORDINARY),
                root(
                    engine.realm.object_prototype,
                    capacity::plain(capacity::ORDINARY.slots()),
                ),
            ],
            strings: engine.strings.reader(),
            fresh_objects: engine.objects.fresh_since_now(),
            fresh_scopes: engine.scopes.fresh_since_now(),
            fresh_strings: engine.strings.fresh_since_now(),
            fresh_runs: engine.runs.with(|runs| runs.fresh_since_now()),
            gate: std::sync::Arc::clone(&engine.jit.gate),
            epoch: engine
                .jit
                .gate
                .epoch
                .load(std::sync::atomic::Ordering::SeqCst),
            named: Named::default(),
            realm: std::rc::Rc::default(),
            layouts_changed: engine.watches.with(|watches| watches.layouts_changed()),
            lexicals_written: engine.watches.with(|watches| watches.lexicals_written()),
            transitions: FxHashMap::default(),
            rooms: FxHashMap::default(),
        })
    }

    /// Where an own layout keeps `key`, as the request copied its table.
    #[track_caller]
    fn own_lookup(&self, shape: ShapeId, key: PropertyKey) -> Option<Location> {
        let Some(table) = self
            .named
            .own
            .get(&shape.raw())
            .or_else(|| self.realm.own.get(&shape.raw()))
        else {
            abort("own layout")
        };
        table.get(key)
    }

    /// Whether the watched object's slot is unwritten since its watch began.
    #[track_caller]
    fn constant(&self, object: u32, slot: u32) -> bool {
        let Some(written) = self
            .named
            .watched
            .get(&object)
            .or_else(|| self.realm.watched.get(&object))
        else {
            abort_at("watches", object)
        };
        written.as_ref().is_some_and(|bits| {
            bits.get(slot as usize / 64)
                .is_none_or(|word| word >> (slot % 64) & 1 == 0)
        })
    }

    #[track_caller]
    fn shape(&self, id: ShapeId) -> &Shape {
        self.record(self.shapes, id.raw(), "fresh layout")
    }

    /// Where a layout keeps `key`, walked up its own chain.
    #[track_caller]
    fn lookup(&self, shape: ShapeId, key: PropertyKey) -> Option<Location> {
        let mut at = self.shape(shape);
        debug_assert!(
            !at.unlearned_dictionary(),
            "the builder reads a dictionary's layout no cache learned"
        );
        if at.unique() {
            return self.own_lookup(shape, key);
        }
        while at.parent.is_some() {
            if at.key == key {
                return Some(at.location);
            }
            at = self.shape(at.parent);
        }
        None
    }

    /// The layout that added the property at `slot` ([`Shapes::slot_owner`]).
    #[track_caller]
    fn slot_owner(&self, shape: ShapeId, slot: u32) -> Option<ShapeId> {
        if shape.is_none() || self.shape(shape).unique() {
            return None;
        }
        let mut at = shape;
        loop {
            let current = self.shape(at);
            if current.parent.is_none() || slot >= current.slot_count {
                return None;
            }
            if current.covers(slot) {
                return Some(at);
            }
            at = current.parent;
        }
    }

    // SAFETY, for the cells, a cage stays mapped for the engine's life. A handle the build reads
    // names a cell that was live when it was read, and no collection runs during a build.

    #[track_caller]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn object(&self, id: ObjectId) -> &Object {
        if self.fresh_objects.made_since(id.raw()) {
            abort("fresh object");
        }
        // SAFETY: as above, and a cell made before the request, whose bytes the request's channel
        // brought along.
        unsafe { &*crate::heap::cells::Cells::<Object>::at_in(self.objects, id) }
    }

    #[track_caller]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn scope(&self, id: ScopeId) -> &Scope {
        if self.fresh_scopes.made_since(id.raw()) {
            abort("fresh scope");
        }
        // SAFETY: as `object`.
        unsafe { &*crate::heap::cells::Cells::<Scope>::at_in(self.scopes, id) }
    }

    /// A string made since the request stops the build.
    #[track_caller]
    fn string(&self, id: StringId) -> crate::heap::string::Reader {
        if self.fresh_strings.made_since(id.raw()) {
            abort("fresh string");
        }
        self.strings
    }

    /// A slot of `held`, its spilled run read once, a newer run stopping the build.
    #[track_caller]
    fn slot(&self, held: &Object, index: u32) -> Value {
        let (run, inline) = held.spilled_at();
        if index >= inline {
            let (fresh, base) = &self.fresh_runs;
            // The run's cell begins at its header, the word before its first value.
            let handle = (run as usize).wrapping_sub(8).wrapping_sub(*base as usize)
                / crate::heap::cage::GRANULE;
            if u32::try_from(handle).is_ok_and(|handle| fresh.made_since(handle)) {
                abort("fresh run");
            }
        }
        held.slot_through(run, index)
    }

    #[track_caller]
    #[expect(
        clippy::unused_self,
        reason = "the slot is borrowed for as long as the places are"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn record<T>(&self, (base, len): (*const T, u32), index: u32, kind: &'static str) -> &T {
        if index >= len {
            abort(kind);
        }
        // SAFETY: a pinned slab, which stays where it is, and a slot it had at the request, which
        // a live id names (as above).
        unsafe { &*base.add(index as usize) }
    }
}

impl<'a> Live<'a> {
    fn engine(engine: &'a Engine) -> Self {
        Self(
            std::ptr::NonNull::from(engine).cast(),
            std::marker::PhantomData,
        )
    }

    fn places_of(places: &'a Places) -> Self {
        Self(
            std::ptr::NonNull::from(places)
                .cast::<u8>()
                .map_addr(|at| at | 1),
            std::marker::PhantomData,
        )
    }

    /// The engine, on its own thread.
    #[inline]
    fn engine_here(self) -> Option<&'a Engine> {
        // SAFETY: an untagged word is the address of the engine `'a` borrows.
        (self.0.addr().get() & 1 == 0).then(|| unsafe { self.0.cast::<Engine>().as_ref() })
    }

    #[inline]
    #[track_caller]
    fn get(self, kind: &'static str) -> &'a Engine {
        match self.engine_here() {
            Some(engine) => engine,
            None => abort(kind),
        }
    }

    /// Where the records are on the builder's thread, absent a collection since ([`Gate`]).
    #[inline]
    #[track_caller]
    fn places(self) -> Option<&'a Places> {
        if self.0.addr().get() & 1 == 0 {
            return None;
        }
        // SAFETY: a tagged word is the address of the places `'a` borrows, the tag cleared.
        let places = unsafe {
            self.0
                .map_addr(|at| std::num::NonZeroUsize::new(at.get() & !1).expect("an address"))
                .cast::<Places>()
                .as_ref()
        };
        #[cfg(test)]
        if let micros @ 1.. = SLOW.load(std::sync::atomic::Ordering::Relaxed) {
            std::thread::sleep(std::time::Duration::from_micros(u64::from(micros)));
        }
        if places.gate.epoch.load(std::sync::atomic::Ordering::Relaxed) != places.epoch {
            // Not busy from here, the unwinding reads nothing of the engine's, and the collection
            // waiting on this thread spun through all of it, 0.15 ms of each of prismjs's.
            places.gate.leave();
            abort("collection");
        }
        Some(places)
    }
}

/// Whether `pattern` is searched for as plain text, which compiled code does not search itself.
fn text_plan(engine: &Engine, pattern: u32) -> bool {
    engine
        .patterns
        .try_get(pattern)
        .is_some_and(|data| matches!(data.plan, crate::regexp::Plan::Literal(_)))
}

/// The engine as the builder reads it.
#[derive(Clone, Copy)]
pub(crate) struct View<'a> {
    engine: Live<'a>,
    pub(crate) objects: Objects<'a>,
    pub(crate) shapes: Shapes<'a>,
    pub(crate) functions: Functions<'a>,
    pub(crate) codes: Codes<'a>,
    pub(crate) scopes: Scopes<'a>,
    pub(crate) strings: Strings<'a>,
    pub(crate) watches: Watches<'a>,
    pub(crate) jit: Jit<'a>,
    pub(crate) host_classes: HostClasses<'a>,
    pub(crate) realm: &'a crate::realm::Realm,
    pub(crate) realm_index: u32,
    pub(crate) protos: u32,
    /// `Engine::name_epoch`, which a site's `Learned::NameGlobal` is good for.
    pub(crate) name_epoch: u32,
    /// What `instanceof` answered before (`Engine::instances`), for constant right sides.
    pub(crate) instances: &'a [crate::engine::Instance],
    /// Where [`View::instances`] holds each constructor's records (`Engine::instance_index`).
    pub(crate) instance_index: Option<&'a crate::engine::InstanceIndex>,
    pub(crate) type_of_names: Option<[StringId; 8]>,
    /// The interpreter's frames and stack, for an entry at a loop header (`Builder::bet_on_entry`).
    pub(crate) frames: &'a [crate::engine::Frame],
    pub(crate) stack: &'a [Value],
    pub(crate) has_html_dda: bool,
    /// Whether a step budget counts every turn of a loop at its poll (`Engine::set_step_budget`).
    pub(crate) counted: bool,
    pub(crate) regexp_literals: &'a FxHashMap<(StringId, StringId), u32>,
    pub(crate) config: &'a crate::host::Config,
    /// The bodies' feedback as copied at the request ([`View::feedback`]).
    copies: Option<&'a Copies>,
}

/// The feedback of the bodies a build is expected to read, copied at its request.
#[derive(Debug)]
pub(crate) struct Copies {
    bodies: FxHashMap<u32, FeedbackCopy>,
    /// Every body the walk named, copied or not ([`Codes`]).
    codes: FxHashMap<u32, Held>,
    /// What the builder works out about each body ([`View::analysis`]).
    analyses:
        std::cell::RefCell<FxHashMap<u32, std::rc::Rc<Result<super::build::Analysis, String>>>>,
    /// The regular expressions the copied bodies make, and the engine's switches.
    regexp_literals: FxHashMap<(StringId, StringId), u32>,
    /// Which of their patterns are searched for as plain text ([`View::text_pattern`]).
    text_patterns: rustc_hash::FxHashSet<u32>,
    config: Box<crate::host::Config>,
    /// What the engine answers of each function the copied feedback names, from its own tables.
    answers: FxHashMap<u32, Answers>,
    /// And what the compiler keeps of them, their losses ([`feedback::failed`]).
    ///
    /// [`feedback::failed`]: super::feedback::failed
    lost: FxHashMap<u32, FxHashMap<rockjumper_jit::opt::graph::Site, super::feedback::Lost>>,
    compiles: FxHashMap<u32, u8>,
    no_inline: rustc_hash::FxHashSet<u32>,
    /// The windows builds before read, as they were at the request ([`Jit::window_asked`]).
    ///
    /// [`Jit::window_asked`]: super::driver::Jit::window_asked
    windows: Vec<(u32, Option<[u64; 2]>)>,
    /// Whether the request's body follows one built at a loop's entry (`Jit::regularized`).
    follows_an_entry: bool,
    generic_after: u8,
    forced: bool,
    profiling: bool,
    /// Whether no standard prototype had an element (`World::no_elements`).
    no_elements: bool,
    /// The realm and the engine's words as they stood.
    realm: Box<crate::realm::Realm>,
    places: Box<Places>,
    pub(crate) realm_index: u32,
    protos: u32,
    name_epoch: u32,
    instances: Option<std::sync::Arc<crate::engine::InstanceCopy>>,
    type_of_names: Option<[StringId; 8]>,
    has_html_dda: bool,
    counted: bool,
    /// The host's classes as the request found them.
    host_classes: std::sync::Arc<crate::host::class::ClassFacts>,
    /// The interpreter frame's locals of the request's body, for a loop entry's bets.
    entry: Option<(u32, Vec<Value>)>,
    pub(crate) misses: [std::sync::atomic::AtomicU32; 2],
}

impl Copies {
    /// The own layouts the request's walk copied the tables of.
    #[cfg(test)]
    #[cfg_attr(
        miri,
        expect(
            dead_code,
            reason = "read only where code is compiled, which Miri leaves out"
        )
    )]
    pub(crate) fn own_layouts(&self) -> Vec<ShapeId> {
        self.places
            .named
            .own
            .keys()
            .map(|&raw| ShapeId::from_raw(raw))
            .collect()
    }

    /// The feedback a build of `root` reads, copied at its request.
    pub(crate) fn at_request(
        engine: &Engine,
        root: CodeId,
        closure: Option<ObjectId>,
        plan: &super::plan::Plan,
        tier: rockjumper_jit::CompilationTier,
    ) -> Box<Self> {
        use super::plan;
        use rockjumper_jit::CompilationTier as Tier;
        let view = View::of(engine);
        let fast = tier == Tier::Fast;
        let (most, chain_most) = if fast {
            (
                rockjumper_jit::fast_inline().0,
                rockjumper_jit::fast_inline().2 + 1,
            )
        } else {
            (plan::most(), plan::depth_small())
        };
        // Sized for a request's usual walk, which grew each map through several rehashes.
        let mut bodies: FxHashMap<u32, FeedbackCopy> =
            FxHashMap::with_capacity_and_hasher(8, rustc_hash::FxBuildHasher);
        let mut codes: FxHashMap<u32, Held> =
            FxHashMap::with_capacity_and_hasher(16, rustc_hash::FxBuildHasher);
        let mut functions: Vec<u32> = Vec::new();
        // Each body with how many general callees deep and how long a chain it stands at, the
        // shallowest first.
        // The bodies builds of this root stopped at before, which the walk does not reach.
        let asked: Vec<CodeId> = engine
            .jit
            .bodies_asked
            .borrow()
            .get(&root.raw())
            .into_iter()
            .flatten()
            .map(|&body| CodeId::from_raw(body))
            .filter(|&body| engine.codes.try_get(body).is_some())
            .collect();
        let mut next: std::collections::VecDeque<(CodeId, usize, usize)> = std::iter::once(root)
            .chain(plan.bodies())
            .chain(asked)
            .map(|id| (id, 0, 1))
            .collect();
        while let Some((id, general, chain)) = next.pop_front() {
            if bodies.contains_key(&id.raw()) {
                continue;
            }
            let code = engine.codes.get(id);
            codes
                .entry(id.raw())
                .or_insert_with(|| Held::of(engine, code));
            let mut copy = FeedbackCopy::of(code);
            copy.forget_dead_holders(|holder| engine.objects.try_get(holder).is_some());
            let mut named = Vec::new();
            bodies_named(
                view,
                &copy,
                (id == root).then_some(closure).flatten(),
                &mut named,
                &mut functions,
            );
            if chain < chain_most {
                named.extend(
                    code.constants
                        .iter()
                        .filter_map(|constant| match *constant {
                            crate::bytecode::Constant::Function(body) => Some((body, false)),
                            _ => None,
                        }),
                );
                for (callee, twin) in named {
                    let held = codes
                        .entry(callee.raw())
                        .or_insert_with(|| Held::of(engine, engine.codes.get(callee)));
                    let size = held.code.instrs.len();
                    let small = size <= plan::small();
                    let fits = twin
                        || (size <= most
                            && (fast || small || general + 1 < plan::depth())
                            && (plan::inlinable(view, root, callee, false)
                                || plan::inlinable(view, root, callee, true)));
                    if fits {
                        next.push_back((callee, general + usize::from(!small && !twin), chain + 1));
                    }
                }
            }
            bodies.insert(id.raw(), copy);
        }
        let jit = &engine.jit;
        let mut places = Places::of(engine);
        // The layout a generator body's own generators are made of, its function's `prototype`'s.
        if let Some(function) = closure
            && super::build::makes_its_generator(engine.codes.get(root))
            && let Some((_, _, prototype)) = engine.prototype_of_constructor(function)
        {
            let capacity = crate::heap::object::capacity::ORDINARY;
            places.roots[4] = (
                prototype,
                capacity,
                engine.shapes.root_of(prototype, capacity),
            );
        }
        let mut lines: Vec<&crate::bytecode::Cache> =
            Vec::with_capacity(bodies.values().map(FeedbackCopy::line_count).sum());
        lines.extend(bodies.values().flat_map(FeedbackCopy::lines));
        // The transitions of the lines' names builds stopped at before, under layouts no line held.
        {
            let asked = engine.jit.transitions_asked.borrow();
            if !asked.is_empty() {
                let mut named = rustc_hash::FxHashSet::default();
                for line in lines.iter().filter(|line| line.has_key()) {
                    if !named.insert(line.key) {
                        continue;
                    }
                    for &shape in asked.get(&line.key).into_iter().flatten() {
                        let layout = ShapeId::from_raw(shape);
                        if engine.shapes.try_get(layout).is_some() {
                            let to = engine.shapes.transition(
                                layout,
                                line.key,
                                crate::heap::shape::Attributes::DEFAULT,
                            );
                            places.transitions.insert((shape, line.key), to);
                        }
                    }
                }
            }
        }
        for &line in &lines {
            // The layout adding the line's name leads to, for an adding store.
            let adds = matches!(
                line.learned,
                crate::bytecode::Learned::AddProp | crate::bytecode::Learned::Definition
            );
            if adds && line.shape.is_some() && engine.shapes.try_get(line.shape).is_some() {
                let to = engine.shapes.transition(
                    line.shape,
                    line.key,
                    crate::heap::shape::Attributes::DEFAULT,
                );
                places.transitions.insert((line.shape.raw(), line.key), to);
            }
            if line.next.is_some() && engine.shapes.try_get(line.next).is_some() {
                places
                    .rooms
                    .insert(line.next.raw(), engine.shapes.room_after(line.next, 0));
            }
            // An accessor's getter and setter, which the builder may call by their fast paths.
            if matches!(
                line.learned,
                crate::bytecode::Learned::Getter
                    | crate::bytecode::Learned::Setter
                    | crate::bytecode::Learned::OwnAccessor
            ) && let Some(holder) = engine.objects.try_get(line.holder)
            {
                functions.extend(
                    [line.slot, line.slot + 1]
                        .into_iter()
                        .filter_map(|slot| holder.slot(slot).as_object())
                        .map(ObjectId::raw),
                );
            }
        }
        places.realm = Named::realm(engine);
        places.named.walk(
            engine,
            functions
                .iter()
                .map(|&function| ObjectId::from_raw(function))
                .chain(lines.iter().map(|line| line.holder)),
            lines.iter().flat_map(|line| [line.shape, line.next]),
            Some(&places.realm),
        );
        functions.sort_unstable();
        functions.dedup();
        let mut answers =
            FxHashMap::with_capacity_and_hasher(functions.len(), rustc_hash::FxBuildHasher);
        answers.extend(
            functions
                .into_iter()
                .filter(|&function| {
                    engine
                        .objects
                        .try_get(ObjectId::from_raw(function))
                        .is_some()
                })
                .map(|function| (function, Answers::of(engine, ObjectId::from_raw(function)))),
        );
        let analyses = codes
            .iter()
            .filter_map(|(&id, held)| {
                Some((id, std::rc::Rc::clone(held.code.tables.0.analysis.get()?)))
            })
            .collect();
        let regexp_literals = codes
            .values()
            .flat_map(|held| held.code.constants.iter())
            .filter_map(|constant| match *constant {
                crate::bytecode::Constant::RegExp { pattern, flags, .. } => Some((
                    (pattern, flags),
                    *engine.regexp_literals.get(&(pattern, flags))?,
                )),
                _ => None,
            })
            .collect::<FxHashMap<_, _>>();
        let text_patterns = regexp_literals
            .values()
            .copied()
            .filter(|&pattern| text_plan(engine, pattern))
            .collect();
        // Boxed where it is made, a request hands it on and moves it no more.
        Box::new(Self {
            analyses: std::cell::RefCell::new(analyses),
            regexp_literals,
            text_patterns,
            config: engine.config.clone(),
            answers,
            lost: bodies
                .keys()
                .filter_map(|&id| Some((id, jit.failed.get(&id)?.clone())))
                .collect(),
            compiles: bodies
                .keys()
                .filter_map(|&id| Some((id, *jit.compiles.get(&id)?)))
                .collect(),
            no_inline: bodies
                .keys()
                .copied()
                .filter(|&id| jit.no_inline(root, CodeId::from_raw(id)))
                .collect(),
            windows: jit
                .windows_asked
                .borrow()
                .iter()
                .map(|&index| (index, jit.window(index)))
                .collect(),
            follows_an_entry: jit.regularized.contains(&root.raw()),
            generic_after: jit.generic_after,
            forced: jit.forced,
            profiling: jit.profiling,
            no_elements: jit.no_elements(),
            realm: engine.realm.clone(),
            places,
            realm_index: engine.realm_index,
            protos: engine.protos,
            name_epoch: engine.name_epoch,
            // Only for a build that can ask about an `instanceof`, a copy of the whole table for
            // every request would grow with the table, and one shared until the table changes.
            instances: codes
                .values()
                .any(|held| {
                    held.code
                        .flags
                        .contains(crate::bytecode::CodeFlags::INSTANCEOF)
                })
                .then(|| engine.instances_shared())
                .flatten(),
            type_of_names: engine.type_of_names,
            has_html_dda: engine.has_html_dda,
            counted: engine.max_steps != u64::MAX,
            host_classes: std::sync::Arc::clone(&engine.host_classes.facts),
            entry: engine
                .frames
                .last()
                .filter(|frame| frame.code == root)
                .map(|frame| {
                    let locals = engine.codes.get(root).locals as usize;
                    (
                        root.raw(),
                        engine
                            .stack
                            .get(frame.base..)
                            .map_or_else(Vec::new, |held| held[..locals.min(held.len())].to_vec()),
                    )
                }),
            bodies,
            codes,
            misses: Default::default(),
        })
    }

    /// Whether the request copied body `id`'s feedback, counted a miss where not.
    fn holds(&self, id: u32) -> bool {
        let held = self.bodies.contains_key(&id);
        if !held {
            self.misses[1].fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        held
    }

    /// The epoch of the engine's gate at the request ([`Gate`]).
    pub(crate) fn epoch(&self) -> u32 {
        self.places.epoch
    }

    /// How many bodies' feedback it holds.
    pub(crate) fn len(&self) -> usize {
        self.bodies.len()
    }

    /// Keeps the builder thread's analyses on bodies still without one, once answered.
    pub(crate) fn keep_analyses(&self) {
        for (id, analysis) in self.analyses.take() {
            if let Some(held) = self.codes.get(&id) {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a body keeps the first analysis it is given"
                )]
                let _ = held.code.tables.0.analysis.set(analysis);
            }
        }
    }
}

/// What the engine answers of a function from its own tables, as at the request.
#[derive(Debug)]
struct Answers {
    creation: Option<(ShapeId, u32, ObjectId, ShapeId)>,
    creation_facts: Option<(ShapeId, u32, ObjectId, ShapeId)>,
    spec: Option<(
        &'static crate::host::native::HostFunctionSpec,
        Option<crate::host::native::Receiver>,
    )>,
    fast: Option<crate::host::native::Fast>,
    wasm: Option<crate::wasm::tier::Direct>,
    /// A class's private methods `new` puts on its instance, from its first layout, the additions
    /// going by layouts the request does not copy otherwise. For a derived class, from the layout
    /// its `super()` answered the last time the engine installed them.
    private: Option<(ShapeId, Option<Additions>)>,
}

/// The slot, the layout after and the method of each private method a new instance is given.
type Additions = Vec<(u32, ShapeId, Value)>;

impl Answers {
    fn of(engine: &Engine, function: ObjectId) -> Self {
        // `creation_of` is the facts where the instances' layout is settled, the constructor's
        // `prototype` read once for both.
        let creation_facts = engine.creation_facts_of(function);
        let creation = creation_facts.filter(|&(.., root)| root.is_some());
        let private = match *engine.objects.get(function).data() {
            ObjectData::Function { state, .. } if engine.functions.get(state).private_methods => {
                let held = engine.functions.get(state);
                let from = if matches!(held.constructor, crate::function::ConstructorKind::Derived)
                {
                    engine.installed_from(held.fields)
                } else {
                    creation.map(|(.., shape)| shape)
                };
                from.map(|shape| (shape, engine.private_method_additions(function, shape)))
            }
            _ => None,
        };
        Self {
            creation,
            creation_facts,
            spec: engine.spec_of(function),
            fast: engine.fast_host_of(function),
            wasm: crate::wasm::tier::direct_of(engine, function),
            private,
        }
    }
}

/// A body as its request copied it, with the cells the builder reads.
#[derive(Debug)]
struct Held {
    code: std::rc::Rc<Code>,
    shared_state: crate::heap::object::FunctionId,
    module_scope: ScopeId,
}

impl Held {
    fn of(engine: &Engine, code: &std::rc::Rc<Code>) -> Self {
        let module_scope = engine
            .modules
            .get(code.module.get() as usize)
            .map_or(ScopeId::NONE, |module| module.scope);
        Self {
            code: std::rc::Rc::clone(code),
            shared_state: code.shared_state.get(),
            module_scope,
        }
    }
}

/// The bodies `copy`'s feedback names, each with whether it is a native's twin.
fn bodies_named(
    view: View<'_>,
    copy: &FeedbackCopy,
    closure: Option<ObjectId>,
    into: &mut Vec<(CodeId, bool)>,
    functions: &mut Vec<u32>,
) {
    use crate::bytecode::Learned;
    let mut function = |function: u32| {
        functions.push(function);
        if let Some(body) = super::plan::plain_body(view, function) {
            into.push((body, false));
            // A class's constructor runs its parents' as `super(…)`, every body up its chain
            // (`Builder::ending`).
            let mut at = ObjectId::from_raw(function);
            for _ in 0..16 {
                at = view.ordinary_prototype_of(at);
                let Some(body) = (!at.is_none())
                    .then(|| super::plan::plain_body(view, at.raw()))
                    .flatten()
                else {
                    break;
                };
                functions.push(at.raw());
                into.push((body, false));
            }
            return;
        }
        // A native's twin, by either count of arguments (`Engine::made_twin_for`).
        for argc in [0, 2] {
            if let Some(twin) = view.made_twin_for(ObjectId::from_raw(function), argc)
                && let Some(body) = view.code_of_function(Value::object(twin.raw()))
            {
                functions.push(twin.raw());
                into.push((body, true));
            }
        }
    };
    for callee in copy.callees().chain(closure.map(ObjectId::raw)) {
        function(callee);
    }
    for line in copy.lines() {
        match line.learned {
            Learned::OwnAccessor | Learned::ProxyTrap if line.holder.is_some() => {
                function(line.holder.raw());
            }
            Learned::Getter if line.holder.is_some() && line.generation == view.protos => {
                let getter = view
                    .objects
                    .try_get(line.holder)
                    .map_or(Value::UNDEFINED, |held| held.slot(line.slot));
                if getter.is_object() {
                    function(getter.as_handle());
                }
            }
            _ => {}
        }
    }
    // The bodies sites called closures of that have died since, which the build may write out
    // behind a check of the callee's body.
    into.extend(
        copy.dead_bodies()
            .filter(|&body| view.codes.try_get(body).is_some())
            .map(|body| (body, false)),
    );
}

impl<'a> View<'a> {
    /// The builder thread's view, its copies alone, every other read stopping the build.
    pub(crate) fn on_worker(copies: &'a Copies) -> Self {
        let live = Live::places_of(&copies.places);
        Self {
            engine: live,
            objects: Objects(live),
            shapes: Shapes(live),
            functions: Functions(live),
            codes: Codes(live, Some(copies)),
            scopes: Scopes(live),
            strings: Strings(live),
            watches: Watches(live),
            jit: Jit(live, Some(copies)),
            host_classes: HostClasses(&copies.host_classes),
            realm: &copies.realm,
            realm_index: copies.realm_index,
            protos: copies.protos,
            name_epoch: copies.name_epoch,
            instances: copies
                .instances
                .as_deref()
                .map_or(&[][..], |held| &*held.table),
            instance_index: copies.instances.as_deref().map(|held| &held.index),
            type_of_names: copies.type_of_names,
            frames: &[],
            stack: &[],
            has_html_dda: copies.has_html_dda,
            counted: copies.counted,
            regexp_literals: &copies.regexp_literals,
            config: &copies.config,
            copies: Some(copies),
        }
    }

    /// The engine, its bodies' feedback read from `copies`.
    pub(crate) fn with_copies(engine: &'a Engine, copies: Option<&'a Copies>) -> Self {
        let Some(held) = copies else {
            return Self::of(engine);
        };
        Self {
            copies,
            jit: Jit(Live::engine(engine), copies),
            codes: Codes(Live::engine(engine), copies),
            realm: &held.realm,
            realm_index: held.realm_index,
            protos: held.protos,
            name_epoch: held.name_epoch,
            instances: held
                .instances
                .as_deref()
                .map_or(&[][..], |held| &*held.table),
            instance_index: held.instances.as_deref().map(|held| &held.index),
            type_of_names: held.type_of_names,
            has_html_dda: held.has_html_dda,
            counted: held.counted,
            ..Self::of(engine)
        }
    }

    /// The values `code`'s locals hold in the top interpreter frame.
    pub(crate) fn entry_locals(self, code: CodeId) -> Option<&'a [Value]> {
        if let Some(copies) = self.copies {
            return copies
                .entry
                .as_ref()
                .filter(|&&(held, _)| held == code.raw())
                .map(|(_, values)| values.as_slice());
        }
        let frame = self.frames.last().filter(|frame| frame.code == code)?;
        self.stack.get(frame.base..)
    }

    /// What body `id` has seen, copied at the request or read from its cells.
    #[track_caller]
    pub(crate) fn feedback(self, id: CodeId) -> &'a dyn Feedback {
        if let Some(held) = self.copies.and_then(|copies| copies.bodies.get(&id.raw())) {
            return held;
        }
        if self.engine.engine_here().is_none() {
            abort("feedback");
        }
        let code: &'a Code = self.codes.get(id);
        if let Some(copies) = self.copies {
            let privileged = code.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED);
            copies.misses[usize::from(!privileged)]
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        code
    }

    pub(crate) fn of(engine: &'a Engine) -> Self {
        let live = Live::engine(engine);
        Self {
            engine: live,
            objects: Objects(live),
            shapes: Shapes(live),
            functions: Functions(live),
            codes: Codes(live, None),
            scopes: Scopes(live),
            strings: Strings(live),
            watches: Watches(live),
            jit: Jit(live, None),
            host_classes: HostClasses(&engine.host_classes.facts),
            realm: &engine.realm,
            realm_index: engine.realm_index,
            protos: engine.protos,
            name_epoch: engine.name_epoch,
            instances: engine
                .instances
                .as_deref()
                .map_or(&[][..], |held| &held[..]),
            instance_index: Some(&engine.instance_index),
            type_of_names: engine.type_of_names,
            frames: &engine.frames,
            stack: &engine.stack,
            has_html_dda: engine.has_html_dda,
            counted: engine.max_steps != u64::MAX,
            regexp_literals: &engine.regexp_literals,
            config: &engine.config,
            copies: None,
        }
    }

    // what the engine works out, asked of it as the builder asked it

    #[track_caller]
    pub(crate) fn addition_holds(&self, before: ShapeId, key: PropertyKey) -> bool {
        if let Some(engine) = self.engine.engine_here() {
            return engine.addition_holds(before, key);
        }
        let Some(shape) = self.shapes.try_get(before) else {
            return false;
        };
        if self.shapes.lookup(before, key).is_some() {
            return false;
        }
        let mut at = shape.proto;
        for _ in 0..crate::runtime::PROTOTYPE_WALK {
            if at.is_none() {
                return true;
            }
            let held = self.objects.get(at);
            if let Some(location) = self.shapes.lookup(held.shape, key) {
                return location.attributes.is_direct_data() && location.attributes.is_writable();
            }
            // A host exotic object and a proxy answer for themselves, and neither is plain.
            let plain = match *held.data() {
                ObjectData::Ordinary { .. }
                | ObjectData::Function { .. }
                | ObjectData::Error
                | ObjectData::Date(_) => true,
                ObjectData::Array { .. } => key != self.realm.keys.length,
                _ => false,
            };
            if !plain {
                return false;
            }
            at = self.shapes.get(held.shape).proto;
        }
        false
    }

    #[track_caller]
    pub(crate) fn code_of_function(&self, function: Value) -> Option<CodeId> {
        if let Some(engine) = self.engine.engine_here() {
            return engine.code_of_function(function);
        }
        if !function.is_object() {
            return None;
        }
        let ObjectData::Function { state, .. } = *self
            .objects
            .get(ObjectId::from_raw(function.as_handle()))
            .data()
        else {
            return None;
        };
        match self.functions.get(state).kind {
            crate::function::FunctionKind::Js { code, .. } => Some(code),
            _ => None,
        }
    }

    #[track_caller]
    pub(crate) fn creation_facts_of(
        &self,
        constructor: ObjectId,
    ) -> Option<(ShapeId, u32, ObjectId, ShapeId)> {
        match self.engine.engine_here() {
            Some(engine) => engine.creation_facts_of(constructor),
            None => self.answers(constructor, "creation facts").creation_facts,
        }
    }

    #[track_caller]
    pub(crate) fn creation_of(
        &self,
        constructor: ObjectId,
    ) -> Option<(ShapeId, u32, ObjectId, ShapeId)> {
        match self.engine.engine_here() {
            Some(engine) => engine.creation_of(constructor),
            None => self.answers(constructor, "creation").creation,
        }
    }

    #[track_caller]
    /// The exported WebAssembly function `function` is ([`Direct`]).
    ///
    /// [`Direct`]: crate::wasm::tier::Direct
    pub(crate) fn wasm_direct(&self, function: ObjectId) -> Option<crate::wasm::tier::Direct> {
        match self.engine.engine_here() {
            Some(engine) => crate::wasm::tier::direct_of(engine, function),
            None => self
                .copies
                .and_then(|copies| copies.answers.get(&function.raw()))
                .and_then(|answers| answers.wasm.clone()),
        }
    }

    pub(crate) fn fast_host_of(&self, function: ObjectId) -> Option<crate::host::native::Fast> {
        match self.engine.engine_here() {
            Some(engine) => engine.fast_host_of(function),
            // A function the request named no answers for is called the general way.
            None => self
                .copies
                .and_then(|copies| copies.answers.get(&function.raw()))
                .and_then(|answers| answers.fast),
        }
    }

    #[track_caller]
    pub(crate) fn follow_link(&self, scope: ScopeId, index: u32) -> (ScopeId, u32) {
        if let Some(engine) = self.engine.engine_here() {
            return engine.follow_link(scope, index);
        }
        match self.scopes.get(scope).links().get(index as usize) {
            Some(link) if link.scope.is_some() => (link.scope, link.index),
            _ => (scope, index),
        }
    }

    #[track_caller]
    pub(crate) fn global_lexical_slot(&self, key: PropertyKey) -> Option<(ScopeId, u32)> {
        // The realm's words, the engine's own on its thread, the request's on the builder's.
        let PropertyKey::Name(name) = key else {
            return None;
        };
        self.realm.global_lexicals.get(&name).copied()
    }

    #[track_caller]
    pub(crate) fn home_of(&self, function: ObjectId) -> ObjectId {
        if let Some(engine) = self.engine.engine_here() {
            return engine.home_of(function);
        }
        if function.is_none() {
            return ObjectId::NONE;
        }
        let ObjectData::Function { state, .. } = *self.objects.get(function).data() else {
            return ObjectId::NONE;
        };
        match self.functions.get(state).kind {
            crate::function::FunctionKind::Js { home, .. } => home,
            _ => ObjectId::NONE,
        }
    }

    #[track_caller]
    pub(crate) fn is_callable(&self, value: Value) -> bool {
        if let Some(engine) = self.engine.engine_here() {
            return engine.is_callable(value);
        }
        if !value.is_object() {
            return false;
        }
        match *self
            .objects
            .get(ObjectId::from_raw(value.as_handle()))
            .data()
        {
            ObjectData::Proxy { flags, .. } => flags & ObjectData::PROXY_CALLABLE != 0,
            ref data => data.is_callable(),
        }
    }

    #[track_caller]
    pub(crate) fn made_twin_for(&self, native: ObjectId, argc: u32) -> Option<ObjectId> {
        crate::builtins::twins::made_twin_in(self.realm, native, argc)
    }

    #[track_caller]
    pub(crate) fn ordinary_indexed(&self, object: ObjectId) -> bool {
        if let Some(engine) = self.engine.engine_here() {
            return engine.ordinary_indexed(object);
        }
        match *self.objects.get(object).data() {
            ObjectData::Ordinary { .. }
            | ObjectData::Array { .. }
            | ObjectData::Function { .. }
            | ObjectData::Date(_)
            | ObjectData::Error => true,
            ObjectData::Primitive(value) => !value.is_string(),
            _ => false,
        }
    }

    #[track_caller]
    pub(crate) fn ordinary_prototype_of(&self, object: ObjectId) -> ObjectId {
        self.shapes.get(self.objects.get(object).shape).proto
    }

    #[track_caller]
    pub(crate) fn private_method_additions(
        &self,
        function: ObjectId,
        from: ShapeId,
    ) -> Option<Vec<(u32, ShapeId, Value)>> {
        if let Some(engine) = self.engine.engine_here() {
            return engine.private_method_additions(function, from);
        }
        // As the request answered it, and none for a layout it was not asked of.
        match &self.answers(function, "private methods").private {
            Some((shape, additions)) if *shape == from => additions.clone(),
            _ => None,
        }
    }

    #[track_caller]
    pub(crate) fn prototype_is_fixed(&self, constructor: ObjectId) -> bool {
        if let Some(engine) = self.engine.engine_here() {
            return engine.prototype_is_fixed(constructor);
        }
        let target = self.objects.get(constructor);
        matches!(*target.data(), ObjectData::Function { .. })
            && self
                .shapes
                .lookup(target.shape, self.realm.keys.prototype)
                .is_some_and(|location| {
                    location.attributes.is_direct_data()
                        && !location.attributes.is_writable()
                        && !location.attributes.is_configurable()
                })
    }

    #[track_caller]
    pub(crate) fn prototype_of_constructor(
        &self,
        constructor: ObjectId,
    ) -> Option<(ShapeId, u32, ObjectId)> {
        if let Some(engine) = self.engine.engine_here() {
            return engine.prototype_of_constructor(constructor);
        }
        let target = self.objects.get(constructor);
        if !matches!(*target.data(), ObjectData::Function { .. }) {
            return None;
        }
        let location = self
            .shapes
            .lookup(target.shape, self.realm.keys.prototype)?;
        if !location.attributes.is_direct_data() {
            return None;
        }
        let prototype = self.slot(target, location.slot);
        prototype.is_object().then(|| {
            (
                target.shape,
                location.slot,
                ObjectId::from_raw(prototype.as_handle()),
            )
        })
    }

    #[track_caller]
    pub(crate) fn spec_of(
        self,
        function: ObjectId,
    ) -> Option<(
        &'static crate::host::native::HostFunctionSpec,
        Option<crate::host::native::Receiver>,
    )> {
        match self.engine.engine_here() {
            Some(engine) => engine.spec_of(function),
            // A function the request named no answers for is called the general way.
            None => self
                .copies
                .and_then(|copies| copies.answers.get(&function.raw()))
                .and_then(|answers| answers.spec),
        }
    }

    #[track_caller]
    pub(crate) fn fits(&self, fit: crate::heap::shape::Fit, value: Value) -> bool {
        if let Some(engine) = self.engine.engine_here() {
            return engine.fits(fit, value);
        }
        value.is_empty()
            || fit.rep.fits(value)
                && (fit.field_type.is_none()
                    || !value.is_object()
                    || self
                        .objects
                        .get(ObjectId::from_raw(value.as_handle()))
                        .shape
                        == fit.field_type)
    }

    /// A slot of `held` through its spilled run as read once ([`Places::slot`]).
    #[track_caller]
    pub(crate) fn slot(&self, held: &Object, index: u32) -> Value {
        match self.engine.places() {
            Some(places) => places.slot(held, index),
            None => held.slot(index),
        }
    }

    /// The scope of the module body `code` was written in, once it has one.
    #[track_caller]
    pub(crate) fn module_scope_of(&self, code: CodeId) -> Option<ScopeId> {
        let scope = match self.engine.engine_here() {
            Some(engine) => engine
                .modules
                .get(engine.codes.get(code).module.get() as usize)
                .map_or(ScopeId::NONE, |module| module.scope),
            None => self.held(code, "module").module_scope,
        };
        scope.is_some().then_some(scope)
    }

    /// The functions' shared state body `code` has, once a function has been made of it.
    pub(crate) fn shared_state_of(&self, code: CodeId) -> crate::heap::object::FunctionId {
        match self.engine.engine_here() {
            Some(engine) => engine.codes.get(code).shared_state.get(),
            None => self.held(code, "body").shared_state,
        }
    }

    /// What the builder works out about body `code` before building it, once.
    pub(crate) fn analysis(
        &self,
        code: CodeId,
    ) -> Result<&'a super::build::Analysis, super::build::Refusal> {
        let Some(copies) = self.copies.filter(|_| self.engine.engine_here().is_none()) else {
            return super::build::analysis_of(self.codes.get(code));
        };
        let body = &self.held(code, "body").code;
        let mut analyses = copies.analyses.borrow_mut();
        let held = analyses
            .entry(code.raw())
            .or_insert_with(|| std::rc::Rc::new(super::build::Analysis::of(body, None)));
        let held = std::ptr::from_ref::<Result<super::build::Analysis, String>>(held);
        // SAFETY: the `Rc`'s allocation stays where it is for as long as the copies hold it, the
        // map only grows during a build, and gives its entries up only once the build is answered
        // ([`Copies::keep_analyses`]), and `'a` borrows the copies.
        unsafe { &*held }.as_ref().map_err(Clone::clone)
    }

    /// What the engine answered of `function` at the request.
    #[track_caller]
    fn answers(&self, function: ObjectId, kind: &'static str) -> &'a Answers {
        match self
            .copies
            .and_then(|copies| copies.answers.get(&function.raw()))
        {
            Some(answers) => answers,
            None => abort(kind),
        }
    }

    /// The body `code` as the request copied it, else the build stops.
    fn held(&self, code: CodeId, kind: &'static str) -> &'a Held {
        match self.copies.and_then(|copies| copies.codes.get(&code.raw())) {
            Some(held) => held,
            None if kind == "body" => abort_at(FRESH_BODY, code.raw()),
            None => abort(kind),
        }
    }

    #[track_caller]
    pub(crate) fn length_key(&self) -> PropertyKey {
        self.realm.keys.length
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Objects<'a>(Live<'a>);

impl<'a> Objects<'a> {
    #[track_caller]
    pub(crate) fn get(self, id: ObjectId) -> &'a Object {
        match self.0.places() {
            Some(places) => places.object(id),
            None => self.0.get("object").objects.get(id),
        }
    }

    /// An object that may be there, `None` for one made since the request.
    #[track_caller]
    pub(crate) fn try_get(self, id: ObjectId) -> Option<&'a Object> {
        match self.0.places() {
            Some(places) => (!id.is_none() && !places.fresh_objects.made_since(id.raw()))
                .then(|| places.object(id)),
            None => self.0.get("object").objects.try_get(id),
        }
    }
}

/// The layouts.
#[derive(Clone, Copy)]
pub(crate) struct Shapes<'a>(Live<'a>);

impl<'a> Shapes<'a> {
    #[track_caller]
    pub(crate) fn get(self, id: ShapeId) -> &'a Shape {
        match self.0.places() {
            Some(places) => places.record(places.shapes, id.raw(), "fresh layout"),
            None => self.0.get("layout record").shapes.get(id),
        }
    }

    #[track_caller]
    pub(crate) fn try_get(self, id: ShapeId) -> Option<&'a Shape> {
        match self.0.places() {
            Some(places) => {
                (!id.is_none()).then(|| places.record(places.shapes, id.raw(), "fresh layout"))
            }
            None => self.0.get("layout record").shapes.try_get(id),
        }
    }

    /// A layout's base (`Shapes::base`), off the engine's thread as at the request or since.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn base(self, id: ShapeId) -> ShapeId {
        match self.0.places() {
            Some(places) if id.raw() < places.bases.1 => {
                // SAFETY: a slot of the pinned table the request saw, which stays where it is.
                let held = unsafe { &*places.bases.0.add(id.raw() as usize) };
                crate::heap::shape::base_of(held.load(std::sync::atomic::Ordering::Relaxed))
            }
            Some(_) => ShapeId::NONE,
            None => self.0.get("layout bases").shapes.base(id),
        }
    }

    /// How many layouts have `base` for theirs (`Shapes::width`).
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn width(self, base: ShapeId) -> u32 {
        match self.0.places() {
            Some(places) if base.raw() < places.widths.1 => {
                // SAFETY: a slot of the pinned table the request saw, which stays where it is.
                let held = unsafe { &*places.widths.0.add(base.raw() as usize) };
                held.load(std::sync::atomic::Ordering::Relaxed)
            }
            Some(_) => 0,
            None => self.0.get("layout widths").shapes.width(base),
        }
    }

    #[track_caller]
    pub(crate) fn root_of(
        self,
        proto: ObjectId,
        capacity: rockjumper_jit::layout::Capacity,
    ) -> Option<ShapeId> {
        if let Some(places) = self.0.places() {
            let held = places
                .roots
                .iter()
                .find(|&&(at, of, _)| at == proto && of == capacity);
            let Some(held) = held else {
                abort("layout roots")
            };
            return held.2;
        }
        self.0.get("layout roots").shapes.root_of(proto, capacity)
    }

    /// [`Shapes::array_root_of`], the realm's, off the engine's thread.
    #[track_caller]
    pub(crate) fn array_root_of(self, proto: ObjectId) -> Option<ShapeId> {
        if let Some(places) = self.0.places() {
            if places.array_root.0 != proto {
                abort("layout roots");
            }
            return places.array_root.1;
        }
        self.0.get("layout roots").shapes.array_root_of(proto)
    }

    #[track_caller]
    pub(crate) fn lookup(self, shape: ShapeId, key: PropertyKey) -> Option<Location> {
        debug_assert!(
            self.0.places().is_some()
                || !self
                    .0
                    .get("layout tables")
                    .shapes
                    .get(shape)
                    .unlearned_dictionary(),
            "the builder reads a dictionary's layout no cache learned"
        );
        match self.0.places() {
            Some(places) => places.lookup(shape, key),
            None => self.0.get("layout tables").shapes.lookup(shape, key),
        }
    }

    #[track_caller]
    pub(crate) fn slot_owner(self, shape: ShapeId, slot: u32) -> Option<ShapeId> {
        match self.0.places() {
            Some(places) => places.slot_owner(shape, slot),
            None => self.0.get("layout tables").shapes.slot_owner(shape, slot),
        }
    }

    /// The slots objects of `shape` go on to have (`Shapes::room_after`).
    pub(crate) fn room_after(self, shape: ShapeId, needed: usize) -> Option<usize> {
        match self.0.places() {
            Some(places) => places.rooms.get(&shape.raw()).map(|&room| room.max(needed)),
            None => Some(
                self.0
                    .get("layout transitions")
                    .shapes
                    .room_after(shape, needed),
            ),
        }
    }

    #[track_caller]
    pub(crate) fn transition(
        self,
        shape: ShapeId,
        key: PropertyKey,
        attributes: crate::heap::shape::Attributes,
    ) -> Option<ShapeId> {
        if let Some(places) = self.0.places()
            && attributes == crate::heap::shape::Attributes::DEFAULT
        {
            match places.transitions.get(&(shape.raw(), key)) {
                Some(&to) => return to,
                None => abort_transition(shape.raw(), key),
            }
        }
        self.0
            .get("layout transitions")
            .shapes
            .transition(shape, key, attributes)
    }
}

/// The functions' shared states.
#[derive(Clone, Copy)]
pub(crate) struct Functions<'a>(Live<'a>);

impl<'a> Functions<'a> {
    #[track_caller]
    pub(crate) fn get(self, id: crate::heap::arena::Id<FunctionState>) -> &'a FunctionState {
        match self.0.places() {
            Some(places) => places.record(places.functions, id.raw(), "fresh function state"),
            None => self.0.get("function state").functions.get(id),
        }
    }
}

/// The bodies of bytecode, with their feedback.
#[derive(Clone, Copy)]
pub(crate) struct Codes<'a>(Live<'a>, Option<&'a Copies>);

impl<'a> Codes<'a> {
    #[track_caller]
    pub(crate) fn get(self, id: CodeId) -> &'a std::rc::Rc<Code> {
        // On the builder's thread, a body the request holds, its `Rc` stays on the engine's thread,
        // which drops it when the build is answered.
        if let Some(held) = self.1.and_then(|copies| copies.codes.get(&id.raw())) {
            return &held.code;
        }
        match self.0.engine_here() {
            Some(engine) => engine.codes.get(id),
            None => abort_at(FRESH_BODY, id.raw()),
        }
    }

    /// The body, `None` for one the request did not copy or the collector freed.
    #[track_caller]
    pub(crate) fn try_get(self, id: CodeId) -> Option<&'a std::rc::Rc<Code>> {
        match self.1 {
            Some(copies) => copies.codes.get(&id.raw()).map(|held| &held.code),
            None => self.0.get("body").codes.try_get(id),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Scopes<'a>(Live<'a>);

impl<'a> Scopes<'a> {
    #[track_caller]
    pub(crate) fn get(self, id: ScopeId) -> &'a Scope {
        match self.0.places() {
            Some(places) => places.scope(id),
            None => self.0.get("scope").scopes.get(id),
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Strings<'a>(Live<'a>);

impl<'a> Strings<'a> {
    #[track_caller]
    pub(crate) fn append_units(self, id: StringId, out: &mut Vec<u16>) {
        self.0.get("string").strings.append_units(id, out);
    }

    /// A canonical string's units, what the builder reads of a key it folds.
    #[track_caller]
    pub(crate) fn canonical_text(self, id: StringId) -> Option<rockjumper_syntax::TextRef<'a>> {
        if let Some(places) = self.0.places() {
            places.string(id).canonical_text(id)
        } else {
            let strings = &self.0.get("string").strings;
            if strings.is_canonical(id) {
                strings.flat_of(id)
            } else {
                None
            }
        }
    }

    #[track_caller]
    pub(crate) fn is_canonical(self, id: StringId) -> bool {
        match self.0.places() {
            Some(places) => places.string(id).is_canonical(id),
            None => self.0.get("string").strings.is_canonical(id),
        }
    }

    #[track_caller]
    pub(crate) fn len_of(self, id: StringId) -> u32 {
        match self.0.places() {
            Some(places) => places.string(id).len_of(id),
            None => self.0.get("string").strings.len_of(id),
        }
    }
}

/// The watches, the one thing the builder writes.
#[derive(Clone, Copy)]
pub(crate) struct Watches<'a>(Live<'a>);

impl Watches<'_> {
    /// Whether the watched slot is still a constant ([`Watches::constant`]).
    ///
    /// [`Watches::constant`]: crate::heap::watch::Watches::constant
    #[track_caller]
    pub(crate) fn constant(self, object: u32, slot: u32) -> bool {
        match self.0.places() {
            Some(places) => places.constant(object, slot),
            None => self
                .0
                .get("watches")
                .watches
                .with(|watches| watches.constant(object, slot)),
        }
    }

    /// Whether every one of these slots of the object is still a constant.
    #[track_caller]
    pub(crate) fn all_constant(self, object: u32, slots: &[u32]) -> bool {
        match self.0.places() {
            Some(places) => slots.iter().all(|&slot| places.constant(object, slot)),
            None => self
                .0
                .get("watches")
                .watches
                .with(|watches| watches.all_constant(object, slots)),
        }
    }

    /// Whether a script's `let` or `class` of this name may be written.
    pub(crate) fn lexical_may_be_written(self, name: u32) -> bool {
        match self.0.places() {
            Some(places) => places
                .lexicals_written
                .as_ref()
                .is_none_or(|written| written.contains(&name)),
            None => self
                .0
                .get("watches")
                .watches
                .with(|watches| watches.lexical_may_be_written(name)),
        }
    }

    /// How many times a prototype's layout has changed, as at the request.
    pub(crate) fn layouts_changed(self) -> u32 {
        match self.0.places() {
            Some(places) => places.layouts_changed,
            None => self
                .0
                .get("watches")
                .watches
                .with(|watches| watches.layouts_changed()),
        }
    }
}

/// The compiler's own records.
#[derive(Clone, Copy)]
pub(crate) struct Jit<'a>(Live<'a>, Option<&'a Copies>);

impl<'a> Jit<'a> {
    /// The request's copies, where it has them and holds body `id`'s.
    #[track_caller]
    fn copied(self, id: CodeId) -> Option<&'a Copies> {
        self.1.filter(|copies| copies.holds(id.raw()))
    }

    /// What the sites of `code` have lost.
    #[track_caller]
    pub(crate) fn lost(
        self,
        code: CodeId,
    ) -> Option<&'a FxHashMap<rockjumper_jit::opt::graph::Site, super::feedback::Lost>> {
        match self.copied(code) {
            Some(copies) => copies.lost.get(&code.raw()),
            None => self.0.get("compiler state").jit.failed.get(&code.raw()),
        }
    }

    /// How often `code` has been compiled.
    #[track_caller]
    pub(crate) fn compiles(self, code: CodeId) -> u8 {
        let held = match self.copied(code) {
            Some(copies) => copies.compiles.get(&code.raw()),
            None => self.0.get("compiler state").jit.compiles.get(&code.raw()),
        };
        held.copied().unwrap_or(0)
    }

    #[track_caller]
    pub(crate) fn generic_after(self) -> u8 {
        self.1.map_or_else(
            || self.0.get("compiler state").jit.generic_after,
            |copies| copies.generic_after,
        )
    }

    /// Whether the body being built follows one built at a loop's entry (`Jit::regularized`).
    #[track_caller]
    pub(crate) fn follows_an_entry(self, root: CodeId) -> bool {
        self.1.map_or_else(
            || {
                self.0
                    .get("compiler state")
                    .jit
                    .regularized
                    .contains(&root.raw())
            },
            |copies| copies.follows_an_entry,
        )
    }

    #[track_caller]
    pub(crate) fn forced(self) -> bool {
        self.1.map_or_else(
            || self.0.get("compiler state").jit.forced,
            |copies| copies.forced,
        )
    }

    #[track_caller]
    pub(crate) fn profiling(self) -> bool {
        self.1.map_or_else(
            || self.0.get("compiler state").jit.profiling,
            |copies| copies.profiling,
        )
    }

    /// Whether no standard prototype had an element, as at the request.
    #[track_caller]
    pub(crate) fn no_elements(self) -> bool {
        self.1.map_or_else(
            || self.0.get("compiler state").jit.no_elements(),
            |copies| copies.no_elements,
        )
    }

    /// Whether `code` may not be inlined in `root`, where it has copies.
    ///
    /// On the builder's thread a body the request did not copy is written out nowhere.
    #[track_caller]
    pub(crate) fn no_inline(self, root: CodeId, code: CodeId) -> bool {
        match (self.copied(code), self.1) {
            (Some(copies), _) => copies.no_inline.contains(&code.raw()),
            (None, Some(_)) => true,
            (None, None) => self.0.get("compiler state").jit.no_inline(root, code),
        }
    }

    /// A constant view's window, the request's copy where it holds the slot.
    ///
    /// On the builder's thread a slot the copies lack stops the build with it
    /// ([`FRESH_WINDOW`]), to be asked again with fresh copies.
    #[track_caller]
    pub(crate) fn window(self, index: u32) -> Option<[u64; 2]> {
        if let Some(copies) = self.1
            && let Some(&(_, window)) = copies.windows.iter().find(|&&(at, _)| at == index)
        {
            return window;
        }
        match self.0.engine_here() {
            Some(engine) => engine.jit.window_asked(index),
            None => abort_at(FRESH_WINDOW, index),
        }
    }
}

/// The host's classes as a compile reads them, on either thread.
#[derive(Clone, Copy)]
pub(crate) struct HostClasses<'a>(&'a crate::host::class::ClassFacts);

impl HostClasses<'_> {
    pub(crate) fn depth(self, class: crate::host::HostClass) -> usize {
        self.0.depth(class)
    }

    pub(crate) fn field_key(
        self,
        class: crate::host::HostClass,
        field: usize,
    ) -> Option<PropertyKey> {
        self.0.field_key(class, field)
    }
}

impl View<'_> {
    /// Whether a literal's pattern is searched for as plain text ([`text_plan`]), from the engine on
    /// its thread, else from the copies, which know the copied bodies' literals.
    pub(crate) fn text_pattern(&self, pattern: u32) -> bool {
        match self.engine.engine_here() {
            Some(engine) => text_plan(engine, pattern),
            None => self
                .copies
                .is_some_and(|copies| copies.text_patterns.contains(&pattern)),
        }
    }
}
