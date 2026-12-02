// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a site has lost, which its body's next compile does not bet on again.
//!
//! The feedback vector's first form, and the part only the deoptimizer writes, a byte of *failed*
//! bits per instruction that ever deopted, in the engine's [`Jit`]. The interpreter's own
//! feedback, cache lines, call records, the adds that were not numbers, is read where it lives
//! until the vector takes it over.
//!
//! [`Jit`]: super::Jit

use rockjumper_jit::opt::graph::Site;

use crate::Engine;
use crate::bytecode::Pc;
use crate::function::CodeId;

/// Which bets a site has lost, one bit each.
///
/// Each bit only goes from clear to set, so a body never deopts at a site for ever.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct Failed(pub u16);

impl Failed {
    /// An operand was not a thirty-two-bit integer, or the answer was not one.
    pub(crate) const INT32: Self = Self(1);
    /// An operand was not a number at all.
    pub(crate) const NUMBER: Self = Self(2);
    /// A receiver's layout was not the one the site learned.
    pub(crate) const SHAPE: Self = Self(4);
    /// A read met a hole or a binding in its dead zone.
    pub(crate) const HOLE: Self = Self(8);
    /// An index was outside the run.
    pub(crate) const BOUNDS: Self = Self(16);
    /// The site had never run when compiled, and the body left there.
    ///
    /// By `Op::SoftDeopt`. A site run since that still says nothing is not left at again.
    pub(crate) const COLD: Self = Self(32);
    /// A check a pass lifted out of a loop failed, recorded at [`BODY`].
    ///
    /// Its checks stay put from then on.
    pub(crate) const HOISTED: Self = Self(64);
    /// A body built for one function ([`build::build`]) was entered by another.
    ///
    /// Recorded at [`BODY`], built for any function from then on.
    ///
    /// [`build::build`]: super::build::build
    pub(crate) const CLOSURE: Self = Self(128);
    /// A kind check narrowed to its site's kinds failed where lifted out of a loop.
    ///
    /// `Op::CheckElementsKind`'s `least`, recorded at [`BODY`], whose checks then admit what their
    /// reads do.
    pub(crate) const NARROWED: Self = Self(256);
    /// A value bet to be a string was not one (`Op::CheckString`), recorded with [`Failed::SHAPE`].
    ///
    /// Its own bit is for the string operators' bets.
    pub(crate) const STRING: Self = Self(512);
}

/// What a site has lost, and how often a later body lost one again.
///
/// Counted only for a body built after the site last learned ([`Lost::at`]), until
/// [`Lost::GIVE_UP`].
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Lost {
    pub(crate) bits: u16,
    pub(crate) again: u8,
    /// The loss clock ([`Jit::losses`]) when the site last learned, a bit, or a loss again.
    ///
    /// [`Jit::losses`]: super::Jit::losses
    pub(crate) at: u32,
}

impl Lost {
    pub(crate) const GIVE_UP: u8 = 3;
}

/// The instruction a whole-body failure is recorded at, where no body has one.
pub(crate) const BODY: Site = Site::instruction(Pc::MAX);

/// Whether the site of `code` has lost the bet.
///
/// An instruction's, or a value a loop carries ([`Site::local`]).
pub(crate) fn failed(
    engine: super::view::View<'_>,
    code: CodeId,
    site: Site,
    what: Failed,
) -> bool {
    engine
        .jit
        .lost(code)
        .and_then(|held| held.get(&site))
        .is_some_and(|held| held.bits & what.0 != 0)
}

/// Whether the site has lost again as often as it may, see [`Lost`].
pub(crate) fn given_up(engine: super::view::View<'_>, code: CodeId, site: Site) -> bool {
    engine
        .jit
        .lost(code)
        .and_then(|held| held.get(&site))
        .is_some_and(|held| held.again >= Lost::GIVE_UP)
}

/// Records the loss, and whether a newer body lost it again.
///
/// The loss is also kept for the same function in other realms.
pub(crate) fn fail(
    engine: &mut Engine,
    code: CodeId,
    site: Site,
    what: Failed,
    again: bool,
    built: u32,
) {
    let clock = engine.jit.losses.saturating_add(1);
    let held = engine
        .jit
        .failed
        .entry(code.raw())
        .or_default()
        .entry(site)
        .or_default();
    let lost_again = again && held.bits & what.0 != 0 && held.at <= built;
    if lost_again {
        held.again = held.again.saturating_add(1);
    }
    let learned = lost_again || held.bits & what.0 != what.0;
    held.bits |= what.0;
    if learned {
        held.at = clock;
    }
    let held = *held;
    if learned {
        engine.jit.losses = clock;
    }
    if carrying()
        && let Some(key) = elsewhere(engine, code)
    {
        let kept = engine
            .jit
            .lost_elsewhere
            .entry(key)
            .or_default()
            .entry(site)
            .or_default();
        kept.bits |= held.bits;
        kept.again = kept.again.max(held.again);
    }
}

/// A body as every realm knows it, its text's length, place and instructions.
///
/// A loss under this key reaches the same function's first compile in the next realm.
pub(crate) type Elsewhere = (u32, u32, u32, u32);

/// A body's [`Elsewhere`] key, `None` for a twin's (`builtins::twins`).
///
/// Every realm has the same twins, and a loss carried over would take their reduction from every
/// program after.
pub(crate) fn elsewhere(engine: &Engine, code: CodeId) -> Option<Elsewhere> {
    let body = engine.codes.try_get(code)?;
    if body.flags.contains(crate::bytecode::CodeFlags::PRIVILEGED) {
        return None;
    }
    let len = if body.source.is_none() {
        0
    } else {
        engine.source_len(body.source)
    };
    Some((len, body.span.0, body.span.1, body.instrs.len() as u32))
}

/// Seeds a body with its function's losses elsewhere and a hot body's heat.
pub(crate) fn seed(engine: &mut Engine, code: CodeId) {
    if !carrying()
        || (engine.jit.lost_elsewhere.is_empty()
            && engine.jit.hot_elsewhere.is_empty()
            && engine.jit.fed_elsewhere.is_empty()
            && engine.jit.sooner_elsewhere.is_empty())
    {
        return;
    }
    let Some(key) = elsewhere(engine, code) else {
        return;
    };
    // Fed where the function ran often enough elsewhere, not a stub, which is made again when it
    // compiles and seeded then.
    if engine.jit.fed_elsewhere.contains(&key)
        && let Some(body) = engine.codes.try_get(code)
        && !body.flags.contains(crate::bytecode::CodeFlags::LAZY)
    {
        body.feed(&engine.strings, engine.jit.enabled);
    }
    if carrying_heat()
        && let Some(body) = engine.codes.try_get(code)
        && body.heat.get() == super::Heat::default()
    {
        if engine.jit.hot_elsewhere.contains(&key) {
            body.heat.set(super::Heat::proven());
        } else if engine.jit.sooner_elsewhere.contains(&key) {
            body.heat.set(super::Heat::tepid());
        }
    }
    let Some(lost) = engine.jit.lost_elsewhere.get(&key) else {
        return;
    };
    let lost: Vec<(Site, Lost)> = lost.iter().map(|(&site, &held)| (site, held)).collect();
    for (site, held) in lost {
        let mine = engine
            .jit
            .failed
            .entry(code.raw())
            .or_default()
            .entry(site)
            .or_default();
        mine.bits |= held.bits;
        mine.again = mine.again.max(held.again);
    }
}

/// Notes that the function of `code` was given its feedback here, for later realms.
///
/// Entered as often as a body is fed at, or turned a loop (`crate::bytecode::LazyTable`), which
/// [`seed`] feeds.
pub(crate) fn was_fed(engine: &mut Engine, code: CodeId) {
    if !carrying() {
        return;
    }
    if let Some(key) = elsewhere(engine, code) {
        engine.jit.fed_elsewhere.insert(key);
    }
}

/// Notes that the function of `code` was hot here, for its bodies in later realms.
///
/// See [`seed`]. Each realm warms the same functions again otherwise.
pub(crate) fn was_hot(engine: &mut Engine, code: CodeId) {
    if !carrying() || !carrying_heat() {
        return;
    }
    if let Some(key) = elsewhere(engine, code) {
        engine.jit.hot_elsewhere.insert(key);
    }
}

/// Notes that the function of `code` was compiled here sooner than hot elsewhere.
///
/// See `super::HOT_ELSEWHERE` and [`seed`]. One not hot by then is not asked that soon again.
pub(crate) fn was_sooner(engine: &mut Engine, code: CodeId) {
    if !carrying() || !carrying_heat() {
        return;
    }
    if let Some(key) = elsewhere(engine, code) {
        engine.jit.sooner_elsewhere.insert(key);
    }
}

#[cfg(all(test, not(miri)))]
mod tests {
    use super::*;

    fn body(engine: &mut Engine, source: &str) -> CodeId {
        engine.eval(source).expect("the source runs");
        let function = engine.eval("f").expect("the source defines f");
        engine
            .code_of_function(function)
            .expect("f is a compiled function")
    }

    #[test]
    fn a_loss_counts_again_only_for_a_body_built_after_the_site_learned() {
        let mut engine = Engine::new();
        engine.stress_jit(1_000_000);
        let code = body(&mut engine, "function f(o){return o.x;} f({x: 1});");
        let site = Site::instruction(1);
        let again = |engine: &Engine| engine.jit.failed[&code.raw()][&site].again;
        let before = engine.jit.losses;
        fail(&mut engine, code, site, Failed::SHAPE, true, before);
        let learned = engine.jit.losses;
        assert!(learned > before, "the first loss is learned");
        for _ in 0..4 {
            fail(&mut engine, code, site, Failed::SHAPE, true, before);
        }
        assert_eq!(
            again(&engine),
            0,
            "bodies built before the loss lose for the same reason"
        );
        fail(&mut engine, code, site, Failed::SHAPE, true, learned);
        assert_eq!(again(&engine), 1, "a body built after it loses again");
        fail(&mut engine, code, site, Failed::SHAPE, true, learned);
        assert_eq!(
            again(&engine),
            1,
            "one built before the loss again knew no more"
        );
        fail(&mut engine, code, site, Failed::SHAPE, false, u32::MAX);
        assert_eq!(
            again(&engine),
            1,
            "a body's second exit there is no new body's"
        );
    }

    #[test]
    fn a_body_is_fed_at_its_eighth_entry_or_its_first_loop_turn() {
        let mut engine = Engine::new();
        let called = body(
            &mut engine,
            "function f(o){return o.x;} for (let i = 0; i < 7; i++) f({x: i});",
        );
        assert!(
            !engine.codes.get(called).caches.is_made(),
            "seven entries feed nothing"
        );
        engine.eval("f({x: 8})").unwrap();
        assert!(engine.codes.get(called).caches.is_made(), "the eighth does");
        let looped = body(
            &mut engine,
            "function f(){let s = 0; for (let i = 0; i < 2; i++) s += i; return s;} f();",
        );
        assert!(
            engine.codes.get(looped).caches.is_made(),
            "a loop's first turn does"
        );
    }

    #[test]
    fn a_constructors_sites_learn_the_additions_the_shared_table_answers() {
        let mut engine = Engine::new();
        let code = body(
            &mut engine,
            "function f(r, g) { this.r = r; this.g = g; } for (let i = 0; i < 20; i++) new f(i, i);",
        );
        let held = engine.codes.get(code);
        assert!(held.caches.is_made(), "fed at its eighth entry");
        for index in 0..2 {
            assert_eq!(
                held.caches.line(index).learned,
                crate::bytecode::Learned::AddProp,
                "site {index} learned its addition"
            );
        }
    }

    #[test]
    fn a_base_constructors_site_learns_each_subclasss_addition_the_shared_table_answers() {
        let mut engine = Engine::new();
        let code = body(
            &mut engine,
            "class f { constructor(r) { this.r = r; } } class a extends f {} class b extends f {} class c extends f {} \
             for (let i = 0; i < 20; i++) for (const k of [a, b, c]) new k(i);",
        );
        let held = engine.codes.get(code);
        let mut met = held.profile().expect("fed").seen.borrow().at(0).to_vec();
        met.push(held.caches.line(0));
        assert!(
            met.iter()
                .all(|old| old.learned == crate::bytecode::Learned::AddProp),
            "{met:?}"
        );
        let mut layouts: Vec<_> = met.iter().map(|old| old.shape).collect();
        layouts.sort();
        layouts.dedup();
        assert_eq!(layouts.len(), 3, "each subclass's addition: {met:?}");
    }

    #[test]
    fn a_getter_site_keeps_what_a_receiver_without_the_getter_finds() {
        use crate::bytecode::Learned;
        let mut engine = Engine::new();
        let code = body(
            &mut engine,
            "function Duplex() { this.w = 1; } \
             Object.defineProperty(Duplex.prototype, 'writable', { get() { return this.w; } }); \
             function Request() { this.url = '/'; } function Response() { this.writable = 2; } \
             function Other() {} new Other(); \
             function f(stream) { return stream.writable; } \
             var sock = new Duplex(), req = new Request(), res = new Response(); \
             for (let i = 0; i < 20; i++) f(sock); f(req); f(req);",
        );
        let absent = |engine: &Engine| {
            let held = engine.codes.get(code);
            let seen = held.profile().expect("fed").seen.borrow();
            seen.at(0).iter().copied().find(|old| old.is_absence())
        };
        assert_eq!(
            engine.codes.get(code).caches.line(0).learned,
            Learned::Getter,
            "the line is the getter's still"
        );
        let noted = absent(&engine).expect("the request's layout, absent, beside the line");
        assert_eq!(noted.generation, engine.protos);
        // A prototype moves, the absence is vouched for no longer, and the next read vouches again.
        engine.eval("Other.prototype.late = 1").expect("it runs");
        assert_ne!(absent(&engine).expect("kept").generation, engine.protos);
        engine.eval("f(req)").expect("it runs");
        assert_eq!(absent(&engine).expect("kept").generation, engine.protos);
        // A field of the name takes the line, as the table's way would, the getter's kept beside.
        engine.eval("f(res)").expect("it runs");
        let held = engine.codes.get(code);
        assert_eq!(held.caches.line(0).learned, Learned::Slot);
        let seen = held.profile().expect("fed").seen.borrow();
        assert!(
            seen.at(0).iter().any(|old| old.learned == Learned::Getter),
            "{:?}",
            seen.at(0)
        );
    }

    #[test]
    fn without_a_compiler_only_a_stores_line_keeps_the_layouts_it_moved_on_from() {
        for compiling in [false, true] {
            let mut engine = Engine::new();
            engine.set_compiling(compiling);
            let code = body(
                &mut engine,
                "function f(o) { o.n = 1; return o.v; } \
                 for (let i = 0; i < 20; i++) for (const o of [{ v: 1 }, { w: 0, v: 2 }, { x: 0, y: 0, v: 3 }]) f(o);",
            );
            let held = engine.codes.get(code);
            let seen = held.profile().expect("fed").seen.borrow();
            assert!(
                !seen.at(0).is_empty(),
                "the addition's layouts, compiling {compiling}"
            );
            assert_eq!(
                seen.at(1).is_empty(),
                !compiling,
                "the read's layouts, compiling {compiling}"
            );
        }
    }

    #[test]
    fn a_body_not_fed_yet_is_not_written_out() {
        let mut engine = Engine::new();
        let code = body(
            &mut engine,
            "function f(o) { return o.x; } for (let i = 0; i < 7; i++) f({x: i});",
        );
        assert!(
            !super::super::plan::inlinable(
                super::super::view::View::of(&engine),
                code,
                code,
                false
            ),
            "seven entries"
        );
        engine.eval("f({x: 7})").unwrap();
        assert!(
            super::super::plan::inlinable(super::super::view::View::of(&engine), code, code, false),
            "fed at the eighth"
        );
    }

    #[test]
    fn a_site_the_full_callee_lists_leave_out_names_no_only_callee() {
        let mut engine = Engine::new();
        let calls = "p[n & 1](); ".repeat(40);
        let source = format!(
            "var p = [function () {{}}, function () {{}}]; function f(n) {{ {calls} }} for (let i = 0; i < 20; i++) f(i);"
        );
        let code = body(&mut engine, &source);
        let held = engine.codes.get(code);
        let last = held
            .instrs
            .iter()
            .rposition(|&instr| crate::bytecode::Code::is_call(instr))
            .expect("a call") as u32;
        assert!(
            !held.callees_complete(last),
            "past the sites whose callees are listed"
        );
        assert_eq!(held.only_callee(last), None);
    }

    #[test]
    fn a_function_fed_in_one_realm_is_fed_from_the_start_in_the_next() {
        let mut engine = Engine::new();
        let first = body(
            &mut engine,
            "function f(o){return o.x;} for (let i = 0; i < 8; i++) f({x: i});",
        );
        assert!(engine.codes.get(first).caches.is_made());
        let realm = engine.create_realm_handle();
        let second = engine.in_realm(realm.index(), |engine| {
            body(
                engine,
                "function f(o){return o.x;} for (let i = 0; i < 1; i++) f({x: i});",
            )
        });
        assert_ne!(first, second);
        assert!(
            engine.codes.get(second).caches.is_made(),
            "fed though entered once"
        );
    }

    #[test]
    fn a_twins_loss_stays_in_its_realm() {
        let mut engine = Engine::new();
        engine.stress_jit(1_000_000);
        let twin_of_map = |engine: &mut Engine| {
            engine.make_twins();
            let map = engine.realm.twin_natives[1];
            let twin = engine.twin_for(map, 1).expect("map has a twin");
            engine
                .code_of_function(crate::value::Value::object(twin.raw()))
                .expect("a twin's body")
        };
        let first = twin_of_map(&mut engine);
        fail(
            &mut engine,
            first,
            Site::instruction(3),
            Failed::SHAPE,
            false,
            u32::MAX,
        );
        assert!(
            engine
                .jit
                .failed
                .get(&first.raw())
                .is_some_and(|held| held.contains_key(&Site::instruction(3)))
        );
        let realm = engine.create_realm_handle();
        let second = engine.in_realm(realm.index(), twin_of_map);
        assert_ne!(first, second);
        seed(&mut engine, second);
        assert!(
            engine
                .jit
                .failed
                .get(&second.raw())
                .is_none_or(|held| !held.contains_key(&Site::instruction(3)))
        );
    }

    #[test]
    fn a_lifted_check_lost_in_a_callee_is_learned_by_the_callee_where_it_is_written_out() {
        let mut engine = Engine::with_config(crate::host::Config {
            compile_in_line: true,
            ..crate::host::Config::default()
        });
        // Two callees of one bytecode written out in `drive`, whose loop lifts the first's check
        // of a typed array until the array is a plain one.
        engine
            .eval(
                "const view = new Int32Array(100), plain = []; \
                 for (let i = 0; i < 100; i++) { view[i] = i; plain.push(i); } \
                 function typed(a) { let s = 0; for (let i = 0; i < a.length; i++) s = (s + a[i]) | 0; return s; } \
                 function dense(a) { let s = 0; for (let i = 0; i < a.length; i++) s = (s + a[i]) | 0; return s; } \
                 function drive() { let t = 0; \
                   for (const [f, x] of [[typed, view], [dense, plain]]) \
                     for (let r = 0; r < 20000; r++) t = (t + f(x)) | 0; \
                   return t; } \
                 drive();",
            )
            .expect("the source runs");
        let code = |engine: &mut Engine, name: &str| {
            let function = engine.eval(name).expect("the source defines it");
            engine
                .code_of_function(function)
                .expect("a compiled function")
        };
        // Whether `code`'s losses hold a lifted check's at a site `which` admits.
        let lifted = |engine: &Engine, code: CodeId, which: &dyn Fn(Site) -> bool| {
            engine.jit.failed.get(&code.raw()).is_some_and(|held| {
                held.iter().any(|(&site, lost)| {
                    site != BODY && which(site) && lost.bits & Failed::HOISTED.0 != 0
                })
            })
        };
        let (typed, dense, drive) = (
            code(&mut engine, "typed"),
            code(&mut engine, "dense"),
            code(&mut engine, "drive"),
        );
        let callee = |callee: CodeId| {
            move |site: Site| {
                site.instruction_at().is_none()
                    && !site.is_local()
                    && (0..64).any(|at| site == Site::written_out(callee.raw(), at))
            }
        };
        assert!(
            lifted(&engine, drive, &callee(typed)),
            "the body learns it of the callee whose check it was"
        );
        assert!(
            !lifted(&engine, drive, &|site| site.instruction_at().is_some()),
            "and nothing of its own instruction of that number"
        );
        assert!(
            !lifted(&engine, drive, &callee(dense)),
            "nor of the other callee"
        );
        assert!(
            !lifted(&engine, typed, &|_| true),
            "the callee's own body keeps lifting"
        );
    }
}

/// Whether heat and lost bets are carried into other realms, as a host's flags said.
///
/// `--no-jit-carry-heat`, `--no-jit-carry`, [`Config::with_js_flags`].
///
/// [`Config::with_js_flags`]: crate::host::Config::with_js_flags
static CARRY_HEAT_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
static CARRY_OFF: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Turns carrying heat (`heat`) or lost bets across realms off or on.
pub(crate) fn set_carrying(heat: bool, on: bool) {
    let held = if heat { &CARRY_HEAT_OFF } else { &CARRY_OFF };
    held.store(!on, std::sync::atomic::Ordering::Relaxed);
}

/// `ROCKJUMPER_JIT_CARRY_HEAT=0` or `--no-jit-carry-heat`, a body starting cold.
///
/// Whatever its function did in other realms.
fn carrying_heat() -> bool {
    static HELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        crate::switches::env("ROCKJUMPER_JIT_CARRY_HEAT").is_none_or(|held| held != "0")
    }) && !CARRY_HEAT_OFF.load(std::sync::atomic::Ordering::Relaxed)
}

/// `ROCKJUMPER_JIT_CARRY=0` or `--no-jit-carry`, each realm's bodies start with nothing lost.
fn carrying() -> bool {
    static HELD: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HELD
        .get_or_init(|| crate::switches::env("ROCKJUMPER_JIT_CARRY").is_none_or(|held| held != "0"))
        && !CARRY_OFF.load(std::sync::atomic::Ordering::Relaxed)
}
