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
/// - **Sets.** Each variant and frame of a joined tile is a set of cells, one after another: 1
///   for `Alone`, 16 for `Sides` and `Dual`, and 5 for `Turned`.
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
}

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

impl Joins {
    /// The cells of each variant and frame: 1, 16, or 5.
    pub(crate) fn looks(self) -> u32 {
        match self {
            Self::Alone => 1,
            Self::Sides | Self::Dual => 16,
            Self::Turned => 5,
        }
    }

    /// Whether it's ground, drawn on the dual grid.
    pub(crate) fn ground(self) -> bool {
        matches!(self, Self::Dual | Self::Turned)
    }

    /// The cell, of [`looks`](Self::looks), of an object whose neighbors `joined` says join it, by
    /// their column and row from it, rows down. Ground's is its whole piece.
    pub(crate) fn cell(self, joined: impl Fn(i32, i32) -> bool) -> u32 {
        match self {
            Self::Alone => 0,
            Self::Sides => {
                let sides = [(0, -1), (1, 0), (0, 1), (-1, 0)];
                (0..4).zip(sides).fold(0, |cell, (bit, (dx, dy))| {
                    cell | u32::from(joined(dx, dy)) << bit
                })
            }
            Self::Dual | Self::Turned => self.whole(),
        }
    }

    /// Ground's piece for a corner whose tiles `corners` says have it, as [`Dual`](Self::Dual)'s
    /// bits, and the quarters it turns clockwise. `None` for no corners, or for an object.
    pub(crate) fn piece(self, corners: u8) -> Option<(u32, u8)> {
        let corners = corners & 15;
        match self {
            _ if corners == 0 => None,
            Self::Dual => Some((u32::from(corners), 0)),
            Self::Turned => {
                let (piece, quarters) = TURNS[usize::from(corners)];
                Some((u32::from(piece), quarters))
            }
            Self::Alone | Self::Sides => None,
        }
    }

    /// The cell of a tile every neighbor joins: its middle, as a tile under another shows.
    pub(crate) fn whole(self) -> u32 {
        match self {
            Self::Alone => 0,
            Self::Sides | Self::Dual => 15,
            Self::Turned => 4,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Sides read up, right, down and left as bits 1, 2, 4 and 8.
    #[test]
    fn sides_make_16_cells() {
        assert_eq!(Joins::Sides.cell(|dx, dy| (dx, dy) == (0, -1)), 1);
        assert_eq!(Joins::Sides.cell(|dx, _| dx == -1), 8);
        assert_eq!(Joins::Sides.cell(|dx, dy| dx == 0 || dy == 0), 15);
        assert_eq!(Joins::Sides.whole(), 15);
    }

    /// Turned pieces make every set of corners, each turned from its piece.
    #[test]
    fn five_pieces_turn_into_fifteen() {
        assert_eq!(Joins::Turned.piece(0), None);
        assert_eq!(Joins::Dual.piece(0b0110), Some((6, 0)));
        for corners in 1..16u8 {
            let (piece, quarters) = Joins::Turned.piece(corners).expect("a piece");
            let mut made = TURNED[piece as usize];
            (0..quarters).for_each(|_| made = turned(made));
            assert_eq!(made, corners, "{corners:04b}");
        }
        // Up right alone is up left's piece, turned a quarter clockwise.
        assert_eq!(Joins::Turned.piece(2), Some((0, 1)));
        // Both down is both up's, turned half round.
        assert_eq!(Joins::Turned.piece(4 | 8), Some((1, 2)));
        assert_eq!(Joins::Turned.piece(15), Some((4, 0)));
    }
}
