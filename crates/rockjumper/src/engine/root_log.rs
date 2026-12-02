// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A root list a collection that marks everything reads whole, and a minor one only from what came
//! after the last collection read it.
//!
//! An entry is never changed once pushed, so what it names is old after a collection read it, and
//! a minor collection that read it again would mark nothing. No entry is handed out to change.
//! Each entry carries a number never given twice, so what a collection read is told apart from
//! what came after even where the list was emptied, cut or filtered between its read and its sweep,
//! which a deferred sweep leaves the program time to do.

/// Entries the collector reads as roots, each with the number it was pushed as.
#[derive(Debug)]
pub(crate) struct RootLog<T> {
    entries: Vec<(u64, T)>,
    /// The number the next entry gets.
    next: u64,
    /// [`RootLog::next`] as the last collection read its roots.
    read: u64,
    /// [`RootLog::read`] as that collection swept, the entries below it a minor one passes over.
    settled: u64,
}

impl<T> Default for RootLog<T> {
    fn default() -> Self {
        Self {
            entries: Vec::new(),
            next: 0,
            read: 0,
            settled: 0,
        }
    }
}

impl<T> RootLog<T> {
    pub(crate) fn push(&mut self, entry: T) {
        self.entries.push((self.next, entry));
        self.next += 1;
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Every entry, the log left empty.
    pub(crate) fn take(&mut self) -> Vec<T> {
        self.entries.drain(..).map(|(_, entry)| entry).collect()
    }

    /// The first `length` entries kept and the rest dropped.
    pub(crate) fn truncate(&mut self, length: usize) {
        self.entries.truncate(length);
    }

    /// The entries `keep` says yes to, in order.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&T) -> bool) {
        self.entries.retain(|(_, entry)| keep(entry));
    }

    /// What a collection reads as roots, every entry, or for a minor one those pushed since the
    /// last collection read them.
    pub(crate) fn traced(&self, minor: bool) -> impl Iterator<Item = &T> {
        let from = if minor {
            self.entries
                .partition_point(|&(number, _)| number < self.settled)
        } else {
            0
        };
        self.entries[from..].iter().map(|(_, entry)| entry)
    }

    /// Notes the entries a collection reads now, which its sweep settles.
    pub(crate) fn note_read(&mut self) {
        self.read = self.next;
    }

    /// The entries the collection now sweeping read, what each names marked, and with `forget`
    /// those entries dropped, for a list that only says what is new in another.
    pub(crate) fn settle(&mut self, forget: bool) {
        self.settled = self.read;
        if forget {
            let past = self
                .entries
                .partition_point(|&(number, _)| number < self.settled);
            self.entries.drain(..past);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minor(log: &RootLog<i32>) -> Vec<i32> {
        log.traced(true).copied().collect()
    }

    #[test]
    fn a_minor_reads_what_came_after_the_last_collection_read() {
        let mut log = RootLog::default();
        log.push(1);
        log.push(2);
        assert_eq!(minor(&log), [1, 2]);
        log.note_read();
        // Pushed between the read and the sweep, it is new to the next minor too.
        log.push(3);
        log.settle(false);
        assert_eq!(minor(&log), [3]);
        assert_eq!(log.traced(false).copied().collect::<Vec<_>>(), [1, 2, 3]);
        // Cut back and filtered between a read and a sweep, what is pushed after is new.
        log.note_read();
        log.truncate(1);
        log.push(4);
        log.retain(|&entry| entry != 1);
        log.push(5);
        log.settle(false);
        assert_eq!(minor(&log), [4, 5]);
        log.note_read();
        assert_eq!(log.take(), [4, 5]);
        log.push(6);
        log.settle(false);
        assert_eq!(minor(&log), [6]);
    }

    #[test]
    fn a_list_of_what_is_new_forgets_what_a_collection_read() {
        let mut log = RootLog::default();
        log.push(1);
        log.note_read();
        log.push(2);
        log.settle(true);
        assert_eq!(log.len(), 1);
        assert_eq!(minor(&log), [2]);
    }
}
