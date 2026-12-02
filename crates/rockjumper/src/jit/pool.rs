// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Compiling off the engine's thread.
//!
//! The graph is built on the engine's thread, since it reads the heap, and the passes, allocation
//! and encoding run here while the interpreter goes on. One pool serves the process, each engine
//! with an [`Inbox`], ranked by `crate::host::tasks`. `ROCKJUMPER_JIT_SYNC=1` compiles on the
//! engine's thread.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use rockjumper_jit::backend::{self, Compiled, Runtime};
use rockjumper_jit::opt::graph::Graph;

use crate::host::tasks::{self, AgentId, Rank, SharedRank, Task};

/// The engine's ready flag, held by a job that answers another way ([`Inbox::waker`]).
pub(super) struct Waker(Arc<ReplyState>);

impl Waker {
    /// Says an answer is waiting, after it was sent.
    pub(super) fn wake(&self) {
        self.0.ready.store(true, Ordering::Release);
    }
}

/// The ready flag an engine and its jobs share.
struct ReplyState {
    ready: AtomicBool,
}

impl ReplyState {
    fn new() -> Self {
        Self {
            ready: AtomicBool::new(false),
        }
    }
}

/// What builds a WebAssembly body's graph from its module's lowered form (`crate::wasm::tier`).
pub(crate) type Build = Box<dyn FnOnce() -> Result<Graph, String> + Send>;

/// A body's graph on its way to becoming code, and the way back.
pub(super) struct Job {
    pub code: u32,
    pub id: u64,
    /// Boxed, the job is moved from the engine's thread to a worker and back.
    pub graph: Box<Graph>,
    pub runtime: Box<Runtime>,
    reply: Sender<Answer>,
    ready: Arc<ReplyState>,
    /// Its engine's current rank, ordering the queue and dropping a frozen engine's job.
    rank: SharedRank,
    agent: AgentId,
    /// The arena the worker places the code in, where it does ([`SharedArena`]).
    ///
    /// [`SharedArena`]: super::SharedArena
    arena: Option<super::SharedArena>,
    /// A WebAssembly body's job (`crate::wasm::tier`), its instance and body, answered there.
    pub wasm: Option<(u32, u32)>,
    /// What builds its graph, which `graph` is a stand-in for until then.
    pub build: Option<Build>,
    /// The engine's world, held for its constant table, since a job may outlive it.
    ///
    /// See [`Runtime::constants`].
    world: Arc<rockjumper_jit::abi::WorldCell>,
    /// What the engine's thread does with the graph at the install, where the builder's thread
    /// handed the graph on itself ([`super::Finished`]).
    pub finished: Option<Box<super::Finished>>,
}

impl Job {
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    pub(super) fn for_wasm(mut self, instance: u32, body: u32, build: Build) -> Self {
        self.wasm = Some((instance, body));
        self.build = Some(build);
        self
    }
    pub(super) fn placing_in(mut self, arena: super::SharedArena) -> Self {
        self.arena = Some(arena);
        self
    }

    /// Compiles it and answers, or tells a frozen engine it was not compiled.
    fn run(self, outstanding: Option<&AtomicUsize>) {
        // `_world` held to the end, what the code is compiled against, the constants among it.
        let Self {
            code,
            id: job,
            mut graph,
            runtime,
            reply,
            ready,
            rank,
            arena,
            wasm,
            build,
            world: _world,
            finished,
            ..
        } = self;
        let started = crate::os::time::Instant::now();
        let skipped = tasks::rank_of(&rank) == Rank::Frozen;
        let built = match build {
            Some(build) if !skipped => build().map(|built| *graph = built),
            _ => Ok(()),
        };
        let nodes = graph.nodes.len();
        let mut compiled = if skipped {
            Err(String::from("its agent is frozen"))
        } else if let Err(why) = built {
            Err(why)
        } else {
            backend::compile(&mut graph, &runtime).map_err(String::from)
        };
        let kept = super::Kept::of(&graph);
        drop(graph);
        // Placed here, off the engine's thread, and the staging bytes let go of here too.
        let placed = match (&mut compiled, arena) {
            (Ok(compiled), Some(arena)) if !compiled.bytes.is_empty() => {
                arena.place(&compiled.bytes).map(|start| {
                    let len = std::mem::take(&mut compiled.bytes).len();
                    Placed {
                        arena,
                        start: start as usize,
                        len,
                    }
                })
            }
            _ => None,
        };
        let answer = Answer {
            code,
            job,
            kept,
            compiled,
            placed,
            took: started.elapsed(),
            nodes,
            skipped,
            wasm,
            finished,
        };
        if let Some(outstanding) = outstanding {
            outstanding.fetch_sub(1, Ordering::AcqRel);
        }
        // An engine that has gone has no use for it.
        if reply.send(answer).is_ok() {
            ready.ready.store(true, Ordering::Release);
        }
    }

    /// Its place in the queue, a frozen engine's first, then the front agent's, then others.
    fn precedence(&self) -> u8 {
        match tasks::rank_of(&self.rank) {
            Rank::Frozen => 2,
            Rank::Foreground => 1,
            Rank::Background => 0,
        }
    }
}

/// What compiling it came to, the code and what installing needs of the graph ([`Kept`]).
///
/// [`Kept`]: super::Kept
pub(super) struct Answer {
    pub code: u32,
    pub job: u64,
    pub kept: super::Kept,
    pub compiled: Result<Compiled, String>,
    /// Where the worker placed the code, back to the arena unless installed.
    pub placed: Option<Placed>,
    pub took: std::time::Duration,
    pub nodes: usize,
    /// Not compiled, its engine was frozen when its turn came.
    pub skipped: bool,
    /// The WebAssembly body it is for, where it is ([`Job::wasm`]).
    pub wasm: Option<(u32, u32)>,
    /// [`Job::finished`], handed on.
    pub finished: Option<Box<super::Finished>>,
}

/// Code a worker placed in its engine's arena ([`SharedArena`]), returned when dropped.
///
/// Unless [`Placed::take`] hands it to an install.
///
/// [`SharedArena`]: super::SharedArena
pub(super) struct Placed {
    arena: super::SharedArena,
    start: usize,
    len: usize,
}

impl Placed {
    /// Where it begins and ends, the code the installer's from here on.
    pub(super) fn take(mut self) -> (usize, usize) {
        let start = self.start;
        let len = std::mem::take(&mut self.len);
        (start, start + len)
    }
}

impl Drop for Placed {
    fn drop(&mut self) {
        if self.len > 0 {
            // SAFETY: placed by this job and named by nothing, no install took it.
            unsafe { self.arena.free(self.start as *const u8, self.len) };
        }
    }
}

/// Where one engine's answers come back to.
pub(super) struct Inbox {
    next_job: std::cell::Cell<u64>,
    reply: Sender<Answer>,
    answers: Receiver<Answer>,
    /// Set by a worker when an answer is waiting, so that looking is one load.
    ready: Arc<ReplyState>,
    /// The engine's rank, which each of its jobs reads as it is taken.
    rank: SharedRank,
    /// Which agent the engine is.
    agent: AgentId,
    /// The engine's world, held by every job until compiled, behind its constant table.
    ///
    /// See [`Inbox::job`].
    world: Arc<rockjumper_jit::abi::WorldCell>,
}

impl Inbox {
    pub(super) fn new(world: Arc<rockjumper_jit::abi::WorldCell>) -> Self {
        let (reply, answers) = std::sync::mpsc::channel();
        Self {
            world,
            next_job: std::cell::Cell::new(0),
            reply,
            answers,
            ready: Arc::new(ReplyState::new()),
            rank: Arc::new(std::sync::atomic::AtomicU8::new(Rank::Foreground.bits())),
            agent: AgentId::next(),
        }
    }

    /// The engine's rank.
    pub(super) fn rank(&self) -> Rank {
        tasks::rank_of(&self.rank)
    }

    /// Ranks the engine and every queued job of it.
    pub(super) fn set_rank(&self, rank: Rank) {
        self.rank.store(rank.bits(), Ordering::Release);
    }

    /// Which agent the engine is.
    pub(super) const fn agent(&self) -> AgentId {
        self.agent
    }

    /// Whether an answer is waiting.
    #[inline]
    pub(super) fn ready(&self) -> bool {
        self.ready.ready.load(Ordering::Acquire)
    }

    /// What tells the engine an answer waits outside the pool, as a builder-thread graph does.
    ///
    /// `ROCKJUMPER_JIT_CONCURRENT_GRAPH`.
    pub(super) fn waker(&self) -> Waker {
        Waker(Arc::clone(&self.ready))
    }

    /// A job's identity, counted with the pool's jobs.
    pub(super) fn next_id(&self) -> u64 {
        let job = self
            .next_job
            .get()
            .checked_add(1)
            .expect("compiler job identities never wrap");
        self.next_job.set(job);
        job
    }

    /// Every answer that is waiting.
    pub(super) fn take(&self) -> Vec<Answer> {
        self.ready.ready.store(false, Ordering::Release);
        let mut answers = Vec::new();
        loop {
            match self.answers.try_recv() {
                Ok(answer) => answers.push(answer),
                Err(TryRecvError::Empty | TryRecvError::Disconnected) => return answers,
            }
        }
    }

    /// A job for this engine.
    pub(super) fn job(&self, code: u32, graph: Box<Graph>, runtime: &Runtime) -> Job {
        let job = self
            .next_job
            .get()
            .checked_add(1)
            .expect("compiler job identities never wrap");
        self.next_job.set(job);
        // The constants are the world's the job holds, whatever the runtime it was handed named.
        let runtime = Box::new(Runtime {
            constants: std::ptr::from_ref(&self.world.constants) as usize,
            ..*runtime
        });
        Job {
            id: job,
            code,
            graph,
            runtime,
            reply: self.reply.clone(),
            ready: Arc::clone(&self.ready),
            rank: Arc::clone(&self.rank),
            agent: self.agent,
            arena: None,
            wasm: None,
            build: None,
            world: Arc::clone(&self.world),
            finished: None,
        }
    }
}

/// The most threads that compile at once, two, below the spare cores and [`allow`].
///
/// A worker is started only when every one has a job ([`submit`]), each costing resident memory.
pub(crate) fn most_workers() -> usize {
    match MOST.load(Ordering::Relaxed) {
        0 => {
            static CORES: OnceLock<usize> = OnceLock::new();
            // `ROCKJUMPER_JIT_WORKERS` read here too, for a host that does not hand it on (a
            // browser).
            *CORES.get_or_init(|| {
                crate::switches::env_text("ROCKJUMPER_JIT_WORKERS")
                    .ok()
                    .and_then(|held| held.trim().parse::<usize>().ok())
                    .map_or_else(
                        || {
                            std::thread::available_parallelism()
                                .map_or(2, std::num::NonZeroUsize::get)
                                .saturating_sub(1)
                                .clamp(1, 4)
                        },
                        |threads| threads.clamp(1, MOST_WORKERS),
                    )
            })
        }
        most => most,
    }
}

/// The most workers the host allows, zero while unsaid.
///
/// See [`host::set_compiler_threads`], the shell's `ROCKJUMPER_JIT_WORKERS`.
///
/// [`host::set_compiler_threads`]: crate::host::set_compiler_threads
static MOST: AtomicUsize = AtomicUsize::new(0);

/// The most a host may allow.
pub(crate) const MOST_WORKERS: usize = 16;

/// Allows `threads` workers from the next compile, from one to [`MOST_WORKERS`].
///
/// Workers above it retire when idle.
pub(crate) fn allow(threads: usize) {
    MOST.store(threads.clamp(1, MOST_WORKERS), Ordering::Relaxed);
}

/// How long a worker out of jobs looks for the next before it sleeps.
///
/// Bodies turn hot in bursts, and waking a sleeping worker is a call into the kernel on the
/// engine's thread for each.
const LOOKS: std::time::Duration = std::time::Duration::from_micros(200);

/// [`LOOKS`], none below four cores, where a looking worker would take the engine's thread's.
pub(crate) fn looks() -> std::time::Duration {
    static HELD: OnceLock<std::time::Duration> = OnceLock::new();
    *HELD.get_or_init(|| {
        let cores = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        if cores < 4 {
            std::time::Duration::ZERO
        } else {
            LOOKS
        }
    })
}

/// The workers, started as the queue needs them.
///
/// One shared queue, its lock held only to take a job. An idle worker retires.
struct Pool<T = Job> {
    /// The waiting jobs and live workers under one lock, so retiring and arriving are ordered.
    queue: Mutex<Queue<T>>,
    /// Where an idle worker waits for a job.
    wake: Condvar,
    /// Jobs handed in and not yet compiled, the ones being compiled among them.
    outstanding: AtomicUsize,
    /// How many jobs wait, written under the lock and read by a worker that looks without it.
    queued: AtomicUsize,
    /// How many jobs woke a sleeping worker.
    #[cfg(test)]
    woken: AtomicUsize,
}

/// What the pool's lock guards.
struct Queue<T> {
    jobs: VecDeque<T>,
    /// The workers alive, started, and not gone for want of work.
    alive: usize,
    /// How many were ever started, which names the next.
    started: usize,
    /// The workers looking for a job without the lock ([`looks`]), each of which takes one unwoken.
    looking: usize,
}

/// The pool, made by the first job.
static POOL: OnceLock<Arc<Pool>> = OnceLock::new();

/// How many compile workers are alive.
pub(crate) fn workers_alive() -> usize {
    POOL.get()
        .and_then(|pool| pool.queue.lock().ok())
        .map_or(0, |queue| queue.alive)
}

/// Wakes every waiting worker to wait by the new idle time, under the lock.
pub(crate) fn wake_idle() {
    if let Some(pool) = POOL.get() {
        drop(pool.queue.lock());
        pool.wake.notify_all();
    }
}

impl Pool {
    /// One more worker, where a thread can be had, counted under the lock.
    fn start_worker(pool: &Arc<Self>, queue: &mut Queue<Job>) {
        let worker = Arc::clone(pool);
        // At the class of the engine's thread that asked for it, which waits for its next tier.
        let class = crate::os::class::current();
        let spawned = std::thread::Builder::new()
            .name(format!("rockjumper-jit-{}", queue.started))
            .spawn(move || {
                class.adopt();
                worker.serve(
                    looks(),
                    crate::host::helper_idle_timeout,
                    Job::precedence,
                    |job, outstanding| job.run(Some(outstanding)),
                );
            });
        if spawned.is_ok() {
            queue.alive += 1;
            queue.started += 1;
        }
    }
}

impl<T> Pool<T> {
    fn new() -> Self {
        Self {
            queue: Mutex::new(Queue {
                jobs: VecDeque::new(),
                alive: 0,
                started: 0,
                looking: 0,
            }),
            wake: Condvar::new(),
            outstanding: AtomicUsize::new(0),
            queued: AtomicUsize::new(0),
            #[cfg(test)]
            woken: AtomicUsize::new(0),
        }
    }

    /// A job put in line under the lock, a sleeping worker woken for it where no looking one is.
    fn hand(&self, mut queue: std::sync::MutexGuard<'_, Queue<T>>, job: T) {
        queue.jobs.push_back(job);
        self.queued.store(queue.jobs.len(), Ordering::Relaxed);
        // A looking worker takes a job unwoken, so only a job beyond those wakes a sleeping one.
        let wakes = queue.jobs.len() > queue.looking;
        drop(queue);
        if wakes {
            #[cfg(test)]
            self.woken.fetch_add(1, Ordering::Relaxed);
            self.wake.notify_one();
        }
    }

    /// A worker's life, taking jobs until idle for `idle` ([`host::helper_idle_timeout`]).
    ///
    /// Out of jobs it looks for `looks` before it sleeps. Its end is decided under the lock jobs
    /// arrive under.
    ///
    /// [`host::helper_idle_timeout`]: crate::host::helper_idle_timeout
    fn serve(
        &self,
        looks: std::time::Duration,
        idle: impl Fn() -> std::time::Duration,
        precedence: impl Fn(&T) -> u8,
        run: impl Fn(T, &AtomicUsize),
    ) {
        let _counted = Panicking(self);
        let Ok(mut queue) = self.queue.lock() else {
            return;
        };
        // Whether it has looked since its last job, once before each sleep.
        let mut looked = false;
        // Whether it ran a job since it last gave its free memory back.
        let mut worked = false;
        loop {
            let Some(job) = take(&mut queue.jobs, &precedence) else {
                // Out of work, it gives back what its compiles left free before it sleeps, outside
                // the lock, then looks once more.
                if worked && (looked || looks.is_zero()) {
                    worked = false;
                    drop(queue);
                    crate::host::memory::helper_trim();
                    let Ok(held) = self.queue.lock() else {
                        return;
                    };
                    queue = held;
                    continue;
                }
                if !looked && !looks.is_zero() {
                    looked = true;
                    queue.looking += 1;
                    drop(queue);
                    let until = crate::os::time::Instant::now() + looks;
                    while self.queued.load(Ordering::Relaxed) == 0
                        && crate::os::time::Instant::now() < until
                    {
                        std::hint::spin_loop();
                    }
                    let Ok(mut held) = self.queue.lock() else {
                        return;
                    };
                    held.looking -= 1;
                    queue = held;
                    continue;
                }
                let Ok((held, waited)) = self.wake.wait_timeout(queue, idle()) else {
                    return;
                };
                queue = held;
                if waited.timed_out() && queue.jobs.is_empty() {
                    queue.alive -= 1;
                    return;
                }
                continue;
            };
            looked = false;
            worked = true;
            self.queued.store(queue.jobs.len(), Ordering::Relaxed);
            drop(queue);
            run(job, &self.outstanding);
            let Ok(held) = self.queue.lock() else { return };
            queue = held;
        }
    }
}

/// A worker a panic ended is counted out, so the next job starts another.
struct Panicking<'a, T>(&'a Pool<T>);

impl<T> Drop for Panicking<'_, T> {
    fn drop(&mut self) {
        // A compile panics outside the lock, so it is not held here.
        if std::thread::panicking()
            && let Ok(mut queue) = self.0.queue.lock()
        {
            queue.alive -= 1;
        }
    }
}

/// The next job a worker takes, by [`Job::precedence`] as the jobs stand now.
fn take<T>(jobs: &mut VecDeque<T>, precedence: impl Fn(&T) -> u8) -> Option<T> {
    let mut best: Option<(usize, u8)> = None;
    for (at, job) in jobs.iter().enumerate() {
        let held = precedence(job);
        if best.is_none_or(|(_, before)| held > before) {
            best = Some((at, held));
        }
    }
    jobs.remove(best?.0)
}

/// Hands a job to the host's pool where set, else to this pool's workers.
///
/// Hands it back for the engine to compile where no thread can be started.
pub(super) fn submit(job: Job) -> Result<(), Box<Job>> {
    if let Some(runner) = tasks::runner() {
        let priority = tasks::rank_of(&job.rank).compile_priority();
        let agent = job.agent;
        runner.post(Task::new(priority, agent, move || job.run(None)));
        return Ok(());
    }
    let pool = POOL.get_or_init(|| Arc::new(Pool::new()));
    let Ok(mut queue) = pool.queue.lock() else {
        return Err(Box::new(job));
    };
    let outstanding = pool.outstanding.fetch_add(1, Ordering::AcqRel) + 1;
    if outstanding > queue.alive && queue.alive < most_workers() {
        Pool::start_worker(pool, &mut queue);
    }
    if queue.alive == 0 {
        pool.outstanding.fetch_sub(1, Ordering::AcqRel);
        return Err(Box::new(job));
    }
    pool.hand(queue, job);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A worker of `pool` on a thread of its own, what it runs kept in order.
    fn worker(pool: &Arc<Pool<u32>>, looks: std::time::Duration) -> Arc<Mutex<Vec<u32>>> {
        let ran = Arc::new(Mutex::new(Vec::new()));
        pool.queue.lock().expect("the queue").alive += 1;
        let (served, kept) = (Arc::clone(pool), Arc::clone(&ran));
        std::thread::spawn(move || {
            served.serve(
                looks,
                || std::time::Duration::from_secs(60),
                |_| 0,
                |job, _| kept.lock().expect("the jobs run").push(job),
            );
        });
        ran
    }

    /// Waits until `met`, for five seconds at most, and says whether it was.
    fn within_five_seconds(met: impl Fn() -> bool) -> bool {
        let began = std::time::Instant::now();
        while !met() {
            if began.elapsed() > std::time::Duration::from_secs(5) {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        true
    }

    #[test]
    fn a_looking_worker_takes_a_job_unwoken() {
        let pool: Arc<Pool<u32>> = Arc::new(Pool::new());
        let ran = worker(&pool, std::time::Duration::from_secs(30));
        let looking = || pool.queue.lock().expect("the queue").looking;
        assert!(within_five_seconds(|| looking() == 1), "it looks first");
        pool.hand(pool.queue.lock().expect("the queue"), 1);
        assert!(
            within_five_seconds(|| *ran.lock().expect("the jobs run") == [1]),
            "taken while it looked, long before its look ends"
        );
        assert_eq!(
            pool.woken.load(Ordering::Relaxed),
            0,
            "nothing sleeps, so nothing is woken"
        );
        // Two at once to the one worker looking again, the second is beyond what it takes.
        assert!(within_five_seconds(|| looking() == 1), "and looks again");
        let queue = pool.queue.lock().expect("the queue");
        pool.hand(queue, 2);
        pool.hand(pool.queue.lock().expect("the queue"), 3);
        assert!(within_five_seconds(|| ran
            .lock()
            .expect("the jobs run")
            .len()
            == 3));
        assert!(
            pool.woken.load(Ordering::Relaxed) <= 1,
            "one job for the looking worker, at most the other wakes one"
        );
    }

    #[test]
    fn a_sleeping_worker_is_woken_for_a_job() {
        let pool: Arc<Pool<u32>> = Arc::new(Pool::new());
        let ran = worker(&pool, std::time::Duration::from_millis(1));
        pool.hand(pool.queue.lock().expect("the queue"), 1);
        assert!(within_five_seconds(
            || *ran.lock().expect("the jobs run") == [1]
        ));
        // Past its look and asleep for a minute, were it not woken.
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(pool.queue.lock().expect("the queue").looking, 0);
        let woken = pool.woken.load(Ordering::Relaxed);
        pool.hand(pool.queue.lock().expect("the queue"), 2);
        assert!(
            within_five_seconds(|| *ran.lock().expect("the jobs run") == [1, 2]),
            "the job waits for a worker nothing woke"
        );
        assert_eq!(pool.woken.load(Ordering::Relaxed), woken + 1);
    }

    #[test]
    fn the_queue_takes_the_agent_in_front_first() {
        let ranks: Vec<SharedRank> = (0..3)
            .map(|_| Arc::new(std::sync::atomic::AtomicU8::new(Rank::Background.bits())))
            .collect();
        let precedence = |job: &(usize, u32)| match tasks::rank_of(&ranks[job.0]) {
            Rank::Frozen => 2,
            Rank::Foreground => 1,
            Rank::Background => 0,
        };
        let mut jobs: VecDeque<(usize, u32)> = (0..100).map(|at| (0, at)).collect();
        ranks[1].store(Rank::Foreground.bits(), Ordering::Release);
        jobs.push_back((1, 0));
        jobs.push_back((1, 1));
        assert_eq!(
            take(&mut jobs, precedence),
            Some((1, 0)),
            "the agent in front, before a hundred queued before it"
        );
        assert_eq!(take(&mut jobs, precedence), Some((1, 1)));
        assert_eq!(
            take(&mut jobs, precedence),
            Some((0, 0)),
            "then the rest, in the order they came"
        );
        jobs.push_back((2, 7));
        ranks[2].store(Rank::Frozen.bits(), Ordering::Release);
        assert_eq!(
            take(&mut jobs, precedence),
            Some((2, 7)),
            "a frozen agent's first, which costs nothing to answer"
        );
        ranks[0].store(Rank::Foreground.bits(), Ordering::Release);
        assert_eq!(
            take(&mut jobs, precedence),
            Some((0, 1)),
            "a rank set while it waited"
        );
        assert_eq!(jobs.len(), 98);
    }
}
