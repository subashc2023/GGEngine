//! Diagnostics' codes, and what a diagnostic is about (ARCHITECTURE.md's Diagnostics).
//!
//! - A [`Code`] is a diagnostic's stable dotted name, such as `relay.refused`.
//! - Each crate declares its codes once, in its own `codes.rs`, through [`codes!`].
//! - An [`About`] says what a diagnostic concerns: an entity, an asset, a file's line, a
//!   component's field.
//!
//! It needs no other `gg-*` crate, so any crate can use it. gg-core's errors and gg-api's failures
//! both carry its types.

use std::fmt;

use serde::{Deserialize, Serialize};

/// A diagnostic's code: a stable dotted name, such as `gpu.device_lost`, that tools and agents
/// match on.
///
/// A code names one kind of failure or event and keeps its meaning. Its text is `area.name`, each
/// part snake_case ([`is_code`]). A crate's `codes.rs` declares it ([`codes!`]).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Code(&'static str);

impl Code {
    /// The code `text`, as constant `name` declares it, for [`codes!`] alone.
    ///
    /// # Panics
    ///
    /// - `text` isn't a code ([`is_code`]).
    /// - `name` isn't `text` in upper case with `_` for `.` ([`is_named`]).
    ///
    /// In a constant, either fails the build.
    #[doc(hidden)]
    pub const fn declare(name: &str, text: &'static str) -> Self {
        assert!(is_code(text), "a code is `area.name`, each part snake_case");
        assert!(
            is_named(name, text),
            "a code's constant is its code in upper case, with `_` for `.`"
        );
        Self(text)
    }

    /// The code's text, such as `gpu.device_lost`.
    pub const fn as_str(self) -> &'static str {
        self.0
    }
}

/// Text taken as a code, unchecked, while call sites still write their codes' text.
///
/// It goes once every crate's call sites name the constants their `codes.rs` declares. Then each
/// code is one a `codes.rs` declares.
impl From<&'static str> for Code {
    fn from(text: &'static str) -> Self {
        Self(text)
    }
}

impl From<Code> for String {
    fn from(code: Code) -> Self {
        code.0.to_owned()
    }
}

impl fmt::Display for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)
    }
}

/// `{:?}` writes the text quoted, like a `&str`'s, so a failed `assert_eq!` against text reads
/// alike on both sides.
impl fmt::Debug for Code {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.0, f)
    }
}

impl PartialEq<str> for Code {
    fn eq(&self, other: &str) -> bool {
        self.0 == other
    }
}

impl PartialEq<&str> for Code {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl PartialEq<Code> for str {
    fn eq(&self, other: &Code) -> bool {
        self == other.0
    }
}

impl PartialEq<Code> for &str {
    fn eq(&self, other: &Code) -> bool {
        *self == other.0
    }
}

/// Owned text, such as a gg-api `Failure`'s code, compares with a code without `as_str`.
impl PartialEq<String> for Code {
    fn eq(&self, other: &String) -> bool {
        self.0 == other
    }
}

impl PartialEq<Code> for String {
    fn eq(&self, other: &Code) -> bool {
        self == other.0
    }
}

/// Whether `text` is a code's: `area.name`, each part snake_case.
///
/// A snake_case part has ASCII lowercase letters, digits and single underscores. It starts with a
/// letter and doesn't end with an underscore. So `front_end.scene_ignored` is a code, and
/// `count`, `Gpu.lost` and `a.b.c` aren't.
pub const fn is_code(text: &str) -> bool {
    let bytes = text.as_bytes();
    let (mut dots, mut dot, mut i) = (0, 0, 0);
    while i < bytes.len() {
        if bytes[i] == b'.' {
            dots += 1;
            dot = i;
        }
        i += 1;
    }
    dots == 1 && is_snake(bytes, 0, dot) && is_snake(bytes, dot + 1, bytes.len())
}

/// Whether `bytes[start..end]` is snake_case, as [`is_code`] says.
const fn is_snake(bytes: &[u8], start: usize, end: usize) -> bool {
    if start >= end || !bytes[start].is_ascii_lowercase() || bytes[end - 1] == b'_' {
        return false;
    }
    let mut i = start + 1;
    while i < end {
        let byte = bytes[i];
        let single = byte == b'_' && bytes[i - 1] != b'_';
        if !(byte.is_ascii_lowercase() || byte.is_ascii_digit() || single) {
            return false;
        }
        i += 1;
    }
    true
}

/// Whether `name` is the constant of code `text`: `text` in upper case, with `_` for `.`.
///
/// So `relay.start`'s constant is `RELAY_START`, and a code found in a log finds its constant.
pub const fn is_named(name: &str, text: &str) -> bool {
    let (name, text) = (name.as_bytes(), text.as_bytes());
    if name.len() != text.len() {
        return false;
    }
    let mut i = 0;
    while i < text.len() {
        let wanted = match text[i] {
            b'.' => b'_',
            byte => byte.to_ascii_uppercase(),
        };
        if name[i] != wanted {
            return false;
        }
        i += 1;
    }
    true
}

/// A code's doc line as its meaning, without the space `///` leaves, for [`codes!`] alone.
///
/// # Panics
///
/// - The line says nothing. In a constant, that fails the build.
#[doc(hidden)]
pub const fn meaning(doc: &'static str) -> &'static str {
    let meaning = doc.trim_ascii();
    assert!(!meaning.is_empty(), "a code's doc line says what it means");
    meaning
}

/// Declares a crate's codes, in its `codes.rs`: a constant for each, and `ALL`.
///
/// ```
/// gg_diag::codes! {
///     /// The relay can't listen at its address.
///     RELAY_START = "relay.start";
/// }
///
/// assert_eq!(RELAY_START.as_str(), "relay.start");
/// assert_eq!(ALL, [(RELAY_START, "The relay can't listen at its address.")]);
/// ```
///
/// - Each code takes one doc line saying what it means. `ALL` holds each code with that line, in
///   order: `pub const ALL: &[(Code, &str)]`.
/// - A constant is its code in upper case, with `_` for `.` ([`is_named`]).
/// - A crate's `codes.rs` holds only the call, without a `//!` doc. gg-diag's registry test
///   includes each one, and refuses a code that two crates declare.
///
/// The build fails where the macro is called for any of:
///
/// - a code that isn't [one](is_code), or a constant that isn't its code's;
/// - two codes of one text, whose constants share their name;
/// - a doc that's missing, empty or more than a line.
#[macro_export]
macro_rules! codes {
    ($(#[doc = $doc:literal] $name:ident = $text:literal;)*) => {
        $(
            #[doc = $doc]
            pub const $name: $crate::Code = $crate::Code::declare(stringify!($name), $text);
        )*

        /// Each code declared here, with what it means, in order.
        pub const ALL: &[($crate::Code, &str)] = &[$(($name, $crate::meaning($doc))),*];
    };
    ($($rest:tt)*) => {
        compile_error!(
            "`codes!` takes, for each code, one doc line saying what it means, then \
             `NAME = \"area.name\";`"
        );
    };
}

/// What a diagnostic is about: each part known or not, and none by default.
///
/// The parts name one subject together, such as an entity's component's field, or a file's line
/// and column. In JSON, as the tool API's failures carry it, a part not known is left out.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct About {
    /// An entity's ID, as gg-engine's `EntityId` holds it.
    ///
    /// JSON has it as 16 lowercase hex digits, as the tool API names entities.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "hex")]
    pub entity: Option<u64>,
    /// An asset's ID, as gg-api's `AssetId` holds it, in JSON like an entity's.
    #[serde(default, skip_serializing_if = "Option::is_none", with = "hex")]
    pub asset: Option<u64>,
    /// A file, as the tool API names files: from the asset root, `/` between parts, where it's
    /// under the root, such as `scenes/arena.ron`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// A line of `path`'s file, from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<u32>,
    /// A column of `line`, in characters from 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub column: Option<u32>,
    /// A component type, by its name, as the tool API's `types` names it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub component: Option<String>,
    /// A field of `component`, by its path, as the tool API's `get` takes one: `translation.x`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl About {
    /// Whether no part is known.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// With the entity of ID `id`.
    #[must_use]
    pub fn entity(mut self, id: u64) -> Self {
        self.entity = Some(id);
        self
    }

    /// With the asset of ID `id`.
    #[must_use]
    pub fn asset(mut self, id: u64) -> Self {
        self.asset = Some(id);
        self
    }

    /// With the file at `path`, from the asset root where it's under it, as the field `path` says.
    #[must_use]
    pub fn path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    /// With line `line` of the file, from 1.
    #[must_use]
    pub fn line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }

    /// With column `column` of the line, in characters from 1.
    #[must_use]
    pub fn column(mut self, column: u32) -> Self {
        self.column = Some(column);
        self
    }

    /// With the component type named `name`.
    #[must_use]
    pub fn component(mut self, name: impl Into<String>) -> Self {
        self.component = Some(name.into());
        self
    }

    /// With the component's field at `path`, such as `translation.x`.
    #[must_use]
    pub fn field(mut self, path: impl Into<String>) -> Self {
        self.field = Some(path.into());
        self
    }
}

/// An ID's JSON: 16 lowercase hex digits, not all zero, as the tool API writes entities' and
/// assets' IDs.
mod hex {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    pub(super) fn serialize<S: Serializer>(id: &Option<u64>, to: S) -> Result<S::Ok, S::Error> {
        match id {
            Some(id) => to.collect_str(&format_args!("{id:016x}")),
            None => to.serialize_none(),
        }
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(from: D) -> Result<Option<u64>, D::Error> {
        let Some(text) = Option::<String>::deserialize(from)? else {
            return Ok(None);
        };
        let hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
        let id = (text.len() == 16 && text.bytes().all(hex))
            .then(|| u64::from_str_radix(&text, 16).ok())
            .flatten()
            .filter(|&id| id != 0);
        id.map(Some).ok_or_else(|| {
            D::Error::custom(format!(
                "`{text}` isn't an ID: an ID is 16 lowercase hex digits, not all zero"
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codes_are_area_dot_name_in_snake_case() {
        for code in [
            "gpu.device_lost",
            "front_end.scene_ignored",
            "a1.b2_c3",
            "log.full",
        ] {
            assert!(is_code(code), "{code}");
        }
        let refused = [
            "count",
            "",
            ".",
            "gpu.",
            ".lost",
            "a.b.c",
            "Gpu.lost",
            "gpu.Lost",
            "gpu.lost_",
            "gpu._lost",
            "gpu.lo__st",
            "1gpu.lost",
            "gpu.1lost",
            "gpu.lo-st",
            "gpu .lost",
        ];
        for code in refused {
            assert!(!is_code(code), "{code}");
        }
    }

    #[test]
    fn a_constant_is_its_code_in_upper_case() {
        assert!(is_named("RELAY_START", "relay.start"));
        assert!(is_named("FRONT_END_TUNED", "front_end.tuned"));
        assert!(!is_named("START", "relay.start"));
        assert!(!is_named("RELAY_STARTS", "relay.start"));
        assert!(!is_named("relay_start", "relay.start"));
    }

    #[test]
    fn codes_compare_with_their_text() {
        const LOST: Code = Code::declare("GPU_LOST", "gpu.lost");
        assert_eq!(LOST, "gpu.lost");
        assert_eq!("gpu.lost", LOST);
        assert_eq!(LOST, Code::from("gpu.lost"));
        assert_eq!(format!("{LOST} {LOST:?}"), "gpu.lost \"gpu.lost\"");
        assert_eq!(String::from(LOST), "gpu.lost");
        let owned = "gpu.lost".to_owned();
        assert_eq!(owned, LOST);
        assert_eq!(LOST, owned);
        assert_ne!("gpu.found".to_owned(), LOST);
        assert_ne!(LOST, "gpu.found".to_owned());
    }

    /// Each part is left out of the JSON while unknown, and IDs are 16 hex digits.
    #[test]
    fn about_reads_back_as_written() {
        assert_eq!(serde_json::to_string(&About::default()).unwrap(), "{}");
        let about = About::default()
            .entity(0x5f3a_9c0e_12b4_7d68)
            .asset(1)
            .path("scenes/arena.ron")
            .line(3)
            .column(7)
            .component("Transform")
            .field("translation.x");
        let json = serde_json::to_string(&about).unwrap();
        assert_eq!(
            json,
            r#"{"entity":"5f3a9c0e12b47d68","asset":"0000000000000001","path":"scenes/arena.ron","line":3,"column":7,"component":"Transform","field":"translation.x"}"#
        );
        assert_eq!(serde_json::from_str::<About>(&json).unwrap(), about);
        assert!(!about.is_empty());
        assert!(About::default().is_empty());
        for refused in [
            r#"{"entity":"5F3A9C0E12B47D68"}"#,
            r#"{"entity":"0000000000000000"}"#,
            r#"{"entity":"5f3a"}"#,
            r#"{"entity":5}"#,
        ] {
            assert!(serde_json::from_str::<About>(refused).is_err(), "{refused}");
        }
    }
}
