// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The expression a failed operation was written as, the call printer.
//!
//! `o.foo is not a function` names the expression written. The failing instruction's span finds
//! the node in a reparse of the kept source, printed as `o.f(...).g` or `(intermediate value).x`.
//! The compiler gives those instructions the same positions, so a trace's place matches.

use rockjumper_syntax::ast::{
    Ast, BinaryOp, Func, FuncFlags, LogicalOp, Node, NodeId, PropKind, UnaryOp, UpdateOp,
};
use rockjumper_syntax::{Atom, Interner};

use super::Message;
use crate::bytecode::{CodeFlags, Instr};
use crate::engine::Engine;
use crate::heap::object::PropertyKey;
use crate::value::Value;

/// What the printer found besides the text, choosing the template.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Hint {
    /// Neither, the template the caller had in mind.
    #[default]
    None,
    /// The subject of a `for…of`, a spread or an array pattern.
    NormalIterator,
    /// The subject of a `for await…of`, or a `yield*` in an async generator.
    AsyncIterator,
    /// A call that is itself the subject of an iteration, `for (x of f())`.
    CallAndNormalIterator,
    /// The same, iterated asynchronously.
    CallAndAsyncIterator,
}

impl Hint {
    /// The template an error is reported with, the hint considered.
    const fn template(self, default: Message) -> Message {
        match self {
            Self::None => default,
            Self::NormalIterator => Message::NotIterable,
            Self::AsyncIterator => Message::NotAsyncIterable,
            Self::CallAndNormalIterator => Message::NotCallableOrIterable,
            Self::CallAndAsyncIterator => Message::NotCallableOrAsyncIterable,
        }
    }
}

/// What a destructured value came from.
#[derive(Clone, Copy, Debug)]
enum Assigned {
    /// An expression the program wrote.
    Node(NodeId),
    /// A temporary of the parser's.
    Temporary(Temporary),
    /// A parameter with a default, printing as the three parts of a conditional.
    Defaulted(NodeId),
}

/// A value the parser holds in its own variable while a pattern takes it apart.
#[derive(Clone, Copy, Debug)]
enum Temporary {
    For,
    Catch,
    Parameter,
}

impl Temporary {
    /// The variable's name, which is what a message about the pattern names.
    const fn name(self) -> &'static str {
        match self {
            Self::For => ".for",
            Self::Catch => ".catch",
            Self::Parameter => "",
        }
    }
}

/// The position nothing is at.
const NOWHERE: u32 = u32::MAX;

/// What the printer found, the text, the hint, and a failed destructuring's or spread's parts.
#[derive(Debug, Default)]
struct Printed {
    text: String,
    hint: Hint,
    /// The found object pattern's first name, and whether it is a whole target.
    pattern: Option<(FirstName, bool)>,
    /// Whether a call's trailing spread argument was printed.
    spread_argument: bool,
    /// Where that argument is, where its error is shown.
    spread_at: u32,
    /// Where the value an object pattern failed to destructure is placed.
    destructured_at: u32,
    /// Whether the call spreads an argument before its last, which becomes `Reflect.apply`.
    non_final_spread: bool,
}

/// The printer, one source-order walk for the node at `position`, printed.
struct Printer<'a> {
    ast: &'a Ast,
    interner: &'a Interner,
    position: u32,
    /// Printing a found call's trailing spread instead of its callee.
    spread_arguments: bool,
    found: bool,
    done: bool,
    prints: usize,
    text: String,
    is_call_error: bool,
    is_iterator_error: bool,
    is_async_iterator_error: bool,
    spread_argument: bool,
    spread_at: u32,
    destructured_at: u32,
    non_final_spread: bool,
    pattern: Option<(FirstName, bool)>,
    /// Whether the walked function is async, making a `yield*` an async iteration.
    asynchronous: bool,
    /// The nodes found to be no literal, so a long chain is read once and not again at each level
    /// of it.
    no_literal: std::cell::RefCell<rustc_hash::FxHashSet<NodeId>>,
}

/// A literal as the parser leaves one, its number arithmetic folded and strings joined.
#[derive(Clone, Debug)]
enum Literal {
    Number(f64),
    /// A string, and whether it was joined, joined strings not internalized, so `o["ab"]` prints.
    String(String, bool),
    Bool(bool),
    Null,
    /// A `BigInt`, which prints nothing. Whether it is non-zero, for `!`.
    BigInt(bool),
}

impl Literal {
    /// `ToBoolean`, for `!` of a literal, folded to a boolean literal.
    fn truthy(&self) -> bool {
        match self {
            Self::Number(value) => *value != 0.0 && !value.is_nan(),
            Self::String(text, _) => !text.is_empty(),
            Self::Bool(value) | Self::BigInt(value) => *value,
            Self::Null => false,
        }
    }
}

/// An operand of a binary operation.
enum Operand {
    Node(NodeId),
    Literal(Literal),
}

/// Where a node is placed, as a call at its name or `(`.
pub(crate) fn v8_position(ast: &Ast, node: NodeId) -> u32 {
    match ast.get(node) {
        Some(Node::Call { position, .. }) => position,
        Some(
            Node::Member { position, .. }
            | Node::Binary { position, .. }
            | Node::Assign { position, .. }
            | Node::Update { position, .. },
        ) => position,
        Some(Node::TaggedTemplate { quasi, .. }) => ast.span(quasi).start,
        Some(_) => ast.span(node).start,
        None => NOWHERE,
    }
}

/// Where an object pattern's destructuring check is placed, at its first read's target.
///
/// A report of it shows the initializer instead.
pub(crate) fn pattern_position(ast: &Ast, pattern: NodeId) -> u32 {
    let start = ast.span(pattern).start;
    let Some(Node::ObjectPattern(items) | Node::Object(items)) = ast.get(pattern) else {
        return start;
    };
    match ast.list(items).first().and_then(|&first| ast.get(first)) {
        Some(Node::Property {
            value,
            computed: false,
            ..
        }) => {
            let target = match ast.get(value) {
                Some(Node::AssignPattern { left, .. }) => left,
                _ => value,
            };
            v8_position(ast, target)
        }
        _ => start,
    }
}

/// The text an operator is printed as.
const fn binary_text(op: BinaryOp) -> &'static str {
    match op {
        BinaryOp::EqEq => "==",
        BinaryOp::NotEq => "!=",
        BinaryOp::EqEqEq => "===",
        BinaryOp::NotEqEq => "!==",
        BinaryOp::Lt => "<",
        BinaryOp::LtEq => "<=",
        BinaryOp::Gt => ">",
        BinaryOp::GtEq => ">=",
        BinaryOp::Shl => "<<",
        BinaryOp::Shr => ">>",
        BinaryOp::UShr => ">>>",
        BinaryOp::Add => "+",
        BinaryOp::Sub => "-",
        BinaryOp::Mul => "*",
        BinaryOp::Div => "/",
        BinaryOp::Rem => "%",
        BinaryOp::Pow => "**",
        BinaryOp::BitOr => "|",
        BinaryOp::BitXor => "^",
        BinaryOp::BitAnd => "&",
        BinaryOp::In => "in",
        BinaryOp::Instanceof => "instanceof",
    }
}

/// An operator as the tree has it, its text, and whether its chains collapse.
fn operator(ast: &Ast, node: NodeId) -> Option<(&'static str, bool)> {
    match ast.get(node)? {
        Node::Binary { op, .. } => {
            let comparison = matches!(
                op,
                BinaryOp::EqEq
                    | BinaryOp::NotEq
                    | BinaryOp::EqEqEq
                    | BinaryOp::NotEqEq
                    | BinaryOp::Lt
                    | BinaryOp::LtEq
                    | BinaryOp::Gt
                    | BinaryOp::GtEq
                    | BinaryOp::In
                    | BinaryOp::Instanceof
            );
            Some((binary_text(op), !comparison && op != BinaryOp::Pow))
        }
        Node::Logical { op, .. } => Some((
            match op {
                LogicalOp::And => "&&",
                LogicalOp::Or => "||",
                LogicalOp::Nullish => "??",
            },
            true,
        )),
        Node::Sequence(_) => Some((",", true)),
        _ => None,
    }
}

impl<'a> Printer<'a> {
    fn new(ast: &'a Ast, interner: &'a Interner, position: u32, spread_arguments: bool) -> Self {
        Self {
            ast,
            interner,
            position,
            spread_arguments,
            found: false,
            done: false,
            prints: 0,
            text: String::new(),
            is_call_error: false,
            is_iterator_error: false,
            is_async_iterator_error: false,
            spread_argument: false,
            spread_at: NOWHERE,
            destructured_at: NOWHERE,
            non_final_spread: false,
            pattern: None,
            asynchronous: false,
            no_literal: std::cell::RefCell::default(),
        }
    }

    /// Walks the function the position is in, the frame's function.
    fn print_program(mut self) -> Printed {
        let root = self.ast.root();
        let function = innermost_function(self.ast, root, self.position);
        self.visit(function.unwrap_or(root));
        let hint = match (
            self.is_call_error,
            self.is_iterator_error,
            self.is_async_iterator_error,
        ) {
            (true, true, _) => Hint::CallAndNormalIterator,
            (true, false, true) => Hint::CallAndAsyncIterator,
            (false, true, _) => Hint::NormalIterator,
            (false, false, true) => Hint::AsyncIterator,
            (_, false, false) => Hint::None,
        };
        Printed {
            text: self.text,
            hint,
            pattern: self.pattern,
            spread_argument: self.spread_argument,
            spread_at: self.spread_at,
            destructured_at: self.destructured_at,
            non_final_spread: self.non_final_spread,
        }
    }

    fn should_print(&self) -> bool {
        self.found && !self.done
    }

    fn print(&mut self, text: &str) {
        if self.should_print() {
            self.prints += 1;
            self.text.push_str(text);
        }
    }

    fn atom(&self, atom: Atom) -> String {
        self.interner.resolve(atom).to_string()
    }

    /// A node looked into while searching, printed once the position is found.
    fn find(&mut self, node: NodeId, print: bool) {
        if self.found {
            if print {
                let before = self.prints;
                self.visit(node);
                if before != self.prints {
                    return;
                }
            }
            self.print("(intermediate value)");
        } else {
            self.visit(node);
        }
    }

    fn find_list(&mut self, list: rockjumper_syntax::ast::NodeList) {
        for &node in self.ast.list(list) {
            self.find(node, false);
        }
    }

    /// A call's arguments, looked into only while searching.
    fn find_arguments(&mut self, list: rockjumper_syntax::ast::NodeList) {
        if self.found {
            return;
        }
        self.find_list(list);
    }

    fn visit(&mut self, node: NodeId) {
        let Some(held) = self.ast.get(node) else {
            return;
        };
        // A tree as deep as the stack allows was built by a parser that asks the same question.
        if !rockjumper_syntax::stack_left() {
            self.done = true;
            return;
        }
        if let Some(literal) = self.literal(node) {
            self.print_literal(&literal);
            return;
        }
        match held {
            Node::Ident(name) => {
                let name = self.atom(name);
                self.print(&name);
            }
            Node::PrivateName(name) => {
                let name = format!("#{}", self.atom(name));
                self.print(&name);
            }
            Node::Regex(pattern, flags) => {
                let pattern = self.ast.text(pattern).to_string();
                // In the alphabet's order.
                let flags = self.ast.text(flags).to_string();
                let mut sorted: Vec<char> = flags.chars().collect();
                sorted.sort_unstable();
                self.print("/");
                self.print(&pattern);
                self.print("/");
                for flag in sorted {
                    self.print(flag.encode_utf8(&mut [0; 4]));
                }
            }
            Node::This => self.print("this"),
            // `super.x`'s object is a reference that prints nothing. `super()`'s callee does.
            Node::Super => {}
            Node::MetaProperty { meta, .. } if meta == Atom::NEW => self.print(".new.target"),
            Node::Template { exprs, .. } => {
                for &substitution in self.ast.list(exprs) {
                    self.find(substitution, true);
                }
            }
            Node::TaggedTemplate { tag, quasi } => {
                let Some(Node::Template { exprs, .. }) = self.ast.get(quasi) else {
                    return;
                };
                self.visit_call(tag, exprs, v8_position(self.ast, node));
            }
            Node::Array(items) | Node::ArrayPattern(items) => self.visit_array(items),
            Node::Object(items) | Node::ObjectPattern(items) => {
                // A pattern nested in another, found at its position, reported as the read of its
                // first property, which needs the name and nothing printed.
                if !self.found
                    && matches!(held, Node::ObjectPattern(_))
                    && pattern_position(self.ast, node) == self.position
                {
                    self.pattern = Some((self.first_name(node), false));
                }
                self.print("{");
                for &item in self.ast.list(items) {
                    match self.ast.get(item) {
                        Some(Node::Property { value, .. }) => self.find(value, false),
                        Some(Node::Spread(argument) | Node::RestElement(argument)) => {
                            self.find(argument, false);
                        }
                        _ => {}
                    }
                }
                self.print("}");
            }
            Node::Spread(argument) | Node::RestElement(argument) => {
                self.print("(...");
                self.find(argument, true);
                self.print(")");
            }
            Node::Unary { op, argument } => {
                let (text, spaced) = match op {
                    UnaryOp::Neg => ("-", false),
                    UnaryOp::Plus => ("+", false),
                    UnaryOp::Not => ("!", false),
                    UnaryOp::BitNot => ("~", false),
                    UnaryOp::Typeof => ("typeof", true),
                    UnaryOp::Void => ("void", true),
                    UnaryOp::Delete => ("delete", true),
                };
                self.print("(");
                self.print(text);
                if spaced {
                    self.print(" ");
                }
                self.find(argument, true);
                self.print(")");
            }
            Node::Update {
                op,
                prefix,
                argument,
                ..
            } => {
                let text = if op == UpdateOp::Inc { "++" } else { "--" };
                self.print("(");
                if prefix {
                    self.print(text);
                }
                self.find(argument, true);
                if !prefix {
                    self.print(text);
                }
                self.print(")");
            }
            Node::Binary { .. } | Node::Logical { .. } | Node::Sequence(_) => {
                self.visit_operation(node);
            }
            Node::Assign { target, value, .. } => {
                self.visit_assignment(target, Assigned::Node(value), false);
            }
            Node::AssignPattern { left, right } => {
                self.visit_assignment(left, Assigned::Node(right), false);
            }
            Node::Conditional {
                test,
                consequent,
                alternate,
            } => {
                self.find(test, false);
                self.find(consequent, false);
                // `a ? b : c ? d : e` is one chain, every part of it found in turn.
                let mut alternate = alternate;
                while let Some(Node::Conditional {
                    test,
                    consequent,
                    alternate: next,
                }) = self.ast.get(alternate)
                    && !self.ast.is_parenthesized(alternate)
                {
                    self.find(test, false);
                    self.find(consequent, false);
                    alternate = next;
                }
                self.find(alternate, false);
            }
            Node::Member {
                object,
                property,
                computed,
                optional,
                ..
            } => {
                let key = if computed {
                    self.literal(property)
                } else {
                    None
                };
                let name = match (computed, self.ast.get(property)) {
                    (false, Some(Node::Ident(name))) => Some(self.atom(name)),
                    (true, _) => match key {
                        Some(Literal::String(text, false)) => Some(text),
                        _ => None,
                    },
                    _ => None,
                };
                self.find(object, true);
                if let Some(name) = name {
                    if optional {
                        self.print("?");
                    }
                    self.print(".");
                    if self.should_print() {
                        self.print(&name);
                    }
                } else {
                    if optional {
                        self.print("?.");
                    }
                    self.print("[");
                    self.find(property, true);
                    self.print("]");
                }
            }
            Node::Call {
                callee,
                arguments,
                position,
                ..
            } => {
                if matches!(self.ast.get(callee), Some(Node::Super)) {
                    // `super(…)`, whose callee prints.
                    self.visit_call_of(Callee::Super, arguments, position);
                } else {
                    self.visit_call(callee, arguments, position);
                }
            }
            Node::New { callee, arguments } => {
                self.visit_new(callee, arguments, self.ast.span(node).start);
            }
            Node::OptionalChain(inner) => self.find(inner, false),
            Node::ImportCall {
                source,
                options,
                phase,
            } => {
                self.print("import");
                match phase {
                    rockjumper_syntax::ast::ImportPhase::Source => self.print(".source"),
                    rockjumper_syntax::ast::ImportPhase::Defer => self.print(".defer"),
                    rockjumper_syntax::ast::ImportPhase::Evaluation => {}
                }
                self.print("(");
                self.find(source, true);
                if options.is_some() {
                    self.print(", ");
                    self.find(options, true);
                }
                self.print(")");
            }
            Node::Function(id) => self.visit_function(node, self.ast.func(id)),
            Node::Class(id) => {
                let class = self.ast.class(id);
                let (super_class, body) = (class.super_class, class.body);
                if super_class.is_some() {
                    self.find(super_class, false);
                }
                for &member in self.ast.list(body) {
                    match self.ast.get(member) {
                        // The constructor is no member. A static block is not either.
                        Some(Node::MethodDef {
                            value,
                            kind,
                            key,
                            is_static,
                            computed,
                        }) => {
                            let constructor = kind == PropKind::Method
                                && !is_static
                                && !computed
                                && matches!(self.ast.get(key), Some(Node::Ident(name)) if name == Atom::CONSTRUCTOR);
                            if !constructor {
                                self.find(value, false);
                            }
                        }
                        // A field is a class literal member only where private or computed, but its
                        // value is searched.
                        Some(Node::PropertyDef {
                            key,
                            value,
                            computed,
                            ..
                        }) => {
                            let member =
                                computed || matches!(self.ast.get(key), Some(Node::PrivateName(_)));
                            if member || !self.found {
                                self.find(value, false);
                            }
                        }
                        Some(Node::StaticBlock(statements)) if !self.found => {
                            self.find_list(statements);
                        }
                        _ => {}
                    }
                }
            }
            Node::Yield { argument, delegate } => {
                if delegate && !self.found && self.position == v8_position(self.ast, argument) {
                    self.found = true;
                    if self.asynchronous {
                        self.is_async_iterator_error = true;
                    } else {
                        self.is_iterator_error = true;
                    }
                    self.print("yield* ");
                }
                if argument.is_some() {
                    self.find(argument, false);
                }
            }
            Node::Await(argument)
            | Node::Throw(argument)
            | Node::ExprStatement(argument)
            | Node::ExportDefault(argument) => {
                self.find(argument, false);
            }
            Node::Return(argument) => {
                if argument.is_some() {
                    self.find(argument, false);
                }
            }
            Node::Program(statements) | Node::Block(statements) | Node::StaticBlock(statements) => {
                self.find_list(statements);
            }
            Node::VarDecl { declarations, .. } => {
                for &declarator in self.ast.list(declarations) {
                    // A declaration with an initializer is an assignment. One without is nothing
                    // looked into.
                    if let Some(Node::VarDeclarator { id, init }) = self.ast.get(declarator)
                        && init.is_some()
                    {
                        self.visit_assignment(id, Assigned::Node(init), true);
                    }
                }
            }
            Node::If {
                test,
                consequent,
                alternate,
            } => {
                self.find(test, false);
                self.find(consequent, false);
                if alternate.is_some() {
                    self.find(alternate, false);
                }
            }
            Node::For {
                init,
                test,
                update,
                body,
            } => {
                for part in [init, test, update] {
                    if part.is_some() {
                        self.find(part, false);
                    }
                }
                self.find(body, false);
            }
            Node::ForInOf {
                left,
                right,
                body,
                of,
                is_await,
            } => {
                self.visit_for(left, right, body, of, is_await);
            }
            Node::While { test, body } => {
                self.find(test, false);
                self.find(body, false);
            }
            Node::DoWhile { body, test } => {
                self.find(body, false);
                self.find(test, false);
            }
            Node::With { object, body } => {
                self.find(object, false);
                self.find(body, false);
            }
            Node::Labeled { body, .. } => self.find(body, false),
            Node::Switch {
                discriminant,
                cases,
            } => {
                self.find(discriminant, false);
                for &case in self.ast.list(cases) {
                    if let Some(Node::SwitchCase { test, consequent }) = self.ast.get(case) {
                        if test.is_some() {
                            self.find(test, false);
                        }
                        self.find_list(consequent);
                    }
                }
            }
            Node::Try {
                block,
                handler,
                finalizer,
            } => {
                self.find(block, false);
                if let Some(Node::CatchClause { param, body }) = self.ast.get(handler) {
                    // A pattern caught into is `let pattern = .catch` in the block, one an object
                    // pattern's failure names, and an array pattern's does not.
                    if matches!(
                        self.ast.get(param),
                        Some(Node::ObjectPattern(_) | Node::ArrayPattern(_))
                    ) {
                        self.visit_assignment(param, Assigned::Temporary(Temporary::Catch), false);
                    }
                    self.find(body, false);
                }
                if finalizer.is_some() {
                    self.find(finalizer, false);
                }
            }
            Node::ExportNamed(id) => {
                let declaration = self.ast.module_decl(id).declaration;
                if declaration.is_some() {
                    self.find(declaration, false);
                }
            }
            _ => {}
        }
    }

    /// A literal, or `None` for anything that is not.
    ///
    /// A node found to be none is not read again. A chain the parser read in a loop is as long as
    /// its source, so the floor is asked too, and a chain past it is no literal.
    fn literal(&self, node: NodeId) -> Option<Literal> {
        if self.no_literal.borrow().contains(&node) || !rockjumper_syntax::stack_left() {
            return None;
        }
        let found = self.literal_of(node);
        if found.is_none() {
            self.no_literal.borrow_mut().insert(node);
        }
        found
    }

    /// [`Printer::literal`] worked out.
    fn literal_of(&self, node: NodeId) -> Option<Literal> {
        Some(match self.ast.get(node)? {
            Node::SmallInt(value) => Literal::Number(f64::from(value)),
            Node::Number(id) => Literal::Number(self.ast.number(id)),
            Node::Str(id) => Literal::String(self.ast.text(id).to_string(), false),
            // A template with no substitutions is a string literal.
            Node::Template { quasis, exprs } if exprs.is_empty() => {
                let first = *self.ast.list(quasis).first()?;
                let Some(Node::TemplateElement { cooked, .. }) = self.ast.get(first) else {
                    return None;
                };
                if !cooked.is_some() {
                    return None;
                }
                Literal::String(self.ast.text(cooked).to_string(), false)
            }
            Node::Bool(value) => Literal::Bool(value),
            Node::Null => Literal::Null,
            Node::BigInt(digits, _) => Literal::BigInt(
                self.ast
                    .text(digits)
                    .to_string()
                    .bytes()
                    .any(|digit| digit != b'0'),
            ),
            Node::Unary { op, argument } => {
                let operand = self.literal(argument)?;
                match (op, operand) {
                    (UnaryOp::Not, operand) => Literal::Bool(!operand.truthy()),
                    (UnaryOp::Plus, Literal::Number(value)) => Literal::Number(value),
                    (UnaryOp::Neg, Literal::Number(value)) => Literal::Number(-value),
                    (UnaryOp::BitNot, Literal::Number(value)) => {
                        Literal::Number(f64::from(!crate::numeric::to_int32(value)))
                    }
                    _ => return None,
                }
            }
            Node::Binary { .. } => {
                // Down the left operands in a loop, the way the parser read a long chain, and folded
                // on the way back up a level at a time. Where one level is no literal, none above
                // it is, and each is noted so a walk down the chain reads it once.
                let mut spine = Vec::new();
                let mut at = node;
                while let Some(Node::Binary {
                    op, left, right, ..
                }) = self.ast.get(at)
                {
                    spine.push((at, op, right));
                    at = left;
                }
                let mut value = self.literal(at);
                for &(at, op, right) in spine.iter().rev() {
                    value = value.and_then(|value| fold(op, value, self.literal(right)?));
                    if value.is_none() {
                        self.no_literal.borrow_mut().insert(at);
                    }
                }
                value?
            }
            _ => return None,
        })
    }

    fn print_literal(&mut self, literal: &Literal) {
        match literal {
            Literal::Number(value) => self.print(&crate::numeric::to_string(*value)),
            Literal::String(text, _) => {
                self.print("\"");
                self.print(text);
                self.print("\"");
            }
            Literal::Bool(value) => self.print(if *value { "true" } else { "false" }),
            Literal::Null => self.print("null"),
            Literal::BigInt(_) => {}
        }
    }

    /// A binary operation as the tree holds it, chains collapsed, in parentheses.
    fn visit_operation(&mut self, node: NodeId) {
        let Some((text, collapses)) = operator(self.ast, node) else {
            return;
        };
        let operands = if collapses {
            self.operands(node)
        } else {
            match self.ast.get(node) {
                Some(Node::Binary { left, right, .. }) => {
                    vec![Operand::Node(left), Operand::Node(right)]
                }
                _ => return,
            }
        };
        self.print("(");
        for (at, operand) in operands.into_iter().enumerate() {
            if at > 0 {
                self.print(" ");
                self.print(text);
                self.print(" ");
            }
            match operand {
                Operand::Node(node) => self.find(node, true),
                Operand::Literal(literal) => self.print_literal(&literal),
            }
        }
        self.print(")");
    }

    /// The operands of a collapsible operation, nested same-operator ones flattened.
    ///
    /// Down the first operands in a loop and back up each level's others, a chain the parser read
    /// in a loop costing no frames here either.
    fn operands(&self, node: NodeId) -> Vec<Operand> {
        let Some((mut first, rest)) = self.split_operands(node) else {
            return Vec::new();
        };
        // Each level passed through on the way down, outermost first, with its other operands.
        let mut levels = vec![(node, rest)];
        while let Some(&(parent, _)) = levels.last()
            && operator(self.ast, first).map(|(text, _)| text)
                == operator(self.ast, parent).map(|(text, _)| text)
            && self.literal(first).is_none()
            && let Some((inner, rest)) = self.split_operands(first)
        {
            levels.push((first, rest));
            first = inner;
        }
        let mut operands = vec![
            self.literal(first)
                .map_or(Operand::Node(first), Operand::Literal),
        ];
        for (node, rest) in levels.into_iter().rev() {
            let joins = operator(self.ast, node).is_some_and(|(text, _)| text == "+");
            for right in rest {
                let literal = self.literal(right);
                if joins
                    && let Some(Literal::String(tail, _)) = &literal
                    && let Some(Operand::Literal(Literal::String(head, _))) = operands.last_mut()
                {
                    head.push_str(tail);
                    continue;
                }
                operands.push(literal.map_or(Operand::Node(right), Operand::Literal));
            }
        }
        operands
    }

    /// An operation's first operand and its others, of a binary or logical one and a sequence.
    fn split_operands(&self, node: NodeId) -> Option<(NodeId, Vec<NodeId>)> {
        match self.ast.get(node)? {
            Node::Binary { left, right, .. } | Node::Logical { left, right, .. } => {
                Some((left, vec![right]))
            }
            Node::Sequence(list) => {
                let (&first, rest) = self.ast.list(list).split_first()?;
                Some((first, rest.to_vec()))
            }
            _ => None,
        }
    }

    /// The property an object pattern reads first, named and not computed, with its default.
    fn first_name(&self, pattern: NodeId) -> FirstName {
        let Some(Node::ObjectPattern(items) | Node::Object(items)) = self.ast.get(pattern) else {
            return FirstName::None;
        };
        let Some(&first) = self.ast.list(items).first() else {
            return FirstName::None;
        };
        let Some(Node::Property {
            key,
            value,
            computed: false,
            ..
        }) = self.ast.get(first)
        else {
            return FirstName::None;
        };
        let defaulted = matches!(self.ast.get(value), Some(Node::AssignPattern { .. }));
        let name = match self.ast.get(key) {
            Some(Node::Ident(name)) => self.atom(name),
            Some(Node::Str(text)) => self.ast.text(text).to_string(),
            Some(Node::SmallInt(number)) => number.to_string(),
            Some(Node::Number(number)) => crate::numeric::to_string(self.ast.number(number)),
            _ => return FirstName::None,
        };
        FirstName::Named(name, defaulted)
    }

    fn visit_array(&mut self, items: rockjumper_syntax::ast::NodeList) {
        self.print("[");
        let items: Vec<NodeId> = self.ast.list(items).to_vec();
        for (at, item) in items.into_iter().enumerate() {
            if at != 0 {
                self.print(",");
            }
            if item.is_none() {
                // A hole, printed as nothing, but printed.
                self.print("");
                continue;
            }
            if let Some(Node::Spread(argument)) = self.ast.get(item)
                && !self.found
                && self.position == v8_position(self.ast, argument)
            {
                self.found = true;
                self.is_iterator_error = true;
                self.find(argument, true);
                self.done = true;
                return;
            }
            self.find(item, true);
        }
        self.print("]");
    }

    fn visit_call(
        &mut self,
        callee: NodeId,
        arguments: rockjumper_syntax::ast::NodeList,
        position: u32,
    ) {
        self.visit_call_of(Callee::Node(callee), arguments, position);
    }

    /// A call, printing its callee, or its spread argument where asked.
    fn visit_call_of(
        &mut self,
        callee: Callee,
        arguments: rockjumper_syntax::ast::NodeList,
        position: u32,
    ) {
        let mut was_found = false;
        if position == self.position {
            if self.found_spread_argument(arguments) {
                return;
            }
            self.is_call_error = true;
            was_found = !self.found;
            self.non_final_spread = has_non_final_spread(self.ast, arguments);
        }
        if was_found {
            self.found = true;
        }
        match callee {
            Callee::Node(node) => self.find(node, true),
            Callee::Super => {
                if self.found {
                    self.print("super");
                }
            }
        }
        if !was_found && !self.is_iterator_error {
            self.print("(...)");
        }
        self.find_arguments(arguments);
        if was_found {
            self.done = true;
            self.found = false;
        }
    }

    /// A call's spread last argument, printed.
    fn found_spread_argument(&mut self, arguments: rockjumper_syntax::ast::NodeList) -> bool {
        if !self.spread_arguments {
            return false;
        }
        let Some(&last) = self.ast.list(arguments).last() else {
            return false;
        };
        let Some(Node::Spread(argument)) = self.ast.get(last) else {
            return false;
        };
        self.found = true;
        self.spread_argument = true;
        self.spread_at = v8_position(self.ast, argument);
        self.find(argument, true);
        self.done = true;
        self.found = false;
        true
    }

    /// `new`, printing what is constructed where found.
    fn visit_new(
        &mut self,
        callee: NodeId,
        arguments: rockjumper_syntax::ast::NodeList,
        position: u32,
    ) {
        let mut was_found = false;
        if position == self.position {
            if self.found_spread_argument(arguments) {
                return;
            }
            self.is_call_error = true;
            was_found = !self.found;
            self.non_final_spread = has_non_final_spread(self.ast, arguments);
        }
        if was_found {
            self.found = true;
        }
        let print = was_found || self.is_iterator_error;
        self.find(callee, print);
        self.find_arguments(arguments);
        if was_found {
            self.done = true;
            self.found = false;
        }
    }

    /// An assignment or desugared destructuring.
    ///
    /// An object pattern found there is a destructuring. An array pattern is an iteration, at the
    /// value where `declared`.
    fn visit_assignment(&mut self, target: NodeId, value: Assigned, declared: bool) {
        let mut was_found = false;
        let here = v8_position(self.ast, target) == self.position;
        if (here || pattern_position(self.ast, target) == self.position)
            && matches!(
                self.ast.get(target),
                Some(Node::ObjectPattern(_) | Node::Object(_))
            )
        {
            was_found = !self.found;
            self.found = true;
            self.pattern = Some((self.first_name(target), true));
            // Where a report of it shows, the value destructured.
            if let Assigned::Node(node) = value {
                self.destructured_at = v8_position(self.ast, node);
            }
        }
        if was_found {
            self.find_value(value, true);
        } else {
            if self.found {
                self.find(target, true);
                return;
            }
            self.find(target, false);
            if matches!(
                self.ast.get(target),
                Some(Node::ArrayPattern(_) | Node::Array(_))
            ) {
                // The iteration is found where the value is, a declaration's initializer at its own
                // position, a parser temporary where the pattern stands for it.
                let iterated = match value {
                    Assigned::Node(node) => v8_position(self.ast, node) == self.position,
                    _ => here,
                };
                if declared && iterated {
                    self.is_iterator_error = true;
                    was_found = !self.found;
                    self.found = true;
                }
                self.find_value(value, true);
            } else {
                self.find_value(value, false);
            }
        }
        if was_found {
            self.done = true;
            self.found = false;
        }
    }

    fn find_value(&mut self, value: Assigned, print: bool) {
        match value {
            Assigned::Node(node) => self.find(node, print),
            Assigned::Temporary(temporary) => {
                if self.found && print {
                    self.print(temporary.name());
                } else if self.found {
                    self.print("(intermediate value)");
                }
            }
            // `.param === undefined ? default : .param`, three parts, each printed as nothing more
            // than an intermediate value. The default the only one with anything in it.
            Assigned::Defaulted(default) => {
                if self.found {
                    for _ in 0..3 {
                        self.print("(intermediate value)");
                    }
                } else {
                    self.find(default, false);
                }
            }
        }
    }

    /// A `for…in` or `for…of`, a failing iteration found at its subject.
    fn visit_for(&mut self, left: NodeId, right: NodeId, body: NodeId, of: bool, is_await: bool) {
        let pattern = match self.ast.get(left) {
            Some(Node::VarDecl { declarations, .. }) => self
                .ast
                .list(declarations)
                .first()
                .and_then(|&first| match self.ast.get(first) {
                    Some(Node::VarDeclarator { id, .. }) => Some(id),
                    _ => None,
                }),
            _ => Some(left),
        };
        let pattern = pattern.filter(|&pattern| {
            matches!(
                self.ast.get(pattern),
                Some(
                    Node::ObjectPattern(_)
                        | Node::ArrayPattern(_)
                        | Node::Object(_)
                        | Node::Array(_)
                )
            )
        });
        if !of {
            self.find(left, false);
            self.find(right, false);
            if let Some(pattern) = pattern {
                self.visit_assignment(pattern, Assigned::Temporary(Temporary::For), true);
            }
            self.find(body, false);
            return;
        }
        if pattern.is_none() {
            self.find(left, false);
        }
        let mut was_found = false;
        if v8_position(self.ast, right) == self.position {
            self.is_async_iterator_error = is_await;
            self.is_iterator_error = !is_await;
            was_found = !self.found;
            if was_found {
                self.found = true;
            }
        }
        self.find(right, true);
        if was_found {
            self.done = true;
            self.found = false;
        }
        if let Some(pattern) = pattern {
            self.visit_assignment(pattern, Assigned::Temporary(Temporary::For), true);
        }
        self.find(body, false);
    }

    /// A function, searched through its parameters and body, printing nothing itself.
    ///
    /// A parenthesised function, whose body was read with it, prints its statements as intermediate
    /// values.
    fn visit_function(&mut self, node: NodeId, func: &Func) {
        if self.found {
            if self.ast.is_parenthesized(node) {
                let statements = match self.ast.get(func.body) {
                    Some(Node::Block(statements)) => statements.len(),
                    _ => 1,
                };
                // A generator's body begins with the yield that makes the generator.
                let statements =
                    statements + usize::from(func.flags.contains(FuncFlags::GENERATOR));
                for _ in 0..statements {
                    self.print("(intermediate value)");
                }
            }
            return;
        }
        let asynchronous = std::mem::replace(
            &mut self.asynchronous,
            func.flags.contains(FuncFlags::ASYNC),
        );
        for &param in self.ast.list(func.params) {
            match self.ast.get(param) {
                Some(Node::AssignPattern { left, right }) => {
                    self.visit_assignment(left, Assigned::Defaulted(right), false);
                }
                Some(Node::ObjectPattern(_) | Node::ArrayPattern(_)) => {
                    self.visit_assignment(param, Assigned::Temporary(Temporary::Parameter), false);
                }
                Some(Node::RestElement(target))
                    if matches!(
                        self.ast.get(target),
                        Some(Node::ObjectPattern(_) | Node::ArrayPattern(_))
                    ) =>
                {
                    self.visit_assignment(target, Assigned::Temporary(Temporary::Parameter), false);
                }
                _ => {}
            }
        }
        match self.ast.get(func.body) {
            Some(Node::Block(statements)) => self.find_list(statements),
            Some(_) => self.find(func.body, false),
            None => {}
        }
        self.asynchronous = asynchronous;
    }
}

/// An instruction an error is about, its body, source offset and the instruction itself.
#[derive(Clone, Copy, Debug)]
struct Site {
    code: crate::function::CodeId,
    offset: u32,
    instr: Instr,
}

/// What a call calls, as the printer distinguishes it, a node, or `super`.
#[derive(Clone, Copy)]
enum Callee {
    Node(NodeId),
    Super,
}

impl Engine {
    /// Where the failing instruction was written, its body, offset and instruction.
    ///
    /// `None` when no instruction fails, a built-in or unnoted compiled call runs, or the source is
    /// privileged. For compiled code, its frame's call out ([`Engine::innermost_compiled_site`]).
    fn failing_site(&self) -> Option<Site> {
        if self.running_native.is_some() {
            return None;
        }
        if self.jit.frames_at_entry() == self.frames.len() {
            let (code, at) = self.innermost_compiled_site()?;
            return self.site_at(code, at as usize);
        }
        let frame = self.frames.last()?;
        if frame.code.is_none() {
            return None;
        }
        self.site_at(frame.code, (frame.pc as usize).checked_sub(1)?)
    }

    /// The instruction at `at` of a body and where it was written. `None` for privileged source.
    fn site_at(&self, code: crate::function::CodeId, at: usize) -> Option<Site> {
        let body = self.codes.try_get(code)?;
        if body.flags.contains(CodeFlags::PRIVILEGED) {
            return None;
        }
        Some(Site {
            code,
            offset: body.spans.get(at)?,
            instr: *body.instrs.get(at)?,
        })
    }

    /// The failing instruction's expression printed.
    fn print_call_site(&mut self, spread_arguments: bool) -> Option<Printed> {
        let site = self.failing_site()?;
        self.print_site(site, spread_arguments)
    }

    /// The expression at a site, printed from the source read again.
    fn print_site(&mut self, site: Site, spread_arguments: bool) -> Option<Printed> {
        let parsed = self.parse_source_of(site.code, site.offset)?;
        Some(
            Printer::new(&parsed.ast, &self.interner, site.offset, spread_arguments)
                .print_program(),
        )
    }

    /// A body's source read again, its one function, or the whole program.
    ///
    /// A private name's class asks [`Engine::parse_program_of`].
    fn parse_source_of(
        &mut self,
        code: crate::function::CodeId,
        at: u32,
    ) -> Option<rockjumper_syntax::Parsed> {
        let (source, module, again) = {
            let body = self.codes.get(code);
            (
                body.source,
                body.module.get() != crate::module::NO_MODULE,
                body.again(),
            )
        };
        if let Some(again) = again {
            let text = self.source_text(source)?;
            if let Some(tail) = text.get(again.span.start as usize..) {
                // The functions inside it are not read, the printer looks at this one's own
                // instructions, and what the first reading found clean is clean now.
                let parsed = rockjumper_syntax::parse_function_again(
                    tail,
                    &again,
                    module,
                    &rockjumper_syntax::ast::Skips::default(),
                    &mut self.interner,
                );
                if parsed.errors.is_empty() {
                    return Some(parsed);
                }
            }
        }
        self.parse_around(code, at)
            .or_else(|| self.parse_program_of(code))
    }

    /// The function a body's position `at` is in, read alone.
    ///
    /// The program is read lazily, then the innermost dropped function holding `at`.
    fn parse_around(
        &mut self,
        code: crate::function::CodeId,
        at: u32,
    ) -> Option<rockjumper_syntax::Parsed> {
        let source = {
            let body = self.codes.get(code);
            if body.module.get() != crate::module::NO_MODULE {
                return None;
            }
            body.source
        };
        let text = self.source_text(source)?;
        let allowed = rockjumper_syntax::Ctx::SUPER_PROPERTY
            .with(rockjumper_syntax::Ctx::SUPER_CALL)
            .with(rockjumper_syntax::Ctx::NEW_TARGET)
            .with(rockjumper_syntax::Ctx::FUNCTION);
        let program =
            rockjumper_syntax::parse_direct_eval(&text, &mut self.interner, allowed, &[], true);
        if !program.errors.is_empty() {
            return None;
        }
        let records = &program.ast.skips().records;
        let inside = records
            .iter()
            .enumerate()
            .filter(|(_, record)| record.span.start <= at && at < record.span.end)
            .min_by_key(|(_, record)| record.span.end - record.span.start);
        let Some((index, record)) = inside else {
            return Some(program);
        };
        let again = rockjumper_syntax::Again::of_skip(record, index as u32);
        let tail = text.get(again.span.start as usize..)?;
        let parsed = rockjumper_syntax::parse_function_again(
            tail,
            &again,
            false,
            program.ast.skips(),
            &mut self.interner,
        );
        parsed.errors.is_empty().then_some(parsed)
    }

    /// A body's whole source read again, as a script or a module.
    fn parse_program_of(
        &mut self,
        code: crate::function::CodeId,
    ) -> Option<rockjumper_syntax::Parsed> {
        let (source, module) = {
            let body = self.codes.get(code);
            (body.source, body.module.get() != crate::module::NO_MODULE)
        };
        let text = self.source_text(source)?;
        let parsed = if module {
            rockjumper_syntax::parse_module(&text, &mut self.interner)
        } else {
            // An `eval`'s text is read allowing everything it could say.
            let allowed = rockjumper_syntax::Ctx::SUPER_PROPERTY
                .with(rockjumper_syntax::Ctx::SUPER_CALL)
                .with(rockjumper_syntax::Ctx::NEW_TARGET)
                .with(rockjumper_syntax::Ctx::FUNCTION);
            rockjumper_syntax::parse_direct_eval(&text, &mut self.interner, allowed, &[], false)
        };
        Some(parsed)
    }

    /// The text naming what failed, or as `BuildDefaultCallSite` writes it.
    fn render_call_site(&mut self, value: Value) -> (String, Hint) {
        let printed = self.print_call_site(false);
        self.rendered(printed, value)
    }

    /// [`Engine::render_call_site`] of what the printer has found already.
    fn rendered(&mut self, printed: Option<Printed>, value: Value) -> (String, Hint) {
        match printed {
            Some(printed) if !printed.text.is_empty() => (printed.text, printed.hint),
            Some(printed) => (self.default_call_site(value), printed.hint),
            None => (self.default_call_site(value), Hint::None),
        }
    }

    /// `x is not a function`, the callee as written.
    ///
    /// An early spread makes it `Reflect.apply`, refused as `Function.prototype.apply` refuses.
    pub(crate) fn called_non_callable(&mut self, callee: Value) -> Value {
        let printed = self.print_call_site(false);
        if printed
            .as_ref()
            .is_some_and(|printed| printed.non_final_spread)
        {
            return self.target_non_function("Function.prototype.apply", callee);
        }
        let (site, hint) = self.rendered(printed, callee);
        self.new_type_error(hint.template(Message::CalledNonCallable), &[&site])
    }

    /// `x is not a constructor`.
    pub(crate) fn constructed_non_constructable(&mut self, callee: Value) -> Value {
        let printed = self.print_call_site(false);
        if printed
            .as_ref()
            .is_some_and(|printed| printed.non_final_spread)
        {
            let shown = self.describe(callee);
            return self.new_type_error(Message::NotConstructor, &[&shown]);
        }
        let (site, _) = self.rendered(printed, callee);
        self.new_type_error(Message::NotConstructor, &[&site])
    }

    /// `x is not iterable`, the iterated expression or the value.
    pub(crate) fn not_iterable(&mut self, iterable: Value) -> Value {
        // A spread's iteration, which is a call's where it spreads the call's last argument.
        if let Some(Site {
            instr: Instr::AppendSpread,
            ..
        }) = self.failing_site()
        {
            return self.spread_not_iterable(iterable);
        }
        let (site, hint) = self.render_call_site(iterable);
        if hint == Hint::None {
            let symbol = self.describe_key(PropertyKey::Symbol(
                self.realm.symbol(crate::realm::WellKnown::Iterator),
            ));
            return self.new_type_error(Message::NotIterableNoSymbolLoad, &[&site, &symbol]);
        }
        self.new_type_error(hint.template(Message::NotIterableNoSymbolLoad), &[&site])
    }

    /// A spread that cannot be iterated.
    ///
    /// A nullish last spread argument is named as written, any other refusal is
    /// [`Engine::not_iterable`]'s.
    fn spread_not_iterable(&mut self, value: Value) -> Value {
        let printed = self.print_call_site(true).unwrap_or_default();
        if !printed.spread_argument {
            let site = if printed.text.is_empty() {
                self.default_call_site(value)
            } else {
                printed.text
            };
            if printed.hint == Hint::None {
                let symbol = self.describe_key(PropertyKey::Symbol(
                    self.realm.symbol(crate::realm::WellKnown::Iterator),
                ));
                return self.new_type_error(Message::NotIterableNoSymbolLoad, &[&site, &symbol]);
            }
            return self.new_type_error(
                printed.hint.template(Message::NotIterableNoSymbolLoad),
                &[&site],
            );
        }
        let error = if value.is_nullish() {
            let site = if printed.text.is_empty() {
                self.default_call_site(value)
            } else {
                printed.text
            };
            let shown = self.describe(value);
            self.new_type_error(Message::NotIterableNoSymbolLoad, &[&site, &shown])
        } else {
            self.new_type_error(Message::SpreadIteratorSymbolNonCallable, &[])
        };
        // This error is shown at the argument, the stack keeping the call's place.
        if printed.spread_at != NOWHERE
            && let Some(Site { code, .. }) = self.failing_site()
        {
            let source = self.codes.get(code).source;
            crate::builtins::error::keep_place(
                self,
                crate::heap::object::ObjectId::from_raw(error.as_handle()),
                source,
                printed.spread_at,
                printed.spread_at + 1,
            );
        }
        error
    }

    /// Moves where a report shows an error, the stack keeping its place.
    fn place_error_at(&mut self, error: Value, code: Option<crate::function::CodeId>, at: u32) {
        let Some(code) = code else { return };
        if at == NOWHERE {
            return;
        }
        let source = self.codes.get(code).source;
        crate::builtins::error::keep_place(
            self,
            crate::heap::object::ObjectId::from_raw(error.as_handle()),
            source,
            at,
            at + 1,
        );
    }

    /// A private member an object lacks.
    pub(crate) fn private_member_missing(&mut self, key: PropertyKey, write: bool) -> Value {
        let name = self.describe_key(key);
        match self.private_brand_at_failing_site(&name) {
            Some((class, false)) => {
                self.new_type_error(Message::InvalidPrivateBrandInstance, &[&class])
            }
            Some((class, true)) => {
                self.new_type_error(Message::InvalidPrivateBrandStatic, &[&class])
            }
            None if write => self.new_type_error(Message::InvalidPrivateMemberWrite, &[&name]),
            None => self.new_type_error(Message::InvalidPrivateMemberRead, &[&name]),
        }
    }

    /// A private member reached for on `null` or `undefined`, failing where the load comes first.
    pub(crate) fn private_member_of_nullish(
        &mut self,
        object: Value,
        key: PropertyKey,
        write: bool,
    ) -> Value {
        let name = self.describe_key(key);
        match self.private_brand_at_failing_site(&name) {
            Some((class, false)) => {
                let class = self.string_value(&class);
                self.load_from_nullish(object, class)
            }
            Some((class, true)) => {
                self.new_type_error(Message::InvalidPrivateBrandStatic, &[&class])
            }
            None => {
                let name = self.string_value(&name);
                if write {
                    self.store_to_nullish(object, name)
                } else {
                    self.load_from_nullish(object, name)
                }
            }
        }
    }

    /// The class whose brand the failing instruction checks for `name`, and whether static.
    fn private_brand_at_failing_site(&mut self, name: &str) -> Option<(String, bool)> {
        let site = self.failing_site()?;
        let parsed = self.parse_program_of(site.code)?;
        private_brand(&parsed.ast, &self.interner, site.offset, name)
    }

    /// A binding used before its declaration ran.
    ///
    /// `this` before `super()` is the error that `super` was not called.
    pub(crate) fn uninitialized_binding(&mut self) -> Value {
        let binding = self
            .failing_site()
            .and_then(|site| self.binding_of_site(site));
        self.uninitialized_error(binding)
    }

    /// The same, for compiled code, which says where it is, instruction `at` of `code`.
    pub(crate) fn uninitialized_binding_at(
        &mut self,
        code: crate::function::CodeId,
        at: usize,
    ) -> Value {
        let binding = self
            .site_at(code, at)
            .and_then(|site| self.binding_of_site(site));
        self.uninitialized_error(binding)
    }

    fn uninitialized_error(&mut self, binding: Option<Binding>) -> Value {
        match binding {
            Some(Binding::Name(name)) => self.error_from(
                crate::realm::NativeError::Reference,
                Message::AccessedUninitializedVariable,
                &[&name],
            ),
            Some(Binding::This) | None => self.error_from(
                crate::realm::NativeError::Reference,
                Message::SuperNotCalled,
                &[],
            ),
        }
    }

    /// The binding the instruction at a site names, its source read again for it.
    fn binding_of_site(&mut self, site: Site) -> Option<Binding> {
        let parsed = self.parse_source_of(site.code, site.offset)?;
        binding_at(&parsed.ast, &self.interner, site.offset)
    }

    /// An object pattern given `null` or `undefined`.
    ///
    /// Names the first property and the destructured expression where it can, else the plain
    /// `Cannot read properties of undefined`.
    pub(crate) fn not_destructurable(&mut self, value: Value) -> Value {
        let printed = self.print_call_site(false);
        let code = self.failing_site().map(|site| site.code);
        self.destructuring_error(value, printed, code)
    }

    /// The same, for compiled code, which says where it is, instruction `at` of `code`.
    pub(crate) fn not_destructurable_at(
        &mut self,
        value: Value,
        code: crate::function::CodeId,
        at: usize,
    ) -> Value {
        let printed = self
            .site_at(code, at)
            .and_then(|site| self.print_site(site, false));
        self.destructuring_error(value, printed, Some(code))
    }

    fn destructuring_error(
        &mut self,
        value: Value,
        printed: Option<Printed>,
        code: Option<crate::function::CodeId>,
    ) -> Value {
        let shown = self.describe(value);
        let Some((first, whole)) = printed.as_ref().and_then(|printed| printed.pattern.clone())
        else {
            return self.new_type_error(Message::NonObjectPropertyLoad, &[&shown]);
        };
        let at = printed
            .as_ref()
            .map_or(NOWHERE, |printed| printed.destructured_at);
        let text = printed.map_or_else(String::new, |printed| printed.text);
        let site = if text.is_empty() {
            self.default_call_site(value)
        } else {
            text
        };
        match first {
            FirstName::Named(name, false) if whole => {
                self.new_type_error(Message::NonCoercibleWithProperty, &[&name, &site, &shown])
            }
            FirstName::Named(name, _) => {
                self.new_type_error(Message::NonObjectPropertyLoadWithProperty, &[&shown, &name])
            }
            FirstName::None if whole => {
                let error = self.new_type_error(Message::NonCoercible, &[&site, &shown]);
                // The message is shown at the value destructured (`ThrowLoadFromNullOrUndefined`).
                self.place_error_at(error, code, at);
                error
            }
            FirstName::None => self.new_type_error(Message::NonObjectPropertyLoad, &[&shown]),
        }
    }
}

/// What a binding refused before its declaration is called.
enum Binding {
    Name(String),
    This,
}

/// Whether a call's arguments spread one before the last.
fn has_non_final_spread(ast: &Ast, arguments: rockjumper_syntax::ast::NodeList) -> bool {
    let list = ast.list(arguments);
    list.iter()
        .rev()
        .skip(1)
        .any(|&argument| matches!(ast.get(argument), Some(Node::Spread(_))))
}

/// The innermost function whose text holds `position`, below `node`.
fn innermost_function(ast: &Ast, node: NodeId, position: u32) -> Option<NodeId> {
    let mut found = None;
    let mut at = node;
    'down: loop {
        for child in children(ast, at) {
            let span = ast.span(child);
            if span.start <= position && position < span.end {
                if matches!(ast.get(child), Some(Node::Function(_))) {
                    found = Some(child);
                }
                at = child;
                continue 'down;
            }
        }
        return found;
    }
}

/// Every child of a node in source order, for a search by position.
fn children(ast: &Ast, node: NodeId) -> Vec<NodeId> {
    let list = |list: rockjumper_syntax::ast::NodeList| ast.list(list).to_vec();
    let mut found = match ast.get(node) {
        Some(
            Node::Template { exprs: items, .. }
            | Node::Array(items)
            | Node::Object(items)
            | Node::Sequence(items)
            | Node::ArrayPattern(items)
            | Node::ObjectPattern(items)
            | Node::Program(items)
            | Node::Block(items)
            | Node::StaticBlock(items),
        ) => list(items),
        Some(Node::TaggedTemplate { tag, quasi }) => vec![tag, quasi],
        Some(
            Node::Property { key, value, .. }
            | Node::MethodDef { key, value, .. }
            | Node::PropertyDef { key, value, .. },
        ) => {
            vec![key, value]
        }
        Some(
            Node::Spread(inner)
            | Node::OptionalChain(inner)
            | Node::Await(inner)
            | Node::RestElement(inner)
            | Node::ExprStatement(inner)
            | Node::Return(inner)
            | Node::Throw(inner)
            | Node::ExportDefault(inner)
            | Node::Unary {
                argument: inner, ..
            }
            | Node::Update {
                argument: inner, ..
            }
            | Node::Yield {
                argument: inner, ..
            },
        ) => vec![inner],
        Some(
            Node::Binary { left, right, .. }
            | Node::Logical { left, right, .. }
            | Node::AssignPattern { left, right }
            | Node::Assign {
                target: left,
                value: right,
                ..
            }
            | Node::Member {
                object: left,
                property: right,
                ..
            }
            | Node::VarDeclarator {
                id: left,
                init: right,
            }
            | Node::While {
                test: left,
                body: right,
            }
            | Node::DoWhile {
                body: left,
                test: right,
            }
            | Node::With {
                object: left,
                body: right,
            }
            | Node::CatchClause {
                param: left,
                body: right,
            }
            | Node::ImportCall {
                source: left,
                options: right,
                ..
            },
        ) => vec![left, right],
        Some(
            Node::Conditional {
                test,
                consequent,
                alternate,
            }
            | Node::If {
                test,
                consequent,
                alternate,
            },
        ) => {
            vec![test, consequent, alternate]
        }
        Some(
            Node::Call {
                callee, arguments, ..
            }
            | Node::New { callee, arguments },
        ) => {
            let mut all = vec![callee];
            all.extend(list(arguments));
            all
        }
        Some(Node::Function(id)) => {
            let func = ast.func(id);
            let mut all = list(func.params);
            all.push(func.body);
            all
        }
        Some(Node::Class(id)) => {
            let class = ast.class(id);
            let mut all = vec![class.super_class];
            all.extend(list(class.body));
            all
        }
        Some(Node::VarDecl { declarations, .. }) => list(declarations),
        Some(Node::For {
            init,
            test,
            update,
            body,
        }) => vec![init, test, update, body],
        Some(Node::ForInOf {
            left, right, body, ..
        }) => vec![left, right, body],
        Some(Node::Labeled { body, .. }) => vec![body],
        Some(Node::Switch {
            discriminant,
            cases,
        }) => {
            let mut all = vec![discriminant];
            all.extend(list(cases));
            all
        }
        Some(Node::SwitchCase { test, consequent }) => {
            let mut all = vec![test];
            all.extend(list(consequent));
            all
        }
        Some(Node::Try {
            block,
            handler,
            finalizer,
        }) => vec![block, handler, finalizer],
        Some(Node::ExportNamed(id)) => vec![ast.module_decl(id).declaration],
        _ => Vec::new(),
    };
    found.retain(|child| child.is_some());
    found
}

/// The class whose private method or accessor `name` the code at `offset` reaches for.
///
/// `None` where the declaration is a field, which has no brand.
fn private_brand(
    ast: &Ast,
    interner: &Interner,
    offset: u32,
    name: &str,
) -> Option<(String, bool)> {
    let mut classes = Vec::new();
    let mut at = ast.root();
    'down: loop {
        if let Some(Node::Class(id)) = ast.get(at) {
            classes.push(id);
        }
        for child in children(ast, at) {
            let span = ast.span(child);
            if span.start <= offset && offset < span.end {
                at = child;
                continue 'down;
            }
        }
        break;
    }
    for &id in classes.iter().rev() {
        let class = ast.class(id);
        for &member in ast.list(class.body) {
            let (key, is_static, method) = match ast.get(member) {
                Some(Node::MethodDef { key, is_static, .. }) => (key, is_static, true),
                Some(Node::PropertyDef { key, is_static, .. }) => (key, is_static, false),
                _ => continue,
            };
            let Some(Node::PrivateName(atom)) = ast.get(key) else {
                continue;
            };
            if format!("#{}", interner.resolve(atom)) != name {
                continue;
            }
            if !method {
                return None;
            }
            let class_name = if class.name == Atom::EMPTY {
                "anonymous".to_string()
            } else {
                interner.resolve(class.name).to_string()
            };
            return Some((class_name, is_static));
        }
    }
    None
}

/// The binding an instruction at `offset` reads or writes, its first name.
fn binding_at(ast: &Ast, interner: &Interner, offset: u32) -> Option<Binding> {
    let mut at = ast.root();
    'down: loop {
        for child in children(ast, at) {
            let span = ast.span(child);
            if span.start <= offset && offset < span.end.max(span.start + 1) {
                at = child;
                continue 'down;
            }
        }
        break;
    }
    let mut pending = vec![at];
    while let Some(node) = pending.pop() {
        match ast.get(node) {
            Some(Node::Ident(name)) => {
                return Some(Binding::Name(interner.resolve(name).to_string()));
            }
            Some(Node::This | Node::Super) => return Some(Binding::This),
            _ => pending.extend(children(ast, node).into_iter().rev()),
        }
    }
    None
}

/// The first property an object pattern names, and whether it has a default.
#[derive(Clone, Debug)]
enum FirstName {
    Named(String, bool),
    None,
}

/// Two literals' binary operation folded, numbers by the operator and strings joined by `+`.
fn fold(op: BinaryOp, left: Literal, right: Literal) -> Option<Literal> {
    Some(match (left, right) {
        (Literal::Number(x), Literal::Number(y)) => Literal::Number(match op {
            BinaryOp::Add => x + y,
            BinaryOp::Sub => x - y,
            BinaryOp::Mul => x * y,
            BinaryOp::Div => x / y,
            BinaryOp::Rem => x % y,
            BinaryOp::Pow => crate::vm::js_pow(x, y),
            BinaryOp::BitOr => f64::from(crate::numeric::to_int32(x) | crate::numeric::to_int32(y)),
            BinaryOp::BitAnd => {
                f64::from(crate::numeric::to_int32(x) & crate::numeric::to_int32(y))
            }
            BinaryOp::BitXor => {
                f64::from(crate::numeric::to_int32(x) ^ crate::numeric::to_int32(y))
            }
            BinaryOp::Shl => f64::from(
                crate::numeric::to_int32(x).wrapping_shl(crate::numeric::to_uint32(y) & 31),
            ),
            BinaryOp::Shr => {
                f64::from(crate::numeric::to_int32(x) >> (crate::numeric::to_uint32(y) & 31))
            }
            BinaryOp::UShr => {
                f64::from(crate::numeric::to_uint32(x) >> (crate::numeric::to_uint32(y) & 31))
            }
            _ => return None,
        }),
        (Literal::String(mut x, _), Literal::String(y, _)) if op == BinaryOp::Add => {
            x.push_str(&y);
            Literal::String(x, true)
        }
        _ => return None,
    })
}
