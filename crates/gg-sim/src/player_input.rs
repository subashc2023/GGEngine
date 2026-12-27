//! What players did, as input of the engine's own.
//!
//! It's presses and changes of a game's UIs, changes of its actions, and the scenes they chose in
//! its front end. Scripts read it through
//! `gg.ui.pressed`, `gg.ui.pressed_item`, `gg.ui.changed` and `gg.action`. Rust ticks read it
//! through [`World::ui_pressed`](WorldInput::ui_pressed),
//! [`World::ui_pressed_item`](WorldInput::ui_pressed_item),
//! [`World::ui_changed`](WorldInput::ui_changed) and
//! [`World::action_state`](WorldInput::action_state).
//!
//! - gg-engine's `GameUi::event` queues each press and change it gives a layer in the context.
//!   `Actions::event_shared` queues each change of an action there too.
//! - The layer stack carries that queue like a layer's commands, after the layers' queues. So
//!   recordings, peers, rollback and SyncTest carry it too.
//! - A scene chosen in the front end is queued there if no layer handles
//!   `Event::OpenScene`. The tick changes to it, like by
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

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt::{self, Debug, Write as _};
use std::sync::{Arc, OnceLock, PoisonError, RwLock};

use gg_world::{Entity, WorldInternal};

use gg_core::math::Vec2;
use gg_core::{Error, Result};
use gg_ui::{key_of, number_of};

use crate::ecs::Saved;
use crate::happenings::WorldHappenings;
use crate::reflect::text::{self, Text};
use crate::reflect::{Digest, Reflect, Type, Types, Value, downcast_ref, wrong_kind};
use crate::sealed::Sealed;
use crate::{World, WorldSleep};

/// An interned action name, compact and `Copy`, so queuing and reading actions allocates nothing.
///
/// Reflection describes, serializes, and digests it identically to `String`, never exposing its
/// process-local ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[doc(hidden)]
pub struct ActionSymbol(u32);

/// Maximum distinct action names kept by the process interner.
const MAX_ACTION_SYMBOLS: usize = 4_096;

/// Maximum total UTF-8 bytes kept across all interned action names.
const MAX_ACTION_NAME_BYTES: usize = 1 << 20;

/// Maximum UTF-8 byte length of a single interned action name.
const MAX_SINGLE_ACTION_BYTES: usize = 4_096;

#[derive(Default)]
struct ActionNames {
    names: Vec<Arc<str>>,
    by_name: HashMap<Arc<str>, u32>,
    total_bytes: usize,
}

impl ActionNames {
    fn try_intern_within(
        &mut self,
        name: &str,
        max_symbols: usize,
        max_bytes: usize,
    ) -> Result<ActionSymbol> {
        if let Some(&id) = self.by_name.get(name) {
            return Ok(ActionSymbol(id));
        }
        if name.len() > MAX_SINGLE_ACTION_BYTES {
            return Err(Error::new(
                gg_world::codes::REFLECT_OUT_OF_RANGE,
                format!(
                    "action name is {} bytes, past the limit of {MAX_SINGLE_ACTION_BYTES}",
                    name.len()
                ),
            ));
        }
        if self.names.len() >= max_symbols {
            return Err(Error::new(
                gg_world::codes::REFLECT_OUT_OF_RANGE,
                format!("more than {max_symbols} distinct action names interned"),
            ));
        }
        let next_bytes = self
            .total_bytes
            .checked_add(name.len())
            .filter(|&bytes| bytes <= max_bytes)
            .ok_or_else(|| {
                Error::new(
                    gg_world::codes::REFLECT_OUT_OF_RANGE,
                    format!("interned action names exceed {max_bytes} bytes"),
                )
            })?;
        let id = u32::try_from(self.names.len()).map_err(|_| {
            Error::new(
                gg_world::codes::REFLECT_OUT_OF_RANGE,
                "more than u32::MAX distinct action names interned",
            )
        })?;
        let shared: Arc<str> = Arc::from(name);
        self.names.push(Arc::clone(&shared));
        self.by_name.insert(shared, id);
        self.total_bytes = next_bytes;
        Ok(ActionSymbol(id))
    }
}

static ACTION_NAMES: OnceLock<RwLock<ActionNames>> = OnceLock::new();

fn action_names() -> &'static RwLock<ActionNames> {
    ACTION_NAMES.get_or_init(|| RwLock::new(ActionNames::default()))
}

/// Formats `action` with `Debug` into a stack buffer (falling back to a reused thread-local
/// `String` for names longer than 64 bytes) and passes the formatted slice to `f`.
fn with_debug<R>(action: impl Debug, f: impl FnOnce(&str) -> R) -> R {
    struct StackBuf {
        buf: [u8; 64],
        len: usize,
    }

    impl fmt::Write for StackBuf {
        fn write_str(&mut self, s: &str) -> fmt::Result {
            let end = self.len.checked_add(s.len()).ok_or(fmt::Error)?;
            if end > self.buf.len() {
                return Err(fmt::Error);
            }
            self.buf[self.len..end].copy_from_slice(s.as_bytes());
            self.len = end;
            Ok(())
        }
    }

    let mut stack = StackBuf {
        buf: [0; 64],
        len: 0,
    };
    if write!(stack, "{action:?}").is_ok() {
        let text = std::str::from_utf8(&stack.buf[..stack.len]).expect("UTF-8 written");
        return f(text);
    }
    thread_local! {
        static FALLBACK: RefCell<String> = const { RefCell::new(String::new()) };
    }
    FALLBACK.with(|cell| {
        let mut text = cell.borrow_mut();
        text.clear();
        #[expect(
            clippy::let_underscore_must_use,
            reason = "writing to String cannot fail"
        )]
        let _ = write!(text, "{action:?}");
        f(&text)
    })
}

impl ActionSymbol {
    /// Interns `name`, returning its compact symbol.
    ///
    /// # Errors
    ///
    /// - `reflect.out_of_range` if `name` is longer than 4,096 bytes or would exceed the
    ///   process interner's symbol or total-byte cap.
    pub fn try_intern(name: &str) -> Result<Self> {
        let names = action_names();
        if let Some(&id) = names
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .by_name
            .get(name)
        {
            return Ok(Self(id));
        }
        names
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .try_intern_within(name, MAX_ACTION_SYMBOLS, MAX_ACTION_NAME_BYTES)
    }

    /// Interns `name`, returning its compact symbol.
    ///
    /// # Panics
    ///
    /// - `name` exceeds the action interner's length, symbol-count, or total-byte cap.
    pub fn intern(name: &str) -> Self {
        Self::try_intern(name).unwrap_or_else(|error| panic!("cannot intern action name: {error}"))
    }

    /// Interns `action`'s `Debug` output as a symbol.
    pub fn intern_debug(action: impl Debug) -> Self {
        with_debug(action, Self::intern)
    }

    /// Like [`Self::try_intern`], for an action's `Debug` name.
    ///
    /// # Errors
    ///
    /// - `reflect.out_of_range` if the name exceeds the limits of [`Self::try_intern`].
    pub fn try_intern_debug(action: impl Debug) -> Result<Self> {
        with_debug(action, Self::try_intern)
    }

    /// Looks up `name` without interning it or allocating.
    pub fn find(name: &str) -> Option<Self> {
        let table = ACTION_NAMES
            .get()?
            .read()
            .unwrap_or_else(PoisonError::into_inner);
        table.by_name.get(name).copied().map(Self)
    }

    /// Looks up the symbol matching `action`'s `Debug` output without steady-state allocation.
    pub fn find_debug(action: impl Debug) -> Option<Self> {
        ACTION_NAMES.get()?;
        with_debug(action, Self::find)
    }

    /// Passes this symbol's name to `f` without allocating.
    pub fn with_name<R>(self, f: impl FnOnce(&str) -> R) -> R {
        // Clone the Arc (atomic bump, zero heap allocation) so the lock drops before `f` runs.
        let shared = {
            let table = action_names()
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            Arc::clone(&table.names[self.0 as usize])
        };
        f(&shared)
    }
}

impl From<&str> for ActionSymbol {
    fn from(name: &str) -> Self {
        Self::intern(name)
    }
}

impl From<String> for ActionSymbol {
    fn from(name: String) -> Self {
        Self::intern(&name)
    }
}

impl Reflect for ActionSymbol {
    fn describe(_: &mut Types) -> Result<Type> {
        Ok(Type::String)
    }

    fn to_value(&self) -> Value {
        Value::String(self.with_name(str::to_owned))
    }

    fn from_value(value: &Value) -> Result<Self> {
        match value {
            Value::String(text) => Self::try_intern(text),
            other => Err(wrong_kind("String", other)),
        }
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = self.with_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    fn digest(&self, to: &mut Digest<'_>) {
        self.with_name(|text| {
            let bytes = text.as_bytes();
            if to.measuring() {
                to.count(8 + bytes.len() as u64);
                return;
            }
            to.word(bytes.len() as u64);
            for chunk in bytes.chunks(8) {
                let mut word = [0; 8];
                word[..chunk.len()].copy_from_slice(chunk);
                to.word(u64::from_le_bytes(word));
            }
        });
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Self::try_intern("")
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(*self)
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        *self = *downcast_ref::<Self>(source)?;
        Ok(())
    }

    fn set_str(&mut self, text: &str) -> Result<usize> {
        *self = Self::try_intern(text)?;
        Ok(text.len())
    }
}

/// What a player did: to node `node` of a UI a layer added as `ui`, or to an action.
///
/// It's a command, so its fields are its wire format and a recording's text. `player` is 0
/// outside a session.
#[derive(Clone, Debug, PartialEq, Reflect)]
#[doc(hidden)]
pub enum PlayerInput {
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
    /// axis's value in `x`, a pair of axes' value, or a point's x and y in the world.
    Action {
        player: u8,
        action: ActionSymbol,
        value: Vec2,
    },
    /// Chose the scene at this path from the asset root.
    Scene { player: u8, scene: String },
}

/// The variant of [`PlayerInput`] that only the run that has the world queues.
pub const SCENE: &str = "Scene";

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
pub struct TickInput(Vec<PlayerInput>);

/// Each player's actions, as the input so far left them.
///
/// An action is here from its first change. `pressed` and `released` say what this tick's input
/// did to it, and are false between ticks.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
#[doc(hidden)]
pub struct Acting {
    acted: Vec<Acted>,
}

/// A player's action in [`Acting`].
#[derive(Clone, Debug, PartialEq, Reflect)]
struct Acted {
    player: u8,
    action: ActionSymbol,
    value: Vec2,
    /// Whether this tick's input moved it from rest.
    pressed: bool,
    /// Whether this tick's input brought it back to rest.
    released: bool,
}

impl Saved for Acting {
    const NAME: &'static str = "acting";

    fn prediction_digest(&self, _: &World) -> Option<u64> {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hash = DefaultHasher::new();
        for act in &self.acted {
            (
                act.player,
                act.action,
                act.value.to_array().map(f32::to_bits),
                act.pressed,
                act.released,
            )
                .hash(&mut hash);
        }
        Some(hash.finish())
    }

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
            Error::new(gg_world::codes::SNAPSHOT_BAD, message)
        })
    }
}

/// What players' input adds to [`World`]: starting a tick by hand, and reading what players did
/// to UIs and actions since the last.
///
/// It's implemented only for `World`. The prelude brings it in scope.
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
    /// `GameUi::event` queues each press as input for the next tick, so a tick reads it here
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
    /// # use {gg_sim::WorldInput, gg_world::World};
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
    /// The action is named as `Debug` writes it, as `Actions::event_shared` shares it:
    /// `Act::Jump` reads `Jump`, and an `ActionName` reads its name. An action that never moved
    /// is at rest. Player 0 is the run's outside a session. Nothing is allocated.
    ///
    /// Only what a layer feeds through `event_shared`, or an `ActionFile`'s look, reaches the
    /// world. The world keeps it, so recordings, peers, rollback and snapshots carry it. A run
    /// restored, as after a restart in place, lets go of what its player held at its next tick.
    /// So a tick reads its actions here, with no commands of its own and no release in
    /// `Layer::restored`.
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
        let Some(symbol) = ActionSymbol::find_debug(action) else {
            return ActionState::default();
        };
        let acted = acted(self, |acted| {
            acted.player == player && acted.action == symbol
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
#[doc(hidden)]
pub trait WorldInputInternal {
    /// Takes `inputs` as the tick's input, after any it holds, and empties `inputs`.
    ///
    /// It's called as each tick begins, so it also makes the events sent since the last tick began
    /// the ones scripts receive in this one
    /// ([`World::turn_events`](gg_world::WorldInternal::turn_events)), and likewise what happened
    /// ([`WorldHappenings::turn_happenings`]). It counts the tick begun
    /// ([`World::begin_tick`](gg_world::WorldInternal::begin_tick)) too.
    ///
    /// Each action's change applies to [`Acting`] as it comes. Once the world has held as many
    /// inputs and actions, it allocates nothing.
    fn take_player_input(&mut self, inputs: &mut Vec<PlayerInput>);

    /// Drops the tick's input, as the tick ends. Actions keep their values.
    fn clear_player_input(&mut self);

    /// Player `player`'s action `action`, named as `Debug` writes it: at rest if it never moved.
    fn action(&self, player: u8, action: &str) -> Vec2;

    /// Player `player`'s action `action`, named as `Debug` writes it: `None` if it never moved.
    ///
    /// A point's action reads this, because the origin is a point it may be at.
    fn action_point(&self, player: u8, action: &str) -> Option<Vec2>;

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
        let actions = inputs.iter().filter_map(|input| match *input {
            PlayerInput::Action {
                player,
                action,
                value,
            } => Some((player, action, value)),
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
        let Some(symbol) = ActionSymbol::find(action) else {
            return Vec2::ZERO;
        };
        let acted = acted(self, |acted| {
            acted.player == player && acted.action == symbol
        });
        acted.map_or(Vec2::ZERO, |acted| acted.value)
    }

    fn action_point(&self, player: u8, action: &str) -> Option<Vec2> {
        let symbol = ActionSymbol::find(action)?;
        let acted = acted(self, |acted| {
            acted.player == player && acted.action == symbol
        });
        acted.map(|acted| acted.value)
    }

    fn action_held_by_any(&self, action: &str) -> bool {
        let Some(symbol) = ActionSymbol::find(action) else {
            return false;
        };
        let held = |acted: &Acted| acted.action == symbol && acted.value != Vec2::ZERO;
        acted(self, held).is_some()
    }

    fn action_pressed(&self, action: &str) -> Option<u8> {
        let symbol = ActionSymbol::find(action)?;
        let acted = acted(self, |acted| acted.pressed && acted.action == symbol);
        acted.map(|acted| acted.player)
    }

    fn action_released(&self, action: &str) -> Option<u8> {
        let symbol = ActionSymbol::find(action)?;
        let acted = acted(self, |acted| acted.released && acted.action == symbol);
        acted.map(|acted| acted.player)
    }

    fn action_pressed_by(&self, action: &str, player: u8) -> bool {
        let Some(symbol) = ActionSymbol::find(action) else {
            return false;
        };
        let by = |acted: &Acted| acted.pressed && acted.player == player && acted.action == symbol;
        acted(self, by).is_some()
    }

    fn action_released_by(&self, action: &str, player: u8) -> bool {
        let Some(symbol) = ActionSymbol::find(action) else {
            return false;
        };
        let by = |acted: &Acted| acted.released && acted.player == player && acted.action == symbol;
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
#[doc(hidden)]
pub fn named(action: &impl Debug, name: &str) -> bool {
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
    fn act(&mut self, player: u8, action: ActionSymbol, value: Vec2) {
        let at = self
            .acted
            .iter()
            .position(|acted| acted.player == player && acted.action == action);
        let acted = match at {
            Some(at) => &mut self.acted[at],
            None => {
                self.acted.push(Acted {
                    player,
                    action,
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

    /// The actions player `player` holds away from rest.
    pub fn held(&self, player: u8) -> impl Iterator<Item = ActionSymbol> + '_ {
        let held = self.acted.iter();
        let held = held.filter(move |acted| acted.player == player && acted.value != Vec2::ZERO);
        held.map(|acted| acted.action)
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

    /// Player `player`'s `action`, at `value`.
    fn action(player: u8, action: &str, value: Vec2) -> PlayerInput {
        PlayerInput::Action {
            player,
            action: ActionSymbol::intern(action),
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
        assert!(world.action_held_by_any("Jump"));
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
        let edges = [0, 1, 2].map(|player| {
            (
                world.action_pressed_by("Jump", player),
                world.action_released_by("Jump", player),
            )
        });
        assert_eq!(edges, [(true, true), (false, true), (false, false)]);
        assert!(!world.action_held_by_any("Jump"));
        assert_eq!(
            (world.action(0, "Jump"), world.action(1, "Jump")),
            (Vec2::ZERO, Vec2::ZERO)
        );
        world.clear_player_input();
        assert_eq!(world.action_released("Jump"), None);
        // Moving an axis that stayed away from rest gives neither edge.
        world.take_player_input(&mut vec![action(0, "Walk", Vec2::X)]);
        assert_eq!(world.action(0, "Walk"), Vec2::X);
        assert_eq!(
            (world.action_pressed("Walk"), world.action_released("Walk")),
            (None, None)
        );
    }

    /// A point's action tells the origin from no point yet, for each player.
    #[test]
    fn a_point_is_none_until_its_action_moves() {
        let mut world = World::default();
        assert_eq!(world.action_point(0, "Point"), None);
        world.take_player_input(&mut vec![
            action(0, "Point", Vec2::ZERO),
            action(1, "Point", Vec2::new(3.5, -4.5)),
        ]);
        assert_eq!(world.action_point(0, "Point"), Some(Vec2::ZERO));
        assert_eq!(world.action_point(1, "Point"), Some(Vec2::new(3.5, -4.5)));
        assert_eq!(world.action_point(2, "Point"), None, "another player's");
        assert!(named(&"Point", "\"Point\"") && !named(&"Point", "Point"));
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
        let toggle = PlayerInput::On {
            player: 0,
            ui: "options".to_owned(),
            node: "fullscreen".to_owned(),
            value: true,
        };
        let scene = PlayerInput::Scene {
            player: 1,
            scene: "scenes/start.ron".to_owned(),
        };
        let steer = action(1, "Steer", Vec2::new(0.6, -0.8));
        let inputs = [
            pressed(0, "play"),
            number(1, 0.75),
            text,
            choice,
            toggle,
            steer,
            scene,
        ];
        for input in inputs {
            let back = PlayerInput::from_value(&input.to_value()).expect("a command");
            assert_eq!(back, input);
        }
    }

    /// `ActionSymbol` reflects as `Type::String` with identical text serialization to `String`
    /// and supports both short stack lookups and long (>64-byte) fallback lookups.
    #[test]
    fn action_symbol_reflects_as_string_and_finds_short_and_long_debug_names() {
        let mut types = Types::default();
        assert_eq!(
            ActionSymbol::describe(&mut types).expect("type"),
            Type::String
        );

        let world = World::default();
        let input = action(1, "Steer", Vec2::new(0.5, -0.25));
        let mut written = String::new();
        text::write(&mut written, &input.to_value(), &world);
        assert_eq!(
            written,
            r#"Variant("Action", [("player", UInt(1)), ("action", String("Steer")), ("value", Vec2(0.5, -0.25))])"#
        );
        let parsed = Text::parse(&written, 1)
            .and_then(|parsed| PlayerInput::from_value(&parsed.value(&world)))
            .expect("round-trip");
        assert_eq!(parsed, input);

        // The quotes in a string's Debug output count toward the stack buffer's 64 bytes.
        for bytes in [64, 65] {
            let name = "x".repeat(bytes - 2);
            let debug = format!("{name:?}");
            assert_eq!(ActionSymbol::find_debug(&name), None);
            assert_eq!(ActionSymbol::find(&debug), None, "a miss never interns");
            let symbol = ActionSymbol::intern_debug(&name);
            assert_eq!(ActionSymbol::find_debug(&name), Some(symbol));
            assert_eq!(symbol.with_name(str::to_owned), debug);
        }
    }

    /// `ActionNames::try_intern_within` enforces symbol count, total byte, and single-name byte
    /// limits while still resolving already-interned names when full, and `Reflect` surfaces the
    /// limit cleanly without polluting the global interner.
    #[test]
    fn action_interner_enforces_symbol_and_byte_bounds_and_resolves_existing_when_full() {
        for (names, extra, max_symbols, max_bytes) in [
            (["Jump", "Dash"], "Fire", 2, 1024),
            (["abcdef", "ghij"], "k", 16, 10),
        ] {
            let mut table = ActionNames::default();
            let mut intern = |name: &str| table.try_intern_within(name, max_symbols, max_bytes);
            let saved = names.map(|name| intern(name).expect("fits"));
            assert_ne!(saved[0], saved[1]);
            let error = intern(extra).expect_err("past the limit");
            assert_eq!(error.code(), gg_world::codes::REFLECT_OUT_OF_RANGE);
            assert_eq!(names.map(|name| intern(name).expect("still known")), saved);
            assert_eq!(table.names.len(), names.len());
            // At the byte limit there's room for a name of zero bytes.
            if max_symbols > names.len() {
                let empty = table
                    .try_intern_within("", max_symbols, max_bytes)
                    .expect("no more bytes");
                assert!(!saved.contains(&empty));
            }
            assert_eq!(table.total_bytes, names[0].len() + names[1].len());
            assert!(!table.by_name.contains_key(extra));
        }

        // Single-name byte cap enforced by both local table and Reflection entrypoints without
        // inserting into the process-global table.
        let oversized = "x".repeat(MAX_SINGLE_ACTION_BYTES + 1);
        let err = ActionNames::default()
            .try_intern_within(&oversized, 16, 1 << 20)
            .expect_err("single name past limit");
        assert_eq!(err.code(), gg_world::codes::REFLECT_OUT_OF_RANGE);

        let err = ActionSymbol::from_value(&Value::String(oversized.clone()))
            .expect_err("from_value rejects oversized action name");
        assert_eq!(err.code(), gg_world::codes::REFLECT_OUT_OF_RANGE);
        let mut sym = ActionSymbol::intern("Steer");
        let err = sym
            .set_str(&oversized)
            .expect_err("set_str rejects oversized action name");
        assert_eq!(err.code(), gg_world::codes::REFLECT_OUT_OF_RANGE);
        assert_eq!(ActionSymbol::find(&oversized), None);
    }
}
