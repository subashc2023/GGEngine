//! Hitboxes' outlines: hurt boxes in blue and attack boxes in red, drawn where their entities
//! draw.

use gg_core::math::{DAffine3, Mat4, Vec4};
use gg_renderer::{Draws, Shaders, Sprite};

use crate::interpolation::DrawnTransforms;
use crate::{Entity, Flipbook, HitboxKind, Hitboxes, Transform, World};

/// Hurt boxes' outlines, linear: blue.
const HURT: Vec4 = Vec4::new(0.2, 0.55, 1.0, 1.0);
/// Attack boxes' outlines, linear: red.
const ATTACK: Vec4 = Vec4::new(1.0, 0.12, 0.12, 1.0);
/// How wide outlines draw, in points, like colliders' outlines.
const WIDTH: f32 = 2.0;

/// The cell `entity`'s flipbook shows, 0 without one, and whether its sprite is flipped across.
fn shown(world: &World, entity: Entity) -> (u32, bool) {
    let cell = world.get::<Flipbook>(entity).map_or(0, Flipbook::cell);
    let flipped =
        (world.get::<Sprite>(entity)).is_some_and(|sprite| sprite.rect[0].x > sprite.rect[1].x);
    (cell, flipped)
}

/// Draws the boxes out of each [`Hitboxes`] whose entity has a [`Transform`], where it draws:
/// hurt boxes in blue and attack boxes in red, 2 points wide like colliders' outlines.
///
/// `scale` is the window's points to pixels. A pick of an outline finds its entity.
pub(crate) fn draw_hitboxes(
    world: &World,
    drawn_transforms: &DrawnTransforms<'_>,
    scale: f32,
    draws: &mut Draws,
    shaders: &mut Shaders,
) {
    let (Some(transform), Some(component)) = (
        world.component::<Transform>(),
        world.component::<Hitboxes>(),
    ) else {
        return;
    };
    let _zone = gg_core::zone!();
    for (table, rows) in world.tables().iter().enumerate() {
        let Some(column) = rows.column::<Hitboxes>(component) else {
            continue;
        };
        if !rows.has(transform) {
            continue;
        }
        for (row, (&entity, hitboxes)) in rows.entities().iter().zip(column).enumerate() {
            let matrix = drawn_transforms.matrix(table, row);
            let placed = DAffine3::from_mat4(matrix.as_dmat4());
            let (cell, flipped) = shown(world, entity);
            let id = world.id(entity).expect("a table's rows are alive").get();
            for hitbox in hitboxes.out_on(cell) {
                let [min, max] = hitbox.bounds(&placed, flipped);
                let middle = ((min + max) * 0.5).as_vec2().extend(matrix.w_axis.z);
                let size = (max - min).as_vec2().extend(1.0);
                let rect = Mat4::from_translation(middle) * Mat4::from_scale(size);
                let color = match hitbox.kind {
                    HitboxKind::Hurt => HURT,
                    HitboxKind::Attack => ATTACK,
                };
                draws.push_rect(shaders, rect, color, WIDTH * scale, id);
            }
        }
    }
}
