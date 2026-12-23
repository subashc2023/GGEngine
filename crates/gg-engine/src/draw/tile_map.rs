//! Tile maps' sprites, sheet cells and autotiled joins as each frame draws them.

use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
use gg_renderer::{Sampler, Sprite, Texture};

use crate::sheet::Described;
use crate::tile_map::row_chars;
use crate::{Joins, Tile, TileMap};

/// Each of [`Joins::Turned`]'s pieces' corners, as [`Joins::Dual`]'s bits.
const TURNED: [u8; 5] = [1, 1 | 2, 1 | 8, 1 | 2 | 4, 15];

/// Each set of corners' piece of [`TURNED`] and how many quarters it turns clockwise.
const TURNS: [(u8, u8); 16] = turns();

/// `corners` turned a quarter clockwise: up left to up right to down right to down left.
const fn turned(corners: u8) -> u8 {
    let [up_left, up_right] = [corners & 1, corners >> 1 & 1];
    let [down_left, down_right] = [corners >> 2 & 1, corners >> 3 & 1];
    up_left << 1 | up_right << 3 | down_right << 2 | down_left
}

/// The least turn that makes each set: two across and all four repeat as they turn.
const fn turns() -> [(u8, u8); 16] {
    let mut out = [(u8::MAX, 0); 16];
    let mut piece = 0;
    while piece < TURNED.len() {
        let mut corners = TURNED[piece];
        let mut quarters = 0;
        while quarters < 4 {
            if out[corners as usize].0 == u8::MAX {
                out[corners as usize] = (piece as u8, quarters);
            }
            corners = turned(corners);
            quarters += 1;
        }
        piece += 1;
    }
    out
}

/// Whether `joins` is ground, drawn on the dual grid.
pub(super) fn is_ground(joins: Joins) -> bool {
    matches!(joins, Joins::Dual | Joins::Turned | Joins::Walls)
}

/// Whether `joins`' pieces stand, rising over the row behind, where other ground is flat.
pub(super) fn stands(joins: Joins) -> bool {
    joins == Joins::Walls
}

/// Whether a standing piece that covers `corners` rises in front of a tile it leaves open, so it
/// hides the feet of what stands there. Such a piece draws after the row behind it, and any other
/// before, for what stands on the wall itself to draw over its face.
pub(super) fn rises(corners: u8) -> bool {
    corners >> 2 & !corners & 3 != 0
}

/// The cells of each variant and frame of `joins`: 1, 16, or 5.
fn join_looks(joins: Joins) -> u32 {
    match joins {
        Joins::Alone => 1,
        Joins::Sides | Joins::Dual | Joins::Walls => 16,
        Joins::Turned => 5,
    }
}

/// The cell of a tile every neighbor joins: its middle, as a tile under another shows.
fn join_whole(joins: Joins) -> u32 {
    match joins {
        Joins::Alone => 0,
        Joins::Sides | Joins::Dual | Joins::Walls => 15,
        Joins::Turned => 4,
    }
}

/// The cell, of [`join_looks`], of an object whose neighbors `joined` says join it, by their
/// column and row from it, rows down. Ground's is its whole piece.
fn join_cell(joins: Joins, joined: impl Fn(i32, i32) -> bool) -> u32 {
    match joins {
        Joins::Alone => 0,
        Joins::Sides => {
            let sides = [(0, -1), (1, 0), (0, 1), (-1, 0)];
            (0..4).zip(sides).fold(0, |cell, (bit, (dx, dy))| {
                cell | u32::from(joined(dx, dy)) << bit
            })
        }
        Joins::Dual | Joins::Turned | Joins::Walls => join_whole(joins),
    }
}

/// Ground's piece for a corner whose tiles `corners` says have it, as [`Joins::Dual`]'s bits, and
/// the quarters it turns clockwise. `None` for no corners, or for an object.
pub(super) fn join_piece(joins: Joins, corners: u8) -> Option<(u32, u8)> {
    let corners = corners & 15;
    match joins {
        _ if corners == 0 => None,
        Joins::Dual | Joins::Walls => Some((u32::from(corners), 0)),
        Joins::Turned => {
            let (piece, quarters) = TURNS[usize::from(corners)];
            Some((u32::from(piece), quarters))
        }
        Joins::Alone | Joins::Sides => None,
    }
}

/// Whether `tile` has `symbol` as its one-character symbol.
fn tile_is(tile: &Tile, symbol: char) -> bool {
    let mut chars = tile.symbol.chars();
    chars.next() == Some(symbol) && chars.next().is_none()
}

/// Whether a neighbor of `symbol` joins `tile`.
fn joins_to(tile: &Tile, symbol: char) -> bool {
    tile_is(tile, symbol) || tile.joins_with.contains(symbol)
}

/// Mixes a column and row into bits that look random, so neighbours pick unrelated variants.
fn spread(column: u32, row: u32) -> u64 {
    // splitmix64's finalizer.
    let mut x = (u64::from(column) << 32 | u64::from(row)).wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// The cell `which` of each look of `looks` cells `tile` shows at `place`, a column and row,
/// `seconds` into the run.
pub(super) fn cell_in(
    tile: &Tile,
    [column, row]: [u32; 2],
    seconds: f64,
    looks: u32,
    which: u32,
) -> u32 {
    let variants = tile.variants.max(1);
    let variant = match variants {
        1 => 0,
        _ => (spread(column, row) % u64::from(variants)) as u32,
    };
    let frames = tile.frames.max(1);
    let frame = if frames > 1 && tile.rate > 0.0 && tile.rate.is_finite() {
        // A saturating cast: a run long enough to overflow shows a frame still.
        ((seconds * f64::from(tile.rate)) as u64 % u64::from(frames)) as u32
    } else {
        0
    };
    let set = variant.saturating_add(frame.saturating_mul(variants));
    (tile.cell)
        .saturating_add(set.saturating_mul(looks))
        .saturating_add(which)
}

/// The cell `join` of `tile`'s [`Joins`]' set it shows at column `column` of row `row`, `seconds`
/// into the run.
pub(super) fn cell_of(tile: &Tile, column: u32, row: u32, seconds: f64, join: u32) -> u32 {
    cell_in(tile, [column, row], seconds, join_looks(tile.joins), join)
}

/// The cell `tile` shows at column `column` of row `row`, `seconds` into the run, its neighbors'
/// characters `near` says, by their column and row from it: `None` joins it.
pub(super) fn tile_look(
    tile: &Tile,
    [column, row]: [u32; 2],
    seconds: f64,
    near: impl Fn(i32, i32) -> Option<char>,
) -> u32 {
    let joins = |dx, dy| near(dx, dy).is_none_or(|symbol| joins_to(tile, symbol));
    let join = join_cell(tile.joins, joins);
    cell_of(tile, column, row, seconds, join)
}

/// The cell `tile` shows under another at column `column` of row `row`, `seconds` into the run:
/// as though every neighbor joined it.
pub(super) fn look_under(tile: &Tile, [column, row]: [u32; 2], seconds: f64) -> u32 {
    cell_of(tile, column, row, seconds, join_whole(tile.joins))
}

/// Only a baked sheet with repeated borders and cells that fill their tile can filter at joins.
pub(super) fn filter_tiles(described: Option<&Described>, sampler: Sampler) -> bool {
    sampler == Sampler::LinearClamp
        && described.is_some_and(|d| d.cells.gutter >= 2 && d.cells.standing() == Mat4::IDENTITY)
}

/// A tile map's or tile world's sheet as its tiles draw it: a grid of cells edge to edge, or a
/// baked sheet's cells inside their gutters, standing on their tiles and lit by its maps.
#[derive(Clone, Copy)]
pub(super) struct Cells<'s> {
    sheet: Option<Texture>,
    /// Cells across and down, for a sheet without a description.
    grid: [u32; 2],
    described: Option<&'s Described>,
    /// What takes a sprite's unit square to its cell's place round its tile, or its corner.
    pub(super) standing: Mat4,
}

impl<'s> Cells<'s> {
    /// `sheet`'s cells, `grid` across and down unless it's `described`.
    pub(super) fn new(
        sheet: Option<Texture>,
        grid: [u32; 2],
        described: Option<&'s Described>,
    ) -> Self {
        Self {
            sheet,
            grid: grid.map(|side| side.max(1)),
            described,
            standing: described.map_or(Mat4::IDENTITY, |described| described.cells.standing()),
        }
    }

    /// The sprite of ground cell `cell`, its square alone ([`SheetCells::floor`]), and what takes
    /// a unit square to that square's place: a ground's piece, which nothing rises above. Of a
    /// plain sheet, its whole cell.
    ///
    /// [`SheetCells::floor`]: crate::sheet::SheetCells::floor
    pub(super) fn floor(&self, cell: u32, color: Vec4, sampler: Sampler) -> (Mat4, Sprite) {
        let sprite = self.sprite(cell, color, sampler);
        match self.described {
            Some(described) => {
                let rect = described.cells.floor(cell);
                (Mat4::IDENTITY, Sprite { rect, ..sprite })
            }
            None => (self.standing, sprite),
        }
    }

    /// The sprite of cell `cell` of ground `joins`, and what takes a unit square to its place round
    /// its corner: a piece that [`stands`] whole, any other its [`floor`](Self::floor).
    pub(super) fn piece(
        &self,
        joins: Joins,
        cell: u32,
        color: Vec4,
        sampler: Sampler,
    ) -> (Mat4, Sprite) {
        match stands(joins) {
            true => (self.standing, self.sprite(cell, color, sampler)),
            false => self.floor(cell, color, sampler),
        }
    }

    /// How many rows below a view its cells may rise into it from, past the one below.
    fn below(&self) -> u32 {
        let top = self.standing.w_axis.y + self.standing.y_axis.y.abs() / 2.0;
        (top.ceil() - 1.0).max(0.0) as u32
    }

    /// The sprite of cell `cell`, of `color`, sampled by `sampler`. Past the last cell, the last.
    pub(super) fn sprite(&self, cell: u32, color: Vec4, sampler: Sampler) -> Sprite {
        match self.described {
            Some(described) => Sprite {
                color,
                texture: self.sheet,
                rect: described.cells.rect(cell),
                sampler,
                lit: true,
                normal_map: described.normal,
                surface_map: described.surface,
                ..Sprite::default()
            },
            None => {
                let [columns, rows] = self.grid;
                let cell = cell.min(columns.saturating_mul(rows) - 1);
                let size = Vec2::new(columns as f32, rows as f32);
                let at = Vec2::new((cell % columns) as f32, (cell / columns) as f32);
                Sprite {
                    color,
                    texture: self.sheet,
                    rect: [at / size, (at + Vec2::ONE) / size],
                    sampler,
                    ..Sprite::default()
                }
            }
        }
    }
}

/// Where a tile's sprite stands, for its light: over the tile at a column and row, or on the
/// corner up and left of it, turned clockwise by a number of quarters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Spot {
    Tile([i64; 2]),
    Corner([i64; 2], u8),
    /// A glowing tile's ([`Tile::glow`]): it takes no light but its own.
    Glows,
}

const _: () = assert!(size_of::<Spot>() == 24);

/// `sprite`, at `spot`, as `tile` draws it: a glowing tile's colors times its glow, unlit, at
/// [`Spot::Glows`]; another's as it is.
pub(super) fn glowing(tile: &Tile, mut sprite: Sprite, spot: Spot) -> (Sprite, Spot) {
    if tile.glow.is_finite() && tile.glow > 0.0 {
        let color = sprite.color;
        sprite.color = (color.truncate() * tile.glow).extend(color.w);
        sprite.lit = false;
        sprite.normal_map = None;
        sprite.surface_map = None;
        (sprite, Spot::Glows)
    } else {
        (sprite, spot)
    }
}

/// The grounds of a corner's four tiles, up left, up right, down left and down right, as legend
/// indices: each ground's piece, lowest first, with the corners it covers as
/// [`Joins::Dual`]'s bits.
///
/// A ground covers the tiles of its own and every later ground, so each draws over the last.
pub(super) struct CornerPieces {
    grounds: [Option<u16>; 4],
    /// The last ground given.
    last: Option<u16>,
}

impl CornerPieces {
    pub(super) fn new(grounds: [Option<u16>; 4]) -> Self {
        Self {
            grounds,
            last: None,
        }
    }
}

impl Iterator for CornerPieces {
    type Item = (u16, u8);

    fn next(&mut self) -> Option<(u16, u8)> {
        let above =
            |ground: &Option<u16>| ground.filter(|&at| self.last.is_none_or(|last| at > last));
        let ground = self.grounds.iter().filter_map(above).min()?;
        self.last = Some(ground);
        let corners = (0..4).fold(0, |corners, bit| {
            let covered = self.grounds[bit].is_some_and(|at| at >= ground);
            corners | u8::from(covered) << bit
        });
        Some((ground, corners))
    }
}

/// The matrix that turns a unit square clockwise by `quarters`, exactly.
pub(super) fn quarter_turns(quarters: u8) -> Mat4 {
    let [cos, sin] = match quarters & 3 {
        0 => [1.0, 0.0],
        1 => [0.0, -1.0],
        2 => [-1.0, 0.0],
        _ => [0.0, 1.0],
    };
    Mat4::from_cols(
        Vec4::new(cos, sin, 0.0, 0.0),
        Vec4::new(-sin, cos, 0.0, 0.0),
        Vec4::Z,
        Vec4::W,
    )
}

/// Columns and rows of a map, each from the first up to the last, left out. The rest of the map is
/// outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub(super) columns: [u32; 2],
    pub(super) rows: [u32; 2],
}

impl Window {
    /// The whole map, however large.
    pub(crate) const ALL: Self = Self {
        columns: [0, u32::MAX],
        rows: [0, u32::MAX],
    };

    /// The tiles of the map whose top left is at its space's origin that cover the space's
    /// rectangle from `least` to `most`, and `margin` tiles more each way. `None` where no tile
    /// does.
    pub(super) fn covering(least: Vec2, most: Vec2, margin: u32) -> Option<Self> {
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

/// The rows of `window` `map` has, each with its index.
fn rows_of(map: &TileMap, window: Window) -> impl Iterator<Item = (u32, &String)> + Clone {
    let [from, to] = window.rows;
    (0..)
        .zip(&map.tiles)
        .skip(from as usize)
        .take((to - from) as usize)
}

/// Columns in `map`'s widest row.
fn map_width(map: &TileMap) -> u32 {
    let row = |text: &String| match text.is_ascii() {
        true => text.len(),
        false => text.chars().count(),
    };
    map.tiles.iter().map(row).max().unwrap_or(0) as u32
}

/// The character `step` columns and rows from `at`, in a map `width` columns across: `None` past
/// its edges, which joins any tile.
fn map_near(
    map: &TileMap,
    [column, row]: [u32; 2],
    [dx, dy]: [i32; 2],
    width: u32,
) -> Option<char> {
    let column = column
        .checked_add_signed(dx)
        .filter(|&column| column < width)?;
    let text = map.tiles.get(row.checked_add_signed(dy)? as usize)?;
    Some(row_chars(text, column, column + 1).next().unwrap_or(' '))
}

/// Each tile of `window` drawn by `map`'s entity at `matrix`, `seconds` into the run, tinted by
/// `tint`, with where it draws and where it stands, for light.
///
/// Ground draws first: each corner's pieces, lowest ground first, corner by corner, row by row
/// from the top, the map's right and bottom edges' corners too. Past the map's edges is no ground,
/// so its edges are straight. Objects draw after, row by row from the top, each row left to right,
/// an object's `under` object before it.
///
/// Walls draw among the objects. A row's own walls come before its objects, and those in front that
/// rise over it after, as [`rises`] says.
///
/// A `described` sheet's cells stand on their tiles, lit, as [`Cells`] says.
///
/// It allocates nothing once the map's legend lookup is cached. It looks each tile up twice: once
/// to count them, because the renderer makes room for them all at once.
pub(crate) fn sprites<'m>(
    map: &'m TileMap,
    matrix: Mat4,
    (tint, described): (Vec4, Option<&'m Described>),
    seconds: f64,
    window: Window,
) -> impl ExactSizeIterator<Item = (Mat4, Sprite, Spot)> + 'm {
    let cells = Cells::new(map.sheet, [map.columns, map.rows], described);
    let standing = cells.standing;
    let [first, last] = window.rows;
    let window = Window {
        rows: [first, last.saturating_add(cells.below())],
        ..window
    };
    let color = map.color * tint;
    let lookup = map.legend.lookup();
    let ground = lookup.has_ground();
    // Only joined tiles and ground read the map's width, for its edges.
    let joined = ground || lookup.has_sides();
    let width = if joined { map_width(map) } else { 0 };
    let [from, to] = window.columns;
    // The corners up and left of the tiles of the window, and those of the map's edges.
    let ground_rows = match ground {
        true => window.rows[0]..window.rows[1].min(map.tiles.len() as u32 + 1),
        false => 0..0,
    };
    let ground_columns = from..to.min(width.saturating_add(1));
    let walls = ground && map.legend.iter().any(|tile| stands(tile.joins));
    let [wall_rows, wall_columns] = match walls {
        true => [ground_rows.clone(), ground_columns.clone()],
        false => [0..0, 0..0],
    };
    let corners = move || {
        let columns = ground_columns.clone();
        (ground_rows.clone()).flat_map(move |row| columns.clone().map(move |column| [column, row]))
    };
    let grounds = lookup.clone();
    let ground_at = move |column: i64, row: i64| {
        let text = map.tiles.get(usize::try_from(row).ok()?)?;
        let column = u32::try_from(column).ok()?;
        grounds.ground(row_chars(text, column, column + 1).next()?)
    };
    let pieces = move |[column, row]: [u32; 2]| {
        let [x, y] = [i64::from(column), i64::from(row)];
        let grounds = [[-1, -1], [0, -1], [-1, 0], [0, 0]];
        CornerPieces::new(grounds.map(|[dx, dy]| ground_at(x + dx, y + dy)))
    };
    let symbols = rows_of(map, window).flat_map(|(_, text)| row_chars(text, from, to));
    let objects = (symbols.filter_map(|symbol| lookup.tile(symbol)))
        .filter(|tile| !is_ground(tile.joins))
        .map(|tile| 1 + usize::from(lookup.under(tile).is_some()));
    let left = objects.sum::<usize>() + corners().map(|at| pieces(at).count()).sum::<usize>();
    let sampler = map.sampler;
    let sprite = move |cell: u32| cells.sprite(cell, color, sampler);
    let floor = move |cell: u32| cells.floor(cell, color, sampler);
    let placed = move |[column, row]: [u32; 2], (ground, covered): (u16, u8)| {
        let tile = &map.legend[usize::from(ground)];
        let (piece, quarters) = join_piece(tile.joins, covered)?;
        let cell = cell_of(tile, column, row, seconds, piece);
        let corner = Vec3::new(column as f32, -(row as f32), 0.0);
        let turned = Mat4::from_translation(corner) * quarter_turns(quarters);
        let (square, sprite) = cells.piece(tile.joins, cell, color, sampler);
        let spot = Spot::Corner([column, row].map(i64::from), quarters);
        let (sprite, spot) = glowing(tile, sprite, spot);
        Some((matrix * turned * square, sprite, spot))
    };
    let standing_piece = move |ground: u16| stands(map.legend[usize::from(ground)].joins);
    // A clone copies the lookup's table in place and shares a spilled one: no allocation.
    let wall_pieces = pieces.clone();
    // The walls of the corners up and left of row `row`: those that rise over the row behind, or
    // the rest.
    let walls_at = move |row: u32, over: bool| {
        let pieces = wall_pieces.clone();
        let columns = match wall_rows.contains(&row) {
            true => wall_columns.clone(),
            false => 0..0,
        };
        columns.flat_map(move |column| {
            pieces([column, row])
                .filter(move |&(ground, covered)| standing_piece(ground) && rises(covered) == over)
                .filter_map(move |piece| placed([column, row], piece))
        })
    };
    let grounds = corners().flat_map(move |at| {
        pieces(at)
            .filter(move |&(ground, _)| !standing_piece(ground))
            .filter_map(move |piece| placed(at, piece))
    });
    let behind = walls_at(first, false);
    let objects = rows_of(map, window).flat_map(move |(row, text)| {
        let walls = walls_at(row, true).chain(walls_at(row + 1, false));
        let lookup = lookup.clone();
        let objects = (from..)
            .zip(row_chars(text, from, to))
            .flat_map(move |(column, symbol)| {
                let middle = TileMap::middle(column, row).extend(0.0);
                let on = matrix * Mat4::from_translation(middle);
                let at = on * standing;
                let spot = Spot::Tile([column, row].map(i64::from));
                let tile = lookup.tile(symbol).filter(|tile| !is_ground(tile.joins));
                let below = (tile.and_then(|tile| lookup.under(tile))).map(|below| {
                    let (square, sprite) = floor(look_under(below, [column, row], seconds));
                    let (sprite, spot) = glowing(below, sprite, spot);
                    (on * square, sprite, spot)
                });
                let near = |dx: i32, dy: i32| map_near(map, [column, row], [dx, dy], width);
                let shown = tile.map(|tile| {
                    let cell = tile_look(tile, [column, row], seconds, near);
                    let (sprite, spot) = glowing(tile, sprite(cell), spot);
                    (at, sprite, spot)
                });
                below.into_iter().chain(shown)
            });
        walls.chain(objects)
    });
    Counted {
        tiles: grounds.chain(behind).chain(objects),
        left,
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
    use crate::sheet::SheetCells;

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
            legend: vec![Tile::new('#', 4).solid(), Tile::new('.', 0)].into(),
            ..TileMap::default()
        }
    }

    /// Sides read up, right, down and left as bits 1, 2, 4 and 8.
    #[test]
    fn sides_make_16_cells() {
        assert_eq!(join_cell(Joins::Sides, |dx, dy| (dx, dy) == (0, -1)), 1);
        assert_eq!(join_cell(Joins::Sides, |dx, _| dx == -1), 8);
        assert_eq!(join_cell(Joins::Sides, |dx, dy| dx == 0 || dy == 0), 15);
        assert_eq!(join_whole(Joins::Sides), 15);
    }

    /// Turned pieces make every set of corners, each turned from its piece.
    #[test]
    fn five_pieces_turn_into_fifteen() {
        assert_eq!(join_piece(Joins::Turned, 0), None);
        assert_eq!(join_piece(Joins::Dual, 0b0110), Some((6, 0)));
        for corners in 1..16u8 {
            let (piece, quarters) = join_piece(Joins::Turned, corners).expect("a piece");
            let mut made = TURNED[piece as usize];
            (0..quarters).for_each(|_| made = turned(made));
            assert_eq!(made, corners, "{corners:04b}");
        }
        // Up right alone is up left's piece, turned a quarter clockwise.
        assert_eq!(join_piece(Joins::Turned, 2), Some((0, 1)));
        // Both down is both up's, turned half round.
        assert_eq!(join_piece(Joins::Turned, 4 | 8), Some((1, 2)));
        assert_eq!(join_piece(Joins::Turned, 15), Some((4, 0)));
    }

    /// Each tile draws its cell at its place, and a space or unknown character draws nothing.
    #[test]
    fn tiles_draw_their_cells_where_they_are() {
        let mut map = walled();
        map.tiles = vec!["#.".into(), " ?".into()];
        let drawn: Vec<_> =
            sprites(&map, Mat4::IDENTITY, (Vec4::ONE, None), 0.0, Window::ALL).collect();
        assert_eq!(drawn.len(), 2);
        let (at, wall, _) = drawn[0];
        assert_eq!(at.w_axis.truncate(), Vec3::new(0.5, -0.5, 0.0));
        assert_eq!(wall.rect, [Vec2::new(0.0, 0.5), Vec2::new(0.25, 1.0)]);
        let (at, floor, _) = drawn[1];
        assert_eq!(at.w_axis.truncate(), Vec3::new(1.5, -0.5, 0.0));
        assert_eq!(floor.rect, [Vec2::ZERO, Vec2::new(0.25, 0.5)]);
    }

    /// Ground draws first, a piece per ground at each corner, the map's edges' corners too and no
    /// ground past them. Objects draw after, joined by their sides, their ground `under` them
    /// drawn as ground.
    #[test]
    fn ground_draws_between_tiles_and_objects_over_it() {
        let map = TileMap {
            columns: 16,
            rows: 4,
            tiles: vec!["~g".into(), "~#".into()],
            legend: vec![
                Tile::new('~', 0).joined(Joins::Turned, "", ""),
                Tile::new('g', 8).joined(Joins::Dual, "", ""),
                Tile::new('#', 32).joined(Joins::Sides, "", "g"),
            ]
            .into(),
            ..TileMap::default()
        };
        let cell = |sprite: &Sprite| {
            let at = sprite.rect[0] * Vec2::new(16.0, 4.0);
            (at.y as u32) * 16 + at.x as u32
        };
        let drawn: Vec<_> =
            sprites(&map, Mat4::IDENTITY, (Vec4::ONE, None), 0.0, Window::ALL).collect();
        let cells: Vec<_> = drawn
            .iter()
            .map(|(_, sprite, spot)| (cell(sprite), *spot))
            .collect();
        assert_eq!(drawn.len(), 13, "{cells:?}");
        // The top left corner has water down and right of it alone: the one-corner piece, turned
        // half round.
        assert_eq!(cells[0], (0, Spot::Corner([0, 0], 2)));
        assert_eq!(drawn[0].0.w_axis.truncate(), Vec3::ZERO);
        assert_eq!(drawn[0].0.x_axis.truncate(), Vec3::NEG_X);
        // The middle corner: water whole, then grass over its right side, the wall's ground.
        assert_eq!(cells[5], (4, Spot::Corner([1, 1], 0)));
        assert_eq!(cells[6], (8 + (2 | 8), Spot::Corner([1, 1], 0)));
        // The wall joins past the map's right and bottom edges.
        assert_eq!(cells[12], (32 + (2 | 4), Spot::Tile([1, 1])));
        assert_eq!(drawn[12].0.w_axis.truncate(), Vec3::new(1.5, -1.5, 0.0));
        let window = Window {
            columns: [1, 2],
            rows: [0, 1],
        };
        let seen = sprites(&map, Mat4::IDENTITY, (Vec4::ONE, None), 0.0, window);
        assert_eq!(
            seen.len(),
            2,
            "the corner up and left of 1, 0 alone, and no object"
        );
    }

    /// Walls draw row by row among the objects, whole and standing on their corners: over what they
    /// hide, and under what hangs on their own face. A view's rows below it reach as far as they
    /// rise.
    #[test]
    fn walls_hide_what_is_behind_them_and_not_what_is_on_them() {
        let map = TileMap {
            tiles: vec!["o".into(), "b".into(), " ".into()],
            legend: vec![
                Tile::new('#', 0).joined(Joins::Walls, "", ""),
                Tile::new('o', 16),
                Tile::new('b', 17).joined(Joins::Alone, "", "#"),
            ]
            .into(),
            ..TileMap::default()
        };
        // A tile across and two down.
        let described = Described {
            cells: SheetCells::from_parts(
                [[18 * 8, 3 * 16], [16, 32]].map(|[x, y]| [x, y]),
                (0, 9),
                (Some(1.0), 1.0),
                [0.0, -0.25],
                &["color".into()],
            ),
            normal: None,
            surface: None,
            packed: None,
        };
        let looks = (Vec4::ONE, Some(&described));
        let all = |window| sprites(&map, Mat4::IDENTITY, looks, 0.0, window);
        let drawn: Vec<_> = all(Window::ALL).collect();
        assert_eq!(all(Window::ALL).len(), drawn.len());
        let shown: Vec<Spot> = drawn.iter().map(|(_, _, spot)| *spot).collect();
        let (top, face) = ([0, 1], [0, 2]);
        let beside = |[column, row]: [i64; 2]| Spot::Corner([column + 1, row], 0);
        let expected = [
            Spot::Tile([0, 0]),
            Spot::Corner(top, 0),
            beside(top),
            Spot::Corner(face, 0),
            beside(face),
            Spot::Tile([0, 1]),
        ];
        assert_eq!(shown, expected);
        // The piece stands on the bottom of the wall's row, two tiles tall.
        let [low, high] =
            [-0.5, 0.5].map(|y| drawn[3].0.transform_point3(Vec3::new(0.0, y, 0.0)).y);
        assert_eq!([low, high], [-2.5, -0.5]);
        assert_eq!(drawn[3].1.rect, described.cells.rect(2));
        let first = Window {
            columns: [0, 2],
            rows: [0, 1],
        };
        let shown: Vec<Spot> = all(first).map(|(_, _, spot)| spot).collect();
        let below = [Spot::Corner(top, 0), beside(top), Spot::Tile([0, 1])];
        assert_eq!(shown[1..], below, "what stands a row below the view");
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
        let cell_at = |c, r, t| cell_of(&tile, c, r, t, 0);
        let shown = cell_at(3, 5, 0.0);
        assert!((8..12).contains(&shown));
        assert_eq!(cell_at(3, 5, 0.4), shown);
        assert_eq!(cell_at(3, 5, 0.6), shown + 4);
        assert_eq!(cell_at(3, 5, 1.1), shown);
        let picked: Vec<_> = (0..16).map(|column| cell_at(column, 0, 0.0)).collect();
        assert!((8..12).all(|cell| picked.contains(&cell)), "{picked:?}");
    }

    /// Glowing tiles draw their RGB times their glow with alpha kept, unlit at `Spot::Glows`,
    /// objects and `under` tiles alike; non-glowing tiles draw as before.
    #[test]
    fn glowing_tiles_draw_their_colors_times_their_glow() {
        let lava = Tile {
            glow: 3.0,
            ..Tile::new('!', 1)
        };
        let ember = Tile {
            glow: 2.0,
            ..Tile::new('e', 2)
        };
        let grate = Tile::new('g', 3).joined(Joins::Alone, "", "e");
        let map = TileMap {
            columns: 4,
            rows: 1,
            tiles: vec!["#!g".into()],
            legend: vec![Tile::new('#', 0).solid(), lava, ember, grate].into(),
            color: Vec4::new(0.5, 0.5, 0.5, 0.8),
            ..TileMap::default()
        };
        let tint = Vec4::new(0.8, 0.6, 0.4, 0.5);
        let base = map.color * tint;
        let drawn: Vec<_> = sprites(&map, Mat4::IDENTITY, (tint, None), 0.0, Window::ALL).collect();
        assert_eq!(drawn.len(), 4, "#, !, e under g, and g");
        assert_eq!(drawn[0].1.color, base);
        assert_eq!(drawn[0].2, Spot::Tile([0, 0]));
        assert_eq!(drawn[1].1.color, (base.truncate() * 3.0).extend(base.w));
        assert!(!drawn[1].1.lit);
        assert_eq!(drawn[1].2, Spot::Glows);
        assert_eq!(drawn[2].1.color, (base.truncate() * 2.0).extend(base.w));
        assert!(!drawn[2].1.lit);
        assert_eq!(drawn[2].2, Spot::Glows);
        assert_eq!(drawn[3].1.color, base);
        assert_eq!(drawn[3].2, Spot::Tile([2, 0]));
        for bad in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let tile = Tile {
                glow: bad,
                ..Tile::new('!', 1)
            };
            let sprite = Sprite {
                color: base,
                lit: true,
                ..Sprite::default()
            };
            assert_eq!(
                glowing(&tile, sprite, Spot::Tile([0, 0])),
                (sprite, Spot::Tile([0, 0]))
            );
        }
    }
}
