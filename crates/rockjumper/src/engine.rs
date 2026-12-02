// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine, every arena, the stack, and the collector that walks them.
//!
//! Everything the engine owns is a field of [`Engine`] referring to the rest by `u32`, so no
//! `&Object` is held across an allocation. The collector runs only at safepoints, where every live
//! value is on the stack or in a frame, and a native allocating in a loop calls
//! [`Engine::safepoint`] once its temporaries are rooted.

mod census;
mod concurrent;
mod cycle;
mod measure;
mod root_log;
mod verify_heap;

pub(crate) use root_log::RootLog;

mod state;
#[cfg(test)]
use state::MAJOR_EVERY;
#[cfg(any(unix, windows))]
pub(crate) use state::VecWords;
pub(crate) use state::{
    ALLOCATION_GRANULES, COMPILED_BODIES, DeferredSweep, EnumKeys, Frame, FrameStack, GC_PHASES,
    GC_RUN_ORDER, INSTANCES_SIZE, Instance, InstanceCopy, InstanceIndex, Job, KNOWN_SIZE,
    KNOWN_YOUNG_MOST, Known, NativeFrame, OLD_FACTOR, OLD_HEADROOM, OLD_MOST, OLD_OVERHEAD,
    PRIMITIVE_WAYS, PRINTED_INTEGERS, Piece, PrimitiveWay, RESIDENT_PROBE, STACK_BUDGET, Settled,
    Tracer, UNTAGGED, Waiter, YOUNG_FIXED, YOUNG_GARBAGE, YOUNG_LIMIT, YOUNG_PAUSE,
    trace_scope_names,
};
use state::{CYCLE_ROOM, Item, PROMOTE_FIRST, PROMOTE_TEXT_ROOM, Pool};
#[doc(inline)]
pub use state::{Engine, JsResult, RootGuard};
