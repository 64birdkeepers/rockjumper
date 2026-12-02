// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A search, an attempt at each position a match may begin at.
//!
//! Over whichever matcher the pattern has, with [`regexp::start`]'s scan. What no position
//! changes is made once ([`Attempts`]), so an attempt is a position written in and the code
//! entered.
//!
//! [`regexp::start`]: crate::regexp::start

use rockjumper_syntax::regexp::{Flags, Pattern};

use super::program::{Context, Parked, Program};
use super::{Match, Unit, match_over};
use crate::regexp::start::{First, Nibbles, WINDOW};
use crate::regexp::{MatcherPlan, cost};
use rockjumper_jit::regexp as ir;

/// How a scan ended.
pub(crate) enum Scan {
    /// Where the match began and ended, its groups are in the match record, or `None`.
    Done(Option<(usize, usize)>),
    /// The pattern ran out of room to backtrack in, a `RangeError`.
    Failed(&'static str),
    /// At the step reaching the engine's next checkpoint, which only the engine can take.
    ///
    /// The position is where to carry on from.
    Paused(usize),
}

/// The engine's step counter, lent to a scan that has the subject's text borrowed.
///
/// Such a scan cannot call [`Engine::count_step`], so it carries the count at which
/// that call would stop to check.
///
/// [`Engine::count_step`]: crate::engine::Engine::count_step
pub(crate) struct Ticks<'a> {
    pub(crate) steps: &'a mut u64,
    pub(crate) check_at: u64,
}

/// What a matcher answers when its steps ran out with none lent, or the host asked the program to
/// stop, the search pausing there for the engine to look and lend more ([`Match::lend_steps`]).
pub(crate) const OUT_OF_STEPS: &str = "the steps between the engine's looks ran out";

/// A termination word no host sets, for a search with no engine to stop it.
static QUIET: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

impl Ticks<'_> {
    /// A search's own count, no engine to stop at.
    pub(crate) fn unbounded(steps: &mut u64) -> Ticks<'_> {
        Ticks {
            steps,
            check_at: u64::MAX,
        }
    }
}

/// [`QUIET`]'s address, the termination word of a search no host can stop.
pub(crate) fn quiet_word() -> *const u32 {
    QUIET.as_ptr().cast_const()
}

/// Whether the host set the termination word at `stop`.
///
/// # Safety
/// `stop` is a live termination word, the engine's or [`quiet_word`].
#[inline]
pub(super) unsafe fn stopped(stop: *const u32) -> bool {
    // SAFETY: as the function's contract. The word is an `AtomicU32` another thread may set.
    unsafe { core::sync::atomic::AtomicU32::from_ptr(stop.cast_mut()) }
        .load(core::sync::atomic::Ordering::Relaxed)
        != 0
}

impl Ticks<'_> {
    /// One step, or `false` where it is the one that has to be the engine's.
    #[inline]
    fn take(&mut self) -> bool {
        if *self.steps + 1 >= self.check_at {
            return false;
        }
        *self.steps += 1;
        true
    }

    /// How many steps there are before the one that has to be the engine's.
    #[inline]
    fn room(&self) -> usize {
        usize::try_from(self.check_at.saturating_sub(*self.steps + 1)).unwrap_or(usize::MAX)
    }

    /// `taken` steps, short of the one that has to be the engine's.
    #[inline]
    fn took(&mut self, taken: usize) {
        let short = self.check_at.saturating_sub(1).max(*self.steps);
        *self.steps = self.steps.saturating_add(taken as u64).min(short);
    }
}

/// One attempt at a position, by any of the three matchers.
pub(super) trait Attempts<U: Unit> {
    /// Where a match beginning at `at` ends, or `None`.
    ///
    /// `Err` where the pattern ran out of room or budget. The groups are left in the search's
    /// [`Match`].
    fn attempt(&mut self, units: &[U], at: usize) -> Result<Option<usize>, &'static str>;

    /// What the last attempt cost, counted where `--features regexp-report` counts.
    #[cfg_attr(
        not(feature = "regexp-report"),
        expect(
            clippy::trivially_copy_pass_by_ref,
            reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
        )
    )]
    fn spent(&self, cost: &cost::Handle);

    /// Where the search goes after a failed attempt at `at`, whose character ends at `step`.
    ///
    /// Further where the program proved that no match begins before somewhere later
    /// ([`program`]).
    ///
    /// [`program`]: super::program
    #[inline(always)]
    fn resume(&self, _: &[U], at: usize, step: usize, _: Flags) -> usize {
        at + step
    }

    /// Where the last attempt's leading run ended, where its machine code noted it
    /// ([`rockjumper_jit::regexp::Search::parked`]).
    #[inline(always)]
    fn parked(&self) -> Option<usize> {
        None
    }
}
/// Every match from `at` on, each handed to `each` and `at` moved past it.
///
/// An empty match moves one step. Ends when a search finds none (`Done(None)`), fails, or pauses at
/// the engine's checkpoint with `at` where to go on.
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, and the loop's position and callback"
)]
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
pub(crate) fn search_each<U: Unit>(
    plan: &MatcherPlan,
    cost: &cost::Handle,
    units: &[U],
    at: &mut usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
    each: &mut impl FnMut(&Match),
) -> Scan {
    while *at <= units.len() {
        match search(plan, cost, units, *at, flags, found, ticks) {
            Scan::Done(Some((start, end))) => {
                each(found);
                *at = if start == end {
                    end + step_width(units, end, flags)
                } else {
                    end
                };
                if !ticks.take() {
                    return Scan::Paused(*at);
                }
            }
            Scan::Paused(next) => {
                *at = next;
                return Scan::Paused(next);
            }
            other => return other,
        }
    }
    Scan::Done(None)
}

/// [`search_each`] for a pattern with no groups, each match's span handed to `each`.
///
/// Where the engine scans and the machine code tries each position, its attempts are laid out
/// once for every match rather than once a match.
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
pub(crate) fn search_spans<U: Unit>(
    plan: &MatcherPlan,
    cost: &cost::Handle,
    units: &[U],
    at: &mut usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
    each: &mut impl FnMut(u32, u32),
) -> Scan {
    if let Some(program) = plan.program.as_ref()
        && let Some(code) = program.code(U::WIDTH)
        && (scans_in_code(&plan.start, units) || plan.start.scans_short && units.len() <= SHORT)
    {
        return spans_in_code(
            plan, program, code, cost, units, at, flags, found, ticks, each,
        );
    }
    if let Some(program) = plan.program.as_ref()
        && let Some(code) = program.code(U::WIDTH)
        && !flags.contains(Flags::STICKY)
        && !plan.start.anchored
    {
        let context = Context {
            pattern: &plan.pattern,
            flags,
        };
        let mut attempts = program.native(code, &context, units, &mut found.program);
        while *at <= units.len() {
            match scan(&plan.start, cost, units, *at, flags, &mut attempts, ticks) {
                Scan::Done(Some((start, end))) => {
                    each(start as u32, end as u32);
                    *at = if start == end {
                        end + step_width(units, end, flags)
                    } else {
                        end
                    };
                    if !ticks.take() {
                        return Scan::Paused(*at);
                    }
                }
                Scan::Paused(next) => {
                    *at = next;
                    return Scan::Paused(next);
                }
                other => return other,
            }
        }
        return Scan::Done(None);
    }
    search_each(plan, cost, units, at, flags, found, ticks, &mut |found| {
        let (start, end) = found.whole();
        each(start, end);
    })
}

/// [`search_spans`] where the machine code scans for itself, going on past each match it writes.
///
/// As far as [`search_in_code`] goes, each match counted as a search of its own counts.
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
fn spans_in_code<U: Unit>(
    plan: &MatcherPlan,
    program: &Program,
    code: &ir::Code,
    cost: &cost::Handle,
    units: &[U],
    at: &mut usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
    each: &mut impl FnMut(u32, u32),
) -> Scan {
    /// How many matches a run of the code writes before it answers.
    const ROOM: usize = 64;
    let mut batch = [0u32; 2 * ROOM];
    let context = Context {
        pattern: &plan.pattern,
        flags,
    };
    loop {
        let Some(last) = units
            .len()
            .checked_sub(plan.start.least as usize)
            .filter(|&last| *at <= last)
        else {
            return Scan::Done(None);
        };
        let reach = last.min(at.saturating_add(ticks.room()));
        let mut attempts = program.native(code, &context, units, &mut found.program);
        let (scanned, written) = attempts.scan_spans(*at, reach, &mut batch);
        <super::program::Native<'_> as Attempts<U>>::spent(&attempts, cost);
        let mut from = *at;
        for &[start, end] in batch[..written * 2].as_chunks::<2>().0 {
            ticks.took(start as usize - from);
            cost::matched(cost);
            each(start, end);
            let end = end as usize;
            // A written match is never empty.
            *at = end;
            from = end;
            if !ticks.take() {
                return Scan::Paused(*at);
            }
        }
        match scanned {
            Err(message) if message == OUT_OF_STEPS => return Scan::Paused(attempts.paused_at()),
            Err(message) => return Scan::Failed(message),
            Ok(Ok((begun, end))) => {
                ticks.took(begun - from);
                cost::matched(cost);
                each(begun as u32, end as u32);
                *at = if begun == end {
                    end + step_width(units, end, flags)
                } else {
                    end
                };
                if !ticks.take() {
                    return Scan::Paused(*at);
                }
            }
            // A match it wrote may end past where the scan could begin one, which then is over.
            Ok(Err(())) if reach < last && from > reach => return Scan::Paused(*at),
            Ok(Err(())) if reach < last => {
                ticks.took(reach - from + 1);
                // The first position the code did not try, as [`search_in_code`] has it.
                let inside = flags.unicode_mode()
                    && reach > 0
                    && (0xdc00..0xe000).contains(&units[reach].wide())
                    && (0xd800..0xdc00).contains(&units[reach - 1].wide());
                *at = if inside {
                    reach + 1
                } else {
                    reach + step_width(units, reach, flags)
                };
                return Scan::Paused(*at);
            }
            Ok(Err(())) => return Scan::Done(None),
        }
    }
}

/// The search of `units` from `at` by the plan's pattern, its groups' spans in `found`.
///
/// The matcher is chosen once, the machine code for the subject's width where compiled
/// ([`Program::prepare`]), else the program by the loop, else the syntax tree.
#[inline(always)]
pub(crate) fn search<U: Unit>(
    plan: &MatcherPlan,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    match &plan.program {
        Some(program) => match program.code(U::WIDTH) {
            Some(code) => search_native(plan, program, code, cost, units, at, flags, found, ticks),
            None => search_looped(plan, program, cost, units, at, flags, found, ticks),
        },
        None => search_tree(plan, cost, units, at, flags, found, ticks),
    }
}

/// [`search`] by the machine code, then the [`Native`] attempts.
///
/// The one position a sticky or anchored search refuses is ruled out before anything is laid out.
///
/// [`Native`]: super::program::Native
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
#[inline(always)]
pub(crate) fn search_native<U: Unit>(
    plan: &MatcherPlan,
    program: &Program,
    code: &ir::Code,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    let Some(at) = admitted(&plan.start, units, at, flags) else {
        return Scan::Done(None);
    };
    search_native_from(plan, program, code, cost, units, at, flags, found, ticks)
}

/// [`search_native`] from a position [`admitted`] has answered already, [`refused`]'s caller's.
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
#[inline(always)]
pub(crate) fn search_native_from<U: Unit>(
    plan: &MatcherPlan,
    program: &Program,
    code: &ir::Code,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    // Asked first, and the other way out of line, inside the engine's scan, the question cost each
    // of a tokenizer's sticky searches eight instructions in register moves.
    if scans_in_code(&plan.start, units) {
        return search_in_code(plan, program, code, cost, units, at, flags, found, ticks);
    }
    let context = Context {
        pattern: &plan.pattern,
        flags,
    };
    let mut attempts = program.native(code, &context, units, &mut found.program);
    let scanned = scan(&plan.start, cost, units, at, flags, &mut attempts, ticks);
    if let Scan::Done(Some((start, end))) = scanned {
        attempts.matched(start, end);
    }
    scanned
}

/// Whether the machine code scans for itself over `units` ([`Start::code_scans`]).
///
/// [`Start::code_scans`]: crate::regexp::start::Start::code_scans
#[inline(always)]
fn scans_in_code<U: Unit>(start: &crate::regexp::start::Start, _: &[U]) -> bool {
    start.code_scans[U::WIDTH as usize]
}

/// [`search_native_from`] by the machine code's own scan.
///
/// As far as the last position with room for the shortest match, or the engine's next checkpoint.
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
#[inline(never)]
fn search_in_code<U: Unit>(
    plan: &MatcherPlan,
    program: &Program,
    code: &ir::Code,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    let start = &plan.start;
    let Some(last) = units
        .len()
        .checked_sub(start.least as usize)
        .filter(|&last| at <= last)
    else {
        return Scan::Done(None);
    };
    let reach = last.min(at.saturating_add(ticks.room()));
    let context = Context {
        pattern: &plan.pattern,
        flags,
    };
    let mut attempts = program.native(code, &context, units, &mut found.program);
    let scanned = attempts.scan(at, reach);
    <super::program::Native<'_> as Attempts<U>>::spent(&attempts, cost);
    match scanned {
        Err(message) if message == OUT_OF_STEPS => Scan::Paused(attempts.paused_at()),
        Err(message) => Scan::Failed(message),
        Ok(Ok((begun, end))) => {
            ticks.took(begun - at);
            cost::matched(cost);
            attempts.matched(begun, end);
            Scan::Done(Some((begun, end)))
        }
        Ok(Err(())) if reach < last => {
            ticks.took(reach - at + 1);
            // The first position the code did not try, past the character at `reach`, or past the
            // trail `reach` names in the middle of a pair, which the code stepped over.
            let inside = flags.unicode_mode()
                && reach > 0
                && (0xdc00..0xe000).contains(&units[reach].wide())
                && (0xd800..0xdc00).contains(&units[reach - 1].wide());
            Scan::Paused(if inside {
                reach + 1
            } else {
                reach + step_width(units, reach, flags)
            })
        }
        Ok(Err(())) => Scan::Done(None),
    }
}

/// [`search`] by the loop, the same way.
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
#[inline(never)]
pub(crate) fn search_looped<U: Unit>(
    plan: &MatcherPlan,
    program: &Program,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    let Some(at) = admitted(&plan.start, units, at, flags) else {
        return Scan::Done(None);
    };
    search_looped_from(plan, program, cost, units, at, flags, found, ticks)
}

/// [`search_looped`] from a position [`admitted`] has answered already.
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
#[inline(never)]
pub(crate) fn search_looped_from<U: Unit>(
    plan: &MatcherPlan,
    program: &Program,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    // A parking program has its own out-of-line scan, kept out of the code every program runs. Its
    // machine code is asked after the compiled mode's first choice, so none is asked if it parks.
    if program.parks() {
        return search_parked(plan, program, cost, units, at, flags, found, ticks);
    }
    let context = Context {
        pattern: &plan.pattern,
        flags,
    };
    let mut attempts = program.looped(&context, units, &mut found.program);
    let scanned = scan(&plan.start, cost, units, at, flags, &mut attempts, ticks);
    if let Scan::Done(Some((start, end))) = scanned {
        found.matched(start, end);
    }
    scanned
}

/// [`search_looped_from`] for a program that parks the search ([`Parked`]).
///
/// By its machine code where compiled, else by the loop.
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
#[expect(
    clippy::too_many_arguments,
    reason = "the search's own, passed in registers"
)]
#[inline(never)]
fn search_parked<U: Unit>(
    plan: &MatcherPlan,
    program: &Program,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    let context = Context {
        pattern: &plan.pattern,
        flags,
    };
    let Some(atom) = program.parked_behind() else {
        unreachable!("a program that parks has an atom")
    };
    if let Some(code) = program.parked_code(U::WIDTH) {
        let mut attempts = Parked {
            attempts: program.native(code, &context, units, &mut found.program),
            atom,
        };
        let scanned = scan(&plan.start, cost, units, at, flags, &mut attempts, ticks);
        if let Scan::Done(Some((start, end))) = scanned {
            attempts.attempts.matched(start, end);
        }
        return scanned;
    }
    let mut attempts = Parked {
        attempts: program.looped(&context, units, &mut found.program),
        atom,
    };
    let scanned = scan(&plan.start, cost, units, at, flags, &mut attempts, ticks);
    if let Scan::Done(Some((start, end))) = scanned {
        found.matched(start, end);
    }
    scanned
}

/// [`search`] by the syntax tree, which writes its spans as it matches.
#[cfg_attr(
    not(feature = "regexp-report"),
    expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the cost handle is a unit without `regexp-report`, an `Rc` with it"
    )
)]
#[inline(never)]
fn search_tree<U: Unit>(
    plan: &MatcherPlan,
    cost: &cost::Handle,
    units: &[U],
    at: usize,
    flags: Flags,
    found: &mut Match,
    ticks: &mut Ticks<'_>,
) -> Scan {
    let Some(at) = admitted(&plan.start, units, at, flags) else {
        return Scan::Done(None);
    };
    let mut tree = Tree {
        pattern: &plan.pattern,
        flags,
        found,
    };
    scan(&plan.start, cost, units, at, flags, &mut tree, ticks)
}

/// Whether a sticky or anchored search of `text` from `at` is refused before any setup.
///
/// Such a search's one position is ruled out by [`admitted`], as most of a tokenizer's searches
/// are. `Err(())` for a refusal, `Ok(at)` with where the search begins.
#[inline(always)]
pub(crate) fn refused(
    plan: &MatcherPlan,
    text: rockjumper_syntax::TextRef<'_>,
    at: usize,
    flags: Flags,
) -> Result<usize, ()> {
    match text {
        rockjumper_syntax::TextRef::Latin1(units) => {
            admitted(&plan.start, units, at, flags).ok_or(())
        }
        rockjumper_syntax::TextRef::Utf16(units) => {
            admitted(&plan.start, units, at, flags).ok_or(())
        }
    }
}

/// Where a search may begin, or `None` where it cannot match at all.
///
/// For a search with one position, what can be said about it without an attempt.
#[inline(always)]
fn admitted<U: Unit>(
    start: &crate::regexp::start::Start,
    units: &[U],
    mut at: usize,
    flags: Flags,
) -> Option<usize> {
    // Every match takes a unit and none a one-byte subject holds can begin one, as for
    // `/[\u0100-\uffff]/` asked of Latin-1 text, so nothing is scanned. Not where position 0 is
    // exempt from the set, as after `^`, whose set is left empty.
    if U::as_bytes(units).is_some()
        && start.least > 0
        && !start.empty_prefix
        && start.first.as_ref().is_some_and(First::narrow_none)
    {
        return None;
    }
    let sticky = flags.contains(Flags::STICKY);
    // A `lastIndex` inside a surrogate pair is no position in unicode mode, so the specification
    // maps it back to the code point containing it.
    if flags.unicode_mode()
        && at > 0
        && units
            .get(at)
            .is_some_and(|&unit| (0xdc00..0xe000).contains(&unit.wide()))
        && units
            .get(at - 1)
            .is_some_and(|&unit| (0xd800..0xdc00).contains(&unit.wide()))
    {
        at -= 1;
    }
    // A match that must end at the end within a length begins at most that far before it
    // ([`crate::regexp::start::Start::tail`]), and a sticky search before that cannot match.
    if let Some(most) = start.tail {
        let mut from = units.len().saturating_sub(most as usize);
        if at < from {
            if sticky {
                return None;
            }
            if flags.unicode_mode()
                && from > 0
                && units
                    .get(from)
                    .is_some_and(|&unit| (0xdc00..0xe000).contains(&unit.wide()))
                && units
                    .get(from - 1)
                    .is_some_and(|&unit| (0xd800..0xdc00).contains(&unit.wide()))
            {
                from -= 1;
            }
            at = from;
        }
    }
    // A sticky or anchored pattern tries one position, so the scan's three questions are asked of
    // that one before an attempt.
    if sticky || start.anchored {
        if start.anchored && at > 0 {
            // Every path begins with `^` and `m` is not set, so it holds at position 0 and nowhere
            // else. `lastIndex` is not 0, so there is nothing to try.
            return None;
        }
        if (start.least as usize) > units.len().saturating_sub(at) {
            return None;
        }
        // The end position is exempt, as it is in the loop, a pattern whose match can be empty
        // there, `/\s*$/y`, has a first set all the same, and there is no unit to test.
        if at < units.len()
            && at >= usize::from(start.empty_prefix)
            && let Some(first) = &start.first
            && !u16::try_from(units[at].wide()).is_ok_and(|unit| first.holds(unit))
        {
            return None;
        }
    }
    Some(at)
}

/// The syntax tree's attempts, for a pattern with no program, at each position.
///
/// Its spans are written as it goes.
struct Tree<'a, 'f> {
    pattern: &'a Pattern,
    flags: Flags,
    found: &'f mut Match,
}

impl<U: Unit> Attempts<U> for Tree<'_, '_> {
    #[inline]
    fn attempt(&mut self, units: &[U], at: usize) -> Result<Option<usize>, &'static str> {
        let matched = match_over(self.pattern, self.flags, units, at, self.found)?;
        Ok(matched.then(|| self.found.whole().1 as usize))
    }

    #[inline(always)]
    fn spent(&self, cost: &cost::Handle) {
        #[cfg(feature = "regexp-report")]
        cost::attempt(cost, self.found.steps, true);
        #[cfg(not(feature = "regexp-report"))]
        cost::attempt(cost, 0, true);
    }
}

/// The scan over a subject of one width, by one matcher, from an [`admitted`] position.
#[inline(always)]
fn scan<U: Unit, A: Attempts<U>>(
    start: &crate::regexp::start::Start,
    cost: &cost::Handle,
    units: &[U],
    mut at: usize,
    flags: Flags,
    attempts: &mut A,
    ticks: &mut Ticks<'_>,
) -> Scan {
    let sticky = flags.contains(Flags::STICKY);
    let anchored = start.anchored;
    loop {
        // Positions that cannot begin a match are skipped untried, keeping the search linear
        // ([`crate::regexp::start`]).
        if !sticky && !anchored {
            let least = start.least as usize;
            if let Some((offset, literal)) = &start.prefix
                && let Some(bytes) = U::as_bytes(units)
                && at >= usize::from(start.empty_prefix)
            {
                // Where the literal is next found at or past its place in a match from here, less
                // that place, no match begins before it.
                let text = rockjumper_syntax::TextRef::Latin1(bytes);
                let found = text.find(rockjumper_syntax::TextRef::Latin1(literal), at + offset);
                at = found.map_or(units.len(), |found| found - offset);
            } else if let Some(first) = &start.first
                && at >= usize::from(start.empty_prefix)
            {
                at = skip_to(units, at, first, &start.window, start.scan.as_ref(), flags);
            } else if let Some(second) = &start.second
                && at >= usize::from(start.empty_prefix)
            {
                // The second unit, for a pattern whose first admits everything, set only under
                // `least >= 2`, so a second unit past the end retires the position anyway.
                if at + 1 < units.len() {
                    // The window, shifted, since what is known of a match's offsets 2 on is what is
                    // known of a scan's offsets 1 on starting one later.
                    let shifted: [Option<First>; WINDOW - 1] =
                        std::array::from_fn(|index| start.window.get(index + 1).copied().flatten());
                    at = skip_to(
                        units,
                        at + 1,
                        second,
                        &shifted,
                        start.scan_second.as_ref(),
                        flags,
                    )
                    .saturating_sub(1)
                    .max(at);
                }
            }
            if least > 0 && units.len().saturating_sub(at) < least {
                at = units.len() + 1;
            }
        }
        if at > units.len() {
            return Scan::Done(None);
        }
        let ended = attempts.attempt(units, at);
        attempts.spent(cost);
        let ended = match ended {
            Ok(ended) => ended,
            // A pause for the engine to look, the attempt again from here after it.
            Err(message) if message == OUT_OF_STEPS => return Scan::Paused(at),
            Err(message) => return Scan::Failed(message),
        };
        if let Some(end) = ended {
            cost::matched(cost);
            return Scan::Done(Some((at, end)));
        }
        // An anchored pattern matches only at its one position, every path beginning with `^`, so
        // the rest of the subject is not tried.
        if sticky || anchored {
            return Scan::Done(None);
        }
        // Step by a whole character, so that a failure in the middle of a surrogate pair does not
        // try again between its halves.
        let step = step_width(units, at, flags);
        // A program that begins with a run that gives nothing back has said where the next match
        // can begin, not inside the run it has just failed at ([`crate::regexp::program`]).
        at = attempts.resume(units, at, step, flags);
        if !ticks.take() {
            return Scan::Paused(at);
        }
    }
}

/// The longest subject [`first_start`] scans before a search is set up.
const SHORT: usize = 64;

/// Where a search of a short subject from its start can first begin a match, `None` where no
/// position can, asked before anything of a search is set up.
///
/// The position is where the search's own skip ([`skip_to`]) would take it. A longer subject, or an
/// expression [`Start::refusable`] is false for, answers 0.
///
/// [`Start::refusable`]: crate::regexp::start::Start::refusable
pub(crate) fn first_start<U: Unit>(
    start: &crate::regexp::start::Start,
    units: &[U],
    flags: Flags,
) -> Option<usize> {
    if !start.refusable {
        return Some(0);
    }
    let least = start.least as usize;
    if units.len() < least {
        return None;
    }
    let Some(first) = &start.first else {
        return Some(0);
    };
    if units.len() > SHORT {
        return Some(0);
    }
    let at = skip_to(units, 0, first, &start.window, start.scan.as_ref(), flags);
    (units.len() - at.min(units.len()) >= least).then_some(at)
}

/// Where a search of a short subject from `at`, past its start, can next begin a match, `None`
/// where no position can.
///
/// A path that begins with `^` outside multiline mode has no position past the start, and every
/// other path's first unit is among [`Start::first`], so it refuses positions there where the
/// start alone keeps an expression from being [`Start::refusable`]. A path that matches nothing
/// does so at the end alone, which the position handed back still reaches.
///
/// [`Start::first`]: crate::regexp::start::Start::first
/// [`Start::refusable`]: crate::regexp::start::Start::refusable
pub(crate) fn next_start<U: Unit>(
    start: &crate::regexp::start::Start,
    units: &[U],
    at: usize,
    flags: Flags,
) -> Option<usize> {
    debug_assert!(at > 0, "past the start, where a `^` path cannot match");
    let Some(first) = &start.first else {
        return Some(at);
    };
    if units.len() > SHORT || flags.contains(Flags::STICKY) {
        return Some(at);
    }
    let next = skip_to(units, at, first, &start.window, start.scan.as_ref(), flags);
    (units.len() - next.min(units.len()) >= start.least as usize).then_some(next)
}

/// The next position from `at` whose code unit could begin a match, or the end.
///
/// Outside unicode mode a position is a code unit, so the scan is a plain one over the slice.
fn skip_to<U: Unit>(
    units: &[U],
    at: usize,
    first: &First,
    window: &[Option<First>],
    nibbles: Option<&Nibbles>,
    flags: Flags,
) -> usize {
    if at >= units.len() {
        return at;
    }
    // A narrow subject sixteen positions at a time ([`crate::regexp::start::Nibbles`]), the last
    // few by the unit-at-a-time scan below.
    let mut at = at;
    if let (Some(bytes), Some(nibbles)) = (U::as_bytes(units), nibbles) {
        match nibbles.scan(bytes, at) {
            Ok(found) => return found,
            Err(rest) => at = rest,
        }
    }
    // A wide subject the same way, narrowed sixteen units at a time, where a position is a unit,
    // not in unicode mode, whose positions are characters.
    if let (Some(wide), Some(nibbles)) = (U::as_units(units), nibbles)
        && !flags.unicode_mode()
    {
        match nibbles.scan_wide(wide, at) {
            Ok(found) => return found,
            Err(rest) => at = rest,
        }
    }
    if !flags.unicode_mode() {
        // A narrow subject scans as bytes, and a unit too wide for it ends the scan. The first unit
        // is what the vector compare finds, the rest refuse positions.
        loop {
            let rest = &units[at..];
            let found = match first.only() {
                Some(one) => match U::narrowed(one) {
                    Some(one) => rest
                        .iter()
                        .position(|&unit| unit == one)
                        .unwrap_or(rest.len()),
                    None => rest.len(),
                },
                None => rest
                    .iter()
                    .position(|&unit| {
                        u16::try_from(unit.wide()).is_ok_and(|unit| first.holds(unit))
                    })
                    .unwrap_or(rest.len()),
            };
            at += found;
            if at >= units.len() || window_admits(units, at, window) {
                return at;
            }
            at += 1;
        }
    }
    // In unicode mode the scan steps by whole characters, the window applying too, since a position
    // inside a surrogate pair begins no match.
    while at < units.len()
        && !(u16::try_from(units[at].wide()).is_ok_and(|unit| first.holds(unit))
            && window_admits(units, at, window))
    {
        at += step_width(units, at, flags);
    }
    at
}

/// Whether the units just past `at` are ones a match beginning there could have.
///
/// Every filled offset is one a match must have a unit at, so a missing or foreign unit refuses the
/// position without entering the matcher.
#[inline]
fn window_admits<U: Unit>(units: &[U], at: usize, window: &[Option<First>]) -> bool {
    for (index, set) in window.iter().enumerate() {
        let Some(set) = set else { continue };
        let Some(&unit) = units.get(at + index + 1) else {
            return false;
        };
        if !u16::try_from(unit.wide()).is_ok_and(|unit| set.holds(unit)) {
            return false;
        }
    }
    true
}

/// How far past `at` the next character starts.
pub(crate) fn step_width<U: Unit>(units: &[U], at: usize, flags: Flags) -> usize {
    if flags.unicode_mode()
        && let Some(first) = units.get(at).map(|&unit| unit.wide())
        && (0xd800..0xdc00).contains(&first)
        && units
            .get(at + 1)
            .is_some_and(|&low| (0xdc00..0xe000).contains(&low.wide()))
    {
        return 2;
    }
    1
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A search to its end from 0, its steps lent without end wherever they run out, as a host
    /// with no engine to look would.
    fn lent_search(
        found: &mut Match,
        mut search: impl FnMut(&mut Match, &mut Ticks<'_>, usize) -> Scan,
    ) -> Scan {
        let (mut steps, mut at) = (0, 0);
        loop {
            let mut ticks = Ticks::unbounded(&mut steps);
            match search(found, &mut ticks, at) {
                Scan::Paused(next) if found.steps_ran_out() => {
                    found.lend_steps(u64::MAX, quiet_word());
                    at = next;
                }
                scanned => {
                    found.settle_steps();
                    return scanned;
                }
            }
        }
    }
    use crate::regexp::Plan;
    use rockjumper_syntax::Interner;
    use rockjumper_syntax::regexp::parse;

    #[test]
    #[cfg_attr(miri, ignore = "Miri runs no generated code")]
    fn the_code_scans_where_the_engine_would() {
        let patterns = [
            "[\\u{1F0A1}-\\u{1F0AE}]{2}",
            "(?:[\\u{1F0A1}\\u{1F0B1}]{2,3})|(?:[\\u{1F0AE}a]{2})",
            "\\u{1F0B1}a|b$",
            "(?=(\\u{1F0A1}))\\1b",
            ".",
            ".$",
            "a+",
            "(?:a|\\u{1F0AE})+b",
            "\\bb",
        ];
        let alphabet = [
            0xd83c,
            0xdca1,
            0xdcb1,
            0xdcae,
            u16::from(b'a'),
            u16::from(b'b'),
        ];
        let mut subjects: Vec<Vec<u16>> = vec![Vec::new()];
        let mut from = 0;
        for _ in 0..5 {
            let to = subjects.len();
            for index in from..to {
                for unit in alphabet {
                    let mut longer = subjects[index].clone();
                    longer.push(unit);
                    subjects.push(longer);
                }
            }
            from = to;
        }
        let mut arena = rockjumper_jit::CodeArena::default();
        let (mut tree, mut found) = (Match::default(), Match::default());
        let flags = Flags::parse("u").unwrap();
        for source in patterns {
            let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
            assert!(errors.is_empty(), "/{source}/u: {errors:?}");
            let Plan::Matcher(plan) = Plan::compile(pattern, flags) else {
                panic!("/{source}/ is not a literal")
            };
            let program = plan.program.as_ref().expect(source);
            for _ in 0..2 {
                program.prepare(flags, ir::Width::Wide, &mut arena);
            }
            let code = program.code(ir::Width::Wide).expect(source);
            for units in &subjects {
                assert!(scans_in_code(&plan.start, units.as_slice()), "/{source}/u");
                let mut expected = None;
                let mut at = 0;
                while at <= units.len() {
                    if crate::regexp::match_at(
                        &plan.pattern,
                        None,
                        flags,
                        crate::heap::string::Units::Wide(units),
                        at,
                        &mut tree,
                    )
                    .unwrap()
                    {
                        expected = tree
                            .span(0)
                            .map(|(start, end)| (start as usize, end as usize));
                        break;
                    }
                    at += step_width(units, at, flags);
                }
                // A checkpoint at every step, and none.
                for check_at in [1, u64::MAX] {
                    let (mut at, cost) = (0, cost::Handle::default());
                    let answer = loop {
                        let mut steps = 0;
                        let mut ticks = Ticks {
                            check_at,
                            ..Ticks::unbounded(&mut steps)
                        };
                        match search_native(
                            &plan,
                            program,
                            code,
                            &cost,
                            units.as_slice(),
                            at,
                            flags,
                            &mut found,
                            &mut ticks,
                        ) {
                            // Steps lent where they ran out, the attempt again from where it was.
                            Scan::Paused(next) if found.steps_ran_out() => {
                                found.lend_steps(u64::MAX, quiet_word());
                                at = next;
                            }
                            Scan::Paused(next) => {
                                assert!(
                                    next > at && next <= units.len(),
                                    "/{source}/u, {units:?}: paused at {next} from {at}"
                                );
                                at = next;
                            }
                            Scan::Done(done) => break done,
                            Scan::Failed(message) => panic!("/{source}/u, {units:?}: {message}"),
                        }
                    };
                    found.settle_steps();
                    assert_eq!(
                        answer, expected,
                        "/{source}/u, {units:?}, a checkpoint at {check_at}"
                    );
                    if let Some(span) = answer {
                        assert_eq!(
                            found
                                .span(0)
                                .map(|(start, end)| (start as usize, end as usize)),
                            Some(span)
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_parked_search_finds_what_the_tree_finds() {
        let patterns = [
            "[ab]*c",
            "a+b",
            "[ab]*=",
            "\\d+[a-z]",
            "[ab]+=|a",
            "(?:[ab]+=)+ ",
            "[ab]*(=+) ",
            "a*\\n",
            "[^\\n]+\\n",
            "a+$",
            "a*$",
            "[ab]*$",
            "\\s*$",
            "[a\\n]*$",
            "^\\s*|\\s*$",
            "^b|a*$",
            "^a|[ab]*=",
            "b|a*$",
            "a*$|b",
            "\\w+\\b=",
            "\\w*\\b=",
            "[ab]*\\ba",
            "[ab]+\\Bb",
            "\\w*\\b$",
            "\\b\\w+\\b=",
            "a*|b",
            "a*b|",
            "x[ab]*=",
            "y|.[b]*=",
            "a*\\s*=",
            "[ab]+=*\\b ",
            "(a+)=",
            "a{2,}=",
            "a{0,2}=",
            "a*?=",
            "[ab]*(?:=|$)",
            // A set tested by its complement, and one whose complement is cheaper but too long to
            // compare.
            "[^=]+",
            "[^ab=]+ ",
            "[^ \\n]+=",
            "[\\0-\\x09\\x0b-\\x1f!-<>-`c-\\x7f]+",
        ];
        let alphabet: Vec<u16> = "ab= 1\n".encode_utf16().collect();
        let mut subjects: Vec<Vec<u16>> = vec![Vec::new()];
        let mut from = 0;
        for _ in 0..5 {
            let to = subjects.len();
            for index in from..to {
                for &unit in &alphabet {
                    let mut longer = subjects[index].clone();
                    longer.push(unit);
                    subjects.push(longer);
                }
            }
            from = to;
        }
        let mut arena = rockjumper_jit::CodeArena::default();
        let (mut tree, mut found) = (Match::default(), Match::default());
        for source in patterns {
            for letters in ["", "u", "m"] {
                let flags = Flags::parse(letters).unwrap();
                let (pattern, errors) = parse(source.as_bytes(), flags, &mut Interner::new());
                assert!(errors.is_empty(), "/{source}/{letters}: {errors:?}");
                let (again, _) = parse(source.as_bytes(), flags, &mut Interner::new());
                let Plan::Matcher(plan) = Plan::compile(pattern, flags) else {
                    panic!("/{source}/ is not a literal")
                };
                let Plan::Matcher(machine) = Plan::compile(again, flags) else {
                    panic!("/{source}/ is not a literal")
                };
                let program = plan.program.as_ref().expect(source);
                // The loop's plan is never prepared. The other's is, as the compiled mode does at
                // the second search.
                let compiled = machine.program.as_ref().expect(source);
                for width in [ir::Width::Narrow, ir::Width::Wide] {
                    compiled.prepare(flags, width, &mut arena);
                    compiled.prepare(flags, width, &mut arena);
                }
                for units in &subjects {
                    let mut expected = None;
                    let mut at = 0;
                    while at <= units.len() {
                        if crate::regexp::match_at(
                            &plan.pattern,
                            None,
                            flags,
                            crate::heap::string::Units::Wide(units),
                            at,
                            &mut tree,
                        )
                        .unwrap()
                        {
                            expected = tree.span(0);
                            break;
                        }
                        at += step_width(units, at, flags);
                    }
                    let expected = expected.map(|(start, end)| (start as usize, end as usize));
                    let handle = cost::Handle::default;
                    let looped = lent_search(&mut found, |found, ticks, at| {
                        search_looped(
                            &plan,
                            program,
                            &handle(),
                            units.as_slice(),
                            at,
                            flags,
                            found,
                            ticks,
                        )
                    });
                    assert!(
                        matches!(looped, Scan::Done(done) if done == expected),
                        "the loop: /{source}/{letters}, {units:?}"
                    );
                    // A program that parks has its machine code where a search of the loop finds
                    // it.
                    let native = match compiled.code(ir::Width::Wide) {
                        Some(code) => Some(lent_search(&mut found, |found, ticks, at| {
                            search_native(
                                &machine,
                                compiled,
                                code,
                                &handle(),
                                units.as_slice(),
                                at,
                                flags,
                                found,
                                ticks,
                            )
                        })),
                        None if compiled.parks() => {
                            Some(lent_search(&mut found, |found, ticks, at| {
                                search_looped(
                                    &machine,
                                    compiled,
                                    &handle(),
                                    units.as_slice(),
                                    at,
                                    flags,
                                    found,
                                    ticks,
                                )
                            }))
                        }
                        None => None,
                    };
                    if let Some(native) = native {
                        assert!(
                            matches!(native, Scan::Done(done) if done == expected),
                            "machine code: /{source}/{letters}, {units:?}"
                        );
                    }
                    // The code's own scan, as compiled JavaScript asks it (`Native::scan`), to the
                    // last position with room for the shortest match.
                    if let Some(code) = compiled
                        .code(ir::Width::Wide)
                        .or_else(|| compiled.parked_code(ir::Width::Wide))
                    {
                        let least = machine.start.least as usize;
                        let scanned = match units.len().checked_sub(least) {
                            None => None,
                            Some(last) => {
                                let context = Context {
                                    pattern: &machine.pattern,
                                    flags,
                                };
                                let mut attempts = compiled.native(
                                    code,
                                    &context,
                                    units.as_slice(),
                                    &mut found.program,
                                );
                                attempts.scan(0, last).unwrap().ok()
                            }
                        };
                        assert_eq!(
                            scanned, expected,
                            "the code's own scan: /{source}/{letters}, {units:?}"
                        );
                    }
                }
            }
        }
    }
}
