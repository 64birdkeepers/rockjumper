// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The regions compiled bodies occupy, as a profiler reads them.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, Ordering};

/// One finalized function, where it is, what it is, and when it was there.
///
/// A body's memory may be reused, so a region lives for a span of generations and a sample carries
/// its generation.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Region {
    /// The first byte of the code.
    pub start: usize,
    /// One past its last byte.
    pub end: usize,
    /// What the backend called this entry, `native`, `wasm <name>` or a stub's name.
    pub entry: String,
    /// The engine's number for the body installed here, once one has been.
    pub code: Option<u32>,
    /// The generation this was written down in.
    pub born: u32,
    /// The generation it was forgotten in. `u32::MAX` while it is still there.
    pub died: u32,
}

pub(super) static ON: AtomicBool = AtomicBool::new(false);
pub(super) static REGIONS: Mutex<Atlas> = Mutex::new(Atlas {
    regions: Vec::new(),
    live: std::collections::BTreeMap::new(),
});

/// Every region, and those still present by start address.
pub(super) struct Atlas {
    pub(super) regions: Vec<Region>,
    pub(super) live: std::collections::BTreeMap<usize, Vec<usize>>,
}

impl Atlas {
    /// Notes a region, still there.
    pub(super) fn push(&mut self, region: Region) {
        self.live
            .entry(region.start)
            .or_default()
            .push(self.regions.len());
        self.regions.push(region);
    }

    /// Forgets, as of `now`, every region still there that begins in `range`.
    pub(super) fn kill(&mut self, range: std::ops::RangeInclusive<usize>, now: u32) {
        let starts: Vec<usize> = self.live.range(range).map(|(&start, _)| start).collect();
        for start in starts {
            for at in self.live.remove(&start).unwrap_or_default() {
                self.regions[at].died = now;
            }
        }
    }
}
/// Counts every change to the regions, so a sample says which regions were present.
pub(super) static GENERATION: AtomicU32 = AtomicU32::new(0);

/// Starts writing regions down. Called before anything is compiled.
pub fn begin() {
    ON.store(true, Ordering::Relaxed);
}

/// Whether regions are being written down.
#[must_use]
pub fn wanted() -> bool {
    ON.load(Ordering::Relaxed)
}

/// Whether `ROCKJUMPER_PROF_OPS` asks for a region per op of every compiled body.
///
/// Off by default, as it makes a large map and a slower compile.
#[must_use]
pub fn ops_wanted() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        wanted()
            && crate::env("ROCKJUMPER_PROF_OPS")
                .is_some_and(|value| value != "0" && !value.is_empty())
    })
}

/// `ROCKJUMPER_PROF_OPS=body`, each op's region named for the function it came from, inlined or
/// not.
#[must_use]
pub(crate) fn ops_by_body() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        ops_wanted() && crate::env_text("ROCKJUMPER_PROF_OPS").is_ok_and(|value| value == "body")
    })
}

/// Writes down a region for one op inside a body.
///
/// Unlike [`note`], it leaves a region already at this address alone, as a body and its first op
/// start at the same place.
pub fn note_inside(start: usize, end: usize, entry: &str, code: u32) {
    if !wanted() || end <= start {
        return;
    }
    if let Ok(mut held) = REGIONS.lock() {
        let now = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        held.push(Region {
            start,
            end,
            entry: entry.to_string(),
            code: Some(code),
            born: now,
            died: u32::MAX,
        });
    }
}

/// The generation the regions are at now, readable from a signal handler.
#[must_use]
pub fn generation() -> u32 {
    GENERATION.load(Ordering::Relaxed)
}

/// Writes down a region.
///
/// A present region at the same address is forgotten now.
pub fn note(start: usize, end: usize, entry: &str) {
    if !wanted() || end <= start {
        return;
    }
    dump_stub(start, end, entry);
    if let Ok(mut held) = REGIONS.lock() {
        let now = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        held.kill(start..=start, now);
        held.push(Region {
            start,
            end,
            entry: entry.to_string(),
            code: None,
            born: now,
            died: u32::MAX,
        });
    }
}

/// A stub's machine code for a profile reader, under `ROCKJUMPER_PROF_STUB_CODE`.
///
/// Each stub gets a header with its name and start, as many stubs share a name.
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(super) fn dump_stub(start: usize, end: usize, entry: &str) {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let on = *ON.get_or_init(|| {
        crate::env("ROCKJUMPER_PROF_STUB_CODE")
            .is_some_and(|value| value != "0" && !value.is_empty())
    });
    if !on || entry == "native" || entry.starts_with("wasm ") || entry.starts_with("regexp") {
        return;
    }
    // SAFETY: the stub was placed at `start..end` just now, and code is readable where it runs.
    let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, end - start) };
    eprintln!(
        "--- stub code «{entry}» at {start:#x} ({}, {} bytes)",
        std::env::consts::ARCH,
        bytes.len()
    );
    for row in bytes.chunks(16) {
        let row: Vec<String> = row.iter().map(|byte| format!("{byte:#04x}")).collect();
        eprintln!("{}", row.join(" "));
    }
    eprintln!("---");
}

/// Writes down a compiled body of the engine's `code`, with its tier and name.
///
/// `label` is asked only while regions are being written down.
pub fn note_body(
    start: usize,
    end: usize,
    code: u32,
    tier: crate::CompilationTier,
    label: impl FnOnce() -> String,
) {
    if !wanted() || end <= start {
        return;
    }
    if let Ok(mut held) = REGIONS.lock() {
        let now = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        held.kill(start..=start, now);
        // The tier's name, so a profile splits Fast's bodies from Peak's.
        let entry = if tier == crate::CompilationTier::Fast {
            "native fast"
        } else {
            "native"
        };
        held.push(Region {
            start,
            end,
            entry: format!("{entry} {}", label()),
            code: Some(code),
            born: now,
            died: u32::MAX,
        });
    }
}

/// Forgets the region at this address, its memory going back to be reused.
pub(crate) fn forget(start: usize) {
    if !wanted() {
        return;
    }
    if let Ok(mut held) = REGIONS.lock() {
        let now = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        held.kill(start..=start, now);
    }
}

/// Forgets every region beginning inside `start..end`, a body and its ops.
pub fn forget_range(start: usize, end: usize) {
    if !wanted() {
        return;
    }
    if let Ok(mut held) = REGIONS.lock()
        && start < end
    {
        let now = GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
        held.kill(start..=end - 1, now);
    }
}

/// The present region holding `pc`, its bounds and entry.
#[must_use]
pub fn live_at(pc: usize) -> Option<(usize, usize, String)> {
    let held = REGIONS.lock().ok()?;
    let (_, at) = held.live.range(..=pc).next_back()?;
    let region = &held.regions[*at.last()?];
    (pc < region.end).then(|| (region.start, region.end, region.entry.clone()))
}

/// A sorted copy of every region written down so far.
#[must_use]
pub fn regions() -> Vec<Region> {
    let mut held = REGIONS.lock().map_or_default(|held| held.regions.clone());
    held.sort_by_key(|region| (region.start, region.born));
    held
}

/// What the engine's thread is doing, for a sampler to read from a signal handler.
pub(super) static STATE: AtomicU8 = AtomicU8::new(JS);

/// Running JavaScript, or anything not named below.
pub(crate) const JS: u8 = 0;
/// Inside the garbage collector.
pub const GC: u8 = 1;

/// What the thread is doing now.
#[must_use]
pub fn state() -> u8 {
    STATE.load(Ordering::Relaxed)
}

/// Marks the thread as doing something until dropped, and restores what it was doing before.
#[derive(Debug)]
pub struct Marked(pub(super) u8);

impl Marked {
    /// Marks the thread as doing `state` until the guard is dropped.
    #[must_use]
    pub fn new(state: u8) -> Self {
        Self(STATE.swap(state, Ordering::Relaxed))
    }
}

impl Drop for Marked {
    fn drop(&mut self) {
        STATE.store(self.0, Ordering::Relaxed);
    }
}
