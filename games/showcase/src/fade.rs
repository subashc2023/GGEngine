//! The fade that hides a change of view while its light settles.
//!
//! A cut to another scenery starts the light that surfaces bounce from nothing, and it takes some 45 to
//! 60 frames to settle. So a pick of such a view darkens the picture, changes the view in the dark, and
//! brings the picture back once the light has settled. That's soon where the scenery was there before.
//! Runs for tools change views at once, so what they capture right after a pick isn't dark.

use gg_engine::prelude::*;
use gg_engine::{Environment, Queue};

use crate::Command;
use crate::components::View;

/// How long the picture takes to go dark, and to come back, in seconds.
const DARKENS: f32 = 0.12;
const RETURNS: f32 = 0.3;

/// The frames that a view draws in the dark at least, because how its light is comes back a few frames
/// after it draws.
const LEAST: u32 = 8;

/// The most: what a cut's light takes to settle, and some more. Where the view turns meanwhile, or a
/// lamp flickers, light never counts as settled, though by then it's about as right.
const MOST: u32 = 64;

/// The longest that the picture stays dark where frames are few, in seconds of which a frame takes
/// [`HITCH`] at most. So below 20 frames a second it's some 50 frames, in which a cut's light settles.
const LONGEST: f32 = 2.5;

/// The most of [`LONGEST`] that a frame takes, in seconds. A view's first frame can take a second, and
/// its light settles by frames.
const HITCH: f32 = 0.05;

/// Where a change of view is.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum Step {
    /// None goes on: the picture is back, or on its way.
    #[default]
    Shows,
    /// The picture goes dark, for the view of `order`.
    Darkens { order: u32 },
    /// The view of `order` settles in the dark, for `frames` since the world changed to it.
    Settles {
        order: u32,
        frames: u32,
        waited: f32,
    },
}

/// Whether the view of `order` isn't the one shown, and its surfaces bounce light. As the engine
/// picks, a view renders with its camera's [`Environment`], else with one on no camera.
fn bounces_light(world: &World, order: u32) -> bool {
    let picked = (world.query::<(Entity, &Camera, &View)>())
        .find(|(_, camera, view)| view.order == order && !camera.primary);
    let shared = || {
        (world.query::<(Entity, &Environment)>())
            .find(|&(entity, _)| world.get::<Camera>(entity).is_none())
            .map(|(_, environment)| environment)
    };
    picked
        .and_then(|(camera, ..)| world.get::<Environment>(camera).or_else(shared))
        .is_some_and(|environment| environment.bounce_light.is_some())
}

/// The change of view that goes on, and how dark the picture is for it.
#[derive(Debug, Default)]
pub(crate) struct Fade {
    step: Step,
    /// From 0, not at all, to 1, black.
    dark: f32,
}

impl Fade {
    /// Changes to the view of `order`: through the dark where a player would see its light settle, else
    /// in the next tick. A pick of the view it's on its way to changes nothing.
    pub(crate) fn pick(&mut self, cx: &Context, commands: &Queue<Command>, order: u32) {
        if self.toward() == Some(order) {
            return;
        }
        let hides = cx.has_menus()
            && cx.player_settings().global_illumination
            && bounces_light(cx.world(), order);
        if hides {
            self.step = Step::Darkens { order };
        } else {
            self.step = Step::Shows;
            commands.push(Command::View { order });
        }
    }

    /// The order of the view it's on its way to.
    pub(crate) fn toward(&self) -> Option<u32> {
        match self.step {
            Step::Shows => None,
            Step::Darkens { order } | Step::Settles { order, .. } => Some(order),
        }
    }

    /// Ends it, as the menus open. Gives the order of a view picked that the world hasn't been told of.
    pub(crate) fn end(&mut self) -> Option<u32> {
        match std::mem::take(self).step {
            Step::Darkens { order } => Some(order),
            Step::Shows | Step::Settles { .. } => None,
        }
    }

    /// Goes on by a frame of `dt` seconds, in which the world shows the view of order `shown`, and the
    /// last frame's light was `settling`. Gives the order of the view to change to, once, as the
    /// picture is dark.
    pub(crate) fn go_on(&mut self, shown: Option<u32>, settling: bool, dt: f32) -> Option<u32> {
        match &mut self.step {
            Step::Shows => self.dark = (self.dark - dt / RETURNS).max(0.0),
            Step::Darkens { order } => {
                let order = *order;
                self.dark = (self.dark + dt / DARKENS).min(1.0);
                if self.dark >= 1.0 {
                    self.step = Step::Settles {
                        order,
                        frames: 0,
                        waited: 0.0,
                    };
                    return Some(order);
                }
            }
            Step::Settles {
                order,
                frames,
                waited,
            } => {
                // The change waits for a tick, which at a high frame rate is many frames away.
                *frames += u32::from(shown == Some(*order));
                *waited += dt.min(HITCH);
                let settled = *frames >= LEAST && !settling;
                if settled || *frames >= MOST || *waited >= LONGEST {
                    self.step = Step::Shows;
                }
            }
        }
        None
    }

    /// How dark the picture is, from 0 to 1, for [`Context::darken`].
    pub(crate) fn dark(&self) -> f32 {
        self.dark
    }
}

#[cfg(test)]
mod tests {
    use gg_engine::BounceLight;

    use super::*;

    const FRAME: f32 = 1.0 / 60.0;

    fn toward(order: u32) -> Fade {
        Fade {
            step: Step::Darkens { order },
            ..Fade::default()
        }
    }

    /// A view bounces light by its own environment, else by one on no camera, which several share. The
    /// view shown, one whose own environment bounces none, and an order no view has don't count.
    #[test]
    fn a_view_bounces_light_by_its_own_environment_or_a_shared_one() {
        let environment = |bounces: bool| Environment {
            bounce_light: bounces.then(BounceLight::default),
            ..Environment::default()
        };
        let mut world = World::default();
        let mut view = |order, primary, own: Option<bool>| {
            let camera = Camera {
                projection: Projection::Perspective {
                    fov: 1.0,
                    near: 0.1,
                },
                primary,
            };
            let caption = String::new();
            let entity = world.spawn((camera, View { order, caption }));
            if let Some(bounces) = own {
                (world.insert(entity, environment(bounces))).expect("the view just spawned");
            }
        };
        view(1, true, Some(true));
        view(2, false, Some(true));
        view(3, false, Some(false));
        view(4, false, None);
        let bounce = |world: &World| [1, 2, 3, 4, 5].map(|order| bounces_light(world, order));
        assert_eq!(bounce(&world), [false, true, false, false, false]);
        world.spawn((environment(true),));
        assert_eq!(bounce(&world), [false, true, false, true, false]);
    }

    /// The view changes once, in the dark, and the picture comes back only once its light has settled.
    #[test]
    fn a_view_changes_in_the_dark_and_shows_once_its_light_settled() {
        let mut fade = toward(3);
        let mut before = 0.0;
        let picked = loop {
            let picked = fade.go_on(Some(1), false, FRAME);
            assert!(fade.dark() > before, "it darkens evenly");
            before = fade.dark();
            if picked.is_some() {
                break picked;
            }
        };
        assert_eq!((picked, fade.dark()), (Some(3), 1.0));
        // Many frames can pass before the tick that changes the view. The first ones after it still say
        // how the last view's light was.
        for (shown, settling, frames) in [(1, false, 20), (3, false, 3), (3, true, 30)] {
            for _ in 0..frames {
                assert_eq!(
                    fade.go_on(Some(shown), settling, FRAME),
                    None,
                    "it changes once"
                );
                assert_eq!((fade.dark(), fade.toward()), (1.0, Some(3)));
            }
        }
        fade.go_on(Some(3), false, FRAME);
        assert_eq!(fade.toward(), None);
        let mut frames = 0;
        while fade.dark() > 0.0 {
            fade.go_on(Some(3), false, FRAME);
            frames += 1;
        }
        assert!((17..=19).contains(&frames), "{frames} frames to come back");
    }

    /// A pick while another goes on takes over from as dark as the picture is. The menus end it, and
    /// the world still hears of a view it hadn't.
    #[test]
    fn a_pick_midway_goes_on_from_the_dark_and_outlives_the_menus() {
        let mut fade = toward(3);
        while fade.go_on(Some(1), false, FRAME).is_none() {}
        fade.step = Step::Darkens { order: 4 };
        assert_eq!(
            fade.go_on(Some(1), true, FRAME),
            Some(4),
            "it's dark already"
        );
        assert_eq!(fade.toward(), Some(4));
        assert_eq!((fade.end(), fade.dark()), (None, 0.0));
        assert_eq!(toward(3).end(), Some(3));
    }

    /// Light that never settles doesn't keep the picture dark for good, and a frame that takes a second
    /// doesn't show light that hasn't settled.
    #[test]
    fn light_that_never_settles_shows_in_the_end() {
        // The frames that stay dark, `first` seconds the first and `rest` each other.
        let dark = |first: f32, rest: f32| {
            let mut fade = toward(3);
            while fade.go_on(Some(1), true, rest).is_none() {}
            fade.go_on(Some(3), true, first);
            let mut frames = 1;
            while fade.toward().is_some() {
                fade.go_on(Some(3), true, rest);
                frames += 1;
            }
            frames
        };
        assert_eq!([dark(FRAME, FRAME), dark(1.2, FRAME)], [MOST; 2]);
        // At 10 frames a second, whose time counts as 20's.
        let few = dark(1.2, 0.1);
        assert!((49..=51).contains(&few), "{few} frames");
    }
}
