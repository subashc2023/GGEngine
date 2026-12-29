//! Trims sheets: their PNGs hold only the boxes of their cells where something shows
//! ([`gg_api::Packed`]), and the engine draws each where its even cell had it.
//!
//! A sheet's cells are as large as the largest pose in it, so most of an even sheet is empty.
//! Trimming is the last step of a recipe and of a plain bake or drawing. Every earlier step works on
//! the even grid, and [`Picture::read`] gives a trimmed map back as its even grid, so whatever reads
//! a finished sheet sees the grid too.
//!
//! - What shows in any map is taken out to whole texels of the second mip, which is as deep as
//!   drawing samples a sheet. The box is that and a pixel more round it: as far as a filter still
//!   blends some of it in.
//! - A piece is what shows and a clear texel of that mip round it, or its cell's gutters beside it.
//!   Pieces start at whole blocks of 4 pixels, so none shares a compressed block, and
//!   at even pixels of the even grid, so the second mip is the even sheet's. Cells alike share one.
//! - A tile's box holds its whole ground square, by which tiles join.
//! - A sheet stays even where that saves less than a quarter, or it's small. So does one of a cell, which
//!   pictures, masks and models show whole; a strip, which goes round by a repeating sampler; and one whose cells are as
//!   large as a tile, whose joins filter across cells.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use gg_api::{Failure, Packed, Sheet};

use crate::codes;
use crate::pixel::{self, Picture};

/// A texel's side at the second mip, in pixels.
const TEXEL: i64 = 2;

const GUTTER: i64 = Packed::GUTTER as i64;

/// What pieces are aligned to, in pixels: a compressed block's side.
const BLOCK: i64 = 4;

/// The most pixels a sheet is across or down, as the baker holds it.
const MOST: u32 = 8192;

/// The least pixels of a sheet worth trimming, 256 by 256: some 90 KB of the GPU's memory a map.
const LEAST: u64 = 1 << 16;

/// The widths tried for the PNGs, in eighths of a square's of the pieces' area.
const WIDTHS: std::ops::RangeInclusive<u64> = 6..=20;

/// Trims the sheet at `sheet`, a path without its extension, where that saves enough. Returns
/// whether it did.
///
/// # Errors
///
/// - As its description and maps read, and as they're written.
/// - `pixel.size`: a map isn't the size its description says.
pub fn trim(sheet: &Path) -> Result<bool, Failure> {
    let description = sheet.with_added_extension(Sheet::EXTENSION);
    let described = Sheet::read(&description)?;
    if described.packed.is_some() || kept_even(&described) {
        return Ok(false);
    }
    let mut maps = Vec::with_capacity(described.maps.len());
    for map in &described.maps {
        let path = file(sheet, map);
        let picture = Picture::read(&path)?;
        if picture.size != described.size {
            return Err(sized(&path, picture.size, described.size));
        }
        maps.push((map.as_str(), path, picture));
    }
    let pictures: Vec<(&str, &Picture)> = (maps.iter())
        .map(|(map, _, picture)| (*map, picture))
        .collect();
    let Some((packed, pictures)) = pack(&described, &pictures) else {
        return Ok(false);
    };
    let described = Sheet {
        packed: Some(packed),
        ..described.clone()
    };
    let text = described.text();
    // Its boxes would take more than a description may hold.
    if text.len() as u64 > Sheet::MOST_BYTES {
        return Ok(false);
    }
    // Before its maps, for a running game to read it as they change.
    pixel::write(&description, text.as_bytes())?;
    for ((_, path, _), picture) in maps.iter().zip(&pictures) {
        picture.write(path)?;
    }
    Ok(true)
}

/// Writes the trimmed sheet whose map the picture at `picture` is as its even grid again.
///
/// Its files can then be edited in place. Returns its path without an extension, for [`trim`] once
/// they are, or `None` for a picture of no such sheet.
///
/// # Errors
///
/// - As its description and maps read, and as they're written.
pub fn spread(picture: &Path) -> Result<Option<PathBuf>, Failure> {
    let Some((sheet, described)) = trimmed(picture)? else {
        return Ok(None);
    };
    let maps = described.maps.iter().map(|map| {
        let path = file(&sheet, map);
        Ok((Picture::read(&path)?, path))
    });
    let maps = maps.collect::<Result<Vec<_>, Failure>>()?;
    let even = Sheet {
        packed: None,
        ..described
    };
    let description = sheet.with_added_extension(Sheet::EXTENSION);
    pixel::write(&description, even.text().as_bytes())?;
    for (picture, path) in &maps {
        picture.write(path)?;
    }
    Ok(Some(sheet))
}

/// The files that [`spread`] writes for the picture at `picture`.
///
/// # Errors
///
/// - As the sheet's description reads.
pub(crate) fn files(picture: &Path) -> Result<Vec<PathBuf>, Failure> {
    let Some((sheet, described)) = trimmed(picture)? else {
        return Ok(Vec::new());
    };
    let maps = described.maps.iter().map(|map| file(&sheet, map));
    let description = sheet.with_added_extension(Sheet::EXTENSION);
    Ok(maps.chain([description]).collect())
}

/// A copy of the picture at `path` in `folder` for a program that knows no sheets: a trimmed sheet's
/// map as its even grid. `None` for any other file, which such a program reads as it is.
///
/// # Errors
///
/// - As the sheet and its map read, and as the copy is written.
pub fn even_copy(path: &Path, folder: &Path) -> Result<Option<PathBuf>, Failure> {
    if !path.is_file() || trimmed(path)?.is_none() {
        return Ok(None);
    }
    let picture = Picture::read(path)?;
    std::fs::create_dir_all(folder).map_err(|error| {
        let message = format!("can't make {}: {error}", folder.display());
        Failure::new(codes::PIXEL_WRITE, message)
    })?;
    // Two sheets may share a name in two folders.
    let folder_of = path.parent().unwrap_or(Path::new(""));
    let hash = gg_sha256::sha256(folder_of.to_string_lossy().as_bytes());
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let copy = folder.join(format!("{}-{name}", &hash[..8]));
    picture.write(&copy)?;
    Ok(Some(copy))
}

/// Where map `map` of the sheet at `sheet` is.
fn file(sheet: &Path, map: &str) -> PathBuf {
    match map {
        "color" => sheet.with_added_extension("png"),
        map => sheet.with_added_extension(format!("{map}.png")),
    }
}

fn sized(path: &Path, is: [u32; 2], says: [u32; 2]) -> Failure {
    let message = format!(
        "{} is {}×{} pixels, not the {}×{} its sheet says: bake it again",
        path.display(),
        is[0],
        is[1],
        says[0],
        says[1]
    );
    Failure::new(codes::PIXEL_SIZE, message)
}

/// The trimmed sheet whose map the picture at `path` is, by its path without its extension. `None` for
/// a picture of no such sheet.
///
/// # Errors
///
/// - As the sheet's description reads.
pub fn trimmed(path: &Path) -> Result<Option<(PathBuf, Sheet)>, Failure> {
    let sheet = sheet_of(path)?;
    let trimmed = sheet.filter(|(_, sheet, _)| sheet.packed.is_some());
    Ok(trimmed.map(|(path, sheet, _)| (path, sheet)))
}

/// The sheet whose map the picture at `path` is, by its path without its extension, and the map.
/// `None` for a picture of no sheet.
///
/// # Errors
///
/// - As the sheet's description reads.
fn sheet_of(path: &Path) -> Result<Option<(PathBuf, Sheet, String)>, Failure> {
    if path.extension().is_none_or(|extension| extension != "png") {
        return Ok(None);
    }
    let stem = path.with_extension("");
    let own = stem.with_added_extension(Sheet::EXTENSION);
    if own.is_file() {
        return Ok(Some((stem, Sheet::read(&own)?, "color".to_owned())));
    }
    let Some(map) = stem.extension().and_then(|map| map.to_str()) else {
        return Ok(None);
    };
    let (sheet, map) = (stem.with_extension(""), map.to_owned());
    let described = sheet.with_added_extension(Sheet::EXTENSION);
    if !described.is_file() {
        return Ok(None);
    }
    let described = Sheet::read(&described)?;
    let has = described.maps.contains(&map);
    Ok(has.then_some((sheet, described, map)))
}

/// `picture`, read from `path`, as the even grid if it's a trimmed sheet's map.
pub(crate) fn evened(path: &Path, picture: Picture) -> Result<Picture, Failure> {
    match sheet_of(path)? {
        Some((_, sheet, map)) if sheet.packed.is_some() => {
            let even = (picture.size == sheet.held()).then(|| sheet.evened(&map, &picture.pixels));
            let Some(pixels) = even.flatten() else {
                return Err(sized(path, picture.size, sheet.held()));
            };
            let size = sheet.size;
            Ok(Picture { size, pixels })
        }
        _ => Ok(picture),
    }
}

/// Whether `sheet` stays even whatever its pixels are: it's small, it has one cell, it's a strip, or its
/// cells are as large as a tile.
fn kept_even(sheet: &Sheet) -> bool {
    let [columns, rows] = sheet.grid();
    // As `SheetCells::tiles` has a cell's tiles across.
    let across = sheet.span / sheet.tile.unwrap_or(1.0);
    let fills = across == 1.0 && sheet.cell[0] == sheet.cell[1];
    let small = u64::from(sheet.size[0]) * u64::from(sheet.size[1]) < LEAST;
    small || u64::from(columns) * u64::from(rows) < 2 || sheet.repeats.is_some() || fills
}

/// The part of a tile's cell that is its ground square: least then most, in pixels of the cell,
/// as gg-world's `SheetCells::floor` crops it.
fn ground(sheet: &Sheet) -> Option<[u32; 4]> {
    let across = sheet.span / sheet.tile?;
    let [width, height] = sheet.cell.map(|side| side as f32);
    let down = across * height / width;
    let (x, y) = (0.5 + sheet.pivot[0], 0.5 - sheet.pivot[1]);
    let side = |at: f32, half: f32, side: f32| {
        [at - half, at + half].map(|at| (at.clamp(0.0, 1.0) * side).round() as u32)
    };
    let [left, right] = side(x, 0.5 / across, width);
    let [top, bottom] = side(y, 0.5 / down, height);
    Some([left, top, right, bottom])
}

/// Whether map `map`'s pixels show by their own alpha: normals and surfaces show where colors do.
fn shows(map: &str) -> bool {
    !matches!(map, "normal" | "surface")
}

fn texel(picture: &Picture, x: u32, y: u32) -> [u8; 4] {
    let at = (y as usize * picture.size[0] as usize + x as usize) * 4;
    let texel = &picture.pixels[at..at + 4];
    [texel[0], texel[1], texel[2], texel[3]]
}

/// What `sheet`'s cell at pixel `at` shows in any map: least then most, in pixels of the cell, a
/// tile's ground square whole. `None` for a cell that shows nothing.
fn shown(sheet: &Sheet, maps: &[(&str, &Picture)], at: [u32; 2]) -> Option<[u32; 4]> {
    let [across, down] = sheet.cell;
    let round = |a: [u32; 4], b: [u32; 4]| {
        [
            a[0].min(b[0]),
            a[1].min(b[1]),
            a[2].max(b[2]),
            a[3].max(b[3]),
        ]
    };
    let mut found: Option<[u32; 4]> = None;
    for (_, picture) in maps.iter().filter(|(map, _)| shows(map)) {
        for y in 0..down {
            let row = (at[1] + y) as usize * picture.size[0] as usize + at[0] as usize;
            let row = &picture.pixels[row * 4..(row + across as usize) * 4];
            let opaque = |texel: &[u8; 4]| texel[3] > 0;
            let texels = row.as_chunks::<4>().0;
            let Some(first) = texels.iter().position(opaque) else {
                continue;
            };
            let last = texels.iter().rposition(opaque).unwrap_or(first);
            let line = [first as u32, y, last as u32 + 1, y + 1];
            found = Some(found.map_or(line, |found| round(found, line)));
        }
    }
    let found = found?;
    Some(ground(sheet).map_or(found, |ground| round(found, ground)))
}

/// What shows of a cell and the pixels round it, as every map holds them.
struct Piece {
    size: [u32; 2],
    /// Each map's pixels, one map after another.
    pixels: Vec<u8>,
}

/// A cell that shows something: its box in the cell, its piece, and where the box's top left is in it.
struct Boxed {
    boxed: [u32; 4],
    piece: usize,
    inset: [u32; 2],
}

/// `sheet`'s `maps`, by name, trimmed: where the boxes lie, and each map's PNG. `None` where that
/// saves less than a quarter of the sheet, or a side would be past 8,192 pixels.
///
/// The same maps give the same pixels on every platform.
pub fn pack(sheet: &Sheet, maps: &[(&str, &Picture)]) -> Option<(Packed, Vec<Picture>)> {
    let [columns, rows] = sheet.grid();
    let mut pieces: Vec<Piece> = Vec::new();
    // By their size and pixels, the piece of each kind of cell.
    let mut known: HashMap<([u32; 2], Vec<u8>), usize> = HashMap::new();
    let mut cells: Vec<Option<Boxed>> = Vec::new();
    for cell in 0..columns * rows {
        let at = sheet.cell_at(cell);
        let Some(shown) = shown(sheet, maps, at) else {
            cells.push(None);
            continue;
        };
        let gutter = i64::from(sheet.gutter);
        // Along each axis, in pixels of the even grid: the box, then its piece.
        let start = at.map(i64::from);
        let end = [0, 1].map(|axis| start[axis] + i64::from(sheet.cell[axis]));
        let spans = [0, 1].map(|axis| {
            let texels = |at: i64| at.div_euclid(TEXEL) * TEXEL;
            let (start, end) = (start[axis], end[axis]);
            let least = texels(start + i64::from(shown[axis]));
            let most = texels(start + i64::from(shown[axis + 2]) + TEXEL - 1);
            let (low, high) = ((least - 1).max(start), (most + 1).min(end));
            // Past its cell's edge, its gutter.
            let past = |touches: bool| if touches { GUTTER } else { 0 };
            let from = texels((least - TEXEL).min(low - past(low == start)));
            let to = (most + TEXEL).max(high + past(high == end));
            let to = from + (to - from + BLOCK - 1).div_euclid(BLOCK) * BLOCK;
            [low, high, from, to]
        });
        let [[left, right, from_x, to_x], [top, bottom, from_y, to_y]] = spans;
        let size = [to_x - from_x, to_y - from_y].map(|side| side as u32);
        let mut pixels = Vec::with_capacity(size[0] as usize * size[1] as usize * 4 * maps.len());
        for (_, picture) in maps {
            for y in from_y..to_y {
                for x in from_x..to_x {
                    // Past the cell's own gutter, the gutter's edge again.
                    let x = x.clamp(start[0] - gutter, end[0] + gutter - 1);
                    let y = y.clamp(start[1] - gutter, end[1] + gutter - 1);
                    pixels.extend(texel(picture, x as u32, y as u32));
                }
            }
        }
        let boxed = [left - start[0], top - start[1], right - left, bottom - top];
        let boxed = boxed.map(|side| side as u32);
        let inset = [left - from_x, top - from_y].map(|at| at as u32);
        let piece = *(known.entry((size, pixels))).or_insert_with_key(|(size, pixels)| {
            pieces.push(Piece {
                size: *size,
                pixels: pixels.clone(),
            });
            pieces.len() - 1
        });
        cells.push(Some(Boxed {
            boxed,
            piece,
            inset,
        }));
    }
    let sizes: Vec<[u32; 2]> = pieces.iter().map(|piece| piece.size).collect();
    let (size, places) = shelve(&sizes)?;
    let area = |[across, down]: [u32; 2]| u64::from(across) * u64::from(down);
    if area(size) * 4 > area(sheet.size) * 3 {
        return None;
    }
    let packed = Packed {
        size,
        cells: (cells.iter())
            .map(|cell| match cell {
                Some(cell) => {
                    let [left, top, wide, tall] = cell.boxed;
                    let [x, y] = places[cell.piece];
                    [left, top, wide, tall, x + cell.inset[0], y + cell.inset[1]]
                }
                None => [0; 6],
            })
            .collect(),
    };
    let pictures = maps.iter().enumerate().map(|(index, (map, _))| {
        let mut pixels = Sheet::clear(map).repeat(area(size) as usize);
        for (piece, &[x, y]) in pieces.iter().zip(&places) {
            let row = piece.size[0] as usize * 4;
            let whole = row * piece.size[1] as usize;
            let own = &piece.pixels[index * whole..(index + 1) * whole];
            for (line, held) in own.chunks_exact(row).enumerate() {
                let at = ((y as usize + line) * size[0] as usize + x as usize) * 4;
                pixels[at..at + row].copy_from_slice(held);
            }
        }
        Picture { size, pixels }
    });
    let pictures = pictures.collect();
    Some((packed, pictures))
}

/// Lays pieces of `sizes` on shelves: the sheet's size, and each piece's top left. `None` if none of
/// the widths tried holds them within [`MOST`].
///
/// The tallest go first, each on the first shelf with room. Of the widths tried, the one of the
/// least area wins, then of the least longest side, then the narrowest.
fn shelve(sizes: &[[u32; 2]]) -> Option<([u32; 2], Vec<[u32; 2]>)> {
    let mut order: Vec<usize> = (0..sizes.len()).collect();
    order.sort_by_key(|&at| {
        let [across, down] = sizes[at];
        (std::cmp::Reverse((down, across)), at)
    });
    let area: u64 = (sizes.iter())
        .map(|&[across, down]| u64::from(across) * u64::from(down))
        .sum();
    let widest = sizes.iter().map(|size| size[0]).max()?;
    let block = BLOCK as u64;
    let widths = WIDTHS.map(|eighths| {
        let width = (area.isqrt() * eighths / 8).next_multiple_of(block);
        width.clamp(u64::from(widest), u64::from(MOST)) as u32
    });
    let mut best: Option<((u64, u32), [u32; 2])> = None;
    let mut best_places = Vec::new();
    for width in widths {
        // Each shelf's top, height and the pixels taken of its width.
        let mut shelves: Vec<[u32; 3]> = Vec::new();
        let mut bottom = 0u32;
        let mut places = vec![[0; 2]; sizes.len()];
        for &at in &order {
            let [across, down] = sizes[at];
            let shelf = shelves.iter_mut().find(|shelf| shelf[2] + across <= width);
            let shelf = match shelf {
                Some(shelf) => shelf,
                None => {
                    shelves.push([bottom, down, 0]);
                    bottom = bottom.saturating_add(down);
                    shelves.last_mut().expect("just pushed")
                }
            };
            places[at] = [shelf[2], shelf[0]];
            shelf[2] += across;
        }
        let across = shelves.iter().map(|shelf| shelf[2]).max()?;
        let size = [across, bottom];
        let key = (u64::from(across) * u64::from(bottom), across.max(bottom));
        if bottom <= MOST && best.is_none_or(|(best, _)| key < best) {
            best = Some((key, size));
            best_places = places;
        }
    }
    best.map(|(_, size)| (size, best_places))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A sheet of `columns` by 2 cells of 32 by 48 pixels, 2 round each, of colors, normals and
    /// shadows.
    fn sheet(columns: u32) -> Sheet {
        Sheet {
            look: None,
            models: (0..columns * 2).map(|model| format!("m{model}")).collect(),
            maps: ["color", "normal", "shadow"].map(str::to_owned).to_vec(),
            size: [columns * 36, 2 * 52],
            cell: [32, 48],
            gutter: 2,
            columns,
            directions: 1,
            front: Sheet::AS_MADE,
            tile: None,
            pixels_per_metre: 16.0,
            y_scale: 1.0,
            span: 2.0,
            pivot: [0.0; 2],
            camera: [0.0, 0.0, 0.0, 1.0],
            glow: 0.0,
            relief: None,
            repeats: None,
            crisp: false,
            clips: Vec::new(),
            packed: None,
        }
    }

    /// `sheet`'s maps: each of `boxes`, a cell's left, top, right and bottom, filled with colors that
    /// tell where they are and a clear pixel of a color round them, its shadow a pixel lower, and the
    /// gutters repeating the cells' edges.
    fn maps(sheet: &Sheet, boxes: &[Option<[u32; 4]>]) -> Vec<(String, Picture)> {
        let maps = sheet.maps.iter().map(|map| {
            let [across, down] = sheet.size;
            let pixels = (0..across * down).flat_map(|at| {
                let (x, y) = (at % across, at / across);
                let cell = (y / 52 * sheet.columns + x / 36) as usize;
                let inside = |at: u32, side: u32| at.saturating_sub(2).min(side - 1);
                let [x, y] = [inside(x % 36, 32), inside(y % 52, 48)];
                let lower = u32::from(map == "shadow");
                let near = |round: u32| {
                    boxes[cell].is_some_and(|[left, top, right, bottom]| {
                        (left..right + round).contains(&(x + round.min(1)))
                            && (top + lower..bottom + lower + round).contains(&(y + round.min(1)))
                    })
                };
                match (near(0), near(2)) {
                    (true, _) => [x as u8, y as u8, 7 + lower as u8, 200],
                    // A bake colors the clear pixels beside a shape, for filters to blend.
                    (false, true) if map == "color" => [90, 80, 70, 0],
                    _ => Sheet::clear(map),
                }
            });
            let pixels = pixels.collect();
            (
                map.clone(),
                Picture {
                    size: sheet.size,
                    pixels,
                },
            )
        });
        maps.collect()
    }

    fn packed(sheet: &Sheet, maps: &[(String, Picture)]) -> Option<(Sheet, Vec<Picture>)> {
        let named: Vec<_> = maps.iter().map(|(map, at)| (map.as_str(), at)).collect();
        let (packed, pictures) = pack(sheet, &named)?;
        let packed = Sheet {
            packed: Some(packed),
            ..sheet.clone()
        };
        packed.check().expect("a good sheet");
        Some((packed, pictures))
    }

    /// Cells at the corners, small, empty and alike come back whole, gutters and all, from fewer
    /// pixels; and each box ends in clear pixels or at its cell's edge.
    #[test]
    fn a_trimmed_sheet_comes_back_as_it_was() {
        let sheet = sheet(4);
        let boxes = [
            Some([0, 0, 7, 9]),
            Some([25, 40, 32, 47]),
            Some([11, 13, 12, 14]),
            None,
            Some([5, 6, 18, 21]),
            Some([5, 6, 18, 21]),
            Some([0, 20, 32, 25]),
            Some([3, 3, 4, 40]),
        ];
        let maps = maps(&sheet, &boxes);
        let (trimmed, pictures) = packed(&sheet, &maps).expect("it's smaller");
        let layout = trimmed.packed.as_ref().expect("packed");
        for ((map, even), held) in maps.iter().zip(&pictures) {
            assert_eq!(held.size, layout.size);
            let back = trimmed.evened(map, &held.pixels).expect("its own size");
            assert!(back == even.pixels, "{map} came back changed");
        }
        let [left, top, wide, tall, x, y] = layout.cells[2];
        assert!(
            wide <= 5 && tall <= 6,
            "a pixel and its shadow: {wide} by {tall}"
        );
        let [across, down] = sheet.cell_at(2);
        let moved = [x + left, y + top].map(|at| at % 2);
        assert_eq!(moved, [across % 2, down % 2], "at the even grid's mips");
        assert_eq!(layout.cells[3], [0; 6]);
        assert_eq!(
            layout.cells[4], layout.cells[5],
            "alike, they share a piece"
        );
        assert_eq!(packed(&sheet, &maps).expect("again").1, pictures);
    }

    /// A tile's ground square stays whole under what little it shows, and sheets that would save too
    /// little stay even.
    #[test]
    fn tiles_keep_their_ground() {
        let tiles = Sheet {
            tile: Some(1.0),
            span: 1.0,
            pivot: [0.0, -1.0 / 6.0],
            ..sheet(4)
        };
        let small = [Some([14, 30, 18, 34]); 8];
        let (trimmed, _) = packed(&tiles, &maps(&tiles, &small)).expect("it's smaller");
        let [left, top, wide, tall, ..] = trimmed.packed.expect("packed").cells[0];
        assert_eq!([left, wide], [0, 32]);
        assert_eq!(
            [top, top + tall],
            [15, 48],
            "the square from row 16, and a pixel over it"
        );
        let full = [Some([0, 4, 32, 48]); 8];
        let mut full: Vec<_> = maps(&tiles, &full);
        // Each cell its own, for none to share.
        for at in 0..8 {
            let [x, y] = tiles.cell_at(at);
            let texel = (y + 20) * tiles.size[0] + x + 9;
            full[0].1.pixels[texel as usize * 4] = 90 + at as u8;
        }
        assert!(packed(&tiles, &full).is_none());
        assert!(!kept_even(&sheet(20)));
        assert!(kept_even(&sheet(4)), "it's small");
        let square = Sheet {
            cell: [32, 32],
            span: 1.0,
            ..sheet(20)
        };
        assert!(kept_even(&square), "a tile's own size");
        assert!(kept_even(&Sheet {
            repeats: Some(24.0),
            ..sheet(20)
        }));
        let one = Sheet {
            columns: 1,
            size: [720, 104],
            cell: [700, 100],
            ..sheet(20)
        };
        assert!(kept_even(&one));
    }

    /// On disk, a trimmed sheet's maps read as the even grid, a copy for another program is it too, and
    /// it's written so for a pass and trimmed again.
    #[test]
    fn a_trimmed_file_reads_as_the_even_grid() {
        let dir = std::env::temp_dir().join(format!("gg-trim-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        let base = dir.join("hero");
        let even = sheet(20);
        let maps = maps(&even, &[Some([10, 10, 20, 30]); 40]);
        for (map, picture) in &maps {
            picture.write(&file(&base, map)).expect("written");
        }
        let description = base.with_added_extension("sheet");
        std::fs::write(&description, even.text()).expect("written");
        assert!(trim(&base).expect("trims"));
        assert!(!trim(&base).expect("reads"), "it's trimmed already");
        let trimmed = Sheet::read(&description).expect("reads");
        let held = std::fs::metadata(file(&base, "color"))
            .expect("written")
            .len();
        for (map, picture) in &maps {
            let path = file(&base, map);
            assert_eq!(&Picture::read(&path).expect("reads"), picture, "{map}");
        }
        let shadow = file(&base, "shadow");
        let copy = even_copy(&shadow, &dir.join("even"))
            .expect("copies")
            .expect("it's trimmed");
        assert_eq!(Picture::read(&copy).expect("reads"), maps[2].1);
        assert_eq!(even_copy(&copy, &dir).expect("reads"), None);
        assert_eq!(spread(&shadow).expect("spreads"), Some(base.clone()));
        assert_eq!(Sheet::read(&description).expect("reads"), even);
        assert_eq!(spread(&shadow).expect("reads"), None);
        assert!(trim(&base).expect("trims"));
        assert_eq!(Sheet::read(&description).expect("reads"), trimmed);
        let again = std::fs::metadata(file(&base, "color"))
            .expect("written")
            .len();
        assert_eq!(again, held);
        // A picture of another size than its description says isn't its map.
        maps[0].1.write(&file(&base, "color")).expect("written");
        let refused = Picture::read(&file(&base, "color")).expect_err("half written");
        assert_eq!(refused.code, codes::PIXEL_SIZE.as_str());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
