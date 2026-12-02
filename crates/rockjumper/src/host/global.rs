// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The global object, the global `this` and the proxy between them, a browser's `WindowProxy`.
//!
//! The global `this` is a host exotic proxy forwarding to the current global object, retargeted on
//! navigation. [`GlobalProxyKind::Window`] keeps HTML's same-origin rules,
//! [`GlobalProxyKind::Plain`] forwards every key, and a [`HostExotic`] delegate is asked first
//! ([`Exotic::Ordinary`] forwards). A detached proxy refuses everything with `no access`.

use std::rc::Rc;

use crate::JsResult;
use crate::heap::object::{ObjectId, PropertyKey};
use crate::heap::shape::Attributes;
use crate::host::class::{ClassSpec, HostClass};
use crate::host::exotic::{Exotic, HostExotic};
use crate::ops::property::{Descriptor, Property};
use crate::value::Value;

/// Which rules a global proxy follows, HTML's or, for other hosts, plain forwarding.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GlobalProxyKind {
    /// HTML's `WindowProxy`, whose indexed properties are child frames only the delegate knows.
    ///
    /// A private element is refused (`HostEnsureCanAddPrivateElement`).
    Window,
    /// Plain forwarding, for a shell or a server host.
    ///
    /// Every key forwarded to the global object, and a private element kept on the proxy.
    Plain,
}

/// The proxy's internal methods, the host's delegate first, then forwarding to the target.
struct Forward {
    /// What the host answers itself, if anything.
    delegate: Option<Rc<dyn HostExotic>>,
    /// The class, for reading the target out of the proxy's field.
    class: std::cell::Cell<HostClass>,
    /// Whether an index is the delegate's alone.
    window: bool,
}

impl Forward {
    /// The window behind a proxy, or the refusal for one that has none.
    fn target(&self, engine: &mut crate::Engine, proxy: ObjectId) -> JsResult<ObjectId> {
        match engine.host_field(proxy, self.class.get(), 0) {
            Ok(value) if value.is_object() => Ok(ObjectId::from_raw(value.as_handle())),
            _ => engine.throw_type_error(crate::message::Message::NoAccess, &[]),
        }
    }

    /// Whether a key is no property of a window unless the delegate says it is.
    fn windows_index(&self, key: PropertyKey) -> bool {
        self.window && matches!(key, PropertyKey::Index(_))
    }
}

impl HostExotic for Forward {
    fn get_own_property(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        if let Some(delegate) = &self.delegate
            && let Exotic::Answer(found) = delegate.get_own_property(engine, object, key)?
        {
            return Ok(Exotic::Answer(found));
        }
        // An index that is not a child frame's is no property of a window's.
        if self.windows_index(key) {
            return Ok(Exotic::Answer(None));
        }
        let target = self.target(engine, object)?;
        Ok(Exotic::Answer(engine.get_own_property(target, key)?))
    }

    fn define_own_property(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
        descriptor: &Descriptor,
    ) -> JsResult<Exotic<bool>> {
        if let Some(delegate) = &self.delegate
            && let Exotic::Answer(done) =
                delegate.define_own_property(engine, object, key, descriptor)?
        {
            return Ok(Exotic::Answer(done));
        }
        if self.windows_index(key) {
            return Ok(Exotic::Answer(false));
        }
        let target = self.target(engine, object)?;
        Ok(Exotic::Answer(engine.define_property_from_descriptor(
            target, key, descriptor,
        )?))
    }

    fn set(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<Exotic<bool>> {
        if let Some(delegate) = &self.delegate
            && let Exotic::Answer(done) = delegate.set(engine, object, key, value, receiver)?
        {
            return Ok(Exotic::Answer(done));
        }
        if self.windows_index(key) {
            return Ok(Exotic::Answer(false));
        }
        // `OrdinarySet(W, P, V, Receiver)`, the receiver stays the proxy, so a setter on the
        // window's chain sees it as `this`, and a property that is created is created through it.
        let target = self.target(engine, object)?;
        Ok(Exotic::Answer(
            engine.set_property(target, key, value, receiver)?,
        ))
    }

    fn delete(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<bool>> {
        if let Some(delegate) = &self.delegate
            && let Exotic::Answer(done) = delegate.delete(engine, object, key)?
        {
            return Ok(Exotic::Answer(done));
        }
        if self.windows_index(key) {
            return Ok(Exotic::Answer(true));
        }
        let target = self.target(engine, object)?;
        Ok(Exotic::Answer(engine.delete_property(target, key)?))
    }

    fn all_own_keys(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
    ) -> JsResult<Exotic<Vec<PropertyKey>>> {
        // A delegate that answers the whole list answers for the window too, another origin's
        // `WindowProxy` names only what that origin may use, none of the window's own.
        match &self.delegate {
            Some(delegate) => delegate.all_own_keys(engine, object),
            None => Ok(Exotic::Ordinary),
        }
    }

    fn own_keys(&self, engine: &mut crate::Engine, object: ObjectId) -> JsResult<Vec<PropertyKey>> {
        let mut keys = match &self.delegate {
            Some(delegate) => delegate.own_keys(engine, object)?,
            None => Vec::new(),
        };
        let target = self.target(engine, object)?;
        keys.extend(engine.own_keys(target)?);
        Ok(keys)
    }

    fn prevent_extensions(&self, _: &mut crate::Engine, _: ObjectId) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Answer(false))
    }

    fn is_extensible(&self, _: &mut crate::Engine, _: ObjectId) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Answer(true))
    }

    fn get_prototype_of(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
    ) -> JsResult<Exotic<ObjectId>> {
        if let Some(delegate) = &self.delegate
            && let Exotic::Answer(proto) = delegate.get_prototype_of(engine, object)?
        {
            return Ok(Exotic::Answer(proto));
        }
        let target = self.target(engine, object)?;
        Ok(Exotic::Answer(engine.get_prototype_of(target)?))
    }

    fn set_prototype_of(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        prototype: ObjectId,
    ) -> JsResult<Exotic<bool>> {
        // `SetImmutablePrototype`, agreed to only for the prototype it already reports.
        let current = match self.get_prototype_of(engine, object)? {
            Exotic::Answer(current) => current,
            Exotic::Ordinary => engine.ordinary_prototype_of(object),
        };
        Ok(Exotic::Answer(current == prototype))
    }

    fn check_private_access(&self, engine: &mut crate::Engine, object: ObjectId) -> JsResult<()> {
        self.target(engine, object)?;
        match &self.delegate {
            Some(delegate) => delegate.check_private_access(engine, object),
            None => Ok(()),
        }
    }
}

/// Global objects, global proxies and the running realm.
impl crate::Engine {
    /// The class of global proxies, with the host's delegate if it has one.
    ///
    /// Every `WindowProxy` of a browser, or every realm's global proxy elsewhere
    /// ([`GlobalProxyKind`]). Registered once per delegate.
    pub fn register_global_proxy_class(
        &mut self,
        delegate: Option<Rc<dyn HostExotic>>,
        kind: GlobalProxyKind,
    ) -> HostClass {
        let window = kind == GlobalProxyKind::Window;
        let hooks = Rc::new(Forward {
            delegate,
            class: std::cell::Cell::new(HostClass::NONE),
            window,
        });
        let exotic: Rc<dyn HostExotic> = Rc::<Forward>::clone(&hooks);
        let class = self.register_host_class(ClassSpec {
            name: if window { "WindowProxy" } else { "global" },
            fields: &["window"],
            refuse_private_elements: window,
            exotic: Some(exotic),
            ..ClassSpec::default()
        });
        hooks.class.set(class);
        class
    }

    /// A global proxy of `class` whose target is realm `realm`'s global object.
    ///
    /// # Errors
    /// [`ClassError`] if `class` is not a global proxy class.
    ///
    /// # Panics
    /// If `realm` names no realm.
    ///
    /// [`ClassError`]: crate::host::ClassError
    pub fn make_global_proxy(
        &mut self,
        class: HostClass,
        realm: usize,
    ) -> Result<ObjectId, crate::host::ClassError> {
        let target = self.global_object_of(realm);
        let proxy = self.make_host_object(class, ObjectId::NONE, 0);
        let held = self.root_object(proxy);
        let done = self.set_host_field(proxy, class, 0, Value::object(target.raw()));
        self.unroot(held);
        done.map(|()| proxy)
    }

    /// Points a global proxy at another realm's global object, as navigation does.
    ///
    /// Every holder sees the new window from its next access on.
    ///
    /// # Errors
    /// [`ClassError`] for anything but a global proxy of `class`.
    ///
    /// # Panics
    /// If `realm` names no realm.
    ///
    /// [`ClassError`]: crate::host::ClassError
    pub fn retarget_global_proxy(
        &mut self,
        proxy: ObjectId,
        class: HostClass,
        realm: usize,
    ) -> Result<(), crate::host::ClassError> {
        self.door_object(proxy);
        let target = self.global_object_of(realm);
        self.set_host_field(proxy, class, 0, Value::object(target.raw()))?;
        self.renew_layout(proxy);
        Ok(())
    }

    /// Takes a global proxy's window away.
    ///
    /// As a browser does to a removed frame's `WindowProxy`. Every access through it is refused
    /// after.
    ///
    /// # Errors
    /// [`ClassError`] for anything but a global proxy of `class`.
    ///
    /// [`ClassError`]: crate::host::ClassError
    pub fn detach_global_proxy(
        &mut self,
        proxy: ObjectId,
        class: HostClass,
    ) -> Result<(), crate::host::ClassError> {
        self.door_object(proxy);
        self.set_host_field(proxy, class, 0, Value::UNDEFINED)?;
        self.renew_layout(proxy);
        Ok(())
    }

    /// Whether the running realm's window is gone, its global proxy detached.
    ///
    /// Nothing can be compiled in such a realm.
    #[must_use]
    pub(crate) fn realm_is_detached(&self) -> bool {
        let this = self.realm.global_this;
        if !this.is_object() {
            return false;
        }
        let proxy = ObjectId::from_raw(this.as_handle());
        let Some(class) = self.host_class_of(proxy) else {
            return false;
        };
        self.host_field(proxy, class, 0)
            .is_ok_and(|target| !target.is_object())
    }

    /// Gives a proxy a layout of its own under a fresh identity.
    ///
    /// So nothing learned of it before is found again.
    fn renew_layout(&mut self, proxy: ObjectId) {
        let old = self.objects.get(proxy).shape;
        let fresh = self.shapes.fresh_unique(old);
        self.note_reshape(proxy);
        self.objects.get_mut(proxy).shape = fresh;
    }

    /// The global object a global proxy forwards to.
    #[must_use]
    pub fn global_proxy_target(&self, proxy: ObjectId, class: HostClass) -> Option<ObjectId> {
        self.door_object(proxy);
        let target = self.host_field(proxy, class, 0).ok()?;
        target
            .is_object()
            .then(|| ObjectId::from_raw(target.as_handle()))
    }

    /// Realm `realm`'s global object, where its declarations land and its names are found.
    ///
    /// # Panics
    /// If `realm` names no realm.
    #[must_use]
    pub fn global_object_of(&self, realm: usize) -> ObjectId {
        let index = u32::try_from(realm).expect("a realm index");
        self.realm_at(index).expect("no such realm").global
    }

    /// The running realm's global object.
    #[must_use]
    pub fn global_object(&self) -> ObjectId {
        self.realm.global
    }

    /// The running realm's `Object.prototype`, what an ordinary object a host makes inherits from.
    #[must_use]
    pub fn object_prototype(&self) -> ObjectId {
        self.realm.object_prototype
    }

    /// The running realm's `Error`, as it was before any program could replace the global's.
    #[must_use]
    pub fn error_constructor(&self) -> ObjectId {
        self.realm.error_constructor
    }

    /// The running realm's global `this` value, the global object or a proxy before it.
    #[must_use]
    pub fn global_this(&self) -> Value {
        self.realm.global_this
    }

    /// The running realm's index, for [`Engine::in_realm`].
    ///
    /// [`Engine::in_realm`]: crate::Engine::in_realm
    #[must_use]
    pub fn current_realm(&self) -> usize {
        self.realm_index as usize
    }

    /// Names the global object in messages as node's is named, by its constructor as
    /// `#<Object>`, and a contextified global as `[object Object]`, where the engine names it as
    /// d8's, an object of class `global`.
    pub fn name_global_as_object(&mut self) {
        self.host_classes.global_as_object = true;
    }

    /// The realm a function belongs to, ECMA-262's `GetFunctionRealm`.
    ///
    /// As [`Engine::current_realm`] names one, through bound functions and proxies.
    ///
    /// # Errors
    /// The `TypeError` of a revoked proxy on the way, as the specification's.
    ///
    /// [`Engine::current_realm`]: crate::Engine::current_realm
    pub fn realm_of_function(&mut self, function: ObjectId) -> JsResult<usize> {
        self.door_object(function);
        self.function_realm_or_throw(function, "GetFunctionRealm")
            .map(|realm| realm as usize)
    }

    /// The names the running realm's scripts declared at top level with `let`, `const` and `class`.
    ///
    /// Not global object properties, but found by every later script and `eval`.
    #[must_use]
    pub fn global_lexical_names(&mut self) -> Vec<String> {
        let mut held: Vec<(u32, u32, crate::heap::string::StringId)> = self
            .realm
            .global_lexicals
            .iter()
            .map(|(&name, &(scope, slot))| (scope.raw(), slot, name))
            .collect();
        held.sort_unstable_by_key(|&(scope, slot, _)| (scope, slot));
        held.into_iter()
            .map(|(_, _, name)| self.strings.to_rust_string(name))
            .collect()
    }

    /// Makes `this` realm `realm`'s global `this` value, and `globalThis` with it.
    ///
    /// The second half of `InitializeHostDefinedRealm`, before anything runs, as compiled code
    /// takes the global `this` as a constant.
    ///
    /// # Panics
    /// If `realm` names no realm.
    pub fn set_global_this(&mut self, realm: usize, this: ObjectId) {
        self.door_object(this);
        self.in_realm(realm, |engine| {
            engine.realm.global_this = Value::object(this.raw());
            let global = engine.realm.global;
            let key = engine.key("globalThis");
            let property = Property::data(
                Value::object(this.raw()),
                Attributes::WRITABLE.with(Attributes::CONFIGURABLE),
            );
            engine.define_known(global, key, property);
        });
    }

    /// Makes an engine-made object, typically a realm's global, an instance of a host class.
    ///
    /// With the host's word and the class's fields, as a `Window` is its realm's global object.
    ///
    /// # Errors
    /// [`ClassError`] if the object is already of a class or not ordinary, or if the
    /// class is exotic.
    ///
    /// [`ClassError`]: crate::host::ClassError
    pub fn adopt_as_host_object(
        &mut self,
        object: ObjectId,
        class: HostClass,
        word: u64,
    ) -> Result<(), crate::host::ClassError> {
        use crate::heap::object::ObjectData;
        self.door_object(object);
        if class.is_exotic()
            || !matches!(
                *self.objects.get(object).data(),
                ObjectData::Ordinary {
                    class: HostClass::NONE,
                    ..
                }
            )
        {
            return Err(crate::host::ClassError::NOT_AN_INSTANCE);
        }
        self.objects
            .get_mut(object)
            .set_data(ObjectData::Ordinary { class, word });
        if class.notifies() {
            self.objects.own(object);
        }
        let held = self.root_object(object);
        let count = self.host_classes.get(class).field_count();
        for at in 0..count {
            let symbol = self.host_classes.get(class).field(at);
            self.define_named(
                object,
                PropertyKey::Private(symbol),
                Property::data(Value::UNDEFINED, Attributes::WRITABLE),
            );
        }
        self.unroot(held);
        Ok(())
    }
}
