// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the parser must accept and what it must refuse.
//!
//! [`ok`] and [`bad`] cover most cases, and [`dump`] writes a tree as an S-expression where its
//! shape matters.

use rockjumper_syntax::ast::{Ast, Node, NodeId, PropKind};
use rockjumper_syntax::{Interner, SourceKind, parse_module, parse_script};

/// Parses, and asserts the program is valid.
#[track_caller]
fn ok(source: &str) -> Ast {
    let mut interner = Interner::new();
    let parsed = parse_script(source.as_bytes(), &mut interner);
    assert!(
        parsed.is_ok(),
        "expected `{source}` to parse, but: {}",
        parsed
            .errors
            .all()
            .iter()
            .map(|e| e.display(source.as_bytes()).to_string())
            .collect::<Vec<_>>()
            .join("; "),
    );
    parsed.ast
}

/// Parses, and asserts the program is *not* valid.
#[track_caller]
fn bad(source: &str) {
    let mut interner = Interner::new();
    let parsed = parse_script(source.as_bytes(), &mut interner);
    assert!(
        !parsed.is_ok(),
        "expected `{source}` to be rejected, but it parsed"
    );
}

/// Parses as a module, and asserts it is valid.
#[track_caller]
fn ok_module(source: &str) -> Ast {
    let mut interner = Interner::new();
    let parsed = parse_module(source.as_bytes(), &mut interner);
    assert!(
        parsed.is_ok(),
        "expected module `{source}` to parse, but: {}",
        parsed
            .errors
            .all()
            .iter()
            .map(|e| e.display(source.as_bytes()).to_string())
            .collect::<Vec<_>>()
            .join("; "),
    );
    parsed.ast
}

/// Parses as a module, and asserts it is not valid.
#[track_caller]
fn bad_module(source: &str) {
    let mut interner = Interner::new();
    let parsed = parse_module(source.as_bytes(), &mut interner);
    assert!(
        !parsed.is_ok(),
        "expected module `{source}` to be rejected, but it parsed"
    );
}

/// The tree as an S-expression, for the tests that care about shape.
fn dump(source: &str) -> String {
    let mut interner = Interner::new();
    let parsed = parse_script(source.as_bytes(), &mut interner);
    let mut out = String::new();
    write_node(&parsed.ast, &interner, parsed.ast.root(), &mut out);
    out
}

fn write_node(ast: &Ast, interner: &Interner, id: NodeId, out: &mut String) {
    use std::fmt::Write;
    if id.is_none() {
        out.push('_');
        return;
    }
    let list = |name: &str, children: &[NodeId], out: &mut String| {
        write!(out, "({name}").expect("a String takes every write");
        for &child in children {
            out.push(' ');
            write_node(ast, interner, child, out);
        }
        out.push(')');
    };
    match ast.node(id) {
        Node::Program(body) => list("program", ast.list(body), out),
        Node::Block(body) => list("block", ast.list(body), out),
        Node::ExprStatement(e) => list("stmt", &[e], out),
        Node::Empty => out.push_str("(empty)"),
        Node::Ident(a) => {
            write!(out, "{}", interner.resolve(a)).expect("a String takes every write");
        }
        Node::PrivateName(a) => {
            write!(out, "#{}", interner.resolve(a)).expect("a String takes every write");
        }
        Node::SmallInt(n) => {
            write!(out, "{n}").expect("a String takes every write");
        }
        Node::Number(n) => {
            write!(out, "{}", ast.number(n)).expect("a String takes every write");
        }
        Node::Str(s) => {
            write!(out, "{:?}", ast.text(s).to_string()).expect("a String takes every write");
        }
        Node::Bool(b) => {
            write!(out, "{b}").expect("a String takes every write");
        }
        Node::Null => out.push_str("null"),
        Node::This => out.push_str("this"),
        Node::Super => out.push_str("super"),
        Node::Regex(p, f) => {
            write!(out, "/{}/{}", ast.text(p), ast.text(f)).expect("a String takes every write");
        }
        Node::Array(items) => list("array", ast.list(items), out),
        Node::ArrayPattern(items) => list("array-pattern", ast.list(items), out),
        Node::Object(items) => list("object", ast.list(items), out),
        Node::ObjectPattern(items) => list("object-pattern", ast.list(items), out),
        Node::Property {
            key,
            value,
            kind,
            computed,
            shorthand,
        } => {
            let tag = match kind {
                PropKind::Init => "prop",
                PropKind::Get => "get",
                PropKind::Set => "set",
                PropKind::Method => "method",
            };
            write!(
                out,
                "({tag}{}{}",
                if computed { " computed" } else { "" },
                if shorthand { " short" } else { "" }
            )
            .expect("a String takes every write");
            out.push(' ');
            write_node(ast, interner, key, out);
            out.push(' ');
            write_node(ast, interner, value, out);
            out.push(')');
        }
        Node::Spread(e) => list("spread", &[e], out),
        Node::RestElement(e) => list("rest", &[e], out),
        Node::AssignPattern { left, right } => list("default", &[left, right], out),
        Node::Unary { op, argument } => {
            write!(out, "({op:?} ").expect("a String takes every write");
            write_node(ast, interner, argument, out);
            out.push(')');
        }
        Node::Update {
            op,
            prefix,
            argument,
            ..
        } => {
            write!(
                out,
                "({op:?}{} ",
                if prefix { " prefix" } else { " postfix" }
            )
            .expect("a String takes every write");
            write_node(ast, interner, argument, out);
            out.push(')');
        }
        Node::Binary {
            op, left, right, ..
        } => {
            write!(out, "({op:?} ").expect("a String takes every write");
            write_node(ast, interner, left, out);
            out.push(' ');
            write_node(ast, interner, right, out);
            out.push(')');
        }
        Node::Logical { op, left, right } => {
            write!(out, "({op:?} ").expect("a String takes every write");
            write_node(ast, interner, left, out);
            out.push(' ');
            write_node(ast, interner, right, out);
            out.push(')');
        }
        Node::Assign {
            op, target, value, ..
        } => {
            write!(out, "({op:?} ").expect("a String takes every write");
            write_node(ast, interner, target, out);
            out.push(' ');
            write_node(ast, interner, value, out);
            out.push(')');
        }
        Node::Conditional {
            test,
            consequent,
            alternate,
        } => {
            list("if-else", &[test, consequent, alternate], out);
        }
        Node::Sequence(items) => list("seq", ast.list(items), out),
        Node::Member {
            object,
            property,
            computed,
            optional,
            ..
        } => {
            write!(
                out,
                "({}{} ",
                if optional { "?." } else { "." },
                if computed { "[]" } else { "" }
            )
            .expect("a String takes every write");
            write_node(ast, interner, object, out);
            out.push(' ');
            write_node(ast, interner, property, out);
            out.push(')');
        }
        Node::Call {
            callee,
            arguments,
            optional,
            ..
        } => {
            write!(out, "({} ", if optional { "?call" } else { "call" })
                .expect("a String takes every write");
            write_node(ast, interner, callee, out);
            for &arg in ast.list(arguments) {
                out.push(' ');
                write_node(ast, interner, arg, out);
            }
            out.push(')');
        }
        Node::New { callee, arguments } => {
            out.push_str("(new ");
            write_node(ast, interner, callee, out);
            for &arg in ast.list(arguments) {
                out.push(' ');
                write_node(ast, interner, arg, out);
            }
            out.push(')');
        }
        Node::OptionalChain(e) => list("chain", &[e], out),
        Node::MetaProperty { meta, property } => {
            write!(
                out,
                "{}.{}",
                interner.resolve(meta),
                interner.resolve(property)
            )
            .expect("a String takes every write");
        }
        Node::ImportCall {
            source, options, ..
        } => list("import-call", &[source, options], out),
        Node::Function(f) => {
            let func = ast.func(f);
            write!(
                out,
                "(fn {:?} params(",
                interner.resolve(func.name).to_string()
            )
            .expect("a String takes every write");
            for (n, &p) in ast.list(func.params).iter().enumerate() {
                if n > 0 {
                    out.push(' ');
                }
                write_node(ast, interner, p, out);
            }
            out.push_str(") ");
            write_node(ast, interner, func.body, out);
            out.push(')');
        }
        Node::Class(c) => {
            let class = ast.class(c);
            write!(
                out,
                "(class {:?} ",
                interner.resolve(class.name).to_string()
            )
            .expect("a String takes every write");
            write_node(ast, interner, class.super_class, out);
            for &m in ast.list(class.body) {
                out.push(' ');
                write_node(ast, interner, m, out);
            }
            out.push(')');
        }
        Node::Yield { argument, delegate } => {
            write!(out, "({} ", if delegate { "yield*" } else { "yield" })
                .expect("a String takes every write");
            write_node(ast, interner, argument, out);
            out.push(')');
        }
        Node::Await(e) => list("await", &[e], out),
        Node::Template { quasis, exprs } => {
            out.push_str("(template");
            for &q in ast.list(quasis) {
                out.push(' ');
                write_node(ast, interner, q, out);
            }
            for &e in ast.list(exprs) {
                out.push_str(" $");
                write_node(ast, interner, e, out);
            }
            out.push(')');
        }
        Node::TemplateElement { cooked, raw } => {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the test builds its text in a String, which takes every write"
            )]
            let _ = if cooked.is_some() {
                write!(out, "{:?}", ast.text(cooked).to_string())
            } else {
                write!(out, "<bad:{:?}>", ast.text(raw).to_string())
            };
        }
        Node::TaggedTemplate { tag, quasi } => list("tagged", &[tag, quasi], out),
        Node::VarDecl { kind, declarations } => {
            write!(out, "({kind:?}").expect("a String takes every write");
            for &d in ast.list(declarations) {
                out.push(' ');
                write_node(ast, interner, d, out);
            }
            out.push(')');
        }
        Node::VarDeclarator { id: binding, init } => list("=", &[binding, init], out),
        Node::If {
            test,
            consequent,
            alternate,
        } => list("if", &[test, consequent, alternate], out),
        Node::For {
            init,
            test,
            update,
            body,
        } => list("for", &[init, test, update, body], out),
        Node::ForInOf {
            left,
            right,
            body,
            of,
            is_await,
        } => {
            write!(
                out,
                "(for-{}{} ",
                if of { "of" } else { "in" },
                if is_await { "-await" } else { "" }
            )
            .expect("a String takes every write");
            write_node(ast, interner, left, out);
            out.push(' ');
            write_node(ast, interner, right, out);
            out.push(' ');
            write_node(ast, interner, body, out);
            out.push(')');
        }
        Node::While { test, body } => list("while", &[test, body], out),
        Node::DoWhile { body, test } => list("do-while", &[body, test], out),
        Node::Break(a) => {
            write!(out, "(break {})", interner.resolve(a)).expect("a String takes every write");
        }
        Node::Continue(a) => {
            write!(out, "(continue {})", interner.resolve(a)).expect("a String takes every write");
        }
        Node::Return(e) => list("return", &[e], out),
        Node::With { object, body } => list("with", &[object, body], out),
        Node::Labeled { label, body } => {
            write!(out, "(label {} ", interner.resolve(label)).expect("a String takes every write");
            write_node(ast, interner, body, out);
            out.push(')');
        }
        Node::Switch {
            discriminant,
            cases,
        } => {
            out.push_str("(switch ");
            write_node(ast, interner, discriminant, out);
            for &c in ast.list(cases) {
                out.push(' ');
                write_node(ast, interner, c, out);
            }
            out.push(')');
        }
        Node::SwitchCase { test, consequent } => {
            out.push_str("(case ");
            write_node(ast, interner, test, out);
            for &s in ast.list(consequent) {
                out.push(' ');
                write_node(ast, interner, s, out);
            }
            out.push(')');
        }
        Node::Throw(e) => list("throw", &[e], out),
        Node::Try {
            block,
            handler,
            finalizer,
        } => list("try", &[block, handler, finalizer], out),
        Node::CatchClause { param, body } => list("catch", &[param, body], out),
        Node::MethodDef {
            key,
            value,
            kind,
            is_static,
            computed,
        } => {
            write!(
                out,
                "(m {kind:?}{}{} ",
                if is_static { " static" } else { "" },
                if computed { " computed" } else { "" }
            )
            .expect("a String takes every write");
            write_node(ast, interner, key, out);
            out.push(' ');
            write_node(ast, interner, value, out);
            out.push(')');
        }
        Node::PropertyDef {
            key,
            value,
            is_static,
            computed,
        } => {
            write!(
                out,
                "(field{}{} ",
                if is_static { " static" } else { "" },
                if computed { " computed" } else { "" }
            )
            .expect("a String takes every write");
            write_node(ast, interner, key, out);
            out.push(' ');
            write_node(ast, interner, value, out);
            out.push(')');
        }
        Node::StaticBlock(body) => list("static-block", ast.list(body), out),
        Node::Debugger => out.push_str("(debugger)"),
        Node::BigInt(s, radix) => {
            write!(out, "{}n#{radix}", ast.text(s)).expect("a String takes every write");
        }
        Node::Import(_) => out.push_str("(import)"),
        Node::ImportSpecifier { .. } => out.push_str("(import-spec)"),
        Node::ImportAttribute { .. } => out.push_str("(import-attr)"),
        Node::ExportNamed(_) => out.push_str("(export)"),
        Node::ExportSpecifier { .. } => out.push_str("(export-spec)"),
        Node::ExportDefault(e) => list("export-default", &[e], out),
        Node::ExportAll(_) => out.push_str("(export-all)"),
    }
}

#[test]
fn precedence() {
    assert_eq!(dump("a + b * c;"), "(program (stmt (Add a (Mul b c))))");
    assert_eq!(dump("a * b + c;"), "(program (stmt (Add (Mul a b) c)))");
    // `**` is the only right-associative operator.
    assert_eq!(dump("a ** b ** c;"), "(program (stmt (Pow a (Pow b c))))");
    assert_eq!(dump("a - b - c;"), "(program (stmt (Sub (Sub a b) c)))");
    assert_eq!(dump("a || b && c;"), "(program (stmt (Or a (And b c))))");
    assert_eq!(
        dump("a = b = c;"),
        "(program (stmt (Assign a (Assign b c))))"
    );
    assert_eq!(
        dump("a ? b : c ? d : e;"),
        "(program (stmt (if-else a b (if-else c d e))))"
    );
}

#[test]
fn a_number_is_stored_inline_when_it_fits() {
    assert_eq!(dump("1;"), "(program (stmt 1))");
    assert_eq!(dump("1.5;"), "(program (stmt 1.5))");
    assert_eq!(dump("1e21;"), "(program (stmt 1000000000000000000000))");
    assert_eq!(dump("0xFF;"), "(program (stmt 255))");
}

#[test]
fn calls_and_member_access_chain_left_to_right() {
    assert_eq!(dump("a.b.c;"), "(program (stmt (. (. a b) c)))");
    assert_eq!(dump("a()();"), "(program (stmt (call (call a))))");
    assert_eq!(
        dump("a[b].c(d);"),
        "(program (stmt (call (. (.[] a b) c) d)))"
    );
    // `new a.b()` constructs `a.b`. The call belongs to the `new`.
    assert_eq!(dump("new a.b();"), "(program (stmt (new (. a b))))");
    assert_eq!(
        dump("new a.b()();"),
        "(program (stmt (call (new (. a b)))))"
    );
}

#[test]
fn an_optional_chain_wraps_the_whole_chain() {
    // `a?.b.c` must short-circuit the `.c` too, so the chain node has to be outermost.
    assert_eq!(dump("a?.b.c;"), "(program (stmt (chain (. (?. a b) c))))");
    assert_eq!(dump("a.b?.();"), "(program (stmt (chain (?call (. a b)))))");
}

#[test]
fn destructuring_rewrites_the_literal_into_a_pattern() {
    assert_eq!(
        dump("[a, b] = c;"),
        "(program (stmt (Assign (array-pattern a b) c)))"
    );
    assert_eq!(
        dump("({a} = c);"),
        "(program (stmt (Assign (object-pattern (prop short a a)) c)))"
    );
    assert_eq!(
        dump("[a = 1] = c;"),
        "(program (stmt (Assign (array-pattern (default a 1)) c)))"
    );
    assert_eq!(
        dump("[...a] = c;"),
        "(program (stmt (Assign (array-pattern (rest a)) c)))"
    );
    // An array literal not assigned to stays an array literal.
    assert_eq!(dump("[a, b];"), "(program (stmt (array a b)))");
}

#[test]
fn an_arrow_head_is_rewritten_from_an_expression() {
    assert_eq!(
        dump("(a, b) => a;"),
        "(program (stmt (fn \"\" params(a b) a)))"
    );
    assert_eq!(dump("() => 1;"), "(program (stmt (fn \"\" params() 1)))");
    assert_eq!(dump("x => x;"), "(program (stmt (fn \"\" params(x) x)))");
    assert_eq!(
        dump("({a}) => a;"),
        "(program (stmt (fn \"\" params((object-pattern (prop short a a))) a)))"
    );
    assert_eq!(
        dump("(...a) => a;"),
        "(program (stmt (fn \"\" params((rest a)) a)))"
    );
}

#[test]
fn an_arrow_has_no_more_parameters_than_a_function_has_room_for() {
    // 65525 parameters fit and 65526 do not, the receiver counted, however the function is written.
    let names = |count: usize| {
        (0..count)
            .map(|n| format!("x{n}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    ok(&format!("({}) => 0;", names(65_525)));
    bad(&format!("({}) => 0;", names(65_526)));
    ok(&format!("(function({}) {{}});", names(65_525)));
    bad(&format!("(function({}) {{}});", names(65_526)));
}

#[test]
fn a_duplicate_among_many_parameters_is_found_wherever_it_is() {
    // A name used twice is found at the end of a long list as at its start.
    let names = |count: usize| {
        (0..count)
            .map(|n| format!("x{n}"))
            .collect::<Vec<_>>()
            .join(",")
    };
    ok(&format!("({}) => 0;", names(40_000)));
    bad(&format!("({},x7) => 0;", names(40_000)));
    bad(&format!("(x39999,{}) => 0;", names(40_000)));
    bad(&format!(
        "(function({},x0) {{ 'use strict'; }});",
        names(100)
    ));
    ok(&format!("(function({},x0) {{}});", names(100)));
}

#[test]
fn a_run_of_numbers_is_every_element_it_was() {
    // Numbers followed by `,` or `]` are read straight from the text, anything else by the grammar.
    assert_eq!(
        dump("[730,402,8776];"),
        "(program (stmt (array 730 402 8776)))"
    );
    assert_eq!(
        dump("[1,2,3.5,4,0x10,5];"),
        "(program (stmt (array 1 2 3.5 4 16 5)))"
    );
    assert_eq!(dump("[1,2,,3,];"), "(program (stmt (array 1 2 _ 3)))");
    assert_eq!(dump("[1,2, 3,4];"), "(program (stmt (array 1 2 3 4)))");
    assert_eq!(
        dump("[0,1,10,1e3,999999999999999,1000000000000000];"),
        "(program (stmt (array 0 1 10 1000 999999999999999 1000000000000000)))"
    );
    assert_eq!(dump("[1,2,a,3];"), "(program (stmt (array 1 2 a 3)))");
    assert_eq!(dump("[1,2+3,4];"), "(program (stmt (array 1 (Add 2 3) 4)))");
    // A leading zero is a legacy octal.
    assert_eq!(dump("[1,010,2];"), "(program (stmt (array 1 8 2)))");
    bad("'use strict'; [1,010,2];");
    // Numbers are no pattern, also in a dropped body.
    bad("[1,2,3] = x;");
    bad("function f() { [1,2,3] = x; }");
    let mut interner = Interner::new();
    let parsed = rockjumper_syntax::Parser::new(
        b"function f() { var t = [1,2,3,4]; [5,6] = t; }",
        &mut interner,
        SourceKind::Script,
    )
    .lazy(true)
    .parse();
    assert!(
        !parsed.errors.is_empty(),
        "the dropped body still reports [5,6] = t"
    );
}

#[test]
fn holes_are_the_absent_node() {
    assert_eq!(dump("[1, , 3];"), "(program (stmt (array 1 _ 3)))");
    assert_eq!(dump("for (;;) ;"), "(program (for _ _ _ (empty)))");
}

#[test]
fn semicolons_are_inserted_where_the_rule_says() {
    ok("a\nb");
    ok("a = 1\nb = 2");
    ok("{ a }");
    ok("do a; while (b) c;");
    bad("a b");
}

#[test]
fn a_newline_ends_a_restricted_production() {
    // `return\n1` returns undefined and then evaluates `1`.
    assert_eq!(
        dump("function f() { return\n1; }"),
        "(program (fn \"f\" params() (block (return _) (stmt 1))))"
    );
    assert_eq!(dump("a\n++b;"), "(program (stmt a) (stmt (Inc prefix b)))");
    bad("throw\n1;");
}

#[test]
fn a_regex_starting_with_an_equals_sign_may_follow_return_and_yield() {
    assert_eq!(
        dump("function f() { return /=/g; }"),
        "(program (fn \"f\" params() (block (return /=/g))))"
    );
    ok("function* g() { yield /=/; }");
    bad("function f() { return /= 1; }");
}

#[test]
fn an_arrow_may_not_be_on_the_next_line() {
    bad("var f = (a)\n=> a;");
}

#[test]
fn shorthand_with_a_default_is_only_a_pattern() {
    ok("({a = 1} = b);");
    ok("[{a = 1}] = b;");
    ok("({a = 1}) => a;");
    bad("({a = 1});");
    bad("[{a = 1}];");
    bad("f({a = 1});");
}

#[test]
fn empty_and_rest_parens_are_only_a_parameter_list() {
    ok("() => 1;");
    ok("(...a) => a;");
    ok("(a,) => a;");
    bad("();");
    bad("(...a);");
    bad("(a,);");
    bad("(,a) => a;");
}

#[test]
fn async_is_a_name_until_an_arrow_proves_otherwise() {
    assert_eq!(dump("async(a);"), "(program (stmt (call async a)))");
    assert_eq!(dump("async;"), "(program (stmt async))");
    assert_eq!(dump("async.x;"), "(program (stmt (. async x)))");
    ok("async (a) => a;");
    ok("async a => a;");
    // A line terminator breaks it back apart.
    assert_eq!(
        dump("async\na => a;"),
        "(program (stmt async) (stmt (fn \"\" params(a) a)))"
    );
}

#[test]
fn a_parenthesised_pattern_is_not_a_pattern() {
    ok("(a) = 1;");
    bad("([a]) = 1;");
    bad("({a}) = 1;");
    bad("(a, b) = 1;");
}

#[test]
fn coalescing_cannot_be_mixed_without_parentheses() {
    ok("a ?? b;");
    ok("(a || b) ?? c;");
    ok("a ?? (b || c);");
    bad("a || b ?? c;");
    bad("a ?? b || c;");
    bad("a && b ?? c;");
}

#[test]
fn a_unary_operand_of_exponentiation_needs_parentheses() {
    ok("(-a) ** b;");
    ok("a ** -b;");
    bad("-a ** b;");
    bad("typeof a ** b;");
    bad("!a ** b;");
}

#[test]
fn assignment_targets_must_be_assignable() {
    ok("a = 1;");
    ok("a.b = 1;");
    ok("a[b] = 1;");
    bad("1 = 1;");
    bad("a + b = 1;");
    // `f() = 1` is a run-time `ReferenceError` in sloppy code and an early error in strict.
    ok("f() = 1;");
    bad("'use strict'; f() = 1;");
    bad("a?.b = 1;");
    bad("++1;");
    bad("a++ ++;");
}

#[test]
fn a_number_may_not_be_followed_by_a_name() {
    bad("3in[];");
    ok("3 in [];");
}

#[test]
fn a_directive_turns_strict_mode_on() {
    ok("with (a) b;");
    bad("'use strict'; with (a) b;");
    bad("\"use strict\"; var eval = 1;");
    ok("var eval = 1;");
    // Written with an escape it is not the directive.
    ok("'use \\strict'; with (a) b;");
}

#[test]
fn strict_mode_reaches_into_functions() {
    bad("'use strict'; function f(a, a) {}");
    ok("function f(a, a) {}");
    bad("function f(a, a) { 'use strict'; }");
    // A non-simple parameter list cannot be followed by the directive at all.
    bad("function f(a = 1) { 'use strict'; }");
    bad("function f([a]) { 'use strict'; }");
    ok("function f(a) { 'use strict'; }");
}

#[test]
fn duplicate_parameters_depend_on_the_form() {
    ok("function f(a, a) {}");
    bad("(a, a) => 1;");
    bad("function f(a, a = 1) {}");
    // A generator with a simple parameter list is not `UniqueFormalParameters`, so this is legal
    // sloppy-mode code.
    ok("function* f(a, a) {}");
    ok("async function f(a, a) {}");
    bad("({ m(a, a) {} });");
    bad("class C { m(a, a) {} }");
}

#[test]
fn octal_literals_are_annex_b() {
    ok("0755;");
    ok("'\\101';");
    bad("'use strict'; 0755;");
    bad("'use strict'; '\\101';");
    ok("'use strict'; 0o755;");
}

#[test]
fn delete_of_a_name_is_a_strict_mode_error() {
    ok("delete a;");
    bad("'use strict'; delete a;");
    ok("'use strict'; delete a.b;");
}

#[test]
fn yield_is_only_an_operator_in_a_generator() {
    ok("var yield = 1;");
    ok("function f() { yield; }");
    ok("function* f() { yield 1; }");
    ok("function* f() { yield* a; }");
    bad("function* f() { var yield = 1; }");
    bad("'use strict'; var yield = 1;");
    // A generator's *parameters* may not contain a yield expression.
    bad("function* f(a = yield) {}");
}

#[test]
fn await_is_only_an_operator_where_it_is_declared_to_be() {
    ok("var await = 1;");
    ok("function f() { await; }");
    ok("async function f() { await a; }");
    bad("async function f() { var await = 1; }");
    bad_module("var await = 1;");
    ok_module("await 1;");
}

#[test]
fn in_is_disabled_in_a_for_head() {
    ok("for (var a in b) ;");
    ok("for ((a in b);;) ;");
    ok("for (a of b) ;");
    // `for (a in b; ;)` would need the `in` to be an operator, which it is not.
    bad("for (a in b; ;) ;");
}

#[test]
fn return_needs_a_function() {
    bad("return;");
    ok("function f() { return; }");
    ok("() => { return; };");
}

#[test]
fn break_and_continue_need_somewhere_to_go() {
    ok("while (a) break;");
    ok("while (a) continue;");
    ok("switch (a) { case 1: break; }");
    bad("break;");
    bad("continue;");
    bad("switch (a) { case 1: continue; }");
    ok("a: while (b) continue a;");
    bad("a: { continue a; }");
    bad("a: b: a: ;");
    bad("break nowhere;");
}

#[test]
fn classes() {
    ok("class C {}");
    ok("class C extends D {}");
    ok("class C { m() {} get a() {} set a(v) {} static m() {} }");
    ok("class C { constructor() {} }");
    ok("class C { x = 1; static y = 2; #z = 3; }");
    ok("class C { static { this.x = 1; } }");
    ok("(class {});");
    bad("class {}");
    bad("class C { constructor() {} constructor() {} }");
    bad("class C { get constructor() {} }");
    bad("class C { *constructor() {} }");
    bad("class C { static prototype() {} }");
    bad("class C { constructor = 1; }");
    bad("class C extends D ? E : F {}");
}

#[test]
fn a_class_body_is_always_strict() {
    bad("class C { m() { with (a) b; } }");
    bad("class C { m() { var eval = 1; } }");
}

#[test]
fn super_is_only_allowed_where_it_means_something() {
    ok("class C extends D { constructor() { super(); } }");
    ok("class C { m() { super.x; } }");
    ok("({ m() { super.x; } });");
    bad("class C { m() { super(); } }");
    bad("function f() { super.x; }");
    bad("super.x;");
}

#[test]
fn private_names_are_resolved_across_the_whole_class() {
    ok("class C { #x; m() { return this.#x; } }");
    // Used before declared, which is legal.
    ok("class C { m() { return this.#x; } #x; }");
    // An inner class may use an outer one's.
    ok("class C { #x; m() { class D { n(o) { return o.#x; } } } }");
    ok("class C { #x; m(o) { return #x in o; } }");
    bad("class C { m() { return this.#x; } }");
    bad("this.#x;");
    bad("class C { #x; #x; }");
    bad("class C { #constructor; }");
    // An outer class may not use an inner one's.
    bad("class C { m() { class D { #x; } return this.#x; } }");
}

#[test]
fn let_is_a_declaration_only_where_it_looks_like_one() {
    ok("let a = 1;");
    ok("let [a] = b;");
    ok("let {a} = b;");
    ok("let = 1;");
    ok("let;");
    ok("let\na;");
    bad("let let = 1;");
    bad("'use strict'; let = 1;");
}

#[test]
fn const_needs_a_value() {
    ok("const a = 1;");
    bad("const a;");
    ok("for (const a of b) ;");
    ok("for (const a in b) ;");
    bad("for (const a; ;) ;");
}

#[test]
fn a_destructuring_declaration_needs_a_value() {
    bad("var [a];");
    bad("let {a};");
    ok("var [a] = b;");
}

#[test]
fn a_declaration_is_not_a_statement() {
    ok("if (a) ; else ;");
    bad("if (a) let b = 1;");
    bad("if (a) class B {}");
    bad("while (a) const b = 1;");
    // Annex B allows a bare function declaration as the body of an `if` in sloppy mode. Strict mode
    // does not, and neither does a loop.
    bad("while (a) function f() {}");
}

#[test]
fn for_heads() {
    ok("for (var a = 1; a < 2; a++) ;");
    ok("for (let a of b) ;");
    ok("for ([a, b] of c) ;");
    ok("for ({a} of b) ;");
    ok("async function f() { for await (const a of b) ; }");
    bad("for (var a, b in c) ;");
    bad("for (let a = 1 of b) ;");
    // Annex B keeps `for (var x = 1 in y)` alive in sloppy mode only.
    ok("for (var a = 1 in b) ;");
    bad("'use strict'; for (var a = 1 in b) ;");
    bad("for await (const a of b) ;");
}

#[test]
fn try_needs_a_catch_or_a_finally() {
    ok("try {} catch {}");
    ok("try {} catch (e) {}");
    ok("try {} finally {}");
    ok("try {} catch ({a}) {}");
    bad("try {}");
    bad("try {} catch ([a, a]) {}");
}

// Objects, templates, regular expressions

#[test]
fn object_literals() {
    ok("({a: 1, b, [c]: d, 'e': 1, 1: 2, ...f});");
    ok("({get a() {}, set a(v) {}, async m() {}, *g() {}, async *h() {}});");
    ok("({get: 1, set: 2, async: 3});");
    ok("({__proto__: a});");
    ok("({['__proto__']: a, __proto__: b});");
    ok("({__proto__: a, ['__proto__']: b});");
    bad("({__proto__: a, __proto__: b});");
    ok("({__proto__, __proto__: a});");
    bad("({get a(v) {}});");
    bad("({set a() {}});");
    bad("({set a(...v) {}});");
}

#[test]
fn templates() {
    assert_eq!(dump("`a`;"), "(program (stmt (template \"a\")))");
    assert_eq!(
        dump("`a${b}c`;"),
        "(program (stmt (template \"a\" \"c\" $b)))"
    );
    ok("`${`${a}`}`;");
    ok("tag`a${b}c`;");
    // A bad escape is only allowed in a tagged template.
    ok("tag`\\u{}`;");
    bad("`\\u{}`;");
    bad("a?.b`c`;");
}

#[test]
fn regular_expressions_are_only_read_where_one_could_go() {
    assert_eq!(dump("/a/g;"), "(program (stmt /a/g))");
    assert_eq!(dump("a / b / c;"), "(program (stmt (Div (Div a b) c)))");
    ok("a = /b/;");
    ok("f(/a/);");
    ok("[/a/];");
    ok("typeof /a/;");
    bad("/a/gg;");
    bad("/a/x;");
    bad("/a/uv;");
}

#[test]
fn modules() {
    ok_module("import a from 'm';");
    ok_module("import * as a from 'm';");
    ok_module("import {a, b as c} from 'm';");
    ok_module("import a, {b} from 'm';");
    ok_module("import a, * as b from 'm';");
    ok_module("import 'm';");
    ok_module("import a from 'm' with { type: 'json' };");
    ok_module("var a; export {a};");
    // A name can only be exported if the module has it.
    bad_module("export {a};");
    ok_module("export {a as b} from 'm';");
    ok_module("export * from 'm';");
    ok_module("export * as ns from 'm';");
    ok_module("export default 1;");
    ok_module("export default function () {}");
    ok_module("export default class {}");
    ok_module("export var a = 1;");
    ok_module("export function f() {}");
    ok_module("import {'a' as b} from 'm';");
    bad_module("import {default} from 'm';");
    ok_module("import {default as a} from 'm';");
    bad_module("import a from 'm' with { type: 'json', type: 'css' };");
    // The older `assert` spelling is gone, and a call of `assert` on the next line is a statement.
    bad_module("import a from 'm' assert { type: 'json' };");
    bad_module("export * from 'm' assert { type: 'json' };");
    ok_module("import a from 'm'\nassert({ type: 'json' });");
    // `default` can only be exported once, but that is a scope question and not a grammatical one.
    ok_module("export default 1;");
}

#[test]
fn import_and_export_are_module_only() {
    bad("import a from 'm';");
    bad("export {a};");
    // But the two expression forms are fine in a script.
    ok("import('m');");
    bad("import.meta;");
    ok_module("import.meta;");
}

#[test]
fn a_module_is_strict_without_saying_so() {
    bad_module("with (a) b;");
    bad_module("var eval = 1;");
    bad_module("0755;");
}

#[test]
fn deep_nesting_reports_rather_than_crashing() {
    // A host gives the parser its stack size, since a test thread's stack is smaller than the main
    // one the limit assumes.
    let floor = rockjumper_syntax::stack_here().saturating_sub(1024 * 1024);
    rockjumper_syntax::set_stack_floor(floor);
    let deep = format!("{}1{}", "(".repeat(5000), ")".repeat(5000));
    let mut interner = Interner::new();
    let parsed = parse_script(deep.as_bytes(), &mut interner);
    assert!(!parsed.is_ok());
    rockjumper_syntax::set_stack_floor(0);
}

#[test]
fn a_broken_program_still_produces_a_tree() {
    let mut interner = Interner::new();
    let parsed = parse_script(b"var a = ; var b = 1;", &mut interner);
    assert!(!parsed.is_ok());
    assert!(parsed.ast.root().is_some());
    // The statement after the damaged one is still there.
    let Node::Program(body) = parsed.ast.node(parsed.ast.root()) else {
        panic!()
    };
    assert_eq!(parsed.ast.list(body).len(), 2);
}

#[test]
fn every_error_path_makes_progress() {
    // A parser that fails to consume a token loops forever. These are the inputs most likely to
    // find such a path.
    for source in [
        "}", ")", "]", "*", "=>", ":", ",", "...", "case", "else", "finally", "?", "@",
    ] {
        let mut interner = Interner::new();
        let parsed = parse_script(source.as_bytes(), &mut interner);
        assert!(!parsed.is_ok(), "{source}");
    }
}

#[test]
fn source_kind_defaults_to_script() {
    assert_eq!(SourceKind::default(), SourceKind::Script);
}

#[test]
fn a_percent_is_a_remainder_unless_a_native_is_wanted() {
    // Where natives are allowed, `%Name` is a native in primary position, and `a%b` stays a
    // remainder.
    rockjumper_syntax::privileged(|| {
        ok("function mod(a, b) { return a%b };\n%PrepareFunctionForOptimization(mod);");
        ok("x = 10%x+1; y = [1, 2][1]%x; z = (7)%x; %Foo(1) % %Bar(2);");
        ok("const f = () => %Foo(); new %Foo(); typeof %Foo");
        bad("a % ;");
        bad("% 5");
        bad("%Foo(...xs)");
    });
    // Everywhere else it is the operator and nothing more.
    bad("%Foo()");
    ok("a%b; a %= b");
}

#[test]
fn a_parse_on_a_small_thread_ends_deep_nesting_in_an_error() {
    // With a floor finder set any thread may parse. Nesting past its stack ends in an error, not in
    // the guard page.
    rockjumper_syntax::set_thread_floor(|here| here.saturating_sub(256 << 10));
    let refused = std::thread::Builder::new()
        .stack_size(512 << 10)
        .spawn(|| {
            let source = format!("{}1{}", "(".repeat(3500), ")".repeat(3500));
            let mut interner = Interner::new();
            !parse_script(source.as_bytes(), &mut interner).is_ok()
        })
        .expect("a thread")
        .join()
        .expect("the thread ends");
    assert!(refused);
}

#[test]
fn a_word_reserved_only_in_strict_code_is_named_where_it_was_unexpected() {
    for word in [
        "interface",
        "package",
        "implements",
        "private",
        "protected",
        "public",
    ] {
        let source = format!("A {word}");
        let mut interner = Interner::new();
        let parsed = parse_script(source.as_bytes(), &mut interner);
        let message = parsed.errors.reported().map(|e| e.message.clone());
        assert_eq!(
            message.as_deref(),
            Some(format!("Unexpected identifier '{word}'").as_str()),
            "`{source}`"
        );
    }
}

#[test]
fn a_tree_past_its_allowance_gives_the_parse_up_and_the_next_parse_is_whole() {
    // A tree past the allowance is abandoned as it grows. The allowance is per thread, reset after.
    let source = format!("var x = 0;{}", "x++;".repeat(200_000));
    let mut interner = Interner::new();
    rockjumper_syntax::set_tree_allowance(1 << 20);
    let given_up = parse_script(source.as_bytes(), &mut interner);
    let small = parse_script(b"x++;", &mut interner);
    let lazily =
        rockjumper_syntax::Parser::new(source.as_bytes(), &mut interner, SourceKind::Script)
            .lazy(true)
            .parse();
    rockjumper_syntax::set_tree_allowance(0);
    let whole = parse_script(source.as_bytes(), &mut interner);
    assert!(given_up.errors.was_exhausted() && !given_up.is_ok());
    assert!(small.is_ok() && !small.errors.was_exhausted());
    assert!(lazily.errors.was_exhausted());
    assert!(whole.is_ok() && !whole.errors.was_exhausted());
}
