//! A sound file's pitch lines and noise bands, found in its text to draw over a spectrogram and
//! drag.
//!
//! A drag rewrites only the number it moves, so the file's comments, layout and other values stay
//! as written.
//!
//! - A tone's line is its `hz`: a number, or a `Curve` of numbers. Other values draw none.
//! - A band is a noise layer's `Band(low, high)` filter of numbers.
//! - A layer whose `at` or `seconds` is a range draws none, because each take draws it anew.
//!
//! The text is read loosely: what doesn't read as these is skipped, and rendering the sound says
//! what's wrong with it.

use std::ops::Range;

use super::fit::number;

/// The deepest a file's values nest to be read: past it, the rest of a value is skipped.
const DEEPEST: usize = 64;

/// A number in a sound file's text: its value, and the bytes it's written in.
#[derive(Clone, Debug, PartialEq)]
pub struct SoundNumber {
    pub value: f32,
    pub at: Range<usize>,
}

impl SoundNumber {
    /// `text` with this number written as `value`, to `decimals` places at most.
    pub fn replaced(&self, text: &str, value: f32, decimals: usize) -> String {
        let mut text = text.to_owned();
        text.replace_range(self.at.clone(), &number(value, decimals));
        text
    }
}

/// A sound file's tones' frequencies and its bands of noise, as its text writes them.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SoundLines {
    pub tones: Vec<PitchLine>,
    pub bands: Vec<NoiseBand>,
}

/// A tone's frequency over time.
#[derive(Clone, Debug, PartialEq)]
pub struct PitchLine {
    /// The layer's index in the file's `layers`.
    pub layer: usize,
    /// When the tone starts and ends, in seconds from the sound's start. It ends with the sound
    /// unless it has `seconds`.
    pub seconds: [f32; 2],
    /// The curve's points in order, each held before the first and after the last; one point of
    /// no time for a number.
    pub points: Vec<PitchPoint>,
}

/// A point of a tone's frequency.
#[derive(Clone, Debug, PartialEq)]
pub struct PitchPoint {
    /// Seconds from the tone's start; `None` for a number, which holds for the whole tone.
    pub seconds: Option<SoundNumber>,
    pub hz: SoundNumber,
}

/// A band of noise: its layer's `Band` filter, from `low` to `high` Hz.
#[derive(Clone, Debug, PartialEq)]
pub struct NoiseBand {
    /// The layer's index in the file's `layers`.
    pub layer: usize,
    /// When the noise starts and ends, as [`PitchLine::seconds`].
    pub seconds: [f32; 2],
    pub low: SoundNumber,
    pub high: SoundNumber,
}

impl SoundLines {
    /// The lines and bands of the sound file in `text`; none for what doesn't read as a sound.
    pub fn read(text: &str) -> Self {
        let Node::Named { fields, .. } = parsed(text) else {
            return Self::default();
        };
        let (Some(Node::Number(length)), Some(Node::List(layers))) =
            (field(&fields, "seconds"), field(&fields, "layers"))
        else {
            return Self::default();
        };
        let mut lines = Self::default();
        for (layer, node) in layers.iter().enumerate() {
            let Node::Named { name, fields, .. } = node else {
                continue;
            };
            let Some(seconds) = timed(fields, length.value) else {
                continue;
            };
            match name.as_str() {
                "Tone" => {
                    let points = match field(fields, "hz") {
                        Some(Node::Number(hz)) => vec![PitchPoint {
                            seconds: None,
                            hz: hz.clone(),
                        }],
                        Some(Node::Named { name, items, .. }) if name == "Curve" => {
                            curve(items).unwrap_or_default()
                        }
                        _ => Vec::new(),
                    };
                    if !points.is_empty() {
                        lines.tones.push(PitchLine {
                            layer,
                            seconds,
                            points,
                        });
                    }
                }
                "Noise" => {
                    let Some(Node::Named { name, fields, .. }) = field(fields, "filter") else {
                        continue;
                    };
                    if let ("Band", Some(Node::Number(low)), Some(Node::Number(high))) =
                        (name.as_str(), field(fields, "low"), field(fields, "high"))
                    {
                        lines.bands.push(NoiseBand {
                            layer,
                            seconds,
                            low: low.clone(),
                            high: high.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        lines
    }
}

/// When a layer of `fields` starts and ends in a sound `length` seconds long, unless its `at` or
/// `seconds` isn't a number.
fn timed(fields: &[(String, Node)], length: f32) -> Option<[f32; 2]> {
    let at = match field(fields, "at") {
        None => 0.0,
        Some(Node::Number(at)) => at.value,
        Some(_) => return None,
    };
    let end = match field(fields, "seconds") {
        None => length,
        Some(Node::Number(seconds)) => (at + seconds.value).min(length),
        Some(_) => return None,
    };
    Some([at, end])
}

/// A `Curve`'s points of numbers from its `items`, or `None` if one isn't.
fn curve(items: &[Node]) -> Option<Vec<PitchPoint>> {
    let [Node::List(points)] = items else {
        return None;
    };
    let point = |node: &Node| match node {
        Node::Named { name, items, .. } if name.is_empty() => match items.as_slice() {
            [Node::Number(seconds), Node::Number(hz)] => Some(PitchPoint {
                seconds: Some(seconds.clone()),
                hz: hz.clone(),
            }),
            _ => None,
        },
        _ => None,
    };
    points.iter().map(point).collect()
}

/// The value read from the start of `text`.
pub(super) fn parsed(text: &str) -> Node {
    Reader { text, at: 0 }.node(0)
}

/// The value of the field `name` of `fields`.
pub(super) fn field<'a>(fields: &'a [(String, Node)], name: &str) -> Option<&'a Node> {
    fields
        .iter()
        .find(|(field, _)| field == name)
        .map(|(_, node)| node)
}

/// A RON value as far as the lines need it.
#[derive(Debug)]
pub(super) enum Node {
    Number(SoundNumber),
    /// A struct, a tuple or an enum's variant: `Name(field: value, ...)`, `Name(value, ...)` or
    /// `Name`, its name empty for a bare tuple.
    Named {
        name: String,
        fields: Vec<(String, Node)>,
        items: Vec<Node>,
    },
    List(Vec<Node>),
    /// A string, or what doesn't read.
    Other,
}

/// Reads [`Node`]s from `text`, from byte `at`.
struct Reader<'a> {
    text: &'a str,
    at: usize,
}

impl Reader<'_> {
    /// The next byte past spaces and comments.
    fn peek(&mut self) -> Option<u8> {
        let bytes = self.text.as_bytes();
        loop {
            match bytes.get(self.at..self.at + 2) {
                Some(b"//") => {
                    let rest = &self.text[self.at..];
                    self.at += rest.find('\n').unwrap_or(rest.len());
                }
                Some(b"/*") => {
                    let rest = &self.text[self.at + 2..];
                    self.at += rest.find("*/").map_or(rest.len() + 2, |end| end + 4);
                }
                _ => match bytes.get(self.at) {
                    Some(byte) if byte.is_ascii_whitespace() => self.at += 1,
                    byte => return byte.copied(),
                },
            }
        }
    }

    /// The bytes from `at` while `keep` holds of them.
    fn taken(&mut self, keep: impl Fn(u8) -> bool) -> Range<usize> {
        let start = self.at;
        let bytes = self.text.as_bytes();
        while bytes.get(self.at).is_some_and(|&byte| keep(byte)) {
            self.at += 1;
        }
        start..self.at
    }

    fn node(&mut self, depth: usize) -> Node {
        let Some(byte) = self.peek() else {
            return Node::Other;
        };
        if depth > DEEPEST {
            self.at += 1;
            return Node::Other;
        }
        match byte {
            b'-' | b'+' | b'.' | b'0'..=b'9' => {
                let at = self.taken(|byte| {
                    byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'-' | b'+' | b'_')
                });
                match self.text[at.clone()].replace('_', "").parse() {
                    Ok(value) => Node::Number(SoundNumber { value, at }),
                    Err(_) => Node::Other,
                }
            }
            b'"' => {
                self.at += 1;
                let bytes = self.text.as_bytes();
                while let Some(&byte) = bytes.get(self.at) {
                    self.at += if byte == b'\\' { 2 } else { 1 };
                    if byte == b'"' {
                        break;
                    }
                }
                self.at = self.at.min(bytes.len());
                Node::Other
            }
            b'[' => {
                self.at += 1;
                let mut items = Vec::new();
                while let Some(byte) = self.peek() {
                    if byte == b']' {
                        self.at += 1;
                        break;
                    }
                    items.push(self.node(depth + 1));
                    if self.peek() == Some(b',') {
                        self.at += 1;
                    }
                }
                Node::List(items)
            }
            b'(' => self.named(String::new(), depth),
            byte if byte.is_ascii_alphabetic() || byte == b'_' => {
                let name = self.taken(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
                let name = self.text[name].to_owned();
                if self.peek() == Some(b'(') {
                    self.named(name, depth)
                } else {
                    Node::Named {
                        name,
                        fields: Vec::new(),
                        items: Vec::new(),
                    }
                }
            }
            _ => {
                self.at += 1;
                Node::Other
            }
        }
    }

    /// A named value's parentheses, from the `(`: its fields and items.
    fn named(&mut self, name: String, depth: usize) -> Node {
        self.at += 1;
        let (mut fields, mut items) = (Vec::new(), Vec::new());
        while let Some(byte) = self.peek() {
            if byte == b')' {
                self.at += 1;
                break;
            }
            let start = self.at;
            let field = self.taken(|byte| byte.is_ascii_alphanumeric() || byte == b'_');
            let named = !field.is_empty() && !self.text.as_bytes()[start].is_ascii_digit();
            if named && self.peek() == Some(b':') {
                self.at += 1;
                let value = self.node(depth + 1);
                fields.push((self.text[field].to_owned(), value));
            } else {
                self.at = start;
                items.push(self.node(depth + 1));
            }
            if self.peek() == Some(b',') {
                self.at += 1;
            }
        }
        Node::Named {
            name,
            fields,
            items,
        }
    }
}

#[cfg(test)]
mod tests;
