// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's allocator, mimalloc, and the counting one of `alloc-profile`.

/// Counts calls to the system allocator by size.
///
/// A feature rather than a flag, since a check would sit in front of every allocation.
#[cfg(feature = "alloc-profile")]
pub(crate) mod counting {
    use std::alloc::{GlobalAlloc, Layout, System};
    use std::sync::atomic::{AtomicU64, Ordering};

    pub(crate) static CALLS: [AtomicU64; 8] = [
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
        AtomicU64::new(0),
    ];
    pub(crate) static BYTES: AtomicU64 = AtomicU64::new(0);

    thread_local! {
        /// Set while this thread is inside a sampler. Samplers must not nest, since taking or
        /// printing a stack allocates under the backtrace lock.
        static BUSY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    }

    /// Runs `f` with this thread marked busy, or not at all if it already is.
    fn guarded(f: impl FnOnce()) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a thread that is ending has nothing busy left"
        )]
        let _ = BUSY.try_with(|busy| {
            if busy.replace(true) {
                return;
            }
            f();
            busy.set(false);
        });
    }

    fn bucket(size: usize) -> usize {
        match size {
            0..=16 => 0,
            17..=32 => 1,
            33..=64 => 2,
            65..=128 => 3,
            129..=256 => 4,
            257..=1024 => 5,
            1025..=8192 => 6,
            _ => 7,
        }
    }

    pub(crate) struct Counting;

    // SAFETY: every method counts and then forwards to the system allocator with the layout,
    // pointer and size it was given, which is the whole of what the system allocator needs. The
    // counting itself allocates nothing that could come back here while a lock is held (`guarded`).
    unsafe impl GlobalAlloc for Counting {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            CALLS[bucket(layout.size())].fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(layout.size() as u64, Ordering::Relaxed);
            sites::sample(layout.size());
            // SAFETY: the caller's layout, as `GlobalAlloc::alloc` requires of it.
            let ptr = unsafe { System.alloc(layout) };
            live::allocated(ptr, layout.size());
            ptr
        }
        unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
            live::freed(ptr);
            // SAFETY: a pointer this allocator handed out, the system's, with its layout.
            unsafe { System.dealloc(ptr, layout) }
        }
        unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
            CALLS[bucket(new_size)].fetch_add(1, Ordering::Relaxed);
            BYTES.fetch_add(new_size as u64, Ordering::Relaxed);
            live::freed(ptr);
            // SAFETY: as `dealloc`, and the new size the caller asked for.
            let moved = unsafe { System.realloc(ptr, layout, new_size) };
            live::allocated(moved, new_size);
            moved
        }
    }

    pub(crate) fn report() {
        use std::sync::atomic::Ordering::Relaxed;
        let names = [
            "<=16", "<=32", "<=64", "<=128", "<=256", "<=1K", "<=8K", ">8K",
        ];
        let total: u64 = CALLS.iter().map(|c| c.load(Relaxed)).sum();
        eprint!("allocations {total}  (");
        for (name, c) in names.iter().zip(&CALLS) {
            eprint!("{name} {} ", c.load(Relaxed));
        }
        eprintln!(") bytes {}", BYTES.load(Relaxed));
        sites::report(total);
    }

    /// The call sites of allocations, beside the histogram.
    ///
    /// Capturing a stack allocates, so the guard keeps a sample from recursing.
    pub(crate) mod sites {
        use std::backtrace::Backtrace;
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::Ordering::Relaxed;
        use std::sync::atomic::{AtomicBool, AtomicU64};

        /// One stack every this many allocations, cheap but enough to show a site with a
        /// thousandth of the allocations.
        const EVERY: u64 = 512;

        static SEEN: AtomicU64 = AtomicU64::new(0);
        /// Set while the report is written, since formatting a stack allocates.
        static REPORTING: AtomicBool = AtomicBool::new(false);
        static STACKS: Mutex<Vec<(Backtrace, usize)>> = Mutex::new(Vec::new());

        /// Samples a stack every `EVERY` allocations.
        #[inline]
        pub(crate) fn sample(size: usize) {
            if !SEEN.fetch_add(1, Relaxed).is_multiple_of(EVERY) || REPORTING.load(Relaxed) {
                return;
            }
            // No panics here, the allocator would abort. So `try_with`, which works while a
            // thread tears down its locals, and `unwrap_or_else` on the lock.
            super::guarded(|| {
                let stack = Backtrace::force_capture();
                STACKS
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push((stack, size));
            });
        }

        /// The two innermost frames of this repository's code.
        ///
        /// Release stacks have unqualified names, so the frames are found by `crates/` in their
        /// path, skipping this file.
        pub(super) fn asked_by(text: &str) -> String {
            let mut name = "";
            let mut ours: Vec<String> = Vec::new();
            for line in text.lines() {
                let trimmed = line.trim_start();
                if let Some(at) = trimmed.strip_prefix("at ") {
                    if let Some(place) = at.rsplit_once("crates/").map(|(_, tail)| tail) {
                        if place.starts_with("rockjumper_cli/src/allocator.rs") {
                            continue;
                        }
                        let place = place.rsplit_once(':').map_or(place, |(head, _)| head);
                        ours.push(format!("{place} {name}"));
                        if ours.len() == 2 {
                            break;
                        }
                    }
                } else if let Some((_, rest)) = trimmed.split_once(": ") {
                    name = rest;
                }
            }
            if ours.is_empty() {
                return "<nothing of ours on the stack>".to_string();
            }
            ours.join("  <-  ")
        }

        pub(crate) fn report(total: u64) {
            REPORTING.store(true, Relaxed);
            let held = STACKS
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut by_site: HashMap<String, (u64, u64)> = HashMap::new();
            for (stack, size) in held.iter() {
                let entry = by_site.entry(asked_by(&format!("{stack}"))).or_default();
                entry.0 += 1;
                entry.1 += *size as u64;
            }
            let mut ranked: Vec<_> = by_site.into_iter().collect();
            ranked.sort_by_key(|(_, (calls, _))| std::cmp::Reverse(*calls));
            let sampled: u64 = ranked.iter().map(|(_, (calls, _))| calls).sum();
            eprintln!(
                "\nwho asked for them: {sampled} stacks, one in {EVERY}, \
                       so each stands for about {EVERY} of the {total} allocations"
            );
            eprintln!(
                "{:>12}  {:>6}  {:>10}   site",
                "allocations", "share", "bytes"
            );
            for (site, (calls, bytes)) in ranked.iter().take(30) {
                let share = *calls as f64 / sampled.max(1) as f64 * 100.0;
                eprintln!(
                    "{:>12}  {share:>5.1}%  {:>10}   {site}",
                    calls * EVERY,
                    bytes * EVERY
                );
            }
        }
    }

    /// Allocations still held and their call sites.
    ///
    /// `ROCKJUMPER_ALLOC_LIVE=<bytes>` samples a stack about once per that many bytes, kept until
    /// the pointer is freed.
    pub(crate) mod live {
        use std::backtrace::Backtrace;
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::Ordering::Relaxed;
        use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64};

        /// Bytes between two samples. Zero until `start` reads the variable.
        static INTERVAL: AtomicI64 = AtomicI64::new(0);
        static COUNTDOWN: AtomicI64 = AtomicI64::new(0);
        /// The bytes the kept samples stand for, and the largest reported.
        static LIVE: AtomicI64 = AtomicI64::new(0);
        static REPORTED: AtomicI64 = AtomicI64::new(0);
        static REPORTING: AtomicBool = AtomicBool::new(false);
        /// One bit per hash of a sampled pointer, so freeing an unsampled one takes no lock.
        static FILTER: [AtomicU64; 4096] = [const { AtomicU64::new(0) }; 4096];
        static HELD: Mutex<Option<HashMap<usize, (Backtrace, i64)>>> = Mutex::new(None);

        pub(crate) fn start() {
            if let Some(bytes) = std::env::var("ROCKJUMPER_ALLOC_LIVE")
                .ok()
                .and_then(|b| b.parse::<i64>().ok())
            {
                COUNTDOWN.store(bytes, Relaxed);
                INTERVAL.store(bytes.max(1), Relaxed);
            }
        }

        fn bit(ptr: *mut u8) -> (usize, u64) {
            let hash = ((ptr as usize) >> 4).wrapping_mul(0x9e37_79b9_7f4a_7c15) >> 46;
            (hash / 64 % 4096, 1 << (hash % 64))
        }

        #[inline]
        pub(crate) fn allocated(ptr: *mut u8, size: usize) {
            let interval = INTERVAL.load(Relaxed);
            if interval == 0
                || ptr.is_null()
                || COUNTDOWN.fetch_sub(size as i64, Relaxed) > size as i64
            {
                return;
            }
            COUNTDOWN.store(interval, Relaxed);
            super::guarded(|| {
                let stands = interval.max(size as i64);
                let stack = Backtrace::force_capture();
                let (word, mask) = bit(ptr);
                FILTER[word].fetch_or(mask, Relaxed);
                HELD.lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get_or_insert_with(HashMap::new)
                    .insert(ptr as usize, (stack, stands));
                let live = LIVE.fetch_add(stands, Relaxed) + stands;
                if live > REPORTED.load(Relaxed) * 5 / 4 + 4 * interval && !REPORTING.load(Relaxed)
                {
                    REPORTED.store(live, Relaxed);
                    write(&format!(
                        "a new peak of {:.1} MB sampled live",
                        live as f64 / 1_048_576.0
                    ));
                }
            });
        }

        #[inline]
        pub(crate) fn freed(ptr: *mut u8) {
            if INTERVAL.load(Relaxed) == 0 {
                return;
            }
            let (word, mask) = bit(ptr);
            if FILTER[word].load(Relaxed) & mask == 0 {
                return;
            }
            super::guarded(|| {
                // Dropped outside the lock, since freeing a stack comes back here.
                let gone = HELD
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .as_mut()
                    .and_then(|held| held.remove(&(ptr as usize)));
                if let Some((_, stands)) = &gone {
                    LIVE.fetch_sub(*stands, Relaxed);
                }
                drop(gone);
            });
        }

        /// The kept samples by site, largest first.
        pub(crate) fn report(when: &str) {
            super::guarded(|| write(when));
        }

        fn write(when: &str) {
            if INTERVAL.load(Relaxed) == 0 || REPORTING.swap(true, Relaxed) {
                return;
            }
            let mut by_site: HashMap<String, (u64, i64)> = HashMap::new();
            {
                let held = HELD
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                for (stack, stands) in held.iter().flat_map(|held| held.values()) {
                    let entry = by_site
                        .entry(super::sites::asked_by(&format!("{stack}")))
                        .or_default();
                    entry.0 += 1;
                    entry.1 += stands;
                }
            }
            let mut ranked: Vec<_> = by_site.into_iter().collect();
            ranked.sort_by_key(|(_, (_, bytes))| std::cmp::Reverse(*bytes));
            let total: i64 = ranked.iter().map(|(_, (_, bytes))| bytes).sum();
            eprintln!(
                "\n[live] {when}: {:.1} MB in {} samples",
                total as f64 / 1_048_576.0,
                ranked.iter().map(|(_, (n, _))| n).sum::<u64>()
            );
            for (site, (samples, bytes)) in ranked.iter().take(25) {
                eprintln!(
                    "[live] {:>9.1} MB {:>5.1}% {samples:>6}   {site}",
                    *bytes as f64 / 1_048_576.0,
                    *bytes as f64 * 100.0 / total.max(1) as f64
                );
            }
            REPORTING.store(false, Relaxed);
        }
    }
}

#[cfg(feature = "alloc-profile")]
#[global_allocator]
static ALLOCATOR: counting::Counting = counting::Counting;

/// mimalloc's `mi_option_destroy_on_exit`, after `max_segment_reclaim` in `mimalloc.h`. The Rust
/// binding does not name it.
const DESTROY_ON_EXIT: libmimalloc_sys::mi_option_t = 22;

/// Leaves mimalloc's heaps to the system at exit.
///
/// mimalloc's teardown deletes the keys each thread finds its heap under, so a helper thread still
/// allocating at exit would abort.
pub(crate) fn keep_at_exit() {
    // SAFETY: `mi_option_set` takes a known option and a value, and `main` calls this before any
    // other thread runs, as its lack of thread safety asks.
    unsafe { libmimalloc_sys::mi_option_set(DESTROY_ON_EXIT, 2) };
}

/// The shell's allocator. It is set here rather than in the engine, so a host keeps its own.
#[cfg(not(feature = "alloc-profile"))]
#[global_allocator]
static ALLOCATOR: Mi = Mi;

/// mimalloc through its plain entry points.
///
/// The `mimalloc` crate sends everything through `mi_malloc_aligned`, though most allocations need
/// only natural alignment. Above [`NATURAL`] it still does.
#[cfg_attr(
    feature = "alloc-profile",
    expect(
        dead_code,
        reason = "with `alloc-profile` the global allocator is the counting one, over the system's"
    )
)]
struct Mi;

/// The alignment mimalloc gives every block unasked.
///
/// Not `MI_MAX_ALIGN_SIZE`, since `mi_malloc_is_naturally_aligned` refuses an alignment larger than
/// the size.
#[cfg_attr(
    feature = "alloc-profile",
    expect(
        dead_code,
        reason = "with `alloc-profile` the global allocator is the counting one, over the system's"
    )
)]
const NATURAL: usize = 8;

// SAFETY: every method forwards to mimalloc's matching entry point with the same size, alignment
// and pointer it was given. `mi_malloc` is documented to return memory aligned to
// `MI_MAX_ALIGN_SIZE`, which is why it may answer for any alignment up to `NATURAL`, and `mi_free`
// accepts a pointer from any of them.
unsafe impl core::alloc::GlobalAlloc for Mi {
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn alloc(&self, layout: core::alloc::Layout) -> *mut u8 {
        // SAFETY: as the impl.
        unsafe {
            if layout.align() <= NATURAL {
                libmimalloc_sys::mi_malloc(layout.size()).cast()
            } else {
                libmimalloc_sys::mi_malloc_aligned(layout.size(), layout.align()).cast()
            }
        }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn alloc_zeroed(&self, layout: core::alloc::Layout) -> *mut u8 {
        // SAFETY: as the impl.
        unsafe {
            if layout.align() <= NATURAL {
                libmimalloc_sys::mi_zalloc(layout.size()).cast()
            } else {
                libmimalloc_sys::mi_zalloc_aligned(layout.size(), layout.align()).cast()
            }
        }
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, _layout: core::alloc::Layout) {
        // SAFETY: as the impl.
        unsafe { libmimalloc_sys::mi_free(ptr.cast()) }
    }

    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    unsafe fn realloc(
        &self,
        ptr: *mut u8,
        layout: core::alloc::Layout,
        new_size: usize,
    ) -> *mut u8 {
        // SAFETY: as the impl.
        unsafe {
            if layout.align() <= NATURAL {
                libmimalloc_sys::mi_realloc(ptr.cast(), new_size).cast()
            } else {
                libmimalloc_sys::mi_realloc_aligned(ptr.cast(), new_size, layout.align()).cast()
            }
        }
    }
}
