//! Compiling a script the way the engine has Luau compile it, and what the engine refuses before
//! compiling.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use gg_core::{Error, Result};
use gg_diag::About;
use mlua::chunk::Compiler;

#[cfg(doc)]
use super::Scripts;
use super::host::bad;
use super::{bytecode, hooks};
use crate::codes;

/// The `math` functions whose precision is the platform's. libm's functions replace them.
///
/// The compiler is told they aren't builtins, or it would call the C library's.
const LIBM: [&str; 14] = [
    "sin", "cos", "tan", "asin", "acos", "atan", "atan2", "sinh", "cosh", "tanh", "exp", "log",
    "log10", "pow",
];

/// The scripts' compiler.
///
/// - Optimization level 1, at any level a script asks for.
/// - libm's math in place of builtins that would be the C library's.
/// - The library functions whose integers the engine checks, or whose work it charges, called
///   through the check.
/// - Full debug information, local and upvalue names included. The debugger shows it
///   ([`Scripts`]).
pub(super) fn compiler() -> Compiler {
    let libm = LIBM.map(|name| format!("math.{name}"));
    Compiler::new()
        .set_optimization_level(1)
        .set_debug_level(2)
        .set_disabled_builtins(libm.into_iter().chain(hooks::not_builtins()))
}

/// Checks that `text` compiles like [`compiled`] compiles it.
#[cfg(feature = "dev")]
pub(crate) fn compiles(path: &str, text: &str) -> Result<()> {
    compiled(path, text).map(drop)
}

/// A script's bytecode, and what [`settle`](super::host::settle) checks of what its chunk keeps.
pub(super) struct Compiled {
    pub(super) bytecode: Vec<u8>,
    /// By each function's index in the bytecode: where a closure of it keeps state, if it does.
    pub(super) held: Vec<Option<bytecode::Assigned>>,
}

/// The scripts a load of mods compiled, by mod and path in its folder, so that each compiles once
/// however many times the load runs it ([`Mods`](super::Mods)).
///
/// It keeps only bytecode, each mod's apart: mod `a`'s `b/c.luau` and mod `a/b`'s `c.luau` have
/// the same joined path, but their own texts and grants. A script that doesn't compile gets its
/// mod refused, so it compiles once too.
#[derive(Default)]
pub(super) struct Compiles(RefCell<BTreeMap<(String, String), Arc<Compiled>>>);

impl Compiles {
    /// The script `text` at `path` in mod `name`'s folder, compiled ([`compiled`]) the first time
    /// it's asked for. Its errors name it as `name/path`.
    pub(super) fn get(&self, name: &str, path: &str, text: &str) -> Result<Arc<Compiled>> {
        let key = (name.to_owned(), path.to_owned());
        if let Some(compiled) = self.0.borrow().get(&key) {
            return Ok(compiled.clone());
        }
        let compiled = Arc::new(compiled(&format!("{name}/{path}"), text)?);
        self.0.borrow_mut().insert(key, compiled.clone());
        Ok(compiled)
    }

    /// Drops the bytecode of the mods that `kept` refuses, which the load won't run again.
    pub(super) fn keep(&self, kept: impl Fn(&str) -> bool) {
        self.0.borrow_mut().retain(|(name, _), _| kept(name));
    }
}

#[cfg(test)]
thread_local! {
    /// How many scripts this thread compiled, for the tests that count them.
    pub(super) static COMPILED: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The bytecode of `text`, the script at `path`'s, unless it's refused:
///
/// - like [`check`] refuses it;
/// - `script.bad`, with the compiler's message, if it doesn't compile;
/// - `script.state` if a function assigns a local of its chunk ([`Scripts`]).
pub(super) fn compiled(path: &str, text: &str) -> Result<Compiled> {
    #[cfg(test)]
    COMPILED.with(|compiled| compiled.set(compiled.get() + 1));
    check(text).map_err(|error| {
        let message = format!("{path}:{error}");
        error.with_message(message)
    })?;
    let bytecode = compiler()
        .compile(text)
        .map_err(|error| bad(path, &error))?;
    let bytecode::Scan { assigned, held } = bytecode::scan(&bytecode).map_err(|why| {
        let what = format!("{path}: the engine can't read Luau's bytecode: {why}");
        Error::new(codes::SCRIPT_VM, what)
    })?;
    if let Some(bytecode::Assigned { line, local }) = assigned {
        return Err(Error::new(
            codes::SCRIPT_STATE,
            format!(
                "{path}:{line}: a function assigns `{local}`, a local of the script's chunk, whose \
                 value no snapshot, reload or peer joining keeps: keep it in a component's fields"
            ),
        )
        .with_about(About::default().path(path).line(line)));
    }
    Ok(Compiled { bytecode, held })
}

/// Checks what the compiler doesn't check of the script `text`, and returns the paths it requires.
///
/// The script sets nothing of how it compiles (`script.header`). The message starts with its line,
/// then `: `. Strings, other comments and interpolated strings' text are skipped.
///
/// The paths are those `require` takes as a string literal, in the order the text gives them. A
/// module required so loads before the script's chunk runs: [`Scripts`] says where from.
pub(super) fn check(text: &str) -> Result<Vec<String>> {
    let bytes = text.as_bytes();
    let mut requires = Vec::new();
    let mut line = 1;
    let mut i = 0;
    // The braces opened in each interpolated string's expression we're in, innermost last.
    let mut nested: Vec<u32> = Vec::new();
    // Whether we're in an interpolated string's text, outside its braces.
    let mut quoted = false;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\n' || (c == b'\r' && bytes.get(i + 1) != Some(&b'\n')) {
            line += 1;
        }
        if quoted {
            match c {
                b'\\' => {
                    i += 1;
                    if bytes.get(i) == Some(&b'\r') && bytes.get(i + 1) == Some(&b'\n') {
                        i += 1;
                        line += 1;
                    } else if matches!(bytes.get(i), Some(b'\n' | b'\r')) {
                        line += 1;
                    }
                }
                b'`' => quoted = false,
                b'{' => {
                    nested.push(0);
                    quoted = false;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        if c == b'r'
            && let Some(path) = required_at(bytes, i)
        {
            requires.push(path);
        }
        match c {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                if let Some(level) = long_bracket(bytes, i) {
                    i = skip_long(bytes, i, level, &mut line);
                    continue;
                }
                let end = bytes[i..]
                    .iter()
                    .position(|&c| matches!(c, b'\n' | b'\r' | b'\0'));
                let comment = &bytes[i..end.map_or(bytes.len(), |end| i + end)];
                if let Some(hot) = comment.strip_prefix(b"!")
                    && (hot.starts_with(b"optimize") || hot.starts_with(b"native"))
                {
                    return Err(Error::new(
                        codes::SCRIPT_HEADER,
                        format!(
                            "{line}: `--!optimize` and `--!native` set how a script compiles, \
                             which the engine sets so that scripts run alike on every platform"
                        ),
                    ));
                }
                i += comment.len();
                continue;
            }
            b'[' => {
                if let Some(level) = long_bracket(bytes, i) {
                    i = skip_long(bytes, i, level, &mut line);
                    continue;
                }
            }
            b'"' | b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != c && !matches!(bytes[i], b'\n' | b'\r') {
                    if bytes[i] == b'\\' {
                        i += 1;
                        if bytes.get(i) == Some(&b'\r') && bytes.get(i + 1) == Some(&b'\n') {
                            i += 1;
                            line += 1;
                        } else if matches!(bytes.get(i), Some(b'\n' | b'\r')) {
                            line += 1;
                        }
                    }
                    i += 1;
                }
            }
            b'`' => quoted = true,
            b'{' => {
                if let Some(open) = nested.last_mut() {
                    *open += 1;
                }
            }
            b'}' => match nested.last_mut() {
                Some(0) => {
                    nested.pop();
                    quoted = true;
                }
                Some(open) => *open -= 1,
                None => {}
            },
            _ => {}
        }
        i += 1;
    }
    Ok(requires)
}

/// The path `require` takes at `at` as a string literal without escapes, if `require` is called so
/// there.
///
/// `require "path"` and `require("path")` count. A field or method named `require` doesn't.
fn required_at(bytes: &[u8], at: usize) -> Option<String> {
    const REQUIRE: &[u8] = b"require";
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let before = at.checked_sub(1).map(|i| bytes[i]);
    if !bytes[at..].starts_with(REQUIRE)
        || before.is_some_and(|c| word(c) || c == b'.' || c == b':')
        || bytes.get(at + REQUIRE.len()).copied().is_some_and(word)
    {
        return None;
    }
    let mut i = at + REQUIRE.len();
    let skip = |i: &mut usize| {
        while bytes.get(*i).is_some_and(u8::is_ascii_whitespace) {
            *i += 1;
        }
    };
    skip(&mut i);
    if bytes.get(i) == Some(&b'(') {
        i += 1;
        skip(&mut i);
    }
    let quote = *bytes
        .get(i)
        .filter(|&&c| matches!(c, b'"' | b'\'' | b'`'))?;
    let rest = &bytes[i + 1..];
    let end = rest
        .iter()
        .position(|&c| c == quote || c == b'\\' || c == b'\n' || c == b'\r' || c == b'{')?;
    if rest[end] != quote {
        return None;
    }
    String::from_utf8(rest[..end].to_vec()).ok()
}

/// The level of the long bracket opening at `at` (`[[` is 0, `[==[` 2), if one does.
fn long_bracket(bytes: &[u8], at: usize) -> Option<usize> {
    if bytes.get(at) != Some(&b'[') {
        return None;
    }
    let level = bytes[at + 1..].iter().take_while(|&&c| c == b'=').count();
    (bytes.get(at + 1 + level) == Some(&b'[')).then_some(level)
}

/// Where the long string or comment of `level` opening at `at` ends, past its close. Adds its lines
/// to `line`.
fn skip_long(bytes: &[u8], at: usize, level: usize, line: &mut usize) -> usize {
    let mut i = at + level + 2;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            *line += 1;
        }
        if bytes[i] == b']'
            && bytes[i + 1..].iter().take(level).all(|&c| c == b'=')
            && bytes.get(i + 1 + level) == Some(&b']')
        {
            return i + level + 2;
        }
        i += 1;
    }
    bytes.len()
}

/// Scans `text` for a literal `gg.declare("<Name>"` and literal `gg.component("<Other>"` /
/// `on = "<Other>"` references, skipping comments and strings, so a folder's scripts can run in
/// dependency order.
pub(super) fn scan_components(text: &str) -> (Option<String>, Vec<String>) {
    let bytes = text.as_bytes();
    let mut declares = None;
    let mut uses = Vec::new();
    let mut line = 1usize;
    let mut i = 0usize;
    let mut nested: Vec<u32> = Vec::new();
    let mut quoted = false;
    while i < bytes.len() {
        let c = bytes[i];
        if c == b'\n' {
            line += 1;
        }
        if quoted {
            match c {
                b'\\' => i += 1,
                b'`' => quoted = false,
                b'{' => {
                    nested.push(0);
                    quoted = false;
                }
                _ => {}
            }
            i += 1;
            continue;
        }
        if c == b'g' {
            if declares.is_none()
                && let Some(name) = gg_call_at(bytes, i, b"declare")
            {
                declares = Some(name);
            } else if let Some(other) = gg_call_at(bytes, i, b"component") {
                uses.push(other);
            }
        } else if c == b'o'
            && let Some(ridden) = on_option_at(bytes, i)
        {
            uses.push(ridden);
        }
        match c {
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                if let Some(level) = long_bracket(bytes, i) {
                    i = skip_long(bytes, i, level, &mut line);
                    continue;
                }
                let end = bytes[i..]
                    .iter()
                    .position(|&b| matches!(b, b'\n' | b'\r' | b'\0'));
                i += end.unwrap_or(bytes.len() - i);
                continue;
            }
            b'[' => {
                if let Some(level) = long_bracket(bytes, i) {
                    i = skip_long(bytes, i, level, &mut line);
                    continue;
                }
            }
            b'"' | b'\'' => {
                i += 1;
                while i < bytes.len() && bytes[i] != c && !matches!(bytes[i], b'\n' | b'\r') {
                    if bytes[i] == b'\\' {
                        i += 1;
                    }
                    i += 1;
                }
            }
            b'`' => quoted = true,
            b'{' => {
                if let Some(open) = nested.last_mut() {
                    *open += 1;
                }
            }
            b'}' => match nested.last_mut() {
                Some(0) => {
                    nested.pop();
                    quoted = true;
                }
                Some(open) => *open -= 1,
                None => {}
            },
            _ => {}
        }
        i += 1;
    }
    (declares, uses)
}

fn gg_call_at(bytes: &[u8], at: usize, method: &[u8]) -> Option<String> {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let before = at.checked_sub(1).map(|i| bytes[i]);
    if !bytes[at..].starts_with(b"gg")
        || before.is_some_and(|c| word(c) || c == b'.' || c == b':')
        || bytes.get(at + 2).copied().is_some_and(word)
    {
        return None;
    }
    let mut i = at + 2;
    let skip = |i: &mut usize| {
        while bytes.get(*i).is_some_and(u8::is_ascii_whitespace) {
            *i += 1;
        }
    };
    skip(&mut i);
    if bytes.get(i) != Some(&b'.') {
        return None;
    }
    i += 1;
    skip(&mut i);
    if !bytes[i..].starts_with(method) || bytes.get(i + method.len()).copied().is_some_and(word) {
        return None;
    }
    i += method.len();
    skip(&mut i);
    if bytes.get(i) == Some(&b'(') {
        i += 1;
        skip(&mut i);
    }
    string_literal_at(bytes, i)
}

fn on_option_at(bytes: &[u8], at: usize) -> Option<String> {
    let word = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let before = at.checked_sub(1).map(|i| bytes[i]);
    if !bytes[at..].starts_with(b"on")
        || before.is_some_and(|c| word(c) || c == b'.' || c == b':')
        || bytes.get(at + 2).copied().is_some_and(word)
    {
        return None;
    }
    let mut i = at + 2;
    let skip = |i: &mut usize| {
        while bytes.get(*i).is_some_and(u8::is_ascii_whitespace) {
            *i += 1;
        }
    };
    skip(&mut i);
    if bytes.get(i) != Some(&b'=') || bytes.get(i + 1) == Some(&b'=') {
        return None;
    }
    i += 1;
    skip(&mut i);
    string_literal_at(bytes, i)
}

fn string_literal_at(bytes: &[u8], at: usize) -> Option<String> {
    let quote = *bytes
        .get(at)
        .filter(|&&c| matches!(c, b'"' | b'\'' | b'`'))?;
    let rest = &bytes[at + 1..];
    let end = rest
        .iter()
        .position(|&c| c == quote || c == b'\\' || c == b'\n' || c == b'\r' || c == b'{')?;
    if rest[end] != quote {
        return None;
    }
    String::from_utf8(rest[..end].to_vec()).ok()
}
