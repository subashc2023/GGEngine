//! Juice for platformer motors: squash and stretch, and a dash's afterimages, drawn only.
//!
//! Each frame draws them from the motor's state and the frame's place between ticks. So no hash,
//! snapshot, scene or recording holds them, only the components they're drawn from, and a rewind
//! or replay draws them alike.

use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
use gg_renderer::Draws;

use crate::interpolation::DrawnTransforms;
use crate::{Component, Entity, Flipbook, PlatformerMotor, Sprite, Tick, Transform};

#[cfg(test)]
mod tests;

/// Draws its entity's [`PlatformerMotor`] with juice: its sprite squashes as it lands and
/// stretches as it jumps, and afterimages trail its dashes.
///
/// Only drawing changes. The entity's transform stays as physics left it, and the world holds
/// nothing of the effects but this component. The motor's events (`Landed` and the rest) are for
/// what the world does hold, such as a particle burst of dust or a camera's shake.
///
/// - A squash or stretch eases back over `recover`. The later of a landing and a jump shows.
/// - It squashes about `pivot`, which stays put, such as the feet.
/// - `afterimages` copies of its sprite, tinted by `afterimage_color`, lie evenly between where a
///   dash started and where it is. They fade over `afterimage_time` from the dash's start, the
///   oldest faintest.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct MotorJuice {
    /// How much a landing squashes: wider and shorter by this share.
    #[reflect(min = 0.0, max = 1.0, default = 0.3)]
    pub squash: f32,
    /// How much a jump stretches: taller and narrower by this share.
    #[reflect(min = 0.0, max = 1.0, default = 0.25)]
    pub stretch: f32,
    /// How long a squash or stretch takes to ease back, in seconds.
    #[reflect(min = 0.0, default = 0.15)]
    pub recover: f32,
    /// The point that stays put as it squashes, in its entity's space: the feet of a unit sprite.
    #[reflect(default = Vec2::new(0.0, -0.5))]
    pub pivot: Vec2,
    /// How many afterimages trail a dash: none at 0.
    #[reflect(default = 4)]
    pub afterimages: u32,
    /// How long from a dash's start its afterimages take to fade out, in seconds.
    #[reflect(min = 0.0, default = 0.25)]
    pub afterimage_time: f32,
    /// What afterimages' sprites' colors multiply by, linear.
    #[reflect(color, default = AFTERIMAGE)]
    pub afterimage_color: Vec4,
}

/// Afterimages' default tint: a pale blue, half seen.
const AFTERIMAGE: Vec4 = Vec4::new(0.55, 0.8, 1.0, 0.5);

impl Default for MotorJuice {
    fn default() -> Self {
        Self {
            squash: 0.3,
            stretch: 0.25,
            recover: 0.15,
            pivot: Vec2::new(0.0, -0.5),
            afterimages: 4,
            afterimage_time: 0.25,
            afterimage_color: AFTERIMAGE,
        }
    }
}

impl MotorJuice {
    /// How much `motor`'s sprite scales across and up, `alpha` of the way through the tick after
    /// its latest: 1 and 1 at rest.
    pub fn scale(&self, motor: &PlatformerMotor, alpha: f32) -> Vec2 {
        let eased = |ticks: u32| {
            let seconds = (ticks as f32 + alpha) * Tick::SECONDS;
            match self.recover > 0.0 && seconds < self.recover {
                true => 1.0 - seconds / self.recover,
                false => 0.0,
            }
        };
        if motor.since_land <= motor.since_jump {
            let squash = self.squash * eased(motor.since_land);
            Vec2::new(1.0 + squash, 1.0 - squash)
        } else {
            let stretch = self.stretch * eased(motor.since_jump);
            Vec2::new(1.0 - stretch, 1.0 + stretch)
        }
    }

    /// How much an afterimage of `motor`'s dash shows, `alpha` of the way through the tick: 1 as
    /// the dash starts, fading to 0 by `afterimage_time`.
    fn fade(&self, motor: &PlatformerMotor, alpha: f32) -> f32 {
        let seconds = (motor.since_dash as f32 + alpha) * Tick::SECONDS;
        match self.afterimage_time > 0.0 && seconds < self.afterimage_time {
            true => 1.0 - seconds / self.afterimage_time,
            false => 0.0,
        }
    }
}

/// How each juiced motor's entity scales this frame, kept between frames.
///
/// It allocates nothing once grown.
#[derive(Default)]
pub(crate) struct Squashes {
    /// By slot: the entity squashed there, its scale and pivot; [`Entity::DEAD`] for none.
    by_slot: Vec<(Entity, Vec2, Vec2)>,
    /// The slots squashed this frame, unset at the next.
    set: Vec<u32>,
}

impl Squashes {
    /// Finds the scale of each entity with a [`MotorJuice`] and a [`PlatformerMotor`] that
    /// squashes or stretches this frame.
    pub(crate) fn find(&mut self, drawn_transforms: &DrawnTransforms<'_>) {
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
    pub(crate) fn on(&self, entity: Entity, matrix: Mat4) -> Mat4 {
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
    pub(crate) fn any(&self) -> bool {
        !self.set.is_empty()
    }
}

/// Draws the afterimages of each dash of a [`PlatformerMotor`] with a [`MotorJuice`], a
/// [`Sprite`] and a [`Transform`], where its entity draws.
///
/// Each is its sprite as drawn, the flipbook's cell included, tinted. It draws over the world's
/// sprites, and a pick of it finds its entity.
pub(crate) fn draw_afterimages(drawn_transforms: &DrawnTransforms<'_>, draws: &mut Draws) {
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
            let fade = juice.fade(motor, alpha);
            if juice.afterimages == 0 || fade <= 0.0 {
                continue;
            }
            let matrix = drawn_transforms.matrix(table, row);
            let now = matrix.w_axis.truncate();
            let from = (motor.dash_from - origin).as_vec3();
            let from = Vec3::new(from.x, from.y, now.z);
            let mut shown = sprites[row];
            if let Some(flipbooks) = flipbooks {
                shown.rect = flipbooks[row].shown(shown.rect);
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
