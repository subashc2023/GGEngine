//! Baking: a font's outlines made into a field, a cell of distances for each glyph.

use gg_core::math::{DVec2, Vec2};
use gg_msdf::Curve;
use gg_renderer::MAX_TEXTURE_SIZE;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::baked::{Glyphs, Lines, Placed};
use crate::jobs;

/// Texels an em spans in a field.
///
/// Text above about this many pixels keeps corners and curves. The glyphs of [`characters`] fit a
/// field about 1,024 texels square.
pub(super) const EM: f64 = 48.0;

/// How far a field's distances reach, in texels.
///
/// They run from `-RANGE / 2` outside a glyph's edge to `RANGE / 2` inside, held as 0 to 1. Cells
/// reach as far past the outline, so the field fades out before the edge. Text down to an em of
/// `EM / RANGE` pixels keeps a pixel to smooth edges over.
pub(super) const RANGE: f64 = 8.0;

/// Texels between cells, holding the farthest outside a glyph.
///
/// So a linear sampler at one cell's edge takes nothing of another's.
const GAP: u32 = 1;

/// The most texels a font's cells may take together: some 30 times what Inter's do.
///
/// [`gg_msdf::cell`] works in some 150 bytes a texel, and bounds what an outline takes besides. So a
/// crafted font bakes in a few GB, and each of its glyphs, some 220, in a second or two at most.
const MOST_TEXELS: u64 = 1 << 23;

/// Windows-1252's characters that aren't Latin-1's. A field also holds printable ASCII and Latin-1.
const WINDOWS_1252: [char; 27] = [
    '€', '‚', 'ƒ', '„', '…', '†', '‡', 'ˆ', '‰', 'Š', '‹', 'Œ', 'Ž', '‘', '’', '“', '”', '•', '–',
    '—', '˜', '™', 'š', '›', 'œ', 'ž', 'Ÿ',
];

/// The arrows UIs draw on drop-downs and as the arrow keys' names.
const ARROWS: [char; 4] = ['←', '↑', '→', '↓'];

/// The characters a field holds: those Windows-1252 prints, except the soft hyphen, and [`ARROWS`].
///
/// The soft hyphen draws only at a line break, and fonts such as Inter leave it out.
pub(super) fn characters() -> impl Iterator<Item = char> {
    let latin = (' '..='~')
        .chain('\u{a0}'..='\u{ac}')
        .chain('\u{ae}'..='\u{ff}');
    latin.chain(WINDOWS_1252).chain(ARROWS)
}

/// What a font bakes into before its field is a texture.
///
/// - The size and tightly packed RGBA8 rows, top row first. Each texel holds distances to a
///   glyph's nearest edges in red, green and blue (multi-channel), and to its outline in alpha.
/// - The glyphs' places.
/// - The line metrics.
pub(super) struct Field {
    pub(super) size: [u32; 2],
    pub(super) pixels: Vec<u8>,
    pub(super) glyphs: Glyphs,
    pub(super) units_per_em: f32,
    pub(super) lines: Lines,
}

/// A glyph's outline in cell texels, so every cell's size is checked before any field is made.
pub(super) struct Outline {
    id: u32,
    /// Contours, +Y up from the cell's bottom row, `RANGE / 2` texels in from its edges.
    contours: Vec<Vec<Curve>>,
    /// Where the cell's texels start about the origin on the baseline, in ems.
    low: Vec2,
    /// The cell's width and height, in texels.
    size: [u32; 2],
}

/// A glyph's field.
struct Cell {
    id: u32,
    /// Where the texels start about the origin on the baseline, in ems.
    low: Vec2,
    size: [u32; 2],
    /// Rows from the bottom up.
    texels: Vec<[u8; 4]>,
}

/// Bakes the font in `bytes` into a [`Field`] of the glyphs it maps [`characters`] to, and its
/// `.notdef`, glyph 0.
///
/// A glyph whose outline doesn't draw goes without one and draws as the `.notdef`. The error says
/// what's wrong with the font.
///
/// Fails before any field is generated if:
///
/// - an outline has a non-finite point;
/// - a cell would be over [`MAX_TEXTURE_SIZE`] across;
/// - the cells would total more than [`MOST_TEXELS`] (a crafted font's can, by gigabytes).
///
/// Fails after, if the cells don't pack into one field.
pub(super) fn field(bytes: &[u8]) -> Result<Field, String> {
    field_with(bytes, |_| Vec::new())
}

/// Like [`field`], with the glyphs `more` draws, each with its ID, past the font's own. It's given
/// the font's units in an em.
pub(super) fn field_with(
    bytes: &[u8],
    more: impl FnOnce(f64) -> Vec<(u32, Vec<Vec<Curve>>)>,
) -> Result<Field, String> {
    let font = FontRef::new(bytes)
        .map_err(|error| format!("isn't a TrueType or OpenType font: {error}"))?;
    let metrics = font.metrics(Size::unscaled(), LocationRef::default());
    if metrics.units_per_em == 0 {
        return Err("has no units per em".to_owned());
    }
    let units = f64::from(metrics.units_per_em);
    let charmap = font.charmap();
    let mut ids: Vec<u32> = (characters().filter_map(|character| charmap.map(character)))
        .map(GlyphId::to_u32)
        .collect();
    ids.push(0);
    ids.sort_unstable();
    ids.dedup();
    let mut glyphs = Vec::with_capacity(ids.len());
    let mut outlines = Vec::new();
    let drawn = font.outline_glyphs();
    for id in ids {
        let Some(glyph) = drawn.get(GlyphId::new(id)) else {
            continue;
        };
        let mut pen = Pen::default();
        let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
        if glyph.draw(settings, &mut pen).is_err() {
            continue;
        }
        match outline(id, &pen.contours, units)? {
            Some(outline) => outlines.push(outline),
            None => glyphs.push((id, None)),
        }
    }
    for (id, contours) in more(units) {
        outlines.extend(outline(id, &contours, units)?);
    }
    if outlines.is_empty() {
        return Err("has no outlines of the glyphs it maps, as a font of bitmaps alone".to_owned());
    }
    let texels: u64 = (outlines.iter())
        .map(|&Outline { size: [w, h], .. }| u64::from(w) * u64::from(h))
        .sum();
    if texels > MOST_TEXELS {
        return Err(format!(
            "has glyphs too large together for a field: their cells, at {EM} texels an em, take \
             {texels} texels, over the {MOST_TEXELS} a font may have"
        ));
    }
    let cells = jobs::in_order(outlines, &|outline: Outline| {
        let texels = gg_msdf::cell(&outline.contours, outline.size, RANGE);
        let texels = texels.ok_or_else(|| {
            format!(
                "has glyph {}, whose outline crosses itself too often to bake",
                outline.id
            )
        })?;
        Ok(Cell {
            id: outline.id,
            low: outline.low,
            size: outline.size,
            texels,
        })
    });
    let cells: Vec<Cell> = cells.into_iter().collect::<Result<_, String>>()?;
    let (size, pixels, placed) = pack(&cells)?;
    glyphs.extend(placed);
    glyphs.sort_unstable_by_key(|&(id, _)| id);
    let em = |distance: f32| distance / metrics.units_per_em as f32;
    Ok(Field {
        size,
        pixels,
        glyphs,
        units_per_em: metrics.units_per_em as f32,
        lines: Lines {
            ascent: em(metrics.ascent),
            descent: em(metrics.descent),
            gap: em(metrics.leading),
        },
    })
}

/// Glyph `id`'s outline in cell texels, from `contours` in font units, `units` to an em.
///
/// Returns `None` if the glyph has no outline, like a space.
///
/// Fails if a point isn't finite, or the cell would be over [`MAX_TEXTURE_SIZE`] across (a crafted
/// font's can, by far).
pub(super) fn outline(
    id: u32,
    contours: &[Vec<Curve>],
    units: f64,
) -> Result<Option<Outline>, String> {
    let points = || (contours.iter().flatten()).flat_map(|curve| curve.points().iter().copied());
    if !points().all(DVec2::is_finite) {
        return Err(format!(
            "has glyph {id}, whose outline has a point that isn't a finite number"
        ));
    }
    let (low, high) = (points().reduce(DVec2::min), points().reduce(DVec2::max));
    let (Some(low), Some(high)) = (low, high) else {
        return Ok(None);
    };
    if low == high {
        return Ok(None);
    }
    // Font units to cell texels, +Y up from the bottom row, `RANGE / 2` in from the edges.
    let scale = EM / units;
    let pad = RANGE / 2.0;
    // The sides are finite, because the points are. A NaN side would pass the check below.
    let size = ((high - low) * scale + 2.0 * pad).ceil();
    let most = MAX_TEXTURE_SIZE;
    if size.max_element() > f64::from(most) {
        return Err(format!(
            "has glyph {id} too large for a field of {most} texels square: its cell, at {EM} \
             texels an em, would be {}x{}",
            size.x, size.y
        ));
    }
    let to_texels = |point: DVec2| (point - low) * scale + pad;
    let contours = contours.iter().map(|contour| {
        let curves = contour.iter().map(|curve| curve.map(to_texels));
        curves.collect()
    });
    Ok(Some(Outline {
        id,
        contours: contours.collect(),
        low: (low / units - pad / EM).as_vec2(),
        size: [size.x as u32, size.y as u32],
    }))
}

/// Packs `cells` into a field on shelves, tallest first, [`GAP`] apart.
///
/// Returns the field's size, pixels and places.
fn pack(cells: &[Cell]) -> Result<([u32; 2], Vec<u8>, Glyphs), String> {
    let mut order: Vec<&Cell> = cells.iter().collect();
    order.sort_by_key(|cell| (std::cmp::Reverse(cell.size[1]), cell.id));
    let area: u64 = (order.iter())
        .map(|cell| u64::from(cell.size[0] + GAP) * u64::from(cell.size[1] + GAP))
        .sum();
    let widest = order.iter().map(|cell| cell.size[0]).max().unwrap_or(1);
    // The field is about square, a power of two across. Shelf packing fills some way short of it.
    let side = (area as f64 * 1.25).sqrt().ceil() as u32;
    let width = side.next_power_of_two().max(widest).min(MAX_TEXTURE_SIZE);
    let mut at = Vec::with_capacity(order.len());
    let (mut x, mut y, mut shelf) = (0, 0, 0);
    for cell in &order {
        let [w, h] = cell.size;
        if x + w > width {
            (x, y, shelf) = (0, y + shelf + GAP, 0);
        }
        at.push([x, y]);
        x += w + GAP;
        shelf = shelf.max(h);
    }
    let height = y + shelf;
    if width < widest || height > MAX_TEXTURE_SIZE {
        let most = MAX_TEXTURE_SIZE;
        return Err(format!(
            "has more glyphs than fit a field of {most} texels square"
        ));
    }
    let mut pixels = vec![0; width as usize * height as usize * 4];
    let size = Vec2::new(width as f32, height as f32);
    let mut placed = Vec::with_capacity(order.len());
    for (cell, [x, y]) in order.into_iter().zip(at) {
        let [w, h] = cell.size;
        // Cell rows go bottom up, and the field's rows go top down.
        for (row, texels) in (y..y + h).rev().zip(cell.texels.chunks(w as usize)) {
            let start = (row as usize * width as usize + x as usize) * 4;
            pixels[start..start + w as usize * 4].copy_from_slice(texels.as_flattened());
        }
        let corner = Vec2::new(x as f32, y as f32);
        let across = Vec2::new(w as f32, h as f32);
        let ems = across / EM as f32;
        placed.push((
            cell.id,
            Some(Placed {
                rect: [corner / size, (corner + across) / size],
                plane: [cell.low, cell.low + ems],
            }),
        ));
    }
    Ok(([width, height], pixels, placed))
}

/// What a glyph's outline draws, in font units, a contour at a time.
#[derive(Default)]
pub(super) struct Pen {
    pub(super) contours: Vec<Vec<Curve>>,
    /// Where the current contour started, and where it's got to.
    start: Option<DVec2>,
    last: Option<DVec2>,
}

impl Pen {
    /// Adds the curve that `curve` makes of where the current contour has got to, ending at `to`.
    ///
    /// It is ignored before any contour starts. A malformed outline's commands may come then.
    fn draw(&mut self, curve: impl FnOnce(DVec2) -> Curve, to: DVec2) {
        let (Some(from), Some(contour)) = (self.last, self.contours.last_mut()) else {
            return;
        };
        contour.push(curve(from));
        self.last = Some(to);
    }
}

impl OutlinePen for Pen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        let at = Vec2::new(x, y).as_dvec2();
        (self.start, self.last) = (Some(at), Some(at));
        self.contours.push(Vec::new());
    }

    fn line_to(&mut self, x: f32, y: f32) {
        let to = Vec2::new(x, y).as_dvec2();
        self.draw(|from| Curve::Line([from, to]), to);
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        let [control, to] = [Vec2::new(cx0, cy0), Vec2::new(x, y)].map(Vec2::as_dvec2);
        self.draw(|from| Curve::Quad([from, control, to]), to);
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        let points = [Vec2::new(cx0, cy0), Vec2::new(cx1, cy1), Vec2::new(x, y)];
        let [first, second, to] = points.map(|point| point.as_dvec2());
        self.draw(|from| Curve::Cubic([from, first, second, to]), to);
    }

    /// Closes the current contour with a line back to its start, if it ends elsewhere.
    fn close(&mut self) {
        if let (Some(start), Some(last)) = (self.start, self.last)
            && start != last
        {
            self.draw(|from| Curve::Line([from, start]), start);
        }
        (self.start, self.last) = (None, None);
    }
}
