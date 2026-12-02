// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Scopes, the variables a closure keeps alive after its function has returned.
//!
//! Only locals an inner function captures live here, decided when the function is compiled, so a
//! function without closures allocates no scope. A loop's scope is copied at the top of every turn,
//! which is why `for (let i …) setTimeout(() => print(i))` prints each `i`.

use std::cell::OnceCell;
use std::ptr::NonNull;
use std::rc::Rc;

use crate::value::Value;

use super::arena::Id;
use super::cage::GRANULE;
use super::cells::{Cell, Cells};
use super::object::ObjectId;
use super::string::StringId;

/// A handle to a scope.
pub(crate) type ScopeId = Id<Scope>;

/// One activation of a block or function body, holding its captured variables.
///
/// It owns only its [`Rare`] part.
#[derive(Debug)]
#[repr(C)]
#[non_exhaustive]
pub struct Scope {
    /// How many values there are, the top bit marking a function's or script's own scope.
    ///
    /// That decides where an eval's `var` lands. First, as it sizes the cell ([`Scope::SIZING`]).
    count: u32,
    /// The scope this one was opened inside, or [`ScopeId::NONE`].
    pub parent: ScopeId,
    /// The object a `with` put in the chain, or [`ObjectId::NONE`].
    ///
    /// An object environment record, every name in its body a property lookup.
    pub object: ObjectId,
    /// The info's registry entry, marked with the scope so the info outlives it.
    ///
    /// [`ScopeInfoId::NONE`] for one the engine holds for its whole life.
    pub(crate) info_id: ScopeInfoId,
    /// What the slots are called and which refuse writes ([`ScopeInfo`] says who reads it).
    info: NonNull<ScopeInfo>,
    /// What a direct `eval` added and a module's forwarding addresses, rarely present.
    ///
    /// The one thing a scope owns outside the cage.
    rare: Option<Box<Rare>>,
    /// The variables, by the compiler's index.
    ///
    /// [`Value::EMPTY`] is an uninitialized `let`, the temporal dead zone.
    pub values: [Value],
}

/// The part of a scope almost none has.
#[derive(Clone, Debug, Default)]
struct Rare {
    /// Bindings a direct `eval` added, which the compiler could not have counted.
    ///
    /// `eval("var x = 1")` inside a function declares `x` in *that function*, and the function was
    /// compiled without knowing it would exist. It goes here.
    extra: Vec<(StringId, Value)>,
    /// Where each of those names is in [`Rare::extra`], a search of it for every name an `eval`
    /// declares or reads being the square of their count.
    places: rustc_hash::FxHashMap<StringId, u32>,
    /// For a module environment, the slots that are somebody else's.
    ///
    /// `import { x } from "m"` binds `x` here but the variable stays `m`'s, a live binding.
    links: Vec<Link>,
}

/// The sized header of a scope, as the layout contract is proved against.
#[repr(C)]
struct Head {
    count: u32,
    parent: ScopeId,
    object: ObjectId,
    info_id: ScopeInfoId,
    info: NonNull<ScopeInfo>,
    rare: Option<Box<Rare>>,
}

/// The top bit of the count, a variable environment.
const VARIABLE_ENVIRONMENT: u32 = 1 << 31;
/// Granules a scope's header takes.
const HEAD_GRANULES: u32 = (size_of::<Head>() / GRANULE) as u32;

/// A scope description's entry in the engine's registry of them.
pub(crate) type ScopeInfoId = Id<Rc<ScopeInfo>>;

/// What a scope's slots are called, and which of them refuse to be written.
///
/// One allocation shared by every activation of the same block, and by the code object that opens
/// them. A scope that no direct `eval` ever looks into never reads any of it.
#[derive(Debug)]
#[non_exhaustive]
pub struct ScopeInfo {
    /// The name each slot holds, in slot order. [`StringId::NONE`] for a slot no name claimed.
    pub names: Box<[StringId]>,
    /// The lexical names in it, which a direct `eval`'s `var` may not collide with.
    pub lexical: Box<[StringId]>,
    /// The names in it that refuse assignment, and whether a sloppy write is silent.
    ///
    /// A `const` or a class's own name always throws, a function expression's own name ignores
    /// sloppy writes.
    pub immutable: Box<[(StringId, bool)]>,
    /// Slot indices by name, built only when a large scope is searched dynamically.
    ///
    /// The names are fixed when the compiler creates this shared description.
    pub(crate) name_index: OnceCell<Box<[u32]>>,
    /// Its registry entry, made by the first scope opened over it.
    ///
    /// Dropped by a collection finding no scope marking it.
    pub(crate) registered: std::cell::Cell<u32>,
    /// What opened it, a function, a block, a script's top level and the rest.
    pub kind: crate::host::ScopeKind,
    /// A function's own scope, the function's name or the one inferred for it, as written.
    ///
    /// [`StringId::NONE`] for an anonymous function and any other kind.
    pub function: StringId,
}

impl Default for ScopeInfo {
    fn default() -> Self {
        Self {
            names: Box::default(),
            lexical: Box::default(),
            immutable: Box::default(),
            name_index: OnceCell::new(),
            registered: std::cell::Cell::new(u32::MAX),
            kind: crate::host::ScopeKind::Block,
            function: StringId::NONE,
        }
    }
}

/// A registry entry the collector let go of, forgotten here.
///
/// So the next scope over it registers it again.
impl crate::heap::arena::Vacant for Rc<ScopeInfo> {
    fn vacate(&mut self) {
        thread_local! {
            static EMPTY: Rc<ScopeInfo> = Rc::new(ScopeInfo::default());
        }
        self.registered.set(u32::MAX);
        *self = EMPTY.with(Rc::clone);
    }
}
impl ScopeInfo {
    /// One holding nothing, for a scope that has no slots of its own.
    #[must_use]
    pub fn empty() -> Rc<Self> {
        Rc::new(Self::default())
    }

    /// One naming the slots and nothing else.
    #[cfg(test)]
    pub(crate) fn of_names(names: Vec<StringId>) -> Rc<Self> {
        Rc::new(Self {
            names: names.into(),
            ..Self::default()
        })
    }

    /// One with everything the compiler decided about it.
    ///
    /// What a description read back out of a code cache is built from, the compiler that made it
    /// the first time is not here, so the three lists arrive rather than being derived.
    #[must_use]
    pub(crate) fn of_parts(
        names: Vec<StringId>,
        lexical: Vec<StringId>,
        immutable: Vec<(StringId, bool)>,
        kind: crate::host::ScopeKind,
        function: StringId,
    ) -> Self {
        Self {
            names: names.into(),
            lexical: lexical.into(),
            immutable: immutable.into(),
            kind,
            function,
            ..Self::default()
        }
    }

    /// Whether a name may be assigned to, and whether failing to is loud.
    #[must_use]
    pub(crate) fn immutability(&self, name: StringId) -> Option<bool> {
        self.immutable
            .iter()
            .find(|&&(held, _)| held == name)
            .map(|&(_, soft)| soft)
    }

    fn index_of(&self, name: StringId) -> Option<u32> {
        // Small scopes fit a short scan. A bundled script can capture thousands of names. Searching
        // those on every dynamic read otherwise dominates the actual program.
        if self.names.len() <= 32 {
            return self
                .names
                .iter()
                .position(|&held| held == name)
                .map(|at| at as u32);
        }
        let slots = self.name_index.get_or_init(|| {
            let mut slots: Vec<u32> = (0..self.names.len() as u32).collect();
            // Preserve the first slot if a description contains the same name twice.
            slots.sort_unstable_by_key(|&slot| (self.names[slot as usize].raw(), slot));
            slots.into_boxed_slice()
        });
        let at = slots.partition_point(|&slot| self.names[slot as usize].raw() < name.raw());
        slots
            .get(at)
            .copied()
            .filter(|&slot| self.names[slot as usize] == name)
    }

    pub(crate) fn name_index_memory(&self) -> usize {
        self.name_index
            .get()
            .map_or(0, |slots| slots.len() * size_of::<u32>())
    }
}

/// Where a module's imported binding actually lives.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct Link {
    /// The scope holding it, or [`ScopeId::NONE`] for a slot that is this module's own.
    pub scope: ScopeId,
    /// The slot in that scope.
    pub index: u32,
}

impl Link {
    /// A slot that is not forwarded anywhere.
    pub const OWN: Self = Self {
        scope: ScopeId::NONE,
        index: 0,
    };
}

impl Scope {
    /// How big a scope's cell is, from its first word, the top bit left out.
    ///
    /// See [`Cells::set_sized_by`].
    ///
    /// [`Cells::set_sized_by`]: crate::heap::cells::Cells::set_sized_by
    pub(crate) const SIZING: super::cage::Sizing =
        super::cage::Sizing::field(HEAD_GRANULES, 0, !VARIABLE_ENVIRONMENT as u64);

    /// The values' count in the header of the scope at `address`.
    ///
    /// # Safety
    /// `address` is where a scope's cell begins, its header written.
    #[inline]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "the header starts on a granule, eight bytes, and the count is a `u32` at its offset in it"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn count_at(address: *const u8) -> u32 {
        // SAFETY: as the caller promises. The count is a `u32` at its offset in the header.
        unsafe {
            address
                .add(std::mem::offset_of!(Head, count))
                .cast::<u32>()
                .read()
                & !VARIABLE_ENVIRONMENT
        }
    }

    /// What the slots are called and which of them refuse to be written.
    #[inline]
    #[must_use]
    pub fn info(&self) -> &ScopeInfo {
        // SAFETY: the info is the code's, marked with this scope, so alive while it is, or one the
        // engine holds for its whole life.
        unsafe { self.info.as_ref() }
    }

    /// Whether this is a function's or a script's own scope rather than a block's.
    #[inline]
    #[must_use]
    pub(crate) fn variable_environment(&self) -> bool {
        self.count & VARIABLE_ENVIRONMENT != 0
    }

    /// Notes that the scope owns its rare part, for the sweep to give back.
    fn note_rare(&self) {
        crate::heap::cage::note_owner_if_caged(std::ptr::from_ref(self).cast::<u8>());
    }

    /// The bindings a direct `eval` added, which is nothing at all in almost every program.
    #[inline]
    #[must_use]
    pub fn extra(&self) -> &[(StringId, Value)] {
        match &self.rare {
            Some(rare) => &rare.extra,
            None => &[],
        }
    }

    /// The rare part, made on first use.
    fn rare_mut(&mut self) -> &mut Rare {
        if self.rare.is_none() {
            self.note_rare();
        }
        self.rare.get_or_insert_with(Box::default)
    }

    /// Takes `extra` as the bindings a direct `eval` added, a copied scope's.
    fn set_extra(&mut self, extra: Vec<(StringId, Value)>) {
        let rare = self.rare_mut();
        rare.places = extra
            .iter()
            .enumerate()
            .filter(|&(_, &(name, _))| name != StringId::NONE)
            .map(|(at, &(name, _))| (name, at as u32))
            .collect();
        rare.extra = extra;
    }

    /// The forwarding addresses a module's environment holds, and nothing for any other scope.
    #[inline]
    #[must_use]
    pub fn links(&self) -> &[Link] {
        match &self.rare {
            Some(rare) => &rare.links,
            None => &[],
        }
    }

    /// Gives a module's environment its forwarding addresses.
    pub(crate) fn set_links(&mut self, links: Vec<Link>) {
        if self.rare.is_none() {
            self.note_rare();
        }
        self.rare.get_or_insert_with(Box::default).links = links;
    }

    /// One of them, to write through.
    pub(crate) fn link_mut(&mut self, at: usize) -> Option<&mut Link> {
        self.rare.as_mut()?.links.get_mut(at)
    }

    /// Where a name is in this scope, if it is here at all.
    ///
    /// The index runs over the compiled slots and then the added ones, so one number addresses
    /// both, which is what lets a name lookup hand back a place rather than a variant.
    #[must_use]
    pub fn index_of(&self, name: StringId) -> Option<u32> {
        // What an `eval` added comes first. Only a function expression's own name appears in both
        // lists, and the nearer is the one an `eval` added.
        if let Some(&at) = self.rare.as_ref().and_then(|rare| rare.places.get(&name)) {
            return Some(self.values.len() as u32 + at);
        }
        self.info().index_of(name)
    }

    /// Whether an index from [`Scope::index_of`] names a binding a direct `eval` added.
    ///
    /// Those are the deletable ones, and the ones no `const`-ness applies to, everything the
    /// compiler laid out is below them.
    #[must_use]
    pub(crate) fn is_extra(&self, index: u32) -> bool {
        index as usize >= self.values.len()
    }

    /// The value at an index from [`Scope::index_of`].
    #[must_use]
    pub fn value_at(&self, index: u32) -> Value {
        match self.values.get(index as usize) {
            Some(&value) => value,
            None => self.extra()[index as usize - self.values.len()].1,
        }
    }

    /// Writes it.
    pub(crate) fn set_at(&mut self, index: u32, value: Value) {
        let fixed = self.values.len();
        match self.values.get_mut(index as usize) {
            Some(slot) => *slot = value,
            None => self.rare_mut().extra[index as usize - fixed].1 = value,
        }
    }

    /// Adds a binding a direct `eval` declared, keeping whatever is already there.
    ///
    /// Returns where it is. A repeated `var` is not a redeclaration, it finds the existing one.
    pub fn declare(&mut self, name: StringId, value: Value) -> u32 {
        if let Some(index) = self.index_of(name) {
            // Unless it is a function expression's own name, which lives around the function, so an
            // `eval`'s `var` makes its own in front.
            if self.is_extra(index) || self.info().immutability(name) != Some(true) {
                return index;
            }
        }
        let fixed = self.values.len();
        let rare = self.rare_mut();
        let at = rare.extra.len() as u32;
        rare.extra.push((name, value));
        rare.places.insert(name, at);
        fixed as u32 + at
    }

    /// Removes a binding a direct `eval` added, and says whether there was one.
    ///
    /// The only kind `delete` can remove. The entry is blanked, since compiled code holds the
    /// indices after it.
    pub(crate) fn undeclare(&mut self, name: StringId) -> bool {
        let Some(rare) = self.rare.as_mut() else {
            return false;
        };
        let Some(at) = rare.places.remove(&name) else {
            return false;
        };
        rare.extra[at as usize] = (StringId::NONE, Value::EMPTY);
        true
    }

    /// How much memory it occupies.
    #[must_use]
    pub fn memory(&self) -> usize {
        size_of_val(self) + self.memory_outside()
    }

    /// What it holds outside its cell, counted in the scope cage's bytes.
    ///
    /// See [`Object::memory_outside`](crate::heap::object::Object::memory_outside).
    #[must_use]
    pub(crate) fn memory_outside(&self) -> usize {
        let places = self.rare.as_ref().map_or(0, |rare| {
            rare.places.capacity() * (size_of::<(StringId, u32)>() + 1)
        });
        size_of_val(self.extra()) + size_of_val(self.links()) + places
    }
}

/// Every scope in the engine, cells of a cage of their own.
pub(crate) type Scopes = Cells<Scope>;

impl Cell for Scope {
    unsafe fn granules_at(address: *const u8) -> u32 {
        // SAFETY: as the caller promises.
        HEAD_GRANULES + unsafe { Self::count_at(address) }
    }

    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, which is a `Value`'s alignment and the header's"
    )]
    unsafe fn at(address: *mut u8) -> *mut Self {
        // SAFETY: as the caller promises.
        let count = unsafe { Self::count_at(address) } as usize;
        // The values' count is the fat pointer's length, and the header the part before them.
        std::ptr::slice_from_raw_parts_mut(address.cast::<Value>(), count) as *mut Self
    }
}

/// A dead scope that owned something gives its rare part back. Its info is the code's.
impl crate::heap::arena::Vacant for Scope {
    fn vacate(&mut self) {
        self.rare = None;
    }
}

impl Cells<Scope> {
    /// A scope of `count` values, each `fill`, written in place.
    ///
    /// `info_id` is `info`'s registry entry, or none for an info held for the engine's life.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a part of the head written in place. A struct of them would be taken apart again"
    )]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, and the header is a whole number of granules"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn open(
        &mut self,
        parent: ScopeId,
        object: ObjectId,
        info: &Rc<ScopeInfo>,
        info_id: ScopeInfoId,
        variable_environment: bool,
        count: usize,
        fill: Value,
    ) -> ScopeId {
        assert!(
            count < VARIABLE_ENVIRONMENT as usize,
            "a scope of more values than a count holds"
        );
        let (id, address) = self.alloc_raw(HEAD_GRANULES + count as u32);
        let head = Head {
            parent,
            object,
            info: NonNull::from(&**info),
            info_id,
            count: count as u32
                | if variable_environment {
                    VARIABLE_ENVIRONMENT
                } else {
                    0
                },
            rare: None,
        };
        // SAFETY: a fresh cell of the header's granules and `count` values, aligned to a granule.
        // The header is written first, then every value, before the handle is handed out.
        unsafe {
            address.cast::<Head>().write(head);
            let values = address.add(size_of::<Head>()).cast::<Value>();
            for at in 0..count {
                values.add(at).write(fill);
            }
        }
        id
    }

    /// A fresh scope holding `values` under `parent`, for natives to close over.
    ///
    /// No `with` object or variable environment, and `info` naming nothing.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, and the header is a whole number of granules"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn open_holding(
        &mut self,
        parent: ScopeId,
        info: &Rc<ScopeInfo>,
        values: &[Value],
    ) -> ScopeId {
        let count = values.len();
        assert!(
            count < VARIABLE_ENVIRONMENT as usize,
            "a scope of more values than a count holds"
        );
        let (id, address) = self.alloc_raw(HEAD_GRANULES + count as u32);
        let head = Head {
            parent,
            object: ObjectId::NONE,
            info: NonNull::from(&**info),
            info_id: ScopeInfoId::NONE,
            count: count as u32,
            rare: None,
        };
        // SAFETY: as in `open`, with the values copied from a slice a fresh cell cannot overlap.
        unsafe {
            address.cast::<Head>().write(head);
            std::ptr::copy_nonoverlapping(
                values.as_ptr(),
                address.add(size_of::<Head>()).cast::<Value>(),
                count,
            );
        }
        id
    }

    /// A fresh scope holding what `from` holds, as a `for (let …)` loop makes each turn.
    ///
    /// So a closure captures that turn's variables.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, and the header is a whole number of granules"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn copy(&mut self, from: ScopeId) -> ScopeId {
        let held = self.get(from);
        let (parent, info, info_id, count, extra) = (
            held.parent,
            held.info,
            held.info_id,
            held.count,
            held.extra().to_vec(),
        );
        let length = held.values.len();
        let (id, address) = self.alloc_raw(HEAD_GRANULES + length as u32);
        let head = Head {
            parent,
            object: ObjectId::NONE,
            info,
            info_id,
            count,
            rare: None,
        };
        // SAFETY: as in `open`. The values are copied from a live scope of the same count, which a
        // fresh cell cannot overlap.
        unsafe {
            address.cast::<Head>().write(head);
            let source = self.get(from).values.as_ptr();
            std::ptr::copy_nonoverlapping(
                source,
                address.add(size_of::<Head>()).cast::<Value>(),
                length,
            );
        }
        if !extra.is_empty() {
            self.get_mut(id).set_extra(extra);
        }
        id
    }
}

/// The heap contract, proved for scopes, see `rockjumper_jit::layout`.
///
/// A target with pointers of another width (`wasm32`) generates no code.
#[cfg(target_pointer_width = "64")]
const _: () = {
    use rockjumper_jit::layout as contract;
    use std::mem::offset_of;
    assert!(
        size_of::<Head>() == contract::SCOPE_VALUES && size_of::<Head>().is_multiple_of(GRANULE),
        "compiled code relies on the contract's `SCOPE_VALUES`"
    );
    assert!(
        HEAD_GRANULES == contract::SCOPE_HEAD_GRANULES
            && VARIABLE_ENVIRONMENT == contract::SCOPE_VARIABLE_ENVIRONMENT,
        "compiled code relies on the contract's `SCOPE_HEAD_GRANULES`, `SCOPE_VARIABLE_ENVIRONMENT`"
    );
    assert!(
        offset_of!(Head, count) == contract::SCOPE_COUNT,
        "compiled code finds `Head::count` at byte contract::SCOPE_COUNT"
    );
    assert!(
        offset_of!(Head, parent) == contract::SCOPE_PARENT,
        "compiled code finds `Head::parent` at byte contract::SCOPE_PARENT"
    );
    assert!(
        offset_of!(Head, object) == contract::SCOPE_OBJECT,
        "compiled code finds `Head::object` at byte contract::SCOPE_OBJECT"
    );
    assert!(
        offset_of!(Head, info_id) == contract::SCOPE_INFO_ID,
        "compiled code finds `Head::info_id` at byte contract::SCOPE_INFO_ID"
    );
    assert!(
        offset_of!(Head, info) == contract::SCOPE_INFO,
        "compiled code finds `Head::info` at byte contract::SCOPE_INFO"
    );
    assert!(
        offset_of!(Head, rare) == contract::SCOPE_RARE,
        "compiled code finds `Head::rare` at byte contract::SCOPE_RARE"
    );
};

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn indexed_names_preserve_slot_order_and_dynamic_shadowing() {
        let mut names: Vec<_> = (1..=128).rev().map(StringId::from_raw).collect();
        names[100] = names[7];
        let duplicate = names[7];
        let info = Rc::new(ScopeInfo {
            names: names.clone().into(),
            immutable: vec![(duplicate, true)].into(),
            ..ScopeInfo::default()
        });
        let mut scopes = Scopes::new();
        let first = scopes.open(
            ScopeId::NONE,
            ObjectId::NONE,
            &info,
            ScopeInfoId::NONE,
            true,
            names.len(),
            Value::EMPTY,
        );
        let second = scopes.open(
            ScopeId::NONE,
            ObjectId::NONE,
            &info,
            ScopeInfoId::NONE,
            true,
            names.len(),
            Value::EMPTY,
        );
        let (first, second) = (
            std::ptr::from_mut(scopes.get_mut(first)),
            std::ptr::from_ref(scopes.get(second)),
        );
        // SAFETY: two distinct live cells of the test's own cage, borrowed while nothing else is.
        let (first, second) = unsafe { (&mut *first, &*second) };
        assert!(info.name_index.get().is_none());
        for raw in 0..=129 {
            let name = StringId::from_raw(raw);
            assert_eq!(
                first.index_of(name),
                names
                    .iter()
                    .position(|&held| held == name)
                    .map(|at| at as u32)
            );
        }
        let index = info.name_index.get().unwrap().as_ptr();
        assert_eq!(second.index_of(duplicate), Some(7));
        assert_eq!(info.name_index.get().unwrap().as_ptr(), index);
        let extra = first.declare(duplicate, Value::int(42));
        assert!(first.is_extra(extra));
        assert_eq!(first.index_of(duplicate), Some(extra));
        assert_eq!(first.value_at(extra), Value::int(42));
        assert_eq!(second.index_of(duplicate), Some(7));
        assert!(first.undeclare(duplicate));
        assert_eq!(first.index_of(duplicate), Some(7));
        assert_eq!(info.name_index_memory(), names.len() * size_of::<u32>());
        let small = ScopeInfo::of_names(vec![duplicate]);
        assert_eq!(small.index_of(duplicate), Some(0));
        assert!(small.name_index.get().is_none());
    }

    #[test]
    fn dynamic_reads_in_large_scopes_keep_eval_with_and_dead_zone_semantics() {
        let declarations = (0..160).fold(String::new(), |mut out, i| {
            write!(out, "let value{i} = {i};").expect("a String takes every write");
            out
        });
        let source = format!(
            r"
            function check(condition) {{ if (!condition) throw Error('scope lookup'); }}
            function create(seed) {{
                {declarations}
                const fixed = seed;
                let dead = false;
                try {{ eval('later'); }} catch (e) {{ dead = e instanceof ReferenceError; }}
                check(dead);
                let later = 17;
                return function() {{
                    check(eval('value159 + value0 + later + fixed') === 176 + seed);
                    eval('value158 = 901'); check(value158 === 901);
                    let denied = false;
                    try {{ eval('fixed = 0'); }} catch (e) {{ denied = e instanceof TypeError; }}
                    check(denied);
                    eval('var added = 73'); check(eval('added') === 73);
                    check(eval('delete added')); check(eval('typeof added') === 'undefined');
                    const object = {{value159: 81, [Symbol.unscopables]: {{value159: true}}}};
                    with (object) {{ check(eval('value159') === 159); }}
                    object[Symbol.unscopables].value159 = false;
                    with (object) {{ check(eval('value159') === 81); }}
                    return eval('fixed');
                }};
            }}
            const first = create(3), second = create(7);
            for (let i = 0; i < 100; i++) {{ check(first() === 3); check(second() === 7); }}
            true
        "
        );
        for mode in 0..4 {
            let mut engine = crate::Engine::new();
            engine.set_compiling(mode != 0);
            if mode == 2 {
                engine.stress_gc(1);
                engine.stress_jit(1);
            }
            if mode == 3 {
                engine.stress_jit(1);
            }
            assert_eq!(engine.eval(&source).unwrap(), Value::TRUE, "mode {mode}");
        }
    }
}
