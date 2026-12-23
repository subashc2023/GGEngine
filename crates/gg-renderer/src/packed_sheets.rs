//! Trimmed sheets: textures that hold only the boxes of a sprite sheet's cells where something
//! shows, and what a sprite of the even sheet draws of them.
//!
//! A sprite names a part of its sheet's even grid, as though the sheet were whole
//! ([`Sprite::rect`]). [`Draws`](crate::Draws) turns each into the box its texture holds of that
//! part, a smaller square in the same place, so everything drawn from draws sees only that. The
//! square ends in clear pixels, or at the sprite's own edges, so the view shows the same.

use std::sync::Arc;

use gg_core::math::{Mat4, Vec2, Vec3};

use crate::sprite::{CutBefore, Sprite};
use crate::{Pose, Texture};

/// How far a texture coordinate times its texture's size can round off, in pixels: `ROUNDING` in
/// `shaders/sprite.slang`.
const ROUNDING: f32 = 1.0 / 256.0;

/// How far past its box a part goes, in pixels, for the sprite shader to sample up to the middle of the
/// pixel round the box (its `inside_of`). Sampling no farther than the box's own last pixel would stop
/// a filter's fade short at a sheet's second mip.
const PAST: f32 = 1.0 / 64.0;

/// Pixels of its cell's gutter that a texture holds beside a box ending at the cell's edge:
/// `Packed::GUTTER` in gg-api.
const GUTTER: u32 = 2;

/// Where a trimmed sheet's texture holds each cell of its even grid.
#[derive(Clone, Debug, PartialEq)]
pub struct PackedSheet {
    /// The even grid's size and the texture's, in pixels.
    size: Vec2,
    held: Vec2,
    /// From one cell to the next, in pixels, and how many there are across and down.
    stride: Vec2,
    grid: [u32; 2],
    cells: Vec<Held>,
}

/// A cell's box, in pixels of the even grid, and what takes them to the texture's. `least` is `most`
/// for a cell that shows nothing.
///
/// A box ending at its cell's edge goes on into the cell's gutter, as far as the texture holds it, and
/// any other [`PAST`] its own.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Held {
    least: Vec2,
    most: Vec2,
    shift: Vec2,
}

/// The part of a sprite that a texture holds: where in the sprite's unit square, and what of the
/// texture it shows.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Part {
    /// From the square's middle, +Y up.
    pub(crate) middle: Vec2,
    /// Of the square's side, 1 for all of it.
    pub(crate) size: Vec2,
    pub(crate) rect: [Vec2; 2],
}

impl PackedSheet {
    /// The layout of a sheet whose even grid is `size` pixels: `columns` cells of `cell` pixels
    /// across, each with `gutter` pixels round it. Its texture is `held` pixels.
    ///
    /// Each of `cells`, row by row, is its box's left, top, width and height in the cell, then the
    /// left and top of where the texture holds it: all 0 for a cell that shows nothing.
    ///
    /// Returns `None` for sides of 0 or past 8,192, for boxes that aren't one a cell, and for one
    /// outside its cell or, with the pixel or the 2 of gutter round it, the texture.
    pub fn new(
        [size, cell, held]: [[u32; 2]; 3],
        (gutter, columns): (u32, u32),
        cells: &[[u32; 6]],
    ) -> Option<Self> {
        let sides = size.iter().chain(&cell).chain(&held);
        if !sides.copied().all(|side| (1..=8192).contains(&side)) || gutter > 8192 || columns == 0 {
            return None;
        }
        let stride = cell.map(|side| side + 2 * gutter);
        let grid = [(size[0] / stride[0]).min(columns), size[1] / stride[1]];
        if cells.len() != grid[0] as usize * grid[1] as usize {
            return None;
        }
        let boxes = (0u32..).zip(cells).map(|(index, &boxed)| {
            let mut to = Held {
                least: Vec2::ZERO,
                most: Vec2::ZERO,
                shift: Vec2::ZERO,
            };
            if boxed == [0; 6] {
                return Some(to);
            }
            let place = [index % grid[0], index / grid[0]];
            for axis in 0..2 {
                let [start, side, at] = [boxed[axis], boxed[axis + 2], boxed[axis + 4]];
                let end = start.checked_add(side)?;
                let past = |touches: bool| if touches { GUTTER } else { 0 };
                let (before, after) = (past(start == 0), past(end == cell[axis]));
                // A clear pixel is round a box that ends inside its cell, for a filter to reach.
                let last = at.checked_add(side)?.checked_add(after.max(1))?;
                if side == 0 || end > cell[axis] || at < before.max(1) || last > held[axis] {
                    return None;
                }
                let origin = place[axis] * stride[axis] + gutter;
                let past = |touches: u32| match touches {
                    0 => PAST,
                    gutters => gutters.min(gutter) as f32,
                };
                let box_at = (origin + start) as f32;
                to.least[axis] = box_at - past(before);
                to.most[axis] = box_at + side as f32 + past(after);
                to.shift[axis] = at as f32 - box_at;
            }
            Some(to)
        });
        let vec2 = |of: [u32; 2]| Vec2::new(of[0] as f32, of[1] as f32);
        Some(Self {
            size: vec2(size),
            held: vec2(held),
            stride: vec2(stride),
            grid,
            cells: boxes.collect::<Option<_>>()?,
        })
    }

    /// The parts of a sprite of `rect`, in the even grid's texture coordinates, that show
    /// something: one for a sprite within a cell, and none for one of clear pixels.
    ///
    /// A sprite of several cells shows a gutter's outer edge without blending the next cell in.
    pub(crate) fn parts(&self, rect: [Vec2; 2]) -> Parts<'_> {
        let [from, to] = rect.map(|at| at * self.size);
        let nowhere = [[0; 2]; 2];
        let cells = if from.is_finite() && to.is_finite() {
            // The cells it reaches into, along each axis: at least the one it's in.
            let least = ((from.min(to) + ROUNDING) / self.stride).floor();
            let most = ((from.max(to) - ROUNDING) / self.stride).floor();
            let grid = Vec2::new(self.grid[0] as f32, self.grid[1] as f32);
            let first = least.clamp(Vec2::ZERO, grid).to_array();
            let end = (most.max(least) + 1.0).clamp(Vec2::ZERO, grid).to_array();
            [0, 1].map(|axis| [first[axis] as u32, end[axis] as u32])
        } else {
            nowhere
        };
        Parts {
            sheet: self,
            rect: [from, to],
            cells,
            next: [cells[0][0], cells[1][0]],
        }
    }

    /// The part of a sprite of `rect`, in pixels of the even grid, that cell `cell`'s box holds.
    fn part(&self, cell: usize, [from, to]: [Vec2; 2]) -> Option<Part> {
        let held = self.cells[cell];
        let mut part = Part {
            middle: Vec2::ZERO,
            size: Vec2::ONE,
            rect: [from, to],
        };
        for axis in 0..2 {
            let (from, to) = (from[axis], to[axis]);
            let (low, high) = (from.min(to), from.max(to));
            let (least, most) = (held.least[axis], held.most[axis]);
            // One of no width shows the texel it's in.
            let overlap = match high - low <= ROUNDING {
                true => low >= least && high <= most && least < most,
                false => high.min(most) - low.max(least) > ROUNDING,
            };
            if !overlap {
                return None;
            }
            // An edge within rounding of its box's stays the sprite's own.
            let (cuts_low, cuts_high) = (least > low + ROUNDING, most < high - ROUNDING);
            if cuts_low || cuts_high {
                let low = if cuts_low { least } else { low };
                let high = if cuts_high { most } else { high };
                let (start, end) = if from <= to { (low, high) } else { (high, low) };
                let [first, last] = [start, end].map(|at| (at - from) / (to - from));
                (part.middle[axis], part.size[axis]) = ((first + last) / 2.0 - 0.5, last - first);
                (part.rect[0][axis], part.rect[1][axis]) = (start, end);
            }
        }
        part.middle.y = -part.middle.y;
        part.rect = self.moved(cell, part.rect);
        Some(part)
    }

    /// `rect`, in pixels of the even grid, as cell `cell`'s box is moved into the texture, in its
    /// coordinates.
    fn moved(&self, cell: usize, rect: [Vec2; 2]) -> [Vec2; 2] {
        rect.map(|at| (at + self.cells[cell].shift) / self.held)
    }

    /// The cell the middle of `rect` is in, in the even grid's texture coordinates. `None` for one
    /// that shows nothing.
    fn cell_of(&self, rect: [Vec2; 2]) -> Option<usize> {
        let at = (rect[0] + rect[1]) / 2.0 * self.size / self.stride;
        let [across, down] = self.grid;
        if !(at.x >= 0.0 && at.y >= 0.0 && at.x < across as f32 && at.y < down as f32) {
            return None;
        }
        let cell = at.y as usize * across as usize + at.x as usize;
        let held = self.cells[cell];
        (held.least != held.most).then_some(cell)
    }

    /// `sprite`, of this sheet, and the poses that draw the one part held of it, as
    /// [`KeptSprite`](crate::KeptSprite) takes them.
    ///
    /// `None` if a kept sprite can't draw it: it shows several cells, or its part turns round another
    /// middle or snaps by its own.
    pub(crate) fn kept(&self, poses: [Pose; 2], sprite: &Sprite) -> Option<([Pose; 2], Sprite)> {
        let mut parts = self.parts(sprite.rect);
        let Some(part) = parts.next() else {
            let nothing = |pose: Pose| Pose {
                scale: Vec3::ZERO,
                ..pose
            };
            return Some((poses.map(nothing), *sprite));
        };
        let turns = poses[0].rotation != poses[1].rotation;
        if parts.next().is_some() || !part.is_whole() && (turns || sprite.snap) {
            return None;
        }
        let placed = |pose: Pose| Pose {
            translation: pose.translation + pose.rotation * (pose.scale * part.middle.extend(0.0)),
            rotation: pose.rotation,
            scale: pose.scale * part.size.extend(1.0),
        };
        let sprite = Sprite {
            rect: part.rect,
            ..*sprite
        };
        Some((poses.map(placed), sprite))
    }
}

/// [`PackedSheet::parts`]' parts, cell by cell in the grid's order.
#[derive(Clone)]
pub(crate) struct Parts<'a> {
    sheet: &'a PackedSheet,
    /// The sprite's, in pixels of the even grid.
    rect: [Vec2; 2],
    /// The columns and rows of cells it reaches into, each first and end.
    cells: [[u32; 2]; 2],
    next: [u32; 2],
}

impl Iterator for Parts<'_> {
    type Item = Part;

    fn next(&mut self) -> Option<Part> {
        let [[first, end], [_, last]] = self.cells;
        while self.next[1] < last && first < end {
            let [column, row] = self.next;
            self.next = match column + 1 < end {
                true => [column + 1, row],
                false => [first, row + 1],
            };
            let cell = row as usize * self.sheet.grid[0] as usize + column as usize;
            if let Some(part) = self.sheet.part(cell, self.rect) {
                return Some(part);
            }
        }
        None
    }
}

impl Part {
    /// Whether it's the sprite's whole square.
    fn is_whole(&self) -> bool {
        self.size == Vec2::ONE
    }

    /// What places the part where `transform` places the sprite's square.
    fn placed(&self, transform: Mat4) -> Mat4 {
        if self.is_whole() {
            return transform;
        }
        Mat4::from_cols(
            transform.x_axis * self.size.x,
            transform.y_axis * self.size.y,
            transform.z_axis,
            transform.w_axis + transform.x_axis * self.middle.x + transform.y_axis * self.middle.y,
        )
    }

    /// Where its corners are in the sprite's square: top left then bottom right, +Y down, from 0 to
    /// 1.
    fn corners(&self) -> [Vec2; 2] {
        let middle = Vec2::new(self.middle.x, -self.middle.y) + 0.5;
        [middle - self.size / 2.0, middle + self.size / 2.0]
    }

    /// The light at its corners, of a light that blends between the sprite's `corners`: each at the
    /// bottom left, bottom right, top right and top left.
    pub(crate) fn lit(&self, corners: [Vec3; 4]) -> [Vec3; 4] {
        if self.is_whole() {
            return corners;
        }
        let [bottom_left, bottom_right, top_right, top_left] = corners;
        let [least, most] = self.corners();
        let at = |x: f32, y: f32| {
            let top = top_left.lerp(top_right, x);
            top.lerp(bottom_left.lerp(bottom_right, x), y)
        };
        [
            at(least.x, most.y),
            at(most.x, most.y),
            at(most.x, least.y),
            at(least.x, least.y),
        ]
    }
}

/// The trimmed sheets among a run's textures, by texture.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PackedSheets {
    /// By texture index, as far as the last trimmed.
    sheets: Vec<Option<Arc<PackedSheet>>>,
}

impl PackedSheets {
    /// Whether no texture is a trimmed sheet's.
    pub fn is_empty(&self) -> bool {
        self.sheets.is_empty()
    }

    /// Has `texture` hold `sheet` as its layout says, or whole for `None`.
    pub fn set(&mut self, texture: Texture, sheet: Option<Arc<PackedSheet>>) {
        let index = texture.index as usize;
        if sheet.is_some() && self.sheets.len() <= index {
            self.sheets.resize(index + 1, None);
        }
        if let Some(held) = self.sheets.get_mut(index) {
            *held = sheet;
        }
        while self.sheets.last().is_some_and(Option::is_none) {
            self.sheets.pop();
        }
    }

    /// How `texture` holds its sheet, if it's trimmed.
    pub fn get(&self, texture: Texture) -> Option<&Arc<PackedSheet>> {
        self.sheets.get(texture.index as usize)?.as_ref()
    }

    /// What draws `sprite` where `transform` places it: itself, or a sprite for each part its trimmed
    /// sheet holds.
    #[inline]
    pub(crate) fn pieces(&self, transform: Mat4, sprite: &Sprite) -> Pieces<'_> {
        match sprite.texture.and_then(|texture| self.get(texture)) {
            Some(sheet) => Pieces {
                whole: None,
                transform: match sprite.snap {
                    true => snapped(transform, sprite.rect, sheet.size),
                    false => transform,
                },
                sprite: Sprite {
                    snap: false,
                    ..*sprite
                },
                parts: Some(sheet.parts(sprite.rect)),
            },
            None => Pieces {
                whole: Some(Part {
                    middle: Vec2::ZERO,
                    size: Vec2::ONE,
                    rect: sprite.rect,
                }),
                transform,
                sprite: *sprite,
                parts: None,
            },
        }
    }

    /// What piece `part` of `sprite` drew in the frame before, as `before` has it for the whole
    /// sprite. `None` if that can't be told: it showed nothing there.
    pub(crate) fn before(
        &self,
        sprite: &Sprite,
        part: &Part,
        before: Option<CutBefore>,
    ) -> Option<CutBefore> {
        let CutBefore {
            mut transform,
            shown: (texture, rect),
        } = before?;
        let held = |texture: Option<Texture>| texture.and_then(|texture| self.get(texture));
        let sheet = held(texture);
        // The shader snaps a sprite of a whole texture. A trimmed sheet's come snapped.
        if sprite.snap && held(sprite.texture).is_some() {
            transform = snapped(transform, rect, sheet?.size);
        }
        let [least, most] = part.corners();
        let across = rect[1] - rect[0];
        let own = [rect[0] + across * least, rect[0] + across * most];
        let own = if part.is_whole() { rect } else { own };
        let rect = match sheet {
            Some(sheet) => sheet.moved(sheet.cell_of(rect)?, own.map(|at| at * sheet.size)),
            None => own,
        };
        Some(CutBefore {
            transform: part.placed(transform),
            shown: (texture, rect),
        })
    }
}

/// [`PackedSheets::pieces`]' pieces, each a transform and a sprite as the shader takes them, and
/// its part.
pub(crate) struct Pieces<'a> {
    whole: Option<Part>,
    transform: Mat4,
    sprite: Sprite,
    parts: Option<Parts<'a>>,
}

impl Iterator for Pieces<'_> {
    type Item = (Mat4, Sprite, Part);

    #[inline]
    fn next(&mut self) -> Option<Self::Item> {
        let part = match &mut self.parts {
            Some(parts) => parts.next(),
            None => self.whole.take(),
        }?;
        let sprite = Sprite {
            rect: part.rect,
            ..self.sprite
        };
        Some((part.placed(self.transform), sprite, part))
    }
}

/// `transform` with its origin at whole texels of `rect` of an even grid `size` pixels, as
/// `snapped` in `shaders/sprite.slang` moves a sprite's.
fn snapped(transform: Mat4, rect: [Vec2; 2], size: Vec2) -> Mat4 {
    let texels = (rect[1] - rect[0]).abs() * size;
    let origin = transform.w_axis.truncate();
    let mut shift = Vec3::ZERO;
    for (axis, texels) in [
        (transform.x_axis.truncate(), texels.x),
        (transform.y_axis.truncate(), texels.y),
    ] {
        let span = axis.length();
        if span > 0.0 && texels > 0.0 {
            let unit = axis / span;
            let texel = span / texels;
            let along = origin.dot(unit);
            shift += ((along / texel).round_ties_even() * texel - along) * unit;
        }
    }
    Mat4 {
        w_axis: transform.w_axis + shift.extend(0.0),
        ..transform
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::Quat;

    use super::*;

    const TEXTURE: Texture = Texture { index: 3 };

    /// A sheet of 2 by 2 cells of 16 pixels, 2 round each, in a texture of 64 by 32: its first cell a
    /// box of 6 by 8 at (4, 5), its second whole, its third nothing, its fourth a box at its left.
    fn sheets() -> PackedSheets {
        let cells = [
            [4, 5, 6, 8, 21, 3],
            [0, 0, 16, 16, 34, 2],
            [0; 6],
            [0, 2, 5, 14, 2, 14],
        ];
        let sheet = PackedSheet::new([[40, 40], [16, 16], [64, 32]], (2, 2), &cells);
        let mut sheets = PackedSheets::default();
        sheets.set(TEXTURE, Some(Arc::new(sheet.expect("it's good"))));
        sheets
    }

    /// Part of the even grid, in its pixels.
    fn rect(least: [f32; 2], most: [f32; 2]) -> [Vec2; 2] {
        [Vec2::from(least) / 40.0, Vec2::from(most) / 40.0]
    }

    fn sprite(rect: [Vec2; 2]) -> Sprite {
        Sprite {
            texture: Some(TEXTURE),
            rect,
            ..Sprite::default()
        }
    }

    /// Where a point of the even grid draws by `pieces`, and what pixel of the texture it shows.
    fn shown(sprite: &Sprite, transform: Mat4, at: [f32; 2]) -> Option<(Vec2, Vec2)> {
        let share = (Vec2::from(at) / 40.0 - sprite.rect[0]) / (sprite.rect[1] - sprite.rect[0]);
        let point = Vec3::new(share.x - 0.5, 0.5 - share.y, 0.0);
        let point = transform.transform_point3(point);
        let sheets = sheets();
        let mut found = None;
        for (transform, piece, _) in sheets.pieces(transform, sprite) {
            let own = transform.inverse().transform_point3(point);
            let share = Vec2::new(own.x + 0.5, 0.5 - own.y);
            if (share - 0.5).abs().max_element() <= 0.5 + 1e-4 {
                let uv = piece.rect[0] + (piece.rect[1] - piece.rect[0]) * share;
                assert!(found.is_none(), "pieces overlap");
                found = Some((point.truncate(), uv * Vec2::new(64.0, 32.0)));
            }
        }
        found
    }

    /// Every pixel of a box shows where its cell had it, plain, mirrored, turned and cut, and what's
    /// outside the boxes draws nothing.
    #[test]
    fn boxes_draw_where_their_cells_had_them() {
        let transform = Mat4::from_scale_rotation_translation(
            Vec3::new(3.0, 5.0, 1.0),
            Quat::from_rotation_z(0.7),
            Vec3::new(10.0, -4.0, 2.0),
        );
        let first = rect([2.0, 2.0], [18.0, 18.0]);
        let across = [
            Vec2::new(first[1].x, first[0].y),
            Vec2::new(first[0].x, first[1].y),
        ];
        for rect in [
            first,
            across,
            [first[1], first[0]],
            rect([5.0, 8.0], [40.0, 9.5]),
        ] {
            let sprite = sprite(rect);
            let (_, uv) = shown(&sprite, transform, [8.5, 9.0]).expect("it's in the box");
            assert!((uv - Vec2::new(23.5, 5.0)).length() < 1e-3, "{uv}");
            assert_eq!(
                shown(&sprite, transform, [5.2, 9.0]),
                None,
                "left of the box"
            );
        }
        let [piece] = sheets()
            .pieces(transform, &sprite(rect([7.0, 8.0], [10.0, 12.0])))
            .collect::<Vec<_>>()
            .try_into()
            .expect("one piece");
        assert_eq!(piece.0, transform, "a part inside the box keeps its square");
    }

    /// A box at its cell's edge goes on into the gutter, a clear cell draws nothing, and a sprite of
    /// the whole sheet draws a piece for each cell that shows something.
    #[test]
    fn a_whole_sheet_draws_a_piece_a_cell() {
        let whole = sprite([Vec2::ZERO, Vec2::ONE]);
        let count = |rect| sheets().pieces(Mat4::IDENTITY, &sprite(rect)).count();
        assert_eq!(count(whole.rect), 3);
        assert_eq!(count(rect([2.0, 22.0], [18.0, 38.0])), 0);
        assert_eq!(count(rect([0.0, 0.0], [5.0, 5.0])), 0);
        let (_, uv) = shown(&whole, Mat4::IDENTITY, [20.5, 0.5]).expect("a gutter");
        assert!((uv - Vec2::new(32.5, 0.5)).length() < 1e-3, "{uv}");
        let far = [f32::NAN, f32::INFINITY, 3e30].map(|x| count([Vec2::ZERO, Vec2::splat(x)]));
        assert_eq!(far, [0, 0, 3]);
    }

    /// Pieces of a sprite that snaps land on the texels its whole square does, whichever cell it
    /// shows, so a clip doesn't jitter.
    #[test]
    fn pieces_snap_as_the_whole_sprite_does() {
        for x in [0.3, 0.54, -1.46] {
            let transform = Mat4::from_translation(Vec3::new(x, 0.1, 0.0));
            let rect = rect([2.0, 2.0], [18.0, 18.0]);
            let snapping = Sprite {
                snap: true,
                ..sprite(rect)
            };
            let (at, piece, _) = sheets()
                .pieces(transform, &snapping)
                .next()
                .expect("a piece");
            assert!(!piece.snap, "the shader would snap it by its own middle");
            // Pixel 8 of the grid is 23 of the texture, 2 left of the cell's middle.
            let [least, most] = piece.rect.map(|at| at.x * 64.0);
            let along = Vec3::new((23.0 - least) / (most - least) - 0.5, 0.0, 0.0);
            let texels = at.transform_point3(along).x * 16.0 + 2.0;
            assert!(
                (texels - (x * 16.0).round_ties_even()).abs() < 1e-4,
                "{x}: {texels}"
            );
        }
    }

    /// A kept sprite's poses move to its box, and one its record can't hold isn't kept.
    #[test]
    fn a_kept_sprite_draws_its_box() {
        let sheets = sheets();
        let pose = |x: f32, turn: f32| Pose {
            translation: Vec3::new(x, 1.0, 0.0),
            rotation: Quat::from_rotation_z(turn),
            scale: Vec3::new(2.0, 2.0, 1.0),
        };
        let first = sprite(rect([2.0, 2.0], [18.0, 18.0]));
        let held = sheets.get(TEXTURE).expect("it's trimmed");
        let ([from, to], kept) = held
            .kept([pose(0.0, 0.5), pose(1.0, 0.5)], &first)
            .expect("kept");
        let [(at, piece, _)] = sheets
            .pieces(
                Mat4::from_rotation_translation(Quat::from_rotation_z(0.5), Vec3::ZERO),
                &first,
            )
            .collect::<Vec<_>>()
            .try_into()
            .expect("one piece");
        assert_eq!(kept.rect, piece.rect);
        assert!((to.translation - from.translation - Vec3::X).length() < 1e-6);
        let middle = at.w_axis.truncate() * 2.0 + Vec3::Y;
        assert!((from.translation - middle).length() < 1e-6);
        assert!((from.scale - Vec3::new(0.75, 1.0, 1.0)).length() < 0.01);
        assert!(
            held.kept([pose(0.0, 0.5), pose(0.0, 0.6)], &first)
                .is_none()
        );
        let whole = sprite([Vec2::ZERO, Vec2::ONE]);
        assert!(held.kept([pose(0.0, 0.0); 2], &whole).is_none());
        let clear = sprite(rect([2.0, 22.0], [18.0, 38.0]));
        let ([_, to], _) = held.kept([pose(0.0, 0.0); 2], &clear).expect("kept");
        assert_eq!(to.scale, Vec3::ZERO);
    }

    /// A cut sprite's frame before is cut to the same part, its cell found in its own box.
    #[test]
    fn a_pieces_frame_before_shows_the_same_part() {
        let sheets = sheets();
        let last = sprite(rect([22.0, 22.0], [38.0, 38.0]));
        let first = sprite(rect([2.0, 2.0], [18.0, 18.0]));
        let (_, _, part) = sheets
            .pieces(Mat4::IDENTITY, &last)
            .next()
            .expect("a piece");
        let before = CutBefore {
            transform: Mat4::from_translation(Vec3::X),
            shown: (first.texture, first.rect),
        };
        let cut = sheets.before(&last, &part, Some(before)).expect("tracked");
        assert_eq!(cut.transform, part.placed(before.transform));
        // The left 5 pixels of the cell and its last 14 rows, moved as the first cell's box is.
        let pixels = cut.shown.1.map(|at| at * Vec2::new(64.0, 32.0));
        assert!(
            (pixels[0] - Vec2::new(17.0, 0.0)).length() < 0.02,
            "{pixels:?}"
        );
        assert!(
            (pixels[1] - Vec2::new(22.0, 14.0)).length() < 0.02,
            "{pixels:?}"
        );
        let clear = CutBefore {
            shown: (first.texture, rect([2.0, 22.0], [18.0, 38.0])),
            ..before
        };
        assert_eq!(sheets.before(&last, &part, Some(clear)), None);
    }

    /// A light blending between a sprite's corners is the same at each of a piece's.
    #[test]
    fn a_piece_takes_the_light_at_its_corners() {
        let sheets = sheets();
        let first = sprite(rect([2.0, 2.0], [18.0, 18.0]));
        let (_, _, part) = sheets
            .pieces(Mat4::IDENTITY, &first)
            .next()
            .expect("a piece");
        let light = |x: f32, y: f32| Vec3::new(x, y, x * y);
        let corners = [
            light(0.0, 1.0),
            light(1.0, 1.0),
            light(1.0, 0.0),
            light(0.0, 0.0),
        ];
        let lit = part.lit(corners);
        let (left, right) = (4.0 / 16.0, 10.0 / 16.0);
        let (top, bottom) = (5.0 / 16.0, 13.0 / 16.0);
        let want = [
            light(left, bottom),
            light(right, bottom),
            light(right, top),
            light(left, top),
        ];
        for (lit, want) in lit.into_iter().zip(want) {
            assert!((lit - want).length() < 0.01, "{lit} {want}");
        }
    }
}
