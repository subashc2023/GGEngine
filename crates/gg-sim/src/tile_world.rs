//! Worlds of tiles made as they're explored: chunks made from a seed where something needs them,
//! and only the tiles changed since kept.

mod edits;
mod made;
#[cfg(test)]
mod tests;

use gg_core::math::{DVec2, Vec4};
use gg_renderer::{Sampler, Texture};

use edits::{CHUNK_BYTES, TILE_BYTES};
pub use edits::{ChunkEdits, TileEdits};
pub use made::TileChunks;
pub(crate) use made::added;
pub use made::{Made, stream};
#[doc(hidden)]
pub use made::{around, local_tile};

use crate::ecs::Writable;
use crate::tile_gen::{Generator, Maker};
use crate::tile_map::{Lookup, TileLegend};
use crate::{Component, Entity, EntityId, Reflect, Slope, Tile, World};

/// Tiles across and down a chunk: physics' chunk of a [`TileMap`](crate::TileMap) too, and at a
/// scale of 1, drawing's and the simulation's [`CHUNK`](crate::CHUNK) of units.
#[doc(hidden)]
pub const SIDE: u32 = 32;

/// Tiles a chunk holds.
#[doc(hidden)]
pub const AREA: usize = (SIDE * SIDE) as usize;

/// Each changed chunk's key and changed tiles in rows of chunks up to `y`, `y`'s included, in
/// order of rows of chunks, then columns.
#[doc(hidden)]
pub fn rows_to(edits: &TileEdits, y: i32) -> impl Iterator<Item = (ChunkKey, &[(u16, char)])> + '_ {
    edits.rows_to(y)
}

/// A chunk's key: its column of chunks, then its row of chunks, down. Chunk `x`, `y` holds the
/// columns from `32 x` and the rows from `32 y`.
pub type ChunkKey = [i32; 2];

/// The farthest [`TileWorld::carve`] reaches, in tiles.
const MOST_CARVED: f64 = 256.0;

/// A world of tiles without edges, made a chunk at a time from its entity's [`TileGen`](crate::TileGen)
/// or [`TerrainGen`](crate::TerrainGen) where something needs it, that keeps only the tiles changed
/// since.
///
/// - **Placement.** As a [`TileMap`](crate::TileMap)'s: column `c` of row `r` covers x from `c`
///   to `c + 1` and y from `-r - 1` to `-r`, in the entity's space, for any `c` and `r` of
///   `i64`'s whose chunk is of `i32`'s ([`chunk_of`]): some 68 billion tiles each way from the
///   origin. [`tile_at`](Self::tile_at) and [`middle`](Self::middle) convert, in `f64`.
/// - **Making.** A tile is its generator's at its column and row, which depend on the seed and the
///   place alone. So chunks made in any order, by any peer, are alike. In a world, the generator's
///   `width` is unused and rows go on below its `height`: the caves from row `height - lava` down
///   are lava. Without a generator, every tile is a space.
/// - **Edits.** `edits` holds, by chunk, the tiles that differ from the generator's. A tile set
///   back to the generator's leaves them. So the hash, snapshot files, a lockstep joiner's world
///   and scene files hold the seed and the changes, never the tiles made.
/// - **Chunks made.** No made tile is the world's state, because any can be made again. The world's
///   [`TileChunks`] keeps those within each [`StreamingSource`](crate::StreamingSource)'s radius,
///   and physics' near its bodies, up to `most`. Drawing keeps those the view sees. A chunk far
///   from all of them is dropped, its edits kept here.
/// - **Collision.** On an entity with a [`RigidBody2D`](crate::RigidBody2D), the solid tiles of
///   each chunk near a body that moves, a character or a bullet collide as one collider of boxes,
///   as a [`TileMap`](crate::TileMap)'s chunk does. Colliders of chunks no longer near go.
/// - **Drawing.** Tiles draw as a tile map's do, a baked sheet's too, only the chunks the view
///   sees, seen straight down: ground, then what stands, nearest last, row by row across the
///   chunks.
/// - **Levels.** Where `cliffs` or `ramps` draw, a tile on the generator's level `L` draws `L`
///   tiles up, with its ground, ramp and objects, as the `oblique` look sees a metre of height.
///   `cliffs` step up between levels, each standing on the level below. A terrace in front hides
///   the feet of what stands behind it. A [`Stands`] sprite draws among what stands, raised to its
///   ground. [`tile_seen`](Self::tile_seen) finds the tile drawn at a point.
/// - **Floors.** `floors` lay ground over its tiles: a tile's floor draws as its ground, under
///   its object, in place of the ground its character has. So a wall or a bed stands on any
///   floor without a character for each pair. Drawing and roofs read floors; collision and paths
///   don't.
/// - **Roofs.** `roofs` draw over the characters they name, as a mountain over its caves, until a
///   [`Peeks`] sprite stands under them ([`Roof`]). With a [`PathGrid`](crate::PathGrid),
///   `room_roof` draws over its rooms, raised over their walls with eaves ([`RoomRoof`]).
/// - **Doors.** `open_doors` draw doors open while walkers pass ([`OpenDoor`]).
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct TileWorld {
    /// The sheet the tiles are cells of. `None` is the engine's white texture, so each tile is a
    /// square of its tint.
    pub sheet: Option<Texture>,
    /// Cells across the sheet, edge to edge. A baked sheet's description lays its cells out
    /// instead.
    #[reflect(min = 1, default = 1)]
    pub columns: u32,
    /// Cells down the sheet, unless it's a baked sheet.
    #[reflect(min = 1, default = 1)]
    pub rows: u32,
    /// What each character draws, and which are solid, as a tile map's legend says.
    pub legend: TileLegend,
    /// Linear RGBA multiplying every tile's colors. White by default.
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
    /// How the sheet is sampled: [`Sampler::NearestClamp`] by default, for pixel art.
    #[reflect(default = Sampler::NearestClamp)]
    pub sampler: Sampler,
    /// The groups its solid tiles are in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX)]
    pub membership: u32,
    /// The groups whose colliders its solid tiles meet, a bit for each: all by default.
    #[reflect(default = u32::MAX)]
    pub filter: u32,
    /// The most chunks the world's [`TileChunks`] keeps made for it, 1 KB each: past it, the chunk
    /// least lately needed is dropped.
    #[reflect(min = 1, default = 4096)]
    pub most: u32,
    /// How cliffs draw between levels, as ground does: on the dual grid, a piece at each corner
    /// for each step up between the tiles round it, its corners those of the higher tiles. Its
    /// `symbol` is unused. `None` draws none.
    pub cliffs: Option<Tile>,
    /// How ramps draw: standing on their tiles, under objects, 4 cells a look, by the side they
    /// climb to: up, right, down and left. Its `symbol` and `joins` are unused. `None` draws
    /// none.
    pub ramps: Option<Tile>,
    /// How much darker each level below the generator's highest draws, from 0 for alike to 1:
    /// at 0.1, ground two levels down draws at 0.8. Its shade blends between the middles of
    /// tiles, so it lifts what's higher without an edge of its own. Only where `cliffs` or `ramps`
    /// draw.
    #[reflect(min = 0.0, max = 1.0, default = 0.0)]
    pub level_shade: f32,
    /// Roofs over some of its characters, each drawn as another until a [`Peeks`] sprite stands
    /// under it. The first that roofs a character counts.
    pub roofs: Vec<Roof>,
    /// The roof over the rooms of its entity's [`PathGrid`](crate::PathGrid), if any. `None`, or a
    /// world without a path grid, roofs no rooms.
    pub room_roof: Option<RoomRoof>,
    /// How its doors draw while walkers pass. The first that names a character counts.
    pub open_doors: Vec<OpenDoor>,
    /// The tiles changed from the generator's, by chunk.
    pub edits: TileEdits,
    /// The floors laid over its tiles, by chunk: each a ground character of the legend. A tile
    /// without one has none.
    pub floors: TileEdits,
}

impl Default for TileWorld {
    fn default() -> Self {
        Self {
            sheet: None,
            columns: 1,
            rows: 1,
            legend: TileLegend::default(),
            color: Vec4::ONE,
            sampler: Sampler::NearestClamp,
            membership: u32::MAX,
            filter: u32::MAX,
            most: 4096,
            cliffs: None,
            ramps: None,
            level_shade: 0.0,
            roofs: Vec::new(),
            room_roof: None,
            open_doors: Vec::new(),
            edits: TileEdits::default(),
            floors: TileEdits::default(),
        }
    }
}

impl Component for TileWorld {
    fn heap_bytes(&self) -> usize {
        self.edits.heap_bytes() + self.floors.heap_bytes()
    }

    /// The chunks [`TileChunks`] keeps made for it at most, a byte a tile.
    fn made_bytes(&self, _world: &World) -> u64 {
        u64::from(self.most) * AREA as u64
    }

    fn makes() -> bool {
        true
    }
}

impl Writable for TileWorld {}

/// Draws its entity's [`Sprite`](crate::Sprite) standing on its parent's [`TileWorld`]: raised to
/// the level under it, and ordered among the world's cliffs and objects, nearest last.
///
/// - **Raised.** It draws as many tiles up as the level of the tile under its origin, or on a ramp,
///   rising across the ramp toward the side it climbs. Only where the world's `cliffs` or `ramps`
///   draw.
/// - **Ordered.** It draws after the ramp and objects of its tile's row, and before what's nearer,
///   so a terrace in front hides its feet. Of several on a row, the nearest draws last.
/// - **Drawing only.** Transforms, physics, hashes and snapshots are as without it. Picks find it
///   where it draws.
/// - **Baked cells.** A sprite of a baked sheet's cell stands by the sheet's pivot, its cell's
///   size in tiles, and is lit by the sheet's maps unless it names its own. So a building baked
///   round its front left tile's middle stands on the tile its origin is in.
/// - **Plain sprites.** It draws as its sprite and tint say: a [`Billboard`](crate::Billboard),
///   [`Parallax`](crate::Parallax) or motor's juice doesn't move it. An entity with it whose parent
///   isn't a tile world doesn't draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct Stands;

/// A roof over some of a [`TileWorld`]'s characters: a building's over its floors and walls, or a
/// mountain's over its caves.
///
/// - **Drawn.** A tile of a character in `over`, or with a floor of one, draws as `symbol`'s tile
///   does, ground or object, without its floor. So a roofed cave draws as the mountain round it,
///   and a roofed house as its roof, walls standing on its floor included. Characters past ASCII
///   aren't roofed.
/// - **Lifted.** Where a [`Peeks`] sprite stands on a roofed tile that isn't solid, the roofed
///   tiles joined to it by sides through others that aren't solid draw as themselves, and so do
///   the solid roofed tiles beside them or at their corners: the cave or room it's in, and its
///   walls. Up to 4096 tiles a viewer.
/// - **What stands under it** ([`Stands`]) doesn't draw while it's roofed.
/// - **Drawing only.** Collision, paths, the hash and snapshot files are as without it.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct Roof {
    /// The characters it roofs.
    pub over: String,
    /// The character whose tile it draws as.
    pub symbol: String,
}

impl Roof {
    /// A roof over the characters of `over`, drawn as `symbol`'s tile.
    pub fn new(over: &str, symbol: char) -> Self {
        Self {
            over: over.into(),
            symbol: symbol.into(),
        }
    }
}

/// A roof over the rooms of a [`TileWorld`]'s [`PathGrid`](crate::PathGrid), raised over their
/// walls, with eaves.
///
/// - **Over.** Each room ([`World::room_at`](crate::WorldColony::room_at)), the blocked tiles and
///   doors beside its tiles or at their corners, as its walls, and the tiles up to `eaves` beyond
///   those. Rooms follow the tiles, so a room built is roofed, and one opened isn't. Only walls and
///   doors bound a roof's room: a solid [`Footprint`](crate::Footprint) in it, as a bed, is under
///   the roof as the room's tiles are.
/// - **Drawn.** As `symbol`'s tile, a ground drawn on the dual grid, `height` tiles up, as
///   `oblique` sees a metre of height. What's under it draws as itself, and the roof over it: its
///   pieces between two rows draw after what stands on the nearer row. So at a `height` past
///   `eaves`, the faces of its front walls show below its eaves.
/// - **Lifted.** A [`Peeks`] sprite in a room lifts that room's roof, its walls' and its eaves'.
///   One on a door lifts the roofs of the rooms beside it.
/// - **What stands under it** ([`Stands`]) on a room's tile or its walls doesn't draw while it's
///   roofed. What stands on a door or under the eaves does.
/// - **Drawing only.** Collision, paths, the hash and snapshot files are as without it.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct RoomRoof {
    /// The character whose tile it draws as: a ground's.
    pub symbol: String,
    /// How many tiles up it draws.
    #[reflect(min = 0.0, default = 2.0)]
    pub height: f32,
    /// How many tiles it reaches beyond the walls.
    #[reflect(max = 4, default = 1)]
    pub eaves: u32,
}

impl Default for RoomRoof {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            height: 2.0,
            eaves: 1,
        }
    }
}

impl RoomRoof {
    /// A roof over rooms drawn as `symbol`'s tile, 2 tiles up, with eaves a tile beyond the walls.
    pub fn new(symbol: char) -> Self {
        Self {
            symbol: symbol.into(),
            ..Self::default()
        }
    }
}

/// How some of a [`TileWorld`]'s doors draw open: a tile of a character in `over` draws as
/// `symbol`'s tile while a walker passes.
///
/// - **Passing.** A [`Walker`](crate::Walker) of the world's [`PathGrid`](crate::PathGrid) passes
///   a door it stands on or steps onto ([`World::doors_passed`](crate::WorldColony::doors_passed)),
///   and so does a [`Stands`] sprite standing on it. So a door opens a step ahead of a walker and
///   shuts once it has stepped off.
/// - **Drawing only.** Paths walk doors open or shut, and collision, the hash and snapshot files
///   are as without it. A walker's tile and step are state, so every peer draws a door alike.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct OpenDoor {
    /// The door characters it opens.
    pub over: String,
    /// The character whose tile an open door draws as.
    pub symbol: String,
}

impl OpenDoor {
    /// Doors of the characters of `over`, drawn open as `symbol`'s tile.
    pub fn new(over: &str, symbol: char) -> Self {
        Self {
            over: over.into(),
            symbol: symbol.into(),
        }
    }
}

/// Lifts the roofs of its parent's [`TileWorld`] over where its [`Stands`] sprite stands: the cave
/// or room it's in draws as itself.
///
/// Drawing only, as [`Stands`]. Each viewer lifts the roof over its own place: a [`Roof`]'s over
/// the roofed tiles joined to its own, and a [`RoomRoof`] over its room.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct Peeks;

/// The chunk of the tile at `column` of `row`, and the tile's place in it: its row in the chunk
/// times 32, plus its column in the chunk. `None` past `i32`'s chunks.
pub fn chunk_of([column, row]: [i64; 2]) -> Option<(ChunkKey, u16)> {
    let side = i64::from(SIDE);
    let key = [column.div_euclid(side), row.div_euclid(side)];
    let key = [i32::try_from(key[0]).ok()?, i32::try_from(key[1]).ok()?];
    let place = row.rem_euclid(side) * side + column.rem_euclid(side);
    Some((key, place as u16))
}

/// The column and row of chunk `key`'s top left tile.
pub fn chunk_corner([x, y]: ChunkKey) -> [i64; 2] {
    [i64::from(x), i64::from(y)].map(|at| at * i64::from(SIDE))
}

/// What makes `generator`'s tiles in a world, if there's a generator.
pub fn maker(generator: Option<Generator<'_>>) -> Option<Maker> {
    generator.map(Generator::world_maker)
}

/// The digest of what `generator` makes, which made chunks are kept by: 0 for none.
pub(crate) fn made_by(generator: Option<Generator<'_>>) -> u64 {
    generator.map_or(0, Generator::digest)
}

/// The character `maker` makes at `at`: a space without one.
fn made_at(maker: Option<&Maker>, [column, row]: [i64; 2]) -> char {
    maker.map_or(' ', |maker| maker.symbol_at(column, row))
}

impl TileWorld {
    /// The column and row of the tile holding `point`, in the entity's space. A point on an edge
    /// between tiles is in the tile right of it or below it. `None` past 2^53 tiles, or for a NaN.
    pub fn tile_at(point: DVec2) -> Option<[i64; 2]> {
        const FAR: f64 = 9_007_199_254_740_992.0;
        let [column, row] = [point.x.floor(), (-point.y).floor()];
        let fits = |at: f64| (-FAR..FAR).contains(&at);
        (fits(column) && fits(row)).then_some([column as i64, row as i64])
    }

    /// The column and row of the tile drawn at `point`, in the entity's space, as levels raise
    /// them: the nearest whose ground or cliff covers it. As [`tile_at`](Self::tile_at) where
    /// `cliffs` and `ramps` are `None`, because levels don't draw.
    ///
    /// A tile on level `L` draws `L` tiles up, its cliff's face below it, so the tile drawn is
    /// the first of the tiles `L` rows down from `point`'s, from the highest level down, that
    /// reaches level `L`. A ramp counts as its tile's level. `None` where `tile_at` is.
    pub fn tile_seen<'g>(
        &self,
        generator: Option<impl Into<Generator<'g>>>,
        point: DVec2,
    ) -> Option<[i64; 2]> {
        let [column, row] = Self::tile_at(point)?;
        let levels = self.cliffs.is_some() || self.ramps.is_some();
        let Some(maker) = maker(generator.map(Into::into)).filter(|_| levels) else {
            return Some([column, row]);
        };
        let reaches = |up: u8| {
            let row = row + i64::from(up);
            (maker.level_of(maker.byte_at(column, row)) >= up).then_some([column, row])
        };
        (0..=maker.levels()).rev().find_map(reaches)
    }

    /// The middle of the tile at `column` of `row`, in the entity's space.
    pub fn middle([column, row]: [i64; 2]) -> DVec2 {
        DVec2::new(column as f64 + 0.5, -(row as f64) - 0.5)
    }

    /// The character at `at`, a column and row: its edit, else what `generator` makes there.
    pub fn tile<'g>(&self, generator: Option<impl Into<Generator<'g>>>, at: [i64; 2]) -> char {
        let edited = chunk_of(at).and_then(|(key, place)| self.edits.get(key, place));
        edited.unwrap_or_else(|| made_at(maker(generator.map(Into::into)).as_ref(), at))
    }

    /// [`tile`](Self::tile), the tiles made by `maker`.
    pub(crate) fn tile_made(&self, maker: Option<&Maker>, at: [i64; 2]) -> char {
        let edited = chunk_of(at).and_then(|(key, place)| self.edits.get(key, place));
        edited.unwrap_or_else(|| made_at(maker, at))
    }

    /// The level of the ground at `at`, a column and row, and its slope, as `generator` makes
    /// them: level 0 and flat without one. Edits change neither.
    pub fn level<'g>(
        &self,
        generator: Option<impl Into<Generator<'g>>>,
        at: [i64; 2],
    ) -> (u8, Slope) {
        Self::level_made(maker(generator.map(Into::into)).as_ref(), at)
    }

    /// [`level`](Self::level), the ground made by `maker`.
    pub(crate) fn level_made(maker: Option<&Maker>, at: [i64; 2]) -> (u8, Slope) {
        match maker {
            Some(maker) => {
                let byte = maker.byte_at(at[0], at[1]);
                (maker.level_of(byte), maker.slope_of(byte))
            }
            None => (0, Slope::Flat),
        }
    }

    /// Puts `symbol` at `at`, a column and row, and returns whether that changed the tile.
    ///
    /// A tile set to what `generator` makes there is no longer an edit. A tile past `i32`'s chunks
    /// isn't set.
    pub fn set<'g>(
        &mut self,
        generator: Option<impl Into<Generator<'g>>>,
        at: [i64; 2],
        symbol: char,
    ) -> bool {
        self.set_made(maker(generator.map(Into::into)).as_ref(), at, symbol)
    }

    /// [`set`](Self::set), the tiles made by `maker`.
    #[doc(hidden)]
    pub fn set_made(&mut self, maker: Option<&Maker>, at: [i64; 2], symbol: char) -> bool {
        let Some((key, place)) = chunk_of(at) else {
            return false;
        };
        let made = made_at(maker, at);
        let now = self.edits.get(key, place).unwrap_or(made);
        if now == symbol {
            return false;
        }
        self.edits
            .set(key, place, (symbol != made).then_some(symbol))
    }

    /// The floor laid at `at`, a column and row, if any.
    pub fn floor(&self, at: [i64; 2]) -> Option<char> {
        let (key, place) = chunk_of(at)?;
        self.floors.get(key, place)
    }

    /// Lays the floor `symbol` at `at`, a column and row, or takes it up for `None`, and returns
    /// whether that changed the tile.
    ///
    /// A floor of a space is none. A tile past `i32`'s chunks isn't set.
    pub fn set_floor(&mut self, at: [i64; 2], symbol: Option<char>) -> bool {
        let Some((key, place)) = chunk_of(at) else {
            return false;
        };
        self.floors
            .set(key, place, symbol.filter(|&symbol| symbol != ' '))
    }

    /// A lookup of this world's legend.
    #[doc(hidden)]
    pub fn lookup(&self) -> Lookup<'_> {
        self.legend.lookup()
    }

    /// Whether `symbol` is solid, as the legend's first tile for it says.
    pub fn is_solid(&self, symbol: char) -> bool {
        self.lookup().solid(symbol)
    }

    /// Puts `with` in place of each solid tile whose middle is within `radius` of `at`, in the
    /// entity's space, and returns how many it replaced.
    ///
    /// It's [`TileMap::carve`](crate::TileMap::carve) without the map's edges. A radius past 256
    /// tiles carves 256. A point or radius that isn't finite, or a radius below 0, carves nothing.
    ///
    /// Determinism: `f64` arithmetic only, so every platform carves the same tiles.
    pub fn carve<'g>(
        &mut self,
        generator: Option<impl Into<Generator<'g>>>,
        at: DVec2,
        radius: f64,
        with: char,
    ) -> u32 {
        self.carve_made(maker(generator.map(Into::into)).as_ref(), at, radius, with)
    }

    /// [`carve`](Self::carve), the tiles made by `maker`.
    pub(crate) fn carve_made(
        &mut self,
        maker: Option<&Maker>,
        at: DVec2,
        radius: f64,
        with: char,
    ) -> u32 {
        if !(at.is_finite() && radius.is_finite() && radius >= 0.0) {
            return 0;
        }
        let radius = radius.min(MOST_CARVED);
        let (Some(least), Some(most)) = (
            Self::tile_at(at + DVec2::new(-radius, radius)),
            Self::tile_at(at + DVec2::new(radius, -radius)),
        ) else {
            return 0;
        };
        let lookup = self.legend.lookup();
        let reach = radius * radius;
        let mut carved = 0;
        for column in least[0]..=most[0] {
            let profile = maker.map(|maker| maker.profile(column));
            for row in least[1]..=most[1] {
                let middle = Self::middle([column, row]) - at;
                if middle.x * middle.x + middle.y * middle.y > reach {
                    continue;
                }
                let Some((key, place)) = chunk_of([column, row]) else {
                    continue;
                };
                let made = match (maker, profile) {
                    (Some(maker), Some(profile)) => maker.symbol_in(column, row, profile),
                    _ => ' ',
                };
                let now = self.edits.get(key, place).unwrap_or(made);
                if lookup.solid(now) && now != with {
                    self.edits.set(key, place, (with != made).then_some(with));
                    carved += 1;
                }
            }
        }
        carved
    }
}

/// The tile world of lowest entity ID, if any, and `at` in its local space.
#[doc(hidden)]
pub fn lowest_local(world: &World, at: DVec2) -> Option<(Entity, DVec2)> {
    world.component::<TileWorld>()?;
    let mut found: Option<(EntityId, Entity, DVec2)> = None;
    for (entity, _) in world.query::<(Entity, &TileWorld)>() {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let local = (placed.matrix.inverse())
            .transform_point3(at.extend(0.0))
            .truncate();
        if TileWorld::tile_at(local).is_none() {
            continue;
        }
        let id = world.id(entity).expect("alive");
        if found.is_none_or(|(lowest, ..)| id < lowest) {
            found = Some((id, entity, local));
        }
    }
    found.map(|(_, entity, local)| (entity, local))
}

/// The tile world of lowest entity ID with the tile holding `at`, in the world, if any: its ID,
/// entity and the tile's column and row. Every tile world reaches every point.
pub(crate) fn lowest_at(world: &World, at: DVec2) -> Option<(EntityId, Entity, [i64; 2])> {
    let (entity, local) = lowest_local(world, at)?;
    let tile = TileWorld::tile_at(local)?;
    Some((world.id(entity).expect("alive"), entity, tile))
}

/// The words a call digests as it makes the maker of `entity`'s generator, if it has one
/// ([`Generator::digested`]). It reads lengths alone: a script's call pays for the digest so
/// first.
#[doc(hidden)]
pub fn digested_of(world: &World, entity: Entity) -> u64 {
    Generator::of(world, entity).map_or(0, Generator::digested)
}

/// The character at `tile` of `entity`'s tile world, as it is now.
pub(crate) fn tile_of(world: &World, entity: Entity, tile: [i64; 2]) -> char {
    let tiles = world.get::<TileWorld>(entity).expect("a tile world");
    tiles.tile(Generator::of(world, entity), tile)
}

/// Puts `symbol` at `tile` of `entity`'s tile world, and returns whether that changed it.
pub(crate) fn set_tile_of(world: &mut World, entity: Entity, tile: [i64; 2], symbol: char) -> bool {
    let maker = maker(Generator::of(world, entity));
    let tiles = world.get_mut::<TileWorld>(entity).expect("a tile world");
    tiles.set_made(maker.as_ref(), tile, symbol)
}

/// The most bytes [`set_tile_of`] adds to the world's measure: an edit where `tile` holds none
/// ([`TileEdits::set_bytes`]). A set where it holds one replaces it, or takes it away.
pub(crate) fn set_tile_bytes(world: &World, entity: Entity, tile: [i64; 2]) -> u64 {
    let edits = &world.get::<TileWorld>(entity).expect("a tile world").edits;
    chunk_of(tile).map_or(0, |(key, place)| edits.set_bytes(key, place))
}

/// The floor laid at `at`, in the world, on the tile world of lowest entity ID: `None` where none
/// is laid or there's no tile world. It reads floors as they are now.
pub fn world_floor(world: &World, at: DVec2) -> Option<char> {
    let (_, entity, tile) = lowest_at(world, at)?;
    world.get::<TileWorld>(entity)?.floor(tile)
}

/// Lays `symbol` at `at`, in the world, on the tile world [`world_floor`] reads, or takes up its
/// floor for `None`, and returns whether that changed it. See [`TileWorld::set_floor`].
pub fn set_world_floor(world: &mut World, at: DVec2, symbol: Option<char>) -> bool {
    let Some((_, entity, tile)) = lowest_at(world, at) else {
        return false;
    };
    let tiles = world.get_mut::<TileWorld>(entity).expect("found");
    tiles.set_floor(tile, symbol)
}

/// The most bytes [`set_world_floor`] adds to the world's measure: a floor laid where none is
/// (`TileEdits::set_bytes`). None for a floor taken up, by `None` or a space, or laid over
/// another.
pub fn set_world_floor_bytes(world: &World, at: DVec2, symbol: Option<char>) -> u64 {
    if symbol.is_none_or(|symbol| symbol == ' ') {
        return 0;
    }
    let Some((_, entity, tile)) = lowest_at(world, at) else {
        return 0;
    };
    let floors = &world.get::<TileWorld>(entity).expect("found").floors;
    chunk_of(tile).map_or(0, |(key, place)| floors.set_bytes(key, place))
}

/// The most bytes [`carve_worlds`] within `radius` adds to the world's measure: each tile world's
/// tiles in reach as a carve reaches them, and their chunks.
pub(crate) fn carve_bound(world: &World, radius: f64) -> u64 {
    if world.component::<TileWorld>().is_none() {
        return 0;
    }
    let mut bound = 0u64;
    for (entity, _) in world.query::<(Entity, &TileWorld)>() {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let placed = placed.matrix;
        let radius = radius / placed.matrix3.x_axis.length();
        if !(radius.is_finite() && radius >= 0.0) {
            continue;
        }
        // `carve_made`'s square of tiles, at most `2 r + 2` a side, and the chunks it reaches.
        let side = 2.0 * radius.min(MOST_CARVED) + 2.0;
        let chunks = side / f64::from(SIDE) + 2.0;
        let tiles = (side * side) as u64 * TILE_BYTES;
        bound = bound.saturating_add(tiles + (chunks * chunks) as u64 * CHUNK_BYTES);
    }
    bound
}

/// The tiles `carve_worlds` within `radius` looks at, the entries of legends it reads, and the
/// words of generators it digests.
///
/// They're each tile world's square of tiles in reach, at most `2 r + 2` a side, as `carve_bound` counts it; its legend's lookup
/// (`lookup_entries`), and all of the legend for each tile,
/// more than a lookup of a character past ASCII compares; and every tile world's generator's digest, as it makes its
/// maker (`digested_of`).
///
/// It walks every tile world, each placed in the world: a caller pays for that first.
pub fn carve_tiles_looked(world: &World, radius: f64) -> (u64, u64, u64) {
    if world.component::<TileWorld>().is_none() {
        return (0, 0, 0);
    }
    let (mut looked, mut entries, mut digested) = (0u64, 0u64, 0u64);
    for (entity, tiles) in world.query::<(Entity, &TileWorld)>() {
        digested = digested.saturating_add(digested_of(world, entity));
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let radius = radius / placed.matrix.matrix3.x_axis.length();
        if !(radius.is_finite() && radius >= 0.0) {
            continue;
        }
        let side = 2.0 * radius.min(MOST_CARVED) + 2.0;
        let square = (side * side) as u64;
        let legend = tiles.legend.len();
        let read = crate::tile_map::lookup_entries(legend);
        looked = looked.saturating_add(square);
        entries =
            (entries.saturating_add(read)).saturating_add(square.saturating_mul(legend as u64));
    }
    (looked, entries, digested)
}

/// Carves every tile world at `at`, in the world, as [`carve_tiles`](crate::carve_tiles) says,
/// and returns how many tiles it replaced.
pub(crate) fn carve_worlds(world: &mut World, at: DVec2, radius: f64, with: char) -> u32 {
    if world.component::<TileWorld>().is_none() {
        return 0;
    }
    let worlds: Vec<Entity> = (world.query::<(Entity, &TileWorld)>())
        .map(|(entity, _)| entity)
        .collect();
    let mut carved = 0;
    for entity in worlds {
        let placed = world.global_transform(entity).expect("alive").matrix;
        let scale = placed.matrix3.x_axis.length();
        let local = placed.inverse().transform_point3(at.extend(0.0)).truncate();
        let maker = maker(Generator::of(world, entity));
        let tiles = world.get_mut::<TileWorld>(entity).expect("queried");
        carved += tiles.carve_made(maker.as_ref(), local, radius / scale, with);
    }
    carved
}
