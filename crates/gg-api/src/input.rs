//! Input injection and layer action/control description types.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::Number;

/// Fields to sample before and after each tick of a paused local `step` or held `input`.
///
/// The initial reading precedes the first input event. The answer is [`Observed`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Observe {
    /// An ID or a unique name, resolved once.
    pub entity: String,
    /// One to eight distinct `Component.path`s of at most 256 bytes each.
    ///
    /// Each must reach a finite number or a bool without crossing an enum variant.
    pub fields: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<Until>,
}

impl Observe {
    /// Checks the request's bounds and names before looking at the world.
    pub fn validate(&self) -> Result<(), &'static str> {
        if !(1..=8).contains(&self.fields.len()) {
            return Err("needs 1 to 8 fields");
        }
        for (index, field) in self.fields.iter().enumerate() {
            if field.len() > 256
                || !field
                    .split_once('.')
                    .is_some_and(|(component, path)| !component.is_empty() && !path.is_empty())
            {
                return Err("each field must be a Component.path of at most 256 bytes");
            }
            if self.fields[..index].contains(field) {
                return Err("each field must appear only once");
            }
        }
        if let Some(until) = &self.until
            && !self.fields.contains(&until.rising_edge)
        {
            return Err("until.rising_edge must name one of the fields");
        }
        Ok(())
    }
}

/// When to stop sampling early.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Until {
    /// Stop after the first tick that changes this bool in [`Observe::fields`] from false to true.
    pub rising_edge: String,
}

/// What a sampled `step` or `input` saw, including the last tick it ran.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Observed {
    pub id: String,
    /// The initial tick count, as [`crate::Status::ticks`] gives it.
    pub start: u64,
    /// The final tick count.
    pub ticks: u64,
    /// How many ticks ran.
    pub elapsed: u64,
    pub reason: ObservationEnd,
    /// Each reading by its requested `Component.path`.
    pub fields: BTreeMap<String, ObservedField>,
}

/// Why a sampled command stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ObservationEnd {
    /// The requested ticks ran without meeting a condition.
    Limit,
    /// The condition held, even if it first held on the last allowed tick.
    RisingEdge,
}

/// The initial and final values and what happened in between.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ObservedField {
    Number {
        initial: Number,
        last: Number,
        max: Maximum,
    },
    Bool {
        initial: bool,
        last: bool,
        rising: Edges,
        falling: Edges,
    },
}

/// The first occurrence of the greatest value, including the initial reading.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Maximum {
    pub value: Number,
    #[serde(flatten)]
    pub when: SampleTick,
}

/// Changes in one direction, false to true for rising and true to false for falling.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edges {
    pub count: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<SampleTick>,
}

/// When a field had a value.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SampleTick {
    /// The tick count in the run.
    pub tick: u64,
    /// Ticks since the initial reading, zero for that reading.
    pub elapsed: u64,
}

/// What `input` without a wait or `hold` answers: what the API's inputs hold down once its events
/// are handed.
///
/// Each list is left out when empty, so nothing held answers `{}`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Handed {
    /// Each key, button, stick and trigger the API's `input`s pressed or moved and left so, in
    /// the order pressed.
    ///
    /// Names are: a key by its `code`, as `KeyR`; `mouse left`; `pad 0 south`;
    /// `pad 0 left stick`; `pad 0 right trigger`. An action's press is its binding's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub held: Vec<String>,
    /// The events' presses of what was down already, named the same way. They changed nothing.
    ///
    /// A layer sees no press without a release before it, as
    /// `{"action":{"name":"Jump","value":0}}` gives.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub already_down: Vec<String>,
}

/// What `input` takes: the events to hand the game's layers, in order, with the ticks to
/// [wait](InputEvent::Wait) between them, and how long to hold what they press.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    pub events: Vec<InputEvent>,
    /// The ticks to hold the keys and buttons the events press and leave down, after the last
    /// event: 1 to 10,000, with the waits.
    ///
    /// - The engine releases them as the frame after the last of those ticks starts. It then
    ///   answers with the [`Status`](crate::Status), like `step` does. Until then, frames run no
    ///   tick past it.
    /// - The next tick to run sees the release.
    /// - Events that leave nothing down, such as a click's, just run the ticks.
    /// - While paused, the hold steps its ticks.
    /// - Without it or a wait, `input` answers [`Handed`] at once, before a tick sees the events.
    /// - Without it, keys stay down until an event releases them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hold: Option<u64>,
    /// With a hold and no waits, sample each tick and answer [`Observed`] in place of the status.
    /// Takes presses and actions that press a binding. The controls must be at rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observe: Option<Observe>,
}

/// An event `input` hands the game's layers, as its window would: `{"key":{"key":"KeyW",
/// "pressed":true}}`, a key naming it, holding what it takes; `"cursor_left"` for one taking
/// nothing.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum InputEvent {
    /// A key went down or up, by position.
    ///
    /// The key is named as its W3C UI Events `code` names it, such as `KeyW`, or as winit names it.
    /// winit names `MetaLeft` and `MetaRight` `SuperLeft` and `SuperRight`. `repeat` marks a held
    /// key's repeats.
    Key {
        key: String,
        pressed: bool,
        #[serde(default)]
        repeat: bool,
    },
    /// Text a key's press typed, after it.
    Text(String),
    /// The cursor moved over the view, to `[x, y]` pixels from its top left.
    Cursor([f64; 2]),
    /// The cursor came over the view.
    CursorEntered,
    /// The cursor left the view.
    CursorLeft,
    /// The mouse's raw motion, `[x, y]` in its own units, positive right and down.
    ///
    /// It moves no cursor. It's for looking about with the cursor grabbed.
    Motion([f64; 2]),
    /// A mouse button went down or up.
    Button { button: Button, pressed: bool },
    /// The wheel or a touchpad scrolled: positive `y` up, and positive `x` left.
    Scroll(Scroll),
    /// The view gained or lost the keys.
    Focused(bool),
    /// Ticks to run before the events after it are handed.
    ///
    /// It serves a key held across a jump, or a click once a unit has walked. A wait of 0 waits for
    /// none. While paused, the ticks are stepped, and frames run no tick past them. `input` then
    /// answers with the [`Status`](crate::Status) once the last event is handed, or its hold ends.
    Wait(u64),
    /// The cursor moved to where the view shows an entity, by ID or name, or a point of the world.
    ///
    /// The cursor goes to the pixel `world_to_screen` answers as `at`. It's read as the event is
    /// handed, so a moving target is aimed at where it is then.
    Aim(Aimed),
    /// A gamepad's button went down or up. `pad` numbers the gamepad, 0 if left out. A trigger's
    /// press as a button is `left_trigger` or `right_trigger`, apart from its travel.
    PadButton {
        #[serde(default)]
        pad: u32,
        button: PadButton,
        pressed: bool,
    },
    /// A gamepad's stick moved to `value`, `[x, y]`: right and up positive, of length at most 1,
    /// `[0, 0]` at rest.
    PadStick {
        #[serde(default)]
        pad: u32,
        stick: Stick,
        value: [f32; 2],
    },
    /// A gamepad's trigger moved to `value`: 0 at rest, 1 all the way.
    PadTrigger {
        #[serde(default)]
        pad: u32,
        trigger: Trigger,
        value: f32,
    },
    /// An action a layer binds, by name as `actions` lists it, set to `value`.
    ///
    /// It's handed as the events of the first binding that gives the value, on pad 0, like a
    /// player's keys or stick would be. It's also handed as the events of the other bindings let go
    /// of. Keys and buttons give only -1, 0 and 1. Sticks and triggers give values between. A point
    /// ([`ActionKind::Point`]) is handed as [`InputEvent::Aim`] at it, so it's where the cursor
    /// then meets the plane, and needs `view` ([Grants](crate#grants)).
    Action {
        name: String,
        /// A button's 1, pressed, the default, or 0; an axis's -1 to 1; a pair of axes' `[x, y]`; a
        /// point's `[x, y]` in the world.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        value: Option<ActionValue>,
    },
}

/// What an [`InputEvent::Aim`] aims at: `"Enemy 1"`, an entity by ID or name, or `[x, y, z]`, a
/// point of the world.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "an entity's ID or name, or a point's `[x, y, z]`"
)]
pub enum Aimed {
    Entity(String),
    Point([f64; 3]),
}

/// An action's value, as [`InputEvent::Action`] sets it.
///
/// A number for a button or an axis, `[x, y]` for a pair of axes, each from -1 to 1. A pair longer
/// than 1 is treated as length 1, like the game's `Actions` makes keys held diagonally. A point's
/// is `[x, y]` in the world, on the plane z = 0, which the cursor is aimed at as
/// [`InputEvent::Aim`] aims.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "an action's `value`: a number, or `[x, y]` for a pair of axes or a point"
)]
pub enum ActionValue {
    Axis(f32),
    Axis2([f32; 2]),
}

/// A gamepad's button, by position as keys are.
///
/// `south` is Xbox's A and PlayStation's Cross, `select` View and Create, `start` Menu and Options.
/// Shoulders are the bumpers above the triggers; thumbs are the sticks pressed in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PadButton {
    South,
    East,
    North,
    West,
    LeftShoulder,
    RightShoulder,
    LeftTrigger,
    RightTrigger,
    Select,
    Start,
    Mode,
    LeftThumb,
    RightThumb,
    #[serde(rename = "dpad_up")]
    DPadUp,
    #[serde(rename = "dpad_down")]
    DPadDown,
    #[serde(rename = "dpad_left")]
    DPadLeft,
    #[serde(rename = "dpad_right")]
    DPadRight,
}

/// A gamepad's stick: `"left"` or `"right"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Stick {
    Left,
    Right,
}

/// A gamepad's trigger: `"left"` or `"right"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    Left,
    Right,
}

/// A stick's way: `"left"`, `"right"`, `"down"` or `"up"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Left,
    Right,
    Down,
    Up,
}

/// What `actions` answers: the game's controls, from the top layer down. Actions come in the order
/// each layer first bound them, and other controls in the order it listed them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActionList {
    pub actions: Vec<Action>,
    /// What the layers read apart from their actions, such as a look by the mouse or a click.
    #[serde(default)]
    pub controls: Vec<Control>,
}

/// An action as `actions` lists it. `input`'s [`InputEvent::Action`] sets it by name.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Action {
    /// As the layer's code writes it in debug output, such as `Jump`.
    pub name: String,
    /// The layer's type's name, without its path.
    pub layer: String,
    pub kind: ActionKind,
    /// What it does in the game, as the layer says: what its value moves, in what units, and when.
    /// `None` where the layer doesn't say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub does: Option<String>,
    /// Each binding's sources, in the order bound: a button's one; an axis's negative then
    /// positive; a pair of axes' left, right, down and up; a point's [`Source::Pointer`]. They're as
    /// bound now, with the player's own bindings over the game's.
    pub bindings: Vec<Vec<Source>>,
}

/// A control a layer reads apart from its actions, as `actions` lists it. `input` hands it as its
/// events.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Control {
    /// The layer's type's name, without its path.
    pub layer: String,
    pub reads: Reads,
    /// What it does in the game, as the layer says, with its units, as a look's radians a unit.
    pub does: String,
}

/// What a [`Control`] reads, named as `input` hands it: a [`Source`], such as `{"button":"left"}`;
/// or the mouse's `"motion"`, `"scroll"` or `"cursor"`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    untagged,
    expecting = "a source, as `{\"key\":\"Escape\"}`, or `\"motion\"`, `\"scroll\"` or `\"cursor\"`"
)]
pub enum Reads {
    Source(Source),
    Pointer(Pointer),
}

/// The mouse's input that isn't a button: its raw `motion`, as a look reads it with the cursor
/// grabbed; its wheel's `scroll`; or where the `cursor` is, as an aim or a click reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Pointer {
    Motion,
    Scroll,
    Cursor,
}

/// How an action reads its bindings: as a button, held or not; an axis, -1 to 1; a pair of axes,
/// across and up; or a point, where the pointer points in the world.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ActionKind {
    Button,
    Axis,
    Axis2,
    Point,
}

/// What a binding reads, named as `input` hands it: `{"key":"KeyW"}`, `{"button":"left"}`,
/// `{"pad_button":"south"}`, a stick's way `{"pad_stick":["left","up"]}`, or
/// `{"pad_trigger":"right"}`'s travel.
///
/// `"pointer"` is where the pointer points in the world, on the plane z = 0, which only a point
/// reads. `"unbound"` is nothing: the player gave the source there to another action.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    Key(String),
    Button(Button),
    PadButton(PadButton),
    PadStick(Stick, Direction),
    PadTrigger(Trigger),
    Pointer,
    Unbound,
}

/// A mouse button: `"left"`, `"right"`, `"middle"`, the side buttons `"back"` and `"forward"`, or
/// another by its number, `{"other":9}`, which differs by platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Button {
    Left,
    Right,
    Middle,
    Back,
    Forward,
    Other(u16),
}

/// How far a scroll went: `{"lines":[x, y]}`, a wheel's notches, or `{"pixels":[x, y]}`, a
/// touchpad's.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Scroll {
    Lines([f32; 2]),
    Pixels([f64; 2]),
}
