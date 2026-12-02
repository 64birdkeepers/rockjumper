// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where each instruction of a compiled body came from, so a profiler charges an inlined callee
//! its own time.
//!
//! An entry is written only where the body, the instruction or the chain changes.

/// The entries as the code is laid out.
#[derive(Default)]
pub(crate) struct Writer {
    bytes: Vec<u8>,
    /// The last entry, its offset, body, instruction and chain.
    last: Option<(u32, u32, u32, u32)>,
}

impl Writer {
    /// The code from `offset` on is `body`'s instruction `at`, in chain `chain`.
    pub(crate) fn note(&mut self, offset: u32, body: u32, at: u32, chain: u32) {
        let from = match self.last {
            Some((_, b, a, c)) if (b, a, c) == (body, at, chain) => return,
            Some((last, ..)) => last,
            None => 0,
        };
        for value in [offset.saturating_sub(from), body, at, chain] {
            put(&mut self.bytes, value);
        }
        self.last = Some((offset, body, at, chain));
    }

    pub(crate) fn finish(self) -> Vec<u8> {
        self.bytes
    }
}

/// What the code at `offset` was built from, by the entry at or before it.
///
/// The body, the instruction and the chain, or `None` before the first.
#[must_use]
pub fn find(table: &[u8], offset: u32) -> Option<(u32, u32, u32)> {
    let (mut at, mut here, mut found) = (0, 0u32, None);
    while at < table.len() {
        let next = here.checked_add(get(table, &mut at)?)?;
        if next > offset {
            break;
        }
        here = next;
        found = Some((
            get(table, &mut at)?,
            get(table, &mut at)?,
            get(table, &mut at)?,
        ));
    }
    found
}

fn put(out: &mut Vec<u8>, mut value: u32) {
    while value >= 0x80 {
        out.push(value as u8 | 0x80);
        value >>= 7;
    }
    out.push(value as u8);
}

fn get(table: &[u8], at: &mut usize) -> Option<u32> {
    let mut value = 0u32;
    for shift in (0..35).step_by(7) {
        let byte = *table.get(*at)?;
        *at += 1;
        value |= u32::from(byte & 0x7f) << shift;
        if byte < 0x80 {
            return Some(value);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_place_finds_what_its_code_was_built_from() {
        let mut writer = super::Writer::default();
        writer.note(4, 7, 0, 0);
        writer.note(10, 7, 0, 0);
        writer.note(20, 9, 300, 2);
        writer.note(70_000, 7, 1, 0);
        let table = writer.finish();
        assert_eq!(super::find(&table, 3), None);
        assert_eq!(super::find(&table, 4), Some((7, 0, 0)));
        assert_eq!(super::find(&table, 19), Some((7, 0, 0)));
        assert_eq!(super::find(&table, 20), Some((9, 300, 2)));
        assert_eq!(super::find(&table, 69_999), Some((9, 300, 2)));
        assert_eq!(super::find(&table, u32::MAX), Some((7, 1, 0)));
    }
}
