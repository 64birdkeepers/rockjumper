// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a JavaScript variable holds, eight bytes, whatever is in it.
//!
//! A non-double lives in the NaN space, and every NaN is canonicalized to `0x7FF8…` below the tags.
//! Payloads are `u32` arena indices. `Value::int(3)` and `Value::number(3.0)` are the same value,
//! and [`Value::number`] answers an integer whenever the double is one.
//!
//! ```text
//!  0x0000_0000_0000_0000 ..= 0xFFF7_FFFF_FFFF_FFFF   a double, bit for bit
//!  0xFFF9_xxxx_xxxx_xxxx                             an i32, in the low 32 bits
//!  0xFFFA_0000_0000_000n                             undefined, null, false, true, empty
//!  0xFFFB_0000_0000_xxxx                             an object
//!  0xFFFC_0000_0000_xxxx                             a string
//!  0xFFFD_0000_0000_xxxx                             a symbol
//!  0xFFFE_0000_0000_xxxx                             a bigint
//! ```

use std::fmt;

// The encoding is the heap contract's, written once in `rockjumper_jit::layout` and read by
// generated code at the same bits.
use rockjumper_jit::layout::{
    CANONICAL_NAN, TAG_BASE, TAG_BIGINT, TAG_INT, TAG_MASK, TAG_OBJECT, TAG_SINGLETON, TAG_STRING,
    TAG_SYMBOL,
};

// The singletons, which are a tag and a small number.
const SINGLETON_UNDEFINED: u64 = TAG_SINGLETON;
const SINGLETON_NULL: u64 = TAG_SINGLETON | 1;
const SINGLETON_FALSE: u64 = TAG_SINGLETON | 2;
const SINGLETON_TRUE: u64 = TAG_SINGLETON | 3;
const SINGLETON_EMPTY: u64 = TAG_SINGLETON | 4;
const SINGLETON_DISCARD: u64 = TAG_SINGLETON | 5;
const SINGLETON_TRAP: u64 = TAG_SINGLETON | 6;
const SINGLETON_KEEP: u64 = TAG_SINGLETON | 7;
const SINGLETON_ANSWER_COMING: u64 = TAG_SINGLETON | 8;
const _: () = assert!(
    SINGLETON_ANSWER_COMING == rockjumper_jit::layout::ANSWER_COMING,
    "compiled code relies on the contract's `ANSWER_COMING`"
);

/// A handle into one of the heap's arenas.
///
/// Which arena is decided by the [`Value`] that holds it. A bare handle is meaningless on its own,
/// which is why every arena wraps it in a type of its own.
pub(crate) type Handle = u32;

/// One JavaScript value, eight bytes.
///
/// `repr(transparent)`, since compiled code reads a dense array's elements as a run of words.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct Value(u64);

impl Value {
    /// `undefined`.
    pub const UNDEFINED: Self = Self(SINGLETON_UNDEFINED);
    /// `null`.
    pub const NULL: Self = Self(SINGLETON_NULL);
    /// `false`.
    pub const FALSE: Self = Self(SINGLETON_FALSE);
    /// `true`.
    pub const TRUE: Self = Self(SINGLETON_TRUE);
    /// The absent value, the specification's empty.
    ///
    /// No JavaScript value, it means nothing is here, as an array hole, an uninitialized `let` or
    /// an empty completion.
    pub const EMPTY: Self = Self(SINGLETON_EMPTY);
    /// A frame whose answer is not wanted, a dispatch-chain setter's `new.target`.
    ///
    /// See [`Engine::call_setter`](crate::engine::Engine). Its return leaves nothing, the store
    /// having left its own value.
    pub(crate) const DISCARD: Self = Self(SINGLETON_DISCARD);
    /// A frame whose answer its proxy's target must vouch for.
    ///
    /// A dispatch-chain `get` trap's `new.target`, whose return checks the answer, then leaves it.
    /// See [`Engine::call_get_trap`](crate::engine::Engine).
    pub(crate) const TRAP: Self = Self(SINGLETON_TRAP);
    /// A frame whose answer goes below its receiver, which stays.
    ///
    /// The `new.target` of a getter read for a call (`obj.getter()`, `Engine::read_method_last`).
    pub(crate) const KEEP: Self = Self(SINGLETON_KEEP);
    /// What a `for await` step leaves for its `Await` when it asked a generator directly.
    ///
    /// See `builtins::asyncgen::ask_for_await`. The answer is coming to the body, so there is no
    /// promise.
    pub(crate) const ANSWER_COMING: Self = Self(SINGLETON_ANSWER_COMING);
    /// `0`.
    pub const ZERO: Self = Self(TAG_INT);
    /// `NaN`.
    pub const NAN: Self = Self(CANONICAL_NAN);

    /// A number, as the integer representation where it is one.
    ///
    /// So `Value::number(1.0)` and `Value::int(1)` are the same eight bytes. `-0.0` stays a double.
    #[inline]
    #[must_use]
    pub fn number(value: f64) -> Self {
        let as_int = value as i32;
        if f64::from(as_int) == value && (as_int != 0 || value.is_sign_positive()) {
            return Self::int(as_int);
        }
        Self::double(value)
    }

    /// A number, without the integer check. For a caller that already knows it is not one.
    #[inline]
    #[must_use]
    pub fn double(value: f64) -> Self {
        // Every NaN is one value in JavaScript, and folding them here is also what keeps a
        // negative NaN out of the tagged range.
        if value.is_nan() {
            Self(CANONICAL_NAN)
        } else {
            Self(value.to_bits())
        }
    }

    /// A number that is known to be a small integer.
    #[inline]
    #[must_use]
    pub const fn int(value: i32) -> Self {
        Self(TAG_INT | (value as u32) as u64)
    }

    /// `true` or `false`.
    #[inline]
    #[must_use]
    pub const fn bool(value: bool) -> Self {
        if value { Self::TRUE } else { Self::FALSE }
    }

    /// An object, by its handle, the engine's own.
    ///
    /// Not public, since a made-up handle reads past a slab. A host makes one from an engine's id.
    #[inline]
    #[must_use]
    pub(crate) const fn object(handle: Handle) -> Self {
        Self(TAG_OBJECT | handle as u64)
    }

    /// A WebAssembly struct or array of the aggregates' cage, by its handle.
    ///
    /// Only WebAssembly holds it, wrapped where it crosses into JavaScript.
    #[inline]
    #[must_use]
    pub(crate) const fn aggregate(handle: Handle) -> Self {
        Self(rockjumper_jit::layout::TAG_AGGREGATE | handle as u64)
    }

    /// The handle of the aggregate this is, if it is one ([`Value::aggregate`]).
    #[inline]
    #[must_use]
    pub(crate) const fn as_aggregate(self) -> Option<Handle> {
        rockjumper_jit::layout::aggregate_of(self.0)
    }

    /// A string, by its handle.
    #[inline]
    #[must_use]
    pub(crate) const fn string(handle: Handle) -> Self {
        Self(TAG_STRING | handle as u64)
    }

    /// A symbol, by its handle.
    #[inline]
    #[must_use]
    pub(crate) const fn symbol(handle: Handle) -> Self {
        Self(TAG_SYMBOL | handle as u64)
    }

    /// A bigint, by its handle.
    #[inline]
    #[must_use]
    pub(crate) const fn bigint(handle: Handle) -> Self {
        Self(TAG_BIGINT | handle as u64)
    }

    /// An object as a value, as a host turns an engine's id back into one.
    #[inline]
    #[must_use]
    pub const fn from_object(id: crate::heap::object::ObjectId) -> Self {
        Self::object(id.raw())
    }

    /// A string, as a value.
    #[inline]
    #[must_use]
    pub const fn from_string(id: crate::heap::string::StringId) -> Self {
        Self::string(id.raw())
    }

    /// A symbol, as a value.
    #[inline]
    #[must_use]
    pub const fn from_symbol(id: crate::heap::object::SymbolId) -> Self {
        Self::symbol(id.raw())
    }

    /// A value's object, if any, a host's way from a value to an id.
    #[inline]
    #[must_use]
    pub const fn as_object(self) -> Option<crate::heap::object::ObjectId> {
        if self.is_object() {
            Some(crate::heap::object::ObjectId::from_raw(self.as_handle()))
        } else {
            None
        }
    }

    /// The string a value is, if it is one.
    #[inline]
    #[must_use]
    pub const fn as_string(self) -> Option<crate::heap::string::StringId> {
        if self.is_string() {
            Some(crate::heap::string::StringId::from_raw(self.as_handle()))
        } else {
            None
        }
    }

    /// The symbol a value is, if it is one.
    #[inline]
    #[must_use]
    pub const fn as_symbol(self) -> Option<crate::heap::object::SymbolId> {
        if self.is_symbol() {
            Some(crate::heap::object::SymbolId::from_raw(self.as_handle()))
        } else {
            None
        }
    }

    /// The bigint a value is, if it is one.
    #[inline]
    #[must_use]
    pub(crate) const fn as_bigint(self) -> Option<crate::heap::bigint::BigIntId> {
        if self.is_bigint() {
            Some(crate::heap::bigint::BigIntId::from_raw(self.as_handle()))
        } else {
            None
        }
    }

    // Asking what it is

    /// The raw bits, for a hash table or a debug dump.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u64 {
        self.0
    }

    /// Whether the bits are a value at all, a double or a tagged payload.
    ///
    /// An int32, a known singleton, or a 32-bit handle of an object, string, symbol, bigint or
    /// scope.
    #[must_use]
    pub(crate) const fn is_well_formed(self) -> bool {
        let tag = self.0 & TAG_MASK;
        let high = (self.0 >> 32) & 0xffff;
        if self.0 < TAG_BASE {
            return true;
        }
        if tag == TAG_SINGLETON {
            return self.0 <= SINGLETON_ANSWER_COMING;
        }
        if tag == TAG_INT
            || tag == TAG_OBJECT
            || tag == TAG_STRING
            || tag == TAG_SYMBOL
            || tag == TAG_BIGINT
            || tag == rockjumper_jit::layout::TAG_SCOPE
        {
            return high == 0;
        }
        false
    }

    /// Rebuilds a value from [`Value::bits`], the engine's own.
    ///
    /// Not public, since bits make up a handle as easily as any number.
    #[inline]
    #[must_use]
    pub(crate) const fn from_bits(bits: u64) -> Self {
        Self(bits)
    }

    /// Which class of value this is, by its tag alone.
    ///
    /// 0 a double, 1 an int32, 2 a singleton, 3 an object, 4 a string, symbol or bigint.
    #[inline(always)]
    #[must_use]
    pub const fn class(self) -> u32 {
        let class = ((self.0 >> 48) as u32).saturating_sub((TAG_BASE >> 48) as u32);
        if class < 4 { class } else { 4 }
    }

    /// Whether this is a number, in either representation.
    #[inline]
    #[must_use]
    pub const fn is_number(self) -> bool {
        self.0 < TAG_BASE || self.0 & TAG_MASK == TAG_INT
    }

    /// Whether this is a number stored as a double.
    #[inline]
    #[must_use]
    pub(crate) const fn is_double(self) -> bool {
        self.0 < TAG_BASE
    }

    /// Whether this is a number stored as an integer.
    #[inline]
    #[must_use]
    pub(crate) const fn is_int(self) -> bool {
        self.0 & TAG_MASK == TAG_INT
    }

    /// Whether this is `undefined`.
    #[inline]
    #[must_use]
    pub const fn is_undefined(self) -> bool {
        self.0 == SINGLETON_UNDEFINED
    }

    /// Whether this is `null`.
    #[inline]
    #[must_use]
    pub const fn is_null(self) -> bool {
        self.0 == SINGLETON_NULL
    }

    /// Whether this is `null` or `undefined`, what `?.` and `??` test for.
    #[inline]
    #[must_use]
    pub const fn is_nullish(self) -> bool {
        self.0 == SINGLETON_NULL || self.0 == SINGLETON_UNDEFINED
    }

    /// Whether this is a boolean.
    #[inline]
    #[must_use]
    pub const fn is_bool(self) -> bool {
        self.0 == SINGLETON_TRUE || self.0 == SINGLETON_FALSE
    }

    /// Whether this is the absent value. See [`Value::EMPTY`].
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == SINGLETON_EMPTY
    }

    /// Whether this is one of the engine's frame marks, which no program holds.
    #[inline]
    #[must_use]
    pub const fn is_mark(self) -> bool {
        // The three are consecutive, one subtraction and one comparison.
        self.0.wrapping_sub(SINGLETON_DISCARD) <= SINGLETON_KEEP - SINGLETON_DISCARD
    }

    /// Whether this is an object, which includes every function.
    #[inline]
    #[must_use]
    pub const fn is_object(self) -> bool {
        self.0 & TAG_MASK == TAG_OBJECT
    }

    /// Whether this is a string.
    #[inline]
    #[must_use]
    pub const fn is_string(self) -> bool {
        self.0 & TAG_MASK == TAG_STRING
    }

    /// Whether this is a symbol.
    #[inline]
    #[must_use]
    pub const fn is_symbol(self) -> bool {
        self.0 & TAG_MASK == TAG_SYMBOL
    }

    /// Whether this is a bigint.
    #[inline]
    #[must_use]
    pub const fn is_bigint(self) -> bool {
        self.0 & TAG_MASK == TAG_BIGINT
    }

    /// Whether this value lives on the heap and must be traced by the collector.
    #[inline]
    #[must_use]
    pub const fn is_heap(self) -> bool {
        matches!(
            self.0 & TAG_MASK,
            TAG_OBJECT | TAG_STRING | TAG_SYMBOL | TAG_BIGINT
        ) && self.0 >= TAG_BASE
    }

    /// The number, for a value that is one.
    ///
    /// # Panics
    /// In debug builds, if the value is not a number.
    #[inline]
    #[must_use]
    pub fn as_number(self) -> f64 {
        debug_assert!(self.is_number(), "as_number on {self:?}");
        if self.is_int() {
            f64::from(self.as_int_unchecked())
        } else {
            f64::from_bits(self.0)
        }
    }

    /// The number, or `None`.
    #[inline]
    #[must_use]
    pub fn to_number(self) -> Option<f64> {
        self.is_number().then(|| self.as_number())
    }

    /// The integer, for a value stored as one.
    #[inline]
    #[must_use]
    pub(crate) const fn as_int_unchecked(self) -> i32 {
        self.0 as u32 as i32
    }

    /// The integer, if the value is stored as one.
    ///
    /// An integral double is not converted, since this asks for the representation.
    #[inline]
    #[must_use]
    pub const fn as_int(self) -> Option<i32> {
        if self.is_int() {
            Some(self.as_int_unchecked())
        } else {
            None
        }
    }

    /// The boolean, for a value that is one.
    #[inline]
    #[must_use]
    pub const fn as_bool(self) -> bool {
        self.0 == SINGLETON_TRUE
    }

    /// The handle, for any of the four heap kinds.
    #[inline]
    #[must_use]
    pub const fn as_handle(self) -> Handle {
        self.0 as u32
    }

    // The conversions that need no heap

    /// `ToBoolean`, for the values that need no heap to answer.
    ///
    /// A string needs it, so answers `None`. Everything else is decided here.
    #[inline]
    #[must_use]
    pub fn to_boolean_fast(self) -> Option<bool> {
        if self.is_int() {
            return Some(self.as_int_unchecked() != 0);
        }
        if self.is_double() {
            let value = f64::from_bits(self.0);
            // `NaN` and both zeroes are false. Everything else is true.
            return Some(!(value == 0.0 || value.is_nan()));
        }
        match self.0 {
            SINGLETON_TRUE => Some(true),
            SINGLETON_FALSE | SINGLETON_NULL | SINGLETON_UNDEFINED => Some(false),
            _ if self.is_object() || self.is_symbol() => Some(true),
            // A string and a bigint both depend on their contents.
            _ => None,
        }
    }

    /// `typeof`, for the values that do not need the heap.
    ///
    /// An object returns `None`, whether it is `"function"` or `"object"` depends on whether it is
    /// callable, which only the heap knows.
    #[must_use]
    pub(crate) fn type_of_fast(self) -> Option<&'static str> {
        if self.is_number() {
            return Some("number");
        }
        match self.0 {
            SINGLETON_UNDEFINED => Some("undefined"),
            // The famous mistake, kept because the web depends on it.
            SINGLETON_NULL => Some("object"),
            SINGLETON_TRUE | SINGLETON_FALSE => Some("boolean"),
            _ if self.is_string() => Some("string"),
            _ if self.is_symbol() => Some("symbol"),
            _ if self.is_bigint() => Some("bigint"),
            _ => None,
        }
    }

    /// Which of the eight `typeof` answers this is, for values needing no heap.
    ///
    /// `undefined`, `object`, `boolean`, `number`, `string`, `symbol`, `bigint`, `function` from
    /// zero. An object answers `None`, since only the heap knows whether it is callable.
    #[inline]
    #[must_use]
    pub(crate) fn type_of_index(self) -> Option<u8> {
        if self.is_number() {
            return Some(3);
        }
        match self.0 {
            SINGLETON_UNDEFINED => Some(0),
            // The famous mistake, kept because the web depends on it.
            SINGLETON_NULL => Some(1),
            SINGLETON_TRUE | SINGLETON_FALSE => Some(2),
            _ if self.is_string() => Some(4),
            _ if self.is_symbol() => Some(5),
            _ if self.is_bigint() => Some(6),
            _ => None,
        }
    }

    /// Strict equality, for the pairs that do not need the heap.
    ///
    /// Returns `None` when the answer depends on contents, two strings, or two bigints, which is
    /// the only case `===` cannot settle by comparing eight bytes.
    #[inline]
    #[must_use]
    pub(crate) fn strict_equals_fast(self, other: Self) -> Option<bool> {
        // Identical bits are the same value, with one exception, `NaN` is not equal to itself.
        if self.0 == other.0 {
            return Some(!(self.is_double() && f64::from_bits(self.0).is_nan()));
        }
        if self.is_number() && other.is_number() {
            // Different bits can still be the same number, `0` as an integer and `-0.0` as a
            // double, or `1` either way.
            return Some(self.as_number() == other.as_number());
        }
        // Two heap values of the same kind whose handles differ, an object is identity, so the
        // answer is no. A string or a bigint has to be compared.
        if self.is_string() && other.is_string() || self.is_bigint() && other.is_bigint() {
            return None;
        }
        Some(false)
    }

    /// `SameValueZero`, as `===` but with `NaN` equal to itself.
    ///
    /// What `Array.prototype.includes` and a `Set` use.
    #[inline]
    #[must_use]
    pub(crate) fn same_value_zero_fast(self, other: Self) -> Option<bool> {
        if self.0 == other.0 {
            return Some(true);
        }
        self.strict_equals_fast(other)
    }
}

impl fmt::Debug for Value {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_int() {
            return write!(f, "{}", self.as_int_unchecked());
        }
        if self.is_double() {
            return write!(f, "{}", f64::from_bits(self.0));
        }
        match self.0 {
            SINGLETON_UNDEFINED => f.write_str("undefined"),
            SINGLETON_NULL => f.write_str("null"),
            SINGLETON_TRUE => f.write_str("true"),
            SINGLETON_FALSE => f.write_str("false"),
            SINGLETON_EMPTY => f.write_str("<empty>"),
            _ if self.is_object() => write!(f, "<object #{}>", self.as_handle()),
            _ if self.is_string() => write!(f, "<string #{}>", self.as_handle()),
            _ if self.is_symbol() => write!(f, "<symbol #{}>", self.as_handle()),
            _ if self.is_bigint() => write!(f, "<bigint #{}>", self.as_handle()),
            bits => write!(f, "<bad value {bits:#018X}>"),
        }
    }
}

impl Default for Value {
    fn default() -> Self {
        Self::UNDEFINED
    }
}

impl From<bool> for Value {
    fn from(value: bool) -> Self {
        Self::bool(value)
    }
}

impl From<i32> for Value {
    fn from(value: i32) -> Self {
        Self::int(value)
    }
}

impl From<f64> for Value {
    fn from(value: f64) -> Self {
        Self::number(value)
    }
}

impl From<u32> for Value {
    fn from(value: u32) -> Self {
        // Above `i32::MAX` it no longer fits the integer form, and a double holds it exactly.
        i32::try_from(value).map_or_else(|_| Self::double(f64::from(value)), Self::int)
    }
}

impl From<usize> for Value {
    fn from(value: usize) -> Self {
        i32::try_from(value).map_or_else(|_| Self::double(value as f64), Self::int)
    }
}

/// A length or index of an array-like, up to `2^53 - 1`.
///
/// On `wasm32` it converts from the `u64` it was counted in, never through a 32-bit `usize`.
impl From<u64> for Value {
    fn from(value: u64) -> Self {
        i32::try_from(value).map_or_else(|_| Self::double(value as f64), Self::int)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_s_class_is_read_off_its_tag() {
        for number in [
            0.0,
            -0.0,
            1.5,
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::NAN,
            1e308,
        ] {
            assert_eq!(
                Value::double(number).class(),
                u32::from(Value::double(number).is_int()),
                "{number}"
            );
        }
        assert_eq!(Value::int(-7).class(), 1);
        for singleton in [
            Value::UNDEFINED,
            Value::NULL,
            Value::TRUE,
            Value::FALSE,
            Value::EMPTY,
        ] {
            assert_eq!(singleton.class(), 2);
        }
        assert_eq!(Value::object(3).class(), 3);
        for other in [Value::string(3), Value::symbol(3), Value::bigint(3)] {
            assert_eq!(other.class(), 4);
        }
    }

    #[test]
    fn a_value_is_eight_bytes() {
        assert_eq!(size_of::<Value>(), 8);
        assert_eq!(
            size_of::<Option<Value>>(),
            16,
            "an Option costs a word; `EMPTY` is why it is not used"
        );
    }

    #[test]
    fn doubles_survive_bit_for_bit() {
        for value in [
            0.0,
            -0.0,
            1.5,
            -1.5,
            1e308,
            -1e308,
            5e-324,
            f64::INFINITY,
            f64::NEG_INFINITY,
        ] {
            let boxed = Value::double(value);
            assert!(boxed.is_number(), "{value}");
            assert_eq!(boxed.as_number().to_bits(), value.to_bits(), "{value}");
        }
    }

    #[test]
    fn every_nan_becomes_one_nan() {
        // A negative quiet NaN has the bits `0xFFF8…`, which is exactly where the tags live. If it
        // were stored as it came, it would read back as a tagged value.
        let negative_nan = f64::from_bits(0xfff8_0000_0000_0001);
        assert!(negative_nan.is_nan());
        let boxed = Value::double(negative_nan);
        assert!(boxed.is_number());
        assert!(!boxed.is_object() && !boxed.is_string());
        assert!(boxed.as_number().is_nan());
        assert_eq!(boxed, Value::NAN);
        // And a NaN produced by arithmetic goes the same way.
        let zero = std::hint::black_box(0.0f64);
        assert_eq!(Value::double(zero / zero), Value::NAN);
        assert_eq!(Value::double(f64::INFINITY - f64::INFINITY), Value::NAN);
    }

    #[test]
    fn the_two_number_representations_are_one_number() {
        assert_eq!(Value::number(3.0), Value::int(3));
        assert!(Value::number(3.0).is_int());
        assert_eq!(Value::number(3.5).as_number(), 3.5);
        assert!(Value::number(3.5).is_double());
        // `-0` is a value a program can see, so it is never folded to the integer zero.
        assert!(Value::number(-0.0).is_double());
        assert_ne!(Value::number(-0.0), Value::ZERO);
        assert_eq!(Value::number(-0.0).as_number(), -0.0);
        // Beyond `i32` the double form takes over, and stays exact.
        assert!(Value::number(3e9).is_double());
        assert_eq!(Value::number(3e9).as_number(), 3e9);
    }

    #[test]
    fn integers_round_trip_including_the_edges() {
        for value in [0, 1, -1, i32::MAX, i32::MIN, 12345, -12345] {
            let boxed = Value::int(value);
            assert!(boxed.is_int(), "{value}");
            assert!(boxed.is_number(), "{value}");
            assert_eq!(boxed.as_int_unchecked(), value);
            assert_eq!(boxed.as_number(), f64::from(value));
        }
    }

    #[test]
    fn the_singletons_are_distinct() {
        let all = [
            Value::UNDEFINED,
            Value::NULL,
            Value::TRUE,
            Value::FALSE,
            Value::EMPTY,
        ];
        for (n, &a) in all.iter().enumerate() {
            for &b in &all[n + 1..] {
                assert_ne!(a, b);
            }
            assert!(!a.is_number(), "{a:?}");
            assert!(!a.is_heap(), "{a:?}");
        }
        assert!(Value::UNDEFINED.is_undefined());
        assert!(Value::NULL.is_null());
        assert!(Value::TRUE.as_bool());
        assert!(!Value::FALSE.as_bool());
        assert!(Value::EMPTY.is_empty());
    }

    #[test]
    fn handles_round_trip() {
        for handle in [0u32, 1, 0xffff, u32::MAX] {
            assert_eq!(Value::object(handle).as_handle(), handle);
            assert!(Value::object(handle).is_object());
            assert_eq!(Value::string(handle).as_handle(), handle);
            assert!(Value::string(handle).is_string());
            assert!(Value::symbol(handle).is_symbol());
            assert!(Value::bigint(handle).is_bigint());
            assert!(Value::object(handle).is_heap());
            // The four kinds never collide, whatever the handle.
            assert_ne!(Value::object(handle), Value::string(handle));
            assert_ne!(Value::symbol(handle), Value::bigint(handle));
        }
    }

    #[test]
    fn truthiness_without_the_heap() {
        assert_eq!(Value::int(0).to_boolean_fast(), Some(false));
        assert_eq!(Value::int(1).to_boolean_fast(), Some(true));
        assert_eq!(Value::double(-0.0).to_boolean_fast(), Some(false));
        assert_eq!(Value::NAN.to_boolean_fast(), Some(false));
        assert_eq!(Value::double(1e-300).to_boolean_fast(), Some(true));
        assert_eq!(Value::NULL.to_boolean_fast(), Some(false));
        assert_eq!(Value::UNDEFINED.to_boolean_fast(), Some(false));
        assert_eq!(Value::object(0).to_boolean_fast(), Some(true));
        // A string depends on its length, which is not in the value.
        assert_eq!(Value::string(0).to_boolean_fast(), None);
    }

    #[test]
    fn typeof_without_the_heap() {
        assert_eq!(Value::int(1).type_of_fast(), Some("number"));
        assert_eq!(Value::double(1.5).type_of_fast(), Some("number"));
        assert_eq!(Value::UNDEFINED.type_of_fast(), Some("undefined"));
        assert_eq!(Value::NULL.type_of_fast(), Some("object"));
        assert_eq!(Value::TRUE.type_of_fast(), Some("boolean"));
        assert_eq!(Value::string(0).type_of_fast(), Some("string"));
        assert_eq!(Value::symbol(0).type_of_fast(), Some("symbol"));
        assert_eq!(Value::bigint(0).type_of_fast(), Some("bigint"));
        // An object may be a function, and only the heap knows.
        assert_eq!(Value::object(0).type_of_fast(), None);
    }

    #[test]
    fn strict_equality_without_the_heap() {
        assert_eq!(Value::int(1).strict_equals_fast(Value::int(1)), Some(true));
        assert_eq!(
            Value::int(1).strict_equals_fast(Value::double(1.0)),
            Some(true)
        );
        assert_eq!(
            Value::ZERO.strict_equals_fast(Value::double(-0.0)),
            Some(true)
        );
        assert_eq!(Value::NAN.strict_equals_fast(Value::NAN), Some(false));
        assert_eq!(
            Value::NULL.strict_equals_fast(Value::UNDEFINED),
            Some(false)
        );
        assert_eq!(
            Value::object(1).strict_equals_fast(Value::object(1)),
            Some(true)
        );
        assert_eq!(
            Value::object(1).strict_equals_fast(Value::object(2)),
            Some(false)
        );
        assert_eq!(
            Value::int(1).strict_equals_fast(Value::string(1)),
            Some(false)
        );
        // Two different string handles may still be the same string.
        assert_eq!(Value::string(1).strict_equals_fast(Value::string(2)), None);
    }

    #[test]
    fn same_value_zero_differs_from_strict_equality_in_one_place() {
        assert_eq!(Value::NAN.same_value_zero_fast(Value::NAN), Some(true));
        assert_eq!(
            Value::ZERO.same_value_zero_fast(Value::double(-0.0)),
            Some(true)
        );
    }

    #[test]
    fn every_double_is_below_the_tags() {
        // The property the whole scheme rests on, checked over the boundaries rather than assumed.
        for bits in [
            0u64,
            0x7fef_ffff_ffff_ffff, // the largest finite positive
            0x7ff0_0000_0000_0000, // +inf
            0xffef_ffff_ffff_ffff, // the most negative finite
            0xfff0_0000_0000_0000, // -inf
        ] {
            let value = Value::double(f64::from_bits(bits));
            assert!(value.is_double(), "{bits:#018X}");
            assert_eq!(value.bits(), bits, "{bits:#018X}");
        }
    }
}
