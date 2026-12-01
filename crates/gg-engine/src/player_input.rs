//! What players did, as input of the engine's own: presses and changes of a game's UIs, and changes
//! of its actions. Scripts read it through `gg.ui.pressed`, `gg.ui.changed` and `gg.action`.
//!
//! - [`GameUi::event`] queues each press and change it gives a layer in the context.
//!   [`Actions::event_shared`] queues each change of an action there too.
//! - The layer stack carries that queue like a layer's commands, after the layers' queues. So
//!   recordings, peers, rollback and SyncTest carry it too.
//! - As a tick starts, its input goes in the world ([`World::take_player_input`]). It leaves as
//!   the tick ends ([`World::clear_player_input`]), so no snapshot holds it.
//! - Actions' values outlast the tick: the world keeps each player's ([`Acting`]). It's a saved
//!   resource, so rollback, snapshots and lockstep joiners have it. The hash reads no resource.
//!
//! The input names the player whose run took it. So each lockstep peer's scripts read both
//! players' input, and know whose each is. A peer refuses input that names another player
//! (`net.bad_command`), like any command.

use gg_core::math::Vec2;
use gg_core::{Error, Result};

use crate::ecs::Saved;
use crate::recording::text::{self, Text};
use crate::reflect::Reflect;
#[cfg(doc)]
use crate::{Actions, GameUi};
use crate::{Context, World};

/// What the layer stack names the queue of [`PlayerInput`] in diagnostics, in a layer's place.
pub(crate) const PLAYER_INPUT: &str = "the engine's input";

/// What a player did: to node `node` of a UI a layer added as `ui`, or to an action.
///
/// It's a command, so its fields are its wire format and a recording's text. `player` is 0
/// outside a session.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub(crate) enum PlayerInput {
    /// Pressed a button, or a text field by Enter.
    Pressed {
        player: u8,
        ui: String,
        node: String,
    },
    /// Set a slider to `value`.
    Number {
        player: u8,
        ui: String,
        node: String,
        value: f32,
    },
    /// Set a toggle.
    On {
        player: u8,
        ui: String,
        node: String,
        value: bool,
    },
    /// Chose a drop-down's option, counted from 0.
    Choice {
        player: u8,
        ui: String,
        node: String,
        value: u32,
    },
    /// Typed into or cut a text field, leaving `value`.
    Text {
        player: u8,
        ui: String,
        node: String,
        value: String,
    },
    /// Moved an action, named as `Debug` writes it, to `value`: a button's 1 or 0 in `x`, an
    /// axis's value in `x`, or a pair of axes' value.
    Action {
        player: u8,
        action: String,
        value: Vec2,
    },
}

/// A change [`World::changed`] gives: what the node holds now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change<'a> {
    Number(f32),
    On(bool),
    Choice(u32),
    Text(&'a str),
}

impl PlayerInput {
    /// The player, UI and node it names, unless it moved an action.
    fn names(&self) -> Option<(u8, &str, &str)> {
        match self {
            Self::Pressed { player, ui, node }
            | Self::Number {
                player, ui, node, ..
            }
            | Self::On {
                player, ui, node, ..
            }
            | Self::Choice {
                player, ui, node, ..
            }
            | Self::Text {
                player, ui, node, ..
            } => Some((*player, ui, node)),
            Self::Action { .. } => None,
        }
    }

    /// The change of a UI it holds, unless it's a press or moved an action.
    fn change(&self) -> Option<Change<'_>> {
        match self {
            Self::Pressed { .. } | Self::Action { .. } => None,
            Self::Number { value, .. } => Some(Change::Number(*value)),
            Self::On { value, .. } => Some(Change::On(*value)),
            Self::Choice { value, .. } => Some(Change::Choice(*value)),
            Self::Text { value, .. } => Some(Change::Text(value)),
        }
    }
}

/// The [`PlayerInput`] of the tick running, in the order its inputs hold it. Empty between ticks.
#[derive(Clone, Default)]
pub(crate) struct TickInput(Vec<PlayerInput>);

/// Each player's actions, as the input so far left them.
///
/// An action is here from its first change. `pressed` and `released` say what this tick's input
/// did to it, and are false between ticks.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub(crate) struct Acting {
    acted: Vec<Acted>,
}

/// A player's action in [`Acting`].
#[derive(Clone, Debug, PartialEq, Reflect)]
struct Acted {
    player: u8,
    action: String,
    value: Vec2,
    /// Whether this tick's input moved it from rest.
    pressed: bool,
    /// Whether this tick's input brought it back to rest.
    released: bool,
}

impl Saved for Acting {
    const NAME: &'static str = "acting";

    /// Writes the value as a recording writes a command.
    fn save(&self, world: &World) -> Result<String> {
        let mut out = String::new();
        text::write(&mut out, &self.to_value(), world);
        Ok(out)
    }

    fn load(line: &str, world: &World) -> Result<Self> {
        let read = Text::parse(line, 1).and_then(|text| Self::from_value(&text.value(world)));
        read.map_err(|error| {
            let message = format!("`{line}` isn't the players' actions: {error}");
            Error::new("snapshot.bad", message)
        })
    }
}

impl Context {
    /// Queues `input` for the next tick.
    pub(crate) fn queue_input(&mut self, input: PlayerInput) {
        self.player_input.push(input);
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
        let held = acting.acted.iter();
        let held = held.filter(|acted| acted.player == player && acted.value != Vec2::ZERO);
        let let_go = held.map(|acted| PlayerInput::Action {
            player,
            action: acted.action.clone(),
            value: Vec2::ZERO,
        });
        let let_go: Vec<PlayerInput> = let_go.collect();
        self.player_input.extend(let_go);
    }
}

impl World {
    /// Takes `inputs` as the tick's input, after any it holds, and empties `inputs`.
    ///
    /// It's called as each tick begins, so it also makes the events sent since the last tick began
    /// the ones scripts receive in this one ([`World::turn_events`]). It counts the tick begun
    /// ([`World::begin_tick`]) too.
    ///
    /// Each action's change applies to [`Acting`] as it comes. Once the world has held as many
    /// inputs and actions, it allocates nothing.
    pub(crate) fn take_player_input(&mut self, inputs: &mut Vec<PlayerInput>) {
        self.turn_events();
        self.begin_tick();
        if inputs.is_empty() {
            return;
        }
        let actions = inputs.iter().filter_map(|input| match input {
            PlayerInput::Action {
                player,
                action,
                value,
            } => Some((*player, action, *value)),
            _ => None,
        });
        let mut actions = actions.peekable();
        if actions.peek().is_some() {
            if self.resource::<Acting>().is_none() {
                self.insert_resource(Acting::default());
            }
            let acting = self.resource_mut::<Acting>().expect("inserted");
            for (player, action, value) in actions {
                acting.act(player, action, value);
            }
        }
        if self.resource::<TickInput>().is_none() {
            self.insert_resource(TickInput::default());
        }
        let tick_input = self.resource_mut::<TickInput>().expect("inserted");
        tick_input.0.append(inputs);
    }

    /// Drops the tick's input, as the tick ends. Actions keep their values.
    pub(crate) fn clear_player_input(&mut self) {
        if let Some(tick_input) = self.resource_mut::<TickInput>() {
            tick_input.0.clear();
        }
        if let Some(acting) = self.resource_mut::<Acting>() {
            for acted in &mut acting.acted {
                acted.pressed = false;
                acted.released = false;
            }
        }
    }

    /// The player who pressed node `node` of a UI added as `ui` this tick: the first, if several
    /// did.
    pub(crate) fn pressed(&self, ui: &str, node: &str) -> Option<u8> {
        let tick_input = self.resource::<TickInput>()?;
        tick_input.0.iter().find_map(|input| {
            let (player, of, named) = input.names()?;
            let pressed = matches!(input, PlayerInput::Pressed { .. }) && of == ui && named == node;
            pressed.then_some(player)
        })
    }

    /// What node `node` of a UI added as `ui` holds after this tick's changes, and the player who
    /// made the last.
    pub(crate) fn changed(&self, ui: &str, node: &str) -> Option<(Change<'_>, u8)> {
        let tick_input = self.resource::<TickInput>()?;
        tick_input.0.iter().rev().find_map(|input| {
            let (player, of, named) = input.names()?;
            let change = input.change().filter(|_| of == ui && named == node)?;
            Some((change, player))
        })
    }

    /// Player `player`'s action `action`, named as `Debug` writes it: at rest if it never moved.
    pub(crate) fn action(&self, player: u8, action: &str) -> Vec2 {
        let acted = self.acted(|acted| acted.player == player && acted.action == action);
        acted.map_or(Vec2::ZERO, |acted| acted.value)
    }

    /// The player who moved action `action` from rest this tick: the lowest, if several did.
    pub(crate) fn action_pressed(&self, action: &str) -> Option<u8> {
        let acted = self.acted(|acted| acted.pressed && acted.action == action);
        acted.map(|acted| acted.player)
    }

    /// The player who brought action `action` back to rest this tick: the lowest, if several did.
    pub(crate) fn action_released(&self, action: &str) -> Option<u8> {
        let acted = self.acted(|acted| acted.released && acted.action == action);
        acted.map(|acted| acted.player)
    }

    /// The action `which` picks, of the lowest player if several.
    fn acted(&self, which: impl Fn(&Acted) -> bool) -> Option<&Acted> {
        let acting = self.resource::<Acting>()?;
        let picked = acting.acted.iter().filter(|acted| which(acted));
        picked.min_by_key(|acted| acted.player)
    }
}

impl Acting {
    /// Moves player `player`'s action `action` to `value`.
    ///
    /// From rest it's pressed, and back to rest it's released. A press and its release in one
    /// tick are both kept, so a tap between ticks isn't lost.
    fn act(&mut self, player: u8, action: &str, value: Vec2) {
        let at = self
            .acted
            .iter()
            .position(|acted| acted.player == player && acted.action == action);
        let acted = match at {
            Some(at) => &mut self.acted[at],
            None => {
                self.acted.push(Acted {
                    player,
                    action: action.to_owned(),
                    value: Vec2::ZERO,
                    pressed: false,
                    released: false,
                });
                self.acted.last_mut().expect("pushed")
            }
        };
        let (was, is) = (acted.value != Vec2::ZERO, value != Vec2::ZERO);
        acted.pressed |= !was && is;
        acted.released |= was && !is;
        acted.value = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(player: u8, node: &str) -> PlayerInput {
        PlayerInput::Pressed {
            player,
            ui: "menu".to_owned(),
            node: node.to_owned(),
        }
    }

    fn number(player: u8, value: f32) -> PlayerInput {
        PlayerInput::Number {
            player,
            ui: "menu".to_owned(),
            node: "volume".to_owned(),
            value,
        }
    }

    fn action(player: u8, action: &str, x: f32) -> PlayerInput {
        PlayerInput::Action {
            player,
            action: action.to_owned(),
            value: Vec2::new(x, 0.0),
        }
    }

    /// A tick reads the first player's press and the last change, by UI and node, until it ends.
    #[test]
    fn a_tick_reads_the_first_press_and_the_last_change_until_it_ends() {
        let mut world = World::default();
        assert_eq!(world.pressed("menu", "play"), None, "no input yet");
        let mut inputs = vec![
            pressed(1, "play"),
            number(0, 0.25),
            pressed(0, "play"),
            number(1, 0.5),
        ];
        world.take_player_input(&mut inputs);
        assert!(inputs.is_empty(), "taken");
        assert_eq!(world.pressed("menu", "play"), Some(1));
        assert_eq!(world.pressed("menu", "quit"), None);
        assert_eq!(world.pressed("hud", "play"), None, "another UI");
        assert_eq!(
            world.pressed("menu", "volume"),
            None,
            "changed, not pressed"
        );
        assert_eq!(
            world.changed("menu", "volume"),
            Some((Change::Number(0.5), 1))
        );
        assert_eq!(world.changed("menu", "play"), None, "pressed, not changed");
        world.clear_player_input();
        assert_eq!(world.pressed("menu", "play"), None);
        assert_eq!(world.changed("menu", "volume"), None);
    }

    /// An action keeps each player's value past its tick. Its press and release are the tick's:
    /// a tap within one tick gives both, and leaves it at rest.
    #[test]
    fn actions_keep_their_values_and_a_tick_reads_their_presses_and_releases() {
        let mut world = World::default();
        assert_eq!(world.action(0, "Jump"), Vec2::ZERO, "never moved");
        world.take_player_input(&mut vec![action(1, "Jump", 1.0), action(0, "Walk", -0.5)]);
        assert_eq!(world.action(1, "Jump"), Vec2::X);
        assert_eq!(world.action(0, "Jump"), Vec2::ZERO, "another player's");
        assert_eq!(world.action(0, "Walk"), Vec2::new(-0.5, 0.0));
        assert_eq!(world.action_pressed("Jump"), Some(1));
        assert_eq!(world.action_released("Jump"), None);
        world.clear_player_input();
        assert_eq!(world.action(1, "Jump"), Vec2::X, "still held");
        assert_eq!(world.action_pressed("Jump"), None, "pressed last tick");
        // Player 0 taps it, and player 1 lets go.
        let mut inputs = vec![
            action(0, "Jump", 1.0),
            action(0, "Jump", 0.0),
            action(1, "Jump", 0.0),
        ];
        world.take_player_input(&mut inputs);
        assert_eq!(world.action_pressed("Jump"), Some(0));
        assert_eq!(world.action_released("Jump"), Some(0), "the lowest player");
        assert_eq!(
            (world.action(0, "Jump"), world.action(1, "Jump")),
            (Vec2::ZERO, Vec2::ZERO)
        );
        // An axis moving on, away from rest, is neither.
        world.clear_player_input();
        world.take_player_input(&mut vec![action(0, "Walk", 1.0)]);
        assert_eq!(
            (world.action_pressed("Walk"), world.action_released("Walk")),
            (None, None)
        );
    }

    /// Letting go queues the run's player's held actions at rest, and leaves other players' and
    /// those at rest alone.
    #[test]
    fn letting_go_queues_the_run_s_player_s_held_actions_at_rest() {
        let mut cx = Context::seeded(0);
        cx.let_go_of_actions();
        assert!(cx.player_input().is_empty(), "no actions yet");
        cx.world_mut().take_player_input(&mut vec![
            action(0, "Jump", 1.0),
            action(1, "Jump", 1.0),
            action(0, "Walk", 0.0),
            action(0, "Fire", 1.0),
        ]);
        cx.world_mut().clear_player_input();
        cx.let_go_of_actions();
        let at_rest = |name: &str| action(0, name, 0.0);
        assert_eq!(*cx.player_input(), [at_rest("Jump"), at_rest("Fire")]);
    }

    /// The players' actions save and load through one line, with no tick's presses.
    #[test]
    fn actions_save_and_load_through_a_line() {
        let mut world = World::default();
        world.take_player_input(&mut vec![
            action(0, "Jump", 1.0),
            action(1, "Fire(Slot { n: 2 })", 1.0),
        ]);
        world.clear_player_input();
        let acting = world.resource::<Acting>().expect("acted").clone();
        let line = acting.save(&world).expect("saved");
        assert!(!line.contains('\n'), "{line}");
        assert_eq!(Acting::load(&line, &world).expect("loaded"), acting);
        let refused = Acting::load("(acted: 3)", &world).expect_err("refused");
        assert_eq!(refused.code(), "snapshot.bad", "{refused}");
    }

    /// Each kind of input goes through its value and back, as recordings and peers carry it.
    #[test]
    fn player_input_is_a_command() {
        let text = PlayerInput::Text {
            player: 1,
            ui: "join".to_owned(),
            node: "code".to_owned(),
            value: "ABCD".to_owned(),
        };
        let choice = PlayerInput::Choice {
            player: 0,
            ui: "options".to_owned(),
            node: "quality".to_owned(),
            value: 2,
        };
        let steer = PlayerInput::Action {
            player: 1,
            action: "Steer".to_owned(),
            value: Vec2::new(0.6, -0.8),
        };
        for input in [pressed(0, "play"), number(1, 0.75), text, choice, steer] {
            let back = PlayerInput::from_value(&input.to_value()).expect("a command");
            assert_eq!(back, input);
        }
    }
}
