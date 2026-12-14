//! The icons' outlines, in ems, about their middles.
//!
//! A contour that turns left fills, and one that turns right cuts out of what's under it, because a
//! field fills by the nonzero rule. The letters are Inter Bold's.

use gg_core::math::DVec2;
use gg_msdf::Curve;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::DrawSettings;
use skrifa::{FontRef, MetadataProvider};

use super::{BEARING, Held, ICONS, Icon, Mark};
use crate::Direction;
use crate::font::bake::{self, Outline, Pen};
use crate::font::face::INTER_BOLD;

/// The middle of a capital's height, above the baseline.
const MIDDLE: f64 = 0.364;

/// How thick a line is.
const LINE: f64 = 0.09;

impl Icon {
    /// Draws it about its middle.
    fn draw(self, on: &mut Drawing<'_>) {
        let half = self.half();
        match self {
            Self::Button(says) => {
                on.disc(DVec2::ZERO, half.x, true);
                on.letters(says, 0.68, DVec2::ZERO);
            }
            Self::Marked(mark) => {
                on.disc(DVec2::ZERO, half.x, true);
                on.mark(mark);
            }
            Self::Thumb(says) => {
                on.ring(half.x);
                on.disc(DVec2::ZERO, half.x - 2.0 * LINE, true);
                on.letters(says, 0.38, DVec2::ZERO);
            }
            Self::Shoulder { left, says } => {
                // Its outer corner is the round one.
                on.rounded(-half, half, turned([0.16, 0.16, 0.16, 0.5], left), true);
                on.letters(says, 0.48, DVec2::ZERO);
            }
            Self::Trigger { left, says } => {
                on.rounded(-half, half, turned([0.3, 0.3, 0.16, 0.75], left), true);
                on.letters(says, 0.46, DVec2::new(0.0, -0.1));
            }
            Self::Stick { says, pushed } => {
                match pushed {
                    None => on.ring(half.x),
                    Some(way) => on.arrow(way, half.x),
                }
                on.disc(DVec2::ZERO, 0.42, true);
                on.letters(says, 0.46, DVec2::ZERO);
            }
            Self::DPad(ways) => on.d_pad(ways, half.x),
            Self::Mouse(held) => on.mouse(held, half),
        }
    }
}

/// A corner radius each for the lower left, the lower right, the upper right and the upper left, as
/// `radii` gives them for the left of a gamepad.
fn turned([low, lower, upper, high]: [f64; 4], left: bool) -> [f64; 4] {
    match left {
        true => [low, lower, upper, high],
        false => [lower, low, high, upper],
    }
}

/// The outline of icon `id`, its place among the icons, in cell texels, as a font's glyph's.
///
/// `None` for no icon. An icon's outline always bakes.
pub(in crate::font) fn outline(id: u32) -> Result<Option<Outline>, String> {
    match contours(id) {
        Some(contours) => bake::outline(id, &contours, 1.0),
        None => Ok(None),
    }
}

/// The contours of icon `id`, its place among the icons, in ems about the origin on the baseline.
///
/// `None` for no icon.
pub(in crate::font) fn contours(id: u32) -> Option<Vec<Vec<Curve>>> {
    let icon = ICONS.get(id as usize)?;
    let font = FontRef::new(INTER_BOLD.file).expect("the engine's font reads");
    let mut on = Drawing {
        font: &font,
        contours: Vec::new(),
    };
    icon.draw(&mut on);
    let origin = DVec2::new(icon.half().x + BEARING, MIDDLE);
    let contours = on.contours.iter().map(|contour| {
        let curves = contour.iter();
        curves.map(|curve| curve.map(|at| at + origin)).collect()
    });
    Some(contours.collect())
}

/// What an icon is drawn on: contours, in ems, about its middle.
struct Drawing<'a> {
    font: &'a FontRef<'a>,
    contours: Vec<Vec<Curve>>,
}

impl Drawing<'_> {
    /// Adds `contour`, which turns left, to fill, or turned round, to cut.
    fn add(&mut self, contour: Vec<Curve>, fills: bool) {
        self.contours.push(match fills {
            true => contour,
            false => contour.iter().rev().map(reversed).collect(),
        });
    }

    /// A polygon whose `points` turn left.
    fn polygon(&mut self, points: &[DVec2], fills: bool) {
        let ends = points.iter().skip(1).chain(points.first());
        let lines = points.iter().zip(ends);
        self.add(
            lines.map(|(&from, &to)| Curve::Line([from, to])).collect(),
            fills,
        );
    }

    fn bar(&mut self, low: DVec2, high: DVec2, fills: bool) {
        self.rounded(low, high, [0.0; 4], fills);
    }

    /// A box whose corners have `radii`, the lower left's first, then to the left round it.
    fn rounded(&mut self, low: DVec2, high: DVec2, radii: [f64; 4], fills: bool) {
        // How far a quarter circle's control points are along its radius.
        const ROUND: f64 = 0.552_284_749_8;
        let corners = [
            low,
            DVec2::new(high.x, low.y),
            high,
            DVec2::new(low.x, high.y),
        ];
        let mut contour = Vec::new();
        for at in 0..4 {
            let (corner, next) = (corners[at], corners[(at + 1) % 4]);
            let before = corners[(at + 3) % 4];
            let (radius, after) = (radii[at], radii[(at + 1) % 4]);
            let back = (before - corner).normalize();
            let on = (next - corner).normalize();
            let (from, to) = (corner + back * radius, corner + on * radius);
            if radius > 0.0 {
                let bend = radius * (1.0 - ROUND);
                contour.push(Curve::Cubic([
                    from,
                    corner + back * bend,
                    corner + on * bend,
                    to,
                ]));
            }
            let end = next - on * after;
            if to.distance(end) > 1e-9 {
                contour.push(Curve::Line([to, end]));
            }
        }
        self.add(contour, fills);
    }

    fn disc(&mut self, middle: DVec2, radius: f64, fills: bool) {
        let half = DVec2::splat(radius);
        self.rounded(middle - half, middle + half, [radius; 4], fills);
    }

    /// A circle's line, inside `radius`.
    fn ring(&mut self, radius: f64) {
        self.disc(DVec2::ZERO, radius, true);
        self.disc(DVec2::ZERO, radius - LINE, false);
    }

    /// Cuts `says` out, its capitals `tall`, with its middle at `middle`.
    fn letters(&mut self, says: &str, tall: f64, middle: DVec2) {
        // Inter's capitals are 0.727 ems tall.
        let scale = tall / 0.727;
        let units = f64::from(
            self.font
                .metrics(Size::unscaled(), LocationRef::default())
                .units_per_em,
        );
        let advances = (self.font).glyph_metrics(Size::unscaled(), LocationRef::default());
        let (charmap, drawn) = (self.font.charmap(), self.font.outline_glyphs());
        let mut contours: Vec<Vec<Curve>> = Vec::new();
        let mut across = 0.0;
        for letter in says.chars() {
            let id = charmap.map(letter).expect("Inter has the letter");
            let mut pen = Pen::default();
            let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
            let outline = drawn.get(id).expect("the letter has an outline");
            outline.draw(settings, &mut pen).expect("the letter draws");
            let shift = DVec2::new(across, 0.0);
            contours.extend((pen.contours.iter()).map(|contour| {
                contour
                    .iter()
                    .map(|curve| curve.map(|at| at + shift))
                    .collect()
            }));
            across += f64::from(advances.advance_width(id).expect("the letter has a width"));
        }
        let points =
            || (contours.iter().flatten()).flat_map(|curve| curve.points().iter().copied());
        let low = points()
            .reduce(DVec2::min)
            .expect("the letters have outlines");
        let high = points()
            .reduce(DVec2::max)
            .expect("the letters have outlines");
        let from = (low + high) / 2.0;
        let place = |at: DVec2| (at - from) / units * scale + middle;
        // A TrueType font's contours fill as they turn right, so as they are they cut.
        for contour in &contours {
            let curves = contour.iter().map(|curve| curve.map(place));
            self.contours.push(curves.collect());
        }
    }

    /// Cuts `mark` out.
    fn mark(&mut self, mark: Mark) {
        // PlayStation's marks have fine lines.
        const FINE: f64 = 0.1;
        let at = DVec2::new;
        match mark {
            Mark::Cross => {
                let half = std::f64::consts::FRAC_1_SQRT_2;
                let points = cross(FINE / 2.0, 0.41).map(|point| (point + point.perp()) * half);
                self.polygon(&points, false);
            }
            Mark::Circle => {
                self.disc(DVec2::ZERO, 0.34, false);
                self.disc(DVec2::ZERO, 0.34 - FINE, true);
            }
            Mark::Square => {
                let half = DVec2::splat(0.29);
                self.bar(-half, half, false);
                self.bar(-half + FINE, half - FINE, true);
            }
            Mark::Triangle => {
                // Half of the square root of 3.
                const SIDE: f64 = 0.866_025_403_8;
                let corners = [at(0.0, 1.0), at(-SIDE, -0.5), at(SIDE, -0.5)];
                let triangle = |radius: f64| corners.map(|to| to * radius + at(0.0, -0.05));
                self.polygon(&triangle(0.4), false);
                // A side's line is as far in as half its corner's.
                self.polygon(&triangle(0.4 - 2.0 * FINE), true);
            }
            Mark::Lines => {
                for up in [-0.2, 0.0, 0.2] {
                    self.bar(at(-0.29, up - 0.05), at(0.29, up + 0.05), false);
                }
            }
            Mark::Windows => {
                // The one in front, and what shows of the one behind.
                self.bar(at(-0.13, -0.3), at(0.32, 0.12), false);
                self.bar(at(-0.04, -0.21), at(0.23, 0.03), true);
                let behind = [
                    at(-0.32, -0.12),
                    at(-0.23, -0.12),
                    at(-0.23, 0.21),
                    at(0.13, 0.21),
                    at(0.13, 0.3),
                    at(-0.32, 0.3),
                ];
                self.polygon(&behind, false);
            }
            Mark::Plus => self.polygon(&cross(0.06, 0.33), false),
            Mark::Minus => self.bar(at(-0.33, -0.06), at(0.33, 0.06), false),
        }
    }

    /// An arrowhead that points `way`, its tip `far` out.
    fn arrow(&mut self, way: Direction, far: f64) {
        let turns = turns(way);
        let arrow = [
            DVec2::new(far, 0.0),
            DVec2::new(far - 0.17, 0.2),
            DVec2::new(far - 0.17, -0.2),
        ];
        self.polygon(&arrow.map(|point| turned_left(point, turns)), true);
    }

    /// The D-pad, `far` from its middle to its ends, with `ways` filled, or all of it.
    fn d_pad(&mut self, ways: [bool; 4], far: f64) {
        let wide = 0.21;
        self.polygon(&cross(wide, far), true);
        if ways == [true; 4] {
            // The dip that a thumb rests in.
            return self.disc(DVec2::ZERO, 0.1, false);
        }
        self.polygon(&cross(wide - LINE, far - LINE), false);
        for (way, turns) in ways.into_iter().zip(0..) {
            if way {
                let arm = [
                    DVec2::new(wide, -wide + LINE / 2.0),
                    DVec2::new(far - LINE / 2.0, -wide + LINE / 2.0),
                    DVec2::new(far - LINE / 2.0, wide - LINE / 2.0),
                    DVec2::new(wide, wide - LINE / 2.0),
                ];
                self.polygon(&arm.map(|point| turned_left(point, turns)), true);
            }
        }
    }

    /// The mouse from above, its cable up, with `held` filled.
    fn mouse(&mut self, held: Held, half: DVec2) {
        let round = half.x;
        self.rounded(-half, half, [round; 4], true);
        self.rounded(-half + LINE, half - LINE, [round - LINE; 4], false);
        // Where the buttons end.
        let foot = 0.08;
        let inner = half - LINE / 2.0;
        self.bar(
            DVec2::new(-inner.x, foot - LINE),
            DVec2::new(inner.x, foot),
            true,
        );
        match held {
            Held::Left | Held::Right => {
                let left = held == Held::Left;
                let side = if left { -1.0 } else { 1.0 };
                let (near, far) = (side * LINE / 2.0, side * inner.x);
                let low = DVec2::new(near.min(far), foot - LINE / 2.0);
                let high = DVec2::new(near.max(far), inner.y);
                let round = round - LINE / 2.0;
                let radii = turned([0.0, 0.0, 0.0, round], left);
                self.rounded(low, high, radii, true);
                // The line between the buttons is the filled one's edge, and this the other's.
                let other = -side * LINE / 2.0;
                let low = DVec2::new(near.min(other), foot - LINE / 2.0);
                self.bar(low, DVec2::new(near.max(other), inner.y), true);
            }
            Held::Middle => {
                let wheel = DVec2::new(0.12, 0.2);
                let middle = DVec2::new(0.0, 0.3);
                self.rounded(middle - wheel, middle + wheel, [wheel.x; 4], true);
            }
        }
    }
}

/// A plus as one outline, its arms `2 * near` wide and `far` long. Two bars that overlapped would
/// fill where they cross, not cut.
fn cross(near: f64, far: f64) -> [DVec2; 12] {
    // The corner right of the arm up, and that arm's end.
    let arm = [
        DVec2::new(near, near),
        DVec2::new(near, far),
        DVec2::new(-near, far),
    ];
    std::array::from_fn(|at| turned_left(arm[at % 3], at as u32 / 3))
}

/// How many quarter turns to the left `way` is from the right.
fn turns(way: Direction) -> u32 {
    match way {
        Direction::Right => 0,
        Direction::Up => 1,
        Direction::Left => 2,
        Direction::Down => 3,
    }
}

/// `point` turned left about the origin by `turns` quarters.
fn turned_left(point: DVec2, turns: u32) -> DVec2 {
    (0..turns).fold(point, |point, _| point.perp())
}

fn reversed(curve: &Curve) -> Curve {
    match *curve {
        Curve::Line([a, b]) => Curve::Line([b, a]),
        Curve::Quad([a, b, c]) => Curve::Quad([c, b, a]),
        Curve::Cubic([a, b, c, d]) => Curve::Cubic([d, c, b, a]),
    }
}
