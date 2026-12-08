//! Refusals of UI files and themes: where each is, what it says, and the nearest right name.

use std::collections::HashSet;
use std::fmt;
use std::ops::Range;
use std::sync::Arc;

use gg_diag::Code;

/// A refusal of a file or a warning about one: its code, where it is, and what to write instead.
///
/// `{}` writes `ui/hud.ui:12:5: [ui.no_token] …`, which editors and agents read as a place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    /// A stable code, such as `ui.no_token`. The crate's root lists them.
    pub code: &'static str,
    /// The file's path from the asset root.
    pub file: Arc<str>,
    /// From 1. 0 for what has no place in a file.
    pub line: u32,
    /// From 1, in characters. 0 for what has no place in a file.
    pub column: u32,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            code,
            file,
            line,
            column,
            message,
        } = self;
        match line {
            0 => write!(f, "{file}: [{code}] {message}"),
            _ => write!(f, "{file}:{line}:{column}: [{code}] {message}"),
        }
    }
}

/// What a load gives, or everything found wrong with it.
pub type Checked<T> = std::result::Result<T, Vec<Diagnostic>>;

/// The most diagnostics a load gives. The first few say what to fix.
pub(crate) const MOST_DIAGNOSTICS: usize = 64;

/// Bytes of a file's text, from `start` up to `end`, both at characters' starts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub(crate) struct Span {
    pub(crate) start: u32,
    pub(crate) end: u32,
}

impl Span {
    pub(crate) fn new(range: Range<usize>) -> Self {
        Self {
            start: range.start as u32,
            end: range.end as u32,
        }
    }

    /// From this one's start to `other`'s end.
    pub(crate) fn to(self, other: Self) -> Self {
        Self {
            start: self.start,
            end: other.end.max(self.start),
        }
    }

    /// Its place from 1 in `text`: the line, then the column in characters.
    pub(crate) fn place(self, text: &str) -> (u32, u32) {
        let before = text.get(..self.start as usize).unwrap_or(text);
        let line = before.bytes().filter(|&byte| byte == b'\n').count() as u32 + 1;
        let start = before.rfind('\n').map_or(0, |at| at + 1);
        // A byte order mark takes no column.
        let column = before[start..].trim_start_matches('\u{feff}');
        (line, column.chars().count() as u32 + 1)
    }
}

/// A file's path and text, which spans point into.
#[derive(Clone, Debug)]
pub(crate) struct Text {
    pub(crate) path: Arc<str>,
    pub(crate) text: Arc<str>,
}

impl Text {
    pub(crate) fn slice(&self, span: Span) -> &str {
        self.text
            .get(span.start as usize..span.end as usize)
            .unwrap_or_default()
    }
}

/// The diagnostics of one load, as they're found.
#[derive(Debug, Default)]
pub(crate) struct Diags {
    list: Vec<Diagnostic>,
    /// What's been said where. A component's fault is found again at each use.
    said: HashSet<(Arc<str>, Span, &'static str)>,
}

impl Diags {
    /// Adds one at `span` of `file`, unless one of `code` is there or there are enough.
    pub(crate) fn add(&mut self, file: &Text, span: Span, code: Code, message: impl Into<String>) {
        let code = code.as_str();
        if self.list.len() >= MOST_DIAGNOSTICS || !self.said.insert((file.path.clone(), span, code))
        {
            return;
        }
        let (line, column) = span.place(&file.text);
        self.list.push(Diagnostic {
            code,
            file: file.path.clone(),
            line,
            column,
            message: message.into(),
        });
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    /// Whether there are as many as a load gives.
    ///
    /// Loops over what a file holds end then. A hostile file would otherwise take a search of its
    /// names, or a count of its lines, for each of a million faults.
    pub(crate) fn full(&self) -> bool {
        self.list.len() >= MOST_DIAGNOSTICS
    }

    /// Drops those of `codes`, found since the list had `from`.
    pub(crate) fn forget(&mut self, from: usize, codes: &[Code]) {
        let mut at = 0;
        self.list.retain(|found| {
            at += 1;
            at <= from || !codes.iter().any(|&code| code == found.code)
        });
    }

    pub(crate) fn len(&self) -> usize {
        self.list.len()
    }

    /// What was found: `first`'s before other files', each file's in order of place.
    pub(crate) fn finish(mut self, first: &str) -> Vec<Diagnostic> {
        self.list.sort_by_key(|found| {
            let other = &*found.file != first;
            (other, found.file.clone(), found.line, found.column)
        });
        self.list
    }
}

/// What a UI warns of as it runs: what its code sets wrongly, each once.
#[derive(Debug)]
pub(crate) struct Warnings {
    /// What its host calls the UI, for messages.
    pub(crate) ui: Arc<str>,
    /// Its file's path.
    file: Arc<str>,
    list: Vec<Diagnostic>,
    said: Vec<(&'static str, Box<str>)>,
}

impl Warnings {
    pub(crate) fn new(ui: &str, file: &str) -> Self {
        Self {
            ui: ui.into(),
            file: file.into(),
            list: Vec::new(),
            said: Vec::new(),
        }
    }

    /// Warns `code` of `about`, a name, the first time. `message` gets the UI's name.
    ///
    /// Later times it allocates nothing, so code that sets a wrong name each frame costs a search
    /// of what was warned of.
    pub(crate) fn once(&mut self, code: Code, about: &str, message: impl FnOnce(&str) -> String) {
        let code = code.as_str();
        if (self.said.iter()).any(|(said, name)| *said == code && **name == *about) {
            return;
        }
        self.said.push((code, about.into()));
        self.list.push(Diagnostic {
            code,
            file: self.file.clone(),
            line: 0,
            column: 0,
            message: message(&self.ui),
        });
    }

    /// Has each warning come again, as after the file is read again.
    pub(crate) fn forget(&mut self) {
        self.said.clear();
    }

    pub(crate) fn take(&mut self) -> impl Iterator<Item = Diagnostic> + '_ {
        self.list.drain(..)
    }
}

/// `text` for a message, cut at 40 characters.
pub(crate) fn brief(text: &str) -> String {
    match text.char_indices().nth(40) {
        Some((at, _)) => format!("{}…", &text[..at]),
        None => text.to_owned(),
    }
}

/// The one of `names` most like `name`, if one is like enough to be what was meant.
///
/// A third of the letters may differ, at most three. Letters' case may always.
pub(crate) fn nearest<'a>(name: &str, names: impl IntoIterator<Item = &'a str>) -> Option<&'a str> {
    let most = (name.len() / 3).min(3);
    let mut best: Option<(usize, &str)> = None;
    for other in names {
        if name.len().abs_diff(other.len()) > most || other == name {
            continue;
        }
        let far = distance(name, other);
        if far <= most && best.is_none_or(|(nearest, _)| far < nearest) {
            best = Some((far, other));
        }
    }
    best.map(|(_, other)| other)
}

/// The end of a message that suggests the one of `names` like `name`: `` ; did you mean `x`? ``.
pub(crate) fn suggest<'a>(name: &str, names: impl IntoIterator<Item = &'a str>) -> String {
    match nearest(name, names) {
        Some(nearest) => format!("; did you mean `{nearest}`?"),
        None => String::new(),
    }
}

/// The edits between two names: a letter added, dropped, changed, or swapped with the next.
///
/// Letters' case counts for nothing, so `Focus` is `focus`. Names are short: past 64 bytes, they
/// differ whole.
fn distance(a: &str, b: &str) -> usize {
    const MOST: usize = 64;
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() > MOST || b.len() > MOST {
        return usize::MAX;
    }
    let mut rows = [[0_usize; MOST + 1]; 3];
    for (j, cell) in rows[1].iter_mut().enumerate() {
        *cell = j;
    }
    for i in 1..=a.len() {
        rows[2][0] = i;
        for j in 1..=b.len() {
            let changed = usize::from(!a[i - 1].eq_ignore_ascii_case(&b[j - 1]));
            let mut far = (rows[1][j] + 1)
                .min(rows[2][j - 1] + 1)
                .min(rows[1][j - 1] + changed);
            if i > 1 && j > 1 && a[i - 1] == b[j - 2] && a[i - 2] == b[j - 1] {
                far = far.min(rows[0][j - 2] + 1);
            }
            rows[2][j] = far;
        }
        rows.rotate_left(1);
    }
    rows[1][b.len()]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_nearly_right_are_suggested() {
        let names = ["color.accent", "color.text", "focus", "width", "on"];
        let like = |name| nearest(name, names);
        assert_eq!(like("color.acent"), Some("color.accent"));
        assert_eq!(like("foucs"), Some("focus"));
        assert_eq!(like("focused"), Some("focus"));
        assert_eq!(like("Width"), Some("width"));
        assert_eq!(like("radius"), None);
        assert_eq!(like("low"), None);
    }

    /// Columns count characters, and a byte order mark or a line's end takes none.
    #[test]
    fn a_place_counts_lines_and_characters() {
        let text = "\u{feff}a\r\nbé: c";
        let at = |word: &str| {
            let start = text.find(word).expect("the word");
            Span::new(start..start + word.len()).place(text)
        };
        assert_eq!(at("a"), (1, 1));
        assert_eq!(at("c"), (2, 5));
    }
}
