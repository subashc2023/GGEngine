//! Solids, and what combines them into others.

use std::sync::Arc;

use gg_core::math::{Mat3, Quat, Vec2, Vec3, Vec4, Vec4Swizzles as _, to_radians};

use crate::facets::{Faceted, Shading, Sided};
use crate::finish::{Coat, Layer, Surface};
use crate::lot::{Lot, Share};
use crate::noise::{Noise, Pattern};

/// One of a model's axes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    pub(crate) fn unit(self) -> Vec3 {
        [Vec3::X, Vec3::Y, Vec3::Z][self as usize]
    }

    /// The axes across a flat outline that lies square to this one, right then up.
    pub(crate) fn plane(self) -> [Vec3; 2] {
        match self {
            Self::X => [Vec3::Y, Vec3::Z],
            Self::Y => [Vec3::X, Vec3::Z],
            Self::Z => [Vec3::X, Vec3::Y],
        }
    }
}

/// A solid: a distance function, below 0 inside, with its paint, surface and bones.
///
/// It's shared, so a copy is cheap. Each method gives a new one.
#[derive(Clone, Debug)]
pub struct Shape(pub(crate) Arc<Node>);

#[derive(Debug)]
pub(crate) struct Node {
    pub(crate) kind: Kind,
    /// Corners of a box that holds it.
    pub(crate) low: Vec3,
    pub(crate) high: Vec3,
}

#[derive(Clone, Debug)]
pub(crate) enum Kind {
    /// A solid, and the line of the file that made it.
    Solid(Solid, u32),
    /// All of them, meeting in creases.
    Any(Vec<Shape>),
    /// Both, melted together within a reach.
    Join(Shape, Shape, f32),
    /// The first without the second.
    Cut(Shape, Shape, f32),
    /// Where both are.
    Meet(Shape, Shape, f32),
    /// Larger all round by so many metres.
    Grow(Shape, f32),
    /// A shell this thick, inside its surface.
    Shell(Shape, f32),
    Place(Shape, Place),
    /// Turned about the vertical through a point, by so many radians a metre up.
    Twist(Shape, Vec2, f32),
    /// Its surface pushed out and in by up to so many metres of noise.
    Bumpy(Shape, Noise, f32),
    /// Its space bent by noise, by up to so many metres each way.
    Warp(Shape, Noise, f32),
    /// A pattern's gaps cut this deep.
    Carved(Shape, Pattern, f32),
    Layer(Shape, Arc<Layer>),
}

/// How a shape is moved, turned, sized or mirrored.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Place {
    /// From where it's shown, less `offset`, to where it was made.
    pub(crate) back: Mat3,
    pub(crate) offset: Vec3,
    /// What a distance there is worth here.
    pub(crate) scale: f32,
}

#[derive(Clone, Debug)]
pub(crate) enum Solid {
    Sphere {
        at: Vec3,
        radius: f32,
    },
    Ellipsoid {
        at: Vec3,
        radii: Vec3,
    },
    Block {
        at: Vec3,
        half: Vec3,
        rounded: f32,
    },
    /// Limbs, each from one point and radius to another.
    Tube(Vec<[Vec4; 2]>),
    /// A cylinder or cone with flat ends.
    Cylinder {
        a: Vec3,
        b: Vec3,
        radii: Vec2,
        rounded: f32,
    },
    Torus {
        at: Vec3,
        radius: f32,
        thick: f32,
        axis: Axis,
    },
    /// An outline of radius and height, turned round the vertical.
    Lathe {
        at: Vec3,
        outline: Vec<Vec2>,
        rounded: f32,
    },
    /// An outline with a thickness, its edge thinned over `bevel`.
    Slab {
        at: Vec3,
        outline: Vec<Vec2>,
        half: f32,
        bevel: f32,
        rounded: f32,
        axis: Axis,
        shading: Shading,
    },
    /// A box with cut edges.
    Faceted(Faceted),
    /// An outline turned in flat sides.
    Sided(Sided),
    /// Ground that goes on past a piece's sides, or a share of it.
    Lot(Lot, Share),
}

impl Shape {
    fn new(kind: Kind, low: Vec3, high: Vec3) -> Self {
        Self(Arc::new(Node { kind, low, high }))
    }

    /// `kind` within a box, past which a surface that goes on is left open.
    pub(crate) fn boxed(kind: Kind, low: Vec3, high: Vec3) -> Self {
        Self::new(kind, low, high)
    }

    /// Whether it holds no solid.
    pub fn is_nothing(&self) -> bool {
        matches!(&self.0.kind, Kind::Any(shapes) if shapes.is_empty())
    }

    /// The same shape made of another tree, within the same box.
    pub(crate) fn with(&self, kind: Kind) -> Self {
        Self::new(kind, self.0.low, self.0.high)
    }

    /// Corners of a box that holds it.
    pub fn bounds(&self) -> (Vec3, Vec3) {
        (self.0.low, self.0.high)
    }

    /// A ball. `line` is where the file made it, for findings.
    pub fn sphere(at: Vec3, radius: f32, line: u32) -> Self {
        let solid = Solid::Sphere { at, radius };
        Self::new(Kind::Solid(solid, line), at - radius, at + radius)
    }

    pub fn ellipsoid(at: Vec3, radii: Vec3, line: u32) -> Self {
        let solid = Solid::Ellipsoid { at, radii };
        Self::new(Kind::Solid(solid, line), at - radii, at + radii)
    }

    /// A box `size` metres long each way, its edges `rounded`.
    pub fn block(at: Vec3, size: Vec3, rounded: f32, line: u32) -> Self {
        let half = size / 2.0;
        let rounded = rounded.clamp(0.0, half.min_element());
        let solid = Solid::Block { at, half, rounded };
        Self::new(Kind::Solid(solid, line), at - half, at + half)
    }

    /// A limb through `points`, each a place and a radius.
    ///
    /// # Panics
    ///
    /// - With no points.
    pub fn tube(points: &[Vec4], line: u32) -> Self {
        let last = points[points.len() - 1];
        let mut limbs: Vec<[Vec4; 2]> = points.windows(2).map(|pair| [pair[0], pair[1]]).collect();
        if limbs.is_empty() {
            limbs.push([last, last]);
        }
        let (mut low, mut high) = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for point in points {
            low = low.min(point.xyz() - point.w);
            high = high.max(point.xyz() + point.w);
        }
        Self::new(Kind::Solid(Solid::Tube(limbs), line), low, high)
    }

    /// A cylinder from `a` to `b` with flat ends, or a cone of `radii` there.
    pub fn cylinder(a: Vec3, b: Vec3, radii: Vec2, rounded: f32, line: u32) -> Self {
        let along = (b - a).normalize_or(Vec3::Z);
        let most = radii.max_element();
        // A disk reaches less along its own axis.
        let reach = (Vec3::ONE - along * along).max(Vec3::ZERO);
        let reach = Vec3::new(reach.x.sqrt(), reach.y.sqrt(), reach.z.sqrt());
        let rounded = rounded.clamp(0.0, radii.max_element().min((b - a).length() / 2.0));
        let solid = Solid::Cylinder {
            a,
            b,
            radii,
            rounded,
        };
        let low = (a - reach * radii.x).min(b - reach * radii.y);
        let high = (a + reach * radii.x).max(b + reach * radii.y);
        let slack = most * 1e-3;
        Self::new(Kind::Solid(solid, line), low - slack, high + slack)
    }

    /// A ring `radius` round of a tube `thick` in radius, its hole along `axis`.
    pub fn torus(at: Vec3, radius: f32, thick: f32, axis: Axis, line: u32) -> Self {
        let reach = Vec3::splat(radius + thick) - axis.unit() * radius;
        let solid = Solid::Torus {
            at,
            radius,
            thick,
            axis,
        };
        Self::new(Kind::Solid(solid, line), at - reach, at + reach)
    }

    /// A closed outline of radii and heights turned round the vertical through `at`.
    pub fn lathe(at: Vec3, outline: Vec<Vec2>, rounded: f32, line: u32) -> Self {
        let (low, high) = around(&outline);
        let reach = high.x + rounded;
        let solid = Solid::Lathe {
            at,
            outline,
            rounded,
        };
        Self::new(
            Kind::Solid(solid, line),
            at + Vec3::new(-reach, -reach, low.y - rounded),
            at + Vec3::new(reach, reach, high.y + rounded),
        )
    }

    /// A closed outline `thick` metres through, square to `axis` and centered on `at`. Its edge
    /// thins to nothing over `bevel` metres, as a blade's does.
    pub fn slab(
        at: Vec3,
        outline: Vec<Vec2>,
        thick: f32,
        bevel: f32,
        rounded: f32,
        axis: Axis,
        line: u32,
    ) -> Self {
        let (low, high) = around(&outline);
        let [right, up] = axis.plane();
        let half = thick / 2.0;
        let solid = Solid::Slab {
            at,
            outline,
            half,
            bevel,
            rounded: rounded.clamp(0.0, half),
            axis,
            shading: Shading::Usual,
        };
        let through = axis.unit() * half;
        Self::new(
            Kind::Solid(solid, line),
            at + right * low.x + up * low.y - through,
            at + right * high.x + up * high.y + through,
        )
    }

    /// A box whose edges are cut `by` metres in, each in so many `facets`: 1 is a chamfer, and more
    /// stand for a round.
    pub fn faceted(
        at: Vec3,
        size: Vec3,
        by: f32,
        facets: u32,
        shading: Shading,
        line: u32,
    ) -> Self {
        let half = size / 2.0;
        let solid = Solid::Faceted(Faceted::new(at, half, by, facets, shading));
        Self::new(Kind::Solid(solid, line), at - half, at + half)
    }

    /// A closed outline of radii and heights along the line from `at` toward `along`, turned in
    /// `sides` flat sides. Its corners are at the radii, one of them turned `degrees` round.
    pub fn sided(
        at: Vec3,
        along: Vec3,
        outline: Vec<Vec2>,
        [sides, degrees]: [f32; 2],
        shading: Shading,
        line: u32,
    ) -> Self {
        let along = along.normalize_or(Vec3::Z);
        // Its first corner is up, or to the front where it stands upright.
        let first = if along.z.abs() > 0.99 {
            Vec3::NEG_Y
        } else {
            Vec3::Z
        };
        let first = (first - along * first.dot(along)).normalize_or(Vec3::X);
        let first = Quat::from_axis_angle(along, to_radians(degrees)) * first;
        let turn = Mat3::from_cols(first, along.cross(first), along);
        let sided = Sided::new(at, turn, outline, sides as u32, shading);
        let corners = (0..sided.sides).flat_map(|side| {
            let round = Quat::from_axis_angle(along, to_radians(360.0 / sides * side as f32));
            let outline = &sided.outline;
            outline
                .iter()
                .map(move |p| at + round * first * p.x + along * p.y)
        });
        let (low, high) = corners.fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), at| {
            (low.min(at), high.max(at))
        });
        Self::new(Kind::Solid(Solid::Sided(sided), line), low, high)
    }

    /// A slab's edges lit so. Other solids stay as they are.
    pub fn shaded(&self, by: Shading) -> Self {
        let Kind::Solid(solid, line) = &self.0.kind else {
            return self.clone();
        };
        let mut solid = solid.clone();
        if let Solid::Slab { shading, .. } = &mut solid {
            *shading = by;
        }
        self.with(Kind::Solid(solid, *line))
    }

    /// Corners of the box round what's left of it where it's cut level, as an artist measures it.
    ///
    /// [`bounds`](Self::bounds) keeps the box of the whole, which sets a model's step.
    pub fn extent(&self) -> (Vec3, Vec3) {
        let bounds = self.bounds();
        match &self.0.kind {
            Kind::Layer(a, _) => a.extent(),
            Kind::Any(shapes) if !shapes.is_empty() => shapes.iter().map(Self::extent).fold(
                (Vec3::INFINITY, Vec3::NEG_INFINITY),
                |(low, high), (from, to)| (low.min(from), high.max(to)),
            ),
            Kind::Place(a, place) => {
                let ((low, high), there) = (a.extent(), place.back.inverse());
                let corners = (0..8).map(|corner| {
                    let to = [1, 2, 4].map(|bit| if corner & bit == 0 { 0.0 } else { 1.0 });
                    there * (low + (high - low) * Vec3::from(to)) + place.offset
                });
                corners.fold((Vec3::INFINITY, Vec3::NEG_INFINITY), |(low, high), at| {
                    (low.min(at), high.max(at))
                })
            }
            Kind::Cut(a, b, _) => {
                let (mut low, mut high) = a.extent();
                let Kind::Solid(Solid::Block { .. }, _) = &b.0.kind else {
                    return (low, high);
                };
                // A box takes off an end where it spans the shape both other ways.
                let (from, to) = b.bounds();
                for axis in 0..3 {
                    let others = [(axis + 1) % 3, (axis + 2) % 3];
                    if others
                        .iter()
                        .all(|&i| from[i] <= low[i] && to[i] >= high[i])
                    {
                        if from[axis] <= low[axis] && to[axis] < high[axis] {
                            low[axis] = low[axis].max(to[axis]);
                        } else if to[axis] >= high[axis] && from[axis] > low[axis] {
                            high[axis] = high[axis].min(from[axis]);
                        }
                    }
                }
                (low, high)
            }
            _ => bounds,
        }
    }

    /// Whether any of it is given in facets or sides, which are its faces at any step.
    pub(crate) fn is_faceted(&self) -> bool {
        let mut found = false;
        self.solids(false, &mut |solid, _, _| {
            found |= match solid {
                Solid::Faceted(_) | Solid::Sided(_) => true,
                Solid::Slab { shading, .. } => *shading != Shading::Usual,
                _ => false,
            };
        });
        found
    }

    /// Both, meeting in a crease.
    pub fn with_also(&self, other: &Self) -> Self {
        let mut all = Vec::new();
        for shape in [self, other] {
            match &shape.0.kind {
                Kind::Any(shapes) => all.extend(shapes.iter().cloned()),
                _ => all.push(shape.clone()),
            }
        }
        Self::any(all)
    }

    /// All of `shapes`, meeting in creases. None of them is nothing, which every method keeps so.
    pub fn any(shapes: Vec<Self>) -> Self {
        let low = shapes
            .iter()
            .fold(Vec3::INFINITY, |low, s| low.min(s.0.low));
        let high = (shapes.iter()).fold(Vec3::NEG_INFINITY, |high, s| high.max(s.0.high));
        Self::new(Kind::Any(shapes), low, high)
    }

    /// All of `shapes`, each with a surface of its own: what touches as it's made and moves apart,
    /// such as a sleeve and the coat's side, which one surface would tear between.
    ///
    /// What's done to it is done to each. What it's joined to joins the first.
    pub fn apart(shapes: Vec<Self>) -> Self {
        Self::any(shapes).layered(Layer::Apart)
    }

    /// The shapes with a surface each that make this up: itself, unless it holds some
    /// [`apart`](Self::apart).
    pub(crate) fn pieces(&self) -> Vec<Self> {
        let each = |a: &Self, kind: &dyn Fn(Self) -> Kind| -> Option<Vec<Self>> {
            let pieces = a.pieces();
            let several = pieces.len() > 1;
            several.then(|| pieces.into_iter().map(|a| self.with(kind(a))).collect())
        };
        // The first of each of several stay joined, and their others are apart.
        let joined = |shapes: &[&Self], kind: &dyn Fn(Vec<Self>) -> Kind| {
            let (mut firsts, mut others) = (Vec::new(), Vec::new());
            for shape in shapes {
                let mut pieces = shape.pieces().into_iter();
                firsts.extend(pieces.next());
                others.extend(pieces);
            }
            let several = !others.is_empty();
            several.then(|| [vec![self.with(kind(firsts))], others].concat())
        };
        let apart = match &self.0.kind {
            Kind::Layer(a, layer) if matches!(**layer, Layer::Apart) => match &a.0.kind {
                Kind::Any(shapes) => Some(shapes.iter().flat_map(Self::pieces).collect()),
                _ => None,
            },
            Kind::Solid(..) => None,
            Kind::Any(shapes) => joined(&shapes.iter().collect::<Vec<_>>(), &Kind::Any),
            Kind::Join(a, b, reach) => joined(&[a, b], &|mut two| {
                let b = two.pop().expect("each has a first piece");
                Kind::Join(two.pop().expect("each has a first piece"), b, *reach)
            }),
            Kind::Cut(a, b, reach) => each(a, &|a| Kind::Cut(a, b.clone(), *reach)),
            Kind::Meet(a, b, reach) => each(a, &|a| Kind::Meet(a, b.clone(), *reach)),
            Kind::Grow(a, by) => each(a, &|a| Kind::Grow(a, *by)),
            Kind::Shell(a, thick) => each(a, &|a| Kind::Shell(a, *thick)),
            Kind::Place(a, place) => each(a, &|a| Kind::Place(a, *place)),
            Kind::Twist(a, about, rate) => each(a, &|a| Kind::Twist(a, *about, *rate)),
            Kind::Bumpy(a, noise, amount) => each(a, &|a| Kind::Bumpy(a, *noise, *amount)),
            Kind::Warp(a, noise, amount) => each(a, &|a| Kind::Warp(a, *noise, *amount)),
            Kind::Carved(a, pattern, deep) => each(a, &|a| Kind::Carved(a, *pattern, *deep)),
            Kind::Layer(a, layer) => each(a, &|a| Kind::Layer(a, layer.clone())),
        };
        apart.unwrap_or_else(|| vec![self.clone()])
    }

    /// Both, melted together where they're within `reach` metres.
    pub fn blend(&self, other: &Self, reach: f32) -> Self {
        if reach <= 0.0 || self.is_nothing() || other.is_nothing() {
            return self.with_also(other);
        }
        let low = self.0.low.min(other.0.low) - reach / 4.0;
        let high = self.0.high.max(other.0.high) + reach / 4.0;
        Self::new(Kind::Join(self.clone(), other.clone(), reach), low, high)
    }

    /// This without `other`, the edge rounded over `reach` metres. A painted `other` colors what it
    /// cuts.
    pub fn cut(&self, other: &Self, reach: f32) -> Self {
        if self.is_nothing() || other.is_nothing() {
            return self.clone();
        }
        self.with(Kind::Cut(self.clone(), other.clone(), reach.max(0.0)))
    }

    /// Where both are.
    pub fn meet(&self, other: &Self, reach: f32) -> Self {
        if self.is_nothing() || other.is_nothing() {
            return Self::any(Vec::new());
        }
        let low = self.0.low.max(other.0.low);
        let high = self.0.high.min(other.0.high);
        let kind = Kind::Meet(self.clone(), other.clone(), reach.max(0.0));
        Self::new(kind, low, high)
    }

    /// This `by` metres larger all round; below 0, smaller.
    pub fn grown(&self, by: f32) -> Self {
        let kind = Kind::Grow(self.clone(), by);
        let by = by.max(0.0);
        Self::new(kind, self.0.low - by, self.0.high + by)
    }

    /// Its skin alone, `thick` metres of it, inside its surface: a pot, a hood, a helmet.
    pub fn hollow(&self, thick: f32) -> Self {
        self.with(Kind::Shell(self.clone(), thick))
    }

    fn placed(&self, there: Mat3, offset: Vec3) -> Self {
        if self.is_nothing() {
            return self.clone();
        }
        let (low, high) = self.bounds();
        let (middle, half) = ((low + high) / 2.0, (high - low) / 2.0);
        let middle = there * middle + offset;
        // The box round the turned one.
        let half =
            there.x_axis.abs() * half.x + there.y_axis.abs() * half.y + there.z_axis.abs() * half.z;
        let sizes = [there.x_axis, there.y_axis, there.z_axis].map(Vec3::length);
        let place = Place {
            back: there.inverse(),
            offset,
            scale: sizes[0].min(sizes[1]).min(sizes[2]),
        };
        Self::new(
            Kind::Place(self.clone(), place),
            middle - half,
            middle + half,
        )
    }

    pub fn moved(&self, by: Vec3) -> Self {
        self.placed(Mat3::IDENTITY, by)
    }

    /// Turned `degrees` counterclockwise about the line along `axis` through `about`, seen from the
    /// axis's far end.
    pub fn turned(&self, axis: Axis, degrees: f32, about: Vec3) -> Self {
        let turn = Mat3::from_quat(Quat::from_axis_angle(axis.unit(), to_radians(degrees)));
        self.placed(turn, about - turn * about)
    }

    /// Sized by `by` along each axis, from `about`.
    pub fn scaled(&self, by: Vec3, about: Vec3) -> Self {
        self.placed(Mat3::from_diagonal(by), about - by * about)
    }

    /// This and its mirror image across the plane through the origin square to `axis`. Across x, a
    /// bone named `arm.l` holds the image as `arm.r`.
    pub fn mirrored(&self, axis: Axis) -> Self {
        let image = match axis {
            Axis::X => self.renamed(),
            Axis::Y | Axis::Z => self.clone(),
        };
        let across = Mat3::from_diagonal(Vec3::ONE - axis.unit() * 2.0);
        self.with_also(&image.placed(across, Vec3::ZERO))
    }

    /// `count` of it, each `step` from the last.
    pub fn repeated(&self, step: Vec3, count: u32) -> Self {
        let copies = (0..count.max(1)).map(|at| self.moved(step * at as f32));
        Self::any(copies.collect())
    }

    /// `count` of it, evenly round the line along `axis` through `about`.
    pub fn around(&self, count: u32, axis: Axis, about: Vec3) -> Self {
        let count = count.max(1);
        let each = 360.0 / count as f32;
        let copies = (0..count).map(|at| self.turned(axis, each * at as f32, about));
        Self::any(copies.collect())
    }

    /// Twisted about the vertical through `about` by `degrees` a metre up.
    pub fn twisted(&self, degrees: f32, about: Vec2) -> Self {
        if self.is_nothing() {
            return self.clone();
        }
        let (low, high) = self.bounds();
        let away = (low.truncate() - about)
            .abs()
            .max((high.truncate() - about).abs());
        let reach = away.length();
        let kind = Kind::Twist(self.clone(), about, to_radians(degrees));
        Self::new(
            kind,
            Vec3::new(about.x - reach, about.y - reach, low.z),
            Vec3::new(about.x + reach, about.y + reach, high.z),
        )
    }

    /// Its surface pushed in and out by up to `amount` metres of `noise`.
    pub fn bumpy(&self, noise: Noise, amount: f32) -> Self {
        let kind = Kind::Bumpy(self.clone(), noise, amount);
        let amount = amount.abs();
        Self::new(kind, self.0.low - amount, self.0.high + amount)
    }

    /// Bent by `noise`, each point by up to `amount` metres each way: crooked edges, chipped corners.
    pub fn warped(&self, noise: Noise, amount: f32) -> Self {
        if self.is_nothing() {
            return self.clone();
        }
        let kind = Kind::Warp(self.clone(), noise, amount);
        let amount = amount.abs();
        Self::new(kind, self.0.low - amount, self.0.high + amount)
    }

    /// The gaps of `pattern` cut `deep` metres into it.
    pub fn carved(&self, pattern: Pattern, deep: f32) -> Self {
        self.with(Kind::Carved(self.clone(), pattern, deep.max(0.0)))
    }

    pub(crate) fn layered(&self, layer: Layer) -> Self {
        self.with(Kind::Layer(self.clone(), Arc::new(layer)))
    }

    /// All of it `color`, linear RGB, over what it had.
    pub fn paint(&self, color: Vec3) -> Self {
        self.layered(Layer::Paint(color))
    }

    /// Toward `color` along `axis`, from none at `start` metres to whole at `end`.
    pub fn fade(&self, axis: Axis, start: f32, end: f32, color: Vec3) -> Self {
        self.layered(Layer::Fade {
            axis,
            start,
            end,
            color,
        })
    }

    /// All of it from `foot` at `start` metres along `axis` to `head` at `end`, evenly.
    pub fn ramp(&self, axis: Axis, [start, end]: [f32; 2], [foot, head]: [Vec3; 2]) -> Self {
        self.layered(Layer::Ramp {
            axis,
            start,
            end,
            foot,
            head,
        })
    }

    /// `coat` inside `shape`, its edge `soft` metres wide.
    pub fn spot(&self, shape: &Self, coat: impl Into<Coat>, soft: f32) -> Self {
        if shape.is_nothing() {
            return self.clone();
        }
        self.layered(Layer::Spot {
            shape: shape.clone(),
            coat: coat.into(),
            soft,
        })
    }

    /// `coat` where the surface faces `way`: from none where the cosine between them is `start` to
    /// whole at `end`.
    pub fn facing(&self, way: Vec3, coat: impl Into<Coat>, start: f32, end: f32) -> Self {
        self.layered(Layer::Facing {
            way: way.normalize_or(Vec3::Z),
            coat: coat.into(),
            start,
            end,
        })
    }

    /// Lighter and darker by up to `amount` of itself, in `noise`.
    pub fn mottled(&self, noise: Noise, amount: f32) -> Self {
        self.mottled_rough(noise, amount, 0.0)
    }

    /// Like [`mottled`](Self::mottled), and rougher and smoother with it by up to `rough`.
    pub fn mottled_rough(&self, noise: Noise, amount: f32, rough: f32) -> Self {
        self.layered(Layer::Mottled {
            noise,
            amount,
            rough,
        })
    }

    /// `coat` where the surface is closed in within `reach` metres, as dirt settles: hollows, joints, and
    /// where a thing meets the ground. A `strength` over 1 fills shallower ones.
    pub fn settled(&self, coat: impl Into<Coat>, reach: f32, strength: f32) -> Self {
        self.layered(Layer::Settled {
            coat: coat.into(),
            reach,
            strength,
        })
    }

    /// `coat` where the surface stands out within `reach` metres, as wear shows: edges, corners, tops of
    /// bumps. A `strength` over 1 wears blunter ones.
    pub fn worn(&self, coat: impl Into<Coat>, reach: f32, strength: f32) -> Self {
        self.layered(Layer::Settled {
            coat: coat.into(),
            reach: -reach,
            strength,
        })
    }

    /// `coat` in patches of `noise` over about `cover` of the surface, their edges `soft`.
    pub fn patched(&self, noise: Noise, coat: impl Into<Coat>, cover: f32, soft: f32) -> Self {
        self.layered(Layer::Patched {
            noise,
            coat: coat.into(),
            cover,
            soft,
        })
    }

    /// `coat` in the gaps of `pattern`.
    pub fn lined(&self, pattern: Pattern, coat: impl Into<Coat>) -> Self {
        self.layered(Layer::Lined {
            pattern,
            coat: coat.into(),
        })
    }

    /// Each piece of `pattern` a color between two neighbors of `colors`.
    pub fn colored(&self, pattern: Pattern, colors: Vec<Vec3>) -> Self {
        self.layered(Layer::Colored { pattern, colors })
    }

    /// Each piece of `pattern` lighter or darker by up to `amount` of itself.
    pub fn varied(&self, pattern: Pattern, amount: f32) -> Self {
        self.layered(Layer::Varied { pattern, amount })
    }

    /// All of it `amount` toward `color`, as air fades what's far.
    pub fn hazed(&self, color: Vec3, amount: f32) -> Self {
        self.layered(Layer::Hazed { color, amount })
    }

    /// How it takes light.
    pub fn surface(&self, surface: Surface) -> Self {
        self.layered(Layer::Surface(surface))
    }

    /// Has the bones named move it: one of them whole, or several, each vertex by those nearest.
    /// `soft` is how far in metres past the nearest bone others still pull.
    pub fn bone(&self, names: Vec<Arc<str>>, soft: f32) -> Self {
        self.layered(Layer::Bones { names, soft })
    }

    /// Its tree with each layer changed by `change`, which leaves out a layer it answers `None` for.
    pub(crate) fn relayered<E>(
        &self,
        change: &impl Fn(&Layer) -> Result<Option<Layer>, E>,
    ) -> Result<Self, E> {
        let each = |shape: &Self| shape.relayered(change);
        let kind = match &self.0.kind {
            Kind::Solid(..) => return Ok(self.clone()),
            Kind::Any(shapes) => Kind::Any(shapes.iter().map(each).collect::<Result<_, E>>()?),
            Kind::Join(a, b, reach) => Kind::Join(each(a)?, each(b)?, *reach),
            Kind::Cut(a, b, reach) => Kind::Cut(each(a)?, each(b)?, *reach),
            Kind::Meet(a, b, reach) => Kind::Meet(each(a)?, each(b)?, *reach),
            Kind::Grow(a, by) => Kind::Grow(each(a)?, *by),
            Kind::Shell(a, thick) => Kind::Shell(each(a)?, *thick),
            Kind::Place(a, place) => Kind::Place(each(a)?, *place),
            Kind::Twist(a, about, rate) => Kind::Twist(each(a)?, *about, *rate),
            Kind::Bumpy(a, noise, amount) => Kind::Bumpy(each(a)?, *noise, *amount),
            Kind::Warp(a, noise, amount) => Kind::Warp(each(a)?, *noise, *amount),
            Kind::Carved(a, pattern, deep) => Kind::Carved(each(a)?, *pattern, *deep),
            Kind::Layer(a, layer) => match change(layer)? {
                Some(layer) => Kind::Layer(each(a)?, Arc::new(layer)),
                None => return each(a),
            },
        };
        Ok(self.with(kind))
    }

    /// Where a line from `from` going `way` first meets its surface, or `None` if it never does.
    pub fn touched(&self, from: Vec3, way: Vec3) -> Option<Vec3> {
        let (low, high) = self.bounds();
        let way = way.try_normalize()?;
        let long = (from - (low + high) / 2.0).length() + (high - low).length();
        let mut far = 0.0;
        // Distances may be a little over in blends, so each step is short of its own.
        for _ in 0..400 {
            let away = self.at(from + way * far);
            if away < 1e-4 {
                return Some(from + way * far);
            }
            far += (away * 0.6).max(1e-4);
            if far > long {
                break;
            }
        }
        None
    }

    /// The same shape, its bones named `.l` and `.r` changed places.
    fn renamed(&self) -> Self {
        let swap = |layer: &Layer| {
            Ok::<_, std::convert::Infallible>(Some(match layer {
                Layer::Bones { names, soft } => Layer::Bones {
                    names: names.iter().map(|name| other_side(name)).collect(),
                    soft: *soft,
                },
                layer => layer.clone(),
            }))
        };
        match self.relayered(&swap) {
            Ok(shape) => shape,
            Err(never) => match never {},
        }
    }

    /// The spacing to mesh it at where a model's is `step`: finer, down to a quarter, for a part with
    /// something thinner than two and a half steps, such as a strap or a handle.
    pub(crate) fn fit_step(&self, step: f32) -> f32 {
        let mut thinnest = f32::INFINITY;
        self.solids(false, &mut |solid, cuts, _| {
            if !cuts {
                thinnest = thinnest.min(solid.thinnest());
            }
        });
        step.min((thinnest / 2.5).max(step / 4.0))
    }

    /// Calls `each` with every solid it's made of, whether it cuts, and its line.
    pub(crate) fn solids(&self, cuts: bool, each: &mut impl FnMut(&Solid, bool, u32)) {
        match &self.0.kind {
            Kind::Solid(solid, line) => each(solid, cuts, *line),
            Kind::Any(shapes) => {
                for shape in shapes {
                    shape.solids(cuts, each);
                }
            }
            Kind::Cut(a, b, _) => {
                a.solids(cuts, each);
                b.solids(!cuts, each);
            }
            Kind::Join(a, b, _) | Kind::Meet(a, b, _) => {
                a.solids(cuts, each);
                b.solids(cuts, each);
            }
            Kind::Grow(a, _)
            | Kind::Shell(a, _)
            | Kind::Place(a, _)
            | Kind::Twist(a, ..)
            | Kind::Bumpy(a, ..)
            | Kind::Warp(a, ..)
            | Kind::Carved(a, ..)
            | Kind::Layer(a, _) => a.solids(cuts, each),
        }
    }
}

impl Shape {
    /// Calls `each` with the line of every solid that others are only met with.
    pub(crate) fn masks(&self, each: &mut impl FnMut(u32)) {
        match &self.0.kind {
            Kind::Solid(..) => {}
            Kind::Any(shapes) => shapes.iter().for_each(|shape| shape.masks(each)),
            Kind::Meet(a, b, _) => {
                a.masks(each);
                b.solids(false, &mut |_, _, line| each(line));
            }
            Kind::Join(a, b, _) | Kind::Cut(a, b, _) => {
                a.masks(each);
                b.masks(each);
            }
            Kind::Grow(a, _)
            | Kind::Shell(a, _)
            | Kind::Place(a, _)
            | Kind::Twist(a, ..)
            | Kind::Bumpy(a, ..)
            | Kind::Warp(a, ..)
            | Kind::Carved(a, ..)
            | Kind::Layer(a, _) => a.masks(each),
        }
    }
}

/// The name of the bone across from `name`: `arm.r` for `arm.l`, and itself for one in the middle.
pub(crate) fn other_side(name: &str) -> Arc<str> {
    if let Some(stem) = name.strip_suffix(".l") {
        return format!("{stem}.r").into();
    }
    if let Some(stem) = name.strip_suffix(".r") {
        return format!("{stem}.l").into();
    }
    name.into()
}

fn around(outline: &[Vec2]) -> (Vec2, Vec2) {
    let low = outline.iter().fold(Vec2::INFINITY, |low, &at| low.min(at));
    let high = (outline.iter()).fold(Vec2::NEG_INFINITY, |high, &at| high.max(at));
    (low, high)
}

/// `points` with more along a curve through them, their radii too.
pub fn curve(points: &[Vec4]) -> Vec<Vec4> {
    const STEPS: u32 = 6;
    if points.len() < 3 {
        return points.to_vec();
    }
    let last = points.len() - 1;
    let at = |i: isize| match i {
        -1 => points[0] * 2.0 - points[1],
        i if i as usize > last => points[last] * 2.0 - points[last - 1],
        i => points[i as usize],
    };
    let mut along = Vec::with_capacity(last * STEPS as usize + 1);
    for i in 0..last as isize {
        let around = [at(i - 1), at(i), at(i + 1), at(i + 2)];
        along.extend((0..STEPS).map(|step| spline(around, step as f32 / STEPS as f32)));
    }
    along.push(points[last]);
    for point in &mut along {
        point.w = point.w.max(1e-4);
    }
    along
}

/// A closed outline's points with more along a curve through them.
pub fn outline_curve(points: &[Vec2]) -> Vec<Vec2> {
    const STEPS: u32 = 5;
    let count = points.len();
    if count < 3 {
        return points.to_vec();
    }
    let at = |i: usize| points[i % count].extend(0.0).extend(0.0);
    let steps = (0..count).flat_map(|i| {
        let around = [at(i + count - 1), at(i), at(i + 1), at(i + 2)];
        (0..STEPS).map(move |step| spline(around, step as f32 / STEPS as f32).xy())
    });
    steps.collect()
}

/// The Catmull-Rom curve from the second of four points to the third, at `t`.
fn spline([a, b, c, d]: [Vec4; 4], t: f32) -> Vec4 {
    (b * 2.0
        + (c - a) * t
        + (a * 2.0 - b * 5.0 + c * 4.0 - d) * (t * t)
        + (b * 3.0 - a - c * 3.0 + d) * (t * t * t))
        * 0.5
}

impl Solid {
    /// The distance from `p` to its surface, below 0 inside.
    pub(crate) fn at(&self, p: Vec3) -> f32 {
        match self {
            Self::Sphere { at, radius } => long(p - *at) - radius,
            Self::Ellipsoid { at, radii } => ellipsoid(p - *at, *radii),
            Self::Block { at, half, rounded } => block(p - *at, *half, *rounded),
            Self::Tube(limbs) => (limbs.iter()).fold(f32::INFINITY, |d, l| d.min(limb(p, l))),
            Self::Cylinder {
                a,
                b,
                radii,
                rounded,
            } => cylinder(p, *a, *b, *radii, *rounded),
            Self::Torus {
                at,
                radius,
                thick,
                axis,
            } => torus(p - *at, *radius, *thick, *axis),
            Self::Lathe {
                at,
                outline,
                rounded,
            } => {
                let q = p - *at;
                let across = Vec2::new((q.x * q.x + q.y * q.y).sqrt(), q.z);
                polygon(across, outline, true) - rounded
            }
            Self::Slab {
                at,
                outline,
                half,
                bevel,
                rounded,
                axis,
                ..
            } => {
                let q = p - *at;
                let [right, up] = axis.plane();
                let flat = polygon(Vec2::new(q.dot(right), q.dot(up)), outline, false);
                let through = q.dot(axis.unit()).abs();
                if *bevel > 0.0 {
                    // Its half thickness goes from none at the edge to whole, `bevel` in from it.
                    let slant = (bevel * bevel + half * half).sqrt();
                    let face = (through * bevel + flat * half) / slant;
                    let side = through - half;
                    return face.max(side).max(flat);
                }
                let (x, y) = (flat + rounded, through - half + rounded);
                let (x0, y0) = (x.max(0.0), y.max(0.0));
                let outside = (x0 * x0 + y0 * y0).sqrt();
                outside + x.max(y).min(0.0) - rounded
            }
            Self::Faceted(faceted) => faceted.away(p - faceted.at),
            Self::Sided(sided) => sided.away(p),
            Self::Lot(lot, share) => lot.at(*share, p),
        }
    }

    /// The least and most of its distances within `reach` of `p`.
    pub(crate) fn between(&self, p: Vec3, reach: f32) -> (f32, f32) {
        match self {
            Self::Ellipsoid { at, radii } => {
                let q = p - *at;
                let (thin, wide) = (radii.min_element(), radii.max_element());
                let near = long(q / *radii);
                let slope = long(q / (*radii * *radii));
                let (least, most) = ((near - reach / thin).max(0.0), near + reach / thin);
                let (flat, steep) = (
                    (slope - reach / (thin * thin)).max(0.0),
                    slope + reach / (thin * thin),
                );
                // A distance is `near - 1` times this, which lies between its radii.
                let low = (least / steep).clamp(thin, wide);
                let high = if flat > 0.0 {
                    (most / flat).clamp(thin, wide)
                } else {
                    wide
                };
                let scaled = |by: f32, small: f32, large: f32| {
                    if by >= 0.0 { by * small } else { by * large }
                };
                (
                    scaled(least - 1.0, low, high),
                    scaled(most - 1.0, high, low),
                )
            }
            Self::Tube(limbs) => limbs.iter().fold((f32::INFINITY, f32::INFINITY), |all, l| {
                let (low, high) = limb_between(p, l, reach);
                (all.0.min(low), all.1.min(high))
            }),
            Self::Lot(lot, share) => {
                let (d, reach) = (self.at(p), reach + lot.slack(*share));
                (d - reach, d + reach)
            }
            _ => {
                let d = self.at(p);
                (d - reach, d + reach)
            }
        }
    }

    /// Its least thickness, and whether it's round, for telling what a mesh loses.
    pub(crate) fn thinnest(&self) -> f32 {
        match self {
            Self::Sphere { radius, .. } => radius * 2.0,
            Self::Ellipsoid { radii, .. } => radii.min_element() * 2.0,
            Self::Block { half, .. } => half.min_element() * 2.0,
            // Its thickest, as a limb may well end in a point.
            Self::Tube(limbs) => limbs.iter().flatten().fold(0.0, |most, l| l.w.max(most)) * 2.0,
            Self::Cylinder { a, b, radii, .. } => {
                (radii.max_element() * 2.0).min((*b - *a).length())
            }
            Self::Torus { thick, .. } => thick * 2.0,
            Self::Lathe { outline, .. } => {
                let (low, high) = around(outline);
                (high.x * 2.0).min(high.y - low.y)
            }
            Self::Slab { outline, half, .. } => {
                let (low, high) = around(outline);
                (half * 2.0).min((high - low).min_element())
            }
            Self::Faceted(faceted) => faceted.half.min_element() * 2.0,
            Self::Sided(sided) => {
                let (low, high) = around(&sided.outline);
                (high.x * 2.0).min(high.y - low.y)
            }
            // Its faces are flat, which a mesh keeps however near they are.
            Self::Lot(..) => f32::INFINITY,
        }
    }

    /// What it's called in a file.
    pub(crate) fn called(&self) -> &'static str {
        match self {
            Self::Sphere { .. } => "sphere",
            Self::Ellipsoid { .. } => "ellipsoid",
            Self::Block { .. } => "box",
            Self::Tube(_) => "limb",
            Self::Cylinder { .. } => "cylinder",
            Self::Torus { .. } => "torus",
            Self::Lathe { .. } => "lathe",
            Self::Slab { .. } => "slab",
            Self::Faceted(_) => "box",
            Self::Sided(_) => "cylinder",
            Self::Lot(..) => "ground",
        }
    }
}

/// How long `v` is, by the CPU's own square root, which is as exact as libm's and which the compiler
/// takes several at a time.
#[inline(always)]
pub(crate) fn long(v: Vec3) -> f32 {
    (v.x * v.x + v.y * v.y + v.z * v.z).sqrt()
}

#[inline(always)]
pub(crate) fn ellipsoid(q: Vec3, radii: Vec3) -> f32 {
    let near = long(q / radii);
    let slope = long(q / (radii * radii));
    if slope > 1e-9 {
        near * (near - 1.0) / slope
    } else {
        -radii.min_element()
    }
}

#[inline(always)]
pub(crate) fn block(q: Vec3, half: Vec3, rounded: f32) -> f32 {
    let q = q.abs() - half + rounded;
    long(q.max(Vec3::ZERO)) + q.max_element().min(0.0) - rounded
}

#[inline(always)]
pub(crate) fn limb(p: Vec3, [a, b]: &[Vec4; 2]) -> f32 {
    let along = b.xyz() - a.xyz();
    let away = p - a.xyz();
    let t = (away.dot(along) / along.length_squared().max(1e-12)).clamp(0.0, 1.0);
    long(away - along * t) - (a.w + (b.w - a.w) * t)
}

/// The least and most of a limb's distances within `reach` of `p`, whose slope passes 1 as far as
/// its radius changes along it.
pub(crate) fn limb_between(p: Vec3, ends: &[Vec4; 2], reach: f32) -> (f32, f32) {
    let whole = long(ends[1].xyz() - ends[0].xyz()).max(1e-6);
    let steep = 1.0 + (ends[1].w - ends[0].w).abs() / whole;
    let d = limb(p, ends);
    // A limb shorter than its change of radius is one ball or the other.
    let slack = (reach * steep).min(reach + (ends[1].w - ends[0].w).abs());
    (d - slack, d + slack)
}

#[inline(always)]
pub(crate) fn cylinder(p: Vec3, a: Vec3, b: Vec3, radii: Vec2, rounded: f32) -> f32 {
    let whole = long(b - a).max(1e-6);
    let along = (b - a) / whole;
    let (a, tall) = (a + along * rounded, (whole - rounded * 2.0).max(1e-6));
    let (ra, rb) = ((radii.x - rounded).max(0.0), (radii.y - rounded).max(0.0));
    let away = p - a;
    let up = away.dot(along);
    let out = (away.length_squared() - up * up).max(0.0).sqrt();
    let end = (out - if up < tall / 2.0 { ra } else { rb }).max(0.0);
    let past = (up - tall / 2.0).abs() - tall / 2.0;
    let lean = rb - ra;
    let f = ((lean * (out - ra) + up * tall) / (lean * lean + tall * tall)).clamp(0.0, 1.0);
    let (side, over) = (out - ra - f * lean, up - f * tall);
    let near = (end * end + past * past).min(side * side + over * over);
    let sign = if side < 0.0 && past < 0.0 { -1.0 } else { 1.0 };
    sign * near.sqrt() - rounded
}

#[inline(always)]
pub(crate) fn torus(q: Vec3, radius: f32, thick: f32, axis: Axis) -> f32 {
    let through = q.dot(axis.unit());
    let out = (q.length_squared() - through * through).max(0.0).sqrt() - radius;
    (out * out + through * through).sqrt() - thick
}

/// The distance from `at` to a closed outline, below 0 inside. With `turned`, sides along x = 0 are
/// inside the solid the outline turns into, not on its surface.
pub(crate) fn polygon(at: Vec2, outline: &[Vec2], turned: bool) -> f32 {
    let mut near = f32::INFINITY;
    let mut inside = false;
    let mut a = outline[outline.len() - 1];
    for &b in outline {
        if !(turned && a.x < 1e-6 && b.x < 1e-6) {
            let along = b - a;
            let t = ((at - a).dot(along) / along.length_squared().max(1e-12)).clamp(0.0, 1.0);
            near = near.min((at - a - along * t).length_squared());
        }
        if (a.y > at.y) != (b.y > at.y) && at.x < (b.x - a.x) * (at.y - a.y) / (b.y - a.y) + a.x {
            inside = !inside;
        }
        a = b;
    }
    if inside { -near.sqrt() } else { near.sqrt() }
}
