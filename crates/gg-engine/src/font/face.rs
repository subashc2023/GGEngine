//! Faces: fonts' files as text is shaped from them, how they're read, and the engine's own.

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::sync::LazyLock;
use std::time::Instant;

use gg_core::{Error, Result};
use harfrust::{Direction, Feature, Script, ShapePlan, ShaperData, Tag, script};
use skrifa::instance::{LocationRef, Size};
use skrifa::{FontRef, MetadataProvider};
use tracing::debug;

use crate::codes;
use crate::dirs;
use crate::package::{self, Files};

/// The most bytes a font's file may hold, above the largest (CJK) fonts' some 20 MiB.
const MAX_FILE: u64 = 1 << 28;

/// A font of the engine's, embedded, so every build has it.
pub(crate) struct Own {
    /// Its file's path in gg-engine's `assets/fonts`, which its errors name.
    path: &'static str,
    pub(crate) file: &'static [u8],
}

/// The engine's font, for text that names none: Inter regular, with tabular digits, like the UI.
pub(crate) static INTER: Own = Own {
    path: "Inter/Inter-Regular.ttf",
    file: include_bytes!("../../assets/fonts/Inter/Inter-Regular.ttf"),
};

/// The engine's bold font, for its own UI, and what bold fonts fall back to.
pub(crate) static INTER_BOLD: Own = Own {
    path: "Inter/Inter-Bold.ttf",
    file: include_bytes!("../../assets/fonts/Inter/Inter-Bold.ttf"),
};

/// The engine's own faces, by their [`super::FaceId`]s: Inter, then Noto Sans Arabic and Hebrew,
/// each regular then bold.
///
/// The Notos draw what Inter lacks of Arabic and Hebrew: Inter has Latin, Greek and Cyrillic.
pub(super) static OWN: [&Own; 6] = [
    &INTER,
    &INTER_BOLD,
    &Own {
        path: "NotoSansArabic/NotoSansArabic-Regular.ttf",
        file: include_bytes!("../../assets/fonts/NotoSansArabic/NotoSansArabic-Regular.ttf"),
    },
    &Own {
        path: "NotoSansArabic/NotoSansArabic-Bold.ttf",
        file: include_bytes!("../../assets/fonts/NotoSansArabic/NotoSansArabic-Bold.ttf"),
    },
    &Own {
        path: "NotoSansHebrew/NotoSansHebrew-Regular.ttf",
        file: include_bytes!("../../assets/fonts/NotoSansHebrew/NotoSansHebrew-Regular.ttf"),
    },
    &Own {
        path: "NotoSansHebrew/NotoSansHebrew-Bold.ttf",
        file: include_bytes!("../../assets/fonts/NotoSansHebrew/NotoSansHebrew-Bold.ttf"),
    },
];

impl Own {
    /// The face, in about a millisecond.
    pub(crate) fn load(&self) -> Face {
        let face = Face::new(self.path, self.file.into());
        let path = self.path;
        face.unwrap_or_else(|problem| panic!("the engine's font {path} {problem}"))
    }
}

/// A font as text is shaped from it: its name, its file, its shaping, and its line metrics.
pub(crate) struct Face {
    /// What errors name it by.
    pub(super) name: Box<str>,
    pub(super) bytes: Box<[u8]>,
    shaping: ShaperData,
    /// The plans made for it so far, each for a script and a direction, as text first needed them.
    plans: Vec<(Script, Direction, ShapePlan)>,
    /// Font units in an em.
    pub(super) units_per_em: f32,
    pub(super) lines: Lines,
    /// How heavy it is, from 1 to 1,000: 400 is regular and 700 bold.
    pub(super) weight: f32,
}

/// Line metrics, in ems: ascent above the baseline, descent below it (negative), gap between lines.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Lines {
    pub(super) ascent: f32,
    pub(super) descent: f32,
    pub(super) gap: f32,
}

impl Lines {
    /// The distance between baselines.
    pub(super) fn advance(&self) -> f32 {
        self.ascent - self.descent + self.gap
    }

    /// The distance between baselines `line` apart, or the font's own for 0.
    pub(super) fn advance_of(&self, line: f32) -> f32 {
        if line == 0.0 { self.advance() } else { line }
    }

    /// The height of a box of `count` lines, `advance` apart.
    pub(super) fn height(&self, count: usize, advance: f32) -> f32 {
        self.ascent - self.descent + (count - 1) as f32 * advance
    }
}

impl Face {
    /// Font `name` in `bytes`. The error says what's wrong with it, a panic in reading it included.
    pub(super) fn new(name: &str, bytes: Box<[u8]>) -> Result<Self, String> {
        // Reading a malformed font can panic. The panic is the file's doing, so it fails like an
        // unreadable font. gg-core's panic hook still logs it.
        let read = panic::catch_unwind(AssertUnwindSafe(|| {
            let font = FontRef::new(&bytes)
                .map_err(|error| format!("isn't a TrueType or OpenType font: {error}"))?;
            let metrics = font.metrics(Size::unscaled(), LocationRef::default());
            if metrics.units_per_em == 0 {
                return Err("has no units per em".to_owned());
            }
            if metrics.ascent <= metrics.descent
                || !metrics.ascent.is_finite()
                || !metrics.descent.is_finite()
                || !metrics.leading.is_finite()
            {
                return Err("has invalid line metrics: ascent must be above descent".to_owned());
            }
            if font.outline_glyphs().format().is_none() {
                return Err("has no outlines, as a font of bitmaps alone".to_owned());
            }
            let em = |distance: f32| distance / f32::from(metrics.units_per_em);
            let lines = Lines {
                ascent: em(metrics.ascent),
                descent: em(metrics.descent),
                gap: em(metrics.leading),
            };
            let weight = font.attributes().weight.value();
            Ok((
                ShaperData::new(&font),
                f32::from(metrics.units_per_em),
                lines,
                weight,
            ))
        }));
        let read = read.unwrap_or_else(|_| Err("its reading panicked on it".to_owned()));
        let (shaping, units_per_em, lines, weight) = read?;
        Ok(Self {
            name: name.into(),
            bytes,
            shaping,
            plans: Vec::new(),
            units_per_em,
            lines,
            weight,
        })
    }

    /// What shapes it, and the plan for text of `script` running `direction`, made the first time.
    ///
    /// Making a plan reads the font's layout tables, and allocates. A malformed font's can panic;
    /// that is caught here and returns `None`.
    pub(super) fn shaping(
        &mut self,
        script: Script,
        direction: Direction,
    ) -> Option<(FontRef<'_>, &ShaperData, &ShapePlan)> {
        let Self {
            bytes,
            shaping,
            plans,
            ..
        } = self;
        let font = FontRef::new(bytes).ok()?;
        let at = match (plans.iter()).position(|&(s, d, _)| (s, d) == (script, direction)) {
            Some(at) => at,
            None => {
                let plan = panic::catch_unwind(AssertUnwindSafe(|| {
                    let shaper = shaping.shaper(&font).build();
                    ShapePlan::new(&shaper, direction, Some(script), None, features(script))
                }));
                let plan = plan.ok()?;
                plans.push((script, direction, plan));
                plans.len() - 1
            }
        };
        Some((font, shaping, &plans[at].2))
    }
}

/// Features text of `script` is shaped without.
///
/// Latin, Greek and Cyrillic, and characters of no script of their own, keep their optional
/// ligatures and contextual alternates off, so carets and wraps fall between every letter. Other
/// scripts shape with the font's defaults, such as Arabic's joined forms and required ligatures.
/// Kerning and mark positioning stay for all.
pub(super) fn features(script: Script) -> &'static [Feature] {
    static OFF: LazyLock<[Feature; 5]> = LazyLock::new(|| {
        let off = |tag: &[u8; 4]| Feature::new(Tag::new(tag), 0, ..);
        [
            off(b"liga"),
            off(b"clig"),
            off(b"dlig"),
            off(b"calt"),
            off(b"rlig"),
        ]
    });
    let simple = [
        script::LATIN,
        script::GREEK,
        script::CYRILLIC,
        script::COMMON,
        script::INHERITED,
        script::UNKNOWN,
    ];
    match simple.contains(&script) {
        true => &*OFF,
        false => &[],
    }
}

/// What's wrong with font `name`'s file at `path`, as an error.
fn bad(name: &str, path: &Path, problem: &str) -> Error {
    let message = format!("font {name:?} at {} {problem}", path.display());
    Error::new(codes::ASSET_BAD_FONT, message)
}

/// Reads font `name`'s file at `path`, as [`Context::add_font`] says.
///
/// Fails with `asset.bad_font` if the file:
///
/// - can't be read;
/// - isn't a regular file;
/// - is over 256 MiB;
/// - isn't a TrueType or OpenType font with outlines.
///
/// [`Context::add_font`]: crate::Context::add_font
pub(crate) fn read(name: &str, path: &Path) -> Result<Face> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    face_of(name, path, read_file(name, path)?)
}

/// The bytes of font `name`'s file at `path`, failing as [`read`] does.
fn read_file(name: &str, path: &Path) -> Result<Box<[u8]>> {
    // One byte past the most, so a longer file is refused.
    let bytes = dirs::read_file(path, MAX_FILE + 1)
        .map_err(|error| bad(name, path, "can't be read").with_source(error))?;
    if bytes.len() as u64 > MAX_FILE {
        let problem = format!("is more than {} MiB", MAX_FILE >> 20);
        return Err(bad(name, path, &problem));
    }
    Ok(bytes.into_boxed_slice())
}

/// The face of font `name`'s `bytes`, read from `path`, failing as [`read`] does.
fn face_of(name: &str, path: &Path, bytes: Box<[u8]>) -> Result<Face> {
    let start = Instant::now();
    let face = Face::new(name, bytes).map_err(|problem| bad(name, path, &problem))?;
    debug!(
        code = codes::ASSET_FONT_READ.as_str(),
        font = name,
        path = %path.display(),
        ms = crate::perf::millis(start.elapsed()),
        "Font read"
    );
    Ok(face)
}

/// Like [`read`], from `files`: a game's package holds the font's file as [`cook`] checked it.
///
/// Fails like `read`, and with `asset.bad_font` for a font that can't be read from the package.
pub(crate) fn load(name: &str, path: &Path, files: &Files) -> Result<Face> {
    if files.packaged().is_none() {
        return read(name, path);
    }
    let bytes = files.read_as(path, package::Kind::Font, MAX_FILE);
    let bytes = bytes.map_err(|error| {
        bad(name, path, "can't be read from the game's package").with_source(error)
    })?;
    face_of(name, path, bytes.into_boxed_slice())
}

/// What a game's package holds of font `name`'s file at `path`: the file, failing as [`read`]
/// does.
///
/// It's read as a run reads it, so a font that a run would refuse isn't packed. Glyphs bake as
/// text first draws them, in every build, so the package holds nothing baked.
pub(crate) fn cook(name: &str, path: &Path) -> Result<Vec<u8>> {
    let face = face_of(name, path, read_file(name, path)?)?;
    Ok(face.bytes.into_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Patches `hhea` and `OS/2` line metrics in a copy of Inter to `(ascent, descent)`.
    fn inter_with_metrics(ascent: i16, descent: i16) -> Vec<u8> {
        let mut bytes = INTER.file.to_vec();
        let tables = usize::from(u16::from_be_bytes([bytes[4], bytes[5]]));
        let find = |bytes: &[u8], tag: &[u8; 4]| -> usize {
            let record = (0..tables)
                .map(|table| 12 + 16 * table)
                .find(|&at| &bytes[at..at + 4] == tag)
                .expect("table record");
            let start: [u8; 4] = bytes[record + 8..record + 12].try_into().expect("4 bytes");
            u32::from_be_bytes(start) as usize
        };
        let hhea = find(&bytes, b"hhea");
        bytes[hhea + 4..hhea + 6].copy_from_slice(&ascent.to_be_bytes());
        bytes[hhea + 6..hhea + 8].copy_from_slice(&descent.to_be_bytes());
        let os2 = find(&bytes, b"OS/2");
        let fs_selection = u16::from_be_bytes([bytes[os2 + 62], bytes[os2 + 63]]) | 0x0080;
        bytes[os2 + 62..os2 + 64].copy_from_slice(&fs_selection.to_be_bytes());
        bytes[os2 + 68..os2 + 70].copy_from_slice(&ascent.to_be_bytes());
        bytes[os2 + 70..os2 + 72].copy_from_slice(&descent.to_be_bytes());
        bytes[os2 + 74..os2 + 76].copy_from_slice(&0_u16.to_be_bytes());
        bytes[os2 + 76..os2 + 78].copy_from_slice(&0_u16.to_be_bytes());
        bytes
    }

    /// Fonts with `ascent <= descent` are rejected cleanly by `Face::new`.
    #[test]
    fn rejects_fonts_with_non_positive_line_height() {
        for (ascent, descent) in [(0_i16, 0_i16), (200, 200), (-100, 200)] {
            let bytes = inter_with_metrics(ascent, descent);
            let font = FontRef::new(&bytes).expect("valid sfnt container");
            let metrics = font.metrics(Size::unscaled(), LocationRef::default());
            assert!(
                metrics.ascent <= metrics.descent,
                "expected ascent <= descent, got {metrics:?}"
            );
            let err = Face::new("bad", bytes.into())
                .err()
                .expect("must reject non-positive line height");
            assert!(err.contains("line metrics"), "{err}");
        }
    }
}
