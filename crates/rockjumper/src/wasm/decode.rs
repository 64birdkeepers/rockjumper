// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The binary format, bytes in, a module out, checked as it is read.
//!
//! Sections are checked in order, so the first fault is reported where it was found, in the wording
//! test suites compare, and function bodies are left to [`validate`]. The specification is
//! kept where it differs from common practice. Every read past the end is reported, never a panic.
//!
//! [`validate`]: super::validate

use super::types::{
    CompositeType, ExternType, FieldType, FuncType, GlobalType, HeapType, Limits, MAX_PAGES_32,
    MAX_PAGES_64, MAX_TABLE_ENTRIES, MemType, RecGroup, RefType, StorageType, StructType, SubType,
    TableType, TagType, ValType,
};
use super::validate::Context;

/// What went wrong, and where.
///
/// The text is what a program reads off the `CompileError` and what tests compare. The place is an
/// offset into the module's bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Error {
    pub message: String,
    pub at: usize,
}

impl Error {
    pub(crate) fn new(message: impl Into<String>, at: usize) -> Self {
        Self {
            message: message.into(),
            at,
        }
    }
}

impl std::fmt::Display for Error {
    /// The message, and where in the module's bytes it happened.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} @+{}", self.message, self.at)
    }
}

pub(crate) type Result<T> = std::result::Result<T, Error>;

/// A failure at `at`, as a `Result`.
pub(crate) fn fail<T>(at: usize, message: impl Into<String>) -> Result<T> {
    Err(Error::new(message, at))
}

/// The plural of what a count counts, `1 entry`, `2 entries`, `1 memory`, `0 memories`.
fn entries(count: usize) -> &'static str {
    if count == 1 { "y" } else { "ies" }
}

/// A cursor over a module's bytes, positions being offsets into the whole module.
///
/// A section, body or constant expression is read through a reader ending where it does.
#[derive(Debug)]
pub(crate) struct Reader<'a> {
    pub(crate) bytes: &'a [u8],
    pub(crate) at: usize,
}

impl<'a> Reader<'a> {
    /// A reader of `bytes[start..end]` that counts from the start of `bytes`.
    #[must_use]
    pub(crate) fn within(bytes: &'a [u8], start: usize, end: usize) -> Self {
        Self {
            bytes: &bytes[..end],
            at: start,
        }
    }

    pub(crate) fn error<T>(&self, message: impl Into<String>) -> Result<T> {
        fail(self.at, message)
    }

    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.at >= self.bytes.len()
    }

    #[must_use]
    pub(crate) fn left(&self) -> usize {
        self.bytes.len() - self.at.min(self.bytes.len())
    }

    pub(crate) fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    /// A byte.
    pub(crate) fn u8(&mut self) -> Result<u8> {
        match self.bytes.get(self.at) {
            Some(&byte) => {
                self.at += 1;
                Ok(byte)
            }
            None => self.error("expected 1 bytes, fell off end"),
        }
    }

    /// The byte at the cursor, not taken, the error naming the item.
    pub(crate) fn next_u8(&self, name: &str) -> Result<u8> {
        match self.peek() {
            Some(byte) => Ok(byte),
            None => self.error(name),
        }
    }

    /// `count` bytes.
    pub(crate) fn bytes(&mut self, count: usize) -> Result<&'a [u8]> {
        if self.left() < count {
            return self.error(format!("expected {count} bytes, fell off end"));
        }
        let taken = &self.bytes[self.at..self.at + count];
        self.at += count;
        Ok(taken)
    }

    /// A LEB128 of at most `bits` bits, refused.
    ///
    /// The common one-byte case is taken inline, the rest go to [`Self::leb_long`].
    #[inline]
    fn leb(&mut self, name: &str, bits: u32, signed: bool) -> Result<u64> {
        if let Some(&byte) = self.bytes.get(self.at)
            && byte < 0x80
        {
            self.at += 1;
            let value = u64::from(byte);
            return Ok(if signed && byte & 0x40 != 0 {
                value | u64::MAX << 7
            } else {
                value
            });
        }
        self.leb_long(name, bits, signed)
    }

    /// [`Self::leb`] past its first byte, or with none.
    #[inline(never)]
    fn leb_long(&mut self, name: &str, bits: u32, signed: bool) -> Result<u64> {
        let longest = bits.div_ceil(7);
        let mut result: u64 = 0;
        for index in 0..longest {
            let at = self.at;
            let Some(&byte) = self.bytes.get(at) else {
                return fail(at, format!("reached end while decoding {name}"));
            };
            self.at += 1;
            let shift = 7 * index;
            if shift < 64 {
                result |= u64::from(byte & 0x7f) << shift;
            }
            let last = index == longest - 1;
            if byte & 0x80 != 0 {
                if last {
                    return fail(at, format!("length overflow while decoding {name}"));
                }
                continue;
            }
            if last {
                // The bits of the last byte past the width, zero for an unsigned number, the sign
                // extended for a signed one.
                let extra = bits - 7 * (longest - 1);
                let unchecked = extra - u32::from(signed);
                let checked = byte & (0xffu8 << unchecked);
                let extended = 0x7f & (0xffu8 << unchecked);
                if checked != 0 && !(signed && checked == extended) {
                    return fail(at, "extra bits in varint");
                }
            }
            let width = shift + 7;
            if signed && width < 64 && byte & 0x40 != 0 {
                result |= u64::MAX << width;
            }
            return Ok(result);
        }
        unreachable!("the last byte returns")
    }

    #[inline]
    pub(crate) fn u32(&mut self, name: &str) -> Result<u32> {
        Ok(self.leb(name, 32, false)? as u32)
    }

    #[inline]
    pub(crate) fn u64(&mut self, name: &str) -> Result<u64> {
        self.leb(name, 64, false)
    }

    #[inline]
    pub(crate) fn i32(&mut self, name: &str) -> Result<i32> {
        Ok(self.leb(name, 32, true)? as i32)
    }

    #[inline]
    pub(crate) fn i64(&mut self, name: &str) -> Result<i64> {
        Ok(self.leb(name, 64, true)? as i64)
    }

    /// A signed 33-bit number, as heap types and block types are written.
    #[inline]
    pub(crate) fn i33(&mut self, name: &str) -> Result<i64> {
        Ok(self.leb(name, 33, true)? as i64)
    }

    /// Four bytes as a little-endian number.
    pub(crate) fn fixed32(&mut self, name: &str) -> Result<u32> {
        if self.left() < 4 {
            return self.error(name);
        }
        let bytes = self.bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Eight bytes, the same way.
    pub(crate) fn fixed64(&mut self, name: &str) -> Result<u64> {
        if self.left() < 8 {
            return self.error(name);
        }
        let mut eight = [0u8; 8];
        eight.copy_from_slice(self.bytes(8)?);
        Ok(u64::from_le_bytes(eight))
    }

    /// Room for `count` items read from here, at most one an unread byte, since each takes one.
    ///
    /// So a count a few bytes claim makes no allocation of its size before the bytes run out.
    #[must_use]
    pub(crate) fn room_for(&self, count: u32) -> usize {
        (count as usize).min(self.left())
    }

    /// A count, and the refusal of one past what is taken.
    pub(crate) fn count(&mut self, name: &str, most: usize) -> Result<u32> {
        let at = self.at;
        let count = self.u32(name)?;
        if count as usize > most {
            return fail(
                at,
                format!("{name} of {count} exceeds internal limit of {most}"),
            );
        }
        Ok(count)
    }

    /// A name, a length and that many bytes, which must be UTF-8 (`consume_utf8_string`).
    pub(crate) fn string(&mut self, name: &str) -> Result<String> {
        let length = self.u32("length")? as usize;
        let at = self.at;
        let bytes = self.bytes(length)?;
        match std::str::from_utf8(bytes) {
            Ok(text) if fits_a_string(text) => Ok(text.to_string()),
            Ok(_) => fail(at, format!("{name}: longer than a string may be")),
            Err(_) => fail(at, format!("{name}: no valid UTF-8 string")),
        }
    }

    /// A value type, `types` bounding the indices it may name (`read_value_type`).
    pub(crate) fn value_type(&mut self, types: usize) -> Result<ValType> {
        let at = self.at;
        let kind = self.value_type_unchecked()?;
        if let ValType::Ref(reference) = kind {
            in_bounds(reference.heap, types, at)?;
        }
        Ok(kind)
    }

    /// A value type, its index not yet checked against the module's types (`read_value_type`).
    pub(crate) fn value_type_unchecked(&mut self) -> Result<ValType> {
        let at = self.at;
        let code = self.next_u8("value type opcode")?;
        let kind = match code {
            0x7f => ValType::I32,
            0x7e => ValType::I64,
            0x7d => ValType::F32,
            0x7c => ValType::F64,
            0x7b => ValType::V128,
            0x64 | 0x63 => {
                self.at += 1;
                let heap = self.heap_type_unchecked()?;
                return Ok(ValType::Ref(RefType {
                    nullable: code == 0x63,
                    heap,
                }));
            }
            _ => match (shorthand(code), unshipped(code)) {
                (Some(heap), _) => ValType::Ref(RefType {
                    nullable: true,
                    heap,
                }),
                // A continuation is named as it is. The rest of the proposals' types with `ref`.
                (None, Some((name @ ("cont" | "nocont"), proposal))) => {
                    return fail(
                        at,
                        format!(
                            "invalid value type '{name}' (the {proposal} proposal is not supported)"
                        ),
                    );
                }
                // The exact and shared prefixes are not types in their own right.
                (None, Some((name, proposal))) if !matches!(code, 0x62 | 0x65) => {
                    return fail(
                        at,
                        format!(
                            "invalid value type '{name}ref' (the {proposal} proposal is not supported)"
                        ),
                    );
                }
                (None, _) => return fail(at, format!("invalid value type {code:#x}")),
            },
        };
        self.at += 1;
        Ok(kind)
    }

    /// A heap type, abstract or a definition's index not yet checked (`read_heap_type`).
    pub(crate) fn heap_type_unchecked(&mut self) -> Result<HeapType> {
        let at = self.at;
        let code = self.i33("heap type")?;
        if code < 0 {
            // An abstract type is written in one byte. Its code is the byte's low seven bits.
            let byte = (code as u8) & 0x7f;
            if code < -64 {
                return fail(at, format!("Unknown heap type {code}"));
            }
            if let Some(heap) = shorthand(byte) {
                return Ok(heap);
            }
            return match unshipped(byte) {
                Some((_, proposal)) if byte == 0x65 => fail(
                    at,
                    format!("invalid heap type 0x65 (the {proposal} proposal is not supported)"),
                ),
                Some((name, proposal)) => fail(
                    at,
                    format!(
                        "invalid heap type '{name}' (the {proposal} proposal is not supported)"
                    ),
                ),
                None => fail(at, format!("Unknown heap type {code}")),
            };
        }
        let index = code as u32;
        if index as usize >= limits::TYPES {
            let most = limits::TYPES;
            return fail(
                at,
                format!(
                    "Type index {index} is greater than the maximum number {most} of type definitions supported by rockjumper"
                ),
            );
        }
        Ok(HeapType::Concrete(index))
    }
}

/// A heap type naming a definition must name one of `types`, else refused at `at`.
pub(crate) fn in_bounds(heap: HeapType, types: usize, at: usize) -> Result<()> {
    match heap {
        HeapType::Concrete(index) if index as usize >= types => {
            fail(at, format!("Type index {index} is out of bounds"))
        }
        _ => Ok(()),
    }
}

/// The type an unshipped proposal's code names, and the proposal.
const fn unshipped(code: u8) -> Option<(&'static str, &'static str)> {
    Some(match code {
        0x67 => ("string", "stringref"),
        0x66 => ("stringview_wtf8", "stringref"),
        0x60 => ("stringview_wtf16", "stringref"),
        0x61 => ("stringview_iter", "stringref"),
        0x68 => ("cont", "stack switching"),
        0x75 => ("nocont", "stack switching"),
        0x5c => ("waitqueue", "shared-everything threads"),
        0x5b => ("nowaitqueue", "shared-everything threads"),
        0x62 => ("exact", "custom descriptors"),
        0x65 => ("shared", "shared-everything threads"),
        _ => return None,
    })
}

/// The abstract heap type a one-byte code names, nullable as a value type.
const fn shorthand(code: u8) -> Option<HeapType> {
    Some(match code {
        0x74 => HeapType::NoExn,
        0x73 => HeapType::NoFunc,
        0x72 => HeapType::NoExtern,
        0x71 => HeapType::None,
        0x70 => HeapType::Func,
        0x6f => HeapType::Extern,
        0x6e => HeapType::Any,
        0x6d => HeapType::Eq,
        0x6c => HeapType::I31,
        0x6b => HeapType::Struct,
        0x6a => HeapType::Array,
        0x69 => HeapType::Exn,
        _ => return None,
    })
}

/// A decoded module, everything the binary said, its structure checked.
#[derive(Debug, Default)]
pub(crate) struct Module {
    /// Every type definition, in the flat index space the whole module refers to.
    pub types: Vec<SubType>,
    /// The recursion groups the types came in, deciding type equality.
    pub groups: Vec<RecGroup>,
    pub imports: Vec<Import>,
    /// The type index of each function this module defines, imports excluded.
    pub(crate) funcs: Vec<u32>,
    pub tables: Vec<Table>,
    pub memories: Vec<MemType>,
    pub globals: Vec<Global>,
    pub tags: Vec<TagType>,
    pub exports: Vec<Export>,
    pub start: Option<u32>,
    pub(crate) elems: Vec<Elem>,
    pub(crate) datas: Vec<Data>,
    /// Where each defined function's body is in the original bytes.
    pub bodies: Vec<Body>,
    /// What the data-count section said, which a body needs before the data section is read.
    pub(crate) data_count: Option<u32>,
    /// Whether code and data sections came, for checking counts declared elsewhere.
    pub(crate) has_code: bool,
    pub(crate) has_data: bool,
    /// How many functions of each kind were imported, to resolve indices directly.
    pub(crate) imported_funcs: Vec<u32>,
    pub(crate) imported_tables: Vec<TableType>,
    pub(crate) imported_memories: Vec<MemType>,
    pub(crate) imported_globals: Vec<GlobalType>,
    pub(crate) imported_tags: Vec<TagType>,
    /// Every function index made referenceable outside bodies, which `ref.func` may name.
    pub(crate) declared_funcs: std::collections::HashSet<u32>,
    /// The names a name section gave, for error messages and stack traces.
    pub names: Names,
    /// Every custom section in order, its name and contents.
    ///
    /// What `WebAssembly.Module.customSections` hands back.
    pub customs: Vec<(String, Box<[u8]>)>,
}

/// What the optional name section said. Custom, and therefore never a reason to refuse a module.
#[derive(Debug, Default)]
pub(crate) struct Names {
    pub module: Option<String>,
    pub(crate) funcs: std::collections::HashMap<u32, String>,
}

#[derive(Debug)]
pub(crate) struct Import {
    pub module: String,
    pub name: String,
    pub kind: ExternType,
    /// Where the import begins in the module's bytes, for its errors.
    pub at: usize,
}

#[derive(Debug)]
pub(crate) struct Table {
    pub kind: TableType,
    /// How a non-nullable table is filled, a constant expression instead of the implicit null.
    pub init: Option<ConstExpr>,
}

#[derive(Debug)]
pub(crate) struct Global {
    pub kind: GlobalType,
    pub init: ConstExpr,
}

#[derive(Debug)]
pub(crate) struct Export {
    pub name: String,
    pub kind: ExportKind,
    pub index: u32,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ExportKind {
    Func,
    Table,
    Memory,
    Global,
    Tag,
}

impl ExportKind {
    /// What the kind is called in a message.
    #[must_use]
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::Func => "function",
            Self::Table => "table",
            Self::Memory => "memory",
            Self::Global => "global",
            Self::Tag => "tag",
        }
    }
}

/// An element segment, references to put in a table, or to keep for `table.init`.
#[derive(Debug)]
pub(crate) struct Elem {
    pub element: RefType,
    pub items: Vec<ConstExpr>,
    pub mode: ElemMode,
}

#[derive(Debug)]
pub(crate) enum ElemMode {
    Passive,
    Declarative,
    Active { table: u32, offset: ConstExpr },
}

/// A data segment, bytes to put in a memory, or to keep for `memory.init`.
#[derive(Debug)]
pub(crate) struct Data {
    pub bytes: Vec<u8>,
    pub mode: DataMode,
}

#[derive(Debug)]
pub(crate) enum DataMode {
    Passive,
    Active { memory: u32, offset: ConstExpr },
}

/// One function body, still as bytes, decoded, validated and lowered in one pass later.
#[derive(Debug)]
pub(crate) struct Body {
    /// Where the body starts in the module's bytes, past its own size prefix.
    pub at: usize,
    pub end: usize,
}

/// A constant expression, as the format's small list of instructions.
///
/// A list, since extended constants allow arithmetic and `global.get` resolves only at
/// instantiation.
#[derive(Clone, Debug, Default)]
pub(crate) struct ConstExpr {
    pub ops: Vec<ConstOp>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ConstOp {
    I32(i32),
    I64(i64),
    F32(u32),
    F64(u64),
    V128(u128),
    RefNull,
    RefFunc(u32),
    GlobalGet(u32),
    I32Add,
    I32Sub,
    I32Mul,
    I64Add,
    I64Sub,
    I64Mul,
    /// The garbage-collected types are constructible in a constant expression.
    RefI31,
    StructNew(u32),
    StructNewDefault(u32),
    ArrayNew(u32),
    ArrayNewDefault(u32),
    ArrayNewFixed(u32, u32),
    /// `any.convert_extern`, a host value boxed into the internal world.
    AnyConvertExtern,
    /// `extern.convert_any`, the box taken off again.
    ExternConvertAny,
}

/// The JS API's module limits, refused with a `CompileError`.
pub(crate) mod limits {
    pub(crate) const MODULE_SIZE: usize = 1 << 30;
    pub(crate) const TYPES: usize = 1_000_000;
    pub(crate) const SUBTYPE_DEPTH: u32 = 63;
    pub(crate) const FUNCTIONS: usize = 1_000_000;
    pub(crate) const IMPORTS: usize = 1_000_000;
    pub(crate) const EXPORTS: usize = 1_000_000;
    pub(crate) const GLOBALS: usize = 1_000_000;
    pub(crate) const TAGS: usize = 1_000_000;
    pub(crate) const DATA_SEGMENTS: usize = 100_000;
    pub(crate) const TABLES: usize = 100_000;
    pub(crate) const MEMORIES: usize = 100_000;
    /// The most entries an element segment, and the element section, may have.
    pub(crate) const TABLE_INIT_ENTRIES: usize = 10_000_000;
    /// The most pages a 64-bit memory may have while it runs, sixteen gigabytes.
    ///
    /// The declared cap of 2³⁷ − 1 pages is left to the allocation, which refuses sooner.
    pub(crate) const MEMORY64_PAGES: u64 = 262_144;
    pub(crate) const PARAMS: usize = 1_000;
    pub(crate) const RESULTS: usize = 1_000;
    pub(crate) const BODY_SIZE: usize = 7_654_321;
    pub(crate) const LOCALS: u64 = 50_000;
    pub(crate) const STRUCT_FIELDS: usize = 10_000;
    pub(crate) const ARRAY_NEW_FIXED: u32 = 10_000;
    pub(crate) const BR_TABLE_SIZE: usize = 65_520;
    /// The most entries a table may have, refused with a `RangeError` at instantiation.
    pub(crate) const TABLE_SIZE: u64 = 10_000_000;

    // The four limits a command line may lower, passed on as `ROCKJUMPER_WASM_MAX_MODULE_SIZE` and
    // kin, each read once.

    /// A flag's number, `None` when not given or when diagnostic switches are not read.
    #[inline(always)]
    fn flag(name: &str, held: &'static std::sync::OnceLock<Option<u64>>) -> Option<u64> {
        if !crate::switches::DIAGNOSTICS {
            return None;
        }
        *held.get_or_init(|| {
            crate::switches::env_text(name)
                .ok()
                .and_then(|text| text.trim().parse().ok())
        })
    }

    /// The most bytes a module may have (`max_module_size`), held between sixteen and a gigabyte.
    pub(crate) fn module_size() -> usize {
        module_size_flag().map_or(MODULE_SIZE, |most| {
            usize::try_from(most)
                .unwrap_or(usize::MAX)
                .clamp(16, MODULE_SIZE)
        })
    }

    /// `--wasm-max-module-size` as given, for the test natives.
    pub(crate) fn module_size_flag() -> Option<u64> {
        static HELD: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        flag("ROCKJUMPER_WASM_MAX_MODULE_SIZE", &HELD)
    }

    /// The most functions a module may declare (`max_wasm_functions`).
    pub(crate) fn functions() -> usize {
        static HELD: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        flag("ROCKJUMPER_WASM_MAX_FUNCTIONS", &HELD).map_or(FUNCTIONS, |most| {
            usize::try_from(most).unwrap_or(usize::MAX)
        })
    }

    /// The most entries a table may have (`max_table_size`), the flag, no more than ten million.
    pub(crate) fn table_size() -> u64 {
        static HELD: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        flag("ROCKJUMPER_WASM_MAX_TABLE_SIZE", &HELD)
            .map_or(TABLE_SIZE, |most| most.min(TABLE_SIZE))
    }

    /// The most pages a memory may have while it runs (`max_mem32_pages`, `max_mem64_pages`).
    pub(crate) fn memory_pages(wide: bool) -> u64 {
        static HELD: std::sync::OnceLock<Option<u64>> = std::sync::OnceLock::new();
        let ceiling = if wide {
            MEMORY64_PAGES
        } else {
            super::MAX_PAGES_32
        };
        flag("ROCKJUMPER_WASM_MAX_MEM_PAGES", &HELD).map_or(ceiling, |most| most.min(ceiling))
    }
}

/// A section's name, as a message writes it.
const fn section_name(id: u8) -> &'static str {
    match id {
        1 => "Type",
        2 => "Import",
        3 => "Function",
        4 => "Table",
        5 => "Memory",
        6 => "Global",
        7 => "Export",
        8 => "Start",
        9 => "Element",
        10 => "Code",
        11 => "Data",
        12 => "DataCount",
        13 => "Tag",
        14 => "StringRef",
        // A custom section is V8's unknown one, any other code one it has no name for.
        0 => "Unknown",
        _ => "<unknown>",
    }
}

/// The section codes, by name.
mod section {
    pub(super) const ELEMENT: u8 = 9;
    pub(super) const CODE: u8 = 10;
    pub(super) const MEMORY: u8 = 5;
    pub(super) const GLOBAL: u8 = 6;
    pub(super) const DATA_COUNT: u8 = 12;
    pub(super) const STRING_REF: u8 = 14;
}

/// The module size limit, checked before any byte is read, refused at offset 0.
///
/// The streaming entry points ask it of bodies too large to copy.
pub(crate) fn size_check(length: usize) -> Result<()> {
    if length > limits::module_size() {
        return fail(
            0,
            format!(
                "size > maximum module size ({}): {length}",
                limits::module_size()
            ),
        );
    }
    Ok(())
}

/// Decodes a module and checks its structure, numbering recursion groups where `canonicalize`.
///
/// Answers the module and the canonical number of each of its types.
///
/// # Errors
/// The first thing the bytes got wrong, with the offset it was found at.
pub(crate) fn module(
    bytes: &[u8],
    canonicalize: &mut dyn FnMut(&RecGroup, &[u32]) -> u32,
) -> Result<(Module, Vec<u32>)> {
    size_check(bytes.len())?;
    let mut decoder = Decoder {
        bytes,
        module: Module::default(),
        canonical: Vec::new(),
        canonicalize,
        next_ordered: 1,
        seen_unordered: 0,
        end: 8,
        seen_name: false,
    };
    decoder.header()?;
    let mut at = 8;
    while at < bytes.len() {
        at = decoder.section(at)?;
    }
    decoder.finish()?;
    Ok((decoder.module, decoder.canonical))
}

/// The state of one module being read.
struct Decoder<'a, 'c> {
    bytes: &'a [u8],
    module: Module,
    canonical: Vec<u32>,
    canonicalize: &'c mut dyn FnMut(&RecGroup, &[u32]) -> u32,
    /// The code of the first ordered section that may still come (`next_ordered_section_`).
    next_ordered: u8,
    /// The unordered sections seen so far, a bit each.
    seen_unordered: u32,
    /// Where the last section read ends, for checks made once all are read.
    end: usize,
    /// Whether a name section has been read, only the first is.
    seen_name: bool,
}

impl Decoder<'_, '_> {
    /// What the module's bytes may refer to now, the definitions read so far.
    fn context(&self) -> Context<'_> {
        Context::new(&self.module, &self.canonical)
    }

    /// The magic word and the version (`DecodeModuleHeader`).
    fn header(&self) -> Result<()> {
        let found = |at: usize| {
            self.bytes[at..at + 4]
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        if self.bytes.len() < 4 {
            return fail(0, "expected 4 bytes, fell off end");
        }
        if self.bytes[..4] != [0x00, 0x61, 0x73, 0x6d] {
            return fail(
                0,
                format!("expected magic word 00 61 73 6d, found {}", found(0)),
            );
        }
        if self.bytes.len() < 8 {
            return fail(4, "expected 4 bytes, fell off end");
        }
        if self.bytes[4..8] != [0x01, 0x00, 0x00, 0x00] {
            return fail(
                4,
                format!("expected version 01 00 00 00, found {}", found(4)),
            );
        }
        Ok(())
    }

    /// One section from `at`, answering the next.
    fn section(&mut self, at: usize) -> Result<usize> {
        let mut reader = Reader::within(self.bytes, at, self.bytes.len());
        let code = reader.u8()?;
        let length = reader.u32("section length")? as usize;
        let start = reader.at;
        if length > reader.left() {
            let (name, left) = (section_name(code), reader.left());
            return fail(
                at,
                format!(
                    "section (code {code}, \"{name}\") extends past end of the module (length {length}, remaining bytes {left})"
                ),
            );
        }
        let end = start + length;
        if code == 0 {
            self.custom(start, end)?;
            return Ok(end);
        }
        if code > section::STRING_REF {
            return fail(start, format!("unknown section code #0x{code:02x}"));
        }
        self.order(code, start)?;
        let mut reader = Reader::within(self.bytes, start, end);
        match code {
            1 => self.types(&mut reader)?,
            2 => self.imports(&mut reader)?,
            3 => self.functions(&mut reader)?,
            4 => self.tables(&mut reader)?,
            5 => self.memories(&mut reader)?,
            6 => self.globals(&mut reader)?,
            7 => self.exports(&mut reader)?,
            8 => self.start(&mut reader)?,
            9 => self.elements(&mut reader)?,
            10 => self.code(&mut reader)?,
            11 => self.data(&mut reader)?,
            12 => {
                self.module.data_count =
                    Some(reader.count("data segments count", limits::DATA_SEGMENTS)?);
            }
            13 => self.tags(&mut reader)?,
            _ => {
                return fail(
                    start,
                    "unexpected section <StringRef> (the stringref proposal is not supported)",
                );
            }
        }
        if reader.at != end {
            let decoded = reader.at - start;
            return reader.error(format!("section was shorter than expected size ({length} bytes expected, {decoded} decoded)"));
        }
        self.end = end;
        Ok(end)
    }

    /// Whether a section may come where it did (`CheckSectionOrder`), each once in order.
    fn order(&mut self, code: u8, at: usize) -> Result<()> {
        if code < section::DATA_COUNT {
            if code < self.next_ordered {
                return fail(at, format!("unexpected section <{}>", section_name(code)));
            }
            self.next_ordered = code + 1;
            return Ok(());
        }
        if self.seen_unordered & (1 << code) != 0 {
            return fail(
                at,
                format!("Multiple {} sections not allowed", section_name(code)),
            );
        }
        self.seen_unordered |= 1 << code;
        let (before, after) = match code {
            section::DATA_COUNT => (section::ELEMENT, section::CODE),
            _ => (section::MEMORY, section::GLOBAL),
        };
        if self.next_ordered > after {
            return fail(
                at,
                format!(
                    "The {} section must appear before the {} section",
                    section_name(code),
                    section_name(after)
                ),
            );
        }
        self.next_ordered = self.next_ordered.max(before + 1);
        Ok(())
    }

    /// A custom section, its UTF-8 name and contents, kept, the name section read leniently.
    fn custom(&mut self, start: usize, end: usize) -> Result<()> {
        let mut reader = Reader::within(self.bytes, start, end);
        let name = reader.string("section name")?;
        let payload = &self.bytes[reader.at..end];
        if name == "name" && !self.seen_name {
            self.seen_name = true;
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a malformed name section is ignored, as the specification says of custom sections"
            )]
            let _ = name_section(&mut reader, &mut self.module);
        }
        self.module.customs.push((name, payload.into()));
        Ok(())
    }

    /// The checks made once every section has been read (`CheckMismatchedCounts`).
    fn finish(&self) -> Result<()> {
        if !self.module.funcs.is_empty() && !self.module.has_code {
            return fail(
                self.end,
                format!(
                    "function count is {}, but code section is absent",
                    self.module.funcs.len()
                ),
            );
        }
        if let Some(declared) = self.module.data_count
            && !self.module.has_data
            && declared != 0
        {
            return fail(
                self.end,
                format!("data segments count 0 mismatch ({declared} expected)"),
            );
        }
        Ok(())
    }

    fn types(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("types count", limits::TYPES)?;
        for _ in 0..count {
            let first = self.module.types.len();
            let size = if reader.next_u8("type kind")? == 0x4e {
                reader.at += 1;
                reader.count("recursive group size", limits::TYPES)? as usize
            } else {
                1
            };
            if first + size > limits::TYPES {
                return reader.error(format!(
                    "Type definition count exceeds maximum {}",
                    limits::TYPES
                ));
            }
            let mut group = Vec::with_capacity(size.min(reader.left()));
            for at in 0..size {
                group.push(subtype(reader, first + at, first + size)?);
            }
            let group = RecGroup {
                first: first as u32,
                types: group.into_boxed_slice(),
            };
            self.module.types.extend(group.types.iter().cloned());
            let base = (self.canonicalize)(&group, &self.canonical);
            self.canonical.extend((0..size as u32).map(|at| base + at));
            self.module.groups.push(group);
            self.supertypes(first, reader.at)?;
        }
        Ok(())
    }

    /// The supertypes of the group just read, checked once whole (`FinalizeRecgroup`).
    fn supertypes(&self, first: usize, at: usize) -> Result<()> {
        let context = self.context();
        for index in first..self.module.types.len() {
            let Some(&parent) = self.module.types[index].supers.first() else {
                continue;
            };
            if depth(&self.module, index as u32) > limits::SUBTYPE_DEPTH {
                return fail(
                    at,
                    format!("type {index}: subtyping depth is greater than allowed"),
                );
            }
            let above = &self.module.types[parent as usize];
            if above.is_final {
                return fail(at, format!("type {index} extends final type {parent}"));
            }
            if !context.composite_matches(&self.module.types[index].composite, &above.composite) {
                return fail(
                    at,
                    format!("type {index} has invalid explicit supertype {parent}"),
                );
            }
        }
        Ok(())
    }

    fn imports(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("imports count", limits::IMPORTS)?;
        let types = self.module.types.len();
        for _ in 0..count {
            let at = reader.at;
            let module_name = reader.string("module name")?;
            let name = reader.string("field name")?;
            let kind = reader.u8()?;
            let extern_type = match kind {
                // The compact encodings, which have an empty name and a kind of their own.
                0x7e | 0x7f if name.is_empty() => {
                    return fail(
                        reader.at - 1,
                        format!(
                            "Invalid import kind {kind} (the compact import section proposal is not supported)"
                        ),
                    );
                }
                0x00 => {
                    let index = self.signature_index(reader)?;
                    self.module.imported_funcs.push(index);
                    ExternType::Func(index)
                }
                // A function imported exactly, which is the custom descriptors proposal's.
                0x20 => {
                    return fail(
                        reader.at - 1,
                        format!(
                            "Invalid import kind {kind} (the custom descriptors proposal is not supported)"
                        ),
                    );
                }
                0x01 => {
                    let at = reader.at;
                    let element = match reader.value_type(types)? {
                        ValType::Ref(element) => element,
                        other => return fail(at, format!("Invalid table type {other}")),
                    };
                    let kind = TableType {
                        element,
                        limits: table_limits(reader, true)?,
                    };
                    // The JS API's limit on tables counts the imported ones as well, said as it is
                    // said of memories.
                    if self.module.imported_tables.len() + 1 > limits::TABLES {
                        return reader.error(format!(
                            "At most {} imported tables are supported",
                            limits::TABLES
                        ));
                    }
                    self.module.imported_tables.push(kind);
                    ExternType::Table(kind)
                }
                0x02 => {
                    let kind = MemType {
                        limits: memory_limits(reader)?,
                    };
                    if self.module.imported_memories.len() + 1 > limits::MEMORIES {
                        return reader.error(format!(
                            "At most {} imported memories are supported",
                            limits::MEMORIES
                        ));
                    }
                    self.module.imported_memories.push(kind);
                    ExternType::Memory(kind)
                }
                0x03 => {
                    let content = reader.value_type(types)?;
                    let kind = GlobalType {
                        content,
                        mutable: global_flags(reader)?,
                    };
                    self.module.imported_globals.push(kind);
                    ExternType::Global(kind)
                }
                0x04 => {
                    let kind = self.tag_type(reader)?;
                    self.module.imported_tags.push(kind);
                    ExternType::Tag(kind)
                }
                _ => return reader.error(format!("unknown import kind 0x{kind:02x}")),
            };
            self.module.imports.push(Import {
                module: module_name,
                name,
                kind: extern_type,
                at,
            });
        }
        Ok(())
    }

    /// The index of a function signature (`consume_sig_index`).
    fn signature_index(&self, reader: &mut Reader) -> Result<u32> {
        let at = reader.at;
        let index = reader.u32("signature index")?;
        if self
            .module
            .types
            .get(index as usize)
            .and_then(SubType::as_func)
            .is_none()
        {
            return fail(
                at,
                format!(
                    "no signature at index {index} ({} types)",
                    self.module.types.len()
                ),
            );
        }
        Ok(index)
    }

    /// A tag's attribute and signature (`consume_exception_attribute`, `consume_tag_sig_index`).
    fn tag_type(&self, reader: &mut Reader) -> Result<TagType> {
        let at = reader.at;
        let attribute = reader.u32("exception attribute")?;
        if attribute != 0 {
            return fail(at, format!("exception attribute {attribute} not supported"));
        }
        let at = reader.at;
        let signature = self.signature_index(reader)?;
        if !self.module.types[signature as usize]
            .as_func()
            .is_some_and(|func| func.results.is_empty())
        {
            return fail(at, format!("tag signature {signature} has non-void return"));
        }
        Ok(TagType { signature })
    }

    fn functions(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("functions count", limits::functions())?;
        self.module.funcs.reserve(reader.room_for(count));
        for _ in 0..count {
            let index = self.signature_index(reader)?;
            self.module.funcs.push(index);
        }
        Ok(())
    }

    fn tables(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("table count", limits::TABLES)?;
        let types = self.module.types.len();
        for _ in 0..count {
            let mut at = reader.at;
            // A table with an initializer is written with a `0x40 0x00` prefix, which is how a
            // table of a non-nullable element type says what to fill itself with.
            let initialized = reader.next_u8("table-with-initializer byte")? == 0x40;
            if initialized {
                reader.at += 1;
                at += 1;
                if reader.u8()? != 0x00 {
                    return fail(at, "Reserved byte must be 0x00");
                }
                at += 1;
            }
            let ValType::Ref(element) = reader.value_type(types)? else {
                return fail(at, "Only reference types can be used as table types");
            };
            if !initialized && !element.nullable {
                return fail(
                    at,
                    format!("Table of non-defaultable table {element} needs initial value"),
                );
            }
            let kind = TableType {
                element,
                limits: table_limits(reader, false)?,
            };
            let init = if initialized {
                Some(self.init(reader, ValType::Ref(element))?)
            } else {
                None
            };
            self.module.tables.push(Table { kind, init });
        }
        Ok(())
    }

    fn memories(&mut self, reader: &mut Reader) -> Result<()> {
        let at = reader.at;
        let count = reader.count("memory count", limits::MEMORIES)?;
        let imported = self.module.imported_memories.len();
        if count as usize > limits::MEMORIES - imported {
            let most = limits::MEMORIES;
            return fail(
                at,
                format!(
                    "Exceeding maximum number of memories ({most}; declared {count}, imported {imported})"
                ),
            );
        }
        for _ in 0..count {
            let kind = MemType {
                limits: memory_limits(reader)?,
            };
            self.module.memories.push(kind);
        }
        Ok(())
    }

    fn tags(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("tag count", limits::TAGS)?;
        for _ in 0..count {
            let kind = self.tag_type(reader)?;
            self.module.tags.push(kind);
        }
        Ok(())
    }

    fn globals(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("globals count", limits::GLOBALS)?;
        let types = self.module.types.len();
        for _ in 0..count {
            let content = reader.value_type(types)?;
            let mutable = global_flags(reader)?;
            let init = self.init(reader, content)?;
            self.module.globals.push(Global {
                kind: GlobalType { content, mutable },
                init,
            });
        }
        Ok(())
    }

    /// A constant expression of type `expected`, and the functions it names declared.
    fn init(&mut self, reader: &mut Reader, expected: ValType) -> Result<ConstExpr> {
        let expr = super::validate::constant(&self.context(), reader, expected)?;
        declare(&mut self.module, &expr);
        Ok(expr)
    }

    fn exports(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("exports count", limits::EXPORTS)?;
        // Where each name is, for the duplicate it may turn out to be.
        let mut places = Vec::with_capacity(reader.room_for(count));
        for _ in 0..count {
            let named = reader.at;
            let name = reader.string("field name")?;
            let kind_at = reader.at;
            let code = reader.u8()?;
            let (kind, index) = match code {
                0x00 => (ExportKind::Func, self.index(reader, ExportKind::Func)?),
                0x01 => (ExportKind::Table, self.index(reader, ExportKind::Table)?),
                0x02 => {
                    let at = reader.at;
                    let index = reader.u32("memory index")?;
                    let memories = self.context().memory_count();
                    if index as usize >= memories {
                        let plural = entries(memories);
                        return fail(
                            at,
                            format!(
                                "invalid exported memory index {index} (having {memories} memor{plural})"
                            ),
                        );
                    }
                    (ExportKind::Memory, index)
                }
                0x03 => (ExportKind::Global, self.index(reader, ExportKind::Global)?),
                0x04 => (ExportKind::Tag, self.index(reader, ExportKind::Tag)?),
                _ => return fail(kind_at, format!("invalid export kind 0x{code:02x}")),
            };
            if kind == ExportKind::Func {
                self.module.declared_funcs.insert(index);
            }
            // The name's bytes start after its length.
            places.push(named + leb_length(self.bytes, named));
            self.module.exports.push(Export { name, kind, index });
        }
        duplicate_export(&self.module.exports, &places)
    }

    /// An index into one of the module's index spaces, which must be in it (`consume_index`).
    fn index(&self, reader: &mut Reader, kind: ExportKind) -> Result<u32> {
        let at = reader.at;
        let index = reader.u32("index")?;
        let context = self.context();
        let count = match kind {
            ExportKind::Func => context.func_count(),
            ExportKind::Table => context.table_count(),
            ExportKind::Memory => context.memory_count(),
            ExportKind::Global => context.global_count(),
            ExportKind::Tag => context.tag_count(),
        };
        if index as usize >= count {
            return fail(
                at,
                format!(
                    "{} index {index} out of bounds ({count} entr{})",
                    kind.name(),
                    entries(count)
                ),
            );
        }
        Ok(index)
    }

    fn start(&mut self, reader: &mut Reader) -> Result<()> {
        let at = reader.at;
        let index = self.index(reader, ExportKind::Func)?;
        let context = self.context();
        let signature = context
            .func_type(index)
            .and_then(|kind| context.signature(kind).ok());
        if signature
            .is_some_and(|signature| !signature.params.is_empty() || !signature.results.is_empty())
        {
            return fail(
                at,
                "invalid start function: non-zero parameter or return count",
            );
        }
        self.module.start = Some(index);
        Ok(())
    }

    fn elements(&mut self, reader: &mut Reader) -> Result<()> {
        let count = reader.count("segment count", limits::TABLE_INIT_ENTRIES)?;
        for _ in 0..count {
            let at = reader.at;
            let flags = reader.u32("flag")?;
            if flags & !0b111 != 0 {
                return fail(at, format!("illegal flag value {flags}"));
            }
            let passive = flags & 1 != 0;
            let has_table = flags & 2 != 0;
            let expressions = flags & 4 != 0;
            let active = !passive;
            let table = if active && has_table {
                reader.u32(", table index")?
            } else {
                0
            };
            let table_type = if active {
                if let Some(kind) = self.context().table(table) {
                    Some(kind)
                } else {
                    let implicit = if has_table { "" } else { " implicit" };
                    return fail(at, format!("out of bounds{implicit} table index {table}"));
                }
            } else {
                None
            };
            let offset = match table_type {
                Some(kind) => Some(self.init(
                    reader,
                    if kind.limits.wide {
                        ValType::I64
                    } else {
                        ValType::I32
                    },
                )?),
                None => None,
            };
            // The element type, written four ways, function-index lists being non-nullable.
            let compatible = active && !has_table;
            let element = if expressions {
                if compatible {
                    RefType::FUNCREF
                } else {
                    self.element_type(reader)?
                }
            } else {
                if !compatible {
                    let kind = reader.u8()?;
                    if kind != 0x00 {
                        return fail(at, format!("illegal element kind {kind:#x}. Must be 0x0"));
                    }
                }
                RefType {
                    nullable: false,
                    heap: HeapType::Func,
                }
            };
            if let Some(kind) = table_type
                && !self
                    .context()
                    .matches(ValType::Ref(element), ValType::Ref(kind.element))
            {
                let theirs = kind.element;
                return fail(
                    at,
                    format!(
                        "Element segment of type {element} is not a subtype of referenced table {table} (of type {theirs})"
                    ),
                );
            }
            let length = reader.count(" number of elements", limits::TABLE_INIT_ENTRIES)?;
            let mut items = Vec::with_capacity(reader.room_for(length));
            for _ in 0..length {
                items.push(if expressions {
                    self.init(reader, ValType::Ref(element))?
                } else {
                    self.element_index(reader, element)?
                });
            }
            let mode = match (offset, passive && has_table) {
                (Some(offset), _) => ElemMode::Active { table, offset },
                (None, true) => ElemMode::Declarative,
                (None, false) => ElemMode::Passive,
            };
            self.module.elems.push(Elem {
                element,
                items,
                mode,
            });
        }
        Ok(())
    }

    /// The type an element segment holds, a number malformed as the specification says.
    fn element_type(&self, reader: &mut Reader) -> Result<RefType> {
        let at = reader.at;
        match reader.value_type(self.module.types.len())? {
            ValType::Ref(kind) => Ok(kind),
            other => fail(
                at,
                format!("Invalid element segment type {other}: must be a reference type"),
            ),
        }
    }

    /// A function an element segment lists by index (`consume_element_func_index`).
    fn element_index(&mut self, reader: &mut Reader, element: RefType) -> Result<ConstExpr> {
        let at = reader.at;
        let index = self.index(reader, ExportKind::Func)?;
        let context = self.context();
        let kind = context.func_type(index).unwrap_or(0);
        let entry = ValType::Ref(RefType {
            nullable: false,
            heap: HeapType::Concrete(kind),
        });
        if !context.matches(entry, ValType::Ref(element)) {
            return fail(
                at,
                format!("Invalid type in element entry: expected {element}, got {entry} instead."),
            );
        }
        self.module.declared_funcs.insert(index);
        Ok(ConstExpr {
            ops: vec![ConstOp::RefFunc(index)],
        })
    }

    /// The code section, left as bytes for validation's single pass.
    fn code(&mut self, reader: &mut Reader) -> Result<()> {
        self.module.has_code = true;
        let at = reader.at;
        let count = reader.u32("functions count")?;
        if count as usize != self.module.funcs.len() {
            return fail(
                at,
                format!(
                    "function body count {count} mismatch ({} expected)",
                    self.module.funcs.len()
                ),
            );
        }
        self.module.bodies.reserve(reader.room_for(count));
        for _ in 0..count {
            let at = reader.at;
            let size = reader.u32("body size")? as usize;
            if size > limits::BODY_SIZE {
                return fail(
                    at,
                    format!("size {size} > maximum function size {}", limits::BODY_SIZE),
                );
            }
            let start = reader.at;
            reader.bytes(size)?;
            self.module.bodies.push(Body {
                at: start,
                end: start + size,
            });
        }
        Ok(())
    }

    fn data(&mut self, reader: &mut Reader) -> Result<()> {
        self.module.has_data = true;
        let count = reader.count("data segments count", limits::DATA_SEGMENTS)?;
        if let Some(declared) = self.module.data_count
            && declared != count
        {
            return reader.error(format!(
                "data segments count {count} mismatch ({declared} expected)"
            ));
        }
        for _ in 0..count {
            let at = reader.at;
            let flags = reader.u32("flag")?;
            if flags & !0b1011 != 0 || flags & 0b11 == 0b11 {
                return fail(at, format!("illegal flag value {flags}"));
            }
            if flags & 0b1000 != 0 {
                return fail(at, format!("illegal flag value {flags}."));
            }
            let mode = if flags & 1 != 0 {
                DataMode::Passive
            } else {
                let memory = if flags & 2 != 0 {
                    reader.u32("memory index")?
                } else {
                    0
                };
                let memories = self.context().memory_count();
                let Some(kind) = self.context().memory(memory) else {
                    let plural = entries(memories);
                    return fail(
                        at,
                        format!(
                            "invalid memory index {memory} for data section (having {memories} memor{plural})"
                        ),
                    );
                };
                let offset = self.init(
                    reader,
                    if kind.limits.wide {
                        ValType::I64
                    } else {
                        ValType::I32
                    },
                )?;
                DataMode::Active { memory, offset }
            };
            let length = reader.u32("source size")? as usize;
            let bytes = reader.bytes(length)?.to_vec();
            self.module.datas.push(Data { bytes, mode });
        }
        Ok(())
    }
}

/// How long the LEB128 at `at` is, for a place counted past one.
fn leb_length(bytes: &[u8], at: usize) -> usize {
    bytes[at..]
        .iter()
        .position(|&byte| byte & 0x80 == 0)
        .map_or(1, |last| last + 1)
}

/// The first name exported twice.
fn duplicate_export(exports: &[Export], places: &[usize]) -> Result<()> {
    if exports.len() < 2 {
        return Ok(());
    }
    let mut order: Vec<usize> = (0..exports.len()).collect();
    order.sort_by(|&a, &b| {
        let (left, right) = (exports[a].name.as_bytes(), exports[b].name.as_bytes());
        left.len().cmp(&right.len()).then_with(|| left.cmp(right))
    });
    for pair in order.windows(2) {
        let (first, second) = (&exports[pair[0]], &exports[pair[1]]);
        if first.name == second.name {
            let name = truncated(&first.name);
            let message = format!(
                "Duplicate export name '{name}' for {} {} and {} {}",
                first.kind.name(),
                first.index,
                second.kind.name(),
                second.index
            );
            return fail(places[pair[1]], message);
        }
    }
    Ok(())
}

/// A name as a message quotes one, fifty bytes at most.
pub(crate) fn truncated(name: &str) -> String {
    const LONGEST: usize = 50;
    if name.len() <= LONGEST {
        return name.to_string();
    }
    let mut end = LONGEST - 3;
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}...", &name[..end])
}

/// How deep a type's chain of supertypes goes.
pub(super) fn depth(module: &Module, mut index: u32) -> u32 {
    let mut depth = 0;
    while let Some(&parent) = module
        .types
        .get(index as usize)
        .and_then(|entry| entry.supers.first())
    {
        depth += 1;
        if depth > limits::SUBTYPE_DEPTH {
            break;
        }
        index = parent;
    }
    depth
}

/// One type definition (`consume_subtype_definition`), `index` its own, `bound` the group's reach.
fn subtype(reader: &mut Reader, index: usize, bound: usize) -> Result<SubType> {
    let kind = reader.next_u8("type kind")?;
    let (is_final, supers) = if kind == 0x50 || kind == 0x4f {
        reader.at += 1;
        let count = reader.count("supertype count", 1)?;
        let mut supers = Vec::new();
        if count == 1 {
            let parent = reader.u32("supertype")?;
            if parent as usize >= index {
                return reader.error(format!("type {index}: invalid supertype {parent}"));
            }
            supers.push(parent);
        }
        (kind == 0x4f, supers)
    } else {
        (true, Vec::new())
    };
    match reader.next_u8("type kind")? {
        0x65 => {
            return fail(
                reader.at.saturating_sub(1),
                "unknown type form: 101 (the shared-everything threads proposal is not supported)",
            );
        }
        0x4c | 0x4d => {
            return reader
                .error("descriptor types (the custom descriptors proposal is not supported)");
        }
        _ => {}
    }
    let composite = match reader.u8()? {
        0x60 => {
            let count = reader.count("param count", limits::PARAMS)?;
            let mut params = Vec::with_capacity(reader.room_for(count));
            for _ in 0..count {
                params.push(reader.value_type(bound)?);
            }
            let count = reader.count("return count", limits::RESULTS)?;
            let mut results = Vec::with_capacity(reader.room_for(count));
            for _ in 0..count {
                results.push(reader.value_type(bound)?);
            }
            CompositeType::Func(FuncType::new(params, results))
        }
        0x5f => {
            let count = reader.count(", field count", limits::STRUCT_FIELDS)?;
            let mut fields = Vec::with_capacity(reader.room_for(count));
            for _ in 0..count {
                fields.push(field(reader, bound)?);
            }
            CompositeType::Struct(StructType {
                fields: fields.into_boxed_slice(),
            })
        }
        0x5e => CompositeType::Array(field(reader, bound)?),
        0x5d => {
            return fail(
                reader.at - 1,
                "core stack switching (the stack switching proposal is not supported)",
            );
        }
        form => return fail(reader.at - 1, format!("unknown type form: {form}")),
    };
    Ok(SubType {
        is_final,
        supers: supers.into_boxed_slice(),
        composite,
    })
}

/// A struct's field or an array's element, its storage type and mutability.
fn field(reader: &mut Reader, bound: usize) -> Result<FieldType> {
    let storage = match reader.next_u8("value type opcode")? {
        0x78 => {
            reader.at += 1;
            StorageType::I8
        }
        0x77 => {
            reader.at += 1;
            StorageType::I16
        }
        _ => StorageType::Val(reader.value_type(bound)?),
    };
    let mutable = match reader.u8()? {
        0 => false,
        1 => true,
        _ => return fail(reader.at - 1, "invalid mutability"),
    };
    Ok(FieldType { storage, mutable })
}

/// A table's limits.
///
/// A defined table's size is checked when made, an imported one's against the ceiling here.
fn table_limits(reader: &mut Reader, imported: bool) -> Result<Limits> {
    let flags = reader.u8()?;
    if flags & !0b111 != 0 {
        return fail(
            reader.at - 1,
            format!("invalid table limits flags {flags:#x}"),
        );
    }
    if flags & 0b10 != 0 {
        return fail(reader.at - 1, "invalid table limits flags");
    }
    let wide = flags & 0b100 != 0;
    let ceiling = match (imported, wide) {
        (true, _) => limits::table_size(),
        (false, true) => u64::MAX,
        (false, false) => MAX_TABLE_ENTRIES,
    };
    resizable(reader, flags, "table", "elements", ceiling, u64::MAX)
}

/// A memory's limits (`consume_memory_flags`, `consume_resizable_limits`).
fn memory_limits(reader: &mut Reader) -> Result<Limits> {
    let flags = reader.u8()?;
    if flags & !0b111 != 0 {
        return fail(
            reader.at - 1,
            format!("invalid memory limits flags {flags:#x}"),
        );
    }
    if flags & 0b10 != 0 && flags & 1 == 0 {
        return fail(reader.at - 1, "shared memory must have a maximum defined");
    }
    let ceiling = if flags & 0b100 != 0 {
        MAX_PAGES_64
    } else {
        MAX_PAGES_32
    };
    resizable(reader, flags, "memory", "pages", ceiling, ceiling)
}

/// A table or memory's initial and maximum size in `units`, and their refusals.
fn resizable(
    reader: &mut Reader,
    flags: u8,
    what: &str,
    units: &str,
    initial_most: u64,
    maximum_most: u64,
) -> Result<Limits> {
    let wide = flags & 0b100 != 0;
    let read = |reader: &mut Reader, name: &str| {
        if wide {
            reader.u64(name)
        } else {
            reader.u32(name).map(u64::from)
        }
    };
    let at = reader.at;
    let min = read(reader, "initial size")?;
    if min > initial_most {
        return fail(
            at,
            format!(
                "initial {what} size ({min} {units}) is larger than implementation limit ({initial_most} {units})"
            ),
        );
    }
    let max = if flags & 1 != 0 {
        let at = reader.at;
        let max = read(reader, "maximum size")?;
        if max > maximum_most {
            return fail(
                at,
                format!(
                    "maximum {what} size ({max} {units}) is larger than implementation limit ({maximum_most} {units})"
                ),
            );
        }
        if max < min {
            return fail(
                at,
                format!("maximum {what} size ({max} {units}) is less than initial ({min} {units})"),
            );
        }
        Some(max)
    } else {
        None
    };
    Ok(Limits {
        min,
        max,
        shared: flags & 0b10 != 0,
        wide,
    })
}

/// A global's flags (`consume_global_flags`), mutable or not, and nothing else this engine takes.
fn global_flags(reader: &mut Reader) -> Result<bool> {
    let flags = reader.u8()?;
    if flags & !1 != 0 {
        return fail(reader.at - 1, format!("invalid global flags {flags:#x}"));
    }
    Ok(flags == 1)
}

/// Every function a constant expression names becomes referenceable by `ref.func`.
///
/// As the specification says, only functions named outside bodies may be referred to.
fn declare(module: &mut Module, expr: &ConstExpr) {
    for op in &expr.ops {
        if let ConstOp::RefFunc(index) = op {
            module.declared_funcs.insert(*index);
        }
    }
}

/// Whether a JavaScript string can hold a name's text, as a module's names must.
fn fits_a_string(text: &str) -> bool {
    let most = crate::heap::string::MAX_LENGTH as usize;
    text.len() <= most || text.encode_utf16().count() <= most
}

/// The name section, read as far as it is well formed.
fn name_section(reader: &mut Reader, module: &mut Module) -> Result<()> {
    while !reader.is_empty() {
        let kind = reader.u8()?;
        let size = reader.u32("name payload length")? as usize;
        let start = reader.at;
        reader.bytes(size)?;
        let mut inner = Reader::within(reader.bytes, start, start + size);
        match kind {
            0 => module.names.module = Some(inner.string("module name")?),
            1 => {
                let count = inner.u32("functions count")?;
                for _ in 0..count {
                    let index = inner.u32("function index")?;
                    // A name that is not UTF-8 is passed over and the rest are read, the function
                    // has no name, and the others theirs.
                    let length = inner.u32("length")? as usize;
                    if let Ok(name) = std::str::from_utf8(inner.bytes(length)?)
                        && fits_a_string(name)
                    {
                        module.names.funcs.insert(index, name.to_string());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Reader;

    #[test]
    fn a_count_reserves_no_more_than_the_bytes_left_could_hold() {
        // Every counted item takes a byte at least, so a count of four billion read from seven bytes
        // makes room for the two bytes left and not for four billion items.
        let bytes = [0xff, 0xff, 0xff, 0xff, 0x0f, 1, 2];
        let mut reader = Reader::within(&bytes, 0, bytes.len());
        let count = reader.u32("count").expect("a count");
        assert_eq!(count, u32::MAX);
        assert_eq!(reader.room_for(count), 2);
        assert_eq!(reader.room_for(1), 1);
    }
}
