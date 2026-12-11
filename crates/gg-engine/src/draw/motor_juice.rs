//! Platformer motors' juice as each frame draws it: squash and stretch, and dash afterimages.

use gg_core::math::{Mat4, Vec2, Vec3};
use gg_renderer::{Draws, Sprite};

use crate::animation;
use crate::interpolation::DrawnTransforms;
use crate::{Entity, Flipbook, MotorJuice, PlatformerMotor, Tick, Transform};

/// How much an afterimage of `motor`'s dash shows, `alpha` of the way through the tick: 1 as the
/// dash starts, fading to 0 by `afterimage_time`.
fn fade(juice: &MotorJuice, motor: &PlatformerMotor, alpha: f32) -> f32 {
    let seconds = (motor.since_dash as f32 + alpha) * Tick::SECONDS;
    match juice.afterimage_time > 0.0 && seconds < juice.afterimage_time {
        true => 1.0 - seconds / juice.afterimage_time,
        false => 0.0,
    }
}

/// How each juiced motor's entity scales this frame, kept between frames.
///
/// It allocates nothing once grown.
#[derive(Default)]
pub(super) struct Squashes {
    /// By slot: the entity squashed there, its scale and pivot; [`Entity::DEAD`] for none.
    by_slot: Vec<(Entity, Vec2, Vec2)>,
    /// The slots squashed this frame, unset at the next.
    set: Vec<u32>,
}

impl Squashes {
    /// Finds the scale of each entity with a [`MotorJuice`] and a [`PlatformerMotor`] that
    /// squashes or stretches this frame.
    pub(super) fn find(&mut self, drawn_transforms: &DrawnTransforms<'_>) {
        for &slot in &self.set {
            self.by_slot[slot as usize].0 = Entity::DEAD;
        }
        self.set.clear();
        let world = drawn_transforms.world();
        let (Some(juice), Some(motor)) = (
            world.component::<MotorJuice>(),
            world.component::<PlatformerMotor>(),
        ) else {
            return;
        };
        let alpha = drawn_transforms.alpha();
        for rows in world.tables() {
            let (Some(juices), Some(motors)) = (
                rows.column::<MotorJuice>(juice),
                rows.column::<PlatformerMotor>(motor),
            ) else {
                continue;
            };
            for ((&entity, juice), motor) in rows.entities().iter().zip(juices).zip(motors) {
                let scale = juice.scale(motor, alpha);
                if scale == Vec2::ONE {
                    continue;
                }
                let slot = entity.slot();
                if self.by_slot.len() <= slot {
                    self.by_slot
                        .resize(slot + 1, (Entity::DEAD, Vec2::ONE, Vec2::ZERO));
                }
                self.by_slot[slot] = (entity, scale, juice.pivot);
                self.set.push(slot as u32);
            }
        }
    }

    /// `matrix`, squashed as `entity` is.
    pub(super) fn on(&self, entity: Entity, matrix: Mat4) -> Mat4 {
        match self.by_slot.get(entity.slot()) {
            Some(&(squashed, scale, pivot)) if squashed == entity => {
                let pivot = pivot.extend(0.0);
                matrix
                    * Mat4::from_translation(pivot)
                    * Mat4::from_scale(scale.extend(1.0))
                    * Mat4::from_translation(-pivot)
            }
            _ => matrix,
        }
    }

    /// Whether any entity squashes this frame.
    pub(super) fn any(&self) -> bool {
        !self.set.is_empty()
    }
}

/// Draws the afterimages of each dash of a [`PlatformerMotor`] with a [`MotorJuice`], a
/// [`Sprite`] and a [`Transform`], where its entity draws.
///
/// Each is its sprite as drawn, the flipbook's cell included, tinted. It draws over the world's
/// sprites, and a pick of it finds its entity.
pub(super) fn draw_afterimages(drawn_transforms: &DrawnTransforms<'_>, draws: &mut Draws) {
    let world = drawn_transforms.world();
    let (Some(juice), Some(motor), Some(sprite), Some(transform)) = (
        world.component::<MotorJuice>(),
        world.component::<PlatformerMotor>(),
        world.component::<Sprite>(),
        world.component::<Transform>(),
    ) else {
        return;
    };
    let flipbook = world.component::<Flipbook>();
    let alpha = drawn_transforms.alpha();
    let origin = drawn_transforms.origin();
    for (table, rows) in world.tables().iter().enumerate() {
        let (Some(juices), Some(motors), Some(sprites)) = (
            rows.column::<MotorJuice>(juice),
            rows.column::<PlatformerMotor>(motor),
            rows.column::<Sprite>(sprite),
        ) else {
            continue;
        };
        if !rows.has(transform) {
            continue;
        }
        let flipbooks = flipbook.and_then(|id| rows.column::<Flipbook>(id));
        for (row, &entity) in rows.entities().iter().enumerate() {
            let (juice, motor) = (&juices[row], &motors[row]);
            let fade = fade(juice, motor, alpha);
            if juice.afterimages == 0 || fade <= 0.0 {
                continue;
            }
            let matrix = drawn_transforms.matrix(table, row);
            let now = matrix.w_axis.truncate();
            let from = (motor.dash_from - origin).as_vec3();
            let from = Vec3::new(from.x, from.y, now.z);
            let mut shown = sprites[row];
            if let Some(flipbooks) = flipbooks {
                shown.rect = animation::shown(&flipbooks[row], shown.rect);
            }
            let id = world.id(entity).map_or(0, |id| id.get());
            let count = juice.afterimages;
            let images = (0..count).map(|image| {
                let along = (image + 1) as f32 / (count + 1) as f32;
                let mut at = matrix;
                at.w_axis = from.lerp(now, along).extend(1.0);
                let mut sprite = shown;
                sprite.color *= juice.afterimage_color;
                sprite.color.w *= fade * along;
                (at, sprite, id)
            });
            draws.extend_sprites(images);
        }
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{Vec4, Vec4Swizzles};

    use super::*;
    use crate::World;

    /// A squashed entity's matrix scales about its pivot, which stays put; others' stay as they
    /// were, and dash afterimages fade over `afterimage_time`.
    #[test]
    fn a_squash_keeps_its_pivot_put() {
        let juice = MotorJuice::default();
        let mut motor = PlatformerMotor {
            since_dash: 0,
            ..PlatformerMotor::default()
        };
        assert_eq!(fade(&juice, &motor, 0.0), 1.0);
        motor.since_dash = 16;
        assert_eq!(fade(&juice, &motor, 0.0), 0.0);

        let mut world = World::default();
        let [squashed, other] = [(), ()].map(|()| world.spawn(()));
        let mut squashes = Squashes::default();
        let slot = squashed.slot();
        squashes
            .by_slot
            .resize(slot + 1, (Entity::DEAD, Vec2::ONE, Vec2::ZERO));
        squashes.by_slot[slot] = (squashed, Vec2::new(1.5, 0.5), Vec2::new(0.0, -0.5));
        squashes.set.push(slot as u32);
        let placed = Mat4::from_translation(Vec3::new(3.0, 2.0, 0.0));
        let matrix = squashes.on(squashed, placed);
        let feet = matrix * Vec4::new(0.0, -0.5, 0.0, 1.0);
        assert_eq!(feet.xyz(), Vec3::new(3.0, 1.5, 0.0));
        let head = matrix * Vec4::new(0.5, 0.5, 0.0, 1.0);
        assert_eq!(head.xyz(), Vec3::new(3.75, 2.0, 0.0));
        assert_eq!(squashes.on(other, placed), placed);
        assert!(squashes.any());
    }
}
