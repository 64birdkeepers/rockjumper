// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The parser's state and the parts of the grammar all others share.

use rustc_hash::FxHashSet;

use crate::ast::{Ast, FuncFlags, Node, NodeId};
use crate::atom::{Atom, Interner};
use crate::error::Errors;
use crate::lex::{Checkpoint, Lexer, Literal};
use crate::message::Message;
use crate::token::{Kind, Span, Token, TokenFlags};

/// Whether the source is a script or a module.
///
/// A module is always strict, its top level is not the global scope, `await` is a keyword in it,
/// and `<!--` is a syntax error there, not a comment.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum SourceKind {
    /// A classic script, sloppy unless it says otherwise, where `var` reaches the global object.
    #[default]
    Script,
    /// An ES module, always strict, with `import`, `export` and top-level `await`.
    Module,
    /// A REPL console script, a classic script that allows top-level `await`.
    Repl,
}

/// The most arguments a call may pass, the receiver included.
pub(crate) const MAX_ARGUMENTS: usize = (1 << 16) - 10;

/// The result of a parse.
#[derive(Debug)]
#[non_exhaustive]
pub struct Parsed {
    /// The tree and every function's scope analysis, present even after errors.
    pub ast: Ast,
    /// The errors in the order they were found.
    pub errors: Errors,
}

impl Parsed {
    /// Whether the program is valid.
    #[must_use]
    pub fn is_ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// The grammar parameters and a few other facts about the position of a production.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct Ctx(pub(super) u32);

impl Ctx {
    /// Strict mode.
    pub const STRICT: Self = Self(1 << 0);
    /// The `[Yield]` parameter, inside a generator, where `yield` is an operator, not a name.
    pub(crate) const YIELD: Self = Self(1 << 1);
    /// The `[Await]` parameter, inside an async function or a module, where `await` is an operator.
    pub(crate) const AWAIT: Self = Self(1 << 2);
    /// The `[In]` parameter, off inside a `for` head so `in` can end it.
    pub(crate) const ALLOW_IN: Self = Self(1 << 3);
    /// The `[Return]` parameter, inside a function body.
    pub(crate) const ALLOW_RETURN: Self = Self(1 << 4);
    /// Inside a loop, where `continue` and an unlabeled `break` are allowed.
    pub(crate) const ITERATION: Self = Self(1 << 5);
    /// Inside a `switch`, where an unlabeled `break` is allowed.
    pub(crate) const SWITCH: Self = Self(1 << 6);
    /// `super.x` is allowed, inside a method or a class field initializer.
    pub const SUPER_PROPERTY: Self = Self(1 << 7);
    /// `super()` is allowed, inside a derived class's constructor.
    pub const SUPER_CALL: Self = Self(1 << 8);
    /// `new.target` is allowed, anywhere inside a non-arrow function.
    pub const NEW_TARGET: Self = Self(1 << 9);
    /// Inside a class body, where `#x` may be referenced.
    pub(crate) const CLASS_BODY: Self = Self(1 << 10);
    /// Inside a class field initializer or a static block, where `arguments` is banned.
    pub const CLASS_FIELD: Self = Self(1 << 11);
    /// Parsing module code, which changes what the top level means.
    pub(crate) const MODULE: Self = Self(1 << 12);
    /// The top level of a module, the only place for `import` and `export` declarations.
    ///
    /// Unlike [`Ctx::MODULE`], which stays set everywhere in the file.
    pub(crate) const MODULE_TOP: Self = Self(1 << 17);
    /// Directly at a script's top level, where a `using` declaration is not allowed.
    pub(crate) const SCRIPT_TOP: Self = Self(1 << 18);
    /// Inside a function body, where `arguments` has a meaning.
    pub const FUNCTION: Self = Self(1 << 13);
    /// Directly inside `export default`, where a function or class may be unnamed.
    pub(crate) const DEFAULT: Self = Self(1 << 14);
    /// Inside a `static { }` block, where `await` is neither an operator nor a name.
    pub(crate) const STATIC_BLOCK: Self = Self(1 << 15);
    /// The body of a direct `eval` in a parameter's default value.
    ///
    /// It may not declare `arguments`, since the function's own `arguments` binding sits between it
    /// and the variable environment a `var` of that name would go to.
    pub const IN_PARAMETERS: Self = Self(1 << 16);

    /// Whether every flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn has(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn any(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// This set with `other` added.
    #[inline]
    #[must_use]
    pub const fn with(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// This set with `other` removed.
    #[inline]
    #[must_use]
    pub(crate) const fn without(self, other: Self) -> Self {
        Self(self.0 & !other.0)
    }

    /// This set with `other` added or removed, as `on` says.
    #[inline]
    #[must_use]
    pub const fn set(self, other: Self, on: bool) -> Self {
        if on {
            self.with(other)
        } else {
            self.without(other)
        }
    }

    /// The flags in both sets.
    #[inline]
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// The empty set.
    #[inline]
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// The flags as bits, for a record that keeps them ([`Func::ctx`]).
    ///
    /// [`Func::ctx`]: crate::ast::Func::ctx
    #[inline]
    #[must_use]
    pub(crate) const fn bits(self) -> u32 {
        self.0
    }

    /// The flags from [`Ctx::bits`].
    #[inline]
    #[must_use]
    pub(crate) const fn from_bits(bits: u32) -> Self {
        Self(bits)
    }
}

/// An error that applies to only one reading of a cover grammar.
///
/// Held until the parser knows whether it read an expression or a pattern.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Pending {
    /// `{a = 1}` or `(a = 1)` as a target, valid only in a pattern.
    pub(super) shorthand_init: Span,
}

/// How a private name has been used in one class body.
///
/// A name may appear twice only as a getter and a setter of the same staticness, so a count is
/// not enough.
#[derive(Clone, Copy, Default, Debug)]
pub(super) struct PrivateUses {
    /// Whether a getter declared it, and whether that getter was static.
    pub(super) getter: Option<bool>,
    /// Whether a setter declared it, and whether that setter was static.
    pub(super) setter: Option<bool>,
    /// Whether anything else declared it, a field, a method or a static block's name.
    pub(super) other: bool,
}

impl Pending {
    /// Whether nothing is outstanding.
    pub(super) fn is_clear(self) -> bool {
        self.shorthand_init.is_empty()
    }

    /// Settles the notes inside `region`, which turned out to be a pattern.
    pub(super) fn settle(&mut self, region: Span) {
        if self.shorthand_init.start >= region.start && self.shorthand_init.end <= region.end {
            self.shorthand_init = Span::default();
        }
    }
}

/// What a label is on, which decides whether `continue` may name it.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum LabelOn {
    Loop,
    Breakable,
    Plain,
}

/// A parser of one source, set up before [`Parser::parse`] reads it.
pub struct Parser<'a> {
    pub(super) lexer: Lexer<'a>,
    /// The current token, [`Kind::Eof`] forever at the end.
    pub(super) cur: Token,
    /// Where [`Parser::cur`] was scanned from, so a rewind can read it again.
    pub(super) cur_mark: Checkpoint,
    /// Where the last arrow function ended, since nothing right after one can call it.
    pub(super) arrow_end: u32,
    /// Where the current assignment expression started, where an arrow head may stand.
    pub(super) arrow_head: u32,
    /// The previous token's span, where a construct's span ends.
    pub(super) prev: Span,
    pub(super) ast: Ast,
    pub(super) ctx: Ctx,
    pub(super) kind: SourceKind,
    /// Cover grammar errors waiting for the token that decides them.
    pub(super) pending: Pending,
    /// Array and object literals whose `...` was followed by a comma.
    pub(super) rest_then_comma: FxHashSet<NodeId>,
    /// The first comma after a spread in the last argument list.
    pub(super) spread_comma: Span,
    /// The last token of a spread's default in that list, refused in a rest parameter.
    pub(super) spread_default: Span,
    /// Where the most recent `yield` was written, outside nested functions.
    ///
    /// An arrow's parameters may not contain one.
    pub(super) yield_seen: Span,
    /// The same for `await`.
    pub(super) await_seen: Span,
    /// Where `await` was last read as a name, refused in an async arrow head.
    pub(super) await_name_seen: Span,
    /// Object literals naming `__proto__` twice, an error unless they become patterns.
    pub(super) duplicate_proto: rustc_hash::FxHashMap<NodeId, Span>,
    /// The private name references of the open class bodies, resolved when a body closes.
    pub(super) private_refs: Vec<(Atom, Span)>,
    /// Each open class body's start in `private_refs` and what it declares.
    pub(super) private_stack: Vec<(usize, rustc_hash::FxHashMap<Atom, PrivateUses>)>,
    /// What the class's field initializers capture ([`Class::implicit`]).
    ///
    /// [`Class::implicit`]: crate::ast::Class::implicit
    pub(super) class_implicit: crate::ast::FieldImplicit,
    /// The private names a direct `eval` inherited from its class.
    pub(super) outer_privates: FxHashSet<Atom>,
    /// The labels a `break` or `continue` could name here, and what each is on.
    pub(super) labels: Vec<(Atom, LabelOn)>,
    /// The same labels as a set, so a redeclaration is found however many are open.
    pub(super) label_set: FxHashSet<Atom>,
    /// Whether an `IdentifierName` is being read, where an escaped reserved word is allowed.
    pub(super) in_identifier_name: bool,
    /// Whether the parser is inside a parameter list, where `yield` and `await` are refused.
    pub(super) in_params: bool,
    /// The recursion depth, so a pathological input is reported instead of crashing.
    pub(super) depth: u32,
    /// Where the stack ends, read once per parse ([`StackFloor`]).
    pub(super) floor: StackFloor,
    /// [`nesting_limit`], read once per parse.
    pub(super) limit: u32,
    /// The scope analysis, told what is declared and mentioned ([`scope`]).
    ///
    /// [`scope`]: crate::scope
    pub(super) resolver: crate::scope::Resolver,
    /// One stack for the children of every list being collected.
    pub(super) list: Vec<NodeId>,
    /// The same for the names a pattern binds, while they are checked.
    pub(super) names: Vec<(Atom, Span)>,
    /// The same for a dropped body's free names, while its arenas are truncated.
    pub(super) atoms: Vec<Atom>,
    /// Whether bodies not likely called at once are dropped ([`Parser::finish_function`]).
    pub(super) lazy: bool,
    /// For `new Function`'s text, where its parameter list ends.
    pub(super) params_close: u32,
    /// For a host's function body, where it ends and the wrapper's text begins
    /// ([`Parser::wrapped_body`]).
    pub(super) body_close: u32,
    /// The next function is likely called at once, so its body is kept.
    pub(super) likely_called: bool,
    /// Inside a body being dropped, so functions in it are dropped too.
    pub(super) dropping: bool,
    /// Where the token after the last `(` started, where a likely-called arrow head starts.
    pub(super) paren_open_at: u32,
    /// Where the function parsed again for its first call starts ([`parse_function_again`]).
    pub(super) root_start: u32,
    /// While a function is parsed again, the records of the functions dropped the first time.
    pub(super) skipping: Option<&'a crate::ast::Skips>,
    /// The next record, and one past the last of the function being parsed again.
    pub(super) skip_at: u32,
    pub(super) skip_end: u32,
    /// How many enclosing constructs could still become patterns.
    pub(super) cover_depth: u32,
}

thread_local! {
    /// The bytes a tree parsed on this thread may grow to, zero for no limit
    /// ([`set_tree_allowance`]).
    static TREE_ALLOWANCE: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How much the tree being parsed has grown ([`charge_tree`]), or [`NOT_PARSING`] outside a
    /// parse, where arenas grow uncounted.
    static TREE_GROWN: std::cell::Cell<usize> = const { std::cell::Cell::new(NOT_PARSING) };
    /// The lowest machine stack address the engine may use, zero for none.
    static STACK_FLOOR: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    /// How much stack was above the floor when it was set, which sizes [`nesting_limit_here`].
    static STACK_ROOM: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// How the host finds the lowest usable address of the calling thread's stack.
static THREAD_FLOOR: std::sync::OnceLock<fn(usize) -> usize> = std::sync::OnceLock::new();

/// Tells how to find the lowest usable address of the calling thread's stack, once per process.
///
/// Work on a thread without a floor, such as a parse a host runs without an engine, then sets one
/// for its duration ([`ArmedFloor`]), so recursion ends in an error, never in the guard page. The
/// host answers the platform question, this crate asks none.
pub fn set_thread_floor(find: fn(usize) -> usize) {
    // A second host's answer is the same, so the first stands.
    THREAD_FLOOR.get_or_init(|| find);
}

/// A stack floor set for some work on a thread without one, removed afterwards.
#[must_use]
#[derive(Debug)]
pub struct ArmedFloor(bool);

impl ArmedFloor {
    /// Sets this thread's floor if none is set, as [`set_thread_floor`] was told.
    pub fn when_unset() -> Self {
        if StackFloor::now().is_set() {
            return Self(false);
        }
        let Some(find) = THREAD_FLOOR.get() else {
            return Self(false);
        };
        set_stack_floor(find(stack_here()));
        Self(true)
    }
}

impl Drop for ArmedFloor {
    fn drop(&mut self) {
        if self.0 {
            set_stack_floor(0);
        }
    }
}

/// The stack per nesting level, above the kilobyte the costliest construct takes.
const BYTES_A_LEVEL: usize = 1024;

/// Roughly where the stack is now. Lower is deeper on every supported machine.
#[must_use]
#[inline]
pub fn stack_here() -> usize {
    let probe = 0u8;
    std::ptr::addr_of!(probe) as usize
}

/// Sets the lowest stack address recursion may reach on this thread, zero for none.
///
/// The room above it from here sets the allowed nesting ([`nesting_limit_here`]).
pub fn set_stack_floor(address: usize) {
    STACK_FLOOR.with(|floor| floor.set(address));
    let room = if address == 0 {
        0
    } else {
        stack_here().saturating_sub(address)
    };
    STACK_ROOM.with(|held| held.set(room));
}

/// Whether there is still stack to recurse into.
#[must_use]
#[inline]
pub fn stack_left() -> bool {
    StackFloor::now().left()
}

/// This thread's floor, read once for a walk that checks it at every level.
#[derive(Clone, Copy, Debug)]
pub struct StackFloor(pub(super) usize);

impl StackFloor {
    /// The floor as currently set.
    #[must_use]
    pub fn now() -> Self {
        Self(STACK_FLOOR.with(std::cell::Cell::get))
    }

    /// Whether there is still stack to recurse into above it.
    #[must_use]
    #[inline]
    pub fn left(self) -> bool {
        self.0 == 0 || stack_here() > self.0
    }

    /// Whether a floor is set, so the stack itself limits recursion.
    #[must_use]
    #[inline]
    pub fn is_set(self) -> bool {
        self.0 != 0
    }
}

/// How deeply constructs may nest, in grammar levels.
///
/// Recursive descent uses the machine stack, so a host with a smaller stack lowers it
/// ([`set_nesting_limit`]).
pub(super) static NESTING_LIMIT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(8000);

/// How deeply constructs may nest before the parser reports a syntax error.
#[must_use]
pub fn nesting_limit() -> u32 {
    NESTING_LIMIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// How deeply constructs may nest on this thread, one level per kilobyte of the room its floor
/// was set with, and never fewer than [`nesting_limit`].
///
/// By the room given, not the room left, so the parser and compiler of one run, and two runs with
/// one budget, count alike.
#[must_use]
pub fn nesting_limit_here() -> u32 {
    let room = STACK_ROOM.with(std::cell::Cell::get) / BYTES_A_LEVEL;
    nesting_limit().max(u32::try_from(room).unwrap_or(u32::MAX))
}

/// Sets [`nesting_limit`], for a host with a stack smaller than eight megabytes.
///
/// The default, 8000, fits an eight-megabyte stack. The limit scales with the stack.
pub fn set_nesting_limit(levels: u32) {
    NESTING_LIMIT.store(levels.max(1), std::sync::atomic::Ordering::Relaxed);
}

impl std::fmt::Debug for Parser<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Parser")
            .field("cur", &self.cur)
            .field("nodes", &self.ast.len())
            .finish()
    }
}

/// Sets how many bytes a tree parsed on this thread may grow to, zero for no limit.
///
/// A host's memory budget covers the compile too. Past it the parse is abandoned, as
/// [`Errors::was_exhausted`] reports, instead of building a tree many times the source.
pub fn set_tree_allowance(bytes: usize) {
    TREE_ALLOWANCE.with(|held| held.set(bytes));
}

/// What a parse past its allowance unwinds with, caught where it started ([`bounded`]).
struct Exhausted;

/// [`TREE_GROWN`] while no parse runs on the thread.
const NOT_PARSING: usize = usize::MAX;

/// Counts `bytes` a tree arena took, abandoning the parse past the allowance.
///
/// Called when an arena grows, once per chunk, not per node.
pub(crate) fn charge_tree(bytes: usize) {
    let grown = TREE_GROWN.with(|held| {
        let before = held.get();
        if before == NOT_PARSING {
            return 0;
        }
        let grown = before.saturating_add(bytes).min(NOT_PARSING - 1);
        held.set(grown);
        grown
    });
    let allowance = TREE_ALLOWANCE.with(std::cell::Cell::get);
    if allowance != 0 && grown > allowance {
        // No panic hook runs for this, as it is no failure of the parser.
        std::panic::resume_unwind(Box::new(Exhausted));
    }
}

/// Runs a parse with its tree's growth counted from zero. A tree past the allowance returns
/// [`Errors::was_exhausted`] without a tree.
fn bounded(parse: impl FnOnce() -> Parsed) -> Parsed {
    let before = TREE_GROWN.with(|held| held.replace(0));
    let parsed = std::panic::catch_unwind(std::panic::AssertUnwindSafe(parse));
    TREE_GROWN.with(|held| held.set(before));
    match parsed {
        Ok(parsed) => parsed,
        Err(payload) if payload.is::<Exhausted>() => Parsed {
            ast: Ast::new(),
            errors: Errors::exhausted(),
        },
        Err(payload) => std::panic::resume_unwind(payload),
    }
}

/// Parses a script.
///
/// Never fails. A program with errors still produces a tree, with the broken parts missing.
/// [`Parsed::errors`] says whether an engine should run it.
pub fn parse_script(source: &[u8], interner: &mut Interner) -> Parsed {
    Parser::new(source, interner, SourceKind::Script).parse()
}

/// Parses a direct `eval`'s body, which inherits some of its caller's permissions.
///
/// `lazy` drops the bodies of functions not likely called at once ([`Parser::lazy`]).
#[must_use]
pub fn parse_direct_eval(
    source: &[u8],
    interner: &mut Interner,
    allowed: Ctx,
    privates: &[String],
    lazy: bool,
) -> Parsed {
    let mut parser = Parser::new(source, interner, SourceKind::Script).lazy(lazy);
    // The private names the caller can see, which a direct `eval` inherits.
    for name in privates {
        let atom = parser.lexer.interner_mut().intern(name);
        parser.outer_privates.insert(atom);
    }
    // `super()` included, so a direct `eval` in a derived constructor may call it.
    let inherited = Ctx::SUPER_PROPERTY
        .with(Ctx::SUPER_CALL)
        .with(Ctx::NEW_TARGET)
        .with(Ctx::CLASS_BODY)
        .with(Ctx::FUNCTION)
        .with(Ctx::STRICT)
        .with(Ctx::CLASS_FIELD)
        .with(Ctx::IN_PARAMETERS);
    parser.ctx = parser.ctx.with(allowed.intersection(inherited));
    parser.parse()
}

/// Parses a module, which is always strict and has `await` as a keyword throughout.
pub fn parse_module(source: &[u8], interner: &mut Interner) -> Parsed {
    Parser::new(source, interner, SourceKind::Module).parse()
}

/// What parsing one function's text again needs, kept from the first parse.
#[derive(Clone, Copy, Debug)]
pub struct Again {
    /// Where the function's text is in the program.
    pub span: Span,
    /// Where its parameter list starts.
    pub params_start: u32,
    /// Its name, empty for an anonymous function.
    pub name: Atom,
    /// Where its name was written.
    pub name_span: Span,
    /// The kind of function, as [`FuncFlags`] says.
    pub flags: FuncFlags,
    /// The grammar parameters it was parsed under, as bits.
    pub ctx: u32,
    /// Its record in the program's [`Skips`], `u32::MAX` for none.
    ///
    /// [`Skips`]: crate::ast::Skips
    pub skip: u32,
}

impl Again {
    /// What parsing a dropped function needs, from its record at `index`.
    #[must_use]
    pub fn of_skip(skip: &crate::ast::Skip, index: u32) -> Self {
        Self {
            span: skip.span,
            params_start: skip.params_start,
            name: skip.name,
            name_span: skip.name_span,
            flags: skip.flags.intersection(Self::KIND),
            ctx: skip.ctx,
            skip: index,
        }
    }

    /// The flags a second parse keeps, the kind of function.
    pub(super) const KIND: FuncFlags = FuncFlags::ASYNC
        .union(FuncFlags::GENERATOR)
        .union(FuncFlags::ARROW)
        .union(FuncFlags::METHOD)
        .union(FuncFlags::GETTER)
        .union(FuncFlags::SETTER)
        .union(FuncFlags::CONSTRUCTOR)
        .union(FuncFlags::DECLARATION);

    /// What a function's record keeps for parsing it again.
    #[must_use]
    pub fn of(func: &crate::ast::Func) -> Self {
        let kind = FuncFlags::ASYNC
            .union(FuncFlags::GENERATOR)
            .union(FuncFlags::ARROW)
            .union(FuncFlags::METHOD)
            .union(FuncFlags::GETTER)
            .union(FuncFlags::SETTER)
            .union(FuncFlags::CONSTRUCTOR)
            .union(FuncFlags::DECLARATION);
        Self {
            span: func.span,
            params_start: func.params_span.start,
            name: func.name,
            name_span: func.name_span,
            flags: func.flags.intersection(kind),
            ctx: func.ctx,
            skip: func.skip,
        }
    }
}

/// Parses one function's text again for its first call.
pub fn parse_function_again(
    text: &[u8],
    again: &Again,
    module: bool,
    skips: &crate::ast::Skips,
    interner: &mut Interner,
) -> Parsed {
    bounded(move || {
        let base = again.span.start;
        let mut lexer = Lexer::new_at(text, base, interner).in_module(module);
        let arrow = again.flags.contains(FuncFlags::ARROW);
        if !arrow {
            let at = lexer.checkpoint_at(again.params_start);
            lexer.reset(at);
        }
        let kind = if module {
            SourceKind::Module
        } else {
            SourceKind::Script
        };
        let _armed = ArmedFloor::when_unset();
        let mut parser = Parser::with_lexer(lexer, kind);
        parser.ctx = Ctx::from_bits(again.ctx);
        parser.lazy = true;
        parser.root_start = base;
        // The functions inside it, which it skips, the run of records right after its own.
        if (again.skip as usize) < skips.records.len() {
            let own = skips.records[again.skip as usize];
            parser.skipping = Some(skips);
            parser.skip_at = again.skip + 1;
            parser.skip_end = again.skip + 1 + own.inside;
        }
        if parser.ctx.has(Ctx::STRICT) {
            parser.resolver.set_strict();
        }
        let root = if arrow {
            parser.parse_assignment()
        } else {
            parser.parse_function_tail(base, again.name, again.name_span, again.flags)
        };
        parser.ast.set_root(root);
        let (interner, errors) = parser.lexer.interner_and_errors();
        let top = parser.resolver.finish(&mut parser.ast, interner, errors);
        parser.ast.set_top(top);
        let errors = std::mem::take(&mut parser.lexer.errors);
        Parsed {
            ast: parser.ast,
            errors,
        }
    })
}

impl<'a> Parser<'a> {
    /// A parser over `source`.
    pub fn new(source: &'a [u8], interner: &'a mut Interner, kind: SourceKind) -> Self {
        let module = kind == SourceKind::Module;
        Self::with_lexer(Lexer::new(source, interner).in_module(module), kind)
    }

    /// A parser reading from `lexer`, from its current position.
    pub(super) fn with_lexer(mut lexer: Lexer<'a>, kind: SourceKind) -> Self {
        let module = kind == SourceKind::Module;
        let source_len = lexer.source().len();
        let start = lexer.checkpoint();
        let cur = lexer.next_token();
        let ctx = Ctx::default()
            .with(Ctx::ALLOW_IN)
            .set(Ctx::STRICT, module)
            .set(Ctx::MODULE, module)
            .set(Ctx::AWAIT, module || kind == SourceKind::Repl)
            .set(Ctx::MODULE_TOP, module)
            .set(Ctx::SCRIPT_TOP, !module);
        Self {
            lexer,
            cur,
            cur_mark: start,
            arrow_end: u32::MAX,
            arrow_head: u32::MAX,
            prev: Span::default(),
            ast: Ast::with_source_len(source_len),
            ctx,
            kind,
            pending: Pending::default(),
            rest_then_comma: FxHashSet::default(),
            spread_comma: Span::default(),
            spread_default: Span::default(),
            yield_seen: Span::default(),
            await_seen: Span::default(),
            await_name_seen: Span::default(),
            duplicate_proto: rustc_hash::FxHashMap::default(),
            private_refs: Vec::new(),
            private_stack: Vec::new(),
            class_implicit: crate::ast::FieldImplicit::default(),
            outer_privates: FxHashSet::default(),
            labels: Vec::new(),
            label_set: FxHashSet::default(),
            in_identifier_name: false,
            in_params: false,
            depth: 0,
            floor: StackFloor::now(),
            limit: nesting_limit_here(),
            cover_depth: 0,
            resolver: crate::scope::Resolver::new(module, module),
            list: Vec::with_capacity(256),
            names: Vec::new(),
            atoms: Vec::new(),
            lazy: false,
            params_close: u32::MAX,
            body_close: u32::MAX,
            likely_called: false,
            dropping: false,
            paren_open_at: u32::MAX,
            root_start: u32::MAX,
            skipping: None,
            skip_at: 0,
            skip_end: 0,
        }
    }

    /// Parses the whole program.
    #[must_use]
    pub fn parse(self) -> Parsed {
        bounded(move || self.parse_unbounded())
    }

    /// [`Parser::parse`] without an allowance.
    fn parse_unbounded(mut self) -> Parsed {
        let _armed = ArmedFloor::when_unset();
        (self.floor, self.limit) = (StackFloor::now(), nesting_limit_here());
        let clock = crate::stats::start();
        // The body of a direct `eval` may inherit strictness from its caller.
        if self.ctx.has(Ctx::STRICT) {
            self.resolver.set_strict();
        }
        let start = self.cur.span().start;
        let body = if self.kind == SourceKind::Module {
            self.parse_module_body()
        } else {
            self.parse_script_body()
        };
        let span = Span::new(start, self.prev.end);
        let root = self.ast.push(Node::Program(body), span);
        self.ast.set_root(root);

        let strict = self.ctx.has(Ctx::STRICT);
        self.ast.set_strict(strict);
        // `__proto__` errors no pattern withdrew are real.
        let pending: Vec<Span> = self.duplicate_proto.values().copied().collect();
        for span in pending {
            self.error(span, Message::DuplicateProto);
        }
        // The top level settles last, even on a broken tree.
        let (interner, errors) = self.lexer.interner_and_errors();
        let top = self.resolver.finish(&mut self.ast, interner, errors);
        self.ast.set_top(top);
        self.ast.set_assigned(self.resolver.take_assigned());
        if self.kind == SourceKind::Module && self.lexer.errors.is_empty() {
            self.check_module_names(body);
        }
        let errors = std::mem::take(&mut self.lexer.errors);
        crate::stats::stop(&crate::stats::PARSE, clock);
        // A body parsed again names nothing. The text it is part of was named on the first parse,
        // which this is.
        self.ast.set_source_url(self.lexer.source_url());
        self.ast
            .set_source_mapping_url(self.lexer.source_mapping_url());
        Parsed {
            ast: self.ast,
            errors,
        }
    }

    /// Drops every body not likely called at once as it closes, for lazy compilation.
    #[must_use]
    pub fn lazy(mut self, lazy: bool) -> Self {
        self.lazy = lazy;
        self
    }

    /// Parses the text `new Function` assembled, its parameter list ending at `params_close`.
    #[must_use]
    pub fn dynamic_function(mut self, params_close: u32) -> Self {
        self.params_close = params_close;
        self
    }

    /// Parses the function's body as V8 parses one a host gave alone, its input ending at
    /// `body_close`, where the function's closing text begins.
    ///
    /// A brace closing the function before that is an unexpected token, and an unclosed body meets
    /// the end of its input there, so neither reaches the closing text.
    #[must_use]
    pub fn wrapped_body(mut self, body_close: u32) -> Self {
        self.body_close = body_close;
        self
    }

    /// Where a list being collected starts on [`Parser::list`].
    #[inline]
    pub(super) fn list_mark(&self) -> usize {
        self.list.len()
    }

    /// Stores the children collected since `mark` as one list in the tree.
    #[inline]
    pub(super) fn finish_list(&mut self, mark: usize) -> crate::ast::NodeList {
        let list = self.ast.push_list(&self.list[mark..]);
        self.list.truncate(mark);
        list
    }

    /// Closes the innermost body and settles its scopes ([`Resolver::leave`]).
    ///
    /// [`Resolver::leave`]: crate::scope::Resolver::leave
    pub(super) fn settle_body(&mut self) -> crate::scope::Settled {
        let (interner, errors) = self.lexer.interner_and_errors();
        self.resolver.leave(&mut self.ast, interner, errors)
    }

    /// Declares every name a binding target introduces, as `kind`, at its first character.
    ///
    /// A `var` with a value is also recorded as written.
    pub(super) fn declare_pattern(&mut self, target: NodeId, kind: crate::scope::BindingKind) {
        let writes = kind == crate::scope::BindingKind::Var;
        if let Some(Node::Ident(atom)) = self.ast.get(target) {
            let span = self.ast.span(target);
            self.resolver
                .declare(atom, kind, Span::new(span.start, span.start + 1));
            if writes {
                self.resolver.assign(atom);
            }
            return;
        }
        let mut names = Vec::new();
        self.collect_bound_names(target, &mut names);
        for (atom, span) in names {
            self.resolver
                .declare(atom, kind, Span::new(span.start, span.start + 1));
            if writes {
                self.resolver.assign(atom);
            }
        }
    }

    /// Declares a function declaration's name where it was written.
    pub(super) fn declare_function(&mut self, id: NodeId) {
        use crate::scope::{BindingKind, ScopeKind};
        let Some(Node::Function(func)) = self.ast.get(id) else {
            return;
        };
        let shape = self.ast.func(func);
        let (name, span, flags) = (
            shape.name,
            Span::new(shape.span.start, shape.span.start + 1),
            shape.flags,
        );
        let kind = match self.resolver.scope_kind() {
            ScopeKind::Script | ScopeKind::Function | ScopeKind::ClassField => BindingKind::Var,
            ScopeKind::Module => BindingKind::ModuleFunction,
            ScopeKind::Block | ScopeKind::Catch | ScopeKind::Class => {
                if flags.intersects(FuncFlags::GENERATOR.union(FuncFlags::ASYNC)) {
                    BindingKind::BlockSuspendable
                } else {
                    BindingKind::BlockFunction
                }
            }
        };
        self.resolver.declare(name, kind, span);
    }

    /// Whether the current token is of this kind.
    #[inline]
    pub(super) fn at(&self, kind: Kind) -> bool {
        self.cur.kind() == kind
    }

    /// Whether the current token is an identifier spelled exactly this way, unescaped.
    ///
    /// A contextual keyword written with an escape is always a name, so `async` and `async`
    /// differ.
    #[inline]
    pub(super) fn at_contextual(&self, atom: Atom) -> bool {
        self.cur.kind() == Kind::Ident && !self.cur.escaped() && self.cur_atom() == atom
    }

    /// Moves to the next token and returns the previous one.
    pub(super) fn bump(&mut self) -> Token {
        let was = self.cur;
        if was.escaped() && was.kind().is_reserved_word() && !self.in_identifier_name {
            self.escaped_keyword(was);
        }
        self.prev = was.span();
        self.cur_mark = self.lexer.checkpoint();
        self.cur = self.lexer.next_token();
        was
    }

    /// Reports a keyword written with an escape where that is not allowed.
    #[cold]
    #[inline(never)]
    pub(super) fn escaped_keyword(&mut self, was: Token) {
        self.error(was.span(), Message::InvalidEscapedReservedWord);
    }

    /// The current token's atom, for a name, a private name or a keyword.
    #[inline]
    pub(super) fn cur_atom(&self) -> Atom {
        self.lexer.atom()
    }

    /// The current token's numeric value.
    #[inline]
    pub(super) fn cur_number(&self) -> f64 {
        self.lexer.number()
    }

    /// The current token's base, for a bigint.
    #[inline]
    pub(super) fn cur_radix(&self) -> u8 {
        self.lexer.radix()
    }

    /// Puts a rescanned token in place of the current one and takes its value again.
    pub(super) fn replace_current(&mut self, token: Token) {
        self.cur_mark = self.lexer.checkpoint_at(token.span().start);
        self.cur = token;
    }

    /// Records a statement of the list at `list`, dropping a large dropped list early.
    #[inline]
    pub(super) fn statement_read(&mut self, list: crate::ast::AstMark) {
        if self.dropping && self.ast.grown_since(list) > 4096 {
            self.forget_after(list);
        }
        self.resolver.statement_done();
    }

    /// Stores a literal's text in the tree, nothing in a dropped body.
    pub(super) fn push_literal(&mut self, literal: &Literal) -> crate::ast::StrId {
        if self.dropping {
            return self.ast.push_str(crate::text::TextRef::Latin1(&[]));
        }
        let view = self.lexer.literal(literal);
        self.ast.push_str(view)
    }

    /// [`Parser::push_literal`] for text already at hand.
    pub(super) fn push_text(&mut self, text: crate::text::TextRef<'_>) -> crate::ast::StrId {
        self.ast.push_str(if self.dropping {
            crate::text::TextRef::Latin1(&[])
        } else {
            text
        })
    }

    /// The current token's value as the lexer returns it ([`Literal`]).
    pub(super) fn take_text(&mut self) -> Literal {
        self.lexer.take_text()
    }

    /// Consumes the current token if it is of this kind.
    pub(super) fn eat(&mut self, kind: Kind) -> bool {
        if self.at(kind) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Consumes the current token if it is this contextual keyword.
    pub(super) fn eat_contextual(&mut self, atom: Atom) -> bool {
        if self.at_contextual(atom) {
            self.bump();
            true
        } else {
            false
        }
    }

    /// Consumes a token that must be there.
    pub(super) fn expect(&mut self, kind: Kind) -> Span {
        if self.at(kind) {
            return self.bump().span();
        }
        self.unexpected();
        // Consumed, so later errors are past it and never replace this one
        // ([`crate::Errors::reported`]).
        let at = self.cur.span().start;
        self.bump();
        Span::new(at, at)
    }

    /// A position to rewind to.
    pub(super) fn save(&self) -> (Checkpoint, Span) {
        (self.cur_mark, self.prev)
    }

    /// Rewinds, rescanning the current token so its value is correct again.
    ///
    /// The tree is not rewound. Anything already pushed stays, unreachable, so this is only used
    /// where a speculative parse can afford to leave nodes behind.
    pub(super) fn restore(&mut self, (mark, prev): (Checkpoint, Span)) {
        self.lexer.reset(mark);
        self.prev = prev;
        self.cur_mark = mark;
        self.cur = self.lexer.next_token();
    }

    /// Looks at the token after the current one without consuming either.
    ///
    /// Costs a rescan when parsing continues, so it is used only where one token decides the
    /// production, as in `let [`, `async function` or `a =>`.
    pub(super) fn peek(&mut self) -> Token {
        let worth = self.lexer.put_aside();
        let mark = self.lexer.checkpoint();
        let next = self.lexer.next_token();
        self.lexer.reset(mark);
        self.lexer.put_back(worth);
        next
    }

    /// The token after the current one and its atom, without consuming either.
    pub(super) fn peek_with_atom(&mut self) -> (Token, Atom) {
        let worth = self.lexer.put_aside();
        let mark = self.lexer.checkpoint();
        let next = self.lexer.next_token();
        let atom = self.lexer.atom();
        self.lexer.reset(mark);
        self.lexer.put_back(worth);
        (next, atom)
    }

    /// The two tokens after the current one, without consuming any.
    ///
    /// One token is enough almost everywhere, except `import source x from "m"`, where the second
    /// token decides whether `source` is the phase or the binding.
    pub(super) fn peek_two(&mut self) -> (Token, Token) {
        let worth = self.lexer.put_aside();
        let mark = self.lexer.checkpoint();
        let first = self.lexer.next_token();
        let second = self.lexer.next_token();
        self.lexer.reset(mark);
        self.lexer.put_back(worth);
        (first, second)
    }

    /// Whether a token's text is exactly this.
    pub(super) fn text_is(&self, token: Token, text: &str) -> bool {
        self.lexer.slice(token.span()) == text.as_bytes()
    }

    /// Parses an assignment expression that could still become part of a pattern.
    pub(super) fn parse_assignment_cover(&mut self) -> NodeId {
        self.cover_depth += 1;
        let id = self.parse_assignment();
        self.cover_depth -= 1;
        id
    }

    /// Reports an error at a span, held back if parsing would have stopped first.
    pub(super) fn error(&mut self, span: Span, message: impl Into<String>) {
        let ahead = self.cur.span().start;
        if span.end <= ahead
            && let Some((at, scanned)) = self.lexer.scanned_error()
            && scanned.start >= ahead
        {
            self.lexer.errors.truncate(at);
        }
        self.lexer.errors.push(span, message);
    }

    /// Reports an error with one argument at a span.
    pub(super) fn error_with(&mut self, span: Span, message: Message, arg: &str) {
        self.error(span, message.format(&[arg]));
    }

    /// Reports an error at the current token.
    pub(super) fn error_here(&mut self, message: Message) {
        let span = self.cur.span();
        self.error(span, message);
    }

    /// Reports an error at a node.
    pub(super) fn error_at_node(&mut self, id: NodeId, message: impl Into<String>) {
        let span = self.ast.span(id);
        self.error(span, message);
    }

    /// The text of a name for a message, as the program wrote it.
    pub(super) fn word(&self, atom: Atom) -> String {
        self.lexer.interner().resolve(atom).to_string()
    }

    /// Reports the current token as unexpected.
    pub(super) fn unexpected(&mut self) {
        let (token, atom) = (self.cur, self.cur_atom());
        self.unexpected_token(token, atom);
    }

    /// Reports a token as unexpected (`ReportUnexpectedTokenAt`).
    #[cold]
    pub(super) fn unexpected_token(&mut self, token: Token, atom: Atom) {
        let span = token.span();
        match token.kind() {
            Kind::Eof => self.error(span, Message::UnexpectedEOS),
            Kind::Num | Kind::BigInt => self.error(span, Message::UnexpectedTokenNumber),
            Kind::Str => self.error(span, Message::UnexpectedTokenString),
            Kind::Regex => self.error(span, Message::UnexpectedTokenRegExp),
            kind if kind.is_template() => self.error(span, Message::UnexpectedTemplateString),
            Kind::PrivateIdent => {
                let name = format!("#{}", self.word(atom));
                self.error_with(span, Message::UnexpectedTokenIdentifier, &name);
            }
            Kind::Ident if atom == Atom::AWAIT => self.error(span, Message::UnexpectedReserved),
            Kind::Ident if atom.is_strict_reserved_word() && token.escaped() => {
                self.error(span, Message::InvalidEscapedReservedWord);
            }
            Kind::Ident
                if (atom.is_strict_reserved_word() || atom == Atom::YIELD)
                    && self.ctx.has(Ctx::STRICT) =>
            {
                self.error(span, Message::UnexpectedStrictReserved);
            }
            // The contextual keywords that are tokens of their own, named as tokens.
            Kind::Ident
                if matches!(
                    atom,
                    Atom::ASYNC | Atom::GET | Atom::SET | Atom::OF | Atom::USING | Atom::ACCESSOR
                ) =>
            {
                let word = self.word(atom);
                self.error_with(span, Message::UnexpectedToken, &word);
            }
            Kind::Ident => {
                let name = self.word(atom);
                self.error_with(span, Message::UnexpectedTokenIdentifier, &name);
            }
            _ if token.escaped() => self.error(span, Message::InvalidEscapedReservedWord),
            Kind::Enum => self.error(span, Message::UnexpectedReserved),
            kind => self.error_with(span, Message::UnexpectedToken, kind.as_str()),
        }
    }

    /// Consumes the `;` ending a statement, or decides one is implied.
    ///
    /// A semicolon is inserted before a token on a new line, before `}` and at the end of input,
    /// which is why `return\n{}` returns `undefined`.
    pub(super) fn semicolon(&mut self) {
        if self.eat(Kind::Semi) {
            return;
        }
        if self.can_insert_semicolon() {
            return;
        }
        self.no_semicolon();
    }

    /// Reports a statement not ending where it should.
    #[cold]
    pub(super) fn no_semicolon(&mut self) {
        if !self.ctx.has(Ctx::AWAIT) && self.token_is_await(self.prev) {
            self.error(self.prev, Message::AwaitNotInAsyncContext);
            return;
        }
        self.unexpected();
    }

    /// Whether the token at `span` is `await`, escaped or not.
    pub(super) fn token_is_await(&mut self, span: Span) -> bool {
        let text = self.lexer.slice(span);
        if text == b"await" {
            return true;
        }
        if !text.contains(&b'\\') {
            return false;
        }
        let worth = self.lexer.put_aside();
        let mark = self.lexer.checkpoint();
        self.lexer.reset(self.lexer.checkpoint_at(span.start));
        let token = self.lexer.next_token();
        let atom = self.lexer.atom();
        self.lexer.reset(mark);
        self.lexer.put_back(worth);
        token.kind() == Kind::Ident && atom == Atom::AWAIT
    }

    /// Whether a semicolon would be inserted here.
    #[inline]
    pub(super) fn can_insert_semicolon(&self) -> bool {
        self.at(Kind::Eof) || self.at(Kind::RBrace) || self.cur.newline_before()
    }

    /// Enters one level of nesting, reporting once if the input is too deep.
    ///
    /// Returns whether there is room. A caller that gets `false` must make a node without
    /// recursing, as the parse is already failing.
    #[must_use]
    #[inline]
    pub(super) fn enter(&mut self) -> bool {
        self.depth += 1;
        if self.depth <= self.limit && self.floor.left() {
            return true;
        }
        self.too_deep()
    }

    /// Reports once that the input is nested too deeply, and the caller stops recursing.
    #[cold]
    pub(super) fn too_deep(&mut self) -> bool {
        if self.depth == self.limit + 1 || !self.floor.left() {
            let span = self.cur.span();
            self.lexer.errors.overflow(span);
        }
        false
    }

    /// Leaves one level of nesting.
    pub(super) fn leave(&mut self) {
        self.depth -= 1;
    }

    /// Enters one level for a node a loop is about to build, not recurse into.
    ///
    /// Loops that grow the tree count their links here and release them with [`Parser::unwind`].
    #[must_use]
    pub(super) fn enter_link(&mut self, links: &mut u32) -> bool {
        if !self.enter() {
            self.leave();
            return false;
        }
        *links += 1;
        true
    }

    /// Releases the levels a loop took with [`Parser::enter_link`].
    pub(super) fn unwind(&mut self, links: u32) {
        self.depth -= links;
    }

    /// Whether the current token could be a `BindingIdentifier` or an `IdentifierReference` here.
    pub(super) fn at_binding_identifier(&self) -> bool {
        match self.cur.kind() {
            Kind::Ident => true,
            // `yield` and `await` are accepted here, their strict-mode ban being an early error.
            _ => false,
        }
    }

    /// Reads an identifier used as a name, [`Atom::EMPTY`] if the token is none.
    pub(super) fn parse_binding_identifier(&mut self) -> (Atom, Span) {
        if !self.at_binding_identifier() {
            self.unexpected();
            return (Atom::EMPTY, self.cur.span());
        }
        let atom = self.cur_atom();
        let token = self.bump();
        self.check_binding_name(atom, token);
        (atom, token.span())
    }

    /// The early errors of a binding name.
    pub(super) fn check_binding_name(&mut self, atom: Atom, token: Token) {
        if self.check_name(atom, token)
            && self.ctx.has(Ctx::STRICT)
            && matches!(atom, Atom::EVAL | Atom::ARGUMENTS)
        {
            self.error(token.span(), Message::StrictEvalArguments);
        }
    }

    /// Whether a name is allowed here, reporting it if not.
    pub(super) fn check_name(&mut self, atom: Atom, token: Token) -> bool {
        if atom == Atom::ARGUMENTS && self.ctx.has(Ctx::CLASS_FIELD) {
            self.error(
                token.span(),
                Message::ArgumentsDisallowedInInitializerAndStaticBlock,
            );
            return false;
        }
        let refused = match atom {
            Atom::YIELD => self.ctx.any(Ctx::YIELD.with(Ctx::STRICT)),
            Atom::AWAIT => self
                .ctx
                .any(Ctx::AWAIT.with(Ctx::MODULE).with(Ctx::STATIC_BLOCK)),
            _ => atom.is_strict_reserved_word() && self.ctx.has(Ctx::STRICT),
        };
        if refused {
            self.unexpected_token(token, atom);
        } else if atom == Atom::AWAIT {
            self.await_name_seen = token.span();
        }
        !refused
    }

    /// Reads an identifier used as a reference, where `eval` and `arguments` are fine.
    pub(super) fn parse_identifier_reference(&mut self) -> (Atom, Span) {
        let atom = self.cur_atom();
        let token = self.cur;
        if !self.at(Kind::Ident) {
            self.unexpected();
            return (Atom::EMPTY, self.cur.span());
        }
        self.bump();
        self.check_name(atom, token);
        (atom, token.span())
    }

    /// A `LabelIdentifier`, which may be `arguments` even where a reference to it may not.
    pub(super) fn parse_label_identifier(&mut self) -> (Atom, Span) {
        let atom = self.cur_atom();
        let token = self.cur;
        if !self.at(Kind::Ident) {
            self.unexpected();
            return (Atom::EMPTY, self.cur.span());
        }
        self.bump();
        if atom != Atom::ARGUMENTS {
            self.check_name(atom, token);
        }
        (atom, token.span())
    }

    /// Whether the token just read ended an arrow function ([`Parser::arrow_end`]).
    pub(super) fn after_arrow(&self) -> bool {
        self.prev.end == self.arrow_end
    }

    /// Whether parsing would have stopped before `at`, past its first reported error.
    pub(super) fn stopped_before(&self, at: u32) -> bool {
        self.lexer
            .errors
            .all()
            .first()
            .is_some_and(|first| first.span.start <= at)
    }

    /// Reads any `IdentifierName`, such as a property name, where every reserved word is allowed.
    pub(super) fn parse_identifier_name(&mut self) -> (Atom, Span) {
        if self.cur.kind() != Kind::Ident && !self.cur.kind().is_reserved_word() {
            self.unexpected();
            return (Atom::EMPTY, self.cur.span());
        }
        let atom = self.cur_atom();
        let was = self.in_identifier_name;
        self.in_identifier_name = true;
        let span = self.bump().span();
        self.in_identifier_name = was;
        (atom, span)
    }

    /// Reads the directive prologue and returns the `"use strict"` that turned strict mode on.
    pub(super) fn parse_directives(&mut self) -> Option<Span> {
        let mut strict = None;
        // An octal escape before `"use strict"` is an error, the last one kept for the report.
        let mut octal: Option<(Span, Message)> = None;
        while self.at(Kind::Str) {
            let mark = self.save();
            let token = self.cur;
            let raw = self.lexer.slice(token.span());
            if token.flags().contains(TokenFlags::LEGACY_OCTAL) {
                octal = Some(self.lexer.note());
            }
            let stmt = self.parse_statement();
            // A string literal followed by an operator is an expression, not a directive. Only a
            // complete `ExpressionStatement` of just the literal counts.
            let is_directive = matches!(self.ast.node(stmt), Node::ExprStatement(e) if matches!(self.ast.node(e), Node::Str(_)))
                && self.ast.span(stmt).start == token.span().start;
            if !is_directive {
                let _ = mark;
                self.list.push(stmt);
                self.report_octal_directives(strict.is_some(), octal);
                return strict;
            }
            if raw == b"\"use strict\"" || raw == b"'use strict'" {
                strict.get_or_insert_with(|| token.span());
                self.ctx = self.ctx.with(Ctx::STRICT);
                self.resolver.set_strict();
            }
            self.list.push(stmt);
        }
        self.report_octal_directives(strict.is_some(), octal);
        strict
    }

    /// Reports the octal escapes above a `"use strict"` that ends a prologue.
    pub(super) fn report_octal_directives(&mut self, strict: bool, octal: Option<(Span, Message)>) {
        if let Some((span, message)) = octal
            && strict
        {
            self.error(span, message);
        }
    }
}
