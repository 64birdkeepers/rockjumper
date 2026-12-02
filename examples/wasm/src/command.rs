// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A command from the page, fields of a little-endian `u32` length and UTF-8 bytes.

use crate::abi::{self, Wait};

#[derive(Debug)]
pub(crate) struct Command {
    fields: Vec<String>,
}

impl Command {
    /// The next command, skipping any the page encoded wrongly.
    pub(crate) fn next(wait: Wait) -> Option<Self> {
        loop {
            let bytes = abi::next_command(wait)?;
            if let Some(command) = Self::decode(&bytes) {
                return Some(command);
            }
        }
    }

    fn decode(mut bytes: &[u8]) -> Option<Self> {
        let mut fields = Vec::new();
        while !bytes.is_empty() {
            let (length, rest) = bytes.split_first_chunk::<4>()?;
            let length = usize::try_from(u32::from_le_bytes(*length)).ok()?;
            if rest.len() < length {
                return None;
            }
            let (field, rest) = rest.split_at(length);
            fields.push(String::from_utf8(field.to_vec()).ok()?);
            bytes = rest;
        }
        (!fields.is_empty()).then_some(Self { fields })
    }

    pub(crate) fn name(&self) -> &str {
        &self.fields[0]
    }

    /// The argument at `at`, counting from one, empty where missing.
    pub(crate) fn text(&self, at: usize) -> &str {
        self.fields.get(at).map_or("", String::as_str)
    }

    pub(crate) fn number(&self, at: usize) -> u32 {
        self.text(at).parse().unwrap_or(0)
    }

    pub(crate) fn flag(&self, at: usize) -> bool {
        self.text(at) == "1"
    }

    pub(crate) fn rest(&self, at: usize) -> &[String] {
        self.fields.get(at..).unwrap_or(&[])
    }
}
