//! Animation at the world's ticks: sprite flipbooks, tweens of components' fields, models' clips
//! (which move skinned meshes' joints) and state machines over them. See
//! [Animation](../../../../ARCHITECTURE.md#animation).
//!
//! State lives in components and steps by [`Tick::DT`](crate::Tick::DT) at each tick a layer runs
//! [`step_animation`], so snapshots, replays and peers see it alike.

mod baked;
mod flipbook;
mod gait;
mod player;
mod states;
mod tween;

pub use baked::{BakedSprite, SheetClip, warn_of_miscut};
pub use flipbook::Flipbook;
pub use gait::{Gait, GaitPace};
pub use player::{AnimationPlayer, Play};
pub use player::{PLAY_BYTES, PLAYER_BYTES};
pub use states::{
    AnimationParam, AnimationState, AnimationStates, BlendPoint, ParamCondition, ParamTest,
    ParamValue, StateMotion, StateTransition,
};
pub use tween::{Curve, Ease, Tween, TweenValue, Tweens};

use std::mem;

use gg_core::Result;
use gg_core::math::Vec2;
use gg_renderer::{Sprite, Texture};
use gg_world::registry::Assets;

use player::SpareNames;

use crate::skeleton;

use crate::sealed::Sealed;
use crate::{Entity, Reflect, World};

/// What animation adds to [`World`]: playing models' clips, tweening fields and setting state
/// machines' parameters.
///
/// It's implemented only for `World`. The prelude brings it in scope.
pub trait WorldAnimation: Sealed {
    /// Has `entity`, a model's root, play its model's `clip`, cross-fading over `fade` seconds.
    ///
    /// The cross-fade starts from what the entity's [`AnimationPlayer`] plays. Every other play
    /// eases to weight 0 and leaves there. `clip` eases to 1 from where it is. If `clip` isn't
    /// playing, it starts from its start at weight 0, looping. A fade of 0 cuts at once. Gives the
    /// entity an animation player if it has none.
    ///
    /// # Errors
    ///
    /// - `animation.no_clip`, naming the model's clips: no [`ModelRoot`](crate::ModelRoot), or no
    ///   such clip.
    /// - `reflect.out_of_range`: `fade` is negative or NaN.
    fn play(&mut self, entity: Entity, clip: &str, fade: f32) -> Result<()>;

    /// What shows `name` of the baked sheet whose colors are `sheet`, a texture added from
    /// `<name>.png` with `<name>.sheet` beside it (`gg art bake`).
    ///
    /// `name` is a clip's (`"run"`), a model's (`"tree"`), or both for a clip several models have
    /// (`"fox/run"`). `None` if the sheet has no such name or isn't a baked one.
    ///
    /// ```ignore
    /// let run = world.baked(sheet, "run").expect("the sheet has a run");
    /// let body = world.spawn((run.transform, run.sprite, run.flipbook, run.clip));
    /// // Later, in a tick:
    /// world.get_mut::<SheetClip>(body).expect("its clip").play("jump");
    /// ```
    fn baked(&self, sheet: Texture, name: &str) -> Option<BakedSprite>;

    /// Starts `tween` on `entity` in its [`Tweens`].
    ///
    /// The tween replaces a tween of the same field, or else is appended. The `Tweens` is created
    /// if there is none.
    ///
    /// Starts nothing and fails with:
    ///
    /// - `ecs.no_entity` if `entity` isn't alive;
    /// - what the tween's first step would fail with: `reflect.unknown_type`,
    ///   `reflect.missing_component` or `reflect.no_field` for a field it hasn't, and
    ///   `reflect.wrong_kind` for ends of another kind than the field;
    /// - `reflect.out_of_range` for a duration that is negative or NaN, like a scene's is refused.
    fn tween(&mut self, entity: Entity, tween: Tween) -> Result<()>;

    /// Sets parameter `name` of `entity`'s [`AnimationStates`] to `value`, like
    /// [`AnimationStates::set_param`].
    ///
    /// `world.set_param(fox, "speed", 2.5)` sets a float, and
    /// `world.set_param(fox, "pounce", true)` sets a bool or trigger.
    ///
    /// # Errors
    ///
    /// - `ecs.no_entity`: `entity` isn't alive.
    /// - `reflect.missing_component`: it has no state machine.
    /// - Those of `AnimationStates::set_param`.
    fn set_param(&mut self, entity: Entity, name: &str, value: impl Into<ParamValue>)
    -> Result<()>;
}

impl WorldAnimation for World {
    fn play(&mut self, entity: Entity, clip: &str, fade: f32) -> Result<()> {
        player::play(self, entity, clip, fade)
    }

    fn baked(&self, sheet: Texture, name: &str) -> Option<BakedSprite> {
        baked::baked(self, sheet, name)
    }

    fn tween(&mut self, entity: Entity, tween: Tween) -> Result<()> {
        tween::tween(self, entity, tween)
    }

    fn set_param(
        &mut self,
        entity: Entity,
        name: &str,
        value: impl Into<ParamValue>,
    ) -> Result<()> {
        states::set_param(self, entity, name, value)
    }
}

/// The rectangle of the cell `flipbook` shows on `sprite`, flipped where the sprite's is flipped.
///
/// `sheets` are the world's assets for an entity with a [`SheetClip`], whose cells show inside
/// their gutters, and `None` for one without.
#[doc(hidden)]
pub fn shown(flipbook: &Flipbook, sprite: &Sprite, sheets: Option<&Assets>) -> [Vec2; 2] {
    let sheet = sheets.and_then(|assets| assets.sheet(sprite.texture?));
    flipbook.shown(sprite.rect, sheet.map(|sheet| &sheet.cells))
}

/// How an animation goes on once it reaches its end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum Playback {
    /// Stops at the end. A flipbook stays on its last cell, and a clip on its last pose. A tween
    /// leaves its field at its end and leaves its entity's [`Tweens`].
    #[default]
    Once,
    /// Starts again from the start.
    Loop,
    /// Goes back to the start, then forward again, and so on.
    PingPong,
}

/// Marks a world whose animation a layer has stepped, so scripts warn of tweens and clips started
/// where none does.
#[derive(Clone, Copy, Debug)]
pub struct Stepped;

/// Steps `world`'s animation one [`Tick::DT`](crate::Tick::DT), as a system in a layer's tick.
///
/// Run it after what starts tweens, plays clips and sets state machines' parameters, such as
/// scripts. Run it before physics, because physics takes in bodies where animation put them. It
/// fills [`TileGen`](crate::TileGen)s' maps, steps [`TileRules`](crate::TileRules), then
/// [`Sand`](crate::Sand) grids, then [`Gait`]s, [`SheetClip`]s and [`Flipbook`]s, then
/// [`Clock`](crate::Clock)s, then [`Tweens`], then [`AnimationStates`] (which set their animation players' plays), then
/// [`AnimationPlayer`]s. Last, it despawns the one-shot particle effects that are done
/// ([`DespawnWhenDone`](crate::DespawnWhenDone)).
pub fn step_animation(world: &mut World) {
    let _zone = gg_core::zone!();
    if world.resource::<Stepped>().is_none() {
        world.insert_resource(Stepped);
    }
    crate::tile_gen::fill(world);
    crate::tile_world::stream(world);
    crate::tile_rules::step(world);
    crate::sand::step(world);
    gait::step(world);
    baked::step(world);
    flipbook::step(world);
    crate::clock::step(world);
    tween::step(world);
    let spare = world.resource_mut::<SpareNames>().map(mem::take);
    let mut spare = spare.unwrap_or_default();
    states::step(world, &mut spare);
    player::step(world, &mut spare);
    match world.resource_mut::<SpareNames>() {
        Some(kept) => *kept = spare,
        None => drop(world.insert_resource(spare)),
    }
    crate::particles::finish_emitters(world);
}

/// Takes `dt` seconds from `delay`, and returns those of `dt` past it: all of `dt` without a delay,
/// and 0 while the delay lasts.
///
/// `-delay` is the time past the wait, exactly, because negating a float doesn't round.
fn waited(delay: &mut f32, dt: f32) -> f32 {
    if *delay <= 0.0 {
        return dt;
    }
    *delay -= dt;
    if *delay > 0.0 {
        return 0.0;
    }
    let past = -*delay;
    *delay = 0.0;
    past
}

#[cfg(test)]
mod tests {
    use gg_core::math::{Quat, Vec3};

    use super::*;
    use crate::{Sprite, Transform};

    /// The world's hash after four seconds of flipbooks and tweens.
    ///
    /// The flipbooks play each playback. The tweens play each curve and ease on positions,
    /// rotations and a sprite's alpha. The hash is a reference CI checks on every platform, because
    /// curves reach libm and rotations reach glam's slerp. A difference on only some platforms is a
    /// determinism bug, not a value to change.
    #[test]
    fn animation_hashes_as_its_reference_says() {
        let logged = crate::testing::logged();
        let mut world = World::seeded(7);
        let curves = [
            Curve::Linear,
            Curve::Sine,
            Curve::Quad,
            Curve::Cubic,
            Curve::Back,
            Curve::Elastic,
            Curve::Bounce,
        ];
        let playbacks = [Playback::Once, Playback::Loop, Playback::PingPong];
        for (i, curve) in curves.into_iter().enumerate() {
            for (j, ease) in [Ease::In, Ease::Out, Ease::InOut].into_iter().enumerate() {
                let playback = playbacks[(i + j) % 3];
                let flipbook = Flipbook {
                    columns: 4,
                    rows: 4,
                    first: i as u32,
                    frames: 5 + j as u32,
                    rate: 7.0 + i as f32,
                    playback,
                    delay: 0.1 * j as f32,
                    time: 0.0,
                };
                let entity = world.spawn((Transform::IDENTITY, Sprite::default(), flipbook));
                let to = Vec3::new(1.0, 2.0, 3.0);
                let duration = 0.7 + 0.3 * i as f32;
                let turned = Quat::from_rotation_y(2.0);
                let tweens = [
                    Tween::new("Transform", "translation", Vec3::ZERO, to, duration),
                    Tween::new("Transform", "rotation", Quat::IDENTITY, turned, 1.3),
                    Tween::new("Sprite", "color.w", 0.9, 0.2, 0.45),
                ];
                for tween in tweens {
                    let tween = Tween {
                        curve,
                        ease,
                        playback,
                        ..tween
                    };
                    world.tween(entity, tween).expect("fields of their kinds");
                }
            }
        }
        for _ in 0..256 {
            step_animation(&mut world);
        }
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert!(codes.is_empty(), "every tween set its field: {codes:?}");
        let content = world.hash().content;
        assert_eq!(content, 0x5041_4ede_69d6_cf4c, "{content:#018x}");
    }
}
