//! A tile world's colliders: a collider per chunk near a body that moves, built from the chunk's
//! tiles, and gone once nothing is near it.
//!
//! Snapshot files hold these colliders with a placeholder in place of each shape, and a load builds
//! the shapes again from the tiles ([`stripped`], [`with_shape`]). So a file holds the edits once,
//! not as rapier's boxes too.

use std::collections::BTreeMap;

use gg_core::math::{DAffine3, DQuat, DVec2, DVec3, UVec2, Vec2, Vec3};
use rapier2d::prelude::{
    Collider, ColliderBuilder, ColliderChanges, ColliderHandle, ColliderSet, Pose, RigidBodyHandle,
    SharedShape,
};
use serde::{Deserialize, Serialize};

use super::{Bullet2D, BulletEmitter2D, Physics2D, Rapier, at, met, replace, vector};
use crate::codes;
use crate::tile_gen::{Generator, Maker, mix};
use crate::tile_map::Lookup;
use crate::tile_world::{
    AREA, ChunkKey, Made, SIDE, TileChunks, TileEdits, TileWorld, added, around, chunk_corner,
    local_tile, made_by, maker,
};
use crate::{Entity, Error, Result, Tick, World};
use gg_diag::Code;

/// A body's colliders of its tile world's chunks near what moves.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct WorldColliders {
    /// What every chunk's collider was built by ([`built_by`]). A change builds them all again.
    pub(super) by: u64,
    /// Each chunk near: its collider, none for a chunk without solid tiles, and the digest of its
    /// edits and the tiles its footprints block, as built.
    pub(super) chunks: BTreeMap<ChunkKey, (Option<ColliderHandle>, u64)>,
    /// The tiles the world's solid footprints block, and their digest, as last looked. A copy and a
    /// load look again: their chunks' digests say whether that changed a collider.
    #[serde(skip)]
    pub(super) footprints: (u64, TileEdits),
}

/// What a rebuild charges for each chunk's layers it has [`TileChunks`] make: a byte a tile and
/// the chunk's slot, twice for the slots' room to double ([`Rapier::charge`]).
const MADE_LAYERS: usize = 2 * (AREA + 64);

/// The digest a chunk's collider is built from: its edits' and its blocked tiles'.
fn chunk_digest(tiles: &TileWorld, footprints: &TileEdits, key: ChunkKey) -> u64 {
    tiles.edits.digest_of(key) ^ mix(footprints.digest_of(key) ^ 0xf007)
}

/// What a chunk's collider is built by, beside its tiles: the generator, which characters are
/// solid, the groups and the scale.
fn built_by(tiles: &TileWorld, generator: Option<Generator<'_>>, scale: Vec3) -> u64 {
    let solid = tiles.legend.iter().map(|tile| {
        let symbol = tile
            .symbol
            .chars()
            .fold(0u64, |state, c| mix(state ^ u64::from(c)));
        mix(symbol ^ u64::from(tile.solid))
    });
    let words = [
        made_by(generator),
        u64::from(tiles.membership) << 32 | u64::from(tiles.filter),
        u64::from(scale.x.to_bits()) << 32 | u64::from(scale.y.to_bits()),
    ];
    (words.into_iter().chain(solid)).fold(0x2545_f491_4f6c_dd1d, |state, word| mix(state ^ word))
}

impl WorldColliders {
    /// Every collider.
    pub(super) fn handles(&self) -> impl Iterator<Item = ColliderHandle> + '_ {
        self.chunks.values().filter_map(|&(handle, _)| handle)
    }

    /// Whether it has no chunk.
    pub(super) fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// Removes every collider.
    pub(super) fn clear(&mut self, rapier: &mut Rapier, body: RigidBodyHandle) {
        for (handle, _) in self.chunks.values_mut() {
            replace(rapier, handle, None, body);
        }
        self.chunks.clear();
        self.by = 0;
    }

    /// Gives `body` the colliders of `tiles`' chunks in `near`, sorted, and takes away the rest.
    ///
    /// A chunk keeps its collider while its edits' digest is as built, and the world's generator,
    /// solid characters, groups and `scale` are. Chunks are built in key order, from `made`'s
    /// layers, made now if they aren't, stamped `pass`. A rebuild charges the layers it may make,
    /// and makes none past its budget ([`Rapier::charge`]).
    #[expect(
        clippy::too_many_arguments,
        reason = "what a world's colliders are built from"
    )]
    pub(super) fn take(
        &mut self,
        rapier: &mut Rapier,
        (tiles, generator, footprints): (&TileWorld, Option<Generator<'_>>, &TileEdits),
        made: &mut Made,
        pass: u64,
        scale: Vec3,
        body: RigidBodyHandle,
        near: &[ChunkKey],
        rects: &mut Vec<[UVec2; 2]>,
    ) {
        let by = built_by(tiles, generator, scale);
        if by != self.by {
            self.clear(rapier, body);
            self.by = by;
        }
        self.chunks.retain(|key, (handle, _)| {
            let kept = near.binary_search(key).is_ok();
            if !kept {
                replace(rapier, handle, None, body);
            }
            kept
        });
        if !rapier.charge(near.len() * MADE_LAYERS) {
            return;
        }
        made.want(near, pass, (tiles.most as usize).max(near.len()));
        let (mut scratch, mut lookup) = (None, None);
        for &key in near {
            let digest = chunk_digest(tiles, footprints, key);
            if self
                .chunks
                .get(&key)
                .is_some_and(|&(_, built)| built == digest)
            {
                continue;
            }
            let layers = match made.get(key) {
                Some(layers) => layers,
                None => {
                    let layers = scratch.get_or_insert_with(|| Box::new([0; AREA]));
                    fill(made.maker(), key, layers);
                    &**layers
                }
            };
            let made_by = (made.maker(), layers, footprints);
            let lookup = lookup.get_or_insert_with(|| tiles.lookup());
            let collider = chunk_collider(rapier, (tiles, lookup), made_by, key, scale, rects);
            let (handle, built) = self.chunks.entry(key).or_insert((None, digest));
            replace(rapier, handle, collider, body);
            *built = digest;
        }
    }

    /// The shape each collider has, built again from `tiles`, for a load: each collider's handle
    /// and shape.
    pub(super) fn shapes(
        &self,
        rapier: &Rapier,
        (tiles, generator, footprints): (&TileWorld, Option<Generator<'_>>, &TileEdits),
        scale: Vec3,
    ) -> Vec<(ColliderHandle, SharedShape)> {
        let maker = maker(generator);
        let lookup = tiles.lookup();
        let mut layers = Box::new([0; AREA]);
        let mut rects = Vec::new();
        let mut shapes = Vec::new();
        for (&key, &(handle, _)) in &self.chunks {
            let Some(handle) = handle else {
                continue;
            };
            fill(maker.as_ref(), key, &mut layers);
            let made_by = (maker.as_ref(), &*layers, footprints);
            let tiles = (tiles, &lookup);
            let collider = chunk_collider(rapier, tiles, made_by, key, scale, &mut rects);
            let shape = collider.map_or_else(placeholder, |it| it.shared_shape().clone());
            shapes.push((handle, shape));
        }
        shapes
    }
}

/// The workspace of a step's tile worlds: chunks near what moves, and a chunk's rectangles. A copy
/// is empty.
#[derive(Default)]
pub(super) struct Near {
    keys: Vec<ChunkKey>,
    rects: Vec<[UVec2; 2]>,
}

impl Clone for Near {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Physics2D {
    /// How many of `entity`'s tile world's chunks are near what moves, and how many have colliders.
    #[cfg(test)]
    pub(crate) fn tile_world_chunks(&self, entity: Entity) -> [usize; 2] {
        let Some(linked) = self.links.get(entity) else {
            return [0, 0];
        };
        [
            linked.world_tiles.chunks.len(),
            linked.world_tiles.handles().count(),
        ]
    }

    /// rapier's state as text, shapes and all.
    #[cfg(test)]
    pub(crate) fn rapier_text(&self) -> String {
        ron::to_string(&self.rapier).expect("written")
    }

    /// Gives each tile world's body the colliders of its chunks near each body that isn't fixed, a
    /// bullet and an emitter, and takes away the rest.
    ///
    /// A chunk is near a body when it's within the body's colliders' bounds, plus a chunk, plus how
    /// far the body goes in a tick at its velocity. A bullet's chunks are its sweep's. The chunks
    /// are made in the world's [`TileChunks`], stamped with its pass.
    ///
    /// Costs a lookup without tile worlds.
    pub(super) fn stream_worlds(&mut self, world: &mut World) {
        if world.component::<TileWorld>().is_none() {
            return;
        }
        let linked = &self.links.linked;
        if !(linked.iter()).any(|it| world.get::<TileWorld>(it.entity).is_some()) {
            return;
        }
        let _zone = gg_core::zone!();
        if !self.rapier.rebuilding {
            crate::footprint::sync(world);
        }
        added(world);
        world.resource_scope(|world, chunks: &mut TileChunks| self.stream_with(world, chunks));
    }

    fn stream_with(&mut self, world: &World, chunks: &mut TileChunks) {
        let Self {
            rapier,
            links,
            near,
            ..
        } = self;
        let pass = chunks.pass();
        let dt = Tick::DT.as_secs_f64();
        for linked in &mut links.linked {
            let Some(tiles) = world.get::<TileWorld>(linked.entity) else {
                continue;
            };
            let generator = Generator::of(world, linked.entity);
            let Some(own) = rapier.bodies.get(linked.body) else {
                continue;
            };
            let scale = linked.transform.scale;
            let side = scale.x.abs().min(scale.y.abs());
            if !(side.is_finite() && side > 0.0) {
                continue;
            }
            let pose = own.position();
            let placed = DAffine3::from_scale_rotation_translation(
                DVec3::new(f64::from(scale.x), f64::from(scale.y), 1.0),
                DQuat::from_rotation_z(pose.rotation.angle()),
                DVec3::new(pose.translation.x, pose.translation.y, 0.0),
            );
            let inverse = placed.inverse();
            let space = (&inverse, f64::from(side), f64::from(SIDE) * f64::from(side));
            near.keys.clear();
            // A rebuild charges the chunks' keys as they're found, and finds none past its budget.
            let found = |keys: &mut Vec<ChunkKey>, middle: DVec2, radius: f64| {
                let before = keys.len();
                near_point(middle, radius, space, keys);
                rapier.charge((keys.len() - before) * size_of::<ChunkKey>())
            };
            'bodies: for (handle, body) in rapier.bodies.iter() {
                if handle == linked.body || body.is_fixed() {
                    continue;
                }
                let travel = body.linvel().length() * dt;
                for &collider in body.colliders() {
                    let Some(collider) = rapier.colliders.get(collider) else {
                        continue;
                    };
                    let on_body = collider.position_wrt_parent().copied().unwrap_or_default();
                    let bounds = collider.shape().compute_aabb(&(*body.position() * on_body));
                    let middle = bounds.center();
                    let radius = bounds.half_extents().length() + travel;
                    let middle = DVec2::new(middle.x, middle.y);
                    if !found(&mut near.keys, middle, radius) {
                        break 'bodies;
                    }
                }
            }
            for (entity, bullet) in world.query::<(Entity, &Bullet2D)>() {
                let Ok(at) = world.global_transform(entity) else {
                    continue;
                };
                let travel = f64::from(bullet.velocity.length()) * dt;
                let radius = f64::from(bullet.radius) + travel;
                let middle = at.matrix.translation.truncate();
                if radius.is_finite() && !found(&mut near.keys, middle, radius) {
                    break;
                }
            }
            for (entity, _) in world.query::<(Entity, &BulletEmitter2D)>() {
                if let Ok(at) = world.global_transform(entity)
                    && !found(&mut near.keys, at.matrix.translation.truncate(), 0.0)
                {
                    break;
                }
            }
            near.keys.sort_unstable();
            near.keys.dedup();
            let made = chunks.of_mut(linked.entity, generator);
            let footprints = if rapier.rebuilding {
                let footprints = &mut linked.world_tiles.footprints;
                let digest = crate::footprint::digest_on(world, linked.entity);
                if footprints.0 != digest {
                    // A rebuild charges the tiles the footprints block before it finds them, and
                    // finds none past its budget.
                    let mut bytes = crate::footprint::blocked_bytes(world, linked.entity);
                    if !bytes.all(|bytes| rapier.charge(bytes)) {
                        return;
                    }
                    *footprints = (digest, crate::footprint::blocked(world, linked.entity));
                }
                footprints.1.clone()
            } else {
                crate::footprint::blocked_of(world, linked.entity)
            };
            (linked.world_tiles).take(
                rapier,
                (tiles, generator, &footprints),
                made,
                pass,
                scale,
                linked.body,
                &near.keys,
                &mut near.rects,
            );
        }
    }
}

/// Fills `layers` with what `maker` makes in chunk `key`: air without one.
fn fill(maker: Option<&Maker>, key: ChunkKey, layers: &mut [u8; AREA]) {
    match maker {
        Some(maker) => maker.square(chunk_corner(key), SIDE as usize, &mut layers[..]),
        None => layers.fill(0),
    }
}

/// The collider of chunk `key`'s solid tiles of `tiles`, made by `maker` as `layers` holds them,
/// changed by its edits, and those `footprints` block, scaled across and up by `scale`. `None` for
/// a chunk without solid tiles. `lookup` is of `tiles`' legend, made once for all its chunks.
/// `rects` is scratch.
///
/// It sits at the chunk's corner in its body's space, in `f64`, and its boxes about that corner,
/// so a chunk billions of tiles out is as precise as one at the origin. It has no density and no
/// friction, as a tile map's chunk has none. It's none past a rebuild's budget
/// ([`Rapier::charge`]).
fn chunk_collider(
    rapier: &Rapier,
    (tiles, lookup): (&TileWorld, &Lookup<'_>),
    (maker, layers, footprints): (Option<&Maker>, &[u8; AREA], &TileEdits),
    key: ChunkKey,
    scale: Vec3,
    rects: &mut Vec<[UVec2; 2]>,
) -> Option<Collider> {
    let mut solid = [false; AREA];
    let mut edits = tiles.edits.chunk(key).iter().peekable();
    for (place, solid) in (0..).zip(&mut solid) {
        let edited = edits
            .next_if(|&&(at, _)| at == place)
            .map(|&(_, symbol)| symbol);
        let byte = layers[usize::from(place)];
        let symbol = edited.unwrap_or_else(|| match maker {
            Some(maker) => maker.symbol_of(byte),
            None => ' ',
        });
        // A cliff's foot collides, whatever stands on it.
        *solid = lookup.solid(symbol) || maker.is_some_and(|maker| maker.foot(byte));
    }
    for &(place, _) in footprints.chunk(key) {
        solid[usize::from(place)] = true;
    }
    solid_rects(&solid, rects);
    if rects.is_empty() || !rapier.charge_boxes(rects.len()) {
        return None;
    }
    let scale = scale.truncate();
    let boxes = rects.iter().map(|&[at, size]| {
        let size = size.as_vec2();
        let middle = Vec2::new(at.x as f32 + size.x / 2.0, -(at.y as f32) - size.y / 2.0);
        let half = (size * scale).abs() * 0.5;
        let shape = SharedShape::cuboid(half.x.into(), half.y.into());
        (Pose::from_translation(vector(middle * scale)), shape)
    });
    let [column, row] = chunk_corner(key);
    let corner = DVec2::new(column as f64, -(row as f64)) * scale.as_dvec2();
    let shape = ColliderBuilder::compound(boxes.collect())
        .density(0.0)
        .friction(0.0)
        .position(Pose::from_translation(at(corner)));
    Some(met(shape, false, tiles.membership, tiles.filter).build())
}

/// Puts in `done` rectangles covering each of `solid`'s tiles once, each its top left tile's
/// column and row in the chunk, then its columns and rows: each row's runs merged with the runs of
/// the same columns in the rows below, as [`TileMap::solid_rects`](crate::TileMap::solid_rects)
/// merges them.
fn solid_rects(solid: &[bool; AREA], done: &mut Vec<[UVec2; 2]>) {
    done.clear();
    // Runs of the row above still open: start column, end column, top row.
    let mut open: Vec<(u32, u32, u32)> = Vec::new();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    for row in 0..=SIDE {
        runs.clear();
        if row < SIDE {
            let mut start = None;
            for column in 0..SIDE {
                match (solid[(row * SIDE + column) as usize], start) {
                    (true, None) => start = Some(column),
                    (false, Some(from)) => {
                        runs.push((from, column));
                        start = None;
                    }
                    _ => {}
                }
            }
            runs.extend(start.map(|from| (from, SIDE)));
        }
        open.retain(|&(from, to, top)| {
            let continued = runs.contains(&(from, to));
            if !continued {
                done.push([UVec2::new(from, top), UVec2::new(to - from, row - top)]);
            }
            continued
        });
        for &(from, to) in &runs {
            if !open.iter().any(|&(f, t, _)| (f, t) == (from, to)) {
                open.push((from, to, row));
            }
        }
    }
    done.sort_unstable_by_key(|[at, _]| (at.y, at.x));
}

/// Pushes onto `near` each chunk of a tile world near something at `middle`, in the world, within
/// `radius` units of it: the chunks within `radius` plus `margin` units, in the tile space whose
/// inverse is `inverse` and whose tiles are `scale` units.
pub(super) fn near_point(
    middle: DVec2,
    radius: f64,
    (inverse, scale, margin): (&DAffine3, f64, f64),
    near: &mut Vec<ChunkKey>,
) {
    around(local_tile(inverse, middle), (radius + margin) / scale, near);
}

/// The placeholder in place of a saved collider's shape: a ball of no size.
fn placeholder() -> SharedShape {
    SharedShape::ball(0.0)
}

/// A copy of `colliders` whose colliders `handles` hold the placeholder in place of their shapes,
/// all else as it was. `None` if a collider is changed since the last step, which nothing does
/// between ticks: its changes would be lost.
pub(super) fn stripped(
    colliders: &ColliderSet,
    handles: impl Iterator<Item = ColliderHandle>,
) -> Result<Option<ColliderSet>> {
    let mut out = colliders.clone();
    if !out.take_modified().is_empty() {
        return Ok(None);
    }
    for handle in handles {
        let Some(collider) = out.get(handle) else {
            continue;
        };
        let swapped = with_shape(collider, placeholder(), codes::PHYSICS_SAVE)?;
        *out.get_mut(handle).expect("there") = swapped;
    }
    // The handles `get_mut` listed, whose flags the copies took back.
    let _ = out.take_modified();
    Ok(Some(out))
}

/// Puts back the shape of each of `shapes`' colliders, all else as saved.
///
/// Fails with `physics.load` if a collider was changed since its last step as saved, or its text
/// doesn't read back.
pub(super) fn restore(
    colliders: &mut ColliderSet,
    shapes: Vec<(ColliderHandle, SharedShape)>,
) -> Result<()> {
    if shapes.is_empty() {
        return Ok(());
    }
    if !colliders.take_modified().is_empty() {
        let message = "a tile chunk's collider is saved changed since its last step";
        return Err(Error::new(codes::PHYSICS_LOAD, message));
    }
    for (handle, shape) in shapes {
        let Some(collider) = colliders.get(handle) else {
            continue;
        };
        let built = with_shape(collider, shape, codes::PHYSICS_LOAD)?;
        *colliders.get_mut(handle).expect("there") = built;
    }
    let _ = colliders.take_modified();
    Ok(())
}

/// A copy of `collider`, unchanged since its last step, with `shape`, and as unchanged.
///
/// rapier marks a collider whose shape is set as changed, which the next step would take as a new
/// shape: contacts would start afresh, and a restored world would part from the saved one. Nothing
/// clears the mark but a step, so the copy goes through rapier's own text, the mark taken out.
///
/// Fails with `code` if the text doesn't read back.
fn with_shape(collider: &Collider, shape: SharedShape, code: Code) -> Result<Collider> {
    let failed = |error: &dyn std::fmt::Display| Error::new(code, error.to_string());
    let mut copy = collider.clone();
    copy.set_shape(shape);
    let text = ron::to_string(&copy).map_err(|error| failed(&error))?;
    let marked = ron::to_string(&ColliderChanges::SHAPE).map_err(|error| failed(&error))?;
    let unmarked = ron::to_string(&ColliderChanges::empty()).map_err(|error| failed(&error))?;
    let [marked, unmarked] = [marked, unmarked].map(|flags| format!("changes:{flags}"));
    if text.matches(&marked).count() != 1 {
        let message = format!("a collider's text holds `{marked}` other than once");
        return Err(Error::new(code, message));
    }
    let text = text.replacen(&marked, &unmarked, 1);
    ron::from_str(&text).map_err(|error| failed(&error))
}
