//! What players did, queued by the context for the next tick.
//!
//! The world's half, which ticks read and the layer stack starts and ends each tick with, is
//! gg-sim's `player_input`.

use gg_core::math::{DVec3, Vec2, Vec3};

use crate::player_input::{Acting, ActionSymbol, PlayerInput, WorldInputInternal};
#[cfg(doc)]
use crate::{Actions, GameUi, World, WorldInput};
use crate::{Context, Event, Tick, Ticks, WorldSleep};

/// What the layer stack names the queue of [`PlayerInput`] in diagnostics, in a layer's place.
pub(crate) const PLAYER_INPUT: &str = "the engine's input";

impl Context {
    /// Queues `input` for the next tick.
    pub(crate) fn queue_input(&mut self, input: PlayerInput) {
        self.player.queued.push(input);
    }

    /// Queues player `player`'s point action `action` at `at` for the next tick, in place of the
    /// one queued since the last.
    ///
    /// So a tick takes one point an action however many frames came between, and a world held
    /// queues no more. Queuing allocates nothing.
    pub(crate) fn queue_point(&mut self, player: u8, action: ActionSymbol, at: Vec2) {
        let queued = self
            .player
            .queued
            .iter_mut()
            .rev()
            .find_map(|input| match input {
                PlayerInput::Action {
                    player: of,
                    action: name,
                    value,
                } if *of == player && *name == action => Some(value),
                _ => None,
            });
        match queued {
            Some(value) => *value = at,
            None => self.queue_input(PlayerInput::Action {
                player,
                action,
                value: at,
            }),
        }
    }

    /// Where the pointer points in the world, on the plane z = 0, as an [`Event::Pointed`] for the
    /// layers, if that changed since the last.
    ///
    /// It reads the cursor through the view as last drawn ([`Context::ray`]). `None` while the
    /// cursor is grabbed or off the view, before a frame has drawn, in replays, and where the ray
    /// runs level with the plane.
    pub(crate) fn pointed(&mut self) -> Option<Event<'static>> {
        if self.cursor_grabbed() {
            return None;
        }
        let ray = self.ray(self.input().cursor()?)?;
        let at = ray.meets_plane(DVec3::ZERO, Vec3::Z)?.truncate().as_vec2();
        if !at.is_finite() || self.player.pointed == Some(at) {
            return None;
        }
        self.player.pointed = Some(at);
        Some(Event::Pointed { at })
    }

    /// Runs `ticks`' tick on the world with the input queued since the last, as a run's tick
    /// does, for a layer's tests. `ticks` is what the layer handed over ([`Layer::ticks`](crate::Layer::ticks)), and
    /// the tick applies what the layer pushed on its [`Queue`](crate::Queue) since the last.
    ///
    /// The tick reads the input, such as an action [`Actions::event_shared`] fed from a key
    /// ([`World::action_state`](WorldInput::action_state)) or a press [`GameUi::event`] gave
    /// ([`World::ui_pressed`](WorldInput::ui_pressed)). Its scripts receive the events sent since
    /// the last tick. The input leaves as the tick ends, and actions keep their values. The edits
    /// the tick queued apply as it returns ([`World::apply_deferred`]), and so do what it set of
    /// the UIs (`gg.ui`'s setters). Only this layer ticks: no scene change, cell or sound the tick
    /// asked for happens.
    pub fn tick_with(&mut self, ticks: &mut Ticks, tick: Tick) {
        let mut input = std::mem::take(&mut self.player.queued);
        self.world_mut().take_player_input(&mut input);
        self.world_mut().set_now(tick.number);
        self.player.queued = input;
        ticks.receive_whole();
        ticks.tick(self.world_mut(), tick);
        self.world_mut().apply_deferred();
        self.world_mut().clear_player_input();
        self.set_queued_ui();
    }

    /// Lets go of every action the run's player holds in the world, by input for the next tick.
    ///
    /// A world brought back between ticks may hold actions its layers no longer see held, as
    /// after a restart. Like losing focus, letting go keeps them from holding forever.
    ///
    /// A point's action lets go too. The next frame sends the pointer's point again
    /// ([`pointed`](Self::pointed)), which takes the let-go's place in the queue.
    pub(crate) fn let_go_of_actions(&mut self) {
        self.player.pointed = None;
        let player = self.player().unwrap_or(0);
        let Some(acting) = self.world().resource::<Acting>() else {
            return;
        };
        let let_go = acting.held(player).map(|action| PlayerInput::Action {
            player,
            action,
            value: Vec2::ZERO,
        });
        let let_go: Vec<PlayerInput> = let_go.collect();
        self.player.queued.extend(let_go);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use super::*;
    use crate::{ActionName, ActionState, Layer, World, WorldInput};

    /// Player `player`'s `action`, at `value`.
    fn action(player: u8, action: &str, value: Vec2) -> PlayerInput {
        PlayerInput::Action {
            player,
            action: ActionSymbol::intern(action),
            value,
        }
    }

    /// A tick reads an action's state by the action's `Debug`, typed or by name, with no prefix or
    /// longer name matching.
    #[test]
    fn a_tick_reads_an_action_s_state_by_its_debug_name() {
        #[derive(Debug)]
        #[expect(dead_code, reason = "a tick reads only its `Debug`")]
        enum Act {
            Jump,
            JumpHigh,
            Fire(u8),
        }
        let mut world = World::default();
        let rest = ActionState::default();
        assert_eq!(world.action_state(0, Act::Jump), rest, "never moved");
        world.take_player_input(&mut vec![
            action(0, "Jump", Vec2::X),
            action(0, "Fire(2)", Vec2::X),
            action(0, "Fire(2)", Vec2::ZERO),
            action(1, "Walk", Vec2::new(-0.5, 0.0)),
        ]);
        let jump = world.action_state(0, Act::Jump);
        let held = ActionState {
            value: Vec2::X,
            pressed: true,
            released: false,
        };
        assert_eq!(jump, held);
        assert!(jump.held() && jump.axis() == 1.0);
        assert_eq!(world.action_state(0, ActionName::new("Jump")), held);
        assert_eq!(world.action_state(0, Act::JumpHigh), rest, "a longer name");
        assert_eq!(world.action_state(0, Act::Fire(2)), {
            let mut tapped = rest;
            (tapped.pressed, tapped.released) = (true, true);
            tapped
        });
        assert_eq!(world.action_state(0, Act::Fire(1)), rest);
        let walk = world.action_state(1, ActionName::new("Walk"));
        assert_eq!((walk.axis(), walk.pressed), (-0.5, true));
        assert_eq!(world.action_state(0, ActionName::new("Walk")), rest);
        assert_eq!(
            world.action_state(0, ActionName::new("Jum")),
            rest,
            "a prefix"
        );
        world.clear_player_input();
        let jump = world.action_state(0, Act::Jump);
        assert!(jump.held() && !jump.pressed, "held past its tick");
    }

    /// A layer's test ticks it on the input its events queued: the tick reads a key's action as
    /// pressed, and the next as held.
    #[test]
    fn a_layer_s_test_ticks_it_on_the_input_its_events_queued() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Act {
            Jump,
        }
        #[derive(Default)]
        struct Jumper {
            read: Arc<Mutex<Vec<ActionState>>>,
        }
        impl Layer for Jumper {
            fn ticks(&mut self) -> Option<Ticks> {
                let read = Arc::clone(&self.read);
                Some(Ticks::each(move |world, tick| {
                    assert_eq!(world.now(), tick.number);
                    let jump = world.action_state(0, Act::Jump);
                    read.lock().expect("unpoisoned").push(jump);
                }))
            }
        }
        let mut cx = Context::seeded(0);
        let mut actions = crate::Actions::default();
        let space = crate::Binding::Button(crate::Source::Key(crate::Key::Space));
        actions.bind(Act::Jump, space).expect("bound");
        let press = crate::Event::key(crate::Key::Space, true, false);
        actions.event_shared(&mut cx, &press, |_| {});
        let mut jumper = Jumper::default();
        let mut ticks = jumper.ticks().expect("it ticks");
        cx.tick_with(&mut ticks, Tick { number: 0 });
        cx.tick_with(&mut ticks, Tick { number: 1 });
        let held = ActionState {
            value: Vec2::X,
            pressed: true,
            released: false,
        };
        let still = ActionState {
            pressed: false,
            ..held
        };
        assert_eq!(*jumper.read.lock().expect("unpoisoned"), [held, still]);
        assert!(cx.player.queued.is_empty(), "taken");
    }

    /// A tick takes the last point its frames shared, however many there were, beside the other
    /// actions' changes. Losing focus leaves the point.
    #[test]
    fn a_tick_takes_the_last_point_its_frames_shared() {
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        enum Act {
            Point,
            Jump,
        }
        let mut cx = Context::seeded(0);
        let mut actions = crate::Actions::default();
        let space = crate::Binding::Button(crate::Source::Key(crate::Key::Space));
        let bound = [(Act::Point, crate::Binding::Pointer), (Act::Jump, space)];
        actions.bind_all(bound).expect("bound");
        let point = |x| Event::Pointed {
            at: Vec2::new(x, -1.0),
        };
        actions.event_shared(&mut cx, &point(1.0), |_| {});
        let press = Event::key(crate::Key::Space, true, false);
        actions.event_shared(&mut cx, &press, |_| {});
        actions.event_shared(&mut cx, &point(3.0), |_| {});
        let queued = [
            action(0, "Point", Vec2::new(3.0, -1.0)),
            action(0, "Jump", Vec2::X),
        ];
        assert_eq!(cx.player.queued, queued, "one point, the last");
        let mut nothing = Ticks::each(|_, _| {});
        cx.tick_with(&mut nothing, Tick { number: 0 });
        actions.event_shared(&mut cx, &Event::Focused(false), |_| {});
        cx.tick_with(&mut nothing, Tick { number: 1 });
        let world = cx.world();
        assert_eq!(world.action_point(0, "Point"), Some(Vec2::new(3.0, -1.0)));
        assert_eq!(world.action(0, "Jump"), Vec2::ZERO, "let go");
    }

    /// The pointer's point is where the cursor meets z 0 through the view as last drawn. It's sent
    /// as it changes, and again once the actions let go, except while the cursor is grabbed.
    #[test]
    fn the_pointer_s_point_is_sent_as_it_changes() {
        use gg_core::math::Quat;
        use gg_renderer::{Projection, Viewpoint, Viewport};

        let mut cx = Context::seeded(0);
        cx.player
            .input
            .record(&Event::CursorMoved { x: 150.0, y: 25.0 });
        assert_eq!(cx.pointed(), None, "nothing drawn");
        cx.view.area = Some(Viewport {
            origin: [0, 0],
            size: [200, 100],
        });
        let mut seen = Viewpoint {
            position: DVec3::new(10.0, 20.0, 30.0),
            rotation: Quat::IDENTITY,
            projection: Projection::Orthographic {
                height: 4.0,
                near: 0.1,
                far: 100.0,
            },
        };
        cx.view.drawn = Some(seen);
        // Four units high and eight across: the cursor is 2 right of the middle and 1 up.
        let at = Vec2::new(12.0, 21.0);
        assert_eq!(cx.pointed(), Some(Event::Pointed { at }));
        assert_eq!(cx.pointed(), None, "unchanged");
        seen.position.x += 1.0;
        cx.view.drawn = Some(seen);
        let moved = Vec2::new(13.0, 21.0);
        assert_eq!(
            cx.pointed(),
            Some(Event::Pointed { at: moved }),
            "the camera moved"
        );
        cx.let_go_of_actions();
        assert_eq!(cx.pointed(), Some(Event::Pointed { at: moved }), "again");
        cx.player.pointed = None;
        cx.player.cursor_grabbed = true;
        assert_eq!(cx.pointed(), None, "grabbed");
    }

    /// Letting go queues the run's player's held actions at rest, and leaves other players' and
    /// those at rest alone.
    #[test]
    fn letting_go_queues_the_run_s_player_s_held_actions_at_rest() {
        let mut cx = Context::seeded(0);
        cx.let_go_of_actions();
        assert!(cx.player.queued.is_empty(), "no actions yet");
        cx.world_mut().take_player_input(&mut vec![
            action(0, "Jump", Vec2::X),
            action(1, "Jump", Vec2::X),
            action(0, "Walk", Vec2::ZERO),
            action(0, "Fire", Vec2::X),
        ]);
        cx.world_mut().clear_player_input();
        cx.let_go_of_actions();
        let at_rest = |name: &str| action(0, name, Vec2::ZERO);
        assert_eq!(cx.player.queued, [at_rest("Jump"), at_rest("Fire")]);
    }
}
