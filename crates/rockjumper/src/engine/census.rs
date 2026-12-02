// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a program allocates, by kind and size, and what outlives its first collection.
//!
//! Under `ROCKJUMPER_GC_HEAP_CENSUS=kinds`, to price a denser cell before it is built. Each collection
//! counts the cells made since the last by form and size, and after marking which survived
//! ([`Engine::note_made`]). Off, a collection asks one flag twice, and the counts are the thread's
//! own (`switches::ROOT_COUNTS`).

use std::cell::RefCell;
use std::fmt::Write as _;

use rustc_hash::FxHashMap;

use crate::Engine;
use crate::heap::bigint::BigIntId;
use crate::heap::cage::GRANULE;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::scope::ScopeId;
use crate::heap::shape::Rep;
use crate::heap::string::StringId;

/// What a cell is counted as, its kind and two kind-specific numbers.
///
/// A record's form and capacity, an array's elements kind and length class ([`length_class`]).
type Key = (&'static str, u8, u8);

/// One kind's cells.
#[derive(Clone, Copy, Default)]
struct Row {
    count: u64,
    /// Bytes of the cells, the spilled runs, the element runs and what they own outside.
    cell: u64,
    spilled: u64,
    elements: u64,
    outside: u64,
    /// How many of them, with their bytes, a minor and a major collection met first.
    ///
    /// And how many of each it marked.
    met: [[u64; 2]; 2],
    kept: [[u64; 2]; 2],
    /// Of compact records, the bytes four-byte slots would save.
    ///
    /// For every int32, object or nullish slot ([`narrow`]), at their head and at a smaller one.
    narrowed: [u64; 2],
}

/// Whether a field of this representation fits four bytes as layouts keep them today.
///
/// An int32, a handle, or a singleton a handle's free numbers name.
const fn narrow(rep: Rep) -> bool {
    matches!(
        rep,
        Rep::None | Rep::Smi | Rep::Nullish | Rep::Object | Rep::ObjectOrNullish
    )
}

/// The cages whose cells are followed through a collection.
const OBJECTS: u8 = 0;
const SCOPES: u8 = 1;
const STRINGS: u8 = 2;
const BIGINTS: u8 = 3;

#[derive(Default)]
struct Census {
    index: FxHashMap<Key, u32>,
    rows: Vec<(Key, Row)>,
    /// The cells the collection under way counted, cage, handle, row, bytes.
    young: Vec<(u8, u32, u32, u32)>,
    /// Whether that collection is a major one.
    major: bool,
    /// The compact records' slots by what their layouts say they hold, then unnamed slots.
    ///
    /// And by what they held when counted, a double, an int32 and so on.
    reps: [u64; 8],
    values: [u64; 6],
    /// The fronts of the objects' and runs' cage as each collection found them.
    ///
    /// See [`Cage::fronts`], with the open windows and their pages summed.
    ///
    /// [`Cage::fronts`]: crate::heap::cage::Cage::fronts
    fronts: [[u64; 4]; 2],
}

impl Census {
    /// Counts one cell's bytes, its runs' and its outside memory, following it as `cage` says.
    ///
    /// Answers the row it is counted in.
    fn count(
        &mut self,
        key: Key,
        handle: Option<(u8, u32)>,
        [cell, spilled, elements, outside]: [usize; 4],
    ) -> &mut Row {
        let rows = &mut self.rows;
        let at = *self.index.entry(key).or_insert_with(|| {
            rows.push((key, Row::default()));
            rows.len() as u32 - 1
        });
        let row = &mut rows[at as usize].1;
        row.count += 1;
        row.cell += cell as u64;
        row.spilled += spilled as u64;
        row.elements += elements as u64;
        row.outside += outside as u64;
        if let Some((cage, handle)) = handle {
            let bytes = cell + spilled + elements;
            let met = &mut row.met[usize::from(self.major)];
            met[0] += 1;
            met[1] += bytes as u64;
            self.young
                .push((cage, handle, at, u32::try_from(bytes).unwrap_or(u32::MAX)));
        }
        row
    }
}

thread_local! {
    static CENSUS: RefCell<Census> = RefCell::default();
}

/// Whether `ROCKJUMPER_GC_HEAP_CENSUS=kinds` asks for this census, read once, every collection asks.
pub(super) fn wanted() -> bool {
    static WANTED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *WANTED.get_or_init(|| {
        crate::switches::env("ROCKJUMPER_GC_HEAP_CENSUS").is_some_and(|value| value == "kinds")
    })
}

/// An array's length as a class, itself up to eight, then by power of two.
///
/// Nine for up to sixteen, ten for up to thirty-two, and so on.
fn length_class(length: u32) -> u8 {
    if length <= 8 {
        length as u8
    } else {
        (5 + (length - 1).ilog2()) as u8
    }
}

/// A count that fits a key's byte, the last for everything past it.
fn capped(count: usize) -> u8 {
    u8::try_from(count).unwrap_or(u8::MAX)
}

impl Engine {
    /// The cells made since the last collection, counted as the next begins to mark.
    ///
    /// Before a major one clears the marks, which tell them from the old.
    pub(super) fn census_young(&mut self, major: bool) {
        CENSUS.with(|census| {
            let census = &mut *census.borrow_mut();
            census.major = major;
            for (held, (open, pages)) in census.fronts.iter_mut().zip([
                self.objects.cage_mut().fronts(),
                self.runs.with(|runs| runs.cage_mut().fronts()),
            ]) {
                *held = [
                    held[0] + 1,
                    held[1] + open,
                    held[2] + pages,
                    held[3].max(pages),
                ];
            }
            census.young.clear();
            for id in self.objects.ids() {
                if self.objects.is_marked(id) {
                    continue;
                }
                let object = self.objects.get(id);
                let capacity = object.capacity();
                let key: Key = match *object.data() {
                    ObjectData::Ordinary { class, .. } if class.is_none() => {
                        ("record", u8::from(capacity.is_compact()), capacity.slots())
                    }
                    // A literal's run shared with its site (`Elements::is_shared`) is no allocation
                    // of this array's, sixteen marks it.
                    ObjectData::Array { length } => (
                        "array",
                        object.elements_kind() & !1 | u8::from(object.elements.is_shared()) << 4,
                        length_class(length),
                    ),
                    ObjectData::Function { code, .. } => {
                        ("closure", u8::from(code.is_none()), capacity.slots())
                    }
                    ref data => (data.name(), 0, capacity.slots()),
                };
                let slots = object.slots();
                let spilled = if slots.spilled_len() == 0 {
                    0
                } else {
                    GRANULE + slots.memory()
                };
                let dense = object.elements.is_dense() && !object.elements.is_shared();
                let elements = if dense { object.elements.memory() } else { 0 };
                let outside = object.memory_outside()
                    - slots.memory()
                    - if object.elements.is_dense() {
                        object.elements.memory()
                    } else {
                        0
                    };
                let row = census.count(
                    key,
                    Some((OBJECTS, id.raw())),
                    [
                        GRANULE * capacity.granules() as usize,
                        spilled,
                        elements,
                        outside,
                    ],
                );
                if key.0 != "record" || !capacity.is_compact() {
                    continue;
                }
                // What four-byte slots would take off this record, with the field kinds there are.
                let (held, used) = (
                    usize::from(capacity.slots()),
                    self.shapes.get(object.shape).slot_count as usize,
                );
                let mut wide = 0;
                let (mut reps, mut values) = ([0u64; 8], [0u64; 6]);
                for slot in 0..held {
                    let rep = if slot < used {
                        self.shapes
                            .slot_fit(object.shape, slot as u32)
                            .map_or(Rep::Tagged, |(_, fit)| fit.rep)
                    } else {
                        Rep::None
                    };
                    reps[if slot < used { rep as usize } else { 7 }] += 1;
                    wide += usize::from(!narrow(rep));
                    let value = slots[slot];
                    values[if value.is_string() {
                        4
                    } else {
                        [0, 1, 2, 3, 5][value.class() as usize]
                    }] += 1;
                }
                let narrowed = |head: usize| {
                    (32 + 8 * held
                        - (head + 4 * (held - wide) + 8 * wide).next_multiple_of(GRANULE))
                        as u64
                };
                row.narrowed[0] += narrowed(32);
                row.narrowed[1] += narrowed(24);
                for (sum, count) in census
                    .reps
                    .iter_mut()
                    .zip(reps)
                    .chain(census.values.iter_mut().zip(values))
                {
                    *sum += count;
                }
            }
            for id in self.scopes.ids() {
                if self.scopes.is_marked(id) {
                    continue;
                }
                let scope = self.scopes.get(id);
                let cell = size_of_val(scope);
                census.count(
                    ("scope", 0, capped(cell / GRANULE)),
                    Some((SCOPES, id.raw())),
                    [cell, 0, 0, scope.memory_outside()],
                );
            }
            for id in self.strings.ids() {
                if self.strings.is_marked(id) {
                    continue;
                }
                let (kind, cell, outside) = self.strings.census_of(id);
                census.count(
                    (kind, 0, capped(cell / GRANULE)),
                    Some((STRINGS, id.raw())),
                    [cell, 0, 0, outside],
                );
            }
            for id in self.bigints.ids() {
                if self.bigints.is_marked(id) {
                    continue;
                }
                let cell = self.bigints.cell_bytes(id);
                census.count(
                    ("bigint", 0, capped(cell / GRANULE)),
                    Some((BIGINTS, id.raw())),
                    [cell, 0, 0, 0],
                );
            }
            // Every run made, whoever holds it now, one an array grew out of is nobody's, and is
            // what the runs' sum is larger by than the objects' spilled slots and elements.
            self.runs.with(|runs| {
                let cage = runs.cage_mut();
                for handle in cage.young_cells() {
                    // SAFETY: a run's cell begins with its header word.
                    let header = unsafe { cage.address(handle).cast::<u64>().read_unaligned() };
                    let granules = crate::heap::runs::granules(header);
                    census.count(
                        (
                            "run",
                            u8::from(header >> 32 != 0),
                            capped(granules as usize),
                        ),
                        None,
                        [GRANULE * granules as usize, 0, 0, 0],
                    );
                }
            });
        });
    }

    /// Which of them the collection marked, asked at marking's fixed point before sweeping.
    pub(super) fn census_kept(&self) {
        CENSUS.with(|census| {
            let census = &mut *census.borrow_mut();
            let major = usize::from(census.major);
            for (cage, handle, row, bytes) in census.young.drain(..) {
                let marked = match cage {
                    OBJECTS => self.objects.is_marked(ObjectId::from_raw(handle)),
                    SCOPES => self.scopes.is_marked(ScopeId::from_raw(handle)),
                    STRINGS => self.strings.is_marked(StringId::from_raw(handle)),
                    _ => self.bigints.is_marked(BigIntId::from_raw(handle)),
                };
                if marked {
                    let kept = &mut census.rows[row as usize].1.kept[major];
                    kept[0] += 1;
                    kept[1] += u64::from(bytes);
                }
            }
        });
    }

    /// The census, one line of JSON on standard error.
    ///
    /// Each row its kind, numbers, count and bytes. With `ROCKJUMPER_GC_FIELD_PAYLOAD`, the exact
    /// bytes each cage handed out.
    #[cfg_attr(
        not(feature = "diagnostics"),
        expect(
            clippy::needless_pass_by_ref_mut,
            reason = "written through where diagnostics are built, `Engine::field_payload` walks the heap"
        )
    )]
    #[expect(
        clippy::print_stderr,
        reason = "a diagnostic switch writes its report to standard error"
    )]
    pub(super) fn report_kinds(&mut self) {
        let mut text = String::from("{\"census\":{\"rows\":[");
        CENSUS.with(|census| {
            let census = &mut *census.borrow_mut();
            census
                .rows
                .sort_by_key(|&(_, row)| std::cmp::Reverse(row.cell + row.spilled + row.elements));
            for (at, &((kind, first, second), row)) in census.rows.iter().enumerate() {
                write!(
                    text,
                    "{}[\"{kind}\",{first},{second},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}]",
                    if at == 0 { "" } else { "," },
                    row.count,
                    row.cell,
                    row.spilled,
                    row.elements,
                    row.outside,
                    row.met[0][0],
                    row.met[0][1],
                    row.kept[0][0],
                    row.kept[0][1],
                    row.met[1][0],
                    row.met[1][1],
                    row.kept[1][0],
                    row.kept[1][1],
                    row.narrowed[0],
                    row.narrowed[1],
                )
                .expect("a String takes every write");
            }
            write!(
                text,
                "],\"reps\":{:?},\"values\":{:?},\"fronts\":{:?}",
                census.reps, census.values, census.fronts
            )
            .expect("a String takes every write");
            *census = Census::default();
        });
        text.push_str(",\"issued\":{");
        #[cfg(feature = "diagnostics")]
        if let Some(cages) = self.field_payload() {
            for (at, (name, issued)) in cages.iter().enumerate() {
                write!(
                    text,
                    "{}\"{name}\":[{},{},{},{}]",
                    if at == 0 { "" } else { "," },
                    issued.cell_bytes,
                    issued.object_cells,
                    issued.object_header_bytes,
                    issued.object_slot_bytes
                )
                .expect("a String takes every write");
            }
        }
        let (collections, majors) = (self.collections, self.majors);
        write!(
            text,
            "}},\"collections\":{collections},\"majors\":{majors}}}}}"
        )
        .expect("a String takes every write");
        eprintln!("{text}");
    }
}

#[cfg(test)]
mod tests {
    use super::{CENSUS, Row};
    use crate::Engine;

    /// The row of `key` as the census holds it.
    fn row(key: super::Key) -> Row {
        CENSUS.with(|census| {
            census
                .borrow()
                .rows
                .iter()
                .find(|&&(held, _)| held == key)
                .map_or_else(Row::default, |&(_, row)| row)
        })
    }

    #[test]
    fn a_census_counts_records_by_capacity_and_what_a_collection_kept() {
        let mut engine = Engine::new();
        // What a collection kept is asked of one taken whole and when the test asks for it, a
        // stress run makes it a slice of a cycle, or takes others in between.
        if crate::switches::incremental_stress() != 0
            || crate::switches::concurrent_stress()
            || engine.gc_stress != 0
        {
            return;
        }
        engine.eval("function P(x, y) { this.x = x; this.y = y; } var kept = []; for (var i = 0; i < 20; i++) new P(i, 'a');").expect("the warm-up");
        engine.collect_major();
        CENSUS.with(|census| *census.borrow_mut() = super::Census::default());
        engine.eval("for (var i = 0; i < 40; i++) { var p = new P(i, 'b' + i); if (i % 2) kept.push(p); } p = null;").expect("the records");
        engine.census_young(false);
        let made = row(("record", 1, 2));
        assert_eq!(
            (made.count, made.cell),
            (40, 40 * 48),
            "forty compact records of two slots"
        );
        // `x` an int32 in four bytes and `y` a string in eight, 32 + 12 is 48 again, 24 + 12 is 40.
        assert_eq!(made.narrowed, [0, 40 * 8]);
        // The collection itself asks nothing while the switch is off, what it marked is asked here.
        engine.collect();
        engine.census_kept();
        let kept = row(("record", 1, 2)).kept[0];
        // The twenty the array holds, and whichever the machine stack still names.
        assert!(
            (20..40).contains(&kept[0]) && kept[1] == kept[0] * 48,
            "{kept:?}"
        );
        CENSUS.with(|census| *census.borrow_mut() = super::Census::default());
    }
}
