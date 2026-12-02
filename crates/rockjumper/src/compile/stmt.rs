// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Statements.
//!
//! A body's declarations are collected and bound before it is emitted, `var`s holding `undefined`
//! and lexical ones [`Value::EMPTY`], which is the temporal dead zone. Each loop and label
//! records how many scopes were open, so a `break` pops exactly the difference.
//!
//! [`Value::EMPTY`]: crate::Value::EMPTY

use rockjumper_syntax::ast::{
    BinaryOp, DeclKind, ImportPhase, LogicalOp, Node, NodeId, NodeList, UnaryOp,
};
use rockjumper_syntax::{Atom, Span};

use crate::bytecode::{CaseBinding, Handler, Instr, Pc, SwitchTable};

use super::{CompScope, Compiler, Disposal, Finalizer, Finally, FunctionCtx, Held, Target};

impl Compiler<'_> {
    /// The top level of a script.
    pub(super) fn compile_script_body(&mut self, ctx: &mut FunctionCtx) {
        let root = self.ast.root();
        let Some(Node::Program(body)) = self.ast.get(root) else {
            return;
        };
        let span = self.ast.span(root);
        // A module's declarations are the linker's prologue, so the completion slot follows.
        let module = ctx.code.flags.contains(crate::bytecode::CodeFlags::MODULE);
        let reset = |ctx: &mut FunctionCtx| {
            if let Some(slot) = ctx.completion {
                ctx.emit(Instr::PushUndefined, span);
                ctx.emit(Instr::SetLocal(slot), span);
            }
        };
        if !module {
            reset(ctx);
        }
        self.with_captures(None, |compiler| {
            compiler.hoist(ctx, body, true);
            if module {
                ctx.emit(Instr::ReturnUndefined, span);
                ctx.code.hoist_end = ctx.here();
                ctx.depth = 0;
                reset(ctx);
            }
            match compiler.declares_resources(body) {
                Some(waiting) => compiler.statements_disposing(ctx, body, waiting, span),
                None => compiler.statements(ctx, body),
            }
            compiler.mark_empty_body(ctx, body, root);
        });
        match ctx.completion {
            // A module's body has no completion value. One that waits settles with `undefined`, as
            // `AsyncBlockStart` does, so a last expression that is a promise is not waited for.
            Some(slot) if !module => {
                ctx.emit(Instr::GetLocal(slot), span);
                ctx.emit(Instr::Return, span);
            }
            _ => {
                ctx.emit(Instr::ReturnUndefined, span);
            }
        }
    }

    /// Where a statement's marker says it is, a declaration's at its first initializer.
    ///
    /// V8's break position for `const x = f()` is the call, and for `let x;` the name it sets to
    /// `undefined`, so a breakpoint on the line and a step onto it report that column.
    fn break_span(&self, id: NodeId) -> Span {
        if let Node::VarDecl { kind, declarations } = self.ast.node(id)
            && let Some(&first) = self.ast.list(declarations).first()
            && let Node::VarDeclarator { id: target, init } = self.ast.node(first)
        {
            if !init.is_none() {
                return self.ast.span(init);
            }
            if kind.is_lexical() {
                return self.ast.span(target);
            }
        }
        self.ast.span(id)
    }

    /// A marker for a body with no statement, where V8 has its return position.
    ///
    /// So a debugger that steps into it, `--inspect-brk` on an empty file among them, stops there.
    pub(super) fn mark_empty_body(&self, ctx: &mut FunctionCtx, list: NodeList, body: NodeId) {
        if self.mark_statements && self.ast.list(list).is_empty() {
            let span = self.ast.span(body);
            ctx.emit(Instr::Debugger(false), span);
        }
    }

    /// Emits a list of statements.
    pub(super) fn statements(&mut self, ctx: &mut FunctionCtx, list: NodeList) {
        let items = self.ast.list(list);
        for (at, &statement) in items.iter().enumerate() {
            if at + 1 == items.len() && !self.lexical_loop(statement) {
                self.closing = statement;
            }
            if ctx.completion.is_some()
                && matches!(self.ast.node(statement), Node::ExprStatement(_))
                && self.value_replaced(&items[at + 1..])
            {
                self.replaced = statement;
            }
            self.statement(ctx, statement);
        }
        self.closing = NodeId::NONE;
    }

    /// Whether the statements after an expression statement replace its value before anything
    /// reads it.
    ///
    /// The first that makes a value always does, and the declarations before it make none and
    /// leave only by throwing, which drops the value too.
    fn value_replaced(&self, after: &[NodeId]) -> bool {
        for &next in after {
            match self.ast.node(self.unlabel(next)) {
                Node::ExprStatement(_) => return true,
                node if Self::resets_completion(node) => return true,
                Node::Empty | Node::Function(_) | Node::Class(_) => {}
                Node::VarDecl { kind, .. }
                    if !matches!(kind, DeclKind::Using | DeclKind::AwaitUsing) => {}
                _ => return false,
            }
        }
        false
    }

    /// Whether a statement is a loop declaring `let` or `const`, which V8 reads as a block holding
    /// the declaration and the loop, so the loop is never the last of its list.
    fn lexical_loop(&self, mut statement: NodeId) -> bool {
        while let Some(Node::Labeled { body, .. }) = self.ast.get(statement) {
            statement = body;
        }
        let declared = match self.ast.get(statement) {
            Some(Node::For { init, .. }) => init,
            Some(Node::ForInOf { left, .. }) => left,
            _ => return false,
        };
        matches!(self.ast.get(declared), Some(Node::VarDecl { kind, .. }) if kind.is_lexical())
    }

    /// Creates the bindings a body declares before any of it runs.
    ///
    /// `top_level` is true for a script or a function body, where `var` and function declarations
    /// belong. Inside a block only the lexical ones are created here.
    pub(super) fn hoist(&mut self, ctx: &mut FunctionCtx, list: NodeList, top_level: bool) {
        let items: Vec<NodeId> = self.ast.list(list).to_vec();

        // Whether the realm takes all the names is settled before any is declared.
        if top_level && self.at_global_top(ctx) {
            let previous = std::mem::replace(&mut self.checking_globals, true);
            for &item in &items {
                self.hoist_lexical(ctx, item, top_level);
            }
            for &item in &items {
                self.hoist_var(ctx, item);
            }
            for &item in &items {
                self.emit_hoisted_function(ctx, item);
            }
            self.checking_globals = previous;
        }
        // Lexical declarations first, so that a `var` of the same name in the same body finds the
        // collision rather than shadowing it.
        for &item in &items {
            self.hoist_lexical(ctx, item, top_level);
        }
        if top_level {
            for &item in &items {
                self.hoist_var(ctx, item);
            }
            // Annex B.3.3, after the ordinary `var`s and before the function declarations.
            let mut block_functions = Vec::new();
            if !ctx.code.flags.contains(crate::bytecode::CodeFlags::STRICT) {
                for (node, name) in self.annex_b_functions(list) {
                    block_functions.push(name);
                    // A parameter of that name keeps the caller's value (B.3.2.1). A function's own
                    // `arguments` gets no binding of its own, it is the one the declaration writes
                    // when it is evaluated, which `declare_var` leaves holding the object until then.
                    if ctx.has_param(name) {
                        continue;
                    }
                    // In a direct `eval`, a lexical name around it suppresses the `var` (Annex
                    // B.3.2.3).
                    if self.eval_body && self.at_global_top(ctx) {
                        ctx.code
                            .flags
                            .insert(crate::bytecode::CodeFlags::BLOCK_FUNCTIONS);
                        if self.outer_lexical.contains(&name) {
                            continue;
                        }
                    }
                    self.declare_var(ctx, name);
                    ctx.annex_b.insert(node);
                }
            }
            // Which of them only ever hold their own closure, before the first closure is made, a
            // body compiled later reads its scopes as they stand when its closure is made.
            self.fix_function_bindings(ctx, &items, &block_functions);
            // Function declarations are initialized where they are hoisted, not where they are
            // written, which is why `f(); function f() {}` works.
            for &item in &items {
                self.emit_hoisted_function(ctx, item);
            }
        }
    }

    /// Declares once the body's function declarations that only hold their own closure.
    ///
    /// [`BindingInfo::fixed`].
    ///
    /// [`BindingInfo::fixed`]: super::BindingInfo::fixed
    fn fix_function_bindings(
        &mut self,
        ctx: &FunctionCtx,
        items: &[NodeId],
        block_functions: &[Atom],
    ) {
        if !ctx.fixable {
            return;
        }
        let assigned = &self.program.assigned;
        let mut declared = Vec::new();
        for &item in items {
            self.hoisted_function_name(item, &mut declared);
        }
        // Sorted, so that a name declared twice is two neighbors, a bundle's one function body
        // declares thousands, and counting each against all of them was quadratic in them.
        declared.sort_unstable();
        let block_functions: rustc_hash::FxHashSet<Atom> =
            block_functions.iter().copied().collect();
        for (at, &name) in declared.iter().enumerate() {
            let twice = at > 0 && declared[at - 1] == name || declared.get(at + 1) == Some(&name);
            if twice
                || assigned.binary_search(&name).is_ok()
                || ctx.has_param(name)
                || block_functions.contains(&name)
                || name == Atom::ARGUMENTS
            {
                continue;
            }
            if let Some(binding) = self.scopes[ctx.var_scope].bindings.get_mut(&name)
                && binding.captured
                && !binding.constant
                && !binding.dead_zone
                && !binding.import
            {
                binding.fixed = true;
            }
        }
    }

    fn hoist_lexical(&mut self, ctx: &mut FunctionCtx, id: NodeId, top_level: bool) {
        match self.ast.node(id) {
            Node::VarDecl { kind, declarations } if kind.is_lexical() => {
                let constant = matches!(
                    kind,
                    DeclKind::Const | DeclKind::Using | DeclKind::AwaitUsing
                );
                let ids: Vec<NodeId> = self.ast.list(declarations).to_vec();
                for declarator in ids {
                    let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) else {
                        continue;
                    };
                    let mut names = Vec::new();
                    self.pattern_names(target, &mut names);
                    for name in names {
                        // A script's top-level lexical outlives the script, so it goes in the
                        // scope object whether or not anything in this script closes over it.
                        let global = self.script_top && self.at_global_top(ctx);
                        // A console's declared again, no binding here, the earlier one written.
                        if global && self.repl_declares_again(name, constant) {
                            self.repl_redeclared.insert(name);
                            continue;
                        }
                        let captured = global || self.is_captured_here(name);
                        if global && self.checking_globals {
                            let index = self.name_constant(ctx, name);
                            ctx.emit(Instr::CheckGlobalLexical(index), Span::default());
                            continue;
                        }
                        if self.checking_globals {
                            continue;
                        }
                        self.declare(ctx, name, constant, true, captured);
                        self.emit_declare_empty(ctx, name);
                        if global {
                            let index = self.name_constant(ctx, name);
                            ctx.emit(Instr::DeclareGlobalLexical(index), Span::default());
                        }
                    }
                }
            }
            Node::Class(class) => {
                let shape = self.ast.class(class);
                if shape.declaration && shape.name != Atom::EMPTY {
                    let name = shape.name;
                    let global = self.script_top && self.at_global_top(ctx);
                    if global && self.repl_declares_again(name, false) {
                        self.repl_redeclared.insert(name);
                        return;
                    }
                    let captured = global || self.is_captured_here(name);
                    if self.checking_globals {
                        if global {
                            let index = self.name_constant(ctx, name);
                            ctx.emit(Instr::CheckGlobalLexical(index), Span::default());
                        }
                        return;
                    }
                    self.declare(ctx, name, false, true, captured);
                    self.emit_declare_empty(ctx, name);
                    if global {
                        let index = self.name_constant(ctx, name);
                        ctx.emit(Instr::DeclareGlobalLexical(index), Span::default());
                    }
                }
            }
            // A run of labels is passed in a loop, a recursion of one level.
            Node::Labeled { body, .. } => self.hoist_lexical(ctx, self.unlabel(body), top_level),
            // In a block, a function declaration is lexical. At the top level it is a `var`.
            Node::Function(func) if !top_level => {
                let shape = self.ast.func(func);
                if shape
                    .flags
                    .contains(rockjumper_syntax::ast::FuncFlags::DECLARATION)
                    && shape.name != Atom::EMPTY
                {
                    let captured = self.is_captured_here(shape.name);
                    self.declare(ctx, shape.name, false, false, captured);
                }
            }
            // `export let x = 1` declares `x` as `let x = 1` does, the export recorded here.
            Node::ExportNamed(decl) => self.hoist_export(ctx, decl, top_level),
            Node::ExportDefault(value) => self.hoist_export_default(ctx, value),
            Node::ExportAll(decl) => self.record_export_all(decl),
            Node::Import(decl) => self.declare_imports(ctx, decl),
            _ => {}
        }
    }

    /// `export …` where the `…` is a declaration or a list of names.
    fn hoist_export(
        &mut self,
        ctx: &mut FunctionCtx,
        decl: rockjumper_syntax::ast::ModuleId,
        top_level: bool,
    ) {
        let shape = self.ast.module_decl(decl).clone();
        if shape.declaration.is_some() {
            // The declaration is hoisted exactly as it would be without the `export`, and then
            // every name it binds becomes an export of that name.
            self.hoist_lexical(ctx, shape.declaration, top_level);
            let mut names = Vec::new();
            self.declared_names(shape.declaration, &mut names);
            for name in names {
                self.record_local_export(ctx, name, name);
            }
            return;
        }
        let source = self.specifier(shape.source);
        // `export {} from "m"` still requests `m`.
        if let Some(text) = &source {
            self.request(text, shape.attributes);
        }
        let specifiers: Vec<NodeId> = self.ast.list(shape.specifiers).to_vec();
        for specifier in specifiers {
            let Node::ExportSpecifier { local, exported } = self.ast.node(specifier) else {
                continue;
            };
            match &source {
                // `export { a as b } from "m"`, nothing is bound here at all, and `a` is a name
                // asked of `m` rather than a name of this module's.
                Some(text) => {
                    let request = self.request(text, shape.attributes);
                    let name = self.text_of(exported);
                    let import = self.text_of(local);
                    let span = self.ast.span(specifier);
                    self.meta.indirect_exports.push(super::IndirectExport {
                        name,
                        request,
                        import: Some(import),
                        phase: ImportPhase::Evaluation,
                        at: (span.start, span.end),
                    });
                }
                None => self.record_local_export(ctx, exported, local),
            }
        }
    }

    /// `export default …`, bound under `*default*`, a name no program can write.
    ///
    /// A function there is hoistable, a parenthesised one an expression.
    fn is_hoistable_default(&self, value: NodeId) -> bool {
        matches!(self.ast.get(value), Some(Node::Function(func))
            if self.ast.func(func).flags.contains(rockjumper_syntax::ast::FuncFlags::DECLARATION))
    }

    fn hoist_export_default(&mut self, ctx: &mut FunctionCtx, value: NodeId) {
        // A `function` here is a hoisted declaration, a class or expression initialized in place.
        let hoisted = self.is_hoistable_default(value);
        // A named declaration here binds its own name, which is what is exported.
        let own = match self.ast.get(value) {
            Some(Node::Function(func)) if hoisted => self.ast.func(func).name,
            Some(Node::Class(class)) if self.ast.class(class).declaration => {
                self.ast.class(class).name
            }
            // An *expression* binds `*default*` whatever it calls itself, the name of
            // `export default (function fn() {})` is `fn`'s own, visible only inside it.
            _ => Atom::EMPTY,
        };
        let exported = if own == Atom::EMPTY {
            self.default_atom()
        } else {
            own
        };
        let captured = self.is_captured_here(exported);
        self.declare(ctx, exported, false, !hoisted, captured);
        let Some((info, _)) = self.resolve(ctx, exported) else {
            return;
        };
        let local = self.text_of(exported);
        self.meta.local_exports.push(super::LocalExport {
            name: "default".to_string(),
            slot: info.slot,
            local,
        });
    }

    /// `export * from "m"` and `export * as ns from "m"`.
    fn record_export_all(&mut self, decl: rockjumper_syntax::ast::ModuleId) {
        let shape = self.ast.module_decl(decl).clone();
        let Some(text) = self.specifier(shape.source) else {
            return;
        };
        let request = self.request(&text, shape.attributes);
        if shape.exported == Atom::EMPTY {
            self.meta.star_exports.push(super::StarExport {
                request,
                at: (shape.star.start, shape.star.end),
            });
            return;
        }
        let name = self.text_of(shape.exported);
        let span = self.ast.span(shape.source);
        self.meta.indirect_exports.push(super::IndirectExport {
            name,
            request,
            import: None,
            phase: ImportPhase::Evaluation,
            at: (span.start, span.end),
        });
    }

    /// `import a, { b as c }, * as d from "m"`, three bindings, one request.
    fn declare_imports(&mut self, ctx: &mut FunctionCtx, decl: rockjumper_syntax::ast::ModuleId) {
        let shape = self.ast.module_decl(decl).clone();
        let Some(text) = self.specifier(shape.source) else {
            return;
        };
        let request = self.request_of_phase(&text, shape.attributes, shape.phase);
        let specifiers: Vec<NodeId> = self.ast.list(shape.specifiers).to_vec();
        for specifier in specifiers {
            let Node::ImportSpecifier {
                imported,
                local,
                default,
                namespace,
            } = self.ast.node(specifier)
            else {
                continue;
            };
            // An import is declared like a `const`, with a dead zone.
            self.declare(ctx, local, true, true, true);
            if let Some(info) = self
                .scopes
                .last_mut()
                .and_then(|scope| scope.bindings.get_mut(&local))
            {
                info.import = true;
            }
            let Some((info, _)) = self.resolve(ctx, local) else {
                continue;
            };
            let name = if namespace {
                None
            } else if default {
                Some("default".to_string())
            } else {
                Some(self.text_of(imported))
            };
            // The import name's token, which is where the specifier begins, `a` of `a as b`.
            let span = self.ast.span(specifier);
            let at = match &name {
                Some(written) if !default => (
                    span.start,
                    (span.start + written.len() as u32).min(span.end),
                ),
                _ => (span.start, span.end),
            };
            self.meta.imports.push(super::ImportEntry {
                request,
                name,
                slot: info.slot,
                local: self.text_of(local),
                at,
            });
        }
    }

    /// Records `export { local as exported }` where `local` is a name of this module.
    fn record_local_export(&mut self, ctx: &FunctionCtx, exported: Atom, local: Atom) {
        let Some((info, _)) = self.resolve(ctx, local) else {
            // The name is exported before it is declared, which the grammar allows,
            // `export { f }; let f;`. The second pass over the body picks it up.
            self.pending_exports.push((exported, local));
            return;
        };
        self.meta.local_exports.push(super::LocalExport {
            name: self.text_of(exported),
            slot: info.slot,
            local: self.text_of(local),
        });
    }

    /// The names a declaration binds, for the `export` in front of it.
    fn declared_names(&self, id: NodeId, out: &mut Vec<Atom>) {
        match self.ast.get(id) {
            Some(Node::VarDecl { declarations, .. }) => {
                for &declarator in self.ast.list(declarations) {
                    if let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) {
                        self.pattern_names(target, out);
                    }
                }
            }
            Some(Node::Function(func)) => {
                let shape = self.ast.func(func);
                if shape.name != Atom::EMPTY {
                    out.push(shape.name);
                }
            }
            Some(Node::Class(class)) => {
                let shape = self.ast.class(class);
                if shape.name != Atom::EMPTY {
                    out.push(shape.name);
                }
            }
            _ => {}
        }
    }

    /// The text of a module specifier, which the grammar guarantees is a string literal.
    fn specifier(&self, id: NodeId) -> Option<String> {
        match self.ast.get(id) {
            Some(Node::Str(index)) => Some(self.ast.text(index).to_string()),
            _ => None,
        }
    }

    /// The index of a specifier in the request list, adding it if it is new.
    fn request(&mut self, text: &str, attributes: NodeList) -> u32 {
        self.request_of_phase(text, attributes, ImportPhase::Evaluation)
    }

    /// The same, saying how far the ask goes.
    fn request_of_phase(&mut self, text: &str, attributes: NodeList, phase: ImportPhase) -> u32 {
        let kind = self.attribute_kind(attributes);
        let wanted = super::Request {
            specifier: text.to_string(),
            kind,
            attributes: self.attribute_list(attributes),
            phase,
        };
        if let Some(&at) = self.requested.get(&wanted) {
            return at;
        }
        let at = self.meta.requests.len() as u32;
        self.requested.insert(wanted.clone(), at);
        self.meta.requests.push(wanted);
        at
    }

    /// What `with { type: "…" }` asked for, or the empty string when nothing did.
    ///
    /// Only `type` is looked at. Any other key is left alone, the host decides what it means, and
    /// this one has nothing to say about it.
    fn attribute_kind(&self, attributes: NodeList) -> String {
        let items: Vec<NodeId> = self.ast.list(attributes).to_vec();
        for item in items {
            let Node::ImportAttribute { key, value } = self.ast.node(item) else {
                continue;
            };
            if self.engine.interner.resolve(key).to_string() == "type" {
                return self.ast.text(value).to_string();
            }
        }
        String::new()
    }

    /// Every key and value of a `with { … }` by key, for a host that reads them.
    ///
    /// Sorted, as V8 keeps them in a map by key, so two requests written with the same attributes
    /// in another order are one, as `ModuleRequestsEqual` asks, and a host sees V8's order.
    fn attribute_list(&self, attributes: NodeList) -> Vec<(String, String)> {
        let items: Vec<NodeId> = self.ast.list(attributes).to_vec();
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            if let Node::ImportAttribute { key, value } = self.ast.node(item) {
                let key = self.engine.interner.resolve(key).to_string();
                out.push((key, self.ast.text(value).to_string()));
            }
        }
        out.sort_unstable_by(|left, right| left.0.cmp(&right.0));
        out
    }

    /// A name, as the string a module record holds.
    pub(super) fn text_of(&self, name: Atom) -> String {
        self.engine.interner.resolve(name).to_string()
    }

    /// A string constant for a fixed piece of text.
    pub(super) fn name_constant_text(&mut self, ctx: &mut FunctionCtx, text: &str) -> u32 {
        let id = self.engine.string(text);
        ctx.constant(crate::bytecode::Constant::String(id))
    }

    /// The name `export default` binds to, which no program can write.
    fn default_atom(&mut self) -> Atom {
        self.engine.interner.intern("*default*")
    }

    /// `export default …` where the `…` is a class or an expression.
    fn export_default(&mut self, ctx: &mut FunctionCtx, value: NodeId, span: Span) {
        match self.ast.get(value) {
            // A named class declaration's binding is the export, a parenthesised one binds
            // `*default*`.
            Some(Node::Class(class))
                if self.ast.class(class).name != Atom::EMPTY
                    && self.ast.class(class).declaration =>
            {
                let name = self.ast.class(class).name;
                self.emit_class(ctx, class, span);
                self.emit_init(ctx, name, span);
            }
            // An anonymous default class is named "default" unless it has a static `name`.
            Some(Node::Class(class)) => {
                // Only an *anonymous* one takes the name "default". A class expression that names
                // itself keeps that name.
                let inferred = if self.ast.class(class).name == Atom::EMPTY {
                    self.default_name_atom()
                } else {
                    Atom::EMPTY
                };
                self.emit_class_named(ctx, class, inferred, span);
                let slot_name = self.default_atom();
                self.emit_init(ctx, slot_name, span);
            }
            _ => {
                self.expression(ctx, value);
                if let Some(Node::Function(func)) = self.ast.get(value)
                    && self.ast.func(func).name == Atom::EMPTY
                {
                    let index = self.name_constant_text(ctx, "default");
                    ctx.emit(Instr::SetFunctionName(index), span);
                }
                let slot_name = self.default_atom();
                self.emit_init(ctx, slot_name, span);
            }
        }
    }

    /// The name an anonymous default export takes.
    fn default_name_atom(&mut self) -> Atom {
        self.engine.interner.intern("default")
    }

    /// Puts a lexical binding in its dead zone.
    pub(super) fn emit_declare_empty(&self, ctx: &mut FunctionCtx, name: Atom) {
        // A captured binding starts empty because its scope object does. A frame slot has to be
        // written, because the frame is not cleared between calls.
        if let Some((info, _)) = self.resolve(ctx, name)
            && !info.captured
        {
            let span = Span::default();
            ctx.emit(Instr::PushEmpty, span);
            ctx.emit(Instr::SetLocal(info.slot), span);
        }
    }

    fn hoist_var(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        if id.is_none() {
            return;
        }
        // `export var x` and `export default function f(){}` are declarations with a word in front
        // of them, and hoist exactly as they would without it.
        match self.ast.node(id) {
            Node::ExportNamed(decl) => {
                let inner = self.ast.module_decl(decl).declaration;
                return self.hoist_var_deeper(ctx, inner);
            }
            Node::ExportDefault(value) if self.is_hoistable_default(value) => {
                return self.hoist_var_deeper(ctx, value);
            }
            _ => {}
        }
        match self.ast.node(id) {
            Node::VarDecl {
                kind: DeclKind::Var,
                declarations,
            } => {
                let ids: Vec<NodeId> = self.ast.list(declarations).to_vec();
                for declarator in ids {
                    let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) else {
                        continue;
                    };
                    let mut names = Vec::new();
                    self.pattern_names(target, &mut names);
                    for name in names {
                        self.declare_var(ctx, name);
                    }
                }
            }
            Node::Function(func) => {
                let shape = self.ast.func(func);
                if shape
                    .flags
                    .contains(rockjumper_syntax::ast::FuncFlags::DECLARATION)
                    && shape.name != Atom::EMPTY
                {
                    self.declare_var(ctx, shape.name);
                }
            }
            Node::Block(list) => {
                for &child in &self.ast.list(list).to_vec() {
                    self.hoist_var_in_block(ctx, child);
                }
            }
            Node::If {
                consequent,
                alternate,
                ..
            } => {
                self.hoist_var_in_block(ctx, consequent);
                self.hoist_var_in_block(ctx, alternate);
            }
            Node::For { init, body, .. } => {
                self.hoist_var_in_block(ctx, init);
                self.hoist_var_in_block(ctx, body);
            }
            Node::ForInOf { left, body, .. } => {
                self.hoist_var_in_block(ctx, left);
                self.hoist_var_in_block(ctx, body);
            }
            Node::While { body, .. } | Node::DoWhile { body, .. } | Node::With { body, .. } => {
                self.hoist_var_in_block(ctx, body);
            }
            Node::Labeled { body, .. } => self.hoist_var(ctx, self.unlabel(body)),
            Node::Switch { cases, .. } => {
                let ids: Vec<NodeId> = self.ast.list(cases).to_vec();
                for case in ids {
                    if let Node::SwitchCase { consequent, .. } = self.ast.node(case) {
                        for &statement in &self.ast.list(consequent).to_vec() {
                            self.hoist_var_in_block(ctx, statement);
                        }
                    }
                }
            }
            Node::Try {
                block,
                handler,
                finalizer,
            } => {
                self.hoist_var_in_block(ctx, block);
                if let Some(Node::CatchClause { body, .. }) = self.ast.get(handler) {
                    self.hoist_var_in_block(ctx, body);
                }
                self.hoist_var_in_block(ctx, finalizer);
            }
            _ => {}
        }
    }

    /// [`Compiler::hoist_var`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    fn hoist_var_deeper(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        if self.room() {
            self.hoist_var(ctx, id);
        }
    }

    /// The same walk, for a statement inside a block, where a function declaration is lexical.
    fn hoist_var_in_block(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        if id.is_none() || matches!(self.ast.get(id), Some(Node::Function(_))) {
            return;
        }
        self.hoist_var_deeper(ctx, id);
    }

    // Annex B.3.3, a function declared inside a block is also a `var`

    /// The block-level function declarations this body also `var`-declares, Annex B.3.3.
    ///
    /// Only where `var f` would have been legal there, so the answer is by node, not name.
    fn annex_b_functions(&self, list: NodeList) -> Vec<(NodeId, Atom)> {
        let mut shadowed = Shadowed::default();
        let mut found = Vec::new();
        // The body's own `let`, `const` and `class` are in the way everywhere below it. Its `var`s
        // and its top-level functions are not, those are the bindings this writes to.
        shadowed.with(|names| self.lexical_names(list, names));
        for &item in self.ast.list(list) {
            self.annex_b_statement(item, &mut shadowed, &mut found);
        }
        found
    }

    /// The same walk for one statement, which never descends into a nested function.
    fn annex_b_statement(
        &self,
        id: NodeId,
        shadowed: &mut Shadowed,
        found: &mut Vec<(NodeId, Atom)>,
    ) {
        if id.is_none() {
            return;
        }
        match self.ast.node(id) {
            Node::Block(list) => self.annex_b_block(list, shadowed, found),
            Node::Labeled { body, .. } => {
                self.annex_b_statement(self.unlabel(body), shadowed, found);
            }
            Node::If {
                consequent,
                alternate,
                ..
            } => {
                self.annex_b_branch(consequent, shadowed, found);
                self.annex_b_branch(alternate, shadowed, found);
            }
            Node::For { init, body, .. } => {
                let mark = shadowed.len();
                shadowed.with(|names| self.head_names(init, names));
                self.annex_b_branch(body, shadowed, found);
                shadowed.truncate(mark);
            }
            Node::ForInOf { left, body, .. } => {
                let mark = shadowed.len();
                shadowed.with(|names| self.head_names(left, names));
                self.annex_b_branch(body, shadowed, found);
                shadowed.truncate(mark);
            }
            Node::While { body, .. } | Node::DoWhile { body, .. } | Node::With { body, .. } => {
                self.annex_b_branch(body, shadowed, found);
            }
            Node::Switch { cases, .. } => {
                // Every clause shares one block, so a `let` in the last one shadows a function in
                // the first.
                let clauses: Vec<NodeList> = self
                    .ast
                    .list(cases)
                    .iter()
                    .filter_map(|&case| match self.ast.node(case) {
                        Node::SwitchCase { consequent, .. } => Some(consequent),
                        _ => None,
                    })
                    .collect();
                let mark = shadowed.len();
                for &clause in &clauses {
                    shadowed.with(|names| self.lexical_names(clause, names));
                }
                for &clause in &clauses {
                    self.annex_b_here(clause, shadowed, found);
                }
                for &clause in &clauses {
                    shadowed.with(|names| self.function_names(clause, names));
                }
                for &clause in &clauses {
                    for &item in self.ast.list(clause) {
                        self.annex_b_deeper(item, shadowed, found);
                    }
                }
                shadowed.truncate(mark);
            }
            Node::Try {
                block,
                handler,
                finalizer,
            } => {
                self.annex_b_deeper(block, shadowed, found);
                if let Some(Node::CatchClause { param, body }) = self.ast.get(handler) {
                    let mark = shadowed.len();
                    // `catch (e) { var e }` is legal, annex B says so too, and a destructuring
                    // parameter is not, so only that one shadows.
                    if !matches!(self.ast.get(param), None | Some(Node::Ident(_))) {
                        shadowed.with(|names| self.pattern_names(param, names));
                    }
                    self.annex_b_deeper(body, shadowed, found);
                    shadowed.truncate(mark);
                }
                self.annex_b_deeper(finalizer, shadowed, found);
            }
            _ => {}
        }
    }

    /// [`Compiler::annex_b_statement`] for a statement nested in another.
    ///
    /// Each recursion of the walk asks the floor here. The walk starts no deeper than the compile of
    /// these statements does and takes less room a statement, so where it meets the floor the
    /// compile has met it already, which is the error.
    fn annex_b_deeper(&self, id: NodeId, shadowed: &mut Shadowed, found: &mut Vec<(NodeId, Atom)>) {
        if self.floor.left() {
            self.annex_b_statement(id, shadowed, found);
        }
    }

    /// One block, whose own declarations are what a function inside it has to get past.
    fn annex_b_block(
        &self,
        list: NodeList,
        shadowed: &mut Shadowed,
        found: &mut Vec<(NodeId, Atom)>,
    ) {
        let mark = shadowed.len();
        shadowed.with(|names| self.lexical_names(list, names));
        self.annex_b_here(list, shadowed, found);
        // Now that this block's own functions have been answered for, they join the names in the
        // way, a `function f` nested deeper would be a `var f` colliding with this one.
        shadowed.with(|names| self.function_names(list, names));
        for &item in self.ast.list(list) {
            self.annex_b_deeper(item, shadowed, found);
        }
        shadowed.truncate(mark);
    }

    /// A statement annex B treats as a block of its own, an `if`'s body.
    fn annex_b_branch(&self, id: NodeId, shadowed: &mut Shadowed, found: &mut Vec<(NodeId, Atom)>) {
        let id = self.unlabel(id);
        if let Some(Node::Function(func)) = self.ast.get(id) {
            if let Some(name) = self.plain_declaration(func)
                && !shadowed.contains(name)
            {
                found.push((id, name));
            }
            return;
        }
        self.annex_b_deeper(id, shadowed, found);
    }

    /// The function declarations written directly in a list, minus the shadowed ones.
    fn annex_b_here(&self, list: NodeList, shadowed: &Shadowed, found: &mut Vec<(NodeId, Atom)>) {
        for &item in self.ast.list(list) {
            let item = self.unlabel(item);
            let Node::Function(func) = self.ast.node(item) else {
                continue;
            };
            if let Some(name) = self.plain_declaration(func)
                && !shadowed.contains(name)
            {
                found.push((item, name));
            }
        }
    }

    /// What a statement is under its labels, `l: function f() {}` is a function declaration.
    fn unlabel(&self, id: NodeId) -> NodeId {
        let mut at = id;
        while let Some(Node::Labeled { body, .. }) = self.ast.get(at) {
            at = body;
        }
        at
    }

    /// The name of a plain `function f() {}` declaration, the form Annex B is about.
    fn plain_declaration(&self, func: rockjumper_syntax::ast::FuncId) -> Option<Atom> {
        use rockjumper_syntax::ast::FuncFlags;
        let shape = self.ast.func(func);
        let plain = shape.flags.contains(FuncFlags::DECLARATION)
            && !shape
                .flags
                .intersects(FuncFlags::GENERATOR.union(FuncFlags::ASYNC));
        (plain && shape.name != Atom::EMPTY).then_some(shape.name)
    }

    /// The `let`, `const` and `class` names a list declares.
    fn lexical_names(&self, list: NodeList, out: &mut Vec<Atom>) {
        for &item in self.ast.list(list) {
            match self.ast.node(item) {
                Node::VarDecl { kind, declarations } if kind.is_lexical() => {
                    for &declarator in self.ast.list(declarations) {
                        if let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) {
                            self.pattern_names(target, out);
                        }
                    }
                }
                Node::Class(class) => {
                    let shape = self.ast.class(class);
                    if shape.declaration && shape.name != Atom::EMPTY {
                        out.push(shape.name);
                    }
                }
                _ => {}
            }
        }
    }

    /// The function declarations a list declares, which are lexical names inside a block.
    fn function_names(&self, list: NodeList, out: &mut Vec<Atom>) {
        for &item in self.ast.list(list) {
            let item = self.unlabel(item);
            let Node::Function(func) = self.ast.node(item) else {
                continue;
            };
            let shape = self.ast.func(func);
            if shape
                .flags
                .contains(rockjumper_syntax::ast::FuncFlags::DECLARATION)
                && shape.name != Atom::EMPTY
            {
                out.push(shape.name);
            }
        }
    }

    /// The lexical names a `for`, `for…in` or `for…of` head declares.
    fn head_names(&self, id: NodeId, out: &mut Vec<Atom>) {
        if id.is_none() {
            return;
        }
        let Node::VarDecl { kind, declarations } = self.ast.node(id) else {
            return;
        };
        if !kind.is_lexical() {
            return;
        }
        for &declarator in self.ast.list(declarations) {
            if let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) {
                self.pattern_names(target, out);
            }
        }
    }

    /// Annex B.3.3, copies the block's binding into the `var` of the same name.
    ///
    /// Emitted where the declaration is *written*, not where the block created its binding, which
    /// is what makes the `var` `undefined` up to that line and the function afterwards.
    fn annex_b_update(&mut self, ctx: &mut FunctionCtx, id: NodeId, span: Span) {
        if !ctx.annex_b.contains(&id) {
            return;
        }
        let Node::Function(func) = self.ast.node(id) else {
            return;
        };
        let name = self.ast.func(func).name;
        self.emit_load(ctx, name, span);
        self.emit_store_var(ctx, name, span);
    }

    /// Creates a `var`, which is a no-op if the name is already there.
    fn declare_var(&mut self, ctx: &mut FunctionCtx, name: Atom) {
        if self.forbid_arguments && name == Atom::ARGUMENTS {
            self.fail(
                rockjumper_syntax::Message::ArgumentsDisallowedInInitializerAndStaticBlock
                    .template(),
            );
            return;
        }
        if let Some(scope) = self.scopes.last()
            && let Some(&existing) = scope.bindings.get(&name)
        {
            // A function expression's own name lives apart, so a `var` of it is fresh.
            if existing.soft {
                let scope = self.scopes.last_mut().expect("checked above");
                scope.bindings.insert(
                    name,
                    super::BindingInfo {
                        constant: false,
                        soft: false,
                        ..existing
                    },
                );
                ctx.emit(Instr::PushUndefined, Span::default());
                self.emit_store(ctx, name, Span::default());
            }
            return;
        }
        // A strict `eval` declares nothing outside itself.
        if self.at_global_top(ctx) {
            // At a script's top level a `var` is a global property, not a slot.
            let index = self.name_constant(ctx, name);
            let span = Span::default();
            let instr = if self.checking_globals {
                Instr::CheckGlobalVar(index)
            } else if self.eval_body {
                Instr::DeclareEvalVar(index)
            } else {
                Instr::DeclareGlobalVar(index)
            };
            ctx.emit(instr, span);
            return;
        }
        if self.checking_globals {
            return;
        }
        // `var arguments` where an `arguments` object exists binds nothing new.
        let own_arguments = name == Atom::ARGUMENTS
            && !ctx.code.flags.contains(crate::bytecode::CodeFlags::ARROW)
            && !ctx.code.flags.contains(crate::bytecode::CodeFlags::SCRIPT);
        let captured = self.is_captured_here(name);
        self.declare(ctx, name, false, false, captured);
        // A `var` starts as `undefined` rather than empty, it has no dead zone.
        if let Some((info, depth)) = self.resolve(ctx, name) {
            let span = Span::default();
            // A frame slot is `undefined` already, so nothing is written.
            if !info.captured && !own_arguments {
                return;
            }
            if own_arguments {
                ctx.code
                    .flags
                    .insert(crate::bytecode::CodeFlags::USES_ARGUMENTS);
                ctx.emit(Instr::GetArguments, span);
            } else {
                ctx.emit(Instr::PushUndefined, span);
            }
            if info.captured {
                ctx.emit(
                    Instr::InitVar {
                        depth,
                        index: info.slot,
                    },
                    span,
                );
            } else {
                ctx.emit(Instr::SetLocal(info.slot), span);
            }
        }
    }

    /// Emits the closure for a hoisted function declaration.
    fn emit_hoisted_function(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        if id.is_none() {
            return;
        }
        // `export function f() {}` is a function declaration. The `export` decides who else can see
        // it and nothing about when it exists.
        if let Node::ExportNamed(decl) = self.ast.node(id) {
            let inner = self.ast.module_decl(decl).declaration;
            return self.emit_hoisted_function_deeper(ctx, inner);
        }
        // `export default function () {}` is hoistable too, named "default".
        if let Node::ExportDefault(value) = self.ast.node(id)
            && self.is_hoistable_default(value)
            && let Some(Node::Function(func)) = self.ast.get(value)
        {
            let span = self.ast.span(value);
            let own = self.ast.func(func).name;
            self.emit_closure(ctx, func, span);
            if own == Atom::EMPTY {
                let index = self.name_constant_text(ctx, "default");
                ctx.emit(Instr::SetFunctionName(index), span);
                let slot_name = self.default_atom();
                self.emit_init(ctx, slot_name, span);
            } else {
                self.emit_store(ctx, own, span);
            }
            return;
        }
        // `l: function f() {}` at the top of a body is a `var`-scoped declaration all the same.
        let id = self.unlabel(id);
        let Node::Function(func) = self.ast.node(id) else {
            return;
        };
        let shape = self.ast.func(func);
        if !shape
            .flags
            .contains(rockjumper_syntax::ast::FuncFlags::DECLARATION)
            || shape.name == Atom::EMPTY
        {
            return;
        }
        let name = shape.name;
        let span = self.ast.span(id);
        let global = self.at_global_top(ctx);
        if self.checking_globals {
            if global {
                let index = self.name_constant(ctx, name);
                ctx.emit(Instr::CheckGlobalFunction(index), span);
            }
            return;
        }
        self.emit_closure(ctx, func, span);
        if global {
            let index = self.name_constant(ctx, name);
            let instr = if self.eval_body {
                Instr::DeclareEvalFunction(index)
            } else {
                Instr::DeclareGlobalFunction(index)
            };
            ctx.emit(instr, span);
            return;
        }
        self.emit_store(ctx, name, span);
    }

    /// [`Compiler::emit_hoisted_function`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    fn emit_hoisted_function_deeper(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        if self.room() {
            self.emit_hoisted_function(ctx, id);
        }
    }

    /// Whether a `var` or a function declaration here becomes a property of the global object.
    fn at_global_top(&self, ctx: &FunctionCtx) -> bool {
        ctx.code.flags.contains(crate::bytecode::CodeFlags::SCRIPT)
            && !self.module
            && !Self::sealed_eval(ctx)
            && self.scopes.len() == 1
    }

    /// Every name a binding target introduces.
    pub(super) fn pattern_names(&self, id: NodeId, out: &mut Vec<Atom>) {
        // A name alone, as most bindings are, needs no stack.
        match self.ast.get(id) {
            None => return,
            Some(Node::Ident(atom)) => {
                out.push(atom);
                return;
            }
            Some(_) => {}
        }
        // What is still to read on a stack of its own, children pushed last first so the names come
        // out in source order, a pattern nested however deep costing no frames.
        let mut todo = vec![id];
        while let Some(id) = todo.pop() {
            if id.is_none() {
                continue;
            }
            match self.ast.node(id) {
                Node::Ident(atom) => out.push(atom),
                Node::AssignPattern { left, .. } | Node::RestElement(left) => todo.push(left),
                Node::ArrayPattern(list) | Node::Array(list) => {
                    todo.extend(self.ast.list(list).iter().rev());
                }
                Node::ObjectPattern(list) | Node::Object(list) => {
                    for &child in self.ast.list(list).iter().rev() {
                        match self.ast.node(child) {
                            Node::Property { value, .. } => todo.push(value),
                            Node::RestElement(inner) => todo.push(inner),
                            _ => {}
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Emits one statement.
    pub(super) fn statement(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        if id.is_none() {
            return;
        }
        if !self.enter() || self.outgrown(&ctx.code) {
            self.leave();
            return;
        }
        // One marker before each statement, only while a debugger is attached. A function's
        // declaration was hoisted and does nothing where it stands, so V8 never stops there.
        if self.mark_statements
            && !matches!(
                self.ast.node(id),
                Node::Debugger | Node::Block(_) | Node::Empty | Node::Function(_)
            )
        {
            let span = self.break_span(id);
            ctx.emit(Instr::Debugger(false), span);
        }
        self.statement_inner(ctx, id);
        self.leave();
    }

    fn statement_inner(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        let span = self.ast.span(id);
        let closing = std::mem::replace(&mut self.closing, NodeId::NONE) == id;
        let replaced = std::mem::replace(&mut self.replaced, NodeId::NONE) == id;
        self.reset_completion(ctx, id, span);
        match self.ast.node(id) {
            Node::ExprStatement(expr) => {
                ctx.begin_statement(span.start);
                match ctx.completion {
                    // A script's value is its last expression statement's, so one is produced
                    // unless a later statement of its list replaces it
                    // ([`Compiler::value_replaced`]).
                    Some(slot) if !replaced => {
                        self.expression(ctx, expr);
                        ctx.emit(Instr::SetLocal(slot), span);
                    }
                    _ => self.effect(ctx, expr, span),
                }
                ctx.end_statement();
            }
            Node::Empty | Node::Debugger => {
                if matches!(self.ast.node(id), Node::Debugger) {
                    ctx.emit(Instr::Debugger(true), span);
                }
            }
            Node::Block(list) => {
                let names = self.block_names(list);
                let had = self.enter_block(ctx, &names, span);
                self.mark_block_functions(&names);
                self.hoist(ctx, list, false);
                self.emit_block_functions(ctx, list);
                match self.declares_resources(list) {
                    Some(waiting) => self.statements_disposing(ctx, list, waiting, span),
                    None => self.statements(ctx, list),
                }
                self.leave_block(ctx, had, span);
                self.continuation(ctx, span, true, closing);
            }
            Node::VarDecl { kind, declarations } => self.declaration(ctx, kind, declarations),
            Node::If {
                test,
                consequent,
                alternate,
            } => {
                ctx.begin_statement(span.start);
                let to_else = self.condition(ctx, test, false, span);
                ctx.end_statement();
                let then = self.ast.span(consequent);
                self.cover(ctx, then);
                self.branch(ctx, consequent);
                if alternate.is_some() {
                    let to_end = ctx.emit_jump(Instr::Jump, span);
                    for jump in to_else {
                        ctx.patch(jump);
                    }
                    // V8's `else` range runs on from the end of the `then`.
                    let other = Span::new(then.end, self.ast.span(alternate).end);
                    self.cover(ctx, other);
                    self.branch(ctx, alternate);
                    ctx.patch(to_end);
                } else {
                    for jump in to_else {
                        ctx.patch(jump);
                    }
                }
                self.continuation(ctx, span, true, closing);
            }
            Node::While { test, body } => {
                self.while_loop(ctx, test, body, span);
                self.continuation(ctx, span, true, closing);
            }
            Node::DoWhile { body, test } => {
                self.do_while(ctx, body, test, span);
                // V8's continues from the body's end, before the `while`.
                let body_end = self.ast.span(body).end;
                self.continuation(ctx, Span::new(span.start, body_end), true, closing);
            }
            Node::For {
                init,
                test,
                update,
                body,
            } => {
                self.for_loop(ctx, init, test, update, body, span);
                self.continuation(ctx, span, true, closing);
            }
            Node::ForInOf {
                left,
                right,
                body,
                of,
                is_await,
            } => {
                let head = ForHead {
                    left,
                    right,
                    body,
                    of,
                    is_await,
                };
                self.for_in_of(ctx, head, span);
                self.continuation(ctx, span, true, closing);
            }
            Node::Return(value) => {
                if value.is_some() {
                    ctx.begin_statement(span.start);
                    self.expression(ctx, value);
                    ctx.end_statement();
                    // `return x` in an async generator awaits what it is returning, and `return;`
                    // does not, which is a tick apart, and a program counting them can tell.
                    let flags = ctx.code.flags;
                    if flags.contains(crate::bytecode::CodeFlags::ASYNC)
                        && flags.contains(crate::bytecode::CodeFlags::GENERATOR)
                    {
                        ctx.emit(Instr::Await, span);
                        ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
                    }
                } else {
                    ctx.emit(Instr::PushUndefined, span);
                }
                // The value is computed first, then everything it leaves is left, from the inside
                // out, then the frame goes.
                self.return_value(ctx, span);
                self.continuation(ctx, span, false, closing);
            }
            Node::Break(label) => {
                self.break_or_continue(ctx, label, true, span);
                self.continuation(ctx, span, false, closing);
            }
            Node::Continue(label) => {
                self.break_or_continue(ctx, label, false, span);
                self.continuation(ctx, span, false, closing);
            }
            Node::Throw(value) => {
                ctx.begin_statement(span.start);
                self.expression(ctx, value);
                ctx.end_statement();
                ctx.emit(Instr::Throw, span);
                self.continuation(ctx, span, false, closing);
            }
            Node::Labeled { label, body } => self.labeled(ctx, label, body, span, closing),
            Node::Switch {
                discriminant,
                cases,
            } => {
                ctx.begin_statement(span.start);
                self.switch(ctx, discriminant, cases, span);
                self.continuation(ctx, span, true, closing);
            }
            Node::Try {
                block,
                handler,
                finalizer,
            } => {
                self.try_statement(ctx, block, handler, finalizer, span);
                self.continuation(ctx, span, true, closing);
            }
            Node::Function(_) => {
                // The closure itself was emitted by the hoisting pass. What is left is annex B's
                // copy into the `var` of the same name, which belongs here and not there.
                self.annex_b_update(ctx, id, span);
            }
            Node::Class(class) => {
                let shape = self.ast.class(class);
                let name = shape.name;
                self.emit_class(ctx, class, span);
                if shape.declaration && name != Atom::EMPTY {
                    self.emit_init(ctx, name, span);
                } else {
                    ctx.emit(Instr::Pop, span);
                }
            }
            Node::With { object, body } => self.with_statement(ctx, object, body, span),
            // An `import` is entirely a link-time matter, its bindings were created by the hoist
            // and are filled in before any of this runs, so there is nothing to emit.
            Node::Import(_) | Node::ExportAll(_) => {}
            Node::ExportNamed(decl) => {
                let inner = self.ast.module_decl(decl).declaration;
                if inner.is_some() {
                    self.statement(ctx, inner);
                }
            }
            // A `function` was hoisted and is already bound. A class or an expression is
            // initialized here, where it is written.
            Node::ExportDefault(value) => {
                if !self.is_hoistable_default(value) {
                    self.export_default(ctx, value, span);
                }
            }
            other => self.fail(format!("this statement is not supported yet: {other:?}")),
        }
    }

    /// Whether this is the body of a *strict* `eval`, which declares nothing outside itself.
    fn sealed_eval(ctx: &FunctionCtx) -> bool {
        ctx.code.flags.contains(crate::bytecode::CodeFlags::STRICT)
            && ctx.code.flags.contains(crate::bytecode::CodeFlags::EVAL)
    }

    /// Sets the completion value to `undefined` before a statement that always produces one.
    ///
    /// A block does not, since an empty one produces nothing, nor does a label, whose value is its
    /// statement's, so `1; l: {}` is 1.
    fn reset_completion(&self, ctx: &mut FunctionCtx, id: NodeId, span: Span) {
        let Some(slot) = ctx.completion else { return };
        if Self::resets_completion(self.ast.node(id)) {
            ctx.emit(Instr::PushUndefined, span);
            ctx.emit(Instr::SetLocal(slot), span);
        }
    }

    /// Whether a statement starts by setting the completion value ([`Compiler::reset_completion`]).
    fn resets_completion(node: Node) -> bool {
        matches!(
            node,
            Node::While { .. }
                | Node::DoWhile { .. }
                | Node::For { .. }
                | Node::ForInOf { .. }
                | Node::If { .. }
                | Node::Try { .. }
                | Node::Switch { .. }
                | Node::With { .. }
        )
    }

    /// Whether a statement list has top-level `using` declarations, and whether any waits.
    ///
    /// `None` where there are none.
    pub(super) fn declares_resources(&self, list: NodeList) -> Option<bool> {
        let mut found = None;
        for &item in self.ast.list(list) {
            let Node::VarDecl { kind, .. } = self.ast.node(item) else {
                continue;
            };
            match kind {
                DeclKind::Using => found = Some(found.unwrap_or(false)),
                DeclKind::AwaitUsing => found = Some(true),
                _ => {}
            }
        }
        found
    }

    /// Emits a statement list that disposes of what its `using` declarations acquired.
    pub(super) fn statements_disposing(
        &mut self,
        ctx: &mut FunctionCtx,
        list: NodeList,
        waiting: bool,
        span: Span,
    ) {
        let region = self.open_disposal(ctx, waiting, span);
        self.statements(ctx, list);
        Self::close_disposal(ctx, region, waiting, span);
    }

    /// Opens the region whose end disposes of a block's resources, an unwritten `try`.
    pub(super) fn open_disposal(
        &self,
        ctx: &mut FunctionCtx,
        waiting: bool,
        span: Span,
    ) -> Disposal {
        let slot = ctx.locals;
        ctx.locals += 1;
        ctx.emit(Instr::NewDisposal(slot), span);
        ctx.resource_slots.push(slot);
        let stack_depth = ctx.depth;
        let scope_depth = self.runtime_scope_depth(ctx);
        let guard = ctx.code.handlers.len() as u32;
        let record = Handler {
            start: ctx.here(),
            end: ctx.here(),
            catch: Pc::MAX,
            priority: Handler::rank(ctx.code.handlers.len(), true),
            stack_depth,
            scope_depth,
        };
        ctx.code.handlers.push(record);
        let start = ctx.here();
        ctx.finalizers.push(Finalizer {
            kind: Finally::Dispose {
                slot,
                waiting,
                scope_depth,
            },
            scopes: self.scopes.len(),
            depth: stack_depth,
        });
        Disposal {
            slot,
            guard,
            start,
            stack_depth,
        }
    }

    /// Sets what a region's handler and finalizer leave to the stack as it is now.
    ///
    /// Its operands lie below those taken since the region opened.
    pub(super) fn settle_disposal(ctx: &mut FunctionCtx, region: &mut Disposal) {
        let depth = ctx.depth;
        region.stack_depth = depth;
        ctx.code.handlers[region.guard as usize].stack_depth = depth;
        let finalizer = ctx
            .finalizers
            .last_mut()
            .expect("the region's finalizer, the innermost");
        debug_assert!(
            matches!(finalizer.kind, Finally::Dispose { slot, .. } if slot == region.slot),
            "the innermost finalizer is the region's"
        );
        finalizer.depth = depth;
    }

    /// Closes it, disposing on the way out of the bottom and through the handler.
    pub(super) fn close_disposal(
        ctx: &mut FunctionCtx,
        region: Disposal,
        waiting: bool,
        span: Span,
    ) {
        let Disposal {
            slot,
            guard,
            start,
            stack_depth,
        } = region;
        let scope_depth = ctx.code.handlers[guard as usize].scope_depth;
        ctx.finalizers.pop();
        let guarded_end = ctx.here();

        let from = ctx.here();
        Self::emit_disposal(ctx, slot, waiting, scope_depth, false, span);
        let to = ctx.here();
        let past = ctx.emit_jump(Instr::Jump, span);

        let landing = ctx.here();
        ctx.code.handlers[guard as usize].start = start;
        ctx.code.handlers[guard as usize].end = guarded_end;
        ctx.code.handlers[guard as usize].catch = landing;
        ctx.depth = stack_depth + 1;
        Self::emit_disposal(ctx, slot, waiting, scope_depth, true, span);
        ctx.patch(past);
        ctx.depth = stack_depth;
        ctx.resource_slots.pop();
        // The normal-exit disposal is not guarded by the region it closes, exactly as a copy of a
        // `finally` is not guarded by its own `try`.
        if to > from {
            ctx.finally_copies.push((ctx.finalizers.len(), from, to));
        }
    }

    /// One disposal, waiting or not, with an error already on its way or not.
    fn emit_disposal(
        ctx: &mut FunctionCtx,
        slot: u32,
        waiting: bool,
        scope_depth: u32,
        throwing: bool,
        span: Span,
    ) {
        match (waiting, throwing) {
            (false, false) => {
                ctx.emit(Instr::DisposeNormal(slot), span);
            }
            (false, true) => {
                ctx.emit(Instr::DisposeThrow(slot), span);
            }
            (true, _) => Self::emit_waiting_disposal(ctx, slot, scope_depth, throwing, span),
        }
    }

    /// The waiting walk over a block's resources, written out where needed.
    fn emit_waiting_disposal(
        ctx: &mut FunctionCtx,
        slot: u32,
        scope_depth: u32,
        throwing: bool,
        span: Span,
    ) {
        if throwing {
            ctx.emit(Instr::DisposeSeed(slot), span);
        }
        let base = ctx.depth;
        let top = ctx.here();
        ctx.emit(Instr::DisposeStep(slot), span);
        let done = ctx.emit_jump(Instr::JumpIfFalse, span);
        let from = ctx.here();
        ctx.emit(Instr::Await, span);
        ctx.emit(Instr::ResumeCheck(Pc::MAX), span);
        let to = ctx.here();
        ctx.emit(Instr::Pop, span);
        let again = ctx.emit_jump(Instr::Jump, span);
        ctx.patch_to(again, top);

        let landing = ctx.here();
        let record = Handler {
            start: from,
            end: to,
            catch: landing,
            priority: Handler::rank(ctx.code.handlers.len(), true),
            stack_depth: base,
            scope_depth,
        };
        ctx.code.handlers.push(record);
        ctx.depth = base + 1;
        ctx.emit(Instr::DisposeFail(slot), span);
        let back = ctx.emit_jump(Instr::Jump, span);
        ctx.patch_to(back, top);

        // The step that found nothing left an `undefined` where the thing to wait for would be.
        ctx.patch(done);
        ctx.depth = base + 1;
        ctx.emit(Instr::Pop, span);
        ctx.emit(
            if throwing {
                Instr::DisposeRethrow(slot)
            } else {
                Instr::DisposeFinish(slot)
            },
            span,
        );
    }

    /// Marks the functions among a block's names, the ones without a dead zone, as lexical.
    fn mark_block_functions(&mut self, names: &[(Atom, bool, bool)]) {
        for &(name, _, dead_zone) in names {
            if !dead_zone {
                self.mark_block_function(name);
            }
        }
    }

    /// The lexical names a block declares, with constness and dead zone.
    fn block_names(&self, list: NodeList) -> Vec<(Atom, bool, bool)> {
        let mut names = Vec::new();
        for &item in self.ast.list(list) {
            // `{ l: function f() {} }` declares `f` in the block, the label is not a scope.
            match self.ast.node(self.unlabel(item)) {
                Node::VarDecl { kind, declarations } if kind.is_lexical() => {
                    let constant = matches!(
                        kind,
                        DeclKind::Const | DeclKind::Using | DeclKind::AwaitUsing
                    );
                    for &declarator in self.ast.list(declarations) {
                        if let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) {
                            let mut found = Vec::new();
                            self.pattern_names(target, &mut found);
                            names.extend(found.into_iter().map(|name| (name, constant, true)));
                        }
                    }
                }
                Node::Class(class) => {
                    let shape = self.ast.class(class);
                    if shape.declaration && shape.name != Atom::EMPTY {
                        names.push((shape.name, false, true));
                    }
                }
                Node::Function(func) => {
                    let shape = self.ast.func(func);
                    if shape
                        .flags
                        .contains(rockjumper_syntax::ast::FuncFlags::DECLARATION)
                        && shape.name != Atom::EMPTY
                    {
                        names.push((shape.name, false, false));
                    }
                }
                _ => {}
            }
        }
        names
    }

    /// `with (object) statement`, an object put in the scope chain.
    fn with_statement(&mut self, ctx: &mut FunctionCtx, object: NodeId, body: NodeId, span: Span) {
        if ctx.code.flags.contains(crate::bytecode::CodeFlags::STRICT) {
            self.fail(rockjumper_syntax::Message::StrictWith.template());
            return;
        }
        self.expression(ctx, object);
        ctx.emit(Instr::PushWith, span);
        // A scope with no bindings of its own, so that a name declared deeper still counts the
        // right number of links out to whatever holds it.
        self.scopes.push(CompScope::new(true));
        self.with_scopes.push(self.scopes.len());
        self.statement(ctx, body);
        self.with_scopes.pop();
        self.scopes.pop();
        ctx.emit(Instr::PopScope, span);
    }

    /// The body of an `if`, which annex B.3.4 lets be a bare function declaration.
    ///
    /// `if (x) function f() {}` means `if (x) { function f() {} }`, a block of its own, holding the
    /// binding that the declaration then copies into the enclosing `var`.
    fn branch(&mut self, ctx: &mut FunctionCtx, id: NodeId) {
        let declaration = match self.ast.get(id) {
            Some(Node::Function(func)) => self.plain_declaration(func).map(|name| (func, name)),
            _ => None,
        };
        let Some((func, name)) = declaration else {
            self.statement(ctx, id);
            return;
        };
        let span = self.ast.span(id);
        let had = self.enter_block(ctx, &[(name, false, false)], span);
        self.mark_block_function(name);
        self.emit_closure(ctx, func, span);
        self.emit_store(ctx, name, span);
        self.annex_b_update(ctx, id, span);
        self.leave_block(ctx, had, span);
    }

    /// Whether a lexical `for` head names its own bindings outside their binding place.
    fn head_mentions_itself(&self, head: NodeId, names: &[(Atom, bool, bool)]) -> bool {
        let span = self.ast.span(head);
        let mut seen = vec![0u32; names.len()];
        let mut at = head;
        while let Some(below) = at.index().checked_sub(1) {
            at = NodeId::from_index(below);
            let inside = self.ast.span(at);
            // A node made by the parser rather than written has no text, and says nothing about
            // where the head begins.
            if inside != Span::default() && inside.end <= span.start {
                break;
            }
            if let Some(Node::Ident(name)) = self.ast.get(at)
                && let Some(index) = names.iter().position(|&(held, _, _)| held == name)
            {
                seen[index] += 1;
                if seen[index] > 1 {
                    return true;
                }
            }
        }
        false
    }

    /// A block's function declarations are initialized on entry, like a body's.
    fn emit_block_functions(&mut self, ctx: &mut FunctionCtx, list: NodeList) {
        let items: Vec<NodeId> = self.ast.list(list).to_vec();
        for item in items {
            // `l: function f() {}` is a function declaration wearing a label, and is initialized
            // on entry to the block like any other.
            let item = self.unlabel(item);
            let Node::Function(func) = self.ast.node(item) else {
                continue;
            };
            let shape = self.ast.func(func);
            if !shape
                .flags
                .contains(rockjumper_syntax::ast::FuncFlags::DECLARATION)
                || shape.name == Atom::EMPTY
            {
                continue;
            }
            let name = shape.name;
            let span = self.ast.span(item);
            self.emit_closure(ctx, func, span);
            self.emit_store(ctx, name, span);
        }
    }

    /// `var`, `let` and `const`, once their bindings exist.
    fn declaration(&mut self, ctx: &mut FunctionCtx, kind: DeclKind, declarations: NodeList) {
        let ids: Vec<NodeId> = self.ast.list(declarations).to_vec();
        for declarator in ids {
            let Node::VarDeclarator { id: target, init } = self.ast.node(declarator) else {
                continue;
            };
            let span = self.ast.span(declarator);
            if init.is_none() {
                if kind.is_lexical() {
                    // `let x;` leaves the dead zone holding `undefined`.
                    ctx.emit(Instr::PushUndefined, span);
                    if let Node::Ident(name) = self.ast.node(target) {
                        self.emit_init(ctx, name, span);
                    } else {
                        ctx.emit(Instr::Pop, span);
                    }
                }
                continue;
            }
            // `with` resolves a target before its initializer runs.
            if let Node::Ident(name) = self.ast.node(target)
                && !kind.is_lexical()
                && self.is_by_name(ctx, name)
            {
                let index = self.name_constant(ctx, name);
                ctx.emit(Instr::ResolveName(index), span);
                self.expression_inferred(ctx, init, target);
                ctx.emit(Instr::SetNameRef(index), span);
                ctx.emit(Instr::Pop, span);
                continue;
            }
            self.expression_inferred(ctx, init, target);
            // `using x = v` records `v` as a resource of the enclosing block *before* it binds it,
            // so a value with no dispose method throws before `x` exists.
            if matches!(kind, DeclKind::Using | DeclKind::AwaitUsing)
                && let Some(&slot) = ctx.resource_slots.last()
                && let Ok(slot) = u16::try_from(slot)
            {
                let waiting = u16::from(kind == DeclKind::AwaitUsing);
                ctx.emit(
                    Instr::AddDisposable { slot, waiting },
                    Span::new(self.ast.span(init).start, span.end),
                );
            }
            ctx.initializer_at = Some(self.ast.span(init).start);
            self.bind_pattern(ctx, target, kind.is_lexical(), span);
            ctx.initializer_at = None;
        }
    }

    /// Writes the value on the stack into a binding target, popping it.
    pub(super) fn bind_pattern(
        &mut self,
        ctx: &mut FunctionCtx,
        target: NodeId,
        lexical: bool,
        span: Span,
    ) {
        match self.ast.node(target) {
            Node::Ident(name) => {
                if lexical {
                    self.emit_init(ctx, name, span);
                } else {
                    self.emit_store(ctx, name, span);
                }
            }
            Node::ArrayPattern(_) | Node::ObjectPattern(_) | Node::Array(_) | Node::Object(_) => {
                self.destructure(ctx, target, Some(lexical), span);
            }
            Node::AssignPattern { left, right } => {
                // A default at the top level of a declaration, `let [a = 1] = …` reaches this
                // through the array path, but `function f(a = 1)` reaches it directly.
                let skip = self.emit_default(ctx, right, span);
                ctx.patch(skip);
                self.bind_pattern_deeper(ctx, left, lexical, span);
            }
            _ => self.fail("this cannot be a binding target"),
        }
    }

    /// [`Compiler::bind_pattern`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    pub(super) fn bind_pattern_deeper(
        &mut self,
        ctx: &mut FunctionCtx,
        target: NodeId,
        lexical: bool,
        span: Span,
    ) {
        if self.room() {
            self.bind_pattern(ctx, target, lexical, span);
        }
    }

    /// Replaces `undefined` on the stack with a default value.
    ///
    /// Returns the jump that skips the default, already emitted, for the caller to patch after the
    /// value is in place.
    pub(super) fn emit_default(
        &mut self,
        ctx: &mut FunctionCtx,
        default: NodeId,
        span: Span,
    ) -> Pc {
        self.emit_default_named(ctx, default, NodeId::NONE, span)
    }

    /// The same, naming an anonymous default after its binding.
    pub(super) fn emit_default_named(
        &mut self,
        ctx: &mut FunctionCtx,
        default: NodeId,
        target: NodeId,
        span: Span,
    ) -> Pc {
        ctx.emit(Instr::Dup, span);
        ctx.emit(Instr::PushUndefined, span);
        ctx.emit(Instr::StrictEq, span);
        let skip = ctx.emit_jump(Instr::JumpIfFalse, span);
        ctx.emit(Instr::Pop, span);
        if target.is_none() {
            self.expression(ctx, default);
        } else {
            self.expression_inferred(ctx, default, target);
        }
        skip
    }

    /// A loop condition, the test at the bottom so a turn costs one jump.
    ///
    /// Comparisons, `!`, `&&` and `||` become their own jumps, pushing no boolean.
    pub(super) fn condition(
        &mut self,
        ctx: &mut FunctionCtx,
        test: NodeId,
        when: bool,
        span: Span,
    ) -> Vec<Pc> {
        let (mut test, mut when) = (test, when);
        while let Some(Node::Unary {
            op: UnaryOp::Not,
            argument,
        }) = self.ast.get(test)
        {
            test = argument;
            when = !when;
        }
        match self.ast.get(test) {
            Some(Node::Logical {
                op: op @ (LogicalOp::And | LogicalOp::Or),
                ..
            }) => {
                // The operands of the chain of one operator, leftmost first, gathered without
                // recursion, a chain of a thousand is as deep as a chain of two.
                let mut operands = Vec::new();
                let mut at = test;
                while let Some(Node::Logical {
                    op: link,
                    left,
                    right,
                }) = self.ast.get(at)
                    && link == op
                {
                    operands.push(right);
                    at = left;
                }
                operands.push(at);
                operands.reverse();
                // A chain of `||` or `&&` is its operands' own jumps.
                if when == (op == LogicalOp::Or) {
                    let mut jumps = Vec::new();
                    for (at, &operand) in operands.iter().enumerate() {
                        if at > 0 {
                            let range = self.operator_range(
                                self.ast.span(operands[at - 1]),
                                self.ast.span(operand),
                            );
                            self.cover(ctx, range);
                        }
                        jumps.extend(self.condition_deeper(ctx, operand, when, span));
                    }
                    return jumps;
                }
                // Otherwise an operand that settles the chain the other way leaves it past the
                // last operand's jump, which is the chain's.
                let (&last, rest) = operands.split_last().expect("a chain has operands");
                let mut past = Vec::new();
                for (at, &operand) in rest.iter().enumerate() {
                    if at > 0 {
                        let range = self
                            .operator_range(self.ast.span(rest[at - 1]), self.ast.span(operand));
                        self.cover(ctx, range);
                    }
                    past.extend(self.condition_deeper(ctx, operand, !when, span));
                }
                let before = rest
                    .last()
                    .map_or_else(Span::default, |&before| self.ast.span(before));
                let range = self.operator_range(before, self.ast.span(last));
                self.cover(ctx, range);
                let taken = self.condition_deeper(ctx, last, when, span);
                for jump in past {
                    ctx.patch(jump);
                }
                taken
            }
            Some(Node::Binary {
                op,
                left,
                right,
                position,
            }) if !matches!(self.ast.get(left), Some(Node::PrivateName(_)))
                && let Some(make) = if when {
                    repeat_instr(op)
                } else {
                    unless_instr(op)
                } =>
            {
                self.expression(ctx, left);
                self.expression(ctx, right);
                vec![ctx.emit_jump(make, Span::new(position, span.end))]
            }
            _ => {
                self.expression(ctx, test);
                vec![ctx.emit_jump(
                    if when {
                        Instr::JumpIfTrue
                    } else {
                        Instr::JumpIfFalse
                    },
                    span,
                )]
            }
        }
    }

    /// [`Compiler::condition`] a level deeper, where the floor leaves room for it.
    #[inline(always)]
    fn condition_deeper(
        &mut self,
        ctx: &mut FunctionCtx,
        test: NodeId,
        when: bool,
        span: Span,
    ) -> Vec<Pc> {
        if !self.room() {
            return Vec::new();
        }
        self.condition(ctx, test, when, span)
    }

    /// A loop's test and the jumps back to the top, see [`Compiler::condition`].
    fn test_and_repeat(&mut self, ctx: &mut FunctionCtx, test: NodeId, top: Pc, span: Span) {
        for jump in self.condition(ctx, test, true, span) {
            ctx.patch_to(jump, top);
        }
    }

    fn while_loop(&mut self, ctx: &mut FunctionCtx, test: NodeId, body: NodeId, span: Span) {
        let to_test = ctx.emit_jump(Instr::Jump, span);
        let top = ctx.here();
        self.push_target(ctx, Atom::EMPTY, true);
        let range = self.ast.span(body);
        self.cover(ctx, range);
        self.statement(ctx, body);
        let continue_at = ctx.here();
        ctx.patch(to_test);
        self.test_and_repeat(ctx, test, top, span);
        Self::pop_target(ctx, continue_at);
    }

    fn do_while(&mut self, ctx: &mut FunctionCtx, body: NodeId, test: NodeId, span: Span) {
        let top = ctx.here();
        self.push_target(ctx, Atom::EMPTY, true);
        let range = self.ast.span(body);
        self.cover(ctx, range);
        self.statement(ctx, body);
        let continue_at = ctx.here();
        self.test_and_repeat(ctx, test, top, span);
        Self::pop_target(ctx, continue_at);
    }

    fn for_loop(
        &mut self,
        ctx: &mut FunctionCtx,
        init: NodeId,
        test: NodeId,
        update: NodeId,
        body: NodeId,
        span: Span,
    ) {
        // A lexical head gets its own scope, and a fresh copy of it per iteration, which is the
        // whole of why `for (let i…)` and `for (var i…)` behave differently in a closure.
        let lexical =
            matches!(self.ast.get(init), Some(Node::VarDecl { kind, .. }) if kind.is_lexical());
        let mut names = Vec::new();
        if lexical && let Node::VarDecl { kind, declarations } = self.ast.node(init) {
            let constant = matches!(
                kind,
                DeclKind::Const | DeclKind::Using | DeclKind::AwaitUsing
            );
            for &declarator in self.ast.list(declarations) {
                if let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) {
                    let mut found = Vec::new();
                    self.pattern_names(target, &mut found);
                    names.extend(found.into_iter().map(|name| (name, constant, true)));
                }
            }
        }
        let had_scope = lexical && self.enter_block(ctx, &names, span);
        // In their dead zone until declared, cleared only where the head mentions itself.
        if lexical && self.head_mentions_itself(init, &names) {
            for &(name, _, _) in &names {
                self.emit_declare_empty(ctx, name);
            }
        }
        // `for (using x = …; …; …)` holds its resource for the whole loop and lets go when the
        // loop is done, however it ends.
        let resources = match self.ast.get(init) {
            Some(Node::VarDecl {
                kind: DeclKind::Using,
                ..
            }) => Some(false),
            Some(Node::VarDecl {
                kind: DeclKind::AwaitUsing,
                ..
            }) => Some(true),
            _ => None,
        };
        let region = resources.map(|waiting| (self.open_disposal(ctx, waiting, span), waiting));

        if init.is_some() {
            if matches!(self.ast.node(init), Node::VarDecl { .. }) {
                if let Node::VarDecl { kind, declarations } = self.ast.node(init) {
                    if !lexical {
                        // The bindings were hoisted. Only the initializers remain.
                    }
                    self.declaration(ctx, kind, declarations);
                }
            } else {
                self.effect(ctx, init, span);
            }
        }

        // Each turn of a `for (let i …)` gets its own `i`, copied before the update.
        if had_scope {
            ctx.emit(Instr::CopyScope, span);
        }
        let to_test = ctx.emit_jump(Instr::Jump, span);
        let top = ctx.here();
        self.push_target(ctx, Atom::EMPTY, true);
        let range = self.ast.span(body);
        self.cover(ctx, range);
        self.statement(ctx, body);
        let continue_at = ctx.here();
        if had_scope {
            ctx.emit(Instr::CopyScope, span);
        }
        if update.is_some() {
            self.effect(ctx, update, span);
        }
        ctx.patch(to_test);
        // One jump a turn, the test is what goes back to the top, and falling past it is the exit.
        if test.is_some() {
            self.test_and_repeat(ctx, test, top, span);
        } else {
            ctx.emit(Instr::Jump(top), span);
        }
        Self::pop_target(ctx, continue_at);
        if let Some((region, waiting)) = region {
            Self::close_disposal(ctx, region, waiting, span);
        }
        // Only closed if it was opened, a `for (var …)` head has no scope of its own, and popping
        // one would take the enclosing function's.
        if lexical {
            self.leave_block(ctx, had_scope, span);
        }
    }

    fn for_in_of(&mut self, ctx: &mut FunctionCtx, head: ForHead, span: Span) {
        let ForHead {
            left,
            right,
            body,
            of,
            is_await,
        } = head;
        // `for await` is only reachable where suspending is legal.
        let waiting = is_await;
        // A `let` head's names exist, uninitialized, while the right side evaluates.
        let lexical =
            matches!(self.ast.get(left), Some(Node::VarDecl { kind, .. }) if kind.is_lexical());
        let mut names = Vec::new();
        if lexical && let Node::VarDecl { declarations, .. } = self.ast.node(left) {
            for &declarator in self.ast.list(declarations) {
                if let Node::VarDeclarator { id: target, .. } = self.ast.node(declarator) {
                    let mut found = Vec::new();
                    self.pattern_names(target, &mut found);
                    // A `using` binding is immutable too, `for (using x of …) { x = … }` is a
                    // `TypeError` and not an assignment.
                    let constant = matches!(
                        self.ast.node(left),
                        Node::VarDecl {
                            kind: DeclKind::Const | DeclKind::Using | DeclKind::AwaitUsing,
                            ..
                        }
                    );
                    names.extend(found.into_iter().map(|name| (name, constant, true)));
                }
            }
        }
        let head_scope = lexical && self.enter_block(ctx, &names, span);
        for &(name, _, _) in &names {
            self.emit_declare_empty(ctx, name);
        }
        // Annex B's `for (var a = 1 in o)` evaluates the initializer first.
        if !of
            && let Some(Node::VarDecl { declarations, .. }) = self.ast.get(left)
            && let Some(&first) = self.ast.list(declarations).first()
            && let Node::VarDeclarator { id: target, init } = self.ast.node(first)
            && init.is_some()
        {
            self.expression_inferred(ctx, init, target);
            self.assign_to(ctx, target, span);
        }
        self.expression(ctx, right);
        if of {
            let lines = self.iterator_lines(ctx, waiting);
            let open = if waiting {
                Instr::GetAsyncIterator(lines)
            } else {
                Instr::GetIterator(lines)
            };
            // Placed at what is iterated, which is where its message finds it.
            let subject = crate::message::callsite::v8_position(self.ast, right);
            ctx.emit(open, Span::new(subject, span.end));
        } else {
            ctx.emit(Instr::ForInStart, span);
        }
        if lexical {
            self.leave_block(ctx, head_scope, span);
        }

        // A body exception owes the iterator `return()` as `break` does, `next()` itself uncovered.
        let guarded_depth = ctx.depth;
        let guard = of.then(|| {
            let index = ctx.code.handlers.len() as u32;
            let record = Handler {
                start: Pc::MAX,
                end: ctx.here(),
                catch: Pc::MAX,
                priority: Handler::rank(ctx.code.handlers.len(), true),
                stack_depth: guarded_depth,
                scope_depth: self.runtime_scope_depth(ctx),
            };
            ctx.code.handlers.push(record);
            index
        });

        let top = ctx.here();
        let holds = match (of, waiting) {
            (false, _) => Held::Names,
            (true, false) => Held::Iterator,
            (true, true) => Held::AsyncIterator,
        };
        self.push_target_kind(ctx, Atom::EMPTY, true, holds);
        // A step is placed at what each turn writes.
        let step = Span::new(self.each_position(left), span.end);
        let out = match (of, waiting) {
            (false, _) => ctx.emit_jump(Instr::ForInNext, span),
            // A step and its continuation, which an inlined `next` resumes at.
            (true, false) => {
                let out = ctx.emit_jump(Instr::IteratorNext, step);
                ctx.emit_jump(Instr::IteratorStep, step);
                out
            }
            // An async iterator's `next` gives back a promise, so the call and the look inside it
            // are two instructions with a suspension between them.
            (true, true) => {
                ctx.emit(Instr::IteratorNextRaw, step);
                ctx.emit(Instr::Await, step);
                ctx.emit(Instr::ResumeCheck(Pc::MAX), step);
                ctx.emit_jump(Instr::IteratorStep, step)
            }
        };

        // Everything from here on, binding the loop variable included, is the iterator's to be
        // closed for.
        if let Some(index) = guard {
            ctx.code.handlers[index as usize].start = ctx.here();
        }

        // The binding is created fresh each turn, so a closure in the body sees this turn's value.
        let had_scope = lexical && self.enter_block(ctx, &names, span);
        // And uninitialized until the pattern binds it.
        for &(name, _, _) in &names {
            self.emit_declare_empty(ctx, name);
        }
        // `for (using x of …)` lets go of each value at the end of *its* turn, so the region is
        // inside the loop and not around it.
        let per_turn = match self.ast.get(left) {
            Some(Node::VarDecl {
                kind: DeclKind::Using,
                ..
            }) => Some(false),
            Some(Node::VarDecl {
                kind: DeclKind::AwaitUsing,
                ..
            }) => Some(true),
            _ => None,
        };
        let mut region = per_turn.map(|waits| (self.open_disposal(ctx, waits, span), waits));

        match self.ast.node(left) {
            Node::VarDecl { kind, declarations } => {
                let ids: Vec<NodeId> = self.ast.list(declarations).to_vec();
                if let Some(&first) = ids.first()
                    && let Node::VarDeclarator { id: target, .. } = self.ast.node(first)
                {
                    if let (Some(&slot), Some(waits)) = (ctx.resource_slots.last(), per_turn)
                        && let Ok(slot) = u16::try_from(slot)
                    {
                        let waiting = u16::from(waits);
                        ctx.emit(Instr::AddDisposable { slot, waiting }, span);
                    }
                    self.bind_pattern(ctx, target, kind.is_lexical(), span);
                }
            }
            _ => self.assign_to(ctx, left, span),
        }
        // The region opened with this turn's value still on the stack, the binding has taken it,
        // and a jump or a throw out of the body leaves the stack as it is now.
        if let Some((region, _)) = region.as_mut() {
            Self::settle_disposal(ctx, region);
        }

        let range = self.ast.span(body);
        self.cover(ctx, range);
        self.statement(ctx, body);
        if let Some((region, waits)) = region {
            Self::close_disposal(ctx, region, waits, span);
        }
        if lexical {
            self.leave_block(ctx, had_scope, span);
        }
        let continue_at = ctx.here();
        ctx.emit(Instr::Jump(top), span);
        ctx.patch(out);
        if of && !waiting {
            ctx.patch(out + 1);
        }
        Self::pop_target(ctx, continue_at);
        // Closing rather than dropping makes `break` run a generator's `finally`.
        let guarded_end = ctx.here();
        if of {
            Self::emit_iterator_close(ctx, waiting, span);
        } else {
            // The subject, the name list and the cursor.
            ctx.emit(Instr::PopN(3), span);
        }
        if let Some(index) = guard {
            let past = ctx.emit_jump(Instr::Jump, span);
            let landing = ctx.here();
            ctx.code.handlers[index as usize].end = guarded_end;
            ctx.code.handlers[index as usize].catch = landing;
            // The unwinder cut the stack back to the triple and pushed the error on top.
            ctx.depth = guarded_depth + 1;
            if waiting {
                // The close is waited for and its answer dropped, the original error outranking it.
                let slot = ctx.locals;
                ctx.locals += 1;
                ctx.emit(Instr::SetLocal(slot), span);
                let skip = ctx.emit_jump(Instr::AsyncCloseQuiet, span);
                ctx.emit(Instr::Await, span);
                ctx.emit(Instr::ResumeIgnore, span);
                ctx.emit(Instr::Pop, span);
                ctx.patch(skip);
                ctx.emit(Instr::GetLocal(slot), span);
                ctx.emit(Instr::Throw, span);
            } else {
                ctx.emit(Instr::IteratorCloseThrow, span);
            }
            ctx.patch(past);
        }
    }

    /// Where a loop's target is.
    fn each_position(&self, left: NodeId) -> u32 {
        let Some(Node::VarDecl { declarations, .. }) = self.ast.get(left) else {
            return crate::message::callsite::v8_position(self.ast, left);
        };
        match self
            .ast
            .list(declarations)
            .first()
            .map(|&first| self.ast.node(first))
        {
            Some(Node::VarDeclarator { id, .. })
                if matches!(self.ast.get(id), Some(Node::Ident(_))) =>
            {
                self.ast.span(id).start
            }
            Some(Node::VarDeclarator { id, .. }) => self.ast.span(id).end.saturating_sub(1),
            _ => self.ast.span(left).start,
        }
    }

    /// A `return` of the top value, through every `finally` and iterator it leaves.
    pub(super) fn return_value(&mut self, ctx: &mut FunctionCtx, span: Span) {
        // A discriminant or names list is only operands, an iterator must be closed.
        let passes = !ctx.finalizers.is_empty()
            || ctx
                .targets
                .iter()
                .any(|target| matches!(target.holds, Held::Iterator | Held::AsyncIterator));
        if !passes {
            ctx.emit(Instr::Return, span);
            return;
        }
        let slot = ctx.locals;
        ctx.locals += 1;
        ctx.emit(Instr::SetLocal(slot), span);
        self.unwind(ctx, None, span);
        ctx.emit(Instr::GetLocal(slot), span);
        ctx.emit(Instr::Return, span);
    }

    /// Leaves everything between here and a jump's target, from the inside out.
    ///
    /// Nothing the jump carries is on the stack meanwhile.
    pub(super) fn unwind(&mut self, ctx: &mut FunctionCtx, until: Option<usize>, span: Span) {
        let depth = ctx.depth;
        let targets: Vec<(usize, Held, u32, usize)> = ctx
            .targets
            .iter()
            .map(|target| {
                (
                    target.finalizer_depth,
                    target.holds,
                    target.depth,
                    target.scope_depth,
                )
            })
            .collect();
        let finalizers = ctx.finalizers.clone();
        let (stop_target, stop_finalizer) =
            until.map_or((0, 0), |index| (index + 1, targets[index].0));
        let (mut t, mut f) = (targets.len(), finalizers.len());
        let (mut taken_targets, mut taken_finalizers, mut taken_scopes): (
            Vec<Vec<Target>>,
            Vec<Vec<Finalizer>>,
            Vec<CompScope>,
        ) = (Vec::new(), Vec::new(), Vec::new());
        let mut runs: Vec<(usize, Pc)> = Vec::new();
        loop {
            // The innermost of what is left, a target made after every `finally` still to run is
            // inside all of them.
            if t > stop_target && (f == stop_finalizer || targets[t - 1].0 >= f) {
                let (_, holds, at, _) = targets[t - 1];
                t -= 1;
                if holds != Held::Nothing {
                    Self::drop_to(ctx, at, span);
                    Self::release(ctx, holds, span);
                }
            } else if f > stop_finalizer {
                f -= 1;
                let finalizer = finalizers[f];
                Self::drop_to(ctx, finalizer.depth, span);
                self.close_scopes(ctx, finalizer.scopes, &mut taken_scopes, span);
                taken_targets.push(ctx.targets.split_off(t.min(ctx.targets.len())));
                taken_finalizers.push(ctx.finalizers.split_off(f));
                runs.push((f, ctx.here()));
                match finalizer.kind {
                    Finally::Block(node, range) => self.emit_finally(ctx, node, range),
                    Finally::Dispose {
                        slot,
                        waiting,
                        scope_depth,
                    } => {
                        Self::emit_disposal(ctx, slot, waiting, scope_depth, false, span);
                    }
                }
            } else {
                break;
            }
        }
        if let Some(index) = until {
            let (_, _, at, scopes) = targets[index];
            Self::drop_to(ctx, at, span);
            self.close_scopes(ctx, scopes, &mut taken_scopes, span);
        }
        // Each `finally` run here belongs no more to its own `try`, nor to one inside it, from the
        // moment it starts, a throw from it or from anything after it is not theirs to catch.
        let end = ctx.here();
        for (level, start) in runs {
            if end > start {
                ctx.finally_copies.push((level, start, end));
            }
        }
        for taken in taken_targets.into_iter().rev() {
            ctx.targets.extend(taken);
        }
        for taken in taken_finalizers.into_iter().rev() {
            ctx.finalizers.extend(taken);
        }
        self.scopes.extend(taken_scopes.into_iter().rev());
        ctx.depth = depth;
    }

    /// Drops what the stack holds above `depth` ([`FunctionCtx::relied`]).
    fn drop_to(ctx: &mut FunctionCtx, depth: u32, span: Span) {
        assert!(ctx.depth >= depth, "a jump from below where it goes");
        ctx.relied.push((ctx.here(), ctx.depth));
        match ctx.depth - depth {
            0 => {}
            1 => {
                ctx.emit(Instr::Pop, span);
            }
            count => {
                ctx.emit(Instr::PopN(count), span);
            }
        }
    }

    /// Lets go of what a target holds on the stack.
    fn release(ctx: &mut FunctionCtx, holds: Held, span: Span) {
        match holds {
            Held::Nothing => {}
            Held::Discriminant => {
                ctx.emit(Instr::Pop, span);
            }
            Held::Names => {
                ctx.emit(Instr::PopN(3), span);
            }
            Held::Iterator => {
                ctx.emit(Instr::IteratorClose, span);
            }
            Held::AsyncIterator => Self::emit_iterator_close(ctx, true, span),
        }
    }

    /// Closes the runtime scopes past `scopes`, keeping the compile-time ones in `taken`.
    fn close_scopes(
        &mut self,
        ctx: &mut FunctionCtx,
        scopes: usize,
        taken: &mut Vec<CompScope>,
        span: Span,
    ) {
        while self.scopes.len() > scopes {
            let scope = self.scopes.pop().expect("more scopes open than asked for");
            // A jump out of a block leaves it as its end does ([`Compiler::forget_block_locals`]).
            Self::forget_block_locals(ctx, &scope, span);
            if scope.runtime {
                ctx.emit(Instr::PopScope, span);
            }
            taken.push(scope);
        }
    }

    /// A `finally` block, handing its own completion value over only if it leaves abruptly.
    ///
    /// Emitted once for each way out, every copy counting its runs in `range`.
    fn emit_finally(&mut self, ctx: &mut FunctionCtx, finalizer: NodeId, range: Span) {
        self.cover(ctx, range);
        let Some(slot) = ctx.completion else {
            self.statement(ctx, finalizer);
            return;
        };
        let span = self.ast.span(finalizer);
        let held = ctx.locals;
        ctx.locals += 1;
        ctx.emit(Instr::GetLocal(slot), span);
        ctx.emit(Instr::SetLocal(held), span);
        ctx.emit(Instr::PushUndefined, span);
        ctx.emit(Instr::SetLocal(slot), span);
        self.statement(ctx, finalizer);
        ctx.emit(Instr::GetLocal(held), span);
        ctx.emit(Instr::SetLocal(slot), span);
    }

    fn push_target(&self, ctx: &mut FunctionCtx, label: Atom, is_loop: bool) {
        self.push_target_kind(ctx, label, is_loop, Held::Nothing);
    }

    pub(super) fn push_target_kind(
        &self,
        ctx: &mut FunctionCtx,
        label: Atom,
        is_loop: bool,
        holds: Held,
    ) {
        // The labels waiting for a loop belong to that loop's target.
        let (label, aliases) = if label == Atom::EMPTY && is_loop {
            let mut waiting = std::mem::take(&mut ctx.pending_labels).into_iter();
            (waiting.next().unwrap_or(Atom::EMPTY), waiting.collect())
        } else {
            (label, Vec::new())
        };
        ctx.targets.push(Target {
            label,
            aliases,
            is_loop,
            breaks: Vec::new(),
            continues: Vec::new(),
            scope_depth: self.scopes.len(),
            finalizer_depth: ctx.finalizers.len(),
            depth: ctx.depth,
            holds,
        });
    }

    fn pop_target(ctx: &mut FunctionCtx, continue_at: Pc) {
        let target = ctx.targets.pop().expect("a target was pushed");
        for at in target.breaks {
            ctx.patch(at);
        }
        for at in target.continues {
            ctx.patch_to(at, continue_at);
        }
    }

    /// How many scope objects this frame has open here, what an unwind cuts back to.
    ///
    /// A module's own scope is not counted.
    pub(super) fn runtime_scope_depth(&self, ctx: &FunctionCtx) -> u32 {
        let first = ctx.scope_base + usize::from(self.module && ctx.scope_base == 0);
        self.runtime_before(self.scopes.len()) - self.runtime_before(first)
    }

    /// How many of the scopes below `at` need a scope object.
    ///
    /// Each scope keeps the count below it once asked, which holds while it is open, since only
    /// the innermost scope ever comes to need one. A deep stack of blocks is walked once, not at
    /// every statement that asks.
    fn runtime_before(&self, at: usize) -> u32 {
        let mut known = at;
        while known > 0 && self.scopes[known - 1].below.get().is_none() {
            known -= 1;
        }
        let mut count = known.checked_sub(1).map_or(0, |last| {
            let scope = &self.scopes[last];
            scope.below.get().unwrap_or(0) + u32::from(scope.runtime)
        });
        for scope in &self.scopes[known..at] {
            scope.below.set(Some(count));
            count += u32::from(scope.runtime);
        }
        count
    }

    fn break_or_continue(
        &mut self,
        ctx: &mut FunctionCtx,
        label: Atom,
        is_break: bool,
        span: Span,
    ) {
        let found = ctx.targets.iter().rposition(|target| {
            if label == Atom::EMPTY {
                is_break || target.is_loop
            } else {
                target.label == label || target.aliases.contains(&label)
            }
        });
        let Some(index) = found else {
            self.fail("there is nowhere for this to go");
            return;
        };
        // Everything between here and the target, left from the inside out.
        self.unwind(ctx, Some(index), span);
        let at = ctx.emit_jump(Instr::Jump, span);
        if is_break {
            ctx.targets[index].breaks.push(at);
        } else {
            ctx.targets[index].continues.push(at);
        }
    }

    fn labeled(
        &mut self,
        ctx: &mut FunctionCtx,
        label: Atom,
        body: NodeId,
        span: Span,
        closing: bool,
    ) {
        // Every label written in front of the same statement, outermost first, and the labeled
        // statements below the first, read once however long the run.
        let mut labels = vec![label];
        let mut inner = Vec::new();
        let mut at = body;
        while let Some(Node::Labeled { label, body }) = self.ast.get(at) {
            labels.push(label);
            inner.push(at);
            at = body;
        }
        if matches!(
            self.ast.get(at),
            Some(
                Node::For { .. } | Node::ForInOf { .. } | Node::While { .. } | Node::DoWhile { .. }
            )
        ) {
            // The loop makes its own target. The labels are left for it to pick up, so that
            // `continue outer` reaches the loop's continuation and not its end.
            ctx.pending_labels = labels;
            if closing {
                self.closing = at;
            }
            self.statement(ctx, at);
            ctx.pending_labels.clear();
            return;
        }
        // Each label its own target, the statements below the first entered as `statement` enters
        // one, marked, in a loop rather than one call inside another.
        self.push_target(ctx, label, false);
        for (&label, &id) in labels[1..].iter().zip(&inner) {
            if self.mark_statements {
                let marked = self.break_span(id);
                ctx.emit(Instr::Debugger(false), marked);
            }
            self.push_target(ctx, label, false);
        }
        self.statement(ctx, at);
        // Closed from the innermost out, each counted after its end, so that a `break` out of it
        // counts too. Only the outermost can be the statement a body closes with.
        for &id in inner.iter().rev() {
            let here = ctx.here();
            Self::pop_target(ctx, here);
            self.continuation(ctx, self.ast.span(id), true, false);
        }
        let here = ctx.here();
        Self::pop_target(ctx, here);
        self.continuation(ctx, span, true, closing);
    }

    fn switch(&mut self, ctx: &mut FunctionCtx, discriminant: NodeId, cases: NodeList, span: Span) {
        // A `case` label is jumped to directly, so earlier declarations do not dominate.
        self.switch_depth += 1;
        self.expression(ctx, discriminant);
        ctx.end_statement();
        let ids: Vec<NodeId> = self.ast.list(cases).to_vec();

        // The whole body is one block, so every clause's `let` shares a scope.
        let mut names = Vec::new();
        for &case in &ids {
            if let Node::SwitchCase { consequent, .. } = self.ast.node(case) {
                names.extend(self.block_names(consequent));
            }
        }
        let had_scope = self.enter_block(ctx, &names, span);
        self.mark_block_functions(&names);
        // One block per clause, instantiated before the first `case` is evaluated.
        for &case in &ids {
            if let Node::SwitchCase { consequent, .. } = self.ast.node(case) {
                self.hoist(ctx, consequent, false);
            }
        }
        for &case in &ids {
            if let Node::SwitchCase { consequent, .. } = self.ast.node(case) {
                self.emit_block_functions(ctx, consequent);
            }
        }
        self.push_target_kind(ctx, Atom::EMPTY, false, Held::Discriminant);

        // Where every `case` is a written number, the chain is one lookup it jumps over.
        let table = self.switch_values(&ids).map(|values| {
            let index = ctx.code.switches.len() as u32;
            ctx.code.switches.push(SwitchTable {
                default: Pc::MAX,
                base: 0,
                dense: Box::new([]),
                sparse: Box::new([]),
                bindings: Box::new([]),
            });
            ctx.emit(Instr::Switch(index), span);
            (index, values)
        });
        // And where every `case` is the name of a script's `const`, the same lookup once their
        // values are known, as a `switch (opcode)` over symbols.
        let bindings = if table.is_none() {
            self.switch_bindings(ctx, &ids)
        } else {
            None
        };
        let binding_table = bindings.map(|cases| {
            let index = ctx.code.switches.len() as u32;
            ctx.code.switches.push(SwitchTable {
                default: Pc::MAX,
                base: 0,
                dense: Box::new([]),
                sparse: Box::new([]),
                bindings: Box::new([]),
            });
            ctx.emit(Instr::Switch(index), span);
            (index, cases)
        });

        // The tests run in order, and the bodies are laid out after them, so that a `case` that
        // matches falls through into the next one's body.
        let mut body_jumps: Vec<(usize, Pc)> = Vec::new();
        let mut default_index: Option<usize> = None;
        for (n, &case) in ids.iter().enumerate() {
            let Node::SwitchCase { test, .. } = self.ast.node(case) else {
                continue;
            };
            if test.is_none() {
                default_index = Some(n);
                continue;
            }
            ctx.emit(Instr::Dup, span);
            self.expression(ctx, test);
            let to_body = ctx.emit_jump(Instr::JumpIfStrictEq, span);
            body_jumps.push((n, to_body));
        }
        let to_default = ctx.emit_jump(Instr::Jump, span);

        let mut body_starts = Vec::with_capacity(ids.len());
        for &case in &ids {
            body_starts.push(ctx.here());
            if let Node::SwitchCase { consequent, .. } = self.ast.node(case) {
                let range = self.ast.span(case);
                self.cover(ctx, range);
                self.statements(ctx, consequent);
            }
        }
        let after = ctx.here();

        for (n, at) in body_jumps {
            ctx.patch_to(at, body_starts[n]);
        }
        let fallback = default_index.map_or(after, |n| body_starts[n]);
        ctx.patch_to(to_default, fallback);
        if let Some((index, values)) = table {
            ctx.code.switches[index as usize] = Self::switch_table(&values, &body_starts, fallback);
        }
        if let Some((index, cases)) = binding_table {
            let bindings = cases
                .iter()
                .map(|&(depth, slot, n)| CaseBinding {
                    depth,
                    index: slot,
                    target: body_starts[n],
                })
                .collect();
            ctx.code.switches[index as usize] = SwitchTable {
                default: fallback,
                base: 0,
                dense: Box::new([]),
                sparse: Box::new([]),
                bindings,
            };
        }

        Self::pop_target(ctx, after);
        self.leave_block(ctx, had_scope, span);
        // The discriminant is still there.
        ctx.emit(Instr::Pop, span);
        self.switch_depth -= 1;
    }

    /// The `case` values of a `switch` worth looking up, with their clauses, in order.
    ///
    /// `None` unless every `case` is a written number and there are enough of them.
    fn switch_values(&self, ids: &[NodeId]) -> Option<Vec<(f64, usize)>> {
        /// Below this many cases the comparison chain is the cheaper form.
        const ENOUGH: usize = 4;
        let mut values = Vec::new();
        for (n, &case) in ids.iter().enumerate() {
            let Node::SwitchCase { test, .. } = self.ast.node(case) else {
                return None;
            };
            if test.is_none() {
                continue;
            }
            values.push((self.case_number(test)?, n));
        }
        (values.len() >= ENOUGH).then_some(values)
    }

    /// The script-level `const`s a `switch`'s `case`s read, with their clauses, in order.
    fn switch_bindings(&self, ctx: &FunctionCtx, ids: &[NodeId]) -> Option<Vec<(u16, u16, usize)>> {
        /// As [`Compiler::switch_values`], below this many, the chain is the cheaper form.
        const ENOUGH: usize = 4;
        if self.module || self.eval_body_program {
            return None;
        }
        let outermost = self.scopes.first()?;
        let mut cases: Vec<(u16, u16, usize)> = Vec::new();
        for (n, &case) in ids.iter().enumerate() {
            let Node::SwitchCase { test, .. } = self.ast.node(case) else {
                return None;
            };
            if test.is_none() {
                continue;
            }
            let Node::Ident(name) = self.ast.node(test) else {
                return None;
            };
            if self.own_arguments(ctx, name) || self.shadowable(ctx, name) {
                return None;
            }
            let (info, depth) = self.resolve_visible(ctx, name)?;
            let top_level = outermost
                .bindings
                .get(&name)
                .is_some_and(|held| held.slot == info.slot)
                && !self
                    .scopes
                    .iter()
                    .skip(1)
                    .any(|scope| scope.bindings.contains_key(&name));
            if !top_level
                || !info.captured
                || !info.constant
                || info.import
                || cases.first().is_some_and(|&(first, _, _)| first != depth)
            {
                return None;
            }
            cases.push((depth, u16::try_from(info.slot).ok()?, n));
        }
        (cases.len() >= ENOUGH).then_some(cases)
    }

    /// The number a `case` compares against, where it is one written out.
    ///
    /// `-1` is an operator applied to a literal, read through here.
    fn case_number(&self, test: NodeId) -> Option<f64> {
        if let Some(value) = self.ast.numeric_value(test) {
            return Some(value);
        }
        match self.ast.node(test) {
            Node::Unary {
                op: UnaryOp::Neg,
                argument,
            } => self.ast.numeric_value(argument).map(|n| -n),
            Node::Unary {
                op: UnaryOp::Plus,
                argument,
            } => self.ast.numeric_value(argument),
            _ => None,
        }
    }

    /// The lookup table for a `switch`, dense where its cases are a run of integers.
    fn switch_table(values: &[(f64, usize)], starts: &[Pc], default: Pc) -> SwitchTable {
        /// How much of a dense table may be holes, and its most entries.
        const SPREAD: usize = 4;
        const WIDEST: i64 = 1 << 16;
        let whole: Option<Vec<(i32, usize)>> = values
            .iter()
            .map(|&(number, n)| {
                // Saturating for anything outside the range, and then the equality says no.
                // `-0` rounds to `0` and compares equal to it, which is the case it belongs in.
                let rounded = number as i32;
                (f64::from(rounded) == number).then_some((rounded, n))
            })
            .collect();
        if let Some(whole) = whole
            && let (Some(&(low, _)), Some(&(high, _))) = (
                whole.iter().min_by_key(|&&(value, _)| value),
                whole.iter().max_by_key(|&&(value, _)| value),
            )
        {
            let width = i64::from(high) - i64::from(low) + 1;
            if width <= WIDEST && width <= (whole.len() * SPREAD + 32) as i64 {
                let mut dense = vec![default; width as usize];
                for &(value, n) in whole.iter().rev() {
                    dense[(i64::from(value) - i64::from(low)) as usize] = starts[n];
                }
                return SwitchTable {
                    default,
                    base: low,
                    dense: dense.into(),
                    sparse: Box::new([]),
                    bindings: Box::new([]),
                };
            }
        }
        // Reversed, so that a duplicated `case` keeps the first clause, the later insertion of the
        // same key overwrites the earlier one, and the earlier one here is the later one in source.
        let mut cases: Vec<(u64, Pc)> = Vec::with_capacity(values.len());
        for &(number, n) in values.iter().rev() {
            // A `case NaN:` can never be reached, and leaving it out is what makes a `NaN`
            // discriminant find nothing and take the default, exactly as the chain does.
            if !number.is_nan() {
                cases.push((crate::bytecode::switch_key(number), starts[n]));
            }
        }
        SwitchTable {
            default,
            base: 0,
            dense: Box::new([]),
            sparse: SwitchTable::spread(&cases),
            bindings: Box::new([]),
        }
    }

    /// `try`, `catch` and `finally`, the `finally` re-emitted at each way out.
    fn guard_region(
        ctx: &mut FunctionCtx,
        index: u32,
        from: Pc,
        to: Pc,
        landing: Pc,
        cuts: &[(Pc, Pc)],
    ) {
        let mut pieces: Vec<(Pc, Pc)> = Vec::new();
        let mut at = from;
        let mut ordered: Vec<(Pc, Pc)> = cuts
            .iter()
            .copied()
            .filter(|&(start, end)| end > from && start < to)
            .collect();
        ordered.sort_unstable();
        for (start, end) in ordered {
            if start > at {
                pieces.push((at, start.min(to)));
            }
            at = at.max(end);
        }
        if at < to {
            pieces.push((at, to));
        }
        let template = ctx.code.handlers[index as usize];
        let mut pieces = pieces.into_iter().filter(|&(start, end)| end > start);
        let first = pieces.next().unwrap_or((from, from));
        let slot = &mut ctx.code.handlers[index as usize];
        slot.start = first.0;
        slot.end = first.1;
        slot.catch = landing;
        for (start, end) in pieces {
            ctx.code.handlers.push(Handler {
                start,
                end,
                catch: landing,
                ..template
            });
        }
    }

    fn try_statement(
        &mut self,
        ctx: &mut FunctionCtx,
        block: NodeId,
        handler: NodeId,
        finalizer: NodeId,
        span: Span,
    ) {
        let stack_depth = ctx.depth;
        let scope_depth = self.runtime_scope_depth(ctx);
        // Where this `try`'s own `finally` will sit on the stack of open ones. A copy emitted at
        // or inside this depth is one this `try` no longer guards.
        let level = ctx.finalizers.len();
        let copies_before = ctx.finally_copies.len();

        // Two regions with a `finally`, the outer covering the `catch` too.
        let rethrow_index = finalizer.is_some().then(|| {
            let index = ctx.code.handlers.len() as u32;
            let record = Handler {
                start: ctx.here(),
                end: ctx.here(),
                catch: Pc::MAX,
                priority: Handler::rank(ctx.code.handlers.len(), true),
                stack_depth,
                scope_depth,
            };
            ctx.code.handlers.push(record);
            index
        });
        let catch_index = handler.is_some().then(|| {
            let index = ctx.code.handlers.len() as u32;
            let record = Handler {
                start: ctx.here(),
                end: ctx.here(),
                catch: Pc::MAX,
                priority: Handler::rank(ctx.code.handlers.len(), false),
                stack_depth,
                scope_depth,
            };
            ctx.code.handlers.push(record);
            index
        });

        let start = ctx.here();
        // V8's range for a `finally` starts at the keyword.
        let before = if handler.is_some() { handler } else { block };
        let ran = self.operator_range(self.ast.span(before), self.ast.span(finalizer));
        // Where its `finally` runs from wherever a jump passes it, here, outside the block and the
        // `catch` both.
        let finally = Finalizer {
            kind: Finally::Block(finalizer, ran),
            scopes: self.scopes.len(),
            depth: stack_depth,
        };
        if finalizer.is_some() {
            ctx.finalizers.push(finally);
        }
        // V8 gives the `try` block no continuation, the statement's own goes on after it.
        self.closing = block;
        // The locals the block takes, slots never handed out twice, which a throw leaves dead.
        let block_locals = ctx.locals;
        self.statement(ctx, block);
        let block_locals = block_locals..ctx.locals;
        let guarded_from = block_locals.start;
        if finalizer.is_some() {
            ctx.finalizers.pop();
        }
        let guarded_end = ctx.here();
        // V8 reads `try … catch … finally` as a `catch` inside a `finally`, the inner statement's
        // continuation counted where the `try` or the `catch` comes out.
        let caught = Span::new(self.ast.span(block).start, self.ast.span(handler).end);
        if handler.is_some() && finalizer.is_some() {
            self.continuation(ctx, caught, true, false);
        }

        // The fall-through path runs the `finally` and carries on. It is a copy of this `try`'s own
        // `finally`, so it is not guarded by this `try`, hence the record.
        if finalizer.is_some() {
            let from = ctx.here();
            self.emit_finally(ctx, finalizer, ran);
            let to = ctx.here();
            ctx.finally_copies.push((level, from, to));
        }
        let past_catch = ctx.emit_jump(Instr::Jump, span);

        if let Some(index) = catch_index
            && let Some(Node::CatchClause { param, body }) = self.ast.get(handler)
        {
            let at = ctx.here();
            ctx.code.handlers[index as usize].catch = at;
            // The thrown value arrives on the stack, one deeper than the region recorded.
            ctx.depth = stack_depth + 1;
            // What the block held is out of reach once its throw is caught, and cleared, so what
            // it made is free to go, a large thing whose making failed among it.
            for slot in block_locals {
                ctx.emit(Instr::ClearLocal(slot), span);
            }
            let range = self.ast.span(handler);
            self.cover(ctx, range);
            let mut names = Vec::new();
            if param.is_some() {
                let mut found = Vec::new();
                self.pattern_names(param, &mut found);
                // A destructuring catch parameter's bindings stay uninitialized while matched.
                let pattern = !matches!(self.ast.get(param), Some(Node::Ident(_)));
                names.extend(found.into_iter().map(|name| (name, false, pattern)));
            }
            let catch_locals = ctx.locals;
            let had_scope = self.enter_block(ctx, &names, span);
            self.scopes.last_mut().expect("just entered").catch = true;
            for &(name, _, dead) in &names {
                if dead {
                    self.emit_declare_empty(ctx, name);
                }
            }
            if param.is_some() {
                self.bind_pattern(ctx, param, true, span);
            } else {
                ctx.emit(Instr::Pop, span);
            }
            // The `catch` answers for the statement, `undefined` where its block produces nothing.
            if let Some(slot) = ctx.completion {
                ctx.emit(Instr::PushUndefined, span);
                ctx.emit(Instr::SetLocal(slot), span);
            }
            if finalizer.is_some() {
                ctx.finalizers.push(finally);
            }
            self.statement(ctx, body);
            if finalizer.is_some() {
                ctx.finalizers.pop();
            }
            // The caught value and the clause's own bindings, out of reach past its end.
            for slot in catch_locals..ctx.locals {
                ctx.emit(Instr::ClearLocal(slot), span);
            }
            self.leave_block(ctx, had_scope, span);
            if finalizer.is_some() {
                self.continuation(ctx, caught, true, false);
                let from = ctx.here();
                self.emit_finally(ctx, finalizer, ran);
                let to = ctx.here();
                ctx.finally_copies.push((level, from, to));
            }
        }
        let past_rethrow = ctx.emit_jump(Instr::Jump, span);
        let guarded_after = ctx.here();
        // The locals the block and the `catch` took, which a throw passing the `finally` leaves dead.
        let guarded_locals = guarded_from..ctx.locals;

        // The unwinding path runs the `finally` then rethrows the value kept in a local.
        if let Some(index) = rethrow_index {
            let at = ctx.here();
            ctx.code.handlers[index as usize].catch = at;
            ctx.depth = stack_depth + 1;
            // Cleared as the `catch` clears them, before a `finally` that may wait.
            for slot in guarded_locals {
                ctx.emit(Instr::ClearLocal(slot), span);
            }
            let held = ctx.locals;
            ctx.locals += 1;
            ctx.emit(Instr::SetLocal(held), span);
            self.emit_finally(ctx, finalizer, ran);
            ctx.emit(Instr::GetLocal(held), span);
            // The place the exception was first thrown stays its place.
            ctx.emit(
                Instr::Throw,
                Span {
                    start: crate::host::report::RETHROW,
                    end: crate::host::report::RETHROW,
                },
            );
        }

        // The regions with this `try`'s own `finally` copies cut out, each piece an entry.
        let own = usize::from(finalizer.is_some());
        let cuts: Vec<(Pc, Pc)> = ctx.finally_copies[copies_before..]
            .iter()
            .filter(|&&(base, ..)| base < level + own)
            .map(|&(_, from, to)| (from, to))
            .collect();
        if let Some(index) = catch_index {
            let landing = ctx.code.handlers[index as usize].catch;
            Self::guard_region(ctx, index, start, guarded_end, landing, &cuts);
        }
        if let Some(index) = rethrow_index {
            let landing = ctx.code.handlers[index as usize].catch;
            Self::guard_region(ctx, index, start, guarded_after, landing, &cuts);
        }
        ctx.finally_copies.truncate(copies_before);

        ctx.patch(past_catch);
        ctx.patch(past_rethrow);
        ctx.depth = stack_depth;
    }
}

/// The five parts of a `for…in`, `for…of` or `for await…of` header.
#[derive(Clone, Copy, Debug)]
struct ForHead {
    /// The binding or assignment target.
    left: NodeId,
    /// What is being iterated or enumerated.
    right: NodeId,
    body: NodeId,
    /// `of` rather than `in`.
    of: bool,
    /// `for await (… of …)`.
    is_await: bool,
}

/// The one-instruction form of a loop's comparison and its jump, if there is one.
fn repeat_instr(op: BinaryOp) -> Option<fn(Pc) -> Instr> {
    Some(match op {
        BinaryOp::Lt => Instr::JumpIfLt,
        BinaryOp::LtEq => Instr::JumpIfLe,
        BinaryOp::Gt => Instr::JumpIfGt,
        BinaryOp::GtEq => Instr::JumpIfGe,
        BinaryOp::EqEqEq => Instr::JumpIfStrictEq,
        BinaryOp::NotEqEq => Instr::JumpIfNotStrictEq,
        _ => return None,
    })
}

/// The one-instruction comparison and jump past it of a branch, mirroring [`repeat_instr`].
fn unless_instr(op: BinaryOp) -> Option<fn(Pc) -> Instr> {
    Some(match op {
        BinaryOp::Lt => Instr::JumpIfNotLt,
        BinaryOp::LtEq => Instr::JumpIfNotLe,
        BinaryOp::Gt => Instr::JumpIfNotGt,
        BinaryOp::GtEq => Instr::JumpIfNotGe,
        BinaryOp::EqEqEq => Instr::JumpIfNotStrictEq,
        BinaryOp::NotEqEq => Instr::JumpIfStrictEq,
        _ => return None,
    })
}

/// The names in the way of a block function's `var` (Annex B.3.3), innermost last.
///
/// Counted by name too, so asking is one lookup.
#[derive(Default)]
struct Shadowed {
    names: Vec<Atom>,
    counts: rustc_hash::FxHashMap<Atom, u32>,
}

impl Shadowed {
    fn len(&self) -> usize {
        self.names.len()
    }

    fn contains(&self, name: Atom) -> bool {
        self.counts.contains_key(&name)
    }

    /// Adds the names `fill` writes.
    fn with(&mut self, fill: impl FnOnce(&mut Vec<Atom>)) {
        let from = self.names.len();
        fill(&mut self.names);
        for &name in &self.names[from..] {
            *self.counts.entry(name).or_default() += 1;
        }
    }

    fn truncate(&mut self, mark: usize) {
        for name in self.names.drain(mark..) {
            if let Some(count) = self.counts.get_mut(&name) {
                *count -= 1;
                if *count == 0 {
                    self.counts.remove(&name);
                }
            }
        }
    }
}
