//! Baked sheets as the engine draws them: where each cell lies inside its gutters and how it
//! stands on its tile, from the `.sheet` a bake writes beside its colors (ARCHITECTURE.md's Art).
//!
//! A texture loaded from `rocks.png` with `rocks.sheet` beside it is a baked sheet. Development
//! builds read the description through gg-api; a package holds it cooked, as [`SheetCells`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::codes;
use gg_core::math::{Mat4, Vec2, Vec3};
use gg_core::{Error, Result};
use gg_renderer::{Map, PackedSheet, Texture};
use serde::{Deserialize, Serialize};

/// The extension of a sheet's description.
pub(crate) const EXTENSION: &str = "sheet";

/// The most pixels a sheet or cell is across or down, matching Vulkan 1.4's texture limit.
const MOST_SHEET: u32 = 8192;

/// How a baked sheet's cells lie in it and stand where they're drawn: what the engine needs of a
/// `.sheet`.
///
/// Its fields lay out the even grid, which a trimmed sheet's texture holds only the boxes of
/// ([`packed`](Self::packed)).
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
    /// Whether it's pixel art, which its sprites sample by the nearest pixel.
    pub crisp: bool,
    /// Directions each model faces, a row each, counterclockwise from `front`.
    pub directions: u32,
    /// Where row 0 faces, in degrees counterclockwise from the ground's +X.
    pub front: f32,
    /// Its models and their clips, in their cells' order.
    pub names: Vec<NamedCells>,
    /// Where its maps' textures hold each cell, if they're trimmed.
    pub packed: Option<PackedCells>,
}

/// Where a trimmed sheet's textures hold its cells, as gg-api's `Packed` has it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PackedCells {
    /// The textures' size in pixels, across then down.
    pub size: [u32; 2],
    /// Each cell's box: its left, top, width and height in the cell, then the left and top of where
    /// the textures hold it. All 0 for a cell that shows nothing.
    pub cells: Vec<[u32; 6]>,
}

/// The cells of a sheet that show a model, or play one of its clips.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NamedCells {
    pub model: String,
    /// The clip's name, or empty for a model without any.
    pub clip: String,
    /// The first cell facing row 0.
    pub first: u32,
    /// The clip's cells, one after another.
    pub frames: u32,
    /// Cells from one direction's first to the next's.
    pub turn: u32,
    /// Cells a second.
    pub rate: f32,
    /// Whether the clip ends where it starts.
    pub loops: bool,
    /// Metres a second a walk or run goes forward at, played at its rate. 0 for any other.
    pub speed: f32,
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
            crisp: false,
            directions: 1,
            front: -90.0,
            names: Vec::new(),
            packed: None,
        }
    }

    /// The same cells, whose textures hold them as `packed` says: their size, and each cell's box, as
    /// gg-api's `Packed` has them.
    ///
    /// Fails with `asset.bad_sheet` for boxes that aren't one a cell, inside it and the textures.
    pub fn with_packed(
        self,
        name: &str,
        packed: Option<([u32; 2], Vec<[u32; 6]>)>,
    ) -> Result<Self> {
        let packed = packed.map(|(size, cells)| PackedCells { size, cells });
        let cells = Self { packed, ..self };
        cells.validate(name)?;
        Ok(cells)
    }

    /// The size of its maps' files in pixels: the even grid's, unless they're trimmed.
    pub fn texture_size(&self) -> [u32; 2] {
        self.packed.as_ref().map_or(self.size, |packed| packed.size)
    }

    /// Its trimmed textures' layout as drawing takes it. `None` for even ones, or for boxes
    /// [`validate`](Self::validate) refuses.
    #[doc(hidden)]
    pub fn layout(&self) -> Option<PackedSheet> {
        let packed = self.packed.as_ref()?;
        let sizes = [self.size, self.cell, packed.size];
        PackedSheet::new(sizes, (self.gutter, self.columns), &packed.cells)
    }

    /// The same cells, of pixel art if `crisp`.
    pub fn with_crisp(self, crisp: bool) -> Self {
        Self { crisp, ..self }
    }

    /// The same cells, named and facing `directions` directions, from `front` degrees on.
    ///
    /// Each of `names` is as gg-api's `Sheet::cells` gives it: its model and clip; its first cell,
    /// frames and cells a turn; its rate, whether it loops and its speed.
    pub fn with_names(
        self,
        (directions, front): (u32, f32),
        names: impl IntoIterator<Item = ([String; 2], [u32; 3], (f32, bool, f32))>,
    ) -> Self {
        let mut named = Vec::new();
        for ([model, clip], [first, frames, turn], (rate, loops, speed)) in names {
            named.push(NamedCells {
                model,
                clip,
                first,
                frames,
                turn,
                rate,
                loops,
                speed,
            });
        }
        Self {
            directions,
            front,
            names: named,
            ..self
        }
    }

    /// The cells `name` names: a clip's, `<model>/<clip>`'s, or a model's, whose first clip it is
    /// if it has any. The first in the sheet's order, among several.
    #[doc(hidden)]
    pub fn named(&self, name: &str) -> Option<&NamedCells> {
        let find = |is: &dyn Fn(&NamedCells) -> bool| self.names.iter().find(|named| is(named));
        find(&|named| !named.clip.is_empty() && named.clip == name)
            .or_else(|| find(&|named| named.model == name))
            .or_else(|| {
                let (model, clip) = name.split_once('/')?;
                find(&|named| named.model == model && named.clip == clip)
            })
    }

    /// Cells across and down the sheet's grid.
    #[doc(hidden)]
    pub fn grid(&self) -> [u32; 2] {
        let gutter = u64::from(self.gutter) * 2;
        let width = (u64::from(self.cell[0]) + gutter).max(1);
        let height = (u64::from(self.cell[1]) + gutter).max(1);
        let across = (u64::from(self.size[0]) / width)
            .min(u64::from(self.columns))
            .max(1);
        let down = (u64::from(self.size[1]) / height).max(1);
        [across as u32, down as u32]
    }

    /// The part of the sheet cell `cell` shows, inside its gutters, in texture coordinates. Past
    /// the sheet's last cell, its last.
    #[doc(hidden)]
    pub fn rect(&self, cell: u32) -> [Vec2; 2] {
        let [columns, rows] = self.grid().map(u64::from);
        let last = columns.saturating_mul(rows).saturating_sub(1);
        let cell = u64::from(cell).min(last);
        let gutter = u64::from(self.gutter);
        let width = u64::from(self.cell[0]) + 2 * gutter;
        let height = u64::from(self.cell[1]) + 2 * gutter;
        let at_x = (cell % columns)
            .saturating_mul(width)
            .saturating_add(gutter);
        let at_y = (cell / columns)
            .saturating_mul(height)
            .saturating_add(gutter);
        let size = Vec2::new(self.size[0].max(1) as f32, self.size[1].max(1) as f32);
        let least = Vec2::new(at_x as f32, at_y as f32);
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
        let [width, height] = self.cell.map(|side| side.max(1) as f32);
        // The square's middle and half its side, as shares of the cell from its top left.
        let pivot = self.tile_pivot();
        let middle = Vec2::new(0.5 + pivot[0], 0.5 - pivot[1]);
        let half = Vec2::new(0.5 / across, 0.5 / down);
        let [low, high] = [middle - half, middle + half].map(|at| at.clamp(Vec2::ZERO, Vec2::ONE));
        // Whole texels, as the square is: a cell's pivot puts it on a texel's edge.
        let texels = Vec2::new(width, height);
        let [low, high] = [low, high].map(|at| (at * texels).round() / texels);
        [least + (most - least) * low, least + (most - least) * high]
    }

    /// The pivot its cells stand on their tiles by. A cell as large as its tile fills it, wherever
    /// its sprites' feet are: standing on the tile's middle, it would hang half off.
    fn tile_pivot(&self) -> [f32; 2] {
        match self.tiles {
            [1.0, 1.0] => [0.0; 2],
            _ => self.pivot,
        }
    }

    /// The matrix that takes a sprite's unit square to its cell's place round its origin, in
    /// tiles: so the models' origin lands on the origin, and a cell of a tile's size on its tile.
    #[doc(hidden)]
    pub fn standing(&self) -> Mat4 {
        let [across, down] = self.tiles;
        let pivot = self.tile_pivot();
        let middle = Vec3::new(-pivot[0] * across, -pivot[1] * down, 0.0);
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
    /// Fails with `asset.bad_sheet` for bytes that aren't a valid cooked sheet.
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
        let cells: Self = ron::from_str(text).map_err(|error| {
            Error::new(
                codes::ASSET_BAD_SHEET,
                format!("sheet {name}'s cooking doesn't read"),
            )
            .with_source(error)
            .with_about(crate::registry::about_asset(name))
        })?;
        cells.validate(name)?;
        Ok(cells)
    }

    /// Like [`from_parts`](Self::from_parts), validating raw fields before building and checking
    /// the resulting [`SheetCells`].
    ///
    /// Fails with `asset.bad_sheet` for zero `columns`, non-positive or non-finite `tile`, or any
    /// field [`validate`](Self::validate) refuses.
    #[doc(hidden)]
    pub fn from_checked_parts(
        name: &str,
        [size, cell]: [[u32; 2]; 2],
        (gutter, columns): (u32, u32),
        (tile, span): (Option<f32>, f32),
        pivot: [f32; 2],
        maps: &[String],
    ) -> Result<Self> {
        let bad = |why: &str| {
            Error::new(
                codes::ASSET_BAD_SHEET,
                format!("sheet {name} is invalid: {why}"),
            )
            .with_about(crate::registry::about_asset(name))
        };
        if columns == 0 {
            return Err(bad("columns must be at least 1"));
        }
        if tile.is_some_and(|side| !side.is_finite() || side <= 0.0) {
            return Err(bad("tile must be finite and positive"));
        }
        let cells = Self::from_parts([size, cell], (gutter, columns), (tile, span), pivot, maps);
        cells.validate(name)?;
        Ok(cells)
    }

    /// Checks that dimensions, gutters, tiles and pivot are finite and fit within [`MOST_SHEET`].
    ///
    /// Fails with `asset.bad_sheet` if any field is out of range or overflows.
    #[doc(hidden)]
    pub fn validate(&self, name: &str) -> Result<()> {
        let bad = |why: &str| {
            Error::new(
                codes::ASSET_BAD_SHEET,
                format!("sheet {name} is invalid: {why}"),
            )
            .with_about(crate::registry::about_asset(name))
        };
        if !self
            .size
            .iter()
            .all(|&side| (1..=MOST_SHEET).contains(&side))
        {
            return Err(bad("size must be 1..=8192 pixels"));
        }
        if !self
            .cell
            .iter()
            .all(|&side| (1..=MOST_SHEET).contains(&side))
        {
            return Err(bad("cell size must be 1..=8192 pixels"));
        }
        if self.columns == 0 {
            return Err(bad("columns must be at least 1"));
        }
        let Some(double_gutter) = self.gutter.checked_mul(2) else {
            return Err(bad("gutter overflows"));
        };
        let Some(width) = self.cell[0].checked_add(double_gutter) else {
            return Err(bad("cell width with gutters overflows"));
        };
        let Some(height) = self.cell[1].checked_add(double_gutter) else {
            return Err(bad("cell height with gutters overflows"));
        };
        if width > self.size[0] || height > self.size[1] {
            return Err(bad("cell with gutters exceeds sheet size"));
        }
        let Some(row_width) = width.checked_mul(self.columns) else {
            return Err(bad("columns width overflows"));
        };
        if row_width > self.size[0] {
            return Err(bad("columns exceed sheet width"));
        }
        if !self
            .tiles
            .iter()
            .all(|&side| side.is_finite() && side > 0.0)
        {
            return Err(bad("tiles must be finite and positive"));
        }
        if !self.pivot.into_iter().all(f32::is_finite) {
            return Err(bad("pivot must be finite"));
        }
        let fits = |named: &NamedCells| {
            named.frames > 0 && named.rate.is_finite() && named.speed.is_finite()
        };
        if self.directions == 0 || !self.front.is_finite() || !self.names.iter().all(fits) {
            return Err(bad(
                "directions and a clip's frames must be at least 1, its rate, its speed and the \
                 front finite",
            ));
        }
        if self.packed.is_some() && self.layout().is_none() {
            return Err(bad(
                "packed boxes must be one a cell, inside it and the textures",
            ));
        }
        Ok(())
    }
}

/// A baked sheet's texture as drawing takes it: its cells and the textures of its maps.
#[derive(Clone, Debug, PartialEq)]
pub struct Described {
    pub cells: SheetCells,
    pub normal: Option<Texture>,
    pub surface: Option<Texture>,
    /// How each of the textures holds the cells, if they're trimmed ([`SheetCells::layout`]).
    pub packed: Option<Arc<PackedSheet>>,
}

impl Described {
    /// `cells` drawn by the maps of `normal` and `surface`.
    pub fn new(cells: SheetCells, normal: Option<Texture>, surface: Option<Texture>) -> Self {
        let packed = cells.layout().map(Arc::new);
        Self {
            cells,
            normal,
            surface,
            packed,
        }
    }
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

/// The colors of the sheet whose map `path` would be, `<name>.png` for `<name>.<map>.png`, and the
/// map's name. `None` for a file named without one.
pub fn colors_of(path: &Path) -> Option<(PathBuf, &str)> {
    let extension = path.extension()?.to_str()?;
    let (name, map) = path.file_stem()?.to_str()?.rsplit_once('.')?;
    let colors = path.with_file_name(format!("{name}.{extension}"));
    (!name.is_empty()).then_some((colors, map))
}

/// The map kind a sprite map file holds from its name: `<name>.normal.<ext>` or
/// `<name>.surface.<ext>`, case-insensitively, with a non-empty `<name>` and `<ext>`.
pub fn map_kind(path: &Path) -> Option<Map> {
    let _ext = path.extension()?;
    let stem = path.file_stem()?.to_str()?;
    let (base, suffix) = stem.rsplit_once('.')?;
    if base.is_empty() {
        return None;
    }
    if suffix.eq_ignore_ascii_case("normal") {
        Some(Map::Normal)
    } else if suffix.eq_ignore_ascii_case("surface") {
        Some(Map::MetallicRoughness)
    } else {
        None
    }
}

/// The normal map file beside surface map `path`: `<name>.normal.<ext>` for
/// `<name>.surface.<ext>`, or `None` if `path` isn't a surface map.
pub fn normal_beside(path: &Path) -> Option<PathBuf> {
    if map_kind(path) != Some(Map::MetallicRoughness) {
        return None;
    }
    let ext = path.extension()?.to_str()?;
    let stem = path.file_stem()?.to_str()?;
    let (base, _) = stem.rsplit_once('.')?;
    Some(path.with_file_name(format!("{base}.normal.{ext}")))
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

    /// Pixel art 16 by 16 at 16 pixels a metre, its feet at the bottom as a sprite's are, fills a
    /// tile instead of standing half a tile up.
    #[test]
    fn a_cell_of_a_tiles_size_fills_it() {
        let cells =
            SheetCells::from_parts([[18, 18], [16, 16]], (1, 1), (None, 1.0), [0.0, -0.5], &[]);
        assert_eq!(cells.standing(), Mat4::IDENTITY);
        assert_eq!(cells.floor(0), cells.rect(0));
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
        assert_eq!(
            map_kind(Path::new("art/cliffs.normal.png")),
            Some(Map::Normal)
        );
        assert_eq!(
            map_kind(Path::new("art/cliffs.NORMAL.PNG")),
            Some(Map::Normal)
        );
        assert_eq!(
            map_kind(Path::new("art/a.b.surface.jpg")),
            Some(Map::MetallicRoughness)
        );
        assert_eq!(
            normal_beside(Path::new("art/a.b.surface.jpg")),
            Some(PathBuf::from("art/a.b.normal.jpg"))
        );
        assert_eq!(normal_beside(Path::new("art/cliffs.normal.png")), None);
        for plain in [
            "art/cliffs.png",
            "art/normal.png",
            "art/.normal.png",
            "art/normal/cliffs.png",
            "art/cliffs.normal",
            "art/cliffs.normal.png.meta",
        ] {
            assert_eq!(map_kind(Path::new(plain)), None, "{plain}");
            assert_eq!(normal_beside(Path::new(plain)), None, "{plain}");
        }
    }

    #[test]
    fn from_cooked_rejects_invalid_fields() {
        let base = cliffs();
        let bad_cases = [
            (
                "gutter overflow",
                SheetCells {
                    gutter: u32::MAX / 2 + 1,
                    ..base.clone()
                },
            ),
            (
                "zero size",
                SheetCells {
                    size: [0, 0],
                    ..base.clone()
                },
            ),
            (
                "oversize sheet",
                SheetCells {
                    size: [MOST_SHEET + 1, 128],
                    ..base.clone()
                },
            ),
            (
                "zero cell",
                SheetCells {
                    cell: [0, 128],
                    ..base.clone()
                },
            ),
            (
                "zero columns",
                SheetCells {
                    columns: 0,
                    ..base.clone()
                },
            ),
            (
                "columns exceed width",
                SheetCells {
                    columns: 3,
                    ..base.clone()
                },
            ),
            (
                "cell with gutters exceeds height",
                SheetCells {
                    size: [136, 130],
                    ..base.clone()
                },
            ),
            (
                "NaN tiles",
                SheetCells {
                    tiles: [f32::NAN, 1.0],
                    ..base.clone()
                },
            ),
            (
                "non-positive tiles",
                SheetCells {
                    tiles: [0.0, 1.0],
                    ..base.clone()
                },
            ),
            (
                "infinite tiles",
                SheetCells {
                    tiles: [1.0, f32::INFINITY],
                    ..base.clone()
                },
            ),
            (
                "NaN pivot",
                SheetCells {
                    pivot: [f32::NAN, 0.0],
                    ..base.clone()
                },
            ),
            (
                "infinite pivot",
                SheetCells {
                    pivot: [0.0, f32::NEG_INFINITY],
                    ..base.clone()
                },
            ),
            (
                "overflowed columns times rows",
                SheetCells {
                    size: [u32::MAX, u32::MAX],
                    cell: [1, 1],
                    gutter: 0,
                    columns: u32::MAX,
                    ..base
                },
            ),
        ];
        for (label, cells) in bad_cases {
            let error = SheetCells::from_cooked("bad", &cells.cooked()).expect_err(label);
            assert_eq!(error.code(), codes::ASSET_BAD_SHEET, "{label}: {error}");
        }
        let maps = ["color"].map(String::from);
        let zero_cols = SheetCells::from_checked_parts(
            "bad",
            [[136, 272], [64, 128]],
            (2, 0),
            (Some(1.0), 1.0),
            [0.0, 0.0],
            &maps,
        )
        .expect_err("zero columns refused");
        assert_eq!(zero_cols.code(), codes::ASSET_BAD_SHEET);
        for bad_tile in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            let err = SheetCells::from_checked_parts(
                "bad",
                [[136, 272], [64, 128]],
                (2, 2),
                (Some(bad_tile), 1.0),
                [0.0, 0.0],
                &maps,
            )
            .expect_err("invalid tile refused");
            assert_eq!(err.code(), codes::ASSET_BAD_SHEET);
        }
    }

    #[test]
    fn grid_and_rect_do_not_overflow() {
        let base = cliffs();
        let gutter_overflow = SheetCells {
            gutter: u32::MAX / 2 + 1,
            ..base.clone()
        };
        assert_eq!(gutter_overflow.grid(), [1, 1]);
        let [least, most] = gutter_overflow.rect(0);
        assert!(least.is_finite() && most.is_finite());

        let zero_size = SheetCells {
            size: [0, 0],
            cell: [0, 0],
            gutter: 0,
            columns: 0,
            ..base.clone()
        };
        assert_eq!(zero_size.grid(), [1, 1]);
        assert_eq!(zero_size.rect(0), [Vec2::ZERO, Vec2::ZERO]);

        let huge_grid = SheetCells {
            size: [u32::MAX, u32::MAX],
            cell: [1, 1],
            gutter: 0,
            columns: u32::MAX,
            ..base
        };
        assert_eq!(huge_grid.grid(), [u32::MAX, u32::MAX]);
        for cell in [0, 10, u32::MAX] {
            let [least, most] = huge_grid.rect(cell);
            assert!(least.is_finite() && most.is_finite(), "cell {cell}");
        }
    }
}
