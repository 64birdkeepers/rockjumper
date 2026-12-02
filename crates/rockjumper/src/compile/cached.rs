// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Unrun functions written and read back, so a code cache needs no parse (`crate::host::cache`).
//!
//! A cache holds, for every function not yet run, where its text is and the snapshot of the code
//! around it ([`Lazy`]), and the parser's records for skipping functions ([`Skips`]), with names
//! written as text. Nothing read back is trusted, every index is checked and every body verified
//! before it runs ([`CacheChecks`]).

use std::rc::Rc;

use rustc_hash::FxHashMap;

use rockjumper_syntax::ast::{FuncFlags, Skip, Skips};
use rockjumper_syntax::{Again, Atom, Interner, Span, TextRef};

use super::func::{Lazy, Snapshot};
use super::{BindingInfo, CompScope, ProgramSource};
use crate::bytecode::verify::Enclosing;

/// The grammar parameters a parse sets, as bits, one past them no parse's.
const CTX_BITS: u32 = 19;

/// The most scopes, nested `switch`es or functions a snapshot may say are open.
///
/// What the verifier checks a chain against at most.
const DEEPEST: u32 = 1 << 12;

/// What a program read from a code cache keeps to check its compiles.
///
/// Every body compiled from a stub is checked before it runs, against its function's scope chain.
#[derive(Debug)]
pub(crate) struct CacheChecks {
    /// The source's length in bytes, which the verifier checks spans by.
    pub(crate) source_bytes: u32,
    /// The chain each function of the program will meet, by where its text is.
    ///
    /// As the cache's check found it, and each body's check finds it for the functions it makes.
    pub(crate) chains: std::cell::RefCell<FxHashMap<(u32, u32), Enclosing>>,
}

impl CacheChecks {
    /// Files the chain a function will meet.
    ///
    /// Where made in two places, the one both chains bound from below.
    pub(crate) fn file(&self, span: Span, chain: Enclosing) {
        match self.chains.borrow_mut().entry((span.start, span.end)) {
            std::collections::hash_map::Entry::Vacant(slot) => {
                slot.insert(chain);
            }
            std::collections::hash_map::Entry::Occupied(mut held) => {
                if *held.get() != chain {
                    let met = held.get().meet(&chain);
                    held.insert(met);
                }
            }
        }
    }

    /// The chain a function will meet, where the check of its program reached it.
    pub(crate) fn chain(&self, span: Span) -> Option<Enclosing> {
        self.chains.borrow().get(&(span.start, span.end)).cloned()
    }
}

/// A name, as its code units.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) enum CachedName {
    Latin1(Vec<u8>),
    Utf16(Vec<u16>),
}

/// Where a function's text is and how to read it again ([`Again`]).
///
/// Its name by its index among the program's names.
#[derive(Clone, Copy, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) struct CachedAgain {
    span: (u32, u32),
    params_start: u32,
    name: u32,
    name_span: (u32, u32),
    flags: u16,
    ctx: u32,
    skip: u32,
}

/// One record of the program's [`Skips`].
#[derive(Clone, Copy, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) struct CachedSkip {
    span: (u32, u32),
    params_start: u32,
    name: u32,
    name_span: (u32, u32),
    flags: u16,
    ctx: u32,
    arity: u32,
    param_count: u32,
    free: (u32, u32),
    inside: u32,
}

/// One binding a snapshot keeps, its name by its index.
#[derive(Clone, Copy, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) struct CachedBinding {
    name: u32,
    slot: u32,
    /// A binding's flags, a bit each.
    ///
    /// `captured`, `constant`, `dead_zone`, `initialized`, `soft`, `lexical`, `import`, `fixed`,
    /// `settled` and `private_method`, `fixed` and `settled` believed only of a cache its host
    /// vouches for.
    bits: u16,
}

/// One scope open around a function where its closure is written.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) struct CachedScope {
    bindings: Vec<CachedBinding>,
    runtime: bool,
    runtime_size: u32,
    variable_environment: bool,
    opened_at: Option<u32>,
    eval_here: bool,
}

/// What compiling a function at its first call needs of the code around it ([`Snapshot`]).
///
/// Its scopes by index among the program's lists, shared lists written once.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) struct CachedSnapshot {
    scopes: u32,
    with_scopes: Vec<u32>,
    /// The snapshot's ten facts, a bit each.
    facts: u16,
    class_span: Option<(u32, u32)>,
    switch_depth: u32,
    depth: u32,
}

/// What compiling one function at its first call needs.
#[derive(Clone, Debug, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) struct CachedLazy {
    again: CachedAgain,
    snapshot: CachedSnapshot,
}

/// What a program's unrun functions share, names, parser records and scope lists.
#[derive(Clone, Debug, Default, wincode::SchemaRead, wincode::SchemaWrite)]
pub(crate) struct CachedProgram {
    names: Vec<CachedName>,
    skips: Vec<CachedSkip>,
    skip_names: Vec<u32>,
    scope_lists: Vec<Vec<CachedScope>>,
    eval_body_program: bool,
    module: bool,
    /// Every name the program writes, by its index, believed only of a cache its host vouches
    /// for. What it does not write a function compiled at its first call may fix.
    assigned: Vec<u32>,
}

#[cfg(test)]
impl CachedProgram {
    /// For a test, a snapshot's first captured binding moved to `slot`.
    ///
    /// Of a scope said to be `size` slots, which the reader refuses past it and takes inside.
    pub(crate) fn forge_captured(&mut self, slot: u32, size: u32) -> bool {
        for scope in self.scope_lists.iter_mut().flatten() {
            if let Some(binding) = scope
                .bindings
                .iter_mut()
                .find(|binding| binding.bits & 1 != 0)
            {
                binding.slot = slot;
                scope.runtime_size = size;
                return true;
            }
        }
        false
    }
}

/// Writes one program's functions down, the names and scope lists each once.
#[derive(Default)]
pub(crate) struct LazyWriter {
    /// The program every function written is of, one cache is one program's.
    program: Option<Rc<ProgramSource>>,
    names: FxHashMap<Atom, u32>,
    lists: FxHashMap<*const CompScope, u32>,
    out: CachedProgram,
}

impl LazyWriter {
    /// A name's index, written the first time it is met.
    fn name(&mut self, interner: &Interner, atom: Atom) -> u32 {
        if let Some(&at) = self.names.get(&atom) {
            return at;
        }
        let at = self.out.names.len() as u32;
        self.out.names.push(match interner.resolve(atom) {
            TextRef::Latin1(bytes) => CachedName::Latin1(bytes.to_vec()),
            TextRef::Utf16(units) => CachedName::Utf16(units.to_vec()),
        });
        self.names.insert(atom, at);
        at
    }

    /// Where a function's text is.
    pub(crate) fn again(&mut self, interner: &Interner, again: &Again) -> CachedAgain {
        CachedAgain {
            span: (again.span.start, again.span.end),
            params_start: again.params_start,
            name: self.name(interner, again.name),
            name_span: (again.name_span.start, again.name_span.end),
            flags: again.flags.bits(),
            ctx: again.ctx,
            skip: again.skip,
        }
    }

    /// What compiling a function at its first call needs.
    ///
    /// `None` for a function of another program than those before it.
    pub(crate) fn lazy(&mut self, interner: &Interner, lazy: &Lazy) -> Option<CachedLazy> {
        match &self.program {
            Some(program) if !Rc::ptr_eq(program, &lazy.program) => return None,
            Some(_) => {}
            None => self.program = Some(Rc::clone(&lazy.program)),
        }
        let snapshot = &lazy.snapshot;
        let scopes = self.list(interner, &snapshot.scopes);
        let facts = [
            snapshot.in_function_context,
            snapshot.class_field_context,
            snapshot.home_context,
            snapshot.super_call_context,
            snapshot.class_strict,
            snapshot.derived_pending,
            snapshot.initializer_pending,
            snapshot.anonymous_function,
            snapshot.forbid_arguments,
            snapshot.eval_within,
        ]
        .iter()
        .enumerate()
        .fold(0_u16, |bits, (at, &fact)| bits | (u16::from(fact) << at));
        Some(CachedLazy {
            again: self.again(interner, &lazy.again),
            snapshot: CachedSnapshot {
                scopes,
                with_scopes: snapshot.with_scopes.iter().map(|&at| at as u32).collect(),
                facts,
                class_span: snapshot.class_span.map(|span| (span.start, span.end)),
                switch_depth: snapshot.switch_depth,
                depth: snapshot.depth,
            },
        })
    }

    /// A scope list's index, written the first time it is met, by address.
    ///
    /// Neighbours with nothing different share one.
    fn list(&mut self, interner: &Interner, scopes: &Rc<[CompScope]>) -> u32 {
        let key = scopes.as_ptr();
        if let Some(&at) = self.lists.get(&key) {
            return at;
        }
        let list = scopes
            .iter()
            .map(|scope| {
                // In the order of the names' text, not of the table, the same program writes the
                // same bytes.
                let mut bindings: Vec<(Atom, BindingInfo)> = scope
                    .bindings
                    .iter()
                    .map(|(&name, &info)| (name, info))
                    .collect();
                bindings.sort_by_key(|&(name, _)| name);
                CachedScope {
                    bindings: bindings
                        .into_iter()
                        .map(|(name, info)| CachedBinding {
                            name: self.name(interner, name),
                            slot: info.slot,
                            bits: [
                                info.captured,
                                info.constant,
                                info.dead_zone,
                                info.initialized,
                                info.soft,
                                info.lexical,
                                info.import,
                                info.fixed,
                                info.settled,
                                info.private_method,
                            ]
                            .iter()
                            .enumerate()
                            .fold(0, |bits, (at, &fact)| bits | (u16::from(fact) << at)),
                        })
                        .collect(),
                    runtime: scope.runtime,
                    runtime_size: scope.runtime_size,
                    variable_environment: scope.variable_environment,
                    opened_at: scope.opened_at,
                    eval_here: scope.eval_here,
                }
            })
            .collect();
        let at = self.out.scope_lists.len() as u32;
        self.out.scope_lists.push(list);
        // The list is kept alive by the snapshot that holds it, so its address is not reused
        // while the cache is written.
        self.lists.insert(key, at);
        at
    }

    /// Everything written, with the program's own records where an unrun function was.
    pub(crate) fn finish(mut self, interner: &Interner) -> CachedProgram {
        let Some(program) = self.program.take() else {
            return self.out;
        };
        let skips = &program.skips;
        let records: Vec<CachedSkip> = skips
            .records
            .iter()
            .map(|record| CachedSkip {
                span: (record.span.start, record.span.end),
                params_start: record.params_start,
                name: self.name(interner, record.name),
                name_span: (record.name_span.start, record.name_span.end),
                flags: record.flags.bits(),
                ctx: record.ctx,
                arity: record.arity,
                param_count: record.param_count,
                free: record.free,
                inside: record.inside,
            })
            .collect();
        let names: Vec<u32> = skips
            .names
            .iter()
            .map(|&name| self.name(interner, name))
            .collect();
        let assigned: Vec<u32> = program
            .assigned
            .iter()
            .map(|&name| self.name(interner, name))
            .collect();
        self.out.skips = records;
        self.out.skip_names = names;
        self.out.eval_body_program = program.eval_body_program;
        self.out.module = program.module;
        self.out.assigned = assigned;
        self.out
    }
}

/// Reads one program's functions back, names interned again and scope lists built once.
///
/// With the program they share.
pub(crate) struct LazyReader {
    names: Vec<Atom>,
    lists: Vec<Rc<[CompScope]>>,
    program: Rc<ProgramSource>,
    source_bytes: u32,
    /// Whether the cache's host vouches for it.
    trusted: bool,
}

impl LazyReader {
    /// The program, checked whole, names, parser records and scopes.
    ///
    /// `None` for one no parse or compile of this engine's would have made. `trusted` for a cache
    /// its host vouches for ([`Engine::load_cache_trusted`]), whose program is then as one
    /// compiled from its text. No check of what its functions compile to, the names it writes
    /// known and its fixed bindings fixed.
    ///
    /// [`Engine::load_cache_trusted`]: crate::Engine::load_cache_trusted
    pub(crate) fn new(
        interner: &mut Interner,
        cached: &CachedProgram,
        source: crate::heap::string::StringId,
        bytes: Option<crate::source::SourceBytes>,
        checks: CacheChecks,
        trusted: bool,
    ) -> Option<Self> {
        let source_bytes = checks.source_bytes;
        let names: Vec<Atom> = cached
            .names
            .iter()
            .map(|name| match name {
                CachedName::Latin1(bytes) => interner.intern_ref(TextRef::Latin1(bytes)),
                CachedName::Utf16(units) => interner.intern_ref(TextRef::Utf16(units)),
            })
            .collect();
        let name = |at: u32| names.get(at as usize).copied();
        let span = |(start, end): (u32, u32)| {
            (start <= end && end <= source_bytes).then_some(Span { start, end })
        };
        let count = cached.skips.len();
        let mut records = Vec::with_capacity(count);
        for (at, record) in cached.skips.iter().enumerate() {
            let whole = span(record.span)?;
            let named = span(record.name_span)?;
            let free_end = record.free.0.checked_add(record.free.1)?;
            if !(whole.start..=whole.end).contains(&record.params_start)
                || record.ctx >> CTX_BITS != 0
                || free_end as usize > cached.skip_names.len()
                || at + 1 + record.inside as usize > count
                || record.arity > record.param_count
            {
                return None;
            }
            records.push(Skip {
                span: whole,
                params_start: record.params_start,
                name: name(record.name)?,
                name_span: named,
                flags: FuncFlags::from_known_bits(record.flags)?,
                ctx: record.ctx,
                arity: record.arity,
                param_count: record.param_count,
                free: record.free,
                inside: record.inside,
            });
        }
        let skip_names = cached
            .skip_names
            .iter()
            .map(|&at| name(at))
            .collect::<Option<Vec<_>>>()?;
        let mut lists = Vec::with_capacity(cached.scope_lists.len());
        for list in &cached.scope_lists {
            if list.len() > DEEPEST as usize {
                return None;
            }
            let mut scopes = Vec::with_capacity(list.len());
            for scope in list {
                let mut built = CompScope {
                    bindings: FxHashMap::default(),
                    runtime: scope.runtime,
                    runtime_size: scope.runtime_size,
                    variable_environment: scope.variable_environment,
                    opened_at: scope.opened_at,
                    eval_here: scope.eval_here,
                    catch: false,
                    below: std::cell::Cell::new(None),
                };
                for binding in &scope.bindings {
                    let fact = |at: u8| binding.bits & (1 << at) != 0;
                    if fact(0) && binding.slot >= scope.runtime_size {
                        return None;
                    }
                    let info = BindingInfo {
                        slot: binding.slot,
                        captured: fact(0),
                        constant: fact(1),
                        dead_zone: fact(2),
                        initialized: fact(3),
                        soft: fact(4),
                        lexical: fact(5),
                        import: fact(6),
                        // A forged one would have compiled code call a closure that is not there.
                        fixed: trusted && fact(7),
                        // Or hold a value the binding no longer has.
                        settled: trusted && fact(8),
                        private_method: fact(9),
                    };
                    if built.bindings.insert(name(binding.name)?, info).is_some() {
                        return None;
                    }
                }
                scopes.push(built);
            }
            lists.push(Rc::from(scopes));
        }
        let program = Rc::new(ProgramSource {
            skips: Skips {
                records,
                names: skip_names,
            },
            source,
            bytes,
            eval_body_program: cached.eval_body_program,
            module: cached.module,
            checks: (!trusted).then(|| Box::new(checks)),
            // Believed only of a vouched cache. Any other program fixes nothing
            // (`Compiler::function_code`), since a name left out here would be fixed and written.
            assigned: if trusted {
                let mut assigned = cached
                    .assigned
                    .iter()
                    .map(|&at| name(at))
                    .collect::<Option<Vec<_>>>()?;
                // Sorted as this engine numbers the names, which is how the compiler searches.
                assigned.sort_unstable();
                assigned.dedup();
                assigned.into()
            } else {
                Box::default()
            },
            canonical: std::cell::Cell::new(crate::compilation_cache::NOT_KEPT),
        });
        Some(Self {
            names,
            lists,
            program,
            source_bytes,
            trusted,
        })
    }

    /// Whether the cache's host vouches for it, so what only its own compiler may say is believed.
    pub(crate) fn trusted(&self) -> bool {
        self.trusted
    }

    /// The program the functions read are of, which holds the chains they are checked against.
    pub(crate) fn program(&self) -> &Rc<ProgramSource> {
        &self.program
    }

    /// Where a function's text is, or `None` for a place no parse names.
    pub(crate) fn again(&self, again: &CachedAgain) -> Option<Again> {
        let span = |(start, end): (u32, u32)| {
            (start <= end && end <= self.source_bytes).then_some(Span { start, end })
        };
        let whole = span(again.span)?;
        let named = span(again.name_span)?;
        let skips = self.program.skips.records.len();
        if !(whole.start..=whole.end).contains(&again.params_start)
            || again.ctx >> CTX_BITS != 0
            || (again.skip != u32::MAX && again.skip as usize >= skips)
        {
            return None;
        }
        Some(Again {
            span: whole,
            params_start: again.params_start,
            name: *self.names.get(again.name as usize)?,
            name_span: named,
            flags: FuncFlags::from_known_bits(again.flags)?,
            ctx: again.ctx,
            skip: again.skip,
        })
    }

    /// What compiling one function at its first call needs.
    ///
    /// `None` for a snapshot no compile of this engine's would have taken.
    pub(crate) fn lazy(&self, lazy: &CachedLazy) -> Option<Rc<Lazy>> {
        let again = self.again(&lazy.again)?;
        let cached = &lazy.snapshot;
        let scopes = Rc::clone(self.lists.get(cached.scopes as usize)?);
        if cached
            .with_scopes
            .iter()
            .any(|&at| at as usize >= scopes.len())
            || cached.facts >> 10 != 0
            || cached.switch_depth > DEEPEST
            || cached.depth > DEEPEST
        {
            return None;
        }
        let class_span = match cached.class_span {
            Some((start, end)) if start <= end && end <= self.source_bytes => {
                Some(Span { start, end })
            }
            Some(_) => return None,
            None => None,
        };
        let fact = |at: u16| cached.facts & (1 << at) != 0;
        Some(Rc::new(Lazy {
            program: Rc::clone(&self.program),
            again,
            snapshot: Snapshot {
                scopes,
                with_scopes: cached.with_scopes.iter().map(|&at| at as usize).collect(),
                in_function_context: fact(0),
                class_field_context: fact(1),
                home_context: fact(2),
                super_call_context: fact(3),
                class_span,
                class_strict: fact(4),
                derived_pending: fact(5),
                initializer_pending: fact(6),
                anonymous_function: fact(7),
                forbid_arguments: fact(8),
                switch_depth: cached.switch_depth,
                depth: cached.depth,
                eval_within: fact(9),
            },
        }))
    }
}
