//! A sand grid's colliders: a collider per chunk of cells, each rebuilt only as its solid cells
//! change.

use gg_core::math::{UVec2, Vec3};
use rapier2d::prelude::{ColliderHandle, RigidBodyHandle};
use serde::{Deserialize, Serialize};

use super::tiles::boxes_collider;
use super::{Rapier, replace};
use crate::Sand;
use crate::sand::CHUNK;

/// Rows of a chunk, each a word of its solid cells.
const ROWS: usize = CHUNK as usize;

/// A body's colliders of its [`Sand`] grid's solid cells: one per chunk of 64 by 64 that has any.
///
/// A chunk's boxes merge runs of solid cells in a row, then rows of the same runs. A step rebuilds
/// only the chunks whose solid cells differ from those it last took in.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub(super) struct SandColliders {
    /// The grid's size in cells as last taken in. Another builds every chunk.
    pub(super) size: [u32; 2],
    /// Each chunk's collider, row by row.
    pub(super) chunks: Vec<Option<ColliderHandle>>,
    /// Each chunk's solid cells as last taken in: [`ROWS`] words a chunk, a bit a cell. A save
    /// leaves them out when they are the grid's own, as they are after a step.
    #[serde(skip)]
    pub(super) solid: Vec<u64>,
    /// Scratch: a chunk's rectangles.
    #[serde(skip)]
    rects: Vec<[UVec2; 2]>,
}

impl SandColliders {
    /// Every collider, for a load to check that each is on its body.
    pub(super) fn handles(&self) -> impl Iterator<Item = ColliderHandle> + '_ {
        self.chunks.iter().flatten().copied()
    }

    /// Whether it has no collider.
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.chunks.iter().all(Option::is_none)
    }

    /// Removes every collider.
    pub(super) fn clear(&mut self, rapier: &mut Rapier, body: RigidBodyHandle) {
        for handle in &mut self.chunks {
            replace(rapier, handle, None, body);
        }
        self.chunks.clear();
        self.solid.clear();
        self.size = [0; 2];
    }

    /// The solid cells of every chunk of `sand`, as [`solid`](Self::solid) holds them.
    pub(super) fn solid_of(sand: &Sand) -> Vec<u64> {
        let [across, down] = sand.cells.chunks();
        let mut solid = vec![0; (across * down) as usize * ROWS];
        for (chunk, words) in solid.as_chunks_mut::<ROWS>().0.iter_mut().enumerate() {
            sand.solid_chunk(chunk, words);
        }
        solid
    }

    /// Builds every chunk's collider of `sand` afresh, scaled by `scale`, on `body`.
    ///
    /// A rebuild charges each chunk's solid cells and slot before it makes them, and past its
    /// budget builds nothing ([`Rapier::charge`]).
    pub(super) fn build(
        &mut self,
        rapier: &mut Rapier,
        sand: &Sand,
        scale: Vec3,
        body: RigidBodyHandle,
    ) {
        let _zone = gg_core::zone!();
        self.clear(rapier, body);
        let [across, down] = sand.cells.chunks();
        let chunk = ROWS * size_of::<u64>() + size_of::<Option<ColliderHandle>>();
        if !rapier.charge((across * down) as usize * chunk) {
            return;
        }
        self.size = [sand.cells.width(), sand.cells.height()];
        self.solid = Self::solid_of(sand);
        self.chunks.reserve_exact(self.solid.len() / ROWS);
        for chunk in 0..self.solid.len() / ROWS {
            let mut handle = None;
            let made = self.chunk_collider(rapier, chunk, across, scale);
            replace(rapier, &mut handle, made, body);
            self.chunks.push(handle);
        }
    }

    /// Takes in what changed of `sand`'s solid cells since the last step, rebuilding the chunks
    /// whose cells did. A new size or `scale` (`rescaled`) builds every chunk.
    pub(super) fn take(
        &mut self,
        rapier: &mut Rapier,
        sand: &Sand,
        (scale, rescaled): (Vec3, bool),
        body: RigidBodyHandle,
    ) {
        let [across, down] = sand.cells.chunks();
        let chunks = (across * down) as usize;
        let size = [sand.cells.width(), sand.cells.height()];
        if rescaled || size != self.size || self.chunks.len() != chunks {
            self.build(rapier, sand, scale, body);
            return;
        }
        if self.solid.len() != chunks * ROWS {
            // A load whose words weren't saved: they were the grid's own.
            self.solid = Self::solid_of(sand);
            return;
        }
        let mut words = [0; ROWS];
        for chunk in 0..chunks {
            sand.solid_chunk(chunk, &mut words);
            let held = &mut self.solid[chunk * ROWS..][..ROWS];
            if *held == words {
                continue;
            }
            held.copy_from_slice(&words);
            let made = self.chunk_collider(rapier, chunk, across, scale);
            replace(rapier, &mut self.chunks[chunk], made, body);
        }
    }

    /// The collider of chunk `chunk`'s solid cells, of chunks `across` a row, scaled by `scale`.
    /// `None` for a chunk without any, or past a rebuild's budget ([`Rapier::charge`]).
    ///
    /// It has no density, like a static body's, and no friction, like a wall's. It meets every
    /// collision group.
    fn chunk_collider(
        &mut self,
        rapier: &Rapier,
        chunk: usize,
        across: u32,
        scale: Vec3,
    ) -> Option<rapier2d::prelude::Collider> {
        let words = &self.solid[chunk * ROWS..][..ROWS];
        let corner = UVec2::new(chunk as u32 % across, chunk as u32 / across) * CHUNK;
        merged(words, corner, &mut self.rects);
        if !rapier.charge_boxes(self.rects.len()) {
            return None;
        }
        boxes_collider(&self.rects, scale, [u32::MAX; 2])
    }
}

/// Into `rects`, rectangles covering the set bits of `words`, a word a row, from `corner`: each
/// run of a row, grown down while the rows below have the same run.
fn merged(words: &[u64], corner: UVec2, rects: &mut Vec<[UVec2; 2]>) {
    rects.clear();
    // The rectangles the last row grew or opened, by index: a row has at most 32 runs.
    let (mut open, mut opens) = ([0usize; 32], 0);
    for (y, &word) in (0..).zip(words) {
        let (mut next, mut nexts) = ([0usize; 32], 0);
        let mut bits = word;
        while bits != 0 {
            let start = bits.trailing_zeros();
            let length = (!(bits >> start)).trailing_zeros();
            bits &= !(run_mask(length) << start);
            let at = UVec2::new(corner.x + start, corner.y + y);
            let above = (open[..opens].iter().copied())
                .find(|&r| rects[r][0].x == at.x && rects[r][1].x == length);
            let r = match above {
                Some(r) => {
                    rects[r][1].y += 1;
                    r
                }
                None => {
                    rects.push([at, UVec2::new(length, 1)]);
                    rects.len() - 1
                }
            };
            next[nexts] = r;
            nexts += 1;
        }
        (open, opens) = (next, nexts);
    }
}

/// A word of `length` low bits set.
fn run_mask(length: u32) -> u64 {
    if length >= 64 {
        u64::MAX
    } else {
        (1 << length) - 1
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Vec2;

    use super::super::tests::{crate_at, step, transform};
    use super::*;
    #[cfg(feature = "dev")]
    use crate::BoxCollider2D;
    use crate::{BodyType, Entity, Physics2D, RigidBody2D, Transform, World};

    /// Runs merge down while rows below repeat them, and every set bit is covered once.
    #[test]
    fn runs_merge_into_rectangles() {
        let words = [0b0110_0111, 0b0110_0111, 0b0000_0111, u64::MAX, 1 << 63];
        let mut rects = Vec::new();
        merged(&words, UVec2::new(64, 128), &mut rects);
        let rect = |x: u32, y: u32, w, h| [UVec2::new(64 + x, 128 + y), UVec2::new(w, h)];
        assert_eq!(
            rects,
            [
                rect(0, 0, 3, 3),
                rect(5, 0, 2, 2),
                rect(0, 3, 64, 1),
                rect(63, 4, 1, 1)
            ]
        );
    }

    /// A static grid 130 cells across and 70 down at the origin, its bottom 10 rows rock: its
    /// top at y -60, over chunks 3 across and 2 down.
    fn ground(world: &mut World) -> Entity {
        use gg_core::math::Vec4;

        use crate::{SandMaterial, SandMotion};
        let materials = vec![
            SandMaterial::new("air", SandMotion::Static, 0.0, Vec4::ZERO),
            SandMaterial::new("rock", SandMotion::Static, 3.0, Vec4::ONE),
        ];
        let mut sand = Sand::new(130, 70, materials);
        for (x, y) in (0..130).flat_map(|x| (60..70).map(move |y| (x, y))) {
            sand.set(x, y, 1);
        }
        let body = RigidBody2D {
            body_type: BodyType::Static,
            ..RigidBody2D::default()
        };
        world.spawn((Transform::IDENTITY, body, sand))
    }

    fn colliders(world: &World, entity: Entity) -> Vec<Option<ColliderHandle>> {
        let physics = world.resource::<Physics2D>().expect("stepped");
        let linked = physics.links.get(entity).expect("linked");
        linked.sand.chunks.clone()
    }

    /// A box rests on a grid's rock, and falls into a hole painted under it, which rebuilds only
    /// its chunk's collider. A grid of air has none.
    #[test]
    fn a_box_rests_on_sand_until_its_cells_go() {
        let mut world = World::seeded(5);
        let ground = ground(&mut world);
        let dropped = crate_at(&mut world, 40.5, -50.0, 0.0);
        step(&mut world, 240);
        let y = transform(&world, dropped).translation.y;
        assert!((y - -59.5).abs() < 0.02, "rests on the rock's top: {y}");
        let before = colliders(&world, ground);
        assert_eq!(before.len(), 6);
        assert!(before.iter().all(Option::is_some));
        let dug = crate::paint_sand(&mut world, Vec2::new(40.5, -60.5), 3.0, "air", None);
        assert!(dug > 0);
        step(&mut world, 120);
        let y = transform(&world, dropped).translation.y;
        assert!(y < -61.0, "falls into the hole: {y}");
        let after = colliders(&world, ground);
        for (chunk, (was, now)) in before.iter().zip(&after).enumerate() {
            assert_eq!(was == now, chunk != 0, "chunk {chunk}");
        }
        let sand = world.get_mut::<Sand>(ground).expect("a grid");
        sand.cells = crate::SandCells::default();
        sand.width = 0;
        step(&mut world, 1);
        let physics = world.resource::<Physics2D>().expect("stepped");
        assert!(physics.links.get(ground).expect("linked").sand.is_empty());
    }

    /// A world with a grid's body, saved whole and loaded, steps as it did.
    #[test]
    #[cfg(feature = "dev")]
    fn a_grid_saved_whole_steps_as_it_did() {
        let mut world = World::seeded(9);
        world.register_saved::<Physics2D>().expect("saved");
        ground(&mut world);
        crate_at(&mut world, 40.5, -55.0, 0.3);
        step(&mut world, 30);
        let mut text = String::new();
        world.save_whole(&mut text).expect("saved");
        let mut loaded = World::seeded(1);
        for registered in [
            loaded.register::<Transform>(),
            loaded.register::<RigidBody2D>(),
            loaded.register::<BoxCollider2D>(),
            loaded.register::<Sand>(),
            loaded.register_saved::<Physics2D>(),
        ] {
            registered.expect("registered");
        }
        let lines = (1..).zip(text.lines());
        let changes = loaded.load_whole(lines, true).expect("loaded");
        assert!(changes.is_empty(), "{changes:?}");
        step(&mut world, 60);
        step(&mut loaded, 60);
        assert_eq!(loaded.hash(), world.hash(), "stepped on");
    }
}
