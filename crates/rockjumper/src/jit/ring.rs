// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The microtask queue as a ring compiled code can read.
//!
//! Records of eight words ([`JobRecord`]) in a buffer the engine owns, its base, mask, head and
//! tail in [`World`], so the jobs thunk takes and queues jobs with no Rust between. Rust keeps
//! [`Job`] as its view. A call's arguments, any number, wait beside the ring.

use rockjumper_jit::abi::{JOB_ADOPT, JOB_CALL, JOB_REACTION, JobRecord, World};

/// Which of a record's words is its context, the same for every kind.
const CONTEXT_WORD: usize = (rockjumper_jit::abi::JOB_CONTEXT as usize - 8) / 8;
const _: () = assert!(
    CONTEXT_WORD == 4,
    "a reaction's words 0 to 3 and an adoption's 0 and 1 are their values"
);

use crate::engine::{Engine, Job};
use crate::heap::object::ObjectId;
use crate::heap::table::Own;
use crate::value::Value;

/// The ring's buffer, and the arguments of the calls in it.
pub(crate) struct Ring {
    records: Vec<JobRecord>,
    /// A call's arguments, at the index its record names. `None` where the place is free.
    arguments: Vec<Option<Vec<Value>>>,
    free: Vec<u32>,
    /// The realm this queue is the jobs of, where code runs with a queue of its own
    /// ([`Engine::with_own_jobs`]), the jobs of any other realm sent to the queue set aside.
    own: Option<u32>,
    /// The queues set aside for code running with a queue of its own, the newest last.
    aside: Vec<Aside>,
    /// The tail as the last finished collection left it. What was queued before names only old
    /// cells, so a minor collection reads the jobs queued since, counted back from the tail, which
    /// stays right however many the program has taken from the front.
    settled: u32,
    /// The tail as the last collection read the queue, which its sweep settles.
    read: u32,
}

/// A queue set aside, its ring and where its jobs are in it.
struct Aside {
    ring: Ring,
    mask: u32,
    head: u32,
    tail: u32,
}

impl Aside {
    /// A job onto the end of the queue set aside, its records doubled where they are full.
    fn push(&mut self, record: JobRecord) {
        let len = self.tail.wrapping_sub(self.head);
        if len > self.mask {
            let mut records = vec![JobRecord::default(); self.ring.records.len() * 2];
            for at in 0..len {
                records[at as usize] =
                    self.ring.records[(self.head.wrapping_add(at) & self.mask) as usize];
            }
            self.ring.records = records;
            self.mask = (self.ring.records.len() - 1) as u32;
            self.head = 0;
            self.tail = len;
        }
        self.ring.records[(self.tail & self.mask) as usize] = record;
        self.tail = self.tail.wrapping_add(1);
    }
}

// A resume is a reaction of `Own::Resume` settling no promise of its own, its head one constant.
const _: () = assert!(
    rockjumper_jit::abi::RESUME_HEAD
        == JOB_REACTION | (Own::Resume as u64) << 8 | (u32::MAX as u64) << 32,
    "compiled code relies on the abi's `RESUME_HEAD`"
);

/// The records a ring starts with, a power of two.
const FIRST: usize = 64;
/// The index of a call with no arguments, which keeps no place beside the ring.
const NO_ARGUMENTS: u32 = u32::MAX;

impl Ring {
    /// No records, until [`Ring::new`] gives the engine its ring.
    pub(crate) fn empty() -> Self {
        Self {
            records: Vec::new(),
            arguments: Vec::new(),
            free: Vec::new(),
            own: None,
            aside: Vec::new(),
            settled: 0,
            read: 0,
        }
    }

    /// A ring of [`FIRST`] records, its place and its empty queue written into `world`.
    pub(crate) fn new(world: &mut World) -> Self {
        let mut ring = Self {
            records: vec![JobRecord::default(); FIRST],
            arguments: Vec::new(),
            free: Vec::new(),
            own: None,
            aside: Vec::new(),
            settled: 0,
            read: 0,
        };
        world.jobs = ring.records.as_mut_ptr();
        world.jobs_mask = (FIRST - 1) as u32;
        world.jobs_head = 0;
        world.jobs_tail = 0;
        ring
    }

    /// The bytes the records and the waiting arguments take, which no cage holds.
    pub(crate) fn memory(&self) -> usize {
        self.records_bytes()
            + self
                .arguments
                .iter()
                .flatten()
                .map(|args| args.capacity() * size_of::<Value>())
                .sum::<usize>()
            + self
                .aside
                .iter()
                .map(|aside| aside.ring.memory())
                .sum::<usize>()
    }

    /// Whether this queue is a realm's own, which runs no other realm's jobs.
    #[inline(always)]
    fn is_a_realm_s(&self) -> bool {
        self.own.is_some()
    }

    /// [`Ring::memory`] without the arguments' own lists, read without a walk.
    pub(crate) fn records_bytes(&self) -> usize {
        self.records.capacity() * size_of::<JobRecord>()
            + self.arguments.capacity() * size_of::<Option<Vec<Value>>>()
    }

    /// Twice the records, the queue moved to their front in order.
    #[cold]
    #[inline(never)]
    fn grow(&mut self, world: &mut World) {
        let len = world.jobs_tail.wrapping_sub(world.jobs_head) as usize;
        let fresh = world.jobs_tail.wrapping_sub(self.settled);
        let unread = world.jobs_tail.wrapping_sub(self.read);
        let mut records = vec![JobRecord::default(); self.records.len() * 2];
        for at in 0..len {
            records[at] = self.records[(world.jobs_head as usize + at) & world.jobs_mask as usize];
        }
        self.records = records;
        world.jobs = self.records.as_mut_ptr();
        world.jobs_mask = (self.records.len() - 1) as u32;
        world.jobs_head = 0;
        world.jobs_tail = len as u32;
        self.settled = world.jobs_tail.wrapping_sub(fresh);
        self.read = world.jobs_tail.wrapping_sub(unread);
    }

    fn keep_arguments(&mut self, args: Vec<Value>) -> u32 {
        if args.is_empty() {
            return NO_ARGUMENTS;
        }
        if let Some(at) = self.free.pop() {
            self.arguments[at as usize] = Some(args);
            at
        } else {
            self.arguments.push(Some(args));
            (self.arguments.len() - 1) as u32
        }
    }

    fn take_arguments(&mut self, at: u32) -> Vec<Value> {
        if at == NO_ARGUMENTS {
            return Vec::new();
        }
        self.free.push(at);
        self.arguments[at as usize].take().unwrap_or_default()
    }

    fn arguments_at(&self, at: u32) -> &[Value] {
        if at == NO_ARGUMENTS {
            &[]
        } else {
            self.arguments[at as usize].as_deref().unwrap_or(&[])
        }
    }

    /// A reaction's record, in line, nearly every job is one.
    #[inline(always)]
    #[expect(
        clippy::too_many_arguments,
        reason = "a reaction's values, as `Job::Reaction` names them, and the context it runs in"
    )]
    fn reaction(
        handler: Value,
        own: Own,
        resolve: Value,
        reject: Value,
        value: Value,
        rejecting: bool,
        target: ObjectId,
        context: Value,
    ) -> JobRecord {
        JobRecord {
            head: JOB_REACTION
                | u64::from(own.byte()) << 8
                | u64::from(rejecting) << 16
                | u64::from(target.raw()) << 32,
            words: [
                handler.bits(),
                value.bits(),
                resolve.bits(),
                reject.bits(),
                context.bits(),
                0,
                0,
            ],
        }
    }

    /// An adoption's record, inline, a promise resolved with a thenable.
    #[inline(always)]
    fn adopt(promise: ObjectId, then: Value, thenable: Value, context: Value) -> JobRecord {
        JobRecord {
            head: JOB_ADOPT | u64::from(promise.raw()) << 32,
            words: [then.bits(), thenable.bits(), 0, 0, context.bits(), 0, 0],
        }
    }

    /// Any other job's record, out of line.
    #[inline(never)]
    fn encode(&mut self, job: Job, context: Value) -> JobRecord {
        let mut record = JobRecord::default();
        match job {
            Job::Reaction {
                handler,
                own,
                resolve,
                reject,
                value,
                rejecting,
                target,
            } => {
                record = Self::reaction(
                    handler, own, resolve, reject, value, rejecting, target, context,
                );
            }
            Job::Adopt {
                promise,
                then,
                thenable,
            } => record = Self::adopt(promise, then, thenable, context),
            Job::Call(function, args) => {
                record.head = JOB_CALL | u64::from(self.keep_arguments(args)) << 32;
                record.words[0] = function.bits();
                record.words[CONTEXT_WORD] = context.bits();
            }
        }
        record
    }

    /// The job a record holds. A call's arguments cloned where `take` is false.
    #[inline(always)]
    fn decode(&mut self, record: &JobRecord, take: bool) -> Job {
        if record.head & 0xff != JOB_REACTION {
            return self.decode_other(record, take);
        }
        let high = (record.head >> 32) as u32;
        let word = |at: usize| Value::from_bits(record.words[at]);
        Job::Reaction {
            handler: word(0),
            own: Own::from_byte((record.head >> 8) as u8),
            resolve: word(2),
            reject: word(3),
            value: word(1),
            rejecting: (record.head >> 16) as u8 != 0,
            target: ObjectId::from_raw(high),
        }
    }

    #[inline(never)]
    fn decode_other(&mut self, record: &JobRecord, take: bool) -> Job {
        let high = (record.head >> 32) as u32;
        let word = |at: usize| Value::from_bits(record.words[at]);
        match record.head & 0xff {
            JOB_REACTION => Job::Reaction {
                handler: word(0),
                own: Own::from_byte((record.head >> 8) as u8),
                resolve: word(2),
                reject: word(3),
                value: word(1),
                rejecting: (record.head >> 16) as u8 != 0,
                target: ObjectId::from_raw(high),
            },
            JOB_ADOPT => Job::Adopt {
                promise: ObjectId::from_raw(high),
                then: word(0),
                thenable: word(1),
            },
            _ => Job::Call(
                word(0),
                if take {
                    self.take_arguments(high)
                } else {
                    self.arguments_at(high).to_vec()
                },
            ),
        }
    }

    /// Calls `visit` with every value a record holds, its promise as an object.
    fn values_of(&self, record: &JobRecord, visit: &mut impl FnMut(Value)) {
        let high = (record.head >> 32) as u32;
        let held = match record.head & 0xff {
            JOB_REACTION => 4,
            JOB_ADOPT => 2,
            _ => 1,
        };
        for &bits in &record.words[..held] {
            visit(Value::from_bits(bits));
        }
        visit(Value::from_bits(record.words[CONTEXT_WORD]));
        match record.head & 0xff {
            JOB_REACTION | JOB_ADOPT => {
                let target = ObjectId::from_raw(high);
                if target.is_some() {
                    visit(Value::object(target.raw()));
                }
            }
            _ => {
                for &value in self.arguments_at(high) {
                    visit(value);
                }
            }
        }
    }
}

impl Engine {
    /// The host's context as the bits the world keeps ([`Engine::continuation_data`]).
    #[inline(always)]
    pub(crate) fn context_word(&self) -> u64 {
        self.jit.world.context
    }

    /// Sets the host's context from its bits.
    #[inline(always)]
    pub(crate) fn set_context_word(&mut self, word: u64) {
        self.jit.world.context = word;
    }

    /// A job onto the end of the queue, in the running context ([`Engine::continuation_data`]).
    #[inline(always)]
    pub(crate) fn push_job(&mut self, job: Job) {
        let context = Value::from_bits(self.jit.world.context);
        self.push_job_in(job, context);
    }

    /// A job onto the end of the queue, run in `context`, which a reaction kept from its `then`.
    #[inline(always)]
    pub(crate) fn push_job_in(&mut self, job: Job, context: Value) {
        self.push_job_here(job, context);
        // Where a realm keeps a queue of its own, the job may belong on another queue than this.
        if !self.own_jobs.is_empty() {
            self.route_last_job();
        }
    }

    /// A job onto the end of this ring, whichever realm's queue it belongs on.
    #[inline(always)]
    fn push_job_here(&mut self, job: Job, context: Value) {
        let record = match job {
            Job::Reaction {
                handler,
                own,
                resolve,
                reject,
                value,
                rejecting,
                target,
            } => Ring::reaction(
                handler, own, resolve, reject, value, rejecting, target, context,
            ),
            Job::Adopt {
                promise,
                then,
                thenable,
            } => Ring::adopt(promise, then, thenable, context),
            other @ Job::Call(..) => self.jit.ring.encode(other, context),
        };
        self.push_record(record);
    }

    /// An async generator's resume after the `await` of a `yield` of a thenless value.
    ///
    /// Its body stopped at the `yield` ([`Engine::yields_after_await`]), the record marked for the
    /// jobs thunk to answer itself ([`rockjumper_jit::abi::YIELD_HEAD`]).
    pub(crate) fn push_yield_resume(&mut self, generator: ObjectId, value: Value) {
        // Where a realm keeps its own queue, the resume goes where its generator's realm queues.
        if !self.own_jobs.is_empty() {
            self.push_yield_resume_routed(generator, value);
            return;
        }
        let mut record = Ring::reaction(
            Value::object(generator.raw()),
            Own::GeneratorResume,
            Value::UNDEFINED,
            Value::UNDEFINED,
            value,
            false,
            ObjectId::NONE,
            Value::from_bits(self.jit.world.context),
        );
        if self.yields_after_await(generator) {
            record.head = rockjumper_jit::abi::YIELD_HEAD;
            self.note_yield_world();
        }
        self.push_record(record);
    }

    /// What the jobs thunk reads to answer a `yield` itself, as this realm has it.
    ///
    /// Its `{value, done}` layout, and the layout where its `Object.prototype` has no `then`.
    pub(crate) fn note_yield_world(&mut self) {
        let shape = self.iter_result_shape();
        let prototype = self.realm.object_prototype;
        let thenless = if self.object_prototype_thenless() {
            self.objects.get(prototype).shape.raw()
        } else {
            u32::MAX
        };
        let world = &mut *self.jit.world;
        world.yield_realm = self.realm_index;
        world.iter_result_shape = shape.raw();
        world.object_prototype = prototype.raw();
        world.thenless_shape = thenless;
    }

    /// A record onto the end of the queue, which grows where it is full.
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    fn push_record(&mut self, record: JobRecord) {
        let world = &mut *self.jit.world;
        if world.jobs_tail.wrapping_sub(world.jobs_head) > world.jobs_mask {
            self.jit.ring.grow(world);
        }
        // SAFETY: the index is masked into the ring's records, which `world.jobs` names.
        unsafe {
            world
                .jobs
                .add((world.jobs_tail & world.jobs_mask) as usize)
                .write(record);
        };
        world.jobs_tail = world.jobs_tail.wrapping_add(1);
    }

    /// Where the first job's record is, read word by word by those wanting only some.
    #[inline(always)]
    fn front(&self) -> Option<*const JobRecord> {
        let world = &*self.jit.world;
        // SAFETY: the index is masked into the ring's records, which `world.jobs` names.
        (world.jobs_head != world.jobs_tail).then(|| unsafe {
            world
                .jobs
                .add((world.jobs_head & world.jobs_mask) as usize)
                .cast_const()
        })
    }

    /// Whether the jobs thunk takes the first job itself.
    ///
    /// An async function's resume ([`rockjumper_jit::abi::RESUME_HEAD`]) or a program function's
    /// reaction, not one without a handler.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn front_is_the_thunk_s(&self) -> bool {
        self.front().is_some_and(|record| {
            // SAFETY: as `front`'s.
            let (head, handler) = unsafe { ((*record).head, Value::from_bits((*record).words[0])) };
            head == rockjumper_jit::abi::RESUME_HEAD
                || head == rockjumper_jit::abi::YIELD_HEAD
                || (head as u16 == rockjumper_jit::abi::HANDLER_HEAD as u16 && handler.is_object())
        })
    }

    /// The first job, taken off the queue.
    #[inline(always)]
    ///
    /// Its context is the running one from here ([`Engine::continuation_data`]).
    pub(crate) fn pop_job(&mut self) -> Option<Job> {
        let record = self.front()?;
        self.jit.world.jobs_head = self.jit.world.jobs_head.wrapping_add(1);
        // SAFETY: as `front`'s. The record stays where it is until the next push, after this.
        let record = unsafe { &*record };
        self.jit.world.context = record.words[CONTEXT_WORD];
        Some(self.jit.ring.decode(record, true))
    }

    /// The first job where it is a program's reaction, read straight off its record.
    ///
    /// `(handler, resolve, reject, value, target)`, nothing taken, as the jobs thunk asks before
    /// each handler.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn front_handler_reaction(&self) -> Option<(Value, Value, Value, Value, ObjectId)> {
        let record = self.front()?;
        // SAFETY: as `front`'s, the record's words, read where it is.
        let (head, words) = unsafe { ((*record).head, &(*record).words) };
        if head & 0xffff != JOB_REACTION | u64::from(Own::Handler.byte()) << 8 {
            return None;
        }
        let word = |at: usize| Value::from_bits(words[at]);
        Some((
            word(0),
            word(2),
            word(3),
            word(1),
            ObjectId::from_raw((head >> 32) as u32),
        ))
    }

    /// The first job dropped, where the caller has read all it needs of it and runs it.
    ///
    /// Its context is the running one from here, as [`Engine::pop_job`] sets it.
    #[inline]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(crate) fn drop_front_job(&mut self) {
        if let Some(record) = self.front() {
            // SAFETY: as `front`'s.
            let (head, context) = unsafe { ((*record).head, (*record).words[CONTEXT_WORD]) };
            self.jit.world.context = context;
            if head & 0xff == JOB_CALL {
                self.jit.ring.take_arguments((head >> 32) as u32);
            }
            self.jit.world.jobs_head = self.jit.world.jobs_head.wrapping_add(1);
        }
    }

    /// How many jobs wait.
    pub(crate) fn jobs_len(&self) -> usize {
        self.jit
            .world
            .jobs_tail
            .wrapping_sub(self.jit.world.jobs_head) as usize
    }

    /// Whether none wait.
    pub(crate) fn jobs_empty(&self) -> bool {
        self.jit.world.jobs_head == self.jit.world.jobs_tail
    }

    /// The queue as it was at `len` jobs, the newer ones dropped, newest first.
    pub(crate) fn truncate_jobs(&mut self, len: usize) {
        let before = self.jobs_len();
        let fresh = self.jit.world.jobs_tail.wrapping_sub(self.jit.ring.settled) as usize;
        let unread = self.jit.world.jobs_tail.wrapping_sub(self.jit.ring.read) as usize;
        while self.jobs_len() > len {
            let world = &mut *self.jit.world;
            world.jobs_tail = world.jobs_tail.wrapping_sub(1);
            let record = self.jit.ring.records[(world.jobs_tail & world.jobs_mask) as usize];
            if record.head & 0xff == JOB_CALL {
                self.jit.ring.take_arguments((record.head >> 32) as u32);
            }
        }
        // Cut back past the jobs queued since the last collection, those left are all settled, and
        // what is queued next is new.
        let cut = before - self.jobs_len();
        if fresh <= before && cut >= fresh {
            self.jit.ring.settled = self.jit.world.jobs_tail;
        }
        if unread <= before && cut >= unread {
            self.jit.ring.read = self.jit.world.jobs_tail;
        }
    }

    /// Every job dropped, but those a realm's own queue holds of other realms, which go to the
    /// queue set aside.
    pub(crate) fn clear_jobs(&mut self) {
        if self.jit.ring.is_a_realm_s() {
            self.empty_own_jobs();
            return;
        }
        self.truncate_jobs(0);
    }

    /// The waiting jobs, first first, as Rust's view for the checks of all of them.
    pub(crate) fn queued_jobs(&mut self) -> Vec<Job> {
        let world = &*self.jit.world;
        let (head, mask, len) = (world.jobs_head, world.jobs_mask, self.jobs_len());
        (0..len)
            .map(|at| self.jit.ring.records[(head.wrapping_add(at as u32) & mask) as usize])
            .collect::<Vec<_>>()
            .into_iter()
            .map(|record| self.jit.ring.decode(&record, false))
            .collect()
    }

    /// Calls `visit` with every value the queue holds, what a collection keeps alive of it, and
    /// every value the queues set aside hold. A minor collection is given the jobs queued since the
    /// last collection, and every job of the queues set aside.
    pub(crate) fn each_queued_value(&self, minor: bool, mut visit: impl FnMut(Value)) {
        let world = &*self.jit.world;
        let len = self.jobs_len();
        let fresh = world.jobs_tail.wrapping_sub(self.jit.ring.settled) as usize;
        let from = if minor { len - fresh.min(len) } else { 0 };
        for at in from..len {
            let record = &self.jit.ring.records
                [(world.jobs_head.wrapping_add(at as u32) & world.jobs_mask) as usize];
            self.jit.ring.values_of(record, &mut visit);
        }
        for aside in &self.jit.ring.aside {
            for at in 0..aside.tail.wrapping_sub(aside.head) {
                let record =
                    &aside.ring.records[(aside.head.wrapping_add(at) & aside.mask) as usize];
                aside.ring.values_of(record, &mut visit);
            }
        }
    }

    /// Whether the queue is a realm's own ([`Engine::with_own_jobs`]), which runs no other realm's
    /// jobs.
    #[inline(always)]
    pub(crate) fn jobs_are_a_realm_s(&self) -> bool {
        self.jit.ring.is_a_realm_s()
    }

    /// An empty queue of `realm`'s jobs in the queue's place, which is set aside until
    /// [`Engine::take_jobs_back`].
    ///
    /// The world names the new ring, so compiled code queues jobs there meanwhile.
    pub(crate) fn set_jobs_aside(&mut self, realm: u32) {
        let world = &mut *self.jit.world;
        let (mask, head, tail) = (world.jobs_mask, world.jobs_head, world.jobs_tail);
        let mut ring = std::mem::replace(&mut self.jit.ring, Ring::new(world));
        self.jit.ring.own = Some(realm);
        self.jit.ring.aside = std::mem::take(&mut ring.aside);
        self.jit.ring.aside.push(Aside {
            ring,
            mask,
            head,
            tail,
        });
    }

    /// The first job off the realm's own queue onto the queue set aside, where it is another
    /// realm's, as node queues a job where its handler's context queues it. Says whether it was.
    pub(crate) fn send_front_job_aside(&mut self) -> bool {
        let Some(own) = self.jit.ring.own else {
            return false;
        };
        let Some(front) = self.front() else {
            return false;
        };
        // SAFETY: as `front`'s, the record copied out before the ring changes.
        let record = unsafe { *front };
        let job = self.jit.ring.decode(&record, false);
        if self.job_realm(&job) == own {
            return false;
        }
        self.jit.world.jobs_head = self.jit.world.jobs_head.wrapping_add(1);
        // A call's arguments are kept beside its ring, so it is written again for the other.
        let moved = if record.head & 0xff == JOB_CALL {
            let job = self.jit.ring.decode(&record, true);
            let context = Value::from_bits(record.words[CONTEXT_WORD]);
            match self.jit.ring.aside.last_mut() {
                Some(aside) => aside.ring.encode(job, context),
                None => return true,
            }
        } else {
            record
        };
        if let Some(aside) = self.jit.ring.aside.last_mut() {
            aside.push(moved);
        }
        true
    }

    /// A realm's own queue emptied, the jobs of other realms sent to the queue set aside and the
    /// realm's own dropped, the running context kept.
    fn empty_own_jobs(&mut self) {
        let context = self.jit.world.context;
        while !self.jobs_empty() {
            if !self.send_front_job_aside() {
                self.drop_front_job();
            }
        }
        self.jit.world.context = context;
    }

    /// A generator's resume onto its realm's queue, while a realm keeps a queue of its own.
    #[cold]
    #[inline(never)]
    fn push_yield_resume_routed(&mut self, generator: ObjectId, value: Value) {
        self.push_job(Job::Reaction {
            handler: Value::object(generator.raw()),
            own: Own::GeneratorResume,
            resolve: Value::UNDEFINED,
            reject: Value::UNDEFINED,
            value,
            rejecting: false,
            target: ObjectId::NONE,
        });
    }

    /// Takes the job just pushed off this ring and onto its realm's queue where that is another.
    #[cold]
    #[inline(never)]
    fn route_last_job(&mut self) {
        let world = &mut *self.jit.world;
        let at = world.jobs_tail.wrapping_sub(1);
        let slot = world.jobs.wrapping_add((at & world.jobs_mask) as usize);
        // SAFETY: the index is masked into the ring's records, and the push just wrote this one.
        let record = unsafe { slot.read() };
        world.jobs_tail = at;
        let job = self.jit.ring.decode(&record, true);
        let context = Value::from_bits(record.words[CONTEXT_WORD]);
        if let Some((job, context)) = self.route_job(job, context) {
            self.push_job_here(job, context);
        }
    }

    /// Where a job goes while a realm keeps a queue of its own, as V8 queues a job on its realm's.
    ///
    /// The queue running now where the job is its realm's, else that realm's own, else the
    /// program's, which a realm's own running sets aside first. Answers the job where it is the
    /// running queue's.
    #[cold]
    #[inline(never)]
    fn route_job(&mut self, job: Job, context: Value) -> Option<(Job, Value)> {
        let realm = self.job_realm(&job);
        if self.jit.ring.own == Some(realm) {
            return Some((job, context));
        }
        if let Some((_, queue)) = self.own_jobs.iter_mut().find(|(own, _)| *own == realm) {
            queue.push_back((job, context));
            return None;
        }
        if self.jit.ring.own.is_some()
            && let Some(program) = self.jit.ring.aside.first_mut()
        {
            let record = program.ring.encode(job, context);
            program.push(record);
            return None;
        }
        Some((job, context))
    }

    /// The jobs the running queue's realm was sent while its queue was not running, behind its own.
    pub(crate) fn take_in_own_jobs(&mut self) {
        let Some(own) = self.jit.ring.own else {
            return;
        };
        let Some(at) = self.own_jobs.iter().position(|(realm, _)| *realm == own) else {
            return;
        };
        for (job, context) in std::mem::take(&mut self.own_jobs[at].1) {
            self.push_job_here(job, context);
        }
    }

    /// A realm's own queue emptied into what its realm keeps for its next run, where it keeps one
    /// ([`Engine::give_own_jobs`]), else emptied as [`Engine::empty_own_jobs`] does.
    fn keep_own_jobs(&mut self) {
        let Some(own) = self.jit.ring.own else {
            return;
        };
        let Some(at) = self.own_jobs.iter().position(|(realm, _)| *realm == own) else {
            self.empty_own_jobs();
            return;
        };
        let context = self.jit.world.context;
        let mut kept = std::collections::VecDeque::with_capacity(self.jobs_len());
        while let Some(front) = self.front() {
            // SAFETY: as `front`'s, the record copied out before the ring changes.
            let record = unsafe { *front };
            self.jit.world.jobs_head = self.jit.world.jobs_head.wrapping_add(1);
            let job = self.jit.ring.decode(&record, true);
            kept.push_back((job, Value::from_bits(record.words[CONTEXT_WORD])));
        }
        kept.append(&mut self.own_jobs[at].1);
        self.own_jobs[at].1 = kept;
        self.jit.world.context = context;
    }

    /// The queue [`Engine::set_jobs_aside`] kept the queue again, the realm's own kept or emptied
    /// first.
    pub(crate) fn take_jobs_back(&mut self) {
        self.keep_own_jobs();
        let Some(Aside {
            mut ring,
            mask,
            head,
            tail,
        }) = self.jit.ring.aside.pop()
        else {
            return;
        };
        ring.aside = std::mem::take(&mut self.jit.ring.aside);
        self.jit.ring = ring;
        let world = &mut *self.jit.world;
        world.jobs = self.jit.ring.records.as_mut_ptr();
        world.jobs_mask = mask;
        world.jobs_head = head;
        world.jobs_tail = tail;
        // Its records were renumbered while set aside, so every job is read once more.
        self.jit.ring.settled = head;
        self.jit.ring.read = head;
        self.take_in_own_jobs();
    }

    /// How many jobs a minor collection would read now.
    #[cfg(test)]
    pub(crate) fn fresh_jobs(&self) -> usize {
        let fresh = self.jit.world.jobs_tail.wrapping_sub(self.jit.ring.settled) as usize;
        fresh.min(self.jobs_len())
    }

    /// Notes the jobs a collection reads now, which its sweep settles.
    pub(crate) fn note_jobs_read(&mut self) {
        self.jit.ring.read = self.jit.world.jobs_tail;
    }

    /// The jobs the collection now sweeping read, so a minor one reads only what was queued
    /// after.
    pub(crate) fn settle_jobs(&mut self) {
        self.jit.ring.settled = self.jit.ring.read;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_minor_reads_the_jobs_queued_since_the_last_collection() {
        let mut engine = Engine::new();
        let call = |n: i32| Job::Call(Value::from(n), Vec::new());
        let read = |engine: &Engine| {
            let mut seen = Vec::new();
            engine.each_queued_value(true, |value| seen.extend(value.as_int()));
            seen
        };
        for n in 0..10 {
            engine.push_job(call(n));
        }
        for _ in 0..5 {
            engine.pop_job();
        }
        engine.note_jobs_read();
        engine.settle_jobs();
        assert_eq!(read(&engine), []);
        // Past the first records, which moves the queue to the front of twice as many.
        for n in 10..100 {
            engine.push_job(call(n));
        }
        assert_eq!(read(&engine), (10..100).collect::<Vec<_>>());
        // Taken from the front, the old ones go first, then new ones.
        for _ in 0..20 {
            engine.pop_job();
        }
        assert_eq!(read(&engine), (25..100).collect::<Vec<_>>());
        engine.note_jobs_read();
        engine.settle_jobs();
        // Cut back past where the collection left the tail, what is queued next is new.
        engine.truncate_jobs(30);
        for n in 200..205 {
            engine.push_job(call(n));
        }
        assert_eq!(read(&engine), (200..205).collect::<Vec<_>>());
        // Cut back by fewer than were new, the rest of them still new.
        engine.note_jobs_read();
        engine.settle_jobs();
        for n in 300..310 {
            engine.push_job(call(n));
        }
        engine.truncate_jobs(engine.jobs_len() - 4);
        assert_eq!(read(&engine), (300..306).collect::<Vec<_>>());
        assert_eq!(engine.fresh_jobs(), 6);
        // Queued after a collection read the queue and before its sweep, as a deferred sweep lets
        // the program, a job is new to the next minor.
        engine.note_jobs_read();
        for n in 400..403 {
            engine.push_job(call(n));
        }
        engine.settle_jobs();
        assert_eq!(read(&engine), (400..403).collect::<Vec<_>>());
        // And so is one queued where those read were cut back past.
        engine.note_jobs_read();
        engine.truncate_jobs(engine.jobs_len() - 3);
        engine.push_job(call(500));
        engine.settle_jobs();
        assert_eq!(read(&engine), [500]);
        // And so are those queued between them past the records there were, which renumbers.
        engine.pop_job();
        engine.note_jobs_read();
        for n in 600..900 {
            engine.push_job(call(n));
        }
        engine.settle_jobs();
        assert_eq!(read(&engine), (600..900).collect::<Vec<_>>());
    }

    #[test]
    fn the_ring_keeps_order_across_growth_truncation_and_calls() {
        let mut engine = Engine::new();
        let target = ObjectId::from_raw(7);
        for at in 0..200u32 {
            if at % 3 == 0 {
                engine.push_job(Job::Call(
                    Value::from(at as i32),
                    vec![Value::from(at as i32 + 1)],
                ));
            } else {
                engine.push_job(Job::Reaction {
                    handler: Value::from(at as i32),
                    own: Own::Resume,
                    resolve: Value::UNDEFINED,
                    reject: Value::NULL,
                    value: Value::from(-(at as i32)),
                    rejecting: at % 2 == 0,
                    target,
                });
            }
            if at % 5 == 4 {
                assert!(engine.pop_job().is_some());
            }
        }
        let before = engine.jobs_len();
        engine.push_job(Job::Adopt {
            promise: target,
            then: Value::TRUE,
            thenable: Value::FALSE,
        });
        engine.truncate_jobs(before);
        assert_eq!(engine.jobs_len(), before);
        let mut seen = 0;
        let mut values = 0;
        engine.each_queued_value(false, |_| values += 1);
        assert!(values > before);
        let mut last = -1;
        while let Some(job) = engine.pop_job() {
            let at = match job {
                Job::Call(function, args) => {
                    assert_eq!(args, vec![Value::from(function.as_int().unwrap() + 1)]);
                    function.as_int().unwrap()
                }
                Job::Reaction {
                    handler,
                    own,
                    value,
                    rejecting,
                    target: held,
                    ..
                } => {
                    assert_eq!(own, Own::Resume);
                    assert_eq!(value, Value::from(-handler.as_int().unwrap()));
                    assert_eq!(rejecting, handler.as_int().unwrap() % 2 == 0);
                    assert_eq!(held, target);
                    handler.as_int().unwrap()
                }
                Job::Adopt { .. } => panic!("truncated"),
            };
            assert!(at > last, "first in, first out: {at} after {last}");
            last = at;
            seen += 1;
        }
        assert_eq!(seen, before);
        assert!(engine.jobs_empty());
    }
}
