// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compiling once and keeping the answer.
//!
//! [`Engine::code_cache`] writes a script's code after it ran and
//! [`Engine::compile_to_cache`] before, so a later run reads no text and starts with cold
//! inline caches. A cache is believed only where its bytes hash to what its first word says and
//! its version, shape and source hash match, and every body is still verified before it runs
//! (`crate::bytecode::verify`).
//!
//! [`Engine::code_cache`]: crate::Engine::code_cache
//! [`Engine::compile_to_cache`]: crate::Engine::compile_to_cache

use crate::JsResult;
use crate::bytecode::{
    Code, CodeFlags, Constant, Handler, Instr, Origin, Relazy, ScopeShape, SwitchTable, verify,
};
use crate::compile::cached::{
    CacheChecks, CachedAgain, CachedLazy, CachedProgram, LazyReader, LazyWriter,
};
use crate::function::CodeId;
use crate::heap::object::PropertyKey;
use crate::heap::scope::ScopeInfo;
use crate::heap::string::StringId;
use crate::host::ScopeKind;
use crate::value::Value;

/// What the first four bytes of an encoded cache say, the ones after its digest.
const MAGIC: u32 = 0x666a_7363;

/// The format's own version, bumped whenever what is written down changes shape.
const VERSION: u32 = 24;

/// A value a constant can hold, without a handle in it.
///
/// An array literal's contents are "primitives and holes, never mutable objects", so this is the
/// whole of what one can be.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
enum CachedValue {
    /// A hole, an element the literal did not write.
    Hole,
    /// `undefined`.
    Undefined,
    /// `null`.
    Null,
    /// A boolean.
    Bool(bool),
    /// A number by its bits, so `-0` and every `NaN` payload round-trip.
    Number(u64),
    /// A string, by its place in [`Cached::texts`].
    String(u32),
}

/// A constant, without a handle in it.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
enum CachedConstant {
    /// A number that did not fit in an instruction.
    Number(u64),
    /// A string, by its place in [`Cached::texts`].
    String(u32),
    /// A bigint, as the decimal it prints as.
    BigInt(String),
    /// An array literal's initial contents.
    Array {
        /// What is in it.
        values: Vec<CachedValue>,
        /// Room for the rest.
        capacity: u32,
    },
    /// An object literal's keys.
    Object {
        /// In insertion order, each by its place in [`Cached::texts`].
        keys: Vec<u32>,
    },
    /// A regular expression, as written.
    RegExp {
        /// The pattern between the slashes, by its place in [`Cached::texts`].
        pattern: u32,
        /// The letters after them, likewise.
        flags: u32,
    },
    /// A nested body, by its index in the cache.
    Function(u32),
    /// A well-known symbol, by its number.
    Symbol(u8),
    /// A tagged template's literal parts.
    Template {
        /// The source text of each part, by its place in [`Cached::texts`].
        raw: Vec<u32>,
        /// What each part means, or nothing for a part with an invalid escape.
        cooked: Vec<Option<u32>>,
    },
    /// Something this format does not know how to write down.
    ///
    /// Never produced by [`Engine::compile_to_cache`], so a future constant is a decode
    /// error.
    ///
    /// [`Engine::compile_to_cache`]: crate::Engine::compile_to_cache
    Unknown,
}

/// One scope description, without handles, each name by its place in [`Cached::texts`].
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
struct CachedScope {
    /// What each slot is called, the empty text for a slot no name claimed.
    names: Vec<u32>,
    /// Which of them are lexical.
    lexical: Vec<u32>,
    /// Which of them refuse assignment, and whether a sloppy write passes in silence.
    immutable: Vec<(u32, bool)>,
    /// Whether this is where an `eval`'s `var` belongs.
    variable_environment: bool,
    /// What opened it, [`scope_kind_word`]'s.
    kind: u8,
    /// A function's own scope, the function's name, the empty text for none.
    function: u32,
}

/// A scope's kind as the cache writes it.
const fn scope_kind_word(kind: ScopeKind) -> u8 {
    match kind {
        ScopeKind::Function => 0,
        ScopeKind::Block => 1,
        ScopeKind::Catch => 2,
        ScopeKind::With => 3,
        ScopeKind::Eval => 4,
        ScopeKind::Module => 5,
        ScopeKind::Script => 6,
    }
}

/// A scope's kind as the cache read it, a block's for a word no kind writes.
const fn scope_kind_of(word: u8) -> ScopeKind {
    match word {
        0 => ScopeKind::Function,
        2 => ScopeKind::Catch,
        3 => ScopeKind::With,
        4 => ScopeKind::Eval,
        5 => ScopeKind::Module,
        6 => ScopeKind::Script,
        _ => ScopeKind::Block,
    }
}

/// One compiled body, without handles.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
struct CachedBody {
    /// The instructions, written by a derive over the instruction set.
    instrs: Vec<Instr>,
    /// Where each of them came from.
    spans: Vec<u32>,
    /// The pool.
    constants: Vec<CachedConstant>,
    /// The exception handlers.
    handlers: Vec<Handler>,
    /// The switch tables.
    switches: Vec<SwitchTable>,
    /// The scopes the body opens.
    scopes: Vec<CachedScope>,
    /// What the function is called, by its place in [`Cached::texts`].
    name: u32,
    /// The name inferred for it, the empty text for none.
    inferred: u32,
    /// Where a sloppy body runs a class's strict part.
    strict_sites: Vec<(u32, u32)>,
    /// The flags, as the bits they are.
    flags: u32,
    /// The counts and positions a frame needs.
    locals: u32,
    /// How deep the operand stack can get.
    max_stack: u32,
    /// What `length` reports.
    arity: u32,
    /// How many parameters were written.
    param_count: u32,
    /// Where the parameter prologue ends.
    params_end: u32,
    /// Where a module's body begins.
    hoist_end: u32,
    /// Where a frame starts running.
    entry: u32,
    /// Which scope a module's bindings live in.
    module_scope: u32,
    /// The scope slot each mapped parameter went into.
    mapped_params: Vec<u32>,
    /// The body's extent in its source.
    span: (u32, u32),
    /// How many properties a constructor adds to `this`, room for which its objects get.
    expected_properties: u8,
    /// Where it reads a binding that only ever holds one closure (`Code::fixed_reads`), believed
    /// only of a cache its host vouches for.
    fixed_reads: Vec<(u32, u16, u32)>,
    /// Where it reads a parameter nothing writes (`Code::settled_reads`), believed as those are.
    settled_reads: Vec<(u32, u16, u32)>,
    /// Where its text is, or what compiling it at its first call needs.
    origin: CachedOrigin,
}

/// Where a body came from ([`Origin`]), and for a stub what compiling it needs.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
enum CachedOrigin {
    /// Not one function's body, a script's own.
    None,
    /// Compiled with the code around it, where its text is.
    Read(CachedAgain),
    /// A stub, or a body compiled at its first call, its inputs and stub flags.
    Deferred { lazy: CachedLazy, stub_flags: u32 },
}

/// A whole cache, every body of one source, and which one it starts at.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
struct Cached {
    /// What the first four bytes of the encoding say.
    magic: u32,
    /// The format's version.
    version: u32,
    /// How many instructions the writing engine had and how wide one was.
    ///
    /// The cheapest check that the instruction set has not changed.
    shape: (u32, u32),
    /// How long the source was, and what it hashed to.
    source: (u64, u64),
    /// What the script's `//# sourceURL=` and `//# sourceMappingURL=` comments said, which name
    /// its frames and its map once it is read as they did once it was compiled.
    comments: (Option<String>, Option<String>),
    /// Every text the bodies name, each once as WTF-8, the empty one first.
    ///
    /// So a name that a thousand bodies share is read and interned once.
    texts: Vec<Vec<u8>>,
    /// Every body, the root first.
    bodies: Vec<CachedBody>,
    /// What functions left for their first call share, names, parser records and scopes.
    program: CachedProgram,
}

/// What a cache begins with, read without its bodies ([`Engine::cache_comments`]).
///
/// The fields of [`Cached`] before its texts, in their order, so the encoding of one begins with
/// the encoding of the other.
///
/// [`Engine::cache_comments`]: crate::Engine::cache_comments
#[derive(wincode::SchemaRead)]
struct CachedHead {
    magic: u32,
    version: u32,
    shape: (u32, u32),
    source: (u64, u64),
    comments: (Option<String>, Option<String>),
}

/// A cache being written, its bodies, each id's body, and the functions not yet run.
#[derive(Default)]
struct Writing {
    bodies: Vec<CachedBody>,
    seen: rustc_hash::FxHashMap<u32, u32>,
    lazies: LazyWriter,
    /// Whether a function could not be written, one of another program than the rest.
    refused: bool,
    /// The table [`Cached::texts`] becomes, and where each text in it is.
    texts: Vec<Vec<u8>>,
    text_at: rustc_hash::FxHashMap<Vec<u8>, u32>,
}

impl Writing {
    /// Where `text` is in the table, put there the first time, the empty text at 0.
    fn text(&mut self, text: Vec<u8>) -> u32 {
        if self.texts.is_empty() {
            self.texts.push(Vec::new());
        }
        if text.is_empty() {
            return 0;
        }
        if let Some(&at) = self.text_at.get(&text) {
            return at;
        }
        // Past `u32::MAX` texts the place no longer fits, and the reader refuses the cache.
        let at = u32::try_from(self.texts.len()).unwrap_or(u32::MAX);
        self.text_at.insert(text.clone(), at);
        self.texts.push(text);
        at
    }
}

/// The most one sequence of a cache may claim, when reading one back.
///
/// A length is the one field a corrupt file can turn into an allocation, so it is bounded, above
/// what a real bundle needs.
const MOST_PER_SEQUENCE: usize = 256 * 1024 * 1024;

/// How a cache is written and read.
///
/// The same settings both ways, because a file written by one and read by the other would be a
/// silent mismatch rather than an error.
fn config() -> impl wincode::config::Config {
    // Written out rather than inferred, `Configuration` carries its settings as type parameters,
    // and `new()` on its own has nothing to pin them to.
    wincode::config::Configuration::<true>::default()
        .with_preallocation_size_limit::<MOST_PER_SEQUENCE>()
}

/// What this engine's instruction set looks like, for the guard.
fn shape() -> (u32, u32) {
    (
        std::mem::variant_count::<Instr>() as u32,
        size_of::<Instr>() as u32,
    )
}

/// How many bytes come before the encoded cache, the digest of the bytes that follow.
const SEALED: usize = 8;

/// The encoded cache behind the digest of its bytes, which a reader checks before it decodes.
///
/// A corrupt file is refused whole, before any of it reaches the compiler, which a function's
/// first call hands what the cache wrote down of it.
fn seal(encoded: &[u8]) -> Vec<u8> {
    let mut sealed = Vec::with_capacity(SEALED + encoded.len());
    sealed.extend_from_slice(&digest(encoded).to_le_bytes());
    sealed.extend_from_slice(encoded);
    sealed
}

/// The encoded cache `cache` holds, where its digest says its bytes are the ones written.
fn unseal(cache: &[u8]) -> Option<&[u8]> {
    let (head, encoded) = cache.split_at_checked(SEALED)?;
    let written = u64::from_le_bytes(head.try_into().ok()?);
    (written == digest(encoded)).then_some(encoded)
}

/// The encoded cache `cache` holds, its digest unread, for a cache its host vouches for.
fn unsealed(cache: &[u8]) -> Option<&[u8]> {
    cache.split_at_checked(SEALED).map(|(_, encoded)| encoded)
}

/// A hash of the source, for the guard.
///
/// Not cryptographic, only to tell an accidentally wrong file. Eight bytes a step, as `FxHash`.
fn digest(source: &[u8]) -> u64 {
    const K: u64 = 0x517c_c1b7_2722_0a95;
    let mix = |hash: u64, word: u64| (hash.rotate_left(5) ^ word).wrapping_mul(K);
    let (words, rest) = source.as_chunks::<8>();
    let mut hash = mix(0xcbf2_9ce4_8422_2325, source.len() as u64);
    for &word in words {
        hash = mix(hash, u64::from_le_bytes(word));
    }
    for &byte in rest {
        hash = mix(hash, u64::from(byte));
    }
    hash
}

/// The code cache.
impl crate::Engine {
    /// Compiles a script, writes the result down, and hands back both.
    ///
    /// Not a module, whose meaning depends on its graph. The bytes suit any engine of the same
    /// build, as the guard checks. The [`CodeId`] saves the caller compiling twice after a miss.
    ///
    /// # Errors
    /// A `SyntaxError` for source that does not parse.
    pub fn compile_to_cache(&mut self, source: &[u8]) -> JsResult<(CodeId, Vec<u8>)> {
        let code = self.compile_only(source)?;
        match self.write_cache(code, source) {
            Ok(bytes) => Ok((code, bytes)),
            // Never silently, a cache that came back empty is a cache every later run misses, which
            // turns the saving into a second compilation and looks like nothing at all.
            Err(error) => self.throw_type(&format!("this program cannot be written down: {error}")),
        }
    }

    /// A script's code cache, written after it ran.
    ///
    /// Loading it ([`Engine::load_cache`], [`Engine::eval_cached`]) reads no text. `script` is what
    /// [`Engine::compile_script`] answered, `source` its text. `None` for a module or other text.
    ///
    /// # Panics
    /// If `script` is not a body of this engine's.
    ///
    /// [`Engine::load_cache`]: crate::Engine::load_cache
    /// [`Engine::eval_cached`]: crate::Engine::eval_cached
    /// [`Engine::compile_script`]: crate::Engine::compile_script
    #[track_caller]
    pub fn code_cache(&mut self, script: CodeId, source: &[u8]) -> Option<Vec<u8>> {
        self.door_code(script);
        let top = self.codes.get(script);
        if !top.flags.contains(CodeFlags::SCRIPT) {
            return None;
        }
        let text = top.source;
        // The text the script was compiled from, its bytes, where the engine keeps it as bytes, and
        // the string's otherwise.
        let same = match self.sources.bytes(text) {
            Some(bytes) => *bytes == *source,
            None => self.strings.to_wtf8(text) == source,
        };
        if !same {
            return None;
        }
        self.write_cache(script, source).ok()
    }

    /// Writes a script down from its body, whatever compiled it.
    pub(crate) fn write_cache(&mut self, code: CodeId, source: &[u8]) -> Result<Vec<u8>, String> {
        // What a compile under a debugger or while counting coverage made carries its marks and
        // counters, which would slow every later run that read it.
        if self.debugging() || self.coverage.is_some() {
            return Err(String::from(
                "a program compiled under a debugger or while coverage is counted",
            ));
        }
        let clock = rockjumper_syntax::stats::start();
        let mut writing = Writing::default();
        self.write_body(code, &mut writing);
        // The empty text is at 0 even where no body names a text.
        writing.text(Vec::new());
        let Writing {
            bodies,
            lazies,
            refused,
            texts,
            ..
        } = writing;
        let program = lazies.finish(&self.interner);
        let top = self.codes.get(code).source;
        let said = (
            self.sources.source_url(top),
            self.sources.source_mapping_url(top),
        );
        let mut comment = |said: Option<StringId>| {
            said.map(|said| String::from_utf8_lossy(&self.strings.to_wtf8(said)).into_owned())
        };
        let comments = (comment(said.0), comment(said.1));
        let cached = Cached {
            magic: MAGIC,
            version: VERSION,
            shape: shape(),
            source: (source.len() as u64, digest(source)),
            comments,
            texts,
            bodies,
            program,
        };
        let written = if refused {
            Err(String::from("a function of it is another program's"))
        } else {
            wincode::config::serialize(&cached, config())
                .map(|encoded| seal(&encoded))
                .map_err(|error| error.to_string())
        };
        rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::CACHE_WRITE, clock);
        written
    }

    /// Runs a script, using `cache` instead of compiling if it matches.
    ///
    /// Answers whether the cache was used, and what the program did. A cache that does not match is
    /// not an error, the source is compiled, which is what would have happened anyway.
    ///
    /// # Errors
    /// A `SyntaxError` for source that does not parse, and otherwise whatever the program throws.
    pub fn eval_cached(&mut self, source: &[u8], cache: &[u8]) -> (bool, JsResult) {
        match self.load_cache(source, cache) {
            Some(code) => (true, self.run_script(code)),
            None => (false, self.eval_bytes(source)),
        }
    }

    /// Turns a cache back into a body, or `None` where it does not match.
    ///
    /// Refused for another source or engine, or bytecode this engine's compiler could not have
    /// written. A host may check a cache this way before running, as a build step does.
    #[must_use]
    pub fn load_cache(&mut self, source: &[u8], cache: &[u8]) -> Option<CodeId> {
        self.read_cache(source, cache, None).ok()
    }

    /// [`Engine::load_cache`] of a cache the host made itself and vouches for.
    ///
    /// For what a host builds in, as its own modules compiled when it was built. Nothing is
    /// hashed and no body is verified, here or where a function of it is compiled at its first
    /// call, and the program is as one compiled from its text, so the bindings its compiler fixed
    /// are fixed. `None` for a cache of another format or instruction set, or one that does not
    /// decode.
    ///
    /// # Safety
    /// `cache` is what [`Engine::code_cache`] or [`Engine::compile_to_cache`] answered for
    /// `source`, byte for byte, from an engine built of the same source as this one with the same
    /// features. It need not be the same binary, so a build script may write what the program it
    /// builds reads. Compiled code runs what the cache says unchecked, so any other bytes are
    /// undefined behavior.
    ///
    /// [`Engine::load_cache`]: crate::Engine::load_cache
    /// [`Engine::code_cache`]: crate::Engine::code_cache
    /// [`Engine::compile_to_cache`]: crate::Engine::compile_to_cache
    #[must_use]
    pub unsafe fn load_cache_trusted(
        &mut self,
        source: &'static [u8],
        cache: &[u8],
    ) -> Option<CodeId> {
        self.read_cache(source, cache, Some(source)).ok()
    }

    /// [`Engine::load_cache`](crate::Engine::load_cache), saying why a cache was not taken.
    ///
    /// # Errors
    /// Why, a header or a source that does not match, a body that cannot be built, or the rule of
    /// [`verify`] the program broke.
    pub(crate) fn read_cache(
        &mut self,
        source: &[u8],
        cache: &[u8],
        trusted: Option<&'static [u8]>,
    ) -> Result<CodeId, verify::Refusal> {
        let mut clock = rockjumper_syntax::stats::start();
        let read = self.read_cache_inner(source, cache, trusted, &mut clock);
        // Still running where the cache was refused before its bodies were checked.
        rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::CACHE_READ, clock);
        read
    }

    /// [`Engine::read_cache`], its clock started, stopped, and taken, once the bodies are built.
    ///
    /// [`Engine::read_cache`]: crate::Engine::read_cache
    fn read_cache_inner(
        &mut self,
        source: &[u8],
        cache: &[u8],
        vouched: Option<&'static [u8]>,
        clock: &mut Option<std::time::Instant>,
    ) -> Result<CodeId, verify::Refusal> {
        // A vouched cache's source is the host's own, kept where it is rather than copied.
        let trusted = vouched.is_some();
        let missed = |why| verify::Refusal {
            body: 0,
            at: None,
            why,
        };
        // A debugger needs the statement marks only a compile under one writes, and counted
        // coverage the counters only a compile while counting does, which a cache written without
        // them lacks, so a program is compiled from its text then, as the compilation cache is.
        if !trusted && (self.debugging() || self.coverage.is_some()) {
            return Err(missed(
                "a cache is not read under a debugger or while coverage is counted",
            ));
        }
        // A vouched cache is not hashed, neither its own bytes nor its source's.
        let encoded = if trusted {
            unsealed(cache)
        } else {
            unseal(cache)
        }
        .ok_or_else(|| missed("a cache whose bytes are not the ones written"))?;
        #[expect(
            clippy::map_err_ignore,
            reason = "a refusal names its reason in a static string, and any decoding failure is this one"
        )]
        let cached: Cached =
            wincode::config::deserialize(encoded, config()).map_err(|_| missed("not a cache"))?;
        if cached.magic != MAGIC || cached.version != VERSION || cached.shape != shape() {
            return Err(missed("a cache written by another engine"));
        }
        if cached.source.0 != source.len() as u64 || (!trusted && cached.source.1 != digest(source))
        {
            return Err(missed("a cache of another source"));
        }
        if cached.bodies.is_empty() {
            return Err(missed("a cache with no bodies"));
        }
        self.name_this_source();
        // Bodies this engine did not compile, whose writes by name it was never told. A vouched
        // cache's bodies tell theirs as they are built, as a compile does.
        if !trusted {
            self.watches
                .with(crate::heap::watch::Watches::lexicals_unknown);
        }
        let held = vouched.map_or(crate::source::Held::Nothing, crate::source::Held::Static);
        let (text, bytes) = self.keep_source(source, held);
        let guard = self.root(Value::string(text.raw()));
        // Its frames named and its map told as when it was compiled.
        if let Some(url) = &cached.comments.0 {
            let url = self.string(url);
            self.sources.set_source_url(text, url);
        }
        if let Some(url) = &cached.comments.1 {
            let url = self.string(url);
            self.sources.set_source_mapping_url(text, url);
        }
        let loaded = self.read_program(&cached, source, text, bytes, trusted, clock);
        self.unroot(guard);
        loaded
    }

    /// What the magic comments of the script a cache holds said, where the cache fits `source`
    /// and this engine, `None` where [`Engine::load_cache`] would refuse it for its bytes, its
    /// writer or its source.
    ///
    /// Its bodies are not read, so it costs a hash of the cache and of the source, as V8 checks
    /// a code cache before it is used. A cache that fits may still be refused as it is read, a
    /// body this engine's compiler could not have written, and the source is then compiled.
    ///
    /// [`Engine::load_cache`]: crate::Engine::load_cache
    #[must_use]
    pub fn cache_comments(&self, source: &[u8], cache: &[u8]) -> Option<crate::ScriptComments> {
        let encoded = unseal(cache)?;
        let head: CachedHead = wincode::config::deserialize(encoded, config()).ok()?;
        let fits = head.magic == MAGIC
            && head.version == VERSION
            && head.shape == shape()
            && head.source == (source.len() as u64, digest(source));
        fits.then_some(crate::ScriptComments {
            source_url: head.comments.0,
            source_mapping_url: head.comments.1,
        })
    }

    /// Every body of a cache that has matched, built and then checked.
    ///
    /// The bodies of a refused cache stay in the arena until the collector finds that nothing names
    /// them, which it will at once, since nothing ever ran them.
    fn read_program(
        &mut self,
        cached: &Cached,
        source: &[u8],
        text: StringId,
        bytes: Option<crate::source::SourceBytes>,
        trusted: bool,
        clock: &mut Option<std::time::Instant>,
    ) -> Result<CodeId, verify::Refusal> {
        let too_long = verify::Refusal {
            body: 0,
            at: None,
            why: "a source too long for a cache",
        };
        #[expect(
            clippy::map_err_ignore,
            reason = "an integer that does not fit carries nothing beyond what the message says"
        )]
        let source_bytes = u32::try_from(source.len()).map_err(|_| too_long)?;
        // What the functions left for their first call share, checked whole before any is read,
        // their program as `compile_program` makes it.
        let checks = CacheChecks {
            source_bytes,
            chains: std::cell::RefCell::default(),
        };
        let Some(lazies) = LazyReader::new(
            &mut self.interner,
            &cached.program,
            text,
            bytes,
            checks,
            trusted,
        ) else {
            return Err(verify::Refusal {
                body: 0,
                at: None,
                why: "a program's records no parse of this source made",
            });
        };
        // Each text of the table interned once, which the bodies name by place.
        let Some(mut texts) = self.read_texts(&cached.texts) else {
            return Err(verify::Refusal {
                body: 0,
                at: None,
                why: "a table of texts whose first is not the empty one",
            });
        };
        // Every body is allocated before any of them is filled in, because a constant in one names
        // another by index.
        let blank = self.string("");
        let ids: Vec<CodeId> = cached
            .bodies
            .iter()
            .map(|_| self.alloc_code(Code::new(blank, text)))
            .collect();
        for (at, (body, &id)) in cached.bodies.iter().zip(&ids).enumerate() {
            let Some(built) = self.read_body(body, &ids, text, &lazies, &mut texts) else {
                return Err(verify::Refusal {
                    body: at,
                    at: None,
                    why: "a constant no compiler writes",
                });
            };
            // What a compile tells of the body it made (`Engine::alloc_code`), told here, so a
            // script's `let` that nothing writes stays a constant to compiled code.
            if trusted {
                self.note_stores_by_name(&built);
            }
            // Replaced whole rather than patched, a `Code` is behind an `Rc` and never changes
            // after it is compiled, so the way to fill one in is to put a finished one there.
            *self.codes.get_mut(id) = std::rc::Rc::new(built);
            self.jit.codes_swapped = true;
        }
        let bodies: Vec<&Code> = ids.iter().map(|&id| &**self.codes.get(id)).collect();
        let program = verify::Program {
            bodies: &bodies,
            ids: &ids,
            source_bytes,
        };
        rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::CACHE_READ, clock.take());
        // A vouched cache's bodies are this compiler's own and run as they are.
        if trusted {
            return Ok(ids[0]);
        }
        let checking = rockjumper_syntax::stats::start();
        let verified = verify::verify(&program);
        rockjumper_syntax::stats::stop(&rockjumper_syntax::stats::CACHE_VERIFY, checking);
        let chains = verified?;
        // What each function left for its first call, or compiled at it, will be checked against
        // when it is compiled, the chain the check found for it.
        if let Some(checks) = lazies.program().checks.as_deref() {
            for (body, chain) in bodies.iter().zip(chains) {
                let lazy = body
                    .lazy
                    .as_deref()
                    .or_else(|| body.relazy().map(|relazy| &*relazy.from));
                if let Some(lazy) = lazy {
                    checks.file(lazy.again.span, chain);
                }
            }
        }
        Ok(ids[0])
    }

    /// Parses and compiles without running, for a cache that is being made.
    ///
    /// # Errors
    /// A `SyntaxError` for source that does not parse.
    fn compile_only(&mut self, source: &[u8]) -> JsResult<CodeId> {
        self.arm_stack_floor();
        self.name_this_source();
        let parsed = rockjumper_syntax::parse_script(source, &mut self.interner);
        if !parsed.errors.is_empty() {
            return Err(self.parse_failure(&parsed.errors, source, crate::source::Held::Nothing));
        }
        match crate::compile::compile_script_whole(self, parsed.ast, source) {
            Ok(code) => Ok(code),
            Err(error) => Err(self.compile_failure(&error)),
        }
    }
}

// Writing a body down

impl crate::Engine {
    /// Writes one body and, through its constants, every body under it.
    ///
    /// Depth first, with the root first in the list, a constant names a nested body by its index
    /// here, and `seen` is what makes a body that two closures share one entry rather than two.
    fn write_body(&mut self, code: CodeId, writing: &mut Writing) -> u32 {
        if let Some(&already) = writing.seen.get(&code.raw()) {
            return already;
        }
        // The index is taken before the body is written, because a body can reach itself.
        let at = writing.bodies.len() as u32;
        writing.seen.insert(code.raw(), at);
        writing.bodies.push(CachedBody {
            instrs: Vec::new(),
            spans: Vec::new(),
            constants: Vec::new(),
            handlers: Vec::new(),
            switches: Vec::new(),
            scopes: Vec::new(),
            name: 0,
            inferred: 0,
            strict_sites: Vec::new(),
            flags: 0,
            locals: 0,
            max_stack: 0,
            arity: 0,
            param_count: 0,
            params_end: 0,
            hoist_end: 0,
            entry: 0,
            module_scope: 0,
            mapped_params: Vec::new(),
            span: (0, 0),
            expected_properties: 0,
            fixed_reads: Vec::new(),
            settled_reads: Vec::new(),
            origin: CachedOrigin::None,
        });
        let body = std::rc::Rc::clone(self.codes.get(code));
        let constants: Vec<CachedConstant> = body
            .constants
            .iter()
            .map(|constant| self.write_constant(constant, writing))
            .collect();
        // A stub that has not run or was flushed is written as what compiling it needs, a body as
        // where its text is and what recompiling needs.
        let deferred = |writing: &mut Writing, interner, lazy, stub_flags: CodeFlags| {
            if let Some(lazy) = writing.lazies.lazy(interner, lazy) {
                CachedOrigin::Deferred {
                    lazy,
                    stub_flags: stub_flags.bits(),
                }
            } else {
                writing.refused = true;
                CachedOrigin::None
            }
        };
        let origin = match (&body.lazy, body.origin.as_deref()) {
            (Some(lazy), _) => deferred(writing, &self.interner, lazy, body.flags),
            (None, None) => CachedOrigin::None,
            (None, Some(Origin::Read(again))) => {
                CachedOrigin::Read(writing.lazies.again(&self.interner, again))
            }
            (None, Some(Origin::Deferred(relazy))) => {
                deferred(writing, &self.interner, &relazy.from, relazy.stub_flags)
            }
        };
        let scopes: Vec<CachedScope> = body
            .scope_names
            .iter()
            .map(|shape| self.write_scope(shape, writing))
            .collect();
        let name = writing.text(self.strings.to_wtf8(body.name));
        let inferred = writing.text(self.text_of(body.inferred));
        writing.bodies[at as usize] = CachedBody {
            instrs: body.instrs.clone(),
            spans: body.spans.iter().collect(),
            constants,
            handlers: body.handlers.clone(),
            switches: body.switches.clone(),
            scopes,
            name,
            inferred,
            flags: body.flags.bits(),
            locals: body.locals,
            max_stack: body.max_stack,
            arity: body.arity,
            param_count: body.param_count,
            params_end: body.params_end,
            hoist_end: body.hoist_end,
            entry: body.entry,
            module_scope: body.module_scope,
            mapped_params: body.mapped_params.clone(),
            strict_sites: body.strict_sites.clone(),
            span: body.span,
            expected_properties: body.expected_properties,
            fixed_reads: body.fixed_reads.to_vec(),
            settled_reads: body.settled_reads.to_vec(),
            origin,
        };
        at
    }

    /// One constant, with its handles turned into text.
    fn write_constant(&mut self, constant: &Constant, writing: &mut Writing) -> CachedConstant {
        match constant {
            Constant::Number(number) => CachedConstant::Number(number.to_bits()),
            Constant::String(text) => {
                CachedConstant::String(writing.text(self.strings.to_wtf8(*text)))
            }
            Constant::BigInt(number) => {
                CachedConstant::BigInt(self.bigints.get(*number).to_string_radix(10))
            }
            Constant::Array(array) => CachedConstant::Array {
                values: array
                    .values
                    .iter()
                    .map(|&value| self.write_value(value, writing))
                    .collect(),
                capacity: array.capacity,
            },
            Constant::Object { keys } => CachedConstant::Object {
                keys: keys
                    .iter()
                    .map(|&key| writing.text(self.strings.to_wtf8(key)))
                    .collect(),
            },
            Constant::RegExp { pattern, flags, .. } => CachedConstant::RegExp {
                pattern: writing.text(self.strings.to_wtf8(*pattern)),
                flags: writing.text(self.strings.to_wtf8(*flags)),
            },
            Constant::Function(nested) => {
                CachedConstant::Function(self.write_body(*nested, writing))
            }
            Constant::Symbol(number) => CachedConstant::Symbol(*number),
            Constant::TemplateStrings(parts) => CachedConstant::Template {
                raw: parts
                    .raw
                    .iter()
                    .map(|&part| writing.text(self.strings.to_wtf8(part)))
                    .collect(),
                cooked: parts
                    .cooked
                    .iter()
                    .map(|&part| {
                        (!part.is_none()).then(|| writing.text(self.strings.to_wtf8(part)))
                    })
                    .collect(),
            },
        }
    }

    /// One value out of an array literal.
    fn write_value(&mut self, value: Value, writing: &mut Writing) -> CachedValue {
        if value.is_empty() {
            return CachedValue::Hole;
        }
        if value.is_undefined() {
            return CachedValue::Undefined;
        }
        if value.is_null() {
            return CachedValue::Null;
        }
        if value.is_bool() {
            return CachedValue::Bool(value.as_bool());
        }
        if value.is_string() {
            let id = StringId::from_raw(value.as_handle());
            return CachedValue::String(writing.text(self.strings.to_wtf8(id)));
        }
        // Everything else an array literal can hold is a number, and its *bits* rather than its
        // value, `-0` and `0` are the same number and not the same element.
        CachedValue::Number(value.as_number().to_bits())
    }

    /// One scope description.
    fn write_scope(&mut self, shape: &ScopeShape, writing: &mut Writing) -> CachedScope {
        let info = std::rc::Rc::clone(&shape.info);
        CachedScope {
            names: info
                .names
                .iter()
                .map(|&name| writing.text(self.text_of(name)))
                .collect(),
            lexical: info
                .lexical
                .iter()
                .map(|&name| writing.text(self.text_of(name)))
                .collect(),
            immutable: info
                .immutable
                .iter()
                .map(|&(name, quiet)| (writing.text(self.text_of(name)), quiet))
                .collect(),
            variable_environment: shape.variable_environment,
            kind: scope_kind_word(info.kind),
            function: writing.text(self.text_of(info.function)),
        }
    }

    /// A string's bytes, or none at all for the absent one.
    fn text_of(&mut self, name: StringId) -> Vec<u8> {
        if name.is_none() {
            Vec::new()
        } else {
            self.strings.to_wtf8(name)
        }
    }
}

impl crate::Engine {
    /// Builds one body from its cached form, or `None` for an impossible constant.
    fn read_body(
        &mut self,
        body: &CachedBody,
        ids: &[CodeId],
        source: StringId,
        lazies: &LazyReader,
        texts: &mut Texts,
    ) -> Option<Code> {
        let name = texts.get(body.name)?;
        let mut built = Code::new(name, source);
        if body.inferred != 0 {
            built.inferred = texts.get(body.inferred)?;
        }
        let flags = CodeFlags::from_bits(body.flags);
        // A stub, its header, and what compiling it needs. The rest of its record is the verifier's
        // to find empty.
        if flags.contains(CodeFlags::LAZY) {
            let CachedOrigin::Deferred { lazy, .. } = &body.origin else {
                return None;
            };
            built.flags = flags;
            built.arity = body.arity;
            built.param_count = body.param_count;
            built.span = body.span;
            built.lazy = Some(lazies.lazy(lazy)?);
            return Some(built);
        }
        built.origin = match &body.origin {
            CachedOrigin::None => None,
            CachedOrigin::Read(again) => Some(Box::new(Origin::Read(lazies.again(again)?))),
            CachedOrigin::Deferred { lazy, stub_flags } => {
                Some(Box::new(Origin::Deferred(Relazy {
                    from: lazies.lazy(lazy)?,
                    stub_flags: CodeFlags::from_bits(*stub_flags),
                    children: Box::default(),
                    flushed_as: None,
                    debugging: false,
                })))
            }
        };
        built.instrs.clone_from(&body.instrs);
        built.spans = crate::bytecode::Spans::Wide(body.spans.clone());
        built.spans.narrow();
        built.handlers.clone_from(&body.handlers);
        built.switches.clone_from(&body.switches);
        built.constants = body
            .constants
            .iter()
            .map(|constant| self.read_constant(constant, ids, texts))
            .collect::<Option<_>>()?;
        built.scope_names = body
            .scopes
            .iter()
            .map(|scope| self.read_scope(scope, texts))
            .collect::<Option<_>>()?;
        built.flags = CodeFlags::from_bits(body.flags);
        built.locals = body.locals;
        built.max_stack = body.max_stack;
        built.arity = body.arity;
        built.param_count = body.param_count;
        built.params_end = body.params_end;
        built.hoist_end = body.hoist_end;
        built.entry = body.entry;
        built.module_scope = body.module_scope;
        built.mapped_params.clone_from(&body.mapped_params);
        built.strict_sites.clone_from(&body.strict_sites);
        built.span = body.span;
        built.expected_properties = body.expected_properties;
        // Compiled code calls what such a read holds unasked, so only a vouched cache names any.
        if lazies.trusted() {
            built.fixed_reads = body.fixed_reads.clone().into_boxed_slice();
            built.settled_reads = body.settled_reads.clone().into_boxed_slice();
        }
        if built.flags.contains(CodeFlags::GENERATOR) || built.flags.contains(CodeFlags::ASYNC) {
            built.suspend_stack = verify::suspend_stack(&built);
        }
        // No lines, made once the body runs (`Code::feed`), since a loaded body has seen no
        // objects, and one call-feedback slot a call, as the compiler sizes them.
        built.fit_call_sites();
        built.tierable.set(self.tiering());
        Some(built)
    }

    /// One constant, its text interned again as the compiler interns pool strings.
    ///
    /// So a name is the one string a scope and the realm's tables hold it by.
    fn read_constant(
        &mut self,
        constant: &CachedConstant,
        ids: &[CodeId],
        texts: &Texts,
    ) -> Option<Constant> {
        Some(match constant {
            CachedConstant::Number(bits) => Constant::Number(f64::from_bits(*bits)),
            CachedConstant::String(at) => Constant::String(texts.get(*at)?),
            CachedConstant::BigInt(text) => {
                let number = crate::heap::bigint::BigInt::parse(text, 10)?;
                Constant::BigInt(self.bigints.alloc(&number))
            }
            // The kind worked out again from the values read, which is what it is of.
            CachedConstant::Array { values, capacity } => {
                let values: Box<[Value]> =
                    values.iter().map(|value| read_value(value, texts)).collect::<Option<_>>()?;
                let kind = crate::heap::object::kind::of_all(&values);
                Constant::Array(Box::new(crate::bytecode::ArrayConstant::new(values, *capacity, kind)))
            }
            // A literal's layout is its names in written order, one slot each, and an array index
            // key is an element, which the compiler never puts there.
            CachedConstant::Object { keys } => Constant::Object {
                keys: keys
                    .iter()
                    .map(|&key| {
                        let name = texts.get(key)?;
                        matches!(self.key_from_string(name), PropertyKey::Name(named) if named == name).then_some(name)
                    })
                    .collect::<Option<_>>()?,
            },
            CachedConstant::RegExp { pattern, flags } => Constant::regexp(texts.get(*pattern)?, texts.get(*flags)?),
            CachedConstant::Function(at) => Constant::Function(*ids.get(*at as usize)?),
            CachedConstant::Symbol(number) => Constant::Symbol(*number),
            CachedConstant::Template { raw, cooked } => Constant::TemplateStrings(Box::new(crate::bytecode::TemplateConstant {
                raw: raw.iter().map(|&part| texts.get(part)).collect::<Option<_>>()?,
                cooked: cooked
                    .iter()
                    .map(|part| part.map_or(Some(StringId::NONE), |at| texts.get(at)))
                    .collect::<Option<_>>()?,
            })),
            // A cache written by a newer engine, which the guard should already have refused.
            CachedConstant::Unknown => return None,
        })
    }

    /// One scope description, its names as the table's.
    fn read_scope(&mut self, scope: &CachedScope, texts: &mut Texts) -> Option<ScopeShape> {
        let names = scope
            .names
            .iter()
            .map(|&name| self.name_or_none(texts, name))
            .collect::<Option<_>>()?;
        let lexical = scope
            .lexical
            .iter()
            .map(|&name| self.name_or_none(texts, name))
            .collect::<Option<_>>()?;
        let immutable = scope
            .immutable
            .iter()
            .map(|&(name, quiet)| Some((self.name_or_none(texts, name)?, quiet)))
            .collect::<Option<_>>()?;
        let function = self.name_or_none(texts, scope.function)?;
        Some(ScopeShape {
            info: std::rc::Rc::new(ScopeInfo::of_parts(
                names,
                lexical,
                immutable,
                scope_kind_of(scope.kind),
                function,
            )),
            variable_environment: scope.variable_environment,
        })
    }

    /// A scope's name at `at` in the table, or the absent one for a slot nothing claimed.
    ///
    /// As the compiler names a scope's slots, marked through the body (`trace_scope_names`), its
    /// atom's string, worked out once for each text.
    fn name_or_none(&mut self, texts: &mut Texts, at: u32) -> Option<StringId> {
        if at == 0 {
            return Some(StringId::NONE);
        }
        let held = *texts.scoped.get(at as usize)?;
        if !held.is_none() {
            return Some(held);
        }
        let name = texts.get(at)?;
        let atom = self.interner.intern_ref(self.strings.flatten(name));
        let made = self.atom_string(atom);
        texts.scoped[at as usize] = made;
        Some(made)
    }

    /// A cache's table of texts, each interned once, or `None` where its first is not empty.
    fn read_texts(&mut self, texts: &[Vec<u8>]) -> Option<Texts> {
        if texts.first().is_none_or(|first| !first.is_empty()) {
            return None;
        }
        let ids: Vec<StringId> = texts.iter().map(|text| self.name_from_wtf8(text)).collect();
        let scoped = vec![StringId::NONE; ids.len()];
        Some(Texts { ids, scoped })
    }
}

/// A cache's texts interned ([`Cached::texts`]), and each as a scope's slot names it.
struct Texts {
    ids: Vec<StringId>,
    /// Each text's atom's string, none yet where no scope asked for it.
    scoped: Vec<StringId>,
}

impl Texts {
    /// The text at `at`, `None` past the table's end.
    fn get(&self, at: u32) -> Option<StringId> {
        self.ids.get(at as usize).copied()
    }
}

/// One value of an array literal, a string by its place in the table.
fn read_value(value: &CachedValue, texts: &Texts) -> Option<Value> {
    Some(match value {
        CachedValue::Hole => Value::EMPTY,
        CachedValue::Undefined => Value::UNDEFINED,
        CachedValue::Null => Value::NULL,
        CachedValue::Bool(flag) => Value::bool(*flag),
        CachedValue::Number(bits) => Value::number(f64::from_bits(*bits)),
        CachedValue::String(at) => Value::string(texts.get(*at)?.raw()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Compiles a program to a cache, lets `spoil` change its bodies and writes it back.
    ///
    /// The source still matches, so the header lets it through and the verifier must answer.
    fn tampered(source: &[u8], spoil: impl FnOnce(&mut Vec<CachedBody>)) -> Vec<u8> {
        let (_, bytes) = crate::Engine::new()
            .compile_to_cache(source)
            .expect("it compiles");
        let mut cached: Cached =
            wincode::config::deserialize(unseal(&bytes).expect("sealed"), config())
                .expect("it reads back");
        spoil(&mut cached.bodies);
        seal(&wincode::config::serialize(&cached, config()).expect("it writes back"))
    }

    /// The first index into `body.instrs` where `find` holds, for a test to patch.
    fn at(body: &CachedBody, find: impl Fn(Instr) -> bool) -> usize {
        body.instrs
            .iter()
            .position(|&instr| find(instr))
            .expect("the program has such an instruction")
    }

    #[test]
    fn a_good_cache_runs() {
        let source = b"function add(a, b) { return a + b; } globalThis.out = add(2, 3); out";
        let (_, cache) = crate::Engine::new()
            .compile_to_cache(source)
            .expect("it compiles");
        let mut engine = crate::Engine::new();
        let (used, result) = engine.eval_cached(source, &cache);
        assert!(used, "the verifier took the engine's own cache");
        assert_eq!(result.expect("it runs"), Value::int(5));
    }

    #[test]
    fn each_text_is_written_once_and_a_place_past_the_table_is_refused() {
        // `value` names a parameter, a scope slot and a property in each of six functions.
        let source = b"function a(value) { return { value }.value; }
            function b(value) { return { value }.value; } function c(value) { return value; }
            function d(value) { return value; } function e(value) { return value + 'value'; }
            function f(value) { return [value, 'value']; } a(1) + b(2) + c(3) + d(4) + e(5) + f(6)";
        let (_, bytes) = crate::Engine::new()
            .compile_to_cache(source)
            .expect("it compiles");
        let mut cached: Cached =
            wincode::config::deserialize(unseal(&bytes).expect("sealed"), config())
                .expect("it reads back");
        assert!(cached.texts[0].is_empty(), "the empty text comes first");
        let named = cached
            .texts
            .iter()
            .filter(|text| text.as_slice() == b"value")
            .count();
        assert_eq!(named, 1, "one entry for every use");
        let mut engine = crate::Engine::new();
        let script = engine.load_cache(source, &bytes).expect("it is taken");
        engine.run_script(script).expect("it runs");

        let past = u32::try_from(cached.texts.len()).expect("a small table");
        let mut spoiled = cached.clone();
        spoiled.bodies[1].name = past;
        let refused = crate::Engine::new()
            .read_cache(
                source,
                &seal(&wincode::config::serialize(&spoiled, config()).expect("written")),
                None,
            )
            .map_err(|refusal| refusal.why);
        assert_eq!(refused.err(), Some("a constant no compiler writes"));

        cached.texts[0] = b"value".to_vec();
        let refused = crate::Engine::new()
            .read_cache(
                source,
                &seal(&wincode::config::serialize(&cached, config()).expect("written")),
                None,
            )
            .map_err(|refusal| refusal.why);
        assert_eq!(
            refused.err(),
            Some("a table of texts whose first is not the empty one")
        );
    }

    #[test]
    fn a_private_name_read_past_the_scopes_it_has_is_refused() {
        // `this.#p` reads the class's private name out of a scope by depth and slot, which a cache
        // could point past the chain the body has, or past the slots of the scope it reaches.
        let source =
            b"class C { #p = 1; get p() { return this.#p; } } globalThis.out = new C().p; out";
        let reading = |body: &CachedBody| {
            body.instrs
                .iter()
                .position(|instr| matches!(instr, Instr::GetThisPrivate { .. }))
        };
        for (depth, index) in [(40, 0), (0, 200), (1, 9000)] {
            let cache = tampered(source, |bodies| {
                let body = bodies
                    .iter_mut()
                    .find(|body| reading(body).is_some())
                    .expect("the getter reads the name");
                let at = reading(body).expect("there");
                let Instr::GetThisPrivate { site, .. } = body.instrs[at] else {
                    unreachable!("found above")
                };
                body.instrs[at] = Instr::GetThisPrivate { depth, index, site };
            });
            assert!(
                crate::Engine::new()
                    .read_cache(source, &cache, None)
                    .is_err(),
                "depth {depth} and slot {index} taken"
            );
        }
    }

    /// Spoiled caches of [`BROAD`], or of another source, tried one after another, what the
    /// verifier takes run.
    #[derive(Default)]
    struct Sweep {
        /// The source the caches are of, [`BROAD`] where none is named.
        source: Option<&'static [u8]>,
        /// Whether each body taken is also compiled at its first call, whose builder reads every
        /// operand against the body's tables.
        compiled: bool,
        tried: u32,
        accepted: u32,
        broke: Vec<String>,
        slow: Vec<String>,
    }

    std::thread_local! {
        /// Whether a panic on this thread is one a sweep notes for itself ([`quietly`]).
        static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Runs `run` with the panics of this thread kept out of the output, and the panics of every
    /// other thread, the tests running beside it among them, shown as before.
    ///
    /// The hook is one for the process, set once, so that sweeps on two threads never take each
    /// other's for the one to put back.
    fn quietly<R>(run: impl FnOnce() -> R) -> R {
        static HOOK: std::sync::Once = std::sync::Once::new();
        HOOK.call_once(|| {
            let shown = std::panic::take_hook();
            std::panic::set_hook(Box::new(move |info| {
                if !QUIET.with(std::cell::Cell::get) {
                    shown(info);
                }
            }));
        });
        QUIET.with(|quiet| quiet.set(true));
        let answer = run();
        QUIET.with(|quiet| quiet.set(false));
        answer
    }

    impl Sweep {
        /// Reads `spoiled`, and where the verifier takes it runs it under a budget and a watch,
        /// noting a panic, which a debug build's checks of the stack and the tables turn an access
        /// past them into, or a run past a second, which is no fault but is named.
        fn try_one(&mut self, spoiled: &Cached, named: impl FnOnce() -> String) {
            self.tried += 1;
            let cache = seal(&wincode::config::serialize(spoiled, config()).expect("it writes"));
            let source = self.source.unwrap_or(BROAD);
            if crate::Engine::new()
                .read_cache(source, &cache, None)
                .is_err()
            {
                return;
            }
            self.accepted += 1;
            let named = named();
            // Where a crash would leave the variant that made it.
            if let Some(path) = std::env::var_os("ROCKJUMPER_TEST_SWEEP_LOG") {
                drop(std::fs::write(path, &named));
            }
            let mut engine = crate::Engine::new();
            if self.compiled {
                engine.stress_jit(1);
            }
            engine.set_step_budget(2_000_000);
            // A run a native loop keeps past the budget is stopped as a host stops one.
            let interrupt = engine.interrupt();
            let finished = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
            let watching = {
                let finished = std::sync::Arc::clone(&finished);
                std::thread::spawn(move || {
                    let until = std::time::Instant::now() + std::time::Duration::from_secs(1);
                    while std::time::Instant::now() < until {
                        if finished.load(std::sync::atomic::Ordering::Acquire) {
                            return false;
                        }
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    interrupt.terminate();
                    true
                })
            };
            let ran = quietly(|| {
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    // Any value or a throw, it is only asked to return.
                    let (used, _answer) = engine.eval_cached(source, &cache);
                    assert!(used, "the cache the verifier took is the one that ran");
                    engine.run_jobs();
                }))
            });
            finished.store(true, std::sync::atomic::Ordering::Release);
            if watching.join().unwrap_or(false) {
                self.slow.push(named.clone());
            }
            if ran.is_err() {
                self.broke.push(named);
            }
        }

        fn finish(self, least: u32) {
            assert!(self.tried > least, "{} variants", self.tried);
            assert!(
                self.broke.is_empty(),
                "{} of {} taken, these broke:\n{}",
                self.accepted,
                self.tried,
                self.broke.join("\n")
            );
            eprintln!(
                "{} of {} taken, {} stopped by the watch:\n{}",
                self.accepted,
                self.tried,
                self.slow.len(),
                self.slow.join("\n")
            );
        }
    }

    /// [`BROAD`]'s cache, read back.
    fn broad() -> Cached {
        cached_of(BROAD)
    }

    /// The cache of `source`, read back.
    fn cached_of(source: &[u8]) -> Cached {
        let (_, bytes) = crate::Engine::new()
            .compile_to_cache(source)
            .expect("it compiles");
        wincode::config::deserialize(unseal(&bytes).expect("sealed"), config())
            .expect("it reads back")
    }

    /// The instructions every spoiled body of `cached` is made of, each operand byte set to the
    /// least and the most, the instruction kept.
    fn sweep_instructions(cached: &Cached, sweep: &mut Sweep) {
        for (index, body) in cached.bodies.iter().enumerate() {
            for (at, &instr) in body.instrs.iter().enumerate() {
                let encoded = wincode::config::serialize(&instr, config()).expect("it writes");
                let read = |bytes: &[u8]| -> Option<Instr> {
                    wincode::config::deserialize(bytes, config()).ok()
                };
                for (_, variant) in each_byte_set(&encoded, 0, 1, read) {
                    if variant == instr
                        || std::mem::discriminant(&variant) != std::mem::discriminant(&instr)
                    {
                        continue;
                    }
                    let mut spoiled = cached.clone();
                    spoiled.bodies[index].instrs[at] = variant;
                    sweep.try_one(&spoiled, || {
                        format!("body {index} at {at}: {instr:?} as {variant:?}")
                    });
                }
            }
        }
    }

    /// `encoded` with every `every`th byte from `from` on set to the least and the most, what
    /// `read` makes of each that changed.
    fn each_byte_set<T>(
        encoded: &[u8],
        from: usize,
        every: usize,
        read: impl Fn(&[u8]) -> Option<T>,
    ) -> Vec<(usize, T)> {
        let mut made = Vec::new();
        for place in (from..encoded.len()).step_by(every) {
            for byte in [0_u8, 0xff] {
                if encoded[place] == byte {
                    continue;
                }
                let mut changed = encoded.to_vec();
                changed[place] = byte;
                if let Some(variant) = read(&changed) {
                    made.push((place, variant));
                }
            }
        }
        made
    }

    #[test]
    fn an_argument_read_past_the_parameters_written_is_refused() {
        // Compiled code reads an argument by its place in the frame, which the interpreter's check
        // of the count passed does not bound.
        let source: &[u8] = b"function f(a, { b } = {}) { return a + b; } f(1)";
        let cached = cached_of(source);
        let (body, at) = cached
            .bodies
            .iter()
            .enumerate()
            .find_map(|(body, code)| {
                code.instrs
                    .iter()
                    .position(|instr| matches!(instr, Instr::GetArg(_)))
                    .map(|at| (body, at))
            })
            .expect("a pattern parameter is read by its place");
        let refused = |spoiled: &Cached| {
            let cache = seal(&wincode::config::serialize(spoiled, config()).expect("it writes"));
            crate::Engine::new()
                .read_cache(source, &cache, None)
                .is_err()
        };
        assert!(!refused(&cached), "the cache as written is taken");
        let mut past = cached.clone();
        let params = past.bodies[body].param_count;
        past.bodies[body].instrs[at] = Instr::GetArg(params);
        assert!(refused(&past), "an argument past the parameters");
        let mut many = cached;
        many.bodies[body].param_count = source.len() as u32 + 1;
        assert!(refused(&many), "more parameters than the source writes");
    }

    #[test]
    fn an_instruction_with_an_operand_past_its_bounds_is_refused_or_runs_as_well_formed_code() {
        // Every byte of every instruction's encoding set to the least and the most, the tag kept.
        let cached = broad();
        let mut sweep = Sweep::default();
        sweep_instructions(&cached, &mut sweep);
        sweep.finish(1000);
    }

    #[test]
    fn the_instructions_broad_never_makes_are_refused_or_run_as_well_formed_code_past_bounds() {
        // The same, over a sloppy script of names, `with`, `eval`, the local arithmetic the
        // compiler fuses, comparisons and branches, `using`, classes and spreads.
        let cached = cached_of(BROADER);
        let mut sweep = Sweep {
            source: Some(BROADER),
            compiled: true,
            ..Sweep::default()
        };
        sweep_instructions(&cached, &mut sweep);
        sweep.finish(1000);
    }

    #[test]
    fn the_instructions_broad_and_broader_never_make_are_refused_or_run_as_well_formed_code() {
        // The same again, over the rest of what a script compiles to.
        let cached = cached_of(BROADEST);
        let mut sweep = Sweep {
            source: Some(BROADEST),
            compiled: true,
            ..Sweep::default()
        };
        sweep_instructions(&cached, &mut sweep);
        sweep.finish(1000);
    }

    #[test]
    fn a_super_call_a_cache_hands_no_function_throws_or_runs_without_its_fields() {
        // `super()` asks the running constructor for its parent and then for its fields, read from
        // the frame or from a captured variable in an arrow, and a cache may point either read at
        // any other.
        let sources: [&[u8]; 2] = [
            b"class P {} class Q extends P { x = 1; constructor() { let n = 5, p = P; \
              const s = () => { n; p; super(); }; s(); } } new Q().x === undefined ? 7 : 8",
            b"class P {} class Q extends P { x = 1; constructor() { let n = 5, p = P; \
              const keep = () => n + p; n; p; super(); keep(); } } new Q().x === undefined ? 7 : 8",
        ];
        for source in sources {
            let cached = cached_of(source);
            let (body, at) = cached
                .bodies
                .iter()
                .enumerate()
                .find_map(|(index, body)| {
                    body.instrs
                        .iter()
                        .position(|&instr| instr == Instr::GetSuperConstructor)
                        .map(|at| (index, at))
                })
                .expect("a body asks for the parent");
            let read: Vec<u32> = cached.bodies[body].instrs[..at]
                .iter()
                .filter_map(|&instr| match instr {
                    Instr::GetVar { depth: 0, index } => Some(index),
                    _ => None,
                })
                .collect();
            let [number, parent, ..] = read[..] else {
                panic!("`n` and `p` read first, {read:?}")
            };
            let run = |spoiled: &Cached, compiled: bool| {
                let cache =
                    seal(&wincode::config::serialize(spoiled, config()).expect("it writes"));
                assert!(
                    crate::Engine::new()
                        .read_cache(source, &cache, None)
                        .is_ok(),
                    "the verifier takes it"
                );
                let mut engine = crate::Engine::new();
                if compiled {
                    engine.stress_jit(1);
                }
                let (used, answer) = engine.eval_cached(source, &cache);
                assert!(used);
                answer.ok()
            };
            // The parent asked of a number, which has none to construct with.
            let mut asked = cached;
            asked.bodies[body].instrs[at - 1] = Instr::GetVar {
                depth: 0,
                index: number,
            };
            // A parent that constructs, and the fields asked of the number under it.
            let mut fields = asked.clone();
            fields.bodies[body].instrs[at] = Instr::GetVar {
                depth: 0,
                index: parent,
            };
            for compiled in [false, true] {
                assert_eq!(
                    run(&asked, compiled),
                    None,
                    "no parent, compiled {compiled}"
                );
                assert_eq!(
                    run(&fields, compiled),
                    Some(Value::int(7)),
                    "no fields, compiled {compiled}"
                );
            }
        }
    }

    #[test]
    fn a_field_of_a_body_or_of_the_program_past_its_bounds_is_refused_or_runs_as_well_formed_code()
    {
        // Every fourth byte of each body past its instructions, its tables, sizes, places and texts,
        // and of the program's names, records and scopes, set to the least and the most.
        let cached = broad();
        let mut sweep = Sweep::default();
        for (index, body) in cached.bodies.iter().enumerate() {
            let encoded = wincode::config::serialize(body, config()).expect("it writes");
            let past = wincode::config::serialize(&body.instrs, config())
                .expect("it writes")
                .len();
            let read = |bytes: &[u8]| -> Option<CachedBody> {
                wincode::config::deserialize(bytes, config()).ok()
            };
            for (place, variant) in each_byte_set(&encoded, past, 4, read) {
                let mut spoiled = cached.clone();
                spoiled.bodies[index] = variant;
                sweep.try_one(&spoiled, || format!("body {index} byte {place}"));
            }
        }
        let encoded = wincode::config::serialize(&cached.program, config()).expect("it writes");
        let read = |bytes: &[u8]| -> Option<CachedProgram> {
            wincode::config::deserialize(bytes, config()).ok()
        };
        for (place, variant) in each_byte_set(&encoded, 0, 4, read) {
            let mut spoiled = cached.clone();
            spoiled.program = variant;
            sweep.try_one(&spoiled, || format!("program byte {place}"));
        }
        sweep.finish(1000);
    }

    #[test]
    fn a_stub_or_the_program_of_a_cache_written_before_its_run_is_refused_or_compiles_where_called()
    {
        // A cache written before the run holds its inner functions as stubs, each compiled from its
        // text where the run first calls it. Every byte of each stub past its instructions and of
        // the program set to the least and the most.
        let cached: Cached =
            wincode::config::deserialize(unseal(&before_a_run(BROAD)).expect("sealed"), config())
                .expect("it reads back");
        let stubs: Vec<usize> = cached
            .bodies
            .iter()
            .enumerate()
            .filter(|(_, body)| matches!(body.origin, CachedOrigin::Deferred { .. }))
            .map(|(index, _)| index)
            .collect();
        assert!(stubs.len() > 10, "{} stubs", stubs.len());
        let mut sweep = Sweep::default();
        for index in stubs {
            let body = &cached.bodies[index];
            let encoded = wincode::config::serialize(body, config()).expect("it writes");
            let past = wincode::config::serialize(&body.instrs, config())
                .expect("it writes")
                .len();
            let read = |bytes: &[u8]| -> Option<CachedBody> {
                wincode::config::deserialize(bytes, config()).ok()
            };
            for (place, variant) in each_byte_set(&encoded, past, 1, read) {
                let mut spoiled = cached.clone();
                spoiled.bodies[index] = variant;
                sweep.try_one(&spoiled, || format!("stub {index} byte {place}"));
            }
        }
        let encoded = wincode::config::serialize(&cached.program, config()).expect("it writes");
        let read = |bytes: &[u8]| -> Option<CachedProgram> {
            wincode::config::deserialize(bytes, config()).ok()
        };
        for (place, variant) in each_byte_set(&encoded, 0, 1, read) {
            let mut spoiled = cached.clone();
            spoiled.program = variant;
            sweep.try_one(&spoiled, || format!("program byte {place}"));
        }
        sweep.finish(1000);
    }

    #[test]
    fn corrupted_caches_are_refused_and_the_program_recompiles() {
        // A reason, and the change to the bodies that earns it.
        type Case = (&'static str, Box<dyn Fn(&mut Vec<CachedBody>)>);
        // `add` is the second body. The root is the script. Each case names a body, spoils it, and
        // the reason the verifier gives.
        let source = b"function add(a, b) { return a + b; } globalThis.out = add(2, 3); out";
        let cases: Vec<Case> = vec![
            // A frame slot past the body's slots.
            (
                "a frame slot is past the body's slots",
                Box::new(|bodies: &mut Vec<CachedBody>| {
                    let body = &mut bodies[1];
                    let slot = body.locals + 5;
                    body.instrs.insert(0, Instr::GetLocal(slot));
                    body.spans.insert(0, 0);
                }),
            ),
            // A jump past the end of the stream.
            (
                "a branch lands outside the body",
                Box::new(|bodies: &mut Vec<CachedBody>| {
                    let n = bodies[1].instrs.len() as u32;
                    bodies[1].instrs.insert(0, Instr::Jump(n + 20));
                    bodies[1].spans.insert(0, 0);
                }),
            ),
            // A constant index past the pool.
            (
                "a constant is past the pool",
                Box::new(|bodies: &mut Vec<CachedBody>| {
                    let n = bodies[1].constants.len() as u32;
                    bodies[1].instrs.insert(0, Instr::PushConst(n + 3));
                    bodies[1].spans.insert(0, 0);
                }),
            ),
            // The instruction stream cut short of a terminator, so control runs off the end.
            (
                "control falls off the end of the body",
                Box::new(|bodies: &mut Vec<CachedBody>| {
                    let cut = at(&bodies[1], |instr| {
                        matches!(
                            instr,
                            Instr::Return | Instr::ReturnLocal(_) | Instr::ReturnUndefined
                        )
                    });
                    bodies[1].instrs.truncate(cut);
                    bodies[1].spans.truncate(cut);
                }),
            ),
            // The operand stack made to overflow what the frame reserves.
            (
                "the stack grows past what the body reserves",
                Box::new(|bodies: &mut Vec<CachedBody>| {
                    let body = &mut bodies[1];
                    for _ in 0..=body.max_stack {
                        body.instrs.insert(0, Instr::PushInt(1));
                        body.spans.insert(0, 0);
                    }
                }),
            ),
            // A handler that lands outside the stream.
            (
                "a handler lands inside the body",
                Box::new(|bodies: &mut Vec<CachedBody>| {
                    let n = bodies[1].instrs.len() as u32;
                    bodies[1].handlers.push(Handler {
                        start: 0,
                        end: 1,
                        catch: n + 9,
                        priority: 0,
                        stack_depth: 0,
                        scope_depth: 0,
                    });
                }),
            ),
            // A nested-body index the program does not have.
            (
                "a closure names a body of this program other than the script",
                Box::new(|bodies: &mut Vec<CachedBody>| {
                    bodies[0].constants.push(CachedConstant::Function(0));
                    let index = bodies[0].constants.len() as u32 - 1;
                    bodies[0].instrs.insert(0, Instr::Closure(index));
                    bodies[0].spans.insert(0, 0);
                }),
            ),
        ];
        for (why, spoil) in cases {
            let cache = tampered(source, spoil);
            let refused = crate::Engine::new()
                .read_cache(source, &cache, None)
                .map_err(|refusal| refusal.why);
            assert_eq!(refused, Err(why), "the reason the cache was refused");
            // And the program still runs, by recompiling from source.
            let (used, result) = crate::Engine::new().eval_cached(source, &cache);
            assert!(!used, "a refused cache is a miss");
            assert_eq!(
                result.expect("it recompiled"),
                Value::int(5),
                "and ran as itself"
            );
        }
    }

    /// A program of most of what the compiler emits, every body compiled ahead of its call.
    const BROAD: &[u8] = br"
        'use strict';
        class Base { #p = 1; static s = 2; constructor(x) { this.x = x; } get p() { return this.#p; } set p(v) { this.#p = v; } static make() { return new this(3); } m(...r) { return r.length + this.x; } }
        class Derived extends Base { constructor() { super(4); this.y = new.target === Derived; } m(a = 1, { b = 2 } = {}) { return super.m(a, b) + a + b; } }
        function* gen(n) { for (let i = 0; i < n; i++) { const got = yield i; if (got) return got; } yield* [7, 8]; }
        async function later(x) { const v = await Promise.resolve(x); try { await Promise.reject(v); } catch (e) { return e + 1; } finally { x = 0; } }
        function shapes(o) { const { a, b: [c, ...d] = [], ...rest } = o ?? {}; return [a, c, d.length, Object.keys(rest).length, o?.e?.f ?? 'n']; }
        function flow(n) { let t = 0; outer: for (let i = 0; i < n; i++) { switch (i % 4) { case 0: t += 1; break; case 1: continue outer; case 2: t += 2; default: t += 3; } for (const k in { q: 1, r: 2 }) t += k.length; for (const v of [1, 2]) { if (v > 1) break outer; t += v; } } return t; }
        function ops(a, b) { return [a ** b, a % b, a << 2, a >>> 1, ~a, !b, typeof a, a instanceof Object, 'x' in { x: 1 }, void 0, (a, b), 10n * 3n, a ?? b, a || b, a && b, -a, +b, delete ({ z: 1 }).z]; }
        function text(s) { const re = /(\w)(\d+)/g; return [`${s}-${s.length}`, s.replace(re, '$2$1'), String.raw`a
b`, s.split(''), [...s].map((c) => c.charCodeAt(0))]; }
        function closures() { let n = 0; const inc = () => ++n; const fs = [1, 2, 3].map((x) => () => x + n); inc(); return fs.map((f) => f()); }
        function args() { return arguments.length + Array.prototype.slice.call(arguments).join(); }
        const tag = (strs, ...vals) => strs.raw.join('|') + vals.join();
        let total = 0;
        for (let round = 0; round < 2; round++) {
            const d = new Derived();
            total += d.m(2, { b: 3 }) + d.p + Base.make().x + Base.s;
            d.p = 5;
            const it = gen(3); for (const v of it) total += v;
            total += shapes({ a: 1, b: [2, 3, 4], q: 5, e: { f: 6 } }).length + shapes(null).length;
            total += flow(9) + ops(3, 2).length + text('a1b22').length + closures().length;
            total += args(1, 2, 3).length + tag`x${1}y${2}z`.length;
            try { null.x; } catch ({ message }) { total += message.length > 0 ? 1 : 0; }
            later(round).then((v) => { total += v; });
        }
        total
    ";

    /// A sloppy script making the instructions [`BROAD`] does not.
    const BROADER: &[u8] = br"
        var g1 = 1;
        globalThis.gv = 0;
        function names() { var r = []; with ({ w: 1 }) { r.push(w, typeof missing, typeof g1); } r.push(typeof undeclaredName); try { undeclaredRef; } catch (e) { r.push(e.name); } eval('var ev = 3'); r.push(ev); delete gv2; gv = gv + 1; gv++; r.push(gv, g1); return r; }
        function locals(a, b, c) { let x = a + b, y = a - b, z = a * b, w = a / (b || 1); x += y; y -= z; z *= x; x = y + z; y = x - z; z = y * x; const p = { v: 1 }; x = p.v + a; y = p.v - a; z = p.v * a; x = a + b * c; y = a - b * c; const arr = [1, 2, 3]; x = arr[a]; arr[b] = x; const o = { q: 1 }; o.q += a; o.q -= b; o.q *= c; x = 5 + a; y = a - 5; z = a * 5; for (let i = 0; i < 3; i++) { x = x + i; } let k = a; k++; k--; x = k++; w = x / y; return [x, y, z, w, p, o, arr]; }
        function cmp(a, b) { return [a < b, a <= b, a > b, a >= b, a == b, a != b, a !== b, a == null, a != null, a & b, a | b, a ^ b, a >> 1, a - b, a / b, void a, --a]; }
        function jumps(a, b) { let t = 0; if (a <= b) t++; if (a > b) t++; if (a >= b) t++; if (!(a < b)) t++; if (!(a <= b)) t++; if (!(a >= b)) t++; if (!(a > b)) t++; if (a !== b) t++; if (a) t++; while (t > 100) t--; switch (a) { case 1: t++; case 2: t += 2; break; case 'x': t = 0; break; default: t += 3; } return t; }
        function tries() { let r = 0; try { r = 1; } finally { r += 1; } try { throw 1; } catch { r += 2; } finally { r += 3; } return r; }
        function disposal() { let log = ''; { using a = { [Symbol.dispose]() { log += 'a'; } }; using b = { [Symbol.dispose]() { log += 'b'; } }; } try { using c = { [Symbol.dispose]() { log += 'c'; throw 1; } }; } catch (e) { log += e; } return log; }
        async function asyncDisposal() { await using d = { async [Symbol.asyncDispose]() {} }; for await (const v of [1, 2]) { if (v > 1) break; } }
        class K extends Object { static #c = 1; #f = 2; field = 3; ['comp' + 1] = 4; static { K.s = K.#c; } constructor(...a) { super(...a); } get g() { return this.#f; } set g(v) { this.#f = v; } has(o) { return #f in o; } m() { return super.toString; } static [Symbol.for('x')]() {} get ['cg']() { return 1; } set ['cs'](v) {} }
        function objs(o) { return { ...o, __proto__: null, get a() { return 1; }, set a(v) {}, ['k' + 1]: 2, get ['c' + 1]() { return 3; }, set ['c' + 1](v) {} }; }
        function spreads(f, ...a) { f(...a); new Array(...a); f.apply(this, arguments); Reflect.apply(f, null, arguments); return [...a]; }
        function* deleg() { yield* [1, 2]; const x = yield 3; return x; }
        function evalSpread() { return eval(...['1 + 1']); }
        function protoSet() { const o = {}; o.__proto__ = null; return o; }
        function elems(o, k) { o[k] = 1; delete o[k]; o[k] = 2; return o[k]; }
        function sup() { return { __proto__: { m() { return 1; } }, m() { return super.m() + super['m'](); }, n() { super.x = 1; super['y'] = 2; return super['m']; } }; }
        function args2() { arguments = [1]; return arguments.length; }
        function thisArrow() { return (() => this)(); }
        debugger;
        var total2 = 0;
        for (let round = 0; round < 2; round++) {
            total2 += names().length + locals(1, 2, 3).length + cmp(3, 4).length + jumps(1, 2) + tries() + disposal().length;
            asyncDisposal();
            const k = new K(); k.g = 5; total2 += k.g + (k.has(k) ? 1 : 0);
            total2 += Object.keys(objs({ z: 1 })).length + spreads(Math.max, 1, 2).length;
            for (const v of deleg()) total2 += v;
            total2 += evalSpread() + (protoSet() === null ? 0 : 1) + elems({}, 'q') + sup().m() + args2() + (thisArrow() ? 1 : 0);
            sup().n();
        }
        total2
    ";

    /// A script making the instructions neither [`BROAD`] nor [`BROADER`] does, the local
    /// arithmetic fused with a property, a slot or a store, checked reads, `arguments` behind a
    /// `with`, a strict write to a name not there, and a class named after its target.
    const BROADEST: &[u8] = br"
        var gx = 1;
        function take() { return arguments.length; }
        function fused(a, b, c) { let o = { p: 2 }; let arr = [1, 2]; let i = 0; let r = []; r.push((a + 1) + o.p, (a + 1) - o.p, (a + 1) * o.p, a * o.p, a + b.p, b - c.p, take(3, a), take(4, o.p), 1.5 + a, a + 1.5, a - 1.5, a + b * c, a - b * c, a - b, !0, !1, a === 3, 3 === a, (0, a) - c.p); let y = (a + 1) + o.p; y = (a + 1) + o.p; y = (a + 1) - o.p; y = (a + 1) * o.p; y = arr[i]; y = o.p; o.p += a; o.p -= 1; y = o.p++; return [r, y, (arr[i] = 3), a - c.p]; }
        function tdz(a) { switch (a) { case 0: let z = 1; case 1: if (take(z === 3) || 3 === z) return take(4, z); z = 2; return z; } }
        function captures(a, cf) { let late = 1; function inner(v) { late = v; return cf(v); } return inner(a) + late; }
        function capturesChecked(a, cf) { function inner() { switch (a) { case 0: let w = 1; case 1: return cf(w); } } return inner(); }
        function strictSet() { 'use strict'; try { return (notDeclaredStrict = take()); } catch (e) { return e.name; } }
        function shadowed() { var ov = 1; function inner() { eval(''); for (ov of [1]) {} return ov; } return arguments.length + inner(); }
        function argsByName() { with ({}) { for (arguments of [[1]]) {} return arguments.length; } }
        function fwd(f) { return f.apply(this, arguments) + Reflect.apply(f, null, arguments); }
        function thisCall() { return this.toString(); }
        function steps() { gx++; gx--; }
        function cond(a, b) { let t = 0; let n = 2; do { n--; } while (n); t += take() - take(); if (a < b || b) t++; if (a < b) t++; while (!(a < b)) { break; } return t; }
        function sw(s) { switch (s) { case 'a': return 1; case 'b': return 2; case 'c': return 3; case 'd': return 4; case 'e': return 5; case 'f': return 6; default: return 0; } }
        function swn(n) { switch (n) { case 1: return 1; case 2: return 2; case 3: return 3; case 4: return 4; case 5: return 5; case 6: return 6; default: return 0; } }
        function skip() { const [, second] = [1, 2]; return second; }
        function supers() { return { __proto__: { m() { return 1; } }, k: 'm', n() { const k = this.k; super[k] = 3; return super[k] + (super[k]++); } }; }
        function globalRead() { return typeof notThereEither === 'undefined'; }
        const topThis = () => this;
        class P0 { constructor() { this.made = 1; } }
        class Q0 extends P0 { constructor() { const s = () => super(); s(); } }
        class Fields { static f = class { }; g = class { }; h = function () { }; }
        const Inferred = class { static n = this.name; }; var holder = {}; holder.k = class { static n = 1; };
        function importing() { return import('nowhere').catch(() => 0); }
        function badTarget() { try { take() = 1; } catch (e) { return e.name; } }
        var total3 = 0;
        for (let round = 0; round < 2; round++) {
            try { tdz(1); } catch (e) { total3 += 1; }
            total3 += fused(1, { p: 2 }, { p: 3 }).length + captures(2, take) + strictSet().length + shadowed() + argsByName();
            total3 += fwd(take, 1) + (steps(), gx) + cond(1, 2) + sw('c') + swn(4) + skip() + (topThis() === globalThis ? 1 : 0) + new Q0().made;
            total3 += Fields.f.name.length + new Fields().g.name.length + Inferred.n.length + badTarget().length + supers().n() + thisCall.call(1).length;
            total3 += globalRead() ? 1 : 0;
            try { capturesChecked(1, take); } catch (e) { total3 += 1; }
            importing();
        }
        total3
    ";

    /// A page's script, a library loaded whole, of which only a few functions run.
    const PAGE: &[u8] = b"
        function used(n) { let t = 0; for (let i = 0; i < n; i++) t += inner(i); return t; }
        function inner(i) { return i * 2 + 1; }
        function unused(a, b) { const f = (x) => x + a; return [f(b), `${a}:${b}`, (function () { return b; })()].join(); }
        function outer() { let secret = 7; function leaf() { return secret * 6; } return leaf; }
        class Point { constructor(x) { this.x = x; } twice() { return this.x * 2; } }
        function Pair(a, b) { this.a = a; this.b = b; this.sum = a + b; }
        function busy(f) { return f(0) + f(1) + f(2) + f(3) + f(4) + f(5) + f(6) + f(7) + f(8) + f(9) + f(10) + f(11) + f(12) + f(13) + f(14) + f(15) + f(16) + f(17) + f(18) + f(19) + f(20) + f(21) + f(22) + f(23); }
        globalThis.total = busy((x) => x);
        globalThis.first = used(10);
        globalThis.held = outer();
        globalThis.pair = new Pair(1, 2);
        first";

    /// The cache of `source` written after it ran.
    fn after_a_run(source: &[u8]) -> Vec<u8> {
        let mut engine = crate::Engine::new();
        let script = engine.compile_script(source).expect("it compiles");
        engine.run_script(script).expect("it runs");
        engine
            .code_cache(script, source)
            .expect("a cache of the script that ran")
    }

    /// The cache of `source` written before it ran, its inner functions stubs.
    fn before_a_run(source: &[u8]) -> Vec<u8> {
        let mut engine = crate::Engine::new();
        let script = engine.compile_script(source).expect("it compiles");
        engine
            .code_cache(script, source)
            .expect("a cache of the script before it ran")
    }

    /// What an expression comes to, as text.
    fn says(engine: &mut crate::Engine, source: &str) -> String {
        engine
            .eval_to_string(source)
            .expect("it runs")
            .trim()
            .trim_matches(['"', '\''])
            .to_string()
    }

    /// The body a constant of `outer` names by its function's name.
    fn nested(engine: &crate::Engine, outer: CodeId, name: &str) -> CodeId {
        let body = std::rc::Rc::clone(engine.codes.get(outer));
        body.constants
            .iter()
            .find_map(|constant| match constant {
                Constant::Function(inner)
                    if *engine.strings.to_wtf8_shared(engine.codes.get(*inner).name)
                        == *name.as_bytes() =>
                {
                    Some(*inner)
                }
                _ => None,
            })
            .unwrap_or_else(|| {
                let names: Vec<String> = body
                    .constants
                    .iter()
                    .filter_map(|constant| match constant {
                        Constant::Function(inner) => Some(
                            String::from_utf8_lossy(
                                &engine.strings.to_wtf8_shared(engine.codes.get(*inner).name),
                            )
                            .into_owned(),
                        ),
                        _ => None,
                    })
                    .collect();
                panic!("{name} is not made in that body, which makes {names:?}")
            })
    }

    /// What a body is, as text and by the names of the functions it makes.
    ///
    /// Names rather than ids, which are each engine's own.
    fn shape(engine: &crate::Engine, code: CodeId) -> String {
        let body = std::rc::Rc::clone(engine.codes.get(code));
        let constants: Vec<String> = body
            .constants
            .iter()
            .map(|constant| match constant {
                Constant::Function(inner) => format!(
                    "function {:?}",
                    engine.strings.to_wtf8_shared(engine.codes.get(*inner).name)
                ),
                other => crate::flush::constant(engine, other),
            })
            .collect();
        let scopes: Vec<Vec<Vec<u8>>> = body
            .scope_names
            .iter()
            .map(|shape| {
                shape
                    .info
                    .names
                    .iter()
                    .map(|&name| {
                        if name.is_none() {
                            Vec::new()
                        } else {
                            engine.strings.to_wtf8_shared(name).to_vec()
                        }
                    })
                    .collect()
            })
            .collect();
        format!(
            "{:?} {constants:?} {:?} {scopes:?} {:?} {} {} {:?} {:?} expects {} calls {}",
            body.instrs,
            body.handlers,
            body.switches,
            body.locals,
            body.max_stack,
            body.flags,
            body.spans,
            body.expected_properties,
            body.call_table()
        )
    }

    #[test]
    fn a_cache_written_after_a_run_holds_what_ran_and_the_rest_as_stubs() {
        let cache = after_a_run(PAGE);
        let mut engine = crate::Engine::new();
        let script = engine
            .load_cache(PAGE, &cache)
            .expect("the engine's own cache");
        for name in ["used", "inner", "outer"] {
            let body = engine.codes.get(nested(&engine, script, name));
            assert!(
                body.lazy.is_none() && !body.instrs.is_empty(),
                "{name} ran, and is compiled"
            );
            assert!(body.relazy().is_some(), "{name} can be flushed");
        }
        // The class's constructor and its method are the functions `constructor` and `twice`.
        for name in ["unused", "constructor", "twice"] {
            assert!(
                engine
                    .codes
                    .get(nested(&engine, script, name))
                    .lazy
                    .is_some(),
                "{name} did not run, and is a stub"
            );
        }
        let outer = nested(&engine, script, "outer");
        assert!(
            engine
                .codes
                .get(nested(&engine, outer, "leaf"))
                .lazy
                .is_some(),
            "the closure outer made is a stub"
        );
        assert_eq!(engine.run_script(script).expect("it runs"), Value::int(100));
        assert_eq!(says(&mut engine, "held()"), "42");
        assert_eq!(says(&mut engine, "unused(1, 2)"), "3,1:2,2");
        assert_eq!(says(&mut engine, "new Point(4).twice()"), "8");
    }

    #[test]
    fn a_cache_keeps_an_unrun_function_that_says_super() {
        // What a function left for its first call is written down with the parser's flags for it,
        // among them that it uses its home object. A reader that did not know that flag refused
        // the whole cache, so a program with one such method compiled from its text every run.
        const SOURCE: &[u8] = b"class Base { name() { return 'base'; } }
            class Kept extends Base {
                named() { return super.name() + ':kept'; }
                later() { return () => super.name() + ':later'; }
                static made() { return super.toString === Function.prototype.toString; }
            }
            var literal = { __proto__: { said() { return 'proto'; } },
                            said() { return super.said() + ':own'; } };
            globalThis.kept = new Kept(); 7";
        let cache = after_a_run(SOURCE);
        let mut engine = crate::Engine::new();
        let script = engine
            .read_cache(SOURCE, &cache, None)
            .map_err(|refusal| refusal.why)
            .expect("the engine's own cache");
        for name in ["named", "later", "made", "said"] {
            assert!(
                engine
                    .codes
                    .get(nested(&engine, script, name))
                    .lazy
                    .is_some(),
                "{name} did not run, and is a stub"
            );
        }
        assert_eq!(engine.run_script(script).expect("it runs"), Value::int(7));
        assert_eq!(says(&mut engine, "kept.named()"), "base:kept");
        assert_eq!(says(&mut engine, "kept.later()()"), "base:later");
        assert_eq!(says(&mut engine, "String(Kept.made())"), "true");
        assert_eq!(says(&mut engine, "literal.said()"), "proto:own");
    }

    /// A module as a host wraps one, with declarations nothing writes and one of them left unrun.
    const MODULE: &[u8] = b"var out = (function () {
            function helper(x) { return x + 1; }
            function twice(x) { return helper(helper(x)); }
            function later(x) { return twice(x) * 2; }
            var counter = 0;
            function bump() { counter += 1; return counter; }
            return { first: twice(1), later: later, bump: bump };
        })();
        out.first";

    const SETTLED: &[u8] = b"var out = (function (fn) {
            function wrapped(x) { return fn(x); }
            function later(x) { return fn(x) * 2; }
            return { first: wrapped(1), later: later };
        })(function plus(x) { return x + 1; });
        out.first";

    /// Where `wrapped` and `later` of [`SETTLED`] read the parameter nothing writes, once both ran.
    fn settled_reads_of(engine: &mut crate::Engine, script: CodeId) -> [usize; 2] {
        assert_eq!(says(engine, "String(out.later(1))"), "4");
        let module = nested(engine, script, "");
        ["wrapped", "later"].map(|name| {
            engine
                .codes
                .get(nested(engine, module, name))
                .settled_reads
                .len()
        })
    }

    #[test]
    fn a_vouched_cache_settles_what_its_text_would() {
        // Compiled code reads a settled parameter as the value it held, so a cache of unknown
        // origin settles nothing, and one vouched for settles what the text's compile settled.
        let mut from_text = crate::Engine::new();
        let script = from_text.compile_script(SETTLED).expect("it compiles");
        assert_eq!(
            from_text.run_script(script).expect("it runs"),
            Value::int(2)
        );
        let cache = from_text
            .code_cache(script, SETTLED)
            .expect("a cache of the script that ran");
        assert_eq!(settled_reads_of(&mut from_text, script), [1, 1]);
        let mut unvouched = crate::Engine::new();
        let script = unvouched
            .load_cache(SETTLED, &cache)
            .expect("the engine's own cache");
        assert_eq!(
            unvouched.run_script(script).expect("it runs"),
            Value::int(2)
        );
        assert_eq!(settled_reads_of(&mut unvouched, script), [0, 0]);
        let mut vouched = crate::Engine::new();
        // SAFETY: `cache` is what this build's `code_cache` answered for `SETTLED` above.
        let script =
            unsafe { vouched.load_cache_trusted(SETTLED, &cache) }.expect("the engine's own cache");
        assert_eq!(vouched.run_script(script).expect("it runs"), Value::int(2));
        assert_eq!(settled_reads_of(&mut vouched, script), [1, 1]);
    }

    /// Where `twice` and `later` of [`MODULE`] read a binding fixed to one closure, once both ran.
    fn fixed_reads_of(engine: &mut crate::Engine, script: CodeId) -> [usize; 2] {
        assert_eq!(says(engine, "String(out.later(1))"), "6");
        let module = nested(engine, script, "");
        ["twice", "later"].map(|name| {
            engine
                .codes
                .get(nested(engine, module, name))
                .fixed_reads
                .len()
        })
    }

    #[test]
    fn a_vouched_cache_fixes_what_its_text_would() {
        // Compiled from its text, `twice` reads `helper` twice and `later` reads `twice` once, each
        // a binding no code writes, which compiled code then calls without asking what it holds.
        let mut from_text = crate::Engine::new();
        let script = from_text.compile_script(MODULE).expect("it compiles");
        assert_eq!(
            from_text.run_script(script).expect("it runs"),
            Value::int(3)
        );
        let cache = from_text
            .code_cache(script, MODULE)
            .expect("a cache of the script that ran");
        assert_eq!(fixed_reads_of(&mut from_text, script), [2, 1]);

        // A cache of unknown origin fixes nothing, neither in the bodies it holds nor in one
        // compiled at its first call, since a forged one could name a binding that is written.
        let mut unvouched = crate::Engine::new();
        let script = unvouched
            .load_cache(MODULE, &cache)
            .expect("the engine's own cache");
        assert_eq!(
            unvouched.run_script(script).expect("it runs"),
            Value::int(3)
        );
        assert_eq!(fixed_reads_of(&mut unvouched, script), [0, 0]);

        // Vouched for, it is as the text, so `twice` from the cache and `later` compiled at its
        // first call fix what the text's compile fixed.
        let mut vouched = crate::Engine::new();
        // SAFETY: `cache` is what this build's `code_cache` answered for `MODULE` above.
        let script =
            unsafe { vouched.load_cache_trusted(MODULE, &cache) }.expect("the engine's own cache");
        assert!(
            vouched
                .codes
                .get(nested(&vouched, nested(&vouched, script, ""), "later"))
                .lazy
                .is_some(),
            "later did not run, and is a stub"
        );
        assert_eq!(vouched.run_script(script).expect("it runs"), Value::int(3));
        assert_eq!(fixed_reads_of(&mut vouched, script), [2, 1]);
        assert_eq!(says(&mut vouched, "[out.bump(), out.bump()].join()"), "1,2");
    }

    // A vouched cache's source is the host's own and lives as long as the program, so the engine
    // keeps it where it is, where every other source is copied, its bodies and its errors reading
    // the same text.
    #[test]
    fn a_vouched_cache_keeps_its_source_where_the_host_has_it() {
        let mut from_text = crate::Engine::new();
        let script = from_text.compile_script(MODULE).expect("it compiles");
        from_text.run_script(script).expect("it runs");
        let cache = from_text
            .code_cache(script, MODULE)
            .expect("a cache of the script that ran");
        let kept = |engine: &crate::Engine, script: CodeId| {
            let source = engine.codes.get(script).source;
            let bytes = engine.sources.bytes(source).expect("kept as bytes");
            (
                std::ptr::eq(bytes.as_ptr(), MODULE.as_ptr()),
                bytes.to_vec(),
            )
        };
        let mut vouched = crate::Engine::new();
        // SAFETY: `cache` is what this build's `code_cache` answered for `MODULE` above.
        let script =
            unsafe { vouched.load_cache_trusted(MODULE, &cache) }.expect("the engine's own cache");
        assert_eq!(kept(&vouched, script), (true, MODULE.to_vec()));
        assert_eq!(vouched.run_script(script).expect("it runs"), Value::int(3));

        let mut unvouched = crate::Engine::new();
        let script = unvouched
            .load_cache(MODULE, &cache)
            .expect("the engine's own cache");
        assert_eq!(kept(&unvouched, script), (false, MODULE.to_vec()));
    }

    #[test]
    fn a_vouched_cache_tells_the_names_its_bodies_write() {
        // Compiled code holds a script's `let` as a constant while no body writes its name. A
        // cache of unknown origin has every name count as written. A vouched one tells what its
        // bodies write as they are built, and a function of it compiled later tells its own.
        const SOURCE: &[u8] = b"function set() { written = 1; }
            function unrun() { later = 2; }
            set(); 5";
        let cache = after_a_run(SOURCE);
        let may_be_written = |engine: &crate::Engine, name: &str| {
            engine.strings.lookup_str(name).is_some_and(|name| {
                engine
                    .watches
                    .with(|watches| watches.lexical_may_be_written(name.raw()))
            })
        };

        let mut unvouched = crate::Engine::new();
        let script = unvouched
            .load_cache(SOURCE, &cache)
            .expect("the engine's own cache");
        assert_eq!(
            unvouched.run_script(script).expect("it runs"),
            Value::int(5)
        );
        assert!(may_be_written(&unvouched, "set"), "every name counts");

        let mut vouched = crate::Engine::new();
        // SAFETY: `cache` is what this build's `code_cache` answered for `SOURCE` above.
        let script =
            unsafe { vouched.load_cache_trusted(SOURCE, &cache) }.expect("the engine's own cache");
        assert!(
            may_be_written(&vouched, "written"),
            "a body of it writes it"
        );
        assert!(!may_be_written(&vouched, "set"), "nothing writes it");
        assert!(
            !may_be_written(&vouched, "later"),
            "its writer is a stub yet"
        );
        assert_eq!(vouched.run_script(script).expect("it runs"), Value::int(5));
        assert_eq!(says(&mut vouched, "unrun(); String(later)"), "2");
        assert!(may_be_written(&vouched, "later"), "compiled at its call");
    }

    #[test]
    fn a_name_the_engine_has_is_read_back_without_a_string_made() {
        // A cache names every body, scope slot and constant by its text. Most are names the
        // engine holds already, and each was made a string first and dropped for its twin.
        let mut engine = crate::Engine::new();
        let (known, empty) = (engine.name("prototype"), engine.name(""));
        let before = engine.allocations;
        assert_eq!(engine.name_from_wtf8(b"prototype"), known);
        assert_eq!(engine.name_from_wtf8(b""), empty);
        assert_eq!(engine.allocations, before, "looked for, not made");
        // One it does not have is made, and is then the one found.
        let fresh = engine.name_from_wtf8(b"a name no engine starts with 4711");
        assert!(engine.allocations > before);
        let again = engine.allocations;
        assert_eq!(
            engine.name_from_wtf8(b"a name no engine starts with 4711"),
            fresh
        );
        assert_eq!(engine.allocations, again);
        // Text that is not a name's length, and a lone surrogate, go the way they went.
        let long = [b'x'; 200];
        let first = engine.name_from_wtf8(&long);
        assert_eq!(engine.name_from_wtf8(&long), first);
        let lone = engine.name_from_wtf8(&[0xed, 0xa0, 0x80]);
        assert_eq!(engine.name_from_wtf8(&[0xed, 0xa0, 0x80]), lone);
    }

    #[test]
    fn a_vouched_cache_is_read_unhashed_and_still_refused_by_its_header() {
        let cache = after_a_run(MODULE);
        // Its own digest is not read, which an unvouched load refuses it by.
        let mut resealed = cache.clone();
        resealed[0] ^= 0xff;
        assert!(crate::Engine::new().load_cache(MODULE, &resealed).is_none());
        // SAFETY: the bytes after the digest are what this build's `code_cache` answered for
        // `MODULE`, and a vouched load reads no others.
        let taken = unsafe { crate::Engine::new().load_cache_trusted(MODULE, &resealed) };
        assert!(
            taken.is_some(),
            "the digest is not what a vouched load reads"
        );
        // Another format, and a source of another length, are refused before anything is built.
        let mut cached: Cached =
            wincode::config::deserialize(unseal(&cache).expect("sealed"), config())
                .expect("it reads back");
        cached.version += 1;
        let other = seal(&wincode::config::serialize(&cached, config()).expect("it writes back"));
        // SAFETY: refused by its header, so nothing of it is run.
        let refused = unsafe { crate::Engine::new().load_cache_trusted(MODULE, &other) };
        assert!(refused.is_none(), "a cache of another format");
        // Leaked, as a vouched source lives as long as the program.
        let longer: &'static [u8] = [MODULE, b" "].concat().leak();
        // SAFETY: refused by the source's length, so nothing of it is run.
        let refused = unsafe { crate::Engine::new().load_cache_trusted(longer, &cache) };
        assert!(refused.is_none(), "a cache of another source");
    }

    #[test]
    fn a_script_read_from_a_cache_declares_its_lexical_bindings_for_the_next() {
        let source = b"class Point { constructor(x) { this.x = x; } twice() { return this.x * 2; } } let lexical = 3; const fixed = 'k';";
        for cache in [
            after_a_run(source),
            crate::Engine::new()
                .compile_to_cache(source)
                .expect("it compiles")
                .1,
        ] {
            let mut engine = crate::Engine::new();
            let script = engine.load_cache(source, &cache).expect("loaded");
            engine.run_script(script).expect("it runs");
            assert_eq!(
                says(
                    &mut engine,
                    "[typeof Point, lexical, fixed, new Point(4).twice()].join()"
                ),
                "function,3,k,8"
            );
            let redeclared = engine
                .eval_to_string("let lexical = 4")
                .expect_err("a second script's `let` of the name");
            assert!(
                redeclared.rendered().contains("SyntaxError"),
                "the binding is the realm's, which a second script meets: {redeclared}"
            );
        }
    }

    #[test]
    fn a_body_read_from_a_cache_keeps_the_names_of_its_scopes() {
        let source = b"function maker() { let hidden = 5; return function () { return eval('hidden'); }; } 1";
        let mut writer = crate::Engine::new();
        let script = writer.compile_script(source).expect("it compiles");
        writer.run_script(script).expect("it runs");
        assert_eq!(says(&mut writer, "maker()()"), "5");
        // Not under `ROCKJUMPER_GC_STRESS`, whose collections at every call flush the body.
        if writer.stressing_gc() {
            return;
        }
        let cache = writer
            .code_cache(script, source)
            .expect("a cache with maker compiled");
        let mut engine = crate::Engine::new();
        let script = engine.load_cache(source, &cache).expect("loaded");
        assert!(
            engine
                .codes
                .get(nested(&engine, script, "maker"))
                .lazy
                .is_none(),
            "maker is a body in the cache"
        );
        engine.run_script(script).expect("it runs");
        engine.collect_major();
        for at in 0..4000 {
            let _ = engine.string(&format!("hidden{at}"));
        }
        assert_eq!(says(&mut engine, "maker()()"), "5");
    }

    #[test]
    fn a_cached_stub_compiles_under_a_debugger() {
        let source = b"function paused(x) { debugger; let y = x + 1; return () => y * 2; } function outer() { let secret = 7; return function leaf() { return secret * 6; }; } globalThis.held = outer(); 1";
        let cache = after_a_run(source);
        let mut engine = crate::Engine::new();
        let script = engine.load_cache(source, &cache).expect("loaded");
        engine.run_script(script).expect("it runs");
        let pauses = std::rc::Rc::new(std::cell::Cell::new(0));
        let seen = std::rc::Rc::clone(&pauses);
        engine.attach_debugger(Box::new(move |_, _| {
            seen.set(seen.get() + 1);
            crate::host::Resume::Continue
        }));
        assert_eq!(says(&mut engine, "paused(1)()"), "4");
        assert_eq!(pauses.get(), 1, "it stopped at its `debugger`");
        assert_eq!(says(&mut engine, "held()"), "42");
    }

    #[test]
    fn a_function_compiled_from_its_cached_stub_is_the_one_its_text_makes() {
        let cache = after_a_run(PAGE);
        let mut from_cache = crate::Engine::new();
        let script = from_cache.load_cache(PAGE, &cache).expect("loaded");
        from_cache.run_script(script).expect("it runs");
        let mut from_text = crate::Engine::new();
        from_text.eval_bytes(PAGE).expect("it runs");
        for call in ["unused(1, 2)", "held()", "new Point(4).twice()"] {
            assert_eq!(
                says(&mut from_cache, call),
                says(&mut from_text, call),
                "{call}"
            );
        }
        for name in ["unused", "held", "Point", "used", "Pair", "busy"] {
            let (cached, read) = (
                from_cache.eval(name).expect("it"),
                from_text.eval(name).expect("it"),
            );
            let (cached, read) = (
                from_cache.code_of_function(cached).expect("a function"),
                from_text.code_of_function(read).expect("a function"),
            );
            assert_eq!(
                shape(&from_cache, cached),
                shape(&from_text, read),
                "{name}"
            );
        }
    }

    #[test]
    fn engines_on_two_threads_load_one_cache() {
        let cache: std::sync::Arc<[u8]> = after_a_run(PAGE).into();
        let threads: Vec<_> = (0..2)
            .map(|_| {
                let cache = std::sync::Arc::clone(&cache);
                std::thread::spawn(move || {
                    let mut engine = crate::Engine::new();
                    let script = engine.load_cache(PAGE, &cache).expect("loaded");
                    engine.run_script(script).expect("it runs");
                    [
                        says(&mut engine, "first"),
                        says(&mut engine, "held()"),
                        says(&mut engine, "unused(1, 2)"),
                    ]
                })
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().expect("the thread"), ["100", "42", "3,1:2,2"]);
        }
    }

    #[test]
    fn a_cache_with_a_byte_changed_is_refused_before_it_is_decoded() {
        // A changed byte anywhere, a span of a function not yet run among them, which only its
        // first call would have read.
        let cache = after_a_run(PAGE);
        for at in [SEALED, cache.len() / 2, cache.len() - 1] {
            let mut spoiled = cache.clone();
            spoiled[at] ^= 1;
            let refused = crate::Engine::new()
                .read_cache(PAGE, &spoiled, None)
                .map_err(|refusal| refusal.why);
            assert_eq!(
                refused,
                Err("a cache whose bytes are not the ones written"),
                "byte {at} of {}",
                cache.len()
            );
        }
        let short = crate::Engine::new()
            .read_cache(PAGE, &cache[..cache.len() - 3], None)
            .map_err(|refusal| refusal.why);
        assert_eq!(short, Err("a cache whose bytes are not the ones written"));
        crate::Engine::new()
            .read_cache(PAGE, &cache, None)
            .expect("the cache as written");
    }

    #[test]
    fn a_forged_stub_is_refused_where_it_is_read_or_where_it_is_compiled() {
        let cache = after_a_run(PAGE);
        let cached: Cached =
            wincode::config::deserialize(unseal(&cache).expect("sealed"), config())
                .expect("it reads back");
        let write = |cached: &Cached| {
            seal(&wincode::config::serialize(cached, config()).expect("it writes back"))
        };
        let caught = |engine: &mut crate::Engine, call: &str| {
            says(
                engine,
                &format!("try {{ {call} }} catch (e) {{ e.constructor.name + ': ' + e.message }}"),
            )
        };

        let mut outside = cached.clone();
        assert!(
            outside.program.forge_captured(5, 3),
            "the closure keeps a captured binding"
        );
        let refused = crate::Engine::new()
            .read_cache(PAGE, &write(&outside), None)
            .map_err(|refusal| refusal.why);
        assert_eq!(
            refused,
            Err("a program's records no parse of this source made")
        );

        // A stub whose flags say more than a header decides, that it is a script.
        let mut scripted = cached.clone();
        let unused = scripted
            .bodies
            .iter()
            .position(|body| scripted.texts[body.name as usize] == b"unused")
            .expect("unused is in it");
        scripted.bodies[unused].flags |= CodeFlags::SCRIPT.bits();
        let refused = crate::Engine::new()
            .read_cache(PAGE, &write(&scripted), None)
            .map_err(|refusal| refusal.why);
        assert_eq!(refused, Err("a stub's flags are the ones a header decides"));

        let mut lying = cached.clone();
        assert!(lying.program.forge_captured(900, 1000));
        let mut engine = crate::Engine::new();
        let script = engine
            .load_cache(PAGE, &write(&lying))
            .expect("the reader cannot tell");
        assert_eq!(engine.run_script(script).expect("it runs"), Value::int(100));
        let thrown = caught(&mut engine, "held()");
        assert!(
            thrown.starts_with("TypeError: the code cache this function was read from"),
            "{thrown}"
        );
        assert!(thrown.contains("outside the chain of scopes"), "{thrown}");

        let mut arrow = cached;
        let mut engine = crate::Engine::new();
        let unused = arrow
            .bodies
            .iter()
            .position(|body| arrow.texts[body.name as usize] == b"unused")
            .expect("unused is in it");
        arrow.bodies[unused].flags |= CodeFlags::ARROW.bits();
        let script = engine
            .load_cache(PAGE, &write(&arrow))
            .expect("a header the reader takes");
        engine.run_script(script).expect("it runs");
        let thrown = caught(&mut engine, "unused(1, 2)");
        assert!(
            thrown.contains("its stub's header is not its body's"),
            "{thrown}"
        );
        assert_eq!(says(&mut engine, "held()"), "42", "and the rest of it runs");
    }

    #[test]
    fn a_cache_and_flushed_bytecode() {
        let mut engine = crate::Engine::new();
        let script = engine.compile_script(PAGE).expect("it compiles");
        engine.run_script(script).expect("it runs");
        assert!(engine.flush_bytecode() > 0, "what ran is flushed");
        let cache = engine
            .code_cache(script, PAGE)
            .expect("a cache of a flushed script");
        let mut loaded = crate::Engine::new();
        let script = loaded.load_cache(PAGE, &cache).expect("loaded");
        assert_eq!(loaded.run_script(script).expect("it runs"), Value::int(100));
        assert_eq!(says(&mut loaded, "held()"), "42");

        let mut loaded = crate::Engine::new();
        let script = loaded.load_cache(PAGE, &after_a_run(PAGE)).expect("loaded");
        loaded.run_script(script).expect("it runs");
        let before = loaded.code_memory();
        assert!(
            loaded.flush_bytecode() > 0,
            "a body read from a cache is flushed"
        );
        assert_eq!(says(&mut loaded, "used(3)"), "9");
        assert!(
            loaded.code_memory().bytecode_recompiled > before.bytecode_recompiled,
            "and compiled again"
        );
    }

    #[test]
    fn a_truncated_cache_is_a_miss() {
        let source = b"1 + 1";
        let (_, cache) = crate::Engine::new()
            .compile_to_cache(source)
            .expect("it compiles");
        let (used, result) = crate::Engine::new().eval_cached(source, &cache[..cache.len() / 2]);
        assert!(!used);
        assert_eq!(result.expect("it recompiled"), Value::int(2));
    }
}
