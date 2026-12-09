//! Baked fonts: how they're read, the bytes they're kept as, and the engine's own, shipped so.

use std::panic::{self, AssertUnwindSafe};
use std::path::Path;
use std::time::Instant;

use gg_core::math::Vec2;
use gg_core::{Error, Result};
use gg_renderer::MAX_TEXTURE_SIZE;
use harfrust::{ShapePlan, ShaperData};
use tracing::debug;

#[cfg(doc)]
use super::bake::characters;
use super::bake::{Field, field};
use super::icons;
#[cfg(doc)]
use super::shapes::features;
use super::shapes::shaping;
use crate::codes;
use crate::dirs;
use crate::package::{self, Files};

/// The most bytes a font's file may hold, above the largest (CJK) fonts' some 20 MiB.
const MAX_FILE: u64 = 1 << 28;

/// A font of the engine's, embedded with its field, so no run bakes it.
///
/// A game's font that's the same file, as the demos' bold is, takes the field too.
pub(crate) struct Own {
    /// Its file's name in `assets/fonts/Inter`, without its extension, and its field's there.
    pub(super) name: &'static str,
    pub(crate) file: &'static [u8],
    /// [`Field::bytes`], compressed by zstd. A test bakes it again, and writes it when asked.
    pub(super) field: &'static [u8],
}

/// The engine's font, for text that names none: Inter regular, with tabular digits, like the UI.
pub(crate) static INTER: Own = Own {
    name: "Inter-Regular",
    file: include_bytes!("../../assets/fonts/Inter/Inter-Regular.ttf"),
    field: include_bytes!("../../assets/fonts/Inter/Inter-Regular.field"),
};

/// The engine's bold font, for its own UI.
pub(crate) static INTER_BOLD: Own = Own {
    name: "Inter-Bold",
    file: include_bytes!("../../assets/fonts/Inter/Inter-Bold.ttf"),
    field: include_bytes!("../../assets/fonts/Inter/Inter-Bold.field"),
};

impl Own {
    /// The font with its field, in about a millisecond.
    pub(crate) fn load(&self) -> Bake {
        let path = format!("gg-engine/assets/fonts/Inter/{}.ttf", self.name);
        let bake = bake_bytes(self.name, Path::new(&path), self.file.into());
        bake.expect("the engine's font loads")
    }

    /// Its field, decompressed.
    pub(super) fn field(&self) -> Result<Field, String> {
        let bytes = zstd::stream::decode_all(self.field).map_err(|error| error.to_string())?;
        Field::read(&bytes)
    }
}

/// A baked font: its file's bytes and shaping, its glyphs' places in the field, its line metrics.
pub(crate) struct Baked {
    pub(super) bytes: Box<[u8]>,
    pub(super) shaping: ShaperData,
    /// For left-to-right Latin text without [`features`].
    pub(super) plan: ShapePlan,
    /// The glyphs of [`characters`] and the font's `.notdef`.
    pub(super) glyphs: Glyphs,
    /// Font units in an em.
    pub(super) units_per_em: f32,
    pub(super) lines: Lines,
}

/// Glyphs by ID, in order. Each is placed in the field, or `None` with no outline (a space).
pub(super) type Glyphs = Vec<(u32, Option<Placed>)>;

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Placed {
    /// The cell in the field: top left, then bottom right, in texture coordinates.
    pub(super) rect: [Vec2; 2],
    /// The cell about the origin on the baseline: bottom left, then top right, in ems, +Y up.
    pub(super) plane: [Vec2; 2],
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

impl Baked {
    /// The glyph of the character of `line` at byte `cluster`, and its advance in ems, if it's an
    /// [icon](super::icons) that the font has.
    pub(super) fn icon(&self, line: &str, cluster: u32) -> Option<(u32, f32)> {
        let character = line.get(cluster as usize..)?.chars().next()?;
        let (id, advance) = icons::glyph_of(character)?;
        let found = self.glyphs.binary_search_by_key(&id, |&(id, _)| id);
        found.is_ok().then_some((id, advance))
    }

    /// Where glyph `id` is in the field.
    ///
    /// The glyph was shaped from the character of `line` at byte `cluster`. `None` if it has no
    /// outline. A glyph or character the font lacks gets the `.notdef`'s place. Whitespace and
    /// control characters are the exception: they draw nothing.
    pub(super) fn placed(&self, id: u32, line: &str, cluster: u32) -> Option<Placed> {
        let found = self.glyphs.binary_search_by_key(&id, |&(id, _)| id);
        if id != 0
            && let Ok(at) = found
        {
            return self.glyphs[at].1;
        }
        let character = line.get(cluster as usize..)?.chars().next()?;
        if character.is_whitespace() || character.is_control() {
            return None;
        }
        let notdef = self.glyphs.binary_search_by_key(&0, |&(id, _)| id);
        notdef.ok().and_then(|at| self.glyphs[at].1)
    }
}

/// What a font bakes into.
///
/// It holds the field's size and RGBA8 rows ([`Field`]), for a data texture, and the font drawing
/// through it.
pub(crate) struct Bake {
    pub(crate) size: [u32; 2],
    pub(crate) pixels: Vec<u8>,
    pub(crate) baked: Baked,
}

/// What's wrong with font `name`'s file at `path`, as an error.
fn bad(name: &str, path: &Path, problem: &str) -> Error {
    let message = format!("font {name:?} at {} {problem}", path.display());
    Error::new(codes::ASSET_BAD_FONT, message)
}

/// Reads and bakes font `name`'s file at `path`, as [`Context::add_font`] says.
///
/// Fails with `asset.bad_font` if the file:
///
/// - can't be read;
/// - isn't a regular file;
/// - is over 256 MiB;
/// - isn't a TrueType or OpenType font with outlines;
/// - has glyphs too large for a field (see [`field`]).
///
/// [`Context::add_font`]: crate::Context::add_font
pub(crate) fn bake(name: &str, path: &Path) -> Result<Bake> {
    let zone = gg_core::zone!();
    zone.text(path.display());
    bake_bytes(name, path, read_file(name, path)?)
}

/// The bytes of font `name`'s file at `path`, failing as [`bake`] does.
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

/// Bakes font `name`'s `bytes`, read from `path`, like [`bake`].
pub(super) fn bake_bytes(name: &str, path: &Path, bytes: Box<[u8]>) -> Result<Bake> {
    let start = Instant::now();
    let (field, ahead) = field_of(&bytes).map_err(|problem| bad(name, path, &problem))?;
    let [width, height] = field.size;
    let glyphs = field.glyphs.len();
    let bake = Bake::new(field, bytes).map_err(|problem| bad(name, path, &problem))?;
    debug!(
        code = codes::ASSET_FONT_BAKED.as_str(),
        font = name,
        path = %path.display(),
        glyphs,
        width,
        height,
        ahead,
        ms = crate::perf::millis(start.elapsed()),
        "Font baked"
    );
    Ok(bake)
}

/// The [`field`] of the font in `file`, and whether it was baked ahead, as an [`Own`] font's is.
///
/// The error says what's wrong with the font.
pub(super) fn field_of(file: &[u8]) -> Result<(Field, bool), String> {
    if let Some(own) = [&INTER, &INTER_BOLD].iter().find(|own| own.file == file) {
        return own.field().map(|field| (field, true));
    }
    // Reading a malformed font can panic. The panic is the file's doing, so it fails like an
    // unreadable font. gg-core's panic hook still logs it.
    let baked = panic::catch_unwind(AssertUnwindSafe(|| field(file)));
    let baked = baked.unwrap_or_else(|_| Err("its reading panicked on it".to_owned()));
    baked.map(|field| (field, false))
}

/// Like [`bake`], from `files`.
///
/// In a game's package it reads the font `tools/cook` baked, as [`cook`] gives it, with no baking.
///
/// Fails like `bake`, and with `asset.bad_font` for a baked font that can't be read from the
/// package or doesn't hold together.
pub(crate) fn load(name: &str, path: &Path, files: &Files) -> Result<Bake> {
    if files.packaged().is_none() {
        return bake(name, path);
    }
    let bytes = files.read_as(path, package::Kind::Font, u64::MAX);
    let bytes = bytes.map_err(|error| {
        bad(name, path, "can't be read from the game's package").with_source(error)
    })?;
    Bake::read(&bytes).map_err(|problem| {
        let problem = format!("is baked wrong in the package: {problem}");
        bad(name, path, &problem)
    })
}

/// What a game's package holds of font `name`'s file at `path`, failing as [`bake`] does.
///
/// It's the file's length, in 8 little-endian bytes, the file and [`Field::bytes`].
/// [`Bake::read`] reads it back. A change needs the package's version moved on.
pub(crate) fn cook(name: &str, path: &Path) -> Result<Vec<u8>> {
    let file = read_file(name, path)?;
    // Baked as a run bakes it, so a font that a run would refuse isn't packed.
    let (field, _) = field_of(&file).map_err(|problem| bad(name, path, &problem))?;
    shaping(&file).map_err(|problem| bad(name, path, &problem))?;
    let length = (file.len() as u64).to_le_bytes();
    Ok([&length[..], &file, &field.bytes()].concat())
}

impl Bake {
    /// The font in `file`, drawing through `field`. The error says why it doesn't shape.
    fn new(field: Field, file: Box<[u8]>) -> Result<Self, String> {
        let (shaping, plan) = shaping(&file)?;
        Ok(Self {
            size: field.size,
            pixels: field.pixels,
            baked: Baked {
                bytes: file,
                shaping,
                plan,
                glyphs: field.glyphs,
                units_per_em: field.units_per_em,
                lines: field.lines,
            },
        })
    }

    /// The font [`cook`] wrote, with its shaping made again from its file.
    ///
    /// The error says what doesn't hold together: its file's length, its shaping, or what
    /// [`Field::read`] refuses.
    pub(super) fn read(bytes: &[u8]) -> Result<Self, String> {
        let mut read = Reading { bytes };
        let length = u64::from_le_bytes(read.array()?);
        let file = read.take(usize::try_from(length).map_err(|_| "it ends too soon")?)?;
        Self::new(Field::read(read.bytes)?, file.into())
    }
}

impl Field {
    /// The field as bytes, which [`read`](Self::read) reads back.
    ///
    /// Every number is little-endian. In order:
    ///
    /// - the width and height, units per em, ascent, descent, gap and glyph count;
    /// - each glyph's ID, whether it's placed, and if so its rectangle in the field and its plane
    ///   (four floats each);
    /// - the texels.
    pub(super) fn bytes(&self) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(self.pixels.len() + self.glyphs.len() * 37 + 28);
        let mut put = |data: &[u8]| bytes.extend_from_slice(data);
        put(&self.size[0].to_le_bytes());
        put(&self.size[1].to_le_bytes());
        let Lines {
            ascent,
            descent,
            gap,
        } = self.lines;
        for number in [self.units_per_em, ascent, descent, gap] {
            put(&number.to_le_bytes());
        }
        put(&(self.glyphs.len() as u32).to_le_bytes());
        for &(id, placed) in &self.glyphs {
            put(&id.to_le_bytes());
            put(&[u8::from(placed.is_some())]);
            if let Some(Placed { rect, plane }) = placed {
                for corner in rect.into_iter().chain(plane) {
                    put(&corner.x.to_le_bytes());
                    put(&corner.y.to_le_bytes());
                }
            }
        }
        put(&self.pixels);
        bytes
    }

    /// The field [`bytes`](Self::bytes) wrote.
    ///
    /// The error says what doesn't hold together:
    ///
    /// - no texels, or over [`MAX_TEXTURE_SIZE`] across;
    /// - under 1 unit per em;
    /// - texels not matching the size;
    /// - glyphs out of order;
    /// - a non-finite number;
    /// - bytes left over.
    fn read(bytes: &[u8]) -> Result<Self, String> {
        let mut read = Reading { bytes };
        let size = [read.u32()?, read.u32()?];
        if size
            .iter()
            .any(|&side| side == 0 || side > MAX_TEXTURE_SIZE)
        {
            return Err(format!("its field is {} by {} texels", size[0], size[1]));
        }
        let units_per_em = read.float()?;
        // In a font's file it is a whole number from 1. Shaped positions divide by it.
        if units_per_em < 1.0 {
            return Err(format!("it has {units_per_em} units per em"));
        }
        let lines = Lines {
            ascent: read.float()?,
            descent: read.float()?,
            gap: read.float()?,
        };
        let count = read.u32()?;
        let mut glyphs: Glyphs = Vec::new();
        for _ in 0..count {
            let id = read.u32()?;
            if glyphs.last().is_some_and(|&(last, _)| last >= id) {
                return Err(format!("glyph {id} is out of order"));
            }
            let placed = match read.take(1)? {
                [0] => None,
                [1] => {
                    let mut corners = [Vec2::ZERO; 4];
                    for corner in &mut corners {
                        *corner = Vec2::new(read.float()?, read.float()?);
                    }
                    Some(Placed {
                        rect: [corners[0], corners[1]],
                        plane: [corners[2], corners[3]],
                    })
                }
                _ => return Err(format!("glyph {id} is neither placed nor not")),
            };
            glyphs.push((id, placed));
        }
        let pixels = read.take(size[0] as usize * size[1] as usize * 4)?.to_vec();
        if !read.bytes.is_empty() {
            return Err("it has bytes past its field".to_owned());
        }
        Ok(Self {
            size,
            pixels,
            glyphs,
            units_per_em,
            lines,
        })
    }
}

/// The bytes left of those being read.
struct Reading<'b> {
    bytes: &'b [u8],
}

impl<'b> Reading<'b> {
    fn take(&mut self, len: usize) -> Result<&'b [u8], String> {
        let (taken, left) = self.bytes.split_at_checked(len).ok_or("it ends too soon")?;
        self.bytes = left;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], String> {
        Ok(self.take(N)?.try_into().expect("as many bytes"))
    }

    fn u32(&mut self) -> Result<u32, String> {
        self.array().map(u32::from_le_bytes)
    }

    /// The next float, which must be finite.
    fn float(&mut self) -> Result<f32, String> {
        let float = f32::from_le_bytes(self.array()?);
        let float = float.is_finite().then_some(float);
        float.ok_or_else(|| "a number isn't finite".to_owned())
    }
}
