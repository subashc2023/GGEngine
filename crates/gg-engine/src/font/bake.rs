//! Baking: a glyph's outline made into a cell of distances, as text first draws it.

use std::panic::{self, AssertUnwindSafe};

use gg_core::math::{DVec2, Vec2};
use gg_msdf::Curve;
use skrifa::instance::{LocationRef, Size};
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::{FontRef, GlyphId, MetadataProvider};

use super::pages::PAGE;

/// Texels an em spans in a cell.
///
/// Text above about this many pixels keeps corners and curves. A page of [`PAGE`] texels square
/// holds some 500 letters' cells.
pub(super) const EM: f64 = 48.0;

/// How far a cell's distances reach, in texels.
///
/// They run from `-RANGE / 2` outside a glyph's edge to `RANGE / 2` inside, held as 0 to 1. Cells
/// reach as far past the outline, so the field fades out before the edge. Text down to an em of
/// `EM / RANGE` pixels keeps a pixel to smooth edges over.
pub(super) const RANGE: f64 = 12.0;

/// Texels between cells, holding the farthest outside a glyph.
///
/// So a linear sampler at one cell's edge takes nothing of another's.
pub(super) const GAP: u32 = 1;

/// A glyph's outline in cell texels, so its cell's size is checked before its field is made.
pub(super) struct Outline {
    id: u32,
    /// Contours, +Y up from the cell's bottom row, `RANGE / 2` texels in from its edges.
    contours: Vec<Vec<Curve>>,
    /// Where the cell's texels start about the origin on the baseline, in ems.
    low: Vec2,
    /// The cell's width and height, in texels.
    size: [u32; 2],
}

impl Outline {
    /// How many texels its cell has.
    pub(super) fn texels(&self) -> u32 {
        self.size[0] * self.size[1]
    }
}

/// A glyph's field: its size in texels, its rows from the bottom up, and where they start about
/// the origin on the baseline, in ems.
///
/// Each texel holds distances to the glyph's nearest edges in red, green and blue
/// (multi-channel), and to its outline in alpha.
pub(super) struct Cell {
    pub(super) size: [u32; 2],
    pub(super) low: Vec2,
    pub(super) texels: Vec<[u8; 4]>,
}

/// Glyph `id`'s outline in the font in `bytes`, `units` font units an em, in cell texels.
///
/// `None` if it draws nothing: a space, or a glyph whose outline doesn't draw. The error says why
/// it can't bake, as [`outline`] does. A panic in reading the outline fails it too: it's the
/// font's doing.
pub(super) fn glyph(bytes: &[u8], id: u32, units: f64) -> Result<Option<Outline>, String> {
    let drawn = panic::catch_unwind(AssertUnwindSafe(|| {
        let font = FontRef::new(bytes).ok()?;
        let glyph = font.outline_glyphs().get(GlyphId::new(id))?;
        let mut pen = Pen::default();
        let settings = DrawSettings::unhinted(Size::unscaled(), LocationRef::default());
        glyph.draw(settings, &mut pen).ok()?;
        pen.close();
        Some(pen.contours)
    }));
    let drawn = drawn.map_err(|_| format!("has glyph {id}, whose reading panicked"))?;
    match drawn {
        Some(contours) => outline(id, &contours, units),
        None => Ok(None),
    }
}

/// Bakes `outline` into its cell. The error says why it can't.
pub(super) fn cell(outline: &Outline) -> Result<Cell, String> {
    let texels = gg_msdf::cell(&outline.contours, outline.size, RANGE);
    let texels = texels.ok_or_else(|| {
        format!(
            "has glyph {}, whose outline crosses itself too often to bake",
            outline.id
        )
    })?;
    Ok(Cell {
        size: outline.size,
        low: outline.low,
        texels,
    })
}

/// Glyph `id`'s outline in cell texels, from `contours` in font units, `units` to an em.
///
/// Returns `None` if the glyph has no outline, like a space.
///
/// Fails if a point isn't finite, or the cell and its gaps would be wider than a page (a crafted
/// font's can be, by far).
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
    let most = PAGE - 2 * GAP;
    if size.max_element() > f64::from(most) {
        return Err(format!(
            "has glyph {id} too large for a page of glyphs: its cell, at {EM} texels an em, would \
             be {}x{}, over {most} a side",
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
