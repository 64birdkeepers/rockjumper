// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A forward regexp program, with explicit choices and an undo log for captures.
//!
//! Ordinary forward patterns, lookarounds and backreferences included, are translated once into
//! [`rockjumper_jit::regexp`]'s instructions, run here one at a time or as machine code from the
//! same program. A lookbehind's body of other than single units is read backwards by instructions
//! of its own, which only this loop runs, so its choices are kept here and not on the machine
//! stack however long the run behind is. String sets keep the syntax tree's matcher.

use super::search::{OUT_OF_STEPS, stopped};
use super::{Match, Matcher, Subject, Unit};
use rockjumper_jit::regexp::{self as ir, Atom, Drain, NO_TARGET, Op, STEP_CHUNK, UNSET};
use rockjumper_syntax::regexp::{Assertion, Flags, Node, NodeId, Pattern};

/// No first-unit test on this branch. See [`Op::Guard`].
const NO_GUARD: u32 = u32::MAX;
/// How many branches an alternation needs before a dispatch table beats walking their guards.
const DISPATCH_BRANCHES: usize = 5;
const MAX_PROGRAM: usize = 1 << 20;
/// The most choices and undone writes an attempt keeps, a choice for every unit of an eight-million
/// unit subject a greedy loop walks, as far as other engines backtrack.
const MAX_CHOICES: usize = 1 << 23;
const MAX_UNDO: usize = 1 << 23;
const SPACE_ERROR: &str = "this pattern needs too much backtracking storage";
/// How many searches the loop runs before compiling.
///
/// A pattern used once is never compiled, but a search that pauses goes on as a second one.
const COMPILED_AFTER: u32 = 1;

#[derive(Debug)]
pub(crate) struct Program {
    /// The instructions, as the loop below and [`rockjumper_jit::regexp`] read them.
    ir: ir::Program,
    /// The run a failed attempt parks the search behind ([`Compiler::park`]).
    park: Option<ir::Park>,
    /// How many searches have run it.
    searches: std::cell::Cell<u32>,
    /// Its matcher compiled for each width once [`Program::prepare`] asks, `None` where declined.
    native: [std::cell::OnceCell<Option<ir::Code>>; 2],
    /// The same for a program that parks, kept apart ([`Program::parked_code`]).
    parked_native: [std::cell::OnceCell<Option<ir::Code>>; 2],
    /// What compiled JavaScript's searches hand engine calls, made once ([`ir::Fast::context`]).
    context: std::cell::OnceCell<Context<'static>>,
    /// What a profile calls its machine code ([`ir::compile`]), kept only where asked.
    ///
    /// A profile or `ROCKJUMPER_REGEXP_DUMP_CODE` asks ([`Program::label`]).
    label: Option<Box<str>>,
}

/// How many registers the engine's search for compiled JavaScript has.
///
/// [`Match::for_compiled_code`].
pub(crate) const FAST_REGISTERS: usize = 128;

/// What the first character of an alternation branch can be, units and wide code points.
///
/// The units alone say only "above 127" for non-ASCII. The program holds its [`ir::Guard`].
#[derive(Clone, Debug)]
struct Leading {
    first: crate::regexp::start::First,
    /// Sorted, disjoint code point ranges from 128 up, `None` where the walk could not say.
    wide: Option<Box<[(u32, u32)]>>,
}

impl Leading {
    /// Whether a code point at or above 128 could begin the branch.
    fn admits_wide(&self, code: u32) -> bool {
        self.first.high()
            && self
                .wide
                .as_ref()
                .is_none_or(|wide| super::ranges_hold(wide, code))
    }

    /// Whether no character could begin both.
    fn disjoint(&self, other: &Self) -> bool {
        if self.first.disjoint(&other.first) {
            return true;
        }
        self.first.ascii_disjoint(&other.first)
            && matches!((&self.wide, &other.wide), (Some(ours), Some(theirs)) if super::ranges_disjoint(ours, theirs))
    }

    /// The guard the program tests.
    fn guard(&self) -> ir::Guard {
        ir::Guard {
            ascii: self.first.bits(),
            high: self.first.high(),
            wide: self.wide.clone(),
        }
    }
}

/// Whether the character at `at` could begin a guarded branch, never at the end.
#[inline]
fn guard_holds<U: Unit>(guard: &ir::Guard, subject: &Subject<'_, U>, at: usize) -> bool {
    let Some(unit) = subject.units.get(at).map(|&unit| unit.wide()) else {
        return false;
    };
    if unit < 128 {
        return guard.ascii[(unit >> 6) as usize] & (1u64 << (unit & 63)) != 0;
    }
    match &guard.wide {
        Some(wide) if guard.high => subject
            .at(at)
            .is_some_and(|(code, _)| super::ranges_hold(wide, code)),
        _ => guard.high,
    }
}

/// An assertion as the program holds it, and as the syntax tree does.
const fn to_program(assertion: Assertion) -> ir::Assertion {
    match assertion {
        Assertion::Start => ir::Assertion::Start,
        Assertion::End => ir::Assertion::End,
        Assertion::WordBoundary => ir::Assertion::WordBoundary,
        Assertion::NotWordBoundary => ir::Assertion::NotWordBoundary,
    }
}

const fn to_syntax(assertion: ir::Assertion) -> Assertion {
    match assertion {
        ir::Assertion::Start => Assertion::Start,
        ir::Assertion::End => Assertion::End,
        ir::Assertion::WordBoundary => Assertion::WordBoundary,
        ir::Assertion::NotWordBoundary => Assertion::NotWordBoundary,
    }
}

#[derive(Clone, Copy, Debug)]
enum ChoiceKind {
    Branch,
    Shorten,
    Lengthen,
    /// [`ChoiceKind::Shorten`] of a run read backwards, a character given back to its right.
    ShortenBefore,
    /// [`ChoiceKind::Lengthen`] of a run read backwards, one more to its left.
    LengthenBefore,
    /// A lookahead being decided, its `pc` where to go when the body fails ([`Op::Look`]).
    Look {
        negative: bool,
    },
}

#[derive(Clone, Copy, Debug)]
struct Choice {
    kind: ChoiceKind,
    pc: u32,
    at: u32,
    undo: usize,
    left: u32,
}

#[derive(Clone, Copy, Debug)]
struct Undo {
    register: u32,
    value: u32,
}

/// Reused across attempts and searches, independently of the pattern's immutable program.
#[derive(Debug)]
pub(super) struct Scratch {
    registers: Vec<u32>,
    undo: Vec<Undo>,
    choices: Vec<Choice>,
    /// The compiled code's choice stack and undo log, [`STACK_AT_FIRST`] entries each at first.
    stack: Vec<u64>,
    log: Vec<u64>,
    /// The [`ir::Search`] compiled code is handed, kept between searches.
    ///
    /// Its steps count down across attempts and searches, by every matcher, refilled from what the
    /// engine lends ([`Scratch::ran_out`]).
    search: ir::Search,
    /// How many chunks of steps the engine lent the search under way, zero between searches.
    lent: u64,
}

impl Default for Scratch {
    fn default() -> Self {
        Self {
            registers: Vec::new(),
            undo: Vec::new(),
            choices: Vec::new(),
            stack: Vec::new(),
            log: Vec::new(),
            search: ir::Search {
                units: std::ptr::null(),
                len: 0,
                registers: std::ptr::null_mut(),
                choices: std::ptr::null_mut(),
                choices_end: std::ptr::null_mut(),
                undo: std::ptr::null_mut(),
                undo_end: std::ptr::null_mut(),
                steps: STEP_CHUNK,
                chunks: 0,
                stop: std::ptr::null(),
                start: 0,
                last: 0,
                one_step: one_step::<u8>,
                folds_equal: folds_equal::<u8>,
                context: std::ptr::null(),
                mode: 0,
                batch: std::ptr::null_mut(),
                batch_end: std::ptr::null_mut(),
                parked: 0,
            },
            lent: 0,
        }
    }
}

impl Scratch {
    /// Whether the steps ran out ([`ir::Search::steps`]), where a search paused for it.
    pub(super) fn ran_out(&self) -> bool {
        self.search.steps == 0
    }

    /// `chunks` of steps lent by the engine, each refill reading the termination word at `stop`
    /// first.
    pub(super) fn lend(&mut self, chunks: u64, stop: *const u32) {
        self.search.chunks = chunks;
        self.search.stop = stop;
        self.search.steps = STEP_CHUNK;
        self.lent = chunks;
    }

    /// The chunks a search took of what was lent, the lending ended.
    pub(super) fn settle(&mut self) -> u64 {
        let taken = self.lent.saturating_sub(self.search.chunks);
        self.search.chunks = 0;
        self.lent = 0;
        taken
    }

    /// The tree matcher's steps, taken from the search's own ([`Scratch::search`]).
    pub(super) fn budget(&self) -> super::Budget {
        super::Budget {
            left: self.search.steps,
            chunks: self.search.chunks,
            stop: self.search.stop,
        }
    }

    /// What the tree matcher left of its steps, given back to the search.
    pub(super) fn keep_budget(&mut self, budget: super::Budget) {
        self.search.steps = budget.left;
        self.search.chunks = budget.chunks;
    }
}

/// One refill of the loop's steps from what the engine lent, or [`OUT_OF_STEPS`] for the engine to
/// look, the host's termination word read first.
#[cold]
#[inline(never)]
fn refill(search: &mut ir::Search) -> Result<u64, &'static str> {
    if search.chunks == 0 {
        return Err(OUT_OF_STEPS);
    }
    search.chunks -= 1;
    // SAFETY: lent with the chunks, the engine's termination word or the quiet one.
    if unsafe { stopped(search.stop) } {
        return Err(OUT_OF_STEPS);
    }
    Ok(STEP_CHUNK)
}

/// How many entries the compiled code's two stacks start with.
const STACK_AT_FIRST: usize = 64;

/// What the engine's answers to compiled code read ([`ir::Search::context`]).
#[derive(Debug)]
pub(super) struct Context<'a> {
    pub(super) pattern: &'a Pattern,
    pub(super) flags: Flags,
}

/// The semantic matcher over the subject `search` describes, with the pattern its context names.
///
/// # Safety
/// `search` is one [`Program::native`] laid out over a subject of `U`, live for `'a`, its context
/// a [`Context`] that outlives it.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
unsafe fn matcher_of<'a, U: Unit>(search: *const ir::Search) -> Matcher<'a, U> {
    // SAFETY: as the function's contract.
    let (search, context) = unsafe { (&*search, &*(*search).context.cast::<Context<'a>>()) };
    // SAFETY: the subject the search was laid out over, `len` units of `U` at `units`.
    let units = unsafe { std::slice::from_raw_parts(search.units.cast::<U>(), search.len) };
    Matcher::over(context.pattern, context.flags, units)
}

/// [`ir::Search::folds_equal`], whether two runs match under `i`'s case rule.
///
/// # Safety
/// `search` is the one [`Program::native`] laid out, for the length of the call, and both runs lie
/// inside its subject.
#[rockjumper_jit::jit_abi]
unsafe fn folds_equal<U: Unit>(
    search: *const ir::Search,
    a: usize,
    b: usize,
    length: usize,
) -> usize {
    // SAFETY: as the function's contract.
    let matcher = unsafe { matcher_of::<U>(search) };
    usize::from(matcher.units_equal(a, b, length))
}

/// [`ir::Search::one_step`], whether the class `node` holds the character at `at`.
///
/// # Safety
/// `search` is the one [`Program::native`] laid out, for the length of the call.
#[rockjumper_jit::jit_abi]
unsafe fn one_step<U: Unit>(search: *const ir::Search, node: u32, at: usize) -> usize {
    // SAFETY: as the function's contract.
    let matcher = unsafe { matcher_of::<U>(search) };
    match matcher.one_step(NodeId::from_index(node), at) {
        Ok(Some(next)) => next,
        Ok(None) => ir::NO_STEP,
        Err(_) => ir::STEP_FAILED,
    }
}

/// A search's attempts in machine code ([`ir::Code::run`]), the [`ir::Search`] laid out once.
pub(super) struct Native<'a> {
    code: &'a ir::Code,
    /// The buffers and the search pointing into them, held exclusively.
    scratch: &'a mut Scratch,
}

/// What [`Native::scan`] answers.
pub(super) type Scanned = Result<Result<(usize, usize), ()>, &'static str>;

impl Native<'_> {
    /// A match from `start` to `end`, written beside the groups' spans in the registers.
    #[inline(always)]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub(super) fn matched(&mut self, start: usize, end: usize) {
        // SAFETY: the registers are `ir.registers` long, two at least, the whole match's pair, and
        // the search's pointer to them is the one `Program::native` took from the scratch this
        // holds, which nothing has resized since.
        unsafe {
            self.scratch.search.registers.write(start as u32);
            self.scratch.search.registers.add(1).write(end as u32);
        }
    }

    /// Attempts from `at` to `last` by the code, answering the match or `Err`.
    ///
    /// The span of the match, `Err(())` for none, and the outer `Err` for a pause or a failure.
    ///
    /// [`OUT_OF_STEPS`] where the search pauses for the engine, at [`Native::paused_at`].
    #[inline(always)]
    pub(super) fn scan(&mut self, at: usize, last: usize) -> Scanned {
        let search = &mut self.scratch.search;
        search.start = at;
        search.last = last;
        loop {
            let search = &mut self.scratch.search;
            let from = search.start;
            // SAFETY: the search was laid out by `Program::native` over a subject of `U`, the width
            // the code was compiled for, and `from <= last <= len`, the scan asking for no position
            // past the end. The registers are `ir.registers` long. The choice stack is two words an
            // entry and the log one, both held by `self.scratch` and touched by nothing else while
            // the code runs. `one_step::<U>` and `folds_equal::<U>` read the context, which
            // outlives `self`.
            let answer = unsafe { self.code.run(search, from) };
            if answer >= 0 {
                return Ok(Ok((self.scratch.search.start, answer as usize)));
            }
            match answer {
                ir::NO_MATCH => return Ok(Err(())),
                // The attempt at `start` again, with room.
                ir::OUT_OF_SPACE => self.grow()?,
                ir::TOO_LONG => return Err(OUT_OF_STEPS),
                _ => return Err("this pattern took too long to match"),
            }
        }
    }

    /// [`Native::scan`] that goes on past each non-empty match, its span written to `batch`, as
    /// long as there is room, answering how many it wrote beside what it answers.
    #[inline(always)]
    pub(super) fn scan_spans(
        &mut self,
        at: usize,
        last: usize,
        batch: &mut [u32],
    ) -> (Scanned, usize) {
        /// The room taken back when the scan is over, also where a panic unwinds it, since the
        /// engine goes on after one and the next search must answer its first match.
        struct Batched<'n, 'a>(&'n mut Native<'a>);
        impl Drop for Batched<'_, '_> {
            fn drop(&mut self) {
                self.0.scratch.search.batch = std::ptr::null_mut();
                self.0.scratch.search.batch_end = std::ptr::null_mut();
            }
        }
        let room = batch.as_mut_ptr_range();
        self.scratch.search.batch = room.start;
        self.scratch.search.batch_end = room.end;
        let batched = Batched(self);
        let answer = batched.0.scan(at, last);
        // SAFETY: the code wrote only below `batch_end`, a pair at a time from `batch`'s start.
        let written = unsafe { batched.0.scratch.search.batch.offset_from(room.start) } as usize;
        drop(batched);
        (answer, written / 2)
    }

    /// Where a scan that paused for the engine goes on from, the attempt it stopped in.
    #[inline]
    pub(super) fn paused_at(&self) -> usize {
        self.scratch.search.start
    }

    /// Both stacks doubled after an attempt filled one, within the loop's limits.
    #[cold]
    #[inline(never)]
    fn grow(&mut self) -> Result<(), &'static str> {
        let scratch = &mut *self.scratch;
        let (choices, undo) = (scratch.stack.len(), scratch.log.len() * 2);
        if choices > MAX_CHOICES || undo > MAX_UNDO {
            return Err(SPACE_ERROR);
        }
        scratch.stack.resize(choices * 2, 0);
        scratch.log.resize(undo, 0);
        scratch.stacks_laid_out();
        Ok(())
    }
}

impl<U: Unit> super::search::Attempts<U> for Native<'_> {
    #[inline(always)]
    fn attempt(&mut self, _: &[U], at: usize) -> Result<Option<usize>, &'static str> {
        // [`Native::scan`] of the one position, written out, a tokenizer's sticky searches are
        // nearly all this, and the scan's answer cost them five instructions each.
        self.scratch.search.last = at;
        loop {
            self.scratch.search.start = at;
            // SAFETY: as `Native::scan`'s, from `at` to `at`.
            let answer = unsafe { self.code.run(&mut self.scratch.search, at) };
            if answer >= 0 {
                return Ok(Some(answer as usize));
            }
            match answer {
                ir::NO_MATCH => return Ok(None),
                ir::OUT_OF_SPACE => self.grow()?,
                ir::TOO_LONG => return Err(OUT_OF_STEPS),
                _ => return Err("this pattern took too long to match"),
            }
        }
    }

    #[inline(always)]
    fn spent(&self, cost: &crate::regexp::cost::Handle) {
        crate::regexp::cost::attempt(cost, 0, false);
    }

    #[inline(always)]
    fn parked(&self) -> Option<usize> {
        Some(self.scratch.search.parked)
    }
}

/// A search's attempts by the loop ([`Program::execute`]), the matcher made once.
pub(super) struct Looped<'a, U: Unit> {
    program: &'a Program,
    matcher: Matcher<'a, U>,
    scratch: &'a mut Scratch,
}

impl<U: Unit> super::search::Attempts<U> for Looped<'_, U> {
    #[inline]
    fn attempt(&mut self, _: &[U], at: usize) -> Result<Option<usize>, &'static str> {
        let scratch = &mut *self.scratch;
        scratch.registers.clear();
        scratch.registers.resize(self.program.ir.registers, UNSET);
        scratch.undo.clear();
        scratch.choices.clear();
        self.matcher.steps = 0;
        self.program.execute(&mut self.matcher, scratch, at)
    }

    #[inline(always)]
    fn spent(&self, cost: &crate::regexp::cost::Handle) {
        crate::regexp::cost::attempt(cost, self.matcher.steps, false);
    }
}

/// Attempts that park the search behind a run ([`Compiler::park`]).
pub(super) struct Parked<'a, A> {
    pub(super) attempts: A,
    pub(super) atom: &'a Atom,
}

impl<U: Unit, A: super::search::Attempts<U>> super::search::Attempts<U> for Parked<'_, A> {
    #[inline(always)]
    fn attempt(&mut self, units: &[U], at: usize) -> Result<Option<usize>, &'static str> {
        self.attempts.attempt(units, at)
    }

    #[inline(always)]
    fn spent(&self, cost: &crate::regexp::cost::Handle) {
        self.attempts.spent(cost);
    }

    #[inline(always)]
    fn resume(&self, units: &[U], at: usize, step: usize, flags: Flags) -> usize {
        let parked = self
            .attempts
            .parked()
            .unwrap_or_else(|| extent(self.atom, units, at, flags.unicode_mode()));
        (at + step).max(parked)
    }
}

impl Match {
    /// Whether the search paused where its steps ran out, for the engine to look and lend more.
    #[inline]
    pub(crate) fn steps_ran_out(&self) -> bool {
        self.program.ran_out()
    }

    /// `chunks` of [`ir::STEP_CHUNK`] steps lent to the searches after a pause, each refill reading
    /// the host's termination word at `stop` first.
    pub(crate) fn lend_steps(&mut self, chunks: u64, stop: *const u32) {
        self.program.lend(chunks, stop);
    }

    /// The chunks the searches took of what was lent, the lending ended.
    #[inline]
    pub(crate) fn settle_steps(&mut self) -> u64 {
        if self.program.lent == 0 {
            return 0;
        }
        self.program.settle()
    }

    /// The span of `group` in the last match, zero for the whole, `None` where unset.
    #[inline(always)]
    #[must_use]
    pub(crate) fn span(&self, group: usize) -> Option<(u32, u32)> {
        let registers = &self.program.registers;
        let (from, to) = (registers[group * 2], registers[group * 2 + 1]);
        (from != UNSET && to != UNSET).then_some((from, to))
    }

    /// The groups' registers after the whole match's, [`UNSET`] where a group took no part.
    #[inline(always)]
    #[must_use]
    pub(crate) fn group_registers(&self) -> &[u32] {
        &self.program.registers[2..]
    }

    /// The whole match's span, which every match has.
    #[inline(always)]
    #[must_use]
    pub(crate) fn whole(&self) -> (u32, u32) {
        (self.program.registers[0], self.program.registers[1])
    }

    /// A match from `start` to `end`, with its groups' spans from the registers.
    #[inline(always)]
    pub(crate) fn matched(&mut self, start: usize, end: usize) {
        let registers = &mut self.program.registers;
        if registers.len() < 2 {
            registers.resize(2, UNSET);
        }
        registers[0] = start as u32;
        registers[1] = end as u32;
    }

    /// The tree matcher's spans, which it keeps as a list, written into the registers.
    pub(super) fn adopt_tree_spans(&mut self) {
        let registers = &mut self.program.registers;
        registers.clear();
        for span in &self.spans {
            let (from, to) = span.unwrap_or((UNSET, UNSET));
            registers.extend([from, to]);
        }
    }

    /// The engine's search for compiled JavaScript ([`ir::Fast`]), laid out once for good.
    pub(crate) fn for_compiled_code() -> Box<Self> {
        let mut found = Box::<Self>::default();
        found.program.make_room(FAST_REGISTERS);
        found.program.search.registers = found.program.registers.as_mut_ptr();
        found
    }

    /// The search [`Match::for_compiled_code`] laid out.
    pub(crate) fn compiled_search(&mut self) -> *mut ir::Search {
        &raw mut self.program.search
    }

    /// Every group's span, the whole match first, for the tests that compare matchers.
    #[cfg(test)]
    pub(crate) fn spans_of(&self, groups: usize) -> Vec<Option<(u32, u32)>> {
        (0..=groups).map(|group| self.span(group)).collect()
    }
}

impl Scratch {
    /// Points the search at the two stacks as they are now.
    fn stacks_laid_out(&mut self) {
        let (stack, log) = (self.stack.as_mut_ptr_range(), self.log.as_mut_ptr_range());
        (self.search.choices, self.search.choices_end) = (stack.start, stack.end);
        (self.search.undo, self.search.undo_end) = (log.start, log.end);
    }

    /// Room for `registers` registers and the stacks' first entries, grown once for good.
    #[cold]
    #[inline(never)]
    fn make_room(&mut self, registers: usize) {
        if self.registers.len() < registers {
            self.registers.resize(registers, UNSET);
        }
        if self.stack.is_empty() {
            self.stack.resize(2 * STACK_AT_FIRST, 0);
            self.log.resize(STACK_AT_FIRST, 0);
            self.stacks_laid_out();
        }
    }

    fn set(&mut self, register: u32, value: u32) -> Result<(), &'static str> {
        let slot = &mut self.registers[register as usize];
        if *slot != value {
            if !self.choices.is_empty() {
                if self.undo.len() >= MAX_UNDO {
                    return Err(SPACE_ERROR);
                }
                self.undo.push(Undo {
                    register,
                    value: *slot,
                });
            }
            *slot = value;
        }
        Ok(())
    }

    fn push(&mut self, choice: Choice) -> Result<(), &'static str> {
        if self.choices.len() >= MAX_CHOICES {
            return Err(SPACE_ERROR);
        }
        self.choices.push(choice);
        Ok(())
    }

    fn rewind(&mut self, mark: usize) {
        while self.undo.len() > mark {
            let Undo { register, value } =
                self.undo.pop().expect("the log is longer than the mark");
            self.registers[register as usize] = value;
        }
    }
}

struct Compiler<'a> {
    // The translation never reads a subject, so the width it is written against does not matter.
    // The two widths meet only in `match_at`.
    matcher: Matcher<'a, u16>,
    ops: Vec<Op>,
    atoms: Vec<Atom>,
    guards: Vec<ir::Guard>,
    tables: Vec<u32>,
    wide_tables: Vec<Box<[(u32, u32)]>>,
    registers: u32,
    /// Where each branch of the pattern's own alternation begins ([`Compiler::park`]).
    branches: Vec<usize>,
    /// Whether what is emitted now reads backwards, a lookbehind's body.
    backwards: bool,
}

impl Program {
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(crate) fn compile(pattern: &Pattern, flags: Flags) -> Option<Self> {
        if pattern.len() > MAX_PROGRAM || pattern.group_count() > 256 {
            return None;
        }
        let mut compiler = Compiler {
            matcher: Matcher {
                pattern,
                flags,
                subject: Subject {
                    units: &[0u16; 0][..],
                    unicode: flags.unicode_mode(),
                },
                captures: Vec::new(),
                saves: Vec::new(),
                steps: 0,
                budget: super::Budget::NONE,
                backwards: false,
                clears: rustc_hash::FxHashMap::default(),
            },
            ops: Vec::new(),
            atoms: Vec::new(),
            guards: Vec::new(),
            tables: Vec::new(),
            wide_tables: Vec::new(),
            registers: ((pattern.group_count() + 1) * 2) as u32,
            branches: Vec::new(),
            backwards: false,
        };
        compiler.emit(pattern.root, 0)?;
        compiler.ops.push(Op::Accept);
        compiler.settle_drains();
        let park = compiler.park();
        // `ROCKJUMPER_REGEXP_DUMP` writes the instructions out.
        if crate::regexp::cost::dumping() {
            eprintln!(
                "  program for /{:?}/ — {} instructions",
                pattern.root,
                compiler.ops.len()
            );
            for (at, op) in compiler.ops.iter().enumerate() {
                eprintln!("    {at:>4}  {op:?}");
            }
        }
        Some(Self {
            park,
            ir: ir::Program {
                first: None,
                second: None,
                least: 0,
                scans: false,
                park,
                ops: compiler.ops.into(),
                atoms: compiler.atoms.into(),
                guards: compiler.guards.into(),
                tables: compiler.tables.into(),
                wide_tables: compiler.wide_tables.into(),
                registers: compiler.registers as usize,
            },
            searches: std::cell::Cell::new(0),
            native: [std::cell::OnceCell::new(), std::cell::OnceCell::new()],
            parked_native: [std::cell::OnceCell::new(), std::cell::OnceCell::new()],
            context: std::cell::OnceCell::new(),
            label: None,
        })
    }

    /// The machine code from the second search on, compiled for `width`.
    ///
    /// A program the compiler declines stays the loop's. Asked of the program's own cell
    /// ([`Program::parked_code`]), else [`Program::prepare_cold`] runs.
    #[inline]
    pub(crate) fn prepare(
        &self,
        flags: Flags,
        width: ir::Width,
        arena: &mut rockjumper_jit::CodeArena,
    ) {
        if self.code_cell(width).get().is_some() {
            return;
        }
        self.prepare_cold(flags, width, arena);
    }

    /// The cell the machine code for `width` is kept in.
    #[inline(always)]
    fn code_cell(&self, width: ir::Width) -> &std::cell::OnceCell<Option<ir::Code>> {
        if self.park.is_some() {
            &self.parked_native[width as usize]
        } else {
            &self.native[width as usize]
        }
    }

    /// Names the machine code this compiles, for a profile ([`Program::label`]).
    pub(crate) fn label(&mut self, label: &str) {
        self.label = Some(label.into());
    }

    /// [`Program::prepare`] where nothing is compiled yet, counted, then compiled.
    #[cold]
    #[inline(never)]
    fn prepare_cold(&self, flags: Flags, width: ir::Width, arena: &mut rockjumper_jit::CodeArena) {
        let cell = self.code_cell(width);
        if cell.get().is_some() {
            return;
        }
        let searches = self.searches.get();
        if searches < COMPILED_AFTER {
            self.searches.set(searches + 1);
            return;
        }
        let mode = ir::Mode {
            unicode: flags.unicode_mode(),
            multiline: flags.contains(Flags::MULTILINE),
            ignore_case: flags.contains(Flags::IGNORE_CASE),
            word_folds: flags.contains(Flags::IGNORE_CASE) && flags.unicode_mode(),
        };
        cell.get_or_init(|| {
            ir::compile(
                &self.ir,
                mode,
                width,
                arena,
                self.label.as_deref().unwrap_or_default(),
            )
        });
    }

    /// A parking program's machine code for `width`, where [`Program::prepare`] compiled it.
    #[inline(always)]
    pub(super) fn parked_code(&self, width: ir::Width) -> Option<&ir::Code> {
        self.parked_native[width as usize]
            .get()
            .and_then(Option::as_ref)
    }

    /// Whether a failed attempt says where the next match can begin, see [`Compiler::park`].
    #[inline(always)]
    pub(super) fn parks(&self) -> bool {
        self.park.is_some()
    }

    /// No parking for a sticky or start-anchored search, decided once at the plan.
    pub(crate) fn unpark(&mut self) {
        self.park = None;
        self.ir.park = None;
    }

    /// The code scans for itself ([`ir::Search::last`]), where the pattern has many positions.
    ///
    /// `second` is what every match has as its second unit, where [`Start::window`] knows.
    ///
    /// [`Start::window`]: crate::regexp::start::Start::window
    pub(crate) fn scans(
        &mut self,
        first: Option<&crate::regexp::start::First>,
        second: Option<&crate::regexp::start::First>,
        least: u32,
    ) {
        let guard = |set: &crate::regexp::start::First| ir::Guard {
            ascii: set.bits(),
            high: set.high(),
            wide: None,
        };
        self.ir.scans = true;
        self.ir.least = least;
        self.ir.first = first.map(guard);
        self.ir.second = second.map(guard);
    }

    /// The atom a failed attempt parks the search behind ([`Compiler::park`]).
    #[inline(always)]
    pub(super) fn parked_behind(&self) -> Option<&Atom> {
        self.park.map(|park| &self.ir.atoms[park.atom as usize])
    }

    /// Whether the code skips on from a failed attempt by vector ([`ir::Program::skips_by_vector`]).
    pub(crate) fn skips_by_vector(&self, width: ir::Width, unicode: bool) -> bool {
        self.ir.skips_by_vector(width, unicode)
    }

    /// What compiled JavaScript searches with for `width` ([`ir::Fast`]).
    ///
    /// Only where the code fits [`FAST_REGISTERS`]. `scans` says the code scans for itself.
    pub(crate) fn fast(
        &self,
        pattern: &Pattern,
        flags: Flags,
        width: ir::Width,
        least: u32,
        scans: bool,
    ) -> Option<ir::Fast> {
        type OneStep = rockjumper_jit::jit_fn!(unsafe fn(*const ir::Search, u32, usize) -> usize);
        type FoldsEqual =
            rockjumper_jit::jit_fn!(unsafe fn(*const ir::Search, usize, usize, usize) -> usize);
        // A program that parks has its code apart, which parks a scan of its own too.
        let code = self.code(width).or_else(|| self.parked_code(width))?;
        if self.ir.registers > FAST_REGISTERS {
            return None;
        }
        let context = self.context.get_or_init(|| {
            // SAFETY: the pattern is the plan's, in the same box as this program, and the context
            // is read only by a search of this program's code, which runs while the plan is held.
            unsafe {
                std::mem::transmute::<Context<'_>, Context<'static>>(Context { pattern, flags })
            }
        });
        let mode = if flags.any(Flags::GLOBAL.union(Flags::STICKY)) {
            ir::FAST_SWEEPS
        } else {
            0
        } | if flags.contains(Flags::GLOBAL) {
            ir::FAST_GLOBAL
        } else {
            0
        } | if flags.unicode_mode() {
            ir::FAST_UNICODE
        } else {
            0
        } | if scans { ir::FAST_SCANS } else { 0 };
        let (one_step, folds_equal): (OneStep, FoldsEqual) = match width {
            ir::Width::Narrow => (one_step::<u8>, folds_equal::<u8>),
            ir::Width::Wide => (one_step::<u16>, folds_equal::<u16>),
        };
        Some(ir::Fast {
            entry: code.entry(),
            data: code.data(),
            one_step: Some(one_step),
            folds_equal: Some(folds_equal),
            context: (&raw const *context).cast(),
            least,
            mode,
        })
    }

    /// The machine code for subjects of `width`, where [`Program::prepare`] has compiled it.
    #[inline(always)]
    pub(crate) fn code(&self, width: ir::Width) -> Option<&ir::Code> {
        self.native[width as usize].get().and_then(Option::as_ref)
    }

    /// A search's attempts by `code` over `units`, the scratch's [`ir::Search`] pointed at it.
    #[inline(always)]
    pub(super) fn native<'a, U: Unit>(
        &self,
        code: &'a ir::Code,
        context: &'a Context<'a>,
        units: &'a [U],
        scratch: &'a mut Scratch,
    ) -> Native<'a> {
        if scratch.registers.len() < self.ir.registers || scratch.stack.is_empty() {
            scratch.make_room(self.ir.registers);
        }
        let registers = scratch.registers.as_mut_ptr();
        let search = &mut scratch.search;
        search.units = units.as_ptr().cast();
        search.len = units.len();
        search.registers = registers;
        search.one_step = one_step::<U>;
        search.folds_equal = folds_equal::<U>;
        search.context = (&raw const *context).cast();
        Native { code, scratch }
    }

    /// A search's attempts by the loop, over `units`.
    #[inline(always)]
    pub(super) fn looped<'a, U: Unit>(
        &'a self,
        context: &Context<'a>,
        units: &'a [U],
        scratch: &'a mut Scratch,
    ) -> Looped<'a, U> {
        Looped {
            program: self,
            matcher: Matcher::over(context.pattern, context.flags, units),
            scratch,
        }
    }

    /// One attempt at `start`, by machine code or the loop, for the tests.
    #[cfg(test)]
    pub(super) fn match_at<U: Unit>(
        &self,
        pattern: &Pattern,
        flags: Flags,
        units: &[U],
        start: usize,
        found: &mut Match,
    ) -> Result<bool, &'static str> {
        use super::search::Attempts;
        let context = Context { pattern, flags };
        let end = loop {
            let end = match self.code(U::WIDTH).or_else(|| self.parked_code(U::WIDTH)) {
                Some(code) => self
                    .native(code, &context, units, &mut found.program)
                    .attempt(units, start),
                None => self
                    .looped(&context, units, &mut found.program)
                    .attempt(units, start),
            };
            match end {
                // No engine to look, the steps lent without end.
                Err(message) if message == OUT_OF_STEPS => {
                    found.program.lend(u64::MAX, super::search::quiet_word());
                }
                end => break end?,
            }
        };
        found.program.settle();
        let Some(end) = end else { return Ok(false) };
        found.matched(start, end);
        Ok(true)
    }

    /// The search's steps ([`Scratch::search`]), spent from a register.
    ///
    /// `run_ops` holds what is left in a local and `execute` writes it back.
    fn execute<U: Unit>(
        &self,
        matcher: &mut Matcher<'_, U>,
        scratch: &mut Scratch,
        start: usize,
    ) -> Result<Option<usize>, &'static str> {
        let mut left = scratch.search.steps;
        let before = left;
        let out = self.run_ops(matcher, scratch, start, &mut left);
        scratch.search.steps = left;
        // What the attempt took, for the report, the refills' chunks aside.
        matcher.steps = before.saturating_sub(left);
        out
    }

    #[inline]
    fn consume<U: Unit>(
        &self,
        atom: u32,
        at: usize,
        matcher: &Matcher<'_, U>,
    ) -> Result<Option<usize>, &'static str> {
        let Some(unit) = matcher.subject.units.get(at).map(|&unit| unit.wide()) else {
            return Ok(None);
        };
        match self.ir.atoms[atom as usize] {
            Atom::Char(expected) => {
                if !matcher.subject.unicode || !(0xd800..0xdc00).contains(&unit) {
                    Ok((unit == expected).then_some(at + 1))
                } else {
                    Ok(matcher
                        .subject
                        .at(at)
                        .and_then(|(value, next)| (value == expected).then_some(next)))
                }
            }
            Atom::Set { ascii, .. } if unit < 128 => {
                Ok((ascii[(unit >> 6) as usize] & (1u64 << (unit & 63)) != 0).then_some(at + 1))
            }
            // The character decoded once, a surrogate pair is one in Unicode mode, and looked up.
            Atom::Set {
                wide: Some(ref wide),
                ..
            } => Ok(matcher
                .subject
                .at(at)
                .and_then(|(code, next)| super::ranges_hold(wide, code).then_some(next))),
            Atom::Set { node, .. } => matcher.one_step(NodeId::from_index(node), at),
        }
    }

    /// [`Program::consume`] read backwards, the character ending at `at`, where it begins.
    fn consume_before<U: Unit>(
        &self,
        atom: u32,
        at: usize,
        matcher: &Matcher<'_, U>,
    ) -> Option<usize> {
        let (code, before) = matcher.subject.before(at)?;
        let held = match self.ir.atoms[atom as usize] {
            Atom::Char(expected) => code == expected,
            Atom::Set { ascii, .. } if code < 128 => {
                ascii[(code >> 6) as usize] & (1u64 << (code & 63)) != 0
            }
            Atom::Set {
                wide: Some(ref wide),
                ..
            } => super::ranges_hold(wide, code),
            Atom::Set { node, .. } => {
                return matcher.one_step_before(NodeId::from_index(node), at);
            }
        };
        held.then_some(before)
    }

    /// Whether the character at `at` is one the guarded branch can begin with.
    #[inline]
    fn guard_holds<U: Unit>(&self, id: u32, matcher: &Matcher<'_, U>, at: usize) -> bool {
        guard_holds(&self.ir.guards[id as usize], &matcher.subject, at)
    }

    /// Where a [`Op::Dispatch`] sends a character from 128 up, [`NO_TARGET`] for none.
    #[inline]
    fn wide_target<U: Unit>(&self, table: u32, matcher: &Matcher<'_, U>, at: usize) -> Option<u32> {
        let runs = &self.ir.wide_tables[table as usize];
        if runs.is_empty() {
            return None;
        }
        let (code, _) = matcher.subject.at(at)?;
        // The first run begins at 128, which no character asked about here is below.
        let run = runs.partition_point(|&(from, _)| from <= code) - 1;
        Some(runs[run].1)
    }

    fn run_ops<U: Unit>(
        &self,
        matcher: &Matcher<'_, U>,
        scratch: &mut Scratch,
        start: usize,
        left: &mut u64,
    ) -> Result<Option<usize>, &'static str> {
        let mut pc = 0usize;
        let mut at = start;
        macro_rules! step {
            () => {{
                if *left == 0 {
                    *left = refill(&mut scratch.search)?;
                }
                *left -= 1;
            }};
        }
        'execute: loop {
            step!();
            let mut failed = false;
            debug_assert!(pc < self.ir.ops.len(), "a program ran off its own end");
            // SAFETY: every target written into the program is an index `Compiler::emit` has handed
            // out or is about to, `Fork`, `Jump`, a `Repeat`'s exit, a `Next`'s head and a `Look`'s
            // exit are all `self.ops.len()` at the moment they are written, and `compile` appends
            // `Op::Accept` last, so each of them names an instruction that exists. `pc` starts at
            // zero and otherwise only takes one of those or `pc + 1`, and `pc + 1` from the
            // instruction before `Accept` is `Accept`, which returns. The assertion above is what
            // says so in a debug build.
            match *unsafe { self.ir.ops.get_unchecked(pc) } {
                Op::Atom(atom) => match self.consume(atom, at, matcher)? {
                    Some(next) => at = next,
                    None => failed = true,
                },
                Op::Assert(assertion) => {
                    failed = !matcher.assertion_holds(to_syntax(assertion), at);
                }
                Op::Dispatch { table } => {
                    // Past the end there is no unit to look up, and the chain from the top is the
                    // answer it would have given.
                    let target = match matcher.subject.units.get(at).map(|&unit| unit.wide()) {
                        Some(unit) if unit < 128 => {
                            Some(self.ir.tables[table as usize * 128 + unit as usize])
                        }
                        Some(_) => self.wide_target(table, matcher, at),
                        None => None,
                    };
                    if let Some(target) = target {
                        if target == NO_TARGET {
                            failed = true;
                        } else {
                            pc = target as usize;
                            continue;
                        }
                    }
                }
                Op::Guard { id, other } => {
                    if !self.guard_holds(id, matcher, at) {
                        if other == NO_TARGET {
                            failed = true;
                        } else {
                            pc = other as usize;
                            continue;
                        }
                    }
                }
                Op::Save(register) => scratch.set(register, at as u32)?,
                Op::Clear { from, to } => {
                    for register in from..to {
                        scratch.set(register, UNSET)?;
                    }
                }
                Op::Fork(other) => scratch.push(Choice {
                    kind: ChoiceKind::Branch,
                    pc: other,
                    at: at as u32,
                    undo: scratch.undo.len(),
                    left: 0,
                })?,
                Op::Jump(target) => {
                    pc = target as usize;
                    continue;
                }
                Op::Init(register) => scratch.set(register, 0)?,
                Op::Repeat {
                    register,
                    min,
                    max,
                    greedy,
                    exit,
                } => {
                    let count = scratch.registers[register as usize];
                    if count >= max {
                        pc = exit as usize;
                        continue;
                    }
                    if count >= min {
                        let (next, later) = if greedy {
                            (pc + 1, exit as usize)
                        } else {
                            (exit as usize, pc + 1)
                        };
                        scratch.push(Choice {
                            kind: ChoiceKind::Branch,
                            pc: later as u32,
                            at: at as u32,
                            undo: scratch.undo.len(),
                            left: 0,
                        })?;
                        pc = next;
                        continue;
                    }
                }
                Op::Next {
                    register,
                    min,
                    head,
                    empty,
                    bounded,
                } => {
                    let count = scratch.registers[register as usize];
                    if empty
                        && count >= min
                        && scratch.registers[register as usize + 1] == at as u32
                    {
                        // An optional empty turn fails, allowing another alternative in its body.
                        failed = true;
                    } else {
                        if bounded || count < min {
                            scratch.set(register, count + 1)?;
                        }
                        pc = head as usize;
                        continue;
                    }
                }
                Op::Run {
                    atom,
                    min,
                    max,
                    greedy,
                    drain,
                } => {
                    let mut count = 0;
                    let limit = if greedy { max } else { min };
                    while count < limit {
                        step!();
                        let Some(next) = self.consume(atom, at, matcher)? else {
                            break;
                        };
                        at = next;
                        count += 1;
                    }
                    if count < min {
                        failed = true;
                    } else {
                        let left = if greedy { count - min } else { max - count };
                        if left > 0 {
                            // Giving characters back where it cannot help is a choice of nothing or
                            // of the run's start.
                            if drain == Drain::Every {
                                scratch.push(Choice {
                                    kind: if greedy {
                                        ChoiceKind::Shorten
                                    } else {
                                        ChoiceKind::Lengthen
                                    },
                                    pc: pc as u32,
                                    at: at as u32,
                                    undo: scratch.undo.len(),
                                    left,
                                })?;
                            } else if drain == Drain::Entry {
                                scratch.push(Choice {
                                    kind: ChoiceKind::Branch,
                                    pc: pc as u32 + 1,
                                    at: (at - left as usize) as u32,
                                    undo: scratch.undo.len(),
                                    left: 0,
                                })?;
                            }
                        }
                    }
                }
                Op::Backref { group } => {
                    let (from, to) = (
                        scratch.registers[group as usize * 2],
                        scratch.registers[group as usize * 2 + 1],
                    );
                    if from != UNSET && to != UNSET {
                        let (from, length) = (from as usize, (to - from) as usize);
                        if at + length <= matcher.subject.units.len()
                            && matcher.units_equal(from, at, length)
                            && !matcher.subject.splits_pair(at + length)
                        {
                            at += length;
                        } else {
                            failed = true;
                        }
                    }
                }
                Op::Look { negative, exit } => scratch.push(Choice {
                    kind: ChoiceKind::Look { negative },
                    pc: exit,
                    at: at as u32,
                    undo: scratch.undo.len(),
                    left: 0,
                })?,
                Op::LookEnd => {
                    // The body matched, so the assertion drops everything it pushed.
                    let mut frame = None;
                    while let Some(choice) = scratch.choices.pop() {
                        if let ChoiceKind::Look { negative } = choice.kind {
                            frame = Some((negative, choice));
                            break;
                        }
                    }
                    let Some((negative, choice)) = frame else {
                        return Err("a lookahead ended outside one");
                    };
                    // It consumes nothing either way.
                    at = choice.at as usize;
                    if negative {
                        // The body matched, so the assertion does not hold, and a negative one
                        // keeps nothing, whatever its body captured.
                        scratch.rewind(choice.undo);
                        failed = true;
                    }
                }
                Op::Back { units } => match at.checked_sub(units as usize) {
                    Some(back) => at = back,
                    None => failed = true,
                },
                Op::AtomBefore(atom) => match self.consume_before(atom, at, matcher) {
                    Some(before) => at = before,
                    None => failed = true,
                },
                Op::RunBefore {
                    atom,
                    min,
                    max,
                    greedy,
                } => {
                    let mut count = 0;
                    let limit = if greedy { max } else { min };
                    while count < limit {
                        step!();
                        let Some(before) = self.consume_before(atom, at, matcher) else {
                            break;
                        };
                        at = before;
                        count += 1;
                    }
                    if count < min {
                        failed = true;
                    } else {
                        let left = if greedy { count - min } else { max - count };
                        if left > 0 {
                            scratch.push(Choice {
                                kind: if greedy {
                                    ChoiceKind::ShortenBefore
                                } else {
                                    ChoiceKind::LengthenBefore
                                },
                                pc: pc as u32,
                                at: at as u32,
                                undo: scratch.undo.len(),
                                left,
                            })?;
                        }
                    }
                }
                Op::BackrefBefore { group } => {
                    let (from, to) = (
                        scratch.registers[group as usize * 2],
                        scratch.registers[group as usize * 2 + 1],
                    );
                    if from != UNSET && to != UNSET {
                        let (from, length) = (from as usize, (to - from) as usize);
                        match at.checked_sub(length) {
                            Some(begin)
                                if matcher.units_equal(from, begin, length)
                                    && !matcher.subject.splits_pair(begin) =>
                            {
                                at = begin;
                            }
                            _ => failed = true,
                        }
                    }
                }
                Op::Accept => return Ok(Some(at)),
            }
            if !failed {
                pc += 1;
                continue;
            }
            while let Some(mut choice) = scratch.choices.pop() {
                step!();
                scratch.rewind(choice.undo);
                at = choice.at as usize;
                pc = choice.pc as usize;
                match choice.kind {
                    ChoiceKind::Branch => continue 'execute,
                    // The lookahead body ran out of matches, success for a negative assertion.
                    ChoiceKind::Look { negative } => {
                        if negative {
                            continue 'execute;
                        }
                        continue;
                    }
                    ChoiceKind::Shorten => {
                        at = if matcher.subject.unicode {
                            matcher
                                .subject
                                .before(at)
                                .expect("a shortened match has a character before its end")
                                .1
                                .max(start)
                        } else {
                            at - 1
                        };
                    }
                    ChoiceKind::Lengthen => {
                        let Op::Run { atom, .. } = self.ir.ops[pc] else {
                            unreachable!()
                        };
                        let Some(next) = self.consume(atom, at, matcher)? else {
                            continue;
                        };
                        at = next;
                    }
                    ChoiceKind::ShortenBefore => {
                        at = matcher
                            .subject
                            .at(at)
                            .expect(
                                "a shortened run read backwards has a character after its start",
                            )
                            .1;
                    }
                    ChoiceKind::LengthenBefore => {
                        let Op::RunBefore { atom, .. } = self.ir.ops[pc] else {
                            unreachable!()
                        };
                        let Some(before) = self.consume_before(atom, at, matcher) else {
                            continue;
                        };
                        at = before;
                    }
                }
                choice.left -= 1;
                if choice.left > 0 {
                    choice.at = at as u32;
                    scratch.push(choice)?;
                }
                pc += 1;
                continue 'execute;
            }
            return Ok(None);
        }
    }
}

impl Compiler<'_> {
    /// Every greedy run's [`Drain`], once the program is whole and what follows each is known.
    fn settle_drains(&mut self) {
        for at in 0..self.ops.len() {
            if let Op::Run {
                atom,
                min,
                max,
                greedy: true,
                ..
            } = self.ops[at]
            {
                let drain = self.drain_after(at, atom, min);
                self.ops[at] = Op::Run {
                    atom,
                    min,
                    max,
                    greedy: true,
                    drain,
                };
            }
        }
    }

    /// What giving characters back is worth to the run.
    ///
    /// Where what follows must consume something none of the run's characters can be, every retry
    /// fails at once. A `$` outside multiline mode or a `\b` after word characters likewise.
    fn drain_after(&self, at: usize, atom: u32, min: u32) -> Drain {
        let flags = self.matcher.flags;
        let body = &self.atoms[atom as usize];
        // A `\b` met before anything that could take one of the run's own characters, it is asked
        // at the position the retry is at.
        let mut boundary = false;
        let mut pc = at + 1;
        loop {
            match self.ops.get(pc) {
                Some(
                    Op::Save(_)
                    | Op::Clear { .. }
                    | Op::Init(_)
                    | Op::Assert(ir::Assertion::Start | ir::Assertion::NotWordBoundary),
                ) => {}
                Some(Op::Assert(ir::Assertion::End)) => {
                    if !flags.contains(Flags::MULTILINE) {
                        return Drain::Never;
                    }
                }
                Some(Op::Assert(ir::Assertion::WordBoundary)) => boundary = true,
                Some(&Op::Atom(next)) => {
                    if atoms_disjoint(body, &self.atoms[next as usize]) {
                        return Drain::Never;
                    }
                    break;
                }
                Some(&Op::Run {
                    atom: next,
                    min: required,
                    ..
                }) => {
                    if !atoms_disjoint(body, &self.atoms[next as usize]) {
                        break;
                    }
                    if required > 0 {
                        return Drain::Never;
                    }
                }
                _ => break,
            }
            pc += 1;
        }
        if boundary && self.holds_words_only(body) {
            if min > 0 {
                return Drain::Never;
            }
            if !self.matcher.subject.unicode {
                return Drain::Entry;
            }
        }
        Drain::Every
    }

    /// Whether every character `body` holds is one `\b` counts as a word character.
    fn holds_words_only(&self, body: &Atom) -> bool {
        let folds =
            self.matcher.flags.contains(Flags::IGNORE_CASE) && self.matcher.flags.unicode_mode();
        let word = |code: u32| {
            matches!(code, 0x30..=0x39 | 0x41..=0x5A | 0x5F | 0x61..=0x7A)
                || (folds && matches!(code, 0x017f | 0x212a))
        };
        match body {
            Atom::Char(code) => word(*code),
            Atom::Set {
                ascii,
                wide: Some(wide),
                ..
            } => {
                (0..128u32).all(|unit| {
                    ascii[(unit >> 6) as usize] & (1u64 << (unit & 63)) == 0 || word(unit)
                }) && wide
                    .iter()
                    .all(|&(low, high)| high < 128 || (low.max(128) == high && word(high)))
            }
            Atom::Set { .. } => false,
        }
    }

    /// The units a lookbehind's body reads, where each of its atoms is one unit and it holds
    /// nothing else, so it reads the same forwards from that many units before.
    ///
    /// In unicode mode only a character below the surrogates is one unit either way.
    fn behind_units(&self, body: NodeId) -> Option<u32> {
        let atoms = match self.matcher.pattern.node(body) {
            Node::Concat(list) => self.matcher.pattern.list(list),
            _ => std::slice::from_ref(&body),
        };
        let unicode = self.matcher.flags.unicode_mode();
        for &atom in atoms {
            let one = match self.matcher.pattern.node(atom) {
                Node::Char(code) => !unicode || code < 0xd800,
                Node::Dot | Node::Shorthand(_) | Node::Class { .. } => {
                    !unicode && self.matcher.is_simple(atom)
                }
                _ => false,
            };
            if !one {
                return None;
            }
        }
        let units = u32::try_from(atoms.len()).ok()?;
        (units <= ir::MAX_BEHIND).then_some(units)
    }

    /// The atom a failed attempt parks behind, a leading greedy run giving nothing back.
    ///
    /// No match begins inside the run, so the search resumes at its end. Needs only captures before
    /// it, no unanchored sibling or backreference, an unlimited simple run.
    fn park(&self) -> Option<ir::Park> {
        if self
            .ops
            .iter()
            .any(|op| matches!(op, Op::Backref { .. } | Op::BackrefBefore { .. }))
        {
            return None;
        }
        let starts = if self.branches.is_empty() {
            vec![0]
        } else {
            self.branches.clone()
        };
        let mut found = None;
        for mut pc in starts {
            while matches!(self.ops[pc], Op::Save(_)) {
                pc += 1;
            }
            match self.ops[pc] {
                // A branch that asserts the start of the input holds at no position the park skips,
                // they are all past it.
                Op::Assert(ir::Assertion::Start)
                    if !self.matcher.flags.contains(Flags::MULTILINE) => {}
                Op::Run {
                    atom,
                    max: u32::MAX,
                    greedy: true,
                    drain,
                    ..
                } if drain != Drain::Every && found.is_none() => {
                    found = Some(ir::Park {
                        atom,
                        op: u32::try_from(pc).ok()?,
                    });
                }
                _ => return None,
            }
        }
        found.filter(|park| {
            matches!(
                self.atoms[park.atom as usize],
                Atom::Char(_) | Atom::Set { wide: Some(_), .. }
            )
        })
    }

    /// Which ASCII units this node can consume, asked of the semantic matcher.
    fn ascii_of(&self, node: NodeId) -> [u64; 2] {
        let units: Vec<u16> = (0..128).collect();
        let checker = Matcher {
            pattern: self.matcher.pattern,
            flags: self.matcher.flags,
            subject: Subject {
                units: &units,
                unicode: self.matcher.subject.unicode,
            },
            captures: Vec::new(),
            saves: Vec::new(),
            steps: 0,
            budget: super::Budget::NONE,
            backwards: false,
            clears: rustc_hash::FxHashMap::default(),
        };
        let mut ascii = [0; 2];
        for unit in 0..128 {
            if checker.one_step(node, unit).unwrap_or(None).is_some() {
                ascii[unit >> 6] |= 1u64 << (unit & 63);
            }
        }
        ascii
    }

    /// What the first code unit of one branch of an alternation can be.
    ///
    /// Covers the shapes [`start::first_of`] gives up on, a property escape among
    /// them.
    ///
    /// [`start::first_of`]: crate::regexp::start::first_of
    fn branch_first(&self, node: NodeId) -> Option<crate::regexp::start::First> {
        if let Some(found) =
            crate::regexp::start::first_of(self.matcher.pattern, node, self.matcher.flags)
        {
            return Some(found);
        }
        self.matcher
            .is_simple(node)
            .then(|| crate::regexp::start::First::of(self.ascii_of(node), true))
    }

    /// Whether every match of `node` takes at least one code unit (`Op::Next`'s `empty`).
    fn consumes(&self, node: NodeId, depth: usize) -> bool {
        if depth > 64 || !node.is_some() {
            return false;
        }
        if self.matcher.is_simple(node) {
            return true;
        }
        match self.matcher.pattern.node(node) {
            Node::Concat(list) => self
                .matcher
                .pattern
                .list(list)
                .iter()
                .any(|&part| self.consumes(part, depth + 1)),
            Node::Alternation(list) => self
                .matcher
                .pattern
                .list(list)
                .iter()
                .all(|&part| self.consumes(part, depth + 1)),
            Node::Group { body, .. } => self.consumes(body, depth + 1),
            Node::Repeat { body, min, .. } => min > 0 && self.consumes(body, depth + 1),
            _ => false,
        }
    }

    /// What the first character of one branch of an alternation can be, see [`Leading`].
    fn leading(&self, node: NodeId) -> Option<Leading> {
        let first = self.branch_first(node)?;
        let wide = if first.high() {
            self.wide_first(node, 0)
        } else {
            None
        };
        let wide = wide.filter(|&(_, empty)| !empty).map(|(held, _)| {
            super::normalized(held)
                .into_iter()
                .filter(|&(_, high)| high >= 128)
                .map(|(low, high)| (low.max(128), high))
                .collect()
        });
        Some(Leading { first, wide })
    }

    /// The code points a match of `node` can begin with, and whether it matches nothing.
    ///
    /// Never less than can begin a match, `None` where the walk cannot say.
    fn wide_first(&self, node: NodeId, depth: usize) -> Option<(Vec<(u32, u32)>, bool)> {
        if depth > 64 {
            return None;
        }
        if !node.is_some() {
            return Some((Vec::new(), true));
        }
        if self.matcher.is_simple(node) {
            return Some((self.matcher.ranges(node)?, false));
        }
        match self.matcher.pattern.node(node) {
            Node::Empty | Node::Assertion(_) | Node::Look { .. } => Some((Vec::new(), true)),
            Node::Concat(list) => {
                let mut held = Vec::new();
                for &part in self.matcher.pattern.list(list) {
                    let (part, empty) = self.wide_first(part, depth + 1)?;
                    held.extend(part);
                    if !empty {
                        return Some((held, false));
                    }
                }
                Some((held, true))
            }
            Node::Alternation(list) => {
                let (mut held, mut empty) = (Vec::new(), false);
                for &part in self.matcher.pattern.list(list) {
                    let (part, may_be_empty) = self.wide_first(part, depth + 1)?;
                    held.extend(part);
                    empty |= may_be_empty;
                }
                Some((held, empty))
            }
            Node::Group {
                body,
                add_flags: 0,
                remove_flags: 0,
                ..
            } => self.wide_first(body, depth + 1),
            Node::Repeat { max: 0, .. } => Some((Vec::new(), true)),
            Node::Repeat { body, min, .. } => {
                let (held, empty) = self.wide_first(body, depth + 1)?;
                Some((held, empty || min == 0))
            }
            _ => None,
        }
    }

    fn atom(&mut self, node: NodeId) -> u32 {
        let atom = if let Node::Char(value) = self.matcher.pattern.node(node)
            && !self.matcher.flags.contains(Flags::IGNORE_CASE)
        {
            Atom::Char(value)
        } else if let Node::Char(value @ 0..=127) = self.matcher.pattern.node(node) {
            // ASCII literals have the same ASCII equivalents in all three case-folding modes.
            // Their non-ASCII equivalents, if any, still go through one_step when consumed.
            let mut ascii = [0; 2];
            for code in [
                (value as u8).to_ascii_lowercase(),
                (value as u8).to_ascii_uppercase(),
            ] {
                ascii[(code >> 6) as usize] |= 1u64 << (code & 63);
            }
            Atom::Set {
                node: node.index(),
                ascii,
                wide: None,
            }
        } else {
            // Asks the semantic matcher once for each ASCII input, exact under `/i` too.
            let units: Vec<u16> = (0..128).collect();
            let checker = Matcher {
                pattern: self.matcher.pattern,
                flags: self.matcher.flags,
                subject: Subject {
                    units: &units,
                    unicode: self.matcher.subject.unicode,
                },
                captures: Vec::new(),
                saves: Vec::new(),
                steps: 0,
                budget: super::Budget::NONE,
                backwards: false,
                clears: rustc_hash::FxHashMap::default(),
            };
            let mut ascii = [0; 2];
            for unit in 0..128 {
                if checker
                    .one_step(node, unit)
                    .expect("one step of a class repeats nothing")
                    .is_some()
                {
                    ascii[unit >> 6] |= 1u64 << (unit & 63);
                }
            }
            let wide = checker.ranges(node).map(Vec::into_boxed_slice);
            // The two answers for ASCII have to agree, or the ranges are not the class.
            debug_assert!(
                wide.as_ref().is_none_or(|wide| (0..128u32).all(|unit| {
                    super::ranges_hold(wide, unit)
                        == (ascii[(unit >> 6) as usize] & (1u64 << (unit & 63)) != 0)
                })),
                "the wide ranges agree with the ASCII table"
            );
            Atom::Set {
                node: node.index(),
                ascii,
                wide,
            }
        };
        let index = self.atoms.len() as u32;
        self.atoms.push(atom);
        index
    }

    fn emit(&mut self, node: NodeId, depth: usize) -> Option<()> {
        // As deep as the stack lets the matcher go, so a pattern nested past that is the matcher's
        // to refuse, and every shallower one runs as a program, which keeps its choices off the
        // stack.
        if !super::room(u32::try_from(depth).unwrap_or(u32::MAX)) || self.ops.len() >= MAX_PROGRAM {
            return None;
        }
        if !node.is_some() {
            return Some(());
        }
        if self.matcher.is_simple(node) {
            let atom = self.atom(node);
            self.ops.push(if self.backwards {
                Op::AtomBefore(atom)
            } else {
                Op::Atom(atom)
            });
            return Some(());
        }
        match self.matcher.pattern.node(node) {
            Node::Empty => {}
            Node::Assertion(assertion) => self.ops.push(Op::Assert(to_program(assertion))),
            // Backwards a sequence is read from its end.
            Node::Concat(list) if self.backwards => {
                for &part in self.matcher.pattern.list(list).iter().rev() {
                    self.emit(part, depth + 1)?;
                }
            }
            Node::Concat(list) => {
                for &part in self.matcher.pattern.list(list) {
                    self.emit(part, depth + 1)?;
                }
            }
            // Backwards a branch's first character is its last, so there is nothing to guard or
            // dispatch by, and every branch but the last is a choice.
            Node::Alternation(list) if self.backwards => {
                let parts = self.matcher.pattern.list(list);
                let mut ends = Vec::new();
                for (index, &part) in parts.iter().enumerate() {
                    let fork = (index + 1 < parts.len()).then(|| {
                        self.ops.push(Op::Fork(0));
                        self.ops.len() - 1
                    });
                    self.emit(part, depth + 1)?;
                    if let Some(fork) = fork {
                        ends.push(self.ops.len());
                        self.ops.push(Op::Jump(0));
                        self.ops[fork] = Op::Fork(self.ops.len() as u32);
                    }
                }
                let end = self.ops.len() as u32;
                for branch in ends {
                    self.ops[branch] = Op::Jump(end);
                }
            }
            Node::Alternation(list) => {
                let mut ends = Vec::new();
                let parts = self.matcher.pattern.list(list);
                // What each branch's first character can be.
                let firsts: Vec<Option<Leading>> =
                    parts.iter().map(|&part| self.leading(part)).collect();
                // Disjoint branches need no choice point, decided per branch.
                let overlaps: Vec<Option<usize>> = (0..parts.len())
                    .map(|index| match &firsts[index] {
                        Some(ours) => (index + 1..parts.len()).find(|&later| {
                            firsts[later]
                                .as_ref()
                                .is_none_or(|theirs| !ours.disjoint(theirs))
                        }),
                        None => (index + 1 < parts.len()).then_some(index + 1),
                    })
                    .collect();
                let settled: Vec<bool> = (0..parts.len())
                    .map(|index| firsts[index].is_some() && overlaps[index].is_none())
                    .collect();
                // A branch that is one atom already makes the same test the guard would, so it is
                // guarded only where the guard is replacing a `Fork` rather than adding to one.
                let guards: Vec<u32> = parts
                    .iter()
                    .zip(&firsts)
                    .zip(&settled)
                    .map(|((&part, first), &settled)| match first {
                        Some(first) if settled || !self.matcher.is_simple(part) => {
                            let id = self.guards.len() as u32;
                            self.guards.push(first.guard());
                            id
                        }
                        _ => NO_GUARD,
                    })
                    .collect();
                // Which branch each choice sends the search back to, skipping only past a guard.
                let fork_to: Vec<Option<usize>> = (0..parts.len())
                    .map(|index| match () {
                        () if settled[index] => None,
                        () if guards[index] != NO_GUARD => overlaps[index],
                        () => (index + 1 < parts.len()).then_some(index + 1),
                    })
                    .collect();
                // Dispatches by the first character where the branches are many ([`Op::Dispatch`]).
                let dispatch = (parts.len() >= DISPATCH_BRANCHES
                    && firsts.iter().filter(|first| first.is_some()).count() * 2 >= parts.len())
                .then(|| {
                    let table = (self.tables.len() / 128) as u32;
                    self.tables.resize(self.tables.len() + 128, NO_TARGET);
                    self.wide_tables.push(Box::new([]));
                    let at = self.ops.len();
                    self.ops.push(Op::Dispatch { table });
                    (table, at)
                });
                // Where each branch begins, for the table above and the choices.
                let mut heads = vec![0u32; parts.len()];
                let mut forks = Vec::new();
                // The guard goes *ahead* of the `Fork` that offers the branch after this one, so
                // that skipping this branch keeps the rest of them reachable, see [`Op::Guard`].
                let mut guard_slot = None;
                for (index, &part) in parts.iter().enumerate() {
                    heads[index] = self.ops.len() as u32;
                    if guards[index] != NO_GUARD {
                        guard_slot = Some(self.ops.len());
                        self.ops.push(Op::Guard {
                            id: guards[index],
                            other: NO_TARGET,
                        });
                    }
                    if let Some(to) = fork_to[index] {
                        forks.push((self.ops.len(), to));
                        self.ops.push(Op::Fork(0));
                    }
                    if depth == 0 {
                        self.branches.push(self.ops.len());
                    }
                    self.emit(part, depth + 1)?;
                    if index + 1 < parts.len() {
                        ends.push(self.ops.len());
                        self.ops.push(Op::Jump(0));
                        let next = self.ops.len() as u32;
                        if let Some(slot) = guard_slot.take() {
                            self.ops[slot] = Op::Guard {
                                id: guards[index],
                                other: next,
                            };
                        }
                    } else {
                        // The last branch has nowhere to go but a failure.
                        guard_slot = None;
                    }
                }
                for (slot, to) in forks {
                    self.ops[slot] = Op::Fork(heads[to]);
                }
                let end = self.ops.len() as u32;
                for branch in ends {
                    self.ops[branch] = Op::Jump(end);
                }
                if let Some((table, _)) = dispatch {
                    // Past the branch's guard, which the table has already checked.
                    let entries: Vec<u32> = heads
                        .iter()
                        .zip(&guards)
                        .map(|(&head, &guard)| head + u32::from(guard != NO_GUARD))
                        .collect();
                    // The first branch a unit could begin, an unguarded branch claiming every
                    // unclaimed unit.
                    for unit in 0..128u16 {
                        let slot = &mut self.tables[table as usize * 128 + unit as usize];
                        for (index, first) in firsts.iter().enumerate() {
                            if first.as_ref().is_none_or(|first| first.first.holds(unit)) {
                                *slot = entries[index];
                                break;
                            }
                        }
                    }
                    self.wide_tables[table as usize] = wide_dispatch(&firsts, &entries);
                }
            }
            Node::Group {
                body,
                index,
                add_flags: 0,
                remove_flags: 0,
                ..
            } => {
                // Backwards a group's end is met first.
                let (first, last) = if self.backwards {
                    (index * 2 + 1, index * 2)
                } else {
                    (index * 2, index * 2 + 1)
                };
                if index != 0 {
                    self.ops.push(Op::Save(first));
                }
                self.emit(body, depth + 1)?;
                if index != 0 {
                    self.ops.push(Op::Save(last));
                }
            }
            Node::Backreference(index) => self.ops.push(if self.backwards {
                Op::BackrefBefore { group: index }
            } else {
                Op::Backref { group: index }
            }),
            // A name no group carries by the end of the pattern refers to nothing, and matches it.
            Node::NamedBackreference(_) => {}
            // A lookbehind matches its body backwards. A body of one unit an atom reads the same
            // forwards from that many units before, which machine code runs too, and any other is
            // read backwards. A lookahead's body reads forwards wherever it stands.
            Node::Look {
                body,
                negative,
                behind,
            } => {
                let back = if behind {
                    self.behind_units(body)
                } else {
                    None
                };
                let head = self.ops.len();
                self.ops.push(Op::Look { negative, exit: 0 });
                if let Some(units) = back {
                    self.ops.push(Op::Back { units });
                }
                let was = std::mem::replace(&mut self.backwards, behind && back.is_none());
                let emitted = self.emit(body, depth + 1);
                self.backwards = was;
                emitted?;
                self.ops.push(Op::LookEnd);
                let exit = self.ops.len() as u32;
                self.ops[head] = Op::Look { negative, exit };
            }
            Node::Repeat {
                body,
                min,
                max,
                greedy,
            } => {
                if self.matcher.is_simple(body) && self.backwards {
                    let atom = self.atom(body);
                    self.ops.push(Op::RunBefore {
                        atom,
                        min,
                        max,
                        greedy,
                    });
                } else if self.matcher.is_simple(body) {
                    let atom = self.atom(body);
                    self.ops.push(Op::Run {
                        atom,
                        min,
                        max,
                        greedy,
                        drain: Drain::Every,
                    });
                } else if min == 0
                    && max == 1
                    && greedy
                    && (self.branch_first(body).is_some() || self.consumes(body, 0))
                {
                    // A body that must consume a unit, taken once or not at all, is a choice to go
                    // on without it, tried after the body, and needs no count.
                    let fork = self.ops.len();
                    self.ops.push(Op::Fork(0));
                    self.emit(body, depth + 1)?;
                    self.ops[fork] = Op::Fork(self.ops.len() as u32);
                } else {
                    let register = self.registers;
                    self.registers += 2;
                    // A body that must consume a unit needs no turn-start position or comparison.
                    let empty = self.branch_first(body).is_none() && !self.consumes(body, 0);
                    let bounded = max != u32::MAX;
                    self.ops.push(Op::Init(register));
                    let head = self.ops.len();
                    self.ops.push(Op::Repeat {
                        register,
                        min,
                        max,
                        greedy,
                        exit: 0,
                    });
                    if empty {
                        self.ops.push(Op::Save(register + 1));
                    }
                    let (from, to) = self.matcher.group_range(body);
                    // A body that is one group holding none writes one end of it as the turn
                    // begins, where the other, left by the turn before, already is, so what a clear
                    // would hide reads as empty, also to a backreference inside, and a turn that
                    // fails gives both back.
                    let written_first = to == from + 1
                        && matches!(
                            self.matcher.pattern.node(body),
                            Node::Group { index, .. } if index == from
                        );
                    // A body taken at most once finds its groups unset, as the match's start or
                    // the clear of a loop around it left them, and a turn that fails gives back
                    // what it wrote.
                    if from != to && !written_first && max != 1 {
                        self.ops.push(Op::Clear {
                            from: from * 2,
                            to: to * 2,
                        });
                    }
                    self.emit(body, depth + 1)?;
                    self.ops.push(Op::Next {
                        register,
                        min,
                        head: head as u32,
                        empty,
                        bounded,
                    });
                    self.ops[head] = Op::Repeat {
                        register,
                        min,
                        max,
                        greedy,
                        exit: self.ops.len() as u32,
                    };
                }
            }
            _ => return None,
        }
        Some(())
    }
}

/// Whether no character is held by both atoms.
fn atoms_disjoint(ours: &Atom, theirs: &Atom) -> bool {
    let bits = |atom: &Atom| match atom {
        Atom::Char(code) if *code < 128 => {
            let mut bits = [0u64; 2];
            bits[(*code >> 6) as usize] = 1 << (*code & 63);
            bits
        }
        Atom::Char(_) => [0; 2],
        Atom::Set { ascii, .. } => *ascii,
    };
    let (ours_bits, theirs_bits) = (bits(ours), bits(theirs));
    if ours_bits[0] & theirs_bits[0] != 0 || ours_bits[1] & theirs_bits[1] != 0 {
        return false;
    }
    // What an atom holds above ASCII, where it says, `None` for a class only the engine can tell.
    let above = |atom: &Atom| match atom {
        Atom::Char(code) => Some(if *code >= 128 {
            vec![(*code, *code)]
        } else {
            Vec::new()
        }),
        Atom::Set {
            wide: Some(wide), ..
        } => Some(
            wide.iter()
                .filter(|&&(_, high)| high >= 128)
                .map(|&(low, high)| (low.max(128), high))
                .collect::<Vec<_>>(),
        ),
        Atom::Set { .. } => None,
    };
    match (above(ours), above(theirs)) {
        (Some(a), _) if a.is_empty() => true,
        (_, Some(b)) if b.is_empty() => true,
        (Some(a), Some(b)) => super::ranges_disjoint(&a, &b),
        _ => false,
    }
}

/// Where the run of `atom` over `units` from `at` ends ([`Compiler::park`]).
///
/// Reads the subject the way [`Program::consume`] does.
pub(super) fn extent<U: Unit>(atom: &Atom, units: &[U], mut at: usize, unicode: bool) -> usize {
    let subject = Subject { units, unicode };
    while let Some(unit) = units.get(at).map(|&unit| unit.wide()) {
        let next = match atom {
            Atom::Char(expected) => {
                if !unicode || !(0xd800..0xdc00).contains(&unit) {
                    (unit == *expected).then_some(at + 1)
                } else {
                    subject
                        .at(at)
                        .and_then(|(value, next)| (value == *expected).then_some(next))
                }
            }
            Atom::Set { ascii, .. } if unit < 128 => {
                (ascii[(unit >> 6) as usize] & (1u64 << (unit & 63)) != 0).then_some(at + 1)
            }
            Atom::Set {
                wide: Some(wide), ..
            } => subject
                .at(at)
                .and_then(|(code, next)| super::ranges_hold(wide, code).then_some(next)),
            Atom::Set { .. } => None,
        };
        match next {
            Some(next) => at = next,
            None => break,
        }
    }
    at
}

/// A [`Op::Dispatch`]'s answer from 128 up, runs of `(from, head)` sharing a first branch.
fn wide_dispatch(firsts: &[Option<Leading>], heads: &[u32]) -> Box<[(u32, u32)]> {
    if !firsts.iter().flatten().any(|first| first.wide.is_some()) {
        return Box::new([]);
    }
    // Every place any branch's ranges begin or end is where the answer can change.
    let mut cuts = vec![128u32];
    for wide in firsts
        .iter()
        .flatten()
        .filter_map(|first| first.wide.as_deref())
    {
        for &(low, high) in wide {
            cuts.extend([low, high + 1]);
        }
    }
    cuts.sort_unstable();
    cuts.dedup();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for from in cuts {
        let head = firsts
            .iter()
            .position(|first| first.as_ref().is_none_or(|first| first.admits_wide(from)))
            .map_or(NO_TARGET, |index| heads[index]);
        if runs.last().is_none_or(|&(_, last)| last != head) {
            runs.push((from, head));
        }
    }
    runs.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rockjumper_syntax::Interner;
    use rockjumper_syntax::regexp::parse;

    fn parsed(source: &str, flags: &str) -> (Pattern, Flags) {
        let flags = Flags::parse(flags).unwrap();
        let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
        assert!(errors.is_empty(), "/{source}/{flags:?}: {errors:?}");
        (pattern, flags)
    }

    /// Runs every pattern by the loop and as narrow and wide code, against the tree.
    #[test]
    fn a_lookbehind_of_single_units_is_read_forwards_and_any_other_backwards() {
        // Read forwards from as many units before, a lookbehind of one unit an atom. One of
        // anything else is read backwards.
        let backwards = |program: &Program| {
            program.ir.ops.iter().any(|op| {
                matches!(
                    op,
                    Op::AtomBefore(_) | Op::RunBefore { .. } | Op::BackrefBefore { .. }
                )
            })
        };
        for (source, flags) in [
            ("(?<=\")\\w+", ""),
            ("(?<!ab)c", "i"),
            ("(?<=[a-z]\\d)x", ""),
        ] {
            let (pattern, flags) = parsed(source, flags);
            let program = Program::compile(&pattern, flags).expect(source);
            assert!(!backwards(&program), "{source}");
        }
        for (source, flags) in [("(?<=a+)b", ""), ("(?<=(a))b", ""), ("(?<=.)b", "u")] {
            let (pattern, flags) = parsed(source, flags);
            let program = Program::compile(&pattern, flags).expect(source);
            assert!(backwards(&program), "{source}");
            assert!(
                !program
                    .ir
                    .ops
                    .iter()
                    .any(|op| matches!(op, Op::Back { .. })),
                "{source}"
            );
        }
    }

    #[test]
    fn a_lookbehind_read_backwards_is_machine_code_too() {
        // Atoms and runs read backwards, greedy, lazy and bounded, over pairs and lone surrogates,
        // compiled and answering as the syntax tree's matcher does at every start, narrow and wide.
        let cases: &[(&str, &str)] = &[
            ("(?<=a+)b", ""),
            ("(?<=b.*)a", ""),
            ("(?<=b.*)a", "s"),
            ("(?<=a{2,3}?)b", ""),
            ("(?<=a{2,3})(b)", ""),
            ("(?<!a*b)c", ""),
            ("(?<=(?:ab)+)c", ""),
            ("(?<=^(?:a|bc)*)x", ""),
            ("(?<=(a+?)(b*))c", ""),
            ("(?<=c(a*?)(a*))x", ""),
            ("(?<=(?:(a)|b)+)c", ""),
            ("(?<=[ab]{2,})x", ""),
            ("(?<=.)b", "u"),
            ("(?<=^.{2,})x", "u"),
            ("(?<=(.+)(.))x", "u"),
            ("(?<=\\u{1F600}+)x", "u"),
            ("(?<=[\\u{1F600}a]+)b", "u"),
            ("(?<=a.?)x", "u"),
            // From inside a pair, what is behind is its first half alone.
            ("(?<=\\u{1F600})", "u"),
            ("(?<=\\u{1F600}+)", "u"),
            ("(?<=[\\u{1F600}a])", "u"),
            // A greedy run giving back characters, whole pairs, and a lazy one taking more.
            ("(?<=\\u{1F600}.+)x", "u"),
            ("(?<=\\u{1F600}.{1,3})x", "u"),
            ("(?<=^a*?)x", ""),
            ("(?<=^(a+?))x", ""),
            ("(?<=^.*?)x", "u"),
            ("(?<=b.{1,3}?)x", "u"),
        ];
        let mut subjects: Vec<Vec<u16>> = vec![Vec::new()];
        let mut last: Vec<Vec<u16>> = vec![Vec::new()];
        for _ in 0..4 {
            last = last
                .iter()
                .flat_map(|units| {
                    b"abcx".map(|unit| {
                        let mut longer = units.clone();
                        longer.push(u16::from(unit));
                        longer
                    })
                })
                .collect();
            subjects.extend(last.iter().cloned());
        }
        for text in [
            "a\u{1F600}x",
            "\u{1F600}\u{1F600}x",
            "\u{1F600}ab",
            "ba\u{1F600}b",
            "\u{1F600}a\u{1F600}x",
            "b\u{1F600}\u{1F600}x",
        ] {
            subjects.push(text.encode_utf16().collect());
        }
        // A lone surrogate either side of a pair, and a pair whose halves are apart.
        subjects.push(vec![0xd83d, 0xd83d, 0xde00, 0x78]);
        subjects.push(vec![0xde00, 0xd83d, 0xde00, 0x78]);
        subjects.push(vec![0x61, 0xd83d, 0x78, 0xde00, 0x78]);
        compare(cases, &subjects);
    }

    #[test]
    fn a_lookbehind_read_backwards_answers_as_the_tree_does() {
        // Captures, backreferences either way, nested lookarounds, laziness, bounds, alternations
        // and surrogate pairs, each answered by the loop and by the syntax tree's matcher at every
        // start of every subject.
        let cases: &[(&str, &str)] = &[
            ("(?<=a+)b", ""),
            ("(?<=^(?:a|bc)*)x", ""),
            ("(?<=(a+)(b+))c", ""),
            ("(?<=(a+?)(b*))c", ""),
            ("(?<=\\1(a))b", ""),
            ("(?<=(a)\\1)b", ""),
            ("(?<=(\\w)\\1)x", "i"),
            ("(?<!a*b)c", ""),
            ("(?<=a(?=b)b)c", ""),
            ("(?<=(?<=a)b)c", ""),
            ("(?<=(?<=a+)b)c", ""),
            ("(?<=a{2,3}?)b", ""),
            ("(?<=a{2,3})(b)", ""),
            ("(?<=(?:ab)+)c", ""),
            ("(?<=(?:(a)|b)+)c", ""),
            ("(?<=(a|ab)(c|bcd))(d*)", ""),
            ("(?<=^|,)\\w+", ""),
            ("(?<=\\b\\w+)\\s", ""),
            ("(?<=(?:a|bc)*?)x", ""),
            ("(?<!(a)b+)c", ""),
            ("(?<=[\\u{1F600}a]+)b", "u"),
            ("(?<=\\u{1F600}+)x", "u"),
            ("(?<=(.)\\1)x", "u"),
            ("(?<=^.{2,})x", "u"),
            ("(?<=A+)b", "i"),
            ("(?<=(a+)(a+))b", ""),
            ("(?<=(\\w+)(\\w{2}))x", ""),
            ("(?<=^(a+?))b", ""),
            ("(?<=c(a*?)(a*))x", ""),
            ("(?<=(.+)(.))x", "u"),
            ("(?<=^(.+?))x", "u"),
        ];
        let mut subjects: Vec<Vec<u16>> = vec![Vec::new()];
        let mut last: Vec<Vec<u16>> = vec![Vec::new()];
        for _ in 0..5 {
            last = last
                .iter()
                .flat_map(|units| {
                    b"abcx".map(|unit| {
                        let mut longer = units.clone();
                        longer.push(u16::from(unit));
                        longer
                    })
                })
                .collect();
            subjects.extend(last.iter().cloned());
        }
        for text in [
            "dab,cd d",
            "abcd",
            "A\u{1F600}\u{1F600}x",
            "a\u{1F600}b",
            "\u{1F600}\u{1F600}x",
        ] {
            subjects.push(text.encode_utf16().collect());
        }
        // A lone surrogate either side of a pair.
        subjects.push(vec![0xd83d, 0xd83d, 0xde00, 0x78]);
        subjects.push(vec![0xde00, 0xd83d, 0xde00, 0x78]);
        let mut compiled = Match::default();
        let mut semantic = Match::default();
        for &(source, flags) in cases {
            let (pattern, flags) = parsed(source, flags);
            let program = Program::compile(&pattern, flags).expect(source);
            let groups = pattern.group_count();
            for units in &subjects {
                for start in 0..=units.len() {
                    let expected = super::super::match_at(
                        &pattern,
                        None,
                        flags,
                        crate::heap::string::Units::Wide(units),
                        start,
                        &mut semantic,
                    );
                    let actual = program.match_at(&pattern, flags, units, start, &mut compiled);
                    assert_eq!(
                        actual, expected,
                        "/{source}/{flags:?}, {units:?} at {start}"
                    );
                    if actual == Ok(true) {
                        assert_eq!(
                            compiled.spans_of(groups),
                            semantic.spans_of(groups),
                            "/{source}/{flags:?}, {units:?} at {start}"
                        );
                    }
                }
            }
        }
    }

    fn compare(cases: &[(&str, &str)], subjects: &[Vec<u16>]) {
        let mut arena = rockjumper_jit::CodeArena::default();
        let mut compiled = Match::default();
        let mut semantic = Match::default();
        for &(source, flags) in cases {
            let (pattern, flags) = parsed(source, flags);
            let program = Program::compile(&pattern, flags).expect(source);
            let native = Program::compile(&pattern, flags).expect(source);
            for width in [ir::Width::Narrow, ir::Width::Wide] {
                for _ in 0..=COMPILED_AFTER {
                    native.prepare(flags, width, &mut arena);
                }
                // Where there is a compiler, it takes every pattern here, the loop answering in its
                // place would pass for it. Miri runs no generated code.
                if cfg!(all(
                    any(target_arch = "aarch64", target_arch = "x86_64"),
                    not(miri)
                )) {
                    let code = native.native[width as usize]
                        .get()
                        .or_else(|| native.parked_native[width as usize].get());
                    assert!(
                        code.is_some_and(Option::is_some),
                        "/{source}/ {width:?} compiled"
                    );
                }
            }
            for units in subjects {
                let narrow: Option<Vec<u8>> =
                    units.iter().map(|&unit| u8::try_from(unit).ok()).collect();
                for start in 0..=units.len() {
                    let expected = super::super::match_at(
                        &pattern,
                        None,
                        flags,
                        crate::heap::string::Units::Wide(units),
                        start,
                        &mut semantic,
                    );
                    let groups = pattern.group_count();
                    let wanted = if expected == Ok(true) {
                        semantic.spans_of(groups)
                    } else {
                        Vec::new()
                    };
                    let check = |how: &str, actual: Result<bool, &'static str>, found: &Match| {
                        assert_eq!(
                            actual, expected,
                            "{how}: /{source}/{flags:?}, {units:?} at {start}"
                        );
                        if actual == Ok(true) {
                            assert_eq!(
                                found.spans_of(groups),
                                wanted,
                                "{how}: /{source}/{flags:?}, {units:?} at {start}"
                            );
                        }
                    };
                    let actual = program.match_at(&pattern, flags, units, start, &mut compiled);
                    check("the loop", actual, &compiled);
                    let actual = native.match_at(&pattern, flags, units, start, &mut compiled);
                    check("machine code", actual, &compiled);
                    if let Some(narrow) = &narrow {
                        let actual = native.match_at(&pattern, flags, narrow, start, &mut compiled);
                        check("machine code, narrow", actual, &compiled);
                    }
                }
            }
        }
    }

    #[test]
    fn choices_restore_captures_and_empty_repetitions() {
        let patterns = [
            "",
            "a|ab|",
            "(a)|(b)",
            "(a|ab)*b",
            "((a)|(b))*",
            "((a)|(b))*?a",
            "(a?b??)*",
            "(a?)*",
            "(a?)+",
            "(a?){2,4}",
            "((a|)b?){2,4}?a",
            "((a|b)+?)(a*)",
            "((ab)?|a)+b",
            "(a(b)?)*",
            "(a(b)?)*?b",
            "(a|ab){0,3}b",
            "((a*)*)b",
            "((a*){2,3})b",
            "a{0,3}?a{1,4}b?",
            "^((ab)|a)+$",
            "(?<left>a)|(?<right>b)",
            "a*b*a*",
            "[ab]*?b[ab]*",
        ];
        let mut subjects = Vec::new();
        for len in 0..=5 {
            for bits in 0..(1 << len) {
                subjects.push(
                    (0..len)
                        .map(|i| if bits & (1 << i) == 0 { 97 } else { 98 })
                        .collect(),
                );
            }
        }
        let cases: Vec<_> = patterns.iter().map(|&source| (source, "")).collect();
        compare(&cases, &subjects);
    }

    #[test]
    fn character_runs_preserve_unicode_and_flag_semantics() {
        let cases = [
            (".*(.)", "u"),
            (".*?(.)$", "u"),
            (".{0,3}.$", "u"),
            ("😀*😀", "u"),
            (".*(.)", ""),
            (".*(.)", "s"),
            ("^(.+)$", "m"),
            ("\\b(\\w+)\\b", "iu"),
            ("([a-z]+)([^a-z]*)", "i"),
            ("([a-z]+)([^a-z]*)", "iu"),
            ("[\\s\\S]*.$", "u"),
            ("\\p{Letter}+\\P{Letter}*", "u"),
            ("[\\p{ASCII}&&\\p{Letter}]+", "v"),
            ("[\\p{Letter}--[a-z]]*.", "v"),
            ("([^a-c]*)([a-c]+)?", "i"),
            ("(\\d*)(\\D*)", "u"),
            ("[^😀]*😀?", "u"),
        ];
        let mut subjects: Vec<Vec<u16>> = [
            "",
            "abC19",
            "😀😀a😀",
            "\nabc\r\n",
            "\u{212a}ſkS",
            "éα中",
            "\t a B ",
        ]
        .iter()
        .map(|s| s.encode_utf16().collect())
        .collect();
        subjects.extend([
            vec![0xd800],
            vec![0xdc00],
            vec![0xd800, 97, 0xdc00],
            vec![0xd800, 0xdc00],
        ]);
        compare(&cases, &subjects);
    }

    #[test]
    fn ascii_ranges_preserve_every_canonical_membership() {
        for letters in ["", "i", "iu", "iv"] {
            let (pattern, flags) = parsed("", letters);
            let matcher = Matcher {
                pattern: &pattern,
                flags,
                subject: Subject {
                    units: &[0u16; 0][..],
                    unicode: flags.unicode_mode(),
                },
                captures: Vec::new(),
                saves: Vec::new(),
                steps: 0,
                budget: super::super::Budget::NONE,
                backwards: false,
                clears: rustc_hash::FxHashMap::default(),
            };
            let canonical: Vec<_> = (0..128)
                .map(|code| {
                    if flags.contains(Flags::IGNORE_CASE) {
                        matcher.canonical(code)
                    } else {
                        code
                    }
                })
                .collect();
            for low in 0..128 {
                let mut expected = [false; 128];
                for high in low..128 {
                    for code in 0..128 {
                        expected[code] |= canonical[code] == canonical[high as usize];
                        assert_eq!(
                            matcher.in_range(code as u32, low, high),
                            expected[code],
                            "[{low}-{high}]/{letters}, input {code}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    #[cfg_attr(miri, ignore = "every code point, more than Miri can interpret")]
    fn ascii_ranges_keep_exact_membership_for_all_unicode_inputs() {
        let ranges = [
            (0, 127),
            (65, 90),
            (97, 122),
            (65, 122),
            (75, 75),
            (83, 83),
            (32, 64),
        ];
        for letters in ["", "i", "iu", "iv"] {
            let (pattern, flags) = parsed("", letters);
            let matcher = Matcher {
                pattern: &pattern,
                flags,
                subject: Subject {
                    units: &[0u16; 0][..],
                    unicode: flags.unicode_mode(),
                },
                captures: Vec::new(),
                saves: Vec::new(),
                steps: 0,
                budget: super::super::Budget::NONE,
                backwards: false,
                clears: rustc_hash::FxHashMap::default(),
            };
            let canonical = |code| {
                if flags.contains(Flags::IGNORE_CASE) {
                    matcher.canonical(code)
                } else {
                    code
                }
            };
            let members: Vec<Vec<_>> = ranges
                .iter()
                .map(|&(low, high)| (low..=high).map(canonical).collect())
                .collect();
            for code in 128..=0x0010_ffff {
                let key = canonical(code);
                for (index, &(low, high)) in ranges.iter().enumerate() {
                    assert_eq!(
                        matcher.in_range(code, low, high),
                        members[index].contains(&key),
                        "[{low}-{high}]/{letters}, input {code}"
                    );
                }
            }
        }
    }

    #[test]
    fn wide_ranges_preserve_all_case_equivalence_classes() {
        for letters in ["i", "iu", "iv"] {
            let (pattern, flags) = parsed("", letters);
            let matcher = Matcher {
                pattern: &pattern,
                flags,
                subject: Subject {
                    units: &[0u16; 0][..],
                    unicode: flags.unicode_mode(),
                },
                captures: Vec::new(),
                saves: Vec::new(),
                steps: 0,
                budget: super::super::Budget::NONE,
                backwards: false,
                clears: rustc_hash::FxHashMap::default(),
            };
            // Derives the inverse relation by enumerating canonical values once.
            let canonical: Vec<_> = (0..=0x0010_ffff)
                .map(|code| matcher.canonical(code))
                .collect();
            let mut groups = std::collections::BTreeMap::<u32, Vec<u32>>::new();
            for (code, &key) in canonical.iter().enumerate() {
                if code as u32 != key {
                    groups
                        .entry(key)
                        .or_insert_with(|| vec![key])
                        .push(code as u32);
                }
            }
            for members in groups.values() {
                for &code in members {
                    for &member in members {
                        assert!(
                            matcher.in_range(code, member, member),
                            "/{letters}, U+{code:04X} must match U+{member:04X}"
                        );
                    }
                }
            }
            // Build each reference set by folding its members, then check all input code
            // points. Include partial case pairs, broad ranges, surrogates and astral text.
            for (low, high) in [
                (0, 0xff),
                (0x80, 0xffff),
                (0x100, 0x2ff),
                (0x390, 0x3a1),
                (0x1f80, 0x1f8f),
                (0xa640, 0xa69f),
                (0xd800, 0xdfff),
                (0x10000, 0x10427),
                (0x10428, 0x0010_ffff),
            ] {
                let mut expected = vec![false; canonical.len()];
                for member in low..=high {
                    expected[canonical[member as usize] as usize] = true;
                }
                for (code, &key) in canonical.iter().enumerate() {
                    assert_eq!(
                        matcher.in_range(code as u32, low, high),
                        expected[key as usize],
                        "[U+{low:04X}-U+{high:04X}]/{letters}, U+{code:04X}"
                    );
                }
            }
        }
    }

    #[test]
    fn class_operations_combine_case_equivalent_members() {
        let letters: &[&str] = &["a", "A", "k", "K", "s", "S", "\u{212a}", "ſ", "é", "É", "Ω"];
        let nonletters: &[&str] = &["1", "_", "中"];
        let cases: &[(&str, &str, &[&str])] = &[
            (r"^[^\p{Lowercase_Letter}]$", "iu", nonletters),
            (r"^[^\p{Lowercase_Letter}]$", "iv", nonletters),
            (r"^[^\p{Lu}]$", "iu", nonletters),
            (r"^[^\p{Lu}]$", "iv", nonletters),
            (r"^[\p{Lu}&&[^a-z]]$", "iv", &["é", "É", "Ω"]),
            (r"^[\p{L}--[^\p{Lu}]]$", "iv", letters),
            (r"^(?=[^\p{Ll}])(.+)$", "iu", nonletters),
            (r"^(?i:[^\p{Lowercase_Letter}])$", "u", nonletters),
            (r"^[\q{k}]$", "iv", &["k", "K", "\u{212a}"]),
        ];
        let mut found = Match::default();
        for &(source, letters, accepted) in cases {
            let (pattern, flags) = parsed(source, letters);
            let program = Program::compile(&pattern, flags);
            for subject in [
                "", "a", "A", "k", "K", "s", "S", "\u{212a}", "ſ", "é", "É", "Ω", "1", "_", "中",
                "ab", "AB",
            ] {
                let units: Vec<_> = subject.encode_utf16().collect();
                let expected = accepted.contains(&subject);
                assert_eq!(
                    super::super::match_at(
                        &pattern,
                        None,
                        flags,
                        crate::heap::string::Units::Wide(&units),
                        0,
                        &mut found
                    ),
                    Ok(expected),
                    "/{source}/{letters}, {subject:?}, semantic"
                );
                if let Some(program) = &program {
                    assert_eq!(
                        program.match_at(&pattern, flags, &units, 0, &mut found),
                        Ok(expected),
                        "/{source}/{letters}, {subject:?}, program"
                    );
                }
            }
        }
    }

    #[test]
    fn folded_ascii_tables_agree_with_semantic_matching() {
        let mut cases = Vec::new();
        for flags in ["i", "iu", "iv"] {
            for source in [
                "(a|K|s|\u{212a}|ſ|é)+",
                "([a-z]+)([^a-z]*)",
                "([A-Z]*?)([k-s]*)",
                "([\\w]+)([\\W]*)",
                "([\\d]*)([\\D]+)",
                "([\\s]*)([\\S]+)",
                "([a-z\\d_]+)|([^s\u{212a}]+)",
                "(.{0,3})(.)?",
                "(Σ|σ|ς|ß|ẞ)*",
            ] {
                cases.push((source, flags));
            }
        }
        for flags in ["iu", "iv"] {
            cases.extend([
                (r"(\p{Lu}+)(\P{Lu}*)", flags),
                (r"(\p{ASCII}*)(\P{ASCII}*)", flags),
                (
                    r"([^\p{Lowercase_Letter}]*)([\p{Lowercase_Letter}]*)",
                    flags,
                ),
            ]);
        }
        cases.extend([
            (r"([\p{ASCII}&&\p{Letter}]+)([^a-z]*)", "iv"),
            (r"([\p{Letter}--[a-z]]*)([\w]*)", "iv"),
        ]);
        let mut subjects: Vec<Vec<u16>> = (0..256).map(|c| vec![c, 65, c, 115, 49]).collect();
        subjects.extend(
            [
                "",
                "\u{212a}kKſsS",
                "éÉµΜμ",
                "Σσςßẞ",
                "İıiI",
                "\u{A0}\n\r\u{2028}",
                "𐐀𐐨😀Az",
            ]
            .iter()
            .map(|s| s.encode_utf16().collect::<Vec<u16>>()),
        );
        subjects.extend([vec![0xd800, 75, 0xdc00], vec![0xd800, 0xdc00]]);
        compare(&cases, &subjects);
    }

    #[test]
    fn long_capture_repetition_does_not_use_the_rust_stack() {
        let (pattern, flags) = parsed("^(?:(a)|(b)){5000}$", "");
        let program = Program::compile(&pattern, flags).unwrap();
        let units: Vec<u16> = "ab".repeat(2500).encode_utf16().collect();
        let mut found = Match::default();
        assert_eq!(
            program.match_at(&pattern, flags, &units, 0, &mut found),
            Ok(true)
        );
        assert_eq!(
            found.spans_of(2),
            [Some((0, 5000)), None, Some((4999, 5000))]
        );
        assert_eq!(
            program.match_at(&pattern, flags, &units[..4999], 0, &mut found),
            Ok(false)
        );
    }

    #[test]
    fn a_lookahead_is_compiled_and_keeps_what_it_should() {
        for (source, flags, subject, want) in [
            (
                "(?=(a))a",
                "",
                "a",
                Some(vec![Some((0u32, 1u32)), Some((0, 1))]),
            ),
            ("(?!(b))a", "", "a", Some(vec![Some((0, 1)), None])),
            (
                "(?=(a)(b))ab",
                "",
                "ab",
                Some(vec![Some((0, 2)), Some((0, 1)), Some((1, 2))]),
            ),
            ("(?!(a))b", "", "b", Some(vec![Some((0, 1)), None])),
            ("(?!(a))a", "", "a", None),
            ("(?=(?!b)a)a", "", "a", Some(vec![Some((0, 1))])),
            (
                "(?=(a*))a*b",
                "",
                "aab",
                Some(vec![Some((0, 3)), Some((0, 2))]),
            ),
            ("(?=)a", "", "a", Some(vec![Some((0, 1))])),
            ("(?!)a", "", "a", None),
            ("(?=$)", "", "", Some(vec![Some((0, 0))])),
        ] {
            let (pattern, parsed_flags) = parsed(source, flags);
            let program = Program::compile(&pattern, parsed_flags)
                .unwrap_or_else(|| panic!("{source} was refused"));
            let units: Vec<u16> = subject.encode_utf16().collect();
            let mut found = Match::default();
            let matched = program.match_at(&pattern, parsed_flags, &units, 0, &mut found);
            match want {
                Some(spans) => {
                    assert_eq!(matched, Ok(true), "{source} @ {subject}");
                    assert_eq!(
                        found.spans_of(pattern.group_count()),
                        spans,
                        "{source} @ {subject}"
                    );
                }
                None => assert_eq!(matched, Ok(false), "{source} @ {subject}"),
            }
        }
    }

    #[test]
    fn a_unicode_backreference_never_ends_inside_a_pair() {
        // A lead surrogate captured and then met again as the first half of a pair, in Unicode mode
        // that is a character the group did not capture, and the back-reference fails.
        let cases = [
            ("(.+)\\1", "u"),
            ("(.)\\1", "u"),
            ("(.*)\\1$", "u"),
            ("(.+)\\1", ""),
        ];
        let alphabet = [0xd834u16, 0xdc00, 97];
        let mut subjects: Vec<Vec<u16>> = vec![Vec::new()];
        let mut last = vec![Vec::new()];
        for _ in 0..4 {
            last = last
                .iter()
                .flat_map(|prefix: &Vec<u16>| {
                    alphabet
                        .iter()
                        .map(move |&unit| [prefix.as_slice(), &[unit]].concat())
                })
                .collect();
            subjects.extend(last.iter().cloned());
        }
        compare(&cases, &subjects);
    }

    #[test]
    fn backreferences_match_what_their_group_captured() {
        let cases = [
            ("(a)\\1", ""),
            ("(a|b)\\1", ""),
            ("\\1(a)", ""),
            ("(a\\1)+", ""),
            ("(?:(a)|b)\\1b", ""),
            ("(['\"])(?:(?!\\1)[^\\\\])*\\1", ""),
            ("(a*)b\\1", ""),
            ("(a*)\\1$", ""),
            ("(a)\\1", "i"),
            ("(\\w)\\1", "iu"),
            ("(?<x>ab)\\k<x>", ""),
            ("(a)(?=\\1)", ""),
            ("(a)(?!\\1)", ""),
            ("((a)|b)+\\2", ""),
            ("(a|ab)(b*)\\2", ""),
        ];
        let alphabet = [97u16, 65, 98, 39, 34];
        let mut subjects: Vec<Vec<u16>> = vec![Vec::new()];
        let mut last = vec![Vec::new()];
        for _ in 0..5 {
            last = last
                .iter()
                .flat_map(|prefix: &Vec<u16>| {
                    alphabet
                        .iter()
                        .map(move |&unit| [prefix.as_slice(), &[unit]].concat())
                })
                .collect();
            subjects.extend(last.iter().cloned());
        }
        compare(&cases, &subjects);
    }

    #[test]
    fn unsupported_semantics_use_the_existing_matcher() {
        for (source, flags) in [
            ("(?i:a)", ""),
            ("[\\q{ab|c}]", "v"),
            ("\\p{RGI_Emoji}", "v"),
        ] {
            let (pattern, flags) = parsed(source, flags);
            assert!(Program::compile(&pattern, flags).is_none(), "{source}");
        }
    }
}
