// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The scheduling class of the engine's threads and the host's process.
//!
//! A thread the engine starts takes its starter's class, since macOS and Windows start threads at
//! the ordinary level, and on Linux it inherits the nice value. On macOS the process also takes the
//! foreground application's role.

/// The thread types every platform's service level is read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ThreadType {
    /// Nothing waits on it, `BACKGROUND` on macOS, nice 10 on Linux, background mode on Windows.
    Background,
    /// Wanted, but not waited on, `UTILITY`, nice 2, `BELOW_NORMAL`.
    Utility,
    /// An ordinary thread, `USER_INITIATED`, nice 0, `NORMAL`.
    Default,
    /// A thread a person or a frame waits on, a tab's or a shell's engine.
    ///
    /// `USER_INTERACTIVE`, nice −8 where allowed, `ABOVE_NORMAL`.
    Presentation,
}

/// A thread's class at the platform's level, as [`thread_class`](current) reads it.
///
/// A `QoS` class on macOS, a nice value on Linux, a priority on Windows. None elsewhere.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Class(Option<i32>);

#[cfg(all(target_os = "macos", not(miri)))]
unsafe extern "C" {
    fn qos_class_self() -> u32;
    fn pthread_set_qos_class_self_np(class: u32, relative_priority: i32) -> i32;
    static mach_task_self_: u32;
    fn task_policy_set(task: u32, flavor: i32, policy: *const i32, count: u32) -> i32;
}

/// The class a thread of this type runs at.
#[must_use]
pub(crate) fn of(kind: ThreadType) -> Class {
    #[cfg(all(target_os = "macos", not(miri)))]
    {
        Class(Some(match kind {
            ThreadType::Background => 0x09,
            ThreadType::Utility => 0x11,
            ThreadType::Default => 0x19,
            ThreadType::Presentation => 0x21,
        }))
    }
    #[cfg(all(target_os = "linux", not(miri)))]
    {
        Class(Some(match kind {
            ThreadType::Background => 10,
            ThreadType::Utility => 2,
            ThreadType::Default => 0,
            ThreadType::Presentation => -8,
        }))
    }
    #[cfg(all(windows, not(miri)))]
    {
        use windows_sys::Win32::System::Threading as w;
        Class(Some(match kind {
            ThreadType::Background => w::THREAD_MODE_BACKGROUND_BEGIN,
            ThreadType::Utility => w::THREAD_PRIORITY_BELOW_NORMAL,
            ThreadType::Default => w::THREAD_PRIORITY_NORMAL,
            ThreadType::Presentation => w::THREAD_PRIORITY_ABOVE_NORMAL,
        }))
    }
    #[cfg(any(miri, not(any(target_os = "macos", target_os = "linux", windows))))]
    {
        let _ = kind;
        Class(None)
    }
}

/// The class of a thread a person waits on ([`ThreadType::Presentation`]).
#[must_use]
pub fn interactive() -> Class {
    of(ThreadType::Presentation)
}

/// The calling thread's class.
#[must_use]
#[cfg_attr(
    any(target_os = "linux", windows),
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )
)]
pub fn current() -> Class {
    #[cfg(all(target_os = "macos", not(miri)))]
    {
        // SAFETY: reads the calling thread's own class.
        let class = unsafe { qos_class_self() };
        Class((class != 0).then_some(class as i32))
    }
    #[cfg(all(target_os = "linux", not(miri)))]
    {
        // SAFETY: reads the calling thread's own nice value, on Linux it is the thread's.
        Class(Some(unsafe {
            libc::getpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t)
        }))
    }
    #[cfg(all(windows, not(miri)))]
    {
        use windows_sys::Win32::System::Threading as w;
        // `THREAD_PRIORITY_ERROR_RETURN`, which `windows-sys` keeps in a module the engine does not
        // otherwise take.
        const FAILED: i32 = i32::MAX;
        // SAFETY: the calling thread's own pseudo-handle.
        let priority = unsafe { w::GetThreadPriority(w::GetCurrentThread()) };
        Class((priority != FAILED).then_some(priority))
    }
    #[cfg(any(miri, not(any(target_os = "macos", target_os = "linux", windows))))]
    {
        Class(None)
    }
}

impl Class {
    /// Puts the calling thread at this class.
    ///
    /// The first thing an engine thread does, with its starter's class. A class the system will not
    /// give leaves the thread as it was.
    #[cfg_attr(
        any(target_os = "linux", windows),
        expect(
            clippy::multiple_unsafe_ops_per_block,
            reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
        )
    )]
    pub fn adopt(self) {
        let Some(level) = self.0 else { return };
        #[cfg(all(target_os = "macos", not(miri)))]
        {
            // SAFETY: sets the calling thread's own class.
            let _ = unsafe { pthread_set_qos_class_self_np(level as u32, 0) };
        }
        #[cfg(all(target_os = "linux", not(miri)))]
        {
            // SAFETY: sets the calling thread's own nice value.
            let _ = unsafe {
                libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, level)
            };
        }
        #[cfg(all(windows, not(miri)))]
        {
            use windows_sys::Win32::System::Threading as w;
            // SAFETY: the calling thread's own pseudo-handle. Background mode lowers what the
            // thread does to memory and disk. Its CPU priority, in a process that is not itself in
            // background mode, only the lowest priority lowers too.
            unsafe {
                let thread = w::GetCurrentThread();
                if level == w::THREAD_MODE_BACKGROUND_BEGIN {
                    let _ = w::SetThreadPriority(thread, w::THREAD_MODE_BACKGROUND_BEGIN);
                    let _ = w::SetThreadPriority(thread, w::THREAD_PRIORITY_LOWEST);
                } else {
                    let _ = w::SetThreadPriority(thread, level);
                }
            }
        }
        #[cfg(any(miri, not(any(target_os = "macos", target_os = "linux", windows))))]
        let _ = level;
    }
}

/// The role of a process with the scheduler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// What a person is looking at, as a visible tab or a running shell.
    ///
    /// The foreground role on macOS, above normal without power throttling on Windows.
    Foreground,
    /// Nothing a person is looking at, the background role on macOS.
    ///
    /// On Windows the idle class with power throttling.
    Background,
}

/// Puts the calling process in a role, the host's to call as visibility changes.
///
/// A role the system will not give leaves it as it was. On Linux each thread's nice value is the
/// role, set by [`Class::adopt`].
#[cfg_attr(
    windows,
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )
)]
pub(crate) fn set_role(role: Role) {
    #[cfg(all(target_os = "macos", not(miri)))]
    {
        const TASK_CATEGORY_POLICY: i32 = 1;
        const TASK_FOREGROUND_APPLICATION: i32 = 1;
        const TASK_BACKGROUND_APPLICATION: i32 = 2;
        let held = match role {
            Role::Foreground => TASK_FOREGROUND_APPLICATION,
            Role::Background => TASK_BACKGROUND_APPLICATION,
        };
        // SAFETY: the process's own task port, and a one-word `task_category_policy`.
        let _ =
            unsafe { task_policy_set(mach_task_self_, TASK_CATEGORY_POLICY, &raw const held, 1) };
    }
    #[cfg(all(windows, not(miri)))]
    {
        use windows_sys::Win32::System::Threading as w;
        let (class, throttled) = match role {
            Role::Foreground => (w::ABOVE_NORMAL_PRIORITY_CLASS, 0),
            Role::Background => (
                w::IDLE_PRIORITY_CLASS,
                w::PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            ),
        };
        let state = w::PROCESS_POWER_THROTTLING_STATE {
            Version: w::PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: w::PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: throttled,
        };
        // SAFETY: the calling process's own pseudo-handle, and a state of the size it is said to
        // be. A system before Windows 10 1709 refuses the throttling and keeps the class.
        unsafe {
            let process = w::GetCurrentProcess();
            let _ = w::SetPriorityClass(process, class);
            let _ = w::SetProcessInformation(
                process,
                w::ProcessPowerThrottling,
                (&raw const state).cast(),
                size_of::<w::PROCESS_POWER_THROTTLING_STATE>() as u32,
            );
        }
    }
    #[cfg(any(miri, not(any(target_os = "macos", windows))))]
    let _ = role;
}

/// Puts the calling process in the foreground role.
pub fn foreground() {
    set_role(Role::Foreground);
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(any(target_os = "macos", windows))]
    fn a_started_thread_runs_at_its_starters_class() {
        let wanted = super::of(super::ThreadType::Utility);
        std::thread::spawn(move || {
            wanted.adopt();
            let starter = super::current();
            let started = std::thread::spawn(move || {
                starter.adopt();
                super::current()
            });
            assert_eq!(started.join().expect("the thread"), wanted);
        })
        .join()
        .expect("the starter");
    }

    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux", windows))]
    fn a_thread_lowered_to_a_type_reads_as_it() {
        std::thread::spawn(|| {
            let wanted = super::of(super::ThreadType::Utility);
            wanted.adopt();
            assert_eq!(super::current(), wanted);
        })
        .join()
        .expect("the thread");
    }
}
