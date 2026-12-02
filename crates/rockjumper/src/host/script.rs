// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Building a function out of text the host assembled, as a `CommonJS` module wrapper.
//!
//! [`Engine::compile_function`] takes checked parameter names from the host, so the body
//! starts on line one, unlike `new Function`. [`Engine::set_code_generation`] closes every
//! way from text to code at once, for a host forbidding `unsafe-eval`.
//!
//! [`Engine::compile_function`]: crate::Engine::compile_function
//! [`Engine::set_code_generation`]: crate::Engine::set_code_generation

use crate::JsResult;
use crate::heap::object::ObjectId;

/// Whether text may become code, and what to say when it may not.
#[derive(Clone, Debug, Default)]
pub enum CodeGeneration {
    /// `eval` and `new Function` work, which is what an engine does until told otherwise.
    #[default]
    Allowed,
    /// They throw an `EvalError` carrying this message.
    ///
    /// The language's error for exactly this, so a program can catch only a refused `eval`.
    Refused(String),
}

/// What kind of code a host is asked whether it may compile.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[non_exhaustive]
pub enum CodeKind {
    /// `eval`, direct or indirect.
    Eval,
    /// `new Function` and the generator, async and async-generator constructors.
    Function,
    /// A WebAssembly module compiled from bytes, CSP's `wasm-unsafe-eval`.
    WebAssembly,
}

/// The host's answer to `HostEnsureCanCompileStrings`, given the kind and text.
///
/// The whole source a `Function` is built from, nothing for WebAssembly. The last argument says
/// whether the host vouched for every part ([`CodeForEval`]).
pub type CodeGenerationHook =
    Box<dyn FnMut(&mut crate::Engine, CodeKind, &str, bool) -> Result<(), String>>;

/// [`CodeGenerationHook`], given the text as the engine compiles it, as WTF-8.
///
/// So a lone `U+D800` is `ED A0 80` here, not the replacement character.
pub type CodeGenerationWtf8Hook =
    Box<dyn FnMut(&mut crate::Engine, CodeKind, &[u8], bool) -> Result<(), String>>;

/// The host's say over text becoming code, in the form it was given.
pub(crate) enum CodeHook {
    /// [`CodeGenerationHook`], the text as Rust has it.
    Text(CodeGenerationHook),
    /// [`CodeGenerationWtf8Hook`], the text as the engine compiles it.
    Wtf8(CodeGenerationWtf8Hook),
    /// In the slot while the host's hook decides.
    ///
    /// So script the hook runs on the way is refused any text of its own.
    Deciding,
}

/// The host's answer to `HostGetCodeForEval`.
///
/// The text an object stands for as an engine string, as a `TrustedScript`'s data, or `None`.
pub type CodeForEval =
    Box<dyn FnMut(&mut crate::Engine, crate::value::Value) -> Option<crate::value::Value>>;

/// Code from text, `eval` and `new Function`.
impl crate::Engine {
    /// Asks the host before any text becomes code, per realm and per text.
    ///
    /// Beside [`Engine::set_code_generation`](crate::Engine::set_code_generation), as a
    /// browser's CSP differs per document.
    pub fn set_code_generation_hook(&mut self, hook: CodeGenerationHook) {
        self.code_generation_hook = Some(CodeHook::Text(hook));
    }

    /// The same, asked with the text whole ([`CodeGenerationWtf8Hook`]), down to a lone surrogate.
    ///
    /// Replaces a hook set by
    /// [`Engine::set_code_generation_hook`](crate::Engine::set_code_generation_hook).
    pub fn set_code_generation_hook_wtf8(&mut self, hook: CodeGenerationWtf8Hook) {
        self.code_generation_hook = Some(CodeHook::Wtf8(hook));
    }

    /// Lets `eval` run what an object stands for, Trusted Types' `TrustedScript`.
    pub fn set_code_for_eval(&mut self, hook: CodeForEval) {
        self.code_for_eval = Some(hook);
    }

    /// The host's refusal of some code, if it refuses, its message.
    ///
    /// `vouched` as [`CodeGenerationHook`] says.
    pub(crate) fn code_generation_check(
        &mut self,
        kind: CodeKind,
        text: &[u8],
        vouched: bool,
    ) -> Option<String> {
        let mut hook = self.code_generation_hook.take()?;
        self.code_generation_hook = Some(CodeHook::Deciding);
        let answer = match &mut hook {
            CodeHook::Text(ask) => {
                self.in_host(|engine| ask(engine, kind, &String::from_utf8_lossy(text), vouched))
            }
            CodeHook::Wtf8(ask) => self.in_host(|engine| ask(engine, kind, text, vouched)),
            CodeHook::Deciding => {
                Err("code from text is refused while the host decides about other code".to_string())
            }
        };
        // Put back unless the hook set another while it ran.
        if matches!(self.code_generation_hook, Some(CodeHook::Deciding)) {
            self.code_generation_hook = Some(hook);
        }
        answer.err()
    }

    /// The same, as the `EvalError` a refused `eval` or `Function` throws.
    pub(crate) fn code_generation_check_text(
        &mut self,
        kind: CodeKind,
        text: &[u8],
        vouched: bool,
    ) -> Option<crate::value::Value> {
        let refused = self.code_generation_check(kind, text, vouched)?;
        Some(self.make_error(crate::realm::NativeError::Eval, &refused))
    }

    /// The text `eval` should run for a non-string argument, as the host says.
    pub(crate) fn code_for_eval(
        &mut self,
        value: crate::value::Value,
    ) -> Option<crate::value::Value> {
        if !value.is_object() {
            return None;
        }
        let mut hook = self.code_for_eval.take()?;
        let guard = self.root(value);
        let text = self.in_host(|engine| hook(engine, value));
        self.unroot(guard);
        if self.code_for_eval.is_none() {
            self.code_for_eval = Some(hook);
        }
        text.filter(|text| text.is_string())
    }

    /// An argument of a `Function` constructor as the text it gives.
    ///
    /// What the host says an object stands for ([`CodeForEval`]), else `ToString` of it, and
    /// whether it was the host's.
    ///
    /// # Errors
    /// What `ToString` throws.
    pub(crate) fn code_or_string(
        &mut self,
        value: crate::value::Value,
    ) -> JsResult<(crate::heap::string::StringId, bool)> {
        if let Some(text) = self.code_for_eval(value) {
            return Ok((
                crate::heap::string::StringId::from_raw(text.as_handle()),
                true,
            ));
        }
        Ok((self.to_string_value(value)?, false))
    }

    /// Says whether this engine may turn text into code.
    ///
    /// Covers both forms of `eval`, the `Function` constructors and
    /// `ShadowRealm.prototype.evaluate`. A refused engine still runs modules and parses JSON.
    pub fn set_code_generation(&mut self, allowed: CodeGeneration) {
        self.code_generation = allowed;
    }

    /// Whether text may become code as far as this switch goes.
    ///
    /// A set hook is asked about each text beyond it
    /// ([`Engine::set_code_generation_hook`](crate::Engine::set_code_generation_hook)).
    #[must_use]
    pub fn code_generation_allowed(&self) -> bool {
        matches!(self.code_generation, CodeGeneration::Allowed)
    }

    /// The error a refused `eval` throws, or `None` when it is allowed.
    pub(crate) fn code_generation_refused(&mut self) -> Option<crate::value::Value> {
        let CodeGeneration::Refused(message) = &self.code_generation else {
            return None;
        };
        let message = message.clone();
        Some(self.make_error(crate::realm::NativeError::Eval, &message))
    }

    /// A function with the parameters and body the host supplied.
    ///
    /// The body's first line is the source's, unlike an assembled `new Function`. It closes over
    /// nothing, seeing only its parameters, declarations and the globals.
    ///
    /// # Errors
    /// A `SyntaxError` for a non-identifier parameter, an unparsable body, or one closing the
    /// brackets, and an `EvalError` when the host refused code generation.
    pub fn compile_function(
        &mut self,
        name: &str,
        parameters: &[&str],
        body: &str,
    ) -> JsResult<ObjectId> {
        let (source, params_end, body_close) = self.assemble_function(name, parameters, body)?;
        let held = crate::source::Held::Bytes(std::rc::Rc::clone(&source));
        let value = self.eval_dynamic_function_named(&source, params_end, body_close, held)?;
        self.host_compiled_function(value)
    }

    /// [`Self::compile_function`], and the program that makes the function written down as a
    /// code cache before it runs, each function in it left for its first call, for a host that
    /// keeps what it compiled, as node's compile cache keeps a `CommonJS` module's.
    ///
    /// The cache is `None` where the program cannot be written down. It suits
    /// [`Self::compile_function_from_cache`] of the same name, parameters and body.
    ///
    /// # Errors
    /// As [`Self::compile_function`].
    pub fn compile_function_to_cache(
        &mut self,
        name: &str,
        parameters: &[&str],
        body: &str,
    ) -> JsResult<(ObjectId, Option<Vec<u8>>)> {
        let (source, params_end, body_close) = self.assemble_function(name, parameters, body)?;
        let held = crate::source::Held::Bytes(std::rc::Rc::clone(&source));
        let code = self.compile_dynamic_function(&source, params_end, body_close, held)?;
        // Written before it runs, while only its id names the program, which collects nothing.
        let cache = self.write_cache(code, &source).ok();
        let answer = self.run_script(code);
        self.note_compiled(code, true);
        let made = self.host_compiled_function(answer?)?;
        Ok((made, cache))
    }

    /// [`Self::compile_function`] read from what [`Self::compile_function_to_cache`] wrote
    /// for the same name, parameters and body, so the body is not parsed.
    ///
    /// `None` where the cache does not fit them or this engine, and the host then compiles them.
    /// What it answers otherwise is the function, or what checking the name and parameters or
    /// running the program threw.
    pub fn compile_function_from_cache(
        &mut self,
        name: &str,
        parameters: &[&str],
        body: &str,
        cache: &[u8],
    ) -> Option<JsResult<ObjectId>> {
        let (source, _, _) = match self.assemble_function(name, parameters, body) {
            Ok(assembled) => assembled,
            Err(thrown) => return Some(Err(thrown)),
        };
        let Some(code) = self.load_cache(&source, cache) else {
            // The wrapper's place is the next source's until one takes it, and a refused cache's
            // never did.
            self.set_source_column_offset(0);
            return None;
        };
        let answer = self.run_script(code);
        self.note_compiled(code, true);
        Some(answer.and_then(|value| self.host_compiled_function(value)))
    }

    /// The text [`Self::compile_function`] compiles, where its parameter list ends and where
    /// its body does, the body's first line placed as the source's.
    fn assemble_function(
        &mut self,
        name: &str,
        parameters: &[&str],
        body: &str,
    ) -> JsResult<(std::rc::Rc<[u8]>, u32, u32)> {
        if let Some(error) = self.code_generation_refused() {
            return Err(error);
        }
        // Checked rather than defended against, since the host wrote the list. An empty name asks
        // for an anonymous function, as a `CommonJS` wrapper is.
        if !name.is_empty() && !is_identifier(name) {
            return self.throw_syntax(&format!("`{name}` is not a name a function can have"));
        }
        for parameter in parameters {
            if !is_identifier(parameter) {
                return self.throw_syntax(&format!("`{parameter}` is not a parameter name"));
            }
        }
        // No line break after the parameter list, so the body's line one is the source's, safe
        // since the list holds only identifiers.
        let prefix = format!("(function {name}({}) {{", parameters.join(","));
        let source = format!("{prefix}{body}\n}})");
        // Line one of `body` starts `prefix` columns into `source`, so first-line columns point
        // past the wrapper, and coverage counts in the body's own offsets. ASCII throughout, so
        // bytes and units agree.
        self.set_source_wrapper(prefix.len() as u32, "\n})".len() as u32);
        // `_named`, as the host named this source for stack traces. The parameter list ends at the
        // `)` before ` {`.
        let source: std::rc::Rc<[u8]> = source.into_bytes().into();
        // The body is read as V8 reads one given alone, its input ending before the closing text.
        let body_close = (prefix.len() + body.len()) as u32;
        Ok((source, prefix.len() as u32 - 2, body_close))
    }

    /// The function a host's program made, shown as V8 shows one it compiled from a body alone.
    fn host_compiled_function(&mut self, value: crate::value::Value) -> JsResult<ObjectId> {
        if !self.is_callable(value) {
            return self.throw_syntax("this is not a function body");
        }
        let made = ObjectId::from_raw(value.as_handle());
        self.set_internal_slot(made, "hostBody", crate::value::Value::TRUE);
        Ok(made)
    }

    /// A function whose names are looked up through objects first, an event handler attribute's.
    ///
    /// As HTML compiles `onclick="…"` with the element, form owner and document as `with`
    /// environments between the body and the global.
    ///
    /// # Errors
    /// As [`Self::compile_function`].
    pub fn compile_function_in(
        &mut self,
        name: &str,
        parameters: &[&str],
        body: &str,
        scopes: &[ObjectId],
    ) -> JsResult<ObjectId> {
        self.door_objects(scopes);
        if scopes.is_empty() {
            return self.compile_function(name, parameters, body);
        }
        if let Some(error) = self.code_generation_refused() {
            return Err(error);
        }
        if !name.is_empty() && !is_identifier(name) {
            return self.throw_syntax(&format!("`{name}` is not a name a function can have"));
        }
        for parameter in parameters {
            if !is_identifier(parameter) {
                return self.throw_syntax(&format!("`{parameter}` is not a parameter name"));
            }
        }
        // The objects come in as the wrapper's parameters, named nothing a handler could mean.
        let holders: Vec<String> = (0..scopes.len())
            .map(|at| format!("__rockjumper_scope{at}"))
            .collect();
        let opened = holders.iter().fold(String::new(), |mut opened, holder| {
            use std::fmt::Write as _;
            write!(opened, "with({holder})").expect("a String takes every write");
            opened
        });
        let outer = format!("(function({}) {{", holders.join(","));
        let prefix = format!(
            "{outer}{opened}return function {name}({}) {{",
            parameters.join(",")
        );
        let source = format!("{prefix}{body}\n}};}})");
        self.set_source_wrapper(prefix.len() as u32, "\n};})".len() as u32);
        let source: std::rc::Rc<[u8]> = source.into_bytes().into();
        let held = crate::source::Held::Bytes(std::rc::Rc::clone(&source));
        let wrapper =
            self.eval_dynamic_function_named(&source, outer.len() as u32 - 2, u32::MAX, held)?;
        let values: Vec<crate::value::Value> = scopes
            .iter()
            .map(|&scope| crate::value::Value::object(scope.raw()))
            .collect();
        let guard = self.root_all(&values);
        let guard_wrapper = self.root(wrapper);
        let made = self.call(wrapper, crate::value::Value::UNDEFINED, &values);
        self.unroot(guard_wrapper);
        self.unroot(guard);
        let made = made?;
        if !self.is_callable(made) {
            return self.throw_syntax("this is not a function body");
        }
        let made = ObjectId::from_raw(made.as_handle());
        self.set_internal_slot(made, "hostBody", crate::value::Value::TRUE);
        Ok(made)
    }
}

/// Whether a word is a plain identifier a parameter list may hold verbatim.
///
/// Narrower than `IdentifierName`, refusing words whose meaning depends on where they are written.
fn is_identifier(word: &str) -> bool {
    if word.is_empty() || RESERVED.contains(&word) {
        return false;
    }
    let mut characters = word.chars();
    let first = characters.next().expect("checked above");
    if !(first.is_ascii_alphabetic() || first == '_' || first == '$') {
        return false;
    }
    characters
        .all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '$')
}

/// The words a parameter may not be.
///
/// Every reserved word, the strict-only and contextual ones too, as the host cannot know the body's
/// mode.
const RESERVED: &[&str] = &[
    "await",
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "implements",
    "import",
    "in",
    "instanceof",
    "interface",
    "let",
    "new",
    "null",
    "package",
    "private",
    "protected",
    "public",
    "return",
    "static",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
    "yield",
];
