// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The test262 checkout as a run's module loader.

use rockjumper::Engine;
use rockjumper::host::{Files, LoadError, ModuleLoader, Source};

const CHECKOUT: &str = "test262/";

#[derive(Debug)]
pub(crate) struct Checkout {
    entry: String,
    contents: String,
}

impl Checkout {
    pub(crate) fn new(entry: &str, contents: &str) -> Self {
        Self {
            entry: entry.to_string(),
            contents: contents.to_string(),
        }
    }
}

impl ModuleLoader for Checkout {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, LoadError> {
        // The entry keeps its name, the rest resolve against their module.
        if referrer.is_empty() {
            return Ok(specifier.to_string());
        }
        Files.resolve(engine, referrer, specifier)
    }

    fn load(&self, engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
        if !matches!(kind, "" | "json" | "text" | "bytes") {
            return Err(LoadError::thrown(
                engine.plain_error("Invalid module type was asserted"),
            ));
        }
        let bytes = if resolved == self.entry {
            Some(self.contents.clone().into_bytes())
        } else {
            resolved
                .strip_prefix(CHECKOUT)
                .and_then(crate::abi::suite_file)
        };
        let Some(bytes) = bytes else {
            let message = format!("d8: Error reading module from {resolved}");
            return Err(LoadError::thrown(engine.plain_error(&message)));
        };
        Source::from_bytes(engine, bytes, kind)
    }

    // As the shell, which reads only `type`.
    fn ignores_unsupported_attributes(&self) -> bool {
        true
    }
}
