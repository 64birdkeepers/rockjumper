// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The collector's helper threads, for parallel marking and sweeping.
//!
//! Started when a collection first lends a phase, parked between collections and gone after
//! [`host::helper_idle_timeout`]. A phase never waits, the lending thread doing any share no
//! helper took. With a host pool (`crate::host::tasks`), a phase is a task at
//! [`TaskPriority::UserBlocking`] instead.
//!
//! [`host::helper_idle_timeout`]: crate::host::helper_idle_timeout
//! [`TaskPriority::UserBlocking`]: crate::host::TaskPriority::UserBlocking

use std::any::Any;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, PoisonError};

/// The helpers and the queue of phases lent to them.
///
/// How many there may be is the process's setting ([`allowed`]), read as each phase is lent.
pub(crate) struct Helpers {
    shared: Arc<Shared>,
}

struct Shared {
    /// The phases with a seat left, oldest first, and the helpers alive, under one lock.
    ///
    /// So a helper leaving for want of work and a lent phase are ordered.
    queue: Mutex<Queue>,
    /// Where an idle helper waits for one.
    wake: Condvar,
}

/// What the helpers' lock guards.
struct Queue {
    jobs: Vec<Arc<Job>>,
    /// The helpers alive, started, and not gone for want of work.
    alive: usize,
    /// How many were ever started, which names the next.
    started: usize,
}

/// One phase lent to the helpers.
struct Job {
    work: Work,
    /// How many more helpers may start it.
    ///
    /// Read and written only under the queue's lock, which the lender closes the phase under.
    seats: AtomicUsize,
    /// The index the next helper to start it takes, the lender's own share is zero.
    next: AtomicUsize,
    /// How many helpers are inside it, and where the lender waits for them.
    inside: Mutex<usize>,
    left: Condvar,
    /// A helper's panic, handed on to the lender.
    panicked: Mutex<Option<Box<dyn Any + Send>>>,
}

/// The work of a phase, its lifetime erased.
///
/// A helper dereferences it only after starting the open phase, and [`Helpers::run`] neither
/// returns nor unwinds until every starter has left.
#[derive(Clone, Copy)]
struct Work(*const (dyn Fn(usize) + Sync + 'static));

// SAFETY: the pointee is `Sync`, and it outlives every use of the pointer on any thread (see the
// type's paragraph).
unsafe impl Send for Work {}
// SAFETY: as above.
unsafe impl Sync for Work {}

/// Takes a lock whoever panicked holding it.
///
/// Every guarded value is a count or list a panic cannot leave half-written.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The helpers of this process, once anything has asked for them.
static HELPERS: OnceLock<Helpers> = OnceLock::new();

/// The helpers of this process, started as phases are lent ([`Helpers::run`]).
///
/// As many as [`allowed`] says.
pub(crate) fn helpers() -> &'static Helpers {
    HELPERS.get_or_init(|| {
        let shared = Arc::new(Shared {
            queue: Mutex::new(Queue {
                jobs: Vec::new(),
                alive: 0,
                started: 0,
            }),
            wake: Condvar::new(),
        });
        Helpers { shared }
    })
}

/// The most helpers the host allows ([`host::set_collector_threads`]).
///
/// `usize::MAX` while it has said nothing.
///
/// [`host::set_collector_threads`]: crate::host::set_collector_threads
static ALLOWED: AtomicUsize = AtomicUsize::new(usize::MAX);

/// The most a host may allow, since more than a machine's cores helps no phase.
pub(crate) const MOST_HELPERS: usize = 64;

/// How many helpers a phase may be lent to.
///
/// The host's allowance (the shell's `ROCKJUMPER_GC_THREADS`), else every core but one, at most
/// seven.
pub(crate) fn allowed() -> usize {
    match ALLOWED.load(Ordering::Relaxed) {
        usize::MAX => {
            static CORES: OnceLock<usize> = OnceLock::new();
            *CORES.get_or_init(|| helpers_for(cores(), None))
        }
        threads => threads,
    }
}

/// How many helpers a short phase is lent to, on the fastest cores alone where they differ.
///
/// [`threads`] where a host sets the helpers or runs them, else every fastest core but one, at most
/// seven ([`crate::os::cores`]). A phase ends when its slowest thread does, and a short one is done
/// before a helper on a slower core has walked what it took.
pub(crate) fn fastest_threads() -> usize {
    if crate::host::tasks::runner().is_some() || ALLOWED.load(Ordering::Relaxed) != usize::MAX {
        return threads();
    }
    fastest_default()
}

/// [`fastest_threads`] where no host has said, asked of the system once (`os::ask_ahead`).
pub(crate) fn fastest_default() -> usize {
    static FASTEST: OnceLock<usize> = OnceLock::new();
    *FASTEST.get_or_init(|| helpers_for(cores(), crate::os::cores::fastest()))
}

/// The cores this process may run on.
fn cores() -> usize {
    std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get)
}

/// The helpers of a machine of `cores`, `fastest` of them the fastest, every core but one at most
/// seven, and only the fastest where named.
///
/// At least [`FASTEST_LEAST`] count, so a machine with a fast core or two, as some phones have,
/// still lends a phase to the next kind.
fn helpers_for(cores: usize, fastest: Option<usize>) -> usize {
    fastest
        .map_or(cores, |fastest| fastest.max(FASTEST_LEAST).min(cores))
        .saturating_sub(1)
        .min(7)
}

/// The fewest cores [`helpers_for`] counts as the fastest kind.
const FASTEST_LEAST: usize = 4;

/// Allows `threads` helpers from the next phase on, at most [`MOST_HELPERS`].
///
/// Those above it go when idle.
pub(crate) fn allow(threads: usize) {
    ALLOWED.store(threads.min(MOST_HELPERS), Ordering::Relaxed);
}

/// How many helper threads are alive.
pub(crate) fn helpers_alive() -> usize {
    HELPERS
        .get()
        .map_or(0, |helpers| lock(&helpers.shared.queue).alive)
}

/// Wakes every waiting helper to wait again by the current idle time.
///
/// Taking the lock first, so one that read the old time is waiting when woken.
pub(crate) fn wake_idle() {
    if let Some(helpers) = HELPERS.get() {
        drop(lock(&helpers.shared.queue));
        helpers.shared.wake.notify_all();
    }
}

/// How many helpers a phase may have.
///
/// The host pool's threads where set, else how many of these threads there may be ([`allowed`]).
pub(crate) fn threads() -> usize {
    crate::host::tasks::runner().map_or_else(allowed, |runner| runner.threads())
}

impl Helpers {
    /// Every helper there may be, alive, restarting those that left, up to `allowed`.
    ///
    /// Under the lock a helper leaves under. Answers how many are alive.
    fn ensure_alive(&self, queue: &mut Queue, allowed: usize) -> usize {
        while queue.alive < allowed {
            let shared = Arc::clone(&self.shared);
            let name = format!("rockjumper-gc-{}", queue.started);
            // At the class of the engine's thread, which waits for it in the pause.
            let class = crate::os::class::current();
            if std::thread::Builder::new()
                .name(name)
                .spawn(move || {
                    class.adopt();
                    serve(&shared);
                })
                .is_err()
            {
                break;
            }
            queue.alive += 1;
            queue.started += 1;
        }
        queue.alive
    }

    /// Runs a phase, `work(index)` on up to `wanted` helpers while `mine` runs here.
    ///
    /// Returns what `mine` did once every helper that started has finished. A helper's panic is
    /// raised again here, after the others have left.
    pub(crate) fn run<R>(
        &self,
        wanted: usize,
        work: &(dyn Fn(usize) + Sync),
        mine: impl FnOnce() -> R,
    ) -> R {
        if let Some(runner) = crate::host::tasks::runner() {
            return run_on(&*runner, wanted, work, mine);
        }
        let allowed = allowed();
        if wanted.min(allowed) == 0 {
            return mine();
        }
        let mut queue = lock(&self.shared.queue);
        let alive = self.ensure_alive(&mut queue, allowed);
        let seats = wanted.min(allowed).min(alive);
        if seats == 0 {
            drop(queue);
            return mine();
        }
        #[expect(
            clippy::transmute_ptr_to_ptr,
            reason = "a cast cannot lengthen a trait object's lifetime"
        )]
        // SAFETY: only the lifetime changes, which `Work`'s paragraph answers for, this function
        // does not return or unwind before every helper that started the work has left it.
        let erased = unsafe {
            std::mem::transmute::<
                *const (dyn Fn(usize) + Sync + '_),
                *const (dyn Fn(usize) + Sync + 'static),
            >(work)
        };
        let job = Arc::new(Job {
            work: Work(erased),
            seats: AtomicUsize::new(seats),
            next: AtomicUsize::new(1),
            inside: Mutex::new(0),
            left: Condvar::new(),
            panicked: Mutex::new(None),
        });
        queue.jobs.push(Arc::clone(&job));
        drop(queue);
        if seats >= alive {
            self.shared.wake.notify_all();
        } else {
            for _ in 0..seats {
                self.shared.wake.notify_one();
            }
        }
        let done = std::panic::catch_unwind(AssertUnwindSafe(mine));
        // Closed, taken off the queue under the lock a helper starts it under, so none starts it
        // from here on.
        {
            let mut queue = lock(&self.shared.queue);
            if let Some(at) = queue
                .jobs
                .iter()
                .position(|queued| Arc::ptr_eq(queued, &job))
            {
                queue.jobs.remove(at);
            }
        }
        let mut inside = lock(&job.inside);
        while *inside > 0 {
            inside = job
                .left
                .wait(inside)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(inside);
        let done = done.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        if let Some(panic) = lock(&job.panicked).take() {
            std::panic::resume_unwind(panic);
        }
        done
    }
}

/// A phase lent to the helpers that its lender does not wait for ([`Helpers::start`]).
///
/// Open until dropped, which closes it and waits for every helper inside to leave.
pub(crate) struct Background {
    job: Arc<Job>,
    _work: Arc<dyn Fn(usize) + Send + Sync>,
    hosted: bool,
}

impl Helpers {
    /// Lends `work` to up to `wanted` helpers and returns at once.
    ///
    /// The marking a cycle does while the program runs (`engine::concurrent`). No share is the
    /// lender's.
    pub(crate) fn start(
        &self,
        wanted: usize,
        work: Arc<dyn Fn(usize) + Send + Sync>,
    ) -> Option<Background> {
        let erased: *const (dyn Fn(usize) + Sync + 'static) =
            Arc::as_ptr(&work) as *const (dyn Fn(usize) + Sync + 'static);
        let job = |seats| {
            Arc::new(Job {
                work: Work(erased),
                seats: AtomicUsize::new(seats),
                next: AtomicUsize::new(1),
                inside: Mutex::new(0),
                left: Condvar::new(),
                panicked: Mutex::new(None),
            })
        };
        if let Some(runner) = crate::host::tasks::runner() {
            let seats = wanted.min(runner.threads());
            if seats == 0 {
                return None;
            }
            let job = job(seats);
            let agent = crate::host::tasks::collecting();
            for _ in 0..seats {
                let job = Arc::clone(&job);
                runner.post(crate::host::Task::new(
                    crate::host::TaskPriority::UserVisible,
                    agent,
                    move || job.help(),
                ));
            }
            return Some(Background {
                job,
                _work: work,
                hosted: true,
            });
        }
        let allowed = allowed();
        let mut queue = lock(&self.shared.queue);
        let alive = if wanted.min(allowed) == 0 {
            0
        } else {
            self.ensure_alive(&mut queue, allowed)
        };
        let seats = wanted.min(allowed).min(alive);
        if seats == 0 {
            return None;
        }
        let job = job(seats);
        queue.jobs.push(Arc::clone(&job));
        drop(queue);
        for _ in 0..seats {
            self.shared.wake.notify_one();
        }
        Some(Background {
            job,
            _work: work,
            hosted: false,
        })
    }
}

impl Drop for Background {
    fn drop(&mut self) {
        // Closed under the lock a helper or a task takes its seat under, none starts the work from
        // here on, and the ones inside it are waited for.
        if !self.hosted
            && let Some(helpers) = HELPERS.get()
        {
            let mut queue = lock(&helpers.shared.queue);
            if let Some(at) = queue
                .jobs
                .iter()
                .position(|queued| Arc::ptr_eq(queued, &self.job))
            {
                queue.jobs.remove(at);
            }
        }
        let mut inside = lock(&self.job.inside);
        if self.hosted {
            self.job.seats.store(0, Ordering::Relaxed);
        }
        while *inside > 0 {
            inside = self
                .job
                .left
                .wait(inside)
                .unwrap_or_else(PoisonError::into_inner);
        }
        drop(inside);
        // A helper's panic is the engine's, as it is for a phase it waits on, but not while the
        // engine is already unwinding.
        if let Some(panic) = lock(&self.job.panicked).take()
            && !std::thread::panicking()
        {
            std::panic::resume_unwind(panic);
        }
    }
}

/// [`Helpers::run`] on a host's pool, a task posted for each seat.
///
/// Each takes its seat where the phase is still open, under the lender's closing lock.
fn run_on<R>(
    runner: &dyn crate::host::TaskRunner,
    wanted: usize,
    work: &(dyn Fn(usize) + Sync),
    mine: impl FnOnce() -> R,
) -> R {
    let seats = wanted.min(runner.threads());
    if seats == 0 {
        return mine();
    }
    #[expect(
        clippy::transmute_ptr_to_ptr,
        reason = "a cast cannot lengthen a trait object's lifetime"
    )]
    // SAFETY: only the lifetime changes, which `Work`'s paragraph answers for, this function does
    // not return or unwind before every task that started the work has left it.
    let erased = unsafe {
        std::mem::transmute::<
            *const (dyn Fn(usize) + Sync + '_),
            *const (dyn Fn(usize) + Sync + 'static),
        >(work)
    };
    let job = Arc::new(Job {
        work: Work(erased),
        seats: AtomicUsize::new(seats),
        next: AtomicUsize::new(1),
        inside: Mutex::new(0),
        left: Condvar::new(),
        panicked: Mutex::new(None),
    });
    let agent = crate::host::tasks::collecting();
    for _ in 0..seats {
        let job = Arc::clone(&job);
        runner.post(crate::host::Task::new(
            crate::host::TaskPriority::UserBlocking,
            agent,
            move || job.help(),
        ));
    }
    let done = std::panic::catch_unwind(AssertUnwindSafe(mine));
    // Closed under the lock a task takes its seat under, none starts the work from here on, and the
    // ones inside it are waited for.
    let mut inside = lock(&job.inside);
    job.seats.store(0, Ordering::Relaxed);
    while *inside > 0 {
        inside = job
            .left
            .wait(inside)
            .unwrap_or_else(PoisonError::into_inner);
    }
    drop(inside);
    let done = done.unwrap_or_else(|panic| std::panic::resume_unwind(panic));
    if let Some(panic) = lock(&job.panicked).take() {
        std::panic::resume_unwind(panic);
    }
    done
}

impl Job {
    /// A host task for one seat of a phase, done while the phase is open.
    fn help(&self) {
        {
            let mut inside = lock(&self.inside);
            if self.seats.load(Ordering::Relaxed) == 0 {
                return;
            }
            self.seats.fetch_sub(1, Ordering::Relaxed);
            *inside += 1;
        }
        let index = self.next.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the phase was open when this task took its seat, and the lender keeps the work
        // alive until `inside` comes back to zero (see `Work`).
        let work = unsafe { &*self.work.0 };
        if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| work(index))) {
            *lock(&self.panicked) = Some(panic);
        }
        let mut inside = lock(&self.inside);
        *inside -= 1;
        if *inside == 0 {
            self.left.notify_all();
        }
    }
}

/// A helper's life, running the oldest phase with a seat left, or waiting for one.
///
/// It ends where none comes for [`host::helper_idle_timeout`], decided under the lending
/// lock.
///
/// [`host::helper_idle_timeout`]: crate::host::helper_idle_timeout
fn serve(shared: &Shared) {
    let mut queue = lock(&shared.queue);
    loop {
        let open = queue
            .jobs
            .iter()
            .position(|job| job.seats.load(Ordering::Relaxed) > 0);
        let Some(at) = open else {
            let (held, waited) = shared
                .wake
                .wait_timeout(queue, crate::host::helper_idle_timeout())
                .unwrap_or_else(PoisonError::into_inner);
            queue = held;
            if waited.timed_out()
                && !queue
                    .jobs
                    .iter()
                    .any(|job| job.seats.load(Ordering::Relaxed) > 0)
            {
                queue.alive -= 1;
                return;
            }
            continue;
        };
        let job = Arc::clone(&queue.jobs[at]);
        if job.seats.fetch_sub(1, Ordering::Relaxed) == 1 {
            queue.jobs.remove(at);
        }
        // Counted in while the queue is still held, the lender closes the phase under the same
        // lock, and waits for this count after.
        *lock(&job.inside) += 1;
        drop(queue);
        let index = job.next.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the phase was open when this helper started it, and the lender keeps the work
        // alive until `inside` comes back to zero (see `Work`).
        let work = unsafe { &*job.work.0 };
        if let Err(panic) = std::panic::catch_unwind(AssertUnwindSafe(|| work(index))) {
            *lock(&job.panicked) = Some(panic);
        }
        let mut inside = lock(&job.inside);
        *inside -= 1;
        if *inside == 0 {
            job.left.notify_all();
        }
        drop(inside);
        queue = lock(&shared.queue);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn helpers_go_to_the_fastest_cores_but_the_lenders() {
        assert_eq!(helpers_for(18, Some(6)), 5);
        assert_eq!(helpers_for(8, Some(4)), 3);
        assert_eq!(helpers_for(16, Some(12)), 7);
        assert_eq!(
            helpers_for(4, Some(8)),
            3,
            "never more than the cores the process has"
        );
        assert_eq!(helpers_for(18, None), 7);
        assert_eq!(helpers_for(4, None), 3);
        assert_eq!(helpers_for(1, None), 0);
        assert_eq!(helpers_for(1, Some(1)), 0);
        assert_eq!(
            helpers_for(8, Some(1)),
            3,
            "a single fast core and three of the next kind"
        );
        assert_eq!(helpers_for(2, Some(1)), 1);
    }

    #[test]
    fn the_fastest_cores_are_some_of_the_machines() {
        if let Some(fastest) = crate::os::cores::fastest()
            && ALLOWED.load(Ordering::Relaxed) == usize::MAX
            && crate::host::tasks::runner().is_none()
        {
            assert!(
                fastest_threads() < fastest.max(FASTEST_LEAST),
                "the lender's core is one of them"
            );
        }
        assert!(fastest_threads() <= threads());
    }

    #[test]
    fn a_phase_is_complete_with_or_without_helpers() {
        for wanted in [0, 1, 3, 64] {
            let next = AtomicUsize::new(0);
            let done: Vec<AtomicUsize> = (0..1000).map(|_| AtomicUsize::new(0)).collect();
            let work = |_: usize| {
                loop {
                    let at = next.fetch_add(1, Ordering::Relaxed);
                    let Some(slot) = done.get(at) else { return };
                    slot.fetch_add(1, Ordering::Relaxed);
                }
            };
            let mine = helpers().run(wanted, &work, || {
                work(0);
                7
            });
            assert_eq!(mine, 7);
            assert!(
                done.iter().all(|slot| slot.load(Ordering::Relaxed) == 1),
                "every item exactly once"
            );
        }
    }

    #[test]
    fn a_helpers_panic_is_the_lenders() {
        if threads() == 0 {
            return;
        }
        let caught = std::panic::catch_unwind(|| {
            let started = AtomicUsize::new(0);
            helpers().run(
                1,
                &|index| {
                    started.fetch_add(1, Ordering::Relaxed);
                    assert_eq!(index, 0, "a helper's index is one or more");
                },
                || {
                    while started.load(Ordering::Relaxed) == 0 {
                        std::hint::spin_loop();
                    }
                },
            );
        });
        assert!(caught.is_err());
        let ran = AtomicUsize::new(0);
        helpers().run(
            1,
            &|_| {
                ran.fetch_add(1, Ordering::Relaxed);
            },
            || (),
        );
        assert!(ran.load(Ordering::Relaxed) <= 1);
    }
}
