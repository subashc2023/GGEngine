//! Compiling a script the way the engine has Luau compile it, and what the engine refuses before
//! compiling.

use gg_core::{Error, Result};
use mlua::chunk::Compiler;

#[cfg(doc)]
use super::Scripts;
use super::host::bad;
use super::{bytecode, hooks};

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
/// - The library functions with checked integer arguments called as checked.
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

/// The bytecode of `text`, the script at `path`'s, unless it's refused:
///
/// - like [`check`] refuses it;
/// - `script.bad`, with the compiler's message, if it doesn't compile;
/// - `script.state` if a function assigns a local of its chunk ([`Scripts`]).
pub(super) fn compiled(path: &str, text: &str) -> Result<Compiled> {
    check(text).map_err(|error| {
        let message = format!("{path}:{error}");
        error.with_message(message)
    })?;
    let bytecode = compiler()
        .compile(text)
        .map_err(|error| bad(path, &error))?;
    let bytecode::Scan { assigned, held } = bytecode::scan(&bytecode).map_err(|why| {
        let what = format!("{path}: the engine can't read Luau's bytecode: {why}");
        Error::new("script.vm", what)
    })?;
    if let Some(bytecode::Assigned { line, local }) = assigned {
        return Err(Error::new(
            "script.state",
            format!(
                "{path}:{line}: a function assigns `{local}`, a local of the script's chunk, whose \
                 value no snapshot, reload or peer joining keeps: keep it in a component's fields"
            ),
        ));
    }
    Ok(Compiled { bytecode, held })
}

/// Checks what the compiler doesn't check of the script `text`, and returns the paths it requires.
///
/// The script has no `^` (`script.pow`) and sets nothing of how it compiles (`script.header`).
/// Either message starts with its line, then `: `. Strings, comments and interpolated strings' text
/// are skipped.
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
        if c == b'\n' {
            line += 1;
        }
        if quoted {
            match c {
                b'\\' => {
                    i += 1;
                    line += usize::from(bytes.get(i) == Some(&b'\n'));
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
            b'^' => {
                return Err(Error::new(
                    "script.pow",
                    format!(
                        "{line}: `^` raises to a power with the platform's `pow`, whose results \
                         differ from platform to platform; `x * x`, or `math.pow`, libm's, gives \
                         the same everywhere"
                    ),
                ));
            }
            b'-' if bytes.get(i + 1) == Some(&b'-') => {
                i += 2;
                if let Some(level) = long_bracket(bytes, i) {
                    i = skip_long(bytes, i, level, &mut line);
                    continue;
                }
                let end = bytes[i..].iter().position(|&c| c == b'\n');
                let comment = &bytes[i..end.map_or(bytes.len(), |end| i + end)];
                if let Some(hot) = comment.strip_prefix(b"!")
                    && (hot.starts_with(b"optimize") || hot.starts_with(b"native"))
                {
                    return Err(Error::new(
                        "script.header",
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
                while i < bytes.len() && bytes[i] != c && bytes[i] != b'\n' {
                    if bytes[i] == b'\\' {
                        i += 1;
                        line += usize::from(bytes.get(i) == Some(&b'\n'));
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
        .position(|&c| c == quote || c == b'\\' || c == b'\n' || c == b'{')?;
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
