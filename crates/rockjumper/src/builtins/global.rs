// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The global object's own properties.

use rockjumper_syntax::TextRef;

use crate::engine::Engine;
use crate::heap::shape::Attributes;
use crate::heap::string::StringId;
use crate::ops::property::Property;
use crate::value::Value;

pub(super) fn install(engine: &mut Engine) {
    let global = engine.realm.global;

    // `undefined`, `NaN` and `Infinity` are properties of the global object, and none of them may
    // be changed, which is why `undefined = 1` does nothing rather than breaking the world.
    for (name, value) in [
        ("undefined", Value::UNDEFINED),
        ("NaN", Value::NAN),
        ("Infinity", Value::double(f64::INFINITY)),
    ] {
        let key = engine.key(name);
        let property = Property::data(value, Attributes::NONE);
        engine.define_known(global, key, property);
    }

    let this = Value::object(global.raw());
    engine.global_property("globalThis", this);

    let eval_function = engine.method(global, "eval", 1, |engine, _, args| {
        let source = Engine::arg(args, 0);
        // `eval` of anything but a string is that thing, `eval(1)` is `1`, and `eval(f)` is `f`
        // rather than the text of `f`.
        let (source, vouched) = if source.is_string() {
            (source, false)
        } else {
            // `HostGetCodeForEval`, an object may stand for text, where the host says so.
            match engine.code_for_eval(source) {
                Some(text) => (text, true),
                None => return Ok(source),
            }
        };
        let held = StringId::from_raw(source.as_handle());
        // A host may forbid this outright, a content-security policy without `unsafe-eval`, a
        // sandbox that runs nothing it did not vet. See `crate::host::script`.
        if let Some(error) = engine.code_generation_refused() {
            return Err(error);
        }
        // A realm whose window is gone runs nothing it is handed, and says nothing about it.
        if engine.realm_is_detached() {
            return Ok(Value::UNDEFINED);
        }
        // The text compiled before by an indirect `eval`, run again (`crate::eval::EvalCached`),
        // the text's alone, whoever evaluates it.
        if let Some(program) = engine.eval_cache_hit(held, Engine::indirect_eval_ctx(false), None) {
            if let Some(error) = engine.eval_text_refused(held, vouched) {
                return Err(error);
            }
            return engine.run_script(program);
        }
        // An *indirect* eval, the only way this body is reached, is never strict because of its
        // caller. The direct form has its own instruction, which knows.
        engine.with_eval_text(held, |engine, text, held| {
            if let Some(error) = engine.code_generation_check_text(
                crate::host::script::CodeKind::Eval,
                text,
                vouched,
            ) {
                return Err(error);
            }
            engine.as_evalled(|engine| engine.eval_source_held(text, false, held))
        })
    });
    engine.realm.eval_function = Value::object(eval_function.raw());
    // Written out by compiled code where the site has met only numbers (`Arithmetic::IS_NAN`),
    // Chart.js and Stockcharts called them hundreds of thousands of times a run.
    let is_nan = engine.free_method(global, "isNaN", 1, |engine, _, args| {
        let value = engine.to_number(Engine::arg(args, 0))?;
        Ok(Value::bool(value.is_nan()))
    });
    engine.set_arithmetic(
        is_nan,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::IS_NAN,
            unary: None,
        },
    );
    let is_finite = engine.free_method(global, "isFinite", 1, |engine, _, args| {
        let value = engine.to_number(Engine::arg(args, 0))?;
        Ok(Value::bool(value.is_finite()))
    });
    engine.set_arithmetic(
        is_finite,
        crate::function::Arithmetic {
            kind: crate::function::Arithmetic::IS_FINITE,
            unary: None,
        },
    );
    // The four URI functions, `encodeURI` leaving URI-making characters alone, as
    // `encodeURIComponent` does not.
    engine.free_method(global, "encodeURI", 1, |engine, _, args| {
        encode(engine, Engine::arg(args, 0), URI_UNRESERVED | URI_RESERVED)
    });
    engine.free_method(global, "encodeURIComponent", 1, |engine, _, args| {
        encode(engine, Engine::arg(args, 0), URI_UNRESERVED)
    });
    engine.free_method(global, "decodeURI", 1, |engine, _, args| {
        decode(engine, Engine::arg(args, 0), URI_RESERVED)
    });
    engine.free_method(global, "decodeURIComponent", 1, |engine, _, args| {
        decode(engine, Engine::arg(args, 0), 0)
    });
    engine.free_method(global, "escape", 1, |engine, _, args| {
        escape(engine, Engine::arg(args, 0))
    });
    engine.free_method(global, "unescape", 1, |engine, _, args| {
        unescape(engine, Engine::arg(args, 0))
    });
}

/// A string's code unit at the width its flat text holds, so each function here reads a string
/// where it lies instead of a copy of its units.
trait Unit: Copy {
    /// The unit as sixteen bits.
    fn get(self) -> u16;
    /// A run of these units as bytes, where a unit is a byte.
    fn as_bytes(units: &[Self]) -> Option<&[u8]>;
}

impl Unit for u8 {
    #[inline]
    fn get(self) -> u16 {
        u16::from(self)
    }
    #[inline]
    fn as_bytes(units: &[Self]) -> Option<&[u8]> {
        Some(units)
    }
}

impl Unit for u16 {
    #[inline]
    fn get(self) -> u16 {
        self
    }
    #[inline]
    fn as_bytes(_: &[Self]) -> Option<&[u8]> {
        None
    }
}

/// A set of ASCII characters, a bit each.
const fn ascii_set(alphanumerics: bool, others: &[u8]) -> u128 {
    let mut set = 0u128;
    let mut byte = 0u8;
    while byte < 128 {
        if alphanumerics && byte.is_ascii_alphanumeric() {
            set |= 1 << byte;
        }
        byte += 1;
    }
    let mut at = 0;
    while at < others.len() {
        set |= 1 << others[at];
        at += 1;
    }
    set
}

#[inline]
fn in_set(set: u128, unit: u16) -> bool {
    unit < 128 && (set >> unit) & 1 != 0
}

/// The characters `escape` leaves alone, the ASCII alphanumerics and `@*_+-./`.
const ESCAPE_KEEPS: u128 = ascii_set(true, b"@*_+-./");

/// The characters neither `encode…` function ever escapes, the ASCII word characters and
/// `-.!~*'()`.
const URI_UNRESERVED: u128 = ascii_set(true, b"_-.!~*'()");

/// The characters a URI is built out of, which `encodeURI` keeps and `encodeURIComponent` does not.
const URI_RESERVED: u128 = ascii_set(false, b";/?:@&=+$,#");

const HEX: &[u8; 16] = b"0123456789ABCDEF";

/// The `URIError` every malformed escape or lone surrogate throws.
fn uri_malformed(engine: &mut Engine) -> crate::engine::JsResult {
    Err(engine.error_from(
        crate::realm::NativeError::Uri,
        crate::message::Message::URIMalformed,
        &[],
    ))
}

/// `escape(string)`, the web's encoding before `encodeURIComponent`.
///
/// By UTF-16 units, so an astral character becomes two `%uXXXX` escapes, which `unescape` undoes
/// exactly. Measured first, so the answer is written once at its length, and a string with nothing
/// to escape is its own answer.
fn escape(engine: &mut Engine, value: Value) -> crate::engine::JsResult {
    let id = engine.to_string_value(value)?;
    let len = match engine.strings.flatten(id) {
        TextRef::Latin1(units) => escaped_len(units),
        TextRef::Utf16(units) => escaped_len(units),
    };
    let Some(len) = len else {
        return Ok(Value::string(id.raw()));
    };
    engine.string_fits(usize::try_from(len).unwrap_or(usize::MAX))?;
    let mut out = Vec::with_capacity(len as usize);
    match engine.strings.flatten(id) {
        TextRef::Latin1(units) => escape_into(units, &mut out),
        TextRef::Utf16(units) => escape_into(units, &mut out),
    }
    debug_assert_eq!(out.len() as u64, len, "measured as written");
    Ok(Value::string(engine.strings.from_latin1_buffer(out).raw()))
}

/// How long `escape`'s answer is, `None` where nothing is escaped.
fn escaped_len<U: Unit>(units: &[U]) -> Option<u64> {
    let first = units
        .iter()
        .position(|&unit| !in_set(ESCAPE_KEEPS, unit.get()))?;
    let mut len = first as u64;
    for &unit in &units[first..] {
        let unit = unit.get();
        len += if in_set(ESCAPE_KEEPS, unit) {
            1
        } else if unit < 256 {
            3
        } else {
            6
        };
    }
    Some(len)
}

fn escape_into<U: Unit>(units: &[U], out: &mut Vec<u8>) {
    for &unit in units {
        let unit = unit.get();
        if in_set(ESCAPE_KEEPS, unit) {
            out.push(unit as u8);
        } else if unit < 256 {
            out.extend_from_slice(&[
                b'%',
                HEX[usize::from(unit >> 4)],
                HEX[usize::from(unit & 15)],
            ]);
        } else {
            out.extend_from_slice(&[
                b'%',
                b'u',
                HEX[usize::from(unit >> 12)],
                HEX[usize::from((unit >> 8) & 15)],
                HEX[usize::from((unit >> 4) & 15)],
                HEX[usize::from(unit & 15)],
            ]);
        }
    }
}

/// `unescape(string)`, which undoes it, and leaves anything that is not an escape alone.
fn unescape(engine: &mut Engine, value: Value) -> crate::engine::JsResult {
    let id = engine.to_string_value(value)?;
    let decoded = match engine.strings.flatten(id) {
        TextRef::Latin1(units) => unescape_units(units),
        TextRef::Utf16(units) => unescape_units(units),
    };
    Ok(match decoded {
        Some(decoded) => Value::string(decoded.into_string(engine).raw()),
        None => Value::string(id.raw()),
    })
}

/// [`unescape`]'s answer, `None` where there is no `%` to undo.
fn unescape_units<U: Unit>(units: &[U]) -> Option<Decoded> {
    let first = units
        .iter()
        .position(|&unit| unit.get() == u16::from(b'%'))?;
    let mut narrow = Vec::with_capacity(units.len());
    let fit = narrow.put_run(&units[..first]);
    let stopped = if fit < first {
        Some(fit)
    } else {
        unescape_into(units, first, &mut narrow)
    };
    let Some(stopped) = stopped else {
        return Some(Decoded::Narrow(narrow));
    };
    let mut wide = widened(&narrow, units.len() - stopped);
    drop(narrow);
    let done = unescape_into(units, stopped, &mut wide);
    debug_assert!(done.is_none(), "a wide answer holds every unit");
    Some(Decoded::Wide(wide))
}

/// [`unescape`] from unit `at` on, the unit where the answer needs a wider sink if it does.
fn unescape_into<U: Unit, S: Sink>(units: &[U], mut at: usize, out: &mut S) -> Option<usize> {
    while at < units.len() {
        let started = at;
        let mut unit = units[at].get();
        if unit == u16::from(b'%') {
            // `%uXXXX` first and `%XX` second, and neither unless every digit is one, `%zz` is
            // three ordinary characters.
            let long = at + 5 < units.len() && units[at + 1].get() == u16::from(b'u');
            let (from, width) = if long { (at + 2, 4) } else { (at + 1, 2) };
            if (long || at + 3 <= units.len())
                && let Some(code) = from_hex(&units[from..from + width])
            {
                unit = code;
                at += if long { 5 } else { 2 };
            }
        }
        if !out.put(unit) {
            return Some(started);
        }
        at += 1;
    }
    None
}

/// The value of a run of hexadecimal digits, or nothing for a bad one.
fn from_hex<U: Unit>(units: &[U]) -> Option<u16> {
    let mut value = 0u16;
    for &unit in units {
        value = value * 16 + u16::from(hex_digit(unit.get())?);
    }
    Some(value)
}

/// An ASCII hexadecimal digit's value.
#[inline]
fn hex_digit(unit: u16) -> Option<u8> {
    let byte = u8::try_from(unit).ok()?;
    char::from(byte).to_digit(16).map(|digit| digit as u8)
}

/// Where a decoded answer is written, a byte a unit until a unit needs two, each loop at one
/// width.
trait Sink {
    /// Appends a unit, false where it needs more than this sink's width.
    fn put(&mut self, unit: u16) -> bool;
    /// Appends a run of units kept as they are, and says how many it took before one too wide.
    fn put_run<U: Unit>(&mut self, run: &[U]) -> usize;
}

impl Sink for Vec<u8> {
    #[inline]
    fn put(&mut self, unit: u16) -> bool {
        let Ok(byte) = u8::try_from(unit) else {
            return false;
        };
        self.push(byte);
        true
    }

    #[inline]
    fn put_run<U: Unit>(&mut self, run: &[U]) -> usize {
        if let Some(bytes) = U::as_bytes(run) {
            self.extend_from_slice(bytes);
            return run.len();
        }
        let fit = run
            .iter()
            .position(|&unit| unit.get() > 0xff)
            .unwrap_or(run.len());
        self.extend(run[..fit].iter().map(|&unit| unit.get() as u8));
        fit
    }
}

impl Sink for Vec<u16> {
    #[inline]
    fn put(&mut self, unit: u16) -> bool {
        self.push(unit);
        true
    }

    #[inline]
    fn put_run<U: Unit>(&mut self, run: &[U]) -> usize {
        self.extend(run.iter().map(|&unit| unit.get()));
        run.len()
    }
}

/// The units written narrow so far, widened, with room for the most the rest can come to.
fn widened(narrow: &[u8], rest: usize) -> Vec<u16> {
    let mut wide = Vec::with_capacity(narrow.len() + rest);
    wide.extend(narrow.iter().map(|&byte| u16::from(byte)));
    wide
}

/// A decoded answer, narrow unless a unit needed two bytes.
enum Decoded {
    Narrow(Vec<u8>),
    Wide(Vec<u16>),
}

impl Decoded {
    /// The string, its buffer taken over where long.
    fn into_string(self, engine: &mut Engine) -> StringId {
        match self {
            Decoded::Narrow(bytes) => engine.strings.from_latin1_buffer(bytes),
            Decoded::Wide(units) => engine.strings.from_utf16_buffer(units),
        }
    }
}

/// `Encode`, which the two `encode…` functions differ only in the set they keep.
///
/// Works in code *points*, not code units, because the escape is the UTF-8 encoding of the
/// character, and a lone surrogate has no UTF-8 encoding, which is the one thing here that throws.
/// Measured first, so the answer is written once at its length, and a string with nothing to escape
/// is its own answer.
fn encode(engine: &mut Engine, value: Value, keeps: u128) -> crate::engine::JsResult {
    let id = engine.to_string_value(value)?;
    let measured = match engine.strings.flatten(id) {
        TextRef::Latin1(units) => encoded_len(units, keeps),
        TextRef::Utf16(units) => encoded_len(units, keeps),
    };
    let len = match measured {
        Ok(Some(len)) => len,
        Ok(None) => return Ok(Value::string(id.raw())),
        // An answer refused as too long before its lone surrogate is refused for that.
        Err(before) => {
            engine.string_fits(usize::try_from(before).unwrap_or(usize::MAX))?;
            return uri_malformed(engine);
        }
    };
    engine.string_fits(usize::try_from(len).unwrap_or(usize::MAX))?;
    let mut out = Vec::with_capacity(len as usize);
    match engine.strings.flatten(id) {
        TextRef::Latin1(units) => encode_into(units, keeps, &mut out),
        TextRef::Utf16(units) => encode_into(units, keeps, &mut out),
    }
    debug_assert_eq!(out.len() as u64, len, "measured as written");
    Ok(Value::string(engine.strings.from_latin1_buffer(out).raw()))
}

/// How long `Encode`'s answer is, `None` where nothing is escaped, and the length before a lone
/// surrogate as the error.
fn encoded_len<U: Unit>(units: &[U], keeps: u128) -> Result<Option<u64>, u64> {
    let Some(first) = units.iter().position(|&unit| !in_set(keeps, unit.get())) else {
        return Ok(None);
    };
    let mut len = first as u64;
    let mut at = first;
    while at < units.len() {
        let unit = units[at].get();
        if in_set(keeps, unit) {
            len += 1;
            at += 1;
            continue;
        }
        let Some((code, width)) = code_point_at(units, at) else {
            return Err(len);
        };
        // Three units for each byte of the character's UTF-8.
        len += 3 * match code {
            0..0x80 => 1,
            0x80..0x800 => 2,
            0x800..0x1_0000 => 3,
            _ => 4,
        };
        at += width;
    }
    Ok(Some(len))
}

fn encode_into<U: Unit>(units: &[U], keeps: u128, out: &mut Vec<u8>) {
    let mut at = 0;
    while at < units.len() {
        let unit = units[at].get();
        if in_set(keeps, unit) {
            out.push(unit as u8);
            at += 1;
            continue;
        }
        let Some((code, width)) = code_point_at(units, at) else {
            // Measured as no lone surrogate.
            return;
        };
        let mut bytes = [0u8; 4];
        for &byte in char::from_u32(code)
            .unwrap_or(char::REPLACEMENT_CHARACTER)
            .encode_utf8(&mut bytes)
            .as_bytes()
        {
            out.extend_from_slice(&[
                b'%',
                HEX[usize::from(byte >> 4)],
                HEX[usize::from(byte & 15)],
            ]);
        }
        at += width;
    }
}

/// `Decode`, putting back the escapes `preserve` names exactly as found.
///
/// So `decodeURI` leaves `%2F` alone, as `/` would change the address. A string with no `%` is its
/// own answer.
fn decode(engine: &mut Engine, value: Value, preserve: u128) -> crate::engine::JsResult {
    let id = engine.to_string_value(value)?;
    let decoded = match engine.strings.flatten(id) {
        TextRef::Latin1(units) => decode_units(units, preserve),
        TextRef::Utf16(units) => decode_units(units, preserve),
    };
    match decoded {
        Ok(Some(decoded)) => Ok(Value::string(decoded.into_string(engine).raw())),
        Ok(None) => Ok(Value::string(id.raw())),
        Err(()) => uri_malformed(engine),
    }
}

/// [`decode`]'s answer, `None` where there is no `%`, and an error for a malformed escape.
fn decode_units<U: Unit>(units: &[U], preserve: u128) -> Result<Option<Decoded>, ()> {
    let Some(first) = units.iter().position(|&unit| unit.get() == u16::from(b'%')) else {
        return Ok(None);
    };
    // Every escape shortens, so the answer is no longer than the string.
    let mut narrow = Vec::with_capacity(units.len());
    let fit = narrow.put_run(&units[..first]);
    let stopped = if fit < first {
        Some(fit)
    } else {
        decode_into(units, first, preserve, &mut narrow)?
    };
    let Some(stopped) = stopped else {
        return Ok(Some(Decoded::Narrow(narrow)));
    };
    let mut wide = widened(&narrow, units.len() - stopped);
    drop(narrow);
    let done = decode_into(units, stopped, preserve, &mut wide)?;
    debug_assert!(done.is_none(), "a wide answer holds every unit");
    Ok(Some(Decoded::Wide(wide)))
}

/// [`decode`] from unit `at` on, the unit or escape where the answer needs a wider sink if it
/// does, nothing of it written.
fn decode_into<U: Unit, S: Sink>(
    units: &[U],
    mut at: usize,
    preserve: u128,
    out: &mut S,
) -> Result<Option<usize>, ()> {
    while at < units.len() {
        if units[at].get() != u16::from(b'%') {
            let run = units[at..]
                .iter()
                .position(|&unit| unit.get() == u16::from(b'%'))
                .unwrap_or(units.len() - at);
            let fit = out.put_run(&units[at..at + run]);
            if fit < run {
                return Ok(Some(at + fit));
            }
            at += run;
            continue;
        }
        let first = hex_octet(units, at).ok_or(())?;
        // The leading ones of the first byte say how many bytes the character takes, none for
        // ASCII, and two to four for anything else.
        let width = first.leading_ones() as usize;
        if width == 0 {
            if in_set(preserve, u16::from(first)) {
                out.put_run(&units[at..at + 3]);
            } else {
                out.put(u16::from(first));
            }
            at += 3;
            continue;
        }
        if !(2..=4).contains(&width) {
            return Err(());
        }
        let mut bytes = [first, 0, 0, 0];
        for (step, byte) in bytes.iter_mut().enumerate().take(width).skip(1) {
            let next = at + step * 3;
            if units.get(next).map(|unit| unit.get()) != Some(u16::from(b'%')) {
                return Err(());
            }
            *byte = hex_octet(units, next).ok_or(())?;
        }
        let code = utf8_code_point(&bytes[..width]).ok_or(())?;
        // Past the basic plane a pair, whose first half no narrow sink takes.
        let written = if code < 0x1_0000 {
            out.put(code as u16)
        } else {
            let code = code - 0x1_0000;
            out.put(0xd800 | (code >> 10) as u16) && out.put(0xdc00 | (code & 0x3ff) as u16)
        };
        if !written {
            return Ok(Some(at));
        }
        at += width * 3;
    }
    Ok(None)
}

/// The code point two to four bytes of UTF-8 encode, nothing where one does not continue the
/// first, or for an overlong form, a surrogate, or past U+10FFFF, none of which is UTF-8.
fn utf8_code_point(bytes: &[u8]) -> Option<u32> {
    let width = bytes.len();
    let mut code = u32::from(bytes[0] & (0x7f >> width));
    for &byte in &bytes[1..] {
        if byte & 0xc0 != 0x80 {
            return None;
        }
        code = (code << 6) | u32::from(byte & 0x3f);
    }
    let least = match width {
        2 => 0x80,
        3 => 0x800,
        _ => 0x1_0000,
    };
    (code >= least && !(0xd800..0xe000).contains(&code) && code <= 0x10_ffff).then_some(code)
}

/// The two hexadecimal digits after a `%` at this index, as a byte.
fn hex_octet<U: Unit>(units: &[U], at: usize) -> Option<u8> {
    if at + 3 > units.len() {
        return None;
    }
    Some(hex_digit(units[at + 1].get())? * 16 + hex_digit(units[at + 2].get())?)
}

/// The code point at an index, and how many units it took. Nothing for a lone surrogate.
fn code_point_at<U: Unit>(units: &[U], at: usize) -> Option<(u32, usize)> {
    let first = u32::from(units[at].get());
    if !(0xd800..0xe000).contains(&first) {
        return Some((first, 1));
    }
    if first >= 0xdc00 {
        return None;
    }
    let second = u32::from(units.get(at + 1)?.get());
    if !(0xdc00..0xe000).contains(&second) {
        return None;
    }
    Some((0x10000 + ((first - 0xd800) << 10) + (second - 0xdc00), 2))
}
