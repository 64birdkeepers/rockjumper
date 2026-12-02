// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `--bundle`, several scripts and modules in one file, each after a marker.
//!
//! ```text
//! // JS_BUNDLE_MODULE:dep.mjs          a module, imported by that name, not run by itself
//! // JS_BUNDLE_MODULE_ENTRYPOINT       a module that is run, named `entrypoint_N.mjs`
//! // JS_BUNDLE_MODULE_ENTRYPOINT:a.mjs one that is run, and can be imported by that name too
//! // JS_BUNDLE_SCRIPT                  a script that is run
//! ```
//!
//! Only blanks and comments may come before the first marker, otherwise the file runs as is.
//! All modules are collected first, so a module may import one written after it.

use std::cell::RefCell;
use std::collections::HashMap;

use rockjumper::Engine;
use rockjumper::host::{LoadError, ModuleLoader, Source};

thread_local! {
    /// The running bundle's modules, by resolved name.
    static MODULES: RefCell<HashMap<String, Vec<u8>>> = RefCell::new(HashMap::new());
}

/// What a bundle runs, in order.
pub(crate) enum Item {
    /// A script's text.
    Script(String),
    /// An entry point's resolved name in [`MODULES`].
    Module(String),
}

/// Loads from the running bundle first, then from the file system.
pub(crate) struct Bundled;

impl ModuleLoader for Bundled {
    fn resolve(
        &self,
        engine: &mut Engine,
        referrer: &str,
        specifier: &str,
    ) -> Result<String, LoadError> {
        named(engine, referrer, specifier)
    }

    fn load(&self, engine: &mut Engine, resolved: &str, kind: &str) -> Result<Source, LoadError> {
        if kind.is_empty()
            && let Some(source) = MODULES.with(|modules| modules.borrow().get(resolved).cloned())
        {
            return Ok(Source::Module(source));
        }
        crate::loader::load(engine, resolved, kind)
    }
}

/// Splits a bundle into what it runs and keeps its modules. `None` if the file is no bundle.
pub(crate) fn split(engine: &mut Engine, content: &str) -> Option<Vec<Item>> {
    const MARKER: &str = "// JS_BUNDLE_";
    let mut at = first_marker(content)?;
    MODULES.with(|modules| modules.borrow_mut().clear());
    let mut items = Vec::new();
    let mut anonymous = 0;
    while content[at..].starts_with(MARKER) {
        let (header, body_start) = match content[at..].find('\n') {
            Some(end) => (content[at..at + end].trim_end_matches('\r'), at + end + 1),
            None => (&content[at..], content.len()),
        };
        let body_end = content[body_start..]
            .find(MARKER)
            .map_or(content.len(), |next| body_start + next);
        let body = &content[body_start..body_end];
        at = body_end;
        let mut keep = |name: &str| {
            let resolved = named(engine, "", name).unwrap_or_else(|_| name.to_string());
            MODULES.with(|modules| {
                modules
                    .borrow_mut()
                    .insert(resolved.clone(), body.as_bytes().to_vec())
            });
            resolved
        };
        if header == "// JS_BUNDLE_SCRIPT" {
            items.push(Item::Script(body.to_string()));
        } else if let Some(name) = header.strip_prefix("// JS_BUNDLE_MODULE_ENTRYPOINT") {
            let name = if let Some(name) = name.strip_prefix(':') {
                name.to_string()
            } else {
                anonymous += 1;
                format!("entrypoint_{}.mjs", anonymous - 1)
            };
            items.push(Item::Module(keep(&name)));
        } else if let Some(name) = header.strip_prefix("// JS_BUNDLE_MODULE:") {
            keep(name);
        } else {
            println!("Warning: Unknown bundle marker: {header}");
        }
    }
    Some(items)
}

/// Resolves a specifier. A URL stays as written, since a bundle may name `http://a.js`.
fn named(engine: &mut Engine, referrer: &str, specifier: &str) -> Result<String, LoadError> {
    if specifier.contains("://") {
        return Ok(specifier.to_string());
    }
    crate::loader::resolve(engine, referrer, specifier)
}

/// The first marker's offset. `None` if anything but blanks and comments comes before it.
fn first_marker(content: &str) -> Option<usize> {
    let bytes = content.as_bytes();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at].is_ascii_whitespace() {
            at += 1;
        } else if content[at..].starts_with("// JS_BUNDLE_") {
            return Some(at);
        } else if content[at..].starts_with("//") {
            at += content[at..].find('\n')? + 1;
        } else if content[at..].starts_with("/*") {
            at += content[at + 2..].find("*/")? + 4;
        } else {
            return None;
        }
    }
    None
}
