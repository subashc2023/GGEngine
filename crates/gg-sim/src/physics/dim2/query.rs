//! Casts through what's solid in the XY plane: a ray, or a shape swept along a line.
//!
//! Rapier's colliders are found through its broad phase. A [`TileWorld`]'s tiles are read from the
//! world, because only its chunks near what moves have colliders.

use std::cell::Cell;
use std::cmp::Ordering;

use gg_core::math::{DVec2, Quat, Vec2};
use rapier2d::parry::bounding_volume::Aabb;
use rapier2d::parry::partitioning::BvhNode;
use rapier2d::parry::query::RayCast;
use rapier2d::prelude::{
    ColliderHandle, Cuboid, Pose, QueryFilter, Ray as RapierRay, Rotation, Shape, Vector,
};

use super::{Linked, Physics2D, angle, at, body_entity, vector};
use crate::tile_gen::{Generator, Maker};
use crate::tile_map::Lookup;
use crate::tile_world::{AREA, ChunkKey, Made, TileChunks, TileEdits, TileWorld, chunk_of, maker};
use crate::{Entity, World};

/// A ray in the XY plane, for [`World::cast_ray_2d`](crate::WorldPhysics::cast_ray_2d) or
/// [`World::cast_shape_2d`](crate::WorldPhysics::cast_shape_2d).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ray2D {
    /// Where it starts, in the world's space, in `f64` like positions.
    pub origin: DVec2,
    /// Which way it goes: any length but 0.
    pub direction: Vec2,
    /// How far it goes, in units: unlimited at `f32::INFINITY`.
    pub max_distance: f32,
    /// An entity whose colliders it passes through, if any, such as a character's own.
    pub exclude: Option<Entity>,
}

impl Ray2D {
    /// A ray from `origin` along `direction`, unlimited, through every collider.
    pub fn new(origin: DVec2, direction: Vec2) -> Self {
        Self {
            origin,
            direction,
            max_distance: f32::INFINITY,
            exclude: None,
        }
    }

    /// This ray, no farther than `max_distance`.
    pub fn within(self, max_distance: f32) -> Self {
        Self {
            max_distance,
            ..self
        }
    }

    /// This ray, passing through `entity`'s colliders.
    pub fn excluding(self, entity: Entity) -> Self {
        Self {
            exclude: Some(entity),
            ..self
        }
    }

    /// The unit direction, if it goes anywhere: none for a zero direction, a non-finite start, or
    /// a distance that isn't 0 or more.
    fn way(&self) -> Option<Vector> {
        let goes = self.max_distance >= 0.0 && self.origin.is_finite();
        vector(self.direction).try_normalize().filter(|_| goes)
    }
}

/// A shape that [`World::cast_shape_2d`](crate::WorldPhysics::cast_shape_2d) sweeps through the
/// world, like the colliders of the same names. It's unscaled, in the space it's cast from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum CastShape2D {
    /// A box around its middle, `size` wide and tall.
    Box { size: Vec2 },
    /// A circle around its middle.
    Circle { radius: f32 },
}

impl CastShape2D {
    /// It as a cast sweeps it, turned by `rotation`, with sizes of at least 0.
    fn swept(self, rotation: Quat) -> Swept {
        let at_least_0 = |size: f32| f64::from(if size > 0.0 { size.min(f32::MAX) } else { 0.0 });
        match self {
            Self::Box { size } => {
                let half = Vector::new(at_least_0(size.x.abs()), at_least_0(size.y.abs())) * 0.5;
                Swept::Box(half, Rotation::new(angle(rotation)))
            }
            Self::Circle { radius } => Swept::Circle(at_least_0(radius)),
        }
    }
}

/// What a cast in the XY plane hit first.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Hit2D {
    /// The entity whose collider or tile it was.
    pub entity: Entity,
    /// Where it hit, in the world's space, in `f64` like positions.
    pub point: DVec2,
    /// The unit vector out of the collider's surface there. Where the cast started inside, a ray
    /// has none, and a shape's is its shortest way out.
    pub normal: Vec2,
    /// How far along the cast it hit, in units: 0 where it started inside the collider.
    pub distance: f32,
}

/// How far a cast reads a [`TileWorld`]'s tiles, in tiles from its start. The world has no edge,
/// so a cast into open sky would never end.
const TILES_FAR: f64 = 1024.0;

/// How far a cast shape reaches to each side of its middle among a [`TileWorld`]'s tiles, at most,
/// in tiles.
const TILES_WIDE: f64 = 64.0;

/// The distance to which a search looks on past a hit at `distance`: past the rounding of bounds,
/// and of a hit's distance to an `f32`. So it finds each hit as far as the first, and which is
/// answered never rests on the order they're found in.
fn just_past(distance: f64) -> f64 {
    distance * (1.0 + f64::from(f32::EPSILON)) + 1.0e-6
}

/// How near a tile a cast passes to test it, in tiles: past rounding.
const TOUCH: f64 = 1.0e-6;

/// How deep one shape goes into another at least to meet it, in units: past rounding. So a box as
/// wide as a corridor, whose sides only touch the walls, is swept along it.
const INSIDE: f64 = 1.0e-6;

/// The most of a unit vector's part along an axis that counts as none.
const LEVEL: f64 = 1.0e-9;

/// The bodies of [`WorldPhysics::cast_ray_2d`](crate::WorldPhysics::cast_ray_2d) and, given a shape
/// and its turn, of `cast_shape_2d`: the hit, and how many tiles of tile worlds it read.
pub(in crate::physics) fn cast(
    world: &World,
    shape: Option<(CastShape2D, Quat)>,
    ray: Ray2D,
) -> (Option<Hit2D>, u64) {
    let physics = world.resource::<Physics2D>();
    let Some((physics, way)) = physics.zip(ray.way()) else {
        return (None, 0);
    };
    let sweep = Sweep {
        from: at(ray.origin),
        way,
        far: ray.max_distance.into(),
        swept: shape.map_or(Swept::Ray, |(shape, rotation)| shape.swept(rotation)),
    };
    physics.cast(world, ray.exclude, &sweep)
}

/// What a cast sweeps, and how far.
struct Sweep {
    from: Vector,
    /// A unit vector, so times along it are distances.
    way: Vector,
    far: f64,
    swept: Swept,
}

/// What's swept, around the middle.
#[derive(Clone, Copy)]
enum Swept {
    Ray,
    /// Its radius.
    Circle(f64),
    /// Half its size, and its turn.
    Box(Vector, Rotation),
}

/// Where a cast meets a shape.
#[derive(Clone, Copy)]
struct Met {
    distance: f64,
    point: Vector,
    normal: Vector,
}

/// The nearest hit so far, and whose it is.
type Nearest = Cell<Option<(Entity, Met)>>;

impl Sweep {
    /// Half of what's swept's width and height, in the space `within` places in the world.
    fn half(&self, within: &Pose) -> Vector {
        match self.swept {
            Swept::Ray => Vector::ZERO,
            Swept::Circle(radius) => Vector::splat(radius),
            Swept::Box(half, turn) => {
                let turn = within.rotation.inverse() * turn;
                (turn * Vector::X).abs() * half.x + (turn * Vector::Y).abs() * half.y
            }
        }
    }

    /// How far along it gets to a node of a hierarchy in the space `within` places in the world.
    fn reaches(&self, within: &Pose) -> impl Fn(&BvhNode, f64) -> f64 {
        // The swept bounds against a node's are a ray against the node's grown by them.
        let half = self.half(within);
        let from = within.inverse_transform_point(self.from);
        let ray = RapierRay::new(from, within.rotation.inverse() * self.way);
        move |node, best| {
            let grown = Aabb::new(node.mins() - half, node.maxs() + half);
            (grown.cast_local_ray(&ray, best, true)).unwrap_or(f64::MAX)
        }
    }

    /// Gives `keep` where it meets `shape` at `pose`, or each part of a compound, if it does within
    /// its distance. Returns how far a search for others as far as the first goes on.
    ///
    /// Parry's own search of a compound finds no hit as far as the distance given, and one of
    /// several as far as each other by its tree.
    fn meets_each(&self, pose: &Pose, shape: &dyn Shape, keep: impl Fn(Met)) -> Option<f64> {
        let convex = |pose: &Pose, shape: &dyn Shape| {
            let met = self.meets(pose, shape)?;
            keep(met);
            Some(just_past(met.distance))
        };
        let Some(compound) = shape.as_compound() else {
            return convex(pose, shape);
        };
        let part = |part: u32, _: f64| {
            let (placed, shape) = compound.shapes().get(part as usize)?;
            convex(&(*pose * *placed), &**shape)
        };
        let far = just_past(self.far);
        let first = compound.bvh().find_best(far, self.reaches(pose), part);
        first.map(|(_, far)| far)
    }

    /// Where it meets `shape`, a circle or a box, at `pose`, if it does within its distance.
    ///
    /// Shapes are swept in closed form. Parry's search is iterative: it finds no hit for up to 1 in
    /// 60 of the circles whose middles go along a box's side, as on a grid.
    fn meets(&self, pose: &Pose, shape: &dyn Shape) -> Option<Met> {
        if let Swept::Ray = self.swept {
            let ray = RapierRay::new(self.from, self.way);
            let hit = shape.cast_ray_and_get_normal(pose, &ray, self.far, true)?;
            return Some(Met {
                distance: hit.time_of_impact,
                point: self.from + self.way * hit.time_of_impact,
                normal: hit.normal,
            });
        }
        let back = pose.rotation.inverse();
        let (from, way) = (pose.inverse_transform_point(self.from), back * self.way);
        let solid = shape.as_cuboid().map(|it| it.half_extents);
        let ball = shape.as_ball();
        debug_assert!(solid.is_some() || ball.is_some(), "a circle or a box");
        let round = ball.map_or(0.0, |it| it.radius);
        let met = match (self.swept, solid) {
            (Swept::Box(half, turn), Some(solid)) => {
                box_to_box(from, way, solid, half, back * turn)?
            }
            // As the circle goes to the box, but the other way and in the box's space.
            (Swept::Box(half, turn), None) => {
                let turn = back * turn;
                let to = turn.inverse();
                let met = circle_to_box(to * -from, to * -way, half, round)?;
                let normal = turn * -met.normal;
                Met {
                    normal,
                    point: normal * round,
                    ..met
                }
            }
            (Swept::Circle(radius), Some(solid)) => circle_to_box(from, way, solid, radius)?,
            (Swept::Circle(radius), None) => {
                let met = circle_to_box(from, way, Vector::ZERO, radius + round)?;
                let point = met.normal * round;
                Met { point, ..met }
            }
            (Swept::Ray, _) => return None,
        };
        (met.distance <= self.far).then(|| Met {
            distance: met.distance,
            point: pose.transform_point(met.point),
            normal: pose.rotation * met.normal,
        })
    }
}

/// How a middle goes through bands around 0, one along each of some axes: where it's in them all.
struct Bands {
    /// How far along it comes into the last of them, and out of the first.
    enters: f64,
    leaves: f64,
    /// The unit vector out of the band it comes into last.
    side: Vector,
    /// How deep it starts in the band it's least deep in, and the unit vector out of that.
    depth: f64,
    out: Vector,
}

impl Bands {
    /// The bands of the axes in `each`: for a middle at `from` that goes along `way`, those within a
    /// reach either side of 0. None if it's never in them all, by more than [`INSIDE`].
    fn cross(from: Vector, way: Vector, each: impl Iterator<Item = (Vector, f64)>) -> Option<Self> {
        let mut bands = Self {
            enters: f64::NEG_INFINITY,
            leaves: f64::INFINITY,
            side: Vector::ZERO,
            depth: f64::INFINITY,
            out: Vector::ZERO,
        };
        for (axis, reach) in each {
            let (place, speed) = (from.dot(axis), way.dot(axis));
            let depth = reach - place.abs();
            if depth < bands.depth {
                bands.depth = depth;
                bands.out = axis * 1.0f64.copysign(place);
            }
            if speed.abs() < LEVEL {
                if depth < INSIDE {
                    return None;
                }
                continue;
            }
            let ahead = 1.0f64.copysign(speed);
            let enters = (-ahead * reach - place) / speed;
            if enters > bands.enters {
                bands.enters = enters;
                bands.side = axis * -ahead;
            }
            let leaves = (ahead * (reach - INSIDE) - place) / speed;
            bands.leaves = bands.leaves.min(leaves);
        }
        (bands.enters <= bands.leaves && bands.leaves >= 0.0).then_some(bands)
    }

    /// How far along it's in them all first, and the unit vector out of them there.
    fn first(&self) -> (f64, Vector) {
        if self.enters > 0.0 {
            (self.enters, self.side)
        } else {
            (0.0, self.out)
        }
    }
}

/// Where a circle of `radius` whose middle goes from `from` along `way` meets the box around 0 whose
/// corner is `solid`, if it does.
fn circle_to_box(from: Vector, way: Vector, solid: Vector, radius: f64) -> Option<Met> {
    let reach = solid + Vector::splat(radius);
    let axes = [(Vector::X, reach.x), (Vector::Y, reach.y)];
    let bands = Bands::cross(from, way, axes.into_iter())?;
    let (distance, normal) = bands.first();
    let place = from + way * distance;
    let near = place.clamp(-solid, solid);
    if radius < INSIDE || place.x.abs() <= solid.x || place.y.abs() <= solid.y {
        // The side it comes to.
        let point = near * (Vector::ONE - normal.abs()) + normal * solid;
        return Some(Met {
            distance,
            point,
            normal,
        });
    }
    // Past both sides, only the corner is near enough. What goes by it goes by the sides too, except
    // that one can go on over the corner into a side.
    let apart = from - near;
    let (closest, aside) = (-apart.dot(way), way.perp_dot(apart).abs());
    let by = (from + way * closest).abs();
    let touches = aside < radius && (by.x <= solid.x || by.y <= solid.y);
    if !(touches || aside < radius - INSIDE) {
        return None;
    }
    let half = ((radius - aside) * (radius + aside)).sqrt();
    if closest + half < INSIDE {
        return None;
    }
    let distance = (closest - half).max(0.0);
    Some(Met {
        distance,
        point: near,
        normal: (apart + way * distance).normalize_or(normal),
    })
}

/// Where a box of half the size `half`, turned by `turn`, whose middle goes from `from` along `way`
/// meets the box around 0 whose corner is `solid`, if it does.
///
/// They're apart exactly where a line along one of their sides parts them. So they meet where
/// they're in reach of each other along each side's axis at once.
fn box_to_box(
    from: Vector,
    way: Vector,
    solid: Vector,
    half: Vector,
    turn: Rotation,
) -> Option<Met> {
    let sides = [turn * Vector::X, turn * Vector::Y];
    // Sides along the other box's are told by its axes.
    let level = sides[0].x.abs().min(sides[0].y.abs()) < LEVEL;
    let axes = [Vector::X, Vector::Y, sides[0], sides[1]];
    let reaches = axes
        .into_iter()
        .take(if level { 2 } else { 4 })
        .map(|axis| {
            let own = solid.dot(axis.abs());
            let other = half.x * sides[0].dot(axis).abs() + half.y * sides[1].dot(axis).abs();
            (axis, own + other)
        });
    let (distance, normal) = Bands::cross(from, way, reaches)?.first();
    let toward = |part: f64| match part.abs() < LEVEL {
        true => 0.0,
        false => 1.0f64.copysign(part),
    };
    let point = if normal.x == 0.0 || normal.y == 0.0 {
        // Its corner comes to this one's side, or the middle of its side does.
        let corner = sides[0] * (half.x * toward(sides[0].dot(normal)))
            + sides[1] * (half.y * toward(sides[1].dot(normal)));
        let near = (from + way * distance - corner).clamp(-solid, solid);
        near * (Vector::ONE - normal.abs()) + normal * solid
    } else {
        // This one's corner comes to its side.
        Vector::new(toward(normal.x), toward(normal.y)) * solid
    };
    Some(Met {
        distance,
        point,
        normal,
    })
}

/// Keeps `met`, `entity`'s, if it's before what `nearest` holds.
///
/// Of hits as far as each other, by the `f32` a hit answers, the entity of the lowest ID is first,
/// and of one entity's the one whose normal and point are least. So the answer never rests on
/// rapier's order, which differs between a run and one joined to it or restored.
fn keep(world: &World, nearest: &Nearest, entity: Entity, met: Met) {
    let parts = |met: &Met| [met.normal.x, met.normal.y, met.point.x, met.point.y];
    let before = |(held, was): (Entity, Met)| {
        let sides = || {
            let pairs = parts(&met).into_iter().zip(parts(&was));
            pairs.fold(Ordering::Equal, |order, (a, b)| order.then(a.total_cmp(&b)))
        };
        let far = |met: &Met| met.distance as f32;
        let order = (far(&met).total_cmp(&far(&was)))
            .then_with(|| world.id(entity).cmp(&world.id(held)))
            .then_with(sides);
        order.is_lt()
    };
    if nearest.get().is_none_or(before) {
        nearest.set(Some((entity, met)));
    }
}

impl Physics2D {
    /// What `sweep` hits first but for `exclude`, and how many tiles of tile worlds it read.
    fn cast(&self, world: &World, exclude: Option<Entity>, sweep: &Sweep) -> (Option<Hit2D>, u64) {
        let nearest = Nearest::new(None);
        self.cast_colliders(world, exclude, sweep, &nearest);
        let read = self.cast_tile_worlds(world, exclude, sweep, &nearest);
        let hit = nearest.get().map(|(entity, met)| Hit2D {
            entity,
            point: DVec2::new(met.point.x, met.point.y),
            normal: Vec2::new(met.normal.x as f32, met.normal.y as f32),
            distance: met.distance as f32,
        });
        (hit, read)
    }

    /// Finds the first of rapier's colliders, but sensors, `exclude`'s, those of entities gone and
    /// tile worlds'.
    fn cast_colliders(
        &self,
        world: &World,
        exclude: Option<Entity>,
        sweep: &Sweep,
        nearest: &Nearest,
    ) {
        let rapier = &self.rapier;
        let entity_of = |handle| {
            let entity = body_entity(rapier, handle).filter(|&entity| world.contains(entity))?;
            (!self.of_tile_world(world, entity, handle)).then_some(entity)
        };
        let mut filter = QueryFilter::new().exclude_sensors();
        if let Some(body) = exclude.and_then(|entity| self.body_of(entity)) {
            filter = filter.exclude_rigid_body(body);
        }
        let queries = (rapier.broad_phase).as_query_pipeline(
            rapier.narrow_phase.query_dispatcher(),
            &rapier.bodies,
            &rapier.colliders,
            filter,
        );
        // It answers each hit as a little farther than it is, so the search goes on to those as
        // far.
        let collider = |leaf: u32, _: f64| {
            let (collider, handle) = rapier.colliders.get_unknown_gen(leaf)?;
            if !queries.filter.test(&rapier.bodies, handle, collider) {
                return None;
            }
            let entity = entity_of(handle)?;
            let keep = |met| keep(world, nearest, entity, met);
            sweep.meets_each(collider.position(), collider.shape(), keep)
        };
        let far = just_past(sweep.far);
        let _ = (queries.bvh).find_best(far, sweep.reaches(&Pose::IDENTITY), collider);
    }

    /// Whether `entity`'s collider `handle` is a chunk of its tile world's, whose tiles a cast
    /// reads instead.
    fn of_tile_world(&self, world: &World, entity: Entity, handle: ColliderHandle) -> bool {
        let Some(linked) = self.links.get(entity) else {
            return false;
        };
        let others = |linked: &Linked| {
            linked.colliders.contains(&Some(handle))
                || linked.tiles.handles().any(|it| it == handle)
                || linked.sand.handles().any(|it| it == handle)
        };
        !linked.world_tiles.is_empty()
            && world.get::<TileWorld>(entity).is_some()
            && !others(linked)
    }

    /// Finds the first solid tile of each tile world with a body, but `exclude`'s, that's before
    /// `nearest`. Returns how many tiles it read.
    ///
    /// A world is where its body is, at the scale the last step took. Its tiles are as they are
    /// now, near what moves or not: which chunks have colliders says nothing about a hit.
    fn cast_tile_worlds(
        &self,
        world: &World,
        exclude: Option<Entity>,
        sweep: &Sweep,
        nearest: &Nearest,
    ) -> u64 {
        if world.component::<TileWorld>().is_none() {
            return 0;
        }
        let mut read = 0;
        for (entity, tiles) in world.query::<(Entity, &TileWorld)>() {
            let linked = (self.links.get(entity)).filter(|_| exclude != Some(entity));
            let Some((linked, body)) =
                linked.and_then(|linked| Some((linked, self.rapier.bodies.get(linked.body)?)))
            else {
                continue;
            };
            let scale = vector(linked.transform.scale.truncate());
            let side = scale.x.abs().min(scale.y.abs());
            if !(side.is_finite() && side > 0.0) {
                continue;
            }
            let generator = Generator::of(world, entity);
            let made = (world.resource::<TileChunks>()).and_then(|made| made.of(entity, generator));
            let own = made.is_none().then(|| maker(generator)).flatten();
            let mut solid = Solid {
                tiles,
                lookup: tiles.lookup(),
                made,
                maker: made.map_or(own.as_ref(), Made::maker),
                blocked: &crate::footprint::blocked_of(world, entity),
                turn: body.position().rotation,
                scale,
                chunk: None,
            };
            let tile = Cuboid::new(Vector::new(scale.x.abs(), scale.y.abs()) * 0.5);
            let pose = body.position();
            read += sweep.over_tiles(pose, scale, |[column, row], enters| {
                let past = |(_, met): (Entity, Met)| enters > just_past(met.distance);
                if nearest.get().is_some_and(past) {
                    return false;
                }
                if solid.at([column, row]) {
                    let middle = Vector::new(column as f64 + 0.5, -(row as f64) - 0.5);
                    let place = *pose * Pose::from_translation(middle * scale);
                    let met = sweep.meets(&place, &tile);
                    if let Some(met) = met.and_then(|met| solid.faced([column, row], met)) {
                        keep(world, nearest, entity, met);
                    }
                }
                true
            });
        }
        read
    }
}

impl Sweep {
    /// Calls `visit` with the column and row of each tile this passes, of tiles `scale` units
    /// across and up in the space of `pose`, and how far along it gets there at the earliest. Those
    /// distances never fall from one line of tiles to the next, across the way it goes most. It
    /// ends once `visit` returns false. Returns how many tiles it visited.
    fn over_tiles(
        &self,
        pose: &Pose,
        scale: Vector,
        mut visit: impl FnMut([i64; 2], f64) -> bool,
    ) -> u64 {
        // In tiles, right and down, as columns and rows count.
        let local = |v: Vector| {
            let v = pose.rotation.inverse() * v;
            [v.x / scale.x, -v.y / scale.y]
        };
        let (from, way) = (local(self.from - pose.translation), local(self.way));
        let half = self.half(pose);
        let half = [half.x / scale.x.abs(), half.y / scale.y.abs()];
        let half = half.map(|half| half.min(TILES_WIDE) + TOUCH);
        let along = usize::from(way[1].abs() > way[0].abs());
        let across = 1 - along;
        let far = self.far.min(TILES_FAR / way[along].abs());
        let step = way[along].signum();
        let first = (from[along] - step * half[along]).floor();
        let last = (from[along] + way[along] * far + step * half[along]).floor();
        // `f64`s hold each tile, and `i64`s each place.
        const HELD: f64 = 9_007_199_254_740_992.0;
        if ![first, last, from[across]].iter().all(|at| at.abs() < HELD) {
            return 0;
        }
        // The distances between which it's over the tiles from `low` to `low + 1` on an axis.
        let over = |axis: usize, low: f64| {
            if way[axis] == 0.0 {
                return [0.0, far];
            }
            let [near, past] = [low - half[axis], low + 1.0 + half[axis]];
            let [a, b] = [near, past].map(|edge| (edge - from[axis]) / way[axis]);
            [a.min(b).max(0.0), a.max(b).min(far)]
        };
        let mut read = 0;
        let mut line = first;
        loop {
            let [enters, leaves] = over(along, line);
            let [a, b] = [enters, leaves].map(|at| from[across] + way[across] * at);
            let low = (a.min(b) - half[across]).floor() as i64;
            let high = (a.max(b) + half[across]).floor() as i64;
            for place in low..=high {
                let [reaches, passes] = over(across, place as f64);
                if reaches.max(enters) > passes.min(leaves) + TOUCH {
                    continue;
                }
                read += 1;
                let mut tile = [line as i64; 2];
                tile[across] = place;
                if !visit(tile, enters) {
                    return read;
                }
            }
            if line == last {
                return read;
            }
            line += step;
        }
    }
}

/// A tile world's tiles as they are now, read one at a time.
struct Solid<'w> {
    tiles: &'w TileWorld,
    lookup: Lookup<'w>,
    /// The chunks kept made, if any are by its generator.
    made: Option<&'w Made>,
    maker: Option<&'w Maker>,
    /// The tiles the world's solid footprints block.
    blocked: &'w TileEdits,
    /// The world's turn, and its tiles' size across and up.
    turn: Rotation,
    scale: Vector,
    /// The chunk read last, and its layers if it's made.
    chunk: Option<(ChunkKey, Option<&'w [u8; AREA]>)>,
}

impl Solid<'_> {
    /// `met`, a hit of the tile at `tile`, with a normal that points into no solid tile beside it:
    /// none if that leaves none, as those tiles are met as soon.
    ///
    /// Two tiles of a wall touch at a seam. A cast that comes to one exactly meets the corners
    /// there, or the sides inside the wall, which are none of its surface.
    fn faced(&mut self, [column, row]: [i64; 2], met: Met) -> Option<Met> {
        if met.distance == 0.0 {
            return Some(met);
        }
        let mut out = self.turn.inverse() * met.normal;
        let toward = |part: f64, scale: f64| match part.abs() > TOUCH {
            true => (part * scale).signum() as i64,
            false => 0,
        };
        let right = toward(out.x, self.scale.x);
        let up = toward(out.y, self.scale.y);
        if right != 0 && self.at([column + right, row]) {
            out.x = 0.0;
        }
        if up != 0 && self.at([column, row - up]) {
            out.y = 0.0;
        }
        let normal = self.turn * out.try_normalize()?;
        Some(Met { normal, ..met })
    }

    /// Whether the tile at `tile`, a column and row, is solid, as its chunk's collider would be
    /// there.
    fn at(&mut self, tile: [i64; 2]) -> bool {
        let Some((key, place)) = chunk_of(tile) else {
            return false;
        };
        let layers = match self.chunk {
            Some((read, layers)) if read == key => layers,
            _ => self.made.and_then(|made| made.get(key)),
        };
        self.chunk = Some((key, layers));
        if self.blocked.get(key, place).is_some() {
            return true;
        }
        let byte = |maker: &Maker| match layers {
            Some(layers) => layers[usize::from(place)],
            None => maker.byte_at(tile[0], tile[1]),
        };
        let made = self.maker.map(|maker| (maker, byte(maker)));
        let symbol = self.tiles.edits.get(key, place);
        let symbol = symbol.unwrap_or_else(|| made.map_or(' ', |(maker, it)| maker.symbol_of(it)));
        // A cliff's foot collides, whatever stands on it.
        self.lookup.solid(symbol) || made.is_some_and(|(maker, it)| maker.foot(it))
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_4};

    use gg_core::math::Vec3;

    use super::super::tests::{rebuilt, step};
    use super::*;
    use crate::{
        BodyType, BoxCollider2D, CircleCollider2D, RigidBody2D, Tile, TileGen, TileMap, Transform,
        WorldPhysics, carve_tiles,
    };

    fn fixed() -> RigidBody2D {
        RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        }
    }

    fn placed(x: f64, y: f64) -> Transform {
        Transform::from_translation(DVec2::new(x, y).extend(0.0))
    }

    /// A static box `size` wide and tall around `x`, `y`.
    fn wall(world: &mut World, x: f64, y: f64, size: Vec2) -> Entity {
        let collider = BoxCollider2D {
            size,
            ..BoxCollider2D::default()
        };
        world.spawn((placed(x, y), fixed(), collider))
    }

    /// A floor with its top at y 0.5 and a unit box on it around (0, 1), stepped once.
    fn stepped() -> (World, Entity, Entity) {
        let mut world = World::default();
        let floor = wall(&mut world, 0.0, 0.0, Vec2::new(10.0, 1.0));
        let boxed = wall(&mut world, 0.0, 1.0, Vec2::ONE);
        step(&mut world, 1);
        (world, floor, boxed)
    }

    fn down(x: f64) -> Ray2D {
        Ray2D::new(DVec2::new(x, 5.0), Vec2::new(0.0, -2.0))
    }

    /// A ray hits the nearest collider in its way, passes through its excluded entity's, and stops
    /// short at its distance. One that starts inside a collider hits it there. A sensor stops none,
    /// and a one-way box stops one from any side.
    #[test]
    fn rays_hit_the_nearest_collider() {
        let (mut world, floor, boxed) = stepped();
        let hit = world.cast_ray_2d(down(0.25)).expect("the box");
        assert_eq!((hit.entity, hit.normal), (boxed, Vec2::Y));
        assert_eq!((hit.point, hit.distance), (DVec2::new(0.25, 1.5), 3.5));
        let through = world.cast_ray_2d(down(0.25).excluding(boxed));
        let through = through.map(|hit| (hit.entity, hit.distance));
        assert_eq!(through, Some((floor, 4.5)));
        assert_eq!(world.cast_ray_2d(down(0.25).within(3.4)), None);
        assert!(world.cast_ray_2d(down(0.25).within(3.5)).is_some());
        // A tile map's tile, as far.
        let map = TileMap {
            tiles: vec!["#".to_owned()],
            legend: vec![Tile::new('#', 0).solid()].into(),
            ..TileMap::default()
        };
        let map = world.spawn((placed(-3.0, 1.5), fixed(), map));
        step(&mut world, 1);
        let tile = |far| world.cast_ray_2d(down(-2.75).within(far));
        assert_eq!(tile(3.5).map(|hit| hit.entity), Some(map));
        assert_eq!(tile(3.4), None);
        let inside = Ray2D::new(DVec2::new(0.0, 1.0), Vec2::X).within(0.0);
        let inside = world.cast_ray_2d(inside).expect("the box, from inside it");
        assert_eq!((inside.entity, inside.distance), (boxed, 0.0));
        assert_eq!(inside.normal, Vec2::ZERO);

        let sensor = CircleCollider2D {
            sensor: true,
            ..CircleCollider2D::default()
        };
        world.spawn((placed(0.0, 3.0), fixed(), sensor));
        let one_way = BoxCollider2D {
            one_way: true,
            ..BoxCollider2D::default()
        };
        let ledge = world.spawn((placed(3.0, 3.0), fixed(), one_way));
        step(&mut world, 1);
        let past = world.cast_ray_2d(down(0.0)).expect("past the sensor");
        assert_eq!(past.entity, boxed);
        let up = Ray2D::new(DVec2::new(3.0, 1.0), Vec2::Y);
        let under = world.cast_ray_2d(up).expect("the ledge");
        assert_eq!((under.entity, under.normal), (ledge, Vec2::NEG_Y));
    }

    /// A circle and a box swept down hit the box's top where their lowest points touch it. A turned
    /// box reaches as far as its corner does.
    #[test]
    fn shapes_hit_where_their_surfaces_touch() {
        let (world, _, boxed) = stepped();
        let turned = Quat::from_rotation_z(FRAC_PI_4);
        let half = CastShape2D::Box {
            size: Vec2::splat(0.5),
        };
        let whole = CastShape2D::Box { size: Vec2::ONE };
        for (shape, turn, reach) in [
            (CastShape2D::Circle { radius: 0.5 }, Quat::IDENTITY, 0.5),
            (half, Quat::IDENTITY, 0.25),
            (whole, turned, FRAC_1_SQRT_2),
        ] {
            let hit = world.cast_shape_2d(shape, turn, down(0.1)).expect("a box");
            assert_eq!(hit.entity, boxed, "{shape:?}");
            let far = 3.5 - reach;
            assert!((hit.distance - far).abs() < 1e-3, "{shape:?}: {hit:?}");
            assert!((hit.point.y - 1.5).abs() < 1e-3, "{shape:?}: {hit:?}");
            assert!(hit.normal.abs_diff_eq(Vec2::Y, 1e-3), "{shape:?}: {hit:?}");
        }
    }

    /// A swept shape meets what it goes into, and not what it only touches: from the floor it rests
    /// on, along a corridor as wide as it is, and along a side its middle is in line with.
    #[test]
    fn shapes_meet_what_they_go_into() {
        let mut world = World::default();
        let floor = wall(&mut world, 0.0, -0.5, Vec2::new(20.0, 1.0));
        wall(&mut world, 0.0, 1.5, Vec2::new(20.0, 1.0));
        let end = wall(&mut world, 9.0, 0.5, Vec2::ONE);
        step(&mut world, 1);
        for shape in [
            CastShape2D::Box { size: Vec2::ONE },
            CastShape2D::Circle { radius: 0.5 },
        ] {
            for step in 0..40u8 {
                let from = DVec2::new(f64::from(step) * 0.17 - 6.0, 0.5);
                let cast = |way| {
                    let hit = world.cast_shape_2d(shape, Quat::IDENTITY, Ray2D::new(from, way));
                    hit.map(|hit| (hit.entity, hit.normal, hit.distance))
                };
                let (down, along) = (cast(Vec2::new(0.3, -1.0)), cast(Vec2::X));
                assert_eq!(down, Some((floor, Vec2::Y, 0.0)), "{shape:?} {from}");
                let far = (8.0 - from.x) as f32;
                assert_eq!(along, Some((end, Vec2::NEG_X, far)), "{shape:?} {from}");
            }
        }
        // A little to either side of the line along the end's top, with nothing over it.
        let mut world = World::default();
        let end = wall(&mut world, 9.0, 0.5, Vec2::ONE);
        step(&mut world, 1);
        let ball = CastShape2D::Circle { radius: 0.05 };
        for step in 0..40u8 {
            let place = f64::from(step) - 20.0;
            let from = DVec2::new(place * 0.17, 1.0 + place * 1.0e-8);
            let hit = world.cast_shape_2d(ball, Quat::IDENTITY, Ray2D::new(from, Vec2::X));
            assert_eq!(hit.map(|hit| hit.entity), Some(end), "{from}");
        }
    }

    /// A cast finds nothing in a world that never stepped 2D physics, or for a zero direction or a
    /// NaN distance, nor the colliders of an entity gone since the last step or made since.
    #[test]
    fn casts_find_only_what_the_last_step_left() {
        assert_eq!(World::default().cast_ray_2d(down(0.0)), None);
        let (mut world, floor, boxed) = stepped();
        let still = Ray2D::new(DVec2::ZERO, Vec2::ZERO);
        assert_eq!(world.cast_ray_2d(still), None);
        assert_eq!(world.cast_ray_2d(down(0.0).within(f32::NAN)), None);
        world.despawn(boxed).expect("alive");
        let made = wall(&mut world, 0.0, 2.0, Vec2::ONE);
        let hit = |world: &World| world.cast_ray_2d(down(0.0)).map(|hit| hit.entity);
        assert_eq!(hit(&world), Some(floor));
        step(&mut world, 1);
        assert_eq!(hit(&world), Some(made));
    }

    /// Of colliders hit as far as each other, a cast answers the entity of the lowest ID, whatever
    /// order physics took them in, and in a world whose physics is made again.
    #[test]
    fn casts_as_far_hit_the_lowest_id() {
        let mut world = World::seeded(1);
        let walls: Vec<Entity> = (1..20u8)
            .map(|tall| wall(&mut world, 0.0, 0.0, Vec2::new(1.0, tall.into())))
            .collect();
        let first = walls.iter().copied().min_by_key(|&it| world.id(it));
        let first = first.expect("walls");
        // It comes to the others' place last, so rapier's tree doesn't reach it first.
        for x in [40.0, 0.0] {
            let moved = world.get_mut::<Transform>(first).expect("alive");
            moved.translation.x = x;
            step(&mut world, 1);
        }
        let ray = Ray2D::new(DVec2::new(-5.0, 0.0), Vec2::X);
        let ball = CastShape2D::Circle { radius: 0.25 };
        for world in [&world, &rebuilt(&world)] {
            let hit = world.cast_ray_2d(ray).expect("a box");
            assert_eq!((hit.entity, hit.distance), (first, 4.5));
            let hit = world.cast_shape_2d(ball, Quat::IDENTITY, ray);
            assert_eq!(hit.expect("a box").entity, first);
        }
    }

    /// A tile world stops casts where a tile map of its tiles does, though nothing that moves is
    /// near and so no chunk has a collider. It's cast through as it is now, holes dug and all.
    #[test]
    fn casts_hit_a_tile_worlds_tiles_wherever_they_go() {
        let generator = TileGen {
            seed: 6,
            width: 96,
            height: 80,
            ..TileGen::default()
        };
        let legend: Vec<Tile> = ['g', 'd', '#', 'o']
            .map(|symbol| Tile::new(symbol, 0).solid())
            .into();
        let mut at = placed(3.0, -2.0);
        at.rotation = Quat::from_rotation_z(0.3);
        at.scale = Vec2::new(0.5, 0.75).extend(1.0);
        let map = TileMap {
            tiles: generator.generate(),
            legend: legend.clone().into(),
            ..TileMap::default()
        };
        let tiles = TileWorld {
            legend: legend.into(),
            ..TileWorld::default()
        };
        let [mut mapped, mut endless] = [World::default(), World::default()];
        mapped.spawn((at, fixed(), map));
        let tiles = endless.spawn((at, fixed(), tiles, generator));
        for world in [&mut mapped, &mut endless] {
            step(world, 1);
        }
        let physics = endless.resource::<Physics2D>().expect("stepped");
        assert_eq!(physics.tile_world_chunks(tiles), [0, 0]);
        // From the sky over the map's middle and from a cave dug in it, all round, short of the
        // map's edges, past which the world goes on.
        let place = |x: f64, y: f64| {
            let turned = at.rotation * DVec2::new(x * 0.5, y * 0.75).as_vec2().extend(0.0);
            at.translation.truncate() + turned.truncate().as_dvec2()
        };
        for world in [&mut mapped, &mut endless] {
            carve_tiles(world, place(48.0, -60.0).as_vec2(), 3.0, ' ');
        }
        step(&mut mapped, 1);
        let shapes = [
            None,
            Some(CastShape2D::Circle { radius: 0.4 }),
            Some(CastShape2D::Box {
                size: Vec2::new(1.3, 0.6),
            }),
        ];
        let mut hits = 0;
        for (start, reach) in [(place(48.0, -12.0), 22.0), (place(48.0, -60.0), 9.0)] {
            for turn in 0..48u8 {
                let way = Vec2::from_angle(f32::from(turn) * 0.131);
                let ray = Ray2D::new(start, way).within(reach);
                for shape in shapes {
                    let turned = Quat::from_rotation_z(0.7);
                    let cast = |world: &World| match shape {
                        Some(shape) => world.cast_shape_2d(shape, turned, ray),
                        None => world.cast_ray_2d(ray),
                    };
                    let (Some(solid), Some(tile)) = (cast(&mapped), cast(&endless)) else {
                        assert_eq!(cast(&mapped), cast(&endless), "{shape:?} {way}");
                        continue;
                    };
                    let near = (tile.distance - solid.distance).abs() < 1e-3;
                    let faces = tile.normal.abs_diff_eq(solid.normal, 1e-2);
                    assert!(near && faces, "{shape:?} {way}: {tile:?}, not {solid:?}");
                    assert_eq!(tile.entity, tiles);
                    hits += 1;
                }
            }
        }
        assert!(hits > 150, "{hits}");
        // A solid footprint stops a cast as it stops a body: here, 6 tiles down.
        let crate_at = Transform::from_translation(TileWorld::middle([48, 11]).extend(0.0));
        let footprint = crate::Footprint {
            solid: true,
            ..crate::Footprint::default()
        };
        let boxed = endless.spawn((crate_at, footprint));
        endless.set_parent(boxed, Some(tiles)).expect("parented");
        let way = (at.rotation * Vec3::NEG_Y).truncate();
        let hit = endless.cast_ray_2d(Ray2D::new(place(48.5, -5.0), way));
        let hit = hit.expect("the footprint");
        assert!((hit.distance - 4.5).abs() < 1e-3, "{hit:?}");
        assert_eq!(endless.cast_ray_2d(down(0.0).excluding(tiles)), None);
        // What a point is in is found as far from anything that moves.
        let within = hit.point + way.as_dvec2() * 0.1;
        assert_eq!(endless.collider_at_2d(within, None), Some(tiles));
        assert_eq!(endless.collider_at_2d(place(48.5, -5.0), None), None);
    }

    /// A cast that comes to a tile world's wall exactly where two of its tiles meet hits the wall's
    /// face, from either side, not the tiles' sides inside it.
    #[test]
    fn casts_at_a_seam_hit_the_walls_face() {
        let mut tiles = TileWorld {
            legend: vec![Tile::new('#', 0).solid()].into(),
            ..TileWorld::default()
        };
        for row in 0..5 {
            assert!(tiles.set(None::<&TileGen>, [0, row], '#'));
        }
        let mut world = World::default();
        let wall = world.spawn((Transform::IDENTITY, fixed(), tiles));
        step(&mut world, 1);
        for (x, way) in [(3.0, Vec2::NEG_X), (-2.0, Vec2::X)] {
            for slope in [Vec2::Y, Vec2::NEG_Y] {
                let from = DVec2::new(x, -2.0 - 2.0 * f64::from(slope.y));
                let hit = world.cast_ray_2d(Ray2D::new(from, way + slope));
                let hit = hit.map(|hit| (hit.entity, hit.normal));
                assert_eq!(hit, Some((wall, -way)), "{way} {slope}");
            }
        }
    }

    /// Casts allocate nothing, in a tile world too.
    #[test]
    fn casts_allocate_nothing() {
        let (mut world, ..) = stepped();
        let tiles = TileWorld {
            legend: vec![Tile::new('#', 0).solid()].into(),
            ..TileWorld::default()
        };
        world.spawn((placed(0.0, -40.0), fixed(), tiles, TileGen::default()));
        step(&mut world, 1);
        let cast = |world: &World| {
            let ball = CastShape2D::Circle { radius: 0.4 };
            let across = Ray2D::new(DVec2::new(-20.0, 1.7), Vec2::X);
            let rays = [down(0.1), down(20.0), across].map(|ray| {
                let swept = world.cast_shape_2d(ball, Quat::IDENTITY, ray);
                [world.cast_ray_2d(ray), swept]
            });
            rays.as_flattened().iter().flatten().count()
        };
        cast(&world);
        let (allocated, hits) = crate::allocations::counted(|| cast(&world));
        assert_eq!((allocated, hits), (0, 5));
    }
}
