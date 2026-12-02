// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The store, everything a running module owns, and everything the interpreter asks the engine for.
//!
//! A wasm memory is an `ArrayBuffer`'s bytes in the side table, so `Memory.prototype.buffer` needs
//! no copy. Functions, tables, globals and instances live in flat arrays, and each JavaScript
//! object standing for one holds its index, keeping the two object models apart.

use std::collections::HashMap;
use std::rc::Rc;

use crate::engine::Engine;
use crate::heap::object::ObjectId;
use crate::value::Value;
use rockjumper_jit::layout as contract;

use super::decode::{self, ConstExpr, ConstOp, DataMode, ElemMode};
use super::instr::Code;
use super::types::{
    ExternType, FuncType, GlobalType, Limits, MemType, PAGE_SIZE, TableType, ValType,
};

/// What a wasm program can fail with.
#[derive(Clone, Debug)]
pub(crate) enum Trap {
    Unreachable,
    /// A memory access past the memory's end.
    OutOfBounds,
    /// A table index past the table's end.
    TableOutOfBounds,
    /// An array index past the array's end.
    ArrayOutOfBounds,
    /// A range past the end of a data segment, or of an element segment.
    DataSegmentOutOfBounds,
    ElementSegmentOutOfBounds,
    /// An offset past the end of a string, for the JS string builtins.
    StringOutOfBounds,
    IntegerOverflow,
    DivideByZero,
    RemainderByZero,
    InvalidConversion,
    IndirectCallTypeMismatch,
    UninitializedElement,
    UndefinedElement,
    NullReference,
    /// `ref.cast` on a value that is not of the type.
    CastFailure,
    /// An allocation this host will not make.
    OutOfMemory,
    /// An atomic access that is not on its own boundary.
    Unaligned,
    /// `memory.atomic.wait` on an unshared memory or where blocking is not allowed.
    WaitNotAllowed,
    /// `throw_ref` of a null reference.
    RethrowNull,
    /// `fromCodePoint` of a number past the last code point.
    InvalidCodePoint(u32),
    StackOverflow,
    /// A `WebAssembly.Suspending` import returned, so the promising run stops here.
    ///
    /// Not a failure, the rest is kept for the promise to resume ([`jspi`]).
    ///
    /// [`jspi`]: super::jspi
    Suspend,
    /// A JavaScript exception thrown by a host import, on its way back out through wasm.
    Host(Value),
}

impl Trap {
    /// The message of the `RuntimeError` a trap becomes.
    #[must_use]
    pub(crate) fn message(&self) -> std::borrow::Cow<'static, str> {
        std::borrow::Cow::Borrowed(match self {
            Self::Unreachable => "unreachable",
            Self::OutOfBounds => "memory access out of bounds",
            Self::TableOutOfBounds | Self::UndefinedElement => "table index is out of bounds",
            Self::ArrayOutOfBounds => "array element access out of bounds",
            Self::DataSegmentOutOfBounds => "data segment out of bounds",
            Self::ElementSegmentOutOfBounds => "element segment out of bounds",
            Self::StringOutOfBounds => "string offset out of bounds",
            Self::IntegerOverflow => "divide result unrepresentable",
            Self::DivideByZero => "divide by zero",
            Self::RemainderByZero => "remainder by zero",
            Self::InvalidConversion => "float unrepresentable in integer range",
            Self::IndirectCallTypeMismatch => "function signature mismatch",
            Self::UninitializedElement => "null function",
            Self::NullReference => "dereferencing a null pointer",
            Self::CastFailure => "illegal cast",
            Self::OutOfMemory => "requested new array is too large",
            Self::Unaligned => "operation does not support unaligned accesses",
            Self::WaitNotAllowed => "Atomics.wait cannot be called in this context",
            Self::RethrowNull => "rethrowing null value",
            // An invalid code point, with the number as it became an unsigned one.
            Self::InvalidCodePoint(point) => {
                return std::borrow::Cow::Owned(format!("Invalid code point {point}"));
            }
            Self::StackOverflow => "Maximum call stack size exceeded",
            Self::Suspend => "trying to suspend without WebAssembly.promising",
            Self::Host(_) => "host exception",
        })
    }
}

/// What the WebAssembly store is holding, in one line, for `--dump-counters`.
///
/// `None` for a run that made no module.
#[must_use]
#[expect(
    clippy::print_stderr,
    reason = "a diagnostic switch writes its report to standard error"
)]
pub fn report(engine: &Engine) -> Option<String> {
    use super::collect::Kind;
    let runtime = engine.wasm.as_ref()?;
    let memory: usize = runtime
        .memories
        .iter()
        .map(|held| match engine.internals.get(held.internal as usize) {
            Some(crate::heap::table::Internal::Buffer(buffer)) => buffer.bytes.len(),
            _ => 0,
        })
        .sum();
    let entries: usize = runtime.tables.iter().map(|table| table.entries.len()).sum();
    let lowered: usize = runtime
        .modules
        .iter()
        .map(|module| module.footprint())
        .sum();
    // Which part of it, when something is asking.
    if crate::switches::env("ROCKJUMPER_WASM_FOOTPRINT").is_some() {
        let (mut ops, mut headers, mut rest, mut signatures) = (0usize, 0usize, 0usize, 0usize);
        for module in &runtime.modules {
            for code in &module.codes {
                ops += code.ops.len() * size_of::<super::instr::Op>();
                headers += size_of::<Code>();
                rest += code.jumps.len() * size_of::<super::instr::Jump>()
                    + code.labels.len() * (size_of::<super::instr::Label>() + 16)
                    + code.targets.len() * 4
                    + code.memargs.len() * size_of::<super::instr::MemArg>()
                    + code.consts.len() * 8
                    + code.num_local_types.len() * size_of::<ValType>()
                    + code.branch_labels.len() * 8;
                signatures += (code.signature.params.len() + code.signature.results.len())
                    * size_of::<ValType>();
            }
        }
        eprintln!(
            "  wasm lowered: one Op is {} bytes, one Code is {} bytes; ops {} KB, \
             Code headers {} KB, side tables {} KB, signatures {} KB",
            size_of::<super::instr::Op>(),
            size_of::<Code>(),
            ops / 1024,
            headers / 1024,
            rest / 1024,
            signatures / 1024,
        );
    }
    let asked = super::tier::calls_counted();
    if !asked.is_empty() {
        let listed: Vec<String> = asked
            .iter()
            .map(|(what, times)| format!("{what} × {times}"))
            .collect();
        eprintln!("  wasm asked the engine most: {}", listed.join(", "));
    }
    let ran = super::tier::interpreted();
    if !ran.is_empty() {
        let listed: Vec<String> = ran
            .iter()
            .map(|&(body, times)| format!("body {body} × {times}"))
            .collect();
        eprintln!("  wasm interpreted most: {}", listed.join(", "));
    }
    let held = &runtime.collected;
    let native_modules: usize = held
        .occupied(Kind::Module, runtime.modules.len())
        .map(|at| runtime.modules[at as usize].native_bytes())
        .sum();
    let native_instances: usize = held
        .occupied(Kind::Instance, runtime.instances.len())
        .map(|at| runtime.instances[at as usize].native_bytes())
        .sum();
    Some(format!(
        "wasm: {} modules lowered to {} KB, {} functions, {} instances, {} memories holding {} KB, \
         {} tables of {} entries, {} globals, {} bodies compiled; {} instances and {} modules collected; \
         {} KB outside the heap in modules, {} KB in instances",
        held.live(Kind::Module, runtime.modules.len()),
        lowered / 1024,
        held.live(Kind::Func, runtime.funcs.len()),
        held.live(Kind::Instance, runtime.instances.len()),
        held.live(Kind::Memory, runtime.memories.len()),
        memory / 1024,
        held.live(Kind::Table, runtime.tables.len()),
        entries,
        held.live(Kind::Global, runtime.globals.len()),
        runtime.compiled_bodies,
        held.freed(Kind::Instance),
        held.freed(Kind::Module),
        native_modules / 1024,
        native_instances / 1024,
    ))
}

/// How many entries of each kind the store holds alive, and how many it collected.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StoreCounts {
    /// Modules alive.
    pub modules: usize,
    /// Instances alive.
    pub instances: usize,
    /// Functions, every instance's own, and every host function a module imported.
    pub functions: usize,
    /// Memories.
    pub memories: usize,
    /// Tables.
    pub tables: usize,
    /// Globals.
    pub globals: usize,
    /// Exception tags.
    pub tags: usize,
    /// Exceptions thrown and still held.
    pub exceptions: usize,
    /// Instances the collector has freed, in all.
    pub collected_instances: u64,
    /// Modules the collector has freed, in all.
    pub collected_modules: u64,
    /// Bodies the WebAssembly tier has made machine code for.
    pub compiled: u64,
    /// Records of an instance importing another instance's function, what its crossing is for.
    pub importers: usize,
    /// Crossings made into functions other instances import.
    pub crossings: usize,
    /// Memories holding address space of their own, a guarded one's reservation or a shared
    /// one's bytes.
    pub reservations: usize,
}

/// What the store holds now. All zero for an engine that never made a module.
#[must_use]
pub(crate) fn store_counts(engine: &Engine) -> StoreCounts {
    use super::collect::Kind;
    let Some(runtime) = engine.wasm.as_ref() else {
        return StoreCounts::default();
    };
    let held = &runtime.collected;
    StoreCounts {
        modules: held.live(Kind::Module, runtime.modules.len()),
        instances: held.live(Kind::Instance, runtime.instances.len()),
        functions: held.live(Kind::Func, runtime.funcs.len()),
        memories: held.live(Kind::Memory, runtime.memories.len()),
        tables: held.live(Kind::Table, runtime.tables.len()),
        globals: held.live(Kind::Global, runtime.globals.len()),
        tags: held.live(Kind::Tag, runtime.tags.len()),
        exceptions: held.live(Kind::Exception, runtime.exceptions.len()),
        collected_instances: held.freed(Kind::Instance),
        collected_modules: held.freed(Kind::Module),
        compiled: runtime
            .backend
            .as_ref()
            .map_or(0, |backend| backend.compiled()),
        importers: runtime.importers.values().map(Vec::len).sum(),
        crossings: runtime.crossings.len(),
        reservations: runtime
            .memories
            .iter()
            .filter(|memory| memory.guard.is_some() || memory.shared.is_some())
            .count(),
    }
}

/// Where a memory's bytes are, at an address compiled code can keep.
///
/// `live` is a shared memory's own length, read when an access falls past `len`.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct Span {
    pub base: *mut u8,
    pub len: u64,
    pub live: *const usize,
}

impl Span {
    /// No memory at all.
    pub(crate) const NONE: Self = Self {
        base: std::ptr::null_mut(),
        len: 0,
        live: std::ptr::null(),
    };
}

/// A body's feedback vector, the words its baseline code writes down of its calls (`feedback`).
pub(crate) type Vector = Box<[std::cell::Cell<u32>]>;

/// A decoded, validated and lowered module, shared by every instance of it.
#[derive(Debug)]
pub(crate) struct Compiled {
    /// The lowered module, shared with the compiler pool's threads ([`tier`]).
    ///
    /// [`tier`]: super::tier
    pub lowered: std::sync::Arc<Lowered>,
    /// The options it was compiled with that change its imports, the JS string builtins.
    pub options: super::strings::CompileOptions,
    /// The bytes it was compiled from, what a module sent to another agent is.
    pub wire: std::sync::Arc<[u8]>,
    /// The hash of `wire`, once asked for.
    pub hashed: std::cell::OnceCell<u32>,
    /// Where a streamed module came from, which names its frames in place of the hash, as V8's
    /// `WasmStreaming::SetUrl` names them ([`Engine::set_wasm_streaming_url`]).
    ///
    /// [`Engine::set_wasm_streaming_url`]: crate::Engine::set_wasm_streaming_url
    pub streamed_from: std::cell::OnceCell<Box<str>>,
    /// Each body's machine code, made at its first call and shared by every instance.
    pub(crate) tiered: std::cell::RefCell<Vec<Option<Rc<super::compile::Compiled>>>>,
    /// The direct calls placed in its code, each `bl`'s address by callee.
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) direct_sites: std::cell::RefCell<rustc_hash::FxHashMap<u32, Vec<usize>>>,
    /// What each body's baseline code saw of its calls (`feedback`).
    pub feedback: std::cell::RefCell<Vec<Option<Vector>>>,
    /// What each body has left to spend in baseline code before the optimizing tier.
    ///
    /// `ROCKJUMPER_WASM_OPT=tier`. Calls and loop rounds spend it.
    pub budgets: Box<[std::cell::Cell<i32>]>,
    /// Whether a body's optimized code is being compiled on the pool.
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) tiering: Box<[std::cell::Cell<bool>]>,
}

impl std::ops::Deref for Compiled {
    type Target = Lowered;

    fn deref(&self) -> &Lowered {
        &self.lowered
    }
}

/// What decoding, validating and lowering made of a module, plain data.
///
/// Read by the engine's thread and the compiler pool alike.
#[derive(Debug)]
pub(crate) struct Lowered {
    pub module: decode::Module,
    pub codes: Vec<Code>,
    /// The layout of every type that describes data rather than a function.
    pub layouts: Vec<Option<std::sync::Arc<Layout>>>,
    /// The type index of every function the module can name, imports first.
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) func_types: Vec<u32>,
    /// The canonical identity of every declared type, so a table call compares two `u32`s.
    pub canonical: Vec<u32>,
    /// How many functions it imports, see [`Lowered::imported_funcs`].
    pub imported: u32,
    /// The first `call_ref` site of each body, and their total.
    pub(crate) call_sites: Vec<u32>,
    /// Each memory's `(wide, shared)` and each table's `wide`, by index, imports first.
    pub(crate) memory_kinds: Box<[(bool, bool)]>,
    pub(crate) tables_wide: Box<[bool]>,
    /// Each global's content type and each tag's signature, by index, imports first.
    pub(crate) global_types: Box<[ValType]>,
    pub(crate) tag_types: Box<[u32]>,
    /// Each body's placed code ([`Compiled::tiered`]), zero where none, for direct calls.
    pub placed: Box<[std::sync::atomic::AtomicU64]>,
    /// Whether the optimizing tier took a body or is taking it.
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub hot: Box<[std::sync::atomic::AtomicBool]>,
}

/// One function the store knows, a module's own or one the host lent.
#[derive(Debug)]
pub(crate) struct FuncEntry {
    pub kind: FuncKind,
    pub canonical: u32,
    pub signature: FuncType,
    /// The same signature in the shape a call from JavaScript wants it, worked out once.
    pub crossing: Crossing,
    /// The JavaScript object that stands for it, made the first time somebody asks.
    pub object: ObjectId,
    /// Its index in its instance's function index space, imports first.
    pub index: u32,
    /// One more than the JS string builtin it is ([`strings`]), or zero.
    ///
    /// [`strings`]: super::strings
    pub(crate) builtin: u8,
    /// Whether it is a `WebAssembly.Suspending` import, whose promise suspends the run.
    pub(crate) suspending: bool,
    /// The shape a call from compiled WebAssembly into it takes, for a host function.
    pub(crate) host: HostCall,
}

/// A call from compiled WebAssembly into a host function, its signature read once.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct HostCall {
    /// Each parameter's kind, or zero for one the engine makes a value of.
    pub kinds: [u8; HostCall::MOST],
    pub count: u8,
    /// Whether the short way takes the call, at most [`HostCall::MOST`] parameters.
    pub usable: bool,
}

impl HostCall {
    pub(crate) const MOST: usize = 16;
    pub(crate) const I32: u8 = 1;
    pub(crate) const F32: u8 = 2;
    pub(crate) const F64: u8 = 3;

    pub(crate) fn of(signature: &FuncType) -> Self {
        if signature.params.len() > Self::MOST
            || signature.results.len() > 1
            || !js_compatible(signature)
        {
            return Self::default();
        }
        let mut kinds = [0; Self::MOST];
        for (kind, &held) in kinds.iter_mut().zip(signature.params.iter()) {
            *kind = match held {
                ValType::I32 => Self::I32,
                ValType::F32 => Self::F32,
                ValType::F64 => Self::F64,
                _ => 0,
            };
        }
        Self {
            kinds,
            count: signature.params.len() as u8,
            usable: true,
        }
    }
}

/// A signature a call from JavaScript can take the short way, already unpacked.
///
/// `usable` is false for everything the short way does not cover.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Crossing {
    pub params: [ValType; 8],
    pub count: u8,
    pub result: Option<ValType>,
    pub usable: bool,
}

impl Default for Crossing {
    fn default() -> Self {
        Self {
            params: [ValType::I32; 8],
            count: 0,
            result: None,
            usable: false,
        }
    }
}

impl Crossing {
    /// What a signature allows, or a `Crossing` that says "the long way".
    #[must_use]
    pub(crate) fn of(signature: &FuncType) -> Self {
        let numeric = |kind: &ValType| {
            matches!(
                kind,
                ValType::I32 | ValType::I64 | ValType::F32 | ValType::F64
            )
        };
        if signature.params.len() > 8
            || signature.results.len() > 1
            || !signature.params.iter().all(numeric)
            || !signature.results.iter().all(numeric)
        {
            return Self::default();
        }
        let mut params = [ValType::I32; 8];
        for (slot, &kind) in params.iter_mut().zip(signature.params.iter()) {
            *slot = kind;
        }
        Self {
            params,
            count: signature.params.len() as u8,
            result: signature.results.first().copied(),
            usable: true,
        }
    }
}

#[derive(Clone, Debug)]
pub(crate) enum FuncKind {
    Wasm {
        module: Rc<Compiled>,
        body: u32,
        instance: u32,
    },
    Host {
        callable: Value,
    },
}

/// One instantiation of a module.
#[derive(Debug)]
pub(crate) struct Instance {
    pub module: Rc<Compiled>,
    /// The store index of every function this instance can name, imports first.
    pub(crate) funcs: Vec<u32>,
    /// The same for its tags, which is what a `catch` clause's index means.
    pub tags: Vec<u32>,
    pub tables: Vec<u32>,
    pub memories: Vec<u32>,
    pub globals: Vec<u32>,
    /// What each element segment still holds. `None` once it has been dropped.
    pub(crate) elems: Vec<Option<Vec<Value>>>,
    pub(crate) datas: Vec<Option<Vec<u8>>>,
    /// The exports object, which is what `Instance.prototype.exports` hands back.
    pub exports: ObjectId,
    /// Where the first memory's bytes are, as the tier last saw them.
    ///
    /// Handed to compiled code directly, and boxed so its address survives instances moving.
    pub span: Box<Span>,
    /// Each function's machine code in this instance's index space, where owned and compiled.
    ///
    /// A compiled call is a load and a jump. Null means there is none.
    pub entries: Box<[*const u8]>,
    /// Where each global this instance sees is kept, for two-load access from compiled code.
    pub(crate) global_cells: Box<[*mut u128]>,
    /// Where each table this instance can see is, for a compiled `call_indirect`.
    pub(crate) table_views: Box<[*const TableView]>,
    /// The one argument every compiled body of this instance takes, at a fixed address.
    pub context: Box<super::compile::VmCtx>,
    /// Its `call_ref` caches, one per site, then the hashed ones.
    pub(crate) call_cache: Box<[super::compile::CallCache]>,
}

impl Instance {
    /// Roughly the bytes the instance holds outside the collected heap, its module's not counted.
    ///
    /// Its own copies of the segments, its index spaces and caches, and a store entry for each of
    /// its own functions.
    #[must_use]
    pub(crate) fn native_bytes(&self) -> usize {
        let segments: usize = self
            .elems
            .iter()
            .flatten()
            .map(|elem| elem.capacity() * size_of::<Value>())
            .sum::<usize>()
            + self
                .datas
                .iter()
                .flatten()
                .map(Vec::capacity)
                .sum::<usize>();
        let spaces = 4
            * (self.funcs.capacity()
                + self.tags.capacity()
                + self.tables.capacity()
                + self.memories.capacity()
                + self.globals.capacity());
        let pointers = size_of::<*const u8>()
            * (self.entries.len() + self.global_cells.len() + self.table_views.len());
        let own = self.module.codes.len() * size_of::<FuncEntry>();
        size_of::<Self>()
            + size_of::<Span>()
            + size_of::<super::compile::VmCtx>()
            + size_of_val(&*self.call_cache)
            + segments
            + spaces
            + pointers
            + own
    }
}

/// What turns the value `compileStreaming` was handed into module bytes.
#[derive(Clone, Default)]
pub(crate) struct Streaming(pub Option<Rc<StreamingSource>>);

/// The host's reading of what `compileStreaming` was handed, see [`Streaming`].
pub(crate) type StreamingSource = dyn Fn(&mut Engine, Value) -> crate::JsResult;

impl std::fmt::Debug for Streaming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Streaming").field(&self.0.is_some()).finish()
    }
}

/// One run of wasm, as a stack trace sees it.
#[derive(Debug)]
pub(crate) struct Activation {
    /// How many JavaScript frames were on the stack when the run began.
    pub below: usize,
    /// Where on the machine stack it began.
    pub sp: usize,
    /// An interpreted run's frames, outermost first, published while it is away.
    pub frames: *const super::exec::Frame,
    pub len: usize,
    /// A compiled run's exit, where its innermost body left for the engine (`tier::walk`).
    pub exit: super::compile::Exit,
    /// Whether it is a `WebAssembly.promising` export's run ([`jspi`]).
    ///
    /// Its calls then stay in the interpreter, whose frames are data.
    ///
    /// [`jspi`]: super::jspi
    pub(crate) suspendable: bool,
}

/// What a trap leaves for its error, the frames innermost first and the JavaScript depth.
#[derive(Debug)]
pub(crate) struct Trapped {
    pub below: usize,
    pub frames: Vec<WasmPlace>,
}

/// Where a wasm frame is, which module, which function of it, which instruction.
#[derive(Clone, Debug)]
pub(crate) struct WasmPlace {
    pub module: Rc<Compiled>,
    pub function: u32,
    pub offset: Option<u32>,
}

impl WasmPlace {
    /// A frame of the interpreter's, at the op before `pc`.
    pub(crate) fn of(frame: &super::exec::Frame) -> Self {
        let module = Rc::clone(&frame.module);
        let function = module.imported_funcs() + frame.body;
        let offset = module
            .codes
            .get(frame.body as usize)
            .and_then(|code| code.positions.at(frame.pc.saturating_sub(1)));
        Self {
            module,
            function,
            offset,
        }
    }

    /// A not yet started store function's frame, at its body's beginning.
    pub(crate) fn entry(engine: &Engine, func: u32) -> Option<Self> {
        let FuncKind::Wasm { module, body, .. } = &engine.wasm().funcs.get(func as usize)?.kind
        else {
            return None;
        };
        let offset = module.codes.get(*body as usize).map(|code| code.start);
        Some(Self {
            module: Rc::clone(module),
            function: module.imported_funcs() + body,
            offset,
        })
    }

    /// Records `place` as the innermost frame of a trap beginning now.
    pub(crate) fn trapped_here(self, engine: &mut Engine) {
        let below = engine.frames.len();
        engine.wasm_mut().trapped = Some(Trapped {
            below,
            frames: vec![self],
        });
    }

    /// The module's place, see [`Compiled::url`].
    pub(crate) fn url(&self) -> String {
        self.module.url()
    }

    /// The function's name, from the name section, or none.
    pub(crate) fn name(&self) -> Option<&str> {
        self.module
            .module
            .names
            .funcs
            .get(&self.function)
            .map(String::as_str)
    }
}

/// A memory, an `ArrayBuffer`'s bytes, and what it is allowed to grow to.
#[derive(Debug)]
pub(crate) struct Memory {
    pub kind: MemType,
    pub buffer: ObjectId,
    /// Where the bytes are in the engine's side table.
    pub internal: u32,
    /// The `WebAssembly.Memory` that stands for it, made on first use.
    pub object: ObjectId,
    /// For a shared memory, the bytes every agent holds, which are the memory itself.
    pub shared: Option<crate::heap::shared::SharedBytes>,
    /// For a guarded memory, its address space ([`guard`]), the bytes never moving.
    ///
    /// [`guard`]: super::guard
    pub guard: Option<Rc<super::guard::Reservation>>,
}

/// Where a memory's bytes are, for the interpreter.
///
/// A shared memory's access past the length asks again before it traps.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub base: *mut u8,
    pub len: usize,
    /// Null for an unshared memory, else valid for as long as the window is.
    pub shared: *const crate::heap::shared::SharedCells,
}

impl Window {
    /// Where `width` bytes at `address + offset` start, or `None` when they are not all there.
    #[inline]
    pub(crate) fn place(&self, address: u64, offset: u64, width: u64) -> Option<*mut u8> {
        let at = address.checked_add(offset)?;
        let end = at.checked_add(width)?;
        if end > self.len as u64 && !self.grown_to(end) {
            return None;
        }
        // SAFETY: `at + width` is within the bytes there are, and they start at `base`.
        Some(unsafe { self.base.add(at as usize) })
    }

    /// Whether a shared memory has grown to hold `end` bytes since the window was taken.
    #[cold]
    fn grown_to(&self, end: u64) -> bool {
        // SAFETY: see the field, non-null only while the store's memory holds it.
        !self.shared.is_null() && end <= unsafe { (*self.shared).len() } as u64
    }

    /// Whether the memory is one other agents can see.
    #[inline]
    pub(crate) fn is_shared(&self) -> bool {
        !self.shared.is_null()
    }

    /// Where an atomic access lands, refusing a misaligned one first.
    pub(crate) fn atomic_place(
        &self,
        address: u64,
        offset: u64,
        width: u64,
    ) -> Result<*mut u8, Trap> {
        if !address.wrapping_add(offset).is_multiple_of(width) {
            return Err(Trap::Unaligned);
        }
        self.place(address, offset, width).ok_or(Trap::OutOfBounds)
    }
}

/// `memory.atomic.notify` at `address + offset`, waking up to `count` agents.
pub(crate) fn atomic_notify(
    window: Window,
    address: u64,
    offset: u64,
    count: u32,
) -> Result<u32, Trap> {
    let at = window.atomic_place(address, offset, 4)?;
    if !window.is_shared() {
        return Ok(0);
    }
    // SAFETY: a shared window's memory is held by the store, see `Window::shared`.
    let cells = unsafe { &*window.shared };
    Ok(crate::builtins::atomics::notify_at(
        cells,
        at.addr() - window.base.addr(),
        count,
    ))
}

/// `memory.atomic.wait32` and `wait64`, 0 woken, 1 not equal, 2 timed out.
///
/// A wait that cannot block traps.
pub(crate) fn atomic_wait(
    engine: &Engine,
    window: Window,
    address: u64,
    offset: u64,
    expected: u64,
    timeout: i64,
    width: u64,
) -> Result<u32, Trap> {
    let at = window.atomic_place(address, offset, width)?;
    if !window.is_shared() {
        return Err(Trap::WaitNotAllowed);
    }
    // SAFETY: as `atomic_notify`.
    let cells = unsafe { &*window.shared };
    let expected = if width == 4 {
        expected & 0xffff_ffff
    } else {
        expected
    };
    let answer = crate::builtins::atomics::wait_at(
        engine,
        cells,
        at.addr() - window.base.addr(),
        width as usize,
        expected,
        timeout,
    );
    answer
        .map(|answer| answer as u32)
        .ok_or(Trap::WaitNotAllowed)
}

#[derive(Debug)]
pub(crate) struct Table {
    pub kind: TableType,
    pub entries: Vec<Slot>,
    /// The `WebAssembly.Table` that stands for it, the table object cache.
    pub object: ObjectId,
    /// Where `entries` is and how long, at a fixed address for compiled `call_indirect`.
    pub view: Box<TableView>,
    /// Whether it is in [`Runtime::young_tables`], written since the last collection.
    pub(crate) young: bool,
}

/// A table as compiled code reads it, its slots and how many.
#[repr(C)]
#[derive(Debug)]
pub(crate) struct TableView {
    pub slots: *const Slot,
    pub len: u64,
}

impl Table {
    pub(crate) fn new(kind: TableType, entries: Vec<Slot>) -> Self {
        let mut table = Self {
            kind,
            entries,
            object: ObjectId::NONE,
            view: Box::new(TableView {
                slots: std::ptr::null(),
                len: 0,
            }),
            young: false,
        };
        table.sync();
        table
    }

    /// Tells compiled code where the slots are now.
    pub(crate) fn sync(&mut self) {
        *self.view = TableView {
            slots: self.entries.as_ptr(),
            len: self.entries.len() as u64,
        };
    }
}

/// One table entry, the value and which store function it is.
///
/// The function index sits beside the value, and a slot also caches what a compiled `call_indirect`
/// needs. Instance and type share one word.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub(crate) struct Slot {
    pub value: Value,
    /// Its machine code, null until a call through the shim found it.
    pub code: *const u8,
    /// The instance `code` runs in, `u32::MAX` until then.
    pub instance: u32,
    /// The function's canonical type, `u32::MAX` for none.
    pub canonical: u32,
    /// `u32::MAX` when the value is not a function of this store.
    pub func: u32,
    /// Which body of its module `code` is, for the site's feedback.
    pub body: u32,
    /// The context of the instance `code` runs in, null until set.
    pub context: *mut super::compile::VmCtx,
    /// To the size a slot is indexed by (`compile::slot::SHIFT`).
    pub padding: [u64; 3],
}

impl Slot {
    /// What a value put into a table becomes.
    pub(crate) fn of(engine: &Engine, value: Value) -> Self {
        let func = func_of(engine, value).unwrap_or(u32::MAX);
        // A table can be made before any module, and then there is no store to ask yet.
        let canonical = engine
            .wasm
            .as_ref()
            .and_then(|store| store.funcs.get(func as usize))
            .map_or(u32::MAX, |entry| entry.canonical);
        Self {
            value,
            func,
            canonical,
            code: std::ptr::null(),
            instance: u32::MAX,
            body: u32::MAX,
            context: std::ptr::null_mut(),
            padding: [0; 3],
        }
    }
}

/// What a body's baseline code records of its calls.
///
/// [`TARGETS`]: crate::wasm::runtime::feedback::TARGETS
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) mod feedback {
    use super::super::instr::Op;

    /// How many targets a `call_indirect` site keeps.
    pub(crate) const TARGETS: u32 = 4;

    /// The words one instruction takes.
    pub(crate) const fn words(op: &Op) -> u32 {
        match op {
            Op::Call(_) => 1,
            Op::CallIndirect(_) => 1 + 2 * TARGETS,
            _ => 0,
        }
    }

    /// The words a body's instructions take, its entries' word first.
    pub(crate) fn length(ops: &[Op]) -> u32 {
        1 + ops.iter().map(words).sum::<u32>()
    }
}

/// What the collector reads of a compact cell's type and its references.
#[derive(Debug)]
pub(crate) struct CellRefs {
    pub array: bool,
    pub places: Box<[CellPlace]>,
}

/// How a field lies in a compact cell, at a byte of the aggregate's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum CellPlace {
    /// A reference that can only be an aggregate or null, a four-byte handle.
    Handle(u32),
    /// Any other reference, a value's eight bytes.
    Value(u32),
    /// A number's raw bits, packed as declared.
    Num(u32),
}

impl CellPlace {
    /// The byte it is at.
    #[must_use]
    pub(crate) const fn at(self) -> u32 {
        match self {
            Self::Handle(at) | Self::Value(at) | Self::Num(at) => at,
        }
    }
}

impl CellPlace {
    /// Whether the field is a reference.
    #[must_use]
    pub(crate) const fn is_ref(self) -> bool {
        !matches!(self, Self::Num(_))
    }
}

/// How a struct's or an array's fields are laid out, shared by the type's values.
#[derive(Debug)]
pub(crate) struct Layout {
    /// The canonical number of the type, which is what a cast compares.
    pub canonical: u32,
    /// The declared fields, for their packing and mutability. An array has one.
    pub fields: Box<[super::types::FieldType]>,
    /// Whether this is an array, its fields its elements.
    pub array: bool,
    /// Where each field lies in a compact cell ([`CellPlace`]).
    pub(crate) cell_places: Box<[CellPlace]>,
    pub(crate) cell_bytes: u32,
    /// An array element's size in its run, packed.
    pub width: u32,
}

impl Layout {
    /// Whether an array's elements are references.
    #[must_use]
    pub(crate) fn of_refs(&self) -> bool {
        self.cell_places.first().is_some_and(|place| place.is_ref())
    }
}

/// Where the canonical types' supertypes by depth are now ([`Runtime::display_at`]).
#[derive(Debug)]
pub(crate) struct DisplayAt(pub(crate) *const u32);

impl Default for DisplayAt {
    fn default() -> Self {
        Self(std::ptr::null())
    }
}

/// The layout of struct and array objects per capacity, `u32::MAX` for none yet.
///
/// At a fixed address, since compiled code reads it (`VmCtx`).
#[derive(Debug)]
pub(crate) struct GcShapes(pub(crate) Box<[u32; 256]>);

impl Default for GcShapes {
    fn default() -> Self {
        Self(Box::new([u32::MAX; 256]))
    }
}

/// The layout of an aggregate object with `capacity` slots, made on first use.
pub(crate) fn gc_shape(engine: &mut Engine, capacity: u8) -> crate::heap::shape::ShapeId {
    let raw = engine.wasm().gc_shapes.0[usize::from(capacity)];
    if raw != u32::MAX {
        return crate::heap::shape::ShapeId::from_raw(raw);
    }
    let shape = engine.shapes.fresh_root(
        ObjectId::NONE,
        rockjumper_jit::layout::Capacity::full(capacity),
    );
    engine.wasm_mut().gc_shapes.0[usize::from(capacity)] = shape.raw();
    shape
}

/// A tag, the signature of what an exception thrown with it carries.
///
/// A `catch` matches the tag itself, so the store index is its identity.
#[derive(Debug)]
pub(crate) struct Tag {
    pub signature: FuncType,
    /// The canonical number of its declared type, since tags of other types never match.
    pub canonical: u32,
    /// Whether it was built from a JavaScript descriptor rather than declared by a module.
    ///
    /// A described tag has no module and so no recursion group to be identified by, and the list of
    /// types in the descriptor is all there is to compare, see `same_tag_shape`.
    pub described: bool,
    /// The `WebAssembly.Tag` object that stands for it, made when something asks.
    pub object: ObjectId,
}

/// What a thrown exception carries, its tag and values on their two stacks.
#[derive(Debug)]
pub(crate) struct ExceptionData {
    pub tag: u32,
    pub nums: Vec<u64>,
    pub refs: Vec<Value>,
    /// Where it was made, for `traceStack`, what its `stack` answers.
    pub stack: Value,
}

/// `C`, so the reference sits at a fixed distance from the value (`GLOBAL_REFERENCE`).
#[derive(Debug)]
#[repr(C)]
pub(crate) struct Global {
    pub kind: GlobalType,
    /// The bits of a numeric global, wide enough for a vector.
    pub value: u128,
    /// The reference, for one that holds a reference.
    pub reference: Value,
    /// The `WebAssembly.Global` that stands for it, the global object cache.
    pub object: ObjectId,
    /// Its byte in [`Runtime::written_globals`], set by every reference write.
    pub written: *mut u8,
}

impl Global {
    /// A global not yet in the store, its byte is given when it is added.
    pub(crate) fn new(kind: GlobalType, value: u128, reference: Value) -> Self {
        Self {
            kind,
            value,
            reference,
            object: ObjectId::NONE,
            written: std::ptr::null_mut(),
        }
    }

    /// Writes the reference, and tells the next minor collection.
    pub(crate) fn set_reference(&mut self, reference: Value) {
        self.reference = reference;
        self.note_written();
    }

    /// Gives it the object that stands for it, and tells the next minor collection.
    pub(crate) fn set_object(&mut self, object: ObjectId) {
        self.object = object;
        self.note_written();
    }

    fn note_written(&self) {
        debug_assert!(
            !self.written.is_null(),
            "a global written before the store gave it its byte"
        );
        // SAFETY: the byte `Runtime::add_global` gave it, in a chunk the store keeps for its life.
        unsafe { self.written.write(1) };
    }
}

/// Where a global's reference is, which an instance's cell points at.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) const GLOBAL_REFERENCE: i32 = (std::mem::offset_of!(Global, reference) as isize
    - std::mem::offset_of!(Global, value) as isize) as i32;

/// Where the address of a global's written byte is ([`Global::written`]).
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub(crate) const GLOBAL_WRITTEN: i32 = (std::mem::offset_of!(Global, written) as isize
    - std::mem::offset_of!(Global, value) as isize) as i32;

/// How many globals' bytes a chunk of [`WrittenGlobals`] holds.
const WRITTEN_CHUNK: usize = 4096;

/// A byte per global, set where its reference was written since the last collection.
#[derive(Debug, Default)]
pub(crate) struct WrittenGlobals(Vec<Box<[u8; WRITTEN_CHUNK]>>);

impl WrittenGlobals {
    /// The byte of the global at `index`, its chunk made where there is none yet.
    pub(crate) fn byte(&mut self, index: u32) -> *mut u8 {
        let (chunk, at) = (
            index as usize / WRITTEN_CHUNK,
            index as usize % WRITTEN_CHUNK,
        );
        while self.0.len() <= chunk {
            self.0.push(Box::new([0; WRITTEN_CHUNK]));
        }
        &raw mut self.0[chunk][at]
    }

    /// The globals whose byte is set, by store index.
    pub(crate) fn written(&self) -> impl Iterator<Item = u32> + '_ {
        (0..)
            .zip(self.0.iter().flat_map(|chunk| chunk.iter()))
            .filter(|&(_, &byte)| byte != 0)
            .map(|(index, _)| index)
    }

    /// Every byte cleared, what the collection walked is old.
    pub(crate) fn clear(&mut self) {
        for chunk in &mut self.0 {
            chunk.fill(0);
        }
    }
}

/// What a canonical type describes.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Described {
    Func,
    Struct,
    Array,
}

impl Compiled {
    /// Roughly the bytes the module holds outside the collected heap, as they are now.
    ///
    /// Its bytes, their decoded and lowered form, each body's counts and the machine code made for
    /// it so far, so the figure grows as bodies are compiled.
    #[must_use]
    pub(crate) fn native_bytes(&self) -> usize {
        let decoded = &self.lowered.module;
        let segments: usize = decoded
            .datas
            .iter()
            .map(|data| data.bytes.len())
            .sum::<usize>()
            + decoded
                .customs
                .iter()
                .map(|(name, bytes)| name.len() + bytes.len())
                .sum::<usize>()
            + decoded
                .names
                .funcs
                .values()
                .map(|name| name.len() + 4 + size_of::<String>())
                .sum::<usize>();
        let counts: usize = self
            .feedback
            .borrow()
            .iter()
            .flatten()
            .map(|vector| 4 * vector.len())
            .sum();
        let code: usize = self
            .tiered
            .borrow()
            .iter()
            .flatten()
            .map(|compiled| compiled.len())
            .sum();
        // Per body, its budget, whether it is tiering, hot, placed, its type and its call sites.
        let per_body = self.codes.len() * (4 + 1 + 1 + 8 + 4 + 4);
        size_of::<Self>() + self.wire.len() + self.footprint() + segments + counts + code + per_body
    }

    /// A hash of the module's bytes, naming its frames in a trace.
    ///
    /// `wasm://wasm/16d24f76`, digit for digit, see [`wire_hash`].
    #[must_use]
    pub(crate) fn hash(&self) -> u32 {
        *self.hashed.get_or_init(|| wire_hash(&self.wire))
    }

    /// The module's place in a trace, `wasm://wasm/` and the hash, or where it was streamed from.
    #[must_use]
    pub(crate) fn url(&self) -> String {
        if let Some(url) = self.streamed_from.get() {
            return url.to_string();
        }
        match &self.module.names.module {
            Some(name) => format!("wasm://wasm/{name}-{:08x}", self.hash()),
            None => format!("wasm://wasm/{:08x}", self.hash()),
        }
    }

    /// A value type in the store's terms, type indices replaced by canonical numbers.
    ///
    /// So two modules' types compare, and boundary casts ask the right question.
    #[must_use]
    pub(crate) fn canonical_valtype(&self, kind: ValType) -> ValType {
        match kind {
            ValType::Ref(reference) => ValType::Ref(self.canonical_reftype(reference)),
            other => other,
        }
    }

    /// The same, for a reference type.
    #[must_use]
    pub(crate) fn canonical_reftype(
        &self,
        reference: super::types::RefType,
    ) -> super::types::RefType {
        match reference.heap {
            super::types::HeapType::Concrete(index) => super::types::RefType {
                heap: super::types::HeapType::Concrete(
                    self.canonical
                        .get(index as usize)
                        .copied()
                        .unwrap_or(u32::MAX),
                ),
                ..reference
            },
            _ => reference,
        }
    }

    /// The same, for a signature.
    #[must_use]
    pub(crate) fn canonical_signature(&self, signature: &FuncType) -> FuncType {
        FuncType::new(
            signature
                .params
                .iter()
                .map(|&kind| self.canonical_valtype(kind))
                .collect(),
            signature
                .results
                .iter()
                .map(|&kind| self.canonical_valtype(kind))
                .collect(),
        )
    }

    /// The signature of type `index`, in the store's terms.
    fn store_signature(&self, index: u32) -> FuncType {
        let declared = self
            .module
            .types
            .get(index as usize)
            .and_then(super::types::SubType::as_func)
            .cloned()
            .unwrap_or_default();
        self.canonical_signature(&declared)
    }
}

/// Where each function sits in the tables ([`Runtime::table_slots`]), by table and place.
pub(crate) type TableSlots = rustc_hash::FxHashMap<u32, smallvec::SmallVec<[(u32, u32); 1]>>;

/// Everything wasm owns in one engine.
#[derive(Debug, Default)]
pub(crate) struct Runtime {
    pub(crate) funcs: Vec<FuncEntry>,
    pub instances: Vec<Instance>,
    pub memories: Vec<Memory>,
    pub tables: Vec<Table>,
    /// Every global in the store, each boxed so compiled code may keep its address.
    #[expect(
        clippy::vec_box,
        reason = "a global stays where it is while the list grows, compiled code holds its address"
    )]
    pub globals: Vec<Box<Global>>,
    /// The interpreter's reference stack, kept here so the collector can walk it.
    pub refs: Vec<Value>,
    /// The supertype of every canonical type, `u32::MAX` for none.
    supers: Vec<u32>,
    /// Every canonical type's supertypes by depth, so compiled code casts with one load.
    display: Vec<u32>,
    /// Where [`Runtime::display`] is now, at a fixed address (`VmCtx::display`).
    pub(crate) display_at: Box<DisplayAt>,
    /// Every distinct type, so two of them compare as numbers.
    ///
    /// Identity is structural up to the recursion group a type was declared in.
    pub types: Vec<FuncType>,
    /// What each canonical type describes, which says the hierarchy a reference to it is in.
    pub described: Vec<Described>,
    ids: HashMap<String, u32>,
    /// Unused numeric stacks, kept so a call into wasm does not allocate.
    pub pool: Vec<Vec<u64>>,
    /// Every module a `WebAssembly.Module` object can name.
    pub modules: Vec<Rc<Compiled>>,
    /// Every tag, and every exception that has been made from one.
    pub tags: Vec<Tag>,
    pub exceptions: Vec<ExceptionData>,
    /// The second tier, what has been compiled, and the machine it was compiled for.
    pub tier: Vec<super::tier::Entry>,
    pub backend: Option<Box<super::compile::Backend>>,
    /// The host's way from `compileStreaming`'s argument to module bytes.
    pub streaming: Streaming,
    /// Where the host said the module its reading of a streaming argument makes came from.
    pub streamed_url: Option<Box<str>>,
    /// The interpreter's runs under way, innermost last, for stack traces.
    pub activations: Vec<Activation>,
    /// The frames of the run that trapped last, for the `RuntimeError` made after it.
    pub trapped: Option<Trapped>,
    /// Why a shim could not finish, on its way back out through the machine code.
    pub(crate) tier_trap: Option<Trap>,
    /// How far down the machine stack compiled wasm may go, zero when none runs.
    ///
    /// Interpreted frames are a `Vec` with a count limit. Compiled frames use the machine stack.
    pub(crate) tier_floor: usize,
    /// How many bodies have been compiled, for the report.
    pub(crate) compiled_bodies: u64,
    /// Whether the tier is switched off, the engine's ([`Config::jit`]).
    ///
    /// [`Config::jit`]: crate::host::Config::jit
    pub(crate) no_tier: bool,
    /// Whether the optimizing tier takes a body that spent its budget.
    pub(crate) tier_up: bool,
    /// The baseline code of bodies the optimizing tier took, kept while frames run it.
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub retired: Vec<Rc<super::compile::Compiled>>,
    /// Where each function sits in the tables, by store function, for `tier::finish`.
    pub(crate) table_slots: Option<TableSlots>,
    /// Who imports another instance's function, by store function ([`tier::cross`]).
    ///
    /// [`tier::cross`]: super::tier::cross
    pub(crate) importers: HashMap<u32, Vec<(u32, u32)>>,
    /// A crossing into each function another instance imports (`compile::crossing`), with the
    /// context and the entry it was made for and its length.
    pub(crate) crossings: HashMap<u32, (*const u8, usize, u32, usize)>,
    /// What the collector keeps of the store ([`collect`]).
    ///
    /// [`collect`]: super::collect
    pub(crate) collected: super::collect::Collected,
    /// How many calls into wasm and instantiations are running.
    ///
    /// While any is, the store is a root as a whole.
    pub(crate) running: u32,
    pub(crate) instantiating: u32,
    /// The JS tag, `WebAssembly.JSTag`, made on first use.
    pub(crate) js_tag: Option<u32>,
    /// The layouts struct and array objects are made with, by slot count ([`gc_shape`]).
    pub(crate) gc_shapes: GcShapes,
    /// Every struct and array type the store's modules declared, by canonical number.
    pub(crate) gc_layouts: rustc_hash::FxHashMap<u32, std::sync::Arc<Layout>>,
    /// Where a compact cell's references lie, by its type's canonical number.
    pub(crate) gc_cells: Vec<Option<CellRefs>>,
    /// The wrapper JavaScript was handed for each compact cell, by handle.
    pub(crate) wrappers: rustc_hash::FxHashMap<u32, ObjectId>,
    /// The functions given an object ([`func_value`]), the only ones a major finds by it.
    pub(crate) with_objects: Vec<u32>,
    /// The handles given a wrapper since the last collection, the only ones a minor looks at.
    ///
    /// An older wrapper and its cell are old, marked through minors.
    pub(crate) young_wrappers: Vec<u32>,
    pub(crate) wrapper_class: Option<crate::host::HostClass>,
    /// The runs a `WebAssembly.Suspending` import stopped, each awaiting its promise.
    pub(crate) suspended: Vec<Option<Box<super::jspi::Parked>>>,
    /// The slots of `suspended` a run may be parked in.
    ///
    /// A resumed run's slot is in neither, it is the run's until the run ends.
    pub(crate) suspended_free: Vec<u32>,
    /// What the parked runs hold outside the heap ([`super::jspi::Parked::bytes`]).
    pub(crate) parked_bytes: usize,
    pub(crate) pending: Option<super::jspi::Pending>,
    /// The functions made or given objects since the last marking, for minor collections.
    pub(crate) young_funcs: Vec<u32>,
    /// The tables made or written since the last collection ([`Table::young`]).
    pub(crate) young_tables: Vec<u32>,
    /// The globals written since the last collection ([`WrittenGlobals`]).
    pub(crate) written_globals: WrittenGlobals,
}

impl Runtime {
    /// The bytes of the tables' slots and of the parked runs, which no object counts.
    ///
    /// A dead table's slots are given back when a major collection frees it, a run's when it is
    /// resumed or nothing can resume it.
    pub(crate) fn uncounted_bytes(&self) -> usize {
        self.tables
            .iter()
            .map(|table| table.entries.capacity() * size_of::<Slot>())
            .sum::<usize>()
            + self.parked_bytes
    }

    /// The canonical number of a signature declared on its own, a group of one.
    pub(crate) fn canonicalize(&mut self, signature: &FuncType) -> u32 {
        let key = format!(
            "rec1[{}]",
            render_func(signature, &|index| format!("abs{index}"))
        );
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let id = self.types.len() as u32;
        self.types.push(signature.clone());
        self.described.push(Described::Func);
        self.push_super(u32::MAX);
        self.ids.insert(key, id);
        id
    }

    /// Notes the next canonical type's supertype and its row of supertypes by depth.
    fn push_super(&mut self, parent: u32) {
        let id = self.supers.len() as u32;
        self.supers.push(parent);
        let mut row = [u32::MAX; contract::WASM_DISPLAY];
        if parent != u32::MAX {
            let at = parent as usize * contract::WASM_DISPLAY;
            row.copy_from_slice(&self.display[at..at + contract::WASM_DISPLAY]);
        }
        if let Some(own) = row.iter().position(|&held| held == u32::MAX) {
            row[own] = id;
        }
        self.display.extend_from_slice(&row);
        self.display_at.0 = self.display.as_ptr();
    }

    /// The supertype of canonical type `under`, if it has one.
    pub(crate) fn super_of(&self, under: u32) -> Option<u32> {
        self.supers
            .get(under as usize)
            .copied()
            .filter(|&parent| parent != u32::MAX)
    }

    /// The numbers for a whole recursion group, interned together.
    ///
    /// `resolved` holds the numbers of every type declared before this group, which is what a
    /// reference out of the group is written as.
    pub(crate) fn intern_group(&mut self, group: &super::types::RecGroup, resolved: &[u32]) -> u32 {
        self.canonicalize_group(group, resolved)
    }

    fn canonicalize_group(&mut self, group: &super::types::RecGroup, resolved: &[u32]) -> u32 {
        let first = group.first;
        let count = group.types.len() as u32;
        let name = |index: u32| {
            if index >= first && index < first + count {
                format!("rec{}", index - first)
            } else {
                resolved
                    .get(index as usize)
                    .map_or_else(|| format!("?{index}"), |id| format!("abs{id}"))
            }
        };
        let key = format!(
            "rec{count}[{}]",
            group
                .types
                .iter()
                .map(|entry| render_sub(entry, &name))
                .collect::<Vec<_>>()
                .join(";")
        );
        if let Some(&id) = self.ids.get(&key) {
            return id;
        }
        let base = self.types.len() as u32;
        for entry in &group.types {
            self.types
                .push(entry.as_func().cloned().unwrap_or_default());
            self.described.push(match entry.composite {
                super::types::CompositeType::Func(_) => Described::Func,
                super::types::CompositeType::Struct(_) => Described::Struct,
                super::types::CompositeType::Array(_) => Described::Array,
            });
            // A supertype inside the group is one of these numbers. One outside already has its
            // own. Either way it is written down now, because a cast walks this chain.
            let parent = entry.supers.first().map_or(u32::MAX, |&parent| {
                if parent >= first && parent < first + count {
                    base + (parent - first)
                } else {
                    resolved.get(parent as usize).copied().unwrap_or(u32::MAX)
                }
            });
            self.push_super(parent);
        }
        self.ids.insert(key, base);
        base
    }
}

/// How a type definition is written for the purpose of comparing it with another.
fn render_sub(entry: &super::types::SubType, name: &impl Fn(u32) -> String) -> String {
    let supers = entry
        .supers
        .iter()
        .map(|&index| name(index))
        .collect::<Vec<_>>()
        .join(",");
    let body = match &entry.composite {
        super::types::CompositeType::Func(signature) => {
            format!("f{}", render_func(signature, name))
        }
        super::types::CompositeType::Struct(fields) => format!(
            "s[{}]",
            fields
                .fields
                .iter()
                .map(|field| format!(
                    "{}{}",
                    u8::from(field.mutable),
                    render_storage(field.storage, name)
                ))
                .collect::<Vec<_>>()
                .join(",")
        ),
        super::types::CompositeType::Array(field) => {
            format!(
                "a{}{}",
                u8::from(field.mutable),
                render_storage(field.storage, name)
            )
        }
    };
    format!("{}|{supers}|{body}", u8::from(entry.is_final))
}

fn render_func(signature: &FuncType, name: &impl Fn(u32) -> String) -> String {
    let side = |types: &[ValType]| {
        types
            .iter()
            .map(|kind| render_val(*kind, name))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "({})->({})",
        side(&signature.params),
        side(&signature.results)
    )
}

fn render_storage(storage: super::types::StorageType, name: &impl Fn(u32) -> String) -> String {
    match storage {
        super::types::StorageType::Val(kind) => render_val(kind, name),
        super::types::StorageType::I8 => "i8".into(),
        super::types::StorageType::I16 => "i16".into(),
    }
}

fn render_val(kind: ValType, name: &impl Fn(u32) -> String) -> String {
    match kind {
        ValType::Ref(reference) => {
            let heap = match reference.heap {
                super::types::HeapType::Concrete(index) => name(index),
                other => format!("{other:?}"),
            };
            format!("{}{heap}", u8::from(reference.nullable))
        }
        other => format!("{other:?}"),
    }
}

impl Engine {
    /// The wasm store, made the first time something asks for it.
    ///
    /// Making it is a cold path of its own so that asking for it is a null check and a load. It is
    /// asked for several times per crossing into wasm, and the making happens once in a program.
    #[inline]
    pub(crate) fn wasm_mut(&mut self) -> &mut Runtime {
        if self.wasm.is_none() {
            self.make_wasm_store();
        }
        self.wasm.as_mut().expect("just made")
    }

    #[cold]
    #[inline(never)]
    fn make_wasm_store(&mut self) {
        // What the engine was told, not the process, decides whether its modules compile.
        let mut made = Box::<Runtime>::default();
        made.no_tier = !self.jit.machine_code;
        made.tier_up = self.config.wasm_tier_up;
        self.wasm = Some(made);
    }

    /// The store as it is, which is empty when no module has been made yet.
    #[inline]
    pub(crate) fn wasm(&self) -> &Runtime {
        self.wasm
            .as_deref()
            .expect("the store is made before anything reads it")
    }
}

/// The same, with the JS API's compile options, builtins and string constants.
///
/// # Errors
/// Whatever the bytes got wrong, and a builtin or string import declared with another type.
pub(crate) fn compile_with(
    engine: &mut Engine,
    wire: std::sync::Arc<[u8]>,
    options: super::strings::CompileOptions,
) -> Result<Rc<Compiled>, decode::Error> {
    let bytes = &*wire;
    // Group by group in declaration order, since a group may refer to an earlier one.
    let runtime = engine.wasm_mut();
    let (module, canonical) = decode::module(bytes, &mut |group, resolved| {
        runtime.canonicalize_group(group, resolved)
    })?;
    let codes = super::validate::module(&module, bytes, &canonical)?;
    let layouts: Vec<Option<std::sync::Arc<Layout>>> = module
        .types
        .iter()
        .enumerate()
        .map(|(at, entry)| layout_of(entry, canonical[at], &module.types))
        .collect();
    for layout in layouts.iter().flatten() {
        let runtime = engine.wasm_mut();
        runtime
            .gc_layouts
            .entry(layout.canonical)
            .or_insert_with(|| std::sync::Arc::clone(layout));
        let at = layout.canonical as usize;
        if runtime.gc_cells.len() <= at {
            runtime.gc_cells.resize_with(at + 1, || None);
        }
        let places = layout
            .cell_places
            .iter()
            .copied()
            .filter(|place| !matches!(place, CellPlace::Num(_)))
            .collect();
        runtime.gc_cells[at] = Some(CellRefs {
            array: layout.array,
            places,
        });
    }
    let mut func_types: Vec<u32> = module
        .imports
        .iter()
        .filter_map(|import| match import.kind {
            ExternType::Func(index) => Some(index),
            _ => None,
        })
        .collect();
    let imported = func_types.len() as u32;
    func_types.extend(module.funcs.iter().copied());
    let mut call_sites = Vec::with_capacity(codes.len() + 1);
    let mut sites = 0u32;
    for code in &codes {
        call_sites.push(sites);
        sites += code
            .ops
            .iter()
            .filter(|op| matches!(op, super::instr::Op::CallRef(_)))
            .count() as u32;
    }
    call_sites.push(sites);
    let codes_len = codes.len();
    let budgets: Box<[std::cell::Cell<i32>]> = codes
        .iter()
        .map(|code| std::cell::Cell::new(super::tier::budget_of(code.ops.len())))
        .collect();
    let memory_kinds = module
        .imports
        .iter()
        .filter_map(|import| match &import.kind {
            ExternType::Memory(kind) => Some((kind.limits.wide, kind.limits.shared)),
            _ => None,
        })
        .chain(
            module
                .memories
                .iter()
                .map(|memory| (memory.limits.wide, memory.limits.shared)),
        )
        .collect();
    let tables_wide = module
        .imports
        .iter()
        .filter_map(|import| match &import.kind {
            ExternType::Table(kind) => Some(kind.limits.wide),
            _ => None,
        })
        .chain(module.tables.iter().map(|table| table.kind.limits.wide))
        .collect();
    let global_types = module
        .imports
        .iter()
        .filter_map(|import| match &import.kind {
            ExternType::Global(kind) => Some(kind.content),
            _ => None,
        })
        .chain(module.globals.iter().map(|global| global.kind.content))
        .collect();
    let tag_types = module
        .imports
        .iter()
        .filter_map(|import| match &import.kind {
            ExternType::Tag(kind) => Some(kind.signature),
            _ => None,
        })
        .chain(module.tags.iter().map(|tag| tag.signature))
        .collect();
    let compiled = Compiled {
        lowered: std::sync::Arc::new(Lowered {
            module,
            codes,
            canonical,
            layouts,
            func_types,
            imported,
            call_sites,
            memory_kinds,
            tables_wide,
            global_types,
            tag_types,
            placed: (0..codes_len)
                .map(|_| std::sync::atomic::AtomicU64::new(0))
                .collect(),
            hot: (0..codes_len)
                .map(|_| std::sync::atomic::AtomicBool::new(false))
                .collect(),
        }),
        options,
        wire,
        hashed: std::cell::OnceCell::new(),
        streamed_from: std::cell::OnceCell::new(),
        tiered: std::cell::RefCell::default(),
        direct_sites: std::cell::RefCell::default(),
        feedback: std::cell::RefCell::new(vec![None; codes_len]),
        budgets,
        tiering: vec![std::cell::Cell::new(false); codes_len].into_boxed_slice(),
    };
    check_special_imports(engine, &compiled)?;
    Ok(Rc::new(compiled))
}

/// Checks builtin and imported string imports against the types they would be given.
fn check_special_imports(engine: &mut Engine, compiled: &Compiled) -> Result<(), decode::Error> {
    let options = &compiled.options;
    // Checked once the module is valid, import by import, each refused where its module name
    // begins.
    for (at, import) in compiled.module.imports.iter().enumerate() {
        if options.imported_strings.as_deref() == Some(import.module.as_str()) {
            let fits = match import.kind {
                ExternType::Global(kind) => {
                    !kind.mutable
                        && matches!(kind.content, ValType::Ref(reference) if reference.heap == super::types::HeapType::Extern)
                }
                _ => false,
            };
            if !fits {
                let name = decode::truncated(&import.name);
                let message = format!(
                    "String constant import #{at} \"{name}\" must be an immutable global subtyping externref"
                );
                return Err(decode::Error::new(message, import.at));
            }
        }
        if let ExternType::Func(index) = import.kind
            && options.js_string
            && import.module == super::strings::MODULE
            && let Some(which) = super::strings::named(&import.name)
        {
            // The very signature the builtin has, compared by canonical types.
            let (theirs, _) = super::strings::canonical_type(engine, which);
            if compiled.canonical.get(index as usize).copied() != Some(theirs) {
                let message = format!(
                    "Imported builtin function \"{}\" \"{}\" has incorrect signature",
                    import.module, import.name
                );
                return Err(decode::Error::new(message, import.at));
            }
        }
    }
    Ok(())
}

// What the interpreter asks for

/// Where a memory's bytes are for the interpreter, and its shared memory if any.
pub(crate) fn memory_window(engine: &mut Engine, instance: u32, memory: u32) -> Window {
    if let Some((base, len)) = first_span(engine, instance, memory) {
        return Window {
            base,
            len,
            shared: std::ptr::null(),
        };
    }
    let (base, len) = memory_span(engine, instance, memory);
    let shared =
        shared_memory(engine, instance, memory).map_or(std::ptr::null(), std::sync::Arc::as_ptr);
    Window { base, len, shared }
}

/// The shared memory an instance's memory is, if it is one.
pub(crate) fn shared_memory(
    engine: &Engine,
    instance: u32,
    memory: u32,
) -> Option<&crate::heap::shared::SharedBytes> {
    let index = *engine
        .wasm()
        .instances
        .get(instance as usize)?
        .memories
        .get(memory as usize)?;
    engine.wasm().memories.get(index as usize)?.shared.as_ref()
}

/// Where a memory's bytes are, `(null, 0)` for none.
pub(crate) fn memory_span(engine: &mut Engine, instance: u32, memory: u32) -> (*mut u8, usize) {
    if let Some(span) = first_span(engine, instance, memory) {
        return span;
    }
    let span = memory_span_uncached(engine, instance, memory);
    if memory == 0
        && let Some(held) = engine.wasm_mut().instances.get_mut(instance as usize)
    {
        // Where a shared memory keeps its length does not change. `refresh_spans` writes it.
        held.span.base = span.0;
        held.span.len = span.1 as u64;
        held.context.memory_base = span.0;
    }
    span
}

/// An instance's first unshared memory, as compiled code reads it ([`refresh_spans`]).
fn first_span(engine: &Engine, instance: u32, memory: u32) -> Option<(*mut u8, usize)> {
    let span = &engine.wasm().instances.get(instance as usize)?.span;
    (memory == 0 && span.live.is_null() && !span.base.is_null())
        .then_some((span.base, span.len as usize))
}

/// Where a shared first memory keeps its length, null for an unshared one.
fn live_length(engine: &Engine, instance: u32) -> *const usize {
    shared_memory(engine, instance, 0).map_or(std::ptr::null(), |cells| cells.length_address())
}

/// Points every instance's compiled code at the current interrupt word.
pub(crate) fn refresh_interrupt_words(engine: &mut Engine) {
    let word = engine.interrupt_word();
    if let Some(store) = engine.wasm.as_deref_mut() {
        for instance in &mut store.instances {
            instance.context.interrupt = word;
        }
    }
}

/// Writes down where the first memory is of every instance whose first memory is the store's
/// `memory`.
///
/// Compiled code is handed the span, so it is refreshed after the memory's bytes move or grow.
/// Instances over other memories keep theirs, so a program that makes many instances does not pay
/// for all of them at every growth.
pub(crate) fn refresh_spans(engine: &mut Engine, memory: u32) {
    for instance in 0..engine.wasm().instances.len() as u32 {
        if engine.wasm().instances[instance as usize].memories.first() == Some(&memory) {
            refresh_span(engine, instance);
        }
    }
}

/// Writes down where one instance's first memory is, as an instantiation does for its own.
fn refresh_span(engine: &mut Engine, instance: u32) {
    let span = memory_span_uncached(engine, instance, 0);
    // Atomic accesses need the bytes aligned to the widest access, as every allocator gives.
    assert!(
        span.1 == 0 || span.0.addr().is_multiple_of(16),
        "a wasm memory's bytes must start on a sixteen-byte boundary"
    );
    let live = live_length(engine, instance);
    if let Some(held) = engine.wasm_mut().instances.get_mut(instance as usize) {
        *held.span = Span {
            base: span.0,
            len: span.1 as u64,
            live,
        };
        held.context.memory_base = span.0;
    }
}

/// The same, without writing the answer down.
fn memory_span_uncached(engine: &mut Engine, instance: u32, memory: u32) -> (*mut u8, usize) {
    let Some(&index) = engine
        .wasm()
        .instances
        .get(instance as usize)
        .and_then(|instance| instance.memories.get(memory as usize))
    else {
        return (std::ptr::null_mut(), 0);
    };
    if let Some(cells) = &engine.wasm().memories[index as usize].shared {
        return (cells.base(), cells.len());
    }
    let internal = engine.wasm().memories[index as usize].internal;
    match engine.internals.get_mut(internal as usize) {
        Some(crate::heap::table::Internal::Buffer(buffer)) => {
            buffer.bytes.own_span().unwrap_or((std::ptr::null_mut(), 0))
        }
        _ => (std::ptr::null_mut(), 0),
    }
}

/// How many pages a memory holds.
pub(crate) fn memory_pages(engine: &mut Engine, instance: u32, memory: u32) -> u64 {
    let (_, length) = memory_span(engine, instance, memory);
    length as u64 / PAGE_SIZE
}

/// Grows a memory, answering its old page count, or `-1` where it cannot grow.
pub(crate) fn memory_grow(engine: &mut Engine, instance: u32, memory: u32, by: u64) -> u64 {
    let Some(&index) = engine
        .wasm()
        .instances
        .get(instance as usize)
        .and_then(|instance| instance.memories.get(memory as usize))
    else {
        return u64::from(u32::MAX);
    };
    if let Some(before) = grow_memory(engine, index, by) {
        before
    } else {
        let wide = engine.wasm().memories[index as usize].kind.limits.wide;
        if wide { u64::MAX } else { u64::from(u32::MAX) }
    }
}

/// Grows a memory in the store, by store index.
pub(crate) fn grow_memory(engine: &mut Engine, index: u32, by: u64) -> Option<u64> {
    if let Some(cells) = engine.wasm().memories[index as usize].shared.clone() {
        return grow_shared_memory(engine, index, &cells, by);
    }
    let (internal, limits) = {
        let memory = &engine.wasm().memories[index as usize];
        (memory.internal, memory.kind.limits)
    };
    let before = {
        let Some(crate::heap::table::Internal::Buffer(buffer)) =
            engine.internals.get(internal as usize)
        else {
            return None;
        };
        buffer.bytes.len() as u64 / PAGE_SIZE
    };
    let after = before.checked_add(by)?;
    let most = decode::limits::memory_pages(limits.wide);
    if after > limits.max.unwrap_or(most).min(most) {
        return None;
    }
    let bytes = after.checked_mul(PAGE_SIZE)?;
    if bytes > isize::MAX as u64 {
        return None;
    }
    // The engine's own heap ceiling applies to memory growth.
    let grown = (bytes - before * PAGE_SIZE) as usize;
    if engine.note_bytes(grown).is_err() {
        return None;
    }
    engine.note_wasm_memory(grown);
    let wanted = bytes as usize;
    if let Some(reservation) = engine.wasm().memories[index as usize].guard.clone() {
        return grow_guarded(engine, index, internal, &reservation, wanted).then_some(before);
    }
    let Some(crate::heap::table::Internal::Buffer(buffer)) =
        engine.internals.get_mut(internal as usize)
    else {
        return None;
    };
    // A buffer `toResizableBuffer` made grows where it is, its length is the memory's, by its
    // definition, and a view of it tracks that length.
    if buffer.max_length.is_some() {
        let crate::heap::table::Bytes::Own(held) = &mut buffer.bytes else {
            return None;
        };
        lengthen(held, wanted);
        engine.buffer_changed(internal);
        refresh_spans(engine, index);
        return Some(before);
    }
    let crate::heap::table::Bytes::Own(held) = &mut buffer.bytes else {
        return None;
    };
    // The bytes move to a new `ArrayBuffer`, the old one detached.
    let mut held = std::mem::take(held);
    buffer.detached = true;
    buffer.bytes = crate::heap::table::Bytes::None;
    lengthen(&mut held, wanted);
    engine.buffer_changed(internal);
    let (buffer, fresh) = crate::builtins::wasm::memory_buffer(engine, held, None);
    let memory = &mut engine.wasm_mut().memories[index as usize];
    memory.buffer = buffer;
    memory.internal = fresh;
    // The bytes have almost certainly moved, and compiled code holds the address they were at.
    refresh_spans(engine, index);
    Some(before)
}

/// Grows a guarded memory to `wanted` bytes in place, committing more of its reservation.
fn grow_guarded(
    engine: &mut Engine,
    index: u32,
    internal: u32,
    reservation: &Rc<super::guard::Reservation>,
    wanted: usize,
) -> bool {
    if !reservation.grow_to(wanted) {
        return false;
    }
    let Some(crate::heap::table::Internal::Buffer(buffer)) =
        engine.internals.get_mut(internal as usize)
    else {
        return false;
    };
    if buffer.max_length.is_some() {
        let held = Rc::clone(reservation);
        // SAFETY: the reservation's first `wanted` bytes are committed now, and the closure keeps
        // it until the buffer is finished with them.
        let foreign = unsafe {
            crate::heap::table::Foreign::new(
                reservation.base(),
                wanted,
                Box::new(move |_, _| drop(held)),
            )
        };
        buffer.bytes = crate::heap::table::Bytes::Foreign(foreign);
        engine.buffer_changed(internal);
        refresh_spans(engine, index);
        return true;
    }
    buffer.detached = true;
    buffer.bytes = crate::heap::table::Bytes::None;
    engine.buffer_changed(internal);
    let (buffer, fresh) =
        crate::builtins::wasm::guarded_buffer(engine, reservation, wanted, None, false);
    let memory = &mut engine.wasm_mut().memories[index as usize];
    memory.buffer = buffer;
    memory.internal = fresh;
    refresh_spans(engine, index);
    true
}

/// Lengthens a memory's bytes to `wanted`, the new ones zero, exactly as asked.
fn lengthen(held: &mut Vec<u8>, wanted: usize) {
    let grown = wanted - held.len();
    if wanted > held.capacity() && held.len() < grown {
        let mut fresh = vec![0u8; wanted];
        fresh[..held.len()].copy_from_slice(held);
        *held = fresh;
        return;
    }
    if wanted > held.capacity() {
        held.reserve_exact(grown);
    }
    held.resize(wanted, 0);
}

/// Grows a shared memory in place under its own lock, never moving.
///
/// No buffer is detached, the next `memory.buffer` makes one of the new length.
fn grow_shared_memory(
    engine: &mut Engine,
    index: u32,
    cells: &crate::heap::shared::SharedBytes,
    by: u64,
) -> Option<u64> {
    let bytes = usize::try_from(by.checked_mul(PAGE_SIZE)?).ok()?;
    if engine.note_bytes(bytes).is_err() {
        return None;
    }
    let before = cells.grow_by(bytes)? as u64 / PAGE_SIZE;
    engine.note_wasm_memory(bytes);
    // A growable buffer over the memory follows its length. Its views' windows say so.
    let internal = engine.wasm().memories[index as usize].internal;
    engine.buffer_changed(internal);
    refresh_spans(engine, index);
    Some(before)
}

/// The buffer `memory.buffer` hands back, a new one where a shared memory has grown.
pub(crate) fn current_memory_buffer(engine: &mut Engine, index: u32) -> ObjectId {
    let memory = &engine.wasm().memories[index as usize];
    let (buffer, internal) = (memory.buffer, memory.internal);
    let Some(cells) = memory.shared.clone() else {
        return buffer;
    };
    let stale = matches!(
        engine.internals.get(internal as usize),
        Some(crate::heap::table::Internal::Buffer(held))
            if held.max_length.is_none() && held.bytes.len() != cells.len()
    );
    if !stale {
        return buffer;
    }
    let (buffer, fresh) = crate::builtins::wasm::shared_memory_buffer(engine, cells, false);
    let memory = &mut engine.wasm_mut().memories[index as usize];
    memory.buffer = buffer;
    memory.internal = fresh;
    buffer
}

/// A memory's buffer made fixed-length or resizable, the old one detached.
pub(crate) fn rebuffer_memory(engine: &mut Engine, index: u32, max: Option<usize>) -> ObjectId {
    if let Some(cells) = engine.wasm().memories[index as usize].shared.clone() {
        // A shared buffer is never detached, a buffer of the other kind is made, and stands
        // for the memory from here on.
        let current = current_memory_buffer(engine, index);
        let internal = engine.wasm().memories[index as usize].internal;
        let resizable = engine
            .buffer(internal)
            .is_some_and(|buffer| buffer.max_length.is_some());
        if resizable == max.is_some() {
            return current;
        }
        let (buffer, fresh) =
            crate::builtins::wasm::shared_memory_buffer(engine, cells, max.is_some());
        let memory = &mut engine.wasm_mut().memories[index as usize];
        memory.buffer = buffer;
        memory.internal = fresh;
        return buffer;
    }
    let (old, internal) = {
        let memory = &engine.wasm().memories[index as usize];
        (memory.buffer, memory.internal)
    };
    if let Some(reservation) = engine.wasm().memories[index as usize].guard.clone() {
        let length = match engine.internals.get_mut(internal as usize) {
            Some(crate::heap::table::Internal::Buffer(buffer))
                if buffer.max_length.is_some() != max.is_some() =>
            {
                buffer.detached = true;
                std::mem::take(&mut buffer.bytes).len()
            }
            _ => return old,
        };
        engine.buffer_changed(internal);
        let (buffer, fresh) =
            crate::builtins::wasm::guarded_buffer(engine, &reservation, length, max, false);
        let memory = &mut engine.wasm_mut().memories[index as usize];
        memory.buffer = buffer;
        memory.internal = fresh;
        refresh_spans(engine, index);
        return buffer;
    }
    let held = match engine.internals.get_mut(internal as usize) {
        Some(crate::heap::table::Internal::Buffer(buffer))
            if buffer.max_length.is_some() != max.is_some() =>
        {
            buffer.detached = true;
            match std::mem::take(&mut buffer.bytes) {
                crate::heap::table::Bytes::Own(held) => held,
                _ => Vec::new(),
            }
        }
        _ => return old,
    };
    engine.buffer_changed(internal);
    let (buffer, fresh) = crate::builtins::wasm::memory_buffer(engine, held, max);
    let memory = &mut engine.wasm_mut().memories[index as usize];
    memory.buffer = buffer;
    memory.internal = fresh;
    refresh_spans(engine, index);
    buffer
}

/// `HostResizeArrayBuffer` for a memory's resizable buffer, in whole pages.
///
/// # Errors
/// A `RangeError` for a smaller length, a partial page, or more than the memory may grow to.
pub(crate) fn resize_memory_buffer(
    engine: &mut Engine,
    internal: u32,
    wanted: usize,
) -> crate::JsResult<()> {
    let Some(index) = engine.wasm.as_ref().and_then(|store| {
        store
            .memories
            .iter()
            .position(|memory| memory.internal == internal)
    }) else {
        return engine.throw_type("this buffer belongs to no memory");
    };
    let current = memory_pages_at(engine, index as u32) * PAGE_SIZE;
    let wanted = wanted as u64;
    if wanted < current || !(wanted - current).is_multiple_of(PAGE_SIZE) {
        return Err(engine.range_error("a memory's buffer grows by whole pages"));
    }
    match grow_memory(engine, index as u32, (wanted - current) / PAGE_SIZE) {
        Some(_) => Ok(()),
        None => Err(engine.range_error("cannot grow the memory that far")),
    }
}

/// `memory.fill`.
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
pub(crate) fn memory_fill(
    engine: &mut Engine,
    instance: u32,
    memory: u32,
    at: u64,
    byte: u8,
    length: u64,
) -> Result<(), Trap> {
    if first_span(engine, instance, memory).is_none()
        && let Some(cells) = shared_memory(engine, instance, memory)
    {
        let (Ok(at), Ok(length)) = (usize::try_from(at), usize::try_from(length)) else {
            return Err(Trap::OutOfBounds);
        };
        return if cells.fill(at, length, &[byte]) {
            Ok(())
        } else {
            Err(Trap::OutOfBounds)
        };
    }
    let (pointer, size) = memory_span(engine, instance, memory);
    if at.saturating_add(length) > size as u64 {
        return Err(Trap::OutOfBounds);
    }
    if length == 0 {
        return Ok(());
    }
    // SAFETY: the range was just checked against the span's length.
    unsafe { std::ptr::write_bytes(pointer.add(at as usize), byte, length as usize) };
    Ok(())
}

/// `memory.copy`, which may overlap and must behave as though it did not.
pub(crate) fn memory_copy(
    engine: &mut Engine,
    instance: u32,
    destination_memory: u32,
    source_memory: u32,
    destination: u64,
    source: u64,
    length: u64,
) -> Result<(), Trap> {
    let to = memory_window(engine, instance, destination_memory);
    let from = memory_window(engine, instance, source_memory);
    let (Some(target), Some(origin)) = (
        to.place(destination, 0, length),
        from.place(source, 0, length),
    ) else {
        return Err(Trap::OutOfBounds);
    };
    if length == 0 {
        return Ok(());
    }
    if to.is_shared() || from.is_shared() {
        // SAFETY: both ranges were just checked. Shared bytes are moved atomically, a word at a
        // time, and the move is a `memmove` whether the two are one memory or two.
        unsafe { crate::heap::shared::relaxed_move(target, origin, length as usize) };
        return Ok(());
    }
    // SAFETY: both ranges were just checked, and `copy` is the overlapping form.
    unsafe { std::ptr::copy(origin, target, length as usize) };
    Ok(())
}

/// `memory.init`.
pub(crate) fn memory_init(
    engine: &mut Engine,
    instance: u32,
    memory: u32,
    data: u32,
    destination: u64,
    source: u32,
    length: u32,
) -> Result<(), Trap> {
    let window = memory_window(engine, instance, memory);
    // Read where the instance keeps it, a copy of the whole segment each time being what a loop of
    // small inits paid.
    let bytes = engine.wasm().instances[instance as usize].datas[data as usize]
        .as_deref()
        .unwrap_or_default();
    if u64::from(source).saturating_add(u64::from(length)) > bytes.len() as u64 {
        return Err(Trap::OutOfBounds);
    }
    let Some(target) = window.place(destination, 0, u64::from(length)) else {
        return Err(Trap::OutOfBounds);
    };
    if length == 0 {
        return Ok(());
    }
    let piece = &bytes[source as usize..source as usize + length as usize];
    if window.is_shared() {
        // SAFETY: the range was just checked. Shared bytes are written atomically.
        unsafe { crate::heap::shared::relaxed_store(target, piece) };
        return Ok(());
    }
    // SAFETY: the range was just checked, and the source is a vector of the instance's, apart from
    // every memory.
    unsafe { std::ptr::copy_nonoverlapping(piece.as_ptr(), target, piece.len()) };
    Ok(())
}

pub(crate) fn data_drop(engine: &mut Engine, instance: u32, data: u32) {
    if let Some(held) = engine.wasm_mut().instances[instance as usize]
        .datas
        .get_mut(data as usize)
    {
        *held = None;
    }
}

pub(crate) fn elem_drop(engine: &mut Engine, instance: u32, elem: u32) {
    if let Some(held) = engine.wasm_mut().instances[instance as usize]
        .elems
        .get_mut(elem as usize)
    {
        *held = None;
    }
}

/// The store index of one of an instance's tables.
fn table_index(engine: &Engine, instance: u32, table: u32) -> u32 {
    engine.wasm().instances[instance as usize].tables[table as usize]
}

pub(crate) fn table_get(
    engine: &Engine,
    instance: u32,
    table: u32,
    at: u64,
) -> Result<Value, Trap> {
    let index = table_index(engine, instance, table);
    let entries = &engine.wasm().tables[index as usize].entries;
    match usize::try_from(at).ok().and_then(|at| entries.get(at)) {
        Some(slot) => Ok(slot.value),
        None => Err(Trap::TableOutOfBounds),
    }
}

pub(crate) fn table_set(
    engine: &mut Engine,
    instance: u32,
    table: u32,
    at: u64,
    value: Value,
) -> Result<(), Trap> {
    let index = table_index(engine, instance, table);
    let made = Slot::of(engine, value);
    engine.wasm_mut().table_written(index);
    let entries = &mut engine.wasm_mut().tables[index as usize].entries;
    match usize::try_from(at).ok().and_then(|at| entries.get_mut(at)) {
        Some(slot) => {
            *slot = made;
            Ok(())
        }
        None => Err(Trap::TableOutOfBounds),
    }
}

pub(crate) fn table_size(engine: &Engine, instance: u32, table: u32) -> u64 {
    let index = table_index(engine, instance, table);
    engine.wasm().tables[index as usize].entries.len() as u64
}

/// Grows a table, answering its old length, or `-1` where it cannot grow.
pub(crate) fn table_grow(
    engine: &mut Engine,
    instance: u32,
    table: u32,
    value: Value,
    by: u64,
) -> u64 {
    let index = table_index(engine, instance, table);
    match grow_table(engine, index, value, by) {
        Some(before) => before,
        None if engine.wasm().tables[index as usize].kind.limits.wide => u64::MAX,
        None => u64::from(u32::MAX),
    }
}

impl Runtime {
    /// A table's slots were written, so its slot index goes and a minor walks it.
    pub(crate) fn table_written(&mut self, index: u32) {
        self.table_slots = None;
        let table = &mut self.tables[index as usize];
        if !table.young {
            table.young = true;
            self.young_tables.push(index);
        }
    }
}

/// Grows a table in the store, by store index.
pub(crate) fn grow_table(engine: &mut Engine, index: u32, value: Value, by: u64) -> Option<u64> {
    let made = Slot::of(engine, value);
    let runtime = engine.wasm_mut();
    runtime.table_written(index);
    let table = &mut runtime.tables[index as usize];
    let before = table.entries.len() as u64;
    let after = before.checked_add(by)?;
    let ceiling = table
        .kind
        .limits
        .max
        .unwrap_or(super::types::MAX_TABLE_ENTRIES);
    if after > ceiling || after > decode::limits::table_size() {
        return None;
    }
    table.entries.resize(after as usize, made);
    table.sync();
    // Only a major collection frees a table, so a loop growing fresh ones makes it due.
    engine.note_wasm_unswept(by as usize * size_of::<Slot>(), "Wasm tables");
    Some(before)
}

pub(crate) fn table_fill(
    engine: &mut Engine,
    instance: u32,
    table: u32,
    at: u64,
    value: Value,
    length: u64,
) -> Result<(), Trap> {
    let index = table_index(engine, instance, table);
    let made = Slot::of(engine, value);
    engine.wasm_mut().table_written(index);
    let entries = &mut engine.wasm_mut().tables[index as usize].entries;
    let end = at.saturating_add(length);
    if end > entries.len() as u64 {
        return Err(Trap::TableOutOfBounds);
    }
    for slot in &mut entries[at as usize..end as usize] {
        *slot = made;
    }
    Ok(())
}

pub(crate) fn table_copy(
    engine: &mut Engine,
    instance: u32,
    destination_table: u32,
    source_table: u32,
    destination: u64,
    source: u64,
    length: u64,
) -> Result<(), Trap> {
    let to = table_index(engine, instance, destination_table);
    let from = table_index(engine, instance, source_table);
    let runtime = engine.wasm_mut();
    runtime.table_written(to);
    if destination.saturating_add(length) > runtime.tables[to as usize].entries.len() as u64
        || source.saturating_add(length) > runtime.tables[from as usize].entries.len() as u64
    {
        return Err(Trap::TableOutOfBounds);
    }
    if length == 0 {
        return Ok(());
    }
    if to == from {
        let entries = &mut runtime.tables[to as usize].entries;
        entries.copy_within(
            source as usize..(source + length) as usize,
            destination as usize,
        );
        return Ok(());
    }
    // Whole slots, so the value and the index it stands for can never come apart.
    let taken: Vec<Slot> =
        runtime.tables[from as usize].entries[source as usize..(source + length) as usize].to_vec();
    let entries = &mut runtime.tables[to as usize].entries;
    entries[destination as usize..(destination + length) as usize].copy_from_slice(&taken);
    Ok(())
}

pub(crate) fn table_init(
    engine: &mut Engine,
    instance: u32,
    table: u32,
    elem: u32,
    destination: u64,
    source: u32,
    length: u32,
) -> Result<(), Trap> {
    // The table's bounds first, then the segment's, each its own trap.
    let index = table_index(engine, instance, table);
    engine.wasm_mut().table_written(index);
    if destination.saturating_add(u64::from(length))
        > engine.wasm().tables[index as usize].entries.len() as u64
    {
        return Err(Trap::TableOutOfBounds);
    }
    let held = engine.wasm().instances[instance as usize].elems[elem as usize]
        .as_deref()
        .map_or(0, <[Value]>::len);
    if u64::from(source).saturating_add(u64::from(length)) > held as u64 {
        return Err(Trap::ElementSegmentOutOfBounds);
    }
    // A value at a time from where the instance keeps them, the segment copied whole each time
    // being what a loop of small inits paid.
    for at in 0..length as usize {
        let Some(&item) = engine.wasm().instances[instance as usize].elems[elem as usize]
            .as_deref()
            .and_then(|items| items.get(source as usize + at))
        else {
            return Err(Trap::ElementSegmentOutOfBounds);
        };
        let made = Slot::of(engine, item);
        engine.wasm_mut().tables[index as usize].entries[destination as usize + at] = made;
    }
    Ok(())
}

/// Records in a table's slot where `func` runs, for the next compiled `call_indirect`.
pub(crate) fn note_dispatch(
    engine: &mut Engine,
    instance: u32,
    table: u32,
    element: u32,
    func: u32,
    code: *const u8,
) {
    let index = table_index(engine, instance, table);
    let store = engine.wasm_mut();
    if let Some(slot) = store.tables[index as usize]
        .entries
        .get_mut(element as usize)
        && slot.func == func
    {
        slot.code = code;
        slot.instance = instance;
        if let FuncKind::Wasm {
            body,
            instance: owner,
            ..
        } = store.funcs[func as usize].kind
        {
            slot.body = body;
            // The instance the code runs in, which a call from another instance's code goes to.
            slot.instance = owner;
            slot.context = store
                .tier
                .get(func as usize)
                .map_or(std::ptr::null_mut(), |entry| entry.context);
        }
        // An install of its next code has a slot to rewrite (`tier::finish`).
        if let Some(entry) = store.tier.get_mut(func as usize) {
            entry.pointed = true;
        }
    }
}

/// The store index of the function a reference names, if it names one.
pub(crate) fn func_of(engine: &Engine, value: Value) -> Option<u32> {
    crate::builtins::wasm::exported_index(engine, value)
}

/// The JavaScript object standing for a store function, made on first use.
pub(crate) fn func_value(engine: &mut Engine, func: u32) -> Value {
    let held = engine.wasm().funcs[func as usize].object;
    if held.is_some() {
        return Value::object(held.raw());
    }
    let object = crate::builtins::wasm::make_exported_function(engine, func);
    let store = engine.wasm_mut();
    store.funcs[func as usize].object = object;
    store.young_funcs.push(func);
    store.with_objects.push(func);
    Value::object(object.raw())
}

/// Why an instantiation did not happen.
#[derive(Debug)]
pub(crate) enum Failure {
    /// The imports do not fit the module, `LinkError`.
    Link(String),
    /// The imports object, or what it holds under a module's name, is not one, `TypeError`.
    Type(String),
    /// A memory or a table that cannot be made, `RangeError`.
    Range(String),
    /// A trap while evaluating constant expressions or writing segments, a `RuntimeError`.
    Runtime(String),
    /// The start function trapped.
    Trap(Trap),
    /// JavaScript threw, a getter on the imports object, a `valueOf`.
    Thrown(Value),
}

/// What a constant expression produced, wide enough for a vector.
#[derive(Clone, Copy)]
pub(crate) enum Init {
    Num(u128),
    Ref(Value),
}

/// An import the compile options answer, rather than the imports object.
#[derive(Clone, Copy)]
enum Answered {
    /// A `wasm:js-string` builtin the module was compiled to be given.
    Builtin(u8),
    /// A string constant (`importedStringConstants`), the import's own name.
    Constant,
}

/// Whether the compile options answer an import.
fn answered(compiled: &Compiled, import: &decode::Import) -> Option<Answered> {
    match import.kind {
        ExternType::Global(_)
            if compiled.options.imported_strings.as_deref() == Some(import.module.as_str()) =>
        {
            Some(Answered::Constant)
        }
        ExternType::Func(_)
            if compiled.options.js_string && import.module == super::strings::MODULE =>
        {
            super::strings::named(&import.name).map(Answered::Builtin)
        }
        _ => None,
    }
}

/// Instantiates a compiled module against an imports object.
///
/// # Errors
/// A missing import, an import of the wrong type, or a trap while the segments were being written.
pub(crate) fn instantiate(
    engine: &mut Engine,
    compiled: &Rc<Compiled>,
    imports: Value,
) -> Result<u32, Failure> {
    // Until it is done, the instance and what it has made so far are named only from here
    // (`super::collect`), and what the imports object held only from the root list.
    engine.wasm_mut().instantiating += 1;
    let guard = engine.root(imports);
    let made = instantiate_now(engine, compiled, imports);
    engine.unroot(guard);
    engine.wasm_mut().instantiating -= 1;
    made
}

/// [`instantiate`], once the store knows an instantiation is under way.
fn instantiate_now(
    engine: &mut Engine,
    compiled: &Rc<Compiled>,
    imports: Value,
) -> Result<u32, Failure> {
    let module = &compiled.module;
    let mut instance = Instance {
        module: Rc::clone(compiled),
        funcs: Vec::new(),
        tags: Vec::new(),
        tables: Vec::new(),
        memories: Vec::new(),
        globals: Vec::new(),
        elems: Vec::new(),
        datas: Vec::new(),
        exports: ObjectId::NONE,
        span: Box::new(Span::NONE),
        entries: Box::new([]),
        global_cells: Box::new([]),
        table_views: Box::new([]),
        context: Box::new(super::compile::VmCtx {
            engine: std::ptr::null_mut(),
            entries: std::ptr::null(),
            span: std::ptr::null(),
            globals: std::ptr::null(),
            floor: 0,
            instance: 0,
            padding: 0,
            interrupt: engine.interrupt_word(),
            exit: super::compile::Exit::default(),
            tables: std::ptr::null(),
            objects: engine.objects.base(),
            display: &raw const engine.wasm().display_at.0,
            call_cache: std::ptr::null_mut(),
            budgets: compiled.budgets.as_ptr(),
            caught: 0,
            aggregates: std::ptr::null(),
            first_table: std::ptr::null(),
            memory_base: std::ptr::null_mut(),
        }),
        call_cache: {
            // The entries by the reference only where some body calls one.
            let sites = *compiled.call_sites.last().unwrap_or(&0) as usize;
            let hashed = if sites > 0 {
                super::compile::cache::HASHED
            } else {
                0
            };
            vec![super::compile::CallCache::default(); sites + hashed].into_boxed_slice()
        },
    };
    instance.context.call_cache = instance.call_cache.as_mut_ptr();

    // Every import is looked up before any is checked, memories first.
    let resolved = sanitize(engine, compiled, imports)?;
    for (index, import) in module.imports.iter().enumerate() {
        if let (ExternType::Memory(kind), Some(value)) = (&import.kind, resolved[index]) {
            instance
                .memories
                .push(memory_import(engine, index, import, kind.limits, value)?);
        }
    }
    for (index, import) in module.imports.iter().enumerate() {
        let value = match (resolved[index], answered(compiled, import)) {
            (Some(value), _) => value,
            // A builtin the module asked for, and not what the imports object holds under its name.
            (None, Some(Answered::Builtin(which))) => {
                let (canonical, signature) = super::strings::canonical_type(engine, which);
                let index = instance.funcs.len() as u32;
                let func = engine.wasm_mut().add_func(FuncEntry {
                    kind: FuncKind::Host {
                        callable: Value::UNDEFINED,
                    },
                    canonical,
                    crossing: Crossing::default(),
                    signature,
                    object: ObjectId::NONE,
                    index,
                    builtin: which + 1,
                    suspending: false,
                    host: HostCall::default(),
                });
                instance.funcs.push(func);
                continue;
            }
            // A string constant, the import's own name, as an immutable `(ref extern)`.
            (None, _) => {
                let value = engine.string_value(&import.name);
                let kind = GlobalType {
                    content: ValType::Ref(super::types::RefType {
                        nullable: false,
                        heap: super::types::HeapType::Extern,
                    }),
                    mutable: false,
                };
                instance
                    .globals
                    .push(new_global(engine, kind, Init::Ref(value)));
                continue;
            }
        };
        match import.kind {
            ExternType::Func(type_index) => {
                let position = instance.funcs.len() as u32;
                instance.funcs.push(function_import(
                    engine,
                    compiled,
                    (index, import),
                    type_index,
                    value,
                    position,
                )?);
            }
            ExternType::Table(kind) => instance.tables.push(table_import(
                engine,
                compiled,
                (index, import),
                kind,
                value,
            )?),
            ExternType::Global(kind) => instance.globals.push(global_import(
                engine,
                compiled,
                (index, import),
                kind,
                value,
            )?),
            ExternType::Tag(kind) => instance.tags.push(tag_import(
                engine,
                compiled,
                (index, import),
                kind.signature,
                value,
            )?),
            ExternType::Memory(_) => {}
        }
    }

    for memory in &module.memories {
        #[expect(
            clippy::map_err_ignore,
            reason = "the RangeError carries its own message for a memory that cannot be made"
        )]
        let index = new_memory(engine, *memory).map_err(|_| {
            Failure::Range("Out of memory: Cannot allocate Wasm memory for new instance".into())
        })?;
        instance.memories.push(index);
    }
    // The cage of the module's structs and arrays, before an initializer makes the first, and
    // compiled code reads its base from the context.
    if compiled.layouts.iter().any(Option::is_some) {
        let cells = engine.make_aggregates().ok_or_else(|| {
            Failure::Range(
                "Out of memory: Cannot allocate Wasm structs and arrays for new instance".into(),
            )
        })?;
        instance.context.aggregates = cells.cage_base() as *const u8;
    }
    // The tags this module defines. A tag is its own identity, so each definition makes one, and
    // what it carries is in the store's terms, which a value from another module is checked in.
    for tag in &module.tags {
        let signature = compiled.store_signature(tag.signature);
        let canonical = compiled
            .canonical
            .get(tag.signature as usize)
            .copied()
            .unwrap_or(u32::MAX);
        let index = new_tag_with(engine, signature, canonical);
        instance.tags.push(index);
    }

    // The instance gets its slot now, because a function entry has to name it, and the functions
    // have to exist before a global's initializer, which may be `ref.func` of one of them.
    let self_index = engine.wasm_mut().add_instance(instance);
    // Its record and a function entry each, which only a major collection frees.
    engine.note_wasm_unswept(1024 + 128 * module.funcs.len(), "Wasm instances");
    for (at, &type_index) in module.funcs.iter().enumerate() {
        let signature = compiled.store_signature(type_index);
        let canonical = compiled
            .canonical
            .get(type_index as usize)
            .copied()
            .unwrap_or(u32::MAX);
        let index = engine.wasm().instances[self_index as usize].funcs.len() as u32;
        let entry = FuncEntry {
            kind: FuncKind::Wasm {
                module: Rc::clone(compiled),
                body: at as u32,
                instance: self_index,
            },
            canonical,
            crossing: Crossing::of(&signature),
            signature,
            object: ObjectId::NONE,
            index,
            builtin: 0,
            suspending: false,
            host: HostCall::default(),
        };
        let runtime = engine.wasm_mut();
        let func = runtime.add_func(entry);
        runtime.instances[self_index as usize].funcs.push(func);
    }
    {
        // One entry per callable function, null until compiled, made before the segments.
        let held = &mut engine.wasm_mut().instances[self_index as usize];
        held.entries = vec![std::ptr::null(); held.funcs.len()].into_boxed_slice();
        held.context.entries = held.entries.as_ptr();
        held.context.span = std::ptr::from_ref(&*held.span);
        held.context.instance = self_index;
        // Its imports of another instance's functions, called straight where the callee has code.
        let imported: Vec<(u32, u32)> = held.funcs[..module.imported_funcs.len()]
            .iter()
            .enumerate()
            .map(|(slot, &func)| (slot as u32, func))
            .collect();
        let runtime = engine.wasm_mut();
        for (slot, func) in imported {
            if matches!(runtime.funcs[func as usize].kind, FuncKind::Wasm { instance, .. } if instance != self_index)
            {
                runtime
                    .importers
                    .entry(func)
                    .or_default()
                    .push((self_index, slot));
                super::tier::cross(runtime, func);
            }
        }
    }

    for global in &module.globals {
        let value = eval_in(engine, self_index, &global.init)?;
        let kind = GlobalType {
            content: compiled.canonical_valtype(global.kind.content),
            mutable: global.kind.mutable,
        };
        let index = new_global(engine, kind, value);
        engine.wasm_mut().instances[self_index as usize]
            .globals
            .push(index);
    }
    // Then the tables, whose initializer may read a global this module just made.
    for table in &module.tables {
        let initial = match &table.init {
            Some(expr) => match eval_in(engine, self_index, expr)? {
                Init::Ref(value) => value,
                Init::Num(_) => Value::NULL,
            },
            None => Value::NULL,
        };
        let kind = TableType {
            element: compiled.canonical_reftype(table.kind.element),
            limits: table.kind.limits,
        };
        #[expect(clippy::map_err_ignore, reason = "the RangeError carries its own message for a table larger than the limit")]
        let index = new_table(engine, kind, initial).map_err(|_| {
            Failure::Range(format!(
                "initial table size ({} elements) is larger than implementation limit ({} elements)",
                table.kind.limits.min,
                decode::limits::table_size()
            ))
        })?;
        engine.wasm_mut().instances[self_index as usize]
            .tables
            .push(index);
    }
    {
        // Where the tables are, for compiled code, each table's view stays where it is however its
        // slots move.
        let runtime = engine.wasm_mut();
        let views: Vec<*const TableView> = runtime.instances[self_index as usize]
            .tables
            .iter()
            .map(|&index| std::ptr::from_ref(&*runtime.tables[index as usize].view))
            .collect();
        let held = &mut runtime.instances[self_index as usize];
        held.context.first_table = views.first().copied().unwrap_or(std::ptr::null());
        held.table_views = views.into_boxed_slice();
        held.context.tables = held.table_views.as_ptr();
    }

    let mut elems: Vec<Option<Vec<Value>>> = Vec::with_capacity(module.elems.len());
    for elem in &module.elems {
        let mut items = Vec::with_capacity(elem.items.len());
        for item in &elem.items {
            let value = match eval_in(engine, self_index, item)? {
                Init::Ref(value) => value,
                Init::Num(_) => Value::NULL,
            };
            items.push(value);
        }
        // A declarative segment exists only to make its functions referenceable and holds nothing.
        elems.push(match elem.mode {
            ElemMode::Declarative => None,
            _ => Some(items),
        });
    }
    let datas: Vec<Option<Vec<u8>>> = module
        .datas
        .iter()
        .map(|data| Some(data.bytes.clone()))
        .collect();
    {
        let runtime = engine.wasm_mut();
        runtime.instances[self_index as usize].elems = elems;
        runtime.instances[self_index as usize].datas = datas;
    }

    // Active segments are written in order, and the first that does not fit ends the instantiation.
    for (at, elem) in module.elems.iter().enumerate() {
        if let ElemMode::Active { table, offset } = &elem.mode {
            let Init::Num(start) = eval_in(engine, self_index, offset)? else {
                return Err(Failure::Runtime(Trap::TableOutOfBounds.message().into()));
            };
            let length = engine.wasm().instances[self_index as usize].elems[at]
                .as_ref()
                .map_or(0, Vec::len) as u32;
            table_init(
                engine,
                self_index,
                *table,
                at as u32,
                start as u64,
                0,
                length,
            )
            .map_err(|trap| Failure::Runtime(trap.message().into()))?;
            engine.wasm_mut().instances[self_index as usize].elems[at] = None;
        } else if matches!(elem.mode, ElemMode::Declarative) {
            engine.wasm_mut().instances[self_index as usize].elems[at] = None;
        }
    }
    for (at, data) in module.datas.iter().enumerate() {
        if let DataMode::Active { memory, offset } = &data.mode {
            let Init::Num(start) = eval_in(engine, self_index, offset)? else {
                return Err(Failure::Runtime(
                    Trap::DataSegmentOutOfBounds.message().into(),
                ));
            };
            let length = data.bytes.len() as u32;
            let size = memory_span(engine, self_index, *memory).1;
            if (start as u64).saturating_add(u64::from(length)) > size as u64 {
                return Err(Failure::Runtime(format!(
                    "data segment {at} is out of bounds (offset {}, length {length}, memory size {size})",
                    start as u64
                )));
            }
            memory_init(
                engine,
                self_index,
                *memory,
                at as u32,
                start as u64,
                0,
                length,
            )
            .map_err(|trap| Failure::Runtime(trap.message().into()))?;
            engine.wasm_mut().instances[self_index as usize].datas[at] = None;
        }
    }

    let exports = crate::builtins::wasm::make_exports(engine, self_index);
    {
        // Where this instance's globals are. Last, because a global imported from a module
        // instantiated later would not be there yet, and there is no such thing.
        let runtime = engine.wasm_mut();
        let wanted: Vec<u32> = runtime.instances[self_index as usize].globals.clone();
        let cells: Vec<*mut u128> = wanted
            .iter()
            .map(|&index| std::ptr::from_mut(&mut runtime.globals[index as usize].value))
            .collect();
        let held = &mut runtime.instances[self_index as usize];
        held.exports = exports;
        held.global_cells = cells.into_boxed_slice();
        held.context.globals = held.global_cells.as_ptr();
    }
    // The data segments are in. From here the instance can run, so compiled code must be handed
    // the address the bytes are at.
    refresh_span(engine, self_index);

    if let Some(start) = module.start {
        let func = engine.wasm().instances[self_index as usize].funcs[start as usize];
        call(engine, func, &[]).map_err(Failure::Trap)?;
    }
    Ok(self_index)
}

/// What each import resolves to, before any is checked.
///
/// `None` where the compile options answer it.
fn sanitize(
    engine: &mut Engine,
    compiled: &Compiled,
    imports: Value,
) -> Result<Vec<Option<Value>>, Failure> {
    let module = &compiled.module;
    let mut resolved = Vec::with_capacity(module.imports.len());
    for (index, import) in module.imports.iter().enumerate() {
        if answered(compiled, import).is_some() {
            resolved.push(None);
            continue;
        }
        let Some(object) = imports.as_object() else {
            return Err(Failure::Type(
                "Imports argument must be present and must be an object".into(),
            ));
        };
        let value = lookup(engine, object, index, import)?;
        let _ = engine.root(value);
        resolved.push(Some(value));
    }
    Ok(resolved)
}

/// `imports[module][name]`.
fn lookup(
    engine: &mut Engine,
    imports: ObjectId,
    index: usize,
    import: &decode::Import,
) -> Result<Value, Failure> {
    let key = crate::builtins::wasm::text_key(engine, &import.module);
    let namespace = engine.get(imports, key).map_err(Failure::Thrown)?;
    let Some(object) = namespace.as_object() else {
        return Err(Failure::Type(format!(
            "Import #{index} \"{}\": module is not an object or function",
            import.module
        )));
    };
    // A getter may have made it, and making the next key may collect.
    let guard = engine.root(namespace);
    let key = crate::builtins::wasm::text_key(engine, &import.name);
    let value = engine.get(object, key).map_err(Failure::Thrown);
    engine.unroot(guard);
    value
}

/// An import as a message names it, `Import #2 "env" "memory"`.
fn import_name((index, import): (usize, &decode::Import)) -> String {
    format!("Import #{index} \"{}\" \"{}\"", import.module, import.name)
}

/// An address type as a message names it.
const fn address_name(wide: bool) -> &'static str {
    if wide { "i64" } else { "i32" }
}

/// A memory import, checked against the module's demands.
fn memory_import(
    engine: &Engine,
    index: usize,
    import: &decode::Import,
    wanted: Limits,
    value: Value,
) -> Result<u32, Failure> {
    let name = || import_name((index, import));
    let Some(memory) = memory_of(engine, value) else {
        return Err(Failure::Link(format!(
            "{}: memory import must be a WebAssembly.Memory object",
            name()
        )));
    };
    let theirs = engine.wasm().memories[memory as usize].kind.limits;
    if theirs.wide != wanted.wide {
        return Err(Failure::Link(format!(
            "cannot import {} memory as {}",
            address_name(theirs.wide),
            address_name(wanted.wide)
        )));
    }
    let pages = memory_pages_at(engine, memory);
    if pages < wanted.min {
        return Err(Failure::Link(format!(
            "{}: memory import has {pages} pages which is smaller than the declared initial of {}",
            name(),
            wanted.min
        )));
    }
    if let Some(most) = wanted.max {
        match theirs.max {
            // The maximum the memory does not have, its -1, is printed as an unsigned number.
            None => {
                return Err(Failure::Link(format!(
                    "{}: memory import has no maximum limit, expected at most {}",
                    name(),
                    u32::MAX
                )));
            }
            Some(held) if held > most => {
                return Err(Failure::Link(format!(
                    "{}: memory import has a larger maximum size {held} than the module's declared maximum {most}",
                    name()
                )));
            }
            Some(_) => {}
        }
    }
    if theirs.shared != wanted.shared {
        return Err(Failure::Link(format!(
            "{}: mismatch in shared state of memory, declared = {}, imported = {}",
            name(),
            u8::from(wanted.shared),
            u8::from(theirs.shared)
        )));
    }
    Ok(memory)
}

/// A function import, anything callable.
fn function_import(
    engine: &mut Engine,
    compiled: &Compiled,
    import: (usize, &decode::Import),
    type_index: u32,
    value: Value,
    position: u32,
) -> Result<u32, Failure> {
    // A `WebAssembly.Suspending` object is what its function is, as an import that may suspend.
    let (value, suspending) = match crate::builtins::wasm::suspending_function(engine, value) {
        Some(wrapped) => (wrapped, true),
        None => (value, false),
    };
    if !engine.is_callable(value) {
        return Err(Failure::Link(format!(
            "{}: function import requires a callable",
            import_name(import)
        )));
    }
    let wanted = compiled
        .canonical
        .get(type_index as usize)
        .copied()
        .unwrap_or(u32::MAX);
    if let Some(existing) = func_of(engine, value) {
        let theirs = engine.wasm().funcs[existing as usize].canonical;
        if !descends(engine, theirs, wanted) {
            return Err(Failure::Link(format!(
                "{}: imported function does not match the expected type",
                import_name(import)
            )));
        }
        Ok(existing)
    } else {
        let signature = compiled.store_signature(type_index);
        let known = if suspending {
            0
        } else {
            super::known::recognize(engine, value, &signature)
        };
        let func = host_func_with(engine, value, signature, wanted, position);
        let entry = &mut engine.wasm_mut().funcs[func as usize];
        entry.suspending = suspending;
        entry.builtin = known;
        Ok(func)
    }
}

/// A table import, of exactly the element type.
fn table_import(
    engine: &Engine,
    compiled: &Compiled,
    import: (usize, &decode::Import),
    kind: TableType,
    value: Value,
) -> Result<u32, Failure> {
    let index = import.0;
    let Some(table) = table_of(engine, value) else {
        return Err(Failure::Link(format!(
            "{}: table import requires a WebAssembly.Table",
            import_name(import)
        )));
    };
    let (theirs, size) = {
        let held = &engine.wasm().tables[table as usize];
        (held.kind, held.entries.len() as u64)
    };
    if size < kind.limits.min {
        return Err(Failure::Link(format!(
            "table import {index} is smaller than initial {}, got {size}",
            kind.limits.min
        )));
    }
    if let Some(most) = kind.limits.max {
        match theirs.limits.max {
            None => {
                return Err(Failure::Link(format!(
                    "table import {index} has no maximum length; required: {most}"
                )));
            }
            // The larger maximum in hexadecimal.
            Some(held) if held > most => {
                return Err(Failure::Link(format!(
                    "table import {index} has a larger maximum size {held:x} than the module's declared maximum {most}"
                )));
            }
            Some(_) => {}
        }
    }
    if theirs.limits.wide != kind.limits.wide {
        return Err(Failure::Link(format!(
            "cannot import {} table as {}",
            address_name(theirs.limits.wide),
            address_name(kind.limits.wide)
        )));
    }
    if theirs.element != compiled.canonical_reftype(kind.element) {
        return Err(Failure::Link(format!(
            "{}: imported table does not match the expected type",
            import_name(import)
        )));
    }
    Ok(table)
}

/// A global import, a mutable one of exactly the type.
fn global_import(
    engine: &mut Engine,
    compiled: &Compiled,
    import: (usize, &decode::Import),
    kind: GlobalType,
    value: Value,
) -> Result<u32, Failure> {
    let content = compiled.canonical_valtype(kind.content);
    let held = global_of(engine, value);
    if content == ValType::V128 && held.is_none() {
        return Err(Failure::Link(format!(
            "{}: global import of type v128 must be a WebAssembly.Global",
            import_name(import)
        )));
    }
    if let Some(global) = held {
        let theirs = engine.wasm().globals[global as usize].kind;
        if theirs.mutable != kind.mutable {
            return Err(Failure::Link(format!(
                "{}: imported global does not match the expected mutability",
                import_name(import)
            )));
        }
        let fits = if kind.mutable {
            theirs.content == content
        } else {
            store_matches(engine, theirs.content, content)
        };
        if !fits {
            return Err(Failure::Link(format!(
                "{}: imported global does not match the expected type",
                import_name(import)
            )));
        }
        return Ok(global);
    }
    if kind.mutable {
        return Err(Failure::Link(format!(
            "{}: imported mutable global must be a WebAssembly.Global object",
            import_name(import)
        )));
    }
    let made = match content {
        ValType::Ref(reference) => match js_to_wasm_object(engine, value, reference) {
            Ok(held) => Init::Ref(held),
            Err(why) => return Err(Failure::Link(format!("{}: {why}", import_name(import)))),
        },
        ValType::I32 if value.is_number() => {
            Init::Num(u128::from(to_i32(value.as_number()) as u32))
        }
        ValType::F32 if value.is_number() => {
            Init::Num(u128::from((value.as_number() as f32).to_bits()))
        }
        ValType::F64 if value.is_number() => Init::Num(u128::from(value.as_number().to_bits())),
        ValType::I64 if value.is_bigint() => {
            let big = engine.to_bigint(value).map_err(Failure::Thrown)?;
            Init::Num(u128::from(low64(&big)))
        }
        _ => {
            return Err(Failure::Link(format!(
                "{}: global import must be a number, valid Wasm reference, or WebAssembly.Global object",
                import_name(import)
            )));
        }
    };
    Ok(new_global(
        engine,
        GlobalType {
            content,
            mutable: false,
        },
        made,
    ))
}

/// A tag import, a `WebAssembly.Tag` of the type the module declares.
fn tag_import(
    engine: &Engine,
    compiled: &Compiled,
    import: (usize, &decode::Import),
    signature: u32,
    value: Value,
) -> Result<u32, Failure> {
    let Some(tag) = tag_of(engine, value) else {
        return Err(Failure::Link(format!(
            "{}: tag import requires a WebAssembly.Tag",
            import_name(import)
        )));
    };
    let declared = compiled
        .module
        .types
        .get(signature as usize)
        .and_then(super::types::SubType::as_func)
        .cloned()
        .unwrap_or_default();
    let wanted = compiled
        .canonical
        .get(signature as usize)
        .copied()
        .unwrap_or(u32::MAX);
    let held = &engine.wasm().tags[tag as usize];
    if held.canonical != wanted && !(held.described && same_tag_shape(&held.signature, &declared)) {
        return Err(Failure::Link(format!(
            "{}: imported tag does not match the expected type",
            import_name(import)
        )));
    }
    Ok(tag)
}

/// Whether two tag types describe the same exception, for a tag JavaScript made.
///
/// Module types are the same only where their whole recursion groups are.
fn same_tag_shape(held: &FuncType, wanted: &FuncType) -> bool {
    let nameable = |kind: &ValType| match kind {
        ValType::Ref(reference) => !matches!(reference.heap, super::types::HeapType::Concrete(_)),
        _ => true,
    };
    held.results.is_empty()
        && wanted.results.is_empty()
        && held.params.len() == wanted.params.len()
        && held.params.iter().all(nameable)
        && wanted.params.iter().all(nameable)
        && held
            .params
            .iter()
            .zip(wanted.params.iter())
            .all(|(a, b)| a == b)
}

pub(crate) fn memory_pages_at(engine: &Engine, index: u32) -> u64 {
    if let Some(cells) = &engine.wasm().memories[index as usize].shared {
        return cells.len() as u64 / PAGE_SIZE;
    }
    let internal = engine.wasm().memories[index as usize].internal;
    match engine.internals.get(internal as usize) {
        Some(crate::heap::table::Internal::Buffer(buffer)) => buffer.bytes.len() as u64 / PAGE_SIZE,
        _ => 0,
    }
}

/// A new memory, with its `ArrayBuffer`.
pub(crate) fn new_memory(engine: &mut Engine, kind: MemType) -> Result<u32, Trap> {
    let ceiling = decode::limits::memory_pages(kind.limits.wide);
    if kind.limits.min > ceiling {
        return Err(Trap::OutOfBounds);
    }
    let bytes = kind
        .limits
        .min
        .checked_mul(PAGE_SIZE)
        .ok_or(Trap::OutOfBounds)?;
    if bytes > isize::MAX as u64 || engine.note_bytes(bytes as usize).is_err() {
        return Err(Trap::OutOfBounds);
    }
    if kind.limits.shared {
        // Shared, the bytes are reserved at the maximum, which a shared memory must declare, so
        // that they never move while another agent holds their address.
        let max = kind
            .limits
            .max
            .unwrap_or(kind.limits.min)
            .min(ceiling)
            .max(kind.limits.min);
        #[expect(
            clippy::map_err_ignore,
            reason = "an integer that does not fit carries nothing beyond what the message says"
        )]
        let max = usize::try_from(max * PAGE_SIZE).map_err(|_| Trap::OutOfBounds)?;
        // A 32-bit one under the trap handler at the start of a guard's reservation, as an unshared
        // one is (`super::guard`), the bytes never move either way.
        let cells = if !kind.limits.wide && super::guard::enabled() {
            crate::heap::shared::SharedCells::reserving(
                bytes as usize,
                max,
                super::guard::RESERVATION,
            )
        } else {
            if !kind.limits.wide {
                super::guard::note_unguarded();
            }
            crate::heap::shared::SharedCells::new(bytes as usize, max)
        }
        .ok_or(Trap::OutOfBounds)?;
        let cells = std::sync::Arc::new(cells);
        return Ok(adopt_shared_memory(engine, kind, cells));
    }
    // A 32-bit memory under the trap handler is guarded, every one, which is what lets compiled
    // code leave the bounds of its accesses to the handler (`super::guard`).
    if !kind.limits.wide {
        if super::guard::enabled() {
            let reservation =
                super::guard::Reservation::new(bytes as usize).ok_or(Trap::OutOfBounds)?;
            let (buffer, internal) = crate::builtins::wasm::guarded_buffer(
                engine,
                &reservation,
                bytes as usize,
                None,
                true,
            );
            return Ok(engine.wasm_mut().add_memory(Memory {
                kind,
                buffer,
                internal,
                object: ObjectId::NONE,
                shared: None,
                guard: Some(reservation),
            }));
        }
        super::guard::note_unguarded();
    }
    let (buffer, internal) = crate::builtins::wasm::make_buffer(engine, bytes as usize);
    Ok(engine.wasm_mut().add_memory(Memory {
        kind,
        buffer,
        internal,
        object: ObjectId::NONE,
        shared: None,
        guard: None,
    }))
}

/// A memory in this store over shared bytes, new or sent by another agent.
pub(crate) fn adopt_shared_memory(
    engine: &mut Engine,
    kind: MemType,
    cells: crate::heap::shared::SharedBytes,
) -> u32 {
    let (buffer, internal) =
        crate::builtins::wasm::shared_memory_buffer(engine, std::sync::Arc::clone(&cells), false);
    engine.wasm_mut().add_memory(Memory {
        kind,
        buffer,
        internal,
        object: ObjectId::NONE,
        shared: Some(cells),
        guard: None,
    })
}

/// The same, with `buffer`, a `SharedArrayBuffer` over these bytes, as its buffer.
pub(crate) fn adopt_shared_memory_over(
    engine: &mut Engine,
    kind: MemType,
    cells: crate::heap::shared::SharedBytes,
    buffer: Value,
) -> u32 {
    let found = buffer
        .is_object()
        .then(|| ObjectId::from_raw(buffer.as_handle()))
        .and_then(|object| {
            let crate::heap::object::ObjectData::Internal(internal) =
                *engine.objects.get(object).data()
            else {
                return None;
            };
            let theirs = engine.buffer(internal)?.bytes.shared()?;
            std::sync::Arc::ptr_eq(theirs, &cells).then_some((object, internal))
        });
    let Some((object, internal)) = found else {
        return adopt_shared_memory(engine, kind, cells);
    };
    if let Some(held) = engine.buffer_mut(internal) {
        held.wasm_memory = true;
    }
    // The caller roots the buffer, which arrived beside the memory in the same message.
    let done = engine.set_integrity_level(object, true);
    debug_assert!(
        matches!(done, Ok(true)),
        "a fresh object can always be frozen"
    );
    engine.wasm_mut().add_memory(Memory {
        kind,
        buffer: object,
        internal,
        object: ObjectId::NONE,
        shared: Some(cells),
        guard: None,
    })
}

pub(crate) fn new_table(engine: &mut Engine, kind: TableType, initial: Value) -> Result<u32, Trap> {
    #[expect(
        clippy::map_err_ignore,
        reason = "an integer that does not fit carries nothing beyond what the message says"
    )]
    let size = usize::try_from(kind.limits.min).map_err(|_| Trap::OutOfBounds)?;
    if size as u64 > decode::limits::table_size() {
        return Err(Trap::OutOfBounds);
    }
    let made = Slot::of(engine, initial);
    // Only a major collection frees a table, so a loop making them makes it due.
    engine.note_wasm_unswept(size * size_of::<Slot>(), "Wasm tables");
    Ok(engine
        .wasm_mut()
        .add_table(Table::new(kind, vec![made; size])))
}

/// A new global in the store, holding a value already of its type.
pub(crate) fn new_global(engine: &mut Engine, kind: GlobalType, value: Init) -> u32 {
    let global = match value {
        Init::Num(bits) => Global::new(kind, bits, Value::NULL),
        Init::Ref(reference) => Global::new(kind, 0, reference),
    };
    engine.note_wasm_unswept(size_of::<Global>(), "Wasm globals");
    engine.wasm_mut().add_global(global)
}

/// A host function the store can call, with the importing module's type identity.
pub(crate) fn host_func_with(
    engine: &mut Engine,
    callable: Value,
    signature: FuncType,
    canonical: u32,
    index: u32,
) -> u32 {
    let host = HostCall::of(&signature);
    engine.wasm_mut().add_func(FuncEntry {
        kind: FuncKind::Host { callable },
        canonical,
        // A host function is a JavaScript function, there is nothing to cross into.
        crossing: Crossing::default(),
        signature,
        object: ObjectId::NONE,
        index,
        builtin: 0,
        suspending: false,
        host,
    })
}

/// Evaluates a constant expression of the instance being built, reading it by index.
fn eval_in(engine: &mut Engine, instance: u32, expr: &ConstExpr) -> Result<Init, Failure> {
    let module = Rc::clone(&engine.wasm().instances[instance as usize].module);
    let mut stack: Vec<Init> = Vec::new();
    macro_rules! number {
        () => {
            match stack.pop() {
                Some(Init::Num(bits)) => bits,
                _ => {
                    return Err(Failure::Runtime(
                        "a constant expression wanted a number".into(),
                    ))
                }
            }
        };
    }
    for op in &expr.ops {
        match *op {
            ConstOp::I32(value) => stack.push(Init::Num(u128::from(value as u32))),
            ConstOp::I64(value) => stack.push(Init::Num(u128::from(value as u64))),
            ConstOp::F32(bits) => stack.push(Init::Num(u128::from(bits))),
            ConstOp::F64(bits) => stack.push(Init::Num(u128::from(bits))),
            ConstOp::V128(value) => stack.push(Init::Num(value)),
            ConstOp::RefNull => stack.push(Init::Ref(Value::NULL)),
            ConstOp::RefFunc(index) => {
                let func = engine.wasm().instances[instance as usize]
                    .funcs
                    .get(index as usize)
                    .copied();
                match func {
                    Some(func) => {
                        let value = func_value(engine, func);
                        stack.push(Init::Ref(value));
                    }
                    None => return Err(Failure::Runtime(format!("unknown function {index}"))),
                }
            }
            ConstOp::GlobalGet(index) => {
                let Some(&global) = engine.wasm().instances[instance as usize]
                    .globals
                    .get(index as usize)
                else {
                    return Err(Failure::Runtime(format!("unknown global {index}")));
                };
                let held = &engine.wasm().globals[global as usize];
                stack.push(if held.kind.content.is_ref() {
                    Init::Ref(held.reference)
                } else {
                    Init::Num(held.value)
                });
            }
            ConstOp::I32Add => arith32(&mut stack, u32::wrapping_add),
            ConstOp::I32Sub => arith32(&mut stack, u32::wrapping_sub),
            ConstOp::I32Mul => arith32(&mut stack, u32::wrapping_mul),
            ConstOp::I64Add => arith64(&mut stack, u64::wrapping_add),
            ConstOp::I64Sub => arith64(&mut stack, u64::wrapping_sub),
            ConstOp::I64Mul => arith64(&mut stack, u64::wrapping_mul),
            ConstOp::AnyConvertExtern | ConstOp::ExternConvertAny => {
                if let Some(Init::Ref(value)) = stack.pop() {
                    let converted = if matches!(op, ConstOp::AnyConvertExtern) {
                        super::gc::internalize(engine, value)
                    } else {
                        super::gc::externalise(engine, value)
                    };
                    stack.push(Init::Ref(converted));
                }
            }
            ConstOp::RefI31 => {
                let value = number!() as u32;
                stack.push(Init::Ref(super::gc::i31(value)));
            }
            ConstOp::StructNew(index) | ConstOp::StructNewDefault(index) => {
                let Some(layout) = module.layouts[index as usize].clone() else {
                    return Err(Failure::Runtime(format!("type {index} is not a struct")));
                };
                let made = new_struct(engine, &layout);
                if matches!(op, ConstOp::StructNew(_)) {
                    for (at, place) in layout.cell_places.iter().enumerate().rev() {
                        let is_ref = place.is_ref();
                        let (value, held) = match stack.pop() {
                            Some(Init::Ref(value)) if is_ref => (0, value),
                            Some(Init::Num(bits)) if !is_ref => (
                                u128::from(super::gc::pack(bits as u64, layout.fields[at]))
                                    | (bits >> 64 << 64),
                                Value::NULL,
                            ),
                            _ => return Err(Failure::Runtime("type mismatch in a struct".into())),
                        };
                        super::gc::set_field(engine, made, &layout, at as u32, value, held)
                            .map_err(|trap| Failure::Runtime(trap.message().into()))?;
                    }
                }
                stack.push(Init::Ref(made));
            }
            ConstOp::ArrayNew(index) | ConstOp::ArrayNewDefault(index) => {
                let Some(layout) = module.layouts[index as usize].clone() else {
                    return Err(Failure::Runtime(format!("type {index} is not an array")));
                };
                let length = number!() as u32;
                let filler = if matches!(op, ConstOp::ArrayNew(_)) {
                    stack.pop()
                } else {
                    None
                };
                if super::gc::checked_length(length, layout.fields[0]).is_err() {
                    return Err(Failure::Runtime(Trap::OutOfMemory.message().into()));
                }
                let made = new_array(engine, &layout, length);
                let (value, held) = match (layout.of_refs(), filler) {
                    (_, None) => (0, Value::NULL),
                    (true, Some(Init::Ref(value))) => (0, value),
                    (false, Some(Init::Num(bits))) => (
                        u128::from(super::gc::pack(bits as u64, layout.fields[0]))
                            | (bits >> 64 << 64),
                        Value::NULL,
                    ),
                    _ => return Err(Failure::Runtime("type mismatch in an array".into())),
                };
                if filler_is_set(value, held) {
                    super::gc::fill(engine, made, 0, length, &layout, value, held)
                        .map_err(|trap| Failure::Runtime(trap.message().into()))?;
                }
                stack.push(Init::Ref(made));
            }
            ConstOp::ArrayNewFixed(index, count) => {
                let Some(layout) = module.layouts[index as usize].clone() else {
                    return Err(Failure::Runtime(format!("type {index} is not an array")));
                };
                let made = new_array(engine, &layout, count);
                // Taken off the stack last first, into the places they were written for.
                for at in (0..count).rev() {
                    let (value, held) = match stack.pop() {
                        Some(Init::Ref(value)) if layout.of_refs() => (0, value),
                        Some(Init::Num(bits)) if !layout.of_refs() => (
                            u128::from(super::gc::pack(bits as u64, layout.fields[0]))
                                | (bits >> 64 << 64),
                            Value::NULL,
                        ),
                        _ => return Err(Failure::Runtime("type mismatch in an array".into())),
                    };
                    super::gc::set_element(engine, made, at, &layout, value, held)
                        .map_err(|trap| Failure::Runtime(trap.message().into()))?;
                }
                stack.push(Init::Ref(made));
            }
        }
    }
    Ok(match stack.pop() {
        Some(held) => held,
        None => Init::Num(0),
    })
}

/// Whether an array's filler is anything but its default, which a fresh array holds already.
fn filler_is_set(value: u128, held: Value) -> bool {
    value != 0 || (held != Value::NULL)
}

fn arith32(stack: &mut Vec<Init>, f: fn(u32, u32) -> u32) {
    let b = pop_number(stack) as u32;
    let a = pop_number(stack) as u32;
    stack.push(Init::Num(u128::from(f(a, b))));
}

fn arith64(stack: &mut Vec<Init>, f: fn(u64, u64) -> u64) {
    let b = pop_number(stack) as u64;
    let a = pop_number(stack) as u64;
    stack.push(Init::Num(u128::from(f(a, b))));
}

fn pop_number(stack: &mut Vec<Init>) -> u128 {
    match stack.pop() {
        Some(Init::Num(bits)) => bits,
        _ => 0,
    }
}

// Calling, in both directions

/// Calls an exported function from JavaScript, allocating nothing on the way.
///
/// The fast path of [`call`]. Signatures it will not take, references, vectors and wide frames, go
/// the long way.
///
/// # Errors
/// Whatever the callee trapped with, or a `TypeError` if an argument will not convert.
pub(crate) fn call_from_js(engine: &mut Engine, func: u32, args: &[Value]) -> Result<Value, Trap> {
    // Running from here, the store's indices are in this frame (`super::collect`).
    engine.wasm_mut().running += 1;
    let answer = cross(engine, func, args);
    engine.wasm_mut().running -= 1;
    let held = match &answer {
        Ok(value) | Err(Trap::Host(value)) => std::slice::from_ref(value),
        Err(_) => &[],
    };
    engine.repay_wasm_collection(held);
    answer
}

/// [`call_from_js`], once the store knows wasm is running.
fn cross(engine: &mut Engine, func: u32, args: &[Value]) -> Result<Value, Trap> {
    let shape = engine.wasm().funcs[func as usize].crossing;
    if !shape.usable {
        return call(engine, func, args).map(|mut held| match held.len() {
            0 => Value::UNDEFINED,
            1 => held.remove(0),
            _ => {
                let array = engine.new_array(held);
                Value::object(array.raw())
            }
        });
    }

    let mut words = [0u64; 8];
    for (at, &kind) in shape.params[..shape.count as usize].iter().enumerate() {
        let given = args.get(at).copied().unwrap_or(Value::UNDEFINED);
        // The two that need no conversion at all, a small integer for an `i32`, and any number for
        // an `f64`. A loop counter handed to an export is the first of those every time.
        if let Some(number) = given.as_int()
            && kind == ValType::I32
        {
            words[at] = u64::from(number as u32);
            continue;
        }
        if kind == ValType::F64
            && let Some(number) = given.to_number()
        {
            words[at] = number.to_bits();
            continue;
        }
        match to_wasm(engine, given, kind) {
            Ok(Init::Num(bits)) => words[at] = bits as u64,
            Ok(Init::Ref(_)) => unreachable!("the signature is numeric"),
            Err(refused) => return Err(Trap::Host(refused.into_error(engine))),
        }
    }
    let words = &words[..shape.count as usize];

    let mut out = [0u64; 1];
    let count = if let Some(answer) = super::tier::run_into(engine, func, words, &mut out) {
        answer?
    } else {
        // Not compiled, or a body this tier will not take, the interpreter, with the words already
        // converted.
        let mut nums = engine.wasm_mut().pool.pop().unwrap_or_default();
        nums.clear();
        nums.extend_from_slice(words);
        let ref_base = engine.wasm().refs.len() as u32;
        let outcome = super::exec::run(engine, func, &mut nums, ref_base);
        let answer = outcome.map(|()| {
            let count = usize::from(shape.result.is_some()).min(nums.len());
            out[..count].copy_from_slice(&nums[..count]);
            count
        });
        nums.clear();
        engine.wasm_mut().pool.push(nums);
        answer?
    };
    Ok(match shape.result {
        Some(kind) if count > 0 => to_js(engine, kind, out[0], Value::NULL),
        _ => Value::UNDEFINED,
    })
}

/// Calls a store function with JavaScript values, answering every result.
///
/// # Errors
/// Whatever the callee trapped with, or a `TypeError` if an argument will not convert.
pub(crate) fn call(engine: &mut Engine, func: u32, args: &[Value]) -> Result<Vec<Value>, Trap> {
    engine.wasm_mut().running += 1;
    let answer = call_running(engine, func, args);
    engine.wasm_mut().running -= 1;
    match &answer {
        Ok(values) => engine.repay_wasm_collection(values),
        Err(Trap::Host(value)) => engine.repay_wasm_collection(std::slice::from_ref(value)),
        Err(_) => engine.repay_wasm_collection(&[]),
    }
    answer
}

/// [`call`], once the store knows wasm is running.
fn call_running(engine: &mut Engine, func: u32, args: &[Value]) -> Result<Vec<Value>, Trap> {
    let signature = engine.wasm().funcs[func as usize].signature.clone();
    if !js_compatible(&signature) {
        let error = engine.make_error(crate::realm::NativeError::Type, JS_TYPE_ERROR);
        return Err(Trap::Host(error));
    }
    let mut nums = engine.wasm_mut().pool.pop().unwrap_or_default();
    nums.clear();
    let ref_base = engine.wasm().refs.len() as u32;

    for (at, &kind) in signature.params.iter().enumerate() {
        let given = args.get(at).copied().unwrap_or(Value::UNDEFINED);
        match to_wasm(engine, given, kind) {
            Ok(Init::Num(bits)) => nums.push(bits as u64),
            Ok(Init::Ref(value)) => engine.wasm_mut().refs.push(value),
            Err(refused) => {
                engine.wasm_mut().refs.truncate(ref_base as usize);
                return Err(Trap::Host(refused.into_error(engine)));
            }
        }
    }

    let outcome = super::exec::run(engine, func, &mut nums, ref_base);
    let results = match outcome {
        Ok(()) => Ok(results_to_js(engine, &signature, &nums, ref_base)),
        Err(trap) => Err(trap),
    };
    engine.wasm_mut().refs.truncate(ref_base as usize);
    nums.clear();
    engine.wasm_mut().pool.push(nums);
    results
}

/// What a run left behind as JavaScript values, the signature's results in order.
pub(super) fn results_to_js(
    engine: &mut Engine,
    signature: &FuncType,
    nums: &[u64],
    ref_base: u32,
) -> Vec<Value> {
    let mut numbers = nums.iter().copied();
    let refs: Vec<Value> = engine.wasm().refs[ref_base as usize..].to_vec();
    let mut references = refs.iter().copied();
    let mut out = Vec::with_capacity(signature.results.len());
    for &kind in &signature.results {
        let value = if kind.is_ref() {
            let reference = references.next().unwrap_or(Value::NULL);
            to_js(engine, kind, 0, reference)
        } else {
            let bits = numbers.next().unwrap_or(0);
            to_js(engine, kind, bits, Value::NULL)
        };
        out.push(value);
    }
    out
}

/// Calls a host import from wasm, arguments and results on the two stacks.
///
/// The way in for every call that cannot be suspended.
pub(crate) fn call_host(
    engine: &mut Engine,
    func: u32,
    nums: &mut Vec<u64>,
    _ref_base: u32,
) -> Result<(), Trap> {
    let builtin = engine.wasm().funcs[func as usize].builtin;
    if builtin >= super::known::FIRST {
        // Its parameters are numbers, the last on top.
        let count = engine.wasm().funcs[func as usize].signature.params.len();
        let mut args = [0; 2];
        for at in (0..count).rev() {
            args[at] = nums.pop().unwrap_or(0);
        }
        let word = super::known::answer(engine, func, builtin, args)?;
        if super::known::answers_ref(builtin) {
            engine.wasm_mut().refs.push(Value::from_bits(word));
        } else {
            nums.push(word);
        }
        return Ok(());
    }
    if builtin != 0 {
        return super::strings::call(engine, builtin - 1, nums);
    }
    let (signature, callable, suspending) = {
        let entry = &engine.wasm().funcs[func as usize];
        let FuncKind::Host { callable } = entry.kind else {
            return Err(Trap::Unreachable);
        };
        (entry.signature.clone(), callable, entry.suspending)
    };
    if suspending {
        return Err(Trap::Host(super::jspi::suspend_error(engine)));
    }
    if !js_compatible(&signature) {
        let error = engine.make_error(crate::realm::NativeError::Type, JS_TYPE_ERROR);
        return Err(Trap::Host(error));
    }

    let args = host_arguments(engine, &signature, nums);
    let outcome = engine.call(callable, Value::UNDEFINED, &args);
    host_answered(engine, &outcome);
    let result = match outcome {
        Ok(value) => value,
        Err(error) => return Err(Trap::Host(error)),
    };
    push_results(engine, &signature, result, nums)
}

/// Takes a due collection where the host answered, since a wasm loop has no safepoint.
pub(super) fn host_answered(engine: &mut Engine, outcome: &crate::JsResult) {
    if let Ok(value) = *outcome
        && engine.safepoint_due()
    {
        let held = engine.root(value);
        engine.safepoint();
        engine.unroot(held);
    }
}

/// The arguments of a host call, off the two stacks as JavaScript values.
pub(super) fn host_arguments(
    engine: &mut Engine,
    signature: &FuncType,
    nums: &mut Vec<u64>,
) -> Vec<Value> {
    let mut args = vec![Value::UNDEFINED; signature.params.len()];
    for (at, &kind) in signature.params.iter().enumerate().rev() {
        args[at] = if kind.is_ref() {
            let reference = engine.wasm_mut().refs.pop().unwrap_or(Value::NULL);
            to_js(engine, kind, 0, reference)
        } else {
            let bits = nums.pop().unwrap_or(0);
            to_js(engine, kind, bits, Value::NULL)
        };
    }
    args
}

/// What a host call answered, back on the two stacks as the signature's results.
///
/// # Errors
/// The `TypeError` of a value that will not convert, and of a result list that is not the
/// signature's length, as a `Trap::Host`, which is what the call throws.
pub(super) fn push_results(
    engine: &mut Engine,
    signature: &FuncType,
    result: Value,
    nums: &mut Vec<u64>,
) -> Result<(), Trap> {
    match signature.results.len() {
        0 => {}
        1 => {
            let kind = signature.results[0];
            match to_wasm(engine, result, kind) {
                Ok(Init::Num(bits)) => nums.push(bits as u64),
                Ok(Init::Ref(value)) => engine.wasm_mut().refs.push(value),
                Err(refused) => return Err(Trap::Host(refused.into_error(engine))),
            }
        }
        count => {
            // Several results arrive as an iterable, walked to its end first (`IteratorToList`).
            let values = match engine.iterate_to_vec(result) {
                Ok(values) => values,
                Err(error) => return Err(Trap::Host(error)),
            };
            if values.len() != count {
                let error = engine.make_error(
                    crate::realm::NativeError::Type,
                    "multi-return length mismatch",
                );
                return Err(Trap::Host(error));
            }
            let guard = engine.root_all(&values);
            for (&item, &kind) in values.iter().zip(signature.results.iter()) {
                match to_wasm(engine, item, kind) {
                    Ok(Init::Num(bits)) => nums.push(bits as u64),
                    Ok(Init::Ref(value)) => engine.wasm_mut().refs.push(value),
                    Err(refused) => {
                        engine.unroot(guard);
                        return Err(Trap::Host(refused.into_error(engine)));
                    }
                }
            }
            engine.unroot(guard);
        }
    }
    Ok(())
}

/// What a call between JavaScript and wasm fails with.
pub(crate) const JS_TYPE_ERROR: &str = "type incompatibility when transforming from/to JS";

/// Whether JavaScript can cross a signature.
pub(super) fn js_compatible(signature: &FuncType) -> bool {
    signature
        .params
        .iter()
        .chain(signature.results.iter())
        .all(|kind| match kind {
            ValType::V128 => false,
            ValType::Ref(reference) => !matches!(
                reference.heap,
                super::types::HeapType::Exn | super::types::HeapType::NoExn
            ),
            _ => true,
        })
}

/// Why a value would not become a wasm one at a call.
pub(crate) enum Refused {
    Thrown(Value),
    Type(&'static str),
}

impl Refused {
    /// What a JavaScript caller sees thrown.
    pub(crate) fn into_error(self, engine: &mut Engine) -> Value {
        match self {
            Self::Thrown(value) => value,
            Self::Type(message) => engine.make_error(crate::realm::NativeError::Type, message),
        }
    }
}

/// A JavaScript value as a wasm one at a call, `ToWebAssemblyValue`.
pub(super) fn to_wasm(engine: &mut Engine, value: Value, kind: ValType) -> Result<Init, Refused> {
    Ok(match kind {
        ValType::I32 => {
            let number = engine.to_number(value).map_err(Refused::Thrown)?;
            Init::Num(u128::from(to_i32(number) as u32))
        }
        ValType::I64 => {
            let big = engine.to_bigint(value).map_err(Refused::Thrown)?;
            Init::Num(u128::from(low64(&big)))
        }
        ValType::F32 => {
            let number = engine.to_number(value).map_err(Refused::Thrown)?;
            Init::Num(u128::from((number as f32).to_bits()))
        }
        ValType::F64 => {
            let number = engine.to_number(value).map_err(Refused::Thrown)?;
            Init::Num(u128::from(number.to_bits()))
        }
        ValType::V128 => return Err(Refused::Type(JS_TYPE_ERROR)),
        ValType::Ref(reference) => match js_to_wasm_object(engine, value, reference) {
            Ok(held) => Init::Ref(held),
            Err(_) => return Err(Refused::Type(JS_TYPE_ERROR)),
        },
    })
}

/// A JavaScript value as a reference of a type.
///
/// # Errors
pub(crate) fn js_to_wasm_object(
    engine: &mut Engine,
    value: Value,
    expected: super::types::RefType,
) -> Result<Value, &'static str> {
    use super::types::HeapType;
    // A wrapper of a compact cell is the aggregate it stands for, but to `externref`, which takes
    // what JavaScript has as it is.
    let value = if matches!(expected.heap, HeapType::Extern | HeapType::NoExtern) {
        value
    } else {
        super::gc::from_javascript(engine, value)
    };
    if expected.nullable && value == Value::NULL {
        return match expected.heap {
            HeapType::Exn => Err("invalid type (ref null exn)"),
            HeapType::NoExn => Err("invalid type (ref null noexn)"),
            _ => Ok(Value::NULL),
        };
    }
    let shape = super::gc::shape_of(engine, value);
    match expected.heap {
        HeapType::Concrete(canonical) => {
            if let Some(func) = func_of(engine, value) {
                let theirs = engine.wasm().funcs[func as usize].canonical;
                return if descends(engine, theirs, canonical) {
                    Ok(value)
                } else {
                    Err("assigned exported function has to be a subtype of the expected type")
                };
            }
            match shape {
                Some((_, held)) if descends(engine, held, canonical) => Ok(value),
                Some(_) => Err("object is not a subtype of expected type"),
                None => Err("JS object does not match expected wasm type"),
            }
        }
        HeapType::Func if func_of(engine, value).is_some() => Ok(value),
        HeapType::Func => {
            Err("function-typed object must be null (if nullable) or a Wasm function object")
        }
        HeapType::Extern if value == Value::NULL => Err("null is not allowed for (ref extern)"),
        HeapType::Extern => Ok(value),
        HeapType::Any if value == Value::NULL => Err("null is not allowed for (ref any)"),
        HeapType::Any => Ok(super::gc::internalize(engine, value)),
        HeapType::Exn => Err("invalid type (ref exn)"),
        HeapType::Struct if shape.is_some_and(|(array, _)| !array) => Ok(value),
        HeapType::Struct => Err("structref object must be null (if nullable) or a wasm struct"),
        HeapType::Array if shape.is_some_and(|(array, _)| array) => Ok(value),
        HeapType::Array => Err("arrayref object must be null (if nullable) or a wasm array"),
        HeapType::Eq => match super::gc::as_i31(value) {
            Some(small) => Ok(small),
            None if shape.is_some() => Ok(value),
            None => Err(
                "eqref object must be null (if nullable), or a wasm struct/array, or a Number that fits in i31ref range",
            ),
        },
        HeapType::I31 => super::gc::as_i31(value).ok_or(
            "i31ref object must be null (if nullable) or a Number that fits in i31ref range",
        ),
        HeapType::NoFunc | HeapType::NoExtern | HeapType::NoExn | HeapType::None => {
            Err("only null allowed for null types")
        }
    }
}

/// Whether one canonical type may stand for another.
fn store_matches(engine: &Engine, sub: ValType, sup: ValType) -> bool {
    use super::types::{HeapType, Universe};
    let (ValType::Ref(below), ValType::Ref(above)) = (sub, sup) else {
        return sub == sup;
    };
    if below.nullable && !above.nullable {
        return false;
    }
    if below.heap == above.heap {
        return true;
    }
    let described = |canonical: u32| engine.wasm().described.get(canonical as usize).copied();
    let universe = |heap: HeapType| match heap {
        HeapType::Concrete(canonical) if described(canonical) == Some(Described::Func) => {
            Universe::Func
        }
        HeapType::Concrete(_) => Universe::Internal,
        other => other.universe(),
    };
    if universe(below.heap) != universe(above.heap) {
        return false;
    }
    if below.heap.is_bottom() {
        return true;
    }
    match (below.heap, above.heap) {
        (_, HeapType::Any | HeapType::Func | HeapType::Extern | HeapType::Exn) => true,
        (HeapType::I31 | HeapType::Struct | HeapType::Array, HeapType::Eq) => true,
        (HeapType::Concrete(_), HeapType::Eq) => true,
        (HeapType::Concrete(canonical), HeapType::Struct) => {
            described(canonical) == Some(Described::Struct)
        }
        (HeapType::Concrete(canonical), HeapType::Array) => {
            described(canonical) == Some(Described::Array)
        }
        (HeapType::Concrete(under), HeapType::Concrete(over)) => descends(engine, under, over),
        _ => false,
    }
}

/// A wasm value as a JavaScript one, which is `ToJSValue`.
pub(crate) fn to_js(engine: &mut Engine, kind: ValType, bits: u64, reference: Value) -> Value {
    if let Some(number) = number_to_js(kind, bits) {
        return number;
    }
    match kind {
        ValType::I64 => {
            let big = crate::heap::bigint::BigInt::from_i64(bits as i64);
            engine.new_bigint(&big)
        }
        ValType::I32 | ValType::F32 | ValType::F64 | ValType::V128 => Value::UNDEFINED,
        // A reference that is a boxed host value is handed back as what it holds, the box exists to
        // keep the internal world's questions honest, not to be seen from outside.
        ValType::Ref(_) => super::gc::externalise(engine, reference),
    }
}

/// The engine-free part of [`to_js`], a number type as the number it is.
pub(crate) fn number_to_js(kind: ValType, bits: u64) -> Option<Value> {
    match kind {
        ValType::I32 => Some(Value::int(bits as u32 as i32)),
        ValType::F32 => Some(Value::number(f64::from(f32::from_bits(bits as u32)))),
        ValType::F64 => Some(Value::number(f64::from_bits(bits))),
        _ => None,
    }
}

/// `ToInt32`, which is what a JavaScript number becomes on the way into an `i32`.
pub(crate) fn to_i32(value: f64) -> i32 {
    // Already a 32-bit integer, skipping the truncation and remainder.
    let narrow = value as i32;
    if f64::from(narrow) == value {
        return narrow;
    }
    if !value.is_finite() {
        return 0;
    }
    let wrapped = value.trunc().rem_euclid(4_294_967_296.0);
    let wrapped = if wrapped >= 2_147_483_648.0 {
        wrapped - 4_294_967_296.0
    } else {
        wrapped
    };
    wrapped as i32
}

/// The low sixty-four bits of a bigint, which is `ToBigInt64`.
pub(crate) fn low64(value: &crate::heap::bigint::BigInt) -> u64 {
    // One limb is the whole of it, a limb is sixty-four bits.
    let magnitude = value.limbs.first().copied().unwrap_or(0);
    if value.negative {
        magnitude.wrapping_neg()
    } else {
        magnitude
    }
}

/// The store index a `WebAssembly.Memory` holds, if this value is one.
pub(crate) fn memory_of(engine: &Engine, value: Value) -> Option<u32> {
    internal_index(engine, value, |held| match held {
        crate::heap::table::Internal::WasmMemory(index) => Some(*index),
        _ => None,
    })
}

pub(crate) fn table_of(engine: &Engine, value: Value) -> Option<u32> {
    internal_index(engine, value, |held| match held {
        crate::heap::table::Internal::WasmTable(index) => Some(*index),
        _ => None,
    })
}

pub(crate) fn global_of(engine: &Engine, value: Value) -> Option<u32> {
    internal_index(engine, value, |held| match held {
        crate::heap::table::Internal::WasmGlobal(index) => Some(*index),
        _ => None,
    })
}

pub(crate) fn instance_of(engine: &Engine, value: Value) -> Option<u32> {
    internal_index(engine, value, |held| match held {
        crate::heap::table::Internal::WasmInstance(index) => Some(*index),
        _ => None,
    })
}

fn internal_index(
    engine: &Engine,
    value: Value,
    pick: impl Fn(&crate::heap::table::Internal) -> Option<u32>,
) -> Option<u32> {
    if !value.is_object() {
        return None;
    }
    let object = ObjectId::from_raw(value.as_handle());
    let crate::heap::object::ObjectData::Internal(index) = *engine.objects.get(object).data()
    else {
        return None;
    };
    engine.internals.get(index as usize).and_then(pick)
}

/// `DefaultValue` for a reference.
pub(crate) fn default_reference(reference: super::types::RefType) -> Value {
    if reference.heap == super::types::HeapType::Extern {
        Value::UNDEFINED
    } else {
        Value::NULL
    }
}

/// Writes a global, with a value already of its type.
pub(crate) fn write_global(engine: &mut Engine, index: u32, value: Init) {
    let global = &mut engine.wasm_mut().globals[index as usize];
    match value {
        Init::Num(bits) => global.value = bits,
        Init::Ref(reference) => global.set_reference(reference),
    }
}

/// The JS tag, one per engine, of type `(param externref)`.
pub(crate) fn js_tag(engine: &mut Engine) -> u32 {
    if let Some(tag) = engine.wasm_mut().js_tag {
        return tag;
    }
    let externref = ValType::Ref(super::types::RefType {
        nullable: true,
        heap: super::types::HeapType::Extern,
    });
    let tag = new_tag(engine, FuncType::new(vec![externref], Vec::new()));
    engine.wasm_mut().js_tag = Some(tag);
    tag
}

/// Whether an instance's tag is the JS tag.
pub(crate) fn is_js_tag(engine: &Engine, instance: u32, tag: u32) -> bool {
    let store = engine.wasm();
    store.js_tag.is_some()
        && store.js_tag
            == store.instances[instance as usize]
                .tags
                .get(tag as usize)
                .copied()
}

/// A new tag in the store.
pub(crate) fn new_tag(engine: &mut Engine, signature: FuncType) -> u32 {
    let canonical = engine.wasm_mut().canonicalize(&signature);
    let index = new_tag_with(engine, signature, canonical);
    engine.wasm_mut().tags[index as usize].described = true;
    index
}

/// The same, for a tag a module declared, whose identity is the module's type.
pub(crate) fn new_tag_with(engine: &mut Engine, signature: FuncType, canonical: u32) -> u32 {
    let bytes = size_of::<Tag>()
        + (signature.params.len() + signature.results.len()) * size_of::<ValType>();
    engine.note_wasm_unswept(bytes, "Wasm tags");
    engine.wasm_mut().add_tag(Tag {
        signature,
        canonical,
        described: false,
        object: ObjectId::NONE,
    })
}

/// The store index a `WebAssembly.Tag` holds, if this value is one.
pub(crate) fn tag_of(engine: &Engine, value: Value) -> Option<u32> {
    internal_index(engine, value, |held| match held {
        crate::heap::table::Internal::WasmTag(index) => Some(*index),
        _ => None,
    })
}

/// The exception a `WebAssembly.Exception` object holds, if this value is one.
pub(crate) fn exception_of(engine: &Engine, value: Value) -> Option<u32> {
    internal_index(engine, value, |held| match held {
        crate::heap::table::Internal::WasmException(index) => Some(*index),
        _ => None,
    })
}

/// Makes an exception and returns it as the value that is thrown.
pub(crate) fn throw_exception(
    engine: &mut Engine,
    instance: u32,
    tag: u32,
    nums: Vec<u64>,
    refs: Vec<Value>,
) -> Value {
    let store_tag = engine.wasm().instances[instance as usize].tags[tag as usize];
    // The JS tag throws the value itself, which is what JavaScript catches.
    if engine.wasm().js_tag == Some(store_tag) {
        return refs.first().copied().unwrap_or(Value::NULL);
    }
    note_exception(engine, &nums, &refs);
    let index = engine.wasm_mut().add_exception(ExceptionData {
        tag: store_tag,
        nums,
        refs,
        stack: Value::UNDEFINED,
    });
    crate::builtins::wasm::make_exception(engine, index)
}

/// Counts an exception as what only a major collection frees, a store entry like a table.
fn note_exception(engine: &mut Engine, nums: &[u64], refs: &[Value]) {
    let bytes = size_of::<ExceptionData>() + (nums.len() + refs.len()) * size_of::<u64>();
    engine.note_wasm_unswept(bytes, "Wasm exceptions");
}

/// A new exception of a tag with typed values, as `new WebAssembly.Exception` makes.
pub(crate) fn new_exception(
    engine: &mut Engine,
    tag: u32,
    nums: Vec<u64>,
    refs: Vec<Value>,
) -> u32 {
    note_exception(engine, &nums, &refs);
    engine.wasm_mut().add_exception(ExceptionData {
        tag,
        nums,
        refs,
        stack: Value::UNDEFINED,
    })
}

/// One of an exception's values, its type and its bits or reference.
///
/// Values sit on two lists, so the signature index is mapped to one. `None` past the end.
pub(crate) fn exception_field(
    engine: &Engine,
    index: u32,
    at: usize,
) -> Option<(ValType, u64, Value)> {
    let held = &engine.wasm().exceptions[index as usize];
    let params = &engine.wasm().tags[held.tag as usize].signature.params;
    let kind = *params.get(at)?;
    let references = params[..at].iter().filter(|before| before.is_ref()).count();
    // A vector is two of the words, as it is on the interpreter's stack.
    let numbers = params[..at]
        .iter()
        .map(|before| match before {
            ValType::V128 => 2,
            other if other.is_ref() => 0,
            _ => 1,
        })
        .sum::<usize>();
    Some(if kind.is_ref() {
        (
            kind,
            0,
            held.refs.get(references).copied().unwrap_or(Value::NULL),
        )
    } else {
        (
            kind,
            held.nums.get(numbers).copied().unwrap_or(0),
            Value::NULL,
        )
    })
}

impl Lowered {
    /// The signature of a function, by its index in the module's function space.
    #[must_use]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) fn signature_of_func(&self, index: u32) -> Option<&FuncType> {
        let kind = self.func_types.get(index as usize).copied()?;
        self.signature_of_type(kind)
    }

    /// What a global holds, by index in the module's global index space.
    #[must_use]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) fn global_type(&self, index: u32) -> Option<ValType> {
        self.global_types.get(index as usize).copied()
    }

    /// What a tag's exception carries, by index in the module's tag index space.
    #[must_use]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) fn tag_params(&self, index: u32) -> Option<Vec<ValType>> {
        Some(
            self.signature_of_type(*self.tag_types.get(index as usize)?)?
                .params
                .to_vec(),
        )
    }

    /// How many functions this module imports, where its own start, counted once.
    #[must_use]
    pub(crate) fn imported_funcs(&self) -> u32 {
        self.imported
    }

    /// Roughly how much memory the lowered form of this module takes.
    ///
    /// What each `Vec` holds, not what it reserved.
    #[must_use]
    pub(crate) fn footprint(&self) -> usize {
        self.codes
            .iter()
            .map(|code| {
                code.ops.len() * size_of::<super::instr::Op>()
                    + code.jumps.len() * size_of::<super::instr::Jump>()
                    + code.labels.len() * (size_of::<super::instr::Label>() + 16)
                    + code.targets.len() * 4
                    + code.memargs.len() * size_of::<super::instr::MemArg>()
                    + code.consts.len() * 8
                    + code.vectors.len() * 16
                    + code.num_local_types.len() * size_of::<ValType>()
                    + code.branch_labels.len() * 8
                    + size_of::<Code>()
            })
            .sum()
    }

    /// Whether a memory is shared, by index in the memory index space.
    #[must_use]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) fn memory_is_shared(&self, index: u32) -> Option<bool> {
        self.memory_kinds.get(index as usize).map(|kind| kind.1)
    }

    /// Whether a memory is addressed with 64-bit indices, by index in the memory index space.
    #[must_use]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) fn memory_is_wide(&self, index: u32) -> Option<bool> {
        self.memory_kinds.get(index as usize).map(|kind| kind.0)
    }

    /// Whether a table is addressed with 64-bit indices, by index in the table index space.
    #[must_use]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) fn table_is_wide(&self, index: u32) -> Option<bool> {
        self.tables_wide.get(index as usize).copied()
    }

    /// The signature at a type index.
    #[must_use]
    #[cfg_attr(
        not(any(target_arch = "aarch64", target_arch = "x86_64")),
        expect(
            dead_code,
            reason = "read by the code generator, which a target with no machine to generate for does not have"
        )
    )]
    pub(crate) fn signature_of_type(&self, index: u32) -> Option<&FuncType> {
        self.module
            .types
            .get(index as usize)
            .and_then(super::types::SubType::as_func)
    }
}

/// The layout of one type definition, for the types that describe data.
fn layout_of(
    entry: &super::types::SubType,
    canonical: u32,
    types: &[super::types::SubType],
) -> Option<std::sync::Arc<Layout>> {
    use super::types::CompositeType;
    let (fields, array) = match &entry.composite {
        CompositeType::Struct(structure) => (structure.fields.to_vec(), false),
        CompositeType::Array(field) => (vec![*field], true),
        CompositeType::Func(_) => return None,
    };
    let width = fields.first().map_or(8, |&field| super::gc::width(field)) as u32;
    // The compact cell's, a reference to an aggregate four bytes, any other eight.
    let mut cell_places = Vec::with_capacity(fields.len());
    let mut cell_bytes = if array {
        crate::heap::aggregate::ELEMENTS as u32
    } else {
        0
    };
    for field in &fields {
        let (size, place): (u32, fn(u32) -> CellPlace) = match field.storage.unpacked() {
            ValType::Ref(reference) if names_aggregates(reference.heap, types) => {
                (4, CellPlace::Handle)
            }
            ValType::Ref(_) => (8, CellPlace::Value),
            _ => (super::gc::width(*field) as u32, CellPlace::Num),
        };
        let at = cell_bytes.next_multiple_of(size.min(8));
        cell_places.push(place(at));
        cell_bytes = if array { size } else { at + size };
    }
    Some(std::sync::Arc::new(Layout {
        canonical,
        fields: fields.into_boxed_slice(),
        array,
        cell_places: cell_places.into_boxed_slice(),
        cell_bytes,
        width,
    }))
}

/// Whether a reference of this heap type can only be an aggregate or null.
fn names_aggregates(heap: super::types::HeapType, types: &[super::types::SubType]) -> bool {
    use super::types::{CompositeType, HeapType};
    match heap {
        HeapType::Struct | HeapType::Array | HeapType::None => true,
        HeapType::Concrete(at) => types
            .get(at as usize)
            .is_some_and(|entry| !matches!(entry.composite, CompositeType::Func(_))),
        _ => false,
    }
}

/// Whether one canonical type is the other, or descends from it.
#[must_use]
pub(crate) fn descends(engine: &Engine, mut under: u32, over: u32) -> bool {
    for _ in 0..64 {
        if under == over {
            return true;
        }
        match engine.wasm().super_of(under) {
            Some(parent) => under = parent,
            None => return false,
        }
    }
    false
}

/// A struct of `layout`, its fields their defaults (`new_aggregate`), a word of numbers zero.
pub(crate) fn new_struct(engine: &mut Engine, layout: &Layout) -> Value {
    super::cells::new_struct(engine, layout)
}

/// An array of `layout` with `length` default elements (`new_aggregate`).
pub(crate) fn new_array(engine: &mut Engine, layout: &Layout, length: u32) -> Value {
    super::cells::new_array(engine, layout, length)
}

/// The same, writing results into the caller's buffer, allocating nothing on the fast path.
///
/// # Errors
/// Whatever the callee trapped with.
pub(crate) fn call_into(
    engine: &mut Engine,
    func: u32,
    args: &[u64],
    out: &mut [u64],
) -> Result<usize, Trap> {
    if let Some(outcome) = super::tier::run_into(engine, func, args, out) {
        return outcome;
    }
    let results = call_slow(engine, func, args)?;
    let count = results.len().min(out.len());
    out[..count].copy_from_slice(&results[..count]);
    Ok(count)
}

/// The interpreter's path for a body the tier would not take.
fn call_slow(engine: &mut Engine, func: u32, args: &[u64]) -> Result<Vec<u64>, Trap> {
    // The interpreter, on a stack of its own so that nothing it does can move the caller's.
    let mut nums = engine.wasm_mut().pool.pop().unwrap_or_default();
    nums.clear();
    let ref_base = engine.wasm().refs.len();
    let held = &engine.wasm().funcs[func as usize].signature;
    // Numbers alone are the words as they are, and a call, every import a compiled body makes,
    // copies no signature for them.
    let numbers =
        super::instr::split(&held.params).1 == 0 && super::instr::split(&held.results).1 == 0;
    let signature = if numbers {
        nums.extend_from_slice(args);
        None
    } else {
        let signature = held.clone();
        split_words(engine, &signature.params, args, &mut nums);
        Some(signature)
    };
    let outcome = super::exec::run(engine, func, &mut nums, ref_base as u32);
    let answer = match (outcome, signature) {
        (Ok(()), None) => {
            let count = words_of(&engine.wasm().funcs[func as usize].signature.results);
            Ok(nums[..count.min(nums.len())].to_vec())
        }
        (Ok(()), Some(signature)) => {
            let mut out = vec![0; words_of(&signature.results)];
            let count = merge_words(engine, &signature.results, &nums, ref_base, &mut out);
            out.truncate(count);
            Ok(out)
        }
        (Err(trouble), _) => Err(trouble),
    };
    engine.wasm_mut().refs.truncate(ref_base);
    nums.clear();
    engine.wasm_mut().pool.push(nums);
    answer
}

/// How many words a list of types takes where values cross as words.
pub(crate) fn words_of(types: &[ValType]) -> usize {
    let (nums, refs) = super::instr::split(types);
    (nums + refs) as usize
}

/// Words in signature order onto the interpreter's two stacks.
pub(crate) fn split_words(
    engine: &mut Engine,
    types: &[ValType],
    words: &[u64],
    nums: &mut Vec<u64>,
) {
    let mut at = 0;
    for kind in types {
        if kind.is_ref() {
            engine.wasm_mut().refs.push(Value::from_bits(words[at]));
            at += 1;
        } else {
            let slots = kind.slots() as usize;
            nums.extend_from_slice(&words[at..at + slots]);
            at += slots;
        }
    }
}

/// Merges what a run left on the two stacks into words, answering how many.
pub(crate) fn merge_words(
    engine: &Engine,
    types: &[ValType],
    nums: &[u64],
    ref_base: usize,
    out: &mut [u64],
) -> usize {
    let (mut at, mut number, mut reference) = (0, 0, ref_base);
    for kind in types {
        if kind.is_ref() {
            out[at] = engine
                .wasm()
                .refs
                .get(reference)
                .copied()
                .unwrap_or(Value::NULL)
                .bits();
            reference += 1;
            at += 1;
        } else {
            for _ in 0..kind.slots() {
                out[at] = nums.get(number).copied().unwrap_or(0);
                number += 1;
                at += 1;
            }
        }
    }
    at
}

/// Resolves a call through a table, for a compiled body that has only the numbers.
///
/// # Errors
/// The two traps an indirect call has, nothing there, and the wrong type.
pub(crate) fn resolve_indirect(
    engine: &Engine,
    instance: u32,
    table: u32,
    element: u64,
    wanted: u32,
) -> Result<u32, Trap> {
    let index = table_index(engine, instance, table);
    let held = &engine.wasm().tables[index as usize];
    // A 32-bit table's index is the low half of the word it arrived in.
    let element = if held.kind.limits.wide {
        element
    } else {
        u64::from(element as u32)
    };
    let Some(slot) = usize::try_from(element)
        .ok()
        .and_then(|at| held.entries.get(at))
    else {
        return Err(Trap::UndefinedElement);
    };
    if slot.func == u32::MAX {
        return Err(Trap::UninitializedElement);
    }
    // The function's type, or one it descends from, a subtype's function takes what its supertype's
    // does and answers what it promises.
    let have = engine.wasm().funcs[slot.func as usize].canonical;
    if have != wanted && !descends(engine, have, wanted) {
        return Err(Trap::IndirectCallTypeMismatch);
    }
    Ok(slot.func)
}

/// The hash a module is named by, of its wire bytes.
///
/// Rapidhash under the default secret, or past 16383 bytes the length alone.
#[must_use]
pub(crate) fn wire_hash(wire: &[u8]) -> u32 {
    /// The longest text hashed by its bytes, a longer one by its length.
    const LONGEST: usize = 16383;
    /// The tag in a hash field's two low bits that says it holds a hash.
    const HASHED: u32 = 0b10;
    let usable = if wire.len() > LONGEST {
        wire.len() as u32
    } else {
        // The thirty bits a field holds, and never zero.
        let raw = (rapidhash(wire) as u32) & ((1 << 30) - 1);
        if raw == 0 { 27 } else { raw }
    };
    (usable << 2) | HASHED
}

/// Rapidhash, with seed zero and `RAPIDHASH_DEFAULT_SECRET`.
pub(crate) fn rapidhash(bytes: &[u8]) -> u64 {
    const SECRET: [u64; 3] = [
        0x2d35_8dcc_aa6c_78a5,
        0x8bb8_4b93_962e_acc9,
        0x4b33_a62e_d433_d4a3,
    ];
    let multiply = |a: u64, b: u64| {
        let wide = u128::from(a) * u128::from(b);
        (wide as u64, (wide >> 64) as u64)
    };
    let mix = |a: u64, b: u64| {
        let (low, high) = multiply(a, b);
        low ^ high
    };
    let word = |at: usize| u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"));
    let half = |at: usize| {
        u64::from(u32::from_le_bytes(
            bytes[at..at + 4].try_into().expect("four bytes"),
        ))
    };
    let len = bytes.len();
    let mut seed = mix(SECRET[0], SECRET[1]) ^ len as u64;
    let (mut a, mut b);
    if len <= 16 {
        if len >= 4 {
            let last = len - 4;
            a = (half(0) << 32) | half(last);
            let delta = (len & 24) >> (len >> 3);
            b = (half(delta) << 32) | half(last - delta);
        } else if len > 0 {
            a = (u64::from(bytes[0]) << 56)
                | (u64::from(bytes[len >> 1]) << 32)
                | u64::from(bytes[len - 1]);
            b = 0;
        } else {
            a = 0;
            b = 0;
        }
    } else {
        let mut at = 0;
        let mut left = len;
        if left > 48 {
            let (mut one, mut two) = (seed, seed);
            while left >= 48 {
                seed = mix(word(at) ^ SECRET[0], word(at + 8) ^ seed);
                one = mix(word(at + 16) ^ SECRET[1], word(at + 24) ^ one);
                two = mix(word(at + 32) ^ SECRET[2], word(at + 40) ^ two);
                at += 48;
                left -= 48;
            }
            seed ^= one ^ two;
        }
        if left > 16 {
            seed = mix(word(at) ^ SECRET[2], word(at + 8) ^ seed ^ SECRET[1]);
            if left > 32 {
                seed = mix(word(at + 16) ^ SECRET[2], word(at + 24) ^ seed);
            }
        }
        a = word(at + left - 16);
        b = word(at + left - 8);
    }
    a ^= SECRET[1];
    b ^= seed;
    (a, b) = multiply(a, b);
    mix(a ^ SECRET[0] ^ len as u64, b ^ SECRET[1])
}

#[cfg(test)]
mod tests {
    use super::wire_hash;

    #[test]
    fn a_module_is_named_by_v8s_hash() {
        // A module whose stack test expects it named `wasm://wasm/16d24f76`.
        let hex = concat!(
            "0061736d010000000112056000006000006000006000017f6000017f020c01036d6f640466756e63000003050401020304050401010001073403046d61696e000110657865635f756e726561636861626c6500021663616c6c5f6d656d5f6f75",
            "745f6f665f626f756e647300040a1704040010000b0300000b0700417f2c00000b040010030b0038046e616d6501310301046d61696e0210657865635f756e726561636861626c65041663616c6c5f6d656d5f6f75745f6f665f626f756e6473"
        );
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|at| u8::from_str_radix(&hex[at..at + 2], 16).unwrap())
            .collect();
        assert_eq!(wire_hash(&bytes), 0x16d2_4f76);
        // Past 16383 bytes, the length alone.
        assert_eq!(wire_hash(&vec![0; 20000]), (20000 << 2) | 0b10);
    }
}
