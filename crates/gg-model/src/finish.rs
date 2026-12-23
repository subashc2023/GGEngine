//! What each point of a surface shows: its color, how it takes light, and the bones that move it.

use std::sync::Arc;

use gg_core::math::Vec3;

use crate::field::{join, melt, untwist};
use crate::noise::{Noise, Pattern};
use crate::rig::{self, Bone};
use crate::shape::{Axis, Kind, Shape};

/// How a surface takes light.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Surface {
    /// 0 is a mirror's, 1 is chalk's.
    pub roughness: f32,
    /// 1 for bare metal, else 0.
    pub metallic: f32,
    /// The light it gives off, linear RGB.
    pub glow: Vec3,
    /// Whether a game colors it, by team or player.
    pub tint: bool,
}

impl Default for Surface {
    fn default() -> Self {
        Self {
            roughness: 0.7,
            metallic: 0.0,
            glow: Vec3::ZERO,
            tint: false,
        }
    }
}

/// What paint puts on a surface: a color, and how rough it makes it if it says.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Coat {
    /// Linear RGB.
    pub color: Vec3,
    pub rough: Option<f32>,
}

impl From<Vec3> for Coat {
    fn from(color: Vec3) -> Self {
        Self { color, rough: None }
    }
}

/// What a shape's surface has over what lies below it.
#[derive(Clone, Debug)]
pub(crate) enum Layer {
    Paint(Vec3),
    Fade {
        axis: Axis,
        start: f32,
        end: f32,
        color: Vec3,
    },
    /// From `foot` at `start` to `head` at `end`, even between, and whole past them.
    Ramp {
        axis: Axis,
        start: f32,
        end: f32,
        foot: Vec3,
        head: Vec3,
    },
    Spot {
        shape: Shape,
        coat: Coat,
        soft: f32,
    },
    Facing {
        way: Vec3,
        coat: Coat,
        start: f32,
        end: f32,
    },
    Mottled {
        noise: Noise,
        amount: f32,
        rough: f32,
    },
    /// Where it's closed in within `reach` metres, or stands out within as many below 0.
    Settled {
        coat: Coat,
        reach: f32,
        strength: f32,
    },
    Patched {
        noise: Noise,
        coat: Coat,
        cover: f32,
        soft: f32,
    },
    Lined {
        pattern: Pattern,
        coat: Coat,
    },
    Colored {
        pattern: Pattern,
        colors: Vec<Vec3>,
    },
    Varied {
        pattern: Pattern,
        amount: f32,
    },
    Hazed {
        color: Vec3,
        amount: f32,
    },
    Surface(Surface),
    /// Nothing seen: what's below was put where its ground holds it.
    Strewn,
    /// Nothing seen: the shapes below are meshed one by one ([`Shape::pieces`]).
    Apart,
    Bones {
        names: Vec<Arc<str>>,
        /// Usual where it isn't given: [`usual_soft`].
        soft: Option<f32>,
    },
    /// Bones found by name, each its number and its ends.
    Pull {
        bones: Vec<(u16, [Vec3; 2])>,
        soft: f32,
    },
}

/// How far past the nearest bone others pull, as a share of the bones' usual length: 0.12 m on the limbs
/// of a grown person.
const SOFT: f32 = 0.375;

/// How far in metres past the nearest of `bones` the others pull where a file doesn't say: a share of the
/// length that half of them pass.
fn usual_soft(bones: &[(u16, [Vec3; 2])]) -> f32 {
    let long = |(_, [a, b]): &(u16, [Vec3; 2])| (*b - *a).length();
    let mut longs: Vec<f32> = bones.iter().map(long).collect();
    longs.sort_by(f32::total_cmp);
    let half = longs.len() / 2;
    match longs.len() {
        0 => 0.0,
        count if count % 2 == 0 => (longs[half - 1] + longs[half]) / 2.0 * SOFT,
        _ => longs[half] * SOFT,
    }
}

/// What a point of a surface shows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Finish {
    pub(crate) color: Vec3,
    /// As the last layer that gave it one says.
    pub(crate) surface: Surface,
    /// How rough it is with what paint and blends made of that, or below 0 where none did.
    pub(crate) rough: f32,
    pub(crate) pull: Pull,
    /// The line that made the solid it's of.
    pub(crate) line: u32,
}

/// The four bones that move a point the most, and their shares, which add up to 1 or are all 0.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Pull(pub(crate) [(u16, f32); 4]);

impl Pull {
    /// All of `pulls`, each by its share.
    fn mixed(pulls: impl Iterator<Item = (Self, f32)>) -> Self {
        let mut all: Vec<(u16, f32)> = Vec::with_capacity(8);
        for (pull, by) in pulls {
            for (bone, weight) in pull.0 {
                if weight <= 0.0 {
                    continue;
                }
                match all.iter_mut().find(|(held, _)| *held == bone) {
                    Some((_, held)) => *held += weight * by,
                    None => all.push((bone, weight * by)),
                }
            }
        }
        Self::most(&mut all)
    }

    /// The strongest four of `all`.
    fn most(all: &mut [(u16, f32)]) -> Self {
        all.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        let mut kept = [(0, 0.0); 4];
        for (kept, given) in kept.iter_mut().zip(all.iter()) {
            *kept = *given;
        }
        let whole: f32 = kept.iter().map(|(_, weight)| weight).sum();
        if whole > 0.0 {
            kept.iter_mut().for_each(|(_, weight)| *weight /= whole);
        }
        Self(kept)
    }

    /// The pull at `p` of `bones`: the nearest's, and those's up to `soft` metres farther.
    fn of(bones: &[(u16, [Vec3; 2])], p: Vec3, soft: f32) -> Self {
        if let [(bone, _)] = bones {
            return Self([(*bone, 1.0), (0, 0.0), (0, 0.0), (0, 0.0)]);
        }
        let away = |[a, b]: [Vec3; 2]| {
            let along = b - a;
            let t = ((p - a).dot(along) / along.length_squared().max(1e-12)).clamp(0.0, 1.0);
            (p - a - along * t).length()
        };
        let near = (bones.iter()).fold(f32::INFINITY, |near, (_, ends)| near.min(away(*ends)));
        let mut all: Vec<(u16, f32)> = (bones.iter())
            .map(|(bone, ends)| {
                let past = (away(*ends) - near) / soft.max(1e-6);
                let pull = (1.0 - past).max(0.0);
                (*bone, pull * pull)
            })
            .filter(|(_, pull)| *pull > 1e-3)
            .collect();
        Self::most(&mut all)
    }
}

impl Shape {
    /// How alike its bones and those of `joints`, with their `weights`, move the point `at` in it, from
    /// 0 to 1.
    pub(crate) fn pulls(&self, at: Vec3, joints: [u16; 4], weights: [f32; 4]) -> f32 {
        let own = self.shown(at, &Spot::new(at, Vec3::Z)).pull;
        let shared = joints.into_iter().zip(weights).map(|(joint, weight)| {
            let of = |(bone, _): &&(u16, f32)| *bone == joint;
            own.0
                .iter()
                .filter(of)
                .map(|(_, own)| own.min(weight))
                .sum::<f32>()
        });
        shared.sum()
    }
}

/// Where a surface is seen from outside a shape's own space.
#[derive(Clone, Copy)]
pub(crate) struct Spot {
    /// The point, and the way out of the surface there, in the model's space.
    pub(crate) at: Vec3,
    pub(crate) normal: Vec3,
    /// The way out in the shape's own space.
    out: Vec3,
    /// Whether the shape's own distance is known to be 0 there, as nothing over it moves its surface.
    on: bool,
}

impl Spot {
    pub(crate) fn new(at: Vec3, normal: Vec3) -> Self {
        Self {
            at,
            normal,
            out: normal,
            on: false,
        }
    }

    /// One right on the shape's surface, which spares asking how far it is.
    pub(crate) fn on(at: Vec3, normal: Vec3) -> Self {
        Self {
            on: true,
            ..Self::new(at, normal)
        }
    }
}

impl Shape {
    /// Its layers' bones found among `bones`. Without a layer that names any, all of them pull it, but
    /// those that come and go: a hat isn't hidden by an eyelid's bone under it.
    pub(crate) fn rigged(&self, bones: &[Bone]) -> Result<Self, String> {
        let all = || {
            let shown = rig::shown(bones);
            let each = bones.iter().enumerate();
            each.filter(|&(at, _)| shown[at][0])
                .map(|(at, bone)| (at as u16, bone.ends))
                .collect::<Vec<_>>()
        };
        let mut shape = self.relayered(&|layer| {
            let Layer::Bones { names, soft } = layer else {
                return Ok(Some(layer.clone()));
            };
            let found = names.iter().map(|name| {
                let at = bones.iter().position(|bone| bone.name == *name);
                at.map(|at| (at as u16, bones[at].ends)).ok_or_else(|| {
                    let known: Vec<&str> = bones.iter().map(|bone| &*bone.name).collect();
                    match known.is_empty() {
                        true => {
                            format!("a part follows bone \"{name}\", but the model has no bones")
                        }
                        false => format!("no bone \"{name}\": it has {}", known.join(", ")),
                    }
                })
            });
            let bones = found.collect::<Result<Vec<_>, _>>()?;
            Ok::<_, String>(Some(Layer::Pull {
                soft: soft.unwrap_or_else(|| usual_soft(&bones)),
                bones,
            }))
        })?;
        if bones.iter().any(|bone| bone.shows == rig::Shows::Always) {
            // Below the others, so that a layer that names bones has its way.
            let bones = all();
            shape = shape.with_base(&Layer::Pull {
                soft: usual_soft(&bones),
                bones,
            });
        }
        Ok(shape)
    }

    /// The shape with `layer` right over each of its solids.
    pub(crate) fn with_base(&self, layer: &Layer) -> Self {
        let each = |shape: &Self| shape.with_base(layer);
        let kind = match self.0.kind.clone() {
            Kind::Solid(..) => return self.layered(layer.clone()),
            Kind::Any(shapes) => Kind::Any(shapes.iter().map(each).collect()),
            Kind::Join(shapes, reach) => Kind::Join(shapes.iter().map(each).collect(), reach),
            Kind::Cut(a, b, reach) => Kind::Cut(each(&a), b, reach),
            // One without bones moves with the other, whose end it says.
            Kind::Meet(a, b, reach) => match (a.is_pulled(), b.is_pulled()) {
                (true, false) => Kind::Meet(each(&a), b, reach),
                (false, true) => Kind::Meet(a, each(&b), reach),
                _ => Kind::Meet(each(&a), each(&b), reach),
            },
            Kind::Grow(a, by) => Kind::Grow(each(&a), by),
            Kind::Shell(a, thick) => Kind::Shell(each(&a), thick),
            Kind::Place(a, place) => Kind::Place(each(&a), place),
            Kind::Twist(a, about, rate) => Kind::Twist(each(&a), about, rate),
            Kind::Bumpy(a, noise, amount) => Kind::Bumpy(each(&a), noise, amount),
            Kind::Warp(a, noise, amount) => Kind::Warp(each(&a), noise, amount),
            Kind::Carved(a, pattern, deep) => Kind::Carved(each(&a), pattern, deep),
            Kind::Layer(a, own) => Kind::Layer(each(&a), own),
        };
        self.with(kind)
    }

    /// Whether any of it has a paint of its own.
    fn is_painted(&self) -> bool {
        self.has(&|layer| matches!(layer, Layer::Paint(_) | Layer::Ramp { .. }))
    }

    /// Whether it says what color it is, for what would say so under it.
    pub fn is_own_paint(&self) -> bool {
        self.is_painted()
    }

    /// Whether any of it has bones of its own.
    fn is_pulled(&self) -> bool {
        self.has(&|layer| matches!(layer, Layer::Pull { .. }))
    }

    /// Whether any of its layers, past what only cuts it, is one `asked` for.
    fn has(&self, asked: &impl Fn(&Layer) -> bool) -> bool {
        match &self.0.kind {
            Kind::Solid(..) => false,
            Kind::Any(shapes) | Kind::Join(shapes, _) => {
                shapes.iter().any(|shape| shape.has(asked))
            }
            Kind::Meet(a, b, _) => a.has(asked) || b.has(asked),
            Kind::Layer(a, layer) => asked(layer) || a.has(asked),
            Kind::Cut(a, ..)
            | Kind::Grow(a, _)
            | Kind::Shell(a, _)
            | Kind::Place(a, _)
            | Kind::Twist(a, ..)
            | Kind::Bumpy(a, ..)
            | Kind::Warp(a, ..)
            | Kind::Carved(a, ..) => a.has(asked),
        }
    }

    /// What a mesh of the shape shows at `p`, a point near its surface, which is `spot` in the model's
    /// space. A mesh has one surface, so painted roughness goes in steps of a tenth, a mesh each.
    pub(crate) fn finish(&self, p: Vec3, spot: &Spot) -> Finish {
        let mut finish = self.shown(p, spot);
        if finish.rough >= 0.0 {
            finish.surface.roughness = (finish.rough * 10.0).round() / 10.0;
        }
        finish
    }

    /// What the shape shows at `p`, a point near its surface, which is `spot` in the model's space.
    pub(crate) fn shown(&self, p: Vec3, spot: &Spot) -> Finish {
        let off = Spot { on: false, ..*spot };
        let spot = match &self.0.kind {
            Kind::Any(_) | Kind::Place(..) | Kind::Layer(..) => spot,
            _ => &off,
        };
        match &self.0.kind {
            Kind::Solid(_, line) => Finish {
                color: Vec3::splat(0.6),
                surface: Surface::default(),
                rough: -1.0,
                pull: Pull::default(),
                line: *line,
            },
            Kind::Any(shapes) => {
                // One of nothing is asked by a blend with it, which shows none of it.
                let Some(first) = shapes.first() else {
                    return Finish {
                        color: Vec3::ZERO,
                        surface: Surface::default(),
                        rough: -1.0,
                        pull: Pull::default(),
                        line: 0,
                    };
                };
                let mut near = (f32::INFINITY, first);
                if shapes.len() > 1 {
                    for shape in shapes {
                        let d = shape.at(p);
                        if d < near.0 {
                            near = (d, shape);
                        }
                    }
                }
                near.1.shown(p, spot)
            }
            Kind::Join(shapes, reach) => {
                let away: Vec<f32> = shapes.iter().map(|shape| shape.at(p)).collect();
                let (_, far) = melt(&mut away.clone(), *reach);
                let mut all = Mixed::default();
                for (shape, away) in shapes.iter().zip(away) {
                    let share = smooth((far - away) / reach);
                    if share > 0.0 {
                        all.add(share, shape.shown(p, spot));
                    }
                }
                all.whole().unwrap_or_else(|| shapes[0].shown(p, spot))
            }
            Kind::Meet(a, b, reach) => {
                let share = share(-a.at(p), -b.at(p), *reach);
                // One without paint says only where the other ends, and one without bones moves with it.
                let painted = match (a.is_painted(), b.is_painted()) {
                    (true, false) => Some(a),
                    (false, true) => Some(b),
                    _ => None,
                };
                let shown = match painted {
                    Some(painted) => {
                        let outer = if share > 0.5 { b } else { a };
                        Finish {
                            line: outer.shown(p, spot).line,
                            ..painted.shown(p, spot)
                        }
                    }
                    None => mixed(share, || a.shown(p, spot), || b.shown(p, spot)),
                };
                let pull = match (a.is_pulled(), b.is_pulled()) {
                    (true, false) => a.shown(p, spot).pull,
                    (false, true) => b.shown(p, spot).pull,
                    _ => shown.pull,
                };
                Finish { pull, ..shown }
            }
            Kind::Cut(a, b, reach) => {
                let share = share(-a.at(p), b.at(p), *reach);
                let cut = || {
                    let cutter = b.shown(p, spot);
                    if b.is_painted() {
                        // It moves with what it cuts.
                        let pull = a.shown(p, spot).pull;
                        return Finish { pull, ..cutter };
                    }
                    Finish {
                        line: cutter.line,
                        ..a.shown(p, spot)
                    }
                };
                mixed(share, || a.shown(p, spot), cut)
            }
            Kind::Place(a, place) => {
                let out = (place.back * spot.out).normalize_or(spot.out);
                a.shown(place.back * (p - place.offset), &Spot { out, ..*spot })
            }
            Kind::Twist(a, about, rate) => a.shown(untwist(p, *about, *rate), spot),
            Kind::Warp(a, noise, amount) => a.shown(noise.shift(p, *amount), spot),
            Kind::Grow(a, _) | Kind::Shell(a, _) | Kind::Bumpy(a, ..) | Kind::Carved(a, ..) => {
                a.shown(p, spot)
            }
            Kind::Layer(a, layer) => match &**layer {
                Layer::Settled {
                    coat,
                    reach,
                    strength,
                } => {
                    let mut finish = a.shown(p, spot);
                    // On a flat surface it's as far as it's asked from, and nearer where another is, or
                    // where it bends toward there.
                    let own = if spot.on { 0.0 } else { a.at(p) };
                    let away = a.at(p + spot.out * *reach) - own;
                    let closed = 1.0 - away / reach;
                    finish.wear(coat, smooth(closed * strength));
                    finish
                }
                layer => layer.over(a.shown(p, spot), p, spot),
            },
        }
    }
}

/// How much of the second of two joined distances a point shows, 0 to 1.
fn share(a: f32, b: f32, reach: f32) -> f32 {
    // Joined shapes' own colors meet over the blend, or in a line without one.
    let apart = join(a, b, 0.0);
    if reach <= 0.0 {
        return if b < a || apart.is_nan() { 1.0 } else { 0.0 };
    }
    smooth(0.5 + 0.5 * (a - b) / reach)
}

fn mixed(share: f32, a: impl FnOnce() -> Finish, b: impl FnOnce() -> Finish) -> Finish {
    if share <= 0.0 {
        return a();
    }
    if share >= 1.0 {
        return b();
    }
    let (a, b) = (a(), b());
    let most = if share > 0.5 { b } else { a };
    // Said by paint on either side, or a mesh would be split where plain ones blend.
    let rough = match a.rough >= 0.0 || b.rough >= 0.0 {
        true => a.roughness() + (b.roughness() - a.roughness()) * share,
        false => -1.0,
    };
    Finish {
        color: a.color + (b.color - a.color) * share,
        rough,
        pull: Pull::mixed([(a.pull, 1.0 - share), (b.pull, share)].into_iter()),
        ..most
    }
}

/// What several shapes show where they melt together.
#[derive(Default)]
struct Mixed {
    /// Each with its share, not yet of a whole of 1.
    all: Vec<(f32, Finish)>,
}

impl Mixed {
    fn add(&mut self, share: f32, finish: Finish) {
        self.all.push((share, finish));
    }

    /// All of them by their shares, or `None` for none. Its surface and line are those of the most.
    fn whole(self) -> Option<Finish> {
        let whole: f32 = self.all.iter().map(|(share, _)| share).sum();
        let mut most = *self.all.first()?;
        let rough = self.all.iter().any(|(_, finish)| finish.rough >= 0.0);
        let mut mixed = Finish {
            color: Vec3::ZERO,
            rough: if rough { 0.0 } else { -1.0 },
            ..most.1
        };
        for (share, finish) in &self.all {
            if *share > most.0 {
                most = (*share, *finish);
            }
            mixed.color += finish.color * (share / whole);
            // Said by paint on any side, or a mesh would be split where plain ones blend.
            if rough {
                mixed.rough += finish.roughness() * (share / whole);
            }
        }
        let pulls = self
            .all
            .iter()
            .map(|(share, finish)| (finish.pull, share / whole));
        Some(Finish {
            surface: most.1.surface,
            line: most.1.line,
            pull: Pull::mixed(pulls),
            ..mixed
        })
    }
}

/// 0 to 1, easing in and out.
pub(crate) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl Finish {
    pub(crate) fn roughness(&self) -> f32 {
        if self.rough >= 0.0 {
            self.rough
        } else {
            self.surface.roughness
        }
    }

    /// `share` of the way to `coat`.
    fn wear(&mut self, coat: &Coat, share: f32) {
        let share = share.clamp(0.0, 1.0);
        self.color += (coat.color - self.color) * share;
        if let Some(rough) = coat.rough
            && share > 0.0
        {
            self.rough = self.roughness() + (rough - self.roughness()) * share;
        }
    }
}

impl Layer {
    /// `finish` with this over it, at `p` in the shape's space.
    fn over(&self, mut finish: Finish, p: Vec3, spot: &Spot) -> Finish {
        let color = finish.color;
        let toward = |other: Vec3, share: f32| color + (other - color) * share.clamp(0.0, 1.0);
        match self {
            Self::Paint(color) => finish.color = *color,
            Self::Fade {
                axis,
                start,
                end,
                color,
            } => {
                let t = (p.dot(axis.unit()) - start) / (end - start);
                finish.color = toward(*color, smooth(t));
            }
            Self::Ramp {
                axis,
                start,
                end,
                foot,
                head,
            } => {
                let t = (p.dot(axis.unit()) - start) / (end - start);
                finish.color = *foot + (*head - *foot) * t.clamp(0.0, 1.0);
            }
            Self::Spot { shape, coat, soft } => {
                let share = smooth(0.5 - shape.at(p) / soft.max(1e-6));
                finish.wear(coat, share);
            }
            Self::Facing {
                way,
                coat,
                start,
                end,
            } => {
                let t = (spot.normal.dot(*way) - start) / (end - start);
                finish.wear(coat, smooth(t));
            }
            Self::Mottled {
                noise,
                amount,
                rough,
            } => {
                let by = noise.at(p);
                finish.color = (color * (1.0 + amount * by)).max(Vec3::ZERO);
                if *rough != 0.0 {
                    finish.rough = (finish.roughness() + rough * by).clamp(0.0, 1.0);
                }
            }
            Self::Patched {
                noise,
                coat,
                cover,
                soft,
            } => {
                let past = noise.at(p) * 1.4 - (1.0 - 2.0 * cover);
                finish.wear(coat, smooth(past / soft.max(1e-6) + 0.5));
            }
            Self::Lined { pattern, coat } => {
                finish.wear(coat, pattern.at(p, spot.out).0);
            }
            Self::Colored { pattern, colors } => {
                let own = pattern.at(p, spot.out).1 * (colors.len() - 1) as f32;
                let first = (own as usize).min(colors.len().saturating_sub(2));
                let next = colors[(first + 1).min(colors.len() - 1)];
                finish.color = colors[first] + (next - colors[first]) * (own - first as f32);
            }
            Self::Varied { pattern, amount } => {
                let own = pattern.at(p, spot.out).1 * 2.0 - 1.0;
                finish.color = (color * (1.0 + amount * own)).max(Vec3::ZERO);
            }
            Self::Hazed { color, amount } => finish.color = toward(*color, *amount),
            Self::Surface(surface) => {
                finish.surface = *surface;
                finish.rough = -1.0;
            }
            Self::Pull { bones, soft } => finish.pull = Pull::of(bones, spot.at, *soft),
            // `rigged` has found every name.
            Self::Bones { .. } | Self::Strewn | Self::Apart => {}
            // `shown` does it, which has the shape below.
            Self::Settled { .. } => {}
        }
        finish
    }
}
