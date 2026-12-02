// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ROCKJUMPER_GC_VERIFY_HEAP`, every marking checked against one from nothing.
//!
//! At the end of each marking, everything is marked again from the roots and every cell reached
//! must have been marked before, then the first marks are restored. A minor collection is checked
//! against what the write barrier promises. A missed cell panics with its path from a root.

use std::fmt::Write as _;

use super::{Engine, Item, Tracer};
use crate::function::{CodeId, FunctionId};
use crate::heap::cage::MarkSnapshot;
use crate::heap::object::{ObjectId, SymbolId};
use crate::heap::scope::ScopeId;
use crate::heap::shape::ShapeId;
use crate::heap::string::StringId;

/// What the collection's marking wrote, kept while the verifier marks.
struct Kept {
    objects: MarkSnapshot,
    scopes: MarkSnapshot,
    strings: MarkSnapshot,
    bigints: MarkSnapshot,
    runs: MarkSnapshot,
    shapes: Vec<u64>,
    symbols: Vec<u64>,
    functions: Vec<u64>,
    codes: Vec<u64>,
    scope_infos: Vec<u64>,
    patterns: Vec<u64>,
    wasm: Option<Vec<Vec<u64>>>,
    /// The compact WebAssembly cells', where there are any.
    aggregates: Option<MarkSnapshot>,
}

/// How many missed cells a report names before it stops.
const NAMED: usize = 8;

impl Engine {
    /// Marks everything again from nothing, panicking on a cell the collection missed.
    ///
    /// Then puts the collection's marks back. See the module.
    pub(super) fn verify_marking(&mut self, minor: bool, stack: Option<Vec<u64>>) {
        let kept = Kept {
            objects: self.objects.cage_mut().snapshot_marks(),
            scopes: self.scopes.cage_mut().snapshot_marks(),
            strings: self.strings.cage_mut().snapshot_marks(),
            bigints: self.bigints.cage_mut().snapshot_marks(),
            runs: self.runs.with(|runs| runs.cage_mut().snapshot_marks()),
            shapes: self.shapes.arena_mut().snapshot_marks(),
            symbols: self.symbols.snapshot_marks(),
            functions: self.functions.snapshot_marks(),
            codes: self.codes.snapshot_marks(),
            scope_infos: self.scope_infos_held.snapshot_marks(),
            patterns: self.patterns.snapshot_marks(),
            wasm: self.take_wasm_marks(),
            aggregates: self
                .aggregates
                .as_deref_mut()
                .map(|cells| cells.cage_mut().snapshot_marks()),
        };
        // From nothing, the cages' maps directly, since the strings' own clearing would also stop
        // them making a string until the sweep.
        self.objects.cage_mut().clear_marks();
        self.scopes.cage_mut().clear_marks();
        self.strings.cage_mut().clear_marks();
        self.bigints.cage_mut().clear_marks();
        self.runs.with(|runs| runs.cage_mut().clear_marks());
        self.shapes.clear_marks();
        self.symbols.clear_marks();
        self.functions.clear_marks();
        self.codes.clear_marks();
        self.scope_infos_held.clear_marks();
        self.patterns.clear_marks();
        if let Some(cells) = self.aggregates.as_deref_mut() {
            cells.cage_mut().clear_marks();
        }

        // Marks as a major collection does on one thread, keeping parents for the report, from the
        // stack words the collection read rather than a fresh scan.
        let mut tracer = Tracer {
            tracking: true,
            parents: Some(std::collections::HashMap::new()),
            given_stack: stack,
            ..Tracer::default()
        };
        self.mark_roots(&mut tracer);
        self.drain(&mut tracer);
        self.mark_ephemerons(&mut tracer);
        let parents = tracer.parents.take().unwrap_or_default();

        let mut missed: Vec<Item> = Vec::new();
        let mut unnamed: Vec<String> = Vec::new();
        missed.extend(
            self.objects
                .cage_mut()
                .marked_since(&kept.objects)
                .into_iter()
                .map(|at| Item::Object(ObjectId::from_raw(at))),
        );
        missed.extend(
            self.scopes
                .cage_mut()
                .marked_since(&kept.scopes)
                .into_iter()
                .map(|at| Item::Scope(ScopeId::from_raw(at))),
        );
        missed.extend(
            self.strings
                .cage_mut()
                .marked_since(&kept.strings)
                .into_iter()
                .map(|at| Item::String(StringId::from_raw(at))),
        );
        missed.extend(
            self.bigints
                .cage_mut()
                .marked_since(&kept.bigints)
                .into_iter()
                .map(|at| Item::BigInt(crate::heap::bigint::BigIntId::from_raw(at))),
        );
        missed.extend(
            self.functions
                .marked_since(&kept.functions)
                .into_iter()
                .map(|at| Item::Function(FunctionId::from_raw(at))),
        );
        missed.extend(
            self.codes
                .marked_since(&kept.codes)
                .into_iter()
                .map(|at| Item::Code(CodeId::from_raw(at))),
        );
        unnamed.extend(
            self.runs
                .with(|runs| runs.cage_mut().marked_since(&kept.runs))
                .into_iter()
                .map(|at| format!("run #{at}")),
        );
        unnamed.extend(
            self.scope_infos_held
                .marked_since(&kept.scope_infos)
                .into_iter()
                .map(|at| format!("scope description #{at}")),
        );
        if let (Some(cells), Some(kept)) = (self.aggregates.as_deref_mut(), &kept.aggregates) {
            unnamed.extend(
                cells
                    .cage_mut()
                    .marked_since(kept)
                    .into_iter()
                    .map(|at| format!("WebAssembly aggregate #{at}")),
            );
        }
        // What only a major collection marks and frees.
        if !minor {
            missed.extend(
                self.shapes
                    .arena_mut()
                    .marked_since(&kept.shapes)
                    .into_iter()
                    .map(|at| Item::Shape(ShapeId::from_raw(at))),
            );
            missed.extend(
                self.symbols
                    .marked_since(&kept.symbols)
                    .into_iter()
                    .map(|at| Item::Symbol(SymbolId::from_raw(at))),
            );
            unnamed.extend(
                self.patterns
                    .marked_since(&kept.patterns)
                    .into_iter()
                    .map(|at| format!("compiled pattern #{at}")),
            );
        }

        self.objects.cage_mut().restore_marks(&kept.objects);
        self.scopes.cage_mut().restore_marks(&kept.scopes);
        self.strings.cage_mut().restore_marks(&kept.strings);
        self.bigints.cage_mut().restore_marks(&kept.bigints);
        self.runs
            .with(|runs| runs.cage_mut().restore_marks(&kept.runs));
        self.shapes.arena_mut().restore_marks(&kept.shapes);
        self.symbols.restore_marks(&kept.symbols);
        self.functions.restore_marks(&kept.functions);
        self.codes.restore_marks(&kept.codes);
        self.scope_infos_held.restore_marks(&kept.scope_infos);
        self.patterns.restore_marks(&kept.patterns);
        self.restore_wasm_marks(kept.wasm);
        if let (Some(cells), Some(kept)) = (self.aggregates.as_deref_mut(), &kept.aggregates) {
            cells.cage_mut().restore_marks(kept);
        }

        if missed.is_empty() && unnamed.is_empty() {
            return;
        }
        let mut report = format!(
            "the {} collection {} left {} reachable cells unmarked",
            if minor { "minor" } else { "major" },
            self.collections,
            missed.len() + unnamed.len()
        );
        for &item in missed.iter().take(NAMED) {
            let path = self.path_from_root(item, &parents);
            report.push_str("\n  ");
            report.push_str(&path);
            // Where the barrier's maps had the cell and what held it, what says which write no
            // remembered set saw.
            let holder = parents.get(&item.key()).copied();
            for (whose, cell) in [("it", Some(item)), ("its holder", holder)] {
                if let Some(state) = cell.and_then(|cell| self.cell_state(cell)) {
                    write!(report, "\n    {whose}: {state}").expect("a String takes every write");
                }
            }
        }
        for what in unnamed.iter().take(NAMED) {
            report.push_str("\n  ");
            report.push_str(what);
        }
        panic!("{report}");
    }

    /// An object's or a scope's live/young/dirty/marked, as the collection left them.
    fn cell_state(&self, item: Item) -> Option<String> {
        match item {
            Item::Object(id) | Item::Marked(id) => Some(format!("{:?}", self.objects.probe(id))),
            Item::Scope(id) => Some(format!("{:?}", self.scopes.probe(id))),
            _ => None,
        }
    }

    /// How a marking reached `item`, what pushed it, and so on back to a root.
    fn path_from_root(
        &mut self,
        item: Item,
        parents: &std::collections::HashMap<u64, Item>,
    ) -> String {
        let mut path = vec![item];
        while path.len() < 64
            && let Some(&parent) = path.last().and_then(|item| parents.get(&item.key()))
        {
            path.push(parent);
            if matches!(parent, Item::Root(_)) {
                break;
            }
        }
        let steps: Vec<String> = path
            .into_iter()
            .map(|item| self.describe_item(item))
            .collect();
        steps.join(" <- ")
    }
}
