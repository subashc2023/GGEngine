//! What players did, queued by the context for the next tick.
//!
//! The world's half, which ticks read and the layer stack starts and ends each tick with, is
//! gg-sim's `player_input`.

use gg_core::math::Vec2;

use crate::player_input::{Acting, PlayerInput, WorldInputInternal};
#[cfg(doc)]
use crate::{Actions, GameUi, World, WorldInput};
use crate::{Context, Layer, Tick};

/// What the layer stack names the queue of [`PlayerInput`] in diagnostics, in a layer's place.
pub(crate) const PLAYER_INPUT: &str = "the engine's input";

impl Context {
    /// Queues `input` for the next tick.
    pub(crate) fn queue_input(&mut self, input: PlayerInput) {
        self.player.queued.push(input);
    }

    /// Runs `layer`'s tick on the world with the input queued since the last, as a run's tick
    /// does, for a layer's tests.
    ///
    /// The tick reads the input, such as an action [`Actions::event_shared`] fed from a key
    /// ([`World::action_state`](WorldInput::action_state)) or a press [`GameUi::event`] gave
    /// ([`World::ui_pressed`](WorldInput::ui_pressed)). Its scripts receive the events sent since
    /// the last tick. The input leaves as the tick ends, and actions keep their values. The edits
    /// the tick queued apply as it returns ([`World::apply_deferred`]), and so do what it set of
    /// the UIs (`gg.ui`'s setters). Only this layer ticks: no scene change, cell or sound the tick
    /// asked for happens.
    pub fn tick_layer(&mut self, layer: &mut dyn Layer, tick: Tick) {
        let mut input = std::mem::take(&mut self.player.queued);
        self.world_mut().take_player_input(&mut input);
        self.player.queued = input;
        layer.tick(self.world_mut(), tick);
        self.world_mut().apply_deferred();
        self.world_mut().clear_player_input();
        self.set_queued_ui();
    }

    /// Lets go of every action the run's player holds in the world, by input for the next tick.
    ///
    /// A world brought back between ticks may hold actions its layers no longer see held, as
    /// after a restart. Like losing focus, letting go keeps them from holding forever.
    pub(crate) fn let_go_of_actions(&mut self) {
        let player = self.player().unwrap_or(0);
        let Some(acting) = self.world().resource::<Acting>() else {
            return;
        };
        let let_go = acting.held(player).map(|action| PlayerInput::Action {
            player,
            action: action.to_owned(),
            value: Vec2::ZERO,
        });
        let let_go: Vec<PlayerInput> = let_go.collect();
        self.player.queued.extend(let_go);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ActionName, ActionState, World, WorldInput};

    /// Player `player`'s `action`, at `value`.
    fn action(player: u8, action: &str, value: Vec2) -> PlayerInput {
        PlayerInput::Action {
            player,
            action: action.to_owned(),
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
            read: Vec<ActionState>,
        }
        impl Layer for Jumper {
            fn tick(&mut self, world: &mut World, _: Tick) {
                self.read.push(world.action_state(0, Act::Jump));
            }
        }
        let mut cx = Context::seeded(0);
        let mut actions = crate::Actions::default();
        let space = crate::Binding::Button(crate::Source::Key(crate::Key::Space));
        actions.bind(Act::Jump, space).expect("bound");
        let press = crate::Event::key(crate::Key::Space, true, false);
        actions.event_shared(&mut cx, &press, |_| {});
        let mut jumper = Jumper::default();
        cx.tick_layer(&mut jumper, Tick { number: 0 });
        cx.tick_layer(&mut jumper, Tick { number: 1 });
        let held = ActionState {
            value: Vec2::X,
            pressed: true,
            released: false,
        };
        let still = ActionState {
            pressed: false,
            ..held
        };
        assert_eq!(jumper.read, [held, still]);
        assert!(cx.player.queued.is_empty(), "taken");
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
