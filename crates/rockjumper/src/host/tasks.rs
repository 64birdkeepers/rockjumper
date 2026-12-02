// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine's work off its thread on the host's threads, by rank.
//!
//! Compiles and collection phases become [`Task`]s posted to the host's pool ([`set_task_runner`])
//! with a [`TaskPriority`] and an [`AgentId`], ranked by [`Engine::set_rank`]. Without a
//! pool the engine's own threads serve. Nothing waits on a task, so a late one touches nothing.
//!
//! [`Engine::set_rank`]: crate::Engine::set_rank

use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

/// How soon a piece of the engine's work is wanted, for the pool to order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Debug)]
#[non_exhaustive]
pub enum TaskPriority {
    /// Nothing waits on it, a compile for an agent in the background.
    BestEffort,
    /// What the user sees comes sooner for it, a compile for the agent in front.
    UserVisible,
    /// The program's thread is waiting on it now, a phase of a collection.
    UserBlocking,
}

/// An engine's rank among the agents of the process ([`Engine::set_rank`]).
///
/// [`Engine::set_rank`]: crate::Engine::set_rank
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[non_exhaustive]
pub enum Rank {
    /// The agent being looked at, its compiles before every other's.
    #[default]
    Foreground,
    /// An agent behind it, its compiles after the one in front's.
    Background,
    /// An agent the host has frozen, which runs and compiles nothing.
    ///
    /// What it had queued is dropped uncompiled.
    Frozen,
}

impl Rank {
    pub(crate) const fn bits(self) -> u8 {
        match self {
            Self::Foreground => 0,
            Self::Background => 1,
            Self::Frozen => 2,
        }
    }

    pub(crate) const fn of_bits(bits: u8) -> Self {
        match bits {
            1 => Self::Background,
            2 => Self::Frozen,
            _ => Self::Foreground,
        }
    }

    /// How soon a compile for an agent of this rank is wanted.
    pub(crate) const fn compile_priority(self) -> TaskPriority {
        match self {
            Self::Foreground => TaskPriority::UserVisible,
            Self::Background | Self::Frozen => TaskPriority::BestEffort,
        }
    }
}

/// Which engine a task is of, each engine one agent, numbered once per process.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct AgentId(u64);

impl AgentId {
    /// No engine's, a task posted outside any collection or compile of one.
    pub const NONE: Self = Self(0);

    /// The next engine's.
    pub(crate) fn next() -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }

    /// The number, for a host's own tables.
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

/// An engine's rank, where a task of it reads it as it runs.
pub(crate) type SharedRank = Arc<AtomicU8>;

/// The rank a task reads.
pub(crate) fn rank_of(shared: &SharedRank) -> Rank {
    Rank::of_bits(shared.load(Ordering::Acquire))
}

/// A piece of the engine's work, run once on any of the host's threads.
pub struct Task {
    priority: TaskPriority,
    agent: AgentId,
    work: Box<dyn FnOnce() + Send>,
}

impl Task {
    pub(crate) fn new(
        priority: TaskPriority,
        agent: AgentId,
        work: impl FnOnce() + Send + 'static,
    ) -> Self {
        Self {
            priority,
            agent,
            work: Box::new(work),
        }
    }

    /// How soon it is wanted.
    #[must_use]
    pub const fn priority(&self) -> TaskPriority {
        self.priority
    }

    /// Whose it is.
    #[must_use]
    pub const fn agent(&self) -> AgentId {
        self.agent
    }

    /// Runs it.
    pub fn run(self) {
        (self.work)();
    }
}

impl std::fmt::Debug for Task {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Task")
            .field("priority", &self.priority)
            .field("agent", &self.agent)
            .finish_non_exhaustive()
    }
}

/// A host's pool for the engine's work off its thread, set with [`set_task_runner`].
pub trait TaskRunner: Send + Sync {
    /// Takes a task to run once on a pool thread, by its priority and agent.
    fn post(&self, task: Task);

    /// How many of the engine's tasks the pool would run at once.
    ///
    /// How many helper seats a collection phase offers.
    fn threads(&self) -> usize;
}

static RUNNER: RwLock<Option<Arc<dyn TaskRunner>>> = RwLock::new(None);

/// Gives the engine's off-thread work to a host's pool, for every engine of the process.
///
/// `None` gives it back to the engine's own threads. Queued work stays where it is.
pub fn set_task_runner(runner: Option<Arc<dyn TaskRunner>>) {
    *RUNNER
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = runner;
}

/// The host's pool, where one is set.
pub(crate) fn runner() -> Option<Arc<dyn TaskRunner>> {
    RUNNER
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone()
}

thread_local! {
    /// The agent whose collection this thread is running, for the tasks of its phases.
    static COLLECTING: std::cell::Cell<AgentId> = const { std::cell::Cell::new(AgentId::NONE) };
}

/// The agent whose collection this thread is running.
pub(crate) fn collecting() -> AgentId {
    COLLECTING.with(std::cell::Cell::get)
}

/// This thread runs `agent`'s collection until the answer is dropped.
pub(crate) fn collecting_for(agent: AgentId) -> Collecting {
    Collecting(COLLECTING.with(|held| held.replace(agent)))
}

/// What [`collecting_for`] puts back.
pub(crate) struct Collecting(AgentId);

impl Drop for Collecting {
    fn drop(&mut self) {
        COLLECTING.with(|held| held.set(self.0));
    }
}

/// The engine as an agent of the process.
impl crate::Engine {
    /// Tells the engine its rank among the process's agents.
    ///
    /// The agent the user looks at, one behind it, or a frozen one ([`Rank`]).
    pub fn set_rank(&mut self, rank: Rank) {
        self.jit.set_rank(rank);
    }

    /// The engine's rank among the agents of the process.
    #[must_use]
    pub fn rank(&self) -> Rank {
        self.jit.rank()
    }

    /// Which agent the engine is, as its tasks say.
    #[must_use]
    pub fn agent(&self) -> AgentId {
        self.jit.agent()
    }
}
