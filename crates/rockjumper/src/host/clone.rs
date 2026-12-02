// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Copying a value out of one heap and into another, structured clone.
//!
//! `structuredClone` and messages to another engine serialize into a [`Graph`], which holds no
//! engine handles, so it moves between threads and keeps identity and cycles. Functions, symbols,
//! weak collections, promises, proxies and host objects without a [`HostClone`] are refused, and a
//! failing transfer detaches nothing.

use crate::JsResult;
use crate::heap::object::{ObjectData, ObjectId, PropertyKey, kind};
use crate::heap::ordered::TableKind;
use crate::heap::table::{ElementKind, Internal};
use crate::value::Value;

/// What a host object is written as ([`HostClone::serialize`]).
///
/// The host's own bytes, and values cloned with the message, each written as any value is, so
/// identity within the message holds.
#[derive(Default, Debug)]
pub struct HostData {
    /// The host's own bytes, which the engine never reads.
    pub bytes: Vec<u8>,
    /// Values cloned with the message, handed back rebuilt to [`HostClone::deserialize`] in order.
    pub values: Vec<Value>,
}

/// How instances of a host class cross a structured clone.
///
/// HTML's `[Serializable]` and `[Transferable]`, set on [`ClassSpec::clone`]. A panic
/// in a method ends the running program, not the process.
///
/// [`ClassSpec::clone`]: crate::host::ClassSpec::clone
pub trait HostClone {
    /// `[Serializable]`'s serialization steps, `Ok(None)` for a class only transferable.
    ///
    /// `Err` refuses this instance, saying why.
    ///
    /// # Errors
    /// Why the instance cannot be cloned, which is the `DataCloneError`'s message.
    fn serialize(
        &self,
        engine: &mut crate::Engine,
        object: ObjectId,
        word: u64,
    ) -> Result<Option<HostData>, String> {
        let _ = (engine, object, word);
        Ok(None)
    }

    /// `[Transferable]`, whether an instance may be transferred, asked before anything is written.
    ///
    /// `Err` for one already detached. The default refuses, for a class only serializable.
    ///
    /// # Errors
    /// Why it cannot be transferred.
    fn can_transfer(
        &self,
        engine: &crate::Engine,
        object: ObjectId,
        word: u64,
    ) -> Result<(), String> {
        let _ = (engine, object, word);
        Err(String::from("this object cannot be transferred"))
    }

    /// `[Transferable]`'s transfer steps, run once the message is written, detaching the instance.
    ///
    /// Answers what the reading side is handed. Asked only where [`HostClone::can_transfer`]
    /// agreed.
    fn transfer(&self, engine: &mut crate::Engine, object: ObjectId, word: u64) -> Vec<u8> {
        let _ = (engine, object, word);
        Vec::new()
    }

    /// The deserialization or transfer-receiving steps, making an instance in `engine`.
    ///
    /// From the bytes [`HostClone::serialize`] or [`HostClone::transfer`] wrote, with
    /// [`HostData::values`] rebuilt in order. `engine` may be another engine on another thread.
    ///
    /// # Errors
    /// Whatever making the instance throws.
    fn deserialize(
        &self,
        engine: &mut crate::Engine,
        bytes: &[u8],
        values: &[Value],
        transferred: bool,
    ) -> JsResult<Value>;
}

/// How an ordinary object the host marked crosses a structured clone ([`Engine::set_clone_mark`]).
///
/// What node does for its JavaScript classes, `DOMException` or `KeyObject`, which are no host
/// classes, so their state is what a program can reach and the host writes it in JavaScript. A
/// panic in a method ends the running program, not the process.
///
/// [`Engine::set_clone_mark`]: crate::Engine::set_clone_mark
pub trait CloneMark {
    /// What a marked object is written as.
    ///
    /// # Errors
    /// Whatever the host throws, which ends the clone, a `DataCloneError` for a refused object.
    fn serialize(&self, engine: &mut crate::Engine, object: ObjectId) -> JsResult<HostData>;

    /// The object made again from what [`CloneMark::serialize`] wrote, its values rebuilt in order.
    ///
    /// `engine` may be another engine on another thread.
    ///
    /// # Errors
    /// Whatever making the object throws.
    fn deserialize(
        &self,
        engine: &mut crate::Engine,
        bytes: &[u8],
        values: &[Value],
    ) -> JsResult<Value>;
}

/// A property name, as a graph holds it.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum Key {
    /// An array index, or a property whose name is one.
    Index(u32),
    /// Anything else, as WTF-8, which is what an ECMAScript string is, surrogates and all.
    Name(Vec<u8>),
}

/// One node of a serialized graph.
///
/// Every reference to another value is a `u32` index into [`Graph::nodes`], never a handle, which
/// is what lets a graph outlive the engine it came from and travel to another thread.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Node {
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number.
    Number(f64),
    /// A string, as WTF-8.
    String(Vec<u8>),
    /// A `BigInt` as its exact decimal text, which both engines agree about.
    BigInt(String),
    /// A wrapper object, `new Number(1)` and its four siblings, holding the primitive's node.
    Boxed(u32),
    /// A `Date`, as milliseconds since the epoch.
    Date(f64),
    /// A `RegExp`, the text between the slashes, and the letters after them.
    RegExp {
        /// The pattern.
        source: Vec<u8>,
        /// The flags, in the order the specification fixes.
        flags: String,
    },
    /// An `Error`, which of the native kinds, and what it said.
    Error {
        /// `"TypeError"`, `"RangeError"`, `"Error"`, whatever its `name` was.
        name: String,
        /// Its own `message`, where it has one, `new Error()` having none.
        message: Option<String>,
        /// Its `stack`, where that is a string, so a crossed error can still be found.
        stack: Option<String>,
        /// Its `cause`, where it had one.
        cause: Option<u32>,
    },
    /// An array, how long it is, and the entries it actually has.
    ///
    /// The entries and not a dense run, because an array with holes has to clone to an array with
    /// the same holes, `[,1]` is not `[undefined,1]`, and `0 in a` can tell.
    Array {
        /// What `length` says.
        length: u32,
        /// Each index that exists, and what is at it.
        entries: Vec<(Key, u32)>,
        /// How its elements were kept, which only a byte format reads.
        layout: ArrayLayout,
    },
    /// A plain object, its own enumerable properties, in order.
    Object(Vec<(Key, u32)>),
    /// A `Map`, its entries, in insertion order.
    Map(Vec<(u32, u32)>),
    /// A `Set`, its members, in insertion order.
    Set(Vec<u32>),
    /// An `ArrayBuffer`'s bytes, its maximum where resizable, and whether immutable.
    ArrayBuffer {
        /// The bytes.
        bytes: Vec<u8>,
        /// The most it may grow to, for a resizable buffer.
        max: Option<usize>,
        /// Whether its bytes can never change.
        immutable: bool,
    },
    /// A `SharedArrayBuffer`, not copied, both sides seeing the same memory.
    SharedArrayBuffer(crate::heap::shared::SharedBuffer),
    /// A `WebAssembly.Module` as its bytes, compiled again on the other side.
    WasmModule(WasmModuleBytes),
    /// A shared `WebAssembly.Memory`, not copied, both sides seeing and growing it.
    WasmMemory {
        /// The memory and its type.
        memory: WasmSharedMemory,
        /// The node of its `buffer`, so the same buffer elsewhere stays the memory's.
        buffer: u32,
    },
    /// A host object of a class that crosses a clone ([`HostClone`]), by class name.
    ///
    /// The host's bytes, and the nodes of its values, or where `transferred` what the host handed
    /// over.
    Host {
        /// The class's name.
        class: String,
        /// The host's own bytes.
        bytes: Vec<u8>,
        /// The nodes of the values written with it.
        values: Vec<u32>,
        /// Whether it was transferred rather than serialized.
        transferred: bool,
    },
    /// A typed array or `DataView`, which buffer, and the window onto it.
    View {
        /// The node of its buffer.
        buffer: u32,
        /// Where the window starts, in bytes.
        offset: usize,
        /// How many elements, or `None` for one that tracks the buffer's length.
        length: Option<usize>,
        /// What the bytes mean. [`ElementKind::Raw`] is a `DataView`.
        kind: ElementKind,
    },
}

/// How an array kept its elements, which the serializer looks at.
///
/// A packed array is written in order.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum ArrayLayout {
    /// With holes, or in a dictionary, written as the entries that exist.
    Sparse,
    /// Packed, in elements of any kind but a double's.
    Packed,
    /// Packed in a run of doubles, each written as a double.
    PackedDoubles,
}

/// A `WebAssembly.Module` on its way to another agent, its bytes and compile options.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WasmModuleBytes {
    /// The module's bytes, shared with the module itself rather than copied.
    pub bytes: std::sync::Arc<[u8]>,
    /// Whether it was compiled with `builtins: ["js-string"]`.
    pub(crate) js_string: bool,
    /// The `importedStringConstants` it was compiled with.
    pub(crate) imported_strings: Option<String>,
}

/// A shared `WebAssembly.Memory` on its way to another agent, with its declared type.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct WasmSharedMemory {
    /// The memory itself, which both agents hold.
    pub bytes: crate::heap::shared::SharedBytes,
    /// The declared minimum, in pages.
    pub minimum: u64,
    /// The declared maximum in pages, which a shared memory always has.
    pub maximum: Option<u64>,
    /// Whether it is addressed with sixty-four bits.
    pub wide: bool,
}

/// A value, taken apart into nodes that hold no handles.
#[derive(Clone, Debug)]
pub struct Graph {
    /// Every node. Index zero is not special. [`Self::root`] says where to start.
    nodes: Vec<Node>,
    /// Which node the value itself is.
    root: u32,
    /// The host objects the transfer list named, in order, by node.
    transfers: Vec<u32>,
}

impl Graph {
    /// The nodes, for a host writing its own byte format.
    #[must_use]
    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    /// Which node the value is.
    #[must_use]
    pub fn root(&self) -> u32 {
        self.root
    }

    /// Builds one from nodes a host decoded itself.
    ///
    /// The inverse of [`Self::nodes`], so that a byte format written by a host can be turned back
    /// into something [`Engine::deserialize`] understands.
    ///
    /// [`Engine::deserialize`]: crate::Engine::deserialize
    #[must_use]
    pub fn from_nodes(nodes: Vec<Node>, root: u32) -> Self {
        Self {
            nodes,
            root,
            transfers: Vec::new(),
        }
    }

    /// [`Self::from_nodes`] with the transferred host objects' nodes, in transfer-list order.
    #[must_use]
    pub fn from_parts(nodes: Vec<Node>, root: u32, transfers: Vec<u32>) -> Self {
        Self {
            nodes,
            root,
            transfers,
        }
    }

    /// The transferred host objects' nodes, in transfer-list order.
    #[must_use]
    pub fn transfers(&self) -> &[u32] {
        &self.transfers
    }

    /// How many nodes it holds, a fair measure of the message's size.
    #[must_use]
    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Whether it holds none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// The bytes it holds, its nodes and what they own, for a host bounding the messages it keeps
    /// unread.
    ///
    /// Shared memory and a module's bytes are the writer's as much as the graph's, and left out.
    #[must_use]
    pub fn memory(&self) -> usize {
        let named = |entries: &Vec<(Key, u32)>| {
            entries.capacity() * size_of::<(Key, u32)>()
                + entries
                    .iter()
                    .map(|(key, _)| match key {
                        Key::Name(name) => name.capacity(),
                        Key::Index(_) => 0,
                    })
                    .sum::<usize>()
        };
        let owned: usize = self
            .nodes
            .iter()
            .map(|node| match node {
                Node::String(text) => text.capacity(),
                Node::BigInt(digits) => digits.capacity(),
                Node::RegExp { source, .. } => source.capacity(),
                Node::Error {
                    name,
                    message,
                    stack,
                    ..
                } => {
                    name.capacity()
                        + message.as_ref().map_or(0, String::capacity)
                        + stack.as_ref().map_or(0, String::capacity)
                }
                Node::Array { entries, .. } | Node::Object(entries) => named(entries),
                Node::Map(pairs) => pairs.capacity() * size_of::<(u32, u32)>(),
                Node::Set(items) => items.capacity() * size_of::<u32>(),
                Node::ArrayBuffer { bytes, .. } => bytes.capacity(),
                Node::Host {
                    class,
                    bytes,
                    values,
                    ..
                } => class.capacity() + bytes.capacity() + values.capacity() * size_of::<u32>(),
                _ => 0,
            })
            .sum();
        self.nodes.capacity() * size_of::<Node>()
            + self.transfers.capacity() * size_of::<u32>()
            + owned
    }
}

/// Which of the seven kinds of object this is, copied out of the borrow.
enum Shape {
    /// Not cloneable.
    Function,
    /// A `Date`, and its time value.
    Date(f64),
    /// A wrapper, and the primitive it holds.
    Boxed(Value),
    /// An error.
    Error,
    /// An array, and its length.
    Array(u32),
    /// Something with state in the side table, and which slot.
    Internal(u32),
    /// A proxy, which no clone can carry.
    Proxy,
    /// A regular expression, and its compiled pattern.
    RegExp(u32),
    /// A collection, and what kind.
    Collection(TableKind),
    /// A promise, which no clone can carry.
    Promise,
    /// A host object, the host's class and word mean nothing in another heap.
    Host,
    /// An arguments object, refused as exotic.
    Arguments,
    /// The global object, whose state is the realm's and not the program's.
    Global,
    /// A generator or an iterator over a collection, state only the engine can read.
    Opaque,
    /// An ordinary object, or one that clones as though it were.
    Plain,
}

/// What a read has made so far, by node.
struct Built {
    /// Each node's value, [`Value::EMPTY`] until it is made.
    values: Vec<Value>,
    /// Each buffer node's bytes, moved out before the read into the buffer it becomes.
    bytes: Vec<Option<Vec<u8>>>,
    /// Each host node whose values are being read, in case one names it again.
    building: Vec<bool>,
    /// The keys read so far by their bytes, so rows that share names make each once.
    keys: rustc_hash::FxHashMap<Box<[u8]>, PropertyKey>,
}

/// What is being built, while it is being built.
struct Writer {
    /// The nodes so far.
    nodes: Vec<Node>,
    /// Which node each object already has, so that identity is kept and cycles terminate.
    seen: rustc_hash::FxHashMap<u32, u32>,
    /// The buffers the caller asked to transfer rather than copy.
    transfer: Vec<ObjectId>,
    /// The host objects to transfer, and each one's node once reached.
    hosts: Vec<(ObjectId, Option<u32>)>,
    /// Whether this is bound for the wire format ([`wire`]), refusing as it does.
    ///
    /// [`wire`]: super::wire
    v8: bool,
    /// Whether a refusal uses the wire format's wording, which writing its bytes always does.
    v8_wording: bool,
    /// Each name written as a key so far, as WTF-8, so rows that share names convert each once.
    names: rustc_hash::FxHashMap<u32, Vec<u8>>,
    /// The node of each string and `BigInt` written so far, by handle.
    ///
    /// So a value named many times is one node.
    primitives: rustc_hash::FxHashMap<u64, u32>,
    /// The engine's count of collections when [`Writer::names`] and [`Writer::primitives`] were
    /// last good, since a collection may give a handle to another value.
    collections: u64,
    /// The bytes of text the graph holds so far, its strings, `BigInt`s and names.
    text: usize,
}

/// What a host makes of a refused clone.
///
/// HTML's `DOMException` named `DataCloneError`, from the message the engine would have thrown.
pub type CloneRefusal = Box<dyn Fn(&mut crate::Engine, &str) -> Value>;

/// The hook as the engine keeps it, shared, called with the engine lent to it.
pub(crate) type HeldCloneRefusal = std::rc::Rc<dyn Fn(&mut crate::Engine, &str) -> Value>;

/// Structured clone.
impl crate::Engine {
    /// Sets the hook that makes what a refused clone throws, in place of a `TypeError`.
    pub fn set_clone_refusal(&mut self, hook: CloneRefusal) {
        self.clone_refusal = Some(std::rc::Rc::from(hook));
    }

    /// Puts back the engine's own errors for refused clones.
    pub fn clear_clone_refusal(&mut self) {
        self.clone_refusal = None;
    }

    /// Has an ordinary object or an error that holds `mark` as its own cross a structured clone as
    /// `hook` says, written as a host object named `name`, as node clones its JavaScript classes.
    ///
    /// The reading engine needs the same `name` and a hook of its own. The wire format is written
    /// as V8's serializer writes it for node's `v8` module, with no regard for the mark.
    ///
    /// # Panics
    /// If `mark` is not a private symbol, which a program could forge or find, or if `name` is a
    /// host class's that crosses a clone.
    pub fn set_clone_mark(
        &mut self,
        mark: crate::heap::object::SymbolId,
        name: &str,
        hook: std::rc::Rc<dyn CloneMark>,
    ) {
        self.door_symbol(mark);
        assert!(
            self.symbols.get(mark).private,
            "a clone mark is a private symbol"
        );
        assert!(
            self.host_classes.cloned_class(name).is_none(),
            "a clone mark is named apart from every class that crosses a clone"
        );
        self.host_classes.clone_mark = Some(crate::host::class::CloneMarkRecord {
            symbol: mark,
            name: name.into(),
            hook,
        });
    }

    /// Words the refusal of a transfer list entry that cannot move, in place of the engine's
    /// `Transfer array elements must be an ArrayBuffer`, as node says `Found invalid value in
    /// transferList.`, no part of V8, which leaves the transfer list to its embedder.
    pub fn set_untransferable_wording(&mut self, text: &str) {
        self.host_classes.untransferable = Some(text.into());
    }

    /// Words the refusal of an entry a transfer list names twice, `%` standing for its kind, an
    /// `ArrayBuffer` or a host class's name, as node says `Transfer list contains duplicate %`.
    pub fn set_duplicate_transfer_wording(&mut self, template: &str) {
        self.host_classes.duplicate_transfer = Some(template.into());
    }

    /// Words the refusal of a host object whose class has no clone hook, in place of the wire
    /// format's `#<Name> could not be cloned.`, as node says `Cannot clone object of unsupported
    /// type.` of every object of its own that has no transfer mode.
    pub fn set_unclonable_host_wording(&mut self, text: &str) {
        self.host_classes.unclonable_host = Some(text.into());
    }

    /// The refusal of an entry of `kind` a transfer list names twice, in the host's words if it
    /// gave them, else in `otherwise`.
    fn duplicate_transfer(&self, kind: &str, otherwise: String) -> String {
        match &self.host_classes.duplicate_transfer {
            Some(template) => template.replace('%', kind),
            None => otherwise,
        }
    }

    /// Clones a marked object as any other again ([`Self::set_clone_mark`]).
    pub fn clear_clone_mark(&mut self) {
        self.host_classes.clone_mark = None;
    }

    /// The hook and name of a marked object about to be written, an ordinary object or an error
    /// that holds the mark as its own.
    ///
    /// Read off its layout alone, which a private symbol never leaves, since every object of every
    /// clone is asked.
    fn marked(&self, object: ObjectId) -> Option<(std::rc::Rc<dyn CloneMark>, String)> {
        let mark = self.host_classes.clone_mark.as_ref()?;
        let held = self.objects.get(object);
        let ordinary = match *held.data() {
            ObjectData::Ordinary { class, .. } => class.is_none() && object != self.global_object(),
            ObjectData::Error => true,
            _ => false,
        };
        (ordinary
            && self
                .shapes
                .lookup(held.shape, PropertyKey::Symbol(mark.symbol))
                .is_some())
        .then(|| (std::rc::Rc::clone(&mark.hook), mark.name.to_string()))
    }

    /// Words every refused clone as the wire format does.
    ///
    /// For a host that must match those messages, such as `function f() {} could not be cloned.`.
    /// Only the wording changes, and what can be cloned stays the same.
    pub fn set_v8_clone_wording(&mut self, on: bool) {
        self.v8_clone_wording = on;
    }

    /// The unchecked half of [`Api::serialize`](crate::Api::serialize).
    pub(crate) fn serialize(&mut self, value: Value, transfer: &[ObjectId]) -> JsResult<Graph> {
        self.serialize_as(value, transfer, false)
    }

    /// [`Self::serialize`], for a graph written as wire format bytes when `v8` is set.
    pub(crate) fn serialize_as(
        &mut self,
        value: Value,
        transfer: &[ObjectId],
        v8: bool,
    ) -> JsResult<Graph> {
        // A buffer or transferable host object moves once (`StructuredSerializeWithTransfer`),
        // anything else refused first.
        let mut buffers = Vec::with_capacity(transfer.len());
        let mut hosts = Vec::new();
        for (at, &object) in transfer.iter().enumerate() {
            let is_buffer = crate::builtins::typed::buffer_index(self, Value::object(object.raw()))
                .and_then(|index| self.buffer(index))
                .is_some_and(|held| !held.shared);
            if is_buffer {
                if transfer[..at].contains(&object) {
                    let text = self.duplicate_transfer(
                        "ArrayBuffer",
                        String::from("ArrayBuffer occurs in the transfer array more than once"),
                    );
                    return self.clone_refused(&text, Self::type_error);
                }
                buffers.push(object);
                continue;
            }
            let Some((class, word, hook)) = self.cloned_instance(object) else {
                let text = self.host_classes.untransferable.clone();
                return self.clone_refused(
                    text.as_deref()
                        .unwrap_or("Transfer array elements must be an ArrayBuffer"),
                    Self::type_error,
                );
            };
            if transfer[..at].contains(&object) {
                let name = self.host_class_name(class).to_string();
                let text = self.duplicate_transfer(
                    &name,
                    format!("a {name} occurs in the transfer array more than once"),
                );
                return self.clone_refused(&text, Self::type_error);
            }
            if let Err(why) =
                self.behind_the_catch(|engine| hook.can_transfer(engine, object, word))?
            {
                return self.clone_refused(&why, Self::type_error);
            }
            hosts.push((object, None));
        }
        // A buffer with a detach key, a `WebAssembly.Memory`'s, or one a host keyed, is not the
        // program's to give up.
        for &buffer in &buffers {
            if let ObjectData::Internal(index) = *self.objects.get(buffer).data()
                && let Some(held) = self.buffer(index)
                && (held.wasm_memory || !held.detach_key.is_undefined())
            {
                let message = if held.wasm_memory {
                    "a WebAssembly.Memory's buffer cannot be transferred"
                } else {
                    "a buffer with a detach key cannot be transferred"
                };
                return self.clone_refused(message, Self::type_error);
            }
        }
        let mut writer = Writer {
            nodes: Vec::new(),
            seen: rustc_hash::FxHashMap::default(),
            transfer: buffers.clone(),
            hosts,
            v8,
            v8_wording: v8 || self.v8_clone_wording,
            names: rustc_hash::FxHashMap::default(),
            primitives: rustc_hash::FxHashMap::default(),
            collections: self.collections,
            text: 0,
        };
        let guard = self.root(value);
        let held = self.object_roots.len();
        let root = self.write(&mut writer, value);
        self.object_roots.truncate(held);
        self.unroot(guard);
        let root = root?;
        // In `StructuredSerializeWithTransfer` step 5, a buffer the serialization saw detached, or
        // one that cannot be, refuses the whole transfer before any buffer is given up.
        for &buffer in &buffers {
            if let ObjectData::Internal(index) = *self.objects.get(buffer).data()
                && let Some(held) = self.buffer(index)
            {
                if held.detached {
                    return self.clone_refused(
                        "An ArrayBuffer is detached and could not be cloned.",
                        Self::type_error,
                    );
                }
                if held.immutable {
                    return self.clone_refused(
                        "an immutable ArrayBuffer cannot be transferred",
                        Self::type_error,
                    );
                }
            }
        }
        // Now the bytes of each buffer the message holds move into it.
        for &buffer in &buffers {
            let Some(&at) = writer.seen.get(&buffer.raw()) else {
                continue;
            };
            let ObjectData::Internal(index) = *self.objects.get(buffer).data() else {
                continue;
            };
            let taken = self
                .buffer_mut(index)
                .map_or_else(Vec::new, |held| held.bytes.take());
            self.buffer_changed(index);
            if let Node::ArrayBuffer { bytes, .. } = &mut writer.nodes[at as usize] {
                *bytes = taken;
            }
        }
        // The host objects are handed over only now, the message being whole, in list order.
        let mut transfers = Vec::with_capacity(writer.hosts.len());
        for (object, node) in std::mem::take(&mut writer.hosts) {
            let (class, word, hook) = self
                .cloned_instance(object)
                .expect("a host object the list was checked for");
            let class = self.host_class_name(class).to_string();
            let bytes = self.behind_the_catch(|engine| hook.transfer(engine, object, word))?;
            let at = node.unwrap_or_else(|| Self::push_node(&mut writer, Node::Undefined));
            writer.nodes[at as usize] = Node::Host {
                class,
                bytes,
                values: Vec::new(),
                transferred: true,
            };
            transfers.push(at);
        }
        // Every buffer that was named is detached, whether or not it turned out to be in the graph,
        // the caller said it was giving them up.
        for &buffer in &buffers {
            self.detach_array_buffer(Value::object(buffer.raw()), Value::UNDEFINED)?;
        }
        Ok(Graph {
            nodes: writer.nodes,
            root,
            transfers,
        })
    }

    /// A host object whose class crosses a clone, its class, word and hook.
    fn cloned_instance(
        &self,
        object: ObjectId,
    ) -> Option<(crate::host::HostClass, u64, std::rc::Rc<dyn HostClone>)> {
        let (class, word) = match *self.objects.try_get(object)?.data() {
            ObjectData::Ordinary { class, word } | ObjectData::HostExotic { class, word }
                if !class.is_none() =>
            {
                (class, word)
            }
            _ => return None,
        };
        let hook = self.host_classes.clone_hook(class)?;
        Some((class, word, hook))
    }

    /// A clone hook's call, where a panic ends the program, not the process ([`Engine::in_host`]).
    ///
    /// [`Engine::in_host`]: crate::Engine::in_host
    fn behind_the_catch<T>(&mut self, call: impl FnOnce(&mut Self) -> T) -> JsResult<T> {
        self.in_host(|engine| Ok(call(engine)))
    }

    /// Builds a value out of a graph.
    ///
    /// The graph may have come from this engine or from another one entirely, which is what makes
    /// it a message rather than a copy.
    ///
    /// # Errors
    /// A `TypeError` for a graph that does not hang together, which is what a host that decoded its
    /// own bytes wrongly produces.
    pub fn deserialize(&mut self, graph: Graph) -> JsResult<Value> {
        self.deserialize_with_transfers(graph)
            .map(|(value, _)| value)
    }

    /// [`Self::deserialize`], and the transferred host objects in transfer-list order.
    ///
    /// Both are Rust locals once this returns, as any value the engine hands out is.
    ///
    /// # Errors
    /// As [`Self::deserialize`].
    pub fn deserialize_with_transfers(
        &mut self,
        mut graph: Graph,
    ) -> JsResult<(Value, Vec<Value>)> {
        let bytes = graph
            .nodes
            .iter_mut()
            .map(|node| match node {
                Node::ArrayBuffer { bytes, .. } => Some(std::mem::take(bytes)),
                _ => None,
            })
            .collect();
        let mut built = Built {
            values: vec![Value::EMPTY; graph.nodes.len()],
            bytes,
            building: vec![false; graph.nodes.len()],
            keys: rustc_hash::FxHashMap::default(),
        };
        let graph = &graph;
        // Everything built so far is a root, the walk allocates on nearly every node, and a node
        // that has been made but not yet attached to its parent is reachable from nothing.
        let depth = self.roots.len();
        let read = self.read(graph, graph.root, &mut built).and_then(|value| {
            let transferred = graph
                .transfers
                .iter()
                .map(|&at| self.read(graph, at, &mut built))
                .collect::<JsResult<Vec<_>>>()?;
            Ok((value, transferred))
        });
        self.roots.truncate(depth);
        read
    }

    /// `structuredClone(value)`, a deep copy within one engine.
    ///
    /// # Errors
    /// As [`Api::serialize`] and [`Self::deserialize`].
    ///
    /// [`Api::serialize`]: crate::Api::serialize
    pub fn structured_clone(&mut self, value: Value, transfer: &[ObjectId]) -> JsResult<Value> {
        self.door(value);
        self.door_objects(transfer);
        let graph = self.serialize(value, transfer)?;
        self.deserialize(graph)
    }

    /// One value, and everything under it.
    fn write(&mut self, writer: &mut Writer, value: Value) -> JsResult<u32> {
        if !self.stack_left() {
            return Err(self.stack_overflow());
        }
        let shared = value.is_string() || value.is_bigint();
        if shared {
            self.forget_stale_handles(writer);
            if let Some(&at) = writer.primitives.get(&value.bits()) {
                return Ok(at);
            }
        }
        if let Some(node) = self.write_primitive(value) {
            let length = match &node {
                Node::String(text) => text.len(),
                Node::BigInt(digits) => digits.len(),
                _ => 0,
            };
            self.count_text(writer, length)?;
            let at = Self::push_node(writer, node);
            if shared {
                writer.primitives.insert(value.bits(), at);
            }
            return Ok(at);
        }
        if !value.is_object() {
            return self.refuse(writer, value, "this value cannot be cloned");
        }
        let object = ObjectId::from_raw(value.as_handle());
        // Identity, the second time an object is reached it is the same node, which is also what
        // stops a cycle.
        if let Some(&already) = writer.seen.get(&object.raw()) {
            return Ok(already);
        }
        // The node's index is taken *before* its children are written, so a child that refers back
        // to this object finds it.
        let at = Self::push_node(writer, Node::Undefined);
        writer.seen.insert(object.raw(), at);
        // Held until the clone ends, a getter may let it die, and a stranger given its id would
        // then be taken for it.
        self.object_roots.push(object);
        let node = self.write_object(writer, object)?;
        writer.nodes[at as usize] = node;
        Ok(at)
    }

    /// Fails a clone of `value`, a `TypeError` with `what`, or a `DataCloneError`.
    fn refuse<T>(&mut self, writer: &Writer, value: Value, what: &str) -> JsResult<T> {
        if !writer.v8_wording {
            return self.clone_refused(what, Self::type_error);
        }
        let text = if value.is_symbol() {
            let symbol = crate::heap::object::SymbolId::from_raw(value.as_handle());
            let description = self.symbols.get(symbol).description;
            let description = description.map_or_default(|id| self.strings.to_rust_string(id));
            format!("Symbol({description})")
        } else if value.is_object() {
            let object = ObjectId::from_raw(value.as_handle());
            let callable = self.is_callable(Value::object(object.raw()));
            let source = if callable {
                self.source_text_of(object)
            } else {
                None
            };
            match source {
                Some(source) => self.strings.to_rust_string(source),
                // The global object is named by what it says it is.
                None if object == self.global_object() => {
                    let tag =
                        crate::builtins::object::object_tag(self, Value::object(object.raw()))?;
                    self.to_rust_string(tag)?
                }
                // A proxy is named by nothing it can see through, which is `#<Object>`.
                None if self.proxy_of(object).is_some() => "#<Object>".to_string(),
                None => self.describe(Value::object(object.raw())),
            }
        } else {
            what.to_string()
        };
        self.clone_refused(&format!("{text} could not be cloned."), Self::plain_error)
    }

    /// A refused clone, HTML's `DataCloneError`, from the host's hook or `otherwise`.
    ///
    /// See [`Engine::set_clone_refusal`]. A getter's throw or an exhausted stack is thrown
    /// as is.
    ///
    /// [`Engine::set_clone_refusal`]: crate::Engine::set_clone_refusal
    fn clone_refused<T>(
        &mut self,
        message: &str,
        otherwise: impl FnOnce(&mut Self, &str) -> Value,
    ) -> JsResult<T> {
        let Some(hook) = self.clone_refusal.clone() else {
            return Err(otherwise(self, message));
        };
        let made = self.behind_the_catch(|engine| hook(engine, message))?;
        self.door(made);
        Err(made)
    }

    /// A value that is not an object, if it is one.
    fn write_primitive(&mut self, value: Value) -> Option<Node> {
        if value.is_undefined() {
            return Some(Node::Undefined);
        }
        if value.is_null() {
            return Some(Node::Null);
        }
        if value.is_bool() {
            return Some(Node::Bool(value.as_bool()));
        }
        if value.is_number() {
            return Some(Node::Number(value.as_number()));
        }
        if value.is_string() {
            let id = crate::heap::string::StringId::from_raw(value.as_handle());
            return Some(Node::String(self.strings.to_wtf8(id)));
        }
        if value.is_bigint() {
            let id = crate::heap::bigint::BigIntId::from_raw(value.as_handle());
            return Some(Node::BigInt(self.bigints.get(id).to_string_radix(10)));
        }
        None
    }

    /// A host object, transferred where listed, else written as its class's hook says.
    ///
    /// A class with no hook, or an instance its hook refuses, is HTML's `DataCloneError`.
    fn write_host(&mut self, writer: &mut Writer, object: ObjectId) -> JsResult<Node> {
        let value = Value::object(object.raw());
        let Some((class, word, hook)) = self.cloned_instance(object) else {
            if let Some(text) = self.host_classes.unclonable_host.clone() {
                return self.clone_refused(&text, Self::type_error);
            }
            return self.refuse(writer, value, "a host object cannot be cloned");
        };
        let class = self.host_class_name(class).to_string();
        if let Some(held) = writer.hosts.iter_mut().find(|(held, _)| *held == object) {
            held.1 = writer.seen.get(&object.raw()).copied();
            return Ok(Node::Host {
                class,
                bytes: Vec::new(),
                values: Vec::new(),
                transferred: true,
            });
        }
        let data = match self.behind_the_catch(|engine| hook.serialize(engine, object, word))? {
            Ok(Some(data)) => data,
            Ok(None) => {
                return self.refuse(writer, value, &format!("a {class} can only be transferred"));
            }
            // The hook's own words, also under V8's wording, as V8 lets its delegate throw its own.
            Err(why) => return self.clone_refused(&why, Self::type_error),
        };
        let values = self.write_host_values(writer, &data.values)?;
        Ok(Node::Host {
            class,
            bytes: data.bytes,
            values,
            transferred: false,
        })
    }

    /// The values a hook wrote a host object with, each written as any value is.
    fn write_host_values(&mut self, writer: &mut Writer, values: &[Value]) -> JsResult<Vec<u32>> {
        for &held in values {
            self.door_answer(held, "a clone hook's value");
        }
        // Held while they are written, which can allocate, the host made them, and nothing else may
        // reach them.
        let guard = self.root_all(values);
        let mut nodes = Vec::with_capacity(values.len());
        for &held in values {
            match self.write(writer, held) {
                Ok(node) => nodes.push(node),
                Err(thrown) => {
                    self.unroot(guard);
                    return Err(thrown);
                }
            }
        }
        self.unroot(guard);
        Ok(nodes)
    }

    /// An object the host marked, written as its hook says under the mark's name.
    ///
    /// See [`Self::set_clone_mark`].
    fn write_marked(
        &mut self,
        writer: &mut Writer,
        object: ObjectId,
        (hook, class): (std::rc::Rc<dyn CloneMark>, String),
    ) -> JsResult<Node> {
        let data = self.behind_the_catch(|engine| hook.serialize(engine, object))??;
        let values = self.write_host_values(writer, &data.values)?;
        Ok(Node::Host {
            class,
            bytes: data.bytes,
            values,
            transferred: false,
        })
    }

    /// One object, whichever kind it is.
    fn write_object(&mut self, writer: &mut Writer, object: ObjectId) -> JsResult<Node> {
        // Node's serializer asks its delegate of an ordinary object or an error alone, and its
        // `v8` module never.
        if !writer.v8
            && let Some(marked) = self.marked(object)
        {
            return self.write_marked(writer, object, marked);
        }
        // Matched on a borrow and every arm copies what it needs, `ObjectData` holds a `Value` in
        // one of its variants and so is not `Copy`.
        let data = match *self.objects.get(object).data() {
            ObjectData::Function { .. } => Shape::Function,
            ObjectData::Date(time) => Shape::Date(time),
            ObjectData::Primitive(held) => Shape::Boxed(held),
            ObjectData::Error => Shape::Error,
            ObjectData::Array { length } => Shape::Array(length),
            ObjectData::Internal(index) => Shape::Internal(index),
            ObjectData::Proxy { .. } => Shape::Proxy,
            ObjectData::RegExp(pattern) => Shape::RegExp(pattern),
            ObjectData::Promise { .. } => Shape::Promise,
            ObjectData::Table { kind, .. } => Shape::Collection(TableKind::from_bits(kind)),
            // A platform object that is not serializable is HTML's `DataCloneError`, its state is
            // the host's, in this heap.
            ObjectData::Ordinary { class, .. } if !class.is_none() => Shape::Host,
            ObjectData::HostExotic { .. } => Shape::Host,
            ObjectData::Arguments { .. } => Shape::Arguments,
            ObjectData::Ordinary { .. } if object == self.global_object() => Shape::Global,
            // A generator and a collection's iterator clone as the plain objects they are to a
            // program.
            ObjectData::Generator { .. } | ObjectData::TableIterator { .. } => Shape::Opaque,
            ObjectData::Ordinary { .. } | ObjectData::Namespace => Shape::Plain,
        };
        match data {
            Shape::Function => self.refuse(
                writer,
                Value::object(object.raw()),
                "a function cannot be cloned",
            ),
            Shape::Promise => self.refuse(
                writer,
                Value::object(object.raw()),
                "a promise cannot be cloned",
            ),
            Shape::Host => self.write_host(writer, object),
            Shape::Arguments => self.refuse(
                writer,
                Value::object(object.raw()),
                "an arguments object cannot be cloned",
            ),
            Shape::Opaque => self.refuse(
                writer,
                Value::object(object.raw()),
                "a generator or an iterator cannot be cloned",
            ),
            Shape::Global => self.refuse(
                writer,
                Value::object(object.raw()),
                "the global object cannot be cloned",
            ),
            Shape::Date(time) => Ok(Node::Date(time)),
            Shape::Boxed(held) => {
                let Some(_) = self.write_primitive(held) else {
                    return self.refuse(
                        writer,
                        Value::object(object.raw()),
                        "a symbol cannot be cloned",
                    );
                };
                let inner = self.write(writer, held)?;
                Ok(Node::Boxed(inner))
            }
            Shape::Error => self.write_error(writer, object),
            Shape::Array(length) => {
                // Packed, an empty array has no kind yet, and is the narrowest one.
                let elements = self.objects.get(object).elements_kind();
                let layout = match elements {
                    kind::PACKED_NUMBER | kind::PACKED_DOUBLE => ArrayLayout::PackedDoubles,
                    kind::PACKED_SMI | kind::PACKED => ArrayLayout::Packed,
                    kind::NONE if length == 0 => ArrayLayout::Packed,
                    _ => ArrayLayout::Sparse,
                };
                let entries = self.write_entries(writer, object)?;
                Ok(Node::Array {
                    length,
                    entries,
                    layout,
                })
            }
            Shape::Internal(index) => self.write_internal(writer, object, index),
            Shape::Proxy => self.refuse(
                writer,
                Value::object(object.raw()),
                "a proxy cannot be cloned",
            ),
            Shape::RegExp(pattern) => {
                let data = self.patterns.get(pattern);
                let (source, flag_text) = (data.source, data.flag_text);
                Ok(Node::RegExp {
                    source: self.strings.to_wtf8(source),
                    flags: self.strings.to_rust_string(flag_text),
                })
            }
            Shape::Collection(kind) => self.write_collection(writer, object, kind),
            Shape::Plain => Ok(Node::Object(self.write_entries(writer, object)?)),
        }
    }

    /// A `Map` or a `Set`, entry by entry, a weak one refused.
    fn write_collection(
        &mut self,
        writer: &mut Writer,
        object: ObjectId,
        kind: TableKind,
    ) -> JsResult<Node> {
        if kind.weak() {
            return self.refuse(
                writer,
                Value::object(object.raw()),
                "a weak collection cannot be cloned",
            );
        }
        // Listed before any is written, as the specification copies them first, and held, since a
        // getter on the way may delete an entry and let what it held die.
        let entries = self.table_entries(object);
        let held: Vec<Value> = if kind.keys_only() {
            entries.iter().map(|&(member, _)| member).collect()
        } else {
            entries
                .iter()
                .flat_map(|&(key, value)| [key, value])
                .collect()
        };
        let guard = self.root_all(&held);
        let node = self.write_entries_held(writer, kind, entries);
        self.unroot(guard);
        node
    }

    /// The entries [`Self::write_collection`] listed, as a `Set`'s or a `Map`'s node.
    fn write_entries_held(
        &mut self,
        writer: &mut Writer,
        kind: TableKind,
        entries: Vec<(Value, Value)>,
    ) -> JsResult<Node> {
        if kind.keys_only() {
            let mut out = Vec::with_capacity(entries.len());
            for (member, _) in entries {
                out.push(self.write(writer, member)?);
            }
            return Ok(Node::Set(out));
        }
        let mut out = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            let key = self.write(writer, key)?;
            let value = self.write(writer, value)?;
            out.push((key, value));
        }
        Ok(Node::Map(out))
    }

    /// An object whose interesting part is in the side table.
    fn write_internal(
        &mut self,
        writer: &mut Writer,
        object: ObjectId,
        index: u32,
    ) -> JsResult<Node> {
        // Cloned by what the slot holds, and the slot is read before anything that can allocate.
        enum What {
            Buffer,
            View(crate::heap::table::View),
            WasmModule(u32),
            WasmMemory(u32),
            No(&'static str),
        }
        let what = match self.internals.get(index as usize) {
            Some(Internal::Buffer(_)) => What::Buffer,
            Some(Internal::View(view)) => What::View(*view),
            Some(Internal::OwnView(buffer)) => {
                What::View(crate::ops::typed::own_view(index, buffer))
            }
            Some(Internal::WasmModule(module)) => What::WasmModule(*module),
            Some(Internal::WasmMemory(memory)) => What::WasmMemory(*memory),
            Some(Internal::WeakRef(_)) => What::No("a weak reference"),
            Some(Internal::Registry(_)) => What::No("a finalization registry"),
            Some(Internal::External(_) | Internal::Members(_)) => {
                What::No("an object holding the host's own data")
            }
            // Anything else with internal state is not cloneable.
            _ => What::No("this kind of object"),
        };
        match what {
            What::No(kind) => self.refuse(
                writer,
                Value::object(object.raw()),
                &format!("{kind} cannot be cloned"),
            ),
            What::Buffer => self.write_buffer(writer, object, index),
            What::View(view) => {
                // A typed array's own bytes are given their `ArrayBuffer` here, which the clone
                // writes as every other buffer is written.
                let holder = self.buffer_object(view.buffer);
                let Some(length) = self
                    .buffer(view.buffer)
                    .filter(|_| holder.is_object())
                    .map(|buffer| buffer.bytes.len())
                else {
                    return self
                        .clone_refused("this view has no buffer to clone", Self::type_error);
                };
                // A view that no longer fits its buffer, one resized under it, is not one a clone
                // can carry.
                let span = view
                    .length
                    .map_or(Some(0), |count| count.checked_mul(view.kind.width()));
                if span
                    .and_then(|span| view.offset.checked_add(span))
                    .is_none_or(|end| end > length)
                    && !self
                        .buffer(view.buffer)
                        .is_some_and(|buffer| buffer.detached)
                {
                    if writer.v8 {
                        // Named as nothing else is, the view's own `toString` not the default, and
                        // what is left the class, `Object`.
                        return self.clone_refused(
                            "[object Object] could not be cloned.",
                            Self::plain_error,
                        );
                    }
                    return self
                        .clone_refused("an out-of-bounds view cannot be cloned", Self::type_error);
                }
                let node = self.write(writer, holder)?;
                Ok(Node::View {
                    buffer: node,
                    offset: view.offset,
                    length: view.length,
                    kind: view.kind,
                })
            }
            What::WasmModule(_) if writer.v8 => self.refuse(
                writer,
                Value::object(object.raw()),
                "a WebAssembly.Module cannot be written as bytes",
            ),
            What::WasmModule(module) => {
                let compiled = &self.wasm().modules[module as usize];
                Ok(Node::WasmModule(WasmModuleBytes {
                    bytes: std::sync::Arc::clone(&compiled.wire),
                    js_string: compiled.options.js_string,
                    imported_strings: compiled
                        .options
                        .imported_strings
                        .as_deref()
                        .map(str::to_owned),
                }))
            }
            What::WasmMemory(memory) => {
                let held = &self.wasm().memories[memory as usize];
                let Some(bytes) = held.shared.clone() else {
                    return self.refuse(
                        writer,
                        Value::object(object.raw()),
                        "a WebAssembly.Memory that is not shared cannot be cloned",
                    );
                };
                let limits = held.kind.limits;
                let buffer = crate::wasm::runtime::current_memory_buffer(self, memory);
                if writer.v8 {
                    // The memory's buffer would be written as a `SharedArrayBuffer`, which is
                    // refused.
                    return self.refuse(
                        writer,
                        Value::object(buffer.raw()),
                        "a shared buffer cannot be written as bytes",
                    );
                }
                let buffer = self.write(writer, Value::object(buffer.raw()))?;
                let memory = WasmSharedMemory {
                    bytes,
                    minimum: limits.min,
                    maximum: limits.max,
                    wide: limits.wide,
                };
                Ok(Node::WasmMemory { memory, buffer })
            }
        }
    }

    /// An `ArrayBuffer`, copied, or moved, when the caller asked to transfer it.
    fn write_buffer(&mut self, writer: &Writer, object: ObjectId, index: u32) -> JsResult<Node> {
        let Some(buffer) = self.buffer(index) else {
            return self.clone_refused("this buffer cannot be cloned", Self::type_error);
        };
        if buffer.detached {
            if writer.v8 {
                return self.clone_refused(
                    "An ArrayBuffer is detached and could not be cloned.",
                    Self::plain_error,
                );
            }
            return self.clone_refused("a detached buffer cannot be cloned", Self::type_error);
        }
        if buffer.shared {
            if writer.v8 {
                return self.refuse(
                    writer,
                    Value::object(object.raw()),
                    "a shared buffer cannot be written as bytes",
                );
            }
            let Some(shared) = buffer.bytes.share() else {
                return self.clone_refused("this buffer cannot be cloned", Self::type_error);
            };
            // Not copied, both sides see the same memory, which is what a `SharedArrayBuffer` is.
            return Ok(Node::SharedArrayBuffer(shared));
        }
        // A transferred buffer's bytes are taken, not read, so they exist once. Only once the whole
        // message is written, a clone that fails leaving every buffer as it was.
        if writer.transfer.contains(&object) {
            return Ok(Node::ArrayBuffer {
                bytes: Vec::new(),
                max: buffer.max_length,
                immutable: false,
            });
        }
        let bytes = buffer.bytes.slice(0, buffer.bytes.len());
        Ok(Node::ArrayBuffer {
            bytes,
            max: buffer.max_length,
            immutable: buffer.immutable,
        })
    }

    /// An error as its message, stack, cause and kind, each as the serializer takes it.
    fn write_error(&mut self, writer: &mut Writer, object: ObjectId) -> JsResult<Node> {
        let message_key = self.realm.keys.message;
        let message = match self.get_own_property(object, message_key)? {
            Some(property) if !property.is_accessor() => Some(property.value),
            _ => None,
        };
        let cause_key = self.key("cause");
        let cause_found = self.get_own_property(object, cause_key)?;
        // Both values are held by the error alone, whose getters below may delete them and collect.
        let guard = self.root(message.unwrap_or(Value::UNDEFINED));
        if let Some(property) = cause_found {
            self.root(property.value);
        }
        let written = self.write_error_parts(writer, object, message, cause_found);
        self.unroot(guard);
        written
    }

    /// [`Self::write_error`] past the message and cause it read, both rooted.
    fn write_error_parts(
        &mut self,
        writer: &mut Writer,
        object: ObjectId,
        message: Option<Value>,
        cause_found: Option<crate::ops::property::Property>,
    ) -> JsResult<Node> {
        let name_key = self.key("name");
        let name = self.get(object, name_key)?;
        let name = if name.is_undefined() {
            "Error".to_string()
        } else {
            self.to_rust_string(name)?
        };
        let message = match message {
            Some(value) => Some(self.to_rust_string(value)?),
            None => None,
        };
        let stack_key = self.key("stack");
        let stack = self.get(object, stack_key)?;
        let stack = if stack.is_string() {
            Some(self.to_rust_string(stack)?)
        } else {
            None
        };
        let cause = match cause_found {
            Some(property) if !property.is_accessor() => Some(self.write(writer, property.value)?),
            _ => None,
        };
        Ok(Node::Error {
            name,
            message,
            stack,
            cause,
        })
    }

    /// The own enumerable properties of an ordinary object or array.
    fn write_entries(
        &mut self,
        writer: &mut Writer,
        object: ObjectId,
    ) -> JsResult<Vec<(Key, u32)>> {
        if let Some(run) = self.plain_source(object) {
            return self.write_plain_entries(writer, object, &run);
        }
        let keys = self.own_keys(object)?;
        self.root_keys(&keys);
        let mut out = Vec::new();
        for key in keys {
            if let Some(entry) = self.write_entry(writer, object, key)? {
                out.push(entry);
            }
        }
        Ok(out)
    }

    /// [`crate::Engine::write_entries`] of an object whose layout lists its properties, all data.
    ///
    /// Each is read from its slot while the layout holds, and once a getter on the way changed the
    /// object, the rest are asked for as any object's are.
    fn write_plain_entries(
        &mut self,
        writer: &mut Writer,
        object: ObjectId,
        run: &[crate::heap::shape::PlainProperty],
    ) -> JsResult<Vec<(Key, u32)>> {
        let shape = self.objects.get(object).shape;
        let mut out = Vec::with_capacity(run.len());
        for (at, member) in run.iter().enumerate() {
            let held = self.objects.get(object);
            if held.shape != shape || !held.elements.is_empty() {
                for rest in &run[at..] {
                    if let Some(entry) = self.write_entry(writer, object, rest.key)? {
                        out.push(entry);
                    }
                }
                return Ok(out);
            }
            let PropertyKey::Name(id) = member.key else {
                continue;
            };
            if !member.enumerable {
                continue;
            }
            let value = held.slot(member.slot);
            let name = self.wtf8_key(writer, id)?;
            let guard = self.root(value);
            let node = self.write(writer, value);
            self.unroot(guard);
            out.push((Key::Name(name), node?));
        }
        Ok(out)
    }

    /// One own property as an entry, `None` for a symbol, one gone or one not enumerable.
    fn write_entry(
        &mut self,
        writer: &mut Writer,
        object: ObjectId,
        key: PropertyKey,
    ) -> JsResult<Option<(Key, u32)>> {
        // A symbol-keyed property is not cloned, and is not an error either, the specification
        // walks the string keys and says nothing about the rest.
        let name = match key {
            PropertyKey::Index(index) => Key::Index(index),
            PropertyKey::Name(id) => Key::Name(self.wtf8_key(writer, id)?),
            PropertyKey::Symbol(_) | PropertyKey::Private(_) => return Ok(None),
        };
        // A waiting name that is not enumerable is passed over unmade.
        if self.waiting_enumerable(object, key) == Some(false) {
            return Ok(None);
        }
        let Some(property) = self.get_own_property(object, key)? else {
            return Ok(None);
        };
        if !property.attributes.is_enumerable() {
            return Ok(None);
        }
        // Through `get`, because the property may be an accessor and a getter is a program the
        // specification says runs.
        let value = self.get(object, key)?;
        let guard = self.root(value);
        let node = self.write(writer, value);
        self.unroot(guard);
        Ok(Some((name, node?)))
    }

    /// A key's name as WTF-8, converted once per message ([`Writer::names`]).
    ///
    /// # Errors
    /// Where the names copied so far reach the budget ([`Self::count_text`]).
    fn wtf8_key(
        &mut self,
        writer: &mut Writer,
        id: crate::heap::string::StringId,
    ) -> JsResult<Vec<u8>> {
        self.forget_stale_handles(writer);
        let name = if let Some(name) = writer.names.get(&id.raw()) {
            name.clone()
        } else {
            // Held until the message is written, so its handle names no other string meanwhile.
            self.root_key(PropertyKey::Name(id));
            let name = self.strings.to_wtf8(id);
            writer.names.insert(id.raw(), name.clone());
            name
        };
        // Each row holds its own copy, so many rows under one long name are counted as many times.
        self.count_text(writer, name.len())?;
        Ok(name)
    }

    /// Forgets the handles [`Writer::names`] and [`Writer::primitives`] were filled by once a
    /// collection ran, a getter's, which may have freed one and given its handle to another value.
    ///
    /// A name's root alone does not hold it, as the root goes with the property's when that is
    /// written.
    fn forget_stale_handles(&self, writer: &mut Writer) {
        if writer.collections != self.collections {
            writer.names.clear();
            writer.primitives.clear();
            writer.collections = self.collections;
        }
    }

    /// Counts `bytes` more of text in the graph, refused once the graph's text alone passes the
    /// memory budget.
    ///
    /// # Errors
    /// A `RangeError`, or `DataCloneError` in the wire format's wording, out of memory.
    fn count_text(&mut self, writer: &mut Writer, bytes: usize) -> JsResult<()> {
        writer.text = writer.text.saturating_add(bytes);
        if writer.text <= self.memory_budget() {
            return Ok(());
        }
        let text = if writer.v8_wording {
            "Data cannot be cloned, out of memory."
        } else {
            "out of memory: the message is larger than the heap"
        };
        self.clone_refused(text, Self::range_error)
    }

    /// Adds a node and answers its index.
    fn push_node(writer: &mut Writer, node: Node) -> u32 {
        writer.nodes.push(node);
        u32::try_from(writer.nodes.len() - 1).expect("a message cannot hold four billion values")
    }

    /// One node, and everything under it.
    fn read(&mut self, graph: &Graph, at: u32, built: &mut Built) -> JsResult<Value> {
        if !self.stack_left() {
            return Err(self.stack_overflow());
        }
        let Some(node) = graph.nodes.get(at as usize) else {
            return self.throw_type("this message names a value that is not in it");
        };
        // Already built, which is what keeps identity and stops a cycle. `EMPTY` means not yet.
        if !built.values[at as usize].is_empty() {
            return Ok(built.values[at as usize]);
        }
        let value = match node {
            Node::Undefined => Value::UNDEFINED,
            Node::Null => Value::NULL,
            Node::Bool(flag) => Value::bool(*flag),
            Node::Number(number) => Value::from(*number),
            Node::String(bytes) => {
                let id = self.message_string(bytes)?;
                Value::string(id.raw())
            }
            Node::BigInt(text) => match crate::heap::bigint::BigInt::parse(text, 10) {
                Some(number) => self.new_bigint(&number),
                None => return self.throw_type("this message holds a number that is not a number"),
            },
            // Everything below allocates an object first and fills it afterwards, so that a cycle
            // through it finds the object rather than running forever.
            _ => return self.read_object(graph, at, built),
        };
        // Strings and bigints are rooted too while the message is built.
        Ok(self.settle(built, at, value))
    }

    /// A message's string, which a host may have written too long for a string.
    fn message_string(&mut self, bytes: &[u8]) -> JsResult<crate::heap::string::StringId> {
        let measured = rockjumper_syntax::wtf8_measure(bytes);
        self.string_fits(measured.0)?;
        self.note_allocation();
        Ok(self.strings.from_wtf8_measured(bytes, measured))
    }

    /// A node that becomes an object.
    fn read_object(&mut self, graph: &Graph, at: u32, built: &mut Built) -> JsResult<Value> {
        // Read where it lies, since a plain object's node holds every key's bytes.
        match &graph.nodes[at as usize] {
            &Node::Date(time) => {
                let object = self.new_object(self.realm.date_prototype);
                *self.objects.get_mut(object).data_mut() = ObjectData::Date(time);
                Ok(self.settle(built, at, Value::object(object.raw())))
            }
            Node::RegExp { source, flags } => {
                let source = self.message_string(source)?;
                let value = self.new_regexp(source, flags)?;
                Ok(self.settle(built, at, value))
            }
            &Node::Boxed(inner) => {
                let held = self.read(graph, inner, built)?;
                let guard = self.root(held);
                let object = self.to_object(held)?;
                self.unroot(guard);
                Ok(self.settle(built, at, Value::object(object.raw())))
            }
            Node::Error { .. } => self.read_error(graph, at, built),
            Node::Host {
                class,
                bytes,
                values,
                transferred,
            } => self.read_host(graph, at, built, class, bytes, values, *transferred),
            &Node::ArrayBuffer { max, immutable, .. } => {
                let bytes = built.bytes[at as usize].take().unwrap_or_default();
                let value = crate::builtins::typed::new_buffer_with(self, bytes, max);
                if immutable
                    && let Some(index) = crate::builtins::typed::buffer_index(self, value)
                    && let Some(held) = self.buffer_mut(index)
                {
                    held.immutable = true;
                }
                Ok(self.settle(built, at, value))
            }
            Node::SharedArrayBuffer(shared) => {
                let value = self.new_shared_array_buffer(shared.clone());
                Ok(self.settle(built, at, value))
            }
            Node::WasmModule(module) => {
                let options = crate::wasm::strings::CompileOptions {
                    js_string: module.js_string,
                    imported_strings: module.imported_strings.as_deref().map(std::rc::Rc::from),
                };
                let value = crate::builtins::wasm::compile_bytes(self, &module.bytes, options)?;
                Ok(self.settle(built, at, value))
            }
            Node::WasmMemory { memory, buffer } => {
                // Compiled code leaves a 32-bit memory's bounds to the trap handler where it is on,
                // so a host's bytes that are no guarded reservation would be read past their end.
                if !memory.wide && crate::wasm::guard::enabled() && !memory.bytes.is_guarded() {
                    return self.throw_type("this message holds a memory this engine cannot guard");
                }
                let limits = crate::wasm::types::Limits {
                    min: memory.minimum,
                    max: memory.maximum,
                    shared: true,
                    wide: memory.wide,
                };
                let kind = crate::wasm::types::MemType { limits };
                let held = self.read(graph, *buffer, built)?;
                let guard = self.root(held);
                let index = crate::wasm::runtime::adopt_shared_memory_over(
                    self,
                    kind,
                    std::sync::Arc::clone(&memory.bytes),
                    held,
                );
                let object = crate::builtins::wasm::make_memory(self, index);
                self.unroot(guard);
                Ok(self.settle(built, at, Value::object(object.raw())))
            }
            &Node::View {
                buffer,
                offset,
                length,
                kind,
            } => {
                let holder = self.read(graph, buffer, built)?;
                let guard = self.root(holder);
                let value = self.view_over(holder, offset, length, kind);
                self.unroot(guard);
                let value = value?;
                Ok(self.settle(built, at, value))
            }
            Node::Array {
                length, entries, ..
            } => {
                let array = self.new_array_of_length(*length);
                let value = self.settle(built, at, Value::object(array.raw()));
                self.read_entries(graph, built, array, entries)?;
                Ok(value)
            }
            Node::Object(entries) => {
                let object = self.new_ordinary_object();
                let value = self.settle(built, at, Value::object(object.raw()));
                self.read_entries(graph, built, object, entries)?;
                Ok(value)
            }
            Node::Map(pairs) => {
                let object = self.new_collection(self.realm.map_prototype, TableKind::Map);
                let value = self.settle(built, at, Value::object(object.raw()));
                for &(key, held) in pairs {
                    let key = self.read(graph, key, built)?;
                    let guard = self.root(key);
                    let held = self.read(graph, held, built);
                    self.unroot(guard);
                    self.table_set(object, key, held?)?;
                }
                Ok(value)
            }
            Node::Set(members) => {
                let object = self.new_collection(self.realm.set_prototype, TableKind::Set);
                let value = self.settle(built, at, Value::object(object.raw()));
                for &member in members {
                    let member = self.read(graph, member, built)?;
                    self.table_set(object, member, member)?;
                }
                Ok(value)
            }
            // Handled by `read`. Reaching here would mean it did not.
            Node::Undefined
            | Node::Null
            | Node::Bool(_)
            | Node::Number(_)
            | Node::String(_)
            | Node::BigInt(_) => unreachable!("a primitive is built by `read`"),
        }
    }

    /// An error, rebuilt as the native kind its name says.
    fn read_error(&mut self, graph: &Graph, at: u32, built: &mut Built) -> JsResult<Value> {
        use crate::realm::NativeError;
        let Node::Error {
            name,
            message,
            stack,
            cause,
        } = graph.nodes[at as usize].clone()
        else {
            unreachable!("only an error node reaches here")
        };
        let (name, stack) = (name.as_str(), stack.as_deref());
        let text = message.as_deref().unwrap_or_default();
        // A host's bytes may say more than a string can hold, refused before anything is made.
        for part in [name, text, stack.unwrap_or_default()] {
            if part.len() > crate::heap::string::MAX_LENGTH as usize {
                self.string_fits(part.encode_utf16().count())?;
            }
        }
        let kind = match name {
            "EvalError" => Some(NativeError::Eval),
            "RangeError" => Some(NativeError::Range),
            "ReferenceError" => Some(NativeError::Reference),
            "SyntaxError" => Some(NativeError::Syntax),
            "TypeError" => Some(NativeError::Type),
            "URIError" => Some(NativeError::Uri),
            _ => None,
        };
        let value = if let Some(kind) = kind {
            self.make_error(kind, text)
        } else {
            let prototype = self.realm.error_prototype;
            let (object, held) = crate::builtins::error::new_error(self, prototype);
            if message.is_some() {
                let text = self.string_value(text);
                let key = self.realm.keys.message;
                let property = crate::ops::property::Property::data(
                    text,
                    crate::heap::shape::Attributes::BUILTIN,
                );
                self.define_known(object, key, property);
            }
            // A name the language does not have, a `DOMException`, a host's own class, is kept as
            // an own `name`, which is the only part of it that survives the crossing.
            if name != "Error" {
                let text = self.string_value(name);
                let key = self.key("name");
                let property = crate::ops::property::Property::data(
                    text,
                    crate::heap::shape::Attributes::BUILTIN,
                );
                self.define_known(object, key, property);
            }
            self.unroot(held);
            Value::object(object.raw())
        };
        let value = self.settle(built, at, value);
        let object = ObjectId::from_raw(value.as_handle());
        // An error with no `message` of its own has none when it arrives, the native kinds are made
        // with one, and it is taken away again.
        if message.is_none() {
            let key = self.realm.keys.message;
            let done = self.delete_property(object, key);
            debug_assert!(
                matches!(done, Ok(true)),
                "an error's own message can always be deleted"
            );
        }
        // The trace it had where made, travelling as rendered text.
        let answer = stack.map_or(Value::UNDEFINED, |stack| self.string_value(stack));
        let original = self.string_value(text);
        crate::builtins::error::keep_stack(self, object, answer, original);
        if let Some(cause) = cause {
            let held = self.read(graph, cause, built)?;
            let key = self.key("cause");
            let property =
                crate::ops::property::Property::data(held, crate::heap::shape::Attributes::BUILTIN);
            self.define_known(object, key, property);
        }
        Ok(value)
    }

    /// The properties of a rebuilt object or array.
    fn read_entries(
        &mut self,
        graph: &Graph,
        built: &mut Built,
        object: ObjectId,
        entries: &[(Key, u32)],
    ) -> JsResult<()> {
        for (name, node) in entries {
            let value = self.read(graph, *node, built)?;
            let guard = self.root(value);
            let key = match name {
                Key::Index(index) => PropertyKey::Index(*index),
                Key::Name(bytes) => {
                    if let Some(&key) = built.keys.get(bytes.as_slice()) {
                        key
                    } else {
                        let id = self.message_string(bytes)?;
                        let key = self.key_from_string(id);
                        // Rooted until the read ends, which lets go of every root it took.
                        self.root_key(key);
                        built.keys.insert(bytes.as_slice().into(), key);
                        key
                    }
                }
            };
            self.create_data_property_or_throw(object, key, value)?;
            self.unroot(guard);
        }
        Ok(())
    }

    /// Records a value as built, so a cycle through it finds it, and roots it.
    #[expect(
        clippy::too_many_arguments,
        reason = "the node's four parts, taken out of the borrow of the graph"
    )]
    fn read_host(
        &mut self,
        graph: &Graph,
        at: u32,
        built: &mut Built,
        name: &str,
        bytes: &[u8],
        values: &[u32],
        transferred: bool,
    ) -> JsResult<Value> {
        let marked = self
            .host_classes
            .clone_mark
            .as_ref()
            .filter(|mark| *mark.name == *name && !transferred)
            .map(|mark| std::rc::Rc::clone(&mark.hook));
        if let Some(hook) = marked {
            return self.read_marked(graph, at, built, bytes, values, hook.as_ref());
        }
        let Some((class, hook)) = self
            .host_classes
            .cloned_class(name)
            .and_then(|class| Some((class, self.host_classes.clone_hook(class)?)))
        else {
            return self.clone_refused(
                &format!("this message holds a {name}, which this engine has no class for"),
                Self::type_error,
            );
        };
        if built.building[at as usize] {
            return self.clone_refused(
                &format!("this message holds a {name} inside itself, which cannot be made"),
                Self::type_error,
            );
        }
        built.building[at as usize] = true;
        let mut held = Vec::with_capacity(values.len());
        for &node in values {
            held.push(self.read(graph, node, built)?);
        }
        built.building[at as usize] = false;
        let value =
            self.behind_the_catch(|engine| hook.deserialize(engine, bytes, &held, transferred))??;
        self.door_answer(value, "a clone hook's answer");
        let made = value
            .as_object()
            .and_then(|object| self.cloned_instance(object))
            .is_some_and(|(own, _, _)| own == class || self.host_classes.extends(own, class));
        assert!(
            made,
            "a clone hook answered something that is not an instance of {name}"
        );
        Ok(self.settle(built, at, value))
    }

    /// An object the host marked, made again by its hook ([`Self::set_clone_mark`]).
    fn read_marked(
        &mut self,
        graph: &Graph,
        at: u32,
        built: &mut Built,
        bytes: &[u8],
        values: &[u32],
        hook: &dyn CloneMark,
    ) -> JsResult<Value> {
        if built.building[at as usize] {
            return self.clone_refused(
                "this message holds a marked object inside itself, which cannot be made",
                Self::type_error,
            );
        }
        built.building[at as usize] = true;
        let mut held = Vec::with_capacity(values.len());
        for &node in values {
            held.push(self.read(graph, node, built)?);
        }
        built.building[at as usize] = false;
        // Rooted while the hook runs a program, which may collect.
        let guard = self.root_all(&held);
        let value = self.behind_the_catch(|engine| hook.deserialize(engine, bytes, &held));
        self.unroot(guard);
        let value = value??;
        self.door_answer(value, "a clone hook's answer");
        Ok(self.settle(built, at, value))
    }

    fn settle(&mut self, built: &mut Built, at: u32, value: Value) -> Value {
        built.values[at as usize] = value;
        if value.is_object() || value.is_string() || value.is_bigint() || value.is_symbol() {
            self.roots.push(value);
        }
        value
    }
}

impl crate::Engine {
    /// A typed array or `DataView` over a buffer that already exists.
    ///
    /// For a rebuilt message, whose window is known exactly, without a constructor's coercion or
    /// `@@species`.
    ///
    /// # Errors
    /// A `TypeError` when the value is not an `ArrayBuffer`, or the window is not one a view could
    /// have been made with, outside the buffer or between two elements.
    fn view_over(
        &mut self,
        buffer: Value,
        offset: usize,
        length: Option<usize>,
        kind: ElementKind,
    ) -> JsResult<Value> {
        let Some(index) = crate::builtins::typed::buffer_index(self, buffer) else {
            return self.throw_type("a view needs a buffer");
        };
        // A host's graph comes with no checks of the bytes it came from, and every access measures
        // a window by `offset + length * width` against the buffer, which must not wrap.
        let available = self.buffer(index).map_or(0, |held| held.bytes.len());
        let width = kind.width();
        let end = length.map_or(Some(offset), |count| {
            count
                .checked_mul(width)
                .and_then(|bytes| bytes.checked_add(offset))
        });
        if !offset.is_multiple_of(width) || end.is_none_or(|end| end > available) {
            return self.throw_type("this message holds a view that does not fit its buffer");
        }
        let prototype = if kind == ElementKind::Raw {
            self.realm.data_view_prototype
        } else {
            self.realm.typed_array_prototypes[kind as usize]
        };
        let object = self.new_object(prototype);
        let view = crate::heap::table::View {
            buffer: index,
            offset,
            length,
            kind,
        };
        let slot = self.alloc_internal(Internal::View(view));
        self.attach_internal(object, slot);
        Ok(Value::object(object.raw()))
    }
}

#[cfg(test)]
mod tests {
    use super::Writer;
    use crate::heap::object::PropertyKey;

    /// A name converted before a collection is converted again after it, as its handle may have
    /// gone to another string meanwhile.
    #[test]
    fn a_name_known_before_a_collection_is_read_again_after_it() {
        let mut engine = crate::Engine::new();
        let PropertyKey::Name(id) = engine.key("fresh") else {
            unreachable!("a name");
        };
        let mut writer = Writer {
            nodes: Vec::new(),
            seen: rustc_hash::FxHashMap::default(),
            transfer: Vec::new(),
            hosts: Vec::new(),
            v8: false,
            v8_wording: false,
            names: rustc_hash::FxHashMap::default(),
            primitives: rustc_hash::FxHashMap::default(),
            collections: engine.collections,
            text: 0,
        };
        writer.names.insert(id.raw(), b"stale".to_vec());
        assert_eq!(engine.wtf8_key(&mut writer, id).expect("a name"), b"stale");
        engine.collections += 1;
        assert_eq!(engine.wtf8_key(&mut writer, id).expect("a name"), b"fresh");
    }
}
