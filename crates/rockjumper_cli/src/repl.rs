// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The interactive console.
//!
//! An unfinished program continues on the next line. Each line runs as a script, so `let x = 1`
//! on one line and `x` on the next work.

use rockjumper::{Api, Engine, Value};

use crate::edit::{Completion, Editor, Line};
use crate::options::Options;

/// The history file in the home directory, `HOME` on Unix and `USERPROFILE` on Windows.
pub(crate) fn history_path() -> Option<String> {
    let home = std::env::home_dir()?;
    Some(
        home.join(".rockjumper_history")
            .to_string_lossy()
            .to_string(),
    )
}

/// Runs the console until the input ends or `.exit`.
pub(crate) fn run(engine: &mut Engine, options: &Options) {
    let mut editor = Editor::new();
    // The version, so a person at the prompt knows the build.
    println!(
        "rockjumper {} — `.help` for the console's own commands",
        env!("CARGO_PKG_VERSION")
    );

    // The unfinished program typed so far.
    let mut pending = String::new();
    let mut blanks = 0;
    loop {
        let prompt = if pending.is_empty() {
            "rockjumper> "
        } else {
            "...  "
        };
        let line = match editor.read(prompt, &mut |text, at| completions(engine, text, at)) {
            Line::Eof => break,
            // Ctrl-C drops what was typed.
            Line::Interrupted => {
                pending.clear();
                blanks = 0;
                continue;
            }
            Line::Text(line) => line,
        };

        if pending.is_empty() {
            if line.trim().is_empty() {
                continue;
            }
            // Console commands like `.help` and `.load`. No program starts with a dot and a letter.
            if let Some(rest) = line.trim().strip_prefix('.')
                && rest.starts_with(char::is_alphabetic)
            {
                command(engine, rest, &editor);
                continue;
            }
        }

        // A line ending in a backslash always continues.
        if let Some(head) = line.strip_suffix('\\') {
            pending.push_str(head);
            pending.push('\n');
            continue;
        }

        // Two blank lines give up on an unfinished program and print its syntax error.
        if line.trim().is_empty() {
            blanks += 1;
        } else {
            blanks = 0;
        }
        pending.push_str(&line);
        if blanks < 2 && incomplete(&pending) {
            pending.push('\n');
            continue;
        }

        let source = std::mem::take(&mut pending);
        blanks = 0;
        editor.remember(&source);
        evaluate(engine, &source, options);
    }
    editor.save();
}

/// Runs one line and prints its value.
fn evaluate(engine: &mut Engine, source: &str, options: &Options) {
    if options.print_bytecode {
        print!("{}", rockjumper::host::bytecode_listing(source));
    }
    let source = crate::run::as_written(engine, source, options);
    let result = engine.eval(&source);
    // Run the jobs the line queued first, so a `then` at the prompt runs before the next prompt.
    engine.run_jobs();
    match result {
        Ok(value) => {
            if options.test_shell {
                // `--test` prints `String(value)`, and nothing for `undefined`.
                if value != Value::UNDEFINED
                    && let Ok(text) = engine.to_rust_string(value)
                {
                    println!("{text}");
                }
            } else {
                let text = engine.inspect(value);
                println!("{text}");
            }
        }
        Err(error) => {
            let text = engine.inspect(error);
            eprintln!("Uncaught {text}");
        }
    }
}

/// The console's own commands, like `.help`.
fn command(engine: &mut Engine, line: &str, editor: &Editor) {
    let (name, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    match name {
        "help" => print!("{HELP}"),
        "exit" | "quit" => {
            editor.save();
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a console that has gone away has nobody to tell"
            )]
            let _ = std::io::Write::flush(&mut std::io::stdout());
            std::process::exit(0);
        }
        "clear" => print!("\x1b[H\x1b[2J"),
        "load" => {
            if rest.is_empty() {
                eprintln!(".load wants a file");
                return;
            }
            match std::fs::read(rest) {
                Ok(bytes) => match engine.eval_bytes(&bytes) {
                    Ok(_) => engine.run_jobs(),
                    Err(error) => {
                        let text = engine.inspect(error);
                        eprintln!("Uncaught {text}");
                    }
                },
                Err(error) => eprintln!(".load: cannot read `{rest}`: {error}"),
            }
        }
        "gc" => {
            let before = engine.memory();
            engine.collect_major();
            let after = engine.memory();
            println!("{} KB, was {} KB", after / 1024, before / 1024);
        }
        "stats" => {
            // One figure a line. Each report is one line of figures separated by spaces.
            for report in [engine.sizes(), engine.heap_report()] {
                for figure in report.split("  ").map(str::trim).filter(|f| !f.is_empty()) {
                    println!("{figure}");
                }
            }
        }
        "history" => {
            for line in editor.history() {
                println!("{line}");
            }
        }
        other => eprintln!("no console command `.{other}`; `.help` lists them"),
    }
}

// Starts on the first line, as a trailing `\` would also drop the next line's indentation.
const HELP: &str = "  .help           this
  .load <file>    run a file in this realm, as though its text had been typed
  .gc             collect, and say what the heap holds before and after
  .stats          what the engine is holding: objects, strings, shapes, compiled code
  .history        every line this console has been given
  .clear          clear the screen
  .exit           leave (so does Ctrl-D on an empty line)

  A line that is not a complete program is continued at `...`; two blank lines give up on it.
  Tab completes a global or a property of one, and the arrow keys walk the history.
";

/// Whether the source so far cannot be a whole program yet.
///
/// Scans brackets, strings, templates and comments without parsing. A regular expression's
/// brackets count too, which errs toward showing the error.
fn incomplete(source: &str) -> bool {
    /// What is still open, innermost last.
    enum Open {
        /// A `(`, `[` or `{`.
        Bracket,
        /// A backtick, and the template text after it.
        Template,
        /// A template's `${`, closed by `}`.
        Interpolation,
    }

    let mut open: Vec<Open> = Vec::new();
    let mut chars = source.chars().peekable();
    while let Some(c) = chars.next() {
        // Inside template text only the closing backtick and `${` matter.
        if matches!(open.last(), Some(Open::Template)) {
            match c {
                '\\' => {
                    chars.next();
                }
                '`' => {
                    open.pop();
                }
                '$' if chars.peek() == Some(&'{') => {
                    chars.next();
                    open.push(Open::Interpolation);
                }
                _ => {}
            }
            continue;
        }
        match c {
            // A line comment cannot be unfinished.
            '/' if chars.peek() == Some(&'/') => {
                for c in chars.by_ref() {
                    if c == '\n' {
                        break;
                    }
                }
            }
            // An unclosed `/*` means the line is still being written.
            '/' if chars.peek() == Some(&'*') => {
                chars.next();
                let mut closed = false;
                while let Some(c) = chars.next() {
                    if c == '*' && chars.peek() == Some(&'/') {
                        chars.next();
                        closed = true;
                        break;
                    }
                }
                if !closed {
                    return true;
                }
            }
            // A quoted string cannot span lines, so `'abc` is an error, not an unfinished program.
            '\'' | '"' => {
                let quote = c;
                while let Some(c) = chars.next() {
                    match c {
                        '\\' => {
                            chars.next();
                        }
                        '\n' => break,
                        c if c == quote => break,
                        _ => {}
                    }
                }
            }
            '`' => open.push(Open::Template),
            '(' | '[' | '{' => open.push(Open::Bracket),
            ')' | ']' => {
                if matches!(open.last(), Some(Open::Bracket)) {
                    open.pop();
                }
            }
            // `}` closes either a bracket or an interpolation.
            '}' => {
                open.pop();
            }
            _ => {}
        }
    }
    // Unfinished if anything is open or the line ends in a backslash.
    !open.is_empty() || source.ends_with('\\')
}

/// The completions of the word under the cursor, a global or a property after the last dot.
fn completions(engine: &mut Engine, text: &str, at: usize) -> Completion {
    let chars: Vec<char> = text.chars().collect();
    let at = at.min(chars.len());
    let mut from = at;
    while from > 0
        && (chars[from - 1].is_alphanumeric() || matches!(chars[from - 1], '_' | '$' | '.'))
    {
        from -= 1;
    }
    let token: String = chars[from..at].iter().collect();
    let (path, prefix) = match token.rsplit_once('.') {
        Some((path, prefix)) => (path, prefix.to_string()),
        None => ("", token.clone()),
    };

    let mut names = if path.is_empty() {
        let mut names = own_names(engine, engine.global_object());
        names.extend(KEYWORDS.iter().map(|word| (*word).to_string()));
        names
    } else {
        match resolve(engine, path) {
            Some(object) => reachable_names(engine, object),
            None => Vec::new(),
        }
    };
    names.retain(|name| name.starts_with(&prefix));
    names.sort_unstable();
    names.dedup();
    Completion {
        from: at - prefix.chars().count(),
        options: names,
    }
}

/// The object a dotted path names. `None` if any step is `undefined`.
fn resolve(engine: &mut Engine, path: &str) -> Option<rockjumper::ObjectId> {
    let mut current = engine.global_object();
    for segment in path.split('.') {
        if segment.is_empty() {
            return None;
        }
        let key = engine.key(segment);
        let value = engine.get(current, key).ok()?;
        if !value.is_object() {
            return None;
        }
        current = value.as_object().expect("an object");
    }
    Some(current)
}

/// An object's own property names.
fn own_names(engine: &mut Engine, object: rockjumper::ObjectId) -> Vec<String> {
    engine
        .ordinary_own_keys(object)
        .into_iter()
        .filter_map(|key| match key {
            rockjumper::PropertyKey::Name(_) => Some(engine.key_text(key)),
            _ => None,
        })
        .collect()
}

/// Own and inherited property names, so `[].ma` completes to `map`.
fn reachable_names(engine: &mut Engine, object: rockjumper::ObjectId) -> Vec<String> {
    let mut names = Vec::new();
    let mut current = object;
    for _ in 0..8 {
        names.extend(own_names(engine, current));
        match engine.get_prototype_of(current) {
            Ok(proto) if proto != rockjumper::ObjectId::NONE => current = proto,
            _ => break,
        }
    }
    names
}

/// Statement keywords, which the global names lack.
const KEYWORDS: &[&str] = &[
    "async",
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
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "let",
    "new",
    "null",
    "of",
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

#[cfg(test)]
mod tests {
    use super::incomplete;

    #[test]
    fn what_is_not_finished() {
        assert!(incomplete("function f() {"));
        assert!(incomplete("[1, 2,"));
        assert!(incomplete("`a ${1"));
        assert!(incomplete("/* still going"));
        // An unclosed string is an error, not an unfinished program.
        assert!(!incomplete("'unclosed"));
        assert!(incomplete("1 + 1 \\"));
        assert!(!incomplete("function f() {}"));
        assert!(!incomplete("1 + 1"));
        assert!(!incomplete("`a ${1} b`"));
        assert!(!incomplete("'a string with a } in it'"));
        assert!(!incomplete("// a comment"));
        assert!(!incomplete("x = { a: 1 }"));
    }
}
