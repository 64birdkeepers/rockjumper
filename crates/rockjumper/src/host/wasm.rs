// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! WebAssembly the host hands bytes to.
//!
//! The streaming APIs take a `Response`, which the host's bindings read. These turn the bytes into
//! a `WebAssembly.Module` with the page's options, and a module and imports into an instance,
//! without a program's `WebAssembly` global, which the page may have replaced.

use crate::value::Value;
use crate::wasm::types::ValType;
use crate::{Engine, JsResult};

/// Whether this build has the switches that remove compiled WebAssembly's checks.
///
/// `ROCKJUMPER_WASM_BOUNDS=0` and `ROCKJUMPER_WASM_POLL=0`, only with `test-util`, so no
/// environment can remove an embedder build's bounds checks.
pub const RECKLESS_WASM: bool = cfg!(feature = "test-util");

/// The compile options a page can give, as the host read them.
#[derive(Clone, Debug, Default)]
pub struct WasmOptions {
    /// `builtins`, the builtin sets a module's imports may name, `"js-string"` the one there is.
    pub builtins: Vec<String>,
    /// `importedStringConstants`, the module name whose imports are string constants.
    pub imported_string_constants: Option<String>,
}

/// WebAssembly modules from bytes.
impl Engine {
    /// How many entries of each kind the WebAssembly store holds alive, and what it collected.
    ///
    /// For a host's memory diagnostics. All zero for an engine that never made a module.
    #[must_use]
    pub fn wasm_store_counts(&self) -> crate::wasm::runtime::StoreCounts {
        crate::wasm::runtime::store_counts(self)
    }

    /// Compiles bytes into a `WebAssembly.Module` of the running realm, as `compileStreaming` does.
    ///
    /// Refused by the host's code generation hook as `WebAssembly.compile` is.
    ///
    /// # Errors
    /// A `CompileError` for bytes that are not a valid module, or that the options make invalid.
    pub fn compile_wasm(&mut self, bytes: &[u8], options: &WasmOptions) -> JsResult {
        let options = crate::wasm::strings::CompileOptions {
            js_string: options
                .builtins
                .iter()
                .any(|name| name == crate::wasm::strings::SET),
            imported_strings: options
                .imported_string_constants
                .as_deref()
                .map(std::rc::Rc::from),
        };
        crate::builtins::wasm::compile_bytes(self, bytes, options)
    }

    /// Instantiates a `WebAssembly.Module` against an imports object.
    ///
    /// As `instantiateStreaming` does, answering the `WebAssembly.Instance`.
    ///
    /// # Errors
    /// A `TypeError` for a non-module or non-object imports, a `LinkError` for imports that do not
    /// fit, a `RuntimeError` for a trapping start function.
    pub fn instantiate_wasm(&mut self, module: Value, imports: Value) -> JsResult {
        self.door(module);
        self.door(imports);
        crate::builtins::wasm::instantiate_value(self, module, imports)
    }

    /// The compile options an options object gives, as `WebAssembly.compile` reads them.
    ///
    /// `builtins`, then `importedStringConstants`.
    ///
    /// # Errors
    /// Whatever reading the members threw, and a `TypeError` for a non-object options value.
    pub fn wasm_compile_options(&mut self, value: Value) -> JsResult<WasmOptions> {
        self.door(value);
        let options = crate::builtins::wasm::compile_options(self, value)?;
        let mut builtins = Vec::new();
        if options.js_string {
            builtins.push(crate::wasm::strings::SET.to_string());
        }
        Ok(WasmOptions {
            builtins,
            imported_string_constants: options.imported_strings.as_deref().map(str::to_owned),
        })
    }

    /// A module as bytes another engine of this build can remake it from.
    ///
    /// What `d8.wasm.serializeModule` gives. No machine code, which belongs to its engine.
    #[must_use]
    pub fn wasm_serialize_module(&self, module: Value) -> Option<Vec<u8>> {
        self.door(module);
        let index = crate::builtins::wasm::module_index(self, module)?;
        let compiled = &self.wasm().modules[index as usize];
        let options = &compiled.options;
        let mut out = Vec::with_capacity(SERIALIZED_HEADER + 64);
        out.extend_from_slice(&SERIALIZED_MAGIC);
        out.extend_from_slice(&SERIALIZED_VERSION.to_le_bytes());
        out.extend_from_slice(&(compiled.wire.len() as u64).to_le_bytes());
        out.extend_from_slice(&crate::wasm::runtime::rapidhash(&compiled.wire).to_le_bytes());
        out.push(u8::from(options.js_string));
        let strings = options
            .imported_strings
            .as_deref()
            .map_or(&[][..], str::as_bytes);
        out.push(u8::from(options.imported_strings.is_some()));
        out.extend_from_slice(&(strings.len() as u32).to_le_bytes());
        out.extend_from_slice(strings);
        let check = crate::wasm::runtime::rapidhash(&out);
        out.extend_from_slice(&check.to_le_bytes());
        Some(out)
    }

    /// A module made again from [`Self::wasm_serialize_module`]'s bytes and its source bytes.
    ///
    /// Bytes other than what serializing made are refused as manipulated, and the options must
    /// match.
    ///
    /// # Errors
    /// [`DeserializeError`] for bytes or options not this module's, and with what compiling threw.
    pub fn wasm_deserialize_module(
        &mut self,
        serialized: &[u8],
        wire: &[u8],
        options: &WasmOptions,
    ) -> Result<Value, DeserializeError> {
        let Some(header) = SerializedHeader::read(serialized) else {
            return Err(DeserializeError::MANIPULATED);
        };
        if header.wire_length != wire.len() as u64
            || header.wire_hash != crate::wasm::runtime::rapidhash(wire)
        {
            return Err(DeserializeError::MANIPULATED);
        }
        let js_string = options
            .builtins
            .iter()
            .any(|name| name == crate::wasm::strings::SET);
        if header.js_string != js_string
            || header.imported_strings.as_deref() != options.imported_string_constants.as_deref()
        {
            return Err(DeserializeError::OPTIONS);
        }
        self.compile_wasm(wire, options)
            .map_err(|thrown| DeserializeError {
                kind: DeserializeErrorKind::Compile(thrown),
            })
    }
}

/// What a shell's natives ask of WebAssembly, `%GetWasmExceptionTagId` and its kin.
///
/// For tests of exceptions and of objects only a module could make.
#[doc(hidden)]
impl Engine {
    /// Which of an instance's tags an exception was thrown with (`%GetWasmExceptionTagId`).
    ///
    /// Its index in the tag space, imports first. `None` where any of the three is not one.
    #[must_use]
    pub fn wasm_exception_tag_index(&self, exception: Value, instance: Value) -> Option<u32> {
        self.door(exception);
        self.door(instance);
        let exception = crate::wasm::runtime::exception_of(self, exception)?;
        let instance = crate::wasm::runtime::instance_of(self, instance)?;
        let tag = self.wasm().exceptions[exception as usize].tag;
        let tags = &self.wasm().instances[instance as usize].tags;
        tags.iter()
            .position(|&held| held == tag)
            .map(|at| at as u32)
    }

    /// What an exception carries.
    ///
    /// A number in 16-bit halves, high first, four for 64 bits, eight for a vector, and a reference
    /// as itself.
    pub fn wasm_exception_values(&mut self, exception: Value) -> Option<Value> {
        self.door(exception);
        let index = crate::wasm::runtime::exception_of(self, exception)?;
        let held = &self.wasm().exceptions[index as usize];
        let signature = self.wasm().tags[held.tag as usize].signature.clone();
        let (nums, refs) = (held.nums.clone(), held.refs.clone());
        let mut values = Vec::new();
        let (mut num, mut reference) = (nums.iter(), refs.iter());
        let halves = |word: u32, values: &mut Vec<Value>| {
            values.push(Value::int((word >> 16) as i32));
            values.push(Value::int((word & 0xffff) as i32));
        };
        for kind in &signature.params {
            match kind {
                ValType::I32 | ValType::F32 => halves(*num.next()? as u32, &mut values),
                ValType::I64 | ValType::F64 => {
                    let bits = *num.next()?;
                    halves((bits >> 32) as u32, &mut values);
                    halves(bits as u32, &mut values);
                }
                ValType::V128 => {
                    let (low, high) = (*num.next()?, *num.next()?);
                    for lane in [
                        low as u32,
                        (low >> 32) as u32,
                        high as u32,
                        (high >> 32) as u32,
                    ] {
                        halves(lane, &mut values);
                    }
                }
                ValType::Ref(_) => {
                    let value = *reference.next()?;
                    values.push(crate::wasm::gc::externalise(self, value));
                }
            }
        }
        Some(Value::object(self.new_array(values).raw()))
    }

    /// A struct or array no program made.
    ///
    /// Of `(struct (field i64))` or a one-element `(array i64)`, for tests of how JavaScript treats
    /// one. `undefined` where the system refuses the address space the cells live in.
    pub fn wasm_test_aggregate(&mut self, array: bool) -> Value {
        const VALUE: u64 = 0x7aad_f00d_baad_f00d;
        // One type, extensible, a struct of one immutable i64, or an array of them.
        let bytes: &[u8] = if array {
            &[
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x06, 0x01, 0x50, 0x00, 0x5e,
                0x7e, 0x00,
            ]
        } else {
            &[
                0x00, 0x61, 0x73, 0x6d, 0x01, 0x00, 0x00, 0x00, 0x01, 0x07, 0x01, 0x50, 0x00, 0x5f,
                0x01, 0x7e, 0x00,
            ]
        };
        if crate::wasm::decode::limits::module_size_flag()
            .is_some_and(|most| bytes.len() as u64 > most)
        {
            return Value::UNDEFINED;
        }
        let compiled = crate::wasm::runtime::compile_with(
            self,
            std::sync::Arc::from(bytes),
            crate::wasm::strings::CompileOptions::default(),
        )
        .expect("the module is valid");
        let layout = compiled.layouts[0].clone().expect("type 0 describes data");
        // Made with no instance, so the cells' cage is asked for here, where a refusal of its
        // address space answers nothing.
        if self.make_aggregates().is_none() {
            return Value::UNDEFINED;
        }
        let made = if array {
            crate::wasm::runtime::new_array(self, &layout, 1)
        } else {
            crate::wasm::runtime::new_struct(self, &layout)
        };
        let written = if array {
            crate::wasm::gc::set_element(self, made, 0, &layout, u128::from(VALUE), Value::NULL)
        } else {
            crate::wasm::gc::set_field(self, made, &layout, 0, u128::from(VALUE), Value::NULL)
        };
        written.expect("a fresh aggregate takes its one value");
        crate::wasm::gc::to_javascript(self, made)
    }

    /// The canonical number of `(ref $index)` of an instance's module (`%BuildRefTypeBitfield`).
    ///
    /// What two modules' types are compared by.
    #[must_use]
    pub fn wasm_type_identity(&self, index: u32, instance: Value) -> Option<u32> {
        self.door(instance);
        let instance = crate::wasm::runtime::instance_of(self, instance)?;
        let module = &self.wasm().instances[instance as usize].module;
        Some(
            module
                .canonical
                .get(index as usize)
                .copied()
                .unwrap_or(index),
        )
    }
}

/// What [`Engine::wasm_serialize_module`] writes first, the format's name and version.
///
/// The version changes whenever what follows does.
const SERIALIZED_MAGIC: [u8; 4] = *b"RJWM";
const SERIALIZED_VERSION: u32 = 1;
/// The fixed part, name, version, the module bytes' length and hash, and two option bytes.
const SERIALIZED_HEADER: usize = 4 + 4 + 8 + 8 + 2;

/// Why [`Engine::wasm_deserialize_module`] made no module.
#[derive(Debug)]
pub struct DeserializeError {
    kind: DeserializeErrorKind,
}

#[derive(Debug)]
enum DeserializeErrorKind {
    Manipulated,
    Options,
    Compile(Value),
}

impl DeserializeError {
    const MANIPULATED: Self = Self {
        kind: DeserializeErrorKind::Manipulated,
    };
    const OPTIONS: Self = Self {
        kind: DeserializeErrorKind::Options,
    };

    /// Whether the bytes are not what serializing a module of these wire bytes made.
    #[must_use]
    pub fn is_manipulated(&self) -> bool {
        matches!(self.kind, DeserializeErrorKind::Manipulated)
    }

    /// What compiling the bytes again threw, if that is why.
    #[must_use]
    pub fn thrown(&self) -> Option<Value> {
        match self.kind {
            DeserializeErrorKind::Compile(thrown) => Some(thrown),
            _ => None,
        }
    }
}

impl std::fmt::Display for DeserializeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.kind {
            DeserializeErrorKind::Manipulated => {
                "the bytes are not a module serialized from these wire bytes"
            }
            DeserializeErrorKind::Options => "the module was serialized with other compile options",
            DeserializeErrorKind::Compile(_) => "compiling the module again threw",
        })
    }
}

impl std::error::Error for DeserializeError {}

/// A serialized module's header, once its checksum has been found to hold.
struct SerializedHeader {
    wire_length: u64,
    wire_hash: u64,
    js_string: bool,
    imported_strings: Option<String>,
}

impl SerializedHeader {
    fn read(bytes: &[u8]) -> Option<Self> {
        let (body, check) = bytes.split_at_checked(bytes.len().checked_sub(8)?)?;
        if crate::wasm::runtime::rapidhash(body).to_le_bytes() != *check
            || body.len() < SERIALIZED_HEADER + 4
        {
            return None;
        }
        let word =
            |at: usize| u64::from_le_bytes(body[at..at + 8].try_into().expect("eight bytes"));
        if body[..4] != SERIALIZED_MAGIC || body[4..8] != SERIALIZED_VERSION.to_le_bytes() {
            return None;
        }
        let (wire_length, wire_hash) = (word(8), word(16));
        let (js_string, has_strings) = (body[24] != 0, body[25] != 0);
        let length = u32::from_le_bytes(body[26..30].try_into().expect("four bytes")) as usize;
        let strings = body.get(30..30 + length)?;
        if body.len() != 30 + length {
            return None;
        }
        let imported_strings = if has_strings {
            Some(String::from_utf8(strings.to_vec()).ok()?)
        } else {
            None
        };
        Some(Self {
            wire_length,
            wire_hash,
            js_string,
            imported_strings,
        })
    }
}
