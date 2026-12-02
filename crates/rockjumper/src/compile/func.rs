// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Functions, classes, and taking a value apart.
//!
//! A frame's slots begin just past the arguments, so a simple parameter list costs nothing, and
//! only patterns and defaults need a prologue. Destructuring follows the iterator protocol, and its
//! array fast path belongs to `GetIterator`, which can check that
//! `Array.prototype[Symbol.iterator]` is unchanged.

use rockjumper_syntax::ast::{ClassId, FuncFlags, FuncId, Node, NodeId, NodeList, PropKind};
use rockjumper_syntax::{Atom, Span};

use crate::bytecode::{Code, CodeFlags, Constant, Instr, Pc};

use super::{BindingInfo, CompScope, Compiler, FunctionCtx, ProgramSource};

/// The names joined by dots, a variable followed by another left out.
fn name_from_stack(stack: &[(super::NameKind, String)]) -> String {
    use super::NameKind;
    let mut name = String::new();
    for (at, (kind, part)) in stack.iter().enumerate() {
        if *kind == NameKind::Variable
            && stack
                .get(at + 1)
                .is_some_and(|(next, _)| *next == NameKind::Variable)
        {
            continue;
        }
        if !name.is_empty() {
            name.push('.');
        }
        name.push_str(part);
    }
    name
}

/// A function left for its first call.
///
/// What the body's stub carries until [`Engine::compile_lazy`] puts the compiled body in its
/// place.
///
/// [`Engine::compile_lazy`]: crate::Engine::compile_lazy
pub(crate) struct Lazy {
    pub(crate) program: std::rc::Rc<ProgramSource>,
    /// Where its text is, its header, and the grammar parameters it was read under.
    pub(crate) again: rockjumper_syntax::Again,
    pub(super) snapshot: Snapshot,
}

impl Lazy {
    /// What keeping it costs, the record and a share of the snapshot's scopes.
    pub(crate) fn memory(&self) -> usize {
        let scopes = &self.snapshot.scopes;
        let held: usize = scopes.len() * size_of::<CompScope>()
            + scopes
                .iter()
                .map(|scope| {
                    scope.bindings.capacity() * (size_of::<Atom>() + size_of::<BindingInfo>() + 1)
                })
                .sum::<usize>();
        size_of::<Self>()
            + 2 * size_of::<usize>()
            + held / std::rc::Rc::strong_count(scopes)
            + self.snapshot.with_scopes.len() * size_of::<usize>()
    }
}

impl std::fmt::Debug for Lazy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Lazy")
            .field("span", &self.again.span)
            .finish_non_exhaustive()
    }
}

/// The code around a function where its closure is written, as compiling it asks.
pub(super) struct Snapshot {
    pub(super) scopes: std::rc::Rc<[CompScope]>,
    // Boxed slices, not vectors, a word less each on every stub, and on every body compiled at its
    // first call, which keeps its snapshot to be flushed (`crate::flush`).
    pub(super) with_scopes: Box<[usize]>,
    pub(super) in_function_context: bool,
    pub(super) class_field_context: bool,
    pub(super) home_context: bool,
    pub(super) super_call_context: bool,
    pub(super) class_span: Option<Span>,
    pub(super) class_strict: bool,
    pub(super) derived_pending: bool,
    pub(super) initializer_pending: bool,
    pub(super) anonymous_function: bool,
    pub(super) forbid_arguments: bool,
    pub(super) switch_depth: u32,
    pub(super) depth: u32,
    /// Whether a direct `eval` or a `with` is written around it ([`Compiler::eval_within`]).
    pub(super) eval_within: bool,
}

/// How many parameters a search of their list stays cheaper for than a set made of them.
const PARAMS_SEARCHED: usize = 8;

/// What [`Instr::DefineMethod`] does with the function.
const METHOD: u8 = 0;
const GETTER: u8 = 1;
const SETTER: u8 = 2;

/// A destructuring target's reference, once its object and its key are in locals.
#[derive(Clone, Copy)]
struct Reference {
    /// The first of the three locals, object, key, and a place for the value.
    base: u32,
    /// Which of the three kinds of write it is.
    kind: RefKind,
}

/// What a held reference writes through.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RefKind {
    /// `o[k]`.
    Property,
    /// `o.#k`, carrying the constant that names it, the write's cache line.
    Private(u32),
    /// A name resolved at run time, carrying the constant that names it.
    Name(u32),
    /// `super.k` or `super[k]`, the base above the home object, the key and `this`.
    Super,
}

impl Compiler<'_> {
    /// Compiles a function or defers it, and emits the instruction that closes over it.
    pub(super) fn emit_closure(&mut self, ctx: &mut FunctionCtx, func: FuncId, span: Span) {
        // The name inferred for a function written with none, asked before the body is compiled,
        // which has names of its own.
        let inferred = self.inference_for(func);
        self.emit_closure_called(ctx, func, inferred, span);
    }

    /// [`Compiler::emit_closure`] of an anonymous function, under its inferred name.
    ///
    /// [`Code::inferred`](crate::bytecode::Code). A class's constructor takes the class's.
    fn emit_closure_called(
        &mut self,
        ctx: &mut FunctionCtx,
        func: FuncId,
        inferred: crate::heap::string::StringId,
        span: Span,
    ) {
        // A body dropped as it was read waits for its first call. One the tree kept, a program
        // compiled whole, or a function likely called at once, is compiled now.
        let code = if self.ast.func(func).is_dropped() {
            self.defer_function(func, inferred)
        } else {
            let code = self.function_code(func, inferred);
            self.engine.alloc_code(code)
        };
        let code = self.reused(code);
        let constant = ctx.constant(Constant::Function(code));
        ctx.emit(Instr::Closure(constant), span);
    }

    /// The function a site made before its body was flushed (`crate::flush`), where there is one.
    ///
    /// Made all the same, so the compiler's state changes as it did the first time.
    fn reused(&mut self, made: crate::function::CodeId) -> crate::function::CodeId {
        if self.reuse.is_empty() {
            return made;
        }
        let span = self.engine.codes.get(made).span;
        self.reuse
            .get_mut(&span)
            .and_then(std::collections::VecDeque::pop_front)
            .unwrap_or(made)
    }

    /// A function's stub for its first call, holding what is asked before its body runs.
    ///
    /// Its name, length, source and header flags, as [`Compiler::function_code`] sets them, and the
    /// snapshot to compile the body later. The body's flags take the careful answer.
    fn defer_function(
        &mut self,
        func: FuncId,
        inferred: crate::heap::string::StringId,
    ) -> crate::function::CodeId {
        let shape = self.ast.func(func);
        let (name, arity, span, header, free) =
            (shape.name, shape.arity, shape.span, shape.flags, shape.free);
        let arrow = header.contains(FuncFlags::ARROW);
        let mut flags = CodeFlags::LAZY;
        for (from, to) in [
            (FuncFlags::STRICT, CodeFlags::STRICT),
            (FuncFlags::ARROW, CodeFlags::ARROW),
            (FuncFlags::GENERATOR, CodeFlags::GENERATOR),
            (FuncFlags::ASYNC, CodeFlags::ASYNC),
            (FuncFlags::SIMPLE_PARAMS, CodeFlags::SIMPLE_PARAMS),
        ] {
            if header.contains(from) {
                flags.insert(to);
            }
        }
        if header.intersects(
            FuncFlags::METHOD
                .union(FuncFlags::GETTER)
                .union(FuncFlags::SETTER),
        ) {
            flags.insert(CodeFlags::METHOD);
        }
        let derived_pending = std::mem::take(&mut self.derived_pending);
        if header.contains(FuncFlags::CONSTRUCTOR) {
            flags.insert(CodeFlags::CONSTRUCTOR);
            if derived_pending {
                flags.insert(CodeFlags::DERIVED);
            }
        }
        if self.in_function_context || !arrow {
            flags.insert(CodeFlags::IN_FUNCTION);
        }
        if arrow && self.class_field_context {
            flags.insert(CodeFlags::CLASS_FIELD);
        }
        let (home, super_call) = self.contexts_of(arrow, flags);
        if home {
            flags.insert(CodeFlags::HOME);
        }
        if super_call {
            flags.insert(CodeFlags::SUPER_CALL);
        }
        // Only what the function resolves outside itself is kept, the private names it writes among
        // them. An `eval` in it finds its names in the scopes it runs in.
        let ast = self.ast;
        let free: &[Atom] = ast.names(free);
        let names = || free.iter();
        let scopes = if names().any(|name| {
            self.scopes
                .iter()
                .any(|scope| scope.bindings.contains_key(name))
        }) {
            self.scopes
                .iter()
                .map(|scope| {
                    let mut shell = scope.shell();
                    for name in names() {
                        if let Some(&info) = scope.bindings.get(name) {
                            shell.bindings.insert(*name, info);
                        }
                    }
                    shell
                })
                .collect()
        } else {
            // None of its names is bound in them, the shells, shared with the stub before where
            // nothing has changed since ([`Compiler::shells`]).
            match &self.shells {
                Some(shells)
                    if shells.len() == self.scopes.len()
                        && shells
                            .iter()
                            .zip(&self.scopes)
                            .all(|(kept, scope)| kept.same_shell(scope)) =>
                {
                    std::rc::Rc::clone(shells)
                }
                _ => {
                    let shells: std::rc::Rc<[CompScope]> =
                        self.scopes.iter().map(CompScope::shell).collect();
                    self.shells = Some(std::rc::Rc::clone(&shells));
                    shells
                }
            }
        };
        let snapshot = Snapshot {
            scopes,
            with_scopes: self.with_scopes.as_slice().into(),
            in_function_context: self.in_function_context,
            class_field_context: self.class_field_context,
            home_context: self.home_context,
            super_call_context: self.super_call_context,
            class_span: self.class_span,
            class_strict: self.class_strict,
            derived_pending,
            initializer_pending: std::mem::take(&mut self.initializer_pending),
            anonymous_function: std::mem::take(&mut self.anonymous_function),
            forbid_arguments: self.forbid_arguments,
            switch_depth: self.switch_depth,
            depth: self.depth,
            eval_within: self.eval_within,
        };
        let mut code = Code::new(self.engine.atom_string(name), self.source);
        code.inferred = inferred;
        code.flags = flags;
        code.arity = arity;
        code.param_count = self.ast.func(func).param_count;
        // A class constructor's source text is the class's, as the compiled body's is.
        code.span = Self::text_range(match self.class_span {
            Some(class) if header.contains(FuncFlags::CONSTRUCTOR) => class,
            _ => span,
        });
        let again = rockjumper_syntax::Again::of(self.ast.func(func));
        code.lazy = Some(std::rc::Rc::new(Lazy {
            program: std::rc::Rc::clone(self.program),
            again,
            snapshot,
        }));
        self.engine.alloc_code(code)
    }

    /// What `super` means in a function about to be compiled, home object and constructor.
    ///
    /// An arrow keeps what the code around it has.
    fn contexts_of(&self, arrow: bool, flags: CodeFlags) -> (bool, bool) {
        if arrow {
            return (self.home_context, self.super_call_context);
        }
        (
            flags.intersects(CodeFlags::METHOD.union(CodeFlags::CONSTRUCTOR)),
            flags.contains(CodeFlags::DERIVED),
        )
    }

    /// One function compiled into a code object, not yet given an id.
    pub(super) fn function_code(
        &mut self,
        func: FuncId,
        inferred: crate::heap::string::StringId,
    ) -> Code {
        let shape = self.ast.func(func).clone();
        let name = self.engine.atom_string(shape.name);
        let mut flags = CodeFlags::empty();
        if shape.flags.contains(FuncFlags::STRICT) {
            flags.insert(CodeFlags::STRICT);
        }
        if rockjumper_syntax::privileged_now() {
            flags.insert(CodeFlags::PRIVILEGED);
        }
        if shape.flags.contains(FuncFlags::ARROW) {
            flags.insert(CodeFlags::ARROW);
        }
        if shape.flags.contains(FuncFlags::GENERATOR) {
            flags.insert(CodeFlags::GENERATOR);
        }
        if shape.flags.contains(FuncFlags::ASYNC) {
            flags.insert(CodeFlags::ASYNC);
        }
        if shape.flags.intersects(
            FuncFlags::METHOD
                .union(FuncFlags::GETTER)
                .union(FuncFlags::SETTER),
        ) {
            flags.insert(CodeFlags::METHOD);
        }
        if shape.flags.contains(FuncFlags::CONSTRUCTOR) {
            flags.insert(CodeFlags::CONSTRUCTOR);
            if std::mem::take(&mut self.derived_pending) {
                flags.insert(CodeFlags::DERIVED);
            }
        }
        if shape.flags.contains(FuncFlags::SIMPLE_PARAMS) {
            flags.insert(CodeFlags::SIMPLE_PARAMS);
        }
        // What a direct `eval` can reach, asked of this function, not the program.
        let outer_captured = self.assume_captured;
        let outer_dynamic = self.dynamic_names;
        let outer_eval_dynamic = self.eval_dynamic;
        let outer_within = self.eval_within;
        let outer_own_eval = self.own_eval;
        let reachable = self.eval_body_program;
        // What names a function written inside this one is its own business, and `this` is this
        // function's, which a constructor's name stands for.
        let outer_infer = std::mem::take(&mut self.infer);
        let outer_members = std::mem::take(&mut self.members_infer);
        let outer_enclosing = std::mem::replace(&mut self.enclosing, shape.name);
        // An `eval` or a `with` here or in a function around this one.
        self.own_eval = shape.flags.contains(FuncFlags::USES_DIRECT_EVAL);
        self.eval_within = outer_within || self.own_eval;
        // Three questions a direct `eval` raises, asked apart. A name it cannot resolve may be the
        // caller's.
        self.dynamic_names = reachable || self.eval_within;
        // Whether an `eval` could put a binding in front of one that resolved.
        self.eval_dynamic = self.eval_within;
        // Its own bindings need names only if something will look for them by name.
        self.assume_captured = self.debugging || shape.flags.contains(FuncFlags::ENCLOSES_EVAL);

        // An arrow has whatever the function it was written in has. Anything else has its own.
        let arrow = shape.flags.contains(FuncFlags::ARROW);
        let outer_context = self.in_function_context;
        let outer_field = self.class_field_context;
        let (outer_home, outer_super_call) = (self.home_context, self.super_call_context);
        self.in_function_context = outer_context || !arrow;
        self.class_field_context = arrow && outer_field;
        (self.home_context, self.super_call_context) = self.contexts_of(arrow, flags);
        if self.in_function_context {
            flags.insert(CodeFlags::IN_FUNCTION);
        }
        if self.class_field_context {
            flags.insert(CodeFlags::CLASS_FIELD);
        }
        if self.home_context {
            flags.insert(CodeFlags::HOME);
        }
        if self.super_call_context {
            flags.insert(CodeFlags::SUPER_CALL);
        }

        let mut ctx = FunctionCtx::new(name, self.source, flags);
        // Known before the body, whose scopes a debugger names by it.
        ctx.code.inferred = inferred;
        // What the program never writes may be fixed, absent `eval` and debugger
        // ([`BindingInfo::fixed`]).
        ctx.fixable = !self.debugging
            && self.program.checks.is_none()
            && !shape
                .flags
                .intersects(FuncFlags::USES_DIRECT_EVAL.union(FuncFlags::ENCLOSES_EVAL));
        // What an `eval` in reach may name, it needs kept, the scope the closure was made in.
        let dynamic_context =
            reachable || self.eval_within || shape.flags.contains(FuncFlags::ENCLOSES_EVAL);
        ctx.parent_scope_needed.set(dynamic_context);
        // A class constructor's source text is the *class*, not the constructor, `C.toString()`
        // gives back the whole `class C { … }`, which is the text a program can parse again.
        ctx.code.span = Self::text_range(match self.class_span {
            Some(class) if shape.flags.contains(FuncFlags::CONSTRUCTOR) => class,
            _ => shape.span,
        });
        ctx.code.origin = Some(Box::new(crate::bytecode::Origin::Read(
            rockjumper_syntax::Again::of(&shape),
        )));
        // A function's statements produce no completion value, but a debugger marks them.
        let outer_marking = std::mem::replace(&mut self.mark_statements, self.debugging);
        ctx.completion = None;
        ctx.code.arity = shape.arity;
        ctx.code.param_count = self.ast.list(shape.params).len() as u32;
        // The function's scopes go on the shared stack, marked so that a name resolved past them
        // is known to belong to an enclosing frame.
        ctx.scope_base = self.scopes.len();
        ctx.var_scope = ctx.scope_base;
        self.scopes
            .push(CompScope::function(self.assume_captured).with_eval(self.own_eval));
        // The scope instruction is reserved here and written once the body shows it is needed.
        let scope_placeholder = ctx.emit(Instr::Nop, shape.span);
        // A base class's constructor defines the instance's fields before its parameters are bound
        // and before its body runs, one call of the class's initializer with `this`.
        if std::mem::take(&mut self.initializer_pending)
            && shape.flags.contains(FuncFlags::CONSTRUCTOR)
        {
            Self::emit_initializer_call(&mut ctx, shape.span);
        }

        let params: Vec<NodeId> = self.ast.list(shape.params).to_vec();
        // Annex B's block-level function declaration writes to the function's `var` of that name,
        // and a parameter of that name is not one, it keeps what the caller passed.
        for &param in &params {
            self.pattern_names(param, &mut ctx.param_names);
        }
        if ctx.param_names.len() > PARAMS_SEARCHED {
            ctx.param_set = ctx.param_names.iter().copied().collect();
        }
        if !arrow {
            self.with_captures(Some(func), |compiler| {
                compiler.bind_implicit(&mut ctx, Self::is_captured_here, shape.span);
                // `arguments` an arrow or an `eval` may read is made now.
                let named = compiler
                    .current_captures
                    .is_some_and(|set| set.binary_search(&Atom::ARGUMENTS).is_ok())
                    || shape.flags.contains(FuncFlags::ENCLOSES_EVAL);
                if named && !ctx.has_param(Atom::ARGUMENTS) {
                    ctx.code.flags.insert(CodeFlags::USES_ARGUMENTS);
                    compiler.declare(&mut ctx, Atom::ARGUMENTS, false, false, true);
                    ctx.emit(Instr::GetArguments, shape.span);
                    compiler.emit_init(&mut ctx, Atom::ARGUMENTS, shape.span);
                }
            });
        }
        // Slots `0 .. params.len()` are the incoming arguments, written by the caller. A plain
        // parameter binds to its slot directly. Anything else reads it and binds from there.
        ctx.locals = params.len() as u32;

        // An arrow has no `arguments` of its own, so never needs the mapping.
        let wanted = !shape.flags.contains(FuncFlags::ARROW)
            && shape
                .flags
                .intersects(FuncFlags::USES_ARGUMENTS.union(FuncFlags::ENCLOSES_EVAL));
        let outer_mapping = std::mem::replace(&mut self.mapping_wanted, wanted);
        // Where the body's own environment is opened, when it needs one.
        let mut body_scope = None;
        self.with_captures(Some(func), |compiler| {
            // A function expression's own name is bound around the whole function, parameters
            // included.
            compiler.bind_own_name(&mut ctx, &shape);
            compiler.bind_parameters(&mut ctx, &params, shape.span);
            // Where a direct `eval` in a default value is still running.
            ctx.code.params_end = ctx.here();
            // Defaults or patterns need a second environment, hiding the body's declarations from
            // them.
            body_scope = compiler.open_body_scope(&mut ctx, &params, shape.span);
            // A generator binds its parameters at the call, so destructuring errors throw from it.
            if flags.contains(CodeFlags::GENERATOR) {
                // The body's beginning is placed at the parameter list, where a `throw` reaching a
                // generator not yet started is reported.
                ctx.emit(
                    Instr::GeneratorStart,
                    Span::new(shape.params_span.start, shape.span.end),
                );
            }

            // Its calls, where precise coverage counts them.
            compiler.cover_function(&mut ctx, shape.span);
            match compiler.ast.get(shape.body) {
                Some(Node::Block(list)) => {
                    // A function declared by a parameter's name writes the parameter as the call
                    // starts, which no assignment in the program says.
                    if ctx.mapped_unwritten {
                        let mut declared = Vec::new();
                        for &item in compiler.ast.list(list) {
                            compiler.hoisted_function_name(item, &mut declared);
                        }
                        ctx.mapped_unwritten = !declared.iter().any(|&name| ctx.has_param(name));
                    }
                    compiler.hoist(&mut ctx, list, true);
                    compiler.seed_body_vars(&mut ctx, list, shape.span);
                    // A function body disposes of its own `using` declarations on the way out,
                    // however it leaves.
                    match compiler.declares_resources(list) {
                        Some(waiting) => {
                            compiler.statements_disposing(&mut ctx, list, waiting, shape.span);
                        }
                        None => compiler.statements(&mut ctx, list),
                    }
                    compiler.mark_empty_body(&mut ctx, list, shape.body);
                    ctx.emit(Instr::ReturnUndefined, shape.span);
                }
                Some(_) => {
                    // A concise arrow body is an expression, and its value is the return value.
                    // Under a debugger it is a place to stop, as V8 stops at its return.
                    if compiler.mark_statements {
                        let span = compiler.ast.span(shape.body);
                        ctx.emit(Instr::Debugger(false), span);
                    }
                    compiler.expression(&mut ctx, shape.body);
                    ctx.emit(Instr::Return, shape.span);
                }
                None => {
                    ctx.emit(Instr::ReturnUndefined, shape.span);
                }
            }
        });

        self.mark_statements = outer_marking;
        self.mapping_wanted = outer_mapping;
        if let Some(at) = body_scope
            && self.scopes[ctx.var_scope].runtime
        {
            let own =
                std::mem::replace(&mut self.scopes[ctx.var_scope], CompScope::function(false));
            let index = self.register_scope_names(&mut ctx, &own, crate::host::ScopeKind::Function);
            self.scopes[ctx.var_scope] = own;
            ctx.code.instrs[at as usize] = Instr::PushScope(index);
        }
        if self.scopes[ctx.scope_base].runtime {
            let own =
                std::mem::replace(&mut self.scopes[ctx.scope_base], CompScope::function(false));
            let index = self.register_scope_names(&mut ctx, &own, crate::host::ScopeKind::Function);
            self.scopes[ctx.scope_base] = own;
            ctx.code.instrs[scope_placeholder as usize] = Instr::PushScope(index);
        }
        self.scopes.truncate(ctx.scope_base);
        self.in_function_context = outer_context;
        self.class_field_context = outer_field;
        (self.home_context, self.super_call_context) = (outer_home, outer_super_call);
        self.assume_captured = outer_captured;
        self.dynamic_names = outer_dynamic;
        self.eval_dynamic = outer_eval_dynamic;
        self.eval_within = outer_within;
        self.own_eval = outer_own_eval;
        self.infer = outer_infer;
        self.members_infer = outer_members;
        self.enclosing = outer_enclosing;
        self.refuse_full(&ctx);
        ctx.finish(self.engine.tiering())
    }

    /// What is inferred for an anonymous function, its target's dotted names.
    fn inference_for(&mut self, func: FuncId) -> crate::heap::string::StringId {
        let shape = self.ast.func(func);
        // The name an anonymous function is given where it is written, by its binding or its
        // key, which is what V8 calls it.
        let given = self.named_by.take();
        if shape.name != Atom::EMPTY || shape.flags.contains(FuncFlags::CONSTRUCTOR) {
            return crate::heap::string::StringId::NONE;
        }
        let method = FuncFlags::METHOD
            .union(FuncFlags::GETTER)
            .union(FuncFlags::SETTER);
        let stack = if shape.flags.intersects(method) {
            // A member of a computed key has no name until it runs. It is called by where its
            // object literal is written, or its class, whose body names nothing itself.
            if self.infer.is_empty() {
                self.members_infer.clone()
            } else {
                self.infer.clone()
            }
        } else {
            if let Some(name) = given {
                return self.engine.atom_string(name);
            }
            // One written right among a call's arguments is named by nothing.
            if matches!(self.infer.last(), None | Some(super::Inferred::Arguments)) {
                return crate::heap::string::StringId::NONE;
            }
            self.infer.clone()
        };
        let name = self.inferred_name(&stack);
        if name.is_empty() {
            crate::heap::string::StringId::NONE
        } else {
            self.engine.string(&name)
        }
    }

    /// The name V8's inferrer makes of a stack, outermost first.
    fn inferred_name(&mut self, stack: &[super::Inferred]) -> String {
        use super::{Inferred, NameKind};
        let mut names = Vec::new();
        for &part in stack {
            match part {
                Inferred::Target(node) | Inferred::Callee(node) => {
                    names.extend(self.inferred_names(node).unwrap_or_default());
                }
                Inferred::Key(key) => names.push((NameKind::Literal, self.text_of(key))),
                Inferred::Arguments => {}
            }
        }
        name_from_stack(&names)
    }

    /// The name inferred from the targets being assigned, outermost first.
    pub(super) fn inferred_name_of(&mut self, targets: &[NodeId]) -> String {
        let mut stack = Vec::new();
        for &target in targets {
            if let Some(names) = self.inferred_names(target) {
                stack.extend(names);
            }
        }
        name_from_stack(&stack)
    }

    /// The names an assignment target pushes on the inferrer's stack.
    pub(super) fn inferred_names(
        &mut self,
        target: NodeId,
    ) -> Option<Vec<(crate::compile::NameKind, String)>> {
        use crate::compile::NameKind;
        match self.ast.node(target) {
            Node::Ident(name) => Some(vec![(NameKind::Variable, self.text_of(name))]),
            Node::This => {
                let enclosing = self.text_of(self.enclosing);
                // Only a constructor's name, one that begins with a capital, is taken.
                Some(
                    if enclosing.chars().next().is_some_and(char::is_uppercase) {
                        vec![(NameKind::Enclosing, enclosing)]
                    } else {
                        Vec::new()
                    },
                )
            }
            Node::Member {
                object,
                property,
                computed,
                ..
            } => {
                let mut names = self.inferred_names_deeper(object)?;
                let key = if computed {
                    match self.ast.node(property) {
                        Node::Str(text) => {
                            let text = self.ast.text(text).to_string();
                            // A string that is an index is no name.
                            if text
                                .parse::<u32>()
                                .is_ok_and(|index| index.to_string() == text && index != u32::MAX)
                            {
                                "<computed>".to_string()
                            } else {
                                text
                            }
                        }
                        _ => "<computed>".to_string(),
                    }
                } else {
                    match self.ast.node(property) {
                        Node::PrivateName(name) => format!("#{}", self.text_of(name)),
                        _ => self.property_text(property),
                    }
                };
                if key != "prototype" {
                    names.push((NameKind::Literal, key));
                }
                Some(names)
            }
            _ => None,
        }
    }

    /// [`Compiler::inferred_names`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    fn inferred_names_deeper(
        &mut self,
        target: NodeId,
    ) -> Option<Vec<(crate::compile::NameKind, String)>> {
        if !self.room() {
            return None;
        }
        self.inferred_names(target)
    }

    /// A non-computed property's name, as written.
    fn property_text(&mut self, property: NodeId) -> String {
        let atom = self.property_name(property);
        self.text_of(atom)
    }

    /// Pushes a target's names for the right-hand side, answering what to cut back to.
    pub(super) fn begin_inference(&mut self, target: NodeId) -> usize {
        let before = self.infer.len();
        // A target written in parentheses is no reference names are read from.
        if !self.ast.is_parenthesized(target) {
            self.infer.push(super::Inferred::Target(target));
        }
        before
    }

    /// Cuts the inferrer's stack back to where [`Compiler::begin_inference`] found it.
    pub(super) fn end_inference(&mut self, before: usize) {
        self.infer.truncate(before);
    }

    /// A named function expression can say its own name inside itself.
    ///
    /// The binding sits in an environment around the function, so the body's declarations hide it.
    fn bind_own_name(&mut self, ctx: &mut FunctionCtx, shape: &rockjumper_syntax::ast::Func) {
        // `new Function` writes `anonymous` into the text, but the function sees the global
        // environment.
        let dynamic = std::mem::take(&mut self.anonymous_function);
        let name = shape.name;
        // A method's name is the property it is stored under, not a name it gave itself, only a
        // function *expression* with a binding identifier binds one, and an arrow never does.
        let borrowed = FuncFlags::DECLARATION
            .union(FuncFlags::METHOD)
            .union(FuncFlags::GETTER)
            .union(FuncFlags::SETTER)
            .union(FuncFlags::CONSTRUCTOR)
            .union(FuncFlags::ARROW);
        if name == Atom::EMPTY || shape.flags.intersects(borrowed) {
            return;
        }
        if dynamic {
            return;
        }
        if self.scopes[ctx.scope_base..]
            .iter()
            .any(|scope| scope.bindings.contains_key(&name))
        {
            return;
        }
        // `arguments` is bound inside this name's environment, so the name is never bound.
        if name == Atom::ARGUMENTS {
            return;
        }
        let captured = self.is_captured_here(name);
        self.declare(ctx, name, true, false, captured);
        self.soften(name);
        ctx.emit(Instr::GetCallee, shape.span);
        self.emit_init(ctx, name, shape.span);
    }

    /// Declares the parameters and emits whatever prologue the complicated ones need.
    fn bind_parameters(&mut self, ctx: &mut FunctionCtx, params: &[NodeId], span: Span) {
        // Defaults or patterns get their own environment, every name uninitialized before any
        // default.
        let simple = params
            .iter()
            .all(|&param| matches!(self.ast.get(param), Some(Node::Ident(_))));
        // A mapped `arguments` object shares its parameters' bindings.
        let mapping = simple && !ctx.code.flags.contains(CodeFlags::STRICT) && self.mapping_wanted;
        // Which it follows only where something writes a parameter, by its name or through the
        // object. No `eval` or debugger reaching the function, and none of the names written in
        // the whole program, leaves the object, for as long as nothing has made it. A function
        // declared by one of the names is ruled out with the body.
        ctx.mapped_unwritten = mapping
            && ctx.fixable
            && params.iter().all(|&param| {
                matches!(self.ast.get(param), Some(Node::Ident(name))
                    if name != Atom::ARGUMENTS
                        && self.program.assigned.binary_search(&name).is_err())
            });
        if !simple {
            self.declare_parameter_names(ctx, params);
        }
        // Where each name is last, a repeated name binding only its last position, asked once
        // rather than of every later parameter at each.
        let last: rustc_hash::FxHashMap<Atom, usize> = if mapping && params.len() > PARAMS_SEARCHED
        {
            params
                .iter()
                .enumerate()
                .filter_map(|(at, &param)| match self.ast.get(param) {
                    Some(Node::Ident(name)) => Some((name, at)),
                    _ => None,
                })
                .collect()
        } else {
            rustc_hash::FxHashMap::default()
        };
        for (index, &param) in params.iter().enumerate() {
            let slot = index as u32;
            match self.ast.node(param) {
                Node::Ident(name) if simple => {
                    let captured = mapping || self.is_captured_here(name);
                    if captured {
                        // A captured parameter has to move to the scope object, so the slot the
                        // caller wrote is read once and copied.
                        self.declare(ctx, name, false, false, true);
                        ctx.emit(Instr::GetLocal(slot), span);
                        self.emit_init(ctx, name, span);
                        self.settle_parameter(ctx, name, mapping);
                        if mapping {
                            // Where it went, for `arguments`, a repeated name binding only its last
                            // position.
                            let again = if last.is_empty() {
                                params[index + 1..].iter().any(|&later| {
                                    matches!(self.ast.get(later), Some(Node::Ident(other)) if other == name)
                                })
                            } else {
                                last.get(&name).is_some_and(|&at| at > index)
                            };
                            let at = if again {
                                u32::MAX
                            } else {
                                self.resolve_visible(ctx, name)
                                    .map_or(u32::MAX, |(found, _)| found.slot)
                            };
                            ctx.code.mapped_params.push(at);
                        }
                    } else {
                        self.declare_at(ctx, name, slot);
                    }
                }
                Node::RestElement(target) => {
                    ctx.emit(Instr::RestArgs(slot), span);
                    self.bind_pattern(ctx, target, true, span);
                }
                other => {
                    ctx.emit(Instr::GetArg(slot), span);
                    if let Node::AssignPattern { left, right } = other {
                        ctx.emit(Instr::Dup, span);
                        ctx.emit(Instr::PushUndefined, span);
                        ctx.emit(Instr::StrictEq, span);
                        let skip = ctx.emit_jump(Instr::JumpIfFalse, span);
                        ctx.emit(Instr::Pop, span);
                        self.expression_inferred(ctx, right, left);
                        ctx.patch(skip);
                        self.bind_pattern(ctx, left, true, span);
                    } else {
                        self.bind_pattern(ctx, param, true, span);
                    }
                }
            }
        }
    }

    /// Opens the body's own variable environment where the parameter list needs one.
    ///
    /// Answers where the `PushScope` will go, if one turns out needed.
    fn open_body_scope(
        &mut self,
        ctx: &mut FunctionCtx,
        params: &[NodeId],
        span: Span,
    ) -> Option<Pc> {
        let simple = params
            .iter()
            .all(|&param| matches!(self.ast.get(param), Some(Node::Ident(_))));
        if simple {
            return None;
        }
        self.scopes
            .push(CompScope::function(self.assume_captured).with_eval(self.own_eval));
        ctx.var_scope = self.scopes.len() - 1;
        Some(ctx.emit(Instr::Nop, span))
    }

    /// Gives each of the body's `var`s the value its same-named parameter holds.
    ///
    /// `FunctionDeclarationInstantiation` step 27.
    fn seed_body_vars(&self, ctx: &mut FunctionCtx, list: NodeList, span: Span) {
        if ctx.var_scope == ctx.scope_base {
            return;
        }
        let mut declared = Vec::new();
        for &item in self.ast.list(list) {
            self.hoisted_function_name(item, &mut declared);
        }
        // Asked of sets, each parameter against every declaration and every copy being the square
        // of a long list's count.
        let declared: rustc_hash::FxHashSet<Atom> = declared.into_iter().collect();
        let mut taken: rustc_hash::FxHashSet<(u32, bool)> = rustc_hash::FxHashSet::default();
        // One scope out, if the body's environment turned out to need a scope object of its own.
        let out = u16::from(self.scopes[ctx.var_scope].runtime);
        let mut copies: Vec<(u32, BindingInfo, BindingInfo)> = Vec::new();
        for &name in &ctx.param_names {
            if declared.contains(&name) {
                continue;
            }
            let Some(&from) = self.scopes[ctx.scope_base].bindings.get(&name) else {
                continue;
            };
            let Some(&to) = self.scopes[ctx.var_scope].bindings.get(&name) else {
                continue;
            };
            if !taken.insert((to.slot, to.captured)) {
                continue;
            }
            copies.push((to.slot, from, to));
        }
        // In slot order, so that the same source always compiles to the same bytecode.
        copies.sort_by_key(|&(slot, ..)| slot);
        for (_, from, to) in copies {
            let load = if from.captured {
                Instr::GetVar {
                    depth: out,
                    index: from.slot,
                }
            } else {
                Instr::GetLocal(from.slot)
            };
            ctx.emit(load, span);
            let store = if to.captured {
                Instr::SetVar {
                    depth: 0,
                    index: to.slot,
                }
            } else {
                Instr::SetLocal(to.slot)
            };
            ctx.emit(store, span);
        }
    }

    /// The name a statement declares as a function, if it declares one.
    pub(super) fn hoisted_function_name(&self, id: NodeId, out: &mut Vec<Atom>) {
        if id.is_none() {
            return;
        }
        match self.ast.node(id) {
            Node::ExportNamed(decl) => {
                let inner = self.ast.module_decl(decl).declaration;
                self.hoisted_function_name(inner, out);
            }
            Node::ExportDefault(value) => self.hoisted_function_name(value, out),
            Node::Function(func) => {
                let shape = self.ast.func(func);
                if shape.flags.contains(FuncFlags::DECLARATION) && shape.name != Atom::EMPTY {
                    out.push(shape.name);
                }
            }
            _ => {}
        }
    }

    /// Creates every parameter binding, in its dead zone, before any default runs.
    fn declare_parameter_names(&mut self, ctx: &mut FunctionCtx, params: &[NodeId]) {
        let mut names = Vec::new();
        for &param in params {
            self.pattern_names(param, &mut names);
        }
        for name in names {
            if self
                .scopes
                .last()
                .is_some_and(|scope| scope.bindings.contains_key(&name))
            {
                continue;
            }
            let captured = self.is_captured_here(name);
            self.declare(ctx, name, false, true, captured);
            self.emit_declare_empty(ctx, name);
        }
    }

    /// Marks a captured plain parameter settled where nothing can write it after the call.
    ///
    /// The program writes it nowhere, no `arguments` is mapped onto it, and no `eval` and no
    /// debugger reaches the function ([`BindingInfo::settled`]). A name given twice holds the last
    /// argument from before any closure is made.
    fn settle_parameter(&mut self, ctx: &FunctionCtx, name: Atom, mapping: bool) {
        if !ctx.fixable
            || mapping
            || name == Atom::ARGUMENTS
            || self.program.assigned.binary_search(&name).is_ok()
        {
            return;
        }
        if let Some(binding) = self
            .scopes
            .last_mut()
            .and_then(|scope| scope.bindings.get_mut(&name))
            && binding.captured
            && !binding.constant
            && !binding.dead_zone
            && !binding.import
        {
            binding.settled = true;
        }
    }

    /// Declares a name at a slot the caller already chose.
    fn declare_at(&mut self, _ctx: &mut FunctionCtx, name: Atom, slot: u32) {
        let scope = self.scopes.last_mut().expect("a scope is always open");
        scope.bindings.insert(
            name,
            BindingInfo {
                slot,
                captured: false,
                constant: false,
                dead_zone: false,
                initialized: false,
                soft: false,
                lexical: false,
                import: false,
                fixed: false,
                settled: false,
                private_method: false,
            },
        );
    }

    /// Takes the value on the stack apart into a pattern, popping it.
    ///
    /// `lexical` is `Some(true)` for a `let`/`const` declaration, `Some(false)` for a `var`, and
    /// `None` for a destructuring *assignment*, whose targets may be arbitrary references.
    pub(super) fn destructure(
        &mut self,
        ctx: &mut FunctionCtx,
        pattern: NodeId,
        lexical: Option<bool>,
        span: Span,
    ) {
        match self.ast.node(pattern) {
            Node::ArrayPattern(list) | Node::Array(list) => {
                let items: Vec<NodeId> = self.ast.list(list).to_vec();
                let lines = self.iterator_lines(ctx, false);
                // Placed where an error message finds it, a declaration's pattern at its
                // initializer, any other at the pattern.
                let at = ctx
                    .initializer_at
                    .take()
                    .unwrap_or_else(|| self.ast.span(pattern).start);
                ctx.emit(
                    Instr::GetIterator(lines),
                    Span::new(at, self.ast.span(pattern).end),
                );
                // Anything that throws while the pattern is taken apart owes the iterator a
                // `return()`.
                let guarded_depth = ctx.depth;
                let guard = ctx.code.handlers.len() as u32;
                let record = crate::bytecode::Handler {
                    start: ctx.here(),
                    end: ctx.here(),
                    catch: Pc::MAX,
                    priority: crate::bytecode::Handler::rank(ctx.code.handlers.len(), true),
                    stack_depth: guarded_depth,
                    scope_depth: self.runtime_scope_depth(ctx),
                };
                ctx.code.handlers.push(record);
                // A `yield` inside may be resumed with `return()`, so the iterator is registered.
                self.push_target_kind(ctx, Atom::EMPTY, false, crate::compile::Held::Iterator);
                for item in items {
                    if item.is_none() {
                        // A hole still advances the iterator, and asks it nothing but whether it is
                        // done, `IteratorStep` reads no `value`, so neither does this.
                        ctx.emit(Instr::IteratorSkip, span);
                        continue;
                    }
                    if let Node::RestElement(target) = self.ast.node(item) {
                        // The rest target's reference is evaluated first too, for the same reason.
                        let held = self.emit_reference(ctx, target, lexical, span);
                        ctx.emit(Instr::IteratorRest, span);
                        match held {
                            Some(held) => Self::store_through_reference(ctx, held, span),
                            None => self.bind_or_assign(ctx, target, lexical, span),
                        }
                        continue;
                    }
                    // A target's object and key are evaluated before the iterator is asked.
                    let target = match self.ast.node(item) {
                        Node::AssignPattern { left, .. } => left,
                        _ => item,
                    };
                    let held = self.emit_reference(ctx, target, lexical, span);
                    let done = ctx.emit_jump(Instr::IteratorNext, span);
                    let past = ctx.emit_jump(Instr::Jump, span);
                    ctx.patch(done);
                    // An exhausted iterator gives `undefined`, which a default then replaces. The
                    // step that finds it finished jumps here with nothing pushed.
                    ctx.depth -= 1;
                    ctx.emit(Instr::PushUndefined, span);
                    ctx.patch(past);
                    let Some(held) = held else {
                        self.bind_or_assign(ctx, item, lexical, span);
                        continue;
                    };
                    if let Node::AssignPattern { right, left } = self.ast.node(item) {
                        let skip = self.emit_default_named(ctx, right, left, span);
                        ctx.patch(skip);
                    }
                    Self::store_through_reference(ctx, held, span);
                }
                ctx.targets.pop().expect("a target was pushed");
                let guarded_end = ctx.here();
                ctx.emit(Instr::IteratorClose, span);
                let past = ctx.emit_jump(Instr::Jump, span);
                let landing = ctx.here();
                ctx.code.handlers[guard as usize].end = guarded_end;
                ctx.code.handlers[guard as usize].catch = landing;
                ctx.depth = guarded_depth + 1;
                ctx.emit(Instr::IteratorCloseThrow, span);
                ctx.patch(past);
            }
            Node::ObjectPattern(list) | Node::Object(list) => {
                // `RequireObjectCoercible` comes before any property is read.
                ctx.initializer_at = None;
                let at = crate::message::callsite::pattern_position(self.ast, pattern);
                ctx.emit(
                    Instr::RequireCoercible,
                    Span::new(at, self.ast.span(pattern).end),
                );
                let items: Vec<NodeId> = self.ast.list(list).to_vec();
                let has_rest = items
                    .iter()
                    .any(|&item| matches!(self.ast.get(item), Some(Node::RestElement(_))));
                // The rest needs the keys taken, collected into an array in a frame slot.
                let keys_slot = has_rest.then(|| {
                    let slot = ctx.locals;
                    ctx.locals += 1;
                    ctx.emit(Instr::NewArray(items.len() as u32), span);
                    ctx.emit(Instr::SetLocal(slot), span);
                    slot
                });
                for item in items {
                    match self.ast.node(item) {
                        Node::RestElement(target) => {
                            // `value keys` in, the fresh object out, and the value stays, because a
                            // rest may be followed by nothing but is still inside the loop.
                            let held = self.emit_reference(ctx, target, lexical, span);
                            ctx.emit(Instr::Dup, span);
                            if let Some(slot) = keys_slot {
                                ctx.emit(Instr::GetLocal(slot), span);
                            } else {
                                ctx.emit(Instr::PushUndefined, span);
                            }
                            ctx.emit(Instr::ObjectRest, span);
                            match held {
                                Some(held) => Self::store_through_reference(ctx, held, span),
                                None => self.bind_or_assign(ctx, target, lexical, span),
                            }
                        }
                        Node::Property {
                            key,
                            value,
                            computed,
                            ..
                        } => {
                            ctx.emit(Instr::Dup, span);
                            if computed {
                                self.expression(ctx, key);
                                ctx.emit(Instr::ToPropertyKey, span);
                            } else {
                                let name = self.property_name(key);
                                let id = self.engine.atom_string(name);
                                let constant = ctx.constant(Constant::String(id));
                                ctx.emit(Instr::PushConst(constant), span);
                            }
                            if let Some(slot) = keys_slot {
                                // Remember the key, so the rest knows to leave it out.
                                ctx.emit(Instr::GetLocal(slot), span);
                                ctx.emit(Instr::DupSecond, span);
                                ctx.emit(Instr::AppendElem, span);
                                ctx.emit(Instr::Pop, span);
                            }
                            // A target's object and key are evaluated before the source property is
                            // read.
                            let target = match self.ast.node(value) {
                                Node::AssignPattern { left, .. } => left,
                                _ => value,
                            };
                            let held = self.emit_reference(ctx, target, lexical, span);
                            ctx.emit(Instr::GetElem, span);
                            let Some(held) = held else {
                                self.bind_or_assign(ctx, value, lexical, span);
                                continue;
                            };
                            if let Node::AssignPattern { right, left } = self.ast.node(value) {
                                let skip = self.emit_default_named(ctx, right, left, span);
                                ctx.patch(skip);
                            }
                            Self::store_through_reference(ctx, held, span);
                        }
                        _ => self.fail("this cannot be part of a pattern"),
                    }
                }
                ctx.emit(Instr::Pop, span);
            }
            _ => self.bind_or_assign(ctx, pattern, lexical, span),
        }
    }

    /// Binds or assigns one target, evaluating its reference before its value exists.
    fn emit_reference(
        &mut self,
        ctx: &mut FunctionCtx,
        target: NodeId,
        lexical: Option<bool>,
        span: Span,
    ) -> Option<Reference> {
        // A `let` or a `const` resolves in the environment the declaration is making, which no
        // `with` is in front of. A `var` and an assignment both resolve where the code is running.
        if lexical == Some(true) {
            return None;
        }
        if let Some(Node::Ident(name)) = self.ast.get(target)
            && self.is_by_name(ctx, name)
        {
            let index = self.name_constant(ctx, name);
            let base = ctx.locals;
            ctx.locals += 3;
            ctx.emit(Instr::ResolveName(index), span);
            ctx.emit(Instr::SetLocal(base + 1), span);
            ctx.emit(Instr::SetLocal(base), span);
            return Some(Reference {
                base,
                kind: RefKind::Name(index),
            });
        }
        if lexical.is_some() {
            return None;
        }
        let Some(Node::Member {
            object,
            property,
            computed,
            ..
        }) = self.ast.get(target)
        else {
            return None;
        };
        if self.is_super(object) {
            // `MakeSuperPropertyReference`, taken now, `this` first, then the key.
            let base = ctx.locals;
            ctx.locals += 4;
            self.emit_this(ctx, span);
            ctx.emit(Instr::SetLocal(base + 3), span);
            if computed {
                self.expression(ctx, property);
            } else {
                let name = self.property_name(property);
                let constant = self.name_constant(ctx, name);
                ctx.emit(Instr::PushConst(constant), span);
            }
            ctx.emit(Instr::SetLocal(base + 1), span);
            self.emit_super_base(ctx, span);
            ctx.emit(Instr::SetLocal(base), span);
            return Some(Reference {
                base,
                kind: RefKind::Super,
            });
        }
        let private = matches!(self.ast.get(property), Some(Node::PrivateName(_)));
        let mut private_line = 0;
        // Into locals rather than onto the stack, the iterator's own three values have to stay on
        // top for the step that follows, and the reference has to outlive it.
        let base = ctx.locals;
        ctx.locals += 3;
        self.expression(ctx, object);
        ctx.emit(Instr::SetLocal(base), span);
        if private {
            let Some(Node::PrivateName(atom)) = self.ast.get(property) else {
                return None;
            };
            let name = self.private_atom(atom);
            self.emit_load(ctx, name, span);
            private_line = self.name_constant(ctx, name);
        } else if computed {
            // The key stays unconverted, since `ToPropertyKey` belongs to the write.
            self.expression(ctx, property);
        } else {
            let name = self.property_name(property);
            let constant = self.name_constant(ctx, name);
            ctx.emit(Instr::PushConst(constant), span);
        }
        ctx.emit(Instr::SetLocal(base + 1), span);
        Some(Reference {
            base,
            kind: if private {
                RefKind::Private(private_line)
            } else {
                RefKind::Property
            },
        })
    }

    /// Writes the value on top of the stack through a reference held in three locals.
    fn store_through_reference(ctx: &mut FunctionCtx, held: Reference, span: Span) {
        let base = held.base;
        ctx.emit(Instr::SetLocal(base + 2), span);
        if let RefKind::Super = held.kind {
            // base key value this, as `super[k] = v` leaves them, the key converted only now.
            ctx.emit(Instr::GetLocal(base), span);
            ctx.emit(Instr::GetLocal(base + 1), span);
            ctx.emit(Instr::ToPropertyKey, span);
            ctx.emit(Instr::GetLocal(base + 2), span);
            ctx.emit(Instr::GetLocal(base + 3), span);
            ctx.emit(Instr::SetElemSuper, span);
            ctx.emit(Instr::Pop, span);
            return;
        }
        ctx.emit(Instr::GetLocal(base), span);
        ctx.emit(Instr::GetLocal(base + 1), span);
        ctx.emit(Instr::GetLocal(base + 2), span);
        let store = match held.kind {
            RefKind::Private(line) => Instr::SetPrivate(line),
            RefKind::Property => Instr::SetElem,
            RefKind::Name(index) => Instr::SetNameRef(index),
            RefKind::Super => return,
        };
        ctx.emit(store, span);
        ctx.emit(Instr::Pop, span);
    }

    fn bind_or_assign(
        &mut self,
        ctx: &mut FunctionCtx,
        target: NodeId,
        lexical: Option<bool>,
        span: Span,
    ) {
        match self.ast.node(target) {
            Node::AssignPattern { left, right } => {
                ctx.emit(Instr::Dup, span);
                ctx.emit(Instr::PushUndefined, span);
                ctx.emit(Instr::StrictEq, span);
                let skip = ctx.emit_jump(Instr::JumpIfFalse, span);
                ctx.emit(Instr::Pop, span);
                self.expression_inferred(ctx, right, left);
                ctx.patch(skip);
                self.bind_or_assign_deeper(ctx, left, lexical, span);
            }
            Node::ArrayPattern(_) | Node::ObjectPattern(_) => {
                self.destructure(ctx, target, lexical, span);
            }
            // The same target handed on, no level deeper.
            _ => match lexical {
                Some(true) => self.bind_pattern(ctx, target, true, span),
                Some(false) => self.bind_pattern(ctx, target, false, span),
                None => self.assign_to(ctx, target, span),
            },
        }
    }

    /// [`Compiler::bind_or_assign`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    fn bind_or_assign_deeper(
        &mut self,
        ctx: &mut FunctionCtx,
        target: NodeId,
        lexical: Option<bool>,
        span: Span,
    ) {
        if self.room() {
            self.bind_or_assign(ctx, target, lexical, span);
        }
    }

    /// A class's strict part compiled into a body that may be sloppy (`class_strict`).
    fn class_part(&mut self, ctx: &mut FunctionCtx, expression: NodeId) {
        let outer_strict = std::mem::replace(&mut self.class_strict, true);
        let from = ctx.here();
        self.expression(ctx, expression);
        self.class_strict = outer_strict;
        if !ctx.code.flags.contains(CodeFlags::STRICT) && self.writes_anything(expression) {
            let to = ctx.here();
            ctx.code.strict_sites.push((from, to));
        }
    }

    /// Whether an expression assigns, updates or deletes anywhere in it.
    fn writes_anything(&self, expression: NodeId) -> bool {
        let span = self.ast.span(expression);
        let mut at = expression;
        loop {
            let inside = self.ast.span(at);
            if at != expression && inside != Span::default() && inside.end <= span.start {
                return false;
            }
            match self.ast.get(at) {
                Some(Node::Assign { .. } | Node::Update { .. }) => return true,
                Some(Node::Unary {
                    op: rockjumper_syntax::ast::UnaryOp::Delete,
                    ..
                }) => return true,
                _ => {}
            }
            let Some(below) = at.index().checked_sub(1) else {
                return false;
            };
            at = NodeId::from_index(below);
        }
    }

    /// Emits a class expression, leaving the constructor on the stack.
    pub(super) fn emit_class(&mut self, ctx: &mut FunctionCtx, class: ClassId, span: Span) {
        self.emit_class_named(ctx, class, Atom::EMPTY, span);
    }

    /// The same, for an anonymous class named by its target.
    ///
    /// The name goes on before the static members, so a member called `name` wins.
    pub(super) fn emit_class_named(
        &mut self,
        ctx: &mut FunctionCtx,
        class: ClassId,
        inferred: Atom,
        span: Span,
    ) {
        // What names an anonymous class is the inferrer's stack as it stands here. What is written
        // in its body is named by its own members, but for those of a computed key.
        let outer = std::mem::take(&mut self.infer);
        let outer_members = std::mem::replace(&mut self.members_infer, outer.clone());
        self.class_depth += 1;
        self.emit_class_body(ctx, class, inferred, span);
        self.class_depth -= 1;
        self.members_infer = outer_members;
        // The class itself by the targets assigned since a call's arguments began, if any.
        let begun = outer
            .iter()
            .rposition(|part| matches!(part, super::Inferred::Arguments))
            .map_or(0, |at| at + 1);
        let targets: Vec<NodeId> = outer[begun..]
            .iter()
            .filter_map(|part| match part {
                super::Inferred::Target(target) => Some(*target),
                _ => None,
            })
            .collect();
        if inferred == Atom::EMPTY
            && self.ast.class(class).name == Atom::EMPTY
            && !targets.is_empty()
        {
            let name = self.inferred_name_of(&targets);
            if !name.is_empty() {
                let id = self.engine.string(&name);
                let constant = ctx.constant(Constant::String(id));
                ctx.emit(Instr::InferClassName(constant), span);
            }
        }
        self.infer = outer;
    }

    /// [`Compiler::emit_class_named`], inside the class.
    fn emit_class_body(
        &mut self,
        ctx: &mut FunctionCtx,
        class: ClassId,
        inferred: Atom,
        span: Span,
    ) {
        // Taken now, before a class in the heritage could take it instead.
        let naming = std::mem::replace(&mut self.class_naming, super::ClassNaming::Known);
        let shape = self.ast.class(class).clone();
        let members: Vec<NodeId> = self.ast.list(shape.body).to_vec();
        // Static initializers run after every member is defined.
        let has_statics = members.iter().any(|&member| match self.ast.get(member) {
            Some(Node::StaticBlock(_)) => true,
            Some(Node::PropertyDef { is_static, .. }) => is_static,
            _ => false,
        });
        let statics = has_statics.then(|| {
            let slot = ctx.locals;
            ctx.locals += 1;
            slot
        });

        // A class body binds its own name and its private names in one scope.
        let named = shape.name != Atom::EMPTY;
        let privates = self.private_names(&members);
        // The instance fields, in order, what the class's initializer defines on each instance.
        let fields: Vec<NodeId> = members
            .iter()
            .copied()
            .filter(|&member| {
                matches!(
                    self.ast.get(member),
                    Some(Node::PropertyDef {
                        is_static: false,
                        ..
                    })
                )
            })
            .collect();
        let derived = shape.super_class.is_some();
        // The heritage sees the class's name but not its private names.
        let split = derived && !privates.is_empty();
        let mut bindings: Vec<(Atom, bool, bool)> = Vec::with_capacity(privates.len() + 1);
        if named {
            bindings.push((shape.name, true, true));
        }
        let private_bindings: Vec<(Atom, bool, bool)> =
            privates.iter().map(|&name| (name, true, true)).collect();
        if !split {
            bindings.extend(private_bindings.iter().copied());
        }
        let had_scope = if bindings.is_empty() {
            false
        } else {
            let previous = std::mem::replace(&mut self.assume_captured, true);
            let scope = self.enter_block(ctx, &bindings, span);
            self.assume_captured = previous;
            scope
        };

        if let Some(slot) = statics {
            ctx.emit(Instr::NewArray(0), span);
            ctx.emit(Instr::SetLocal(slot), span);
        }

        // The heritage is evaluated first, and `PushEmpty` distinguishes "no `extends`" from
        // `extends null`, which are different, the second gives a prototype of `null`.
        if shape.super_class.is_some() {
            // Every part of a class is strict code, and the heritage is compiled into whatever
            // function holds the class, which may not be. See `Compiler::class_strict`.
            self.class_part(ctx, shape.super_class);
        } else {
            ctx.emit(Instr::PushEmpty, span);
        }

        let had_private_scope = split && {
            let previous = std::mem::replace(&mut self.assume_captured, true);
            let scope = self.enter_block(ctx, &private_bindings, span);
            self.assume_captured = previous;
            scope
        };
        // A write to a private method is refused, which is told where the name is bound.
        for name in self.private_method_names(&members) {
            if let Some(info) = self
                .scopes
                .iter_mut()
                .rev()
                .find_map(|scope| scope.bindings.get_mut(&name))
            {
                info.private_method = true;
            }
        }
        // Each private name is made once, as the class is evaluated.
        for &name in &privates {
            let text = self.engine.atom_string(name);
            let constant = ctx.constant(Constant::String(text));
            ctx.emit(Instr::NewPrivateName(constant), span);
            self.emit_init(ctx, name, span);
        }

        // The constructor, written or supplied.
        let explicit = members
            .iter()
            .find_map(|&member| match self.ast.node(member) {
                Node::MethodDef {
                    key,
                    value,
                    kind: PropKind::Method,
                    is_static: false,
                    computed: false,
                } => (self.property_name(key) == Atom::CONSTRUCTOR).then_some(value),
                _ => None,
            });
        // `class A {}` has `A.name === "A"` however the constructor was written, a class's name
        // comes from the class, not from the function inside it, which is often anonymous.
        let class_name = if shape.name == Atom::EMPTY {
            inferred
        } else {
            shape.name
        };
        // A trace names the constructor's frames after the class.
        let called = if class_name == Atom::EMPTY {
            crate::heap::string::StringId::NONE
        } else {
            self.engine.atom_string(class_name)
        };
        match explicit {
            Some(value) => {
                let Node::Function(func) = self.ast.node(value) else {
                    return;
                };
                let outer = self.class_span.replace(span);
                let outer_derived = std::mem::replace(&mut self.derived_pending, derived);
                self.initializer_pending = !derived && !fields.is_empty();
                self.emit_closure_called(ctx, func, called, span);
                self.initializer_pending = false;
                self.derived_pending = outer_derived;
                self.class_span = outer;
            }
            None if !derived && !fields.is_empty() => {
                // A base class with fields and no constructor gets one calling the initializer.
                self.emit_base_constructor(ctx, called, span);
            }
            None => {
                // A default constructor is built rather than parsed, its source text the class's.
                // A text too long for a string is none, and the class shows as built.
                let (from, to) = Self::text_range(span);
                match self.engine.source_slice(self.source, from, to) {
                    Some(id) => {
                        let constant = ctx.constant(Constant::String(id));
                        ctx.emit(Instr::PushConst(constant), span);
                    }
                    None => {
                        ctx.emit(Instr::PushUndefined, span);
                    }
                }
            }
        }
        ctx.emit(Instr::MakeClassPair, span);

        // Always named, an anonymous class `""`.
        let id = if class_name == Atom::EMPTY {
            self.engine.string("")
        } else {
            self.engine.atom_string(class_name)
        };
        let constant = ctx.constant(Constant::String(id));
        // The pair is `ctor proto`. The name goes on the constructor, put on top for it.
        ctx.emit(Instr::Swap, span);
        if naming == super::ClassNaming::FromKey && shape.name == Atom::EMPTY {
            // `key proto ctor` to `key proto key ctor`, named from the key right under it, and
            // back, before any static field runs, which may read `this.name`.
            ctx.emit(Instr::Peek(2), span);
            ctx.emit(Instr::Swap, span);
            ctx.emit(Instr::NameFromKey(0), span);
            ctx.emit(Instr::Swap, span);
            ctx.emit(Instr::Pop, span);
        } else if naming == super::ClassNaming::LikeCallee && shape.name == Atom::EMPTY {
            // The value of a field, named as its initializer is, which a computed field name
            // settles only when the class around it is defined.
            ctx.emit(Instr::NameLikeCallee, span);
        } else {
            ctx.emit(Instr::SetFunctionName(constant), span);
        }
        ctx.emit(Instr::Swap, span);

        for member in members {
            let member_span = self.ast.span(member);
            match self.ast.node(member) {
                Node::MethodDef {
                    key,
                    value,
                    kind,
                    is_static,
                    computed,
                } => {
                    if !computed && !is_static && self.property_name(key) == Atom::CONSTRUCTOR {
                        continue;
                    }
                    let member = match kind {
                        PropKind::Get => GETTER,
                        PropKind::Set => SETTER,
                        _ => METHOD,
                    };
                    // A private method is installed on each instance, so a brand check is a lookup.
                    if let Some(Node::PrivateName(atom)) = self.ast.get(key) {
                        let name = self.private_atom(atom);
                        if is_static {
                            ctx.emit(Instr::Peek(1), member_span);
                            self.emit_load(ctx, name, member_span);
                            let Node::Function(func) = self.ast.node(value) else {
                                continue;
                            };
                            self.emit_closure(ctx, func, member_span);
                            ctx.emit(Instr::DefineMethod(member), member_span);
                            ctx.emit(Instr::Pop, member_span);
                        } else {
                            self.emit_load(ctx, name, member_span);
                            let Node::Function(func) = self.ast.node(value) else {
                                continue;
                            };
                            self.emit_closure(ctx, func, member_span);
                            let kind = match member {
                                GETTER => crate::runtime::GETTER_MEMBER,
                                SETTER => crate::runtime::SETTER_MEMBER,
                                _ => crate::runtime::METHOD_MEMBER,
                            };
                            ctx.emit(Instr::DefineField(kind), member_span);
                        }
                        continue;
                    }
                    // The stack is `ctor proto`. A static member goes on the constructor.
                    ctx.emit(Instr::Peek(u32::from(is_static)), member_span);
                    if computed {
                        // Strict, for the same reason the heritage is.
                        self.class_part(ctx, key);
                        ctx.emit(Instr::ToPropertyKey, member_span);
                    } else {
                        let name = self.property_name(key);
                        let id = self.engine.atom_string(name);
                        let constant = ctx.constant(Constant::String(id));
                        ctx.emit(Instr::PushConst(constant), member_span);
                    }
                    let Node::Function(func) = self.ast.node(value) else {
                        continue;
                    };
                    self.emit_closure(ctx, func, member_span);
                    // The name comes from the key, whether it was written or computed, and an
                    // accessor is named for what it does as well, `get f`, `set f`.
                    let which = match member {
                        GETTER => 1,
                        SETTER => 2,
                        _ => 0,
                    };
                    ctx.emit(Instr::NameFromKey(which), member_span);
                    ctx.emit(Instr::DefineMethod(member), member_span);
                    ctx.emit(Instr::Pop, member_span);
                }
                Node::PropertyDef {
                    key,
                    value,
                    is_static: false,
                    computed,
                } => {
                    // An instance field's computed key is evaluated here, once, in order.
                    if computed {
                        // Strict, for the same reason the heritage is.
                        self.class_part(ctx, key);
                        ctx.emit(Instr::ToPropertyKey, member_span);
                        ctx.emit(Instr::PushUndefined, member_span);
                        ctx.emit(Instr::DefineField(crate::runtime::KEY_MEMBER), member_span);
                    }
                    let _ = value;
                }
                Node::PropertyDef {
                    key,
                    value,
                    is_static: true,
                    computed,
                } => {
                    let Some(slot) = statics else { continue };
                    if let Some(Node::PrivateName(atom)) = self.ast.get(key) {
                        let name = self.private_atom(atom);
                        self.emit_load(ctx, name, member_span);
                        // `static #f = () => 1` names the arrow `#f`, hash and all.
                        self.emit_initializer(
                            ctx,
                            value,
                            name,
                            shape.implicit.statics,
                            member_span,
                        );
                        ctx.emit(Instr::DeferStatic(slot), member_span);
                        continue;
                    }
                    if computed {
                        // Strict, for the same reason the heritage is.
                        self.class_part(ctx, key);
                        ctx.emit(Instr::ToPropertyKey, member_span);
                    } else {
                        let name = self.property_name(key);
                        let id = self.engine.atom_string(name);
                        let constant = ctx.constant(Constant::String(id));
                        ctx.emit(Instr::PushConst(constant), member_span);
                    }
                    let name = if computed {
                        Atom::EMPTY
                    } else {
                        self.property_name(key)
                    };
                    self.emit_initializer(ctx, value, name, shape.implicit.statics, member_span);
                    if computed && self.is_anonymous(value) {
                        ctx.emit(Instr::NameFromKey(0), member_span);
                    }
                    ctx.emit(Instr::DeferStatic(slot), member_span);
                }
                Node::StaticBlock(list) => {
                    let Some(slot) = statics else { continue };
                    ctx.emit(Instr::PushEmpty, member_span);
                    self.emit_static_block(ctx, list, shape.implicit.statics, member_span);
                    ctx.emit(Instr::DeferStatic(slot), member_span);
                }
                _ => {}
            }
        }
        if !fields.is_empty() {
            self.emit_field_initializer(ctx, &fields, shape.implicit.instance, span);
            ctx.emit(Instr::SetInitializer, span);
        }

        // The class's own name is bound after every element and before static initializers.
        if named {
            ctx.emit(Instr::Swap, span);
            ctx.emit(Instr::Dup, span);
            self.emit_init(ctx, shape.name, span);
            ctx.emit(Instr::Swap, span);
        }

        if let Some(slot) = statics {
            // The call has no position, so a trace places the frame at the first character.
            ctx.emit(Instr::RunStatics(slot), Span::new(0, span.end));
        }
        // Drop the prototype, leaving the constructor.
        ctx.emit(Instr::Pop, span);
        if split {
            self.leave_block(ctx, had_private_scope, span);
        }
        if !bindings.is_empty() {
            self.leave_block(ctx, had_scope, span);
        }
    }

    /// The distinct private names a class body declares, each as its own binding atom.
    ///
    /// `#x` and `x` share a lexer atom, so the binding is interned under the written form.
    fn private_names(&mut self, members: &[NodeId]) -> Vec<Atom> {
        let mut out: Vec<Atom> = Vec::new();
        // Asked of a set, since a search of the list would square a long class's count.
        let mut seen = rustc_hash::FxHashSet::default();
        for &member in members {
            let (Node::MethodDef { key, .. } | Node::PropertyDef { key, .. }) =
                self.ast.node(member)
            else {
                continue;
            };
            let Some(Node::PrivateName(atom)) = self.ast.get(key) else {
                continue;
            };
            let name = self.private_atom(atom);
            if seen.insert(name) {
                out.push(name);
            }
        }
        out
    }

    /// The private names a class body declares as methods or accessors.
    fn private_method_names(&mut self, members: &[NodeId]) -> Vec<Atom> {
        let mut out = Vec::new();
        for &member in members {
            let Node::MethodDef { key, .. } = self.ast.node(member) else {
                continue;
            };
            let Some(Node::PrivateName(atom)) = self.ast.get(key) else {
                continue;
            };
            out.push(self.private_atom(atom));
        }
        out
    }

    /// Where a refused private write is shown, at a method's name or a field's `=`.
    pub(super) fn private_write_at(&self, name: Atom, property: NodeId, span: Span) -> Span {
        let method = self
            .scopes
            .iter()
            .rev()
            .find_map(|scope| scope.bindings.get(&name))
            .is_some_and(|info| info.private_method);
        if method {
            Span::new(self.ast.span(property).start, span.end)
        } else {
            span
        }
    }

    /// The binding atom for a private name written `#x`.
    pub(super) fn private_atom(&mut self, atom: Atom) -> Atom {
        let text = self.engine.interner.resolve(atom).to_string();
        self.engine.interner.intern(&format!("#{text}"))
    }

    /// The call of the class's field initializer with `this`, and nothing left on the stack.
    fn emit_initializer_call(ctx: &mut FunctionCtx, span: Span) {
        ctx.emit(Instr::GetInitializer, span);
        ctx.emit(Instr::GetThis, span);
        ctx.emit(Instr::Call(0), span);
        ctx.emit(Instr::Pop, span);
    }

    /// The constructor of a base class that wrote none but has fields, the initializer's call.
    fn emit_base_constructor(
        &mut self,
        ctx: &mut FunctionCtx,
        called: crate::heap::string::StringId,
        span: Span,
    ) {
        let label = self.engine.string("constructor");
        let mut inner = FunctionCtx::new(
            label,
            self.source,
            CodeFlags::STRICT
                .union(CodeFlags::CONSTRUCTOR)
                .union(CodeFlags::HOME)
                .union(CodeFlags::IN_FUNCTION)
                .union(CodeFlags::SIMPLE_PARAMS),
        );
        inner.completion = None;
        inner.code.span = Self::text_range(span);
        inner.code.inferred = called;
        inner.scope_base = self.scopes.len();
        self.scopes
            .push(CompScope::function(false).with_eval(self.own_eval));
        let scope_placeholder = inner.emit(Instr::Nop, span);
        Self::emit_initializer_call(&mut inner, span);
        inner.emit(Instr::PushUndefined, span);
        inner.emit(Instr::Return, span);
        self.finish_inner(ctx, inner, scope_placeholder, span);
    }

    /// The class's field initializer, defining every instance field on `this`, as a closure.
    ///
    /// A field is its own function code with its own `this`.
    fn emit_field_initializer(
        &mut self,
        ctx: &mut FunctionCtx,
        fields: &[NodeId],
        implicit: u8,
        span: Span,
    ) {
        // Named, which is what a trace says of it.
        let label = self.engine.string(crate::trace::INSTANCE_INITIALIZER);
        let mut inner = FunctionCtx::new(
            label,
            self.source,
            CodeFlags::STRICT
                .union(CodeFlags::METHOD)
                .union(CodeFlags::HOME)
                .union(CodeFlags::CLASS_FIELD)
                .union(CodeFlags::IN_FUNCTION)
                .union(CodeFlags::SIMPLE_PARAMS),
        );
        inner.completion = None;
        // From the first field to the last, the range V8 gives its initializer.
        inner.code.span = match (fields.first(), fields.last()) {
            (Some(&first), Some(&last)) => {
                let last = self.before_semicolon(self.ast.span(last));
                Self::text_range(Span::new(self.ast.span(first).start, last.end))
            }
            _ => Self::text_range(span),
        };
        inner.scope_base = self.scopes.len();
        self.scopes
            .push(CompScope::function(false).with_eval(self.own_eval));
        let scope_placeholder = inner.emit(Instr::Nop, span);
        self.cover_function(&mut inner, span);
        // A field initializer is function code, an arrow written in one has a `this` and a
        // `new.target`, and a direct `eval` inside may name them.
        let held = self.enter_field_body(&mut inner, implicit, span);
        inner.emit(Instr::GetThis, span);
        // Every field one more property of each instance (`Code::expected_properties`).
        inner.code.expected_properties = u8::try_from(fields.len()).unwrap_or(u8::MAX);
        let mut computed_seen = 0;
        for &field in fields {
            let field_span = self.ast.span(field);
            let Node::PropertyDef {
                key,
                value,
                computed,
                ..
            } = self.ast.node(field)
            else {
                continue;
            };
            if let Some(Node::PrivateName(atom)) = self.ast.get(key) {
                let name = self.private_atom(atom);
                self.emit_load(&mut inner, name, field_span);
                let text = self.engine.atom_string(name);
                let constant = inner.constant(Constant::String(text));
                // `#f = () => 1` names the arrow `#f`, hash and all.
                if !self.field_class_named(&mut inner, value, Some(name)) {
                    self.emit_field_value(&mut inner, value, field_span);
                    if self.is_anonymous(value) {
                        inner.emit(Instr::SetFunctionName(constant), field_span);
                    }
                }
                inner.emit(Instr::DefinePrivate(constant), field_span);
            } else if computed {
                inner.emit(Instr::FieldKey(computed_seen), field_span);
                computed_seen += 1;
                if !self.field_class_named(&mut inner, value, None) {
                    self.emit_field_value(&mut inner, value, field_span);
                    if self.is_anonymous(value) {
                        inner.emit(Instr::NameFromKey(0), field_span);
                    }
                }
                inner.emit(Instr::DefineComputed, field_span);
            } else {
                let name = self.property_name(key);
                let id = self.engine.atom_string(name);
                let constant = inner.constant(Constant::String(id));
                if !self.field_class_named(&mut inner, value, Some(name)) {
                    self.emit_field_value(&mut inner, value, field_span);
                    if self.is_anonymous(value) {
                        inner.emit(Instr::SetFunctionName(constant), field_span);
                    }
                }
                inner.emit(Instr::DefineProp(constant), field_span);
            }
        }
        inner.emit(Instr::Pop, span);
        inner.emit(Instr::PushUndefined, span);
        inner.emit(Instr::Return, span);
        self.leave_field_body(held);
        self.finish_inner(ctx, inner, scope_placeholder, span);
    }

    /// Enters a field initializer or `static` block body, its own function code.
    ///
    /// Its arrows' implicit bindings ([`rockjumper_syntax::ast::FieldImplicit`]) are declared,
    /// every binding assumed captured. Hands back what [`Compiler::leave_field_body`] restores.
    fn enter_field_body(&mut self, inner: &mut FunctionCtx, implicit: u8, span: Span) -> [bool; 5] {
        let held = [
            std::mem::replace(&mut self.assume_captured, true),
            std::mem::replace(&mut self.in_function_context, true),
            std::mem::replace(&mut self.class_field_context, true),
            std::mem::replace(&mut self.home_context, true),
            std::mem::replace(&mut self.super_call_context, false),
        ];
        let wanted =
            |_: &Self, name: Atom| implicit & rockjumper_syntax::ast::implicit_field_bit(name) != 0;
        self.bind_implicit(inner, wanted, span);
        held
    }

    /// Leaves a body [`Compiler::enter_field_body`] entered.
    fn leave_field_body(&mut self, held: [bool; 5]) {
        [
            self.assume_captured,
            self.in_function_context,
            self.class_field_context,
            self.home_context,
            self.super_call_context,
        ] = held;
    }

    /// A field's value, an anonymous class named by the field, else `false`, nothing emitted.
    fn field_class_named(
        &mut self,
        inner: &mut FunctionCtx,
        value: NodeId,
        name: Option<Atom>,
    ) -> bool {
        let Some(Node::Class(class)) = self.ast.get(value) else {
            return false;
        };
        if self.ast.class(class).name != Atom::EMPTY {
            return false;
        }
        let span = self.ast.span(value);
        if let Some(name) = name {
            self.emit_class_named(inner, class, name, span);
        } else {
            self.class_naming = super::ClassNaming::FromKey;
            self.expression(inner, value);
            self.class_naming = super::ClassNaming::Known;
        }
        true
    }

    fn emit_field_value(&mut self, inner: &mut FunctionCtx, value: NodeId, span: Span) {
        if value.is_none() {
            inner.emit(Instr::PushUndefined, span);
        } else {
            self.expression(inner, value);
        }
    }

    /// Pushes a static field's initializer as a closure for after the class body.
    ///
    /// Compiled as a method for its own `this` and `super`.
    fn emit_initializer(
        &mut self,
        ctx: &mut FunctionCtx,
        value: NodeId,
        name: Atom,
        implicit: u8,
        span: Span,
    ) {
        let label = self.engine.atom_string(name);
        let mut inner = FunctionCtx::new(
            label,
            self.source,
            CodeFlags::STRICT
                .union(CodeFlags::METHOD)
                .union(CodeFlags::HOME)
                .union(CodeFlags::CLASS_FIELD)
                .union(CodeFlags::IN_FUNCTION),
        );
        inner.completion = None;
        let own = self.before_semicolon(span);
        inner.code.span = Self::text_range(own);
        inner.scope_base = self.scopes.len();
        self.scopes
            .push(CompScope::function(false).with_eval(self.own_eval));
        let scope_placeholder = inner.emit(Instr::Nop, span);
        self.cover_function(&mut inner, span);
        let held = self.enter_field_body(&mut inner, implicit, span);
        if value.is_none() {
            inner.emit(Instr::PushUndefined, span);
        } else {
            // A field is a named evaluation, the name settled when the class is defined.
            let class = matches!(self.ast.get(value), Some(Node::Class(class)) if self.ast.class(class).name == Atom::EMPTY);
            if class {
                self.class_naming = super::ClassNaming::LikeCallee;
            }
            self.named_by = (name != Atom::EMPTY && self.anonymous_function(value)).then_some(name);
            self.expression(&mut inner, value);
            self.named_by = None;
            self.class_naming = super::ClassNaming::Known;
            if !class && self.is_anonymous(value) {
                inner.emit(Instr::NameLikeCallee, span);
            }
        }
        inner.emit(Instr::Return, span);
        self.leave_field_body(held);
        self.finish_inner(ctx, inner, scope_placeholder, span);
    }

    /// The same for a `static { … }` block, whose body is statements rather than an expression.
    fn emit_static_block(
        &mut self,
        ctx: &mut FunctionCtx,
        list: NodeList,
        implicit: u8,
        span: Span,
    ) {
        let label = self.engine.string("");
        let mut inner = FunctionCtx::new(
            label,
            self.source,
            CodeFlags::STRICT
                .union(CodeFlags::METHOD)
                .union(CodeFlags::HOME)
                .union(CodeFlags::CLASS_FIELD)
                .union(CodeFlags::IN_FUNCTION),
        );
        inner.completion = None;
        inner.code.span = Self::text_range(span);
        inner.scope_base = self.scopes.len();
        self.scopes
            .push(CompScope::function(false).with_eval(self.own_eval));
        let scope_placeholder = inner.emit(Instr::Nop, span);
        self.cover_function(&mut inner, span);
        let held = self.enter_field_body(&mut inner, implicit, span);
        self.hoist(&mut inner, list, true);
        // Its `using` declarations are disposed of at its end, as a function body's are. A static
        // block cannot `await`, so there is no waiting kind to be had here.
        match self.declares_resources(list) {
            Some(waiting) => self.statements_disposing(&mut inner, list, waiting, span),
            None => self.statements(&mut inner, list),
        }
        inner.emit(Instr::ReturnUndefined, span);
        self.leave_field_body(held);
        self.finish_inner(ctx, inner, scope_placeholder, span);
    }

    /// Closes a synthetic function body and emits the closure that makes it.
    fn finish_inner(
        &mut self,
        ctx: &mut FunctionCtx,
        mut inner: FunctionCtx,
        scope_placeholder: u32,
        span: Span,
    ) {
        if self.scopes[inner.scope_base].runtime {
            let own = std::mem::replace(
                &mut self.scopes[inner.scope_base],
                CompScope::function(false),
            );
            let index =
                self.register_scope_names(&mut inner, &own, crate::host::ScopeKind::Function);
            self.scopes[inner.scope_base] = own;
            inner.code.instrs[scope_placeholder as usize] = Instr::PushScope(index);
        }
        self.scopes.truncate(inner.scope_base);
        self.refuse_full(&inner);
        let code = inner.finish(self.engine.tiering());
        let id = self.engine.alloc_code(code);
        let id = self.reused(id);
        let constant = ctx.constant(Constant::Function(id));
        ctx.emit(Instr::Closure(constant), span);
    }
}
