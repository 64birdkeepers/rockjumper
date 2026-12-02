// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Validation of function bodies, and the lowering that comes with it.
//!
//! An abstract operand stack and control frames check every body in full, with a fixed choice of
//! error and its words, as `i32.add[1] expected type i32, found i64.const of type i64`. The same
//! machine checks constant expressions ([`constant`]), and the pass emits `instr.rs`'s lowered
//! form.

use super::decode::{
    ConstExpr, ConstOp, Error, Module, Reader, Result, fail, in_bounds, limits, truncated,
};
use super::instr::{Catch, Code, Handler, Jump, LoadKind, MemArg, Op, Pair, StoreKind, split};
use super::names::{as_v8_writes, opcode, prefixed};
use super::types::{
    CompositeType, FieldType, FuncType, GlobalType, HeapType, MemType, PAGE_SIZE, RefType,
    StorageType, TableType, TagType, Universe, ValType,
};

/// Everything a body is checked against, the module's index spaces and canonical types.
///
/// A free view, so constant expressions see only what has been read so far.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Context<'a> {
    pub module: &'a Module,
    /// The canonical number of every declared type, equal exactly for the same type.
    pub canonical: &'a [u32],
}

impl<'a> Context<'a> {
    #[must_use]
    pub(crate) const fn new(module: &'a Module, canonical: &'a [u32]) -> Self {
        Self { module, canonical }
    }

    /// The type index of a function, by its index in the function space.
    #[must_use]
    pub(crate) fn func_type(&self, index: u32) -> Option<u32> {
        let imported = &self.module.imported_funcs;
        match imported.get(index as usize) {
            Some(&kind) => Some(kind),
            None => self
                .module
                .funcs
                .get(index as usize - imported.len())
                .copied(),
        }
    }

    #[must_use]
    pub(crate) fn func_count(&self) -> usize {
        self.module.imported_funcs.len() + self.module.funcs.len()
    }

    #[must_use]
    pub(crate) fn table(&self, index: u32) -> Option<TableType> {
        let imported = &self.module.imported_tables;
        match imported.get(index as usize) {
            Some(&kind) => Some(kind),
            None => self
                .module
                .tables
                .get(index as usize - imported.len())
                .map(|table| table.kind),
        }
    }

    #[must_use]
    pub(crate) fn table_count(&self) -> usize {
        self.module.imported_tables.len() + self.module.tables.len()
    }

    #[must_use]
    pub(crate) fn memory(&self, index: u32) -> Option<MemType> {
        let imported = &self.module.imported_memories;
        match imported.get(index as usize) {
            Some(&kind) => Some(kind),
            None => self
                .module
                .memories
                .get(index as usize - imported.len())
                .copied(),
        }
    }

    #[must_use]
    pub(crate) fn memory_count(&self) -> usize {
        self.module.imported_memories.len() + self.module.memories.len()
    }

    #[must_use]
    pub(crate) fn global(&self, index: u32) -> Option<GlobalType> {
        let imported = &self.module.imported_globals;
        match imported.get(index as usize) {
            Some(&kind) => Some(kind),
            None => self
                .module
                .globals
                .get(index as usize - imported.len())
                .map(|global| global.kind),
        }
    }

    #[must_use]
    pub(crate) fn global_count(&self) -> usize {
        self.module.imported_globals.len() + self.module.globals.len()
    }

    #[must_use]
    pub(crate) fn tag(&self, index: u32) -> Option<TagType> {
        let imported = &self.module.imported_tags;
        match imported.get(index as usize) {
            Some(&kind) => Some(kind),
            None => self
                .module
                .tags
                .get(index as usize - imported.len())
                .copied(),
        }
    }

    #[must_use]
    pub(crate) fn tag_count(&self) -> usize {
        self.module.imported_tags.len() + self.module.tags.len()
    }

    /// The signature at a type index, which must be one.
    pub(crate) fn signature(&self, index: u32) -> Result<&'a FuncType> {
        match self
            .module
            .types
            .get(index as usize)
            .and_then(super::types::SubType::as_func)
        {
            Some(signature) => Ok(signature),
            None => fail(0, format!("no signature at index {index}")),
        }
    }

    /// Whether `sub` is a subtype of `sup`, as every wasm assignment checks.
    pub(crate) fn matches(&self, sub: ValType, sup: ValType) -> bool {
        match (sub, sup) {
            (ValType::Ref(a), ValType::Ref(b)) => {
                (!a.nullable || b.nullable) && self.heap_matches(a.heap, b.heap)
            }
            (a, b) => a == b,
        }
    }

    /// The reference hierarchy, three roots each with a bottom, the module's types beneath.
    pub(crate) fn heap_matches(&self, sub: HeapType, sup: HeapType) -> bool {
        if sub == sup {
            return true;
        }
        let (under, over) = (self.universe(sub), self.universe(sup));
        if under != over {
            return false;
        }
        if sub.is_bottom() {
            return true;
        }
        match (sub, sup) {
            (_, HeapType::Any) => over == Universe::Internal,
            (_, HeapType::Func) => over == Universe::Func,
            (_, HeapType::Extern) => over == Universe::Extern,
            (_, HeapType::Exn) => over == Universe::Exn,
            (HeapType::I31 | HeapType::Struct | HeapType::Array, HeapType::Eq) => true,
            (HeapType::Concrete(index), HeapType::Eq) => {
                !matches!(self.composite(index), Some(CompositeType::Func(_)))
            }
            (HeapType::Concrete(index), HeapType::Struct) => {
                matches!(self.composite(index), Some(CompositeType::Struct(_)))
            }
            (HeapType::Concrete(index), HeapType::Array) => {
                matches!(self.composite(index), Some(CompositeType::Array(_)))
            }
            (HeapType::Concrete(under), HeapType::Concrete(over)) => {
                self.same(under, over) || self.declares(under, over)
            }
            _ => false,
        }
    }

    /// Which hierarchy a heap type belongs to, following a concrete type to what it defines.
    fn universe(&self, kind: HeapType) -> Universe {
        match kind {
            HeapType::Concrete(index) => match self.composite(index) {
                Some(CompositeType::Func(_)) => Universe::Func,
                Some(_) => Universe::Internal,
                None => Universe::Unknown,
            },
            other => other.universe(),
        }
    }

    fn composite(&self, index: u32) -> Option<&'a CompositeType> {
        self.module
            .types
            .get(index as usize)
            .map(|entry| &entry.composite)
    }

    /// Whether two type indices name the same type.
    fn same(&self, one: u32, other: u32) -> bool {
        match (
            self.canonical.get(one as usize),
            self.canonical.get(other as usize),
        ) {
            (Some(a), Some(b)) => a == b,
            _ => one == other,
        }
    }

    /// Whether `under` declares itself a subtype of `over`, directly or through supertypes.
    fn declares(&self, under: u32, over: u32) -> bool {
        let mut at = under;
        for _ in 0..64 {
            if self.same(at, over) {
                return true;
            }
            let Some(entry) = self.module.types.get(at as usize) else {
                return false;
            };
            match entry.supers.first() {
                Some(&next) => at = next,
                None => return false,
            }
        }
        false
    }

    /// Whether a definition may declare another its supertype.
    pub(crate) fn composite_matches(&self, sub: &CompositeType, sup: &CompositeType) -> bool {
        match (sub, sup) {
            (CompositeType::Func(below), CompositeType::Func(above)) => {
                below.params.len() == above.params.len()
                    && below.results.len() == above.results.len()
                    && above
                        .params
                        .iter()
                        .zip(below.params.iter())
                        .all(|(&wider, &narrower)| self.matches(wider, narrower))
                    && below
                        .results
                        .iter()
                        .zip(above.results.iter())
                        .all(|(&narrower, &wider)| self.matches(narrower, wider))
            }
            (CompositeType::Struct(below), CompositeType::Struct(above)) => {
                below.fields.len() >= above.fields.len()
                    && below
                        .fields
                        .iter()
                        .zip(above.fields.iter())
                        .all(|(narrower, wider)| self.field_matches(narrower, wider))
            }
            (CompositeType::Array(narrower), CompositeType::Array(wider)) => {
                self.field_matches(narrower, wider)
            }
            _ => false,
        }
    }

    /// Whether a field may stand for another, read covariantly or written exactly.
    fn field_matches(&self, sub: &FieldType, sup: &FieldType) -> bool {
        if sub.mutable != sup.mutable {
            return false;
        }
        match (sub.storage, sup.storage) {
            (StorageType::Val(narrower), StorageType::Val(wider)) => {
                self.matches(narrower, wider) && (!sub.mutable || self.matches(wider, narrower))
            }
            (narrower, wider) => narrower == wider,
        }
    }

    /// Whether a type is a function signature, which a module is said to have.
    fn has_signature(&self, index: u32) -> bool {
        matches!(self.composite(index), Some(CompositeType::Func(_)))
    }
}

/// What the bodies validated so far used.
#[derive(Clone, Copy, Debug, Default)]
struct Detected {
    legacy: bool,
    exnref: bool,
}

/// The refusal of a module that mixes the two.
const MIXED: &str = "module uses a mix of legacy and new exception handling instructions";

/// Whether a module may mix both exception handlings (`ROCKJUMPER_WASM_MIXED_EH`).
fn mixing_allowed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::switches::env("ROCKJUMPER_WASM_MIXED_EH").is_some())
}

/// Validates and lowers every body of a module.
///
/// On the collector's helpers too ([`heap::helper_threads`]), a body at a time.
///
/// # Errors
/// The first thing that is wrong, with the offset it was noticed at.
///
/// [`heap::helper_threads`]: crate::heap::helper_threads
pub(crate) fn module(module: &Module, source: &[u8], canonical: &[u32]) -> Result<Vec<Code>> {
    let context = Context::new(module, canonical);
    let count = module.bodies.len();
    let checked: Vec<std::sync::OnceLock<(Result<Code>, Detected)>> =
        (0..count).map(|_| std::sync::OnceLock::new()).collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let size = |at: usize| module.bodies[at].end - module.bodies[at].at;
    let bytes: usize = module.bodies.iter().map(|body| body.end - body.at).sum();
    // A body of a large share of the module is taken first, the largest first, so that no thread
    // is left checking one at the end while the others wait. The rest keep their order.
    let large = (bytes / LARGE_SHARE).max(1);
    let mut first: Vec<usize> = (0..count).filter(|&at| size(at) >= large).collect();
    first.sort_by_key(|&at| std::cmp::Reverse(size(at)));
    let steps = first.len() + count;
    let work = |_: usize| {
        let mut scratch = Scratch::default();
        loop {
            let taken = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if taken >= steps {
                return;
            }
            let at = match first.get(taken) {
                Some(&at) => at,
                None if size(taken - first.len()) >= large => continue,
                None => taken - first.len(),
            };
            let mut detected = Detected::default();
            let code = numbered(&context, source, at, &mut detected, &mut scratch);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a body validated on two threads keeps the first of two equal answers"
            )]
            let _ = checked[at].set((code, detected));
        }
    };
    if bytes >= PARALLEL_FROM {
        crate::heap::helper_threads::helpers().run(
            crate::heap::helper_threads::threads(),
            &work,
            || work(0),
        );
    } else {
        work(0);
    }
    let mut detected = Detected::default();
    let mut codes = Vec::with_capacity(count);
    for (at, held) in checked.into_iter().enumerate() {
        let (code, used) = held.into_inner().expect("every body was checked");
        let mixes = (used.legacy && detected.exnref) || (used.exnref && detected.legacy);
        let code = if mixes && !mixing_allowed() {
            let mut again = detected;
            numbered(&context, source, at, &mut again, &mut Scratch::default())
        } else {
            code
        }?;
        detected.legacy |= used.legacy;
        detected.exnref |= used.exnref;
        codes.push(code);
    }
    Ok(codes)
}

/// The body bytes from which [`module`] checks on more than one thread.
const PARALLEL_FROM: usize = 256 << 10;

/// The share of a module's body bytes from which [`module`] checks a body before the others.
const LARGE_SHARE: usize = 32;

/// [`function`] for body `at`, its error named with the function.
fn numbered(
    context: &Context,
    source: &[u8],
    at: usize,
    detected: &mut Detected,
    scratch: &mut Scratch,
) -> Result<Code> {
    let module = context.module;
    let body = &module.bodies[at];
    let signature = context.signature(module.funcs[at])?;
    function(context, signature, source, body, detected, scratch).map_err(|error| {
        let index = module.imported_funcs.len() as u32 + at as u32;
        let which = match module.names.funcs.get(&index) {
            Some(name) => format!("#{index}:\"{}\"", truncated(name)),
            None => format!("#{index}"),
        };
        Error::new(
            format!("Compiling function {which} failed: {}", error.message),
            error.at,
        )
    })
}

/// A constant expression of type `expected`.
///
/// # Errors
/// The first thing wrong with it.
pub(crate) fn constant(
    context: &Context,
    reader: &mut Reader,
    expected: ValType,
) -> Result<ConstExpr> {
    let at = reader.at;
    let Some(code) = reader.peek() else {
        return reader.error("Beyond end of code");
    };
    let mismatch = |found: ValType| {
        fail::<ConstExpr>(
            at + 1,
            format!("type error in constant expression[0] (expected {expected}, got {found})"),
        )
    };
    // A form followed by its `end` is the whole expression. Anything else is the first operand of a
    // longer one.
    let ends = |reader: &Reader| reader.peek() == Some(0x0b);
    let mut ahead = Reader::within(reader.bytes, at + 1, reader.bytes.len());
    match code {
        0x41 => {
            let value = ahead.i32("i32.const")?;
            if ends(&ahead) {
                if !context.matches(I32, expected) {
                    return mismatch(I32);
                }
                reader.at = ahead.at + 1;
                return Ok(ConstExpr {
                    ops: vec![ConstOp::I32(value)],
                });
            }
        }
        0xd2 => {
            let index = ahead.u32("ref.func")?;
            if ends(&ahead) {
                let Some(kind) = context.func_type(index) else {
                    return fail(at + 1, format!("function index {index} out of bounds"));
                };
                let found = ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Concrete(kind),
                });
                if !context.matches(found, expected) {
                    return mismatch(found);
                }
                reader.at = ahead.at + 1;
                return Ok(ConstExpr {
                    ops: vec![ConstOp::RefFunc(index)],
                });
            }
        }
        0xd0 => {
            let heap = ahead.heap_type_unchecked()?;
            // The error points at the instruction here, not at the type.
            in_bounds(heap, context.module.types.len(), at)?;
            if ends(&ahead) {
                let found = ValType::Ref(RefType {
                    nullable: true,
                    heap,
                });
                if !context.matches(found, expected) {
                    return mismatch(found);
                }
                reader.at = ahead.at + 1;
                return Ok(ConstExpr {
                    ops: vec![ConstOp::RefNull],
                });
            }
        }
        _ => {}
    }
    let mut detected = Detected::default();
    let signature = FuncType::new(Vec::new(), vec![expected]);
    let mut body = Body::new(
        context,
        &signature,
        Reader::within(reader.bytes, at, reader.bytes.len()),
        &mut detected,
        &mut Scratch::default(),
    );
    body.constant = Some(Vec::new());
    body.frames.push(Frame::body(vec![expected], 0));
    body.run()?;
    if body.frames.last().is_some() {
        return fail(reader.bytes.len(), "constant expression is missing 'end'");
    }
    reader.at = body.reader.at;
    Ok(ConstExpr {
        ops: body.constant.take().unwrap_or_default(),
    })
}

/// The `Type index … is out of bounds` reported for a value type naming no type, at `at`.
fn check_index(kind: ValType, types: usize, at: usize) -> Result<()> {
    match kind {
        ValType::Ref(reference) => in_bounds(reference.heap, types, at),
        _ => Ok(()),
    }
}

/// Checks and lowers one function body, written into `scratch` and handed out at its length.
fn function(
    context: &Context,
    signature: &FuncType,
    source: &[u8],
    span: &super::decode::Body,
    detected: &mut Detected,
    scratch: &mut Scratch,
) -> Result<Code> {
    let (start, end) = (span.at, span.end);
    let mut body = Body::new(
        context,
        signature,
        Reader::within(source, start, end),
        detected,
        scratch,
    );
    body.code.start = start as u32;
    body.prepare(signature)?;
    body.run()?;
    if let Some(frame) = body.frames.last() {
        // The bytes ran out with a block still open.
        if body.frames.len() > 1 {
            return fail(frame.at as usize, "unterminated control structure");
        }
        return fail(end, "function body must end with \"end\" opcode");
    }
    body.settle_branch_labels();
    let code = body.code.clone();
    body.recycle(scratch);
    Ok(code)
}

/// What one thread checks its bodies in, the room each body grew kept for the next.
///
/// A body is handed out as a clone, every table at its length, so no body keeps room to grow and
/// the tables are not grown again from nothing for each body.
#[derive(Default)]
pub(crate) struct Scratch {
    code: Code,
    stack: Vec<Slot>,
    frames: Vec<Frame>,
    locals: Vec<Local>,
    init_stack: Vec<u32>,
}

/// `held` emptied, its room kept, and taken out of where it was.
fn emptied<T>(held: &mut Vec<T>) -> Vec<T> {
    let mut taken = std::mem::take(held);
    taken.clear();
    taken
}

/// A type on the abstract stack and its producer, `Unknown` the unconstrained value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Slot {
    Known(ValType, Producer),
    Unknown,
}

/// The instruction that made a value, for a type error's wording and place.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
struct Producer {
    /// The instruction, numbered as [`opcode`] takes it.
    op: u32,
    /// Where it starts in the module.
    at: u32,
}

/// What kind of block a control frame belongs to.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FrameKind {
    Block,
    Loop,
    If,
    Else,
    /// A legacy `try`, before any of its `catch` clauses.
    Try,
    /// The same frame once a `catch` has begun. `rethrow` may name one of these.
    Caught,
    /// The same once its `catch_all` has begun, after which no clause may follow.
    CaughtAll,
    /// A `try_table`.
    TryTable,
    /// The frame for the function body itself, or for a constant expression.
    Body,
}

/// What a branch, return or end checks the stack against.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Merge {
    Branch,
    Return,
    Fallthru,
    Constant,
}

impl Merge {
    const fn name(self) -> &'static str {
        match self {
            Self::Branch => "branch",
            Self::Return => "return",
            Self::Fallthru => "fallthru",
            Self::Constant => "constant expression",
        }
    }
}

/// One open block.
struct Frame {
    kind: FrameKind,
    params: Vec<ValType>,
    results: Vec<ValType>,
    /// The block's parameters as entered, what an `else` restarts from.
    start: Vec<Slot>,
    /// The instruction that opened it.
    op: u32,
    at: u32,
    /// How tall the abstract stack was when the block was entered, its parameters excluded.
    height: usize,
    /// The two real stack heights at the same point.
    num_height: u32,
    ref_height: u32,
    /// Whether the rest of this block is unreachable, and so type-checks against anything.
    unreachable: bool,
    /// Whether nothing inside this block can run, though it is type-checked as live.
    suppressed: bool,
    /// Where the label is, once known. A loop's is known immediately. A block's at its `end`.
    label: Option<u32>,
    /// Which entry of `Code::labels` that is, for the compiler's sake.
    label_at: Option<u32>,
    /// The instructions that branch here and are waiting for the label.
    pending: Vec<Patch>,
    /// For an `if`, the conditional branch to point at the `else` or `end`.
    otherwise: Option<Patch>,
    /// How many locals had been written when this block was opened.
    init_height: usize,
    /// For a `try_table` or legacy `try`, its `Code::handlers` entry.
    handler: Option<u32>,
}

impl Frame {
    /// The frame of a function body, or of a constant expression, whose results are `results`.
    fn body(results: Vec<ValType>, at: u32) -> Self {
        Self {
            kind: FrameKind::Body,
            params: Vec::new(),
            results,
            start: Vec::new(),
            op: 0,
            at,
            height: 0,
            num_height: 0,
            ref_height: 0,
            unreachable: false,
            suppressed: false,
            label: None,
            label_at: None,
            pending: Vec::new(),
            otherwise: None,
            init_height: 0,
            handler: None,
        }
    }

    /// The types a branch to this label carries, a loop's parameters, otherwise its results.
    fn label_types(&self) -> &[ValType] {
        match self.kind {
            FrameKind::Loop => &self.params,
            _ => &self.results,
        }
    }
}

/// One instruction whose target is not known yet.
#[derive(Clone, Copy, Debug)]
struct Patch {
    /// Which instruction.
    op: u32,
    /// Which `br_on_cast` record is waiting for this label.
    cast: Option<u32>,
    /// Which jump record carries its stack adjustment, when it has one.
    jump: Option<u32>,
    /// Which `try_table` clause waits for this label.
    catch: Option<(u32, u32)>,
}

/// The state of one body being checked and emitted.
struct Body<'a, 'b> {
    context: &'b Context<'a>,
    reader: Reader<'a>,
    /// The instruction being read, which pushed values are made by.
    current: Producer,
    code: Code,
    stack: Vec<Slot>,
    frames: Vec<Frame>,
    /// Where each local lives, which of the two stacks, and at which index.
    locals: Vec<Local>,
    /// Which locals were written since the enclosing block began, undone at its `end`.
    init_stack: Vec<u32>,
    num_height: u32,
    ref_height: u32,
    /// For a constant expression, the list it lowers to, `None` for a body.
    constant: Option<Vec<ConstOp>>,
    detected: &'b mut Detected,
}

#[derive(Clone, Copy, Debug)]
struct Local {
    kind: ValType,
    slot: u32,
    /// Whether it holds something yet, a non-nullable local starting empty.
    initialized: bool,
}

impl<'a, 'b> Body<'a, 'b> {
    fn new(
        context: &'b Context<'a>,
        signature: &FuncType,
        reader: Reader<'a>,
        detected: &'b mut Detected,
        scratch: &mut Scratch,
    ) -> Self {
        let mut code = std::mem::take(&mut scratch.code);
        code.reset(signature);
        Self {
            context,
            reader,
            current: Producer::default(),
            code,
            stack: emptied(&mut scratch.stack),
            frames: emptied(&mut scratch.frames),
            locals: emptied(&mut scratch.locals),
            init_stack: emptied(&mut scratch.init_stack),
            num_height: 0,
            ref_height: 0,
            constant: None,
            detected,
        }
    }
}

impl Body<'_, '_> {
    /// Gives its tables' room back to `scratch` for the next body.
    fn recycle(self, scratch: &mut Scratch) {
        scratch.code = self.code;
        scratch.stack = self.stack;
        scratch.frames = self.frames;
        scratch.locals = self.locals;
        scratch.init_stack = self.init_stack;
    }

    /// Throws away every branch recording a compiler can work out itself.
    fn settle_branch_labels(&mut self) {
        let mut shared = rustc_hash::FxHashMap::default();
        for label in &self.code.labels {
            *shared.entry(label.pc).or_insert(0u32) += 1;
        }
        let labels = &self.code.labels;
        self.code.branch_labels.retain(|&(_, at)| {
            shared
                .get(&labels[at as usize].pc)
                .is_some_and(|&count| count > 1)
        });
        self.code.branch_labels.sort_unstable();
        self.code.branch_labels.dedup();
        self.code.branch_labels.shrink_to_fit();
    }

    /// Reads the local declarations and lays the frame out.
    fn prepare(&mut self, signature: &FuncType) -> Result<()> {
        for &kind in &signature.params {
            self.add_local(kind);
        }
        for local in &mut self.locals {
            local.initialized = true;
        }
        let (num_params, ref_params) = split(&signature.params);
        self.code.num_params = num_params;
        self.code.ref_params = ref_params;
        let (num_results, ref_results) = split(&signature.results);
        self.code.num_results = num_results;
        self.code.ref_results = ref_results;
        self.code.ref_local_start = ref_params;

        let at = self.reader.at;
        let groups = self.reader.u32("local decls count")?;
        // Every entry is at least two bytes, a count and a type, counted from where the
        // declarations begin.
        if (self.reader.bytes.len() - at) / 2 < groups as usize {
            return fail(at, "local decls count bigger than remaining function size");
        }
        let mut total = signature.params.len() as u64;
        for _ in 0..groups {
            let at = self.reader.at;
            let count = self.reader.u32("local count")?;
            if u64::from(count) > limits::LOCALS - total {
                return fail(at, "local count too large");
            }
            let kind = self.value_type()?;
            total += u64::from(count);
            for _ in 0..count {
                self.add_local(kind);
            }
        }
        self.code.num_locals = self.num_height;
        self.code.ref_locals = self.ref_height;
        // The body itself is a block whose results are the function's.
        self.frames.push(Frame::body(
            signature.results.to_vec(),
            self.reader.at as u32,
        ));
        // Locals are not operands, the two stacks start above them.
        self.num_height = 0;
        self.ref_height = 0;
        Ok(())
    }

    /// Whether a local of this type holds something before any write.
    fn defaultable(kind: ValType) -> bool {
        !matches!(kind, ValType::Ref(reference) if !reference.nullable)
    }

    fn add_local(&mut self, kind: ValType) {
        let slot = if kind.is_ref() {
            let slot = self.ref_height;
            self.ref_height += 1;
            slot
        } else {
            let slot = self.num_height;
            self.num_height += kind.slots();
            for _ in 0..kind.slots() {
                self.code.num_local_types.push(kind);
            }
            slot
        };
        // A declared local holds its default, if its type has one. Parameters are marked by
        // `prepare` once they are all in, a parameter always holds what the caller passed.
        self.locals.push(Local {
            kind,
            slot,
            initialized: Self::defaultable(kind),
        });
    }

    /// Undoes every local written inside a block that is now over.
    fn revert_locals(&mut self, to: usize) {
        while self.init_stack.len() > to {
            let index = self.init_stack.pop().expect("checked");
            self.locals[index as usize].initialized = false;
        }
    }

    /// Records that a local now holds something.
    fn initialize(&mut self, index: u32) {
        if !self.locals[index as usize].initialized {
            self.locals[index as usize].initialized = true;
            self.init_stack.push(index);
        }
    }

    fn types(&self) -> usize {
        self.context.module.types.len()
    }

    /// A value type, its index checked, an exception type refused after legacy handling.
    fn value_type(&mut self) -> Result<ValType> {
        let at = self.reader.at;
        let kind = self.reader.value_type_unchecked()?;
        self.exception_type(kind, at)?;
        check_index(kind, self.types(), at)?;
        Ok(kind)
    }

    /// A heap type, the same way.
    fn heap_type(&mut self) -> Result<HeapType> {
        let at = self.reader.at;
        let heap = self.reader.heap_type_unchecked()?;
        self.exception_type(
            ValType::Ref(RefType {
                nullable: true,
                heap,
            }),
            at,
        )?;
        in_bounds(heap, self.types(), at)?;
        Ok(heap)
    }

    /// Notes an exception type, which legacy exception handling may not mix with.
    fn exception_type(&mut self, kind: ValType, at: usize) -> Result<()> {
        if let ValType::Ref(reference) = kind
            && matches!(reference.heap, HeapType::Exn | HeapType::NoExn)
        {
            self.new_exceptions(at)?;
        }
        Ok(())
    }

    /// An instruction of the new exception handling, or one of its types.
    fn new_exceptions(&mut self, at: usize) -> Result<()> {
        if self.detected.legacy && !mixing_allowed() {
            return fail(at, MIXED);
        }
        self.detected.exnref = true;
        Ok(())
    }

    /// An instruction of the legacy exception handling.
    fn legacy_exceptions(&mut self) -> Result<()> {
        if self.detected.exnref && !mixing_allowed() {
            return self.here(MIXED);
        }
        self.detected.legacy = true;
        Ok(())
    }

    /// An index immediate, where it is, and what it is.
    fn index(&mut self, name: &str) -> Result<(usize, u32)> {
        let at = self.reader.at;
        Ok((at, self.reader.u32(name)?))
    }

    /// A failure at the instruction being read.
    fn here<T>(&self, message: impl Into<String>) -> Result<T> {
        fail(self.current.at as usize, message)
    }

    /// The name of the instruction being read.
    fn name(&self) -> &'static str {
        opcode(self.current.op)
    }
}

impl Body<'_, '_> {
    /// Whether the code being read can be reached, dead code still checked but not emitted.
    fn dead(&self) -> bool {
        self.frames.last().is_some_and(|frame| frame.unreachable)
    }

    /// Whether anything emitted here could run.
    fn suppressed(&self) -> bool {
        self.frames.last().is_some_and(|frame| frame.suppressed)
    }

    /// Whether an instruction is written down, never for a constant expression.
    fn writing(&self) -> bool {
        !self.dead() && !self.suppressed() && self.constant.is_none()
    }

    /// Where the current block's operands begin on the abstract stack.
    fn floor(&self) -> usize {
        self.frames.last().map_or(0, |frame| frame.height)
    }

    fn push(&mut self, kind: ValType) {
        let current = self.current;
        self.push_from(kind, current);
    }

    /// Pushes a value made by `producer` rather than by the instruction being read.
    fn push_from(&mut self, kind: ValType, producer: Producer) {
        if self.writing() {
            if kind.is_ref() {
                self.code.touches_references = true;
                self.ref_height += 1;
                self.code.max_ref = self.code.max_ref.max(self.ref_height);
            } else {
                self.num_height += kind.slots();
                self.code.max_num = self.code.max_num.max(self.num_height);
            }
        }
        self.stack.push(Slot::Known(kind, producer));
    }

    fn push_slot(&mut self, slot: Slot) {
        match slot {
            Slot::Known(kind, producer) => self.push_from(kind, producer),
            Slot::Unknown => self.stack.push(Slot::Unknown),
        }
    }

    fn push_all(&mut self, types: &[ValType]) {
        for kind in types {
            self.push(*kind);
        }
    }

    /// Takes the top value off, with the real stacks' heights.
    fn take(&mut self) -> Slot {
        let slot = self.stack.pop().expect("the caller counted");
        if self.writing()
            && let Slot::Known(kind, _) = slot
        {
            if kind.is_ref() {
                self.ref_height = self.ref_height.saturating_sub(1);
            } else {
                self.num_height = self.num_height.saturating_sub(kind.slots());
            }
        }
        slot
    }

    /// Too few arguments.
    fn not_enough<T>(&self, needed: usize, actual: usize) -> Result<T> {
        self.here(format!(
            "not enough arguments on the stack for {} (need {needed}, got {actual})",
            self.name()
        ))
    }

    /// Operand `index` not what was wanted.
    fn pop_type_error<T>(
        &self,
        index: usize,
        kind: ValType,
        producer: Producer,
        wanted: &str,
    ) -> Result<T> {
        let message = format!(
            "{}[{index}] expected {wanted}, found {} of type {kind}",
            self.name(),
            opcode(producer.op)
        );
        fail(producer.at as usize, message)
    }

    /// One value, whatever it is.
    fn pop(&mut self) -> Result<Slot> {
        if self.stack.len() <= self.floor() {
            if !self.dead() {
                return self.not_enough(1, 0);
            }
            return Ok(Slot::Unknown);
        }
        Ok(self.take())
    }

    /// The instruction's operands, deepest first, each checked.
    fn pop_types(&mut self, types: &[ValType]) -> Result<()> {
        self.check_operands(types)?;
        for _ in 0..types.len().min(self.stack.len() - self.floor()) {
            self.take();
        }
        Ok(())
    }

    /// The same, keeping what came off in push order.
    fn pop_types_kept(&mut self, types: &[ValType]) -> Result<Vec<Slot>> {
        self.check_operands(types)?;
        let present = types.len().min(self.stack.len() - self.floor());
        let mut taken = vec![Slot::Unknown; types.len()];
        for at in (types.len() - present..types.len()).rev() {
            taken[at] = self.take();
        }
        Ok(taken)
    }

    /// One operand of one type, without a list.
    fn pop_type(&mut self, expected: ValType) -> Result<Slot> {
        self.check_operands(&[expected])?;
        Ok(if self.stack.len() > self.floor() {
            self.take()
        } else {
            Slot::Unknown
        })
    }

    /// Checks the operands where they stand.
    fn check_operands(&self, types: &[ValType]) -> Result<()> {
        let available = self.stack.len() - self.floor();
        if available < types.len() && !self.dead() {
            return self.not_enough(types.len(), available);
        }
        let missing = types.len().saturating_sub(available);
        let from = self.stack.len() + missing - types.len();
        for (k, &expected) in types.iter().enumerate().skip(missing) {
            if let Slot::Known(kind, producer) = self.stack[from + k - missing]
                && !self.context.matches(kind, expected)
            {
                return self.pop_type_error(k, kind, producer, &format!("type {expected}"));
            }
        }
        Ok(())
    }

    /// A reference of any type, `None` in polymorphic code.
    fn pop_reference(&mut self, wanted: &str) -> Result<Option<RefType>> {
        match self.pop()? {
            Slot::Unknown => Ok(None),
            Slot::Known(ValType::Ref(kind), _) => Ok(Some(kind)),
            Slot::Known(kind, producer) => self.pop_type_error(0, kind, producer, wanted),
        }
    }

    /// Checks the stack top against a branch's, return's or fallthrough's types.
    fn check_merge(
        &mut self,
        types: &[ValType],
        strict: bool,
        merge: Merge,
        fill: bool,
        rewrite: bool,
    ) -> Result<()> {
        let arity = types.len();
        let actual = self.stack.len() - self.floor();
        let name = merge.name();
        if !self.dead() || self.constant.is_some() {
            if if strict {
                actual != arity
            } else {
                actual < arity
            } {
                return self.here(format!(
                    "expected {arity} elements on the stack for {name}, found {actual}"
                ));
            }
            let base = self.stack.len() - arity;
            for (at, &expected) in types.iter().enumerate() {
                if let Slot::Known(kind, _) = self.stack[base + at] {
                    if !self.context.matches(kind, expected) {
                        return self.here(format!(
                            "type error in {name}[{at}] (expected {expected}, got {kind})"
                        ));
                    }
                    if rewrite {
                        self.stack[base + at] = Slot::Known(expected, self.current);
                    }
                }
            }
            return Ok(());
        }
        if strict && actual > arity {
            return self.here(format!(
                "expected {arity} elements on the stack for {name}, found {actual}"
            ));
        }
        for (depth, at) in (0..arity).rev().enumerate() {
            if depth >= actual {
                break;
            }
            if let Slot::Known(kind, producer) = self.stack[self.stack.len() - 1 - depth]
                && !self.context.matches(kind, types[at])
            {
                return self.pop_type_error(at, kind, producer, &format!("type {}", types[at]));
            }
        }
        if fill && actual < arity {
            let floor = self.floor();
            let made: Vec<Slot> = types[..arity - actual]
                .iter()
                .map(|&kind| Slot::Known(kind, self.current))
                .collect();
            self.stack.splice(floor..floor, made);
        }
        Ok(())
    }

    /// Marks the rest of the block unreachable.
    fn mark_unreachable(&mut self) {
        let Some(frame) = self.frames.last_mut() else {
            return;
        };
        frame.unreachable = true;
        let height = frame.height;
        let (num, refs) = (frame.num_height, frame.ref_height);
        self.stack.truncate(height);
        self.num_height = num;
        self.ref_height = refs;
    }

    fn emit(&mut self, op: Op) -> u32 {
        if !self.writing() {
            return u32::MAX;
        }
        self.code.ops.push(op);
        self.code.positions.push(self.current.at);
        self.code.ops.len() as u32 - 1
    }

    fn here_pc(&self) -> u32 {
        self.code.ops.len() as u32
    }
}

/// Which of the branching instructions is being emitted, since they differ only in the opcode.
#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchKind {
    Always,
    IfTrue,
    OnNull,
    OnNonNull,
}

impl Body<'_, '_> {
    /// A branch depth naming an open block.
    fn depth(&mut self) -> Result<(u32, usize)> {
        let (at, depth) = self.index("branch depth")?;
        match self.frames.len().checked_sub(depth as usize + 1) {
            Some(frame) if (depth as usize) < self.frames.len() => Ok((depth, frame)),
            _ => fail(at, format!("invalid branch depth: {depth}")),
        }
    }

    /// What the label at `depth` carries.
    fn label_types(&self, depth: u32) -> Vec<ValType> {
        self.frames[self.frames.len() - depth as usize - 1]
            .label_types()
            .to_vec()
    }

    /// Emits a branch with the stack adjustment it needs.
    fn branch(&mut self, depth: u32, kind: BranchKind) {
        let types = self.label_types(depth);
        let at = self.frames.len() - depth as usize - 1;
        let is_body = self.frames[at].kind == FrameKind::Body;
        let (target_num, target_ref) = (self.frames[at].num_height, self.frames[at].ref_height);
        let (arity_num, arity_ref) = split(&types);

        if !self.writing() {
            return;
        }
        // A branch out of the function body is a return, whatever it is spelled.
        if is_body && kind == BranchKind::Always {
            self.emit(Op::Return);
            return;
        }
        let simple =
            self.num_height == target_num + arity_num && self.ref_height == target_ref + arity_ref;
        let jump = if simple {
            None
        } else {
            self.code.jumps.push(Jump {
                pc: 0,
                label: 0,
                num_height: target_num,
                ref_height: target_ref,
                num_arity: arity_num as u16,
                ref_arity: arity_ref as u16,
            });
            Some(self.code.jumps.len() as u32 - 1)
        };
        let operand = jump.unwrap_or(0);
        let op = match (kind, simple) {
            (BranchKind::Always, true) => Op::Br(operand),
            (BranchKind::Always, false) => Op::BrCopy(operand),
            (BranchKind::IfTrue, true) => Op::BrIf(operand),
            (BranchKind::IfTrue, false) => Op::BrIfCopy(operand),
            (BranchKind::OnNull, true) => Op::BrOnNull(operand),
            (BranchKind::OnNull, false) => Op::BrOnNullCopy(operand),
            (BranchKind::OnNonNull, true) => Op::BrOnNonNull(operand),
            (BranchKind::OnNonNull, false) => Op::BrOnNonNullCopy(operand),
        };
        let index = self.emit(op);
        let patch = Patch {
            op: index,
            jump,
            catch: None,
            cast: None,
        };
        self.resolve(at, patch);
    }

    /// Points a branch at its label, now or later.
    fn resolve(&mut self, frame: usize, patch: Patch) {
        match (self.frames[frame].label, self.frames[frame].label_at) {
            (Some(label), Some(at)) => self.apply(patch, label, at),
            _ => self.frames[frame].pending.push(patch),
        }
    }

    /// Writes a label into one waiting instruction.
    fn apply(&mut self, patch: Patch, label: u32, at: u32) {
        if let Some(index) = patch.cast {
            let record = &mut self.code.cast_branches[index as usize].jump;
            record.pc = label;
            record.label = at;
            return;
        }
        if let Some((handler, clause)) = patch.catch {
            self.code.handlers[handler as usize].catches[clause as usize].pc = label;
            return;
        }
        // A stack-adjusting branch records its label, others are named by position.
        if let Some(jump) = patch.jump {
            self.code.jumps[jump as usize].pc = label;
            self.code.jumps[jump as usize].label = at;
            return;
        }
        if patch.op == u32::MAX {
            return;
        }
        self.code.branch_labels.push((patch.op, at));
        let op = &mut self.code.ops[patch.op as usize];
        *op = match *op {
            Op::Br(_) => Op::Br(label),
            Op::BrIf(_) => Op::BrIf(label),
            Op::BrIfNot(_) => Op::BrIfNot(label),
            Op::BrOnNull(_) => Op::BrOnNull(label),
            Op::BrOnNonNull(_) => Op::BrOnNonNull(label),
            other => other,
        };
    }

    /// A block type.
    fn blocktype(&mut self) -> Result<(Vec<ValType>, Vec<ValType>)> {
        let at = self.reader.at;
        // A negative number here is a value type written in place. A non-negative one is a type
        // index. Reading it as a signed 33-bit number is what tells the two apart.
        let code =
            Reader::within(self.reader.bytes, at, self.reader.bytes.len()).i33("block type")?;
        if code >= 0 {
            self.reader.i33("block type")?;
            let index = code as u32;
            if !self.context.has_signature(index) {
                return fail(
                    at,
                    format!("block type index {index} is not a signature definition"),
                );
            }
            let signature = self.context.signature(index)?;
            return Ok((signature.params.to_vec(), signature.results.to_vec()));
        }
        if code < -64 {
            return fail(at, format!("invalid block type {code}"));
        }
        if (code as u8) & 0x7f == 0x40 {
            self.reader.at += 1;
            return Ok((Vec::new(), Vec::new()));
        }
        let kind = self.value_type()?;
        Ok((Vec::new(), vec![kind]))
    }

    /// Opens a block, checking that its parameters are on the stack.
    fn open(&mut self, kind: FrameKind, params: &[ValType], results: Vec<ValType>) -> Result<()> {
        // The parameters stay where they are, and become the block's own values, of the types it
        // declares and still made by what made them.
        let start: Vec<Slot> = self
            .pop_types_kept(params)?
            .into_iter()
            .zip(params.iter())
            .map(|(slot, &kind)| match slot {
                Slot::Known(_, producer) => Slot::Known(kind, producer),
                Slot::Unknown => Slot::Known(kind, self.current),
            })
            .collect();
        let frame = Frame {
            kind,
            height: self.stack.len(),
            num_height: self.num_height,
            ref_height: self.ref_height,
            op: self.current.op,
            at: self.current.at,
            // A new block is live as far as the type checker is concerned, whatever surrounds it.
            unreachable: false,
            suppressed: self.dead() || self.suppressed(),
            label: (kind == FrameKind::Loop).then(|| {
                let pc = self.here_pc();
                self.code.labels.push(super::instr::Label {
                    pc,
                    types: params.into(),
                });
                pc
            }),
            label_at: (kind == FrameKind::Loop).then(|| self.code.labels.len() as u32 - 1),
            pending: Vec::new(),
            otherwise: None,
            init_height: self.init_stack.len(),
            handler: None,
            params: params.to_vec(),
            results,
            start: start.clone(),
        };
        self.frames.push(frame);
        for slot in start {
            self.push_slot(slot);
        }
        Ok(())
    }
}

use ValType::{F32, F64, I32, I64};

impl<'a> Body<'a, '_> {
    /// One instruction with a fixed shape, pop these, emit that, push those.
    fn simple(&mut self, op: Op, params: &[ValType], results: &[ValType]) -> Result<()> {
        self.pop_types(params)?;
        self.emit(op);
        self.push_all(results);
        Ok(())
    }

    /// Walks the body to its end, or a constant expression to its `end`.
    fn run(&mut self) -> Result<()> {
        while !self.frames.is_empty() && !self.reader.is_empty() {
            let at = self.reader.at as u32;
            let op = self.reader.u8()?;
            self.current = Producer {
                op: u32::from(op),
                at,
            };
            if self.constant.is_some() {
                self.constant_instruction(op)?;
            } else {
                self.instruction(op)?;
            }
        }
        Ok(())
    }

    /// One instruction of a constant expression, checked and written down.
    fn constant_instruction(&mut self, op: u8) -> Result<()> {
        let lowered = match op {
            0x0b => {
                self.end()?;
                return Ok(());
            }
            0x41 => {
                let value = self.reader.i32("immi32")?;
                self.push(I32);
                ConstOp::I32(value)
            }
            0x42 => {
                let value = self.reader.i64("immi64")?;
                self.push(I64);
                ConstOp::I64(value)
            }
            0x43 => {
                let bits = self.reader.fixed32("immf32")?;
                self.push(F32);
                ConstOp::F32(bits)
            }
            0x44 => {
                let bits = self.reader.fixed64("immf64")?;
                self.push(F64);
                ConstOp::F64(bits)
            }
            0x23 => {
                let (at, index) = self.index("global index")?;
                let Some(global) = self.context.global(index) else {
                    return fail(at, format!("Invalid global index: {index}"));
                };
                if global.mutable {
                    return fail(at, "mutable globals cannot be used in constant expressions");
                }
                self.push(global.content);
                ConstOp::GlobalGet(index)
            }
            0xd0 => {
                let heap = self.heap_type()?;
                self.push(ValType::Ref(RefType {
                    nullable: true,
                    heap,
                }));
                ConstOp::RefNull
            }
            0xd2 => {
                let (at, index) = self.index("function index")?;
                let Some(kind) = self.context.func_type(index) else {
                    return fail(at, format!("function index #{index} is out of bounds"));
                };
                self.push(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Concrete(kind),
                }));
                ConstOp::RefFunc(index)
            }
            0x6a..=0x6c => {
                self.pop_types(&[I32, I32])?;
                self.push(I32);
                [ConstOp::I32Add, ConstOp::I32Sub, ConstOp::I32Mul][usize::from(op - 0x6a)]
            }
            0x7c..=0x7e => {
                self.pop_types(&[I64, I64])?;
                self.push(I64);
                [ConstOp::I64Add, ConstOp::I64Sub, ConstOp::I64Mul][usize::from(op - 0x7c)]
            }
            0xfb => match self.constant_gc()? {
                Some(lowered) => lowered,
                None => return Ok(()),
            },
            0xfd => {
                let code = self.prefixed_opcode(0xfd)?;
                if code != 12 {
                    return self.not_constant();
                }
                let mut sixteen = [0u8; 16];
                sixteen.copy_from_slice(self.reader.bytes(16)?);
                self.push(ValType::V128);
                ConstOp::V128(u128::from_le_bytes(sixteen))
            }
            0xfe => {
                self.prefixed_opcode(0xfe)?;
                return self.not_constant();
            }
            _ if opcode(u32::from(op)) == "invalid opcode" => {
                return self.here(format!("Invalid opcode {op:#x}"));
            }
            _ => return self.not_constant(),
        };
        self.constant.as_mut().expect("constant mode").push(lowered);
        Ok(())
    }

    /// The GC instructions a constant expression may hold.
    fn constant_gc(&mut self) -> Result<Option<ConstOp>> {
        let code = self.prefixed_opcode(0xfb)?;
        let lowered = match code {
            0 | 1 => {
                let index = self.struct_index()?;
                let fields = self.struct_fields(index);
                if code == 0 {
                    let types: Vec<ValType> = fields
                        .iter()
                        .map(|field| field.storage.unpacked())
                        .collect();
                    self.pop_types(&types)?;
                } else {
                    self.check_defaultable_fields(index, fields)?;
                }
                self.push(concrete(index, false));
                if code == 0 {
                    ConstOp::StructNew(index)
                } else {
                    ConstOp::StructNewDefault(index)
                }
            }
            6 | 7 => {
                let index = self.array_index()?;
                let element = self.array_field(index);
                if code == 6 {
                    self.pop_types(&[element.storage.unpacked(), I32])?;
                } else {
                    self.check_defaultable_element(index, element)?;
                    self.pop_types(&[I32])?;
                }
                self.push(concrete(index, false));
                if code == 6 {
                    ConstOp::ArrayNew(index)
                } else {
                    ConstOp::ArrayNewDefault(index)
                }
            }
            8 => {
                let (index, count) = self.array_new_fixed()?;
                ConstOp::ArrayNewFixed(index, count)
            }
            26 | 27 => {
                self.convert_extern(code == 26)?;
                if code == 26 {
                    ConstOp::AnyConvertExtern
                } else {
                    ConstOp::ExternConvertAny
                }
            }
            28 => {
                self.pop_types(&[I32])?;
                self.push(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::I31,
                }));
                ConstOp::RefI31
            }
            _ if opcode(self.current.op) == "invalid opcode" => {
                return self.here(format!("invalid gc opcode: {:x}", as_v8_writes(0xfb, code)));
            }
            _ => return self.not_constant(),
        };
        Ok(Some(lowered))
    }

    /// The refusal of an instruction a constant expression may not hold.
    fn not_constant<T>(&self) -> Result<T> {
        self.here(format!(
            "opcode {} is not allowed in constant expressions",
            self.name()
        ))
    }

    /// The number after a prefix.
    fn prefixed_opcode(&mut self, prefix: u8) -> Result<u32> {
        let code = self.reader.u32("prefixed opcode index")?;
        if code > 0xfff {
            return self.here(format!("Invalid prefixed opcode {code}"));
        }
        self.current.op = prefixed(prefix, code);
        Ok(code)
    }

    fn instruction(&mut self, op: u8) -> Result<()> {
        match op {
            0x00 => {
                self.emit(Op::Unreachable);
                self.mark_unreachable();
            }
            0x01 => {}
            0x02 => {
                let (params, results) = self.blocktype()?;
                self.open(FrameKind::Block, &params, results)?;
            }
            0x03 => {
                let (params, results) = self.blocktype()?;
                self.open(FrameKind::Loop, &params, results)?;
            }
            0x04 => {
                let (params, results) = self.blocktype()?;
                self.pop_type(I32)?;
                self.open(FrameKind::If, &params, results)?;
                // The conditional branch that skips the consequent. Where it goes is not known
                // until the `else` or the `end`.
                let index = self.emit(Op::BrIfNot(0));
                self.frames.last_mut().expect("just opened").otherwise = Some(Patch {
                    op: index,
                    jump: None,
                    catch: None,
                    cast: None,
                });
            }
            0x08 => {
                let (tag, signature) = self.tag_immediate()?;
                self.pop_types(&signature.params)?;
                self.emit(Op::Throw(tag));
                self.mark_unreachable();
            }
            0x0a => {
                self.new_exceptions(self.current.at as usize)?;
                self.pop_type(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Exn,
                }))?;
                self.emit(Op::ThrowRef);
                self.mark_unreachable();
            }
            0x1f => self.try_table()?,
            // The legacy exception handling, which older toolchains still emit.
            0x06 => {
                self.legacy_exceptions()?;
                let (params, results) = self.blocktype()?;
                let here = self.here_pc();
                self.open(FrameKind::Try, &params, results)?;
                if self.writing() {
                    self.code.handlers.push(Handler {
                        start: here,
                        end: u32::MAX,
                        catches: Vec::new(),
                        delegate: None,
                    });
                    let index = self.code.handlers.len() as u32 - 1;
                    self.frames.last_mut().expect("just opened").handler = Some(index);
                }
            }
            0x07 => {
                self.legacy_exceptions()?;
                let (tag, signature) = self.tag_immediate()?;
                self.clause(Some((tag, signature.params.to_vec())))?;
            }
            0x19 => {
                self.legacy_exceptions()?;
                self.clause(None)?;
            }
            0x18 => {
                self.legacy_exceptions()?;
                self.delegate()?;
            }
            0x09 => {
                self.legacy_exceptions()?;
                let (_, at) = self.depth()?;
                if !matches!(
                    self.frames[at].kind,
                    FrameKind::Caught | FrameKind::CaughtAll
                ) {
                    return self.here("rethrow not targeting catch or catch-all");
                }
                let where_it_is = self.frames[at].ref_height;
                self.emit(Op::Rethrow(where_it_is));
                self.mark_unreachable();
            }
            0x05 => self.otherwise()?,
            0x0b => self.end()?,
            0x0c => {
                let (depth, _) = self.depth()?;
                let types = self.label_types(depth);
                self.check_merge(&types, false, Merge::Branch, false, false)?;
                self.branch(depth, BranchKind::Always);
                self.mark_unreachable();
            }
            0x0d => {
                let (depth, _) = self.depth()?;
                let types = self.label_types(depth);
                self.pop_type(I32)?;
                self.check_merge(&types, false, Merge::Branch, true, true)?;
                self.branch(depth, BranchKind::IfTrue);
            }
            0x0e => self.br_table()?,
            0x0f => {
                let results = self.code.signature.results.to_vec();
                self.check_merge(&results, false, Merge::Return, false, false)?;
                self.emit(Op::Return);
                self.mark_unreachable();
            }
            0x10 => {
                let (index, signature) = self.function_immediate()?;
                self.pop_types(&signature.params)?;
                self.emit(Op::Call(index));
                self.push_all(&signature.results);
            }
            0x11 => self.call_indirect(false)?,
            0x12 => {
                let (index, signature) = self.function_immediate()?;
                self.check_tail(signature, "tail call type error")?;
                self.pop_types(&signature.params)?;
                self.emit(Op::ReturnCall(index));
                self.mark_unreachable();
            }
            0x13 => self.call_indirect(true)?,
            0x14 | 0x15 => self.call_ref(op == 0x15)?,

            0x1a => {
                match self.pop()? {
                    Slot::Known(kind, _) if kind.is_ref() => self.emit(Op::DropRef),
                    Slot::Known(ValType::V128, _) => self.emit(Op::DropV128),
                    _ => self.emit(Op::Drop),
                };
            }
            0x1b => self.select()?,
            0x1c => {
                let at = self.reader.at;
                let count = self.reader.u32("number of select types")?;
                if count != 1 {
                    return fail(
                        at,
                        "Invalid number of types. Select accepts exactly one type",
                    );
                }
                let kind = self.reader.value_type_unchecked()?;
                self.exception_type(kind, at)?;
                // The error points at the count here, where other value types point at themselves.
                check_index(kind, self.types(), at)?;
                self.pop_types(&[kind, kind, I32])?;
                self.emit(match kind {
                    ValType::Ref(_) => Op::SelectRef,
                    ValType::V128 => Op::SelectV128,
                    _ => Op::Select,
                });
                self.push(kind);
            }

            0x20..=0x22 => {
                let (at, index) = self.index("local index")?;
                let Some(&local) = self.locals.get(index as usize) else {
                    return fail(at, format!("invalid local index: {index}"));
                };
                let is_ref = local.kind.is_ref();
                let wide = local.kind == ValType::V128;
                // Only a read needs the local to hold something. `local.tee` writes and then
                // reads what it just wrote, so it needs nothing there first.
                if op == 0x20 && !local.initialized {
                    return self.here(format!("uninitialized non-defaultable local: {index}"));
                }
                match op {
                    0x20 => {
                        self.emit(if is_ref {
                            Op::LocalGetRef(local.slot)
                        } else if wide {
                            Op::LocalGetV128(local.slot)
                        } else {
                            Op::LocalGet(local.slot)
                        });
                        self.push(local.kind);
                    }
                    0x21 => {
                        self.pop_type(local.kind)?;
                        self.initialize(index);
                        self.emit(if is_ref {
                            Op::LocalSetRef(local.slot)
                        } else if wide {
                            Op::LocalSetV128(local.slot)
                        } else {
                            Op::LocalSet(local.slot)
                        });
                    }
                    _ => {
                        self.pop_type(local.kind)?;
                        self.initialize(index);
                        self.emit(if is_ref {
                            Op::LocalTeeRef(local.slot)
                        } else if wide {
                            Op::LocalTeeV128(local.slot)
                        } else {
                            Op::LocalTee(local.slot)
                        });
                        self.push(local.kind);
                    }
                }
            }
            0x23 | 0x24 => {
                let (at, index) = self.index("global index")?;
                let Some(global) = self.context.global(index) else {
                    return fail(at, format!("Invalid global index: {index}"));
                };
                let is_ref = global.content.is_ref();
                let wide = global.content == ValType::V128;
                if op == 0x23 {
                    self.emit(match (is_ref, wide) {
                        (true, _) => Op::GlobalGetRef(index),
                        (_, true) => Op::GlobalGetV128(index),
                        _ => Op::GlobalGet(index),
                    });
                    self.push(global.content);
                } else {
                    if !global.mutable {
                        return self.here(format!("immutable global #{index} cannot be assigned"));
                    }
                    self.pop_type(global.content)?;
                    self.emit(match (is_ref, wide) {
                        (true, _) => Op::GlobalSetRef(index),
                        (_, true) => Op::GlobalSetV128(index),
                        _ => Op::GlobalSet(index),
                    });
                }
            }

            0x25 | 0x26 => {
                let (index, table) = self.table_immediate()?;
                let address = if table.limits.wide { I64 } else { I32 };
                if op == 0x25 {
                    self.pop_type(address)?;
                    self.emit(Op::TableGet(index));
                    self.push(ValType::Ref(table.element));
                } else {
                    self.pop_types(&[address, ValType::Ref(table.element)])?;
                    self.emit(Op::TableSet(index));
                }
            }

            0x28..=0x35 => self.load(op)?,
            0x36..=0x3e => self.store(op)?,
            0x3f | 0x40 => {
                let (index, address) = self.memory_immediate()?;
                if op == 0x3f {
                    self.emit(Op::MemorySize(index));
                } else {
                    self.pop_type(address)?;
                    self.emit(Op::MemoryGrow(index));
                }
                self.push(address);
            }

            0x41 => {
                let value = self.reader.i32("immi32")?;
                self.emit(Op::Const32(value as u32));
                self.push(I32);
            }
            0x42 => {
                let value = self.reader.i64("immi64")?;
                let index = self.constant_index(value as u64);
                self.emit(Op::Const64(index));
                self.push(I64);
            }
            0x43 => {
                let bits = self.reader.fixed32("immf32")?;
                self.emit(Op::ConstF32(bits));
                self.push(F32);
            }
            0x44 => {
                let bits = self.reader.fixed64("immf64")?;
                let index = self.constant_index(bits);
                self.emit(Op::ConstF64(index));
                self.push(F64);
            }

            0x45 => self.simple(Op::I32Eqz, &[I32], &[I32])?,
            0x46 => self.simple(Op::I32Eq, &[I32, I32], &[I32])?,
            0x47 => self.simple(Op::I32Ne, &[I32, I32], &[I32])?,
            0x48 => self.simple(Op::I32LtS, &[I32, I32], &[I32])?,
            0x49 => self.simple(Op::I32LtU, &[I32, I32], &[I32])?,
            0x4a => self.simple(Op::I32GtS, &[I32, I32], &[I32])?,
            0x4b => self.simple(Op::I32GtU, &[I32, I32], &[I32])?,
            0x4c => self.simple(Op::I32LeS, &[I32, I32], &[I32])?,
            0x4d => self.simple(Op::I32LeU, &[I32, I32], &[I32])?,
            0x4e => self.simple(Op::I32GeS, &[I32, I32], &[I32])?,
            0x4f => self.simple(Op::I32GeU, &[I32, I32], &[I32])?,

            0x50 => self.simple(Op::I64Eqz, &[I64], &[I32])?,
            0x51 => self.simple(Op::I64Eq, &[I64, I64], &[I32])?,
            0x52 => self.simple(Op::I64Ne, &[I64, I64], &[I32])?,
            0x53 => self.simple(Op::I64LtS, &[I64, I64], &[I32])?,
            0x54 => self.simple(Op::I64LtU, &[I64, I64], &[I32])?,
            0x55 => self.simple(Op::I64GtS, &[I64, I64], &[I32])?,
            0x56 => self.simple(Op::I64GtU, &[I64, I64], &[I32])?,
            0x57 => self.simple(Op::I64LeS, &[I64, I64], &[I32])?,
            0x58 => self.simple(Op::I64LeU, &[I64, I64], &[I32])?,
            0x59 => self.simple(Op::I64GeS, &[I64, I64], &[I32])?,
            0x5a => self.simple(Op::I64GeU, &[I64, I64], &[I32])?,

            0x5b => self.simple(Op::F32Eq, &[F32, F32], &[I32])?,
            0x5c => self.simple(Op::F32Ne, &[F32, F32], &[I32])?,
            0x5d => self.simple(Op::F32Lt, &[F32, F32], &[I32])?,
            0x5e => self.simple(Op::F32Gt, &[F32, F32], &[I32])?,
            0x5f => self.simple(Op::F32Le, &[F32, F32], &[I32])?,
            0x60 => self.simple(Op::F32Ge, &[F32, F32], &[I32])?,

            0x61 => self.simple(Op::F64Eq, &[F64, F64], &[I32])?,
            0x62 => self.simple(Op::F64Ne, &[F64, F64], &[I32])?,
            0x63 => self.simple(Op::F64Lt, &[F64, F64], &[I32])?,
            0x64 => self.simple(Op::F64Gt, &[F64, F64], &[I32])?,
            0x65 => self.simple(Op::F64Le, &[F64, F64], &[I32])?,
            0x66 => self.simple(Op::F64Ge, &[F64, F64], &[I32])?,

            0x67 => self.simple(Op::I32Clz, &[I32], &[I32])?,
            0x68 => self.simple(Op::I32Ctz, &[I32], &[I32])?,
            0x69 => self.simple(Op::I32Popcnt, &[I32], &[I32])?,
            0x6a => self.simple(Op::I32Add, &[I32, I32], &[I32])?,
            0x6b => self.simple(Op::I32Sub, &[I32, I32], &[I32])?,
            0x6c => self.simple(Op::I32Mul, &[I32, I32], &[I32])?,
            0x6d => self.simple(Op::I32DivS, &[I32, I32], &[I32])?,
            0x6e => self.simple(Op::I32DivU, &[I32, I32], &[I32])?,
            0x6f => self.simple(Op::I32RemS, &[I32, I32], &[I32])?,
            0x70 => self.simple(Op::I32RemU, &[I32, I32], &[I32])?,
            0x71 => self.simple(Op::I32And, &[I32, I32], &[I32])?,
            0x72 => self.simple(Op::I32Or, &[I32, I32], &[I32])?,
            0x73 => self.simple(Op::I32Xor, &[I32, I32], &[I32])?,
            0x74 => self.simple(Op::I32Shl, &[I32, I32], &[I32])?,
            0x75 => self.simple(Op::I32ShrS, &[I32, I32], &[I32])?,
            0x76 => self.simple(Op::I32ShrU, &[I32, I32], &[I32])?,
            0x77 => self.simple(Op::I32Rotl, &[I32, I32], &[I32])?,
            0x78 => self.simple(Op::I32Rotr, &[I32, I32], &[I32])?,

            0x79 => self.simple(Op::I64Clz, &[I64], &[I64])?,
            0x7a => self.simple(Op::I64Ctz, &[I64], &[I64])?,
            0x7b => self.simple(Op::I64Popcnt, &[I64], &[I64])?,
            0x7c => self.simple(Op::I64Add, &[I64, I64], &[I64])?,
            0x7d => self.simple(Op::I64Sub, &[I64, I64], &[I64])?,
            0x7e => self.simple(Op::I64Mul, &[I64, I64], &[I64])?,
            0x7f => self.simple(Op::I64DivS, &[I64, I64], &[I64])?,
            0x80 => self.simple(Op::I64DivU, &[I64, I64], &[I64])?,
            0x81 => self.simple(Op::I64RemS, &[I64, I64], &[I64])?,
            0x82 => self.simple(Op::I64RemU, &[I64, I64], &[I64])?,
            0x83 => self.simple(Op::I64And, &[I64, I64], &[I64])?,
            0x84 => self.simple(Op::I64Or, &[I64, I64], &[I64])?,
            0x85 => self.simple(Op::I64Xor, &[I64, I64], &[I64])?,
            0x86 => self.simple(Op::I64Shl, &[I64, I64], &[I64])?,
            0x87 => self.simple(Op::I64ShrS, &[I64, I64], &[I64])?,
            0x88 => self.simple(Op::I64ShrU, &[I64, I64], &[I64])?,
            0x89 => self.simple(Op::I64Rotl, &[I64, I64], &[I64])?,
            0x8a => self.simple(Op::I64Rotr, &[I64, I64], &[I64])?,

            0x8b => self.simple(Op::F32Abs, &[F32], &[F32])?,
            0x8c => self.simple(Op::F32Neg, &[F32], &[F32])?,
            0x8d => self.simple(Op::F32Ceil, &[F32], &[F32])?,
            0x8e => self.simple(Op::F32Floor, &[F32], &[F32])?,
            0x8f => self.simple(Op::F32Trunc, &[F32], &[F32])?,
            0x90 => self.simple(Op::F32Nearest, &[F32], &[F32])?,
            0x91 => self.simple(Op::F32Sqrt, &[F32], &[F32])?,
            0x92 => self.simple(Op::F32Add, &[F32, F32], &[F32])?,
            0x93 => self.simple(Op::F32Sub, &[F32, F32], &[F32])?,
            0x94 => self.simple(Op::F32Mul, &[F32, F32], &[F32])?,
            0x95 => self.simple(Op::F32Div, &[F32, F32], &[F32])?,
            0x96 => self.simple(Op::F32Min, &[F32, F32], &[F32])?,
            0x97 => self.simple(Op::F32Max, &[F32, F32], &[F32])?,
            0x98 => self.simple(Op::F32Copysign, &[F32, F32], &[F32])?,

            0x99 => self.simple(Op::F64Abs, &[F64], &[F64])?,
            0x9a => self.simple(Op::F64Neg, &[F64], &[F64])?,
            0x9b => self.simple(Op::F64Ceil, &[F64], &[F64])?,
            0x9c => self.simple(Op::F64Floor, &[F64], &[F64])?,
            0x9d => self.simple(Op::F64Trunc, &[F64], &[F64])?,
            0x9e => self.simple(Op::F64Nearest, &[F64], &[F64])?,
            0x9f => self.simple(Op::F64Sqrt, &[F64], &[F64])?,
            0xa0 => self.simple(Op::F64Add, &[F64, F64], &[F64])?,
            0xa1 => self.simple(Op::F64Sub, &[F64, F64], &[F64])?,
            0xa2 => self.simple(Op::F64Mul, &[F64, F64], &[F64])?,
            0xa3 => self.simple(Op::F64Div, &[F64, F64], &[F64])?,
            0xa4 => self.simple(Op::F64Min, &[F64, F64], &[F64])?,
            0xa5 => self.simple(Op::F64Max, &[F64, F64], &[F64])?,
            0xa6 => self.simple(Op::F64Copysign, &[F64, F64], &[F64])?,

            0xa7 => self.simple(Op::I32WrapI64, &[I64], &[I32])?,
            0xa8 => self.simple(Op::I32TruncF32S, &[F32], &[I32])?,
            0xa9 => self.simple(Op::I32TruncF32U, &[F32], &[I32])?,
            0xaa => self.simple(Op::I32TruncF64S, &[F64], &[I32])?,
            0xab => self.simple(Op::I32TruncF64U, &[F64], &[I32])?,
            0xac => self.simple(Op::I64ExtendI32S, &[I32], &[I64])?,
            0xad => self.simple(Op::I64ExtendI32U, &[I32], &[I64])?,
            0xae => self.simple(Op::I64TruncF32S, &[F32], &[I64])?,
            0xaf => self.simple(Op::I64TruncF32U, &[F32], &[I64])?,
            0xb0 => self.simple(Op::I64TruncF64S, &[F64], &[I64])?,
            0xb1 => self.simple(Op::I64TruncF64U, &[F64], &[I64])?,
            0xb2 => self.simple(Op::F32ConvertI32S, &[I32], &[F32])?,
            0xb3 => self.simple(Op::F32ConvertI32U, &[I32], &[F32])?,
            0xb4 => self.simple(Op::F32ConvertI64S, &[I64], &[F32])?,
            0xb5 => self.simple(Op::F32ConvertI64U, &[I64], &[F32])?,
            0xb6 => self.simple(Op::F32DemoteF64, &[F64], &[F32])?,
            0xb7 => self.simple(Op::F64ConvertI32S, &[I32], &[F64])?,
            0xb8 => self.simple(Op::F64ConvertI32U, &[I32], &[F64])?,
            0xb9 => self.simple(Op::F64ConvertI64S, &[I64], &[F64])?,
            0xba => self.simple(Op::F64ConvertI64U, &[I64], &[F64])?,
            0xbb => self.simple(Op::F64PromoteF32, &[F32], &[F64])?,
            0xbc => self.simple(Op::I32ReinterpretF32, &[F32], &[I32])?,
            0xbd => self.simple(Op::I64ReinterpretF64, &[F64], &[I64])?,
            0xbe => self.simple(Op::F32ReinterpretI32, &[I32], &[F32])?,
            0xbf => self.simple(Op::F64ReinterpretI64, &[I64], &[F64])?,

            0xc0 => self.simple(Op::I32Extend8S, &[I32], &[I32])?,
            0xc1 => self.simple(Op::I32Extend16S, &[I32], &[I32])?,
            0xc2 => self.simple(Op::I64Extend8S, &[I64], &[I64])?,
            0xc3 => self.simple(Op::I64Extend16S, &[I64], &[I64])?,
            0xc4 => self.simple(Op::I64Extend32S, &[I64], &[I64])?,

            0xd0 => {
                let heap = self.heap_type()?;
                let kind = RefType {
                    nullable: true,
                    heap,
                };
                self.emit(Op::RefNull);
                self.push(ValType::Ref(kind));
            }
            0xd1 => {
                self.pop_reference("reference type")?;
                self.emit(Op::RefIsNull);
                self.push(I32);
            }
            0xd2 => {
                let (at, index) = self.index("function index")?;
                let Some(type_index) = self.context.func_type(index) else {
                    return fail(at, format!("function index #{index} is out of bounds"));
                };
                if !self.context.module.declared_funcs.contains(&index) {
                    return fail(at, format!("undeclared reference to function #{index}"));
                }
                self.emit(Op::RefFunc(index));
                self.push(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Concrete(type_index),
                }));
            }
            0xd3 => self.ref_eq()?,
            0xd4 => {
                let kind = self.pop_reference("reference type")?;
                self.emit(Op::RefAsNonNull);
                match kind {
                    Some(kind) => self.push(ValType::Ref(RefType {
                        nullable: false,
                        ..kind
                    })),
                    None => self.stack.push(Slot::Unknown),
                }
            }
            0xd5 => {
                let (depth, _) = self.depth()?;
                let types = self.label_types(depth);
                let slot = self.pop()?;
                self.check_merge(&types, false, Merge::Branch, true, true)?;
                let kind = match slot {
                    Slot::Unknown => None,
                    Slot::Known(ValType::Ref(kind), _) => Some(kind),
                    Slot::Known(kind, producer) => {
                        return self.pop_type_error(0, kind, producer, "object reference");
                    }
                };
                self.branch(depth, BranchKind::OnNull);
                match kind {
                    Some(kind) => self.push(ValType::Ref(RefType {
                        nullable: false,
                        ..kind
                    })),
                    None => self.stack.push(Slot::Unknown),
                }
            }
            0xd6 => {
                let (depth, _) = self.depth()?;
                let types = self.label_types(depth);
                let kind = match self.pop()? {
                    Slot::Unknown => None,
                    Slot::Known(ValType::Ref(kind), _) => Some(kind),
                    Slot::Known(kind, producer) => {
                        let wanted =
                            "subtype of ((ref null any), (ref null extern) or (ref null func))";
                        return self.pop_type_error(0, kind, producer, wanted);
                    }
                };
                // The branch is checked with the value on it, without the null.
                match kind {
                    Some(kind) => self.push(ValType::Ref(RefType {
                        nullable: false,
                        ..kind
                    })),
                    None => self.stack.push(Slot::Unknown),
                }
                self.check_merge(&types, false, Merge::Branch, true, true)?;
                // The label takes what is under the reference, and the reference. The edge that is
                // not taken leaves what is under it.
                self.branch(depth, BranchKind::OnNonNull);
                self.pop()?;
            }

            0xfc => self.misc()?,
            0xfb => self.gc()?,
            0xfe => self.atomics()?,
            0xfd => self.simd()?,
            _ => return self.here(format!("Invalid opcode {op:#x}")),
        }
        Ok(())
    }

    /// Remembers a 64-bit constant, sharing one that is already there.
    fn constant_index(&mut self, bits: u64) -> u32 {
        if let Some(at) = self.code.consts.iter().position(|&held| held == bits) {
            return at as u32;
        }
        self.code.consts.push(bits);
        self.code.consts.len() as u32 - 1
    }

    fn pair(&mut self, first: u32, second: u32) -> u32 {
        self.code.pairs.push(Pair { first, second });
        self.code.pairs.len() as u32 - 1
    }

    /// Untyped `select`, numbers only.
    fn select(&mut self) -> Result<()> {
        let available = self.stack.len() - self.floor();
        if available < 3 && !self.dead() {
            return self.not_enough(3, available);
        }
        let missing = 3usize.saturating_sub(available);
        let slot = |k: usize| {
            if k < missing {
                Slot::Unknown
            } else {
                self.stack[self.stack.len() + k - 3]
            }
        };
        let (first, second, condition) = (slot(0), slot(1), slot(2));
        if let Slot::Known(kind, producer) = condition
            && kind != I32
        {
            return self.pop_type_error(2, kind, producer, "type i32");
        }
        let result = match (first, second) {
            (Slot::Unknown, second) => second,
            (Slot::Known(kind, _), Slot::Known(other, producer))
                if !self.context.matches(other, kind) =>
            {
                return self.pop_type_error(1, other, producer, &format!("type {kind}"));
            }
            (first, _) => first,
        };
        if let Slot::Known(kind, _) = result
            && kind.is_ref()
        {
            return self.here("select without type is only valid for value type inputs");
        }
        for _ in missing..3 {
            self.take();
        }
        self.emit(if matches!(result, Slot::Known(ValType::V128, _)) {
            Op::SelectV128
        } else {
            Op::Select
        });
        match result {
            Slot::Known(kind, _) => self.push(kind),
            Slot::Unknown => self.stack.push(Slot::Unknown),
        }
        Ok(())
    }

    /// `ref.eq`.
    fn ref_eq(&mut self) -> Result<()> {
        let right = self.pop()?;
        let left = self.pop()?;
        let eq = ValType::Ref(RefType {
            nullable: true,
            heap: HeapType::Eq,
        });
        for (index, slot) in [(0, left), (1, right)] {
            if let Slot::Known(kind, producer) = slot
                && !self.context.matches(kind, eq)
                && !self.dead()
            {
                let maker = opcode(producer.op);
                return self.here(format!(
                    "ref.eq[{index}] expected either eqref or (ref null shared eq), found {maker} of type {kind}"
                ));
            }
        }
        self.emit(Op::RefEq);
        self.push(I32);
        Ok(())
    }

    /// A tag index, and the signature of what it carries.
    fn tag_immediate(&mut self) -> Result<(u32, &'a FuncType)> {
        let (at, tag) = self.index("tag index")?;
        let Some(kind) = self.context.tag(tag) else {
            return fail(at, format!("Invalid tag index: {tag}"));
        };
        Ok((tag, self.context.signature(kind.signature)?))
    }

    /// A function index, and its signature.
    fn function_immediate(&mut self) -> Result<(u32, &'a FuncType)> {
        let (at, index) = self.index("function index")?;
        let Some(kind) = self.context.func_type(index) else {
            return fail(at, format!("function index #{index} is out of bounds"));
        };
        Ok((index, self.context.signature(kind)?))
    }

    /// A signature index, and the signature.
    fn signature_immediate(&mut self) -> Result<(u32, &'a FuncType)> {
        let (at, index) = self.index("signature index")?;
        if !self.context.has_signature(index) {
            return fail(at, format!("invalid signature index: {index}"));
        }
        Ok((index, self.context.signature(index)?))
    }

    /// A table index, and the table's type.
    fn table_immediate(&mut self) -> Result<(u32, TableType)> {
        let (at, index) = self.index("table index")?;
        match self.context.table(index) {
            Some(table) => Ok((index, table)),
            None => fail(
                at,
                format!(
                    "table index {index} exceeds number of tables ({})",
                    self.context.table_count()
                ),
            ),
        }
    }

    /// A memory index, and the type its addresses are.
    fn memory_immediate(&mut self) -> Result<(u32, ValType)> {
        let (at, index) = self.index("memory index")?;
        match self.context.memory(index) {
            Some(memory) => Ok((index, if memory.limits.wide { I64 } else { I32 })),
            None => fail(
                at,
                format!(
                    "memory index {index} exceeds number of declared memories ({})",
                    self.context.memory_count()
                ),
            ),
        }
    }

    /// A data segment index a data count section declared.
    fn data_immediate(&mut self, name: &str) -> Result<u32> {
        let (at, index) = self.index(name)?;
        if index >= self.context.module.data_count.unwrap_or(0) {
            return fail(at, format!("invalid data segment index: {index}"));
        }
        Ok(index)
    }

    /// An element segment index, and the type the segment holds.
    fn elem_immediate(&mut self, name: &str) -> Result<(u32, RefType)> {
        let (at, index) = self.index(name)?;
        match self.context.module.elems.get(index as usize) {
            Some(elem) => Ok((index, elem.element)),
            None => fail(at, format!("invalid element segment index: {index}")),
        }
    }
}

// The instructions that need more than one line

impl Body<'_, '_> {
    /// The values a block leaves.
    fn push_results(&mut self, results: &[ValType], op: u32, at: u32) {
        for &kind in results {
            self.push_from(kind, Producer { op, at });
        }
    }

    /// What the block that is ending left must be its results, exactly.
    fn fall_through(&mut self) -> Result<()> {
        // Lent out of the frame for the check, which needs the rest of the walk mutable.
        let results = std::mem::take(&mut self.frames.last_mut().expect("a block is open").results);
        let checked = self.check_merge(&results, true, Merge::Fallthru, true, false);
        self.frames.last_mut().expect("still open").results = results;
        checked
    }

    /// `else`.
    fn otherwise(&mut self) -> Result<()> {
        match self.frames.last().map(|frame| frame.kind) {
            Some(FrameKind::If) => {}
            Some(FrameKind::Else) => return self.here("else already present for if"),
            _ => return self.here("else does not match an if"),
        }
        self.fall_through()?;
        // The jump over the second half, from the end of the first.
        self.branch(0, BranchKind::Always);

        let init_height = self.frames.last().expect("checked above").init_height;
        self.revert_locals(init_height);
        let frame = self.frames.last_mut().expect("checked above");
        let otherwise = frame.otherwise.take();
        frame.kind = FrameKind::Else;
        frame.unreachable = false;
        let (height, num, refs) = (frame.height, frame.num_height, frame.ref_height);
        // Neither is wanted again once the second half has begun, a one-armed `if` is the only
        // block whose end looks at its parameters, and this one now has two arms.
        let (params, start) = (
            std::mem::take(&mut frame.params),
            std::mem::take(&mut frame.start),
        );
        self.stack.truncate(height);
        self.num_height = num;
        self.ref_height = refs;
        if let Some(patch) = otherwise {
            let here = self.here_pc();
            // The second half of an `if` is a label like any other, a compiler needs a block for
            // it, and the values arriving there are the block's own parameters.
            self.code.labels.push(super::instr::Label {
                pc: here,
                types: params.into(),
            });
            let at = self.code.labels.len() as u32 - 1;
            self.apply(patch, here, at);
        }
        for slot in start {
            self.push_slot(slot);
        }
        Ok(())
    }

    /// `end`, checking the results and landing the label.
    fn end(&mut self) -> Result<()> {
        // The frame is closing, so its types are taken rather than copied.
        let frame = self
            .frames
            .last_mut()
            .expect("the walk stops when none is open");
        let (kind, at) = (frame.kind, frame.at);
        let (results, params) = (
            std::mem::take(&mut frame.results),
            std::mem::take(&mut frame.params),
        );
        if kind == FrameKind::Body {
            let merge = if self.constant.is_some() {
                Merge::Constant
            } else {
                Merge::Fallthru
            };
            self.check_merge(&results, true, merge, false, false)?;
            // A constant expression ends where its `end` is. A body must end there too.
            if self.constant.is_none() && self.reader.at != self.reader.bytes.len() {
                return fail(self.reader.at, "trailing code after function end");
            }
        } else {
            // An `if` with no `else` runs nothing when the condition is false, so the block must
            // accept its own parameters as its results.
            if kind == FrameKind::If {
                if params.len() != results.len() {
                    return fail(
                        at as usize,
                        "start-arity and end-arity of one-armed if must match",
                    );
                }
                for (index, (&start, &end)) in params.iter().zip(results.iter()).enumerate() {
                    if !self.context.matches(start, end) {
                        return self.here(format!(
                            "type error in merge[{index}] (expected {end}, got {start})"
                        ));
                    }
                }
            }
            self.check_merge(&results, true, Merge::Fallthru, true, false)?;
            // A legacy clause ends with its kept exception beneath the results.
            if matches!(kind, FrameKind::Caught | FrameKind::CaughtAll) {
                self.frames
                    .last_mut()
                    .expect("still open")
                    .results
                    .clone_from(&results);
                self.branch(0, BranchKind::Always);
            }
        }
        let dead = self.dead();

        let mut frame = self.frames.pop().expect("checked above");
        self.revert_locals(frame.init_height);
        let here = self.here_pc();
        if frame.label.is_none() {
            self.code.labels.push(super::instr::Label {
                pc: here,
                types: results.as_slice().into(),
            });
            frame.label_at = Some(self.code.labels.len() as u32 - 1);
        }
        if let Some(handler) = frame.handler
            && self.code.handlers[handler as usize].end == u32::MAX
        {
            // A legacy `try` closed its region at its first clause. Everything else closes here.
            self.code.handlers[handler as usize].end = here;
        }
        // A loop's label was its start. Everything else's is here.
        if frame.label.is_none() {
            frame.label = Some(here);
        }
        let label = frame.label.expect("just set");
        let at = frame.label_at.expect("set with the label");
        for patch in std::mem::take(&mut frame.pending) {
            self.apply(patch, label, at);
        }
        if let Some(patch) = frame.otherwise.take() {
            // An `if` with no `else` falls to the end, which is this frame's own label.
            self.apply(patch, here, at);
        }

        if kind == FrameKind::Body {
            // Falling off the end of a body returns what is on the stack.
            self.stack.clear();
            self.emit(Op::Return);
            return Ok(());
        }
        // What a live loop leaves is what was there, still made by what made it. Any other block
        // leaves values of its result types, made by the instruction that opened it.
        let kept: Vec<Slot> = if kind == FrameKind::Loop && !dead {
            let top = &self.stack[self.stack.len() - results.len()..];
            top.iter()
                .zip(results.iter())
                .map(|(slot, &kind)| match *slot {
                    Slot::Known(_, producer) => Slot::Known(kind, producer),
                    Slot::Unknown => Slot::Known(
                        kind,
                        Producer {
                            op: frame.op,
                            at: frame.at,
                        },
                    ),
                })
                .collect()
        } else {
            Vec::new()
        };
        self.stack.truncate(frame.height);
        self.num_height = frame.num_height;
        self.ref_height = frame.ref_height;
        if kept.is_empty() {
            self.push_results(&results, frame.op, frame.at);
        } else {
            for slot in kept {
                self.push_slot(slot);
            }
        }
        Ok(())
    }

    /// One `catch x` or `catch_all` of a legacy `try`.
    fn clause(&mut self, tag: Option<(u32, Vec<ValType>)>) -> Result<()> {
        let kind = self.frames.last().map(|frame| frame.kind);
        let is_try = matches!(
            kind,
            Some(FrameKind::Try | FrameKind::Caught | FrameKind::CaughtAll)
        );
        match (&tag, is_try, kind) {
            (Some(_), false, _) => return self.here("catch does not match a try"),
            (Some(_), true, Some(FrameKind::CaughtAll)) => {
                return self.here("catch after catch-all for try");
            }
            (None, false, _) => return self.here("catch-all does not match a try"),
            (None, true, Some(FrameKind::CaughtAll)) => {
                return self.here("catch-all already present for try");
            }
            _ => {}
        }
        self.fall_through()?;
        self.branch(0, BranchKind::Always);
        let frame = self.frames.last().expect("checked above");
        let (height, num_height, ref_height) = (frame.height, frame.num_height, frame.ref_height);
        let (handler, init_height) = (frame.handler, frame.init_height);
        let first = frame.kind == FrameKind::Try;
        self.revert_locals(init_height);

        self.stack.truncate(height);
        self.num_height = num_height;
        self.ref_height = ref_height;
        // The clause is live whatever the section before it was, a body ending in `throw` leaves
        // the frame unreachable, and the handler for that throw is the very thing being written.
        {
            let frame = self.frames.last_mut().expect("checked above");
            frame.kind = if tag.is_some() {
                FrameKind::Caught
            } else {
                FrameKind::CaughtAll
            };
            frame.unreachable = false;
        }
        let here = self.here_pc();
        if let Some(index) = handler {
            // The region a legacy `try` protects is its body alone. The clauses are not in it.
            if first {
                self.code.handlers[index as usize].end = here;
            }
            self.code.handlers[index as usize].catches.push(Catch {
                tag: tag.as_ref().map_or(u32::MAX, |(tag, _)| *tag),
                with_ref: true,
                beneath: true,
                pc: here,
                num_height,
                ref_height,
            });
        }
        // The exception itself, on the reference stack but not on the type checker's, it is not an
        // operand of this block, it is where `rethrow` will look.
        if self.writing() {
            self.ref_height += 1;
            self.code.max_ref = self.code.max_ref.max(self.ref_height);
        }
        if let Some((_, wanted)) = tag {
            self.push_all(&wanted);
        }
        Ok(())
    }

    /// `delegate l`, offering exceptions to the label's enclosure.
    fn delegate(&mut self) -> Result<()> {
        let (at, depth) = self.index("branch depth")?;
        // The label is counted as though this block were already closed, which it is about to be.
        if depth as usize >= self.frames.len() - 1 {
            return fail(at, format!("invalid branch depth: {depth}"));
        }
        if self.frames.last().map(|frame| frame.kind) != Some(FrameKind::Try) {
            return self.here("delegate does not match a try");
        }
        // The frames around it are the labels, the function's own the outermost.
        let outside = self.frames.len() - 1;
        let at = outside - depth as usize;
        // Whatever protects the place the exception is being handed to. Nothing, and it leaves the
        // function the way an uncaught one does.
        let target = self.frames[..at.min(outside)]
            .iter()
            .rev()
            .find_map(|frame| frame.handler)
            .unwrap_or(u32::MAX);
        let handler = self.frames.last().expect("checked above").handler;
        let here = self.here_pc();
        // Not guarded by `writing()`, since a throwing body's handler must still be recorded.
        if let Some(index) = handler {
            self.code.handlers[index as usize].end = here;
            self.code.handlers[index as usize].delegate = Some(target);
        }
        self.end()
    }

    /// `try_table`, its clauses resolved into the handler table.
    fn try_table(&mut self) -> Result<()> {
        self.new_exceptions(self.current.at as usize)?;
        let (params, results) = self.blocktype()?;
        let here = self.here_pc();
        self.open(FrameKind::TryTable, &params, results)?;
        let count = self.reader.u32("table count")?;
        let mut catches = Vec::new();
        for _ in 0..count {
            let kind = self.reader.next_u8("catch kind")?;
            self.reader.at += 1;
            if kind > 0x03 {
                return self.here("invalid catch kind in try table");
            }
            let with_ref = kind == 0x01 || kind == 0x03;
            let mut wanted: Vec<ValType> = Vec::new();
            let tag = if kind <= 0x01 {
                let tag = self.reader.u32("tag index")?;
                let Some(declared) = self.context.tag(tag) else {
                    return self.here(format!("Invalid tag index: {tag}"));
                };
                wanted.extend(
                    self.context
                        .signature(declared.signature)?
                        .params
                        .iter()
                        .copied(),
                );
                tag
            } else {
                u32::MAX
            };
            let depth = self.reader.u32("branch depth")?.saturating_add(1);
            if depth as usize >= self.frames.len() {
                return self.here(format!("invalid branch depth: {depth}"));
            }
            if with_ref {
                wanted.push(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::Exn,
                }));
            }
            let at = self.frames.len() - depth as usize - 1;
            let label = self.frames[at].label_types().to_vec();
            if wanted.len() != label.len() {
                let (made, expects) = (wanted.len(), label.len());
                let plural = if made == 1 { "" } else { "s" };
                return self.here(format!(
                    "catch kind generates {made} operand{plural}, target block expects {expects}"
                ));
            }
            for (index, (&made, &expected)) in wanted.iter().zip(label.iter()).enumerate() {
                if !self.context.matches(made, expected) {
                    return self.here(format!(
                        "type error in branch[{index}] (expected {expected}, got {made})"
                    ));
                }
            }
            let frame = &self.frames[at];
            let (num_height, ref_height) = (frame.num_height, frame.ref_height);
            catches.push((
                at,
                Catch {
                    tag,
                    with_ref,
                    beneath: false,
                    pc: 0,
                    num_height,
                    ref_height,
                },
            ));
        }
        if self.writing() {
            let index = self.code.handlers.len() as u32;
            self.code.handlers.push(Handler {
                start: here,
                end: u32::MAX,
                catches: catches.iter().map(|&(_, catch)| catch).collect(),
                delegate: None,
            });
            for (slot, &(at, _)) in catches.iter().enumerate() {
                // The label of a catch may be a block that has not been closed yet, so it is
                // patched the same way a branch is, by the entry it belongs to.
                self.resolve(
                    at,
                    Patch {
                        op: u32::MAX,
                        jump: None,
                        catch: Some((index, slot as u32)),
                        cast: None,
                    },
                );
            }
            self.frames.last_mut().expect("just opened").handler = Some(index);
        }
        Ok(())
    }

    /// `br_table`, each target checked against the first.
    fn br_table(&mut self) -> Result<()> {
        let at = self.reader.at;
        let count = self.reader.u32("table count")?;
        self.pop_type(I32)?;
        if count as usize > limits::BR_TABLE_SIZE {
            return fail(
                at,
                format!("invalid table count (> max br_table size): {count}"),
            );
        }
        // Each entry is at least a byte, counted from the instruction.
        if self.reader.bytes.len() - (self.current.at as usize) < count as usize {
            return self.here(format!("expected {count} bytes, fell off end"));
        }
        let mut depths = Vec::with_capacity(count as usize + 1);
        let mut checked = vec![false; self.frames.len()];
        let mut arity = None;
        for _ in 0..=count {
            let place = self.reader.at;
            let depth = self.reader.u32("branch table entry")?;
            if depth as usize >= self.frames.len() {
                return fail(place, format!("invalid branch depth: {depth}"));
            }
            depths.push(depth);
            if checked[depth as usize] {
                continue;
            }
            checked[depth as usize] = true;
            let types = self.label_types(depth);
            match arity {
                None => arity = Some(types.len()),
                Some(first) if first != types.len() => {
                    return fail(
                        place,
                        format!("br_table: label arity inconsistent with previous arity {first}"),
                    );
                }
                Some(_) => {}
            }
            self.check_merge(&types, false, Merge::Branch, false, false)?;
        }
        let expected = self.label_types(*depths.last().expect("the default is always there"));

        if self.writing() {
            let (arity_num, arity_ref) = split(&expected);
            let base = self.code.targets.len() as u32;
            let index = self.emit(Op::BrTable { base, count });
            for &depth in &depths {
                let at = self.frames.len() - depth as usize - 1;
                let frame = &self.frames[at];
                // A branch out of the body is a return. `br_table` reaches it through the same
                // record, with the function's own result count.
                let (target_num, target_ref) = (frame.num_height, frame.ref_height);
                self.code.jumps.push(Jump {
                    pc: 0,
                    label: 0,
                    num_height: target_num,
                    ref_height: target_ref,
                    num_arity: arity_num as u16,
                    ref_arity: arity_ref as u16,
                });
                let jump = self.code.jumps.len() as u32 - 1;
                self.code.targets.push(jump);
                if frame.kind == FrameKind::Body {
                    // The label of the body is its final `Return`, which `end` will emit.
                    self.frames[at].pending.push(Patch {
                        op: index,
                        jump: Some(jump),
                        catch: None,
                        cast: None,
                    });
                } else {
                    self.resolve(
                        at,
                        Patch {
                            op: index,
                            jump: Some(jump),
                            catch: None,
                            cast: None,
                        },
                    );
                }
            }
        }
        self.mark_unreachable();
        Ok(())
    }

    /// A tail call must leave exactly what its caller promised.
    fn check_tail(&self, callee: &FuncType, why: &str) -> Result<()> {
        let ours = &self.code.signature.results;
        if callee.results.len() != ours.len()
            || !callee
                .results
                .iter()
                .zip(ours.iter())
                .all(|(theirs, mine)| self.context.matches(*theirs, *mine))
        {
            return self.here(format!("{}: {why}", self.name()));
        }
        Ok(())
    }

    /// `call_indirect` and `return_call_indirect`.
    fn call_indirect(&mut self, tail: bool) -> Result<()> {
        let at = self.reader.at;
        let (type_index, signature) = self.signature_immediate()?;
        let (table_index, table) = self.table_immediate()?;
        if !self
            .context
            .heap_matches(table.element.heap, HeapType::Func)
        {
            return fail(
                at,
                format!("call_indirect: immediate table #{table_index} is not of a function type"),
            );
        }
        if tail {
            self.check_tail(signature, "tail call return types mismatch")?;
        }
        let address = if table.limits.wide { I64 } else { I32 };
        self.pop_type(address)?;
        self.pop_types(&signature.params)?;
        let pair = self.pair(type_index, table_index);
        self.emit(if tail {
            Op::ReturnCallIndirect(pair)
        } else {
            Op::CallIndirect(pair)
        });
        if tail {
            self.mark_unreachable();
        } else {
            self.push_all(&signature.results);
        }
        Ok(())
    }

    fn call_ref(&mut self, tail: bool) -> Result<()> {
        let (type_index, signature) = self.signature_immediate()?;
        if tail {
            self.check_tail(signature, "tail call return types mismatch")?;
        }
        self.pop_type(ValType::Ref(RefType {
            nullable: true,
            heap: HeapType::Concrete(type_index),
        }))?;
        self.pop_types(&signature.params)?;
        self.emit(if tail {
            Op::ReturnCallRef
        } else {
            Op::CallRef(type_index)
        });
        if tail {
            self.mark_unreachable();
        } else {
            self.push_all(&signature.results);
        }
        Ok(())
    }

    /// A memory operand, answering its memory and address type.
    fn memarg(&mut self, natural: u32) -> Result<(u32, u32, ValType)> {
        let at = self.reader.at;
        let mut align = self.reader.u32("alignment")?;
        let memory = if align & 0x40 != 0 {
            align &= !0x40;
            self.reader.u32("memory index")?
        } else {
            0
        };
        if align & 0x10 != 0 {
            return fail(
                at,
                "invalid memory ordering: acquire-release is not supported",
            );
        }
        let offset = self.reader.u64("offset")?;
        if align > natural {
            return fail(
                at,
                format!(
                    "invalid alignment; expected maximum alignment is {natural}, actual alignment is {align}"
                ),
            );
        }
        let Some(kind) = self.context.memory(memory) else {
            let count = self.context.memory_count();
            return fail(
                at,
                format!("memory index {memory} exceeds number of declared memories ({count})"),
            );
        };
        let wide = kind.limits.wide;
        if !wide && offset > u64::from(u32::MAX) {
            return fail(at, format!("memory offset outside 32-bit range: {offset}"));
        }
        let arg = MemArg { memory, offset };
        let index = if let Some(at) = self.code.memargs.iter().position(|&held| held == arg) {
            at as u32
        } else {
            self.code.memargs.push(arg);
            self.code.memargs.len() as u32 - 1
        };
        Ok((index, align, if wide { I64 } else { I32 }))
    }

    fn load(&mut self, op: u8) -> Result<()> {
        let (kind, result, natural) = match op {
            0x28 => (LoadKind::I32, I32, 2),
            0x29 => (LoadKind::I64, I64, 3),
            0x2a => (LoadKind::F32, F32, 2),
            0x2b => (LoadKind::F64, F64, 3),
            0x2c => (LoadKind::I32S8, I32, 0),
            0x2d => (LoadKind::I32U8, I32, 0),
            0x2e => (LoadKind::I32S16, I32, 1),
            0x2f => (LoadKind::I32U16, I32, 1),
            0x30 => (LoadKind::I64S8, I64, 0),
            0x31 => (LoadKind::I64U8, I64, 0),
            0x32 => (LoadKind::I64S16, I64, 1),
            0x33 => (LoadKind::I64U16, I64, 1),
            0x34 => (LoadKind::I64S32, I64, 2),
            0x35 => (LoadKind::I64U32, I64, 2),
            _ => unreachable!("the caller matched the range"),
        };
        let (arg, _, address) = self.memarg(natural)?;
        self.pop_type(address)?;
        self.emit(Op::Load(kind, arg));
        self.push(result);
        Ok(())
    }

    fn store(&mut self, op: u8) -> Result<()> {
        let (kind, value, natural) = match op {
            0x36 => (StoreKind::I32, I32, 2),
            0x37 => (StoreKind::I64, I64, 3),
            0x38 => (StoreKind::F32, F32, 2),
            0x39 => (StoreKind::F64, F64, 3),
            0x3a => (StoreKind::I32As8, I32, 0),
            0x3b => (StoreKind::I32As16, I32, 1),
            0x3c => (StoreKind::I64As8, I64, 0),
            0x3d => (StoreKind::I64As16, I64, 1),
            0x3e => (StoreKind::I64As32, I64, 2),
            _ => unreachable!("the caller matched the range"),
        };
        let (arg, _, address) = self.memarg(natural)?;
        self.pop_types(&[address, value])?;
        self.emit(Op::Store(kind, arg));
        Ok(())
    }

    /// The `0xfc` instructions.
    fn misc(&mut self) -> Result<()> {
        let kind = self.prefixed_opcode(0xfc)?;
        match kind {
            0 => self.simple(Op::I32TruncSatF32S, &[F32], &[I32])?,
            1 => self.simple(Op::I32TruncSatF32U, &[F32], &[I32])?,
            2 => self.simple(Op::I32TruncSatF64S, &[F64], &[I32])?,
            3 => self.simple(Op::I32TruncSatF64U, &[F64], &[I32])?,
            4 => self.simple(Op::I64TruncSatF32S, &[F32], &[I64])?,
            5 => self.simple(Op::I64TruncSatF32U, &[F32], &[I64])?,
            6 => self.simple(Op::I64TruncSatF64S, &[F64], &[I64])?,
            7 => self.simple(Op::I64TruncSatF64U, &[F64], &[I64])?,
            19 => self.simple(Op::I64Add128, &[I64, I64, I64, I64], &[I64, I64])?,
            20 => self.simple(Op::I64Sub128, &[I64, I64, I64, I64], &[I64, I64])?,
            21 => self.simple(Op::I64MulWideS, &[I64, I64], &[I64, I64])?,
            22 => self.simple(Op::I64MulWideU, &[I64, I64], &[I64, I64])?,
            8 => {
                let data = self.data_immediate("data segment index")?;
                let (memory, address) = self.memory_immediate()?;
                self.pop_types(&[address, I32, I32])?;
                let pair = self.pair(data, memory);
                self.emit(Op::MemoryInit(pair));
            }
            9 => {
                let data = self.data_immediate("data segment index")?;
                self.emit(Op::DataDrop(data));
            }
            10 => {
                let (destination, to) = self.memory_immediate()?;
                let (source, from) = self.memory_immediate()?;
                // The length is the narrower of the two index types, which is what the
                // multi-memory rules say when one memory is 64-bit and the other is not.
                let length = if to == I32 { I32 } else { from };
                self.pop_types(&[to, from, length])?;
                let pair = self.pair(destination, source);
                self.emit(Op::MemoryCopy(pair));
            }
            11 => {
                let (memory, address) = self.memory_immediate()?;
                self.pop_types(&[address, I32, address])?;
                self.emit(Op::MemoryFill(memory));
            }
            12 => {
                let at = self.reader.at;
                let (elem, element) = self.elem_immediate("element segment index")?;
                let (table, kind) = self.table_immediate()?;
                if !self
                    .context
                    .matches(ValType::Ref(element), ValType::Ref(kind.element))
                {
                    return fail(
                        at,
                        format!("table {table} is not a super-type of {element}"),
                    );
                }
                let address = if kind.limits.wide { I64 } else { I32 };
                self.pop_types(&[address, I32, I32])?;
                let pair = self.pair(elem, table);
                self.emit(Op::TableInit(pair));
            }
            13 => {
                let (elem, _) = self.elem_immediate("element segment index")?;
                self.emit(Op::ElemDrop(elem));
            }
            14 => {
                let at = self.reader.at;
                let (destination, holds) = self.table_immediate()?;
                let (source, gives) = self.table_immediate()?;
                if !self
                    .context
                    .matches(ValType::Ref(gives.element), ValType::Ref(holds.element))
                {
                    return fail(
                        at,
                        format!(
                            "table {destination} is not a super-type of {}",
                            gives.element
                        ),
                    );
                }
                let to = if holds.limits.wide { I64 } else { I32 };
                let from = if gives.limits.wide { I64 } else { I32 };
                let length = if to == I32 { I32 } else { from };
                self.pop_types(&[to, from, length])?;
                let pair = self.pair(destination, source);
                self.emit(Op::TableCopy(pair));
            }
            15 => {
                let (table, kind) = self.table_immediate()?;
                let address = if kind.limits.wide { I64 } else { I32 };
                self.pop_types(&[ValType::Ref(kind.element), address])?;
                self.emit(Op::TableGrow(table));
                self.push(address);
            }
            16 => {
                let (table, kind) = self.table_immediate()?;
                self.emit(Op::TableSize(table));
                self.push(if kind.limits.wide { I64 } else { I32 });
            }
            17 => {
                let (table, kind) = self.table_immediate()?;
                let address = if kind.limits.wide { I64 } else { I32 };
                self.pop_types(&[address, ValType::Ref(kind.element), address])?;
                self.emit(Op::TableFill(table));
            }
            0x30 | 0x31 => {
                let opcode = as_v8_writes(0xfc, kind);
                return self.here(format!(
                    "invalid numeric opcode: {opcode:#x} (the half precision proposal is not supported)"
                ));
            }
            _ => {
                return self.here(format!(
                    "invalid numeric opcode: {:#x}",
                    as_v8_writes(0xfc, kind)
                ));
            }
        }
        Ok(())
    }
}

/// The `0xfd` instructions, whose shapes fall into a dozen kinds by opcode.
impl Body<'_, '_> {
    fn simd(&mut self) -> Result<()> {
        const V: ValType = ValType::V128;
        let code = self.prefixed_opcode(0xfd)?;
        let short = u16::try_from(code).unwrap_or(u16::MAX);
        match code {
            0 => self.simd_load(short, 4)?,
            1..=6 => self.simd_load(short, 3)?,
            7 => self.simd_load(short, 0)?,
            8 => self.simd_load(short, 1)?,
            9 => self.simd_load(short, 2)?,
            10 => self.simd_load(short, 3)?,
            11 => self.simd_store(short, 4)?,
            92 => self.simd_load(short, 2)?,
            93 => self.simd_load(short, 3)?,
            84..=87 => self.simd_lane_memory(short, code - 84, false)?,
            88..=91 => self.simd_lane_memory(short, code - 88, true)?,

            12 => {
                let mut sixteen = [0u8; 16];
                sixteen.copy_from_slice(self.reader.bytes(16)?);
                let value = u128::from_le_bytes(sixteen);
                let index =
                    if let Some(at) = self.code.vectors.iter().position(|&held| held == value) {
                        at as u32
                    } else {
                        self.code.vectors.push(value);
                        self.code.vectors.len() as u32 - 1
                    };
                self.emit(Op::ConstV128(index));
                self.push(V);
            }
            13 => {
                let at = self.reader.at;
                let mut mask = [0u8; 16];
                mask.copy_from_slice(self.reader.bytes(16)?);
                if mask.iter().any(|&lane| lane >= 32) {
                    return fail(at, "invalid shuffle mask");
                }
                self.pop_types(&[V, V])?;
                self.code.shuffles.push(mask);
                let index = self.code.shuffles.len() as u32 - 1;
                self.emit(Op::SimdShuffle(index));
                self.push(V);
            }

            15..=17 => self.simple(Op::Simd(short), &[I32], &[V])?,
            18 => self.simple(Op::Simd(short), &[I64], &[V])?,
            19 => self.simple(Op::Simd(short), &[F32], &[V])?,
            20 => self.simple(Op::Simd(short), &[F64], &[V])?,

            21 | 22 => self.simd_extract(short, 16, I32)?,
            23 => self.simd_replace(short, 16, I32)?,
            24 | 25 => self.simd_extract(short, 8, I32)?,
            26 => self.simd_replace(short, 8, I32)?,
            27 => self.simd_extract(short, 4, I32)?,
            28 => self.simd_replace(short, 4, I32)?,
            29 => self.simd_extract(short, 2, I64)?,
            30 => self.simd_replace(short, 2, I64)?,
            31 => self.simd_extract(short, 4, F32)?,
            32 => self.simd_replace(short, 4, F32)?,
            33 => self.simd_extract(short, 2, F64)?,
            34 => self.simd_replace(short, 2, F64)?,

            83 | 99 | 100 | 131 | 132 | 163 | 164 | 195 | 196 => {
                self.simple(Op::Simd(short), &[V], &[I32])?;
            }

            107..=109 | 139..=141 | 171..=173 | 203..=205 => {
                self.simple(Op::Simd(short), &[V, I32], &[V])?;
            }

            77
            | 94..=98
            | 103..=106
            | 116
            | 117
            | 122
            | 124..=129
            | 135..=138
            | 148
            | 160
            | 161
            | 167..=170
            | 192
            | 193
            | 199..=202
            | 224
            | 225
            | 227
            | 236
            | 237
            | 239
            | 248..=255
            | 257..=260 => self.simple(Op::Simd(short), &[V], &[V])?,

            82 | 261..=268 | 275 => self.simple(Op::Simd(short), &[V, V, V], &[V])?,

            14
            | 35..=76
            | 78..=81
            | 101
            | 102
            | 110..=115
            | 118..=121
            | 123
            | 130
            | 133
            | 134
            | 142..=147
            | 149..=153
            | 155..=159
            | 174
            | 177
            | 181..=186
            | 188..=191
            | 206
            | 209
            | 213..=223
            | 228..=235
            | 240..=247
            | 256
            | 269..=274 => {
                self.simple(Op::Simd(short), &[V, V], &[V])?;
            }

            // The half-precision instructions, a proposal not supported.
            0x120..=0x122 | 0x130..=0x14b | 0x14e | 0x14f => {
                let opcode = as_v8_writes(0xfd, code);
                return self.here(format!(
                    "invalid simd opcode: {opcode:#x} (the half precision proposal is not supported)"
                ));
            }
            _ => return self.here("invalid simd opcode"),
        }
        Ok(())
    }

    fn simd_load(&mut self, code: u16, natural: u32) -> Result<()> {
        let (arg, _, address) = self.memarg(natural)?;
        self.pop_type(address)?;
        self.emit(Op::SimdMem(code, arg));
        self.push(ValType::V128);
        Ok(())
    }

    fn simd_store(&mut self, code: u16, natural: u32) -> Result<()> {
        let (arg, _, address) = self.memarg(natural)?;
        self.pop_types(&[address, ValType::V128])?;
        self.emit(Op::SimdMem(code, arg));
        Ok(())
    }

    /// A lane index, below `lanes`.
    fn lane(&mut self, lanes: u32) -> Result<u8> {
        let at = self.reader.at;
        let lane = self.reader.next_u8("lane")?;
        self.reader.at += 1;
        if u32::from(lane) >= lanes {
            return fail(at, "invalid lane index");
        }
        Ok(lane)
    }

    /// `v128.load8_lane` and its seven relatives, a memory operand *and* a lane.
    fn simd_lane_memory(&mut self, code: u16, width: u32, storing: bool) -> Result<()> {
        let (arg, _, address) = self.memarg(width)?;
        let lane = self.lane(16 >> width)?;
        self.pop_types(&[address, ValType::V128])?;
        self.code.lanes.push((arg, lane));
        let index = self.code.lanes.len() as u32 - 1;
        self.emit(Op::SimdMemLane(code, index));
        if !storing {
            self.push(ValType::V128);
        }
        Ok(())
    }

    fn simd_extract(&mut self, code: u16, lanes: u8, result: ValType) -> Result<()> {
        let lane = self.lane(u32::from(lanes))?;
        self.pop_type(ValType::V128)?;
        self.emit(Op::SimdLane(code, lane));
        self.push(result);
        Ok(())
    }

    fn simd_replace(&mut self, code: u16, lanes: u8, value: ValType) -> Result<()> {
        let lane = self.lane(u32::from(lanes))?;
        self.pop_types(&[ValType::V128, value])?;
        self.emit(Op::SimdLane(code, lane));
        self.push(ValType::V128);
        Ok(())
    }
}

// Structs, arrays and casts

impl<'a> Body<'a, '_> {
    /// The `0xfb` instructions, the garbage-collected types.
    fn gc(&mut self) -> Result<()> {
        let code = self.prefixed_opcode(0xfb)?;
        match code {
            0 | 1 => {
                let index = self.struct_index()?;
                let fields = self.struct_fields(index);
                if code == 0 {
                    let types: Vec<ValType> = fields
                        .iter()
                        .map(|field| field.storage.unpacked())
                        .collect();
                    self.pop_types(&types)?;
                } else {
                    self.check_defaultable_fields(index, fields)?;
                }
                self.emit(if code == 0 {
                    Op::StructNew(index)
                } else {
                    Op::StructNewDefault(index)
                });
                self.push(concrete(index, false));
            }
            2..=4 => {
                let (index, field, declared) = self.field_immediate()?;
                let packed = !matches!(declared.storage, StorageType::Val(_));
                if code == 2 && packed {
                    let kind = storage_name(declared.storage);
                    return self.here(format!(
                        "struct.get: Field {field} of type {index} has type {kind}. Use struct.get_s or struct.get_u instead."
                    ));
                }
                if code != 2 && !packed {
                    let (name, kind) = (self.name(), storage_name(declared.storage));
                    return self.here(format!("{name}: Field {field} of type {index} has type {kind}. Use struct.get instead."));
                }
                self.pop_type(concrete(index, true))?;
                let pair = self.pair(index, field);
                self.emit(match code {
                    2 => Op::StructGet(pair),
                    3 => Op::StructGetS(pair),
                    _ => Op::StructGetU(pair),
                });
                self.push(declared.storage.unpacked());
            }
            5 => {
                let (index, field, declared) = self.field_immediate()?;
                if !declared.mutable {
                    return self.here(format!(
                        "struct.set: Field {field} of type {index} is immutable."
                    ));
                }
                self.pop_types(&[concrete(index, true), declared.storage.unpacked()])?;
                let pair = self.pair(index, field);
                self.emit(Op::StructSet(pair));
            }

            6 | 7 => {
                let index = self.array_index()?;
                let element = self.array_field(index);
                if code == 6 {
                    self.pop_types(&[element.storage.unpacked(), I32])?;
                } else {
                    self.check_defaultable_element(index, element)?;
                    self.pop_types(&[I32])?;
                }
                self.emit(if code == 6 {
                    Op::ArrayNew(index)
                } else {
                    Op::ArrayNewDefault(index)
                });
                self.push(concrete(index, false));
            }
            8 => {
                let (index, count) = self.array_new_fixed()?;
                let pair = self.pair(index, count);
                self.emit(Op::ArrayNewFixed(pair));
            }
            9 | 10 => {
                let index = self.array_index()?;
                let element = self.array_field(index);
                let segment = if code == 9 {
                    if element.storage.unpacked().is_ref() {
                        return self.here(format!(
                            "array.new_data can only be used with numeric-type arrays, found array type #{index} instead"
                        ));
                    }
                    self.data_immediate("data segment")?
                } else {
                    if !element.storage.unpacked().is_ref() {
                        return self.here(format!(
                            "array.new_elem can only be used with reference-type arrays, found array type #{index} instead"
                        ));
                    }
                    let (segment, held) = self.elem_immediate("element segment")?;
                    let wanted = element.storage.unpacked();
                    if !self.context.matches(ValType::Ref(held), wanted) {
                        return self.here(format!(
                            "array.new_elem: segment type {held} is not a subtype of array element type {wanted}"
                        ));
                    }
                    segment
                };
                self.pop_types(&[I32, I32])?;
                let pair = self.pair(index, segment);
                self.emit(if code == 9 {
                    Op::ArrayNewData(pair)
                } else {
                    Op::ArrayNewElem(pair)
                });
                self.push(concrete(index, false));
            }
            11..=13 => {
                let index = self.array_index()?;
                let element = self.array_field(index);
                let packed = !matches!(element.storage, StorageType::Val(_));
                if code == 11 && packed {
                    let kind = storage_name(element.storage);
                    return self.here(format!(
                        "array.get: Array type {index} has type {kind}. Use array.get_s or array.get_u instead."
                    ));
                }
                if code != 11 && !packed {
                    let (name, kind) = (self.name(), storage_name(element.storage));
                    return self.here(format!(
                        "{name}: Array type {index} has type {kind}. Use array.get instead."
                    ));
                }
                self.pop_types(&[concrete(index, true), I32])?;
                self.emit(match code {
                    11 => Op::ArrayGet(index),
                    12 => Op::ArrayGetS(index),
                    _ => Op::ArrayGetU(index),
                });
                self.push(element.storage.unpacked());
            }
            14 => {
                let index = self.array_index()?;
                let element = self.array_field(index);
                if !element.mutable {
                    return self.here(format!("array.set: Array type {index} is immutable"));
                }
                self.pop_types(&[concrete(index, true), I32, element.storage.unpacked()])?;
                self.emit(Op::ArraySet(index));
            }
            15 => {
                self.pop_type(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::Array,
                }))?;
                self.emit(Op::ArrayLen);
                self.push(I32);
            }
            16 => {
                let index = self.array_index()?;
                let element = self.array_field(index);
                if !element.mutable {
                    return self.here(format!("array.init: Array type #{index} is immutable"));
                }
                self.pop_types(&[concrete(index, true), I32, element.storage.unpacked(), I32])?;
                self.emit(Op::ArrayFill(index));
            }
            17 => {
                let destination = self.array_index()?;
                let into = self.array_field(destination);
                if !into.mutable {
                    return self.here(format!(
                        "array.copy: immediate destination array type #{destination} is immutable"
                    ));
                }
                let source = self.array_index()?;
                let from = self.array_field(source);
                // A packed element is copied only into one of exactly its own width, `unpacked`
                // makes an `i8` and an `i16` both look like `i32`, and they are not the same array.
                let same_packing = match (from.storage, into.storage) {
                    (StorageType::Val(_), StorageType::Val(_)) => true,
                    (a, b) => a == b,
                };
                if !same_packing
                    || !self
                        .context
                        .matches(from.storage.unpacked(), into.storage.unpacked())
                {
                    return self.here(format!(
                        "array.copy: source array's #{source} element type is not a subtype of destination array's #{destination} element type"
                    ));
                }
                self.pop_types(&[
                    concrete(destination, true),
                    I32,
                    concrete(source, true),
                    I32,
                    I32,
                ])?;
                self.emit(Op::ArrayCopy);
            }
            18 | 19 => {
                let index = self.array_index()?;
                let element = self.array_field(index);
                let name = self.name();
                if !element.mutable {
                    return self.here(format!("{name} can only be used with mutable arrays, found array type #{index} instead"));
                }
                let wanted = element.storage.unpacked();
                let segment = if code == 18 {
                    if wanted.is_ref() {
                        return self.here(format!(
                            "{name} can only be used with numeric-type arrays, found array type #{index} instead"
                        ));
                    }
                    self.data_immediate("data segment")?
                } else {
                    if !wanted.is_ref() {
                        return self.here(format!(
                            "{name} can only be used with reference-type arrays, found array type #{index} instead"
                        ));
                    }
                    let (segment, held) = self.elem_immediate("element segment")?;
                    if !self.context.matches(ValType::Ref(held), wanted) {
                        return self.here(format!("{name}: segment type {held} is not a subtype of array element type {wanted}"));
                    }
                    segment
                };
                self.pop_types(&[concrete(index, true), I32, I32, I32])?;
                let pair = self.pair(index, segment);
                self.emit(if code == 18 {
                    Op::ArrayInitData(pair)
                } else {
                    Op::ArrayInitElem(pair)
                });
            }

            20..=23 => {
                let nullable = code == 21 || code == 23;
                let heap = self.heap_type()?;
                let target = RefType { nullable, heap };
                let given = self.pop()?;
                if code <= 21 {
                    self.push(I32);
                }
                if let Slot::Known(kind, producer) = given {
                    let same = match kind {
                        ValType::Ref(given) => {
                            self.context.universe(given.heap) == self.context.universe(heap)
                        }
                        _ => false,
                    };
                    if !same {
                        let (name, maker) = (self.name(), opcode(producer.op));
                        let wanted = ValType::Ref(RefType {
                            nullable: false,
                            heap,
                        });
                        return fail(
                            producer.at as usize,
                            format!(
                                "Invalid types for {name}: {maker} of type {kind} has to be in the same reference type hierarchy as {wanted}"
                            ),
                        );
                    }
                }
                let given = match given {
                    Slot::Known(ValType::Ref(given), _) => given,
                    _ => RefType {
                        nullable: true,
                        heap: HeapType::Any,
                    },
                };
                let index = self.cast(target, given);
                if code <= 21 {
                    self.emit(Op::RefTest(index));
                } else {
                    self.emit(Op::RefCast(index));
                    self.push(ValType::Ref(target));
                }
            }
            24 | 25 => self.br_on_cast(code == 25)?,

            26 | 27 => {
                self.convert_extern(code == 26)?;
                self.emit(if code == 26 {
                    Op::AnyConvertExtern
                } else {
                    Op::ExternConvertAny
                });
            }
            28 => {
                self.pop_type(I32)?;
                self.emit(Op::RefI31);
                self.push(ValType::Ref(RefType {
                    nullable: false,
                    heap: HeapType::I31,
                }));
            }
            29 | 30 => {
                self.pop_type(ValType::Ref(RefType {
                    nullable: true,
                    heap: HeapType::I31,
                }))?;
                self.emit(if code == 29 { Op::I31GetS } else { Op::I31GetU });
                self.push(I32);
            }

            // What is not supported, the shared and descriptor instructions, the unchecked cast, and
            // the strings of the stringref proposal.
            0x1f => {
                return self.here(
                    "Invalid opcode 0xfb1f (the shared-everything threads proposal is not supported)",
                );
            }
            0x20..=0x26 => {
                let opcode = as_v8_writes(0xfb, code);
                return self.here(format!(
                    "Invalid opcode {opcode:#x} (the custom descriptors proposal is not supported)"
                ));
            }
            0x4c => return self.here("Invalid opcode 0xfb4c (ref.cast_nop is not supported)"),
            0x80.. if code <= 0xff => {
                let opcode = as_v8_writes(0xfb, code);
                return self.here(format!(
                    "Invalid opcode {opcode:#x} (the stringref proposal is not supported)"
                ));
            }
            _ => return self.here(format!("invalid gc opcode: {:x}", as_v8_writes(0xfb, code))),
        }
        Ok(())
    }

    /// `any.convert_extern` and `extern.convert_any`, keeping nullability.
    fn convert_extern(&mut self, inward: bool) -> Result<()> {
        let (from, to) = if inward {
            (HeapType::Extern, HeapType::Any)
        } else {
            (HeapType::Any, HeapType::Extern)
        };
        let given = self.pop_type(ValType::Ref(RefType {
            nullable: true,
            heap: from,
        }))?;
        let nullable = match given {
            Slot::Known(ValType::Ref(kind), _) => kind.nullable,
            _ => true,
        };
        self.push(ValType::Ref(RefType { nullable, heap: to }));
        Ok(())
    }

    /// `array.new_fixed`, an array type and how many operands it takes.
    fn array_new_fixed(&mut self) -> Result<(u32, u32)> {
        let index = self.array_index()?;
        let count = self.reader.u32("array.new_fixed length")?;
        if count > limits::ARRAY_NEW_FIXED {
            let most = limits::ARRAY_NEW_FIXED;
            return self.here(format!(
                "Requested length {count} for array.new_fixed too large, maximum is {most}"
            ));
        }
        let element = self.array_field(index).storage.unpacked();
        self.pop_types(&vec![element; count as usize])?;
        self.push(concrete(index, false));
        Ok((index, count))
    }

    fn check_defaultable_fields(&self, index: u32, fields: &[FieldType]) -> Result<()> {
        for (at, field) in fields.iter().enumerate() {
            if !Self::defaultable(field.storage.unpacked()) {
                let (name, kind) = (self.name(), storage_name(field.storage));
                return self.here(format!(
                    "{name}: struct type {index} has field {at} of non-defaultable type {kind}"
                ));
            }
        }
        Ok(())
    }

    fn check_defaultable_element(&self, index: u32, element: FieldType) -> Result<()> {
        if !Self::defaultable(element.storage.unpacked()) {
            let (name, kind) = (self.name(), storage_name(element.storage));
            return self.here(format!(
                "{name}: array type {index} has non-defaultable element type {kind}"
            ));
        }
        Ok(())
    }

    /// `br_on_cast` and `br_on_cast_fail`.
    fn br_on_cast(&mut self, on_failure: bool) -> Result<()> {
        let at = self.reader.at;
        let flags = self.reader.next_u8("br_on_cast flags")?;
        self.reader.at += 1;
        if flags & !0x03 != 0 {
            return fail(at, format!("invalid br_on_cast flags {flags}"));
        }
        let (depth, frame) = self.depth()?;
        let from = RefType {
            nullable: flags & 1 != 0,
            heap: self.heap_type()?,
        };
        let to = RefType {
            nullable: flags & 2 != 0,
            heap: self.heap_type()?,
        };
        if !self.context.matches(ValType::Ref(to), ValType::Ref(from)) {
            let name = self.name();
            return self.here(format!(
                "invalid types for {name}: {to} is not a subtype of {from}"
            ));
        }
        // What each edge carries, the branch takes the narrower type when it succeeds, and what is
        // left over when it does not.
        let remainder = RefType {
            nullable: from.nullable && !to.nullable,
            heap: from.heap,
        };
        let (taken, kept) = if on_failure {
            (remainder, to)
        } else {
            (to, remainder)
        };

        let made = match self.pop_type(ValType::Ref(from))? {
            Slot::Known(_, producer) => producer,
            Slot::Unknown => self.current,
        };
        let types = self.label_types(depth);
        if types.is_empty() {
            return self.here(format!(
                "{} must target a branch of arity at least 1",
                self.name()
            ));
        }
        self.push(ValType::Ref(taken));
        self.check_merge(&types, false, Merge::Branch, true, true)?;

        if self.writing() {
            let target = &self.frames[frame];
            let (num_height, ref_height) = (target.num_height, target.ref_height);
            let (arity_num, arity_ref) = split(&types[..types.len() - 1]);
            let record = super::instr::CastBranch {
                to: self.cast_target(to, from),
                jump: Jump {
                    pc: 0,
                    label: 0,
                    num_height,
                    ref_height,
                    num_arity: arity_num as u16,
                    ref_arity: arity_ref as u16 + 1,
                },
            };
            self.code.cast_branches.push(record);
            let index = self.code.cast_branches.len() as u32 - 1;
            let op = self.emit(if on_failure {
                Op::BrOnCastFail(index)
            } else {
                Op::BrOnCast(index)
            });
            self.resolve(
                frame,
                Patch {
                    op,
                    jump: None,
                    catch: None,
                    cast: Some(index),
                },
            );
        }
        // What is left on the stack when the branch was not taken, the value itself, narrowed, when
        // a cast that succeeded branched, and the cast's result when one that failed did.
        self.pop()?;
        if on_failure {
            self.push(ValType::Ref(kept));
        } else {
            self.push_from(ValType::Ref(kept), made);
        }
        Ok(())
    }

    /// Records what a `ref.test` or `ref.cast` is looking for.
    fn cast(&mut self, target: RefType, given: RefType) -> u32 {
        let record = self.cast_target(target, given);
        self.code.casts.push(record);
        self.code.casts.len() as u32 - 1
    }

    /// A cast's target, with what validation knows of the reference `given` it tests.
    fn cast_target(&self, target: RefType, given: RefType) -> super::instr::CastTarget {
        let given_aggregate = match given.heap {
            HeapType::Struct | HeapType::Array | HeapType::None => true,
            HeapType::Concrete(index) => matches!(
                self.context.composite(index),
                Some(CompositeType::Struct(_) | CompositeType::Array(_))
            ),
            _ => false,
        };
        let aggregate = match target.heap {
            HeapType::Concrete(index) => {
                self.context
                    .module
                    .types
                    .get(index as usize)
                    .and_then(|entry| {
                        matches!(
                            entry.composite,
                            CompositeType::Struct(_) | CompositeType::Array(_)
                        )
                        .then(|| {
                            (
                                entry.is_final,
                                super::decode::depth(self.context.module, index) as u8,
                            )
                        })
                    })
            }
            _ => None,
        };
        super::instr::CastTarget {
            nullable: target.nullable,
            heap: self.canonical_heap(target.heap),
            given_nullable: given.nullable,
            given_aggregate,
            aggregate,
        }
    }

    /// A heap type with its concrete case canonicalized, for run-time tests across modules.
    fn canonical_heap(&self, heap: HeapType) -> HeapType {
        match heap {
            HeapType::Concrete(index) => HeapType::Concrete(
                self.context
                    .canonical
                    .get(index as usize)
                    .copied()
                    .unwrap_or(u32::MAX),
            ),
            other => other,
        }
    }

    /// A struct type index.
    fn struct_index(&mut self) -> Result<u32> {
        let (at, index) = self.index("struct index")?;
        match self.context.composite(index) {
            Some(CompositeType::Struct(_)) => Ok(index),
            _ => fail(at, format!("invalid struct index: {index}")),
        }
    }

    /// An array type index.
    fn array_index(&mut self) -> Result<u32> {
        let (at, index) = self.index("array index")?;
        match self.context.composite(index) {
            Some(CompositeType::Array(_)) => Ok(index),
            _ => fail(at, format!("invalid array index: {index}")),
        }
    }

    /// A struct type and one of its fields.
    fn field_immediate(&mut self) -> Result<(u32, u32, FieldType)> {
        let index = self.struct_index()?;
        let (at, field) = self.index("field index")?;
        match self.struct_fields(index).get(field as usize) {
            Some(&held) => Ok((index, field, held)),
            None => fail(at, format!("invalid field index: {field}")),
        }
    }

    /// The fields of a type known to be a struct.
    fn struct_fields(&self, index: u32) -> &'a [FieldType] {
        match self.context.composite(index) {
            Some(CompositeType::Struct(structure)) => &structure.fields,
            _ => &[],
        }
    }

    /// The element of a type known to be an array.
    fn array_field(&self, index: u32) -> FieldType {
        match self.context.composite(index) {
            Some(CompositeType::Array(field)) => *field,
            _ => FieldType {
                storage: StorageType::I8,
                mutable: false,
            },
        }
    }
}

/// The type `(ref null? $index)`.
fn concrete(index: u32, nullable: bool) -> ValType {
    ValType::Ref(RefType {
        nullable,
        heap: HeapType::Concrete(index),
    })
}

/// A field's type, a packed one as `i8` or `i16`.
fn storage_name(storage: StorageType) -> String {
    match storage {
        StorageType::Val(kind) => kind.to_string(),
        StorageType::I8 => "i8".to_string(),
        StorageType::I16 => "i16".to_string(),
    }
}

impl Body<'_, '_> {
    /// The `0xfe` instructions.
    ///
    /// Every one of them must be *exactly* aligned, an atomic access that straddles two words is
    /// not one, which is the only way their memory operand differs from an ordinary one.
    fn atomics(&mut self) -> Result<()> {
        let code = self.prefixed_opcode(0xfe)?;
        // Asked before any immediate is read, an opcode there is none of is the error, not the
        // bytes after it.
        match code {
            0x00..=0x03 | 0x10..=0x4e => {}
            // The shared-everything proposal's, which is not supported.
            0x04..=0x07 | 0x5c..=0x71 => {
                let opcode = as_v8_writes(0xfe, code);
                return self.here(format!(
                    "Invalid opcode {opcode:#x} (the shared-everything threads proposal is not supported)"
                ));
            }
            _ => {
                return self.here(format!(
                    "invalid atomic opcode: {:#x}",
                    as_v8_writes(0xfe, code)
                ));
            }
        }
        let short = u16::try_from(code).unwrap_or(u16::MAX);
        if code == 0x03 {
            let at = self.reader.at;
            match self.reader.next_u8("memory order")? {
                0 => {}
                1 => {
                    return fail(
                        at,
                        "invalid memory ordering: acquire-release is not supported",
                    );
                }
                order => return fail(at, format!("invalid memory ordering {order}")),
            }
            self.reader.at += 1;
            self.emit(Op::Fence);
            return Ok(());
        }
        // The natural alignment of each, by the width it touches.
        let natural = match code {
            0x00 | 0x01 | 0x10 | 0x17 | 0x1e | 0x25 | 0x2c | 0x33 | 0x3a | 0x41 | 0x48 => 2,
            0x02 | 0x11 | 0x18 | 0x1f | 0x26 | 0x2d | 0x34 | 0x3b | 0x42 | 0x49 => 3,
            0x12 | 0x14 | 0x19 | 0x1b | 0x20 | 0x22 | 0x27 | 0x29 | 0x2e | 0x30 | 0x35 | 0x37
            | 0x3c | 0x3e | 0x43 | 0x45 | 0x4a | 0x4c => 0,
            0x13 | 0x15 | 0x1a | 0x1c | 0x21 | 0x23 | 0x28 | 0x2a | 0x2f | 0x31 | 0x36 | 0x38
            | 0x3d | 0x3f | 0x44 | 0x46 | 0x4b | 0x4d => 1,
            _ => 2,
        };
        let (arg, align, address) = self.memarg(natural)?;
        if align != natural {
            return self.here(format!(
                "invalid alignment for atomic operation; expected alignment is {natural}, actual alignment is {align}"
            ));
        }
        // An access whose offset and width alone are past the most its memory may ever hold traps
        // out of bounds whatever its address, before its alignment is asked.
        if self.never_in_bounds(arg, 1 << natural) {
            self.emit(Op::OutOfBounds);
        }
        match code {
            // `notify` counts the agents it woke. `wait` says why it stopped.
            0x00 => {
                self.pop_types(&[address, I32])?;
                self.emit(Op::Atomic(short, arg));
                self.push(I32);
            }
            0x01 | 0x02 => {
                let expected = if code == 0x01 { I32 } else { I64 };
                self.pop_types(&[address, expected, I64])?;
                self.emit(Op::Atomic(short, arg));
                self.push(I32);
            }
            // Loads.
            0x10 | 0x12 | 0x13 => {
                self.pop_type(address)?;
                self.emit(Op::Atomic(short, arg));
                self.push(I32);
            }
            0x11 | 0x14..=0x16 => {
                self.pop_type(address)?;
                self.emit(Op::Atomic(short, arg));
                self.push(I64);
            }
            // Stores.
            0x17 | 0x19 | 0x1a => {
                self.pop_types(&[address, I32])?;
                self.emit(Op::Atomic(short, arg));
            }
            0x18 | 0x1b..=0x1d => {
                self.pop_types(&[address, I64])?;
                self.emit(Op::Atomic(short, arg));
            }
            // Read-modify-write, and the compare-and-exchange that takes one operand more.
            _ => {
                let kind = if is_wide_atomic(code) { I64 } else { I32 };
                if code >= 0x48 {
                    self.pop_types(&[address, kind, kind])?;
                } else {
                    self.pop_types(&[address, kind])?;
                }
                self.emit(Op::Atomic(short, arg));
                self.push(kind);
            }
        }
        Ok(())
    }

    /// Whether a memory operand can never be in bounds.
    fn never_in_bounds(&self, arg: u32, width: u64) -> bool {
        let Some(&held) = self.code.memargs.get(arg as usize) else {
            return false;
        };
        let Some(memory) = self.context.memory(held.memory) else {
            return false;
        };
        let ceiling = limits::memory_pages(memory.limits.wide);
        let most = memory.limits.max.unwrap_or(ceiling).min(ceiling) * PAGE_SIZE;
        held.offset.checked_add(width).is_none_or(|end| end > most)
    }
}

/// Whether an atomic read-modify-write works on 64 bits.
///
/// The opcodes run in blocks of seven, `i32`, `i64`, then the narrow forms of each, so which one a
/// code is follows from its place in its block.
pub(crate) fn is_wide_atomic(code: u32) -> bool {
    if !(0x1e..=0x4e).contains(&code) {
        return false;
    }
    matches!((code - 0x1e) % 7, 1 | 4 | 5 | 6)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a body lowers to, for a test that needs to see it.
    fn lower(bytes: &[u8]) -> Vec<Code> {
        // Each type its own number, as a lone module's types get.
        let mut next = 0;
        let (module, canonical) = super::super::decode::module(bytes, &mut |group, _| {
            let first = next;
            next += group.types.len() as u32;
            first
        })
        .expect("decodes");
        super::module(&module, bytes, &canonical).expect("validates")
    }

    /// A module large enough for [`module`] to check on several threads.
    ///
    /// [`module`]: super::module
    fn large(count: usize, odd: &[(usize, &[u8])]) -> Vec<u8> {
        fn leb(mut value: usize, out: &mut Vec<u8>) {
            loop {
                let byte = (value & 0x7f) as u8;
                value >>= 7;
                out.push(if value == 0 { byte } else { byte | 0x80 });
                if value == 0 {
                    return;
                }
            }
        }
        fn section(id: u8, contents: &[u8], out: &mut Vec<u8>) {
            out.push(id);
            leb(contents.len(), out);
            out.extend_from_slice(contents);
        }
        let mut bytes = b"\0asm\x01\0\0\0".to_vec();
        section(1, &[1, 0x60, 0, 0], &mut bytes);
        let mut funcs = Vec::new();
        leb(count, &mut funcs);
        funcs.extend(std::iter::repeat_n(0, count));
        section(3, &funcs, &mut bytes);
        let filler: Vec<u8> = [0x41, 0, 0x1a].repeat(40);
        let mut code = Vec::new();
        leb(count, &mut code);
        for at in 0..count {
            let ops = odd
                .iter()
                .find(|(which, _)| *which == at)
                .map_or(&*filler, |(_, ops)| ops);
            leb(ops.len() + 2, &mut code);
            code.push(0);
            code.extend_from_slice(ops);
            code.push(0x0b);
        }
        section(10, &code, &mut bytes);
        bytes
    }

    /// What checking the bodies one after another in one thread answers.
    fn in_order(module: &Module, bytes: &[u8], canonical: &[u32]) -> Result<Vec<Code>> {
        let context = Context::new(module, canonical);
        let mut detected = Detected::default();
        (0..module.bodies.len())
            .map(|at| numbered(&context, bytes, at, &mut detected, &mut Scratch::default()))
            .collect()
    }

    /// Each body written into the room the bodies before it left is the body lowered alone, so no
    /// table carries anything from one body to the next.
    #[test]
    fn a_body_written_after_others_is_the_body_lowered_alone() {
        // `i64.const 1 << 42`, `drop`, a constant too wide for its op.
        let wide: &[u8] = &[0x42, 0x80, 0x80, 0x80, 0x80, 0x80, 0x80, 0x01, 0x1a];
        // `block`, `i32.const 0`, `br_table 0 0`, `end`.
        let table: &[u8] = &[0x02, 0x40, 0x41, 0x00, 0x0e, 0x01, 0x00, 0x00, 0x0b];
        // `loop`, `end`, `block`, `br 0`, `end`.
        let blocks: &[u8] = &[0x03, 0x40, 0x0b, 0x02, 0x40, 0x0c, 0x00, 0x0b];
        let bytes = large(6, &[(0, wide), (1, table), (2, blocks), (3, wide)]);
        let (module, canonical) =
            super::super::decode::module(&bytes, &mut |_, _| 0).expect("decodes");
        let context = Context::new(&module, &canonical);
        let mut scratch = Scratch::default();
        for at in 0..module.bodies.len() {
            let written = numbered(&context, &bytes, at, &mut Detected::default(), &mut scratch);
            let alone = numbered(
                &context,
                &bytes,
                at,
                &mut Detected::default(),
                &mut Scratch::default(),
            );
            assert_eq!(
                format!("{:?}", written.expect("validates")),
                format!("{:?}", alone.expect("validates")),
                "body {at}"
            );
        }
    }

    #[test]
    fn bodies_checked_apart_answer_as_in_order() {
        let legacy: &[u8] = &[0x06, 0x40, 0x01, 0x19, 0x0b];
        let new: &[u8] = &[0x41, 0, 0x1a, 0x1f, 0x40, 0x00, 0x0b];
        let wrong: &[u8] = &[0x6a];
        // A body of a large share of the module, checked before the others.
        let big = [0x41, 0, 0x1a].repeat(40_000);
        let big_wrong = [&*big, wrong].concat();
        let cases = [
            (vec![(1500, &*big)], ""),
            (vec![(1200, wrong), (2800, &*big_wrong)], "#1200 failed"),
            (vec![(2800, &*big_wrong)], "#2800 failed"),
            (vec![], ""),
            (
                vec![(1000, legacy), (2000, new)],
                "#2000 failed: module uses a mix",
            ),
            (vec![(2500, wrong)], "#2500 failed"),
            (
                vec![(1200, new), (2600, wrong), (2900, legacy)],
                "#2600 failed",
            ),
        ];
        for (odd, said) in cases {
            let bytes = large(3000, &odd);
            assert!(
                bytes.len() > PARALLEL_FROM,
                "large enough to be checked apart"
            );
            let (module, canonical) =
                super::super::decode::module(&bytes, &mut |_, _| 0).expect("decodes");
            let apart = super::module(&module, &bytes, &canonical)
                .map(|codes| codes.len())
                .map_err(|error| (error.message, error.at));
            let along = in_order(&module, &bytes, &canonical)
                .map(|codes| codes.len())
                .map_err(|error| (error.message, error.at));
            assert_eq!(apart, along, "{odd:?}");
            assert!(
                apart
                    .as_ref()
                    .err()
                    .map_or("", |(message, _)| message.as_str())
                    .contains(said),
                "{apart:?}"
            );
        }
    }

    #[test]
    fn one_operand_is_popped_where_there_is_one() {
        let validated = |ops: &[u8]| {
            let bytes = large(1, &[(0, ops)]);
            let (module, canonical) =
                super::super::decode::module(&bytes, &mut |_, _| 0).expect("decodes");
            super::module(&module, &bytes, &canonical)
                .map(|codes| codes.len())
                .map_err(|error| error.message)
        };
        assert_eq!(validated(&[0x41, 0, 0x04, 0x40, 0x0b]), Ok(1));
        assert!(
            validated(&[0x04, 0x40, 0x0b]).is_err_and(|said| said.contains("not enough arguments"))
        );
        assert!(
            validated(&[0x43, 0, 0, 0, 0, 0x04, 0x40, 0x0b])
                .is_err_and(|said| said.contains("expected type i32"))
        );
        assert_eq!(validated(&[0x00, 0x04, 0x40, 0x0b]), Ok(1));
    }

    #[test]
    #[cfg_attr(miri, ignore = "Miri has no file system to ask")]
    fn br_table_targets() {
        let path = crate::switches::env_text("ROCKJUMPER_WASM_TRACE_VALIDATOR").unwrap_or_default();
        if path.is_empty() {
            return;
        }
        let bytes = std::fs::read(&path).expect("reads");
        for code in lower(&bytes) {
            println!(
                "--- body: {} locals, {} params",
                code.num_locals, code.num_params
            );
            for (at, op) in code.ops.iter().enumerate() {
                println!("  {at:3}  {op:?}");
            }
            for (at, jump) in code.jumps.iter().enumerate() {
                println!("  jump {at}: {jump:?}");
            }
            println!("  targets: {:?}", code.targets);
        }
    }
}
