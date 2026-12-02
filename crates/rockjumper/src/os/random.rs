// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Randomness only the system has, the seed of an engine's `Math.random`.
//!
//! The sequence is `xorshift128+` ([`Engine::seed_random`], `--random-seed`), whose seed a
//! page can read back. So the seed is sixteen bytes from the system, `getentropy` or `ProcessPrng`,
//! at the first `Math.random()` of an engine the host has not seeded.
//!
//! [`Engine::seed_random`]: crate::Engine::seed_random

/// Two words of randomness from the system, or `None` where it would not say.
///
/// A caller that has nothing else to seed with has to carry on without it. [`Engine`] falls
/// back to the clock, which is a guessable seed and no worse than refusing to run.
///
/// [`Engine`]: crate::Engine
#[must_use]
pub(crate) fn words() -> Option<[u64; 2]> {
    let mut bytes = [0u8; 16];
    system::fill(&mut bytes).then(|| {
        let (first, second) = bytes.split_at(8);
        [
            u64::from_le_bytes(first.try_into().expect("eight bytes")),
            u64::from_le_bytes(second.try_into().expect("eight bytes")),
        ]
    })
}

/// A hash seed drawn from the system's randomness and the clock, mixed.
///
/// Where the configuration fixes none (`host::Config::hash_seed`), for the hashes of strings' text.
#[must_use]
pub(crate) fn hash_seed() -> u64 {
    words().map_or_else(
        || {
            let clock = u64::try_from(crate::os::time::wall_nanos()).unwrap_or(0);
            clock.wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(29)
        },
        |[first, _]| first,
    )
}

/// The seed of the tables keyed by property ids (`heap::shape`), drawn once per process.
///
/// A page can arrange ids, so an unseeded table would collide the same way in every run.
#[must_use]
pub(crate) fn process_seed() -> u64 {
    *PROCESS_SEED.get_or_init(hash_seed)
}

/// The process's seed of the layouts' tables, once drawn or set.
static PROCESS_SEED: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// Fixes the process's seed.
///
/// Only before anything drew it, as a table could not find its keys under another.
pub(crate) fn set_process_seed(seed: u64) -> bool {
    PROCESS_SEED.set(seed).is_ok()
}

/// A hasher starting at the process's seed ([`process_seed`]), `rustc-hash`'s.
///
/// As fast as the unseeded one and no larger in a map.
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Seeded;

impl std::hash::BuildHasher for Seeded {
    type Hasher = rustc_hash::FxHasher;

    #[inline]
    fn build_hasher(&self) -> rustc_hash::FxHasher {
        rustc_hash::FxHasher::with_seed(process_seed() as usize)
    }
}

#[cfg(all(any(target_os = "macos", target_os = "linux"), not(miri)))]
mod system {
    pub(super) fn fill(bytes: &mut [u8; 16]) -> bool {
        // SAFETY: sixteen bytes of a buffer this call owns, which is the most `getentropy` takes
        // (its limit is 256). It answers zero or -1 and writes nothing else.
        unsafe { libc::getentropy(bytes.as_mut_ptr().cast(), bytes.len()) == 0 }
    }
}

#[cfg(all(windows, not(miri)))]
mod system {
    pub(super) fn fill(bytes: &mut [u8; 16]) -> bool {
        // SAFETY: fills sixteen bytes of a buffer this call owns. `ProcessPrng` is the documented
        // way for a process to draw from the system's generator and never fails.
        unsafe {
            windows_sys::Win32::Security::Cryptography::ProcessPrng(bytes.as_mut_ptr(), bytes.len())
                != 0
        }
    }
}

/// WASI's generator, `random_get` of its first preview, the import std draws its own keys from.
#[cfg(all(target_os = "wasi", target_env = "p1", not(miri)))]
mod system {
    #[link(wasm_import_module = "wasi_snapshot_preview1")]
    unsafe extern "C" {
        fn random_get(buffer: *mut u8, length: usize) -> u16;
    }

    pub(super) fn fill(bytes: &mut [u8; 16]) -> bool {
        // SAFETY: fills sixteen bytes of a buffer this call owns. Zero is WASI's success.
        unsafe { random_get(bytes.as_mut_ptr(), bytes.len()) == 0 }
    }
}

/// `wasm32-unknown-unknown` has no system to ask.
///
/// The host hands over a generator with [`set_entropy_source`], else the clock is the seed.
#[cfg(all(target_family = "wasm", target_os = "unknown", not(miri)))]
mod system {
    pub(super) fn fill(bytes: &mut [u8; 16]) -> bool {
        super::ENTROPY.get().is_some_and(|fill| fill(bytes))
    }
}

/// The host's generator, once handed over.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
static ENTROPY: std::sync::OnceLock<fn(&mut [u8]) -> bool> = std::sync::OnceLock::new();

/// Hands the engine the host's generator on `wasm32-unknown-unknown`.
///
/// It fills the bytes it is given and says whether it could, as `crypto.getRandomValues`. `false`
/// where one was handed over already.
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
pub fn set_entropy_source(fill: fn(&mut [u8]) -> bool) -> bool {
    ENTROPY.set(fill).is_ok()
}

#[cfg(any(
    miri,
    not(any(
        target_os = "macos",
        target_os = "linux",
        windows,
        all(target_os = "wasi", target_env = "p1"),
        all(target_family = "wasm", target_os = "unknown")
    ))
))]
mod system {
    pub(super) const fn fill(_bytes: &mut [u8; 16]) -> bool {
        false
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg_attr(miri, ignore = "Miri has no system generator to ask")]
    fn two_hash_seeds_are_not_the_same() {
        assert_ne!(super::hash_seed(), super::hash_seed());
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no system generator to ask")]
    fn the_layouts_hasher_starts_from_the_process_seed() {
        use std::hash::BuildHasher;
        let seeded = super::Seeded.hash_one(42_u32);
        assert_eq!(seeded, super::Seeded.hash_one(42_u32));
        assert_eq!(super::process_seed(), super::process_seed());
        assert_ne!(seeded, rustc_hash::FxBuildHasher.hash_one(42_u32));
    }

    /// A seed set before the first table is the process's, one set after refused.
    ///
    /// In a child, this binary again, since the seed is the process's.
    #[test]
    #[cfg_attr(miri, ignore = "Miri starts no child")]
    fn a_seed_set_before_the_first_table_is_the_processs() {
        use std::hash::{BuildHasher, Hash, Hasher};
        if std::env::var_os("ROCKJUMPER_TEST_SEED_CHILD").is_none() {
            let done =
                std::process::Command::new(std::env::current_exe().expect("this test binary"))
                    .args([
                        "--exact",
                        "os::random::tests::a_seed_set_before_the_first_table_is_the_processs",
                        "--nocapture",
                    ])
                    .env("ROCKJUMPER_TEST_SEED_CHILD", "1")
                    .output()
                    .expect("the child runs");
            let said = String::from_utf8_lossy(&done.stdout);
            assert!(
                done.status.success() && said.contains("1 passed"),
                "{said}{}",
                String::from_utf8_lossy(&done.stderr)
            );
            return;
        }
        assert!(
            crate::host::set_layout_hash_seed(0x5eed),
            "the seed was drawn before anything asked"
        );
        assert_eq!(super::process_seed(), 0x5eed);
        let mut expected = rustc_hash::FxHasher::with_seed(0x5eed);
        42_u32.hash(&mut expected);
        assert_eq!(super::Seeded.hash_one(42_u32), expected.finish());
        let mut engine = crate::Engine::new();
        assert_eq!(
            engine
                .eval_to_string("({ a: 1, b: 2 }).b")
                .expect("it runs"),
            "2"
        );
        assert!(
            !crate::host::set_layout_hash_seed(1),
            "a second seed was taken"
        );
        assert_eq!(super::process_seed(), 0x5eed);
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no system generator to ask")]
    fn the_system_gives_two_words_that_are_not_the_same_twice() {
        let first = super::words().expect("the system has a generator");
        let second = super::words().expect("the system has a generator");
        assert_ne!(first, second);
        assert_ne!(first, [0; 2]);
        assert_ne!(second, [0; 2]);
    }
}
