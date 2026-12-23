//! Tiles joined to their neighbors, as autotiling does: walls that connect by their sides, and
//! ground drawn on the dual grid, between tiles, so coasts round from a few pieces.

use crate::Reflect;

/// How a [`Tile`](crate::Tile) picks its cell by its neighbors.
///
/// - **Objects.** [`Alone`](Self::Alone) and [`Sides`](Self::Sides) tiles draw over their own
///   tile, after all ground. A neighbor joins a `Sides` tile when it's the tile's own character or
///   one of its `joins_with`. Past a [`TileMap`](crate::TileMap)'s edges, neighbors join, so a
///   map's edge shows no seam.
/// - **Ground.** [`Dual`](Self::Dual) and [`Turned`](Self::Turned) tiles are ground, drawn on the
///   dual grid: a piece at each corner where tiles meet, picked by which of the four tiles round
///   the corner have that ground. So 16 pieces, or 5 turned, make every edge and corner, where
///   the blob set takes 47. A tile that isn't ground stands on its `under` tile's ground, if
///   that's ground.
/// - **Stacking.** Grounds stack in legend order: a later ground draws over an earlier one, and
///   its pieces cover the tiles of every later ground too, so each ground's edges show the one
///   below it. `joins_with` doesn't apply to ground.
/// - **Walls.** [`Walls`](Self::Walls) are ground that stands. Their pieces rise over the row
///   behind, so they hide what stands there, and an object on a wall's own tile, `under` it, draws
///   over its face. The map says where a wall stands, not where its top shows.
/// - **Sets.** Each variant and frame of a joined tile is a set of cells, one after another: 1
///   for `Alone`, 16 for `Sides`, `Dual` and `Walls`, and 5 for `Turned`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum Joins {
    /// It draws its cell, whatever its neighbors.
    #[default]
    Alone,
    /// 16 cells, by which of the four beside it join: a bit each, 1 up, 2 right, 4 down and 8
    /// left. For walls, fences, roads and pipes.
    Sides,
    /// Ground of 16 pieces, one for each set of the four tiles round a corner that have it: a bit
    /// each, 1 up and left, 2 up and right, 4 down and left and 8 down and right. Piece 0 never
    /// draws. For ground whose edges aren't alike every way round, as cliffs lit from one side.
    Dual,
    /// Ground of 5 pieces, turned a quarter at a time to make Dual's 15: one corner's tile (up and
    /// left), two beside (both up), two across (up and left, down and right), three (all but down
    /// and right), and all four. For ground alike every way round, as coasts and grass.
    Turned,
    /// Dual's 16 pieces, each drawn whole, standing on its corner: for walls seen from above and in
    /// front, which show their top and their face. `gg art draw` makes them from a drawing's
    /// `walls`. The sheet needs a description, whose cells are taller than their tile.
    Walls,
}

impl Joins {
    /// Whether it's ground, drawn on the dual grid.
    pub(crate) fn ground(self) -> bool {
        matches!(self, Self::Dual | Self::Turned | Self::Walls)
    }
}
