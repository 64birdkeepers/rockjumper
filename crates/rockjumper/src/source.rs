// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where a piece of code came from, the positions a stack trace prints.
//!
//! A frame reads `at f (/app/server.js:42:11)`, joining the frames with each body's instruction
//! spans. Line starts are built the first time a trace names a source. Lines and columns are
//! one-based, columns counted in UTF-16 units as source maps do.

use rustc_hash::FxHashMap;

use crate::heap::string::StringId;

/// What a program's text already is where its caller has it ([`Engine::keep_source`]).
///
/// [`Engine::keep_source`]: crate::Engine::keep_source
#[derive(Clone, Debug, Default)]
pub(crate) enum Held {
    /// Nothing the program can keep, the text is copied, where it is kept at all.
    #[default]
    Nothing,
    /// The string the text came as, kept as it is where it is ASCII.
    String(StringId),
    /// The text's WTF-8, made at its exact size for this program, kept as it is.
    Bytes(std::rc::Rc<[u8]>),
    /// A string beyond ASCII handed over as its WTF-8, kept as [`Held::Bytes`] is, so its spans
    /// count bytes, and named so an `eval`'s cache can still file the string.
    Encoded(StringId, std::rc::Rc<[u8]>),
    /// The host's own text, which lives as long as the program, kept where it is.
    Static(&'static [u8]),
}

/// A program's text as WTF-8, as the engine keeps it for the bodies compiled from it.
///
/// Shared where the engine or the host made it, and by reference where it is the host's own and
/// lives as long as the program, as a module compiled into the host.
#[derive(Clone, Debug)]
pub(crate) enum SourceBytes {
    Shared(std::rc::Rc<[u8]>),
    Static(&'static [u8]),
}

impl std::ops::Deref for SourceBytes {
    type Target = [u8];

    #[inline]
    fn deref(&self) -> &[u8] {
        match self {
            Self::Shared(bytes) => bytes,
            Self::Static(bytes) => bytes,
        }
    }
}

/// What a file is called when nobody said.
pub(crate) const ANONYMOUS: &str = "<anonymous>";

/// Where a script or a module came from, as the host knows it.
///
/// HTML's `[[HostDefined]]` word and whether its errors are muted, as for a cross-origin classic
/// script. Kept with the source, so its functions and evals answer `GetActiveScriptOrModule`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Origin {
    /// The host's word.
    pub host: u64,
    /// Whether a report of an exception from here must say nothing about it.
    pub muted: bool,
}

/// Where an `eval` or a `Function` was run from, kept as parts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct EvalOrigin {
    /// The name of the function that called it, or [`ANONYMOUS`] for code with none.
    pub caller: std::rc::Rc<str>,
    /// The caller's source, an evalled text's origin, or a file and position.
    pub source: StringId,
    /// Where in the caller's source the call was, a byte offset.
    pub offset: u32,
}

/// One source text the engine has compiled, and what is known about it.
#[derive(Debug)]
pub(crate) struct SourceFile {
    /// What to call it in a trace, a path, a module specifier, or [`ANONYMOUS`].
    name: StringId,
    /// How many UTF-16 units at the start of line one are not the file's.
    ///
    /// Non-zero for a host's wrapper on line one ([`Engine::set_source_column_offset`]).
    ///
    /// [`Engine::set_source_column_offset`]: crate::Engine::set_source_column_offset
    first_column: u32,
    /// How many UTF-16 units at its end close that wrapper, the `\n})` after a function body.
    tail: u32,
    /// Where its first character stands in the file whose positions it reports, lines and units.
    ///
    /// For a script inside a document. See [`Engine::set_source_start`].
    ///
    /// [`Engine::set_source_start`]: crate::Engine::set_source_start
    start: (u32, u32),
    /// Where it came from, see [`Origin`].
    origin: Origin,
    /// For a text an `eval` or a `Function` compiled, where that was.
    eval_origin: Option<EvalOrigin>,
    /// What a `//# sourceURL=` comment called it, which traces print.
    source_url: Option<StringId>,
    /// What a `//# sourceMappingURL=` comment said of it, which a code cache keeps.
    source_mapping_url: Option<StringId>,
    /// Its text as WTF-8, where the engine keeps it as bytes ([`Engine::keep_source`]).
    ///
    /// [`Engine::keep_source`]: crate::Engine::keep_source
    bytes: Option<SourceBytes>,
    /// The byte offset each line begins at, and the text, `None` until first asked.
    ///
    /// Built lazily since most programs never throw, the text kept since columns need the bytes.
    lines: Option<Lines>,
}

/// What a source has to be read to answer a position.
#[derive(Clone, Debug)]
struct Lines {
    /// The byte offset each line begins at, the first being zero.
    starts: std::rc::Rc<[u32]>,
    /// The text, as WTF-8.
    text: SourceBytes,
    /// How many UTF-16 units come before every [`UNITS_EVERY`]th byte.
    units_at: std::rc::Rc<[u32]>,
}

/// How far apart the UTF-16 counts before a byte are kept.
///
/// A column is counted from the nearest, not from its line's start, since a minified line can be
/// megabytes long.
const UNITS_EVERY: usize = 4096;

impl Lines {
    fn of(text: SourceBytes) -> Self {
        let mut units_at = Vec::with_capacity(text.len() / UNITS_EVERY + 2);
        let mut count = 0;
        units_at.push(0);
        for block in text.chunks(UNITS_EVERY) {
            count += units(block);
            units_at.push(count);
        }
        Self {
            starts: line_starts(&text).into(),
            units_at: units_at.into(),
            text,
        }
    }

    /// How many UTF-16 units precede a byte offset of the text.
    fn units_before(&self, offset: usize) -> Option<u32> {
        let block = offset / UNITS_EVERY;
        let from = block * UNITS_EVERY;
        Some(self.units_at.get(block)? + units(self.text.get(from..offset)?))
    }
}

/// Every source the engine has compiled, by the interned text itself.
///
/// Keyed by text, since a file's many bodies share one place.
#[derive(Debug, Default)]
pub(crate) struct Sources {
    /// What is known about each.
    files: FxHashMap<StringId, SourceFile>,
    /// The sources whose line table holds a copy of their text, the most recent last.
    ///
    /// Only [`COPIED_TABLES`] of them keep it, so a text evalled under many names is not copied
    /// each time.
    copied: std::collections::VecDeque<StringId>,
    /// The host words of the sources forgotten since the host last asked, kept once it asked to
    /// hear of them ([`crate::Engine::watch_forgotten_origins`]).
    forgotten: Option<Vec<u64>>,
}

/// How many sources keep a copy of their text in their line table ([`Sources::copied`]).
const COPIED_TABLES: usize = 8;

impl Sources {
    /// Records what a newly compiled source is called.
    ///
    /// The first name wins, the same text compiled twice is the same file, and `eval` of a string
    /// that happens to equal a file's contents should not rename the file.
    pub(crate) fn note(
        &mut self,
        source: StringId,
        name: StringId,
        (first_column, tail): (u32, u32),
        start: (u32, u32),
        origin: Origin,
        eval_origin: Option<EvalOrigin>,
    ) {
        self.files.entry(source).or_insert(SourceFile {
            name,
            first_column,
            tail,
            start,
            origin,
            eval_origin,
            source_url: None,
            source_mapping_url: None,
            bytes: None,
            lines: None,
        });
    }

    /// Where a source begins in the file it reports positions for, see [`SourceFile::start`].
    pub(crate) fn start(&self, source: StringId) -> (u32, u32) {
        self.files.get(&source).map_or((0, 0), |file| file.start)
    }

    /// Records what a `//# sourceURL=` comment called a source.
    pub(crate) fn set_source_url(&mut self, source: StringId, url: StringId) {
        if let Some(file) = self.files.get_mut(&source) {
            file.source_url = Some(url);
        }
    }

    /// What a `//# sourceURL=` comment called a source, if one did.
    pub(crate) fn source_url(&self, source: StringId) -> Option<StringId> {
        self.files.get(&source).and_then(|file| file.source_url)
    }

    /// Records what a `//# sourceMappingURL=` comment said of a source.
    pub(crate) fn set_source_mapping_url(&mut self, source: StringId, url: StringId) {
        if let Some(file) = self.files.get_mut(&source) {
            file.source_mapping_url = Some(url);
        }
    }

    /// What a `//# sourceMappingURL=` comment said of a source, if one did.
    pub(crate) fn source_mapping_url(&self, source: StringId) -> Option<StringId> {
        self.files
            .get(&source)
            .and_then(|file| file.source_mapping_url)
    }

    /// Where an `eval` or a `Function` made a source from.
    pub(crate) fn eval_origin(&self, source: StringId) -> Option<EvalOrigin> {
        self.files
            .get(&source)
            .and_then(|file| file.eval_origin.clone())
    }

    /// Whether an `eval` elsewhere than `here` compiled the text before, which makes two scripts.
    pub(crate) fn eval_origin_differs(&self, source: StringId, here: Option<&EvalOrigin>) -> bool {
        let (Some(here), Some(file)) = (here, self.files.get(&source)) else {
            return false;
        };
        file.eval_origin.as_ref().is_some_and(|known| known != here)
    }

    /// Where a source came from, if the engine was told.
    pub(crate) fn origin(&self, source: StringId) -> Option<Origin> {
        self.files.get(&source).map(|file| file.origin)
    }

    /// Keeps a source's text as WTF-8 bytes, under the string that names it.
    pub(crate) fn keep_bytes(&mut self, source: StringId, bytes: SourceBytes) {
        if let Some(file) = self.files.get_mut(&source) {
            file.bytes = Some(bytes);
        }
    }

    /// A source's text, where it is kept as bytes.
    pub(crate) fn bytes(&self, source: StringId) -> Option<SourceBytes> {
        self.files.get(&source).and_then(|file| file.bytes.clone())
    }

    /// The units of a host's wrapper at a source's start and at its end, none for a source that is
    /// all the host's text.
    pub(crate) fn wrapper(&self, source: StringId) -> (u32, u32) {
        self.files
            .get(&source)
            .map_or((0, 0), |file| (file.first_column, file.tail))
    }

    /// What a source is called, if the engine was told.
    pub(crate) fn name(&self, source: StringId) -> Option<StringId> {
        self.files.get(&source).map(|file| file.name)
    }

    /// Forgets every source whose text the collector did not keep.
    ///
    /// Every body compiled from a text holds it, so nothing can name a forgotten one.
    pub(crate) fn retain(&mut self, live: impl Fn(StringId) -> bool) {
        let forgotten = &mut self.forgotten;
        self.files.retain(|&source, file| {
            let kept = live(source);
            if !kept
                && file.origin.host != 0
                && let Some(words) = forgotten.as_mut()
            {
                words.push(file.origin.host);
            }
            kept
        });
    }

    /// Every source known, by its text.
    pub(crate) fn sources(&self) -> impl Iterator<Item = StringId> + '_ {
        self.files.keys().copied()
    }

    /// Every name, and what each file's magic comments said, for the collector.
    ///
    /// A root, there are a few hundred of these, one per file, not one per body, and an entry whose
    /// name had been swept would answer a trace with a dangling handle.
    pub(crate) fn names(&self) -> impl Iterator<Item = StringId> {
        self.files.values().flat_map(|file| {
            std::iter::once(file.name)
                .chain(file.source_url)
                .chain(file.source_mapping_url)
        })
    }
}

/// Where in a source something is.
#[derive(Clone, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub struct Position {
    /// What the file is called.
    pub file: String,
    /// Which line, counting from one.
    pub line: u32,
    /// Which UTF-16 code unit of that line, counting from one.
    pub column: u32,
}

impl std::fmt::Display for Position {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}:{}:{}", self.file, self.line, self.column)
    }
}

/// One frame of a stack trace, named as call sites name it.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
#[non_exhaustive]
pub struct TraceFrame {
    /// What the function is called, `None` for an anonymous one and a script's top level.
    pub function: Option<String>,
    /// For a method call, what the receiver is, `Foo` in `at Foo.bar`.
    pub type_name: Option<String>,
    /// The name the receiver holds a method under, `other` in `at Object.m [as other]`.
    pub method: Option<String>,
    /// Whether the receiver makes it a method call, not a global, nullish or new object.
    pub method_call: bool,
    /// Whether it was called with `new`.
    pub constructor: bool,
    /// Where an `eval` or a `Function` made the code from, `eval at f (file:1:2)`.
    pub eval_origin: Option<String>,
    /// Where in its source the frame is, `None` for a built-in, shown as `<anonymous>`.
    ///
    /// For a wasm frame, line one and the byte offset plus one as the column.
    pub at: Option<Position>,
    /// For a WebAssembly frame, the function and the byte offset of its instruction.
    pub wasm: Option<WasmFrame>,
    /// Whether the frame is an awaiting one after the stack's frames, `at async f`.
    pub is_async: bool,
    /// For an async combinator item's frame, which and its index, `at async Promise.all (index 2)`.
    pub promise: Option<PromiseFrame>,
}

/// An item of a promise combinator, as a frame of an async trace.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct PromiseFrame {
    /// The combinator's name, `all`, `allSettled` or `any`.
    pub combinator: String,
    /// The item's place in the iterable.
    pub index: u32,
}

/// Where a wasm frame is, beyond the module, what a trace prints as `wasm-function[1]:0x49`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct WasmFrame {
    /// The function's index among the module's, imports first.
    pub function: u32,
    /// The byte offset in the module of the instruction, where it is known.
    pub offset: Option<u32>,
}

impl TraceFrame {
    /// Where the frame is, as its line says it.
    fn write_location(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let file = self
            .at
            .as_ref()
            .map(|at| at.file.as_str())
            .filter(|file| !file.is_empty() && *file != ANONYMOUS);
        if file.is_none()
            && let Some(origin) = &self.eval_origin
        {
            write!(f, "{origin}, ")?;
        }
        f.write_str(file.unwrap_or(ANONYMOUS))?;
        match &self.at {
            Some(at) => write!(f, ":{}:{}", at.line, at.column),
            None => Ok(()),
        }
    }

    /// A method call's name, receiver type and alias.
    fn write_method_call(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let type_name = self.type_name.as_deref().filter(|name| !name.is_empty());
        let method = self.method.as_deref().filter(|name| !name.is_empty());
        if let Some(function) = self.function.as_deref().filter(|name| !name.is_empty()) {
            if let Some(type_name) = type_name
                && is_identifier(function)
                && function != type_name
            {
                write!(f, "{type_name}.")?;
            }
            f.write_str(function)?;
            if let Some(method) = method
                && !ends_with_method_name(function, method)
            {
                write!(f, " [as {method}]")?;
            }
            Ok(())
        } else {
            if let Some(type_name) = type_name {
                write!(f, "{type_name}.")?;
            }
            f.write_str(method.unwrap_or(ANONYMOUS))
        }
    }
}

impl std::fmt::Display for TraceFrame {
    /// The one line a trace has per frame.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if let (Some(wasm), Some(at)) = (&self.wasm, &self.at) {
            let place = match wasm.offset {
                Some(offset) => format!("{}:wasm-function[{}]:{offset:#x}", at.file, wasm.function),
                None => format!("{}:wasm-function[{}]", at.file, wasm.function),
            };
            return match &self.function {
                Some(name) => write!(f, "{name} ({place})"),
                None => f.write_str(&place),
            };
        }
        if self.is_async {
            f.write_str("async ")?;
            if let Some(item) = &self.promise {
                return write!(f, "Promise.{} (index {})", item.combinator, item.index);
            }
        }
        let function = self.function.as_deref().filter(|name| !name.is_empty());
        if self.method_call {
            self.write_method_call(f)?;
        } else if self.constructor {
            write!(f, "new {}", function.unwrap_or(ANONYMOUS))?;
        } else if let Some(function) = function {
            f.write_str(function)?;
        } else {
            return self.write_location(f);
        }
        f.write_str(" (")?;
        self.write_location(f)?;
        f.write_str(")")
    }
}

/// Whether a name is one identifier, so a type may prefix it.
fn is_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(rockjumper_syntax::is_id_start)
        && chars.all(rockjumper_syntax::is_id_continue)
}

/// Whether `name` ends with `method` after a `.` or a space.
fn ends_with_method_name(name: &str, method: &str) -> bool {
    name == method
        || name
            .strip_suffix(method)
            .is_some_and(|before| before.ends_with(['.', ' ']))
}

/// The byte offset each line of `text` begins at, the first being zero.
fn line_starts(text: &[u8]) -> Vec<u32> {
    let mut starts = vec![0];
    for (at, &byte) in text.iter().enumerate() {
        // `\r\n` counts once, a lone `\r` breaks a line, and U+2028 and U+2029 begin `0xE2 0x80`.
        let breaks = match byte {
            b'\n' => true,
            b'\r' => text.get(at + 1) != Some(&b'\n'),
            0xe2 => matches!(text.get(at + 1..at + 3), Some([0x80, 0xa8 | 0xa9])),
            _ => false,
        };
        if breaks {
            let width = if byte == 0xe2 { 3 } else { 1 };
            starts.push((at + width) as u32);
        }
    }
    starts
}

/// How many UTF-16 code units `text` holds, the unit source maps count columns in.
///
/// Counted a byte at a time, so pieces cut anywhere add up ([`Lines::units_before`]).
fn units(text: &[u8]) -> u32 {
    text.iter()
        .map(|&byte| u32::from(byte & 0xc0 != 0x80) + u32::from(byte >= 0xf0))
        .sum()
}

/// Sources and the running script.
impl crate::Engine {
    /// What the next source compiled should be called.
    ///
    /// Set by a host before text it knows the origin of. Modules are named by their specifier,
    /// `eval` and `new Function` bodies `<anonymous>`.
    pub fn set_source_name(&mut self, name: &str) {
        self.source_name = name.to_string();
    }

    /// What the next source compiled is called.
    #[must_use]
    pub fn source_name(&self) -> &str {
        &self.source_name
    }

    /// How many UTF-16 units at the next source's first line's start are not the file's.
    ///
    /// For a host's newline-free wrapper on the first line, as `CommonJS` has, or a shell's
    /// `"use strict";`, so a report's column and line point into the text as written. Reset by
    /// the next compile, like [`Engine::set_source_name`].
    ///
    /// [`Engine::set_source_name`]: crate::Engine::set_source_name
    pub fn set_source_column_offset(&mut self, units: u32) {
        self.source_column_offset = units;
    }

    /// [`Engine::set_source_column_offset`] for a wrapper the engine puts around a host's whole
    /// text, `prefix` units before it on its first line and `tail` after it, so coverage counts in
    /// the text's own offsets as V8's `CompileFunction` reports them.
    ///
    /// [`Engine::set_source_column_offset`]: crate::Engine::set_source_column_offset
    pub(crate) fn set_source_wrapper(&mut self, prefix: u32, tail: u32) {
        self.source_column_offset = prefix;
        self.source_tail = tail;
    }

    /// Where the next source's first character stands in its file, counted from one.
    ///
    /// A call site's `getPosition()` still counts from the source's own start. Reset by the next
    /// compile, like [`Engine::set_source_name`].
    ///
    /// [`Engine::set_source_name`]: crate::Engine::set_source_name
    pub fn set_source_start(&mut self, line: u32, column: u32) {
        self.source_start = (line.saturating_sub(1), column.saturating_sub(1));
    }

    /// Settles what the next source is called, where its entry point has not said.
    ///
    /// A host's name wins, then the shell's path, then [`ANONYMOUS`].
    pub(crate) fn name_this_source(&mut self) {
        if self.source_name.is_empty() && !self.script_path.is_empty() {
            self.source_name = self.script_path.clone();
        }
    }

    /// A program's text kept for its bodies, a one-byte string as is, else WTF-8.
    ///
    /// The bytes go under a small string ([`Sources::keep_bytes`]), the caller's where it made them
    /// ([`Held::Bytes`]). Bodies hold the handle ([`Code::source`]).
    ///
    /// [`Code::source`]: crate::bytecode::Code::source
    pub(crate) fn keep_source(
        &mut self,
        source: &[u8],
        held: Held,
    ) -> (StringId, Option<SourceBytes>) {
        // A text an `eval` ran before, from somewhere else, is a source of its own, what its frames
        // say of where it was evalled is where this one was, and the string is the same one. So is
        // one compiled before under another origin, whose host word its `import()` asks with.
        let elsewhere = matches!(held, Held::String(id)
            if self.sources.eval_origin_differs(id, self.source_eval_origin.as_ref())
                || self.sources.origin(id).is_some_and(|origin| origin != self.source_origin));
        let bytes = match held {
            // An ASCII string is kept as it is, its WTF-8 being the same bytes, so a body's spans
            // count its units and bytes alike. Any other text is kept as WTF-8, so spans count
            // bytes for every source.
            Held::String(held) if !elsewhere && source.is_ascii() => {
                self.note_source(held);
                return (held, None);
            }
            Held::Bytes(bytes) | Held::Encoded(_, bytes) => {
                debug_assert!(
                    std::ptr::eq(&raw const *bytes, source),
                    "the bytes handed over are not the text read"
                );
                SourceBytes::Shared(bytes)
            }
            Held::Static(bytes) => {
                debug_assert!(
                    std::ptr::eq(bytes, source),
                    "the bytes handed over are not the text read"
                );
                SourceBytes::Static(bytes)
            }
            Held::String(_) | Held::Nothing => SourceBytes::Shared(source.into()),
        };
        self.note_allocation();
        // A cell of its own, never one another source shares, the handle is what the source is
        // known by, and its text is not what it says.
        let key = self.strings.from_latin1(b"<source>");
        self.note_source(key);
        self.sources.keep_bytes(key, bytes.clone());
        (key, Some(bytes))
    }

    /// The text of a source between two offsets, as `Function.prototype.toString` gives it.
    ///
    /// `None` for a slice of a text kept as bytes that holds more units than a string may.
    pub(crate) fn source_slice(
        &mut self,
        source: StringId,
        start: u32,
        end: u32,
    ) -> Option<StringId> {
        match self.sources.bytes(source) {
            Some(bytes) => {
                let text = &bytes[start as usize..end as usize];
                let most = crate::heap::string::MAX_LENGTH as usize;
                if text.len() > most && rockjumper_syntax::wtf8_measure(text).0 > most {
                    return None;
                }
                Some(self.string_from_wtf8(text))
            }
            None => Some(self.strings.substring(source, start, end)),
        }
    }

    /// How long a source is in its spans' offsets, its WTF-8 bytes, which an ASCII text kept as a
    /// string has as many of as units.
    pub(crate) fn source_len(&self, source: StringId) -> u32 {
        match self.sources.bytes(source) {
            Some(bytes) => bytes.len() as u32,
            None => self.strings.len_of(source),
        }
    }

    /// Records a freshly interned source text under the current name.
    ///
    /// Called from the compiler, which is the one place that knows a source has become a body.
    pub(crate) fn note_source(&mut self, source: StringId) {
        // An evalled text's origin is the first source's after the eval said it, and no other's,
        // the code it runs compiles more, a file a host loads among it.
        let eval_origin = self.source_eval_origin.take();
        if self.sources.name(source).is_some() {
            return;
        }
        // Interning may collect, so the text is rooted until its entry exists.
        let guard = self.root(crate::value::Value::string(source.raw()));
        let name = if self.source_name.is_empty() {
            ANONYMOUS.to_string()
        } else {
            self.source_name.clone()
        };
        let name = self.string(&name);
        self.unroot(guard);
        let first_column = std::mem::take(&mut self.source_column_offset);
        let tail = std::mem::take(&mut self.source_tail);
        let start = std::mem::take(&mut self.source_start);
        self.sources.note(
            source,
            name,
            (first_column, tail),
            start,
            self.source_origin,
            eval_origin,
        );
        // A debugger is told of it (`Debugger.scriptParsed`), when it next asks.
        self.note_parsed(source);
    }

    /// Notes a text that is no script's, such as JSON, as an unnamed source.
    pub(crate) fn note_anonymous_source(&mut self, source: StringId) {
        let name = std::mem::take(&mut self.source_name);
        let origin = self.source_eval_origin.take();
        let column = std::mem::take(&mut self.source_column_offset);
        let tail = std::mem::take(&mut self.source_tail);
        let start = std::mem::take(&mut self.source_start);
        self.note_source(source);
        self.source_name = name;
        self.source_eval_origin = origin;
        self.source_column_offset = column;
        self.source_tail = tail;
        self.source_start = start;
    }

    /// Where the next source compiled comes from, kept until said again.
    ///
    /// What a browser says before every script, its own word and whether errors are muted.
    pub fn set_source_origin(&mut self, origin: Origin) {
        self.source_origin = origin;
    }

    /// Keeps the host word of every source the collector forgets from here on, which
    /// [`Engine::take_forgotten_origins`](crate::Engine::take_forgotten_origins) hands over.
    ///
    /// A source lives as long as some body compiled from it, so a host that keeps something for
    /// a word, as node's `vm` keeps a script's import callback, can let it go with the code.
    pub fn watch_forgotten_origins(&mut self) {
        self.sources.forgotten.get_or_insert_with(Vec::new);
    }

    /// The host words of the sources forgotten since the last call, one for each source, so a
    /// word given to several sources comes once for each of them. Empty unless
    /// [`Engine::watch_forgotten_origins`](crate::Engine::watch_forgotten_origins) was called.
    pub fn take_forgotten_origins(&mut self) -> Vec<u64> {
        self.sources
            .forgotten
            .as_mut()
            .map_or_default(std::mem::take)
    }

    /// The running script or module, `GetActiveScriptOrModule`, `None` when nothing runs.
    pub fn active_script(&mut self) -> Option<ActiveScript> {
        let code = self
            .job_frames()
            .iter()
            .rev()
            .map(|frame| frame.code)
            .find(|code| code.is_some())?;
        Some(self.script_of_code(code))
    }

    /// The script or module a function's body came from, `None` for natives.
    pub fn script_of_function(
        &mut self,
        function: crate::heap::object::ObjectId,
    ) -> Option<ActiveScript> {
        self.door_object(function);
        let crate::heap::object::ObjectData::Function { code, .. } =
            *self.objects.get(function).data()
        else {
            return None;
        };
        code.is_some().then(|| self.script_of_code(code))
    }

    /// What the magic comments of the source a function's body came from said, the last valid
    /// `//# sourceURL=` and `//# sourceMappingURL=`, `None` for a native.
    ///
    /// As V8's script keeps them for node's loaders, which find a module's source map by them.
    /// The lexer read them, so a comment inside a string or a template literal says nothing. A
    /// body read from its code cache says what the compiled one said.
    #[must_use]
    pub fn function_comments(
        &mut self,
        function: crate::heap::object::ObjectId,
    ) -> Option<crate::ScriptComments> {
        self.door_object(function);
        let crate::heap::object::ObjectData::Function { code, .. } =
            *self.objects.get(function).data()
        else {
            return None;
        };
        code.is_some().then(|| self.comments_of_code(code))
    }

    /// [`Self::function_comments`] of a module's source, `None` for an id naming no module and
    /// for a module with no text of its own, a JSON, WebAssembly or synthetic one.
    #[must_use]
    pub fn module_comments(
        &mut self,
        module: crate::module::ModuleId,
    ) -> Option<crate::ScriptComments> {
        let code = self.modules.get(module as usize)?.code;
        code.is_some().then(|| self.comments_of_code(code))
    }

    /// What the comments of a body's source said, kept per file as it was compiled or loaded.
    fn comments_of_code(&mut self, code: crate::function::CodeId) -> crate::ScriptComments {
        let source = self.codes.get(code).source;
        let said = (
            self.sources.source_url(source),
            self.sources.source_mapping_url(source),
        );
        let mut text = |said: Option<StringId>| {
            said.filter(|&said| self.strings.is_live(said))
                .map(|said| self.strings.to_rust_string(said))
        };
        crate::ScriptComments {
            source_url: text(said.0),
            source_mapping_url: text(said.1),
        }
    }

    /// What a body's source is called and came from.
    pub(crate) fn script_of_code(&mut self, code: crate::function::CodeId) -> ActiveScript {
        let (source, module) = {
            let held = self.codes.get(code);
            (held.source, held.module.get())
        };
        let name = self
            .sources
            .name(source)
            .filter(|&name| self.strings.is_live(name));
        let name = name.map_or_else(
            || ANONYMOUS.to_string(),
            |name| self.strings.to_rust_string(name),
        );
        let origin = self.sources.origin(source).unwrap_or_default();
        let module = (module != crate::module::NO_MODULE && (module as usize) < self.modules.len())
            .then_some(module);
        let realm = module.map_or(self.realm_index, |module| {
            self.modules[module as usize].realm
        }) as usize;
        ActiveScript {
            name,
            origin,
            module,
            realm,
        }
    }

    /// The frames of the running job, none below where it began, as `GetActiveScriptOrModule`
    /// sees the execution context stack.
    fn job_frames(&self) -> &[crate::engine::Frame] {
        self.frames.get(self.job_floor..).unwrap_or_default()
    }

    /// The origin of whatever runs now, inherited by an `eval` or `new Function` body.
    ///
    /// With no script running, as when a job calls `eval` itself, the code is its realm's, whose
    /// word it takes where the host gave none, as V8 hands the realm as such code's referrer.
    pub(crate) fn inherited_origin(&self) -> Origin {
        self.job_frames()
            .iter()
            .rev()
            .map(|frame| frame.code)
            .find(|code| code.is_some())
            .and_then(|code| self.sources.origin(self.codes.get(code).source))
            .unwrap_or_else(|| {
                let mut origin = self.source_origin;
                if origin.host == 0 {
                    origin.host = self.realm.origin;
                }
                origin
            })
    }
}

/// A script or a module, as a host asks about the running one ([`Engine::active_script`]).
///
/// [`Engine::active_script`]: crate::Engine::active_script
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ActiveScript {
    /// What its source is called, a URL, a path, a specifier, or `ANONYMOUS`.
    pub name: String,
    /// Where it came from.
    pub origin: Origin,
    /// Its module, if it is one.
    pub module: Option<crate::module::ModuleId>,
    /// The realm it belongs to, a module's own. For a script, the realm running now.
    pub realm: usize,
}

/// What a sampling profiler reads.
impl crate::Engine {
    /// Where a sampling profiler looks when a signal stops the engine's thread.
    ///
    /// The frame list, how many frames were on when the slow path began, and the running native, as
    /// raw addresses for a reader on this stopped thread.
    #[must_use]
    pub fn profile_marks(&self) -> ProfileMarks {
        ProfileMarks {
            frames: &raw const self.frames,
            slow_frames: &raw const self.slow_frames,
            native: &raw const self.running_native,
        }
    }

    /// What the native with this object number is called, empty for a dead number.
    #[must_use]
    pub fn native_name(&mut self, object: u32) -> String {
        match self.objects.id_of(object) {
            Some(id) => self.function_name_text(id),
            None => String::new(),
        }
    }

    /// The kind of instruction a frame at `pc` runs, a frame's `pc` being past it.
    #[must_use]
    pub fn instruction_kind(&self, code: u32, pc: u32) -> Option<String> {
        let held = self
            .codes
            .try_get(crate::function::CodeId::from_raw(code))?;
        let instr = held.instrs.get((pc as usize).checked_sub(1)?)?;
        let text = format!("{instr:?}");
        Some(
            text.split(|ch: char| !ch.is_ascii_alphanumeric())
                .next()
                .unwrap_or_default()
                .to_string(),
        )
    }

    /// What a compiled body's function is called, for a profiler that has its number.
    ///
    /// Empty where the body has no name of its own, which most of a program's functions do not.
    #[must_use]
    pub fn body_name(&mut self, code: u32) -> String {
        self.codes
            .try_get(crate::function::CodeId::from_raw(code))
            .map(|held| held.name)
            .map_or_else(String::new, |name| self.strings.to_rust_string(name))
    }

    /// Whether a number names a body, for a profiler that has only the number.
    #[must_use]
    pub fn is_body(&self, code: u32) -> bool {
        self.codes.id_of(code).is_some()
    }

    /// Where the instruction at `pc` of body `code` came from, as [`Api::position_of`].
    ///
    /// [`Api::position_of`]: crate::Api::position_of
    pub fn body_position(&mut self, code: u32, pc: u32) -> Option<Position> {
        let id = self.codes.id_of(code)?;
        self.position_of(id, pc)
    }

    /// Where the body with this number was written, empty for one without a source.
    pub fn body_location(&mut self, code: u32) -> Option<Position> {
        let id = crate::function::CodeId::from_raw(code);
        let entry = self.codes.try_get(id)?.entry;
        self.position_of(id, 0)
            .or_else(|| self.position_of(id, entry))
    }

    /// The unchecked half of [`Api::position_of`](crate::Api::position_of).
    #[must_use]
    pub(crate) fn position_of(
        &mut self,
        code: crate::function::CodeId,
        pc: u32,
    ) -> Option<Position> {
        let (source, offset) = {
            let body = self.codes.try_get(code)?;
            (body.source, body.spans.get(pc as usize)?)
        };
        self.position_at(source, offset)
    }

    /// The same, for a body held by reference rather than by number.
    pub(crate) fn position_in(
        &mut self,
        body: &crate::bytecode::Code,
        pc: u32,
    ) -> Option<Position> {
        let offset = body.spans.get(pc as usize)?;
        self.position_at(body.source, offset)
    }

    /// The same, naming the file as a trace does.
    pub(crate) fn position_for_trace(&mut self, source: StringId, offset: u32) -> Option<Position> {
        let mut position = self.position_at(source, offset)?;
        if let Some(url) = self.sources.source_url(source) {
            position.file = self.strings.to_rust_string(url);
        }
        Some(position)
    }

    pub(crate) fn position_at(&mut self, source: StringId, offset: u32) -> Option<Position> {
        let file = self.sources.name(source)?;
        let file = self.strings.to_rust_string(file);
        let (line, column) = self.line_and_column(source, offset)?;
        Some(Position { file, line, column })
    }

    /// The text of one line of a source without its break.
    ///
    /// `line` counts from one in the file's numbering ([`Engine::set_source_start`]).
    ///
    /// [`Engine::set_source_start`]: crate::Engine::set_source_start
    pub(crate) fn source_line(&mut self, source: StringId, line: u32) -> Option<String> {
        let line = line.checked_sub(self.sources.start(source).0)?;
        let lines = self.line_table(source)?;
        let at = (line as usize).checked_sub(1)?;
        let start = *lines.starts.get(at)? as usize;
        let end = lines
            .starts
            .get(at + 1)
            .map_or(lines.text.len(), |&next| next as usize);
        let text = String::from_utf8_lossy(lines.text.get(start..end)?);
        let text = text.trim_end_matches(['\n', '\r', '\u{2028}', '\u{2029}']);
        // Line one of a wrapped source begins with the host's wrapper, no text of the file.
        let skipped = if at == 0 {
            self.sources
                .files
                .get(&source)
                .map_or(0, |file| file.first_column)
        } else {
            0
        };
        Some(past_units(text, skipped).to_string())
    }

    /// How many UTF-16 units lie between two byte offsets.
    pub(crate) fn units_between(&mut self, source: StringId, start: u32, end: u32) -> Option<u32> {
        let lines = self.line_table(source)?;
        let len = lines.text.len() as u32;
        let (start, inside) = (start.min(len), end.min(len));
        Some(
            lines.units_before(inside.max(start) as usize)? - lines.units_before(start as usize)?
                + (end - inside),
        )
    }

    /// A source's text as WTF-8, its spans' offsets indexing it (`crate::message::callsite`).
    pub(crate) fn source_text(&mut self, source: StringId) -> Option<SourceBytes> {
        Some(self.line_table(source)?.text)
    }

    /// Turns a byte offset into a one-based line and UTF-16 column of the reported file.
    pub(crate) fn line_and_column(&mut self, source: StringId, offset: u32) -> Option<(u32, u32)> {
        let lines = self.line_table(source)?;
        // The last line beginning at or before the offset.
        let line = lines
            .starts
            .partition_point(|&start| start <= offset)
            .max(1);
        let start = lines.starts[line - 1] as usize;
        let mut column = lines.units_before(offset as usize)? - lines.units_before(start)? + 1;
        let (skipped, (lines_before, units_before)) = self
            .sources
            .files
            .get(&source)
            .map_or((0, (0, 0)), |file| (file.first_column, file.start));
        // Only line one of a wrapped source shifts, saturating so a wrapper position reads as one.
        if line == 1 {
            column = column
                .saturating_sub(skipped)
                .max(1)
                .saturating_add(units_before);
        }
        Some((
            u32::try_from(line)
                .unwrap_or(u32::MAX)
                .saturating_add(lines_before),
            column,
        ))
    }

    /// The line an offset is on, without counting its column, for profile samples.
    #[cfg(any(unix, windows))]
    pub(crate) fn line_of(&mut self, source: StringId, offset: u32) -> Option<u32> {
        let lines = self.line_table(source)?;
        let line = lines
            .starts
            .partition_point(|&start| start <= offset)
            .max(1);
        let before = self
            .sources
            .files
            .get(&source)
            .map_or(0, |file| file.start.0);
        Some(
            u32::try_from(line)
                .unwrap_or(u32::MAX)
                .saturating_add(before),
        )
    }

    /// How many UTF-16 units of a source come before a byte offset, as `getPosition` answers.
    pub(crate) fn units_before(&mut self, source: StringId, offset: u32) -> Option<u32> {
        let lines = self.line_table(source)?;
        lines.units_before(offset as usize)
    }

    /// The byte offset in a source of a line and column as [`Self::line_and_column`] numbers them,
    /// the file's own numbering, its wrapper and first line's shift taken back out, the offset a
    /// body's span counts in.
    ///
    /// A column past its line's end stops there. `None` for a line the source does not have.
    pub(crate) fn byte_offset_of(
        &mut self,
        source: StringId,
        line: u32,
        column: u32,
    ) -> Option<u32> {
        let (skipped, (lines_before, units_before)) = self
            .sources
            .files
            .get(&source)
            .map_or((0, (0, 0)), |file| (file.first_column, file.start));
        let line = line.checked_sub(lines_before)?;
        let lines = self.line_table(source)?;
        let index = usize::try_from(line).ok()?.checked_sub(1)?;
        let start = *lines.starts.get(index)? as usize;
        let end = lines
            .starts
            .get(index + 1)
            .map_or(lines.text.len(), |&next| next as usize);
        // Line one's columns were shifted past the wrapper and by the file's first column.
        let column = if line == 1 {
            column
                .saturating_sub(units_before)
                .max(1)
                .saturating_add(skipped)
        } else {
            column.max(1)
        };
        // The line's characters walked to the column, one of four bytes being two units.
        let text = lines.text.get(start..end)?;
        let (mut at, mut units) = (0, 1);
        while units < column && at < text.len() {
            let (width, counted) = match text[at] {
                0xf0.. => (4, 2),
                0xe0.. => (3, 1),
                0xc0.. => (2, 1),
                _ => (1, 1),
            };
            at += width;
            units += counted;
        }
        u32::try_from(start + at.min(text.len())).ok()
    }

    /// The line table for a source, built on first use and kept afterwards.
    fn line_table(&mut self, source: StringId) -> Option<Lines> {
        if let Some(file) = self.sources.files.get(&source)
            && let Some(lines) = &file.lines
        {
            return Some(lines.clone());
        }
        let (text, copied): (SourceBytes, bool) =
            match self.sources.files.get(&source)?.bytes.clone() {
                Some(bytes) => (bytes, false),
                None => (
                    SourceBytes::Shared(self.strings.to_wtf8(source).into()),
                    true,
                ),
            };
        let lines = Lines::of(text);
        let file = self.sources.files.get_mut(&source)?;
        file.lines = Some(lines.clone());
        if copied {
            self.sources.copied.push_back(source);
            if self.sources.copied.len() > COPIED_TABLES
                && let Some(oldest) = self.sources.copied.pop_front()
                && let Some(file) = self.sources.files.get_mut(&oldest)
            {
                file.lines = None;
            }
        }
        Some(lines)
    }
}

/// Where a sampling profiler looks when it stops the engine's thread.
///
/// What [`Engine::profile_marks`](crate::Engine::profile_marks) answers.
#[derive(Clone, Copy, Debug)]
pub struct ProfileMarks {
    /// The engine's frame list.
    frames: *const crate::engine::FrameStack,
    /// How many frames were on when the slow path was entered, or zero.
    slow_frames: *const u32,
    /// The native running, or [`ObjectId::NONE`].
    ///
    /// [`ObjectId::NONE`]: crate::heap::object::ObjectId::NONE
    native: *const crate::heap::object::ObjectId,
}

/// What a sample found the interpreter running, [`ProfileMarks::interpreted`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Sampled {
    /// The body's number, as [`Engine::body_name`](crate::Engine::body_name) takes it.
    pub body: u32,
    /// The frame's position in it, past the instruction it runs.
    pub pc: u32,
    /// Whether the frame is the one the slow path was entered for.
    pub slow: bool,
}

impl ProfileMarks {
    /// The three addresses as words, for a signal handler that keeps them in atomics.
    #[must_use]
    pub fn to_words(self) -> [usize; 3] {
        [
            self.frames.expose_provenance(),
            self.slow_frames.expose_provenance(),
            self.native.expose_provenance(),
        ]
    }

    /// The marks [`ProfileMarks::to_words`] gave.
    #[must_use]
    pub fn from_words([frames, slow_frames, native]: [usize; 3]) -> Self {
        Self {
            frames: std::ptr::with_exposed_provenance(frames),
            slow_frames: std::ptr::with_exposed_provenance(slow_frames),
            native: std::ptr::with_exposed_provenance(native),
        }
    }

    /// The body the interpreter's innermost frame runs, and where, read in a signal.
    ///
    /// The list is read as the stopped thread last wrote it, copied bit for bit, never borrowed or
    /// dropped. A body number is for [`Engine::body_name`](crate::Engine::body_name) to check.
    ///
    /// # Safety
    /// On the thread of the engine the marks came from, while that engine lives and that thread is
    /// stopped, in a signal handler that interrupted it.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub unsafe fn interpreted(self) -> Option<Sampled> {
        if self.frames.is_null() {
            return None;
        }
        // SAFETY: the marks name the engine's frame stack, which lives as long as the engine and
        // does not move. The copy is of the stack's own words, made with a volatile read so that it
        // happens now and is not assumed from code the signal interrupted, and `ManuallyDrop` keeps
        // it from freeing what the original owns.
        let copy = std::mem::ManuallyDrop::new(unsafe { std::ptr::read_volatile(self.frames) });
        let (first, length) = (copy.as_ptr(), copy.len());
        if length == 0 || length > 1 << 24 || first.is_null() || !first.is_aligned() {
            return None;
        }
        // SAFETY: the last of `length` frames the copied pointer leads to, read through a raw
        // pointer to the one field, the buffer is the frame list's, in this thread's heap.
        let (code, pc) = unsafe {
            let top = first.add(length - 1);
            (
                std::ptr::read_volatile(&raw const (*top).code),
                std::ptr::read_volatile(&raw const (*top).pc),
            )
        };
        // SAFETY: as the frame list, the engine's own field, one word the stopped thread last
        // wrote.
        let slow = !self.slow_frames.is_null()
            && unsafe { std::ptr::read_volatile(self.slow_frames) } as usize == length;
        Some(Sampled {
            body: code.raw(),
            pc,
            slow,
        })
    }

    /// The native running, by its object number, if one is, for [`Engine::native_name`].
    ///
    /// # Safety
    /// As [`ProfileMarks::interpreted`].
    ///
    /// [`Engine::native_name`]: crate::Engine::native_name
    #[must_use]
    pub unsafe fn native(self) -> Option<u32> {
        if self.native.is_null() {
            return None;
        }
        // SAFETY: the engine's own field, which lives as long as the engine. One plain word the
        // interrupted thread last wrote.
        let held = unsafe { std::ptr::read_volatile(self.native) };
        held.is_some().then(|| held.raw())
    }
}

/// What follows the first `units` UTF-16 units of `text`.
fn past_units(text: &str, units: u32) -> &str {
    let mut seen = 0;
    for (index, character) in text.char_indices() {
        if seen >= units {
            return &text[index..];
        }
        seen += character.len_utf16() as u32;
    }
    ""
}
