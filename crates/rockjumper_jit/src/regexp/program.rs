// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A pattern as instructions, and the search state compiled code shares with the engine.

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
use super::emit;
use crate::native::CodeArena;

/// A register no `Save` has written, in every group's span.
pub const UNSET: u32 = u32::MAX;
/// A jump no instruction takes, a last branch's [`Op::Guard`] or an unused [`Op::Dispatch`] entry.
pub const NO_TARGET: u32 = u32::MAX;

/// One instruction of a [`Program`]. Targets are indices into [`Program::ops`].
#[derive(Clone, Copy, Debug)]
pub enum Op {
    /// One character, as [`Program::atoms`] describes it, failing where it is not here.
    Atom(u32),
    /// `^`, `$`, `\b` or `\B`, consumes nothing.
    Assert(Assertion),
    /// The position into a register, logged where a choice could take it back.
    Save(u32),
    /// Registers `from..to` back to [`UNSET`], a repeated group's captures, at each turn.
    Clear {
        /// The first register cleared.
        from: u32,
        /// One past the last.
        to: u32,
    },
    /// A choice, carry on here, and come back to `Fork`'s target should this fail.
    Fork(u32),
    /// Carries on at the target.
    Jump(u32),
    /// A repetition's counter set to zero.
    Init(u32),
    /// The head of a repetition of more than one character, between `min` and `max` turns.
    Repeat {
        /// The repetition's counter.
        register: u32,
        /// The fewest turns.
        min: u32,
        /// The most turns.
        max: u32,
        /// Whether another turn is tried before the exit.
        greedy: bool,
        /// The instruction after the repetition.
        exit: u32,
    },
    /// One turn of a repetition done, counted, back to the head.
    ///
    /// `empty` says the body could match nothing, so the turn's start is compared. `bounded` says
    /// the repetition has an upper limit, else the count stops mattering once past `min`.
    Next {
        /// The repetition's counter.
        register: u32,
        /// The fewest turns.
        min: u32,
        /// The repetition's head.
        head: u32,
        /// Whether the body could have matched nothing.
        empty: bool,
        /// Whether the repetition has an upper limit.
        bounded: bool,
    },
    /// A repetition of one character, giving them back one at a time unless `drain`.
    Run {
        /// The character repeated, as [`Program::atoms`] describes it.
        atom: u32,
        /// The fewest characters.
        min: u32,
        /// The most characters.
        max: u32,
        /// Whether it takes as many as it can.
        greedy: bool,
        /// Which positions a failure after the run tries again.
        drain: Drain,
    },
    /// `\1` or `\k<name>`, what group `group` captured, nothing where it has not captured.
    Backref {
        /// The group whose capture is matched again.
        group: u32,
    },
    /// `(?=…)` or `(?!…)`, the body following, `exit` the instruction after it.
    Look {
        /// Whether it is `(?!…)`.
        negative: bool,
        /// The instruction after the lookahead.
        exit: u32,
    },
    /// The end of a lookahead's body, reached when it matched.
    LookEnd,
    /// The position moved back by `units`, for a lookbehind body of one-unit atoms, read forwards
    /// from where it begins, failing before the subject's start ([`MAX_BEHIND`] at most).
    Back {
        /// How many units the body reads.
        units: u32,
    },
    /// [`Op::Atom`] read backwards, the character ending here, in a lookbehind's body of any other
    /// shape.
    AtomBefore(u32),
    /// [`Op::Run`] read backwards, giving characters back one at a time.
    RunBefore {
        /// The character repeated, as [`Program::atoms`] describes it.
        atom: u32,
        /// The fewest characters.
        min: u32,
        /// The most characters.
        max: u32,
        /// Whether it takes as many as it can.
        greedy: bool,
    },
    /// [`Op::Backref`] read backwards, what the group captured ending here.
    BackrefBefore {
        /// The group whose capture is matched again.
        group: u32,
    },
    /// Where in this alternation to start, by the code unit here.
    ///
    /// A table indexed by the code unit holds the first branch that could begin with it
    /// ([`Program::tables`], 128 entries each).
    Dispatch {
        /// Which table of [`Program::tables`].
        table: u32,
    },
    /// What the character here must be for this branch to be worth entering ([`Program::guards`]).
    ///
    /// Jumps to the next branch's head where it is not, or [`NO_TARGET`] for the last, keeping the
    /// chain whole.
    Guard {
        /// Which guard of [`Program::guards`].
        id: u32,
        /// Where to go when the guard refuses.
        other: u32,
    },
    /// A match, ending here.
    Accept,
}

/// What a greedy [`Op::Run`] does when what follows fails.
///
/// The run need not give characters back where the rest cannot begin at any of them.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum Drain {
    /// Every position is tried, from the longest to the shortest.
    Every,
    /// No position inside the run can begin the rest of the pattern.
    Never,
    /// Only the run's entry can, the rest beginning with `\b` after word characters.
    Entry,
}

/// The four assertions an instruction can make.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Assertion {
    /// `^`
    Start,
    /// `$`
    End,
    /// `\b`
    WordBoundary,
    /// `\B`
    NotWordBoundary,
}

/// One character an [`Op::Atom`] or an [`Op::Run`] consumes.
#[derive(Debug)]
#[expect(
    variant_size_differences,
    reason = "a class's ASCII bitmap is inline, which the loop reads in its inner loop, boxed, it is a load more"
)]
pub enum Atom {
    /// Exactly this code point.
    Char(u32),
    /// A class, shorthand or `.`, as an ASCII bitmap and sorted ranges above.
    Set {
        /// The engine's own name for the class.
        node: u32,
        /// The ASCII code points it holds, a bit each.
        ascii: [u64; 2],
        /// The ranges of code points above ASCII it holds, where the pattern alone says.
        wide: Option<Box<[(u32, u32)]>>,
    },
}

/// What the first character of an alternation branch can be ([`Op::Guard`]).
#[derive(Clone, Debug)]
pub struct Guard {
    /// The ASCII units admitted, a bit each.
    pub ascii: [u64; 2],
    /// Whether anything above ASCII could be admitted.
    pub high: bool,
    /// Sorted, disjoint ranges at or above 128, where `high` alone would admit every one.
    pub wide: Option<Box<[(u32, u32)]>>,
}

impl Guard {
    /// The one unit below 128 the guard admits, where it admits nothing above.
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    #[must_use]
    pub(crate) fn only_ascii(&self) -> Option<u32> {
        let [low, high] = self.ascii;
        if self.high || low.count_ones() + high.count_ones() != 1 {
            return None;
        }
        Some(if low != 0 {
            low.trailing_zeros()
        } else {
            64 + high.trailing_zeros()
        })
    }
}

/// One [`Op::Dispatch`]'s answer above ASCII, sorted `(from, head)` runs from 128 up.
pub(crate) type Runs = Box<[(u32, u32)]>;

/// A leading greedy run a failed attempt's scan goes on past ([`Program::park`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Park {
    /// The run's atom.
    pub atom: u32,
    /// The run's instruction, which notes where it ended in [`Search::parked`].
    pub op: u32,
}

/// A pattern as instructions.
#[derive(Debug)]
pub struct Program {
    /// What the unit at a position the code's own scan moves to must be ([`Search::last`]).
    pub first: Option<Guard>,
    /// What the unit after it must be, where every match has one there, asked before an attempt.
    pub second: Option<Guard>,
    /// The fewest units a match takes, from one on, for the code's own scan.
    pub least: u32,
    /// Whether the code goes on past a failed attempt, not for sticky or anchored patterns.
    pub scans: bool,
    /// A leading greedy run that gives nothing back, scanned past on failure.
    pub park: Option<Park>,
    /// The instructions, the first where an attempt begins.
    pub ops: Box<[Op]>,
    /// The characters [`Op::Atom`] and [`Op::Run`] name.
    pub atoms: Box<[Atom]>,
    /// The guards [`Op::Guard`] names.
    pub guards: Box<[Guard]>,
    /// One 128-entry table per [`Op::Dispatch`], laid end to end.
    pub tables: Box<[u32]>,
    /// Each [`Op::Dispatch`]'s answer above ASCII.
    pub wide_tables: Box<[Runs]>,
    /// How many registers, two per group, the whole match's first, then two per repetition.
    pub registers: usize,
}

impl Program {
    /// Whether the code skips on from a failed attempt a vector of units at a time, to where its
    /// first unit may be, over a subject of `width` (`Emitter::scan_vectors`).
    #[must_use]
    pub fn skips_by_vector(&self, width: Width, unicode: bool) -> bool {
        #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
        {
            self.scans
                && self.park.is_none()
                && emit::vector_runs(self, unicode && width == Width::Wide).is_some()
        }
        #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
        {
            let _ = (width, unicode);
            false
        }
    }
}

/// What of the pattern's flags the instructions do not already say.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Mode {
    /// `u` or `v`, a surrogate pair is one character.
    pub unicode: bool,
    /// `m`, `^` and `$` hold at line terminators too.
    pub multiline: bool,
    /// `i`, a backreference matches its group's text in either case.
    pub ignore_case: bool,
    /// Under `iu` or `iv`, whether `\w` and `\b` count the long s and Kelvin sign.
    pub word_folds: bool,
}

/// How wide a subject's code units are. A matcher is written for one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Width {
    /// Latin-1, a byte each.
    Narrow,
    /// UTF-16, two bytes each.
    Wide,
}

/// Where an attempt's state is, at the offsets compiled code uses.
///
/// The engine owns every buffer and keeps them between attempts.
#[repr(C)]
#[derive(Debug)]
pub struct Search {
    /// The subject's first code unit.
    pub units: *const u8,
    /// How many code units it has.
    pub len: usize,
    /// [`Program::registers`] of them, which compiled code sets to [`UNSET`] on entry.
    pub registers: *mut u32,
    /// The choice stack.
    pub choices: *mut u64,
    /// One past the choice stack's end.
    pub choices_end: *mut u64,
    /// The undo log.
    pub undo: *mut u64,
    /// One past the undo log's end.
    pub undo_end: *mut u64,
    /// How many backtracks and repetition turns remain before the code refills them from
    /// [`Search::chunks`].
    pub steps: u64,
    /// How many times [`Search::steps`] may be refilled by [`STEP_CHUNK`], lent by the engine and
    /// zero between its searches. With none left, or the termination word set, the code leaves
    /// with [`TOO_LONG`].
    pub chunks: u64,
    /// The host's termination word, read at each refill.
    pub stop: *const u32,
    /// Where the attempt began, and after a match where the match began.
    pub start: usize,
    /// The last position an attempt may begin at ([`Program::scans`]).
    pub last: usize,
    /// The engine's answer for a class above ASCII, where the character at `at` ends.
    pub one_step: crate::jit_fn!(unsafe fn(*const Search, u32, usize) -> usize),
    /// The engine's answer for a backreference under `i`, comparing `length` units by case.
    pub folds_equal: crate::jit_fn!(unsafe fn(*const Search, usize, usize, usize) -> usize),
    /// What the engine's answers read besides the subject, which compiled code never reads.
    pub context: *const core::ffi::c_void,
    /// [`Fast::mode`] of the cell compiled JavaScript searched with.
    pub mode: u32,
    /// Where a scan over every match writes each match's start and end, null for a search that
    /// answers its first.
    ///
    /// Read only by code that scans ([`Program::scans`]). The code leaves with the room full or
    /// with the last match.
    pub batch: *mut u32,
    /// One past the room [`Search::batch`] has.
    pub batch_end: *mut u32,
    /// Where the latest attempt's leading run ended ([`Program::park`]), the scan going on there
    /// once the attempt fails, so the run is not read twice. Written only for such a pattern.
    pub parked: usize,
}

/// The most units [`Op::Back`] moves, an immediate in either machine's compare.
pub const MAX_BEHIND: u32 = 255;

/// How many backtracks and repetition turns run between two looks at the engine's budget and the
/// termination word ([`Search::steps`]).
pub const STEP_CHUNK: u64 = 1 << 20;

/// What compiled JavaScript searches with a pattern itself.
///
/// One per subject width ([`World::regexp_cells`]).
///
/// [`World::regexp_cells`]: crate::abi::World::regexp_cells
#[repr(C)]
#[derive(Debug)]
pub struct Fast {
    /// The code's entry, or null where the engine's own search has to be asked.
    pub entry: *const u8,
    /// The data the code reads.
    pub data: *const u64,
    /// [`Search::one_step`] for this width.
    pub one_step: Option<crate::jit_fn!(unsafe fn(*const Search, u32, usize) -> usize)>,
    /// [`Search::folds_equal`] for this width.
    pub folds_equal: Option<crate::jit_fn!(unsafe fn(*const Search, usize, usize, usize) -> usize)>,
    /// [`Search::context`] for this width.
    pub context: *const core::ffi::c_void,
    /// The fewest code units a match takes.
    pub least: u32,
    /// The `FAST_*` bits, such as [`FAST_SWEEPS`] and [`FAST_UNICODE`], and the group count.
    pub mode: u32,
}

impl Default for Fast {
    fn default() -> Self {
        Self::NONE
    }
}

impl Fast {
    /// Nothing compiled code can search with.
    pub(crate) const NONE: Self = Self {
        entry: core::ptr::null(),
        data: core::ptr::null(),
        one_step: None,
        folds_equal: None,
        context: core::ptr::null(),
        least: 0,
        mode: 0,
    };
}

/// [`Fast::mode`], `g` or `y`, the search begins at `lastIndex` and writes it back.
pub const FAST_SWEEPS: u32 = 1;
/// [`Fast::mode`], `g`, so `s.match(re)` answers every match, which the engine finds.
pub const FAST_GLOBAL: u32 = 16;
/// [`Fast::mode`], `u` or `v`, a `lastIndex` inside a surrogate pair names the pair.
pub const FAST_UNICODE: u32 = 2;
/// [`Fast::mode`], the code scans on past a failed attempt.
pub const FAST_SCANS: u32 = 4;
/// [`Fast::mode`], the engine skips faster over a long span.
///
/// Its vector compare leaves the code at most [`FAST_SPAN`] positions to scan itself.
pub const FAST_LONG: u32 = 8;
/// The most positions [`FAST_LONG`]'s vector compare leaves the code to scan itself.
pub const FAST_SPAN: u32 = 64;
/// [`Fast::mode`], a match's result is the plain array of a one-byte subject.
///
/// Compiled JavaScript then makes the result itself from the registers.
pub const FAST_PLAIN: u32 = 32;
/// [`Fast::mode`], how many groups the pattern has, in the bits from here up.
pub const FAST_GROUPS_SHIFT: u32 = 8;

/// Offsets into a [`Fast`], and how far apart the two of a pair are.
pub(crate) const FAST_ENTRY: i32 = core::mem::offset_of!(Fast, entry) as i32;
pub(crate) const FAST_DATA: i32 = core::mem::offset_of!(Fast, data) as i32;
pub(crate) const FAST_ONE_STEP: i32 = core::mem::offset_of!(Fast, one_step) as i32;
pub(crate) const FAST_FOLDS_EQUAL: i32 = core::mem::offset_of!(Fast, folds_equal) as i32;
pub(crate) const FAST_CONTEXT: i32 = core::mem::offset_of!(Fast, context) as i32;
pub(crate) const FAST_LEAST: i32 = core::mem::offset_of!(Fast, least) as i32;
pub(crate) const FAST_MODE: i32 = core::mem::offset_of!(Fast, mode) as i32;
pub(crate) const FAST_SIZE: u32 = size_of::<Fast>() as u32;

/// Offsets into a [`Search`], for compiled JavaScript that fills one.
pub(crate) const SEARCH_UNITS: i32 = core::mem::offset_of!(Search, units) as i32;
pub(crate) const SEARCH_LEN: i32 = core::mem::offset_of!(Search, len) as i32;
pub(crate) const SEARCH_REGISTERS: i32 = core::mem::offset_of!(Search, registers) as i32;
pub(crate) const SEARCH_STEPS: i32 = core::mem::offset_of!(Search, steps) as i32;
pub(crate) const SEARCH_START: i32 = core::mem::offset_of!(Search, start) as i32;
pub(crate) const SEARCH_LAST: i32 = core::mem::offset_of!(Search, last) as i32;
pub(crate) const SEARCH_ONE_STEP: i32 = core::mem::offset_of!(Search, one_step) as i32;
pub(crate) const SEARCH_FOLDS_EQUAL: i32 = core::mem::offset_of!(Search, folds_equal) as i32;
pub(crate) const SEARCH_CONTEXT: i32 = core::mem::offset_of!(Search, context) as i32;
pub(crate) const SEARCH_MODE: i32 = core::mem::offset_of!(Search, mode) as i32;

/// The last successful match, for the legacy statics.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub struct LastMatch {
    /// What `input` answers, a value's bits, the subject, or whatever a program set it to.
    pub input: u64,
    /// The subject the rest are cut from, a value's bits.
    pub subject: u64,
    /// Where in it the whole match was, start and end.
    pub span: [u32; 2],
    /// The first [`LAST_KEPT`] groups' start and end, [`UNSET`] where a group took no part.
    pub groups: [[u32; 2]; LAST_KEPT as usize],
    /// The pattern's last group's, the same way, which `lastParen` answers.
    pub last_group: [u32; 2],
    /// How many of `groups` the pattern of the last match has.
    pub group_count: u32,
}

/// How many groups the legacy statics name, `$1` to `$9`.
pub const LAST_KEPT: u32 = 9;

impl LastMatch {
    /// No match yet.
    pub const NONE: Self = Self {
        input: crate::layout::UNDEFINED,
        subject: crate::layout::UNDEFINED,
        span: [0; 2],
        groups: [[UNSET; 2]; LAST_KEPT as usize],
        last_group: [UNSET; 2],
        group_count: 0,
    };
}

/// Offsets into a [`LastMatch`], for compiled JavaScript that writes one.
pub(crate) const LAST_INPUT: i32 = core::mem::offset_of!(LastMatch, input) as i32;
pub(crate) const LAST_SUBJECT: i32 = core::mem::offset_of!(LastMatch, subject) as i32;
pub(crate) const LAST_SPAN: i32 = core::mem::offset_of!(LastMatch, span) as i32;
pub(crate) const LAST_GROUPS: i32 = core::mem::offset_of!(LastMatch, groups) as i32;
pub(crate) const LAST_LAST_GROUP: i32 = core::mem::offset_of!(LastMatch, last_group) as i32;
pub(crate) const LAST_GROUP_COUNT: i32 = core::mem::offset_of!(LastMatch, group_count) as i32;

/// [`Search::one_step`], the class does not hold the character.
pub const NO_STEP: usize = usize::MAX;
/// [`Search::one_step`], the engine could not say, its own limit was reached.
pub const STEP_FAILED: usize = usize::MAX - 1;

// What `Code::run` answers other than a match's end.
/// No match.
pub const NO_MATCH: i64 = -1;
/// The steps ran out with none lent ([`Search::chunks`]), or the host asked the program to stop.
pub const TOO_LONG: i64 = -2;
/// A stack is full, grow the buffers and run the attempt again.
pub const OUT_OF_SPACE: i64 = -3;
/// [`Search::one_step`] answered [`STEP_FAILED`].
pub const STEP_ERROR: i64 = -4;

/// A pattern's matcher for one width, and the data it reads.
#[derive(Debug)]
pub struct Code {
    pub(super) entry: *const u8,
    /// How long the code is, what goes back to the arena with it.
    pub(super) len: usize,
    /// Bitmaps and ranges the code finds by offset from here, boxed to stay put.
    pub(super) data: Box<[u64]>,
    /// Where the code goes back to when its program does.
    pub(super) returns: std::rc::Rc<crate::native::Returned>,
}

impl Drop for Code {
    fn drop(&mut self) {
        crate::atlas::forget_range(self.entry as usize, self.entry as usize + self.len);
        // SAFETY: placed by the arena `returns` belongs to, for this code alone, and run by nothing
        // from here, a search runs code its program holds, and the program is going.
        unsafe { self.returns.give_back(self.entry, self.len) };
    }
}

impl Code {
    /// Where the code begins, and the data it reads, what a [`Fast`] holds.
    #[must_use]
    pub fn entry(&self) -> *const u8 {
        self.entry
    }

    /// The data the code reads.
    #[must_use]
    pub fn data(&self) -> *const u64 {
        self.data.as_ptr()
    }

    /// Attempts from `at` to [`Search::last`], answering the match's end or a failure code.
    ///
    /// The failure codes are [`NO_MATCH`], [`TOO_LONG`], [`OUT_OF_SPACE`] and [`STEP_ERROR`].
    ///
    /// # Safety
    /// `search` describes a subject of the width this code was compiled for, `len` units long at
    /// `units`, `at <= len` and `at == start`, `last <= len`. `registers` has room for
    /// [`Program::registers`] of them. Each stack's end is its start plus a whole number of
    /// entries. `one_step` is safe to call with the search and any node of the program and any
    /// position below `len`, and `folds_equal` with the search and any two runs inside the subject.
    /// All of it stays valid, and no other code touches the buffers, for the length of the call.
    #[must_use]
    #[expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )]
    pub unsafe fn run(&self, search: &mut Search, at: usize) -> i64 {
        type Entry = crate::jit_fn!(unsafe fn(*mut Search, usize, *const u64) -> i64);
        // SAFETY: `entry` is the start of code `compile` wrote with exactly this signature, placed
        // in an arena that outlives it. The caller keeps the contract above.
        unsafe {
            let entry: Entry = core::mem::transmute(self.entry);
            entry(search, at, self.data.as_ptr())
        }
    }
}

/// Compiles `program` for subjects of `width` into `arena`, `None` where unsupported.
///
/// `label` names the code to a profile and to `ROCKJUMPER_REGEXP_DUMP_CODE=1`, which prints its
/// words.
#[must_use]
pub fn compile(
    program: &Program,
    mode: Mode,
    width: Width,
    arena: &mut CodeArena,
    label: &str,
) -> Option<Code> {
    // The code with its state where a call would take it, unless it calls the engine.
    #[cfg(target_arch = "aarch64")]
    let (bytes, data) = {
        type Arm64 = crate::native::machine_arm64::Arm64;
        emit::emit::<Arm64, emit::Leaf>(program, mode, width)
            .or_else(|| emit::emit::<Arm64, emit::Kept>(program, mode, width))?
    };
    // One set of roles, which saves what a call takes around the call.
    #[cfg(target_arch = "x86_64")]
    let (bytes, data) =
        emit::emit::<crate::native::machine_x64::X64, emit::Shared>(program, mode, width)?;
    #[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
    return place(&bytes, data, width, arena, label);
    #[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
    {
        let _ = (program, mode, width, arena, label);
        None
    }
}

/// Places the code `compile` made into `arena`, named for a profile.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub(super) fn place(
    bytes: &[u8],
    data: Box<[u64]>,
    width: Width,
    arena: &mut CodeArena,
    label: &str,
) -> Option<Code> {
    // What the programs that went handed back, taken in before more is placed.
    arena.take_returned();
    let entry = arena.place(bytes)?;
    let name = if label.is_empty() {
        "regexp".to_string()
    } else {
        format!("regexp {label} {width:?}")
    };
    crate::atlas::note(entry as usize, entry as usize + bytes.len(), &name);
    if crate::env("ROCKJUMPER_REGEXP_DUMP_CODE").is_some_and(|held| held != "0") {
        // Four-byte words on arm64, bytes on x86-64, whose instructions are any length.
        let words: Vec<String> = if cfg!(target_arch = "aarch64") {
            bytes
                .chunks(4)
                .map(|word| {
                    format!(
                        "{:08x}",
                        u32::from_le_bytes(word.try_into().unwrap_or_default())
                    )
                })
                .collect()
        } else {
            bytes.iter().map(|byte| format!("{byte:02x}")).collect()
        };
        eprintln!(
            "regexp code: {name} ({}), at {entry:p}\n{}",
            std::env::consts::ARCH,
            words.join(" ")
        );
    }
    Some(Code {
        entry,
        len: bytes.len(),
        data,
        returns: arena.returns(),
    })
}
