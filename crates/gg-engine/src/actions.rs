//! Input actions: what a game does, named by the game and bound to keys, mouse buttons and
//! gamepads. A layer feeds them its events and queues their changes as commands.

use std::fmt::Debug;

use gg_core::math::Vec2;
use gg_core::{Error, Result};

use crate::codes;
use crate::player_input::{ActionSymbol, PlayerInput};
use crate::{Context, Event, Key, MouseButton, Pad, PadButton, Stick, Trigger};

mod file;
mod label;
mod player;

pub use file::{ActionFile, ActionName};
pub(crate) use label::{learn, writes};
pub(crate) use player::PlayerBindings;
pub use player::{BoundAction, BoundSlot, SlotWay, Taken};

/// What a binding reads: a key (by position), a mouse button, or any gamepad's button, stick
/// direction (0 to 1) or trigger pull.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    Key(Key),
    Button(MouseButton),
    PadButton(PadButton),
    PadStick(Stick, Direction),
    PadTrigger(Trigger),
}

impl Source {
    /// Whether it's a gamepad's, rather than a key or a mouse button.
    pub fn on_pad(self) -> bool {
        matches!(
            self,
            Self::PadButton(_) | Self::PadStick(..) | Self::PadTrigger(_)
        )
    }

    /// Whether the source can go part of the way.
    fn analog(self) -> bool {
        matches!(self, Self::PadStick(..) | Self::PadTrigger(_))
    }
}

/// A stick direction: left, right, down or up.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Down,
    Up,
}

/// How an action reads its sources: as a button, an axis, a pair of axes or a point. An action has
/// one kind, and all its bindings are of that kind.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Binding {
    /// Held while its source is held. A stick or trigger's travel can't be a button, because it
    /// would press and release as it wavered about a point. For a trigger's press, use
    /// [`PadButton::LeftTrigger`] or [`PadButton::RightTrigger`].
    Button(Source),
    /// Reads 1 while `positive` is held, -1 while `negative` is held, and 0 while both or neither
    /// are. A stick or trigger reads as far as it goes.
    Axis { negative: Source, positive: Source },
    /// An axis across and an axis up, each given as its negative then its positive source. The
    /// arrows are `x: [ArrowLeft, ArrowRight], y: [ArrowDown, ArrowUp]`.
    Axis2 { x: [Source; 2], y: [Source; 2] },
    /// Where the pointer points in the world, on the plane z = 0: its x and y, from
    /// [`Event::Pointed`].
    ///
    /// - It's a player's input like any action's change, so scripts read it
    ///   (`gg.action.point`) and every peer reads each player's own. A stick standing in for the
    ///   mouse moves it ([`Context::set_stick_as_mouse`]).
    /// - It stays where it last was while the cursor is grabbed or off the view. Losing focus and a
    ///   change of the player's bindings leave it too.
    /// - [`Actions::axis2`] reads it in the run. A controls screen doesn't list it, because no
    ///   player rebinds it.
    Pointer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Button,
    Axis,
    Axis2,
    Point,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Button => "a button",
            Self::Axis => "an axis",
            Self::Axis2 => "a pair of axes",
            Self::Point => "a point",
        }
    }
}

impl Binding {
    /// W, A, S and D (by position) as a pair of axes: A and D across, S and W up.
    pub const WASD: Self = Self::Axis2 {
        x: [Source::Key(Key::KeyA), Source::Key(Key::KeyD)],
        y: [Source::Key(Key::KeyS), Source::Key(Key::KeyW)],
    };

    /// The arrow keys as a pair of axes, like [`WASD`](Self::WASD).
    pub const ARROWS: Self = Self::Axis2 {
        x: [Source::Key(Key::ArrowLeft), Source::Key(Key::ArrowRight)],
        y: [Source::Key(Key::ArrowDown), Source::Key(Key::ArrowUp)],
    };

    /// A stick as a pair of axes.
    pub const fn stick(stick: Stick) -> Self {
        Self::Axis2 {
            x: [
                Source::PadStick(stick, Direction::Left),
                Source::PadStick(stick, Direction::Right),
            ],
            y: [
                Source::PadStick(stick, Direction::Down),
                Source::PadStick(stick, Direction::Up),
            ],
        }
    }

    fn kind(self) -> Kind {
        match self {
            Self::Button(_) => Kind::Button,
            Self::Axis { .. } => Kind::Axis,
            Self::Axis2 { .. } => Kind::Axis2,
            Self::Pointer => Kind::Point,
        }
    }

    /// The binding's sources, in order: a button's one, an axis's negative then positive, and a
    /// pair of axes' left, right, down and up. The pointer is none of them.
    pub(crate) fn sources(self) -> impl Iterator<Item = Source> {
        self.slots().into_iter().flatten()
    }

    /// The binding's [`sources`](Self::sources), each in its slot.
    fn slots(self) -> Slots {
        match self {
            Self::Button(source) => [Some(source), None, None, None],
            Self::Axis { negative, positive } => [Some(negative), Some(positive), None, None],
            Self::Axis2 { x, y } => [x[0], x[1], y[0], y[1]].map(Some),
            Self::Pointer => [None; 4],
        }
    }
}

/// A binding's sources as the player has them, in the order [`Binding::sources`] gives.
///
/// A slot is `None` where the player gave its source to another action, and past the binding's
/// last source.
pub(crate) type Slots = [Option<Source>; 4];

/// A binding of a layer's action.
#[derive(Debug, Clone, Copy)]
struct Bound<A> {
    action: A,
    /// As the game bound it.
    made: Binding,
    /// As the player has it ([`Actions::follow`]). At first as the game bound it.
    now: Slots,
    /// How many bindings were made before it. It counts presses from that point.
    since: u32,
}

impl<A> Bound<A> {
    fn sources(&self) -> impl Iterator<Item = Source> + use<A> {
        self.now.into_iter().flatten()
    }

    /// Reads the binding from the `held` sources pressed since it was made, summed over pads.
    /// A button's 1 or 0, or an axis's value, is in `x`.
    fn value(&self, held: &[Held]) -> Vec2 {
        let down = |slot: usize| {
            let source = self.now[slot];
            let pressed = (held.iter()).filter(|h| Some(h.source) == source && h.at >= self.since);
            pressed.map(|h| h.level).sum::<f32>()
        };
        match self.made {
            Binding::Button(_) => Vec2::new(down(0), 0.0),
            Binding::Axis { .. } => Vec2::new(down(1) - down(0), 0.0),
            Binding::Axis2 { .. } => Vec2::new(down(1) - down(0), down(3) - down(2)),
            Binding::Pointer => Vec2::ZERO,
        }
    }
}

/// A control a layer reads apart from its actions. [`Actions::describe_control`] lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    /// A key, a mouse button, or a gamepad's button, stick or trigger, like a binding reads it.
    Source(Source),
    /// The mouse's raw motion, like a look reads it with the cursor grabbed.
    Motion,
    /// The wheel or a touchpad's scroll.
    Scroll,
    /// Where the cursor is over the view, like an aim reads it, or a click at that point.
    Cursor,
}

/// A layer's controls, from [`Actions::controls`].
///
/// The layer's [`Layer::actions`](crate::Layer::actions) gives them to the tool API.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Controls {
    /// Each binding as the game made it, in the order bound, with its action's name as `Debug`
    /// writes it. [`Context::bound_actions`] has them as the player does.
    pub bindings: Vec<(String, Binding)>,
    /// What each action does, by name, from [`Actions::describe`].
    pub described: Vec<(String, String)>,
    /// The controls the layer reads apart from its actions, and what each does.
    pub others: Vec<(Control, String)>,
}

/// A change of an action's value, from [`Actions::event`].
///
/// The layer queues it as a command, and its next tick applies the command.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Change<A> {
    /// A button went down.
    Pressed(A),
    /// A button went up.
    Released(A),
    /// An axis's new value, from -1 to 1.
    Axis(A, f32),
    /// A pair of axes' new value, of length at most 1.
    Axis2(A, Vec2),
    /// The pointer's new point in the world, of an action bound to [`Binding::Pointer`]. It comes
    /// at each [`Event::Pointed`], so it may be the point it was.
    Point(A, Vec2),
}

/// A source away from rest.
#[derive(Debug, Clone, Copy)]
struct Held {
    source: Source,
    /// The gamepad it's on; `None` for keyboard and mouse.
    pad: Option<Pad>,
    /// How far it goes, above 0: 1 for a key or button.
    level: f32,
    /// How many bindings existed at the source's press, when it left rest.
    at: u32,
}

/// An action's cached symbol, kind and current value in [`Actions`].
#[derive(Debug)]
struct Entry<A> {
    action: A,
    symbol: ActionSymbol,
    kind: Kind,
    value: Vec2,
    shared: bool,
}

/// A layer's actions, of its own type (such as an enum of what its game does), and what does them.
///
/// The layer binds them at start and feeds [`event`](Self::event) each event its
/// [`Layer::event`](crate::Layer::event) gets. It queues the changes as commands, because a tick
/// goes only by its commands. [`event_shared`](Self::event_shared) also gives the changes to the
/// game's scripts. Values are for what's presented, such as the camera. Unlike
/// [`Input`](crate::Input), actions don't see a press that a layer above handled.
///
/// Bindings add up, and so do pads. A button is held while any of its sources is held. Axes add,
/// then stop at 1, so a key pair cancels and a pair of axes goes as far diagonally as straight.
///
/// A source is held from its press (or a stick or trigger leaving rest) to its release. So a
/// release without its press changes nothing, as when the press went to the UI. A held key's
/// repeats change nothing either. A key already down as focus arrives counts from its next press.
/// Losing focus lets go of everything, because not every platform reports releases while
/// unfocused.
///
/// The player's own bindings ([`Context::rebind`]) lie over the game's, by the action's name.
/// Actions fed through `event` or `event_shared` follow them, with no code in the game. Only
/// [`event_as_made`](Self::event_as_made) keeps the game's bindings, for a tool's own controls.
#[derive(Debug)]
pub struct Actions<A> {
    /// Each action, its interned name, its kind, and its value as of the last change given.
    actions: Vec<Entry<A>>,
    bindings: Vec<Bound<A>>,
    /// The bound sources held, as a list because few are held. It has room for every source on
    /// one device, so feeding an event allocates only when a second gamepad first holds more.
    held: Vec<Held>,
    /// Releases owed to the simulation after unbinding a shared action between events.
    unbound: Vec<ActionSymbol>,
    /// How many bindings have been made.
    made: u32,
    /// What actions do, from [`describe`](Self::describe).
    described: Vec<(A, String)>,
    /// What [`describe_control`](Self::describe_control) lists.
    others: Vec<(Control, String)>,
    /// The revision of the player's bindings these follow. `None` until [`event`](Self::event)
    /// or [`event_shared`](Self::event_shared) next looks, as after a binding is made.
    followed: Option<u32>,
    /// How many bindings had been made when [`event_shared`](Self::event_shared) last told the
    /// run its actions' names, so a development build checks those scripts read.
    #[cfg(feature = "dev")]
    told: u32,
}

impl<A> Default for Actions<A> {
    fn default() -> Self {
        Self {
            actions: Vec::new(),
            bindings: Vec::new(),
            held: Vec::new(),
            unbound: Vec::new(),
            made: 0,
            described: Vec::new(),
            others: Vec::new(),
            followed: None,
            #[cfg(feature = "dev")]
            told: 0,
        }
    }
}

impl<A: Copy + Eq + Debug> Actions<A> {
    /// Binds `action` to `binding`, beside its other bindings.
    ///
    /// A source already held for another action counts for this one from its next press.
    ///
    /// Fails, binding nothing, if:
    ///
    /// - the action is bound as another kind,
    /// - its name exceeds the limits of [`ActionSymbol::try_intern`],
    /// - a button reads a stick or trigger's travel,
    /// - an axis's negative source is its positive, because the two would only cancel.
    pub fn bind(&mut self, action: A, binding: Binding) -> Result<()> {
        let kind = binding.kind();
        let bound = self.actions.iter().find(|entry| entry.action == action);
        if let Some(entry) = bound
            && entry.kind != kind
        {
            return Err(Error::new(
                codes::ACTION_BAD_BINDING,
                format!(
                    "action {action:?} is {}, so it can't be bound as {}: {binding:?}",
                    entry.kind.name(),
                    kind.name()
                ),
            ));
        }
        if let Binding::Button(source) = binding
            && source.analog()
        {
            return Err(Error::new(
                codes::ACTION_BAD_BINDING,
                format!(
                    "action {action:?} is a button, so it can't read {source:?}, which goes part \
                     of the way; a trigger's press is PadButton::LeftTrigger or RightTrigger"
                ),
            ));
        }
        let pairs = match binding {
            Binding::Button(_) | Binding::Pointer => [None, None],
            Binding::Axis { negative, positive } => [Some([negative, positive]), None],
            Binding::Axis2 { x, y } => [Some(x), Some(y)],
        };
        if let Some([source, _]) = pairs.into_iter().flatten().find(|[a, b]| a == b) {
            return Err(Error::new(
                codes::ACTION_BAD_BINDING,
                format!(
                    "action {action:?} can't read {source:?} as both the negative and the positive \
                     of {}",
                    kind.name()
                ),
            ));
        }
        if bound.is_none() {
            self.actions.push(Entry {
                action,
                symbol: ActionSymbol::try_intern_debug(action)?,
                kind,
                value: Vec2::ZERO,
                shared: false,
            });
        }
        self.made += 1;
        self.bindings.push(Bound {
            action,
            made: binding,
            now: binding.slots(),
            since: self.made,
        });
        self.followed = None;
        self.reserve();
        Ok(())
    }

    /// Makes room for every bound source to be held at once on one device.
    fn reserve(&mut self) {
        let sources = self.sources();
        let distinct = sources
            .enumerate()
            .filter(|&(i, source)| self.sources().position(|s| s == source) == Some(i))
            .count();
        self.held.reserve(distinct.saturating_sub(self.held.len()));
    }

    /// Binds each action to its binding, in order, like [`bind`](Self::bind).
    ///
    /// Fails like `bind` at the first binding it refuses. The bindings before that one stay bound.
    pub fn bind_all(&mut self, bindings: impl IntoIterator<Item = (A, Binding)>) -> Result<()> {
        (bindings.into_iter()).try_for_each(|(action, binding)| self.bind(action, binding))
    }

    /// Removes `action`'s bindings and value, so it can be bound again. No change is given, and a
    /// held action reads as at rest. The next shared event releases it in the simulation.
    pub fn unbind(&mut self, action: A) {
        self.actions.retain(|entry| {
            if entry.action == action && entry.shared {
                self.unbound.push(entry.symbol);
            }
            entry.action != action
        });
        self.bindings.retain(|bound| bound.action != action);
        self.followed = None;
        let mut held = std::mem::take(&mut self.held);
        held.retain(|held| self.binds(held.source));
        self.held = held;
    }

    /// Feeds an event and gives `changed` each action value the event changes.
    ///
    /// Changes come in the order the actions were bound. An action rebound after
    /// [`unbind`](Self::unbind) comes last.
    ///
    /// It follows the player's own bindings ([`Context::rebind`]). Once a source changed, the next
    /// event first lets go of everything held, like losing focus, so nothing sticks. Then the event
    /// counts by the new bindings. A key held through the change counts from its next press.
    ///
    /// The changes stay in the run, as for a camera. [`event_shared`](Self::event_shared) also
    /// shares them with the simulation and its scripts.
    pub fn event(
        &mut self,
        cx: &mut Context,
        event: &Event<'_>,
        mut changed: impl FnMut(Change<A>),
    ) {
        if self.follow(&mut cx.player.bindings) {
            self.held.clear();
            self.changes(&mut changed);
        }
        self.event_as_made(event, changed);
    }

    /// Feeds an event like [`event`](Self::event), through the bindings as the game made them.
    ///
    /// The player's own bindings don't reach it. It's for a tool's own controls, which no player
    /// rebinds, such as an editor's camera. A game's actions go through `event` or
    /// [`event_shared`](Self::event_shared), so a controls screen's changes reach them.
    pub fn event_as_made(&mut self, event: &Event<'_>, mut changed: impl FnMut(Change<A>)) {
        self.event_as_made_with_symbol(event, |_, change| changed(change));
    }

    fn event_as_made_with_symbol(
        &mut self,
        event: &Event<'_>,
        changed: impl FnMut(&mut Entry<A>, Change<A>),
    ) {
        let level = |pressed| f32::from(u8::from(pressed));
        let moved = match *event {
            Event::Key {
                key,
                pressed,
                repeat: false,
            } => self.hold(Source::Key(key), None, level(pressed)),
            Event::MouseButton { button, pressed } => {
                self.hold(Source::Button(button), None, level(pressed))
            }
            Event::PadButton {
                pad,
                button,
                pressed,
            } => self.hold(Source::PadButton(button), Some(pad), level(pressed)),
            Event::PadStick { pad, stick, value } => [
                (Direction::Left, -value.x),
                (Direction::Right, value.x),
                (Direction::Down, -value.y),
                (Direction::Up, value.y),
            ]
            .into_iter()
            .fold(false, |moved, (direction, way)| {
                let way = if way > 0.0 { way } else { 0.0 };
                self.hold(Source::PadStick(stick, direction), Some(pad), way) | moved
            }),
            Event::PadTrigger {
                pad,
                trigger,
                value,
            } => self.hold(Source::PadTrigger(trigger), Some(pad), value),
            Event::Focused(false) => {
                self.held.clear();
                true
            }
            Event::Pointed { at } => {
                self.point(at, changed);
                return;
            }
            _ => false,
        };
        if moved {
            self.changes_with_symbol(changed);
        }
    }

    /// Puts each action bound to the pointer at `at`, giving `changed` each.
    fn point(&mut self, at: Vec2, mut changed: impl FnMut(&mut Entry<A>, Change<A>)) {
        for entry in &mut self.actions {
            if entry.kind == Kind::Point {
                entry.value = at;
                changed(entry, Change::Point(entry.action, at));
            }
        }
    }

    /// Feeds an event like [`event`](Self::event), and shares each change with the game's
    /// scripts.
    ///
    /// Each change is also queued as input of the engine's own for the next tick, naming the
    /// action as `Debug` writes it and the run's player. Recordings and peers carry it, and
    /// scripts read it through `gg.action` (docs/LUAU.md's Actions). Use it for what the game's
    /// simulation does, and [`event`](Self::event) for what stays in the run, such as a camera.
    ///
    /// A point's change takes the place of one queued since the last tick, so a tick has at most
    /// one of each point's, however many frames moved it. Queuing changes allocates nothing.
    ///
    /// It follows the player's own bindings like `event` does.
    ///
    /// A development build also tells the run the bound actions' names, as they're first bound
    /// or bound again. It warns `action.unknown` of a name a script reads that none has.
    pub fn event_shared(
        &mut self,
        cx: &mut Context,
        event: &Event<'_>,
        mut changed: impl FnMut(Change<A>),
    ) {
        #[cfg(feature = "dev")]
        if self.told != self.made {
            self.told = self.made;
            let names = self
                .actions
                .iter()
                .map(|entry| entry.symbol.with_name(str::to_owned));
            cx.dev.actions.share(names);
        }
        let player = cx.player().unwrap_or(0);
        let lets_go = self.follow(&mut cx.player.bindings);
        for action in self.unbound.drain(..) {
            cx.queue_input(PlayerInput::Action {
                player,
                action,
                value: Vec2::ZERO,
            });
        }
        let mut share = |entry: &mut Entry<A>, change: Change<A>| {
            let symbol = entry.symbol;
            let value = match change {
                Change::Pressed(_) => Vec2::X,
                Change::Released(_) => Vec2::ZERO,
                Change::Axis(_, x) => Vec2::new(x, 0.0),
                Change::Axis2(_, value) => value,
                Change::Point(_, at) => {
                    cx.queue_point(player, symbol, at);
                    changed(change);
                    return;
                }
            };
            entry.shared = value != Vec2::ZERO;
            cx.queue_input(PlayerInput::Action {
                player,
                action: symbol,
                value,
            });
            changed(change);
        };
        if lets_go {
            self.held.clear();
            self.changes_with_symbol(&mut share);
        }
        self.event_as_made_with_symbol(event, share);
    }

    /// Takes up the player's bindings, if they or the game's have changed since the last look.
    ///
    /// Returns whether a source changed, so what's held must let go.
    fn follow(&mut self, player: &mut PlayerBindings) -> bool {
        if self.followed == Some(player.revision()) {
            return false;
        }
        // The game bound or described something since, so the list of bound actions is stale.
        if self.followed.is_none() {
            player.relist();
        }
        self.followed = Some(player.revision());
        let mut changed = false;
        for bound in &mut self.bindings {
            let now = player.slots(&format!("{:?}", bound.action), bound.made);
            changed |= now != bound.now;
            bound.now = now;
        }
        if changed {
            self.reserve();
        }
        changed
    }

    /// Whether `action` is away from rest: a button held, an axis not 0.
    pub fn held(&self, action: A) -> bool {
        self.value(action) != Vec2::ZERO
    }

    /// The action's value: an axis's from -1 to 1, a button's 1 or 0, or a pair of axes' across.
    pub fn axis(&self, action: A) -> f32 {
        self.value(action).x
    }

    /// A pair of axes' value, of length at most 1, or a point's x and y. Another kind's value is
    /// its `x`.
    pub fn axis2(&self, action: A) -> Vec2 {
        self.value(action)
    }

    /// Says what `action` does, for `gg actions` to list. It replaces what was said before.
    ///
    /// Say what the action's value moves in the game, in what units and when. Then an agent plays
    /// without reading the code: "Walks the player: 1 is `Player.speed` units a second". Name the
    /// fields that set its numbers, and the fields it changes, because the agent reads those back.
    pub fn describe(&mut self, action: A, does: impl Into<String>) {
        let does = does.into();
        match self.described.iter_mut().find(|(a, _)| *a == action) {
            Some((_, said)) => *said = does,
            None => self.described.push((action, does)),
        }
        self.followed = None;
    }

    /// Lists a control the layer reads apart from its actions, with what the control does.
    ///
    /// Examples are a look by the mouse's motion, or a click at the cursor. The text replaces
    /// what was said of the control before. Say it like [`describe`](Self::describe) says. Give a
    /// look's units, such as radians a unit of motion, and when it reads, such as only while the
    /// cursor is grabbed.
    pub fn describe_control(&mut self, control: Control, does: impl Into<String>) {
        let does = does.into();
        match self.others.iter_mut().find(|(c, _)| *c == control) {
            Some((_, said)) => *said = does,
            None => self.others.push((control, does)),
        }
    }

    /// The layer's controls, which [`Layer::actions`](crate::Layer::actions) gives the tool API.
    ///
    /// They are each binding as the game made it, in the order bound, what actions do, and the
    /// controls listed apart. Actions are named as `Debug` writes them.
    pub fn controls(&self) -> Controls {
        let name = |action: A| format!("{action:?}");
        let bindings = self.bindings.iter();
        let described = self.described.iter();
        Controls {
            bindings: bindings
                .map(|bound| (name(bound.action), bound.made))
                .collect(),
            described: described
                .map(|(a, does)| (name(*a), does.clone()))
                .collect(),
            others: self.others.clone(),
        }
    }

    /// `action`'s value; at rest if unbound.
    fn value(&self, action: A) -> Vec2 {
        let found = self.actions.iter().find(|entry| entry.action == action);
        found.map_or(Vec2::ZERO, |entry| entry.value)
    }

    /// Every binding's sources, once per binding.
    fn sources(&self) -> impl Iterator<Item = Source> + '_ {
        self.bindings.iter().flat_map(Bound::sources)
    }

    fn binds(&self, source: Source) -> bool {
        self.sources().any(|bound| bound == source)
    }

    /// Holds `source` on `pad` at `level`, or lets go at 0. Returns whether that changed the
    /// source. Leaving rest is the source's press. Bindings made since that press count the source
    /// from its next press.
    fn hold(&mut self, source: Source, pad: Option<Pad>, level: f32) -> bool {
        if !self.binds(source) {
            return false;
        }
        let at = self
            .held
            .iter()
            .position(|held| held.source == source && held.pad == pad);
        match (level > 0.0, at) {
            (true, None) => self.held.push(Held {
                source,
                pad,
                level,
                at: self.made,
            }),
            (true, Some(at)) if self.held[at].level != level => self.held[at].level = level,
            (false, Some(at)) => {
                self.held.swap_remove(at);
            }
            _ => return false,
        }
        true
    }

    /// Recomputes each action's value from the held sources, giving `changed` each that changed.
    fn changes(&mut self, mut changed: impl FnMut(Change<A>)) {
        self.changes_with_symbol(|_, change| changed(change));
    }

    fn changes_with_symbol(&mut self, mut changed: impl FnMut(&mut Entry<A>, Change<A>)) {
        let Self {
            actions,
            bindings,
            held,
            ..
        } = self;
        for entry in actions {
            // A point follows only the pointer's events.
            if entry.kind == Kind::Point {
                continue;
            }
            let bound = bindings.iter().filter(|bound| bound.action == entry.action);
            let sum: Vec2 = bound.map(|bound| bound.value(held)).sum();
            let now = sum.clamp(Vec2::NEG_ONE, Vec2::ONE).clamp_length_max(1.0);
            if now == entry.value {
                continue;
            }
            entry.value = now;
            let change = match entry.kind {
                Kind::Button if now.x > 0.0 => Change::Pressed(entry.action),
                Kind::Button => Change::Released(entry.action),
                Kind::Axis => Change::Axis(entry.action, now.x),
                Kind::Axis2 => Change::Axis2(entry.action, now),
                Kind::Point => unreachable!("skipped"),
            };
            changed(entry, change);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Act {
        Jump,
        Walk,
        Move,
    }

    const NONE: [Change<Act>; 0] = [];
    const SPACE: Binding = Binding::Button(Source::Key(Key::Space));
    const WALK: Binding = Binding::Axis {
        negative: Source::Key(Key::KeyA),
        positive: Source::Key(Key::KeyD),
    };

    fn bound(bindings: impl IntoIterator<Item = (Act, Binding)>) -> Actions<Act> {
        let mut actions = Actions::default();
        actions.bind_all(bindings).expect("bound");
        actions
    }

    fn feed(actions: &mut Actions<Act>, events: &[Event<'_>]) -> Vec<Change<Act>> {
        let mut changes = Vec::new();
        for event in events {
            actions.event_as_made(event, |change| changes.push(change));
        }
        changes
    }

    #[test]
    fn a_button_presses_once_and_releases_once_whichever_of_its_sources_hold_it() {
        let mouse = Binding::Button(Source::Button(MouseButton::Left));
        let mut actions = bound([(Act::Jump, SPACE), (Act::Jump, mouse)]);
        // A tap between frames gives both.
        let tap = [
            Event::key(Key::Space, true, false),
            Event::key(Key::Space, false, false),
        ];
        let tapped = [Change::Pressed(Act::Jump), Change::Released(Act::Jump)];
        assert_eq!(feed(&mut actions, &tap), tapped);
        // A release without its press, a repeat of a key not held and an unbound key give none.
        let none = [
            Event::key(Key::Space, false, false),
            Event::key(Key::Space, true, true),
            Event::key(Key::KeyW, true, false),
        ];
        assert_eq!(feed(&mut actions, &none), NONE);
        assert!(!actions.held(Act::Jump));
        let left = |pressed| Event::MouseButton {
            button: MouseButton::Left,
            pressed,
        };
        let held = [
            Event::key(Key::Space, true, false),
            Event::key(Key::Space, true, true),
            left(true),
        ];
        assert_eq!(feed(&mut actions, &held), [Change::Pressed(Act::Jump)]);
        assert_eq!(
            feed(&mut actions, &[Event::key(Key::Space, false, false)]),
            NONE
        );
        assert!(actions.held(Act::Jump));
        assert_eq!(
            feed(&mut actions, &[left(false)]),
            [Change::Released(Act::Jump)]
        );
    }

    #[test]
    fn controls_are_listed_in_the_order_bound_or_said_by_their_actions_names() {
        let south = Binding::Button(Source::PadButton(PadButton::South));
        let mut actions = bound([
            (Act::Jump, SPACE),
            (Act::Move, Binding::WASD),
            (Act::Jump, south),
        ]);
        actions.describe(Act::Move, "Walks");
        actions.describe(Act::Jump, "Hops");
        actions.describe(Act::Move, "Walks: 1 is 5 units a second");
        actions.describe_control(Control::Scroll, "Zooms");
        actions.describe_control(Control::Motion, "Looks");
        actions.describe_control(Control::Scroll, "Zooms: a line is a tenth closer");
        let Controls {
            bindings,
            described,
            others,
        } = actions.controls();
        assert_eq!(
            bindings,
            [
                ("Jump".to_owned(), SPACE),
                ("Move".to_owned(), Binding::WASD),
                ("Jump".to_owned(), south),
            ]
        );
        let said = |name: &str, does: &str| (name.to_owned(), does.to_owned());
        let described_so = [
            said("Move", "Walks: 1 is 5 units a second"),
            said("Jump", "Hops"),
        ];
        assert_eq!(described, described_so);
        let zooms = "Zooms: a line is a tenth closer".to_owned();
        let others_so = [
            (Control::Scroll, zooms),
            (Control::Motion, "Looks".to_owned()),
        ];
        assert_eq!(others, others_so);
    }

    #[test]
    fn axes_add_up_and_stop_at_one() {
        let mut actions = bound([
            (Act::Walk, WALK),
            (Act::Move, Binding::ARROWS),
            (Act::Move, Binding::WASD),
        ]);
        // One key moves each action bound to it, in binding order.
        let walked = [
            Change::Axis(Act::Walk, 1.0),
            Change::Axis2(Act::Move, Vec2::X),
        ];
        assert_eq!(
            feed(&mut actions, &[Event::key(Key::KeyD, true, false)]),
            walked
        );
        // The other key of the pair cancels it.
        let still = [
            Change::Axis(Act::Walk, 0.0),
            Change::Axis2(Act::Move, Vec2::ZERO),
        ];
        assert_eq!(
            feed(&mut actions, &[Event::key(Key::KeyA, true, false)]),
            still
        );
        assert_eq!(
            feed(&mut actions, &[Event::key(Key::KeyA, false, false)]),
            walked
        );
        // A second binding the same way adds nothing past 1.
        assert_eq!(
            feed(&mut actions, &[Event::key(Key::ArrowRight, true, false)]),
            NONE
        );
        // Diagonal reaches as far as straight.
        let changes = feed(&mut actions, &[Event::key(Key::ArrowUp, true, false)]);
        let [Change::Axis2(Act::Move, along)] = changes[..] else {
            panic!("{changes:?}");
        };
        assert!(
            along.x > 0.0 && along.x == along.y && (along.length() - 1.0).abs() < 1e-6,
            "{along}"
        );
        assert_eq!(
            (actions.axis(Act::Walk), actions.axis2(Act::Move)),
            (1.0, along)
        );
    }

    #[test]
    fn losing_focus_lets_go_of_everything_and_a_key_held_through_it_counts_from_its_next_press() {
        let mut actions = bound([(Act::Jump, SPACE), (Act::Walk, WALK)]);
        let keys = [
            Event::key(Key::Space, true, false),
            Event::key(Key::KeyD, true, false),
        ];
        let held = [Change::Pressed(Act::Jump), Change::Axis(Act::Walk, 1.0)];
        assert_eq!(feed(&mut actions, &keys), held);
        let let_go = [Change::Released(Act::Jump), Change::Axis(Act::Walk, 0.0)];
        assert_eq!(feed(&mut actions, &[Event::Focused(false)]), let_go);
        // Space is still down as focus returns, and its repeats don't hold it.
        let back = [
            Event::Focused(true),
            Event::key(Key::Space, true, true),
            Event::key(Key::Space, false, false),
        ];
        assert_eq!(feed(&mut actions, &back), NONE);
        assert_eq!(feed(&mut actions, &keys), held);
    }

    #[test]
    fn a_source_held_as_it_is_bound_counts_from_its_next_press() {
        let mut actions = bound([(Act::Jump, SPACE), (Act::Walk, WALK)]);
        let press = [Event::key(Key::Space, true, false)];
        let release = [Event::key(Key::Space, false, false)];
        assert_eq!(feed(&mut actions, &press), [Change::Pressed(Act::Jump)]);
        // Move, bound to Space while held for Jump, isn't held until its next press.
        actions.bind(Act::Move, SPACE).expect("bound");
        let walked = feed(&mut actions, &[Event::key(Key::KeyD, true, false)]);
        assert_eq!(walked, [Change::Axis(Act::Walk, 1.0)]);
        assert_eq!(feed(&mut actions, &release), [Change::Released(Act::Jump)]);
        let jump = Change::Pressed(Act::Jump);
        let moved = Change::Pressed(Act::Move);
        assert_eq!(feed(&mut actions, &press), [jump, moved]);

        // Rebinding Jump puts it last and leaves the shared key held for Move.
        actions.unbind(Act::Jump);
        assert!(!actions.held(Act::Jump));
        actions.bind(Act::Jump, SPACE).expect("rebound");
        assert_eq!(
            feed(&mut actions, &[Event::key(Key::KeyD, false, false)]),
            [Change::Axis(Act::Walk, 0.0)]
        );
        assert_eq!(feed(&mut actions, &release), [Change::Released(Act::Move)]);
        assert_eq!(feed(&mut actions, &press), [moved, jump]);
    }

    /// A shared event gives the layer its changes, and queues each for the next tick by the
    /// action's name and the run's player.
    #[test]
    fn a_shared_event_queues_each_change_for_the_next_tick() {
        let mut cx = Context::seeded(0);
        let forward = Binding::Axis {
            negative: Source::Key(Key::KeyS),
            positive: Source::Key(Key::KeyW),
        };
        let mut actions = bound([
            (Act::Jump, SPACE),
            (Act::Move, Binding::WASD),
            (Act::Walk, forward),
        ]);
        let mut changes = Vec::new();
        for event in [
            Event::key(Key::Space, true, false),
            Event::key(Key::KeyD, true, false),
            Event::key(Key::KeyD, false, false),
            Event::key(Key::KeyS, true, false),
            Event::key(Key::Space, false, false),
        ] {
            actions.event_shared(&mut cx, &event, |change| changes.push(change));
        }
        let given = [
            Change::Pressed(Act::Jump),
            Change::Axis2(Act::Move, Vec2::X),
            Change::Axis2(Act::Move, Vec2::ZERO),
            Change::Axis2(Act::Move, Vec2::NEG_Y),
            Change::Axis(Act::Walk, -1.0),
            Change::Released(Act::Jump),
        ];
        assert_eq!(changes, given);
        let input = |action: &str, value| PlayerInput::Action {
            player: 0,
            action: ActionSymbol::intern(action),
            value,
        };
        let queued = [
            input("Jump", Vec2::X),
            input("Move", Vec2::X),
            input("Move", Vec2::ZERO),
            input("Move", Vec2::NEG_Y),
            input("Walk", Vec2::NEG_X),
            input("Jump", Vec2::ZERO),
        ];
        assert_eq!(cx.player.queued, queued);
        // A plain event shares nothing.
        let mut released = Vec::new();
        let up = Event::key(Key::KeyS, false, false);
        actions.event(&mut cx, &up, |change| released.push(change));
        assert_eq!(
            released,
            [
                Change::Axis2(Act::Move, Vec2::ZERO),
                Change::Axis(Act::Walk, 0.0)
            ]
        );
        assert_eq!(cx.player.queued, queued);
    }

    #[test]
    fn an_oversized_debug_name_leaves_no_binding() {
        let mut actions = Actions::default();
        let long = "A".repeat(4097);
        let error = actions.bind(long.as_str(), SPACE).unwrap_err();
        assert_eq!(error.code(), "reflect.out_of_range");
        assert!(actions.actions.is_empty());
        assert!(actions.bindings.is_empty());
    }

    #[test]
    fn unbinding_releases_a_shared_action_once() {
        let mut cx = Context::seeded(0);
        let mut actions = bound([(Act::Jump, SPACE)]);
        actions.event_shared(&mut cx, &Event::key(Key::Space, true, false), |_| {});
        actions.unbind(Act::Jump);
        cx.player.queued.clear();
        for _ in 0..2 {
            actions.event_shared(&mut cx, &Event::key(Key::Space, false, false), |_| panic!());
        }
        assert_eq!(
            cx.player.queued,
            [PlayerInput::Action {
                player: 0,
                action: ActionSymbol::intern("Jump"),
                value: Vec2::ZERO,
            }]
        );
    }

    fn stick(pad: usize, value: Vec2) -> Event<'static> {
        Event::PadStick {
            pad: Pad(pad),
            stick: Stick::Left,
            value,
        }
    }

    fn trigger(trigger: Trigger, value: f32) -> Event<'static> {
        Event::PadTrigger {
            pad: Pad(0),
            trigger,
            value,
        }
    }

    fn south(pad: usize, pressed: bool) -> Event<'static> {
        Event::PadButton {
            pad: Pad(pad),
            button: PadButton::South,
            pressed,
        }
    }

    #[test]
    fn a_stick_and_a_trigger_go_as_far_as_they_go_adding_up_with_keys_and_every_pad() {
        let triggers = Binding::Axis {
            negative: Source::PadTrigger(Trigger::Left),
            positive: Source::PadTrigger(Trigger::Right),
        };
        let mut actions = bound([
            (Act::Move, Binding::ARROWS),
            (Act::Move, Binding::stick(Stick::Left)),
            (Act::Walk, triggers),
        ]);
        let moved = |at| [Change::Axis2(Act::Move, at)];
        let half = Vec2::new(0.5, 0.0);
        assert_eq!(feed(&mut actions, &[stick(0, half)]), moved(half));
        // An arrow the same way reaches 1; another pad's stick adds too.
        assert_eq!(
            feed(&mut actions, &[Event::key(Key::ArrowRight, true, false)]),
            moved(Vec2::X)
        );
        let back = [
            Event::key(Key::ArrowRight, false, false),
            stick(1, Vec2::new(0.25, 0.0)),
        ];
        let changes = feed(&mut actions, &back);
        assert_eq!(changes, [moved(half)[0], moved(Vec2::new(0.75, 0.0))[0]]);
        let along = Vec2::new(-0.25, 0.5);
        let rest = [stick(1, Vec2::ZERO), stick(0, along)];
        assert_eq!(feed(&mut actions, &rest), [moved(half)[0], moved(along)[0]]);
        assert_eq!(
            feed(&mut actions, &[stick(0, Vec2::ZERO)]),
            moved(Vec2::ZERO)
        );
        let walked = [
            trigger(Trigger::Right, 0.5),
            trigger(Trigger::Left, 0.5),
            trigger(Trigger::Right, 0.0),
        ];
        let walked_so = [
            Change::Axis(Act::Walk, 0.5),
            Change::Axis(Act::Walk, 0.0),
            Change::Axis(Act::Walk, -0.5),
        ];
        assert_eq!(feed(&mut actions, &walked), walked_so);
    }

    #[test]
    fn a_button_held_on_two_pads_is_held_until_both_let_go() {
        let jump = Binding::Button(Source::PadButton(PadButton::South));
        let mut actions = bound([(Act::Jump, jump)]);
        assert_eq!(
            feed(&mut actions, &[south(0, true)]),
            [Change::Pressed(Act::Jump)]
        );
        assert_eq!(feed(&mut actions, &[south(1, true), south(0, false)]), NONE);
        // A release from a pad that already let go, or never pressed, changes nothing.
        assert_eq!(
            feed(&mut actions, &[south(0, false), south(2, false)]),
            NONE
        );
        assert_eq!(
            feed(&mut actions, &[south(1, false)]),
            [Change::Released(Act::Jump)]
        );
    }

    #[test]
    fn a_stick_away_from_rest_as_it_is_bound_counts_once_it_has_rested() {
        let right = Binding::Axis {
            negative: Source::PadStick(Stick::Left, Direction::Left),
            positive: Source::PadStick(Stick::Left, Direction::Right),
        };
        let mut actions = bound([(Act::Walk, right)]);
        let half = Vec2::new(0.5, 0.0);
        assert_eq!(
            feed(&mut actions, &[stick(0, half)]),
            [Change::Axis(Act::Walk, 0.5)]
        );
        actions
            .bind(Act::Move, Binding::stick(Stick::Left))
            .expect("bound");
        // Move doesn't see the stick until it has been back at rest.
        let further = feed(&mut actions, &[stick(0, Vec2::new(0.75, 0.0))]);
        assert_eq!(further, [Change::Axis(Act::Walk, 0.75)]);
        let changes = feed(&mut actions, &[stick(0, Vec2::ZERO), stick(0, half)]);
        let both = [
            Change::Axis(Act::Walk, 0.0),
            Change::Axis(Act::Walk, 0.5),
            Change::Axis2(Act::Move, half),
        ];
        assert_eq!(changes, both);
    }

    #[test]
    fn a_binding_of_another_kind_or_of_an_axis_to_one_source_is_refused_binding_nothing() {
        let mut actions = Actions::default();
        // A batch keeps earlier bindings and stops at the first refusal.
        let batch = [
            (Act::Jump, SPACE),
            (Act::Jump, WALK),
            (Act::Move, Binding::WASD),
        ];
        let refused = actions.bind_all(batch).expect_err("Jump is a button");
        assert_eq!(refused.code(), "action.bad_binding", "{refused}");
        let kept = [("Jump".to_owned(), SPACE)];
        assert_eq!(actions.controls().bindings, kept);
        let [space, a, d, w] = [Key::Space, Key::KeyA, Key::KeyD, Key::KeyW].map(Source::Key);
        for (action, binding) in [
            (
                Act::Walk,
                Binding::Axis {
                    negative: space,
                    positive: space,
                },
            ),
            (
                Act::Move,
                Binding::Axis2 {
                    x: [a, d],
                    y: [w, w],
                },
            ),
            // Sticks and triggers go part of the way.
            (
                Act::Walk,
                Binding::Button(Source::PadStick(Stick::Left, Direction::Up)),
            ),
            (
                Act::Move,
                Binding::Button(Source::PadTrigger(Trigger::Left)),
            ),
        ] {
            let refused = actions.bind(action, binding).expect_err("refused");
            assert_eq!(refused.code(), "action.bad_binding", "{refused}");
            assert_eq!(actions.controls().bindings, kept, "{binding:?}");
        }
        // Jump is still Space's button; the others may be any kind.
        let held = [
            Event::key(Key::KeyA, true, false),
            Event::key(Key::KeyD, true, false),
            Event::key(Key::Space, true, false),
        ];
        assert_eq!(feed(&mut actions, &held), [Change::Pressed(Act::Jump)]);
        for action in [Act::Walk, Act::Move] {
            actions.bind(action, Binding::Button(w)).expect("bound");
        }
    }

    /// An action bound to the pointer takes each point the engine sends, the one it was included.
    /// Losing focus leaves it, and no other kind may bind it.
    #[test]
    fn a_pointer_s_action_takes_each_point_and_keeps_it() {
        let mut actions = bound([(Act::Move, Binding::Pointer), (Act::Jump, SPACE)]);
        let at = Vec2::new(3.5, -4.5);
        let pointed = [Event::Pointed { at }, Event::Pointed { at }];
        let point = Change::Point(Act::Move, at);
        assert_eq!(feed(&mut actions, &pointed), [point, point]);
        assert_eq!(actions.axis2(Act::Move), at);
        let lost = [Event::Focused(false), Event::key(Key::Space, true, false)];
        assert_eq!(feed(&mut actions, &lost), [Change::Pressed(Act::Jump)]);
        assert_eq!(actions.axis2(Act::Move), at, "kept");
        let refused = actions.bind(Act::Move, SPACE).expect_err("a point");
        assert_eq!(refused.code(), "action.bad_binding", "{refused}");
        let refused = actions
            .bind(Act::Jump, Binding::Pointer)
            .expect_err("a button");
        assert_eq!(refused.code(), "action.bad_binding", "{refused}");
        assert!(format!("{refused}").contains("a point"), "{refused}");
        assert_eq!(Binding::Pointer.sources().count(), 0);
    }
}
