// Copyright 2026 64birdkeepers (https://github.com/64birdkeepers)
//
// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Line editing at the prompt.
//!
//! The terminal is in raw mode and the line is redrawn after each key, on the prompt's row only,
//! so a long line scrolls sideways. Without a terminal, [`Editor::read`] reads a plain line.

use std::fmt::Write as _;
use std::io::{BufRead, Read, Write};

/// What the prompt returned.
pub(crate) enum Line {
    /// A line, without its newline.
    Text(String),
    /// Ctrl-C, the line is dropped and the prompt returns.
    Interrupted,
    /// Ctrl-D on an empty line, or the end of a pipe.
    Eof,
}

/// The completions of the word under the cursor.
pub(crate) struct Completion {
    /// Where the word starts, in characters from the line's start.
    pub from: usize,
    /// The candidates, without the part already typed.
    pub options: Vec<String>,
}

/// The prompt and its history.
pub(crate) struct Editor {
    /// Submitted lines, oldest first, including those loaded from the history file.
    history: Vec<String>,
    /// The history file.
    path: Option<std::path::PathBuf>,
    /// Whether input and output are a terminal. Not with `rockjumper < script.js`.
    terminal: bool,
}

/// History lines kept between runs.
const HISTORY_LIMIT: usize = 1000;

impl Editor {
    /// A prompt with the history of the last run.
    pub(crate) fn new() -> Self {
        let path = crate::repl::history_path().map(std::path::PathBuf::from);
        let history = path
            .as_ref()
            .and_then(|path| std::fs::read_to_string(path).ok())
            .map_or_default(|text| text.lines().map(str::to_string).collect());
        Self {
            history,
            path,
            terminal: is_terminal(),
        }
    }

    /// Adds a line to the history, unless it is empty or repeats the last one.
    pub(crate) fn remember(&mut self, line: &str) {
        if line.trim().is_empty() || self.history.last().is_some_and(|last| last == line) {
            return;
        }
        self.history.push(line.to_string());
    }

    /// Writes the history file, once when the console closes.
    pub(crate) fn save(&self) {
        let Some(path) = &self.path else { return };
        let from = self.history.len().saturating_sub(HISTORY_LIMIT);
        let text = self.history[from..].join("\n");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a history the disk refuses is lost, as any shell's is"
        )]
        let _ = std::fs::write(path, format!("{text}\n"));
    }

    /// The history, oldest first.
    pub(crate) fn history(&self) -> &[String] {
        &self.history
    }

    /// Reads one line.
    ///
    /// On Tab, `complete` gets the line and the cursor position and returns the completions.
    pub(crate) fn read(
        &self,
        prompt: &str,
        complete: &mut dyn FnMut(&str, usize) -> Completion,
    ) -> Line {
        if !self.terminal {
            return read_plainly(prompt);
        }
        match raw() {
            // No raw mode, for example `screen` without a pty, so read a plain line.
            None => read_plainly(prompt),
            Some(guard) => {
                let line = self.read_raw(prompt, complete);
                drop(guard);
                line
            }
        }
    }

    /// The key loop, redrawing the line after each key.
    fn read_raw(&self, prompt: &str, complete: &mut dyn FnMut(&str, usize) -> Completion) -> Line {
        let mut buffer: Vec<char> = Vec::new();
        let mut at = 0usize;
        // The history position for the arrow keys. Its end is the line being typed, kept so it
        // comes back after walking the history.
        let mut walked = self.history.len();
        let mut draft = String::new();
        let mut input = std::io::stdin().lock();

        print!("{prompt}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = std::io::stdout().flush();

        loop {
            let Some(key) = next_key(&mut input) else {
                return Line::Eof;
            };
            match key {
                Key::Enter => {
                    println!();
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a console that has gone away has nobody to tell"
                    )]
                    let _ = std::io::stdout().flush();
                    return Line::Text(buffer.iter().collect());
                }
                Key::Interrupt => {
                    println!("^C");
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a console that has gone away has nobody to tell"
                    )]
                    let _ = std::io::stdout().flush();
                    return Line::Interrupted;
                }
                Key::Eof => {
                    if buffer.is_empty() {
                        println!();
                        return Line::Eof;
                    }
                    // Ctrl-D inside a line deletes forward, as in every shell.
                    if at < buffer.len() {
                        buffer.remove(at);
                    }
                }
                Key::Char(c) => {
                    buffer.insert(at, c);
                    at += 1;
                }
                Key::Backspace => {
                    if at > 0 {
                        at -= 1;
                        buffer.remove(at);
                    }
                }
                Key::Delete => {
                    if at < buffer.len() {
                        buffer.remove(at);
                    }
                }
                Key::Left => at = at.saturating_sub(1),
                Key::Right => at = (at + 1).min(buffer.len()),
                Key::Home => at = 0,
                Key::End => at = buffer.len(),
                Key::WordLeft => at = word_left(&buffer, at),
                Key::WordRight => at = word_right(&buffer, at),
                Key::KillToEnd => buffer.truncate(at),
                Key::KillToStart => {
                    buffer.drain(..at);
                    at = 0;
                }
                Key::KillWord => {
                    let from = word_left(&buffer, at);
                    buffer.drain(from..at);
                    at = from;
                }
                Key::Clear => {
                    // Clear the screen, put the cursor at the top, and draw the line again.
                    print!("\x1b[H\x1b[2J");
                    print!("{prompt}");
                }
                Key::Up | Key::Down => {
                    if self.history.is_empty() {
                        continue;
                    }
                    if walked == self.history.len() {
                        draft = buffer.iter().collect();
                    }
                    walked = match key {
                        Key::Up => walked.saturating_sub(1),
                        _ => (walked + 1).min(self.history.len()),
                    };
                    let text = self.history.get(walked).unwrap_or(&draft);
                    buffer = text.chars().collect();
                    at = buffer.len();
                }
                Key::Tab => {
                    let text: String = buffer.iter().collect();
                    let found = complete(&text, at);
                    if found.options.is_empty() {
                        continue;
                    }
                    let typed: String = buffer[found.from..at].iter().collect();
                    let shared = common_prefix(&found.options);
                    if shared.len() > typed.len() {
                        // One candidate, or a start all of them share, is typed in.
                        let addition: Vec<char> = shared[typed.len()..].chars().collect();
                        for (n, c) in addition.iter().enumerate() {
                            buffer.insert(at + n, *c);
                        }
                        at += addition.len();
                    } else if found.options.len() > 1 {
                        // Nothing more is shared, so list the candidates and redraw the line.
                        println!();
                        print!("{}", columns(&found.options));
                        print!("{prompt}");
                    }
                }
            }
            refresh(prompt, &buffer, at);
        }
    }
}

/// Draws the prompt and the line with the cursor.
///
/// A line wider than the terminal scrolls so the cursor stays visible.
fn refresh(prompt: &str, buffer: &[char], at: usize) {
    let width = terminal_width();
    let prompt_width = prompt.chars().count();
    let mut from = 0;
    while prompt_width + at - from >= width && from < buffer.len() {
        from += 1;
    }
    let mut to = from;
    while to < buffer.len() && prompt_width + (to - from) < width.saturating_sub(1) {
        to += 1;
    }
    let shown: String = buffer[from..to].iter().collect();
    let mut out = std::io::stdout().lock();
    // Back to the row's start, draw the prompt and the visible line, then clear the rest.
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a console that has gone away has nobody to tell"
    )]
    let _ = write!(out, "\r{prompt}{shown}\x1b[0K");
    let column = prompt_width + (at - from);
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a console that has gone away has nobody to tell"
    )]
    let _ = write!(out, "\r");
    if column > 0 {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = write!(out, "\x1b[{column}C");
    }
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a console that has gone away has nobody to tell"
    )]
    let _ = out.flush();
}

/// The names in columns, as a shell lists completions.
fn columns(options: &[String]) -> String {
    let width = terminal_width();
    let longest = options
        .iter()
        .map(|option| option.chars().count())
        .max()
        .unwrap_or(0)
        + 2;
    let across = (width / longest).max(1);
    let mut out = String::new();
    for (n, option) in options.iter().enumerate() {
        write!(out, "{option:<longest$}").expect("a String takes every write");
        if n % across == across - 1 {
            out.push('\n');
        }
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// The longest common prefix of the candidates, which Tab fills in.
fn common_prefix(options: &[String]) -> String {
    let mut shared = options[0].clone();
    for option in &options[1..] {
        while !option.starts_with(&shared) {
            shared.pop();
            if shared.is_empty() {
                return shared;
            }
        }
    }
    shared
}

/// The start of the word to the left of the cursor.
fn word_left(buffer: &[char], at: usize) -> usize {
    let mut to = at;
    while to > 0 && !buffer[to - 1].is_alphanumeric() {
        to -= 1;
    }
    while to > 0 && buffer[to - 1].is_alphanumeric() {
        to -= 1;
    }
    to
}

/// The end of the word to the right of the cursor.
fn word_right(buffer: &[char], at: usize) -> usize {
    let mut to = at;
    while to < buffer.len() && !buffer[to].is_alphanumeric() {
        to += 1;
    }
    while to < buffer.len() && buffer[to].is_alphanumeric() {
        to += 1;
    }
    to
}

/// A keystroke, with escape sequences decoded.
enum Key {
    Char(char),
    Enter,
    Backspace,
    Delete,
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    WordLeft,
    WordRight,
    KillToEnd,
    KillToStart,
    KillWord,
    Clear,
    Tab,
    Interrupt,
    Eof,
}

/// Reads one keystroke, a byte, an escape sequence or a UTF-8 character.
fn next_key(input: &mut impl Read) -> Option<Key> {
    let first = byte(input)?;
    Some(match first {
        b'\r' | b'\n' => Key::Enter,
        0x03 => Key::Interrupt,
        0x04 => Key::Eof,
        0x01 => Key::Home,
        0x05 => Key::End,
        0x02 => Key::Left,
        0x06 => Key::Right,
        0x08 | 0x7f => Key::Backspace,
        0x0b => Key::KillToEnd,
        0x15 => Key::KillToStart,
        0x17 => Key::KillWord,
        0x0c => Key::Clear,
        0x09 => Key::Tab,
        0x0e => Key::Down,
        0x10 => Key::Up,
        0x1b => escape(input)?,
        // A byte with the top bit set starts a character of two to four bytes.
        byte if byte >= 0x80 => {
            let wanted = if byte >= 0xf0 {
                3
            } else if byte >= 0xe0 {
                2
            } else {
                1
            };
            let mut bytes = vec![byte];
            for _ in 0..wanted {
                bytes.push(self::byte(input)?);
            }
            Key::Char(String::from_utf8(bytes).ok()?.chars().next()?)
        }
        byte if byte >= 0x20 => Key::Char(byte as char),
        // Other control characters are ignored.
        _ => return next_key(input),
    })
}

/// Decodes what follows an escape, an arrow, Home, End or Alt with a letter.
fn escape(input: &mut impl Read) -> Option<Key> {
    let second = byte(input)?;
    if second == b'b' {
        return Some(Key::WordLeft);
    }
    if second == b'f' {
        return Some(Key::WordRight);
    }
    if second != b'[' && second != b'O' {
        return Some(Key::Char(second as char));
    }
    let third = byte(input)?;
    Some(match third {
        b'A' => Key::Up,
        b'B' => Key::Down,
        b'C' => Key::Right,
        b'D' => Key::Left,
        b'H' => Key::Home,
        b'F' => Key::End,
        // `ESC [ 1 ~` and similar, a number and then a tilde.
        b'0'..=b'9' => {
            let mut number = String::from(third as char);
            loop {
                let next = byte(input)?;
                if !next.is_ascii_digit() {
                    break;
                }
                number.push(next as char);
            }
            match number.as_str() {
                "1" | "7" => Key::Home,
                "3" => Key::Delete,
                "4" | "8" => Key::End,
                _ => return escape_swallowed(input),
            }
        }
        _ => return escape_swallowed(input),
    })
}

/// Skips an unknown escape sequence and reads the next key.
fn escape_swallowed(input: &mut impl Read) -> Option<Key> {
    next_key(input)
}

/// One byte from the terminal.
fn byte(input: &mut impl Read) -> Option<u8> {
    let mut one = [0u8; 1];
    match input.read(&mut one) {
        Ok(1) => Some(one[0]),
        _ => None,
    }
}

/// Reads a line from a pipe.
fn read_plainly(prompt: &str) -> Line {
    // The prompt is printed only to a terminal. In a file it would mix into the program's output.
    if is_terminal() {
        print!("{prompt}");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a console that has gone away has nobody to tell"
        )]
        let _ = std::io::stdout().flush();
    }
    let mut line = String::new();
    match std::io::stdin().lock().read_line(&mut line) {
        Ok(0) | Err(_) => Line::Eof,
        Ok(_) => Line::Text(line.trim_end_matches(['\n', '\r']).to_string()),
    }
}

/// Whether both ends are a terminal, `isatty` on Unix, a console on Windows.
pub(crate) fn is_terminal() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// The terminal's width, 80 if unknown.
fn terminal_width() -> usize {
    #[cfg(unix)]
    {
        // SAFETY: a `winsize` is four integers, and all-zero is a valid one. The `ioctl` below
        // overwrites it before anything reads it.
        let mut size: libc::winsize = unsafe { std::mem::zeroed() };
        // SAFETY: `TIOCGWINSZ` writes only the `winsize` passed to it.
        let asked = unsafe { libc::ioctl(libc::STDOUT_FILENO, libc::TIOCGWINSZ, &raw mut size) };
        if asked == 0 && size.ws_col > 0 {
            return size.ws_col as usize;
        }
    }
    #[cfg(windows)]
    if let Some(columns) = crate::os::console_width() {
        return columns;
    }
    80
}

/// The terminal settings, restored when dropped, also on a panic, so echo is never left off.
#[cfg(unix)]
pub(crate) struct Raw(libc::termios);

#[cfg(unix)]
impl Drop for Raw {
    fn drop(&mut self) {
        // SAFETY: the settings are the ones read from this same descriptor a moment ago.
        unsafe {
            libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw const self.0);
        }
    }
}

/// Puts the terminal in raw mode, so keys arrive as pressed and are not echoed.
#[cfg(unix)]
#[expect(
    clippy::multiple_unsafe_ops_per_block,
    reason = "each unsafe block's operations rest on the one precondition its SAFETY comment states"
)]
fn raw() -> Option<Raw> {
    // SAFETY: both calls take a `termios` this function owns, and the descriptor is the process's
    // own standard input.
    unsafe {
        let mut before: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(libc::STDIN_FILENO, &raw mut before) != 0 {
            return None;
        }
        let mut raw = before;
        libc::cfmakeraw(&raw mut raw);
        // Output processing stays on, so `\n` still starts a line and `print` looks right.
        raw.c_oflag = before.c_oflag;
        if libc::tcsetattr(libc::STDIN_FILENO, libc::TCSAFLUSH, &raw const raw) != 0 {
            return None;
        }
        Some(Raw(before))
    }
}

/// The console's raw mode on Windows (`crate::os`).
#[cfg(windows)]
fn raw() -> Option<crate::os::Console> {
    crate::os::raw_console()
}

#[cfg(not(any(unix, windows)))]
fn raw() -> Option<()> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn words() {
        let buffer: Vec<char> = "abc def".chars().collect();
        assert_eq!(word_left(&buffer, 7), 4);
        assert_eq!(word_left(&buffer, 4), 0);
        assert_eq!(word_right(&buffer, 0), 3);
        assert_eq!(word_right(&buffer, 3), 7);
    }

    #[test]
    fn prefixes() {
        let options = vec!["toString".to_string(), "toLocaleString".to_string()];
        assert_eq!(common_prefix(&options), "to");
        assert_eq!(common_prefix(&["only".to_string()]), "only");
    }
}
