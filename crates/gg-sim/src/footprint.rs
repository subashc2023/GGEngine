//! Footprints: buildings of several tiles standing on a tile map or tile world, as a bed, a
//! furnace or a barn stands in a colony or farming game.

use gg_core::math::DVec2;

use crate::tile_gen::{Generator, mix};
use crate::tile_map::Lookup;
use crate::tile_world::{TileEdits, chunk_of};
use crate::{Component, Entity, Reflect, Slope, TileMap, TileWorld, World};

/// The most tiles a footprint covers each way. A larger size covers this many.
pub const MOST_ACROSS: u32 = 64;

/// The character a solid footprint's tiles hold in the tiles it blocks ([`blocked`]).
const BLOCKS: char = '#';

/// Makes its entity a building of several tiles on its parent's [`TileMap`] or [`TileWorld`]: a
/// bed, a furnace, a barn.
///
/// - **Tiles.** It covers tiles from the tile holding its origin, in its parent's space: `columns`
///   right and `rows` up, each at most [`MOST_ACROSS`]. So its origin's
///   tile is its front left, and a [`Stands`](crate::Stands) sprite on it draws after what stands
///   on the rows behind it.
/// - **Turned.** It has no turn of its own. A building turned a quarter is its `columns` and
///   `rows` swapped, and another sprite.
/// - **Solid.** A solid footprint blocks its tiles on its parent's
///   [`PathGrid`](crate::PathGrid): walkers go round it and rooms flood round it. On a tile world
///   with a body, its tiles collide as the world's solid tiles do. One that isn't solid, as a rug,
///   blocks nothing.
/// - **Drawn.** Drawing is its entity's: a sprite that [`Stands`](crate::Stands) on the world,
///   as a baked sheet's cell framed round its front left tile's middle.
/// - **Placing.** [`fits`] says whether one may stand at a tile.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Footprint {
    /// Tiles across.
    #[reflect(min = 1, default = 1)]
    pub columns: u32,
    /// Tiles up.
    #[reflect(min = 1, default = 1)]
    pub rows: u32,
    /// Whether walkers go round it.
    #[reflect(default = true)]
    pub solid: bool,
}

impl Default for Footprint {
    fn default() -> Self {
        Self {
            columns: 1,
            rows: 1,
            solid: true,
        }
    }
}

impl Component for Footprint {}

impl crate::ecs::Writable for Footprint {}

impl Footprint {
    /// Its tiles' columns and rows as it stands from front left tile `at`: least column and row,
    /// then most, both included.
    pub fn tiles(&self, [column, row]: [i64; 2]) -> [i64; 4] {
        let [across, up] = [self.columns, self.rows].map(|it| i64::from(it.clamp(1, MOST_ACROSS)));
        [
            column,
            row.saturating_sub(up - 1),
            column.saturating_add(across - 1),
            row,
        ]
    }
}

/// The front left tile and footprint of `entity`, if it has a [`Footprint`] and a transform: the
/// tile holding its origin in its parent's space.
fn placed(world: &World, entity: Entity) -> Option<([i64; 2], Footprint)> {
    let footprint = *world.get::<Footprint>(entity)?;
    let at = world.get::<crate::Transform>(entity)?.translation;
    let tile = TileWorld::tile_at(DVec2::new(at.x, at.y))?;
    Some((tile, footprint))
}

/// Each footprint on `grid`, a tile map's or tile world's entity: its child's entity, front left
/// tile and footprint, in child order.
pub fn footprints_on(
    world: &World,
    grid: Entity,
) -> impl Iterator<Item = (Entity, [i64; 2], Footprint)> + '_ {
    let children = world.children(grid).ok().into_iter().flatten();
    children.filter_map(move |child| placed(world, child).map(|(at, it)| (child, at, it)))
}

/// A digest of where `grid`'s solid footprints stand, which changes as one is added, moved,
/// resized or taken away. 0 for none.
pub(crate) fn digest_on(world: &World, grid: Entity) -> u64 {
    let solid = footprints_on(world, grid).filter(|(_, _, footprint)| footprint.solid);
    solid.fold(0, |state, (_, at, footprint)| {
        let rect = footprint.tiles(at);
        rect.iter()
            .fold(mix(state ^ 0xf007), |state, &it| mix(state ^ it as u64))
    })
}

/// The most bytes [`blocked`] makes for each of `grid`'s solid footprints, in order: its tiles' and
/// those of the chunks it's in, as if it shared none with another.
///
/// A load of a world from another run charges them before `blocked` runs. That bounds the tiles
/// `blocked` sets, though each set's time grows with its chunk's tiles (docs/DEFECTS.md's
/// Physics).
pub(crate) fn blocked_bytes(world: &World, grid: Entity) -> impl Iterator<Item = usize> + '_ {
    let solid = footprints_on(world, grid).filter(|(_, _, footprint)| footprint.solid);
    solid.map(|(_, at, footprint)| {
        let [left, top, right, bottom] = footprint.tiles(at);
        let side = i64::from(crate::tile_world::SIDE);
        let chunks = |from: i64, to: i64| to.div_euclid(side) - from.div_euclid(side) + 1;
        let tiles = (right - left + 1) * (bottom - top + 1);
        let chunks = chunks(left, right) * chunks(top, bottom);
        tiles as usize * BLOCKED_TILE + chunks as usize * BLOCKED_CHUNK
    })
}

/// What [`blocked_bytes`] charges for a tile a footprint blocks, in bytes: its place and
/// character, 8 bytes, in its chunk's list. The list doubles as it grows, and the lists it grew
/// through together take less than four times its tiles'. A debug build made 21 bytes a tile of
/// footprints of 64 tiles each way, spread apart (`rebuilt_physics_is_charged_for_what_it_makes`).
const BLOCKED_TILE: usize = 32;

/// What [`blocked_bytes`] charges for each chunk a footprint is in, in bytes: the chunk's entry
/// among the edits' chunks, about twice what a debug build made. Footprints of a tile each, each
/// in a chunk of its own, made 81 bytes a chunk beside their tiles.
const BLOCKED_CHUNK: usize = 192;

/// The tiles `grid`'s solid footprints block, as edits of [`BLOCKS`]: what a path grid and a tile
/// world's colliders read.
pub(crate) fn blocked(world: &World, grid: Entity) -> TileEdits {
    let mut edits = TileEdits::default();
    for (_, at, footprint) in footprints_on(world, grid) {
        if !footprint.solid {
            continue;
        }
        let [left, top, right, bottom] = footprint.tiles(at);
        for row in top..=bottom {
            for column in left..=right {
                if let Some((key, place)) = chunk_of([column, row]) {
                    edits.set(key, place, Some(BLOCKS));
                }
            }
        }
    }
    edits
}

/// Whether a footprint of `size`, columns and rows, may stand from front left tile `at` on `grid`, a tile map's or
/// tile world's entity, `ignoring` one footprint, as the one being moved.
///
/// It fits where each of its tiles:
///
/// - is on the map, for a tile map;
/// - isn't solid, as the legend says;
/// - on a tile world whose generator makes levels, is flat and on the level of the others;
/// - is under no other footprint of `grid`'s, solid or not.
///
/// What a tile may hold besides, as water or a floor of its own, is the game's to say. A `grid`
/// without tiles fits nothing.
pub fn fits(
    world: &World,
    grid: Entity,
    at: [i64; 2],
    size: [u32; 2],
    ignoring: Option<Entity>,
) -> bool {
    let [columns, rows] = size;
    let [across, up] = [columns, rows].map(|it| i64::from(it.clamp(1, MOST_ACROSS)));
    if at[0].checked_add(across - 1).is_none() || at[1].checked_sub(up - 1).is_none() {
        return false;
    }
    let rect = Footprint {
        columns,
        rows,
        solid: true,
    }
    .tiles(at);
    let overlaps =
        |[l, t, r, b]: [i64; 4]| l <= rect[2] && rect[0] <= r && t <= rect[3] && rect[1] <= b;
    let taken = footprints_on(world, grid)
        .any(|(entity, at, footprint)| Some(entity) != ignoring && overlaps(footprint.tiles(at)));
    if taken {
        return false;
    }
    let [left, top, right, bottom] = rect;
    let tiles = (top..=bottom).flat_map(|row| (left..=right).map(move |column| [column, row]));
    if let Some(map) = world.get::<TileMap>(grid) {
        let lookup = Lookup::new(&map.legend);
        return tiles.into_iter().all(|[column, row]| {
            let (Ok(column), Ok(row)) = (u32::try_from(column), u32::try_from(row)) else {
                return false;
            };
            map.symbol(column, row)
                .is_some_and(|symbol| !lookup.solid(symbol))
        });
    }
    let Some(world_tiles) = world.get::<TileWorld>(grid) else {
        return false;
    };
    // Its maker is made once, because making it digests the whole generator.
    let maker = crate::tile_world::maker(Generator::of(world, grid));
    let lookup = Lookup::new(&world_tiles.legend);
    let mut level = None;
    tiles.into_iter().all(|tile| {
        if chunk_of(tile).is_none() {
            return false;
        }
        let (here, slope) = TileWorld::level_made(maker.as_ref(), tile);
        let flat = slope == Slope::Flat && *level.get_or_insert(here) == here;
        flat && !lookup.solid(world_tiles.tile_made(maker.as_ref(), tile))
    })
}
