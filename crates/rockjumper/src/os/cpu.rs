// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Whether the processor has what the build was compiled for.
//!
//! A processor without an enabled target feature ends the process with an illegal instruction
//! wherever its first use falls. Asked are the features of instructions a compiler or a crate's
//! `cfg` picks, not those of system state only an explicit instruction reaches, nor any the system
//! cannot say.

/// Calls `each` with every feature the build was compiled with that the processor lacks, by the
/// compiler's names.
///
/// Straight code, a test and a call for each feature and no table or loop, so the compiler finds
/// nothing in it to write in the vector or bit instructions being asked about, and nothing is
/// allocated, so it can run before anything else has.
pub(crate) fn missing(mut each: impl FnMut(&'static str)) {
    if translated() {
        return;
    }
    features(&mut each);
}

/// Hands `name` to `each` where the build has it and the processor does not.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", test))]
#[inline(always)]
fn ask(
    each: &mut impl FnMut(&'static str),
    name: &'static str,
    built: bool,
    present: impl FnOnce() -> bool,
) {
    if built && !present() {
        each(name);
    }
}

// std's `is_*_feature_detected!` answers yes without asking for a feature the build enables, so
// arm64's processor is asked through the functions behind them.
#[cfg(target_arch = "aarch64")]
extern crate std_detect;

/// Each feature asked where the build has it.
#[cfg(target_arch = "aarch64")]
macro_rules! asked {
    ($each:ident: $($function:ident: $name:literal),* $(,)?) => {{
        use std_detect::detect::__is_feature_detected as detected;
        $(ask($each, $name, cfg!(target_feature = $name), detected::$function);)*
    }};
}

/// x86-64's, asked of `cpuid` here, as std's answers come through a cache whose reading a wider
/// build compiles in the very instructions being asked about (`shrx` for a 128-bit shift).
#[cfg(target_arch = "x86_64")]
fn features(each: &mut impl FnMut(&'static str)) {
    use std::arch::x86_64::{__cpuid, __cpuid_count, CpuidResult};
    let none = CpuidResult {
        eax: 0,
        ebx: 0,
        ecx: 0,
        edx: 0,
    };
    let one = __cpuid(1);
    let seven = if __cpuid(0).eax >= 7 {
        __cpuid_count(7, 0)
    } else {
        none
    };
    let extended = if __cpuid(0x8000_0000).eax >= 0x8000_0001 {
        __cpuid(0x8000_0001)
    } else {
        none
    };
    // The vector registers' state the system saves on a switch, `xcr0`'s, without which the
    // instructions fault. macOS turns AVX-512's on at its first use.
    let xcr0 = if bit(one.ecx, 27) {
        // SAFETY: `xgetbv` exists where `cpuid` says the system has turned it on (`osxsave`).
        unsafe { std::arch::x86_64::_xgetbv(0) }
    } else {
        0
    };
    let avx = bit64(xcr0, 1) && bit64(xcr0, 2);
    let avx512 = avx
        && (cfg!(target_vendor = "apple") || bit64(xcr0, 5) && bit64(xcr0, 6) && bit64(xcr0, 7));
    macro_rules! bits {
        ($($name:literal: $present:expr),* $(,)?) => {
            $(ask(each, $name, cfg!(target_feature = $name), || $present);)*
        };
    }
    bits![
        "sse3": bit(one.ecx, 0),
        "pclmulqdq": bit(one.ecx, 1),
        "ssse3": bit(one.ecx, 9),
        "fma": avx && bit(one.ecx, 12),
        "cmpxchg16b": bit(one.ecx, 13),
        "sse4.1": bit(one.ecx, 19),
        "sse4.2": bit(one.ecx, 20),
        "movbe": bit(one.ecx, 22),
        "popcnt": bit(one.ecx, 23),
        "aes": bit(one.ecx, 25),
        "avx": avx && bit(one.ecx, 28),
        "f16c": avx && bit(one.ecx, 29),
        "bmi1": bit(seven.ebx, 3),
        "avx2": avx && bit(seven.ebx, 5),
        "bmi2": bit(seven.ebx, 8),
        "avx512f": avx512 && bit(seven.ebx, 16),
        "avx512dq": avx512 && bit(seven.ebx, 17),
        "adx": bit(seven.ebx, 19),
        "avx512cd": avx512 && bit(seven.ebx, 28),
        "sha": bit(seven.ebx, 29),
        "avx512bw": avx512 && bit(seven.ebx, 30),
        "avx512vl": avx512 && bit(seven.ebx, 31),
        "lahfsahf": bit(extended.ecx, 0),
        "lzcnt": bit(extended.ecx, 5),
    ];
}

/// Whether bit `at` of `word` is set, the word seen anew at each test, so that the compiler cannot
/// join tests into one of a mask, which a build with BMI writes in `andn`.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn bit(word: u32, at: u32) -> bool {
    std::hint::black_box(word) & (1 << at) != 0
}

/// [`bit`] of a 64-bit word.
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn bit64(word: u64, at: u32) -> bool {
    std::hint::black_box(word) & (1 << at) != 0
}

/// arm64's, as far as Windows says them (`IsProcessorFeaturePresent`). It answers no for SHA3,
/// LSE2, FP16, BF16 and I8MM on processors that have them, so those are not asked.
#[cfg(all(target_arch = "aarch64", windows))]
fn features(each: &mut impl FnMut(&'static str)) {
    asked![each:
        aes: "aes", sha2: "sha2", crc: "crc", lse: "lse", rdm: "rdm", rcpc: "rcpc",
        dotprod: "dotprod", jsconv: "jsconv",
    ];
}

/// arm64's, as far as Apple's systems say them (`hw.optional.arm`).
#[cfg(all(target_arch = "aarch64", target_vendor = "apple"))]
fn features(each: &mut impl FnMut(&'static str)) {
    asked![each:
        aes: "aes", sha2: "sha2", sha3: "sha3", crc: "crc", lse: "lse", lse2: "lse2", rdm: "rdm",
        rcpc: "rcpc", rcpc2: "rcpc2", dotprod: "dotprod", fp16: "fp16", fhm: "fhm", fcma: "fcma",
        jsconv: "jsconv", flagm: "flagm", flagm2: "flagm2", frintts: "frintts", bf16: "bf16",
        i8mm: "i8mm",
    ];
}

/// arm64's, from the hardware capabilities Linux and the BSDs pass.
#[cfg(all(target_arch = "aarch64", not(any(windows, target_vendor = "apple"))))]
fn features(each: &mut impl FnMut(&'static str)) {
    asked![each:
        aes: "aes", sha2: "sha2", sha3: "sha3", sm4: "sm4", crc: "crc", lse: "lse", lse2: "lse2",
        rdm: "rdm", rcpc: "rcpc", rcpc2: "rcpc2", dotprod: "dotprod", fp16: "fp16", fhm: "fhm",
        fcma: "fcma", jsconv: "jsconv", flagm: "flagm", flagm2: "flagm2", frintts: "frintts",
        bf16: "bf16", i8mm: "i8mm", f32mm: "f32mm", f64mm: "f64mm", sve: "sve", sve2: "sve2",
    ];
}

/// Nothing asked elsewhere, WebAssembly's features being its engine's to refuse.
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
fn features(_: &mut impl FnMut(&'static str)) {}

/// Whether Rosetta translates the process. It runs bit instructions (`andn`, `shlx`, `lzcnt`,
/// `movbe`) its `cpuid` does not announce. What it runs is Apple's to say, not `cpuid`'s.
#[cfg(all(target_arch = "x86_64", target_vendor = "apple"))]
fn translated() -> bool {
    let (mut flag, mut size) = (0i32, size_of::<i32>());
    // SAFETY: a terminated name and an `int` of the size given.
    let found = unsafe {
        libc::sysctlbyname(
            c"sysctl.proc_translated".as_ptr(),
            (&raw mut flag).cast(),
            &raw mut size,
            std::ptr::null_mut(),
            0,
        )
    };
    found == 0 && flag == 1
}

#[cfg(not(all(target_arch = "x86_64", target_vendor = "apple")))]
fn translated() -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::{ask, missing};

    #[test]
    fn the_processor_running_the_tests_has_what_they_were_built_with() {
        let mut lacking = Vec::new();
        missing(|name| lacking.push(name));
        assert_eq!(lacking, Vec::<&str>::new());
    }

    #[test]
    fn only_a_feature_built_with_and_not_present_is_missing() {
        let mut lacking = Vec::new();
        let mut each = |name| lacking.push(name);
        ask(&mut each, "a", true, || false);
        ask(&mut each, "b", false, || false);
        ask(&mut each, "c", true, || true);
        ask(&mut each, "d", false, || true);
        assert_eq!(lacking, ["a"]);
    }
}
