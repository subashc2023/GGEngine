//! A tile map's colliders: a collider per chunk of tiles, each rebuilt only as its tiles change.

use gg_core::math::{UVec2, Vec2, Vec3};
use rapier2d::prelude::{
    Collider, ColliderBuilder, ColliderHandle, Pose, RigidBodyHandle, SharedShape,
};
use serde::{Deserialize, Serialize};

use super::{Rapier, met, replace, vector};
use crate::TileMap;
use crate::tile_map::{Window, row_chars};

/// Tiles across and down a chunk. A dig rebuilds the one chunk it's in, of at most this many
/// squared tiles, so its cost doesn't grow with the map.
pub(super) const CHUNK: u32 = 32;

/// A body's colliders of its tile map's solid tiles: one per chunk that has any.
///
/// Chunk `x`, `y` covers columns from `x * CHUNK` and rows from `y * CHUNK`. Its boxes merge runs of
/// solid tiles as [`TileMap::solid_rects`] does, within the chunk. So a map no larger than a chunk
/// collides exactly as when the whole map was one collider.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct TileColliders {
    /// Chunks across. 0 with a collider is one collider of the whole map, as a save from before
    /// chunks holds it: any change builds the chunks afresh.
    pub(super) across: u32,
    /// Each chunk's collider, row by row.
    pub(super) chunks: Vec<Option<ColliderHandle>>,
}

impl TileColliders {
    /// Every collider, for a load to check that each is on its body.
    pub(super) fn handles(&self) -> impl Iterator<Item = ColliderHandle> + '_ {
        self.chunks.iter().flatten().copied()
    }

    /// Whether it has no collider.
    #[cfg(test)]
    pub(super) fn is_empty(&self) -> bool {
        self.chunks.iter().all(Option::is_none)
    }

    /// The colliders of a save from before chunks: `whole`, the whole map's.
    pub(super) fn whole(whole: Option<ColliderHandle>) -> Self {
        Self {
            across: 0,
            chunks: whole.into_iter().map(Some).collect(),
        }
    }

    /// Removes every collider.
    pub(super) fn clear(&mut self, rapier: &mut Rapier, body: RigidBodyHandle) {
        for handle in &mut self.chunks {
            replace(rapier, handle, None, body);
        }
        self.chunks.clear();
        self.across = 0;
    }

    /// Builds every chunk's collider of `map` afresh, scaled by `scale`, on `body`.
    pub(super) fn build(
        &mut self,
        rapier: &mut Rapier,
        map: &TileMap,
        scale: Vec3,
        body: RigidBodyHandle,
    ) {
        let _zone = gg_core::zone!();
        self.clear(rapier, body);
        let width = map.tiles.iter().map(|row| row.chars().count()).max();
        let width = u32::try_from(width.unwrap_or(0)).unwrap_or(u32::MAX);
        let height = u32::try_from(map.tiles.len()).unwrap_or(u32::MAX);
        self.across = width.div_ceil(CHUNK);
        let down = height.div_ceil(CHUNK);
        let mut rects = Vec::new();
        for y in 0..down {
            for x in 0..self.across {
                let made = chunk_collider(map, UVec2::new(x, y), scale, &mut rects);
                let mut handle = None;
                replace(rapier, &mut handle, made, body);
                self.chunks.push(handle);
            }
        }
    }

    /// Takes in `map`'s change from `was`, as physics last took the map in, and makes `was` the
    /// map as it is.
    ///
    /// Only the chunks whose tiles changed are built again. A change to what collides (the legend,
    /// groups or the number of rows), a row grown past the chunks, or a new `scale` builds every
    /// chunk.
    pub(super) fn take(
        &mut self,
        rapier: &mut Rapier,
        (map, was): (&TileMap, &mut TileMap),
        (scale, rescaled): (Vec3, bool),
        body: RigidBodyHandle,
    ) {
        let alike = map.legend == was.legend
            && map.membership == was.membership
            && map.filter == was.filter
            && map.tiles.len() == was.tiles.len();
        let whole = self.across == 0 && !self.chunks.is_empty();
        if rescaled || !alike || whole {
            self.build(rapier, map, scale, body);
            was.clone_from(map);
            return;
        }
        if map.tiles == was.tiles {
            return;
        }
        // Chunks to build again, by index.
        let mut dirty = Vec::new();
        let reach = self.across.saturating_mul(CHUNK);
        for (row, (now, then)) in (0..).zip(map.tiles.iter().zip(&mut was.tiles)) {
            if now == then {
                continue;
            }
            let Some([first, end]) = changed_columns(then, now) else {
                then.clone_from(now);
                continue;
            };
            if end > reach {
                self.build(rapier, map, scale, body);
                was.clone_from(map);
                return;
            }
            let y = row / CHUNK;
            for x in first / CHUNK..=(end - 1) / CHUNK {
                dirty.push(y * self.across + x);
            }
            then.clone_from(now);
        }
        dirty.sort_unstable();
        dirty.dedup();
        let mut rects = Vec::new();
        for index in dirty {
            let at = UVec2::new(index % self.across, index / self.across);
            let made = chunk_collider(map, at, scale, &mut rects);
            replace(rapier, &mut self.chunks[index as usize], made, body);
        }
    }
}

impl TileColliders {
    /// Whether a snapshot file holds its colliders' shapes as placeholders, built again from the
    /// map as loaded ([`shapes`](Self::shapes)): all but a save's from before chunks.
    pub(super) fn strips(&self) -> bool {
        self.across > 0
    }

    /// The shape each chunk's collider has, built again from `map`, as the last step took it in,
    /// scaled by `scale`, onto `shapes`: each collider's handle and shape.
    ///
    /// Returns false if a chunk with a collider has no solid tiles in `map`, which isn't then the
    /// map its colliders were built from.
    pub(super) fn shapes(
        &self,
        map: &TileMap,
        scale: Vec3,
        shapes: &mut Vec<(ColliderHandle, SharedShape)>,
    ) -> bool {
        let mut rects = Vec::new();
        for (index, &handle) in (0..).zip(&self.chunks) {
            let (Some(handle), true) = (handle, self.strips()) else {
                continue;
            };
            let at = UVec2::new(index % self.across, index / self.across);
            let Some(made) = chunk_collider(map, at, scale, &mut rects) else {
                return false;
            };
            shapes.push((handle, made.shared_shape().clone()));
        }
        true
    }
}

/// The columns, first then past the last, at which `was` and `now` differ, if any.
///
/// A row longer than the other differs to its end.
fn changed_columns(was: &str, now: &str) -> Option<[u32; 2]> {
    let (mut first, mut last) = (None, 0);
    let (mut a, mut b) = (row_chars(was, 0, u32::MAX), row_chars(now, 0, u32::MAX));
    let mut column = 0u32;
    loop {
        match (a.next(), b.next()) {
            (None, None) => break,
            (x, y) => {
                if x != y {
                    first = first.or(Some(column));
                    last = column + 1;
                }
            }
        }
        column = column.saturating_add(1);
    }
    first.map(|first| [first, last])
}

/// The collider of chunk `at`'s solid tiles of `map`, scaled across and up by `scale`: a box for
/// each of their rectangles. `None` for a chunk without solid tiles. `rects` is scratch.
///
/// It has no density, like a static body's, and no friction, like a wall's.
fn chunk_collider(
    map: &TileMap,
    at: UVec2,
    scale: Vec3,
    rects: &mut Vec<[UVec2; 2]>,
) -> Option<Collider> {
    let [x, y] = [at.x * CHUNK, at.y * CHUNK];
    let window = Window {
        columns: [x, x.saturating_add(CHUNK)],
        rows: [y, y.saturating_add(CHUNK)],
    };
    map.solid_rects_in(window, rects);
    boxes_collider(rects, scale, [map.membership, map.filter])
}

/// The collider of rectangles `rects` of cells, each a unit along +X and -Y from the origin, scaled
/// by `scale`, in collision groups `[membership, filter]`. `None` for none.
pub(super) fn boxes_collider(
    rects: &[[UVec2; 2]],
    scale: Vec3,
    [membership, filter]: [u32; 2],
) -> Option<Collider> {
    if rects.is_empty() {
        return None;
    }
    let scale = scale.truncate();
    let boxes = rects.iter().map(|&[at, size]| {
        let size = size.as_vec2();
        let middle = Vec2::new(at.x as f32 + size.x / 2.0, -(at.y as f32) - size.y / 2.0);
        let (middle, size) = (middle * scale, size * scale);
        let half = size.abs() * 0.5;
        let shape = SharedShape::cuboid(half.x.into(), half.y.into());
        (Pose::from_translation(vector(middle)), shape)
    });
    let shape = ColliderBuilder::compound(boxes.collect())
        .density(0.0)
        .friction(0.0);
    Some(met(shape, false, membership, filter).build())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Rows differ from their first changed column to their last, or to the longer one's end.
    #[test]
    fn rows_differ_where_their_characters_do() {
        assert_eq!(changed_columns("####", "####"), None);
        assert_eq!(changed_columns("####", "#  #"), Some([1, 3]));
        assert_eq!(changed_columns("##", "##  "), Some([2, 4]));
        assert_eq!(changed_columns("é###", "é# #"), Some([2, 3]));
    }
}
