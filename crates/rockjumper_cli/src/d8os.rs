// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The shell's `os` object, for directories, environment variables and running programs.
//!
//! `os.system` exists only with `--enable-os-system`.

use std::sync::atomic::{AtomicBool, Ordering};

use rockjumper::{Api, Engine, JsResult, Value};

/// `--enable-os-system`.
static SYSTEM: AtomicBool = AtomicBool::new(false);

pub(crate) fn set_enable_system(on: bool) {
    SYSTEM.store(on, Ordering::Relaxed);
}

/// Throws a plain `Error` with the message.
fn fail<T>(engine: &mut Engine, message: &str) -> JsResult<T> {
    Err(engine.plain_error(message))
}

/// The message of the last failed system call, from `strerror`.
#[cfg_attr(
    unix,
    expect(
        clippy::multiple_unsafe_ops_per_block,
        reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
    )
)]
fn strerror(code: i32) -> String {
    #[cfg(unix)]
    {
        // SAFETY: `strerror` answers a NUL-terminated string that stays valid until the next call
        // from this thread, and it is copied out at once.
        unsafe {
            std::ffi::CStr::from_ptr(libc::strerror(code))
                .to_string_lossy()
                .into_owned()
        }
    }
    #[cfg(not(unix))]
    {
        std::io::Error::from_raw_os_error(code).to_string()
    }
}

/// An argument converted to a string.
fn text(engine: &mut Engine, args: &[Value], at: usize) -> JsResult<String> {
    engine.to_rust_string(args.get(at).copied().unwrap_or(Value::UNDEFINED))
}

/// Whether a value is an array, as `Array.isArray` says.
fn is_array(engine: &mut Engine, value: Value) -> bool {
    let global = engine.global_object();
    let (array, is_array) = (engine.key("Array"), engine.key("isArray"));
    let Ok(array) = engine.get(global, array) else {
        return false;
    };
    let Ok(is_array) = engine.get_on_value(array, is_array) else {
        return false;
    };
    Api::call(engine, is_array, array, &[value]).is_ok_and(|answer| answer == Value::TRUE)
}

/// Puts `os` on the global.
pub(crate) fn install(engine: &mut Engine) {
    let os = engine.new_ordinary_object();
    if SYSTEM.load(Ordering::Relaxed) {
        engine.method(os, "system", 4, system);
    }
    engine.method(os, "setenv", 2, setenv);
    engine.method(os, "unsetenv", 1, unsetenv);
    engine.method(os, "umask", 1, umask);
    engine.method(os, "mkdirp", 2, mkdirp);
    engine.method(os, "rmdir", 1, rmdir);
    engine.method(os, "chdir", 1, chdir);
    let name = engine.string_value(if cfg!(target_os = "macos") {
        "macos"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else if cfg!(target_os = "android") {
        "android"
    } else if cfg!(target_os = "linux") {
        "linux"
    } else {
        "unknown"
    });
    let key = engine.key("name");
    engine.define_builtin(os, key, name);
    let path = std::env::current_exe().map_or_default(|path| path.to_string_lossy().into_owned());
    let path = engine.string_value(&path);
    let key = engine.key("d8Path");
    engine.define_builtin(os, key, path);
    let global = engine.global_object();
    let key = engine.key("os");
    engine.define_builtin(global, key, Value::from_object(os));
}

fn chdir(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    if args.len() != 1 {
        return fail(engine, "chdir() takes one argument");
    }
    let directory = text(engine, args, 0)?;
    if std::env::set_current_dir(&directory).is_err() {
        return fail(engine, "os.chdir(): Failed to change directory");
    }
    Ok(Value::UNDEFINED)
}

fn rmdir(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    if args.len() != 1 {
        return fail(engine, "rmdir() takes one arguments");
    }
    let directory = text(engine, args, 0)?;
    // The result of `rmdir` is ignored.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a directory left behind only takes space"
    )]
    let _ = std::fs::remove_dir(directory);
    Ok(Value::UNDEFINED)
}

fn setenv(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    if args.len() != 2 {
        return fail(engine, "setenv() takes two arguments");
    }
    let name = text(engine, args, 0)?;
    let value = text(engine, args, 1)?;
    // `setenv(3)` quietly refuses these, Rust's `set_var` would panic.
    if !name.is_empty() && !name.contains(['=', '\0']) && !value.contains('\0') {
        // SAFETY: no other thread reads the environment while a native function runs.
        unsafe { std::env::set_var(name, value) };
    }
    Ok(Value::UNDEFINED)
}

fn unsetenv(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    if args.len() != 1 {
        return fail(engine, "unsetenv() takes one argument");
    }
    let name = text(engine, args, 0)?;
    if !name.is_empty() && !name.contains(['=', '\0']) {
        // SAFETY: as in `setenv`.
        unsafe { std::env::remove_var(name) };
    }
    Ok(Value::UNDEFINED)
}

fn umask(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    if args.len() != 1 {
        return fail(engine, "umask() takes one argument");
    }
    if !args[0].is_number() {
        return fail(engine, "umask() argument must be numeric");
    }
    let mask = engine.to_int32(args[0])?;
    #[cfg(unix)]
    {
        // SAFETY: `umask` only swaps the process's file creation mask.
        let previous = unsafe { libc::umask(mask as libc::mode_t) };
        #[cfg_attr(
            target_os = "macos",
            expect(
                clippy::cast_lossless,
                reason = "`mode_t` is a `u16` here and a `u32` on Linux. Only the first widens"
            )
        )]
        let previous = previous as i32;
        Ok(Value::int(previous))
    }
    #[cfg(not(unix))]
    {
        let _ = mask;
        Ok(Value::int(0))
    }
}

/// `mkdir(2)`, returning the error number on failure.
fn mkdir(path: &str, mode: u32) -> Result<(), i32> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .mode(mode)
            .create(path)
            .map_err(|error| error.raw_os_error().unwrap_or(libc::EIO))
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        std::fs::create_dir(path).map_err(|error| error.raw_os_error().unwrap_or(5))
    }
}

/// Ok if the path is a directory, which lets `mkdirp` succeed on an existing name.
fn is_directory(path: &str) -> Result<(), i32> {
    match std::fs::metadata(path) {
        Ok(found) if found.is_dir() => Ok(()),
        Ok(_) => Err(libc_eexist()),
        Err(error) => Err(error.raw_os_error().unwrap_or_else(libc_eexist)),
    }
}

fn libc_eexist() -> i32 {
    #[cfg(unix)]
    {
        libc::EEXIST
    }
    #[cfg(not(unix))]
    {
        80
    }
}

fn libc_enoent() -> i32 {
    #[cfg(unix)]
    {
        libc::ENOENT
    }
    #[cfg(not(unix))]
    {
        2
    }
}

/// `mkdirp`, makes the directory and any missing parents. An existing one is no error.
fn make_all(path: &str, mode: u32) -> Result<(), i32> {
    match mkdir(path, mode) {
        Ok(()) => Ok(()),
        Err(code) if code == libc_eexist() => is_directory(path),
        Err(code) if code == libc_enoent() => {
            let Some(slash) = path.rfind('/') else {
                return Err(code);
            };
            make_all(&path[..slash], mode)?;
            match mkdir(path, mode) {
                Ok(()) => Ok(()),
                Err(code) if code == libc_eexist() => is_directory(path),
                Err(code) => Err(code),
            }
        }
        Err(code) => Err(code),
    }
}

fn mkdirp(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    let mut mode = 0o777;
    match args.len() {
        2 if args[1].is_number() => mode = engine.to_int32(args[1])? as u32,
        2 => return fail(engine, "mkdirp() second argument must be numeric"),
        1 => {}
        _ => return fail(engine, "mkdirp() takes one or two arguments"),
    }
    let directory = text(engine, args, 0)?;
    match make_all(&directory, mode) {
        Ok(()) => Ok(Value::UNDEFINED),
        Err(code) => fail(engine, &strerror(code)),
    }
}

/// `os.system(command, arguments, readTimeout, totalTimeout)`, returning the program's stdout.
///
/// Throws if the program fails or times out.
fn system(engine: &mut Engine, _: Value, args: &[Value]) -> JsResult {
    use std::io::Read;
    use std::time::{Duration, Instant};

    let (mut read_timeout, mut total_timeout) = (-1, -1);
    if args.len() > 3 {
        if !args[3].is_number() {
            return fail(engine, "system: Argument 4 must be a number");
        }
        total_timeout = engine.to_int32(args[3])?;
    }
    if args.len() > 2 {
        if !args[2].is_number() {
            return fail(engine, "system: Argument 3 must be a number");
        }
        read_timeout = engine.to_int32(args[2])?;
    }
    let mut words = Vec::new();
    let mut listed = Vec::new();
    if args.len() > 1 {
        let Some(list) = args[1].as_object().filter(|_| is_array(engine, args[1])) else {
            return fail(engine, "system: Argument 2 must be an array");
        };
        let length_key = engine.key("length");
        let length = engine.get(list, length_key)?;
        let length = Api::to_length(engine, length)? as usize;
        if length > 1000 {
            return fail(engine, "Too many arguments to system()");
        }
        listed.resize(length, Value::UNDEFINED);
        for (index, slot) in listed.iter_mut().enumerate() {
            let key = engine.key(&index.to_string());
            *slot = engine.get(list, key)?;
            // Rooted while getters and conversions run, since only this list holds it.
            engine.root(*slot);
        }
    }
    if args.is_empty() {
        return fail(engine, "Too few arguments to system()");
    }
    let program = text(engine, args, 0)?;
    for value in listed {
        words.push(engine.to_rust_string(value)?);
    }

    let started = Instant::now();
    let mut child = match std::process::Command::new(&program)
        .args(&words)
        .stdout(std::process::Stdio::piped())
        .spawn()
    {
        Ok(child) => child,
        Err(error) => return fail(engine, &strerror(error.raw_os_error().unwrap_or(0))),
    };
    let Some(mut pipe) = child.stdout.take() else {
        return fail(engine, "pipe syscall failed.");
    };
    let (sender, receiver) = std::sync::mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        let mut buffer = [0u8; 4096];
        while let Ok(count) = pipe.read(&mut buffer) {
            if count == 0 || sender.send(buffer[..count].to_vec()).is_err() {
                break;
            }
        }
    });
    // Each read waits for the shorter of the read timeout and the time left. Negative is no limit.
    let wait = |read: i32, total: i32| -> Option<Duration> {
        let left = (total >= 0)
            .then(|| Duration::from_millis(total as u64).saturating_sub(started.elapsed()));
        let one = (read >= 0).then(|| Duration::from_millis(read as u64));
        match (left, one) {
            (Some(left), Some(one)) => Some(left.min(one)),
            (left, one) => left.or(one),
        }
    };
    let mut output = Vec::new();
    loop {
        let chunk = match wait(read_timeout, total_timeout) {
            Some(limit) => receiver
                .recv_timeout(limit)
                .map_err(|error| matches!(error, std::sync::mpsc::RecvTimeoutError::Timeout)),
            None => receiver.recv().map_err(|std::sync::mpsc::RecvError| false),
        };
        match chunk {
            Ok(bytes) => output.extend_from_slice(&bytes),
            Err(true) => {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a child that has already exited needs no kill"
                )]
                let _ = child.kill();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the child is reaped whatever it ended with"
                )]
                let _ = child.wait();
                return fail(engine, "Timed out waiting for output");
            }
            Err(false) => break,
        }
    }
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None)
                if total_timeout >= 0
                    && started.elapsed() > Duration::from_millis(total_timeout as u64) =>
            {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a child that has already exited needs no kill"
                )]
                let _ = child.kill();
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "the child is reaped whatever it ended with"
                )]
                let _ = child.wait();
                return fail(engine, "Timed out waiting for process to terminate");
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(1)),
            Err(error) => return fail(engine, &strerror(error.raw_os_error().unwrap_or(0))),
        }
    };
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return fail(engine, &format!("Child killed by signal {signal}"));
        }
    }
    if let Some(code) = status.code().filter(|&code| code != 0) {
        return fail(engine, &format!("Child exited with status {code}"));
    }
    crate::host::shell_string(engine, &String::from_utf8_lossy(&output))
}
