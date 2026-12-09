//! What players did, as input of the engine's own: presses and changes of a game's UIs, changes of
//! its actions, and the scenes they chose in its front end. Scripts read it through
//! `gg.ui.pressed`, `gg.ui.pressed_item`, `gg.ui.changed` and `gg.action`. Rust ticks read it
//! through [`World::ui_pressed`](WorldInput::ui_pressed),
//! [`World::ui_pressed_item`](WorldInput::ui_pressed_item),
//! [`World::ui_changed`](WorldInput::ui_changed) and
//! [`World::action_state`](WorldInput::action_state).
//!
//! - [`GameUi::event`] queues each press and change it gives a layer in the context.
//!   [`Actions::event_shared`] queues each change of an action there too.
//! - The layer stack carries that queue like a layer's commands, after the layers' queues. So
//!   recordings, peers, rollback and SyncTest carry it too.
//! - A scene chosen in the front end is queued there if no layer handles
//!   [`Event::OpenScene`](crate::Event::OpenScene). The tick changes to it, like by
//!   [`World::change_scene`].
//! - As a tick starts, its input goes in the world
//!   ([`World::take_player_input`](WorldInputInternal::take_player_input)). It leaves as the tick
//!   ends ([`World::clear_player_input`](WorldInputInternal::clear_player_input)), so no snapshot
//!   holds it.
//! - Actions' values outlast the tick: the world keeps each player's ([`Acting`]). It's a saved
//!   resource, so rollback, snapshots and lockstep joiners have it. The hash reads no resource.
//!
//! The input names the player whose run took it. So each lockstep peer's scripts read both
//! players' input, and know whose each is. A peer refuses input that names another player
//! (`net.bad_command`), like any command. A scene is everyone's, so it comes only from the run that
//! has the world: a server refuses its clients', and a host its joiner's.

use std::fmt::{self, Debug, Write as _};

use gg_core::math::Vec2;
use gg_core::{Error, Result};
use gg_ui::{key_of, number_of};

use crate::codes;
use crate::ecs::Saved;
use crate::happenings::WorldHappenings;
use crate::recording::text::{self, Text};
use crate::reflect::Reflect;
use crate::sealed::Sealed;
#[cfg(doc)]
use crate::{ActionFile, ActionName, Actions, GameUi};
use crate::{Context, Layer, Tick, World, WorldSleep};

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
    /// Chose the scene at this path from the asset root.
    Scene { player: u8, scene: String },
}

/// The variant of [`PlayerInput`] that only the run that has the world queues.
pub(crate) const SCENE: &str = "Scene";

/// What a widget holds after a tick's changes, from [`World::ui_changed`](WorldInput::ui_changed).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum UiChange<'a> {
    /// A slider's value.
    Number(f32),
    /// A toggle's value.
    On(bool),
    /// A drop-down's choice, from 0.
    Choice(u32),
    /// A text field's text.
    Text(&'a str),
}

/// A player's action as the input so far left it, from
/// [`World::action_state`](WorldInput::action_state).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ActionState {
    /// A button's 1 or 0, or an axis's value, in `x`; or a pair of axes' value. Zero at rest.
    pub value: Vec2,
    /// Whether this tick's input moved it from rest.
    pub pressed: bool,
    /// Whether this tick's input brought it back to rest. A tap between two ticks is both pressed
    /// and released, and at rest.
    pub released: bool,
}

impl ActionState {
    /// Whether it's away from rest: a button held, an axis not 0.
    pub fn held(self) -> bool {
        self.value != Vec2::ZERO
    }

    /// An axis's value, from -1 to 1, or a button's 1 or 0.
    pub fn axis(self) -> f32 {
        self.value.x
    }
}

impl PlayerInput {
    /// The player, UI and node it names, if it's of a UI.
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
            Self::Action { .. } | Self::Scene { .. } => None,
        }
    }

    /// The change of a UI it holds, if it's one.
    fn change(&self) -> Option<UiChange<'_>> {
        match self {
            Self::Pressed { .. } | Self::Action { .. } | Self::Scene { .. } => None,
            Self::Number { value, .. } => Some(UiChange::Number(*value)),
            Self::On { value, .. } => Some(UiChange::On(*value)),
            Self::Choice { value, .. } => Some(UiChange::Choice(*value)),
            Self::Text { value, .. } => Some(UiChange::Text(value)),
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
            Error::new(codes::SNAPSHOT_BAD, message)
        })
    }
}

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
        let held = acting.acted.iter();
        let held = held.filter(|acted| acted.player == player && acted.value != Vec2::ZERO);
        let let_go = held.map(|acted| PlayerInput::Action {
            player,
            action: acted.action.clone(),
            value: Vec2::ZERO,
        });
        let let_go: Vec<PlayerInput> = let_go.collect();
        self.player.queued.extend(let_go);
    }
}

/// What players' input adds to [`World`]: starting a tick by hand, and reading what players did
/// to UIs and actions since the last.
///
/// It's implemented only for `World`. The [prelude](crate::prelude) brings it in scope.
pub trait WorldInput: Sealed {
    /// Starts `tick` as a run does before any layer ticks: the events sent and what happened since
    /// the last tick began become what this tick's scripts hear, and the tick under way is `tick`.
    ///
    /// A run calls it itself. Code that ticks a world by hand, as a game's tests do, calls it
    /// before each tick's systems, so scripts' `received`, `crafted`, `arrived` and `job_done`
    /// hooks hear (docs/LUAU.md). It allocates nothing.
    fn start_tick(&mut self, tick: crate::Tick);

    /// The player who pressed button `node` of a UI a layer added as `ui` since the last tick: the
    /// first, if several did. Enter on a text field presses it too.
    ///
    /// [`GameUi::event`] queues each press as input for the next tick, so a tick reads it here
    /// with no command of its own. Recordings and peers carry it. Scripts read it through
    /// `gg.ui.pressed`.
    fn ui_pressed(&self, ui: &str, node: &str) -> Option<u8>;

    /// The player who pressed the button `node` of a list's item since the last tick, and the
    /// item's key: the first, if several were pressed.
    ///
    /// A button that a file writes as `card` in a `for` is `card:7` to [`ui_pressed`] for the item
    /// with the key 7. Here it's `card`, and the key says which. For a key that's a number,
    /// [`ui_pressed_number`](Self::ui_pressed_number) gives it as one. Scripts read both through
    /// `gg.ui.pressed_item`.
    ///
    /// [`ui_pressed`]: Self::ui_pressed
    fn ui_pressed_item(&self, ui: &str, node: &str) -> Option<(u8, &str)>;

    /// Like [`ui_pressed_item`](Self::ui_pressed_item), with the item's key as the number it was
    /// given by.
    ///
    /// ```no_run
    /// # use gg_engine::{World, WorldInput};
    /// # fn tick(world: &mut World, play: impl Fn(u32)) {
    /// if let Some((_player, card)) = world.ui_pressed_number("fight", "card") {
    ///     play(card);
    /// }
    /// # }
    /// ```
    ///
    /// `None` too for a key that's a name, or a number that `N` can't hold.
    fn ui_pressed_number<N: TryFrom<u64>>(&self, ui: &str, node: &str) -> Option<(u8, N)>;

    /// What widget `node` of a UI a layer added as `ui` holds after the players' changes since the
    /// last tick, and the player who made the last. `None` if none changed it.
    ///
    /// It comes like [`ui_pressed`](Self::ui_pressed). Scripts read it through `gg.ui.changed`.
    fn ui_changed(&self, ui: &str, node: &str) -> Option<(UiChange<'_>, u8)>;

    /// Player `player`'s action `action` as the input so far left it, for a tick to read.
    ///
    /// The action is named as `Debug` writes it, as [`Actions::event_shared`] shares it:
    /// `Act::Jump` reads `Jump`, and an [`ActionName`] reads its name. An action that never moved
    /// is at rest. Player 0 is the run's outside a session. Nothing is allocated.
    ///
    /// Only what a layer feeds through `event_shared`, or an [`ActionFile`]'s look, reaches the
    /// world. The world keeps it, so recordings, peers, rollback and snapshots carry it. A run
    /// restored, as after a restart in place, lets go of what its player held at its next tick.
    /// So a tick reads its actions here, with no commands of its own and no release in
    /// [`Layer::restored`].
    fn action_state(&self, player: u8, action: impl Debug) -> ActionState;
}

impl WorldInput for World {
    fn start_tick(&mut self, tick: crate::Tick) {
        self.take_player_input(&mut Vec::new());
        self.set_now(tick.number);
    }

    fn ui_pressed(&self, ui: &str, node: &str) -> Option<u8> {
        let tick_input = self.resource::<TickInput>()?;
        tick_input.0.iter().find_map(|input| {
            let (player, of, named) = input.names()?;
            let pressed = matches!(input, PlayerInput::Pressed { .. }) && of == ui && named == node;
            pressed.then_some(player)
        })
    }

    fn ui_pressed_item(&self, ui: &str, node: &str) -> Option<(u8, &str)> {
        let (player, item) = pressed_item(self, ui, node)?;
        Some((player, key_of(item)?))
    }

    fn ui_pressed_number<N: TryFrom<u64>>(&self, ui: &str, node: &str) -> Option<(u8, N)> {
        let (player, item) = pressed_item(self, ui, node)?;
        Some((player, number_of(item)?))
    }

    fn ui_changed(&self, ui: &str, node: &str) -> Option<(UiChange<'_>, u8)> {
        let tick_input = self.resource::<TickInput>()?;
        tick_input.0.iter().rev().find_map(|input| {
            let (player, of, named) = input.names()?;
            let change = input.change().filter(|_| of == ui && named == node)?;
            Some((change, player))
        })
    }

    fn action_state(&self, player: u8, action: impl Debug) -> ActionState {
        let acted = acted(self, |acted| {
            acted.player == player && writes(&action, &acted.action)
        });
        acted.map_or_else(ActionState::default, |acted| ActionState {
            value: acted.value,
            pressed: acted.pressed,
            released: acted.released,
        })
    }
}

/// The engine's own part of players' input in [`World`]: a tick's input coming and going, and
/// actions read by name, as scripts and the layer stack read them.
pub(crate) trait WorldInputInternal {
    /// Takes `inputs` as the tick's input, after any it holds, and empties `inputs`.
    ///
    /// It's called as each tick begins, so it also makes the events sent since the last tick began
    /// the ones scripts receive in this one ([`World::turn_events`]), and likewise what happened
    /// ([`WorldHappenings::turn_happenings`]). It counts the tick begun ([`World::begin_tick`])
    /// too.
    ///
    /// Each action's change applies to [`Acting`] as it comes. Once the world has held as many
    /// inputs and actions, it allocates nothing.
    fn take_player_input(&mut self, inputs: &mut Vec<PlayerInput>);

    /// Drops the tick's input, as the tick ends. Actions keep their values.
    fn clear_player_input(&mut self);

    /// Player `player`'s action `action`, named as `Debug` writes it: at rest if it never moved.
    fn action(&self, player: u8, action: &str) -> Vec2;

    /// Whether any player holds action `action` away from rest.
    fn action_held_by_any(&self, action: &str) -> bool;

    /// The player who moved action `action` from rest this tick: the lowest, if several did.
    fn action_pressed(&self, action: &str) -> Option<u8>;

    /// The player who brought action `action` back to rest this tick: the lowest, if several did.
    fn action_released(&self, action: &str) -> Option<u8>;

    /// Whether player `player` moved action `action` from rest this tick.
    fn action_pressed_by(&self, action: &str, player: u8) -> bool;

    /// Whether player `player` brought action `action` back to rest this tick.
    fn action_released_by(&self, action: &str, player: u8) -> bool;
}

impl WorldInputInternal for World {
    fn take_player_input(&mut self, inputs: &mut Vec<PlayerInput>) {
        self.turn_events();
        self.turn_happenings();
        self.begin_tick();
        if inputs.is_empty() {
            return;
        }
        for input in inputs.iter() {
            if let PlayerInput::Scene { scene, .. } = input {
                self.change_scene(scene);
            }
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

    fn clear_player_input(&mut self) {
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

    fn action(&self, player: u8, action: &str) -> Vec2 {
        let acted = acted(self, |acted| {
            acted.player == player && acted.action == action
        });
        acted.map_or(Vec2::ZERO, |acted| acted.value)
    }

    fn action_held_by_any(&self, action: &str) -> bool {
        let held = |acted: &Acted| acted.action == action && acted.value != Vec2::ZERO;
        acted(self, held).is_some()
    }

    fn action_pressed(&self, action: &str) -> Option<u8> {
        let acted = acted(self, |acted| acted.pressed && acted.action == action);
        acted.map(|acted| acted.player)
    }

    fn action_released(&self, action: &str) -> Option<u8> {
        let acted = acted(self, |acted| acted.released && acted.action == action);
        acted.map(|acted| acted.player)
    }

    fn action_pressed_by(&self, action: &str, player: u8) -> bool {
        let by = |acted: &Acted| acted.pressed && acted.player == player && acted.action == action;
        acted(self, by).is_some()
    }

    fn action_released_by(&self, action: &str, player: u8) -> bool {
        let by = |acted: &Acted| acted.released && acted.player == player && acted.action == action;
        acted(self, by).is_some()
    }
}

/// The player who pressed `node` of an item, and the node's whole name.
fn pressed_item<'w>(world: &'w World, ui: &str, node: &str) -> Option<(u8, &'w str)> {
    let tick_input = world.resource::<TickInput>()?;
    tick_input.0.iter().find_map(|input| {
        let (player, of, named) = input.names()?;
        let pressed = matches!(input, PlayerInput::Pressed { .. }) && of == ui;
        let item = named.strip_prefix(node)?.starts_with(':');
        (pressed && item).then_some((player, named))
    })
}

/// The action `which` picks, of the lowest player if several.
fn acted(world: &World, which: impl Fn(&Acted) -> bool) -> Option<&Acted> {
    let acting = world.resource::<Acting>()?;
    let picked = acting.acted.iter().filter(|acted| which(acted));
    picked.min_by_key(|acted| acted.player)
}

/// Whether `action`'s `Debug` writes `name`, compared as it writes, so nothing is allocated.
fn writes(action: &impl Debug, name: &str) -> bool {
    /// What's left of the name to compare, or `None` once a part differs.
    struct Rest<'a>(Option<&'a str>);

    impl fmt::Write for Rest<'_> {
        fn write_str(&mut self, part: &str) -> fmt::Result {
            self.0 = self.0.and_then(|rest| rest.strip_prefix(part));
            self.0.map(|_| ()).ok_or(fmt::Error)
        }
    }

    let mut rest = Rest(Some(name));
    write!(rest, "{action:?}").is_ok() && rest.0 == Some("")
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
pub(crate) mod tests {
    use super::*;
    use crate::ActionName;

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

    /// Player `player`'s `action`, at `value`.
    pub(crate) fn action(player: u8, action: &str, value: Vec2) -> PlayerInput {
        PlayerInput::Action {
            player,
            action: action.to_owned(),
            value,
        }
    }

    /// A tick reads the first player's press and the last change, by UI and node, until it ends.
    #[test]
    fn a_tick_reads_the_first_press_and_the_last_change_until_it_ends() {
        let mut world = World::default();
        assert_eq!(world.ui_pressed("menu", "play"), None, "no input yet");
        let mut inputs = vec![
            pressed(1, "play"),
            number(0, 0.25),
            pressed(0, "play"),
            number(1, 0.5),
        ];
        world.take_player_input(&mut inputs);
        assert!(inputs.is_empty(), "taken");
        assert_eq!(world.ui_pressed("menu", "play"), Some(1));
        assert_eq!(world.ui_pressed("menu", "quit"), None);
        assert_eq!(world.ui_pressed("hud", "play"), None, "another UI");
        assert_eq!(
            world.ui_pressed("menu", "volume"),
            None,
            "changed, not pressed"
        );
        assert_eq!(
            world.ui_changed("menu", "volume"),
            Some((UiChange::Number(0.5), 1))
        );
        let pressed = world.ui_changed("menu", "play");
        assert_eq!(pressed, None, "pressed, not changed");
        world.clear_player_input();
        assert_eq!(world.ui_pressed("menu", "play"), None);
        assert_eq!(world.ui_changed("menu", "volume"), None);
    }

    /// A press of an item's button is found by the button's name, with the key as text or a number.
    #[test]
    fn a_tick_reads_which_item_was_pressed() {
        let mut world = World::default();
        let mut inputs = vec![
            pressed(0, "card"),
            pressed(0, "cards:3"),
            pressed(1, "card:70000"),
            pressed(0, "row:vsync"),
        ];
        world.take_player_input(&mut inputs);
        assert_eq!(world.ui_pressed_item("menu", "card"), Some((1, "70000")));
        assert_eq!(
            world.ui_pressed_number("menu", "card"),
            Some((1, 70_000_u32))
        );
        assert_eq!(world.ui_pressed_number::<u16>("menu", "card"), None);
        assert_eq!(world.ui_pressed_item("menu", "row"), Some((0, "vsync")));
        assert_eq!(world.ui_pressed_number::<u32>("menu", "row"), None);
        assert_eq!(world.ui_pressed_item("hud", "card"), None, "another UI");
    }

    /// An action keeps each player's value past its tick. Its press and release are the tick's:
    /// a tap within one tick gives both, and leaves it at rest.
    #[test]
    fn actions_keep_their_values_and_a_tick_reads_their_presses_and_releases() {
        let mut world = World::default();
        assert_eq!(world.action(0, "Jump"), Vec2::ZERO, "never moved");
        world.take_player_input(&mut vec![
            action(1, "Jump", Vec2::X),
            action(0, "Walk", Vec2::new(-0.5, 0.0)),
        ]);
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
            action(0, "Jump", Vec2::X),
            action(0, "Jump", Vec2::ZERO),
            action(1, "Jump", Vec2::ZERO),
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
        world.take_player_input(&mut vec![action(0, "Walk", Vec2::X)]);
        assert_eq!(
            (world.action_pressed("Walk"), world.action_released("Walk")),
            (None, None)
        );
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

    /// The players' actions save and load through one line, with no tick's presses.
    #[test]
    fn actions_save_and_load_through_a_line() {
        let mut world = World::default();
        world.take_player_input(&mut vec![
            action(0, "Jump", Vec2::X),
            action(1, "Fire(Slot { n: 2 })", Vec2::X),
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
