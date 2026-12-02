// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Strings on the heap, as cells of a cage of their own.
//!
//! A string is a cell of [`Strings::cage`] beginning with a [`Head`] generated code reads at fixed
//! offsets. Strings of [`EXTERNAL_FROM`] bytes keep their units apart, a concatenation is a
//! [`ROPE`] laid out at first read into a [`LAID`] cell, and a property key is internalized to one
//! [`StringId`].

use rockjumper_syntax::{Text, TextBuilder, TextRef};

use super::arena::Id;
use super::cage::{CAGE, Cage, GRANULE, Sizing, SweepPlan, Sweeper};

/// A handle to a string, its cell's offset in the strings' cage, in granules.
pub type StringId = Id<JsString>;

/// What a [`StringId`] names, a cell of the strings' cage, used only through [`Strings`].
#[derive(Debug)]
pub enum JsString {}

/// The three words every string begins with, at offsets generated code reads.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
struct Head {
    /// Granules of payload after the header, what the cage's sizing reads ([`SIZING`]).
    granules: u32,
    /// The length in code units, which a rope knows without being laid out.
    len: u32,
    /// The content-hash word ([`Strings::HASH`] and its flags), zero until asked for.
    hash: u32,
    /// [`NARROW`], [`WIDE`], [`ROPE`], [`SLICE`] or [`LAID`].
    kind: u8,
    /// [`ONE_BYTE`], or zero.
    flags: u8,
    spare: u16,
    /// Where the code units are, [`Strings::TWO_BYTE`] for wide units, zero for a rope.
    units: u64,
}

/// The strings' cells as the builder's thread reads them, from the cage's base.
///
/// A rope laid out in place may be read mid-change, so the reads are checked against each other.
///
/// # Safety
/// `address` is an old string's cell, mapped as long as the cycle runs.
#[expect(
    clippy::cast_ptr_alignment,
    reason = "a cell begins on a granule, its `repr(C)` header's words and the payload behind it are aligned"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) unsafe fn linked_at(address: *const u8) -> (u32, [u32; 2]) {
    use std::sync::atomic::Ordering::Relaxed;
    use std::sync::atomic::{AtomicU8, AtomicU32, AtomicU64};
    // SAFETY: as the caller promises, the header's kind byte and its granules word.
    let (kind, granules) = unsafe {
        (
            AtomicU8::from_ptr(address.add(std::mem::offset_of!(Head, kind)).cast_mut())
                .load(Relaxed),
            AtomicU32::from_ptr(
                address
                    .add(std::mem::offset_of!(Head, granules))
                    .cast::<u32>()
                    .cast_mut(),
            )
            .load(Relaxed),
        )
    };
    let cell = HEAD_GRANULES + granules;
    if matches!(kind, NARROW | WIDE | EXTERNAL) {
        return (cell, [0, 0]);
    }
    // SAFETY: a string that points at others has a granule of payload behind its header, two
    // handles, or a handle and an index.
    let payload = unsafe {
        AtomicU64::from_ptr(address.add(size_of::<Head>()).cast::<u64>().cast_mut()).load(Relaxed)
    };
    let (first, second) = (payload as u32, (payload >> 32) as u32);
    (
        cell,
        if kind == ROPE {
            [first, second]
        } else {
            [first, 0]
        },
    )
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Reader(*mut u8);

impl Reader {
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a handle names a granule, eight bytes from the cage's aligned base"
    )]
    fn head(self, id: StringId) -> *mut Head {
        // SAFETY: every handle names a granule of the cage, which stays mapped.
        unsafe { self.0.add(id.raw() as usize * GRANULE).cast::<Head>() }
    }

    /// [`Strings::len_of`], written when the cell was made.
    pub(crate) fn len_of(self, id: StringId) -> u32 {
        // SAFETY: a live string's header.
        unsafe { (*self.head(id)).len }
    }

    /// [`Strings::is_canonical`], its word taken as [`Strings::set_hash_word`] released it.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn is_canonical(self, id: StringId) -> bool {
        // SAFETY: a live string's header.
        let word = unsafe {
            std::sync::atomic::AtomicU32::from_ptr(&raw mut (*self.head(id)).hash)
                .load(std::sync::atomic::Ordering::Acquire)
        };
        word & Strings::INTERNED != 0
    }

    /// [`Strings::flat_of`] of a canonical string ([`Reader::is_canonical`]).
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn canonical_text<'a>(self, id: StringId) -> Option<TextRef<'a>> {
        if !self.is_canonical(id) {
            return None;
        }
        // SAFETY: a live canonical string's header and units, which stay as they are while it
        // lives.
        unsafe {
            let head = self.head(id);
            ((*head).units != 0).then(|| text_at((*head).units, (*head).len))
        }
    }
}

/// Granules the header takes.
const HEAD_GRANULES: u32 = (size_of::<Head>() / GRANULE) as u32;
/// How big a string's cell is, from its first word.
const SIZING: Sizing = Sizing::field(HEAD_GRANULES, 0, u32::MAX as u64);
const _: () = {
    assert!(
        size_of::<Head>() == 3 * GRANULE,
        "compiled code lays `Head` out in 3 * GRANULE bytes"
    );
    assert!(
        std::mem::offset_of!(Head, granules) == 0 && std::mem::offset_of!(Head, len) == 4,
        "compiled code reads the string head's first two words at these offsets"
    );
    assert!(
        std::mem::offset_of!(Head, hash) == 8 && std::mem::offset_of!(Head, units) == 16,
        "compiled code reads the string head's hash and units at these offsets"
    );
};

/// A flat string whose units are a byte each, after its header.
const NARROW: u8 = 0;
/// A flat string whose units are two bytes each, after its header.
const WIDE: u8 = 1;
/// Two strings not joined yet, the payload is the left half's handle and the right's.
const ROPE: u8 = 2;
/// A view of a flat string, its payload the parent's handle and first unit's index.
const SLICE: u8 = 3;
/// A rope that has been laid out, its payload the flat string it came to.
const LAID: u8 = 4;
/// A flat string whose units live in an owned buffer outside the cage.
const EXTERNAL: u8 = 5;

/// Whether `bytes` of units are held outside the cage ([`EXTERNAL`]).
#[inline]
const fn external(bytes: usize) -> bool {
    size_of::<Head>() + bytes.next_multiple_of(GRANULE) >= super::cage::LARGE
}

/// The fewest bytes of units held outside the cage.
const EXTERNAL_FROM: usize = super::cage::LARGE - size_of::<Head>() - GRANULE + 1;
const _: () = assert!(
    external(EXTERNAL_FROM) && !external(EXTERNAL_FROM - 1),
    "units leave the cage at exactly that size"
);

/// In [`Head::flags`], every unit is held, or will be laid out, a byte each.
const ONE_BYTE: u8 = 1;
/// In [`Head::flags`], the string is its buffer's tip, so an append may extend in place.
///
/// `rockjumper_jit::abi::STRING_TIP_BIT`.
const TIP: u8 = 2;
/// The largest buffer a tip has, in bytes, its granules in [`Head::spare`].
const TIP_MOST: u32 = rockjumper_jit::abi::STRING_TIP_MOST;

/// The cells generated code makes are these.
const _: () = {
    use rockjumper_jit::abi;
    assert!(
        abi::STRING_HEAD_GRANULES == HEAD_GRANULES,
        "compiled code relies on the abi's `STRING_HEAD_GRANULES`"
    );
    // The second word, the hash word, then the kind's byte, then the flags'.
    assert!(
        std::mem::offset_of!(Head, kind) == 12 && std::mem::offset_of!(Head, flags) == 13,
        "compiled code reads the string head's kind and flags at these offsets"
    );
    assert!(
        abi::STRING_ONE_BYTE_BIT == 40 && ONE_BYTE == 1,
        "compiled code relies on the abi's `STRING_ONE_BYTE_BIT`"
    );
    assert!(
        abi::STRING_NARROW_WORD
            == (NARROW as u64) << 32 | (ONE_BYTE as u64) << abi::STRING_ONE_BYTE_BIT,
        "compiled code relies on the abi's `STRING_NARROW_WORD`"
    );
    assert!(
        abi::STRING_ROPE_WORD == (ROPE as u64) << 32,
        "compiled code relies on the abi's `STRING_ROPE_WORD`"
    );
    assert!(
        abi::STRING_TIP_BIT == abi::STRING_ONE_BYTE_BIT + TIP.trailing_zeros(),
        "compiled code relies on the abi's `STRING_TIP_BIT`"
    );
    assert!(
        abi::STRING_TIP_VIEW_WORD
            == (SLICE as u64) << 32 | ((ONE_BYTE | TIP) as u64) << abi::STRING_ONE_BYTE_BIT,
        "compiled code relies on the abi's `STRING_TIP_VIEW_WORD`"
    );
    assert!(
        std::mem::offset_of!(Head, spare) == 14
            && abi::STRING_TIP_MOST == u16::MAX as u32 * GRANULE as u32,
        "compiled code relies on the abi's `STRING_TIP_MOST`"
    );
};

/// Every string in the engine, and the table that deduplicates the ones used as names.
pub(crate) struct Strings {
    /// The strings' cells.
    cage: Cage,
    /// The window ropes and views are made in now ([`Strings::keep_rope_window`]).
    ropes: usize,
    /// Content hash to the interned string, open addressed ([`Strings::entry`]).
    interned: Vec<u64>,
    /// `interned.len() - 1`. The length is a power of two.
    mask: usize,
    /// How many entries the table holds.
    interned_live: usize,
    /// The entries interned since the last sweep, all a minor can find dead.
    young_interned: Vec<u64>,
    /// The entries interned since the last major and in the period before it, all a major in part
    /// can find dead, every older name having been marked by both majors before it.
    interned_since_major: Vec<u64>,
    interned_period_before: Vec<u64>,
    /// The strings forwarding to a canonical twin ([`Strings::forward`]), for the sweep.
    forwarded: Vec<StringId>,
    /// `""`, which is asked for constantly.
    empty: StringId,
    /// Bytes of units held outside the cage, by the strings that own them ([`EXTERNAL`]).
    external: usize,
    /// Bytes of units taken outside the cage since the last sweep.
    allocated: usize,
    /// Growth allowed after the last sweep, proportional to the remaining string storage.
    growth_limit: usize,
    /// The young room text has, starting at [`MIN_TEXT_GROWTH`].
    room: usize,
    /// What minors found alive since [`Strings::room`] last grew.
    survived: usize,
    /// Bytes live at the last sweep, what the next minor collection's survivors are counted from.
    live_after: usize,
    /// Cached pressure flag read at interpreter safepoints.
    grown: bool,
    /// Whether a major cleared the marks and has not yet swept.
    cleared: bool,
    /// Whether the dead names were forgotten ahead of a deferred sweep.
    names_forgotten: bool,
    /// The last few strings laid out flat, and their units, newest last.
    ///
    /// So a global search does not lay its subject out once per match.
    flattened: Vec<(StringId, Held)>,
    /// Joins of two canonical strings and their results, direct-mapped under an epoch.
    ///
    /// See [`Strings::join_names`]. Every sweep moves the epoch.
    joined: Box<[[u32; 4]]>,
    /// The one-unit strings of every Latin-1 unit, kept for good.
    singles: Box<Singles>,
}

/// The one-unit strings and the hash seed, boxed so the table's size stays put.
struct Singles {
    /// The one-unit string of each Latin-1 unit, as a value. Generated code reads them here.
    values: [u64; 256],
    /// The engine's hash seed (`os::random::hash_seed`), which every text hash starts from.
    seed: u64,
}

/// How many flattened subjects [`Strings::shared_units`] keeps.
const FLATTENED: usize = 8;

/// A subject's code units at the width the string holds them.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Units<'a> {
    /// One byte a character, which is how source text, identifiers and most subjects are held.
    Narrow(&'a [u8]),
    /// Two bytes a character.
    Wide(&'a [u16]),
}

impl<'a> Units<'a> {
    /// How many code units.
    #[inline]
    #[must_use]
    pub(crate) fn len(self) -> usize {
        match self {
            Self::Narrow(bytes) => bytes.len(),
            Self::Wide(units) => units.len(),
        }
    }

    /// A widened copy, for a caller that wants code units whatever the string holds.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn to_vec(self) -> Vec<u16> {
        match self {
            Self::Narrow(bytes) => bytes.iter().map(|&byte| u16::from(byte)).collect(),
            Self::Wide(units) => units.to_vec(),
        }
    }

    /// The same units as text, at the width they are held at.
    #[inline]
    #[must_use]
    pub(crate) fn text(self) -> TextRef<'a> {
        match self {
            Self::Narrow(bytes) => TextRef::Latin1(bytes),
            Self::Wide(units) => TextRef::Utf16(units),
        }
    }

    /// The units from `from` to `to`.
    #[inline]
    #[must_use]
    pub(crate) fn slice(self, from: usize, to: usize) -> Self {
        match self {
            Self::Narrow(bytes) => Self::Narrow(&bytes[from..to]),
            Self::Wide(units) => Self::Wide(&units[from..to]),
        }
    }
}

/// What a shared view holds on to, so it survives a collection or cache eviction.
#[derive(Debug, Clone)]
#[expect(
    clippy::rc_buffer,
    reason = "made from the vector the conversion filled, which an `Rc<[u8]>` would copy again"
)]
enum Held {
    Narrow(std::rc::Rc<Vec<u8>>),
    Wide(std::rc::Rc<Vec<u16>>),
}

/// An owned view of a subject's cached units, valid across collection or cache eviction.
#[derive(Debug)]
pub(crate) struct SharedUnits {
    held: Held,
    start: usize,
    end: usize,
}

impl SharedUnits {
    /// The units this view names.
    #[inline]
    #[must_use]
    pub(crate) fn units(&self) -> Units<'_> {
        match &self.held {
            Held::Narrow(bytes) => Units::Narrow(&bytes[self.start..self.end]),
            Held::Wide(units) => Units::Wide(&units[self.start..self.end]),
        }
    }

    /// Whether two views read the same laid-out copy, rather than one each.
    #[cfg(test)]
    #[must_use]
    pub(crate) fn shares_with(&self, other: &Self) -> bool {
        match (&self.held, &other.held) {
            (Held::Narrow(ours), Held::Narrow(theirs)) => std::rc::Rc::ptr_eq(ours, theirs),
            (Held::Wide(ours), Held::Wide(theirs)) => std::rc::Rc::ptr_eq(ours, theirs),
            _ => false,
        }
    }
}

/// The minimum growth before string storage asks for a collection.
///
/// Larger heaps grow in proportion to what they retain.
const MIN_TEXT_GROWTH: usize = 8 * 1024 * 1024;

/// The most young text grows to between two collections ([`Strings::room`]).
const MAX_TEXT_ROOM: usize = 2 * MIN_TEXT_GROWTH;

/// How long a concatenation has to be before it is worth deferring.
///
/// Below this the rope's own bookkeeping, a cell, two handles, a length, costs more than the copy
/// it avoids. Generated code joins by the same rule (the contract's).
const ROPE_THRESHOLD: u32 = rockjumper_jit::abi::ROPE_THRESHOLD;

/// How long a join of canonical strings may be and still be a name.
const NAME_JOIN: usize = rockjumper_jit::abi::NAME_JOIN as usize;

/// The longest template join made as one cell.
const CONCAT_FLAT: u32 = rockjumper_jit::abi::CONCAT_FLAT;

/// Entries in [`Strings::joined`], a power of two, the contract's.
const JOINED: usize = rockjumper_jit::abi::JOINED_SLOTS as usize;

/// A pair's slot in [`Strings::joined`], as generated code works it out.
#[inline]
fn join_slot(left: StringId, right: StringId) -> usize {
    use rockjumper_jit::abi::{JOIN_MIX_LEFT, JOIN_MIX_RIGHT, JOIN_MIX_SHIFT};
    ((left.raw().wrapping_mul(JOIN_MIX_LEFT) ^ right.raw().wrapping_mul(JOIN_MIX_RIGHT))
        >> JOIN_MIX_SHIFT) as usize
        & (JOINED - 1)
}

/// How many slots the interning table starts with, a power of two for masking.
const INITIAL_INTERNED: usize = 1024;

/// The units a units word names, `len` of them, for `'a`.
///
/// # Safety
/// `word` is the non-zero units word of a string of `len` units that lives for `'a`, with no
/// collection meanwhile.
#[inline(always)]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "a wide string's units start on a granule or a buffer of `u16`, and a view's an even number of bytes into them"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn text_at<'a>(word: u64, len: u32) -> TextRef<'a> {
    // An address in the cage or in a buffer a string took over, both exposed (`Strings::new`,
    // `Strings::own_external`).
    let at = std::ptr::with_exposed_provenance::<u8>((word & !Strings::TWO_BYTE) as usize);
    // SAFETY: the caller's, `len` units of the string's width lie there, written when their cell
    // was made and never again, and live for `'a`.
    unsafe {
        if word & Strings::TWO_BYTE == 0 {
            TextRef::Latin1(std::slice::from_raw_parts(at, len as usize))
        } else {
            TextRef::Utf16(std::slice::from_raw_parts(at.cast::<u16>(), len as usize))
        }
    }
}

/// Frees the buffer an [`EXTERNAL`] string owned, given its header, the bytes it held.
///
/// # Safety
/// `head` is the header of an external string whose buffer has not been freed, and nothing reads
/// the string's units again.
unsafe fn release_external(head: Head) -> usize {
    // A tip's buffer is bigger than its own string ([`TIP`]).
    let len = if head.spare != 0 {
        usize::from(head.spare) * GRANULE
    } else {
        head.len as usize
    };
    let address = (head.units & !Strings::TWO_BYTE) as usize;
    if head.units & Strings::TWO_BYTE == 0 {
        let at = std::ptr::with_exposed_provenance_mut::<std::mem::MaybeUninit<u8>>(address);
        // SAFETY: the caller's, the buffer of `len` bytes `own_external` took over as a box.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(at, len)) });
        len
    } else {
        let at = std::ptr::with_exposed_provenance_mut::<std::mem::MaybeUninit<u16>>(address);
        // SAFETY: as above, a buffer of `len` units of sixteen bits.
        drop(unsafe { Box::from_raw(std::ptr::slice_from_raw_parts_mut(at, len)) });
        len * 2
    }
}

/// `n` bytes from `from` to `to`, a short run without a `memcpy` call.
///
/// # Safety
/// `from` is readable and `to` writable for `n` bytes, and the two do not overlap.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn copy_bytes(to: *mut u8, from: *const u8, n: usize) {
    // SAFETY: the caller's, every access below lies inside the `n` bytes of each.
    unsafe {
        if n > 64 {
            std::ptr::copy_nonoverlapping(from, to, n);
        } else if n > 16 {
            let mut at = 0;
            while at + 16 < n {
                to.add(at)
                    .cast::<u128>()
                    .write_unaligned(from.add(at).cast::<u128>().read_unaligned());
                at += 16;
            }
            to.add(n - 16)
                .cast::<u128>()
                .write_unaligned(from.add(n - 16).cast::<u128>().read_unaligned());
        } else if n >= 8 {
            to.cast::<u64>()
                .write_unaligned(from.cast::<u64>().read_unaligned());
            to.add(n - 8)
                .cast::<u64>()
                .write_unaligned(from.add(n - 8).cast::<u64>().read_unaligned());
        } else if n >= 4 {
            to.cast::<u32>()
                .write_unaligned(from.cast::<u32>().read_unaligned());
            to.add(n - 4)
                .cast::<u32>()
                .write_unaligned(from.add(n - 4).cast::<u32>().read_unaligned());
        } else if n >= 2 {
            to.cast::<u16>()
                .write_unaligned(from.cast::<u16>().read_unaligned());
            to.add(n - 2)
                .cast::<u16>()
                .write_unaligned(from.add(n - 2).cast::<u16>().read_unaligned());
        } else if n == 1 {
            to.write(from.read());
        }
    }
}

/// Writes `text` at `to` from unit `at`, a byte each unless `wide`.
///
/// # Safety
/// `to` is a flat string's payload with room for `at + text.len()` units of the width, held by
/// nothing else, and `text` lies elsewhere.
#[inline(always)]
#[expect(
    clippy::cast_ptr_alignment,
    reason = "a payload starts on a granule, after a header of three"
)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn put_units(to: *mut u8, wide: bool, at: usize, text: TextRef<'_>) {
    // SAFETY: the caller's, the payload has room for these units at this width.
    unsafe {
        match (wide, text) {
            (false, TextRef::Latin1(bytes)) => copy_bytes(to.add(at), bytes.as_ptr(), bytes.len()),
            (false, TextRef::Utf16(units)) => {
                for (n, &unit) in units.iter().enumerate() {
                    to.add(at + n).write(unit as u8);
                }
            }
            (true, TextRef::Latin1(bytes)) => {
                let to = to.cast::<u16>().add(at);
                for (n, &byte) in bytes.iter().enumerate() {
                    to.add(n).write(u16::from(byte));
                }
            }
            (true, TextRef::Utf16(units)) => {
                copy_bytes(to.add(at * 2), units.as_ptr().cast(), units.len() * 2);
            }
        }
    }
}

/// Latin-1 as Rust text, copied whole when it is ASCII and a unit at a time otherwise.
fn latin1_to_string(bytes: &[u8]) -> String {
    if bytes.is_ascii() {
        return String::from_utf8(bytes.to_vec()).expect("ASCII is UTF-8");
    }
    let past_ascii = bytes.iter().filter(|&&unit| unit >= 0x80).count();
    let mut out = String::with_capacity(bytes.len() + past_ascii);
    for &unit in bytes {
        out.push(char::from(unit));
    }
    out
}

/// Appends the WTF-8 of `pieces` to `out` in one write.
fn write_wtf8(pieces: &[TextRef<'_>], out: &mut Vec<u8>) {
    const ONE_PASS: usize = 1 << 18;
    // ASCII is its own WTF-8, so it is copied whole.
    if let [TextRef::Latin1(bytes)] = pieces
        && bytes.is_ascii()
    {
        out.extend_from_slice(bytes);
        return;
    }
    let bound = rockjumper_syntax::wtf8_bound_of(pieces);
    let room = if bound <= ONE_PASS {
        bound
    } else {
        rockjumper_syntax::wtf8_len_of(pieces)
    };
    out.reserve(room);
    let at = out.len();
    let written =
        rockjumper_syntax::utf16_to_wtf8_within(pieces, &mut out.spare_capacity_mut()[..room]);
    // SAFETY: `utf16_to_wtf8_within` wrote the `written` bytes after `at`, or panicked.
    unsafe { out.set_len(at + written) };
}

#[expect(
    clippy::wrong_self_convention,
    reason = "the table makes and reads its strings, `from_utf8` makes one in it and `to_rust_string` reads one, flattening a rope where it has to"
)]
impl Strings {
    /// A new table, holding only the empty string and the one-unit strings.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self::try_new().expect("the cage's address space was refused")
    }

    /// The same, `None` where the system refuses the cage's address space ([`Cage::try_new`]).
    #[must_use]
    pub(crate) fn try_new() -> Option<Self> {
        Self::try_seeded(crate::os::random::hash_seed())
    }

    /// The same, every text hash starting from `seed`.
    pub(crate) fn try_seeded(seed: u64) -> Option<Self> {
        let mut cage = Cage::try_new()?;
        cage.set_sized_by(SIZING);
        cage.set_string_classes();
        // A units word is read back as a pointer, so the cage's provenance is exposed.
        let _ = cage.base().expose_provenance();
        let mut strings = Self {
            cage,
            ropes: 0,
            interned: vec![0; INITIAL_INTERNED],
            mask: INITIAL_INTERNED - 1,
            interned_live: 0,
            young_interned: Vec::new(),
            interned_since_major: Vec::new(),
            interned_period_before: Vec::new(),
            forwarded: Vec::new(),
            empty: StringId::NONE,
            external: 0,
            allocated: 0,
            growth_limit: MIN_TEXT_GROWTH,
            room: MIN_TEXT_GROWTH,
            survived: 0,
            live_after: 0,
            grown: false,
            cleared: false,
            names_forgotten: false,
            flattened: Vec::new(),
            joined: {
                let mut table = vec![[0; 4]; 1 + JOINED];
                table[0][0] = 1;
                table.into_boxed_slice()
            },
            singles: Box::new(Singles {
                values: [0; 256],
                seed,
            }),
        };
        // The empty string's units word is set, so it never reads as a rope.
        strings.empty = strings.alloc_flat(0, false).0;
        for byte in 0..=u8::MAX {
            let made = strings.from_latin1(&[byte]);
            let canonical = strings.intern(made);
            strings.singles.values[usize::from(byte)] =
                crate::value::Value::string(canonical.raw()).bits();
        }
        Some(strings)
    }

    /// Marks what every collection keeps, the empty string and the one-unit ones.
    fn mark_kept(&self) {
        self.mark(self.empty);
        for &single in &self.singles.values {
            self.mark(StringId::from_raw(single as u32));
        }
    }

    /// Where the canonical joins are, for generated code, in a box that never moves.
    #[must_use]
    pub(crate) fn joined_base(&self) -> *const [u32; 4] {
        self.joined[1..].as_ptr()
    }

    /// Forgets every remembered join by moving the epoch, clearing the table when it wraps.
    fn forget_joins(&mut self) {
        let epoch = self.joined[0][0].wrapping_add(1);
        if epoch == 0 {
            self.joined.fill([0; 4]);
            self.joined[0][0] = 1;
        } else {
            self.joined[0][0] = epoch;
        }
    }

    /// Where the one-unit strings' values begin, for generated code, a box, which never moves.
    #[must_use]
    pub(crate) fn singles_base(&self) -> *const u64 {
        self.singles.values.as_ptr()
    }

    /// `""`.
    #[inline]
    #[must_use]
    pub(crate) const fn empty(&self) -> StringId {
        self.empty
    }

    /// Whether an id still points at a string.
    #[must_use]
    pub(crate) fn is_live(&self, id: StringId) -> bool {
        self.cage.is_cell(id.raw())
    }

    /// How many strings there are, as the last sweep counted them.
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.cage.population() as usize
    }

    /// How many bytes the strings occupy, for the memory tests.
    #[must_use]
    pub(crate) fn memory(&self) -> usize {
        self.cage.memory()
            + self.external
            + self.interned.capacity() * size_of::<u64>()
            + self.forwarded.capacity() * size_of::<u32>()
    }

    /// Bytes the strings' cells hold, live lines and what was made since.
    #[must_use]
    pub(crate) fn cage_bytes(&self) -> usize {
        self.cage.memory()
    }

    /// The engine's hash seed ([`Singles::seed`]).
    #[inline]
    #[must_use]
    pub(crate) fn seed(&self) -> u64 {
        self.singles.seed
    }

    /// Bytes of units held outside the cage, in the buffers external strings own ([`EXTERNAL`]).
    #[must_use]
    pub(crate) fn external_bytes(&self) -> usize {
        self.external
    }

    /// Brings the next collection forward to `room` more bytes of text.
    pub(crate) fn limit_growth(&mut self, room: usize) {
        self.growth_limit = self.growth_limit.min(room);
    }

    /// How much text brings the next collection.
    pub(crate) fn growth_limit(&self) -> usize {
        self.growth_limit
    }

    /// And no sooner than `room` more, where the next is the old set's major.
    pub(crate) fn allow_growth(&mut self, room: usize) {
        self.growth_limit = self.growth_limit.max(room);
    }

    /// And `room` more from now, granted while a cycle's helpers mark.
    pub(crate) fn allow_more(&mut self, room: usize) {
        self.growth_limit = self.made().saturating_add(room);
        self.grown = false;
    }

    /// Bytes of text laid down since the last sweep, in the cage and outside it.
    #[must_use]
    pub(crate) fn made(&self) -> usize {
        self.cage.allocated() as usize * GRANULE + self.allocated
    }

    /// Bytes in the lines live at the last sweep ([`Cage::live_bytes`]).
    #[must_use]
    pub(crate) fn live_bytes(&self) -> usize {
        self.cage.live_bytes()
    }

    /// Where the blocks are ([`Cage::block_report`]).
    #[must_use]
    pub(crate) fn block_report(&self) -> [usize; 3] {
        self.cage.block_report()
    }

    /// A string's header.
    #[inline(always)]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, of a reservation aligned to its whole size"
    )]
    fn head(&self, id: StringId) -> *mut Head {
        debug_assert!(
            (id.raw() as usize) < CAGE / GRANULE,
            "a string's handle, not {id:?}"
        );
        self.cage.address(id.raw()).cast::<Head>()
    }

    /// A string's header, read.
    #[inline(always)]
    fn read(&self, id: StringId) -> Head {
        // SAFETY: a live string's cell, whose header was written whole when it was made
        // (`Strings::alloc_cell`). A value that names a string keeps its cell alive.
        unsafe { self.head(id).read() }
    }

    /// The first and second words of a rope's, a slice's or a laid-out rope's payload.
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn payload(&self, id: StringId) -> (u32, u32) {
        // SAFETY: as `read`, a rope, a slice and a laid-out rope have one granule of payload, the
        // two words written when the cell was made or laid out.
        unsafe {
            let at = self.head(id).add(1).cast::<u32>();
            (at.read(), at.add(1).read())
        }
    }

    /// A string's units, not tied to a borrow of the table, `None` for a rope.
    ///
    /// # Safety
    /// The string is live and stays so while the view is used, with no collection meanwhile.
    #[inline(always)]
    unsafe fn lend<'a>(&self, id: StringId) -> Option<TextRef<'a>> {
        let head = self.read(id);
        if head.units == 0 {
            return None;
        }
        // SAFETY: a live string's units word, not zero. The lifetime is the caller's, who keeps
        // the string and collects nothing while it holds the view.
        Some(unsafe { text_at(head.units, head.len) })
    }

    /// A cell of `kind` with `payload` bytes after its header, its units word zero.
    ///
    /// # Panics
    /// Where the cage is full.
    #[inline]
    fn alloc_cell(&mut self, kind: u8, flags: u8, len: u32, payload: usize) -> StringId {
        let granules = payload.div_ceil(GRANULE) as u32;
        let cell = HEAD_GRANULES + granules;
        // Ropes and views go in generated code's window, every other cell in window zero.
        let window = if matches!(kind, ROPE | SLICE) {
            self.ropes
        } else {
            0
        };
        debug_assert!(
            !matches!(kind, ROPE | SLICE) || cell == rockjumper_jit::layout::STRING_WINDOW_GRANULES,
            "a rope or a view of another size"
        );
        let handle = match self.cage.try_bump_in(window, cell) {
            Some(handle) => handle,
            None => self.alloc_slow(window, cell),
        };
        let id = StringId::from_raw(handle);
        // SAFETY: a fresh cell of the header and `granules` more, held by nothing else yet.
        unsafe {
            self.head(id).write(Head {
                granules,
                len,
                hash: 0,
                kind,
                flags,
                spare: 0,
                units: 0,
            });
        };
        id
    }

    /// A cell from another hole, found by the line marks.
    ///
    /// # Panics
    /// Where the marks are cleared, or the cage is full.
    #[cold]
    #[inline(never)]
    fn alloc_slow(&mut self, window: usize, granules: u32) -> u32 {
        assert!(
            !self.cleared,
            "a string made between a collection's clearing of the marks and its sweep"
        );
        let handle = self
            .cage
            .alloc_in(window, granules)
            .unwrap_or_else(|| crate::heap::out_of_memory("the strings' cage"));
        // A hole taken, the moment the cage's count moves, for Rust's cells and generated code's.
        self.note_growth(0);
        handle
    }

    /// A flat string of `len` units, its handle and where the caller writes its units.
    #[inline]
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a payload starts on a granule, after a header of three"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn alloc_flat(&mut self, len: u32, wide: bool) -> (StringId, *mut u8) {
        let bytes = if wide { len as usize * 2 } else { len as usize };
        if external(bytes) {
            return self.alloc_external(len, wide);
        }
        let id = self.alloc_cell(
            if wide { WIDE } else { NARROW },
            if wide { 0 } else { ONE_BYTE },
            len,
            bytes,
        );
        let head = self.head(id);
        // SAFETY: the fresh cell's payload, `bytes` rounded up to a granule, after its header.
        unsafe {
            let at = head.add(1).cast::<u8>();
            if bytes > 0 {
                at.add((bytes.div_ceil(GRANULE) - 1) * GRANULE)
                    .cast::<u64>()
                    .write(0);
            }
            (*head).units = at.addr() as u64 | if wide { Self::TWO_BYTE } else { 0 };
            (id, at)
        }
    }

    /// A long flat string, its units in an owned buffer the caller fills.
    #[cold]
    fn alloc_external(&mut self, len: u32, wide: bool) -> (StringId, *mut u8) {
        let at: *mut u8 = if wide {
            Box::into_raw(Box::<[u16]>::new_uninit_slice(len as usize)).cast()
        } else {
            Box::into_raw(Box::<[u8]>::new_uninit_slice(len as usize)).cast()
        };
        (self.own_external(at, len, wide), at)
    }

    /// The string over a boxed buffer of `len` units at `at` ([`release_external`]).
    fn own_external(&mut self, at: *mut u8, len: u32, wide: bool) -> StringId {
        let bytes = len as usize * if wide { 2 } else { 1 };
        let id = self.alloc_cell(EXTERNAL, if wide { 0 } else { ONE_BYTE }, len, 0);
        self.cage.own(id.raw());
        self.external += bytes;
        self.note_growth(bytes);
        let word = at.expose_provenance() as u64 | if wide { Self::TWO_BYTE } else { 0 };
        // SAFETY: the fresh cell's header, held by nothing else yet.
        unsafe { (*self.head(id)).units = word };
        id
    }

    /// A flat string of these units at their width ([`Strings::lend`]).
    fn flat_from(&mut self, text: TextRef<'_>) -> StringId {
        if text.is_empty() {
            return self.empty;
        }
        // One Latin-1 unit is the kept one, so `===` against a literal compares handles.
        if text.len() == 1 {
            let unit = match text {
                TextRef::Latin1(bytes) => u16::from(bytes[0]),
                TextRef::Utf16(units) => units[0],
            };
            if let Ok(byte) = u8::try_from(unit)
                && self.singles.values[usize::from(byte)] != 0
            {
                return StringId::from_raw(self.singles.values[usize::from(byte)] as u32);
            }
        }
        // Units that each fit a byte are laid out narrow, as a join lays them out, so compiled
        // code's one-byte paths take a piece of a wide string. Asked of the first unit, which
        // answers for a surrogate pair at once, then of every unit without a branch, which
        // vectorizes.
        let wide = match text {
            TextRef::Latin1(_) => false,
            TextRef::Utf16(units) => {
                units[0] > 0xff || units.iter().fold(0, |all, &unit| all | unit) > 0xff
            }
        };
        let (id, at) = self.alloc_flat(units_of(text.len()), wide);
        // SAFETY: the fresh payload has room for every unit at the width, and where it is a byte
        // every unit fits in one. The units lie in another cell or outside the cage.
        unsafe { put_units(at, wide, 0, text) };
        id
    }

    /// A string from Rust text.
    pub(crate) fn from_str(&mut self, text: &str) -> StringId {
        if text.is_ascii() {
            return self.from_latin1(text.as_bytes());
        }
        self.from_text(Text::from_str(text))
    }

    /// A string from bytes the caller already knows are ASCII.
    pub(crate) fn from_ascii(&mut self, bytes: &[u8]) -> StringId {
        debug_assert!(bytes.is_ascii(), "the caller promised ASCII");
        self.from_latin1(bytes)
    }

    /// A string of Latin-1 units.
    pub(crate) fn from_latin1(&mut self, bytes: &[u8]) -> StringId {
        self.flat_from(TextRef::Latin1(bytes))
    }

    /// A string from text held elsewhere, copied at its width.
    pub(crate) fn from_ref(&mut self, text: TextRef<'_>) -> StringId {
        self.flat_from(text)
    }

    /// A string from WTF-8, which is what source text is.
    ///
    /// Measured first and decoded straight into the string at its own width, one allocation and no
    /// copy.
    pub(crate) fn from_wtf8(&mut self, bytes: &[u8]) -> StringId {
        let measured = rockjumper_syntax::wtf8_measure(bytes);
        self.from_wtf8_measured(bytes, measured)
    }

    /// [`Strings::from_wtf8`] of bytes whose measure is already known.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a payload starts on a granule, after a header of three"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn from_wtf8_measured(
        &mut self,
        bytes: &[u8],
        (units, wide): (usize, bool),
    ) -> StringId {
        if !wide && units == bytes.len() {
            return self.from_latin1(bytes);
        }
        let (id, at) = self.alloc_flat(units_of(units), wide);
        // SAFETY: the fresh payload has room for `units` units at the width (and a wide payload
        // is aligned for them, as `put_units` relies on), and nothing else refers to it yet.
        unsafe {
            if wide {
                let out =
                    std::slice::from_raw_parts_mut(at.cast::<std::mem::MaybeUninit<u16>>(), units);
                rockjumper_syntax::wtf8_decode_wide(bytes, out);
            } else {
                let out =
                    std::slice::from_raw_parts_mut(at.cast::<std::mem::MaybeUninit<u8>>(), units);
                rockjumper_syntax::wtf8_decode_narrow(bytes, out);
            }
        }
        id
    }

    /// A string from code units, a byte each where every unit fits in one.
    pub(crate) fn from_units(&mut self, units: &[u16]) -> StringId {
        self.flat_from(TextRef::Utf16(units))
    }

    /// A string from an owned [`Text`], taken over where long, copied where short.
    pub(crate) fn from_text(&mut self, text: Text) -> StringId {
        match text {
            Text::Latin1(bytes) if external(bytes.len()) => {
                let len = units_of(bytes.len());
                self.own_external(Box::into_raw(bytes).cast(), len, false)
            }
            Text::Utf16(units) if external(units.len() * 2) => {
                let len = units_of(units.len());
                self.own_external(Box::into_raw(units).cast(), len, true)
            }
            text => self.flat_from(text.as_ref()),
        }
    }

    /// A string from a Latin-1 buffer written for it, taken over where long.
    pub(crate) fn from_latin1_buffer(&mut self, bytes: Vec<u8>) -> StringId {
        if external(bytes.len()) {
            self.from_text(Text::Latin1(bytes.into_boxed_slice()))
        } else {
            self.flat_from(TextRef::Latin1(&bytes))
        }
    }

    /// A string from a buffer of units written for it, at least one past a byte, taken over where
    /// long.
    pub(crate) fn from_utf16_buffer(&mut self, units: Vec<u16>) -> StringId {
        debug_assert!(
            units.iter().any(|&unit| unit > 0xff),
            "a narrow string holds these"
        );
        if external(units.len() * 2) {
            self.from_text(Text::Utf16(units.into_boxed_slice()))
        } else {
            self.flat_from(TextRef::Utf16(&units))
        }
    }

    /// A one-character string, for a Latin-1 unit the one kept for good ([`Strings::singles`]).
    pub(crate) fn from_unit(&mut self, unit: u16) -> StringId {
        match u8::try_from(unit) {
            Ok(byte) => StringId::from_raw(self.singles.values[usize::from(byte)] as u32),
            Err(_) => self.from_units(&[unit]),
        }
    }

    /// A string from a code point, which is two units above the basic plane.
    pub(crate) fn from_code_point(&mut self, code_point: u32) -> StringId {
        if code_point <= 0xffff {
            return self.from_unit(code_point as u16);
        }
        let value = code_point - 0x1_0000;
        self.from_units(&[
            0xd800 + (value >> 10) as u16,
            0xdc00 + (value & 0x3ff) as u16,
        ])
    }

    /// `subject` with `from..to` replaced by `replacement`, in one cell and one copy.
    ///
    /// `None` for an answer longer than a string may be, as [`Strings::concat`].
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn splice(
        &mut self,
        subject: StringId,
        from: u32,
        to: u32,
        replacement: StringId,
    ) -> Option<StringId> {
        let total = self.len_of(subject);
        debug_assert!(from <= to && to <= total, "a match inside the subject");
        let len = (total - (to - from))
            .checked_add(self.len_of(replacement))
            .filter(|&len| len <= MAX_LENGTH)?;
        self.flatten(subject);
        self.flatten(replacement);
        // SAFETY: both strings are values the caller holds, flat now, and nothing is collected
        // here.
        let (Some(text), Some(put)) = (unsafe { self.lend(subject) }, unsafe {
            self.lend(replacement)
        }) else {
            unreachable!("just flattened")
        };
        let (head, tail) = (
            text.slice(0, from as usize),
            text.slice(to as usize, total as usize),
        );
        match len {
            0 => return Some(self.empty),
            // One unit is the string kept for it, as `concat_all` answers.
            1 => {
                let unit = [head, put, tail]
                    .into_iter()
                    .find(|piece| piece.len() == 1)
                    .map(|piece| piece.unit_at(0));
                return Some(self.from_unit(unit.expect("the piece with the unit")));
            }
            _ => {}
        }
        // A wide piece whose units all fit a byte leaves the answer narrow, as `from_units` would.
        let fits = |text: TextRef<'_>| match text {
            TextRef::Latin1(_) => true,
            TextRef::Utf16(units) => units.iter().all(|&unit| unit <= 0xff),
        };
        let wide = !(fits(head) && fits(put) && fits(tail));
        let (id, at) = self.alloc_flat(len, wide);
        // SAFETY: the fresh payload has room for all `len` units at the width, and where it is a
        // byte every unit fits in one. The pieces are other cells, and nothing is collected here.
        unsafe {
            put_units(at, wide, 0, head);
            put_units(at, wide, head.len(), put);
            put_units(at, wide, head.len() + put.len(), tail);
        }
        Some(id)
    }

    /// Flat strings joined with `glue` between each two, every header read once.
    ///
    /// `None` where [`Strings::concat_all`] handles it with more care.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn join_flat(
        &mut self,
        parts: &[crate::value::Value],
        glue: Option<StringId>,
        most: u64,
    ) -> Option<StringId> {
        if parts.len() < 2 || parts.len() > Self::JOIN_FLAT {
            return None;
        }
        // Each part's units word and length, and the glue's. A word with `TWO_BYTE` is a wide part.
        let mut held = [(0u64, 0u32); Self::JOIN_FLAT];
        let mut high = false;
        let mut read = |id: StringId| -> Option<(u64, u32)> {
            let head = self.read(id);
            if head.units == 0 {
                return None;
            }
            if head.units & Self::TWO_BYTE != 0 && !high {
                // SAFETY: a live string's units word, not zero.
                high = matches!(unsafe { text_at(head.units, head.len) }, TextRef::Utf16(units) if units.iter().any(|&unit| unit > 0xFF));
            }
            Some((head.units, head.len))
        };
        let glue = match glue {
            Some(glue) => Some(read(glue)?),
            None => None,
        };
        let mut len = u64::from(glue.map_or(0, |(_, len)| len)) * (parts.len() as u64 - 1);
        for (slot, part) in held.iter_mut().zip(parts) {
            *slot = read(StringId::from_raw(part.as_handle()))?;
            len += u64::from(slot.1);
        }
        let held = &held[..parts.len()];
        let wide = held
            .iter()
            .chain(glue.iter())
            .any(|&(word, _)| word & Self::TWO_BYTE != 0);
        if len <= 1 || len > most || len > u64::from(MAX_LENGTH) || wide && !high {
            return None;
        }
        let (id, at) = self.alloc_flat(len as u32, wide);
        let mut written = 0;
        for (n, &(word, units)) in held.iter().enumerate() {
            if let Some((glue, glue_len)) = glue.filter(|_| n > 0) {
                // SAFETY: the glue's units word as read above, its string alive and unmoved, making
                // a cell moves no other, and the fresh payload has room for all `len` units.
                unsafe { put_units(at, wide, written, text_at(glue, glue_len)) };
                written += glue_len as usize;
            }
            // SAFETY: as the glue's.
            unsafe { put_units(at, wide, written, text_at(word, units)) };
            written += units as usize;
        }
        debug_assert_eq!(
            written as u64, len,
            "the units written are the length measured"
        );
        Some(id)
    }

    /// The most parts [`Strings::join_flat`] joins.
    pub(crate) const JOIN_FLAT: usize = 16;

    /// Joins several strings in one pass, one measurement and one cell.
    ///
    /// `None` for a join longer than a string may be, as [`Strings::concat`].
    pub(crate) fn concat_all(&mut self, parts: &[StringId]) -> Option<StringId> {
        // One pass reads every part's length and width, Latin-1 copied straight.
        let mut len: u32 = 0;
        let mut narrow = true;
        for &part in parts {
            let head = self.read(part);
            len = len.checked_add(head.len).filter(|&len| len <= MAX_LENGTH)?;
            narrow &= head.flags & ONE_BYTE != 0;
        }
        if len == 0 {
            return Some(self.empty);
        }
        // One part is the answer as it is, one unit the kept string.
        if let [part] = parts {
            return Some(*part);
        }
        if len == 1 {
            let part = *parts
                .iter()
                .find(|&&part| self.read(part).len == 1)
                .expect("the part with the unit");
            let unit = match self.flatten(part) {
                TextRef::Latin1(bytes) => u16::from(bytes[0]),
                TextRef::Utf16(units) => units[0],
            };
            return Some(self.from_unit(unit));
        }
        if narrow {
            let (id, at) = self.alloc_flat(len, false);
            let mut written = 0;
            for &part in parts {
                // SAFETY: the fresh payload has room for all `len` units a byte each, every part
                // narrow. The parts are other cells.
                unsafe { self.write_flat(part, at, false, written) };
                written += self.len_of(part) as usize;
            }
            debug_assert_eq!(
                written, len as usize,
                "the units written are the length measured"
            );
            return Some(id);
        }
        // Straight into the cell, widened as it goes.
        let (id, at) = self.alloc_flat(len, true);
        let (mut written, mut high) = (0, false);
        for &part in parts {
            self.walk_leaves(part, &mut |text| {
                if let TextRef::Utf16(units) = text {
                    high |= units.iter().any(|&unit| unit > 0xff);
                }
                // SAFETY: the fresh payload has room for all `len` units two bytes each. The parts
                // are other cells.
                unsafe { put_units(at, true, written, text) };
                written += text.len();
            });
        }
        debug_assert_eq!(
            written, len as usize,
            "the units written are the length measured"
        );
        if high {
            return Some(id);
        }
        let mut units = Vec::with_capacity(len as usize);
        for &part in parts {
            self.append_units(part, &mut units);
        }
        Some(self.from_units(&units))
    }

    /// A template's parts joined in one cell ([`Strings::concat_all`]) where that pays.
    ///
    /// Up to [`CONCAT_FLAT`] units, or where no part is more than half the join. `None` for a join
    /// longer than a string may be, as [`Strings::concat`].
    pub(crate) fn concat_parts(&mut self, parts: &[StringId]) -> Option<StringId> {
        let most = u64::from(CONCAT_FLAT);
        let units = |strings: &Self, part: StringId| u64::from(strings.len_of(part));
        let (mut all, mut longest) = (0, 0);
        for &part in parts {
            all += units(self, part);
            longest = longest.max(units(self, part));
        }
        if all <= most || longest * 2 <= all {
            return self.concat_all(parts);
        }
        let mut joined: Option<StringId> = None;
        let mut from = 0;
        while from < parts.len() {
            // The run from `from`, one part at least, and as many after it as one cell takes.
            let (mut to, mut run) = (from + 1, units(self, parts[from]));
            while to < parts.len() && run + units(self, parts[to]) <= most {
                run += units(self, parts[to]);
                to += 1;
            }
            let run = self.concat_all(&parts[from..to])?;
            joined = Some(match joined {
                Some(left) => self.concat(left, run)?,
                None => run,
            });
            from = to;
        }
        joined
    }

    /// `subject` with each of `spans` replaced by `piece`, in one cell.
    ///
    /// Two bytes a unit only where a unit kept needs them, as a builder's text would be. `None` for
    /// a short answer, or one too long.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn spliced(
        &mut self,
        subject: StringId,
        spans: &[(u32, u32)],
        piece: &[u8],
    ) -> Option<StringId> {
        self.flatten(subject);
        let removed: u64 = spans
            .iter()
            .map(|&(start, end)| u64::from(end - start))
            .sum();
        let len =
            u64::from(self.len_of(subject)) - removed + spans.len() as u64 * piece.len() as u64;
        let len = u32::try_from(len)
            .ok()
            .filter(|&len| (2..=MAX_LENGTH).contains(&len))?;
        // SAFETY: the subject is the caller's and flat. Nothing is collected here.
        let wide = match unsafe { self.lend(subject) } {
            Some(TextRef::Latin1(_)) => false,
            Some(TextRef::Utf16(units)) => {
                let (mut all, mut copied) = (0, 0);
                for &(start, end) in spans {
                    all = units[copied..start as usize]
                        .iter()
                        .fold(all, |all, &unit| all | unit);
                    copied = end as usize;
                }
                units[copied..].iter().fold(all, |all, &unit| all | unit) > 0xff
            }
            None => return None,
        };
        let (id, to) = self.alloc_flat(len, wide);
        // SAFETY: as above. A cell made since moves none.
        let text = unsafe { self.lend(subject) }.expect("asked above");
        let (mut written, mut copied) = (0, 0);
        // A one-byte subject, nearly every one, its pieces between matches copied in place, a short
        // one by one sixteen-byte move where both sides have the room. What it writes past the
        // piece lies before the answer's end and is written over by what follows.
        if let TextRef::Latin1(bytes) = text
            && !wide
        {
            let len = len as usize;
            // SAFETY: the payload has `len` bytes, the subject `bytes.len()`. A wide move is made
            // only where both have sixteen from where it reads and writes.
            unsafe {
                for &(start, end) in spans {
                    let kept = start as usize - copied;
                    if kept <= 16 && written + 16 <= len && copied + 16 <= bytes.len() {
                        to.add(written).cast::<u128>().write_unaligned(
                            bytes.as_ptr().add(copied).cast::<u128>().read_unaligned(),
                        );
                    } else {
                        copy_bytes(to.add(written), bytes.as_ptr().add(copied), kept);
                    }
                    written += kept;
                    if !piece.is_empty() {
                        copy_bytes(to.add(written), piece.as_ptr(), piece.len());
                        written += piece.len();
                    }
                    copied = end as usize;
                }
                copy_bytes(
                    to.add(written),
                    bytes.as_ptr().add(copied),
                    bytes.len() - copied,
                );
            }
            debug_assert_eq!(
                written + bytes.len() - copied,
                len,
                "the units written are the length measured"
            );
            return Some(id);
        }
        // SAFETY: the fresh payload has room for all `len` units at its width, which is what the
        // pieces of the subject between the spans and a piece a span add up to.
        unsafe {
            for &(start, end) in spans {
                let kept = text.slice(copied, start as usize);
                put_units(to, wide, written, kept);
                put_units(to, wide, written + kept.len(), TextRef::Latin1(piece));
                written += kept.len() + piece.len();
                copied = end as usize;
            }
            put_units(to, wide, written, text.slice(copied, text.len()));
        }
        debug_assert_eq!(
            written + text.len() - copied,
            len as usize,
            "the units written are the length measured"
        );
        Some(id)
    }

    /// Set in a units word where the units are two bytes each.
    pub(crate) const TWO_BYTE: u64 = 1 << 63;
    /// The bit is the contract's (`rockjumper_jit::abi::TWO_BYTE`).
    const _CONTRACT: () = assert!(
        Self::TWO_BYTE == rockjumper_jit::abi::TWO_BYTE,
        "compiled code relies on the abi's `TWO_BYTE`"
    );

    /// Whether ropes and views get a window of their own, said at a safepoint.
    pub(crate) fn keep_rope_window(&mut self, keep: bool) -> bool {
        let ropes = if keep {
            rockjumper_jit::layout::ROPE_WINDOW as usize
        } else {
            0
        };
        std::mem::replace(&mut self.ropes, ropes) != ropes
    }

    /// Where generated code bumps a rope's or view's cell from.
    #[must_use]
    pub(crate) fn ropes_base(&self) -> usize {
        self.cage_base() + self.ropes * rockjumper_jit::layout::WINDOW_BYTES as usize
    }

    /// Where the strings' cage begins, a string's cell at `base + id * 8`.
    #[must_use]
    pub(crate) fn cage_base(&self) -> usize {
        self.cage.base().addr()
    }

    /// Where generated code reads a string's units word, at `units_base + id * 8`.
    #[must_use]
    pub(crate) fn units_base(&self) -> *const u64 {
        self.cage
            .base()
            .wrapping_add(std::mem::offset_of!(Head, units))
            .cast_const()
            .cast()
    }

    /// Where generated code reads a string's length, `lengths_base + id * 8`, thirty-two bits.
    #[must_use]
    pub(crate) fn lengths_base(&self) -> *const u32 {
        self.cage
            .base()
            .wrapping_add(std::mem::offset_of!(Head, len))
            .cast_const()
            .cast()
    }

    /// Where generated code reads a string's content-hash word ([`Strings::HASH`]).
    #[must_use]
    pub(crate) fn hashes_base(&self) -> *const u32 {
        self.cage
            .base()
            .wrapping_add(std::mem::offset_of!(Head, hash))
            .cast_const()
            .cast()
    }

    /// `a + b`, deferred where that is worth it.
    ///
    /// `None` for a join too long, which every caller owes a `RangeError` for.
    pub(crate) fn concat(&mut self, left: StringId, right: StringId) -> Option<StringId> {
        self.join(left, right, false)
    }

    /// `a + b` where a compiled loop builds a string, onto a buffer the join tips ([`TIP`]).
    pub(crate) fn concat_building(&mut self, left: StringId, right: StringId) -> Option<StringId> {
        self.join(left, right, true)
    }

    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn join(&mut self, left: StringId, right: StringId, building: bool) -> Option<StringId> {
        let (left_head, right_head) = (self.read(left), self.read(right));
        if left_head.len == 0 {
            return Some(right);
        }
        if right_head.len == 0 {
            return Some(left);
        }
        let len = left_head
            .len
            .checked_add(right_head.len)
            .filter(|&len| len <= MAX_LENGTH)?;
        if !building && let Some(joined) = self.join_names(left, right, len as usize) {
            return Some(joined);
        }
        let narrow = left_head.flags & right_head.flags & ONE_BYTE != 0;
        // A short piece onto a short rope that no compiled loop carries is joined flat.
        let building = building
            || (right_head.len < ROPE_THRESHOLD
                && left_head.kind == ROPE
                && self.len_of(StringId::from_raw(self.payload(left).1)) < ROPE_THRESHOLD);
        if narrow
            && len >= ROPE_THRESHOLD
            && (building || left_head.flags & TIP != 0)
            && let Some(joined) = self.join_at_tip(left, &left_head, right, len, building)
        {
            return Some(joined);
        }
        if len < ROPE_THRESHOLD {
            // Both halves are flat, copied at the width both have, narrowed where possible.
            // SAFETY: both strings are values the caller holds, and nothing is collected here.
            if let (Some(head), Some(tail)) = unsafe { (self.lend(left), self.lend(right)) } {
                let fits = |text: TextRef<'_>| match text {
                    TextRef::Latin1(_) => true,
                    TextRef::Utf16(units) => units.iter().all(|&unit| unit <= 0xff),
                };
                let wide = !(narrow || fits(head) && fits(tail));
                let (id, at) = self.alloc_flat(len, wide);
                // SAFETY: the fresh payload has room for both at the width, and where it is a byte
                // every unit fits in one. The halves are other cells.
                unsafe {
                    put_units(at, wide, 0, head);
                    put_units(at, wide, head.len(), tail);
                }
                return Some(id);
            }
            let mut units = Vec::with_capacity(len as usize);
            self.append_units(left, &mut units);
            self.append_units(right, &mut units);
            return Some(self.from_units(&units));
        }
        let id = self.alloc_cell(
            ROPE,
            if narrow { ONE_BYTE } else { 0 },
            len,
            2 * size_of::<u32>(),
        );
        // SAFETY: the fresh rope's one granule of payload.
        unsafe {
            let at = self.head(id).add(1).cast::<u32>();
            at.write(left.raw());
            at.add(1).write(right.raw());
        }
        Some(id)
    }

    /// A long join of two one-byte strings onto a buffer ([`TIP`]).
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn join_at_tip(
        &mut self,
        left: StringId,
        left_head: &Head,
        right: StringId,
        len: u32,
        building: bool,
    ) -> Option<StringId> {
        let tip = left_head.flags & TIP != 0;
        if tip && len <= u32::from(left_head.spare) * GRANULE as u32 {
            // A building join lays a rope's right half out, a byte a unit, as the caller asked, and
            // goes on writing after the tip.
            if building {
                self.flatten(right);
            }
            // SAFETY: as below, before anything is made.
            let Some(TextRef::Latin1(_)) = (unsafe { self.lend(right) }) else {
                return None;
            };
            let buffer = if left_head.kind == SLICE {
                self.payload(left).0
            } else {
                left.raw()
            };
            let view = self.alloc_cell(SLICE, ONE_BYTE | TIP, len, 2 * size_of::<u32>());
            // SAFETY: the fresh view's header and payload. The buffer's bytes after `left`'s units,
            // which only its tip writes, have room for `right`'s. `right` is a value the caller
            // holds, flat, and lies elsewhere. Nothing is collected here.
            unsafe {
                let head = self.head(view);
                (*head).units = left_head.units;
                (*head).spare = left_head.spare;
                let at = head.add(1).cast::<u32>();
                at.write(buffer);
                at.add(1).write(0);
                let Some(TextRef::Latin1(bytes)) = self.lend(right) else {
                    unreachable!("asked above")
                };
                let to = std::ptr::with_exposed_provenance_mut::<u8>(left_head.units as usize);
                copy_bytes(to.add(left_head.len as usize), bytes.as_ptr(), bytes.len());
                (*self.head(left)).flags &= !TIP;
            }
            return Some(view);
        }
        // A rope with a long right half had something put before the loop's string. Copied out for
        // the next piece, a loop that puts pieces at both ends copied the whole string every turn,
        // so it stays a rope.
        let put_before = left_head.kind == ROPE
            && self.len_of(StringId::from_raw(self.payload(left).1)) >= ROPE_THRESHOLD;
        if !building || put_before {
            return None;
        }
        self.copy_to_buffer(left, right, len)
    }

    /// Copies a one-byte join into a buffer of twice its length, which it tips.
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a payload starts on a granule, after a header of three"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn copy_to_buffer(&mut self, left: StringId, right: StringId, len: u32) -> Option<StringId> {
        if len > TIP_MOST {
            return None;
        }
        self.flatten(left);
        self.flatten(right);
        let room = len
            .saturating_mul(2)
            .clamp(64, TIP_MOST)
            .next_multiple_of(GRANULE as u32);
        let id = if external(room as usize) {
            let at = Box::into_raw(Box::<[u8]>::new_uninit_slice(room as usize)).cast::<u8>();
            let id = self.own_external(at, len, false);
            self.external += (room - len) as usize;
            self.note_growth((room - len) as usize);
            id
        } else {
            let id = self.alloc_cell(NARROW, ONE_BYTE, len, room as usize);
            // SAFETY: the fresh cell's payload of `room` bytes. Its last granule noughts first, as
            // `alloc_flat`'s.
            unsafe {
                let head = self.head(id);
                let at = head.add(1).cast::<u8>();
                at.add(room as usize - GRANULE).cast::<u64>().write(0);
                (*head).units = at.addr() as u64;
            }
            id
        };
        // SAFETY: the fresh buffer's header, and its `room` bytes, `len` of them written from the
        // halves, laid out above, a byte a unit as the caller asked, and elsewhere.
        unsafe {
            let head = self.head(id);
            (*head).flags |= TIP;
            (*head).spare = (room / GRANULE as u32) as u16;
            let at = std::ptr::with_exposed_provenance_mut::<u8>((*head).units as usize);
            let (Some(head_text), Some(tail_text)) = (self.lend(left), self.lend(right)) else {
                unreachable!("laid out above")
            };
            put_units(at, false, 0, head_text);
            put_units(at, false, head_text.len(), tail_text);
        }
        Some(id)
    }

    /// A short join of two canonical strings as the canonical string it spells.
    fn join_names(&mut self, left: StringId, right: StringId, len: usize) -> Option<StringId> {
        if len > NAME_JOIN {
            return None;
        }
        // The product's high bits, a handle counts granules, and its low bits are alike from one
        // string to the next. Past the head, which holds the epoch.
        let (slot, epoch) = (1 + join_slot(left, right), self.joined[0][0]);
        let [was_left, was_right, result, written] = self.joined[slot];
        if was_left == left.raw() && was_right == right.raw() && written == epoch {
            return Some(StringId::from_raw(result - 1));
        }
        if !self.is_canonical(left) || !self.is_canonical(right) {
            return None;
        }
        let (Some(TextRef::Latin1(head)), Some(TextRef::Latin1(tail))) =
            (self.flat_of(left), self.flat_of(right))
        else {
            return None;
        };
        let mut spelled = [0u8; NAME_JOIN];
        spelled[..head.len()].copy_from_slice(head);
        spelled[head.len()..len].copy_from_slice(tail);
        let joined = match self.lookup_units(&spelled[..len]) {
            Some(canonical) => canonical,
            None => self.from_latin1(&spelled[..len]),
        };
        self.joined[slot] = [left.raw(), right.raw(), joined.raw() + 1, epoch];
        Some(joined)
    }

    /// Code units `from..to` of a flat string or view, a copy at the narrowest width.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn extract(&mut self, id: StringId, from: u32, to: u32) -> StringId {
        if from >= to {
            return self.empty;
        }
        // Every caller keeps to the string, and the copy below reads its units unchecked.
        assert!(to <= self.len_of(id), "a piece past its string's end");
        // A long piece is a view where its parent is not much longer.
        if to - from >= rockjumper_jit::abi::SLICE_VIEW {
            return self.substring(id, from, to);
        }
        // A short piece of a one-byte string is copied straight.
        let head = self.read(id);
        if head.units & Self::TWO_BYTE == 0 && head.units != 0 && to - from >= 2 {
            let len = to - from;
            let (made, at) = self.alloc_flat(len, false);
            let units = std::ptr::with_exposed_provenance::<u8>(head.units as usize);
            // SAFETY: the parent's units `from..to` lie in its payload, which making a string
            // neither moves nor frees, and the fresh payload has room for `len` bytes.
            unsafe { copy_bytes(at, units.add(from as usize), len as usize) };
            return made;
        }
        // SAFETY: the string is a value the caller holds, and nothing is collected here.
        let text = unsafe { self.lend(id) }
            .expect("extracted from a flat string")
            .slice(from as usize, to as usize);
        match text {
            TextRef::Latin1(bytes) => self.from_latin1(bytes),
            TextRef::Utf16(units) => self.from_units(units),
        }
    }

    /// [`Self::extract`], or the canonical string with these units for short Latin-1 text.
    pub(crate) fn extract_key(&mut self, id: StringId, from: u32, to: u32) -> StringId {
        if to.saturating_sub(from) <= 32
            // SAFETY: as in `extract`.
            && let Some(TextRef::Latin1(bytes)) = unsafe { self.lend(id) }.map(|text| text.slice(from as usize, to as usize))
            && let Some(canonical) = self.lookup_units(bytes)
        {
            return canonical;
        }
        self.extract(id, from, to)
    }

    /// A slice, by code unit. The caller has already clamped the range.
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn substring(&mut self, id: StringId, start: u32, end: u32) -> StringId {
        if start >= end {
            return self.empty;
        }
        // Every caller clamps, and a range past the end would make a view over units past its
        // parent's.
        assert!(end <= self.len_of(id), "a piece past its string's end");
        if start == 0 && end == self.len_of(id) {
            return id;
        }
        self.flatten(id);
        let (from, len) = (start, end - start);
        // The flat string whose units these are, a view's parent, a laid-out rope's flat string.
        let head = self.read(id);
        let (parent, start) = match head.kind {
            SLICE => {
                let (parent, offset) = self.payload(id);
                (StringId::from_raw(parent), offset + start)
            }
            LAID => (StringId::from_raw(self.payload(id).0), start),
            _ => (id, start),
        };
        // Repeated suffixes do not copy, and no view retains more than four times its size.
        let parent_head = self.read(parent);
        if len >= rockjumper_jit::abi::SLICE_VIEW
            && u64::from(parent_head.len) <= u64::from(len) * 4
        {
            let width = if parent_head.units & Self::TWO_BYTE == 0 {
                1
            } else {
                2
            };
            let view = self.alloc_cell(
                SLICE,
                parent_head.flags & ONE_BYTE,
                len,
                2 * size_of::<u32>(),
            );
            // SAFETY: the fresh view's header and its one granule of payload.
            unsafe {
                let head = self.head(view);
                (*head).units = parent_head.units + u64::from(start) * width;
                let at = head.add(1).cast::<u32>();
                at.write(parent.raw());
                at.add(1).write(start);
            }
            return view;
        }
        // From the string itself, which is laid out, a view a tip made runs past its parent's
        // length.
        // SAFETY: the string is the caller's, and nothing is collected here.
        let piece = unsafe { self.lend(id) }
            .expect("laid out above")
            .slice(from as usize, end as usize);
        self.flat_from(piece)
    }

    /// The length in code units, without flattening, one load.
    #[inline(always)]
    #[must_use]
    pub(crate) fn len_of(&self, id: StringId) -> u32 {
        // SAFETY: as `read`.
        unsafe { (*self.head(id)).len }
    }

    /// Whether every code unit is held, or will be laid out, a byte each.
    #[inline]
    #[must_use]
    pub(crate) fn is_narrow(&self, id: StringId) -> bool {
        self.read(id).flags & ONE_BYTE != 0
    }

    /// The units word, zero for a rope, whose units are nowhere yet.
    #[inline(always)]
    fn units_word(&self, id: StringId) -> u64 {
        // SAFETY: as `read`.
        unsafe { (*self.head(id)).units }
    }

    /// The code units, laying the string out if it is still a rope.
    #[inline]
    pub(crate) fn flatten(&mut self, id: StringId) -> TextRef<'_> {
        if self.units_word(id) == 0 {
            self.lay_out(id);
        }
        self.flat_of(id).expect("just flattened")
    }

    /// Lays a rope's leaves out as one flat string, which the rope then holds ([`LAID`]).
    ///
    /// The rope may be old, so the barrier remembers it.
    #[inline(never)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn lay_out(&mut self, id: StringId) {
        let head = self.read(id);
        let wide = head.flags & ONE_BYTE == 0;
        let (flat, at) = self.alloc_flat(head.len, wide);
        // SAFETY: the fresh payload has room for all the rope's units at its width, and where that
        // is a byte every leaf's units fit in one (a rope is narrow only where both its halves
        // are). The leaves are other cells.
        unsafe { self.write_flat(id, at, wide, 0) };
        let units = self.units_word(flat);
        // SAFETY: the rope's own header and its one granule of payload, which nothing else is
        // reading, collections run only between the table's calls.
        unsafe {
            let rope = self.head(id);
            (*rope).kind = LAID;
            (*rope).units = units;
            let payload = rope.add(1).cast::<u32>();
            payload.write(flat.raw());
            payload.add(1).write(0);
        }
        self.cage.remember(id.raw());
    }

    /// Writes a string's units at `to` from unit `at`, without a stack.
    ///
    /// # Safety
    /// As [`put_units`], for all the string's units.
    unsafe fn write_flat(&self, root: StringId, to: *mut u8, wide: bool, mut at: usize) {
        let mut id = root;
        loop {
            if let Some(text) = self.flat_of(id) {
                // SAFETY: the caller's.
                unsafe { put_units(to, wide, at, text) };
                return;
            }
            let (left, right) = self.payload(id);
            let (left, right) = (StringId::from_raw(left), StringId::from_raw(right));
            let left_len = self.len_of(left) as usize;
            let leans_left = left_len >= self.len_of(right) as usize;
            let (short, short_at) = if leans_left {
                (right, at + left_len)
            } else {
                (left, at)
            };
            match self.flat_of(short) {
                // SAFETY: the caller's, for the shorter half's units at their place.
                Some(text) => unsafe { put_units(to, wide, short_at, text) },
                // SAFETY: as above.
                None => unsafe { self.write_flat(short, to, wide, short_at) },
            }
            if leans_left {
                id = left;
            } else {
                at += left_len;
                id = right;
            }
        }
    }

    /// Calls `visit` with each flat piece of a string, left to right, iteratively.
    fn walk_leaves<'s>(&'s self, root: StringId, visit: &mut impl FnMut(TextRef<'s>)) {
        // Down each left spine, the right halves kept in a fixed array, then a vector.
        let (mut kept, mut depth, mut spilled) = ([0u32; 32], 0usize, Vec::new());
        let mut id = root;
        loop {
            if let Some(text) = self.flat_of(id) {
                visit(text);
                id = match spilled.pop() {
                    Some(next) => StringId::from_raw(next),
                    None if depth > 0 => {
                        depth -= 1;
                        StringId::from_raw(kept[depth])
                    }
                    None => return,
                };
                continue;
            }
            let (left, right) = self.payload(id);
            if depth < kept.len() {
                kept[depth] = right;
                depth += 1;
            } else {
                spilled.push(right);
            }
            id = StringId::from_raw(left);
        }
    }

    /// [`Strings::walk_leaves`], gathered, each non-empty flat piece of a string, left to right.
    pub(crate) fn leaves<'s>(&'s self, root: StringId, into: &mut Vec<TextRef<'s>>) {
        self.walk_leaves(root, &mut |text| {
            if !text.is_empty() {
                into.push(text);
            }
        });
    }

    /// The contiguous text where the string is flat, `None` for a rope.
    #[inline(always)]
    #[must_use]
    pub(crate) fn flat_of(&self, id: StringId) -> Option<TextRef<'_>> {
        let head = self.read(id);
        if head.units == 0 {
            return None;
        }
        // SAFETY: a live string's units word, not zero.
        Some(unsafe { text_at(head.units, head.len) })
    }

    /// The first code unit, where it can be had without laying anything out.
    #[inline]
    #[must_use]
    pub(crate) fn first_unit(&self, id: StringId) -> Option<u16> {
        let text = self.flat_of(id)?;
        match text {
            TextRef::Latin1(bytes) => bytes.first().map(|&byte| u16::from(byte)),
            TextRef::Utf16(units) => units.first().copied(),
        }
    }

    /// Whether two short flat strings hold the same units, answered without a call.
    ///
    /// Sixteen bytes pack into a `u128`, so it is two packs and one compare. It repeats the length
    /// check.
    #[inline]
    #[must_use]
    pub(crate) fn same_short(&self, a: StringId, b: StringId) -> Option<bool> {
        /// Up to sixteen bytes, packed low-first. Longer says so by answering `None`.
        #[inline]
        fn packed(bytes: &[u8]) -> Option<u128> {
            if bytes.len() > 16 {
                return None;
            }
            let mut word = 0u128;
            for (i, &byte) in bytes.iter().enumerate() {
                word |= u128::from(byte) << (i * 8);
            }
            Some(word)
        }
        let (TextRef::Latin1(left), TextRef::Latin1(right)) = (self.flat_of(a)?, self.flat_of(b)?)
        else {
            return None;
        };
        if left.len() != right.len() {
            return None;
        }
        Some(packed(left)? == packed(right)?)
    }

    /// `s[i]` for the interpreter, the one-unit string at an index ([`Strings::singles`]).
    #[inline]
    #[must_use]
    pub(crate) fn single_at(&self, id: StringId, index: u32) -> Option<u64> {
        let head = self.read(id);
        if index >= head.len || head.units == 0 {
            return None;
        }
        // SAFETY: a live string's units word, not zero. `index` is below its length, so the unit
        // read is one of its units.
        let unit = match unsafe { text_at(head.units, head.len) } {
            // SAFETY: as above, inside the length.
            TextRef::Latin1(bytes) => u16::from(unsafe { *bytes.get_unchecked(index as usize) }),
            // SAFETY: as above.
            TextRef::Utf16(units) => unsafe { *units.get_unchecked(index as usize) },
        };
        self.singles.values.get(usize::from(unit)).copied()
    }

    /// The code unit at an index, or `None` past the end.
    pub(crate) fn unit_at(&mut self, id: StringId, index: u32) -> Option<u16> {
        if index >= self.len_of(id) {
            return None;
        }
        self.flatten(id).unit(index as usize)
    }

    /// Where `needle` first appears in `haystack` at or after `from`, in code units.
    ///
    /// Both are laid out first, and then neither is copied, `indexOf` in a loop over a long string
    /// is the one place where materializing the code units turns a search into a copy.
    pub(crate) fn find(
        &mut self,
        haystack: StringId,
        needle: StringId,
        from: usize,
    ) -> Option<usize> {
        if let (Some(hay), Some(pin)) = (self.flat_of(haystack), self.flat_of(needle)) {
            return hay.find(pin, from);
        }
        self.flatten(haystack);
        self.flatten(needle);
        let (Some(hay), Some(pin)) = (self.flat_of(haystack), self.flat_of(needle)) else {
            unreachable!("just flattened")
        };
        hay.find(pin, from)
    }

    /// Every place `needle` begins in `haystack`, at most `most` of them.
    pub(crate) fn find_all(
        &mut self,
        haystack: StringId,
        needle: StringId,
        most: usize,
    ) -> Vec<usize> {
        self.flatten(haystack);
        self.flatten(needle);
        let (Some(hay), Some(pin)) = (self.flat_of(haystack), self.flat_of(needle)) else {
            unreachable!("just flattened")
        };
        let step = pin.len().max(1);
        let mut found = Vec::new();
        let mut from = 0;
        while found.len() < most
            && from <= hay.len()
            && let Some(at) = hay.find(pin, from)
        {
            found.push(at);
            from = at + step;
        }
        found
    }

    /// Whether `needle` is at `at` in `haystack`, `startsWith` and `endsWith`, neither widened.
    pub(crate) fn is_at(&mut self, haystack: StringId, needle: StringId, at: usize) -> bool {
        // Both flat already, nearly always, read where they are, nothing laid out.
        if let (Some(hay), Some(pin)) = (self.flat_of(haystack), self.flat_of(needle)) {
            return hay.is_at(pin, at);
        }
        self.flatten(haystack);
        self.flatten(needle);
        let (Some(hay), Some(pin)) = (self.flat_of(haystack), self.flat_of(needle)) else {
            unreachable!("just flattened")
        };
        hay.is_at(pin, at)
    }

    /// A string built by a [`TextBuilder`], its buffer taken over where long.
    pub(crate) fn from_builder(&mut self, built: TextBuilder) -> StringId {
        let bytes = match &built {
            TextBuilder::Latin1(bytes) => bytes.len(),
            TextBuilder::Utf16(units) => units.len() * 2,
        };
        if external(bytes) {
            return self.from_text(built.finish());
        }
        self.flat_from(built.as_ref())
    }

    /// The same, searching backwards from `from`.
    pub(crate) fn rfind(
        &mut self,
        haystack: StringId,
        needle: StringId,
        from: usize,
    ) -> Option<usize> {
        if let (Some(hay), Some(pin)) = (self.flat_of(haystack), self.flat_of(needle)) {
            return hay.rfind(pin, from);
        }
        self.flatten(haystack);
        self.flatten(needle);
        let (Some(hay), Some(pin)) = (self.flat_of(haystack), self.flat_of(needle)) else {
            unreachable!("just flattened")
        };
        hay.rfind(pin, from)
    }

    /// The string as Rust text, `U+FFFD` for unpaired surrogates, for messages, names and sources.
    pub(crate) fn to_rust_string(&mut self, id: StringId) -> String {
        match self.flatten(id) {
            TextRef::Latin1(bytes) => latin1_to_string(bytes),
            // One pass for valid UTF-16, as nearly all text is, and a lossy one for the rest.
            TextRef::Utf16(units) => {
                String::from_utf16(units).unwrap_or_else(|_| String::from_utf16_lossy(units))
            }
        }
    }

    /// The string's own bytes where it is one byte a unit, else `None`.
    ///
    /// The address is fixed while the string lives.
    pub(crate) fn narrow_bytes(&mut self, id: StringId) -> Option<(*const u8, usize)> {
        match self.flatten(id) {
            TextRef::Latin1(bytes) => Some((bytes.as_ptr(), bytes.len())),
            TextRef::Utf16(_) => None,
        }
    }

    /// The string as WTF-8, which loses nothing, what source text is read from.
    pub(crate) fn to_wtf8(&mut self, id: StringId) -> Vec<u8> {
        let mut out = Vec::new();
        rockjumper_syntax::utf16_to_wtf8(self.flatten(id), &mut out);
        out
    }

    /// Appends the string's WTF-8 to `out`, read where its units are, laying nothing out.
    pub(crate) fn append_wtf8(&self, id: StringId, out: &mut Vec<u8>) {
        if let Some(text) = self.flat_of(id) {
            write_wtf8(&[text], out);
            return;
        }
        let mut pieces = Vec::new();
        self.leaves(id, &mut pieces);
        write_wtf8(&pieces, out);
    }

    /// [`Strings::to_wtf8`] into a program's buffer, written once at its size.
    pub(crate) fn to_wtf8_shared(&self, id: StringId) -> std::rc::Rc<[u8]> {
        let mut pieces = Vec::new();
        self.leaves(id, &mut pieces);
        let mut bytes =
            std::rc::Rc::<[u8]>::new_uninit_slice(rockjumper_syntax::wtf8_len_of(&pieces));
        let out = std::rc::Rc::get_mut(&mut bytes).expect("a buffer just made has one owner");
        rockjumper_syntax::utf16_to_wtf8_into(&pieces, out);
        // SAFETY: `utf16_to_wtf8_into` wrote every byte of the buffer, or panicked.
        unsafe { bytes.assume_init() }
    }

    /// Whether two laid-out strings hold the same text, `None` where either is a rope.
    #[must_use]
    pub(crate) fn same_flat(&self, a: StringId, b: StringId) -> Option<bool> {
        if let Some(same) = self.same_by_id(a, b) {
            return Some(same);
        }
        let (left, right) = (self.flat_of(a)?, self.flat_of(b)?);
        Some(left == right)
    }

    /// Whether two strings hold the same text, where their ids alone can say.
    ///
    /// Canonical strings are equal exactly when identical.
    #[inline]
    fn same_by_id(&self, a: StringId, b: StringId) -> Option<bool> {
        if a == b {
            return Some(true);
        }
        Some(self.canonical_of(a)? == self.canonical_of(b)?)
    }

    /// A string's content-hash word.
    #[inline(always)]
    fn hash_word(&self, id: StringId) -> u32 {
        // SAFETY: as `read`.
        unsafe { (*self.head(id)).hash }
    }

    /// Writes a string's content-hash word with release ordering ([`Reader::is_canonical`]).
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn set_hash_word(&mut self, id: StringId, word: u32) {
        // SAFETY: a live string's header, which nothing else writes, collections run only between
        // the table's calls.
        unsafe {
            std::sync::atomic::AtomicU32::from_ptr(&raw mut (*self.head(id)).hash)
                .store(word, std::sync::atomic::Ordering::Release);
        };
    }

    /// The strings as the builder's thread reads them ([`Reader`]).
    pub(crate) fn reader(&self) -> Reader {
        Reader(self.cage.base())
    }

    /// What tells a string made from now on from one made before ([`Fresh`]).
    ///
    /// [`Fresh`]: super::cage::Fresh
    pub(crate) fn fresh_since_now(&self) -> super::cage::Fresh {
        self.cage.fresh_since_now()
    }

    /// The canonical string with this one's text, where known without reading it.
    #[inline]
    #[must_use]
    pub(crate) fn canonical_of(&self, id: StringId) -> Option<StringId> {
        let word = self.hash_word(id);
        if word & Self::INTERNED != 0 {
            Some(id)
        } else {
            let canonical =
                (word & Self::FORWARD != 0).then(|| StringId::from_raw(word & Self::HASH));
            // A sweep's plan keeps a forward only where both its ends live.
            debug_assert!(
                canonical.is_none_or(|name| self.is_live(name)),
                "a string forwards to a name that is gone"
            );
            canonical
        }
    }

    /// Whether `id` holds the text whose canonical string is `name`, by its header alone.
    #[inline(always)]
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn settled_by_head(
        &self,
        id: StringId,
        name: Option<StringId>,
        hash: u32,
        len: u32,
    ) -> Option<bool> {
        // SAFETY: as `read`, one word of it after another.
        let (word, held) = unsafe { ((*self.head(id)).hash, (*self.head(id)).len) };
        let filed = if word & Self::INTERNED != 0 {
            if name.is_some() {
                return Some(Some(id) == name);
            }
            word & Self::HASH
        } else if word & Self::FORWARD != 0 {
            let twin = word & Self::HASH;
            if name.is_some() {
                return Some(Some(StringId::from_raw(twin)) == name);
            }
            self.filed_hash(twin)
        } else {
            return (held != len).then_some(false);
        };
        (held != len || filed != hash).then_some(false)
    }

    /// Whether two strings hold the same code units.
    ///
    /// Identical handles answer immediately, which is why internalizing names pays, two property
    /// keys are almost always the same handle or obviously different lengths.
    pub(crate) fn equals(&mut self, a: StringId, b: StringId) -> bool {
        if a == b {
            return true;
        }
        if self.len_of(a) != self.len_of(b) {
            return false;
        }
        if let Some(same) = self.same_by_id(a, b) {
            return same;
        }
        self.flatten(a);
        self.flatten(b);
        let (Some(left), Some(right)) = (self.flat_of(a), self.flat_of(b)) else {
            unreachable!("both were just flattened");
        };
        left == right
    }

    /// Whether a string equals Rust text.
    pub(crate) fn equals_str(&mut self, id: StringId, text: &str) -> bool {
        self.flatten(id).eq_str(text)
    }

    /// A content hash, one load where it was asked for before.
    #[inline]
    pub(crate) fn hash_of(&mut self, id: StringId) -> u32 {
        let word = self.hash_word(id);
        // A forward's word holds its twin's id where its hash would be.
        if word & Self::HASH != 0 && word & (Self::INTERNED | Self::FORWARD) != Self::FORWARD {
            return word & Self::HASH;
        }
        self.hash_of_first(id)
    }

    /// Hashes a string not yet hashed, or takes its twin's, and keeps the answer.
    #[inline(never)]
    fn hash_of_first(&mut self, id: StringId) -> u32 {
        if let Some(twin) = self.forward_of(id) {
            return self.filed_hash(twin.raw());
        }
        let seed = self.singles.seed;
        let hash = Self::fold(self.flatten(id).code_unit_hash(seed));
        let held = self.hash_word(id);
        self.set_hash_word(id, held | hash);
        hash
    }

    /// A string's hash folded to thirty bits, never zero.
    #[inline]
    fn fold(full: u64) -> u32 {
        ((((full >> 32) as u32) ^ (full as u32)) & Self::HASH) | 1
    }

    /// In a content-hash word, the hash's bits.
    const HASH: u32 = (1 << 30) - 1;
    /// In a content-hash word, the string is canonical (`rockjumper_jit::abi::INTERNED`).
    const INTERNED: u32 = 1 << 31;
    const _INTERNED_CONTRACT: () = assert!(
        Self::INTERNED == rockjumper_jit::abi::INTERNED,
        "compiled code relies on the abi's `INTERNED`"
    );
    /// In a content-hash word, the string is a property name as it is, no index.
    const NAME: u32 = 1 << 30;
    /// Without [`Strings::INTERNED`], the string forwards to the twin in its low thirty bits.
    const FORWARD: u32 = Self::NAME;
    const _FORWARD_CONTRACT: () = assert!(
        Self::FORWARD == rockjumper_jit::abi::FORWARD && Self::HASH == rockjumper_jit::abi::TWIN,
        "compiled code relies on the abi's `FORWARD` and `TWIN`"
    );
    const _HANDLES_FIT: () = assert!(
        CAGE / GRANULE <= Self::HASH as usize + 1,
        "every handle of the cage fits the forward word's low bits"
    );

    /// The hash a canonical string was filed under.
    #[inline]
    fn filed_hash(&self, raw: u32) -> u32 {
        self.hash_word(StringId::from_raw(raw)) & Self::HASH
    }

    /// Whether the string is known to be a property name as it stands ([`Strings::NAME`]).
    #[inline]
    #[must_use]
    pub(crate) fn is_name(&self, id: StringId) -> bool {
        self.hash_word(id) & (Self::INTERNED | Self::NAME) == Self::INTERNED | Self::NAME
    }

    /// The canonical twin a string was found to stand for ([`Strings::forward`]), if it was.
    #[inline]
    #[must_use]
    pub(crate) fn forward_of(&self, id: StringId) -> Option<StringId> {
        let word = self.hash_word(id);
        (word & (Self::INTERNED | Self::FORWARD) == Self::FORWARD)
            .then(|| StringId::from_raw(word & Self::HASH))
    }

    /// Remembers that `from` has `to` for its canonical twin.
    ///
    /// Weak, and taken back if the twin dies ([`Strings::drop_forwards`]).
    fn forward(&mut self, from: StringId, to: StringId) {
        self.set_hash_word(from, to.raw() | Self::FORWARD);
        self.forwarded.push(from);
    }

    /// After marking, takes back forwards to unmarked twins and forgets unmarked strings.
    fn drop_forwards(&mut self) {
        let mut held = std::mem::take(&mut self.forwarded);
        held.retain(|&from| {
            let twin = self.forward_of(from);
            if self.is_marked(from) && twin.is_some_and(|twin| self.is_marked(twin)) {
                return true;
            }
            if twin.is_some() {
                self.set_hash_word(from, 0);
            }
            false
        });
        self.forwarded = held;
    }

    /// Says that a canonical string is a property name as it stands, no array index.
    #[inline]
    pub(crate) fn note_name(&mut self, id: StringId) {
        let word = self.hash_word(id);
        if word & Self::INTERNED != 0 {
            self.set_hash_word(id, word | Self::NAME);
        }
    }

    /// Appends a string's code units to a buffer.
    pub(crate) fn append_units(&self, id: StringId, out: &mut Vec<u16>) {
        self.walk_leaves(id, &mut |text| match text {
            TextRef::Latin1(slice) => out.extend(slice.iter().map(|&b| u16::from(b))),
            TextRef::Utf16(slice) => out.extend_from_slice(slice),
        });
    }

    /// A copy of the code units.
    pub(crate) fn to_units(&self, id: StringId) -> Vec<u16> {
        let mut out = Vec::with_capacity(self.len_of(id) as usize);
        self.append_units(id, &mut out);
        out
    }

    /// A copy of the code units, a byte each where narrow.
    #[expect(
        clippy::wrong_self_convention,
        reason = "converts the string `id` names, not the table, which it flattens on the way as `to_units` does"
    )]
    fn to_own_units(&mut self, id: StringId) -> Held {
        if self.is_narrow(id) {
            let mut out: Vec<u8> = Vec::with_capacity(self.len_of(id) as usize);
            self.flatten(id);
            self.walk_leaves(id, &mut |text| match text {
                TextRef::Latin1(slice) => out.extend_from_slice(slice),
                // A narrow string holds every unit a byte each, and a rope records that of its
                // halves.
                TextRef::Utf16(slice) => out.extend(slice.iter().map(|&unit| unit as u8)),
            });
            return Held::Narrow(std::rc::Rc::new(out));
        }
        Held::Wide(std::rc::Rc::new(self.to_units(id)))
    }

    /// Where a view lies, its flat parent, start and length, `None` for no view.
    #[must_use]
    pub(crate) fn view_of(&self, id: StringId) -> Option<(StringId, u32, u32)> {
        let head = self.read(id);
        (head.kind == SLICE)
            .then(|| {
                let (parent, start) = self.payload(id);
                (StringId::from_raw(parent), start, head.len)
            })
            .filter(|&(parent, start, len)| start + len <= self.len_of(parent))
    }

    /// The code units, shared with whoever asked for them lately.
    ///
    /// For a reader that wants the same string over and over, a global search, which runs its
    /// pattern once per match, and will not change them.
    pub(crate) fn shared_units(&mut self, id: StringId) -> SharedUnits {
        // Sibling views share the parent's conversion too. Otherwise consuming a Latin-1
        // suffix with a regexp would still widen the entire remaining input after every token.
        let (parent, start, len) = match self.view_of(id) {
            Some((parent, start, len)) => (parent, start as usize, len as usize),
            None => (id, 0, self.len_of(id) as usize),
        };
        let end = start + len;
        if let Some(at) = self.flattened.iter().position(|(held, _)| *held == parent) {
            // Newest last, so that what is asked for keeps its place.
            let (id, units) = self.flattened.remove(at);
            self.flattened.push((id, units.clone()));
            return SharedUnits {
                held: units,
                start,
                end,
            };
        }
        let units = self.to_own_units(parent);
        if self.flattened.len() >= FLATTENED {
            self.flattened.remove(0);
        }
        self.flattened.push((parent, units.clone()));
        SharedUnits {
            held: units,
            start,
            end,
        }
    }

    /// Whether a string is the canonical one for its contents.
    #[must_use]
    pub(crate) fn is_canonical(&self, id: StringId) -> bool {
        self.hash_word(id) & Self::INTERNED != 0
    }

    /// The one canonical string with these contents, making it if there is not one yet.
    ///
    /// Every property key goes through here, which is what makes comparing two keys a `u32`
    /// compare rather than a memcmp.
    pub(crate) fn intern(&mut self, id: StringId) -> StringId {
        // A canonical string is its own answer, as its word says.
        if let Some(twin) = self.twin(id) {
            return twin;
        }
        let hash = self.hash_of(id);
        self.insert_interned(hash, id);
        id
    }

    /// The canonical string with this one's text, looked for but never made.
    pub(crate) fn twin(&mut self, id: StringId) -> Option<StringId> {
        if let Some(canonical) = self.canonical_of(id) {
            return Some(canonical);
        }
        let hash = self.hash_of(id);
        let existing = self.probe(hash, id)?;
        self.forward(id, existing);
        Some(existing)
    }

    /// The canonical string for some Rust text, looked for before anything is allocated.
    pub(crate) fn intern_str(&mut self, text: &str) -> StringId {
        if let Some(existing) = self.lookup_str(text) {
            return existing;
        }
        // A wide name is built then looked up, the fresh one left to collect.
        let fresh = self.from_str(text);
        self.intern(fresh)
    }

    /// The internalized string with these contents, if there already is one.
    ///
    /// Allocates nothing. ASCII, which every name in the standard library is, is compared against
    /// the stored bytes directly.
    #[must_use]
    pub(crate) fn lookup_str(&self, text: &str) -> Option<StringId> {
        if !text.is_ascii() {
            // A wide name would have to be re-encoded to be compared, and the caller's slow path
            // handles it.
            return None;
        }
        self.lookup_units(text.as_bytes())
    }

    /// The same for narrow code units.
    #[must_use]
    fn lookup_units(&self, units: &[u8]) -> Option<StringId> {
        let wanted = TextRef::Latin1(units);
        let hash = Self::fold(wanted.code_unit_hash(self.singles.seed));
        let mut i = Self::home(hash, self.mask);
        loop {
            let entry = self.interned[i];
            if entry == 0 {
                return None;
            }
            let candidate = Self::entry_string(entry);
            if Self::entry_hash(entry) == hash
                && self.flat_of(candidate).is_some_and(|flat| flat == wanted)
            {
                return Some(candidate);
            }
            i = (i + 1) & self.mask;
        }
    }

    /// Looks for an internalized string with this hash and these contents.
    fn probe(&mut self, hash: u32, wanted: StringId) -> Option<StringId> {
        let mut i = Self::home(hash, self.mask);
        loop {
            let entry = self.interned[i];
            if entry == 0 {
                return None;
            }
            if Self::entry_hash(entry) == hash {
                let candidate = Self::entry_string(entry);
                if candidate == wanted || self.equals(candidate, wanted) {
                    return Some(candidate);
                }
            }
            i = (i + 1) & self.mask;
        }
    }

    /// Where a hash's probe of the canonical table begins, its bits above the lowest.
    #[inline]
    fn home(hash: u32, mask: usize) -> usize {
        (hash >> 1) as usize & mask
    }

    /// An entry of the canonical table, the hash above the handle plus one.
    #[inline]
    fn entry(hash: u32, id: StringId) -> u64 {
        (u64::from(hash) << 32) | u64::from(id.raw() + 1)
    }

    /// The hash an entry of the canonical table was filed under.
    #[inline]
    fn entry_hash(entry: u64) -> u32 {
        (entry >> 32) as u32
    }

    /// The string an entry of the canonical table holds.
    #[inline]
    fn entry_string(entry: u64) -> StringId {
        StringId::from_raw(entry as u32 - 1)
    }

    fn insert_interned(&mut self, hash: u32, id: StringId) {
        // As in `forward`, the canonical table is rebuilt only where a sweep counted a string dead.
        self.cage.note_hole_of(id.raw());
        let mut i = Self::home(hash, self.mask);
        while self.interned[i] != 0 {
            i = (i + 1) & self.mask;
        }
        self.interned[i] = Self::entry(hash, id);
        self.young_interned.push(self.interned[i]);
        self.set_hash_word(id, hash | Self::INTERNED);
        self.interned_live += 1;
        if self.interned_live * 4 > self.interned.len() * 3 {
            self.grow_interned();
        }
    }

    fn grow_interned(&mut self) {
        let bigger = self.interned.len() * 2;
        let mask = bigger - 1;
        let mut table = vec![0u64; bigger];
        for &entry in &self.interned {
            if entry == 0 {
                continue;
            }
            let mut i = Self::home(Self::entry_hash(entry), mask);
            while table[i] != 0 {
                i = (i + 1) & mask;
            }
            table[i] = entry;
        }
        self.interned = table;
        self.mask = mask;
    }

    /// Takes a dead entry out of the canonical table, Knuth's deletion for linear probing.
    fn remove_interned(&mut self, entry: u64) {
        let mask = self.mask;
        let mut hole = Self::home(Self::entry_hash(entry), mask);
        while self.interned[hole] != entry {
            if self.interned[hole] == 0 {
                return;
            }
            hole = (hole + 1) & mask;
        }
        self.remove_interned_at(hole);
    }

    /// Takes the entry at `hole` out, moving later entries back where their home allows.
    fn remove_interned_at(&mut self, mut hole: usize) {
        let mask = self.mask;
        let mut at = hole;
        loop {
            at = (at + 1) & mask;
            let held = self.interned[at];
            if held == 0 {
                break;
            }
            // `held` stays where its home lies cyclically after the hole and up to where it is.
            let home = Self::home(Self::entry_hash(held), mask);
            let stays = if hole <= at {
                hole < home && home <= at
            } else {
                hole < home || home <= at
            };
            if !stays {
                self.interned[hole] = held;
                hole = at;
            }
        }
        self.interned[hole] = 0;
        self.interned_live -= 1;
    }

    /// Takes every dead entry out of the canonical table in one pass after a major.
    fn sweep_interned(&mut self) {
        let mut at = 0;
        while at <= self.mask {
            let entry = self.interned[at];
            if entry != 0 && !self.is_live(Self::entry_string(entry)) {
                self.remove_interned_at(at);
                continue;
            }
            at += 1;
        }
        if self.interned_live * 8 < self.interned.len() && self.interned.len() > INITIAL_INTERNED {
            self.rebuild_interned();
        }
    }

    /// The entries of the last two periods and `young` whose strings died, out of the table.
    fn sweep_interned_of_two_periods(&mut self, young: &[u64]) {
        let before = std::mem::take(&mut self.interned_period_before);
        let since = std::mem::take(&mut self.interned_since_major);
        for &entry in before.iter().chain(&since).chain(young) {
            if !self.is_live(Self::entry_string(entry)) {
                self.remove_interned(entry);
            }
        }
        self.interned_period_before = before;
        self.interned_since_major = since;
        if self.interned_live * 8 < self.interned.len() && self.interned.len() > INITIAL_INTERNED {
            self.rebuild_interned();
        }
    }

    /// Whether every entry of the table names a live string, which the heap verifier asks.
    pub(crate) fn interned_all_live(&self) -> bool {
        self.interned
            .iter()
            .all(|&entry| entry == 0 || self.is_live(Self::entry_string(entry)))
    }

    /// Rebuilds the interning table from what survived a collection.
    fn rebuild_interned(&mut self) {
        let old = std::mem::take(&mut self.interned);
        let mut kept: Vec<u64> = Vec::new();
        for entry in old {
            if entry != 0 && self.is_live(Self::entry_string(entry)) {
                kept.push(entry);
            }
        }
        // Sized for what survived, not what the table once held.
        let wanted = (kept.len() * 2).next_power_of_two().max(INITIAL_INTERNED);
        self.interned = vec![0; wanted];
        self.mask = wanted - 1;
        self.interned_live = 0;
        for entry in kept {
            let mut i = Self::home(Self::entry_hash(entry), self.mask);
            while self.interned[i] != 0 {
                i = (i + 1) & self.mask;
            }
            self.interned[i] = entry;
            self.interned_live += 1;
        }
    }

    /// Marks a string reachable from any marking thread, answering what to trace next.
    pub(crate) fn mark(&self, id: StringId) -> Option<(StringId, StringId)> {
        // Most strings a minor reaches are old and marked, their heads not worth a read.
        if id.is_none() || self.cage.is_marked(id.raw()) {
            return None;
        }
        let head = self.read(id);
        if self
            .cage
            .mark_clear(id.raw(), HEAD_GRANULES + head.granules)
        {
            return None;
        }
        match head.kind {
            ROPE => {
                let (left, right) = self.payload(id);
                Some((StringId::from_raw(left), StringId::from_raw(right)))
            }
            SLICE | LAID => Some((StringId::from_raw(self.payload(id).0), StringId::NONE)),
            _ => None,
        }
    }

    /// Gives the free blocks' memory back, all but `keep`, answering the bytes.
    pub(crate) fn discard_free(&mut self, keep: usize) -> usize {
        self.cage.discard_free(keep)
    }

    /// Bytes the cage has taken from the system ([`Cage::held_bytes`]).
    ///
    /// [`Cage::held_bytes`]: super::cage::Cage::held_bytes
    #[must_use]
    pub(crate) fn held_bytes(&self) -> usize {
        self.cage.held_bytes()
    }

    /// A sweep's first part, the kept marks and the blocks to read ([`Cage::plan_sweep`]).
    pub(crate) fn plan_sweep(&mut self, minor: bool) -> SweepPlan {
        self.mark_kept();
        self.drop_forwards();
        self.cage.plan_sweep(minor)
    }

    /// The maps, for sweeping the plan's blocks on other threads.
    #[must_use]
    pub(crate) fn sweeper(&self) -> Sweeper {
        self.cage.sweeper()
    }

    /// A sweep's last part, freeing what nothing marked and repairing weak names.
    ///
    /// `part` where the sweep ends a major in part ([`Settled`]). Answers how many died.
    ///
    /// [`Settled`]: crate::engine::Settled
    #[expect(
        clippy::cast_ptr_alignment,
        reason = "a cell starts on a granule, eight bytes, of a reservation aligned to its whole size"
    )]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn finish_sweep(&mut self, minor: bool, part: bool, plan: &SweepPlan) -> u32 {
        let base = self.cage.base();
        let mut released = 0;
        let swept = self.cage.finish_sweep(minor, plan, |handle| {
            // SAFETY: a dead owner's cell, which the sweep has not written, its header as it was
            // made, an external string's, the only kind that owns, whose buffer nothing reads
            // again.
            released += unsafe {
                release_external(base.add(handle as usize * GRANULE).cast::<Head>().read())
            };
        });
        self.external -= released;
        self.cleared = false;
        let names_forgotten = std::mem::take(&mut self.names_forgotten);
        self.flattened.clear();
        self.forget_joins();
        self.allocated = 0;
        self.grown = false;
        // A young name that died leaves the table, survivors being old from now on.
        let young = std::mem::take(&mut self.young_interned);
        if minor {
            for entry in young {
                if self.is_live(Self::entry_string(entry)) {
                    self.interned_since_major.push(entry);
                } else {
                    self.remove_interned(entry);
                }
            }
        } else {
            if swept.dead > 0 && !names_forgotten {
                if part {
                    self.sweep_interned_of_two_periods(&young);
                } else {
                    self.sweep_interned();
                }
            }
            // One made while a deferred sweep waited is young still, the next minor's to decide, or
            // its entry would outlive it.
            let cage = &self.cage;
            let (young, old): (Vec<u64>, Vec<u64>) = young.into_iter().partition(|&entry| {
                let id = Self::entry_string(entry);
                cage.is_cell(id.raw()) && !cage.is_old(id.raw())
            });
            self.young_interned = young;
            // What this major marked once is the next one's to look at again.
            let mut period = std::mem::take(&mut self.interned_since_major);
            period.extend(old);
            period.retain(|&entry| self.is_live(Self::entry_string(entry)));
            self.interned_period_before = period;
        }
        assert!(
            !crate::switches::verify_heap() || self.interned_all_live(),
            "an interned entry outlived its string"
        );
        let live = self.live_bytes() + self.external;
        if minor {
            self.survived += live.saturating_sub(self.live_after);
            if self.survived > self.room && self.room < MAX_TEXT_ROOM {
                self.room = (self.room * 2).min(MAX_TEXT_ROOM);
                self.survived = 0;
            }
        }
        self.live_after = live;
        self.growth_limit = self.memory().max(self.room);
        swept.dead
    }

    /// Shrinks the young room back to its start ([`Strings::room`]).
    pub(crate) fn shrink_room(&mut self) {
        self.room = MIN_TEXT_GROWTH;
        self.survived = 0;
        self.growth_limit = self.growth_limit.min(self.memory().max(self.room));
    }

    /// Forgets what could hand the program a dead string before its sweep.
    pub(crate) fn forget_dead_names(&mut self) {
        self.flattened.clear();
        self.forget_joins();
        self.sweep_interned();
        self.names_forgotten = true;
    }

    /// The whole of a sweep on this thread, for the tests.
    #[cfg(test)]
    fn sweep(&mut self, minor: bool) -> u32 {
        let mut plan = self.plan_sweep(minor);
        plan.sweep_alone(self.sweeper());
        self.finish_sweep(minor, false, &plan)
    }

    /// The old strings written since the last collection, ropes laid out since.
    #[must_use]
    pub(crate) fn old_dirty(&mut self) -> Vec<StringId> {
        self.cage
            .dirty_cells()
            .into_iter()
            .map(StringId::from_raw)
            .collect()
    }

    /// For a diagnosis, whether a string is a cell, young, remembered or marked.
    #[must_use]
    pub(crate) fn gen_probe(&self, id: StringId) -> (bool, bool, bool, bool) {
        let marked = self.cage.is_marked(id.raw());
        (self.is_live(id), !marked, false, marked)
    }

    /// Forgets one mark, so that tracing it happens again.
    pub(crate) fn unmark(&mut self, id: StringId) {
        self.cage.unmark(id.raw());
    }

    /// Requests a collection at the next safepoint, adding `bytes` taken outside the cage.
    ///
    /// Or a heap profiler sample, taken where the flag is read.
    #[inline]
    pub(crate) fn note_growth(&mut self, bytes: usize) {
        self.allocated = self.allocated.saturating_add(bytes);
        let taken = self.cage.allocated() as usize * GRANULE;
        self.grown = taken + self.allocated >= self.growth_limit || self.cage.sample_owed();
    }

    /// Gives generated code's cells in these handles' holes their start bits.
    pub(crate) fn note_holes_of(&mut self, handles: impl IntoIterator<Item = u32>) {
        self.cage.note_holes_of(handles);
    }

    /// Whether enough text has been laid down since the last sweep to want another.
    #[must_use]
    pub(crate) const fn grown(&self) -> bool {
        self.grown
    }

    /// Every string not yet found dead, for a heap snapshot.
    pub(crate) fn ids(&self) -> impl Iterator<Item = StringId> + '_ {
        self.cage.cells().map(StringId::from_raw)
    }

    /// What a string holds, its cell and an [`EXTERNAL`] buffer.
    #[must_use]
    pub(crate) fn bytes_of(&self, id: StringId) -> usize {
        let head = self.read(id);
        let units = if head.kind != EXTERNAL {
            0
        } else if head.spare != 0 {
            usize::from(head.spare) * GRANULE
        } else if head.units & Self::TWO_BYTE == 0 {
            head.len as usize
        } else {
            head.len as usize * 2
        };
        (HEAD_GRANULES + head.granules) as usize * GRANULE + units
    }

    /// What kind of cell a string is and its bytes, for the census (`engine::census`).
    #[must_use]
    pub(crate) fn census_of(&self, id: StringId) -> (&'static str, usize, usize) {
        let head = self.read(id);
        let kind = match head.kind {
            NARROW => "string narrow",
            WIDE => "string wide",
            ROPE => "string rope",
            SLICE => "string slice",
            LAID => "string laid",
            _ => "string external",
        };
        let cell = (HEAD_GRANULES + head.granules) as usize * GRANULE;
        (kind, cell, self.bytes_of(id) - cell)
    }

    /// Whether a string was reached in this cycle.
    #[must_use]
    pub(crate) fn is_marked(&self, id: StringId) -> bool {
        self.cage.is_marked(id.raw())
    }

    /// The strings as a marking on other threads sees them ([`Cage::cycle_view`]).
    #[must_use]
    pub(crate) fn cycle_view(&self) -> super::cage::CycleView {
        self.cage.cycle_view()
    }

    /// Whether a string was old when the cycle under way began ([`Cage::is_old`]).
    #[must_use]
    pub(crate) fn is_old(&self, id: StringId) -> bool {
        self.cage.is_old(id.raw())
    }

    /// Clears every mark for a major collection, no hole sought until the sweep.
    pub(crate) fn clear_marks(&mut self) {
        self.cage.clear_marks();
        self.cleared = true;
    }

    /// Puts back the marks `settled` took for a major in part, no hole sought until the sweep.
    pub(crate) fn settle_marks(&mut self, kept: &super::cage::KeptMarks) {
        self.cage.settle_marks(kept);
        self.cleared = true;
    }

    /// The cage itself, for a heap verifier ([`Cage::snapshot_marks`]).
    ///
    /// [`Cage::snapshot_marks`]: super::cage::Cage::snapshot_marks
    pub(crate) fn cage_mut(&mut self) -> &mut Cage {
        &mut self.cage
    }

    /// The lines the marking has marked so far ([`Cage::marked_lines`]).
    #[must_use]
    pub(crate) fn marked_lines(&self) -> usize {
        self.cage.marked_lines()
    }

    /// Every string whose units are outside the cage, with its buffer's bytes.
    #[must_use]
    pub(crate) fn externals(&self) -> Vec<(StringId, usize)> {
        self.cage
            .owners()
            .into_iter()
            .map(|handle| {
                let head = self.read(StringId::from_raw(handle));
                let bytes = head.len as usize
                    * if head.units & Self::TWO_BYTE == 0 {
                        1
                    } else {
                        2
                    };
                (StringId::from_raw(handle), bytes)
            })
            .collect()
    }
}

impl Default for Strings {
    fn default() -> Self {
        Self::new()
    }
}

/// The buffers the strings still own go with the table. The cage's reservation goes with the cage.
impl Drop for Strings {
    fn drop(&mut self) {
        if self.external == 0 {
            return;
        }
        // Every cell the sweep has not found dead, dead ones among them, a buffer is freed by the
        // sweep that finds its owner dead, or here, never both.
        let owners: Vec<Head> = self
            .cage
            .cells()
            .map(|handle| self.read(StringId::from_raw(handle)))
            .filter(|head| head.kind == EXTERNAL)
            .collect();
        for head in owners {
            // SAFETY: an external string's header, whose buffer no sweep has freed, and the table
            // is going, nothing reads a unit again.
            unsafe { release_external(head) };
        }
    }
}

impl std::fmt::Debug for Strings {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Strings")
            .field("count", &self.len())
            .finish()
    }
}

/// The longest string the engine makes, `2^29 - 24`.
///
/// Generated code's joins check it too.
pub(crate) const MAX_LENGTH: u32 = rockjumper_jit::abi::MAX_STRING_LENGTH;

/// A count of units as a string's length, which no string may pass.
///
/// Every builder that can make one longer refuses with a `RangeError` first. Past it a cell would
/// be made for the length cut to 32 bits and written for the whole, so it stops here instead.
#[inline]
fn units_of(len: usize) -> u32 {
    assert!(
        len <= MAX_LENGTH as usize,
        "a string of {len} units, longer than a string may be"
    );
    len as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no system generator to ask")]
    fn names_that_share_a_bucket_in_one_engine_are_spread_in_another() {
        let (mut one, mut other) = (Strings::new(), Strings::new());
        assert_ne!(one.seed(), other.seed(), "two engines drew one seed");
        let mut shared = Vec::new();
        let mut name = 0u32;
        while shared.len() < 64 {
            let text = format!("k{name}");
            name += 1;
            let id = one.from_str(&text);
            if Strings::home(one.hash_of(id), 1023) == 0 {
                shared.push(text);
            }
        }
        let buckets: std::collections::HashSet<usize> = shared
            .iter()
            .map(|text| {
                let id = other.from_str(text);
                Strings::home(other.hash_of(id), 1023)
            })
            .collect();
        assert!(
            buckets.len() >= 32,
            "sixty-four names in {} buckets",
            buckets.len()
        );
    }

    /// Marks `roots` and everything they point at, as the collector's tracing does.
    fn keep(strings: &Strings, roots: &[StringId]) {
        let mut pending = roots.to_vec();
        while let Some(id) = pending.pop() {
            if let Some((a, b)) = strings.mark(id) {
                pending.extend([a, b].into_iter().filter(|id| id.is_some()));
            }
        }
    }

    /// A major collection keeping `roots`, answering how many died.
    fn collect(strings: &mut Strings, roots: &[StringId]) -> u32 {
        strings.clear_marks();
        keep(strings, roots);
        strings.sweep(false)
    }

    /// A string's kind.
    fn kind(strings: &Strings, id: StringId) -> u8 {
        strings.read(id).kind
    }

    /// The flat string a laid-out rope came to, or the string itself.
    fn laid(strings: &Strings, id: StringId) -> StringId {
        if kind(strings, id) == LAID {
            StringId::from_raw(strings.payload(id).0)
        } else {
            id
        }
    }

    /// The unit bytes of every flat cell, unswept dead ones included.
    fn flat_bytes(strings: &Strings) -> usize {
        strings
            .ids()
            .map(|id| match kind(strings, id) {
                NARROW => strings.len_of(id) as usize,
                WIDE => strings.len_of(id) as usize * 2,
                _ => 0,
            })
            .sum()
    }

    #[test]
    fn each_string_is_a_cell_of_its_kind() {
        let mut strings = Strings::new();
        let latin = strings.from_str("éé");
        assert_eq!(kind(&strings, latin), NARROW);
        let wide = strings.from_str("日本");
        assert_eq!(kind(&strings, wide), WIDE);
        let narrowed = strings.from_units(&[0x61, 0xe9]);
        assert_eq!(kind(&strings, narrowed), NARROW, "narrowed where it fits");
        let copied = strings.from_text(Text::Utf16(vec![0x61, 0x62].into_boxed_slice()));
        assert_eq!(
            kind(&strings, copied),
            NARROW,
            "a copy narrowed where it fits"
        );
        let single = strings.from_text(Text::Utf16(vec![0x61].into_boxed_slice()));
        assert_eq!(
            single,
            strings.from_unit(0x61),
            "one Latin-1 unit is the one kept for good"
        );
        let piece = strings.substring(wide, 0, 1);
        assert_eq!(kind(&strings, piece), WIDE);
        let twice = strings.concat(latin, latin).unwrap();
        assert_eq!(kind(&strings, twice), NARROW);
        let long = strings.from_str("abcdefghijklmnopqrstuvwxyz");
        let joined = strings.concat(long, wide).unwrap();
        assert_eq!(kind(&strings, joined), ROPE);
        assert_eq!(
            strings.units_word(joined),
            0,
            "a rope's units are nowhere yet"
        );
        strings.flatten(joined);
        assert_eq!(kind(&strings, joined), LAID);
        let flat = laid(&strings, joined);
        assert_eq!(kind(&strings, flat), WIDE);
        assert_eq!(
            strings.units_word(joined),
            strings.units_word(flat),
            "a laid-out rope reads its flat string's units"
        );
        let before = strings.ids().count();
        strings.flatten(joined);
        assert_eq!(
            strings.ids().count(),
            before,
            "a laid-out string allocates nothing"
        );
        // Kept, the laid-out rope, and through it its flat string, not its halves.
        collect(&mut strings, &[joined]);
        assert!(strings.is_live(joined) && strings.is_live(flat));
        assert!(!strings.is_live(long) && !strings.is_live(latin));
        assert_eq!(
            strings.to_rust_string(joined),
            "abcdefghijklmnopqrstuvwxyz日本"
        );
    }

    #[test]
    #[should_panic(expected = "a piece past its string's end")]
    fn a_view_past_its_strings_end_is_refused() {
        let mut strings = Strings::new();
        let parent = strings.from_str(&"abcdefghij".repeat(30));
        let _ = strings.substring(parent, 10, 400);
    }

    #[test]
    #[should_panic(expected = "a piece past its string's end")]
    fn a_short_piece_past_its_strings_end_is_refused() {
        let mut strings = Strings::new();
        let parent = strings.from_str("abcdefghij");
        let _ = strings.extract(parent, 2, 40);
    }

    #[test]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn a_string_is_read_where_its_cell_is() {
        let mut strings = Strings::new();
        let text = "abcdefghijklmnopqrstuvwxyz".repeat(10);
        let parent = strings.from_str(&text);
        let address = strings.cage.address(parent.raw()).addr() as u64;
        assert_eq!(strings.units_word(parent), address + 24);
        let view = strings.substring(parent, 7, 207);
        assert_eq!(kind(&strings, view), SLICE);
        assert_eq!(strings.units_word(view), address + 24 + 7);
        assert_eq!(strings.view_of(view), Some((parent, 7, 200)));
        // SAFETY: the words at the offsets the three bases give, for a live string.
        unsafe {
            let at = parent.raw() as usize;
            assert_eq!(*strings.lengths_base().add(at * 2), 260);
            assert_eq!(*strings.units_base().add(at), address + 24);
            assert_eq!(
                *strings.hashes_base().add(at * 2),
                strings.hash_word(parent)
            );
        }
        let wide = strings.from_units(&[0x3042; 100]);
        let view = strings.substring(wide, 10, 90);
        assert_eq!(
            strings.units_word(view),
            (strings.cage.address(wide.raw()).addr() as u64 + 24 + 20) | Strings::TWO_BYTE
        );
        assert_eq!(strings.flat_of(view), Some(TextRef::Utf16(&[0x3042; 80])));
    }

    #[test]
    fn a_long_string_is_held_outside_the_cage_and_freed_with_its_cell() {
        let mut strings = Strings::new();
        let boxed: Box<[u8]> = "x".repeat(20_000).into_bytes().into_boxed_slice();
        let address = boxed.as_ptr().addr() as u64;
        let long = strings.from_text(Text::Latin1(boxed));
        assert_eq!(kind(&strings, long), EXTERNAL);
        assert_eq!(strings.units_word(long), address, "taken over, not copied");
        assert_eq!(strings.external, 20_000);
        let view = strings.substring(long, 100, 10_100);
        assert_eq!(kind(&strings, view), SLICE);
        assert_eq!(strings.units_word(view), address + 100);
        // Wide, and made from units rather than taken over.
        let wide = strings.from_units(&[0x3042; 5000]);
        assert_eq!(kind(&strings, wide), EXTERNAL);
        assert_eq!(strings.flat_of(wide), Some(TextRef::Utf16(&[0x3042; 5000])));
        // A long rope laid out is held outside too, and equal to the text it spells.
        let piece = strings.from_str(&"0123456789".repeat(500));
        let rope = strings.concat(piece, piece).unwrap();
        strings.flatten(rope);
        assert_eq!(kind(&strings, laid(&strings, rope)), EXTERNAL);
        assert_eq!(strings.to_rust_string(rope), "0123456789".repeat(1000));
        assert!(strings.memory() >= 20_000 + 10_000 + 10_000);
        // Kept by its view alone.
        collect(&mut strings, &[view]);
        assert!(strings.is_live(long) && !strings.is_live(wide));
        assert_eq!(
            strings.external, 20_000,
            "the wide one and the laid-out rope's went with them"
        );
        assert_eq!(strings.to_rust_string(view), "x".repeat(10_000));
        collect(&mut strings, &[]);
        assert_eq!(strings.external, 0, "freed with its cell");
        // What is still held when the table goes is freed with it.
        let _held = strings.from_units(&vec![0x61; 30_000]);
        assert_eq!(strings.external, 30_000);
    }

    #[test]
    fn collection_pressure_scales_with_retained_storage() {
        let mut strings = Strings::new();
        let kept = strings.from_latin1(&vec![b'x'; MIN_TEXT_GROWTH * 2]);
        assert!(strings.grown());
        collect(&mut strings, &[kept]);
        assert!(!strings.grown());
        assert!(strings.growth_limit >= MIN_TEXT_GROWTH * 2);
        strings.from_latin1(&vec![b'y'; MIN_TEXT_GROWTH]);
        assert!(
            !strings.grown(),
            "the surviving payload permits proportional growth"
        );
        strings.from_latin1(&vec![b'z'; MIN_TEXT_GROWTH * 2]);
        assert!(strings.grown());
        collect(&mut strings, &[]);
        assert_eq!(strings.growth_limit, MIN_TEXT_GROWTH);
        assert!(!strings.grown());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri's cage is too small for this heap")]
    fn the_young_room_grows_where_text_survives() {
        let mut strings = Strings::new();
        let piece = "x".repeat(200);
        let small: Vec<StringId> = (0..1_000).map(|_| strings.from_str(&piece)).collect();
        keep(&strings, &small);
        strings.sweep(true);
        assert_eq!(
            strings.room, MIN_TEXT_GROWTH,
            "a little text survived: the room stays"
        );
        let many: Vec<StringId> = (0..60_000).map(|_| strings.from_str(&piece)).collect();
        keep(&strings, &many);
        strings.sweep(true);
        assert_eq!(
            strings.room, MAX_TEXT_ROOM,
            "more than the room survived: it grows"
        );
        assert!(strings.growth_limit >= MAX_TEXT_ROOM);
        strings.shrink_room();
        assert_eq!(strings.room, MIN_TEXT_GROWTH);
    }

    #[test]
    fn a_string_stands_for_its_canonical_twin_while_the_twin_lives() {
        let mut strings = Strings::new();
        let canonical = strings.intern_str("keyword");
        strings.note_name(canonical);
        let slice = strings.from_str("keyword");
        assert_eq!(strings.forward_of(slice), None);
        assert_eq!(strings.intern(slice), canonical);
        assert_eq!(strings.forward_of(slice), Some(canonical));
        assert_eq!(strings.intern(slice), canonical, "a load, not a probe");
        assert_eq!(strings.hash_of(slice), strings.hash_of(canonical));
        assert!(
            !strings.is_canonical(slice) && !strings.is_name(slice) && strings.is_name(canonical)
        );
        // The twin lives, the forward stays.
        collect(&mut strings, &[slice, canonical]);
        assert_eq!(strings.forward_of(slice), Some(canonical));
        // The twin dies, the forward goes, and the string is its own canonical one.
        collect(&mut strings, &[slice]);
        assert_eq!(strings.forward_of(slice), None);
        assert!(!strings.is_live(canonical));
        assert_eq!(strings.intern(slice), slice);
        assert!(strings.is_canonical(slice));
    }

    #[test]
    fn round_trips() {
        let mut strings = Strings::new();
        let a = strings.from_str("hello");
        assert_eq!(strings.len_of(a), 5);
        assert_eq!(strings.to_rust_string(a), "hello");
        assert!(strings.equals_str(a, "hello"));
        assert!(!strings.equals_str(a, "hellO"));
        let long = "a string long enough to take more than two granules of payload, and some";
        let b = strings.from_str(long);
        assert_eq!(strings.to_rust_string(b), long);
        let wide = strings.from_str("ünïcödé → 日本語 🎉");
        assert_eq!(strings.to_rust_string(wide), "ünïcödé → 日本語 🎉");
    }

    #[test]
    fn consuming_suffixes_bounds_copies_and_parent_retention() {
        let mut strings = Strings::new();
        let baseline = flat_bytes(&strings);
        let input: Vec<u16> = (0..4096).map(|n| (n % 251) as u16).collect();
        let mut rest = strings.from_units(&input);
        for start in 1..input.len() - 64 {
            rest = strings.substring(rest, 1, strings.len_of(rest));
            assert_eq!(strings.to_units(rest), input[start..]);
            if let Some((parent, _, len)) = strings.view_of(rest) {
                assert_eq!(kind(&strings, parent), NARROW);
                assert!(u64::from(strings.len_of(parent)) <= u64::from(len) * 4);
            }
        }
        assert!(
            flat_bytes(&strings) - baseline < input.len() * 2,
            "suffixes copied their entire parents"
        );
        let tiny = strings.substring(rest, 0, 5);
        collect(&mut strings, &[tiny]);
        assert_eq!(
            flat_bytes(&strings) - baseline,
            5,
            "a small surviving extract retains no parent"
        );
    }

    #[test]
    fn sliced_text_search_interning_ropes_and_owned_units_preserve_code_units() {
        let mut strings = Strings::new();
        for wide in [false, true] {
            let input: Vec<u16> = (0..512)
                .map(|n| {
                    if wide {
                        [0x61, 0xd83d, 0xde00, 0xd800, 0x3a9, 0xdc00][n % 6]
                    } else {
                        (n % 251) as u16
                    }
                })
                .collect();
            let parent = strings.from_units(&input);
            let first = strings.substring(parent, 1, 500);
            let part = strings.substring(first, 1, 300);
            let expected = &input[2..301];
            let flat = strings.from_units(expected);
            assert!(strings.equals(part, flat));
            assert_eq!(strings.hash_of(part), strings.hash_of(flat));
            let units = strings.shared_units(part);
            assert_eq!(units.units().to_vec(), expected);
            let sibling = strings.substring(parent, 3, 400);
            let shared = strings.shared_units(sibling);
            assert!(
                units.shares_with(&shared),
                "views laid their parent out twice"
            );
            assert_eq!(shared.units().to_vec(), input[3..400].to_vec());
            let needle = strings.substring(part, 0, 100);
            assert_eq!(strings.find(part, needle, 0), Some(0));
            assert_eq!(strings.rfind(part, needle, 0), Some(0));
            assert_eq!(strings.intern(part), strings.intern(flat));
            let joined = strings.concat(part, sibling).unwrap();
            let joined_expected: Vec<u16> =
                expected.iter().chain(&input[3..400]).copied().collect();
            assert_eq!(strings.to_units(joined), joined_expected);
            assert_eq!(
                strings.flatten(joined).to_text(),
                Text::from_units(&joined_expected)
            );
            // Trace just the view and its outgoing edge, then discard the cache. Its parent
            // survives. The independently held UTF-16 view also survives a later complete sweep.
            collect(&mut strings, &[part]);
            assert_eq!(strings.to_units(part), expected);
            collect(&mut strings, &[]);
            assert_eq!(units.units().to_vec(), expected);
        }
        let parent = strings.from_str(&"abcdefghijklmnop".repeat(32));
        let slice = strings.substring(parent, 16, 160);
        let interned = strings.intern(slice);
        assert_eq!(
            strings.lookup_str(&"abcdefghijklmnop".repeat(9)),
            Some(interned)
        );
    }

    #[test]
    fn sliced_subject_boundaries_and_reentrant_regexp_reads_survive_collection() {
        use crate::{Engine, Value};

        let source = r"
            var body = 'a'.repeat(200);
            var view = ('Z' + body + 'Q').slice(1, -1);
            var broken = ('😀' + body + '😀').slice(1, -1);
            var key = ('-' + body + '-').slice(1, -1);
            var object = {[key]: 31};
            gc();
            if (!/^a+$/.test(view) || /(?<=Z)a/.test(view) || /a(?=Q)/.test(view))
                throw new Error('regexp read outside slice');
            var match = /^(\ude00)(a+)(\ud83d)$/du.exec(broken);
            if (!match || match.indices[2].join(',') !== '1,201' || match[2] !== body
                || /^./u.exec(broken)[0].length !== 1 || /.$/u.exec(broken)[0].length !== 1)
                throw new Error('surrogate boundaries or capture offsets');
            var replaced = broken.replace(/a/g, function(value, at) {
                gc();
                // Evict every cached conversion during a collecting native callback.
                for (var n = 0; n < 10; n++) /[0-9]/.test('scratch-' + n);
                return at % 2 ? 'b' : value;
            });
            if (replaced !== '\ude00' + 'ba'.repeat(100) + '\ud83d')
                throw new Error('replacement lost its shared units');
            if (view.indexOf('aa', 100) !== 100 || view.lastIndexOf('aa') !== 198
                || !view.startsWith('aaa') || !view.endsWith('aaa') || object[body] !== 31
                || (broken + view).length !== 402 || JSON.parse(JSON.stringify(broken)) !== broken)
                throw new Error('string operations lost slice contents');
            gc();
            'ok';
        ";
        for interpreted in [false, true] {
            let mut engine = Engine::new();
            engine.set_compiling(!interpreted);
            engine.stress_jit(1);
            engine.stress_gc(1);
            engine.method(engine.realm.global, "gc", 0, |engine, _, _| {
                engine.collect();
                Ok(Value::UNDEFINED)
            });
            assert_eq!(engine.eval_to_string(source).unwrap(), "'ok'");
        }
    }

    #[test]
    fn concatenation_is_deferred_and_then_flattened_once() {
        let mut strings = Strings::new();
        let long = strings.from_str(&"0123456789".repeat(14));
        let joined = strings.concat(long, long).expect("well under the limit");
        // Long enough to be worth deferring, so it is still a rope.
        assert_eq!(kind(&strings, joined), ROPE);
        assert_eq!(strings.len_of(joined), 280);
        // Reading it lays it out, once.
        assert_eq!(strings.to_rust_string(joined).len(), 280);
        assert_eq!(kind(&strings, joined), LAID);
        assert_eq!(kind(&strings, laid(&strings, joined)), NARROW);
    }

    #[test]
    fn joins_onto_a_tip_write_after_it_and_forks_copy() {
        let mut strings = Strings::new();
        let unit = |n: u32| strings_unit(n);
        let mut built = strings.empty();
        let mut kept = Vec::new();
        for n in 0..20_000 {
            let piece = strings.from_unit(unit(n));
            built = strings.concat_building(built, piece).unwrap();
            if n % 997 == 0 {
                kept.push((built, n + 1));
            }
        }
        assert!(
            strings.external > 0,
            "past the cage's cells, the buffer is outside it"
        );
        assert_eq!(
            kind(&strings, built),
            SLICE,
            "the last join was onto the tip"
        );
        let expected: String = (0..20_000).map(|n| char::from(unit(n) as u8)).collect();
        assert_eq!(strings.to_rust_string(built), expected);
        for &(earlier, len) in &kept {
            assert_eq!(
                strings.to_rust_string(earlier),
                expected[..len as usize],
                "an earlier one keeps its units"
            );
        }
        let (head, tail) = (
            strings.from_str(&"h".repeat(30)),
            strings.from_str(&"t".repeat(30)),
        );
        let plain = strings.concat(head, tail).unwrap();
        assert_eq!(kind(&strings, plain), ROPE, "no loop builds on it");
        let onto = strings.concat(built, tail).unwrap();
        assert_eq!(
            kind(&strings, onto),
            SLICE,
            "onto the tip, wherever it is joined"
        );
        assert_eq!(
            strings.to_rust_string(onto),
            format!("{expected}{}", "t".repeat(30))
        );
        // A fork, the second join onto the same string must not write over the first's units.
        let (x, y) = (strings.from_str("X"), strings.from_str("Y"));
        let base = kept[3].0;
        let first = strings.concat(base, x).unwrap();
        let second = strings.concat(base, y).unwrap();
        assert!(
            strings.to_rust_string(first).ends_with('X')
                && strings.to_rust_string(second).ends_with('Y')
        );
        let piece = strings.substring(built, 10, 19_990);
        assert_eq!(strings.to_rust_string(piece), expected[10..19_990]);
    }

    #[test]
    fn a_rope_grown_by_short_pieces_goes_onto_a_buffer() {
        let mut strings = Strings::new();
        let unit = |n: u32| strings_unit(n);
        let mut built = strings.empty();
        let mut kept = Vec::new();
        for n in 0..5_000 {
            let piece = strings.from_unit(unit(n));
            built = strings.concat(built, piece).unwrap();
            let shallow = kind(&strings, built) != ROPE
                || kind(&strings, StringId::from_raw(strings.payload(built).0)) != ROPE;
            assert!(shallow, "a rope of ropes after {} units", n + 1);
            if n % 499 == 0 {
                kept.push((built, n + 1));
            }
        }
        let expected: String = (0..5_000).map(|n| char::from(unit(n) as u8)).collect();
        assert_eq!(strings.to_rust_string(built), expected);
        for &(earlier, len) in &kept {
            assert_eq!(
                strings.to_rust_string(earlier),
                expected[..len as usize],
                "an earlier one keeps its units"
            );
        }
        let (long, x, y, z) = (
            strings.from_str(&"r".repeat(40)),
            strings.from_str("x"),
            strings.from_str("y"),
            strings.from_str("z"),
        );
        let rope = strings.concat(long, x).unwrap();
        assert_eq!(kind(&strings, rope), ROPE);
        let first = strings.concat(rope, y).unwrap();
        assert_ne!(kind(&strings, first), ROPE, "onto a buffer");
        assert_eq!(kind(&strings, rope), LAID, "laid out once");
        let second = strings.concat(rope, z).unwrap();
        assert_eq!(
            kind(&strings, second),
            ROPE,
            "a second join onto it copies nothing"
        );
        assert_eq!(
            strings.to_rust_string(first),
            format!("{}xy", "r".repeat(40))
        );
        assert_eq!(
            strings.to_rust_string(second),
            format!("{}xz", "r".repeat(40))
        );
        let grown = strings.concat(long, long).unwrap();
        let onto = strings.concat(grown, x).unwrap();
        assert_eq!(
            kind(&strings, onto),
            ROPE,
            "a rope grown by a long piece stays one"
        );
    }

    fn strings_unit(n: u32) -> u16 {
        u16::from(b'a') + (n * 7 % 26) as u16
    }

    #[test]
    fn a_rope_leaning_either_way_lays_out_its_units_in_order() {
        let mut strings = Strings::new();
        for wide in [false, true] {
            let unit = |n: u16| {
                if wide && n.is_multiple_of(7) {
                    0x3042 + n
                } else {
                    u16::from(b'a') + n % 26
                }
            };
            let (mut left, mut right) = (strings.empty(), strings.empty());
            for n in 0..300 {
                let piece = strings.from_unit(unit(n));
                left = strings.concat(left, piece).unwrap();
                let piece = strings.from_unit(unit(299 - n));
                right = strings.concat(piece, right).unwrap();
            }
            let both = strings.concat(left, right).unwrap();
            let expected: Vec<u16> = (0..300).chain(0..300).map(unit).collect();
            assert_eq!(kind(&strings, both), ROPE);
            assert_eq!(strings.flatten(both).to_text(), Text::from_units(&expected));
            assert_eq!(
                strings.flatten(left).to_text(),
                Text::from_units(&expected[..300])
            );
            assert_eq!(
                strings.flatten(right).to_text(),
                Text::from_units(&expected[300..])
            );
        }
    }

    #[test]
    fn a_rope_laid_out_when_old_keeps_its_flat_string_through_a_minor_collection() {
        let mut strings = Strings::new();
        let long = strings.from_str(&"0123456789".repeat(14));
        let rope = strings.concat(long, long).expect("well under the limit");
        collect(&mut strings, &[rope]);
        // The rope is old. Its flat string is made now.
        strings.flatten(rope);
        let flat = laid(&strings, rope);
        assert!(!strings.is_marked(flat));
        let dirty = strings.old_dirty();
        assert_eq!(dirty, vec![rope]);
        for id in dirty {
            strings.unmark(id);
            keep(&strings, &[id]);
        }
        strings.sweep(true);
        assert!(
            strings.is_live(flat),
            "the flat string an old rope was laid out to"
        );
        assert_eq!(strings.to_rust_string(rope), "0123456789".repeat(28));
    }

    #[test]
    fn a_one_unit_string_is_made_once() {
        let mut strings = Strings::new();
        let a = strings.from_unit(u16::from(b'a'));
        assert_eq!(strings.from_unit(u16::from(b'a')), a);
        assert_eq!(strings.intern_str("a"), a, "the canonical one");
        assert_ne!(
            strings.from_unit(0x3042),
            strings.from_unit(0x3042),
            "a unit past Latin-1 is not kept"
        );
        collect(&mut strings, &[]);
        assert_eq!(strings.from_unit(u16::from(b'a')), a, "kept by the sweep");
        assert!(
            strings.is_live(strings.empty()),
            "and so is the empty string"
        );
        assert_eq!(strings.to_rust_string(a), "a");
    }

    #[test]
    fn a_short_concatenation_is_not_worth_a_rope() {
        let mut strings = Strings::new();
        let a = strings.from_str("ab");
        let b = strings.from_str("cd");
        let joined = strings.concat(a, b).expect("well under the limit");
        assert_eq!(
            kind(&strings, joined),
            NARROW,
            "copied into a cell of its own"
        );
        assert_eq!(strings.to_rust_string(joined), "abcd");
    }

    #[test]
    fn concatenation_preserves_encoding_boundaries_and_survives_input_collection() {
        for len in [2, 3, 22, 23, 24, 25] {
            for split in 1..len {
                for wide in [false, true] {
                    for forced_utf16 in [false, true] {
                        let mut strings = Strings::new();
                        let alphabet: &[u16] = if wide {
                            &[0, 0x41, 0x80, 0xff, 0x100, 0xd800, 0xdc00]
                        } else {
                            &[0, 0x41, 0x80, 0xe9, 0xff]
                        };
                        let units: Vec<u16> =
                            (0..len).map(|n| alphabet[n % alphabet.len()]).collect();
                        let left = if forced_utf16 {
                            strings.from_text(Text::Utf16(units[..split].into()))
                        } else {
                            strings.from_units(&units[..split])
                        };
                        let right = strings.from_units(&units[split..]);
                        let joined = strings.concat(left, right).unwrap();
                        assert_eq!(strings.len_of(joined), len as u32);
                        assert_eq!(strings.to_units(joined), units);
                        assert_eq!(strings.to_units(left), units[..split]);
                        assert_eq!(strings.to_units(right), units[split..]);
                        let flat = strings.from_units(&units);
                        assert!(strings.equals(joined, flat));
                        assert_eq!(strings.hash_of(joined), strings.hash_of(flat));
                        // Keep only the result. Its contents must not borrow the inputs.
                        collect(&mut strings, &[joined]);
                        assert_eq!(strings.to_units(joined), units);
                        // A single Latin-1 unit is the one kept for good, and stays.
                        let kept = |id: StringId, units: &[u16]| {
                            units.len() == 1 && units[0] <= 0xff && strings.is_live(id)
                        };
                        assert!(
                            (!strings.is_live(left) || kept(left, &units[..split]))
                                && (!strings.is_live(right) || kept(right, &units[split..])),
                            "the inputs are not kept"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_splice_is_head_replacement_and_tail_at_the_narrowest_width() {
        let alphabet: &[u16] = &[0x41, 0xe9, 0x100, 0xd800, 0x42];
        for len in [1, 2, 5, 30, 80] {
            let subject: Vec<u16> = (0..len).map(|n| alphabet[n % alphabet.len()]).collect();
            for (from, to) in [
                (0, 0),
                (0, len),
                (0, 1),
                (len - 1, len),
                (len / 2, len / 2 + 1),
                (len / 3, len - len / 3),
            ] {
                for replacement in [&[][..], &[0x43][..], &[0x100, 0x41][..], &[0x41; 40][..]] {
                    let mut strings = Strings::new();
                    let (s, r) = (
                        strings.from_units(&subject),
                        strings.from_units(replacement),
                    );
                    let spliced = strings
                        .splice(s, from as u32, to as u32, r)
                        .expect("well under the limit");
                    let expected: Vec<u16> = subject[..from]
                        .iter()
                        .chain(replacement)
                        .chain(&subject[to..])
                        .copied()
                        .collect();
                    assert_eq!(strings.to_units(spliced), expected);
                    let flat = strings.from_units(&expected);
                    assert!(strings.equals(spliced, flat));
                    let narrow = expected.iter().all(|&unit| unit <= 0xff);
                    assert_eq!(
                        strings.read(spliced).flags & ONE_BYTE != 0,
                        narrow || expected.is_empty(),
                        "the narrowest width"
                    );
                    collect(&mut strings, &[spliced]);
                    assert_eq!(strings.to_units(spliced), expected);
                }
            }
        }
    }

    #[test]
    fn concatenating_with_the_empty_string_gives_the_other_side_back() {
        let mut strings = Strings::new();
        let a = strings.from_str("x");
        let empty = strings.empty();
        assert_eq!(strings.concat(a, empty), Some(a));
        assert_eq!(strings.concat(empty, a), Some(a));
    }

    #[test]
    fn a_thousand_appends_do_not_recurse() {
        // The shape that would overflow a recursive flattener, and the shape a script actually
        // makes, `for (…) s += x`.
        let mut strings = Strings::new();
        let piece = strings.from_str("0123456789012345678901234567890123456789");
        let mut built = strings.empty();
        for _ in 0..2000 {
            built = strings.concat(built, piece).expect("well under the limit");
        }
        assert_eq!(strings.len_of(built), 80_000);
        let flat = strings.to_rust_string(built);
        assert_eq!(flat.len(), 80_000);
        assert!(flat.starts_with("01234567890"));
    }

    #[test]
    fn ropes_keep_the_narrow_representation_when_they_can() {
        let mut strings = Strings::new();
        let narrow = strings.from_str("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let joined = strings
            .concat(narrow, narrow)
            .expect("well under the limit");
        strings.flatten(joined);
        assert_eq!(kind(&strings, laid(&strings, joined)), NARROW);
        // One wide half makes the whole thing wide.
        let wide = strings.from_str("\u{1F600}aaaaaaaaaaaaaaaaaaaaaaaaaaa");
        let mixed = strings.concat(narrow, wide).expect("well under the limit");
        strings.flatten(mixed);
        assert_eq!(kind(&strings, laid(&strings, mixed)), WIDE);
    }

    #[test]
    fn a_join_of_parts_is_one_cell_at_the_narrowest_width() {
        let mut strings = Strings::new();
        let long = strings.from_str(&"0123456789".repeat(14));
        let rope = strings.concat(long, long).unwrap();
        let parts = [strings.from_str("a"), rope, strings.from_str("-b-")];
        let joined = strings.concat_all(&parts).unwrap();
        assert_eq!(kind(&strings, joined), NARROW);
        assert_eq!(
            kind(&strings, rope),
            ROPE,
            "a rope part is read where it is, not laid out"
        );
        let expected = format!("a{0}{0}-b-", "0123456789".repeat(14));
        assert_eq!(strings.to_rust_string(joined), expected);
        let wide = strings.from_str("日");
        let joined = strings.concat_all(&[parts[0], wide, parts[2]]).unwrap();
        assert_eq!(kind(&strings, joined), WIDE);
        assert_eq!(strings.to_rust_string(joined), "a日-b-");
        let forced = strings.from_text(Text::Utf16(vec![0x78].into_boxed_slice()));
        let joined = strings.concat_all(&[parts[0], forced]).unwrap();
        assert_eq!(
            kind(&strings, joined),
            NARROW,
            "a wide part whose units fit narrows"
        );
        assert_eq!(
            strings.concat_all(&[strings.empty(), strings.empty()]),
            Some(strings.empty())
        );
        // One part is itself, one unit the string kept for it, a key an inline cache knows.
        assert_eq!(strings.concat_all(&[rope]), Some(rope));
        let one = strings.from_text(Text::Latin1(b"q".to_vec().into_boxed_slice()));
        let fresh = strings.substring(long, 3, 4);
        assert_eq!(
            strings.concat_all(&[strings.empty(), fresh, strings.empty()]),
            Some(strings.from_unit(u16::from(b'3')))
        );
        assert_eq!(strings.concat_all(&[one, strings.empty()]), Some(one));
        // Wide parts whose units all fit a byte answer a narrow string.
        let wide_x = strings.flat_from(TextRef::Utf16(&[0x78, 0x79]));
        let joined = strings.concat_all(&[wide_x, parts[2]]).unwrap();
        assert_eq!(kind(&strings, joined), NARROW);
        assert_eq!(strings.to_rust_string(joined), "xy-b-");
    }

    #[test]
    fn equality_is_by_content() {
        let mut strings = Strings::new();
        let a = strings.from_str("abcdefghijklmnopqrstuvwxyz");
        let b = strings.from_str("abcdefghijklmnopqrstuvwxyz");
        assert_ne!(a, b, "two separate allocations");
        assert!(strings.equals(a, b));
        // And a rope equals the flat string it flattens to.
        let left = strings.from_str("abcdefghijklm");
        let right = strings.from_str("nopqrstuvwxyz");
        let rope = strings.concat(left, right).expect("well under the limit");
        assert!(strings.equals(rope, a));
    }

    #[test]
    fn internalizing_gives_one_handle_per_name() {
        let mut strings = Strings::new();
        let a = strings.intern_str("prototype");
        let b = strings.intern_str("prototype");
        assert_eq!(a, b);
        let separate = strings.from_str("prototype");
        assert_ne!(separate, a);
        assert_eq!(strings.intern(separate), a);
    }

    #[test]
    fn the_interning_table_survives_growing() {
        let mut strings = Strings::new();
        let names: Vec<StringId> = (0..5000)
            .map(|n| strings.intern_str(&format!("name{n}")))
            .collect();
        for (n, &id) in names.iter().enumerate() {
            assert_eq!(strings.intern_str(&format!("name{n}")), id);
        }
    }

    #[test]
    fn a_swept_name_leaves_no_entry_behind() {
        let mut strings = Strings::new();
        let kept = strings.intern_str("kept");
        let dropped = strings.intern_str("dropped");
        assert_ne!(kept, dropped);
        assert!(collect(&mut strings, &[kept]) >= 1);
        // The stale entry is gone, so the name can be internalized again and gets a fresh handle.
        let again = strings.intern_str("dropped");
        assert_eq!(strings.intern_str("dropped"), again);
        assert_eq!(strings.intern_str("kept"), kept);
    }

    #[test]
    fn a_minor_sweep_takes_the_dead_young_names_out_of_the_table() {
        let mut strings = Strings::new();
        // The one-unit strings the table holds from the start.
        let base = strings.interned_live;
        let old: Vec<StringId> = (0..3000)
            .map(|n| strings.intern_str(&format!("old{n}")))
            .collect();
        collect(&mut strings, &old);
        let young: Vec<StringId> = (0..3000)
            .map(|n| strings.intern_str(&format!("young{n}")))
            .collect();
        let kept: Vec<StringId> = young.iter().copied().step_by(3).collect();
        keep(&strings, &kept);
        assert!(strings.sweep(true) >= 1);
        for (n, &id) in old.iter().enumerate() {
            assert_eq!(strings.intern_str(&format!("old{n}")), id, "old{n}");
        }
        for (n, &id) in young.iter().enumerate().step_by(3) {
            assert_eq!(strings.intern_str(&format!("young{n}")), id, "young{n}");
        }
        assert_eq!(strings.interned_live, base + old.len() + kept.len());
        let again = strings.intern_str("young1");
        assert_eq!(strings.intern_str("young1"), again);
        assert_eq!(strings.interned_live, base + old.len() + kept.len() + 1);
    }

    #[test]
    fn a_name_made_while_a_sweep_waits_leaves_the_table_as_it_dies_young() {
        let mut strings = Strings::new();
        // A cycle's marking done and its sweep left for later, as its finish may.
        let mut plan = strings.plan_sweep(false);
        strings.cage.defer_sweep();
        strings.forget_dead_names();
        // A name the program interns meanwhile, young.
        let name = strings.intern_str("made while the sweep waited");
        plan.sweep_alone(strings.sweeper());
        strings.finish_sweep(false, false, &plan);
        // A minor that finds it dead.
        strings.sweep(true);
        assert!(!strings.is_live(name), "the name died young");
        assert_eq!(
            strings.lookup_str("made while the sweep waited"),
            None,
            "its entry went with it"
        );
    }

    #[test]
    fn a_join_remembered_before_a_sweep_is_joined_afresh_after_it() {
        let mut strings = Strings::new();
        let (left, right) = (strings.intern_str("on"), strings.intern_str("click"));
        let first = strings.concat(left, right).unwrap();
        assert_eq!(
            strings.concat(left, right),
            Some(first),
            "the pair remembered"
        );
        collect(&mut strings, &[left, right]);
        assert!(!strings.is_live(first), "nothing kept the join");
        let again = strings.concat(left, right).unwrap();
        assert!(strings.is_live(again), "not the freed id");
        assert_eq!(strings.to_rust_string(again), "onclick");
        // An entry of epoch 1 planted where this pair's is, then the epoch brought round to 1.
        let slot = 1 + join_slot(left, right);
        let stale = strings.intern_str("stale");
        strings.joined[slot] = [left.raw(), right.raw(), stale.raw() + 1, 1];
        strings.joined[0][0] = u32::MAX;
        strings.forget_joins();
        assert_eq!(strings.joined[0][0], 1);
        let fresh = strings.concat(left, right).unwrap();
        assert_eq!(
            strings.to_rust_string(fresh),
            "onclick",
            "the stale entry cleared"
        );
    }

    #[test]
    fn a_major_sweep_takes_the_dead_names_out_in_place() {
        let mut strings = Strings::new();
        let base = strings.interned_live;
        let names: Vec<StringId> = (0..6000)
            .map(|n| strings.intern_str(&format!("name{n}")))
            .collect();
        let size = strings.interned.len();
        let kept: Vec<StringId> = names.iter().copied().step_by(2).collect();
        assert!(collect(&mut strings, &kept) >= 1);
        assert_eq!(strings.interned.len(), size, "swept in place");
        assert_eq!(strings.interned_live, base + kept.len());
        for (n, &id) in names.iter().enumerate().step_by(2) {
            assert_eq!(strings.intern_str(&format!("name{n}")), id, "name{n}");
        }
        let again = strings.intern_str("name1");
        assert_eq!(strings.intern_str("name1"), again);
        assert_eq!(strings.interned_live, base + kept.len() + 1);
    }

    #[test]
    fn the_short_comparison_answers_for_narrow_flat_strings_and_declines_otherwise() {
        let mut strings = Strings::new();
        // Equal and unequal, at every length the packing can reach and one past it.
        for text in [
            "",
            "a",
            "ab",
            "type",
            "Identifier",
            "abcdefghijklmno",
            "abcdefghijklmnop",
        ] {
            let (a, b) = (strings.from_str(text), strings.from_str(text));
            // Built separately, so a different handle -- except `""` and the one-unit ones, which
            // the engine keeps.
            assert!(a != b || text.len() <= 1, "{text:?}");
            assert_eq!(strings.same_short(a, b), Some(true), "{text:?}");
        }
        // Seventeen bytes is past the word and is the slow path's.
        let long = "abcdefghijklmnopq";
        let (a, b) = (strings.from_str(long), strings.from_str(long));
        assert_eq!(strings.same_short(a, b), None);
        // A difference in the first, the middle and the last unit, at the boundary length.
        for (left, right) in [
            ("yabcdefghijklmno", "xabcdefghijklmno"),
            ("abcdefgyijklmno", "abcdefgxijklmno"),
            ("abcdefghijklmny", "abcdefghijklmnx"),
        ] {
            let (a, b) = (strings.from_str(left), strings.from_str(right));
            assert_eq!(strings.same_short(a, b), Some(false), "{left:?} {right:?}");
        }
        // Different lengths never reach a packing that could confuse them.
        let (a, b) = (strings.from_str("ab"), strings.from_str("abc"));
        assert_eq!(strings.same_short(a, b), None);
        // A wide string is declined rather than compared against a narrow one, because a byte and
        // a code unit pack differently and `"abc"` would otherwise equal a three-unit wide string.
        let wide = strings.from_units(&[0x4e2d, 0x6587, 0x78]);
        let narrow = strings.from_str("abc");
        assert_eq!(strings.len_of(wide), strings.len_of(narrow));
        assert_eq!(strings.same_short(wide, narrow), None);
        let wide_again = strings.from_units(&[0x4e2d, 0x6587, 0x78]);
        assert_eq!(
            strings.same_short(wide, wide_again),
            None,
            "both wide is still declined"
        );
        // A rope is not flat, so it is the slow path's.
        let piece = strings.from_str("abcdefghijklmnopqrstuvwxyz");
        let rope = strings.concat(piece, piece).expect("short enough");
        let rope_again = strings.concat(piece, piece).expect("ditto");
        assert_eq!(strings.same_short(rope, rope_again), None);
        assert!(
            strings.equals(rope, rope_again),
            "and the slow path says they are equal"
        );
    }

    #[test]
    fn a_code_point_above_the_basic_plane_is_two_units() {
        let mut strings = Strings::new();
        let emoji = strings.from_code_point(0x1f600);
        assert_eq!(strings.len_of(emoji), 2);
        assert_eq!(strings.to_rust_string(emoji), "\u{1F600}");
        let lone = strings.from_unit(0xd800);
        assert_eq!(strings.len_of(lone), 1);
        assert_eq!(strings.unit_at(lone, 0), Some(0xd800));
    }

    #[test]
    fn a_single_is_read_as_generated_code_reads_it() {
        let mut strings = Strings::new();
        let text = strings.from_str(&"héllo, wörld and more than twenty-four units".repeat(3));
        let e = strings.from_unit(u16::from(b'e'));
        let accented = strings.from_unit(0xe9);
        assert_eq!(
            strings.single_at(text, 0),
            Some(crate::value::Value::string(strings.from_unit(u16::from(b'h')).raw()).bits())
        );
        assert_eq!(
            strings.single_at(text, 1),
            Some(crate::value::Value::string(accented.raw()).bits())
        );
        assert_eq!(strings.single_at(text, 1000), None, "past the end");
        let rope = strings.concat(text, text).unwrap();
        assert_eq!(
            strings.single_at(rope, 0),
            None,
            "a rope's units are nowhere yet"
        );
        strings.flatten(rope);
        assert_eq!(
            strings.single_at(rope, 20 + strings.len_of(text)),
            strings.single_at(text, 20)
        );
        let wide = strings.from_units(&[0x3042, u16::from(b'e')]);
        assert_eq!(
            strings.single_at(wide, 0),
            None,
            "a unit past Latin-1 is a new string"
        );
        assert_eq!(
            strings.single_at(wide, 1),
            Some(crate::value::Value::string(e.raw()).bits())
        );
        assert_eq!(strings.first_unit(wide), Some(0x3042));
        assert_eq!(strings.first_unit(strings.empty()), None);
    }

    #[test]
    fn flat_parts_are_joined_at_the_narrowest_width_their_units_allow() {
        let mut strings = Strings::new();
        let value = |id: StringId| crate::value::Value::string(id.raw());
        let (ab, cd, glue) = (
            strings.from_str("ab"),
            strings.from_str("cd"),
            strings.from_str("-"),
        );
        let wide = strings.from_units(&[0xe9, 0xe8, 0xd83d, 0xde00]);
        // Low units kept wide, a view of a wide string, since a copy of them is narrow.
        let mut units = [0xe9; 66];
        units[63] = 0xe8;
        units[64..].copy_from_slice(&[0xd83d, 0xde00]);
        let long = strings.from_units(&units);
        let low = strings.substring(long, 0, 64);
        assert!(
            !strings.is_narrow(wide) && !strings.is_narrow(low),
            "the parts this asks about are wide"
        );

        let joined = strings
            .join_flat(&[value(ab), value(cd)], Some(glue), u64::MAX)
            .expect("two narrow parts");
        assert_eq!(strings.to_rust_string(joined), "ab-cd");
        assert!(strings.is_narrow(joined));
        let joined = strings
            .join_flat(&[value(ab), value(wide)], None, u64::MAX)
            .expect("a part above a byte");
        assert_eq!(strings.to_rust_string(joined), "ab\u{e9}\u{e8}\u{1f600}");
        assert!(!strings.is_narrow(joined));

        assert_eq!(
            strings.join_flat(&[value(low), value(ab)], None, u64::MAX),
            None,
            "low units of a wide part"
        );
        let narrowed = strings.concat_all(&[low, ab]).expect("a short join");
        assert!(
            strings.is_narrow(narrowed)
                && strings.to_rust_string(narrowed) == format!("{}\u{e8}ab", "\u{e9}".repeat(63))
        );
        assert_eq!(
            strings.join_flat(&[value(ab)], Some(glue), u64::MAX),
            None,
            "one part"
        );
        assert_eq!(
            strings.join_flat(&[value(ab); Strings::JOIN_FLAT + 1], None, u64::MAX),
            None,
            "a part too many"
        );
        assert_eq!(
            strings.join_flat(&[value(ab), value(cd)], Some(glue), 4),
            None,
            "more units than allowed"
        );
    }

    #[test]
    fn a_copied_piece_of_a_wide_string_is_narrow_where_its_units_fit_a_byte() {
        // A line of a source with a dash elsewhere, the rest of it Latin-1, as a lexer cuts it.
        let mut strings = Strings::new();
        let source = strings.from_str("let name = '\u{e9}t\u{e9}'; // \u{2013} a dash, then more");
        assert!(!strings.is_narrow(source));
        let narrow = strings.substring(source, 0, 16);
        assert_eq!(strings.to_rust_string(narrow), "let name = '\u{e9}t\u{e9}'");
        assert!(
            strings.is_narrow(narrow),
            "every unit of the piece fits a byte"
        );
        let dash = strings.substring(source, 18, 35);
        assert_eq!(strings.to_rust_string(dash), "// \u{2013} a dash, then");
        assert!(!strings.is_narrow(dash), "the dash does not");
        let short = strings.substring(source, 0, 15);
        assert!(strings.is_narrow(short), "a short piece too");
        let pair = strings.substring(source, 21, 22);
        assert!(!strings.is_narrow(pair), "the dash alone is wide");
        let units = strings.from_units(&[0x61, 0xff, 0x62]);
        assert!(strings.is_narrow(units) && strings.to_rust_string(units) == "a\u{ff}b");
    }
}
