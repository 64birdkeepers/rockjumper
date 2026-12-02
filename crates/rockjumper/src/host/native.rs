// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Rust functions that remember something, a host's closures.
//!
//! A host function is a native whose pointer is one shared trampoline and whose `host` field
//! indexes the closure here, so every native fast path applies. A [`FastCall`]
//! ([`fast_fn!`](crate::fast_fn)) is called by compiled code with plain numbers and no engine, and
//! a [`HostFunctionSpec`] describes a function once for every engine.

use std::rc::Rc;

use crate::JsResult;
use crate::value::Value;

/// What a host function does, given the engine, a `this` and the arguments.
///
/// The same shape as [`NativeFn`](crate::NativeFn), except that it may close over whatever the host
/// likes. `Err` carries the thrown value, exactly as a native's does.
pub type HostCall = dyn Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value>;

/// What a function made from a [`HostFunctionSpec`] does.
///
/// The engine, the `this` it was called with, the host's word in that receiver, zero where the spec
/// was made with no receiver class, and the arguments.
pub type SpecCall = fn(&mut crate::Engine, Value, u64, &[Value]) -> JsResult<Value>;

/// A host function described once, as a `static`.
///
/// The engine checks the receiver's class given at [`Engine::make_host_function_from`] and
/// hands `call` its word, so a member needs no brand check or closure.
///
/// # Examples
/// ```
/// use rockjumper::host::{ClassSpec, HostFunctionSpec};
/// use rockjumper::{Engine, Value};
///
/// static CONTAINS: HostFunctionSpec = HostFunctionSpec {
///     name: "contains",
///     length: 1,
///     // `word` is the receiver's word, the host's own handle on its node.
///     call: |_engine, _this, _word, _args| Ok(Value::FALSE),
///     fast: None,
/// };
///
/// let mut engine = Engine::new();
/// let node = engine.register_host_class(ClassSpec { name: "Node", ..ClassSpec::default() });
/// let contains = engine.make_host_function_from(&CONTAINS, Some(node));
/// assert!(!contains.is_none());
/// ```
///
/// [`Engine::make_host_function_from`]: crate::Engine::make_host_function_from
#[derive(Clone, Copy, Debug)]
pub struct HostFunctionSpec {
    /// What `name` answers, and what a stack trace calls it.
    pub name: &'static str,
    /// What `length` answers.
    pub length: u32,
    /// The body.
    pub call: SpecCall,
    /// Its fast path, called by compiled code with the receiver checked.
    ///
    /// See [`Engine::make_host_function_fast`].
    ///
    /// [`Engine::make_host_function_fast`]: crate::Engine::make_host_function_fast
    pub fast: Option<FastCall>,
}

/// No slot, the end of the free list.
const NONE: u32 = u32::MAX;

/// What a fast host call takes and answers, plain numbers and booleans.
///
/// A Web IDL `long` is a [`FastType::Int32`] once converted, a `double` a [`FastType::Float64`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum FastType {
    /// An `i32`.
    Int32,
    /// An `f64`.
    Float64,
    /// A `bool`.
    Bool,
    /// Nothing, as an answer only, `undefined`.
    Void,
    /// A value the host already holds, as an answer only.
    ///
    /// `-> Value` in [`fast_fn!`](crate::fast_fn), kept alive by the host or refused to the
    /// ordinary path.
    Held,
    /// A string, read where the engine keeps its units ([`FastText`]), as an argument only.
    ///
    /// Two general registers. A rope is laid out before the call, and the interpreter calls the
    /// ordinary path.
    Text,
    /// A `Uint8Array`, a `Buffer` among them, read where its bytes are ([`FastBytes`]), as an
    /// argument only.
    ///
    /// Two general registers. Any other value goes the ordinary way, a view of shared memory too,
    /// which another agent may write while the path reads, and the interpreter calls the ordinary
    /// path.
    Bytes,
    /// A `Uint8Array` the path writes, where its bytes are ([`FastBytesMut`]), as an argument
    /// only.
    ///
    /// Two general registers. A view of shared memory or of an immutable buffer goes the ordinary
    /// way, and the interpreter calls the ordinary path. A path takes one at most and no
    /// [`FastType::Bytes`] beside it, so the bytes it writes are no other argument's.
    BytesMut,
    /// An object of a host class, or of a class under it, its word ([`FastObject`]), as an
    /// argument only.
    ///
    /// Its class is given where the function is made
    /// ([`Engine::make_host_function_fast_of`](crate::Engine::make_host_function_fast_of)). Any
    /// other value goes the ordinary way, and the interpreter calls the ordinary path.
    Object,
}

impl FastType {
    /// How many general registers an argument of this type takes, none for a double.
    const fn words(self) -> usize {
        match self {
            Self::Float64 => 0,
            Self::Text | Self::Bytes | Self::BytesMut => 2,
            _ => 1,
        }
    }
}

/// The top bit of a string's units word, set where a unit is two bytes (`World::string_units`).
const TWO_BYTE: u64 = 1 << 63;

/// A string a fast path was handed, its units where the engine keeps them.
///
/// Good for the call only, which its lifetime says. Laid out in two words, so the platform's
/// convention passes it in two general registers, which is how compiled code hands it over.
#[repr(C)]
#[derive(Debug)]
pub struct FastText<'a> {
    /// Where the units are, [`TWO_BYTE`] set for two bytes a unit.
    units: u64,
    /// How many units there are.
    length: u32,
    /// The units, borrowed for the call.
    held: std::marker::PhantomData<&'a [u8]>,
}

impl FastText<'_> {
    /// No text, what the interpreter's entry is handed, which the engine never calls with one.
    #[doc(hidden)]
    pub const NONE: FastText<'static> = FastText {
        units: 0,
        length: 0,
        held: std::marker::PhantomData,
    };

    /// The string's units, Latin-1 where each fits a byte.
    #[must_use]
    pub fn text(&self) -> crate::host::TextRef<'_> {
        let length = self.length as usize;
        if length == 0 {
            return crate::host::TextRef::Latin1(&[]);
        }
        let at = self.units & !TWO_BYTE;
        if self.units & TWO_BYTE == 0 {
            // SAFETY: compiled code hands the units word and length of a laid out string, which
            // stays where it is while no program runs, and a fast call runs none.
            crate::host::TextRef::Latin1(unsafe {
                std::slice::from_raw_parts(at as *const u8, length)
            })
        } else {
            // SAFETY: as above, two-byte units, which the engine keeps aligned for `u16`.
            crate::host::TextRef::Utf16(unsafe {
                std::slice::from_raw_parts(at as *const u16, length)
            })
        }
    }

    /// How many units the string has, its `length`.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.length as usize
    }

    /// Whether it is the empty string.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }
}

/// The word of a host object a fast path was handed, the host's own handle on it.
#[repr(transparent)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FastObject(u64);

impl FastObject {
    /// No object, as [`FastText::NONE`].
    #[doc(hidden)]
    pub const NONE: Self = Self(0);

    /// The object's word.
    #[must_use]
    pub const fn word(self) -> u64 {
        self.0
    }
}

/// The bytes of a `Uint8Array` a fast path was handed, where the view's buffer keeps them.
///
/// Good for the call only, as [`FastText`]. A detached view has none.
#[repr(C)]
#[derive(Debug)]
pub struct FastBytes<'a> {
    /// Where the view's first byte is.
    base: u64,
    /// How many bytes the view has.
    length: u32,
    /// The bytes, borrowed for the call.
    held: std::marker::PhantomData<&'a [u8]>,
}

impl FastBytes<'_> {
    /// No bytes, as [`FastText::NONE`].
    #[doc(hidden)]
    pub const NONE: FastBytes<'static> = FastBytes {
        base: 0,
        length: 0,
        held: std::marker::PhantomData,
    };

    /// The view's bytes.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        if self.length == 0 {
            return &[];
        }
        // SAFETY: compiled code hands the window of a view it checked, its bytes inside a buffer
        // that moves or detaches only while a program runs, and a fast call runs none.
        unsafe { std::slice::from_raw_parts(self.base as *const u8, self.length as usize) }
    }

    /// How many bytes the view has.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.length as usize
    }

    /// Whether it has none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }
}

/// The bytes of a `Uint8Array` a fast path was handed to write, where the view's buffer keeps
/// them.
///
/// Good for the call only, as [`FastBytes`]. Compiled code hands none over shared memory or an
/// immutable buffer, and a path takes no other bytes beside it.
#[repr(C)]
#[derive(Debug)]
pub struct FastBytesMut<'a> {
    /// Where the view's first byte is.
    base: u64,
    /// How many bytes the view has.
    length: u32,
    /// The bytes, lent for the call.
    held: std::marker::PhantomData<&'a mut [u8]>,
}

impl<'a> FastBytesMut<'a> {
    /// No bytes, as [`FastBytes::NONE`].
    #[doc(hidden)]
    pub const NONE: FastBytesMut<'static> = FastBytesMut {
        base: 0,
        length: 0,
        held: std::marker::PhantomData,
    };

    /// The view's bytes, to write.
    #[must_use]
    pub fn into_bytes(self) -> &'a mut [u8] {
        if self.length == 0 {
            return &mut [];
        }
        // SAFETY: compiled code hands the window of a view it checked may be written, no shared
        // memory, which another agent could write meanwhile, and no immutable buffer. Its bytes
        // stay where they are while a fast call runs, since no program runs, and the path takes
        // no other bytes that could be these, so nothing else reads or writes them meanwhile.
        unsafe { std::slice::from_raw_parts_mut(self.base as *mut u8, self.length as usize) }
    }

    /// How many bytes the view has.
    #[must_use]
    pub const fn len(&self) -> usize {
        self.length as usize
    }

    /// Whether it has none.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }
}

/// The same function, entered from Rust with one double per argument.
///
/// An `i32` as its number, a `bool` as zero or one, the answer likewise.
/// [`fast_fn!`](crate::fast_fn) writes this entry for the interpreter, calling the register one.
pub type UniformCall = fn(u64, &[f64]) -> f64;

/// A fast path that may say "not here".
///
/// Entered as [`UniformCall`], `None` sending the call to the ordinary path. Written by
/// [`fast_fn!`](crate::fast_fn) for a path declared `-> Option<…>`.
pub type RefusingCall = fn(u64, &[f64]) -> Option<f64>;

/// A host function's fast path, made by [`fast_fn!`](crate::fast_fn).
#[derive(Clone, Copy, Debug)]
pub struct FastCall {
    /// The function, as compiled code calls it.
    call: *const (),
    /// The same function, as the interpreter calls it.
    uniform: UniformCall,
    /// The same, for a path that may refuse a call ([`RefusingCall`]), `uniform` never called.
    refusing: Option<RefusingCall>,
    /// What it takes after the receiver's word, in order.
    arguments: &'static [FastType],
    /// What it answers.
    result: FastType,
    /// For a getter answering a receiver field ([`FastCall::field`]), `call` and `uniform` unused.
    field: Option<u32>,
}

// SAFETY: a `FastCall` is the address of a function and a `static` description of it, neither of
// which is ever written once made. Sharing one between threads shares nothing that can change, and
// a `HostFunctionSpec` holding one has to be a `static` that every agent's engine reads.
unsafe impl Sync for FastCall {}
// SAFETY: as above.
unsafe impl Send for FastCall {}

impl FastCall {
    /// The most arguments a fast call takes after the receiver's word.
    pub const MOST_ARGUMENTS: usize = 8;
    /// Of those, the most that are doubles, as many as both machines pass in registers.
    pub const MOST_DOUBLES: usize = 8;
    /// Of those, the most that are integers or booleans, x86-64's general argument registers.
    pub const MOST_INTEGERS: usize = 5;

    /// A fast path, from its two entries and what it takes.
    ///
    /// # Safety
    /// `call` is a function of the convention compiled code calls the engine's own in, `extern "C"`
    /// on arm64, `extern "sysv64"` on x86-64, whose parameters are a `u64`, the receiver's word,
    /// and then one of each of `arguments` in order, as `i32`, `f64` or `bool`, and whose answer is
    /// `result`'s type, or nothing for [`FastType::Void`]. [`fast_fn!`](crate::fast_fn) declares
    /// one that is, and writes the [`UniformCall`] beside it, which must run the same body, since
    /// which of the two runs is the engine's choice.
    #[must_use]
    pub const unsafe fn new(
        call: *const (),
        uniform: UniformCall,
        arguments: &'static [FastType],
        result: FastType,
    ) -> Self {
        Self {
            call,
            uniform,
            refusing: None,
            arguments,
            result,
            field: None,
        }
    }

    /// A fast path that may say "not here", as [`FastCall::new`] with a refusal flag.
    ///
    /// `call` writes one through its last `*mut u32` where it refuses, and `uniform` answers
    /// `None`, so the engine calls the ordinary path with the same arguments.
    ///
    /// # Safety
    /// As [`FastCall::new`], with that last parameter, `call` writes nothing but one through it,
    /// and only where it refuses. [`fast_fn!`](crate::fast_fn) declares one that does for a path
    /// declared `-> Option<…>`.
    #[must_use]
    pub const unsafe fn new_refusing(
        call: *const (),
        uniform: RefusingCall,
        arguments: &'static [FastType],
        result: FastType,
    ) -> Self {
        /// Never called, a refusing path is entered by `refusing`.
        fn unused(_: u64, _: &[f64]) -> f64 {
            0.0
        }
        Self {
            call,
            uniform: unused,
            refusing: Some(uniform),
            arguments,
            result,
            field: None,
        }
    }

    /// A getter answering field `index` of its spec's class, read in one load.
    ///
    /// See [`ClassSpec::fields`](crate::host::ClassSpec). Anything else goes to `call`.
    #[must_use]
    pub const fn field(index: u32) -> Self {
        /// Never called, the field is read.
        fn unused(_: u64, _: &[f64]) -> f64 {
            0.0
        }
        Self {
            call: std::ptr::null(),
            uniform: unused,
            refusing: None,
            arguments: &[],
            result: FastType::Void,
            field: Some(index),
        }
    }

    /// The field a getter answers ([`FastCall::field`]). `None` for a path that is called.
    pub(crate) const fn reads_field(self) -> Option<u32> {
        self.field
    }

    /// Whether it may refuse a call ([`FastCall::new_refusing`]).
    #[must_use]
    pub const fn refuses(self) -> bool {
        self.refusing.is_some()
    }

    /// Where the function is.
    pub(crate) fn address(self) -> usize {
        self.call as usize
    }

    /// What it takes after the receiver's word.
    pub(crate) const fn arguments(self) -> &'static [FastType] {
        self.arguments
    }

    /// What it answers.
    pub(crate) const fn result(self) -> FastType {
        self.result
    }

    /// The entry the interpreter calls, `None` where it refused.
    pub(crate) fn run_uniform(self, word: u64, arguments: &[f64]) -> Option<f64> {
        match self.refusing {
            Some(refusing) => refusing(word, arguments),
            None => Some((self.uniform)(word, arguments)),
        }
    }
}

/// Declares a fast host call.
///
/// The function in compiled code's convention, and a [`FastCall`] of the same name saying what it
/// takes, `i32`, `f64` and `bool` after the receiver's word, and its answer.
///
/// # Examples
/// ```
/// rockjumper::fast_fn! {
///     /// A node's depth, kept in its word's low byte.
///     pub fn node_depth(word: u64) -> i32 {
///         (word & 0xff) as i32
///     }
/// }
/// ```
#[macro_export]
macro_rules! fast_fn {
    // A refusable path answering nothing, `Some(())` where it acted, the call answering
    // `undefined`.
    ($(#[$meta:meta])* $vis:vis fn $name:ident($word:ident: u64 $(, $argument:ident: $ty:ident)* $(,)?) -> Option<()> $body:block) => {
        $(#[$meta])*
        #[expect(non_upper_case_globals, reason = "the path is called by the function's own name, which is a function's and lower case")]
        $vis const $name: $crate::host::FastCall = {
            fn body($word: u64 $(, $argument: $ty)*) -> Option<()> $body
            $crate::__jit_function! {
                fn call($word: u64 $(, $argument: $ty)*, refused: *mut u32) {
                    if body($word $(, $argument)*).is_none() {
                        // SAFETY: the engine hands every refusing path the address of a word of
                        // its own, which is there for this one write.
                        unsafe { refused.write(1) };
                    }
                }
            }
            fn uniform(word: u64, arguments: &[f64]) -> Option<f64> {
                let mut read = arguments.iter().copied();
                let _ = &mut read;
                $(let $argument = $crate::__fast_in!($ty, read.next().unwrap_or(0.0));)*
                body(word $(, $argument)*).map(|()| 0.0)
            }
            // SAFETY: `call` is declared just above in the convention compiled code calls, its
            // parameters the word, the arguments listed here and the word it refuses through, which
            // it writes only to refuse, and no answer. `uniform` runs the same body.
            unsafe {
                $crate::host::FastCall::new_refusing(
                    call as *const (),
                    uniform,
                    &[$($crate::__fast_type!($ty)),*],
                    $crate::host::FastType::Void,
                )
            }
        };
    };
    // A path that may say "not here", `None` for a call it refuses, which the engine then makes by
    // the function's ordinary path.
    ($(#[$meta:meta])* $vis:vis fn $name:ident($word:ident: u64 $(, $argument:ident: $ty:ident)* $(,)?) -> Option<$answer:ident> $body:block) => {
        $(#[$meta])*
        #[expect(non_upper_case_globals, reason = "the path is called by the function's own name, which is a function's and lower case")]
        $vis const $name: $crate::host::FastCall = {
            fn body($word: u64 $(, $argument: $ty)*) -> Option<$answer> $body
            $crate::__jit_function! {
                fn call($word: u64 $(, $argument: $ty)*, refused: *mut u32) -> $answer {
                    match body($word $(, $argument)*) {
                        Some(answer) => answer,
                        None => {
                            // SAFETY: the engine hands every refusing path the address of a word
                            // of its own, which is there for this one write.
                            unsafe { refused.write(1) };
                            $crate::__fast_nothing!($answer)
                        }
                    }
                }
            }
            fn uniform(word: u64, arguments: &[f64]) -> Option<f64> {
                let mut read = arguments.iter().copied();
                let _ = &mut read;
                $(let $argument = $crate::__fast_in!($ty, read.next().unwrap_or(0.0));)*
                body(word $(, $argument)*).map(|answer| $crate::__fast_out!(answer, $answer))
            }
            // SAFETY: `call` is declared just above in the convention compiled code calls, its
            // parameters the word, the arguments listed here and the word it refuses through, which
            // it writes only to refuse. `uniform` runs the same body.
            unsafe {
                $crate::host::FastCall::new_refusing(
                    call as *const (),
                    uniform,
                    &[$($crate::__fast_type!($ty)),*],
                    $crate::__fast_answer!($answer),
                )
            }
        };
    };
    ($(#[$meta:meta])* $vis:vis fn $name:ident($word:ident: u64 $(, $argument:ident: $ty:ident)* $(,)?) $(-> $answer:ident)? $body:block) => {
        $(#[$meta])*
        #[expect(non_upper_case_globals, reason = "the path is called by the function's own name, which is a function's and lower case")]
        $vis const $name: $crate::host::FastCall = {
            $crate::__jit_function! {
                fn call($word: u64 $(, $argument: $ty)*) $(-> $answer)? $body
            }
            // The same body entered from Rust with doubles, the reader borrowed once whatever the
            // arguments.
            fn uniform(word: u64, arguments: &[f64]) -> f64 {
                let mut read = arguments.iter().copied();
                let _ = &mut read;
                $(let $argument = $crate::__fast_in!($ty, read.next().unwrap_or(0.0));)*
                $crate::__fast_out!(call(word $(, $argument)*) $(, $answer)?)
            }
            // SAFETY: `call` is declared just above, in the convention compiled code calls, its
            // parameters the word and then the arguments listed here, its answer the one named.
            // `uniform` calls it with those arguments read from doubles.
            unsafe {
                $crate::host::FastCall::new(
                    call as *const (),
                    uniform,
                    &[$($crate::__fast_type!($ty)),*],
                    $crate::__fast_answer!($($answer)?),
                )
            }
        };
    };
}

/// The [`FastType`] of a parameter's type, for [`fast_fn!`](crate::fast_fn).
#[doc(hidden)]
#[macro_export]
macro_rules! __fast_type {
    (i32) => {
        $crate::host::FastType::Int32
    };
    (f64) => {
        $crate::host::FastType::Float64
    };
    (bool) => {
        $crate::host::FastType::Bool
    };
    (Value) => {
        $crate::host::FastType::Held
    };
    (FastText) => {
        $crate::host::FastType::Text
    };
    (FastBytes) => {
        $crate::host::FastType::Bytes
    };
    (FastBytesMut) => {
        $crate::host::FastType::BytesMut
    };
    (FastObject) => {
        $crate::host::FastType::Object
    };
}

/// An argument of a fast path, read from the double the interpreter holds it as.
#[doc(hidden)]
#[macro_export]
macro_rules! __fast_in {
    (i32, $value:expr) => {
        $value as i32
    };
    (f64, $value:expr) => {
        $value
    };
    (bool, $value:expr) => {
        $value != 0.0
    };
    // Never entered with one, the interpreter takes the ordinary path for a text or bytes.
    (FastText, $value:expr) => {
        $crate::host::FastText::NONE
    };
    (FastBytes, $value:expr) => {
        $crate::host::FastBytes::NONE
    };
    (FastBytesMut, $value:expr) => {
        $crate::host::FastBytesMut::NONE
    };
    (FastObject, $value:expr) => {
        $crate::host::FastObject::NONE
    };
}

/// A fast path's answer as the interpreter's double, zero for none.
#[doc(hidden)]
#[macro_export]
macro_rules! __fast_out {
    ($call:expr) => {{
        $call;
        0.0
    }};
    ($call:expr,i32) => {
        f64::from($call)
    };
    ($call:expr,f64) => {
        $call
    };
    ($call:expr,bool) => {
        if $call { 1.0 } else { 0.0 }
    };
    // The value's bits, carried in a double's.
    ($call:expr,Value) => {
        f64::from_bits($call.bits())
    };
}

/// What a refusing path answers where it refuses, anything, which nothing reads.
#[doc(hidden)]
#[macro_export]
macro_rules! __fast_nothing {
    (i32) => {
        0
    };
    (f64) => {
        0.0
    };
    (bool) => {
        false
    };
    (Value) => {
        $crate::Value::UNDEFINED
    };
}

/// The [`FastType`] of an answer, none being [`FastType::Void`].
#[doc(hidden)]
#[macro_export]
macro_rules! __fast_answer {
    () => {
        $crate::host::FastType::Void
    };
    ($ty:ident) => {
        $crate::__fast_type!($ty)
    };
}

/// A host function's fast path as its slot keeps it, with its receiver's class.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Fast {
    pub(crate) call: FastCall,
    pub(crate) receiver: Option<crate::host::HostClass>,
    /// The classes of its object arguments ([`FastType::Object`]), in order, no class after them.
    pub(crate) objects: [crate::host::HostClass; FastCall::MOST_INTEGERS],
}

/// One entry.
enum Slot {
    /// Nothing here, and the next free index.
    Free(u32),
    /// A closure a function object fronts, and its fast path if any.
    Held(Rc<HostCall>, Option<Fast>),
    /// A spec function with its receiver's class and that class's depth.
    ///
    /// Fixed for the function, so each call's check is one flat table load
    /// ([`Classes::extends_at`]).
    ///
    /// [`Classes::extends_at`]: crate::host::class::Classes::extends_at
    Spec(&'static HostFunctionSpec, Option<Receiver>),
}

/// The class a spec's receiver must be of, and how deep that class is.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Receiver {
    pub(crate) class: crate::host::HostClass,
    pub(crate) depth: u32,
}

impl std::fmt::Debug for Slot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Free(next) => write!(f, "Free({next})"),
            Self::Held(..) => f.write_str("Held"),
            Self::Spec(spec, _) => write!(f, "Spec({})", spec.name),
        }
    }
}

/// What a slot runs, as the trampoline takes it out.
pub(crate) enum Body {
    /// A closure, as a fresh reference, so that calling it does not hold the engine.
    Closure(Rc<HostCall>),
    /// A spec and the class its receiver must be of.
    Spec(&'static HostFunctionSpec, Option<Receiver>),
}

/// Every host closure this engine holds.
#[derive(Debug, Default)]
pub(crate) struct Closures {
    /// The entries.
    slots: Vec<Slot>,
    /// The head of the free list, or [`NONE`].
    free: u32,
    /// How many of them have a fast path, asked with one load ([`Closures::any_fast`]).
    fast: u32,
    /// The host's word ([`Engine::set_host_data`]), an address kept as a number.
    ///
    /// [`Engine::set_host_data`]: crate::Engine::set_host_data
    data: usize,
}

impl Closures {
    /// An empty table. `free` is [`NONE`] rather than zero, which is a real index.
    pub(crate) fn new() -> Self {
        Self {
            slots: Vec::new(),
            free: NONE,
            fast: 0,
            data: 0,
        }
    }

    /// Keeps the host's word ([`Engine::set_host_data`]).
    ///
    /// [`Engine::set_host_data`]: crate::Engine::set_host_data
    pub(crate) fn set_data(&mut self, data: *mut ()) {
        self.data = data as usize;
    }

    /// The host's word.
    #[inline]
    pub(crate) fn data(&self) -> *mut () {
        self.data as *mut ()
    }

    /// Whether any host function here has a fast path.
    pub(crate) const fn any_fast(&self) -> bool {
        self.fast > 0
    }

    /// Takes a slot for `call`, and answers which.
    pub(crate) fn insert(&mut self, call: Rc<HostCall>, fast: Option<Fast>) -> u32 {
        self.take(Slot::Held(call, fast))
    }

    /// Takes a slot for a spec and its receiver's class, answering which.
    pub(crate) fn insert_spec(
        &mut self,
        spec: &'static HostFunctionSpec,
        receiver: Option<Receiver>,
    ) -> u32 {
        self.take(Slot::Spec(spec, receiver))
    }

    /// Puts an entry in the first free slot, or a new one.
    fn take(&mut self, slot: Slot) -> u32 {
        if Self::has_fast(&slot) {
            self.fast += 1;
        }
        match self.free {
            NONE => {
                self.slots.push(slot);
                u32::try_from(self.slots.len() - 1)
                    .expect("a host cannot hold four billion closures")
            }
            at => {
                let Slot::Free(next) = self.slots[at as usize] else {
                    unreachable!("the free list runs through free slots only")
                };
                self.free = next;
                self.slots[at as usize] = slot;
                at
            }
        }
    }

    /// Whether an entry has a fast path, which is what [`Closures::fast`] counts.
    const fn has_fast(slot: &Slot) -> bool {
        matches!(
            slot,
            Slot::Held(_, Some(_)) | Slot::Spec(HostFunctionSpec { fast: Some(_), .. }, _)
        )
    }

    /// What a slot runs.
    pub(crate) fn body(&self, at: u32) -> Option<Body> {
        match self.slots.get(at as usize) {
            Some(Slot::Held(call, _)) => Some(Body::Closure(Rc::clone(call))),
            Some(&Slot::Spec(spec, receiver)) => Some(Body::Spec(spec, receiver)),
            _ => None,
        }
    }

    /// The spec in a slot and its receiver's class, for direct entry ([`Engine::spec_of`]).
    ///
    /// [`Engine::spec_of`]: crate::Engine::spec_of
    pub(crate) fn spec(&self, at: u32) -> Option<(&'static HostFunctionSpec, Option<Receiver>)> {
        match self.slots.get(at as usize) {
            Some(&Slot::Spec(spec, receiver)) => Some((spec, receiver)),
            _ => None,
        }
    }

    /// The fast path of the function in a slot, if it has one.
    pub(crate) fn fast(&self, at: u32) -> Option<Fast> {
        match self.slots.get(at as usize) {
            Some(Slot::Held(_, fast)) => *fast,
            Some(&Slot::Spec(spec, receiver)) => spec.fast.map(|call| Fast {
                call,
                receiver: receiver.map(|held| held.class),
                objects: [crate::host::HostClass::default(); FastCall::MOST_INTEGERS],
            }),
            _ => None,
        }
    }

    /// Gives a slot back, dropping the closure with it.
    pub(crate) fn release(&mut self, at: u32) {
        let Some(slot) = self.slots.get(at as usize) else {
            return;
        };
        if matches!(slot, Slot::Free(_)) {
            return;
        }
        if Self::has_fast(slot) {
            self.fast -= 1;
        }
        let gone = std::mem::replace(&mut self.slots[at as usize], Slot::Free(self.free));
        self.free = at;
        // The closure's drop is the host's code, which the sweep runs.
        crate::host::door::quietly(move || drop(gone));
    }

    /// How many closures are held, for a memory report.
    pub(crate) fn len(&self) -> usize {
        let mut free = 0;
        let mut at = self.free;
        while at != NONE {
            free += 1;
            let Slot::Free(next) = self.slots[at as usize] else {
                break;
            };
            at = next;
        }
        self.slots.len() - free
    }
}

/// The one `fn` pointer every host function shares.
///
/// Reads its slot from the running native's state and runs the closure or spec there.
pub(crate) fn trampoline(
    engine: &mut crate::Engine,
    this: Value,
    args: &[Value],
) -> JsResult<Value> {
    let running = engine.running_native;
    let at = match *engine.objects.get(running).data() {
        crate::heap::object::ObjectData::Function { state, .. } => {
            slot_of(engine.functions.get(state))
        }
        _ => None,
    };
    let Some(body) = at.and_then(|at| engine.host_closures.body(at)) else {
        return engine.throw_type("this host function has been taken apart");
    };
    // Taken here, not in `in_host`, since the closure below holds the engine until the catch.
    let floor = std::mem::replace(&mut engine.root_floor, engine.roots.len());
    // The host's code runs behind a catch, so a panic stops only the program and marks the engine
    // dead ([`crate::Engine::is_dead`]).
    let running = std::panic::AssertUnwindSafe(|| match body {
        Body::Closure(call) => call(engine, this, args),
        Body::Spec(spec, receiver) => {
            // The receiver's brand is checked here, a wrong class being an "Illegal invocation".
            let word = match receiver {
                None => 0,
                Some(Receiver { class, depth }) => match this
                    .as_object()
                    .map(|object| engine.objects.get(object).data())
                {
                    Some(
                        &(crate::heap::object::ObjectData::Ordinary { class: own, word }
                        | crate::heap::object::ObjectData::HostExotic { class: own, word }),
                    ) if own == class || engine.host_classes.extends_at(own, class, depth) => word,
                    _ => return illegal_invocation(engine, this),
                },
            };
            (spec.call)(engine, this, word, args)
        }
    });
    let caught = std::panic::catch_unwind(running);
    engine.root_floor = floor;
    let Ok(answer) = caught else {
        return Err(engine.die());
    };
    match answer {
        Ok(value) => engine.door_answer(value, "a host function's result"),
        Err(thrown) => {
            engine.door_answer(thrown, "what a host function threw");
            engine.note_host_throw(thrown);
        }
    }
    answer
}

/// A spec's `call` entered by compiled code (`jit::runtime::spec_direct`), its receiver checked.
///
/// Behind the same catch, and the same door on what it answers.
pub(crate) fn run_spec(
    engine: &mut crate::Engine,
    spec: &'static HostFunctionSpec,
    this: Value,
    word: u64,
    args: &[Value],
) -> JsResult<Value> {
    let floor = std::mem::replace(&mut engine.root_floor, engine.roots.len());
    let running = std::panic::AssertUnwindSafe(|| (spec.call)(engine, this, word, args));
    let caught = std::panic::catch_unwind(running);
    engine.root_floor = floor;
    let Ok(answer) = caught else {
        return Err(engine.die());
    };
    match answer {
        Ok(value) => engine.door_answer(value, "a host function's result"),
        Err(thrown) => {
            engine.door_answer(thrown, "what a host function threw");
            engine.note_host_throw(thrown);
        }
    }
    answer
}

/// Checks a fast path fits both machines' argument registers, stopping the host at fault.
fn check_fast(fast: FastCall) {
    let arguments = fast.arguments();
    assert!(
        arguments.len() <= FastCall::MOST_ARGUMENTS,
        "a fast call takes at most {} arguments",
        FastCall::MOST_ARGUMENTS
    );
    let doubles = arguments
        .iter()
        .filter(|&&taken| taken == FastType::Float64)
        .count();
    assert!(
        doubles <= FastCall::MOST_DOUBLES,
        "a fast call takes at most {} doubles",
        FastCall::MOST_DOUBLES
    );
    // A path that may refuse takes where to say so in a general register after them. A text and
    // bytes take two each.
    let most = FastCall::MOST_INTEGERS - usize::from(fast.refuses());
    let words: usize = arguments.iter().map(|&taken| taken.words()).sum();
    assert!(
        words <= most,
        "a fast call takes at most {most} integers and booleans, a text or bytes two"
    );
    assert!(
        words + doubles <= FastCall::MOST_ARGUMENTS,
        "a fast call passes at most {} words and doubles",
        FastCall::MOST_ARGUMENTS
    );
    // The bytes a path writes are no other argument's, so none of its views may be the same.
    let written = arguments
        .iter()
        .filter(|&&taken| taken == FastType::BytesMut)
        .count();
    assert!(
        written == 0 || (written == 1 && !arguments.contains(&FastType::Bytes)),
        "a fast call writes the bytes of one view at most, and reads no other beside it"
    );
    assert!(
        !arguments.contains(&FastType::Void),
        "nothing is not an argument"
    );
    assert!(
        !arguments.contains(&FastType::Held),
        "a held value is an answer only"
    );
    assert!(
        !matches!(
            fast.result(),
            FastType::Text | FastType::Bytes | FastType::BytesMut | FastType::Object
        ),
        "a text, bytes or an object is an argument only"
    );
}

/// A receiver of the wrong class, an "Illegal invocation", after the host's security check.
///
/// See `Engine::set_security_check`. Out of line and cold, keeping the check one load and compare.
#[cold]
#[inline(never)]
fn illegal_invocation(engine: &mut crate::Engine, this: Value) -> JsResult<Value> {
    // Taken out for the length of the call, so that a check which calls such a function again does
    // not reenter itself, and put back unless the check replaced it.
    if let Some(mut check) = engine.host_classes.security_check.take() {
        let guard = engine.root_all(&[this]);
        let said = engine.in_host(|engine| check(engine, this));
        engine.unroot(guard);
        if engine.host_classes.security_check.is_none() {
            engine.host_classes.security_check = Some(check);
        }
        if let Err(thrown) = said {
            engine.door_answer(thrown, "what a host's security check threw");
            return Err(thrown);
        }
    }
    engine.throw_type_error(crate::message::Message::IllegalInvocation, &[])
}

/// Whether a function state is a host native, and if so which slot it holds.
///
/// Used by the sweep, a host function that did not survive gives its closure back.
pub(crate) fn slot_of(state: &crate::function::FunctionState) -> Option<u32> {
    match state.kind {
        crate::function::FunctionKind::Native { host, .. } => host,
        _ => None,
    }
}

/// Host functions.
impl crate::Engine {
    /// A function object whose body is a Rust closure.
    ///
    /// The closure may hold anything, but values it holds must be [`Persistent`],
    /// since the collector cannot see a raw [`Value`].
    ///
    /// [`Persistent`]: crate::host::Persistent
    pub fn make_host_function<F>(
        &mut self,
        name: &str,
        arity: u32,
        call: F,
    ) -> crate::heap::object::ObjectId
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        let at = self.host_closures.insert(Rc::new(call), None);
        self.native_over(name, arity, at)
    }

    /// A host function with a fast path that compiled code calls at a monomorphic site.
    ///
    /// The closure for every other call, `fast` where `receiver`'s class matches. Both must answer
    /// the same. Without `receiver`, `fast` gets zero for the word.
    ///
    /// # Panics
    /// If `fast` takes more than [`FastCall::MOST_ARGUMENTS`] arguments, more than
    /// [`FastCall::MOST_DOUBLES`] doubles or more than [`FastCall::MOST_INTEGERS`] integers and
    /// booleans, or nothing as an argument, or if `receiver` is not a class of this engine's.
    pub fn make_host_function_fast<F>(
        &mut self,
        name: &str,
        arity: u32,
        receiver: Option<crate::host::HostClass>,
        fast: FastCall,
        call: F,
    ) -> crate::heap::object::ObjectId
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        self.make_host_function_fast_of(name, arity, receiver, &[], fast, call)
    }

    /// [`Self::make_host_function_fast`] for a path taking objects of host classes
    /// ([`FastType::Object`]), `objects` their classes in order.
    ///
    /// An argument of that class, or of a class under it, is handed as its word, anything else
    /// makes the call the closure's.
    ///
    /// # Panics
    /// As [`Self::make_host_function_fast`] does, or where `objects` does not name one class for
    /// each object argument.
    pub fn make_host_function_fast_of<F>(
        &mut self,
        name: &str,
        arity: u32,
        receiver: Option<crate::host::HostClass>,
        objects: &[crate::host::HostClass],
        fast: FastCall,
        call: F,
    ) -> crate::heap::object::ObjectId
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        check_fast(fast);
        self.check_class(receiver);
        let wanted = fast
            .arguments()
            .iter()
            .filter(|&&taken| taken == FastType::Object)
            .count();
        assert_eq!(
            objects.len(),
            wanted,
            "a fast path's object arguments each need their class"
        );
        let mut classes = [crate::host::HostClass::default(); FastCall::MOST_INTEGERS];
        for (into, &class) in classes.iter_mut().zip(objects) {
            self.check_class(Some(class));
            *into = class;
        }
        let at = self.host_closures.insert(
            Rc::new(call),
            Some(Fast {
                call: fast,
                receiver,
                objects: classes,
            }),
        );
        self.native_over(name, arity, at)
    }

    /// A host function made from a `static` description ([`HostFunctionSpec`]).
    ///
    /// With `receiver`, `this` must be of that class or a subclass, else "Illegal invocation", and
    /// `call` gets its word. Its slot holds only references.
    ///
    /// # Panics
    /// As [`Engine::make_host_function_fast`](crate::Engine::make_host_function_fast) does, where
    /// the spec's fast path takes what a fast call may not, or if `receiver` is not a class of this
    /// engine's.
    pub fn make_host_function_from(
        &mut self,
        spec: &'static HostFunctionSpec,
        receiver: Option<crate::host::HostClass>,
    ) -> crate::heap::object::ObjectId {
        if let Some(fast) = spec.fast {
            check_fast(fast);
            assert!(
                !fast.arguments().contains(&FastType::Object),
                "a spec's fast path takes no object, whose class it cannot name"
            );
        }
        self.check_class(receiver);
        let receiver = receiver.map(|class| Receiver {
            class,
            depth: self.host_classes.depth(class) as u32,
        });
        let at = self.host_closures.insert_spec(spec, receiver);
        self.native_over(spec.name, spec.length, at)
    }

    /// A host function made from `spec`, defined on `object` under the spec's name, not enumerable.
    pub fn host_method_from(
        &mut self,
        object: crate::heap::object::ObjectId,
        spec: &'static HostFunctionSpec,
        receiver: Option<crate::host::HostClass>,
    ) {
        self.door_object(object);
        let function = self.make_host_function_from(spec, receiver);
        let key = self.key(spec.name);
        self.define_builtin(object, key, Value::object(function.raw()));
    }

    /// Stops the host where it handed in a class not of this engine's.
    fn check_class(&self, receiver: Option<crate::host::HostClass>) {
        if let Some(class) = receiver {
            let _ = self.host_classes.get(class);
        }
    }

    /// The function object over a table slot, its native the trampoline.
    fn native_over(&mut self, name: &str, arity: u32, at: u32) -> crate::heap::object::ObjectId {
        let function = self.make_native(name, arity, trampoline);
        if let crate::heap::object::ObjectData::Function { state, .. } =
            *self.objects.get(function).data()
            && let crate::function::FunctionKind::Native { host, .. } =
                &mut self.functions.get_mut(state).kind
        {
            *host = Some(at);
        }
        function
    }

    /// A host function of a closure, defined on the global object under `name`, not enumerable.
    ///
    /// The closure counterpart of [`Api::host_function`].
    ///
    /// [`Api::host_function`]: crate::Api::host_function
    pub fn define_host_function<F>(&mut self, name: &str, arity: u32, call: F)
    where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        let function = self.make_host_function(name, arity, call);
        let global = self.realm.global;
        let key = self.key(name);
        self.define_builtin(global, key, Value::object(function.raw()));
    }

    /// A host function of a closure, defined on `object` under `name`, not enumerable.
    pub fn host_method<F>(
        &mut self,
        object: crate::heap::object::ObjectId,
        name: &str,
        arity: u32,
        call: F,
    ) where
        F: Fn(&mut crate::Engine, Value, &[Value]) -> JsResult<Value> + 'static,
    {
        self.door_object(object);
        let function = self.make_host_function(name, arity, call);
        let key = self.key(name);
        self.define_builtin(object, key, Value::object(function.raw()));
    }

    /// The spec a function is made from and its receiver's class, for direct entry.
    ///
    /// `jit::build`'s `direct_spec`. `None` otherwise, or with
    /// [`Config::fast_host_calls`] off (`ROCKJUMPER_HOST_FAST_CALLS=0`).
    ///
    /// [`Config::fast_host_calls`]: crate::host::Config::fast_host_calls
    pub(crate) fn spec_of(
        &self,
        function: crate::heap::object::ObjectId,
    ) -> Option<(&'static HostFunctionSpec, Option<Receiver>)> {
        if !self.config.fast_host_calls {
            return None;
        }
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.objects.try_get(function)?.data()
        else {
            return None;
        };
        let slot = slot_of(self.functions.get(state))?;
        self.host_closures.spec(slot)
    }

    /// Whether `function` is a host's, one made by `Engine::make_host_function` or from a spec.
    #[cfg(any(unix, windows))]
    pub(crate) fn is_host_function(&self, function: crate::heap::object::ObjectId) -> bool {
        matches!(self.objects.try_get(function).map(super::super::heap::object::Object::data), Some(&crate::heap::object::ObjectData::Function { state, .. }) if slot_of(self.functions.get(state)).is_some())
    }

    /// A host function's fast path for compiled code (`jit::build`'s `fast_host_call`).
    ///
    /// `None` with [`Config::fast_host_calls`] off, which calls the closure instead.
    ///
    /// [`Config::fast_host_calls`]: crate::host::Config::fast_host_calls
    pub(crate) fn fast_host_of(&self, function: crate::heap::object::ObjectId) -> Option<Fast> {
        if !self.config.fast_host_calls {
            return None;
        }
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.objects.try_get(function)?.data()
        else {
            return None;
        };
        let slot = slot_of(self.functions.get(state))?;
        self.host_closures.fast(slot)
    }

    /// A host function's fast path run from the interpreter, else `None` for the closure.
    ///
    /// Under the conditions compiled code checks (`jit::build::Builder::fast_call`), each argument
    /// already its kind, sparing the boundary's whole cost.
    pub(crate) fn fast_host_run(
        &self,
        function: crate::heap::object::ObjectId,
        this: Value,
        args: &[Value],
    ) -> Option<Value> {
        // Every engine with no fast path at all answers here, before anything is read.
        if !self.host_closures.any_fast() {
            return None;
        }
        let crate::heap::object::ObjectData::Function { state, .. } =
            *self.objects.try_get(function)?.data()
        else {
            return None;
        };
        self.fast_host_at(slot_of(self.functions.get(state))?, function, this, args)
    }

    /// The same, for a caller that already knows the slot.
    pub(crate) fn fast_host_at(
        &self,
        slot: u32,
        function: crate::heap::object::ObjectId,
        this: Value,
        args: &[Value],
    ) -> Option<Value> {
        let fast = self.host_closures.fast(slot)?;
        self.fast_host_with(fast, function, this, args)
    }

    /// The call itself, once the path is in hand.
    fn fast_host_with(
        &self,
        fast: Fast,
        function: crate::heap::object::ObjectId,
        this: Value,
        args: &[Value],
    ) -> Option<Value> {
        // With `ROCKJUMPER_HOST_FAST_CALLS=0` the closure takes every call (`cargo bench -p rockjumper
        // --bench embedding`).
        if !self.config.fast_host_calls {
            return None;
        }
        // A stress run keeps its collection points, so the closure takes the call.
        if self.gc_pending && self.stressing_gc() {
            return None;
        }
        if let Some(field) = fast.call.reads_field() {
            // Read as the spec's `call` reads it, which is what answers anything else, a receiver
            // that is not an instance, and a call with arguments.
            if !args.is_empty() || !this.is_object() {
                return None;
            }
            return self
                .host_field(
                    crate::heap::object::ObjectId::from_raw(this.as_handle()),
                    fast.receiver?,
                    field as usize,
                )
                .ok();
        }
        let taken = fast.call.arguments();
        if taken.len() != args.len() {
            return None;
        }
        let word = match fast.receiver {
            Some(class) => self.host_word_of(this, class)?,
            None => 0,
        };
        let mut held = [0.0f64; FastCall::MOST_ARGUMENTS];
        for (at, (&value, &kind)) in args.iter().zip(taken).enumerate() {
            held[at] = match kind {
                FastType::Int32 => {
                    let number = value.to_number()?;
                    // The path takes an `i32`. Compiled code converts with `ToInt32`, which for a
                    // number is this truncation and for anything else could run a line.
                    f64::from(crate::numeric::to_int32(number))
                }
                FastType::Float64 => value.to_number()?,
                FastType::Bool => f64::from(u8::from(value.to_boolean_fast()?)),
                // The ordinary path for what is read where it is, which only compiled code hands.
                FastType::Void
                | FastType::Held
                | FastType::Text
                | FastType::Bytes
                | FastType::BytesMut
                | FastType::Object => return None,
            };
        }
        // A path that refuses leaves the call to the closure, as one that does not apply does.
        // Named while it runs, for a CPU profile (`os::sampler`), no program runs under it.
        self.stacks.fast.set(function);
        let answer = fast.call.run_uniform(word, &held[..taken.len()]);
        self.stacks.fast.set(crate::heap::object::ObjectId::NONE);
        let answer = answer?;
        Some(match fast.call.result() {
            FastType::Int32 => Value::int(answer as i32),
            FastType::Float64 => Value::number(answer),
            FastType::Bool => Value::bool(answer != 0.0),
            FastType::Held => Value::from_bits(answer.to_bits()),
            FastType::Void
            | FastType::Text
            | FastType::Bytes
            | FastType::BytesMut
            | FastType::Object => Value::UNDEFINED,
        })
    }

    /// How many host functions' bodies this engine holds, one slot each, for a memory report.
    #[must_use]
    pub fn host_closure_count(&self) -> usize {
        self.host_closures.len()
    }

    /// Gives back the closure of every host function that did not survive a collection.
    ///
    /// Called from the sweep with the slots the dead functions named.
    pub(crate) fn release_host_closures(&mut self, slots: &[u32]) {
        for &at in slots {
            self.host_closures.release(at);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    crate::fast_fn! {
        /// A never-called fast path, which makes a spec one with a fast path.
        fn never(word: u64) -> f64 {
            word as f64
        }
    }

    static WITH_FAST: HostFunctionSpec = HostFunctionSpec {
        name: "withFast",
        length: 0,
        call: |_, _, _, _| Ok(Value::UNDEFINED),
        fast: Some(never),
    };
    static WITHOUT: HostFunctionSpec = HostFunctionSpec {
        name: "without",
        length: 0,
        call: |_, _, _, _| Ok(Value::UNDEFINED),
        fast: None,
    };

    #[test]
    fn the_count_of_fast_paths_follows_specs() {
        let mut table = Closures::new();
        let plain = table.insert_spec(&WITHOUT, None);
        assert!(!table.any_fast(), "a spec with no fast path is not counted");
        let fast = table.insert_spec(&WITH_FAST, None);
        assert!(table.any_fast());
        assert!(table.fast(fast).is_some() && table.fast(plain).is_none());
        table.release(fast);
        assert!(!table.any_fast(), "and the count goes back with its slot");
        table.release(fast);
        assert!(
            !table.any_fast(),
            "a slot given back twice is given back once"
        );
        assert_eq!(table.len(), 1);
    }
}
