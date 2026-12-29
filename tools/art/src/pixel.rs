//! Pixel-art passes over pictures: hard alpha, one palette fitted in OKLab, outlines inside the
//! silhouette, and normals cut to a few directions (ARCHITECTURE.md's Art).
//!
//! A picture is sRGB-encoded RGBA8, its alpha not multiplied in, as PNGs and the baker's sheets
//! are. Each pass changes a picture in place and keeps its size, so cells, pivots and the other
//! maps of a sheet stay where they were.
//!
//! - [`harden`]: alpha to 0 or 255, as palette-era sprites had.
//! - [`Palette::fit`]: the colors that best stand for pictures' colors, by median cut then
//!   k-means in OKLab, whose distances follow how different colors look.
//! - [`outline`]: a line a pixel wide just inside each shape's edge, so no size changes.
//! - [`posterize_normals`]: a normal map's directions cut to a few, so the engine's smooth lights
//!   fall in flat facets: cel shading under any light.
//!
//! Every pass is deterministic: the same pictures give the same bytes.

use std::collections::{BTreeMap, HashMap};
use std::fs::{self, File};
use std::path::{Path, PathBuf};

use gg_api::Failure;
use gg_api::Sheet;
use gg_api::asset::{AssetId, Meta};
use gg_core::math::{linear_to_srgb, srgb_to_linear};
use serde::{Deserialize, Serialize};

use crate::{codes, trim};

/// A picture: rows of sRGB-encoded RGBA8, top first, alpha not multiplied in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub size: [u32; 2],
    pub pixels: Vec<u8>,
}

impl Picture {
    /// Reads the PNG at `path` as RGBA8: a [trimmed](crate::trim) sheet's map as its even grid.
    ///
    /// # Errors
    ///
    /// - `pixel.read`: it can't be read, or isn't a PNG of 8 bits a channel or fewer.
    /// - `pixel.size`: it's a trimmed sheet's map, and not of the size its description says.
    /// - As the description of its sheet reads.
    pub fn read(path: &Path) -> Result<Self, Failure> {
        let failed = |problem: String| {
            Failure::new(codes::PIXEL_READ, format!("{}: {problem}", path.display()))
        };
        let file = File::open(path).map_err(|error| failed(format!("can't be read: {error}")))?;
        let mut decoder = png::Decoder::new(std::io::BufReader::new(file));
        // Palettes and low bit depths to 8 bits; gray to RGB is done below.
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder
            .read_info()
            .map_err(|error| failed(format!("isn't a PNG: {error}")))?;
        let mut buffer = vec![0; reader.output_buffer_size().unwrap_or(0)];
        let info = reader
            .next_frame(&mut buffer)
            .map_err(|error| failed(format!("doesn't decode: {error}")))?;
        if info.bit_depth != png::BitDepth::Eight {
            return Err(failed(format!(
                "has {:?} bits a channel, not 8",
                info.bit_depth
            )));
        }
        let size = [info.width, info.height];
        let data = &buffer[..info.buffer_size()];
        let pixels = match info.color_type {
            png::ColorType::Rgba => data.to_vec(),
            png::ColorType::Rgb => data
                .as_chunks::<3>()
                .0
                .iter()
                .flat_map(|rgb| [rgb[0], rgb[1], rgb[2], 255])
                .collect(),
            png::ColorType::GrayscaleAlpha => data
                .as_chunks::<2>()
                .0
                .iter()
                .flat_map(|ga| [ga[0], ga[0], ga[0], ga[1]])
                .collect(),
            png::ColorType::Grayscale => data.iter().flat_map(|&g| [g, g, g, 255]).collect(),
            png::ColorType::Indexed => {
                return Err(failed("has a palette left after expanding".to_owned()));
            }
        };
        crate::trim::evened(path, Self { size, pixels })
    }

    /// Writes it as a PNG at `path`, whole or not at all.
    ///
    /// # Errors
    ///
    /// - `pixel.write`: it can't be written.
    pub fn write(&self, path: &Path) -> Result<(), Failure> {
        let failed = |problem: String| {
            Failure::new(codes::PIXEL_WRITE, format!("{}: {problem}", path.display()))
        };
        let mut bytes = Vec::new();
        let mut encoder = png::Encoder::new(&mut bytes, self.size[0], self.size[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder
            .write_header()
            .map_err(|error| failed(error.to_string()))?;
        writer
            .write_image_data(&self.pixels)
            .and_then(|()| writer.finish())
            .map_err(|error| failed(error.to_string()))?;
        write(path, &bytes)
    }

    fn texels(&self) -> impl Iterator<Item = &[u8; 4]> {
        self.pixels.as_chunks::<4>().0.iter()
    }
}

/// Writes `data` to `path` whole or not at all, because it can replace the only copy.
///
/// # Errors
///
/// - `pixel.write`: it can't be written.
pub(crate) fn write(path: &Path, data: &[u8]) -> Result<(), Failure> {
    gg_core::files::write_whole(path, data).map_err(|error| unwritten(path, &error))
}

/// Fails as [`write()`] does if `path` is a file that's read only, or no file.
fn writable(path: &Path) -> Result<(), Failure> {
    let found = gg_core::files::destination(path).map(drop);
    found.map_err(|error| unwritten(path, &error))
}

fn unwritten(path: &Path, error: &std::io::Error) -> Failure {
    let message = format!("{}: can't be written: {error}", path.display());
    Failure::new(codes::PIXEL_WRITE, message)
}

/// Sets every alpha to 255 at or above `cut`, else 0.
pub fn harden(picture: &mut Picture, cut: u8) {
    for texel in picture.pixels.as_chunks_mut::<4>().0.iter_mut() {
        texel[3] = if texel[3] >= cut { 255 } else { 0 };
    }
}

/// Gives `picture` the alpha of `from`, a picture of its size, such as a sheet's color map.
///
/// # Panics
///
/// - Their sizes differ.
pub fn take_alpha(picture: &mut Picture, from: &Picture) {
    assert_eq!(
        picture.size, from.size,
        "an alpha comes from a picture of its size"
    );
    for (texel, from) in picture
        .pixels
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(from.texels())
    {
        texel[3] = from[3];
    }
}

/// Sets each opaque pixel beside a clear one, across or down, to `color`. Returns how many it set.
///
/// The line lies inside the silhouette, so the shape keeps its size. Beyond a picture's edge
/// counts as neither: a ground piece that fills its cell gets no line there, where its neighbour
/// goes on.
pub fn outline(picture: &mut Picture, color: [u8; 3]) -> usize {
    let [width, height] = picture.size.map(|side| side as usize);
    let clear = |x: usize, y: usize| picture.pixels[(y * width + x) * 4 + 3] == 0;
    let mut edge = Vec::new();
    for y in 0..height {
        for x in 0..width {
            if clear(x, y) {
                continue;
            }
            let beside = (x > 0 && clear(x - 1, y))
                || (x + 1 < width && clear(x + 1, y))
                || (y > 0 && clear(x, y - 1))
                || (y + 1 < height && clear(x, y + 1));
            if beside {
                edge.push(y * width + x);
            }
        }
    }
    for &at in &edge {
        picture.pixels[at * 4..at * 4 + 3].copy_from_slice(&color);
    }
    edge.len()
}

/// A set of sRGB colors, matched in OKLab.
#[derive(Clone, Debug, PartialEq)]
pub struct Palette {
    colors: Vec<[u8; 3]>,
    lab: Vec<[f32; 3]>,
}

impl Palette {
    /// A palette of `colors`, in their order, without repeats.
    pub fn new(colors: &[[u8; 3]]) -> Self {
        let mut kept: Vec<[u8; 3]> = Vec::new();
        for color in colors {
            if !kept.contains(color) {
                kept.push(*color);
            }
        }
        let lab = kept.iter().map(|&color| oklab(color)).collect();
        Self { colors: kept, lab }
    }

    /// The `count` colors that best stand for the opaque pixels of `pictures`, or all their colors
    /// when they have no more.
    ///
    /// Colors gather first into buckets of 5 bits a channel, each at its pixels' mean in OKLab.
    /// Median cut then splits the box of most squared error at its weighted median along its
    /// widest axis until there are `count`, and two rounds of k-means move each color to the mean
    /// of what it stands for.
    pub fn fit(pictures: &[&Picture], count: usize) -> Self {
        let mut counts: BTreeMap<[u8; 3], f64> = BTreeMap::new();
        for picture in pictures {
            for texel in picture.texels().filter(|texel| texel[3] > 0) {
                *counts.entry([texel[0], texel[1], texel[2]]).or_default() += 1.0;
            }
        }
        if counts.len() <= count {
            let colors: Vec<[u8; 3]> = counts.into_keys().collect();
            return Self::new(&colors);
        }
        // Each bucket's weight and its colors' summed OKLab.
        let mut buckets: BTreeMap<[u8; 3], (f64, [f64; 3])> = BTreeMap::new();
        for (color, weight) in counts {
            let lab = oklab(color).map(f64::from);
            let bucket = buckets
                .entry(color.map(|channel| channel >> 3))
                .or_default();
            bucket.0 += weight;
            for (sum, lab) in bucket.1.iter_mut().zip(lab) {
                *sum += lab * weight;
            }
        }
        let points: Vec<([f64; 3], f64)> = (buckets.into_values())
            .map(|(weight, sum)| (sum.map(|value| value / weight), weight))
            .collect();
        let centres = median_cut(&points, count, 2);
        let colors: Vec<[u8; 3]> = centres
            .iter()
            .map(|centre| srgb8(centre.map(|value| value as f32)))
            .collect();
        Self::new(&colors)
    }

    /// Its colors.
    pub fn colors(&self) -> &[[u8; 3]] {
        &self.colors
    }

    /// Its colors as `#rrggbb`.
    pub fn hex(&self) -> Vec<String> {
        (self.colors.iter())
            .map(|[r, g, b]| format!("#{r:02x}{g:02x}{b:02x}"))
            .collect()
    }

    /// The color of it nearest `color` in OKLab.
    ///
    /// # Panics
    ///
    /// - It's empty.
    pub fn nearest(&self, color: [u8; 3]) -> [u8; 3] {
        let lab = oklab(color);
        let distance = |other: &[f32; 3]| {
            (0..3)
                .map(|axis| squared(lab[axis] - other[axis]))
                .sum::<f32>()
        };
        let (at, _) = (self.lab.iter().enumerate())
            .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
            .expect("a palette has colors");
        self.colors[at]
    }

    /// Sets each opaque pixel of `picture` to its nearest color.
    pub fn apply(&self, picture: &mut Picture) {
        let mut found: HashMap<[u8; 3], [u8; 3]> = HashMap::new();
        for texel in picture.pixels.as_chunks_mut::<4>().0.iter_mut() {
            if texel[3] == 0 {
                continue;
            }
            let color = [texel[0], texel[1], texel[2]];
            let near = *found.entry(color).or_insert_with(|| self.nearest(color));
            texel[..3].copy_from_slice(&near);
        }
    }
}

/// Cuts the directions of the opaque pixels of `normals`, normal maps, to the `count` that best
/// stand for them all, and returns those, unit vectors.
///
/// A normal map's texel is a direction from -1 to 1 a channel, as `(n + 1) / 2` of 255. The
/// directions are cut as a palette is fitted, by median cut then k-means, without OKLab.
pub fn posterize_normals(normals: &mut [&mut Picture], count: usize) -> Vec<[f32; 3]> {
    let mut counts: BTreeMap<[u8; 3], f64> = BTreeMap::new();
    for picture in normals.iter() {
        for texel in picture.texels().filter(|texel| texel[3] > 0) {
            *counts.entry([texel[0], texel[1], texel[2]]).or_default() += 1.0;
        }
    }
    if counts.is_empty() || count == 0 {
        return Vec::new();
    }
    let decode = |texel: [u8; 3]| unit(texel.map(|value| f64::from(value) / 127.5 - 1.0));
    let points: Vec<([f64; 3], f64)> = (counts.iter())
        .map(|(&texel, &weight)| (decode(texel), weight))
        .collect();
    let centres: Vec<[f64; 3]> = (median_cut(&points, count, 3).into_iter())
        .map(unit)
        .collect();
    let encoded: Vec<[u8; 3]> = (centres.iter())
        .map(|centre| centre.map(|value| ((value + 1.0) * 127.5).round().clamp(0.0, 255.0) as u8))
        .collect();
    let table: HashMap<[u8; 3], [u8; 3]> = (counts.keys())
        .map(|&texel| (texel, encoded[nearest(&centres, decode(texel))]))
        .collect();
    for picture in normals.iter_mut() {
        for texel in picture.pixels.as_chunks_mut::<4>().0.iter_mut() {
            if texel[3] > 0 {
                let cut = table[&[texel[0], texel[1], texel[2]]];
                texel[..3].copy_from_slice(&cut);
            }
        }
    }
    centres
        .iter()
        .map(|centre| centre.map(|value| value as f32))
        .collect()
}

/// Reads `#rrggbb` as a color.
///
/// # Errors
///
/// - `pixel.color`: it isn't `#` and six hex digits.
pub fn color(text: &str) -> Result<[u8; 3], Failure> {
    let bad = || {
        let message = format!("a color is `#` and six hex digits, as `#16111a`, not `{text}`");
        Failure::new(codes::PIXEL_COLOR, message)
    };
    let digits = text
        .strip_prefix('#')
        .filter(|digits| digits.len() == 6 && digits.bytes().all(|b| b.is_ascii_hexdigit()));
    let digits = digits.ok_or_else(bad)?;
    let channel = |at: usize| u8::from_str_radix(&digits[at..at + 2], 16).map_err(|_| bad());
    Ok([channel(0)?, channel(2)?, channel(4)?])
}

/// `count` centres standing for weighted `points`: median cut, then `refine` rounds of k-means.
///
/// Fewer come back only when the points can't be split further.
fn median_cut(points: &[([f64; 3], f64)], count: usize, refine: u32) -> Vec<[f64; 3]> {
    struct Box {
        points: Vec<([f64; 3], f64)>,
        weight: f64,
        mean: [f64; 3],
        /// Squared error along each axis, weighted.
        spread: [f64; 3],
    }
    let boxed = |points: Vec<([f64; 3], f64)>| {
        let weight: f64 = points.iter().map(|point| point.1).sum();
        let mut mean = [0.0; 3];
        for (point, w) in &points {
            for axis in 0..3 {
                mean[axis] += point[axis] * w / weight;
            }
        }
        let mut spread = [0.0; 3];
        for (point, w) in &points {
            for axis in 0..3 {
                spread[axis] += w * squared(point[axis] - mean[axis]);
            }
        }
        Box {
            points,
            weight,
            mean,
            spread,
        }
    };
    let mut boxes = vec![boxed(points.to_vec())];
    while boxes.len() < count {
        let error = |b: &Box| {
            if b.points.len() > 1 {
                b.spread.iter().sum()
            } else {
                -1.0
            }
        };
        let (at, widest) = (boxes.iter().enumerate())
            .max_by(|(_, a), (_, b)| error(a).total_cmp(&error(b)))
            .expect("a box at least");
        if widest.points.len() < 2 {
            break;
        }
        let split = boxes.swap_remove(at);
        let axis = (0..3)
            .max_by(|&a, &b| split.spread[a].total_cmp(&split.spread[b]))
            .expect("three axes");
        let mut sorted = split.points;
        sorted.sort_by(|a, b| a.0[axis].total_cmp(&b.0[axis]));
        let mut so_far = 0.0;
        let mut cut = sorted.len() - 1;
        for (at, point) in sorted.iter().enumerate() {
            so_far += point.1;
            if so_far >= split.weight / 2.0 {
                cut = (at + 1).clamp(1, sorted.len() - 1);
                break;
            }
        }
        let upper = sorted.split_off(cut);
        boxes.insert(at.min(boxes.len()), boxed(sorted));
        boxes.push(boxed(upper));
    }
    let mut centres: Vec<[f64; 3]> = boxes.iter().map(|b| b.mean).collect();
    for _ in 0..refine {
        let mut sums = vec![(0.0, [0.0; 3]); centres.len()];
        for (point, weight) in points {
            let sum = &mut sums[nearest(&centres, *point)];
            sum.0 += weight;
            for (sum, point) in sum.1.iter_mut().zip(point) {
                *sum += point * weight;
            }
        }
        for (centre, (weight, sum)) in centres.iter_mut().zip(sums) {
            if weight > 0.0 {
                *centre = sum.map(|value| value / weight);
            }
        }
    }
    centres
}

fn nearest(centres: &[[f64; 3]], point: [f64; 3]) -> usize {
    let distance = |centre: &[f64; 3]| {
        (0..3)
            .map(|axis| squared(point[axis] - centre[axis]))
            .sum::<f64>()
    };
    (centres.iter().enumerate())
        .min_by(|(_, a), (_, b)| distance(a).total_cmp(&distance(b)))
        .map_or(0, |(at, _)| at)
}

fn unit(vector: [f64; 3]) -> [f64; 3] {
    let length = vector.iter().map(|value| value * value).sum::<f64>().sqrt();
    if length > 0.0 {
        vector.map(|value| value / length)
    } else {
        [0.0, 0.0, 1.0]
    }
}

/// An sRGB color in OKLab (Björn Ottosson's, 2020): lightness from 0 to 1, then two axes of hue
/// and chroma.
pub fn oklab(color: [u8; 3]) -> [f32; 3] {
    let [r, g, b] = color.map(|channel| srgb_to_linear(f32::from(channel) / 255.0));
    let l = libm::cbrtf(0.412_221_46 * r + 0.536_332_55 * g + 0.051_445_995 * b);
    let m = libm::cbrtf(0.211_903_5 * r + 0.680_699_5 * g + 0.107_396_96 * b);
    let s = libm::cbrtf(0.088_302_46 * r + 0.281_718_85 * g + 0.629_978_7 * b);
    [
        0.210_454_26 * l + 0.793_617_8 * m - 0.004_072_047 * s,
        1.977_998_5 * l - 2.428_592_2 * m + 0.450_593_7 * s,
        0.025_904_037 * l + 0.782_771_77 * m - 0.808_675_77 * s,
    ]
}

/// An OKLab color as sRGB, each channel clamped to what sRGB holds.
pub fn srgb8(lab: [f32; 3]) -> [u8; 3] {
    let [lightness, a, b] = lab;
    let l = cubed(lightness + 0.396_337_78 * a + 0.215_803_76 * b);
    let m = cubed(lightness - 0.105_561_346 * a - 0.063_854_17 * b);
    let s = cubed(lightness - 0.089_484_18 * a - 1.291_485_5 * b);
    let rgb = [
        4.076_741_7 * l - 3.307_711_6 * m + 0.230_969_94 * s,
        -1.268_438 * l + 2.609_757_4 * m - 0.341_319_38 * s,
        -0.004_196_086_3 * l - 0.703_418_6 * m + 1.707_614_7 * s,
    ];
    rgb.map(|value| (linear_to_srgb(value.clamp(0.0, 1.0)) * 255.0).round() as u8)
}

fn squared<T: std::ops::Mul<Output = T> + Copy>(value: T) -> T {
    value * value
}

fn cubed(value: f32) -> f32 {
    value * value * value
}

/// Makes `path`'s ID file say `exact`, keeping its ID and its other settings, those this engine
/// doesn't know too, or writes one with a fresh ID. Returns whether it wrote.
///
/// # Errors
///
/// - `asset.bad_meta`: the ID file there doesn't read.
/// - `pixel.write`: it can't be written.
pub fn keep_exact(path: &Path) -> Result<bool, Failure> {
    match exact(path)? {
        Some(text) => write(&Meta::path(path), text.as_bytes()).map(|()| true),
        None => Ok(false),
    }
}

/// What [`keep_exact`] writes as `path`'s ID file, or `None` if it says `exact` already.
fn exact(path: &Path) -> Result<Option<String>, Failure> {
    let file = Meta::path(path);
    let meta = match fs::read_to_string(&file) {
        Ok(text) => {
            let meta = Meta::parse(&text).map_err(|failure| {
                Failure::new(
                    failure.code,
                    format!("{}: {}", file.display(), failure.message),
                )
            })?;
            if meta.exact {
                return Ok(None);
            }
            Meta {
                exact: true,
                ..meta
            }
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Meta {
            exact: true,
            ..Meta::new(AssetId::draw())
        },
        Err(error) => {
            let message = format!("{}: can't be read: {error}", file.display());
            return Err(Failure::new(gg_api::codes::ASSET_BAD_META, message));
        }
    };
    Ok(Some(meta.text()))
}

/// Which passes to run, as a recipe's `pixel` stage and `gg art pixel` give them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Passes {
    /// The alpha at or above which a pixel is opaque, every other pixel clear; `None` leaves alpha
    /// as it is. Default 128.
    #[serde(default = "half")]
    pub alpha: Option<u8>,
    /// How many colors the palette fitted to the color pictures holds; `None` leaves colors.
    #[serde(default)]
    pub colors: Option<u32>,
    /// The outline's color, `#rrggbb`; `None` draws none.
    #[serde(default)]
    pub outline: Option<String>,
    /// How many directions a sheet's normals are cut to; `None` leaves them.
    #[serde(default)]
    pub normals: Option<u32>,
    /// Whether each picture's ID file says `exact`, so packages keep it as it is. Default `true`.
    #[serde(default = "yes")]
    pub exact: bool,
}

impl Default for Passes {
    fn default() -> Self {
        Self {
            alpha: half(),
            colors: None,
            outline: None,
            normals: None,
            exact: true,
        }
    }
}

fn half() -> Option<u8> {
    Some(128)
}

fn yes() -> bool {
    true
}

impl Passes {
    /// Checks its numbers.
    ///
    /// # Errors
    ///
    /// - `pixel.bad`: an alpha of 0, or colors or normals of 0 or over 256.
    /// - `pixel.color`: an outline that isn't a color.
    pub fn check(&self) -> Result<(), Failure> {
        let bad = |message: String| Err(Failure::new(codes::PIXEL_BAD, message));
        if self.alpha == Some(0) {
            return bad(
                "an alpha of 0 makes every pixel opaque: give 1 to 255, or none".to_owned(),
            );
        }
        for (name, count) in [("colors", self.colors), ("normals", self.normals)] {
            if let Some(count) = count
                && !(1..=256).contains(&count)
            {
                return bad(format!("{name} is 1 to 256, not {count}"));
            }
        }
        if let Some(outline) = &self.outline {
            color(outline)?;
        }
        Ok(())
    }
}

/// What [`apply`] did.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct Applied {
    /// The pictures written, then their ID files when `passes.exact`.
    pub written: Vec<PathBuf>,
    /// The palette fitted, as `#rrggbb`, if colors were cut.
    pub palette: Vec<String>,
    /// The directions normals were cut to, if they were.
    pub normals: Vec<[f32; 3]>,
    /// Pixels the outline set.
    pub outlined: usize,
}

/// Runs `passes` over the sheets at `sheet`, a path without its extension as the baker writes
/// them, if given, and over `pictures`, each taken as colors.
///
/// - A sheet's color map takes hard alpha, the palette and the outline. Its normal and surface
///   maps take its color map's alpha, so the maps agree, and its normals are cut. Its shadow, glow
///   and tint maps take hard alpha of their own.
/// - A sheet of hard alpha is pixel art: its description says `crisp`.
/// - One palette is fitted to the sheet's color map and `pictures` together.
/// - A [trimmed](trim) sheet is passed over as its even grid, then trimmed again.
///
/// A file that doesn't read, or that is read only, fails it before any is written.
///
/// # Errors
///
/// - As [`Passes::check`] fails.
/// - `pixel.no_sheet`: the sheet's description `<sheet>.sheet` doesn't read.
/// - `pixel.size`: a sheet's map isn't the size of its color map.
/// - As reading and writing pictures and their ID files fail.
pub fn apply(
    passes: &Passes,
    sheet: Option<&Path>,
    pictures: &[PathBuf],
) -> Result<Applied, Failure> {
    passed(passes, sheet, pictures)?.save()
}

/// What [`apply`] has made, to write.
struct Passed {
    pictures: Vec<(PathBuf, Picture)>,
    /// The sheet's description, if it changes, and where it goes.
    described: Option<(PathBuf, Sheet)>,
    exact: bool,
    applied: Applied,
}

/// Runs the passes of [`apply`], which can take seconds, and writes nothing.
fn passed(passes: &Passes, sheet: Option<&Path>, pictures: &[PathBuf]) -> Result<Passed, Failure> {
    passes.check()?;
    // Each picture: where it goes, and what it is.
    let mut colors: Vec<(PathBuf, Picture)> = Vec::new();
    let mut shared: Vec<(PathBuf, Picture)> = Vec::new();
    let mut own: Vec<(PathBuf, Picture)> = Vec::new();
    let mut normals = None;
    let mut described = None;
    if let Some(sheet) = sheet {
        let description = sheet.with_added_extension(Sheet::EXTENSION);
        let read = Sheet::read(&description).map_err(|failure| {
            let message = format!("{}: {}", description.display(), failure.message);
            Failure::new(codes::PIXEL_NO_SHEET, message)
        })?;
        if passes.alpha.is_some() && !read.crisp {
            let crisp = Sheet {
                crisp: true,
                // It's spread by when this is written.
                packed: None,
                ..read.clone()
            };
            described = Some((description, crisp));
        }
        let map = |name: &str| {
            if name == "color" {
                sheet.with_added_extension("png")
            } else {
                sheet.with_added_extension(format!("{name}.png"))
            }
        };
        let color = map("color");
        let color_picture = Picture::read(&color)?;
        for name in read.maps.iter().filter(|name| *name != "color") {
            let path = map(name);
            let picture = Picture::read(&path)?;
            if picture.size != color_picture.size {
                let message = format!(
                    "{} is {:?}, not its color map's {:?}",
                    path.display(),
                    picture.size,
                    color_picture.size
                );
                return Err(Failure::new(codes::PIXEL_SIZE, message));
            }
            match &**name {
                "normal" => {
                    normals = Some(shared.len());
                    shared.push((path, picture));
                }
                "surface" => shared.push((path, picture)),
                _ => own.push((path, picture)),
            }
        }
        colors.push((color, color_picture));
    }
    for path in pictures {
        colors.push((path.clone(), Picture::read(path)?));
    }
    let mut applied = Applied::default();
    if let Some(cut) = passes.alpha {
        for (_, picture) in colors.iter_mut().chain(&mut own) {
            harden(picture, cut);
        }
    }
    if sheet.is_some() {
        let alpha = colors[0].1.clone();
        for (_, picture) in &mut shared {
            take_alpha(picture, &alpha);
        }
    }
    if let Some(count) = passes.colors {
        let fitted: Vec<&Picture> = colors.iter().map(|(_, picture)| picture).collect();
        let palette = Palette::fit(&fitted, count as usize);
        for (_, picture) in &mut colors {
            palette.apply(picture);
        }
        applied.palette = palette.hex();
    }
    if let Some(outline_color) = &passes.outline {
        let outline_color = color(outline_color)?;
        for (_, picture) in &mut colors {
            applied.outlined += outline(picture, outline_color);
        }
    }
    if let (Some(count), Some(at)) = (passes.normals, normals) {
        applied.normals = posterize_normals(&mut [&mut shared[at].1], count as usize);
    }
    colors.extend(shared);
    colors.extend(own);
    Ok(Passed {
        pictures: colors,
        described,
        exact: passes.exact,
        applied,
    })
}

impl Passed {
    fn save(self) -> Result<Applied, Failure> {
        let mut applied = self.applied;
        for (path, _) in &self.pictures {
            writable(path)?;
            for file in trim::files(path)? {
                writable(&file)?;
            }
            if self.exact && exact(path)?.is_some() {
                writable(&Meta::path(path))?;
            }
        }
        if let Some((path, _)) = &self.described {
            writable(path)?;
        }
        let mut spread = Vec::new();
        let mut save = || {
            for (path, _) in &self.pictures {
                spread.extend(trim::spread(path)?);
            }
            for (path, picture) in &self.pictures {
                picture.write(path)?;
            }
            if let Some((path, sheet)) = &self.described {
                write(path, sheet.text().as_bytes())?;
            }
            // Read again, as a running game may have just given a picture its ID.
            for (path, _) in self.pictures.iter().filter(|_| self.exact) {
                keep_exact(path)?;
            }
            Ok(())
        };
        let saved = save();
        // One left even would differ from what its recipe wrote.
        let trimmed = spread
            .iter()
            .try_for_each(|sheet| trim::trim(sheet).map(drop));
        saved.and(trimmed)?;
        let paths: Vec<PathBuf> = self.pictures.into_iter().map(|(path, _)| path).collect();
        let ids: Vec<PathBuf> = match self.exact {
            true => paths.iter().map(|path| Meta::path(path)).collect(),
            false => Vec::new(),
        };
        applied.written = paths;
        applied.written.extend(self.described.map(|(path, _)| path));
        applied.written.extend(ids);
        Ok(applied)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(size: [u32; 2], texels: &[[u8; 4]]) -> Picture {
        Picture {
            size,
            pixels: texels.concat(),
        }
    }

    #[test]
    fn oklab_goes_there_and_back() {
        for color in [
            [0, 0, 0],
            [255, 255, 255],
            [201, 41, 91],
            [22, 17, 26],
            [12, 240, 7],
        ] {
            assert_eq!(srgb8(oklab(color)), color, "{color:?}");
        }
        let [white, _, _] = oklab([255, 255, 255]);
        assert!((white - 1.0).abs() < 1e-3);
    }

    #[test]
    fn hard_alpha_cuts_at_its_level() {
        let mut soft = picture(
            [4, 1],
            &[[9, 9, 9, 0], [9, 9, 9, 127], [9, 9, 9, 128], [9, 9, 9, 255]],
        );
        harden(&mut soft, 128);
        let alphas: Vec<u8> = soft.texels().map(|texel| texel[3]).collect();
        assert_eq!(alphas, [0, 0, 255, 255]);
    }

    /// A 4x4 square inside a 6x6 picture: its 12 edge pixels take the line, its middle 4 don't.
    #[test]
    fn an_outline_lies_inside_the_silhouette() {
        let (clear, red) = ([0, 0, 0, 0], [200, 30, 30, 255]);
        let texels: Vec<[u8; 4]> = (0..36)
            .map(|at| {
                let (x, y) = (at % 6, at / 6);
                if (1..5).contains(&x) && (1..5).contains(&y) {
                    red
                } else {
                    clear
                }
            })
            .collect();
        let mut square = picture([6, 6], &texels);
        assert_eq!(outline(&mut square, [1, 2, 3]), 12);
        let at = |x: usize, y: usize| &square.pixels[(y * 6 + x) * 4..(y * 6 + x) * 4 + 4];
        assert_eq!(at(1, 1), [1, 2, 3, 255]);
        assert_eq!(at(2, 2), red);
        assert_eq!(at(0, 0), clear);
        // A picture filled to its edges has no silhouette.
        let mut full = picture([3, 3], &[red; 9]);
        assert_eq!(outline(&mut full, [1, 2, 3]), 0);
    }

    /// Two clusters of reds and blues fit to two colors, one of each, and every pixel takes its
    /// cluster's; a clear pixel is left alone.
    #[test]
    fn a_palette_stands_for_its_pictures() {
        let texels = [
            [200, 20, 20, 255],
            [210, 25, 15, 255],
            [190, 30, 25, 255],
            [20, 30, 200, 255],
            [25, 20, 210, 255],
            [99, 99, 99, 0],
        ];
        let mut both = picture([6, 1], &texels);
        let palette = Palette::fit(&[&both], 2);
        assert_eq!(palette.colors().len(), 2);
        palette.apply(&mut both);
        let colors: Vec<&[u8]> = both.texels().map(|texel| &texel[..3]).collect();
        assert_eq!(colors[0], colors[1]);
        assert_eq!(colors[1], colors[2]);
        assert_eq!(colors[3], colors[4]);
        assert_ne!(colors[0], colors[3]);
        assert!(colors[0][0] > 150 && colors[3][2] > 150, "{colors:?}");
        assert_eq!(colors[5], [99, 99, 99]);
        // Fewer colors than asked for are kept as they are.
        let few = Palette::fit(&[&both], 16);
        assert_eq!(few.colors().len(), 2);
        assert_eq!(
            Palette::fit(&[&both], 2),
            Palette::fit(&[&both], 2),
            "deterministic"
        );
    }

    /// Normals spread round a hemisphere cut to 6 directions: 6 texel colors remain, each a unit
    /// vector.
    #[test]
    fn normals_cut_to_a_few_directions() {
        let texels: Vec<[u8; 4]> = (0..64)
            .map(|at| {
                let (u, v) = (
                    f64::from(at % 8) / 7.0 * 2.0 - 1.0,
                    f64::from(at / 8) / 7.0 * 2.0 - 1.0,
                );
                let n = unit([u * 0.7, v * 0.7, 1.0]);
                let [x, y, z] = n.map(|value| ((value + 1.0) * 127.5).round() as u8);
                [x, y, z, 255]
            })
            .collect();
        let mut normals = picture([8, 8], &texels);
        let directions = posterize_normals(&mut [&mut normals], 6);
        assert_eq!(directions.len(), 6);
        for direction in &directions {
            let length: f32 = direction
                .iter()
                .map(|value| value * value)
                .sum::<f32>()
                .sqrt();
            assert!((length - 1.0).abs() < 1e-4);
        }
        let mut kinds: Vec<&[u8]> = normals.texels().map(|texel| &texel[..3]).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!(kinds.len(), 6);
    }

    #[test]
    fn colors_read_as_hex() {
        assert_eq!(color("#16111a"), Ok([0x16, 0x11, 0x1a]));
        for wrong in ["16111a", "#16111", "#16111g", "#日本語", "#🦀ab", "#+a+b+c"] {
            assert_eq!(
                color(wrong).expect_err(wrong).code,
                codes::PIXEL_COLOR.as_str(),
                "{wrong}"
            );
        }
    }

    /// A sheet of one 4x2 cell: its normal and surface maps take the color map's hard alpha, its
    /// shadow map hardens its own, and its normals are cut.
    #[test]
    fn a_sheets_maps_pass_together() {
        let dir = std::env::temp_dir().join(format!("gg-art-sheet-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a folder");
        let sheet = dir.join("rock");
        let description = Sheet {
            look: Some("oblique".into()),
            models: vec!["rock".into()],
            maps: ["color", "normal", "surface", "shadow"]
                .map(String::from)
                .to_vec(),
            size: [4, 2],
            cell: [4, 2],
            gutter: 0,
            columns: 1,
            directions: 1,
            front: Sheet::AS_MADE,
            tile: None,
            pixels_per_metre: 64.0,
            y_scale: 1.0,
            span: 1.0,
            pivot: [0.0, 0.0],
            camera: [0.0, 0.0, 0.0, 1.0],
            glow: 0.0,
            relief: None,
            repeats: None,
            crisp: false,
            clips: Vec::new(),
            packed: None,
        };
        fs::write(sheet.with_added_extension("sheet"), description.text()).expect("written");
        let alphas = [0, 100, 200, 255, 255, 255, 30, 0];
        let color: Vec<[u8; 4]> = alphas.iter().map(|&a| [120, 80, 40, a]).collect();
        let normal: Vec<[u8; 4]> = (0..8)
            .map(|at| [100 + at as u8 * 10, 128, 220, 255])
            .collect();
        let shadow: Vec<[u8; 4]> = alphas.iter().map(|&a| [0, 0, 0, 255 - a]).collect();
        for (name, texels) in [
            ("png", &color),
            ("normal.png", &normal),
            ("surface.png", &normal),
            ("shadow.png", &shadow),
        ] {
            picture([4, 2], texels)
                .write(&sheet.with_added_extension(name))
                .expect("a map");
        }
        let passes = Passes {
            normals: Some(2),
            ..Passes::default()
        };
        let applied = apply(&passes, Some(&sheet), &[]).expect("passed");
        assert_eq!(applied.normals.len(), 2);
        assert_eq!(
            applied.written.len(),
            9,
            "four maps, their ID files and the description"
        );
        let described = Sheet::read(&sheet.with_added_extension("sheet")).expect("reads");
        assert!(described.crisp, "hard alpha is pixel art's");
        let read = |name: &str| Picture::read(&sheet.with_added_extension(name)).expect("reads");
        let hard: Vec<u8> = alphas
            .iter()
            .map(|&a| if a >= 128 { 255 } else { 0 })
            .collect();
        for name in ["png", "normal.png", "surface.png"] {
            let got: Vec<u8> = read(name).texels().map(|texel| texel[3]).collect();
            assert_eq!(got, hard, "{name}");
        }
        let shadow: Vec<u8> = read("shadow.png").texels().map(|texel| texel[3]).collect();
        let inverse: Vec<u8> = alphas
            .iter()
            .map(|&a| if 255 - a >= 128 { 255 } else { 0 })
            .collect();
        assert_eq!(shadow, inverse);
        let mut cut: Vec<Vec<u8>> = (read("normal.png").texels())
            .filter(|texel| texel[3] > 0)
            .map(|texel| texel[..3].to_vec())
            .collect();
        cut.sort();
        cut.dedup();
        assert!(cut.len() <= 2, "{cut:?}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pictures_and_id_files_round_trip() {
        let dir = std::env::temp_dir().join(format!("gg-art-pixel-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a folder");
        let path = dir.join("a.png");
        let made = picture([2, 1], &[[1, 2, 3, 4], [250, 251, 252, 253]]);
        made.write(&path).expect("written");
        assert_eq!(Picture::read(&path), Ok(made));
        assert_eq!(keep_exact(&path), Ok(true));
        let meta = gg_api::asset::Meta::read(&gg_api::asset::Meta::path(&path)).expect("reads");
        assert!(meta.exact);
        assert_eq!(keep_exact(&path), Ok(false), "already exact");
        let kept = gg_api::asset::Meta::read(&gg_api::asset::Meta::path(&path)).expect("reads");
        assert_eq!(kept.id, meta.id);
        // An ID file a newer engine wrote keeps its ID and the settings this engine doesn't know.
        let newer = format!("(id: \"{}\", mipmaps: false)", meta.id);
        fs::write(gg_api::asset::Meta::path(&path), newer).expect("written");
        assert_eq!(keep_exact(&path), Ok(true));
        let kept = gg_api::asset::Meta::read(&gg_api::asset::Meta::path(&path)).expect("reads");
        let mipmaps = vec![("mipmaps".to_owned(), "false".to_owned())];
        assert_eq!(
            (kept.id, kept.exact, kept.unknown),
            (meta.id, true, mipmaps)
        );
        let _ = fs::remove_dir_all(&dir);
    }

    /// A picture that can't be written, and passes that fail, leave the pictures there as they were.
    #[test]
    fn what_fails_changes_no_picture() {
        let dir = std::env::temp_dir().join(format!("gg-art-whole-{}", std::process::id()));
        fs::create_dir_all(&dir).expect("a folder");
        let paths = ["a.png", "b.png"].map(|name| dir.join(name));
        for path in &paths {
            let soft = picture([2, 1], &[[1, 2, 3, 40], [250, 251, 252, 200]]);
            soft.write(path).expect("written");
        }
        let bytes = || paths.each_ref().map(|path| fs::read(path).expect("there"));
        let was = bytes();
        // Too few pixels for its size.
        let short = picture([2, 2], &[[1, 2, 3, 4]]);
        assert_eq!(
            short.write(&paths[0]).expect_err("short").code,
            codes::PIXEL_WRITE.as_str()
        );
        assert!(bytes() == was, "the picture is cut short");
        assert_eq!(fs::read_dir(&dir).expect("listed").count(), 2);

        fs::write(Meta::path(&paths[1]), "<<<<<<< ours").expect("a merge's conflict");
        let failure = apply(&Passes::default(), None, &paths).expect_err("no ID to keep");
        assert_eq!(failure.code, gg_api::codes::ASSET_BAD_META.as_str());
        assert!(bytes() == was, "the pictures have changed");
        fs::remove_file(Meta::path(&paths[1])).expect("removed");

        let kept = fs::metadata(&paths[1]).expect("there").permissions();
        let mut locked = kept.clone();
        locked.set_readonly(true);
        fs::set_permissions(&paths[1], locked).expect("locked");
        let failure = apply(&Passes::default(), None, &paths).expect_err("it's read only");
        assert_eq!(failure.code, codes::PIXEL_WRITE.as_str());
        assert!(bytes() == was, "the pictures have changed");
        fs::set_permissions(&paths[1], kept).expect("unlocked");

        // A running game gives a picture its ID while the passes run.
        let made = passed(&Passes::default(), None, &paths).expect("passed");
        let id = AssetId::draw();
        fs::write(Meta::path(&paths[0]), Meta::new(id).text()).expect("written");
        made.save().expect("saved");
        let meta = Meta::read(&Meta::path(&paths[0])).expect("reads");
        assert_eq!((meta.id, meta.exact), (id, true));
        let _ = fs::remove_dir_all(&dir);
    }

    /// Rebuilding an unchanged target keeps its `.meta` files in `written` and produces the exact
    /// same `.stamp` on the second run.
    #[test]
    fn rebuilding_an_unchanged_target_keeps_its_stamp_identical() {
        let dir = std::env::temp_dir().join(format!("gg-art-pixel-stamp-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("art")).expect("an art folder");
        fs::create_dir_all(dir.join("icons")).expect("an icons folder");
        let place = crate::recipe::Place {
            assets: dir.clone(),
            project: dir.clone(),
            engine: None,
        };
        let icon = dir.join("icons/potion.png");
        let source = picture(
            [4, 4],
            &[
                [0, 0, 0, 0],
                [210, 40, 50, 220],
                [205, 45, 55, 240],
                [0, 0, 0, 0],
                [210, 40, 50, 250],
                [40, 120, 220, 255],
                [45, 115, 215, 255],
                [205, 45, 55, 250],
                [210, 40, 50, 250],
                [40, 120, 220, 255],
                [45, 115, 215, 255],
                [205, 45, 55, 250],
                [0, 0, 0, 0],
                [210, 40, 50, 220],
                [205, 45, 55, 240],
                [0, 0, 0, 0],
            ],
        );
        let passes = Passes {
            colors: Some(2),
            outline: Some("#16111a".to_owned()),
            ..Passes::default()
        };
        let build_stamp = || {
            source.write(&icon).expect("fresh stage output");
            let applied = apply(&passes, None, std::slice::from_ref(&icon)).expect("applied");
            let outputs: Vec<String> = (applied.written.iter())
                .map(|path| place.shown(path))
                .collect();
            let stamp = crate::recipe::Stamp {
                inputs: std::collections::BTreeMap::new(),
                outputs: crate::recipe::Stamp::hashes(&place, &outputs).expect("hashed"),
                found: crate::recipe::Found::default(),
            };
            stamp.write(&place, "potion").expect("stamp written");
            (
                outputs,
                fs::read_to_string(place.stamp("potion").expect("valid")).expect("stamp reads"),
            )
        };
        let (first_outputs, first_stamp) = build_stamp();
        assert_eq!(first_outputs, ["icons/potion.png", "icons/potion.png.meta"]);
        let (second_outputs, second_stamp) = build_stamp();
        assert_eq!(second_outputs, first_outputs);
        assert_eq!(second_stamp, first_stamp);
        let _ = fs::remove_dir_all(&dir);
    }
}
