// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! WebAssembly's type system.
//!
//! A module is checked once before it runs, so the interpreter carries no type tags. The shapes are
//! the specification's, except that a [`ValType`] is one byte with an index for references, so many
//! locals cost no boxes.

use std::fmt;

/// A value type, what a local, a stack slot, a parameter or a global holds.
///
/// The numeric ones are the four wasm has had since the beginning. `V128` is the vector type. A
/// reference carries what it may point at and whether it may be null.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum ValType {
    I32,
    I64,
    F32,
    F64,
    V128,
    Ref(RefType),
}

impl ValType {
    /// Whether a value of this type is a reference, the interpreter's one run-time distinction.
    ///
    /// The operand stack is two stacks, numbers in a `u64` array and references in a `Value` array
    /// the collector walks.
    #[must_use]
    pub(crate) const fn is_ref(self) -> bool {
        matches!(self, Self::Ref(_))
    }

    /// How many `u64` slots a value of this type occupies on the numeric stack. A vector is two.
    #[must_use]
    pub(crate) const fn slots(self) -> u32 {
        match self {
            Self::V128 => 2,
            Self::Ref(_) => 0,
            _ => 1,
        }
    }
}

impl fmt::Display for ValType {
    /// A value type as a message names it.
    ///
    /// A number type by its keyword, a reference type as [`RefType`] writes it.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::I32 => f.write_str("i32"),
            Self::I64 => f.write_str("i64"),
            Self::F32 => f.write_str("f32"),
            Self::F64 => f.write_str("f64"),
            Self::V128 => f.write_str("v128"),
            Self::Ref(reference) => reference.fmt(f),
        }
    }
}

/// A reference type, where it may point, and whether it may be null.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) struct RefType {
    /// Whether the null reference is one of its values.
    pub nullable: bool,
    /// What it points at.
    pub heap: HeapType,
}

impl RefType {
    pub(crate) const FUNCREF: Self = Self {
        nullable: true,
        heap: HeapType::Func,
    };
    pub(crate) const EXTERNREF: Self = Self {
        nullable: true,
        heap: HeapType::Extern,
    };
}

impl fmt::Display for RefType {
    /// A reference type as a message writes it.
    ///
    /// The shorthand for a nullable abstract type, `nullref` for the internal bottom, and
    /// `(ref null? …)` for the rest.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let null = if self.nullable { "null " } else { "" };
        match self.heap {
            HeapType::Concrete(index) => write!(f, "(ref {null}{index})"),
            HeapType::None if self.nullable => f.write_str("nullref"),
            heap if self.nullable => write!(f, "{}ref", heap.keyword()),
            heap => write!(f, "(ref {})", heap.keyword()),
        }
    }
}

/// What a reference points at.
///
/// Three disjoint roots, functions, host values and wasm's own collected values, and subtyping is
/// which one a type is in and how far down.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub(crate) enum HeapType {
    /// Any function.
    Func,
    /// The empty function type, only the null reference inhabits it.
    NoFunc,
    /// A value from the host, which to wasm is opaque.
    Extern,
    /// The empty host type.
    NoExtern,
    /// Anything the collector manages, a struct, an array, an unboxed scalar.
    Any,
    /// Those of them that can be compared with `ref.eq`.
    Eq,
    /// An unboxed 31-bit integer.
    I31,
    /// Any struct.
    Struct,
    /// Any array.
    Array,
    /// The empty internal type.
    None,
    /// An exception package.
    Exn,
    /// The empty exception type.
    NoExn,
    /// A type this module defined, by index into its type section.
    Concrete(u32),
}

impl HeapType {
    /// Which of the three disjoint hierarchies this type belongs to.
    ///
    /// Types of different hierarchies are never subtypes, and no value is in both.
    #[must_use]
    pub(crate) const fn universe(self) -> Universe {
        match self {
            Self::Func | Self::NoFunc => Universe::Func,
            Self::Extern | Self::NoExtern => Universe::Extern,
            Self::Exn | Self::NoExn => Universe::Exn,
            Self::Concrete(_) => Universe::Unknown,
            _ => Universe::Internal,
        }
    }

    /// The keyword of an abstract heap type.
    ///
    /// A defined type has none and is named by its index.
    #[must_use]
    pub(crate) const fn keyword(self) -> &'static str {
        match self {
            Self::Func => "func",
            Self::NoFunc => "nofunc",
            Self::Extern => "extern",
            Self::NoExtern => "noextern",
            Self::Any => "any",
            Self::Eq => "eq",
            Self::I31 => "i31",
            Self::Struct => "struct",
            Self::Array => "array",
            Self::None => "none",
            Self::Exn => "exn",
            Self::NoExn => "noexn",
            Self::Concrete(_) => "",
        }
    }

    /// Whether this is one of the bottom types, which only the null reference inhabits.
    #[must_use]
    pub(crate) const fn is_bottom(self) -> bool {
        matches!(
            self,
            Self::NoFunc | Self::NoExtern | Self::None | Self::NoExn
        )
    }
}

/// Which of wasm's disjoint reference hierarchies a heap type lives in.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Universe {
    Func,
    Extern,
    Internal,
    Exn,
    /// A concrete type, whose hierarchy is whatever its definition says.
    Unknown,
}

/// A function's signature, what it takes and what it leaves.
///
/// Both are lists because wasm has had multiple results since the multi-value proposal, and the
/// same shape describes a block's type, a block is a function body without a call.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub(crate) struct FuncType {
    pub params: Box<[ValType]>,
    pub results: Box<[ValType]>,
}

impl FuncType {
    #[must_use]
    pub(crate) fn new(params: Vec<ValType>, results: Vec<ValType>) -> Self {
        Self {
            params: params.into_boxed_slice(),
            results: results.into_boxed_slice(),
        }
    }
}

/// What a type definition defines.
///
/// Only the first without garbage-collected data. The others are what `struct.new` and `array.new`
/// allocate.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) enum CompositeType {
    Func(FuncType),
    Struct(StructType),
    Array(FieldType),
}

/// A struct's fields, in declaration order.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct StructType {
    pub fields: Box<[FieldType]>,
}

/// One field of a struct, or an array's element.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct FieldType {
    pub storage: StorageType,
    pub mutable: bool,
}

/// A field's type, possibly narrower than a value type.
///
/// A packed field is read with an explicit sign extension and never on the stack as itself.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum StorageType {
    Val(ValType),
    I8,
    I16,
}

impl StorageType {
    /// What a read of this field leaves on the stack.
    #[must_use]
    pub(crate) const fn unpacked(self) -> ValType {
        match self {
            Self::Val(value) => value,
            Self::I8 | Self::I16 => ValType::I32,
        }
    }
}

/// One type section entry, its definition, its supertype, and whether it may have subtypes.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct SubType {
    /// Whether this type is closed to further subtyping, a plain definition's default.
    ///
    /// What lets a cast be decided by an index comparison.
    pub(crate) is_final: bool,
    /// The types it declares itself a subtype of. The specification allows at most one.
    pub(crate) supers: Box<[u32]>,
    pub composite: CompositeType,
}

impl SubType {
    /// The function signature, when that is what this defines.
    #[must_use]
    pub(crate) fn as_func(&self) -> Option<&FuncType> {
        match &self.composite {
            CompositeType::Func(signature) => Some(signature),
            _ => None,
        }
    }
}

/// A group of types that may refer to one another, as for mutual recursion.
///
/// A plain type definition is a group of one.
#[derive(Clone, PartialEq, Eq, Debug)]
pub(crate) struct RecGroup {
    /// Where this group's first type sits in the module's flat type index space.
    pub first: u32,
    pub types: Box<[SubType]>,
}

/// How large a table or memory may be, and whether agents may share it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Limits {
    pub min: u64,
    pub max: Option<u64>,
    /// Whether more than one agent may hold it, which only a memory may be.
    pub shared: bool,
    /// Whether indices into it are 64-bit. A memory declared `i64` is addressed by `i64` operands.
    pub wide: bool,
}

/// A table's type, what it holds and how large it may be.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TableType {
    pub element: RefType,
    pub limits: Limits,
}

/// A memory's type, which is only its limits.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct MemType {
    pub limits: Limits,
}

/// A global's type, what it holds and whether it may be written.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct GlobalType {
    pub content: ValType,
    pub mutable: bool,
}

/// A tag's type, the signature of the values an exception carries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct TagType {
    /// The type index of the signature, which must have no results.
    pub signature: u32,
}

/// What an import asks for or an export offers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ExternType {
    Func(u32),
    Table(TableType),
    Memory(MemType),
    Global(GlobalType),
    Tag(TagType),
}

/// The most a memory may hold, 2^16 pages of 64 KiB.
///
/// What a 32-bit index reaches. An `i64`-indexed memory may ask for more, refused past what this
/// host will reserve.
pub(crate) const PAGE_SIZE: u64 = 65_536;
pub(crate) const MAX_PAGES_32: u64 = 65_536;
/// What a 64-bit memory may ask for.
///
/// The specification allows 2^48 pages, and this host refuses anything no `usize` allocation holds.
pub(crate) const MAX_PAGES_64: u64 = 1 << 48;
/// The most a table may hold.
///
/// The specification allows `2^32 - 1` entries, but a table is eight bytes an entry, so the host's
/// ceiling applies.
pub(crate) const MAX_TABLE_ENTRIES: u64 = u32::MAX as u64;
