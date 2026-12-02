// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Bytecode flushing, a body long unused goes and comes back from the text.
//!
//! A body compiled at its first call keeps what it came from ([`Code::relazy`]), and after
//! [`OLD_AGE`] whole major collections without a frame ([`Code::age`]) it becomes its stub again
//! ([`Relazy::children`]). `ROCKJUMPER_GC_STRESS_FLUSH` flushes all it can, checking
//! each recompiled body against its [`fingerprint`].
//!
//! [`Relazy::children`]: crate::bytecode::Relazy::children

use crate::bytecode::{Code, CodeFlags, Constant};
use crate::function::CodeId;

/// How many major collections a frameless body survives before its bytecode goes.
pub(crate) const OLD_AGE: u8 = 6;

/// Whether `ROCKJUMPER_GC_STRESS_FLUSH` flushes every flushable body at every major collection.
///
/// Each is checked when compiled again.
pub(crate) fn stress() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::switches::env("ROCKJUMPER_GC_STRESS_FLUSH").is_some_and(|held| held != "0")
    })
}

/// Whether a flushed body's [`fingerprint`] is kept for its recompile to be checked against.
///
/// In a debug build and under the stress switch.
fn checking() -> bool {
    cfg!(debug_assertions) || stress()
}

/// A string by its text, since a freed name is made again under another handle.
fn text(engine: &crate::Engine, id: crate::heap::string::StringId) -> String {
    if id == crate::heap::string::StringId::NONE {
        String::from("none")
    } else {
        format!("{:?}", engine.strings.to_wtf8_shared(id))
    }
}

/// A constant as what it says, a string by text, a bigint by value.
///
/// Two compiles name the same text by two handles, and a regular expression drops its run's index.
pub(crate) fn constant(engine: &crate::Engine, constant: &Constant) -> String {
    let text = |id| text(engine, id);
    let value = |value: crate::value::Value| {
        if value.is_string() {
            text(crate::heap::string::StringId::from_raw(value.as_handle()))
        } else if value.is_bigint() {
            format!(
                "{:?}",
                engine
                    .bigints
                    .get(crate::heap::bigint::BigIntId::from_raw(value.as_handle()))
            )
        } else {
            format!("{:x}", value.bits())
        }
    };
    match constant {
        Constant::String(id) => format!("string {}", text(*id)),
        Constant::BigInt(id) => format!("bigint {:?}", engine.bigints.get(*id)),
        Constant::Array(array) => {
            format!(
                "array {:?} {} {}",
                array
                    .values
                    .iter()
                    .map(|held| value(*held))
                    .collect::<Vec<_>>(),
                array.capacity,
                array.kind
            )
        }
        Constant::Object { keys } => format!(
            "object {:?}",
            keys.iter().map(|key| text(*key)).collect::<Vec<_>>()
        ),
        Constant::RegExp { pattern, flags, .. } => {
            format!("regexp {} {}", text(*pattern), text(*flags))
        }
        Constant::TemplateStrings(parts) => format!(
            "template {:?} {:?}",
            parts.cooked.iter().map(|id| text(*id)).collect::<Vec<_>>(),
            parts.raw.iter().map(|id| text(*id)).collect::<Vec<_>>()
        ),
        Constant::Number(_) | Constant::Symbol(_) | Constant::Function(_) => {
            format!("{constant:?}")
        }
    }
}

/// The parts of a body [`fingerprint`] hashes, each as text, what running it reads.
///
/// A scope description by its names and kinds, not the run's registry entry or index.
pub(crate) fn parts(engine: &crate::Engine, code: &Code) -> [String; 8] {
    let texts = |ids: &[crate::heap::string::StringId]| {
        ids.iter().map(|id| text(engine, *id)).collect::<Vec<_>>()
    };
    let scopes: Vec<_> = code
        .scope_names
        .iter()
        .map(|shape| {
            let immutable: Vec<_> = shape
                .info
                .immutable
                .iter()
                .map(|(id, sloppy)| (text(engine, *id), *sloppy))
                .collect();
            (
                texts(&shape.info.names),
                texts(&shape.info.lexical),
                immutable,
                shape.variable_environment,
            )
        })
        .collect();
    [
        format!("instrs {:?}", code.instrs),
        format!(
            "constants {:?}",
            code.constants
                .iter()
                .map(|held| constant(engine, held))
                .collect::<Vec<_>>()
        ),
        format!("handlers {:?}", code.handlers),
        format!("scopes {scopes:?} module scope {}", code.module_scope),
        format!("switches {:?}", code.switches),
        format!(
            "frame {} {} {} {} {} {} {}",
            code.locals,
            code.max_stack,
            code.entry,
            code.params_end,
            code.hoist_end,
            code.arity,
            code.param_count
        ),
        format!(
            "mapped {:?} strict {:?} flags {:?} properties {}",
            code.mapped_params, code.strict_sites, code.flags, code.expected_properties
        ),
        format!(
            "spans {:?} {:?}",
            code.spans.iter().collect::<Vec<_>>(),
            code.span
        ),
    ]
}

/// What a body is as far as running it goes, its [`parts`] hashed.
///
/// A nested function by its id. Two compiles of one function from one snapshot come out alike.
pub(crate) fn fingerprint(engine: &crate::Engine, code: &Code) -> [u64; 8] {
    use std::hash::{Hash, Hasher};
    parts(engine, code).map(|part| {
        let mut hasher = rustc_hash::FxHasher::default();
        part.hash(&mut hasher);
        hasher.finish()
    })
}

/// The parts two fingerprints differ in, by name, what a body compiled again got wrong.
pub(crate) fn differences(was: &[u64; 8], again: &[u64; 8]) -> Vec<&'static str> {
    const NAMES: [&str; 8] = [
        "instructions",
        "constants",
        "handlers",
        "scopes",
        "switches",
        "frame",
        "flags",
        "spans",
    ];
    NAMES
        .iter()
        .zip(was.iter().zip(again))
        .filter(|(_, (was, again))| was != again)
        .map(|(name, _)| *name)
        .collect()
}

/// Flushing bytecode.
impl crate::Engine {
    /// After a major collection, every body old enough given back to its stub.
    pub(crate) fn flush_old_bytecode(&mut self) {
        let old = if stress() { 0 } else { OLD_AGE };
        self.flush_bytecode_from(old);
    }

    /// Throws away the bytecode of every recompilable function not in use, whatever its age.
    ///
    /// As a host does for a hidden page and [`MemoryPressure::Critical`] does. Answers
    /// the bodies' logical size, not bytes freed.
    ///
    /// [`MemoryPressure::Critical`]: crate::host::MemoryPressure::Critical
    pub fn flush_bytecode(&mut self) -> usize {
        self.flush_bytecode_from(0)
    }

    /// Ages every flushable body by one major collection, and flushes those `old` or older.
    fn flush_bytecode_from(&mut self, old: u8) -> usize {
        // Nor while precise coverage counts, a body compiled again counts its calls from zero.
        if self.debugging() || self.coverage.is_some() {
            return 0;
        }
        let in_use = self.bytecode_in_use();
        let ids: Vec<CodeId> = self.codes.ids().collect();
        let mut bytes = 0;
        for id in ids {
            let code = self.codes.get(id);
            if code.relazy().is_none()
                || code.lazy.is_some()
                || code
                    .flags
                    .intersects(CodeFlags::GENERATOR.union(CodeFlags::ASYNC))
            {
                continue;
            }
            // In use is as good as run, a body compiled code runs makes no frame, and would be old
            // the moment its code was taken out.
            if in_use.get(id.raw() as usize) == Some(&true) {
                code.age.set(0);
                continue;
            }
            let age = code.age.get().saturating_add(1);
            code.age.set(age);
            if age >= old {
                bytes += self.flush_body(id);
            }
        }
        // The interpreter's call records hold the bodies they were filled from, by address, every
        // one retired, as a collection retires them, so that none runs a body that went.
        if bytes > 0 {
            self.retire_call_records();
        }
        bytes
    }

    /// The bodies something may still run or read, by code id, a flag each.
    ///
    /// Each body an interpreter frame is in, and each compiled code names, installed, running or
    /// being compiled, with every body inlined in it, which a deopt rebuilds a frame of.
    fn bytecode_in_use(&self) -> Vec<bool> {
        let mut used = vec![false; self.codes.capacity()];
        for frame in &self.frames {
            crate::jit::note_code(&mut used, frame.code.raw());
        }
        // Every function held across a collection is one a call is under way to, rooted on the
        // interpreter's stack, so only those are kept.
        for &value in self.roots.iter().chain(&self.stack[..self.stack_top]) {
            if value.is_object()
                && let crate::heap::object::ObjectData::Function { code, .. } = *self
                    .objects
                    .get(crate::heap::object::ObjectId::from_raw(value.as_handle()))
                    .data()
            {
                crate::jit::note_code(&mut used, code.raw());
            }
        }
        self.jit_codes_in_use(&mut used);
        used
    }

    /// Turns a compiled body back into its stub, holding the functions it made.
    ///
    /// Answers how many bytes the body took.
    fn flush_body(&mut self, id: CodeId) -> usize {
        let body = std::rc::Rc::clone(self.codes.get(id));
        let Some(relazy) = body.relazy() else {
            return 0;
        };
        let mut stub = Code::new(body.name, body.source);
        stub.inferred = body.inferred;
        stub.flags = relazy.stub_flags;
        stub.arity = body.arity;
        stub.param_count = body.param_count;
        stub.span = body.span;
        stub.lazy = Some(std::rc::Rc::clone(&relazy.from));
        stub.module.set(body.module.get());
        stub.source_text.set(body.source_text.get());
        stub.shared_state.set(body.shared_state.get());
        stub.closures.set(body.closures.get());
        let children = body
            .constants
            .iter()
            .filter_map(|constant| match constant {
                Constant::Function(child) => Some(*child),
                _ => None,
            })
            .collect();
        // A body that counted its blocks for coverage is compiled again without, another body.
        let flushed_as = (checking()
            && !body
                .instrs
                .iter()
                .any(|instr| matches!(instr, crate::bytecode::Instr::CountBlock(_))))
        .then(|| Box::new(fingerprint(self, &body)));
        stub.origin = Some(Box::new(crate::bytecode::Origin::Deferred(
            crate::bytecode::Relazy {
                from: std::rc::Rc::clone(&relazy.from),
                stub_flags: relazy.stub_flags,
                children,
                flushed_as,
                debugging: relazy.debugging,
            },
        )));
        let bytes = body.memory();
        *self.codes.get_mut(id) = std::rc::Rc::new(stub);
        self.jit.codes_swapped = true;
        self.jit_forget_flushed(id);
        self.bytecode_flushed += 1;
        bytes
    }
}
