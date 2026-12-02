// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The syntax tree, nodes in arenas linked by `u32` indices.
//!
//! [`NodeId::NONE`] is the absent child. Functions, strings and numbers that do not fit
//! [`Node::SmallInt`] live in side tables.
//!
//! ```
//! use rockjumper_syntax::ast::Node;
//! use rockjumper_syntax::{Interner, parse_script};
//!
//! let mut interner = Interner::new();
//! let parsed = parse_script(b"f(1, 2);", &mut interner);
//! let ast = &parsed.ast;
//! let Node::Program(body) = ast.node(ast.root()) else { unreachable!() };
//! let &[statement] = ast.list(body) else { unreachable!() };
//! let Node::ExprStatement(call) = ast.node(statement) else { unreachable!() };
//! assert_eq!(ast.span(call).start, 0);
//! ```

use std::fmt;

use crate::atom::Atom;
use crate::text::TextRef;
use crate::token::Span;

/// An arena of fixed chunks that grows without copying what it holds.
#[derive(Debug)]
struct Chunks<T> {
    /// Fixed-size arrays with masked indices, so reads need no bounds check.
    blocks: Vec<Box<[std::mem::MaybeUninit<T>; CHUNK]>>,
    len: usize,
    /// `blocks.len() * CHUNK`, so a push needs one comparison.
    end: usize,
}

/// 256 entries per chunk. Small, since a kept tree also keeps its last chunk's empty tail.
const CHUNK_BITS: usize = 8;
const CHUNK: usize = 1 << CHUNK_BITS;

impl<T: Copy> Chunks<T> {
    const fn new() -> Self {
        Self {
            blocks: Vec::new(),
            len: 0,
            end: 0,
        }
    }

    #[inline]
    fn len(&self) -> usize {
        self.len
    }

    #[cold]
    fn grow(&mut self) {
        crate::parse::charge_tree(CHUNK * size_of::<T>());
        self.blocks
            .push(Box::new([const { std::mem::MaybeUninit::uninit() }; CHUNK]));
        self.end += CHUNK;
    }

    #[inline]
    fn push(&mut self, value: T) {
        if self.len == self.end {
            self.grow();
        }
        // SAFETY: `len < end == blocks.len() * CHUNK`, so `len >> CHUNK_BITS < blocks.len()`.
        let chunk = unsafe { self.blocks.get_unchecked_mut(self.len >> CHUNK_BITS) };
        chunk[self.len & (CHUNK - 1)].write(value);
        self.len += 1;
    }

    #[inline]
    fn get(&self, at: usize) -> Option<T> {
        if at >= self.len {
            return None;
        }
        Some(self.at(at))
    }

    /// The value at `at`, which must be below `len`. [`Chunks::get`] takes any index.
    #[inline]
    fn at(&self, at: usize) -> T {
        assert!(at < self.len, "a node past the end of the tree");
        // SAFETY: every slot below `len` was written by `push` (or `set`), and `truncate` only ever
        // lowers `len`.
        unsafe { self.blocks[at >> CHUNK_BITS][at & (CHUNK - 1)].assume_init() }
    }

    #[inline]
    fn set(&mut self, at: usize, value: T) {
        assert!(at < self.len, "a node past the end of the tree");
        self.blocks[at >> CHUNK_BITS][at & (CHUNK - 1)].write(value);
    }

    /// Forgets everything from `len` on. The chunks stay, for what is pushed next.
    #[inline]
    fn truncate(&mut self, len: usize) {
        self.len = self.len.min(len);
    }

    /// The bytes it holds, the chunks and their vector.
    fn memory(&self) -> usize {
        self.blocks.len() * CHUNK * size_of::<T>() + self.blocks.capacity() * size_of::<usize>()
    }
}

/// Makes room for `wanted` more items, counting the growth against the tree's allowance.
#[inline]
fn room_for<T>(vec: &mut Vec<T>, wanted: usize) {
    let free = vec.capacity() - vec.len();
    if free >= wanted {
        return;
    }
    let step = (vec.capacity() / 2).clamp(64, 1 << 18).max(wanted - free);
    crate::parse::charge_tree(step * size_of::<T>());
    vec.reserve_exact(step);
}

/// A handle to a node.
///
/// Meaningful only within the [`Ast`] that produced it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct NodeId(u32);

impl NodeId {
    /// No node, an absent `else`, an array hole, a `for` without a test.
    pub const NONE: Self = Self(u32::MAX);

    /// Whether this is a real node.
    #[inline]
    #[must_use]
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }

    /// Whether this is the absent node.
    #[inline]
    #[must_use]
    pub const fn is_none(self) -> bool {
        self.0 == u32::MAX
    }

    /// The raw index, for a consumer keeping a side table of its own.
    #[inline]
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }

    /// The handle of the node at `index`, which must be below the node count.
    #[inline]
    #[must_use]
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }
}

impl fmt::Debug for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.is_none() {
            f.write_str("_")
        } else {
            write!(f, "#{}", self.0)
        }
    }
}

/// A contiguous run of children, stored in the tree's one child arena.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct NodeList {
    start: u32,
    len: u32,
}

impl NodeList {
    /// The empty list.
    pub(crate) const EMPTY: Self = Self { start: 0, len: 0 };

    /// How many children.
    #[inline]
    #[must_use]
    pub const fn len(self) -> usize {
        self.len as usize
    }

    /// Whether there are none.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }
}

/// A handle to a string literal's value.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct StrId(u32);

impl StrId {
    /// No string, the cooked value of a template part whose escape was invalid.
    pub const NONE: Self = Self(u32::MAX);

    /// Whether there is a string here.
    #[inline]
    #[must_use]
    pub const fn is_some(self) -> bool {
        self.0 != u32::MAX
    }
}

/// A handle to a numeric literal too large or too fractional for [`Node::SmallInt`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct NumId(u32);

/// A handle to a function's shape.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct FuncId(u32);

impl FuncId {
    /// The function at a raw index, every index below [`Ast::func_count`] is one.
    #[inline]
    #[must_use]
    pub const fn from_index(index: u32) -> Self {
        Self(index)
    }
}

/// A handle to an `import` or `export` declaration's shape.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ModuleId(u32);

/// A handle to a class's shape.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ClassId(u32);

impl ClassId {
    /// The raw index.
    #[inline]
    #[must_use]
    pub const fn index(self) -> u32 {
        self.0
    }
}

/// A binary operator other than `&&`, `||` and `??`, which are [`Node::Logical`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum BinaryOp {
    /// `==`
    EqEq,
    /// `!=`
    NotEq,
    /// `===`
    EqEqEq,
    /// `!==`
    NotEqEq,
    /// `<`
    Lt,
    /// `<=`
    LtEq,
    /// `>`
    Gt,
    /// `>=`
    GtEq,
    /// `<<`
    Shl,
    /// `>>`
    Shr,
    /// `>>>`
    UShr,
    /// `+`
    Add,
    /// `-`
    Sub,
    /// `*`
    Mul,
    /// `/`
    Div,
    /// `%`
    Rem,
    /// `**`
    Pow,
    /// `|`
    BitOr,
    /// `^`
    BitXor,
    /// `&`
    BitAnd,
    /// `in`
    In,
    /// `instanceof`
    Instanceof,
}

/// `&&`, `||`, `??`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum LogicalOp {
    /// `&&`
    And,
    /// `||`
    Or,
    /// `??`
    Nullish,
}

/// A prefix operator that does not assign.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum UnaryOp {
    /// `-`
    Neg,
    /// `+`
    Plus,
    /// `!`
    Not,
    /// `~`
    BitNot,
    /// `typeof`
    Typeof,
    /// `void`
    Void,
    /// `delete`
    Delete,
}

/// `++` or `--`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum UpdateOp {
    /// `++`
    Inc,
    /// `--`
    Dec,
}

/// `=` or a compound assignment.
///
/// The logical ones short-circuit. `a ||= b` neither evaluates `b` nor assigns when `a` is truthy.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum AssignOp {
    /// `=`
    Assign,
    /// `+=`
    Add,
    /// `-=`
    Sub,
    /// `*=`
    Mul,
    /// `/=`
    Div,
    /// `%=`
    Rem,
    /// `**=`
    Pow,
    /// `<<=`
    Shl,
    /// `>>=`
    Shr,
    /// `>>>=`
    UShr,
    /// `|=`
    BitOr,
    /// `^=`
    BitXor,
    /// `&=`
    BitAnd,
    /// `&&=`
    And,
    /// `||=`
    Or,
    /// `??=`
    Nullish,
}

impl AssignOp {
    /// Whether the operator is `&&=`, `||=` or `??=`.
    #[inline]
    #[must_use]
    pub const fn is_logical(self) -> bool {
        matches!(self, Self::And | Self::Or | Self::Nullish)
    }

    /// The plain binary operator a compound assignment applies, if it applies one.
    #[must_use]
    pub const fn to_binary(self) -> Option<BinaryOp> {
        Some(match self {
            Self::Add => BinaryOp::Add,
            Self::Sub => BinaryOp::Sub,
            Self::Mul => BinaryOp::Mul,
            Self::Div => BinaryOp::Div,
            Self::Rem => BinaryOp::Rem,
            Self::Pow => BinaryOp::Pow,
            Self::Shl => BinaryOp::Shl,
            Self::Shr => BinaryOp::Shr,
            Self::UShr => BinaryOp::UShr,
            Self::BitOr => BinaryOp::BitOr,
            Self::BitXor => BinaryOp::BitXor,
            Self::BitAnd => BinaryOp::BitAnd,
            Self::Assign | Self::And | Self::Or | Self::Nullish => return None,
        })
    }
}

/// Which of `var`, `let` and `const` a declaration used.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
#[non_exhaustive]
pub enum DeclKind {
    /// `var`, function scoped, hoisted, initialized to `undefined`.
    Var,
    /// `let`, block scoped, in the temporal dead zone until its declaration runs.
    Let,
    /// `const`, as `let`, and the binding cannot be assigned again.
    Const,
    /// `using`, block scoped, disposed at the end of the block.
    Using,
    /// `await using`, as `using`, and awaited.
    AwaitUsing,
}

impl DeclKind {
    /// Whether the declaration creates a block-scoped binding.
    #[inline]
    #[must_use]
    pub const fn is_lexical(self) -> bool {
        !matches!(self, Self::Var)
    }
}

/// What an object literal or class body member is.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u8)]
pub enum PropKind {
    /// `{ a: 1 }`, `{ a }`, `{ [k]: v }`.
    Init,
    /// `{ get a() {} }`
    Get,
    /// `{ set a(v) {} }`
    Set,
    /// A shorthand method, `{ a() {} }`, without a `prototype` and not constructible.
    Method,
}

/// One node of the syntax tree.
///
/// Twenty bytes, at most four `u32` fields and a discriminant.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Node {
    /// A reference to a binding, `x`.
    Ident(Atom),
    /// `#x`, inside a class.
    PrivateName(Atom),
    /// An integer literal stored inline.
    SmallInt(i32),
    /// Any other numeric literal.
    Number(NumId),
    /// A string literal.
    Str(StrId),
    /// A `123n` literal, the digits, and the base they are written in.
    BigInt(StrId, u8),
    /// `true` or `false`.
    Bool(bool),
    /// `null`.
    Null,
    /// A regular expression literal, the pattern and the flags, both unparsed.
    Regex(StrId, StrId),
    /// `this`.
    This,
    /// `super`, only ever a member access's object or a call's callee.
    Super,

    /// `` `a${b}c` ``, the literal parts and the substitutions, alternating.
    Template {
        /// The [`Node::TemplateElement`]s, always one more than there are expressions.
        quasis: NodeList,
        /// The substitutions.
        exprs: NodeList,
    },
    /// One literal part of a template.
    TemplateElement {
        /// The value with escapes resolved, [`StrId::NONE`] for a tagged template's bad escape.
        cooked: StrId,
        /// The text exactly as written, but with `\r\n` folded to `\n`.
        raw: StrId,
    },
    /// `` tag`a${b}` ``.
    TaggedTemplate {
        /// The expression before the template.
        tag: NodeId,
        /// The [`Node::Template`].
        quasi: NodeId,
    },

    /// `[1, , 3]`. A hole is [`NodeId::NONE`]. A `...x` is a [`Node::Spread`].
    Array(NodeList),
    /// `{ a: 1, ...b }`. Members are [`Node::Property`] or [`Node::Spread`].
    Object(NodeList),
    /// One member of an object literal, or of an object pattern.
    Property {
        /// The name, an [`Node::Ident`], a literal, or any expression when `computed`.
        key: NodeId,
        /// The value, or for a pattern the target, possibly a [`Node::AssignPattern`].
        value: NodeId,
        /// Init, getter, setter or method.
        kind: PropKind,
        /// Whether the key was written `[…]`.
        computed: bool,
        /// Whether the value was elided, `{ a }` rather than `{ a: a }`.
        shorthand: bool,
    },
    /// `...x`, in a call, a `new` argument list, an array literal or an object literal.
    Spread(NodeId),

    /// `-x`, `typeof x`, `delete a.b`.
    Unary {
        /// Which operator.
        op: UnaryOp,
        /// What it applies to.
        argument: NodeId,
    },
    /// `x++`, `--y`.
    Update {
        /// `++` or `--`.
        op: UpdateOp,
        /// Whether the operator came first.
        prefix: bool,
        /// The reference being changed.
        argument: NodeId,
        /// Where the operation's errors show, at a postfix operator or a prefix operand's end.
        position: u32,
    },
    /// `a + b`, `a instanceof b`.
    Binary {
        /// Which operator.
        op: BinaryOp,
        /// The left operand.
        left: NodeId,
        /// The right operand.
        right: NodeId,
        /// The operator's place, where an error of the operation shows.
        position: u32,
    },
    /// `a && b`, `a ?? b`. Separate from [`Node::Binary`] because the right side may not run.
    Logical {
        /// Which operator.
        op: LogicalOp,
        /// The left operand, whose value decides whether the right one is evaluated.
        left: NodeId,
        /// The right operand.
        right: NodeId,
    },
    /// `a = b`, `a += b`, `a ??= b`.
    Assign {
        /// Which operator.
        op: AssignOp,
        /// The target, a reference, or a pattern when the operator is `=`.
        target: NodeId,
        /// The value.
        value: NodeId,
        /// The operator's place, where an error of the write shows.
        position: u32,
    },
    /// `a ? b : c`.
    Conditional {
        /// The condition.
        test: NodeId,
        /// The value when it is truthy.
        consequent: NodeId,
        /// The value when it is not.
        alternate: NodeId,
    },
    /// `a, b, c`.
    Sequence(NodeList),

    /// `a.b`, `a[b]`, `a?.b`, `a.#b`.
    Member {
        /// What is being read from.
        object: NodeId,
        /// The key, an [`Node::Ident`], a [`Node::PrivateName`], or an expression when `computed`.
        property: NodeId,
        /// Whether the key was written `[…]`.
        computed: bool,
        /// Whether this link was written `?.`.
        optional: bool,
        /// Where the access is placed, its name, or its `[`.
        position: u32,
    },
    /// `f(a, b)`, `f?.(a)`.
    Call {
        /// What is being called.
        callee: NodeId,
        /// The arguments, possibly containing [`Node::Spread`].
        arguments: NodeList,
        /// Where the call is for a stack trace, at its name or its `(`.
        position: u32,
        /// Whether this link was written `?.`.
        optional: bool,
    },
    /// `new C(a)`. `new C` with no argument list is this with an empty list.
    New {
        /// The constructor.
        callee: NodeId,
        /// The arguments.
        arguments: NodeList,
    },
    /// The root of a `?.` chain, so a short circuit anywhere makes the whole `undefined`.
    OptionalChain(NodeId),
    /// `new.target` or `import.meta`.
    MetaProperty {
        /// `new` or `import`.
        meta: Atom,
        /// `target` or `meta`.
        property: Atom,
    },
    /// `import(specifier, options)`, and its `import.defer` and `import.source` forms.
    ImportCall {
        /// The module specifier.
        source: NodeId,
        /// The second argument, or [`NodeId::NONE`].
        options: NodeId,
        /// How far the import goes.
        phase: ImportPhase,
    },

    /// A function in any of its forms. The details are in [`Ast::func`].
    Function(FuncId),
    /// A class in either of its forms. The details are in [`Ast::class`].
    Class(ClassId),
    /// `yield x`, `yield* x`.
    Yield {
        /// The operand, or [`NodeId::NONE`] for a bare `yield`.
        argument: NodeId,
        /// Whether it was written `yield*`.
        delegate: bool,
    },
    /// `await x`.
    Await(NodeId),

    /// `[a, b] = …` or `function f([a, b])`.
    ArrayPattern(NodeList),
    /// `{a, b} = …` or `function f({a, b})`.
    ObjectPattern(NodeList),
    /// A default, the `= 1` of `function f(a = 1)`.
    AssignPattern {
        /// The binding or target.
        left: NodeId,
        /// The value used when the argument is `undefined`.
        right: NodeId,
    },
    /// `...rest`, at the end of a pattern or a parameter list.
    RestElement(NodeId),

    /// A whole script or module body.
    Program(NodeList),
    /// `{ … }`.
    Block(NodeList),
    /// An expression evaluated for its effect.
    ExprStatement(NodeId),
    /// `;`.
    Empty,
    /// `debugger;`.
    Debugger,
    /// `var a = 1, b;`
    VarDecl {
        /// `var`, `let`, `const`, `using` or `await using`.
        kind: DeclKind,
        /// The [`Node::VarDeclarator`]s.
        declarations: NodeList,
    },
    /// One name in a declaration.
    VarDeclarator {
        /// The binding, an identifier or a pattern.
        id: NodeId,
        /// The initializer, or [`NodeId::NONE`].
        init: NodeId,
    },
    /// `if (a) b; else c;`
    If {
        /// The condition.
        test: NodeId,
        /// The statement run when it is truthy.
        consequent: NodeId,
        /// The `else` branch, or [`NodeId::NONE`].
        alternate: NodeId,
    },
    /// `for (init; test; update) body`.
    For {
        /// A declaration or an expression, or [`NodeId::NONE`].
        init: NodeId,
        /// The condition, or [`NodeId::NONE`] for `for (;;)`.
        test: NodeId,
        /// The step, or [`NodeId::NONE`].
        update: NodeId,
        /// The body.
        body: NodeId,
    },
    /// `for (a in b) c` and `for (a of b) c`.
    ForInOf {
        /// The binding or target.
        left: NodeId,
        /// What is being iterated or enumerated.
        right: NodeId,
        /// The body.
        body: NodeId,
        /// `of` rather than `in`.
        of: bool,
        /// `for await (… of …)`.
        is_await: bool,
    },
    /// `while (a) b`.
    While {
        /// The condition.
        test: NodeId,
        /// The body.
        body: NodeId,
    },
    /// `do a; while (b)`.
    DoWhile {
        /// The body, which always runs once.
        body: NodeId,
        /// The condition.
        test: NodeId,
    },
    /// `break;` or `break label;`
    Break(Atom),
    /// `continue;` or `continue label;`
    Continue(Atom),
    /// `return;` or `return a;`
    Return(NodeId),
    /// `with (a) b`, sloppy mode only.
    With {
        /// The object added to the scope chain.
        object: NodeId,
        /// The body.
        body: NodeId,
    },
    /// `label: statement`.
    Labeled {
        /// The label.
        label: Atom,
        /// What it labels.
        body: NodeId,
    },
    /// `switch (a) { … }`.
    Switch {
        /// The value being matched.
        discriminant: NodeId,
        /// The [`Node::SwitchCase`]s, in source order.
        cases: NodeList,
    },
    /// One `case` or the `default`.
    SwitchCase {
        /// The value to match, or [`NodeId::NONE`] for `default`.
        test: NodeId,
        /// The statements, which fall through to the next case.
        consequent: NodeList,
    },
    /// `throw a;`
    Throw(NodeId),
    /// `try { … } catch (e) { … } finally { … }`.
    Try {
        /// The guarded block.
        block: NodeId,
        /// The [`Node::CatchClause`], or [`NodeId::NONE`].
        handler: NodeId,
        /// The `finally` block, or [`NodeId::NONE`].
        finalizer: NodeId,
    },
    /// `catch (e) { … }`, or `catch { … }`.
    CatchClause {
        /// The bound name or pattern, or [`NodeId::NONE`] for the optional-binding form.
        param: NodeId,
        /// The block.
        body: NodeId,
    },

    /// `import a, { b as c } from "m" with { type: "json" }`, detailed in [`Ast::module_decl`].
    Import(ModuleId),
    /// One name in an `import`.
    ImportSpecifier {
        /// The name in the other module, or [`Atom::EMPTY`] for a namespace import.
        imported: Atom,
        /// The name bound here.
        local: Atom,
        /// Whether this is `import a from` rather than `import { a } from`.
        default: bool,
        /// Whether this is `import * as a from`.
        namespace: bool,
    },
    /// One entry of a `with { … }` clause.
    ImportAttribute {
        /// The key.
        key: Atom,
        /// The value, always a string literal.
        value: StrId,
    },
    /// `export { a as b } from "m"`, or `export let a = 1`.
    ExportNamed(ModuleId),
    /// One name in an `export { … }`.
    ExportSpecifier {
        /// The name here.
        local: Atom,
        /// The name other modules see.
        exported: Atom,
    },
    /// `export default …`.
    ExportDefault(NodeId),
    /// `export * from "m"`, or `export * as ns from "m"`.
    ExportAll(ModuleId),

    /// A method, getter, setter or constructor in a class body.
    MethodDef {
        /// The name.
        key: NodeId,
        /// The [`Node::Function`].
        value: NodeId,
        /// Method, getter or setter. The constructor is a `Method` named `constructor`.
        kind: PropKind,
        /// Whether it was written `static`.
        is_static: bool,
        /// Whether the key was written `[…]`.
        computed: bool,
    },
    /// A field, `x = 1;` in a class body.
    PropertyDef {
        /// The name.
        key: NodeId,
        /// The initializer, or [`NodeId::NONE`].
        value: NodeId,
        /// Whether it was written `static`.
        is_static: bool,
        /// Whether the key was written `[…]`.
        computed: bool,
    },
    /// `static { … }` in a class body.
    StaticBlock(NodeList),
}

/// What kind of function this is, and what the parser noticed about it.
#[derive(Clone, Copy, PartialEq, Eq, Default)]
pub struct FuncFlags(u16);

impl FuncFlags {
    /// `async function`, `async () =>`, `async method()`.
    pub const ASYNC: Self = Self(1 << 0);
    /// `function*`, `*method()`.
    pub const GENERATOR: Self = Self(1 << 1);
    /// An arrow function, no `this`, no `arguments`, no `prototype`, not constructible.
    pub const ARROW: Self = Self(1 << 2);
    /// The body is a single expression, `x => x + 1`.
    pub(crate) const EXPRESSION_BODY: Self = Self(1 << 3);
    /// A shorthand method in an object literal or a class body.
    pub const METHOD: Self = Self(1 << 4);
    /// A getter.
    pub const GETTER: Self = Self(1 << 5);
    /// A setter.
    pub const SETTER: Self = Self(1 << 6);
    /// A class's `constructor`.
    pub const CONSTRUCTOR: Self = Self(1 << 7);
    /// The body runs in strict mode, because it said so, or because it inherited it.
    pub const STRICT: Self = Self(1 << 8);
    /// Every parameter is a plain identifier with no default, no patterns, no rest.
    ///
    /// Only then does a sloppy function's `arguments` alias its parameters.
    pub const SIMPLE_PARAMS: Self = Self(1 << 9);
    /// The function needs its `arguments`, by mention or declaration, set as it closes.
    pub const USES_ARGUMENTS: Self = Self(1 << 10);
    /// The function's own body holds a direct `eval` or a `with`.
    ///
    /// A class field's initializer counts as part of its class's function.
    pub const USES_DIRECT_EVAL: Self = Self(1 << 11);
    /// A declaration rather than an expression.
    pub const DECLARATION: Self = Self(1 << 12);
    /// A direct `eval` or `with` in it or a nested function, naming its bindings.
    pub const ENCLOSES_EVAL: Self = Self(1 << 13);
    /// The function or an arrow in it says `super.x` or `super[x]`, using its home object.
    pub const USES_SUPER: Self = Self(1 << 14);

    /// Every known flag.
    ///
    /// A flag added above `USES_SUPER` must take its place here, or
    /// [`FuncFlags::from_known_bits`] refuses it.
    const KNOWN: u16 = Self::USES_SUPER.0 | (Self::USES_SUPER.0 - 1);

    /// The empty set.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Whether every flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    /// Whether any flag in `other` is set.
    #[inline]
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    /// Sets flags.
    #[inline]
    pub(crate) const fn insert(&mut self, other: Self) {
        self.0 |= other.0;
    }

    /// The union of two sets.
    #[inline]
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// The flags in both sets.
    #[inline]
    #[must_use]
    pub const fn intersection(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    /// The flags as their bits, for a code cache to write down.
    #[inline]
    #[must_use]
    pub const fn bits(self) -> u16 {
        self.0
    }

    /// Flags a code cache wrote down, `None` for a flag this parser does not know.
    #[inline]
    #[must_use]
    pub const fn from_known_bits(bits: u16) -> Option<Self> {
        if bits & !Self::KNOWN == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }
}

impl fmt::Debug for FuncFlags {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let names = [
            (Self::ASYNC, "async"),
            (Self::GENERATOR, "generator"),
            (Self::ARROW, "arrow"),
            (Self::EXPRESSION_BODY, "expr-body"),
            (Self::METHOD, "method"),
            (Self::GETTER, "getter"),
            (Self::SETTER, "setter"),
            (Self::CONSTRUCTOR, "constructor"),
            (Self::STRICT, "strict"),
            (Self::SIMPLE_PARAMS, "simple-params"),
            (Self::USES_ARGUMENTS, "uses-arguments"),
            (Self::USES_DIRECT_EVAL, "direct-eval"),
            (Self::DECLARATION, "declaration"),
            (Self::ENCLOSES_EVAL, "encloses-eval"),
            (Self::USES_SUPER, "uses-super"),
        ];
        let set: Vec<&str> = names
            .iter()
            .filter(|(b, _)| self.contains(*b))
            .map(|&(_, n)| n)
            .collect();
        write!(f, "[{}]", set.join(" "))
    }
}

/// Everything about a function that does not fit in a node.
#[derive(Clone, Debug)]
pub struct Func {
    /// The declared name, or [`Atom::EMPTY`], anonymous functions being named at run time.
    pub name: Atom,
    /// Where the name was written, for an early error that has to point at it.
    pub(crate) name_span: Span,
    /// The parameters, identifiers, patterns, defaults and a possible [`Node::RestElement`].
    pub params: NodeList,
    /// The body, a [`Node::Block`], or the expression of a concise arrow.
    pub body: NodeId,
    /// What kind of function it is.
    pub flags: FuncFlags,
    /// The whole function.
    pub span: Span,
    /// The parameter list alone.
    pub params_span: Span,
    /// How many parameters precede the first default or rest, what `length` reports.
    pub arity: u32,
    /// The sorted free names of its nested bodies, the bindings on the heap.
    ///
    /// A range of [`Ast::names`].
    pub captured: (u32, u32),
    /// The names it resolves outside itself, in first-mention order, a range of [`Ast::names`].
    pub free: (u32, u32),
    /// How many parameters it has, kept since a dropped function has no list.
    ///
    /// See [`Func::is_dropped`].
    pub param_count: u32,
    /// The grammar parameters it was read under ([`Ctx`]), for reading it again.
    ///
    /// [`Ctx`]: crate::parse::Ctx
    pub ctx: u32,
    /// A dropped function's record in the program's [`Skips`], else `u32::MAX`.
    pub skip: u32,
}

/// What a dropped function keeps, so parsing its enclosing function again can skip it.
#[derive(Clone, Copy, Debug)]
pub struct Skip {
    /// Where the function's text lies in the program.
    pub span: Span,
    /// Where its parameter list begins, which is where reading it again starts.
    pub params_start: u32,
    /// Its name, empty for an anonymous function.
    pub name: Atom,
    /// Where its name was written.
    pub name_span: Span,
    /// What kind of function it is, as [`FuncFlags`] says.
    pub flags: FuncFlags,
    /// The grammar parameters it was read under, the bits of [`Ctx`].
    ///
    /// [`Ctx`]: crate::parse::Ctx
    pub ctx: u32,
    /// Its `length`, the parameters before the first with a default or a rest.
    pub arity: u32,
    /// How many parameters it declares.
    pub param_count: u32,
    /// Its free names, a range of [`Skips::names`].
    pub free: (u32, u32),
    /// How many records just before it are of functions inside it.
    pub inside: u32,
}

/// The records of every function a program dropped, in closing order, and their names.
#[derive(Debug, Default)]
pub struct Skips {
    /// One record per dropped function, in the order the functions closed.
    pub records: Vec<Skip>,
    /// The free names of every record, each record's a range of them.
    pub names: Vec<Atom>,
}

impl Skips {
    /// The names of a range [`Skip::free`] names.
    #[must_use]
    pub(crate) fn names_of(&self, (start, len): (u32, u32)) -> &[Atom] {
        &self.names[start as usize..(start + len) as usize]
    }

    /// How many bytes its records and names take.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.records.capacity() * size_of::<Skip>() + self.names.capacity() * size_of::<Atom>()
    }
}

impl Func {
    /// Whether its body was dropped as read, to be read again at its first call.
    ///
    /// See [`parse_function_again`].
    ///
    /// [`parse_function_again`]: crate::parse_function_again
    #[inline]
    #[must_use]
    pub const fn is_dropped(&self) -> bool {
        self.body.is_none()
    }
}

/// Everything about an `import` or `export` declaration that does not fit in a node.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ModuleDecl {
    /// The [`Node::ImportSpecifier`]s or [`Node::ExportSpecifier`]s.
    pub specifiers: NodeList,
    /// The module specifier, or [`NodeId::NONE`] for an `export { … }` without `from`.
    pub source: NodeId,
    /// The `with { … }` clause, as [`Node::ImportAttribute`]s.
    pub attributes: NodeList,
    /// For `export`, the declaration it applies to, or [`NodeId::NONE`].
    pub declaration: NodeId,
    /// For `export * as ns`, the name. [`Atom::EMPTY`] otherwise.
    pub exported: Atom,
    /// How far the import goes.
    pub phase: ImportPhase,
    /// For `export * from "m"`, where the `*` is, for an error that names it.
    pub star: Span,
}

/// The phase of an `import`, how much of the module it asks for.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
#[cfg_attr(feature = "cache", derive(wincode::SchemaRead, wincode::SchemaWrite))]
pub enum ImportPhase {
    /// `import x from "m"`, loaded, linked and evaluated with everything else.
    #[default]
    Evaluation,
    /// `import defer * as ns from "m"`, evaluated when its exports are first asked for.
    Defer,
    /// `import source x from "m"`, not evaluated, binding the module's source.
    Source,
}

impl Default for ModuleDecl {
    fn default() -> Self {
        Self {
            specifiers: NodeList::EMPTY,
            source: NodeId::NONE,
            attributes: NodeList::EMPTY,
            declaration: NodeId::NONE,
            exported: Atom::EMPTY,
            phase: ImportPhase::Evaluation,
            star: Span::default(),
        }
    }
}

/// Which implicit bindings the arrows and `eval`s in a class's field initializers may use.
///
/// One set for instance fields, one for static fields and blocks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct FieldImplicit {
    /// What the instance fields capture, as [`implicit_field_bit`]s.
    pub instance: u8,
    /// What the static fields and `static` blocks capture.
    pub statics: u8,
}

impl FieldImplicit {
    /// `this`.
    pub(crate) const THIS: u8 = 1;
    /// `new.target`.
    pub(crate) const NEW_TARGET: u8 = 2;
    /// The home object `super.x` looks above.
    pub(crate) const SUPER: u8 = 4;
    /// Everything a field can capture, what a direct `eval` in one may ask for.
    pub(crate) const ALL: u8 = Self::THIS | Self::NEW_TARGET | Self::SUPER;
}

/// The bit of an implicit binding a field has, zero for any other name.
#[must_use]
pub const fn implicit_field_bit(atom: Atom) -> u8 {
    if atom.index() == Atom::THIS.index() {
        FieldImplicit::THIS
    } else if atom.index() == Atom::NEW_TARGET.index() {
        FieldImplicit::NEW_TARGET
    } else if atom.index() == Atom::SUPER.index() {
        FieldImplicit::SUPER
    } else {
        0
    }
}

/// Everything about a class that does not fit in a node.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct Class {
    /// The declared name, or [`Atom::EMPTY`].
    pub name: Atom,
    /// Where the name was written.
    pub name_span: Span,
    /// The `extends` clause, or [`NodeId::NONE`].
    pub super_class: NodeId,
    /// The members, [`Node::MethodDef`], [`Node::PropertyDef`] and [`Node::StaticBlock`].
    pub body: NodeList,
    /// The whole class.
    pub span: Span,
    /// A declaration rather than an expression.
    pub declaration: bool,
    /// What its field initializers capture for the arrows and `eval`s in them.
    pub implicit: FieldImplicit,
}

/// Marks a length in [`Ast::strings`] whose units are in [`Ast::str_units`].
const WIDE_TEXT: u32 = 1 << 31;

/// A parsed program.
#[derive(Debug)]
pub struct Ast {
    nodes: Chunks<Node>,
    spans: Chunks<Span>,
    lists: Vec<NodeId>,
    /// String literals' values, in [`Ast::str_bytes`], or [`Ast::str_units`] where wide.
    ///
    /// The top bit of a length marks the wide ones.
    strings: Vec<(u32, u32)>,
    str_bytes: Vec<u8>,
    str_units: Vec<u16>,
    numbers: Vec<f64>,
    funcs: Vec<Func>,
    classes: Vec<Class>,
    modules: Vec<ModuleDecl>,
    /// The [`Node::Program`] at the top, once parsing finishes.
    root: NodeId,
    /// Whether the whole program is strict, a module, or a script with a `"use strict"` prologue.
    strict: bool,
    /// Whether the text has a tagged template.
    tagged_templates: bool,
    /// The captured and free names of every function, back to back ([`Func::captured`]).
    names: Vec<Atom>,
    /// What the scope analysis settled for the program's own top level.
    top: crate::scope::Settled,
    /// The records of the functions dropped as they were read ([`Skip`]).
    skips: Skips,
    /// Every name the program's text writes, sorted ([`Ast::assigned`]).
    assigned: Box<[Atom]>,
    /// One bit per node, set for nodes written inside parentheses.
    ///
    /// For early errors like `(a = b) = 1` and for function naming.
    parenthesized: Vec<u64>,
    /// What a `//# sourceURL=` comment called it, the name its frames print.
    source_url: Option<Box<str>>,
    /// Where a `//# sourceMappingURL=` comment said its source map is.
    source_mapping_url: Option<Box<str>>,
}

/// Where each arena stood, for a dropped body to give back to.
#[derive(Clone, Copy, Debug)]
pub(crate) struct AstMark {
    nodes: usize,
    lists: usize,
    strings: usize,
    str_bytes: usize,
    str_units: usize,
    numbers: usize,
    funcs: usize,
    classes: usize,
    names: usize,
}

impl AstMark {
    /// Whether node `id` was pushed at or after this mark.
    #[inline]
    #[must_use]
    pub(crate) fn holds(self, id: NodeId) -> bool {
        id.0 as usize >= self.nodes
    }
}

impl Ast {
    /// An empty tree.
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            nodes: Chunks::new(),
            spans: Chunks::new(),
            lists: Vec::new(),
            strings: Vec::new(),
            str_bytes: Vec::new(),
            str_units: Vec::new(),
            numbers: Vec::new(),
            funcs: Vec::new(),
            classes: Vec::new(),
            modules: Vec::new(),
            parenthesized: Vec::new(),
            source_url: None,
            source_mapping_url: None,
            root: NodeId::NONE,
            strict: false,
            tagged_templates: false,
            names: Vec::new(),
            top: crate::scope::Settled::default(),
            skips: Skips::default(),
            assigned: Box::default(),
        }
    }

    /// Whether the program as a whole runs in strict mode.
    #[inline]
    #[must_use]
    pub const fn is_strict(&self) -> bool {
        self.strict
    }

    /// Records the program's strictness, once the prologue has been read.
    pub(crate) const fn set_strict(&mut self, strict: bool) {
        self.strict = strict;
    }

    /// Whether the text has a tagged template anywhere, in a function dropped as it was read too.
    #[must_use]
    pub const fn has_tagged_template(&self) -> bool {
        self.tagged_templates
    }

    /// Records a tagged template, as it is read.
    pub(crate) const fn note_tagged_template(&mut self) {
        self.tagged_templates = true;
    }

    /// What a `//# sourceURL=` comment in the text called it.
    #[must_use]
    pub fn source_url(&self) -> Option<&str> {
        self.source_url.as_deref()
    }

    /// Records what a `//# sourceURL=` comment called the text, once all of it has been read.
    pub(crate) fn set_source_url(&mut self, url: Option<String>) {
        self.source_url = url.map(String::into_boxed_str);
    }

    /// Where a `//# sourceMappingURL=` comment in the text said its source map is.
    #[must_use]
    pub fn source_mapping_url(&self) -> Option<&str> {
        self.source_mapping_url.as_deref()
    }

    /// Records where a `//# sourceMappingURL=` comment said the map is, once all text is read.
    pub(crate) fn set_source_mapping_url(&mut self, url: Option<String>) {
        self.source_mapping_url = url.map(String::into_boxed_str);
    }

    /// Notes that a node was written inside parentheses.
    pub(crate) fn set_parenthesized(&mut self, id: NodeId) {
        let at = id.0 as usize;
        if at / 64 >= self.parenthesized.len() {
            self.parenthesized.resize(at / 64 + 1, 0);
        }
        self.parenthesized[at / 64] |= 1 << (at % 64);
    }

    /// Whether the expression `id` was written in parentheses.
    #[must_use]
    pub fn is_parenthesized(&self, id: NodeId) -> bool {
        let at = id.0 as usize;
        self.parenthesized
            .get(at / 64)
            .is_some_and(|word| word & (1 << (at % 64)) != 0)
    }

    /// Where every arena stands now.
    #[must_use]
    pub(crate) fn mark(&self) -> AstMark {
        AstMark {
            nodes: self.nodes.len(),
            lists: self.lists.len(),
            strings: self.strings.len(),
            str_bytes: self.str_bytes.len(),
            str_units: self.str_units.len(),
            numbers: self.numbers.len(),
            funcs: self.funcs.len(),
            classes: self.classes.len(),
            names: self.names.len(),
        }
    }

    /// Drops everything pushed since `mark`, keeping the arenas' memory.
    pub(crate) fn truncate(&mut self, mark: AstMark) {
        self.nodes.truncate(mark.nodes);
        self.spans.truncate(mark.nodes);
        self.lists.truncate(mark.lists);
        self.strings.truncate(mark.strings);
        self.str_bytes.truncate(mark.str_bytes);
        self.str_units.truncate(mark.str_units);
        self.numbers.truncate(mark.numbers);
        self.funcs.truncate(mark.funcs);
        self.classes.truncate(mark.classes);
        self.names.truncate(mark.names);
        let words = mark.nodes.div_ceil(64);
        if self.parenthesized.len() > words {
            self.parenthesized.truncate(words);
        }
        if !mark.nodes.is_multiple_of(64)
            && let Some(last) = self.parenthesized.get_mut(mark.nodes / 64)
        {
            *last &= (1 << (mark.nodes % 64)) - 1;
        }
    }

    /// How many nodes have been pushed since `mark`.
    #[inline]
    #[must_use]
    pub(crate) fn grown_since(&self, mark: AstMark) -> usize {
        self.nodes.len().saturating_sub(mark.nodes)
    }

    /// The current mark, with the node count set to just before `node`.
    #[must_use]
    pub(crate) fn mark_before(&self, node: NodeId) -> AstMark {
        AstMark {
            nodes: (node.0 as usize).min(self.nodes.len()),
            ..self.mark()
        }
    }

    /// An empty tree sized for a source of `source_len` bytes.
    #[must_use]
    pub(crate) fn with_source_len(source_len: usize) -> Self {
        Self {
            lists: Vec::with_capacity(source_len / 30 + 16),
            ..Self::new()
        }
    }

    /// The tree the parser starts from when it has nothing to say.
    #[must_use]
    pub fn empty() -> Self {
        Self::new()
    }

    /// The top of the tree, a [`Node::Program`].
    #[inline]
    #[must_use]
    pub fn root(&self) -> NodeId {
        self.root
    }

    /// Records the top of the tree.
    pub(crate) fn set_root(&mut self, root: NodeId) {
        self.root = root;
    }

    /// How many nodes there are.
    #[inline]
    #[must_use]
    pub(crate) fn len(&self) -> usize {
        self.nodes.len()
    }

    /// Adds a node and returns its handle.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion nodes.
    #[inline]
    pub(crate) fn push(&mut self, node: Node, span: Span) -> NodeId {
        let id =
            NodeId(u32::try_from(self.nodes.len()).expect("a program with four billion nodes"));
        self.nodes.push(node);
        self.spans.push(span);
        id
    }

    /// Stores names from the scope analysis and returns their range.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion names.
    pub(crate) fn push_names(&mut self, names: &[Atom]) -> (u32, u32) {
        let start = u32::try_from(self.names.len()).expect("four billion names");
        for &name in names {
            self.names.push(name);
        }
        (start, names.len() as u32)
    }

    /// The names a `(start, len)` range of the scope analysis covers.
    #[inline]
    #[must_use]
    pub fn names(&self, (start, len): (u32, u32)) -> &[Atom] {
        &self.names[start as usize..(start + len) as usize]
    }

    /// One name of the arena.
    #[inline]
    #[must_use]
    pub fn name_at(&self, at: u32) -> Atom {
        self.names[at as usize]
    }

    /// What the scope analysis settled for the top level, captured names and direct `eval`.
    #[must_use]
    pub fn top(&self) -> crate::scope::Settled {
        self.top
    }

    /// Records it.
    pub(crate) fn set_top(&mut self, top: crate::scope::Settled) {
        self.top = top;
    }

    /// Every name the program writes anywhere, sorted.
    ///
    /// Empty for a function's text read again.
    #[must_use]
    pub fn assigned(&self) -> &[Atom] {
        &self.assigned
    }

    /// Records them.
    pub(crate) fn set_assigned(&mut self, assigned: Box<[Atom]>) {
        self.assigned = assigned;
    }

    /// The records of the functions dropped as they were read.
    #[must_use]
    pub fn skips(&self) -> &Skips {
        &self.skips
    }

    /// The same, mutably, for the parser that writes them.
    pub fn skips_mut(&mut self) -> &mut Skips {
        &mut self.skips
    }

    /// Takes the records, which outlive the tree until every body is compiled.
    pub fn take_skips(&mut self) -> Skips {
        let mut skips = std::mem::take(&mut self.skips);
        // They live as long as the program, so drop the spare capacity.
        skips.records.shrink_to_fit();
        skips.names.shrink_to_fit();
        skips
    }

    /// Replaces a node in place, keeping its handle.
    ///
    /// For `(a, b)`, an expression until a `=>` makes it a parameter list.
    pub(crate) fn replace(&mut self, id: NodeId, node: Node) {
        self.nodes.set(id.0 as usize, node);
    }

    /// The node behind a handle.
    ///
    /// # Panics
    /// If the handle is [`NodeId::NONE`] or came from another tree.
    #[inline]
    #[must_use]
    pub fn node(&self, id: NodeId) -> Node {
        self.nodes.at(id.0 as usize)
    }

    /// The node behind a handle, or `None` for [`NodeId::NONE`].
    #[inline]
    #[must_use]
    pub fn get(&self, id: NodeId) -> Option<Node> {
        self.nodes.get(id.0 as usize)
    }

    /// Where a node came from.
    #[inline]
    #[must_use]
    pub fn span(&self, id: NodeId) -> Span {
        if id.is_none() {
            Span::default()
        } else {
            self.spans.at(id.0 as usize)
        }
    }

    /// Stores a run of children and returns a handle to it.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion children in its lists.
    pub(crate) fn push_list(&mut self, children: &[NodeId]) -> NodeList {
        if children.is_empty() {
            return NodeList::EMPTY;
        }
        let start = u32::try_from(self.lists.len()).expect("a program with four billion children");
        room_for(&mut self.lists, children.len());
        // One at a time, as most lists are short and a slice copy calls `memmove`.
        for &child in children {
            self.lists.push(child);
        }
        NodeList {
            start,
            len: children.len() as u32,
        }
    }

    /// The children behind a handle.
    #[inline]
    #[must_use]
    pub fn list(&self, list: NodeList) -> &[NodeId] {
        &self.lists[list.start as usize..list.start as usize + list.len as usize]
    }

    /// Stores a string literal's value, one byte per unit where every unit fits in one.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion string literals.
    pub(crate) fn push_str(&mut self, text: TextRef<'_>) -> StrId {
        let id = StrId(u32::try_from(self.strings.len()).expect("four billion string literals"));
        let at = |len: usize| u32::try_from(len).expect("four gigabytes of string literals");
        let entry = match text {
            TextRef::Latin1(bytes) => {
                let start = at(self.str_bytes.len());
                self.str_bytes.extend_from_slice(bytes);
                (start, at(bytes.len()))
            }
            TextRef::Utf16(units) if units.iter().all(|&unit| unit <= 0xff) => {
                let start = at(self.str_bytes.len());
                self.str_bytes.extend(units.iter().map(|&unit| unit as u8));
                (start, at(units.len()))
            }
            TextRef::Utf16(units) => {
                let start = at(self.str_units.len());
                self.str_units.extend_from_slice(units);
                (start, at(units.len()) | WIDE_TEXT)
            }
        };
        self.strings.push(entry);
        id
    }

    /// The value behind a string handle.
    ///
    /// # Panics
    /// If the handle is [`StrId::NONE`].
    #[inline]
    #[must_use]
    pub fn text(&self, id: StrId) -> TextRef<'_> {
        let (start, len) = self.strings[id.0 as usize];
        let start = start as usize;
        if len & WIDE_TEXT == 0 {
            TextRef::Latin1(&self.str_bytes[start..start + len as usize])
        } else {
            TextRef::Utf16(&self.str_units[start..start + (len & !WIDE_TEXT) as usize])
        }
    }

    /// Stores a numeric literal that would not fit inline.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion numeric literals.
    pub(crate) fn push_number(&mut self, value: f64) -> NumId {
        let id = NumId(u32::try_from(self.numbers.len()).expect("four billion numeric literals"));
        self.numbers.push(value);
        id
    }

    /// The value behind a number handle.
    #[inline]
    #[must_use]
    pub fn number(&self, id: NumId) -> f64 {
        self.numbers[id.0 as usize]
    }

    /// The value of any numeric literal node, however it was stored.
    #[must_use]
    pub fn numeric_value(&self, id: NodeId) -> Option<f64> {
        match self.get(id)? {
            Node::SmallInt(n) => Some(f64::from(n)),
            Node::Number(n) => Some(self.number(n)),
            _ => None,
        }
    }

    /// Stores a function's shape.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion functions.
    pub(crate) fn push_func(&mut self, func: Func) -> FuncId {
        let id = FuncId(u32::try_from(self.funcs.len()).expect("four billion functions"));
        self.funcs.push(func);
        id
    }

    /// A function's shape.
    #[inline]
    #[must_use]
    pub fn func(&self, id: FuncId) -> &Func {
        &self.funcs[id.0 as usize]
    }

    /// A function's shape, mutably, the parser fills in flags it only learns at the end.
    pub(crate) fn func_mut(&mut self, id: FuncId) -> &mut Func {
        &mut self.funcs[id.0 as usize]
    }

    /// How many functions the program contains.
    #[inline]
    #[must_use]
    pub fn func_count(&self) -> usize {
        self.funcs.len()
    }

    /// Stores a class's shape.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion classes.
    pub(crate) fn push_class(&mut self, class: Class) -> ClassId {
        let id = ClassId(u32::try_from(self.classes.len()).expect("four billion classes"));
        self.classes.push(class);
        id
    }

    /// A class's shape.
    #[inline]
    #[must_use]
    pub fn class(&self, id: ClassId) -> &Class {
        &self.classes[id.0 as usize]
    }

    /// Stores a module declaration's shape.
    ///
    /// # Panics
    /// Panics when the tree already holds four billion module declarations.
    pub(crate) fn push_module_decl(&mut self, decl: ModuleDecl) -> ModuleId {
        let id =
            ModuleId(u32::try_from(self.modules.len()).expect("four billion module declarations"));
        self.modules.push(decl);
        id
    }

    /// A module declaration's shape.
    #[inline]
    #[must_use]
    pub fn module_decl(&self, id: ModuleId) -> &ModuleDecl {
        &self.modules[id.0 as usize]
    }

    /// How many nodes the tree holds.
    #[must_use]
    pub fn nodes_len(&self) -> usize {
        self.nodes.len()
    }

    /// The tree's bytes by arena, named by [`Ast::PART_NAMES`].
    #[must_use]
    pub fn memory_parts(&self) -> [usize; 9] {
        [
            self.nodes.memory(),
            self.spans.memory(),
            self.lists.capacity() * size_of::<NodeId>(),
            self.numbers.capacity() * size_of::<f64>(),
            self.funcs.capacity() * size_of::<Func>(),
            self.classes.capacity() * size_of::<Class>(),
            self.modules.capacity() * size_of::<ModuleDecl>(),
            self.strings.capacity() * size_of::<(u32, u32)>()
                + self.str_bytes.capacity()
                + self.str_units.capacity() * 2,
            self.parenthesized.capacity() * size_of::<u64>(),
        ]
    }

    /// The names of what [`Ast::memory_parts`] returns.
    pub const PART_NAMES: [&'static str; 9] = [
        "nodes",
        "spans",
        "lists",
        "numbers",
        "functions",
        "classes",
        "modules",
        "strings",
        "parenthesised",
    ];

    /// How many bytes the tree occupies.
    #[must_use]
    pub fn memory(&self) -> usize {
        self.nodes.memory()
            + self.spans.memory()
            + self.lists.capacity() * size_of::<NodeId>()
            + self.numbers.capacity() * size_of::<f64>()
            + self.funcs.capacity() * size_of::<Func>()
            + self.classes.capacity() * size_of::<Class>()
            + self.modules.capacity() * size_of::<ModuleDecl>()
            + self.strings.capacity() * size_of::<(u32, u32)>()
            + self.str_bytes.capacity()
            + self.str_units.capacity() * 2
            + self.names.capacity() * size_of::<Atom>()
    }
}

impl Default for Ast {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_code_cache_may_name_every_function_flag() {
        // Every flag must survive `from_known_bits`, or a code cache holding it is refused.
        let all = [
            FuncFlags::ASYNC,
            FuncFlags::GENERATOR,
            FuncFlags::ARROW,
            FuncFlags::EXPRESSION_BODY,
            FuncFlags::METHOD,
            FuncFlags::GETTER,
            FuncFlags::SETTER,
            FuncFlags::CONSTRUCTOR,
            FuncFlags::STRICT,
            FuncFlags::SIMPLE_PARAMS,
            FuncFlags::USES_ARGUMENTS,
            FuncFlags::USES_DIRECT_EVAL,
            FuncFlags::DECLARATION,
            FuncFlags::ENCLOSES_EVAL,
            FuncFlags::USES_SUPER,
        ];
        let mut every = FuncFlags::empty();
        for flag in all {
            assert_eq!(
                FuncFlags::from_known_bits(flag.bits()),
                Some(flag),
                "{flag:?}"
            );
            every.insert(flag);
        }
        assert_eq!(FuncFlags::from_known_bits(every.bits()), Some(every));
        assert_eq!(every.bits(), FuncFlags::KNOWN, "no flag unnamed here");
        assert_eq!(FuncFlags::from_known_bits(every.bits() + 1), None);
    }

    #[test]
    fn a_node_stays_small() {
        // Four `u32`s and a discriminant. Growing it costs every program memory.
        assert_eq!(size_of::<Node>(), 20);
        assert_eq!(align_of::<Node>(), 4);
    }

    #[test]
    fn absent_children_are_a_sentinel_not_an_option() {
        assert!(NodeId::NONE.is_none());
        assert_eq!(size_of::<NodeId>(), 4);
        assert_eq!(size_of::<Option<NodeId>>(), 8);
    }

    #[test]
    fn lists_are_contiguous() {
        let mut ast = Ast::new();
        let a = ast.push(Node::Null, Span::new(0, 4));
        let b = ast.push(Node::This, Span::new(5, 9));
        let list = ast.push_list(&[a, b]);
        assert_eq!(ast.list(list), [a, b]);
        assert_eq!(ast.list(NodeList::EMPTY), []);
    }

    #[test]
    fn a_span_is_kept_beside_the_node_not_inside_it() {
        let mut ast = Ast::new();
        let id = ast.push(Node::SmallInt(7), Span::new(3, 4));
        assert_eq!(ast.node(id), Node::SmallInt(7));
        assert_eq!(ast.span(id), Span::new(3, 4));
        assert_eq!(ast.span(NodeId::NONE), Span::default());
    }

    #[test]
    fn compound_assignment_knows_its_operator() {
        assert_eq!(AssignOp::Add.to_binary(), Some(BinaryOp::Add));
        assert_eq!(AssignOp::Assign.to_binary(), None);
        assert_eq!(AssignOp::Or.to_binary(), None);
        assert!(AssignOp::Nullish.is_logical());
        assert!(!AssignOp::Add.is_logical());
    }
}
