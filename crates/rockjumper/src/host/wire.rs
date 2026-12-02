// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A cloned graph as bytes, in the structured clone wire format.
//!
//! Byte for byte at version 16, a format kept on disk and so backward compatible. [`write()`] turns
//! a [`Graph`] into bytes and [`read()`] back, never panicking, recursing past [`MAX_DEPTH`] or
//! allocating far beyond its input. Shared buffers, WebAssembly modules and streams before version
//! 13 are refused, and a host object ([`HostClone`]) is its class name and bytes.
//!
//! [`HostClone`]: crate::host::HostClone

use std::collections::HashSet;
use std::fmt::Write as _;

use super::clone::{ArrayLayout, Graph, Key, Node};
use crate::heap::table::ElementKind;

/// The version this writes, and the newest it reads.
pub const VERSION: u32 = 16;

/// The oldest version it reads, earlier streams turned away.
pub const OLDEST: u32 = 13;

/// How deeply values may nest, written or read.
///
/// A recursion over untrusted input stops at a depth a thread of a megabyte or two fits. Deeper is
/// a `RangeError` to the shell.
pub const MAX_DEPTH: usize = 1000;

/// The largest an array may be on the wire.
const MAX_DENSE_LENGTH: u64 = 1 << 27;

/// The most a small integer holds, thirty-one bits, with the sign.
const SMI_MAX: f64 = 1_073_741_823.0;
const SMI_MIN: f64 = -1_073_741_824.0;

/// Why bytes were not turned into a graph, or a graph into bytes.
///
/// `Display` says it, which is what a program sees in the `DataCloneError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WireError {
    kind: WireErrorKind,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WireErrorKind {
    Version,
    Malformed,
    TooDeep,
    TooLarge,
    Unwritable(&'static str),
}

impl WireError {
    const VERSION: Self = Self {
        kind: WireErrorKind::Version,
    };
    const MALFORMED: Self = Self {
        kind: WireErrorKind::Malformed,
    };
    const TOO_DEEP: Self = Self {
        kind: WireErrorKind::TooDeep,
    };
    const TOO_LARGE: Self = Self {
        kind: WireErrorKind::TooLarge,
    };

    /// The graph holds something the format cannot say, named as `"a SharedArrayBuffer"`.
    ///
    /// A host refusing a value of its own says so too.
    #[must_use]
    pub const fn unwritable(what: &'static str) -> Self {
        Self {
            kind: WireErrorKind::Unwritable(what),
        }
    }

    /// Whether the header is missing or names an unread version.
    #[must_use]
    pub fn is_version(self) -> bool {
        self.kind == WireErrorKind::Version
    }

    /// Whether the bytes are not a stream, "unable to deserialize cloned data".
    #[must_use]
    pub fn is_malformed(self) -> bool {
        self.kind == WireErrorKind::Malformed
    }

    /// Whether values nest deeper than [`MAX_DEPTH`].
    #[must_use]
    pub fn is_too_deep(self) -> bool {
        self.kind == WireErrorKind::TooDeep
    }

    /// Whether the graph holds something the format cannot say.
    #[must_use]
    pub fn is_unwritable(self) -> bool {
        matches!(self.kind, WireErrorKind::Unwritable(_))
    }
}

impl std::fmt::Display for WireError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.kind {
            WireErrorKind::Version => f.write_str(
                "Unable to deserialize cloned data due to invalid or unsupported version.",
            ),
            WireErrorKind::Malformed => f.write_str("Unable to deserialize cloned data."),
            WireErrorKind::TooDeep => f.write_str("Maximum call stack size exceeded"),
            WireErrorKind::TooLarge => f.write_str("Data cannot be cloned, out of memory."),
            WireErrorKind::Unwritable(what) => write!(f, "{what} could not be cloned."),
        }
    }
}

impl std::error::Error for WireError {}

type Wire<T> = Result<T, WireError>;

/// The tags, on which streams still on disk depend.
mod tag {
    pub(super) const VERSION: u8 = 0xff;
    pub(super) const PADDING: u8 = 0;
    pub(super) const VERIFY_COUNT: u8 = b'?';
    pub(super) const HOLE: u8 = b'-';
    pub(super) const UNDEFINED: u8 = b'_';
    pub(super) const NULL: u8 = b'0';
    pub(super) const TRUE: u8 = b'T';
    pub(super) const FALSE: u8 = b'F';
    pub(super) const INT32: u8 = b'I';
    pub(super) const UINT32: u8 = b'U';
    pub(super) const DOUBLE: u8 = b'N';
    pub(super) const BIGINT: u8 = b'Z';
    pub(super) const UTF8: u8 = b'S';
    pub(super) const ONE_BYTE: u8 = b'"';
    pub(super) const TWO_BYTE: u8 = b'c';
    pub(super) const REFERENCE: u8 = b'^';
    pub(super) const BEGIN_OBJECT: u8 = b'o';
    pub(super) const END_OBJECT: u8 = b'{';
    pub(super) const BEGIN_SPARSE: u8 = b'a';
    pub(super) const END_SPARSE: u8 = b'@';
    pub(super) const BEGIN_DENSE: u8 = b'A';
    pub(super) const END_DENSE: u8 = b'$';
    pub(super) const DATE: u8 = b'D';
    pub(super) const TRUE_OBJECT: u8 = b'y';
    pub(super) const FALSE_OBJECT: u8 = b'x';
    pub(super) const NUMBER_OBJECT: u8 = b'n';
    pub(super) const BIGINT_OBJECT: u8 = b'z';
    pub(super) const STRING_OBJECT: u8 = b's';
    pub(super) const REGEXP: u8 = b'R';
    pub(super) const BEGIN_MAP: u8 = b';';
    pub(super) const END_MAP: u8 = b':';
    pub(super) const BEGIN_SET: u8 = b'\'';
    pub(super) const END_SET: u8 = b',';
    pub(super) const ARRAY_BUFFER: u8 = b'B';
    pub(super) const IMMUTABLE_BUFFER: u8 = b'C';
    pub(super) const RESIZABLE_BUFFER: u8 = b'~';
    pub(super) const VIEW: u8 = b'V';
    pub(super) const ERROR: u8 = b'r';
    pub(super) const HOST_OBJECT: u8 = b'\\';
}

/// A typed array's sub-tag on the wire, and the kind it is.
const VIEW_TAGS: [(u8, ElementKind); 12] = [
    (b'b', ElementKind::Int8),
    (b'B', ElementKind::Uint8),
    (b'C', ElementKind::Uint8Clamped),
    (b'w', ElementKind::Int16),
    (b'W', ElementKind::Uint16),
    (b'd', ElementKind::Int32),
    (b'D', ElementKind::Uint32),
    (b'h', ElementKind::Float16),
    (b'f', ElementKind::Float32),
    (b'F', ElementKind::Float64),
    (b'q', ElementKind::BigInt64),
    (b'Q', ElementKind::BigUint64),
];

/// A `DataView`'s sub-tag.
const DATA_VIEW_TAG: u8 = b'?';

/// The prototypes an error's first sub-tag names, the six native kinds besides `Error`.
const ERROR_TAGS: [(u8, &str); 6] = [
    (b'E', "EvalError"),
    (b'R', "RangeError"),
    (b'F', "ReferenceError"),
    (b'S', "SyntaxError"),
    (b'T', "TypeError"),
    (b'U', "URIError"),
];

/// The letters of a `RegExp`'s flags in specification order, and the format's bit for each.
const REGEXP_FLAGS: [(char, u32); 8] = [
    ('d', 128),
    ('g', 1),
    ('i', 2),
    ('m', 4),
    ('s', 32),
    ('u', 16),
    ('v', 256),
    ('y', 8),
];

/// Writes a graph, the header, and the value.
///
/// # Errors
/// [`WireError`] for a graph that holds what the format cannot, a shared buffer, a `WebAssembly`
/// module or memory, a view whose buffer is not one, a reference to a node that is not there, and
/// for one nested deeper than [`MAX_DEPTH`].
pub fn write(graph: &Graph) -> Wire<Vec<u8>> {
    write_within(graph, crate::host::HEAP_CEILING)
}

/// [`write()`], refused past `most` bytes.
///
/// A string or `BigInt` is written at each mention, as the format has no reference to one, so a
/// value naming one long string many times would be as many copies.
pub(crate) fn write_within(graph: &Graph, most: usize) -> Wire<Vec<u8>> {
    let mut out = Writer {
        graph,
        bytes: Vec::new(),
        ids: vec![None; graph.nodes().len()],
        next: 0,
        depth: 0,
        most,
        over: false,
    };
    out.bytes.push(tag::VERSION);
    out.varint(u64::from(VERSION));
    out.value(graph.root())?;
    // A transferred host object is written where the value holds it. One beside the value has no
    // place in a stream of one value.
    if graph
        .transfers()
        .iter()
        .any(|&at| out.ids.get(at as usize).is_none_or(Option::is_none))
    {
        return Err(WireError::unwritable(
            "a transferred host object the value does not hold",
        ));
    }
    Ok(out.bytes)
}

/// [`write()`], for a message, with its transferred host objects after the value.
///
/// A transferred object the value does not hold, such as a posted port, follows as a value of its
/// own in transfer list order. [`read_message`] reads it.
///
/// # Errors
/// As [`write()`], but for a transferred host object beside the value, which this writes.
pub fn write_message(graph: &Graph) -> Wire<Vec<u8>> {
    let mut out = Writer {
        graph,
        bytes: Vec::new(),
        ids: vec![None; graph.nodes().len()],
        next: 0,
        depth: 0,
        most: crate::host::HEAP_CEILING,
        over: false,
    };
    out.bytes.push(tag::VERSION);
    out.varint(u64::from(VERSION));
    out.value(graph.root())?;
    for &at in graph.transfers() {
        if out.ids.get(at as usize).is_none_or(Option::is_none) {
            out.value(at)?;
        }
    }
    Ok(out.bytes)
}

/// What is being written, while it is.
struct Writer<'a> {
    graph: &'a Graph,
    /// The bytes so far.
    bytes: Vec<u8>,
    /// The number each object node was given when it was first written.
    ids: Vec<Option<u32>>,
    /// The number the next object is given.
    next: u32,
    /// How deeply the value being written is nested.
    depth: usize,
    /// The most bytes the stream may take.
    most: usize,
    /// Whether a string would have taken it past [`Writer::most`], which refuses the value.
    over: bool,
}

impl<'a> Writer<'a> {
    fn node(&self, at: u32) -> Wire<&'a Node> {
        self.graph
            .nodes()
            .get(at as usize)
            .ok_or(WireError::unwritable(
                "a reference to a value that is not there",
            ))
    }

    fn varint(&mut self, mut value: u64) {
        loop {
            let byte = (value & 0x7f) as u8;
            value >>= 7;
            if value == 0 {
                self.bytes.push(byte);
                return;
            }
            self.bytes.push(byte | 0x80);
        }
    }

    fn zigzag(&mut self, value: i32) {
        self.varint(u64::from(((value as u32) << 1) ^ ((value >> 31) as u32)));
    }

    fn double(&mut self, value: f64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    /// A number, a 31-bit integer where exact, else a double.
    ///
    /// Minus zero is a double.
    fn number(&mut self, value: f64) {
        if value.fract() == 0.0
            && (SMI_MIN..=SMI_MAX).contains(&value)
            && !(value == 0.0 && value.is_sign_negative())
        {
            self.bytes.push(tag::INT32);
            self.zigzag(value as i32);
        } else {
            self.bytes.push(tag::DOUBLE);
            self.double(value);
        }
    }

    /// A string, as `WriteString`, Latin-1 where every unit allows it, else UTF-16.
    ///
    /// A UTF-16 string gets a padding byte where its units would land at an odd offset, so the
    /// reader may read it in place.
    fn string(&mut self, wtf8: &[u8]) {
        let units = wtf8_to_units(wtf8);
        // At most two bytes a unit and a few of header, the stream refused beyond its bound.
        if self.over || self.bytes.len().saturating_add(units.len() * 2 + 16) > self.most {
            self.over = true;
            return;
        }
        if units.iter().all(|&unit| unit <= 0xff) {
            self.bytes.push(tag::ONE_BYTE);
            self.varint(units.len() as u64);
            self.bytes.extend(units.iter().map(|&unit| unit as u8));
        } else {
            let length = units.len() as u64 * 2;
            if (self.bytes.len() + 1 + varint_len(length)) & 1 == 1 {
                self.bytes.push(tag::PADDING);
            }
            self.bytes.push(tag::TWO_BYTE);
            self.varint(length);
            for unit in units {
                self.bytes.extend_from_slice(&unit.to_le_bytes());
            }
        }
    }

    /// A property key, an index is a number, which is how the format writes one.
    fn key(&mut self, key: &Key) {
        match key {
            Key::Index(index) => self.number(f64::from(*index)),
            Key::Name(name) => self.string(name),
        }
    }

    /// A `BigInt`'s sign, length and digits, the digits are eight-byte words, least first.
    fn bigint(&mut self, text: &str) -> Wire<()> {
        let Some((negative, limbs)) = parse_decimal(text) else {
            return Err(WireError::unwritable("a BigInt that is not a number"));
        };
        let length = limbs.len() as u64 * 8;
        if length >= 1 << 31 {
            return Err(WireError::unwritable("a BigInt too large"));
        }
        if self.bytes.len().saturating_add(length as usize + 16) > self.most {
            return Err(WireError::TOO_LARGE);
        }
        self.varint(u64::from(negative) | (length << 1));
        for limb in limbs {
            self.bytes.extend_from_slice(&limb.to_le_bytes());
        }
        Ok(())
    }

    /// One value, and everything under it.
    fn value(&mut self, at: u32) -> Wire<()> {
        if self.depth >= MAX_DEPTH {
            return Err(WireError::TOO_DEEP);
        }
        self.depth += 1;
        let written = self.value_inside(at);
        self.depth -= 1;
        if self.over {
            return Err(WireError::TOO_LARGE);
        }
        written
    }

    fn value_inside(&mut self, at: u32) -> Wire<()> {
        match self.node(at)? {
            Node::Undefined => self.bytes.push(tag::UNDEFINED),
            Node::Null => self.bytes.push(tag::NULL),
            Node::Bool(flag) => self.bytes.push(if *flag { tag::TRUE } else { tag::FALSE }),
            Node::Number(number) => self.number(*number),
            Node::String(text) => self.string(text),
            Node::BigInt(text) => {
                self.bytes.push(tag::BIGINT);
                self.bigint(text)?;
            }
            Node::SharedArrayBuffer(_) => return Err(WireError::unwritable("a SharedArrayBuffer")),
            Node::WasmModule(_) => return Err(WireError::unwritable("a WebAssembly.Module")),
            Node::WasmMemory { .. } => return Err(WireError::unwritable("a WebAssembly.Memory")),
            node => {
                // Written once. Every later mention of an object is the number it was given.
                if let Some(id) = self.ids[at as usize] {
                    self.bytes.push(tag::REFERENCE);
                    self.varint(u64::from(id));
                    return Ok(());
                }
                // A view's buffer comes first, before the view has a number, the reader takes the
                // buffer, sees the `V` that follows it, and reads the view with it in hand.
                if let Node::View { buffer, .. } = node {
                    self.value(*buffer)?;
                }
                self.ids[at as usize] = Some(self.next);
                self.next += 1;
                self.object(at, node)?;
            }
        }
        Ok(())
    }

    /// An object, now that it has its number.
    fn object(&mut self, at: u32, node: &Node) -> Wire<()> {
        match node {
            Node::Host {
                class,
                bytes,
                values,
                transferred,
            } => {
                self.bytes.push(tag::HOST_OBJECT);
                self.varint(class.len() as u64);
                self.bytes.extend_from_slice(class.as_bytes());
                let place = match self.graph.transfers().iter().position(|&held| held == at) {
                    Some(place) if *transferred => place as u64 + 1,
                    None if !*transferred => 0,
                    _ => {
                        return Err(WireError::unwritable(
                            "a host object whose transfer the message does not record",
                        ));
                    }
                };
                self.varint(place);
                self.varint(bytes.len() as u64);
                self.bytes.extend_from_slice(bytes);
                self.varint(values.len() as u64);
                for &value in values {
                    self.value(value)?;
                }
            }
            Node::Boxed(inner) => match self.node(*inner)? {
                Node::Bool(true) => self.bytes.push(tag::TRUE_OBJECT),
                Node::Bool(false) => self.bytes.push(tag::FALSE_OBJECT),
                Node::Number(number) => {
                    self.bytes.push(tag::NUMBER_OBJECT);
                    self.double(*number);
                }
                Node::BigInt(text) => {
                    self.bytes.push(tag::BIGINT_OBJECT);
                    self.bigint(text)?;
                }
                Node::String(text) => {
                    self.bytes.push(tag::STRING_OBJECT);
                    self.string(text);
                }
                _ => {
                    return Err(WireError::unwritable(
                        "a wrapper of something that is not a primitive",
                    ));
                }
            },
            Node::Date(time) => {
                self.bytes.push(tag::DATE);
                self.double(*time);
            }
            Node::RegExp { source, flags } => {
                self.bytes.push(tag::REGEXP);
                self.string(source);
                let bits = flags
                    .chars()
                    .filter_map(|letter| REGEXP_FLAGS.iter().find(|&&(l, _)| l == letter))
                    .fold(0, |all, &(_, bit)| all | bit);
                self.varint(u64::from(bits));
            }
            Node::Error {
                name,
                message,
                stack,
                cause,
            } => {
                self.bytes.push(tag::ERROR);
                if let Some(&(sub, _)) = ERROR_TAGS.iter().find(|&&(_, kind)| kind == name) {
                    self.bytes.push(sub);
                }
                if let Some(message) = message {
                    self.bytes.push(b'm');
                    self.string(message.as_bytes());
                }
                if let Some(stack) = stack {
                    self.bytes.push(b's');
                    self.string(stack.as_bytes());
                }
                // The cause last, because it may be this very error, the reader makes the error
                // first, and then the cause has something to refer to.
                if let Some(cause) = cause {
                    self.bytes.push(b'c');
                    self.value(*cause)?;
                }
                self.bytes.push(b'.');
            }
            Node::Object(entries) => {
                self.bytes.push(tag::BEGIN_OBJECT);
                for (key, value) in entries {
                    self.key(key);
                    self.value(*value)?;
                }
                self.bytes.push(tag::END_OBJECT);
                self.varint(entries.len() as u64);
            }
            Node::Array {
                length,
                entries,
                layout,
            } => self.array(*length, entries, *layout)?,
            Node::Map(pairs) => {
                self.bytes.push(tag::BEGIN_MAP);
                for &(key, value) in pairs {
                    self.value(key)?;
                    self.value(value)?;
                }
                self.bytes.push(tag::END_MAP);
                self.varint(pairs.len() as u64 * 2);
            }
            Node::Set(members) => {
                self.bytes.push(tag::BEGIN_SET);
                for &member in members {
                    self.value(member)?;
                }
                self.bytes.push(tag::END_SET);
                self.varint(members.len() as u64);
            }
            Node::ArrayBuffer {
                bytes,
                max,
                immutable,
            } => {
                if let Some(max) = max {
                    self.bytes.push(tag::RESIZABLE_BUFFER);
                    self.varint(bytes.len() as u64);
                    self.varint(*max as u64);
                } else {
                    self.bytes.push(if *immutable {
                        tag::IMMUTABLE_BUFFER
                    } else {
                        tag::ARRAY_BUFFER
                    });
                    self.varint(bytes.len() as u64);
                }
                self.bytes.extend_from_slice(bytes);
            }
            Node::View {
                buffer,
                offset,
                length,
                kind,
            } => self.view(*buffer, *offset, *length, *kind)?,
            // Primitives and the three it refuses are handled by the caller.
            _ => {
                return Err(WireError::unwritable(
                    "a value of a kind the format does not have",
                ));
            }
        }
        Ok(())
    }

    /// An array, every element in order where packed, else only the entries present.
    fn array(&mut self, length: u32, entries: &[(Key, u32)], layout: ArrayLayout) -> Wire<()> {
        // A packed array has all `length` of its elements, so it cannot be longer than the entries
        // it came with. A graph that says otherwise has nothing to write them from.
        if layout == ArrayLayout::Sparse || entries.len() < length as usize {
            self.bytes.push(tag::BEGIN_SPARSE);
            self.varint(u64::from(length));
            for (key, value) in entries {
                self.key(key);
                self.value(*value)?;
            }
            self.bytes.push(tag::END_SPARSE);
            self.varint(entries.len() as u64);
            self.varint(u64::from(length));
            return Ok(());
        }
        let mut slots: Vec<Option<u32>> = vec![None; length as usize];
        let mut properties = Vec::new();
        for entry in entries {
            match entry {
                (Key::Index(index), value)
                    if slots.get(*index as usize).is_some_and(Option::is_none) =>
                {
                    slots[*index as usize] = Some(*value);
                }
                _ => properties.push(entry),
            }
        }
        self.bytes.push(tag::BEGIN_DENSE);
        self.varint(u64::from(length));
        for slot in slots {
            match slot {
                // A hole an element became after it was counted, which the format has a tag for.
                None => self.bytes.push(tag::HOLE),
                Some(value) => {
                    if layout == ArrayLayout::PackedDoubles
                        && let Node::Number(number) = self.node(value)?
                    {
                        let number = *number;
                        self.bytes.push(tag::DOUBLE);
                        self.double(number);
                    } else {
                        self.value(value)?;
                    }
                }
            }
        }
        for (key, value) in &properties {
            self.key(key);
            self.value(*value)?;
        }
        self.bytes.push(tag::END_DENSE);
        self.varint(properties.len() as u64);
        self.varint(u64::from(length));
        Ok(())
    }

    /// A view, by kind, start and byte length.
    ///
    /// Flags say whether it follows its buffer's length and whether that buffer can be resized.
    fn view(
        &mut self,
        buffer: u32,
        offset: usize,
        length: Option<usize>,
        kind: ElementKind,
    ) -> Wire<()> {
        let Node::ArrayBuffer { bytes, max, .. } = self.node(buffer)? else {
            return Err(WireError::unwritable(
                "a view of something that is not a buffer",
            ));
        };
        let (size, resizable) = (bytes.len(), max.is_some());
        // A view with no length follows its buffer's only where the buffer can change. On one that
        // cannot, it is as long as what is left.
        let tracking = length.is_none() && resizable;
        let width = kind.width();
        let span = match length {
            Some(count) => count.checked_mul(width),
            None if resizable => Some(0),
            None => size.checked_sub(offset).map(|rest| rest - rest % width),
        };
        // A view the buffer has shrunk out from under is not written.
        if offset > size
            || span
                .and_then(|span| offset.checked_add(span))
                .is_none_or(|end| end > size)
        {
            return Err(WireError::unwritable("a view that is out of bounds"));
        }
        let sub = if kind == ElementKind::Raw {
            DATA_VIEW_TAG
        } else {
            VIEW_TAGS
                .iter()
                .find(|&&(_, held)| held == kind)
                .map_or(DATA_VIEW_TAG, |&(sub, _)| sub)
        };
        self.bytes.push(tag::VIEW);
        self.bytes.push(sub);
        self.varint(offset as u64);
        // A view that follows its buffer's length writes none, keeping zero in it.
        self.varint(span.unwrap_or(0) as u64);
        self.varint(u64::from(tracking) | (u64::from(resizable) << 1));
        Ok(())
    }
}

/// How many bytes the varint of `value` takes.
fn varint_len(mut value: u64) -> usize {
    let mut length = 1;
    while value >= 0x80 {
        value >>= 7;
        length += 1;
    }
    length
}

/// Reads the format's bytes into a graph.
///
/// The value after the header is read and whatever follows it is ignored, left for the next value,
/// padding included.
///
/// # Errors
/// [`WireError`] for a stream with no header or a version this does not read
/// ([`WireError::is_version`]), for anything else that is not a stream
/// ([`WireError::is_malformed`]), and for one nested deeper than [`MAX_DEPTH`].
pub fn read(bytes: &[u8]) -> Wire<Graph> {
    read_stream(bytes, false)
}

/// What [`write_message`] wrote, the value, and each transferred host object written after it.
///
/// # Errors
/// As [`read`], and malformed ([`WireError::is_malformed`]) for anything after the value that is
/// not a transferred host object.
pub fn read_message(bytes: &[u8]) -> Wire<Graph> {
    read_stream(bytes, true)
}

/// [`read`], and with `beside` the transferred host objects after the value.
fn read_stream(bytes: &[u8], beside: bool) -> Wire<Graph> {
    let mut reader = Reader {
        data: bytes,
        at: 0,
        version: 0,
        nodes: Vec::new(),
        ids: Vec::new(),
        depth: 0,
        transfers: Vec::new(),
    };
    if reader.data.first() == Some(&tag::VERSION) {
        reader.at = 1;
        #[expect(
            clippy::map_err_ignore,
            reason = "every malformed version header is the one version error the format has"
        )]
        let version = reader.varint(32).map_err(|_| WireError::VERSION)?;
        reader.version = version as u32;
        if reader.version > VERSION {
            return Err(WireError::VERSION);
        }
    }
    if reader.version < OLDEST {
        return Err(WireError::VERSION);
    }
    let root = reader.object()?;
    while beside && reader.peek_tag().is_some() {
        let at = reader.object()?;
        if !matches!(
            reader.nodes.get(at as usize),
            Some(Node::Host {
                transferred: true,
                ..
            })
        ) {
            return malformed();
        }
    }
    // The transferred host objects, in their places in the list, each place once, and none missing.
    let mut transfers = std::mem::take(&mut reader.transfers);
    transfers.sort_unstable();
    if transfers
        .iter()
        .enumerate()
        .any(|(place, &(held, _))| held != place)
    {
        return malformed();
    }
    Ok(Graph::from_parts(
        reader.nodes,
        root,
        transfers.into_iter().map(|(_, node)| node).collect(),
    ))
}

/// What is being read, while it is.
struct Reader<'a> {
    /// The bytes.
    data: &'a [u8],
    /// Where the next one is.
    at: usize,
    /// The stream's version.
    version: u32,
    /// The nodes made so far.
    nodes: Vec<Node>,
    /// The node each object number belongs to, once it exists.
    ///
    /// A number given and not yet filled is one a `^` may not name.
    ids: Vec<Option<u32>>,
    /// How deeply what is being read is nested.
    depth: usize,
    /// The transferred host objects read so far, by transfer list place, with their nodes.
    transfers: Vec<(usize, u32)>,
}

fn malformed<T>() -> Wire<T> {
    Err(WireError::MALFORMED)
}

impl Reader<'_> {
    fn push(&mut self, node: Node) -> u32 {
        self.nodes.push(node);
        (self.nodes.len() - 1) as u32
    }

    /// The next number an object is given.
    fn new_id(&mut self) -> usize {
        self.ids.push(None);
        self.ids.len() - 1
    }

    /// The tag at the cursor, past any padding, without taking it.
    fn peek_tag(&self) -> Option<u8> {
        self.data[self.at..]
            .iter()
            .copied()
            .find(|&byte| byte != tag::PADDING)
    }

    /// The next tag, past any padding.
    fn take_tag(&mut self) -> Wire<u8> {
        while let Some(&byte) = self.data.get(self.at) {
            self.at += 1;
            if byte != tag::PADDING {
                return Ok(byte);
            }
        }
        malformed()
    }

    /// The next `count` bytes, or none at all.
    fn take(&mut self, count: usize) -> Wire<&[u8]> {
        if count > self.data.len() - self.at {
            return malformed();
        }
        let taken = &self.data[self.at..self.at + count];
        self.at += count;
        Ok(taken)
    }

    /// A varint of at most `bits` bits.
    ///
    /// Bytes are taken while their top bit says another follows and bits remain, the rest dropped.
    fn varint(&mut self, bits: u32) -> Wire<u64> {
        let (mut value, mut shift) = (0u64, 0u32);
        loop {
            let Some(&byte) = self.data.get(self.at) else {
                return malformed();
            };
            if shift >= bits {
                break;
            }
            value |= u64::from(byte & 0x7f) << shift;
            shift += 7;
            self.at += 1;
            if byte & 0x80 == 0 {
                break;
            }
        }
        Ok(if bits < 64 {
            value & ((1 << bits) - 1)
        } else {
            value
        })
    }

    /// A length or an offset, a varint of the machine's width.
    fn size(&mut self) -> Wire<usize> {
        usize::try_from(self.varint(64)?).or_else(|_| malformed())
    }

    fn double(&mut self) -> Wire<f64> {
        let bytes: [u8; 8] = self.take(8)?.try_into().or_else(|_| malformed())?;
        let value = f64::from_le_bytes(bytes);
        Ok(if value.is_nan() { f64::NAN } else { value })
    }

    /// One value, which also takes the view that follows a buffer.
    fn object(&mut self) -> Wire<u32> {
        if self.depth >= MAX_DEPTH {
            return Err(WireError::TOO_DEEP);
        }
        self.depth += 1;
        let read = self.object_inside();
        self.depth -= 1;
        read
    }

    fn object_inside(&mut self) -> Wire<u32> {
        let mut node = self.value()?;
        // A view is written after its buffer, and read as part of it, the buffer's reader sees the
        // tag that follows and takes the view along.
        if matches!(self.nodes[node as usize], Node::ArrayBuffer { .. })
            && self.peek_tag() == Some(tag::VIEW)
        {
            self.take_tag()?;
            node = self.view(node)?;
        }
        Ok(node)
    }

    /// One value by its tag.
    fn value(&mut self) -> Wire<u32> {
        let tag = self.take_tag()?;
        match tag {
            tag::VERIFY_COUNT => {
                self.varint(32)?;
                self.object()
            }
            tag::UNDEFINED => Ok(self.push(Node::Undefined)),
            tag::NULL => Ok(self.push(Node::Null)),
            tag::TRUE => Ok(self.push(Node::Bool(true))),
            tag::FALSE => Ok(self.push(Node::Bool(false))),
            tag::INT32 => {
                let raw = self.varint(32)? as u32;
                let value = ((raw >> 1) as i32) ^ -((raw & 1) as i32);
                Ok(self.push(Node::Number(f64::from(value))))
            }
            tag::UINT32 => {
                let value = self.varint(32)?;
                Ok(self.push(Node::Number(value as f64)))
            }
            tag::DOUBLE => {
                let value = self.double()?;
                Ok(self.push(Node::Number(value)))
            }
            tag::BIGINT => {
                let text = self.bigint()?;
                Ok(self.push(Node::BigInt(text)))
            }
            tag::UTF8 | tag::ONE_BYTE | tag::TWO_BYTE => {
                let text = self.string_of(tag)?;
                Ok(self.push(Node::String(text)))
            }
            tag::REFERENCE => {
                let id = self.varint(32)? as usize;
                match self.ids.get(id) {
                    Some(&Some(node)) => Ok(node),
                    _ => malformed(),
                }
            }
            tag::BEGIN_OBJECT => self.plain_object(),
            tag::BEGIN_SPARSE => self.sparse_array(),
            tag::BEGIN_DENSE => self.dense_array(),
            tag::DATE => self.date(),
            tag::TRUE_OBJECT
            | tag::FALSE_OBJECT
            | tag::NUMBER_OBJECT
            | tag::BIGINT_OBJECT
            | tag::STRING_OBJECT => self.boxed(tag),
            tag::REGEXP => self.regexp(),
            tag::BEGIN_MAP => self.map(),
            tag::BEGIN_SET => self.set(),
            tag::ARRAY_BUFFER | tag::RESIZABLE_BUFFER | tag::IMMUTABLE_BUFFER => self.buffer(tag),
            tag::ERROR => self.error(),
            tag::HOST_OBJECT => self.host(),
            // The shared-buffer, transfer, wasm and shared-object tags need a delegate, which
            // `d8.serializer` lacks, and any other tag is no value.
            _ => malformed(),
        }
    }

    /// A string's payload, whichever of the three encodings its tag says, as WTF-8.
    fn string_of(&mut self, tag: u8) -> Wire<Vec<u8>> {
        let length = self.varint(32)? as usize;
        let bytes = self.take(length)?;
        Ok(match tag {
            tag::ONE_BYTE => bytes
                .iter()
                .map(|&byte| char::from(byte))
                .collect::<String>()
                .into_bytes(),
            tag::TWO_BYTE => {
                if !length.is_multiple_of(2) {
                    return malformed();
                }
                let (pairs, _) = bytes.as_chunks::<2>();
                let units: Vec<u16> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
                units_to_wtf8(&units)
            }
            _ => String::from_utf8_lossy(bytes).into_owned().into_bytes(),
        })
    }

    /// A value that has to be a string.
    ///
    /// The node it made is taken back, since nothing will name it.
    fn string(&mut self) -> Wire<Vec<u8>> {
        let node = self.object()?;
        // A string is a value and not an object, so a reference never names one, it is the node
        // that was just made, or it is not a string.
        if node as usize + 1 != self.nodes.len() {
            return malformed();
        }
        match self.nodes.pop() {
            Some(Node::String(text)) => Ok(text),
            _ => malformed(),
        }
    }

    /// A property key, a number or a string, and nothing else. The node it made is taken back.
    fn key(&mut self) -> Wire<Key> {
        let node = self.object()?;
        let key = match &self.nodes[node as usize] {
            Node::Number(number) => number_key(*number),
            Node::String(text) => string_key(text),
            _ => return malformed(),
        };
        if node as usize + 1 == self.nodes.len() {
            self.nodes.pop();
        }
        Ok(key)
    }

    /// A `BigInt`'s contents, as its decimal text.
    fn bigint(&mut self) -> Wire<String> {
        let bitfield = self.varint(32)? as u32;
        let (negative, length) = (bitfield & 1 == 1, (bitfield >> 1) as usize);
        let bytes = self.take(length)?;
        let mut limbs: Vec<u64> = bytes
            .chunks(8)
            .map(|chunk| {
                let mut word = [0u8; 8];
                word[..chunk.len()].copy_from_slice(chunk);
                u64::from_le_bytes(word)
            })
            .collect();
        // There is no minus zero, and the one that says it is refused.
        if limbs.is_empty() && negative {
            return malformed();
        }
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
        Ok(format_decimal(negative && !limbs.is_empty(), limbs))
    }

    /// The properties of an object or an array up to `end`, as key-value pairs.
    ///
    /// A key already seen is refused.
    fn properties(&mut self, end: u8, seen: &mut HashSet<Key>) -> Wire<Vec<(Key, u32)>> {
        let mut entries = Vec::new();
        loop {
            let Some(next) = self.peek_tag() else {
                return malformed();
            };
            if next == end {
                self.take_tag()?;
                return Ok(entries);
            }
            let key = self.key()?;
            if !seen.insert(key.clone()) {
                return malformed();
            }
            let value = self.object()?;
            entries.push((key, value));
        }
    }

    fn plain_object(&mut self) -> Wire<u32> {
        let id = self.new_id();
        let at = self.push(Node::Undefined);
        self.ids[id] = Some(at);
        let entries = self.properties(tag::END_OBJECT, &mut HashSet::new())?;
        if self.varint(32)? != entries.len() as u64 {
            return malformed();
        }
        self.nodes[at as usize] = Node::Object(entries);
        Ok(at)
    }

    fn sparse_array(&mut self) -> Wire<u32> {
        let length = self.varint(32)? as u32;
        let id = self.new_id();
        let at = self.push(Node::Undefined);
        self.ids[id] = Some(at);
        let entries = self.properties(tag::END_SPARSE, &mut HashSet::new())?;
        if self.varint(32)? != entries.len() as u64 || self.varint(32)? != u64::from(length) {
            return malformed();
        }
        // An index past the length makes the array longer, which is what defining it does.
        let longest = entries
            .iter()
            .filter_map(|(key, _)| {
                if let Key::Index(index) = key {
                    Some(*index + 1)
                } else {
                    None
                }
            })
            .max();
        let length = length.max(longest.unwrap_or(0));
        self.nodes[at as usize] = Node::Array {
            length,
            entries,
            layout: ArrayLayout::Sparse,
        };
        Ok(at)
    }

    fn dense_array(&mut self) -> Wire<u32> {
        let length = self.varint(32)?;
        // Every element takes a byte at least, so an array longer than what is left is a lie.
        if length > MAX_DENSE_LENGTH || length > (self.data.len() - self.at) as u64 {
            return malformed();
        }
        let id = self.new_id();
        let at = self.push(Node::Undefined);
        self.ids[id] = Some(at);
        let mut entries = Vec::new();
        let mut seen = HashSet::new();
        let mut holes = false;
        for index in 0..length as u32 {
            if self.peek_tag() == Some(tag::HOLE) {
                self.take_tag()?;
                holes = true;
                continue;
            }
            let value = self.object()?;
            seen.insert(Key::Index(index));
            entries.push((Key::Index(index), value));
        }
        let properties = self.properties(tag::END_DENSE, &mut seen)?;
        if self.varint(32)? != properties.len() as u64 || self.varint(32)? != length {
            return malformed();
        }
        entries.extend(properties);
        let layout = if holes {
            ArrayLayout::Sparse
        } else {
            ArrayLayout::Packed
        };
        self.nodes[at as usize] = Node::Array {
            length: length as u32,
            entries,
            layout,
        };
        Ok(at)
    }

    /// A host object, by number first so a value inside it may name it.
    ///
    /// Then its class's name, its transfer list place plus one, the host's bytes and its values,
    /// every length checked before anything is made.
    fn host(&mut self) -> Wire<u32> {
        let id = self.new_id();
        let at = self.push(Node::Undefined);
        self.ids[id] = Some(at);
        let length = self.size()?;
        let Ok(class) = std::str::from_utf8(self.take(length)?).map(str::to_string) else {
            return malformed();
        };
        let place = self.size()?;
        let length = self.size()?;
        let bytes = self.take(length)?.to_vec();
        // Each value takes a byte at least, so a count past what is left is not one.
        let count = self.size()?;
        if count > self.data.len() - self.at {
            return malformed();
        }
        let mut values = Vec::with_capacity(count);
        for _ in 0..count {
            values.push(self.object()?);
        }
        if place > 0 {
            self.transfers.push((place - 1, at));
        }
        self.nodes[at as usize] = Node::Host {
            class,
            bytes,
            values,
            transferred: place > 0,
        };
        Ok(at)
    }

    fn date(&mut self) -> Wire<u32> {
        let time = self.double()?;
        let id = self.new_id();
        // `TimeClip`, a `Date` made of the value, which is not a time past what a `Date` holds.
        let time = if time.is_finite() && time.abs() <= 8.64e15 {
            time.trunc() + 0.0
        } else {
            f64::NAN
        };
        let at = self.push(Node::Date(time));
        self.ids[id] = Some(at);
        Ok(at)
    }

    fn boxed(&mut self, tag: u8) -> Wire<u32> {
        let id = self.new_id();
        let inner = match tag {
            tag::TRUE_OBJECT => Node::Bool(true),
            tag::FALSE_OBJECT => Node::Bool(false),
            tag::NUMBER_OBJECT => Node::Number(self.double()?),
            tag::BIGINT_OBJECT => Node::BigInt(self.bigint()?),
            _ => Node::String(self.string()?),
        };
        let at = self.push(Node::Undefined);
        let inner = self.push(inner);
        self.nodes[at as usize] = Node::Boxed(inner);
        self.ids[id] = Some(at);
        Ok(at)
    }

    fn regexp(&mut self) -> Wire<u32> {
        let id = self.new_id();
        let source = self.string()?;
        let bits = self.varint(32)? as u32;
        // Nine flags, and the linear one, which only an experimental engine has. `u` and `v`
        // together are no flags at all.
        if bits >> 9 != 0 || bits & 64 != 0 || (bits & 16 != 0 && bits & 256 != 0) {
            return malformed();
        }
        let flags = REGEXP_FLAGS
            .iter()
            .filter(|&&(_, bit)| bits & bit != 0)
            .map(|&(letter, _)| letter)
            .collect();
        let at = self.push(Node::RegExp { source, flags });
        self.ids[id] = Some(at);
        Ok(at)
    }

    fn map(&mut self) -> Wire<u32> {
        let id = self.new_id();
        let at = self.push(Node::Undefined);
        self.ids[id] = Some(at);
        let mut pairs = Vec::new();
        loop {
            let Some(next) = self.peek_tag() else {
                return malformed();
            };
            if next == tag::END_MAP {
                self.take_tag()?;
                break;
            }
            let key = self.object()?;
            let value = self.object()?;
            pairs.push((key, value));
        }
        if self.varint(32)? != pairs.len() as u64 * 2 {
            return malformed();
        }
        self.nodes[at as usize] = Node::Map(pairs);
        Ok(at)
    }

    fn set(&mut self) -> Wire<u32> {
        let id = self.new_id();
        let at = self.push(Node::Undefined);
        self.ids[id] = Some(at);
        let mut members = Vec::new();
        loop {
            let Some(next) = self.peek_tag() else {
                return malformed();
            };
            if next == tag::END_SET {
                self.take_tag()?;
                break;
            }
            members.push(self.object()?);
        }
        if self.varint(32)? != members.len() as u64 {
            return malformed();
        }
        self.nodes[at as usize] = Node::Set(members);
        Ok(at)
    }

    fn buffer(&mut self, tag: u8) -> Wire<u32> {
        let id = self.new_id();
        let length = self.size()?;
        let max = if tag == tag::RESIZABLE_BUFFER {
            let most = self.size()?;
            if length > most || most as u64 > crate::builtins::typed::MOST_BUFFER_BYTES {
                return malformed();
            }
            Some(most)
        } else {
            None
        };
        let bytes = self.take(length)?.to_vec();
        let at = self.push(Node::ArrayBuffer {
            bytes,
            max,
            immutable: tag == tag::IMMUTABLE_BUFFER,
        });
        self.ids[id] = Some(at);
        Ok(at)
    }

    /// A view, read once the buffer it is of has been.
    fn view(&mut self, buffer: u32) -> Wire<u32> {
        let Node::ArrayBuffer { bytes, max, .. } = &self.nodes[buffer as usize] else {
            return malformed();
        };
        let (size, resizable) = (bytes.len(), max.is_some());
        let sub = self.varint(8)? as u8;
        let offset = self.size()?;
        let length = self.size()?;
        if offset > size || length > size - offset {
            return malformed();
        }
        let flags = if self.version >= 14 {
            self.varint(32)? as u32
        } else {
            0
        };
        let id = self.new_id();
        let (tracking, backed) = (flags & 1 != 0, flags & 2 != 0);
        // The view's flags and its buffer have to agree about whether it can be resized.
        if ((backed || tracking) && !resizable) || (resizable && !backed) {
            return malformed();
        }
        let node = if sub == DATA_VIEW_TAG {
            Node::View {
                buffer,
                offset,
                length: if tracking { None } else { Some(length) },
                kind: ElementKind::Raw,
            }
        } else {
            let Some(&(_, kind)) = VIEW_TAGS.iter().find(|&&(held, _)| held == sub) else {
                return malformed();
            };
            let width = kind.width();
            if offset % width != 0 || length % width != 0 {
                return malformed();
            }
            Node::View {
                buffer,
                offset,
                length: if tracking { None } else { Some(length / width) },
                kind,
            }
        };
        let at = self.push(node);
        self.ids[id] = Some(at);
        Ok(at)
    }

    fn error(&mut self) -> Wire<u32> {
        let id = self.new_id();
        let mut sub = self.varint(8)? as u8;
        let mut name = "Error";
        if let Some(&(_, kind)) = ERROR_TAGS.iter().find(|&&(held, _)| held == sub) {
            name = kind;
            sub = self.varint(8)? as u8;
        }
        let mut message = None;
        if sub == b'm' {
            message = Some(String::from_utf8_lossy(&self.string()?).into_owned());
            sub = self.varint(8)? as u8;
        }
        let mut stack = None;
        if sub == b's' {
            stack = Some(String::from_utf8_lossy(&self.string()?).into_owned());
            sub = self.varint(8)? as u8;
        }
        let at = self.push(Node::Error {
            name: name.to_string(),
            message,
            stack,
            cause: None,
        });
        self.ids[id] = Some(at);
        if sub == b'c' {
            let cause = self.object()?;
            if let Node::Error { cause: held, .. } = &mut self.nodes[at as usize] {
                *held = Some(cause);
            }
            sub = self.varint(8)? as u8;
        }
        if sub != b'.' {
            return malformed();
        }
        Ok(at)
    }
}

/// A number as a property key, an index or else its printed name.
fn number_key(number: f64) -> Key {
    if number.fract() == 0.0 && (0.0..=4_294_967_294.0).contains(&number) {
        Key::Index(number as u32)
    } else {
        Key::Name(crate::numeric::to_string(number).into_bytes())
    }
}

/// A string as a property key, an index where it spells one in shortest form.
fn string_key(text: &[u8]) -> Key {
    let digits = !text.is_empty() && text.len() <= 10 && text.iter().all(u8::is_ascii_digit);
    if digits && (text == b"0" || text[0] != b'0') {
        let value = text
            .iter()
            .fold(0u64, |all, &digit| all * 10 + u64::from(digit - b'0'));
        if value <= 4_294_967_294 {
            return Key::Index(value as u32);
        }
    }
    Key::Name(text.to_vec())
}

/// The UTF-16 units of WTF-8, a malformed byte becoming one replacement character.
///
/// The engine never makes one, and a hand-made host graph is not worth a panic.
fn wtf8_to_units(bytes: &[u8]) -> Vec<u16> {
    let mut units = Vec::with_capacity(bytes.len());
    let mut at = 0;
    while at < bytes.len() {
        let first = bytes[at];
        let (length, mut point) = match first {
            0x00..=0x7f => (1, u32::from(first)),
            0xc2..=0xdf => (2, u32::from(first & 0x1f)),
            0xe0..=0xef => (3, u32::from(first & 0x0f)),
            0xf0..=0xf4 => (4, u32::from(first & 0x07)),
            _ => {
                units.push(0xfffd);
                at += 1;
                continue;
            }
        };
        let tail = bytes.get(at + 1..at + length);
        if length > 1 && !tail.is_some_and(|tail| tail.iter().all(|&byte| byte & 0xc0 == 0x80)) {
            units.push(0xfffd);
            at += 1;
            continue;
        }
        for &byte in tail.unwrap_or_default() {
            point = (point << 6) | u32::from(byte & 0x3f);
        }
        at += length;
        match char::from_u32(point) {
            Some(letter) => {
                let mut pair = [0u16; 2];
                units.extend_from_slice(letter.encode_utf16(&mut pair));
            }
            // A lone surrogate, which WTF-8 keeps as the three bytes UTF-8 would not allow.
            None if (0xd800..=0xdfff).contains(&point) => units.push(point as u16),
            None => units.push(0xfffd),
        }
    }
    units
}

/// WTF-8 for UTF-16 units, a pair as one character, a lone surrogate as three bytes.
fn units_to_wtf8(units: &[u16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(units.len());
    let mut at = 0;
    while at < units.len() {
        let unit = u32::from(units[at]);
        at += 1;
        let point = if (0xd800..0xdc00).contains(&unit)
            && units
                .get(at)
                .is_some_and(|low| (0xdc00..0xe000).contains(low))
        {
            let low = u32::from(units[at]);
            at += 1;
            0x10000 + ((unit - 0xd800) << 10) + (low - 0xdc00)
        } else {
            unit
        };
        match point {
            0..=0x7f => out.push(point as u8),
            0x80..=0x7ff => {
                out.extend_from_slice(&[0xc0 | (point >> 6) as u8, 0x80 | (point & 0x3f) as u8]);
            }
            0x800..=0xffff => out.extend_from_slice(&[
                0xe0 | (point >> 12) as u8,
                0x80 | ((point >> 6) & 0x3f) as u8,
                0x80 | (point & 0x3f) as u8,
            ]),
            _ => out.extend_from_slice(&[
                0xf0 | (point >> 18) as u8,
                0x80 | ((point >> 12) & 0x3f) as u8,
                0x80 | ((point >> 6) & 0x3f) as u8,
                0x80 | (point & 0x3f) as u8,
            ]),
        }
    }
    out
}

/// The sign and the eight-byte words, least first, of the number decimal text spells.
///
/// `None` for text that is not one.
fn parse_decimal(text: &str) -> Option<(bool, Vec<u64>)> {
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text.strip_prefix('+').unwrap_or(text)),
    };
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let mut limbs: Vec<u64> = Vec::new();
    for chunk in digits.as_bytes().chunks(19) {
        let scale = 10u64.pow(chunk.len() as u32);
        let mut carry = chunk
            .iter()
            .fold(0u64, |all, &digit| all * 10 + u64::from(digit - b'0'));
        for limb in &mut limbs {
            let product = u128::from(*limb) * u128::from(scale) + u128::from(carry);
            *limb = product as u64;
            carry = (product >> 64) as u64;
        }
        if carry > 0 {
            limbs.push(carry);
        }
    }
    Some((negative && !limbs.is_empty(), limbs))
}

/// The decimal text of a number, the inverse of [`parse_decimal`].
fn format_decimal(negative: bool, mut limbs: Vec<u64>) -> String {
    const CHUNK: u64 = 10_000_000_000_000_000_000;
    if limbs.is_empty() {
        return "0".to_string();
    }
    let mut chunks = Vec::new();
    while !limbs.is_empty() {
        let mut remainder = 0u64;
        for limb in limbs.iter_mut().rev() {
            let whole = (u128::from(remainder) << 64) | u128::from(*limb);
            *limb = (whole / u128::from(CHUNK)) as u64;
            remainder = (whole % u128::from(CHUNK)) as u64;
        }
        chunks.push(remainder);
        while limbs.last() == Some(&0) {
            limbs.pop();
        }
    }
    let mut text = String::new();
    if negative {
        text.push('-');
    }
    for (index, chunk) in chunks.iter().rev().enumerate() {
        if index == 0 {
            text.push_str(&chunk.to_string());
        } else {
            write!(text, "{chunk:019}").expect("a String takes every write");
        }
    }
    text
}

/// Values as structured clone bytes.
impl crate::Engine {
    /// A value as the format's bytes, the shell's `d8.serializer.serialize`.
    ///
    /// [`Api::serialize`] then [`write()`], with the format's wording for what cannot be
    /// done.
    ///
    /// # Errors
    /// An `Error` with the `DataCloneError` text, `#<Promise> could not be cloned.` and its kin,
    /// for a value the format cannot carry. A `RangeError` for one nested too deeply. And whatever
    /// a getter on the way throws.
    ///
    /// [`Api::serialize`]: crate::Api::serialize
    pub fn serialize_to_bytes(&mut self, value: crate::Value) -> crate::JsResult<Vec<u8>> {
        self.door(value);
        let graph = self.serialize_as(value, &[], true)?;
        write_within(&graph, self.memory_budget()).map_err(|error| self.wire_error(&error))
    }

    /// A value out of the format's bytes, [`read`] and then [`Self::deserialize`].
    ///
    /// # Errors
    /// An `Error` saying `Unable to deserialize cloned data.`, or, for a stream whose version is
    /// not readable, that it is not. A `RangeError` for one nested too deeply. A `SyntaxError` for
    /// a `RegExp` whose pattern is not one.
    pub fn deserialize_from_bytes(&mut self, bytes: &[u8]) -> crate::JsResult<crate::Value> {
        let graph = read(bytes).map_err(|error| self.wire_error(&error))?;
        self.deserialize(graph)
    }

    /// The bytes of an unshared `ArrayBuffer`, for a shell to hand back.
    ///
    /// See [`Self::deserialize_from_bytes`]. `None` for anything else, a view included.
    #[must_use]
    pub fn array_buffer_bytes(&self, value: crate::Value) -> Option<Vec<u8>> {
        if !self.admits(value) {
            return None;
        }
        let index = crate::builtins::typed::buffer_index(self, value)?;
        let buffer = self.buffer(index).filter(|buffer| !buffer.shared)?;
        Some(if buffer.detached {
            Vec::new()
        } else {
            buffer.bytes.slice(0, buffer.bytes.len())
        })
    }

    /// A buffer's bytes, or a view's part of them, as a shell writes them.
    ///
    /// `None` for anything else.
    #[must_use]
    pub fn buffer_or_view_bytes(&self, value: crate::Value) -> Option<Vec<u8>> {
        use crate::heap::object::ObjectData;
        // A freed handle or another engine's names no cell of this one's to read.
        if !value.is_object() || !self.admits(value) {
            return None;
        }
        let object = crate::heap::object::ObjectId::from_raw(value.as_handle());
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        match self.internals.get(index as usize)? {
            crate::heap::table::Internal::Buffer(buffer) => {
                Some(buffer.bytes.slice(0, buffer.bytes.len()))
            }
            crate::heap::table::Internal::View(_) | crate::heap::table::Internal::OwnView(_) => {
                let view = self.view_slot(index)?;
                let held = self.buffer(view.buffer)?;
                let total = held.bytes.len();
                let end = view
                    .length
                    .map_or(total, |length| view.offset + length * view.kind.width())
                    .min(total);
                Some(held.bytes.slice(view.offset.min(end), end))
            }
            _ => None,
        }
    }

    /// Whether a value is a buffer or a view, and whether it holds shared memory.
    ///
    /// `Some(true)` for shared memory, which Web IDL's `BufferSource` refuses and
    /// `AllowSharedBufferSource` takes, `Some(false)` for other buffers and views, else `None`.
    #[must_use]
    pub fn buffer_source_shared(&self, value: crate::Value) -> Option<bool> {
        use crate::heap::object::ObjectData;
        // A freed handle or another engine's names no cell of this one's to read.
        if !value.is_object() || !self.admits(value) {
            return None;
        }
        let object = crate::heap::object::ObjectId::from_raw(value.as_handle());
        let ObjectData::Internal(index) = *self.objects.get(object).data() else {
            return None;
        };
        match self.internals.get(index as usize)? {
            crate::heap::table::Internal::Buffer(buffer) => Some(buffer.shared),
            crate::heap::table::Internal::View(_) | crate::heap::table::Internal::OwnView(_) => {
                self.view_slot(index)
                    .and_then(|view| self.buffer(view.buffer))
                    .map(|buffer| buffer.shared)
            }
            _ => None,
        }
    }

    /// A failure to write or read as the error a program sees.
    fn wire_error(&mut self, error: &WireError) -> crate::Value {
        if error.is_too_deep() {
            self.stack_overflow()
        } else {
            self.plain_error(&error.to_string())
        }
    }
}
