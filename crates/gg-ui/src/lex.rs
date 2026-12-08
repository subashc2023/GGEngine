//! The words of a UI file or a theme. It never fails: what isn't a word is [`Tok::Odd`].

use crate::codes;
use crate::diag::{Diags, Span, Text};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Tok {
    /// Letters, digits, `_`, `-`, `.`, and `/` between them, starting with a letter or `_`.
    Word,
    /// Starts with a digit, maybe after a `-` or a `.`. Any unit is in it: `24`, `2.4em`, `24px`.
    Number,
    /// A string, its quotes in its span.
    Said,
    /// `#` and the letters and digits after it.
    Hex,
    /// `$` and a name.
    Token,
    At,
    Colon,
    Semi,
    Comma,
    OpenBrace,
    CloseBrace,
    OpenBracket,
    CloseBracket,
    OpenParen,
    CloseParen,
    Equals,
    Is,
    IsNot,
    Less,
    LessOrIs,
    More,
    MoreOrIs,
    Not,
    /// `..`
    Spread,
    Percent,
    /// A line's end.
    Line,
    /// The file's end.
    End,
    /// A character the language doesn't use.
    Odd,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Lexeme {
    pub(crate) tok: Tok,
    pub(crate) span: Span,
}

/// Whether `c` goes on with a name. Letters past ASCII do, so a refusal names the whole word.
fn in_name(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.')
}

/// The words of `file`, the last [`Tok::End`]. Reports strings and comments that aren't right.
pub(crate) fn lex(file: &Text, diags: &mut Diags) -> Vec<Lexeme> {
    let text = &*file.text;
    let mut lexemes = Vec::new();
    let mut at = if text.starts_with('\u{feff}') { 3 } else { 0 };
    while let Some(c) = text[at..].chars().next() {
        let rest = &text[at..];
        let next = rest[c.len_utf8()..].chars().next();
        let (tok, len) = match c {
            '\n' => (Tok::Line, 1),
            c if c.is_whitespace() => {
                at += c.len_utf8();
                continue;
            }
            '/' if next == Some('/') => {
                at += rest.find('\n').unwrap_or(rest.len());
                continue;
            }
            '/' if next == Some('*') => {
                let len = rest.find("*/").map_or(rest.len(), |end| end + 2);
                let start = Span::new(at..at + 2);
                diags.add(
                    file,
                    start,
                    codes::UI_SYNTAX,
                    "a comment starts with `//` and ends with its line",
                );
                at += len;
                continue;
            }
            '"' => (Tok::Said, said(file, at, diags)),
            '\'' => match rest[1..].find(['\'', '\n']) {
                // Read on as the string it's meant as.
                Some(len) if rest[1 + len..].starts_with('\'') => {
                    let span = Span::new(at..at + len + 2);
                    let message = "a string is in double quotes: `\"…\"`";
                    diags.add(file, span, codes::UI_SYNTAX, message);
                    (Tok::Said, len + 2)
                }
                _ => (Tok::Odd, 1),
            },
            '#' => {
                let len = rest[1..].find(|c: char| !c.is_alphanumeric());
                (Tok::Hex, len.map_or(rest.len(), |len| len + 1))
            }
            '$' => {
                let len = rest[1..].find(|c| !in_name(c));
                (Tok::Token, len.map_or(rest.len(), |len| len + 1))
            }
            '.' if next == Some('.') => (Tok::Spread, 2),
            '.' | '-' if number_follows(rest) => (Tok::Number, name_len(rest)),
            c if c.is_ascii_digit() => (Tok::Number, name_len(rest)),
            c if c.is_alphabetic() || c == '_' => (Tok::Word, name_len(rest)),
            '@' => (Tok::At, 1),
            ':' => (Tok::Colon, 1),
            ';' => (Tok::Semi, 1),
            ',' => (Tok::Comma, 1),
            '{' => (Tok::OpenBrace, 1),
            '}' => (Tok::CloseBrace, 1),
            '[' => (Tok::OpenBracket, 1),
            ']' => (Tok::CloseBracket, 1),
            '(' => (Tok::OpenParen, 1),
            ')' => (Tok::CloseParen, 1),
            '=' if next == Some('=') => (Tok::Is, 2),
            '=' => (Tok::Equals, 1),
            '!' if next == Some('=') => (Tok::IsNot, 2),
            '!' => (Tok::Not, 1),
            '<' if next == Some('=') => (Tok::LessOrIs, 2),
            '<' => (Tok::Less, 1),
            '>' if next == Some('=') => (Tok::MoreOrIs, 2),
            '>' => (Tok::More, 1),
            '%' => (Tok::Percent, 1),
            c => (Tok::Odd, c.len_utf8()),
        };
        let span = Span::new(at..at + len);
        lexemes.push(Lexeme { tok, span });
        at += len;
    }
    let span = Span::new(text.len()..text.len());
    lexemes.push(Lexeme {
        tok: Tok::End,
        span,
    });
    lexemes
}

/// The names of the tokens that `file` reads, each as often as it does.
pub(crate) fn tokens(file: &Text) -> impl Iterator<Item = &str> {
    let lexemes = lex(file, &mut Diags::default()).into_iter();
    let tokens = lexemes.filter(|lexeme| lexeme.tok == Tok::Token);
    tokens.map(|lexeme| &file.slice(lexeme.span)[1..])
}

/// Whether the `-` or `.` that starts `rest` starts a number.
fn number_follows(rest: &str) -> bool {
    let rest = rest.strip_prefix('-').unwrap_or(rest);
    let rest = rest.strip_prefix('.').unwrap_or(rest);
    rest.starts_with(|c: char| c.is_ascii_digit())
}

/// The bytes of the name or number that starts `rest`. A `/` goes on with one between two names,
/// as in a path, and `//` ends it.
fn name_len(rest: &str) -> usize {
    let mut chars = rest.char_indices().peekable();
    chars.next();
    while let Some((at, c)) = chars.next() {
        let path = c == '/' && chars.peek().is_some_and(|&(_, next)| in_name(next));
        if !in_name(c) && !path {
            return at;
        }
    }
    rest.len()
}

/// The bytes of the string that starts at `start`, its quotes too. One left open ends with its
/// line.
fn said(file: &Text, start: usize, diags: &mut Diags) -> usize {
    let mut escaped = false;
    for (at, c) in file.text[start + 1..].char_indices() {
        match c {
            '\n' => {
                open(file, start, diags);
                return at + 1;
            }
            _ if escaped => escaped = false,
            '\\' => escaped = true,
            '"' => return at + 2,
            _ => {}
        }
    }
    open(file, start, diags);
    file.text.len() - start
}

fn open(file: &Text, start: usize, diags: &mut Diags) {
    let span = Span::new(start..start + 1);
    let message = "this string isn't closed: it ends with a `\"` on its line, and `\\n` in it \
                   breaks a line";
    diags.add(file, span, codes::UI_SYNTAX, message);
}
