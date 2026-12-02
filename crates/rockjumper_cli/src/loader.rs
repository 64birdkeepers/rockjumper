// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Loads modules from disk, with d8's error messages.
//!
//! A failed load throws `Error: rockjumper: Error reading module from /a/b.mjs`, followed by the
//! importing module on its own line, where the engine's [`Files`] throws a `TypeError`.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::Write as _;

use rockjumper::Engine;
use rockjumper::host::{Files, LoadError, ModuleLoader, Source};

thread_local! {
    /// The importing module of each resolved module, for the `imported by` line.
    static REFERRERS: RefCell<HashMap<String, String>> = RefCell::new(HashMap::new());
}

/// The file system loader with d8's errors.
pub(crate) struct D8Files;

impl ModuleLoader for D8Files {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, LoadError> {
        resolve(engine, referrer, specifier)
    }

    fn load(&self, engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
        load(engine, resolved, kind)
    }

    // Only `type` is read of an import's attributes.
    fn ignores_unsupported_attributes(&self) -> bool {
        true
    }
}

/// Resolves a specifier on the file system and remembers the importer.
pub(crate) fn resolve(
    engine: &mut Engine,
    referrer: &str,
    specifier: &str,
) -> Result<String, LoadError> {
    // A `data:` module has no directory, so its imports resolve from the working directory.
    let from = if referrer.starts_with("data:") {
        ""
    } else {
        referrer
    };
    // A URL is kept as written and refused at load.
    let resolved = if is_url(specifier) {
        specifier.to_string()
    } else {
        Files.resolve(engine, from, specifier)?
    };
    if !referrer.is_empty() && !engine.imports_without_referrer() {
        REFERRERS.with(|referrers| {
            referrers
                .borrow_mut()
                .insert(resolved.clone(), referrer.to_string())
        });
    }
    Ok(resolved)
}

/// Reads a module from the file system.
pub(crate) fn load(engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
    // An unknown module type is refused before anything is read.
    if !matches!(kind, "" | "json" | "text" | "bytes") {
        return Err(LoadError::thrown(
            engine.plain_error("Invalid module type was asserted"),
        ));
    }
    if is_url(resolved) {
        let mut message = format!("rockjumper: Reading module from {resolved} is not supported.");
        if let Some(referrer) =
            REFERRERS.with(|referrers| referrers.borrow().get(resolved).cloned())
        {
            write!(message, "\n    imported by {referrer}").expect("a String takes every write");
        }
        return Err(LoadError::thrown(engine.plain_error(&message)));
    }
    #[expect(
        clippy::case_sensitive_file_extension_comparisons,
        reason = "d8 takes `.wasm` and not `.WASM`"
    )]
    let wasm = resolved.ends_with(".wasm");
    match Files.load(engine, resolved, kind) {
        // A `.wasm` file is a WebAssembly module, as in d8.
        Ok(Source::Module(bytes)) if wasm => Ok(Source::Wasm(bytes)),
        Err(error) if error.is_message() => {
            let mut message = format!("rockjumper: Error reading module from {resolved}");
            if let Some(referrer) =
                REFERRERS.with(|referrers| referrers.borrow().get(resolved).cloned())
            {
                write!(message, "\n    imported by {referrer}")
                    .expect("a String takes every write");
            }
            Err(LoadError::thrown(engine.plain_error(&message)))
        }
        other => other,
    }
}

/// Whether a specifier is a web address, which the shell cannot load.
fn is_url(specifier: &str) -> bool {
    specifier.starts_with("http://") || specifier.starts_with("https://")
}
