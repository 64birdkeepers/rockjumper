// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Stopping a program where somebody asked, and looking at it there.
//!
//! A body compiled while a debugger is attached carries an `crate::bytecode::Instr::Debugger`
//! before every statement, so an undebugged program pays nothing. Attaching flushes recompilable
//! bodies (`crate::flush`) and all machine code, while running bodies stay unmarked. Stepping
//! compares stack depths with the one the pause was answered at.

use rustc_hash::{FxHashMap, FxHashSet};

use crate::bytecode::CodeFlags;
use crate::heap::object::{ObjectId, PropertyKey};
use crate::source::Position;
use crate::value::Value;

#[doc(inline)]
pub use crate::compile::listing as bytecode_listing;
#[doc(inline)]
pub use crate::compile::module_listing as module_bytecode_listing;
#[doc(inline)]
pub use crate::compile::script_listing as script_bytecode_listing;

/// Which exceptions stop the program when thrown, CDP's `Debugger.setPauseOnExceptions`.
///
/// See [`Engine::pause_on_exceptions`](crate::Engine::pause_on_exceptions).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exceptions {
    /// None of them.
    Off,
    /// One that nothing will catch.
    Uncaught,
    /// One that a handler will catch.
    Caught,
    /// Every one, caught or not.
    All,
}

/// Why the engine stopped.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub enum Pause {
    /// A breakpoint the host had set, and which one.
    Breakpoint(u32),
    /// The `debugger;` statement.
    Statement,
    /// The next statement, after a step.
    Step,
    /// An exception is on its way out, or a promise is rejected.
    #[non_exhaustive]
    Thrown {
        /// What was thrown.
        error: Value,
        /// Whether a `catch` further up will take it, `false` meaning uncaught.
        caught: bool,
        /// Whether a promise takes it, V8's `promiseRejection` against an `exception`.
        rejection: bool,
    },
}

/// What the host wants next.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[non_exhaustive]
pub enum Resume {
    /// Carry on until the next breakpoint.
    #[default]
    Continue,
    /// Stop at the very next statement, wherever it is, including inside a call.
    StepInto,
    /// Stop at the next statement in this frame, stepping over any call it makes.
    StepOver,
    /// Stop when this frame has returned.
    StepOut,
}

/// What a host asked to be called when the engine stops.
///
/// Handed the engine, so it may read the stack, evaluate, and call back into JavaScript, which is
/// what `Debugger.evaluateOnCallFrame` is. It answers with what to do next.
pub type OnPause = Box<dyn FnMut(&mut crate::Engine, Pause) -> Resume>;

/// What the engine is stepping toward.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Stepping {
    /// Nothing. Only breakpoints stop the program.
    No,
    /// The next statement anywhere.
    Into,
    /// The next statement no deeper than this many frames.
    Over(usize),
    /// The next statement shallower than this many frames.
    Out(usize),
}

/// Everything the engine keeps for a debugger that is attached.
pub(crate) struct Debug {
    /// What to call when it stops, `None` while it runs, so pauses do not nest.
    on_pause: Option<OnPause>,
    /// The exception last reported, not reported again while it is carried on.
    reported: Option<crate::host::Persistent>,
    /// Where a native that turns its callee's throw into a rejection called, by frame depth.
    rejecting: Vec<u32>,
    /// Which lines have a breakpoint, by the name the source was compiled under.
    lines: FxHashMap<String, FxHashSet<u32>>,
    /// Which places, a line and a column, have one, by the same names.
    spots: FxHashMap<String, FxHashSet<(u32, u32)>>,
    /// Where each breakpoint is, to remove it, with its column where placed at one.
    placed: FxHashMap<u32, (String, u32, Option<u32>)>,
    /// The sources compiled since the host last asked ([`Engine::take_parsed_scripts`]).
    ///
    /// [`Engine::take_parsed_scripts`]: crate::Engine::take_parsed_scripts
    parsed: Vec<crate::heap::string::StringId>,
    /// The number the next breakpoint gets.
    next: u32,
    /// What the last answer asked for.
    stepping: Stepping,
    /// Which exceptions stop the program when they are thrown.
    exceptions: Exceptions,
    /// While set, a step stops only in one of these sources.
    ///
    /// A list, since one file has several names, as a script or as a module's URL.
    only_in: Option<Vec<String>>,
    /// Sources a step, a pause request, a `debugger;` or a throw never stops in.
    ///
    /// The host's own code, which V8 keeps from a debugger, and what a debugger asked to skip.
    skipped: FxHashSet<String>,
    /// Whether the step was asked for by the host rather than left by a pause, so it waits for
    /// the next run.
    requested: bool,
}

impl std::fmt::Debug for Debug {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Debug")
            .field("breakpoints", &self.placed.len())
            .field("stepping", &self.stepping)
            .finish_non_exhaustive()
    }
}

/// A source the engine compiled, as `Debugger.scriptParsed` carries it.
///
/// See [`Engine::take_parsed_scripts`].
///
/// [`Engine::take_parsed_scripts`]: crate::Engine::take_parsed_scripts
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParsedScript {
    /// Its id, for [`Engine::possible_breakpoints`], stable while the source is kept.
    ///
    /// [`Engine::possible_breakpoints`]: crate::Engine::possible_breakpoints
    pub id: u32,
    /// What it is called, a URL, a path, a specifier.
    pub url: String,
    /// Its text.
    pub source: String,
    /// The line its first character stands on in its file, counting from one.
    ///
    /// `Debugger.scriptParsed`'s `startLine` plus one ([`Engine::set_source_start`]).
    ///
    /// [`Engine::set_source_start`]: crate::Engine::set_source_start
    pub start_line: u32,
    /// The UTF-16 column of its first character, counting from one, `startColumn` plus one.
    pub start_column: u32,
}

/// One frame, as a debugger sees it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct CallFrame {
    /// What the function is called.
    pub name: String,
    /// Where in its source it is.
    pub at: Option<Position>,
    /// How deep it is, zero being the innermost.
    pub depth: usize,
    /// Whether it runs a script's or a module's top level rather than a function.
    ///
    /// The outermost of [`Engine::frame_scopes`](crate::Engine::frame_scopes) is then that top
    /// level's own scope.
    pub top_level: bool,
}

/// What opened a scope, which is what an inspector names it by.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ScopeKind {
    /// A function's own, its parameters and `var`s.
    Function,
    /// A block's, a loop head's or a class body's.
    Block,
    /// A `catch` clause's parameter.
    Catch,
    /// A `with` statement's object, its properties the bindings.
    With,
    /// An `eval`'s own.
    Eval,
    /// A module's top level.
    Module,
    /// The `let`, `const` and `class` declarations at the top level of the realm's scripts.
    Script,
}

/// One scope of a frame, and what is in it.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ScopeView {
    /// How far up the chain, zero being the innermost.
    pub depth: usize,
    /// Each name and what it is bound to. A name in its temporal dead zone is absent.
    pub bindings: Vec<(String, Value)>,
    /// Whether it is a script's or a module's top level rather than a function's or a block's.
    pub top_level: bool,
    /// What opened it.
    pub kind: ScopeKind,
    /// For a function's own scope, the function's name or the one inferred for it.
    pub function: Option<String>,
}

/// The debugger.
impl crate::Engine {
    /// Attaches a debugger.
    ///
    /// Bodies compiled from now on carry statement markers and stay in the interpreter. A running
    /// program keeps running as it was.
    pub fn attach_debugger(&mut self, on_pause: OnPause) {
        // A `debugger;` compiled before stops now, its code asks, and leaves for the interpreter.
        self.jit.set_debugging(true);
        // Every recompilable body is recompiled with markers at its next call, flushing first.
        if self.debug.is_none() {
            self.discard_code();
            self.flush_bytecode();
        }
        self.debug = Some(Box::new(Debug {
            reported: None,
            rejecting: Vec::new(),
            on_pause: Some(on_pause),
            lines: FxHashMap::default(),
            spots: FxHashMap::default(),
            parsed: Vec::new(),
            placed: FxHashMap::default(),
            next: 1,
            stepping: Stepping::No,
            exceptions: Exceptions::Off,
            only_in: None,
            skipped: FxHashSet::default(),
            requested: false,
        }));
    }

    /// Takes it away again, bodies compiled meanwhile keeping their now inert markers.
    pub fn detach_debugger(&mut self) {
        self.jit.set_debugging(false);
        self.debug = None;
    }

    /// Whether one is attached, which is also what the compiler asks before it emits markers.
    #[must_use]
    pub fn debugging(&self) -> bool {
        self.debug.is_some()
    }

    /// Stops the program at `line` of the source named `file`, answering the breakpoint.
    ///
    /// The name is the source's compiled name ([`Engine::set_source_name`]) or a specifier.
    /// `0` when no debugger is attached.
    ///
    /// [`Engine::set_source_name`]: crate::Engine::set_source_name
    pub fn add_breakpoint(&mut self, file: &str, line: u32) -> u32 {
        let Some(debug) = &mut self.debug else {
            return 0;
        };
        let id = debug.next;
        debug.next += 1;
        debug
            .lines
            .entry(file.to_string())
            .or_default()
            .insert(line);
        debug.placed.insert(id, (file.to_string(), line, None));
        id
    }

    /// Stops at the statement beginning at `line` and `column` of `file`, answering the breakpoint.
    ///
    /// As `Debugger.setBreakpointByUrl` with a column. `0` when no debugger is attached.
    pub fn add_breakpoint_at(&mut self, file: &str, line: u32, column: u32) -> u32 {
        let Some(debug) = &mut self.debug else {
            return 0;
        };
        let id = debug.next;
        debug.next += 1;
        debug
            .spots
            .entry(file.to_string())
            .or_default()
            .insert((line, column));
        debug
            .placed
            .insert(id, (file.to_string(), line, Some(column)));
        id
    }

    /// Takes one away. Says whether it was there.
    pub fn remove_breakpoint(&mut self, id: u32) -> bool {
        let Some(debug) = &mut self.debug else {
            return false;
        };
        let Some((file, line, column)) = debug.placed.remove(&id) else {
            return false;
        };
        let still_wanted = debug
            .placed
            .values()
            .any(|(other, at, of)| other == &file && *at == line && *of == column);
        if !still_wanted {
            match column {
                None => {
                    if let Some(lines) = debug.lines.get_mut(&file) {
                        lines.remove(&line);
                    }
                }
                Some(column) => {
                    if let Some(spots) = debug.spots.get_mut(&file) {
                        spots.remove(&(line, column));
                    }
                }
            }
        }
        true
    }

    /// Every statement's line and column in a source, as `Debugger.getPossibleBreakpoints` answers.
    ///
    /// Uncalled functions are compiled for it. Empty without a debugger or source
    /// ([`Self::take_parsed_scripts`]).
    pub fn possible_breakpoints(&mut self, script: u32) -> Vec<Position> {
        if self.debug.is_none() {
            return Vec::new();
        }
        let Some(source) = self.known_source(script) else {
            return Vec::new();
        };
        // Every stub of the source compiled, and the stubs those make, until none is left.
        loop {
            let stubs: Vec<crate::function::CodeId> = self
                .codes
                .ids()
                .filter(|&id| {
                    self.codes.get(id).source == source && self.codes.get(id).lazy.is_some()
                })
                .collect();
            let mut compiled = false;
            for stub in stubs {
                // Asked again, compiling allocates, a collection may have taken a stub nothing
                // held, a script's that has run, and its id may name another body by now.
                if !self
                    .codes
                    .try_get(stub)
                    .is_some_and(|code| code.source == source && code.lazy.is_some())
                {
                    continue;
                }
                compiled |= self.compile_lazy(stub).is_ok()
                    && self
                        .codes
                        .try_get(stub)
                        .is_some_and(|code| code.lazy.is_none());
            }
            if !compiled {
                break;
            }
        }
        #[expect(
            clippy::needless_collect,
            reason = "the bodies are read from the engine, which placing each marker borrows mutably"
        )]
        let marked: Vec<(crate::function::CodeId, u32)> = self
            .codes
            .ids()
            .filter(|&id| self.codes.get(id).source == source)
            .flat_map(|id| {
                let body = self.codes.get(id);
                body.instrs
                    .iter()
                    .enumerate()
                    .filter(|(_, instr)| matches!(instr, crate::bytecode::Instr::Debugger(_)))
                    .map(move |(pc, _)| (id, pc as u32))
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut out: Vec<Position> = marked
            .into_iter()
            .filter_map(|(code, pc)| self.position_of(code, pc))
            .collect();
        out.sort_by_key(|at| (at.line, at.column));
        out.dedup_by_key(|at| (at.line, at.column));
        out
    }

    /// Where a breakpoint asked for at `line` and `column` of `file` stops, as V8 resolves one.
    ///
    /// The first statement, or reachable function end, at or after the place in the innermost
    /// function around it, else that function's last, so one on an empty line, a comment or a
    /// closing brace still stops. The bodies around the place are compiled for it. `None` without
    /// a debugger, before a source of that name was compiled, or where the place holds nothing.
    pub fn resolve_breakpoint(&mut self, file: &str, line: u32, column: u32) -> Option<Position> {
        self.debug.as_ref()?;
        let named: Vec<crate::heap::string::StringId> = self
            .sources
            .sources()
            .filter(|&source| {
                self.sources
                    .name(source)
                    .is_some_and(|name| self.strings.to_rust_string(name) == file)
            })
            .collect();
        named
            .into_iter()
            .find_map(|source| self.resolve_in(source, line, column))
    }

    /// [`Self::resolve_breakpoint`] in one source.
    fn resolve_in(
        &mut self,
        source: crate::heap::string::StringId,
        line: u32,
        column: u32,
    ) -> Option<Position> {
        let wanted = self.byte_offset_of(source, line, column)?;
        // A body without a span, a script's or a module's own, is around nothing in particular.
        let around = |code: &crate::bytecode::Code| {
            code.source == source && code.span.0 <= wanted && wanted < code.span.1
        };
        // The stubs around the place compiled, and the stubs those make, until none is left.
        loop {
            let stubs: Vec<crate::function::CodeId> = self
                .codes
                .ids()
                .filter(|&id| {
                    let code = self.codes.get(id);
                    code.lazy.is_some() && around(code)
                })
                .collect();
            let mut compiled = false;
            for stub in stubs {
                // Asked again, as compiling allocates, which may collect a stub and reuse its id.
                if !self
                    .codes
                    .try_get(stub)
                    .is_some_and(|code| code.lazy.is_some() && around(code))
                {
                    continue;
                }
                compiled |= self.compile_lazy(stub).is_ok()
                    && self
                        .codes
                        .try_get(stub)
                        .is_some_and(|code| code.lazy.is_none());
            }
            if !compiled {
                break;
            }
        }
        // The innermost function is the one starting last. A script's or module's own body has no
        // span and holds everything no function does.
        let innermost = self
            .codes
            .ids()
            .filter(|&id| {
                let code = self.codes.get(id);
                code.lazy.is_none() && around(code)
            })
            .map(|id| self.codes.get(id).span)
            .max_by_key(|&(start, end)| (start, std::cmp::Reverse(end)));
        let span = innermost.unwrap_or((0, 0));
        #[expect(
            clippy::needless_collect,
            reason = "the bodies are read from the engine, which locating each marker borrows mutably"
        )]
        let marked: Vec<(crate::function::CodeId, u32)> = self
            .codes
            .ids()
            .filter(|&id| {
                let code = self.codes.get(id);
                code.source == source && code.lazy.is_none() && code.span == span
            })
            .flat_map(|id| {
                let body = self.codes.get(id);
                body.instrs
                    .iter()
                    .enumerate()
                    .filter(|(_, instr)| matches!(instr, crate::bytecode::Instr::Debugger(_)))
                    .map(move |(pc, _)| (id, pc as u32))
                    .collect::<Vec<_>>()
            })
            .collect();
        let mut places: Vec<Position> = marked
            .into_iter()
            .filter_map(|(code, pc)| self.position_of(code, pc))
            .collect();
        places.sort_by_key(|at| (at.line, at.column));
        places.dedup_by_key(|at| (at.line, at.column));
        // As V8's `BreakIndexFromPosition`, the first at or after the place, else the last.
        let index = places
            .iter()
            .position(|at| (at.line, at.column) >= (line, column))
            .unwrap_or(places.len().checked_sub(1)?);
        places.into_iter().nth(index)
    }

    /// Sets a variable in the paused frame, as `Debugger.setVariableValue` does.
    ///
    /// `name` in scope `scope` of the frame `depth` deep ([`Self::frame_scopes`]). Answers whether
    /// such a binding was set.
    pub fn set_frame_variable(
        &mut self,
        depth: usize,
        scope: usize,
        name: &str,
        value: Value,
    ) -> bool {
        self.door(value);
        let height = self
            .paused_frames
            .unwrap_or(self.frames.len())
            .min(self.frames.len());
        let Some(at) = height.checked_sub(depth + 1) else {
            return false;
        };
        let Some(frame) = self.frames.get(at) else {
            return false;
        };
        let mut held = frame.scope;
        for _ in 0..scope {
            if held.is_none() {
                return false;
            }
            held = self.scopes.get(held).parent;
        }
        // The view of the scripts' top level, past the chain's end or at its own, names every
        // script's `let`, wherever it is kept.
        let found = if held.is_none() || held == self.realm.global_scope {
            self.strings
                .lookup_str(name)
                .and_then(|key| self.realm.global_lexicals.get(&key))
                .map(|&(scope, slot)| (scope, slot as usize))
        } else {
            let info = self.scopes.get(held).info();
            info.names
                .iter()
                .position(|&atom| !atom.is_none() && self.strings.to_rust_string(atom) == name)
                .map(|slot| (held, slot))
        };
        let Some((held, slot)) = found else {
            return false;
        };
        if self
            .scopes
            .get(held)
            .values
            .get(slot)
            .is_none_or(|current| current.is_empty())
        {
            return false;
        }
        // Through the barrier, as every store the interpreter makes into a scope.
        self.scopes.get_mut(held).values[slot] = value;
        // A script's `let` some compiled code may hold as a constant, and any function declaration
        // a body holds as fixed, the one write the compiler could not have read.
        let name = self.scopes.get(held).info().names[slot];
        self.watches.with(|watches| {
            watches.lexical_written(name.raw());
            watches.lexical_written(crate::heap::watch::Watches::FIXED_FUNCTIONS);
        });
        true
    }

    /// The sources compiled since last asked, as `Debugger.scriptParsed` tells a frontend.
    pub fn take_parsed_scripts(&mut self) -> Vec<ParsedScript> {
        let Some(debug) = &mut self.debug else {
            return Vec::new();
        };
        let sources = std::mem::take(&mut debug.parsed);
        sources
            .into_iter()
            .filter_map(|source| self.parsed_script(source))
            .collect()
    }

    /// Every source compiled, as [`Self::take_parsed_scripts`] tells them, for a late frontend.
    pub fn parsed_scripts(&mut self) -> Vec<ParsedScript> {
        #[expect(
            clippy::needless_collect,
            reason = "the sources are read from the engine, which describing each borrows mutably"
        )]
        let sources: Vec<crate::heap::string::StringId> = self.sources.sources().collect();
        let mut out: Vec<ParsedScript> = sources
            .into_iter()
            .filter_map(|source| self.parsed_script(source))
            .collect();
        out.sort_by_key(|script| script.id);
        out
    }

    /// The source `script` names, where it names one still known.
    fn known_source(&self, script: u32) -> Option<crate::heap::string::StringId> {
        self.sources.sources().find(|source| source.raw() == script)
    }

    /// One source, as a host is told of it.
    fn parsed_script(&mut self, source: crate::heap::string::StringId) -> Option<ParsedScript> {
        let name = self.sources.name(source)?;
        let url = self.strings.to_rust_string(name);
        let text = self.source_text(source)?;
        let (lines_before, units_before) = self.sources.start(source);
        Some(ParsedScript {
            id: source.raw(),
            url,
            source: String::from_utf8_lossy(&text).into_owned(),
            start_line: lines_before + 1,
            start_column: units_before + 1,
        })
    }

    /// Notes a source compiled for the first time, for the host to be told of.
    pub(crate) fn note_parsed(&mut self, source: crate::heap::string::StringId) {
        if let Some(debug) = &mut self.debug {
            debug.parsed.push(source);
        }
    }

    /// Stops at the very next statement, wherever it is, as `Debugger.pause` does.
    ///
    /// Not a [`Resume`], since there is no pause to answer. Nothing without a
    /// debugger.
    ///
    /// Asked between runs, it stops at the first statement of the next one.
    pub fn request_pause(&mut self) {
        if let Some(debug) = &mut self.debug {
            debug.stepping = Stepping::Into;
            debug.only_in = None;
            debug.requested = true;
        }
    }

    /// Stops at the next statement in one of `files`, as a debugger starting paused asks.
    ///
    /// Several names, since a script or a module names the entry differently. The restriction lasts
    /// until something stops.
    pub fn request_pause_in(&mut self, files: &[String]) {
        if let Some(debug) = &mut self.debug {
            debug.stepping = Stepping::Into;
            debug.only_in = Some(files.to_vec());
            debug.requested = true;
        }
    }

    /// Names the sources nothing but a breakpoint stops in, replacing the last list.
    ///
    /// A step or a pause request goes on to the first statement outside them, as V8 treats a
    /// blackboxed script, and a `debugger;` or a throw there does not stop. Nothing without a
    /// debugger.
    pub fn skip_sources(&mut self, files: impl IntoIterator<Item = String>) {
        if let Some(debug) = &mut self.debug {
            debug.skipped = files.into_iter().collect();
        }
    }

    /// Says which exceptions stop the program when they are thrown.
    ///
    /// A debugger's "pause on exceptions" switch, every position of it.
    pub fn pause_on_exceptions(&mut self, exceptions: Exceptions) {
        if let Some(debug) = &mut self.debug {
            debug.exceptions = exceptions;
        }
    }

    /// The stack as a debugger sees it, innermost first.
    #[must_use]
    pub fn call_frames(&mut self) -> Vec<CallFrame> {
        let mut out = Vec::new();
        // The program's stack, which during a pause is the part below the debugger's own frames.
        let height = self
            .paused_frames
            .unwrap_or(self.frames.len())
            .min(self.frames.len());
        for depth in 0..height {
            let at = height - 1 - depth;
            let (code, pc) = (self.frames[at].code, self.frames[at].pc);
            // Named as a trace names it, so `const f = () => {}` is `f`, as V8 names the frame.
            let body = self.codes.get(code);
            let (name, flags) = (self.body_called(body), body.flags);
            let top_level = flags.contains(CodeFlags::SCRIPT) || flags.contains(CodeFlags::MODULE);
            let name = self.strings.to_rust_string(name);
            let name = if name.is_empty() {
                crate::source::ANONYMOUS.to_string()
            } else {
                name
            };
            let at = self.position_of(code, pc.saturating_sub(1));
            out.push(CallFrame {
                name,
                at,
                depth,
                top_level,
            });
        }
        out
    }

    /// What a frame can see, its locals, then every scope outwards, innermost first.
    ///
    /// Thin for a body compiled before the debugger attached, its slots having no names.
    #[must_use]
    pub fn frame_scopes(&mut self, depth: usize) -> Vec<ScopeView> {
        let height = self
            .paused_frames
            .unwrap_or(self.frames.len())
            .min(self.frames.len());
        let Some(at) = height.checked_sub(depth + 1) else {
            return Vec::new();
        };
        let Some(frame) = self.frames.get(at) else {
            return Vec::new();
        };
        let scope = frame.scope;
        self.scope_views(scope)
    }

    /// A scope chain's bindings from `scope` outwards, for frames and closures (`host::inspect`).
    ///
    /// One view a scope, so the views count links as [`crate::Engine::set_frame_variable`] does. A
    /// script's top level shows every script's `let`, `const` and `class`, as one view ending the
    /// chain, there being nothing else of them to show.
    pub(crate) fn scope_views(&mut self, mut scope: crate::heap::scope::ScopeId) -> Vec<ScopeView> {
        let mut out = Vec::new();
        // The bindings a function has without declaring them, `this`, `new.target`, its home object
        // and itself, kept in its scope for an arrow to read, are no names of the program's.
        let implicit = [
            rockjumper_syntax::Atom::THIS,
            rockjumper_syntax::Atom::NEW_TARGET,
            rockjumper_syntax::Atom::SUPER,
            rockjumper_syntax::Atom::ACTIVE_FUNCTION,
        ]
        .map(|atom| self.atom_string(atom));

        // The scope chain is all of it, a debugger's bodies putting every binding in a scope.
        while !scope.is_none() {
            let (parent, with, kind, function) = {
                let held = self.scopes.get(scope);
                (
                    held.parent,
                    held.object,
                    held.info().kind,
                    held.info().function,
                )
            };
            let kind = if !with.is_none() {
                ScopeKind::With
            } else if scope == self.realm.global_scope {
                ScopeKind::Script
            } else {
                kind
            };
            let bindings = match kind {
                ScopeKind::Script => self.script_bindings(),
                ScopeKind::With => self.with_bindings(with),
                // Names become text straight from the scope, without copying its slices.
                _ => self
                    .scopes
                    .get(scope)
                    .info()
                    .names
                    .iter()
                    .enumerate()
                    .filter_map(|(slot, &name)| {
                        let value = *self.scopes.get(scope).values.get(slot)?;
                        // `Value::EMPTY` is a `let` that has not been initialized, it is in its
                        // temporal dead zone, and a debugger showing it as anything would be
                        // inventing.
                        (!name.is_none() && !value.is_empty() && !implicit.contains(&name))
                            .then_some((name, value))
                    })
                    .map(|(name, value)| (self.strings.to_rust_string(name), value))
                    .collect(),
            };
            out.push(ScopeView {
                depth: out.len(),
                bindings,
                top_level: matches!(kind, ScopeKind::Script | ScopeKind::Module),
                kind,
                function: (!function.is_none()).then(|| self.strings.to_rust_string(function)),
            });
            scope = parent;
        }
        if !out.iter().any(|view| view.kind == ScopeKind::Script) {
            let bindings = self.script_bindings();
            if !bindings.is_empty() {
                out.push(ScopeView {
                    depth: out.len(),
                    bindings,
                    top_level: true,
                    kind: ScopeKind::Script,
                    function: None,
                });
            }
        }
        out
    }

    /// The `let`, `const` and `class` at the top level of the realm's scripts, those past their
    /// temporal dead zone.
    fn script_bindings(&mut self) -> Vec<(String, Value)> {
        let held: Vec<_> = self
            .realm
            .global_lexicals
            .iter()
            .filter_map(|(&name, &(scope, slot))| {
                let value = *self.scopes.get(scope).values.get(slot as usize)?;
                (!value.is_empty()).then_some((name, value))
            })
            .collect();
        held.into_iter()
            .map(|(name, value)| (self.strings.to_rust_string(name), value))
            .collect()
    }

    /// A `with` object's own data properties, read without running the program.
    fn with_bindings(&mut self, object: ObjectId) -> Vec<(String, Value)> {
        self.own_properties_without_effects(object)
            .into_iter()
            .filter(|(key, property)| {
                matches!(key, PropertyKey::Name(_) | PropertyKey::Index(_))
                    && !property.is_accessor()
            })
            .map(|(key, property)| (self.key_text(key), property.value))
            .collect()
    }

    /// Runs source in the frame the engine is paused in, as a direct `eval` would.
    ///
    /// What `Debugger.evaluateOnCallFrame` is for the innermost frame, the one the pause is in.
    ///
    /// # Errors
    /// A `SyntaxError` for text that does not parse, and whatever the text throws.
    pub fn eval_in_frame(&mut self, source: &str) -> crate::JsResult<Value> {
        self.eval_in_frame_at(0, source)
    }

    /// Runs source in the paused frame `depth` frames out, as a direct `eval` there would.
    ///
    /// What `Debugger.evaluateOnCallFrame` is, with `depth` counted as [`Engine::call_frames`](Self::call_frames)
    /// lists the frames.
    ///
    /// # Errors
    /// A `TypeError` where there is no frame at `depth`, a `SyntaxError` for text that does not
    /// parse, and whatever the text throws.
    pub fn eval_in_frame_at(&mut self, depth: usize, source: &str) -> crate::JsResult<Value> {
        let height = self
            .paused_frames
            .unwrap_or(self.frames.len())
            .min(self.frames.len());
        let Some(at) = height.checked_sub(depth + 1) else {
            return self.throw_type("no frame at that depth");
        };
        let outer = self.eval_frame.replace(at);
        let allowed = rockjumper_syntax::Ctx::default();
        let answer = self.eval_direct(
            source.as_bytes(),
            allowed,
            crate::source::Held::Nothing,
            None,
            false,
        );
        self.eval_frame = outer;
        answer
    }

    // What the interpreter calls

    /// A statement is about to run. Stops if anybody asked to.
    ///
    /// Called by [`Instr::Debugger`], which a body carries in front of every
    /// statement only when it was compiled with a debugger attached.
    ///
    /// [`Instr::Debugger`]: crate::bytecode::Instr::Debugger
    pub(crate) fn debug_statement(&mut self, code: crate::function::CodeId, pc: u32) {
        let Some(debug) = self
            .debug
            .as_deref()
            .filter(|debug| debug.on_pause.is_some())
        else {
            return;
        };
        // `pc` is one past the marker, whose span is the statement's.
        let marker = pc.saturating_sub(1);
        let depth = self.frames.len();
        let stepping = debug.stepping;
        let mut stop_for_step = match stepping {
            Stepping::No => false,
            Stepping::Into => true,
            Stepping::Over(was) => depth <= was,
            Stepping::Out(was) => depth < was,
        };
        let any_breakpoints = !debug.lines.is_empty() || !debug.spots.is_empty();
        // Cloned, since locating the instruction borrows the engine. Only while a pause is
        // restricted.
        let only_in = if stop_for_step {
            debug.only_in.clone()
        } else {
            None
        };
        if let Some(wanted) = only_in {
            stop_for_step = self
                .position_of(code, marker)
                .is_some_and(|at| wanted.contains(&at.file));
        }
        // The position is wanted either way once a breakpoint is set, and never otherwise.
        let breakpoint = if any_breakpoints {
            self.position_of(code, marker)
                .and_then(|at| self.breakpoint_at(&at))
        } else {
            None
        };
        let why = match (breakpoint, stop_for_step) {
            (Some(id), _) => Pause::Breakpoint(id),
            (None, true) => Pause::Step,
            (None, false) => return,
        };
        // A step that reaches skipped code carries on into the first statement past it, even one
        // deeper than a step over or out would stop at, as V8 steps out of a blackboxed frame.
        if matches!(why, Pause::Step) && self.skips(code) {
            if let Some(debug) = self.debug.as_deref_mut() {
                debug.stepping = Stepping::Into;
            }
            return;
        }
        self.pause(why);
    }

    /// Whether `code` was compiled from a source a debugger skips.
    fn skips(&mut self, code: crate::function::CodeId) -> bool {
        if self
            .debug
            .as_deref()
            .is_none_or(|debug| debug.skipped.is_empty())
        {
            return false;
        }
        let Some(name) = self
            .codes
            .try_get(code)
            .and_then(|body| self.sources.name(body.source))
        else {
            return false;
        };
        let name = self.strings.to_rust_string(name);
        self.debug
            .as_deref()
            .is_some_and(|debug| debug.skipped.contains(&name))
    }

    /// Whether the running frame's code is skipped.
    fn running_skipped(&mut self) -> bool {
        let Some(code) = self.frames.last().map(|frame| frame.code) else {
            return false;
        };
        self.skips(code)
    }

    /// The `debugger;` statement itself.
    pub(crate) fn debug_keyword(&mut self) {
        if self.debug.is_some() && !self.running_skipped() {
            self.pause(Pause::Statement);
        }
    }

    /// An exception is on its way out of a frame.
    ///
    /// Called before the handler search, so `caught` answers what a "pause on uncaught exceptions"
    /// switch asks.
    pub(crate) fn debug_thrown(&mut self, error: Value) {
        let Some(debug) = self
            .debug
            .as_deref()
            .filter(|debug| debug.on_pause.is_some() && debug.exceptions != Exceptions::Off)
        else {
            return;
        };
        if debug
            .reported
            .as_ref()
            .is_some_and(|held| held.get().bits() == error.bits())
        {
            return;
        }
        let exceptions = debug.exceptions;
        let held = self.persist(error);
        if let Some(debug) = self.debug.as_deref_mut() {
            debug.reported = Some(held);
        }
        let prediction = self.predict(false);
        self.stop_for(exceptions, error, prediction);
    }

    /// Hears of a rejection the program made with `reject` or `Promise.reject`, before it settles.
    pub(crate) fn debug_rejected(&mut self, promise: ObjectId, reason: Value) {
        let Some(debug) = self
            .debug
            .as_deref()
            .filter(|debug| debug.on_pause.is_some() && debug.exceptions != Exceptions::Off)
        else {
            return;
        };
        if self.frames.is_empty() {
            return;
        }
        let exceptions = debug.exceptions;
        let waits = matches!(
            crate::builtins::promise::waiting_on(self, promise),
            crate::builtins::promise::Waiting::Reactions(ref records) if !records.is_empty()
        );
        let prediction = if waits {
            crate::host::predict::Prediction {
                caught: self.promise_catches(promise),
                rejection: true,
            }
        } else {
            self.predict(true)
        };
        self.stop_for(exceptions, reason, prediction);
    }

    /// Stops for a throw or a rejection where the host asked to.
    fn stop_for(
        &mut self,
        exceptions: Exceptions,
        error: Value,
        prediction: crate::host::predict::Prediction,
    ) {
        let crate::host::predict::Prediction { caught, rejection } = prediction;
        let stops = match exceptions {
            Exceptions::Off => false,
            Exceptions::Uncaught => !caught,
            Exceptions::Caught => caught,
            Exceptions::All => true,
        };
        if !stops || self.running_skipped() {
            return;
        }
        // The value is the unwinding's alone until a handler takes it, and the host's pause may
        // run code that collects.
        let guard = self.root(error);
        self.pause(Pause::Thrown {
            error,
            caught,
            rejection,
        });
        self.unroot(guard);
    }

    /// Takes `error` as reported, a rethrow that makes no stop of its own, as an `await` resumes.
    pub(crate) fn carry_thrown(&mut self, error: Value) {
        if self
            .debug
            .as_deref()
            .is_none_or(|debug| debug.exceptions == Exceptions::Off)
        {
            return;
        }
        let held = self.persist(error);
        if let Some(debug) = self.debug.as_deref_mut() {
            debug.reported = Some(held);
        }
    }

    /// The depths at which natives that reject with their callee's throw called, the lowest first.
    pub(crate) fn rejecting_depths(&self) -> &[u32] {
        self.debug
            .as_deref()
            .map_or(&[], |debug| debug.rejecting.as_slice())
    }

    /// Which breakpoint is at a position, if one is.
    fn breakpoint_at(&self, at: &Position) -> Option<u32> {
        let debug = self.debug.as_ref()?;
        let on_line = debug
            .lines
            .get(&at.file)
            .is_some_and(|lines| lines.contains(&at.line));
        let on_spot = debug
            .spots
            .get(&at.file)
            .is_some_and(|spots| spots.contains(&(at.line, at.column)));
        if !on_line && !on_spot {
            return None;
        }
        debug
            .placed
            .iter()
            .find(|(_, (file, line, column))| {
                file == &at.file
                    && *line == at.line
                    && column.is_none_or(|column| column == at.column)
            })
            .map(|(&id, _)| id)
    }

    /// Hands control to the host and acts on what it says.
    ///
    /// Only the callback is taken out meanwhile, so a pause cannot pause itself.
    fn pause(&mut self, why: Pause) {
        // An evaluation that may change nothing does not stop either, as V8 runs its side-effect
        // free evaluation with breaks off. A console's preview runs between keystrokes.
        if self.effects.is_some() {
            return;
        }
        let Some(mut on_pause) = self.debug.as_mut().and_then(|debug| debug.on_pause.take()) else {
            return;
        };
        let depth = self.frames.len();
        // Where the program's stack ends and the debugger's begins, restored afterwards.
        let outer = self.paused_frames.replace(depth);
        let answer = self.in_host(|engine| on_pause(engine, why));
        self.paused_frames = outer;
        // A host that detached or switched debuggers inside its callback meant it.
        let Some(debug) = self.debug.as_mut().filter(|debug| debug.on_pause.is_none()) else {
            return;
        };
        debug.on_pause = Some(on_pause);
        // Whatever the pause was restricted to, it has happened. A step from here goes wherever the
        // code goes.
        debug.only_in = None;
        debug.requested = false;
        debug.stepping = match answer {
            Resume::Continue => Stepping::No,
            Resume::StepInto => Stepping::Into,
            // The depth the answer was given at is what "this frame" means, over stops at the next
            // statement no deeper, out when the stack is shallower than it was.
            Resume::StepOver => Stepping::Over(depth),
            Resume::StepOut => Stepping::Out(depth),
        };
    }
}

impl crate::Engine {
    /// Calls `callee` as a native that turns its throw into a rejection, V8's promise catch.
    pub(crate) fn call_rejecting(
        &mut self,
        callee: Value,
        this: Value,
        args: &[Value],
    ) -> crate::JsResult {
        let depth = self.frames.len() as u32;
        let marked = self.debug.as_deref_mut().map(|debug| {
            debug.rejecting.push(depth);
            debug.rejecting.len()
        });
        let answer = self.call(callee, this, args);
        if let Some(marked) = marked
            && let Some(debug) = self.debug.as_deref_mut()
        {
            debug.rejecting.truncate(marked - 1);
        }
        if answer.is_err() {
            self.forget_thrown();
        }
        answer
    }

    /// Forgets the exception last reported, once a `catch`, the host or a rejection has taken it.
    pub(crate) fn forget_thrown(&mut self) {
        if let Some(debug) = self.debug.as_deref_mut() {
            debug.reported = None;
        }
    }

    /// Whether `function` is one the host marked as only reporting what it catches.
    pub(crate) fn reports_uncaught(&self, function: ObjectId) -> bool {
        !self.reporting_functions.is_empty()
            && self
                .reporting_functions
                .iter()
                .any(|held| held.get() == Value::object(function.raw()))
    }

    /// Counts what `function`'s `catch` takes as uncaught, as V8 counts an embedder's verbose
    /// `TryCatch`.
    pub fn report_catches_as_uncaught(&mut self, function: Value) {
        if !self.is_callable(function) {
            return;
        }
        let held = self.persist(function);
        self.reporting_functions.push(held);
    }
}

impl crate::Engine {
    /// Forgets a step that was asked for in a run that has ended.
    ///
    /// Called where the host enters the engine with nothing on the stack. A breakpoint outlives a
    /// run, that is what one is for, and a step does not, but a pause the host asked for waits
    /// for the run it is meant for.
    pub(crate) fn clear_stepping(&mut self) {
        if let Some(debug) = self.debug.as_mut().filter(|debug| !debug.requested) {
            debug.stepping = Stepping::No;
        }
    }
}
