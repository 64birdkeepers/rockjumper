// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Where a module's text comes from, the specification's `HostLoadImportedModule`.
//!
//! The engine reads no files. It asks the loader to resolve what was written into a module's name
//! and to load that name's text, caching each answer, so two imports resolving to one name are one
//! module. A loader may reenter, so it is shared through an `Rc` and its methods take `&self`.

use crate::engine::Engine;
use crate::value::Value;

/// What a host adds to an `import.meta`, given the engine, module name and object.
///
/// See [`Engine::set_import_meta_hook`].
pub type ImportMetaHook = Box<dyn FnMut(&mut Engine, &str, crate::heap::object::ObjectId)>;

/// What a loader answers with.
#[non_exhaustive]
pub enum Source {
    /// JavaScript text, a module with imports and exports of its own.
    ///
    /// Bytes, since a source need not be valid UTF-8.
    Module(Vec<u8>),
    /// JavaScript text with its origin, as a browser answers for a fetched module script.
    ///
    /// Its fetch options in the host's word, and whether its errors are muted. What
    /// [`Engine::active_script`] answers inside it.
    ///
    /// [`Engine::active_script`]: crate::Engine::active_script
    ModuleFrom(Vec<u8>, crate::source::Origin),
    /// A value that is the whole module, its one `default` export.
    ///
    /// What `with { type: "json" }`, `"text"` and `"bytes"` make, and a host's own built module.
    Value(Value),
    /// A synthetic module exporting each of its names with its value.
    ///
    /// What a host makes of something not JavaScript, as a WebAssembly module's exports.
    Exports(Vec<(String, Value)>),
    /// A WebAssembly module's bytes, which `import source` takes as a `WebAssembly.Module`.
    ///
    /// Only the source phase, any other import of it fails.
    Wasm(Vec<u8>),
}

impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Module(bytes) => f
                .debug_struct("Source::Module")
                .field("bytes", &bytes.len())
                .finish(),
            Self::ModuleFrom(bytes, origin) => f
                .debug_struct("Source::ModuleFrom")
                .field("bytes", &bytes.len())
                .field("origin", origin)
                .finish(),
            Self::Value(_) => f.write_str("Source::Value"),
            Self::Exports(names) => f
                .debug_struct("Source::Exports")
                .field("names", &names.len())
                .finish(),
            Self::Wasm(bytes) => f
                .debug_struct("Source::Wasm")
                .field("bytes", &bytes.len())
                .finish(),
        }
    }
}

/// Why a specifier could not be turned into a module.
///
/// A sentence, which the engine wraps in a `TypeError` naming the specifier, or a value the host
/// built to throw. Make a sentence with `From`, a value with [`LoadError::thrown`].
pub struct LoadError {
    kind: LoadErrorKind,
}

enum LoadErrorKind {
    Message(String),
    Thrown(Value),
}

impl LoadError {
    /// A value the host built, thrown exactly as it is.
    #[must_use]
    pub fn thrown(value: Value) -> Self {
        Self {
            kind: LoadErrorKind::Thrown(value),
        }
    }

    /// Whether it is a sentence, which the engine makes a `TypeError` naming the specifier.
    #[must_use]
    pub fn is_message(&self) -> bool {
        matches!(self.kind, LoadErrorKind::Message(_))
    }
}

impl From<String> for LoadError {
    fn from(message: String) -> Self {
        Self {
            kind: LoadErrorKind::Message(message),
        }
    }
}

impl From<&str> for LoadError {
    fn from(message: &str) -> Self {
        message.to_owned().into()
    }
}

impl std::fmt::Debug for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            LoadErrorKind::Message(message) => write!(f, "LoadError({message:?})"),
            LoadErrorKind::Thrown(_) => f.write_str("LoadError(thrown)"),
        }
    }
}

impl std::fmt::Display for LoadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.kind {
            LoadErrorKind::Message(message) => f.write_str(message),
            LoadErrorKind::Thrown(_) => f.write_str("the host threw a value of its own"),
        }
    }
}

impl std::error::Error for LoadError {}

/// How the host answers `import`.
///
/// Implementations are handed the engine and may use all of it. A failure is a [`LoadError`], a
/// sentence for the ordinary case, or a value the host wants thrown as it stands.
pub trait ModuleLoader {
    /// Turns a specifier written in `referrer` into the name its module is registered under.
    ///
    /// `referrer` is the importing module's resolved name, the script's path, or empty. The name is
    /// an identity, so specifiers resolving to it name one module.
    ///
    /// # Errors
    /// Why the specifier names nothing.
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, LoadError>;

    /// [`ModuleLoader::resolve`] of an import that asked for `kind`, the `type` attribute's word
    /// or empty, answering what the module loads as too.
    ///
    /// A host whose resolution may change what an import loads as, as node's resolve hooks may
    /// answer other import attributes, answers it here. The module is then known by its name and
    /// the answered kind, and loaded as that. By default the import's own.
    ///
    /// # Errors
    /// As [`ModuleLoader::resolve`].
    fn resolve_of_kind(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
        kind: &str,
    ) -> Result<Resolved, LoadError> {
        self.resolve(engine, referrer, specifier)
            .map(|name| Resolved {
                name,
                kind: kind.to_owned(),
            })
    }

    /// Starts resolving a specifier for a graph that can wait, where the loader
    /// [answers later](ModuleLoader::answers_later), as node's asynchronous resolve hooks run
    /// while the program goes on.
    ///
    /// Answers [`Resolution::Ready`] now, or [`Resolution::Pending`] and later hands the answer
    /// to [`Engine::finish_resolve`] with the ticket, never from inside this call. By default
    /// [`ModuleLoader::resolve_of_kind`], now.
    ///
    /// # Errors
    /// As [`ModuleLoader::resolve`].
    fn begin_resolve(
        &self,
        engine: &mut Engine,
        _ticket: ResolveTicket,
        referrer: &str,
        specifier: &str,
        kind: &str,
    ) -> Result<Resolution, LoadError> {
        self.resolve_of_kind(engine, referrer, specifier, kind)
            .map(Resolution::Ready)
    }

    /// Produces the source for a resolved name, as `with { type: … }` asked for.
    ///
    /// `kind` is empty for an ordinary module, else the attribute's word. An unknown kind should be
    /// an error, not a guess.
    ///
    /// # Errors
    /// Why the name could not be read, or what reading it threw.
    fn load(&self, engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError>;

    /// Whether this loader answers later, as a browser's fetching over a network does.
    ///
    /// Then `import()` and [`Engine::load_requested_modules`] go through
    /// [`ModuleLoader::begin_load`] and wait for [`Engine::finish_load`].
    fn answers_later(&self) -> bool {
        false
    }

    /// Starts loading a module for a graph that can wait (`HostLoadImportedModule`).
    ///
    /// Answers [`Load::Ready`] now, or [`Load::Pending`] and later hands the source to
    /// [`Engine::finish_load`] with `ticket`, never from inside this call.
    ///
    /// # Errors
    /// Why the name could not be loaded, as [`ModuleLoader::load`].
    fn begin_load(
        &self,
        engine: &mut Engine,
        ticket: LoadTicket,
        resolved: &str,
        kind: &str,
    ) -> Result<Load, LoadError> {
        let _ = ticket;
        self.load(engine, resolved, kind).map(Load::Ready)
    }

    /// The import attributes this host understands, `HostGetSupportedImportAttributes`.
    ///
    /// An `import()` naming another is a `TypeError` before anything loads.
    fn supported_attributes(&self) -> &[&str] {
        &["type"]
    }

    /// Whether an unsupported attribute is passed over rather than refused.
    ///
    /// As a shell's `import()` does.
    fn ignores_unsupported_attributes(&self) -> bool {
        false
    }

    /// Whether an unsupported attribute is refused only after the specifier resolves.
    ///
    /// [`ModuleLoader::refuse_attribute`] then says why once the module is known, so the error
    /// names its URL and a missing module fails as missing first.
    fn refuses_attributes_late(&self) -> bool {
        false
    }

    /// Why an `import()` naming the unsupported attribute `name` fails.
    ///
    /// Asked with the URL `resolved` and the attribute's `value` when
    /// [`ModuleLoader::refuses_attributes_late`] says so.
    fn refuse_attribute(
        &self,
        engine: &mut Engine,
        resolved: &str,
        name: &str,
        value: &str,
    ) -> LoadError {
        let _ = (engine, resolved, value);
        format!("`{name}` is not an import attribute this host knows").into()
    }

    /// Hears that the module an `import()` asked for failed, before its promise rejects, or that
    /// the entry [`Engine::run_module_file_phase`] ran failed while it ran.
    ///
    /// The host may add to `error`, say why a `require` in a module fails. `waits` says whether
    /// the module itself has a top-level `await`.
    fn import_failed(&self, engine: &mut Engine, resolved: &str, waits: bool, error: Value) {
        let _ = (engine, resolved, waits, error);
    }

    /// An `import()` from code whose source the host gave a word ([`Origin::host`]), as V8 hands
    /// node a script's host-defined options, so a script can say how its own imports load, as
    /// node's `vm` lets `importModuleDynamically` say.
    ///
    /// `attributes` is an object without a prototype holding what the program wrote under `with`,
    /// each value a string. `Some` answers the `import()`, its promise resolved with the value,
    /// which a promise it is follows, and rejected with what it threw. `None` leaves it to the
    /// loader's resolution. Asked once the specifier and the attributes have been checked.
    ///
    /// [`Origin::host`]: crate::source::Origin::host
    fn import_dynamically(
        &self,
        engine: &mut Engine,
        host: u64,
        specifier: &str,
        attributes: Value,
    ) -> Option<crate::JsResult> {
        let _ = (engine, host, specifier, attributes);
        None
    }

    /// The realm whose modules an `import()` the host left to the loader is one of, `None` for
    /// the realm the code runs in.
    ///
    /// Asked for code the host gave a word ([`Origin::host`]) once
    /// [`ModuleLoader::import_dynamically`] answered `None`. The module is looked up in that
    /// realm's module map and loaded into it, so it is the one that realm's own imports answer,
    /// as node's `vm.constants.USE_MAIN_CONTEXT_DEFAULT_LOADER` answers the main context's
    /// modules to code of any context. A realm no longer alive is the running one.
    ///
    /// [`Origin::host`]: crate::source::Origin::host
    fn import_realm(&self, engine: &mut Engine, host: u64) -> Option<usize> {
        let _ = (engine, host);
        None
    }
}

/// What [`ModuleLoader::begin_load`] answers.
#[derive(Debug)]
pub enum Load {
    /// The source, now.
    Ready(Source),
    /// The host is fetching it, and will hand it to [`Engine::finish_load`].
    Pending,
}

/// One module a graph is waiting for, to be handed back to [`Engine::finish_load`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct LoadTicket(pub(crate) u32);

/// A specifier resolved, by [`ModuleLoader::resolve_of_kind`] or [`ModuleLoader::begin_resolve`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Resolved {
    /// The name its module is registered under, as [`ModuleLoader::resolve`] answers it.
    pub name: String,
    /// What it loads as, empty for an ordinary module, else the `type` word the loader answered,
    /// which may be other than the one the import wrote.
    pub kind: String,
}

/// What [`ModuleLoader::begin_resolve`] answers.
#[derive(Debug)]
pub enum Resolution {
    /// The specifier resolved, now.
    Ready(Resolved),
    /// The host is resolving it, and will hand the answer to [`Engine::finish_resolve`].
    Pending,
}

/// One specifier a graph is waiting to have resolved, to be handed back to
/// [`Engine::finish_resolve`].
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ResolveTicket(pub(crate) u32);

/// The loader of a closed engine ([`Engine::embedded`]) until its host supplies one.
///
/// It loads nothing, not even a `data:` URL, which is code from text by another name.
///
/// [`Engine::embedded`]: crate::Engine::embedded
#[derive(Clone, Copy, Debug, Default)]
struct NoLoader;

/// What every refusal of [`NoLoader`] says.
const NO_LOADER: &str = "this engine was made closed and its host has given it no module loader";

impl ModuleLoader for NoLoader {
    fn resolve(
        &self,
        _engine: &mut Engine,
        _referrer: &str,
        _specifier: &str,
    ) -> Result<String, LoadError> {
        Err(NO_LOADER.into())
    }

    fn load(
        &self,
        _engine: &mut Engine,
        _resolved: &str,
        _kind: &str,
    ) -> Result<Source, LoadError> {
        Err(NO_LOADER.into())
    }
}

/// The loader an engine has until a host supplies another, the file system.
///
/// Relative and absolute paths against the importing file, `data:` URLs, and the `json`, `text`
/// and `bytes` types of `with { type: … }`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Files;

impl ModuleLoader for Files {
    fn resolve(
        &self,
        _engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, LoadError> {
        // A `data:` URL is its own module and names nothing on disk.
        if specifier.starts_with("data:") {
            return Ok(specifier.to_string());
        }
        // No referrer means the entry point, what the command line named, which is resolved against
        // the working directory rather than against another file.
        if referrer.is_empty() {
            return Ok(crate::module::absolute(specifier));
        }
        Ok(crate::module::resolve_specifier(referrer, specifier))
    }

    fn load(&self, engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
        let source = match resolved.strip_prefix("data:") {
            Some(url) => data_url_body(url).ok_or("this `data:` URL is malformed")?,
            None => std::fs::read(resolved).map_err(|error| error.to_string())?,
        };
        Source::from_bytes(engine, source, kind)
    }
}

impl Source {
    /// The module a file's bytes make, as `with { type: … }` asked, as [`Files`] makes it.
    ///
    /// For a host that keeps its sources somewhere else, a pack, a cache or a network. An ordinary
    /// module is its text, `json` the parsed document, `text` one string and `bytes` an immutable
    /// `Uint8Array`, each the module's `default` export.
    ///
    /// # Errors
    /// A kind the engine has no module of, text that is not UTF-8 or longer than a string may be,
    /// and the `SyntaxError` of a malformed JSON document.
    pub fn from_bytes(engine: &mut Engine, source: Vec<u8>, kind: &str) -> Result<Self, LoadError> {
        // Bytes are read as bytes. Everything else is text, and a file that is not valid UTF-8 is
        // not text.
        if kind == "bytes" {
            let value = crate::builtins::typed::immutable_bytes(engine, source);
            return Ok(Self::Value(value));
        }
        match kind {
            "" => Ok(Self::Module(source)),
            "json" | "text" => {
                #[expect(
                    clippy::map_err_ignore,
                    reason = "the thrown message names the failure, and where the bytes stop being UTF-8 is not part of it"
                )]
                let text =
                    String::from_utf8(source).map_err(|_| "this file is not text".to_string())?;
                // The text is one string, or holds the document's, and a file may be longer.
                let most = crate::heap::string::MAX_LENGTH as usize;
                if text.len() > most && text.encode_utf16().count() > most {
                    return Err("this file is longer than a string may be"
                        .to_string()
                        .into());
                }
                if kind == "text" {
                    return Ok(Self::Value(engine.string_value(&text)));
                }
                // Parsed now, so a malformed document is a load error, the program seeing the
                // `SyntaxError` `JSON.parse` threw.
                let value =
                    crate::builtins::json::parse_text(engine, &text).map_err(LoadError::thrown)?;
                Ok(Self::Value(value))
            }
            other => Err(format!("`{other}` is not a kind of module this host loads").into()),
        }
    }
}

/// The body of a `data:` URL, by the fetch standard's data URL processor.
///
/// What follows the first comma, percent-decoded, and base64-decoded for a `;base64` media type.
/// `None` without a comma or with bad base64.
fn data_url_body(url: &str) -> Option<Vec<u8>> {
    let (media, body) = url.split_once(',')?;
    let mut bytes = Vec::with_capacity(body.len());
    let raw = body.as_bytes();
    let mut at = 0;
    while at < raw.len() {
        let hex = |byte: u8| (byte as char).to_digit(16);
        match (
            raw[at],
            raw.get(at + 1).copied().and_then(hex),
            raw.get(at + 2).copied().and_then(hex),
        ) {
            (b'%', Some(high), Some(low)) => {
                bytes.push((high * 16 + low) as u8);
                at += 3;
            }
            (byte, _, _) => {
                bytes.push(byte);
                at += 1;
            }
        }
    }
    let base64 = media
        .trim_end_matches([' ', '\t'])
        .to_ascii_lowercase()
        .ends_with(";base64");
    if !base64 {
        return Some(bytes);
    }
    crate::builtins::base64::forgiving_decode(&String::from_utf8_lossy(&bytes))
}

/// The module loader.
impl Engine {
    /// Says who answers `import` from now on, replacing the file system.
    ///
    /// A host wanting both holds a [`Files`] of its own and delegates to it.
    pub fn set_module_loader(&mut self, loader: Box<dyn ModuleLoader>) {
        self.loader = Some(std::rc::Rc::from(loader));
    }

    /// Puts the file system back, for a host that is finished with its own loader.
    pub fn clear_module_loader(&mut self) {
        self.loader = None;
    }

    /// Says which file the top-level script came from, for its `import()`s to resolve against.
    ///
    /// Empty, the default, is no file.
    pub fn set_script_path(&mut self, path: impl Into<String>) {
        self.script_path = path.into();
    }

    /// Says what the host adds to an `import.meta`.
    ///
    /// Called once per module, at its first `import.meta`, after the engine set `url`. The hook is
    /// taken out of the engine during the call, so reentrant `import.meta` sees none.
    pub fn set_import_meta_hook(&mut self, hook: ImportMetaHook) {
        self.meta_hook = Some(hook);
    }

    /// The loader in force where the host has set none, asked at each use.
    ///
    /// The file system for an engine from [`Engine::new`](crate::Engine::new), nothing for one from
    /// [`Engine::embedded`](crate::Engine::embedded).
    pub(crate) fn fallback_loader(&self) -> &'static dyn ModuleLoader {
        if self.reads_files { &Files } else { &NoLoader }
    }

    /// Asks the loader what a specifier names.
    ///
    /// # Errors
    /// A `TypeError` carrying the loader's message.
    pub(crate) fn resolve_module(
        &mut self,
        referrer: &str,
        specifier: &str,
    ) -> crate::JsResult<String> {
        // A clone of the handle, since the loader may import from inside its own answer and must
        // still be there, see the module's reentrancy note.
        let answer = match self.loader.clone() {
            Some(loader) => self.in_host(|engine| loader.resolve(engine, referrer, specifier)),
            None => self.fallback_loader().resolve(self, referrer, specifier),
        };
        match answer {
            Ok(resolved) => Ok(resolved),
            Err(why) => Err(self.load_failure(&format!("cannot resolve `{specifier}`"), why)),
        }
    }

    /// [`Engine::resolve_module`] of an import that asked for `kind`, with what the module loads
    /// as ([`ModuleLoader::resolve_of_kind`]).
    ///
    /// # Errors
    /// A `TypeError` carrying the loader's message.
    pub(crate) fn resolve_module_of_kind(
        &mut self,
        referrer: &str,
        specifier: &str,
        kind: &str,
    ) -> crate::JsResult<Resolved> {
        let answer = match self.loader.clone() {
            Some(loader) => {
                self.in_host(|engine| loader.resolve_of_kind(engine, referrer, specifier, kind))
            }
            None => self
                .fallback_loader()
                .resolve_of_kind(self, referrer, specifier, kind),
        };
        answer.map_err(|why| self.load_failure(&format!("cannot resolve `{specifier}`"), why))
    }

    /// Asks the loader for a module's source.
    ///
    /// # Errors
    /// A `TypeError` carrying the loader's message.
    pub(crate) fn load_module_source(
        &mut self,
        resolved: &str,
        kind: &str,
        wrote: &str,
    ) -> crate::JsResult<Source> {
        let answer = match self.loader.clone() {
            Some(loader) => self.in_host(|engine| loader.load(engine, resolved, kind)),
            None => self.fallback_loader().load(self, resolved, kind),
        };
        match answer {
            Ok(source) => Ok(source),
            Err(why) => Err(self.load_failure(&format!("cannot load `{wrote}`"), why)),
        }
    }

    /// The value a failed load throws.
    ///
    /// A host that built one means it. A sentence becomes a `TypeError` that says which specifier
    /// it was about, because a message with no specifier in it is a message nobody can act on.
    pub(crate) fn load_failure(&mut self, about: &str, why: LoadError) -> Value {
        match why.kind {
            LoadErrorKind::Thrown(value) => value,
            LoadErrorKind::Message(message) => self.type_error(&format!("{about}: {message}")),
        }
    }
}

/// Modules by specifier.
impl Engine {
    /// Whether a module's own body contains a top-level `await`.
    ///
    /// What `require` of an ES module turns on, since only a module without one evaluates
    /// synchronously. `false` for a handle naming no module.
    #[must_use]
    pub fn module_has_top_level_await(&self, id: crate::module::ModuleId) -> bool {
        self.modules
            .get(id as usize)
            .is_some_and(|module| module.has_tla)
    }

    /// The module registered under a name, if one is.
    #[must_use]
    pub fn module_by_specifier(&self, specifier: &str) -> Option<crate::module::ModuleId> {
        self.realm.modules.get(specifier).copied()
    }
}
