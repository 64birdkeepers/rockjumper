// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The calling convention between Rust and generated code, as attributes and types.

/// The convention of every call between Rust and generated code, as an attribute.
///
/// AAPCS64 on arm64 and System V on every x86-64, Windows included. Such a function's type is
/// [`jit_fn!`](crate::jit_fn)'s.
///
/// # Examples
/// ```
/// #![feature(macro_attr)]
/// #[rockjumper_jit::jit_abi]
/// unsafe fn call(_engine: *mut core::ffi::c_void, callee: u64) -> u64 {
///     callee
/// }
/// ```
#[cfg(target_arch = "x86_64")]
#[macro_export]
macro_rules! jit_abi {
    attr() ($(#[$meta:meta])* $vis:vis unsafe fn $($rest:tt)*) => {
        $(#[$meta])* $vis unsafe extern "sysv64" fn $($rest)*
    };
    attr() ($(#[$meta:meta])* $vis:vis fn $($rest:tt)*) => {
        $(#[$meta])* $vis extern "sysv64" fn $($rest)*
    };
}

/// The convention of every call between Rust and generated code, as an attribute.
///
/// AAPCS64 on arm64 and System V on every x86-64, Windows included. Such a function's type is
/// [`jit_fn!`](crate::jit_fn)'s.
///
/// # Examples
/// ```
/// #![feature(macro_attr)]
/// #[rockjumper_jit::jit_abi]
/// unsafe fn call(_engine: *mut core::ffi::c_void, callee: u64) -> u64 {
///     callee
/// }
/// ```
#[cfg(not(target_arch = "x86_64"))]
#[macro_export]
macro_rules! jit_abi {
    attr() ($(#[$meta:meta])* $vis:vis unsafe fn $($rest:tt)*) => {
        $(#[$meta])* $vis unsafe extern "C" fn $($rest)*
    };
    attr() ($(#[$meta:meta])* $vis:vis fn $($rest:tt)*) => {
        $(#[$meta])* $vis extern "C" fn $($rest)*
    };
}

/// A [`jit_abi`] function declared by a function-like macro.
///
/// For a crate without the attribute-macro feature, as a host's fast path (`rockjumper::fast_fn!`).
#[cfg(target_arch = "x86_64")]
#[macro_export]
macro_rules! jit_function {
    ($(#[$meta:meta])* $vis:vis fn $($rest:tt)*) => {
        $(#[$meta])* $vis extern "sysv64" fn $($rest)*
    };
}

/// A [`jit_abi`] function declared by a function-like macro.
///
/// For a crate without the attribute-macro feature, as a host's fast path (`rockjumper::fast_fn!`).
#[cfg(not(target_arch = "x86_64"))]
#[macro_export]
macro_rules! jit_function {
    ($(#[$meta:meta])* $vis:vis fn $($rest:tt)*) => {
        $(#[$meta])* $vis extern "C" fn $($rest)*
    };
}

/// The type of a [`jit_abi`] function, or of generated code Rust calls.
///
/// `jit_fn!(unsafe fn(u64) -> u64)` is `unsafe extern "sysv64" fn(u64) -> u64` on x86-64 and
/// `unsafe extern "C" fn(u64) -> u64` elsewhere.
#[cfg(target_arch = "x86_64")]
#[macro_export]
macro_rules! jit_fn {
    (unsafe fn($($argument:ty),* $(,)?) $(-> $answer:ty)?) => {
        unsafe extern "sysv64" fn($($argument),*) $(-> $answer)?
    };
    (fn($($argument:ty),* $(,)?) $(-> $answer:ty)?) => {
        extern "sysv64" fn($($argument),*) $(-> $answer)?
    };
}

/// The type of a [`jit_abi`] function, or of generated code Rust calls.
///
/// `jit_fn!(unsafe fn(u64) -> u64)` is `unsafe extern "sysv64" fn(u64) -> u64` on x86-64 and
/// `unsafe extern "C" fn(u64) -> u64` elsewhere.
#[cfg(not(target_arch = "x86_64"))]
#[macro_export]
macro_rules! jit_fn {
    (unsafe fn($($argument:ty),* $(,)?) $(-> $answer:ty)?) => {
        unsafe extern "C" fn($($argument),*) $(-> $answer)?
    };
    (fn($($argument:ty),* $(,)?) $(-> $answer:ty)?) => {
        extern "C" fn($($argument),*) $(-> $answer)?
    };
}
