// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Benchmarks the front end's phases on a file, the tokens alone and the tree with scopes.
//!
//! Without an engine, so each phase is measured alone. Cargo runs a benchmark in its crate's
//! directory, where a relative `FILE` starts.
//!
//! ```text
//! cargo bench -p rockjumper_syntax --bench frontbench -- FILE... [--iterations N]
//! ```
//!
//! All iterations share one interner, as in an engine, so from the second on every name is
//! already interned.
#![expect(clippy::print_stdout, reason = "the benchmark prints what it measures")]
use rockjumper_syntax::{Interner, Kind, Lexer, stats};

/// Whether a `/` after this token begins a regular expression rather than divides.
///
/// The lexer's guess, close enough to walk a file as the parser would.
fn regex_may_follow(previous: Kind) -> bool {
    !matches!(
        previous,
        Kind::Ident
            | Kind::Num
            | Kind::Str
            | Kind::BigInt
            | Kind::RParen
            | Kind::RBracket
            | Kind::RBrace
            | Kind::TemplateNoSub
            | Kind::TemplateTail
            | Kind::This
            | Kind::Super
            | Kind::True
            | Kind::False
            | Kind::Null
            | Kind::PrivateIdent
    )
}

fn lex_all(source: &[u8], interner: &mut Interner) -> usize {
    let mut lexer = Lexer::new(source, interner);
    let mut previous = Kind::Semi;
    let mut count = 0;
    // For each open template substitution, how many braces are open inside it. A `}` with none open
    // resumes the template.
    let mut substitutions: Vec<u32> = Vec::new();
    loop {
        let mut token = lexer.next_token();
        if matches!(token.kind(), Kind::Slash | Kind::SlashEq) && regex_may_follow(previous) {
            token = lexer.rescan_as_regex(token);
        }
        match token.kind() {
            Kind::LBrace => {
                if let Some(open) = substitutions.last_mut() {
                    *open += 1;
                }
            }
            Kind::RBrace => match substitutions.last_mut() {
                Some(0) => {
                    token = lexer.rescan_template_part(token);
                    if token.kind() == Kind::TemplateTail {
                        substitutions.pop();
                    }
                }
                Some(open) => *open -= 1,
                None => {}
            },
            Kind::TemplateHead => substitutions.push(0),
            _ => {}
        }
        count += 1;
        if token.kind() == Kind::Eof {
            return count;
        }
        previous = token.kind();
    }
}

/// A file's text, or that text as the body of `function t_() { … }`.
fn read(file: &str, wrap: bool) -> Vec<u8> {
    let source = std::fs::read(file).expect("a readable file");
    if !wrap {
        return source;
    }
    [&b"function t_() { "[..], &source, b"\n}"].concat()
}

/// Parses a script, whole or with its function bodies skipped.
fn parse(source: &[u8], interner: &mut Interner, lazy: bool) -> rockjumper_syntax::Parsed {
    rockjumper_syntax::Parser::new(source, interner, rockjumper_syntax::SourceKind::Script)
        .lazy(lazy)
        .parse()
}

fn main() {
    let mut iterations = 10;
    let mut files = Vec::new();
    // `--lex-only` and `--parse-only` run only that phase, `--iterations` times, for a profiler.
    let mut only = None;
    // `--lazy` skips bodies, as the engine reads a script. `--wrap` makes the file the body of a
    // function that is never called.
    let (mut lazy, mut wrap) = (false, false);
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--iterations" {
            iterations = args
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(iterations);
        } else if arg == "--lazy" {
            lazy = true;
        } else if arg == "--wrap" {
            wrap = true;
        } else if arg == "--lex-only" || arg == "--parse-only" {
            only = Some(arg);
        } else if arg == "--bench" {
            // The flag `cargo bench` passes every benchmark.
        } else {
            files.push(arg);
        }
    }
    if let Some(only) = only {
        let mut interner = Interner::new();
        for file in &files {
            let source = read(file, wrap);
            for _ in 0..iterations {
                if only == "--lex-only" {
                    std::hint::black_box(lex_all(&source, &mut interner));
                } else {
                    drop(std::hint::black_box(parse(&source, &mut interner, lazy)));
                }
            }
        }
        return;
    }
    stats::enable();
    println!(
        "{:<40} {:>7} {:>9} {:>8} {:>8} {:>9}",
        "file", "MB", "tokens", "lex ms", "parse ms", "MB/s parse"
    );
    for file in files {
        let source = read(&file, wrap);
        let mut interner = Interner::new();
        // Warm, the interner holds every name and the allocator has the tree's chunks ready.
        let tokens = lex_all(&source, &mut interner);
        drop(parse(&source, &mut interner, lazy));
        let mut lex = Vec::new();
        for _ in 0..iterations {
            let start = std::time::Instant::now();
            std::hint::black_box(lex_all(&source, &mut interner));
            lex.push(start.elapsed().as_secs_f64() * 1e3);
        }
        let parse_before = stats::PARSE.nanos();
        for _ in 0..iterations {
            let parsed = parse(&source, &mut interner, lazy);
            assert!(
                parsed.errors.is_empty(),
                "{file}: {:?}",
                parsed
                    .errors
                    .all()
                    .first()
                    .map(|e| e.display(&source).to_string())
            );
            drop(parsed);
        }
        let parse = (stats::PARSE.nanos() - parse_before) as f64 / 1e6 / f64::from(iterations);
        lex.sort_by(f64::total_cmp);
        let megabytes = source.len() as f64 / 1e6;
        let name = std::path::Path::new(&file)
            .file_name()
            .map_or_else(|| file.clone(), |n| n.to_string_lossy().into_owned());
        println!(
            "{name:<40} {megabytes:>7.2} {tokens:>9} {:>8.2} {parse:>8.2} {:>9.1}",
            lex[lex.len() / 2],
            megabytes / (parse / 1e3)
        );
    }
}
