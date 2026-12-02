// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Numbers past a double across the boundary, a `BigInt` a host makes or reads.
//!
//! A host must make them for a `BigInt64Array` or `BigUint64Array`, which `crypto.getRandomValues`
//! accepts, and read them for sixty-four-bit values such as a wasm `i64`.
//!
//! A host wanting the wrapping answer has `BigInt.asIntN` through [`Api::call`], and one
//! writing an array slot has [`Engine::write_bytes`], which converts nothing.
//!
//! [`Api::call`]: crate::Api::call
//! [`Engine::write_bytes`]: crate::Engine::write_bytes

use crate::heap::bigint::BigInt;
use crate::value::Value;

/// `BigInt`s from and to Rust integers.
impl crate::Engine {
    /// A `BigInt` of a signed 64-bit integer.
    ///
    /// A fresh, unrooted value, held by the host before it allocates again
    /// ([`Engine::persist`]).
    ///
    /// [`Engine::persist`]: crate::Engine::persist
    #[must_use]
    pub fn new_bigint_i64(&mut self, value: i64) -> Value {
        self.new_bigint(&BigInt::from_i64(value))
    }

    /// A `BigInt` of an unsigned 64-bit integer.
    ///
    /// For the half of a word's range an `i64` cannot hold.
    #[must_use]
    pub fn new_bigint_u64(&mut self, value: u64) -> Value {
        self.new_bigint(&BigInt::from_u64(value))
    }

    /// The signed 64-bit integer a `BigInt` is, `None` for no `BigInt` or one past `i64`.
    #[must_use]
    pub fn bigint_i64(&self, value: Value) -> Option<i64> {
        self.door(value);
        if !value.is_bigint() {
            return None;
        }
        self.bigint_of(value).to_i64()
    }

    /// The unsigned one, `None` for no `BigInt`, a negative one or one past `u64`.
    #[must_use]
    pub fn bigint_u64(&self, value: Value) -> Option<u64> {
        self.door(value);
        if !value.is_bigint() {
            return None;
        }
        self.bigint_of(value).to_u64()
    }

    /// The sign and 64-bit words of a `BigInt`, least significant first, `None` for no `BigInt`.
    ///
    /// No word is a leading zero, so zero has none. For a host that reads a number of any size.
    #[must_use]
    pub fn bigint_words(&self, value: Value) -> Option<(bool, Vec<u64>)> {
        self.door(value);
        if !value.is_bigint() {
            return None;
        }
        let number = self.bigint_of(value);
        Some((number.negative, number.limbs.to_vec()))
    }

    /// The most 64-bit words a `BigInt` may have, which [`Self::new_bigint_words`] refuses past.
    ///
    /// For a host that checks a count it was given before reading the words it points to.
    #[must_use]
    pub const fn max_bigint_words() -> usize {
        crate::heap::bigint::MAX_LIMBS
    }

    /// A `BigInt` of a sign and 64-bit words, the least significant first.
    ///
    /// `None` where the number would be past what a `BigInt` may hold, as `RangeError` is. A zero
    /// has no sign, so `-0n` is `0n`.
    #[must_use]
    pub fn new_bigint_words(&mut self, negative: bool, words: &[u64]) -> Option<Value> {
        let used = words
            .iter()
            .rposition(|&word| word != 0)
            .map_or(0, |at| at + 1);
        if used > crate::heap::bigint::MAX_LIMBS {
            return None;
        }
        let number = BigInt::from_words(negative, &words[..used]);
        Some(self.new_bigint(&number))
    }
}
