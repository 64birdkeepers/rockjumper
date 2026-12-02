// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Classes of host objects, ordinary objects carrying a word of the host's.
//!
//! The class sits in the data word and the host's `u64` in the payload, so a brand check is one
//! load and every fast path applies. A subtype test is one comparison of ancestors kept by depth,
//! and deaths are handed over at the next checkpoint ([`Engine::take_host_deaths`]).
//!
//! [`Engine::take_host_deaths`]: crate::Engine::take_host_deaths

use std::rc::Rc;

use crate::JsResult;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey, SymbolId};
use crate::heap::shape::Attributes;
use crate::ops::property::Property;
use crate::value::Value;

/// A class of host objects, its record's index and two hot facts.
///
/// The high bits say whether its instances' deaths are queued for the host and whether its internal
/// methods are the host's. Zero is no class, the class of every object the engine makes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[repr(transparent)]
pub struct HostClass(u32);

impl HostClass {
    /// No class, the data word of every object the engine makes.
    pub const NONE: Self = Self(0);
    /// The bits that are the index.
    const INDEX: u32 = (1 << 24) - 1;
    /// Instances are owners, and their death is queued for the host.
    const NOTIFY: u32 = 1 << 30;
    /// Instances are [`ObjectData::HostExotic`], their internal methods the host's.
    const EXOTIC: u32 = rockjumper_jit::layout::HOST_CLASS_EXOTIC;

    /// Whether this is no class.
    #[inline]
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == 0
    }

    /// The class's record in the engine's table.
    #[inline]
    #[must_use]
    pub(crate) const fn index(self) -> usize {
        (self.0 & Self::INDEX) as usize
    }

    /// Whether the death of an instance is queued for the host.
    #[inline]
    #[must_use]
    pub const fn notifies(self) -> bool {
        self.0 & Self::NOTIFY != 0
    }

    /// Whether the class's internal methods are the host's.
    #[inline]
    #[must_use]
    pub const fn is_exotic(self) -> bool {
        self.0 & Self::EXOTIC != 0
    }

    /// The bits, for a host that files classes in a table of its own.
    #[inline]
    #[must_use]
    pub const fn raw(self) -> u32 {
        self.0
    }
}

/// What a host says about a class when it registers one.
///
/// Built with `..ClassSpec::default()` so that what a later version adds does not break a host.
#[derive(Default)]
pub struct ClassSpec<'a> {
    /// What the class is called, for messages and the heap walk, Web IDL's interface name.
    pub name: &'a str,
    /// The class it extends, whose instance each of its instances also is.
    pub parent: Option<HostClass>,
    /// The private names every instance owns from birth, after its ancestors'.
    ///
    /// Read and written with [`Api::host_field`] and [`Api::set_host_field`].
    ///
    /// [`Api::host_field`]: crate::Api::host_field
    /// [`Api::set_host_field`]: crate::Api::set_host_field
    pub fields: &'a [&'a str],
    /// Whether the word of every instance that dies is queued for the host ([`OnHostDeath`]).
    pub death_notices: bool,
    /// Whether an instance's prototype is fixed once made, as for `Window` and `Location`.
    pub immutable_prototype: bool,
    /// Whether private elements may not be added to an instance.
    ///
    /// HTML's answer to `HostEnsureCanAddPrivateElement` for a `WindowProxy`.
    pub refuse_private_elements: bool,
    /// The internal methods the class answers itself, making its instances host exotic objects.
    pub exotic: Option<Rc<dyn crate::host::exotic::HostExotic>>,
    /// How an instance crosses a structured clone ([`HostClone`]), else refused.
    ///
    /// Not inherited, as `File` is serializable in its own right.
    ///
    /// [`HostClone`]: crate::host::HostClone
    pub clone: Option<Rc<dyn crate::host::HostClone>>,
}

impl std::fmt::Debug for ClassSpec<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ClassSpec")
            .field("name", &self.name)
            .field("parent", &self.parent)
            .field("fields", &self.fields)
            .field("death_notices", &self.death_notices)
            .field("immutable_prototype", &self.immutable_prototype)
            .field("refuse_private_elements", &self.refuse_private_elements)
            .field("exotic", &self.exotic.is_some())
            .field("clone", &self.clone.is_some())
            .finish()
    }
}

/// A class, as the engine keeps it.
pub(crate) struct ClassRecord {
    name: Box<str>,
    /// Its ancestors by depth, itself last, `display[d]` is its ancestor at depth `d`.
    display: Box<[HostClass]>,
    /// Every field an instance owns, its ancestors' first, as their private names.
    fields: Box<[SymbolId]>,
    /// How many of [`ClassRecord::fields`] are the class's own, at the end.
    own_fields: usize,
    /// See [`ClassSpec::immutable_prototype`].
    pub(crate) immutable_prototype: bool,
    /// See [`ClassSpec::refuse_private_elements`].
    pub(crate) refuse_private_elements: bool,
    /// See [`ClassSpec::exotic`].
    pub(crate) exotic: Option<Rc<dyn crate::host::exotic::HostExotic>>,
    /// Whether an instance's names are its layout's though the class is exotic.
    ///
    /// Its methods answer indices alone ([`HostExotic::answers_names`]).
    ///
    /// [`HostExotic::answers_names`]: crate::host::exotic::HostExotic::answers_names
    pub(crate) names_by_layout: bool,
    /// See [`ClassSpec::clone`].
    pub(crate) clone: Option<Rc<dyn crate::host::HostClone>>,
    /// The words of instances that died and the host has not yet been told of.
    dead: Vec<u64>,
    /// The layout an instance is born with, by prototype, a root of the class's own.
    ///
    /// No cache that learned an ordinary layout meets an instance, and making one is one
    /// allocation.
    pub(crate) layouts: Vec<(ObjectId, crate::heap::shape::ShapeId)>,
    /// The layout a pristine instance is born with (`crate::host::pristine`), weak, as `layouts`.
    pub(crate) pristine: Vec<(ObjectId, crate::heap::shape::ShapeId)>,
}

impl ClassRecord {
    /// How many fields an instance owns, its ancestors' included.
    pub(crate) fn field_count(&self) -> usize {
        self.fields.len()
    }

    /// The private name of an instance's field, its ancestors' first.
    pub(crate) fn field(&self, at: usize) -> SymbolId {
        self.fields[at]
    }
}

/// What the host is told at a checkpoint, a class and its dead instances' words.
pub type OnHostDeath = Box<dyn FnMut(&mut crate::Engine, HostClass, Vec<u64>)>;

/// What the host asks of a receiver the brand check refused.
///
/// See [`Engine::set_security_check`]. `Err` with what to throw instead of "Illegal
/// invocation".
///
/// [`Engine::set_security_check`]: crate::Engine::set_security_check
pub type SecurityCheck = Box<dyn FnMut(&mut crate::Engine, Value) -> JsResult<()>>;

/// Every class one engine knows.
#[derive(Default)]
pub(crate) struct Classes {
    /// The records, by index. The first is a placeholder, index zero is [`HostClass::NONE`].
    records: Vec<ClassRecord>,
    /// Whether any class has a death the host has not been told of.
    pub(crate) owed: bool,
    /// How many classes have one, so `owed` needs no walk over every class.
    owing: usize,
    /// What tells the host, when it asked to be told rather than to ask.
    pub(crate) on_death: Option<OnHostDeath>,
    /// What is asked of a receiver the brand check refused, where the host gave one.
    pub(crate) security_check: Option<SecurityCheck>,
    /// Every class's ancestors by depth in a flat table, for compiled brand checks.
    ///
    /// [`rockjumper_jit::layout::HOST_DISPLAY_DEPTH`] words a class
    /// ([`rockjumper_jit::abi::World::host_displays`]).
    pub(crate) displays: Vec<u32>,
    /// The classes that cross a clone, by name, for the reading side ([`ClassSpec::clone`]).
    cloned: rustc_hash::FxHashMap<Box<str>, HostClass>,
    /// Pristine wrappers changed since the host last took them (`crate::host::pristine`), held.
    pub(crate) preserved: Vec<ObjectId>,
    /// What a compile reads of the classes, shared with each graph request ([`ClassFacts`]).
    pub(crate) facts: std::sync::Arc<ClassFacts>,
    /// The mark whose ordinary holders cross a clone as the host says ([`Engine::set_clone_mark`]).
    ///
    /// [`Engine::set_clone_mark`]: crate::Engine::set_clone_mark
    pub(crate) clone_mark: Option<CloneMarkRecord>,
    /// The host's words for a transfer list entry that cannot move, the engine's where none
    /// ([`Engine::set_untransferable_wording`]).
    ///
    /// [`Engine::set_untransferable_wording`]: crate::Engine::set_untransferable_wording
    pub(crate) untransferable: Option<Box<str>>,
    /// The host's words for an entry a transfer list names twice, `%` its kind, the engine's where
    /// none ([`Engine::set_duplicate_transfer_wording`]).
    ///
    /// [`Engine::set_duplicate_transfer_wording`]: crate::Engine::set_duplicate_transfer_wording
    pub(crate) duplicate_transfer: Option<Box<str>>,
    /// The host's words for a host object whose class has no clone hook, the engine's where none
    /// ([`Engine::set_unclonable_host_wording`]).
    ///
    /// [`Engine::set_unclonable_host_wording`]: crate::Engine::set_unclonable_host_wording
    pub(crate) unclonable_host: Option<Box<str>>,
    /// Whether messages name the global as an `Object`, node's, and not as d8's of class
    /// `global` ([`Engine::name_global_as_object`]).
    ///
    /// [`Engine::name_global_as_object`]: crate::Engine::name_global_as_object
    pub(crate) global_as_object: bool,
}

/// A clone mark as the engine keeps it ([`Engine::set_clone_mark`]).
///
/// [`Engine::set_clone_mark`]: crate::Engine::set_clone_mark
pub(crate) struct CloneMarkRecord {
    /// The private symbol an object holds as its own to be marked.
    pub(crate) symbol: SymbolId,
    /// What a marked object is written as, in place of a class's name.
    pub(crate) name: Box<str>,
    /// How a marked object is written and made again.
    pub(crate) hook: Rc<dyn crate::host::CloneMark>,
}

/// What a compile reads of the classes, depths and own fields' names, shared with requests.
///
/// So a build on the builder's thread may read them (`jit::view::HostClasses`).
#[derive(Clone, Debug, Default)]
pub(crate) struct ClassFacts(Vec<ClassFact>);

#[derive(Clone, Debug)]
struct ClassFact {
    class: HostClass,
    depth: usize,
    own_fields: Box<[SymbolId]>,
}

impl ClassFacts {
    /// # Panics
    /// If the class is not one of this engine's, as [`Classes::get`].
    fn of(&self, class: HostClass) -> &ClassFact {
        match self.0.get(class.index()) {
            Some(fact) if class.index() != 0 && fact.class == class => fact,
            _ => panic!("{class:?} is not a class of this engine"),
        }
    }

    /// How deep a class is, zero for one that extends nothing.
    pub(crate) fn depth(&self, class: HostClass) -> usize {
        self.of(class).depth
    }

    /// The private name of one of `class`'s own fields by its [`ClassSpec::fields`] index.
    ///
    /// `None` past them.
    pub(crate) fn field_key(&self, class: HostClass, field: usize) -> Option<PropertyKey> {
        self.of(class)
            .own_fields
            .get(field)
            .copied()
            .map(PropertyKey::Private)
    }
}

impl std::fmt::Debug for Classes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Classes")
            .field("classes", &self.records.len().saturating_sub(1))
            .field("owed", &self.owed)
            .finish_non_exhaustive()
    }
}

impl Classes {
    /// The record of a class this engine registered, to be written.
    pub(crate) fn record_mut(&mut self, class: HostClass) -> Option<&mut ClassRecord> {
        self.records.get_mut(class.index())
    }

    /// The record of a class this engine registered.
    ///
    /// # Panics
    /// If the class is not one of this engine's, a class from another engine is a host bug, and
    /// answering it out of the wrong table would hand out another class's facts.
    #[inline]
    pub(crate) fn get(&self, class: HostClass) -> &ClassRecord {
        match self.records.get(class.index()) {
            Some(record) if class.index() != 0 && record.display.last() == Some(&class) => record,
            _ => panic!("{class:?} is not a class of this engine"),
        }
    }

    /// The slot of one of `class`'s own fields in an instance whose fields come first.
    ///
    /// After its ancestors' ([`Object::HOST_FIELDS_FIRST`]).
    ///
    /// [`Object::HOST_FIELDS_FIRST`]: crate::heap::object::Object::HOST_FIELDS_FIRST
    pub(crate) fn field_slot(&self, class: HostClass, field: usize) -> Option<u32> {
        let record = self.get(class);
        (field < record.own_fields)
            .then(|| (record.fields.len() - record.own_fields + field) as u32)
    }

    /// The private name of one of `class`'s own fields by its [`ClassSpec::fields`] index.
    pub(crate) fn field_key(&self, class: HostClass, field: usize) -> Option<PropertyKey> {
        self.facts.field_key(class, field)
    }

    /// How an instance of `class` crosses a clone, by its own class's hook.
    pub(crate) fn clone_hook(&self, class: HostClass) -> Option<Rc<dyn crate::host::HostClone>> {
        self.get(class).clone.clone()
    }

    /// The class of this engine that reads what was written as `name`.
    pub(crate) fn cloned_class(&self, name: &str) -> Option<HostClass> {
        self.cloned.get(name).copied()
    }

    /// How deep a class is, zero for one that extends nothing.
    pub(crate) fn depth(&self, class: HostClass) -> usize {
        self.facts.depth(class)
    }

    /// Whether `class` is `ancestor` or extends it, `ancestor`'s depth known, by one table load.
    ///
    /// What a spec's host function asks on every call. A class deeper than the table asks the
    /// records, as [`Classes::extends`] does.
    #[inline(always)]
    pub(crate) fn extends_at(&self, class: HostClass, ancestor: HostClass, depth: u32) -> bool {
        const DEPTH: usize = rockjumper_jit::layout::HOST_DISPLAY_DEPTH as usize;
        if (depth as usize) < DEPTH {
            return self.displays.get(class.index() * DEPTH + depth as usize) == Some(&ancestor.0);
        }
        self.extends_deep(class, ancestor)
    }

    /// [`Classes::extends`] for a class deeper than the flat table keeps, out of line.
    #[cold]
    #[inline(never)]
    fn extends_deep(&self, class: HostClass, ancestor: HostClass) -> bool {
        self.extends(class, ancestor)
    }

    /// Whether `class` is `ancestor` or extends it.
    #[inline]
    pub(crate) fn extends(&self, class: HostClass, ancestor: HostClass) -> bool {
        if class == ancestor {
            return true;
        }
        if class.is_none() || ancestor.is_none() {
            return false;
        }
        let depth = self.get(ancestor).display.len() - 1;
        self.get(class).display.get(depth) == Some(&ancestor)
    }

    /// Queues the death of an instance, called by the sweep, which may not do more.
    pub(crate) fn note_death(&mut self, class: HostClass, word: u64) {
        if let Some(record) = self.records.get_mut(class.index()) {
            if record.dead.is_empty() {
                self.owing = self.owing.saturating_add(1);
            }
            record.dead.push(word);
            self.owed = true;
        }
    }

    /// Keeps every field's private name alive before any instance's layout names it.
    pub(crate) fn trace(&self, tracer: &mut crate::engine::Tracer) {
        for record in &self.records {
            for &symbol in &record.fields {
                tracer.symbol(symbol);
            }
        }
        for &object in &self.preserved {
            tracer.value(Value::object(object.raw()));
        }
        if let Some(mark) = &self.clone_mark {
            tracer.symbol(mark.symbol);
        }
    }

    /// Forgets the birth layouts a major collection freed.
    pub(crate) fn forget_dead_layouts(
        &mut self,
        marked: impl Fn(crate::heap::shape::ShapeId) -> bool,
    ) {
        for record in &mut self.records {
            record.layouts.retain(|&(_, shape)| marked(shape));
            record.pristine.retain(|&(_, shape)| marked(shape));
        }
    }

    /// Takes every queued death, class by class.
    fn take_owed(&mut self) -> Vec<(HostClass, Vec<u64>)> {
        self.owed = false;
        self.owing = 0;
        self.records
            .iter_mut()
            .filter(|record| !record.dead.is_empty())
            .map(|record| {
                (
                    *record.display.last().expect("a record names itself"),
                    std::mem::take(&mut record.dead),
                )
            })
            .collect()
    }
}

/// Why a host object could not be made or read.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClassError {
    kind: ClassErrorKind,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum ClassErrorKind {
    NotAnInstance,
    NoSuchField,
}

impl ClassError {
    /// The object is not an instance of the class asked about.
    pub(crate) const NOT_AN_INSTANCE: Self = Self {
        kind: ClassErrorKind::NotAnInstance,
    };
    /// The class has no field with that index.
    pub(crate) const NO_SUCH_FIELD: Self = Self {
        kind: ClassErrorKind::NoSuchField,
    };

    /// Whether the object is not an instance of the class asked about.
    #[must_use]
    pub fn is_not_an_instance(self) -> bool {
        self.kind == ClassErrorKind::NotAnInstance
    }

    /// Whether the class has no field with that index.
    #[must_use]
    pub fn is_no_such_field(self) -> bool {
        self.kind == ClassErrorKind::NoSuchField
    }
}

impl std::fmt::Display for ClassError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.kind {
            ClassErrorKind::NotAnInstance => "the object is not an instance of the class",
            ClassErrorKind::NoSuchField => "the class has no field with that index",
        })
    }
}

impl std::error::Error for ClassError {}

/// Host classes and their objects.
impl crate::Engine {
    /// Registers a class of host objects and answers the [`HostClass`] that names it.
    ///
    /// # Panics
    /// If the parent is not a class of this engine, or more classes are registered than an index
    /// holds (sixteen million).
    pub fn register_host_class(&mut self, spec: ClassSpec<'_>) -> HostClass {
        self.register_class_with(spec, 0)
    }

    fn register_class_with(&mut self, spec: ClassSpec<'_>, extra: u32) -> HostClass {
        if self.host_classes.records.is_empty() {
            self.host_classes.records.push(ClassRecord {
                name: "".into(),
                display: Box::new([HostClass::NONE]),
                fields: Box::new([]),
                own_fields: 0,
                immutable_prototype: false,
                refuse_private_elements: false,
                exotic: None,
                names_by_layout: false,
                clone: None,
                dead: Vec::new(),
                layouts: Vec::new(),
                pristine: Vec::new(),
            });
            std::sync::Arc::make_mut(&mut self.host_classes.facts)
                .0
                .push(ClassFact {
                    class: HostClass::NONE,
                    depth: 0,
                    own_fields: Box::new([]),
                });
        }
        // Found by its name on the side that reads a message, so two cloned classes of one engine
        // may not share one.
        if spec.clone.is_some() {
            assert!(
                !self.host_classes.cloned.contains_key(spec.name),
                "a cloned class named {:?} is registered already: what reads a message finds a class by its name",
                spec.name
            );
        }
        let index = u32::try_from(self.host_classes.records.len()).expect("a class index fits");
        assert!(
            index <= HostClass::INDEX,
            "more host classes than an index holds"
        );
        let mut bits = index | extra;
        if spec.death_notices {
            bits |= HostClass::NOTIFY;
        }
        if spec.exotic.is_some() {
            bits |= HostClass::EXOTIC;
        }
        let class = HostClass(bits);
        let (mut display, mut fields) = match spec.parent {
            Some(parent) => {
                let record = self.host_classes.get(parent);
                (record.display.to_vec(), record.fields.to_vec())
            }
            None => (Vec::new(), Vec::new()),
        };
        display.push(class);
        for name in spec.fields {
            let description = self.string(name);
            let symbol = self.symbols.alloc(crate::heap::object::Symbol {
                description: Some(description),
                well_known: false,
                registered: false,
                private: true,
            });
            fields.push(symbol);
        }
        // The flat copy compiled code reads, as deep as it keeps them, the placeholder's row of
        // noughts first, and where it now is.
        let depth = rockjumper_jit::layout::HOST_DISPLAY_DEPTH as usize;
        let displays = &mut self.host_classes.displays;
        displays.resize((index as usize + 1) * depth, 0);
        for (at, ancestor) in display.iter().take(depth).enumerate() {
            displays[index as usize * depth + at] = ancestor.0;
        }
        self.jit.publish_host_displays(displays.as_ptr());
        let fact = ClassFact {
            class,
            depth: display.len() - 1,
            own_fields: fields[fields.len() - spec.fields.len()..].into(),
        };
        std::sync::Arc::make_mut(&mut self.host_classes.facts)
            .0
            .push(fact);
        self.host_classes.records.push(ClassRecord {
            name: spec.name.into(),
            display: display.into_boxed_slice(),
            own_fields: spec.fields.len(),
            fields: fields.into_boxed_slice(),
            immutable_prototype: spec.immutable_prototype,
            refuse_private_elements: spec.refuse_private_elements,
            names_by_layout: spec
                .exotic
                .as_ref()
                .is_some_and(|exotic| !exotic.answers_names()),
            exotic: spec.exotic,
            clone: spec.clone.clone(),
            dead: Vec::new(),
            layouts: Vec::new(),
            pristine: Vec::new(),
        });
        if spec.clone.is_some() {
            self.host_classes.cloned.insert(spec.name.into(), class);
        }
        class
    }

    /// What a class was registered as.
    #[must_use]
    pub fn host_class_name(&self, class: HostClass) -> &str {
        &self.host_classes.get(class).name
    }

    /// The class a class extends, if it extends one.
    #[must_use]
    pub fn host_class_parent(&self, class: HostClass) -> Option<HostClass> {
        let display = &self.host_classes.get(class).display;
        display.len().checked_sub(2).map(|at| display[at])
    }

    /// The unchecked half of [`Api::make_host_object`](crate::Api::make_host_object).
    pub(crate) fn make_host_object(
        &mut self,
        class: HostClass,
        prototype: ObjectId,
        word: u64,
    ) -> ObjectId {
        let data = if class.is_exotic() {
            ObjectData::HostExotic { class, word }
        } else {
            ObjectData::Ordinary { class, word }
        };
        let layout = self.host_layout(class, prototype, false);
        let object = self.alloc_object(layout, data);
        self.objects
            .get_mut(object)
            .set_pristine_bits(crate::heap::object::Object::HOST_FIELDS_FIRST, true);
        object
    }

    /// Puts private fields, methods and accessors on an object that takes no new properties, a
    /// frozen one among them, as V8 puts them.
    ///
    /// The proposal that non-extensible applies to private, which test262 holds and this engine
    /// follows otherwise, refuses them with a `TypeError`. For a host that must behave as one built
    /// on V8, such as Node.js. Every other check on a private element stays as it is.
    pub fn set_v8_private_elements(&mut self, on: bool) {
        self.v8_private_elements = on;
    }

    /// The unchecked half of [`Api::host_class_of`](crate::Api::host_class_of).
    #[inline]
    #[must_use]
    pub(crate) fn host_class_of(&self, object: ObjectId) -> Option<HostClass> {
        match *self.objects.get(object).data() {
            ObjectData::Ordinary { class, .. } | ObjectData::HostExotic { class, .. }
                if !class.is_none() =>
            {
                Some(class)
            }
            _ => None,
        }
    }

    /// The unchecked half of [`Api::is_host_instance`](crate::Api::is_host_instance).
    #[inline]
    #[must_use]
    pub(crate) fn is_host_instance(&self, object: ObjectId, class: HostClass) -> bool {
        self.host_class_of(object)
            .is_some_and(|own| self.host_classes.extends(own, class))
    }

    /// The unchecked half of [`Api::host_word`](crate::Api::host_word).
    #[inline]
    #[must_use]
    pub(crate) fn host_word(&self, object: ObjectId, class: HostClass) -> Option<u64> {
        match *self.objects.get(object).data() {
            ObjectData::Ordinary { class: own, word }
            | ObjectData::HostExotic { class: own, word }
                if !own.is_none() && self.host_classes.extends(own, class) =>
            {
                Some(word)
            }
            _ => None,
        }
    }

    /// The host's word in a value that is an instance of `class`.
    #[inline]
    #[must_use]
    pub fn host_word_of(&self, value: Value, class: HostClass) -> Option<u64> {
        self.door(value);
        if !value.is_object() {
            return None;
        }
        self.host_word(ObjectId::from_raw(value.as_handle()), class)
    }

    /// Replaces the host's word in an instance of `class`.
    ///
    /// # Errors
    /// [`ClassError`] for anything else.
    pub fn set_host_word(
        &mut self,
        object: ObjectId,
        class: HostClass,
        word: u64,
    ) -> Result<(), ClassError> {
        self.door_object(object);
        if !self.is_host_instance(object, class) {
            return Err(ClassError::NOT_AN_INSTANCE);
        }
        match self.objects.get_mut(object).data_mut() {
            ObjectData::Ordinary { word: slot, .. } | ObjectData::HostExotic { word: slot, .. } => {
                *slot = word;
            }
            _ => unreachable!("an instance is an ordinary or a host exotic object"),
        }
        Ok(())
    }

    /// The private name of one of `class`'s own fields by its [`ClassSpec::fields`] index.
    fn host_field_key(&self, class: HostClass, field: usize) -> Result<PropertyKey, ClassError> {
        self.host_classes
            .field_key(class, field)
            .ok_or(ClassError::NO_SUCH_FIELD)
    }

    /// The unchecked half of [`Api::host_field`](crate::Api::host_field).
    pub(crate) fn host_field(
        &self,
        object: ObjectId,
        class: HostClass,
        field: usize,
    ) -> Result<Value, ClassError> {
        if !self.is_host_instance(object, class) {
            return Err(ClassError::NOT_AN_INSTANCE);
        }
        let held = self.objects.get(object);
        if held.host_fields_first() {
            let slot = self
                .host_classes
                .field_slot(class, field)
                .ok_or(ClassError::NO_SUCH_FIELD)?;
            debug_assert_eq!(
                self.host_field_key(class, field)
                    .ok()
                    .and_then(|key| self.shapes.lookup(held.shape, key))
                    .map(|at| at.slot),
                Some(slot),
                "a host field is not where its index says"
            );
            return Ok(held.slot(slot));
        }
        let key = self.host_field_key(class, field)?;
        let shape = held.shape;
        let location = self
            .shapes
            .lookup(shape, key)
            .ok_or(ClassError::NO_SUCH_FIELD)?;
        Ok(self.objects.get(object).slots()[location.slot as usize])
    }

    /// The unchecked half of [`Api::set_host_field`](crate::Api::set_host_field).
    pub(crate) fn set_host_field(
        &mut self,
        object: ObjectId,
        class: HostClass,
        field: usize,
        value: Value,
    ) -> Result<(), ClassError> {
        if !self.is_host_instance(object, class) {
            return Err(ClassError::NOT_AN_INSTANCE);
        }
        self.unpristine_identity(object);
        // Fields first, a field is written at its index (`host_layout`), `set_slot` firing its
        // watches.
        if self.objects.get(object).host_fields_first() {
            let slot = self
                .host_classes
                .field_slot(class, field)
                .ok_or(ClassError::NO_SUCH_FIELD)?;
            self.objects.get_mut(object).set_slot(slot, value);
            return Ok(());
        }
        let key = self.host_field_key(class, field)?;
        // Through the layout, not `[[Set]]`, `write_field` keeping the representation and barrier.
        let shape = self.objects.get(object).shape;
        let location = self
            .shapes
            .lookup(shape, key)
            .ok_or(ClassError::NO_SUCH_FIELD)?;
        self.write_field(object, key, location.slot, value);
        Ok(())
    }

    /// Keeps a word for the host with the engine.
    ///
    /// Its per-agent state as an address, one load away from any host function, sparing a
    /// thread-local lookup per call.
    pub fn set_host_data(&mut self, data: *mut ()) {
        self.host_closures.set_data(data);
    }

    /// The word [`Engine::set_host_data`] was last given, null before it was given one.
    ///
    /// [`Engine::set_host_data`]: crate::Engine::set_host_data
    #[must_use]
    #[inline]
    pub fn host_data(&self) -> *mut () {
        self.host_closures.data()
    }

    /// The words of `class`'s instances that died since the host was last told, taken.
    pub fn take_host_deaths(&mut self, class: HostClass) -> Vec<u64> {
        let index = class.index();
        let taken = self
            .host_classes
            .records
            .get_mut(index)
            .map_or_else(Vec::new, |record| std::mem::take(&mut record.dead));
        if !taken.is_empty() {
            self.host_classes.owing = self.host_classes.owing.saturating_sub(1);
        }
        self.host_classes.owed = self.host_classes.owing > 0;
        taken
    }

    /// Whether any class has a death the host has not been told of.
    #[must_use]
    pub fn host_deaths_owed(&self) -> bool {
        self.host_classes.owed
    }

    /// Asks to be told of deaths at every microtask checkpoint rather than asking.
    pub fn set_on_host_death(&mut self, hook: OnHostDeath) {
        self.host_classes.on_death = Some(hook);
    }

    /// Asks the host about a refused receiver before "Illegal invocation", in Web IDL's order.
    ///
    /// HTML's security check first, so another origin's window throws the host's `SecurityError`.
    /// Only spec functions with a receiver class ask. `Err` with what to throw.
    pub fn set_security_check(&mut self, check: SecurityCheck) {
        self.host_classes.security_check = Some(check);
    }

    /// Tells the host of the deaths queued since it was last told, at the checkpoint.
    ///
    /// The hook is taken out meanwhile, so collections it causes wait for the next checkpoint.
    pub(crate) fn tell_host_deaths(&mut self) {
        if !self.host_classes.owed {
            return;
        }
        let Some(mut hook) = self.host_classes.on_death.take() else {
            return;
        };
        for (class, words) in self.host_classes.take_owed() {
            self.in_host(|engine| hook(engine, class, words));
        }
        if self.host_classes.on_death.is_none() {
            self.host_classes.on_death = Some(hook);
        }
    }

    /// A constructor whose body is a Rust closure, linked to `prototype` both ways.
    ///
    /// The closure makes the instance with [`Api::prototype_for_new_target`]'s prototype,
    /// so subclasses work. Without `new`, [`Engine::new_target`] is `undefined`.
    ///
    /// [`Api::prototype_for_new_target`]: crate::Api::prototype_for_new_target
    /// [`Engine::new_target`]: crate::Engine::new_target
    pub fn make_host_constructor<F>(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        call: F,
    ) -> ObjectId
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        self.host_constructor(name, arity, prototype, call, true, false)
    }

    /// [`Engine::make_host_constructor`] whose `prototype` a program may assign.
    ///
    /// For a host that mirrors function templates, which leave the property writable where Web IDL
    /// interfaces make it read-only. `link` says whether the prototype's `constructor` is defined.
    ///
    /// [`Engine::make_host_constructor`]: crate::Engine::make_host_constructor
    pub fn make_host_constructor_assignable<F>(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        link: bool,
        call: F,
    ) -> ObjectId
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        self.host_constructor(name, arity, prototype, call, link, true)
    }

    /// [`Engine::make_host_constructor`] leaving the prototype's `constructor` to the caller.
    ///
    /// Web IDL defines `constructor` last, after the members.
    ///
    /// [`Engine::make_host_constructor`]: crate::Engine::make_host_constructor
    pub fn make_host_constructor_unlinked<F>(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        call: F,
    ) -> ObjectId
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        self.host_constructor(name, arity, prototype, call, false, false)
    }

    fn host_constructor<F>(
        &mut self,
        name: &str,
        arity: u32,
        prototype: ObjectId,
        call: F,
        link: bool,
        assignable: bool,
    ) -> ObjectId
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        self.door_object_or_none(prototype);
        let held = self.root_object(prototype);
        let constructor = self.make_host_function(name, arity, call);
        if let ObjectData::Function { state, .. } = *self.objects.get(constructor).data() {
            let function = self.functions.get_mut(state);
            function.constructor = crate::function::ConstructorKind::SelfBuilding;
            if let crate::function::FunctionKind::Native { construct, .. } = &mut function.kind {
                *construct = Some(crate::host::native::trampoline);
            }
        }
        let guard = self.root_object(constructor);
        let prototype_key = self.key("prototype");
        self.define_known(
            constructor,
            prototype_key,
            Property::data(
                Value::object(prototype.raw()),
                if assignable {
                    Attributes::WRITABLE
                } else {
                    Attributes::NONE
                },
            ),
        );
        if link {
            let constructor_key = self.key("constructor");
            self.define_known(
                prototype,
                constructor_key,
                Property::data(Value::object(constructor.raw()), Attributes::BUILTIN),
            );
        }
        self.unroot(guard);
        self.unroot(held);
        constructor
    }

    /// `new.target` of the host function running now, or `undefined` for a plain call.
    #[inline]
    #[must_use]
    pub fn new_target(&self) -> Value {
        self.native_new_target
    }

    /// The unchecked half of [`Api::prototype_for_new_target`].
    ///
    /// [`Api::prototype_for_new_target`]: crate::Api::prototype_for_new_target
    pub(crate) fn prototype_for_new_target(&mut self, fallback: ObjectId) -> JsResult<ObjectId> {
        self.prototype_from_new_target(fallback)
    }
}
