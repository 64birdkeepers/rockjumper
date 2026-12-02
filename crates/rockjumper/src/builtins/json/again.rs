// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The answers of recent parses, for `JSON.parse`.
//!
//! A string parsed again without a reviver is rebuilt from its last answer's values, kept in
//! post-order up to [`STEPS`], without reading the text. Objects and arrays are still new, and only
//! strings and numbers are shared. Every collection empties it, so it needs no roots.

use crate::engine::Engine;
use crate::heap::object::{ObjectData, ObjectId};
use crate::heap::shape::ShapeId;
use crate::heap::string::StringId;
use crate::value::Value;

/// As many answers as are kept, and texts seen once, a few at most.
const ENTRIES: usize = 4;
/// As many values as a kept answer has. A larger document is seldom parsed twice.
const STEPS: usize = 4096;
/// As deep as a kept answer is, so keeping one needs no stack.
const DEPTH: u32 = 64;
/// How many parses after an answer was used every answer is kept.
const CREDIT: u8 = 8;

#[derive(Clone, Copy)]
enum Step {
    Leaf(Value),
    /// An array of the last this many values.
    Array(u32),
    /// An object at the layout, its slots the last this many values.
    Object(ShapeId, u32),
}

struct Answer {
    text: StringId,
    /// The realm's `Object.prototype`, which every layout of the answer leads to.
    realm: ObjectId,
    steps: Vec<Step>,
}

/// See the module.
pub(crate) struct Answers {
    entries: [Option<Answer>; ENTRIES],
    next: usize,
    /// The texts parsed once lately and not kept.
    seen: [StringId; ENTRIES],
    /// How many more parses keep their answers whatever their text.
    credit: u8,
}

impl Default for Answers {
    fn default() -> Self {
        Self {
            entries: Default::default(),
            next: 0,
            seen: [StringId::NONE; ENTRIES],
            credit: 0,
        }
    }
}

impl Answers {
    /// Everything that names a string or a layout.
    ///
    /// The credit stays, since a store parses each text twice, and a first parse keeps its answer
    /// only on credit.
    pub(crate) fn clear(&mut self) {
        if self.entries.iter().any(Option::is_some)
            || self.seen.iter().any(|&text| text != StringId::NONE)
        {
            *self = Self {
                credit: self.credit,
                ..Self::default()
            };
        }
    }
}

impl Engine {
    /// A new answer to `text`, made as the last parse made one.
    ///
    /// `None` where none is kept.
    pub(super) fn parsed_again(&mut self, text: StringId) -> Option<Value> {
        let realm = self.realm.object_prototype;
        let answers = &mut self.json_answers;
        let at = answers.entries.iter().position(|held| {
            held.as_ref()
                .is_some_and(|held| held.text == text && held.realm == realm)
        })?;
        answers.credit = CREDIT;
        let steps = std::mem::take(&mut answers.entries[at].as_mut().expect("found above").steps);
        let mut made: Vec<Value> = Vec::with_capacity(16);
        for &step in &steps {
            let value = match step {
                Step::Leaf(value) => value,
                Step::Array(count) => {
                    let items = made.split_off(made.len() - count as usize);
                    Value::object(self.new_array(items).raw())
                }
                Step::Object(shape, count) => {
                    let first = made.len() - count as usize;
                    let object =
                        self.alloc_object_sized(shape, ObjectData::ORDINARY, count as usize);
                    let held = self.objects.get_mut(object);
                    for (slot, &value) in made[first..].iter().enumerate() {
                        held.set_slot(slot as u32, value);
                    }
                    made.truncate(first);
                    Value::object(object.raw())
                }
            };
            made.push(value);
        }
        self.json_answers.entries[at]
            .as_mut()
            .expect("nothing collects while it is made")
            .steps = steps;
        made.pop()
    }

    /// Keeps how `value`, just parsed from `text`, was made, for parsing it again.
    ///
    /// Where the program parses texts again and the value is plain, no deeper or larger than kept
    /// answers are.
    pub(super) fn keep_parsed(&mut self, text: StringId, value: Value) {
        let answers = &mut self.json_answers;
        if answers.credit > 0 {
            answers.credit -= 1;
        } else if let Some(at) = answers.seen.iter().position(|&seen| seen == text) {
            answers.seen[at] = StringId::NONE;
        } else {
            answers.seen.rotate_right(1);
            answers.seen[0] = text;
            return;
        }
        if !value.is_object() {
            return;
        }
        let at = answers
            .entries
            .iter()
            .position(|held| held.as_ref().is_some_and(|held| held.text == text))
            .unwrap_or_else(|| {
                answers.next = (answers.next + 1) % ENTRIES;
                answers.next
            });
        // The steps of the answer this one takes the place of, to be written over.
        let mut steps = answers.entries[at].take().map_or_default(|held| held.steps);
        steps.clear();
        if self.steps_of(value, &mut steps, 0) {
            let realm = self.realm.object_prototype;
            self.json_answers.entries[at] = Some(Answer { text, realm, steps });
        }
    }

    /// `value`'s steps after `steps`, or `false` where a parse would not make it the same.
    fn steps_of(&self, value: Value, steps: &mut Vec<Step>, depth: u32) -> bool {
        if steps.len() >= STEPS || depth > DEPTH {
            return false;
        }
        let Some(object) = value.as_object() else {
            steps.push(Step::Leaf(value));
            return true;
        };
        let held = self.objects.get(object);
        match *held.data() {
            ObjectData::Array { length } => {
                let items = held.elements.dense_values().unwrap_or(&[]);
                if items.len() != length as usize
                    || !items
                        .iter()
                        .all(|&item| self.steps_of(item, steps, depth + 1))
                {
                    return false;
                }
                steps.push(Step::Array(length));
            }
            ObjectData::Ordinary { class, word: 0 }
                if class.is_none() && held.elements.is_none() =>
            {
                let layout = self.shapes.get(held.shape);
                if layout.unique()
                    || !(0..layout.slot_count)
                        .all(|slot| self.steps_of(held.slot(slot), steps, depth + 1))
                {
                    return false;
                }
                steps.push(Step::Object(held.shape, layout.slot_count));
            }
            _ => return false,
        }
        true
    }
}
