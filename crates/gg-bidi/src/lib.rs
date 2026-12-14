//! Text's directions and scripts: Unicode's Bidirectional Algorithm, and script runs.
//!
//! [`Bidi`] resolves a paragraph's embedding levels and orders its runs for display, as UAX #9,
//! the Unicode Bidirectional Algorithm, says: rules P2 to I2, L1 and L2, the paragraph taken as one
//! line. [`script_runs`] splits text into runs of one script each, by UAX #24's Script property.
//! The data is Unicode 17.0.0's, the version harfrust shapes by.
//!
//! - Rules L3 and L4 are the shaper's: harfrust mirrors characters in right-to-left runs.
//! - `src/tables.rs` is generated from the Unicode Character Database's files in `ucd/`, kept
//!   compressed beside Unicode's license. A test regenerates it and fails while it differs.
//! - The tests run every case of Unicode's conformance tests, BidiTest.txt and
//!   BidiCharacterTest.txt.
//! - It allocates nothing once warm: [`Bidi`] keeps its buffers, and [`script_runs`] has none.
//! - It uses only integer arithmetic, so every platform resolves the same levels.
//!
//! It's a crate of its own so that development builds compile it optimized, as the workspace's
//! `.cargo/config.toml` says why. A package's optimization level can't be set for one module.

mod bidi;
mod scripts;
mod tables;
#[cfg(test)]
mod tests;

use std::cmp::Ordering;
use std::fmt;

pub use bidi::{Bidi, Run};
pub use scripts::script_runs;

/// Which way text runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Direction {
    /// Left to right, as Latin runs.
    LeftToRight,
    /// Right to left, as Arabic and Hebrew run.
    RightToLeft,
}

/// UAX #9's bidirectional classes, the Bidi_Class property's values.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Class {
    /// Left-to-right: most letters.
    L,
    /// Right-to-left: letters of right-to-left scripts, such as Hebrew's.
    R,
    /// Arabic letter: letters of Arabic and the scripts written like it, such as Syriac and Thaana.
    AL,
    /// European number: digits such as 0 to 9.
    EN,
    /// European number separator: `+` and `-`.
    ES,
    /// European number terminator: `#`, `$`, `%`, currency and degree signs.
    ET,
    /// Arabic number: digits such as the Arabic-Indic ones, U+0660 to U+0669.
    AN,
    /// Common number separator: `,`, `.`, `/`, `:` and the no-break space.
    CS,
    /// Nonspacing mark: marks that combine with the character before them.
    NSM,
    /// Boundary neutral: controls and formatting characters, such as the zero width joiner.
    BN,
    /// Paragraph separator: line feed, carriage return, U+2029 and a few other controls.
    B,
    /// Segment separator: tabs, and U+001F.
    S,
    /// Whitespace: spaces, form feed and U+2028, the line separator.
    WS,
    /// Other neutral: other punctuation and symbols.
    ON,
    /// Left-to-right embedding, U+202A.
    LRE,
    /// Left-to-right override, U+202D.
    LRO,
    /// Right-to-left embedding, U+202B.
    RLE,
    /// Right-to-left override, U+202E.
    RLO,
    /// Pop directional formatting, U+202C.
    PDF,
    /// Left-to-right isolate, U+2066.
    LRI,
    /// Right-to-left isolate, U+2067.
    RLI,
    /// First strong isolate, U+2068.
    FSI,
    /// Pop directional isolate, U+2069.
    PDI,
}

/// The bidirectional class of `character`, from DerivedBidiClass.txt.
///
/// Its defaults are included: an unassigned code point is R or AL in a right-to-left block, ET in
/// the currency symbols' block, and BN where it's a noncharacter or default ignorable.
pub fn class(character: char) -> Class {
    let code = u32::from(character);
    if code < 0x100 {
        return LATIN1_CLASSES[code as usize];
    }
    find(tables::CLASSES, code).unwrap_or(Class::L)
}

/// A script, by its ISO 15924 tag: a value of UAX #24's Script property.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Script([u8; 4]);

impl Script {
    /// Characters that scripts share, such as digits, punctuation and spaces: `Zyyy`.
    pub const COMMON: Self = Self(*b"Zyyy");
    /// Combining marks that take the script of the character before them: `Zinh`.
    pub const INHERITED: Self = Self(*b"Zinh");
    /// Unassigned, private-use and other code points of no script: `Zzzz`.
    pub const UNKNOWN: Self = Self(*b"Zzzz");
    /// Latin: `Latn`.
    pub const LATIN: Self = Self(*b"Latn");
    /// Greek: `Grek`.
    pub const GREEK: Self = Self(*b"Grek");
    /// Cyrillic: `Cyrl`.
    pub const CYRILLIC: Self = Self(*b"Cyrl");
    /// Arabic: `Arab`.
    pub const ARABIC: Self = Self(*b"Arab");
    /// Hebrew: `Hebr`.
    pub const HEBREW: Self = Self(*b"Hebr");

    /// Its ISO 15924 tag, such as `*b"Arab"`, as harfrust's `Script::from_iso15924_tag` takes it.
    pub fn tag(self) -> [u8; 4] {
        self.0
    }

    /// Whether it's COMMON, INHERITED or UNKNOWN, which join the runs of other scripts.
    fn is_weak(self) -> bool {
        self == Self::COMMON || self == Self::INHERITED || self == Self::UNKNOWN
    }
}

/// Its tag, as `Script("Arab")`.
impl fmt::Debug for Script {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match std::str::from_utf8(&self.0) {
            Ok(tag) => f.debug_tuple("Script").field(&tag).finish(),
            Err(_) => f.debug_tuple("Script").field(&self.0).finish(),
        }
    }
}

/// The script of `character`, from Scripts.txt: UNKNOWN where it isn't listed.
pub fn script(character: char) -> Script {
    let code = u32::from(character);
    if code < 0x100 {
        return Script(LATIN1_SCRIPTS[code as usize]);
    }
    Script(find(tables::SCRIPTS, code).unwrap_or(Script::UNKNOWN.0))
}

/// The direction of `text`'s first strong character, L, R or AL: rules P2 and P3.
///
/// It skips the characters between an isolate initiator and its matching PDI, or the paragraph's
/// end without one. It scans the whole string, past paragraph separators, where an isolate's depth
/// resets. `None` without a strong character.
pub fn direction(text: &str) -> Option<Direction> {
    first_strong(text.chars().map(class))
}

/// What [`direction`] finds, from characters' classes.
fn first_strong(classes: impl IntoIterator<Item = Class>) -> Option<Direction> {
    // Isolate initiators open and unmatched: a PDI matches the latest, as BD9 says.
    let mut depth = 0usize;
    for class in classes {
        match class {
            Class::L if depth == 0 => return Some(Direction::LeftToRight),
            Class::R | Class::AL if depth == 0 => return Some(Direction::RightToLeft),
            Class::LRI | Class::RLI | Class::FSI => depth = depth.saturating_add(1),
            Class::PDI => depth = depth.saturating_sub(1),
            Class::B => depth = 0,
            _ => {}
        }
    }
    None
}

/// A paired bracket of BidiBrackets.txt, as BD16 compares them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Bracket {
    /// Its pair's opening bracket, or the canonical equivalent of that, so that U+2329 and U+232A
    /// pair with U+3008 and U+3009.
    opening: u32,
    /// Whether it opens.
    opens: bool,
}

/// `character` as a paired bracket, if it's one.
fn bracket(character: char) -> Option<Bracket> {
    let code = u32::from(character);
    let found = tables::BRACKETS.binary_search_by_key(&code, |&(bracket, _, _)| bracket);
    let (_, pair, opens) = tables::BRACKETS[found.ok()?];
    let opening = if opens { code } else { pair };
    // BD16 compares brackets by their canonical equivalents. U+2329 and U+232A are the only
    // brackets that UnicodeData.txt decomposes canonically, to U+3008 and U+3009.
    let opening = match opening {
        0x2329 => 0x3008,
        0x232A => 0x3009,
        other => other,
    };
    Some(Bracket { opening, opens })
}

/// The value of the range in `ranges` that holds `code`.
///
/// `ranges` are sorted, disjoint and inclusive.
fn find<T: Copy>(ranges: &[(u32, u32, T)], code: u32) -> Option<T> {
    let found = ranges.binary_search_by(|&(start, end, _)| {
        if end < code {
            Ordering::Less
        } else if start > code {
            Ordering::Greater
        } else {
            Ordering::Equal
        }
    });
    found.ok().map(|index| ranges[index].2)
}

/// U+0000 to U+00FF's classes, so that most text skips the search.
static LATIN1_CLASSES: [Class; 256] = latin1(tables::CLASSES, Class::L);

/// U+0000 to U+00FF's scripts' tags, so that most text skips the search.
static LATIN1_SCRIPTS: [[u8; 4]; 256] = latin1(tables::SCRIPTS, Script::UNKNOWN.0);

/// U+0000 to U+00FF's values in `ranges`, `missing` where they have none.
const fn latin1<T: Copy>(ranges: &[(u32, u32, T)], missing: T) -> [T; 256] {
    let mut table = [missing; 256];
    let mut index = 0;
    while index < ranges.len() && ranges[index].0 < 0x100 {
        let (start, end, value) = ranges[index];
        let mut code = start;
        while code <= end && code < 0x100 {
            table[code as usize] = value;
            code += 1;
        }
        index += 1;
    }
    table
}
