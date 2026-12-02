// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's own functions by an address in them, for `ROCKJUMPER_PROF_ENGINE`.
//!
//! So a CPU profile names the engine's time under the program's frames. The loader's `dladdr`,
//! which on macOS reads the image's whole symbol table, unexported functions included, is asked
//! once per function and the furthest place seen in it.

use std::collections::BTreeMap;

/// The functions found so far, and their names.
#[derive(Default)]
pub(crate) struct Symbols {
    /// By where each begins, the furthest place seen in it, and its name's number.
    by_start: BTreeMap<usize, (usize, u32)>,
    names: Vec<String>,
}

impl Symbols {
    /// The number of the function `pc` is in, where the loader names one.
    ///
    /// The nearest beginning at or before `pc`, so places up to the furthest seen need no new
    /// asking.
    pub(crate) fn of(&mut self, pc: usize) -> Option<u32> {
        if let Some((_, &(furthest, name))) = self.by_start.range(..=pc).next_back()
            && pc <= furthest
        {
            return Some(name);
        }
        // Engine-written code is an atlas region where kept (`--cpu-prof`), and a reused address
        // keeps its first name, to be forgotten on `atlas::forget` if misleading.
        let (start, furthest, name) = match lookup(pc) {
            Some((start, name)) => (start, pc, name),
            None => rockjumper_jit::atlas::live_at(pc)
                .map(|(start, end, entry)| (start, end - 1, entry))?,
        };
        if let Some(held) = self.by_start.get_mut(&start) {
            held.0 = held.0.max(furthest);
            return Some(held.1);
        }
        let number = self.names.len() as u32;
        self.names.push(name);
        self.by_start.insert(start, (furthest, number));
        Some(number)
    }

    /// The name of function `number`, demangled.
    pub(crate) fn name(&self, number: u32) -> &str {
        &self.names[number as usize]
    }
}

/// Where the function holding `pc` begins, and its name.
#[cfg(target_os = "macos")]
fn lookup(pc: usize) -> Option<(usize, String)> {
    // SAFETY: `Dl_info` is plain pointers, for which zero is a valid value.
    let mut info: libc::Dl_info = unsafe { std::mem::zeroed() };
    // SAFETY: `dladdr` only reads the address and fills the record with pointers into the loader's
    // own strings, which live as long as the image.
    let found = unsafe { libc::dladdr(pc as *const libc::c_void, &raw mut info) };
    if found == 0 || info.dli_sname.is_null() || info.dli_saddr.is_null() {
        return None;
    }
    // SAFETY: a NUL-terminated string of the loader's, as above.
    let raw = unsafe { std::ffi::CStr::from_ptr(info.dli_sname) }.to_string_lossy();
    let bare = raw.strip_prefix('_').unwrap_or(&raw);
    Some((
        info.dli_saddr as usize,
        format!("{:#}", rustc_demangle::demangle(bare)),
    ))
}

/// Linux's `dladdr` names only exported symbols.
///
/// So a profile needing the engine's own frames should read the image's `.symtab`.
#[cfg(not(target_os = "macos"))]
fn lookup(_: usize) -> Option<(usize, String)> {
    None
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(target_os = "macos")]
    #[cfg_attr(miri, ignore = "Miri has no symbol table to ask")]
    fn a_place_in_a_function_names_it() {
        let mut symbols = super::Symbols::default();
        let lookup: fn(usize) -> Option<(usize, String)> = super::lookup;
        let at = (lookup as *const ()).addr();
        let first = symbols
            .of(at + 4)
            .expect("the loader names the engine's own functions");
        assert!(
            symbols.name(first).ends_with("symbols::lookup"),
            "{}",
            symbols.name(first)
        );
        assert_eq!(symbols.of(at), Some(first));
        assert_eq!(symbols.of(at + 4), Some(first));
    }
}
