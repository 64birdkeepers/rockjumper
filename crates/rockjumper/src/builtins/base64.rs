// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `Uint8Array` to and from base64 and hexadecimal.
//!
//! The decoder's end is written out, since three short last chunks, `"YQ=="`, `"YQ"` and `"YR=="`,
//! behave differently under each `lastChunkHandling`. Each exit reports the chunk, the count and
//! how far it read, which `setFromBase64` hands back.

use std::fmt::Write as _;

use crate::JsResult;
use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::heap::shape::Attributes;
use crate::heap::string::StringId;
use crate::heap::table::{ElementKind, View};
use crate::message::Message;
use crate::ops::property::Property;
use crate::realm::NativeError;
use crate::value::Value;
use rockjumper_syntax::TextRef;

/// The standard alphabet, in value order.
const STANDARD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// The URL-safe one, which differs in its last two characters.
const URL_SAFE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Which of the two alphabets an option names.
///
/// Told apart by name, a `const` table has no one address to compare.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Alphabet {
    Standard,
    UrlSafe,
}

impl Alphabet {
    /// Its characters, in value order.
    fn table(self) -> &'static [u8; 64] {
        match self {
            Self::Standard => STANDARD,
            Self::UrlSafe => URL_SAFE,
        }
    }
}

/// What to do with a last chunk that is not four characters long.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum LastChunk {
    /// Decode it, and ignore bits that should have been zero.
    Loose,
    /// Refuse it, as the padding must be there and the spare bits zero.
    Strict,
    /// Leave it unread, so that whoever is streaming can prepend it to the next piece.
    StopBeforePartial,
}

/// Adds the six methods to `Uint8Array` and its prototype.
pub(super) fn install(engine: &mut Engine, constructor: ObjectId, prototype: ObjectId) {
    engine.free_method(constructor, "fromBase64", 1, |engine, _, args| {
        let text = require_string(engine, Engine::arg(args, 0))?;
        let (alphabet, last_chunk) = decode_options(engine, Engine::arg(args, 1))?;
        let length = engine.strings.len_of(text) as usize;
        crate::builtins::typed::within_budget(engine, base64_bytes(length))?;
        let outcome = match engine.strings.flatten(text) {
            TextRef::Latin1(units) => from_base64(units, alphabet, last_chunk, usize::MAX),
            TextRef::Utf16(units) => from_base64(units, alphabet, last_chunk, usize::MAX),
        };
        if let Some(message) = outcome.error {
            return Err(engine.error_from(NativeError::Syntax, message, &[]));
        }
        Ok(make_array(engine, outcome.bytes))
    });
    engine.free_method(constructor, "fromHex", 1, |engine, _, args| {
        let text = require_string(engine, Engine::arg(args, 0))?;
        let length = engine.strings.len_of(text) as usize;
        crate::builtins::typed::within_budget(engine, length / 2)?;
        let outcome = match engine.strings.flatten(text) {
            TextRef::Latin1(units) => from_hex(units, usize::MAX),
            TextRef::Utf16(units) => from_hex(units, usize::MAX),
        };
        if let Some(message) = outcome.error {
            return Err(engine.error_from(NativeError::Syntax, message, &[]));
        }
        Ok(make_array(engine, outcome.bytes))
    });

    engine.free_method(prototype, "toBase64", 0, |engine, this, args| {
        let view = require_bytes(engine, this, "toBase64")?;
        let options = super::options_object(engine, Engine::arg(args, 0))?;
        let key = engine.key("alphabet");
        let named = engine.get(options, key)?;
        let alphabet = alphabet_of(engine, named)?;
        let key = engine.key("omitPadding");
        let omit = engine.get(options, key)?;
        let omit = engine.to_boolean(omit);
        require_live(engine, view)?;
        let bytes = bytes_of(engine, view);
        engine.string_fits(bytes.len().div_ceil(3).saturating_mul(4))?;
        let text = to_base64(&bytes, alphabet, omit);
        Ok(engine.string_value(&text))
    });
    engine.free_method(prototype, "toHex", 0, |engine, this, _| {
        let view = require_bytes(engine, this, "toHex")?;
        require_live(engine, view)?;
        let bytes = bytes_of(engine, view);
        engine.string_fits(bytes.len().saturating_mul(2))?;
        let mut text = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            write!(text, "{byte:02x}").expect("a String takes every write");
        }
        Ok(engine.string_value(&text))
    });

    engine.method(prototype, "setFromBase64", 1, |engine, this, args| {
        let view = require_bytes(engine, this, "setFromBase64")?;
        let text = require_string(engine, Engine::arg(args, 0))?;
        // Whether the buffer will take a write is settled *before* the options are read, a getter
        // among them must not run for a target that could never have been written to.
        require_writable(engine, view)?;
        let (alphabet, last_chunk) = decode_options(engine, Engine::arg(args, 1))?;
        require_live(engine, view)?;
        let room = engine.view_length(view);
        let outcome = match engine.strings.flatten(text) {
            TextRef::Latin1(units) => from_base64(units, alphabet, last_chunk, room),
            TextRef::Utf16(units) => from_base64(units, alphabet, last_chunk, room),
        };
        // The bytes that *were* decoded are written even when the rest was an error, because the
        // caller is told how far the reading got and may carry on from there.
        write_bytes(engine, view, &outcome.bytes);
        if let Some(message) = outcome.error {
            return Err(engine.error_from(NativeError::Syntax, message, &[]));
        }
        report(engine, outcome.read, outcome.bytes.len())
    });
    engine.method(prototype, "setFromHex", 1, |engine, this, args| {
        let view = require_bytes(engine, this, "setFromHex")?;
        let text = require_string(engine, Engine::arg(args, 0))?;
        require_writable(engine, view)?;
        let room = engine.view_length(view);
        let outcome = match engine.strings.flatten(text) {
            TextRef::Latin1(units) => from_hex(units, room),
            TextRef::Utf16(units) => from_hex(units, room),
        };
        write_bytes(engine, view, &outcome.bytes);
        if let Some(message) = outcome.error {
            return Err(engine.error_from(NativeError::Syntax, message, &[]));
        }
        report(engine, outcome.read, outcome.bytes.len())
    });
}

/// A `Uint8Array` receiver, whose buffer's survival is a later question.
///
/// The options are read first, and a getter among them may detach it.
fn require_bytes(engine: &mut Engine, this: Value, what: &str) -> JsResult<View> {
    if this.is_object()
        && let Some(view) = engine.typed_array_of(ObjectId::from_raw(this.as_handle()))
        && view.kind == ElementKind::Uint8
    {
        return Ok(view);
    }
    let shown = engine.describe(this);
    engine.throw_type_error(
        Message::IncompatibleMethodReceiver,
        &[&format!("Uint8Array.prototype.{what}"), &shown],
    )
}

/// Insists the buffer is still usable, asked after the options are read.
///
/// Refused by the running method's name.
fn require_live(engine: &mut Engine, view: View) -> JsResult<()> {
    if engine.view_out_of_bounds(view) {
        let method = format!(
            "Uint8Array.prototype.{}",
            engine.name_of_function(engine.running_native)
        );
        return engine.throw_type_error(Message::TypedArrayValidateErrorOperation, &[&method]);
    }
    Ok(())
}

/// The same for the two that write, which an immutable buffer refuses.
///
/// So `setFromHex("")` on one is a `TypeError`, not a no-op.
fn require_writable(engine: &mut Engine, view: View) -> JsResult<()> {
    require_live(engine, view)?;
    if engine
        .buffer(view.buffer)
        .is_some_and(|buffer| buffer.immutable)
    {
        return engine
            .throw_type("this typed array's buffer is immutable")
            .map(|_: Value| ());
    }
    Ok(())
}

/// The argument these four take, a string, never coerced into one.
fn require_string(engine: &mut Engine, value: Value) -> JsResult<StringId> {
    if !value.is_string() {
        return engine.throw_type_error(Message::ArgumentIsNonString, &["input"]);
    }
    Ok(StringId::from_raw(value.as_handle()))
}

/// An option outside its values, naming the value.
fn invalid_option<T>(engine: &mut Engine, value: Value) -> JsResult<T> {
    let shown = engine.describe(value);
    engine.throw_type_error(Message::InvalidOption, &[&shown])
}

/// `alphabet` and `lastChunkHandling`, read in that order.
fn decode_options(engine: &mut Engine, options: Value) -> JsResult<(Alphabet, LastChunk)> {
    let options = super::options_object(engine, options)?;
    let key = engine.key("alphabet");
    let named = engine.get(options, key)?;
    let alphabet = alphabet_of(engine, named)?;
    let key = engine.key("lastChunkHandling");
    let handling = engine.get(options, key)?;
    let last_chunk = if handling.is_undefined() {
        LastChunk::Loose
    } else {
        if !handling.is_string() {
            return invalid_option(engine, handling);
        }
        let text = engine.to_rust_string(handling)?;
        match text.as_str() {
            "loose" => LastChunk::Loose,
            "strict" => LastChunk::Strict,
            "stop-before-partial" => LastChunk::StopBeforePartial,
            _ => return invalid_option(engine, handling),
        }
    };
    Ok((alphabet, last_chunk))
}

/// One of the two alphabets, named.
fn alphabet_of(engine: &mut Engine, value: Value) -> JsResult<Alphabet> {
    if value.is_undefined() {
        return Ok(Alphabet::Standard);
    }
    // A String *primitive*, not something that would convert into one, `Object("base64")` is an
    // error and its `toString` is never called.
    if !value.is_string() {
        return invalid_option(engine, value);
    }
    let text = engine.to_rust_string(value)?;
    match text.as_str() {
        "base64" => Ok(Alphabet::Standard),
        "base64url" => Ok(Alphabet::UrlSafe),
        _ => invalid_option(engine, value),
    }
}

/// A copy of what a view holds.
fn bytes_of(engine: &Engine, view: View) -> Vec<u8> {
    let length = engine.view_length(view);
    match engine.buffer(view.buffer) {
        Some(buffer) => buffer.bytes.slice(view.offset, view.offset + length),
        None => Vec::new(),
    }
}

/// Writes over the start of a view.
fn write_bytes(engine: &mut Engine, view: View, source: &[u8]) {
    let offset = view.offset;
    if let Some(buffer) = engine.buffer_mut(view.buffer) {
        buffer.bytes.put(offset, source);
    }
}

/// A fresh `Uint8Array` holding these bytes.
fn make_array(engine: &mut Engine, bytes: Vec<u8>) -> Value {
    let object = super::typed::typed_array_over(engine, ElementKind::Uint8, bytes);
    Value::object(object.raw())
}

/// `{ read, written }`, which is what the two `setFrom` methods answer with.
fn report(engine: &mut Engine, read: usize, written: usize) -> JsResult {
    let object = engine.new_ordinary_object();
    for (name, count) in [("read", read), ("written", written)] {
        let key = engine.key(name);
        let property = Property::data(Value::from(count), Attributes::DEFAULT);
        engine.define_own_property(object, key, property)?;
    }
    Ok(Value::object(object.raw()))
}

/// The bytes as base64, with or without the padding.
fn to_base64(bytes: &[u8], alphabet: Alphabet, omit_padding: bool) -> String {
    let alphabet = alphabet.table();
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let packed = (u32::from(chunk[0]) << 16)
            | (u32::from(chunk.get(1).copied().unwrap_or(0)) << 8)
            | u32::from(chunk.get(2).copied().unwrap_or(0));
        let taken = chunk.len() + 1;
        for at in 0..taken {
            let bits = (packed >> (18 - at * 6)) & 0x3f;
            out.push(alphabet[bits as usize] as char);
        }
        if !omit_padding {
            for _ in taken..4 {
                out.push('=');
            }
        }
    }
    out
}

/// What a decode produced, and how much of the input it accounted for.
struct Decoded {
    /// How far the input was read, which is what a caller streams from.
    read: usize,
    /// The bytes, which are written even when the rest was an error.
    bytes: Vec<u8>,
    /// What went wrong, if anything, which says less than it knows.
    error: Option<Message>,
}

/// A string's code unit at either width, read in code units as the specification counts.
trait Unit: Copy {
    /// The unit as an ASCII byte, or `0xFF`, no base64 or hex digit, space or `=`, past ASCII.
    fn ascii(self) -> u8;
}

impl Unit for u8 {
    fn ascii(self) -> u8 {
        if self.is_ascii() { self } else { 0xff }
    }
}

impl Unit for u16 {
    fn ascii(self) -> u8 {
        u8::try_from(self).ok().filter(u8::is_ascii).unwrap_or(0xff)
    }
}

/// How many bytes base64 text of `length` units decodes to at most.
fn base64_bytes(length: usize) -> usize {
    length / 4 * 3 + 2
}

/// The five characters that may appear between base64 characters.
fn is_ascii_space(c: u8) -> bool {
    matches!(c, b'\t' | b'\n' | 0x0c | b'\r' | b' ')
}

/// Past any run of them.
fn skip_space<U: Unit>(units: &[U], mut at: usize) -> usize {
    while at < units.len() && is_ascii_space(units[at].ascii()) {
        at += 1;
    }
    at
}

/// One chunk of two, three or four six-bit values, as one, two or three bytes.
///
/// `strict` refuses a chunk whose spare bits are not zero, `"YR=="` is one byte under `loose` and
/// an error under `strict`, because the `R` carries bits that no byte of the answer holds.
fn decode_chunk(chunk: &[u8], strict: bool, out: &mut Vec<u8>) -> Option<Message> {
    let mut packed = 0u32;
    for at in 0..4 {
        packed |= u32::from(chunk.get(at).copied().unwrap_or(0)) << (18 - at * 6);
    }
    let bytes = [(packed >> 16) as u8, (packed >> 8) as u8, packed as u8];
    let taken = chunk.len() - 1;
    if strict && bytes[taken..].iter().any(|&byte| byte != 0) {
        return Some(Message::Base64ExtraBits);
    }
    out.extend_from_slice(&bytes[..taken]);
    None
}

/// The infra standard's forgiving-base64 decode, as a `;base64` `data:` URL needs.
///
/// The standard alphabet, white space skipped, unpadded last chunks taken. `None` for non-base64.
pub(crate) fn forgiving_decode(text: &str) -> Option<Vec<u8>> {
    let decoded = from_base64(
        text.as_bytes(),
        Alphabet::Standard,
        LastChunk::Loose,
        usize::MAX,
    );
    decoded.error.is_none().then_some(decoded.bytes)
}

/// `FromBase64`.
fn from_base64<U: Unit>(
    units: &[U],
    alphabet: Alphabet,
    last_chunk: LastChunk,
    max: usize,
) -> Decoded {
    let length = units.len();
    let mut bytes: Vec<u8> = Vec::with_capacity(base64_bytes(length).min(max));
    let mut chunk: Vec<u8> = Vec::with_capacity(4);
    let mut read = 0usize;
    let mut at = 0usize;
    if max == 0 {
        return Decoded {
            read: 0,
            bytes,
            error: None,
        };
    }
    loop {
        at = skip_space(units, at);
        if at == length {
            if chunk.is_empty() {
                return Decoded {
                    read: length,
                    bytes,
                    error: None,
                };
            }
            return match last_chunk {
                LastChunk::StopBeforePartial => Decoded {
                    read,
                    bytes,
                    error: None,
                },
                LastChunk::Strict => Decoded {
                    read,
                    bytes,
                    error: Some(Message::Base64InputRemainder),
                },
                LastChunk::Loose => {
                    if chunk.len() == 1 {
                        return Decoded {
                            read,
                            bytes,
                            error: Some(Message::Base64InputRemainder),
                        };
                    }
                    let error = decode_chunk(&chunk, false, &mut bytes);
                    Decoded {
                        read: length,
                        bytes,
                        error,
                    }
                }
            };
        }
        let c = units[at].ascii();
        at += 1;
        if c == b'=' {
            if chunk.len() < 2 {
                return Decoded {
                    read,
                    bytes,
                    error: Some(Message::InvalidBase64Character),
                };
            }
            at = skip_space(units, at);
            if chunk.len() == 2 {
                if at == length {
                    return match last_chunk {
                        LastChunk::StopBeforePartial => Decoded {
                            read,
                            bytes,
                            error: None,
                        },
                        _ => Decoded {
                            read,
                            bytes,
                            error: Some(Message::InvalidBase64Character),
                        },
                    };
                }
                if units[at].ascii() == b'=' {
                    at = skip_space(units, at + 1);
                }
            }
            if at < length {
                return Decoded {
                    read,
                    bytes,
                    error: Some(Message::InvalidBase64Character),
                };
            }
            let strict = last_chunk == LastChunk::Strict;
            let error = decode_chunk(&chunk, strict, &mut bytes);
            let read = if error.is_some() { read } else { length };
            return Decoded { read, bytes, error };
        }
        // The URL-safe alphabet is the standard one with two characters swapped, so the two are one
        // table and a translation rather than two searches.
        let c = if alphabet == Alphabet::UrlSafe {
            match c {
                b'+' | b'/' => {
                    return Decoded {
                        read,
                        bytes,
                        error: Some(Message::InvalidBase64Character),
                    };
                }
                b'-' => b'+',
                b'_' => b'/',
                other => other,
            }
        } else {
            c
        };
        let Some(value) = STANDARD.iter().position(|&held| held == c) else {
            return Decoded {
                read,
                bytes,
                error: Some(Message::InvalidBase64Character),
            };
        };
        // Stopping here rather than after the chunk is what keeps `setFromBase64` from writing
        // past the end of the array it was given.
        let remaining = max - bytes.len();
        if (remaining == 1 && chunk.len() == 2) || (remaining == 2 && chunk.len() == 3) {
            return Decoded {
                read,
                bytes,
                error: None,
            };
        }
        chunk.push(value as u8);
        if chunk.len() == 4 {
            if let Some(error) = decode_chunk(&chunk, false, &mut bytes) {
                return Decoded {
                    read,
                    bytes,
                    error: Some(error),
                };
            }
            chunk.clear();
            read = at;
            if bytes.len() == max {
                return Decoded {
                    read,
                    bytes,
                    error: None,
                };
            }
        }
    }
}

/// `FromHex`.
fn from_hex<U: Unit>(units: &[U], max: usize) -> Decoded {
    let mut bytes = Vec::with_capacity((units.len() / 2).min(max));
    if !units.len().is_multiple_of(2) {
        return Decoded {
            read: 0,
            bytes,
            error: Some(Message::InvalidHexString),
        };
    }
    let mut read = 0usize;
    while read < units.len() && bytes.len() < max {
        let digit = |unit: U| char::from(unit.ascii()).to_digit(16);
        let (Some(high), Some(low)) = (digit(units[read]), digit(units[read + 1])) else {
            return Decoded {
                read,
                bytes,
                error: Some(Message::InvalidHexString),
            };
        };
        bytes.push((high * 16 + low) as u8);
        read += 2;
    }
    Decoded {
        read,
        bytes,
        error: None,
    }
}
