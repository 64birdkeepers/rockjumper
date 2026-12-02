// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The lowering of a graph into machine code, and its state while it writes.

use super::wasm;
use std::collections::{BTreeMap, BTreeSet};

use super::super::alloc::{self, Allocation, Instr, Loc, Move, Numbering, Registers, Source};
use super::super::convention::Convention;
use super::super::{layout, select};
use crate::abi::{self, World};
use crate::layout::{
    self as contract, CANONICAL_NAN, EMPTY_BITS, FALSE, NEGATIVE_ZERO, SlotPlace, TAG_BASE,
    TAG_INT, TAG_OBJECT, TRUE, UNDEFINED,
};
use crate::native::machine::{Cond, FReg, Label, Reg};
use crate::opt::graph::{
    Admit, BlockId, ByteOrder, DataAlso, End, FastKind, FieldCase, Graph, Hole, NodeId, Op,
    OperatorSite, Repr, RuntimeCall, Type,
};
use crate::opt::liveness;

/// Whether arm64's logical instructions take `mask` as an immediate, a repeating run of ones.
pub(super) fn arm64_logical(mask: u32) -> bool {
    crate::native::arm64::logical_immediate(u64::from(mask), false).is_some()
}

/// How many bigint operators have an entry of their own ([`Runtime::bigint_arithmetic`]).
pub const BIGINT_OPERATORS: usize = 10;

/// What the lowering needs of the engine, its runtime functions, thunks and record facts.
#[derive(Clone, Copy, Debug, Default)]
pub struct Runtime {
    /// The deopt thunk, which every exit goes to.
    pub deopt: usize,
    /// The thunk a call to anything that is not a function of bytecode goes through.
    pub call_generic: usize,
    /// The thunk running the engine's own call, which refuses a class constructor without `new`.
    pub interpreter: usize,
    /// A built-in entered directly ([`Op::CallNative`]).
    ///
    /// `fn(engine, native, function, realm, argc, args) -> u64`.
    pub native_direct: usize,
    /// A spec host function entered directly with its receiver's word ([`Op::CallSpec`]).
    ///
    /// `fn(engine, spec, function | realm << 32, argc, args, word) -> u64`.
    pub spec_direct: usize,
    /// `fn(engine) -> u64`, throws the `RangeError` of a stack that ran out.
    pub stack_overflow: usize,
    /// `ROCKJUMPER_JIT_CHECK_SHADOW`'s report of a value read from a place not holding it.
    ///
    /// `fn(node, instruction, written, body) -> u64`, which aborts.
    pub shadow_mismatch: usize,
    /// `fn(engine, code, at, value) -> u64`, throws the value, `code` and `at` placing it.
    pub throw: usize,
    /// `fn(engine, code, cache) -> u64`.
    pub get_global: usize,
    /// The shim of [`RuntimeCall::SetGlobal`].
    pub set_global: usize,
    /// The shim of [`RuntimeCall::GetPrivate`].
    pub get_private: usize,
    /// The shim of [`RuntimeCall::SetPrivate`].
    pub set_private: usize,
    /// The shim of [`RuntimeCall::DefinePrivate`].
    pub define_private: usize,
    /// The shim of [`RuntimeCall::OpenIterator`].
    pub open_iterator: usize,
    /// The shim of [`RuntimeCall::OpenAsyncIterator`].
    pub open_async_iterator: usize,
    /// The shim of [`RuntimeCall::NextForAwait`].
    pub next_for_await: usize,
    /// An async generator resumed by a `for await` step ([`Op::AsyncGeneratorNext`]).
    ///
    /// `fn(engine, generator, answer) -> u64`.
    pub async_generator_asked: usize,
    /// The shim of [`RuntimeCall::AsyncClose`].
    pub async_close: usize,
    /// The shim of [`RuntimeCall::AsyncCloseCheck`].
    pub async_close_check: usize,
    /// The shim of [`RuntimeCall::IteratorNext`].
    pub iterator_next: usize,
    /// The shim of [`RuntimeCall::IteratorSkip`].
    pub iterator_skip: usize,
    /// The shim of [`RuntimeCall::IteratorStep`].
    pub iterator_step: usize,
    /// The shim of [`RuntimeCall::IteratorClose`].
    pub iterator_close: usize,
    /// [`RuntimeCall::Concat`], `fn(engine, count, parts) -> u64`.
    pub concat: usize,
    /// Two strings joined ([`RuntimeCall::JoinStrings`]), onto a bigger buffer where `building`.
    ///
    /// `fn(engine, building, left, right) -> u64`.
    pub join_strings: usize,
    /// `fn(engine, number) -> u64`, a number as a string ([`RuntimeCall::NumberToString`]).
    pub number_to_string: usize,
    /// `fn(engine, value) -> u64`, [`RuntimeCall::ObjectOf`] of a value that is no object.
    pub object_of: usize,
    /// `fn(engine, collection, key) -> u64`, [`RuntimeCall::TableGet`].
    pub table_get: usize,
    /// The shim of [`RuntimeCall::TableHas`].
    pub table_has: usize,
    /// `fn(engine, object, key) -> u64`, [`Op::HasOwn`]'s slow way, a boolean or `THREW`.
    pub has_own: usize,
    /// `fn(engine, collection, key, value) -> u64`, [`RuntimeCall::TableSet`].
    pub table_set: usize,
    /// `fn(engine, collection, key) -> u64`, [`RuntimeCall::TableDelete`].
    pub table_delete: usize,
    /// `fn(engine, unit) -> u64`, [`RuntimeCall::UnitString`] past the kept strings.
    pub unit_string: usize,
    /// `fn(engine, kind) -> u64`, [`RuntimeCall::NewCollection`].
    pub new_collection: usize,
    /// `fn(engine, which, argument) -> u64`, [`RuntimeCall::NewTyped`].
    pub new_typed: usize,
    /// `fn(engine, which, new_target, first, second, third) -> u64`,
    /// [`RuntimeCall::ConstructTyped`].
    pub construct_typed: usize,
    /// `fn(engine, set, iterator) -> u64`, [`RuntimeCall::TableStep`].
    pub table_step: usize,
    /// `fn(engine, test, receiver, argument) -> u64`, [`RuntimeCall::RegExpExec`].
    pub regexp_exec: usize,
    /// The answer of a match the code found itself ([`RuntimeCall::RegExpExec`]).
    ///
    /// `fn(engine, test) -> u64`, the receiver and subject in [`World::regexp_values`].
    pub regexp_found: usize,
    /// The replace of a match the code found itself ([`RuntimeCall::StringReplace`]).
    ///
    /// `fn(engine) -> u64`, the receiver, subject and replacement in [`World::regexp_values`].
    pub regexp_replace_found: usize,
    /// The error a [`Op::CallWasm`] status stands for, thrown, `fn(engine, status) -> u64`.
    pub wasm_failed: usize,
    /// The shim of [`RuntimeCall::NewRegExp`].
    pub new_regexp: usize,
    /// The shim of [`RuntimeCall::ForInStart`].
    pub for_in_start: usize,
    /// The shim of [`RuntimeCall::ForInNext`].
    pub for_in_next: usize,
    /// The shim of [`RuntimeCall::DeleteProp`].
    pub delete_prop: usize,
    /// The shim of [`RuntimeCall::DeleteElem`].
    pub delete_elem: usize,
    /// The shim of [`RuntimeCall::SuperBase`].
    pub super_base: usize,
    /// The shim of [`RuntimeCall::Home`].
    pub home: usize,
    /// The shim of [`RuntimeCall::SuperConstructor`].
    pub super_constructor: usize,
    /// `fn(engine, function, new_target) -> u64`, [`RuntimeCall::ThisFor`].
    pub this_for: usize,
    /// `fn(engine, function, new_target, value) -> u64`, [`RuntimeCall::ObjectFor`].
    pub object_for: usize,
    /// The shim of [`RuntimeCall::FieldInitializers`].
    pub field_initializers: usize,
    /// `fn(engine, key, target, answer) -> u64`, [`RuntimeCall::ProxyVouch`].
    pub proxy_vouch: usize,
    /// The shim of [`RuntimeCall::GetSuper`].
    pub get_super: usize,
    /// The shim of [`RuntimeCall::TemplateObject`].
    pub template_object: usize,
    /// The shim of [`RuntimeCall::SetHome`].
    pub set_home: usize,
    /// The shim of [`RuntimeCall::AppendSpread`].
    pub append_spread: usize,
    /// The shim of [`RuntimeCall::TakeError`].
    pub take_error: usize,
    /// The shim of [`RuntimeCall::Initialized`].
    pub initialized: usize,
    /// `fn(engine, array, count) -> u64`, room for `count` more elements in the array's dense run.
    pub grow_run: usize,
    /// An object's run widened for a store, `fn(engine, object, to, value) -> u64`.
    pub convert_run: usize,
    /// What a back edge asks when the doorbell rang (`Op::Poll`), `fn(engine) -> u64`.
    ///
    /// Zero to carry on, [`abi::POLL_LEAVE`], or `THREW`.
    pub poll: usize,
    /// `fn(engine, code, header, scopes, turn) -> u64`, a tier poll.
    ///
    /// It asks for or takes Peak code, then polls.
    pub tier_poll: usize,
    /// `fn(engine, op, code, at, left, right) -> u64`.
    pub binary: usize,
    /// `fn(engine, op, code, at, left, right) -> u64`, a boolean, boxed.
    pub compare: usize,
    /// `fn(engine, op, code, at, value) -> u64`.
    pub unary: usize,
    /// `fn(engine, left, right) -> u64`, `===` of two strings or bigints, 0 or 1.
    pub strict_equal: usize,
    /// `fn(engine, left, right, or_equal) -> u64`, `a < b`, or `a <= b`, of two strings, 0 or 1.
    pub string_less: usize,
    /// `fn(engine, code, cache, receiver) -> u64`, `receiver.name` the engine's way.
    pub get_named: usize,
    /// `fn(engine, code, cache, object, value) -> u64`, `object.name = value`.
    pub set_named: usize,
    /// `fn(engine, receiver) -> u64`, a primitive `this` made an object.
    pub coerce_this: usize,
    /// `fn(engine, code, at, object, key) -> u64`, `object[key]` the engine's way.
    pub get_element: usize,
    /// `fn(engine, object, count) -> u64`, room for `count` slots in the object.
    pub grow_slots: usize,
    /// `fn(engine, granules, window) -> u64`, room for records of `granules` in `window`, `THREW`
    /// where the heap is full.
    pub refill_window: usize,
    /// Room for an array literal, its record and its run, `fn(engine, granules, object) -> u64`.
    pub refill_array: usize,
    /// Room for a scope of `granules`, `fn(engine, granules) -> u64`.
    pub refill_scopes: usize,
    /// A collection iterator moved onto its table's successor, `fn(engine, iterator) -> u64`.
    pub settle_iterator: usize,
    /// A table for a collection without one, `fn(engine, collection) -> u64`.
    pub fresh_table: usize,
    /// `fn(engine, which, string, needle) -> u64`, a string method's search.
    pub string_search: usize,
    /// `fn(engine, which, string, needle, position) -> u64`, the same from a position.
    pub string_search_from: usize,
    /// `fn(engine, substring, string, start, end) -> u64`, a string method's piece.
    pub string_slice: usize,
    /// `fn(engine, string, separator) -> u64`, [`RuntimeCall::StringSplit`].
    pub string_split: usize,
    /// `fn(engine, string, separator) -> u64`, [`RuntimeCall::StringSplitBy`].
    pub string_split_by: usize,
    /// `fn(engine, upper, string) -> u64`, a string in the other case.
    pub change_case: usize,
    /// `fn(engine, array, value) -> u64`, [`RuntimeCall::ArrayIndexOf`].
    pub array_index_of: usize,
    /// `fn(engine, array, value) -> u64`, [`RuntimeCall::ArrayIncludes`].
    pub array_includes: usize,
    /// `fn(engine, array, separator) -> u64`, [`RuntimeCall::ArrayJoin`].
    pub array_join: usize,
    /// `fn(engine, array, index) -> u64`, [`RuntimeCall::ArrayAt`].
    pub array_at: usize,
    /// `fn(engine, bigint, value) -> u64`, [`RuntimeCall::ToNumber`].
    pub to_number: usize,
    /// `fn(engine, ten, value) -> u64`, [`RuntimeCall::ParseInt`].
    pub parse_int: usize,
    /// `fn(engine, value) -> u64`, [`RuntimeCall::ObjectKeys`].
    pub object_keys: usize,
    /// `fn(engine, value) -> u64`, [`RuntimeCall::PrimitiveMethod`].
    pub primitive_method: usize,
    /// `fn(engine, value) -> u64`, [`RuntimeCall::StringWrapper`].
    pub string_wrapper: usize,
    /// `fn(engine, view) -> u64`, [`RuntimeCall::ViewByteOffset`].
    pub view_byte_offset: usize,
    /// `fn(engine, view) -> u64`, [`RuntimeCall::ViewBuffer`].
    pub view_buffer: usize,
    /// `fn(engine, iterator) -> u64`, [`RuntimeCall::IteratorOpened`].
    pub iterator_opened: usize,
    /// `fn(engine, string_left, string, primitive) -> u64`, [`RuntimeCall::ConcatPrimitive`].
    pub concat_primitive: usize,
    /// `BigInt` arithmetic by [`RuntimeCall::BigIntArithmetic`]'s `which`.
    ///
    /// `fn(engine, code, at, left, right) -> u64` for `+ - * % / & | ^ << >>`.
    pub bigint_arithmetic: [usize; BIGINT_OPERATORS],
    /// `fn(engine, code, at, object, key, receiver) -> u64`, [`Op::LoadKeyed`] with a receiver.
    pub get_element_with: usize,
    /// `fn(engine, code, at, object, key)`, a keyed read's census entry ([`counting_keyed`]).
    pub keyed_site: usize,
    /// `fn(engine, code, index) -> u64`, the registry entry of a scope description made.
    pub register_scope: usize,
    /// `fn(engine, code, cache, flags, scope) -> u64`, a name through the scope chain.
    pub get_name: usize,
    /// `fn(engine, base, key) -> u64`, `ToPropertyKey`.
    pub to_property_key: usize,
    /// `fn(engine, string) -> u64`, the string's units laid out.
    pub flatten: usize,
    /// `fn(engine, string) -> u64`, a fresh string's canonical twin found and noted on it, zero
    /// for none.
    pub string_twin: usize,
    /// The shim of [`RuntimeCall::NewObjectConst`].
    pub new_object_const: usize,
    /// The shim of [`RuntimeCall::MakeArray`].
    pub make_array: usize,
    /// The shim of [`RuntimeCall::NewArrayConst`].
    pub new_array_const: usize,
    /// The shared run of literal `index` of `code` made, `fn(engine, code, index) -> u64`.
    pub share_literal: usize,
    /// The shim of [`RuntimeCall::Append`].
    pub append: usize,
    /// The shim of [`RuntimeCall::DefineProp`].
    pub define_prop: usize,
    /// The shim of [`RuntimeCall::InitProp`].
    pub init_prop: usize,
    /// A field widened to hold a value, nonzero where that set the validity byte.
    ///
    /// `(engine, owner, value, body) -> u64`.
    pub fit_field: usize,
    /// The shim of [`RuntimeCall::DefineComputed`].
    pub define_computed: usize,
    /// The shim of [`RuntimeCall::DefineAccessor`].
    pub define_accessor: usize,
    /// The shim of [`RuntimeCall::DefineComputedAccessor`].
    pub define_computed_accessor: usize,
    /// `(engine, kind, key, function)`, [`RuntimeCall::NameFromKey`].
    pub name_from_key: usize,
    /// `fn(engine, code, index, parent) -> u64`, [`RuntimeCall::PushScope`].
    pub push_scope: usize,
    /// The shim of [`RuntimeCall::CopyScope`].
    pub copy_scope: usize,
    /// The shim of [`RuntimeCall::Closure`].
    pub closure: usize,
    /// The shim of [`RuntimeCall::MakeClass`].
    pub make_class: usize,
    /// The shim of [`RuntimeCall::ClassPrototype`].
    pub class_prototype: usize,
    /// The shim of [`RuntimeCall::DefineMethod`].
    pub define_method: usize,
    /// The shim of [`RuntimeCall::DefineField`].
    pub define_field: usize,
    /// The shim of [`RuntimeCall::SetInitializer`].
    pub set_initializer: usize,
    /// The shim of [`RuntimeCall::DeferStatic`].
    pub defer_static: usize,
    /// The shim of [`RuntimeCall::RunStatics`].
    pub run_statics: usize,
    /// The shim of [`RuntimeCall::NewPrivateName`].
    pub new_private_name: usize,
    /// The shim of [`RuntimeCall::FieldKey`].
    pub field_key: usize,
    /// `(engine, code, index, function)`.
    pub set_function_name: usize,
    /// `fn(engine, code, at, object, key, value) -> u64`, `object[key] = value`.
    pub set_element: usize,
    /// Where the engine's function records begin, pinned.
    pub functions: usize,
    /// Where the engine's scope arena begins.
    pub scopes: usize,
    /// The engine's creation table (`layout::CREATION_*`), made before the first compile.
    pub creations: usize,
    /// The engine's `instanceof` table (`layout::INSTANCE_*`), likewise.
    pub instances: usize,
    /// `fn(engine, sent) -> u64`, what a resume asked for ([`RuntimeCall::ResumeCheck`]).
    pub resume_check: usize,
    /// A resume the dispatcher has no entry for, interpreted, `fn(engine, generator) -> u64`.
    pub resume_interpreted: usize,
    /// A generator whose resume threw, finished, answering `THREW` ([`Op::GeneratorResume`]).
    pub generator_threw: usize,
    /// A `yield*` inner result read as a `for…of` step reads it, `fn(engine, result) -> u64`.
    pub iterator_result: usize,
    /// The shim of [`RuntimeCall::DelegateCall`].
    pub delegate_call: usize,
    /// The shim of [`RuntimeCall::DelegateResult`].
    pub delegate_result: usize,
    /// The shim of [`RuntimeCall::DelegateResume`].
    pub delegate_resume: usize,
    /// The shim of [`RuntimeCall::ThrowType`].
    pub throw_type: usize,
    /// The shim of [`RuntimeCall::RestArgs`].
    pub rest_args: usize,
    /// The shim of [`RuntimeCall::CallSpread`].
    pub call_spread: usize,
    /// `fn(engine, f, list) -> u64`, [`RuntimeCall::NewSpread`].
    pub new_spread: usize,
    /// `fn(engine, parent, list, new_target) -> u64`, [`RuntimeCall::SuperConstructSpread`].
    pub super_construct_spread: usize,
    /// `fn(engine, iterator, next, done) -> u64`, [`RuntimeCall::IteratorRest`].
    pub iterator_rest: usize,
    /// The seed collections hash keys with (`Engine::table_hash`), for in-place lookups.
    pub table_seed: u64,
    /// `fn(engine, packed, f, this, words, argc, a, b) -> u64`, `f` called with `this`, leading `a`
    /// and `b`, and the forwarded words.
    ///
    /// [`RuntimeCall::ApplyArguments`] run by the engine where the words do not fit the outgoing
    /// area.
    pub apply_arguments: usize,
    /// `fn(engine, kind, f, this, list) -> u64`, [`RuntimeCall::ApplyArray`] run by the engine.
    ///
    /// The `kind` is an `ApplyKind` as a number.
    pub apply_array: usize,
    /// The shim of [`RuntimeCall::MakeRegExp`].
    pub make_regexp: usize,
    /// The shim of [`RuntimeCall::StringMatch`].
    pub string_match: usize,
    /// `fn(engine, receiver, pattern, replacement) -> u64`, [`RuntimeCall::StringReplace`].
    pub string_replace: usize,
    /// The shim of [`RuntimeCall::PromiseThen`].
    pub promise_then: usize,
    /// The shim of [`RuntimeCall::PromiseCatch`].
    pub promise_catch: usize,
    /// The shim of [`RuntimeCall::PromiseResolve`].
    pub promise_resolve: usize,
    /// `fn(engine, value) -> u64`, [`RuntimeCall::AsyncReturn`].
    pub async_return: usize,
    /// `fn(engine, promise, on_ok, on_err, derived) -> u64`, [`RuntimeCall::PerformThen`].
    pub perform_then: usize,
    /// `fn(engine, which, date) -> u64`, [`RuntimeCall::DateField`].
    pub date_field: usize,
    /// `fn(engine, object, source) -> u64`, [`RuntimeCall::ObjectSpread`].
    pub object_spread: usize,
    /// `fn(engine, source, taken) -> u64`, [`RuntimeCall::ObjectRest`].
    pub object_rest: usize,
    /// `fn(engine, count, target, this, a, b) -> u64`, [`RuntimeCall::Bind`].
    pub bind: usize,
    /// `fn(engine, prototype) -> u64`, [`RuntimeCall::ObjectCreate`].
    pub object_create: usize,
    /// `fn(engine, receiver) -> u64`, [`RuntimeCall::ObjectTag`].
    pub object_tag: usize,
    /// `fn(engine, target, handler) -> u64`, [`RuntimeCall::NewProxy`].
    pub new_proxy: usize,
    /// `fn(engine, kind, items) -> u64`, [`RuntimeCall::NewCollectionFrom`].
    pub new_collection_from: usize,
    /// `fn(engine, object, prototype) -> u64`, [`RuntimeCall::SetProto`].
    pub set_proto: usize,
    /// `fn(engine, object, name) -> u64`, [`RuntimeCall::HasPrivate`].
    pub has_private: usize,
    /// The shim of [`RuntimeCall::Arguments`].
    pub arguments: usize,
    /// [`RuntimeCall::ArgumentsOf`].
    ///
    /// `fn(engine, code | count << 32, function, a, b, c, d, e) -> u64`.
    pub arguments_of: usize,
    /// The shim of [`RuntimeCall::NewGenerator`].
    pub new_generator: usize,
    /// The engine's table of constants, zero for none.
    ///
    /// The caller keeps it alive until the compile is over.
    pub constants: usize,
}

/// Where one value of a deopt frame is when its exit is taken.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Location {
    /// A general register, as the machine numbers it.
    Reg(u8, Kind),
    /// A float register.
    FReg(u8, Kind),
    /// A word at this offset from the body's stack pointer.
    Word(i32, Kind),
    /// The value itself, tagged.
    Constant(u64),
    /// An object the code never made, built first from [`Exit::objects`] at this index.
    Virtual(u32),
}

/// An object an exit builds, its layout and written slots ([`Made`]).
///
/// [`Made`]: crate::opt::graph::Made
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Virtual {
    /// The object's layout.
    pub shape: u32,
    /// Each slot written so far, and where its value is.
    pub fields: Vec<(u32, Location)>,
    /// What the fields are of.
    pub building: crate::opt::graph::Building,
}

/// How the value in a [`Location`] is held, which is how the deoptimizer boxes it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// Boxed, as the engine holds it.
    Tagged,
    /// A thirty-two-bit integer.
    Int32,
    /// A double.
    Float64,
    /// A boolean, as a zero or a one.
    Bool,
    /// A double that may be a hole read as its NaN ([`Hole::Nan`]), owed `undefined`.
    HoleyFloat64,
}

/// One way out of a body, where the interpreter resumes, why, and its frame.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Exit {
    /// The instruction to resume at.
    pub at: u32,
    /// The op that failed, for the per-site policy.
    pub reason: Reason,
    /// Every frame word, a slot of the interpreter's frame, or one of
    /// [`abi::special`].
    pub words: super::super::Frame,
    /// The objects the words name that the code never made ([`Location::Virtual`]).
    pub objects: Vec<Virtual>,
    /// The node whose check this is, for tracing.
    pub node: u32,
    /// The body and site whose bet the check is, which learns from the loss.
    pub bet: (u32, crate::opt::graph::Site),
    /// Whether the check is one a pass lifted out of a loop ([`Graph::lifted`]).
    ///
    /// [`Graph::lifted`]: crate::opt::graph::Graph::lifted
    pub lifted: bool,
    /// Whether it is a kind check narrowed to what its site met.
    pub narrowed: bool,
    /// Whether its site bet before the interpreter had met anything there ([`Graph::guessed`]).
    ///
    /// A guess that fails says nothing of the site.
    ///
    /// [`Graph::guessed`]: crate::opt::graph::Graph::guessed
    pub guessed: bool,
    /// What only a diagnostic reads ([`ExitNotes`]), kept only under one.
    pub notes: Option<Box<ExitNotes>>,
}

/// What an exit carries for `ROCKJUMPER_JIT_TRACE` and `ROCKJUMPER_JIT_CHECK_SHADOW`.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct ExitNotes {
    /// The check's op, named, which the trace prints with the deopt.
    pub op: Box<str>,
    /// For each word, its node and shadow word, empty unless shadows are on.
    pub shadows: Vec<Option<(u32, i32)>>,
    /// The layouts a layout check bet on, for the trace.
    pub layouts: Box<[u32]>,
}

/// What an exit's check was betting on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reason {
    /// A value bet to be an int32 was not one.
    Int32,
    /// A value bet to be a number was not one.
    Number,
    /// An object bet to have a layout had another.
    Shape,
    /// A value bet to be a string was not one ([`Op::CheckString`]).
    String,
    /// An element bet not to be the hole was one.
    Hole,
    /// An index bet to be inside a run was not.
    Bounds,
    /// A condition bet to hold did not.
    Condition,
    /// Any other bet.
    Other,
    /// Not a bet, a call inside a `try` threw and the interpreter unwinds.
    Thrown,
    /// Not a bet, a back edge's poll found a host's request ([`Op::Poll`]).
    Interrupt,
    /// A running Fast loop moves its frame into a ready Peak OSR entry.
    Tier,
    /// A site no feedback was there for when the body was compiled ([`Op::SoftDeopt`]).
    Cold,
    /// An elements kind wider than the site had met ([`Op::CheckElementsKind`]).
    Kind,
    /// The body was entered as another function than it was built for.
    Closure,
    /// A slot the body held as a constant was written ([`Op::CheckValid`]).
    Dependency,
}

/// A body compiled, its code and everything the engine needs to leave it.
#[derive(Debug, Default)]
#[non_exhaustive]
pub struct Compiled {
    /// Inlining contexts in the source graph, including ones folded away.
    pub inlined_sites: u32,
    /// The per-job compilation policy that produced this code.
    pub tier: crate::CompilationTier,
    /// The realm it was made in ([`Graph::realm`]), whose death it shares.
    ///
    /// [`Graph::realm`]: crate::opt::graph::Graph::realm
    pub realm: Option<u32>,
    /// The machine code.
    pub bytes: Vec<u8>,
    /// Every way out of the body, by its number.
    pub exits: Vec<Exit>,
    /// How far below the frame pointer the stack pointer is while the body runs.
    pub frame_bytes: u32,
    /// The callee-saved registers the body saved, and where, from the frame pointer.
    pub saved: Vec<(u8, i32)>,
    /// The callee-saved float registers the body saved, and where, from the frame pointer.
    pub fsaved: Vec<(u8, i32)>,
    /// Where a plain sloppy body keeps its callee, for a legacy `f.caller`.
    ///
    /// `None` for strict, generator, async and WebAssembly bodies
    /// ([`Graph::keep_callee`]).
    ///
    /// [`Graph::keep_callee`]: crate::opt::graph::Graph::keep_callee
    pub own_callee: Option<i32>,
    /// The entries at loop headers, each header's instruction and prologue offset.
    pub entries: Vec<(u32, u32)>,
    /// Where a suspendable body's dispatcher begins ([`World::resumes`]).
    ///
    /// [`World::resumes`]: crate::abi::World::resumes
    pub resume: Option<u32>,
    /// `ROCKJUMPER_JIT_OPS=1`, what each block's execution costs, op by op. See [`OpCounts`].
    pub op_counts: Option<OpCounts>,
    /// `ROCKJUMPER_PROF_OPS`, each op's code range and name, so a sample names its op.
    pub op_ranges: Vec<(u32, u32, String)>,
    /// Where the body's facts are checked ([`Op::CheckValid`]), with the jump bytes to patch in.
    pub valid_sites: Vec<(u32, u64, u8)>,
    /// Where the body calls out, each return offset and its frames in [`Compiled::frames`].
    ///
    /// In offset order. A count of [`Compiled::ENTERING`] marks a way in's stack check.
    pub call_sites: Vec<(u32, u32, u32)>,
    /// The frames the call sites are made in, outermost first ([`Origin`]).
    ///
    /// [`Origin`]: crate::opt::graph::Origin
    pub frames: Vec<(u32, u32, u64, u64)>,
    /// Its fast host calls ([`Op::CallFast`]), return offsets and host objects, for a CPU profile.
    pub fast_sites: Vec<(u32, u32)>,
    /// What the code at each address was built from ([`backend::positions`]).
    ///
    /// [`backend::positions`]: crate::backend::positions
    pub positions: Vec<u8>,
    /// The inlined callee chains [`Compiled::positions`] entries name.
    pub inlines: Vec<(u32, u32, u32)>,
    /// The code of each way in before its frame record is written, as offset ranges.
    ///
    /// A sample there finds its caller by the link register or the return address on the stack.
    pub framing: Vec<(u32, u32)>,
    /// A WebAssembly body's trap sites, code offset and module offset.
    pub wasm_sites: Vec<(u32, u32)>,
    /// The inlined callees ([`WasmBody::inlined`]).
    ///
    /// [`WasmBody::inlined`]: crate::opt::graph::WasmBody::inlined
    pub wasm_inlined: Vec<crate::opt::graph::WasmInline>,
    /// A WebAssembly body's way in from an array of parameter words.
    pub wasm_way_in: u32,
    /// Its direct calls, each call's offset, callee and the code it was built against.
    pub wasm_direct: Vec<(u32, u32, u64)>,
    /// Its unchecked memory accesses and their fault exits, for the engine's trap handler.
    pub wasm_unchecked: Vec<(u32, u32, u32)>,
}

impl Compiled {
    /// The count a [`Compiled::call_sites`] entry has for the stack check of a way in.
    pub const ENTERING: u32 = u32::MAX;
}

/// Emitted instruction expansion weighted by runs, under `ROCKJUMPER_JIT_OPS=1`.
///
/// It measures hot code size, not executed instructions or time.
#[derive(Debug)]
#[non_exhaustive]
pub struct OpCounts {
    /// How often each block and each cold half ran.
    pub runs: Box<[u64]>,
    /// `(block, op, instructions, node)` per lowered op, `u32::MAX` where no one node.
    pub sizes: Vec<(u32, String, u32, u32)>,
    /// For each row of `sizes`, its byte range.
    pub spans: Vec<(u32, u32)>,
    /// For each row of `sizes`, its instructions by [`Class`](crate::native::arm64::Class).
    pub classes: Vec<[u16; 12]>,
}

/// Whether `ROCKJUMPER_JIT_OPS` asked for [`OpCounts`].
#[must_use]
pub fn counting_ops() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env("ROCKJUMPER_JIT_OPS").is_some())
}

/// `ROCKJUMPER_JIT_REPORT_KEYED`, a census of the names each keyed read meets.
///
/// Each keyed read calls first, so this counts and does not time.
pub fn counting_keyed() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| crate::env("ROCKJUMPER_JIT_REPORT_KEYED").is_some())
}

/// Whether `ROCKJUMPER_JIT_TRACE` or `ROCKJUMPER_JIT_TRACE_DEOPT` is set.
pub(super) fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        crate::env("ROCKJUMPER_JIT_TRACE").is_some()
            || crate::env("ROCKJUMPER_JIT_TRACE_DEOPT").is_some()
    })
}

/// An op's name without its fields, keeping a runtime call's kind and a trap's status.
pub(super) fn op_name(op: &Op) -> String {
    let short = |full: &str| full[..full.find([' ', '{', '(']).unwrap_or(full.len())].to_string();
    match op {
        Op::Runtime(call) => format!("Runtime({})", short(&format!("{call:?}"))),
        Op::TrapIf { status } => format!("TrapIf({status})"),
        _ => short(&format!("{op:?}")),
    }
}

/// A double as the engine holds it, an int32 as the integer, `NaN` canonical.
pub(super) fn tagged_double(value: f64) -> u64 {
    let int = value as i32;
    if f64::from(int) == value && !(value == 0.0 && value.is_sign_negative()) {
        TAG_INT | u64::from(int as u32)
    } else if value.is_nan() {
        CANONICAL_NAN
    } else {
        value.to_bits()
    }
}

/// What a collection's table is asked in place ([`Lowering::table_in_place`]).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Asked {
    Get,
    Has,
    SetHas,
    Put(NodeId),
}

/// Which cage a written cell is in, for the write barrier.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Searched {
    Exec,
    Test,
    /// `s.match(re)`, which is `exec` for an expression that is not global.
    Match,
    /// `s.replace(re, x)`, `x` the node, answered by the code where `x` is a string and nothing is
    /// found, and from the match it found where something is.
    Replace(NodeId),
}

#[derive(Clone, Copy)]
pub(super) enum Cage {
    Objects,
    Scopes,
}

/// A constant as a raw double run holds it.
pub(super) fn double_word(bits: u64) -> u64 {
    if bits & contract::TAG_MASK == TAG_INT {
        f64::from(bits as u32 as i32).to_bits()
    } else if bits == EMPTY_BITS {
        contract::HOLE_NAN
    } else {
        bits
    }
}

/// What a call out of the middle of a node asks the engine for.
#[derive(Clone, Copy)]
pub(super) enum Outline {
    /// Room for this many slots in the object in `T5`.
    Grow(u32),
    /// The same for an addition past the record, its run made in line first.
    Spill {
        count: u32,
        room: u32,
        spilled: i32,
    },
    /// The same, as many as the register says ([`Lowering::known_store`]).
    GrowTo(Reg),
    /// A new hole with room for a record of this many granules, in this window.
    Refill(u32, u32),
    /// Room for an array's record and run, as a literal takes.
    RefillArray(u32, u32),
    /// The same, the run's granules in `T3`, what `new Array(length)` takes.
    RefillArrayT3(u32),
    /// Room for a record of the granules in `T0`.
    RefillT0,
    /// Room for a scope of this many granules.
    RefillScopes(u32),
    /// The registry entry of description `index` of body `code`.
    RegisterScope(u32, u32),
    /// The units of the string in this register, laid out.
    Flatten(Reg),
    /// The collection's iterator in `T5` moved onto its table's latest ([`Op::TableNext`]).
    SettleIterator,
    /// The collection in `T5` given a table ([`Op::WalkTable`]).
    FreshTable,
    /// Room for this many more elements in the dense run of the array in `T5`.
    GrowRun(u32),
    /// The run of the array in `T5` made what [`Convert`] says.
    ConvertRun(Convert),
    /// The shared run of literal `index` of body `code` made, for [`Op::NewSharedArray`].
    ShareLiteral(u32, u32),
    /// The engine's answer to a rung doorbell ([`Op::Poll`]).
    Poll,
    TierPoll(u32, Option<(u32, u32)>, bool),
    /// The field of this owner widened for the value in the register ([`Op::FitField`]).
    FitField(u32, u32, Reg),
    /// The canonical twin of the fresh string named in `T2`, the node again where there is one,
    /// to the label where there is none ([`Cold::Forward`]).
    Twin(Label),
}

/// What a run is made out of line ([`Outline::ConvertRun`]).
#[derive(Clone, Copy)]
pub(super) enum Convert {
    /// A raw double run, from a smi run or numbers held as values.
    Double,
    /// One of values, a double run's words boxed again.
    Values,
    /// One that admits the number in the register, as the engine widens. Not `T1`.
    Of(Reg),
}

/// Where `ints` and `floats` callee-saved registers go, in words down from the frame pointer, each
/// list in its own order. The prologue stores each list two at a time, so the pairs of both come
/// before the single ones and start on a multiple of sixteen bytes. A pair across a page boundary
/// is several times slower, and where the boundaries fall is the stack's luck.
fn save_offsets(ints: usize, floats: usize) -> (Vec<i32>, Vec<i32>) {
    let mut at = 0;
    let mut word = || {
        at -= 8;
        at
    };
    let mut ints_at = vec![0; ints];
    let mut floats_at = vec![0; floats];
    for one in &mut ints_at[..ints / 2 * 2] {
        *one = word();
    }
    for one in &mut floats_at[..floats / 2 * 2] {
        *one = word();
    }
    if let Some(last) = ints_at.get_mut(ints / 2 * 2) {
        *last = word();
    }
    if let Some(last) = floats_at.get_mut(floats / 2 * 2) {
        *last = word();
    }
    (ints_at, floats_at)
}

/// Compiles an optimized graph.
///
/// # Errors
/// An op this lowering has no answer for, named.
#[cfg(test)]
pub(crate) fn lower<M: Convention>(graph: &Graph, runtime: &Runtime) -> Result<Compiled, String> {
    lower_checking::<M>(graph, runtime, crate::opt::knobs::knobs().check_alloc)
}

pub(crate) fn lower_with_owners<M: Convention>(
    graph: &Graph,
    runtime: &Runtime,
    owners: Vec<Option<NodeId>>,
) -> Result<Compiled, String> {
    lower_resolved::<M>(
        graph,
        runtime,
        crate::opt::knobs::knobs().check_alloc,
        owners,
    )
}

#[cfg(test)]
pub(super) fn lower_checking<M: Convention>(
    graph: &Graph,
    runtime: &Runtime,
    check_alloc: bool,
) -> Result<Compiled, String> {
    lower_resolved::<M>(
        graph,
        runtime,
        check_alloc,
        crate::opt::ownership::of(graph),
    )
}

/// What a body whose branches do not reach is refused with.
pub(super) const REFUSED: &str = "the assembler refused the body";

/// The graphs made with long test-bit branches from the start ([`lower_resolved`]).
pub(super) const FAR_NODES: usize = 1200;

/// The body, made again with long branches where a test-bit branch did not reach.
///
/// [`Machine::far_bit_branches`]: crate::native::machine::Machine::far_bit_branches
pub(super) fn lower_resolved<M: Convention>(
    graph: &Graph,
    runtime: &Runtime,
    check_alloc: bool,
    owners: Vec<Option<NodeId>>,
) -> Result<Compiled, String> {
    let record_ops = crate::atlas::ops_wanted();
    // A body this large likely outgrows a test-bit branch's 32 KB reach, so it uses long branches
    // at once.
    if graph.nodes.len() > FAR_NODES {
        return lower_recording::<M>(graph, runtime, check_alloc, owners, record_ops, true);
    }
    match lower_recording::<M>(
        graph,
        runtime,
        check_alloc,
        owners.clone(),
        record_ops,
        false,
    ) {
        Err(refused) if refused == REFUSED => {
            lower_recording::<M>(graph, runtime, check_alloc, owners, record_ops, true)
        }
        held => held,
    }
}

pub(super) fn lower_recording<M: Convention>(
    graph: &Graph,
    runtime: &Runtime,
    check_alloc: bool,
    owners: Vec<Option<NodeId>>,
    record_ops: bool,
    far: bool,
) -> Result<Compiled, String> {
    // The outgoing area, the widest call's receiver and arguments, and at least the words a runtime
    // call might want.
    let outgoing = graph
        .nodes
        .iter()
        .filter_map(|node| match node.op {
            Op::Invoke { argc }
            | Op::CallJs { argc, .. }
            | Op::CallNative { argc, .. }
            | Op::CallSpec { argc, .. }
            | Op::Construct { argc }
            | Op::ConstructCall { argc }
            | Op::ConstructFor { argc }
            | Op::SuperConstruct { argc } => Some(argc + 1),
            // The generator's `this`, and no arguments, or the built-in's receiver and argument.
            Op::GeneratorResume { .. } | Op::AsyncGeneratorNext { .. } => Some(1),
            Op::GeneratorNext { .. } => Some(2),
            // A megamorphic read that finds a getter calls it with the receiver and nothing else. A
            // write that finds a setter, with the receiver and the value.
            Op::LoadMegamorphic { .. } | Op::LoadKeyed { .. } => Some(1),
            Op::StoreMegamorphic { .. } | Op::StoreKeyed { .. } => Some(2),
            // A WebAssembly call's arguments as words for the engine's `call`, and its result back.
            Op::WasmCall { words, .. } => Some(words.max(1)),
            // And through a table, the element's index after them, and for a callee of another
            // instance its context and this body's.
            Op::WasmCallIndirect { words, .. } => Some(words + 3),
            Op::WasmCallRef { words, .. } => Some(words.max(1)),
            // An instruction the engine runs, its references, or room for the one it answers, then
            // its numbers.
            Op::WasmGc { refs, .. } => {
                Some(u32::from(refs.max(1)) + node.inputs.len() as u32 - u32::from(refs) + 1)
            }
            // What an exception carries, written for its clause.
            Op::WasmCatch { words, .. } => Some(words),
            // An export entered directly, its integers past the argument registers.
            Op::CallWasm { .. } => Some(node.inputs.len() as u32),
            // A forwarded `apply`, the receiver and as many of the caller's words as it passes.
            Op::Runtime(
                RuntimeCall::ApplyArguments { .. }
                | RuntimeCall::ApplyArray { .. }
                | RuntimeCall::CallSpreadArray { .. },
            ) => Some(crate::opt::graph::APPLY_FORWARDED + 1),
            // A template's parts, where the engine reads them.
            Op::Runtime(RuntimeCall::Concat { .. }) => Some(node.inputs.len() as u32),
            _ => None,
        })
        .max()
        .unwrap_or(0);
    let outgoing_bytes = (outgoing * 8).next_multiple_of(16) as i32;
    // A WebAssembly body keeps its context in a register of its own and its float arguments and
    // results in theirs. The JavaScript roles are given out instead ([`Convention::WASM_KEPT`]).
    let wasm = graph.tier == crate::CompilationTier::Wasm;
    let registers = Registers {
        kept: if wasm { M::WASM_KEPT } else { M::KEPT },
        scratch: if wasm { M::WASM_SCRATCH } else { M::SCRATCH },
        fkept: M::FKEPT,
        fscratch: if wasm { M::WASM_FSCRATCH } else { M::FSCRATCH },
        words_from: outgoing_bytes,
        // The registers parameters and arguments arrive in, which the allocator leaves alone.
        taken: alloc::Taken {
            by_calls: M::CALL_TAKES,
            at_entry: if wasm {
                M::WASM_INT_ARGS
            } else {
                &[M::CALLEE, M::ARGC, M::NEW_TARGET]
            },
            fby_calls: if wasm { M::WASM_FLOAT_ARGS } else { &[] },
            fat_entry: if wasm { M::WASM_FLOAT_ARGS } else { &[] },
            by_op: Some(M::takes),
            through: Some(if wasm { M::wasm_through } else { M::js_through }),
        },
    };
    let order = layout::order(graph);
    let readers = select::readers(graph);
    let numbering = Numbering::of(graph, &order, &readers);
    let live = liveness::with_owners(graph, owners);
    let mut clock = std::time::Instant::now();
    let allocated: Result<_, String> = (|| {
        let allocation = alloc::allocate(graph, &numbering, &live, &registers);
        if check_alloc {
            alloc::verify(graph, &numbering, &live, &allocation, &registers)?;
        }
        Ok(allocation)
    })();
    crate::opt::lap(&mut clock, "new: allocate");
    let allocation = allocated?;
    // A WebAssembly body saves no context register, it arrives there and stays. A JavaScript body
    // that calls one directly writes it (`Lowering::call_wasm`) and gives it back.
    let calls_wasm = !wasm
        && graph
            .blocks
            .iter()
            .flat_map(|block| &block.nodes)
            .any(|&node| matches!(graph.node(node).op, Op::CallWasm { .. }));
    let context = (calls_wasm && !allocation.kept.contains(&M::WASM_CTX)).then_some(M::WASM_CTX);
    let temporaries = if wasm { M::WASM_SAVES } else { &[] };
    // A temporary the allocator gave out as well ([`Convention::WASM_KEPT`]) is saved once.
    let ints: Vec<u8> = context
        .iter()
        .chain(temporaries)
        .chain(
            allocation
                .kept
                .iter()
                .filter(|reg| !temporaries.contains(reg)),
        )
        .map(|reg| reg.0)
        .collect();
    let (ints_at, floats_at) = save_offsets(ints.len(), allocation.fkept.len());
    let saved: Vec<(u8, i32)> = ints.into_iter().zip(ints_at).collect();
    let fsaved: Vec<(u8, i32)> = allocation
        .fkept
        .iter()
        .map(|reg| reg.0)
        .zip(floats_at)
        .collect();
    let mut at = -8 * (saved.len() + fsaved.len()) as i32;
    // One more word below the saves for a plain sloppy body's callee (`Compiled::own_callee`),
    // rooted by the stack scan like any frame word.
    let own_callee = (!wasm && graph.keep_callee).then(|| {
        at -= 8;
        at
    });
    let saves_bytes =
        8 * (saved.len() + fsaved.len()) as i32 + if own_callee.is_some() { 8 } else { 0 };
    // `ROCKJUMPER_JIT_CHECK_SHADOW`, a word per node past the allocator's, each value's as it was
    // written.
    let shadow_from = crate::opt::knobs::knobs()
        .shadow
        .then_some(outgoing_bytes + allocation.words_bytes);
    let shadow_bytes = if shadow_from.is_some() {
        8 * graph.nodes.len() as i32
    } else {
        0
    };
    // `ROCKJUMPER_JIT_CHECK_SCRATCH`, a word past those for each register the watch copies
    // ([`Lowering::watched`]), in the frame, where a call out of the operation leaves them.
    let watch_from = crate::opt::knobs::knobs()
        .check_scratch
        .then_some(outgoing_bytes + allocation.words_bytes + shadow_bytes);
    let watch_bytes = if watch_from.is_some() {
        8 * M::JS_WRITTEN.len().max(M::WASM_WRITTEN.len()) as i32
    } else {
        0
    };
    // The frame words and the outgoing area are measured from the stack pointer, below the saves.
    let frame_bytes =
        (saves_bytes + allocation.words_bytes + shadow_bytes + watch_bytes + outgoing_bytes + 15)
            & !15;
    let mut lowering = Lowering {
        asm: {
            let mut asm = M::new();
            if far {
                asm.far_bit_branches();
            }
            // A JavaScript body runs with its engine's world in its register. A WebAssembly body
            // keeps its instance's context there.
            if graph.tier != crate::CompilationTier::Wasm && runtime.constants != 0 {
                // SAFETY: the caller keeps the table alive for the compile (`Runtime::constants`),
                // and the body runs with the world it is behind.
                unsafe {
                    asm.use_constants(runtime.constants as *const abi::Constants, M::JS_WORLD);
                };
            }
            asm
        },
        graph,
        runtime,
        alloc: allocation,
        numbering,
        live,
        canonical_nans: std::cell::OnceCell::new(),
        at: 0,
        failure: std::cell::RefCell::new(None),
        calls: 0,
        node_calls: 0,
        check_alloc,
        shadow_from,
        mismatches: Vec::new(),
        labels: BTreeMap::new(),
        exits: Vec::new(),
        valid_sites: Vec::new(),
        exit_labels: Vec::new(),
        virtuals: graph
            .materialize
            .values()
            .flatten()
            .map(|one| one.object)
            .collect(),
        throw_exit: None,
        current: None,
        around: (BlockId(0), None),
        jumped: false,
        outlines: Vec::new(),
        scratch_changed: None,
        watch_from,
        whole: if M::WIDENS_BY_MOVE {
            wasm::whole_words(graph)
        } else {
            Vec::new()
        },
        writes: Vec::new(),
        nans: Vec::new(),
        fresh: Vec::new(),
        written_again: Vec::new(),
        stored_whole: Vec::new(),
        filling: None,
        fresh_at_end: vec![None; graph.blocks.len()],
        frame_bytes: frame_bytes as u32,
        own_callee,
        saved: saved.clone(),
        fsaved: fsaved.clone(),
        entries: Vec::new(),
        order,
        position: vec![u32::MAX; graph.blocks.len()],
        passed: vec![false; graph.blocks.len()],
        landings: Vec::new(),
        copied: 0,
        tables: Vec::new(),
        colds: Vec::new(),
        present: None,
        refill_held: Vec::new(),
        fits_stub: None,
        cold_counted: 0,
        // Not for a WebAssembly body, whose counters would be freed while its code still counts.
        op_counts: (counting_ops() && !wasm).then(|| OpCounts {
            runs: vec![0; graph.blocks.len() + 3 * graph.nodes.len()].into_boxed_slice(),
            sizes: Vec::new(),
            spans: Vec::new(),
            classes: Vec::new(),
        }),
        op_ranges: record_ops.then(Vec::new),
        call_sites: Vec::new(),
        site_frames: Vec::new(),
        fast_sites: Vec::new(),
        positions: (!wasm).then(super::super::positions::Writer::default),
        framing: Vec::new(),
        wasm_traps: Vec::new(),
        wasm_sites: Vec::new(),
        wasm_direct: Vec::new(),
        wasm_entry: None,
        wasm_way_in: 0,
        wasm_accesses: Vec::new(),
        wasm_unchecked: Vec::new(),
        wasm_propagate: None,
        wasm_literals: Vec::new(),
    };
    let resume = lowering.body()?;
    if let Some(failure) = lowering.failure.take() {
        return Err(failure);
    }
    let entries = lowering.entries.clone();
    let mut op_counts = lowering.op_counts.take();
    let op_ranges = lowering.op_ranges.take().unwrap_or_default();
    let valid_sites = lowering
        .valid_sites
        .iter()
        .map(|&(at, exit)| {
            let to = lowering
                .asm
                .offset_of(exit)
                .ok_or("a validity check's exit was never laid out")?;
            // Refused where the exit is too far for the jump the engine patches in.
            let (bytes, len) = M::jump_bytes(at, to).ok_or(REFUSED)?;
            Ok((at, bytes, len))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let bytes = lowering.asm.finish().ok_or(REFUSED)?;
    if let Some(counts) = &mut op_counts {
        counts.classes = counts
            .spans
            .iter()
            .map(|&(from, to)| classes_of(&bytes, from, to))
            .collect();
    }
    Ok(Compiled {
        inlined_sites: graph.origins.len() as u32,
        tier: graph.tier,
        realm: graph.realm,
        bytes,
        exits: lowering.exits,
        frame_bytes: frame_bytes as u32,
        own_callee: lowering.own_callee,
        saved,
        fsaved,
        entries,
        resume,
        op_counts,
        op_ranges,
        valid_sites,
        call_sites: lowering.call_sites,
        frames: lowering.site_frames,
        fast_sites: lowering.fast_sites,
        positions: lowering
            .positions
            .map_or_else(Vec::new, super::super::positions::Writer::finish),
        framing: lowering.framing,
        inlines: graph
            .origins
            .iter()
            .map(|origin| (origin.body, origin.at, origin.parent))
            .collect(),
        wasm_sites: lowering.wasm_sites,
        wasm_inlined: graph
            .wasm
            .as_ref()
            .map_or_else(Vec::new, |held| held.inlined.clone()),
        wasm_way_in: lowering.wasm_way_in,
        wasm_direct: lowering.wasm_direct,
        wasm_unchecked: lowering.wasm_unchecked,
    })
}

/// The instructions of `bytes[from..to]` by arm64 [`Class`](crate::native::arm64::Class).
pub(super) fn classes_of(bytes: &[u8], from: u32, to: u32) -> [u16; 12] {
    let mut held = [0u16; 12];
    if cfg!(target_arch = "aarch64") {
        let words = bytes.get(from as usize..to as usize).unwrap_or_default();
        for &word in words.as_chunks::<4>().0 {
            let class = crate::native::arm64::class_of(u32::from_le_bytes(word));
            let at = crate::native::arm64::Class::ALL
                .iter()
                .position(|&one| one == class)
                .unwrap_or(11);
            held[at] = held[at].saturating_add(1);
        }
    }
    held
}

/// The rare half of an operation, laid out after the body.
pub(super) enum Cold {
    /// The truth of a value no singleton or object, back with `Hs` where true.
    Truthy { slow: Label, back: Label, held: Reg },
    /// A primitive receiver's kind for the shared table ([`Lowering::table_kind`]).
    TableKind {
        primitive: Label,
        known: Label,
        slow: Label,
    },
    /// Every shared-table answer but an own record slot ([`Lowering::known_answer`]).
    ///
    /// Entered at `other` with the layout in `T1`, entry `T3`, address `T4` and receiver `T5`.
    Answer {
        other: Label,
        into: Reg,
        slow: Label,
        done: Label,
        node: NodeId,
        receiver: Option<NodeId>,
    },
    /// The engine's read, which learns what the table did not know, the receiver in `T5`.
    Read {
        slow: Label,
        done: Label,
        into: Reg,
        node: NodeId,
        read: Read,
    },
    /// `===` on two values whose bits differ, back with `Ne` where equal.
    StrictEqual {
        differ: Label,
        back: Label,
        a: Reg,
        b: Reg,
        content: bool,
        same_value: bool,
    },
    /// A shared-table probe again by a forwarded name's canonical twin (`abi::FORWARD`), a fresh
    /// name's twin looked for first ([`Outline::Twin`]).
    Forward {
        retry: Label,
        probe: Label,
        slow: Label,
        twin: Label,
    },
    /// A number cut to thirty-two bits that is no integer ([`Op::TruncateToInt32`]).
    ///
    /// Leaves by `exit` for no number. `exact` also leaves for fractions, `oddballs` converts them.
    Truncate {
        double: Label,
        back: Label,
        bits: Reg,
        into: Reg,
        exit: Option<Label>,
        exact: Option<u8>,
        oddballs: bool,
    },
    /// What a constructed body answers, the returned object or else the receiver.
    ConstructAnswer {
        construct: Label,
        back: Label,
        answer: Reg,
        receiver: Reg,
        into: Reg,
    },
    /// A WebAssembly call whose callee has no code yet ([`Lowering::wasm_call_slow`]).
    WasmCall {
        slow: Label,
        join: Label,
        call: NodeId,
        index: u32,
        words: u32,
    },
    /// A WebAssembly table call the slot did not answer.
    WasmCallIndirect {
        slow: Label,
        cross: Label,
        join: Label,
        call: NodeId,
        table: u32,
        canonical: u32,
        words: u32,
    },
    /// Allocation windows with no room ([`Lowering::wasm_refill`]), refilled, then back to ask.
    WasmRefill {
        refill: Label,
        back: Label,
        room: NodeId,
        record: u32,
        run: u32,
    },
    /// An old cell's write barrier ([`Lowering::wasm_barrier_old`]), its written bit, then back.
    WasmBarrierOld { old: Label, done: Label },
    /// An element of a run of values read as a double ([`Op::LoadDoubleElement`]'s `tagged`).
    ///
    /// Out of the double run's way. The hole leaves by `hole`.
    TaggedElement {
        tagged: Label,
        back: Label,
        elements: Reg,
        index: NodeId,
        into: FReg,
        hole: Option<Label>,
    },
    /// A NaN loaded from a double run, asked whether it is the hole.
    HoleNan {
        nan: Label,
        back: Label,
        held: FReg,
        hole: Label,
    },
    /// A push's run with any of the flags it takes no run with, in `T0`'s capacity word
    /// ([`Op::ArrayPush`]), grown where it is no dense run or a literal's shared one, else, a
    /// double run, left by `out`.
    RunFlags {
        flagged: Label,
        grow: Label,
        out: Label,
    },
    /// The kind of the dense run of the array whose record is in `T4` widened for a pushed value
    /// that a run of values alone takes as it is ([`Op::ArrayPush`]), ahead of its store. The run
    /// and its header are read again into `T1` and `T0`.
    AdmitKind {
        widen: Label,
        back: Label,
        input: NodeId,
    },
    /// A double store's NaN, stored as the canonical one ([`Op::StoreDoubleElement`]).
    CanonicalNan {
        nan: Label,
        back: Label,
        node: NodeId,
    },
    /// A run of parameters the caller passed too few arguments for ([`Lowering::parameter`]).
    FewArguments {
        few: Label,
        back: Label,
        run: Vec<(NodeId, u32)>,
    },
}

/// Which read the engine makes for [`Cold::Read`].
pub(super) enum Read {
    Named {
        code: u32,
        cache: u32,
    },
    Keyed {
        code: u32,
        at: u32,
        key: NodeId,
        receiver: Option<NodeId>,
    },
}

/// What a condition comes to where read, flags or a word against zero.
#[derive(Clone, Copy)]
pub(super) enum Test {
    /// True under the condition.
    Flags(Cond),
    /// True where bit `bit` of the register is `set`.
    Bit { held: Reg, bit: u32, set: bool },
    /// True where the low word is nonzero, or zero where `zero`.
    Word {
        held: Reg,
        zero: bool,
        boolean: bool,
    },
}

impl Test {
    pub(super) fn invert(self) -> Self {
        match self {
            Self::Flags(cond) => Self::Flags(cond.invert()),
            Self::Bit { held, bit, set } => Self::Bit {
                held,
                bit,
                set: !set,
            },
            Self::Word {
                held,
                zero,
                boolean,
            } => Self::Word {
                held,
                zero: !zero,
                boolean,
            },
        }
    }
}

/// The literal being filled ([`Lowering::filling`]).
#[derive(Clone, Copy)]
pub(super) struct Filling {
    pub(super) array: NodeId,
    pub(super) length: u32,
    pub(super) capacity: u32,
    pub(super) kind: u8,
}

pub(super) struct Lowering<'g, M: Convention> {
    pub(super) asm: M,
    pub(super) graph: &'g Graph,
    pub(super) runtime: &'g Runtime,
    /// Where each value is at each instruction ([`alloc`]).
    pub(super) alloc: Allocation,
    pub(super) numbering: Numbering,
    pub(super) live: liveness::Liveness,
    /// Whether each double's NaN is canonical, worked out once for the graph.
    pub(super) canonical_nans: std::cell::OnceCell<Vec<bool>>,
    /// The instruction being lowered.
    pub(super) at: u32,
    /// A value asked for where the allocation keeps it nowhere, the body is refused.
    pub(super) failure: std::cell::RefCell<Option<String>>,
    /// Calls made so far, checked against the allocator (`ROCKJUMPER_JIT_CHECK_ALLOC`).
    pub(super) calls: u32,
    /// The calls made before the node being lowered began (`ROCKJUMPER_JIT_CHECK_ALLOC`).
    pub(super) node_calls: u32,
    /// The independent allocation and read checks, set explicitly for regression fixtures too.
    pub(super) check_alloc: bool,
    /// `ROCKJUMPER_JIT_CHECK_SHADOW`, where the shadow words begin, and the mismatch stubs.
    pub(super) shadow_from: Option<i32>,
    pub(super) mismatches: Vec<(Label, NodeId, u32)>,
    pub(super) labels: BTreeMap<BlockId, Label>,
    pub(super) exits: Vec<Exit>,
    pub(super) exit_labels: Vec<Label>,
    /// The validity checks' patch sites and exits ([`Compiled::valid_sites`]).
    pub(super) valid_sites: Vec<(u32, Label)>,
    /// Every object some hand-back builds and no code makes ([`Graph::materialize`]).
    pub(super) virtuals: BTreeSet<NodeId>,
    pub(super) throw_exit: Option<Label>,
    /// The node being lowered, whose throw may land in a handler ([`Graph::catching`]).
    pub(super) current: Option<NodeId>,
    /// The block being lowered and the one laid out after it ([`Lowering::jump_after`]).
    pub(super) around: (BlockId, Option<BlockId>),
    /// Whether the block's last node already jumped where the end goes.
    pub(super) jumped: bool,
    /// The calls out of the middle of a node, laid out at the end.
    pub(super) outlines: Vec<(Label, Label, Outline, Option<NodeId>, u32)>,
    /// Where a body goes that found a watched register changed ([`Lowering::watched`]).
    pub(super) scratch_changed: Option<Label>,
    /// Where in the frame the watch keeps its copies, under `ROCKJUMPER_JIT_CHECK_SCRATCH`.
    pub(super) watch_from: Option<i32>,
    /// By node, whether its word is zero above its low half ([`wasm::whole_words`]).
    pub(super) whole: Vec<bool>,
    /// The write barrier's cold halves ([`Lowering::barrier_of_value`]).
    pub(super) writes: Vec<(Label, Label, Cage, Reg, Option<Reg>)>,
    /// NaNs made canonical out of line ([`Lowering::box_double`]).
    pub(super) nans: Vec<(Label, Label, Reg)>,
    /// The objects made in this block since a collection could last happen.
    ///
    /// They are unmarked for certain, so a store into one needs no barrier.
    pub(super) fresh: Vec<NodeId>,
    /// The stores that a later barriered store into the same object follows.
    pub(super) written_again: Vec<NodeId>,
    /// The objects whose every slot the next stores write, made with no filler.
    pub(super) stored_whole: Vec<NodeId>,
    /// The literal being filled, with its length, room and kind ([`Lowering::fill_literal`]).
    pub(super) filling: Option<Filling>,
    /// What [`Lowering::fresh`] held at the end of each lowered block.
    pub(super) fresh_at_end: Vec<Option<Vec<NodeId>>>,
    pub(super) frame_bytes: u32,
    pub(super) saved: Vec<(u8, i32)>,
    pub(super) fsaved: Vec<(u8, i32)>,
    /// Where the prologue stores the callee, from the frame pointer ([`Compiled::own_callee`]).
    pub(super) own_callee: Option<i32>,
    /// The loop-header entries made so far, as [`Compiled::entries`] has them.
    pub(super) entries: Vec<(u32, u32)>,
    /// The blocks in the order they are emitted ([`layout::order`]), and each block's place in it.
    pub(super) order: Vec<BlockId>,
    pub(super) position: Vec<u32>,
    /// The blocks of [`Lowering::order`] left out as only a jump on ([`Lowering::passed_over`]).
    pub(super) passed: Vec<bool>,
    /// The edges a branch jumps to with copies on the way.
    pub(super) landings: Vec<(Label, BlockId, BlockId)>,
    /// Under `ROCKJUMPER_JIT_OPS`, the bytes of in-line edge copies of the block.
    pub(super) copied: u32,
    /// The jump tables of the body's switches, laid out at the end.
    pub(super) tables: Vec<(Label, Vec<Label>)>,
    /// The rare halves of operations, laid out at the end ([`Cold`]).
    pub(super) colds: Vec<(Cold, u32)>,
    /// The run of parameters being read, all passed ([`Lowering::parameter`]).
    pub(super) present: Option<(Label, NodeId)>,
    /// The registers holding values at each struct's room, kept by its refill.
    pub(super) refill_held: Vec<(u32, (u64, u64))>,
    /// The body's one subroutine for a shared-table store's value check ([`Lowering::store_fits`]).
    pub(super) fits_stub: Option<Label>,
    /// Under `ROCKJUMPER_JIT_OPS`, how many cold-half counters are taken.
    pub(super) cold_counted: u32,
    pub(super) op_counts: Option<OpCounts>,
    pub(super) op_ranges: Option<Vec<(u32, u32, String)>>,
    /// A WebAssembly body's traps, laid out with the cold code.
    pub(super) wasm_traps: Vec<(Label, u32, u32)>,
    /// [`Compiled::wasm_sites`], as far as the code is laid out.
    pub(super) wasm_sites: Vec<(u32, u32)>,
    pub(super) wasm_direct: Vec<(u32, u32, u64)>,
    /// Where a WebAssembly body begins, for its way in to call, and [`Compiled::wasm_way_in`].
    pub(super) wasm_entry: Option<Label>,
    pub(super) wasm_way_in: u32,
    /// The unchecked accesses so far, each with its way out among the traps.
    pub(super) wasm_accesses: Vec<(u32, u32, usize)>,
    pub(super) wasm_unchecked: Vec<(u32, u32, u32)>,
    /// Where a nonzero callee status leaves the body, once a call asks.
    pub(super) wasm_propagate: Option<Label>,
    /// The vector constants the code loads by literal, laid down at its end.
    pub(super) wasm_literals: Vec<(Label, u128)>,
    /// [`Compiled::call_sites`] and [`Compiled::frames`], as far as the code is laid out.
    pub(super) call_sites: Vec<(u32, u32, u32)>,
    pub(super) site_frames: Vec<(u32, u32, u64, u64)>,
    /// [`Compiled::fast_sites`], as far as the code is laid out.
    pub(super) fast_sites: Vec<(u32, u32)>,
    /// [`Compiled::positions`] as far as the code is laid out. `None` for a WebAssembly body.
    pub(super) positions: Option<super::super::positions::Writer>,
    /// [`Compiled::framing`].
    pub(super) framing: Vec<(u32, u32)>,
}

impl<M: Convention> Lowering<'_, M> {
    /// Whether a pattern can have machine code on this machine (`crate::regexp::compile`).
    pub(super) const REGEXP_CODE: bool = cfg!(any(target_arch = "aarch64", target_arch = "x86_64"));

    /// Notes the call just made and its frames ([`Compiled::call_sites`]).
    ///
    /// And what the code from here on is built from ([`Compiled::positions`]).
    pub(super) fn note_position(&mut self, node: NodeId) {
        if let Some(writer) = &mut self.positions {
            let held = self.graph.node(node);
            let at = held.bet.1.instruction_at().unwrap_or(held.at);
            let chain = self
                .graph
                .contexts
                .get(node.0 as usize)
                .copied()
                .unwrap_or(0);
            writer.note(self.asm.at(), held.bet.0, at, chain);
        }
    }

    pub(super) fn note_call(&mut self) {
        let Some(node) = self.current else { return };
        let first = self.site_frames.len();
        self.graph.chain_into(node, &mut self.site_frames);
        self.call_sites.push((
            self.asm.at(),
            first as u32,
            (self.site_frames.len() - first) as u32,
        ));
    }

    pub(super) fn label_of(&mut self, block: BlockId) -> Label {
        if let Some(&label) = self.labels.get(&block) {
            return label;
        }
        let label = self.asm.label();
        self.labels.insert(block, label);
        label
    }

    /// A way in, the frame, the stack check and the callee-saved registers.
    ///
    /// The convention's three registers are written where they are kept by the entry block's first
    /// nodes ([`Lowering::entry_value`]).
    pub(super) fn prologue(&mut self, entry: BlockId, overflow: Label) {
        let before = self.asm.at();
        self.asm.push_frame_record();
        self.framing.push((before, self.asm.at()));
        if self.frame_bytes >= crate::native::machine::STACK_PAGE {
            // A frame of a page or more is checked before it is laid out, since laying it out
            // touches every page down to its bottom.
            self.asm.mov_from_sp(M::T0);
            self.asm.load64(M::T1, u64::from(self.frame_bytes));
            self.asm.sub(M::T0, M::T0, M::T1);
            self.asm.ldr(M::T1, M::JS_WORLD, World::STACK_LIMIT);
            self.asm.cmp(M::T0, M::T1);
            self.asm.b_cond(Cond::Lo, overflow);
            if crate::native::machine::probes_stack() {
                self.asm.sub_sp_touching(self.frame_bytes);
            } else {
                self.asm.sub_sp(self.frame_bytes);
            }
        } else {
            // A frame under a page is laid out first. Nothing is written into it before the check
            // below passes, and the margin under the floor is pages deep.
            self.asm.sub_sp(self.frame_bytes);
            self.asm.ldr(M::T1, M::JS_WORLD, World::STACK_LIMIT);
            self.asm.cmp_sp(M::T1);
            self.asm.b_cond(Cond::Lo, overflow);
        }
        // Two at a time, the lower address first, the saves are consecutive words down from the
        // frame pointer.
        for pair in self.saved.chunks(2) {
            match *pair {
                [(high, _), (low, at)] => self.asm.stp_wide(Reg(low), Reg(high), M::FP, at),
                [(reg, at)] => self.asm.str(Reg(reg), M::FP, at),
                _ => unreachable!("chunks of two"),
            }
        }
        // The kept float registers two at a time as well.
        for pair in self.fsaved.chunks(2) {
            match *pair {
                [(high, _), (low, at)] => self.asm.stp_d_wide(FReg(low), FReg(high), M::FP, at),
                [(reg, at)] => self.asm.str_d(FReg(reg), M::FP, at),
                _ => unreachable!("chunks of two"),
            }
        }
        // The callee a plain sloppy body keeps, stored before the entry values are read.
        if let Some(at) = self.own_callee {
            self.asm.str(M::CALLEE, M::FP, at);
        }
        debug_assert!(
            {
                let nodes = &self.graph.at(entry).nodes;
                let firsts = nodes
                    .iter()
                    .take_while(|&&node| {
                        matches!(
                            self.graph.node(node).op,
                            Op::LoadCallee | Op::NewTarget | Op::ArgumentCount
                        )
                    })
                    .count();
                nodes[firsts..].iter().all(|&node| {
                    !matches!(
                        self.graph.node(node).op,
                        Op::LoadCallee | Op::NewTarget | Op::ArgumentCount
                    )
                })
            },
            "the values the convention passes are the entry block's first nodes, before anything that could write their registers"
        );
    }

    /// A parameter, the argument where the caller passed one, else `undefined`.
    ///
    /// A run of parameters asks once whether the caller passed them all ([`Cold::FewArguments`]).
    pub(super) fn parameter(&mut self, id: NodeId, index: u32) -> Result<(), String> {
        if self.present.is_none() {
            let run = self.parameters_from(id);
            let (few, back) = (self.asm.label(), self.asm.label());
            let count = self.read(self.input(id, 0)?, M::T1);
            self.asm.cmp_imm_w(
                count,
                run.iter().map(|&(_, index)| index).max().unwrap_or(index),
            );
            self.asm.b_cond(Cond::Ls, few);
            self.present = Some((back, run.last().map_or(id, |&(last, _)| last)));
            self.colds
                .push((Cold::FewArguments { few, back, run }, self.at));
        }
        let into = self.destination(id, M::T0);
        self.asm.ldr(into, M::FP, abi::frame::argument(index));
        self.write(id, into);
        if let Some((back, _)) = self.present.take_if(|&mut (_, last)| last == id) {
            self.asm.bind(back);
        }
        Ok(())
    }

    /// The parameters read one after another from `first`, which one count question answers.
    pub(super) fn parameters_from(&self, first: NodeId) -> Vec<(NodeId, u32)> {
        let alone = self.watch_from.is_some() || self.shadow_from.is_some();
        let count = self.graph.node(first).inputs.first();
        let nodes = &self.graph.at(self.around.0).nodes;
        let from = nodes
            .iter()
            .position(|&node| node == first)
            .unwrap_or(nodes.len());
        let mut run = Vec::new();
        for &node in &nodes[from..] {
            let at = self.numbering.at[node.0 as usize];
            // A condition taken in by its reader is no code here.
            if at == u32::MAX {
                continue;
            }
            let held = self.graph.node(node);
            let Op::Parameter(index) = held.op else { break };
            if held.inputs.first() != count
                || (node != first && (alone || !self.alloc.gap(at).is_empty()))
            {
                break;
            }
            run.push((node, index));
        }
        run
    }

    /// A value the convention passes, written where the allocator keeps it, at its own node.
    ///
    /// After the moves before it, so no spill stores one value over another.
    pub(super) fn entry_value(&mut self, id: NodeId, from: Reg) {
        if self.graph.node(id).repr == Repr::Int32 {
            // Straight into its register, not through `T0`.
            let into = self.destination(id, M::T0);
            self.asm.mov_w(into, from);
            self.write(id, into);
        } else {
            self.write(id, from);
        }
    }

    /// The whole body, and where its resumes' dispatcher is, if it has one.
    pub(super) fn body(&mut self) -> Result<Option<u32>, String> {
        let overflow = self.asm.label();
        let start = self.asm.at();
        // A call made while another realm runs goes to the engine's own call, since the body
        // assumes its own realm ([`Graph::realm`]).
        let foreign = self.graph.realm.map(|realm| {
            let foreign = self.asm.label();
            self.asm.ldr_w(M::T0, M::JS_WORLD, World::REALM);
            match realm {
                // The first realm is number zero, which the branch tests directly.
                0 => self.asm.cbnz_w(M::T0, foreign),
                1..4096 => {
                    self.asm.cmp_imm_w(M::T0, realm);
                    self.asm.b_cond(Cond::Ne, foreign);
                }
                _ => {
                    self.asm.load32(M::T1, realm);
                    self.asm.cmp_w(M::T0, M::T1);
                    self.asm.b_cond(Cond::Ne, foreign);
                }
            }
            foreign
        });
        // A class constructor refuses a call without `new`, as the engine's own call does.
        let refuse = self.graph.class_constructor.then(|| {
            let refuse = self.asm.label();
            self.asm.load64(M::T0, UNDEFINED);
            self.asm.cmp(M::NEW_TARGET, M::T0);
            self.asm.b_cond(Cond::Eq, refuse);
            refuse
        });
        let wasm = self.graph.tier == crate::CompilationTier::Wasm;
        if wasm {
            self.wasm_prologue(overflow);
        } else {
            self.prologue(BlockId(0), overflow);
            // The entry's checks are before its record too.
            if let Some(first) = self.framing.first_mut() {
                first.0 = start;
            }
        }
        // Run as often as the entry block is, which nothing but the prologue falls into.
        self.count_stretch(BlockId(0), "(prologue)", start);
        for (at, &block) in self.order.iter().enumerate() {
            self.position[block.0 as usize] = at as u32;
        }
        // A block that is only a jump emits no code, every jump to it goes past it
        // ([`Lowering::jump_label`]). Off with `ROCKJUMPER_JIT_PASSES_OFF=jumps`.
        if !crate::opt::knobs::knobs().skips("jumps") {
            for at in 0..self.order.len() {
                let passed = self.passed_over(at);
                self.passed[self.order[at].0 as usize] = passed;
            }
        }
        for at in 0..self.order.len() {
            let block = self.order[at];
            if self.passed[block.0 as usize] {
                continue;
            }
            let label = self.label_of(block);
            // A loop's header starts a fetch block of its own, the padding jumped over.
            if self
                .graph
                .at(block)
                .predecessors
                .iter()
                .any(|from| self.position[from.0 as usize] >= at as u32)
            {
                // A JavaScript body starts at sixteen (`CodeArena::place`), a WebAssembly one at
                // sixty-four, so only in the latter is the header aligned absolutely.
                let fetch = M::LOOP_ALIGN;
                if (fetch - self.asm.at() % fetch) % fetch >= 8 {
                    self.asm.b(label);
                }
                self.asm.align(fetch);
            }
            self.asm.bind(label);
            let next = self.order[at + 1..]
                .iter()
                .copied()
                .find(|later| !self.passed[later.0 as usize]);
            self.block(block, next)?;
        }
        // The entries at loop headers, a prologue each, then the entry block, which loads the
        // interpreter frame's locals and falls into the header.
        let mut entered: Vec<(u32, Label)> = Vec::with_capacity(self.graph.entries.len());
        for &(_, block) in &self.graph.entries.clone() {
            let (offset, start) = (self.asm.at(), self.asm.label());
            self.asm.bind(start);
            self.prologue(block, overflow);
            let label = self.label_of(block);
            self.asm.b(label);
            let pc = self.graph.at(block).at;
            self.entries.push((pc, offset));
            entered.push((pc, start));
        }
        let resume = self
            .graph
            .resumed
            .is_some()
            .then(|| self.dispatcher(&entered));
        // The cold end, the landings, the calls out of the middle of a node, the stack that ran
        // out, the throw (which a refill may ask for, so after them), the exits.
        for (landing, from, to) in std::mem::take(&mut self.landings) {
            self.asm.bind(landing);
            self.edge(from, to);
            let label = self.jump_label(to);
            self.asm.b(label);
        }
        for (table, targets) in std::mem::take(&mut self.tables) {
            self.asm.jump_table(table, &targets);
        }
        // The code past the blocks is the body's own where no node says otherwise, an instruction
        // no body has.
        if let Some(writer) = &mut self.positions {
            writer.note(self.asm.at(), self.graph.body, u32::MAX, 0);
        }
        // Each at the instruction it belongs to, where the values it reads are.
        let mut rooms: Vec<u32> = self
            .colds
            .iter()
            .filter(|(cold, _)| matches!(cold, Cold::WasmRefill { .. }))
            .map(|&(_, at)| at)
            .collect();
        rooms.sort_unstable();
        rooms.dedup();
        let held = self.alloc.held_in(&rooms);
        self.refill_held = rooms.into_iter().zip(held).collect();
        for (cold, at) in std::mem::take(&mut self.colds) {
            self.at = at;
            self.node_calls = self.calls;
            self.cold(cold);
        }
        // What each call out of the middle of a node keeps, the registers that hold a value there.
        if let Some(changed) = self.scratch_changed.take() {
            self.asm.bind(changed);
            self.asm
                .load64(M::T0, 0xdead_0000_0000 | u64::from(self.graph.body));
            self.asm.ldr(M::T0, M::T0, 0);
        }
        let outlines = std::mem::take(&mut self.outlines);
        let mut points: Vec<u32> = outlines.iter().map(|&(.., at)| at).collect();
        points.sort_unstable();
        let held = self.alloc.held_in(&points);
        let every = crate::opt::knobs::knobs().skips("outline-live");
        for (from, back, outline, node, at) in outlines {
            self.at = at;
            self.node_calls = self.calls;
            let started = self.asm.at();
            let kept = if every {
                (u64::MAX, u64::MAX)
            } else {
                held[points.partition_point(|&point| point < at)]
            };
            self.out_of_line(from, back, outline, node, kept)?;
            if let Some(ranges) = &mut self.op_ranges {
                ranges.push((started, self.asm.at(), "op (outline)".into()));
            }
        }
        if let Some(stub) = self.fits_stub.take() {
            self.emit_fits_stub(stub);
        }
        for (from, back, dest) in std::mem::take(&mut self.nans) {
            self.asm.bind(from);
            self.asm.movz(dest, (CANONICAL_NAN >> 48) as u16, 48);
            self.asm.b(back);
        }
        for (old, back, cage, handle, value) in std::mem::take(&mut self.writes) {
            self.barrier_cold(old, back, cage, handle, value);
        }
        if let Some(refuse) = refuse {
            self.asm.bind(refuse);
            self.asm.load64(M::T0, self.runtime.interpreter as u64);
            self.asm.br(M::T0);
        }
        if let Some(foreign) = foreign {
            self.asm.bind(foreign);
            self.asm.load64(M::T0, self.runtime.interpreter as u64);
            self.asm.br(M::T0);
        }
        if wasm {
            // A WebAssembly body's traps and its overflow. No hand-back, no throw.
            self.wasm_cold(overflow);
            return Ok(resume);
        }
        self.asm.bind(overflow);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        // The stack check's call belongs to the way in ([`Compiled::ENTERING`]), so a trace does
        // not name a function that never ran.
        self.current = None;
        self.call_address(self.runtime.stack_overflow);
        self.call_sites.push((self.asm.at(), 0, Compiled::ENTERING));
        self.asm.pop_frame_record();
        self.asm.ret();
        if let Some(throw) = self.throw_exit {
            self.asm.bind(throw);
            self.asm.load64(M::RET, abi::THREW);
            self.epilogue();
        }
        for (wrong, node, at) in std::mem::take(&mut self.mismatches) {
            self.asm.bind(wrong);
            self.asm.ldr(
                M::ARG[2],
                M::SP,
                self.shadow_from.unwrap_or(0) + 8 * node.0 as i32,
            );
            self.asm.load64(M::ARG[0], u64::from(node.0));
            self.asm.load64(M::ARG[1], u64::from(at));
            self.asm.load64(
                M::ARG[3],
                u64::from(self.graph.body)
                    | u64::from(self.graph.tier == crate::CompilationTier::Peak) << 32,
            );
            self.call_address(self.runtime.shadow_mismatch);
        }
        let common = self.asm.label();
        for (index, &label) in self.exit_labels.clone().iter().enumerate() {
            self.asm.bind(label);
            self.asm.load32(M::T1, index as u32);
            self.asm.b(common);
        }
        self.asm.bind(common);
        self.call_address(self.runtime.deopt);
        Ok(resume)
    }

    /// A suspendable body's dispatcher, jumping to the stop's entry.
    ///
    /// It runs before any prologue ([`World::resumes`]). A stop with no entry is
    /// interpreted.
    ///
    /// [`World::resumes`]: crate::abi::World::resumes
    pub(super) fn dispatcher(&mut self, entries: &[(u32, Label)]) -> u32 {
        // Its address carries a flag in its low bit ([`crate::abi::World::resumes`]), so the
        // dispatcher is aligned.
        self.asm.align(2);
        let offset = self.asm.at();
        self.asm.ldr(M::T0, M::JS_WORLD, World::OSR_GENERATOR);
        self.object_address(M::T0, M::T4);
        self.asm
            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        // The locals, past the callee's and `this`'s words and the arguments.
        self.asm.ldr_w(M::T2, M::T1, contract::GENERATOR_ARGC);
        self.asm.add_shifted(M::T3, M::T1, M::T2, 3);
        self.asm
            .add_imm(M::T3, M::T3, (contract::GENERATOR_WINDOW + 16) as u32);
        self.asm.str(M::T3, M::JS_WORLD, World::OSR);
        self.asm.ldr_w(M::T2, M::T1, contract::GENERATOR_SCOPE);
        self.asm.load64(M::T3, contract::TAG_SCOPE);
        self.asm.orr(M::T2, M::T2, M::T3);
        self.asm.str(M::T2, M::JS_WORLD, World::OSR_SCOPE);
        self.asm.ldr(M::T2, M::T1, contract::GENERATOR_ARGUMENTS);
        self.asm.str(M::T2, M::JS_WORLD, World::OSR_ARGUMENTS);
        self.asm.ldr_w(M::T2, M::T1, contract::GENERATOR_PC);
        let mut sorted = entries.to_vec();
        sorted.sort_unstable_by_key(|&(pc, _)| pc);
        sorted.dedup_by_key(|&mut (pc, _)| pc);
        let interpreted = self.asm.label();
        self.dispatch_to(&sorted, interpreted);
        self.asm.bind(interpreted);
        self.asm.push_frame_record();
        self.asm.ldr(M::ARG[1], M::JS_WORLD, World::OSR_GENERATOR);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.resume_interpreted);
        self.asm.pop_frame_record();
        self.asm.ret();
        offset
    }

    /// The entry for the stop in `T2`, searched in halves among `entries`. `T3` is used.
    pub(super) fn dispatch_to(&mut self, entries: &[(u32, Label)], miss: Label) {
        if entries.len() <= 4 {
            for &(pc, entry) in entries {
                self.asm.load32(M::T3, pc);
                self.asm.cmp_w(M::T2, M::T3);
                self.asm.b_cond(Cond::Eq, entry);
            }
            self.asm.b(miss);
            return;
        }
        let middle = entries.len() / 2;
        let (pc, entry) = entries[middle];
        let below = self.asm.label();
        self.asm.load32(M::T3, pc);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Eq, entry);
        self.asm.b_cond(Cond::Lo, below);
        self.dispatch_to(&entries[middle + 1..], miss);
        self.asm.bind(below);
        self.dispatch_to(&entries[..middle], miss);
    }

    /// A call into the engine from the middle of a node, out of line.
    ///
    /// The scratch registers holding values are kept on the stack, where the collector finds them
    /// ([`Allocation::held_in`]). `ROCKJUMPER_JIT_PASSES_OFF=outline-live` keeps them all.
    pub(super) fn out_of_line(
        &mut self,
        from: Label,
        back: Label,
        outline: Outline,
        node: Option<NodeId>,
        held: (u64, u64),
    ) -> Result<(), String> {
        self.current = node;
        self.asm.bind(from);
        if let Some(node) = node {
            self.note_position(node);
        }
        if let Outline::Spill { room, spilled, .. } = outline
            && room != 0
        {
            self.first_spill(room, spilled, back);
        }
        // `T5`, which the arms that come here work in, and every scratch register that holds a
        // value, `T5` among them on x86-64, once.
        let kept: Vec<Reg> = std::iter::once(M::T5)
            .chain(
                M::SCRATCH
                    .iter()
                    .copied()
                    .filter(|&reg| reg != M::T5 && (held.0 >> reg.0) & 1 == 1),
            )
            .collect();
        let fkept: Vec<FReg> = M::FSCRATCH
            .iter()
            .copied()
            .filter(|reg| (held.1 >> reg.0) & 1 == 1)
            .collect();
        let bytes = (8 * (kept.len() + fkept.len())).next_multiple_of(16) as u32;
        self.asm.sub_sp(bytes);
        self.asm.mov_from_sp(M::T1);
        for (at, &reg) in kept.iter().enumerate() {
            self.asm.str(reg, M::T1, 8 * at as i32);
        }
        for (at, &reg) in fkept.iter().enumerate() {
            self.asm.str_d(reg, M::T1, 8 * (kept.len() + at) as i32);
        }
        let call = match outline {
            Outline::Grow(count) | Outline::Spill { count, .. } => {
                self.asm.mov(M::ARG[1], M::T5);
                self.asm.load64(M::ARG[2], u64::from(count));
                self.runtime.grow_slots
            }
            Outline::GrowTo(count) => {
                debug_assert!(
                    count != M::ARG[1] && count != M::T1,
                    "the count would be written over before the call"
                );
                self.asm.mov(M::ARG[1], M::T5);
                self.asm.mov(M::ARG[2], count);
                self.runtime.grow_slots
            }
            Outline::Refill(granules, window) => {
                self.asm.load64(M::ARG[1], u64::from(granules));
                self.asm.load64(M::ARG[2], u64::from(window));
                self.runtime.refill_window
            }
            Outline::RefillT0 => {
                // The window's index from its address in `T4`, as `Lowering::window_of_sized` and
                // the creation record make it, the cage's base, and a window's eight bytes each.
                self.asm.mov(M::ARG[1], M::T0);
                self.asm.sub(M::ARG[2], M::T4, M::JS_OBJECTS);
                self.asm.lsr_imm(
                    M::ARG[2],
                    M::ARG[2],
                    contract::WINDOW_BYTES.trailing_zeros(),
                );
                self.runtime.refill_window
            }
            Outline::RefillScopes(granules) => {
                self.asm.load64(M::ARG[1], u64::from(granules));
                self.runtime.refill_scopes
            }
            Outline::RegisterScope(code, index) => {
                self.asm.load32(M::ARG[1], code);
                self.asm.load32(M::ARG[2], index);
                self.runtime.register_scope
            }
            Outline::RefillArray(object, run) => {
                self.asm.load64(M::ARG[1], u64::from(run));
                self.asm.load64(M::ARG[2], u64::from(object));
                self.runtime.refill_array
            }
            Outline::RefillArrayT3(object) => {
                self.asm.mov(M::ARG[1], M::T3);
                self.asm.load64(M::ARG[2], u64::from(object));
                self.runtime.refill_array
            }
            Outline::Flatten(string) => {
                debug_assert!(string != M::T1, "the kept registers' address is in `T1`");
                self.asm.mov(M::ARG[1], string);
                self.runtime.flatten
            }
            Outline::SettleIterator => {
                self.asm.mov(M::ARG[1], M::T5);
                self.runtime.settle_iterator
            }
            Outline::FreshTable => {
                self.asm.mov(M::ARG[1], M::T5);
                self.runtime.fresh_table
            }
            Outline::ConvertRun(to) => {
                // The value first, it may be in `ARG[1]`.
                debug_assert!(
                    M::T5 != M::ARG[3],
                    "the object's register is not the value's argument"
                );
                let kind = match to {
                    Convert::Double => contract::ELEMENTS_PACKED_DOUBLE,
                    Convert::Values => contract::ELEMENTS_PACKED,
                    Convert::Of(value) => {
                        debug_assert!(value != M::T1, "the call's saving uses `T1`");
                        self.asm.mov(M::ARG[3], value);
                        contract::ELEMENTS_NONE
                    }
                };
                self.asm.mov(M::ARG[1], M::T5);
                self.asm.load32(M::ARG[2], kind);
                self.runtime.convert_run
            }
            Outline::ShareLiteral(code, index) => {
                self.asm.load32(M::ARG[1], code);
                self.asm.load32(M::ARG[2], index);
                self.runtime.share_literal
            }
            Outline::GrowRun(count) => {
                self.asm.mov(M::ARG[1], M::T5);
                self.asm.load32(M::ARG[2], count);
                self.runtime.grow_run
            }
            Outline::Poll => self.runtime.poll,
            Outline::TierPoll(code, osr, turn) => {
                self.asm.load32(M::ARG[1], code);
                let (header, scopes) = osr.unwrap_or((u32::MAX, 0));
                self.asm.load32(M::ARG[2], header);
                self.asm.load32(M::ARG[3], scopes);
                self.asm.load32(M::ARG[4], u32::from(turn));
                self.runtime.tier_poll
            }
            Outline::FitField(owner, body, held) => {
                self.asm.mov(M::ARG[2], held);
                self.asm.load32(M::ARG[1], owner);
                self.asm.load32(M::ARG[3], body);
                self.runtime.fit_field
            }
            Outline::Twin(_) => {
                self.asm.mov_w(M::ARG[1], M::T2);
                self.runtime.string_twin
            }
        };
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(call);
        // The answer moves out before the kept registers are restored, as on x86-64 it may be one
        // of them.
        let answer = if kept.contains(&M::RET) {
            self.asm.mov(M::T0, M::RET);
            M::T0
        } else {
            M::RET
        };
        self.asm.mov_from_sp(M::T1);
        for (at, &reg) in kept.iter().enumerate() {
            self.asm.ldr(reg, M::T1, 8 * at as i32);
        }
        for (at, &reg) in fkept.iter().enumerate() {
            self.asm.ldr_d(reg, M::T1, 8 * (kept.len() + at) as i32);
        }
        self.asm.add_sp(bytes);
        if matches!(
            outline,
            Outline::Refill(..)
                | Outline::RefillT0
                | Outline::RefillScopes(_)
                | Outline::RefillArray(..)
                | Outline::RefillArrayT3(_)
                | Outline::Poll
                | Outline::TierPoll(..)
        ) {
            self.unless_threw_in(answer);
        }
        // Anything else the poll answers, a widening that took a fact, or a failed growth, is a
        // leave.
        if let (
            Outline::Poll | Outline::TierPoll(..) | Outline::FitField(..) | Outline::GrowRun(_),
            Some(node),
        ) = (outline, node)
            && (!matches!(outline, Outline::GrowRun(_))
                || self.graph.deopt_frame.contains_key(&node))
        {
            if matches!(outline, Outline::TierPoll(_, Some(_), _)) {
                let handover = self.exit_for(node, Reason::Tier)?;
                self.asm.cmp_imm_w(answer, abi::POLL_HANDOVER as u32);
                self.asm.b_cond(Cond::Eq, handover);
            }
            let out = self.exit(node)?;
            self.asm.cbnz_w(answer, out);
        }
        if let Outline::Twin(none) = outline {
            self.asm.cbz_w(answer, none);
        }
        self.asm.b(back);
        Ok(())
    }

    pub(super) fn epilogue(&mut self) {
        for pair in self.saved.chunks(2) {
            match *pair {
                [(high, _), (low, at)] => self.asm.ldp_wide(Reg(low), Reg(high), M::FP, at),
                [(reg, at)] => self.asm.ldr(Reg(reg), M::FP, at),
                _ => unreachable!("chunks of two"),
            }
        }
        for pair in self.fsaved.chunks(2) {
            match *pair {
                [(high, _), (low, at)] => self.asm.ldp_d_wide(FReg(low), FReg(high), M::FP, at),
                [(reg, at)] => self.asm.ldr_d(FReg(reg), M::FP, at),
                _ => unreachable!("chunks of two"),
            }
        }
        self.asm.pop_frame_record();
        self.asm.ret();
    }

    /// The flags of a tag check, one `cmn` against the sign-extended top bits.
    ///
    /// [`Machine::asr_imm`]: crate::native::machine::Machine::asr_imm
    pub(super) fn cmp_tag(&mut self, top: Reg, tag: u64) {
        self.asm.cmn_imm(top, 0x1_0000 - (tag >> 48) as u32);
    }

    pub(super) fn call_address(&mut self, address: usize) {
        self.calls += 1;
        self.asm.load64(M::T0, address as u64);
        self.asm.blr(M::T0);
        self.note_call();
    }

    pub(super) fn throw_label(&mut self) -> Label {
        if let Some(label) = self.throw_exit {
            return label;
        }
        let label = self.asm.label();
        self.throw_exit = Some(label);
        label
    }

    /// Branches out where the answer register says something threw, or into a `try`'s handler.
    pub(super) fn unless_threw(&mut self) {
        self.unless_threw_in(M::RET);
    }

    /// The late scratch registers to watch over `node` (`ROCKJUMPER_JIT_CHECK_SCRATCH`).
    ///
    /// Those holding values through it that its lowering may not write.
    pub(super) fn watched(&self, block: BlockId, node: NodeId) -> Vec<(Reg, bool)> {
        if self.watch_from.is_none() {
            return Vec::new();
        }
        let taken = self.numbering.taken[block.0 as usize]
            .iter()
            .filter(|&(_, &reader)| reader == select::Reader::Node(node))
            .map(|(&held, _)| held);
        let wasm = self.graph.tier == crate::CompilationTier::Wasm;
        let (through, ever): (fn(&Op) -> &'static [Reg], _) = if wasm {
            (M::wasm_through, M::WASM_WRITTEN)
        } else {
            (M::js_through, M::JS_WRITTEN)
        };
        let written: Vec<Reg> = std::iter::once(node)
            .chain(taken)
            .flat_map(|held| through(&self.graph.node(held).op))
            .copied()
            .collect();
        // What lives through the node, and what it reads and lets die, since an operand's register
        // is no more the lowering's to write than any other until the answer is.
        let across = self.alloc.across(self.at);
        let read = self.alloc.at_reads(self.at);
        // Its own answer the node writes, over a phi it is an input of, which shares its register
        // and reads as alive there from where the input is made.
        let answer = match self.alloc.loc(node, alloc::writes(self.at)) {
            Some(Loc::Reg(reg)) => Some(reg),
            _ => None,
        };
        let lives = |reg: Reg, held: u64| (held >> reg.0) & 1 == 1;
        ever.iter()
            .copied()
            .filter(|&reg| {
                lives(reg, across | read) && Some(reg) != answer && !written.contains(&reg)
            })
            .map(|reg| (reg, lives(reg, across)))
            .collect()
    }

    /// [`Lowering::unless_threw`] of an answer moved to `answer`.
    pub(super) fn unless_threw_in(&mut self, answer: Reg) {
        // A call whose throw the body catches itself answers `THREW` to the branch after it.
        if self
            .current
            .is_some_and(|node| self.graph.caught.contains(&node))
        {
            return;
        }
        let caught = self
            .current
            .filter(|&node| self.graph.catching.contains_key(&node));
        let throw = match caught.map(|node| self.thrown_exit(node)) {
            Some(Ok(label)) => label,
            _ => self.throw_label(),
        };
        self.asm.cmn_imm(answer, 1);
        self.asm.b_cond(Cond::Eq, throw);
    }

    /// A 32-bit result moved as a whole register, which an Apple core's renamer removes.
    pub(super) fn move_made_word(&mut self, into: Reg, made: Reg) {
        self.asm.mov(into, made);
    }

    /// The register holding a value here, made into `scratch` where it has none.
    pub(super) fn read(&mut self, node: NodeId, scratch: Reg) -> Reg {
        match self.graph.node(node).op {
            Op::Constant(bits) => {
                self.asm.load64(scratch, bits);
                return scratch;
            }
            Op::Int32Constant(value) => {
                self.asm.load32(scratch, value as u32);
                return scratch;
            }
            Op::Int64Constant(value) => {
                self.asm.load64(scratch, value as u64);
                return scratch;
            }
            _ => {}
        }
        self.after_call(node);
        let held = match self.place(node) {
            Loc::Reg(reg) => reg,
            Loc::FReg(reg) => {
                self.asm.fmov_from_d(scratch, reg);
                scratch
            }
            Loc::Slot(at) => {
                self.asm.ldr(scratch, M::SP, at);
                scratch
            }
        };
        self.shadow_check(node, held);
        held
    }

    /// `ROCKJUMPER_JIT_CHECK_ALLOC`, refusing a value read after the node's own call.
    pub(super) fn after_call(&self, node: NodeId) {
        if self.calls != self.node_calls
            && self.check_alloc
            && !self.numbering.late(self.graph, self.at)
        {
            self.failure.borrow_mut().get_or_insert_with(|| {
                let by = match self.numbering.instrs.get(self.at as usize) {
                    Some(Instr::Node(by)) => format!("{:?}", self.graph.node(*by).op),
                    other => format!("{other:?}"),
                };
                format!(
                    "v{} ({:?}) read after the call of {by}",
                    node.0,
                    self.graph.node(node).op
                )
            });
        }
    }

    /// `ROCKJUMPER_JIT_CHECK_SHADOW`, the value just read compared with its shadow word.
    pub(super) fn shadow_check(&mut self, node: NodeId, held: Reg) {
        let Some(from) = self.shadow_from else { return };
        let link = Reg(30);
        let wrong = self.asm.label();
        self.asm.ldr(link, M::SP, from + 8 * node.0 as i32);
        self.asm.sub(link, link, held);
        self.asm.cbnz(link, wrong);
        self.mismatches.push((wrong, node, self.at));
    }

    /// `ROCKJUMPER_JIT_CHECK_SHADOW`, a value as it is written, into its shadow word.
    pub(super) fn shadow_write(&mut self, node: NodeId, from: Reg) {
        if let Some(at) = self.shadow_from {
            self.asm.str(from, M::SP, at + 8 * node.0 as i32);
        }
    }

    /// Where a value is at the instruction being lowered, refusing where it is nowhere.
    pub(super) fn place(&self, node: NodeId) -> Loc {
        let own = self.numbering.instrs.get(self.at as usize) == Some(&Instr::Node(node));
        let at = if own {
            alloc::writes(self.at)
        } else {
            alloc::reads(self.at)
        };
        self.alloc.loc(node, at).unwrap_or_else(|| {
            self.failure.borrow_mut().get_or_insert_with(|| {
                format!(
                    "v{} ({:?}) is kept nowhere at instruction {} ({:?})",
                    node.0,
                    self.graph.node(node).op,
                    self.at,
                    self.numbering.instrs.get(self.at as usize)
                )
            });
            Loc::Reg(M::T0)
        })
    }

    /// A value as the engine holds it, into `into`, what leaves at a return.
    pub(super) fn read_tagged(&mut self, node: NodeId, into: Reg) {
        debug_assert!(
            into != M::T1,
            "the tag's scratch where a machine has no `movk`"
        );
        match self.graph.node(node).repr {
            // Zero-extended already, as every thirty-two-bit write leaves it (`Op::TagInt32`).
            Repr::Int32 => {
                let held = self.read(node, into);
                if held != into {
                    self.asm.mov(into, held);
                }
                self.asm.set_top16(into, (TAG_INT >> 48) as u16);
            }
            Repr::Bool => {
                let held = self.read(node, M::T0);
                self.asm.load64(M::T1, FALSE);
                self.asm.orr(into, M::T1, held);
            }
            Repr::Float64 => {
                let num = self.read_f(node, M::FT0);
                let nan = !self.nan_canonical(node);
                self.box_double(num, into, nan, M::T3);
            }
            _ => {
                let held = self.read(node, into);
                self.asm.mov(into, held);
            }
        }
    }

    pub(super) fn read_f(&mut self, node: NodeId, scratch: FReg) -> FReg {
        if let Op::Float64Constant(value) = self.graph.node(node).op {
            self.asm.double_constant(scratch, value.to_bits(), M::T1);
            return scratch;
        }
        // A single's bits in the low half.
        if let Op::Float32Constant(value) = self.graph.node(node).op {
            self.asm.single_constant(scratch, value.to_bits(), M::T1);
            return scratch;
        }
        self.after_call(node);
        match self.place(node) {
            Loc::FReg(reg) => reg,
            Loc::Reg(reg) => {
                self.asm.fmov_to_d(scratch, reg);
                scratch
            }
            Loc::Slot(at) => {
                self.asm.ldr_d(scratch, M::SP, at);
                scratch
            }
        }
    }

    /// Where to compute a value, its own register, or a scratch to store from.
    pub(super) fn destination(&self, node: NodeId, scratch: Reg) -> Reg {
        match self.place(node) {
            Loc::Reg(reg) => reg,
            _ => scratch,
        }
    }

    pub(super) fn destination_f(&self, node: NodeId, scratch: FReg) -> FReg {
        match self.place(node) {
            Loc::FReg(reg) => reg,
            _ => scratch,
        }
    }

    /// The value into its place, none for a value nothing reads.
    pub(super) fn write(&mut self, node: NodeId, from: Reg) {
        if !self.alloc.unread(node) {
            match self.place(node) {
                Loc::Reg(reg) => self.asm.mov(reg, from),
                Loc::FReg(reg) => self.asm.fmov_to_d(reg, from),
                Loc::Slot(at) => self.asm.str(from, M::SP, at),
            }
        }
        self.shadow_write(node, from);
    }

    pub(super) fn write_f(&mut self, node: NodeId, from: FReg) {
        if self.alloc.unread(node) {
            return;
        }
        match self.place(node) {
            Loc::FReg(reg) => self.asm.fmov_d(reg, from),
            Loc::Reg(reg) => self.asm.fmov_from_d(reg, from),
            Loc::Slot(at) => self.asm.str_d(from, M::SP, at),
        }
    }

    /// The exit a node leaves by, made the first time the node asks.
    pub(super) fn exit(&mut self, node: NodeId) -> Result<Label, String> {
        let reason = match self.graph.node(node).op {
            Op::CheckInt32
            | Op::Int32Add
            | Op::Int32Sub
            | Op::Int32Mul
            | Op::Int32MulZero
            | Op::Int32Neg
            | Op::Int32Rem
            | Op::CheckedFloat64ToInt32
            | Op::Int32ExactShift(_)
            | Op::IntegerToInt32 { .. } => Reason::Int32,
            Op::CheckNumber
            | Op::NumberOrOddballToFloat64 { .. }
            | Op::TruncateToInt32
            | Op::CheckDetectable => Reason::Number,
            // Every check on what an object is or where its fields are, a layout, a prototype that
            // moved, a slot past the room the object has, not an array, not a dense run.
            Op::CheckShapes(_)
            | Op::CheckObject
            | Op::CheckGeneration(_)
            | Op::CheckNameEpoch(_)
            | Op::LoadField { .. }
            | Op::LoadFieldOf { .. }
            | Op::LoadPolymorphic { .. }
            | Op::LoadByBase { .. }
            | Op::StorePolymorphic { .. }
            | Op::ReferenceEqual
            | Op::TextOrReferenceEqual
            | Op::InstanceIs { .. }
            | Op::CheckArray
            | Op::CheckCollection { .. }
            | Op::TableNext { .. }
            | Op::CheckTypedView { .. }
            | Op::TypeOfTag { .. }
            | Op::CheckCode { .. }
            | Op::CheckCallee { .. }
            | Op::CheckReference
            | Op::CheckIdentity
            | Op::ArrayPush { .. }
            | Op::ArrayPop { .. }
            | Op::ArrayShift { .. }
            | Op::CloneArray { .. }
            | Op::StoreElementAppend { .. }
            | Op::IsArray
            | Op::CheckDate
            | Op::CheckHoleFill { .. }
            | Op::CheckNoElements
            | Op::CheckPlain
            | Op::CheckFastAccepted
            | Op::StoreField { .. }
            | Op::HostWord { .. }
            | Op::ProxyHandler
            | Op::ArrayLength => Reason::Shape,
            Op::CheckString => Reason::String,
            Op::CheckElementsKind { .. } => Reason::Kind,
            // The interpreter's store widens the field. The site lost nothing.
            Op::CheckFieldType { .. } => Reason::Other,
            // The widening out of line took a fact from the body, it is no more.
            Op::FitField { .. } => Reason::Dependency,
            Op::CheckNotHole | Op::LoadDoubleElement { .. } => Reason::Hole,
            Op::CheckBounds
            | Op::CharCodeAt { in_bounds: true }
            | Op::CodePointAt { in_bounds: true }
            | Op::UnitString
            | Op::NewArrayOfLength { .. }
            | Op::RestArray { .. } => Reason::Bounds,
            // A negative index is no index, the site learns that its key is not one.
            Op::LoadElementHoley { .. } => Reason::Int32,
            Op::CheckTrue => Reason::Condition,
            Op::SoftDeopt => Reason::Cold,
            // A call's is the site's bet, as the body check's of a callee is.
            Op::CheckClosure { call: true } => Reason::Shape,
            Op::CheckClosure { call: false } => Reason::Closure,
            Op::CheckValid { .. } => Reason::Dependency,
            Op::Poll | Op::TierPoll { .. } => Reason::Interrupt,
            _ => Reason::Other,
        };
        self.exit_for(node, reason)
    }

    /// The exit a throw inside a `try` takes, one per node.
    pub(super) fn thrown_exit(&mut self, node: NodeId) -> Result<Label, String> {
        if let Some(at) = self
            .exits
            .iter()
            .position(|exit| exit.node == node.0 && exit.reason == Reason::Thrown)
        {
            return Ok(self.exit_labels[at]);
        }
        self.exit_for(node, Reason::Thrown)
    }

    pub(super) fn exit_for(&mut self, node: NodeId, reason: Reason) -> Result<Label, String> {
        let words = self.graph.deopt_frame.get(&node).ok_or_else(|| {
            format!(
                "{:?} can leave but has no frame (v{})",
                self.graph.node(node).op,
                node.0
            )
        })?;
        // The objects this hand-back builds, and a word naming one says which. A word naming an
        // object some *other* hand-back builds would read a home the code never wrote.
        let made: &[crate::opt::graph::Made] =
            self.graph.materialize.get(&node).map_or(&[], Vec::as_slice);
        let place = |lowering: &Self, value: NodeId| -> Result<Location, String> {
            if let Some(index) = made.iter().position(|one| one.object == value) {
                return Ok(Location::Virtual(index as u32));
            }
            if lowering.virtuals.contains(&value) {
                return Err(format!(
                    "v{} names v{}, an object its hand-back does not build",
                    node.0, value.0
                ));
            }
            Ok(lowering.location(node, value))
        };
        let mut packer = super::super::Packer::with_capacity(words.len());
        for &(slot, value) in words {
            packer.push(slot, place(self, value)?);
        }
        let located = packer.finish();
        let objects: Vec<Virtual> = made
            .iter()
            .map(|one| {
                let fields = one
                    .fields
                    .iter()
                    .map(|&(slot, value)| Ok((slot, place(self, value)?)))
                    .collect::<Result<_, String>>()?;
                Ok(Virtual {
                    shape: one.shape,
                    fields,
                    building: one.building,
                })
            })
            .collect::<Result<_, String>>()?;
        let label = self.asm.label();
        let held = self.graph.node(node);
        let notes = (tracing() || self.shadow_from.is_some()).then(|| {
            let op = if !tracing() {
                Box::default()
            } else if let (Op::CheckTrue, Some(&input)) = (&held.op, held.inputs.first()) {
                format!("CheckTrue({})", op_name(&self.graph.node(input).op)).into_boxed_str()
            } else {
                op_name(&held.op).into_boxed_str()
            };
            let shadows = match self.shadow_from {
                Some(from) => words
                    .iter()
                    .map(|&(_, value)| {
                        let kept = !self.virtuals.contains(&value)
                            && !self.graph.node(value).repr.is_float()
                            && !crate::opt::operand::rematerialized(self.graph, value);
                        kept.then_some((value.0, from + 8 * value.0 as i32))
                    })
                    .collect(),
                None => Vec::new(),
            };
            let checked = match (
                &held.op,
                held.inputs.first().map(|&input| &self.graph.node(input).op),
            ) {
                (Op::CheckTrue, Some(Op::ShapeIs(layout))) => vec![*layout],
                (Op::CheckShapes(layouts), _) => layouts.to_vec(),
                (Op::LoadPolymorphic { cases }, _) => cases.iter().map(|case| case.shape).collect(),
                (Op::StorePolymorphic { cases }, _) => {
                    cases.iter().map(|case| case.shape).collect()
                }
                _ => Vec::new(),
            };
            let layouts = if tracing() {
                checked.into_boxed_slice()
            } else {
                Box::default()
            };
            Box::new(ExitNotes {
                op,
                shadows,
                layouts,
            })
        });
        let (lifted, narrowed) = (
            self.graph.lifted.contains_key(&node),
            self.graph.narrowed.contains_key(&node),
        );
        self.exits.push(Exit {
            at: held.at,
            reason,
            words: located,
            objects,
            node: node.0,
            bet: held.bet,
            lifted,
            narrowed,
            guessed: self.graph.guessed.contains(&held.bet),
            notes,
        });
        self.exit_labels.push(label);
        Ok(label)
    }

    /// Where a value an exit of `node` reads is, at the node's own instruction.
    pub(super) fn location(&self, node: NodeId, value: NodeId) -> Location {
        let held = self.graph.node(value);
        match held.op {
            Op::Constant(bits) => return Location::Constant(bits),
            Op::Float64Constant(double) => return Location::Constant(tagged_double(double)),
            // A condition's constant is a boolean to the engine, not the integer that holds it.
            Op::Int32Constant(bits) if held.repr == Repr::Bool => {
                return Location::Constant(if bits == 0 { FALSE } else { TRUE });
            }
            Op::Int32Constant(bits) => return Location::Constant(TAG_INT | u64::from(bits as u32)),
            _ => {}
        }
        let kind = match held.repr {
            Repr::Int32 => Kind::Int32,
            Repr::Float64
                if matches!(
                    held.op,
                    Op::LoadDoubleElement {
                        hole: Hole::Nan,
                        ..
                    }
                ) =>
            {
                Kind::HoleyFloat64
            }
            Repr::Float64 => Kind::Float64,
            Repr::Bool => Kind::Bool,
            _ => Kind::Tagged,
        };
        // A comparison taken in has no instruction of its own, its reader's is where it is made.
        let own = self
            .numbering
            .at
            .get(node.0 as usize)
            .copied()
            .unwrap_or(u32::MAX);
        let at = if own == u32::MAX {
            self.numbering
                .consumer
                .get(node.0 as usize)
                .copied()
                .unwrap_or(u32::MAX)
        } else {
            own
        };
        let place = (at != u32::MAX)
            .then(|| self.alloc.loc(value, alloc::reads(at)))
            .flatten();
        match place {
            Some(Loc::Reg(reg)) => Location::Reg(reg.0, kind),
            Some(Loc::FReg(reg)) => Location::FReg(reg.0, kind),
            Some(Loc::Slot(word)) => Location::Word(word, kind),
            None => {
                self.failure.borrow_mut().get_or_insert_with(|| {
                    format!(
                        "v{}'s exit reads v{}, which is kept nowhere there",
                        node.0, value.0
                    )
                });
                Location::Constant(UNDEFINED)
            }
        }
    }

    pub(super) fn block(&mut self, id: BlockId, next: Option<BlockId>) -> Result<(), String> {
        let block = self.graph.at(id);
        self.around = (id, next);
        self.at = self.numbering.entry[id.0 as usize];
        let gap = self.asm.at();
        self.gap_moves();
        self.count_stretch(id, "(gap) moves", gap);
        // `ROCKJUMPER_JIT_CHECK_SHADOW`, the block's phis, which every edge into it has written, are made
        // here.
        if self.shadow_from.is_some() {
            for &phi in &self.graph.at(id).phis {
                match self.alloc.loc(phi, alloc::writes(self.at)) {
                    Some(Loc::Reg(reg)) => self.shadow_write(phi, reg),
                    Some(Loc::Slot(at)) => {
                        self.asm.ldr(Reg(30), M::SP, at);
                        self.shadow_write(phi, Reg(30));
                    }
                    Some(Loc::FReg(reg)) => {
                        self.asm.fmov_from_d(Reg(30), reg);
                        self.shadow_write(phi, Reg(30));
                    }
                    None => {}
                }
            }
        }
        if let Some(counts) = &self.op_counts {
            let run = std::ptr::from_ref(&counts.runs[id.0 as usize]) as u64;
            self.asm.load64(M::T0, run);
            self.asm.ldr(M::T1, M::T0, 0);
            self.asm.add_imm(M::T1, M::T1, 1);
            self.asm.str(M::T1, M::T0, 0);
        }
        self.fresh = self.fresh_on_entry(id);
        self.written_again = self.stores_written_again(&block.nodes);
        self.stored_whole = self.stored_whole(&block.nodes);
        self.filling = None;
        for &node in &block.nodes {
            // A condition taken in is made where its reader is ([`select::taken`]).
            if self.numbering.at[node.0 as usize] == u32::MAX {
                continue;
            }
            self.current = Some(node);
            self.at = self.numbering.at[node.0 as usize];
            let gap = self.asm.at();
            self.gap_moves();
            self.count_stretch(id, "(gap) moves", gap);
            self.note_position(node);
            let started = self.asm.at();
            let calls = self.calls;
            self.node_calls = calls;
            // What each watched register holds, into the frame before the operation. Compared after
            // it, calls and all, a register kept across a call is the callee's to keep.
            let watched = self.watched(id, node);
            let copies = self.watch_from.unwrap_or(0);
            for (k, &(reg, _)) in watched.iter().enumerate() {
                self.asm.str(reg, M::SP, copies + 8 * k as i32);
            }
            self.node(node)?;
            // A call the node's own code makes writes the registers of what it only read.
            let effects = crate::opt::effects::Effects::of(&self.graph.node(node).op);
            let called = effects.calls || effects.machine_call || self.calls != calls;
            for (k, &(reg, through)) in watched.iter().enumerate() {
                if called && !through {
                    continue;
                }
                let changed = *self.scratch_changed.get_or_insert_with(|| self.asm.label());
                // Which node and, above it, which register, for whoever reads the registers of
                // the body that stopped.
                self.asm.load32(M::T1, node.0 | u32::from(reg.0) << 24);
                self.asm.ldr(M::T0, M::SP, copies + 8 * k as i32);
                self.asm.cmp(M::T0, reg);
                self.asm.b_cond(Cond::Ne, changed);
            }
            if self.calls != calls && self.check_alloc && !self.numbering.calls[self.at as usize] {
                self.failure.borrow_mut().get_or_insert_with(|| {
                    format!(
                        "v{} ({:?}) calls, and the allocator does not know it can",
                        node.0,
                        self.graph.node(node).op
                    )
                });
            }
            self.keep_fresh(node);
            self.keep_filling(node);
            let what = match self.graph.node(node).op {
                Op::CheckTrue | Op::BoolNot if self.op_counts.is_some() => {
                    format!(" on {}", self.taken_name(self.graph.node(node).inputs[0]))
                }
                _ => String::new(),
            };
            self.count_op(id, node, started, &what);
        }
        self.fresh_at_end[id.0 as usize] = Some(self.fresh.clone());
        self.current = None;
        self.at = self.numbering.end[id.0 as usize];
        self.node_calls = self.calls;
        let gap = self.asm.at();
        self.gap_moves();
        self.count_stretch(id, "(gap) moves", gap);
        let ending = self.asm.at();
        match block.end.clone() {
            End::Goto(to) => {
                self.edge(id, to);
                if !std::mem::take(&mut self.jumped) && Some(self.landing(to)) != next {
                    let label = self.jump_label(to);
                    self.asm.b(label);
                }
            }
            End::Branch {
                then_to, else_to, ..
            } if then_to == else_to => {
                self.edge(id, then_to);
                if Some(self.landing(then_to)) != next {
                    let label = self.jump_label(then_to);
                    self.asm.b(label);
                }
            }
            End::Branch {
                condition,
                then_to,
                else_to,
            } => {
                let test = self.test(condition)?;
                self.branch(id, test, then_to, else_to, next);
            }
            End::Switch {
                value,
                base,
                cases,
                default,
            } => self.switch(id, value, base, &cases, default),
            End::Return(value) if self.graph.tier == crate::CompilationTier::Wasm => {
                self.wasm_return(value);
            }
            End::Return(value) => {
                self.read_tagged(value, M::RET);
                self.epilogue();
            }
            // A block [`crate::opt::prune`] cut has left already, its last node the `SoftDeopt`.
            End::Deopt { .. }
                if block
                    .nodes
                    .last()
                    .is_some_and(|&last| self.graph.node(last).op == Op::SoftDeopt) => {}
            End::Deopt { .. } => return Err("an unconditional deopt".into()),
            End::Open => return Err("an open block".into()),
        }
        let kind = (self.op_counts.is_some() || self.op_ranges.is_some()).then(|| {
            match self.graph.at(id).end {
                End::Return(_) => "(end) return".into(),
                End::Branch { condition, .. } => {
                    format!("(end) branch on {}", self.taken_name(condition))
                }
                End::Goto(_) => "(end) goto".into(),
                End::Switch { .. } => "(end) switch".into(),
                End::Deopt { .. } | End::Open => "(end) other".into(),
            }
        });
        if let (Some(kind), Some(ranges)) = (&kind, &mut self.op_ranges) {
            ranges.push((ending, self.asm.at(), format!("op {kind}")));
        }
        if let (Some(kind), Some(counts)) = (kind, &mut self.op_counts) {
            // The copies into the successors' phis apart from the branches, the first is the
            // register allocator's, the second the layout's.
            let copies = std::mem::take(&mut self.copied);
            counts
                .sizes
                .push((id.0, "(end) edge copies".into(), copies / 4, u32::MAX));
            counts.spans.push((ending, ending));
            counts
                .sizes
                .push((id.0, kind, (self.asm.at() - ending - copies) / 4, u32::MAX));
            counts.spans.push((ending, self.asm.at()));
        }
        Ok(())
    }

    /// A stretch of a block's code that is no one node's, for [`OpCounts`].
    pub(super) fn count_stretch(&mut self, block: BlockId, what: &str, from: u32) {
        let to = self.asm.at();
        if let (Some(counts), true) = (&mut self.op_counts, to > from) {
            counts
                .sizes
                .push((block.0, what.into(), (to - from) / 4, u32::MAX));
            counts.spans.push((from, to));
        }
        if let (Some(ranges), true) = (&mut self.op_ranges, to > from) {
            ranges.push((from, to, format!("op {what}")));
        }
    }

    /// What one op of a block was lowered to, for [`OpCounts`].
    pub(super) fn count_op(&mut self, block: BlockId, node: NodeId, started: u32, suffix: &str) {
        let ended = self.asm.at();
        let size = (ended - started) / 4;
        if size == 0 {
            return;
        }
        if let Some(counts) = &mut self.op_counts {
            counts.sizes.push((
                block.0,
                format!("{}{suffix}", op_name(&self.graph.node(node).op)),
                size,
                node.0,
            ));
            counts.spans.push((started, ended));
        }
        if let Some(ranges) = &mut self.op_ranges {
            let name = if crate::atlas::ops_by_body() {
                format!("in #{}", self.graph.node(node).bet.0)
            } else {
                format!("op {}{suffix}", op_name(&self.graph.node(node).op))
            };
            ranges.push((started, ended, name));
        }
    }

    /// The value is a function of body `code`, else `out`. `T1` to `T4` are used.
    pub(super) fn check_code(&mut self, held: Reg, code: u32, out: Label) {
        self.asm.asr_imm(M::T1, held, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, out);
        // The data tag and the body beside it, as one word, a function of this body, or not.
        self.object_address(held, M::T4);
        self.asm.ldr(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.load64(
            M::T2,
            u64::from(contract::DATA_FUNCTION) | u64::from(code) << 32,
        );
        self.asm.cmp(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, out);
    }

    /// Under `ROCKJUMPER_JIT_OPS`, what a check or branch takes in, for its row's name.
    pub(super) fn taken_name(&self, condition: NodeId) -> String {
        let taken = |node: NodeId| self.numbering.consumer[node.0 as usize] != u32::MAX;
        let mut test = condition;
        while taken(test) && self.graph.node(test).op == Op::BoolNot {
            test = self.graph.node(test).inputs[0];
        }
        if !taken(test) {
            return "a boolean".into();
        }
        match self.graph.node(test).op {
            Op::Truthy => format!(
                "Truthy of {:?}",
                self.graph.node(self.graph.node(test).inputs[0]).ty
            ),
            ref other => op_name(other),
        }
    }

    /// A condition where it is read, a test where the reader takes it in ([`select::taken`]).
    pub(super) fn test(&mut self, node: NodeId) -> Result<Test, String> {
        if self.numbering.consumer[node.0 as usize] != u32::MAX {
            return self.make_test(node);
        }
        let boolean = self.graph.node(node).repr == Repr::Bool;
        Ok(Test::Word {
            held: self.read(node, M::T0),
            zero: false,
            boolean,
        })
    }

    /// The code of a condition, with the continuation left to the reader.
    pub(super) fn make_test(&mut self, node: NodeId) -> Result<Test, String> {
        let held = self.graph.node(node);
        match held.op {
            Op::BoolNot => Ok(self.test(held.inputs[0])?.invert()),
            Op::Truthy => self.truthy_test(node),
            Op::Int32LessThan | Op::Int32Below | Op::Int32Equal => self.int32_test(node),
            Op::WasmCompare { cond, wide } => self.wasm_compare(node, cond, wide),
            Op::WasmFloatCompare { cond, single } => self.wasm_float_compare(node, cond, single),
            Op::WasmCast {
                canonical,
                is_final,
                depth,
                nullable,
                given,
            } => self.wasm_cast_test(node, canonical, is_final, depth, nullable, given),
            Op::Float64LessThan | Op::Float64LessThanOrEqual | Op::Float64Equal => {
                let a = self.read_f(self.input(node, 0)?, M::FT0);
                // Against zero, either zero, the value alone is compared.
                if matches!(self.graph.node(self.input(node, 1)?).op, Op::Float64Constant(value) if value == 0.0)
                {
                    self.asm.fcmp_zero(a);
                } else {
                    let b = self.read_f(self.input(node, 1)?, M::FT1);
                    self.asm.fcmp(a, b);
                }
                Ok(Test::Flags(match held.op {
                    Op::Float64LessThan => Cond::FLt,
                    Op::Float64LessThanOrEqual => Cond::FLe,
                    _ => Cond::FEq,
                }))
            }
            Op::SameBits => {
                // A constant a compare takes as it is, the iteration's `DONE`, all ones but the
                // lowest, is `cmn` with two, or else made in `T1`.
                let small = |at: usize| match self.graph.node(held.inputs[at]).op {
                    Op::Constant(bits) if M::compare_immediate(bits as u32) && bits < 1 << 32 => {
                        Some((at, bits as u32, false))
                    }
                    Op::Constant(bits)
                        if M::compare_immediate(bits.wrapping_neg() as u32)
                            && bits.wrapping_neg() < 1 << 32 =>
                    {
                        Some((at, bits.wrapping_neg() as u32, true))
                    }
                    _ => None,
                };
                if let Some((at, imm, negative)) = small(1).or_else(|| small(0)) {
                    let a = self.read(self.input(node, 1 - at)?, M::T0);
                    if negative {
                        self.asm.cmn_imm(a, imm);
                    } else {
                        self.asm.cmp_imm(a, imm);
                    }
                    return Ok(Test::Flags(Cond::Eq));
                }
                let a = self.read(self.input(node, 0)?, M::T0);
                let b = self.read(self.input(node, 1)?, M::T1);
                self.asm.cmp(a, b);
                Ok(Test::Flags(Cond::Eq))
            }
            Op::IsInt32 => {
                let value = self.read(self.input(node, 0)?, M::T0);
                self.asm.asr_imm(M::T1, value, 48);
                self.cmp_tag(M::T1, TAG_INT);
                Ok(Test::Flags(Cond::Eq))
            }
            // An integer by its tag, a double where it less its truncation is zero.
            Op::IsInteger => {
                let value = self.read(self.input(node, 0)?, M::T0);
                let (boxed, done) = (self.asm.label(), self.asm.label());
                self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(value, M::T1);
                self.asm.b_cond(Cond::Hs, boxed);
                self.asm.fmov_to_d(M::FT0, value);
                self.asm.frintz(M::FT1, M::FT0);
                self.asm.fsub(M::FT0, M::FT0, M::FT1);
                self.asm.fcmp_zero(M::FT0);
                self.asm.cset_w(M::T1, Cond::FEq);
                self.asm.b(done);
                self.asm.bind(boxed);
                self.asm.asr_imm(M::T1, value, 48);
                self.cmp_tag(M::T1, TAG_INT);
                self.asm.cset_w(M::T1, Cond::Eq);
                self.asm.bind(done);
                self.asm.cmp_imm_w(M::T1, 1);
                Ok(Test::Flags(Cond::Eq))
            }
            // The witness's names id, then the subject's identity, then its layout.
            Op::ForInHolds => {
                let names = self.read(self.input(node, 0)?, M::T0);
                let subject = self.read(self.input(node, 1)?, M::T1);
                let (no, done) = (self.asm.label(), self.asm.label());
                self.asm.ldr_w(M::T2, M::JS_WORLD, World::FOR_IN);
                self.asm.cmp_w(M::T2, names);
                self.asm.b_cond(Cond::Ne, no);
                self.asm.ldr_w(M::T2, M::JS_WORLD, World::FOR_IN + 4);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(M::T3, M::T3, M::T2);
                self.asm.cmp(M::T3, subject);
                self.asm.b_cond(Cond::Ne, no);
                self.object_address(subject, M::T4);
                self.asm.ldr_w(M::T3, M::T4, contract::OBJECT_SHAPE as i32);
                self.asm.ldr_w(M::T2, M::JS_WORLD, World::FOR_IN + 8);
                self.asm.cmp_w(M::T2, M::T3);
                self.asm.b(done);
                // A difference, flags that say so.
                self.asm.bind(no);
                self.asm.movz(M::T2, 0, 0);
                self.asm.cmp_imm(M::T2, 1);
                self.asm.bind(done);
                Ok(Test::Flags(Cond::Eq))
            }
            // An object whose data word says proxy, where the tag is no object's, its compare's
            // `Ne` is the answer already.
            Op::IsProxy => {
                let value = self.read(self.input(node, 0)?, M::T0);
                let done = self.asm.label();
                self.asm.asr_imm(M::T1, value, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, done);
                self.object_address(value, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_PROXY);
                self.asm.bind(done);
                Ok(Test::Flags(Cond::Eq))
            }
            // A function, or a proxy made over one, as `typeof` tells them, one or zero.
            Op::IsCallable => {
                let value = self.read(self.input(node, 0)?, M::T0);
                let (no, yes, done) = (self.asm.label(), self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, value, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, no);
                self.object_address(value, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_FUNCTION);
                self.asm.b_cond(Cond::Eq, yes);
                self.asm.cmp_imm_w(M::T1, contract::DATA_PROXY);
                self.asm.b_cond(Cond::Ne, no);
                self.asm.ldrb(M::T1, M::T4, contract::OBJECT_FLAGS as i32);
                self.asm
                    .tbnz(M::T1, contract::OBJECT_CALLABLE_EXOTIC_BIT, yes);
                self.asm.bind(no);
                self.asm.movz(M::T1, 0, 0);
                self.asm.b(done);
                self.asm.bind(yes);
                self.asm.movz(M::T1, 1, 0);
                self.asm.bind(done);
                Ok(Test::Word {
                    held: M::T1,
                    zero: false,
                    boolean: true,
                })
            }
            Op::TypeOfIs(which) => {
                let value = self.read(self.input(node, 0)?, M::T0);
                match which {
                    // A double is below every tag and an integer's is the first above them, a
                    // number is below the singletons.
                    3 => {
                        self.asm
                            .movz(M::T1, (contract::TAG_SINGLETON >> 48) as u16, 48);
                        self.asm.cmp(value, M::T1);
                        Ok(Test::Flags(Cond::Lo))
                    }
                    // `false` and `true` are the two singletons after `null`, less `false`, one or
                    // less.
                    2 => {
                        self.asm.load64(M::T1, FALSE);
                        self.asm.sub(M::T1, value, M::T1);
                        self.asm.cmp_imm(M::T1, 1);
                        Ok(Test::Flags(Cond::Ls))
                    }
                    0 => {
                        self.asm.load64(M::T1, UNDEFINED);
                        self.asm.cmp(value, M::T1);
                        Ok(Test::Flags(Cond::Eq))
                    }
                    _ => {
                        let tag = match which {
                            4 => contract::TAG_STRING,
                            5 => contract::TAG_SYMBOL,
                            6 => contract::TAG_BIGINT,
                            other => {
                                return Err(format!(
                                    "`typeof` answers name {other} for objects, which is not a tag"
                                ));
                            }
                        };
                        self.asm.asr_imm(M::T1, value, 48);
                        self.cmp_tag(M::T1, tag);
                        Ok(Test::Flags(Cond::Eq))
                    }
                }
            }
            // An object's tag has bit 48 set. `undefined`'s and `null`'s have not.
            Op::IsNullishReference => {
                const {
                    assert!(
                        TAG_OBJECT & 1 << 48 != 0
                            && UNDEFINED & 1 << 48 == 0
                            && contract::NULL & 1 << 48 == 0,
                        "compiled code relies on the contract's `NULL`"
                    );
                };
                Ok(Test::Bit {
                    held: self.read(self.input(node, 0)?, M::T0),
                    bit: 48,
                    set: false,
                })
            }
            Op::IsNullish => {
                // `undefined` and `null` are the first two singletons, less `undefined`, one or
                // less.
                let value = self.read(self.input(node, 0)?, M::T0);
                self.asm.movz(M::T1, (UNDEFINED >> 48) as u16, 48);
                self.asm.sub(M::T1, value, M::T1);
                self.asm.cmp_imm(M::T1, 1);
                Ok(Test::Flags(Cond::Ls))
            }
            Op::ShapeIs(shape) => {
                let a = self.read(self.input(node, 0)?, M::T0);
                self.cmp_w_constant(a, shape as i32);
                Ok(Test::Flags(Cond::Eq))
            }
            // An object of the layout, then the protector's two words, the flags of the last
            // compare are the answer, a miss on the way branching past it to a compare that fails.
            Op::PlainPromise { shape, then_read } => {
                let value = self.read(self.input(node, 0)?, M::T0);
                let no = self.asm.label();
                self.asm.asr_imm(M::T1, value, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, no);
                self.object_address(value, M::T2);
                self.asm.ldr_w(M::T1, M::T2, contract::OBJECT_SHAPE as i32);
                self.cmp_w_constant(M::T1, shape as i32);
                self.asm.b_cond(Cond::Ne, no);
                if then_read {
                    // Zero where `then` is not the realm's. The word is armed with the flags
                    // below.
                    self.asm.ldr(M::T1, M::JS_WORLD, World::PROMISE_THEN);
                    self.asm.cmp_imm(M::T1, 0);
                    self.asm.b_cond(Cond::Eq, no);
                }
                self.promise_plain_flags();
                // A miss on a zero `then` is made unequal, since the world's address is never
                // zero.
                let done = self.asm.label();
                self.asm.b(done);
                self.asm.bind(no);
                self.asm.cmp_imm(M::JS_WORLD, 0);
                self.asm.bind(done);
                Ok(Test::Flags(Cond::Eq))
            }
            Op::PlainResolve {
                constructor,
                shape,
                table,
                key,
                probe,
            } => {
                let (no, settled) = (self.asm.label(), self.asm.label());
                // No compare for the realm's `Promise` the graph names, and no `then` lookup for a
                // value known to be no object.
                let (receiver, value) = (self.input(node, 0)?, self.input(node, 1)?);
                if self.graph.node(receiver).op != Op::Constant(constructor) {
                    let receiver = self.read(receiver, M::T0);
                    self.asm.load64(M::T1, constructor);
                    self.asm.cmp(receiver, M::T1);
                    self.asm.b_cond(Cond::Ne, no);
                }
                if matches!(self.graph.node(value).ty, Type::Any | Type::Object) {
                    let value = self.read(value, M::T0);
                    self.asm.asr_imm(M::T1, value, 48);
                    self.cmp_tag(M::T1, TAG_OBJECT);
                    self.asm.b_cond(Cond::Ne, settled);
                    // An object whose layout entry says `then` is absent.
                    self.object_address(value, M::T4);
                    self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                    self.names_in_layout(M::T1, no);
                    self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
                    self.asm.load32(M::T2, probe);
                    self.asm.add_w(M::T2, M::T2, M::T1);
                    self.asm
                        .and_imm_w(M::T2, M::T2, (contract::KNOWN_SIZE - 1) as u32)
                        .ok_or("the table's mask")?;
                    self.asm.load64(M::T3, table);
                    self.asm
                        .add_shifted(M::T3, M::T3, M::T2, contract::KNOWN_SHIFT);
                    self.asm.ldr(M::T2, M::T3, contract::KNOWN_KEY as i32);
                    self.asm.load64(M::T0, key);
                    self.asm.cmp(M::T2, M::T0);
                    self.asm.b_cond(Cond::Ne, no);
                    self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_SHAPE as i32);
                    self.asm.cmp_w(M::T2, M::T1);
                    self.asm.b_cond(Cond::Ne, no);
                    self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
                    self.asm
                        .tbz(M::T0, contract::KNOWN_ABSENT.trailing_zeros(), no);
                    self.asm
                        .ldr_w(M::T0, M::T3, contract::KNOWN_GENERATION as i32);
                    self.asm.ldr_w(M::T2, M::JS_WORLD, World::PROTOS);
                    self.asm.cmp_w(M::T0, M::T2);
                    self.asm.b_cond(Cond::Ne, no);
                }
                self.asm.bind(settled);
                self.asm.ldr_w(M::T1, M::JS_WORLD, World::PROMISE_SHAPE);
                self.cmp_w_constant(M::T1, shape as i32);
                self.asm.b_cond(Cond::Ne, no);
                self.promise_plain_flags();
                // A miss on the way, some of them on compares found equal, is made unequal here,
                // the world's address is never zero.
                let done = self.asm.label();
                self.asm.b(done);
                self.asm.bind(no);
                self.asm.cmp_imm(M::JS_WORLD, 0);
                self.asm.bind(done);
                Ok(Test::Flags(Cond::Eq))
            }
            Op::StrictEqual { content } => self.strict_equal_test(node, content, false),
            Op::StringLessThan { or_equal } => self.string_less_test(node, or_equal),
            Op::BigIntLessThan { or_equal } => self.bigint_less_test(node, or_equal),
            Op::SameValue => self.strict_equal_test(node, true, true),
            Op::StrictEqualCanonical { length, units } => {
                self.strict_equal_canonical_test(node, length, units)
            }
            Op::InstanceIs { known } => self.instance_test(node, known),
            Op::ReferenceEqual => self.reference_equal_test(node),
            Op::TextOrReferenceEqual => self.text_or_reference_equal_test(node),
            ref other => Err(format!("{other:?} is not a condition")),
        }
    }

    /// A boolean of a test into `into`, `cset` for flags.
    pub(super) fn set(&mut self, test: Test, into: Reg) -> Result<(), String> {
        match test {
            Test::Flags(cond) => self.asm.cset_w(into, cond),
            Test::Bit { held, bit, set } => {
                self.asm.lsr_imm(into, held, bit);
                self.asm.and_imm(into, into, 1).ok_or("and")?;
                if !set {
                    self.asm.eor_imm_w(into, into, 1).ok_or("eor")?;
                }
            }
            Test::Word {
                held,
                zero: false,
                boolean: true,
            } => {
                if into != held {
                    self.asm.mov_w(into, held);
                }
            }
            Test::Word {
                held,
                zero: true,
                boolean: true,
            } => self.asm.eor_imm_w(into, held, 1).ok_or("eor")?,
            Test::Word {
                held,
                zero,
                boolean: false,
            } => {
                self.asm.cmp_zero_w(held);
                self.asm
                    .cset_w(into, if zero { Cond::Eq } else { Cond::Ne });
            }
        }
        Ok(())
    }

    /// An integer comparison, constants as immediates, an equality with zero as `cbz`.
    pub(super) fn int32_test(&mut self, node: NodeId) -> Result<Test, String> {
        // Ordered, signed or (`Int32Below`) unsigned, or an equality.
        let (less, greater) = match self.graph.node(node).op {
            Op::Int32LessThan => (Cond::Lt, Cond::Gt),
            Op::Int32Below => (Cond::Lo, Cond::Hi),
            _ => (Cond::Eq, Cond::Eq),
        };
        let constant = |at: usize| match self.graph.node(self.graph.node(node).inputs[at]).op {
            Op::Int32Constant(value) => Some(value),
            _ => None,
        };
        let (value, constant, cond) = match (constant(0), constant(1)) {
            (_, Some(k)) => (0, Some(k), less),
            (Some(k), None) => (1, Some(k), greater),
            (None, None) => (0, None, less),
        };
        let less = less != Cond::Eq;
        let first = self.input(node, value)?;
        // A word the test takes in (`select::taken`, a loop's doorbell) is loaded here.
        let a = match self.graph.node(first).op {
            Op::WasmLoad { offset, .. }
                if self.numbering.consumer[first.0 as usize] != u32::MAX =>
            {
                let base = self.read(self.input(first, 0)?, M::T0);
                self.asm.ldr_w(M::T1, base, offset as i32);
                M::T1
            }
            _ => self.read(first, M::T0),
        };
        match constant {
            Some(0) if !less => Ok(Test::Word {
                held: a,
                zero: true,
                boolean: false,
            }),
            // Below zero, or above minus one, is the sign alone, a branch on one bit.
            Some(0) if cond == Cond::Lt => Ok(Test::Bit {
                held: a,
                bit: 31,
                set: true,
            }),
            Some(-1) if cond == Cond::Gt => Ok(Test::Bit {
                held: a,
                bit: 31,
                set: false,
            }),
            Some(k) => {
                self.cmp_w_constant(a, k);
                Ok(Test::Flags(cond))
            }
            None => {
                let b = self.read(self.input(node, 1)?, M::T1);
                self.asm.cmp_w(a, b);
                Ok(Test::Flags(cond))
            }
        }
    }

    /// The flags of `a`'s low word against `k`, immediate where it fits.
    ///
    /// A constant that does not fit is made in `T1`, or in `T3` where `a` is `T1`, so that a layout
    /// loaded into `T1` is not compared with itself.
    pub(super) fn cmp_w_constant(&mut self, a: Reg, k: i32) {
        if M::compare_immediate(k as u32) {
            self.asm.cmp_imm_w(a, k as u32);
        } else if M::compare_immediate(k.unsigned_abs()) {
            self.asm.cmn_imm_w(a, k.unsigned_abs());
        } else {
            let scratch = if a == M::T1 { M::T3 } else { M::T1 };
            self.asm.load32(scratch, k as u32);
            self.asm.cmp_w(a, scratch);
        }
    }

    /// A two-way branch, laid out so the next arm is fallen into.
    ///
    /// Copies on a jumped edge go out of line for a forward branch, in line for a back edge.
    pub(super) fn branch(
        &mut self,
        id: BlockId,
        test: Test,
        then_to: BlockId,
        else_to: BlockId,
        next: Option<BlockId>,
    ) {
        let (fall, jump, jump_when) = if next == Some(self.landing(then_to)) {
            (then_to, else_to, false)
        } else {
            (else_to, then_to, true)
        };
        if self.edge_moves(id, jump).is_empty() {
            let label = self.jump_label(jump);
            self.branch_when(test, jump_when, label);
        } else if self.position[jump.0 as usize] <= self.position[id.0 as usize] {
            let round = self.asm.label();
            self.branch_when(test, !jump_when, round);
            self.edge(id, jump);
            let label = self.jump_label(jump);
            self.asm.b(label);
            self.asm.bind(round);
        } else {
            let landing = self.asm.label();
            self.branch_when(test, jump_when, landing);
            self.landings.push((landing, id, jump));
        }
        self.edge(id, fall);
        if Some(self.landing(fall)) != next {
            let label = self.jump_label(fall);
            self.asm.b(label);
        }
    }

    /// The block code falling into `to` runs, past any jump-only blocks.
    pub(super) fn landing(&self, to: BlockId) -> BlockId {
        let mut at = to;
        while self.passed[at.0 as usize] {
            let End::Goto(on) = self.graph.at(at).end else {
                break;
            };
            at = on;
        }
        at
    }

    /// A jump through a table, one unsigned compare sending everything outside to the default.
    ///
    /// A target wanting copies gets one landing however many cases lead to it.
    pub(super) fn switch(
        &mut self,
        id: BlockId,
        value: NodeId,
        base: i32,
        cases: &[BlockId],
        default: BlockId,
    ) {
        let held = self.read(value, M::T0);
        match base {
            0 => self.asm.mov_w(M::T0, held),
            1..=4095 => self.asm.sub_imm_w(M::T0, held, base as u32),
            -4095..=-1 => self.asm.add_imm_w(M::T0, held, base.unsigned_abs()),
            _ => {
                self.asm.load32(M::T1, base as u32);
                self.asm.sub_w(M::T0, held, M::T1);
            }
        }
        let count = cases.len() as u32;
        if count < 4096 {
            self.asm.cmp_imm_w(M::T0, count);
        } else {
            self.asm.load32(M::T1, count);
            self.asm.cmp_w(M::T0, M::T1);
        }
        let mut reached: BTreeMap<BlockId, Label> = BTreeMap::new();
        let mut label_for = |lowering: &mut Self, to: BlockId| -> Label {
            if let Some(&label) = reached.get(&to) {
                return label;
            }
            let label = if lowering.edge_moves(id, to).is_empty() {
                lowering.jump_label(to)
            } else {
                let landing = lowering.asm.label();
                lowering.landings.push((landing, id, to));
                landing
            };
            reached.insert(to, label);
            label
        };
        let outside = label_for(self, default);
        self.asm.b_cond(Cond::Hs, outside);
        let table = self.asm.label();
        self.asm.jump_through(M::T0, M::T1, table);
        let targets: Vec<Label> = cases.iter().map(|&to| label_for(self, to)).collect();
        self.tables.push((table, targets));
    }

    /// Lays out the rare half of an operation ([`Cold`]).
    pub(super) fn cold(&mut self, cold: Cold) {
        let (kind, free) = match &cold {
            Cold::Truthy { .. } => ("(cold) Truthy", (M::T1, M::T3)),
            Cold::TableKind { .. } => ("(cold) table kind", (M::T2, M::T4)),
            Cold::Answer { .. } => ("(cold) table answer", (M::T0, M::T2)),
            Cold::Read { .. } => ("(cold) engine read", (M::T1, M::T2)),
            Cold::StrictEqual { .. } => ("(cold) strict equality", (M::T0, M::T1)),
            Cold::Forward { .. } => ("(cold) key's twin", (M::T0, M::T3)),
            Cold::Truncate { .. } => ("(cold) truncation", (M::T1, M::T2)),
            Cold::ConstructAnswer { .. } => ("(cold) construct answer", (M::T1, M::T2)),
            Cold::WasmCall { .. } => ("(cold) wasm call", (M::T0, M::T1)),
            Cold::WasmCallIndirect { .. } => ("(cold) wasm call_indirect", (M::T0, M::T1)),
            Cold::WasmRefill { .. } => ("(cold) wasm refill", (M::T0, M::T1)),
            Cold::WasmBarrierOld { .. } => ("(cold) wasm old cell written", (M::T0, M::T1)),
            Cold::TaggedElement { .. } => ("(cold) tagged element", (M::T3, M::T0)),
            Cold::HoleNan { .. } => ("(cold) hole", (M::T3, M::T0)),
            Cold::FewArguments { .. } => ("(cold) few arguments", (M::T0, M::T3)),
            Cold::CanonicalNan { .. } => ("(cold) canonical NaN", (M::T0, M::T3)),
            Cold::RunFlags { .. } => ("(cold) run flags", (M::T2, M::T3)),
            Cold::AdmitKind { .. } => ("(cold) kind widened", (M::T2, M::T3)),
        };
        let entry = match &cold {
            Cold::Truthy { slow, .. } => *slow,
            Cold::TableKind { primitive, .. } => *primitive,
            Cold::Answer { other, .. } => *other,
            Cold::Read { slow, .. } => *slow,
            Cold::StrictEqual { differ, .. } => *differ,
            Cold::Forward { retry, .. } => *retry,
            Cold::Truncate { double, .. } => *double,
            Cold::ConstructAnswer { construct, .. } => *construct,
            Cold::WasmCall { slow, .. } | Cold::WasmCallIndirect { slow, .. } => *slow,
            Cold::WasmRefill { refill, .. } => *refill,
            Cold::WasmBarrierOld { old, .. } => *old,
            Cold::TaggedElement { tagged, .. } => *tagged,
            Cold::HoleNan { nan, .. } => *nan,
            Cold::FewArguments { few, .. } => *few,
            Cold::CanonicalNan { nan, .. } => *nan,
            Cold::RunFlags { flagged, .. } => *flagged,
            Cold::AdmitKind { widen, .. } => *widen,
        };
        let counted = self.op_counts.as_ref().map(|counts| {
            let index =
                counts.runs.len() as u32 - 3 * self.graph.nodes.len() as u32 + self.cold_counted;
            (
                index,
                std::ptr::from_ref(&counts.runs[index as usize]) as u64,
            )
        });
        if let Some((_, run)) = counted {
            // Bound here, ahead of the half, its own `bind` is then a second label at one place.
            self.asm.bind(entry);
            let (address, count) = free;
            self.asm.load64(address, run);
            self.asm.ldr(count, address, 0);
            self.asm.add_imm(count, count, 1);
            self.asm.str(count, address, 0);
            self.cold_counted += 1;
        }
        let started = self.asm.at();
        self.cold_half(cold, counted.is_none());
        if let (Some((index, _)), Some(counts)) = (counted, &mut self.op_counts) {
            counts
                .sizes
                .push((index, kind.into(), (self.asm.at() - started) / 4, u32::MAX));
            counts.spans.push((started, self.asm.at()));
        }
        if let Some(ranges) = &mut self.op_ranges {
            ranges.push((started, self.asm.at(), format!("op {kind}")));
        }
    }

    /// The half itself. `bind` says whether its entry is still to be bound here.
    pub(super) fn cold_half(&mut self, cold: Cold, bind: bool) {
        match cold {
            Cold::WasmCall {
                slow,
                join,
                call,
                index,
                words,
            } => self.wasm_call_slow(slow, join, call, index, words, bind),
            Cold::WasmCallIndirect {
                slow,
                cross,
                join,
                call,
                table,
                canonical,
                words,
            } => {
                // The graph was lowered once already, with the same inputs, it cannot fail here.
                self.wasm_call_indirect_slow(
                    slow, cross, join, call, table, canonical, words, bind,
                )
                .expect("a call lowered once");
            }
            Cold::WasmRefill {
                refill,
                back,
                room,
                record,
                run,
            } => self.wasm_refill(refill, back, room, record, run, bind),
            Cold::WasmBarrierOld { old, done } => self.wasm_barrier_old(old, done, bind),
            Cold::RunFlags { flagged, grow, out } => {
                if bind {
                    self.asm.bind(flagged);
                }
                self.asm
                    .tbnz(M::T0, contract::ELEMENTS_CAPACITY_SHIFT + 31, grow);
                self.asm.tbnz(
                    M::T0,
                    contract::ELEMENTS_CAPACITY_SHIFT + contract::ELEMENTS_SHARED.trailing_zeros(),
                    grow,
                );
                self.asm.b(out);
            }
            Cold::AdmitKind { widen, back, input } => {
                if bind {
                    self.asm.bind(widen);
                }
                let value = self.read(input, M::T3);
                self.admit_kind_or(input, value, M::T4, M::T1, M::T0, None)
                    .expect("a kind admitted once");
                self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.ldr(M::T0, M::T1, contract::ELEMENTS_LENGTH);
                self.asm.b(back);
            }
            Cold::CanonicalNan { nan, back, node } => {
                if bind {
                    self.asm.bind(nan);
                }
                let inputs = self.graph.node(node).inputs.clone();
                self.asm.load64(M::T0, CANONICAL_NAN);
                self.asm.fmov_to_d(M::FT0, M::T0);
                let run = self.read(inputs[0], M::T1);
                self.store_double(M::FT0, run, inputs[1]);
                self.asm.b(back);
            }
            Cold::FewArguments { few, back, run } => {
                if bind {
                    self.asm.bind(few);
                }
                for (node, index) in run {
                    // Each where it stands, its place and the count's are those of its own node.
                    self.at = self.numbering.at[node.0 as usize];
                    let count = self.read(self.graph.node(node).inputs[0], M::T1);
                    let into = self.destination(node, M::T0);
                    // The compare before the answer's register is written, which may be the
                    // count's. The constant writes no flag. An argument the caller did not pass is
                    // not read at all, its place past what the caller's frame holds.
                    let passed = self.asm.label();
                    let done = self.asm.label();
                    self.asm.cmp_imm_w(count, index);
                    self.asm.b_cond(Cond::Hi, passed);
                    self.asm.load64(into, UNDEFINED);
                    self.asm.b(done);
                    self.asm.bind(passed);
                    self.asm.ldr(into, M::FP, abi::frame::argument(index));
                    self.asm.bind(done);
                    self.write(node, into);
                }
                self.asm.b(back);
            }
            Cold::HoleNan {
                nan,
                back,
                held,
                hole,
            } => {
                if bind {
                    self.asm.bind(nan);
                }
                self.asm.fmov_from_d(M::T0, held);
                self.asm.load64(M::T3, contract::HOLE_NAN);
                self.asm.cmp(M::T0, M::T3);
                self.asm.b_cond(Cond::Eq, hole);
                self.asm.b(back);
            }
            Cold::TaggedElement {
                tagged,
                back,
                elements,
                index,
                into,
                hole,
            } => {
                if bind {
                    self.asm.bind(tagged);
                }
                self.load_element(M::T0, elements, index);
                if let Some(hole) = hole {
                    self.asm.load64(M::T3, EMPTY_BITS);
                    self.asm.cmp(M::T0, M::T3);
                    self.asm.b_cond(Cond::Eq, hole);
                }
                // An integer converted. Any other number is its double's bits, below every tag.
                let integer = self.asm.label();
                self.asm.asr_imm(M::T3, M::T0, 48);
                self.cmp_tag(M::T3, TAG_INT);
                self.asm.b_cond(Cond::Eq, integer);
                self.asm.fmov_to_d(into, M::T0);
                self.asm.b(back);
                self.asm.bind(integer);
                self.asm.scvtf_w(into, M::T0);
                self.asm.b(back);
            }
            Cold::Truncate {
                double,
                back,
                bits,
                into,
                exit,
                exact,
                oddballs,
            } => {
                if bind {
                    self.asm.bind(double);
                }
                if let Some(exit) = exit {
                    self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                    self.asm.cmp(bits, M::T1);
                    if oddballs {
                        // The four singletons one after another, `true` last, anything past them
                        // leaves.
                        let number = self.asm.label();
                        self.asm.b_cond(Cond::Lo, number);
                        self.asm.load64(M::T1, UNDEFINED);
                        self.asm.sub(M::T1, bits, M::T1);
                        self.asm.cmp_imm(M::T1, 3);
                        self.asm.b_cond(Cond::Hi, exit);
                        self.asm.cset_w(into, Cond::Eq);
                        self.asm.b(back);
                        self.asm.bind(number);
                    } else {
                        self.asm.b_cond(Cond::Hs, exit);
                    }
                }
                self.asm.fmov_to_d(M::FT0, bits);
                match exit {
                    // A whole number below 2^bits truncates and comes back as the same double.
                    Some(exit) if let Some(bits) = exact => {
                        self.asm.fcvtzs_x(M::T1, M::FT0);
                        self.asm.scvtf_x(M::FT1, M::T1);
                        self.asm.fcmp(M::FT0, M::FT1);
                        self.asm.b_cond(Cond::FNe, exit);
                        self.asm.load64(M::T2, 1 << bits);
                        self.asm.add(M::T2, M::T1, M::T2);
                        self.asm.load64(M::T3, 1 << (bits + 1));
                        self.asm.cmp(M::T2, M::T3);
                        self.asm.b_cond(Cond::Hs, exit);
                        self.asm.mov_w(into, M::T1);
                    }
                    _ => self.asm.to_int32(into, M::FT0, [M::T1, M::T2, M::T3]),
                }
                self.asm.b(back);
            }
            Cold::ConstructAnswer {
                construct,
                back,
                answer,
                receiver,
                into,
            } => {
                if bind {
                    self.asm.bind(construct);
                }
                self.asm.asr_imm(M::T1, answer, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.csel(into, answer, receiver, Cond::Eq);
                self.asm.b(back);
            }
            // A key that stands for its canonical twin is asked again as the twin.
            Cold::Forward {
                retry,
                probe,
                slow,
                twin,
            } => {
                if bind {
                    self.asm.bind(retry);
                }
                self.asm.lsr_imm(M::T0, M::T2, 32);
                self.asm
                    .cmp_imm_w(M::T0, (contract::KNOWN_NAME_KIND >> 32) as u32);
                self.asm.b_cond(Cond::Ne, slow);
                self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_HASHES);
                self.asm.mov_w(M::T0, M::T2);
                self.asm.ldr_w_granule(M::T3, M::T3, M::T0);
                self.asm
                    .lsr_imm(M::T0, M::T3, abi::FORWARD.trailing_zeros());
                // Neither canonical nor forwarded, a string not yet asked for its twin.
                let fresh = self.asm.label();
                self.asm.cbz_w(M::T0, fresh);
                self.asm.cmp_imm_w(M::T0, 1);
                self.asm.b_cond(Cond::Ne, slow);
                self.asm
                    .and_imm_w(M::T3, M::T3, abi::TWIN)
                    .expect("thirty ones are a mask");
                self.asm.load64(M::T0, contract::KNOWN_NAME_KIND);
                self.asm.orr(M::T2, M::T3, M::T0);
                self.asm.b(probe);
                // One that starts with a digit may spell an index, which no entry names, and goes
                // to the engine unasked. An empty one goes there too, its units are not read.
                self.asm.bind(fresh);
                self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_LENGTHS);
                self.asm.mov_w(M::T0, M::T2);
                self.asm.ldr_w_granule(M::T3, M::T3, M::T0);
                self.asm.cbz_w(M::T3, slow);
                self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_UNITS);
                self.asm.ldr_indexed(M::T3, M::T3, M::T0);
                self.asm.cmp_imm(M::T3, 0);
                self.asm.b_cond(Cond::Eq, twin);
                self.asm.tbnz(M::T3, 63, twin);
                self.asm.ldrb(M::T0, M::T3, 0);
                self.asm.sub_imm_w(M::T0, M::T0, u32::from(b'0'));
                self.asm.cmp_imm_w(M::T0, 9);
                self.asm.b_cond(Cond::Ls, slow);
                self.asm.b(twin);
            }
            Cold::Truthy { slow, back, held } => {
                // What comes back is `Hs` for true, as the common half's compare leaves it.
                let (other, as_double, yes, set, bigint) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                if bind {
                    self.asm.bind(slow);
                }
                // An integer first, falling through, the other kind a condition meets often.
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_INT);
                self.asm.b_cond(Cond::Ne, other);
                self.asm.cmp_imm_w(held, 1);
                self.asm.b(back);
                self.asm.bind(other);
                self.asm.movz(M::T3, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(held, M::T3);
                self.asm.b_cond(Cond::Lo, as_double);
                self.cmp_tag(M::T1, contract::TAG_SYMBOL);
                self.asm.b_cond(Cond::Eq, yes);
                // A string is true where it has a unit, a bigint where its header is nonzero.
                self.cmp_tag(M::T1, contract::TAG_STRING);
                self.asm.b_cond(Cond::Ne, bigint);
                // The tag in `T1` is done with on either way from here.
                self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_LENGTHS);
                self.asm.ldr_w_handle(M::T1, M::T1, held, M::T3);
                self.asm.cmp_imm_w(M::T1, 1);
                self.asm.b(back);
                self.asm.bind(bigint);
                self.asm.ldr(M::T1, M::JS_WORLD, World::BIGINTS);
                self.asm
                    .add_uxtw(M::T1, M::T1, held, contract::HANDLE_SHIFT);
                self.asm.ldr(M::T1, M::T1, 0);
                self.asm.cmp_imm_w(M::T1, 1);
                self.asm.b(back);
                self.asm.bind(as_double);
                self.asm.fmov_to_d(M::FT0, held);
                self.asm.fabs(M::FT0, M::FT0);
                self.asm.fcmp_zero(M::FT0);
                self.asm.cset_w(M::T3, Cond::FGt);
                self.asm.b(set);
                self.asm.bind(yes);
                self.asm.load32(M::T3, 1);
                self.asm.bind(set);
                self.asm.cmp_imm_w(M::T3, 1);
                self.asm.b(back);
            }
            Cold::TableKind {
                primitive,
                known,
                slow,
            } => {
                if bind {
                    self.asm.bind(primitive);
                }
                self.table_kind(known, slow);
            }
            Cold::Answer {
                other,
                into,
                slow,
                done,
                node,
                receiver,
            } => {
                if bind {
                    self.asm.bind(other);
                }
                self.known_answer(into, slow, done, node, receiver);
            }
            Cold::StrictEqual {
                differ,
                back,
                a,
                b,
                content,
                same_value,
            } => {
                if bind {
                    self.asm.bind(differ);
                }
                self.strict_equal_differ(a, b, content, same_value, back);
            }
            Cold::Read {
                slow,
                done,
                into,
                node,
                read,
            } => {
                // A throw from the read lands where one from the node would, its `try`, or out.
                self.current = Some(node);
                if bind {
                    self.asm.bind(slow);
                }
                self.note_position(node);
                let address = match read {
                    Read::Named { code, cache } => {
                        self.asm.mov(M::ARG[3], M::T5);
                        self.asm.load64(M::ARG[1], u64::from(code));
                        self.asm.load64(M::ARG[2], u64::from(cache));
                        self.runtime.get_named
                    }
                    Read::Keyed {
                        code,
                        at,
                        key,
                        receiver,
                    } => {
                        // The object out of `T5` into the first argument, then the receiver before
                        // the key.
                        self.asm.mov(M::ARG[0], M::T5);
                        if let Some(receiver) = receiver {
                            let held = self.read(receiver, M::ARG[5]);
                            if held != M::ARG[5] {
                                self.asm.mov(M::ARG[5], held);
                            }
                        }
                        let key = self.read(key, M::ARG[4]);
                        if key != M::ARG[4] {
                            self.asm.mov(M::ARG[4], key);
                        }
                        self.asm.mov(M::ARG[3], M::ARG[0]);
                        self.asm.load64(M::ARG[1], u64::from(code));
                        self.asm.load64(M::ARG[2], u64::from(at));
                        if receiver.is_some() {
                            self.runtime.get_element_with
                        } else {
                            self.runtime.get_element
                        }
                    }
                };
                self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
                self.call_address(address);
                self.unless_threw();
                self.asm.mov(into, M::RET);
                self.asm.b(done);
                self.current = None;
            }
        }
    }

    /// A branch to `to` where the test comes out `when`.
    pub(super) fn branch_when(&mut self, test: Test, when: bool, to: Label) {
        match if when { test } else { test.invert() } {
            Test::Flags(cond) => self.asm.b_cond(cond, to),
            Test::Bit {
                held,
                bit,
                set: true,
            } => self.asm.tbnz(held, bit, to),
            Test::Bit {
                held,
                bit,
                set: false,
            } => self.asm.tbz(held, bit, to),
            Test::Word {
                held, zero: false, ..
            } => self.asm.cbnz_w(held, to),
            Test::Word {
                held, zero: true, ..
            } => self.asm.cbz_w(held, to),
        }
    }

    /// Where a jump to `to` may go instead, past jump-only blocks.
    pub(super) fn jump_label(&mut self, to: BlockId) -> Label {
        let mut at = to;
        for _ in 0..self.graph.blocks.len() {
            let block = self.graph.at(at);
            let End::Goto(on) = block.end else { break };
            // A block that is only a jump on can still hold the allocator's moves, a split at its
            // entry or its end, and jumping past it would skip them.
            let (entry, end) = (
                self.numbering.entry[at.0 as usize],
                self.numbering.end[at.0 as usize],
            );
            let moves_inside = entry != u32::MAX
                && (!self.alloc.gap(entry).is_empty() || !self.alloc.gap(end).is_empty());
            if !block.phis.is_empty()
                || !block.nodes.is_empty()
                || on == at
                || moves_inside
                || !self.edge_moves(at, on).is_empty()
            {
                break;
            }
            at = on;
        }
        self.label_of(at)
    }

    /// Where the block jumps once `node` is done, where that is all it still does.
    pub(super) fn jump_after(&mut self, node: NodeId) -> Option<Label> {
        let (id, next) = self.around;
        let block = self.graph.at(id);
        let End::Goto(to) = block.end else {
            return None;
        };
        let last = block
            .nodes
            .iter()
            .rev()
            .find(|held| self.numbering.at[held.0 as usize] != u32::MAX);
        if last != Some(&node)
            || Some(self.landing(to)) == next
            || !self.alloc.gap(self.numbering.end[id.0 as usize]).is_empty()
            || !self.edge_moves(id, to).is_empty()
        {
            return None;
        }
        Some(self.jump_label(to))
    }

    /// Whether the block at `at` is left out as only a jump.
    pub(super) fn passed_over(&self, at: usize) -> bool {
        let id = self.order[at];
        let block = self.graph.at(id);
        let End::Goto(on) = block.end else {
            return false;
        };
        let (entry, end) = (
            self.numbering.entry[id.0 as usize],
            self.numbering.end[id.0 as usize],
        );
        id != BlockId(0)
            && on != id
            && block.phis.is_empty()
            && block.nodes.is_empty()
            && (entry == u32::MAX
                || (self.alloc.gap(entry).is_empty() && self.alloc.gap(end).is_empty()))
            && self.edge_moves(id, on).is_empty()
            && !self.graph.entries.iter().any(|&(_, entered)| entered == id)
            && !block
                .predecessors
                .iter()
                .any(|from| self.position[from.0 as usize] >= at as u32)
    }

    /// The allocator's moves on the edge from `from` into `to`, phis included.
    pub(super) fn edge_moves(&self, from: BlockId, to: BlockId) -> Vec<Move> {
        self.alloc.edge(
            self.graph,
            &self.numbering,
            self.live.live_in(to.0 as usize),
            from,
            to,
        )
    }

    /// The moves on the edge from `from` into `to`, as one parallel move.
    pub(super) fn edge(&mut self, from: BlockId, to: BlockId) {
        let started = self.asm.at();
        let moves = self.edge_moves(from, to);
        self.parallel(moves);
        self.copied += self.asm.at() - started;
    }

    /// The moves in the gap before the instruction being lowered.
    pub(super) fn gap_moves(&mut self) {
        let moves = self.alloc.gap(self.at).to_vec();
        if !moves.is_empty() {
            self.parallel(moves);
        }
    }

    /// One parallel move, made one move at a time, the unread destinations first.
    ///
    /// A cycle parks one source in `T0` or `FT0`. A frame word to a frame word goes through `T1`.
    pub(super) fn parallel(&mut self, mut pending: Vec<Move>) {
        while !pending.is_empty() {
            let ready = pending.iter().position(|one| {
                !pending
                    .iter()
                    .any(|other| other != one && other.from == Source::At(one.to))
            });
            let Some(index) = ready else {
                let Source::At(held) = pending[0].from else {
                    unreachable!("a constant is read by no move")
                };
                let parked = if pending[0].float {
                    Loc::FReg(M::FT0)
                } else {
                    Loc::Reg(M::T0)
                };
                self.one_move(Move {
                    from: Source::At(held),
                    to: parked,
                    float: pending[0].float,
                    vector: pending[0].vector,
                    node: pending[0].read,
                    read: pending[0].read,
                });
                for one in &mut pending {
                    if one.from == Source::At(held) {
                        one.from = Source::At(parked);
                    }
                }
                continue;
            };
            let one = pending.remove(index);
            self.one_move(one);
        }
    }

    pub(super) fn one_move(&mut self, one: Move) {
        // A vector moves whole, sixteen bytes, through `FT1` from one frame slot to another.
        if one.vector {
            match (one.from, one.to) {
                (Source::At(Loc::FReg(from)), Loc::FReg(to)) => self.asm.vmov(to, from),
                (Source::At(Loc::FReg(from)), Loc::Slot(to)) => self.asm.str_q(from, M::SP, to),
                (Source::At(Loc::Slot(from)), Loc::FReg(to)) => self.asm.ldr_q(to, M::SP, from),
                (Source::At(Loc::Slot(from)), Loc::Slot(to)) => {
                    self.asm.ldr_q(M::FT1, M::SP, from);
                    self.asm.str_q(M::FT1, M::SP, to);
                }
                _ => unreachable!(
                    "a vector is in a float register or a frame slot, and no constant moves"
                ),
            }
            return;
        }
        match (one.from, one.to) {
            (Source::At(Loc::Reg(from)), Loc::Reg(to)) => self.asm.mov(to, from),
            (Source::At(Loc::Reg(from)), Loc::FReg(to)) => self.asm.fmov_to_d(to, from),
            (Source::At(Loc::Reg(from)), Loc::Slot(to)) => self.asm.str(from, M::SP, to),
            (Source::At(Loc::FReg(from)), Loc::FReg(to)) => self.asm.fmov_d(to, from),
            (Source::At(Loc::FReg(from)), Loc::Reg(to)) => self.asm.fmov_from_d(to, from),
            (Source::At(Loc::FReg(from)), Loc::Slot(to)) => self.asm.str_d(from, M::SP, to),
            (Source::At(Loc::Slot(from)), Loc::Reg(to)) => self.asm.ldr(to, M::SP, from),
            (Source::At(Loc::Slot(from)), Loc::FReg(to)) => self.asm.ldr_d(to, M::SP, from),
            (Source::At(Loc::Slot(from)), Loc::Slot(to)) => {
                self.asm.ldr(M::T1, M::SP, from);
                self.asm.str(M::T1, M::SP, to);
            }
            (Source::Bits(bits) | Source::Double(bits), Loc::Reg(to)) => self.asm.load64(to, bits),
            (Source::Bits(bits) | Source::Double(bits), Loc::FReg(to)) => {
                self.asm.double_constant(to, bits, M::T1);
            }
            (Source::Bits(bits) | Source::Double(bits), Loc::Slot(to)) => {
                self.asm.load64(M::T1, bits);
                self.asm.str(M::T1, M::SP, to);
            }
        }
    }

    pub(super) fn input(&self, node: NodeId, which: usize) -> Result<NodeId, String> {
        self.graph
            .node(node)
            .inputs
            .get(which)
            .copied()
            .ok_or_else(|| format!("{:?} without input {which}", self.graph.node(node).op))
    }

    /// Slot `slot` of the object at `address` into `into`, from record or spilled run.
    ///
    /// The run has every slot the checked layout counts, so its count is not asked.
    pub(super) fn field(
        &mut self,
        address: Reg,
        slot: u32,
        capacity: contract::Capacity,
        into: Reg,
    ) {
        match contract::slot_place(slot, capacity) {
            SlotPlace::Record(offset) => self.asm.ldr(into, address, offset),
            SlotPlace::Spilled { index, .. } => {
                self.asm.ldr(M::T1, address, capacity.spilled_at() as i32);
                self.asm.ldr(into, M::T1, (index * 8) as i32);
            }
        }
    }

    /// An async generator's request queue, made with it so its first ask is the code's.
    ///
    /// A window without room leaves the generator without one, for the engine's ask.
    pub(super) fn request_queue(&mut self) {
        let none = self.asm.label();
        let granules = 1 + contract::ASYNC_REQUEST;
        let window = contract::window_of(granules);
        self.asm.ldr(M::T4, M::JS_WORLD, World::RUNS);
        self.asm
            .ldr_w(M::T1, M::T4, contract::window_cursor(window));
        self.asm.ldr_w(M::T2, M::T4, contract::window_limit(window));
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_imm_w(M::T2, granules);
        self.asm.b_cond(Cond::Lo, none);
        self.asm.add_imm_w(M::T2, M::T1, granules);
        self.asm
            .str_w(M::T2, M::T4, contract::window_cursor(window));
        self.asm
            .add_uxtw(M::T4, M::T4, M::T1, contract::HANDLE_SHIFT);
        // Its header, no request yet, room for one.
        self.asm
            .load64(M::T2, u64::from(contract::ASYNC_REQUEST) << 32);
        self.asm.str(M::T2, M::T4, 0);
        self.asm.add_imm(M::T4, M::T4, 8);
        self.asm.str(M::T4, M::T5, contract::GENERATOR_QUEUE);
        self.asm.bind(none);
    }

    /// A first spill made in line (`Outline::Spill`), `room` slots from the runs' window.
    ///
    /// It runs before the call's registers are kept, so it works in `T0`, `T1` and `T3` alone.
    pub(super) fn first_spill(&mut self, room: u32, spilled: i32, back: Label) {
        let slow = self.asm.label();
        self.asm.cbnz(M::T1, slow);
        let window = contract::window_of(1 + room);
        self.asm.ldr(M::T0, M::JS_WORLD, World::RUNS);
        self.asm
            .ldr_w(M::T1, M::T0, contract::window_cursor(window));
        self.asm.ldr_w(M::T3, M::T0, contract::window_limit(window));
        self.asm.sub_w(M::T3, M::T3, M::T1);
        self.asm.cmp_imm_w(M::T3, 1 + room);
        self.asm.b_cond(Cond::Lo, slow);
        self.asm.add_imm_w(M::T3, M::T1, 1 + room);
        self.asm
            .str_w(M::T3, M::T0, contract::window_cursor(window));
        self.asm
            .add_uxtw(M::T0, M::T0, M::T1, contract::HANDLE_SHIFT);
        self.asm.load64(M::T3, u64::from(room));
        self.asm.str(M::T3, M::T0, 0);
        self.asm.add_imm(M::T0, M::T0, 8);
        self.asm.load64(M::T3, UNDEFINED);
        for at in 0..room {
            self.asm.str(M::T3, M::T0, 8 * at as i32);
        }
        self.asm.str(M::T0, M::T4, spilled);
        self.asm.b(back);
        self.asm.bind(slow);
    }

    /// The spilled run of the object at `address` into `run`, leaving for `out` without room.
    pub(super) fn spilled_run(
        &mut self,
        address: Reg,
        capacity: contract::Capacity,
        run: Reg,
        count: Reg,
        index: u32,
        out: Label,
    ) {
        debug_assert!(run != count, "the count would be loaded over the run");
        self.asm.ldr(run, address, capacity.spilled_at() as i32);
        self.asm.ldr(count, run, contract::RUN_LENGTH);
        self.asm.cmp_imm(count, index);
        self.asm.b_cond(Cond::Ls, out);
    }

    /// Where the record at `address` counts its run and slots from, for either record form.
    pub(super) fn record_base(&mut self, address: Reg, into: Reg) {
        debug_assert!(into != address, "the form is read from the address");
        self.asm.ldrb(into, address, contract::OBJECT_FORM as i32);
        self.asm
            .and_imm_w(into, into, 1 << contract::OBJECT_COMPACT_BIT)
            .expect("one bit");
        self.asm.sub(into, address, into);
    }

    /// The slot numbered `slot` of the object at `address`, `miss` past its run.
    pub(super) fn slot_numbered(&mut self, address: Reg, slot: Reg, into: Reg, miss: Label) {
        let (spilled, done) = (self.asm.label(), self.asm.label());
        debug_assert!(
            into != M::T0 && into != slot && into != address,
            "the capacity, the run and its count need their own registers"
        );
        self.record_base(address, M::T0);
        self.asm
            .ldrb(into, address, contract::OBJECT_CAPACITY as i32);
        self.asm.cmp_w(slot, into);
        self.asm.b_cond(Cond::Hs, spilled);
        self.asm.add_shifted(into, M::T0, slot, 3);
        self.asm.ldr(into, into, contract::OBJECT_INLINE as i32);
        self.asm.b(done);
        self.asm.bind(spilled);
        self.asm.sub_w(slot, slot, into);
        self.asm.ldr(M::T0, M::T0, contract::OBJECT_SPILLED as i32);
        self.asm.ldr(into, M::T0, contract::RUN_LENGTH);
        self.asm.cmp(slot, into);
        self.asm.b_cond(Cond::Hs, miss);
        self.asm.add_shifted(into, M::T0, slot, 3);
        self.asm.ldr(into, into, 0);
        self.asm.bind(done);
    }

    /// A scope id in the low word, tagged as a scope.
    pub(super) fn tag_scope(&mut self, into: Reg) {
        if self.asm.orr_imm(into, into, contract::TAG_SCOPE).is_none() {
            self.asm.movz(M::T1, (contract::TAG_SCOPE >> 48) as u16, 48);
            self.asm.orr(into, into, M::T1);
        }
    }

    /// The write barrier for the cell whose handle is in `T5`, after a store.
    ///
    /// An old marked cell gets its written bit out of line. `T2` to `T4` are used.
    pub(super) fn barrier(&mut self, cage: Cage, value: NodeId) {
        self.barrier_of(cage, value, M::T5);
    }

    /// [`Lowering::barrier`] for an object whose handle is in `handle`.
    pub(super) fn barrier_of(&mut self, cage: Cage, value: NodeId, handle: Reg) {
        if !self.holds_no_reference(value) {
            self.note_written_of(cage, handle, None);
        }
    }

    /// [`Lowering::barrier_of`] for a store of `held` alone, which may let the value through.
    pub(super) fn barrier_of_value(&mut self, cage: Cage, value: NodeId, held: Reg, handle: Reg) {
        if !self.holds_no_reference(value) {
            let held = self.asks_of_value(value).then_some(held);
            self.note_written_of(cage, handle, held);
        }
    }

    /// Whether the cold half asks of the value.
    pub(super) fn asks_of_value(&self, value: NodeId) -> bool {
        self.graph.node(value).ty != Type::String
            && !self
                .current
                .is_some_and(|node| self.written_again.contains(&node))
            && !crate::opt::knobs::knobs().skips("old-values")
    }

    /// The objects whose every own slot the stores right after them write.
    ///
    /// Nothing between can collect or read them, so they need no filler.
    pub(super) fn stored_whole(&self, nodes: &[NodeId]) -> Vec<NodeId> {
        let mut whole = Vec::new();
        for (at, &node) in nodes.iter().enumerate() {
            let (slots, capacity) = match self.graph.node(node).op {
                Op::NewObject { capacity, .. } => (u32::from(capacity.slots()), Some(capacity)),
                // A scope's variables, which an inlined call's parameters are stored into as it is
                // made.
                Op::NewScope { count, .. } => (count, None),
                _ => continue,
            };
            if slots == 0 || slots > 64 {
                continue;
            }
            let mut written = 0u64;
            for &next in &nodes[at + 1..] {
                let held = self.graph.node(next);
                match held.op {
                    Op::StoreField {
                        slot,
                        capacity: theirs,
                    } if held.inputs.first() == Some(&node)
                        && Some(theirs) == capacity
                        && slot < slots =>
                    {
                        written |= 1 << slot;
                    }
                    Op::StoreScopeVar { index }
                        if held.inputs.first() == Some(&node)
                            && capacity.is_none()
                            && index < slots =>
                    {
                        written |= 1 << index;
                    }
                    // The record's address, which a store of a field takes as its input, is an add.
                    // A scope's values, which a store of a variable takes, are too.
                    Op::ObjectAddress if held.inputs.first() == Some(&node) => {}
                    Op::ScopeValues { known: 0 } if held.inputs.first() == Some(&node) => {}
                    Op::Constant(_)
                    | Op::Int32Constant(_)
                    | Op::Int64Constant(_)
                    | Op::Float32Constant(_)
                    | Op::Float64Constant(_) => {}
                    _ => break,
                }
            }
            if written == 1u64.checked_shl(slots).map_or(u64::MAX, |bit| bit - 1) {
                whole.push(node);
            }
        }
        whole
    }

    /// The stores a later barriered store into the same object follows, with no collection between.
    pub(super) fn stores_written_again(&self, nodes: &[NodeId]) -> Vec<NodeId> {
        let (mut written_after, mut again) = (Vec::new(), Vec::new());
        for &node in nodes.iter().rev() {
            if Self::may_collect(&self.graph.node(node).op) {
                written_after.clear();
            } else if let Some(object) = self.barrier_written(node) {
                if written_after.contains(&object) {
                    again.push(node);
                } else {
                    written_after.push(object);
                }
            }
        }
        again
    }

    /// The object a store writes through a barrier.
    pub(super) fn barrier_written(&self, node: NodeId) -> Option<NodeId> {
        let held = self.graph.node(node);
        let object = Self::object_written(&held.op, &held.inputs)?;
        let field = matches!(held.op, Op::StoreField { .. } | Op::StorePolymorphic { .. });
        (!field || !self.holds_no_reference(*held.inputs.get(1)?)).then_some(object)
    }

    /// The cage's written map into `T4`, `T3` used.
    pub(super) fn map_base(&mut self, cage: Cage) -> Reg {
        match cage {
            Cage::Objects => M::JS_OBJECTS,
            Cage::Scopes => {
                self.asm.ldr(M::T1, M::JS_WORLD, World::SCOPES);
                M::T1
            }
        }
    }

    /// A barrier's cold half, setting the written bit and the block's byte.
    pub(super) fn barrier_cold(
        &mut self,
        old: Label,
        back: Label,
        cage: Cage,
        handle: Reg,
        value: Option<Reg>,
    ) {
        self.asm.bind(old);
        let base = self.map_base(cage);
        if let Some(value) = value {
            // Already remembered, so a cell written over and over is asked of its value at most
            // once per collection.
            self.asm
                .branch_if_bit_at(base, contract::CAGE_WRITTEN as u32, handle, back);
            self.let_value_through(value, back);
        }
        self.asm.mark_written_at(base, handle);
        self.asm.b(back);
    }

    /// The cold half's test of the value written into an old cell.
    ///
    /// A number, or a marked old object outside a cycle where no major in part counts on the
    /// written bits, needs no remembering (`engine::cycle`).
    pub(super) fn let_value_through(&mut self, value: Reg, back: Label) {
        let remember = self.asm.label();
        // The tag's place from the base, zero for `TAG_BASE`, one for an integer, three for an
        // object. A double is below the base, and far past seven unsigned.
        self.asm.asr_imm(M::T3, value, 48);
        self.asm
            .add_imm(M::T3, M::T3, (0x1_0000 - (TAG_BASE >> 48)) as u32);
        self.asm.cmp_imm(M::T3, 8);
        self.asm.b_cond(Cond::Hs, back);
        self.asm.cmp_imm(M::T3, ((TAG_INT - TAG_BASE) >> 48) as u32);
        self.asm.b_cond(Cond::Eq, back);
        self.asm
            .cmp_imm(M::T3, ((TAG_OBJECT - TAG_BASE) >> 48) as u32);
        self.asm.b_cond(Cond::Ne, remember);
        // The cycling word and the keeping word after it, read as one.
        self.asm.ldr(M::T3, M::JS_OBJECTS, contract::CAGE_CYCLING);
        self.asm.cbnz(M::T3, remember);
        // The handle is the value's low word, which is all the bit's test reads of it.
        self.asm
            .branch_if_bit_at(M::JS_OBJECTS, contract::CAGE_MARKS as u32, value, back);
        self.asm.bind(remember);
    }

    /// Whether a value held as a value is always a tagged integer.
    pub(super) fn holds_int32(&self, value: NodeId) -> bool {
        let node = self.graph.node(value);
        node.ty == Type::Int32 || matches!(node.op, Op::TagInt32 | Op::Int32Constant(_))
    }

    /// Whether a value can never be a reference to a cell.
    pub(super) fn holds_no_reference(&self, value: NodeId) -> bool {
        let node = self.graph.node(value);
        matches!(
            node.ty,
            Type::Int32 | Type::Number | Type::Bool | Type::Undefined | Type::Null | Type::Never
        ) || matches!(node.repr, Repr::Int32 | Repr::Float64 | Repr::Bool)
            || matches!(
                node.op,
                Op::TagInt32
                    | Op::TagFloat64
                    | Op::TagFloat64Bits
                    | Op::TagBool
                    | Op::Int32Constant(_)
                    | Op::Float64Constant(_)
            )
            || matches!(node.op, Op::Constant(bits) if bits < TAG_OBJECT)
    }

    pub(super) fn note_written(&mut self, cage: Cage) {
        self.note_written_of(cage, M::T5, None);
    }

    /// The barrier for the object whose handle is in `handle`.
    pub(super) fn note_written_of(&mut self, cage: Cage, handle: Reg, value: Option<Reg>) {
        if self.writes_fresh() {
            return;
        }
        self.emit_barrier(cage, handle, value);
        // Once per object between collection points, unless a barrier let an old value through.
        if value.is_none()
            && !crate::opt::knobs::knobs().skips("barrier-once")
            && let Some(object) = self.written_object()
        {
            self.fresh.push(object);
        }
    }

    /// The barrier's code, the mark test inline and the written bit out of line.
    pub(super) fn emit_barrier(&mut self, cage: Cage, handle: Reg, value: Option<Reg>) {
        debug_assert!(
            !M::MAP_TEMPS.contains(&handle),
            "the barrier's own registers"
        );
        debug_assert!(
            value.is_none_or(|value| !M::MAP_TEMPS.contains(&value)),
            "the barrier's own registers"
        );
        debug_assert!(
            matches!(cage, Cage::Objects) || (handle != M::T1 && value.is_none()),
            "a scope's cage has its base in `T1`"
        );
        let (old, back) = (self.asm.label(), self.asm.label());
        let base = self.map_base(cage);
        self.asm
            .branch_if_bit_at(base, contract::CAGE_MARKS as u32, handle, old);
        self.asm.bind(back);
        self.writes.push((old, back, cage, handle, value));
    }

    /// The object the node being lowered writes, where a store's first input.
    pub(super) fn written_object(&self) -> Option<NodeId> {
        let held = self.graph.node(self.current?);
        Self::object_written(&held.op, &held.inputs)
    }

    /// The object a store of `op` writes, its first input.
    pub(super) fn object_written(op: &Op, inputs: &[NodeId]) -> Option<NodeId> {
        matches!(
            op,
            Op::AddField { .. }
                | Op::StoreField { .. }
                | Op::StorePolymorphic { .. }
                | Op::StoreElement { .. }
                | Op::StoreElementAppend { .. }
                | Op::ArrayPush { .. }
                | Op::AppendLiteral
                | Op::StoreScopeVar { .. }
        )
        .then(|| inputs.first().copied())
        .flatten()
    }

    /// Whether the node writes an object [`Lowering::fresh`] holds.
    pub(super) fn writes_fresh(&self) -> bool {
        self.written_object()
            .is_some_and(|object| self.fresh.contains(&object))
    }

    /// What is fresh where a block begins, what every lowered predecessor left.
    pub(super) fn fresh_on_entry(&self, id: BlockId) -> Vec<NodeId> {
        let mut predecessors = self.graph.at(id).predecessors.iter();
        let Some(first) = predecessors.next() else {
            return Vec::new();
        };
        let Some(mut held) = self.fresh_at_end[first.0 as usize].clone() else {
            return Vec::new();
        };
        for predecessor in predecessors {
            let Some(theirs) = &self.fresh_at_end[predecessor.0 as usize] else {
                return Vec::new();
            };
            held.retain(|node| theirs.contains(node));
        }
        held
    }

    /// What a lowered node leaves of [`Lowering::filling`].
    pub(super) fn keep_filling(&mut self, node: NodeId) {
        let Some(filling) = self.filling else { return };
        let held = self.graph.node(node);
        if node == filling.array
            || matches!(held.op, Op::AppendLiteral | Op::StoreElementAppend { .. })
                && held.inputs.first() == Some(&filling.array)
        {
            return;
        }
        let effects = crate::opt::effects::Effects::of(&held.op);
        if effects.calls
            || effects.allocates
            || effects.interrupts
            || effects.writes_elements
            || effects.writes_numbers
            || effects.moves_runs
        {
            self.filling = None;
        }
    }

    /// The literal an [`Op::AppendLiteral`] fills, where the element fits as it was made.
    ///
    /// Also an [`Op::StoreElementAppend`] at the literal's length.
    pub(super) fn fills_literal(&self, id: NodeId) -> Option<Filling> {
        let filling = self.filling?;
        let node = self.graph.node(id);
        if node.inputs.first() != Some(&filling.array) || filling.length >= filling.capacity {
            return None;
        }
        let by_index = matches!(node.op, Op::StoreElementAppend { .. });
        if by_index
            && !matches!(self.graph.node(*node.inputs.get(1)?).op, Op::Int32Constant(at) if at as u32 == filling.length)
        {
            return None;
        }
        let value = *node.inputs.get(1 + usize::from(by_index))?;
        let held = self.graph.node(value);
        let fits = match u32::from(filling.kind) {
            contract::ELEMENTS_PACKED_DOUBLE => {
                held.ty.is_number() || matches!(held.repr, Repr::Int32 | Repr::Float64)
            }
            contract::ELEMENTS_PACKED_SMI => self.holds_int32(value) && held.repr == Repr::Tagged,
            contract::ELEMENTS_PACKED => {
                held.repr == Repr::Tagged
                    && !matches!(held.op, Op::Constant(bits) if bits == EMPTY_BITS)
            }
            _ => false,
        };
        fits.then_some(filling)
    }

    /// An element of the literal being filled, stored at its length.
    pub(super) fn fill_literal(&mut self, id: NodeId, filling: Filling) -> Result<(), String> {
        // `a[i] = v` asks the prototypes first, which a literal's own elements never do.
        let by_index = matches!(self.graph.node(id).op, Op::StoreElementAppend { .. });
        if by_index {
            let out = self.exit(id)?;
            self.no_elements_or(out);
        }
        let input = self.input(id, 1 + usize::from(by_index))?;
        let at = filling.length as i32 * 8;
        if u32::from(filling.kind) == contract::ELEMENTS_PACKED_DOUBLE {
            // `double_of` may use `T2` and `T3`, the run is read after it.
            self.double_of(input, M::FT0, None, (M::T2, M::T3))?;
            let array = self.read(self.input(id, 0)?, M::T5);
            self.object_address(array, M::T4);
            self.asm.ldr(M::T2, M::T4, contract::OBJECT_ELEMENTS as i32);
            self.asm.str_d(M::FT0, M::T2, at);
        } else {
            let array = self.read(self.input(id, 0)?, M::T5);
            if array != M::T5 {
                self.asm.mov(M::T5, array);
            }
            let value = self.read(input, M::T0);
            self.object_address(M::T5, M::T4);
            self.asm.ldr(M::T2, M::T4, contract::OBJECT_ELEMENTS as i32);
            self.asm.str(value, M::T2, at);
            self.barrier(Cage::Objects, input);
        }
        let length = filling.length + 1;
        self.asm.load32(M::T3, length);
        self.asm.str_w(M::T3, M::T2, contract::ELEMENTS_LENGTH);
        self.asm
            .str_w(M::T3, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.filling = Some(Filling { length, ..filling });
        Ok(())
    }

    /// What a lowered node does to [`Lowering::fresh`].
    pub(super) fn keep_fresh(&mut self, node: NodeId) {
        let op = &self.graph.node(node).op;
        if Self::may_collect(op) {
            self.fresh.clear();
        }
        if Self::makes_fresh(op) {
            self.fresh.push(node);
        }
    }

    /// An op whose object is taken from an allocation window.
    pub(super) fn makes_fresh(op: &Op) -> bool {
        matches!(
            op,
            Op::NewObject { .. }
                | Op::NewPromise { .. }
                | Op::NewArray { .. }
                | Op::NewSharedArray { .. }
                | Op::NewArrayOfLength { .. }
                | Op::RestArray { .. }
                | Op::CloneArray { .. }
                | Op::NewClosure { .. }
                | Op::NewScope { .. }
        )
    }

    /// Whether a collection can happen in `op`.
    pub(super) fn may_collect(op: &Op) -> bool {
        let effects = crate::opt::effects::Effects::of(op);
        Self::makes_fresh(op)
            || effects.calls
            || effects.interrupts
            || (effects.allocates && !matches!(op, Op::AddField { .. } | Op::AppendLiteral))
    }

    /// The base of a cage, into `into`.
    pub(super) fn cage_base(&mut self, cage: Cage, into: Reg) {
        match cage {
            Cage::Objects => self.asm.mov(into, M::JS_OBJECTS),
            Cage::Scopes => self.asm.ldr(into, M::JS_WORLD, World::SCOPES),
        }
    }

    /// The promise protector's two words compared ([`World::promise_plain_at`]).
    pub(super) fn promise_plain_flags(&mut self) {
        self.asm.ldr(M::T1, M::JS_WORLD, World::WATCH_SETTLED);
        self.asm.ldr_w(M::T1, M::T1, 0);
        self.asm.ldr_w(M::T2, M::JS_WORLD, World::PROMISE_PLAIN_AT);
        self.asm.cmp_w(M::T1, M::T2);
    }

    /// An object of a layout with `capacity` slots from the cage's hole, written whole.
    ///
    /// Its handle in `T1` and its address in `T4`. The hole is refilled out of line where full.
    pub(super) fn take_from_window(
        &mut self,
        shape: u32,
        capacity: contract::Capacity,
        filler: u64,
    ) {
        self.take_from_window_filled(shape, capacity, Some(filler));
    }

    /// [`Lowering::take_from_window`] with no filler, for a record written whole at once.
    pub(super) fn take_from_window_filled(
        &mut self,
        shape: u32,
        capacity: contract::Capacity,
        filler: Option<u64>,
    ) {
        let (refill, back) = (self.asm.label(), self.asm.label());
        self.asm.bind(back);
        self.room(
            refill,
            back,
            capacity.granules(),
            contract::window_of_record(capacity),
        );
        self.take_blank_at_cursor(shape, capacity, filler, None);
    }

    /// The window of a cell of `granules` into `window`, the size's own or window zero.
    pub(super) fn window_of_sized(&mut self, granules: Reg, base: Reg, window: Reg) {
        self.asm.zero(M::T2);
        self.asm.cmp_imm_w(granules, contract::WINDOW_CLASSES);
        self.asm.csel(M::T2, granules, M::T2, Cond::Ls);
        self.asm
            .add_shifted(window, base, M::T2, contract::WINDOW_BYTES.trailing_zeros());
    }

    /// Leaves for `refill` where window `window` has no room for `granules`.
    pub(super) fn room(&mut self, refill: Label, back: Label, granules: u32, window: u32) {
        self.asm
            .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
        self.asm
            .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(window));
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_imm_w(M::T2, granules);
        self.asm.b_cond(Cond::Lo, refill);
        self.outlines.push((
            refill,
            back,
            Outline::Refill(granules, window),
            self.current,
            self.at,
        ));
    }

    /// A literal's constants into the run at `T5`, small steps made by adds.
    pub(super) fn literal_constants(&mut self, values: &[u64]) {
        let turns = [M::T2, M::T3];
        for (at, &bits) in values.iter().enumerate() {
            let into = turns[at % 2];
            match at
                .checked_sub(1)
                .map(|before| (turns[before % 2], values[before]))
            {
                Some((held, before)) if bits >= before && bits - before < 1 << 12 => {
                    self.asm.add_imm(into, held, (bits - before) as u32);
                }
                _ => self.asm.load64(into, bits),
            }
            let offset = 8 + 8 * at as i32;
            if at % 2 == 1 {
                self.asm.stp_wide(M::T2, M::T3, M::T5, offset - 8);
            } else if at + 1 == values.len() {
                self.asm.str(M::T2, M::T5, offset);
            }
        }
    }

    /// [`Lowering::take_blank`] of a layout and creation record read as the code runs.
    pub(super) fn take_blank_sized(&mut self) {
        let (fill, filled) = (self.asm.label(), self.asm.label());
        self.asm
            .ldrb(M::T2, M::T3, contract::CREATION_GRANULES as i32);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm.add_w(M::T2, M::T1, M::T2);
        self.asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
        self.object_address(M::T1, M::T4);
        self.asm.ldr_w(M::T2, M::T3, contract::CREATION_HEAD as i32);
        self.asm.lsl_imm(M::T2, M::T2, 32);
        self.asm.orr(M::T2, M::T2, M::T0);
        self.asm.str(M::T2, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.ldr(M::T2, M::JS_WORLD, World::EMPTY_ELEMENTS);
        self.asm.str(M::T2, M::T4, contract::OBJECT_ELEMENTS as i32);
        // Ordinary with no host class, and a full record's payload zero, a compact one's run is
        // written over the payload's word next.
        self.asm.zero(M::T2);
        self.asm
            .stp_wide(M::T2, M::T2, M::T4, contract::OBJECT_DATA as i32);
        self.record_base(M::T4, M::T0);
        self.asm.ldr(M::T2, M::JS_WORLD, World::EMPTY_VALUES);
        self.asm.str(M::T2, M::T0, contract::OBJECT_SPILLED as i32);
        self.asm.ldrb(
            M::T3,
            M::T3,
            (contract::CREATION_HEAD + contract::OBJECT_CAPACITY - contract::OBJECT_FORM) as i32,
        );
        self.asm.load64(M::T2, UNDEFINED);
        self.asm
            .add_imm(M::T0, M::T0, contract::OBJECT_INLINE as u32);
        self.asm.bind(fill);
        self.asm.cbz_w(M::T3, filled);
        self.asm.str(M::T2, M::T0, 0);
        self.asm.add_imm(M::T0, M::T0, 8);
        self.asm.sub_imm_w(M::T3, M::T3, 1);
        self.asm.b(fill);
        self.asm.bind(filled);
    }

    /// The elements kind at `address` widened for `input`'s value.
    ///
    /// Where `convert` is given, a widening smi run goes there instead ([`Convert::Of`]).
    pub(super) fn admit_kind_or(
        &mut self,
        input: NodeId,
        value: Reg,
        address: Reg,
        first: Reg,
        second: Reg,
        convert: Option<Label>,
    ) -> Result<(), String> {
        let done = self.asm.label();
        self.admit_kind_to(input, value, address, first, second, convert, done)?;
        self.asm.bind(done);
        Ok(())
    }

    /// [`Lowering::admit_kind_or`], on to `done` once admitted, the caller binding it.
    ///
    /// The end falls through, admitted too.
    #[expect(
        clippy::too_many_arguments,
        reason = "the registers the caller holds the store in"
    )]
    pub(super) fn admit_kind_to(
        &mut self,
        input: NodeId,
        value: Reg,
        address: Reg,
        first: Reg,
        second: Reg,
        convert: Option<Label>,
        done: Label,
    ) -> Result<(), String> {
        if self.holds_int32(input) {
            return Ok(());
        }
        debug_assert!(
            ![first, second].contains(&value) && ![first, second].contains(&address),
            "the kind's scratch is the value or the record"
        );
        let other = (self.graph.node(input).ty != Type::Number).then(|| self.asm.label());
        // A run of values takes anything, and is asked first.
        if other.is_some() {
            self.asm
                .ldrb(first, address, contract::OBJECT_ELEMENTS_KIND as i32);
            self.asm.cmp_imm_w(first, contract::ELEMENTS_PACKED);
            self.asm.b_cond(Cond::Hs, done);
        }
        // An integer goes into any run as it is, the run widening for a number.
        self.asm.asr_imm(first, value, 48);
        self.cmp_tag(first, TAG_INT);
        self.asm.b_cond(Cond::Eq, done);
        self.asm
            .ldrb(first, address, contract::OBJECT_ELEMENTS_KIND as i32);
        if let Some(other) = other {
            self.asm.movz(second, (TAG_BASE >> 48) as u16, 48);
            self.asm.cmp(value, second);
            self.asm.b_cond(Cond::Hs, other);
        }
        if let Some(convert) = convert {
            // A word into a smi run makes it numbers held as values, by its kind byte alone.
            self.asm.cmp_imm_w(first, contract::ELEMENTS_PACKED_NUMBER);
            self.asm.b_cond(Cond::Hs, done);
            self.asm.fmov_to_d(M::FT0, value);
            self.asm.fsub(M::FT1, M::FT0, M::FT0);
            self.asm.fcmp(M::FT1, M::FT1);
            self.asm.b_cond(Cond::Unordered, convert);
            self.asm.frintz(M::FT1, M::FT0);
            self.asm.fcmp(M::FT0, M::FT1);
            self.asm.b_cond(Cond::FNe, convert);
            self.asm.lsl_imm(second, value, 1);
            self.asm.cmp_imm(second, 0);
            self.asm.b_cond(Cond::Eq, convert);
        }
        self.widen_to_numbers(address, first, done);
        if let Some(other) = other {
            self.asm.b(done);
            // Anything else, a smi or number kind, a value one was answered above, becomes a value
            // one.
            self.asm.bind(other);
            self.asm
                .and_imm_w(first, first, contract::ELEMENTS_HOLEY_BIT)
                .ok_or("the kind's holey bit")?;
            self.asm.add_imm_w(first, first, contract::ELEMENTS_PACKED);
            self.asm
                .strb(first, address, contract::OBJECT_ELEMENTS_KIND as i32);
        }
        Ok(())
    }

    /// A number admitted, a smi kind made numbers held as values.
    pub(super) fn widen_to_numbers(&mut self, address: Reg, kind: Reg, done: Label) {
        self.asm.cmp_imm_w(kind, contract::ELEMENTS_PACKED_NUMBER);
        self.asm.b_cond(Cond::Hs, done);
        self.asm.add_imm_w(
            kind,
            kind,
            contract::ELEMENTS_PACKED_NUMBER - contract::ELEMENTS_PACKED_SMI,
        );
        self.asm
            .strb(kind, address, contract::OBJECT_ELEMENTS_KIND as i32);
    }

    /// The record at the cursor, taken and written whole as a fresh object.
    pub(super) fn take_blank(&mut self, shape: u32, capacity: contract::Capacity, filler: u64) {
        let window = contract::window_of_record(capacity);
        self.asm
            .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
        self.take_blank_at_cursor(shape, capacity, Some(filler), None);
    }

    /// [`Lowering::take_blank`] of an array with its run, length and kind.
    pub(super) fn take_array(
        &mut self,
        shape: u32,
        capacity: contract::Capacity,
        run: Reg,
        kind: u8,
        length: u64,
    ) {
        let window = contract::window_of_record(capacity);
        self.asm
            .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
        self.take_blank_at_cursor(shape, capacity, Some(UNDEFINED), Some((run, kind, length)));
    }

    /// [`Lowering::take_blank`] with the cursor already in `T1`.
    pub(super) fn take_blank_at_cursor(
        &mut self,
        shape: u32,
        capacity: contract::Capacity,
        filler: Option<u64>,
        array: Option<(Reg, u8, u64)>,
    ) {
        let window = contract::window_of_record(capacity);
        self.asm.add_imm_w(M::T2, M::T1, capacity.granules());
        self.asm
            .str_w(M::T2, M::JS_OBJECTS, contract::window_cursor(window));
        self.object_address(M::T1, M::T4);
        // The record's words a pair at a time. `T2` and `T3` only.
        let kind = array.map_or(0, |(_, kind, _)| {
            u64::from(kind) << (8 * contract::OBJECT_ELEMENTS_KIND)
        });
        self.asm.load64(M::T2, capacity.head_word(shape) | kind);
        if let Some((run, _, length)) = array {
            self.asm
                .stp_wide(M::T2, run, M::T4, contract::OBJECT_SHAPE as i32);
            self.asm
                .load64(M::T2, u64::from(contract::DATA_ARRAY) | length << 32);
        } else {
            self.asm.ldr(M::T3, M::JS_WORLD, World::EMPTY_ELEMENTS);
            self.asm
                .stp_wide(M::T2, M::T3, M::T4, contract::OBJECT_SHAPE as i32);
            self.asm.zero(M::T2);
        }
        // Ordinary and no host class, or an array of its length, a full record's payload zero
        // too, a compact one has none. Then the spilled run, the empty one.
        self.asm.ldr(M::T3, M::JS_WORLD, World::EMPTY_VALUES);
        if capacity.is_compact() {
            self.asm
                .stp_wide(M::T2, M::T3, M::T4, contract::OBJECT_DATA as i32);
        } else {
            self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
            self.asm.zero(M::T2);
            self.asm
                .stp_wide(M::T2, M::T3, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        }
        let (slots, inline) = (u32::from(capacity.slots()), capacity.inline_at());
        let Some(filler) = filler.filter(|_| slots > 0) else {
            return;
        };
        self.asm.load64(M::T2, filler);
        let pairs = slots / 2;
        if pairs <= 8 {
            for pair in 0..pairs {
                self.asm
                    .stp_wide(M::T2, M::T2, M::T4, (inline + 16 * pair as usize) as i32);
            }
        } else {
            // A big record's slots in a loop rather than a store per pair, the pointer walks them.
            let again = self.asm.label();
            self.asm.add_imm(M::T3, M::T4, inline as u32);
            self.asm.movz(M::T1, pairs as u16, 0);
            self.asm.bind(again);
            self.asm.stp_wide(M::T2, M::T2, M::T3, 0);
            self.asm.add_imm(M::T3, M::T3, 16);
            self.asm.sub_imm_w(M::T1, M::T1, 1);
            self.asm.cbnz_w(M::T1, again);
            self.asm
                .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
            self.asm.sub_imm_w(M::T1, M::T1, capacity.granules());
        }
        if slots % 2 == 1 {
            self.asm
                .str(M::T2, M::T4, (inline + 8 * (slots as usize - 1)) as i32);
        }
    }

    /// [`Op::NewScope`], a scope from the scopes' hole.
    ///
    /// Its registry entry and room are made out of line first, so nothing is taken half made.
    pub(super) fn new_scope(
        &mut self,
        id: NodeId,
        count: u32,
        variable_environment: bool,
        info: u64,
        registered: u64,
        (code, index): (u32, u32),
    ) -> Result<(), String> {
        let granules = contract::SCOPE_HEAD_GRANULES + count;
        let (register, refill, back) = (self.asm.label(), self.asm.label(), self.asm.label());
        self.asm.bind(back);
        // The registry entry, `u32::MAX` for none.
        self.asm.load64(M::T3, registered);
        self.asm.ldr_w(M::T3, M::T3, 0);
        self.asm.cmn_imm_w(M::T3, 1);
        self.asm.b_cond(Cond::Eq, register);
        self.outlines.push((
            register,
            back,
            Outline::RegisterScope(code, index),
            self.current,
            self.at,
        ));
        // Room in the hole, the cursor and the limit at the cage's base, as the objects' are.
        self.cage_base(Cage::Scopes, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_imm_w(M::T2, granules);
        self.asm.b_cond(Cond::Lo, refill);
        self.outlines.push((
            refill,
            back,
            Outline::RefillScopes(granules),
            self.current,
            self.at,
        ));
        // Taken, the handle in `T1`, the cell's address in `T4`.
        self.asm.add_imm_w(M::T2, M::T1, granules);
        self.asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
        self.asm
            .add_uxtw(M::T4, M::T4, M::T1, contract::HANDLE_SHIFT);
        // The parent, the low word of a tagged scope is its id, and the count, which is how big the
        // cell is to a walk of its hole.
        let parent = self.read(self.input(id, 0)?, M::T0);
        self.asm.str_w(parent, M::T4, contract::SCOPE_PARENT as i32);
        let counted = count
            | if variable_environment {
                contract::SCOPE_VARIABLE_ENVIRONMENT
            } else {
                0
            };
        self.asm.load32(M::T0, counted);
        self.asm.str_w(M::T0, M::T4, contract::SCOPE_COUNT as i32);
        // No `with` object, and the registry entry.
        self.asm.str_w(M::T3, M::T4, contract::SCOPE_INFO_ID as i32);
        self.asm.load32(M::T2, u32::MAX);
        self.asm.str_w(M::T2, M::T4, contract::SCOPE_OBJECT as i32);
        // The description, and no rare part.
        self.asm.load64(M::T2, info);
        self.asm.zero(M::T3);
        self.asm
            .stp_wide(M::T2, M::T3, M::T4, contract::SCOPE_INFO as i32);
        // Every variable in its dead zone, unless the stores right after write every one.
        if count > 0 && !self.stored_whole.contains(&id) {
            self.asm.load64(M::T2, EMPTY_BITS);
            for pair in 0..count / 2 {
                self.asm.stp_wide(
                    M::T2,
                    M::T2,
                    M::T4,
                    (contract::SCOPE_VALUES + 16 * pair as usize) as i32,
                );
            }
            if count % 2 == 1 {
                self.asm.str(
                    M::T2,
                    M::T4,
                    (contract::SCOPE_VALUES + 8 * (count as usize - 1)) as i32,
                );
            }
        }
        let into = self.destination(id, M::T0);
        self.asm.mov_w(into, M::T1);
        self.tag_scope(into);
        self.write(id, into);
        Ok(())
    }

    /// The address of the scope whose handle is in `scope`, into `into`.
    pub(super) fn scope_address(&mut self, scope: Reg, into: Reg) {
        debug_assert!(scope != into, "the base would be loaded over the handle");
        self.asm.ldr(into, M::JS_WORLD, World::SCOPES);
        self.asm.add_uxtw(into, into, scope, contract::HANDLE_SHIFT);
    }

    /// The address of the side-table window of the object at `object`. `T1` is used.
    pub(super) fn window_address(&mut self, object: Reg, into: Reg) {
        self.asm
            .ldr_w(M::T1, object, contract::OBJECT_DATA_WORD as i32);
        self.asm.ldr(into, M::JS_WORLD, World::WINDOWS);
        self.asm
            .add_shifted(into, into, M::T1, contract::WINDOW_SIZE.trailing_zeros());
    }

    /// The record of the scope a node names, into `into`.
    pub(super) fn scope_record(&mut self, scope: NodeId, into: Reg) {
        if let Op::Constant(bits) = self.graph.node(scope).op
            && let Some(id) = crate::layout::scope_of(bits)
        {
            let record = self.runtime.scopes as u64 + (u64::from(id) << contract::HANDLE_SHIFT);
            self.asm.load64(into, record);
            return;
        }
        let held = self.read(scope, M::T0);
        self.scope_address(held, into);
    }

    /// A collection iterator at entry `entry`, the object's data tag and flags kept.
    pub(super) fn place_iterator(&mut self, object: Reg, entry: Reg) {
        let place = 32 + contract::ITERATOR_ENTRY_SHIFT;
        self.asm.ldr(M::T1, object, contract::OBJECT_DATA as i32);
        self.asm.lsl_imm(M::T1, M::T1, 64 - place);
        self.asm.lsr_imm(M::T1, M::T1, 64 - place);
        self.asm.lsl_imm(entry, entry, place);
        self.asm.orr(M::T1, M::T1, entry);
        self.asm.str(M::T1, object, contract::OBJECT_DATA as i32);
    }

    /// Where the record a record operation reads is, given or made into `T4`.
    pub(super) fn record_address(&mut self, id: NodeId, arity: usize) -> Result<Reg, String> {
        self.record_address_in(id, arity, M::T4)
    }

    /// [`Lowering::record_address`] into a chosen register where none holds it.
    pub(super) fn record_address_in(
        &mut self,
        id: NodeId,
        arity: usize,
        scratch: Reg,
    ) -> Result<Reg, String> {
        if let Some(&address) = self.graph.node(id).inputs.get(arity) {
            return Ok(self.read(address, scratch));
        }
        let held = self.read(self.input(id, 0)?, M::T0);
        self.object_address(held, scratch);
        Ok(scratch)
    }

    /// The address of the object whose id a tagged value holds, into `into`. `T3` is used.
    pub(super) fn object_address(&mut self, value: Reg, into: Reg) {
        self.asm
            .add_uxtw(into, M::JS_OBJECTS, value, contract::HANDLE_SHIFT);
    }

    /// Whether a double's NaN, if any, is already the engine's canonical one.
    ///
    /// [`Machine::MAKES_CANONICAL_NAN`]: crate::native::machine::Machine::MAKES_CANONICAL_NAN
    pub(super) fn nan_canonical(&self, node: NodeId) -> bool {
        self.canonical_nans
            .get_or_init(|| self.canonical_nans_of_graph())[node.0 as usize]
    }

    /// [`Lowering::nan_canonical`] for every node at once, to a fixpoint.
    pub(super) fn canonical_nans_of_graph(&self) -> Vec<bool> {
        let nodes = &self.graph.nodes;
        let derived = |op: &Op| {
            matches!(
                op,
                Op::Float64Add
                    | Op::Float64Sub
                    | Op::Float64Mul
                    | Op::Float64Div
                    | Op::Float64Sqrt
                    | Op::Float64Abs
                    | Op::Float64Floor
                    | Op::Float64Ceil
                    | Op::Float64Trunc
                    | Op::Float64Min
                    | Op::Float64Max
            )
        };
        let mut canonical: Vec<bool> = nodes
            .iter()
            .map(|node| match node.op {
                Op::Float64Constant(value) => !value.is_nan() || value.to_bits() == CANONICAL_NAN,
                // A double run's words hold no NaN but the canonical one, and the hole's, where a
                // read takes it as it is ([`Hole::Nan`]), a product of it is that NaN on Arm.
                Op::Int32ToFloat64
                | Op::Uint32ToFloat64
                | Op::UntagToFloat64
                | Op::NumberOrOddballToFloat64 { .. }
                | Op::LoadDoubleElement {
                    hole: Hole::Never | Hole::Leaves,
                    ..
                }
                | Op::Phi => true,
                ref op if derived(op) => M::MAKES_CANONICAL_NAN,
                _ => false,
            })
            .collect();
        loop {
            let mut changed = false;
            for (at, node) in nodes.iter().enumerate() {
                if canonical[at]
                    && (derived(&node.op) || node.op == Op::Phi)
                    && node.inputs.iter().any(|input| !canonical[input.0 as usize])
                {
                    canonical[at] = false;
                    changed = true;
                }
            }
            if !changed {
                return canonical;
            }
        }
    }

    /// An operation whose shifted side is taken in, `h ^ (h >>> 10)` one `eor`.
    pub(super) fn shifted_int(&mut self, id: NodeId, op: &Op) -> Result<bool, String> {
        for which in [1usize, 0] {
            let input = self.input(id, which)?;
            if self.numbering.consumer[input.0 as usize] == u32::MAX {
                continue;
            }
            let shift = match self.graph.node(input).op {
                Op::Int32Shl => crate::opt::graph::WasmInt::Shl,
                Op::Int32Shr => crate::opt::graph::WasmInt::ShrS,
                Op::Int32ShrLogical => crate::opt::graph::WasmInt::ShrU,
                _ => continue,
            };
            let Op::Int32Constant(amount) = self.graph.node(self.input(input, 1)?).op else {
                return Err("a shift taken in by no constant".into());
            };
            let operation = match op {
                Op::Int32AddWrapped => crate::opt::graph::WasmInt::Add,
                Op::Int32SubWrapped => crate::opt::graph::WasmInt::Sub,
                Op::Int32And => crate::opt::graph::WasmInt::And,
                Op::Int32Or => crate::opt::graph::WasmInt::Or,
                _ => crate::opt::graph::WasmInt::Xor,
            };
            let other = self.read(self.input(id, 1 - which)?, M::T0);
            let shifted = self.read(self.input(input, 0)?, M::T1);
            let into = self.destination(id, M::T0);
            if !self.asm.wasm_int_shifted(
                operation,
                false,
                into,
                other,
                shifted,
                shift,
                amount as u32,
            ) {
                return Err(format!("no shifted form of {op:?} on this machine"));
            }
            self.write(id, into);
            return Ok(true);
        }
        Ok(false)
    }

    /// An integer operation with a constant side in immediate form, where the machine has one.
    pub(super) fn immediate_int(&mut self, id: NodeId, op: &Op) -> Result<bool, String> {
        let (left, right) = (self.input(id, 0)?, self.input(id, 1)?);
        let constant = |input: NodeId| match self.graph.node(input).op {
            Op::Int32Constant(value) => Some(value),
            _ => None,
        };
        let (operand, value) = match (constant(right), constant(left)) {
            (Some(value), _) => (left, value),
            (None, Some(value)) if *op != Op::Int32SubWrapped => (right, value),
            _ => return Ok(false),
        };
        // `x ^ -1` a `mvn`, `x * 2^n` a shift, `x * (2^n + 1)` an add of `x` shifted.
        let bits = u64::from(value as u32);
        let shortcut = match op {
            Op::Int32Xor if bits == 0xffff_ffff => Some(crate::opt::graph::WasmInt::Xor),
            Op::Int32MulWrapped
                if (bits > 1 && bits.is_power_of_two())
                    || (bits > 2 && (bits - 1).is_power_of_two()) =>
            {
                Some(crate::opt::graph::WasmInt::Mul)
            }
            _ => None,
        };
        if let Some(shortcut) = shortcut
            && cfg!(target_arch = "aarch64")
        {
            let a = self.read(operand, M::T0);
            let into = self.destination(id, M::T0);
            if !self.asm.wasm_int_shortcut(shortcut, false, into, a, bits) {
                return Err("a shortcut the machine refused after saying it has it".into());
            }
            self.write(id, into);
            return Ok(true);
        }
        let twelve = |value: i32| (0..4096).contains(&value);
        let fits = match op {
            Op::Int32AddWrapped | Op::Int32SubWrapped => {
                twelve(value) || value.checked_neg().is_some_and(twelve)
            }
            Op::Int32And | Op::Int32Or | Op::Int32Xor => {
                arm64_logical(value as u32) || !cfg!(target_arch = "aarch64")
            }
            _ => false,
        };
        if !fits {
            return Ok(false);
        }
        let a = self.read(operand, M::T0);
        let into = self.destination(id, M::T0);
        let made = match op {
            Op::Int32AddWrapped | Op::Int32SubWrapped => {
                let added = if *op == Op::Int32AddWrapped {
                    value
                } else {
                    value.wrapping_neg()
                };
                if added >= 0 {
                    self.asm.add_imm_w(into, a, added as u32);
                } else {
                    self.asm.sub_imm_w(into, a, added.unsigned_abs());
                }
                Some(())
            }
            Op::Int32And => self.asm.and_imm_w(into, a, value as u32),
            Op::Int32Or => self.asm.orr_imm_w(into, a, value as u32),
            _ => self.asm.eor_imm_w(into, a, value as u32),
        };
        made.ok_or("an immediate the machine refused after saying it fits")?;
        self.write(id, into);
        Ok(true)
    }

    /// A constant index folded into an element access's immediate offset.
    pub(super) fn element_offset(&self, index: NodeId) -> Option<i32> {
        match self.graph.node(index).op {
            Op::Int32Constant(at) if (0..4096).contains(&at) => Some(at * 8),
            _ => None,
        }
    }

    /// An access through an index's low word, widened into `scratch` on x86-64 where needed.
    pub(super) fn by_word<T>(
        &mut self,
        word: fn(&mut M, T, Reg, Reg, Reg),
        plain: fn(&mut M, T, Reg, Reg),
        rt: T,
        base: Reg,
        (node, index): (NodeId, Reg),
        scratch: Reg,
    ) {
        if self.whole(node, index, (scratch != index).then_some(scratch)) {
            plain(&mut self.asm, rt, base, index);
        } else {
            word(&mut self.asm, rt, base, index, scratch);
        }
    }

    /// The element of the value run at `run` that `index` names, into `into`.
    pub(super) fn load_element(&mut self, into: Reg, run: Reg, index: NodeId) {
        if let Some(offset) = self.element_offset(index) {
            self.asm.ldr(into, run, offset);
        } else {
            let held = self.read(index, M::T3);
            self.by_word(
                M::ldr_element,
                M::ldr_indexed,
                into,
                run,
                (index, held),
                M::T3,
            );
        }
    }

    /// To `double` where the run at `run` is a raw double run.
    pub(super) fn when_double_run(&mut self, run: Reg, scratch: Reg, double: Label) {
        self.asm.ldr_w(scratch, run, contract::ELEMENTS_CAPACITY);
        self.asm
            .tbnz(scratch, contract::ELEMENTS_DOUBLE.trailing_zeros(), double);
    }

    /// The double run element at `index` as a double, a hole leaving by `hole`.
    pub(super) fn load_double(&mut self, into: FReg, run: Reg, index: NodeId, hole: Option<Label>) {
        if let Some(offset) = self.element_offset(index) {
            self.asm.ldr_d(into, run, offset);
        } else {
            // The index's word extended in the address where the machine can, no move first.
            let held = self.read(index, M::T3);
            self.by_word(
                M::ldr_d_word,
                M::ldr_d_indexed,
                into,
                run,
                (index, held),
                M::T3,
            );
        }
        // Only a NaN is asked whether it is the hole, in cold code, so numbers fall through.
        if let Some(hole) = hole {
            let (nan, number) = (self.asm.label(), self.asm.label());
            // `Unordered`, not `Vs`, since x86-64's compare of doubles says NaN in the parity flag
            // and its overflow flag is clear.
            self.asm.fcmp(into, into);
            self.asm.b_cond(Cond::Unordered, nan);
            self.colds.push((
                Cold::HoleNan {
                    nan,
                    back: number,
                    held: into,
                    hole,
                },
                self.at,
            ));
            self.asm.bind(number);
        }
    }

    /// `value`'s double into the element of the double run at `run`. `T3` may be used.
    pub(super) fn store_double(&mut self, value: FReg, run: Reg, index: NodeId) {
        if let Some(offset) = self.element_offset(index) {
            self.asm.str_d(value, run, offset);
        } else {
            let held = self.read(index, M::T3);
            self.by_word(
                M::str_d_word,
                M::str_d_indexed,
                value,
                run,
                (index, held),
                M::T3,
            );
        }
    }

    /// The double a double run holds of `input`, into `into`, never the hole's NaN.
    ///
    /// A value that may be no number goes to `other`.
    pub(super) fn double_of(
        &mut self,
        input: NodeId,
        into: FReg,
        other: Option<Label>,
        (first, second): (Reg, Reg),
    ) -> Result<(), String> {
        let node = self.graph.node(input).clone();
        // Only the operand itself is where the allocator keeps it, a boxed double is unboxed.
        if node.repr == Repr::Float64 {
            let held = self.read_f(input, into);
            if held != into {
                self.asm.fmov_d(into, held);
            }
            let quiet = self.asm.label();
            // `Ordered`, not `Vc`, since x86-64 says NaN in the parity flag.
            self.asm.fcmp(into, into);
            self.asm.b_cond(Cond::Ordered, quiet);
            self.asm.load64(second, CANONICAL_NAN);
            self.asm.fmov_to_d(into, second);
            self.asm.bind(quiet);
            return Ok(());
        }
        if node.repr == Repr::Int32 {
            let held = self.read(input, first);
            self.asm.scvtf_w(into, held);
            return Ok(());
        }
        let held = self.read(input, first);
        let (double, done) = (self.asm.label(), self.asm.label());
        self.asm.asr_imm(second, held, 48);
        self.cmp_tag(second, TAG_INT);
        self.asm.b_cond(Cond::Ne, double);
        self.asm.scvtf_w(into, held);
        self.asm.b(done);
        self.asm.bind(double);
        if !node.ty.is_number() {
            let other = other
                .ok_or("a value that may be no number for a double run, and nowhere to take it")?;
            self.asm.movz(second, (TAG_BASE >> 48) as u16, 48);
            self.asm.cmp(held, second);
            self.asm.b_cond(Cond::Hs, other);
        }
        self.asm.fmov_to_d(into, held);
        self.asm.bind(done);
        Ok(())
    }

    /// `value` into the element of the value run at `run` that `index` names. `T3` may be used.
    pub(super) fn store_element(&mut self, value: Reg, run: Reg, index: NodeId) {
        if let Some(offset) = self.element_offset(index) {
            self.asm.str(value, run, offset);
        } else {
            let held = self.read(index, M::T3);
            self.by_word(
                M::str_element,
                M::str_indexed,
                value,
                run,
                (index, held),
                M::T3,
            );
        }
    }

    pub(super) fn node(&mut self, id: NodeId) -> Result<(), String> {
        let node = self.graph.node(id).clone();
        match node.op {
            // A condition made as a value, its test's boolean, only where something needs the
            // value, a phi or a hand-back or two readers. A check or a branch takes it in.
            ref op if select::is_condition(op) => {
                let test = self.make_test(id)?;
                let into = self.destination(id, M::T0);
                self.set(test, into)?;
                self.write(id, into);
            }
            // Made where they are read.
            Op::Constant(_)
            | Op::Int32Constant(_)
            | Op::Int64Constant(_)
            | Op::Float32Constant(_)
            | Op::Float64Constant(_)
            | Op::Phi => {}
            // An address made once and kept, where the allocator puts it, rather than a literal
            // load before every access through it.
            Op::AddressConstant { address, .. } | Op::Kept(address) => {
                let into = self.destination(id, M::T0);
                self.asm.load64(into, address);
                self.write(id, into);
            }
            Op::LoadCallee => self.entry_value(id, M::CALLEE),
            Op::WasmParam { index, float } => self.wasm_param(id, index, float)?,
            Op::TrapIf { status } => self.trap_if(id, status)?,
            Op::WasmContext { offset } => self.wasm_word(id, offset, false)?,
            Op::WasmWord { offset } => self.wasm_word(id, offset, true)?,
            Op::WasmLoad { access, offset } => self.wasm_load(id, access, offset)?,
            Op::WasmStore { access, offset } => self.wasm_store(id, access, offset)?,
            Op::WasmInt { op, wide } => self.wasm_int(id, op, wide)?,
            Op::WasmConvert(op) => self.wasm_convert(id, op)?,
            Op::V128Constant(index) => self.wasm_v128(id, index)?,
            Op::WasmVector(op) => self.wasm_vector(id, op)?,
            Op::WasmFloat { op, single } => self.wasm_float(id, op, single)?,
            Op::WasmCall { index, words } => self.wasm_call(id, index, words)?,
            Op::WasmCallIndirect {
                table,
                canonical,
                words,
            } => self.wasm_call_indirect(id, table, canonical, words)?,
            Op::WasmSlotBody { table, canonical } => self.wasm_slot_body(id, table, canonical)?,
            Op::WasmShim { function, checked } => self.wasm_shim(id, function, checked)?,
            Op::WasmNonNull { status, object } => self.wasm_non_null(id, status, object)?,
            Op::WasmObject => self.wasm_object(id)?,
            Op::WasmTagged => self.wasm_tagged(id)?,
            Op::WasmImmutable { access, offset } => self.wasm_load(id, access, offset)?,
            Op::WasmIndex { shift } => self.wasm_index(id, shift)?,
            Op::WasmMemAt => self.wasm_mem_at(id)?,
            Op::WasmBarrier => self.wasm_barrier(id)?,
            Op::WasmCast {
                canonical,
                is_final,
                depth,
                nullable,
                given,
            } => self.wasm_cast(id, canonical, is_final, depth, nullable, given)?,
            Op::WasmGc {
                function,
                body,
                pc,
                refs,
            } => self.wasm_gc(id, function, body, pc, refs),
            Op::WasmCaught => self.wasm_caught(id),
            Op::WasmCatch {
                function, body, pc, ..
            } => self.wasm_catch(id, function, body, pc),
            Op::WasmCaughtValue { index } => self.wasm_caught_value(id, index)?,
            Op::WasmLeave => self.wasm_leave(id)?,
            Op::WasmCallRef { site, words } => self.wasm_call_ref(id, site, words)?,
            Op::WasmRoom { record } => self.wasm_room(id, record)?,
            Op::WasmStructNew { slots, .. } => self.wasm_struct_new(id, slots)?,
            Op::WasmArrayRoom { width } => self.wasm_array_room(id, width)?,
            Op::WasmArrayNew {
                canonical,
                width,
                refs,
                filled,
            } => self.wasm_array_new(id, canonical, width, refs, filled)?,
            Op::NewTarget => self.entry_value(id, M::NEW_TARGET),
            Op::ArgumentCount => self.entry_value(id, M::ARGC),
            Op::ArgumentsAddress => {
                let into = self.destination(id, M::T0);
                self.asm
                    .add_imm(into, M::FP, abi::frame::argument(0) as u32);
                self.write(id, into);
            }
            Op::Parameter(index) => self.parameter(id, index)?,
            // A body that may have been constructed answers its value, the receiver choice out of
            // line.
            Op::ConstructAnswer if self.graph.node(id).inputs.len() == 3 => {
                let answer = self.read(self.input(id, 0)?, M::T0);
                let receiver = self.read(self.input(id, 1)?, M::T3);
                let new_target = self.read(self.input(id, 2)?, M::T4);
                let into = self.destination(id, M::T1);
                let (construct, back) = (self.asm.label(), self.asm.label());
                self.asm.load64(M::T5, UNDEFINED);
                self.asm.cmp(new_target, M::T5);
                self.asm.b_cond(Cond::Ne, construct);
                if into != answer {
                    self.asm.mov(into, answer);
                }
                self.asm.bind(back);
                self.colds.push((
                    Cold::ConstructAnswer {
                        construct,
                        back,
                        answer,
                        receiver,
                        into,
                    },
                    self.at,
                ));
                self.write(id, into);
            }
            Op::ConstructAnswer => {
                let answer = self.read(self.input(id, 0)?, M::T0);
                let receiver = self.read(self.input(id, 1)?, M::T3);
                self.asm.asr_imm(M::T1, answer, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.csel(M::T1, answer, receiver, Cond::Eq);
                let into = self.destination(id, M::T0);
                self.asm.mov(into, M::T1);
                self.write(id, into);
            }
            Op::Receiver => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::FP, abi::frame::RECEIVER);
                self.write(id, into);
            }
            // A local of the interpreter frame an entry at a loop header was made from.
            Op::FrameLoad { slot } => {
                let frame = self.read(self.input(id, 0)?, M::T1);
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, frame, (slot * 8) as i32);
                self.write(id, into);
            }
            Op::OsrFrame => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::JS_WORLD, World::OSR);
                self.write(id, into);
            }
            Op::OsrScope => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::JS_WORLD, World::OSR_SCOPE);
                self.write(id, into);
            }

            // integers
            Op::CheckInt32 => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.cmp_upper_word(M::T1, held, (TAG_INT >> 32) as u32);
                self.asm.b_cond(Cond::Ne, out);
            }
            Op::UntagToInt32 => {
                let taken =
                    &self.numbering.taken[self.numbering.block_of[self.at as usize].0 as usize];
                // A field read taken in ([`select::loaded_by`]), its low word, which is the
                // integer.
                if let Some(load) = select::loaded_by(self.graph, taken, id)
                    && let Op::LoadField { slot, capacity } = self.graph.node(load).op
                {
                    let address = self.record_address_in(load, 1, M::T1)?;
                    let into = self.destination(id, M::T0);
                    match contract::slot_place(slot, capacity) {
                        SlotPlace::Record(offset) => self.asm.ldr_w(into, address, offset),
                        SlotPlace::Spilled { index, .. } => {
                            self.asm.ldr(M::T1, address, capacity.spilled_at() as i32);
                            self.asm.ldr_w(into, M::T1, (index * 8) as i32);
                        }
                    }
                    self.write(id, into);
                    return Ok(());
                }
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, held);
                self.write(id, into);
            }
            // The tag written over the top sixteen bits of a zero-extended integer, one `movk`.
            Op::TagInt32 => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                if into == held {
                    self.asm.set_top16(into, (TAG_INT >> 48) as u16);
                } else {
                    self.asm.movz(M::T1, (TAG_INT >> 48) as u16, 48);
                    self.asm.orr(into, M::T1, held);
                }
                self.write(id, into);
            }
            // A small constant side goes in the instruction, the sum straight into its home.
            Op::Int32Add | Op::Int32Sub => {
                let add = node.op == Op::Int32Add;
                // A constant of either sign under 4096 is an immediate, `a + -k` as `subs`.
                let small = |input: NodeId| match self.graph.node(input).op {
                    Op::Int32Constant(value) if (-4095..4096).contains(&value) => Some(value),
                    _ => None,
                };
                let (left, right) = (self.input(id, 0)?, self.input(id, 1)?);
                let immediate = match (small(right), add.then(|| small(left)).flatten()) {
                    (Some(value), _) => Some((left, value)),
                    (None, Some(value)) => Some((right, value)),
                    (None, None) => None,
                };
                let out = self.exit(id)?;
                let into = self.destination(id, M::T0);
                if let Some((operand, value)) = immediate {
                    let a = self.read(operand, M::T0);
                    // In `T0` where the home is the operand's register, or the operand was read
                    // into `T0` from its frame word, which the hand-back reads.
                    let target = if into == a { M::T0 } else { into };
                    let (add, value) = if value < 0 {
                        (!add, value.unsigned_abs())
                    } else {
                        (add, value as u32)
                    };
                    if add {
                        self.asm.adds_imm_w(target, a, value);
                    } else {
                        self.asm.subs_imm_w(target, a, value);
                    }
                    self.asm.b_cond(Cond::Vs, out);
                    if target != into {
                        self.move_made_word(into, target);
                    }
                } else {
                    let a = self.read(left, M::T0);
                    let b = self.read(right, M::T1);
                    // `T0` is the left operand or free, and never the right one, a subtraction's
                    // destination is not its right operand on either machine.
                    let target = if into == a || into == b { M::T0 } else { into };
                    if add {
                        self.asm.adds_w(target, a, b);
                    } else {
                        self.asm.subs_w(target, a, b);
                    }
                    self.asm.b_cond(Cond::Vs, out);
                    if target != into {
                        self.move_made_word(into, target);
                    }
                }
                self.write(id, into);
            }
            Op::Int32Mul => {
                let a = self.read(self.input(id, 0)?, M::T0);
                let b = self.read(self.input(id, 1)?, M::T1);
                let out = self.exit(id)?;
                self.asm.smull_check(M::T2, a, b, M::T3);
                self.asm.b_cond(Cond::Ne, out);
                // A zero product of a negative operand is `-0`, which no integer is, and a zero
                // product of a positive constant has its other operand zero.
                let positive = |input: NodeId| matches!(self.graph.node(input).op, Op::Int32Constant(value) if value > 0);
                if !positive(self.input(id, 0)?) && !positive(self.input(id, 1)?) {
                    let fine = self.asm.label();
                    self.asm.cbnz_w(M::T2, fine);
                    self.asm.orr_w(M::T3, a, b);
                    self.asm.cmp_zero_w(M::T3);
                    self.asm.b_cond(Cond::Lt, out);
                    self.asm.bind(fine);
                }
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::T2);
                self.write(id, into);
            }
            // A product that cannot overflow, the multiply, and the `-0` test only where it is
            // zero.
            Op::Int32MulZero => {
                let a = self.read(self.input(id, 0)?, M::T0);
                let b = self.read(self.input(id, 1)?, M::T1);
                let out = self.exit(id)?;
                self.asm.mul_w(M::T2, a, b);
                let fine = self.asm.label();
                self.asm.cbnz_w(M::T2, fine);
                self.asm.orr_w(M::T3, a, b);
                self.asm.cmp_zero_w(M::T3);
                self.asm.b_cond(Cond::Lt, out);
                self.asm.bind(fine);
                let into = self.destination(id, M::T0);
                self.move_made_word(into, M::T2);
                self.write(id, into);
            }
            // `-a`, leaves at zero, whose negation is `-0`, and at the one integer that overflows.
            Op::Int32Neg => {
                let a = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.cbz_w(a, out);
                self.asm.movz(M::T3, 0, 0);
                self.asm.subs_w(M::T2, M::T3, a);
                self.asm.b_cond(Cond::Vs, out);
                let into = self.destination(id, M::T0);
                self.move_made_word(into, M::T2);
                self.write(id, into);
            }
            // `a % 2^k` by its low bits with the dividend's sign, leaving for `-0`. A dividend
            // known never negative is `Int32And` already (`opt::range`).
            Op::Int32Rem
                if let Op::Int32Constant(divisor) = self.graph.node(self.input(id, 1)?).op
                    && divisor > 1
                    && divisor & (divisor - 1) == 0 =>
            {
                let mask = (divisor - 1) as u32;
                let a = self.read(self.input(id, 0)?, M::T0);
                self.asm.mov_w(M::T4, a);
                let out = self.exit(id)?;
                let (negative, done) = (self.asm.label(), self.asm.label());
                self.asm.cmp_zero_w(M::T4);
                self.asm.b_cond(Cond::Lt, negative);
                self.asm
                    .and_imm_w(M::T2, M::T4, mask)
                    .ok_or("a mask of low bits")?;
                self.asm.b(done);
                self.asm.bind(negative);
                self.asm.movz_w(M::T3, 0, 0);
                self.asm.sub_w(M::T3, M::T3, M::T4);
                self.asm
                    .and_imm_w(M::T2, M::T3, mask)
                    .ok_or("a mask of low bits")?;
                self.asm.cbz_w(M::T2, out);
                self.asm.movz_w(M::T3, 0, 0);
                self.asm.sub_w(M::T2, M::T3, M::T2);
                self.asm.bind(done);
                let into = self.destination(id, M::T0);
                self.move_made_word(into, M::T2);
                self.write(id, into);
            }
            // One of two words by a condition, both read before the flags are set, then one `csel`.
            Op::Select => {
                let then_value = self.read(self.input(id, 1)?, M::T4);
                let else_value = self.read(self.input(id, 2)?, M::T5);
                let cond = match self.test(self.input(id, 0)?)? {
                    Test::Flags(cond) => cond,
                    Test::Bit { held, bit, set } => {
                        self.asm
                            .tst_imm_w(held, 1 << bit)
                            .expect("one bit is a logical immediate");
                        if set { Cond::Ne } else { Cond::Eq }
                    }
                    Test::Word { held, zero, .. } => {
                        self.asm.cmp_zero_w(held);
                        if zero { Cond::Eq } else { Cond::Ne }
                    }
                };
                let into = self.destination(id, M::T0);
                self.asm.csel(into, then_value, else_value, cond);
                self.write(id, into);
            }
            // The divisor is never zero ([`Op::Uint32Rem`]), so the division answers it all.
            Op::Uint32Rem => {
                let a = self.read(self.input(id, 0)?, M::T0);
                self.asm.mov_w(M::T4, a);
                let b = self.read(self.input(id, 1)?, M::T1);
                self.asm.mov_w(M::T5, b);
                self.asm.urem_w(M::T2, M::T4, M::T5, M::T3);
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::T2);
                self.write(id, into);
            }
            Op::Int32Rem => {
                let a = self.read(self.input(id, 0)?, M::T0);
                self.asm.mov_w(M::T4, a);
                // By a constant, a multiply by its reciprocal, rather than a division to wait on.
                let by = match self.graph.node(self.input(id, 1)?).op {
                    Op::Int32Constant(divisor)
                        if (2..1 << 31).contains(&divisor.unsigned_abs()) =>
                    {
                        Some(divisor.unsigned_abs())
                    }
                    _ => None,
                };
                if by.is_none() {
                    let b = self.read(self.input(id, 1)?, M::T1);
                    self.asm.mov_w(M::T5, b);
                }
                let out = self.exit(id)?;
                if let Some(divisor) = by {
                    self.asm.rem_w_by(M::T2, M::T4, divisor, M::T3, M::T5);
                } else {
                    if !matches!(self.graph.node(self.input(id, 1)?).op, Op::Int32Constant(divisor) if divisor != 0)
                    {
                        self.asm.cbz_w(M::T5, out);
                    }
                    self.asm.rem_w(M::T2, M::T4, M::T5, M::T3);
                }
                let fine = self.asm.label();
                self.asm.cbnz_w(M::T2, fine);
                self.asm.cmp_zero_w(M::T4);
                self.asm.b_cond(Cond::Lt, out);
                self.asm.bind(fine);
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::T2);
                self.write(id, into);
            }
            // Of a number it unboxes itself ([`select::unboxed_by`]), a double truncated out of
            // line.
            Op::Float64ToInt32
                if let Some(untag) = select::oddball_unboxed_by(
                    self.graph,
                    &self.numbering.taken[self.numbering.block_of[self.at as usize].0 as usize],
                    id,
                ) =>
            {
                let exit = self.exit(untag)?;
                let bits = self.read(self.input(untag, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                let (other, back) = (self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, bits, 48);
                self.cmp_tag(M::T1, TAG_INT);
                self.asm.b_cond(Cond::Ne, other);
                self.asm.mov_w(into, bits);
                self.asm.bind(back);
                self.colds.push((
                    Cold::Truncate {
                        double: other,
                        back,
                        bits,
                        into,
                        exit: Some(exit),
                        exact: None,
                        oddballs: true,
                    },
                    self.at,
                ));
                self.write(id, into);
            }
            Op::Float64ToInt32
                if let Some(untag) = select::unboxed_by(
                    self.graph,
                    &self.numbering.taken[self.numbering.block_of[self.at as usize].0 as usize],
                    id,
                ) =>
            {
                let bits = self.read(self.input(untag, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                let (double, back) = (self.asm.label(), self.asm.label());
                self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(bits, M::T1);
                self.asm.b_cond(Cond::Lo, double);
                self.asm.mov_w(into, bits);
                self.asm.bind(back);
                self.colds.push((
                    Cold::Truncate {
                        double,
                        back,
                        bits,
                        into,
                        exit: None,
                        exact: None,
                        oddballs: false,
                    },
                    self.at,
                ));
                self.write(id, into);
            }
            Op::Float64ToInt32 => {
                let held = self.read_f(self.input(id, 0)?, M::FT0);
                let into = self.destination(id, M::T0);
                self.asm.to_int32(into, held, [M::T1, M::T2, M::T3]);
                self.write(id, into);
            }
            // An integer's word in place, a double truncated out of line, anything else leaves.
            Op::TruncateToInt32 | Op::IntegerToInt32 { .. } => {
                let exact = match self.graph.node(id).op {
                    Op::IntegerToInt32 { bits } => Some(bits),
                    _ => None,
                };
                let exit = self.exit(id)?;
                let bits = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                let (double, back) = (self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, bits, 48);
                self.cmp_tag(M::T1, TAG_INT);
                self.asm.b_cond(Cond::Ne, double);
                self.asm.mov_w(into, bits);
                self.asm.bind(back);
                self.colds.push((
                    Cold::Truncate {
                        double,
                        back,
                        bits,
                        into,
                        exit: Some(exit),
                        exact,
                        oddballs: false,
                    },
                    self.at,
                ));
                self.write(id, into);
            }
            // Always, what follows is for a compile that has the site's feedback.
            Op::SoftDeopt => {
                let out = self.exit(id)?;
                self.asm.b(out);
            }
            Op::Suspend {
                kind,
                queues,
                generator,
                settled,
            } => self.suspend(id, kind, queues, generator, settled)?,
            Op::OsrGenerator => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::JS_WORLD, World::OSR_GENERATOR);
                self.write(id, into);
            }
            Op::OsrArguments => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::JS_WORLD, World::OSR_ARGUMENTS);
                self.write(id, into);
            }
            // A word divided by `2^n` exactly, its low bits zero or out, then shifted.
            Op::Int32ExactShift(shift) => {
                let out = self.exit(id)?;
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                self.asm
                    .tst_imm_w(held, (1 << shift) - 1)
                    .ok_or("a mask the instruction cannot say")?;
                self.asm.b_cond(Cond::Ne, out);
                self.asm.asr_imm_w(into, held, shift);
                self.write(id, into);
            }
            // The truncation and back, equal only where the double was that integer. A NaN
            // truncates to zero and compares unordered, which is not equal.
            Op::CheckedFloat64ToInt32 => {
                let held = self.read_f(self.input(id, 0)?, M::FT0);
                let out = self.exit(id)?;
                let into = self.destination(id, M::T0);
                let back = if held == M::FT1 { M::FT0 } else { M::FT1 };
                let done = self.asm.label();
                self.asm.fcvtzs_w(into, held);
                self.asm.scvtf_w(back, into);
                self.asm.fcmp(held, back);
                self.asm.b_cond(Cond::FNe, out);
                // A zero whose sign is set is `-0`.
                self.asm.cbnz_w(into, done);
                self.asm.fmov_to_x(M::T1, held);
                self.asm.tbnz(M::T1, 63, out);
                self.asm.bind(done);
                self.write(id, into);
            }
            // The constant in the instruction where the machine's immediate can say it, as in `i &
            // 63`.
            Op::Int32AddWrapped
            | Op::Int32SubWrapped
            | Op::Int32MulWrapped
            | Op::Int32And
            | Op::Int32Or
            | Op::Int32Xor => {
                if !self.shifted_int(id, &node.op)? && !self.immediate_int(id, &node.op)? {
                    let a = self.read(self.input(id, 0)?, M::T0);
                    let b = self.read(self.input(id, 1)?, M::T1);
                    let into = self.destination(id, M::T0);
                    match node.op {
                        Op::Int32AddWrapped => self.asm.add_w(into, a, b),
                        Op::Int32SubWrapped => self.asm.sub_w(into, a, b),
                        Op::Int32MulWrapped => self.asm.mul_w(into, a, b),
                        Op::Int32And => self.asm.and_w(into, a, b),
                        Op::Int32Or => self.asm.orr_w(into, a, b),
                        _ => self.asm.eor_w(into, a, b),
                    }
                    self.write(id, into);
                }
            }
            // A shift by a constant takes its count in the instruction.
            Op::Int32Shl | Op::Int32Shr | Op::Int32ShrLogical
                if let Op::Int32Constant(count) = self.graph.node(self.input(id, 1)?).op =>
            {
                let a = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                let count = (count as u32) & 31;
                match node.op {
                    Op::Int32Shl => self.asm.lsl_imm_w(into, a, count),
                    Op::Int32Shr => self.asm.asr_imm_w(into, a, count),
                    _ => self.asm.lsr_imm_w(into, a, count),
                }
                self.write(id, into);
            }
            Op::Int32Shl | Op::Int32Shr | Op::Int32ShrLogical => {
                let a = self.read(self.input(id, 0)?, M::T0);
                let b = self.read(self.input(id, 1)?, M::T1);
                let into = self.destination(id, M::T0);
                match node.op {
                    Op::Int32Shl => self.asm.lsl_w(into, a, b, M::T3),
                    Op::Int32Shr => self.asm.asr_w(into, a, b, M::T3),
                    _ => self.asm.lsr_w(into, a, b, M::T3),
                }
                self.write(id, into);
            }

            // doubles
            Op::CheckNumber => {
                let bits = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                let fine = self.asm.label();
                self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(bits, M::T1);
                self.asm.b_cond(Cond::Lo, fine);
                self.asm.asr_imm(M::T1, bits, 48);
                self.cmp_tag(M::T1, TAG_INT);
                self.asm.b_cond(Cond::Ne, out);
                self.asm.bind(fine);
            }
            // A double's bits or an integer converted, the number check taken in
            // ([`select::checked_by`]).
            Op::UntagToFloat64 => {
                let check = select::checked_by(
                    self.graph,
                    &self.numbering.taken[self.numbering.block_of[self.at as usize].0 as usize],
                    id,
                );
                let bits = self.read(self.input(id, 0)?, M::T0);
                let out = check.map(|check| self.exit(check)).transpose()?;
                let into = self.destination_f(id, M::FT0);
                let (as_int, done) = (self.asm.label(), self.asm.label());
                self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(bits, M::T1);
                self.asm.b_cond(Cond::Hs, as_int);
                self.asm.fmov_to_d(into, bits);
                self.asm.b(done);
                self.asm.bind(as_int);
                if let Some(out) = out {
                    self.asm.asr_imm(M::T1, bits, 48);
                    self.cmp_tag(M::T1, TAG_INT);
                    self.asm.b_cond(Cond::Ne, out);
                }
                self.asm.scvtf_w(into, bits);
                self.asm.bind(done);
                self.write_f(id, into);
            }
            // A number as a double, and the four singletons below it by one subtraction and
            // compare.
            Op::NumberOrOddballToFloat64 { strings } => {
                let out = self.exit(id)?;
                let bits = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination_f(id, M::FT0);
                let (not_double, oddball, nan, one, done) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(bits, M::T1);
                self.asm.b_cond(Cond::Hs, not_double);
                self.asm.fmov_to_d(into, bits);
                self.asm.b(done);
                self.asm.bind(not_double);
                self.asm.asr_imm(M::T1, bits, 48);
                self.cmp_tag(M::T1, TAG_INT);
                let not_int = if strings { self.asm.label() } else { oddball };
                self.asm.b_cond(Cond::Ne, not_int);
                self.asm.scvtf_w(into, bits);
                self.asm.b(done);
                if strings {
                    self.asm.bind(not_int);
                    self.digits_to_float64(bits, into, oddball, out, done);
                }
                self.asm.bind(oddball);
                self.asm.load64(M::T1, UNDEFINED);
                self.asm.sub(M::T1, bits, M::T1);
                self.asm.cmp_imm(M::T1, 3);
                self.asm.b_cond(Cond::Hi, out);
                self.asm.cbz_w(M::T1, nan);
                self.asm.cmp_imm(M::T1, 3);
                self.asm.b_cond(Cond::Eq, one);
                self.asm.zero(M::T2);
                self.asm.fmov_to_d(into, M::T2);
                self.asm.b(done);
                self.asm.bind(one);
                self.asm.double_constant(into, 1.0f64.to_bits(), M::T2);
                self.asm.b(done);
                self.asm.bind(nan);
                self.asm.load64(M::T2, CANONICAL_NAN);
                self.asm.fmov_to_d(into, M::T2);
                self.asm.bind(done);
                self.write_f(id, into);
            }
            Op::Int32ToFloat64 | Op::Uint32ToFloat64 => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination_f(id, M::FT0);
                if node.op == Op::Int32ToFloat64 {
                    self.asm.scvtf_w(into, held);
                } else {
                    self.asm.ucvtf_w(into, held);
                }
                self.write_f(id, into);
            }
            // A division by a power of two is a multiplication by its reciprocal where that is
            // normal.
            Op::Float64Div
                if let Op::Float64Constant(divisor) = self.graph.node(self.input(id, 1)?).op
                    && let Some(reciprocal) = exact_reciprocal(divisor) =>
            {
                let a = self.read_f(self.input(id, 0)?, M::FT0);
                self.asm
                    .double_constant(M::FT1, reciprocal.to_bits(), M::T1);
                let into = self.destination_f(id, M::FT0);
                self.asm.fmul(into, a, M::FT1);
                self.write_f(id, into);
            }
            Op::Float64Add | Op::Float64Sub | Op::Float64Mul | Op::Float64Div => {
                let a = self.read_f(self.input(id, 0)?, M::FT0);
                let b = self.read_f(self.input(id, 1)?, M::FT1);
                let into = self.destination_f(id, M::FT0);
                match node.op {
                    Op::Float64Add => self.asm.fadd(into, a, b),
                    Op::Float64Sub => self.asm.fsub(into, a, b),
                    Op::Float64Mul => self.asm.fmul(into, a, b),
                    _ => self.asm.fdiv(into, a, b),
                }
                self.write_f(id, into);
            }
            Op::Float64Sqrt
            | Op::Float64Abs
            | Op::Float64Floor
            | Op::Float64Ceil
            | Op::Float64Trunc => {
                let a = self.read_f(self.input(id, 0)?, M::FT0);
                let into = self.destination_f(id, M::FT0);
                match node.op {
                    Op::Float64Sqrt => self.asm.fsqrt(into, a),
                    Op::Float64Abs => self.asm.fabs(into, a),
                    Op::Float64Floor => self.asm.frintm(into, a),
                    Op::Float64Ceil => self.asm.frintp(into, a),
                    _ => self.asm.frintz(into, a),
                }
                self.write_f(id, into);
            }
            Op::Float64Min | Op::Float64Max => {
                let a = self.read_f(self.input(id, 0)?, M::FT0);
                let b = self.read_f(self.input(id, 1)?, M::FT1);
                let into = self.destination_f(id, M::FT0);
                if node.op == Op::Float64Min {
                    self.asm.fmin(into, a, b);
                } else {
                    self.asm.fmax(into, a, b);
                }
                self.write_f(id, into);
            }
            // The arguments into the C convention's registers, the second read before the first is
            // written, so neither overwrites the other, the call, and the answer out of `d0`.
            Op::Float64Call { function } => {
                let inputs = self.graph.node(id).inputs.clone();
                let first = self.read_f(inputs[0], M::FT0);
                if let Some(&second) = inputs.get(1) {
                    let second = self.read_f(second, M::FT1);
                    self.asm.fmov_d(M::FT1, second);
                }
                self.asm.fmov_d(M::FARG[0], first);
                if inputs.len() > 1 {
                    self.asm.fmov_d(M::FARG[1], M::FT1);
                }
                self.call_address(function as usize);
                let into = self.destination_f(id, M::FT0);
                self.asm.fmov_d(into, M::FRET);
                self.write_f(id, into);
            }
            Op::Float64EngineCall { function } => {
                self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
                self.call_address(function as usize);
                let into = self.destination_f(id, M::FT0);
                self.asm.fmov_d(into, M::FRET);
                self.write_f(id, into);
            }
            Op::HostWord {
                brand,
                depth,
                object,
            } => self.host_word(id, brand, depth, object)?,
            // A proxy's handler, an object, a proxy by its data word, not revoked, its handle
            // `ObjectId::NONE`, all ones, and the handle tagged.
            Op::ProxyHandler => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, out);
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_PROXY);
                self.asm.b_cond(Cond::Ne, out);
                let into = self.destination(id, M::T0);
                self.asm
                    .ldr_w(into, M::T4, contract::OBJECT_PROXY_HANDLER as i32);
                self.asm.add_imm_w(M::T1, into, 1);
                self.asm.cbz_w(M::T1, out);
                self.asm.load64(M::T1, TAG_OBJECT);
                self.asm.orr(into, into, M::T1);
                self.write(id, into);
            }
            // Its target, of a proxy the handler's read has just checked.
            Op::ProxyTarget => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.object_address(held, M::T4);
                let into = self.destination(id, M::T0);
                self.asm
                    .ldr_w(into, M::T4, contract::OBJECT_PROXY_TARGET as i32);
                self.asm.load64(M::T1, TAG_OBJECT);
                self.asm.orr(into, into, M::T1);
                self.write(id, into);
            }
            Op::CallFast {
                function,
                host,
                kinds,
                receiver,
                refusable,
                ..
            } => self.call_fast(id, function, host, kinds, receiver, refusable)?,
            Op::CallWasm {
                context,
                entry,
                running,
                kinds,
            } => self.call_wasm(id, context, entry, running, kinds)?,
            Op::TagFloat64 => {
                let num = self.read_f(self.input(id, 0)?, M::FT0);
                let into = self.destination(id, M::T0);
                let nan = !self.nan_canonical(self.input(id, 0)?);
                self.box_double(num, into, nan, M::T3);
                self.write(id, into);
            }
            // The double's bits, a NaN canonicalized out of line as `box_double` does.
            Op::TagFloat64Bits => {
                let num = self.read_f(self.input(id, 0)?, M::FT0);
                let into = self.destination(id, M::T0);
                self.asm.fmov_to_x(into, num);
                if !self.nan_canonical(self.input(id, 0)?) {
                    let (fix, back) = (self.asm.label(), self.asm.label());
                    self.asm.fcmp(num, num);
                    self.asm.b_cond(Cond::Unordered, fix);
                    self.nans.push((fix, back, into));
                    self.asm.bind(back);
                }
                self.write(id, into);
            }

            // booleans and conditions
            Op::BoolToInt32 => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                if into != held {
                    self.asm.mov_w(into, held);
                }
                self.write(id, into);
            }
            Op::TagBool => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                self.asm.load64(M::T1, FALSE);
                self.asm.orr(into, M::T1, held);
                self.write(id, into);
            }
            Op::CheckTrue => {
                let test = self.test(self.input(id, 0)?)?;
                let out = self.exit(id)?;
                self.branch_when(test, false, out);
            }
            // An element of a run of integers is an integer or the hole, which one bit of their
            // tags tells apart, a test, rather than the hole's word loaded and compared.
            Op::CheckNotHole if self.graph.node(self.input(id, 0)?).ty == Type::Int32 => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.tbnz(
                    held,
                    (contract::TAG_SINGLETON & !TAG_INT).trailing_zeros(),
                    out,
                );
            }
            Op::CheckNotHole => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.load64(M::T1, EMPTY_BITS);
                self.asm.cmp(held, M::T1);
                self.asm.b_cond(Cond::Eq, out);
            }
            // An `[[IsHTMLDDA]]` object leaves, anything that is no object passes on its tag.
            Op::CheckDetectable => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                let fine = self.asm.label();
                self.asm
                    .cmp_upper_word(M::T1, held, (TAG_OBJECT >> 32) as u32);
                self.asm.b_cond(Cond::Ne, fine);
                self.object_address(held, M::T4);
                self.asm.ldrb(M::T2, M::T4, contract::OBJECT_FLAGS as i32);
                self.asm.tbnz(M::T2, contract::OBJECT_UNDETECTABLE_BIT, out);
                self.asm.bind(fine);
            }

            // objects
            Op::ObjectAddress => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T1);
                self.object_address(held, into);
                self.write(id, into);
            }
            Op::LoadShape => {
                let address = self.record_address_in(id, 1, M::T1)?;
                let into = self.destination(id, M::T0);
                self.asm.ldr_w(into, address, contract::OBJECT_SHAPE as i32);
                self.write(id, into);
            }
            Op::LoadField { slot, capacity } => {
                let address = self.record_address_in(id, 1, M::T1)?;
                let into = self.destination(id, M::T0);
                self.field(address, slot, capacity, into);
                self.write(id, into);
            }

            Op::CheckObject => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm
                    .cmp_upper_word(M::T1, held, (TAG_OBJECT >> 32) as u32);
                self.asm.b_cond(Cond::Ne, out);
            }
            // `null` and `undefined` are the two singletons at the bottom, one subtraction and one
            // unsigned compare. An object's tag. Its layout where the field names one.
            Op::CheckFieldType { layout } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                let fine = self.asm.label();
                self.asm.load64(M::T1, UNDEFINED);
                self.asm.sub(M::T1, held, M::T1);
                self.asm.cmp_imm(M::T1, 1);
                self.asm.b_cond(Cond::Ls, fine);
                self.asm
                    .cmp_upper_word(M::T1, held, (TAG_OBJECT >> 32) as u32);
                self.asm.b_cond(Cond::Ne, out);
                if layout != contract::NONE_ID {
                    self.object_address(held, M::T2);
                    self.asm.ldr_w(M::T2, M::T2, contract::OBJECT_SHAPE as i32);
                    self.cmp_w_constant(M::T2, layout as i32);
                    self.asm.b_cond(Cond::Ne, out);
                }
                self.asm.bind(fine);
            }
            Op::FitField {
                owner,
                rep,
                layout,
                body,
                when,
            } => self.fit_field(id, owner, rep, layout, body, when)?,
            // A promise the body's dependencies keep, nothing to do.
            Op::KnownLayout { .. } => {}
            // The same compare, leaving the other way, a key that is an object has a `toString` to
            // run.
            Op::CheckNotObject => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm
                    .cmp_upper_word(M::T1, held, (TAG_OBJECT >> 32) as u32);
                self.asm.b_cond(Cond::Eq, out);
            }
            // The layout against each layout and one branch after the last, since a site's layouts
            // form no pattern a predictor learns ([`Machine::cmp_w_unless_equal`]).
            Op::CheckShapes(ref shapes) => {
                let address = self.record_address_in(id, 1, M::T1)?;
                self.asm
                    .ldr_w(M::T3, address, contract::OBJECT_SHAPE as i32);
                let out = self.exit(id)?;
                for (at, &shape) in shapes.iter().enumerate() {
                    if at > 0 {
                        self.asm.load32(M::T1, shape);
                        self.asm.cmp_w_unless_equal(M::T3, M::T1, M::T0);
                    } else if shape < 4096 {
                        self.asm.cmp_imm_w(M::T3, shape);
                    } else {
                        self.asm.load32(M::T1, shape);
                        self.asm.cmp_w(M::T3, M::T1);
                    }
                }
                self.asm.b_cond(Cond::Ne, out);
            }
            // Nothing on any prototype chain reshaped since the site learned where a name lives.
            Op::CheckGeneration(generation) => {
                let out = self.exit(id)?;
                self.asm.ldr_w(M::T0, M::JS_WORLD, World::PROTOS);
                self.asm.load32(M::T1, generation);
                self.asm.cmp_w(M::T0, M::T1);
                self.asm.b_cond(Cond::Ne, out);
            }
            Op::CheckNameEpoch(epoch) => {
                let out = self.exit(id)?;
                self.asm.ldr_w(M::T0, M::JS_WORLD, World::NAME_EPOCH);
                self.asm.load32(M::T1, epoch);
                self.asm.cmp_w(M::T0, M::T1);
                self.asm.b_cond(Cond::Ne, out);
            }
            // A slot of an object the site names, the prototype a method was found on.
            Op::LoadFieldOf {
                holder,
                slot,
                capacity,
            } => {
                self.asm.load64(M::T0, TAG_OBJECT | u64::from(holder));
                self.object_address(M::T0, M::T4);
                let into = self.destination(id, M::T0);
                self.field(M::T4, slot, capacity, into);
                self.write(id, into);
            }
            // The layout into a register the field reads leave alone, compared with each case in
            // turn, the commonest first, as the site's line holds it.
            Op::LoadPolymorphic { ref cases } => {
                let address = self.record_address(id, 1)?;
                self.asm
                    .ldr_w(M::T5, address, contract::OBJECT_SHAPE as i32);
                let out = self.exit(id)?;
                let done = self.asm.label();
                let into = self.destination(id, M::T0);
                for case in cases {
                    let next = self.asm.label();
                    // A layout's number in the compare itself where it fits, as `CheckShapes` has
                    // it.
                    self.cmp_w_constant(M::T5, case.shape as i32);
                    self.asm.b_cond(Cond::Ne, next);
                    if case.holder == FieldCase::OWN {
                        self.field(address, case.slot, case.capacity, into);
                    } else if case.holder == FieldCase::ABSENT {
                        self.asm.load64(into, UNDEFINED);
                    } else {
                        self.asm.load64(M::T0, TAG_OBJECT | u64::from(case.holder));
                        self.object_address(M::T0, M::T4);
                        self.field(M::T4, case.slot, case.capacity, into);
                    }
                    self.asm.b(done);
                    self.asm.bind(next);
                }
                self.asm.b(out);
                self.asm.bind(done);
                self.write(id, into);
            }
            // The receiver's layout's base against each case's, the layout, its base out of the
            // world's table, and the field where the case's base has it.
            Op::LoadByBase { ref cases } => {
                let address = self.record_address(id, 1)?;
                self.asm
                    .ldr_w(M::T5, address, contract::OBJECT_SHAPE as i32);
                self.asm.ldr(M::T1, M::JS_WORLD, World::SHAPE_BASES);
                self.asm.ldr_w_indexed(M::T5, M::T1, M::T5);
                let out = self.exit(id)?;
                let done = self.asm.label();
                let into = self.destination(id, M::T0);
                for case in cases {
                    let next = self.asm.label();
                    self.cmp_w_constant(M::T5, case.base as i32);
                    self.asm.b_cond(Cond::Ne, next);
                    self.field(address, case.slot, case.capacity, into);
                    self.asm.b(done);
                    self.asm.bind(next);
                }
                self.asm.b(out);
                self.asm.bind(done);
                self.write(id, into);
            }
            // The value first, then the layout against each case, the store and the card. A case
            // that adds checks the run's room, growing it out of line.
            Op::StorePolymorphic { ref cases } => {
                let back = self.asm.label();
                self.asm.bind(back);
                let value = self.read(self.input(id, 1)?, M::T0);
                if value != M::T0 {
                    self.asm.mov(M::T0, value);
                }
                let object = self.read(self.input(id, 0)?, M::T5);
                if object != M::T5 {
                    self.asm.mov(M::T5, object);
                }
                self.object_address(M::T5, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
                let out = self.exit(id)?;
                let (done, added) = (self.asm.label(), self.asm.label());
                for case in cases {
                    let next = self.asm.label();
                    // The layout is in `T1`, which `cmp_w_constant` makes a large number in.
                    if M::compare_immediate(case.shape) {
                        self.asm.cmp_imm_w(M::T1, case.shape);
                    } else {
                        self.asm.load32(M::T2, case.shape);
                        self.asm.cmp_w(M::T1, M::T2);
                    }
                    self.asm.b_cond(Cond::Ne, next);
                    if case.adds() {
                        self.asm.ldrb(M::T2, M::T4, contract::OBJECT_FORM as i32);
                        self.asm.tbz(M::T2, contract::OBJECT_EXTENSIBLE_BIT, out);
                        self.asm.ldrb(M::T2, M::T4, contract::OBJECT_FLAGS as i32);
                        self.asm.tbnz(M::T2, contract::OBJECT_PROTOTYPE_BIT, out);
                        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_DATA as i32);
                        self.names_in_layout(M::T2, out);
                    }
                    match contract::slot_place(case.slot, case.capacity) {
                        SlotPlace::Record(offset) => self.asm.str(M::T0, M::T4, offset),
                        SlotPlace::Spilled { index, .. } => {
                            let short = if case.adds() {
                                let grow = self.asm.label();
                                self.outlines.push((
                                    grow,
                                    back,
                                    Outline::Grow(case.slot + 1),
                                    self.current,
                                    self.at,
                                ));
                                grow
                            } else {
                                out
                            };
                            self.spilled_run(M::T4, case.capacity, M::T3, M::T2, index, short);
                            self.asm.str(M::T0, M::T3, (8 * index) as i32);
                        }
                    }
                    if case.adds() {
                        self.asm.load32(M::T2, case.to);
                        self.asm.str_w(M::T2, M::T4, contract::OBJECT_SHAPE as i32);
                    }
                    self.asm.b(if case.adds() { added } else { done });
                    self.asm.bind(next);
                }
                self.asm.b(out);
                // A case that adds writes a layout too, so its object is remembered whatever the
                // value.
                let stored = self.input(id, 1)?;
                if cases.iter().any(|case| case.adds()) {
                    let after = self.asm.label();
                    self.asm.bind(added);
                    if !self.writes_fresh() {
                        self.emit_barrier(Cage::Objects, M::T5, None);
                    }
                    self.asm.b(after);
                    self.asm.bind(done);
                    if !self.holds_no_reference(stored) && !self.writes_fresh() {
                        let held = self.asks_of_value(stored).then_some(M::T0);
                        self.emit_barrier(Cage::Objects, M::T5, held);
                    }
                    self.asm.bind(after);
                } else {
                    self.asm.bind(done);
                    self.barrier_of_value(Cage::Objects, stored, M::T0, M::T5);
                }
            }
            // Names all in its layout, extensible and nobody's prototype, what a layout change
            // needs.
            Op::CheckPlain => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.object_address(held, M::T4);
                let out = self.exit(id)?;
                self.asm.ldrb(M::T1, M::T4, contract::OBJECT_FORM as i32);
                self.asm.tbz(M::T1, contract::OBJECT_EXTENSIBLE_BIT, out);
                self.asm.ldrb(M::T1, M::T4, contract::OBJECT_FLAGS as i32);
                self.asm.tbnz(M::T1, contract::OBJECT_PROTOTYPE_BIT, out);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.names_in_layout(M::T1, out);
            }
            // `o.x = v` adding `x`, the run grown out of line where it has no room yet.
            Op::AddField {
                slot,
                to,
                capacity,
                room,
            } => {
                let object = self.read(self.input(id, 0)?, M::T0);
                self.asm.mov(M::T5, object);
                let back = self.asm.label();
                self.asm.bind(back);
                self.object_address(M::T5, M::T4);
                let (base, offset) = match contract::slot_place(slot, capacity) {
                    SlotPlace::Record(offset) => (M::T4, offset),
                    SlotPlace::Spilled { index, .. } => {
                        let grow = self.asm.label();
                        self.spilled_run(M::T4, capacity, M::T3, M::T1, index, grow);
                        // Room for the slot itself, whatever the layouts said when the body was
                        // built.
                        let room = if room == 0 { 0 } else { room.max(index + 1) };
                        let spilled = capacity.spilled_at() as i32;
                        self.outlines.push((
                            grow,
                            back,
                            Outline::Spill {
                                count: slot + 1,
                                room,
                                spilled,
                            },
                            self.current,
                            self.at,
                        ));
                        (M::T3, (8 * index) as i32)
                    }
                };
                let value = self.read(self.input(id, 1)?, M::T1);
                self.asm.str(value, base, offset);
                self.asm.load32(M::T1, to);
                self.asm.str_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
                // Always, the object now names its new layout, whatever the value is.
                self.note_written(Cage::Objects);
            }
            Op::StoreField { slot, capacity } => {
                // The object's handle is kept for the barrier only where the value may be a
                // reference.
                let barrier = !self.holds_no_reference(self.input(id, 1)?) && !self.writes_fresh();
                // In `T0` and `T1` alone, so no x86-64 temporary is named
                // (`Convention::js_through`).
                let address = if let Some(address) = self.graph.node(id).inputs.get(2).copied() {
                    self.read(address, M::T1)
                } else {
                    let held = self.read(self.input(id, 0)?, M::T0);
                    self.object_address(held, M::T1);
                    M::T1
                };
                let value = self.read(self.input(id, 1)?, M::T0);
                match contract::slot_place(slot, capacity) {
                    SlotPlace::Record(offset) => self.asm.str(value, address, offset),
                    SlotPlace::Spilled { index, .. } => {
                        // The run has the slot, see `Lowering::field`.
                        self.asm.ldr(M::T1, address, capacity.spilled_at() as i32);
                        self.asm.str(value, M::T1, (index * 8) as i32);
                    }
                }
                if barrier {
                    // The object's handle for the barrier, read once the store is made, its own
                    // register, or `T1` from its frame word, it was kept in `T5` across the store.
                    let handle = self.read(self.input(id, 0)?, M::T1);
                    self.barrier_of_value(Cage::Objects, self.input(id, 1)?, value, handle);
                }
            }
            // `a.length` on an array, the data word says it is one, and the length is beside it.
            Op::ArrayLength => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                // Proved an array where this stands ([`Graph::known_arrays`]), nothing to ask.
                let known = self.graph.known_arrays.contains_key(&id);
                if !known {
                    self.asm.asr_imm(M::T1, held, 48);
                    self.cmp_tag(M::T1, TAG_OBJECT);
                    self.asm.b_cond(Cond::Ne, out);
                }
                self.object_address(held, M::T3);
                if !known {
                    self.asm.ldr_w(M::T1, M::T3, contract::OBJECT_DATA as i32);
                    self.asm.cmp_imm_w(M::T1, contract::DATA_ARRAY);
                    self.asm.b_cond(Cond::Ne, out);
                }
                self.asm
                    .ldr_w(M::T1, M::T3, contract::OBJECT_DATA_WORD as i32);
                // Past a positive thirty-two-bit integer the length is a double.
                self.asm.tbnz(M::T1, 31, out);
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::T1);
                self.write(id, into);
            }
            Op::CoerceThis { global } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.asm.mov(M::T5, held);
                let (done, wrap) = (self.asm.label(), self.asm.label());
                let into = self.destination(id, M::T0);
                self.asm.asr_imm(M::T1, M::T5, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.mov(into, M::T5);
                self.asm.b_cond(Cond::Eq, done);
                self.asm.load64(M::T1, UNDEFINED);
                self.asm.sub(M::T1, M::T5, M::T1);
                self.asm.cmp_imm(M::T1, 1);
                self.asm.b_cond(Cond::Hi, wrap);
                self.asm.load64(into, TAG_OBJECT | u64::from(global));
                self.asm.b(done);
                self.asm.bind(wrap);
                self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
                self.asm.mov(M::ARG[1], M::T5);
                self.call_address(self.runtime.coerce_this);
                self.unless_threw();
                self.asm.mov(into, M::RET);
                self.asm.bind(done);
                self.write(id, into);
            }
            // The scope a function closed over, its record's scope field.
            Op::ClosureScope => {
                let callee = self.read(self.input(id, 0)?, M::T0);
                self.object_address(callee, M::T4);
                let into = self.destination(id, M::T0);
                self.asm
                    .ldr_w(into, M::T4, contract::OBJECT_FUNCTION_SCOPE as i32);
                self.tag_scope(into);
                self.write(id, into);
            }
            Op::TypeOfTag { names } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.asm.mov(M::T5, held);
                // Still a guard to the graph, though every value is answered here now.
                let _ = self.exit(id)?;
                let into = self.destination(id, M::T0);
                let done = self.asm.label();
                let labels: Vec<_> = (0..8).map(|_| self.asm.label()).collect();
                // A double is below every tag. An integer is the one tag above them that is a
                // number.
                self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(M::T5, M::T1);
                self.asm.b_cond(Cond::Lo, labels[3]);
                self.asm.asr_imm(M::T1, M::T5, 48);
                for (tag, which) in [
                    (TAG_INT, 3),
                    (contract::TAG_STRING, 4),
                    (contract::TAG_SYMBOL, 5),
                    (contract::TAG_BIGINT, 6),
                ] {
                    self.cmp_tag(M::T1, tag);
                    self.asm.b_cond(Cond::Eq, labels[which]);
                }
                let object = self.asm.label();
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Eq, object);
                // The singletons, `undefined`, then `null`, then the two booleans.
                self.asm.load64(M::T2, UNDEFINED);
                self.asm.cmp(M::T5, M::T2);
                self.asm.b_cond(Cond::Eq, labels[0]);
                self.asm.load64(M::T2, contract::NULL);
                self.asm.cmp(M::T5, M::T2);
                self.asm.b_cond(Cond::Eq, labels[1]);
                self.asm.b(labels[2]);
                self.asm.bind(object);
                self.object_address(M::T5, M::T4);
                self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T2, contract::DATA_FUNCTION);
                self.asm.b_cond(Cond::Eq, labels[7]);
                // Of a proxy, the flag says whether it is over a function.
                self.asm.cmp_imm_w(M::T2, contract::DATA_PROXY);
                self.asm.b_cond(Cond::Ne, labels[1]);
                self.asm.ldrb(M::T2, M::T4, contract::OBJECT_FLAGS as i32);
                self.asm
                    .tbnz(M::T2, contract::OBJECT_CALLABLE_EXOTIC_BIT, labels[7]);
                self.asm.b(labels[1]);
                for (which, &label) in labels.iter().enumerate() {
                    self.asm.bind(label);
                    self.asm
                        .load64(into, contract::TAG_STRING | u64::from(names[which]));
                    self.asm.b(done);
                }
                self.asm.bind(done);
                self.write(id, into);
            }
            // The record's initializer, an object, or `undefined` for none.
            Op::Initializer => {
                let callee = self.read(self.input(id, 0)?, M::T0);
                self.object_address(callee, M::T4);
                self.asm
                    .ldr_w(M::T1, M::T4, contract::OBJECT_FUNCTION_STATE as i32);
                self.asm.load64(M::T4, self.runtime.functions as u64);
                self.asm.load32(M::T3, contract::FUNCTION_SIZE as u32);
                self.asm.umaddl(M::T4, M::T1, M::T3, M::T4);
                self.asm
                    .ldr_w(M::T1, M::T4, contract::FUNCTION_INITIALIZER as i32);
                let into = self.destination(id, M::T0);
                let (none, done) = (self.asm.label(), self.asm.label());
                self.asm.load32(M::T2, u32::MAX);
                self.asm.cmp_w(M::T1, M::T2);
                self.asm.b_cond(Cond::Eq, none);
                self.asm.movz(M::T2, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T2, M::T1);
                self.asm.b(done);
                self.asm.bind(none);
                self.asm.load64(into, UNDEFINED);
                self.asm.bind(done);
                self.write(id, into);
            }
            // An object, a function, a bound one, with no arguments of its own and of the target,
            // what the bound-call thunk asks, and its `this`. The empty value for anything else.
            Op::BoundThis { target } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let (out, done) = (self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, out);
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_FUNCTION);
                self.asm.b_cond(Cond::Ne, out);
                self.asm
                    .ldr_w(M::T1, M::T4, contract::OBJECT_FUNCTION_STATE as i32);
                self.asm.load64(M::T4, self.runtime.functions as u64);
                self.asm.load32(M::T3, contract::FUNCTION_SIZE as u32);
                self.asm.umaddl(M::T4, M::T1, M::T3, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::FUNCTION_KIND as i32);
                self.asm.cmp_imm_w(M::T1, contract::FUNCTION_BOUND);
                self.asm.b_cond(Cond::Ne, out);
                self.asm
                    .ldr(M::T1, M::T4, contract::FUNCTION_BOUND_ARGS as i32);
                self.asm.cbnz(M::T1, out);
                self.asm
                    .ldr_w(M::T1, M::T4, contract::FUNCTION_BOUND_TARGET as i32);
                self.asm.load32(M::T2, target);
                self.asm.cmp_w(M::T1, M::T2);
                self.asm.b_cond(Cond::Ne, out);
                let into = self.destination(id, M::T0);
                self.asm
                    .ldr(into, M::T4, contract::FUNCTION_BOUND_THIS as i32);
                self.asm.b(done);
                self.asm.bind(out);
                self.asm.load64(into, EMPTY_BITS);
                self.asm.bind(done);
                self.write(id, into);
            }
            Op::ParentScope => {
                self.scope_record(self.input(id, 0)?, M::T4);
                let into = self.destination(id, M::T0);
                self.asm.ldr_w(into, M::T4, contract::SCOPE_PARENT as i32);
                self.tag_scope(into);
                self.write(id, into);
            }
            Op::ScopeValues { known } => {
                let into = self.destination(id, M::T0);
                if known == 0 {
                    // In the scope itself, no load of where they are.
                    self.scope_record(self.input(id, 0)?, M::T4);
                    self.asm.add_imm(into, M::T4, contract::SCOPE_VALUES as u32);
                } else {
                    self.asm.load64(into, known);
                }
                self.write(id, into);
            }
            Op::ScopeVar { index } => {
                let values = self.read(self.input(id, 0)?, M::T4);
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, values, (index * 8) as i32);
                self.write(id, into);
            }
            // The scope's handle is read only for the barrier ([`Lowering::writes_fresh`]).
            Op::StoreScopeVar { index } => {
                let stored = self.input(id, 2)?;
                let barrier = !self.holds_no_reference(stored) && !self.writes_fresh();
                if barrier {
                    let scope = self.read(self.input(id, 0)?, M::T0);
                    self.asm.mov_w(M::T5, scope);
                }
                let values = self.read(self.input(id, 1)?, M::T4);
                let value = self.read(stored, M::T0);
                self.asm.str(value, values, (index * 8) as i32);
                if barrier {
                    self.barrier(Cage::Scopes, stored);
                }
            }

            // The mask shifted by the kind byte, its low bit the answer.
            Op::CheckElementsKind { mask, empty, .. } => {
                let address = self.record_address_in(id, 1, M::T1)?;
                let out = self.exit(id)?;
                // A run with no elements has none to read, whatever its kind.
                let passed = empty.then(|| self.asm.label());
                if let Some(passed) = passed {
                    self.asm
                        .ldr(M::T0, address, contract::OBJECT_ELEMENTS as i32);
                    self.asm.ldr_w(M::T0, M::T0, contract::ELEMENTS_LENGTH);
                    self.asm.cbz_w(M::T0, passed);
                }
                self.asm
                    .ldrb(M::T1, address, contract::OBJECT_ELEMENTS_KIND as i32);
                // One kind is a compare, a run of kinds a subtraction and a compare.
                let (low, high) = (
                    mask.trailing_zeros(),
                    31u32.saturating_sub(mask.leading_zeros()),
                );
                if mask != 0 && mask >> low == (1 << (high - low + 1)) - 1 {
                    if low == high {
                        self.asm.cmp_imm_w(M::T1, low);
                        self.asm.b_cond(Cond::Ne, out);
                    } else {
                        self.asm.sub_imm_w(M::T1, M::T1, low);
                        self.asm.cmp_imm_w(M::T1, high - low);
                        self.asm.b_cond(Cond::Hi, out);
                    }
                } else {
                    self.asm.load32(M::T0, mask);
                    self.asm.lsr_w(M::T0, M::T0, M::T1, M::T3);
                    self.asm.tbz(M::T0, 0, out);
                }
                if let Some(passed) = passed {
                    self.asm.bind(passed);
                }
            }
            Op::LoadElements => {
                let address = self.record_address_in(id, 1, M::T1)?;
                let into = self.destination(id, M::T0);
                self.asm
                    .ldr(into, address, contract::OBJECT_ELEMENTS as i32);
                self.write(id, into);
            }
            // The run's length, out of its header, one load off the run's pointer.
            Op::LoadLength => {
                let run = self.read(self.input(id, 0)?, M::T1);
                let into = self.destination(id, M::T0);
                self.asm.ldr_w(into, run, contract::ELEMENTS_LENGTH);
                self.write(id, into);
            }
            // Unsigned, so a negative index fails as a large one does, a known length an immediate.
            Op::CheckBounds => {
                let index = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                match self.graph.node(self.input(id, 1)?).op {
                    Op::Int32Constant(length) if M::compare_immediate(length as u32) => {
                        self.asm.cmp_imm_w(index, length as u32);
                        self.asm.b_cond(Cond::Hs, out);
                    }
                    // A power-of-two length is a mask test, always a logical immediate.
                    Op::Int32Constant(length) if length > 0 && length & (length - 1) == 0 => {
                        self.asm
                            .tst_imm_w(index, !(length as u32 - 1))
                            .ok_or("the bits above a power of two are a mask")?;
                        self.asm.b_cond(Cond::Ne, out);
                    }
                    _ => {
                        let length = self.read(self.input(id, 1)?, M::T1);
                        self.asm.cmp_w(index, length);
                        self.asm.b_cond(Cond::Hs, out);
                    }
                }
            }
            // The run's owner is live here, and `hoist` never lifts a load across a collection
            // point.
            Op::LoadElement { doubles } => {
                let elements = self.read(self.input(id, 0)?, M::T1);
                let into = self.destination(id, M::T0);
                if doubles && self.graph.raw_doubles {
                    // A double run's word made the value the engine holds, the hole its empty
                    // value, a double boxed as every double is.
                    let (double, number, done) =
                        (self.asm.label(), self.asm.label(), self.asm.label());
                    self.when_double_run(elements, M::T3, double);
                    self.load_element(into, elements, self.input(id, 1)?);
                    self.asm.b(done);
                    self.asm.bind(double);
                    self.load_element(into, elements, self.input(id, 1)?);
                    self.asm.load64(M::T3, contract::HOLE_NAN);
                    self.asm.cmp(into, M::T3);
                    self.asm.b_cond(Cond::Ne, number);
                    self.asm.load64(into, EMPTY_BITS);
                    self.asm.b(done);
                    self.asm.bind(number);
                    self.asm.fmov_to_d(M::FT0, into);
                    self.box_double(M::FT0, into, false, M::T3);
                    self.asm.bind(done);
                } else {
                    self.load_element(into, elements, self.input(id, 1)?);
                }
                self.write(id, into);
            }
            // A double out of a double run, a load. Out of a run of values' words, where it may be
            // one, the word unboxed. A hole leaves, or is read as the NaN it is.
            Op::LoadDoubleElement { tagged, hole } => {
                let elements = self.read(self.input(id, 0)?, M::T1);
                let into = self.destination_f(id, M::FT0);
                let hole = if hole == Hole::Leaves {
                    Some(self.exit(id)?)
                } else {
                    None
                };
                let (words, done) = (self.asm.label(), self.asm.label());
                if tagged {
                    self.asm.ldr_w(M::T3, elements, contract::ELEMENTS_CAPACITY);
                    self.asm
                        .tbz(M::T3, contract::ELEMENTS_DOUBLE.trailing_zeros(), words);
                    let cold = Cold::TaggedElement {
                        tagged: words,
                        back: done,
                        elements,
                        index: self.input(id, 1)?,
                        into,
                        hole,
                    };
                    self.colds.push((cold, self.at));
                }
                self.load_double(into, elements, self.input(id, 1)?, hole);
                self.asm.bind(done);
                self.write_f(id, into);
            }

            // A full run, or none yet, is grown out of line and the append tried again from the
            // top. A run that cannot be grown leaves from there.
            Op::ArrayPush { shape, doubles, .. } => {
                // A run of doubles' own bits taken only where the build said one may come. Anywhere
                // else one leaves, by the check of its bit below.
                let raw = self.graph.raw_doubles && doubles;
                let no_doubles = self.graph.raw_doubles && !doubles;
                #[expect(
                    clippy::map_err_ignore,
                    reason = "an integer that does not fit carries nothing beyond what the message says"
                )]
                let count = u32::try_from(node.inputs.len() - 1)
                    .map_err(|_| "a push of four billion values")?;
                let array = self.read(self.input(id, 0)?, M::T5);
                if array != M::T5 {
                    self.asm.mov(M::T5, array);
                }
                let out = self.exit(id)?;
                let (grow, again, done) = (self.asm.label(), self.asm.label(), self.asm.label());
                let into = self.destination(id, M::T0);
                self.outlines
                    .push((grow, again, Outline::GrowRun(count), self.current, self.at));
                // A lone value that only a run of values takes as it is asks for the dense run's
                // kind ahead of the store, in the word the form byte is read in, which holds the
                // kind byte too, and has it widened out of line.
                let lone = self.input(id, 1)?;
                let ahead = count == 1
                    && !raw
                    && !self.holds_int32(lone)
                    && self.graph.node(lone).ty != Type::Number;
                self.asm.bind(again);
                self.object_address(M::T5, M::T4);
                self.layout_or(id, shape, out);
                let form = if ahead { M::T2 } else { M::T1 };
                if ahead {
                    self.asm.ldr_w(form, M::T4, contract::OBJECT_FORM as i32);
                } else {
                    self.asm.ldrb(form, M::T4, contract::OBJECT_FORM as i32);
                }
                self.asm.tbz(form, contract::OBJECT_EXTENSIBLE_BIT, out);
                self.no_elements_or(out);
                // The run in `T1` and its header in `T0`, the length and above it the capacity. A
                // run with no elements is grown too. The header is read and written whole, so the
                // next push's read does not wait on a partial write.
                self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.ldr(M::T0, M::T1, contract::ELEMENTS_LENGTH);
                if no_doubles {
                    // Every flag a push takes no run with is in the capacity word's top five bits,
                    // a double run's among them. One test, told apart out of line.
                    const _: () = assert!(
                        contract::ELEMENTS_SHARED
                            | contract::ELEMENTS_DOUBLE
                            | contract::ELEMENTS_RAW
                            | contract::ELEMENTS_SPARSE
                            | contract::ELEMENTS_NOT_DENSE
                            == u32::MAX << contract::ELEMENTS_SHARED.trailing_zeros(),
                        "the run flags are the capacity word's top bits"
                    );
                    let flagged = self.asm.label();
                    self.asm.lsr_imm(
                        M::T3,
                        M::T0,
                        contract::ELEMENTS_CAPACITY_SHIFT
                            + contract::ELEMENTS_SHARED.trailing_zeros(),
                    );
                    self.asm.cbnz(M::T3, flagged);
                    self.colds
                        .push((Cold::RunFlags { flagged, grow, out }, self.at));
                } else {
                    self.asm
                        .tbnz(M::T0, contract::ELEMENTS_CAPACITY_SHIFT + 31, grow);
                    // A literal's shared run has no room of its own, grown, it is the array's.
                    self.asm.tbnz(
                        M::T0,
                        contract::ELEMENTS_CAPACITY_SHIFT
                            + contract::ELEMENTS_SHARED.trailing_zeros(),
                        grow,
                    );
                }
                if ahead {
                    // A kind at least a packed run of values', any of the kind byte's bits from
                    // its own up.
                    const _: () = assert!(
                        contract::ELEMENTS_PACKED.is_power_of_two(),
                        "the kinds from a packed run of values' up are the bits from its own up"
                    );
                    let (widen, admitted) = (self.asm.label(), self.asm.label());
                    self.asm
                        .tst_imm_w(
                            form,
                            (0xff & !(contract::ELEMENTS_PACKED - 1))
                                << (8 * (contract::OBJECT_ELEMENTS_KIND - contract::OBJECT_FORM)),
                        )
                        .ok_or("the kind byte's mask")?;
                    self.asm.b_cond(Cond::Eq, widen);
                    self.asm.bind(admitted);
                    let cold = Cold::AdmitKind {
                        widen,
                        back: admitted,
                        input: lone,
                    };
                    self.colds.push((cold, self.at));
                }
                self.asm.mov_w(M::T2, M::T0);
                self.asm
                    .ldr_w(M::T3, M::T4, contract::OBJECT_DATA_WORD as i32);
                // Equal to the run's, the length is below the most a dense run holds, and the length
                // and the count stay an int32.
                self.asm.cmp(M::T2, M::T3);
                self.asm.b_cond(Cond::Ne, out);
                // Room for every value, the length and the count within the capacity, in `T3`.
                self.asm
                    .lsr_imm(M::T3, M::T0, contract::ELEMENTS_CAPACITY_SHIFT);
                if raw {
                    self.asm
                        .and_imm_w(M::T3, M::T3, !contract::ELEMENTS_DOUBLE)
                        .ok_or("the capacity without the double bit")?;
                }
                let single = count == 1;
                if single {
                    self.asm.cmp(M::T2, M::T3);
                    self.asm.b_cond(Cond::Hs, grow);
                } else {
                    self.asm.add_imm(M::T0, M::T2, count);
                    self.asm.cmp(M::T0, M::T3);
                    self.asm.b_cond(Cond::Hi, grow);
                }
                // Each value into the cell at the length, the kind widened as an element store
                // does, a widening run converted out of line.
                for at in 1..=count as usize {
                    let input = self.input(id, at)?;
                    let (double, convert, landed, values, relanded, start, next) = (
                        self.asm.label(),
                        self.asm.label(),
                        self.asm.label(),
                        self.asm.label(),
                        self.asm.label(),
                        self.asm.label(),
                        self.asm.label(),
                    );
                    if !single {
                        self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
                        if raw {
                            self.asm.ldr(M::T0, M::T1, contract::ELEMENTS_LENGTH);
                        }
                    }
                    self.asm.bind(start);
                    if raw {
                        self.asm.tbnz(
                            M::T0,
                            contract::ELEMENTS_CAPACITY_SHIFT
                                + contract::ELEMENTS_DOUBLE.trailing_zeros(),
                            double,
                        );
                    }
                    let value = self.read(input, M::T3);
                    self.asm.mov(M::T3, value);
                    self.asm.str_indexed(M::T3, M::T1, M::T2);
                    self.asm.add_imm(M::T2, M::T2, 1);
                    if raw || at == count as usize {
                        // The header, its length raised by the values stored since it was last
                        // written. Written last, so the next push's read does not wait on the other
                        // stores.
                        let since = if raw { 1 } else { count };
                        if !raw && !single {
                            self.asm.ldr(M::T0, M::T1, contract::ELEMENTS_LENGTH);
                        }
                        self.asm
                            .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
                        self.asm.add_imm(M::T0, M::T0, since);
                        self.asm.str(M::T0, M::T1, contract::ELEMENTS_LENGTH);
                    }
                    if raw {
                        // A run that takes the value as it is goes on to the next one directly.
                        self.admit_kind_to(input, M::T3, M::T4, M::T1, M::T0, Some(convert), next)?;
                        self.asm.b(next);
                        self.outlines.push((
                            convert,
                            landed,
                            Outline::ConvertRun(Convert::Of(M::T3)),
                            self.current,
                            self.at,
                        ));
                        self.asm.bind(landed);
                        self.object_address(M::T5, M::T4);
                        self.asm
                            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
                        self.asm.b(next);
                        // A double run, the value's double, or, for a value that is no number, the
                        // run made one of values and this value again. The length stays in `T2`.
                        self.asm.bind(double);
                        let other = (!self.graph.node(input).ty.is_number()).then_some(values);
                        // The value read into registers the run is read into again, the header
                        // kept.
                        self.double_of(input, M::FT0, other, (M::T3, M::T1))?;
                        self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
                        self.asm.str_d_indexed(M::FT0, M::T1, M::T2);
                        self.asm.add_imm(M::T2, M::T2, 1);
                        self.asm
                            .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
                        self.asm.add_imm(M::T0, M::T0, 1);
                        self.asm.str(M::T0, M::T1, contract::ELEMENTS_LENGTH);
                        if other.is_some() {
                            self.asm.b(next);
                            self.outlines.push((
                                values,
                                relanded,
                                Outline::ConvertRun(Convert::Values),
                                self.current,
                                self.at,
                            ));
                            self.asm.bind(relanded);
                            self.object_address(M::T5, M::T4);
                            self.asm
                                .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
                            self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
                            self.asm.ldr(M::T0, M::T1, contract::ELEMENTS_LENGTH);
                            self.asm.b(start);
                        }
                        self.asm.bind(next);
                    } else if !ahead {
                        self.admit_kind_or(input, M::T3, M::T4, M::T1, M::T0, None)?;
                    }
                }
                // The new length is the answer, taken before the barrier uses `T2` and `T3`.
                if !self.alloc.unread(id) {
                    self.asm.mov_w(into, M::T2);
                }
                // One barrier for them all, where any of them could be a reference.
                let mut references = false;
                for at in 1..=count as usize {
                    references |= !self.holds_no_reference(self.input(id, at)?);
                }
                if references {
                    self.note_written(Cage::Objects);
                }
                self.asm.bind(done);
                self.write(id, into);
            }
            Op::StoreElementAppend { .. } if let Some(filling) = self.fills_literal(id) => {
                self.fill_literal(id, filling)?;
            }
            Op::StoreElementAppend { shape, doubles, .. } => {
                self.filling = None;
                // As `ArrayPush`'s, a double run leaves where the build said none comes.
                let raw = self.graph.raw_doubles && doubles;
                let no_doubles = self.graph.raw_doubles && !doubles;
                let array = self.read(self.input(id, 0)?, M::T5);
                if array != M::T5 {
                    self.asm.mov(M::T5, array);
                }
                let out = self.exit(id)?;
                let (grow, again, store) = (self.asm.label(), self.asm.label(), self.asm.label());
                self.outlines
                    .push((grow, again, Outline::GrowRun(1), self.current, self.at));
                self.asm.bind(again);
                self.object_address(M::T5, M::T4);
                self.layout_or(id, shape, out);
                self.asm.ldrb(M::T1, M::T4, contract::OBJECT_FORM as i32);
                self.asm.tbz(M::T1, contract::OBJECT_EXTENSIBLE_BIT, out);
                self.no_elements_or(out);
                // The index, a cell of the run, or the run's length. A run not made yet is made for
                // the first.
                let index = self.read(self.input(id, 1)?, M::T3);
                self.asm.mov_w(M::T3, index);
                self.asm.ldr(M::T0, M::T4, contract::OBJECT_ELEMENTS as i32);
                // The header in `T1`, read once and written whole as a push's ([`Op::ArrayPush`]),
                // the length in `T2`.
                self.asm.ldr(M::T1, M::T0, contract::ELEMENTS_LENGTH);
                self.asm
                    .tbnz(M::T1, contract::ELEMENTS_CAPACITY_SHIFT + 31, grow);
                // A literal's shared run has no room of its own, grown, it is the array's.
                self.asm.tbnz(
                    M::T1,
                    contract::ELEMENTS_CAPACITY_SHIFT + contract::ELEMENTS_SHARED.trailing_zeros(),
                    grow,
                );
                if no_doubles {
                    self.asm.tbnz(
                        M::T1,
                        contract::ELEMENTS_CAPACITY_SHIFT
                            + contract::ELEMENTS_DOUBLE.trailing_zeros(),
                        out,
                    );
                }
                self.asm.mov_w(M::T2, M::T1);
                self.asm.cmp(M::T3, M::T2);
                self.asm.b_cond(Cond::Lo, store);
                self.asm.b_cond(Cond::Ne, out);
                // One past the run, the index its length, room in it, the run one longer, and the
                // array's length raised where the run now passes it.
                self.asm
                    .lsr_imm(M::T2, M::T1, contract::ELEMENTS_CAPACITY_SHIFT);
                if raw {
                    self.asm
                        .and_imm_w(M::T2, M::T2, !contract::ELEMENTS_DOUBLE)
                        .ok_or("the capacity without the double bit")?;
                }
                self.asm.cmp(M::T3, M::T2);
                self.asm.b_cond(Cond::Hs, grow);
                self.asm.add_imm(M::T1, M::T1, 1);
                self.asm.str(M::T1, M::T0, contract::ELEMENTS_LENGTH);
                self.asm.add_imm(M::T2, M::T3, 1);
                self.asm
                    .ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
                self.asm.tbnz(M::T1, 30, out);
                self.asm.cmp_w(M::T1, M::T2);
                self.asm.b_cond(Cond::Hs, store);
                self.asm
                    .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
                self.asm.bind(store);
                let input = self.input(id, 2)?;
                let (double, convert, values, done) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
                if raw {
                    self.when_double_run(M::T1, M::T2, double);
                }
                // The value into the cell, then the elements kind widened to admit it, a smi run
                // that becomes a double one converted out of line, the value with it.
                let value = self.read(input, M::T0);
                self.asm.mov(M::T2, value);
                self.asm.str_indexed(M::T2, M::T1, M::T3);
                self.admit_kind_or(input, M::T2, M::T4, M::T1, M::T0, raw.then_some(convert))?;
                self.barrier(Cage::Objects, input);
                if raw {
                    self.asm.b(done);
                    self.outlines.push((
                        convert,
                        done,
                        Outline::ConvertRun(Convert::Of(M::T2)),
                        self.current,
                        self.at,
                    ));
                    // A double run takes the value's double, a value that is no number converts the
                    // run.
                    self.asm.bind(double);
                    let other = (!self.graph.node(input).ty.is_number()).then_some(values);
                    self.double_of(input, M::FT0, other, (M::T0, M::T2))?;
                    self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
                    self.asm.str_d_indexed(M::FT0, M::T1, M::T3);
                    if other.is_some() {
                        self.outlines.push((
                            values,
                            again,
                            Outline::ConvertRun(Convert::Values),
                            self.current,
                            self.at,
                        ));
                    }
                    self.asm.bind(done);
                }
            }
            Op::ArrayPop { shape } => {
                let array = self.read(self.input(id, 0)?, M::T5);
                if array != M::T5 {
                    self.asm.mov(M::T5, array);
                }
                let out = self.exit(id)?;
                let into = self.destination(id, M::T0);
                let (empty, done) = (self.asm.label(), self.asm.label());
                self.object_address(M::T5, M::T4);
                self.layout_or(id, shape, out);
                self.asm.ldrb(M::T1, M::T4, contract::OBJECT_FORM as i32);
                self.asm.tbz(M::T1, contract::OBJECT_EXTENSIBLE_BIT, out);
                self.no_elements_or(out);
                self.asm.ldr(M::T0, M::T4, contract::OBJECT_ELEMENTS as i32);
                // The header in `T1`, read and written whole as in [`Op::ArrayPush`]. Elements with
                // no run read a zero length.
                self.asm.ldr(M::T1, M::T0, contract::ELEMENTS_LENGTH);
                // A literal's shared run is the engine's to make the array's own first.
                self.asm.tbnz(
                    M::T1,
                    contract::ELEMENTS_CAPACITY_SHIFT + contract::ELEMENTS_SHARED.trailing_zeros(),
                    out,
                );
                if self.graph.raw_doubles {
                    self.asm.tbnz(
                        M::T1,
                        contract::ELEMENTS_CAPACITY_SHIFT
                            + contract::ELEMENTS_DOUBLE.trailing_zeros(),
                        out,
                    );
                }
                self.asm.mov_w(M::T2, M::T1);
                self.asm
                    .ldr_w(M::T3, M::T4, contract::OBJECT_DATA_WORD as i32);
                self.asm.cmp(M::T2, M::T3);
                self.asm.b_cond(Cond::Ne, out);
                self.asm.cbz_w(M::T2, empty);
                self.asm.sub_imm_w(M::T2, M::T2, 1);
                self.asm.ldr_indexed(M::T3, M::T0, M::T2);
                self.asm.load64(M::T5, EMPTY_BITS);
                self.asm.cmp(M::T3, M::T5);
                self.asm.b_cond(Cond::Eq, out);
                self.asm
                    .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
                self.asm.sub_imm(M::T1, M::T1, 1);
                self.asm.str(M::T1, M::T0, contract::ELEMENTS_LENGTH);
                self.asm.mov(into, M::T3);
                self.asm.b(done);
                self.asm.bind(empty);
                self.asm.load64(into, UNDEFINED);
                self.asm.bind(done);
                self.write(id, into);
            }
            // `pop`'s checks, then the first value out and the rest moved down.
            Op::ArrayShift { shape } => {
                let array = self.read(self.input(id, 0)?, M::T5);
                if array != M::T5 {
                    self.asm.mov(M::T5, array);
                }
                let out = self.exit(id)?;
                let into = self.destination(id, M::T0);
                let (empty, moved, again, done) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.object_address(M::T5, M::T4);
                self.layout_or(id, shape, out);
                self.asm.ldrb(M::T1, M::T4, contract::OBJECT_FORM as i32);
                self.asm.tbz(M::T1, contract::OBJECT_EXTENSIBLE_BIT, out);
                self.no_elements_or(out);
                self.asm.ldr(M::T0, M::T4, contract::OBJECT_ELEMENTS as i32);
                // The header in `T1`, read and written whole as in [`Op::ArrayPush`]. Elements with
                // no run read a zero length.
                self.asm.ldr(M::T1, M::T0, contract::ELEMENTS_LENGTH);
                // A literal's shared run is the engine's to make the array's own first.
                self.asm.tbnz(
                    M::T1,
                    contract::ELEMENTS_CAPACITY_SHIFT + contract::ELEMENTS_SHARED.trailing_zeros(),
                    out,
                );
                if self.graph.raw_doubles {
                    self.asm.tbnz(
                        M::T1,
                        contract::ELEMENTS_CAPACITY_SHIFT
                            + contract::ELEMENTS_DOUBLE.trailing_zeros(),
                        out,
                    );
                }
                self.asm.mov_w(M::T2, M::T1);
                self.asm
                    .ldr_w(M::T3, M::T4, contract::OBJECT_DATA_WORD as i32);
                self.asm.cmp(M::T2, M::T3);
                self.asm.b_cond(Cond::Ne, out);
                self.asm.cbz_w(M::T2, empty);
                self.asm.ldr(M::T3, M::T0, 0);
                self.asm.load64(M::T5, EMPTY_BITS);
                self.asm.cmp(M::T3, M::T5);
                self.asm.b_cond(Cond::Eq, out);
                // A long run is trimmed at its front rather than moved (`Run::trim_front`), while
                // no cycle's helpers mark the runs.
                let moving = self.asm.label();
                self.asm.cmp_imm_w(M::T2, contract::TRIM_FROM);
                self.asm.b_cond(Cond::Lo, moving);
                self.asm.ldr(M::T5, M::JS_WORLD, World::RUNS);
                self.asm.ldr_w(M::T5, M::T5, contract::CAGE_CYCLING);
                self.asm.cbnz_w(M::T5, moving);
                self.asm.load64(M::T5, 1 | 1 << 32);
                self.asm.sub(M::T1, M::T1, M::T5);
                self.asm.str(M::T1, M::T0, 0);
                self.asm.load64(M::T5, 0);
                self.asm.str(M::T5, M::T0, contract::ELEMENTS_LENGTH);
                self.asm.add_imm(M::T0, M::T0, 8);
                self.asm.str(M::T0, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.sub_imm_w(M::T1, M::T2, 1);
                self.asm
                    .str_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
                self.asm.mov(into, M::T3);
                self.asm.b(done);
                self.asm.bind(moving);
                self.asm.sub_imm(M::T1, M::T1, 1);
                self.asm.str(M::T1, M::T0, contract::ELEMENTS_LENGTH);
                self.asm
                    .str_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
                // Each word into the place before it, four a turn.
                self.asm.add_shifted(M::T1, M::T0, M::T2, 3);
                self.asm.add_imm(M::T5, M::T0, 8);
                let (quads, single) = (self.asm.label(), self.asm.label());
                self.asm.bind(quads);
                self.asm.sub(M::T2, M::T1, M::T5);
                self.asm.cmp_imm(M::T2, 32);
                self.asm.b_cond(Cond::Lo, single);
                self.asm.ldr_q(M::FT0, M::T5, 0);
                self.asm.ldr_q(M::FT1, M::T5, 16);
                self.asm.str_q(M::FT0, M::T5, -8);
                self.asm.str_q(M::FT1, M::T5, 8);
                self.asm.add_imm(M::T5, M::T5, 32);
                self.asm.b(quads);
                self.asm.bind(single);
                self.asm.bind(again);
                self.asm.cmp(M::T5, M::T1);
                self.asm.b_cond(Cond::Hs, moved);
                self.asm.ldr(M::T2, M::T5, 0);
                self.asm.str(M::T2, M::T5, -8);
                self.asm.add_imm(M::T5, M::T5, 8);
                self.asm.b(again);
                self.asm.bind(moved);
                self.asm.mov(into, M::T3);
                self.asm.b(done);
                self.asm.bind(empty);
                self.asm.load64(into, UNDEFINED);
                self.asm.bind(done);
                self.write(id, into);
            }
            // The tag one of the singleton's, the object's or the symbol's, three of the four from
            // the singleton's up, the string's the one between.
            Op::CheckReference => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.lsr_imm(M::T1, held, 48);
                self.asm
                    .load32(M::T2, (contract::TAG_SINGLETON >> 48) as u32);
                self.asm.sub_w(M::T1, M::T1, M::T2);
                self.asm.cmp_imm_w(
                    M::T1,
                    ((contract::TAG_SYMBOL - contract::TAG_SINGLETON) >> 48) as u32,
                );
                self.asm.b_cond(Cond::Hi, out);
                self.asm.cmp_imm_w(
                    M::T1,
                    ((contract::TAG_STRING - contract::TAG_SINGLETON) >> 48) as u32,
                );
                self.asm.b_cond(Cond::Eq, out);
            }
            // A string where its hash word says it is the canonical one, first, being what such a
            // site mostly meets, and otherwise as `CheckReference`.
            Op::CheckIdentity => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                let (other, done) = (self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, contract::TAG_STRING);
                self.asm.b_cond(Cond::Ne, other);
                self.asm.mov_w(M::T2, held);
                self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_HASHES);
                self.asm.ldr_w_granule(M::T1, M::T1, M::T2);
                self.asm.tbz(M::T1, abi::INTERNED.trailing_zeros(), out);
                self.asm.b(done);
                self.asm.bind(other);
                self.asm.lsr_imm(M::T1, held, 48);
                self.asm
                    .load32(M::T2, (contract::TAG_SINGLETON >> 48) as u32);
                self.asm.sub_w(M::T1, M::T1, M::T2);
                self.asm.cmp_imm_w(
                    M::T1,
                    ((contract::TAG_SYMBOL - contract::TAG_SINGLETON) >> 48) as u32,
                );
                self.asm.b_cond(Cond::Hi, out);
                self.asm.bind(done);
            }
            Op::CheckCallee { code } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let expected = self.read(self.input(id, 1)?, M::T1);
                let out = self.exit(id)?;
                let same = self.asm.label();
                self.asm.cmp(held, expected);
                self.asm.b_cond(Cond::Eq, same);
                self.asm.mov(M::T5, held);
                self.check_code(M::T5, code, out);
                self.asm.bind(same);
            }
            Op::CheckCode { code } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.check_code(held, code, out);
            }
            Op::CheckClosure { .. } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let expected = self.read(self.input(id, 1)?, M::T1);
                let out = self.exit(id)?;
                self.asm.cmp(held, expected);
                self.asm.b_cond(Cond::Ne, out);
            }
            Op::CodeOf => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                let (none, done) = (self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, none);
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_FUNCTION);
                self.asm.b_cond(Cond::Ne, none);
                // The body, `NO_CODE` for a native or a bound function, the `-1` this answers for
                // anything that is not a function of bytecode.
                self.asm
                    .ldr_w(into, M::T4, contract::OBJECT_FUNCTION_CODE as i32);
                self.asm.b(done);
                self.asm.bind(none);
                self.asm.load32(into, u32::MAX);
                self.asm.bind(done);
                self.write(id, into);
            }
            Op::LoadElementHoley { doubles } => {
                let elements = self.read(self.input(id, 0)?, M::T1);
                let index = self.read(self.input(id, 1)?, M::T2);
                let length = self.read(self.input(id, 2)?, M::T4);
                let out = self.exit(id)?;
                let into = self.destination(id, M::T0);
                let (past, undefined, done) =
                    (self.asm.label(), self.asm.label(), self.asm.label());
                self.asm.cmp_w(index, length);
                self.asm.b_cond(Cond::Hs, past);
                self.asm.ldr_element(M::T5, elements, index, M::T3);
                // A double run's word, its hole's NaN read as the hole and not as a number.
                if doubles && self.graph.raw_doubles {
                    let values = self.asm.label();
                    self.asm.ldr_w(M::T3, elements, contract::ELEMENTS_CAPACITY);
                    self.asm
                        .tbz(M::T3, contract::ELEMENTS_DOUBLE.trailing_zeros(), values);
                    self.asm.load64(M::T4, contract::HOLE_NAN);
                    self.asm.cmp(M::T5, M::T4);
                    self.asm.b_cond(Cond::Eq, undefined);
                    self.asm.fmov_to_d(M::FT0, M::T5);
                    self.box_double(M::FT0, into, false, M::T3);
                    self.asm.b(done);
                    self.asm.bind(values);
                }
                self.asm.load64(M::T4, EMPTY_BITS);
                self.asm.cmp(M::T5, M::T4);
                self.asm.b_cond(Cond::Eq, undefined);
                self.asm.mov(into, M::T5);
                self.asm.b(done);
                self.asm.bind(past);
                self.asm.tbnz(index, 31, out);
                self.asm.bind(undefined);
                self.asm.load64(into, UNDEFINED);
                self.asm.bind(done);
                self.write(id, into);
            }
            // The data tag, then the kind byte of the slot's window. A write reads the kind and the
            // fixed byte after it as one halfword, the kind's, with zero above it.
            Op::CheckTypedView { kind, write } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_INTERNAL);
                self.asm.b_cond(Cond::Ne, out);
                let window = self.read(self.input(id, 1)?, M::T2);
                if window != M::T2 {
                    self.asm.mov(M::T2, window);
                }
                match (kind, write) {
                    (Some(kind), false) => {
                        self.asm.ldrb(M::T3, M::T2, contract::WINDOW_KIND as i32);
                        self.asm.cmp_imm_w(M::T3, u32::from(kind));
                        self.asm.b_cond(Cond::Ne, out);
                    }
                    (Some(kind), true) => {
                        self.asm.ldrh(M::T3, M::T2, contract::WINDOW_KIND as i32);
                        self.asm.cmp_imm_w(M::T3, u32::from(kind));
                        self.asm.b_cond(Cond::Ne, out);
                    }
                    (None, false) => {
                        self.asm.ldrb(M::T3, M::T2, contract::WINDOW_KIND as i32);
                        self.asm.cmp_imm_w(M::T3, u32::from(contract::WINDOW_NONE));
                        self.asm.b_cond(Cond::Eq, out);
                    }
                    (None, true) => return Err("a write to a view of any kind".into()),
                }
            }
            Op::ViewWindow => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.object_address(held, M::T4);
                let into = self.destination(id, M::T2);
                self.window_address(M::T4, into);
                self.write(id, into);
            }
            Op::ViewBase | Op::ViewLength => {
                let window = self.read(self.input(id, 1)?, M::T2);
                let into = self.destination(id, M::T0);
                if node.op == Op::ViewBase {
                    self.asm.ldr(into, window, contract::WINDOW_BASE as i32);
                } else {
                    self.asm.ldr_w(into, window, contract::WINDOW_LENGTH as i32);
                }
                self.write(id, into);
            }
            // An element at its width, the index made a whole register first. An integer for the
            // kinds whose every element fits one, a double for `Uint32`, `Float32`, `Float64`.
            Op::LoadTyped { kind } => {
                let base = self.read(self.input(id, 0)?, M::T3);
                let index = (self.input(id, 1)?, self.read(self.input(id, 1)?, M::T1));
                // Where x86-64 widens the index is the answer's own register or `T0`.
                if kind <= 5 {
                    let into = self.destination(id, M::T0);
                    let widened = if into == base { M::T0 } else { into };
                    match kind {
                        0 => self.by_word(
                            M::ldrsb_word,
                            M::ldrsb_indexed,
                            into,
                            base,
                            index,
                            widened,
                        ),
                        1 | 2 => {
                            self.by_word(M::ldrb_word, M::ldrb_indexed, into, base, index, widened);
                        }
                        3 => self.by_word(
                            M::ldrsh_word,
                            M::ldrsh_indexed,
                            into,
                            base,
                            index,
                            widened,
                        ),
                        4 => {
                            self.by_word(M::ldrh_word, M::ldrh_indexed, into, base, index, widened);
                        }
                        _ => self.by_word(
                            M::ldr_w_word,
                            M::ldr_w_indexed,
                            into,
                            base,
                            index,
                            widened,
                        ),
                    }
                    self.write(id, into);
                } else {
                    let into = self.destination_f(id, M::FT0);
                    match kind {
                        6 => {
                            self.by_word(
                                M::ldr_w_word,
                                M::ldr_w_indexed,
                                M::T0,
                                base,
                                index,
                                M::T0,
                            );
                            self.asm.ucvtf_w(into, M::T0);
                        }
                        7 => {
                            self.by_word(
                                M::ldr_s_word,
                                M::ldr_s_indexed,
                                M::FT1,
                                base,
                                index,
                                M::T0,
                            );
                            self.asm.fcvt_d_s(into, M::FT1);
                        }
                        _ => {
                            self.by_word(M::ldr_d_word, M::ldr_d_indexed, into, base, index, M::T0);
                        }
                    }
                    self.write_f(id, into);
                }
            }
            // The integer kinds keep the low bits of the integer, which is the language's modular
            // conversion. `Float32` rounds the double to single precision.
            Op::StoreTyped { kind } => {
                let value = self.input(id, 2)?;
                if kind <= 6 {
                    let held = self.read(value, M::T0);
                    let base = self.read(self.input(id, 0)?, M::T3);
                    let index = (self.input(id, 1)?, self.read(self.input(id, 1)?, M::T1));
                    // The index widened in whichever of `T0` and `T1` the value is not in, `T1` is
                    // free or the index's own, which is then widened where it is.
                    let widened = if held == M::T0 { M::T1 } else { M::T0 };
                    match kind {
                        0 | 1 => {
                            self.by_word(M::strb_word, M::strb_indexed, held, base, index, widened);
                        }
                        3 | 4 => {
                            self.by_word(M::strh_word, M::strh_indexed, held, base, index, widened);
                        }
                        5 | 6 => self.by_word(
                            M::str_w_word,
                            M::str_w_indexed,
                            held,
                            base,
                            index,
                            widened,
                        ),
                        _ => return Err("a clamped store is the engine's".into()),
                    }
                } else {
                    let held = self.read_f(value, M::FT0);
                    let base = self.read(self.input(id, 0)?, M::T3);
                    let index = (self.input(id, 1)?, self.read(self.input(id, 1)?, M::T1));
                    if kind == 7 {
                        self.asm.fcvt_s_d(M::FT1, held);
                        self.by_word(M::str_s_word, M::str_s_indexed, M::FT1, base, index, M::T0);
                    } else {
                        self.by_word(M::str_d_word, M::str_d_indexed, held, base, index, M::T0);
                    }
                }
            }
            Op::LoadRaw { kind, order } => self.load_raw(id, kind, order)?,
            Op::StoreRaw { kind, order } => self.store_raw(id, kind, order)?,
            Op::CheckString => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, contract::TAG_STRING);
                self.asm.b_cond(Cond::Ne, out);
            }
            // The header's top bit made -1 or 0, and 1 or'ed in where the length is not zero.
            Op::BigIntSign => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.asm.ldr(M::T1, M::JS_WORLD, World::BIGINTS);
                self.asm
                    .add_uxtw(M::T1, M::T1, held, contract::HANDLE_SHIFT);
                self.asm.ldr(M::T1, M::T1, 0);
                self.asm.cmp_zero_w(M::T1);
                self.asm.cset_w(M::T2, Cond::Ne);
                let into = self.destination(id, M::T0);
                self.asm.asr_imm(into, M::T1, 63);
                self.asm.orr_w(into, into, M::T2);
                self.write(id, into);
            }
            // The value checked to be a `Date` by its data tag.
            Op::CheckDate => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, out);
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_DATE);
                self.asm.b_cond(Cond::Ne, out);
            }
            Op::DateValue => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.object_address(held, M::T4);
                let into = self.destination_f(id, M::FT0);
                self.asm
                    .ldr_d(into, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                self.write_f(id, into);
            }
            Op::IsArray => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                let into = self.destination(id, M::T0);
                let (no, done) = (self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, no);
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                // A proxy over an array is one, the engine asks its target.
                self.asm.cmp_imm_w(M::T1, contract::DATA_PROXY);
                self.asm.b_cond(Cond::Eq, out);
                self.asm.cmp_imm_w(M::T1, contract::DATA_ARRAY);
                self.asm.cset_w(into, Cond::Eq);
                self.asm.b(done);
                self.asm.bind(no);
                self.asm.load32(into, 0);
                self.asm.bind(done);
                self.write(id, into);
            }
            Op::DataIs { tag, also } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T0);
                let (no, done) = (self.asm.label(), self.asm.label());
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, no);
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, tag);
                if also != DataAlso::Nothing {
                    self.asm.b_cond(Cond::Ne, no);
                }
                let answer = match also {
                    DataAlso::Nothing => Cond::Eq,
                    DataAlso::WordIs(word) => {
                        self.asm
                            .ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
                        self.asm.cmp_imm_w(M::T1, word);
                        Cond::Eq
                    }
                    DataAlso::WordHas(bits) | DataAlso::WordLacks(bits) => {
                        self.asm
                            .ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
                        self.asm
                            .tst_imm_w(M::T1, bits)
                            .ok_or_else(|| format!("no immediate for the data word bits {bits}"))?;
                        if matches!(also, DataAlso::WordHas(_)) {
                            Cond::Ne
                        } else {
                            Cond::Eq
                        }
                    }
                    DataAlso::PayloadTag(value_tag) => {
                        self.asm
                            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                        self.asm.asr_imm(M::T1, M::T1, 48);
                        self.cmp_tag(M::T1, value_tag);
                        Cond::Eq
                    }
                    // The five tags a wrapper's other values have are -6 to -2 once shifted.
                    DataAlso::PayloadNumber => {
                        self.asm
                            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                        self.asm.asr_imm(M::T1, M::T1, 48);
                        self.asm.add_imm(M::T1, M::T1, 6);
                        self.asm.cmp_imm(M::T1, 5);
                        Cond::Hi
                    }
                };
                self.asm.cset_w(into, answer);
                self.asm.b(done);
                self.asm.bind(no);
                self.asm.load32(into, 0);
                self.asm.bind(done);
                self.write(id, into);
            }
            // Nothing until the facts fail, a patch site.
            Op::CheckValid { .. } => {
                let out = self.exit(id)?;
                let at = self.asm.patch_site();
                self.valid_sites.push((at, out));
            }
            Op::CheckNotDebugging => {
                let out = self.exit(id)?;
                self.asm.ldr_w(M::T1, M::JS_WORLD, World::DEBUGGING);
                self.asm.cbnz_w(M::T1, out);
            }
            Op::CheckFastAccepted => {
                let out = self.exit(id)?;
                self.asm.ldr_w(M::T1, M::JS_WORLD, World::FAST_REFUSED);
                self.asm.cbnz_w(M::T1, out);
            }
            Op::UnitString => {
                let unit = self.read(self.input(id, 0)?, M::T1);
                let out = self.exit(id)?;
                self.asm.cmp_imm_w(unit, 0x100);
                self.asm.b_cond(Cond::Hs, out);
                let into = self.destination(id, M::T0);
                self.asm.ldr(M::T2, M::JS_WORLD, World::SINGLE_STRINGS);
                self.asm.ldr_element(into, M::T2, unit, M::T3);
                self.write(id, into);
            }
            // A non-canonical string's length, else `-1`, as `===` against a canonical string reads
            // it ([`Op::StrictEqualCanonical`]).
            Op::StringProbe => {
                let value = self.read(self.input(id, 0)?, M::T2);
                let done = self.asm.label();
                self.asm.load32(M::T0, u32::MAX);
                self.asm.asr_imm(M::T1, value, 48);
                self.cmp_tag(M::T1, contract::TAG_STRING);
                self.asm.b_cond(Cond::Ne, done);
                self.asm.mov_w(M::T4, value);
                self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_HASHES);
                self.asm.ldr_w_granule(M::T1, M::T1, M::T4);
                self.asm
                    .tst_imm_w(M::T1, abi::INTERNED)
                    .ok_or("one bit is a mask")?;
                self.asm.b_cond(Cond::Ne, done);
                self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_LENGTHS);
                self.asm.ldr_w_granule(M::T0, M::T1, M::T4);
                self.asm.bind(done);
                let into = self.destination(id, M::T0);
                if into != M::T0 {
                    self.asm.mov(into, M::T0);
                }
                self.write(id, into);
            }
            // A proved string's length, by its id.
            Op::StringUnitCount => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
                let into = self.destination(id, M::T0);
                self.asm.ldr_w_handle(into, M::T2, held, M::T3);
                self.write(id, into);
            }
            // The units word by the string's id, zero for a rope, which is laid out out of line
            // and read again.
            Op::StringUnits => {
                let string = self.read(self.input(id, 0)?, M::T0);
                let into = self.destination(id, M::T4);
                // The string copied to `T5`, which the outline keeps, only where needed.
                let held = if string == M::T0 || string == into {
                    self.asm.mov(M::T5, string);
                    M::T5
                } else {
                    string
                };
                let (back, flatten) = (self.asm.label(), self.asm.label());
                self.asm.bind(back);
                self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
                self.asm.ldr_element(into, M::T2, held, M::T3);
                self.asm.cmp_imm(into, 0);
                self.asm.b_cond(Cond::Eq, flatten);
                self.outlines
                    .push((flatten, back, Outline::Flatten(held), self.current, self.at));
                self.write(id, into);
            }
            Op::CharCodeAt { in_bounds } | Op::CodePointAt { in_bounds } => {
                let point = matches!(node.op, Op::CodePointAt { .. });
                // The operands where they are, only a surrogate test taking the index apart.
                let units = self.read(self.input(id, 2)?, M::T4);
                let length = self.read(self.input(id, 3)?, M::T5);
                let mut index = self.read(self.input(id, 1)?, M::T1);
                if point {
                    self.asm.mov_w(M::T3, index);
                    index = M::T3;
                }
                let outside = if in_bounds {
                    self.exit(id)?
                } else {
                    self.asm.label()
                };
                let (wide, tag, done) = (self.asm.label(), self.asm.label(), self.asm.label());
                self.asm.cmp_w(index, length);
                self.asm.b_cond(Cond::Hs, outside);
                self.asm.tbnz(units, 63, wide);
                self.asm.ldrb_word(M::T2, units, index, M::T3);
                self.asm.b(tag);
                self.asm.bind(wide);
                self.asm.lsl_imm(M::T4, units, 1);
                self.asm.lsr_imm(M::T4, M::T4, 1);
                self.asm.ldrh_word(M::T2, M::T4, index, M::T3);
                // A high surrogate with a low one after it is one code point. Only a two-byte
                // string has surrogates.
                if point {
                    self.asm
                        .and_imm_w(M::T1, M::T2, 0xfc00)
                        .ok_or("the surrogate mask")?;
                    self.asm.load32(M::T0, 0xd800);
                    self.asm.cmp_w(M::T1, M::T0);
                    self.asm.b_cond(Cond::Ne, tag);
                    self.asm.add_imm_w(M::T1, M::T3, 1);
                    self.asm.cmp_w(M::T1, length);
                    self.asm.b_cond(Cond::Hs, tag);
                    self.asm.ldrh_indexed(M::T1, M::T4, M::T1);
                    self.asm
                        .and_imm_w(M::T5, M::T1, 0xfc00)
                        .ok_or("the surrogate mask")?;
                    self.asm.load32(M::T0, 0xdc00);
                    self.asm.cmp_w(M::T5, M::T0);
                    self.asm.b_cond(Cond::Ne, tag);
                    // `(high - 0xD800) << 10 + (low - 0xDC00) + 0x10000`
                    self.asm.lsl_imm_w(M::T2, M::T2, 10);
                    self.asm.add_w(M::T2, M::T2, M::T1);
                    self.asm.load32(M::T1, (0xd800 << 10) + 0xdc00 - 0x1_0000);
                    self.asm.sub_w(M::T2, M::T2, M::T1);
                }
                self.asm.bind(tag);
                let into = self.destination(id, M::T0);
                if in_bounds {
                    // The bare unit, the bet left where the index was outside.
                    self.asm.mov_w(into, M::T2);
                } else {
                    self.asm.movz(M::T5, (TAG_INT >> 48) as u16, 48);
                    self.asm.orr(into, M::T5, M::T2);
                    self.asm.b(done);
                    self.asm.bind(outside);
                    self.asm
                        .load64(into, if point { UNDEFINED } else { CANONICAL_NAN });
                    self.asm.bind(done);
                }
                self.write(id, into);
            }
            Op::NameReceiver => {
                let into = self.destination(id, M::T0);
                self.asm.ldr(into, M::JS_WORLD, World::NAME_RECEIVER);
                self.write(id, into);
            }
            Op::CheckArray => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.object_address(held, M::T1);
                self.asm.ldr_w(M::T1, M::T1, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_ARRAY);
                self.asm.b_cond(Cond::Ne, out);
            }
            // The table's count, where there is a table, its first word's low half.
            Op::CollectionSize => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.object_address(held, M::T4);
                let into = self.destination(id, M::T0);
                let none = self.asm.label();
                self.asm
                    .ldr(M::T2, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                self.asm.load32(into, 0);
                self.asm.cmp_imm(M::T2, 0);
                self.asm.b_cond(Cond::Eq, none);
                self.asm.ldr_w(into, M::T2, contract::TABLE_LIVE);
                self.asm.bind(none);
                self.write(id, into);
            }
            // The tag and the kind beside it, read as one word and compared with one.
            Op::CheckCollection { kind } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.object_address(held, M::T4);
                self.asm.ldr(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.load64(
                    M::T2,
                    u64::from(contract::DATA_TABLE) | u64::from(kind) << 32,
                );
                self.asm.cmp(M::T1, M::T2);
                self.asm.b_cond(Cond::Ne, out);
            }
            // The iterator's table walked past holes from its place, as
            // `Engine::table_iterator_step`. A rebuilt table is followed out of line first.
            Op::TableNext { set, kind } => {
                let (again, settle, look, found, finished, gone, done) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.asm.bind(again);
                let held = self.read(self.input(id, 0)?, M::T5);
                if held != M::T5 {
                    self.asm.mov(M::T5, held);
                }
                let out = self.exit(id)?;
                self.outlines.push((
                    settle,
                    again,
                    Outline::SettleIterator,
                    self.current,
                    self.at,
                ));
                // A set's keys and its values are one thing, only whether it hands out entries is
                // asked of a set's.
                let bits = u32::from(kind) | if set { contract::ITERATOR_OF_SET } else { 0 };
                let asked = if set && u32::from(kind) != contract::ITERATOR_ENTRIES {
                    contract::ITERATOR_OF_SET | contract::ITERATOR_ENTRIES
                } else {
                    contract::ITERATOR_KIND | contract::ITERATOR_OF_SET
                };
                self.object_address(M::T5, M::T4);
                self.asm.ldr(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm.cmp_imm_w(M::T1, contract::DATA_TABLE_ITERATOR);
                self.asm.b_cond(Cond::Ne, out);
                self.asm.lsr_imm(M::T0, M::T1, 32);
                self.asm
                    .and_imm_w(M::T2, M::T0, asked)
                    .ok_or("the iterator's kind bits")?;
                self.asm.cmp_imm_w(M::T2, bits & asked);
                self.asm.b_cond(Cond::Ne, out);
                self.asm
                    .ldr(M::T2, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                self.asm.cmp_imm(M::T2, 0);
                self.asm.b_cond(Cond::Eq, gone);
                self.asm.ldr(M::T3, M::T2, contract::TABLE_NEXT);
                self.asm.cbnz(M::T3, settle);
                self.asm
                    .lsr_imm_w(M::T4, M::T0, contract::ITERATOR_ENTRY_SHIFT);
                // Never before the table's first live entry, the holes before it stepped over.
                self.asm.ldr_w(M::T1, M::T2, contract::TABLE_FIRST);
                self.asm.cmp_w(M::T4, M::T1);
                self.asm.csel(M::T4, M::T4, M::T1, Cond::Hs);
                self.asm.ldr_w(M::T3, M::T2, contract::TABLE_CAPACITY);
                // The buckets are two `u32`s an entry of room, a word each.
                self.asm.add_shifted(M::T3, M::T2, M::T3, 3);
                self.asm
                    .add_imm(M::T3, M::T3, contract::TABLE_BUCKETS as u32);
                self.asm.bind(look);
                self.asm.ldr_w(M::T0, M::T2, contract::TABLE_USED);
                self.asm.cmp_w(M::T4, M::T0);
                self.asm.b_cond(Cond::Hs, finished);
                if set {
                    self.asm.add(M::T1, M::T4, M::T4);
                } else {
                    self.asm.add_shifted(M::T1, M::T4, M::T4, 1);
                }
                self.asm.ldr_indexed(M::T0, M::T3, M::T1);
                self.asm.load64(M::T1, EMPTY_BITS);
                self.asm.cmp(M::T0, M::T1);
                self.asm.b_cond(Cond::Ne, found);
                self.asm.add_imm_w(M::T4, M::T4, 1);
                self.asm.b(look);
                // Past the last entry, the place where the walk ended, and no table.
                self.asm.bind(finished);
                self.object_address(M::T5, M::T2);
                self.place_iterator(M::T2, M::T4);
                self.asm.zero(M::T1);
                self.asm
                    .str(M::T1, M::T2, contract::OBJECT_DATA_PAYLOAD as i32);
                self.asm.bind(gone);
                self.asm.load64(M::T0, abi::DONE);
                self.asm.b(done);
                self.asm.bind(found);
                self.asm.add_imm_w(M::T4, M::T4, 1);
                self.object_address(M::T5, M::T2);
                self.place_iterator(M::T2, M::T4);
                self.asm.bind(done);
                self.write(id, M::T0);
            }
            // The collection's table into the iterator's payload, the table made out of line where
            // there is none, and the payload read again.
            Op::WalkTable => {
                let (again, fresh) = (self.asm.label(), self.asm.label());
                self.asm.bind(again);
                let collection = self.read(self.input(id, 1)?, M::T5);
                if collection != M::T5 {
                    self.asm.mov(M::T5, collection);
                }
                self.outlines
                    .push((fresh, again, Outline::FreshTable, self.current, self.at));
                self.object_address(M::T5, M::T4);
                self.asm
                    .ldr(M::T2, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                self.asm.cmp_imm(M::T2, 0);
                self.asm.b_cond(Cond::Eq, fresh);
                let iterator = self.read(self.input(id, 0)?, M::T0);
                self.object_address(iterator, M::T4);
                self.asm
                    .str(M::T2, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
            }
            // The entry one before the iterator's place, on the table it names, its second word.
            Op::TableValue => {
                let held = self.read(self.input(id, 0)?, M::T0);
                self.object_address(held, M::T4);
                let into = self.destination(id, M::T0);
                self.asm.ldr(M::T1, M::T4, contract::OBJECT_DATA as i32);
                self.asm
                    .lsr_imm(M::T1, M::T1, 32 + contract::ITERATOR_ENTRY_SHIFT);
                self.asm.sub_imm_w(M::T1, M::T1, 1);
                self.asm.add_shifted(M::T1, M::T1, M::T1, 1);
                self.asm
                    .ldr(M::T2, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                self.asm.ldr_w(M::T3, M::T2, contract::TABLE_CAPACITY);
                self.asm.add_shifted(M::T3, M::T2, M::T3, 3);
                self.asm
                    .add_imm(M::T3, M::T3, contract::TABLE_BUCKETS as u32 + 8);
                self.asm.ldr_indexed(into, M::T3, M::T1);
                self.write(id, into);
            }
            Op::CheckNoElements => {
                let out = self.exit(id)?;
                self.no_elements_or(out);
            }
            Op::CheckHoleFill { shape } => {
                let held = self.read(self.input(id, 0)?, M::T0);
                let out = self.exit(id)?;
                self.object_address(held, M::T4);
                self.layout_or(id, shape, out);
                self.asm.ldrb(M::T1, M::T4, contract::OBJECT_FORM as i32);
                self.asm.tbz(M::T1, contract::OBJECT_EXTENSIBLE_BIT, out);
                self.no_elements_or(out);
            }
            // The value first, and the run's kind widened where it may not take it. Then the store,
            // and the object's card.
            Op::WidenToNumbers { raw } => {
                let object = self.read(self.input(id, 0)?, M::T5);
                if object != M::T5 {
                    self.asm.mov(M::T5, object);
                }
                self.object_address(M::T5, M::T4);
                let done = self.asm.label();
                self.asm
                    .ldrb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                if raw {
                    // A smi run's or a number run's words made doubles' own bits, out of line.
                    let convert = self.asm.label();
                    self.asm.cmp_imm_w(M::T1, contract::ELEMENTS_PACKED_DOUBLE);
                    self.asm.b_cond(Cond::Lo, convert);
                    self.outlines.push((
                        convert,
                        done,
                        Outline::ConvertRun(Convert::Double),
                        self.current,
                        self.at,
                    ));
                } else {
                    self.widen_to_numbers(M::T4, M::T1, done);
                }
                self.asm.bind(done);
            }
            // A double's bits in as they are, a NaN that may be no canonical one stored as that out
            // of line.
            Op::StoreDoubleElement if self.graph.node(self.input(id, 2)?).repr == Repr::Float64 => {
                let value = self.input(id, 2)?;
                let held = self.read_f(value, M::FT0);
                let done = self.asm.label();
                if !self.nan_canonical(value) {
                    let nan = self.asm.label();
                    // `Unordered` for a NaN, as x86-64 says it in the parity flag.
                    self.asm.fcmp(held, held);
                    self.asm.b_cond(Cond::Unordered, nan);
                    self.colds.push((
                        Cold::CanonicalNan {
                            nan,
                            back: done,
                            node: id,
                        },
                        self.at,
                    ));
                }
                let run = self.read(self.input(id, 0)?, M::T1);
                self.store_double(held, run, self.input(id, 1)?);
                self.asm.bind(done);
            }
            // Any other value's double.
            Op::StoreDoubleElement => {
                let value = self.input(id, 2)?;
                let held = if self.nan_canonical(value) {
                    self.read_f(value, M::FT0)
                } else {
                    self.double_of(value, M::FT0, None, (M::T0, M::T3))?;
                    M::FT0
                };
                let run = self.read(self.input(id, 0)?, M::T1);
                self.store_double(held, run, self.input(id, 1)?);
            }
            Op::StoreElement { admit, doubles, .. } => {
                // A run that may be a double one, or one the store may make one, a smi run it makes
                // a double one is converted, and the store goes on as the double run's.
                let by_value =
                    admit == Admit::Double || (self.graph.raw_doubles && admit == Admit::Value);
                let raw = doubles || by_value;
                // Where the run is converted out of line, the store starts again.
                let retry = self.asm.label();
                self.asm.bind(retry);
                // The object's handle and address kept only where the store may widen or reference.
                if admit != Admit::None || raw || !self.holds_no_reference(self.input(id, 3)?) {
                    let object = self.read(self.input(id, 0)?, M::T5);
                    if object != M::T5 {
                        self.asm.mov(M::T5, object);
                    }
                    if admit != Admit::None {
                        self.object_address(M::T5, M::T4);
                    }
                }
                let (double, convert, values, done) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                if raw {
                    let run = self.read(self.input(id, 1)?, M::T1);
                    self.when_double_run(run, M::T3, double);
                }
                let value = self.read(self.input(id, 3)?, M::T0);
                if admit != Admit::None {
                    self.admit_kind_or(
                        self.input(id, 3)?,
                        value,
                        M::T4,
                        M::T1,
                        M::T2,
                        by_value.then_some(convert),
                    )?;
                }
                let run = self.read(self.input(id, 1)?, M::T1);
                self.store_element(value, run, self.input(id, 2)?);
                self.barrier(Cage::Objects, self.input(id, 3)?);
                if raw {
                    self.asm.b(done);
                    if by_value {
                        self.outlines.push((
                            convert,
                            retry,
                            Outline::ConvertRun(Convert::Of(value)),
                            self.current,
                            self.at,
                        ));
                    }
                    // A double run, the value's double, or, for a value that is no number, the run
                    // made one of values first.
                    self.asm.bind(double);
                    let other =
                        (!self.graph.node(self.input(id, 3)?).ty.is_number()).then_some(values);
                    self.double_of(self.input(id, 3)?, M::FT0, other, (M::T2, M::T3))?;
                    let run = self.read(self.input(id, 1)?, M::T1);
                    self.store_double(M::FT0, run, self.input(id, 2)?);
                    if other.is_some() {
                        self.outlines.push((
                            values,
                            retry,
                            Outline::ConvertRun(Convert::Values),
                            self.current,
                            self.at,
                        ));
                    }
                    self.asm.bind(done);
                }
            }

            // calls
            Op::Construct { argc } => self.construct(id, argc)?,
            Op::Invoke { argc } => self.invoke(id, argc, false),
            Op::CallJs { code, argc } => self.invoke_known(id, code, argc),
            Op::GeneratorResume { realm } => self.generator_resume(id, realm)?,
            Op::GeneratorStepped => self.generator_stepped(id)?,
            Op::GeneratorNext {
                realm,
                shape,
                capacity,
            } => self.generator_next(id, realm, shape, contract::Capacity::full(capacity))?,
            Op::AsyncGeneratorNext { realm, next, asked } => {
                self.async_generator_next(id, realm, next, asked)?;
            }
            Op::SuperConstruct { argc } => self.super_construct(id, argc),
            Op::ConstructCall { argc } => self.invoke(id, argc, true),
            Op::ConstructFor { argc } => self.invoke_for(id, argc),
            Op::CallNative {
                native,
                function,
                realm,
                argc,
            } => self.native_direct(id, native, function, realm, argc),
            Op::CallSpec {
                spec,
                function,
                realm,
                argc,
                receiver,
            } => self.spec_direct(id, spec, function, realm, argc, receiver),
            // The doorbell, almost always silent, a load and a branch, and nothing kept in a
            // register across the loop.
            Op::Poll | Op::TierPoll { .. } => {
                let (poll, back) = (self.asm.label(), self.asm.label());
                if let Op::TierPoll { code, .. } = node.op {
                    // The body's heat, one less where it is above zero, and the engine asked
                    // where that makes it zero, the subtraction's flags say both.
                    let disabled = self.asm.label();
                    self.asm.ldr(M::T1, M::JS_WORLD, World::TIER_HEAT);
                    let at = if code < 4096 {
                        (code * 4) as i32
                    } else {
                        self.asm.load32(M::T0, code);
                        self.asm.add_uxtw(M::T1, M::T1, M::T0, 2);
                        0
                    };
                    self.asm.ldr_w(M::T0, M::T1, at);
                    self.asm.subs_imm_w(M::T0, M::T0, 1);
                    self.asm.b_cond(Cond::Lt, disabled);
                    self.asm.str_w(M::T0, M::T1, at);
                    self.asm.b_cond(Cond::Eq, poll);
                    self.asm.bind(disabled);
                }
                self.asm.ldr_w(M::T1, M::JS_WORLD, World::DOORBELL);
                // A loop's jump back is the doorbell's own branch.
                match self.jump_after(id) {
                    Some(on) => {
                        self.asm.cbz_w(M::T1, on);
                        self.asm.b(poll);
                    }
                    None => self.asm.cbnz_w(M::T1, poll),
                }
                self.asm.bind(back);
                let outline = if let Op::TierPoll { code, osr, turn } = node.op {
                    Outline::TierPoll(code, osr, turn)
                } else {
                    Outline::Poll
                };
                self.outlines
                    .push((poll, back, outline, self.current, self.at));
            }
            // A promise from the window, pending or fulfilled, fresh so its value needs no barrier.
            Op::NewPromise { shape, fulfilled } => {
                self.take_from_window(shape, contract::Capacity::full(0), UNDEFINED);
                let status = if fulfilled {
                    contract::PROMISE_FULFILLED
                } else {
                    0
                };
                self.asm.load64(
                    M::T2,
                    u64::from(contract::DATA_PROMISE) | u64::from(status) << 32,
                );
                self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                if fulfilled {
                    let value = self.read(self.input(id, 0)?, M::T2);
                    self.asm
                        .str(value, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                }
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            Op::NewObject {
                shape,
                capacity,
                uninitialized,
                data,
            } => {
                let filler = (!self.stored_whole.contains(&id)).then_some(if uninitialized {
                    EMPTY_BITS
                } else {
                    UNDEFINED
                });
                self.take_from_window_filled(shape, capacity, filler);
                if data != 0 {
                    self.asm.load64(M::T2, data);
                    self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                }
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            // An array literal's array, room asked first, then run and object taken with no call
            // between, the constants written in.
            Op::NewArray {
                shape,
                capacity,
                slots,
                kind,
                values,
            } => {
                let granules = 1 + capacity;
                let record = contract::OBJECT_HEAD_GRANULES + u32::from(slots);
                let (objects, runs) = (contract::window_of(record), contract::window_of(granules));
                let (refill, back) = (self.asm.label(), self.asm.label());
                self.asm.bind(back);
                self.asm
                    .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(objects));
                self.asm
                    .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(objects));
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_imm_w(M::T2, record);
                self.asm.b_cond(Cond::Lo, refill);
                self.asm.ldr(M::T5, M::JS_WORLD, World::RUNS);
                self.asm.ldr_w(M::T1, M::T5, contract::window_cursor(runs));
                self.asm.ldr_w(M::T2, M::T5, contract::window_limit(runs));
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_imm_w(M::T2, granules);
                self.asm.b_cond(Cond::Lo, refill);
                self.outlines.push((
                    refill,
                    back,
                    Outline::RefillArray(record, granules),
                    self.current,
                    self.at,
                ));
                self.asm.add_imm_w(M::T2, M::T1, granules);
                self.asm.str_w(M::T2, M::T5, contract::window_cursor(runs));
                self.asm
                    .add_uxtw(M::T5, M::T5, M::T1, contract::HANDLE_SHIFT);
                // Its elements for inputs (`opt::literals`), a literal made where its last element
                // was appended, the elements written into the run it is made with.
                let elements = self.graph.node(id).inputs.len();
                let length = (values.len() + elements) as u64;
                // A literal of a double kind, where double runs hold doubles' own bits, its
                // constants written as doubles, the hole its word, and the run's bit set.
                let double = matches!(
                    u32::from(kind),
                    contract::ELEMENTS_PACKED_DOUBLE | contract::ELEMENTS_HOLEY_DOUBLE
                );
                let marked = if double {
                    u64::from(contract::ELEMENTS_DOUBLE) << 32
                } else {
                    0
                };
                self.asm
                    .load64(M::T2, (u64::from(capacity) << 32 | length) | marked);
                self.asm.str(M::T2, M::T5, 0);
                if double {
                    let words: Vec<u64> = values.iter().map(|&bits| double_word(bits)).collect();
                    self.literal_constants(&words);
                } else {
                    self.literal_constants(&values);
                }
                // The record is not made yet and the run is this array's alone, no barrier.
                for at in 0..elements {
                    let input = self.input(id, at)?;
                    let offset = 8 + 8 * (values.len() + at) as i32;
                    if double {
                        self.double_of(input, M::FT0, None, (M::T2, M::T3))?;
                        self.asm.str_d(M::FT0, M::T5, offset);
                    } else {
                        let value = self.read(input, M::T0);
                        self.asm.str(value, M::T5, offset);
                    }
                }
                self.asm.add_imm(M::T5, M::T5, 8);
                self.take_array(shape, contract::Capacity::full(slots), M::T5, kind, length);
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
                self.filling = Some(Filling {
                    array: id,
                    length: length as u32,
                    capacity,
                    kind,
                });
            }
            // A literal's array of its shared run, made by the engine where there is none.
            Op::NewSharedArray {
                shape,
                slots,
                length,
                place,
                code,
                index,
            } => {
                let record = contract::OBJECT_HEAD_GRANULES + u32::from(slots);
                let objects = contract::window_of(record);
                let (refill, share, back) = (self.asm.label(), self.asm.label(), self.asm.label());
                self.asm.bind(back);
                self.asm.load64(M::T5, place);
                self.asm.ldr(M::T5, M::T5, 0);
                self.asm.cmp_imm(M::T5, 0);
                self.asm.b_cond(Cond::Eq, share);
                self.asm
                    .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(objects));
                self.asm
                    .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(objects));
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_imm_w(M::T2, record);
                self.asm.b_cond(Cond::Lo, refill);
                self.outlines.push((
                    refill,
                    back,
                    Outline::Refill(record, contract::window_of(record)),
                    self.current,
                    self.at,
                ));
                self.outlines.push((
                    share,
                    back,
                    Outline::ShareLiteral(code, index),
                    self.current,
                    self.at,
                ));
                self.take_blank(shape, contract::Capacity::full(slots), UNDEFINED);
                self.asm.str(M::T5, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.load64(
                    M::T2,
                    u64::from(contract::DATA_ARRAY) | u64::from(length) << 32,
                );
                self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                self.asm.movz(
                    M::T2,
                    (contract::ELEMENTS_PACKED_SMI | contract::ELEMENTS_COW) as u16,
                    0,
                );
                self.asm
                    .strb(M::T2, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            // `new Array(length)`, room first, a run of holes, then the object pointed at it.
            Op::NewArrayOfLength {
                shape,
                slots,
                double,
                room,
            } => {
                let record = contract::OBJECT_HEAD_GRANULES + u32::from(slots);
                let out = if room { None } else { Some(self.exit(id)?) };
                let input = self.input(id, 0)?;
                let (refill, back, fill, filled) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.asm.bind(back);
                let length = self.read(input, M::T0);
                self.asm.mov_w(M::T0, length);
                if let Some(out) = out {
                    self.asm.cmp_imm_w(M::T0, contract::ARRAY_OF_LENGTH_ROOM);
                    self.asm.b_cond(Cond::Hi, out);
                } else {
                    // Room for no more than generated code bumps, an append past it grows the run.
                    self.asm.load32(M::T1, contract::ARRAY_OF_LENGTH_ROOM);
                    self.asm.cmp_w(M::T0, M::T1);
                    self.asm.csel(M::T0, M::T1, M::T0, Cond::Hi);
                }
                // The run's granules, before any compare, an `add` sets the flags on x64.
                self.asm.add_imm_w(M::T3, M::T0, 1);
                let objects = contract::window_of(record);
                self.asm
                    .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(objects));
                self.asm
                    .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(objects));
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_imm_w(M::T2, record);
                self.asm.b_cond(Cond::Lo, refill);
                // The run's window is the one its size says, and that is read as it runs.
                self.asm.ldr(M::T5, M::JS_WORLD, World::RUNS);
                self.window_of_sized(M::T3, M::T5, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
                self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_w(M::T2, M::T3);
                self.asm.b_cond(Cond::Lo, refill);
                self.outlines.push((
                    refill,
                    back,
                    Outline::RefillArrayT3(record),
                    self.current,
                    self.at,
                ));
                self.asm.add_w(M::T2, M::T1, M::T3);
                self.asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
                self.asm
                    .add_uxtw(M::T5, M::T5, M::T1, contract::HANDLE_SHIFT);
                // The header, the length, then the capacity, the double bit on it for a double run.
                // Zero long where the array is only room.
                self.asm.lsl_imm(M::T2, M::T0, 32);
                if !room {
                    self.asm.orr(M::T2, M::T2, M::T0);
                }
                if double {
                    self.asm
                        .load64(M::T1, u64::from(contract::ELEMENTS_DOUBLE) << 32);
                    self.asm.orr(M::T2, M::T2, M::T1);
                }
                self.asm.str(M::T2, M::T5, 0);
                self.asm.add_imm(M::T5, M::T5, 8);
                self.asm.load64(
                    M::T2,
                    if double {
                        contract::HOLE_NAN
                    } else {
                        EMPTY_BITS
                    },
                );
                self.asm.mov_w(M::T1, M::T0);
                self.asm.bind(fill);
                self.asm.cbz_w(M::T1, filled);
                self.asm.sub_imm_w(M::T1, M::T1, 1);
                self.asm.str_indexed(M::T2, M::T5, M::T1);
                self.asm.b(fill);
                self.asm.bind(filled);
                self.take_blank(shape, contract::Capacity::full(slots), UNDEFINED);
                self.asm.str(M::T5, M::T4, contract::OBJECT_ELEMENTS as i32);
                let packed = if double {
                    contract::ELEMENTS_PACKED_DOUBLE
                } else {
                    contract::ELEMENTS_PACKED_SMI
                };
                if room {
                    // Zero long, and so packed.
                    self.asm.load64(M::T2, u64::from(contract::DATA_ARRAY));
                    self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                    self.asm.movz(M::T2, packed as u16, 0);
                } else {
                    self.asm.lsl_imm(M::T2, M::T0, 32);
                    self.asm.load64(M::T3, u64::from(contract::DATA_ARRAY));
                    self.asm.orr(M::T2, M::T2, M::T3);
                    self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                    // Holey smis, packed where it is empty, a smi kind, a double one for a double
                    // run, holey where the length is not zero.
                    self.asm.cmp_imm_w(M::T0, 0);
                    self.asm.cset_w(M::T2, Cond::Ne);
                    self.asm.add_imm_w(M::T2, M::T2, packed);
                }
                self.asm
                    .strb(M::T2, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            // A rest parameter's array, the caller's words copied into its run.
            Op::RestArray { shape, slots, from } => {
                let record = contract::OBJECT_HEAD_GRANULES + u32::from(slots);
                let out = self.exit(id)?;
                let (words, count) = (self.input(id, 0)?, self.input(id, 1)?);
                let (refill, back, copy, copied, none, counted) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.asm.bind(back);
                let held = self.read(count, M::T0);
                self.asm.mov_w(M::T0, held);
                self.asm.cmp_imm_w(M::T0, from);
                self.asm.b_cond(Cond::Lt, none);
                self.asm.sub_imm_w(M::T0, M::T0, from);
                self.asm.b(counted);
                self.asm.bind(none);
                self.asm.movz(M::T0, 0, 0);
                self.asm.bind(counted);
                self.asm.cmp_imm_w(M::T0, contract::ARRAY_OF_LENGTH_ROOM);
                self.asm.b_cond(Cond::Hi, out);
                // The run's granules, before any compare, an `add` sets the flags on x64.
                self.asm.add_imm_w(M::T3, M::T0, 1);
                let objects = contract::window_of(record);
                self.asm
                    .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(objects));
                self.asm
                    .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(objects));
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_imm_w(M::T2, record);
                self.asm.b_cond(Cond::Lo, refill);
                self.asm.ldr(M::T5, M::JS_WORLD, World::RUNS);
                self.window_of_sized(M::T3, M::T5, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
                self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_w(M::T2, M::T3);
                self.asm.b_cond(Cond::Lo, refill);
                self.outlines.push((
                    refill,
                    back,
                    Outline::RefillArrayT3(record),
                    self.current,
                    self.at,
                ));
                self.asm.add_w(M::T2, M::T1, M::T3);
                self.asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
                self.asm
                    .add_uxtw(M::T5, M::T5, M::T1, contract::HANDLE_SHIFT);
                self.asm.lsl_imm(M::T2, M::T0, 32);
                self.asm.orr(M::T2, M::T2, M::T0);
                self.asm.str(M::T2, M::T5, 0);
                self.asm.add_imm(M::T5, M::T5, 8);
                let at = self.read(words, M::T3);
                self.asm.add_imm(M::T3, at, from * 8);
                self.asm.mov_w(M::T1, M::T0);
                self.asm.bind(copy);
                self.asm.cbz_w(M::T1, copied);
                self.asm.sub_imm_w(M::T1, M::T1, 1);
                self.asm.ldr_indexed(M::T2, M::T3, M::T1);
                self.asm.str_indexed(M::T2, M::T5, M::T1);
                self.asm.b(copy);
                self.asm.bind(copied);
                self.take_blank(shape, contract::Capacity::full(slots), UNDEFINED);
                self.asm.str(M::T5, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.lsl_imm(M::T2, M::T0, 32);
                self.asm.load64(M::T3, u64::from(contract::DATA_ARRAY));
                self.asm.orr(M::T2, M::T2, M::T3);
                self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                // Packed smis where it is empty, packed values of any class otherwise.
                self.asm
                    .movz_w(M::T2, contract::ELEMENTS_PACKED_SMI as u16, 0);
                self.asm.movz_w(M::T3, contract::ELEMENTS_PACKED as u16, 0);
                self.asm.cmp_imm_w(M::T0, 0);
                self.asm.csel(M::T2, M::T3, M::T2, Cond::Ne);
                self.asm
                    .strb(M::T2, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            // `slice()` of a plain array, its run copied word for word.
            Op::CloneArray {
                shape,
                slots,
                prefix,
            } => {
                let record = contract::OBJECT_HEAD_GRANULES + u32::from(slots);
                let out = self.exit(id)?;
                let source = self.input(id, 0)?;
                let (refill, back, copy, copied) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.asm.bind(back);
                let held = self.read(source, M::T5);
                self.object_address(held, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
                self.asm.load32(M::T2, shape);
                self.asm.cmp_w(M::T1, M::T2);
                self.asm.b_cond(Cond::Ne, out);
                self.no_elements_or(out);
                self.asm.ldr(M::T3, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_CAPACITY);
                self.asm.tbnz(M::T1, 31, out);
                self.asm.ldr_w(M::T0, M::T3, contract::ELEMENTS_LENGTH);
                self.asm
                    .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
                self.asm.cmp(M::T0, M::T2);
                self.asm.b_cond(Cond::Ne, out);
                // `slice(0, end)` copies the run's first `end`, a negative end counted from the
                // length and neither below nothing nor past the length.
                if prefix {
                    let (from_length, counted) = (self.asm.label(), self.asm.label());
                    let end = self.read(self.input(id, 1)?, M::T1);
                    self.asm.mov_w(M::T1, end);
                    self.asm.tbnz(M::T1, 31, from_length);
                    self.asm.cmp_w(M::T1, M::T0);
                    self.asm.csel(M::T1, M::T0, M::T1, Cond::Hi);
                    self.asm.b(counted);
                    self.asm.bind(from_length);
                    self.asm.add_w(M::T1, M::T1, M::T0);
                    self.asm.tbz(M::T1, 31, counted);
                    self.asm.movz(M::T1, 0, 0);
                    self.asm.bind(counted);
                    self.asm.mov_w(M::T0, M::T1);
                }
                self.asm.cmp_imm_w(M::T0, contract::ARRAY_OF_LENGTH_ROOM);
                self.asm.b_cond(Cond::Hi, out);
                // The run's granules, before any compare, an `add` sets the flags on x64.
                self.asm.add_imm_w(M::T3, M::T0, 1);
                let objects = contract::window_of(record);
                self.asm
                    .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(objects));
                self.asm
                    .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(objects));
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_imm_w(M::T2, record);
                self.asm.b_cond(Cond::Lo, refill);
                self.asm.ldr(M::T5, M::JS_WORLD, World::RUNS);
                self.window_of_sized(M::T3, M::T5, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
                self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_w(M::T2, M::T3);
                self.asm.b_cond(Cond::Lo, refill);
                self.outlines.push((
                    refill,
                    back,
                    Outline::RefillArrayT3(record),
                    self.current,
                    self.at,
                ));
                self.asm.add_w(M::T2, M::T1, M::T3);
                self.asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
                self.asm
                    .add_uxtw(M::T5, M::T5, M::T1, contract::HANDLE_SHIFT);
                // The source's run again, nothing having run since the checks, its words, and the
                // bit that says they are doubles' own, into the header of the copy.
                let held = self.read(source, M::T3);
                self.object_address(held, M::T3);
                self.asm.ldr(M::T3, M::T3, contract::OBJECT_ELEMENTS as i32);
                self.asm.lsl_imm(M::T2, M::T0, 32);
                self.asm.orr(M::T2, M::T2, M::T0);
                if self.graph.raw_doubles {
                    self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_CAPACITY);
                    self.asm.load32(M::T4, contract::ELEMENTS_DOUBLE);
                    self.asm.and_w(M::T1, M::T1, M::T4);
                    self.asm.lsl_imm(M::T1, M::T1, 32);
                    self.asm.orr(M::T2, M::T2, M::T1);
                }
                self.asm.str(M::T2, M::T5, 0);
                self.asm.add_imm(M::T5, M::T5, 8);
                // Four words at a time through two vector registers, the last few one by one, from
                // the run's first word in `T3` to the copy's in `T4`, `T1` of them left.
                let words = self.asm.label();
                self.asm.mov_w(M::T1, M::T0);
                self.asm.mov(M::T4, M::T5);
                self.asm.bind(copy);
                self.asm.cmp_imm_w(M::T1, 4);
                self.asm.b_cond(Cond::Lo, words);
                self.asm.ldr_q(M::FT0, M::T3, 0);
                self.asm.ldr_q(M::FT1, M::T3, 16);
                self.asm.str_q(M::FT0, M::T4, 0);
                self.asm.str_q(M::FT1, M::T4, 16);
                self.asm.add_imm(M::T3, M::T3, 32);
                self.asm.add_imm(M::T4, M::T4, 32);
                self.asm.sub_imm_w(M::T1, M::T1, 4);
                self.asm.b(copy);
                self.asm.bind(words);
                self.asm.cbz_w(M::T1, copied);
                self.asm.ldr(M::T2, M::T3, 0);
                self.asm.str(M::T2, M::T4, 0);
                self.asm.add_imm(M::T3, M::T3, 8);
                self.asm.add_imm(M::T4, M::T4, 8);
                self.asm.sub_imm_w(M::T1, M::T1, 1);
                self.asm.b(words);
                self.asm.bind(copied);
                self.take_blank(shape, contract::Capacity::full(slots), UNDEFINED);
                self.asm.str(M::T5, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.lsl_imm(M::T2, M::T0, 32);
                self.asm.load64(M::T3, u64::from(contract::DATA_ARRAY));
                self.asm.orr(M::T2, M::T2, M::T3);
                self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                // The source's kind, but not its mark of a literal's shared run, the copy's is its
                // own.
                let held = self.read(source, M::T2);
                self.object_address(held, M::T2);
                self.asm
                    .ldrb(M::T2, M::T2, contract::OBJECT_ELEMENTS_KIND as i32);
                self.asm
                    .and_imm_w(M::T2, M::T2, !contract::ELEMENTS_COW)
                    .ok_or("the kind without the shared mark")?;
                self.asm
                    .strb(M::T2, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            // A generator made in place, room for object and run asked first, then both taken with
            // no call between.
            Op::MakeGenerator {
                shape,
                capacity,
                code,
                pc,
                realm,
                words,
                asynchronous,
            } => {
                let record = contract::OBJECT_HEAD_GRANULES + u32::from(capacity);
                let (refill, back, fill, filled, copy, copied) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                self.asm.bind(back);
                // At most `GENERATOR_ARGUMENTS_MOST`, the builder made sure.
                let count = self.read(self.input(id, 3)?, M::T0);
                self.asm.mov_w(M::T0, count);
                // The run's granules, its header and its words, before any compare, an `add` sets
                // the flags on x64.
                self.asm.add_imm_w(M::T3, M::T0, 1 + words);
                let objects = contract::window_of(record);
                self.asm
                    .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(objects));
                self.asm
                    .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(objects));
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_imm_w(M::T2, record);
                self.asm.b_cond(Cond::Lo, refill);
                self.asm.ldr(M::T5, M::JS_WORLD, World::RUNS);
                self.window_of_sized(M::T3, M::T5, M::T4);
                self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
                self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
                self.asm.sub_w(M::T2, M::T2, M::T1);
                self.asm.cmp_w(M::T2, M::T3);
                self.asm.b_cond(Cond::Lo, refill);
                self.outlines.push((
                    refill,
                    back,
                    Outline::RefillArrayT3(record),
                    self.current,
                    self.at,
                ));
                self.asm.add_w(M::T2, M::T1, M::T3);
                self.asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
                self.asm
                    .add_uxtw(M::T5, M::T5, M::T1, contract::HANDLE_SHIFT);
                // The header, its words, as `Runs::alloc` writes it. The frame is past it.
                self.asm.sub_imm_w(M::T1, M::T3, 1);
                self.asm.str(M::T1, M::T5, 0);
                self.asm.add_imm(M::T5, M::T5, 8);
                self.asm.load64(M::T2, UNDEFINED);
                self.asm.bind(fill);
                self.asm.cbz_w(M::T1, filled);
                self.asm.sub_imm_w(M::T1, M::T1, 1);
                self.asm.str_indexed(M::T2, M::T5, M::T1);
                self.asm.b(fill);
                self.asm.bind(filled);
                // The body and start, the scopes, the realm and count, and the window's top.
                self.asm
                    .load64(M::T2, u64::from(code) | u64::from(pc) << 32);
                self.asm.str(M::T2, M::T5, contract::GENERATOR_CODE);
                let scope = self.read(self.input(id, 4)?, M::T1);
                self.asm.mov_w(M::T2, scope);
                self.asm.str(M::T2, M::T5, contract::GENERATOR_SCOPE);
                self.asm.str_w(M::T2, M::T5, contract::GENERATOR_BASE);
                self.asm.lsl_imm(M::T2, M::T0, 32);
                self.asm.load32(M::T1, realm);
                self.asm.orr(M::T2, M::T2, M::T1);
                self.asm.str(M::T2, M::T5, contract::GENERATOR_REALM);
                self.asm.add_imm_w(M::T2, M::T0, 2);
                self.asm.str_w(M::T2, M::T5, contract::GENERATOR_TOP);
                let callee = self.read(self.input(id, 0)?, M::T1);
                self.asm.str(callee, M::T5, contract::GENERATOR_FUNCTION);
                self.asm.str(callee, M::T5, contract::GENERATOR_WINDOW);
                let this = self.read(self.input(id, 1)?, M::T1);
                self.asm.str(this, M::T5, contract::GENERATOR_THIS);
                self.asm.str(this, M::T5, contract::GENERATOR_WINDOW + 8);
                self.asm.load64(M::T2, EMPTY_BITS);
                self.asm.str(M::T2, M::T5, contract::GENERATOR_ARGUMENTS);
                self.asm.zero(M::T2);
                self.asm.str(M::T2, M::T5, contract::GENERATOR_QUEUE);
                if asynchronous {
                    self.request_queue();
                }
                let arguments = self.read(self.input(id, 2)?, M::T4);
                if arguments != M::T4 {
                    self.asm.mov(M::T4, arguments);
                }
                self.asm
                    .add_imm(M::T3, M::T5, contract::GENERATOR_WINDOW as u32 + 16);
                self.asm.mov_w(M::T1, M::T0);
                self.asm.bind(copy);
                self.asm.cbz_w(M::T1, copied);
                self.asm.sub_imm_w(M::T1, M::T1, 1);
                self.asm.ldr_indexed(M::T2, M::T4, M::T1);
                self.asm.str_indexed(M::T2, M::T3, M::T1);
                self.asm.b(copy);
                self.asm.bind(copied);
                self.take_blank(shape, contract::Capacity::full(capacity), UNDEFINED);
                let flags = contract::GENERATOR_EXECUTING
                    | if asynchronous {
                        contract::GENERATOR_ASYNC
                    } else {
                        0
                    };
                self.asm.load64(
                    M::T2,
                    u64::from(contract::DATA_GENERATOR) | u64::from(flags) << 32,
                );
                self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                self.asm
                    .str(M::T5, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            // One more element of a literal being made, a full run grown out of line first.
            Op::AppendLiteral if let Some(filling) = self.fills_literal(id) => {
                self.fill_literal(id, filling)?;
            }
            Op::AppendLiteral => {
                self.filling = None;
                let array = self.read(self.input(id, 0)?, M::T5);
                if array != M::T5 {
                    self.asm.mov(M::T5, array);
                }
                let (grow, again, double, convert, values, done) = (
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                    self.asm.label(),
                );
                let raw = self.graph.raw_doubles;
                self.asm.bind(again);
                self.object_address(M::T5, M::T4);
                self.asm.ldr(M::T2, M::T4, contract::OBJECT_ELEMENTS as i32);
                self.asm.ldr_w(M::T1, M::T2, contract::ELEMENTS_CAPACITY);
                if raw {
                    self.asm
                        .tbnz(M::T1, contract::ELEMENTS_DOUBLE.trailing_zeros(), double);
                }
                self.asm.ldr_w(M::T3, M::T2, contract::ELEMENTS_LENGTH);
                self.asm.cmp(M::T3, M::T1);
                self.asm.b_cond(Cond::Hs, grow);
                self.outlines
                    .push((grow, again, Outline::GrowRun(1), self.current, self.at));
                let input = self.input(id, 1)?;
                let value = self.read(input, M::T0);
                self.asm.str_indexed(value, M::T2, M::T3);
                self.asm.add_imm(M::T3, M::T3, 1);
                self.asm.str_w(M::T3, M::T2, contract::ELEMENTS_LENGTH);
                self.asm
                    .str_w(M::T3, M::T4, contract::OBJECT_DATA_WORD as i32);
                // A hole makes the kind holey and leaves its class. A value widens it, a smi run
                // that becomes a double one converted out of line, the value just written with it.
                let hole =
                    matches!(self.graph.node(input).op, Op::Constant(bits) if bits == EMPTY_BITS);
                if hole {
                    self.asm
                        .ldrb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                    self.asm
                        .and_imm_w(M::T1, M::T1, !contract::ELEMENTS_HOLEY_BIT)
                        .ok_or("the kind's class")?;
                    self.asm
                        .add_imm_w(M::T1, M::T1, contract::ELEMENTS_HOLEY_BIT);
                    self.asm
                        .strb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                } else {
                    self.admit_kind_or(input, value, M::T4, M::T1, M::T2, raw.then_some(convert))?;
                }
                self.barrier(Cage::Objects, input);
                if raw {
                    self.asm.b(done);
                    self.outlines.push((
                        convert,
                        done,
                        Outline::ConvertRun(Convert::Of(value)),
                        self.current,
                        self.at,
                    ));
                    // A double run takes the value's double or the hole's word, else converts.
                    self.asm.bind(double);
                    self.asm
                        .and_imm_w(M::T1, M::T1, !contract::ELEMENTS_DOUBLE)
                        .ok_or("the capacity without the double bit")?;
                    self.asm.ldr_w(M::T3, M::T2, contract::ELEMENTS_LENGTH);
                    self.asm.cmp(M::T3, M::T1);
                    self.asm.b_cond(Cond::Hs, grow);
                    if hole {
                        self.asm.load64(M::T1, contract::HOLE_NAN);
                        self.asm.str_indexed(M::T1, M::T2, M::T3);
                        self.asm
                            .ldrb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                        self.asm
                            .and_imm_w(M::T1, M::T1, !contract::ELEMENTS_HOLEY_BIT)
                            .ok_or("the kind's class")?;
                        self.asm
                            .add_imm_w(M::T1, M::T1, contract::ELEMENTS_HOLEY_BIT);
                        self.asm
                            .strb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
                    } else {
                        let other = (!self.graph.node(input).ty.is_number()).then_some(values);
                        // `double_of` may use `T2` and `T3`, the run and the length are read again.
                        self.double_of(input, M::FT0, other, (M::T2, M::T3))?;
                        self.asm.ldr(M::T2, M::T4, contract::OBJECT_ELEMENTS as i32);
                        self.asm.ldr_w(M::T3, M::T2, contract::ELEMENTS_LENGTH);
                        self.asm.str_d_indexed(M::FT0, M::T2, M::T3);
                        if other.is_some() {
                            self.outlines.push((
                                values,
                                again,
                                Outline::ConvertRun(Convert::Values),
                                self.current,
                                self.at,
                            ));
                        }
                    }
                    self.asm.add_imm(M::T3, M::T3, 1);
                    self.asm.str_w(M::T3, M::T2, contract::ELEMENTS_LENGTH);
                    self.asm
                        .str_w(M::T3, M::T4, contract::OBJECT_DATA_WORD as i32);
                    self.asm.bind(done);
                }
            }
            Op::NewClosure {
                shape,
                capacity,
                code,
                state,
                arity,
                name,
            } => {
                let capacity = contract::Capacity::full(capacity);
                let (SlotPlace::Record(length_at), SlotPlace::Record(name_at)) = (
                    contract::slot_place(0, capacity),
                    contract::slot_place(1, capacity),
                ) else {
                    return Err("a closure's layout holds `length` and `name` in its record".into());
                };
                self.take_from_window(shape, capacity, UNDEFINED);
                // `length` and `name`. A `prototype` is the `undefined` a blank record already
                // holds, which is what its lazy attribute means.
                self.asm.load64(M::T2, TAG_INT | u64::from(arity));
                self.asm.str(M::T2, M::T4, length_at);
                self.asm
                    .load64(M::T2, contract::TAG_STRING | u64::from(name));
                self.asm.str(M::T2, M::T4, name_at);
                // The data word, the tag and the body, then the state and the scope, the scope's id
                // is the low word of the tagged scope, which a shift by 32 puts in the high one.
                self.asm.load64(
                    M::T2,
                    u64::from(contract::DATA_FUNCTION) | u64::from(code) << 32,
                );
                self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
                let scope = self.read(self.input(id, 0)?, M::T3);
                self.asm.lsl_imm(M::T3, scope, 32);
                self.asm.load32(M::T2, state);
                self.asm.orr(M::T2, M::T2, M::T3);
                self.asm
                    .str(M::T2, M::T4, contract::OBJECT_FUNCTION_STATE as i32);
                let into = self.destination(id, M::T0);
                self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
                self.asm.orr(into, M::T3, M::T1);
                self.write(id, into);
            }
            Op::NewScope {
                count,
                variable_environment,
                info,
                registered,
                code,
                index,
            } => self.new_scope(
                id,
                count,
                variable_environment,
                info,
                registered,
                (code, index),
            )?,
            Op::Runtime(call) => self.runtime_call(id, call)?,
            Op::LoadMegamorphic {
                table,
                key,
                probe,
                code,
                cache,
                length,
            } => {
                self.load_megamorphic(id, table, key, probe, Read::Named { code, cache }, length)?;
            }
            Op::HasMegamorphic {
                table,
                key,
                probe,
                op,
                site,
            } => self.has_megamorphic(id, table, key, probe, op, site)?,
            Op::HasKeyed { table, op, site } => self.has_keyed(id, table, op, site)?,
            Op::HasOwn { table, functions } => self.has_own(id, table, functions)?,
            Op::LoadKeyed {
                table,
                code,
                at,
                receiver,
                holes,
                plain,
            } => self.load_keyed(id, table, code, at, receiver, [holes, plain])?,
            Op::StoreKeyed {
                table,
                code,
                at,
                holes,
            } => self.store_keyed(id, table, code, at, holes)?,
            Op::StoreMegamorphic {
                table,
                key,
                probe,
                code,
                cache,
            } => self.store_megamorphic(id, table, key, probe, code, cache)?,
            Op::StoreArrayLength { array, code, cache } => {
                self.store_array_length(id, array, code, cache)?;
            }

            other => return Err(format!("{other:?}")),
        }
        Ok(())
    }

    /// `x` as a condition, as flags and the condition under which it is true.
    ///
    /// Objects and singletons by a range test, the rest out of line.
    pub(super) fn truthy_test(&mut self, id: NodeId) -> Result<Test, String> {
        let value = self.input(id, 0)?;
        match self.graph.node(value).repr {
            // A boolean or an integer is its word, a boxed integer its low word.
            repr @ (Repr::Bool | Repr::Int32) => Ok(Test::Word {
                held: self.read(value, M::T0),
                zero: false,
                boolean: repr == Repr::Bool,
            }),
            Repr::Float64 => {
                let held = self.read_f(value, M::FT0);
                self.asm.fabs(M::FT0, held);
                self.asm.fcmp_zero(M::FT0);
                Ok(Test::Flags(Cond::FGt))
            }
            Repr::Tagged => {
                let held = self.read(value, M::T0);
                match self.graph.node(value).ty {
                    Type::Int32 => {
                        return Ok(Test::Word {
                            held,
                            zero: false,
                            boolean: false,
                        });
                    }
                    // `true` is `false` with the low bit set.
                    Type::Bool => {
                        self.asm.tst_imm_w(held, 1).ok_or("one bit is a mask")?;
                        return Ok(Test::Flags(Cond::Ne));
                    }
                    _ => {}
                }
                // The singletons and objects are one run of words, so their truth is a range test
                // and one compare, the rest out of line.
                let (slow, back) = (self.asm.label(), self.asm.label());
                // Less `undefined` is plus its negation, one `movz` as well, and an addition into
                // its own operand is one instruction on x86-64.
                const { assert!(UNDEFINED << 16 == 0, "`undefined` is its top sixteen bits") };
                self.asm
                    .movz(M::T1, (UNDEFINED.wrapping_neg() >> 48) as u16, 48);
                self.asm.add(M::T1, M::T1, held);
                self.asm.lsr_imm(M::T1, M::T1, 49);
                self.asm.cbnz_w(M::T1, slow);
                self.asm.load64(M::T1, TRUE);
                self.asm.cmp(held, M::T1);
                self.asm.bind(back);
                self.colds
                    .push((Cold::Truthy { slow, back, held }, self.at));
                Ok(Test::Flags(Cond::Hs))
            }
            _ => Err("a condition that is not a value".into()),
        }
    }

    /// `===` as a test, true where the flags come back `Ne`.
    ///
    /// Identical bits are equal but for `NaN`, differing bits go out of line
    /// ([`Cold::StrictEqual`]).
    pub(super) fn strict_equal_test(
        &mut self,
        id: NodeId,
        content: bool,
        same_value: bool,
    ) -> Result<Test, String> {
        let a = self.read(self.input(id, 0)?, M::T2);
        let b = self.read(self.input(id, 1)?, M::T3);
        let (differ, back) = (self.asm.label(), self.asm.label());
        self.asm.cmp(a, b);
        self.asm.b_cond(Cond::Ne, differ);
        if same_value {
            // The same bits are the same value, a `NaN` too.
            self.asm.movz(M::T1, 1, 0);
            self.asm.cmp_zero_w(M::T1);
        } else {
            self.asm.movz(M::T1, (CANONICAL_NAN >> 48) as u16, 48);
            self.asm.cmp(a, M::T1);
        }
        self.asm.bind(back);
        self.colds.push((
            Cold::StrictEqual {
                differ,
                back,
                a,
                b,
                content,
                same_value,
            },
            self.at,
        ));
        Ok(Test::Flags(Cond::Ne))
    }

    /// `a < b` of two flat one-byte strings compared here.
    ///
    /// Anything else by the leaf shim.
    pub(super) fn string_less_test(&mut self, id: NodeId, or_equal: bool) -> Result<Test, String> {
        let a = self.read(self.input(id, 0)?, M::T4);
        let b = self.read(self.input(id, 1)?, M::T5);
        self.asm.mov(M::T4, a);
        self.asm.mov(M::T5, b);
        let (shim, again, ended, done) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        // Where the units are, zero for a rope, the top bit set for two bytes a unit, and how
        // many, by handle. The tagged values kept in `T4`/`T5` for the shim.
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
        self.asm.mov_w(M::T0, M::T4);
        self.asm.ldr_indexed(M::T0, M::T2, M::T0);
        self.asm.mov_w(M::T1, M::T5);
        self.asm.ldr_indexed(M::T1, M::T2, M::T1);
        self.asm.cmp_imm(M::T0, 0);
        self.asm.b_cond(Cond::Eq, shim);
        self.asm.cmp_imm(M::T1, 0);
        self.asm.b_cond(Cond::Eq, shim);
        self.asm.tbnz(M::T0, 63, shim);
        self.asm.tbnz(M::T1, 63, shim);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.mov_w(M::T3, M::T4);
        self.asm.ldr_w_granule(M::T4, M::T2, M::T3);
        self.asm.mov_w(M::T3, M::T5);
        self.asm.ldr_w_granule(M::T5, M::T2, M::T3);
        // `T2` counts up to the shorter length. A unit of each into `T3` and `RET`.
        self.asm.zero(M::T2);
        self.asm.bind(again);
        self.asm.cmp_w(M::T2, M::T4);
        self.asm.b_cond(Cond::Hs, ended);
        self.asm.cmp_w(M::T2, M::T5);
        self.asm.b_cond(Cond::Hs, ended);
        self.asm.ldrb_indexed(M::T3, M::T0, M::T2);
        self.asm.ldrb_indexed(M::RET, M::T1, M::T2);
        self.asm.add_imm_w(M::T2, M::T2, 1);
        self.asm.cmp_w(M::T3, M::RET);
        self.asm.b_cond(Cond::Eq, again);
        // The first unit that differs decides.
        self.asm.cset_w(M::RET, Cond::Lo);
        self.asm.b(done);
        // One is the other's start, the shorter is the less, and of one length they are equal.
        self.asm.bind(ended);
        self.asm.cmp_w(M::T4, M::T5);
        self.asm
            .cset_w(M::RET, if or_equal { Cond::Ls } else { Cond::Lo });
        self.asm.b(done);
        self.asm.bind(shim);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.asm.mov(M::ARG[1], M::T4);
        self.asm.mov(M::ARG[2], M::T5);
        self.asm.movz(M::ARG[3], u16::from(or_equal), 0);
        self.call_address(self.runtime.string_less);
        self.asm.bind(done);
        self.asm.cmp_zero_w(M::RET);
        Ok(Test::Flags(Cond::Ne))
    }

    /// `a < b` of two bigints read where they lie, by sign, length, then limbs.
    pub(super) fn bigint_less_test(&mut self, id: NodeId, or_equal: bool) -> Result<Test, String> {
        let a = self.read(self.input(id, 0)?, M::T4);
        let b = self.read(self.input(id, 1)?, M::T5);
        self.asm.ldr(M::T3, M::JS_WORLD, World::BIGINTS);
        self.asm.add_uxtw(M::T4, M::T3, a, contract::HANDLE_SHIFT);
        self.asm.add_uxtw(M::T5, M::T3, b, contract::HANDLE_SHIFT);
        self.asm.ldr(M::T0, M::T4, 0);
        self.asm.ldr(M::T1, M::T5, 0);
        let (same_sign, top, differ, equal, done) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.eor(M::T2, M::T0, M::T1);
        self.asm.tbz(M::T2, 63, same_sign);
        self.asm.lsr_imm(M::T0, M::T0, 63);
        self.asm.b(done);
        self.asm.bind(same_sign);
        self.asm.lsr_imm(M::T2, M::T0, 63);
        // The lengths, in the headers' low halves.
        self.asm.cmp_w(M::T0, M::T1);
        self.asm.b_cond(Cond::Ne, differ);
        // Limb `i - 1` is the cell's word `i`, past the header.
        self.asm.mov_w(M::T0, M::T0);
        self.asm.bind(top);
        self.asm.cbz_w(M::T0, equal);
        self.asm.ldr_indexed(M::T1, M::T4, M::T0);
        self.asm.ldr_indexed(M::T3, M::T5, M::T0);
        self.asm.sub_imm_w(M::T0, M::T0, 1);
        self.asm.cmp(M::T1, M::T3);
        self.asm.b_cond(Cond::Eq, top);
        // `Lo` where `a`'s magnitude is the smaller, by its length or by the limb.
        self.asm.bind(differ);
        self.asm.cset_w(M::T0, Cond::Lo);
        self.asm.eor_w(M::T0, M::T0, M::T2);
        self.asm.b(done);
        self.asm.bind(equal);
        self.asm.movz(M::T0, u16::from(or_equal), 0);
        self.asm.bind(done);
        self.asm.cmp_zero_w(M::T0);
        Ok(Test::Flags(Cond::Ne))
    }

    /// Two values whose bits differ, `===`'s cold half.
    ///
    /// Numbers as doubles, strings and bigints by content through the engine. Back with `Ne` for
    /// equal.
    pub(super) fn strict_equal_differ(
        &mut self,
        a: Reg,
        b: Reg,
        content: bool,
        same_value: bool,
        back: Label,
    ) {
        let (other, unequal, by_content, bigints) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.mov(M::T4, a);
        self.asm.mov(M::T5, b);
        for (value, into) in [(M::T4, M::FT0), (M::T5, M::FT1)] {
            let (int, converted) = (self.asm.label(), self.asm.label());
            self.asm.asr_imm(M::T0, value, 48);
            self.cmp_tag(M::T0, TAG_INT);
            self.asm.b_cond(Cond::Eq, int);
            self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
            self.asm.cmp(value, M::T1);
            self.asm.b_cond(Cond::Hs, other);
            self.asm.fmov_to_d(into, value);
            self.asm.b(converted);
            self.asm.bind(int);
            self.asm.scvtf_w(into, value);
            self.asm.bind(converted);
        }
        if same_value {
            // Two numbers are the same value where their doubles' bits are, but `0` and `-0`.
            self.asm.fmov_from_d(M::T0, M::FT0);
            self.asm.fmov_from_d(M::T1, M::FT1);
            self.asm.cmp(M::T0, M::T1);
            self.asm.cset_w(M::T0, Cond::Eq);
        } else {
            self.asm.fcmp(M::FT0, M::FT1);
            self.asm.cset_w(M::T0, Cond::FEq);
        }
        self.asm.cmp_zero_w(M::T0);
        self.asm.b(back);
        self.asm.bind(other);
        // Only strings and bigints are asked about by content, canonical strings by identity.
        if content {
            self.asm.asr_imm(M::T0, M::T4, 48);
            self.asm.asr_imm(M::T1, M::T5, 48);
            self.asm.cmp(M::T0, M::T1);
            self.asm.b_cond(Cond::Ne, unequal);
            self.cmp_tag(M::T0, contract::TAG_BIGINT);
            self.asm.b_cond(Cond::Eq, bigints);
            self.cmp_tag(M::T0, contract::TAG_STRING);
            self.asm.b_cond(Cond::Ne, unequal);
            self.asm.mov_w(M::T2, M::T4);
            self.asm.mov_w(M::T3, M::T5);
            self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_LENGTHS);
            self.asm.ldr_w_granule(M::T0, M::T1, M::T2);
            self.asm.ldr_w_granule(M::T1, M::T1, M::T3);
            self.asm.cmp_w(M::T0, M::T1);
            self.asm.b_cond(Cond::Ne, unequal);
            self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_HASHES);
            self.asm.ldr_w_granule(M::T0, M::T1, M::T2);
            self.asm.ldr_w_granule(M::T1, M::T1, M::T3);
            self.asm.and_w(M::T0, M::T0, M::T1);
            self.asm
                .tbz(M::T0, abi::INTERNED.trailing_zeros(), by_content);
        }
        self.asm.bind(unequal);
        self.asm.cmp(M::T4, M::T4);
        self.asm.b(back);
        if content {
            self.asm.bind(by_content);
            self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
            self.asm.mov(M::ARG[1], M::T4);
            self.asm.mov(M::ARG[2], M::T5);
            self.call_address(self.runtime.strict_equal);
            self.asm.cmp_zero_w(M::RET);
            self.asm.b(back);
            // Two bigints, read where they lie, one header, sign and length, and the limbs from the
            // top.
            let (top, same) = (self.asm.label(), self.asm.label());
            self.asm.bind(bigints);
            self.asm.ldr(M::T3, M::JS_WORLD, World::BIGINTS);
            self.asm
                .add_uxtw(M::T4, M::T3, M::T4, contract::HANDLE_SHIFT);
            self.asm
                .add_uxtw(M::T5, M::T3, M::T5, contract::HANDLE_SHIFT);
            self.asm.ldr(M::T0, M::T4, 0);
            self.asm.ldr(M::T1, M::T5, 0);
            self.asm.cmp(M::T0, M::T1);
            self.asm.b_cond(Cond::Ne, unequal);
            self.asm.mov_w(M::T0, M::T0);
            self.asm.bind(top);
            self.asm.cbz_w(M::T0, same);
            self.asm.ldr_indexed(M::T1, M::T4, M::T0);
            self.asm.ldr_indexed(M::T2, M::T5, M::T0);
            self.asm.sub_imm_w(M::T0, M::T0, 1);
            self.asm.cmp(M::T1, M::T2);
            self.asm.b_cond(Cond::Eq, top);
            self.asm.b(unequal);
            self.asm.bind(same);
            self.asm.cmp_imm(M::JS_WORLD, 0);
            self.asm.b(back);
        }
    }

    /// `view.getX(at, little)` ([`Op::LoadRaw`]), the bytes reversed for big-endian.
    pub(super) fn load_raw(
        &mut self,
        id: NodeId,
        kind: u8,
        order: ByteOrder,
    ) -> Result<(), String> {
        let width = raw_width(kind);
        let base = self.read(self.input(id, 0)?, M::T3);
        let at = self.read(self.input(id, 1)?, M::T1);
        self.asm.add_uxtw(M::T3, base, at, 0);
        match width {
            1 => self.asm.ldrb(M::T0, M::T3, 0),
            2 => self.asm.ldrh(M::T0, M::T3, 0),
            4 => self.asm.ldr_w(M::T0, M::T3, 0),
            _ => self.asm.ldr(M::T0, M::T3, 0),
        }
        self.reverse_raw(id, 2, width, order)?;
        if kind <= 6 {
            let into = self.destination(id, M::T0);
            match kind {
                0 => self.asm.sxtb_w(into, M::T0),
                3 => self.asm.sxth_w(into, M::T0),
                _ => self.asm.mov_w(into, M::T0),
            }
            self.write(id, into);
        } else {
            let into = self.destination_f(id, M::FT0);
            if kind == 7 {
                self.asm.fmov_to_s(M::FT1, M::T0);
                self.asm.fcvt_d_s(into, M::FT1);
            } else {
                self.asm.fmov_to_d(into, M::T0);
            }
            self.write_f(id, into);
        }
        Ok(())
    }

    /// `view.setX(at, v, little)` ([`Op::StoreRaw`]), the value's bits at the element's width.
    pub(super) fn store_raw(
        &mut self,
        id: NodeId,
        kind: u8,
        order: ByteOrder,
    ) -> Result<(), String> {
        let width = raw_width(kind);
        let value = self.input(id, 2)?;
        if kind <= 6 {
            let held = self.read(value, M::T0);
            self.asm.mov_w(M::T0, held);
        } else {
            let held = self.read_f(value, M::FT0);
            if kind == 7 {
                self.asm.fcvt_s_d(M::FT1, held);
                self.asm.fmov_from_s(M::T0, M::FT1);
            } else {
                self.asm.fmov_from_d(M::T0, held);
            }
        }
        self.reverse_raw(id, 3, width, order)?;
        let base = self.read(self.input(id, 0)?, M::T3);
        let at = self.read(self.input(id, 1)?, M::T1);
        self.asm.add_uxtw(M::T3, base, at, 0);
        match width {
            1 => self.asm.strb(M::T0, M::T3, 0),
            2 => self.asm.strh(M::T0, M::T3, 0),
            4 => self.asm.str_w(M::T0, M::T3, 0),
            _ => self.asm.str(M::T0, M::T3, 0),
        }
        Ok(())
    }

    /// The element's bytes in `T0` reversed where the order is big-endian.
    pub(super) fn reverse_raw(
        &mut self,
        id: NodeId,
        which: usize,
        width: u32,
        order: ByteOrder,
    ) -> Result<(), String> {
        if width == 1 || order == ByteOrder::Little {
            return Ok(());
        }
        let native = self.asm.label();
        if order == ByteOrder::Given {
            let little = self.read(self.input(id, which)?, M::T2);
            self.asm.cbnz_w(little, native);
        }
        match width {
            2 => {
                self.asm.rev_w(M::T0, M::T0);
                self.asm.lsr_imm(M::T0, M::T0, 16);
            }
            4 => self.asm.rev_w(M::T0, M::T0),
            _ => self.asm.rev(M::T0, M::T0),
        }
        self.asm.bind(native);
        Ok(())
    }

    /// `===` against a canonical string constant, as a test true where the flags say `Eq`.
    ///
    /// Only a non-canonical string of its length is compared by content, which the value's probe
    /// says where a chain shares one ([`Op::StringProbe`]).
    pub(super) fn strict_equal_canonical_test(
        &mut self,
        id: NodeId,
        length: u32,
        units: Option<[u8; 16]>,
    ) -> Result<Test, String> {
        let value = self.read(self.input(id, 0)?, M::T2);
        let constant = self.read(self.input(id, 1)?, M::T3);
        let done = self.asm.label();
        self.asm.cmp(value, constant);
        self.asm.b_cond(Cond::Eq, done);
        if self.graph.node(id).inputs.len() > 2 {
            let probe = self.read(self.input(id, 2)?, M::T4);
            self.cmp_w_constant(probe, length as i32);
        } else {
            self.asm.asr_imm(M::T0, value, 48);
            self.cmp_tag(M::T0, contract::TAG_STRING);
            self.asm.b_cond(Cond::Ne, done);
            self.asm.mov_w(M::T4, value);
            self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_HASHES);
            self.asm.ldr_w_granule(M::T0, M::T1, M::T4);
            self.asm
                .tst_imm_w(M::T0, abi::INTERNED)
                .ok_or("one bit is a mask")?;
            self.asm.b_cond(Cond::Ne, done);
            self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_LENGTHS);
            self.asm.ldr_w_granule(M::T0, M::T1, M::T4);
            self.cmp_w_constant(M::T0, length as i32);
        }
        self.asm.b_cond(Cond::Ne, done);
        // A laid-out one-byte string of a short constant's length is compared here by two
        // overlapping loads.
        if let Some(units) = units
            .as_ref()
            .map(|held| &held[..length as usize])
            .filter(|_| !crate::opt::knobs::knobs().skips("units"))
        {
            let engine = self.asm.label();
            self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_UNITS);
            self.asm.ldr_element(M::T0, M::T1, value, M::T5);
            self.asm.cmp_imm(M::T0, 0);
            self.asm.b_cond(Cond::Eq, engine);
            self.asm.tbnz(M::T0, 63, engine);
            let width = match units.len() {
                1 => 1,
                2..=3 => 2,
                4..=7 => 4,
                _ => 8,
            };
            let last = units.len() - width;
            for at in if last == 0 { vec![0] } else { vec![0, last] } {
                let expected = units[at..at + width]
                    .iter()
                    .rev()
                    .fold(0_u64, |word, &unit| word << 8 | u64::from(unit));
                match width {
                    1 => self.asm.ldrb(M::T1, M::T0, at as i32),
                    2 => self.asm.ldrh(M::T1, M::T0, at as i32),
                    4 => self.asm.ldr_w(M::T1, M::T0, at as i32),
                    _ => self.asm.ldr(M::T1, M::T0, at as i32),
                }
                self.asm.load64(M::T5, expected);
                self.asm.cmp(M::T1, M::T5);
                self.asm.b_cond(Cond::Ne, done);
            }
            self.asm.b(done);
            self.asm.bind(engine);
        }
        self.asm.mov(M::T5, constant);
        self.asm.mov(M::ARG[1], value);
        self.asm.mov(M::ARG[2], M::T5);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.strict_equal);
        self.asm.cmp_imm_w(M::RET, 1);
        self.asm.bind(done);
        Ok(Test::Flags(Cond::Eq))
    }

    /// A double as the engine holds it, an exact integer, the canonical `NaN`, else bits.
    ///
    /// Armv8.3's `fjcvtzs` flags an int32 that is not `-0`, so a select picks the form. `nan` asks
    /// for a NaN canonicalized out of line. The integer is made in `whole`. `T1` is used.
    pub(super) fn box_double(&mut self, num: FReg, dest: Reg, nan: bool, whole: Reg) {
        debug_assert!(
            ![M::T1, whole].contains(&dest),
            "the box's scratch is its destination"
        );
        let integer = self.asm.label();
        if self.asm.fjcvtzs(whole, num).is_some() {
            self.asm.fmov_to_x(dest, num);
            self.asm.movz(M::T1, (TAG_INT >> 48) as u16, 48);
            self.asm.orr(M::T1, M::T1, whole);
            self.asm.csel(dest, M::T1, dest, Cond::Eq);
        } else {
            // Without it, the round trip through `scvtf`, a compare, and the test for `-0`.
            let (scratch, done) = (
                if num == M::FT1 { M::FT0 } else { M::FT1 },
                self.asm.label(),
            );
            self.asm.fcvtzs_w(whole, num);
            self.asm.scvtf_w(scratch, whole);
            self.asm.fmov_to_x(dest, num);
            self.asm.fcmp(num, scratch);
            self.asm.b_cond(Cond::FNe, done);
            self.asm.load64(M::T1, NEGATIVE_ZERO);
            self.asm.cmp(dest, M::T1);
            self.asm.b_cond(Cond::Eq, done);
            self.asm.mov_w(whole, whole);
            self.asm.movz(M::T1, (TAG_INT >> 48) as u16, 48);
            self.asm.orr(dest, M::T1, whole);
            self.asm.b(integer);
            self.asm.bind(done);
        }
        if nan {
            let fix = self.asm.label();
            self.asm.fcmp(num, num);
            self.asm.b_cond(Cond::Unordered, fix);
            self.nans.push((fix, integer, dest));
        }
        self.asm.bind(integer);
    }

    /// A JavaScript call, arguments to the outgoing area and the rest to registers.
    ///
    /// Bytecode goes through its code's entry, anything else through the generic thunk.
    pub(super) fn invoke(&mut self, id: NodeId, argc: u32, constructs: bool) {
        let inputs = self.graph.node(id).inputs.clone();
        for (at, &value) in inputs[1..].iter().enumerate() {
            let held = self.read(value, M::T0);
            self.asm.str(held, M::SP, at as i32 * 8);
        }
        // Read into its own register, a constant callee was loaded into `T0` and moved.
        let callee = self.read(inputs[0], M::CALLEE);
        self.asm.mov(M::CALLEE, callee);
        self.asm.load32(M::ARGC, argc);
        if constructs {
            self.asm.mov(M::NEW_TARGET, M::CALLEE);
        } else {
            self.asm.load64(M::NEW_TARGET, UNDEFINED);
        }
        self.call_in_callee();
        self.unless_threw();
        self.write(id, M::RET);
    }

    /// A call of a known body ([`Op::CallJs`]), its entry read from the table, three loads.
    pub(super) fn invoke_known(&mut self, id: NodeId, code: u32, argc: u32) {
        let inputs = self.graph.node(id).inputs.clone();
        for (at, &value) in inputs[1..].iter().enumerate() {
            let held = self.read(value, M::T0);
            self.asm.str(held, M::SP, at as i32 * 8);
        }
        // Read into its own register, a constant callee was loaded into `T0` and moved.
        let callee = self.read(inputs[0], M::CALLEE);
        self.asm.mov(M::CALLEE, callee);
        self.asm.load32(M::ARGC, argc);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        self.asm.ldr(M::T4, M::JS_WORLD, World::ENTRIES);
        self.asm.ldr(M::T0, M::T4, (code as i32) << 4);
        self.asm.blr(M::T0);
        self.note_call();
        self.unless_threw();
        self.write(id, M::RET);
    }

    /// The caller's words forwarded in place ([`RuntimeCall::ApplyArguments`]).
    ///
    /// Where they fit [`graph::APPLY_FORWARDED`], `f` is called as any callee.
    ///
    /// [`graph::APPLY_FORWARDED`]: crate::opt::graph::APPLY_FORWARDED
    pub(super) fn apply_in_place(
        &mut self,
        callee: NodeId,
        this: NodeId,
        words: NodeId,
        argc: NodeId,
        from: u32,
        leading: &[NodeId],
    ) -> Label {
        let (miss, done, copied) = (self.asm.label(), self.asm.label(), self.asm.label());
        // The count and where the words are, read before a temporary is written. The callee and the
        // receiver are read from where they live once the words are down.
        let held = self.read(argc, M::T0);
        self.asm.mov_w(M::T0, held);
        let held = self.read(words, M::T1);
        if held != M::T1 {
            self.asm.mov(M::T1, held);
        }
        // A rest parameter's, the words from `from` on, none where the caller passed fewer.
        if from > 0 {
            let some = self.asm.label();
            self.asm.subs_imm_w(M::T0, M::T0, from);
            self.asm.b_cond(Cond::Ge, some);
            self.asm.movz_w(M::T0, 0, 0);
            self.asm.bind(some);
            self.asm.add_imm(M::T1, M::T1, from * 8);
        }
        let first = leading.len() as u32;
        let room = crate::opt::graph::APPLY_FORWARDED - first;
        self.asm.cmp_imm_w(M::T0, room);
        self.asm.b_cond(Cond::Hi, miss);
        for at in 0..room {
            self.asm.cmp_imm_w(M::T0, at);
            self.asm.b_cond(Cond::Ls, copied);
            self.asm.ldr(M::T2, M::T1, at as i32 * 8);
            self.asm.str(M::T2, M::SP, (first + at + 1) as i32 * 8);
        }
        self.asm.bind(copied);
        for (at, &value) in leading.iter().enumerate() {
            let held = self.read(value, M::T2);
            self.asm.str(held, M::SP, (at as i32 + 1) * 8);
        }
        let held = self.read(this, M::T2);
        self.asm.str(held, M::SP, 0);
        self.asm.add_imm_w(M::ARGC, M::T0, first);
        let held = self.read(callee, M::T2);
        self.asm.mov(M::CALLEE, held);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        self.call_in_callee();
        self.unless_threw();
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// `f.apply(t, array)` spread in place for a short dense plain array.
    ///
    /// [`RuntimeCall::ApplyArray`]. Anything else misses to the engine's call of the same name.
    pub(super) fn apply_array_in_place(
        &mut self,
        shape: u32,
        callee: NodeId,
        this: NodeId,
        list: NodeId,
    ) -> Label {
        let (miss, done, copied) = (self.asm.label(), self.asm.label(), self.asm.label());
        let held = self.read(callee, M::T0);
        self.asm.asr_imm(M::T1, held, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, miss);
        self.object_address(held, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T1, contract::DATA_FUNCTION);
        self.asm.b_cond(Cond::Ne, miss);
        let held = self.read(list, M::T0);
        // An object of the plain array's layout, while no prototype has an element.
        self.asm.asr_imm(M::T1, held, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, miss);
        self.object_address(held, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.load32(M::T2, shape);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        self.no_elements_or(miss);
        // A dense run, as long as the array, and at most as long as the outgoing area takes.
        self.asm
            .ldrb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
        self.asm.sub_imm_w(M::T1, M::T1, contract::ELEMENTS_DENSE);
        self.asm
            .cmp_imm_w(M::T1, contract::ELEMENTS_HOLEY - contract::ELEMENTS_DENSE);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm
            .ldr_w(M::T0, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .cmp_imm_w(M::T0, crate::opt::graph::APPLY_FORWARDED);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
        if self.graph.raw_doubles {
            self.when_double_run(M::T1, M::T2, miss);
        }
        self.asm.ldr_w(M::T2, M::T1, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        // The elements, a hole made `undefined`, the hole's bits wait in `CALLEE` until the callee
        // goes there.
        self.asm.load64(M::CALLEE, EMPTY_BITS);
        for at in 0..crate::opt::graph::APPLY_FORWARDED {
            let kept = self.asm.label();
            self.asm.cmp_imm_w(M::T0, at);
            self.asm.b_cond(Cond::Ls, copied);
            self.asm.ldr(M::T2, M::T1, at as i32 * 8);
            self.asm.cmp(M::T2, M::CALLEE);
            self.asm.b_cond(Cond::Ne, kept);
            self.asm.load64(M::T2, UNDEFINED);
            self.asm.bind(kept);
            self.asm.str(M::T2, M::SP, (at as i32 + 1) * 8);
        }
        self.asm.bind(copied);
        let held = self.read(this, M::T2);
        self.asm.str(held, M::SP, 0);
        self.asm.mov_w(M::ARGC, M::T0);
        let held = self.read(callee, M::T2);
        self.asm.mov(M::CALLEE, held);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        self.call_in_callee();
        self.unless_threw();
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// `[...array]` onto a list, copied in place for a packed plain array.
    ///
    /// Anything else is the engine's spread.
    pub(super) fn append_spread_in_place(
        &mut self,
        shape: u32,
        list: NodeId,
        iterable: NodeId,
    ) -> Label {
        let (miss, done, again) = (self.asm.label(), self.asm.label(), self.asm.label());
        let raw = self.graph.raw_doubles;
        let held = self.read(iterable, M::T0);
        self.asm.asr_imm(M::T1, held, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, miss);
        self.object_address(held, M::T3);
        self.asm.ldr_w(M::T1, M::T3, contract::OBJECT_SHAPE as i32);
        self.asm.load32(M::T2, shape);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        // Packed smis, doubles held as values, or values, a run with no hole to read through.
        self.asm
            .ldrb(M::T1, M::T3, contract::OBJECT_ELEMENTS_KIND as i32);
        self.asm
            .tbnz(M::T1, contract::ELEMENTS_HOLEY_BIT.trailing_zeros(), miss);
        self.asm
            .sub_imm_w(M::T2, M::T1, contract::ELEMENTS_PACKED_SMI);
        self.asm.cmp_imm_w(
            M::T2,
            contract::ELEMENTS_PACKED - contract::ELEMENTS_PACKED_SMI,
        );
        self.asm.b_cond(Cond::Hi, miss);
        if raw {
            self.asm.cmp_imm_w(M::T1, contract::ELEMENTS_PACKED_DOUBLE);
            self.asm.b_cond(Cond::Eq, miss);
        }
        // As long as its run, and nothing to do where it is empty.
        self.asm
            .ldr_w(M::T0, M::T3, contract::OBJECT_DATA_WORD as i32);
        self.asm.ldr(M::T3, M::T3, contract::OBJECT_ELEMENTS as i32);
        self.asm.ldr_w(M::T2, M::T3, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.cbz_w(M::T0, done);
        // The list, a packed kind as well, widened to the source's.
        let held = self.read(list, M::T5);
        self.asm.mov(M::T5, held);
        self.object_address(M::T5, M::T4);
        self.asm
            .ldrb(M::T2, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
        self.asm
            .tbnz(M::T2, contract::ELEMENTS_HOLEY_BIT.trailing_zeros(), miss);
        self.asm.cmp_imm_w(M::T2, contract::ELEMENTS_PACKED_SMI);
        self.asm.b_cond(Cond::Lo, miss);
        self.asm.cmp_imm_w(M::T2, contract::ELEMENTS_PACKED);
        self.asm.b_cond(Cond::Hi, miss);
        if raw {
            self.asm.cmp_imm_w(M::T2, contract::ELEMENTS_PACKED_DOUBLE);
            self.asm.b_cond(Cond::Eq, miss);
        }
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.csel(M::T2, M::T2, M::T1, Cond::Hs);
        self.asm
            .strb(M::T2, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
        // A dense run with room for them all after its length.
        self.asm.ldr(M::T1, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.ldr_w(M::T2, M::T1, contract::ELEMENTS_CAPACITY);
        self.asm.tbnz(M::T2, 31, miss);
        self.asm.ldr_w(M::T4, M::T1, contract::ELEMENTS_LENGTH);
        self.asm.sub_w(M::T2, M::T2, M::T4);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Lo, miss);
        // The run's new length first, then the words, `T4` is the word in flight.
        self.asm.add_shifted(M::T2, M::T1, M::T4, 3);
        self.asm.add_w(M::T4, M::T4, M::T0);
        self.asm.str_w(M::T4, M::T1, contract::ELEMENTS_LENGTH);
        self.asm.bind(again);
        self.asm.ldr(M::T4, M::T3, 0);
        self.asm.str(M::T4, M::T2, 0);
        self.asm.add_imm(M::T3, M::T3, 8);
        self.asm.add_imm(M::T2, M::T2, 8);
        self.asm.sub_imm_w(M::T0, M::T0, 1);
        self.asm.cbnz_w(M::T0, again);
        // The list's length, the run's.
        self.asm.ldr_w(M::T4, M::T1, contract::ELEMENTS_LENGTH);
        self.object_address(M::T5, M::T2);
        self.asm
            .str_w(M::T4, M::T2, contract::OBJECT_DATA_WORD as i32);
        self.note_written(Cage::Objects);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// [`Op::CallNative`], the engine's native entry with no callee dispatch.
    pub(super) fn native_direct(
        &mut self,
        id: NodeId,
        native: u64,
        function: u32,
        realm: u32,
        argc: u32,
    ) {
        let inputs = self.graph.node(id).inputs.clone();
        for (at, &value) in inputs.iter().enumerate() {
            let held = self.read(value, M::T0);
            self.asm.str(held, M::SP, at as i32 * 8);
        }
        self.asm.load64(M::ARG[1], native);
        self.asm.load32(M::ARG[2], function);
        self.asm.load32(M::ARG[3], realm);
        self.asm.load32(M::ARG[4], argc);
        self.asm.mov_from_sp(M::ARG[5]);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.native_direct);
        self.unless_threw();
        self.write(id, M::RET);
    }

    /// [`Op::CallSpec`], with the receiver's word in the last argument register.
    pub(super) fn spec_direct(
        &mut self,
        id: NodeId,
        spec: u64,
        function: u32,
        realm: u32,
        argc: u32,
        receiver: bool,
    ) {
        let inputs = self.graph.node(id).inputs.clone();
        let (word, values) = if receiver {
            (Some(inputs[0]), &inputs[1..])
        } else {
            (None, (&*inputs))
        };
        for (at, &value) in values.iter().enumerate() {
            let held = self.read(value, M::T0);
            self.asm.str(held, M::SP, at as i32 * 8);
        }
        // The word first, while every register it could be in is as the body left it.
        match word {
            Some(word) => {
                let held = self.read(word, M::ARG[5]);
                if held != M::ARG[5] {
                    self.asm.mov(M::ARG[5], held);
                }
            }
            None => self.asm.load64(M::ARG[5], 0),
        }
        self.asm.load64(M::ARG[1], spec);
        self.asm
            .load64(M::ARG[2], u64::from(function) | u64::from(realm) << 32);
        self.asm.load32(M::ARG[3], argc);
        self.asm.mov_from_sp(M::ARG[4]);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.spec_direct);
        self.unless_threw();
        self.write(id, M::RET);
    }

    /// [`Op::ConstructFor`], a construct with the `new.target` its last input names.
    pub(super) fn invoke_for(&mut self, id: NodeId, argc: u32) {
        let inputs = self.graph.node(id).inputs.clone();
        let (words, target) = inputs[1..].split_at(argc as usize + 1);
        for (at, &value) in words.iter().enumerate() {
            let held = self.read(value, M::T0);
            self.asm.str(held, M::SP, at as i32 * 8);
        }
        let target = self.read(target[0], M::T0);
        self.asm.mov(M::NEW_TARGET, target);
        // Read into its own register rather than into `T0` and moved.
        let callee = self.read(inputs[0], M::CALLEE);
        self.asm.mov(M::CALLEE, callee);
        self.asm.load32(M::ARGC, argc);
        self.call_in_callee();
        self.unless_threw();
        self.write(id, M::RET);
    }

    /// The call of what is in `CALLEE`, through its body's entry or the generic thunk.
    pub(super) fn call_in_callee(&mut self) {
        let (generic, called) = (self.asm.label(), self.asm.label());
        // An object, and a function.
        self.asm.asr_imm(M::T1, M::CALLEE, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, generic);
        self.object_address(M::CALLEE, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T1, contract::DATA_FUNCTION);
        self.asm.b_cond(Cond::Ne, generic);
        // A function of bytecode, a body that is not `NO_CODE`, which one added to is zero, and
        // its body's entry.
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_FUNCTION_CODE as i32);
        self.asm.add_imm_w(M::T1, M::T2, 1);
        self.asm.cbz_w(M::T1, generic);
        self.asm.ldr(M::T4, M::JS_WORLD, World::ENTRIES);
        self.asm.add_shifted(M::T4, M::T4, M::T2, 4);
        self.asm.ldr(M::T0, M::T4, 0);
        self.asm.blr(M::T0);
        self.note_call();
        self.asm.b(called);
        self.asm.bind(generic);
        self.call_address(self.runtime.call_generic);
        self.asm.bind(called);
    }

    /// A generator resumed by a call to its body's dispatcher ([`Op::GeneratorResume`]).
    pub(super) fn generator_resume(&mut self, id: NodeId, realm: u32) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        let (slow, called) = (self.asm.label(), self.asm.label());
        self.resume_generator_call(inputs[0], None, realm, slow)?;
        // A `yield*` hands out its inner iterator's result as it is, whose `done` and `value` the
        // step reads the engine's way, either may be a getter.
        self.asm.cmn_imm(M::RET, 1);
        self.asm.b_cond(Cond::Eq, called);
        let generator = self.read(inputs[0], M::T5);
        self.object_address(generator, M::T4);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.load32(
            M::T3,
            contract::GENERATOR_RUNNING | 0b11 << contract::GENERATOR_STOP_SHIFT,
        );
        self.asm.and_w(M::T2, M::T2, M::T3);
        self.asm.cmp_imm_w(
            M::T2,
            contract::GENERATOR_SUSPENDED
                | contract::GENERATOR_STOP_RESULT << contract::GENERATOR_STOP_SHIFT,
        );
        self.asm.b_cond(Cond::Ne, called);
        self.asm.mov(M::ARG[1], M::RET);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.iterator_result);
        self.asm.b(called);
        // The engine's step, which says what it came to itself.
        self.asm.bind(slow);
        let next = self.read(inputs[1], M::T0);
        self.asm.mov(M::ARG[2], next);
        let iterator = self.read(inputs[0], M::T0);
        self.asm.mov(M::ARG[1], iterator);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        // A generator's step, which no finished flag is read for, the loop's is not finished.
        self.asm.load64(M::ARG[3], FALSE);
        self.call_address(self.runtime.iterator_next);
        self.asm.bind(called);
        // A throw out of a body the call entered left its generator running, finished here.
        let returned = self.asm.label();
        self.asm.cmn_imm(M::RET, 1);
        self.asm.b_cond(Cond::Ne, returned);
        let generator = self.read(inputs[0], M::T0);
        self.asm.mov(M::ARG[1], generator);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.generator_threw);
        self.asm.bind(returned);
        self.unless_threw();
        self.write(id, M::RET);
        Ok(())
    }

    /// The call resuming a generator through its body's dispatcher, where it may.
    pub(super) fn resume_generator_call(
        &mut self,
        generator: NodeId,
        sent: Option<NodeId>,
        realm: u32,
        slow: Label,
    ) -> Result<(), String> {
        // Not begun and suspended are the two lowest states, told apart by the low bit.
        const _: () = assert!(
            contract::GENERATOR_START == 0 && contract::GENERATOR_SUSPENDED == 1,
            "compiled code relies on the contract's `GENERATOR_START`, `GENERATOR_SUSPENDED`"
        );
        let held = self.read(generator, M::T5);
        if held != M::T5 {
            self.asm.mov(M::T5, held);
        }
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T2, contract::DATA_GENERATOR);
        self.asm.b_cond(Cond::Ne, slow);
        // Not begun or suspended, and not async, two of the flags' bits, one compare.
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.load32(
            M::T3,
            contract::GENERATOR_RUNNING | contract::GENERATOR_ASYNC,
        );
        self.asm.and_w(M::T3, M::T2, M::T3);
        self.asm.cmp_imm_w(M::T3, contract::GENERATOR_SUSPENDED);
        self.asm.b_cond(Cond::Hi, slow);
        // Its frame. This code's realm. Its body's dispatcher, which must not want arguments.
        self.asm
            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.ldr_w(M::T3, M::T1, contract::GENERATOR_REALM);
        self.asm.load32(M::T0, realm);
        self.asm.cmp_w(M::T3, M::T0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T3, M::T1, contract::GENERATOR_CODE);
        self.asm.ldr(M::T0, M::JS_WORLD, World::RESUMES);
        self.asm.add_shifted(M::T0, M::T0, M::T3, 3);
        self.asm.ldr(M::T0, M::T0, 0);
        self.asm.cmp_imm(M::T0, 0);
        self.asm.b_cond(Cond::Eq, slow);
        self.asm.tbnz(M::T0, 0, slow);
        // What is sent, on top of the window, where a `yield` waits for it. A body not begun
        // stopped at its `GeneratorStart`, which reads nothing, a first `next`'s value is dropped.
        let unsent = self.asm.label();
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.tbz(M::T2, 0, unsent);
        self.asm.ldr_w(M::T3, M::T1, contract::GENERATOR_TOP);
        self.asm.add_shifted(M::T2, M::T1, M::T3, 3);
        if let Some(value) = sent {
            let held = self.read(value, M::T4);
            self.asm.str(held, M::T2, contract::GENERATOR_WINDOW);
        } else {
            self.asm.load64(M::T4, UNDEFINED);
            self.asm.str(M::T4, M::T2, contract::GENERATOR_WINDOW);
        }
        self.asm.add_imm_w(M::T3, M::T3, 1);
        self.asm.str_w(M::T3, M::T1, contract::GENERATOR_TOP);
        self.asm.bind(unsent);
        // Running, and remembered where it is old and what was sent may be young.
        self.object_address(M::T5, M::T4);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .and_imm_w(M::T2, M::T2, !contract::GENERATOR_RUNNING)
            .ok_or("the running bits' mask")?;
        self.asm
            .orr_imm(M::T2, M::T2, u64::from(contract::GENERATOR_EXECUTING))
            .ok_or("the running bit")?;
        self.asm
            .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        if let Some(value) = sent {
            self.barrier(Cage::Objects, value);
        }
        // In the world, for the dispatcher. The call, its function, no arguments, its `this`.
        self.asm.str(M::T5, M::JS_WORLD, World::OSR_GENERATOR);
        self.asm.ldr(M::T2, M::T1, contract::GENERATOR_THIS);
        self.asm.str(M::T2, M::SP, 0);
        self.asm.ldr(M::CALLEE, M::T1, contract::GENERATOR_FUNCTION);
        self.asm.load32(M::ARGC, 0);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        self.asm.blr(M::T0);
        self.note_call();
        Ok(())
    }

    /// `g.next(v)` of a generator in the code ([`Op::GeneratorNext`]).
    ///
    /// What the call came to made into `{value, done}` in place, else the built-in's.
    pub(super) fn generator_next(
        &mut self,
        id: NodeId,
        realm: u32,
        shape: u32,
        capacity: contract::Capacity,
    ) -> Result<(), String> {
        let (SlotPlace::Record(value), SlotPlace::Record(done)) = (
            contract::slot_place(0, capacity),
            contract::slot_place(1, capacity),
        ) else {
            return Err(
                "an iterator result's layout holds `value` and `done` in its record".into(),
            );
        };
        let inputs = self.graph.node(id).inputs.clone();
        let (slow, returned, yielded, answered) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.resume_generator_call(inputs[1], Some(inputs[2]), realm, slow)?;
        self.asm.cmn_imm(M::RET, 1);
        self.asm.b_cond(Cond::Ne, returned);
        let generator = self.read(inputs[1], M::T0);
        self.asm.mov(M::ARG[1], generator);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.generator_threw);
        self.asm.b(answered);
        self.asm.bind(returned);
        let generator = self.read(inputs[1], M::T5);
        if generator != M::T5 {
            self.asm.mov(M::T5, generator);
        }
        self.object_address(M::T5, M::T4);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        // A `yield*`'s inner result, as it is.
        self.asm.load32(
            M::T3,
            contract::GENERATOR_RUNNING | 0b11 << contract::GENERATOR_STOP_SHIFT,
        );
        self.asm.and_w(M::T3, M::T2, M::T3);
        self.asm.cmp_imm_w(
            M::T3,
            contract::GENERATOR_SUSPENDED
                | contract::GENERATOR_STOP_RESULT << contract::GENERATOR_STOP_SHIFT,
        );
        self.asm.b_cond(Cond::Eq, answered);
        // Its body returned, finished, its window let go.
        self.asm
            .and_imm_w(M::T3, M::T2, contract::GENERATOR_RUNNING)
            .ok_or("the running bits' mask")?;
        self.asm.cmp_imm_w(M::T3, contract::GENERATOR_EXECUTING);
        self.asm.b_cond(Cond::Ne, yielded);
        self.asm
            .orr_imm(M::T2, M::T2, u64::from(contract::GENERATOR_DONE))
            .ok_or("the finished bits")?;
        self.asm
            .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.load32(M::T3, 0);
        self.asm.str_w(M::T3, M::T1, contract::GENERATOR_TOP);
        // `{value, done}`, the value kept in `T5` across a refill of the window. `done` read off
        // the flags after it, finished or not.
        self.asm.bind(yielded);
        self.asm.mov(M::T5, M::RET);
        self.take_from_window(shape, capacity, UNDEFINED);
        self.asm.str(M::T5, M::T4, value);
        let generator = self.read(inputs[1], M::T0);
        self.object_address(generator, M::T2);
        self.asm
            .ldr_w(M::T3, M::T2, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .and_imm_w(M::T3, M::T3, contract::GENERATOR_RUNNING)
            .ok_or("the running bits' mask")?;
        self.asm.cmp_imm_w(M::T3, contract::GENERATOR_DONE);
        self.asm.cset_w(M::T3, Cond::Eq);
        self.asm.load64(M::T2, FALSE);
        self.asm.orr(M::T3, M::T2, M::T3);
        self.asm.str(M::T3, M::T4, done);
        self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
        self.asm.orr(M::RET, M::T3, M::T1);
        self.asm.b(answered);
        // The built-in, the ordinary way.
        self.asm.bind(slow);
        let receiver = self.read(inputs[1], M::T0);
        self.asm.str(receiver, M::SP, 0);
        let sent = self.read(inputs[2], M::T0);
        self.asm.str(sent, M::SP, 8);
        let next = self.read(inputs[0], M::T0);
        self.asm.mov(M::CALLEE, next);
        self.asm.load32(M::ARGC, 1);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        self.call_address(self.runtime.call_generic);
        self.asm.bind(answered);
        self.unless_threw();
        self.write(id, M::RET);
        Ok(())
    }

    /// A `for await` step over an async generator, asked in the code ([`Op::AsyncGeneratorNext`]).
    ///
    /// Every check comes before anything is written. Anything else the engine follows through.
    pub(super) fn async_generator_next(
        &mut self,
        id: NodeId,
        realm: u32,
        next: u64,
        asked: u32,
    ) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        let (slow, answered) = (self.asm.label(), self.asm.label());
        let held = self.read(inputs[0], M::T0);
        self.asm.load64(M::T1, next);
        self.asm.cmp(held, M::T1);
        self.asm.b_cond(Cond::Ne, slow);
        self.promise_plain_flags();
        self.asm.b_cond(Cond::Ne, slow);
        let held = self.read(inputs[1], M::T5);
        if held != M::T5 {
            self.asm.mov(M::T5, held);
        }
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T2, contract::DATA_GENERATOR);
        self.asm.b_cond(Cond::Ne, slow);
        // Stopped at a `yield` or not started, the two differ in the bit this mask leaves out.
        const {
            assert!(
                contract::GENERATOR_START == 0 && contract::GENERATOR_SUSPENDED == 1,
                "compiled code relies on the contract's `GENERATOR_START`, `GENERATOR_SUSPENDED`"
            );
        };
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .and_imm_w(M::T2, M::T2, 0xfe)
            .ok_or("a byte's mask")?;
        self.asm.cmp_imm_w(
            M::T2,
            contract::GENERATOR_STOP_YIELD << contract::GENERATOR_STOP_SHIFT
                | contract::GENERATOR_ASYNC,
        );
        self.asm.b_cond(Cond::Ne, slow);
        self.asm
            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.ldr_w(M::T3, M::T1, contract::GENERATOR_REALM);
        self.asm.load32(M::T0, realm);
        self.asm.cmp_w(M::T3, M::T0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T3, M::T1, contract::GENERATOR_CODE);
        self.asm.ldr(M::T0, M::JS_WORLD, World::RESUMES);
        self.asm.add_shifted(M::T0, M::T0, M::T3, 3);
        self.asm.ldr(M::T0, M::T0, 0);
        self.asm.cmp_imm(M::T0, 0);
        self.asm.b_cond(Cond::Eq, slow);
        self.asm.tbnz(M::T0, 0, slow);
        self.asm.ldr(M::T2, M::T1, contract::GENERATOR_QUEUE);
        self.asm.cmp_imm(M::T2, 0);
        self.asm.b_cond(Cond::Eq, slow);
        self.asm.ldr_w(M::T3, M::T2, -8);
        self.asm.cmp_imm_w(M::T3, 0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T3, M::T2, -4);
        self.asm.cmp_imm_w(M::T3, 3);
        self.asm.b_cond(Cond::Lo, slow);
        // Taken, the request, who asks, nothing sent, the body that asks.
        self.asm.load64(M::T3, TAG_INT | u64::from(asked));
        self.asm.str(M::T3, M::T2, 0);
        self.asm.load64(M::T3, UNDEFINED);
        self.asm.str(M::T3, M::T2, 8);
        let body = self.read(inputs[2], M::T3);
        self.asm.str(body, M::T2, 16);
        self.asm.load32(M::T3, 3);
        self.asm.str_w(M::T3, M::T2, -8);
        // The generator now names the body in its queue, remembered where it is old.
        self.barrier(Cage::Objects, inputs[2]);
        // `undefined` on top of its window, where its `yield` waits for what is sent. A body not
        // started waits for nothing.
        let started = self.asm.label();
        self.object_address(M::T5, M::T4);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.tbz(M::T2, 0, started);
        self.asm.ldr_w(M::T3, M::T1, contract::GENERATOR_TOP);
        self.asm.add_shifted(M::T2, M::T1, M::T3, 3);
        self.asm.load64(M::T4, UNDEFINED);
        self.asm.str(M::T4, M::T2, contract::GENERATOR_WINDOW);
        self.asm.add_imm_w(M::T3, M::T3, 1);
        self.asm.str_w(M::T3, M::T1, contract::GENERATOR_TOP);
        self.asm.bind(started);
        // Running, resumed with a `next`, in the world for the dispatcher. The call, its function,
        // no arguments, its `this`.
        self.object_address(M::T5, M::T4);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .and_imm_w(M::T2, M::T2, !contract::GENERATOR_RUNNING)
            .ok_or("the running bits' mask")?;
        self.asm
            .orr_imm(M::T2, M::T2, u64::from(contract::GENERATOR_EXECUTING))
            .ok_or("the running bit")?;
        self.asm
            .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.load32(M::T2, 0);
        self.asm.str_w(M::T2, M::JS_WORLD, World::RESUME_MODE);
        self.asm.str(M::T5, M::JS_WORLD, World::OSR_GENERATOR);
        self.asm.ldr(M::T2, M::T1, contract::GENERATOR_THIS);
        self.asm.str(M::T2, M::SP, 0);
        self.asm.ldr(M::CALLEE, M::T1, contract::GENERATOR_FUNCTION);
        self.asm.load32(M::ARGC, 0);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        self.asm.blr(M::T0);
        self.note_call();
        self.asm.load64(M::T0, contract::ANSWER_COMING);
        self.asm.cmp(M::RET, M::T0);
        self.asm.b_cond(Cond::Eq, answered);
        self.asm.mov(M::ARG[2], M::RET);
        let generator = self.read(inputs[1], M::T0);
        self.asm.mov(M::ARG[1], generator);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.async_generator_asked);
        self.asm.b(answered);
        // The engine's step.
        self.asm.bind(slow);
        let body = self.read(inputs[2], M::T0);
        self.asm.mov(M::ARG[3], body);
        let iterator = self.read(inputs[1], M::T0);
        self.asm.mov(M::ARG[2], iterator);
        let next = self.read(inputs[0], M::T0);
        self.asm.mov(M::ARG[1], next);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.next_for_await);
        self.asm.bind(answered);
        self.unless_threw();
        self.write(id, M::RET);
        Ok(())
    }

    /// What a generator step came to ([`Op::GeneratorStepped`]), a returned body finished here.
    pub(super) fn generator_stepped(&mut self, id: NodeId) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        let done = self.asm.label();
        let answer = self.read(inputs[1], M::T0);
        if answer != M::T0 {
            self.asm.mov(M::T0, answer);
        }
        let generator = self.read(inputs[0], M::T5);
        if generator != M::T5 {
            self.asm.mov(M::T5, generator);
        }
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, done);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T2, contract::DATA_GENERATOR);
        self.asm.b_cond(Cond::Ne, done);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .and_imm_w(M::T3, M::T2, contract::GENERATOR_RUNNING)
            .ok_or("the running bits' mask")?;
        self.asm.cmp_imm_w(M::T3, contract::GENERATOR_EXECUTING);
        self.asm.b_cond(Cond::Ne, done);
        self.asm
            .orr_imm(M::T2, M::T2, u64::from(contract::GENERATOR_DONE))
            .ok_or("the finished bits")?;
        self.asm
            .str_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.load32(M::T3, 0);
        self.asm.str_w(M::T3, M::T1, contract::GENERATOR_TOP);
        self.asm.load64(M::T0, abi::DONE);
        self.asm.bind(done);
        let into = self.destination(id, M::T0);
        if into != M::T0 {
            self.asm.mov(into, M::T0);
        }
        self.write(id, into);
        Ok(())
    }

    /// `super(…)` the engine's way ([`Op::SuperConstruct`]).
    pub(super) fn super_construct(&mut self, id: NodeId, argc: u32) {
        let inputs = self.graph.node(id).inputs.clone();
        self.asm.load64(M::T0, EMPTY_BITS);
        self.asm.str(M::T0, M::SP, 0);
        for (at, &value) in inputs[2..].iter().enumerate() {
            let held = self.read(value, M::T0);
            self.asm.str(held, M::SP, (at as i32 + 1) * 8);
        }
        let new_target = self.read(inputs[1], M::T0);
        self.asm.mov(M::NEW_TARGET, new_target);
        let parent = self.read(inputs[0], M::T0);
        self.asm.mov(M::CALLEE, parent);
        self.asm.load32(M::ARGC, argc);
        self.call_address(self.runtime.call_generic);
        self.unless_threw();
        self.write(id, M::RET);
    }

    /// `new` of a constructor the site could not name.
    ///
    /// The creation table's record makes the instance from the window. The refill comes last.
    pub(super) fn construct(&mut self, id: NodeId, argc: u32) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        for (at, &value) in inputs[1..].iter().enumerate() {
            let held = self.read(value, M::T0);
            self.asm.str(held, M::SP, (at as i32 + 1) * 8);
        }
        let (refill, back, generic, called) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let (other, enter) = (self.asm.label(), self.asm.label());
        self.asm.bind(back);
        let constructor = self.read(inputs[0], M::T0);
        self.asm.mov(M::CALLEE, constructor);
        self.asm.mov(M::NEW_TARGET, constructor);
        self.asm.load32(M::ARGC, argc);
        // A function of bytecode that makes its `this` before its body runs.
        self.asm.asr_imm(M::T1, M::CALLEE, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, generic);
        self.object_address(M::CALLEE, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T1, contract::DATA_FUNCTION);
        self.asm.b_cond(Cond::Ne, generic);
        self.asm
            .ldr_w(M::T5, M::T4, contract::OBJECT_FUNCTION_CODE as i32);
        self.asm.add_imm_w(M::T1, M::T5, 1);
        self.asm.cbz_w(M::T1, generic);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_FUNCTION_STATE as i32);
        self.asm.load64(M::T0, self.runtime.functions as u64);
        self.asm.load32(M::T3, contract::FUNCTION_SIZE as u32);
        self.asm.umaddl(M::T0, M::T2, M::T3, M::T0);
        self.asm
            .ldrb(M::T1, M::T0, contract::FUNCTION_CONSTRUCTOR as i32);
        self.asm
            .sub_imm_w(M::T1, M::T1, u32::from(contract::CONSTRUCTOR_BASE));
        self.asm.cmp_imm_w(
            M::T1,
            u32::from(contract::CONSTRUCTOR_CLASS_BASE - contract::CONSTRUCTOR_BASE),
        );
        self.asm.b_cond(Cond::Hi, other);
        self.asm
            .ldrb(M::T1, M::T0, contract::FUNCTION_PRIVATE_METHODS as i32);
        self.asm.cbnz_w(M::T1, generic);
        // Its record in the creation table, still true of it.
        self.asm.mov_w(M::T1, M::CALLEE);
        self.asm.load64(M::T2, contract::CREATION_HASH);
        self.asm.mul(M::T1, M::T1, M::T2);
        self.asm.lsr_imm(M::T1, M::T1, contract::CREATION_SHIFT);
        self.asm
            .and_imm(M::T1, M::T1, (contract::CREATIONS - 1) as u64)
            .ok_or("the creation table's mask")?;
        self.asm.load32(M::T2, contract::CREATION_SIZE as u32);
        self.asm.load64(M::T3, self.runtime.creations as u64);
        self.asm.umaddl(M::T3, M::T1, M::T2, M::T3);
        self.asm
            .ldr_w(M::T1, M::T3, contract::CREATION_CONSTRUCTOR as i32);
        self.asm.cmp_w(M::T1, M::CALLEE);
        self.asm.b_cond(Cond::Ne, generic);
        self.asm
            .ldr_w(M::T1, M::T3, contract::CREATION_CONSTRUCTOR_SHAPE as i32);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, generic);
        self.asm
            .ldr_w(M::T1, M::T3, contract::CREATION_PROTOTYPE_SLOT as i32);
        self.slot_numbered(M::T4, M::T1, M::T2, generic);
        self.asm
            .ldr_w(M::T1, M::T3, contract::CREATION_PROTOTYPE as i32);
        self.asm.movz(M::T0, (TAG_OBJECT >> 48) as u16, 48);
        self.asm.orr(M::T1, M::T1, M::T0);
        self.asm.cmp(M::T2, M::T1);
        self.asm.b_cond(Cond::Ne, generic);
        // Room for the instance, of the record's size in its window. Then the instance, with its
        // layout.
        self.asm
            .ldrb(M::T0, M::T3, contract::CREATION_GRANULES as i32);
        self.asm
            .ldrb(M::T2, M::T3, contract::CREATION_WINDOW as i32);
        self.asm.add_shifted(
            M::T4,
            M::JS_OBJECTS,
            M::T2,
            contract::WINDOW_BYTES.trailing_zeros(),
        );
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Lo, refill);
        self.outlines
            .push((refill, back, Outline::RefillT0, self.current, self.at));
        self.asm
            .ldr_w(M::T0, M::T3, contract::CREATION_SHAPE as i32);
        self.take_blank_sized();
        self.asm.movz(M::T3, (TAG_OBJECT >> 48) as u16, 48);
        self.asm.orr(M::T1, M::T1, M::T3);
        self.asm.str(M::T1, M::SP, 0);
        // The constructor's own entry, with the instance as its receiver. What it answers unless
        // that is a primitive, and the instance, still in the outgoing area, if it is.
        self.asm.bind(enter);
        self.asm.ldr(M::T4, M::JS_WORLD, World::ENTRIES);
        self.asm.add_shifted(M::T4, M::T4, M::T5, 4);
        self.asm.ldr(M::T0, M::T4, 0);
        self.asm.blr(M::T0);
        self.note_call();
        self.asm.cmn_imm(M::RET, 1);
        self.asm.b_cond(Cond::Eq, called);
        self.asm.asr_imm(M::T1, M::RET, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Eq, called);
        self.asm.ldr(M::RET, M::SP, 0);
        self.asm.b(called);
        // A derived class's constructor, the hole for a receiver, and the entry as for any other.
        self.asm.bind(other);
        self.asm.cmp_imm_w(
            M::T1,
            u32::from(contract::CONSTRUCTOR_DERIVED - contract::CONSTRUCTOR_BASE),
        );
        self.asm.b_cond(Cond::Ne, generic);
        self.asm.load64(M::T0, EMPTY_BITS);
        self.asm.str(M::T0, M::SP, 0);
        self.asm.b(enter);
        self.asm.bind(generic);
        self.asm.load64(M::T0, UNDEFINED);
        self.asm.str(M::T0, M::SP, 0);
        self.call_address(self.runtime.call_generic);
        self.asm.bind(called);
        self.unless_threw();
        self.write(id, M::RET);
        Ok(())
    }

    /// The megamorphic read ([`Op::LoadMegamorphic`]) through the shared table.
    ///
    /// An absence, an own slot or a holder's slot while the prototypes hold, else the engine's
    /// read.
    pub(super) fn load_megamorphic(
        &mut self,
        id: NodeId,
        table: u64,
        key: u64,
        probe: u32,
        read: Read,
        length: bool,
    ) -> Result<(), String> {
        let receiver = self.read(self.input(id, 0)?, M::T5);
        if receiver != M::T5 {
            self.asm.mov(M::T5, receiver);
        }
        let into = self.destination(id, M::T0);
        let (slow, done, other) = (self.asm.label(), self.asm.label(), self.asm.label());
        if length {
            self.string_or_array_length(into, done);
        }
        self.table_layout(slow);
        // The entry, the name's side of the probe is a constant, the layout's an add.
        self.asm.load32(M::T2, probe);
        self.asm.add_w(M::T2, M::T2, M::T1);
        self.asm
            .and_imm_w(M::T2, M::T2, (contract::KNOWN_SIZE - 1) as u32)
            .ok_or("the table's mask")?;
        self.asm.load64(M::T3, table);
        self.asm
            .add_shifted(M::T3, M::T3, M::T2, contract::KNOWN_SHIFT);
        self.asm.ldr(M::T2, M::T3, contract::KNOWN_KEY as i32);
        self.asm.load64(M::T0, key);
        self.asm.cmp(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_SHAPE as i32);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Ne, slow);
        self.own_inline(into, other);
        self.asm.bind(done);
        self.write(id, into);
        self.colds.push((
            Cold::Answer {
                other,
                into,
                slow,
                done,
                node: id,
                receiver: None,
            },
            self.at,
        ));
        self.colds.push((
            Cold::Read {
                slow,
                done,
                into,
                node: id,
                read,
            },
            self.at,
        ));
        Ok(())
    }

    /// `length` of a string or an array, the receiver in `T5`.
    pub(super) fn string_or_array_length(&mut self, into: Reg, done: Label) {
        let (not_string, other) = (self.asm.label(), self.asm.label());
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, contract::TAG_STRING);
        self.asm.b_cond(Cond::Ne, not_string);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_handle(M::T1, M::T2, M::T5, M::T3);
        self.asm.movz(M::T2, (TAG_INT >> 48) as u16, 48);
        self.asm.orr(into, M::T2, M::T1);
        self.asm.b(done);
        self.asm.bind(not_string);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, other);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T1, contract::DATA_ARRAY);
        self.asm.b_cond(Cond::Ne, other);
        self.asm
            .ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.tbnz(M::T1, 31, other);
        self.asm.movz(M::T2, (TAG_INT >> 48) as u16, 48);
        self.asm.orr(into, M::T2, M::T1);
        self.asm.b(done);
        self.asm.bind(other);
    }

    /// The common shared-table answer in line, an own record slot ([`contract::KNOWN_OWN_INLINE`]).
    pub(super) fn own_inline(&mut self, into: Reg, other: Label) {
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .and_imm_w(M::T2, M::T0, contract::KNOWN_OWN_INLINE)
            .expect("one bit");
        self.asm.cbz_w(M::T2, other);
        self.asm.lsr_imm(M::T0, M::T0, contract::KNOWN_WORD_SHIFT);
        self.asm.ldr_indexed(into, M::T4, M::T0);
    }

    /// `name in object` from the shared table ([`Op::HasMegamorphic`]).
    pub(super) fn has_megamorphic(
        &mut self,
        id: NodeId,
        table: u64,
        key: u64,
        probe: u32,
        op: u8,
        site: OperatorSite,
    ) -> Result<(), String> {
        let object = self.read(self.input(id, 1)?, M::T5);
        if object != M::T5 {
            self.asm.mov(M::T5, object);
        }
        let into = self.destination(id, M::T0);
        let (slow, done) = (self.asm.label(), self.asm.label());
        // An object whose names are its layout's, a proxy has the same layout as `{}` and answers
        // for itself.
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.names_in_layout(M::T1, slow);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        // The entry, as `load_megamorphic` finds it.
        self.asm.load32(M::T2, probe);
        self.asm.add_w(M::T2, M::T2, M::T1);
        self.asm
            .and_imm_w(M::T2, M::T2, (contract::KNOWN_SIZE - 1) as u32)
            .ok_or("the table's mask")?;
        self.asm.load64(M::T3, table);
        self.asm
            .add_shifted(M::T3, M::T3, M::T2, contract::KNOWN_SHIFT);
        self.asm.ldr(M::T2, M::T3, contract::KNOWN_KEY as i32);
        self.asm.load64(M::T0, key);
        self.asm.cmp(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_SHAPE as i32);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Ne, slow);
        self.presence(into, slow, done);
        self.asm.bind(slow);
        self.engine_in(id, into, op, site)?;
        self.asm.bind(done);
        self.write(id, into);
        Ok(())
    }

    /// What a shared-table entry says of `in`, into `into`, anything else to `slow`.
    pub(super) fn presence(&mut self, into: Reg, slow: Label, done: Label) {
        let (yes, no, generation) = (self.asm.label(), self.asm.label(), self.asm.label());
        // An absence, which an addition's entry may say too. Otherwise `next` none, a slot, the
        // object's own, or a holder's.
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .tbnz(M::T0, contract::KNOWN_ABSENT.trailing_zeros(), generation);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_NEXT as i32);
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_HOLDER as i32);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Eq, yes);
        // A holder's slot or an absence, while nothing on any prototype has moved.
        self.asm.bind(generation);
        self.asm
            .ldr_w(M::T0, M::T3, contract::KNOWN_GENERATION as i32);
        self.asm.ldr_w(M::T4, M::JS_WORLD, World::PROTOS);
        self.asm.cmp_w(M::T0, M::T4);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .tbnz(M::T0, contract::KNOWN_ABSENT.trailing_zeros(), no);
        self.asm.bind(yes);
        self.asm.load64(into, TRUE);
        self.asm.b(done);
        self.asm.bind(no);
        self.asm.load64(into, FALSE);
        self.asm.b(done);
    }

    /// The engine's `in` of the node's key and the object in `T5`.
    pub(super) fn engine_in(
        &mut self,
        id: NodeId,
        into: Reg,
        op: u8,
        site: OperatorSite,
    ) -> Result<(), String> {
        let name = self.read(self.input(id, 0)?, M::ARG[4]);
        if name != M::ARG[4] {
            self.asm.mov(M::ARG[4], name);
        }
        self.asm.mov(M::ARG[5], M::T5);
        self.asm.load64(M::ARG[1], u64::from(op));
        self.asm.load64(M::ARG[2], u64::from(site.code));
        self.asm.load64(M::ARG[3], u64::from(site.at));
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.compare);
        self.unless_threw();
        self.asm.mov(into, M::RET);
        Ok(())
    }

    /// `key in object` from the shared table by the key's word ([`Op::HasKeyed`]).
    pub(super) fn has_keyed(
        &mut self,
        id: NodeId,
        table: u64,
        op: u8,
        site: OperatorSite,
    ) -> Result<(), String> {
        let object = self.read(self.input(id, 1)?, M::T5);
        if object != M::T5 {
            self.asm.mov(M::T5, object);
        }
        let into = self.destination(id, M::T0);
        let (slow, done, again) = (self.asm.label(), self.asm.label(), self.asm.label());
        self.asm.bind(again);
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.names_in_layout(M::T1, slow);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.keyed_entry(self.input(id, 0)?, table, 0, slow, again)?;
        self.presence(into, slow, done);
        self.asm.bind(slow);
        self.engine_in(id, into, op, site)?;
        self.asm.bind(done);
        self.write(id, into);
        Ok(())
    }

    /// A string of one to nine ASCII digits as the double it spells.
    pub(super) fn digits_to_float64(
        &mut self,
        bits: Reg,
        into: FReg,
        not_string: Label,
        out: Label,
        done: Label,
    ) {
        let digit = self.asm.label();
        self.cmp_tag(M::T1, contract::TAG_STRING);
        self.asm.b_cond(Cond::Ne, not_string);
        // Its length, one to nine, and its units, flat (a rope's word is zero), a byte each.
        self.asm.mov_w(M::T3, bits);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T4, M::T2, M::T3);
        self.asm.sub_imm_w(M::T5, M::T4, 1);
        self.asm.cmp_imm_w(M::T5, 8);
        self.asm.b_cond(Cond::Hi, out);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_element(M::T2, M::T2, M::T3, M::T5);
        self.asm.cmp_imm(M::T2, 0);
        self.asm.b_cond(Cond::Eq, out);
        self.asm.tbnz(M::T2, 63, out);
        // `sum = sum * 10 + digit`, unit by unit. Anything but a digit leaves.
        self.asm.movz(M::T3, 0, 0);
        self.asm.movz(M::T5, 0, 0);
        self.asm.movz(M::T0, 10, 0);
        self.asm.bind(digit);
        self.asm.ldrb_indexed(M::T1, M::T2, M::T5);
        self.asm.sub_imm_w(M::T1, M::T1, u32::from(b'0'));
        self.asm.cmp_imm_w(M::T1, 9);
        self.asm.b_cond(Cond::Hi, out);
        self.asm.mul(M::T3, M::T3, M::T0);
        self.asm.add(M::T3, M::T3, M::T1);
        self.asm.add_imm_w(M::T5, M::T5, 1);
        self.asm.cmp_w(M::T5, M::T4);
        self.asm.b_cond(Cond::Lo, digit);
        self.asm.scvtf_w(into, M::T3);
        self.asm.b(done);
    }

    /// `hasOwnProperty` from the shared table ([`Op::HasOwn`]).
    pub(super) fn has_own(
        &mut self,
        id: NodeId,
        table: u64,
        functions: bool,
    ) -> Result<(), String> {
        const _: () = assert!(
            contract::DATA_ORDINARY == 0 && contract::KNOWN_ACCESSOR == contract::NONE_ID - 1,
            "compiled code relies on the contract's `DATA_ORDINARY`, `KNOWN_ACCESSOR`, `NONE_ID`"
        );
        let object = self.read(self.input(id, 0)?, M::T5);
        if object != M::T5 {
            self.asm.mov(M::T5, object);
        }
        let into = self.destination(id, M::T0);
        let (slow, done, no, again) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.bind(again);
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        if functions {
            let named = self.asm.label();
            self.asm.cbz_w(M::T1, named);
            self.asm.cmp_imm_w(M::T1, contract::DATA_FUNCTION);
            self.asm.b_cond(Cond::Ne, slow);
            self.asm.bind(named);
        } else {
            self.asm.cbnz_w(M::T1, slow);
        }
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.keyed_entry(self.input(id, 1)?, table, 0, slow, again)?;
        // An absence, which an addition's entry may say too, is no own name.
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .tbnz(M::T0, contract::KNOWN_ABSENT.trailing_zeros(), no);
        // Nor is a `next` below the getter's mark, which is a layout, an absence or an addition. A
        // slot or a getter is the object's own where the entry names no holder.
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_NEXT as i32);
        self.asm.load32(M::T0, contract::KNOWN_ACCESSOR);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Lo, no);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_HOLDER as i32);
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, no);
        self.asm.load64(into, TRUE);
        self.asm.b(done);
        self.asm.bind(no);
        self.asm.load64(into, FALSE);
        self.asm.b(done);
        // The engine's `hasOwnProperty`, which writes the table's answer.
        self.asm.bind(slow);
        let key = self.read(self.input(id, 1)?, M::ARG[2]);
        if key != M::ARG[2] {
            self.asm.mov(M::ARG[2], key);
        }
        self.asm.mov(M::ARG[1], M::T5);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.has_own);
        self.unless_threw();
        self.asm.mov(into, M::RET);
        self.asm.bind(done);
        self.write(id, into);
        Ok(())
    }

    /// The megamorphic keyed read ([`Op::LoadKeyed`]), else the engine's element read.
    pub(super) fn load_keyed(
        &mut self,
        id: NodeId,
        table: u64,
        code: u32,
        at: u32,
        with_receiver: bool,
        holes: [u32; 2],
    ) -> Result<(), String> {
        let receiver = self.read(self.input(id, 0)?, M::T5);
        if receiver != M::T5 {
            self.asm.mov(M::T5, receiver);
        }
        let into = self.destination(id, M::T0);
        let (slow, done, named, again) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.bind(again);
        self.element_by_index(self.input(id, 1)?, into, named, slow, done, holes);
        self.asm.bind(named);
        self.table_layout(slow);
        self.keyed_entry(self.input(id, 1)?, table, 0, slow, again)?;
        let other = self.asm.label();
        self.own_inline(into, other);
        self.asm.bind(done);
        self.write(id, into);
        let key = self.input(id, 1)?;
        let receiver = if with_receiver {
            Some(self.input(id, 2)?)
        } else {
            None
        };
        self.colds.push((
            Cold::Answer {
                other,
                into,
                slow,
                done,
                node: id,
                receiver,
            },
            self.at,
        ));
        self.colds.push((
            Cold::Read {
                slow,
                done,
                into,
                node: id,
                read: Read::Keyed {
                    code,
                    at,
                    key,
                    receiver,
                },
            },
            self.at,
        ));
        Ok(())
    }

    /// `object[index]` by the object's own kind.
    ///
    /// Holes and reads past the run of an object of a layout `holes` names (a plain array's, a
    /// plain object's) are `undefined` while the protector holds.
    pub(super) fn element_by_index(
        &mut self,
        key: NodeId,
        into: Reg,
        not_index: Label,
        slow: Label,
        done: Label,
        holes: [u32; 2],
    ) {
        let holes = holes.map(|layout| (layout != u32::MAX).then_some(layout));
        let key = self.read(key, M::T0);
        self.asm.asr_imm(M::T1, key, 48);
        self.cmp_tag(M::T1, TAG_INT);
        self.asm.b_cond(Cond::Ne, not_index);
        self.asm.mov_w(M::T2, key);
        self.asm.asr_imm(M::T1, M::T5, 48);
        let string = self.asm.label();
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, string);
        self.object_address(M::T5, M::T4);
        let (dense, typed) = (self.asm.label(), self.asm.label());
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T1, contract::DATA_ARRAY);
        self.asm.b_cond(Cond::Eq, dense);
        self.asm.cmp_imm_w(M::T1, contract::DATA_ORDINARY);
        self.asm.b_cond(Cond::Eq, dense);
        self.asm.cmp_imm_w(M::T1, contract::DATA_INTERNAL);
        self.asm.b_cond(Cond::Eq, typed);
        // An unmapped `arguments` object's run is read as an array's.
        self.asm.cmp_imm_w(M::T1, contract::DATA_ARGUMENTS);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm
            .ldrb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
        self.asm.cmp_imm_w(M::T1, contract::ELEMENTS_MAPPED);
        self.asm.b_cond(Cond::Eq, slow);
        // A dense run, in bounds, and not a hole, which is the prototypes' to answer.
        self.asm.bind(dense);
        let (doubles, beyond) = (
            self.asm.label(),
            if holes == [None, None] {
                slow
            } else {
                self.asm.label()
            },
        );
        self.asm.ldr(M::T3, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_CAPACITY);
        self.asm.tbnz(M::T1, 31, slow);
        if self.graph.raw_doubles {
            self.asm
                .tbnz(M::T1, contract::ELEMENTS_DOUBLE.trailing_zeros(), doubles);
        }
        self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Hs, beyond);
        self.asm.mov_w(M::T2, M::T2);
        self.asm.ldr_indexed(M::T0, M::T3, M::T2);
        self.asm.load64(M::T1, EMPTY_BITS);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Eq, beyond);
        if into != M::T0 {
            self.asm.mov(into, M::T0);
        }
        self.asm.b(done);
        // A double run of doubles' own bits, the same, the hole its NaN, the double boxed.
        if self.graph.raw_doubles {
            self.asm.bind(doubles);
            self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_LENGTH);
            self.asm.cmp_w(M::T2, M::T1);
            self.asm.b_cond(Cond::Hs, beyond);
            self.asm.mov_w(M::T2, M::T2);
            self.asm.ldr_indexed(M::T0, M::T3, M::T2);
            self.asm.load64(M::T1, contract::HOLE_NAN);
            self.asm.cmp(M::T0, M::T1);
            self.asm.b_cond(Cond::Eq, beyond);
            self.asm.fmov_to_d(M::FT0, M::T0);
            self.box_double(M::FT0, into, false, M::T3);
            self.asm.b(done);
        }
        // A hole or past-the-run index of a plain array or object is `undefined` while the
        // protector holds.
        if holes != [None, None] {
            self.asm.bind(beyond);
            self.asm.tbnz(M::T2, 31, slow);
            self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
            let plain = self.asm.label();
            if let [Some(array), Some(_)] = holes {
                self.cmp_w_constant(M::T1, array as i32);
                self.asm.b_cond(Cond::Eq, plain);
            }
            if let Some(last) = holes[1].or(holes[0]) {
                self.cmp_w_constant(M::T1, last as i32);
                self.asm.b_cond(Cond::Ne, slow);
            }
            self.asm.bind(plain);
            self.no_elements_or(slow);
            self.asm.load64(into, UNDEFINED);
            self.asm.b(done);
        }
        // A typed array whose window compiled code may read, in bounds, then by its kind.
        self.asm.bind(typed);
        self.window_address(M::T4, M::T3);
        self.asm.ldrb(M::T1, M::T3, contract::WINDOW_KIND as i32);
        self.asm.ldr_w(M::T0, M::T3, contract::WINDOW_LENGTH as i32);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Hs, slow);
        self.asm.ldr(M::T3, M::T3, contract::WINDOW_BASE as i32);
        self.asm.mov_w(M::T2, M::T2);
        for kind in 0u8..=8 {
            let next = self.asm.label();
            self.asm.cmp_imm_w(M::T1, u32::from(kind));
            self.asm.b_cond(Cond::Ne, next);
            match kind {
                0..=5 => {
                    match kind {
                        0 => self.asm.ldrsb_indexed(M::T0, M::T3, M::T2),
                        1 | 2 => self.asm.ldrb_indexed(M::T0, M::T3, M::T2),
                        3 => self.asm.ldrsh_indexed(M::T0, M::T3, M::T2),
                        4 => self.asm.ldrh_indexed(M::T0, M::T3, M::T2),
                        _ => self.asm.ldr_w_indexed(M::T0, M::T3, M::T2),
                    }
                    self.asm.mov_w(M::T0, M::T0);
                    self.asm.movz(M::T1, (TAG_INT >> 48) as u16, 48);
                    self.asm.orr(into, M::T1, M::T0);
                }
                6 => {
                    let wide = self.asm.label();
                    self.asm.ldr_w_indexed(M::T0, M::T3, M::T2);
                    self.asm.tbnz(M::T0, 31, wide);
                    self.asm.movz(M::T1, (TAG_INT >> 48) as u16, 48);
                    self.asm.orr(into, M::T1, M::T0);
                    self.asm.b(done);
                    self.asm.bind(wide);
                    self.asm.ucvtf_w(M::FT0, M::T0);
                    self.box_double(M::FT0, into, false, M::T3);
                }
                7 => {
                    self.asm.ldr_s_indexed(M::FT1, M::T3, M::T2);
                    self.asm.fcvt_d_s(M::FT0, M::FT1);
                    self.box_double(M::FT0, into, true, M::T3);
                }
                _ => {
                    self.asm.ldr_d_indexed(M::FT0, M::T3, M::T2);
                    self.box_double(M::FT0, into, true, M::T3);
                }
            }
            self.asm.b(done);
            self.asm.bind(next);
        }
        self.asm.b(slow);
        // A string, inside its length, its units laid out, a rope's word is zero, and the unit
        // Latin-1, whose one-unit string is kept for good (`World::SINGLE_STRINGS`).
        self.asm.bind(string);
        self.cmp_tag(M::T1, contract::TAG_STRING);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.mov_w(M::T3, M::T5);
        self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T1, M::T1, M::T3);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Hs, slow);
        self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T4, M::T1, M::T3);
        self.asm.cmp_imm(M::T4, 0);
        self.asm.b_cond(Cond::Eq, slow);
        let (wide, unit) = (self.asm.label(), self.asm.label());
        self.asm.tbnz(M::T4, 63, wide);
        self.asm.ldrb_indexed(M::T1, M::T4, M::T2);
        self.asm.b(unit);
        self.asm.bind(wide);
        self.asm.lsl_imm(M::T4, M::T4, 1);
        self.asm.lsr_imm(M::T4, M::T4, 1);
        self.asm.ldrh_indexed(M::T1, M::T4, M::T2);
        self.asm.cmp_imm_w(M::T1, 0x100);
        self.asm.b_cond(Cond::Hs, slow);
        self.asm.bind(unit);
        self.asm.ldr(M::T3, M::JS_WORLD, World::SINGLE_STRINGS);
        self.asm.ldr_indexed(into, M::T3, M::T1);
        self.asm.b(done);
    }

    /// The receiver's layout as the shared table keys it, into `T1`.
    pub(super) fn table_layout(&mut self, slow: Label) {
        let (primitive, known) = (self.asm.label(), self.asm.label());
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, primitive);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.bind(known);
        self.colds.push((
            Cold::TableKind {
                primitive,
                known,
                slow,
            },
            self.at,
        ));
    }

    /// A primitive receiver's kind in `T1` in place of a layout.
    pub(super) fn table_kind(&mut self, known: Label, slow: Label) {
        let number = self.asm.label();
        self.asm.movz(M::T4, 0, 0);
        self.cmp_tag(M::T1, TAG_INT);
        self.asm.b_cond(Cond::Eq, number);
        self.asm.movz(M::T2, (TAG_BASE >> 48) as u16, 48);
        self.asm.cmp(M::T5, M::T2);
        self.asm.b_cond(Cond::Lo, number);
        for (tag, which) in [
            (contract::TAG_STRING, 1),
            (contract::TAG_SYMBOL, 3),
            (contract::TAG_BIGINT, 4),
        ] {
            let next = self.asm.label();
            self.cmp_tag(M::T1, tag);
            self.asm.b_cond(Cond::Ne, next);
            self.asm.load32(M::T1, contract::KNOWN_PRIMITIVE[which]);
            self.asm.b(known);
            self.asm.bind(next);
        }
        // `true` and `false`, and no other singleton.
        self.asm.load64(M::T2, FALSE);
        self.asm.sub(M::T2, M::T5, M::T2);
        self.asm.cmp_imm(M::T2, 1);
        self.asm.b_cond(Cond::Hi, slow);
        self.asm.load32(M::T1, contract::KNOWN_PRIMITIVE[2]);
        self.asm.b(known);
        self.asm.bind(number);
        self.asm.load32(M::T1, contract::KNOWN_PRIMITIVE[0]);
        self.asm.b(known);
    }

    /// To `out` unless the object's names are all in its layout, an ordinary object, an array or
    /// a table, as the engine's `names_in_layout` says.
    pub(super) fn names_in_layout(&mut self, data: Reg, out: Label) {
        const _: () = assert!(
            contract::DATA_ORDINARY == 0 && contract::DATA_ARRAY == 1,
            "compiled code relies on the contract's `DATA_ORDINARY`, `DATA_ARRAY`"
        );
        let inside = self.asm.label();
        self.asm.cmp_imm_w(data, contract::DATA_ARRAY);
        self.asm.b_cond(Cond::Ls, inside);
        self.asm.cmp_imm_w(data, contract::DATA_TABLE);
        self.asm.b_cond(Cond::Ne, out);
        self.asm.bind(inside);
    }

    /// What a shared-table entry answers, into `into`, or `slow`.
    pub(super) fn known_answer(
        &mut self,
        into: Reg,
        slow: Label,
        done: Label,
        node: NodeId,
        receiver: Option<NodeId>,
    ) {
        let (absent, own, read, spilled, getter) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        // A primitive's entry, no address in `T4`, is a prototype's slot or an absence, never an
        // own slot, anything else is the engine's.
        let object = self.asm.label();
        self.asm.cmp_imm(M::T4, 0);
        self.asm.b_cond(Cond::Ne, object);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_HOLDER as i32);
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, object);
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .tbz(M::T0, contract::KNOWN_ABSENT.trailing_zeros(), slow);
        self.asm.bind(object);
        // An absence first, an addition's entry may say one too, and then `next`, none for a slot,
        // `KNOWN_ACCESSOR` for a getter, anything else for what a read does not take.
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .tbnz(M::T0, contract::KNOWN_ABSENT.trailing_zeros(), absent);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_NEXT as i32);
        self.asm.load32(M::T0, contract::KNOWN_ACCESSOR);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Eq, getter);
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T1, M::T3, contract::KNOWN_SLOT as i32);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_HOLDER as i32);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Eq, own);
        // A holder's slot, only while nothing on any prototype has moved.
        self.asm
            .ldr_w(M::T0, M::T3, contract::KNOWN_GENERATION as i32);
        self.asm.ldr_w(M::T3, M::JS_WORLD, World::PROTOS);
        self.asm.cmp_w(M::T0, M::T3);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.mov_w(M::T0, M::T2);
        self.object_address(M::T0, M::T4);
        self.asm.b(read);
        self.asm.bind(own);
        // The slot, out of the object in `T4`, in its record below the capacity the record says, or
        // in the run past them.
        self.asm.bind(read);
        self.record_base(M::T4, M::T2);
        self.asm
            .ldrb(M::T0, M::T4, contract::OBJECT_CAPACITY as i32);
        self.asm.cmp_w(M::T1, M::T0);
        self.asm.b_cond(Cond::Hs, spilled);
        self.asm.add_shifted(M::T2, M::T2, M::T1, 3);
        self.asm.ldr(into, M::T2, contract::OBJECT_INLINE as i32);
        self.asm.b(done);
        self.asm.bind(spilled);
        self.asm.sub_w(M::T1, M::T1, M::T0);
        self.asm.ldr(M::T2, M::T2, contract::OBJECT_SPILLED as i32);
        self.asm.ldr(M::T0, M::T2, contract::RUN_LENGTH);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Ls, slow);
        self.asm.ldr_indexed(into, M::T2, M::T1);
        self.asm.b(done);
        // An absence, `undefined`, while the prototypes are as they were.
        self.asm.bind(absent);
        self.asm
            .ldr_w(M::T0, M::T3, contract::KNOWN_GENERATION as i32);
        self.asm.ldr_w(M::T2, M::JS_WORLD, World::PROTOS);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.load64(into, UNDEFINED);
        self.asm.b(done);
        // An inherited getter, called on the receiver.
        self.asm.bind(getter);
        let located = self.asm.label();
        self.asm.ldr_w(M::T1, M::T3, contract::KNOWN_SLOT as i32);
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_HOLDER as i32);
        self.asm.load32(M::T2, contract::NONE_ID);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Eq, located);
        self.asm
            .ldr_w(M::T2, M::T3, contract::KNOWN_GENERATION as i32);
        self.asm.ldr_w(M::T3, M::JS_WORLD, World::PROTOS);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T0, M::T4);
        self.asm.bind(located);
        let (inline, loaded) = (self.asm.label(), self.asm.label());
        self.record_base(M::T4, M::T2);
        self.asm
            .ldrb(M::T0, M::T4, contract::OBJECT_CAPACITY as i32);
        self.asm.cmp_w(M::T1, M::T0);
        self.asm.b_cond(Cond::Lo, inline);
        self.asm.sub_w(M::T1, M::T1, M::T0);
        self.asm.ldr(M::T2, M::T2, contract::OBJECT_SPILLED as i32);
        self.asm.ldr(M::T0, M::T2, contract::RUN_LENGTH);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Ls, slow);
        self.asm.ldr_indexed(M::CALLEE, M::T2, M::T1);
        self.asm.b(loaded);
        self.asm.bind(inline);
        self.asm.add_shifted(M::T2, M::T2, M::T1, 3);
        self.asm
            .ldr(M::CALLEE, M::T2, contract::OBJECT_INLINE as i32);
        self.asm.bind(loaded);
        self.asm.asr_imm(M::T1, M::CALLEE, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        // `Reflect.get(target, key, receiver)` calls the getter on its receiver. Every other answer
        // is the same for any receiver.
        let this = match receiver {
            Some(receiver) => self.read(receiver, M::T0),
            None => M::T5,
        };
        self.asm.str(this, M::SP, 0);
        self.asm.load32(M::ARGC, 0);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        // A throw from the getter lands where one from the read would, its `try`, or out.
        let held = self.current.replace(node);
        self.call_in_callee();
        self.unless_threw();
        self.current = held;
        self.asm.mov(into, M::RET);
        self.asm.b(done);
    }

    /// The megamorphic write ([`Op::StoreMegamorphic`]), else the engine's write.
    pub(super) fn store_megamorphic(
        &mut self,
        id: NodeId,
        table: u64,
        key: u64,
        probe: u32,
        code: u32,
        cache: u32,
    ) -> Result<(), String> {
        let object = self.read(self.input(id, 0)?, M::T5);
        if object != M::T5 {
            self.asm.mov(M::T5, object);
        }
        let (slow, done, again) = (self.asm.label(), self.asm.label(), self.asm.label());
        self.asm.bind(again);
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.load32(M::T2, probe);
        self.asm.add_w(M::T2, M::T2, M::T1);
        self.asm
            .and_imm_w(M::T2, M::T2, (contract::KNOWN_SIZE - 1) as u32)
            .ok_or("the table's mask")?;
        self.asm.load64(M::T3, table);
        self.asm
            .add_shifted(M::T3, M::T3, M::T2, contract::KNOWN_SHIFT);
        self.asm.ldr(M::T2, M::T3, contract::KNOWN_KEY as i32);
        self.asm.load64(M::T0, key);
        self.asm.cmp(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_SHAPE as i32);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Ne, slow);
        let value = self.input(id, 1)?;
        self.known_store(value, slow, done, again);
        // The engine's write, which learns.
        self.asm.bind(slow);
        // The slow path starts before the setter call, so its call count resets here.
        self.node_calls = self.calls;
        let value = self.read(self.input(id, 1)?, M::T0);
        self.asm.mov(M::ARG[4], value);
        self.asm.mov(M::ARG[3], M::T5);
        self.asm.load64(M::ARG[1], u64::from(code));
        self.asm.load64(M::ARG[2], u64::from(cache));
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.set_named);
        self.unless_threw();
        self.asm.bind(done);
        Ok(())
    }

    /// `array.length = n` shortening a plain array ([`Op::StoreArrayLength`]).
    pub(super) fn store_array_length(
        &mut self,
        id: NodeId,
        array: u32,
        code: u32,
        cache: u32,
    ) -> Result<(), String> {
        let object = self.read(self.input(id, 0)?, M::T5);
        if object != M::T5 {
            self.asm.mov(M::T5, object);
        }
        let (slow, done, cut) = (self.asm.label(), self.asm.label(), self.asm.label());
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.load32(M::T2, array);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, slow);
        // An int32 from zero to the length, its low word, which a tagged int32 is.
        let value = self.read(self.input(id, 1)?, M::T0);
        if value != M::T0 {
            self.asm.mov(M::T0, value);
        }
        self.asm.asr_imm(M::T1, M::T0, 48);
        self.cmp_tag(M::T1, TAG_INT);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.tbnz(M::T0, 31, slow);
        self.asm
            .ldr_w(M::T2, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Hi, slow);
        // A run or none, a dictionary's elements, or a mapped `arguments`', are the engine's.
        self.asm
            .ldrb(M::T1, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
        self.asm.cmp_imm_w(M::T1, contract::ELEMENTS_DICTIONARY);
        self.asm.b_cond(Cond::Hs, slow);
        // The run cut where it is longer, never the empty header every array without elements
        // shares, whose length is none.
        self.asm.ldr(M::T3, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T1, M::T0);
        self.asm.b_cond(Cond::Ls, cut);
        self.asm.str_w(M::T0, M::T3, contract::ELEMENTS_LENGTH);
        self.asm.bind(cut);
        self.asm
            .str_w(M::T0, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.b(done);
        // The engine's write, which throws for a length that is no length and runs a setter where
        // the receiver is no array.
        self.asm.bind(slow);
        let value = self.read(self.input(id, 1)?, M::T0);
        self.asm.mov(M::ARG[4], value);
        self.asm.mov(M::ARG[3], M::T5);
        self.asm.load64(M::ARG[1], u64::from(code));
        self.asm.load64(M::ARG[2], u64::from(cache));
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.set_named);
        self.unless_threw();
        self.asm.bind(done);
        Ok(())
    }

    /// What a shared-table entry lets a write do, a writable slot or an addition.
    ///
    /// An addition past the run grows it out of line and goes back to `again`.
    pub(super) fn known_store(&mut self, value: NodeId, slow: Label, done: Label, again: Label) {
        // An ordinary object, an array, a function or a table, the kinds whose additions the engine
        // remembers (its `layout_holds`), and an entry is of one layout.
        const _: () = assert!(
            contract::DATA_ORDINARY == 0
                && contract::DATA_ARRAY == 1
                && contract::DATA_FUNCTION == 2,
            "compiled code relies on the contract's `DATA_ORDINARY`, `DATA_ARRAY`, `DATA_FUNCTION`"
        );
        let (addition, store, spilled, short, setter) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.store_fits(value, slow);
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_NEXT as i32);
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Ne, addition);
        // A slot, the receiver's own writable one, or the engine's.
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .tbz(M::T0, contract::KNOWN_OWN_WRITABLE.trailing_zeros(), slow);
        self.asm.ldr_w(M::T1, M::T3, contract::KNOWN_SLOT as i32);
        self.asm.b(store);
        // An addition, not an absence, not an accessor, and everything a layout change needs.
        self.asm.bind(addition);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Eq, slow);
        self.asm.load32(M::T0, contract::KNOWN_ACCESSOR);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Eq, setter);
        self.asm
            .ldr_w(M::T0, M::T3, contract::KNOWN_GENERATION as i32);
        self.asm.ldr_w(M::T1, M::JS_WORLD, World::PROTOS);
        self.asm.cmp_w(M::T0, M::T1);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.ldrb(M::T0, M::T4, contract::OBJECT_FORM as i32);
        self.asm.tbz(M::T0, contract::OBJECT_EXTENSIBLE_BIT, slow);
        self.asm.ldrb(M::T0, M::T4, contract::OBJECT_FLAGS as i32);
        self.asm.tbnz(M::T0, contract::OBJECT_PROTOTYPE_BIT, slow);
        self.asm.ldr_w(M::T0, M::T4, contract::OBJECT_DATA as i32);
        let remembered = self.asm.label();
        self.asm.cmp_imm_w(M::T0, contract::DATA_FUNCTION);
        self.asm.b_cond(Cond::Ls, remembered);
        self.asm.cmp_imm_w(M::T0, contract::DATA_TABLE);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.bind(remembered);
        self.asm.ldr_w(M::T1, M::T3, contract::KNOWN_SLOT as i32);
        // `T2` holds the layout to move to where this is an addition and none where it is not.
        // An addition keeps the capacity, so the record's is the new layout's too.
        self.asm.bind(store);
        self.record_base(M::T4, M::T3);
        self.asm
            .ldrb(M::T0, M::T4, contract::OBJECT_CAPACITY as i32);
        self.asm.cmp_w(M::T1, M::T0);
        self.asm.b_cond(Cond::Hs, spilled);
        let held = self.read(value, M::T0);
        self.asm.add_shifted(M::T3, M::T3, M::T1, 3);
        self.asm.str(held, M::T3, contract::OBJECT_INLINE as i32);
        let moved = self.asm.label();
        self.asm.b(moved);
        self.asm.bind(spilled);
        self.asm.sub_w(M::T1, M::T1, M::T0);
        self.asm.ldr(M::T3, M::T3, contract::OBJECT_SPILLED as i32);
        self.asm.ldr(M::T0, M::T3, contract::RUN_LENGTH);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Ls, short);
        let held = self.read(value, M::T0);
        self.asm.str_indexed(held, M::T3, M::T1);
        self.asm.bind(moved);
        // The new layout, for an addition, `T2` is none for a slot written in place.
        let written = self.asm.label();
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Eq, written);
        self.asm.str_w(M::T2, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.bind(written);
        // Always, an addition names a new layout, whatever the value is.
        self.note_written(Cage::Objects);
        self.asm.b(done);
        // No room for the slot, an own one always has it, an addition's is made, as many slots as
        // the record's and the run's index past them say, and one more.
        self.asm.bind(short);
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.cmp_w(M::T2, M::T0);
        self.asm.b_cond(Cond::Eq, slow);
        self.asm
            .ldrb(M::T0, M::T4, contract::OBJECT_CAPACITY as i32);
        self.asm.add_w(M::T0, M::T0, M::T1);
        self.asm.add_imm_w(M::T0, M::T0, 1);
        let grow = self.asm.label();
        self.asm.b(grow);
        self.outlines
            .push((grow, again, Outline::GrowTo(M::T0), self.current, self.at));
        // A setter up the chain, called on the object with the value.
        self.asm.bind(setter);
        let located = self.asm.label();
        self.asm.ldr_w(M::T1, M::T3, contract::KNOWN_SLOT as i32);
        self.asm.add_imm_w(M::T1, M::T1, 1);
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_HOLDER as i32);
        self.asm.load32(M::T2, contract::NONE_ID);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Eq, located);
        self.asm
            .ldr_w(M::T2, M::T3, contract::KNOWN_GENERATION as i32);
        self.asm.ldr_w(M::T3, M::JS_WORLD, World::PROTOS);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T0, M::T4);
        self.asm.bind(located);
        let (inline, loaded) = (self.asm.label(), self.asm.label());
        self.record_base(M::T4, M::T2);
        self.asm
            .ldrb(M::T0, M::T4, contract::OBJECT_CAPACITY as i32);
        self.asm.cmp_w(M::T1, M::T0);
        self.asm.b_cond(Cond::Lo, inline);
        self.asm.sub_w(M::T1, M::T1, M::T0);
        self.asm.ldr(M::T2, M::T2, contract::OBJECT_SPILLED as i32);
        self.asm.ldr(M::T0, M::T2, contract::RUN_LENGTH);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Ls, slow);
        self.asm.ldr_indexed(M::CALLEE, M::T2, M::T1);
        self.asm.b(loaded);
        self.asm.bind(inline);
        self.asm.add_shifted(M::T2, M::T2, M::T1, 3);
        self.asm
            .ldr(M::CALLEE, M::T2, contract::OBJECT_INLINE as i32);
        self.asm.bind(loaded);
        self.asm.asr_imm(M::T1, M::CALLEE, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.str(M::T5, M::SP, 0);
        let held = self.read(value, M::T0);
        self.asm.str(held, M::SP, 8);
        self.asm.load32(M::ARGC, 1);
        self.asm.load64(M::NEW_TARGET, UNDEFINED);
        // A throw from the setter lands where one from the write would, its `try`, or out.
        self.call_in_callee();
        self.unless_threw();
        self.asm.b(done);
    }

    /// Whether the entry in `T3` lets its slot hold `value`.
    pub(super) fn store_fits(&mut self, value: NodeId, slow: Label) {
        let fits = self.asm.label();
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm
            .tst_imm_w(
                M::T0,
                contract::KNOWN_STORE_MASK | contract::KNOWN_STORE_NULLISH,
            )
            .expect("the store's bits are one run");
        self.asm.b_cond(Cond::Eq, fits);
        let held = self.read(value, M::T2);
        if held != M::T2 {
            self.asm.mov(M::T2, held);
        }
        let stub = *self.fits_stub.get_or_insert_with(|| self.asm.label());
        self.asm.bl(stub);
        self.asm.b_cond(Cond::Ne, slow);
        self.asm.bind(fits);
    }

    /// The body's one subroutine for a shared-table store's value check.
    pub(super) fn emit_fits_stub(&mut self, stub: Label) {
        let shift = contract::KNOWN_STORE_SHIFT;
        let nullish_bit = contract::KNOWN_STORE_NULLISH.trailing_zeros();
        let (yes, no) = (self.asm.label(), self.asm.label());
        let (
            typed,
            int_or_object,
            object,
            object_strict,
            typed_object,
            typed_strict,
            typed_addition,
        ) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.bind(stub);
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm.tbnz(M::T0, shift + 2, typed);
        self.asm.tbnz(M::T0, shift, int_or_object);
        // A number, a double's top sixteen bits are any but the tags', an int32's are its tag.
        self.asm.asr_imm(M::T0, M::T2, 48);
        self.cmp_tag(M::T0, TAG_INT);
        self.asm.b_cond(Cond::Eq, yes);
        self.asm.tbz(M::T0, 63, yes);
        self.asm
            .cmn_imm(M::T0, 0x1_0000 - (TAG_BASE >> 48) as u32 + 1);
        self.asm.b_cond(Cond::Le, yes);
        self.asm.b(no);
        // An int32, or an object, `null` and `undefined` too where the field holds them.
        self.asm.bind(int_or_object);
        self.asm.tbnz(M::T0, shift + 1, object);
        self.asm.asr_imm(M::T0, M::T2, 48);
        self.cmp_tag(M::T0, TAG_INT);
        self.asm.ret();
        self.asm.bind(object);
        self.asm.tbz(M::T0, nullish_bit, object_strict);
        self.nullish_to(yes);
        self.asm.bind(object_strict);
        self.asm.asr_imm(M::T0, M::T2, 48);
        self.cmp_tag(M::T0, TAG_OBJECT);
        self.asm.ret();
        // `NEVER`, but for `null` and `undefined` where the field has held nothing else.
        self.asm.bind(typed);
        self.asm.tbz(M::T0, shift, typed_object);
        self.asm.tbz(M::T0, nullish_bit, no);
        self.nullish_to(yes);
        self.asm.b(no);
        // An object of the field's type.
        self.asm.bind(typed_object);
        self.asm.tbz(M::T0, nullish_bit, typed_strict);
        self.nullish_to(yes);
        self.asm.ldr_w(M::T0, M::T3, contract::KNOWN_FLAGS as i32);
        self.asm.bind(typed_strict);
        self.asm.tbnz(M::T0, shift + 1, typed_addition);
        self.layout_is(contract::KNOWN_GENERATION, no);
        self.asm.ret();
        self.asm.bind(typed_addition);
        self.layout_is(contract::KNOWN_HOLDER, no);
        self.asm.ret();
        self.asm.bind(yes);
        self.asm.cmp_w(M::T0, M::T0);
        self.asm.ret();
        self.asm.bind(no);
        self.asm.movz(M::T0, 1, 0);
        self.asm.cmp_imm_w(M::T0, 0);
        self.asm.ret();
    }

    /// In the fits stub, to `yes` where the value is nullish.
    pub(super) fn nullish_to(&mut self, yes: Label) {
        self.asm.load64(M::T0, UNDEFINED);
        self.asm.sub(M::T0, M::T2, M::T0);
        self.asm.cmp_imm(M::T0, 1);
        self.asm.b_cond(Cond::Ls, yes);
    }

    /// In the fits stub, `Eq` where the value's layout is the entry's word at `at`.
    pub(super) fn layout_is(&mut self, at: usize, no: Label) {
        self.asm.asr_imm(M::T0, M::T2, 48);
        self.cmp_tag(M::T0, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, no);
        self.object_address(M::T2, M::T0);
        self.asm.ldr_w(M::T0, M::T0, contract::OBJECT_SHAPE as i32);
        self.asm.ldr_w(M::T2, M::T3, at as i32);
        self.asm.cmp_w(M::T0, M::T2);
    }

    /// [`Op::FitField`], the value's fit asked in the code, the widening out of line.
    pub(super) fn fit_field(
        &mut self,
        id: NodeId,
        owner: u32,
        rep: u8,
        layout: u32,
        body: u32,
        when: u32,
    ) -> Result<(), String> {
        // The byte values of `crate::heap::shape::Rep`, which this crate does not see.
        const NONE: u8 = 0;
        const SMI: u8 = 1;
        const NUMBER: u8 = 2;
        const NULLISH: u8 = 3;
        const OBJECT: u8 = 4;
        const OBJECT_OR_NULLISH: u8 = 5;
        let value = self.input(id, 0)?;
        let held = self.read(value, M::T0);
        let (widen, back) = (self.asm.label(), self.asm.label());
        // An object of another case's layout stores into another field.
        if when != contract::NONE_ID {
            let object = self.read(self.input(id, 1)?, M::T1);
            self.object_address(object, M::T2);
            self.asm.ldr_w(M::T2, M::T2, contract::OBJECT_SHAPE as i32);
            self.cmp_w_constant(M::T2, when as i32);
            self.asm.b_cond(Cond::Ne, back);
        }
        match rep {
            SMI => {
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_INT);
                self.asm.b_cond(Cond::Ne, widen);
            }
            NUMBER => {
                self.asm.asr_imm(M::T1, held, 48);
                self.cmp_tag(M::T1, TAG_INT);
                self.asm.b_cond(Cond::Eq, back);
                self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
                self.asm.cmp(held, M::T1);
                self.asm.b_cond(Cond::Hs, widen);
            }
            NULLISH | OBJECT | OBJECT_OR_NULLISH => {
                if rep != OBJECT {
                    self.asm.load64(M::T1, UNDEFINED);
                    self.asm.sub(M::T1, held, M::T1);
                    self.asm.cmp_imm(M::T1, 1);
                    self.asm.b_cond(Cond::Ls, back);
                }
                if rep == NULLISH {
                    self.asm.b(widen);
                } else {
                    self.asm
                        .cmp_upper_word(M::T1, held, (TAG_OBJECT >> 32) as u32);
                    self.asm.b_cond(Cond::Ne, widen);
                    if layout != contract::NONE_ID {
                        self.object_address(held, M::T2);
                        self.asm.ldr_w(M::T2, M::T2, contract::OBJECT_SHAPE as i32);
                        self.cmp_w_constant(M::T2, layout as i32);
                        self.asm.b_cond(Cond::Ne, widen);
                    }
                }
            }
            NONE => self.asm.b(widen),
            other => return Err(format!("a field of representation {other} is never fitted")),
        }
        self.asm.bind(back);
        self.outlines.push((
            widen,
            back,
            Outline::FitField(owner, body, held),
            self.current,
            self.at,
        ));
        Ok(())
    }

    /// The megamorphic keyed write ([`Op::StoreKeyed`]), else the engine's element write.
    pub(super) fn store_keyed(
        &mut self,
        id: NodeId,
        table: u64,
        code: u32,
        at: u32,
        holes: u32,
    ) -> Result<(), String> {
        let object = self.read(self.input(id, 0)?, M::T5);
        if object != M::T5 {
            self.asm.mov(M::T5, object);
        }
        let (slow, done, named, again) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.bind(again);
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, slow);
        self.object_address(M::T5, M::T4);
        let (key, value) = (self.input(id, 1)?, self.input(id, 2)?);
        self.element_store_by_index(key, value, named, slow, done, holes)?;
        self.asm.bind(named);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.keyed_entry(
            self.input(id, 1)?,
            table,
            contract::KNOWN_STORE_SALT,
            slow,
            again,
        )?;
        let value = self.input(id, 2)?;
        self.known_store(value, slow, done, again);
        self.asm.bind(slow);
        // All fast calls above leave through done. The slow write has not called yet.
        self.node_calls = self.calls;
        // Through scratch registers, the object in `T5` moved first.
        let key = self.read(self.input(id, 1)?, M::T1);
        if key != M::T1 {
            self.asm.mov(M::T1, key);
        }
        let value = self.read(self.input(id, 2)?, M::T2);
        if value != M::T2 {
            self.asm.mov(M::T2, value);
        }
        self.asm.mov(M::ARG[3], M::T5);
        self.asm.mov(M::ARG[4], M::T1);
        self.asm.mov(M::ARG[5], M::T2);
        self.asm.load64(M::ARG[1], u64::from(code));
        self.asm.load64(M::ARG[2], u64::from(at));
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.set_element);
        self.unless_threw();
        self.asm.bind(done);
        Ok(())
    }

    /// `object[index] = value` by the object's own kind.
    ///
    /// The write [`Lowering::element_by_index`] reads. A hole goes to `slow` but in a plain array
    /// of the layout `holes`, and so does any other object.
    pub(super) fn element_store_by_index(
        &mut self,
        key: NodeId,
        value: NodeId,
        not_index: Label,
        slow: Label,
        done: Label,
        holes: u32,
    ) -> Result<(), String> {
        let key = self.read(key, M::T0);
        self.asm.asr_imm(M::T1, key, 48);
        self.cmp_tag(M::T1, TAG_INT);
        self.asm.b_cond(Cond::Ne, not_index);
        self.asm.mov_w(M::T2, key);
        let (dense, typed) = (self.asm.label(), self.asm.label());
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T1, contract::DATA_ARRAY);
        self.asm.b_cond(Cond::Eq, dense);
        self.asm.cmp_imm_w(M::T1, contract::DATA_ORDINARY);
        self.asm.b_cond(Cond::Eq, dense);
        self.asm.cmp_imm_w(M::T1, contract::DATA_INTERNAL);
        self.asm.b_cond(Cond::Eq, typed);
        self.asm.b(slow);
        // A dense run, in bounds and not a hole. The run is loaded again for the store, its
        // register having been the tag test's scratch.
        self.asm.bind(dense);
        let doubles = self.asm.label();
        self.asm.ldr(M::T3, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_CAPACITY);
        self.asm.tbnz(M::T1, 31, slow);
        // A literal's shared run is the engine's to make the array's own first.
        self.asm
            .tbnz(M::T1, contract::ELEMENTS_SHARED.trailing_zeros(), slow);
        if self.graph.raw_doubles {
            self.asm
                .tbnz(M::T1, contract::ELEMENTS_DOUBLE.trailing_zeros(), doubles);
        }
        self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Hs, slow);
        self.asm.ldr_indexed(M::T0, M::T3, M::T2);
        self.asm.load64(M::T1, EMPTY_BITS);
        self.asm.cmp(M::T0, M::T1);
        if holes == u32::MAX {
            self.asm.b_cond(Cond::Eq, slow);
        } else {
            // A hole of an extensible plain array is filled as the engine fills it, while no
            // prototype has an element.
            let present = self.asm.label();
            self.asm.b_cond(Cond::Ne, present);
            self.asm.ldr_w(M::T0, M::T4, contract::OBJECT_SHAPE as i32);
            self.cmp_w_constant(M::T0, holes as i32);
            self.asm.b_cond(Cond::Ne, slow);
            self.asm.ldrb(M::T0, M::T4, contract::OBJECT_FORM as i32);
            self.asm.tbz(M::T0, contract::OBJECT_EXTENSIBLE_BIT, slow);
            self.no_elements_or(slow);
            self.asm.bind(present);
        }
        let held = self.read(value, M::T0);
        self.admit_kind_or(value, held, M::T4, M::T1, M::T3, Some(slow))?;
        self.asm.ldr(M::T3, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.str_indexed(held, M::T3, M::T2);
        self.barrier(Cage::Objects, value);
        self.asm.b(done);
        // A double run of doubles' own bits, a present element overwritten with the value's double.
        // A value that is no number is the engine's, which makes the run one of values.
        if self.graph.raw_doubles {
            self.asm.bind(doubles);
            self.asm.ldr_w(M::T1, M::T3, contract::ELEMENTS_LENGTH);
            self.asm.cmp_w(M::T2, M::T1);
            self.asm.b_cond(Cond::Hs, slow);
            self.asm.ldr_indexed(M::T0, M::T3, M::T2);
            self.asm.load64(M::T1, contract::HOLE_NAN);
            self.asm.cmp(M::T0, M::T1);
            self.asm.b_cond(Cond::Eq, slow);
            let other = (!self.graph.node(value).ty.is_number()).then_some(slow);
            self.double_of(value, M::FT0, other, (M::T0, M::T1))?;
            self.asm.str_d_indexed(M::FT0, M::T3, M::T2);
            self.asm.b(done);
        }
        // A typed array, the value an integer or a double, then the window, its kind and the fixed
        // byte as one halfword, so that a fixed buffer matches no kind, and the index in it.
        self.asm.bind(typed);
        let held = self.read(value, M::T0);
        let double = self.asm.label();
        self.asm.asr_imm(M::T1, held, 48);
        self.cmp_tag(M::T1, TAG_INT);
        self.asm.b_cond(Cond::Ne, double);
        self.typed_window(slow);
        for kind in 0u8..=8 {
            let next = self.asm.label();
            self.asm.cmp_imm_w(M::T1, u32::from(kind));
            self.asm.b_cond(Cond::Ne, next);
            match kind {
                0 | 1 => self.asm.strb_indexed(held, M::T3, M::T2),
                // Clamped, an integer inside a byte as it is, below it zero, above it 255.
                2 => {
                    let store = self.asm.label();
                    self.asm.mov_w(M::T4, held);
                    self.asm.cmp_imm_w(M::T4, 255);
                    self.asm.b_cond(Cond::Ls, store);
                    self.asm.movz(M::T4, 255, 0);
                    self.asm.tbz(held, 31, store);
                    self.asm.movz(M::T4, 0, 0);
                    self.asm.bind(store);
                    self.asm.strb_indexed(M::T4, M::T3, M::T2);
                }
                3 | 4 => self.asm.strh_indexed(held, M::T3, M::T2),
                5 | 6 => self.asm.str_w_indexed(held, M::T3, M::T2),
                7 => {
                    self.asm.scvtf_w(M::FT0, held);
                    self.asm.fcvt_s_d(M::FT1, M::FT0);
                    self.asm.str_s_indexed(M::FT1, M::T3, M::T2);
                }
                _ => {
                    self.asm.scvtf_w(M::FT0, held);
                    self.asm.str_d_indexed(M::FT0, M::T3, M::T2);
                }
            }
            self.asm.b(done);
            self.asm.bind(next);
        }
        self.asm.b(slow);
        self.asm.bind(double);
        self.asm.movz(M::T1, (TAG_BASE >> 48) as u16, 48);
        self.asm.cmp(held, M::T1);
        self.asm.b_cond(Cond::Hs, slow);
        self.asm.fmov_to_d(M::FT0, held);
        self.typed_window(slow);
        for kind in [0u8, 1, 3, 4, 5, 6, 7, 8] {
            let next = self.asm.label();
            self.asm.cmp_imm_w(M::T1, u32::from(kind));
            self.asm.b_cond(Cond::Ne, next);
            match kind {
                7 => {
                    self.asm.fcvt_s_d(M::FT1, M::FT0);
                    self.asm.str_s_indexed(M::FT1, M::T3, M::T2);
                }
                8 => self.asm.str_d_indexed(M::FT0, M::T3, M::T2),
                _ => {
                    if self.asm.fjcvtzs(M::T4, M::FT0).is_none() {
                        self.asm.b(slow);
                        self.asm.bind(next);
                        continue;
                    }
                    match kind {
                        0 | 1 => self.asm.strb_indexed(M::T4, M::T3, M::T2),
                        3 | 4 => self.asm.strh_indexed(M::T4, M::T3, M::T2),
                        _ => self.asm.str_w_indexed(M::T4, M::T3, M::T2),
                    }
                }
            }
            self.asm.b(done);
            self.asm.bind(next);
        }
        self.asm.b(slow);
        Ok(())
    }

    /// The window of the typed array at `T4`, for a write. `T4` is used up.
    pub(super) fn typed_window(&mut self, slow: Label) {
        self.window_address(M::T4, M::T3);
        self.asm.ldrh(M::T1, M::T3, contract::WINDOW_KIND as i32);
        self.asm.ldr_w(M::T4, M::T3, contract::WINDOW_LENGTH as i32);
        self.asm.cmp_w(M::T2, M::T4);
        self.asm.b_cond(Cond::Hs, slow);
        self.asm.ldr(M::T3, M::T3, contract::WINDOW_BASE as i32);
    }

    /// The shared-table entry for a name key into `T3`, else `slow`.
    pub(super) fn keyed_entry(
        &mut self,
        key: NodeId,
        table: u64,
        salt: u32,
        slow: Label,
        again: Label,
    ) -> Result<(), String> {
        let key = self.read(key, M::T0);
        let (name, word, probe, retry) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let (symbol, kind) = (self.asm.label(), self.asm.label());
        // A string key is a name's word and a symbol key a symbol's, each its id under its kind.
        self.asm.asr_imm(M::T2, key, 48);
        self.cmp_tag(M::T2, contract::TAG_STRING);
        self.asm.b_cond(Cond::Eq, name);
        self.cmp_tag(M::T2, contract::TAG_SYMBOL);
        self.asm.b_cond(Cond::Eq, symbol);
        // `undefined`, `null`, `true` or `false` is the name it reads as (`Engine::literal_key`).
        for (bits, literal) in [UNDEFINED, contract::NULL, TRUE, FALSE]
            .into_iter()
            .zip(self.graph.literal_names.into_iter().flatten())
        {
            let next = self.asm.label();
            self.asm.load64(M::T3, bits);
            self.asm.cmp(key, M::T3);
            self.asm.b_cond(Cond::Ne, next);
            self.asm.load32(M::T2, literal);
            self.asm.b(kind);
            self.asm.bind(next);
        }
        self.asm.b(slow);
        self.asm.bind(symbol);
        self.asm.mov_w(M::T2, key);
        self.asm.load64(M::T3, contract::KNOWN_SYMBOL_KIND);
        self.asm.b(word);
        self.asm.bind(name);
        self.asm.mov_w(M::T2, key);
        self.asm.bind(kind);
        self.asm.load64(M::T3, contract::KNOWN_NAME_KIND);
        self.asm.bind(word);
        self.asm.orr(M::T2, M::T2, M::T3);
        self.asm.bind(probe);
        self.asm.load64(M::T3, contract::KNOWN_NAME_MIX);
        self.asm.mul(M::T3, M::T2, M::T3);
        self.asm.lsr_imm(M::T3, M::T3, 33);
        self.asm.add_w(M::T3, M::T3, M::T1);
        // A store's entry is apart from a read's ([`contract::KNOWN_STORE_SALT`]).
        if salt != 0 {
            self.asm.load32(M::T0, salt);
            self.asm.add_w(M::T3, M::T3, M::T0);
        }
        self.asm
            .and_imm_w(M::T3, M::T3, (contract::KNOWN_SIZE - 1) as u32)
            .ok_or("the table's mask")?;
        self.asm.load64(M::T0, table);
        self.asm
            .add_shifted(M::T3, M::T0, M::T3, contract::KNOWN_SHIFT);
        self.asm.ldr(M::T0, M::T3, contract::KNOWN_KEY as i32);
        self.asm.cmp(M::T0, M::T2);
        // A key the entry does not hold may stand for the one it does.
        self.asm.b_cond(Cond::Ne, retry);
        let twin = self.asm.label();
        self.outlines
            .push((twin, again, Outline::Twin(slow), self.current, self.at));
        self.colds.push((
            Cold::Forward {
                retry,
                probe,
                slow,
                twin,
            },
            self.at,
        ));
        self.asm.ldr_w(M::T2, M::T3, contract::KNOWN_SHAPE as i32);
        self.asm.cmp_w(M::T2, M::T1);
        self.asm.b_cond(Cond::Ne, slow);
        Ok(())
    }

    /// A call into the engine in the convention of [`jit_abi`].
    ///
    /// [`jit_abi`]: crate::jit_abi
    pub(super) fn runtime_call(&mut self, id: NodeId, call: RuntimeCall) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        if let RuntimeCall::Concat { strings, .. } = call {
            self.concat_parts(id, &inputs, strings);
            return Ok(());
        }
        // `instanceof` asks the engine's table first, and calls only where it has no answer.
        let answered = match call {
            RuntimeCall::InstanceOfSite { known, .. } => {
                let cases = known
                    .checked_sub(1)
                    .and_then(|at| self.graph.instance_cases.get(usize::from(at)).copied());
                Some(self.instance_of_from_table(inputs[0], inputs[1], cases)?)
            }
            RuntimeCall::ObjectOf => Some(self.object_in_place(inputs[0])),
            RuntimeCall::ResumeCheck => Some(self.resume_check_in_place()),
            RuntimeCall::StringSearch {
                which: which @ (0 | 1),
            } => Some(self.string_is_at(which == 1, inputs[0], inputs[1])),
            RuntimeCall::StringSearch {
                which: which @ (2 | 3),
            } => Some(self.string_unit_search(which == 2, inputs[0], inputs[1])),
            RuntimeCall::StringSearch { which: 4 } => {
                Some(self.locale_compare_in_place(inputs[0], inputs[1]))
            }
            RuntimeCall::RegExpExec {
                test,
                untouched: true,
                last_index,
                result,
            } if last_index != 0 && Self::REGEXP_CODE => {
                let kind = if test { Searched::Test } else { Searched::Exec };
                Some(self.regexp_in_place(kind, last_index, None, result, inputs[0], inputs[1]))
            }
            RuntimeCall::StringReplace { shape, last_index }
                if last_index != 0 && Self::REGEXP_CODE =>
            {
                Some(self.regexp_in_place(
                    Searched::Replace(inputs[2]),
                    last_index,
                    Some(shape),
                    None,
                    inputs[1],
                    inputs[0],
                ))
            }
            RuntimeCall::StringMatch {
                shape,
                last_index,
                result,
            } if last_index != 0 && Self::REGEXP_CODE => Some(self.regexp_in_place(
                Searched::Match,
                last_index,
                Some(shape),
                result,
                inputs[1],
                inputs[0],
            )),
            RuntimeCall::StringSlice { substring } => {
                Some(self.slice_in_place(substring, inputs[0], inputs[1], inputs[2]))
            }
            RuntimeCall::ChangeCase { upper } => Some(self.case_in_place(upper, inputs[0])),
            RuntimeCall::JoinStrings { in_place } => Some(self.join_in_place(
                inputs[0],
                inputs[1],
                self.builds_on_loop(id),
                in_place.then(|| inputs[2]),
            )),
            RuntimeCall::TableGet => Some(self.table_in_place(Asked::Get, inputs[0], inputs[1])),
            RuntimeCall::TableSet { map: true } => {
                Some(self.table_in_place(Asked::Put(inputs[2]), inputs[0], inputs[1]))
            }
            RuntimeCall::NumberToString => Some(self.number_string_in_place(inputs[0])),
            RuntimeCall::UnitString => Some(self.unit_string_in_place(inputs[0])),
            RuntimeCall::ArrayIndexOf => Some(self.index_of_in_place(inputs[0], inputs[1], false)),
            RuntimeCall::ArrayIncludes => Some(self.index_of_in_place(inputs[0], inputs[1], true)),
            RuntimeCall::ArrayAt => Some(self.at_in_place(inputs[0], inputs[1])),
            RuntimeCall::ToNumber { .. } | RuntimeCall::StringToNumber => {
                Some(self.number_in_place(inputs[0], true))
            }
            RuntimeCall::ParseInt { .. } => Some(self.number_in_place(inputs[0], false)),
            RuntimeCall::PerformThen => {
                Some(self.perform_then_in_place(inputs[0], inputs[1], inputs[2], inputs[3]))
            }
            RuntimeCall::DateField { which, local: true } if (1..=8).contains(&which) => {
                Some(self.date_field_in_place(which, inputs[0]))
            }
            RuntimeCall::TableHas { set } => Some(self.table_in_place(
                if set { Asked::SetHas } else { Asked::Has },
                inputs[0],
                inputs[1],
            )),
            RuntimeCall::ApplyArguments { from, .. } => Some(self.apply_in_place(
                inputs[0],
                inputs[1],
                inputs[2],
                inputs[3],
                from,
                &inputs[4..],
            )),
            RuntimeCall::ApplyArray { shape, .. } | RuntimeCall::CallSpreadArray { shape } => {
                Some(self.apply_array_in_place(shape, inputs[0], inputs[1], inputs[2]))
            }
            RuntimeCall::AppendSpread { shape } if shape != 0 => {
                Some(self.append_spread_in_place(shape, inputs[0], inputs[1]))
            }
            _ => None,
        };
        if answered.is_some() {
            // These reads belong to the uncalled alternative, so only this path's baseline resets.
            self.node_calls = self.calls;
        }
        let (address, words): (usize, Vec<u64>) = match call {
            RuntimeCall::InstanceOfSite { op, site, .. } => (
                self.runtime.compare,
                vec![op.into(), site.code.into(), site.at.into()],
            ),
            RuntimeCall::ResumeCheck => (self.runtime.resume_check, Vec::new()),
            RuntimeCall::DelegateCall => (self.runtime.delegate_call, Vec::new()),
            RuntimeCall::DelegateResult { asynchronous } => {
                (self.runtime.delegate_result, vec![u64::from(asynchronous)])
            }
            RuntimeCall::DelegateResume => (self.runtime.delegate_resume, Vec::new()),
            RuntimeCall::ThrowType { code, index } => {
                (self.runtime.throw_type, vec![code.into(), index.into()])
            }
            RuntimeCall::RestArgs { from } => (self.runtime.rest_args, vec![from.into()]),
            RuntimeCall::CallSpread | RuntimeCall::CallSpreadArray { .. } => {
                (self.runtime.call_spread, Vec::new())
            }
            RuntimeCall::NewSpread => (self.runtime.new_spread, Vec::new()),
            RuntimeCall::SuperConstructSpread => (self.runtime.super_construct_spread, Vec::new()),
            RuntimeCall::ApplyArguments { from, leading } => (
                self.runtime.apply_arguments,
                vec![u64::from(from) | u64::from(leading) << 32],
            ),
            RuntimeCall::ApplyArray { kind, .. } => {
                (self.runtime.apply_array, vec![u64::from(kind as u8)])
            }
            RuntimeCall::Arguments { code } => (self.runtime.arguments, vec![code.into()]),
            RuntimeCall::ArgumentsOf { code, .. } => (
                self.runtime.arguments_of,
                vec![u64::from(code) | ((inputs.len() - 1) as u64) << 32],
            ),
            RuntimeCall::NewGenerator { code } => (self.runtime.new_generator, vec![code.into()]),
            RuntimeCall::Throw { code, at } => (self.runtime.throw, vec![code.into(), at.into()]),
            RuntimeCall::GetGlobal {
                code,
                cache,
                or_undefined,
            } => (
                self.runtime.get_global,
                vec![
                    code.into(),
                    u64::from(cache) | u64::from(or_undefined) << 32,
                ],
            ),
            RuntimeCall::SetGlobal { code, cache } => {
                (self.runtime.set_global, vec![code.into(), cache.into()])
            }
            RuntimeCall::GetPrivate { code, cache } => {
                (self.runtime.get_private, vec![code.into(), cache.into()])
            }
            RuntimeCall::SetPrivate { code, cache } => {
                (self.runtime.set_private, vec![code.into(), cache.into()])
            }
            RuntimeCall::DefinePrivate { code, cache } => {
                (self.runtime.define_private, vec![code.into(), cache.into()])
            }
            RuntimeCall::OpenIterator => (self.runtime.open_iterator, Vec::new()),
            RuntimeCall::OpenAsyncIterator => (self.runtime.open_async_iterator, Vec::new()),
            RuntimeCall::NextForAwait => (self.runtime.next_for_await, Vec::new()),
            RuntimeCall::AsyncClose { quiet } => (self.runtime.async_close, vec![u64::from(quiet)]),
            RuntimeCall::AsyncCloseCheck => (self.runtime.async_close_check, Vec::new()),
            RuntimeCall::IteratorNext => (self.runtime.iterator_next, Vec::new()),
            RuntimeCall::IteratorRest => (self.runtime.iterator_rest, Vec::new()),
            RuntimeCall::IteratorSkip => (self.runtime.iterator_skip, Vec::new()),
            RuntimeCall::IteratorStep => (self.runtime.iterator_step, Vec::new()),
            RuntimeCall::IteratorClose { quiet } => {
                (self.runtime.iterator_close, vec![u64::from(quiet)])
            }
            RuntimeCall::Concat { .. } => {
                unreachable!("lowered by `concat_parts`, its parts through the frame")
            }
            // An in-place join's third input, the string the loop made last, is one argument more,
            // which the engine's join has no parameter for.
            RuntimeCall::JoinStrings { .. } => (
                self.runtime.join_strings,
                vec![u64::from(self.builds_on_loop(id))],
            ),
            RuntimeCall::StringSearch { which } => (self.runtime.string_search, vec![which.into()]),
            RuntimeCall::StringSearchFrom { which } => {
                (self.runtime.string_search_from, vec![which.into()])
            }
            RuntimeCall::StringSlice { substring } => {
                (self.runtime.string_slice, vec![u64::from(substring)])
            }
            RuntimeCall::ChangeCase { upper } => (self.runtime.change_case, vec![u64::from(upper)]),
            RuntimeCall::ArrayIndexOf => (self.runtime.array_index_of, Vec::new()),
            RuntimeCall::ArrayIncludes => (self.runtime.array_includes, Vec::new()),
            RuntimeCall::ArrayJoin => (self.runtime.array_join, Vec::new()),
            RuntimeCall::ArrayAt => (self.runtime.array_at, Vec::new()),
            RuntimeCall::ToNumber { bigint } => (self.runtime.to_number, vec![u64::from(bigint)]),
            RuntimeCall::StringToNumber => (self.runtime.to_number, vec![0]),
            RuntimeCall::ParseInt { ten } => (self.runtime.parse_int, vec![u64::from(ten)]),
            RuntimeCall::ObjectKeys => (self.runtime.object_keys, Vec::new()),
            RuntimeCall::PrimitiveMethod => (self.runtime.primitive_method, Vec::new()),
            RuntimeCall::StringWrapper => (self.runtime.string_wrapper, Vec::new()),
            RuntimeCall::ViewByteOffset => (self.runtime.view_byte_offset, Vec::new()),
            RuntimeCall::ViewBuffer => (self.runtime.view_buffer, Vec::new()),
            RuntimeCall::IteratorOpened => (self.runtime.iterator_opened, Vec::new()),
            RuntimeCall::ConcatPrimitive { string_left } => {
                (self.runtime.concat_primitive, vec![u64::from(string_left)])
            }
            RuntimeCall::StringSplit => (self.runtime.string_split, Vec::new()),
            RuntimeCall::StringSplitBy => (self.runtime.string_split_by, Vec::new()),
            RuntimeCall::KeyedCensus { code, at } => {
                (self.runtime.keyed_site, vec![code.into(), at.into()])
            }
            RuntimeCall::BigIntArithmetic { which, site } => (
                self.runtime.bigint_arithmetic[usize::from(which)],
                vec![site.code.into(), site.at.into()],
            ),
            RuntimeCall::TableGet => (self.runtime.table_get, Vec::new()),
            RuntimeCall::NumberToString => (self.runtime.number_to_string, Vec::new()),
            RuntimeCall::ObjectOf => (self.runtime.object_of, Vec::new()),
            RuntimeCall::NewCollection { kind } => {
                (self.runtime.new_collection, vec![u64::from(kind)])
            }
            RuntimeCall::NewTyped { which } => (self.runtime.new_typed, vec![u64::from(which)]),
            RuntimeCall::ConstructTyped { which } => {
                (self.runtime.construct_typed, vec![u64::from(which)])
            }
            RuntimeCall::TableStep { set } => (self.runtime.table_step, vec![u64::from(set)]),
            RuntimeCall::TableHas { .. } => (self.runtime.table_has, Vec::new()),
            RuntimeCall::TableDelete => (self.runtime.table_delete, Vec::new()),
            RuntimeCall::UnitString => (self.runtime.unit_string, Vec::new()),
            RuntimeCall::TableSet { .. } => (self.runtime.table_set, Vec::new()),
            RuntimeCall::RegExpExec {
                test, untouched, ..
            } => (
                self.runtime.regexp_exec,
                vec![u64::from(test) | u64::from(untouched) << 1],
            ),
            RuntimeCall::NewRegExp { code, index } => {
                (self.runtime.new_regexp, vec![code.into(), index.into()])
            }
            RuntimeCall::MakeRegExp { pattern } => (self.runtime.make_regexp, vec![pattern.into()]),
            RuntimeCall::StringMatch { .. } => (self.runtime.string_match, Vec::new()),
            RuntimeCall::StringReplace { .. } => (self.runtime.string_replace, Vec::new()),
            RuntimeCall::PromiseThen => (self.runtime.promise_then, Vec::new()),
            RuntimeCall::PromiseCatch => (self.runtime.promise_catch, Vec::new()),
            RuntimeCall::PromiseResolve => (self.runtime.promise_resolve, Vec::new()),
            RuntimeCall::AsyncReturn => (self.runtime.async_return, Vec::new()),
            RuntimeCall::PerformThen => (self.runtime.perform_then, Vec::new()),
            RuntimeCall::DateField { which, local } => (
                self.runtime.date_field,
                vec![u64::from(which) | u64::from(local) << 8],
            ),
            RuntimeCall::ForInStart => (self.runtime.for_in_start, Vec::new()),
            RuntimeCall::ForInNext => (self.runtime.for_in_next, Vec::new()),
            RuntimeCall::DeleteProp { code, index } => {
                (self.runtime.delete_prop, vec![code.into(), index.into()])
            }
            RuntimeCall::DeleteElem { code } => (self.runtime.delete_elem, vec![code.into()]),
            RuntimeCall::SuperBase => (self.runtime.super_base, Vec::new()),
            RuntimeCall::Home => (self.runtime.home, Vec::new()),
            RuntimeCall::SuperConstructor => (self.runtime.super_constructor, Vec::new()),
            RuntimeCall::ThisFor { function } => (self.runtime.this_for, vec![function.into()]),
            RuntimeCall::ObjectFor { function } => (self.runtime.object_for, vec![function.into()]),
            RuntimeCall::FieldInitializers => (self.runtime.field_initializers, Vec::new()),
            RuntimeCall::ProxyVouch { key } => (self.runtime.proxy_vouch, vec![key]),
            RuntimeCall::GetSuper { code, index } => {
                (self.runtime.get_super, vec![code.into(), index.into()])
            }
            RuntimeCall::TemplateObject { code, index } => (
                self.runtime.template_object,
                vec![code.into(), index.into()],
            ),
            RuntimeCall::SetHome => (self.runtime.set_home, Vec::new()),
            RuntimeCall::AppendSpread { .. } => (self.runtime.append_spread, Vec::new()),
            RuntimeCall::TakeError => (self.runtime.take_error, Vec::new()),
            RuntimeCall::ObjectSpread => (self.runtime.object_spread, Vec::new()),
            RuntimeCall::ObjectRest => (self.runtime.object_rest, Vec::new()),
            RuntimeCall::ObjectCreate => (self.runtime.object_create, Vec::new()),
            RuntimeCall::ObjectTag => (self.runtime.object_tag, Vec::new()),
            RuntimeCall::NewProxy => (self.runtime.new_proxy, Vec::new()),
            RuntimeCall::NewCollectionFrom { kind } => {
                (self.runtime.new_collection_from, vec![u64::from(kind)])
            }
            RuntimeCall::Bind { count } => (self.runtime.bind, vec![count.into()]),
            RuntimeCall::SetProto => (self.runtime.set_proto, Vec::new()),
            RuntimeCall::HasPrivate => (self.runtime.has_private, Vec::new()),
            RuntimeCall::Initialized { site } => (
                self.runtime.initialized,
                vec![site.code.into(), site.at.into()],
            ),
            RuntimeCall::Binary { op, site } => (
                self.runtime.binary,
                vec![op.into(), site.code.into(), site.at.into()],
            ),
            RuntimeCall::Compare { op, site } => (
                self.runtime.compare,
                vec![op.into(), site.code.into(), site.at.into()],
            ),
            RuntimeCall::Unary { op, site } => (
                self.runtime.unary,
                vec![op.into(), site.code.into(), site.at.into()],
            ),
            RuntimeCall::GetNamed { code, cache } => {
                (self.runtime.get_named, vec![code.into(), cache.into()])
            }
            RuntimeCall::SetNamed { code, cache } => {
                (self.runtime.set_named, vec![code.into(), cache.into()])
            }
            RuntimeCall::GetKeyed { code, at } => {
                (self.runtime.get_element, vec![code.into(), at.into()])
            }
            RuntimeCall::SetKeyed { code, at } => {
                (self.runtime.set_element, vec![code.into(), at.into()])
            }
            RuntimeCall::GetName { code, cache, flags } => (
                self.runtime.get_name,
                vec![code.into(), cache.into(), flags.into()],
            ),
            RuntimeCall::ToPropertyKey => (self.runtime.to_property_key, Vec::new()),
            RuntimeCall::NewObjectConst { code, index } => (
                self.runtime.new_object_const,
                vec![code.into(), index.into()],
            ),
            RuntimeCall::MakeArray { capacity } => (self.runtime.make_array, vec![capacity.into()]),
            RuntimeCall::NewArrayConst { code, index } => (
                self.runtime.new_array_const,
                vec![code.into(), index.into()],
            ),
            RuntimeCall::Append => (self.runtime.append, vec![(inputs.len() - 1) as u64]),
            RuntimeCall::DefineProp { code, index } => {
                (self.runtime.define_prop, vec![code.into(), index.into()])
            }
            RuntimeCall::InitProp { slot } => (self.runtime.init_prop, vec![slot.into()]),
            RuntimeCall::DefineComputed => (self.runtime.define_computed, Vec::new()),
            RuntimeCall::DefineAccessor {
                code,
                index,
                getter,
            } => (
                self.runtime.define_accessor,
                vec![code.into(), index.into(), u64::from(getter)],
            ),
            RuntimeCall::DefineComputedAccessor { getter } => (
                self.runtime.define_computed_accessor,
                vec![u64::from(getter)],
            ),
            RuntimeCall::NameFromKey { kind } => (self.runtime.name_from_key, vec![kind.into()]),
            RuntimeCall::PushScope { code, index } => {
                (self.runtime.push_scope, vec![code.into(), index.into()])
            }
            RuntimeCall::CopyScope => (self.runtime.copy_scope, Vec::new()),
            RuntimeCall::Closure { code, index } => {
                (self.runtime.closure, vec![code.into(), index.into()])
            }
            RuntimeCall::SetFunctionName { code, index } => (
                self.runtime.set_function_name,
                vec![code.into(), index.into()],
            ),
            RuntimeCall::MakeClass { code, at } => {
                (self.runtime.make_class, vec![code.into(), at.into()])
            }
            RuntimeCall::ClassPrototype => (self.runtime.class_prototype, Vec::new()),
            RuntimeCall::DefineMethod { kind } => {
                (self.runtime.define_method, vec![u64::from(kind)])
            }
            RuntimeCall::DefineField { kind } => (self.runtime.define_field, vec![kind.into()]),
            RuntimeCall::SetInitializer => (self.runtime.set_initializer, Vec::new()),
            RuntimeCall::DeferStatic => (self.runtime.defer_static, Vec::new()),
            RuntimeCall::RunStatics => (self.runtime.run_statics, Vec::new()),
            RuntimeCall::NewPrivateName { code, index } => (
                self.runtime.new_private_name,
                vec![code.into(), index.into()],
            ),
            RuntimeCall::FieldKey { n } => (self.runtime.field_key, vec![n.into()]),
        };
        // The words first, then the inputs, each into a temporary before any argument register.
        let mut held: Vec<Reg> = Vec::new();
        let temps = [M::T0, M::T1, M::T2, M::T3, M::T4, M::T5];
        // A call that does not fit is refused, the builder makes none
        // ([`RuntimeCall::most_inputs`]).
        if inputs.len() > temps.len()
            || 1 + words.len() + inputs.len() > crate::backend::RUNTIME_REGISTERS
        {
            return Err(format!(
                "a runtime call of {} words and {} values, past the {} arguments a call passes ({call:?})",
                words.len(),
                inputs.len(),
                crate::backend::RUNTIME_REGISTERS
            ));
        }
        for (at, &value) in inputs.iter().enumerate() {
            let reg = self.read(value, temps[at]);
            if reg != temps[at] {
                self.asm.mov(temps[at], reg);
            }
            held.push(temps[at]);
        }
        let first = 1 + words.len();
        // Past the machine's argument registers, the last values on the stack, first, while the
        // temporaries still hold them, on x86-64 two of the temporaries are argument registers.
        let stacked = (first + held.len()).saturating_sub(M::ARG.len());
        let in_registers = held.len() - stacked;
        let below = (8 * stacked as u32).next_multiple_of(16);
        if stacked > 0 {
            self.asm.sub_sp(below);
            for (at, &from) in held[in_registers..].iter().enumerate() {
                self.asm.str(from, M::SP, 8 * at as i32);
            }
        }
        for (at, word) in words.into_iter().enumerate() {
            self.asm.load64(M::ARG[1 + at], word);
        }
        let pending: Vec<(Reg, Reg)> = held[..in_registers]
            .iter()
            .enumerate()
            .map(|(at, &from)| (M::ARG[first + at], from))
            .collect();
        self.parallel_move(pending, &temps)?;
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(address);
        if stacked > 0 {
            self.asm.add_sp(below);
        }
        self.unless_threw();
        if let Some(done) = answered {
            self.asm.bind(done);
        }
        if self.graph.node(id).repr != Repr::None {
            self.write(id, M::RET);
        }
        Ok(())
    }

    /// Values into their argument registers as one parallel move.
    pub(super) fn parallel_move(
        &mut self,
        mut pending: Vec<(Reg, Reg)>,
        temps: &[Reg],
    ) -> Result<(), String> {
        while !pending.is_empty() {
            let free = pending.iter().position(|&(into, _)| {
                !pending
                    .iter()
                    .any(|&(other, from)| from == into && other != into)
            });
            if let Some(at) = free {
                let (into, from) = pending.remove(at);
                if into != from {
                    self.asm.mov(into, from);
                }
            } else {
                let spare = temps
                    .iter()
                    .copied()
                    .find(|&reg| {
                        !pending
                            .iter()
                            .any(|&(into, from)| into == reg || from == reg)
                    })
                    .ok_or("no register to break a cycle of argument moves with")?;
                self.asm.mov(spare, pending[0].1);
                pending[0].1 = spare;
            }
        }
        Ok(())
    }

    /// A host object's word, its class checked ([`Op::HostWord`]).
    ///
    /// The brand's own instance is one compare, a subclass's goes on to the ancestor table.
    pub(super) fn host_word(
        &mut self,
        id: NodeId,
        brand: u32,
        depth: u32,
        object: bool,
    ) -> Result<(), String> {
        let held = self.read(self.input(id, 0)?, M::T0);
        let out = self.exit(id)?;
        if !object {
            self.asm
                .cmp_upper_word(M::T1, held, (TAG_OBJECT >> 32) as u32);
            self.asm.b_cond(Cond::Ne, out);
        }
        self.object_address(held, M::T2);
        let found = self.asm.label();
        let tag = if brand & contract::HOST_CLASS_EXOTIC != 0 {
            contract::DATA_HOST_EXOTIC
        } else {
            contract::DATA_ORDINARY
        };
        self.asm.ldr(M::T1, M::T2, contract::OBJECT_DATA as i32);
        self.asm
            .load64(M::T3, u64::from(tag) | u64::from(brand) << 32);
        self.asm.cmp(M::T1, M::T3);
        self.asm.b_cond(Cond::Eq, found);
        let kind = self.asm.label();
        self.asm.ldr_w(M::T1, M::T2, contract::OBJECT_DATA as i32);
        self.cmp_w_constant(M::T1, contract::DATA_ORDINARY as i32);
        self.asm.b_cond(Cond::Eq, kind);
        self.cmp_w_constant(M::T1, contract::DATA_HOST_EXOTIC as i32);
        self.asm.b_cond(Cond::Ne, out);
        self.asm.bind(kind);
        self.asm
            .ldr_w(M::T1, M::T2, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .and_imm_w(M::T1, M::T1, contract::HOST_CLASS_INDEX)
            .ok_or("the class index's mask")?;
        self.asm.ldr(M::T3, M::JS_WORLD, World::HOST_DISPLAYS);
        self.asm.add_shifted(
            M::T3,
            M::T3,
            M::T1,
            (contract::HOST_DISPLAY_DEPTH * 4).trailing_zeros(),
        );
        self.asm.ldr_w(M::T3, M::T3, (depth * 4) as i32);
        self.cmp_w_constant(M::T3, brand as i32);
        self.asm.b_cond(Cond::Ne, out);
        self.asm.bind(found);
        let into = self.destination(id, M::T0);
        self.asm
            .ldr(into, M::T2, contract::OBJECT_DATA_PAYLOAD as i32);
        self.write(id, into);
        Ok(())
    }

    /// A fast host call ([`Op::CallFast`]), every argument read before any is written.
    pub(super) fn call_fast(
        &mut self,
        id: NodeId,
        function: u64,
        host: u32,
        kinds: u16,
        receiver: bool,
        refusable: bool,
    ) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        let (word, arguments) = if receiver {
            (inputs.first().copied(), inputs.get(1..).unwrap_or(&[]))
        } else {
            (None, (&*inputs))
        };
        let mut general: Vec<NodeId> = word.into_iter().collect();
        let mut doubles: Vec<NodeId> = Vec::new();
        for (at, &input) in arguments.iter().enumerate() {
            if FastKind::of(kinds, at) == FastKind::Float64 {
                doubles.push(input);
            } else {
                general.push(input);
            }
        }
        self.doubles_into_arguments(&doubles)?;
        let temps = [M::T0, M::T1, M::T2, M::T3, M::T4, M::T5];
        let mut held: Vec<Reg> = Vec::new();
        for (at, &input) in general.iter().enumerate() {
            let into = *temps
                .get(at)
                .ok_or("more fast arguments than temporaries")?;
            let reg = self.read(input, into);
            if reg != into {
                self.asm.mov(into, reg);
            }
            held.push(into);
        }
        // A function of no class is handed zero where the word would be.
        let first = usize::from(!receiver);
        let pending: Vec<(Reg, Reg)> = held
            .iter()
            .enumerate()
            .map(|(at, &from)| (M::ARG[first + at], from))
            .collect();
        self.parallel_move(pending, &temps)?;
        if !receiver {
            self.asm.zero(M::ARG[0]);
        }
        // A path that may refuse is handed, after its arguments, where to say so.
        if refusable {
            let into = *M::ARG
                .get(first + held.len())
                .ok_or("no argument register left for a fast call's refusal")?;
            self.asm
                .add_imm(into, M::JS_WORLD, World::FAST_REFUSED as u32);
        }
        self.call_address(function as usize);
        self.fast_sites.push((self.asm.at(), host));
        match self.graph.node(id).repr {
            Repr::Float64 => {
                let into = self.destination_f(id, M::FT0);
                self.asm.fmov_d(into, M::FRET);
                self.write_f(id, into);
            }
            Repr::Int32 => {
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::RET);
                self.write(id, into);
            }
            Repr::Bool => {
                let into = self.destination(id, M::T0);
                self.asm.tst_imm_w(M::RET, 0xff).ok_or("a boolean's byte")?;
                self.asm.cset_w(into, Cond::Ne);
                self.write(id, into);
            }
            // A value the host holds, as it is.
            Repr::Tagged => {
                let into = self.destination(id, M::T0);
                self.asm.mov(into, M::RET);
                self.write(id, into);
            }
            _ => {}
        }
        Ok(())
    }

    /// An exported WebAssembly function entered directly ([`Op::CallWasm`]).
    ///
    /// Arguments placed as a Wasm caller passes them.
    pub(super) fn call_wasm(
        &mut self,
        id: NodeId,
        context: u64,
        entry: u64,
        running: u64,
        kinds: u16,
    ) -> Result<(), String> {
        let inputs = self.graph.node(id).inputs.clone();
        let doubles: Vec<NodeId> = inputs
            .iter()
            .enumerate()
            .filter(|&(at, _)| FastKind::of(kinds, at) == FastKind::Float64)
            .map(|(_, &input)| input)
            .collect();
        self.doubles_into_arguments(&doubles)?;
        let mut ints = 0;
        for (at, &input) in inputs.iter().enumerate() {
            if FastKind::of(kinds, at) == FastKind::Float64 {
                continue;
            }
            let held = self.read(input, M::T0);
            if let Some(&into) = M::WASM_INT_ARGS.get(ints) {
                self.asm.mov_w(into, held);
            } else {
                self.asm.mov_w(M::T0, held);
                self.asm
                    .str(M::T0, M::SP, 8 * (ints - M::WASM_INT_ARGS.len()) as i32);
            }
            ints += 1;
        }
        // The context where the body takes it, its register, which no value is kept in across this
        // (`Convention::takes`) and which the body's prologue saved.
        self.asm.load64(M::WASM_CTX, context);
        self.asm.ldr(M::T0, M::JS_WORLD, World::ENGINE);
        self.asm.str(M::T0, M::WASM_CTX, abi::WASM_CONTEXT_ENGINE);
        self.asm.ldr(M::T0, M::JS_WORLD, World::STACK_LIMIT);
        self.asm.str(M::T0, M::WASM_CTX, abi::WASM_CONTEXT_FLOOR);
        self.wasm_running(running, true);
        self.calls += 1;
        self.asm.load64(M::T0, entry);
        self.asm.ldr(M::T0, M::T0, 0);
        self.asm.blr(M::T0);
        self.note_call();
        self.wasm_running(running, false);
        let done = self.asm.label();
        self.asm.cbz_w(M::RET, done);
        self.asm.mov_w(M::ARG[1], M::RET);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.wasm_failed);
        self.unless_threw();
        self.asm.bind(done);
        match self.graph.node(id).repr {
            Repr::Float64 => {
                let into = self.destination_f(id, M::FT0);
                self.asm.fmov_d(into, M::WASM_FLOAT_ARGS[0]);
                self.write_f(id, into);
            }
            Repr::Int32 => {
                let into = self.destination(id, M::T0);
                self.asm.mov_w(into, M::WASM_INT_ARGS[0]);
                self.write(id, into);
            }
            _ => {}
        }
        Ok(())
    }

    /// The store's count of running Wasm calls, up or down.
    pub(super) fn wasm_running(&mut self, running: u64, up: bool) {
        self.asm.load64(M::T1, running);
        self.asm.ldr_w(M::T0, M::T1, 0);
        if up {
            self.asm.add_imm_w(M::T0, M::T0, 1);
        } else {
            self.asm.sub_imm_w(M::T0, M::T0, 1);
        }
        self.asm.str_w(M::T0, M::T1, 0);
    }

    /// Doubles into the float argument registers, a parallel move with `T0` for cycles.
    pub(super) fn doubles_into_arguments(&mut self, doubles: &[NodeId]) -> Result<(), String> {
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum From {
            Float(FReg),
            General(Reg),
        }
        if doubles.len() > M::FARG.len() {
            return Err("more doubles than float argument registers".into());
        }
        let mut pending: Vec<(FReg, From)> = Vec::new();
        let mut rest: Vec<(FReg, NodeId)> = Vec::new();
        for (at, &node) in doubles.iter().enumerate() {
            let into = M::FARG[at];
            // A constant is kept nowhere, it is made where it is wanted.
            if matches!(self.graph.node(node).op, Op::Float64Constant(_)) {
                rest.push((into, node));
                continue;
            }
            match self.place(node) {
                Loc::FReg(from) => {
                    self.after_call(node);
                    pending.push((into, From::Float(from)));
                }
                _ => rest.push((into, node)),
            }
        }
        while !pending.is_empty() {
            let free = pending.iter().position(|&(into, _)| {
                !pending
                    .iter()
                    .any(|&(other, from)| from == From::Float(into) && other != into)
            });
            if let Some(at) = free {
                match pending.remove(at) {
                    (into, From::Float(from)) if from != into => self.asm.fmov_d(into, from),
                    (into, From::General(from)) => self.asm.fmov_to_d(into, from),
                    _ => {}
                }
            } else {
                let From::Float(from) = pending[0].1 else {
                    return Err("a cycle of float moves through a general register".into());
                };
                self.asm.fmov_from_d(M::T0, from);
                pending[0].1 = From::General(M::T0);
            }
        }
        for (into, node) in rest {
            let got = self.read_f(node, into);
            if got != into {
                self.asm.fmov_d(into, got);
            }
        }
        Ok(())
    }

    /// What a resume asked for, `next(v)` answering `false` with no engine call.
    pub(super) fn resume_check_in_place(&mut self) -> Label {
        let (done, other) = (self.asm.label(), self.asm.label());
        self.asm.ldr_w(M::T1, M::JS_WORLD, World::RESUME_MODE);
        self.asm.cbnz_w(M::T1, other);
        self.asm.load64(M::RET, FALSE);
        self.asm.b(done);
        self.asm.bind(other);
        done
    }

    /// `Object(value)` of an object, its own answer, into `RET` ([`RuntimeCall::ObjectOf`]).
    pub(super) fn object_in_place(&mut self, value: NodeId) -> Label {
        let (done, other) = (self.asm.label(), self.asm.label());
        let held = self.read(value, M::T0);
        self.asm.asr_imm(M::T1, held, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, other);
        self.asm.mov(M::RET, held);
        self.asm.b(done);
        self.asm.bind(other);
        done
    }

    /// A value boxed into `into`, whatever its representation. Not `T1` or `T2`.
    pub(super) fn boxed_into(&mut self, value: NodeId, into: Reg) {
        debug_assert!(into != M::T1 && into != M::T2, "the boxing's scratch");
        match self.graph.node(value).repr {
            // Zero-extended already, as every thirty-two-bit write leaves it (`Op::TagInt32`).
            Repr::Int32 => {
                let held = self.read(value, into);
                if held != into {
                    self.asm.mov(into, held);
                }
                self.asm.set_top16(into, (TAG_INT >> 48) as u16);
            }
            Repr::Bool => {
                let held = self.read(value, into);
                self.asm.load64(M::T1, FALSE);
                self.asm.orr(into, M::T1, held);
            }
            Repr::Float64 => {
                let held = self.read_f(value, M::FT0);
                let nan = !self.nan_canonical(value);
                self.box_double(held, into, nan, M::T2);
            }
            _ => {
                let held = self.read(value, into);
                if held != into {
                    self.asm.mov(into, held);
                }
            }
        }
    }

    /// A stop ([`Op::Suspend`]) written into its generator.
    ///
    /// Each frame word boxed into the window, then where it resumes.
    pub(super) fn suspend(
        &mut self,
        id: NodeId,
        kind: u8,
        queues: bool,
        async_generator: Option<bool>,
        settled: bool,
    ) -> Result<(), String> {
        let words = self
            .graph
            .deopt_frame
            .get(&id)
            .cloned()
            .ok_or("a stop with no frame")?;
        let locals = self.graph.locals;
        let at = self.graph.node(id).at;
        let top = words
            .iter()
            .filter(|&&(slot, _)| slot >= locals && !abi::special::is(slot))
            .map(|&(slot, _)| slot + 1)
            .max();
        // What the stop hands out is the top operand, for every stop but the start's.
        let sends = kind != 3;
        let count = match (top, sends) {
            (Some(top), true) => top - 1,
            (Some(top), false) => top,
            (None, _) => locals,
        };
        let handed = if sends {
            words
                .iter()
                .find(|&&(slot, _)| Some(slot + 1) == top)
                .map(|&(_, value)| value)
        } else {
            None
        };
        // What a `for await` step left ([`Op::AsyncGeneratorNext`]), with the `next` it asked and
        // the realm's own, see [`Lowering::await_queues`].
        let stepped = handed.and_then(|value| {
            let step = self.graph.node(value);
            match step.op {
                Op::AsyncGeneratorNext { next, .. } => Some((step.inputs[0], next)),
                _ => None,
            }
        });
        // The generator in `T5`, its frame in `T3`, and its window's locals, past the callee's and
        // `this`'s words and the arguments, in `T4`, boxing touches none of them.
        let generator = self.read(self.input(id, 0)?, M::T5);
        if generator != M::T5 {
            self.asm.mov(M::T5, generator);
        }
        self.object_address(M::T5, M::T4);
        self.asm
            .ldr(M::T3, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.ldr_w(M::T0, M::T3, contract::GENERATOR_ARGC);
        self.asm.add_shifted(M::T4, M::T3, M::T0, 3);
        self.asm
            .add_imm(M::T4, M::T4, (contract::GENERATOR_WINDOW + 16) as u32);
        self.asm.load32(M::T1, 2 + count);
        self.asm.add_w(M::T0, M::T0, M::T1);
        self.asm.str_w(M::T0, M::T3, contract::GENERATOR_TOP);
        self.asm.load32(M::T0, at + 1);
        self.asm.str_w(M::T0, M::T3, contract::GENERATOR_PC);
        let mut opened = false;
        for &(slot, value) in &words {
            match slot {
                abi::special::SCOPE => {
                    let held = self.read(value, M::T0);
                    self.asm.str_w(held, M::T3, contract::GENERATOR_SCOPE);
                }
                abi::special::SCOPE_DEPTH => {
                    let held = self.read(value, M::T0);
                    self.asm.str_w(held, M::T3, contract::GENERATOR_OPENED);
                    opened = true;
                }
                abi::special::ARGUMENTS => {
                    self.boxed_into(value, M::T0);
                    self.asm.str(M::T0, M::T3, contract::GENERATOR_ARGUMENTS);
                }
                // An object the code no longer makes has no home to read, the escape analysis never
                // takes apart one a stop names.
                _ if self.virtuals.contains(&value) => {
                    return Err(format!(
                        "the stop v{} names v{}, an object never made",
                        id.0, value.0
                    ));
                }
                _ if slot < count => {
                    self.boxed_into(value, M::T0);
                    self.asm.str(M::T0, M::T4, (8 * slot) as i32);
                }
                _ => {}
            }
        }
        if !opened {
            self.asm.load32(M::T0, 0);
            self.asm.str_w(M::T0, M::T3, contract::GENERATOR_OPENED);
        }
        // Stopped, where it was made, for the stop before a generator's body, and why.
        let running = if kind == 3 {
            contract::GENERATOR_START
        } else {
            contract::GENERATOR_SUSPENDED
        };
        let why = match kind {
            1 => contract::GENERATOR_STOP_RESULT,
            2 => contract::GENERATOR_STOP_AWAIT,
            _ => contract::GENERATOR_STOP_YIELD,
        };
        self.object_address(M::T5, M::T1);
        self.asm
            .ldr_w(M::T0, M::T1, contract::OBJECT_DATA_WORD as i32);
        let kept = !(contract::GENERATOR_RUNNING | 0b11 << contract::GENERATOR_STOP_SHIFT);
        self.asm
            .and_imm_w(M::T0, M::T0, kept)
            .ok_or("the stop's mask")?;
        // Two fields at once is no pattern a logical immediate can say, made, then merged.
        let stopped = running | why << contract::GENERATOR_STOP_SHIFT;
        if stopped != 0 {
            self.asm.load32(M::T2, stopped);
            self.asm.orr_w(M::T0, M::T0, M::T2);
        }
        self.asm
            .str_w(M::T0, M::T1, contract::OBJECT_DATA_WORD as i32);
        self.note_written(Cage::Objects);
        // The stop before a generator's body is reached only by the call that makes the generator
        // (`RuntimeCall::NewGenerator`), which answers with it.
        match handed {
            Some(value) if queues => {
                self.boxed_into(value, M::RET);
                let head = match async_generator {
                    None => abi::RESUME_HEAD,
                    Some(false) => abi::GENERATOR_RESUME_HEAD,
                    Some(true) => abi::YIELD_HEAD,
                };
                self.await_queues(head, settled, stepped);
            }
            Some(value) => self.boxed_into(value, M::RET),
            None if kind == 3 => {
                let generator = self.read(self.input(id, 0)?, M::RET);
                if generator != M::RET {
                    self.asm.mov(M::RET, generator);
                }
            }
            None => self.asm.load64(M::RET, UNDEFINED),
        }
        // An async generator handing out `ANSWER_COMING` is awaiting, as the engine's `resume`
        // marks it.
        if async_generator.is_some() {
            let busy = self.asm.label();
            self.asm.load64(M::T0, contract::ANSWER_COMING);
            self.asm.cmp(M::RET, M::T0);
            self.asm.b_cond(Cond::Ne, busy);
            let held = self.read(self.input(id, 0)?, M::T5);
            self.object_address(held, M::T1);
            self.asm
                .ldr_w(M::T0, M::T1, contract::OBJECT_DATA_WORD as i32);
            self.asm
                .orr_imm_w(M::T0, M::T0, contract::GENERATOR_AWAITING)
                .ok_or("the awaiting bit")?;
            self.asm
                .str_w(M::T0, M::T1, contract::OBJECT_DATA_WORD as i32);
            self.asm.bind(busy);
        }
        self.epilogue();
        Ok(())
    }

    /// An async function's `await` that queues its own resume ([`Op::Suspend`]'s `queues`).
    ///
    /// Where the realm's `Promise` is untouched and the ring has room
    /// ([`World::promise_plain_at`]). One stretch with no exit, so nothing registers twice.
    pub(super) fn await_queues(
        &mut self,
        head: u64,
        settled: bool,
        stepped: Option<(NodeId, u64)>,
    ) {
        let (plain, push) = (self.asm.label(), self.asm.label());
        self.asm.load64(M::T0, contract::ANSWER_COMING);
        self.asm.cmp(M::RET, M::T0);
        self.asm.b_cond(Cond::Eq, plain);
        self.asm.ldr(M::T0, M::JS_WORLD, World::WATCH_SETTLED);
        self.asm.ldr_w(M::T0, M::T0, 0);
        self.asm.ldr_w(M::T1, M::JS_WORLD, World::PROMISE_PLAIN_AT);
        self.asm.cmp_w(M::T0, M::T1);
        self.asm.b_cond(Cond::Ne, plain);
        // The ring full is the engine's to grow.
        self.asm.ldr_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
        self.asm.ldr_w(M::T1, M::JS_WORLD, World::JOBS_HEAD);
        self.asm.sub_w(M::T1, M::T0, M::T1);
        self.asm.ldr_w(M::T2, M::JS_WORLD, World::JOBS_MASK);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Hi, plain);
        self.asm.mov(M::T3, M::RET);
        self.asm.asr_imm(M::T1, M::RET, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, push);
        self.object_address(M::RET, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T1, contract::DATA_PROMISE);
        match stepped {
            Some((asked, own)) if !settled => {
                let promise = self.asm.label();
                self.asm.b_cond(Cond::Eq, promise);
                let asked = self.read(asked, M::T1);
                self.asm.load64(M::T2, own);
                self.asm.cmp(asked, M::T2);
                self.asm.b_cond(Cond::Eq, push);
                self.asm.b(plain);
                self.asm.bind(promise);
            }
            _ => self
                .asm
                .b_cond(Cond::Ne, if settled { push } else { plain }),
        }
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.ldr_w(M::T2, M::JS_WORLD, World::PROMISE_SHAPE);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, plain);
        self.asm
            .ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.load32(M::T2, contract::PROMISE_STATUS);
        self.asm.and_w(M::T2, M::T1, M::T2);
        self.asm.cmp_imm_w(M::T2, contract::PROMISE_FULFILLED);
        self.asm.b_cond(Cond::Ne, plain);
        self.asm.load32(M::T2, contract::PROMISE_HANDLED);
        self.asm.orr_w(M::T1, M::T1, M::T2);
        self.asm
            .str_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm
            .ldr(M::T3, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.bind(push);
        self.asm.ldr_w(M::T2, M::JS_WORLD, World::JOBS_MASK);
        self.asm.and_w(M::T1, M::T0, M::T2);
        self.asm.ldr(M::T2, M::JS_WORLD, World::JOBS);
        self.asm.add_shifted(M::T2, M::T2, M::T1, abi::JOB_SHIFT);
        self.asm.load64(M::T1, head);
        self.asm.str(M::T1, M::T2, 0);
        self.asm.str(M::T5, M::T2, abi::JOB_HANDLER);
        self.asm.str(M::T3, M::T2, abi::JOB_VALUE);
        self.asm.load64(M::T1, UNDEFINED);
        self.asm.str(M::T1, M::T2, abi::JOB_VALUE + 8);
        self.asm.str(M::T1, M::T2, abi::JOB_VALUE + 16);
        self.asm.ldr(M::T1, M::JS_WORLD, World::CONTEXT);
        self.asm.str(M::T1, M::T2, abi::JOB_CONTEXT);
        self.asm.add_imm_w(M::T0, M::T0, 1);
        self.asm.str_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
        self.asm.load64(M::RET, contract::ANSWER_COMING);
        self.asm.bind(plain);
    }

    /// `re.exec(s)` and `re.test(s)` searched here.
    ///
    /// The pattern's code is called with the engine's search filled in ([`World::regexp_search`]).
    pub(super) fn regexp_in_place(
        &mut self,
        kind: Searched,
        last_index: u32,
        shape: Option<u32>,
        result: Option<(u32, contract::Capacity)>,
        receiver: NodeId,
        subject: NodeId,
    ) -> Label {
        use crate::regexp::{
            FAST_CONTEXT, FAST_DATA, FAST_ENTRY, FAST_FOLDS_EQUAL, FAST_GLOBAL, FAST_LEAST,
            FAST_LONG, FAST_MODE, FAST_ONE_STEP, FAST_SCANS, FAST_SIZE, FAST_SPAN, FAST_SWEEPS,
            FAST_UNICODE, NO_MATCH, SEARCH_CONTEXT, SEARCH_FOLDS_EQUAL, SEARCH_LAST, SEARCH_LEN,
            SEARCH_MODE, SEARCH_ONE_STEP, SEARCH_REGISTERS, SEARCH_START, SEARCH_STEPS,
            SEARCH_UNITS, STEP_CHUNK,
        };
        let test = kind == Searched::Test;
        let (cell, units, length, record) = (M::T2, M::T3, M::T4, M::T5);
        // x86-64's fifth argument register is `T4`, the length, the last position goes in the
        // answer register there, which nothing reads before the call.
        let last = if [cell, units, length, record].contains(&M::ARG[4]) {
            M::RET
        } else {
            M::ARG[4]
        };
        let (search, at, data, mode) = (M::ARG[0], M::ARG[1], M::ARG[2], M::ARG[3]);
        let (miss, done, refused, failed) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let values = World::REGEXP_VALUES;
        // A replacement that is not a string is converted before the search, which may run a
        // program's code, the engine's.
        let replace = matches!(kind, Searched::Replace(_));
        if let Searched::Replace(replacement) = kind {
            let held = self.read(replacement, M::T4);
            self.asm.str(held, M::JS_WORLD, values + 24);
            self.asm
                .cmp_upper_word(M::T0, held, (contract::TAG_STRING >> 32) as u32);
            self.asm.b_cond(Cond::Ne, miss);
        }
        // The subject, a string. The receiver, a regular expression. Both kept in the world for the
        // engine's calls after the code's, which leaves no register a value was in.
        let held = self.read(subject, M::T4);
        self.asm.str(held, M::JS_WORLD, values + 8);
        self.asm
            .cmp_upper_word(M::T0, held, (contract::TAG_STRING >> 32) as u32);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.mov_w(length, held);
        let held = self.read(receiver, M::T5);
        self.asm.str(held, M::JS_WORLD, values);
        // `s.match(re)` has checked nothing of its argument, so its layout is checked here.
        if shape.is_some() {
            self.asm
                .cmp_upper_word(M::T0, held, (TAG_OBJECT >> 32) as u32);
            self.asm.b_cond(Cond::Ne, miss);
        }
        self.object_address(held, record);
        if let Some(shape) = shape {
            self.asm.ldr_w(M::T0, record, contract::OBJECT_SHAPE as i32);
            self.cmp_w_constant(M::T0, shape as i32);
            self.asm.b_cond(Cond::Ne, miss);
        }
        // Its pattern's pair of cells, by the index in its data word.
        self.asm.ldr(M::T0, record, contract::OBJECT_DATA as i32);
        self.asm.mov_w(M::T1, M::T0);
        self.cmp_w_constant(M::T1, contract::DATA_REGEXP as i32);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.lsr_imm(M::T0, M::T0, 32);
        self.asm.ldr(M::T1, M::JS_WORLD, World::REGEXP_CELLS);
        self.asm.ldr_indexed(cell, M::T1, M::T0);
        self.asm.cmp_imm(cell, 0);
        self.asm.b_cond(Cond::Eq, miss);
        // The subject's units, zero for a rope, and how many.
        self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(units, M::T1, length);
        self.asm.cmp_imm(units, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.ldr(M::T1, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(length, M::T1, length);
        // The width's cell, the second of the pair for two-byte units.
        let narrow = self.asm.label();
        self.asm.tbz(units, 63, narrow);
        self.asm.add_imm(cell, cell, FAST_SIZE);
        self.asm.bind(narrow);
        self.asm.ldr(M::T0, cell, FAST_ENTRY);
        self.asm.cmp_imm(M::T0, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.ldr_w(mode, cell, FAST_MODE);
        // A global `match` is every match, which is the engine's.
        if kind == Searched::Match {
            self.asm.tbnz(mode, FAST_GLOBAL.trailing_zeros(), miss);
        }
        // `lastIndex`, a small integer not below zero, read whether or not the search starts
        // there, as `exec` converts it either way, and where the search starts.
        self.asm.ldr(M::T0, record, last_index as i32);
        self.asm
            .cmp_upper_word(M::T1, M::T0, (TAG_INT >> 32) as u32);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.tbnz(M::T0, 31, miss);
        let (from_nought, sweeping) = (self.asm.label(), self.asm.label());
        self.asm.tbnz(mode, FAST_SWEEPS.trailing_zeros(), sweeping);
        self.asm.zero(at);
        self.asm.str(at, M::JS_WORLD, values + 16);
        self.asm.b(from_nought);
        self.asm.bind(sweeping);
        self.asm.mov_w(at, M::T0);
        // A global replace writes `lastIndex` 0 and searches from there.
        if replace {
            let sticky = self.asm.label();
            self.asm.tbz(mode, FAST_GLOBAL.trailing_zeros(), sticky);
            self.asm.zero(at);
            self.asm.bind(sticky);
        }
        self.asm.add_imm(M::T1, record, last_index);
        self.asm.str(M::T1, M::JS_WORLD, values + 16);
        self.asm.bind(from_nought);
        self.asm.cmp(at, length);
        self.asm.b_cond(Cond::Hi, refused);
        // A `lastIndex` inside a surrogate pair names the pair, in unicode mode, only two-byte
        // units have pairs, and the top bit of the units word says so.
        let whole = self.asm.label();
        self.asm.tbz(mode, FAST_UNICODE.trailing_zeros(), whole);
        self.asm.tbz(units, 63, whole);
        self.asm.cmp_imm(at, 0);
        self.asm.b_cond(Cond::Eq, whole);
        self.asm.cmp(at, length);
        self.asm.b_cond(Cond::Hs, whole);
        self.asm.lsl_imm(M::T1, units, 1);
        self.asm.lsr_imm(M::T1, M::T1, 1);
        self.asm.ldrh_indexed(M::T0, M::T1, at);
        self.asm.sub_imm_w(M::T0, M::T0, 0xdc00);
        self.asm.cmp_imm_w(M::T0, 0x3ff);
        self.asm.b_cond(Cond::Hi, whole);
        self.asm.subs_imm(data, at, 1);
        self.asm.ldrh_indexed(M::T0, M::T1, data);
        self.asm.sub_imm_w(M::T0, M::T0, 0xd800);
        self.asm.cmp_imm_w(M::T0, 0x3ff);
        self.asm.b_cond(Cond::Hi, whole);
        self.asm.mov(at, data);
        self.asm.bind(whole);
        self.asm.lsl_imm(units, units, 1);
        self.asm.lsr_imm(units, units, 1);
        // The last position an attempt may begin at, as far as the shortest match leaves room for
        // where the code scans, the one position where it does not.
        let (single, laid) = (self.asm.label(), self.asm.label());
        self.asm.tbz(mode, FAST_SCANS.trailing_zeros(), single);
        self.asm.ldr_w(M::T0, cell, FAST_LEAST);
        self.asm.cmp(length, M::T0);
        self.asm.b_cond(Cond::Lo, refused);
        self.asm.sub(last, length, M::T0);
        self.asm.cmp(at, last);
        self.asm.b_cond(Cond::Hi, refused);
        // A long span the engine skips faster, by vector.
        self.asm.tbz(mode, FAST_LONG.trailing_zeros(), laid);
        self.asm.sub(M::T0, last, at);
        self.asm.cmp_imm(M::T0, FAST_SPAN);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.b(laid);
        self.asm.bind(single);
        self.asm.mov(last, at);
        self.asm.bind(laid);
        // The search, and the call.
        self.asm.ldr(search, M::JS_WORLD, World::REGEXP_SEARCH);
        self.asm.str(units, search, SEARCH_UNITS);
        self.asm.str(length, search, SEARCH_LEN);
        self.asm.str(at, search, SEARCH_START);
        self.asm.str(last, search, SEARCH_LAST);
        self.asm.str_w(mode, search, SEARCH_MODE);
        self.asm.load64(M::T0, STEP_CHUNK);
        self.asm.str(M::T0, search, SEARCH_STEPS);
        for (from, into) in [
            (FAST_ONE_STEP, SEARCH_ONE_STEP),
            (FAST_FOLDS_EQUAL, SEARCH_FOLDS_EQUAL),
            (FAST_CONTEXT, SEARCH_CONTEXT),
        ] {
            self.asm.ldr(M::T0, cell, from);
            self.asm.str(M::T0, search, into);
        }
        self.asm.ldr(data, cell, FAST_DATA);
        self.asm.ldr(M::T0, cell, FAST_ENTRY);
        self.asm.blr(M::T0);
        // A match, its span into the first two registers, as the engine's search writes it, and the
        // answer made here, or, for a result the code does not make, the engine's.
        let (not_found, engine) = (self.asm.label(), self.asm.label());
        self.asm.tbnz(M::RET, 63, not_found);
        self.asm.ldr(M::T1, M::JS_WORLD, World::REGEXP_SEARCH);
        self.asm.ldr(M::T2, M::T1, SEARCH_REGISTERS);
        self.asm.ldr(M::T3, M::T1, SEARCH_START);
        self.asm.str_w(M::T3, M::T2, 0);
        self.asm.str_w(M::RET, M::T2, 4);
        // A replace that found something goes on in the engine from that match.
        if replace {
            self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
            self.call_address(self.runtime.regexp_replace_found);
            self.unless_threw();
            self.asm.b(done);
        } else {
            self.regexp_matched(test, result, engine, done);
        }
        if !test && !replace {
            self.asm.bind(engine);
            self.asm.load64(M::ARG[1], 0);
            self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
            self.call_address(self.runtime.regexp_found);
            self.unless_threw();
            self.asm.b(done);
        }
        self.asm.bind(not_found);
        self.asm.cmn_imm(M::RET, NO_MATCH.unsigned_abs() as u32);
        self.asm.b_cond(Cond::Ne, failed);
        // Nothing found, `lastIndex` back to zero where the search writes it.
        self.asm.bind(refused);
        let written = self.asm.label();
        self.asm.ldr(M::T0, M::JS_WORLD, values + 16);
        self.asm.cmp_imm(M::T0, 0);
        self.asm.b_cond(Cond::Eq, written);
        self.asm.load64(M::T1, TAG_INT);
        self.asm.str(M::T1, M::T0, 0);
        self.asm.bind(written);
        // A replace that found nothing answers the subject.
        if replace {
            self.asm.ldr(M::RET, M::JS_WORLD, values + 8);
        } else {
            self.asm
                .load64(M::RET, if test { FALSE } else { contract::NULL });
        }
        self.asm.b(done);
        // What the code could not say, the engine's own search, from the start.
        self.asm.bind(failed);
        if replace {
            self.asm.ldr(M::ARG[1], M::JS_WORLD, values + 8);
            self.asm.ldr(M::ARG[2], M::JS_WORLD, values);
            self.asm.ldr(M::ARG[3], M::JS_WORLD, values + 24);
            self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
            self.call_address(self.runtime.string_replace);
        } else if kind == Searched::Match {
            self.asm.ldr(M::ARG[1], M::JS_WORLD, values + 8);
            self.asm.ldr(M::ARG[2], M::JS_WORLD, values);
            self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
            self.call_address(self.runtime.string_match);
        } else {
            self.asm.load64(M::ARG[1], u64::from(test) | 2);
            self.asm.ldr(M::ARG[2], M::JS_WORLD, values);
            self.asm.ldr(M::ARG[3], M::JS_WORLD, values + 8);
            self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
            self.call_address(self.runtime.regexp_exec);
        }
        self.unless_threw();
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// The answer of a match the code found, made here.
    ///
    /// The legacy statics and the result are written without leaving
    /// ([`LastMatch`]). Falls through where it has no layout to make a result under.
    ///
    /// [`LastMatch`]: crate::regexp::LastMatch
    pub(super) fn regexp_matched(
        &mut self,
        test: bool,
        result: Option<(u32, contract::Capacity)>,
        engine: Label,
        done: Label,
    ) {
        use crate::regexp::{
            FAST_GROUPS_SHIFT, FAST_PLAIN, LAST_GROUP_COUNT, LAST_GROUPS, LAST_INPUT, LAST_KEPT,
            LAST_LAST_GROUP, LAST_SPAN, LAST_SUBJECT, SEARCH_MODE, SEARCH_UNITS,
        };
        // `count` is the cell's mode first, then how many values the result has, then how many
        // are left to write.
        let (registers, count, made) = (M::ARG[1], M::ARG[2], M::ARG[3]);
        let values = World::REGEXP_VALUES;
        self.asm.mov(registers, M::T2);
        self.asm.ldr_w(count, M::T1, SEARCH_MODE);
        // `lastIndex`, where the search writes it, the match's end, a small integer as it was.
        let unswept = self.asm.label();
        self.asm.ldr(M::T0, M::JS_WORLD, values + 16);
        self.asm.cmp_imm(M::T0, 0);
        self.asm.b_cond(Cond::Eq, unswept);
        self.asm.load64(M::T1, TAG_INT);
        self.asm.orr(M::T1, M::T1, M::RET);
        self.asm.str(M::T1, M::T0, 0);
        self.asm.bind(unswept);
        // The legacy statics, the subject twice, the whole match's span, the last group's
        // registers, unset for a pattern with none, and the first nine groups' with their count.
        let (copy, copied) = (self.asm.label(), self.asm.label());
        self.asm.ldr(M::T0, M::JS_WORLD, World::REGEXP_LAST);
        self.asm.ldr(M::T1, M::JS_WORLD, values + 8);
        self.asm.str(M::T1, M::T0, LAST_INPUT);
        self.asm.str(M::T1, M::T0, LAST_SUBJECT);
        self.asm.ldr(M::T1, registers, 0);
        self.asm.str(M::T1, M::T0, LAST_SPAN);
        self.asm.lsr_imm_w(M::T2, count, FAST_GROUPS_SHIFT);
        self.asm.ldr_indexed(M::T1, registers, M::T2);
        self.asm.load64(M::T3, u64::MAX);
        self.asm.cmp_imm_w(M::T2, 0);
        self.asm.csel(M::T1, M::T3, M::T1, Cond::Eq);
        self.asm.str(M::T1, M::T0, LAST_LAST_GROUP);
        self.asm.load32(M::T3, LAST_KEPT);
        self.asm.cmp_imm_w(M::T2, LAST_KEPT);
        self.asm.csel(M::T2, M::T3, M::T2, Cond::Hi);
        self.asm.str_w(M::T2, M::T0, LAST_GROUP_COUNT);
        self.asm.bind(copy);
        self.asm.cbz_w(M::T2, copied);
        self.asm.ldr_indexed(M::T1, registers, M::T2);
        self.asm.add_shifted(M::T3, M::T0, M::T2, 3);
        self.asm.str(M::T1, M::T3, LAST_GROUPS - 8);
        self.asm.sub_imm_w(M::T2, M::T2, 1);
        self.asm.b(copy);
        self.asm.bind(copied);
        if test {
            self.asm.load64(M::RET, TRUE);
            self.asm.b(done);
            return;
        }
        // No layout to make a result under, the engine's call is what comes next.
        let Some((shape, capacity)) = result else {
            return;
        };
        // The plain array, of a subject of a byte a unit. How many values it has.
        self.asm.tbz(count, FAST_PLAIN.trailing_zeros(), engine);
        self.asm.lsr_imm_w(count, count, FAST_GROUPS_SHIFT);
        self.asm.add_imm_w(count, count, 1);
        // The granules the pieces' cells need, measured first, in `T3`.
        let (measure, measured) = (self.asm.label(), self.asm.label());
        self.asm.zero(M::T3);
        self.asm.zero(M::T0);
        self.asm.bind(measure);
        self.asm.add_shifted(M::T4, registers, M::T0, 3);
        self.asm.ldr_w(M::T1, M::T4, 0);
        self.asm.ldr_w(M::T2, M::T4, 4);
        self.asm.add_imm_w(M::T5, M::T1, 1);
        self.asm.cbz_w(M::T5, measured);
        self.asm.add_imm_w(M::T5, M::T2, 1);
        self.asm.cbz_w(M::T5, measured);
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_imm_w(M::T2, abi::SLICE_VIEW);
        self.asm.b_cond(Cond::Hs, engine);
        self.asm.cmp_imm_w(M::T2, 2);
        self.asm.b_cond(Cond::Lo, measured);
        self.asm
            .add_imm_w(M::T2, M::T2, 8 * abi::STRING_HEAD_GRANULES + 7);
        self.asm.lsr_imm_w(M::T2, M::T2, 3);
        self.asm.add_w(M::T3, M::T3, M::T2);
        self.asm.bind(measured);
        self.asm.add_imm_w(M::T0, M::T0, 1);
        self.asm.cmp_w(M::T0, count);
        self.asm.b_cond(Cond::Lo, measure);
        // Room for them, for the record, and for the run, a header and a cell a value, in the
        // window its size has, found before anything is taken.
        self.asm.ldr(M::T4, M::JS_WORLD, World::STRINGS);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Lo, engine);
        let window = contract::window_of_record(capacity);
        self.asm
            .ldr_w(M::T1, M::JS_OBJECTS, contract::window_cursor(window));
        self.asm
            .ldr_w(M::T2, M::JS_OBJECTS, contract::window_limit(window));
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_imm_w(M::T2, capacity.granules());
        self.asm.b_cond(Cond::Lo, engine);
        self.asm.add_imm_w(M::T3, count, 1);
        self.asm.ldr(M::T5, M::JS_WORLD, World::RUNS);
        self.window_of_sized(M::T3, M::T5, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Lo, engine);
        // The run, its header saying as many values as it has room for. Its cells from `T5`.
        self.asm.add_w(M::T2, M::T1, M::T3);
        self.asm.str_w(M::T2, M::T4, contract::OBJECT_CURSOR);
        self.asm
            .add_uxtw(M::T5, M::T5, M::T1, contract::HANDLE_SHIFT);
        self.asm.lsl_imm(M::T2, count, 32);
        self.asm.orr(M::T2, M::T2, count);
        self.asm.str(M::T2, M::T5, 0);
        self.asm.add_imm(M::T5, M::T5, 8);
        // The record, an array that long of values, a string or `undefined` each, with `index` and
        // `input` in its first two slots. `groups` is the `undefined` its slots are filled with.
        self.take_blank(shape, capacity, UNDEFINED);
        self.asm.str(M::T5, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.lsl_imm(M::T2, count, 32);
        self.asm.load64(M::T3, u64::from(contract::DATA_ARRAY));
        self.asm.orr(M::T2, M::T2, M::T3);
        self.asm.str(M::T2, M::T4, contract::OBJECT_DATA as i32);
        self.asm.movz(M::T2, contract::ELEMENTS_PACKED as u16, 0);
        self.asm
            .strb(M::T2, M::T4, contract::OBJECT_ELEMENTS_KIND as i32);
        self.asm.ldr_w(M::T2, registers, 0);
        self.asm.load64(M::T3, TAG_INT);
        self.asm.orr(M::T2, M::T2, M::T3);
        self.asm.str(M::T2, M::T4, capacity.inline_at() as i32);
        self.asm.ldr(M::T2, M::JS_WORLD, values + 8);
        self.asm.str(M::T2, M::T4, capacity.inline_at() as i32 + 8);
        self.asm.movz(M::T2, (TAG_OBJECT >> 48) as u16, 48);
        self.asm.orr(made, M::T2, M::T1);
        // Each value into its cell, the cell in `RET`, the subject's units in `T5`.
        let (fill, piece, store) = (self.asm.label(), self.asm.label(), self.asm.label());
        self.asm.mov(M::RET, M::T5);
        self.asm.ldr(M::T5, M::JS_WORLD, World::REGEXP_SEARCH);
        self.asm.ldr(M::T5, M::T5, SEARCH_UNITS);
        self.asm.bind(fill);
        self.asm.ldr_w(M::T1, registers, 0);
        self.asm.ldr_w(M::T3, registers, 4);
        self.asm.load64(M::T2, UNDEFINED);
        self.asm.add_imm_w(M::T0, M::T1, 1);
        self.asm.cbz_w(M::T0, store);
        self.asm.add_imm_w(M::T0, M::T3, 1);
        self.asm.cbz_w(M::T0, store);
        self.asm.sub_w(M::T3, M::T3, M::T1);
        self.asm.ldr(M::T2, M::JS_WORLD, World::EMPTY_STRING);
        self.asm.cbz_w(M::T3, store);
        self.asm.cmp_imm_w(M::T3, 1);
        self.asm.b_cond(Cond::Ne, piece);
        // One unit, its string, kept for good.
        self.asm.ldrb_indexed(M::T2, M::T5, M::T1);
        self.asm.ldr(M::T4, M::JS_WORLD, World::SINGLE_STRINGS);
        self.asm.ldr_indexed(M::T2, M::T4, M::T2);
        self.asm.b(store);
        // More, a narrow cell, its handle in `T1` and where its units go in `T0`, room for it was
        // found above, and the check in it never leaves.
        self.asm.bind(piece);
        self.new_narrow_string(M::T3, engine);
        self.asm.ldr_w(M::T4, registers, 0);
        self.asm.add(M::T4, M::T5, M::T4);
        self.copy_bytes(M::T4, M::T0, M::T3, M::T2);
        self.asm
            .movz(M::T2, (contract::TAG_STRING >> 48) as u16, 48);
        self.asm.orr(M::T2, M::T2, M::T1);
        self.asm.bind(store);
        self.asm.str(M::T2, M::RET, 0);
        self.asm.add_imm(M::RET, M::RET, 8);
        self.asm.add_imm(registers, registers, 8);
        self.asm.sub_imm_w(count, count, 1);
        self.asm.cbnz_w(count, fill);
        self.asm.mov(M::RET, made);
        self.asm.b(done);
    }

    /// `startsWith` and `endsWith` of two flat narrow strings, answered in place.
    pub(super) fn string_is_at(&mut self, ends: bool, string: NodeId, needle: NodeId) -> Label {
        let (miss, done, no, yes, again) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let held = self.read(string, M::T4);
        self.asm.mov_w(M::T4, held);
        let held = self.read(needle, M::T5);
        self.asm.mov_w(M::T5, held);
        // The lengths, a needle longer than the string is at neither end.
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T0, M::T2, M::T4);
        self.asm.ldr_w_granule(M::T1, M::T2, M::T5);
        self.asm.cmp_w(M::T1, M::T0);
        self.asm.b_cond(Cond::Hi, no);
        // Where the units are, zero for a rope, the top bit set for two bytes a unit.
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T4, M::T2, M::T4);
        self.asm.ldr_indexed(M::T5, M::T2, M::T5);
        self.asm.cmp_imm(M::T4, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.cmp_imm(M::T5, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.tbnz(M::T4, 63, miss);
        self.asm.tbnz(M::T5, 63, miss);
        if ends {
            self.asm.sub_w(M::T0, M::T0, M::T1);
            self.asm.add(M::T4, M::T4, M::T0);
        }
        // The needle's bytes against the string's, from the last.
        self.asm.bind(again);
        self.asm.cbz_w(M::T1, yes);
        self.asm.sub_imm_w(M::T1, M::T1, 1);
        self.asm.ldrb_indexed(M::T2, M::T4, M::T1);
        self.asm.ldrb_indexed(M::T3, M::T5, M::T1);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Ne, no);
        self.asm.b(again);
        self.asm.bind(yes);
        self.asm.load64(M::RET, TRUE);
        self.asm.b(done);
        self.asm.bind(no);
        self.asm.load64(M::RET, FALSE);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// The longest string [`Self::string_unit_search`] walks, past it the call's search is faster.
    pub(super) const UNIT_SEARCH_IN_PLACE: u32 = 16;

    /// `includes` and `indexOf` of one narrow unit in a short flat narrow string, in place.
    ///
    /// A longer or empty needle, a longer string, a rope and two-byte units are the call's.
    pub(super) fn string_unit_search(
        &mut self,
        includes: bool,
        string: NodeId,
        needle: NodeId,
    ) -> Label {
        let (miss, done, again, found, absent) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let held = self.read(string, M::T4);
        self.asm.mov_w(M::T4, held);
        let held = self.read(needle, M::T5);
        self.asm.mov_w(M::T5, held);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T1, M::T2, M::T5);
        self.asm.cmp_imm_w(M::T1, 1);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.ldr_w_granule(M::T1, M::T2, M::T4);
        self.asm.cmp_imm_w(M::T1, Self::UNIT_SEARCH_IN_PLACE);
        self.asm.b_cond(Cond::Hi, miss);
        // Where the units are, zero for a rope, the top bit set for two bytes a unit.
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T4, M::T2, M::T4);
        self.asm.ldr_indexed(M::T5, M::T2, M::T5);
        self.asm.cmp_imm(M::T4, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.cmp_imm(M::T5, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.tbnz(M::T4, 63, miss);
        self.asm.tbnz(M::T5, 63, miss);
        self.asm.ldrb(M::T3, M::T5, 0);
        // Each unit from the first, the place of the first that is the needle.
        self.asm.zero(M::T0);
        self.asm.bind(again);
        self.asm.cmp_w(M::T0, M::T1);
        self.asm.b_cond(Cond::Hs, absent);
        self.asm.ldrb_indexed(M::T2, M::T4, M::T0);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Eq, found);
        self.asm.add_imm_w(M::T0, M::T0, 1);
        self.asm.b(again);
        self.asm.bind(found);
        if includes {
            self.asm.load64(M::RET, TRUE);
        } else {
            self.asm.load64(M::RET, TAG_INT);
            self.asm.add(M::RET, M::RET, M::T0);
        }
        self.asm.b(done);
        self.asm.bind(absent);
        self.asm.load64(
            M::RET,
            if includes {
                FALSE
            } else {
                TAG_INT | u64::from(u32::MAX)
            },
        );
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// The longest string [`Lowering::case_in_place`] walks.
    pub(super) const CASE_IN_PLACE: u32 = 16;

    /// `toLowerCase` and `toUpperCase` of a short flat ASCII string, in place.
    ///
    /// The string itself where unchanged. Anything else is the call's.
    pub(super) fn case_in_place(&mut self, upper: bool, string: NodeId) -> Label {
        let (miss, done, again, kept, changes, rest, make, moved, next) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let held = self.read(string, M::T4);
        self.asm.mov_w(M::T4, held);
        // Where the units are, zero for a rope, the top bit set for two bytes a unit.
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T5, M::T2, M::T4);
        self.asm.cmp_imm(M::T5, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.tbnz(M::T5, 63, miss);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T3, M::T2, M::T4);
        self.asm.cmp_imm_w(M::T3, Self::CASE_IN_PLACE);
        self.asm.b_cond(Cond::Hi, miss);
        // From the first unit to the first letter of the other case. A unit above ASCII is the
        // engine's wherever it stands.
        let (other, letters) = (
            u32::from(if upper { b'a' } else { b'A' }),
            u32::from(b'z' - b'a'),
        );
        self.asm.zero(M::T0);
        self.asm.bind(again);
        self.asm.cmp_w(M::T0, M::T3);
        self.asm.b_cond(Cond::Hs, kept);
        self.asm.ldrb_indexed(M::T1, M::T5, M::T0);
        self.asm.tbnz(M::T1, 7, miss);
        self.asm.sub_imm_w(M::T1, M::T1, other);
        self.asm.cmp_imm_w(M::T1, letters);
        self.asm.b_cond(Cond::Ls, changes);
        self.asm.add_imm(M::T0, M::T0, 1);
        self.asm.b(again);
        self.asm.bind(kept);
        self.tag_string(M::T4, M::T2);
        self.asm.b(done);
        // One changes, the units after it looked at too, then a cell of the same length and every
        // unit into it, a letter of the other case moved across.
        self.asm.bind(changes);
        self.asm.cmp_imm_w(M::T3, 2);
        self.asm.b_cond(Cond::Lo, miss);
        self.asm.bind(rest);
        self.asm.add_imm(M::T0, M::T0, 1);
        self.asm.cmp_w(M::T0, M::T3);
        self.asm.b_cond(Cond::Hs, make);
        self.asm.ldrb_indexed(M::T1, M::T5, M::T0);
        self.asm.tbnz(M::T1, 7, miss);
        self.asm.b(rest);
        self.asm.bind(make);
        self.new_narrow_string(M::T3, miss);
        self.asm.zero(M::T4);
        self.asm.bind(moved);
        self.asm.ldrb_indexed(M::T2, M::T5, M::T4);
        self.asm.sub_imm_w(M::T2, M::T2, other);
        self.asm.cmp_imm_w(M::T2, letters);
        self.asm.b_cond(Cond::Hi, next);
        if upper {
            self.asm.sub_imm_w(M::T2, M::T2, 0x20);
        } else {
            self.asm.add_imm_w(M::T2, M::T2, 0x20);
        }
        self.asm.bind(next);
        self.asm.add_imm_w(M::T2, M::T2, other);
        self.asm.strb(M::T2, M::T0, 0);
        self.asm.add_imm(M::T0, M::T0, 1);
        self.asm.add_imm(M::T4, M::T4, 1);
        self.asm.cmp_w(M::T4, M::T3);
        self.asm.b_cond(Cond::Lo, moved);
        self.tag_string(M::T1, M::T2);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// `a.localeCompare(b)` of two flat one-byte strings, in place.
    ///
    /// By the root collation's primary weights ([`World::ascii_collation`]), else the engine's.
    pub(super) fn locale_compare_in_place(&mut self, string: NodeId, needle: NodeId) -> Label {
        let (miss, done, again, differ, tail, scan, less, greater, equal) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let (printable, reach) = (u32::from(b' '), u32::from(b'~' - b' '));
        let held = self.read(string, M::T4);
        self.asm.mov_w(M::T4, held);
        let held = self.read(needle, M::T5);
        self.asm.mov_w(M::T5, held);
        self.asm.cmp_w(M::T4, M::T5);
        self.asm.b_cond(Cond::Eq, equal);
        self.asm.ldr(M::T3, M::JS_WORLD, World::ASCII_COLLATION);
        self.asm.cmp_imm(M::T3, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.ldr(M::T3, M::T3, 0);
        self.asm.cmp_imm(M::T3, 0);
        self.asm.b_cond(Cond::Eq, miss);
        // The lengths, then where the units are, zero for a rope, the top bit set for two bytes a
        // unit.
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T0, M::T2, M::T4);
        self.asm.ldr_w_granule(M::T1, M::T2, M::T5);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T4, M::T2, M::T4);
        self.asm.ldr_indexed(M::T5, M::T2, M::T5);
        self.asm.cmp_imm(M::T4, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.cmp_imm(M::T5, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.tbnz(M::T4, 63, miss);
        self.asm.tbnz(M::T5, 63, miss);
        // The two walked side by side, each length what is left of it.
        self.asm.bind(again);
        self.asm.cbz_w(M::T0, tail);
        self.asm.cbz_w(M::T1, tail);
        self.asm.ldrb(M::T2, M::T4, 0);
        self.asm.ldrb(M::T3, M::T5, 0);
        self.asm.cmp_w(M::T2, M::T3);
        self.asm.b_cond(Cond::Ne, differ);
        self.asm.sub_imm_w(M::T2, M::T2, printable);
        self.asm.cmp_imm_w(M::T2, reach);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.add_imm(M::T4, M::T4, 1);
        self.asm.add_imm(M::T5, M::T5, 1);
        self.asm.sub_imm_w(M::T0, M::T0, 1);
        self.asm.sub_imm_w(M::T1, M::T1, 1);
        self.asm.b(again);
        // The first that differ, their primary weights, where both have one and they are not the
        // same.
        self.asm.bind(differ);
        self.asm.cmp_imm_w(M::T2, 0x80);
        self.asm.b_cond(Cond::Hs, miss);
        self.asm.cmp_imm_w(M::T3, 0x80);
        self.asm.b_cond(Cond::Hs, miss);
        self.asm.ldr(M::T4, M::JS_WORLD, World::ASCII_COLLATION);
        self.asm.ldr(M::T4, M::T4, 0);
        self.asm.ldr_indexed(M::T2, M::T4, M::T2);
        self.asm.ldr_indexed(M::T3, M::T4, M::T3);
        self.asm.cmp_imm(M::T2, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.cmp_imm(M::T3, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.lsr_imm(M::T2, M::T2, 36);
        self.asm.lsr_imm(M::T3, M::T3, 36);
        self.asm.cmp(M::T2, M::T3);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.b_cond(Cond::Lo, less);
        self.asm.b(greater);
        // One ran out, equal where both did, else the longer, once what it has left weighs.
        self.asm.bind(tail);
        self.asm.cmp_w(M::T0, M::T1);
        self.asm.b_cond(Cond::Eq, equal);
        let right = self.asm.label();
        self.asm.cbz_w(M::T0, right);
        self.asm.load64(M::T3, TAG_INT | 1);
        self.asm.b(scan);
        self.asm.bind(right);
        self.asm.load64(M::T3, TAG_INT | u64::from(u32::MAX));
        self.asm.mov(M::T4, M::T5);
        self.asm.mov(M::T0, M::T1);
        let rest = self.asm.label();
        self.asm.bind(scan);
        self.asm.cbz_w(M::T0, rest);
        self.asm.ldrb(M::T2, M::T4, 0);
        self.asm.sub_imm_w(M::T2, M::T2, printable);
        self.asm.cmp_imm_w(M::T2, reach);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.add_imm(M::T4, M::T4, 1);
        self.asm.sub_imm_w(M::T0, M::T0, 1);
        self.asm.b(scan);
        self.asm.bind(rest);
        self.asm.mov(M::RET, M::T3);
        self.asm.b(done);
        self.asm.bind(less);
        self.asm.load64(M::RET, TAG_INT | u64::from(u32::MAX));
        self.asm.b(done);
        self.asm.bind(greater);
        self.asm.load64(M::RET, TAG_INT | 1);
        self.asm.b(done);
        self.asm.bind(equal);
        self.asm.load64(M::RET, TAG_INT);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// `s.slice(a, b)` and `s.substring(a, b)` of a flat one-byte string, in place.
    ///
    /// The bounds worked out as `runtime::string_slice` does.
    pub(super) fn slice_in_place(
        &mut self,
        substring: bool,
        string: NodeId,
        start: NodeId,
        end: NodeId,
    ) -> Label {
        let (miss, done, whole, copy) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        // Every input read before a temporary is written, what the engine's call reads again.
        let held = self.read(string, M::T0);
        self.asm.mov_w(M::T0, held);
        let held = self.read(start, M::T1);
        self.asm.mov_w(M::T1, held);
        let undefined = matches!(self.graph.node(end).op, Op::Constant(bits) if bits == UNDEFINED);
        if !undefined {
            let held = self.read(end, M::T2);
            if held != M::T2 {
                self.asm.mov(M::T2, held);
            }
        }
        // Where the units are, zero for a rope, the top bit set for two bytes a unit.
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T5, M::T3, M::T0);
        self.asm.cmp_imm(M::T5, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.tbnz(M::T5, 63, miss);
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T4, M::T3, M::T0);
        // The end, the length where it was not given.
        if undefined {
            self.asm.mov(M::T2, M::T4);
        } else {
            self.asm.load64(M::T3, UNDEFINED);
            self.asm.cmp(M::T2, M::T3);
            self.asm.csel(M::T2, M::T4, M::T2, Cond::Eq);
            self.asm.mov_w(M::T2, M::T2);
        }
        // The bounds into `T1` and `T2`, the length in `T4`, zero in `T3`.
        self.asm.zero(M::T3);
        if substring {
            // Each clamped to the string, and the two swapped where the end comes first.
            for bound in [M::T1, M::T2] {
                self.asm.cmp_w(bound, M::T3);
                self.asm.csel(bound, M::T3, bound, Cond::Lt);
                self.asm.cmp_w(bound, M::T4);
                self.asm.csel(bound, M::T4, bound, Cond::Gt);
            }
            self.asm.cmp_w(M::T1, M::T2);
            self.asm.csel(M::T3, M::T2, M::T1, Cond::Gt);
            self.asm.csel(M::T2, M::T1, M::T2, Cond::Gt);
            self.asm.mov(M::T1, M::T3);
        } else {
            // A negative bound counts from the end, and an end before the start is the start.
            for bound in [M::T1, M::T2] {
                let (ahead, bounded) = (self.asm.label(), self.asm.label());
                self.asm.cmp_w(bound, M::T3);
                self.asm.b_cond(Cond::Ge, ahead);
                self.asm.add_w(bound, bound, M::T4);
                self.asm.cmp_w(bound, M::T3);
                self.asm.csel(bound, M::T3, bound, Cond::Lt);
                self.asm.b(bounded);
                self.asm.bind(ahead);
                self.asm.cmp_w(bound, M::T4);
                self.asm.csel(bound, M::T4, bound, Cond::Gt);
                self.asm.bind(bounded);
            }
            self.asm.cmp_w(M::T2, M::T1);
            self.asm.csel(M::T2, M::T1, M::T2, Cond::Lt);
        }
        // The piece's length in `T3`, and where its units begin in `T5`.
        self.asm.sub_w(M::T3, M::T2, M::T1);
        self.asm.cmp_w(M::T3, M::T4);
        self.asm.b_cond(Cond::Eq, whole);
        let empty = self.asm.label();
        self.asm.cbz_w(M::T3, empty);
        self.asm.cmp_imm_w(M::T3, abi::SLICE_VIEW);
        self.asm.b_cond(Cond::Hs, miss);
        self.asm.add(M::T5, M::T5, M::T1);
        self.asm.cmp_imm_w(M::T3, 1);
        self.asm.b_cond(Cond::Ne, copy);
        // One unit, its string, kept for good.
        self.asm.ldrb(M::T2, M::T5, 0);
        self.asm.ldr(M::T4, M::JS_WORLD, World::SINGLE_STRINGS);
        self.asm.ldr_indexed(M::RET, M::T4, M::T2);
        self.asm.b(done);
        self.asm.bind(whole);
        self.tag_string(M::T0, M::T3);
        self.asm.b(done);
        // None, the empty string.
        self.asm.bind(empty);
        self.asm.ldr(M::RET, M::JS_WORLD, World::EMPTY_STRING);
        self.asm.b(done);
        // More, a narrow cell, its handle in `T1` and its payload's address in `T0`.
        self.asm.bind(copy);
        self.new_narrow_string(M::T3, miss);
        self.copy_bytes(M::T5, M::T0, M::T3, M::T2);
        self.tag_string(M::T1, M::T2);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// `map.get`, `map.has`, `set.has` and `map.set` asked of the table in place.
    ///
    /// Anything else is the engine's.
    pub(super) fn table_in_place(
        &mut self,
        asked: Asked,
        collection: NodeId,
        key: NodeId,
    ) -> Label {
        // The hash's constants, the engine's (`ops::table`), a number's bits times the tag, the
        // seed, then the finalizer.
        const BITS_TAG: u64 = 0xc2b2_ae3d_27d4_eb4f;
        const MIX: [u64; 2] = [0xff51_afd7_ed55_8ccd, 0xc4ce_b9fe_1a85_ec53];
        let (get, set) = (asked == Asked::Get, asked == Asked::SetHas);
        let (miss, done, int, hashed, walk, found, absent) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let (string, seeded) = (self.asm.label(), self.asm.label());
        let held = self.read(key, M::T1);
        if held != M::T1 {
            self.asm.mov(M::T1, held);
        }
        self.asm.asr_imm(M::T0, M::T1, 48);
        self.cmp_tag(M::T0, TAG_INT);
        self.asm.b_cond(Cond::Eq, int);
        self.cmp_tag(M::T0, contract::TAG_STRING);
        self.asm.b_cond(Cond::Eq, string);
        self.cmp_tag(M::T0, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.mov(M::T2, M::T1);
        self.asm.b(hashed);
        // A string by the hash its word holds, zero where never asked.
        self.asm.bind(string);
        let filed = self.asm.label();
        self.asm.mov_w(M::T0, M::T1);
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_w_granule(M::T3, M::T5, M::T0);
        self.asm
            .and_imm_w(M::T2, M::T3, abi::HASH_BITS)
            .expect("thirty bits are a logical immediate");
        self.asm.cbz_w(M::T2, miss);
        self.asm.tbnz(M::T3, abi::INTERNED.trailing_zeros(), filed);
        self.asm.tbnz(M::T3, abi::FORWARD.trailing_zeros(), miss);
        self.asm.bind(filed);
        self.asm.load64(M::T3, abi::TABLE_STRING_TAG);
        self.asm.eor(M::T2, M::T2, M::T3);
        self.asm.b(seeded);
        // An integer by its double's bits, what `to_number` gives the engine's hash.
        self.asm.bind(int);
        self.asm.scvtf_w(M::FT0, M::T1);
        self.asm.fmov_from_d(M::T2, M::FT0);
        self.asm.bind(hashed);
        self.asm.load64(M::T3, BITS_TAG);
        self.asm.mul(M::T2, M::T2, M::T3);
        self.asm.bind(seeded);
        self.asm.load64(M::T3, self.runtime.table_seed);
        self.asm.eor(M::T2, M::T2, M::T3);
        for multiplier in MIX {
            self.asm.lsr_imm(M::T3, M::T2, 33);
            self.asm.eor(M::T2, M::T2, M::T3);
            self.asm.load64(M::T3, multiplier);
            self.asm.mul(M::T2, M::T2, M::T3);
        }
        self.asm.lsr_imm(M::T3, M::T2, 33);
        self.asm.eor(M::T2, M::T2, M::T3);
        self.asm.mov_w(M::T2, M::T2);
        // The table, none yet where nothing was ever put in. Its bucket's chain head. Its entries.
        let held = self.read(collection, M::T0);
        self.object_address(held, M::T4);
        self.asm
            .ldr(M::T4, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.cmp_imm(M::T4, 0);
        self.asm.b_cond(Cond::Eq, absent);
        self.asm.ldr_w(M::T3, M::T4, contract::TABLE_CAPACITY);
        self.asm.lsl_imm_w(
            M::T3,
            M::T3,
            contract::TABLE_BUCKETS_PER_ENTRY.trailing_zeros(),
        );
        self.asm.sub_imm_w(M::T5, M::T3, 1);
        self.asm.and_w(M::T5, M::T2, M::T5);
        self.asm
            .add_imm(M::T0, M::T4, contract::TABLE_BUCKETS as u32);
        self.asm.add_shifted(M::T0, M::T0, M::T5, 2);
        self.asm.ldr_w(M::T5, M::T0, 0);
        self.asm.add_shifted(M::T4, M::T4, M::T3, 2);
        self.asm
            .add_imm(M::T4, M::T4, contract::TABLE_BUCKETS as u32);
        let stride = if set {
            contract::TABLE_SET_STRIDE
        } else {
            contract::TABLE_MAP_STRIDE
        };
        self.asm.bind(walk);
        self.asm.cmp_imm_w(M::T5, 0);
        self.asm.b_cond(Cond::Eq, absent);
        self.asm.sub_imm_w(M::T5, M::T5, 1);
        if stride == 3 {
            self.asm.add_shifted(M::T0, M::T5, M::T5, 1);
            self.asm.add_shifted(M::T0, M::T4, M::T0, 3);
        } else {
            self.asm.add_shifted(M::T0, M::T4, M::T5, 4);
        }
        self.asm.ldr(M::T3, M::T0, 0);
        self.asm.cmp(M::T3, M::T1);
        self.asm.b_cond(Cond::Eq, found);
        self.asm.ldr(M::T3, M::T0, 8 * (stride as i32 - 1));
        self.asm.cmp_w(M::T3, M::T2);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.lsr_imm(M::T5, M::T3, 32);
        self.asm.b(walk);
        self.asm.bind(found);
        match asked {
            Asked::Get => self.asm.ldr(M::RET, M::T0, 8),
            Asked::Has | Asked::SetHas => self.asm.load64(M::RET, TRUE),
            Asked::Put(value) => {
                let written = self.read(value, M::T3);
                self.asm.str(written, M::T0, 8);
                let held = self.read(collection, M::T5);
                self.barrier_of(Cage::Objects, value, held);
                self.asm.mov(M::RET, held);
            }
        }
        self.asm.b(done);
        self.asm.bind(absent);
        if let Asked::Put(_) = asked {
            self.asm.b(miss);
        } else {
            self.asm.load64(M::RET, if get { UNDEFINED } else { FALSE });
            self.asm.b(done);
        }
        self.asm.bind(miss);
        done
    }

    /// `PerformPromiseThen` of a checked promise in place.
    ///
    /// A reaction into the job ring or the promise's run. Anything else is the engine's.
    pub(super) fn perform_then_in_place(
        &mut self,
        promise: NodeId,
        on_ok: NodeId,
        on_err: NodeId,
        derived: NodeId,
    ) -> Label {
        /// A record's values.
        const RECORD: i32 = abi::PROMISE_RECORD as i32;
        let (miss, done, pending) = (self.asm.label(), self.asm.label(), self.asm.label());
        let held = self.read(promise, M::T5);
        if held != M::T5 {
            self.asm.mov(M::T5, held);
        }
        self.object_address(M::T5, M::T4);
        self.asm
            .ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.load32(M::T2, contract::PROMISE_STATUS);
        self.asm.and_w(M::T2, M::T1, M::T2);
        self.asm.cbz_w(M::T2, pending);
        self.asm.cmp_imm_w(M::T2, contract::PROMISE_FULFILLED);
        self.asm.b_cond(Cond::Ne, miss);
        // Fulfilled, the ring full is the engine's to grow.
        self.asm.ldr_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
        self.asm.ldr_w(M::T3, M::JS_WORLD, World::JOBS_HEAD);
        self.asm.sub_w(M::T3, M::T0, M::T3);
        self.asm.ldr_w(M::T2, M::JS_WORLD, World::JOBS_MASK);
        self.asm.cmp_w(M::T3, M::T2);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.load32(M::T3, contract::PROMISE_HANDLED);
        self.asm.orr_w(M::T1, M::T1, M::T3);
        self.asm
            .str_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.and_w(M::T1, M::T0, M::T2);
        self.asm.ldr(M::T2, M::JS_WORLD, World::JOBS);
        self.asm.add_shifted(M::T2, M::T2, M::T1, abi::JOB_SHIFT);
        // The head, a reaction of a program's handler, not rejecting, settling the derived promise.
        let target = self.read(derived, M::T1);
        self.asm.lsl_imm(M::T1, target, 32);
        self.asm.load64(M::T3, abi::JOB_REACTION);
        self.asm.orr(M::T1, M::T1, M::T3);
        self.asm.str(M::T1, M::T2, 0);
        let handler = self.read(on_ok, M::T1);
        self.asm.str(handler, M::T2, abi::JOB_HANDLER);
        self.asm
            .ldr(M::T1, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.str(M::T1, M::T2, abi::JOB_VALUE);
        self.asm.load64(M::T1, UNDEFINED);
        self.asm.str(M::T1, M::T2, abi::JOB_RESOLVE);
        self.asm.str(M::T1, M::T2, abi::JOB_REJECT);
        self.asm.ldr(M::T1, M::JS_WORLD, World::CONTEXT);
        self.asm.str(M::T1, M::T2, abi::JOB_CONTEXT);
        self.asm.add_imm_w(M::T0, M::T0, 1);
        self.asm.str_w(M::T0, M::JS_WORLD, World::JOBS_TAIL);
        self.asm.load64(M::RET, UNDEFINED);
        self.asm.b(done);
        // Pending, the record at the end of its run, where that has room for one, its values
        // written before the length that takes them in, and the run before the word that names it.
        let (written, append) = (self.asm.label(), self.asm.label());
        self.asm.bind(pending);
        self.asm
            .ldr(M::T0, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.cbnz(M::T0, append);
        // None yet, a fresh run of one record's room, as the engine makes a promise's first.
        let window = contract::window_of(1 + RECORD as u32);
        self.asm.ldr(M::T0, M::JS_WORLD, World::RUNS);
        self.asm
            .ldr_w(M::T1, M::T0, contract::window_cursor(window));
        self.asm.ldr_w(M::T2, M::T0, contract::window_limit(window));
        self.asm.sub_w(M::T2, M::T2, M::T1);
        self.asm.cmp_imm_w(M::T2, 1 + RECORD as u32);
        self.asm.b_cond(Cond::Lo, miss);
        self.asm.add_imm_w(M::T2, M::T1, 1 + RECORD as u32);
        self.asm
            .str_w(M::T2, M::T0, contract::window_cursor(window));
        self.asm
            .add_uxtw(M::T0, M::T0, M::T1, contract::HANDLE_SHIFT);
        self.asm.add_imm(M::T0, M::T0, 8);
        self.then_record(M::T0, M::T1, on_ok, on_err, derived);
        self.asm
            .load64(M::T1, RECORD as u64 | (RECORD as u64) << 32);
        self.asm.str(M::T1, M::T0, -8);
        self.asm
            .str(M::T0, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.b(written);
        // A run, the record at its end, where that has room for one.
        self.asm.bind(append);
        self.asm.ldr(M::T3, M::T0, -8);
        self.asm.lsr_imm(M::T2, M::T3, 32);
        self.asm.mov_w(M::T1, M::T3);
        self.asm.add_imm_w(M::T1, M::T1, RECORD as u32);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.add_uxtw(M::T2, M::T0, M::T3, 3);
        self.then_record(M::T2, M::T1, on_ok, on_err, derived);
        self.asm.add_imm(M::T1, M::T3, RECORD as u32);
        self.asm.str(M::T1, M::T0, -8);
        // Handled, and the barrier, the promise's word names a run of references now.
        self.asm.bind(written);
        self.asm
            .ldr_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.load32(M::T3, contract::PROMISE_HANDLED);
        self.asm.orr_w(M::T1, M::T1, M::T3);
        self.asm
            .str_w(M::T1, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.note_written_of(Cage::Objects, M::T5, None);
        self.asm.load64(M::RET, UNDEFINED);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// A `then`'s record at `base`, as `perform_then_own` writes it, its context the running one.
    pub(super) fn then_record(
        &mut self,
        base: Reg,
        scratch: Reg,
        on_ok: NodeId,
        on_err: NodeId,
        derived: NodeId,
    ) {
        let handler = self.read(on_ok, scratch);
        self.asm.str(handler, base, 0);
        let handler = self.read(on_err, scratch);
        self.asm.str(handler, base, 8);
        self.asm.load64(scratch, TAG_INT);
        self.asm.str(scratch, base, 16);
        self.asm.load64(scratch, UNDEFINED);
        self.asm.str(scratch, base, 24);
        self.asm.str(scratch, base, 32);
        let target = self.read(derived, scratch);
        self.asm.str(target, base, 40);
        self.asm.ldr(scratch, M::JS_WORLD, World::CONTEXT);
        self.asm.str(scratch, base, 48);
    }

    /// `a.indexOf(x)` in place, for an object, a canonical string or a small integer, or
    /// `a.includes(x)` where `includes`, a boolean.
    ///
    /// The dense run is walked comparing words. Anything else is the engine's, and so is a double
    /// met in the run while an integer is searched, which equals it by value.
    pub(super) fn index_of_in_place(
        &mut self,
        array: NodeId,
        value: NodeId,
        includes: bool,
    ) -> Label {
        /// The longest list searched here.
        const INDEX_OF_IN_PLACE: u32 = 16;
        let (miss, done, strings, run, found, absent) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let (objects_loop, strings_loop, next_object, next_string, string_element) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let (integer, integers, integers_loop) =
            (self.asm.label(), self.asm.label(), self.asm.label());
        let held = self.read(value, M::T1);
        if held != M::T1 {
            self.asm.mov(M::T1, held);
        }
        // The value, an object, a canonical string or a small integer (`T3` one for a string, two
        // for an integer, zero for an object).
        self.asm.asr_imm(M::T0, M::T1, 48);
        self.asm.zero(M::T3);
        self.cmp_tag(M::T0, TAG_OBJECT);
        self.asm.b_cond(Cond::Eq, run);
        self.cmp_tag(M::T0, TAG_INT);
        self.asm.b_cond(Cond::Eq, integer);
        self.cmp_tag(M::T0, contract::TAG_STRING);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.mov_w(M::T0, M::T1);
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_w_granule(M::T2, M::T5, M::T0);
        self.asm.tbz(M::T2, abi::INTERNED.trailing_zeros(), miss);
        self.asm.load32(M::T3, 1);
        self.asm.b(run);
        self.asm.bind(integer);
        self.asm.load32(M::T3, 2);
        // The array, its length a small integer, its elements one dense run at least as long.
        self.asm.bind(run);
        let held = self.read(array, M::T2);
        self.asm.asr_imm(M::T0, held, 48);
        self.cmp_tag(M::T0, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, miss);
        self.object_address(held, M::T4);
        self.asm.ldr_w(M::T0, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T0, contract::DATA_ARRAY);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm
            .ldr_w(M::T5, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.tbnz(M::T5, 31, miss);
        self.asm.cbz_w(M::T5, absent);
        // A long list is the engine's, whose search compares several words at a time.
        self.asm.cmp_imm_w(M::T5, INDEX_OF_IN_PLACE);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.ldr(M::T4, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.ldr_w(M::T0, M::T4, contract::ELEMENTS_CAPACITY);
        self.asm
            .tbnz(M::T0, contract::ELEMENTS_NOT_DENSE.trailing_zeros(), miss);
        self.asm.cmp_imm_w(M::T3, 2);
        self.asm.b_cond(Cond::Eq, integers);
        self.asm.ldr_w(M::T0, M::T4, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T5, M::T0);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.zero(M::T2);
        self.asm.cbnz_w(M::T3, strings);
        // An object, its bits, and a hole stops the walk.
        self.asm.load64(M::T3, EMPTY_BITS);
        self.asm.bind(objects_loop);
        self.asm.ldr_indexed(M::T0, M::T4, M::T2);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Eq, found);
        self.asm.cmp(M::T0, M::T3);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.bind(next_object);
        self.asm.add_imm_w(M::T2, M::T2, 1);
        self.asm.cmp_w(M::T2, M::T5);
        self.asm.b_cond(Cond::Lo, objects_loop);
        self.asm.b(absent);
        // A canonical string, its bits, a hole stops the walk, and so does a string that is not
        // canonical.
        self.asm.bind(strings);
        self.asm.bind(strings_loop);
        self.asm.ldr_indexed(M::T0, M::T4, M::T2);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Eq, found);
        self.asm.load64(M::T3, EMPTY_BITS);
        self.asm.cmp(M::T0, M::T3);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.asr_imm(M::T3, M::T0, 48);
        self.cmp_tag(M::T3, contract::TAG_STRING);
        self.asm.b_cond(Cond::Eq, string_element);
        self.asm.bind(next_string);
        self.asm.add_imm_w(M::T2, M::T2, 1);
        self.asm.cmp_w(M::T2, M::T5);
        self.asm.b_cond(Cond::Lo, strings_loop);
        self.asm.b(absent);
        self.asm.bind(string_element);
        self.asm.mov_w(M::T0, M::T0);
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_w_granule(M::T3, M::T3, M::T0);
        self.asm.tbz(M::T3, abi::INTERNED.trailing_zeros(), miss);
        self.asm.b(next_string);
        // A small integer, its bits, a hole or a double stops the walk, any other value is unequal.
        // A run of doubles' bits stops at its first word, every one below the tags.
        self.asm.bind(integers);
        self.asm.ldr_w(M::T0, M::T4, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T5, M::T0);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.zero(M::T2);
        self.asm.bind(integers_loop);
        self.asm.ldr_indexed(M::T0, M::T4, M::T2);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Eq, found);
        self.asm.load64(M::T3, EMPTY_BITS);
        self.asm.cmp(M::T0, M::T3);
        self.asm.b_cond(Cond::Eq, miss);
        // A double's bits lie below every tag.
        self.asm.movz(M::T3, (TAG_BASE >> 48) as u16, 48);
        self.asm.cmp(M::T0, M::T3);
        self.asm.b_cond(Cond::Lo, miss);
        self.asm.add_imm_w(M::T2, M::T2, 1);
        self.asm.cmp_w(M::T2, M::T5);
        self.asm.b_cond(Cond::Lo, integers_loop);
        self.asm.b(absent);
        self.asm.bind(found);
        if includes {
            self.asm.load64(M::RET, TRUE);
        } else {
            self.asm.movz(M::T0, (TAG_INT >> 48) as u16, 48);
            self.asm.orr(M::RET, M::T0, M::T2);
        }
        self.asm.b(done);
        self.asm.bind(absent);
        if includes {
            self.asm.load64(M::RET, FALSE);
        } else {
            self.asm.load64(M::RET, TAG_INT | u64::from(u32::MAX));
        }
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// `a.at(i)` of a small integer on an array whose elements are one dense run of values, the
    /// element, or `undefined` past either end.
    ///
    /// A hole, a run of doubles' bits and anything else is the engine's.
    pub(super) fn at_in_place(&mut self, array: NodeId, index: NodeId) -> Label {
        let (miss, done, counted, outside) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        // The index, a small integer, its 32 bits in `T1`.
        let held = self.read(index, M::T1);
        self.asm.asr_imm(M::T0, held, 48);
        self.cmp_tag(M::T0, TAG_INT);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.mov_w(M::T1, held);
        // The array and its length, a small integer, in `T5`.
        let held = self.read(array, M::T2);
        self.asm.asr_imm(M::T0, held, 48);
        self.cmp_tag(M::T0, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, miss);
        self.object_address(held, M::T4);
        self.asm.ldr_w(M::T0, M::T4, contract::OBJECT_DATA as i32);
        self.asm.cmp_imm_w(M::T0, contract::DATA_ARRAY);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm
            .ldr_w(M::T5, M::T4, contract::OBJECT_DATA_WORD as i32);
        self.asm.tbnz(M::T5, 31, miss);
        // A negative index counts from the end. Still negative, it is above any length unsigned.
        self.asm.tbz(M::T1, 31, counted);
        self.asm.add_w(M::T1, M::T1, M::T5);
        self.asm.bind(counted);
        self.asm.cmp_w(M::T1, M::T5);
        self.asm.b_cond(Cond::Hs, outside);
        // One dense run of values at least as long, read where it holds no hole.
        self.asm.ldr(M::T4, M::T4, contract::OBJECT_ELEMENTS as i32);
        self.asm.ldr_w(M::T0, M::T4, contract::ELEMENTS_CAPACITY);
        self.asm
            .tbnz(M::T0, contract::ELEMENTS_NOT_DENSE.trailing_zeros(), miss);
        self.asm
            .tbnz(M::T0, contract::ELEMENTS_DOUBLE.trailing_zeros(), miss);
        self.asm.ldr_w(M::T0, M::T4, contract::ELEMENTS_LENGTH);
        self.asm.cmp_w(M::T5, M::T0);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.ldr_indexed(M::T0, M::T4, M::T1);
        self.asm.load64(M::T3, EMPTY_BITS);
        self.asm.cmp(M::T0, M::T3);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.mov(M::RET, M::T0);
        self.asm.b(done);
        self.asm.bind(outside);
        self.asm.load64(M::RET, UNDEFINED);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// `ToNumber` or `parseInt` of a number or of a flat one-byte string of one to nine digits, the
    /// number itself, or the integer the digits spell. A double counts where `doubles` says, as
    /// `parseInt` reads one otherwise.
    ///
    /// Anything else is the engine's.
    pub(super) fn number_in_place(&mut self, value: NodeId, doubles: bool) -> Label {
        let (miss, done, digit, not_int) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let held = self.read(value, M::T0);
        if held != M::T0 {
            self.asm.mov(M::T0, held);
        }
        self.asm.asr_imm(M::T1, M::T0, 48);
        self.cmp_tag(M::T1, TAG_INT);
        self.asm.b_cond(Cond::Ne, not_int);
        self.asm.mov(M::RET, M::T0);
        self.asm.b(done);
        self.asm.bind(not_int);
        if doubles {
            // A double's bits lie below every tag.
            let string = self.asm.label();
            self.asm.movz(M::T2, (TAG_BASE >> 48) as u16, 48);
            self.asm.cmp(M::T0, M::T2);
            self.asm.b_cond(Cond::Hs, string);
            self.asm.mov(M::RET, M::T0);
            self.asm.b(done);
            self.asm.bind(string);
        }
        // Its length, one to nine, and its units, flat (a rope's word is zero), a byte each.
        self.cmp_tag(M::T1, contract::TAG_STRING);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.mov_w(M::T3, M::T0);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T4, M::T2, M::T3);
        self.asm.sub_imm_w(M::T5, M::T4, 1);
        self.asm.cmp_imm_w(M::T5, 8);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.ldr(M::T2, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_element(M::T2, M::T2, M::T3, M::T5);
        self.asm.cmp_imm(M::T2, 0);
        self.asm.b_cond(Cond::Eq, miss);
        self.asm.tbnz(M::T2, 63, miss);
        // `sum = sum * 10 + digit`, unit by unit, below a billion, a small integer. Anything but a
        // digit is the engine's.
        self.asm.movz(M::T3, 0, 0);
        self.asm.movz(M::T5, 0, 0);
        self.asm.movz(M::T0, 10, 0);
        self.asm.bind(digit);
        self.asm.ldrb_indexed(M::T1, M::T2, M::T5);
        self.asm.sub_imm_w(M::T1, M::T1, u32::from(b'0'));
        self.asm.cmp_imm_w(M::T1, 9);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.mul(M::T3, M::T3, M::T0);
        self.asm.add(M::T3, M::T3, M::T1);
        self.asm.add_imm_w(M::T5, M::T5, 1);
        self.asm.cmp_w(M::T5, M::T4);
        self.asm.b_cond(Cond::Lo, digit);
        self.asm.movz(M::T0, (TAG_INT >> 48) as u16, 48);
        self.asm.orr(M::RET, M::T0, M::T3);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// A code unit's kept string, where it is below `0x100`.
    ///
    /// The unit comes boxed, its value the low word.
    pub(super) fn unit_string_in_place(&mut self, unit: NodeId) -> Label {
        let (miss, done) = (self.asm.label(), self.asm.label());
        let held = self.read(unit, M::T1);
        self.asm.mov_w(M::T0, held);
        self.asm.cmp_imm_w(M::T0, 0x100);
        self.asm.b_cond(Cond::Hs, miss);
        self.asm.ldr(M::T2, M::JS_WORLD, World::SINGLE_STRINGS);
        self.asm.ldr_element(M::RET, M::T2, M::T0, M::T3);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// A number's string from the engine's caches.
    ///
    /// Small integers from [`World::printed`], others by their bits ([`World::number_strings`]).
    pub(super) fn number_string_in_place(&mut self, number: NodeId) -> Label {
        let (miss, done, slot) = (self.asm.label(), self.asm.label(), self.asm.label());
        let held = self.read(number, M::T1);
        if held != M::T1 {
            self.asm.mov(M::T1, held);
        }
        // A small integer, its tag, and its value below the table's end, unsigned.
        self.asm.asr_imm(M::T0, M::T1, 48);
        self.cmp_tag(M::T0, TAG_INT);
        self.asm.b_cond(Cond::Ne, slot);
        self.asm.mov_w(M::T0, M::T1);
        self.asm.load32(M::T2, abi::PRINTED_INTEGERS as u32);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Hs, slot);
        self.asm.ldr(M::T2, M::JS_WORLD, World::PRINTED);
        self.asm.add_shifted(M::T2, M::T2, M::T0, 2);
        self.asm.ldr_w(M::T2, M::T2, 0);
        self.asm.cmn_imm_w(M::T2, 1);
        self.asm.b_cond(Cond::Eq, miss);
        self.tag_string(M::T2, M::T3);
        self.asm.b(done);
        // Any other, the entry its bits pick, and its bits compared.
        self.asm.bind(slot);
        self.asm.lsr_imm(M::T0, M::T1, 32);
        self.asm.eor(M::T0, M::T0, M::T1);
        self.asm.load64(M::T2, abi::NUMBER_SLOT_MIX);
        self.asm.mul(M::T0, M::T0, M::T2);
        self.asm
            .lsr_imm(M::T0, M::T0, 64 - abi::NUMBER_STRINGS.trailing_zeros());
        self.asm.ldr(M::T2, M::JS_WORLD, World::NUMBER_STRINGS);
        self.asm.add_shifted(M::T2, M::T2, M::T0, 4);
        self.asm.ldr(M::T3, M::T2, 0);
        self.asm.cmp(M::T3, M::T1);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.ldr_w(M::T2, M::T2, 8);
        self.asm.cmn_imm_w(M::T2, 1);
        self.asm.b_cond(Cond::Eq, miss);
        self.tag_string(M::T2, M::T3);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// A date's field in the host's zone, read where the engine last took it apart.
    pub(super) fn date_field_in_place(&mut self, which: u8, date: NodeId) -> Label {
        let (miss, done) = (self.asm.label(), self.asm.label());
        let held = self.read(date, M::T0);
        self.object_address(held, M::T4);
        self.asm
            .ldr(M::T0, M::T4, contract::OBJECT_DATA_PAYLOAD as i32);
        self.asm.ldr(M::T1, M::JS_WORLD, World::DATE_TIME);
        self.asm.cmp(M::T0, M::T1);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.ldr_w(
            M::T0,
            M::JS_WORLD,
            World::DATE_FIELDS + 4 * (i32::from(which) - 1),
        );
        self.asm.movz(M::T1, (TAG_INT >> 48) as u16, 48);
        self.asm.orr(M::RET, M::T1, M::T0);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// Whether a join is one a loop builds a string by, `s += x` with `s` carried.
    pub(super) fn builds_on_loop(&self, id: NodeId) -> bool {
        let joins = |node: &crate::opt::graph::Node| {
            matches!(node.op, Op::Runtime(RuntimeCall::JoinStrings { .. }))
        };
        let mut root = self.graph.node(id).inputs[0];
        for _ in 0..8 {
            if !joins(self.graph.node(root)) {
                break;
            }
            root = self.graph.node(root).inputs[0];
        }
        if self.graph.node(root).op != Op::Phi {
            return false;
        }
        let mut pending = self.graph.node(root).inputs.clone();
        for _ in 0..32 {
            let Some(at) = pending.pop() else { break };
            if at == id {
                return true;
            }
            let node = self.graph.node(at);
            if node.op == Op::Phi && at != root {
                pending.extend_from_slice(&node.inputs);
            } else if joins(node) {
                pending.push(node.inputs[0]);
            }
        }
        false
    }

    /// A template's parts joined ([`RuntimeCall::Concat`]), into one cell where all are strings.
    ///
    /// A rope or wide part goes to the engine.
    pub(super) fn concat_parts(&mut self, id: NodeId, parts: &[NodeId], strings: bool) {
        let (miss, done) = (self.asm.label(), self.asm.label());
        if parts.len() >= 2 && strings {
            // The total length in `T3`, sixty-four bits, each part flat and one byte a unit.
            self.asm.zero(M::T3);
            for &part in parts {
                let held = self.read(part, M::T0);
                self.asm.mov_w(M::T0, held);
                self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_LENGTHS);
                self.asm.ldr_w_granule(M::T1, M::T5, M::T0);
                self.asm.add(M::T3, M::T3, M::T1);
                self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_UNITS);
                self.asm.ldr_indexed(M::T1, M::T5, M::T0);
                self.asm.cmp_imm(M::T1, 0);
                self.asm.b_cond(Cond::Eq, miss);
                self.asm.tbnz(M::T1, 63, miss);
            }
            self.asm.cmp_imm(M::T3, 2);
            self.asm.b_cond(Cond::Lo, miss);
            self.asm.cmp_imm(M::T3, abi::CONCAT_FLAT);
            self.asm.b_cond(Cond::Hi, miss);
            // The cell, its handle in `T1`, where its units go in `T0`.
            self.new_narrow_string(M::T3, miss);
            for &part in parts {
                let held = self.read(part, M::T2);
                self.asm.mov_w(M::T2, held);
                self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_LENGTHS);
                self.asm.ldr_w_granule(M::T4, M::T3, M::T2);
                self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_UNITS);
                self.asm.ldr_indexed(M::T2, M::T3, M::T2);
                self.copy_bytes(M::T2, M::T0, M::T4, M::T5);
            }
            self.tag_string(M::T1, M::T3);
            self.asm.b(done);
        }
        self.asm.bind(miss);
        for (at, &part) in parts.iter().enumerate() {
            let held = self.read(part, M::T0);
            self.asm.str(held, M::SP, 8 * at as i32);
        }
        self.asm.load64(M::ARG[1], parts.len() as u64);
        self.asm.mov_from_sp(M::ARG[2]);
        self.asm.ldr(M::ARG[0], M::JS_WORLD, World::ENGINE);
        self.call_address(self.runtime.concat);
        self.unless_threw();
        self.asm.bind(done);
        self.write(id, M::RET);
    }

    /// `a + b` of two strings in place.
    ///
    /// Short joins are copied into a cell, long ones become ropes. `owned` writes onto the loop's
    /// own string where it is the left half.
    pub(super) fn join_in_place(
        &mut self,
        left: NodeId,
        right: NodeId,
        building: bool,
        owned: Option<NodeId>,
    ) -> Label {
        let (miss, done, first, second, plain, rope) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        let long = self.asm.label();
        // A right half of one Latin-1 unit has its byte stored directly.
        let unit = matches!(self.graph.node(right).op, Op::UnitString);
        if let Some(owned) = owned {
            self.join_onto_own(left, right, owned, unit, done);
        }
        // Where no buffer is to be had, a rope, or, building, the engine's bigger buffer.
        let other = if building { miss } else { rope };
        let held = self.read(left, M::T0);
        self.asm.mov_w(M::T0, held);
        let held = self.read(right, M::T1);
        self.asm.mov_w(M::T1, held);
        // The lengths, and their sum in `T4`.
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T2, M::T5, M::T0);
        if unit {
            self.asm.movz(M::T3, 1, 0);
        } else {
            self.asm.ldr_w_granule(M::T3, M::T5, M::T1);
        }
        self.asm.cbz_w(M::T2, second);
        if !unit {
            self.asm.cbz_w(M::T3, first);
        }
        self.asm.add_w(M::T4, M::T2, M::T3);
        // Two short canonical strings may spell a known name, looked up in the join table, not
        // where a loop builds a string.
        if building {
            self.asm.b(plain);
        }
        self.asm.cmp_imm_w(M::T4, abi::NAME_JOIN);
        self.asm.b_cond(Cond::Hi, plain);
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_w_granule(M::T3, M::T5, M::T0);
        self.asm.ldr_w_granule(M::T5, M::T5, M::T1);
        self.asm.and_w(M::T3, M::T3, M::T5);
        self.asm.tbz(M::T3, abi::INTERNED.trailing_zeros(), plain);
        self.asm.load32(M::T3, abi::JOIN_MIX_LEFT);
        self.asm.mul_w(M::T3, M::T0, M::T3);
        self.asm.load32(M::T5, abi::JOIN_MIX_RIGHT);
        self.asm.mul_w(M::T5, M::T1, M::T5);
        self.asm.eor_w(M::T3, M::T3, M::T5);
        self.asm.lsr_imm_w(M::T3, M::T3, abi::JOIN_MIX_SHIFT);
        self.asm.lsl_imm_w(M::T3, M::T3, 4);
        self.asm.ldr(M::T5, M::JS_WORLD, World::JOINED);
        self.asm.add(M::T5, M::T5, M::T3);
        // The entry's pair and epoch against this one's, then its answer.
        self.asm.ldr(M::T3, M::T5, 0);
        self.asm.lsl_imm(M::T2, M::T1, 32);
        self.asm.orr(M::T2, M::T2, M::T0);
        self.asm.cmp(M::T3, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.ldr_w(M::T3, M::T5, abi::JOINED_ENTRY_EPOCH);
        self.asm.ldr(M::T2, M::JS_WORLD, World::JOINED);
        self.asm.ldr_w(M::T2, M::T2, abi::JOINED_EPOCH);
        self.asm.cmp_w(M::T3, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm.ldr_w(M::T3, M::T5, 8);
        self.asm.sub_imm_w(M::T3, M::T3, 1);
        self.tag_string(M::T3, M::T5);
        self.asm.b(done);
        self.asm.bind(plain);
        self.asm.cmp_imm_w(M::T4, abi::ROPE_THRESHOLD);
        self.asm.b_cond(Cond::Hs, long);
        // Short, both flat, a byte a unit, a rope is never this short, but a string may be wide.
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_UNITS);
        for half in [M::T0, M::T1] {
            self.asm.ldr_indexed(M::T3, M::T5, half);
            self.asm.cmp_imm(M::T3, 0);
            self.asm.b_cond(Cond::Eq, miss);
            self.asm.tbnz(M::T3, 63, miss);
        }
        // The cell, its handle in `T2`. Then each half's units after the one before.
        let payload = M::T5;
        self.new_narrow_string_short(payload, miss);
        for half in [M::T0, M::T1] {
            self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_LENGTHS);
            self.asm.ldr_w_granule(M::T4, M::T3, half);
            self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_UNITS);
            self.asm.ldr_indexed(half, M::T3, half);
            self.copy_bytes(half, payload, M::T4, M::T3);
        }
        self.tag_string(M::T2, M::T3);
        self.asm.b(done);
        // Long, both a byte a unit, a rope where either is wider, or the join too long for a
        // buffer, and both flat, which a building join has the engine see to.
        self.asm.bind(long);
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_HASHES);
        for half in if unit {
            &[M::T0][..]
        } else {
            &[M::T1, M::T0][..]
        } {
            self.asm.ldr_indexed(M::T3, M::T5, *half);
            self.asm.tbz(M::T3, abi::STRING_ONE_BYTE_BIT, rope);
        }
        if building {
            self.asm.load32(M::T3, abi::STRING_TIP_MOST);
            self.asm.cmp_w(M::T4, M::T3);
            self.asm.b_cond(Cond::Hi, rope);
        }
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_UNITS);
        for half in if unit {
            &[M::T0][..]
        } else {
            &[M::T1, M::T0][..]
        } {
            self.asm.ldr_indexed(M::T3, M::T5, *half);
            self.asm.cmp_imm(M::T3, 0);
            self.asm.b_cond(Cond::Eq, other);
        }
        // The left half its buffer's tip, with room for the right one's units after its own, the
        // buffer's granules are the top of its second word.
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_indexed(M::T3, M::T5, M::T0);
        self.asm.tbz(M::T3, abi::STRING_TIP_BIT, other);
        self.asm.lsr_imm(M::T3, M::T3, 48);
        self.asm.lsl_imm(M::T3, M::T3, 3);
        self.asm.cmp_w(M::T3, M::T4);
        self.asm.b_cond(Cond::Lo, other);
        // A view of the buffer from its start, of the join's length, that is its tip now.
        self.take_string_cell(abi::STRING_HEAD_GRANULES + 1, miss);
        self.asm.lsl_imm(M::T3, M::T4, 32);
        self.asm
            .orr_imm(M::T3, M::T3, 1)
            .expect("one, a bitmask immediate");
        self.asm.str(M::T3, M::T5, 0);
        // The second word, the buffer's granules, then the view's kind and flags below them, put
        // together as its top half, immediates both machines take.
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_indexed(M::T3, M::T3, M::T0);
        self.asm.lsr_imm(M::T3, M::T3, 48);
        self.asm.lsl_imm(M::T3, M::T3, 16);
        self.asm
            .orr_imm(M::T3, M::T3, abi::STRING_TIP_VIEW_WORD >> 32 & 0xff)
            .expect("the kind, an immediate");
        self.asm
            .orr_imm(M::T3, M::T3, abi::STRING_TIP_VIEW_WORD >> 32 & 0xff00)
            .expect("the flags, an immediate");
        self.asm.lsl_imm(M::T3, M::T3, 32);
        self.asm.str(M::T3, M::T5, 8);
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T3, M::T3, M::T0);
        self.asm.str(M::T3, M::T5, 16);
        // The buffer, the view's parent from its start, a view's own parent, or the left half.
        let (own, parent) = (self.asm.label(), self.asm.label());
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_indexed(M::T3, M::T3, M::T0);
        self.asm.lsr_imm(M::T3, M::T3, 32);
        self.asm
            .and_imm_w(M::T3, M::T3, 0xff)
            .expect("a byte, a bitmask immediate");
        self.asm
            .cmp_imm_w(M::T3, (abi::STRING_TIP_VIEW_WORD >> 32 & 0xff) as u32);
        self.asm.b_cond(Cond::Ne, own);
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRINGS);
        self.asm
            .add_uxtw(M::T3, M::T3, M::T0, contract::HANDLE_SHIFT);
        self.asm
            .ldr_w(M::T3, M::T3, 8 * abi::STRING_HEAD_GRANULES as i32);
        self.asm.b(parent);
        self.asm.bind(own);
        self.asm.mov_w(M::T3, M::T0);
        self.asm.bind(parent);
        self.asm
            .str(M::T3, M::T5, 8 * abi::STRING_HEAD_GRANULES as i32);
        // The left half no longer the tip, its flags one-byte alone.
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRINGS);
        self.asm
            .add_uxtw(M::T3, M::T3, M::T0, contract::HANDLE_SHIFT);
        self.asm.movz(M::T5, 1, 0);
        self.asm.strb(M::T5, M::T3, 13);
        // The right half's units after the left's.
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T5, M::T3, M::T0);
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T3, M::T3, M::T0);
        self.asm.add_uxtw(M::T5, M::T5, M::T3, 0);
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T0, M::T3, M::T1);
        if unit {
            self.asm.ldrb(M::T3, M::T0, 0);
            self.asm.strb(M::T3, M::T5, 0);
        } else {
            self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_LENGTHS);
            self.asm.ldr_w_granule(M::T4, M::T3, M::T1);
            self.copy_bytes(M::T0, M::T5, M::T4, M::T3);
        }
        self.tag_string(M::T2, M::T3);
        self.asm.b(done);

        // Long, a rope, flagged a byte a unit where both halves are.
        self.asm.bind(rope);
        self.asm.load32(M::T3, abi::MAX_STRING_LENGTH);
        self.asm.cmp_w(M::T4, M::T3);
        self.asm.b_cond(Cond::Hi, miss);
        let granules = abi::STRING_HEAD_GRANULES + 1;
        self.take_string_cell(granules, miss);
        self.asm.lsl_imm(M::T3, M::T4, 32);
        self.asm
            .orr_imm(M::T3, M::T3, 1)
            .expect("one, a bitmask immediate");
        self.asm.str(M::T3, M::T5, 0);
        self.asm.lsl_imm(M::T3, M::T1, 32);
        self.asm.orr(M::T3, M::T3, M::T0);
        self.asm
            .str(M::T3, M::T5, 8 * abi::STRING_HEAD_GRANULES as i32);
        self.asm.zero(M::T3);
        self.asm.str(M::T3, M::T5, 16);
        self.asm.ldr(M::T3, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_indexed(M::T0, M::T3, M::T0);
        self.asm.ldr_indexed(M::T1, M::T3, M::T1);
        self.asm.lsr_imm(M::T0, M::T0, abi::STRING_ONE_BYTE_BIT);
        self.asm.lsr_imm(M::T1, M::T1, abi::STRING_ONE_BYTE_BIT);
        self.asm.and_w(M::T0, M::T0, M::T1);
        self.asm
            .and_imm_w(M::T0, M::T0, 1)
            .expect("one, a bitmask immediate");
        self.asm.lsl_imm(M::T0, M::T0, abi::STRING_ONE_BYTE_BIT);
        self.asm.load64(M::T1, abi::STRING_ROPE_WORD);
        self.asm.orr(M::T0, M::T0, M::T1);
        self.asm.str(M::T0, M::T5, 8);
        self.tag_string(M::T2, M::T3);
        self.asm.b(done);
        // An empty half, the other.
        self.asm.bind(first);
        self.tag_string(M::T0, M::T3);
        self.asm.b(done);
        self.asm.bind(second);
        self.tag_string(M::T1, M::T3);
        self.asm.b(done);
        self.asm.bind(miss);
        done
    }

    /// The right half written onto the loop's own left string, in its buffer.
    pub(super) fn join_onto_own(
        &mut self,
        left: NodeId,
        right: NodeId,
        owned: NodeId,
        unit: bool,
        done: Label,
    ) {
        let general = self.asm.label();
        let held = self.read(left, M::T0);
        let mine = self.read(owned, M::T1);
        self.asm.cmp(held, mine);
        self.asm.b_cond(Cond::Ne, general);
        self.asm.mov_w(M::T0, held);
        let held = self.read(right, M::T1);
        self.asm.mov_w(M::T1, held);
        // The left half the tip of its buffer, a byte a unit, its room in bytes in `T5`.
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_HASHES);
        self.asm.ldr_indexed(M::T5, M::T5, M::T0);
        self.asm.tbz(M::T5, abi::STRING_TIP_BIT, general);
        self.asm.tbz(M::T5, abi::STRING_ONE_BYTE_BIT, general);
        self.asm.lsr_imm(M::T5, M::T5, 48);
        self.asm.lsl_imm(M::T5, M::T5, 3);
        // The lengths, the left half's in `T2`, the right half's in `T3`, the join's in `T4`.
        self.asm.ldr(M::T4, M::JS_WORLD, World::STRING_LENGTHS);
        self.asm.ldr_w_granule(M::T2, M::T4, M::T0);
        if unit {
            self.asm.movz(M::T3, 1, 0);
        } else {
            self.asm.ldr_w_granule(M::T3, M::T4, M::T1);
            self.asm.cbz_w(M::T3, general);
        }
        self.asm.add_w(M::T4, M::T2, M::T3);
        self.asm.cmp_w(M::T5, M::T4);
        self.asm.b_cond(Cond::Lo, general);
        // A right half of more than one unit, flat, a byte a unit. One unit is one by its op.
        if !unit {
            self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_HASHES);
            self.asm.ldr_indexed(M::T5, M::T5, M::T1);
            self.asm.tbz(M::T5, abi::STRING_ONE_BYTE_BIT, general);
            self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_UNITS);
            self.asm.ldr_indexed(M::T5, M::T5, M::T1);
            self.asm.cmp_imm(M::T5, 0);
            self.asm.b_cond(Cond::Eq, general);
        }
        // The join's length in the left half's header, the word after its kind.
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRINGS);
        self.asm
            .add_uxtw(M::T5, M::T5, M::T0, contract::HANDLE_SHIFT);
        self.asm.str_w(M::T4, M::T5, 4);
        // The right half's units after the left half's.
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRING_UNITS);
        self.asm.ldr_indexed(M::T4, M::T5, M::T0);
        self.asm.add_uxtw(M::T4, M::T4, M::T2, 0);
        self.asm.ldr_indexed(M::T1, M::T5, M::T1);
        if unit {
            self.asm.ldrb(M::T5, M::T1, 0);
            self.asm.strb(M::T5, M::T4, 0);
        } else {
            self.copy_bytes(M::T1, M::T4, M::T3, M::T5);
        }
        self.tag_string(M::T0, M::T5);
        self.asm.b(done);
        self.asm.bind(general);
    }

    /// The record at `T4` has the layout `shape`, or the node leaves by `out`.
    ///
    /// Nothing where the layout is known ([`Graph::known_plain`]). `T1` and `T2` are used.
    pub(super) fn layout_or(&mut self, id: NodeId, shape: u32, out: Label) {
        if self.graph.known_plain.contains_key(&id) {
            return;
        }
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.load32(M::T2, shape);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, out);
    }

    /// No prototype has an element, or to `out` (`World::NO_ELEMENTS`).
    ///
    /// Not asked where the body depends on it ([`Graph::no_elements`]). `T1` is used.
    ///
    /// [`Graph::no_elements`]: crate::opt::graph::Graph::no_elements
    pub(super) fn no_elements_or(&mut self, out: Label) {
        if !self.graph.no_elements {
            self.asm.ldr_w(M::T1, M::JS_WORLD, World::NO_ELEMENTS);
            self.asm.cbz_w(M::T1, out);
        }
    }

    /// A string cell of `granules` from the strings' hole, or `miss` before anything is taken.
    ///
    /// Its handle in `T2`, its address in `T5`. `T3` is used.
    pub(super) fn take_string_cell(&mut self, granules: u32, miss: Label) {
        debug_assert!(
            granules == contract::STRING_WINDOW_GRANULES,
            "a rope's or a view's cell"
        );
        // From the window the engine makes them in now (`World::ropes`), its own, or zero.
        self.asm.ldr(M::T5, M::JS_WORLD, World::ROPES);
        self.asm.ldr_w(M::T2, M::T5, contract::OBJECT_CURSOR);
        self.asm.ldr_w(M::T3, M::T5, contract::OBJECT_LIMIT);
        self.asm.sub_w(M::T3, M::T3, M::T2);
        self.asm.cmp_imm_w(M::T3, granules);
        self.asm.b_cond(Cond::Lo, miss);
        self.asm.add_imm_w(M::T3, M::T2, granules);
        self.asm.str_w(M::T3, M::T5, contract::OBJECT_CURSOR);
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRINGS);
        self.asm
            .add_uxtw(M::T5, M::T5, M::T2, contract::HANDLE_SHIFT);
    }

    /// A narrow string cell for a join below [`abi::ROPE_THRESHOLD`], length in `T4`.
    ///
    /// Its handle in `T2`, its units at `payload`. `T3` and `T4` are used up.
    pub(super) fn new_narrow_string_short(&mut self, payload: Reg, miss: Label) {
        debug_assert!(payload == M::T5, "the cell's address is taken in T5");
        let most = abi::STRING_HEAD_GRANULES + (abi::ROPE_THRESHOLD - 1).div_ceil(8);
        self.asm.ldr(M::T5, M::JS_WORLD, World::STRINGS);
        self.asm.ldr_w(M::T2, M::T5, contract::OBJECT_CURSOR);
        self.asm.ldr_w(M::T3, M::T5, contract::OBJECT_LIMIT);
        self.asm.sub_w(M::T3, M::T3, M::T2);
        self.asm.cmp_imm_w(M::T3, most);
        self.asm.b_cond(Cond::Lo, miss);
        // This one's granules, the header's and the units' rounded up.
        self.asm
            .add_imm_w(M::T3, M::T4, 8 * abi::STRING_HEAD_GRANULES + 7);
        self.asm.lsr_imm_w(M::T3, M::T3, 3);
        self.asm.add_w(M::T3, M::T2, M::T3);
        self.asm.str_w(M::T3, M::T5, contract::OBJECT_CURSOR);
        self.asm
            .add_uxtw(M::T5, M::T5, M::T2, contract::HANDLE_SHIFT);
        self.narrow_head(M::T4, M::T3);
    }

    /// A narrow string cell of the length in `len`, or `miss` without room.
    ///
    /// Its handle in `T1`, its units at `T0`. `T2` and `T4` are used.
    pub(super) fn new_narrow_string(&mut self, len: Reg, miss: Label) {
        debug_assert!(
            ![M::T0, M::T1, M::T2, M::T4].contains(&len),
            "the length is kept"
        );
        self.asm.ldr(M::T4, M::JS_WORLD, World::STRINGS);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_CURSOR);
        self.asm
            .add_imm_w(M::T0, len, 8 * abi::STRING_HEAD_GRANULES + 7);
        self.asm.lsr_imm_w(M::T0, M::T0, 3);
        self.asm.add_w(M::T0, M::T1, M::T0);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_LIMIT);
        self.asm.cmp_w(M::T0, M::T2);
        self.asm.b_cond(Cond::Hi, miss);
        self.asm.str_w(M::T0, M::T4, contract::OBJECT_CURSOR);
        self.asm
            .add_uxtw(M::T4, M::T4, M::T1, contract::HANDLE_SHIFT);
        // The header at `T4`, the payload's address into `T0`.
        self.asm.add_imm_w(M::T0, len, 7);
        self.asm.lsr_imm_w(M::T0, M::T0, 3);
        self.asm.lsl_imm(M::T2, len, 32);
        self.asm.orr(M::T2, M::T2, M::T0);
        self.asm.str(M::T2, M::T4, 0);
        self.asm.add_shifted(M::T2, M::T4, M::T0, 3);
        self.asm.zero(M::T0);
        self.asm.str(M::T0, M::T2, 16);
        self.asm.load64(M::T0, abi::STRING_NARROW_WORD);
        self.asm.str(M::T0, M::T4, 8);
        self.asm
            .add_imm(M::T0, M::T4, 8 * abi::STRING_HEAD_GRANULES);
        self.asm.str(M::T0, M::T4, 16);
    }

    /// A narrow string's header at `T5`, its last granule zeroed. `len` and `scratch` are used up.
    pub(super) fn narrow_head(&mut self, len: Reg, scratch: Reg) {
        // The payload's granules, and above them the length.
        self.asm.add_imm_w(scratch, len, 7);
        self.asm.lsr_imm_w(scratch, scratch, 3);
        self.asm.lsl_imm(len, len, 32);
        self.asm.orr(len, len, scratch);
        self.asm.str(len, M::T5, 0);
        self.asm.add_shifted(scratch, M::T5, scratch, 3);
        self.asm.zero(len);
        self.asm.str(len, scratch, 16);
        self.asm.load64(scratch, abi::STRING_NARROW_WORD);
        self.asm.str(scratch, M::T5, 8);
        // The units word, where they go, which is where `T5` is left.
        self.asm
            .add_imm(M::T5, M::T5, 8 * abi::STRING_HEAD_GRANULES);
        self.asm
            .str(M::T5, M::T5, 16 - 8 * abi::STRING_HEAD_GRANULES as i32);
    }

    /// `count` bytes copied from `from` to `to`, eight at a time with an overlapping tail.
    ///
    /// Never a byte read or written past either end.
    pub(super) fn copy_bytes(&mut self, from: Reg, to: Reg, count: Reg, data: Reg) {
        let (words, small, under_four, under_two, copied) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.cmp_imm_w(count, 8);
        self.asm.b_cond(Cond::Lo, small);
        self.asm.bind(words);
        self.asm.ldr(data, from, 0);
        self.asm.str(data, to, 0);
        self.asm.add_imm(from, from, 8);
        self.asm.add_imm(to, to, 8);
        self.asm.sub_imm_w(count, count, 8);
        self.asm.cmp_imm_w(count, 8);
        self.asm.b_cond(Cond::Hs, words);
        self.asm.add_uxtw(from, from, count, 0);
        self.asm.add_uxtw(to, to, count, 0);
        self.asm.ldr(data, from, -8);
        self.asm.str(data, to, -8);
        self.asm.b(copied);
        self.asm.bind(small);
        self.asm.tbz(count, 2, under_four);
        self.asm.ldr_w(data, from, 0);
        self.asm.str_w(data, to, 0);
        self.asm.add_uxtw(from, from, count, 0);
        self.asm.add_uxtw(to, to, count, 0);
        self.asm.ldr_w(data, from, -4);
        self.asm.str_w(data, to, -4);
        self.asm.b(copied);
        self.asm.bind(under_four);
        self.asm.tbz(count, 1, under_two);
        self.asm.ldrh(data, from, 0);
        self.asm.strh(data, to, 0);
        self.asm.add_uxtw(from, from, count, 0);
        self.asm.add_uxtw(to, to, count, 0);
        self.asm.ldrh(data, from, -2);
        self.asm.strh(data, to, -2);
        self.asm.b(copied);
        self.asm.bind(under_two);
        self.asm.cbz_w(count, copied);
        self.asm.ldrb(data, from, 0);
        self.asm.strb(data, to, 0);
        self.asm.add_imm(from, from, 1);
        self.asm.add_imm(to, to, 1);
        self.asm.bind(copied);
    }

    /// The string of the handle in `id` into `RET`, tagged.
    pub(super) fn tag_string(&mut self, id: Reg, scratch: Reg) {
        debug_assert!(id != scratch, "the handle is read after the tag is made");
        self.asm
            .movz(scratch, (contract::TAG_STRING >> 48) as u16, 48);
        self.asm.orr(M::RET, scratch, id);
    }

    /// `left instanceof right` out of the engine's table ([`RuntimeCall::InstanceOfSite`]).
    ///
    /// The record for this pair answers while its layout, generation and `prototype` still hold.
    pub(super) fn instance_of_from_table(
        &mut self,
        left: NodeId,
        right: NodeId,
        cases: Option<crate::opt::graph::InstanceCases>,
    ) -> Result<Label, String> {
        let (miss, done, object, layout) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        if let Some(cases) = cases {
            self.instance_of_known(left, right, &cases, done);
        }
        // The left side's layout into `T0`, or the none a primitive is keyed by.
        let held = self.read(left, M::T1);
        if held != M::T1 {
            self.asm.mov(M::T1, held);
        }
        self.asm.asr_imm(M::T0, M::T1, 48);
        self.cmp_tag(M::T0, TAG_OBJECT);
        self.asm.b_cond(Cond::Eq, object);
        self.asm.load32(M::T0, contract::NONE_ID);
        self.asm.b(layout);
        self.asm.bind(object);
        self.object_address(M::T1, M::T4);
        self.asm.ldr_w(M::T0, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.bind(layout);
        // The right side, an object, into `T5`, and where it is into `T4`.
        let held = self.read(right, M::T5);
        if held != M::T5 {
            self.asm.mov(M::T5, held);
        }
        self.asm.asr_imm(M::T1, M::T5, 48);
        self.cmp_tag(M::T1, TAG_OBJECT);
        self.asm.b_cond(Cond::Ne, miss);
        self.object_address(M::T5, M::T4);
        // The record, thirty-two bits of each product, as the engine computes them.
        self.asm.mov_w(M::T1, M::T5);
        self.asm.load32(M::T2, contract::INSTANCE_HASH_RIGHT);
        self.asm.mul_w(M::T1, M::T1, M::T2);
        self.asm.load32(M::T2, contract::INSTANCE_HASH_LAYOUT);
        self.asm.mul_w(M::T2, M::T0, M::T2);
        self.asm.eor_w(M::T1, M::T1, M::T2);
        self.asm.lsr_imm(M::T1, M::T1, contract::INSTANCE_SHIFT);
        self.asm
            .and_imm_w(M::T1, M::T1, (contract::INSTANCES - 1) as u32)
            .ok_or("the instanceof table's mask")?;
        self.asm.load32(M::T2, contract::INSTANCE_SIZE as u32);
        self.asm.load64(M::T3, self.runtime.instances as u64);
        self.asm.umaddl(M::T3, M::T1, M::T2, M::T3);
        // About this pair, and still true.
        self.asm
            .ldr_w(M::T1, M::T3, contract::INSTANCE_RIGHT as i32);
        self.asm.cmp_w(M::T1, M::T5);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm
            .ldr_w(M::T1, M::T3, contract::INSTANCE_LAYOUT as i32);
        self.asm.cmp_w(M::T1, M::T0);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm
            .ldr_w(M::T1, M::T3, contract::INSTANCE_RIGHT_SHAPE as i32);
        self.asm.ldr_w(M::T2, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm
            .ldr_w(M::T1, M::T3, contract::INSTANCE_GENERATION as i32);
        self.asm.ldr_w(M::T2, M::JS_WORLD, World::PROTOS);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, miss);
        self.asm
            .ldr_w(M::T1, M::T3, contract::INSTANCE_PROTOTYPE_SLOT as i32);
        self.slot_numbered(M::T4, M::T1, M::T2, miss);
        self.asm
            .ldr_w(M::T1, M::T3, contract::INSTANCE_PROTOTYPE as i32);
        self.asm.movz(M::T0, (TAG_OBJECT >> 48) as u16, 48);
        self.asm.orr(M::T1, M::T1, M::T0);
        self.asm.cmp(M::T2, M::T1);
        self.asm.b_cond(Cond::Ne, miss);
        // The answer, a byte, boxed.
        self.asm
            .ldrb(M::T1, M::T3, contract::INSTANCE_ANSWER as i32);
        self.asm.load64(M::T2, FALSE);
        self.asm.orr(M::RET, M::T2, M::T1);
        self.asm.b(done);
        self.asm.bind(miss);
        Ok(done)
    }

    /// `left instanceof C` of a constant `C` by the left side's layout ([`InstanceCases`]).
    ///
    /// `C`'s layout and `prototype` checked, else the table answers.
    ///
    /// [`InstanceCases`]: crate::opt::graph::InstanceCases
    pub(super) fn instance_of_known(
        &mut self,
        left: NodeId,
        right: NodeId,
        cases: &crate::opt::graph::InstanceCases,
        done: Label,
    ) {
        let (table, yes, no) = (self.asm.label(), self.asm.label(), self.asm.label());
        // The constant's record, its layout and its `prototype` as they were. Then the left side's
        // layout, or the primitive's case.
        let held = self.read(right, M::T5);
        self.object_address(held, M::T4);
        self.asm.ldr_w(M::T1, M::T4, contract::OBJECT_SHAPE as i32);
        self.asm.load32(M::T2, cases.right_shape);
        self.asm.cmp_w(M::T1, M::T2);
        self.asm.b_cond(Cond::Ne, table);
        self.field(M::T4, cases.prototype_slot, cases.capacity, M::T2);
        self.asm
            .load64(M::T1, TAG_OBJECT | u64::from(cases.prototype));
        self.asm.cmp(M::T2, M::T1);
        self.asm.b_cond(Cond::Ne, table);
        let held = self.read(left, M::T1);
        if held != M::T1 {
            self.asm.mov(M::T1, held);
        }
        self.instance_case(M::T1, cases, yes, no, table);
        self.asm.bind(yes);
        self.asm.load64(M::RET, TRUE);
        self.asm.b(done);
        self.asm.bind(no);
        self.asm.load64(M::RET, FALSE);
        self.asm.b(done);
        self.asm.bind(table);
    }

    /// The case of `cases` the value in `left` is. Uses `T0`, `T2` and `T4`.
    pub(super) fn instance_case(
        &mut self,
        left: Reg,
        cases: &crate::opt::graph::InstanceCases,
        yes: Label,
        no: Label,
        other: Label,
    ) {
        let case = |at: usize| (cases.layouts[at], cases.answers >> at & 1 != 0);
        let primitive = (0..4)
            .map(case)
            .find(|&(layout, _)| layout == crate::opt::graph::INSTANCE_PRIMITIVE);
        self.asm.asr_imm(M::T0, left, 48);
        self.cmp_tag(M::T0, TAG_OBJECT);
        match primitive {
            // Equal where it is an object, a primitive's way is taken on the flags as they are.
            Some((_, false)) => self.asm.b_cond(Cond::Ne, no),
            None => self.asm.b_cond(Cond::Ne, other),
            Some((_, true)) => {
                let object = self.asm.label();
                self.asm.b_cond(Cond::Eq, object);
                // The flags of a case found, for a test that answers by them
                // ([`Lowering::instance_test`]).
                self.asm.cmp_w(M::T0, M::T0);
                self.asm.b(yes);
                self.asm.bind(object);
            }
        }
        self.object_address(left, M::T4);
        self.asm.ldr_w(M::T0, M::T4, contract::OBJECT_SHAPE as i32);
        for (layout, answer) in (0..4).map(case) {
            if layout == u32::MAX || layout == crate::opt::graph::INSTANCE_PRIMITIVE {
                continue;
            }
            if M::compare_immediate(layout) {
                self.asm.cmp_imm_w(M::T0, layout);
            } else {
                self.asm.load32(M::T2, layout);
                self.asm.cmp_w(M::T0, M::T2);
            }
            self.asm.b_cond(Cond::Eq, if answer { yes } else { no });
        }
        self.asm.b(other);
    }

    /// [`Op::ReferenceEqual`] as a test, the same word or both nullish.
    ///
    /// A side known not nullish makes it one compare.
    pub(super) fn reference_equal_test(&mut self, node: NodeId) -> Result<Test, String> {
        let (left, right) = (self.input(node, 0)?, self.input(node, 1)?);
        let types = [self.graph.node(left).ty, self.graph.node(right).ty];
        let a = self.read(left, M::T0);
        let b = self.read(right, M::T1);
        self.reference_equal_flags(node, a, b, types)?;
        Ok(Test::Flags(Cond::Eq))
    }

    /// [`Op::TextOrReferenceEqual`] as a test, the flags equal where the two are.
    ///
    /// Two strings as `===` compares them, the same word or by content, a string beside `null` or
    /// `undefined` unequal, anything else as [`Op::ReferenceEqual`] has it. A string beside any
    /// other value leaves.
    pub(super) fn text_or_reference_equal_test(&mut self, node: NodeId) -> Result<Test, String> {
        let (left, right) = (self.input(node, 0)?, self.input(node, 1)?);
        let types = [self.graph.node(left).ty, self.graph.node(right).ty];
        let a = self.read(left, M::T0);
        let b = self.read(right, M::T1);
        let out = self.exit(node)?;
        let (references, beside, differ, back, done) = (
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
            self.asm.label(),
        );
        self.asm.asr_imm(M::T2, a, 48);
        self.cmp_tag(M::T2, contract::TAG_STRING);
        self.asm.b_cond(Cond::Ne, references);
        self.asm.asr_imm(M::T2, b, 48);
        self.cmp_tag(M::T2, contract::TAG_STRING);
        self.asm.mov(M::T4, b);
        self.asm.b_cond(Cond::Ne, beside);
        self.asm.cmp(a, b);
        self.asm.b_cond(Cond::Ne, differ);
        self.asm.b(done);
        // The content compare comes back with `Ne` where equal, made `Eq` here.
        self.asm.bind(back);
        self.asm.cset_w(M::T2, Cond::Ne);
        self.asm.cmp_imm_w(M::T2, 1);
        self.asm.b(done);
        self.colds.push((
            Cold::StrictEqual {
                differ,
                back,
                a,
                b,
                content: true,
                same_value: false,
            },
            self.at,
        ));
        // A side not a string beside one, unequal where it is nullish, `null` the word after
        // `undefined`, made unequal by the world's address, never zero.
        self.asm.bind(beside);
        self.asm.load64(M::T3, UNDEFINED);
        self.asm.sub(M::T2, M::T4, M::T3);
        self.asm.cmp_imm(M::T2, 1);
        self.asm.b_cond(Cond::Hi, out);
        self.asm.cmp_imm(M::JS_WORLD, 0);
        self.asm.b(done);
        self.asm.bind(references);
        self.asm.asr_imm(M::T2, b, 48);
        self.cmp_tag(M::T2, contract::TAG_STRING);
        self.asm.mov(M::T4, a);
        self.asm.b_cond(Cond::Eq, beside);
        self.reference_equal_flags(node, a, b, types)?;
        self.asm.bind(done);
        Ok(Test::Flags(Cond::Eq))
    }

    /// [`Op::ReferenceEqual`]'s compare of `a` and `b`, the flags equal where they are, or the
    /// body leaves.
    pub(super) fn reference_equal_flags(
        &mut self,
        node: NodeId,
        a: Reg,
        b: Reg,
        types: [Type; 2],
    ) -> Result<(), String> {
        let known = |ty: Type| matches!(ty, Type::Object | Type::Undefined | Type::Null);
        let both_nullish = types.iter().all(|&ty| ty != Type::Object);
        // Two objects, what such a site mostly meets, are equal where they are one. Their tags
        // first, one compare, and the nullish and every other case only past them.
        let done = self.asm.label();
        let objects_first = types.iter().any(|&ty| !known(ty))
            && types
                .iter()
                .all(|&ty| !matches!(ty, Type::Undefined | Type::Null));
        if objects_first {
            let rest = self.asm.label();
            for (held, ty) in [(a, types[0]), (b, types[1])] {
                if ty == Type::Object {
                    continue;
                }
                self.asm.asr_imm(M::T2, held, 48);
                self.cmp_tag(M::T2, TAG_OBJECT);
                self.asm.b_cond(Cond::Ne, rest);
            }
            self.asm.cmp(a, b);
            self.asm.b(done);
            self.asm.bind(rest);
        }
        if both_nullish || !types.iter().all(|&ty| known(ty)) {
            self.asm.load64(M::T3, UNDEFINED);
        }
        // Each side an object or nullish, or the body leaves, `null` is the word after `undefined`.
        for (held, ty) in [(a, types[0]), (b, types[1])] {
            if known(ty) {
                continue;
            }
            let out = self.exit(node)?;
            let fine = self.asm.label();
            self.asm.sub(M::T2, held, M::T3);
            self.asm.cmp_imm(M::T2, 1);
            self.asm.b_cond(Cond::Ls, fine);
            self.asm.asr_imm(M::T2, held, 48);
            self.cmp_tag(M::T2, TAG_OBJECT);
            self.asm.b_cond(Cond::Ne, out);
            self.asm.bind(fine);
        }
        self.asm.cmp(a, b);
        if !both_nullish {
            self.asm.bind(done);
            return Ok(());
        }
        // Two words unequal are loosely equal where both are nullish, then the flags made equal.
        let (yes, no) = (self.asm.label(), self.asm.label());
        self.asm.b_cond(Cond::Eq, yes);
        for held in [a, b] {
            self.asm.sub(M::T2, held, M::T3);
            self.asm.cmp_imm(M::T2, 1);
            self.asm.b_cond(Cond::Hi, no);
        }
        self.asm.cmp(a, a);
        self.asm.b(yes);
        self.asm.bind(no);
        self.asm.cmp_imm(M::JS_WORLD, 0);
        self.asm.bind(yes);
        self.asm.bind(done);
        Ok(())
    }

    /// [`Op::InstanceIs`] taken in by its reader, the flags equal for an instance.
    pub(super) fn instance_test(&mut self, node: NodeId, known: u16) -> Result<Test, String> {
        let cases = known
            .checked_sub(1)
            .and_then(|at| self.graph.instance_cases.get(usize::from(at)).copied());
        let cases = cases.ok_or("an `instanceof` answered in place with no cases")?;
        let left = self.read(self.input(node, 0)?, M::T1);
        let out = self.exit(node)?;
        let (yes, no) = (self.asm.label(), self.asm.label());
        self.instance_case(left, &cases, yes, no, out);
        self.asm.bind(no);
        self.asm.cmp_imm(M::JS_WORLD, 0);
        self.asm.bind(yes);
        Ok(Test::Flags(Cond::Eq))
    }
}

/// How many bytes a `DataView` element of this window kind is.
pub(super) const fn raw_width(kind: u8) -> u32 {
    match kind {
        0..=2 => 1,
        3 | 4 => 2,
        5..=7 => 4,
        _ => 8,
    }
}

/// The reciprocal of a power of two where normal, making division exact multiplication.
pub(super) fn exact_reciprocal(divisor: f64) -> Option<f64> {
    let bits = divisor.to_bits();
    let exponent = (bits >> 52) & 0x7ff;
    (bits & ((1 << 52) - 1) == 0 && (1..=2045).contains(&exponent)).then_some(1.0 / divisor)
}

#[cfg(test)]
mod tests {

    use super::*;
    use crate::opt::graph::ARGUMENTS_MOST;

    /// The machine the tests run on. x86-64's lowering runs the same tests built for it.
    #[cfg(target_arch = "aarch64")]
    type Host = crate::native::machine_arm64::Arm64;
    #[cfg(target_arch = "x86_64")]
    type Host = crate::native::machine_x64::X64;

    /// How many kinds of runtime call there are, [`ordinal`] numbers them, every one.
    const KINDS: usize = 136;

    #[test]
    fn every_pair_of_saves_starts_on_sixteen_bytes() {
        for ints in 0..12 {
            for floats in 0..10 {
                let (ints_at, floats_at) = save_offsets(ints, floats);
                let mut words: Vec<i32> = ints_at.iter().chain(&floats_at).copied().collect();
                words.sort_unstable();
                let expected: Vec<i32> =
                    (1..=(ints + floats) as i32).rev().map(|k| -8 * k).collect();
                assert_eq!(
                    words, expected,
                    "{ints} and {floats} saves fill the words under the frame pointer"
                );
                // As the prologue and the epilogue take them.
                for list in [&ints_at, &floats_at] {
                    for pair in list.chunks(2) {
                        if let [high, low] = *pair {
                            assert_eq!(
                                high,
                                low + 8,
                                "{ints} and {floats} saves, a pair in adjacent words"
                            );
                            assert_eq!(low % 16, 0, "{ints} and {floats} saves, a pair at {low}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn op_ranges_cover_keyed_cold_paths_without_changing_native_bytes() {
        for (op, count) in [
            (
                Op::LoadKeyed {
                    table: 0,
                    code: 0,
                    at: 0,
                    receiver: false,
                    holes: u32::MAX,
                    plain: u32::MAX,
                },
                2,
            ),
            (
                Op::StoreKeyed {
                    table: 0,
                    code: 0,
                    at: 0,
                    holes: u32::MAX,
                },
                3,
            ),
        ] {
            let mut graph = Graph {
                parameters: count,
                locals: count,
                ..Graph::default()
            };
            let block = graph.block(0);
            let argc = graph.add(Op::ArgumentCount, Vec::new(), Repr::Int32, Type::Int32, 0);
            let mut nodes: Vec<_> = (0..count)
                .map(|i| graph.add(Op::Parameter(i), vec![argc], Repr::Tagged, Type::Any, 0))
                .collect();
            let repr = if count == 3 { Repr::None } else { Repr::Tagged };
            let made = graph.add(op, nodes.clone(), repr, Type::Any, 0);
            let answer = graph.add(
                Op::Constant(UNDEFINED),
                Vec::new(),
                Repr::Tagged,
                Type::Any,
                0,
            );
            nodes.extend([made, answer]);
            nodes.insert(0, argc);
            graph.at_mut(block).nodes = nodes;
            graph.at_mut(block).end = End::Return(answer);
            let owners = crate::opt::ownership::of(&graph);
            let plain = lower_recording::<Host>(
                &graph,
                &Runtime::default(),
                true,
                owners.clone(),
                false,
                false,
            )
            .unwrap();
            let mapped =
                lower_recording::<Host>(&graph, &Runtime::default(), true, owners, true, false)
                    .unwrap();
            assert_eq!(plain.bytes, mapped.bytes);
            assert!(plain.op_ranges.is_empty(), "{:?}", plain.op_ranges);
            assert!(
                mapped
                    .op_ranges
                    .iter()
                    .any(|r| r.2 == "op (cold) key's twin")
            );
            assert!(mapped.op_ranges.iter().any(|r| r.2 == "op (prologue)"));
            if count == 2 {
                assert!(
                    mapped
                        .op_ranges
                        .iter()
                        .any(|r| r.2 == "op (cold) table answer")
                );
                assert!(
                    mapped
                        .op_ranges
                        .iter()
                        .any(|r| r.2 == "op (cold) engine read")
                );
            }
            assert!(
                mapped
                    .op_ranges
                    .iter()
                    .all(|&(from, to, _)| from <= to && to as usize <= mapped.bytes.len())
            );
        }
    }

    /// Every runtime call kind by its own number, by a match with no catch-all.
    ///
    /// A new kind fails [`every_runtime_call_at_its_most_inputs_is_lowered`] until [`every_kind`]
    /// has it.
    fn ordinal(call: RuntimeCall) -> usize {
        match call {
            RuntimeCall::Throw { .. } => 0,
            RuntimeCall::SuperConstructor => 1,
            RuntimeCall::ThisFor { .. } => 2,
            RuntimeCall::ObjectFor { .. } => 3,
            RuntimeCall::FieldInitializers => 4,
            RuntimeCall::GetGlobal { .. } => 5,
            RuntimeCall::SetGlobal { .. } => 6,
            RuntimeCall::GetPrivate { .. } => 7,
            RuntimeCall::SetPrivate { .. } => 8,
            RuntimeCall::DefinePrivate { .. } => 9,
            RuntimeCall::OpenIterator => 10,
            RuntimeCall::OpenAsyncIterator => 11,
            RuntimeCall::NextForAwait => 12,
            RuntimeCall::AsyncClose { .. } => 13,
            RuntimeCall::AsyncCloseCheck => 14,
            RuntimeCall::IteratorStep => 15,
            RuntimeCall::IteratorNext => 16,
            RuntimeCall::IteratorSkip => 17,
            RuntimeCall::IteratorClose { .. } => 18,
            RuntimeCall::Concat { .. } => 19,
            RuntimeCall::JoinStrings { .. } => 20,
            RuntimeCall::StringSearch { .. } => 21,
            RuntimeCall::StringSlice { .. } => 22,
            RuntimeCall::NewRegExp { .. } => 23,
            RuntimeCall::MakeRegExp { .. } => 24,
            RuntimeCall::StringMatch { .. } => 25,
            RuntimeCall::PromiseThen => 26,
            RuntimeCall::PromiseCatch => 27,
            RuntimeCall::PromiseResolve => 28,
            RuntimeCall::ForInStart => 29,
            RuntimeCall::ForInNext => 30,
            RuntimeCall::DeleteProp { .. } => 31,
            RuntimeCall::DeleteElem { .. } => 32,
            RuntimeCall::SuperBase => 33,
            RuntimeCall::Home => 34,
            RuntimeCall::GetSuper { .. } => 35,
            RuntimeCall::TemplateObject { .. } => 36,
            RuntimeCall::SetHome => 37,
            RuntimeCall::AppendSpread { .. } => 38,
            RuntimeCall::ObjectSpread => 39,
            RuntimeCall::Initialized { .. } => 40,
            RuntimeCall::Binary { .. } => 41,
            RuntimeCall::Compare { .. } => 42,
            RuntimeCall::InstanceOfSite { .. } => 43,
            RuntimeCall::ResumeCheck => 44,
            RuntimeCall::DelegateCall => 45,
            RuntimeCall::DelegateResult { .. } => 46,
            RuntimeCall::DelegateResume => 47,
            RuntimeCall::TableGet => 48,
            RuntimeCall::TableHas { .. } => 49,
            RuntimeCall::NumberToString => 50,
            RuntimeCall::ObjectOf => 51,
            RuntimeCall::TableStep { .. } => 52,
            RuntimeCall::TableSet { .. } => 53,
            RuntimeCall::NewCollection { .. } => 54,
            RuntimeCall::RegExpExec { .. } => 55,
            RuntimeCall::ThrowType { .. } => 56,
            RuntimeCall::RestArgs { .. } => 57,
            RuntimeCall::CallSpread => 58,
            RuntimeCall::ApplyArguments { .. } => 59,
            RuntimeCall::ApplyArray { .. } => 60,
            RuntimeCall::CallSpreadArray { .. } => 61,
            RuntimeCall::Arguments { .. } => 62,
            RuntimeCall::ArgumentsOf { .. } => 63,
            RuntimeCall::NewGenerator { .. } => 64,
            RuntimeCall::Unary { .. } => 65,
            RuntimeCall::GetNamed { .. } => 66,
            RuntimeCall::SetNamed { .. } => 67,
            RuntimeCall::GetKeyed { .. } => 68,
            RuntimeCall::SetKeyed { .. } => 69,
            RuntimeCall::GetName { .. } => 70,
            RuntimeCall::ToPropertyKey => 71,
            RuntimeCall::NewObjectConst { .. } => 72,
            RuntimeCall::MakeArray { .. } => 73,
            RuntimeCall::NewArrayConst { .. } => 74,
            RuntimeCall::Append => 75,
            RuntimeCall::DefineProp { .. } => 76,
            RuntimeCall::InitProp { .. } => 77,
            RuntimeCall::DefineComputed => 78,
            RuntimeCall::DefineAccessor { .. } => 79,
            RuntimeCall::DefineComputedAccessor { .. } => 80,
            RuntimeCall::NameFromKey { .. } => 81,
            RuntimeCall::PushScope { .. } => 82,
            RuntimeCall::CopyScope => 83,
            RuntimeCall::Closure { .. } => 84,
            RuntimeCall::SetFunctionName { .. } => 85,
            RuntimeCall::PerformThen => 86,
            RuntimeCall::DateField { .. } => 87,
            RuntimeCall::NewSpread => 88,
            RuntimeCall::ProxyVouch { .. } => 89,
            RuntimeCall::ChangeCase { .. } => 90,
            RuntimeCall::ArrayIndexOf => 91,
            RuntimeCall::BigIntArithmetic { .. } => 92,
            RuntimeCall::KeyedCensus { .. } => 93,
            RuntimeCall::ObjectKeys => 94,
            RuntimeCall::StringReplace { .. } => 95,
            RuntimeCall::TakeError => 96,
            RuntimeCall::NewTyped { .. } => 97,
            RuntimeCall::StringSplit => 98,
            RuntimeCall::AsyncReturn => 99,
            RuntimeCall::StringSearchFrom { .. } => 100,
            RuntimeCall::PrimitiveMethod => 101,
            RuntimeCall::ConcatPrimitive { .. } => 102,
            RuntimeCall::ArrayJoin => 103,
            RuntimeCall::StringWrapper => 104,
            RuntimeCall::IteratorOpened => 105,
            RuntimeCall::SetProto => 106,
            RuntimeCall::HasPrivate => 107,
            RuntimeCall::ConstructTyped { .. } => 108,
            RuntimeCall::ViewByteOffset => 109,
            RuntimeCall::ViewBuffer => 110,
            RuntimeCall::ArrayAt => 111,
            RuntimeCall::ToNumber { .. } => 112,
            RuntimeCall::ParseInt { .. } => 113,
            RuntimeCall::MakeClass { .. } => 114,
            RuntimeCall::ClassPrototype => 115,
            RuntimeCall::DefineMethod { .. } => 116,
            RuntimeCall::DefineField { .. } => 117,
            RuntimeCall::SetInitializer => 118,
            RuntimeCall::DeferStatic => 119,
            RuntimeCall::RunStatics => 120,
            RuntimeCall::NewPrivateName { .. } => 121,
            RuntimeCall::FieldKey { .. } => 122,
            RuntimeCall::ObjectRest => 123,
            RuntimeCall::Bind { .. } => 124,
            RuntimeCall::ObjectCreate => 125,
            RuntimeCall::ObjectTag => 126,
            RuntimeCall::StringSplitBy => 127,
            RuntimeCall::NewProxy => 128,
            RuntimeCall::NewCollectionFrom { .. } => 129,
            RuntimeCall::SuperConstructSpread => 130,
            RuntimeCall::IteratorRest => 131,
            RuntimeCall::StringToNumber => 132,
            RuntimeCall::TableDelete => 133,
            RuntimeCall::UnitString => 134,
            RuntimeCall::ArrayIncludes => 135,
        }
    }

    fn every_kind() -> Vec<RuntimeCall> {
        vec![
            RuntimeCall::Throw { code: 0, at: 0 },
            RuntimeCall::SuperConstructor,
            RuntimeCall::ThisFor { function: 0 },
            RuntimeCall::ObjectFor { function: 0 },
            RuntimeCall::FieldInitializers,
            RuntimeCall::ProxyVouch { key: 0 },
            RuntimeCall::GetGlobal {
                code: 0,
                cache: 0,
                or_undefined: false,
            },
            RuntimeCall::SetGlobal { code: 0, cache: 0 },
            RuntimeCall::GetPrivate { code: 0, cache: 0 },
            RuntimeCall::SetPrivate { code: 0, cache: 0 },
            RuntimeCall::DefinePrivate { code: 0, cache: 0 },
            RuntimeCall::OpenIterator,
            RuntimeCall::OpenAsyncIterator,
            RuntimeCall::NextForAwait,
            RuntimeCall::AsyncClose { quiet: false },
            RuntimeCall::AsyncCloseCheck,
            RuntimeCall::IteratorStep,
            RuntimeCall::IteratorNext,
            RuntimeCall::IteratorRest,
            RuntimeCall::IteratorSkip,
            RuntimeCall::IteratorClose { quiet: false },
            RuntimeCall::Concat {
                count: 0,
                strings: false,
            },
            RuntimeCall::JoinStrings { in_place: false },
            RuntimeCall::StringSearch { which: 0 },
            RuntimeCall::StringSearchFrom { which: 3 },
            RuntimeCall::StringSlice { substring: false },
            RuntimeCall::ChangeCase { upper: false },
            RuntimeCall::ArrayIndexOf,
            RuntimeCall::ArrayIncludes,
            RuntimeCall::ArrayAt,
            RuntimeCall::ToNumber { bigint: true },
            RuntimeCall::StringToNumber,
            RuntimeCall::TableDelete,
            RuntimeCall::UnitString,
            RuntimeCall::ParseInt { ten: true },
            RuntimeCall::ArrayJoin,
            RuntimeCall::ObjectKeys,
            RuntimeCall::PrimitiveMethod,
            RuntimeCall::StringWrapper,
            RuntimeCall::ViewByteOffset,
            RuntimeCall::ViewBuffer,
            RuntimeCall::IteratorOpened,
            RuntimeCall::ConcatPrimitive { string_left: true },
            RuntimeCall::StringSplit,
            RuntimeCall::StringSplitBy,
            RuntimeCall::BigIntArithmetic {
                which: 0,
                site: OperatorSite { code: 0, at: 0 },
            },
            RuntimeCall::KeyedCensus { code: 0, at: 0 },
            RuntimeCall::NewRegExp { code: 0, index: 0 },
            RuntimeCall::MakeRegExp { pattern: 0 },
            RuntimeCall::StringMatch {
                shape: 0,
                last_index: 0,
                result: None,
            },
            RuntimeCall::StringReplace {
                shape: 0,
                last_index: 0,
            },
            RuntimeCall::PromiseThen,
            RuntimeCall::PromiseCatch,
            RuntimeCall::PromiseResolve,
            RuntimeCall::AsyncReturn,
            RuntimeCall::PerformThen,
            RuntimeCall::DateField {
                which: 1,
                local: true,
            },
            RuntimeCall::ForInStart,
            RuntimeCall::ForInNext,
            RuntimeCall::DeleteProp { code: 0, index: 0 },
            RuntimeCall::DeleteElem { code: 0 },
            RuntimeCall::SuperBase,
            RuntimeCall::Home,
            RuntimeCall::GetSuper { code: 0, index: 0 },
            RuntimeCall::TemplateObject { code: 0, index: 0 },
            RuntimeCall::SetHome,
            RuntimeCall::AppendSpread { shape: 0 },
            RuntimeCall::TakeError,
            RuntimeCall::ObjectSpread,
            RuntimeCall::SetProto,
            RuntimeCall::HasPrivate,
            RuntimeCall::Initialized {
                site: OperatorSite { code: 0, at: 0 },
            },
            RuntimeCall::Binary {
                op: 0,
                site: OperatorSite { code: 0, at: 0 },
            },
            RuntimeCall::Compare {
                op: 0,
                site: OperatorSite { code: 0, at: 0 },
            },
            RuntimeCall::InstanceOfSite {
                op: 0,
                site: OperatorSite { code: 0, at: 0 },
                known: 0,
            },
            RuntimeCall::ResumeCheck,
            RuntimeCall::DelegateCall,
            RuntimeCall::DelegateResult {
                asynchronous: false,
            },
            RuntimeCall::DelegateResume,
            RuntimeCall::TableGet,
            RuntimeCall::TableHas { set: false },
            RuntimeCall::NumberToString,
            RuntimeCall::ObjectOf,
            RuntimeCall::TableStep { set: false },
            RuntimeCall::TableSet { map: false },
            RuntimeCall::NewCollection {
                kind: crate::layout::TABLE_MAP,
            },
            RuntimeCall::NewTyped { which: 0 },
            RuntimeCall::ConstructTyped { which: 0 },
            RuntimeCall::RegExpExec {
                test: false,
                untouched: false,
                last_index: 0,
                result: None,
            },
            RuntimeCall::ThrowType { code: 0, index: 0 },
            RuntimeCall::RestArgs { from: 0 },
            RuntimeCall::CallSpread,
            RuntimeCall::ApplyArguments {
                from: 0,
                leading: 0,
            },
            RuntimeCall::ApplyArray {
                shape: 0,
                kind: crate::opt::graph::ApplyKind::Apply,
            },
            RuntimeCall::CallSpreadArray { shape: 0 },
            RuntimeCall::Arguments { code: 0 },
            RuntimeCall::ArgumentsOf { code: 0, shape: 0 },
            RuntimeCall::NewGenerator { code: 0 },
            RuntimeCall::Unary {
                op: 0,
                site: OperatorSite { code: 0, at: 0 },
            },
            RuntimeCall::GetNamed { code: 0, cache: 0 },
            RuntimeCall::SetNamed { code: 0, cache: 0 },
            RuntimeCall::GetKeyed { code: 0, at: 0 },
            RuntimeCall::SetKeyed { code: 0, at: 0 },
            RuntimeCall::GetName {
                code: 0,
                cache: 0,
                flags: 0,
            },
            RuntimeCall::ToPropertyKey,
            RuntimeCall::NewObjectConst { code: 0, index: 0 },
            RuntimeCall::MakeArray { capacity: 0 },
            RuntimeCall::NewArrayConst { code: 0, index: 0 },
            RuntimeCall::Append,
            RuntimeCall::DefineProp { code: 0, index: 0 },
            RuntimeCall::InitProp { slot: 0 },
            RuntimeCall::DefineComputed,
            RuntimeCall::DefineAccessor {
                code: 0,
                index: 0,
                getter: false,
            },
            RuntimeCall::DefineComputedAccessor { getter: false },
            RuntimeCall::NameFromKey { kind: 0 },
            RuntimeCall::PushScope { code: 0, index: 0 },
            RuntimeCall::CopyScope,
            RuntimeCall::Closure { code: 0, index: 0 },
            RuntimeCall::SetFunctionName { code: 0, index: 0 },
            RuntimeCall::NewSpread,
            RuntimeCall::SuperConstructSpread,
            RuntimeCall::MakeClass { code: 0, at: 0 },
            RuntimeCall::ClassPrototype,
            RuntimeCall::DefineMethod { kind: 0 },
            RuntimeCall::DefineField { kind: 0 },
            RuntimeCall::SetInitializer,
            RuntimeCall::DeferStatic,
            RuntimeCall::RunStatics,
            RuntimeCall::NewPrivateName { code: 0, index: 0 },
            RuntimeCall::FieldKey { n: 0 },
            RuntimeCall::ObjectRest,
            RuntimeCall::Bind { count: 0 },
            RuntimeCall::ObjectCreate,
            RuntimeCall::ObjectTag,
            RuntimeCall::NewProxy,
            RuntimeCall::NewCollectionFrom { kind: 0 },
        ]
    }

    #[test]
    fn a_loop_header_starts_at_the_machines_loop_alignment() {
        for k in 0..16 {
            let mut graph = Graph {
                parameters: k,
                locals: k,
                ..Graph::default()
            };
            let (entry, header, out) = (graph.block(0), graph.block(1), graph.block(2));
            let count = graph.add(Op::ArgumentCount, Vec::new(), Repr::Int32, Type::Int32, 0);
            let mut nodes = vec![count];
            nodes.extend((0..k).map(|index| {
                graph.add(
                    Op::Parameter(index),
                    vec![count],
                    Repr::Tagged,
                    Type::Any,
                    0,
                )
            }));
            graph.at_mut(entry).nodes = nodes;
            graph.at_mut(entry).end = End::Goto(header);
            let (zero, one) = (
                graph.add(
                    Op::Int32Constant(0),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                ),
                graph.add(
                    Op::Int32Constant(1),
                    Vec::new(),
                    Repr::Int32,
                    Type::Int32,
                    0,
                ),
            );
            let less = graph.add(
                Op::Int32LessThan,
                vec![zero, one],
                Repr::Bool,
                Type::Bool,
                0,
            );
            graph.at_mut(header).nodes = vec![zero, one, less];
            graph.at_mut(header).end = End::Branch {
                condition: less,
                then_to: header,
                else_to: out,
            };
            let answer = graph.add(
                Op::Constant(UNDEFINED),
                Vec::new(),
                Repr::Tagged,
                Type::Any,
                0,
            );
            graph.at_mut(out).nodes = vec![answer];
            graph.at_mut(out).end = End::Return(answer);
            graph.at_mut(header).predecessors = vec![entry, header];
            graph.at_mut(out).predecessors = vec![header];
            let owners = crate::opt::ownership::of(&graph);
            let made =
                lower_recording::<Host>(&graph, &Runtime::default(), true, owners, true, false)
                    .expect("lowered");
            let branch = made
                .op_ranges
                .iter()
                .find(|range| range.2.starts_with("op (end) branch"))
                .unwrap_or_else(|| panic!("no branch's stretch among {:?}", made.op_ranges));
            assert!(
                branch
                    .0
                    .is_multiple_of(<Host as crate::native::machine::Machine>::LOOP_ALIGN),
                "with {k} parameters the header is at {:#x}",
                branch.0
            );
        }
    }

    /// The code of a branch on the argument count against `k`, the constant first where `first`.
    fn count_branch(k: i32, first: bool) -> Vec<u8> {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, then_to, else_to) = (graph.block(0), graph.block(1), graph.block(2));
        let count = graph.add(Op::ArgumentCount, Vec::new(), Repr::Int32, Type::Int32, 0);
        let constant = graph.add(
            Op::Int32Constant(k),
            Vec::new(),
            Repr::Int32,
            Type::Int32,
            0,
        );
        let inputs = if first {
            vec![constant, count]
        } else {
            vec![count, constant]
        };
        let less = graph.add(Op::Int32LessThan, inputs, Repr::Bool, Type::Bool, 0);
        graph.at_mut(entry).nodes = vec![count, constant, less];
        graph.at_mut(entry).end = End::Branch {
            condition: less,
            then_to,
            else_to,
        };
        for (block, answer) in [(then_to, UNDEFINED), (else_to, contract::NULL)] {
            let answer = graph.add(Op::Constant(answer), Vec::new(), Repr::Tagged, Type::Any, 0);
            graph.at_mut(block).nodes = vec![answer];
            graph.at_mut(block).end = End::Return(answer);
            graph.at_mut(block).predecessors = vec![entry];
        }
        let owners = crate::opt::ownership::of(&graph);
        let made = lower_recording::<Host>(&graph, &Runtime::default(), true, owners, true, false)
            .expect("lowered");
        let branch = made
            .op_ranges
            .iter()
            .find(|range| range.2.starts_with("op (end) branch"))
            .unwrap_or_else(|| panic!("no branch's stretch among {:?}", made.op_ranges));
        made.bytes[branch.0 as usize..branch.1 as usize].to_vec()
    }

    #[test]
    fn a_word_below_zero_or_above_minus_one_is_branched_on_by_its_sign_alone() {
        for (k, first) in [(0, false), (-1, true)] {
            let code = count_branch(k, first);
            // A `tbz` or `tbnz` of bit 31.
            #[cfg(target_arch = "aarch64")]
            let sign = code.as_chunks::<4>().0.iter().any(|&word| {
                let word = u32::from_le_bytes(word);
                word >> 25 & 0x3f == 0b01_1011 && word >> 31 == 0 && word >> 19 & 0x1f == 31
            });
            // A `test` of a register with itself, no mask.
            #[cfg(target_arch = "x86_64")]
            let sign = code.windows(2).any(|pair| {
                pair[0] == 0x85 && pair[1] >> 6 == 3 && pair[1] >> 3 & 7 == pair[1] & 7
            });
            assert!(sign, "against {k}, first {first}: {code:02x?}");
        }
    }

    /// The code of a branch on `op` of the first parameter.
    fn parameter_branch(op: Op) -> Vec<u8> {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let (entry, then_to, else_to) = (graph.block(0), graph.block(1), graph.block(2));
        let count = graph.add(Op::ArgumentCount, Vec::new(), Repr::Int32, Type::Int32, 0);
        let value = graph.add(Op::Parameter(0), vec![count], Repr::Tagged, Type::Any, 0);
        let test = graph.add(op, vec![value], Repr::Bool, Type::Bool, 0);
        graph.at_mut(entry).nodes = vec![count, value, test];
        graph.at_mut(entry).end = End::Branch {
            condition: test,
            then_to,
            else_to,
        };
        for (block, answer) in [(then_to, UNDEFINED), (else_to, contract::NULL)] {
            let answer = graph.add(Op::Constant(answer), Vec::new(), Repr::Tagged, Type::Any, 0);
            graph.at_mut(block).nodes = vec![answer];
            graph.at_mut(block).end = End::Return(answer);
            graph.at_mut(block).predecessors = vec![entry];
        }
        let owners = crate::opt::ownership::of(&graph);
        let made = lower_recording::<Host>(&graph, &Runtime::default(), true, owners, true, false)
            .expect("lowered");
        let branch = made
            .op_ranges
            .iter()
            .find(|range| range.2.starts_with("op (end) branch"))
            .unwrap_or_else(|| panic!("no branch's stretch among {:?}", made.op_ranges));
        made.bytes[branch.0 as usize..branch.1 as usize].to_vec()
    }

    #[test]
    fn a_layout_too_wide_for_an_immediate_is_not_compared_with_itself() {
        // Neither twelve bits nor twelve shifted by twelve, so made in a register.
        let code = parameter_branch(Op::PlainPromise {
            shape: 0x1001,
            then_read: false,
        });
        // No `cmp wN, wN`, which is always equal.
        #[cfg(target_arch = "aarch64")]
        let itself = code.as_chunks::<4>().0.iter().any(|&word| {
            let word = u32::from_le_bytes(word);
            word & 0xffe0_fc1f == 0x6b00_001f && word >> 16 & 31 == word >> 5 & 31
        });
        #[cfg(target_arch = "x86_64")]
        let itself = code
            .windows(2)
            .any(|pair| pair[0] == 0x39 && pair[1] >> 6 == 3 && pair[1] >> 3 & 7 == pair[1] & 7);
        assert!(!itself, "{code:02x?}");
    }

    /// A body that makes `call` with `inputs` values and returns, lowered for the machine `M`.
    fn lowered<M: Convention>(call: RuntimeCall, inputs: usize) -> Result<Compiled, String> {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let mut nodes: Vec<NodeId> = (0..inputs)
            .map(|_| {
                graph.add(
                    Op::Constant(UNDEFINED),
                    Vec::new(),
                    Repr::Tagged,
                    Type::Any,
                    0,
                )
            })
            .collect();
        let made = graph.add(Op::Runtime(call), nodes.clone(), Repr::Tagged, Type::Any, 0);
        let answer = graph.add(
            Op::Constant(UNDEFINED),
            Vec::new(),
            Repr::Tagged,
            Type::Any,
            0,
        );
        nodes.extend([made, answer]);
        graph.at_mut(block).nodes = nodes;
        graph.at_mut(block).end = End::Return(answer);
        lower::<M>(&graph, &Runtime::default())
    }

    #[test]
    fn every_runtime_call_at_its_most_inputs_is_lowered() {
        let kinds = every_kind();
        let mut seen = [false; KINDS];
        for &call in &kinds {
            seen[ordinal(call)] = true;
        }
        assert!(
            seen.iter().all(|&made| made),
            "a kind of runtime call is not in `every_kind`"
        );
        for call in kinds {
            let most = call.most_inputs();
            if let Err(why) = lowered::<Host>(call, most) {
                panic!("{call:?} with {most} inputs: {why}");
            }
        }
        // And the arguments a callee's `arguments` is made of fill the arguments a call passes, the
        // engine, the call's word and the function before them.
        assert_eq!(ARGUMENTS_MOST, crate::backend::RUNTIME_REGISTERS - 3);
    }

    #[test]
    fn a_runtime_call_past_the_argument_registers_is_refused() {
        let registers = crate::backend::RUNTIME_REGISTERS;
        // The engine, the word, the function and the arguments, one more than a call passes.
        let past = lowered::<Host>(
            RuntimeCall::ArgumentsOf { code: 0, shape: 0 },
            registers - 1,
        );
        let expected = format!("past the {registers} arguments a call passes");
        assert!(past.is_err_and(|why| why.contains(&expected)));
        // And seven inputs, past the six temporaries they are read into first.
        lowered::<Host>(RuntimeCall::Append, 7).unwrap_err();
        // But not a template's parts, which go through the frame.
        lowered::<Host>(
            RuntimeCall::Concat {
                count: 16,
                strings: false,
            },
            16,
        )
        .unwrap();
        lowered::<Host>(
            RuntimeCall::Concat {
                count: 16,
                strings: true,
            },
            16,
        )
        .unwrap();
    }

    #[test]
    fn alternative_call_paths_verify_parameter_reads_without_changing_code() {
        let operations = [
            (
                Op::Runtime(RuntimeCall::ApplyArray {
                    shape: 0,
                    kind: crate::opt::graph::ApplyKind::Reflect,
                }),
                3,
            ),
            (Op::Runtime(RuntimeCall::CallSpreadArray { shape: 0 }), 3),
            (
                Op::Runtime(RuntimeCall::ApplyArguments {
                    from: 0,
                    leading: 0,
                }),
                4,
            ),
            (
                Op::Runtime(RuntimeCall::ApplyArguments {
                    from: 1,
                    leading: 2,
                }),
                6,
            ),
            (
                Op::StoreKeyed {
                    table: 0,
                    code: 0,
                    at: 0,
                    holes: u32::MAX,
                },
                3,
            ),
            (
                Op::StoreMegamorphic {
                    table: 0,
                    key: 0,
                    probe: 0,
                    code: 0,
                    cache: 0,
                },
                2,
            ),
        ];
        for (op, count) in operations {
            let mut graph = Graph {
                parameters: count,
                locals: count,
                ..Graph::default()
            };
            let block = graph.block(0);
            let argc = graph.add(Op::ArgumentCount, Vec::new(), Repr::Int32, Type::Int32, 0);
            let mut nodes: Vec<_> = (0..count)
                .map(|index| {
                    graph.add(Op::Parameter(index), vec![argc], Repr::Tagged, Type::Any, 0)
                })
                .collect();
            let repr = if matches!(op, Op::StoreKeyed { .. } | Op::StoreMegamorphic { .. }) {
                Repr::None
            } else {
                Repr::Tagged
            };
            let made = graph.add(op.clone(), nodes.clone(), repr, Type::Any, 0);
            let answer = graph.add(
                Op::Constant(UNDEFINED),
                Vec::new(),
                Repr::Tagged,
                Type::Any,
                0,
            );
            nodes.extend([made, answer]);
            nodes.insert(0, argc);
            graph.at_mut(block).nodes = nodes;
            graph.at_mut(block).end = End::Return(answer);
            let ordinary = lower_checking::<Host>(&graph, &Runtime::default(), false).unwrap();
            let checked = lower_checking::<Host>(&graph, &Runtime::default(), true)
                .unwrap_or_else(|why| panic!("{op:?}: {why}"));
            assert_eq!(
                checked.bytes, ordinary.bytes,
                "enabling checks must not change generated code for {op:?}"
            );
        }
    }

    #[test]
    fn an_answer_nothing_reads_is_not_stored() {
        let mut graph = Graph {
            parameters: 1,
            locals: 1,
            ..Graph::default()
        };
        let block = graph.block(0);
        let argc = graph.add(Op::ArgumentCount, Vec::new(), Repr::Int32, Type::Int32, 0);
        let object = graph.add(Op::Parameter(0), vec![argc], Repr::Tagged, Type::Object, 0);
        let field = Op::LoadField {
            slot: 0,
            capacity: crate::layout::Capacity::full(3),
        };
        let unread = graph.add(field.clone(), vec![object], Repr::Tagged, Type::Any, 0);
        let read = graph.add(field, vec![object], Repr::Tagged, Type::Any, 0);
        graph.at_mut(block).nodes = vec![argc, object, unread, read];
        graph.at_mut(block).end = End::Return(read);
        let owners = crate::opt::ownership::of(&graph);
        let lowered =
            lower_recording::<Host>(&graph, &Runtime::default(), true, owners, true, false)
                .unwrap();
        let loads: Vec<u32> = lowered
            .op_ranges
            .iter()
            .filter(|range| range.2 == "op LoadField")
            .map(|range| range.1 - range.0)
            .collect();
        assert_eq!(loads.len(), 2, "{:?}", lowered.op_ranges);
        assert!(
            loads[0] <= loads[1],
            "the unread load took {} bytes, the read one {}",
            loads[0],
            loads[1]
        );
    }
}
