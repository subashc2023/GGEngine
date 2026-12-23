//! Ground that goes on past a piece's sides, and sets of pieces that join.
//!
//! A set's pieces lie on the dual grid: one sits on each corner where four tiles meet, and spans a
//! metre from their middles. Its [`Lot`] says which of the four are ground. Near a side, a lot depends
//! only on the two tiles beside that side, and all its noise repeats every metre. So any two pieces
//! that share those tiles meet.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use gg_core::math::{IVec3, Vec2, Vec3, lowbias32};

use crate::above::{self, Above};
use crate::check::Finding;
use crate::finish::Layer;
use crate::mesh::Mesh;
use crate::noise::{Noise, Pattern};
use crate::shape::{Axis, Kind, Shape, Solid};
use crate::{Built, Fineness, Model, Part, Places, THREADS, spread};

/// How far past its square a piece goes on, so that what stands over its sides is whole and light
/// falls on it as it would among others.
pub const PAST: f32 = 0.3;

/// How far under z = 0 ground is meshed, before it's cut there.
const UNDER: f32 = 0.05;

/// How far past its tile's sides a piece is cut, so that a side made right on them stays.
const HAIR: f32 = 1e-3;

/// Tiles a lot's bits name, up being away from the viewer on the ground, and up a wall.
pub const UP_LEFT: u8 = 1;
pub const UP_RIGHT: u8 = 2;
pub const DOWN_LEFT: u8 = 4;
pub const DOWN_RIGHT: u8 = 8;

/// A metre of ground that goes on, seen from above or as a side view's cut through it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Lot {
    /// Which of the four tiles round its middle are ground: bits 1 up left, 2 up right, 4 down left
    /// and 8 down right.
    pub corners: u8,
    /// Whether it stands, a side view's: up is z, and its middle is 0.5 m up. Else it lies, up being
    /// y.
    pub upright: bool,
    /// Its height over z = 0, or how deep it is from front to back when upright. What the viewer never
    /// sees, its underside or its back, is left open.
    pub thick: f32,
    /// How round its corners are, up to 0.5 m.
    pub rounded: f32,
    /// How round the edge is between its face and its sides.
    pub soft: f32,
    /// How far its edge wanders, and how many waves a metre it does it in.
    pub edge: f32,
    pub waves: f32,
    pub seed: u32,
}

/// What of a lot a solid is.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Share {
    /// The ground itself.
    Whole,
    /// What's at least so far in from its edges, right through.
    Inside(f32),
    /// What's within so many metres of an open top, its lower edge uneven by a share of them.
    Top { deep: f32, ragged: f32 },
}

/// What of an upright lot a thing is on. One that lies has its face alone, which is its top.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum On {
    /// Its open tops, standing.
    #[default]
    Top,
    /// Its face, set in it.
    Face,
    /// The front edge of its tops, hanging.
    Rim,
    /// The front edge of its undersides, hanging.
    Under,
}

/// How copies of a shape lie over a lot.
#[derive(Clone, Debug)]
pub struct Strewn {
    /// Where in each metre, from its middle: across, then up or, on an upright lot's top, back.
    pub places: Vec<Vec2>,
    pub on: On,
    /// How much larger or smaller each may be, as a share.
    pub vary: f32,
    /// Whether each is turned by chance.
    pub turned: bool,
    /// How far in from the edge each one's middle stays: its own reach unless given.
    pub inset: Option<f32>,
    /// What each lands on, on ground that lies: its bumps, or bigger things. The ground's face unless
    /// given.
    pub onto: Option<Shape>,
    /// What each may be painted, under the paint it has. None leaves them as they are.
    pub colors: Vec<Vec3>,
    pub seed: u32,
}

impl Strewn {
    /// Up to `count` places by chance, each at least `apart` metres from the others, as the metre goes
    /// round. Fewer where no more fit.
    pub fn apart(count: u32, apart: f32, seed: u32) -> Vec<Vec2> {
        let mut dice = Dice::of(seed, 0x3b9d);
        // Cells no smaller than that, so only those beside one hold what's near.
        let cells = ((1.0 / apart) as i32).clamp(1, 256);
        let mut held: Vec<Vec<Vec2>> = vec![Vec::new(); (cells * cells) as usize];
        let mut places = Vec::new();
        for _ in 0..count.saturating_mul(12) {
            if places.len() == count as usize {
                break;
            }
            let at = Vec2::new(dice.roll(-0.5, 0.5), dice.roll(-0.5, 0.5));
            let cell = ((at + 0.5) * cells as f32).as_ivec2();
            let index =
                |x: i32, y: i32| (y.rem_euclid(cells) * cells + x.rem_euclid(cells)) as usize;
            let near = (0..9).any(|way| {
                let beside = &held[index(cell.x + way % 3 - 1, cell.y + way / 3 - 1)];
                beside.iter().any(|other| {
                    let way = (at - *other).abs();
                    way.min(Vec2::ONE - way).length() < apart
                })
            });
            if !near {
                held[index(cell.x, cell.y)].push(at);
                places.push(at);
            }
        }
        places
    }

    /// `count` places by chance, the same for a `seed`, kept apart where there's room.
    pub fn by_chance(count: u32, seed: u32) -> Vec<Vec2> {
        let mut dice = Dice::of(seed, 0x7a1e);
        let mut places: Vec<Vec2> = Vec::new();
        for _ in 0..count {
            // The farthest of a few from those there are, as the metre goes round.
            let apart = |at: Vec2| {
                let away = places.iter().map(|other| {
                    let way = (at - *other).abs();
                    way.min(Vec2::ONE - way).length()
                });
                away.fold(f32::INFINITY, f32::min)
            };
            let tries = (0..6).map(|_| Vec2::new(dice.roll(-0.5, 0.5), dice.roll(-0.5, 0.5)));
            let best = tries
                .map(|at| (apart(at), at))
                .reduce(|best, one| if one.0 > best.0 { one } else { best });
            places.extend(best.map(|(_, at)| at));
        }
        places
    }
}

/// Numbers in a row, the same on every machine.
pub(crate) struct Dice(pub(crate) u32);

impl Dice {
    /// From `low` to `high`.
    pub(crate) fn roll(&mut self, low: f32, high: f32) -> f32 {
        self.0 = self.0.wrapping_add(0x9e37_79b9);
        low + (high - low) * ((lowbias32(self.0) >> 8) as f32 / 16_777_216.0)
    }

    /// Those of thing `index` of a kind, whatever others there are.
    pub(crate) fn of(seed: u32, index: u32) -> Self {
        Self(lowbias32(seed ^ lowbias32(index.wrapping_add(0x51ed))))
    }
}

impl Lot {
    /// The ground.
    pub fn whole(&self, line: u32) -> Shape {
        self.shape(Share::Whole, line)
    }

    /// What's `by` metres or more in from its edges, right through: below 0, that much past them.
    pub fn inside(&self, by: f32, line: u32) -> Shape {
        self.shape(Share::Inside(by), line)
    }

    /// What's within `deep` metres of its open tops, its lower edge uneven by `ragged` of them.
    pub fn top(&self, deep: f32, ragged: f32, line: u32) -> Shape {
        self.shape(Share::Top { deep, ragged }, line)
    }

    fn shape(&self, share: Share, line: u32) -> Shape {
        let reach = 0.5 + PAST;
        let half = self.thick / 2.0;
        let through = match share {
            Share::Whole => 0.0,
            Share::Inside(_) | Share::Top { .. } => 0.5,
        };
        let (low, high) = if self.upright {
            (
                Vec3::new(-reach, -half - through, -PAST),
                Vec3::new(reach, half + through, 1.0 + PAST),
            )
        } else {
            (
                Vec3::new(-reach, -reach, -UNDER - through),
                Vec3::new(reach, reach, self.thick + through),
            )
        };
        Shape::boxed(Kind::Solid(Solid::Lot(*self, share), line), low, high)
    }

    /// `p` across and up its plane, from its middle.
    fn flat(&self, p: Vec3) -> Vec2 {
        if self.upright {
            Vec2::new(p.x, p.z - 0.5)
        } else {
            Vec2::new(p.x, p.y)
        }
    }

    fn noise(&self, scale: f32, seed: u32) -> Noise {
        Noise {
            scale,
            octaves: 2,
            seed: self.seed.wrapping_add(seed),
            period: Some(1.0),
            ..Noise::default()
        }
    }

    /// How far the edge wanders at `at`.
    fn wander(&self, at: Vec2) -> f32 {
        if self.edge == 0.0 {
            return 0.0;
        }
        self.edge * self.noise(self.waves, 0).at(Vec3::new(at.x, 0.0, at.y))
    }

    /// The distance in its plane from `at` to its edge, below 0 inside, no more than half a metre and
    /// its wandering.
    fn away(&self, at: Vec2) -> f32 {
        quarters(self.corners, at, self.rounded) + self.wander(at)
    }

    /// The distance of `share` of it from `p`.
    pub(crate) fn at(&self, share: Share, p: Vec3) -> f32 {
        let flat = self.flat(p);
        match share {
            Share::Whole => {
                let face = if self.upright {
                    -p.y - self.thick / 2.0
                } else {
                    p.z - self.thick
                };
                let y = face + self.soft;
                let near = quarters(self.corners, flat, self.rounded) + self.soft;
                // Far enough in, where the edge wanders makes no difference.
                let x = match near + self.edge <= y.min(0.0) {
                    true => near,
                    false => near + self.wander(flat),
                };
                let (x0, y0) = (x.max(0.0), y.max(0.0));
                (x0 * x0 + y0 * y0).sqrt() + x.max(y).min(0.0) - self.soft
            }
            Share::Inside(by) => self.away(flat) + by,
            Share::Top { deep, ragged } => {
                let along = Vec3::new(p.x, 0.0, if self.upright { 0.0 } else { p.y });
                let deep = deep * (1.0 + ragged * self.noise(9.0, 3).at(along));
                if !self.upright {
                    return self.thick - deep - p.z;
                }
                // By straight edges, moved to where the top wanders, so a wall that wanders has no
                // tops on its small shelves.
                let up = flat.y + self.wander(Vec2::new(flat.x, 0.0));
                let away = |up: f32| quarters(self.corners, Vec2::new(flat.x, up), self.rounded);
                (-away(up + deep)).max(away(up - 0.15))
            }
        }
    }

    /// How much more its distances may change over a way than the way is long.
    pub(crate) fn slack(&self, share: Share) -> f32 {
        let ragged = match share {
            Share::Top { deep, ragged } => deep * ragged.abs() * 2.0,
            _ => 0.0,
        };
        self.edge.abs() * 2.0 + ragged
    }

    /// Copies of `shape` in each metre, on the ground's face or its top, or none where no ground
    /// holds one.
    ///
    /// `shape` stands on z = 0 at the origin, or hangs from there, or for an upright lot's face, has its
    /// middle there. A copy near a side is the same in both pieces that share it.
    pub fn strewn(&self, shape: &Shape, how: &Strewn) -> Shape {
        let (low, high) = shape.bounds();
        // Along an edge, and not all over a face.
        let along = self.upright && how.on != On::Face;
        let size = (high - low) / 2.0;
        let mut copies = Vec::new();
        // As it will be when it's baked.
        let onto = how
            .onto
            .as_ref()
            .map(|onto| onto.repeating(Axis::Y, Some(Axis::Z)));
        let painted: Vec<Shape> = (how.colors.iter())
            .map(|color| shape.with_base(&Layer::Paint(*color)))
            .collect();
        for (index, place) in (0u32..).zip(&how.places) {
            let mut dice = Dice::of(how.seed, index);
            let scale = 1.0 + how.vary * dice.roll(-1.0, 1.0);
            let turn = dice.roll(0.0, 360.0);
            let mut one = match painted.is_empty() {
                true => shape.clone(),
                false => {
                    let chosen = dice.roll(0.0, painted.len() as f32) as usize;
                    painted[chosen.min(painted.len() - 1)].clone()
                }
            };
            if how.turned {
                let axis = if self.upright && !along {
                    Axis::Y
                } else {
                    Axis::Z
                };
                one = one.turned(axis, turn, Vec3::ZERO);
            }
            one = one.scaled(Vec3::splat(scale), Vec3::ZERO);
            let reach = if self.upright && !along {
                size.x.max(size.z)
            } else {
                size.x.max(size.y)
            };
            let inset = how.inset.unwrap_or(reach * scale);
            let rows = if along { 0..=0 } else { -1..=1 };
            for row in rows {
                for column in -1..=1 {
                    let mut at = *place + Vec2::new(column as f32, 0.0);
                    if along {
                        if at.x.abs() > 0.5 + PAST {
                            continue;
                        }
                        let Some(up) = self.edge_at(at.x, inset, how.on == On::Under) else {
                            continue;
                        };
                        // A little into the ground, as nothing stands on a line.
                        let (back, sunk) = match how.on {
                            On::Top | On::Face => (at.y.clamp(-0.5, 0.5) * self.thick, -0.01),
                            On::Rim => (-self.thick / 2.0, -0.01),
                            On::Under => (self.soft - self.thick / 2.0, self.soft / 2.0 + 0.01),
                        };
                        copies.push(one.moved(Vec3::new(at.x, back, up + 0.5 + sunk)));
                        continue;
                    }
                    at.y += row as f32;
                    if at.abs().max_element() > 0.5 + PAST || self.away(at) > -inset {
                        continue;
                    }
                    if let Some(onto) = &onto {
                        let (low, high) = onto.bounds();
                        let from = at.extend(high.z + 0.01);
                        let long = high.z - low.z + 0.02;
                        let near = onto
                            .near(from - Vec3::Z * (long / 2.0), long / 2.0 + 0.01)
                            .0;
                        if let Some(on) = met(&near, from, Vec3::NEG_Z, long) {
                            copies.push(one.moved(on));
                        }
                        continue;
                    }
                    copies.push(one.moved(if self.upright {
                        Vec3::new(at.x, -self.thick / 2.0, at.y + 0.5)
                    } else {
                        Vec3::new(at.x, at.y, self.thick - 0.004)
                    }));
                }
            }
        }
        if copies.is_empty() {
            return Shape::any(copies);
        }
        Shape::any(copies).layered(Layer::Strewn)
    }

    /// How far up from its middle an upright lot's open top is at `x`, or its underside with `under`,
    /// if it has one there that goes on for `beside` metres to both sides.
    fn edge_at(&self, x: f32, beside: f32, under: bool) -> Option<f32> {
        let high = if under { -0.35 } else { 0.35 };
        let away = |x: f32, up: f32| self.away(Vec2::new(x, up));
        let open = |x: f32| away(x, high) > 0.0 && away(x, -high) < 0.0;
        if ![x - beside, x, x + beside].into_iter().all(open) {
            return None;
        }
        let (mut within, mut past) = (-high, high);
        for _ in 0..20 {
            let middle = (within + past) / 2.0;
            if away(x, middle) < 0.0 {
                within = middle;
            } else {
                past = middle;
            }
        }
        Some(within)
    }

    /// Where thing `index` of those that grow on `shape` stands in each metre that holds it, with the
    /// way out there. Blades stand on what faces up by `up`. Leaves hang on what the viewer sees.
    pub(crate) fn grown(
        &self,
        shape: &Shape,
        dice: &mut Dice,
        up: Option<f32>,
    ) -> Vec<(Vec3, Vec3)> {
        let (across, along) = (dice.roll(-0.5, 0.5), dice.roll(-0.5, 0.5));
        // Down onto it, or back into a wall's face.
        let back = self.upright && up.is_none();
        let (low, high) = shape.bounds();
        let mut found = Vec::new();
        for row in if self.upright && !back { 0..=0 } else { -1..=1 } {
            for column in -1..=1 {
                let x = across + column as f32;
                let (from, way, long) = if back {
                    let from = Vec3::new(x, low.y - 0.01, along + row as f32 + 0.5);
                    (from, Vec3::Y, high.y - low.y)
                } else if self.upright {
                    (Vec3::new(x, along * self.thick, 0.85), Vec3::NEG_Z, 0.7)
                } else {
                    let from = Vec3::new(x, along + row as f32, high.z + 0.01);
                    (from, Vec3::NEG_Z, high.z - low.z + 0.02)
                };
                let flat = self.flat(from);
                let sideways = if self.upright && !back {
                    flat.x.abs()
                } else {
                    flat.abs().max_element()
                };
                if sideways > 0.5 + PAST {
                    continue;
                }
                // What's near the line is asked, of all the ground holds.
                let near = shape.near(from + way * (long / 2.0), long / 2.0 + 0.01).0;
                let Some(at) = met(&near, from, way, long) else {
                    continue;
                };
                let out = near.out(at, 0.004);
                if up.is_none_or(|up| out.z >= up) {
                    found.push((at, out));
                }
            }
        }
        found
    }
}

/// Where a line from `from` along `way` first meets `shape`, within `long` metres, if it starts
/// outside.
fn met(shape: &Shape, from: Vec3, way: Vec3, long: f32) -> Option<Vec3> {
    let mut gone = 0.0;
    if shape.at(from) <= 0.0 {
        return None;
    }
    for _ in 0..200 {
        let d = shape.at(from + way * gone);
        if d < 5e-4 {
            return Some(from + way * gone);
        }
        // Noise makes distances a little too long to trust.
        gone += (d * 0.7).max(5e-4);
        if gone > long {
            return None;
        }
    }
    None
}

/// The distance in the plane from `at` to the quarters of it that `corners` names, their corners
/// `rounded`, held to half a metre.
fn quarters(corners: u8, at: Vec2, rounded: f32) -> f32 {
    let corner = |bit: u8| {
        let across = if bit & (UP_LEFT | DOWN_LEFT) != 0 {
            at.x
        } else {
            -at.x
        };
        let up = if bit & (UP_LEFT | UP_RIGHT) != 0 {
            -at.y
        } else {
            at.y
        };
        let (a, b) = (across + rounded, up + rounded);
        let (a0, b0) = (a.max(0.0), b.max(0.0));
        (a0 * a0 + b0 * b0).sqrt() + a.max(b).min(0.0) - rounded
    };
    const LEFT: u8 = UP_LEFT | DOWN_LEFT;
    const RIGHT: u8 = UP_RIGHT | DOWN_RIGHT;
    const UP: u8 = UP_LEFT | UP_RIGHT;
    const DOWN: u8 = DOWN_LEFT | DOWN_RIGHT;
    let away = match corners & 15 {
        0 => 0.5,
        15 => -0.5,
        LEFT => at.x,
        RIGHT => -at.x,
        UP => -at.y,
        DOWN => at.y,
        one if one.is_power_of_two() => corner(one),
        three if (15 - three).is_power_of_two() => -corner(15 - three),
        // Two across from each other, which don't touch.
        two => corner(two & UP).min(corner(two & DOWN)),
    };
    away.clamp(-0.5, 0.5)
}

impl Shape {
    /// The lines of its solids that were strewn.
    fn strewn(&self, lines: &mut BTreeSet<u32>) {
        match &self.0.kind {
            Kind::Solid(..) => {}
            Kind::Any(shapes) | Kind::Join(shapes, _) => {
                shapes.iter().for_each(|shape| shape.strewn(lines));
            }
            Kind::Cut(a, b, _) | Kind::Meet(a, b, _) => {
                a.strewn(lines);
                b.strewn(lines);
            }
            Kind::Layer(a, layer) if matches!(**layer, Layer::Strewn) => {
                a.solids(&mut |stood| {
                    lines.insert(stood.line);
                });
            }
            Kind::Grow(a, _)
            | Kind::Shell(a, _)
            | Kind::Place(a, _)
            | Kind::Twist(a, ..)
            | Kind::Bumpy(a, ..)
            | Kind::Warp(a, ..)
            | Kind::Carved(a, ..)
            | Kind::Layer(a, _) => a.strewn(lines),
        }
    }

    /// The same shape, its noise and patterns repeating every metre, and blocks that don't say which
    /// way their courses rise doing so along `up`. `through`, if given, is a way no pattern divides.
    pub(crate) fn repeating(&self, up: Axis, through: Option<Axis>) -> Self {
        let each = |shape: &Self| shape.repeating(up, through);
        let quiet = |noise: &Noise| Noise {
            period: noise.period.or(Some(1.0)),
            ..*noise
        };
        let laid = |pattern: &Pattern| pattern.repeating(1.0, up, through);
        let kind = match &self.0.kind {
            Kind::Solid(..) => return self.clone(),
            Kind::Any(shapes) => Kind::Any(shapes.iter().map(each).collect()),
            Kind::Join(shapes, reach) => Kind::Join(shapes.iter().map(each).collect(), *reach),
            Kind::Cut(a, b, reach) => Kind::Cut(each(a), each(b), *reach),
            Kind::Meet(a, b, reach) => Kind::Meet(each(a), each(b), *reach),
            Kind::Grow(a, by) => Kind::Grow(each(a), *by),
            Kind::Shell(a, thick) => Kind::Shell(each(a), *thick),
            Kind::Place(a, place) => Kind::Place(each(a), *place),
            Kind::Twist(a, about, rate) => Kind::Twist(each(a), *about, *rate),
            Kind::Bumpy(a, noise, amount) => Kind::Bumpy(each(a), quiet(noise), *amount),
            Kind::Warp(a, noise, amount) => Kind::Warp(each(a), quiet(noise), *amount),
            Kind::Carved(a, pattern, deep) => Kind::Carved(each(a), laid(pattern), *deep),
            Kind::Layer(a, layer) => {
                let layer = match &**layer {
                    Layer::Spot { shape, coat, soft } => Layer::Spot {
                        shape: each(shape),
                        coat: *coat,
                        soft: *soft,
                    },
                    Layer::Mottled {
                        noise,
                        amount,
                        rough,
                    } => Layer::Mottled {
                        noise: quiet(noise),
                        amount: *amount,
                        rough: *rough,
                    },
                    Layer::Patched {
                        noise,
                        coat,
                        cover,
                        soft,
                    } => Layer::Patched {
                        noise: quiet(noise),
                        coat: *coat,
                        cover: *cover,
                        soft: *soft,
                    },
                    Layer::Lined { pattern, coat } => Layer::Lined {
                        pattern: laid(pattern),
                        coat: *coat,
                    },
                    Layer::Colored { pattern, colors } => Layer::Colored {
                        pattern: laid(pattern),
                        colors: colors.clone(),
                    },
                    Layer::Varied { pattern, amount } => Layer::Varied {
                        pattern: laid(pattern),
                        amount: *amount,
                    },
                    layer => layer.clone(),
                };
                Kind::Layer(each(a), Arc::new(layer))
            }
        };
        self.with(kind)
    }
}

/// What a set's pieces are, and so how they join and what they're cut to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Joining {
    /// The dual grid's 16, by [`Lot::corners`]: flat ground seen from above.
    Ground,
    /// The same 16, raised, standing on the ground.
    Cliff,
    /// The same 16 of a side view.
    Ledge,
    /// Whole tiles that lie side by side in any order, seen from above.
    Floor,
    /// The same of a side view, seen from the front.
    Wall,
    /// A tile's 16 by the sides it joins: bits 1 up, 2 right, 4 down and 8 left.
    Sides,
    /// Models that don't join, one after another.
    Apart,
}

/// Models that one file makes: pieces that join, or several alike.
#[derive(Clone, Debug)]
pub struct Set {
    pub joining: Joining,
    /// The ground of its pieces, whose corners are each its number.
    pub ground: Option<Lot>,
    /// Each piece in its cells' order, `None` for a clear one.
    pub pieces: Vec<Option<Model>>,
    /// Whether its file asks for it to be drawn from its shapes at each pixel where it's seen from
    /// straight above, and not from a mesh.
    pub per_pixel: bool,
}

/// What [`Set::build`] makes.
#[derive(Clone, Debug, Default)]
pub struct BuiltSet {
    /// Each piece in its cells' order, `None` for a clear one.
    pub pieces: Vec<Option<Built>>,
    /// What to look at over all of them, as advice.
    pub findings: Vec<Finding>,
}

/// The most pieces a set has.
pub const MOST_PIECES: usize = 256;

impl Set {
    /// A set of `pieces`, whose noise and patterns repeat every metre if they join. `ground` is what
    /// they're made of, for a ground's.
    pub fn new(joining: Joining, ground: Option<Lot>, mut pieces: Vec<Option<Model>>) -> Self {
        let (up, through) = match joining {
            Joining::Apart => {
                return Self {
                    joining,
                    ground,
                    pieces,
                    per_pixel: false,
                };
            }
            Joining::Ground | Joining::Floor => (Axis::Y, Some(Axis::Z)),
            Joining::Ledge | Joining::Wall => (Axis::Z, Some(Axis::Y)),
            Joining::Cliff | Joining::Sides => (Axis::Z, None),
        };
        for piece in pieces.iter_mut().flatten() {
            for part in &mut piece.parts {
                let over = match part {
                    Part::Solid { shape, .. } => shape,
                    Part::Leaves(leaves) => &mut leaves.over,
                    Part::Blades(blades) => &mut blades.over,
                };
                *over = over.repeating(up, through);
                if joining == Joining::Sides && !over.is_nothing() {
                    // Closed where it ends, as what it joins may be another kind of tile.
                    let mut line = 0;
                    over.solids(&mut |stood| line = stood.line);
                    let tile = Vec3::new(8.0, 1.0, 64.0);
                    *over = over.meet(&Shape::block(Vec3::ZERO, tile, 0.0, line), 0.0);
                }
            }
        }
        Self {
            joining,
            ground,
            pieces,
            per_pixel: false,
        }
    }

    /// Meshes each piece, as [`Model::build`] does a model. One with no surface is clear.
    ///
    /// # Errors
    ///
    /// - As [`Model::build`] fails.
    /// - No piece has a surface.
    pub fn build(&self, fineness: Fineness) -> Result<BuiltSet, String> {
        let joins = self.joining != Joining::Apart;
        let fineness = match fineness {
            // Whole steps to a metre, so that pieces' vertices meet.
            Fineness::Step(step) if joins => Fineness::Step(1.0 / (1.0 / step).round().max(1.0)),
            Fineness::Usual if joins => Fineness::Step(1.0 / 64.0),
            fineness => fineness,
        };
        let mut built = self.each(fineness)?;
        if built.iter().all(Option::is_none) {
            return Err("none of the set's pieces has a surface".to_owned());
        }
        let shown: BTreeSet<u32> = (built.iter().flatten())
            .flat_map(|piece| {
                piece
                    .meshes
                    .iter()
                    .flat_map(|mesh| mesh.lines.iter().copied())
            })
            .collect();
        let mut findings: Vec<Finding> = Vec::new();
        for piece in built.iter_mut().flatten() {
            for finding in std::mem::take(&mut piece.findings) {
                // What one piece hides or loses whole, another may show.
                let shows = |mesh: &Mesh| mesh.lines.contains(&finding.line);
                let lost =
                    matches!(finding.kind, "hidden" | "thin") && !piece.meshes.iter().any(shows);
                let told = |held: &Finding| held.line == finding.line && held.kind == finding.kind;
                if !(lost && shown.contains(&finding.line) || findings.iter().any(told)) {
                    findings.push(finding);
                }
            }
        }
        if joins {
            findings.extend(self.strays(&built));
            findings.extend(self.seam(&built));
        }
        self.trim(&mut built);
        Ok(BuiltSet {
            pieces: built,
            findings,
        })
    }

    /// Whether a bake from straight above takes [`from_above`](Self::from_above): ground that lies flat
    /// and asks for it.
    pub fn is_per_pixel(&self) -> bool {
        self.per_pixel && matches!(self.joining, Joining::Ground | Joining::Floor)
    }

    /// Each piece's metre seen from straight above, `side` pixels across, asked of its shapes with no
    /// mesh between. One with no parts is clear.
    ///
    /// # Errors
    ///
    /// - None of the pieces has a surface over z = 0.
    /// - A part grows more leaves or blades than it may.
    pub fn from_above(&self, side: usize) -> Result<Vec<Option<Above>>, String> {
        let each = self.pieces.iter().map(|piece| {
            let Some(piece) = piece else {
                return Ok(None);
            };
            above::seen(&piece.parts, side).map(Some)
        });
        let seen = each.collect::<Result<Vec<_>, String>>()?;
        let shows = |piece: &Above| piece.pixels.iter().any(|pixel| pixel.cover > 0.0);
        if !seen.iter().flatten().any(shows) {
            return Err("none of the set's pieces has a surface over z = 0".to_owned());
        }
        Ok(seen)
    }

    /// Cuts `pieces` off where a tile map would draw them over a row it shouldn't.
    fn trim(&self, pieces: &mut [Option<Built>]) {
        // That's its underside, what lies past its tile's back, and for what rises over a tile, past its
        // front. Flat ground goes on past its front, as its height moves that up the screen.
        // What lies right on z = 0 is an underside, whichever way its places round.
        let (level, back, front) = (
            (Vec3::Z, -1e-5),
            (Vec3::NEG_Y, 0.5 + HAIR),
            (Vec3::Y, 0.5 + HAIR),
        );
        let sides: &[(Vec3, f32)] = match self.joining {
            Joining::Ground | Joining::Floor => &[level, back],
            Joining::Cliff => &[level, back, front],
            Joining::Sides => &[back, front],
            Joining::Ledge | Joining::Wall | Joining::Apart => &[],
        };
        if self.joining == Joining::Cliff {
            self.hide_insides(pieces);
        }
        for mesh in pieces
            .iter_mut()
            .flatten()
            .flat_map(|piece| &mut piece.meshes)
        {
            sides.iter().for_each(|&(way, from)| cut(mesh, way, from));
        }
    }

    /// Leaves out what a cliff's open front would show of its walls from within: what has rock before it,
    /// toward a viewer above.
    fn hide_insides(&self, pieces: &mut [Option<Built>]) {
        const TOWARD: Vec3 = Vec3::new(0.0, -0.06, 0.06);
        for (model, built) in self.pieces.iter().zip(pieces) {
            let (Some(model), Some(built)) = (model, built) else {
                continue;
            };
            let solids = model.parts.iter().filter_map(|part| match part {
                Part::Solid { shape, .. } => Some(shape),
                Part::Leaves(_) | Part::Blades(_) => None,
            });
            for shape in solids {
                for mesh in built.meshes.iter_mut().take(built.solids) {
                    mesh.uncover(shape, |_| TOWARD, 0.02, built.step * 8.0);
                }
            }
        }
    }

    /// Each piece built, a few at a time.
    fn each(&self, fineness: Fineness) -> Result<Vec<Option<Built>>, String> {
        let joins = self.joining != Joining::Apart;
        let one = |piece: &Option<Model>| {
            let Some(model) = piece else {
                return Ok(None);
            };
            model.piece(fineness, joins)
        };
        let built = spread(self.pieces.len(), THREADS, |at| one(&self.pieces[at]));
        built.into_iter().collect()
    }

    /// The lines whose shapes stand in the air, away from their piece's ground.
    fn strays(&self, built: &[Option<Built>]) -> Vec<Finding> {
        /// How far from the ground what grows or hangs on it may reach.
        const FAR: f32 = 0.2;
        let mut found: BTreeMap<u32, (f32, usize)> = BTreeMap::new();
        let Some(ground) = self.ground else {
            return Vec::new();
        };
        let mut strewn = BTreeSet::new();
        for part in self.pieces.iter().flatten().flat_map(|piece| &piece.parts) {
            part.over().strewn(&mut strewn);
        }
        for (index, piece) in built.iter().enumerate() {
            let Some(piece) = piece else {
                continue;
            };
            let corners = match self.joining {
                Joining::Floor | Joining::Wall => ground.corners,
                _ => index as u8,
            };
            let lot = Lot { corners, ..ground };
            // The nearest that each line's shapes come to it, and the farthest.
            let mut off: BTreeMap<u32, f32> = BTreeMap::new();
            for mesh in piece.meshes.iter().take(piece.solids) {
                let places = mesh.positions.iter().zip(&mesh.lines).step_by(7);
                for (&at, &line) in places.filter(|(_, line)| !strewn.contains(line)) {
                    // In its plane alone, as a tree on it is as tall as it is.
                    let away = quarters(lot.corners, lot.flat(at), lot.rounded);
                    let most = off.entry(line).or_insert(0.0);
                    *most = most.max(away);
                }
            }
            for (line, away) in off {
                let most = found.entry(line).or_insert((0.0, index));
                if away > most.0 {
                    *most = (away, index);
                }
            }
        }
        let strays = found.into_iter().filter(|(_, (away, _))| *away > FAR);
        strays
            .map(|(line, (away, piece))| Finding {
                kind: "floats",
                line,
                message: format!(
                    "this is in every piece, and in piece {piece} it reaches {away:.2} m from any \
                     ground: place it with `:strewn`, which leaves it out where nothing holds it"
                ),
            })
            .collect()
    }

    /// The line whose shapes or paint differ the most where two pieces that may lie side by side
    /// meet, if any do.
    ///
    /// Every piece's vertices lie on the same grid, so those by a side have twins in the piece across.
    fn seam(&self, built: &[Option<Built>]) -> Option<Finding> {
        // By line: how many places differ, and the pieces and way of the first.
        let mut off: BTreeMap<u32, (usize, [usize; 2], bool)> = BTreeMap::new();
        let mut looked = 0;
        // Pairs that may meet, and those that don't.
        let (mut pairs, mut apart) = (0, 0);
        for down in [false, true] {
            let ends: Vec<Option<[Vec<Beside>; 2]>> = (built.iter())
                .map(|piece| {
                    let piece = piece.as_ref()?;
                    Some([true, false].map(|far| self.beside(piece, down, far)))
                })
                .collect();
            for (b, other) in ends.iter().enumerate() {
                let Some([_, near]) = other else {
                    continue;
                };
                let step = built[b].as_ref().map_or(1.0, |piece| piece.step);
                let cell = |at: Vec3| (at / step).floor().as_ivec3();
                let mut twins: Places<IVec3, Vec<&Beside>> = Places::default();
                for one in near {
                    twins.entry(cell(one.at)).or_default().push(one);
                }
                for (a, piece) in ends.iter().enumerate() {
                    let Some([far, _]) = piece else {
                        continue;
                    };
                    if !self.joining.meet(a, b, down) {
                        continue;
                    }
                    let every = far.len().div_ceil(400).max(1);
                    let (asked, mut differ) = (far.len().div_ceil(every), 0);
                    for one in far.iter().step_by(every) {
                        let at = one.at - self.joining.across(down);
                        let around = (0..27).map(|to| {
                            cell(at) + IVec3::new(to % 3 - 1, to / 3 % 3 - 1, to / 9 - 1)
                        });
                        let mut found = around
                            .filter_map(|cell| twins.get(&cell))
                            .flatten()
                            .filter(|twin| (twin.at - at).length() < step * 0.4)
                            .peekable();
                        looked += 1;
                        // A wall may end where it turns.
                        if found.peek().is_none() && self.joining == Joining::Sides {
                            continue;
                        }
                        if !found.any(|twin| (twin.color - one.color).abs().max_element() < 0.1) {
                            off.entry(one.line).or_insert((0, [a, b], down)).0 += 1;
                            differ += 1;
                        }
                    }
                    pairs += 1;
                    apart += usize::from(differ * 20 > asked);
                }
            }
        }
        let all: usize = off.values().map(|(count, ..)| count).sum();
        // A few places on an edge may round either way, and a deck's boards may turn where it does.
        let turns = self.joining == Joining::Sides && apart * 2 < pairs;
        if all * 50 < looked || all == 0 || turns {
            return None;
        }
        let (&line, &(_, [a, b], down)) = off.iter().max_by_key(|(_, (count, ..))| *count)?;
        let way = if down { "above" } else { "left of" };
        Some(Finding {
            kind: "seam",
            line,
            message: format!(
                "this doesn't meet where piece {a} lies {way} piece {b}: ground must look the same in \
                 every metre near a piece's sides, so place what's added with `:strewn`, and fade by \
                 `gg.inside`, not by place"
            ),
        })
    }

    /// The places of `piece`'s solids by its right side, or its lower one with `down`, or by the side
    /// across from that if not `far`.
    fn beside(&self, piece: &Built, down: bool, far: bool) -> Vec<Beside> {
        let middle = match self.joining {
            Joining::Ledge | Joining::Wall => Vec3::new(0.0, 0.0, 0.5),
            _ => Vec3::ZERO,
        };
        let way = self.joining.across(down);
        let mut found = Vec::new();
        for mesh in piece.meshes.iter().take(piece.solids) {
            for (index, &at) in mesh.positions.iter().enumerate() {
                let from = at - middle;
                let off = if far {
                    from.dot(way) - 0.5
                } else {
                    from.dot(way) + 0.5
                };
                // Twins are looked for a little past where those that have them are.
                let reach = piece.step * if far { 0.75 } else { 1.5 };
                let along = (from - way * from.dot(way)).abs();
                let along = match self.joining {
                    Joining::Ledge | Joining::Wall => along.x.max(along.z),
                    _ => along.x.max(along.y),
                };
                if off.abs() < reach && along < 0.5 {
                    found.push(Beside {
                        at,
                        color: mesh.colors[index],
                        line: mesh.lines[index],
                    });
                }
            }
        }
        found
    }
}

/// A vertex by a piece's side.
struct Beside {
    at: Vec3,
    color: Vec3,
    line: u32,
}

/// Keeps what of `mesh` lies along `way` from the plane `from` metres behind the origin, open there.
fn cut(mesh: &mut Mesh, way: Vec3, from: f32) {
    let past = |at: Vec3| at.dot(way) + from;
    if mesh.positions.iter().all(|&at| past(at) >= 0.0) {
        return;
    }
    let indices = std::mem::take(&mut mesh.indices);
    // The vertex where a side crosses, by its ends.
    let mut crossed: Places<u64, u32> = Places::default();
    for corners in indices.as_chunks::<3>().0 {
        let over = corners.map(|at| past(mesh.positions[at as usize]) >= 0.0);
        if over.iter().all(|&over| over) {
            mesh.indices.extend(corners);
            continue;
        }
        let mut kept: Vec<u32> = Vec::with_capacity(4);
        for at in 0..3 {
            let (a, b) = (corners[at], corners[(at + 1) % 3]);
            if over[at] {
                kept.push(a);
            }
            if over[at] != over[(at + 1) % 3] {
                let (low, high) = (a.min(b), a.max(b));
                let side = u64::from(low) << 32 | u64::from(high);
                kept.push(*crossed.entry(side).or_insert_with(|| {
                    let ends = [low, high].map(|at| past(mesh.positions[at as usize]));
                    mesh.between([low, high], ends[0] / (ends[0] - ends[1]))
                }));
            }
        }
        for at in 2..kept.len() {
            mesh.indices.extend([kept[0], kept[at - 1], kept[at]]);
        }
    }
    mesh.trim();
}

impl Joining {
    /// From a piece's middle to the middle of the one below it, or with `down` false, right of it,
    /// the other way about: what's taken from a place in the first to have it in the other.
    fn across(self, down: bool) -> Vec3 {
        match (self, down) {
            (_, false) => Vec3::X,
            (Self::Ledge | Self::Wall, true) => Vec3::NEG_Z,
            (_, true) => Vec3::NEG_Y,
        }
    }

    /// Whether piece `a` may lie left of piece `b`, or above it with `down`, and both show there.
    fn meet(self, a: usize, b: usize, down: bool) -> bool {
        let bit = |of: usize, bit: u8| of & usize::from(bit) != 0;
        match self {
            Self::Ground | Self::Cliff | Self::Ledge => {
                let sides = if down {
                    [(DOWN_LEFT, UP_LEFT), (DOWN_RIGHT, UP_RIGHT)]
                } else {
                    [(UP_RIGHT, UP_LEFT), (DOWN_RIGHT, DOWN_LEFT)]
                };
                sides
                    .iter()
                    .all(|&(of_a, of_b)| bit(a, of_a) == bit(b, of_b))
                    && sides.iter().any(|&(of_a, _)| bit(a, of_a))
            }
            // Each repeats, and may end in its own way by another.
            Self::Floor | Self::Wall => a == b,
            Self::Sides if down => bit(a, 4) && bit(b, 1),
            Self::Sides => bit(a, 2) && bit(b, 8),
            Self::Apart => false,
        }
    }
}

/// A shape made toward up, turned toward each of the sides that `sides` names by its bits: 1 up, 2
/// right, 4 down and 8 left.
pub fn toward(shape: &Shape, sides: u8) -> Shape {
    let turned = (0..4_u8)
        .filter(|side| sides >> side & 1 != 0)
        .map(|side| shape.turned(Axis::Z, -90.0 * f32::from(side), Vec3::ZERO));
    Shape::any(turned.collect())
}
