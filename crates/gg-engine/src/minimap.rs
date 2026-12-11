//! Minimaps: the world's tile maps drawn small in a corner of the view, with markers for units,
//! the fog over them, and the view's outline.

use std::cmp::Ordering;

use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
use gg_renderer::{Projection, Sprite, Viewpoint};

use crate::canvas::{CANVAS_HEIGHT, Canvas};
use crate::draw::fog::Fogs;
use crate::draw::tile_map::{Window, sprites};
use crate::interpolation::DrawnTransforms;
use crate::{Component, TileMap, Transform};

#[cfg(test)]
mod tests;

/// Draws a minimap on the view's canvas: every [`TileMap`] in an area of the world, drawn small,
/// with each [`MapMarker`], each [`FogOfWar`](crate::FogOfWar)'s fog, and the game's view.
///
/// - **Where.** The minimap is `size` canvas units, `margin` in from the view's edge or corner
///   `anchor` names. The canvas is [`CANVAS_HEIGHT`] units high.
/// - **What.** It shows the world from `min` to `max`, fit within `size` keeping its shape. With
///   both 0, it shows every tile map's bounds. Tiles draw as their cells shrunk, so each looks like
///   its tile, in its first frame.
/// - **The view.** An orthographic game camera's view draws as an outline in `view`. An alpha of 0
///   hides it.
/// - **Drawing.** Everything draws within the minimap's rectangle, over the world and under the
///   development UI, like a layer's canvas. Only drawing reads it: it has no state.
///
/// Several draw, each its own.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Minimap {
    /// The share across, then down, of the view where it sits: 0 the left or top, 1 the right or
    /// bottom. The top right by default.
    #[reflect(default = Vec2::new(1.0, 0.0))]
    pub anchor: Vec2,
    /// How far it sits in from the view's edges at its anchor, in canvas units.
    #[reflect(min = 0.0, default = 24.0)]
    pub margin: f32,
    /// Its width and height, in canvas units.
    #[reflect(default = Vec2::splat(300.0))]
    pub size: Vec2,
    /// The world's least corner it shows, across and up. With `max`, 0 shows the tile maps'
    /// bounds.
    pub min: Vec2,
    /// The world's greatest corner it shows.
    pub max: Vec2,
    /// Linear RGBA behind the tiles: dark and half clear by default.
    #[reflect(color, default = BACKGROUND)]
    pub background: Vec4,
    /// Linear RGBA of the view's outline: white by default.
    #[reflect(color, default = Vec4::ONE)]
    pub view: Vec4,
}

/// [`Minimap::background`]'s default.
const BACKGROUND: Vec4 = Vec4::new(0.0, 0.0, 0.0, 0.6);

/// How wide the view's outline draws, in canvas units.
const OUTLINE: f32 = 2.0;

impl Default for Minimap {
    fn default() -> Self {
        Self {
            anchor: Vec2::new(1.0, 0.0),
            margin: 24.0,
            size: Vec2::splat(300.0),
            min: Vec2::ZERO,
            max: Vec2::ZERO,
            background: BACKGROUND,
            view: Vec4::ONE,
        }
    }
}

/// Shows its entity on every [`Minimap`] as a square of `color`, `size` canvas units across.
///
/// An entity that [`HideInFog`](crate::HideInFog) hides isn't shown.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct MapMarker {
    /// Linear RGBA: white by default.
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
    /// Its width, in canvas units.
    #[reflect(min = 0.0, default = 8.0)]
    pub size: f32,
}

impl Default for MapMarker {
    fn default() -> Self {
        Self {
            color: Vec4::ONE,
            size: 8.0,
        }
    }
}

/// What drawing minimaps reads: the world where it draws, the fog, the game's view and the
/// canvas's width.
pub(crate) struct Seen<'a, 'w> {
    pub(crate) drawn_transforms: &'a DrawnTransforms<'w>,
    pub(crate) fogs: &'a Fogs,
    /// The game's own viewpoint, from the frame's origin.
    pub(crate) viewpoint: Option<Viewpoint>,
    /// The canvas's width, in canvas units.
    pub(crate) width: f32,
}

/// Draws each [`Minimap`] of the world on `canvas`, whose anchor is the view's middle.
pub(crate) fn draw(seen: &Seen<'_, '_>, canvas: &mut Canvas<'_>) {
    let world = seen.drawn_transforms.world();
    let Some(minimap) = world.component::<Minimap>() else {
        return;
    };
    for rows in world.tables() {
        let Some(minimaps) = rows.column::<Minimap>(minimap) else {
            continue;
        };
        for minimap in minimaps {
            draw_one(seen, minimap, canvas);
        }
    }
    canvas.set_clip(None);
}

/// Draws `minimap` on `canvas`, anchored at the view's middle.
fn draw_one(seen: &Seen<'_, '_>, minimap: &Minimap, canvas: &mut Canvas<'_>) {
    let (world, origin) = (
        seen.drawn_transforms.world(),
        seen.drawn_transforms.origin(),
    );
    let size = minimap.size;
    if !(size.x > 0.0 && size.y > 0.0 && size.is_finite()) {
        return;
    }
    let [low, high] = rectangle(minimap, seen.width);
    canvas.set_clip(Some([low, high]));
    let middle = (low + high) / 2.0;
    if minimap.background.w > 0.0 {
        let sprite = Sprite {
            color: minimap.background,
            ..Sprite::default()
        };
        let behind =
            Mat4::from_translation(middle.extend(0.0)) * Mat4::from_scale(size.extend(1.0));
        canvas.draw_sprite(behind, sprite);
    }
    // The area shown, from the frame's origin.
    let Some((least, most)) = area(seen, minimap) else {
        return;
    };
    let span = most - least;
    let scale = if span.x * size.y > span.y * size.x {
        size.x / span.x
    } else {
        size.y / span.y
    };
    if !(scale > 0.0 && scale.is_finite()) {
        return;
    }
    // From the frame's origin in the world to the canvas.
    let to_canvas = Mat4::from_translation(middle.extend(0.0))
        * Mat4::from_scale(Vec3::new(scale, scale, 1.0))
        * Mat4::from_translation((-(least + most) / 2.0).extend(0.0));
    // Only x and y: a tile map's z mustn't move what draws on the canvas.
    let flat = |matrix: Mat4| {
        let mut matrix = to_canvas * matrix;
        matrix.w_axis.z = 0.0;
        matrix
    };
    if let (Some(transform), Some(tile_map)) =
        (world.component::<Transform>(), world.component::<TileMap>())
    {
        for (table, rows) in world.tables().iter().enumerate() {
            let (Some(maps), true) = (rows.column::<TileMap>(tile_map), rows.has(transform)) else {
                continue;
            };
            for (row, map) in maps.iter().enumerate() {
                let matrix = flat(seen.drawn_transforms.matrix(table, row));
                let described = map.sheet.and_then(|sheet| world.assets().sheet(sheet));
                let tiles = sprites(map, matrix, (Vec4::ONE, described), 0.0, Window::ALL);
                for (at, sprite, _) in tiles {
                    canvas.draw_sprite(at, sprite);
                }
            }
        }
    }
    seen.fogs
        .draw(|fogged, run, sprite| canvas.draw_sprite(flat(fogged.matrix) * run, sprite));
    if let (Some(transform), Some(marker)) = (
        world.component::<Transform>(),
        world.component::<MapMarker>(),
    ) {
        for (table, rows) in world.tables().iter().enumerate() {
            let (Some(markers), true) = (rows.column::<MapMarker>(marker), rows.has(transform))
            else {
                continue;
            };
            for (row, (marker, &entity)) in markers.iter().zip(rows.entities()).enumerate() {
                if seen.fogs.hides(entity)
                    || marker.size.partial_cmp(&0.0) != Some(Ordering::Greater)
                {
                    continue;
                }
                let at = seen.drawn_transforms.matrix(table, row).w_axis.truncate();
                let at = to_canvas.transform_point3(at).truncate();
                let sprite = Sprite {
                    color: marker.color,
                    ..Sprite::default()
                };
                let square = Mat4::from_translation(at.extend(0.0))
                    * Mat4::from_scale(Vec3::new(marker.size, marker.size, 1.0));
                canvas.draw_sprite(square, sprite);
            }
        }
    }
    if let Some(viewpoint) = seen.viewpoint
        && let Projection::Orthographic { height, .. } = viewpoint.projection
        && minimap.view.w > 0.0
    {
        let at = (viewpoint.position - origin).as_vec3().truncate();
        let half = Vec2::new(height * seen.width / CANVAS_HEIGHT, height) / 2.0;
        let low = to_canvas
            .transform_point3((at - half).extend(0.0))
            .truncate();
        let high = to_canvas
            .transform_point3((at + half).extend(0.0))
            .truncate();
        outline(canvas, low, high, minimap.view);
    }
}

/// `minimap`'s rectangle on a canvas `width` units wide, from the view's middle, +Y up: its least
/// corner, then its greatest.
fn rectangle(minimap: &Minimap, width: f32) -> [Vec2; 2] {
    let (view, size, anchor, margin) = (
        Vec2::new(width, CANVAS_HEIGHT),
        minimap.size,
        minimap.anchor,
        minimap.margin,
    );
    // The view's edges are at ±half; the anchor slides the rectangle from one edge to the other,
    // and the margin pushes it in from the edge it's at.
    let low = Vec2::new(
        (anchor.x - 0.5) * view.x - anchor.x * size.x + (1.0 - 2.0 * anchor.x) * margin,
        (0.5 - anchor.y) * view.y - (1.0 - anchor.y) * size.y - (1.0 - 2.0 * anchor.y) * margin,
    );
    [low, low + size]
}

/// The area `minimap` shows, its least and greatest corners from the frame's origin: its own, or
/// the tile maps' bounds. `None` if that has no area.
fn area(seen: &Seen<'_, '_>, minimap: &Minimap) -> Option<(Vec2, Vec2)> {
    let drawn_transforms = seen.drawn_transforms;
    let origin = drawn_transforms.origin().truncate();
    let (least, most) = if minimap.min != Vec2::ZERO || minimap.max != Vec2::ZERO {
        let from = |at: Vec2| (at.as_dvec2() - origin).as_vec2();
        (from(minimap.min), from(minimap.max))
    } else {
        let world = drawn_transforms.world();
        let transform = world.component::<Transform>()?;
        let tile_map = world.component::<TileMap>()?;
        let mut least = Vec2::splat(f32::INFINITY);
        let mut most = Vec2::splat(f32::NEG_INFINITY);
        for (table, rows) in world.tables().iter().enumerate() {
            let (Some(maps), true) = (rows.column::<TileMap>(tile_map), rows.has(transform)) else {
                continue;
            };
            for (row, map) in maps.iter().enumerate() {
                let columns = map.tiles.iter().map(|row| row.chars().count()).max();
                let size = Vec2::new(columns.unwrap_or(0) as f32, map.tiles.len() as f32);
                let matrix = drawn_transforms.matrix(table, row);
                for corner in [
                    Vec2::ZERO,
                    Vec2::new(size.x, 0.0),
                    Vec2::new(0.0, -size.y),
                    Vec2::new(size.x, -size.y),
                ] {
                    let at = matrix.transform_point3(corner.extend(0.0)).truncate();
                    least = Vec2::new(least.x.min(at.x), least.y.min(at.y));
                    most = Vec2::new(most.x.max(at.x), most.y.max(at.y));
                }
            }
        }
        (least, most)
    };
    let span = most - least;
    (span.x > 0.0 && span.y > 0.0 && span.is_finite()).then_some((least, most))
}

/// Draws the outline of the rectangle from `low` to `high` on `canvas`, [`OUTLINE`] wide, inside
/// it.
fn outline(canvas: &mut Canvas<'_>, low: Vec2, high: Vec2, color: Vec4) {
    let sprite = Sprite {
        color,
        ..Sprite::default()
    };
    let (size, w) = (high - low, OUTLINE);
    let sides = [
        (Vec2::new(low.x, low.y), Vec2::new(size.x, w)),
        (Vec2::new(low.x, high.y - w), Vec2::new(size.x, w)),
        (Vec2::new(low.x, low.y), Vec2::new(w, size.y)),
        (Vec2::new(high.x - w, low.y), Vec2::new(w, size.y)),
    ];
    for (at, size) in sides {
        let side = Mat4::from_translation((at + size / 2.0).extend(0.0))
            * Mat4::from_scale(size.extend(1.0));
        canvas.draw_sprite(side, sprite);
    }
}
