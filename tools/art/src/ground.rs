//! Ground seen straight down, as `gg art view` shows it: repeated, lit from a low sun, and measured.
//!
//! What makes ground look real is how its lightness varies at each size. A photograph's varies most
//! from pixel to pixel, and smooth noise most in clouds, which the eye finds again in every repeat.

use std::path::{Path, PathBuf};

use gg_api::{Failure, Sheet};
use gg_core::math::{linear_to_srgb, srgb_to_linear, to_degrees, to_radians};
use serde::Serialize;

use crate::canvas::{Canvas, GREY, Rect, WIDTH, shown};
use crate::codes;
use crate::pixel::Picture;
use crate::view::{Finding, found};

/// What a ground measures, to the hundredth. Lightness is L*, 0 for black to 100 for white.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Ground {
    pub name: String,
    /// How much its lightness varies at each size in pixels, 2 first: what's lost of its standard
    /// deviation as each 2×2 pixels become one.
    pub contrast: Vec<(u32, f64)>,
    /// How far its normals tilt in degrees: their mean, and what the steepest 5% pass. `None`
    /// without a normal map.
    pub tilt: Option<[f64; 2]>,
    /// Its mean roughness, 0 to 1. `None` without a surface map.
    pub rough: Option<f64>,
    /// How unlike its lightness is from place to place, over 8 × 8 of them: what shows its repeat.
    pub repeat: f64,
}

fn hundredth(of: f32) -> f64 {
    (f64::from(of) * 100.0).round() / 100.0
}

/// The least contrast at 2, 4 and 8 pixels, their mean, that looks like a surface. Photographed
/// ground has 2.9 to 4.7, smooth noise 0.4.
const FINE: f64 = 1.0;
/// The most a ground's 8 × 8 places vary before the eye finds the same one in each repeat.
const EVEN: f64 = 0.7;
/// The least the steepest 5% of normals tilt, in degrees, for a low sun to show any relief.
const RELIEF: f64 = 12.0;
/// The pixels a metre from which ground is a scene's texture, seen close. Under it, it's a sprite,
/// which may be as plain as its style.
pub(crate) const CLOSE: f32 = 256.0;

/// How high the sun stands, in degrees, and where from: the picture's upper left.
const SUN: f32 = 25.0;
const FROM: [f32; 2] = [
    -std::f32::consts::FRAC_1_SQRT_2,
    std::f32::consts::FRAC_1_SQRT_2,
];
/// The sky's light beside the sun's.
const SKY: f32 = 0.25;

/// Pixels between the pictures of a band.
const GAP: u32 = 12;
/// The side of each of a band's two pictures.
const SQUARE: u32 = (WIDTH - 3 * GAP) / 2;

/// Whether `sheet` is ground baked straight down, whose cells repeat.
pub(crate) fn is_ground(sheet: &Sheet) -> bool {
    let [x, y, _, _] = sheet.camera;
    let straight = x.abs() < 1e-3 && y.abs() < 1e-3;
    straight && sheet.tile.is_some() && !sheet.crisp && sheet.clips.is_empty()
}

/// The maps beside a picture that say how it takes light.
pub(crate) struct Maps {
    normal: Option<Picture>,
    surface: Option<Picture>,
}

impl Maps {
    /// Those beside the picture or sheet at `stem`, a path without an extension.
    pub(crate) fn beside(stem: &Path, size: [u32; 2]) -> Result<Self, Failure> {
        let read = |map: &str| {
            let path = PathBuf::from(format!("{}.{map}.png", stem.display()));
            if !path.is_file() {
                return Ok(None);
            }
            let picture = Picture::read(&path)?;
            if picture.size != size {
                let message = format!(
                    "{} is {}×{} pixels, not its colors' {}×{}",
                    path.display(),
                    picture.size[0],
                    picture.size[1],
                    size[0],
                    size[1]
                );
                return Err(Failure::new(codes::VIEW_BAD, message));
            }
            Ok(Some(picture))
        };
        Ok(Self {
            normal: read("normal")?,
            surface: read("surface")?,
        })
    }
}

/// A map's values over a cell, row by row.
struct Field {
    size: [usize; 2],
    values: Vec<f32>,
}

impl Field {
    fn spread(&self) -> f32 {
        let count = self.values.len().max(1) as f64;
        let mean = self.values.iter().map(|&of| f64::from(of)).sum::<f64>() / count;
        let square = |&of: &f32| (f64::from(of) - mean) * (f64::from(of) - mean);
        (self.values.iter().map(square).sum::<f64>() / count).sqrt() as f32
    }

    /// Averaged over `cells` squares, across then down.
    fn cut(&self, cells: [usize; 2]) -> Self {
        let [wide, tall] = self.size;
        let mut values = vec![0.0; cells[0] * cells[1]];
        let mut counts = vec![0.0; values.len()];
        for (at, value) in self.values.iter().enumerate() {
            let cell = [at % wide * cells[0] / wide, at / wide * cells[1] / tall];
            let to = cell[1] * cells[0] + cell[0];
            values[to] += value;
            counts[to] += 1.0;
        }
        for (value, count) in values.iter_mut().zip(counts) {
            *value /= f32::max(count, 1.0);
        }
        Self {
            size: cells,
            values,
        }
    }

    /// How much it varies at each size in pixels, 2 first.
    fn by_size(&self) -> Vec<(u32, f32)> {
        let mut sizes = Vec::new();
        let (mut size, mut across) = (self.size, 2);
        let mut spread = self.spread();
        let mut halved;
        let mut field = self;
        while size.iter().all(|&side| side >= 4) {
            size = size.map(|side| side / 2);
            halved = field.cut(size);
            let left = halved.spread();
            sizes.push((across, (spread * spread - left * left).max(0.0).sqrt()));
            (spread, across, field) = (left, across * 2, &halved);
        }
        sizes
    }
}

/// `cell` of `picture`, a value a pixel.
fn field(picture: &Picture, cell: Rect, value: impl Fn([u8; 4]) -> f32) -> Field {
    Field {
        size: [cell[2] as usize, cell[3] as usize],
        values: pixels(picture, cell).map(value).collect(),
    }
}

fn pixels(picture: &Picture, [left, top, wide, tall]: Rect) -> impl Iterator<Item = [u8; 4]> {
    (top..top + tall).flat_map(move |y| {
        let from = ((y * picture.size[0] + left) * 4) as usize;
        let row = &picture.pixels[from..from + wide as usize * 4];
        row.as_chunks::<4>().0.iter().copied()
    })
}

/// sRGB's 256 values as linear light.
fn decoded() -> [f32; 256] {
    std::array::from_fn(|at| srgb_to_linear(at as f32 / 255.0))
}

/// CIE's L* of linear light `y`.
fn lightness(y: f32) -> f32 {
    match y > 0.008_856 {
        true => 116.0 * libm::cbrtf(y) - 16.0,
        false => 903.3 * y,
    }
}

/// A normal map's pixel as a direction, up the picture and out of it.
fn normal([r, g, b, _]: [u8; 4]) -> [f32; 3] {
    let [x, y, z] = [r, g, b].map(|of| f32::from(of) / 127.5 - 1.0);
    unit([x, y, z.max(0.05)])
}

fn unit(of: [f32; 3]) -> [f32; 3] {
    let long = dot(of, of).sqrt();
    of.map(|part| part / long)
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// Measures `cell` of `picture`.
fn measure(name: &str, picture: &Picture, cell: Rect, maps: &Maps) -> Ground {
    let linear = decoded();
    let light = field(picture, cell, |pixel| {
        let [r, g, b] = shown(pixel, GREY).map(|of| linear[usize::from(of)]);
        lightness(0.2126 * r + 0.7152 * g + 0.0722 * b)
    });
    let tilt = maps.normal.as_ref().map(|normals| {
        let tilts = field(normals, cell, |pixel| {
            to_degrees(libm::acosf(normal(pixel)[2]))
        });
        let mut tilts = tilts.values;
        let mean = tilts.iter().sum::<f32>() / tilts.len().max(1) as f32;
        tilts.sort_by(f32::total_cmp);
        [mean, tilts[(tilts.len() - 1) * 95 / 100]].map(hundredth)
    });
    let rough = maps.surface.as_ref().map(|surfaces| {
        let rough = field(surfaces, cell, |[_, rough, ..]| f32::from(rough) / 255.0);
        hundredth(rough.values.iter().sum::<f32>() / rough.values.len().max(1) as f32)
    });
    Ground {
        name: name.to_owned(),
        contrast: (light.by_size().into_iter())
            .map(|(size, of)| (size, hundredth(of)))
            .collect(),
        tilt,
        rough,
        repeat: hundredth(light.cut(light.size.map(|side| side.min(8))).spread()),
    }
}

/// `cell` of `picture` under a low sun, as bright as its own colors where it's level.
fn lit(picture: &Picture, cell: Rect, maps: &Maps) -> Picture {
    let (high, level) = libm::sincosf(to_radians(SUN));
    let sun = [FROM[0] * level, FROM[1] * level, high];
    let half = unit([sun[0], sun[1], sun[2] + 1.0]);
    // What level ground takes, which shows as its own color.
    let whole = high + SKY;
    let linear = decoded();
    let mut normals = maps.normal.as_ref().map(|map| pixels(map, cell));
    let mut surfaces = maps.surface.as_ref().map(|map| pixels(map, cell));
    let mut lit = Vec::with_capacity((cell[2] * cell[3]) as usize * 4);
    for pixel in pixels(picture, cell) {
        let facing = normals.as_mut().and_then(Iterator::next).map(normal);
        let facing = facing.unwrap_or([0.0, 0.0, 1.0]);
        let surface = surfaces.as_mut().and_then(Iterator::next);
        let rough = surface.map_or(0.8, |[_, rough, ..]| f32::from(rough) / 255.0);
        let sunlit = dot(facing, sun).max(0.0);
        // GGX's highlight, seen from straight above.
        let alpha = (rough * rough).max(0.02);
        let (near, up) = (dot(facing, half), facing[2].max(0.05));
        let spread = near * near * (alpha * alpha - 1.0) + 1.0;
        let bright = alpha * alpha / (4.0 * spread * spread);
        let hidden = |of: f32| of * (1.0 - alpha / 2.0) + alpha / 2.0;
        let shine = 0.04 * bright * sunlit / (hidden(sunlit) * hidden(up)).max(1e-4);
        let taken = sunlit + SKY * (0.5 + 0.5 * facing[2]);
        for of in shown(pixel, GREY) {
            let light = (linear[usize::from(of)] * taken + shine) / whole;
            lit.push((linear_to_srgb(light.clamp(0.0, 1.0)) * 255.0).round() as u8);
        }
        lit.push(255);
    }
    Picture {
        size: [cell[2], cell[3]],
        pixels: lit,
    }
}

/// Shows `cell` of `picture`, a ground that repeats, 3 × 3 in its own colors and under a low sun,
/// then a part of one larger than that enlarged.
///
/// `close` is the pixels a metre it's drawn at, if known: only ground fine enough to be a scene's
/// texture is held to what a photograph has.
pub(crate) fn show(
    about: &str,
    (picture, cell): (&Picture, Rect),
    maps: &Maps,
    close: Option<f32>,
    canvas: &mut Canvas,
    findings: &mut Vec<Finding>,
) -> Ground {
    let ground = measure(about, picture, cell, maps);
    let sun = lit(picture, cell, maps);
    let whole = [0, 0, cell[2], cell[3]];
    let of = [(picture, cell), (&sun, whole)];
    let third = SQUARE / 3;
    let longest = cell[2].max(cell[3]);
    let scale = match longest > third {
        true => third as f32 / longest as f32,
        false => (third / longest) as f32,
    };
    let sized = |side: u32| (side as f32 * scale).floor().max(1.0) as u32;
    let step = [sized(cell[2]), sized(cell[3])];
    let words = format!(
        "{about} 3×3, in its own colors and under a low sun, {scale:.2}×: {}",
        ground.words()
    );
    let top = canvas.band(words, step[1] * 3 + 2 * GAP, GREY);
    for (left, (picture, cell)) in [GAP, 2 * GAP + SQUARE].into_iter().zip(of) {
        canvas.draw(picture, cell, [left, top + GAP], scale);
        for at in 1..9 {
            let to = [left + at % 3 * step[0], top + GAP + at / 3 * step[1]];
            canvas.copy([left, top + GAP, step[0], step[1]], to);
        }
    }
    if close.is_none_or(|close| close >= CLOSE) {
        findings.extend(ground.faults(about));
    }
    // A small tile is enlarged already.
    if scale >= 1.0 {
        return ground;
    }
    const ZOOM: u32 = 4;
    let part = [cell[2], cell[3]].map(|side| side.min(SQUARE / ZOOM));
    let from = [(cell[2] - part[0]) / 2, (cell[3] - part[1]) / 2];
    let words = format!(
        "{about}, {}×{} pixels of its middle, {ZOOM}×",
        part[0], part[1]
    );
    let top = canvas.band(words, part[1] * ZOOM + 2 * GAP, GREY);
    for (left, (picture, cell)) in [GAP, 2 * GAP + SQUARE].into_iter().zip(of) {
        let part = [cell[0] + from[0], cell[1] + from[1], part[0], part[1]];
        canvas.draw(picture, part, [left, top + GAP], ZOOM as f32);
    }
    ground
}

impl Ground {
    /// Its mean contrast at 2, 4 and 8 pixels.
    fn fine(&self) -> f64 {
        let fine = self.contrast.iter().take(3).map(|(_, of)| of);
        fine.sum::<f64>() / self.contrast.len().clamp(1, 3) as f64
    }

    fn words(&self) -> String {
        let sizes = self.contrast.iter();
        let sizes: Vec<String> = sizes
            .map(|(size, of)| format!("{size}px {of:.1}"))
            .collect();
        let mut words = format!("contrast by size {}", sizes.join(", "));
        if let Some([mean, steep]) = self.tilt {
            words += &format!("; tilt {mean:.0}°, the steepest 5% past {steep:.0}°");
        }
        if let Some(rough) = self.rough {
            words += &format!("; roughness {rough:.2}");
        }
        words + &format!("; its 8×8 places {:.2} apart", self.repeat)
    }

    /// What about it looks unlike ground.
    fn faults(&self, about: &str) -> Vec<Finding> {
        let mut faults = Vec::new();
        let mut fault = |code, message| faults.push(found(code, about.to_owned(), message));
        let fine = self.fine();
        if fine < FINE {
            let message = format!(
                "no fine contrast: its lightness varies by {fine:.1} at 2 to 8 pixels, where \
                 photographed ground has 3 to 5: add fine noise, as `:mottled(0.3, 420, {{ octaves \
                 = 1 }})`, and grit"
            );
            fault(codes::VIEW_PLAIN, message);
        }
        if self.repeat > EVEN {
            let message = format!(
                "the repeat shows: its 8×8 places are {:.1} apart in lightness, past {EVEN}: quiet \
                 its large patches, or what's odder than the rest",
                self.repeat
            );
            fault(codes::VIEW_REPEAT, message);
        }
        if let Some([_, steep]) = self.tilt.filter(|[_, steep]| *steep < RELIEF) {
            let message = format!(
                "no relief: only 5% of its normals tilt past {steep:.0}°, where photographed \
                 ground's pass 40°: a low sun shows it flat, so make its bumps deeper or finer"
            );
            fault(codes::VIEW_RELIEF, message);
        }
        faults
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIDE: u32 = 128;

    fn picture(pixel: impl Fn(u32, u32) -> [u8; 3]) -> Picture {
        let at = (0..SIDE * SIDE).map(|at| pixel(at % SIDE, at / SIDE));
        Picture {
            size: [SIDE; 2],
            pixels: at.flat_map(|[r, g, b]| [r, g, b, 255]).collect(),
        }
    }

    /// The codes of a ground of `colors` and `normals`, and what it measures.
    fn faults(colors: Picture, normals: Picture) -> (Vec<&'static str>, Ground) {
        let maps = Maps {
            normal: Some(normals),
            surface: None,
        };
        let (mut canvas, mut findings) = (Canvas::default(), Vec::new());
        let cell = [0, 0, SIDE, SIDE];
        let ground = show(
            "ground",
            (&colors, cell),
            &maps,
            None,
            &mut canvas,
            &mut findings,
        );
        (findings.iter().map(|found| found.code).collect(), ground)
    }

    /// Grit with bumps reads as ground. A smooth cloud is told its want of detail, its repeat and its
    /// want of relief.
    #[test]
    fn a_ground_is_told_plain_flat_or_seen_to_repeat() {
        let grit = |x: u32, y: u32| ((x * 7919) ^ (y * 104_729)).wrapping_mul(0x9e37_79b9) >> 24;
        let gritty = picture(|x, y| [100 + (grit(x, y) / 5) as u8; 3]);
        let bumps = picture(|x, y| [64 + (grit(x, y) / 2) as u8, 128, 220]);
        let (codes, ground) = faults(gritty, bumps);
        assert_eq!(codes, [""; 0], "{ground:?}");
        assert!(
            ground.contrast[0].1 > 2.0 * ground.contrast[3].1,
            "{ground:?}"
        );

        let cloud = picture(|x, _| [100 + (x.min(SIDE - x) / 2) as u8; 3]);
        let (codes, ground) = faults(cloud, picture(|_, _| [128, 128, 255]));
        assert_eq!(
            codes,
            ["view.plain", "view.repeat", "view.relief"],
            "{ground:?}"
        );
    }

    /// Level ground keeps its color under the sun, and a slope toward it is brighter than one away.
    #[test]
    fn a_low_sun_lights_slopes_toward_it() {
        let colors = picture(|_, _| [120, 100, 80]);
        let normals = picture(|x, _| match x / 16 {
            0 => [128, 128, 255],
            1 => [64, 192, 218],
            _ => [192, 64, 218],
        });
        let maps = Maps {
            normal: Some(normals),
            surface: None,
        };
        let lit = lit(&colors, [0, 0, SIDE, SIDE], &maps);
        let red = |x: usize| lit.pixels[x * 4];
        assert!(red(0).abs_diff(120) < 8, "{}", red(0));
        assert!(red(20) > red(0) + 20 && red(40) + 20 < red(0));
    }
}
