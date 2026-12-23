//! Thumbnails of a project's files, for the editor's Assets panel: textures shrunk, models drawn on
//! the GPU, and sounds' spectrograms, kept on disk until their files change.
//!
//! - **Kept.** In the app's cache directory (see [`dirs::dir`]), under `thumbnails/`: a PNG and a
//!   key file each, named by a hash of the file's path. The key file holds the stamps of the files
//!   the thumbnail was drawn from.
//! - **Current.** A thumbnail is current while each of its files has the stamp it had: its
//!   modified time and length. A model's files are the model's own and those it names.

use std::fmt::Write as _;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use gg_api::asset::{AssetKind, SOUND_EXTENSIONS, Stamp, has_extension};
use gg_core::math::{linear_to_srgb, srgb_to_linear};
use gg_core::{Error, Result};

use crate::bake::{Bake, Baker, Framing, png};
use crate::codes;
use crate::dirs::{self, Kind};
use crate::gltf;
use crate::image::decode_rgba8;
use crate::package::Files;

/// What a key file's first line says, with the thumbnail's side. A change to how thumbnails are
/// drawn changes it, so thumbnails drawn before are drawn again.
const VERSION: &str = "gg thumbnail 1";

/// The most bytes a texture's or a sound's file may hold to be drawn: a game's music's most.
const MOST_BYTES: u64 = crate::audio::MAX_MUSIC;

/// How far a model's thumbnail looks down from level: 30°.
const PITCH: f32 = std::f32::consts::FRAC_PI_6;
/// How far a model's thumbnail turns from its front: 45°.
const YAW: f32 = std::f32::consts::FRAC_PI_4;
/// The light on a model's thumbnail, from the view's upper left and in front, in the view's space:
/// a unit vector toward the light.
const LIGHT: [f32; 3] = [-0.4009, 0.5513, 0.7317];
/// The light every pixel of a model's thumbnail takes, and what [`LIGHT`] adds facing it.
const AMBIENT: f32 = 0.35;
const DIFFUSE: f32 = 0.8;

/// Draws thumbnails and keeps them on disk.
///
/// A model's thumbnail is drawn by a headless renderer kept between models. It starts at the first
/// model, and again at the first after one fails or after [`rest`](Self::rest). It has a Vulkan
/// device of its own, beside any window's.
pub struct Thumbnails {
    /// `None` without a cache directory: thumbnails are drawn each time.
    cache: Option<PathBuf>,
    baker: Option<Baker>,
}

/// A thumbnail [`Thumbnails`] drew or kept.
#[derive(Clone, Debug, PartialEq)]
pub struct Thumbnail {
    /// RGBA8 rows, top first, sRGB-encoded, alpha not multiplied in.
    pub pixels: Vec<u8>,
    /// Across and down, in pixels. The longer side is the side asked for, unless a texture is
    /// smaller.
    pub size: [u32; 2],
    /// The files it was drawn from, each with its stamp then: the file's own first.
    pub files: Vec<(PathBuf, Stamp)>,
}

impl Thumbnail {
    /// Whether each of its files still has the stamp it was drawn with.
    pub fn is_current(&self) -> bool {
        (self.files.iter()).all(|(path, stamp)| stamp_of(path).ok() == Some(*stamp))
    }
}

/// Whether `path` names a file [`Thumbnails::of`] draws: a texture, a model or a sound, by its
/// extension in any case.
pub fn has_thumbnail(path: &Path) -> bool {
    Drawn::of(path).is_some()
}

/// How a file's thumbnail is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Drawn {
    Texture,
    Model,
    Sound,
}

impl Drawn {
    fn of(path: &Path) -> Option<Self> {
        match AssetKind::of(path) {
            Some(AssetKind::Texture) => Some(Self::Texture),
            Some(AssetKind::Model) => Some(Self::Model),
            Some(_) => None,
            None => has_extension(path, SOUND_EXTENSIONS).then_some(Self::Sound),
        }
    }
}

impl Thumbnails {
    /// Thumbnails kept in app `app`'s cache directory.
    pub fn new(app: &str) -> Self {
        let os = std::env::consts::OS;
        let cache = dirs::dir(app, Kind::Cache, os, |name| std::env::var_os(name));
        Self::in_dir(cache.map(|dir| dir.join("thumbnails")))
    }

    /// Thumbnails kept in `dir`, or not kept if `None`.
    pub fn in_dir(dir: Option<PathBuf>) -> Self {
        Self {
            cache: dir,
            baker: None,
        }
    }

    /// The thumbnail of the file at `path`, its longer side `side` pixels, kept if current, else
    /// drawn and kept.
    ///
    /// - **Textures**: a PNG or a JPEG, shrunk to fit by averaging, its colors weighted by alpha.
    ///   One smaller than `side` is enlarged by a whole number of times, each pixel a square.
    /// - **Models**: drawn from above, 45° off their front, centered on what they draw and lit from
    ///   the view's upper left, on no background. No sky, shadows or game's lights. A skinned part
    ///   draws at rest, its vertices as read.
    /// - **Sounds**: their whole spectrogram ([`DecodedSound::draw`](crate::DecodedSound::draw)),
    ///   square.
    ///
    /// Gives `None` for a file of another kind ([`has_thumbnail`]). A thumbnail that can't be kept
    /// is still given.
    ///
    /// # Errors
    ///
    /// - `thumbnail.unread`: the file can't be read, or a texture's or a sound's is past 64 MiB.
    /// - `asset.bad_texture`: a texture's file doesn't decode as a PNG or a JPEG.
    /// - `bake.options`: `side` is 0 or past 1,024.
    /// - `bake.empty`: a model draws nothing.
    /// - As a model's read ([`Context::add_model`](crate::Context::add_model)) and a sound's
    ///   decoding fail, and as the renderer starts and renders.
    pub fn of(&mut self, path: &Path, side: u32) -> Result<Option<Thumbnail>> {
        let _zone = gg_core::zone!();
        let Some(drawn) = Drawn::of(path) else {
            return Ok(None);
        };
        // Absolute, so a thumbnail's files name the same files from any directory.
        let path = &std::path::absolute(path).map_err(|error| unread(path, error))?;
        if side == 0 || side > 1024 {
            let message = format!("a thumbnail takes 1 to 1,024 pixels, not {side}");
            return Err(Error::new(codes::BAKE_OPTIONS, message));
        }
        let kept = self.kept(path);
        if let Some((key, png)) = &kept
            && let Some(thumbnail) = read_kept(key, png, side)
            && thumbnail
                .files
                .first()
                .is_some_and(|(file, _)| file == path)
            && thumbnail.is_current()
        {
            return Ok(Some(thumbnail));
        }
        // Stamped before it's read, so an edit while it's drawn draws it again.
        let stamp = stamp_of(path).map_err(|error| unread(path, error))?;
        let mut files = vec![(path.to_path_buf(), stamp)];
        let (pixels, size) = match drawn {
            Drawn::Texture => {
                let bytes = read(path)?;
                let (size, pixels) = decode_rgba8(bytes).map_err(|why| {
                    let message = format!(
                        "{} doesn't decode as a PNG or a JPEG: {why}",
                        path.display()
                    );
                    Error::new(codes::ASSET_BAD_TEXTURE, message)
                })?;
                let (size, pixels) = gg_api::Sheet::even_colors(path, (size, pixels));
                shrunk(&pixels, size, side)
            }
            Drawn::Model => {
                let (pixels, named) = self.model(path, side)?;
                for file in named {
                    if file != *path
                        && let Ok(stamp) = stamp_of(&file)
                    {
                        files.push((file, stamp));
                    }
                }
                (pixels, [side, side])
            }
            Drawn::Sound => {
                let sound = crate::DecodedSound::decode(path, read(path)?)?;
                for file in &sound.files()[1..] {
                    if let Ok(stamp) = stamp_of(file) {
                        files.push((file.clone(), stamp));
                    }
                }
                let image = sound.draw([side, side], sound.whole());
                (image.pixels, image.size)
            }
        };
        let thumbnail = Thumbnail {
            pixels,
            size,
            files,
        };
        if let Some((key, png)) = &kept {
            keep(key, png, &thumbnail, side);
        }
        Ok(Some(thumbnail))
    }

    /// Stops the models' renderer, freeing its device, until the next model.
    pub fn rest(&mut self) {
        self.baker = None;
    }

    /// The key file's and the PNG's paths of the thumbnail of `path`, which is absolute, if kept.
    fn kept(&self, path: &Path) -> Option<(PathBuf, PathBuf)> {
        let dir = self.cache.as_ref()?;
        let hash = crate::assets::mixed(0, path.as_os_str().as_encoded_bytes());
        let name = format!("{hash:016x}");
        Some((
            dir.join(format!("{name}.key")),
            dir.join(format!("{name}.png")),
        ))
    }

    /// Model `path` drawn `side` pixels square, lit, and the files it was read from.
    fn model(&mut self, path: &Path, side: u32) -> Result<(Vec<u8>, Vec<PathBuf>)> {
        let name = path.display().to_string();
        let (imported, files) = gltf::read_listing(&name, path, &Files::default())?;
        let baker = match &mut self.baker {
            Some(baker) if baker.cell == side => baker,
            baker => baker.insert(Baker::new(
                "gg thumbnails",
                side,
                gg_renderer::Tracing::Off,
            )?),
        };
        let bake = Bake {
            directions: 1,
            cell: side,
            pitch: PITCH,
            yaw: YAW,
            ..Bake::default()
        };
        let baked = baker.draw(&name, path, imported, &bake, Framing::Centered);
        // A renderer that failed may have lost its device, so the next model starts another.
        let baked = baked.inspect_err(|_| self.baker = None)?;
        let normals = baked.normals.expect("a bake is lit unless it says");
        Ok((lit(&baked.colors, &normals), files))
    }
}

/// `path`'s stamp, as a listing gives it.
fn stamp_of(path: &Path) -> io::Result<Stamp> {
    let meta = fs::metadata(path)?;
    Ok((meta.modified()?, meta.len()))
}

/// `thumbnail.unread`, for `path`.
fn unread(path: &Path, error: io::Error) -> Error {
    let message = format!("{} can't be read", path.display());
    Error::new(codes::THUMBNAIL_UNREAD, message).with_source(error)
}

/// The file at `path`, at most [`MOST_BYTES`] of it.
fn read(path: &Path) -> Result<Vec<u8>> {
    // One byte past the most, so a longer file is refused.
    let bytes = dirs::read_file(path, MOST_BYTES + 1).map_err(|error| unread(path, error))?;
    if bytes.len() as u64 > MOST_BYTES {
        let message = format!("{} is more than {} MiB", path.display(), MOST_BYTES >> 20);
        return Err(Error::new(codes::THUMBNAIL_UNREAD, message));
    }
    Ok(bytes)
}

/// A kept thumbnail of `side`, from its key file and PNG, or `None` if either doesn't read.
///
/// The key file is [`VERSION`] and the side, then a line per file: its modified time in seconds
/// and nanoseconds since 1970, its length, and its path, split by tabs.
fn read_kept(key: &Path, png: &Path, side: u32) -> Option<Thumbnail> {
    let text = fs::read_to_string(key).ok()?;
    let mut lines = text.lines();
    if lines.next()? != format!("{VERSION} {side}") {
        return None;
    }
    let mut files = Vec::new();
    for line in lines {
        let mut parts = line.splitn(4, '\t');
        let [seconds, nanos, length, path] = [(); 4].map(|()| parts.next());
        let since = Duration::new(seconds?.parse().ok()?, nanos?.parse().ok()?);
        let stamp = (UNIX_EPOCH.checked_add(since)?, length?.parse().ok()?);
        files.push((PathBuf::from(path?), stamp));
    }
    let (size, pixels) = decode_rgba8(fs::read(png).ok()?).ok()?;
    Some(Thumbnail {
        pixels,
        size,
        files,
    })
}

/// Keeps `thumbnail` of `side` in `key` and `png`, the PNG first, so a key file never outlives an
/// older PNG. Logs at the debug level if it can't.
fn keep(key: &Path, png_path: &Path, thumbnail: &Thumbnail, side: u32) {
    let mut text = format!("{VERSION} {side}\n");
    for (path, (modified, length)) in &thumbnail.files {
        let Ok(since) = modified.duration_since(UNIX_EPOCH) else {
            return;
        };
        let Some(path) = path.to_str().filter(|path| !path.contains(['\n', '\t'])) else {
            return;
        };
        let (seconds, nanos) = (since.as_secs(), since.subsec_nanos());
        writeln!(text, "{seconds}\t{nanos}\t{length}\t{path}").expect("a string takes any text");
    }
    let kept = (|| {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the key is written over next, and a failed write is logged"
        )]
        let _ = fs::remove_file(key);
        dirs::write(png_path, &png(&thumbnail.pixels, thumbnail.size))?;
        dirs::write(key, text.as_bytes())
    })();
    if let Err(error) = kept {
        tracing::debug!(path = %png_path.display(), %error, "A thumbnail can't be kept");
    }
}

/// RGBA8 `pixels`, `size` across and down, shrunk to fit `side` pixels square, or enlarged by a
/// whole number of times if smaller. Gives the pixels and their size.
fn shrunk(pixels: &[u8], [width, height]: [u32; 2], side: u32) -> (Vec<u8>, [u32; 2]) {
    let longer = width.max(height).max(1);
    if longer <= side {
        let times = side / longer;
        let size = [width * times, height * times];
        let mut grown = Vec::with_capacity((size[0] * size[1] * 4) as usize);
        for y in 0..size[1] {
            for x in 0..size[0] {
                let at = (((y / times) * width + x / times) * 4) as usize;
                grown.extend_from_slice(&pixels[at..at + 4]);
            }
        }
        return (grown, size);
    }
    // Each side scaled alike, at least a pixel.
    let scaled = |length: u32| (u64::from(length) * u64::from(side) / u64::from(longer)).max(1);
    let size = [scaled(width) as u32, scaled(height) as u32];
    // The source's pixels from `at` to before the next's, along a side of `length` shrunk to `to`.
    let range = |at: u32, length: u32, to: u32| {
        let from = u64::from(at) * u64::from(length) / u64::from(to);
        let next = (u64::from(at) + 1) * u64::from(length) / u64::from(to);
        (from as u32)..(next.max(from + 1) as u32)
    };
    let mut shrunk = Vec::with_capacity((size[0] * size[1] * 4) as usize);
    for y in 0..size[1] {
        let rows = range(y, height, size[1]);
        for x in 0..size[0] {
            let columns = range(x, width, size[0]);
            let (mut weighted, mut plain, mut alpha, mut count) =
                ([0u64; 3], [0u64; 3], 0u64, 0u64);
            for row in rows.clone() {
                for column in columns.clone() {
                    let at = ((row * width + column) * 4) as usize;
                    let a = u64::from(pixels[at + 3]);
                    for channel in 0..3 {
                        let value = u64::from(pixels[at + channel]);
                        weighted[channel] += value * a;
                        plain[channel] += value;
                    }
                    alpha += a;
                    count += 1;
                }
            }
            let color = if alpha > 0 {
                weighted.map(|sum| (sum + alpha / 2) / alpha)
            } else {
                plain.map(|sum| (sum + count / 2) / count)
            };
            shrunk.extend(color.map(|channel| channel as u8));
            shrunk.push(((alpha + count / 2) / count) as u8);
        }
    }
    (shrunk, size)
}

/// A sheet's `colors` lit by its `normals` (a [`Baked`](crate::cook::Baked)'s) from [`LIGHT`].
fn lit(colors: &[u8], normals: &[u8]) -> Vec<u8> {
    let mut pixels = colors.to_vec();
    let normals = normals.as_chunks::<4>().0;
    for (pixel, normal) in pixels.as_chunks_mut::<4>().0.iter_mut().zip(normals) {
        let facing: f32 = (normal.iter().zip(LIGHT))
            .map(|(&byte, light)| (f32::from(byte) / 255.0 * 2.0 - 1.0) * light)
            .sum();
        let light = AMBIENT + DIFFUSE * facing.max(0.0);
        for channel in &mut pixel[..3] {
            let shaded = srgb_to_linear(f32::from(*channel) / 255.0) * light;
            *channel = (linear_to_srgb(shaded.clamp(0.0, 1.0)) * 255.0).round() as u8;
        }
    }
    pixels
}

#[cfg(test)]
mod tests;
