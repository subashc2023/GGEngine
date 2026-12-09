//! Baked sheets as the engine draws them: where each cell lies inside its gutters and how it
//! stands on its tile, from the `.sheet` a bake writes beside its colors (ARCHITECTURE.md's Art).
//!
//! A texture loaded from `rocks.png` with `rocks.sheet` beside it is a baked sheet. Development
//! builds read the description through gg-api; a package holds it cooked, as [`SheetCells`].

use std::path::{Path, PathBuf};

use crate::codes;
use gg_core::math::{Mat4, Vec2, Vec3};
use gg_core::{Error, Result};
use gg_renderer::Texture;
use serde::{Deserialize, Serialize};

/// The extension of a sheet's description.
pub(crate) const EXTENSION: &str = "sheet";

/// How a baked sheet's cells lie in it and stand where they're drawn: what the engine needs of a
/// `.sheet`.
///
/// Cells count row by row across the sheet's grid, `columns` across, from its top left. A sheet
/// of one direction a model has model `n` as its cell `n`; a model of several has a cell per
/// direction, down.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SheetCells {
    /// The sheet's size in pixels, across then down.
    pub size: [u32; 2],
    /// A cell's size in pixels, across then down, without its gutters.
    pub cell: [u32; 2],
    /// Pixels round each cell that repeat its edge, so a linear sampler's mipmaps don't bleed.
    pub gutter: u32,
    /// Cells across the sheet.
    pub columns: u32,
    /// Tiles a cell spans, across then down: its pixels at the look's pixels a metre, over the
    /// tile's side.
    pub tiles: [f32; 2],
    /// Where the models' origin is in a cell, from -0.5 to 0.5, across then up, as a
    /// [`Billboard`](crate::Billboard)'s pivot. A tile's piece has its ground square's middle
    /// there.
    pub pivot: [f32; 2],
    /// Whether the sheet has a normal map, `<name>.normal.png`.
    pub normal: bool,
    /// Whether it has a surface map, `<name>.surface.png`.
    pub surface: bool,
}

impl SheetCells {
    /// A sheet's cells from its description's fields, as gg-api's `Sheet` holds them.
    ///
    /// `tile` is the side in metres of the ground's square that framed each cell, `None` for
    /// cells framed round their pivot, which then take a tile to be a metre. `span` is metres a
    /// cell spans across. `maps` names the maps drawn.
    pub fn from_parts(
        [size, cell]: [[u32; 2]; 2],
        (gutter, columns): (u32, u32),
        (tile, span): (Option<f32>, f32),
        pivot: [f32; 2],
        maps: &[String],
    ) -> Self {
        let tile = tile.filter(|side| side.is_finite() && *side > 0.0);
        let across = span / tile.unwrap_or(1.0);
        let down = across * cell[1] as f32 / cell[0].max(1) as f32;
        let has = |map: &str| maps.iter().any(|named| named == map);
        Self {
            size,
            cell,
            gutter,
            columns: columns.max(1),
            tiles: [across, down],
            pivot,
            normal: has("normal"),
            surface: has("surface"),
        }
    }

    /// Cells across and down the sheet's grid.
    pub(crate) fn grid(&self) -> [u32; 2] {
        let [width, height] = self.cell.map(|side| side + 2 * self.gutter);
        let down = self.size[1] / height.max(1);
        [
            self.columns.min(self.size[0] / width.max(1)).max(1),
            down.max(1),
        ]
    }

    /// The part of the sheet cell `cell` shows, inside its gutters, in texture coordinates. Past
    /// the sheet's last cell, its last.
    #[doc(hidden)]
    pub fn rect(&self, cell: u32) -> [Vec2; 2] {
        let [columns, rows] = self.grid();
        let cell = cell.min(columns * rows - 1);
        let [width, height] = self.cell.map(|side| side + 2 * self.gutter);
        let at = [cell % columns * width, cell / columns * height].map(|at| at + self.gutter);
        let size = Vec2::new(self.size[0] as f32, self.size[1] as f32);
        let least = Vec2::new(at[0] as f32, at[1] as f32);
        let most = least + Vec2::new(self.cell[0] as f32, self.cell[1] as f32);
        [least / size, most / size]
    }

    /// The part of cell `cell` that is its ground square, a tile round its origin, in texture
    /// coordinates: what a ground's piece draws, since nothing rises above it.
    ///
    /// A ground piece drawn whole ends its square inside its sprite, at a texel's edge. A pixel
    /// whose centre falls on that edge then samples the clear texel above the square, while the
    /// piece behind leaves it out as its sprite's own edge: a line of the clear color between
    /// rows, as a view zoomed out shows. Cropped, pieces meet at their sprites' edges, which
    /// rasterization shares out exactly.
    #[doc(hidden)]
    pub fn floor(&self, cell: u32) -> [Vec2; 2] {
        let [least, most] = self.rect(cell);
        let [across, down] = self.tiles.map(|tiles| tiles.max(f32::EPSILON));
        let [width, height] = self.cell.map(|side| side as f32);
        // The square's middle and half its side, as shares of the cell from its top left.
        let middle = Vec2::new(0.5 + self.pivot[0], 0.5 - self.pivot[1]);
        let half = Vec2::new(0.5 / across, 0.5 / down);
        let [low, high] = [middle - half, middle + half].map(|at| at.clamp(Vec2::ZERO, Vec2::ONE));
        // Whole texels, as the square is: a cell's pivot puts it on a texel's edge.
        let texels = Vec2::new(width, height);
        let [low, high] = [low, high].map(|at| (at * texels).round() / texels);
        [least + (most - least) * low, least + (most - least) * high]
    }

    /// The matrix that takes a sprite's unit square to its cell's place round its origin, in
    /// tiles: so the models' origin lands on the origin.
    #[doc(hidden)]
    pub fn standing(&self) -> Mat4 {
        let [across, down] = self.tiles;
        let middle = Vec3::new(-self.pivot[0] * across, -self.pivot[1] * down, 0.0);
        Mat4::from_translation(middle) * Mat4::from_scale(Vec3::new(across, down, 1.0))
    }

    /// The description as a package holds it.
    pub fn cooked(&self) -> Vec<u8> {
        ron::to_string(self)
            .expect("sheet cells serialize")
            .into_bytes()
    }

    /// A description a package holds, as [`cooked`](Self::cooked) wrote it.
    ///
    /// Fails with `asset.bad_sheet` for bytes that aren't one.
    #[doc(hidden)]
    pub fn from_cooked(name: &str, bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes).map_err(|error| {
            Error::new(
                codes::ASSET_BAD_SHEET,
                format!("sheet {name}'s cooking isn't UTF-8"),
            )
            .with_source(error)
            .with_about(crate::registry::about_asset(name))
        })?;
        ron::from_str(text).map_err(|error| {
            Error::new(
                codes::ASSET_BAD_SHEET,
                format!("sheet {name}'s cooking doesn't read"),
            )
            .with_source(error)
            .with_about(crate::registry::about_asset(name))
        })
    }
}

/// A baked sheet's texture as drawing takes it: its cells and the textures of its maps.
#[derive(Clone, Debug, PartialEq)]
pub struct Described {
    pub cells: SheetCells,
    pub normal: Option<Texture>,
    pub surface: Option<Texture>,
}

/// The description beside the colors at `path`, `<name>.sheet` beside `<name>.png`.
pub fn beside(path: &Path) -> PathBuf {
    path.with_extension(EXTENSION)
}

/// The file of map `map` of the sheet whose colors are at `path`: `<name>.<map>.png`.
pub fn map_of(path: &Path, map: &str) -> PathBuf {
    let extension = path.extension().and_then(|it| it.to_str()).unwrap_or("png");
    path.with_extension(format!("{map}.{extension}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sheet of 64 by 128 cells in gutters of 2, two across, as a cliff's are.
    fn cliffs() -> SheetCells {
        let maps = ["color", "normal", "surface"].map(String::from);
        SheetCells::from_parts(
            [[136, 264], [64, 128]],
            (2, 2),
            (Some(1.0), 1.0),
            [0.0, -0.25],
            &maps,
        )
    }

    #[test]
    fn cells_lie_inside_their_gutters_row_by_row() {
        let cells = cliffs();
        assert_eq!(cells.grid(), [2, 2]);
        assert_eq!(cells.tiles, [1.0, 2.0]);
        assert!(cells.normal && cells.surface);
        let [least, most] = cells.rect(3);
        assert_eq!(least * Vec2::new(136.0, 264.0), Vec2::new(70.0, 134.0));
        assert_eq!(most * Vec2::new(136.0, 264.0), Vec2::new(134.0, 262.0));
        assert_eq!(cells.rect(9), cells.rect(3), "past the last cell, the last");
    }

    /// A cliff's ground square sits on its origin, and what rises stands above it.
    #[test]
    fn a_tall_cell_stands_on_its_origin() {
        let standing = cliffs().standing();
        let bottom = standing.transform_point3(Vec3::new(0.0, -0.5, 0.0));
        let top = standing.transform_point3(Vec3::new(0.0, 0.5, 0.0));
        assert_eq!([bottom.y, top.y], [-0.5, 1.5]);
    }

    /// A cliff cell's floor is its bottom 64 rows: its ground square.
    #[test]
    fn a_floor_is_the_ground_square() {
        let cells = cliffs();
        let size = Vec2::new(136.0, 264.0);
        let [least, most] = cells.floor(3);
        assert_eq!(least * size, Vec2::new(70.0, 198.0));
        assert_eq!(most * size, Vec2::new(134.0, 262.0));
    }

    #[test]
    fn cooked_cells_read_back() {
        let cells = cliffs();
        let read = SheetCells::from_cooked("cliffs", &cells.cooked()).expect("reads");
        assert_eq!(read, cells);
        assert!(SheetCells::from_cooked("cliffs", b"(").is_err());
    }

    #[test]
    fn maps_sit_beside_the_colors() {
        let path = Path::new("art/cliffs.png");
        assert_eq!(beside(path), Path::new("art/cliffs.sheet"));
        assert_eq!(map_of(path, "normal"), Path::new("art/cliffs.normal.png"));
    }
}
