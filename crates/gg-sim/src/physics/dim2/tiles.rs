//! A tile map's colliders: a collider per chunk of tiles, each rebuilt only as its tiles change.

use gg_core::math::{UVec2, Vec2, Vec3};
use rapier2d::prelude::{
    Collider, ColliderBuilder, ColliderHandle, Pose, RigidBodyHandle, SharedShape,
};
use serde::{Deserialize, Serialize};

use super::{Rapier, met, replace, vector};
use crate::TileMap;
use crate::tile_map::{Lookup, Window, row_chars, solid_rects_of};

/// Tiles across and down a chunk. A dig rebuilds the one chunk it's in, of at most this many
/// squared tiles, so its cost doesn't grow with the map.
pub(super) const CHUNK: u32 = 32;

/// A body's colliders of its tile map's solid tiles: one per chunk that has any.
///
/// Chunk `x`, `y` covers columns from `x * CHUNK` and rows from `y * CHUNK`. Each 32-row band
/// stores only chunks up to its own longest row in CSR form (`starts`), so a long row over many
/// short or empty rows allocates no rectangular grid of empty slots. Its boxes merge runs of solid
/// tiles as [`TileMap::solid_rects`] does, within the chunk. So a map no larger than a chunk
/// collides exactly as when the whole map was one collider.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct TileColliders {
    /// Chunks across in legacy rectangular saves. 0 for band-scoped (`starts` non-empty) and
    /// whole-map saves from before chunks.
    #[serde(default)]
    pub(super) across: u32,
    /// Where each 32-row band starts in `chunks`, plus where the last ends (`bands + 1` entries).
    /// Band `y` occupies `chunks[starts[y]..starts[y + 1]]`. Empty for legacy rectangular or
    /// whole-map saves, and when a map has no chunks.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(super) starts: Vec<u32>,
    /// Each chunk's collider, band by band.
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
            starts: Vec::new(),
            chunks: whole.into_iter().map(Some).collect(),
        }
    }

    /// Whether the stored band offsets and chunk layout are well-formed.
    pub(super) fn valid(&self) -> bool {
        if !self.starts.is_empty() {
            self.across == 0
                && self.starts.len() >= 2
                && self.starts[0] == 0
                && self.starts.windows(2).all(|w| w[0] <= w[1])
                && *self.starts.last().expect("at least two starts") as usize == self.chunks.len()
        } else if self.across > 0 {
            self.chunks.len().is_multiple_of(self.across as usize)
        } else {
            self.chunks.len() <= 1
        }
    }

    /// Removes every collider.
    pub(super) fn clear(&mut self, rapier: &mut Rapier, body: RigidBodyHandle) {
        for handle in &mut self.chunks {
            replace(rapier, handle, None, body);
        }
        self.chunks.clear();
        self.starts.clear();
        self.across = 0;
    }

    /// Builds every chunk's collider of `map` afresh, scaled by `scale`, on `body`.
    ///
    /// It reads each row once per band, so its time and chunk slots grow with each band's own
    /// width rather than the widest row times all bands. A rebuild charges the band offsets and
    /// slots before allocating them; past the budget it builds nothing ([`Rapier::charge`]).
    pub(super) fn build(
        &mut self,
        rapier: &mut Rapier,
        map: &TileMap,
        scale: Vec3,
        body: RigidBodyHandle,
    ) {
        let _zone = gg_core::zone!();
        self.clear(rapier, body);
        let columns = |rows: &[String]| {
            rows.iter()
                .map(|row| row.chars().count())
                .max()
                .unwrap_or(0)
        };
        let mut bands = 0usize;
        let mut slots = 0usize;
        for band in map.tiles.chunks(CHUNK as usize) {
            bands += 1;
            slots = slots.saturating_add(columns(band).div_ceil(CHUNK as usize));
        }
        if slots == 0 {
            return;
        }
        if u32::try_from(slots).is_err() {
            let _ = rapier.charge(usize::MAX);
            return;
        }
        let bytes = (bands + 1)
            .saturating_mul(size_of::<u32>())
            .saturating_add(slots.saturating_mul(size_of::<Option<ColliderHandle>>()));
        if !rapier.charge(bytes) {
            return;
        }
        self.starts.reserve_exact(bands + 1);
        self.chunks.reserve_exact(slots);
        self.starts.push(0);
        let lookup = map.legend.lookup();
        let mut rects = Vec::new();
        for (y, band) in (0u32..).zip(map.tiles.chunks(CHUNK as usize)) {
            // Each of the band's rows' byte offset at the next chunk's first column.
            let mut read = [0; CHUNK as usize];
            let reach = columns(band).div_ceil(CHUNK as usize);
            for x in 0..reach as u32 {
                let rows = band.iter().zip(&mut read).map(|(row, read)| {
                    let rest = &row[*read..];
                    let end = rest.char_indices().nth(CHUNK as usize);
                    let end = end.map_or(rest.len(), |(end, _)| end);
                    *read += end;
                    rest[..end].chars()
                });
                let at = UVec2::new(x, y) * CHUNK;
                solid_rects_of(&lookup, rows, at, &mut rects);
                let made = collider_of(rapier, map, scale, &rects);
                let mut handle = None;
                replace(rapier, &mut handle, made, body);
                self.chunks.push(handle);
            }
            self.starts.push(self.chunks.len() as u32);
        }
    }

    /// Takes in `map`'s change from `was`, as physics last took the map in, and makes `was` the
    /// map as it is.
    ///
    /// Only the chunks whose tiles changed are built again. A change to what collides (the legend,
    /// groups or the number of rows), a band grown past its chunk reach, a legacy rectangular
    /// layout, or a new `scale` builds every chunk.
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
        let whole = !self.strips() && !self.chunks.is_empty();
        if rescaled || !alike || whole {
            self.build(rapier, map, scale, body);
            was.clone_from(map);
            return;
        }
        if map.tiles == was.tiles {
            return;
        }
        let bands = map.tiles.len().div_ceil(CHUNK as usize);
        if self.starts.is_empty() || self.starts.len() != bands + 1 {
            self.build(rapier, map, scale, body);
            was.clone_from(map);
            return;
        }
        // Chunks to build again: `(band, chunk_x, slot_index)`.
        let mut dirty = Vec::new();
        for (row, (now, then)) in (0u32..).zip(map.tiles.iter().zip(&mut was.tiles)) {
            if now == then {
                continue;
            }
            let Some([first, end]) = changed_columns(then, now) else {
                then.clone_from(now);
                continue;
            };
            let y = row / CHUNK;
            let band_start = self.starts[y as usize];
            let band_end = self.starts[y as usize + 1];
            let band_reach = (band_end - band_start).saturating_mul(CHUNK);
            if end > band_reach {
                self.build(rapier, map, scale, body);
                was.clone_from(map);
                return;
            }
            for x in first / CHUNK..=(end - 1) / CHUNK {
                dirty.push((y, x, (band_start + x) as usize));
            }
            then.clone_from(now);
        }
        dirty.sort_unstable();
        dirty.dedup();
        let mut rects = Vec::new();
        let lookup = map.legend.lookup();
        for (y, x, index) in dirty {
            let at = UVec2::new(x, y);
            let made = chunk_collider(rapier, (map, &lookup), at, scale, &mut rects);
            replace(rapier, &mut self.chunks[index], made, body);
        }
    }
}

impl TileColliders {
    /// Whether a snapshot file holds its colliders' shapes as placeholders, built again from the
    /// map as loaded ([`shapes`](Self::shapes)): all but a save's from before chunks.
    pub(super) fn strips(&self) -> bool {
        !self.starts.is_empty() || self.across > 0
    }

    /// The shape each chunk's collider has, built again from `map`, as the last step took it in,
    /// scaled by `scale`, onto `shapes`: each collider's handle and shape.
    ///
    /// Returns false if the layout is malformed or a chunk with a collider has no solid tiles in
    /// `map`, which isn't then the map its colliders were built from.
    pub(super) fn shapes(
        &self,
        rapier: &Rapier,
        map: &TileMap,
        scale: Vec3,
        shapes: &mut Vec<(ColliderHandle, SharedShape)>,
    ) -> bool {
        if !self.strips() {
            return true;
        }
        if !self.valid() {
            return false;
        }
        let mut rects = Vec::new();
        let lookup = map.legend.lookup();
        if !self.starts.is_empty() {
            for (y, range) in (0u32..).zip(self.starts.windows(2)) {
                let [start, end] = [range[0] as usize, range[1] as usize];
                for (x, &handle) in (0u32..).zip(&self.chunks[start..end]) {
                    let Some(handle) = handle else {
                        continue;
                    };
                    let at = UVec2::new(x, y);
                    let Some(made) = chunk_collider(rapier, (map, &lookup), at, scale, &mut rects)
                    else {
                        return false;
                    };
                    shapes.push((handle, made.shared_shape().clone()));
                }
            }
        } else if self.across > 0 {
            for (index, &handle) in (0u32..).zip(&self.chunks) {
                let Some(handle) = handle else {
                    continue;
                };
                let at = UVec2::new(index % self.across, index / self.across);
                let Some(made) = chunk_collider(rapier, (map, &lookup), at, scale, &mut rects)
                else {
                    return false;
                };
                shapes.push((handle, made.shared_shape().clone()));
            }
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
/// each of their rectangles. `None` for a chunk without solid tiles, or past a rebuild's budget
/// ([`Rapier::charge`]). `lookup` is of `map`'s legend, made once for all the chunks built.
/// `rects` is scratch.
///
/// It has no density, like a static body's, and no friction, like a wall's.
fn chunk_collider(
    rapier: &Rapier,
    (map, lookup): (&TileMap, &Lookup<'_>),
    at: UVec2,
    scale: Vec3,
    rects: &mut Vec<[UVec2; 2]>,
) -> Option<Collider> {
    let [x, y] = [at.x * CHUNK, at.y * CHUNK];
    let window = Window {
        columns: [x, x.saturating_add(CHUNK)],
        rows: [y, y.saturating_add(CHUNK)],
    };
    map.solid_rects_by(lookup, window, rects);
    collider_of(rapier, map, scale, rects)
}

/// The collider of `map`'s chunk of rectangles `rects`, scaled by `scale`. `None` for none, or past
/// a rebuild's budget ([`Rapier::charge`]).
fn collider_of(
    rapier: &Rapier,
    map: &TileMap,
    scale: Vec3,
    rects: &[[UVec2; 2]],
) -> Option<Collider> {
    if !rapier.charge_boxes(rects.len()) {
        return None;
    }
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

    /// Chunks built together, reading each row once, are those built one by one from their
    /// windows of the map: the same boxes, and none past every row's end. The map's rows are
    /// ragged, some empty, some of characters of several bytes, over three bands of chunks.
    #[test]
    fn chunks_built_together_are_those_built_one_by_one() {
        use rapier2d::prelude::RigidBodyBuilder;

        use crate::Tile;

        let row = |y: usize| -> String {
            let length = (y * 37) % 150;
            let tile = |x: usize| match (x * 7 + y * 3) % 5 {
                0 | 1 => '#',
                2 => 'é',
                3 => '.',
                _ => '·',
            };
            if y % 9 == 4 {
                return String::new();
            }
            (0..length).map(tile).collect()
        };
        let map = TileMap {
            tiles: (0..80).map(row).collect(),
            legend: vec![
                Tile::new('#', 0).solid(),
                Tile::new('é', 0).solid(),
                Tile::new('.', 0),
            ]
            .into(),
            ..TileMap::default()
        };
        let mut physics = super::super::Physics2D::default();
        let rapier = &mut physics.rapier;
        let body = rapier.bodies.insert(RigidBodyBuilder::fixed());
        let scale = Vec3::new(2.0, 0.5, 1.0);
        let mut built = TileColliders::default();
        built.build(rapier, &map, scale, body);
        assert_eq!(built.across, 0);
        assert!(built.valid());
        assert_eq!(built.starts, [0, 5, 10, 15]);
        assert_eq!(built.chunks.len(), 15);
        let boxes = |collider: &Collider| {
            let compound = collider.shape().as_compound().expect("boxes");
            let shapes = compound.shapes().iter();
            let boxes = shapes.map(|(at, shape)| format!("{at:?} {:?}", shape.as_cuboid()));
            boxes.collect::<Vec<_>>()
        };
        let mut rects = Vec::new();
        let mut found = 0;
        let lookup = map.legend.lookup();
        for (y, range) in (0u32..).zip(built.starts.windows(2)) {
            let [start, end] = [range[0] as usize, range[1] as usize];
            for (x, handle) in (0u32..).zip(&built.chunks[start..end]) {
                let at = UVec2::new(x, y);
                let alone = chunk_collider(rapier, (&map, &lookup), at, scale, &mut rects);
                let together = handle.map(|handle| &rapier.colliders[handle]);
                match (together, alone) {
                    (Some(together), Some(alone)) => {
                        assert_eq!(boxes(together), boxes(&alone), "chunk {at}");
                        found += 1;
                    }
                    (None, None) => {}
                    (together, alone) => panic!("chunk {at}: {together:?} {alone:?}"),
                }
            }
        }
        assert!(found > 8, "{found} chunks with boxes");
    }

    /// Each 32-row band stores only chunks up to its own longest row: an empty middle band takes
    /// zero slots, in-band edits rebuild only the dirty slot, and widening a narrow band rebuilds.
    #[test]
    fn ragged_bands_store_only_their_own_width_and_update_in_place() {
        use rapier2d::prelude::RigidBodyBuilder;

        let mut tiles = vec![String::new(); 70];
        tiles[0] = "#".repeat(100); // band 0: 4 chunks
        // band 1 (rows 32..64): all empty -> 0 chunks
        tiles[64] = "#".repeat(40); // band 2: 2 chunks
        let mut map = TileMap {
            tiles,
            legend: vec![crate::Tile::new('#', 0).solid()].into(),
            ..TileMap::default()
        };
        let mut physics = super::super::Physics2D::default();
        let rapier = &mut physics.rapier;
        let body = rapier.bodies.insert(RigidBodyBuilder::fixed());
        let mut built = TileColliders::default();
        built.build(rapier, &map, Vec3::ONE, body);
        assert!(built.valid());
        assert_eq!(built.across, 0);
        assert_eq!(built.starts, [0, 4, 4, 6]);
        assert_eq!(built.chunks.len(), 6);
        let before = built.chunks.clone();

        // Edit inside band 2, chunk 0: only slot 4 changes.
        let mut was = map.clone();
        map.tiles[64].replace_range(0..1, " ");
        built.take(rapier, (&map, &mut was), (Vec3::ONE, false), body);
        assert_eq!(built.starts, [0, 4, 4, 6]);
        for (i, (now, was)) in built.chunks.iter().zip(&before).enumerate() {
            assert_eq!(now == was, i != 4, "slot {i}");
        }

        // Widen band 1 from 0 to 1 chunk: triggers band-scoped rebuild.
        map.tiles[40] = "#".repeat(10);
        built.take(rapier, (&map, &mut was), (Vec3::ONE, false), body);
        assert!(built.valid());
        assert_eq!(built.starts, [0, 4, 5, 7]);
        assert_eq!(built.chunks.len(), 7);
    }

    /// A map of 200 by 200 tiles that a legend of 70,000 lacks, under 1 MB of text, builds with a
    /// binary search of the legend's characters a tile: about 17 comparisons each. Going through
    /// the legend for each tile made 2.8 billion comparisons, a minute in a debug build.
    #[test]
    fn a_long_legend_is_searched_not_gone_through() {
        use rapier2d::prelude::RigidBodyBuilder;

        let legend = (0..70_000u32).map(|index| {
            let symbol = char::from_u32(0x4e00 + index % 20_000).expect("a character");
            crate::Tile::new(symbol, 0).solid()
        });
        let map = TileMap {
            tiles: vec!["é".repeat(200); 200],
            legend: legend.collect(),
            ..TileMap::default()
        };
        let mut physics = super::super::Physics2D::default();
        let rapier = &mut physics.rapier;
        let body = rapier.bodies.insert(RigidBodyBuilder::fixed());
        let mut built = TileColliders::default();
        let (looked, ()) = crate::tile_map::looks(|| built.build(rapier, &map, Vec3::ONE, body));
        assert_eq!(built.chunks.len(), 49);
        assert!(built.is_empty(), "no tile is solid");
        // A binary search a tile, and the sort of the legend's characters as the lookup's made.
        assert!(
            looked < 40_000 * 20 + 70_000 * 20,
            "compared {looked} times"
        );
    }

    /// A row of 200,000 tiles of two bytes each builds in a read of the row, not a read up to each
    /// chunk: some 15 ms in a debug build, where a chunk at a time took 16 s.
    #[test]
    fn a_long_row_builds_in_one_read() {
        use rapier2d::prelude::RigidBodyBuilder;

        let map = TileMap {
            tiles: vec!["é".repeat(200_000)],
            legend: vec![crate::Tile::new('#', 0).solid()].into(),
            ..TileMap::default()
        };
        let mut physics = super::super::Physics2D::default();
        let rapier = &mut physics.rapier;
        let body = rapier.bodies.insert(RigidBodyBuilder::fixed());
        let start = std::time::Instant::now();
        let mut built = TileColliders::default();
        built.build(rapier, &map, Vec3::ONE, body);
        let took = start.elapsed();
        assert_eq!(built.chunks.len(), 6_250);
        assert!(took.as_secs_f64() < 2.0, "took {took:?}");
    }
}
