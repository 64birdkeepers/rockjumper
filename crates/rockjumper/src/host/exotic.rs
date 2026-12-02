// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Host objects whose internal methods are the host's, `WebIDL`'s legacy platform objects.
//!
//! As `nodes[3]` or `localStorage.theme`, whose properties the host computes. A class carries a
//! [`HostExotic`], and each method answers or says [`Exotic::Ordinary`], so a class implements only
//! what it overrides. The methods may allocate, call JavaScript and throw, rooting what they hold
//! (`crate::Engine::root_object`).

use crate::JsResult;
use crate::heap::object::{ObjectId, PropertyKey};
use crate::ops::property::{Descriptor, Property};
use crate::value::Value;

/// A host's answer, or its deferral to the ordinary one.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Exotic<T> {
    /// The object's ordinary internal method answers.
    Ordinary,
    /// This is the answer.
    Answer(T),
}

/// The internal methods a host class answers for itself.
///
/// Every method has a default that defers to the ordinary behavior. A class overrides what its
/// specification overrides. `object` is the instance the method is asked of.
#[expect(
    unused_variables,
    reason = "the defaults ignore what an override reads"
)]
pub trait HostExotic {
    /// `[[GetOwnProperty]](P)`, `Answer(None)` for a property the object does not have.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn get_own_property(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<Option<Property>>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[DefineOwnProperty]](P, Desc)`.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn define_own_property(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
        descriptor: &Descriptor,
    ) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[Get]](P, Receiver)`, for a host answering a read without building a descriptor.
    ///
    /// A class leaving it ordinary is read through its `[[GetOwnProperty]]` and prototype chain.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn get(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
        receiver: Value,
    ) -> JsResult<Exotic<Value>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[Set]](P, V, Receiver)`.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn set(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
        value: Value,
        receiver: Value,
    ) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[Delete]](P)`.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn delete(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[OwnPropertyKeys]]`, the host's keys before the object's ordinary own keys.
    ///
    /// In Web IDL order, supported indices, supported names, then what was defined on the object.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn own_keys(&self, engine: &mut crate::Engine, object: ObjectId) -> JsResult<Vec<PropertyKey>> {
        Ok(Vec::new())
    }

    /// `[[OwnPropertyKeys]]` whole, `Answer` with every key, ordinary ones only as named.
    ///
    /// As HTML's `CrossOriginOwnPropertyKeys` names only what another origin may use. `Ordinary`
    /// asks [`HostExotic::own_keys`] for the keys before the ordinary ones.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn all_own_keys(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
    ) -> JsResult<Exotic<Vec<PropertyKey>>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[PreventExtensions]]()`. A Web IDL legacy platform object answers `false`.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn prevent_extensions(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
    ) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[IsExtensible]]()`.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn is_extensible(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
    ) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[GetPrototypeOf]]()`, `Answer(ObjectId::NONE)` for `null`.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn get_prototype_of(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
    ) -> JsResult<Exotic<ObjectId>> {
        Ok(Exotic::Ordinary)
    }

    /// `[[SetPrototypeOf]](V)`.
    ///
    /// A class whose [`ClassSpec`](crate::host::ClassSpec) fixes the prototype never reaches it.
    ///
    /// # Errors
    /// Whatever the host throws.
    fn set_prototype_of(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        prototype: ObjectId,
    ) -> JsResult<Exotic<bool>> {
        Ok(Exotic::Ordinary)
    }

    /// Whether the running code may touch the object's private elements.
    ///
    /// `#x`, `#x = v`, `#x in o` and a class adding its own, which no method above is asked about.
    /// A host refusing a caller outright throws here too.
    ///
    /// # Errors
    /// The host's refusal.
    fn check_private_access(&self, engine: &mut crate::Engine, object: ObjectId) -> JsResult<()> {
        Ok(())
    }

    /// Whether the class answers for names as well as indices.
    ///
    /// `false` for Web IDL's legacy platform objects with only an indexed getter, whose names then
    /// live in their layout. Asked once, at registration.
    fn answers_names(&self) -> bool {
        true
    }
}

/// Well-known symbols.
impl crate::Engine {
    /// Whether a key is a well-known symbol such as `Symbol.toStringTag`.
    ///
    /// A refusing object still answers these with nothing, as HTML's
    /// `CrossOriginGetOwnPropertyHelper` does.
    #[must_use]
    pub fn is_well_known_symbol(&self, key: PropertyKey) -> bool {
        match key {
            PropertyKey::Symbol(symbol) => self
                .symbols
                .try_get(symbol)
                .is_some_and(|symbol| symbol.well_known),
            _ => false,
        }
    }
}
