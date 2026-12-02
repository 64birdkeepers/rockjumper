// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Realms that die, collected once no code can run in them.
//!
//! A realm lives while a function, module, frame, `ShadowRealm` or [`RealmHandle`] of it does, and
//! realms [`Engine::create_realm`] made live for good. A dead realm's index is never reused,
//! so no cache confuses it. What a host keeps per realm goes in [`Engine::set_realm_data`].
//!
//! [`Engine::create_realm`]: crate::Engine::create_realm
//! [`Engine::set_realm_data`]: crate::Engine::set_realm_data

use std::cell::RefCell;
use std::rc::Rc;

use crate::value::Value;

/// How long each realm lives, as the collector asks it.
#[derive(Debug)]
pub(crate) struct RealmLives {
    /// Realms that never die, realm zero, and every one [`Engine::create_realm`] made.
    ///
    /// [`Engine::create_realm`]: crate::Engine::create_realm
    forever: Vec<bool>,
    /// How many [`RealmHandle`]s name each realm.
    ///
    /// Behind an `Rc`, so a handle can let go in its `Drop` without the engine.
    pins: Rc<RefCell<Vec<u32>>>,
    /// The realms entered since the engine was last idle, one bit each.
    touched: Vec<u64>,
    /// The realms the host is done with ([`Engine::realm_disposed`]), one bit each.
    ///
    /// [`Engine::realm_disposed`]: crate::Engine::realm_disposed
    disposed: Vec<u64>,
    /// The realms only what reaches them holds, entered or not, one bit each, as a sandbox's realm
    /// its host links to the sandbox ([`Engine::create_dying_sandbox_realm`]).
    ///
    /// [`Engine::create_dying_sandbox_realm`]: crate::Engine::create_dying_sandbox_realm
    reached: Vec<u64>,
    /// How many excursions into another realm are open, [`Engine::in_realm`] nested.
    ///
    /// [`Engine::in_realm`]: crate::Engine::in_realm
    pub(crate) excursions: u32,
    /// The realms a `ShadowRealm` made, each with its maker, plus one.
    ///
    /// No object may cross one's boundary, and its security token is its maker's. Indices are never
    /// reused.
    shadows: Vec<u32>,
}

impl Default for RealmLives {
    fn default() -> Self {
        Self {
            forever: vec![true],
            pins: Rc::default(),
            touched: vec![1],
            disposed: Vec::new(),
            reached: Vec::new(),
            excursions: 0,
            shadows: Vec::new(),
        }
    }
}

impl RealmLives {
    /// Notes that a realm was entered.
    #[inline]
    pub(crate) fn touch(&mut self, index: u32) {
        let (word, bit) = (index as usize / 64, index % 64);
        if word >= self.touched.len() {
            self.touched.resize(word + 1, 0);
        }
        self.touched[word] |= 1 << bit;
    }

    /// Forgets that `index` was entered, where nothing can still hold it, the host done with it.
    ///
    /// No open excursion could hold it and it is not running, so it is a root only for what else
    /// holds it. A job it left behind entering it again makes it no root either
    /// ([`RealmLives::is_root`]).
    pub(crate) fn dispose(&mut self, index: u32, running: u32) {
        let (word, bit) = (index as usize / 64, index % 64);
        if word >= self.disposed.len() {
            self.disposed.resize(word + 1, 0);
        }
        self.disposed[word] |= 1 << bit;
        if self.excursions == 0
            && index != running
            && let Some(word) = self.touched.get_mut(index as usize / 64)
        {
            *word &= !(1 << (index % 64));
        }
    }

    /// Forgets that a `ShadowRealm`'s realm was entered, once the code that entered it has left.
    ///
    /// Entering it made it a root until the engine is next idle, which a program making realms in
    /// a loop never is. Left, it is held by what reaches it, its `ShadowRealm`, the functions made
    /// in it and the frames of code of it still running, unless an open excursion could come back.
    pub(crate) fn left_shadow(&mut self, shadow: u32, running: u32) {
        if self.excursions > 0 || shadow == running || !self.is_shadow(shadow as usize) {
            return;
        }
        if let Some(word) = self.touched.get_mut(shadow as usize / 64) {
            *word &= !(1 << (shadow % 64));
        }
    }

    /// Whether the host is done with a realm.
    pub(crate) fn is_disposed(&self, index: u32) -> bool {
        self.disposed
            .get(index as usize / 64)
            .is_some_and(|&word| word & (1 << (index % 64)) != 0)
    }

    /// Forgets every realm entered but `running`, the engine is idle.
    pub(crate) fn settle(&mut self, running: u32) {
        self.touched.fill(0);
        self.touch(running);
    }

    /// Says a realm lives only by what reaches it, its entering keeping it no longer than an
    /// excursion into it is open.
    pub(crate) fn hold_by_reach(&mut self, index: u32) {
        let (word, bit) = (index as usize / 64, index % 64);
        if word >= self.reached.len() {
            self.reached.resize(word + 1, 0);
        }
        self.reached[word] |= 1 << bit;
    }

    /// Says a new realm is one that never dies.
    pub(crate) fn keep_forever(&mut self, index: u32) {
        let at = index as usize;
        if at >= self.forever.len() {
            self.forever.resize(at + 1, false);
        }
        self.forever[at] = true;
    }

    /// Says a realm is a `ShadowRealm`'s, made by `parent`.
    pub(crate) fn mark_shadow(&mut self, index: u32, parent: u32) {
        let at = index as usize;
        if at >= self.shadows.len() {
            self.shadows.resize(at + 1, 0);
        }
        self.shadows[at] = parent + 1;
    }

    /// Whether a realm is a `ShadowRealm`'s.
    pub(crate) fn is_shadow(&self, index: usize) -> bool {
        self.shadows.get(index).is_some_and(|&parent| parent != 0)
    }

    /// The realm whose security token a realm has, itself or a `ShadowRealm`'s maker.
    pub(crate) fn token_realm(&self, mut index: usize) -> usize {
        // Bounded, though a realm's maker is always older than it.
        for _ in 0..64 {
            match self.shadows.get(index) {
                Some(&parent) if parent != 0 => index = parent as usize - 1,
                _ => break,
            }
        }
        index
    }

    /// Whether a realm is a root of a major collection.
    ///
    /// One entered since the engine was idle is, unless the host is done with it or only what
    /// reaches it holds it, and no excursion is open, the running realm and the frames' being
    /// roots of their own.
    pub(crate) fn is_root(&self, index: u32) -> bool {
        let at = index as usize;
        let held = |bits: &[u64]| {
            bits.get(at / 64)
                .is_some_and(|&word| word & (1 << (index % 64)) != 0)
        };
        self.forever.get(at).copied().unwrap_or(false)
            || self.pins.borrow().get(at).is_some_and(|&count| count > 0)
            || (held(&self.touched)
                && (self.excursions > 0 || !(held(&self.disposed) || held(&self.reached))))
    }

    /// A handle that keeps `index` alive while it or a clone of it is held.
    fn pin(&self, index: u32) -> RealmHandle {
        let mut pins = self.pins.borrow_mut();
        let at = index as usize;
        if at >= pins.len() {
            pins.resize(at + 1, 0);
        }
        pins[at] += 1;
        RealmHandle {
            index,
            pins: Rc::clone(&self.pins),
        }
    }
}

/// A realm the host is holding, alive while this or a clone of it is.
///
/// As a browser keeps a document in a frame tree. The realm dies at the first major collection
/// finding nothing else holding it.
#[derive(Debug)]
pub struct RealmHandle {
    /// The realm.
    index: u32,
    /// The counts it is one of.
    pins: Rc<RefCell<Vec<u32>>>,
}

impl RealmHandle {
    /// The realm's index, for [`Engine::in_realm`] and the other calls that take one.
    ///
    /// [`Engine::in_realm`]: crate::Engine::in_realm
    #[must_use]
    pub fn index(&self) -> usize {
        self.index as usize
    }
}

impl Clone for RealmHandle {
    fn clone(&self) -> Self {
        self.pins.borrow_mut()[self.index as usize] += 1;
        Self {
            index: self.index,
            pins: Rc::clone(&self.pins),
        }
    }
}

impl Drop for RealmHandle {
    fn drop(&mut self) {
        if let Some(count) = self.pins.borrow_mut().get_mut(self.index as usize) {
            *count = count.saturating_sub(1);
        }
    }
}

/// Realms the host holds, and their security tokens.
impl crate::Engine {
    /// A fresh realm that dies when nothing holds it, with the host's handle to it.
    ///
    /// What a browser makes for each document.
    ///
    /// # Panics
    /// When the engine already holds four billion realms.
    pub fn create_realm_handle(&mut self) -> RealmHandle {
        // A browser ends its process without a report of its own, the tally so far, each time it
        // makes a document's realm (`ROCKJUMPER_PROF_INSTR`, `instr-profile` builds only).
        #[cfg(feature = "instr-profile")]
        {
            crate::profile::arm();
            crate::profile::report();
        }
        let index = self.create_collectable_realm();
        self.realm_lives
            .pin(u32::try_from(index).expect("a realm index"))
    }

    /// Another handle to a realm that is alive.
    ///
    /// # Panics
    /// If the realm has died, or never was.
    #[must_use]
    pub fn hold_realm(&self, index: usize) -> RealmHandle {
        assert!(self.realm_is_alive(index), "realm {index} is not alive");
        self.realm_lives
            .pin(u32::try_from(index).expect("a realm index"))
    }

    /// Whether a realm is still there.
    #[must_use]
    pub fn realm_is_alive(&self, index: usize) -> bool {
        index == self.realm_index as usize || self.realms.get(index).is_some_and(Option::is_some)
    }

    /// What the compilation cache has done ([`Config::compilation_cache`]).
    ///
    /// How many bodies it copied into a realm, how many it keeps, and roughly their bytes.
    ///
    /// [`Config::compilation_cache`]: crate::host::Config::compilation_cache
    #[must_use]
    pub fn compilation_cache_counts(&self) -> (u64, usize, usize) {
        let (bodies, bytes) = self.compilation_cache.size();
        (self.compilation_cache.copied, bodies, bytes)
    }

    /// How many realms are alive.
    #[must_use]
    pub fn live_realm_count(&self) -> usize {
        self.realms.iter().filter(|realm| realm.is_some()).count()
    }

    /// How many modules are loaded, in every live realm.
    #[must_use]
    pub fn module_count(&self) -> usize {
        self.modules
            .iter()
            .filter(|module| !module.is_vacant())
            .count()
    }

    /// Says whom realm `realm` trusts.
    ///
    /// Realms of one token are one origin and see each other's frames in a stack trace. A realm
    /// given none trusts only itself.
    ///
    /// # Panics
    /// If `realm` names no realm.
    pub fn set_security_token(&mut self, realm: usize, token: u64) {
        let index = u32::try_from(realm).expect("a realm index");
        if index == self.realm_index {
            self.realm.security_token = Some(token);
        } else {
            let realm = self
                .realms
                .get_mut(realm)
                .and_then(Option::as_mut)
                .expect("no such realm");
            realm.security_token = Some(token);
        }
    }

    /// The token realm `realm` was given, if any.
    #[must_use]
    pub fn security_token(&self, realm: usize) -> Option<u64> {
        let index = u32::try_from(realm).ok()?;
        self.realm_at(index)?.security_token
    }

    /// Whether two realms are one origin, the same realm, or two given the same token.
    #[must_use]
    pub fn same_origin(&self, a: usize, b: usize) -> bool {
        // A `ShadowRealm` is of its maker's origin, given its maker's security token.
        let (a, b) = (
            self.realm_lives.token_realm(a),
            self.realm_lives.token_realm(b),
        );
        a == b
            || matches!((self.security_token(a), self.security_token(b)), (Some(x), Some(y)) if x == y)
    }

    /// The realm an object was made in.
    ///
    /// A function's own realm, else the realm whose `Object.prototype` its chain ends at. `None`
    /// for a chain ending at no realm's.
    pub(crate) fn creation_realm(&self, object: crate::heap::object::ObjectId) -> Option<usize> {
        if matches!(
            *self.objects.get(object).data(),
            crate::heap::object::ObjectData::Function { .. }
        ) {
            return Some(self.function_realm(object) as usize);
        }
        // A realm's global `this` may be a proxy a host put in front of its global, a window, whose
        // own chain ends nowhere, it is the realm's all the same.
        let this = Value::object(object.raw());
        if self.realm.global_this == this {
            return Some(self.realm_index as usize);
        }
        if let Some(index) = self.realms.iter().position(|realm| {
            realm
                .as_ref()
                .is_some_and(|realm| realm.global_this == this)
        }) {
            return Some(index);
        }
        // A proxy has no chain of its own.
        if let Some(proxy) = self.proxy_of(object)
            && proxy.target.is_some()
        {
            return self.creation_realm(proxy.target);
        }
        let mut at = object;
        for _ in 0..64 {
            let above = self.ordinary_prototype_of(at);
            if above.is_none() {
                break;
            }
            at = above;
        }
        if at == self.realm.object_prototype {
            return Some(self.realm_index as usize);
        }
        self.realms.iter().position(|realm| {
            realm
                .as_ref()
                .is_some_and(|realm| realm.object_prototype == at)
        })
    }

    /// Keeps `value` in the current realm's `slot`, for as long as the realm lives.
    ///
    /// A host keeping something in another realm enters it first.
    pub fn set_realm_data(&mut self, slot: usize, value: Value) {
        self.door(value);
        let data = std::sync::Arc::make_mut(&mut self.realm.host_data);
        if slot >= data.len() {
            data.resize(slot + 1, Value::UNDEFINED);
        }
        data[slot] = value;
    }

    /// The host's word for an `import()` the current realm's code makes where no script or module
    /// is running, as an indirect `eval` or a `Function` a job calls runs no script of its own,
    /// whose code takes this word, [`Origin`].
    ///
    /// Code that runs as a script or a module asks with its own word, none being a word too. node's
    /// `vm` gives a context the `importModuleDynamically` it was made with so, and its main
    /// context, which has none, refuses such an `import()`.
    ///
    /// [`Origin`]: crate::Origin
    pub fn set_realm_origin(&mut self, host: u64) {
        self.realm.origin = host;
    }

    /// What the current realm keeps in slot `slot`, `undefined` where nothing was kept.
    #[must_use]
    pub fn realm_data(&self, slot: usize) -> Value {
        self.realm
            .host_data
            .get(slot)
            .copied()
            .unwrap_or(Value::UNDEFINED)
    }

    /// Notes that the engine is idle, nothing running and no excursion open.
    ///
    /// No Rust local can hold a realm then, so realms entered since stop being roots for that
    /// reason.
    pub(crate) fn settle_realms(&mut self) {
        if self.frames.is_empty()
            && self.realm_lives.excursions == 0
            && !self.draining
            && self.native_depth == 0
        {
            self.realm_lives.settle(self.realm_index);
            // And what the last instruction left for the next, the last `new`'s constructor or
            // `return`'s value, a root nothing will pick up now, before a gone realm's collection.
            self.pending = crate::vm::Pending::EMPTY;
            if let Some((born, made_from, wasm_from)) = self.realms_disposed.take() {
                self.realm_gone(born, made_from, wasm_from);
            }
        }
    }
}
