//! What each point of a surface shows: its color, how it takes light, and the bones that move it.

use std::sync::Arc;

use gg_core::math::Vec3;

use crate::field::{join, untwist};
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
    Spot {
        shape: Shape,
        color: Vec3,
        soft: f32,
    },
    Facing {
        way: Vec3,
        color: Vec3,
        start: f32,
        end: f32,
    },
    Mottled {
        noise: Noise,
        amount: f32,
    },
    Patched {
        noise: Noise,
        color: Vec3,
        cover: f32,
        soft: f32,
    },
    Lined {
        pattern: Pattern,
        color: Vec3,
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
        soft: f32,
    },
    /// Bones found by name, each its number and its ends.
    Pull {
        bones: Vec<(u16, [Vec3; 2])>,
        soft: f32,
    },
}

/// What a point of a surface shows.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Finish {
    pub(crate) color: Vec3,
    pub(crate) surface: Surface,
    pub(crate) pull: Pull,
    /// The line that made the solid it's of.
    pub(crate) line: u32,
}

/// The four bones that move a point the most, and their shares, which add up to 1 or are all 0.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Pull(pub(crate) [(u16, f32); 4]);

impl Pull {
    /// Both, by `share` of `other`.
    fn mix(self, other: Self, share: f32) -> Self {
        let mut all = [(0_u16, 0.0_f32); 8];
        let mut count = 0;
        for (pull, by) in [(self, 1.0 - share), (other, share)] {
            for (bone, weight) in pull.0 {
                if weight <= 0.0 {
                    continue;
                }
                match all[..count].iter_mut().find(|(held, _)| *held == bone) {
                    Some((_, held)) => *held += weight * by,
                    None => {
                        all[count] = (bone, weight * by);
                        count += 1;
                    }
                }
            }
        }
        Self::most(&mut all[..count])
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
        let own = self.finish(at, &Spot::new(at, Vec3::Z)).pull;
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
}

impl Spot {
    pub(crate) fn new(at: Vec3, normal: Vec3) -> Self {
        Self {
            at,
            normal,
            out: normal,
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
            Ok::<_, String>(Some(Layer::Pull {
                bones: found.collect::<Result<_, _>>()?,
                soft: *soft,
            }))
        })?;
        if bones.iter().any(|bone| bone.shows == rig::Shows::Always) {
            // Below the others, so that a layer that names bones has its way.
            shape = shape.with_base(&Layer::Pull {
                bones: all(),
                soft: 0.12,
            });
        }
        Ok(shape)
    }

    /// The shape with `layer` right over each of its solids.
    fn with_base(&self, layer: &Layer) -> Self {
        let each = |shape: &Self| shape.with_base(layer);
        let kind = match self.0.kind.clone() {
            Kind::Solid(..) => return self.layered(layer.clone()),
            Kind::Any(shapes) => Kind::Any(shapes.iter().map(each).collect()),
            Kind::Join(a, b, reach) => Kind::Join(each(&a), each(&b), reach),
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
            Kind::Carved(a, pattern, deep) => Kind::Carved(each(&a), pattern, deep),
            Kind::Layer(a, own) => Kind::Layer(each(&a), own),
        };
        self.with(kind)
    }

    /// Whether any of it has a paint of its own.
    fn is_painted(&self) -> bool {
        self.has(&|layer| matches!(layer, Layer::Paint(_)))
    }

    /// Whether any of it has bones of its own.
    fn is_pulled(&self) -> bool {
        self.has(&|layer| matches!(layer, Layer::Pull { .. }))
    }

    /// Whether any of its layers, past what only cuts it, is one `asked` for.
    fn has(&self, asked: &impl Fn(&Layer) -> bool) -> bool {
        match &self.0.kind {
            Kind::Solid(..) => false,
            Kind::Any(shapes) => shapes.iter().any(|shape| shape.has(asked)),
            Kind::Join(a, b, _) | Kind::Meet(a, b, _) => a.has(asked) || b.has(asked),
            Kind::Layer(a, layer) => asked(layer) || a.has(asked),
            Kind::Cut(a, ..)
            | Kind::Grow(a, _)
            | Kind::Shell(a, _)
            | Kind::Place(a, _)
            | Kind::Twist(a, ..)
            | Kind::Bumpy(a, ..)
            | Kind::Carved(a, ..) => a.has(asked),
        }
    }

    /// What the shape shows at `p`, a point near its surface, which is `spot` in the model's space.
    pub(crate) fn finish(&self, p: Vec3, spot: &Spot) -> Finish {
        match &self.0.kind {
            Kind::Solid(_, line) => Finish {
                color: Vec3::splat(0.6),
                surface: Surface::default(),
                pull: Pull::default(),
                line: *line,
            },
            Kind::Any(shapes) => {
                // One of nothing is asked by a blend with it, which shows none of it.
                let Some(first) = shapes.first() else {
                    return Finish {
                        color: Vec3::ZERO,
                        surface: Surface::default(),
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
                near.1.finish(p, spot)
            }
            Kind::Join(a, b, reach) => {
                let share = share(a.at(p), b.at(p), *reach);
                mixed(share, || a.finish(p, spot), || b.finish(p, spot))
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
                            line: outer.finish(p, spot).line,
                            ..painted.finish(p, spot)
                        }
                    }
                    None => mixed(share, || a.finish(p, spot), || b.finish(p, spot)),
                };
                let pull = match (a.is_pulled(), b.is_pulled()) {
                    (true, false) => a.finish(p, spot).pull,
                    (false, true) => b.finish(p, spot).pull,
                    _ => shown.pull,
                };
                Finish { pull, ..shown }
            }
            Kind::Cut(a, b, reach) => {
                let share = share(-a.at(p), b.at(p), *reach);
                let cut = || {
                    let cutter = b.finish(p, spot);
                    if b.is_painted() {
                        // It moves with what it cuts.
                        let pull = a.finish(p, spot).pull;
                        return Finish { pull, ..cutter };
                    }
                    Finish {
                        line: cutter.line,
                        ..a.finish(p, spot)
                    }
                };
                mixed(share, || a.finish(p, spot), cut)
            }
            Kind::Place(a, place) => {
                let out = (place.back * spot.out).normalize_or(spot.out);
                a.finish(place.back * (p - place.offset), &Spot { out, ..*spot })
            }
            Kind::Twist(a, about, rate) => a.finish(untwist(p, *about, *rate), spot),
            Kind::Grow(a, _) | Kind::Shell(a, _) | Kind::Bumpy(a, ..) | Kind::Carved(a, ..) => {
                a.finish(p, spot)
            }
            Kind::Layer(a, layer) => layer.over(a.finish(p, spot), p, spot),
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
    Finish {
        color: a.color + (b.color - a.color) * share,
        pull: a.pull.mix(b.pull, share),
        ..most
    }
}

/// 0 to 1, easing in and out.
pub(crate) fn smooth(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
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
            Self::Spot { shape, color, soft } => {
                let share = smooth(0.5 - shape.at(p) / soft.max(1e-6));
                finish.color = toward(*color, share);
            }
            Self::Facing {
                way,
                color,
                start,
                end,
            } => {
                let t = (spot.normal.dot(*way) - start) / (end - start);
                finish.color = toward(*color, smooth(t));
            }
            Self::Mottled { noise, amount } => {
                finish.color = (color * (1.0 + amount * noise.at(p))).max(Vec3::ZERO);
            }
            Self::Patched {
                noise,
                color,
                cover,
                soft,
            } => {
                let past = noise.at(p) * 1.4 - (1.0 - 2.0 * cover);
                finish.color = toward(*color, smooth(past / soft.max(1e-6) + 0.5));
            }
            Self::Lined { pattern, color } => {
                finish.color = toward(*color, pattern.at(p, spot.out).0);
            }
            Self::Varied { pattern, amount } => {
                let own = pattern.at(p, spot.out).1 * 2.0 - 1.0;
                finish.color = (color * (1.0 + amount * own)).max(Vec3::ZERO);
            }
            Self::Hazed { color, amount } => finish.color = toward(*color, *amount),
            Self::Surface(surface) => finish.surface = *surface,
            Self::Pull { bones, soft } => finish.pull = Pull::of(bones, spot.at, *soft),
            // `rigged` has found every name.
            Self::Bones { .. } | Self::Strewn | Self::Apart => {}
        }
        finish
    }
}
