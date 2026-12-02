// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's side table, what an object keeps beside itself that no property can hold.
//!
//! A compiled pattern, a buffer's bytes, a proxy's target, the state of a `WeakRef` or an `Intl`
//! service, named by index ([`ObjectData::Internal`]). What only holds values
//! lives in the heap instead ([`ordered`]), where its death costs nothing.
//!
//! [`ObjectData::Internal`]: crate::heap::object::ObjectData::Internal
//! [`ordered`]: super::ordered

use crate::heap::object::ObjectId;
use crate::value::Value;

/// Where a `%SegmentIterator%` has got to, and the boundaries it walks.
///
/// The boundaries are worked out once, since string and granularity cannot change.
#[derive(Debug)]
pub(crate) struct SegmentWalk {
    pub(crate) granularity: crate::intl::segment::Granularity,
    /// Which segment comes next.
    pub(crate) at: usize,
    pub(crate) points: Vec<u32>,
    /// Where each code point starts, in code units, and one past the end.
    pub(crate) offsets: Vec<usize>,
    pub(crate) edges: Vec<usize>,
}

/// One entry in the engine's side table of things a property cannot hold.
#[derive(Debug)]

pub(crate) enum Internal {
    /// A free slot, holding the next free one.
    Free(u32),
    /// A `Temporal.Duration`'s ten fields. Ten numbers and no handles, so nothing to trace.
    Duration(Box<crate::temporal::Duration>),
    /// A `Temporal.PlainTime`'s six, for the same reason.
    PlainTime(crate::temporal::Time),
    /// A `Temporal.Instant`, which is one number, nanoseconds since the epoch.
    Instant(i128),
    /// A `Temporal.PlainDate`'s year, month and day, and the calendar it reads them in.
    PlainDate(crate::temporal::Date, crate::temporal::Calendar),
    /// A `Temporal.PlainDateTime`, which is one of each.
    PlainDateTime(
        Box<(crate::temporal::Date, crate::temporal::Time)>,
        crate::temporal::Calendar,
    ),
    /// A `Temporal.PlainYearMonth`, kept as a date whose day is never shown.
    PlainYearMonth(crate::temporal::Date, crate::temporal::Calendar),
    /// A `Temporal.PlainMonthDay`, kept as a date whose year is never shown.
    PlainMonthDay(crate::temporal::Date, crate::temporal::Calendar),
    /// An `Intl.Locale`, a canonical tag and its resolved keywords, nothing to trace.
    Locale(Box<crate::builtins::intl::Locale>),
    /// An `Intl.NumberFormat`, its locale and layout settings, `format` held under a private key.
    NumberFormat(std::rc::Rc<crate::builtins::intl::number::NumberFormat>),
    /// An `Intl.PluralRules`, its locale, kind and the rounding that decides a category.
    PluralRules(std::rc::Rc<crate::builtins::intl::plural::PluralRules>),
    /// An `Intl.ListFormat`, a locale, a type and a width, which is four patterns.
    ListFormat(std::rc::Rc<crate::builtins::intl::list::ListFormat>),
    /// An `Intl.RelativeTimeFormat`, a locale, a width, and whether it prefers a word to a number.
    RelativeTimeFormat(std::rc::Rc<crate::builtins::intl::relative::RelativeTimeFormat>),
    /// An `Intl.DurationFormat`, a locale, a style, and how each of ten units is written.
    DurationFormat(Box<crate::builtins::intl::duration::DurationFormat>),
    /// An `Intl.DateTimeFormat`, a locale, a zone, and the pattern its options came to.
    DateTimeFormat(std::rc::Rc<crate::builtins::intl::datetime::DateTimeFormat>),
    /// An `Intl.DisplayNames`, a locale, which of six kinds of thing it names, and how.
    DisplayNames(Box<crate::builtins::intl::display::DisplayNames>),
    /// An `Intl.Segmenter`, a locale and which of the three kinds of boundary it looks for.
    Segmenter(Box<crate::builtins::intl::segmenter::Segmenter>),
    /// A segmented string, held under a private key so property tracing keeps it, and its
    /// boundaries once `containing` first asked for them.
    Segments(crate::intl::segment::Granularity, Option<Box<SegmentWalk>>),
    /// One being walked, the same, and how far along in code units.
    SegmentIterator(Box<SegmentWalk>),
    /// An `Intl.Collator`, its locale and ordering settings, `compare` under a private key.
    Collator(Box<crate::builtins::intl::Collator>),
    /// A `Temporal.ZonedDateTime`, an instant, its zone and its calendar.
    ZonedDateTime(i128, crate::temporal::Zone, crate::temporal::Calendar),
    /// The bytes behind an `ArrayBuffer`.
    Buffer(Buffer),
    /// The object a contextified global answers its globals out of.
    ///
    /// What `vm.createContext(sandbox)` makes, the global keeps the intrinsics in its own slots and
    /// takes everything else from here. See [`host::context`].
    ///
    /// [`host::context`]: crate::host::context
    Sandbox(ObjectId),
    /// Rust data a host attached to an object, and what to run when it dies.
    ///
    /// Boxed, since this enum is read on every internal-state lookup and host objects are rare.
    External(Box<crate::host::External>),
    /// A `WebAssembly.Module`, which compiled module in the store it is.
    WasmModule(u32),
    /// A `WebAssembly.Instance`.
    WasmInstance(u32),
    /// A `WebAssembly.Memory`, whose bytes are an `ArrayBuffer`'s, shared without a copy.
    WasmMemory(u32),
    /// A `WebAssembly.Table`, whose entries are references the collector must walk.
    WasmTable(u32),
    /// A `WebAssembly.Global`.
    WasmGlobal(u32),
    /// A `WebAssembly.Tag`, which is an identity and a signature.
    WasmTag(u32),
    /// A `WebAssembly.Exception`, a tag and the values thrown with it.
    WasmException(u32),
    /// A host value that `any.convert_extern` brought into the internal world.
    ///
    /// Boxed to keep the worlds apart, a host value being `any` but not `eq`. `extern.convert_any`
    /// takes it off again.
    WasmHost(Value),
    /// A view over some of them, a typed array or a `DataView`.
    View(View),
    /// A typed array and the bytes it alone owns, in one slot until something asks for its buffer.
    ///
    /// Its view's `buffer` is this slot, which [`Buffer::kind`] completes, so [`Engine::buffer`]
    /// answers the bytes from here. Asking for the `ArrayBuffer` leaves the bytes here, as that
    /// buffer's, and moves the view to a slot of its own ([`Engine::buffer_object`]).
    ///
    /// [`Engine::buffer`]: crate::Engine::buffer
    /// [`Engine::buffer_object`]: crate::Engine::buffer_object
    OwnView(Buffer),
    /// A module namespace object's module, and the names it offers.
    Namespace(crate::module::NamespaceState),
    /// A mapped `arguments` object's parameter map.
    Arguments(ArgumentsMap),
    /// An open `String.prototype.matchAll` iterator.
    MatchIterator(MatchIterator),
    /// A `ShadowRealm`'s realm, by its place in the engine's list.
    ShadowRealm(u32),
    /// A `WeakRef`'s target, or [`Value::EMPTY`] once the collector has cleared it.
    WeakRef(Value),
    /// A `FinalizationRegistry`, its callback and the cells it is watching.
    Registry(Box<RegistryState>),
    /// The resources a block's `using` declarations, or a `DisposableStack`, will dispose of.
    Disposal(Box<DisposalState>),
    /// A host's list of members (`crate::host::members`), strong edges to each of its objects.
    ///
    /// In insertion order but for removals, which move the last into the gap.
    Members(Vec<ObjectId>),
}

/// What a `[[DisposeCapability]]` holds.
#[derive(Debug, Default)]
pub(crate) struct DisposalState {
    /// In the order they were added. Disposal walks them backwards.
    pub resources: Vec<Disposable>,
    /// Whether a `DisposableStack` has already been disposed of.
    pub disposed: bool,
    /// What a disposal that waits is carrying, the error so far, or nothing.
    pub pending: Option<Value>,
    /// Whether a resource with nothing to call was passed and not yet paid for.
    pub(crate) needs_await: bool,
    /// Whether the walk has already waited for something a method handed back.
    pub(crate) has_awaited: bool,
}

/// One resource and the method that will dispose of it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Disposable {
    /// What the method is called on.
    pub value: Value,
    /// The method, or [`Value::EMPTY`] for a nullish resource with nothing to do.
    pub method: Value,
    /// Whether disposing waits for what the method hands back.
    pub waiting: bool,
}

/// Slots below which a registry keeps its room, so a registry used a little never shuffles.
const TRIM_FROM: usize = 64;

/// What a `FinalizationRegistry` holds, its cells found by slot, token and dead list.
///
/// No operation walks every cell, so many registrations stay cheap. Once three quarters of its
/// slots are free it gives their room back ([`RegistryState::trim`]).
#[derive(Debug)]
pub(crate) struct RegistryState {
    /// The function to call for each target that went away.
    pub cleanup: Value,
    /// One per `register` not yet unregistered or reported, in a slot that does not move.
    cells: Vec<Option<Cell>>,
    /// The slots given back.
    free: Vec<u32>,
    /// The slots of each unregister token's cells, by token bits, held weakly.
    by_token: rustc_hash::FxHashMap<u64, smallvec::SmallVec<[u32; 1]>>,
    /// The slots whose targets went away, for the cleanup, reused slots passed over.
    dead: std::collections::VecDeque<u32>,
    /// The realm of the constructor that made it ([`Engine::realm_disposed`]).
    ///
    /// [`Engine::realm_disposed`]: crate::Engine::realm_disposed
    pub realm: u32,
}

impl RegistryState {
    pub(crate) fn new(cleanup: Value, realm: u32) -> Self {
        Self {
            cleanup,
            cells: Vec::new(),
            free: Vec::new(),
            by_token: rustc_hash::FxHashMap::default(),
            dead: std::collections::VecDeque::new(),
            realm,
        }
    }

    /// The bytes its cells and their indexes hold, which grow with every `register` until a
    /// cleanup or an `unregister` gives a cell back.
    pub(crate) fn memory(&self) -> usize {
        self.cells.capacity() * size_of::<Option<Cell>>()
            + self.free.capacity() * size_of::<u32>()
            + self.dead.capacity() * size_of::<u32>()
            + self.by_token.capacity() * size_of::<(u64, smallvec::SmallVec<[u32; 1]>)>()
    }

    /// `register`, a cell, its token [`Value::EMPTY`] where none was given.
    pub(crate) fn register(&mut self, cell: Cell) {
        let slot = if let Some(slot) = self.free.pop() {
            self.cells[slot as usize] = Some(cell);
            slot
        } else {
            self.cells.push(Some(cell));
            self.cells.len() as u32 - 1
        };
        if !cell.token.is_empty() {
            self.by_token
                .entry(cell.token.bits())
                .or_default()
                .push(slot);
        }
    }

    /// `unregister`, every cell registered with `token`, dead or not. Whether there was one.
    pub(crate) fn unregister(&mut self, token: Value) -> bool {
        let Some(slots) = self.by_token.remove(&token.bits()) else {
            return false;
        };
        for slot in slots {
            self.cells[slot as usize] = None;
            self.free.push(slot);
        }
        self.trim();
        true
    }

    /// The cells, for the marking, what they hand back is held strongly.
    pub(crate) fn cells(&self) -> impl Iterator<Item = &Cell> {
        self.cells.iter().flatten()
    }

    /// Marks cells with dead targets owed, forgetting dead tokens, answering whether newly owed.
    pub(crate) fn settle(&mut self, live: impl Fn(Value) -> bool) -> bool {
        let mut owed = false;
        for (slot, cell) in self.cells.iter_mut().enumerate() {
            let Some(cell) = cell else { continue };
            if !cell.dead && !cell.target.is_empty() && !live(cell.target) {
                cell.dead = true;
                self.dead.push_back(slot as u32);
                owed = true;
            }
            if !cell.token.is_empty() && !live(cell.token) {
                let token = std::mem::replace(&mut cell.token, Value::EMPTY);
                if let Some(slots) = self.by_token.get_mut(&token.bits()) {
                    slots.retain(|held| *held != slot as u32);
                    if slots.is_empty() {
                        self.by_token.remove(&token.bits());
                    }
                }
            }
        }
        self.trim();
        owed
    }

    /// The next dead target's held value, reported once.
    pub(crate) fn take_dead(&mut self) -> Option<Value> {
        while let Some(slot) = self.dead.pop_front() {
            let Some(cell) = self.cells[slot as usize].filter(|cell| cell.dead) else {
                continue;
            };
            self.cells[slot as usize] = None;
            self.free.push(slot);
            if let Some(slots) = self.by_token.get_mut(&cell.token.bits()) {
                slots.retain(|held| *held != slot);
                if slots.is_empty() {
                    self.by_token.remove(&cell.token.bits());
                }
            }
            return Some(cell.held);
        }
        // The cleanup has taken every value owed, where a registry's room is likeliest to be free.
        self.trim();
        None
    }

    /// Gives back the room of the cells gone, once three quarters of the slots are free.
    ///
    /// The cells left move to the first slots, in order, and the token index and the dead list are
    /// told where. A dead-list entry whose slot is empty goes, as `take_dead` would skip it. Each
    /// trim at least halves the slots, so its cost is paid for by the removals before it.
    fn trim(&mut self) {
        let held = self.cells.len() - self.free.len();
        if self.cells.len() >= TRIM_FROM && held < self.cells.len() / 4 {
            let mut moved = vec![u32::MAX; self.cells.len()];
            let mut kept = Vec::with_capacity(held * 2);
            for (slot, cell) in self.cells.iter().enumerate() {
                if let Some(cell) = cell {
                    moved[slot] = kept.len() as u32;
                    kept.push(Some(*cell));
                }
            }
            self.cells = kept;
            self.free = Vec::new();
            for slots in self.by_token.values_mut() {
                for slot in slots.iter_mut() {
                    debug_assert!(
                        moved[*slot as usize] != u32::MAX,
                        "a token names only cells still held"
                    );
                    *slot = moved[*slot as usize];
                }
            }
            self.dead = self
                .dead
                .iter()
                .filter_map(|&slot| {
                    let to = moved[slot as usize];
                    (to != u32::MAX).then_some(to)
                })
                .collect();
        }
        if self.by_token.capacity() >= TRIM_FROM
            && self.by_token.len() < self.by_token.capacity() / 4
        {
            self.by_token.shrink_to(self.by_token.len() * 2);
        }
        if self.dead.capacity() >= TRIM_FROM && self.dead.len() < self.dead.capacity() / 4 {
            self.dead.shrink_to(self.dead.len() * 2);
        }
    }
}

/// One `FinalizationRegistry.prototype.register`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Cell {
    /// What is being watched. Held *weakly*, this is the whole point.
    pub target: Value,
    /// What the callback is given when the target goes away.
    pub held: Value,
    /// What `unregister` names, or [`Value::EMPTY`] when none was given. Also held weakly.
    pub token: Value,
    /// Whether the target has gone and the callback is owed.
    pub dead: bool,
}

/// What a `matchAll` iterator walks, as internal slots, not properties.
#[derive(Clone, Copy, Debug)]
pub(crate) struct MatchIterator {
    /// The regular expression to step, a copy the iterator owns.
    pub regexp: ObjectId,
    /// The text being walked.
    pub subject: crate::heap::string::StringId,
    /// Whether to keep going after the first match.
    pub global: bool,
    /// Whether an empty match steps over a whole code point rather than one unit.
    pub unicode: bool,
    /// Whether the walk is over.
    pub done: bool,
}

/// Which scope slot each element of a mapped `arguments` object shares a binding with.
///
/// An element deleted or redefined leaves the map, as the specification says.
#[derive(Clone, Debug)]
pub(crate) struct ArgumentsMap {
    /// The scope holding the parameters.
    pub scope: crate::heap::scope::ScopeId,
    /// The slot each index maps to, or `u32::MAX` for one that no longer maps.
    pub slots: Vec<u32>,
}

/// What a proxy is, two objects, and whether it may be called or constructed.
///
/// Remembered from creation, so a revoked proxy still reports as a function.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Proxy {
    /// The object the traps fall back to. [`ObjectId::NONE`] once revoked.
    pub target: ObjectId,
    /// The object the traps are looked up on. [`ObjectId::NONE`] once revoked.
    pub handler: ObjectId,
    /// Whether the target was callable when the proxy was made.
    pub callable: bool,
    /// Whether it was a constructor.
    pub constructor: bool,
}

impl Proxy {
    /// Whether `revoke()` has been called.
    #[must_use]
    pub(crate) const fn revoked(&self) -> bool {
        self.target.is_none()
    }
}

/// Where a promise has got to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Settled {
    /// Nobody has resolved it yet.
    Pending,
    /// It has a value.
    Fulfilled,
    /// It has a reason.
    Rejected,
}

/// What runs when a reaction is taken, a program's function or the engine's own step.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Own {
    /// [`Reaction::handler`] is a function, or `undefined` to pass the value through.
    ///
    /// [`Reaction::handler`]: crate::engine::Job::Reaction::handler
    Handler,
    /// The engine resumes the generator in `handler` with the value.
    Resume,
    /// And throws the value into it, which is what a rejected `await` is.
    Throw,
    /// The same two for an async generator, whose resumption answers its own queue.
    GeneratorResume,
    GeneratorThrow,
    /// An async generator awaiting the argument of a `return`, settling either way.
    ReturnDone,
    ReturnFailed,
    /// An item of a promise combinator arrived.
    ///
    /// [`Reaction::handler`] is the walk's closure, the index where `resolve` would be.
    ///
    /// [`Reaction::handler`]: crate::engine::Job::Reaction::handler
    Element,
    /// The same for an item rejected, `allSettled`'s `{ status: "rejected" }`, `any`'s reason.
    ElementRejected,
}

impl Own {
    /// Whether this is something the engine does itself rather than a function the program gave.
    #[must_use]
    pub(crate) fn is_the_engine_s(self) -> bool {
        self != Self::Handler
    }

    /// Every kind in byte order ([`Own::byte`]), as a promise's run holds reactions.
    const ALL: [Self; 9] = [
        Self::Handler,
        Self::Resume,
        Self::Throw,
        Self::GeneratorResume,
        Self::GeneratorThrow,
        Self::ReturnDone,
        Self::ReturnFailed,
        Self::Element,
        Self::ElementRejected,
    ];

    /// The kind as a byte.
    #[must_use]
    pub(crate) fn byte(self) -> u8 {
        // Its discriminant, which the assertion below holds to its place in [`Own::ALL`].
        self as u8
    }

    /// The kind a byte names. [`Own::Handler`] for one that names none.
    #[must_use]
    pub(crate) fn from_byte(byte: u8) -> Self {
        Self::ALL
            .get(usize::from(byte))
            .copied()
            .unwrap_or(Self::Handler)
    }
}

// A kind's discriminant is its byte, the running job's kind is noted by the discriminant it was
// taken with, and an error reads it back through [`Own::from_byte`].
const _: () = {
    let mut at = 0;
    while at < Own::ALL.len() {
        assert!(
            Own::ALL[at] as usize == at,
            "the owned kinds are listed in the order of their numbers"
        );
        at += 1;
    }
};

/// The bytes an `ArrayBuffer` holds.
///
/// Detaching empties it rather than freeing it, since views over it must go on answering.
#[derive(Debug)]
pub(crate) struct Buffer {
    /// The bytes.
    pub bytes: Bytes,
    /// Whether `transfer` or a structured clone has taken them away.
    pub detached: bool,
    /// The most it may grow to, for a resizable buffer, or `None`.
    pub max_length: Option<usize>,
    /// Whether it is shared, which only changes what may be done to it.
    pub shared: bool,
    /// Whether its bytes can never change again.
    ///
    /// Views refuse every write, it cannot be detached or resized, and it can be shared uncopied.
    pub immutable: bool,
    /// Whether these are a `WebAssembly.Memory`'s bytes, undetachable.
    pub(crate) wasm_memory: bool,
    /// `[[ArrayBufferDetachKey]]` as a host set it, else `undefined`.
    ///
    /// See [`Engine::set_detach_key`].
    ///
    /// [`Engine::set_detach_key`]: crate::Engine::set_detach_key
    pub(crate) detach_key: Value,
    /// The `ArrayBuffer` object these bytes belong to.
    ///
    /// What `ta.buffer` hands back, kept alive as long as any view is. None for the bytes of a
    /// typed array no one has asked the buffer of, which that one view owns until then
    /// ([`Engine::buffer_object`]).
    ///
    /// [`Engine::buffer_object`]: crate::Engine::buffer_object
    pub owner: ObjectId,
    /// The realm whose `ArrayBuffer.prototype` an object made later for them has.
    pub(crate) realm: u32,
    /// The kind of the typed array whose own bytes these are, in its slot ([`Internal::OwnView`]),
    /// else [`ElementKind::Raw`].
    ///
    /// Its view is all here, from the start and as many elements as the bytes hold, so the slot
    /// needs no more room than a buffer's.
    pub(crate) kind: ElementKind,
}

pub(crate) use super::shared::{SharedBuffer, SharedBytes};

/// Where a buffer's bytes live.
///
/// Shared bytes outlive either engine and never move ([`shared`]). Access names its range
/// ([`Bytes::read_range`], [`Bytes::write_range`]), copying shared ranges.
///
/// [`shared`]: super::shared
#[derive(Debug, Default)]
pub(crate) enum Bytes {
    /// Nothing at all, which is what a detached buffer holds.
    #[default]
    None,
    /// One engine's, and nobody else's.
    Own(Vec<u8>),
    /// Shared memory and how much of it this buffer covers, `None` for growable.
    Shared {
        cells: SharedBytes,
        length: Option<usize>,
    },
    /// Memory the host owns, which the engine only borrows ([`Foreign`]).
    ///
    /// Bytes from a socket, a file or a library, uncopied.
    Foreign(Foreign),
}

/// Bytes belonging to the host, lent to the engine ([`Foreign::new`]).
///
/// The engine reaches them only through [`Bytes::read_range`] and [`Bytes::write_range`], never
/// stores the address, and runs `free` once, at detach or collection.
pub(crate) struct Foreign {
    /// Where the bytes are.
    ptr: *mut u8,
    /// How many there are.
    len: usize,
    /// What to tell the host when the engine is finished with them.
    free: Option<Box<dyn FnOnce(*mut u8, usize)>>,
}

impl std::fmt::Debug for Foreign {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Foreign")
            .field("ptr", &self.ptr)
            .field("len", &self.len)
            .finish_non_exhaustive()
    }
}

impl Foreign {
    /// Lends the engine `len` bytes at `ptr`, to be given back by `free`.
    ///
    /// # Safety
    /// `ptr` must be valid for reads and writes of `len` bytes, and must remain so until `free`
    /// has been called. No other Rust reference to that memory may exist while the engine holds
    /// it, because the engine hands out `&mut [u8]` over it.
    #[must_use]
    pub(crate) unsafe fn new(
        ptr: *mut u8,
        len: usize,
        free: Box<dyn FnOnce(*mut u8, usize)>,
    ) -> Self {
        Self {
            ptr,
            len,
            free: Some(free),
        }
    }

    /// How many bytes the host lent.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.len
    }

    /// Where they are.
    #[must_use]
    pub(crate) fn ptr(&self) -> *mut u8 {
        self.ptr
    }

    /// The bytes, for the length of one closure.
    fn read<R>(&self, body: impl FnOnce(&[u8]) -> R) -> R {
        // SAFETY: `Foreign::new` is unsafe precisely so that this is sound, the host promised the
        // pointer is valid for `len` bytes until `free` runs, and `free` runs only from `release`,
        // which also clears the pointer. Nothing in the engine keeps the slice past this call.
        body(unsafe { std::slice::from_raw_parts(self.ptr, self.len) })
    }

    /// The same, to be written to.
    pub(crate) fn write<R>(&mut self, body: impl FnOnce(&mut [u8]) -> R) -> R {
        // SAFETY: as `read`, and the `&mut self` is what establishes that no other borrow of these
        // bytes is live on the engine's side.
        body(unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) })
    }

    /// Gives the memory back to the host. Runs `free` once and never again.
    fn release(&mut self) {
        if let Some(free) = self.free.take() {
            let (ptr, len) = (self.ptr, self.len);
            crate::host::door::quietly(move || free(ptr, len));
        }
        self.ptr = std::ptr::NonNull::dangling().as_ptr();
        self.len = 0;
    }
}

impl Drop for Foreign {
    fn drop(&mut self) {
        self.release();
    }
}

impl Bytes {
    /// Where the unshared bytes are in memory, and how many, for compiled code.
    ///
    /// Sound because a compiled body allocates and calls nothing, so nothing can resize or detach
    /// the buffer meanwhile. Every access is checked against the length.
    #[must_use]
    pub(crate) fn own_span(&mut self) -> Option<(*mut u8, usize)> {
        match self {
            Self::Own(bytes) => Some((bytes.as_mut_ptr(), bytes.len())),
            // The host's memory is as flat and as safe, since only detach and collection release
            // it.
            Self::Foreign(foreign) => Some((foreign.ptr, foreign.len)),
            Self::None | Self::Shared { .. } => None,
        }
    }

    /// How many bytes there are.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::None => 0,
            Self::Own(bytes) => bytes.len(),
            Self::Shared { cells, length } => length.unwrap_or_else(|| cells.len()),
            Self::Foreign(foreign) => foreign.len(),
        }
    }

    /// The shared memory behind these bytes, if they are shared.
    #[must_use]
    pub(crate) fn shared(&self) -> Option<&SharedBytes> {
        match self {
            Self::Shared { cells, .. } => Some(cells),
            _ => None,
        }
    }

    /// Runs `body` on the bytes `from..to`, or answers `None` when they are not all there.
    ///
    /// Shared bytes are copied out first, read as of one moment.
    pub(crate) fn read_range<R>(
        &self,
        from: usize,
        to: usize,
        body: impl FnOnce(&[u8]) -> R,
    ) -> Option<R> {
        if from > to || to > self.len() {
            return None;
        }
        match self {
            Self::None => (from == to).then(|| body(&[])),
            Self::Own(bytes) => bytes.get(from..to).map(body),
            Self::Foreign(foreign) => foreign.read(|bytes| bytes.get(from..to).map(body)),
            Self::Shared { cells, .. } => {
                let mut copy = Scratch::new(to - from);
                cells.load(from, copy.bytes()).then(|| body(copy.bytes()))
            }
        }
    }

    /// Runs `body` on the bytes `from..to` to change them, else `None`.
    ///
    /// Shared bytes are copied out, changed and copied back with element-width accesses, so no
    /// integer tears.
    pub(crate) fn write_range<R>(
        &mut self,
        from: usize,
        to: usize,
        body: impl FnOnce(&mut [u8]) -> R,
    ) -> Option<R> {
        if from > to || to > self.len() {
            return None;
        }
        match self {
            Self::None => (from == to).then(|| body(&mut [])),
            Self::Own(bytes) => bytes.get_mut(from..to).map(body),
            Self::Foreign(foreign) => foreign.write(|bytes| bytes.get_mut(from..to).map(body)),
            Self::Shared { cells, .. } => {
                let mut copy = Scratch::new(to - from);
                if !cells.load(from, copy.bytes()) {
                    return None;
                }
                let out = body(copy.bytes());
                cells.store(from, copy.bytes());
                Some(out)
            }
        }
    }

    /// A copy of a range, or as much of it as is there.
    #[must_use]
    pub(crate) fn slice(&self, from: usize, to: usize) -> Vec<u8> {
        let to = to.min(self.len());
        self.read_range(from, to, <[u8]>::to_vec)
            .unwrap_or_default()
    }

    /// Grows or shrinks, filling with zeroes.
    ///
    /// Foreign bytes are never resized. A shared memory only grows, and only a growable buffer's.
    pub(crate) fn resize(&mut self, length: usize) {
        match self {
            Self::Own(bytes) => bytes.resize(length, 0),
            Self::Shared {
                cells,
                length: None,
            } => {
                let _ = cells.grow_to(length);
            }
            Self::None | Self::Foreign(_) | Self::Shared { .. } => {}
        }
    }

    /// How many bytes the engine's own allocation has room for, doubling as it grows.
    #[must_use]
    pub(crate) fn capacity(&self) -> usize {
        match self {
            Self::Own(bytes) => bytes.capacity(),
            Self::None | Self::Foreign(_) | Self::Shared { .. } => 0,
        }
    }

    /// Replaces the contents of a range, as much of it as fits.
    ///
    /// Shared bytes are stored straight from `source`, not read out first as
    /// [`Bytes::write_range`] would.
    pub(crate) fn put(&mut self, at: usize, source: &[u8]) {
        let room = self.len().saturating_sub(at).min(source.len());
        if room == 0 {
            return;
        }
        if let Self::Shared { cells, .. } = self {
            cells.store(at, &source[..room]);
            return;
        }
        self.write_range(at, at + room, |bytes| {
            bytes.copy_from_slice(&source[..room]);
        });
    }

    /// Copies `count` bytes at `from` of `source` to `to`, nothing where a range is short.
    ///
    /// Straight across where a side is shared, in one pass.
    pub(crate) fn copy_from(&mut self, to: usize, source: &Self, from: usize, count: usize) {
        let holds =
            |bytes: &Self, at: usize| at.checked_add(count).is_some_and(|end| end <= bytes.len());
        if !holds(self, to) || !holds(source, from) {
            return;
        }
        match (source, &*self) {
            // Two buffers may be one memory's, a `memmove`.
            (Self::Shared { cells: out_of, .. }, Self::Shared { cells, .. }) => {
                cells.copy_from(to, out_of, from, count);
            }
            (Self::Shared { cells: out_of, .. }, _) => {
                self.write_range(to, to + count, |bytes| out_of.load(from, bytes));
            }
            _ => {
                source.read_range(from, from + count, |taken| self.put(to, taken));
            }
        }
    }

    /// Eight bytes at an offset, zero-padded when fewer are there.
    ///
    /// One element of a typed array when `width` is its width, shared bytes are then read with one
    /// access of that width, which is what keeps an integer element from tearing.
    #[must_use]
    pub(crate) fn word(&self, at: usize, width: usize) -> [u8; 8] {
        let width = width.min(8).min(self.len().saturating_sub(at));
        let mut raw = [0u8; 8];
        if let Self::Shared { cells, .. } = self {
            if let Some(word) = cells.word(at, width) {
                raw = word.to_le_bytes();
            }
            return raw;
        }
        self.read_range(at, at + width, |bytes| {
            raw[..bytes.len()].copy_from_slice(bytes);
        });
        raw
    }

    /// Moves `count` bytes from `from` to `to`, as `memmove` does, nothing where short.
    pub(crate) fn copy_within(&mut self, from: usize, to: usize, count: usize) {
        let length = self.len();
        if from
            .max(to)
            .checked_add(count)
            .is_none_or(|end| end > length)
        {
            return;
        }
        if let Self::Shared { cells, .. } = self {
            cells.copy_within(from, to, count);
        } else {
            let start = from.min(to);
            self.write_range(start, from.max(to) + count, |bytes| {
                bytes.copy_within(from - start..from - start + count, to - start);
            });
        }
    }

    /// Stores `pattern` over `at..at + count` again and again, as `fill` does.
    pub(crate) fn fill(&mut self, at: usize, count: usize, pattern: &[u8]) {
        let length = self.len();
        if pattern.is_empty() || at.checked_add(count).is_none_or(|end| end > length) {
            return;
        }
        if let Self::Shared { cells, .. } = self {
            cells.fill(at, count, pattern);
            return;
        }
        self.write_range(at, at + count, |bytes| {
            if let [one] = pattern {
                bytes.fill(*one);
                return;
            }
            for element in bytes.chunks_exact_mut(pattern.len()) {
                element.copy_from_slice(pattern);
            }
        });
    }

    /// Takes the bytes away, leaving nothing. What detaching a buffer does.
    ///
    /// Never asked of shared bytes, which no buffer can be detached from, they are left where they
    /// are, and the answer is empty.
    #[must_use]
    pub(crate) fn take(&mut self) -> Vec<u8> {
        match self {
            Self::None | Self::Shared { .. } => Vec::new(),
            Self::Own(bytes) => std::mem::take(bytes),
            // Foreign bytes are copied out and handed back, a transfer costing one copy.
            Self::Foreign(foreign) => {
                let copy = foreign.read(<[u8]>::to_vec);
                foreign.release();
                copy
            }
        }
    }

    /// What another agent needs to see the same bytes as this buffer does.
    #[must_use]
    pub(crate) fn share(&self) -> Option<SharedBuffer> {
        match self {
            Self::Shared { cells, length } => Some(SharedBuffer {
                bytes: std::sync::Arc::clone(cells),
                length: *length,
            }),
            _ => None,
        }
    }
}

/// Room for a copy of a shared range, on the stack when small.
struct Scratch {
    inline: [u8; 64],
    heap: Vec<u8>,
    len: usize,
}

impl Scratch {
    fn new(len: usize) -> Self {
        let heap = if len > 64 { vec![0; len] } else { Vec::new() };
        Self {
            inline: [0; 64],
            heap,
            len,
        }
    }

    fn bytes(&mut self) -> &mut [u8] {
        if self.len > 64 {
            &mut self.heap
        } else {
            &mut self.inline[..self.len]
        }
    }
}

/// What the bytes of a typed array mean, with a thirteenth kind for a `DataView`.
///
/// As [`Engine::new_typed_array`](crate::Engine::new_typed_array) makes and
/// [`Engine::buffer_source`](crate::Engine::buffer_source) answers.
// The order is the index into the tables that give each kind its size, its name and how to read
// one element.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum ElementKind {
    /// `Int8Array`.
    Int8,
    /// `Uint8Array`.
    Uint8,
    /// `Uint8ClampedArray`.
    Uint8Clamped,
    /// `Int16Array`.
    Int16,
    /// `Uint16Array`.
    Uint16,
    /// `Int32Array`.
    Int32,
    /// `Uint32Array`.
    Uint32,
    /// `Float32Array`.
    Float32,
    /// `Float64Array`.
    Float64,
    /// `BigInt64Array`.
    BigInt64,
    /// `BigUint64Array`.
    BigUint64,
    /// `Float16Array`.
    Float16,
    /// A `DataView`, whose every read says what it wants.
    Raw,
}

impl ElementKind {
    /// How many bytes one element takes.
    #[must_use]
    pub const fn width(self) -> usize {
        match self {
            Self::Int8 | Self::Uint8 | Self::Uint8Clamped => 1,
            Self::Int16 | Self::Uint16 | Self::Float16 => 2,
            Self::Int32 | Self::Uint32 | Self::Float32 => 4,
            Self::Float64 | Self::BigInt64 | Self::BigUint64 => 8,
            Self::Raw => 1,
        }
    }

    /// The constructor's name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Int8 => "Int8Array",
            Self::Uint8 => "Uint8Array",
            Self::Uint8Clamped => "Uint8ClampedArray",
            Self::Int16 => "Int16Array",
            Self::Uint16 => "Uint16Array",
            Self::Int32 => "Int32Array",
            Self::Uint32 => "Uint32Array",
            Self::Float32 => "Float32Array",
            Self::Float64 => "Float64Array",
            Self::BigInt64 => "BigInt64Array",
            Self::BigUint64 => "BigUint64Array",
            Self::Float16 => "Float16Array",
            Self::Raw => "DataView",
        }
    }

    /// Whether its elements are `BigInt`s rather than numbers.
    #[must_use]
    pub const fn is_big(self) -> bool {
        matches!(self, Self::BigInt64 | Self::BigUint64)
    }

    /// Whether an element of `from` stored into this kind keeps its bits.
    ///
    /// Same-width integer kinds copy as a `memmove`, except into a clamped destination.
    #[must_use]
    pub(crate) const fn same_bits_as(self, from: Self) -> bool {
        if matches!(self, Self::Raw) || matches!(from, Self::Raw) {
            return false;
        }
        if self as u8 == from as u8 {
            return true;
        }
        self.width() == from.width() && self.wraps() && from.wraps()
    }

    /// Whether the kind stores an integer by wrapping, all but the clamped byte and floats.
    #[must_use]
    pub const fn wraps(self) -> bool {
        matches!(
            self,
            Self::Int8
                | Self::Uint8
                | Self::Int16
                | Self::Uint16
                | Self::Int32
                | Self::Uint32
                | Self::BigInt64
                | Self::BigUint64
        )
    }

    /// The twelve typed-array kinds, in the specification's order but `Float16` last.
    #[must_use]
    pub const fn all() -> [Self; 12] {
        [
            Self::Int8,
            Self::Uint8,
            Self::Uint8Clamped,
            Self::Int16,
            Self::Uint16,
            Self::Int32,
            Self::Uint32,
            Self::Float32,
            Self::Float64,
            Self::BigInt64,
            Self::BigUint64,
            Self::Float16,
        ]
    }
}

/// A window onto a buffer.
#[derive(Clone, Copy, Debug)]
pub(crate) struct View {
    /// Which buffer, as an index into the side table.
    pub buffer: u32,
    /// Where the window starts, in bytes.
    pub offset: usize,
    /// How many elements it holds, or `None` when it tracks the buffer's length.
    pub length: Option<usize>,
    /// What the bytes mean.
    pub kind: ElementKind,
}

#[cfg(test)]
mod tests {
    use super::{Bytes, Cell, RegistryState};
    use crate::heap::shared::SharedCells;
    use crate::value::Value;

    /// A cell watching `at`, handing back `100 + at`, under token `10_000 + at`.
    fn cell(at: i32) -> Cell {
        Cell {
            target: Value::int(at),
            held: Value::int(100 + at),
            token: Value::int(10_000 + at),
            dead: false,
        }
    }

    #[test]
    fn a_registry_gives_back_the_room_of_cells_gone() {
        let mut state = RegistryState::new(Value::UNDEFINED, 0);
        for at in 0..1000 {
            state.register(cell(at));
        }
        for at in 8..1000 {
            assert!(state.unregister(Value::int(10_000 + at)));
        }
        assert!(
            state.cells.len() < super::TRIM_FROM,
            "{} slots kept for 8 cells",
            state.cells.len()
        );
        assert!(state.by_token.capacity() < super::TRIM_FROM);
        // The first four targets go, and the cleanup is owed their values, in order.
        assert!(state.settle(|value| value.as_int().is_none_or(|at| at >= 4)));
        let owed: Vec<_> = std::iter::from_fn(|| state.take_dead()).collect();
        assert_eq!(owed, (100..104).map(Value::int).collect::<Vec<_>>());
        // The tokens of the cells moved still name them, and those reported name nothing.
        assert!(!state.unregister(Value::int(10_002)));
        assert!(state.unregister(Value::int(10_005)));
        assert_eq!(state.cells().count(), 3);
        assert!(state.unregister(Value::int(10_007)));
        assert_eq!(state.cells().count(), 2);
    }

    #[test]
    fn a_cleanup_drained_after_a_trim_skips_slots_unregistered() {
        let mut state = RegistryState::new(Value::UNDEFINED, 0);
        for at in 0..200 {
            state.register(cell(at));
        }
        // Every target goes, then all but the last ten are unregistered before the cleanup runs,
        // which trims while the dead list still names their slots.
        assert!(state.settle(|value| value.as_int().is_none_or(|at| at >= 10_000)));
        for at in 0..190 {
            assert!(state.unregister(Value::int(10_000 + at)));
        }
        let owed: Vec<_> = std::iter::from_fn(|| state.take_dead()).collect();
        assert_eq!(owed, (290..300).map(Value::int).collect::<Vec<_>>());
        assert_eq!(state.cells().count(), 0);
        assert!(state.cells.len() < super::TRIM_FROM);
    }

    /// Bytes of each kind a copy can meet, the engine's own and shared memory's.
    fn own(first: u8, len: usize) -> Bytes {
        Bytes::Own((0..len).map(|at| first.wrapping_add(at as u8)).collect())
    }

    fn shared(first: u8, len: usize, fixed: Option<usize>) -> Bytes {
        let cells = SharedCells::new(len, len).expect("the memory");
        assert!(cells.store(0, &own(first, len).slice(0, len)));
        Bytes::Shared {
            cells: std::sync::Arc::new(cells),
            length: fixed,
        }
    }

    #[test]
    fn a_copy_between_buffers_is_the_same_bytes_shared_or_not() {
        for count in [0, 1, 7, 8, 9, 31, 64, 65, 100] {
            for (from, to) in [(0, 0), (3, 5), (8, 1), (21, 16)] {
                let mut plain = own(0x80, 160);
                plain.copy_from(to, &own(1, 160), from, count);
                let expected = plain.slice(0, 160);
                for (source_shared, target_shared) in [(false, true), (true, false), (true, true)] {
                    let source = if source_shared {
                        shared(1, 160, None)
                    } else {
                        own(1, 160)
                    };
                    let mut target = if target_shared {
                        shared(0x80, 160, None)
                    } else {
                        own(0x80, 160)
                    };
                    target.copy_from(to, &source, from, count);
                    assert_eq!(
                        target.slice(0, 160),
                        expected,
                        "{count} bytes from {from} to {to}, source shared {source_shared}, target shared {target_shared}"
                    );
                    assert_eq!(
                        source.slice(0, 160),
                        own(1, 160).slice(0, 160),
                        "the source is as it was"
                    );
                }
            }
        }
    }

    #[test]
    fn a_copy_between_two_buffers_of_one_memory_is_a_move() {
        let cells = std::sync::Arc::new(SharedCells::new(64, 64).expect("the memory"));
        let (one, mut two) = (
            Bytes::Shared {
                cells: std::sync::Arc::clone(&cells),
                length: None,
            },
            Bytes::Shared {
                cells,
                length: None,
            },
        );
        two.put(0, &own(0, 64).slice(0, 64));
        two.copy_from(5, &one, 0, 40);
        let mut expected: Vec<u8> = (0..64).collect();
        expected.copy_within(0..40, 5);
        assert_eq!(two.slice(0, 64), expected);
    }

    #[test]
    fn a_copy_stops_at_a_fixed_buffers_length() {
        let short = shared(1, 64, Some(16));
        let mut target = own(0x80, 64);
        target.copy_from(0, &short, 8, 9);
        assert_eq!(
            target.slice(0, 64),
            own(0x80, 64).slice(0, 64),
            "out of it, past its end"
        );
        target.copy_from(0, &short, 8, 8);
        assert_eq!(
            target.slice(0, 8),
            own(9, 8).slice(0, 8),
            "its last eight bytes"
        );
        let mut short = shared(1, 64, Some(16));
        short.copy_from(8, &own(0x80, 64), 0, 9);
        short.put(12, &[0xaa; 9]);
        assert_eq!(
            short.slice(0, 16),
            [own(1, 12).slice(0, 12), vec![0xaa; 4]].concat(),
            "into it: nothing past its end, and a `put` as much as fits"
        );
        let Bytes::Shared { cells, .. } = &short else {
            unreachable!()
        };
        assert_eq!(
            cells.word(16, 1),
            Some(17),
            "the memory's byte after the buffer's last is its own"
        );
    }
}
