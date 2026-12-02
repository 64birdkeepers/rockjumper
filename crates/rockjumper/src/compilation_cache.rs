// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The compilation cache.
//!
//! A program with the same text as an earlier one is found by it ([`ProgramSource::canonical`]),
//! and a body it compiled at its first call is reused as a copy (`Code::copied`) in the next realm.
//! Not for a code cache's program, an `eval` body, a body compiled again after a flush, or under a
//! debugger.

use std::rc::Rc;

use rustc_hash::FxHashMap;

use crate::bytecode::{Code, Constant};
use crate::compile::{Lazy, ProgramSource};
use crate::engine::{Engine, Tracer};
use crate::function::CodeId;

/// [`ProgramSource::canonical`] before the cache has looked for the program's text.
pub(crate) const NOT_LOOKED: u32 = u32::MAX;
/// [`ProgramSource::canonical`] for a program the cache does not keep.
pub(crate) const NOT_KEPT: u32 = u32::MAX - 1;

/// The base admission capacity in bytes.
///
/// Late native templates have a separate bounded budget and are excluded here.
const MOST: usize = 128 << 20;

/// How many major collections a body is kept without a realm taking it.
///
/// A page loaded again takes its bodies within a few.
const AGE: u32 = 16;

/// A text as the cache finds it, its hash and its length.
type TextKey = (u64, usize);

/// A text's first program, kept with its text's key.
struct Kept {
    program: Rc<ProgramSource>,
    key: TextKey,
}

/// See the module.
#[derive(Default)]
pub(crate) struct CompilationCache {
    /// The programs whose text is kept, by its hash and length, indices into `programs`.
    texts: FxHashMap<TextKey, Vec<u32>>,
    /// How many loads each kept program has had, by its index.
    ///
    /// Bodies are kept from a text's second load. The program itself is kept from its first,
    /// carrying feedback (`jit::feedback`).
    loads: Vec<u32>,
    /// Each text's first program, which the kept bodies were compiled from, with its text's key.
    ///
    /// `None` once gone. An index is never handed out again.
    programs: Vec<Option<Kept>>,
    /// The loads of texts whose program went ([`CompilationCache::let_go_of_texts`]), by key.
    ///
    /// The next program with the text counts on from them.
    gone: FxHashMap<TextKey, u32>,
    /// The bodies compiled at their first call, by their program and where their text lies.
    bodies: FxHashMap<(u32, u32, u32), Template>,
    /// The built-ins' twins as the engine's first realm to ask compiled them (`builtins::twins`),
    /// which each realm after it copies.
    twins: Option<Template>,
    /// The bodies kept since the last collection, what a minor collection marks of the cache.
    fresh: Vec<(u32, u32, u32)>,
    /// The bodies the last minor collection marked, `fresh` as it was.
    ///
    /// The only ones whose feedback may name a function it freed
    /// ([`CompilationCache::forget_young_callees`]).
    traced_young: Vec<(u32, u32, u32)>,
    /// How many major collections the cache has seen, the clock its bodies age by ([`AGE`]).
    age: u32,
    /// Historical base insertion charge. Not a current retained-memory measurement.
    held: usize,
    /// How many bodies were copied, for the report.
    pub(crate) copied: u64,
}

/// A body as the compiler made it, with the functions it made.
///
/// What the eval cache hands out copies of too ([`EvalCached::template`]).
///
/// [`EvalCached::template`]: crate::eval::EvalCached::template
#[derive(Clone)]
pub(crate) struct Template {
    code: Rc<Code>,
    /// The cache's age ([`CompilationCache::age`]) when a realm last took it, or it was kept.
    used: std::cell::Cell<u32>,
    /// Whether the compiler would take it, as it was when it was made.
    tierable: bool,
    /// The functions it made, by their constant's index in its pool.
    children: Rc<[(u32, Template)]>,
}

impl Template {
    /// The program its body came from, its stub's, or one kept for flushing.
    fn program(&self) -> Option<&Rc<ProgramSource>> {
        let lazy = self
            .code
            .lazy
            .as_deref()
            .or_else(|| self.code.relazy().map(|relazy| &*relazy.from))?;
        Some(&lazy.program)
    }

    /// `minor`, the collection's epoch where it is a minor one ([`Code::forget_young_callees`]).
    pub(crate) fn forget_callees(&self, alive: &mut impl FnMut(u32) -> bool, minor: Option<u8>) {
        match minor {
            Some(epoch) => self.code.forget_young_callees(&mut *alive, |_| None, epoch),
            None => self.code.forget_callees(&mut *alive, |_| None),
        }
        for (_, child) in self.children.iter() {
            child.forget_callees(alive, minor);
        }
    }

    pub(crate) fn account(&self, ledger: &mut crate::bytecode::MemoryLedger) {
        ledger.include(&self.code, true);
        for (_, child) in self.children.iter() {
            child.account(ledger);
        }
    }

    /// What it and what it made add to the host's budget ([`Code::budget_bytes`]).
    ///
    /// For a body only the template holds, since marking counted one a realm holds.
    pub(crate) fn budget_bytes(&self) -> usize {
        let own = if Rc::strong_count(&self.code) == 1 {
            self.code.budget_bytes()
        } else {
            0
        };
        own + self
            .children
            .iter()
            .map(|(_, child)| child.budget_bytes())
            .sum::<usize>()
    }

    /// The body at `id` and what it made, as they are now.
    pub(crate) fn of(engine: &Engine, id: CodeId) -> Self {
        let code = Rc::clone(engine.codes.get(id));
        let children = code
            .constants
            .iter()
            .enumerate()
            .filter_map(|(at, constant)| match constant {
                Constant::Function(inner) => Some((at as u32, Self::of(engine, *inner))),
                _ => None,
            })
            .collect();
        let tierable = code.tierable.get();
        Self {
            code,
            used: std::cell::Cell::new(0),
            tierable,
            children,
        }
    }

    /// Roughly what it holds.
    fn memory(&self) -> usize {
        self.code.memory()
            + self
                .children
                .iter()
                .map(|(_, child)| child.memory())
                .sum::<usize>()
    }

    /// Marks what it names.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        let code = &*self.code;
        tracer.string(code.name);
        tracer.string(code.inferred);
        tracer.string(code.source);
        for constant in &code.constants {
            match constant {
                Constant::String(id) => tracer.string(*id),
                Constant::BigInt(id) => tracer.value(crate::value::Value::bigint(id.raw())),
                Constant::Array(array) => {
                    for &value in &array.values {
                        tracer.value(value);
                    }
                }
                Constant::Object { keys } => {
                    for &key in keys {
                        tracer.string(key);
                    }
                }
                Constant::RegExp { pattern, flags, .. } => {
                    tracer.string(*pattern);
                    tracer.string(*flags);
                }
                Constant::TemplateStrings(parts) => {
                    for &id in parts.cooked.iter().chain(&parts.raw) {
                        tracer.string(id);
                    }
                }
                Constant::Function(_) | Constant::Number(_) | Constant::Symbol(_) => {}
            }
        }
        if let Some(lazy) = &code.lazy {
            tracer.string(lazy.program.source);
        }
        // And its scopes' names, since the parser's atoms are weak (`Engine::atom_strings`) and a
        // body kept here with no realm is reached by nothing else.
        for shape in &code.scope_names {
            crate::engine::trace_scope_names(&shape.info, tracer);
        }
        for (_, child) in self.children.iter() {
            child.trace(tracer);
        }
    }
}

impl CompilationCache {
    /// Forgets the callees feedback names that died, as donors may outlive their records.
    ///
    /// A minor collection asks only the bodies that noted a callee since the last one.
    pub(crate) fn forget_callees(&self, mut alive: impl FnMut(u32) -> bool, minor: Option<u8>) {
        for template in self.bodies.values() {
            template.forget_callees(&mut alive, minor);
        }
    }

    /// The same for a minor collection, only the bodies it marked.
    ///
    /// A code that notes a young callee since is named to it as it notes (`Engine::callees_noted`).
    pub(crate) fn forget_young_callees(&self, mut alive: impl FnMut(u32) -> bool, epoch: u8) {
        for key in &self.traced_young {
            if let Some(template) = self.bodies.get(key) {
                template.forget_callees(&mut alive, Some(epoch));
            }
        }
    }

    pub(crate) fn account(&self, ledger: &mut crate::bytecode::MemoryLedger) {
        for template in self.bodies.values().chain(&self.twins) {
            template.account(ledger);
        }
    }

    /// What the kept bodies add to the host's budget ([`Template::budget_bytes`]).
    pub(crate) fn budget_bytes(&self) -> usize {
        self.bodies
            .values()
            .chain(&self.twins)
            .map(Template::budget_bytes)
            .sum()
    }

    /// Marks what the kept programs and bodies name.
    ///
    /// Texts always, bodies all at a major and the newly kept at a minor. `aging` counts toward
    /// [`AGE`], and `ROCKJUMPER_GC_VERIFY_HEAP` finds a text a minor collection left unmarked.
    pub(crate) fn trace(&mut self, tracer: &mut Tracer, aging: bool) {
        if tracer.is_minor() {
            for key in &self.fresh {
                if let Some(template) = self.bodies.get(key) {
                    template.trace(tracer);
                }
            }
        } else {
            // A body no realm has taken for [`AGE`] majors goes before the collection marks it.
            if aging {
                self.age = self.age.wrapping_add(1);
            }
            let (age, mut freed) = (self.age, 0);
            self.bodies.retain(|_, template| {
                let kept = age.wrapping_sub(template.used.get()) <= AGE;
                if !kept {
                    freed += template.memory();
                }
                kept
            });
            self.held = self.held.saturating_sub(freed);
            self.let_go_of_texts();
            for template in self.bodies.values() {
                template.trace(tracer);
            }
        }
        for kept in self.programs.iter().flatten() {
            tracer.string(kept.program.source);
        }
        // At every collection, the realm that compiled them may be gone and nothing else names
        // what they name.
        if let Some(twins) = &self.twins {
            twins.trace(tracer);
        }
        self.traced_young.clear();
        if tracer.is_minor() {
            self.traced_young.extend(&self.fresh);
        }
        self.fresh.clear();
    }

    /// Lets go of the programs only the cache holds, with their texts.
    ///
    /// And their unrun functions' records ([`ProgramSource::skips`]), keeping each text's load
    /// count (`gone`). A text with kept bodies keeps the program those bodies hold.
    fn let_go_of_texts(&mut self) {
        let mut holders: Vec<Option<&Rc<ProgramSource>>> = vec![None; self.programs.len()];
        for (&(program, ..), template) in &self.bodies {
            let held = &mut holders[program as usize];
            if held.is_none() {
                *held = template.program();
            }
        }
        for (at, slot) in self.programs.iter_mut().enumerate() {
            if slot
                .as_ref()
                .is_none_or(|kept| Rc::strong_count(&kept.program) != 1)
            {
                continue;
            }
            if let Some(holder) = holders[at] {
                if let Some(kept) = slot {
                    kept.program = Rc::clone(holder);
                }
                continue;
            }
            let Some(Kept { key, .. }) = slot.take() else {
                continue;
            };
            let loads = self.loads.get(at).copied().unwrap_or(0);
            let seen = self.gone.entry(key).or_default();
            *seen = (*seen).max(loads);
            if let Some(found) = self.texts.get_mut(&key) {
                found.retain(|&index| index as usize != at);
                if found.is_empty() {
                    self.texts.remove(&key);
                }
            }
        }
    }

    /// Lets go of every kept body.
    ///
    /// A realm loading one of the texts again compiles again. The programs follow at the next
    /// major.
    pub(crate) fn clear(&mut self) {
        self.twins = None;
        self.bodies.clear();
        self.fresh.clear();
        self.traced_young.clear();
        self.held = 0;
    }

    /// The bytes of the kept bodies and the base admission charge.
    ///
    /// Retained native capacity is counted separately.
    pub(crate) fn size(&self) -> (usize, usize) {
        (self.bodies.len(), self.held)
    }
}

/// The program whose text `program` has, found once and remembered on it.
///
/// `None` for one the cache does not keep, and for the text's first program, which becomes the
/// text's.
fn canonical(engine: &mut Engine, program: &Rc<ProgramSource>) -> Option<u32> {
    match program.canonical.get() {
        NOT_KEPT => return None,
        NOT_LOOKED => {}
        found => return Some(found),
    }
    if program.eval_body_program || program.checks.is_some() {
        program.canonical.set(NOT_KEPT);
        return None;
    }
    let text = program.whole_text(engine);
    let key = (hash(&text), text.len());
    let candidates = engine
        .compilation_cache
        .texts
        .get(&key)
        .cloned()
        .unwrap_or_default();
    let text = text.into_owned();
    let found = candidates.into_iter().find(|&at| {
        let Some(other) = engine.compilation_cache.programs[at as usize]
            .as_ref()
            .map(|kept| Rc::clone(&kept.program))
        else {
            return false;
        };
        other.module == program.module && *other.whole_text(engine) == *text
    });
    let cache = &mut engine.compilation_cache;
    let at = if let Some(at) = found {
        at
    } else {
        let at = cache.programs.len() as u32;
        cache.programs.push(Some(Kept {
            program: Rc::clone(program),
            key,
        }));
        cache.texts.entry(key).or_default().push(at);
        // A text whose program went counts on from the loads it had.
        cache.loads.resize(at as usize + 1, 0);
        cache.loads[at as usize] = cache.gone.remove(&key).unwrap_or(0);
        at
    };
    program.canonical.set(at);
    cache.loads[at as usize] += 1;
    Some(at)
}

/// A hash of a text, a word at a time.
pub(crate) fn hash(text: &[u8]) -> u64 {
    use std::hash::Hasher as _;
    let mut hasher = rustc_hash::FxHasher::default();
    let (words, rest) = text.as_chunks::<8>();
    for word in words {
        hasher.write_u64(u64::from_le_bytes(*word));
    }
    hasher.write(rest);
    hasher.finish()
}

/// A copy of another realm's body from the same text, for a stub's `lazy` record.
///
/// Its functions copied under this realm's ids, or `None` where no realm has one.
pub(crate) fn take(engine: &mut Engine, lazy: &Lazy) -> Option<Code> {
    let program = canonical(engine, &lazy.program)?;
    let key = (program, lazy.again.span.start, lazy.again.span.end);
    let cache = &engine.compilation_cache;
    let template = cache.bodies.get(&key)?;
    template.used.set(cache.age);
    let template = template.clone();
    let children = copy_children(engine, &template);
    engine.compilation_cache.copied += 1;
    Some(
        template
            .code
            .copied(lazy.program.source, &children, template.tierable),
    )
}

/// The built-ins' twins for this realm, a copy of what the engine's first realm compiled.
///
/// `None` until one has ([`keep_twins`]), and with the cache switched off
/// ([`Config::compilation_cache`]).
///
/// [`Config::compilation_cache`]: crate::host::Config::compilation_cache
pub(crate) fn twins(engine: &mut Engine) -> Option<CodeId> {
    if !engine.config.compilation_cache {
        return None;
    }
    let template = engine.compilation_cache.twins.clone()?;
    let source = template.code.source;
    engine.compilation_cache.copied += 1;
    Some(copy(engine, &template, source))
}

/// Keeps the twins' program just compiled at `id` for the realms after this one.
pub(crate) fn keep_twins(engine: &mut Engine, id: CodeId) {
    if engine.config.compilation_cache {
        engine.compilation_cache.twins = Some(Template::of(engine, id));
    }
}

/// A copy of a kept program and every function it makes, under new ids.
///
/// `source` is its text's string, as the compiler wrote it, with no feedback or heat.
pub(crate) fn copy(
    engine: &mut Engine,
    template: &Template,
    source: crate::heap::string::StringId,
) -> CodeId {
    let children = copy_children(engine, template);
    let copy = template.code.copied(source, &children, template.tierable);
    engine.alloc_code(copy)
}

/// The functions a kept body made, copied under this realm's ids, by their constant's index.
fn copy_children(engine: &mut Engine, template: &Template) -> Vec<(u32, CodeId)> {
    template
        .children
        .iter()
        .map(|(at, child)| {
            let grandchildren = copy_children(engine, child);
            let copy = child
                .code
                .copied(child.code.source, &grandchildren, child.tierable);
            (*at, engine.alloc_code(copy))
        })
        .collect()
}

/// Keeps the body just compiled at `id` from a stub's `lazy` record, with its functions.
///
/// For the next realm that loads the same text.
pub(crate) fn keep(engine: &mut Engine, lazy: &Lazy, id: CodeId) {
    if engine.compilation_cache.held >= MOST {
        return;
    }
    let Some(program) = canonical(engine, &lazy.program) else {
        return;
    };
    // A text's first load keeps nothing, see `CompilationCache::loads`.
    if engine
        .compilation_cache
        .loads
        .get(program as usize)
        .is_none_or(|&loads| loads < 2)
    {
        return;
    }
    let key = (program, lazy.again.span.start, lazy.again.span.end);
    if engine.compilation_cache.bodies.contains_key(&key) {
        return;
    }
    let template = Template::of(engine, id);
    let cache = &mut engine.compilation_cache;
    template.used.set(cache.age);
    cache.held += template.memory();
    cache.bodies.insert(key, template);
    cache.fresh.push(key);
}

/// How many programs of the `Function` constructors are kept ([`DynamicFunctions`]).
const DYNAMIC_MOST: usize = 32;

/// What a `Function` constructor's text is found by, beside the text itself.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) struct DynamicKey {
    /// The realm whose constructor made it.
    pub(crate) realm: u32,
    /// The active script's origin, which the function answers `GetActiveScriptOrModule` with.
    pub(crate) origin: crate::source::Origin,
    /// Where the parameter list ends in the text.
    pub(crate) params_end: u32,
    /// The text's hash ([`hash`]).
    pub(crate) hash: u64,
}

/// One kept program and the text it was compiled from.
struct Dynamic {
    key: DynamicKey,
    text: Rc<[u8]>,
    code: CodeId,
    used: u64,
}

/// The programs `new Function(...)` compiled, run again for the same text.
///
/// So the same text built again shares one body and its feedback. Held through minor
/// collections but not a major, the least recently used giving way past [`DYNAMIC_MOST`].
#[derive(Default)]
pub(crate) struct DynamicFunctions {
    kept: Vec<Dynamic>,
    clock: u64,
}

impl DynamicFunctions {
    /// The program kept for `text` under `key`.
    pub(crate) fn find(&mut self, key: &DynamicKey, text: &[u8]) -> Option<CodeId> {
        self.clock += 1;
        let clock = self.clock;
        let kept = self
            .kept
            .iter_mut()
            .find(|kept| kept.key == *key && *kept.text == *text)?;
        kept.used = clock;
        Some(kept.code)
    }

    /// Keeps the program `code` just compiled from `text`.
    ///
    /// Of any length, since the text is the one the program holds as its source, and a program
    /// nothing else holds goes at the next major. A long text made again is then one program and
    /// one source, not a copy each time.
    pub(crate) fn keep(&mut self, key: DynamicKey, text: Rc<[u8]>, code: CodeId) {
        let kept = Dynamic {
            key,
            text,
            code,
            used: self.clock,
        };
        if self.kept.len() < DYNAMIC_MOST {
            self.kept.push(kept);
        } else if let Some(oldest) = self.kept.iter_mut().min_by_key(|kept| kept.used) {
            *oldest = kept;
        }
    }

    /// Marks every kept program, at a minor collection.
    pub(crate) fn trace(&self, tracer: &mut Tracer) {
        for kept in &self.kept {
            tracer.code(kept.code);
        }
    }

    /// Lets go of the programs a collection freed, before their ids are handed out again.
    pub(crate) fn forget_freed(&mut self, alive: impl Fn(CodeId) -> bool) {
        self.kept.retain(|kept| alive(kept.code));
    }

    /// Lets go of what a realm that died kept.
    pub(crate) fn forget_realm(&mut self, realm: u32) {
        self.kept.retain(|kept| kept.key.realm != realm);
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_text_whose_backtick_is_no_tagged_template_is_kept_and_a_tagged_one_is_not() {
        let mut engine = crate::Engine::new();
        let source = r#"
            var quoted = new Function("return '( [ + * / - , . `'.length");
            var tagged = new Function("return () => (s => s)`x`");
            var inner = new Function("return function () { return (s => s)`y`; }");
            var untagged = new Function("s", "return `<${s}>`");
            quoted() + typeof tagged() + typeof inner() + untagged(1)
        "#;
        assert_eq!(
            engine.eval_to_string(source).unwrap(),
            "'17functionfunction<1>'"
        );
        assert_eq!(engine.dynamic_functions.kept.len(), 2);
    }

    #[test]
    fn a_long_text_made_again_is_one_program() {
        // Past 64 KB as well, so each `Function` of the text shares one program and one source.
        let mut engine = crate::Engine::new();
        let source = "const body = 'return ' + '1 + '.repeat(50000) + '1;';
            const made = [];
            for (let i = 0; i < 3; i++) made.push(new Function(body));
            made[0]() + made[2]()";
        assert_eq!(engine.eval_to_string(source).unwrap(), "100002");
        assert_eq!(engine.dynamic_functions.kept.len(), 1);
    }

    #[test]
    fn a_text_only_the_cache_holds_goes_and_its_loads_count_on() {
        const SOURCE: &str =
            "function f() { return [1, 2].map(function (x) { return x * 2; }).join(); } f()";
        let mut engine = crate::Engine::new();
        let load = |engine: &mut crate::Engine| {
            let realm = engine.create_realm_handle();
            let answer = engine.in_realm(realm.index(), |engine| {
                engine.eval_to_string(SOURCE).unwrap()
            });
            assert_eq!(answer, "'2,4'");
            let index = realm.index();
            drop(realm);
            engine.run_microtasks();
            // The realm goes at the first, its bodies are let go of after it, and the program
            // the cache alone holds then at the next.
            for _ in 0..3 {
                engine.collect_major();
            }
            assert!(!engine.realm_is_alive(index));
        };
        let live =
            |engine: &crate::Engine| engine.compilation_cache.programs.iter().flatten().count();
        load(&mut engine);
        assert_eq!(live(&engine), 0, "the first realm's program went with it");
        assert_eq!(
            engine
                .compilation_cache
                .gone
                .values()
                .copied()
                .collect::<Vec<_>>(),
            [1]
        );
        load(&mut engine);
        assert_eq!(live(&engine), 1, "its kept bodies hold the second program");
        assert!(engine.compilation_cache.gone.is_empty());
        load(&mut engine);
        assert!(
            engine.compilation_cache.copied > 0,
            "the third realm copied what the second kept"
        );
        // All the garbage there is. The loads count on.
        assert!(!engine.compilation_cache.bodies.is_empty());
        engine.collect_all_available_garbage();
        assert!(engine.compilation_cache.bodies.is_empty());
        assert_eq!(
            live(&engine),
            0,
            "the program the bodies held went with them"
        );
        assert_eq!(
            engine
                .compilation_cache
                .gone
                .values()
                .copied()
                .collect::<Vec<_>>(),
            [3]
        );
        load(&mut engine);
        assert_eq!(
            live(&engine),
            1,
            "a fourth load is kept again, as the second was"
        );
    }

    /// `[1, 2, 3]` mapped by this realm's twin of `map`, joined.
    fn mapped_by_the_twin(engine: &mut crate::Engine) -> String {
        let double = engine.eval("(function (x) { return x * 2; })").unwrap();
        let guard = engine.root(double);
        engine.make_twins();
        let map = engine.eval("Array.prototype.map").unwrap();
        let twin = engine
            .twin_for(crate::heap::object::ObjectId::from_raw(map.as_handle()), 1)
            .expect("`map` has a twin");
        let list = engine.eval("[1, 2, 3]").unwrap();
        engine.root(list);
        let made = engine
            .call(crate::Value::object(twin.raw()), list, &[double])
            .unwrap();
        engine.root(made);
        let join = engine.eval("Array.prototype.join").unwrap();
        let joined = engine.call(join, made, &[]).unwrap();
        engine.unroot(guard);
        engine.to_rust_string(joined).unwrap()
    }

    /// Whether a call site of a kept body or of what it made names a callee.
    fn names_a_callee(template: &super::Template) -> bool {
        template
            .code
            .calls
            .iter()
            .any(|site| site.get().function < crate::bytecode::Code::CALL_MANY)
            || template
                .children
                .iter()
                .any(|(_, child)| names_a_callee(child))
    }

    #[test]
    fn a_realm_after_the_first_copies_the_twins() {
        let mut engine = crate::Engine::new();
        let first = engine.create_realm_handle();
        assert!(engine.compilation_cache.twins.is_none());
        let copied = engine.compilation_cache.copied;
        assert_eq!(engine.in_realm(first.index(), mapped_by_the_twin), "2,4,6");
        assert!(
            engine.compilation_cache.twins.is_some(),
            "not kept by the realm that compiled them"
        );
        assert_eq!(
            engine.compilation_cache.copied, copied,
            "the first has none to copy"
        );
        // What ran is the kept program itself, so its sites name the callees of that realm.
        assert!(
            engine
                .compilation_cache
                .twins
                .as_ref()
                .is_some_and(names_a_callee),
            "the twin of `map` noted no callee"
        );
        // The realm that compiled them goes, and collections with it. What the kept program names
        // is held by the cache alone from here, its text among it.
        let text = engine
            .compilation_cache
            .twins
            .as_ref()
            .map(|twins| twins.code.source)
            .expect("kept");
        drop(first);
        engine.run_microtasks();
        for _ in 0..3 {
            engine.collect_major();
        }
        assert!(engine.strings.is_live(text), "the kept program's text went");
        // The realm's record of the program went with its callees named no longer, so the cache has
        // none to forget for it.
        assert!(
            !engine
                .compilation_cache
                .twins
                .as_ref()
                .is_some_and(names_a_callee),
            "a site names a callee of a realm that is gone"
        );
        // And booked, as the kept bodies are, here the only ones.
        assert!(engine.compilation_cache.bodies.is_empty());
        assert!(
            engine.compilation_cache.budget_bytes() > 0,
            "outside the budget"
        );
        let mut ledger = crate::bytecode::MemoryLedger::default();
        engine.compilation_cache.account(&mut ledger);
        assert!(ledger.total() > 0, "outside the report");
        // Strings into what the collections freed, which a kept program left unmarked would name.
        engine
            .eval("var filler = []; for (var i = 0; i < 20000; i++) filler.push('s' + i); 0")
            .unwrap();
        let second = engine.create_realm_handle();
        let copied = engine.compilation_cache.copied;
        assert_eq!(engine.in_realm(second.index(), mapped_by_the_twin), "2,4,6");
        assert_eq!(
            engine.compilation_cache.copied,
            copied + 1,
            "compiled again"
        );
        // A host that lets the kept bodies go lets these go, and the next realm compiles.
        engine.compilation_cache.clear();
        let third = engine.create_realm_handle();
        assert_eq!(engine.in_realm(third.index(), mapped_by_the_twin), "2,4,6");
        assert_eq!(
            engine.compilation_cache.copied,
            copied + 1,
            "copied what was let go"
        );
        assert!(engine.compilation_cache.twins.is_some());
        // With the cache switched off a realm copies nothing kept, and keeps nothing.
        engine.config.compilation_cache = false;
        let fourth = engine.create_realm_handle();
        assert_eq!(engine.in_realm(fourth.index(), mapped_by_the_twin), "2,4,6");
        assert_eq!(
            engine.compilation_cache.copied,
            copied + 1,
            "copied with the cache off"
        );
        engine.compilation_cache.clear();
        let fifth = engine.create_realm_handle();
        assert_eq!(engine.in_realm(fifth.index(), mapped_by_the_twin), "2,4,6");
        assert!(
            engine.compilation_cache.twins.is_none(),
            "kept with the cache off"
        );
    }

    #[test]
    fn a_text_two_realms_read_is_held_once() {
        const SOURCE: &str =
            "function f() { return [1, 2].map(function (x) { return x * 2; }).join(); } f()";
        let mut engine = crate::Engine::new();
        let first = engine.create_realm_handle();
        let second = engine.create_realm_handle();
        for realm in [&first, &second] {
            engine.in_realm(realm.index(), |engine| {
                engine.eval_to_string(SOURCE).unwrap()
            });
        }
        drop(first);
        engine.run_microtasks();
        for _ in 0..3 {
            engine.collect_major();
        }
        let programs: Vec<_> = engine.compilation_cache.programs.iter().flatten().collect();
        assert_eq!(programs.len(), 1);
        assert!(
            std::rc::Rc::strong_count(&programs[0].program) > 1,
            "the text's program is the second realm's"
        );
        assert_eq!(
            engine.in_realm(second.index(), |engine| engine
                .eval_to_string("f()")
                .unwrap()),
            "'2,4'"
        );
    }
}
