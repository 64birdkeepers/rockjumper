// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Declarations, name resolution and the early errors only a whole function shows.
//!
//! Done in the parser's one pass. `Resolver::leave` settles a function when its body closes,
//! checks conflicting declarations and passes unbound names outward as free names, which makes
//! the bindings they reach captured. Field initializers and `static` blocks are bodies of their
//! own.

use crate::ast::{Ast, FuncFlags};
use crate::atom::{Atom, Interner};
use crate::error::Errors;
use crate::message::Message;
use crate::token::Span;

/// The kind of a scope.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ScopeKind {
    /// A script's top level, where `var` reaches the global object and there is no lexical parent.
    Script,
    /// A module's top level, where `var` is module-local and imports live.
    Module,
    /// A function's parameters and the top level of its body.
    Function,
    /// `{ … }`, a `switch` body, or a `for` head with a lexical declaration.
    Block,
    /// A `catch` parameter and the top level of its block, one scope for the early errors.
    Catch,
    /// A class body, which binds the class's own name immutably.
    Class,
    /// A class field initializer or a `static { }` block.
    ClassField,
}

/// How a name was declared, which decides what may collide with it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum BindingKind {
    /// `var`, and a function declaration at the top level of a function or script.
    Var,
    /// A function's parameter.
    Param,
    /// `let`
    Let,
    /// `const`
    Const,
    /// `using` and `await using`.
    Using,
    /// `class C {}`
    Class,
    /// A function declaration inside a block, which is lexical, not var-scoped.
    BlockFunction,
    /// The same for a generator, an async function or an async generator.
    ///
    /// Annex B's duplicate declarations in a block apply to plain functions only.
    BlockSuspendable,
    /// A module's top-level function declaration, lexical and colliding with its namesakes.
    ModuleFunction,
    /// A `catch` parameter written as a plain name.
    ///
    /// A kind of its own, since Annex B lets a `var` redeclare it, `catch (e) { var e }` naming one
    /// binding.
    CatchParam,
    /// A `catch` clause's parameter, written as a destructuring pattern.
    CatchPattern,
    /// `import a from "m"`
    Import,
    /// The name a class binds for itself inside its own body.
    ClassSelf,
}

impl BindingKind {
    /// Whether the binding is block-scoped and collides with anything else in its scope.
    #[must_use]
    pub(crate) const fn is_lexical(self) -> bool {
        !matches!(self, Self::Var | Self::Param)
    }
}

/// A settled body, its captured and free names and its flags.
#[derive(Clone, Copy, Debug, Default)]
pub struct Settled {
    /// The sorted free names of its nested bodies, its heap bindings, a range of [`Ast::names`].
    pub captured: (u32, u32),
    /// Its own free names in first-mention order, a range of [`Ast::names`].
    pub(crate) free: (u32, u32),
    /// The body's `arguments`, direct `eval` and enclosed `eval` flags.
    ///
    /// [`FuncFlags::USES_ARGUMENTS`], [`FuncFlags::USES_DIRECT_EVAL`] and
    /// [`FuncFlags::ENCLOSES_EVAL`].
    pub flags: FuncFlags,
}

/// A scope, kept until its body settles.
#[derive(Clone, Copy, Debug)]
struct ScopeRec {
    kind: ScopeKind,
    /// The enclosing scope, an index into [`Resolver::scopes`], itself for the outermost.
    parent: u32,
    /// Its opening number, and how many scopes had opened when it closed.
    ///
    /// A scope is inside another exactly when its `open` falls in the other's `[open, close)`.
    open: u32,
    close: u32,
    strict: bool,
}

/// One declared name.
#[derive(Clone, Copy, Debug)]
struct Decl {
    atom: Atom,
    kind: BindingKind,
    scope: u32,
    span: Span,
}

/// The kind of an entry on the mention stack.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mention {
    /// A name, mentioned where it was written.
    Name,
    /// A free name of a body nested here, passed out when it settled.
    Nested,
    /// A direct `eval` or a `with` in the body itself.
    Eval,
    /// A body nested here contains one.
    EvalInside,
}

/// One entry on the mention stack.
#[derive(Clone, Copy, Debug)]
struct Ref {
    atom: Atom,
    scope: u32,
    what: Mention,
}

/// What a body is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum FrameKind {
    /// The script, module or `eval` body.
    Top,
    /// A function of any kind.
    Function,
    /// A class field's initializer or a `static` block.
    Field,
}

/// A body being parsed.
#[derive(Clone, Copy, Debug)]
struct Frame {
    kind: FrameKind,
    /// Its own scope, the function's, the field's or the top level's.
    scope: u32,
    scopes_from: u32,
    decls_from: u32,
    refs_from: u32,
    /// Where the body's mentions begin after its parameters', which defaults see.
    body_from: u32,
    /// A function expression's own name, bound inside it, [`Atom::EMPTY`] otherwise.
    own_name: Atom,
    arrow: bool,
    /// Whether it declares a name `arguments`, which the compiler must know.
    declares_arguments: bool,
    /// Where the enclosing body filed its mentions, restored when this one closes.
    held_mention_scope: Option<u32>,
    /// How long the mention stack may grow before mentions are gathered
    /// ([`Resolver::statement_done`]).
    gather_at: u32,
}

/// How many mentions a body makes before its first gathering.
const GATHER: u32 = 4096;

/// Where a speculative parse began, to rewind to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Mark {
    refs: u32,
    decls: u32,
    assigned: u32,
}

/// What the resolver keeps by atom while settling a body, stamped instead of cleared.
#[derive(Clone, Copy, Default)]
struct Slot {
    stamp: u32,
    /// The latest lexical declaration of the name, a body index plus one. Earlier ones are chained
    /// through [`Resolver::chain`].
    lexical: u32,
    /// [`VAR`], [`PARAM`], [`FREE`] and [`NESTED`].
    marks: u8,
}

/// The name is a `var` or a top-level function of the body.
const VAR: u8 = 1;
/// The name is one of the body's parameters.
const PARAM: u8 = 2;
/// The name is already on the body's free list.
const FREE: u8 = 4;
/// The name is already on the body's captured list.
const NESTED: u8 = 8;

/// The parser's part of scope analysis, told as it parses, answering as bodies close.
pub(crate) struct Resolver {
    frames: Vec<Frame>,
    scopes: Vec<ScopeRec>,
    /// The innermost open scope.
    current: u32,
    /// Where mentions go while `current` is not their scope, as for a `for (let x of …)` head.
    mention_scope: Option<u32>,
    /// The scopes opened so far, which numbers [`ScopeRec::open`].
    opened: u32,
    decls: Vec<Decl>,
    refs: Vec<Ref>,
    /// By atom, for the body being settled.
    table: Vec<Slot>,
    stamp: u32,
    /// For each declaration of the body being settled, the previous one of its name.
    chain: Vec<u32>,
    /// Scratch for the body being settled.
    captured: Vec<Atom>,
    free: Vec<Atom>,
    /// Every name the program writes, each once, as it is read ([`Resolver::assign`]).
    assigned: Vec<Atom>,
    /// A bit per atom for the names in [`Resolver::assigned`], so each is listed once.
    ///
    /// Kept between parses, with every bit clear between them.
    assigned_bits: Vec<u64>,
}

/// A resolver's working storage, kept per thread between parses.
///
/// Its atom-indexed table spans every atom read, so clearing it per parse would cost.
#[derive(Default)]
struct Workspace {
    frames: Vec<Frame>,
    scopes: Vec<ScopeRec>,
    decls: Vec<Decl>,
    refs: Vec<Ref>,
    table: Vec<Slot>,
    stamp: u32,
    chain: Vec<u32>,
    captured: Vec<Atom>,
    free: Vec<Atom>,
    assigned_bits: Vec<u64>,
}

thread_local! {
    static WORKSPACE: std::cell::Cell<Workspace> = std::cell::Cell::new(Workspace::default());
}

impl Drop for Resolver {
    fn drop(&mut self) {
        // Clear every bit for the next parse. Parsing a function again leaves them set.
        for &atom in &self.assigned {
            if let Some(word) = self.assigned_bits.get_mut(atom.index() as usize / 64) {
                *word &= !(1 << (atom.index() % 64));
            }
        }
        let mut kept = Workspace {
            frames: std::mem::take(&mut self.frames),
            scopes: std::mem::take(&mut self.scopes),
            decls: std::mem::take(&mut self.decls),
            refs: std::mem::take(&mut self.refs),
            table: std::mem::take(&mut self.table),
            stamp: self.stamp,
            chain: std::mem::take(&mut self.chain),
            captured: std::mem::take(&mut self.captured),
            free: std::mem::take(&mut self.free),
            assigned_bits: std::mem::take(&mut self.assigned_bits),
        };
        kept.frames.clear();
        kept.scopes.clear();
        kept.decls.clear();
        kept.refs.clear();
        WORKSPACE.set(kept);
    }
}

impl Resolver {
    /// A resolver with the top-level body open.
    pub(crate) fn new(module: bool, strict: bool) -> Self {
        let kind = if module {
            ScopeKind::Module
        } else {
            ScopeKind::Script
        };
        let workspace = WORKSPACE.take();
        let mut me = Self {
            frames: workspace.frames,
            scopes: workspace.scopes,
            current: 0,
            mention_scope: None,
            opened: 0,
            decls: workspace.decls,
            refs: workspace.refs,
            table: workspace.table,
            stamp: workspace.stamp,
            chain: workspace.chain,
            captured: workspace.captured,
            free: workspace.free,
            assigned: Vec::new(),
            assigned_bits: workspace.assigned_bits,
        };
        me.open(kind, strict || module);
        me.frames.push(Frame {
            kind: FrameKind::Top,
            scope: 0,
            scopes_from: 0,
            decls_from: 0,
            refs_from: 0,
            body_from: 0,
            own_name: Atom::EMPTY,
            arrow: false,
            declares_arguments: false,
            held_mention_scope: None,
            gather_at: GATHER,
        });
        me
    }

    /// Opens a scope inside the current one.
    pub(crate) fn open(&mut self, kind: ScopeKind, strict: bool) {
        let index = self.scopes.len() as u32;
        let parent = if self.scopes.is_empty() {
            index
        } else {
            self.current
        };
        self.scopes.push(ScopeRec {
            kind,
            parent,
            open: self.opened,
            close: u32::MAX,
            strict,
        });
        self.opened += 1;
        self.current = index;
    }

    /// Opens a block scope, strict as the scope around it is.
    pub(crate) fn open_block(&mut self, kind: ScopeKind) {
        let strict = self.scopes[self.current as usize].strict;
        self.open(kind, strict);
    }

    /// Closes the current scope.
    pub(crate) fn close(&mut self) {
        let scope = &mut self.scopes[self.current as usize];
        scope.close = self.opened;
        self.current = scope.parent;
    }

    /// Makes the current body's code strict from here, as its directive prologue says.
    pub(crate) fn set_strict(&mut self) {
        self.scopes[self.current as usize].strict = true;
    }

    /// The kind of the current scope, which decides whether a function declaration is a `var`.
    pub(crate) fn scope_kind(&self) -> ScopeKind {
        self.scopes[self.current as usize].kind
    }

    /// Files mentions in the enclosing scope until [`Resolver::mention_here`].
    ///
    /// For the right side of a lexical `for…in` or `for…of` head, evaluated outside the loop's
    /// bindings.
    pub(crate) fn mention_outside(&mut self) -> Option<u32> {
        let parent = self.scopes[self.current as usize].parent;
        self.mention_scope.replace(parent)
    }

    /// Files mentions in the current scope again.
    pub(crate) fn mention_here(&mut self, held: Option<u32>) {
        self.mention_scope = held;
    }

    /// Starts a function, its scope and a body whose parameters come next.
    ///
    /// `own_name` is a function expression's name, bound inside it.
    pub(crate) fn enter_function(&mut self, own_name: Atom, arrow: bool, strict: bool) {
        self.enter_function_from(own_name, arrow, strict, self.refs.len() as u32);
    }

    /// The same for an arrow whose parameters were parsed as an expression from `mark` on.
    pub(crate) fn adopt_arrow(&mut self, mark: Mark, strict: bool) {
        self.enter_function_from(Atom::EMPTY, true, strict, mark.refs);
        let scope = self.current;
        for mention in &mut self.refs[mark.refs as usize..] {
            mention.scope = scope;
        }
    }

    fn enter_function_from(&mut self, own_name: Atom, arrow: bool, strict: bool, refs_from: u32) {
        let scopes_from = self.scopes.len() as u32;
        self.open(ScopeKind::Function, strict);
        let held_mention_scope = self.mention_scope.take();
        self.frames.push(Frame {
            kind: FrameKind::Function,
            scope: self.current,
            scopes_from,
            decls_from: self.decls.len() as u32,
            refs_from,
            body_from: refs_from,
            own_name,
            arrow,
            declares_arguments: false,
            held_mention_scope,
            gather_at: refs_from + GATHER,
        });
    }

    /// Ends the parameters and begins the body.
    pub(crate) fn enter_body(&mut self) {
        let from = self.refs.len() as u32;
        self.frame_mut().body_from = from;
    }

    /// Starts a class field's initializer or a `static` block.
    pub(crate) fn enter_field(&mut self) {
        let scopes_from = self.scopes.len() as u32;
        self.open(ScopeKind::ClassField, true);
        let from = self.refs.len() as u32;
        let held_mention_scope = self.mention_scope.take();
        self.frames.push(Frame {
            kind: FrameKind::Field,
            scope: self.current,
            scopes_from,
            decls_from: self.decls.len() as u32,
            refs_from: from,
            body_from: from,
            own_name: Atom::EMPTY,
            arrow: false,
            declares_arguments: false,
            held_mention_scope,
            gather_at: from + GATHER,
        });
    }

    fn frame_mut(&mut self) -> &mut Frame {
        self.frames
            .last_mut()
            .expect("the top level's body is never left")
    }

    /// The current state, for a parse that may be rewound.
    pub(crate) fn mark(&self) -> Mark {
        Mark {
            refs: self.refs.len() as u32,
            decls: self.decls.len() as u32,
            assigned: self.assigned.len() as u32,
        }
    }

    /// Drops everything recorded since `mark`, as the parse is redone.
    pub(crate) fn rewind(&mut self, mark: Mark) {
        self.refs.truncate(mark.refs as usize);
        self.decls.truncate(mark.decls as usize);
        for &atom in &self.assigned[mark.assigned as usize..] {
            self.assigned_bits[atom.index() as usize / 64] &= !(1 << (atom.index() % 64));
        }
        self.assigned.truncate(mark.assigned as usize);
    }

    /// A name written at the parser's position, as an assignment target, update or binding.
    ///
    /// Whichever binding it resolves to may be written ([`Resolver::take_assigned`]).
    pub(crate) fn assign(&mut self, atom: Atom) {
        if atom == Atom::EMPTY {
            return;
        }
        let (word, bit) = (atom.index() as usize / 64, 1 << (atom.index() % 64));
        if word >= self.assigned_bits.len() {
            self.assigned_bits.resize(word + 1, 0);
        }
        if self.assigned_bits[word] & bit == 0 {
            self.assigned_bits[word] |= bit;
            self.assigned.push(atom);
        }
    }

    /// A name declared in the current scope, or a `var` hoisted when the body settles.
    pub(crate) fn declare(&mut self, atom: Atom, kind: BindingKind, span: Span) {
        if atom == Atom::EMPTY {
            return;
        }
        if atom == Atom::ARGUMENTS {
            self.frame_mut().declares_arguments = true;
        }
        self.decls.push(Decl {
            atom,
            kind,
            scope: self.current,
            span,
        });
    }

    /// A name mentioned at the parser's position.
    pub(crate) fn mention(&mut self, atom: Atom) {
        let scope = self.mention_scope.unwrap_or(self.current);
        self.refs.push(Ref {
            atom,
            scope,
            what: Mention::Name,
        });
    }

    /// `this`, the body's own, or in an arrow the enclosing function's.
    pub(crate) fn mention_this(&mut self) {
        self.mention(Atom::THIS);
    }

    /// `new.target`.
    pub(crate) fn mention_new_target(&mut self) {
        self.mention(Atom::NEW_TARGET);
    }

    /// `super.x` or `super[x]`, reading the home object and `this`, or `super(…)` with `call`.
    pub(crate) fn mention_super(&mut self, call: bool) {
        if call {
            self.mention(Atom::ACTIVE_FUNCTION);
            self.mention(Atom::NEW_TARGET);
        } else {
            self.mention(Atom::SUPER);
        }
        self.mention(Atom::THIS);
    }

    /// A direct `eval` or a `with`.
    pub(crate) fn mention_eval(&mut self) {
        self.refs.push(Ref {
            atom: Atom::EMPTY,
            scope: self.current,
            what: Mention::Eval,
        });
    }

    /// Gathers the body's mentions after a statement where they grew past their limit.
    ///
    /// Each name is kept once per scope, in first-mention order, since settling treats repeats
    /// alike.
    #[inline]
    pub(crate) fn statement_done(&mut self) {
        let frame = self
            .frames
            .last()
            .expect("the top level's body is never left");
        if self.refs.len() as u32 >= frame.gather_at {
            self.gather_mentions();
        }
    }

    /// The work of [`Resolver::statement_done`], using the atom table's `lexical` and `marks`.
    #[inline(never)]
    fn gather_mentions(&mut self) {
        let from = self.frames.last().expect("a body").body_from as usize;
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.table.fill(Slot::default());
            self.stamp = 1;
        }
        let mut kept = from;
        for at in from..self.refs.len() {
            let mention = self.refs[at];
            let kind = 1_u8 << mention.what as u8;
            let slot = self.slot(mention.atom);
            if slot.lexical == mention.scope && slot.marks != 0 {
                if slot.marks & kind != 0 {
                    continue;
                }
                slot.marks |= kind;
            } else {
                slot.lexical = mention.scope;
                slot.marks = kind;
            }
            self.refs[kept] = mention;
            kept += 1;
        }
        self.refs.truncate(kept);
        let said = (kept - from) as u32;
        self.frames.last_mut().expect("a body").gather_at = kept as u32 + said.max(GATHER);
    }

    /// Closes and settles the innermost body, with its errors, names and what it passes to its
    /// parent.
    pub(crate) fn leave(
        &mut self,
        ast: &mut Ast,
        interner: &Interner,
        errors: &mut Errors,
    ) -> Settled {
        let frame = self.frames.pop().expect("a body to leave");
        // The body's own scope is still open, so everything written in it is inside it.
        self.close();
        let settled = self.settle(&frame, ast, interner, errors);
        self.scopes.truncate(frame.scopes_from as usize);
        self.decls.truncate(frame.decls_from as usize);
        self.refs.truncate(frame.refs_from as usize);
        self.mention_scope = frame.held_mention_scope;
        // Passed out where the body was written, as a nested body's.
        let scope = self.mention_scope.unwrap_or(self.current);
        let (start, len) = settled.free;
        for at in start..start + len {
            let atom = ast.name_at(at);
            self.refs.push(Ref {
                atom,
                scope,
                what: Mention::Nested,
            });
        }
        let field_eval =
            frame.kind == FrameKind::Field && settled.flags.contains(FuncFlags::USES_DIRECT_EVAL);
        self.hand_out_eval(settled.flags, field_eval);
        settled
    }

    /// A function skipped by its record ([`Skip`]), passed to its parent as if it had closed.
    ///
    /// [`Skip`]: crate::ast::Skip
    pub(crate) fn adopt_skipped(&mut self, free: &[Atom], flags: FuncFlags) {
        let scope = self.mention_scope.unwrap_or(self.current);
        for &atom in free {
            self.refs.push(Ref {
                atom,
                scope,
                what: Mention::Nested,
            });
        }
        self.hand_out_eval(flags, false);
    }

    /// Every name the program writes anywhere, sorted.
    pub(crate) fn take_assigned(&mut self) -> Box<[Atom]> {
        let mut written = std::mem::take(&mut self.assigned);
        for &atom in &written {
            self.assigned_bits[atom.index() as usize / 64] &= !(1 << (atom.index() % 64));
        }
        written.sort_unstable();
        written.into_boxed_slice()
    }

    /// What a closed body passes to its parent besides names, an `eval` inside it.
    fn hand_out_eval(&mut self, flags: FuncFlags, field_eval: bool) {
        if flags.intersects(FuncFlags::ENCLOSES_EVAL) {
            let scope = self.mention_scope.unwrap_or(self.current);
            let what = if field_eval {
                Mention::Eval
            } else {
                Mention::EvalInside
            };
            self.refs.push(Ref {
                atom: Atom::EMPTY,
                scope,
                what,
            });
        }
    }

    /// Closes the top-level body and settles it.
    pub(crate) fn finish(
        &mut self,
        ast: &mut Ast,
        interner: &Interner,
        errors: &mut Errors,
    ) -> Settled {
        let frame = self.frames.pop().expect("the top level's body");
        debug_assert!(
            self.frames.is_empty(),
            "a body left open at the end of the program"
        );
        self.settle(&frame, ast, interner, errors)
    }

    fn settle(
        &mut self,
        frame: &Frame,
        ast: &mut Ast,
        interner: &Interner,
        errors: &mut Errors,
    ) -> Settled {
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.table.fill(Slot::default());
            self.stamp = 1;
        }
        let decls_from = frame.decls_from as usize;
        let decls = self.decls.len() - decls_from;
        self.chain.clear();
        self.chain.resize(decls, 0);

        // Index the declarations, lexical ones chained by name, the others marked.
        for at in 0..decls {
            let decl = self.decls[decls_from + at];
            let slot = self.slot(decl.atom);
            match decl.kind {
                BindingKind::Var => slot.marks |= VAR,
                BindingKind::Param => slot.marks |= PARAM,
                _ => {
                    let previous = slot.lexical;
                    slot.lexical = at as u32 + 1;
                    self.chain[at] = previous;
                }
            }
        }

        self.early_errors(frame, interner, errors);

        // Resolve the mentions.
        let mut flags = FuncFlags::empty();
        if frame.declares_arguments {
            flags.insert(FuncFlags::USES_ARGUMENTS);
        }
        self.captured.clear();
        self.free.clear();
        let binds_arguments = frame.kind == FrameKind::Function && !frame.arrow;
        let binds_implicit = frame.kind == FrameKind::Field || binds_arguments;
        for at in frame.refs_from as usize..self.refs.len() {
            let mention = self.refs[at];
            if mention.atom == Atom::SUPER {
                flags.insert(FuncFlags::USES_SUPER);
            }
            // The body's own `this`, `new.target` or `super`, bound by the body itself, needs no
            // lookup.
            if binds_implicit && mention.what == Mention::Name && mention.atom.is_implicit() {
                continue;
            }
            match mention.what {
                Mention::Eval => {
                    flags.insert(FuncFlags::USES_DIRECT_EVAL.union(FuncFlags::ENCLOSES_EVAL));
                    continue;
                }
                Mention::EvalInside => {
                    flags.insert(FuncFlags::ENCLOSES_EVAL);
                    continue;
                }
                Mention::Name | Mention::Nested => {}
            }
            let atom = mention.atom;
            if atom == Atom::ARGUMENTS {
                flags.insert(FuncFlags::USES_ARGUMENTS);
            }
            let marks = self.slot(atom).marks;
            // A mention can add nothing more, so its binding is not looked up.
            let wanted = if mention.what == Mention::Nested {
                FREE | NESTED
            } else {
                FREE
            };
            if marks & wanted == wanted {
                continue;
            }
            let in_params = (at as u32) < frame.body_from;
            let found = self.bound(frame, mention, in_params, binds_arguments);
            let mut added = 0;
            if mention.what == Mention::Nested && marks & NESTED == 0 {
                added |= NESTED;
                self.captured.push(atom);
            }
            if !found && frame.kind != FrameKind::Top && marks & FREE == 0 {
                added |= FREE;
                self.free.push(atom);
            }
            if added != 0 {
                self.slot(atom).marks |= added;
            }
        }
        self.captured.sort_unstable();
        let captured = ast.push_names(&self.captured);
        let free = ast.push_names(&self.free);
        Settled {
            captured,
            free,
            flags,
        }
    }

    /// Whether a mention finds a binding inside the body being settled.
    fn bound(&self, frame: &Frame, mention: Ref, in_params: bool, binds_arguments: bool) -> bool {
        let atom = mention.atom;
        let slot = self
            .table
            .get(atom.index() as usize)
            .copied()
            .unwrap_or_default();
        let known = slot.stamp == self.stamp;
        if known {
            // A parameter, or a `var` for a body mention, is checked first, one test of the marks.
            let marks = if in_params { PARAM } else { PARAM | VAR };
            if slot.marks & marks != 0 && frame.kind != FrameKind::Top {
                return true;
            }
            // A lexical declaration in a scope the mention is inside. A default value does not see
            // the body's own top level.
            let scope = self.scopes[mention.scope as usize].open;
            let mut link = slot.lexical;
            while link != 0 {
                let decl = self.decls[frame.decls_from as usize + link as usize - 1];
                let holder = self.scopes[decl.scope as usize];
                if holder.open <= scope
                    && scope < holder.close
                    && !(in_params && decl.scope == frame.scope)
                {
                    return true;
                }
                link = self.chain[link as usize - 1];
            }
        }
        (atom == frame.own_name && atom != Atom::EMPTY)
            || (atom == Atom::ARGUMENTS && binds_arguments)
            // A function's own `this`, `new.target`, home object and self, which arrows leave to
            // their function.
            || (atom.is_implicit() && (frame.kind == FrameKind::Field || (frame.kind == FrameKind::Function && !frame.arrow)))
    }

    /// The early errors of the body being settled, from the declarations in the table.
    fn early_errors(&self, frame: &Frame, interner: &Interner, errors: &mut Errors) {
        let decls_from = frame.decls_from as usize;
        let word = |atom: Atom| interner.resolve(atom).to_string();
        for at in 0..self.decls.len() - decls_from {
            let decl = self.decls[decls_from + at];
            if decl.kind == BindingKind::Param {
                continue;
            }
            if decl.kind.is_lexical() {
                // Another lexical declaration of the name before this one, in the same scope.
                let mut link = self.chain[at];
                while link != 0 {
                    let previous = self.decls[decls_from + link as usize - 1];
                    if previous.scope == decl.scope {
                        let both_functions = previous.kind == BindingKind::BlockFunction
                            && decl.kind == BindingKind::BlockFunction;
                        // Two plain function declarations in one block are allowed by Annex B,
                        // unless the code is strict.
                        if !both_functions || self.scopes[decl.scope as usize].strict {
                            errors.push(
                                decl.span,
                                Message::VarRedeclaration.format(&[&word(decl.atom)]),
                            );
                        }
                        break;
                    }
                    link = self.chain[link as usize - 1];
                }
                // A parameter and a lexical name of the body's top level.
                if decl.scope == frame.scope
                    && self.table[decl.atom.index() as usize].marks & PARAM != 0
                {
                    errors.push(
                        decl.span,
                        Message::VarRedeclaration.format(&[&word(decl.atom)]),
                    );
                }
                continue;
            }
            // A `var` against every lexical name of every scope it passes on its way out to the
            // body's own. Annex B lets it redeclare a simple `catch` parameter, and only that.
            let slot = self.table[decl.atom.index() as usize];
            if slot.lexical == 0 {
                continue;
            }
            let mut scope = decl.scope;
            'out: loop {
                let mut link = slot.lexical;
                while link != 0 {
                    let lexical = self.decls[decls_from + link as usize - 1];
                    if lexical.scope == scope && lexical.kind != BindingKind::CatchParam {
                        // The later of two own declarations is refused.
                        let later = lexical.span.start > decl.span.start;
                        let at = if scope == frame.scope && later {
                            lexical.span
                        } else {
                            decl.span
                        };
                        errors.push(at, Message::VarRedeclaration.format(&[&word(decl.atom)]));
                        break 'out;
                    }
                    link = self.chain[link as usize - 1];
                }
                if scope == frame.scope {
                    break;
                }
                scope = self.scopes[scope as usize].parent;
            }
        }
    }

    /// The table's slot for `atom`, fresh for the body being settled.
    fn slot(&mut self, atom: Atom) -> &mut Slot {
        let at = atom.index() as usize;
        if at >= self.table.len() {
            self.table.resize(at + 1, Slot::default());
        }
        let slot = &mut self.table[at];
        if slot.stamp != self.stamp {
            *slot = Slot {
                stamp: self.stamp,
                lexical: 0,
                marks: 0,
            };
        }
        slot
    }

    /// Whether the top level declares `atom`, to check a module's `export { a }`.
    pub(crate) fn declares_at_top(&self, atom: Atom) -> bool {
        self.decls
            .iter()
            .any(|decl| decl.atom == atom && (decl.scope == 0 || decl.kind == BindingKind::Var))
    }
}

impl std::fmt::Debug for Resolver {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Resolver")
            .field("frames", &self.frames.len())
            .field("scopes", &self.scopes.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use crate::ast::{FuncFlags, Node};
    use crate::atom::Interner;
    use crate::parse_script;

    /// The names `outer`'s nested functions capture, for a body inside it.
    fn captured_by_outer(body: &str) -> (Vec<String>, crate::ast::Ast, Interner) {
        let mut interner = Interner::new();
        let source = format!("function outer(x) {{ {body} }}");
        let parsed = parse_script(source.as_bytes(), &mut interner);
        assert!(
            parsed.errors.is_empty(),
            "{body}: {:?}",
            parsed
                .errors
                .all()
                .first()
                .map(|e| e.display(source.as_bytes()).to_string())
        );
        let Node::Program(list) = parsed.ast.node(parsed.ast.root()) else {
            panic!()
        };
        let Node::Function(outer) = parsed.ast.node(parsed.ast.list(list)[0]) else {
            panic!()
        };
        let names = parsed
            .ast
            .names(parsed.ast.func(outer).captured)
            .iter()
            .map(|&atom| interner.resolve(atom).to_string())
            .collect();
        (names, parsed.ast, interner)
    }

    #[test]
    fn free_names_stop_at_their_binding_but_transitive_captures_survive() {
        let cases = [
            ("return function(x) { return x }", false),
            ("return function() { return x; var x }", false),
            ("return function() { let x; return () => x }", false),
            ("return function(x) { return () => () => x }", false),
            ("return function() { return () => () => x }", true),
            ("return function() { { let x; return () => x } }", false),
            (
                "return function() { { let x; (() => x)(); } return () => x }",
                true,
            ),
            (
                "return function() { try {} catch (x) { return () => x } }",
                false,
            ),
            (
                "return function() { for (let x = 0; x < 2; ++x) (() => x)(); }",
                false,
            ),
            (
                "return function() { for (const x of []) (() => x)(); }",
                false,
            ),
            (
                "return function() { switch (0) { case 0: let x; return () => x; } }",
                false,
            ),
            (
                "return function() { switch (x) { case 0: let x; return () => x; } }",
                true,
            ),
            ("return function(a = () => x) { var x; return a }", true),
            (
                "return function(a = () => x) { function x() {} return a }",
                true,
            ),
            ("return function(x, a = () => x) { var x; return a }", false),
            (
                "return function({x = 1}, ...rest) { return () => x }",
                false,
            ),
            ("return function({a = x}) { return () => a }", true),
            ("return function({[x]: a}) { return () => a }", true),
            ("return function x() { return () => x }", false),
            ("function x() { return x } return x", true),
            ("return {x() { return x }}", true),
            ("return class { field = x; static value = () => x }", true),
            ("{ let x; return () => x }", true),
            // An arrow's head is its own, however it was first parsed.
            ("return (x) => () => x", false),
            ("return (a, b = () => x) => b", true),
            ("return (x, b = () => x) => b", false),
            ("return async (a = () => x) => a", true),
            // The right side of a `for…of` is outside the loop's binding.
            ("for (let y of (() => x)()) {}", true),
            ("for (let x of []) (() => x)();", true),
        ];
        for (body, expected) in cases {
            let (names, ..) = captured_by_outer(body);
            assert_eq!(
                names.iter().any(|name| name == "x"),
                expected,
                "{body}: {names:?}"
            );
        }
    }

    #[test]
    fn arguments_is_known_where_it_is_needed() {
        let mut interner = Interner::new();
        let parsed = parse_script(
            b"function outer(a) { return function inner(arguments) { return () => arguments } }",
            &mut interner,
        );
        assert!(parsed.errors.is_empty());
        let flags: Vec<FuncFlags> = (0..parsed.ast.func_count() as u32)
            .map(|at| parsed.ast.func(crate::ast::FuncId::from_index(at)).flags)
            .collect();
        // The arrow names it, and `inner` both declares it and passes it its own.
        assert!(
            flags
                .iter()
                .all(|f| f.contains(FuncFlags::USES_ARGUMENTS) || !f.contains(FuncFlags::ARROW))
        );
        let arrows = flags
            .iter()
            .filter(|f| f.contains(FuncFlags::ARROW) && f.contains(FuncFlags::USES_ARGUMENTS))
            .count();
        assert_eq!(arrows, 1);
    }

    #[test]
    fn a_program_knows_every_name_written_in_it() {
        let mut interner = Interner::new();
        let source = b"function outer(p) { function kept() {} a = 1; b += 1; c++; --d;
            [e, ...f] = g; ({ h, i: j, k = 1, ...l } = m); for (n in o) {} for (q of r) {} var s, t = 1;
            function inner() { u = 2; return () => { v = 3 } } read(kept, w); let x = 1; const y = 2; }";
        let parsed = parse_script(source, &mut interner);
        assert!(parsed.errors.is_empty());
        let mut written: Vec<String> = parsed
            .ast
            .assigned()
            .iter()
            .map(|&atom| interner.resolve(atom).to_string())
            .collect();
        written.sort();
        let expected = [
            "a", "b", "c", "d", "e", "f", "h", "j", "k", "l", "n", "q", "s", "t", "u", "v",
        ];
        assert_eq!(written, expected);
    }

    #[test]
    fn eval_reaches_up_and_marks_its_own() {
        let mut interner = Interner::new();
        let parsed = parse_script(
            b"function a() { function b() { eval('x') } } function c() { with (o) {} } function d() {}",
            &mut interner,
        );
        assert!(parsed.errors.is_empty());
        let by_name = |name: &str| {
            let atom = interner
                .lookup(crate::text::TextRef::Latin1(name.as_bytes()))
                .expect("a name");
            (0..parsed.ast.func_count() as u32)
                .map(|at| parsed.ast.func(crate::ast::FuncId::from_index(at)))
                .find(|f| f.name == atom)
                .expect("a function")
                .flags
        };
        assert!(by_name("b").contains(FuncFlags::USES_DIRECT_EVAL.union(FuncFlags::ENCLOSES_EVAL)));
        assert!(
            by_name("a").contains(FuncFlags::ENCLOSES_EVAL)
                && !by_name("a").contains(FuncFlags::USES_DIRECT_EVAL)
        );
        assert!(by_name("c").contains(FuncFlags::USES_DIRECT_EVAL));
        assert!(
            !by_name("d").intersects(FuncFlags::USES_DIRECT_EVAL.union(FuncFlags::ENCLOSES_EVAL))
        );
        assert!(parsed.ast.top().flags.contains(FuncFlags::ENCLOSES_EVAL));
        assert!(!parsed.ast.top().flags.contains(FuncFlags::USES_DIRECT_EVAL));
    }

    #[test]
    fn this_is_a_name_an_arrow_takes_from_its_function() {
        let captured_of = |source: &str| {
            let (names, ..) = captured_by_outer(source);
            names
        };
        // An arrow's `this` is its function's at any depth, so the binding is captured.
        assert!(
            captured_of("return () => () => this")
                .iter()
                .any(|i: &String| i == "this")
        );
        // An arrow's head is its own, however it was first parsed.
        assert!(
            captured_of("return (a = this) => a")
                .iter()
                .any(|i: &String| i == "this")
        );
        // A function's own `this` is not captured, nor is a nested function's.
        assert!(
            !captured_of("return this")
                .iter()
                .any(|i: &String| i == "this")
        );
        assert!(
            !captured_of("return function () { return () => this }")
                .iter()
                .any(|i: &String| i == "this")
        );
        // A method's arrow takes the method's home object and `this`, not the enclosing function's.
        let names = captured_of("return { m() { return () => super.x } }");
        assert!(names.is_empty(), "the method binds them: {names:?}");
        let names = captured_of("return () => new.target");
        assert!(
            names.iter().any(|i: &String| i == "new.target"),
            "{names:?}"
        );
    }
}
