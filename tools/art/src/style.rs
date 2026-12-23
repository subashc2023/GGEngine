//! `gg art style`: how a set of pieces looks, in numbers an artist can act on.
//!
//! Each measure tells good sets from weak ones, or one style from another. A set's range
//! leaves out its odd tenth at either end. Held to another set, a measure is told only where ours is
//! outside theirs' range, with what to do about it.

use std::{
    collections::{BTreeMap, BTreeSet},
    f32::consts::TAU,
};

use serde::Serialize;
use serde_json::{Map, Value, json};

use gg_api::Failure;

use crate::codes;
use crate::compare::{bounds, covers, middle, texel};
use crate::pieces::Piece;
use crate::pixel::{Picture, oklab};
use crate::view::{apart, distance};

/// The colors `picture` shows, with how many pixels show each.
fn tally(picture: &Picture) -> BTreeMap<[u8; 3], u32> {
    let mut tally = BTreeMap::new();
    let texels = picture.pixels.as_chunks::<4>().0;
    for pixel in texels.iter().filter(|&&pixel| covers(pixel)) {
        *tally.entry([pixel[0], pixel[1], pixel[2]]).or_insert(0) += 1;
    }
    tally
}

pub(crate) fn exact_colors(picture: &Picture) -> usize {
    tally(picture).len()
}

/// How many colors `picture` uses, as an eye counts them.
pub(crate) fn count_colors(picture: &Picture) -> usize {
    palette(picture).len()
}

/// A color counts if it covers one pixel in so many.
const COUNTS: u32 = 250;
/// Colors nearer than this in OKLab count as one, in a picture that's shaded smoothly.
const NEAR: f32 = 0.04;
/// A picture is shaded smoothly if this share of its neighboring pixels are nearly alike.
const SMOOTH: f32 = 0.3;

/// More colors than this are a soft-edged picture's, not a palette an artist chose.
const CHOSEN: usize = 32;

/// The colors `picture` uses, the most used first, with how many pixels show each. Soft edges'
/// in-between colors are left out, and a gradient's count as those they're near.
pub(crate) fn palette(picture: &Picture) -> Vec<([u8; 3], u32)> {
    let tally = tally(picture);
    let least = (tally.values().sum::<u32>() / COUNTS).max(1);
    let mut colors: Vec<([u8; 3], u32)> = tally.into_iter().collect();
    colors.sort_by_key(|&(color, count)| (std::cmp::Reverse(count), color));
    let soft_edged = colors.len() > CHOSEN;
    if softness(picture) > SMOOTH {
        colors = merged(colors, NEAR);
    } else if soft_edged {
        let filled = filled(picture);
        let labs: Vec<[f32; 3]> = colors.iter().map(|(color, _)| oklab(*color)).collect();
        let edge = |at: usize| !filled.contains(&colors[at].0) && between(labs[at], &labs[..at]);
        let edges: Vec<bool> = (0..colors.len()).map(edge).collect();
        let mut edges = edges.into_iter();
        colors.retain(|_| edges.next() == Some(false));
    }
    colors.retain(|&(_, count)| count >= least);
    colors
}

/// The colors that fill some square of 2 pixels a side, as an edge's in-between ones don't.
fn filled(picture: &Picture) -> BTreeSet<[u8; 3]> {
    let [wide, tall] = picture.size;
    let places = (1..tall).flat_map(|y| (1..wide).map(move |x| (x, y)));
    let squares = places.filter_map(|(x, y)| {
        let here = texel(picture, x, y);
        let others = [(x - 1, y), (x, y - 1), (x - 1, y - 1)];
        let alike = others.iter().all(|&(x, y)| texel(picture, x, y) == here);
        (alike && covers(here)).then_some([here[0], here[1], here[2]])
    });
    squares.collect()
}

/// Whether `lab` lies between two of `others` in OKLab, as a mix of them does.
fn between(lab: [f32; 3], others: &[[f32; 3]]) -> bool {
    /// How far off the line between them a mix is at most: OKLab bends sRGB's mixes a little.
    const OFF: f32 = 0.02;
    /// The most used colors that count as the ends.
    const ENDS: usize = 12;
    let others = &others[..others.len().min(ENDS)];
    let far: Vec<f32> = others.iter().map(|&other| distance(lab, other)).collect();
    (0..others.len()).any(|a| {
        (0..a).any(|b| {
            let whole = distance(others[a], others[b]);
            whole > OFF && far[a] < whole && far[b] < whole && far[a] + far[b] < whole + OFF
        })
    })
}

/// `colors`, the most used first, each that's nearer than `near` to one before it counted as that.
fn merged(colors: Vec<([u8; 3], u32)>, near: f32) -> Vec<([u8; 3], u32)> {
    let mut held: Vec<([u8; 3], [f32; 3], u32)> = Vec::new();
    for (color, count) in colors {
        let lab = oklab(color);
        match held.iter_mut().find(|held| distance(held.1, lab) < near) {
            Some(held) => held.2 += count,
            None => held.push((color, lab, count)),
        }
    }
    held.sort_by_key(|held| std::cmp::Reverse(held.2));
    let colors = held.into_iter().map(|(color, _, count)| (color, count));
    colors.collect()
}

/// The share of `picture`'s neighboring pixels whose colors differ, but hardly: near 0 in flat
/// areas, and past a half in what's lit smoothly.
fn softness(picture: &Picture) -> f32 {
    /// The farthest two shades of one gradient are apart in OKLab, a pixel on.
    const STEP: f32 = 0.03;
    let [wide, tall] = picture.size;
    let (mut pairs, mut soft) = (0u32, 0u32);
    for (x, y) in (0..tall).flat_map(|y| (0..wide).map(move |x| (x, y))) {
        let here = texel(picture, x, y);
        for (x, y) in [(x + 1, y), (x, y + 1)] {
            if x >= wide || y >= tall || !covers(here) {
                continue;
            }
            let next = texel(picture, x, y);
            if covers(next) {
                pairs += 1;
                let far = |pixel: [u8; 4]| [pixel[0], pixel[1], pixel[2]];
                soft += u32::from(here != next && apart(far(here), far(next)) < STEP);
            }
        }
    }
    soft as f32 / pairs.max(1) as f32
}

/// A picture as areas of its palette's colors.
struct Areas {
    size: [u32; 2],
    /// Each pixel's color, as its place in the palette, or `None` if it's clear.
    colors: Vec<Option<usize>>,
    /// The palette in OKLab.
    labs: Vec<[f32; 3]>,
    /// How many pixels it covers.
    count: usize,
}

impl Areas {
    fn of(picture: &Picture) -> Option<Self> {
        let palette = palette(picture);
        let labs: Vec<[f32; 3]> = palette.iter().map(|(color, _)| oklab(*color)).collect();
        let nearest = |color: [u8; 3]| {
            let lab = oklab(color);
            (0..labs.len())
                .min_by(|&a, &b| distance(labs[a], lab).total_cmp(&distance(labs[b], lab)))
        };
        let mut known: BTreeMap<[u8; 3], Option<usize>> = BTreeMap::new();
        for (at, (color, _)) in palette.iter().enumerate() {
            known.insert(*color, Some(at));
        }
        let texels = picture.pixels.as_chunks::<4>().0.iter();
        let colors: Vec<Option<usize>> = texels
            .map(|&pixel| match covers(pixel) {
                true => {
                    let color = [pixel[0], pixel[1], pixel[2]];
                    *known.entry(color).or_insert_with(|| nearest(color))
                }
                false => None,
            })
            .collect();
        let count = colors.iter().flatten().count();
        (count > 0).then_some(Self {
            size: picture.size,
            colors,
            labs,
            count,
        })
    }

    fn at(&self, x: i64, y: i64) -> Option<usize> {
        let [wide, tall] = self.size.map(i64::from);
        let inside = (0..wide).contains(&x) && (0..tall).contains(&y);
        inside
            .then(|| self.colors[(y * wide + x) as usize])
            .flatten()
    }

    /// Every pixel it covers: column, row and color.
    fn covered(&self) -> impl Iterator<Item = (i64, i64, usize)> {
        let wide = self.size[0] as usize;
        let colors = self.colors.iter().enumerate();
        colors.filter_map(move |(at, color)| {
            Some(((at % wide) as i64, (at / wide) as i64, (*color)?))
        })
    }

    /// How large the area of one color each pixel is in is, in pixels, by place: 0 if it's clear.
    fn sizes(&self) -> Vec<u32> {
        let wide = i64::from(self.size[0]);
        let mut sizes = vec![0; self.colors.len()];
        for (x, y, color) in self.covered() {
            if sizes[(y * wide + x) as usize] > 0 {
                continue;
            }
            let mut found = vec![[x, y]];
            sizes[(y * wide + x) as usize] = 1;
            let mut next = 0;
            while let Some(&[x, y]) = found.get(next) {
                next += 1;
                for [right, down] in BESIDE {
                    let (x, y) = (x + right, y + down);
                    if self.at(x, y) == Some(color) && sizes[(y * wide + x) as usize] == 0 {
                        sizes[(y * wide + x) as usize] = 1;
                        found.push([x, y]);
                    }
                }
            }
            for &[x, y] in &found {
                sizes[(y * wide + x) as usize] = found.len() as u32;
            }
        }
        sizes
    }
    /// How wide the feature each covered pixel is in is, in pixels: the shorter of the lengths of its
    /// color through it, across and down.
    fn widths(&self) -> Vec<f32> {
        let [wide, tall] = self.size.map(i64::from);
        let mut widths = vec![0; self.colors.len()];
        let mut run = |line: &mut dyn Iterator<Item = (i64, i64)>| {
            let mut held: Vec<usize> = Vec::new();
            let mut color = None;
            let mut end = |held: &mut Vec<usize>| {
                for at in held.iter() {
                    let least: &mut usize = &mut widths[*at];
                    *least = if *least == 0 {
                        held.len()
                    } else {
                        (*least).min(held.len())
                    };
                }
                held.clear();
            };
            for (x, y) in line {
                let here = self.at(x, y);
                if here != color {
                    end(&mut held);
                    color = here;
                }
                held.push((y * wide + x) as usize);
            }
            end(&mut held);
        };
        for y in 0..tall {
            run(&mut (0..wide).map(|x| (x, y)));
        }
        for x in 0..wide {
            run(&mut (0..tall).map(|y| (x, y)));
        }
        let covered = widths.iter().zip(&self.colors);
        let covered = covered.filter(|(_, color)| color.is_some());
        covered.map(|(&width, _)| width as f32).collect()
    }

    /// The share of its shape that's the same mirrored left to right.
    fn mirrored(&self, [left, top, wide, tall]: [u32; 4]) -> f32 {
        let (left, right) = (i64::from(left), i64::from(left + wide - 1));
        let (mut either, mut same) = (0u32, 0u32);
        for y in i64::from(top)..i64::from(top + tall) {
            for x in left..=right {
                let (one, two) = (self.at(x, y), self.at(left + right - x, y));
                either += u32::from(one.is_some() || two.is_some());
                same += u32::from(one.is_some() && one == two);
            }
        }
        same as f32 / either.max(1) as f32
    }
}

const BESIDE: [[i64; 2]; 4] = [[0, -1], [1, 0], [0, 1], [-1, 0]];

/// Something measured of a piece, and what to say of a set that has more of it, or less.
struct Measure {
    name: &'static str,
    /// What its number says, with `{}` for the number.
    counts: &'static str,
    /// Whether it's a whole number.
    whole: bool,
    /// Whether it depends on how many pixels a piece has, so that sets of unlike sizes don't compare.
    by_pixel: bool,
    /// How far past the other set's range is worth telling.
    slack: f32,
    more: [&'static str; 2],
    less: [&'static str; 2],
}

/// How many measures there are.
const COUNT: usize = 14;

/// Each measure, in the order [`measured`] gives them.
const MEASURES: [Measure; COUNT] = [
    Measure {
        name: "colors",
        counts: "{} colors a piece",
        whole: true,
        by_pixel: false,
        slack: 0.5,
        more: ["more colors", "merge shades that hardly differ"],
        less: ["fewer colors", "give what's plain a light and a shadow"],
    },
    Measure {
        name: "shades",
        counts: "{} shades of each hue",
        whole: false,
        by_pixel: false,
        slack: 0.3,
        more: ["more shades of a hue", "drop the shades between"],
        less: [
            "fewer shades of a hue",
            "give each hue a light and a shadow",
        ],
    },
    Measure {
        name: "outline_dark",
        counts: "{} of the outline is the darkest color",
        whole: false,
        by_pixel: false,
        slack: 0.05,
        more: [
            "a darker outline all round",
            "tint the outline by what it rings",
        ],
        less: [
            "less of one dark outline",
            "outline it all round in the darkest color",
        ],
    },
    Measure {
        name: "outline_step",
        counts: "from the outline in, lightness rises by {}",
        whole: false,
        by_pixel: false,
        slack: 0.02,
        more: ["a stronger outline", "lighten the outline, or do without"],
        less: [
            "a fainter outline",
            "darken the outline, or lighten what it rings",
        ],
    },
    Measure {
        name: "contrast",
        counts: "lightness spreads by {}",
        whole: false,
        by_pixel: false,
        slack: 0.02,
        more: [
            "more contrast",
            "bring the lightest and darkest areas closer",
        ],
        less: ["less contrast", "set lighter lights against darker shadows"],
    },
    Measure {
        name: "step",
        counts: "areas that touch are {} apart in OKLab",
        whole: false,
        by_pixel: false,
        slack: 0.02,
        more: ["harder steps", "put closer colors side by side"],
        less: ["weaker steps", "put colors that differ more side by side"],
    },
    Measure {
        name: "light",
        counts: "the mean lightness is {}",
        whole: false,
        by_pixel: false,
        slack: 0.03,
        more: ["lighter", "darken the largest areas"],
        less: ["darker", "lighten the largest areas"],
    },
    Measure {
        name: "saturation",
        counts: "the mean chroma is {}",
        whole: false,
        by_pixel: false,
        slack: 0.01,
        more: ["more saturated", "grey the largest areas a little"],
        less: ["duller", "take purer colors for the largest areas"],
    },
    Measure {
        name: "soft",
        counts: "{} of neighbors differ, but hardly",
        whole: false,
        by_pixel: false,
        slack: 0.05,
        more: [
            "softer shading",
            "use areas of one flat color in place of gradients",
        ],
        less: [
            "flatter shading",
            "shade with gradients in place of flat areas",
        ],
    },
    Measure {
        name: "busy",
        counts: "{} of neighbors differ",
        whole: false,
        by_pixel: true,
        slack: 0.03,
        more: ["busier", "merge small clusters into larger areas"],
        less: [
            "plainer",
            "break the largest areas up with a detail or a shade",
        ],
    },
    Measure {
        name: "specks",
        counts: "{} of the pixels are in areas of 1 or 2",
        whole: false,
        by_pixel: true,
        slack: 0.02,
        more: [
            "more specks",
            "join single pixels to an area, or take them out",
        ],
        less: ["fewer specks", "add a few single pixels of light or wear"],
    },
    Measure {
        name: "fine",
        counts: "the finer features are {} pixels wide",
        whole: true,
        by_pixel: true,
        slack: 0.5,
        more: ["thicker features", "add details, or thin the lines"],
        less: ["thinner features", "widen lines and details"],
    },
    Measure {
        name: "fill",
        counts: "{} of the cell is covered",
        whole: false,
        by_pixel: false,
        slack: 0.03,
        more: ["larger in its cell", "leave more room round it"],
        less: ["smaller in its cell", "draw it larger"],
    },
    Measure {
        name: "symmetry",
        counts: "{} of the shape is the same mirrored",
        whole: false,
        by_pixel: false,
        slack: 0.05,
        more: ["more symmetrical", "turn it, or vary one half"],
        less: ["less symmetrical", "face it front, and mirror its halves"],
    },
];

/// Every measure of `picture`, or `None` if nothing in it is opaque. One that it can't have, such as
/// a whole tile's outline, is `None`.
fn measured(picture: &Picture) -> Option<[Option<f32>; COUNT]> {
    /// Two colors nearer than this in OKLab are one outline's.
    const ALIKE: f32 = 0.05;
    /// A picture that covers this much of its cell is a whole tile, which has no outline.
    const WHOLE: f32 = 0.98;
    let areas = Areas::of(picture)?;
    let labs = &areas.labs;
    let light = |color: usize| labs[color][0];
    let chroma = |color: usize| chroma_of(labs[color]);
    let count = areas.count as f32;
    let fill = count / (picture.size[0] * picture.size[1]) as f32;
    let darkest = (0..labs.len()).min_by(|&a, &b| light(a).total_cmp(&light(b)))?;
    let (mut edge, mut inside) = (Vec::new(), Vec::new());
    let (mut pairs, mut differ, mut steps) = (0u32, 0u32, 0.0);
    for (x, y, color) in areas.covered() {
        let open = BESIDE.map(|[right, down]| areas.at(x + right, y + down).is_none());
        match open.contains(&true) {
            true => edge.push(color),
            false => inside.push(color),
        }
        let next = [areas.at(x + 1, y), areas.at(x, y + 1)];
        for next in next.into_iter().flatten() {
            pairs += 1;
            if next != color {
                differ += 1;
                steps += distance(labs[next], labs[color]);
            }
        }
    }
    let mean = |colors: &[usize], of: &dyn Fn(usize) -> f32| {
        colors.iter().map(|&color| of(color)).sum::<f32>() / colors.len().max(1) as f32
    };
    let all: Vec<usize> = areas.colors.iter().copied().flatten().collect();
    let middling = mean(&all, &light);
    let spread = mean(&all, &|color| {
        let off = light(color) - middling;
        off * off
    });
    let dark = |color: usize| f32::from(u8::from(distance(labs[color], labs[darkest]) < ALIKE));
    let ringed = fill < WHOLE && !inside.is_empty();
    let mut widths = areas.widths();
    widths.sort_by(f32::total_cmp);
    let specks = areas
        .sizes()
        .iter()
        .filter(|size| (1..=2).contains(*size))
        .count();
    Some([
        Some(labs.len() as f32),
        Some(labs.len() as f32 / hues(labs) as f32),
        ringed.then(|| mean(&edge, &dark)),
        ringed.then(|| mean(&inside, &light) - mean(&edge, &light)),
        Some(spread.sqrt()),
        (differ > 0).then(|| steps / differ as f32),
        Some(middling),
        Some(mean(&all, &chroma)),
        Some(softness(picture)),
        Some(differ as f32 / pairs.max(1) as f32),
        Some(specks as f32 / count),
        // A quarter of its pixels are in features no wider.
        Some(widths[widths.len() / 4]),
        Some(fill),
        Some(areas.mirrored(bounds(picture)?)),
    ])
}

/// How far an OKLab color is from grey.
fn chroma_of(lab: [f32; 3]) -> f32 {
    libm::hypotf(lab[1], lab[2])
}

/// How many hues `labs` has, greys counted as one.
fn hues(labs: &[[f32; 3]]) -> usize {
    /// The chroma under which a color is grey, and the radians within which two are one hue.
    const GREY: f32 = 0.03;
    const WITHIN: f32 = 0.44;
    let mut held: Vec<Option<f32>> = Vec::new();
    for lab in labs {
        let hue = (chroma_of(*lab) >= GREY).then(|| libm::atan2f(lab[2], lab[1]));
        let known = held.iter().any(|held| match (held, hue) {
            (Some(held), Some(hue)) => {
                let off = (held - hue).abs();
                off.min(TAU - off) < WITHIN
            }
            (held, hue) => held.is_none() && hue.is_none(),
        });
        if !known {
            held.push(hue);
        }
    }
    held.len().max(1)
}

/// How a set looks.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Looks {
    pub pieces: usize,
    /// The size most of its pieces have, in pixels.
    pub size: [u32; 2],
    /// The colors of all its pieces together, and those used most with the share each covers.
    pub colors_in_all: usize,
    pub palette: Vec<(String, Value)>,
    /// Each measure's middle and the range nine in ten of the pieces are in.
    pub set: Map<String, Value>,
}

/// What [`style`] measured.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Styled {
    #[serde(flatten)]
    pub looks: Looks,
    /// Each piece's own numbers and palette, if there are few enough to read.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub each: Vec<Map<String, Value>>,
    /// The set ours is held to, if there's one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub like: Option<Looks>,
    /// Where ours falls outside theirs, and what to do about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub apart: Option<Vec<Apart>>,
}

/// A measure ours has more or less of than theirs.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Apart {
    pub measure: &'static str,
    pub says: String,
    /// The pieces outside theirs' range, the farthest first, unless all are.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pieces: Vec<String>,
}

/// A set of pieces, measured.
struct Set {
    pieces: Vec<(String, [Option<f32>; COUNT])>,
    palettes: Vec<Vec<([u8; 3], f32)>>,
    /// Every color of the set, the most used first, with the share of the set it covers.
    palette: Vec<([u8; 3], f32)>,
    size: [u32; 2],
}

/// How many colors of a set, and of a piece, are listed.
const LISTED: usize = 24;
const LISTED_EACH: usize = 8;
/// How many pieces a finding names, and how many are listed one by one.
const NAMED: usize = 12;
const EACH: usize = 48;

impl Set {
    fn of(pieces: &[Piece]) -> Self {
        /// Colors of two pieces nearer than this in OKLab are one of the set's.
        const SHARED: f32 = 0.02;
        let mut set = Self {
            pieces: Vec::new(),
            palettes: Vec::new(),
            palette: Vec::new(),
            size: [0, 0],
        };
        let mut sizes: BTreeMap<[u32; 2], u32> = BTreeMap::new();
        // A color's share of the set, in millionths, each piece counted alike.
        let mut all: BTreeMap<[u8; 3], u32> = BTreeMap::new();
        for piece in pieces {
            // A model from its front's right shows the most of it.
            let picture = piece.sides.get(1).or(piece.sides.first());
            let Some((picture, measures)) = picture.and_then(|its| Some((its, measured(its)?)))
            else {
                continue;
            };
            *sizes.entry(picture.size).or_insert(0) += 1;
            let palette = palette(picture);
            let total = palette.iter().map(|(_, count)| count).sum::<u32>().max(1) as f32;
            let shares = palette
                .into_iter()
                .map(|(color, count)| (color, count as f32 / total));
            let shares: Vec<([u8; 3], f32)> = shares.collect();
            for (color, share) in &shares {
                *all.entry(*color).or_insert(0) += (share * 1e6) as u32;
            }
            set.pieces.push((piece.name().to_owned(), measures));
            set.palettes.push(shares);
        }
        let mut all: Vec<([u8; 3], u32)> = all.into_iter().collect();
        all.sort_by_key(|&(color, share)| (std::cmp::Reverse(share), color));
        let count = set.pieces.len().max(1) as f32;
        let all = merged(all, SHARED).into_iter();
        set.palette = all
            .map(|(color, share)| (color, share as f32 / 1e6 / count))
            .collect();
        let common = sizes.into_iter().max_by_key(|&(_, count)| count);
        set.size = common.map_or([0, 0], |(size, _)| size);
        set
    }

    /// Measure `at`'s middle, and the range nine in ten pieces are in, or `None` if no piece has it.
    fn range(&self, at: usize) -> Option<[f32; 3]> {
        let mut values: Vec<f32> = self.pieces.iter().filter_map(|(_, all)| all[at]).collect();
        values.sort_by(f32::total_cmp);
        let last = values.len().checked_sub(1)?;
        // The odd one at either end of ten or more is left out.
        let odd = values.len().div_ceil(2) / 5;
        let middle = middle(values.iter().copied());
        Some([middle, values[odd], values[last - odd]])
    }

    fn looks(&self) -> Looks {
        let set = MEASURES.iter().enumerate().filter_map(|(at, measure)| {
            let [middle, from, to] = self.range(at)?.map(|value| measure.number(value));
            let told = json!({"middle": middle, "from": from, "to": to});
            Some((measure.name.to_owned(), told))
        });
        Looks {
            pieces: self.pieces.len(),
            size: self.size,
            colors_in_all: self.palette.len(),
            palette: listed(&self.palette, LISTED),
            set: set.collect(),
        }
    }

    fn each(&self) -> Vec<Map<String, Value>> {
        let pieces = self.pieces.iter().zip(&self.palettes);
        let told = pieces.map(|((name, values), palette)| {
            let mut told = Map::new();
            told.insert("name".to_owned(), json!(name));
            for (measure, value) in MEASURES.iter().zip(values) {
                if let Some(value) = value {
                    told.insert(measure.name.to_owned(), measure.number(*value));
                }
            }
            told.insert("palette".to_owned(), json!(listed(palette, LISTED_EACH)));
            told
        });
        told.collect()
    }

    /// Where this set falls outside `theirs`, the farthest first.
    fn apart(&self, theirs: &Self) -> Vec<Apart> {
        let larger = self.larger(theirs);
        let mut found: Vec<(f32, Apart)> = (0..COUNT)
            .filter(|&at| larger.is_none() || !MEASURES[at].by_pixel)
            .filter_map(|at| self.past(at, theirs))
            .collect();
        found.sort_by(|a, b| b.0.total_cmp(&a.0));
        let measures = found.into_iter().map(|(_, apart)| apart);
        (larger.into_iter())
            .chain(self.strange(theirs))
            .chain(measures)
            .collect()
    }

    /// How measure `at` falls outside `theirs`, and by how many of their ranges.
    fn past(&self, at: usize, theirs: &Self) -> Option<(f32, Apart)> {
        let measure = &MEASURES[at];
        let ([ours, ..], [_, from, to]) = (self.range(at)?, theirs.range(at)?);
        let past = |value: f32| match value {
            value if value > to + measure.slack => value - to,
            value if value < from - measure.slack => value - from,
            _ => 0.0,
        };
        let mut outside: Vec<(f32, f32, &str)> = (self.pieces.iter())
            .filter_map(|(name, values)| Some((past(values[at]?), values[at]?, name.as_str())))
            .filter(|(far, ..)| *far != 0.0)
            .collect();
        outside.sort_by(|a, b| b.0.abs().total_cmp(&a.0.abs()));
        let middle = past(ours);
        // The middle, or the farthest piece where the middle is within theirs.
        let (far, shown) = match middle {
            0.0 => outside.first().map(|&(far, shown, _)| (far, shown))?,
            far => (far, ours),
        };
        outside.retain(|(its, ..)| its.signum() == far.signum());
        // One piece in ten may be odd, as theirs may.
        if middle == 0.0 && outside.len() * 10 <= self.pieces.len() {
            return None;
        }
        let [label, advice] = if far > 0.0 {
            measure.more
        } else {
            measure.less
        };
        let label = match (middle, outside.len(), self.pieces.len()) {
            (0.0, some, all) => format!("{label} in {some} of {all}, the farthest"),
            _ => label.to_owned(),
        };
        let ranges = far.abs() / (to - from).max(2.0 * measure.slack);
        let [shown, from, to] = [shown, from, to].map(|value| match measure.whole {
            true => format!("{value:.0}"),
            false => format!("{value:.2}"),
        });
        let says = measure.counts.replace("{}", &shown);
        let apart = Apart {
            measure: measure.name,
            says: format!("{label}: {says}, theirs {from} to {to}; {advice}"),
            pieces: match outside.len() == self.pieces.len() {
                true => Vec::new(),
                false => (outside.iter().take(NAMED))
                    .map(|(.., name)| (*name).to_owned())
                    .collect(),
            },
        };
        Some((ranges, apart))
    }

    /// Cells of another size than `theirs`, at which some measures don't compare.
    fn larger(&self, theirs: &Self) -> Option<Apart> {
        let side = |size: [u32; 2]| f64::from(size[0] * size[1]).sqrt();
        let times = side(self.size) / side(theirs.size);
        if (0.75..=1.34).contains(&times) {
            return None;
        }
        let [[wide, tall], [across, down]] = [self.size, theirs.size];
        let label = if times > 1.0 { "larger" } else { "smaller" };
        Some(Apart {
            measure: "size",
            says: format!(
                "{label} cells: {wide}×{tall} pixels, theirs {across}×{down}; busy, specks and \
                 fine go by the pixel, so they aren't held to theirs"
            ),
            pieces: Vec::new(),
        })
    }

    /// The colors of this set far from every one of `theirs`, if they cover much of it.
    fn strange(&self, theirs: &Self) -> Option<Apart> {
        /// How far a color is from theirs before it's one they lack, in OKLab.
        const FAR: f32 = 0.06;
        /// The share of a set in such colors worth telling.
        const MUCH: f32 = 0.05;
        let nearest = |color: [u8; 3]| {
            let far = |other: &[u8; 3]| apart(*other, color);
            let others = theirs.palette.iter().map(|(other, _)| (far(other), *other));
            others.min_by(|a, b| a.0.total_cmp(&b.0))
        };
        let strange: Vec<([u8; 3], f32, [u8; 3])> = (self.palette.iter())
            .filter_map(|&(color, share)| {
                let (far, near) = nearest(color)?;
                (far > FAR).then_some((color, share, near))
            })
            .collect();
        let share: f32 = strange.iter().map(|(_, share, _)| share).sum();
        if share < MUCH {
            return None;
        }
        let named = strange
            .iter()
            .take(6)
            .map(|(color, share, near)| format!("{} ({share:.2}) for {}", hex(*color), hex(*near)));
        let has = |palette: &[([u8; 3], f32)]| {
            let far = |color: &[u8; 3]| nearest(*color).is_some_and(|(far, _)| far > FAR);
            palette.iter().any(|(color, _)| far(color))
        };
        let pieces = self.pieces.iter().zip(&self.palettes);
        let pieces = pieces.filter(|(_, palette)| has(palette));
        Some(Apart {
            measure: "palette",
            says: format!(
                "strange colors: {share:.2} of it is in colors theirs lack; the nearest theirs have: {}",
                named.collect::<Vec<_>>().join(", ")
            ),
            pieces: (pieces.take(NAMED))
                .map(|((name, _), _)| name.clone())
                .collect(),
        })
    }
}

impl Measure {
    fn number(&self, value: f32) -> Value {
        match self.whole {
            true => json!(value.round() as u32),
            false => json!((f64::from(value) * 100.0).round() / 100.0),
        }
    }
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn listed(palette: &[([u8; 3], f32)], most: usize) -> Vec<(String, Value)> {
    let shown = palette.iter().take(most).map(|&(color, share)| {
        let share = (f64::from(share) * 1000.0).round() / 1000.0;
        (hex(color), json!(share))
    });
    shown.collect()
}

/// Measures how `ours` look, and where they fall outside `theirs`, if there are any. A model is
/// measured from its front's right.
///
/// # Errors
///
/// - `view.empty`: nothing in a set is opaque.
pub fn style(ours: &[Piece], theirs: &[Piece]) -> Result<Styled, Failure> {
    let measure = |pieces: &[Piece]| {
        let set = Set::of(pieces);
        match set.pieces.is_empty() {
            true => {
                let message = "nothing in these pictures is opaque".to_owned();
                Err(Failure::new(codes::VIEW_EMPTY, message))
            }
            false => Ok(set),
        }
    };
    let ours = measure(ours)?;
    let theirs = match theirs.is_empty() {
        true => None,
        false => Some(measure(theirs)?),
    };
    Ok(Styled {
        looks: ours.looks(),
        each: match ours.pieces.len() <= EACH {
            true => ours.each(),
            false => Vec::new(),
        },
        apart: theirs.as_ref().map(|theirs| ours.apart(theirs)),
        like: theirs.map(|theirs| theirs.looks()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(name: &str, size: [u32; 2], pixel: impl Fn(u32, u32) -> [u8; 4]) -> Piece {
        let places = (0..size[1]).flat_map(|y| (0..size[0]).map(move |x| (x, y)));
        Piece {
            names: vec![name.to_owned()],
            sides: vec![Picture {
                size,
                pixels: places.flat_map(|(x, y)| pixel(x, y)).collect(),
            }],
        }
    }

    /// A 6×6 square ringed in black in an 8×8 cell, its right half another color.
    fn square(name: &str) -> Piece {
        piece(name, [8, 8], |x, y| match (x, y) {
            (0 | 7, _) | (_, 0 | 7) => [0; 4],
            (1 | 6, _) | (_, 1 | 6) => [0, 0, 0, 255],
            (2 | 3, _) => [200, 40, 40, 255],
            _ => [240, 120, 90, 255],
        })
    }

    #[test]
    fn a_ringed_square_measures_as_drawn() {
        let values = measured(&square("square").sides[0]).expect("measures");
        let of = |name: &str| {
            let at = MEASURES.iter().position(|measure| measure.name == name);
            values[at.expect("a measure")].expect("a value")
        };
        assert_eq!((of("colors"), of("fill")), (3.0, 36.0 / 64.0));
        assert_eq!((of("outline_dark"), of("specks")), (1.0, 0.0));
        // Of 30 pairs a way, 8 across and 8 down leave or enter the ring, and 4 cross the middle.
        assert_eq!(of("busy"), 20.0 / 60.0);
        // All but the inside, whose halves differ.
        assert_eq!(of("symmetry"), 20.0 / 36.0);
        assert_eq!((of("fine"), of("soft")), (1.0, 0.0));
    }

    /// A set is held to its like: nothing is said of the same set, and noise is told to be merged.
    #[test]
    fn noise_is_told_apart_from_squares() {
        let squares = [square("a"), square("b")];
        let same = style(&squares, &squares).expect("a style");
        assert_eq!(same.apart, Some(Vec::new()));
        let noise = piece("noise", [8, 8], |x, y| match (x * 7 + y * 5) % 3 {
            0 => [0, 0, 0, 255],
            1 => [200, 40, 40, 255],
            _ => [240, 120, 90, 255],
        });
        let told = style(&[noise], &squares).expect("a style").apart;
        let told = told.expect("held to squares");
        let busy = told.iter().find(|apart| apart.measure == "busy");
        let want = "busier: 1.00 of neighbors differ, theirs 0.33 to 0.33; merge small clusters into \
                    larger areas";
        assert_eq!(busy.expect("busier").says, want);
        assert!(told.iter().all(|apart| apart.measure != "palette"));
    }

    /// Edges' in-between colors aren't counted, and a smooth ramp's count as few.
    #[test]
    fn colors_are_counted_as_seen() {
        let disc = piece("disc", [64, 64], |x, y| {
            let far = libm::hypotf(x as f32 - 30.3, y as f32 - 29.1);
            let red = (20.0 - far).clamp(0.0, 1.0);
            [(red * 200.0) as u8 + 20, 40, 60, 255]
        });
        assert_eq!(count_colors(&disc.sides[0]), 2);
        let ramp = piece("ramp", [64, 64], |x, _| [x as u8 * 2 + 60, 90, 90, 255]);
        let colors = count_colors(&ramp.sides[0]);
        assert!((2..=8).contains(&colors), "{colors}");
    }
}
