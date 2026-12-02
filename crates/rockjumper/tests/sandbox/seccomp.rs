// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A seccomp-bpf filter of the engine's system calls, anything else answered by `SIGSYS`.
//!
//! Shared by `tests/sandbox.rs` and the test262 runner (`TEST262_SECCOMP`). An `openat` is refused
//! with `EACCES` and its path noted ([`refused_opens`]), and any other call outside
//! [`rockjumper::host::sandbox::SYSCALLS`] ends the process. It is twenty instructions of classic
//! BPF, written out.

use std::sync::atomic::{AtomicUsize, Ordering};

/// `AUDIT_ARCH_*` of the machine, since a filter's numbers differ by architecture.
///
/// A call from another architecture is refused outright.
#[cfg(target_arch = "aarch64")]
const ARCH: u32 = 0xc000_00b7;
#[cfg(target_arch = "x86_64")]
const ARCH: u32 = 0xc000_003e;

const BPF_LD_W_ABS: u16 = 0x20;
const BPF_JEQ_K: u16 = 0x15;
const BPF_RET_K: u16 = 0x06;
const SECCOMP_RET_ALLOW: u32 = 0x7fff_0000;
const SECCOMP_RET_TRAP: u32 = 0x0003_0000;
const SECCOMP_RET_KILL_PROCESS: u32 = 0x8000_0000;
const SECCOMP_SET_MODE_FILTER: libc::c_ulong = 1;
const SECCOMP_FILTER_FLAG_TSYNC: libc::c_ulong = 1;

/// Where `seccomp_data` keeps the call's number and the architecture.
const NR: u32 = 0;
const ARCH_AT: u32 = 4;

/// The paths files were refused at, fixed buffers the handler copies into without allocating.
const KEPT: usize = 16;
const PATH: usize = 256;
static REFUSED: [[std::sync::atomic::AtomicU8; PATH]; KEPT] =
    [const { [const { std::sync::atomic::AtomicU8::new(0) }; PATH] }; KEPT];
static REFUSALS: AtomicUsize = AtomicUsize::new(0);

const fn statement(code: u16, k: u32) -> libc::sock_filter {
    libc::sock_filter {
        code,
        jt: 0,
        jf: 0,
        k,
    }
}

/// The interrupted call's arguments and result, in the signal's saved registers.
///
/// # Safety
/// `context` is the `ucontext_t` the kernel handed a `SIGSYS` handler, alive for the handler's run.
#[cfg(target_arch = "aarch64")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn registers(context: *mut libc::c_void) -> (*const u8, *mut u64) {
    let context = context.cast::<libc::ucontext_t>();
    // SAFETY: the kernel's `ucontext_t` for this signal (the caller's).
    unsafe {
        (
            (*context).uc_mcontext.regs[1] as *const u8,
            &raw mut (*context).uc_mcontext.regs[0],
        )
    }
}

/// As on arm64, from x64's registers.
///
/// # Safety
/// As on arm64.
#[cfg(target_arch = "x86_64")]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn registers(context: *mut libc::c_void) -> (*const u8, *mut u64) {
    let context = context.cast::<libc::ucontext_t>();
    // SAFETY: the kernel's `ucontext_t` for this signal (the caller's).
    unsafe {
        let registers = &raw mut (*context).uc_mcontext.gregs;
        (
            (*registers)[libc::REG_RSI as usize] as *const u8,
            (&raw mut (*registers)[libc::REG_RAX as usize]).cast::<u64>(),
        )
    }
}

/// A call without a rule, an opened file refused with `EACCES`, its path kept.
///
/// Anything else is reported by number and the process ends, using only loads, stores, a `write`
/// and an `_exit` in the signal.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
extern "C" fn refused(_: libc::c_int, info: *mut libc::siginfo_t, context: *mut libc::c_void) {
    // SAFETY: the kernel's `siginfo_t` for a `SIGSYS` the filter raised, whose `_sigsys._syscall`
    // is the int twenty-four bytes in.
    let number = unsafe {
        info.cast::<u8>()
            .add(24)
            .cast::<libc::c_int>()
            .read_unaligned()
    };
    if libc::c_long::from(number) == libc::SYS_openat {
        // SAFETY: the saved registers of the call the signal interrupted. Its path is a string the
        // caller handed the kernel, read up to its end or the buffer's.
        unsafe {
            let (path, result) = registers(context);
            let slot = REFUSALS.fetch_add(1, Ordering::Relaxed);
            if let Some(kept) = REFUSED.get(slot) {
                for (at, byte) in kept.iter().enumerate().take(PATH - 1) {
                    let read = path.add(at).read();
                    byte.store(read, Ordering::Relaxed);
                    if read == 0 {
                        break;
                    }
                }
            }
            *result = (-libc::c_long::from(libc::EACCES)) as u64;
        }
        return;
    }
    let mut text = *b"seccomp refused system call      \n";
    let mut at = text.len() - 2;
    let mut left = number.unsigned_abs();
    loop {
        text[at] = b'0' + (left % 10) as u8;
        left /= 10;
        if left == 0 || at == 29 {
            break;
        }
        at -= 1;
    }
    // SAFETY: async-signal-safe calls on a buffer this frame owns.
    unsafe {
        libc::write(2, text.as_ptr().cast(), text.len());
        libc::_exit(99);
    }
}

/// The files something in the process tried to open behind the filter, refused, their paths.
pub(crate) fn refused_opens() -> Vec<String> {
    let count = REFUSALS.load(Ordering::Relaxed).min(KEPT);
    REFUSED[..count]
        .iter()
        .map(|kept| {
            let bytes: Vec<u8> = kept
                .iter()
                .map(|byte| byte.load(Ordering::Relaxed))
                .take_while(|&byte| byte != 0)
                .collect();
            String::from_utf8_lossy(&bytes).into_owned()
        })
        .collect()
}

/// Installs the filter on every thread, allowing the engine's calls and `also` only.
///
/// Answers whether it is in place.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn install(also: &[libc::c_long]) -> bool {
    let mut allowed: Vec<libc::c_long> = rockjumper::host::sandbox::SYSCALLS
        .iter()
        .map(|&(_, number)| number)
        .collect();
    allowed.extend_from_slice(also);
    // The handler's own way out, a refused call is reported through these.
    allowed.extend_from_slice(&[
        libc::SYS_write,
        libc::SYS_exit_group,
        libc::SYS_rt_sigreturn,
    ]);
    allowed.sort_unstable();
    allowed.dedup();
    let count = allowed.len();
    assert!(
        count < 250,
        "a jump in classic BPF reaches 255 instructions"
    );
    let mut program = vec![
        statement(BPF_LD_W_ABS, ARCH_AT),
        libc::sock_filter {
            code: BPF_JEQ_K,
            jt: 1,
            jf: 0,
            k: ARCH,
        },
        statement(BPF_RET_K, SECCOMP_RET_KILL_PROCESS),
        statement(BPF_LD_W_ABS, NR),
    ];
    for (at, &number) in allowed.iter().enumerate() {
        // Past the calls still to compare and the refusal, to the allowance.
        let jump = u8::try_from(count - at).expect("fewer than 255 calls");
        program.push(libc::sock_filter {
            code: BPF_JEQ_K,
            jt: jump,
            jf: 0,
            k: number as u32,
        });
    }
    program.push(statement(BPF_RET_K, SECCOMP_RET_TRAP));
    program.push(statement(BPF_RET_K, SECCOMP_RET_ALLOW));
    let filter = libc::sock_fprog {
        len: u16::try_from(program.len()).expect("a short program"),
        filter: program.as_mut_ptr(),
    };
    // SAFETY: a handler installed for SIGSYS before anything can raise one, then the documented
    // calls with a program that outlives them (the kernel copies it).
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = refused as *const () as usize;
        action.sa_flags = libc::SA_SIGINFO;
        libc::sigemptyset(&raw mut action.sa_mask);
        if libc::sigaction(libc::SIGSYS, &raw const action, std::ptr::null_mut()) != 0 {
            return false;
        }
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0 {
            return false;
        }
        libc::syscall(
            libc::SYS_seccomp,
            SECCOMP_SET_MODE_FILTER,
            SECCOMP_FILTER_FLAG_TSYNC,
            &raw const filter,
        ) == 0
    }
}
