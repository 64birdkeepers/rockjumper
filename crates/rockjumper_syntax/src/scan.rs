// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lexer's bulk scans, sixteen bytes at a time in a vector register.
//!
//! Each function returns how many of sixteen bytes belong to a run, so a short run ends without a
//! branch. NEON on arm64, SSE2 on x86-64, a byte loop elsewhere. Public, so a host's own source
//! scanner can use them.

#[cfg(target_arch = "aarch64")]
use crate::scan_arm64 as imp;
#[cfg(target_arch = "x86_64")]
use crate::scan_x64 as imp;
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
use bytes as imp;

/// The sixteen bytes at `at`, if there are sixteen.
#[inline(always)]
#[must_use]
pub fn chunk(bytes: &[u8], at: usize) -> Option<&[u8; 16]> {
    bytes
        .get(at..at + 16)
        .and_then(|slice| slice.try_into().ok())
}

/// Steps from `at` over every byte `plain` accepts, sixteen at a time with `vector`.
#[inline(always)]
#[must_use]
pub fn run(
    bytes: &[u8],
    mut at: usize,
    vector: impl Fn(&[u8; 16]) -> usize,
    plain: impl Fn(u8) -> bool,
) -> usize {
    while let Some(block) = chunk(bytes, at) {
        let len = vector(block);
        at += len;
        if len < 16 {
            return at;
        }
    }
    while at < bytes.len() && plain(bytes[at]) {
        at += 1;
    }
    at
}

/// How many leading bytes may continue an ASCII identifier, `[A-Za-z0-9_$]`.
#[inline]
#[must_use]
pub fn ident_run(chunk: &[u8; 16]) -> usize {
    imp::ident_run(chunk)
}

/// How many leading bytes are spaces or tabs, the indentation after a line break.
#[inline]
#[must_use]
pub fn blank_run(chunk: &[u8; 16]) -> usize {
    imp::blank_run(chunk)
}

/// How many leading bytes a line comment can skip.
///
/// Everything but `\n`, `\r` and `0xE2`, the lead byte of U+2028 and U+2029.
#[inline]
#[must_use]
pub fn line_run(chunk: &[u8; 16]) -> usize {
    imp::until3(chunk, b'\n', b'\r', 0xe2)
}

/// The same inside a block comment, which also stops at `*`.
#[inline]
#[must_use]
pub fn comment_run(chunk: &[u8; 16]) -> usize {
    imp::until4(chunk, b'*', b'\n', b'\r', 0xe2)
}

/// How many leading bytes of a string literal are plain, not the quote, `\`, a line break or
/// non-ASCII.
#[inline]
#[must_use]
pub fn string_run(chunk: &[u8; 16], quote: u8) -> usize {
    imp::until3_or_wide(chunk, quote, b'\\', b'\n', b'\r')
}

/// The same in a template, which ends at a backtick and opens substitutions at `$`.
///
/// It stops at `\r`, and a line feed is plain.
#[inline]
#[must_use]
pub fn template_run(chunk: &[u8; 16]) -> usize {
    imp::until3_or_wide(chunk, b'`', b'$', b'\\', b'\r')
}

/// The byte loop every vector version must agree with, and the fallback where there is none.
#[cfg(any(test, not(any(target_arch = "aarch64", target_arch = "x86_64"))))]
mod bytes {
    #[inline]
    pub(super) const fn is_ident(b: u8) -> bool {
        b.is_ascii_alphanumeric() || b == b'_' || b == b'$'
    }

    pub(super) fn ident_run(chunk: &[u8; 16]) -> usize {
        chunk.iter().position(|&b| !is_ident(b)).unwrap_or(16)
    }

    pub(super) fn blank_run(chunk: &[u8; 16]) -> usize {
        chunk
            .iter()
            .position(|&b| b != b' ' && b != b'\t')
            .unwrap_or(16)
    }

    pub(super) fn until3(chunk: &[u8; 16], a: u8, b: u8, c: u8) -> usize {
        chunk
            .iter()
            .position(|&x| x == a || x == b || x == c)
            .unwrap_or(16)
    }

    pub(super) fn until4(chunk: &[u8; 16], a: u8, b: u8, c: u8, d: u8) -> usize {
        chunk
            .iter()
            .position(|&x| x == a || x == b || x == c || x == d)
            .unwrap_or(16)
    }

    pub(super) fn until3_or_wide(chunk: &[u8; 16], a: u8, b: u8, c: u8, d: u8) -> usize {
        chunk
            .iter()
            .position(|&x| x == a || x == b || x == c || x == d || x >= 0x80)
            .unwrap_or(16)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_vector_forms_agree_with_the_byte_loop() {
        let alphabet: Vec<u8> = (0u8..=255).collect();
        let mut seed = 0x9e37_79b9_7f4a_7c15u64;
        for round in 0..20_000 {
            let mut chunk = [0u8; 16];
            for (at, slot) in chunk.iter_mut().enumerate() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                // Mostly identifier bytes and blanks, so runs of every length appear.
                *slot = match (seed >> 8) % 4 {
                    0 => b"abcXYZ_$09"[(seed % 10) as usize],
                    1 => b" \t"[(seed % 2) as usize],
                    2 if at > round % 16 => alphabet[(seed % 256) as usize],
                    _ => b"*`'\"\\$\r\n/"[(seed % 9) as usize],
                };
            }
            assert_eq!(ident_run(&chunk), bytes::ident_run(&chunk), "{chunk:?}");
            assert_eq!(blank_run(&chunk), bytes::blank_run(&chunk), "{chunk:?}");
            assert_eq!(
                line_run(&chunk),
                bytes::until3(&chunk, b'\n', b'\r', 0xe2),
                "{chunk:?}"
            );
            assert_eq!(
                comment_run(&chunk),
                bytes::until4(&chunk, b'*', b'\n', b'\r', 0xe2),
                "{chunk:?}"
            );
            for &quote in b"\"'" {
                assert_eq!(
                    string_run(&chunk, quote),
                    bytes::until3_or_wide(&chunk, quote, b'\\', b'\n', b'\r')
                );
            }
            assert_eq!(
                template_run(&chunk),
                bytes::until3_or_wide(&chunk, b'`', b'$', b'\\', b'\r'),
                "{chunk:?}"
            );
        }
        // Every byte value in every position, for the identifier class.
        for value in 0..=255u8 {
            for at in 0..16 {
                let mut chunk = *b"abcdefghijklmnop";
                chunk[at] = value;
                assert_eq!(
                    ident_run(&chunk),
                    bytes::ident_run(&chunk),
                    "{value:#x} at {at}"
                );
            }
        }
    }
}
