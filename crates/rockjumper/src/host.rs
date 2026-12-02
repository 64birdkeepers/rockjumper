// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The boundary an embedder sits on, what the host gets to decide.
//!
//! A `&mut Engine` lets the collector run, so a `Value` in a Rust local has no root,
//! [`RootGuard`] holding one within a call and [`Persistent`] beyond it. Every way in checks
//! a value against the engine's heap, refusing another engine's, a dead one or
//! [`ObjectId::NONE`].
//!
//! | Where it starts | What the host gets |
//! |---|---|
//! | [`Api`](crate::Api) | The object operations a program has, as a host calls them |
//! | [`Persistent`] | Values held across turns, strongly or weakly |
//! | [`External`] | Rust data attached to an object, and a finalizer |
//! | [`GlobalProxyKind`] | A global `this` apart from the global object |
//! | [`buffer`] | `ArrayBuffer`s over the host's memory, without a copy |
//! | [`compile_to_cache`] | Compiling once and keeping the answer |
//! | [`ClassSpec`] | Objects of the host's own classes |
//! | [`Graph`] | Copying a value into another heap or a handle-free graph |
//! | [`create_sandbox_realm`] | A realm whose globals the host supplies |
//! | [`OnPause`] | Breakpoints, stepping and a paused frame's scopes |
//! | [`HostExotic`] | Objects whose internal methods the host answers |
//! | [`HeapNode`] | Every live thing and what points at it |
//! | [`LazyMembers`] | Properties made at first access |
//! | [`HostFunctionSpec`] | Rust functions that close over state |
//! | [`Interrupt`] | Stopping a running program from another thread |
//! | [`ModuleLoader`] | Where a module's text comes from |
//! | [`load_requested_modules`] | Module graphs fetched while the program runs |
//! | [`MemoryPressure`] | The heap's limit, outside pressure and idle time |
//! | [`Rejection`] | Unhandled rejections and where a callback came from |
//! | [`RealmHandle`] | Realms that die, and what the host keeps in them |
//! | [`Internals`] | Internal slots and own properties, read without running code |
//! | [`Brand`] | The built-in an object was made as, without an exception |
//! | [`RegExp`] | A regular expression matched from Rust, with no engine |
//! | [`ErrorReport`] | Uncaught exceptions, as a page's `error` event |
//! | [`CodeGenerationHook`] | Building a function from text, and refusing to |
//! | [`TextRef`] | A string's code units out, and a string of given units in |
//! | [`Turn`] | The event loop, taken apart for the host to drive |
//! | [`wasm`] | WebAssembly from bytes the host fetched |
//! | [`wire`] | A cloned graph as structured clone bytes, and back |
//!
//! [`compile_to_cache`]: crate::Engine::compile_to_cache
//! [`create_sandbox_realm`]: crate::Engine::create_sandbox_realm
//! [`load_requested_modules`]: crate::Engine::load_requested_modules
//! [`RootGuard`]: crate::RootGuard
//! [`ObjectId::NONE`]: crate::ObjectId::NONE

pub(crate) mod api;
pub(crate) mod bigint;
pub mod buffer;
pub(crate) mod cache;
pub(crate) mod class;
pub(crate) mod clone;
pub(crate) mod config;
pub(crate) mod context;
pub mod coverage;
pub(crate) mod date;
pub(crate) mod debug;
pub(crate) mod door;
pub(crate) mod exotic;
pub(crate) mod external;
pub(crate) mod global;
pub(crate) mod handle;
pub(crate) mod heap;
pub(crate) mod inspect;
pub(crate) mod interrupt;
pub mod introspect;
pub(crate) mod lazy;
pub(crate) mod loader;
pub(crate) mod loading;
pub(crate) mod locale;
pub(crate) mod members;
pub(crate) mod memory;
pub(crate) mod native;
#[doc(hidden)]
pub mod natives;
pub(crate) mod predict;
pub(crate) mod pristine;
pub mod profile;
pub(crate) mod promise;
pub(crate) mod realm;
pub(crate) mod regexp;
pub(crate) mod report;
pub mod sandbox;
pub(crate) mod script;
pub(crate) mod tasks;
pub(crate) mod text;
pub(crate) mod turn;
pub mod wasm;
pub mod wire;

#[doc(inline)]
pub use crate::builtins::atomics::end_cluster;
#[doc(inline)]
pub use crate::os::class::{
    Class as ThreadClass, Role as ProcessRole, ThreadType, current as thread_class,
    foreground as foreground_process, interactive as interactive_thread_class,
};
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[doc(inline)]
pub use crate::os::random::set_entropy_source;
/// A reading of the monotonic clock, as the timers take and answer it.
///
/// The standard library's where there is a system, the engine's own on `wasm32-unknown-unknown`.
#[doc(inline)]
pub use crate::os::time::Instant;
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[doc(inline)]
pub use crate::os::time::{Clocks, set_clocks};
#[doc(inline)]
pub use crate::wasm::runtime::StoreCounts;
#[doc(inline)]
pub use class::{ClassError, ClassSpec, HostClass, OnHostDeath, SecurityCheck};
#[doc(inline)]
pub use clone::{
    ArrayLayout, CloneMark, CloneRefusal, Graph, HostClone, HostData, Key, Node, WasmModuleBytes,
    WasmSharedMemory,
};
#[doc(inline)]
pub use config::{Config, process_settings_from_env, set_layout_hash_seed};
#[doc(inline)]
pub use debug::{
    CallFrame, Exceptions, OnPause, ParsedScript, Pause, Resume, ScopeKind, ScopeView,
    bytecode_listing, module_bytecode_listing, script_bytecode_listing,
};
#[doc(inline)]
pub use exotic::{Exotic, HostExotic};
#[doc(inline)]
pub use external::{DeferredFinalizer, External, ExternalError, Finalize};
#[doc(inline)]
pub use global::GlobalProxyKind;
#[doc(inline)]
pub use handle::{Handles, Persistent, Weak};
#[doc(inline)]
pub use heap::{
    BYTES, EdgeName, HeapEdge, HeapNode, HeapRoot, HeapStatsInterval, HeapStatsUpdate, NodeKind,
};
#[doc(inline)]
pub use inspect::{Brand, GeneratorState, Internals, TypeTest};
#[cfg(all(target_family = "wasm", target_os = "unknown"))]
#[doc(inline)]
pub use interrupt::set_poll;
#[doc(inline)]
pub use interrupt::{Interrupt, OUT_OF_STEPS, OnInterrupt};
#[doc(inline)]
pub use lazy::{LazyMembers, MakeMember, MakeValue};
#[doc(inline)]
pub use loader::{
    Files, ImportMetaHook, Load, LoadError, LoadTicket, ModuleLoader, Resolution, ResolveTicket,
    Resolved, Source,
};
#[doc(inline)]
pub use memory::{
    BytecodeStorage, CodeMemory, CodeSpace, GcKind, GcRecord, GcStats, HEAP_CEILING, HeapLimit,
    HeapSpaces, HeapUsage, HelperThreads, IncrementalStats, MemoryMeasurement, MemoryPressure,
    OnHeapLimit, Remembered, collector_threads, compiler_threads, helper_idle_timeout,
    helper_threads, set_collector_threads, set_compiler_threads, set_helper_idle_timeout,
    set_helper_trim, set_resident_probe,
};
#[doc(inline)]
pub use native::{
    FastBytes, FastBytesMut, FastCall, FastObject, FastText, FastType, HostCall, HostFunctionSpec,
    RefusingCall, SpecCall, UniformCall,
};
#[doc(inline)]
pub use promise::{OnPromise, OnRejection, PromiseEvent, PromiseEvents, PromiseState, Rejection};
#[doc(inline)]
pub use realm::RealmHandle;
#[doc(inline)]
pub use regexp::{Found, RegExp, RegExpError};
#[doc(inline)]
pub use report::{CleanupScheduler, ErrorReport, OnUncaught, StackTraceHook};
#[doc(inline)]
pub use script::{
    CodeForEval, CodeGeneration, CodeGenerationHook, CodeGenerationWtf8Hook, CodeKind,
};
#[doc(inline)]
pub use tasks::{AgentId, Rank, Task, TaskPriority, TaskRunner, set_task_runner};
#[doc(inline)]
pub use text::{TextError, TextRef};
#[doc(inline)]
pub use turn::Turn;

mod start;
#[doc(inline)]
pub use start::{StartError, missing_cpu_features};
