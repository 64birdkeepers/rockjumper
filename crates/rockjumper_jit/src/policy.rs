// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Per-job compilation policies for the Fast and Peak optimizers.
//!
//! Fast uses the same graph, lowering and deopt format as Peak, without Peak's inlining and range
//! splitting. The policy travels with the graph.

/// The compilation contract carried by one graph and its compiler job.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum CompilationTier {
    /// Bounded compilation of warm code, Peak following for what stays hot.
    Fast,
    /// The full optimizer and its splitting register allocator.
    #[default]
    Peak,
    /// A WebAssembly body, built from validated code.
    ///
    /// No frame states, hand-backs or JavaScript values, its own passes and the lowering's
    /// WebAssembly convention.
    Wasm,
}

impl CompilationTier {
    /// The most bytecodes a body the Fast compiler takes has.
    ///
    /// A larger body goes straight to Peak, the slow compile. Peak keeps its own limits.
    pub const FAST_BYTECODES: usize = 8192;
    /// The most graph nodes the Fast compiler builds for a body, as [`Self::FAST_BYTECODES`].
    pub const FAST_NODES: usize = 32768;
    /// The most locals a body the Fast compiler takes has.
    pub const FAST_LOCALS: usize = 1024;
    /// The most bytecodes a function's body the Peak compiler takes has.
    ///
    /// A larger body's graph would take hundreds of megabytes. A script's own code, built from a
    /// loop's header, has no such limit.
    pub const PEAK_BYTECODES: usize = 1 << 17;
    /// The most bytecodes a callee the Fast compiler writes out in place has.
    ///
    /// `ROCKJUMPER_JIT_FAST_INLINE=bytecodes,total,depth` says otherwise ([`fast_inline`]).
    pub const FAST_INLINE_BYTECODES: usize = 32;
    /// The most locals a callee the Fast compiler writes out in place has.
    pub const FAST_INLINE_LOCALS: usize = 32;
    /// The bytecodes of callees the Fast compiler inlines into one body, all told.
    pub const FAST_INLINE_TOTAL: usize = 128;
    /// How deep the Fast compiler writes callees out in place.
    pub const FAST_INLINE_DEPTH: usize = 2;

    /// Refuses a graph past the Fast compiler's limits, before it is optimized.
    ///
    /// # Errors
    /// The graph exceeds the Fast compiler's admission limits.
    pub fn check_graph(self, nodes: usize, locals: u32) -> Result<(), crate::Refusal> {
        if self == Self::Fast && (nodes > Self::FAST_NODES || locals as usize > Self::FAST_LOCALS) {
            return Err("past the fast compiler's graph/local limit".into());
        }
        Ok(())
    }
}

/// The fast inlining bounds, or `ROCKJUMPER_JIT_FAST_INLINE=bytecodes,total,depth`, read once.
///
/// As `(bytecodes, total, depth)`, by default [`CompilationTier::FAST_INLINE_BYTECODES`],
/// [`CompilationTier::FAST_INLINE_TOTAL`] and [`CompilationTier::FAST_INLINE_DEPTH`].
#[must_use]
pub fn fast_inline() -> (usize, usize, usize) {
    static HELD: std::sync::OnceLock<(usize, usize, usize)> = std::sync::OnceLock::new();
    *HELD.get_or_init(|| {
        crate::env_text("ROCKJUMPER_JIT_FAST_INLINE")
            .ok()
            .and_then(|held| {
                let mut parts = held.split(',').map(|part| part.trim().parse().ok());
                Some((parts.next()??, parts.next()??, parts.next()??))
            })
            .unwrap_or((
                CompilationTier::FAST_INLINE_BYTECODES,
                CompilationTier::FAST_INLINE_TOTAL,
                CompilationTier::FAST_INLINE_DEPTH,
            ))
    })
}

/// Whether the Fast compiler takes a body of this many bytecodes and locals at all.
#[must_use]
pub fn fast_takes(bytecodes: usize, locals: u32) -> bool {
    bytecodes <= CompilationTier::FAST_BYTECODES && locals as usize <= CompilationTier::FAST_LOCALS
}
