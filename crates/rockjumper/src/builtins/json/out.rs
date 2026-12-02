// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a stringification writes, Latin-1 while every unit fits a byte, then UTF-16.
//!
//! A text that would be longer than the longest string gives its units back at once and writes
//! nothing more ([`Out::is_too_long`]), so a value naming one long string many times is refused
//! early.

use rockjumper_syntax::{Text, TextRef};

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::string::StringId;
use crate::message::Message;
use crate::value::Value;

/// The longest text a string holds, past which the text is refused.
fn longest() -> usize {
    #[cfg(test)]
    if let Some(longest) = LONGEST.get() {
        return longest;
    }
    crate::heap::string::MAX_LENGTH as usize
}

#[cfg(test)]
std::thread_local! {
    /// A shorter [`longest`], so a test reaches it without writing half a gigabyte.
    pub(super) static LONGEST: std::cell::Cell<Option<usize>> = const { std::cell::Cell::new(None) };
}

/// The text so far, at the narrowest width that holds it.
#[derive(Debug, Clone)]
pub(super) struct Out {
    units: Units,
    /// Whether the text grew past the longest string.
    ///
    /// Its units are given back, and every later write is passed over. A refused text keeps no
    /// room, so each write finds none and asks here, out of the hot paths' way.
    refused: bool,
}

/// The units, of one width.
#[derive(Debug, Clone)]
enum Units {
    Narrow(Vec<u8>),
    Wide(Vec<u16>),
}

impl Out {
    pub(super) const fn new() -> Self {
        Self {
            units: Units::Narrow(Vec::new()),
            refused: false,
        }
    }

    /// Room for `units` from the start.
    pub(super) fn with_capacity(units: usize) -> Self {
        Self {
            units: Units::Narrow(Vec::with_capacity(units.min(longest()))),
            refused: false,
        }
    }

    /// How many units have been written.
    pub(super) fn len(&self) -> usize {
        match &self.units {
            Units::Narrow(units) => units.len(),
            Units::Wide(units) => units.len(),
        }
    }

    /// Whether the text grew past the longest string.
    pub(super) fn is_too_long(&self) -> bool {
        self.refused
    }

    /// The room the text has, `None` for one refused.
    #[cfg(test)]
    pub(super) fn room(&self) -> Option<usize> {
        if self.refused {
            return None;
        }
        Some(match &self.units {
            Units::Narrow(units) => units.capacity(),
            Units::Wide(units) => units.capacity(),
        })
    }

    /// Whether nothing has been written.
    pub(super) fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Takes back everything past the first `len` units, for a member that wrote nothing.
    pub(super) fn truncate(&mut self, len: usize) {
        match &mut self.units {
            Units::Narrow(units) => units.truncate(len),
            Units::Wide(units) => units.truncate(len),
        }
    }

    /// One ASCII punctuation unit, inlined as [`Out::latin1`] is.
    ///
    /// So no write asks which width the text has.
    #[inline(always)]
    pub(super) fn byte(&mut self, unit: u8) {
        // Where there is room, the compare a push makes itself, and the growth out of line.
        match &mut self.units {
            Units::Narrow(units) if units.len() < units.capacity() => units.push(unit),
            Units::Wide(units) if units.len() < units.capacity() => units.push(u16::from(unit)),
            _ => self.latin1_slow(&[unit]),
        }
    }

    /// Latin-1 units as they are, ASCII keywords, digits and escapes among them.
    #[inline(always)]
    pub(super) fn latin1(&mut self, text: &[u8]) {
        match &mut self.units {
            Units::Narrow(units) if units.capacity() - units.len() >= text.len() => {
                put(units, text);
            }
            _ => self.latin1_slow(text),
        }
    }

    /// [`Out::latin1`] where the text must grow, is wide, or is refused.
    #[cold]
    #[inline(never)]
    fn latin1_slow(&mut self, text: &[u8]) {
        if self.refused {
            return;
        }
        let fits = match &mut self.units {
            Units::Narrow(units) => {
                room(units, text.len()) && {
                    put(units, text);
                    true
                }
            }
            Units::Wide(units) => widen(units, text),
        };
        if !fits {
            self.refuse();
        }
    }

    /// UTF-16 units, narrow while they fit, the text widened at the first that does not.
    pub(super) fn wide(&mut self, text: &[u16]) {
        if self.refused {
            return;
        }
        if let Units::Narrow(units) = &mut self.units {
            if !room(units, text.len()) {
                self.refuse();
                return;
            }
            match text.iter().position(|&unit| unit > 0xff) {
                None => {
                    units.extend(text.iter().map(|&unit| unit as u8));
                    return;
                }
                Some(fits) => {
                    units.extend(text[..fits].iter().map(|&unit| unit as u8));
                    let widened: Vec<u16> = units.iter().map(|&unit| u16::from(unit)).collect();
                    self.units = Units::Wide(widened);
                    self.wide(&text[fits..]);
                    return;
                }
            }
        }
        if let Units::Wide(units) = &mut self.units {
            if !room(units, text.len()) {
                self.refuse();
                return;
            }
            units.extend_from_slice(text);
        }
    }

    /// Lets the text go, refused for its length.
    #[cold]
    #[inline(never)]
    fn refuse(&mut self) {
        self.units = Units::Narrow(Vec::new());
        self.refused = true;
    }

    /// A text of either width.
    pub(super) fn text(&mut self, text: TextRef<'_>) {
        match text {
            TextRef::Latin1(units) => self.latin1(units),
            TextRef::Utf16(units) => self.wide(units),
        }
    }

    /// Another piece written on its own and appended, as a member's quoted name.
    ///
    /// Inlined as [`Out::latin1`] is. A piece itself refused is never appended, its plan is not
    /// made ([`Out::is_too_long`]).
    #[inline(always)]
    pub(super) fn append(&mut self, other: &Self) {
        debug_assert!(!other.refused, "a refused piece is not appended");
        match &other.units {
            Units::Narrow(units) => self.latin1(units),
            Units::Wide(units) => self.wide(units),
        }
    }

    /// An int32's digits.
    #[inline(always)]
    pub(super) fn integer(&mut self, integer: i32) {
        let mut buffer = [0; crate::numeric::INTEGER_DIGITS];
        let at = crate::numeric::write_integer(i64::from(integer), &mut buffer);
        self.latin1(&buffer[at..]);
    }

    /// A finite number in decimal, a whole one by its digits, else as `Number::toString` writes.
    pub(super) fn number(&mut self, number: f64) {
        match crate::numeric::as_safe_integer(number) {
            Some(integer) => {
                let mut buffer = [0; crate::numeric::INTEGER_DIGITS];
                let at = crate::numeric::write_integer(integer, &mut buffer);
                self.latin1(&buffer[at..]);
            }
            None => self.latin1(crate::numeric::DecimalBuffer::new().format_finite_bytes(number)),
        }
    }

    /// A JSON string literal, `QuoteJSONString`.
    ///
    /// Unescaped runs copied as they are, and a quote, backslash, control character or lone
    /// surrogate escaped. A surrogate pair goes out as it is.
    #[inline(always)]
    pub(super) fn quote(&mut self, text: TextRef<'_>) {
        // Nothing to escape, most strings of a document, and narrow, the quotes and the text in one
        // reservation, where each was a call and a check of the width.
        if let (Units::Narrow(out), TextRef::Latin1(units)) = (&mut self.units, text)
            && super::plain_run(units, 0) == units.len()
            && out.capacity() - out.len() >= units.len() + 2
        {
            quoted(out, units);
            return;
        }
        self.quote_escaped(text);
    }

    /// [`Out::quote`] of a string with a unit to escape, or wide, or into wide units.
    #[inline(never)]
    fn quote_escaped(&mut self, text: TextRef<'_>) {
        self.byte(b'"');
        match text {
            TextRef::Latin1(units) => {
                let mut at = 0;
                while at < units.len() {
                    let run = super::plain_run(units, at) - at;
                    self.latin1(&units[at..at + run]);
                    at += run;
                    if let Some(&unit) = units.get(at) {
                        self.escape(u16::from(unit));
                        at += 1;
                    }
                }
            }
            TextRef::Utf16(units) => {
                let mut at = 0;
                while at < units.len() {
                    let start = at;
                    while let Some(&unit) = units.get(at) {
                        if (0xd800..0xdc00).contains(&unit)
                            && units
                                .get(at + 1)
                                .is_some_and(|low| (0xdc00..0xe000).contains(low))
                        {
                            at += 2;
                        } else if escaped(unit) || (0xd800..0xe000).contains(&unit) {
                            break;
                        } else {
                            at += 1;
                        }
                    }
                    self.wide(&units[start..at]);
                    if let Some(&unit) = units.get(at) {
                        self.escape(unit);
                        at += 1;
                    }
                }
            }
        }
        self.byte(b'"');
    }

    /// One unit that cannot go out as it is.
    fn escape(&mut self, unit: u16) {
        match unit {
            0x22 => self.latin1(b"\\\""),
            0x5c => self.latin1(b"\\\\"),
            0x08 => self.latin1(b"\\b"),
            0x0c => self.latin1(b"\\f"),
            0x0a => self.latin1(b"\\n"),
            0x0d => self.latin1(b"\\r"),
            0x09 => self.latin1(b"\\t"),
            // A control character, or a surrogate with no partner, `\u` and four lowercase digits.
            unit => {
                const HEX: &[u8; 16] = b"0123456789abcdef";
                let digits = [12u16, 8, 4, 0].map(|shift| HEX[usize::from(unit >> shift & 0xf)]);
                self.latin1(b"\\u");
                self.latin1(&digits);
            }
        }
    }

    /// The string the text is, made from the buffer as it stands.
    ///
    /// A wide buffer left with nothing wide is narrowed first.
    ///
    /// # Errors
    /// A `RangeError` for a text longer than a string.
    pub(super) fn finish(self, engine: &mut Engine) -> JsResult {
        if self.refused {
            return engine.throw_range_error(Message::InvalidStringLength, &[]);
        }
        engine.note_allocation();
        let text = match self.units {
            Units::Narrow(units) => {
                return Ok(Value::string(
                    engine.strings.from_latin1_buffer(units).raw(),
                ));
            }
            Units::Wide(units) if units.iter().all(|&unit| unit <= 0xff) => {
                Text::Latin1(units.iter().map(|&unit| unit as u8).collect())
            }
            Units::Wide(units) => Text::Utf16(units.into_boxed_slice()),
        };
        let id: StringId = engine.strings.from_text(text);
        Ok(Value::string(id.raw()))
    }
}

/// Whether `units` has room for `count` more, grown where it must, `false` past [`longest`].
///
/// The same compare a reservation makes, so a write that fits costs nothing more.
#[inline(always)]
fn room<T>(units: &mut Vec<T>, count: usize) -> bool {
    units.capacity() - units.len() >= count || grow(units, count)
}

/// [`room`]'s growth, doubling as a `Vec` does but never past [`longest`], so a text cannot run
/// past it in room it was given earlier.
#[cold]
#[inline(never)]
fn grow<T>(units: &mut Vec<T>, count: usize) -> bool {
    let longest = longest();
    let len = units.len();
    let Some(need) = len.checked_add(count).filter(|&need| need <= longest) else {
        return false;
    };
    let want = need.max(units.capacity().saturating_mul(2)).min(longest);
    units.reserve_exact(want - len);
    true
}

/// [`Out::latin1`] into wide units, out of the narrow path's way, `false` past [`longest`].
#[inline(never)]
fn widen(units: &mut Vec<u16>, text: &[u8]) -> bool {
    if !room(units, text.len()) {
        return false;
    }
    units.extend(text.iter().map(|&unit| u16::from(unit)));
    true
}

/// `text` between quotes appended into room for the three that is there.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn quoted(units: &mut Vec<u8>, text: &[u8]) {
    let (len, count) = (units.len(), text.len());
    debug_assert!(
        units.capacity() - len >= count + 2,
        "the caller found the room"
    );
    let to = units.as_mut_ptr().wrapping_add(len);
    // SAFETY: the caller found room for `count + 2` more bytes past `len`, the quote, the text and
    // the quote, each byte of which is written before the length says so. `text` is not the
    // vector's own storage.
    unsafe {
        to.write(b'"');
        copy(text, to.add(1));
        to.add(count + 1).write(b'"');
        units.set_len(len + count + 2);
    }
}

/// Bytes appended into room that is there, a short run without a `memcpy` call ([`copy`]).
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn put(units: &mut Vec<u8>, text: &[u8]) {
    let (len, count) = (units.len(), text.len());
    debug_assert!(units.capacity() - len >= count, "the caller found the room");
    if count > 32 {
        units.extend_from_slice(text);
        return;
    }
    // SAFETY: the caller found room for `count` more bytes past `len`, written before the length
    // says so. `text` is not the vector's own storage.
    unsafe {
        copy(text, units.as_mut_ptr().wrapping_add(len));
        units.set_len(len + count);
    }
}

/// `text` written at `to`, up to thirty-two bytes as two overlapping reads and writes, as `memcpy`
/// copies a short run, and a call past that.
///
/// # Safety
/// `to` has room for `text.len()` bytes, none of them `text`'s.
#[inline(always)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn copy(text: &[u8], to: *mut u8) {
    let (count, from) = (text.len(), text.as_ptr());
    // SAFETY: each pair of reads and writes is at the start of the run and at its end less the
    // width, which the width at most `count` keeps inside `text` and inside the room the caller
    // promises.
    unsafe {
        match count {
            33.. => core::ptr::copy_nonoverlapping(from, to, count),
            17..=32 => {
                let (head, tail) = (
                    from.cast::<u128>().read_unaligned(),
                    from.add(count - 16).cast::<u128>().read_unaligned(),
                );
                to.cast::<u128>().write_unaligned(head);
                to.add(count - 16).cast::<u128>().write_unaligned(tail);
            }
            8..=16 => {
                let (head, tail) = (
                    from.cast::<u64>().read_unaligned(),
                    from.add(count - 8).cast::<u64>().read_unaligned(),
                );
                to.cast::<u64>().write_unaligned(head);
                to.add(count - 8).cast::<u64>().write_unaligned(tail);
            }
            4..=7 => {
                let (head, tail) = (
                    from.cast::<u32>().read_unaligned(),
                    from.add(count - 4).cast::<u32>().read_unaligned(),
                );
                to.cast::<u32>().write_unaligned(head);
                to.add(count - 4).cast::<u32>().write_unaligned(tail);
            }
            _ => {
                for at in 0..count {
                    to.add(at).write(*from.add(at));
                }
            }
        }
    }
}

/// Whether `QuoteJSONString` always escapes a unit, a quote, a backslash or a control character.
const fn escaped(unit: u16) -> bool {
    unit < 0x20 || unit == 0x22 || unit == 0x5c
}
