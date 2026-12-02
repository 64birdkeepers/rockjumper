// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Watched slots, the values compiled code holds as constants.
//!
//! A body folding a slot registers its validity byte, and the first write patches each of its
//! checking sites into a jump to the exit ([`Watches::invalidate`]). Firing is data reached from
//! the cage's header ([`watches_of`]), so [`Object::set_slot`] fires with nothing else in hand. A
//! watched object has a layout of its own ([`Shapes::fresh_unique`]).
//!
//! [`Object::set_slot`]: super::object::Object::set_slot
//! [`Shapes::fresh_unique`]: super::shape::Shapes::fresh_unique

use rustc_hash::{FxHashMap, FxHashSet};

use super::cage::{self, GRANULE};

/// A validity byte's value while its body's facts hold.
pub(crate) const VALID: u8 = 0;
/// And once one has been written.
pub(crate) const INVALID: u8 = 1;

/// The fewest dead objects [`Watches::forget_dead`] forgets in one pass over the table.
const FORGOTTEN_TOGETHER: usize = 256;

/// The most handles a set of the dead ([`Handles`]) spans for each of them.
///
/// A program's objects die spread over the whole heap, and a removal each costs as much as some
/// thousand bits, whose words the system zeroes only on the pages a bit is set in.
const SPREAD_MOST: usize = 1024;

/// Handles of objects, a bit each from the lowest.
struct Handles {
    low: u32,
    bits: Vec<u64>,
}

impl Handles {
    /// A set of `handles`, `None` where there are none or they spread too thin for one.
    fn of(handles: &[u32]) -> Option<Self> {
        let low = *handles.iter().min()?;
        let high = *handles.iter().max()?;
        let span = (high - low) as usize + 1;
        if span > handles.len().saturating_mul(SPREAD_MOST) {
            return None;
        }
        let mut bits = vec![0_u64; span.div_ceil(64)];
        for &handle in handles {
            let at = (handle - low) as usize;
            bits[at / 64] |= 1 << (at % 64);
        }
        Some(Self { low, bits })
    }

    fn contains(&self, handle: u32) -> bool {
        let at = handle.wrapping_sub(self.low) as usize;
        self.bits
            .get(at / 64)
            .is_some_and(|word| word >> (at % 64) & 1 != 0)
    }
}

/// How many validity bytes there are, one per folding compile, never reused.
///
/// So a body on the stack can always read its own. Past this a compile folds nothing.
const BODIES: usize = 1 << 20;

/// The watched objects, and every body's validity byte.
#[derive(Debug)]
pub(crate) struct Watches {
    objects: FxHashMap<u32, Watch>,
    /// The bodies holding a typed array's window as constants, by its side-table slot.
    windows: FxHashMap<u32, Vec<u32>>,
    /// Slots of watched objects given their first value since the engine last looked.
    ///
    /// See [`Watches::take_initialized`].
    initialized: Vec<(u32, u32)>,
    /// A script's own `const`s and `let`s declared or still dead since the last look.
    ///
    /// Their first values are looked at as a global's are ([`Watches::take_lexicals`]).
    lexicals: Vec<(u32, u32)>,
    /// The bodies that assumed a prototype's layout, by prototype.
    ///
    /// Set by any change to that layout ([`Watches::layout_changed`]).
    layouts: FxHashMap<u32, Vec<u32>>,
    /// The bodies that read a field as what it holds, by its owner layout.
    fields: FxHashMap<u32, Vec<u32>>,
    /// The bodies trusting a field type naming a layout.
    ///
    /// Set the first time an object leaves the layout ([`Watches::layout_left`]).
    stable: FxHashMap<u32, Vec<u32>>,
    /// The names some compiled body writes by, behind an `Arc` for the builder's thread.
    ///
    /// A script's `let` or `class` of such a name is no constant ([`Watches::lexical_written`]).
    lexicals_written: std::sync::Arc<FxHashSet<u32>>,
    /// Whether every name counts as written, after a code cache's bodies were loaded.
    lexicals_unknown: bool,
    /// The bodies holding a script's `let` or `class` as a constant, by its name.
    lexical_bodies: FxHashMap<u32, Vec<u32>>,
    /// The bodies that took no object for `document.all`.
    ///
    /// Set by the first `[[IsHTMLDDA]]` object a host makes ([`Watches::html_dda_made`]).
    detectable: Vec<u32>,
    /// The bodies taking no prototype to have an element (`Dependency::NoElements`).
    ///
    /// Invalid from the first element one gets ([`Watches::elements_made`]).
    holeless: Vec<u32>,
    /// By body, whether its facts still hold, asked before its code is installed or entered.
    validity: Box<[u8]>,
    /// Why a body was set invalid, under `ROCKJUMPER_JIT_TRACE_DEOPT` alone ([`Watches::why`]).
    why: FxHashMap<u32, (&'static str, u32, u32)>,
    /// How many watched slots have ever stopped being constants, never moving back.
    ///
    /// What was constant at a count stays constant while it stands ([`Watches::settled`]).
    settled: u32,
    /// Where each installed body checks its facts, patch sites and their exits.
    ///
    /// The jump is written over a site the moment the byte is set ([`Watches::invalidate`]).
    sites: FxHashMap<u32, Vec<(usize, u64, u8)>>,
    /// The bodies a collection set invalid, their sites written once it gave back the dead ones'
    /// code ([`Watches::patch_held`]), `None` outside one.
    held: Option<Vec<u32>>,
    next: u32,
    /// Validity bytes of compiles that folded nothing in the end, handed out again.
    unused: Vec<u32>,
    /// How many times a prototype's layout has changed ([`Watches::layout_changed`]).
    layouts_changed: u32,
    /// What the realm parts of the compiler's requests read (`jit::view::Named::realm`).
    ///
    /// A watch, write or layout change on one of those objects moves [`Watches::realm_moves`].
    realm_read: FxHashSet<u32>,
    realm_moves: u32,
}

/// One watched object, its slots written since, and who holds which as a constant.
#[derive(Default, Debug)]
struct Watch {
    written: Vec<u64>,
    dependents: FxHashMap<u32, Vec<u32>>,
}

impl Watch {
    fn written(&self, slot: u32) -> bool {
        self.written
            .get(slot as usize / 64)
            .is_some_and(|word| word >> (slot % 64) & 1 != 0)
    }

    fn set_written(&mut self, slot: u32) {
        let word = slot as usize / 64;
        if self.written.len() <= word {
            self.written.resize(word + 1, 0);
        }
        self.written[word] |= 1 << (slot % 64);
    }
}

impl Watches {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            objects: FxHashMap::default(),
            windows: FxHashMap::default(),
            initialized: Vec::new(),
            lexicals: Vec::new(),
            layouts: FxHashMap::default(),
            fields: FxHashMap::default(),
            stable: FxHashMap::default(),
            lexicals_written: std::sync::Arc::default(),
            lexicals_unknown: false,
            lexical_bodies: FxHashMap::default(),
            detectable: Vec::new(),
            holeless: Vec::new(),
            validity: vec![VALID; BODIES].into_boxed_slice(),
            why: FxHashMap::default(),
            sites: FxHashMap::default(),
            held: None,
            settled: 0,
            next: 0,
            unused: Vec::new(),
            layouts_changed: 0,
            realm_read: FxHashSet::default(),
            realm_moves: 0,
        }
    }

    /// The objects a realm part was made from, moving [`Watches::realm_moves`] when touched.
    pub(crate) fn read_by_realm(&mut self, objects: impl IntoIterator<Item = u32>) {
        self.realm_read.extend(objects);
    }

    /// How many watch events touched a realm part's objects.
    #[must_use]
    pub(crate) fn realm_moves(&self) -> u32 {
        self.realm_moves
    }

    /// Forgets what the realm parts read, as a collection frees their handles for others.
    pub(crate) fn forget_realm_reads(&mut self) {
        self.realm_read.clear();
        self.realm_moves = self.realm_moves.wrapping_add(1);
    }

    fn touched(&mut self, object: u32) {
        if self.realm_read.contains(&object) {
            self.realm_moves = self.realm_moves.wrapping_add(1);
        }
    }

    /// Begins watching an object, by its handle, every slot a constant until written.
    pub(crate) fn watch(&mut self, object: u32) {
        self.touched(object);
        self.objects.entry(object).or_default();
    }

    /// How many objects are watched, for the report.
    #[must_use]
    pub(crate) fn count(&self) -> usize {
        self.objects.len()
    }

    /// Whether a slot is still a constant, watched and unwritten since.
    #[must_use]
    pub(crate) fn constant(&self, object: u32, slot: u32) -> bool {
        self.objects
            .get(&object)
            .is_some_and(|watch| !watch.written(slot))
    }

    /// The slots of a watched object written since its watch began, `None` if unwatched.
    ///
    /// What the builder's thread is handed of the watches.
    pub(crate) fn written_of(&self, object: u32) -> Option<Box<[u64]>> {
        self.objects
            .get(&object)
            .map(|watch| watch.written.clone().into_boxed_slice())
    }

    /// Whether every one of these slots of the object is still a constant.
    #[must_use]
    pub(crate) fn all_constant(&self, object: u32, slots: &[u32]) -> bool {
        self.objects
            .get(&object)
            .is_some_and(|watch| slots.iter().all(|&slot| !watch.written(slot)))
    }

    /// How many watched slots were written since watched, over all objects.
    ///
    /// A check holds until this moves.
    #[must_use]
    pub(crate) fn settled(&self) -> u32 {
        self.settled
    }

    /// How many validity bytes have been handed out.
    #[must_use]
    pub(crate) fn bodies(&self) -> u32 {
        self.next
    }

    /// A validity byte for a compile about to fold, `None` once they run out.
    pub(crate) fn body(&mut self) -> Option<u32> {
        if let Some(body) = self.unused.pop() {
            return Some(body);
        }
        let at = self.next;
        if at as usize >= BODIES {
            return None;
        }
        self.next += 1;
        Some(at)
    }

    /// A byte [`Watches::body`] handed out that nothing read and nothing was registered against.
    pub(crate) fn give_back(&mut self, body: u32) {
        debug_assert!(
            self.validity[body as usize] == VALID && !self.sites.contains_key(&body),
            "a body is watched once, while it is valid"
        );
        self.unused.push(body);
    }

    /// How many times a prototype's layout has changed.
    #[must_use]
    pub(crate) fn layouts_changed(&self) -> u32 {
        self.layouts_changed
    }

    /// Registers `body`'s byte against a constant slot, answering whether it still is one.
    pub(crate) fn depend(&mut self, body: u32, object: u32, slot: u32) -> bool {
        let Some(watch) = self.objects.get_mut(&object) else {
            return false;
        };
        if watch.written(slot) {
            return false;
        }
        let held = watch.dependents.entry(slot).or_default();
        if !held.contains(&body) {
            held.push(body);
        }
        true
    }

    /// Registers `body`'s byte against a prototype's layout, any change to it sets the byte.
    pub(crate) fn depend_layout(&mut self, body: u32, object: u32) {
        let held = self.layouts.entry(object).or_default();
        if !held.contains(&body) {
            held.push(body);
        }
    }

    /// A prototype's layout changed, invalidating every body that assumed it.
    pub(crate) fn layout_changed(&mut self, object: u32) {
        self.layouts_changed = self.layouts_changed.wrapping_add(1);
        if let Some(bodies) = self.layouts.remove(&object) {
            self.traced("layout changed", object, u32::MAX, &bodies);
            for body in bodies {
                self.invalidate(body);
            }
        }
    }

    /// Prototypes died, so their layouts' dependents go before a handle is reused.
    ///
    /// The few layouts depended on looked up in a set of the many dead, where there are many.
    pub(crate) fn forget_layouts(&mut self, dead: &[u32]) {
        if self.layouts.is_empty() {
            return;
        }
        if dead.len() >= FORGOTTEN_TOGETHER
            && dead.len() > self.layouts.len() * 8
            && let Some(gone) = Handles::of(dead)
        {
            self.layouts.retain(|&object, _| !gone.contains(object));
            return;
        }
        for object in dead {
            self.layouts.remove(object);
        }
    }

    /// Registers `body`'s byte against what a field holds, by the field's owner layout.
    pub(crate) fn depend_field(&mut self, body: u32, owner: u32) {
        let held = self.fields.entry(owner).or_default();
        if !held.contains(&body) {
            held.push(body);
        }
    }

    /// A field widened ([`Shapes::widen`]), invalidating its readers.
    ///
    /// [`Shapes::widen`]: crate::heap::shape::Shapes::widen
    pub(crate) fn field_changed(&mut self, owner: u32) {
        if let Some(bodies) = self.fields.remove(&owner) {
            self.traced("field widened", owner, u32::MAX, &bodies);
            for body in bodies {
                self.invalidate(body);
            }
        }
    }

    /// Registers `body`'s byte against a layout staying stable.
    pub(crate) fn depend_stable(&mut self, body: u32, shape: u32) {
        let held = self.stable.entry(shape).or_default();
        if !held.contains(&body) {
            held.push(body);
        }
    }

    /// An object left a stable layout, invalidating bodies that trusted it.
    ///
    /// See [`Shapes::leave`].
    ///
    /// [`Shapes::leave`]: crate::heap::shape::Shapes::leave
    pub(crate) fn layout_left(&mut self, shape: u32) {
        if let Some(bodies) = self.stable.remove(&shape) {
            self.traced("layout left", shape, u32::MAX, &bodies);
            for body in bodies {
                self.invalidate(body);
            }
        }
    }

    /// The name fixed function bindings are watched under (`Dependency::FixedFunctions`).
    ///
    /// An id no string has, written by a debugger's write of any variable
    /// ([`Watches::lexical_written`]).
    pub(crate) const FIXED_FUNCTIONS: u32 = u32::MAX - 1;

    /// Whether a compiled body may write a script's `let` or `class` of this name.
    #[must_use]
    pub(crate) fn lexical_may_be_written(&self, name: u32) -> bool {
        self.lexicals_unknown || self.lexicals_written.contains(&name)
    }

    /// The names written by, for a request's [`Watches::lexical_may_be_written`].
    ///
    /// `None` where every name counts.
    pub(crate) fn lexicals_written(&self) -> Option<std::sync::Arc<FxHashSet<u32>>> {
        (!self.lexicals_unknown).then(|| std::sync::Arc::clone(&self.lexicals_written))
    }

    /// Registers `body`'s byte against a script's `let` or `class` of this name not being written.
    pub(crate) fn depend_lexical(&mut self, body: u32, name: u32) {
        let held = self.lexical_bodies.entry(name).or_default();
        if !held.contains(&body) {
            held.push(body);
        }
    }

    /// A body writing by this name was compiled, invalidating bodies holding it as a constant.
    pub(crate) fn lexical_written(&mut self, name: u32) {
        if self.lexicals_written.contains(&name) {
            return;
        }
        std::sync::Arc::make_mut(&mut self.lexicals_written).insert(name);
        if let Some(bodies) = self.lexical_bodies.remove(&name) {
            self.traced("lexical written", name, u32::MAX, &bodies);
            for body in bodies {
                self.invalidate(body);
            }
        }
    }

    /// Code cache bodies were loaded, so every name counts as written from now on.
    pub(crate) fn lexicals_unknown(&mut self) {
        self.lexicals_unknown = true;
        let bodies: Vec<u32> = self
            .lexical_bodies
            .drain()
            .flat_map(|(_, bodies)| bodies)
            .collect();
        self.traced("lexicals unknown", u32::MAX, u32::MAX, &bodies);
        for body in bodies {
            self.invalidate(body);
        }
    }

    /// Registers `body`'s byte against there being no `[[IsHTMLDDA]]` object.
    pub(crate) fn depend_no_html_dda(&mut self, body: u32) {
        if self.detectable.last() != Some(&body) {
            self.detectable.push(body);
        }
    }

    /// Registers `body`'s byte against no prototype having an element.
    pub(crate) fn depend_no_elements(&mut self, body: u32) {
        if self.holeless.last() != Some(&body) {
            self.holeless.push(body);
        }
    }

    /// A standard prototype got its first element, invalidating bodies that took none.
    pub(crate) fn elements_made(&mut self) {
        let bodies = std::mem::take(&mut self.holeless);
        self.traced("prototype elements made", u32::MAX, u32::MAX, &bodies);
        for body in bodies {
            self.invalidate(body);
        }
    }

    /// A host made the first `[[IsHTMLDDA]]` object, invalidating bodies that took none.
    pub(crate) fn html_dda_made(&mut self) {
        let bodies = std::mem::take(&mut self.detectable);
        self.traced("html_dda made", u32::MAX, u32::MAX, &bodies);
        for body in bodies {
            self.invalidate(body);
        }
    }

    /// Drops what was registered against layouts the sweep freed, before their ids are reused.
    pub(crate) fn forget_shapes(&mut self, dead: impl Fn(u32) -> bool) {
        self.fields.retain(|&shape, _| !dead(shape));
        self.stable.retain(|&shape, _| !dead(shape));
    }

    /// Whether a body depends on the window of side-table slot `index`.
    #[must_use]
    pub(crate) fn has_window_dependents(&self, index: u32) -> bool {
        self.windows.contains_key(&index)
    }

    /// Registers `body`'s byte against the window of the typed array in side-table slot `index`.
    pub(crate) fn depend_window(&mut self, body: u32, index: u32) {
        let held = self.windows.entry(index).or_default();
        if !held.contains(&body) {
            held.push(body);
        }
    }

    /// A typed array's window was rewritten, invalidating bodies holding it.
    pub(crate) fn window_changed(&mut self, index: u32) {
        // Most programs compile nothing that reads a window, and most views die unread.
        if self.windows.is_empty() {
            return;
        }
        if let Some(bodies) = self.windows.remove(&index) {
            self.traced("window moved", index, u32::MAX, &bodies);
            for body in bodies {
                self.invalidate(body);
            }
        }
    }

    /// Whether a body's facts still hold.
    #[must_use]
    pub(crate) fn valid(&self, body: u32) -> bool {
        self.validity[body as usize] == VALID
    }

    /// The patch sites of a body's installed code (`Compiled::valid_sites`).
    ///
    /// Written at once where the body is already invalid.
    pub(crate) fn install_sites(&mut self, body: u32, sites: Vec<(usize, u64, u8)>) {
        if self.valid(body) {
            self.sites.insert(body, sites);
        } else {
            Self::patch(&sites);
        }
    }

    /// Whether a body's patch sites are held, to be written when its facts fail.
    #[cfg(all(test, not(miri)))]
    pub(crate) fn has_sites(&self, body: u32) -> bool {
        self.sites.contains_key(&body)
    }

    /// A body's code is given back, so its patch sites are no longer its.
    pub(crate) fn forget_sites(&mut self, body: u32) {
        self.sites.remove(&body);
    }

    /// Invalidates bodies, writing a jump to each one's exit over its check sites.
    ///
    /// Reasons are kept under `ROCKJUMPER_JIT_TRACE_DEOPT`, a line printed under
    /// `ROCKJUMPER_JIT_TRACE`.
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    fn traced(&mut self, what: &'static str, object: u32, slot: u32, bodies: &[u32]) {
        if bodies.is_empty() {
            return;
        }
        if crate::jit::tracing_deopts() {
            self.why
                .extend(bodies.iter().map(|&body| (body, (what, object, slot))));
        }
        if crate::jit::tracing() > 0 {
            let slot = if slot == u32::MAX {
                String::new()
            } else {
                format!(" slot {slot}")
            };
            eprintln!(
                "[jit] watch: {what}: object {object}{slot}, {} bodies invalid: {bodies:?}",
                bodies.len()
            );
        }
    }

    /// Takes why `body` was set invalid, where `ROCKJUMPER_JIT_TRACE_DEOPT` kept it.
    ///
    /// The kind of fact, the object or layout, and the slot (`u32::MAX` for none).
    pub(crate) fn why(&mut self, body: u32) -> Option<(&'static str, u32, u32)> {
        self.why.remove(&body)
    }

    fn invalidate(&mut self, body: u32) {
        self.validity[body as usize] = INVALID;
        if let Some(held) = &mut self.held {
            if self.sites.contains_key(&body) {
                held.push(body);
            }
        } else if let Some(sites) = self.sites.remove(&body) {
            Self::patch(&sites);
        }
    }

    /// Holds the sites of bodies set invalid from here until [`Watches::patch_held`].
    ///
    /// For a collection, which runs no compiled code, and whose dead objects are mostly watched by
    /// bodies that die with them.
    pub(crate) fn hold_patches(&mut self) {
        self.held.get_or_insert_with(Vec::new);
    }

    /// Writes the sites [`Watches::hold_patches`] held, of the bodies whose code is still there.
    pub(crate) fn patch_held(&mut self) {
        for body in self.held.take().unwrap_or_default() {
            if let Some(sites) = self.sites.remove(&body) {
                Self::patch(&sites);
            }
        }
    }

    fn patch(sites: &[(usize, u64, u8)]) {
        for &(at, bytes, len) in sites {
            // SAFETY: a patch site of code the engine placed and has not given back, a body's sites
            // go when its code does (`forget_sites`), written on the engine's thread from inside
            // the engine, no code runs while it is written.
            unsafe { rockjumper_jit::patch(at as *mut u8, bytes, len) };
        }
    }

    /// A write to a watched slot, which held `old`, invalidating bodies holding it constant.
    ///
    /// A first value over the declared `undefined` is an initialization and keeps it constant.
    pub(crate) fn written(&mut self, object: u32, slot: u32, old: crate::value::Value) {
        if self
            .objects
            .get(&object)
            .is_none_or(|watch| watch.written(slot))
        {
            return;
        }
        self.touched(object);
        let Some(watch) = self.objects.get_mut(&object) else {
            return;
        };
        let bodies = watch.dependents.remove(&slot).unwrap_or_default();
        if old.is_undefined() {
            self.initialized.push((object, slot));
        } else {
            watch.set_written(slot);
            self.settled = self.settled.wrapping_add(1);
        }
        self.traced("slot written", object, slot, &bodies);
        for body in bodies {
            self.invalidate(body);
        }
    }

    /// A property added to a watched object, its slot's first value.
    pub(crate) fn added(&mut self, object: u32, slot: u32) {
        if self.objects.contains_key(&object) {
            self.touched(object);
            self.initialized.push((object, slot));
        }
    }

    /// How many slots given their first value wait to be looked at.
    #[cfg(test)]
    pub(crate) fn first_values_waiting(&self) -> usize {
        self.initialized.len()
    }

    /// The slots given their first value since the last look.
    pub(crate) fn take_initialized(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.initialized)
    }

    /// A script's lexical binding declared, by its scope and slot.
    pub(crate) fn declared_lexical(&mut self, scope: u32, slot: u32) {
        self.lexicals.push((scope, slot));
    }

    /// The script's lexical bindings to look at, declared or valueless since the last look.
    ///
    /// [`Watches::keep_lexicals`] hands back those still in their dead zone.
    pub(crate) fn take_lexicals(&mut self) -> Vec<(u32, u32)> {
        std::mem::take(&mut self.lexicals)
    }

    /// The bindings still in their dead zone, to be looked at again.
    pub(crate) fn keep_lexicals(&mut self, waiting: Vec<(u32, u32)>) {
        self.lexicals.extend(waiting);
    }

    /// A watched object's layout changed other than by an addition.
    ///
    /// Its `slots` are no constants any more, a delete naming only its own slot. A slot added after
    /// this is constant again.
    pub(crate) fn reshaped(&mut self, object: u32, slots: std::ops::Range<u32>) {
        self.touched(object);
        let Some(watch) = self.objects.get_mut(&object) else {
            return;
        };
        let mut bodies = Vec::new();
        for slot in slots {
            watch.set_written(slot);
            bodies.extend(watch.dependents.remove(&slot).unwrap_or_default());
        }
        self.settled = self.settled.wrapping_add(1);
        self.traced("reshaped", object, u32::MAX, &bodies);
        for body in bodies {
            self.invalidate(body);
        }
    }

    /// A watched object's slots renumbered by `moves`, each property keeping its written bit.
    ///
    /// Bodies holding a moved or removed slot are invalidated.
    pub(crate) fn renumbered(&mut self, object: u32, moves: &[(u32, u32)]) {
        self.touched(object);
        let Some(watch) = self.objects.get_mut(&object) else {
            return;
        };
        let mut written = Watch::default();
        for &(old, new) in moves {
            if watch.written(old) {
                written.set_written(new);
            }
        }
        watch.written = written.written;
        let unmoved: FxHashSet<u32> = moves
            .iter()
            .filter(|(old, new)| old == new)
            .map(|&(old, _)| old)
            .collect();
        let mut bodies = Vec::new();
        watch.dependents.retain(|slot, held| {
            let kept = unmoved.contains(slot);
            if !kept {
                bodies.append(held);
            }
            kept
        });
        self.settled = self.settled.wrapping_add(1);
        self.traced("renumbered", object, u32::MAX, &bodies);
        for body in bodies {
            self.invalidate(body);
        }
    }

    /// A watched object that died, its handle may name another object next.
    pub(crate) fn forget(&mut self, object: u32) {
        if let Some(watch) = self.objects.remove(&object) {
            for (slot, bodies) in watch.dependents {
                self.traced("died", object, slot, &bodies);
                for body in bodies {
                    self.invalidate(body);
                }
            }
        }
    }

    /// The watched objects one sweep found dead, each forgotten as [`Watches::forget`] does.
    ///
    /// Where they are most of the table, as when a program drops the prototypes of the generators it
    /// made, one pass over the table against a bit per dead handle costs less than a removal each.
    pub(crate) fn forget_dead(&mut self, dead: &[u32]) {
        if dead.len() < FORGOTTEN_TOGETHER || dead.len() * 2 < self.objects.len() {
            return self.forget_each(dead);
        }
        let Some(gone) = Handles::of(dead) else {
            return self.forget_each(dead);
        };
        let mut held = Vec::new();
        self.objects.retain(|&object, watch| {
            let died = gone.contains(object);
            if died && !watch.dependents.is_empty() {
                held.push((object, std::mem::take(&mut watch.dependents)));
            }
            !died
        });
        for (object, dependents) in held {
            for (slot, bodies) in dependents {
                self.traced("died", object, slot, &bodies);
                for body in bodies {
                    self.invalidate(body);
                }
            }
        }
    }

    fn forget_each(&mut self, dead: &[u32]) {
        for &object in dead {
            self.forget(object);
        }
    }

    /// Forgets the first values waiting to be looked at whose objects are watched no more.
    ///
    /// After a sweep has told of the dead ([`Watches::forget`]). The list is otherwise looked at
    /// only where a body is compiled, so a host making and dropping realms would keep every realm's
    /// slots.
    pub(crate) fn forget_first_values_of_the_dead(&mut self) {
        let watched = &self.objects;
        self.initialized
            .retain(|(object, _)| watched.contains_key(object));
    }
}

impl Default for Watches {
    fn default() -> Self {
        Self::new()
    }
}

/// The watches of the objects in `place`'s cage and its handle there, or `None`.
#[inline]
fn watches_of(place: *const u8) -> Option<(*mut Watches, u32)> {
    let header = cage::header_of(place)?;
    // SAFETY: a live cage's header, written when the cage was made.
    let watches = unsafe { (*header).watches };
    let base = cage::base_of(place.addr());
    (!watches.is_null()).then(|| (watches, ((place.addr() - base) / GRANULE) as u32))
}

/// A slot of a watched object written over `old`, as [`Object::set_slot`] calls.
///
/// [`Object::set_slot`]: super::object::Object::set_slot
pub(crate) fn note_written(place: *const u8, slot: u32, old: crate::value::Value) {
    if let Some((watches, object)) = watches_of(place) {
        // SAFETY: the registry the cage's header names, reached only through that pointer and the
        // engine's `WatchesHeap`, neither of which holds a reference across a slot write.
        unsafe { (*watches).written(object, slot, old) };
    }
}

/// The watches, owned as [`RunsHeap`] owns the runs, reached through the cage header.
///
/// [`RunsHeap`]: super::runs::RunsHeap
pub(crate) struct WatchesHeap(std::ptr::NonNull<Watches>);

impl WatchesHeap {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self(std::ptr::NonNull::from(Box::leak(Box::new(Watches::new()))))
    }

    /// The pointer an object cage's header keeps.
    #[must_use]
    pub(crate) fn pointer(&self) -> *mut Watches {
        self.0.as_ptr()
    }

    /// Where the `settled` count is ([`rockjumper_jit::abi::World::watch_settled`]).
    #[must_use]
    pub(crate) fn settled_at(&self) -> *const u32 {
        // SAFETY: made from a leaked box in `new`, freed only in `drop`.
        unsafe { &raw const (*self.0.as_ptr()).settled }
    }

    /// The watches, for as long as `f` runs.
    #[inline]
    pub(crate) fn with<R>(&self, f: impl FnOnce(&mut Watches) -> R) -> R {
        // SAFETY: made from a leaked box in `new`, freed only in `drop`. Every use is one of these
        // scopes or a slot write through the header, and none of them runs inside another.
        f(unsafe { &mut *self.0.as_ptr() })
    }
}

impl Default for WatchesHeap {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for WatchesHeap {
    fn drop(&mut self) {
        // SAFETY: the box `new` leaked, freed once, after everything that held the pointer is gone.
        drop(unsafe { Box::from_raw(self.0.as_ptr()) });
    }
}

impl std::fmt::Debug for WatchesHeap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("WatchesHeap")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dead_of_a_sweep_are_forgotten_alike_one_by_one_and_in_one_pass() {
        // Below the bulk path's count and above it, three in four dying, the survivors between
        // them and the first below them all, close together and spread as a heap spreads them.
        for (count, apart) in [
            (FORGOTTEN_TOGETHER / 2, 3),
            (FORGOTTEN_TOGETHER * 4, 3),
            (FORGOTTEN_TOGETHER * 4, 200),
        ] {
            let mut watches = Watches::new();
            let handles: Vec<u32> = (0..count as u32).map(|at| 1000 + at * apart).collect();
            for &object in &handles {
                watches.watch(object);
            }
            let (survivor, dying) = (handles[4], handles[5]);
            let (kept, lost) = (watches.body().unwrap(), watches.body().unwrap());
            assert!(watches.depend(kept, survivor, 2) && watches.depend(lost, dying, 2));
            let dead: Vec<u32> = handles
                .iter()
                .enumerate()
                .filter(|&(at, _)| at % 4 != 0)
                .map(|(_, &object)| object)
                .collect();
            watches.forget_dead(&dead);
            assert_eq!(watches.count(), count / 4, "{count}");
            for (at, &object) in handles.iter().enumerate() {
                assert_eq!(watches.constant(object, 2), at % 4 == 0, "{count} {at}");
            }
            assert!(watches.valid(kept), "{count}");
            assert!(!watches.valid(lost), "{count}");
        }
    }

    #[test]
    fn the_layouts_of_dead_prototypes_are_forgotten_alike_few_or_many() {
        for (count, depended) in [(8, 8), (FORGOTTEN_TOGETHER * 4, 4)] {
            let mut watches = Watches::new();
            let handles: Vec<u32> = (0..count as u32).map(|at| 1000 + at * 200).collect();
            let bodies: Vec<u32> = handles[..depended]
                .iter()
                .map(|&object| {
                    let body = watches.body().unwrap();
                    watches.depend_layout(body, object);
                    body
                })
                .collect();
            // The first survives, every other depended on dies.
            watches.forget_layouts(&handles[1..]);
            for (at, &object) in handles[..depended].iter().enumerate() {
                watches.layout_changed(object);
                assert_eq!(watches.valid(bodies[at]), at != 0, "{count} {at}");
            }
        }
    }

    #[test]
    fn a_write_invalidates_what_held_the_slot_and_settles_it() {
        let mut watches = Watches::new();
        watches.watch(7);
        let body = watches.body().unwrap();
        assert!(watches.depend(body, 7, 3));
        assert!(watches.constant(7, 3) && watches.valid(body));
        let one = crate::value::Value::int(1);
        watches.written(7, 4, one);
        assert!(watches.valid(body), "another slot written");
        watches.written(7, 3, one);
        assert!(!watches.valid(body));
        assert!(
            !watches.constant(7, 3),
            "written once, never a constant again"
        );
        let later = watches.body().unwrap();
        assert!(!watches.depend(later, 7, 3));
        assert!(!watches.depend(later, 8, 0), "not watched");
    }

    #[test]
    fn a_body_that_writes_a_name_invalidates_what_held_a_lexical_of_it() {
        let mut watches = Watches::new();
        let (held, other) = (watches.body().unwrap(), watches.body().unwrap());
        watches.depend_lexical(held, 7);
        watches.depend_lexical(other, 8);
        assert!(!watches.lexical_may_be_written(7));
        watches.lexical_written(7);
        assert!(!watches.valid(held) && watches.valid(other));
        assert!(watches.lexical_may_be_written(7) && !watches.lexical_may_be_written(8));
        assert!(
            watches
                .lexicals_written()
                .is_some_and(|written| written.contains(&7))
        );
        watches.lexicals_unknown();
        assert!(!watches.valid(other), "a code cache loaded");
        assert!(watches.lexical_may_be_written(9) && watches.lexicals_written().is_none());
    }

    #[test]
    fn a_first_value_over_undefined_is_an_initialization() {
        let mut watches = Watches::new();
        watches.watch(2);
        let body = watches.body().unwrap();
        assert!(watches.depend(body, 2, 0));
        watches.written(2, 0, crate::value::Value::UNDEFINED);
        assert!(!watches.valid(body), "what held `undefined` is invalid");
        assert!(watches.constant(2, 0), "and the slot is a constant still");
        assert_eq!(watches.take_initialized(), vec![(2, 0)]);
        watches.written(2, 0, crate::value::Value::int(5));
        assert!(!watches.constant(2, 0), "a second value is a write");
    }

    #[test]
    fn a_dead_objects_first_values_are_not_looked_at() {
        let mut watches = Watches::new();
        watches.watch(2);
        watches.watch(3);
        watches.added(2, 0);
        watches.added(3, 0);
        watches.added(2, 1);
        // The sweep tells of the dead, and the handle 2 may name another object next.
        watches.forget(2);
        watches.forget_first_values_of_the_dead();
        assert_eq!(watches.take_initialized(), vec![(3, 0)]);
    }

    #[test]
    fn a_reshape_settles_every_slot() {
        let mut watches = Watches::new();
        watches.watch(1);
        let body = watches.body().unwrap();
        assert!(watches.depend(body, 1, 200));
        watches.reshaped(1, 0..201);
        assert!(!watches.valid(body));
        assert!(!watches.constant(1, 0) && !watches.constant(1, 200));
        assert!(
            watches.constant(1, 201),
            "a slot added after is the new property's"
        );
    }

    #[test]
    fn a_delete_in_place_settles_its_slots_only() {
        let mut watches = Watches::new();
        watches.watch(1);
        let (kept, gone) = (watches.body().unwrap(), watches.body().unwrap());
        assert!(watches.depend(kept, 1, 3) && watches.depend(gone, 1, 7));
        watches.reshaped(1, 7..9);
        assert!(watches.valid(kept) && !watches.valid(gone));
        assert!(watches.constant(1, 3) && !watches.constant(1, 7) && !watches.constant(1, 8));
    }

    #[test]
    fn a_renumbering_carries_each_propertys_constancy_to_its_new_slot() {
        let mut watches = Watches::new();
        watches.watch(1);
        let (kept, moved, gone) = (
            watches.body().unwrap(),
            watches.body().unwrap(),
            watches.body().unwrap(),
        );
        assert!(
            watches.depend(kept, 1, 0) && watches.depend(moved, 1, 4) && watches.depend(gone, 1, 2)
        );
        watches.written(1, 5, crate::value::Value::int(1));
        // Slot 2 deleted, 3. packed down by one.
        watches.renumbered(1, &[(0, 0), (1, 1), (3, 2), (4, 3), (5, 4)]);
        assert!(watches.valid(kept) && !watches.valid(moved) && !watches.valid(gone));
        assert!(watches.constant(1, 0) && watches.constant(1, 2) && watches.constant(1, 3));
        assert!(
            !watches.constant(1, 4),
            "the written property stays written where it went"
        );
    }

    #[cfg(not(miri))]
    #[test]
    fn a_collection_writes_the_sites_of_the_bodies_it_keeps_and_not_of_those_it_gives_back() {
        let mut arena = rockjumper_jit::CodeArena::default();
        let trap = rockjumper_jit::TRAP.repeat(8);
        let (gone, kept) = (
            arena.place(&trap).expect("code placed") as usize,
            arena.place(&trap).expect("code placed") as usize,
        );
        // SAFETY: four bytes of code the arena placed above and still holds.
        let read = |at: usize| unsafe { std::slice::from_raw_parts(at as *const u8, 4) }.to_vec();
        let jump = 0x1400_0002_u64;
        let mut watches = Watches::new();
        watches.watch(7);
        let (lost, held) = (watches.body().unwrap(), watches.body().unwrap());
        assert!(watches.depend(lost, 7, 2) && watches.depend(held, 7, 2));
        watches.install_sites(lost, vec![(gone, jump, 4)]);
        watches.install_sites(held, vec![(kept, jump, 4)]);
        watches.hold_patches();
        watches.forget_dead(&[7]);
        assert!(
            !watches.valid(lost) && !watches.valid(held),
            "both invalid at once"
        );
        assert_eq!(
            read(kept),
            trap[..4],
            "nothing written while the collection runs"
        );
        watches.forget_sites(lost);
        watches.patch_held();
        assert_eq!(read(gone), trap[..4], "the code given back is not written");
        assert_eq!(
            read(kept),
            jump.to_le_bytes()[..4],
            "the kept body's site written after"
        );
        let (later, site) = (
            watches.body().unwrap(),
            arena.place(&trap).expect("code placed") as usize,
        );
        watches.watch(8);
        assert!(watches.depend(later, 8, 0));
        watches.install_sites(later, vec![(site, jump, 4)]);
        watches.forget(8);
        assert_eq!(
            read(site),
            jump.to_le_bytes()[..4],
            "written at once outside a collection"
        );
    }
}
