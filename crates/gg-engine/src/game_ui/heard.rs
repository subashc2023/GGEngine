//! What players do to a game's UIs, as input of the engine's own: `gg.ui.pressed` and
//! `gg.ui.changed` read it.
//!
//! - [`GameUi::event`] queues each press and change it gives a layer, in the context's UIs.
//! - The layer stack carries that queue like a layer's commands, after the layers' queues. So
//!   recordings, peers, rollback and SyncTest carry it too.
//! - As a tick starts, its inputs go in the world ([`World::hear`]). They leave as it ends
//!   ([`World::forget_heard`]), so no snapshot holds them. The hash reads no resource.
//!
//! The input names the player whose run heard it. So each lockstep peer's scripts hear both
//! players' presses, and know whose each is. A peer refuses a press that names another player
//! (`net.bad_command`), like any command.

use super::{GameUi, UiEvent, UiValue, Uis};
use crate::World;
use crate::reflect::Reflect;

/// What the layer stack names the queue of [`UiInput`]s in diagnostics, in a layer's place.
pub(crate) const HEARD: &str = "the game's UIs";

/// What a player did to node `node` of a UI a layer added as `ui`.
///
/// It's a command, so its fields are its wire format and a recording's text. `player` is 0
/// outside a session.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub(crate) enum UiInput {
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
}

/// A change [`World::changed`] gives: what the node holds now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Change<'a> {
    Number(f32),
    On(bool),
    Choice(u32),
    Text(&'a str),
}

impl UiInput {
    /// The player, UI and node it names.
    fn names(&self) -> (u8, &str, &str) {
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
            } => (*player, ui, node),
        }
    }

    /// The change it holds, unless it's a press.
    fn change(&self) -> Option<Change<'_>> {
        match self {
            Self::Pressed { .. } => None,
            Self::Number { value, .. } => Some(Change::Number(*value)),
            Self::On { value, .. } => Some(Change::On(*value)),
            Self::Choice { value, .. } => Some(Change::Choice(*value)),
            Self::Text { value, .. } => Some(Change::Text(value)),
        }
    }
}

impl Uis {
    /// Queues what `event`, which `ui` gave its layer, did for player `player`, if it pressed or
    /// changed a node.
    ///
    /// A move of the focus and Back aren't input a tick hears.
    pub(super) fn hear(&mut self, ui: GameUi, player: u8, event: &UiEvent) {
        let (node, value) = match event {
            UiEvent::Pressed(node) => (node, None),
            UiEvent::Changed(node, value) => (node, Some(value)),
            UiEvent::Focused(_) | UiEvent::Back => return,
        };
        let name = self.state(ui).name.to_string();
        let node = node.to_string();
        let input = match value {
            None => UiInput::Pressed {
                player,
                ui: name,
                node,
            },
            Some(&UiValue::Number(value)) => UiInput::Number {
                player,
                ui: name,
                node,
                value,
            },
            Some(&UiValue::On(value)) => UiInput::On {
                player,
                ui: name,
                node,
                value,
            },
            Some(&UiValue::Choice(value)) => UiInput::Choice {
                player,
                ui: name,
                node,
                value: u32::try_from(value).expect("fewer than 2³² options"),
            },
            Some(UiValue::Text(value)) => UiInput::Text {
                player,
                ui: name,
                node,
                value: value.clone(),
            },
        };
        self.inputs.push(input);
    }
}

/// The [`UiInput`]s of the tick running, in the order its inputs hold them. Empty between ticks.
#[derive(Clone, Default)]
pub(crate) struct Heard(Vec<UiInput>);

impl World {
    /// Takes `inputs` as the tick's UI input, after any it holds, and empties `inputs`.
    ///
    /// Once the world has held as many, it allocates nothing.
    pub(crate) fn hear(&mut self, inputs: &mut Vec<UiInput>) {
        if inputs.is_empty() {
            return;
        }
        if self.resource::<Heard>().is_none() {
            self.insert_resource(Heard::default());
        }
        let heard = self.resource_mut::<Heard>().expect("inserted");
        heard.0.append(inputs);
    }

    /// Drops the tick's UI input, as the tick ends.
    pub(crate) fn forget_heard(&mut self) {
        if let Some(heard) = self.resource_mut::<Heard>() {
            heard.0.clear();
        }
    }

    /// The player who pressed node `node` of a UI added as `ui` this tick: the first, if several
    /// did.
    pub(crate) fn pressed(&self, ui: &str, node: &str) -> Option<u8> {
        let heard = self.resource::<Heard>()?;
        heard.0.iter().find_map(|input| {
            let (player, of, named) = input.names();
            let pressed = matches!(input, UiInput::Pressed { .. }) && of == ui && named == node;
            pressed.then_some(player)
        })
    }

    /// What node `node` of a UI added as `ui` holds after this tick's changes, and the player who
    /// made the last.
    pub(crate) fn changed(&self, ui: &str, node: &str) -> Option<(Change<'_>, u8)> {
        let heard = self.resource::<Heard>()?;
        heard.0.iter().rev().find_map(|input| {
            let (player, of, named) = input.names();
            let change = input.change().filter(|_| of == ui && named == node)?;
            Some((change, player))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pressed(player: u8, node: &str) -> UiInput {
        UiInput::Pressed {
            player,
            ui: "menu".to_owned(),
            node: node.to_owned(),
        }
    }

    fn number(player: u8, value: f32) -> UiInput {
        UiInput::Number {
            player,
            ui: "menu".to_owned(),
            node: "volume".to_owned(),
            value,
        }
    }

    /// A tick hears the first player's press and the last change, by UI and node, until it ends.
    #[test]
    fn a_tick_hears_the_first_press_and_the_last_change_until_it_ends() {
        let mut world = World::default();
        assert_eq!(world.pressed("menu", "play"), None, "nothing heard yet");
        let mut inputs = vec![
            pressed(1, "play"),
            number(0, 0.25),
            pressed(0, "play"),
            number(1, 0.5),
        ];
        world.hear(&mut inputs);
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
        world.forget_heard();
        assert_eq!(world.pressed("menu", "play"), None);
        assert_eq!(world.changed("menu", "volume"), None);
    }

    /// Each kind of input goes through its value and back, as recordings and peers carry it.
    #[test]
    fn ui_input_is_a_command() {
        let text = UiInput::Text {
            player: 1,
            ui: "join".to_owned(),
            node: "code".to_owned(),
            value: "ABCD".to_owned(),
        };
        let choice = UiInput::Choice {
            player: 0,
            ui: "options".to_owned(),
            node: "quality".to_owned(),
            value: 2,
        };
        for input in [pressed(0, "play"), number(1, 0.75), text, choice] {
            let back = UiInput::from_value(&input.to_value()).expect("a command");
            assert_eq!(back, input);
        }
    }
}
