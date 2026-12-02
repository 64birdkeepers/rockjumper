// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What an engine asks of the system once it is made.
//!
//! The list a sandbox's rules are written from. On the closed way ([`Engine::embedded`]) an
//! engine reads no file, environment variable or registry key once made, and asks only for memory,
//! threads, the clock and randomness.
//!
//! [`Engine::embedded`]: crate::Engine::embedded

/// The system calls an engine makes on Linux, by name and this machine's number.
///
/// What a seccomp filter must allow it, besides what the host itself needs.
#[cfg(target_os = "linux")]
pub const SYSCALLS: &[(&str, libc::c_long)] = &[
    // Memory, the cages and the slabs reserved, committed, given back. The allocator's own blocks.
    // Pages made executable and back for code (W^X).
    ("mmap", libc::SYS_mmap),
    ("munmap", libc::SYS_munmap),
    ("mprotect", libc::SYS_mprotect),
    ("madvise", libc::SYS_madvise),
    ("mremap", libc::SYS_mremap),
    ("brk", libc::SYS_brk),
    // Threads, the collector's helpers and the compiler's workers, started and stopped, and the
    // locks between them. `clone` where a kernel older than 5.3 has no `clone3`.
    ("clone", libc::SYS_clone),
    ("clone3", libc::SYS_clone3),
    ("futex", libc::SYS_futex),
    ("set_robust_list", libc::SYS_set_robust_list),
    ("rseq", libc::SYS_rseq),
    ("rt_sigprocmask", libc::SYS_rt_sigprocmask),
    // The first thread a process starts besides its main one, glibc puts its handler for the signal
    // that carries `setuid` to every thread in place then (`late_init`).
    ("rt_sigaction", libc::SYS_rt_sigaction),
    ("sigaltstack", libc::SYS_sigaltstack),
    ("prctl", libc::SYS_prctl),
    // A thread's own stack, asked the first time it recurses, glibc's `pthread_getattr_np` reads
    // the thread's affinity with it.
    ("sched_getaffinity", libc::SYS_sched_getaffinity),
    // A thread the engine starts takes the nice value of the thread that starts it (`os::class`).
    ("getpriority", libc::SYS_getpriority),
    ("setpriority", libc::SYS_setpriority),
    ("gettid", libc::SYS_gettid),
    ("exit", libc::SYS_exit),
    // The clock, read without a call where the vDSO answers, and waiting on it, which glibc's
    // `nanosleep` does with `clock_nanosleep`.
    ("clock_gettime", libc::SYS_clock_gettime),
    ("clock_nanosleep", libc::SYS_clock_nanosleep),
    // `Math.random`'s seed and the hash seeds.
    ("getrandom", libc::SYS_getrandom),
];
