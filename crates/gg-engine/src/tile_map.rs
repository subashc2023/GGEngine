//! Tile maps: grids of a sheet's cells, written as text, whose solid tiles collide in 2D physics.

use gg_core::math::{Mat4, UVec2, Vec2, Vec3, Vec4};
use gg_renderer::{Sampler, Sprite, Texture};

use crate::{Component, Entity, EntityId, Reflect, World};

/// A grid of tiles, each a cell of a sheet, drawn as sprites a unit square each.
///
/// The map is text: `tiles` holds a string per row, top row first, and a character per tile. The
/// `legend` says what each character draws and whether it's solid. A space, and a character the
/// legend lacks, is no tile. So an agent or a person edits a room by editing its rows.
///
/// - **Placement.** Column `c` of row `r` covers x from `c` to `c + 1` and y from `-r - 1` to
///   `-r`, in the entity's space. So the map's top left is at its entity's origin, and rows go
///   down. [`TileMap::tile_at`] and [`TileMap::middle`] convert.
/// - **Drawing.** Tiles draw before the entity's z's sprites, in row order, then column order. The
///   entity's [`Tint`](crate::Tint) and `color` multiply each tile's sheet colors.
/// - **Collision.** On an entity with a [`RigidBody2D`](crate::RigidBody2D), the solid tiles
///   collide as one collider of boxes, each a run of solid tiles merged into a rectangle. It's in
///   the groups `membership` says and meets those `filter` says, like a
///   [`BoxCollider2D`](crate::BoxCollider2D). A map changed while the game runs is taken in at
///   the next step.
/// - **Variants and frames.** A [`Tile`] of several `variants` picks one by its column and row, so
///   a floor looks worn without a character per look. One of several `frames` plays them at
///   `rate` a second, as drawn, like a torch's flame. Neither reaches the world or its hash.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct TileMap {
    /// The sheet the tiles are cells of. `None` is the engine's white texture, so each tile is a
    /// square of its tint.
    pub sheet: Option<Texture>,
    /// Cells across the sheet, edge to edge, like a [`Flipbook`](crate::Flipbook)'s.
    #[reflect(min = 1, default = 1)]
    pub columns: u32,
    /// Cells down the sheet.
    #[reflect(min = 1, default = 1)]
    pub rows: u32,
    /// The map: a string per row, top row first, a character per tile.
    pub tiles: Vec<String>,
    /// What each character draws. Of two entries for one character, the first counts.
    pub legend: Vec<Tile>,
    /// Linear RGBA multiplying every tile's colors. White by default.
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
    /// How the sheet is sampled: [`Sampler::NearestClamp`] by default, for pixel art.
    #[reflect(default = Sampler::NearestClamp)]
    pub sampler: Sampler,
    /// The groups its solid tiles are in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders its solid tiles meet, a bit for each: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
}

impl Default for TileMap {
    fn default() -> Self {
        Self {
            sheet: None,
            columns: 1,
            rows: 1,
            tiles: Vec::new(),
            legend: Vec::new(),
            color: Vec4::ONE,
            sampler: Sampler::NearestClamp,
            membership: u32::MAX,
            filter: u32::MAX,
        }
    }
}

/// What a [`TileMap`]'s character draws, and whether it collides.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Tile {
    /// The character, one of the map's. A string of another length matches no tile.
    pub symbol: String,
    /// The sheet's cell it draws, counted row by row from the top left. Past the sheet's last
    /// cell, it draws the last.
    pub cell: u32,
    /// Looks to pick from: `cell` and the cells after it. Each tile's column and row pick one, the
    /// same each frame.
    #[reflect(min = 1, default = 1)]
    pub variants: u32,
    /// Frames to play, each `variants` cells after the last.
    #[reflect(min = 1, default = 1)]
    pub frames: u32,
    /// Frames a second. At 0 it shows its first frame.
    #[reflect(min = 0.0, default = 4.0)]
    pub rate: f32,
    /// Whether it collides, as a wall does.
    pub solid: bool,
}

impl Default for Tile {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            cell: 0,
            variants: 1,
            frames: 1,
            rate: 4.0,
            solid: false,
        }
    }
}

impl Tile {
    /// A tile of `symbol` drawing `cell`, neither solid nor varied.
    pub fn new(symbol: char, cell: u32) -> Self {
        Self {
            symbol: symbol.into(),
            cell,
            ..Self::default()
        }
    }

    /// This tile, solid.
    #[must_use]
    pub fn solid(self) -> Self {
        Self {
            solid: true,
            ..self
        }
    }

    /// Whether it's the tile of `symbol`.
    fn is(&self, symbol: char) -> bool {
        let mut chars = self.symbol.chars();
        chars.next() == Some(symbol) && chars.next().is_none()
    }

    /// The cell it shows at column `column` of row `row`, `seconds` into the run.
    pub(crate) fn cell_at(&self, column: u32, row: u32, seconds: f64) -> u32 {
        let variants = self.variants.max(1);
        let variant = match variants {
            1 => 0,
            _ => (spread(column, row) % u64::from(variants)) as u32,
        };
        let frames = self.frames.max(1);
        let frame = if frames > 1 && self.rate > 0.0 && self.rate.is_finite() {
            // A saturating cast: a run long enough to overflow shows a frame still.
            ((seconds * f64::from(self.rate)) as u64 % u64::from(frames)) as u32
        } else {
            0
        };
        (self.cell)
            .saturating_add(variant)
            .saturating_add(frame.saturating_mul(variants))
    }
}

/// Mixes a column and row into bits that look random, so neighbours pick unrelated variants.
fn spread(column: u32, row: u32) -> u64 {
    // splitmix64's finalizer.
    let mut x = (u64::from(column) << 32 | u64::from(row)).wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// Columns and rows of a map, each from the first up to the last, left out. The rest of the map is
/// outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) columns: [u32; 2],
    pub(crate) rows: [u32; 2],
}

impl Window {
    /// The whole map, however large.
    pub(crate) const ALL: Self = Self {
        columns: [0, u32::MAX],
        rows: [0, u32::MAX],
    };

    /// Whether it holds the tile at `column` of `row`.
    pub(crate) fn holds(&self, column: u32, row: u32) -> bool {
        (self.columns[0]..self.columns[1]).contains(&column)
            && (self.rows[0]..self.rows[1]).contains(&row)
    }

    /// The tiles of the map whose top left is at its space's origin that cover the space's
    /// rectangle from `least` to `most`, and `margin` tiles more each way. `None` where no tile
    /// does.
    pub(crate) fn covering(least: Vec2, most: Vec2, margin: u32) -> Option<Self> {
        // Saturating casts: a rectangle past the map's edges clamps to them.
        let margin = margin as f32;
        let [left, right] = [least.x.floor() - margin, most.x.ceil() + margin];
        let [top, bottom] = [(-most.y).floor() - margin, (-least.y).ceil() + margin];
        let cast = |x: f32| if x > 0.0 { x as u32 } else { 0 };
        let window = Self {
            columns: [cast(left), cast(right)],
            rows: [cast(top), cast(bottom)],
        };
        let empty = window.columns[0] >= window.columns[1] || window.rows[0] >= window.rows[1];
        (!empty && [left, right, top, bottom].iter().all(|x| !x.is_nan())).then_some(window)
    }
}

/// What each character of a legend is: the index of its tile, the legend's first for it.
///
/// It finds an ASCII character's tile in a table, and any other's by going through the legend.
#[derive(Clone, Copy)]
pub(crate) struct Lookup<'m> {
    ascii: [u16; 128],
    legend: &'m [Tile],
}

impl<'m> Lookup<'m> {
    /// No tile, in `ascii`.
    const NONE: u16 = u16::MAX;

    pub(crate) fn new(legend: &'m [Tile]) -> Self {
        let mut ascii = [Self::NONE; 128];
        // Last to first, so the first for a character counts.
        for (index, tile) in legend.iter().enumerate().rev() {
            let mut chars = tile.symbol.chars();
            if let (Some(symbol), None) = (chars.next(), chars.next())
                && symbol.is_ascii()
                && index < usize::from(Self::NONE)
            {
                ascii[symbol as usize] = index as u16;
            }
        }
        Self { ascii, legend }
    }

    /// The index of `symbol`'s tile in the legend.
    pub(crate) fn index(&self, symbol: char) -> Option<usize> {
        match symbol.is_ascii() && self.legend.len() < usize::from(Self::NONE) {
            true => {
                let index = self.ascii[symbol as usize];
                (index != Self::NONE).then_some(usize::from(index))
            }
            false => self.legend.iter().position(|tile| tile.is(symbol)),
        }
    }

    /// `symbol`'s tile.
    pub(crate) fn tile(&self, symbol: char) -> Option<&'m Tile> {
        self.index(symbol).map(|index| &self.legend[index])
    }

    /// Whether `symbol`'s tile is solid.
    pub(crate) fn solid(&self, symbol: char) -> bool {
        self.tile(symbol).is_some_and(|tile| tile.solid)
    }
}

/// The characters of `text` from column `from` up to column `to`, as many as it has.
///
/// A row that is ASCII as far as `to` is read by its bytes, without counting its characters.
pub(crate) fn row_chars(text: &str, from: u32, to: u32) -> RowChars<'_> {
    let end = (to as usize).min(text.len());
    let bytes = &text.as_bytes()[..end];
    if bytes.is_ascii() {
        return RowChars::Ascii(bytes[(from as usize).min(end)..].iter());
    }
    let count = to.saturating_sub(from) as usize;
    RowChars::Other(text.chars().skip(from as usize).take(count))
}

/// [`row_chars`]' iterator.
pub(crate) enum RowChars<'t> {
    Ascii(std::slice::Iter<'t, u8>),
    Other(std::iter::Take<std::iter::Skip<std::str::Chars<'t>>>),
}

impl Iterator for RowChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        match self {
            Self::Ascii(bytes) => bytes.next().map(|&byte| char::from(byte)),
            Self::Other(chars) => chars.next(),
        }
    }
}

impl TileMap {
    /// The tile of `symbol`, the legend's first for it.
    pub fn tile(&self, symbol: char) -> Option<&Tile> {
        self.legend.iter().find(|tile| tile.is(symbol))
    }

    /// The character at `column` of `row`, if the map has one there.
    pub fn symbol(&self, column: u32, row: u32) -> Option<char> {
        let row = self.tiles.get(row as usize)?;
        row_chars(row, column, column.saturating_add(1)).next()
    }

    /// Puts `symbol` at `column` of `row`, and returns whether that changed the map.
    ///
    /// A row shorter than `column` is filled out with spaces, up to the map's widest row. A place
    /// past that, or below the last row, isn't set.
    pub fn set(&mut self, column: u32, row: u32, symbol: char) -> bool {
        let Some(text) = self.tiles.get(row as usize) else {
            return false;
        };
        let at = column as usize;
        let found = match text.as_bytes().get(..=at).is_some_and(<[u8]>::is_ascii) {
            true => Some((at, char::from(text.as_bytes()[at]))),
            false => text.char_indices().nth(at),
        };
        let mut encoded = [0; 4];
        let with = &*symbol.encode_utf8(&mut encoded);
        match found {
            Some((_, was)) if was == symbol => false,
            Some((start, was)) => {
                self.tiles[row as usize].replace_range(start..start + was.len_utf8(), with);
                true
            }
            // Past its row's end is a space already.
            None if symbol == ' ' => false,
            None => {
                let width = self.tiles.iter().map(|text| text.chars().count()).max();
                if at >= width.unwrap_or(0) {
                    return false;
                }
                let text = &mut self.tiles[row as usize];
                let count = text.chars().count();
                text.extend(std::iter::repeat_n(' ', at - count));
                text.push_str(with);
                true
            }
        }
    }

    /// The column and row of the tile holding `point`, in the entity's space, if it's on the map's
    /// grid: right of its left edge and below its top. A point on an edge between tiles is in the
    /// tile right of it or below it.
    pub fn tile_at(point: Vec2) -> Option<UVec2> {
        let (column, row) = (point.x.floor(), (-point.y).floor());
        let fits = |x: f32| (0.0..=u32::MAX as f32).contains(&x);
        (fits(column) && fits(row)).then(|| UVec2::new(column as u32, row as u32))
    }

    /// The middle of the tile at `column` of `row`, in the entity's space.
    pub fn middle(column: u32, row: u32) -> Vec2 {
        Vec2::new(column as f32 + 0.5, -(row as f32) - 0.5)
    }

    /// Whether the tile at `column` of `row` is solid. A place without a tile isn't.
    pub fn is_solid(&self, column: u32, row: u32) -> bool {
        let symbol = self.symbol(column, row);
        symbol
            .and_then(|symbol| self.tile(symbol))
            .is_some_and(|tile| tile.solid)
    }

    /// The rows of `window` the map has, each with its index.
    fn rows_of(&self, window: Window) -> impl Iterator<Item = (u32, &String)> + Clone {
        let [from, to] = window.rows;
        (0..)
            .zip(&self.tiles)
            .skip(from as usize)
            .take((to - from) as usize)
    }

    /// Each tile of `window` drawn by an entity at `matrix`, `seconds` into the run, tinted by
    /// `tint`, with where it draws and its column and row: row by row from the top, each row left
    /// to right.
    ///
    /// It allocates nothing. It looks each tile up twice: once to count them, because the renderer
    /// makes room for them all at once.
    pub(crate) fn sprites(
        &self,
        matrix: Mat4,
        tint: Vec4,
        seconds: f64,
        window: Window,
    ) -> impl ExactSizeIterator<Item = (Mat4, Sprite, UVec2)> + '_ {
        let (columns, rows) = (self.columns.max(1), self.rows.max(1));
        let last = columns.saturating_mul(rows) - 1;
        let size = Vec2::new(columns as f32, rows as f32);
        let color = self.color * tint;
        let lookup = Lookup::new(&self.legend);
        let [from, to] = window.columns;
        let symbols = (self.rows_of(window)).flat_map(|(_, text)| row_chars(text, from, to));
        let left = symbols
            .filter(|&symbol| lookup.index(symbol).is_some())
            .count();
        let tiles = self.rows_of(window).flat_map(move |(row, text)| {
            (from..)
                .zip(row_chars(text, from, to))
                .filter_map(move |(column, symbol)| {
                    let tile = lookup.tile(symbol)?;
                    let cell = tile.cell_at(column, row, seconds).min(last);
                    let at = Vec2::new((cell % columns) as f32, (cell / columns) as f32);
                    let sprite = Sprite {
                        color,
                        texture: self.sheet,
                        rect: [at / size, (at + Vec2::ONE) / size],
                        sampler: self.sampler,
                        ..Sprite::default()
                    };
                    let middle = Self::middle(column, row).extend(0.0);
                    let place = UVec2::new(column, row);
                    Some((matrix * Mat4::from_translation(middle), sprite, place))
                })
        });
        Counted { tiles, left }
    }

    /// The solid tiles as rectangles, each its top left tile's column and row, then its columns
    /// and rows. They cover every solid tile once.
    ///
    /// Each row's runs of solid tiles merge with the runs of the same columns in the rows below.
    pub fn solid_rects(&self) -> Vec<[UVec2; 2]> {
        let mut done = Vec::new();
        self.solid_rects_in(Window::ALL, &mut done);
        done
    }

    /// Puts in `done` the [`solid_rects`](Self::solid_rects) of `window`'s tiles alone, as if the
    /// rest of the map had none.
    pub(crate) fn solid_rects_in(&self, window: Window, done: &mut Vec<[UVec2; 2]>) {
        done.clear();
        let lookup = Lookup::new(&self.legend);
        // Runs of the row above still open: start column, end column, top row.
        let mut open: Vec<(u32, u32, u32)> = Vec::new();
        let mut runs: Vec<(u32, u32)> = Vec::new();
        let [first, end] = window.rows;
        let rows = u32::try_from(self.tiles.len()).unwrap_or(u32::MAX).min(end);
        let [from, to] = window.columns;
        for row in first..=rows {
            runs.clear();
            if let Some(text) = self.tiles.get(row as usize).filter(|_| row < rows) {
                let mut start = None;
                let mut column = from;
                for symbol in row_chars(text, from, to) {
                    let solid = lookup.solid(symbol);
                    match (solid, start) {
                        (true, None) => start = Some(column),
                        (false, Some(from)) => {
                            runs.push((from, column));
                            start = None;
                        }
                        _ => {}
                    }
                    column += 1;
                }
                runs.extend(start.map(|from| (from, column)));
            }
            // A run open above that this row continues stays open. The rest close.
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

    /// Puts `with` in place of each solid tile whose middle is within `radius` of `at`, in the
    /// entity's space, and returns how many it replaced.
    ///
    /// It's how terrain is destroyed: a blast carves a round hole, and physics rebuilds the map's
    /// colliders at its next step. Tiles that aren't solid stay, so a hole carved twice changes
    /// nothing the second time. A point or radius that isn't finite, or a radius below 0, carves
    /// nothing.
    ///
    /// Determinism: plain f32 arithmetic, so every platform carves the same tiles.
    pub fn carve(&mut self, at: Vec2, radius: f32, with: char) -> u32 {
        if !(at.is_finite() && radius.is_finite() && radius >= 0.0) {
            return 0;
        }
        let mut encoded = [0; 4];
        let with = &*with.encode_utf8(&mut encoded);
        // The rows and columns whose middles can be within reach, clamped to the map.
        let span = |from: f32| {
            let first = (from - radius - 0.5).ceil();
            let last = (from + radius - 0.5).floor();
            let first = if first > 0.0 { first as usize } else { 0 };
            (last >= 0.0).then_some(first..=last as usize)
        };
        let (Some(rows), Some(columns)) = (span(-at.y), span(at.x)) else {
            return 0;
        };
        let reach = radius * radius;
        let lookup = Lookup::new(&self.legend);
        let (mut carved, mut hit) = (0, Vec::new());
        for row in rows {
            let Some(text) = self.tiles.get(row) else {
                break;
            };
            let y = -(row as f32) - 0.5 - at.y;
            let mut places = (text.char_indices()).skip(*columns.start());
            let mut column = *columns.start();
            while column <= *columns.end() {
                let Some((start, symbol)) = places.next() else {
                    break;
                };
                let x = column as f32 + 0.5 - at.x;
                if lookup.solid(symbol) && x * x + y * y <= reach {
                    hit.push(start..start + symbol.len_utf8());
                }
                column += 1;
            }
            // Right to left, so each byte range still holds its tile.
            let text = &mut self.tiles[row];
            for range in hit.drain(..).rev() {
                text.replace_range(range, with);
                carved += 1;
            }
        }
        carved
    }

    /// The middle and size of each of [`solid_rects`](Self::solid_rects), in the entity's space,
    /// scaled across and up by `scale`.
    pub(crate) fn solid_boxes(&self, scale: Vec3) -> impl Iterator<Item = (Vec2, Vec2)> {
        let scale = scale.truncate();
        self.solid_rects().into_iter().map(move |[at, size]| {
            let size = size.as_vec2();
            let middle = Vec2::new(at.x as f32 + size.x / 2.0, -(at.y as f32) - size.y / 2.0);
            (middle * scale, size * scale)
        })
    }
}

/// Carves every [`TileMap`] and [`TileWorld`](crate::TileWorld) at `at`, in the world, putting
/// `with` in place of each solid tile whose middle is within `radius`, and returns how many tiles it
/// replaced.
///
/// It's [`TileMap::carve`] in each map's space, and
/// [`TileWorld::carve`](crate::TileWorld::carve) in each world's: a map scaled by 0.25 loses four
/// times as many columns. A scaled map's radius follows its scale across.
pub fn carve_tiles(world: &mut World, at: Vec2, radius: f32, with: char) -> u32 {
    let (at_world, radius_world) = (at.as_dvec2(), f64::from(radius));
    let mut carved = crate::tile_world::carve_worlds(world, at_world, radius_world, with);
    if world.component::<TileMap>().is_none() {
        return carved;
    }
    let maps: Vec<Entity> = (world.query::<(Entity, &TileMap)>())
        .map(|(entity, _)| entity)
        .collect();
    for entity in maps {
        let placed = world.global_transform(entity).expect("alive").matrix;
        let scale = placed.matrix3.x_axis.length();
        let local = (placed.inverse())
            .transform_point3(at.as_dvec2().extend(0.0))
            .truncate()
            .as_vec2();
        let map = world.get_mut::<TileMap>(entity).expect("queried");
        carved += map.carve(local, (f64::from(radius) / scale) as f32, with);
    }
    carved
}

/// The map whose tile holds `at`, in the world, with that tile's column and row: of the maps whose
/// rows reach `at`, the one of the lowest entity ID.
///
/// A map's rows reach a point right of its left edge, below its top and above its last row's
/// bottom, however long the row.
fn map_at(world: &World, at: Vec2) -> Option<(EntityId, Entity, UVec2)> {
    world.component::<TileMap>()?;
    let mut found: Option<(EntityId, Entity, UVec2)> = None;
    for (entity, map) in world.query::<(Entity, &TileMap)>() {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let local = (placed.matrix.inverse())
            .transform_point3(at.as_dvec2().extend(0.0))
            .truncate()
            .as_vec2();
        let Some(tile) = TileMap::tile_at(local).filter(|tile| (tile.y as usize) < map.tiles.len())
        else {
            continue;
        };
        let id = world.id(entity).expect("alive");
        if found.is_none_or(|(lowest, ..)| id < lowest) {
            found = Some((id, entity, tile));
        }
    }
    found
}

/// The tile holding `at`, in the world: a map's or a tile world's.
enum Found {
    Map(Entity, UVec2),
    World(Entity, [i64; 2]),
}

/// The tile holding `at`, in the world: of the maps whose rows reach it and the tile worlds, which
/// reach every point, the one of the lowest entity ID.
fn tile_found(world: &World, at: Vec2) -> Option<Found> {
    let map = map_at(world, at);
    let tiles = crate::tile_world::lowest_at(world, at.as_dvec2());
    match (map, tiles) {
        (Some((map_id, map, tile)), Some((world_id, _, _))) if map_id < world_id => {
            Some(Found::Map(map, tile))
        }
        (_, Some((_, tiles, tile))) => Some(Found::World(tiles, tile)),
        (Some((_, map, tile)), None) => Some(Found::Map(map, tile)),
        (None, None) => None,
    }
}

/// The character at `at`, in the world, on a [`TileMap`] or [`TileWorld`](crate::TileWorld).
///
/// It's the tile of the map whose rows reach `at`, or the tile world, which reaches everywhere: of
/// several, the one of the lowest entity ID. A space past a map's row's end. `None` where no map's
/// rows reach and there's no tile world.
///
/// It reads the tiles as they are now, as [`set_world_tile`] left them. `at` is `f32`, so it names
/// a tile exactly only within 2^24 units of the origin. Farther out, call
/// [`TileWorld::tile`](crate::TileWorld::tile) with the tile's column and row.
pub fn world_tile(world: &World, at: Vec2) -> Option<char> {
    match tile_found(world, at)? {
        Found::Map(entity, tile) => {
            let map = world.get::<TileMap>(entity).expect("found");
            Some(map.symbol(tile.x, tile.y).unwrap_or(' '))
        }
        Found::World(entity, tile) => Some(crate::tile_world::tile_of(world, entity, tile)),
    }
}

/// Puts `symbol` at `at`, in the world, on the map or tile world [`world_tile`] reads, and returns
/// whether that changed it. See [`TileMap::set`] and [`TileWorld::set`](crate::TileWorld::set).
///
/// It's how a game digs and builds tile by tile. Physics takes the change in at its next step,
/// rebuilding only the colliders of the chunks it changed.
pub fn set_world_tile(world: &mut World, at: Vec2, symbol: char) -> bool {
    match tile_found(world, at) {
        Some(Found::Map(entity, tile)) => {
            let map = world.get_mut::<TileMap>(entity).expect("found");
            map.set(tile.x, tile.y, symbol)
        }
        Some(Found::World(entity, tile)) => {
            crate::tile_world::set_tile_of(world, entity, tile, symbol)
        }
        None => false,
    }
}

/// An iterator that knows how many items it has left.
struct Counted<I> {
    tiles: I,
    left: usize,
}

impl<I: Iterator> Iterator for Counted<I> {
    type Item = I::Item;

    fn next(&mut self) -> Option<I::Item> {
        let next = self.tiles.next();
        self.left = self.left.saturating_sub(usize::from(next.is_some()));
        next
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        (self.left, Some(self.left))
    }
}

impl<I: Iterator> ExactSizeIterator for Counted<I> {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Transform;

    fn walled() -> TileMap {
        TileMap {
            columns: 4,
            rows: 2,
            tiles: vec![
                "#####".into(),
                "#..##".into(),
                "#...#".into(),
                "#####".into(),
            ],
            legend: vec![Tile::new('#', 4).solid(), Tile::new('.', 0)],
            ..TileMap::default()
        }
    }

    /// Solid runs merge down while the rows below repeat them, and every solid tile is in one
    /// rectangle.
    #[test]
    fn solid_tiles_merge_into_rectangles() {
        let map = walled();
        let rects = map.solid_rects();
        let rect = |x, y, w, h| [UVec2::new(x, y), UVec2::new(w, h)];
        assert_eq!(
            rects,
            vec![
                rect(0, 0, 5, 1),
                rect(0, 1, 1, 2),
                rect(3, 1, 2, 1),
                rect(4, 2, 1, 1),
                rect(0, 3, 5, 1),
            ]
        );
        let mut covered = [[false; 5]; 4];
        for [at, size] in rects {
            for row in at.y..at.y + size.y {
                for column in at.x..at.x + size.x {
                    let tile = &mut covered[row as usize][column as usize];
                    assert!(!*tile, "{column}, {row} is covered once");
                    *tile = true;
                }
            }
        }
        for (row, tiles) in (0..).zip(covered) {
            for (column, tile) in (0..).zip(tiles) {
                assert_eq!(tile, map.is_solid(column, row), "{column}, {row}");
            }
        }
    }

    /// Each tile draws its cell at its place, and a space or unknown character draws nothing.
    #[test]
    fn tiles_draw_their_cells_where_they_are() {
        let mut map = walled();
        map.tiles = vec!["#.".into(), " ?".into()];
        let drawn: Vec<_> = (map.sprites(Mat4::IDENTITY, Vec4::ONE, 0.0, Window::ALL)).collect();
        assert_eq!(drawn.len(), 2);
        let (at, wall, _) = drawn[0];
        assert_eq!(at.w_axis.truncate(), Vec3::new(0.5, -0.5, 0.0));
        assert_eq!(wall.rect, [Vec2::new(0.0, 0.5), Vec2::new(0.25, 1.0)]);
        let (at, floor, _) = drawn[1];
        assert_eq!(at.w_axis.truncate(), Vec3::new(1.5, -0.5, 0.0));
        assert_eq!(floor.rect, [Vec2::ZERO, Vec2::new(0.25, 0.5)]);
    }

    /// Variants stay put across frames, and frames step at the rate.
    #[test]
    fn variants_hold_and_frames_play() {
        let tile = Tile {
            variants: 4,
            frames: 2,
            rate: 2.0,
            ..Tile::new('.', 8)
        };
        let shown = tile.cell_at(3, 5, 0.0);
        assert!((8..12).contains(&shown));
        assert_eq!(tile.cell_at(3, 5, 0.4), shown);
        assert_eq!(tile.cell_at(3, 5, 0.6), shown + 4);
        assert_eq!(tile.cell_at(3, 5, 1.1), shown);
        let picked: Vec<_> = (0..16).map(|column| tile.cell_at(column, 0, 0.0)).collect();
        assert!((8..12).all(|cell| picked.contains(&cell)), "{picked:?}");
    }

    /// Carving replaces the solid tiles within reach, keeps the rest, and clips at the map's edges.
    #[test]
    fn carving_clears_solid_tiles_within_reach() {
        let mut map = walled();
        assert_eq!(map.carve(TileMap::middle(4, 1), 1.0, ' '), 4);
        assert_eq!(map.tiles, ["#### ", "#..  ", "#... ", "#####"]);
        assert_eq!(
            map.carve(TileMap::middle(4, 1), 1.0, ' '),
            0,
            "a hole stays a hole"
        );
        let mut map = walled();
        assert_eq!(map.carve(Vec2::new(-3.0, 3.0), 2.0, ' '), 0, "off the map");
        assert_eq!(map.carve(Vec2::new(0.5, -0.5), f32::NAN, ' '), 0);
        assert_eq!(map.carve(Vec2::new(0.5, -0.5), -1.0, ' '), 0);
        assert_eq!(map.carve(Vec2::new(0.5, -0.5), 0.0, ' '), 1);
        map.tiles[3] = "é####".into();
        map.legend.push(Tile::new('é', 1).solid());
        assert_eq!(map.carve(Vec2::new(1.0, -4.0), 0.75, '.'), 2);
        assert_eq!(map.tiles[3], "..###");
    }

    /// Carving the world carves each map in its own space.
    #[test]
    fn carving_the_world_follows_each_maps_transform() {
        let mut world = World::seeded(1);
        let right = Transform::from_translation(gg_core::math::DVec3::new(10.0, 0.0, 0.0));
        let big = world.spawn((right, walled()));
        let small = world.spawn((
            Transform {
                scale: Vec3::splat(0.5),
                ..Transform::default()
            },
            walled(),
        ));
        // A blast at the small map's tile 0, 3, which the big map doesn't reach.
        let carved = carve_tiles(&mut world, Vec2::new(0.25, -1.75), 0.3, ' ');
        assert_eq!(carved, 1);
        assert_eq!(
            world.get::<TileMap>(small).expect("a map").tiles[3],
            " ####"
        );
        assert_eq!(world.get::<TileMap>(big), Some(&walled()));
    }

    /// Points map to the tiles holding them, and back to those tiles' middles.
    #[test]
    fn points_find_their_tiles() {
        assert_eq!(
            TileMap::tile_at(Vec2::new(2.5, -0.25)),
            Some(UVec2::new(2, 0))
        );
        assert_eq!(
            TileMap::tile_at(Vec2::new(2.0, -1.0)),
            Some(UVec2::new(2, 1))
        );
        assert_eq!(TileMap::tile_at(Vec2::new(-0.1, -1.0)), None);
        assert_eq!(TileMap::tile_at(Vec2::new(0.5, 0.1)), None);
        assert_eq!(TileMap::middle(2, 1), Vec2::new(2.5, -1.5));
        assert_eq!(
            TileMap::tile_at(TileMap::middle(7, 3)),
            Some(UVec2::new(7, 3))
        );
    }

    /// A tile set replaces its character, a short row fills out to it with spaces, and a place past
    /// the widest row or the last isn't set.
    #[test]
    fn setting_a_tile_changes_only_its_character() {
        let mut map = TileMap {
            tiles: vec!["#é#".into(), "#".into()],
            ..TileMap::default()
        };
        assert!(map.set(2, 0, '.'));
        assert!(!map.set(2, 0, '.'), "already so");
        assert!(map.set(2, 1, '*'));
        assert!(!map.set(1, 1, ' '), "past the row's end is a space");
        assert_eq!(map.tiles, ["#é.", "# *"]);
        assert!(!map.set(3, 0, '#'), "past the widest row");
        assert!(!map.set(0, 2, '#'), "below the last row");
        assert!(map.set(1, 0, 'x'));
        assert_eq!(map.symbol(1, 0), Some('x'));
    }
}
