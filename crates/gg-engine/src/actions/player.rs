//! The player's own bindings, which lie over the game's: what a controls screen lists and changes.
//!
//! - A binding of the player's replaces one source the game bound an action to, by the action's
//!   name. So it holds as the game reorders or adds bindings.
//! - They're the run's own. A tick sees only actions' values, so recordings, peers and the world
//!   know nothing of them.
//! - They're kept in [`KEPT`], read as a windowed run starts and written at each change.
//! - The layers' [`Actions`](super::Actions) follow them as events come
//!   ([`Actions::event`](super::Actions::event) and
//!   [`event_shared`](super::Actions::event_shared)).

use gg_core::{Error, Result};
use ron::extensions::Extensions;
use serde::{Deserialize, Serialize};
use tracing::warn;

use super::file::ListedSource;
use super::label::words;
use super::{Binding, Controls, Direction, Slots, Source};
use crate::codes;
use crate::{Context, Key, PadButton, Trigger};

/// The file that keeps the player's bindings for later runs, in the app's state
/// ([`Context::save_state`]).
///
/// It holds a RON list, an entry for each source of the game's that the player changed, its sources
/// written as [`ActionFile`](super::ActionFile) reads them:
/// `(action: "Jump", was: key("Space"), now: key("KeyJ"))`. `now` is `None` where the player gave
/// the source to another action.
const KEPT: &str = "bindings.ron";

/// The most bytes of [`KEPT`] that are read.
const MOST: usize = 1 << 20;

/// An action as a controls screen lists it, from [`Context::bound_actions`].
#[derive(Debug, Clone, PartialEq)]
pub struct BoundAction {
    /// The action's name, as `Debug` writes it. [`Context::rebind`] takes it.
    pub name: String,
    /// The name as words: `AimStick` is `Aim Stick`.
    pub label: String,
    /// What it does, if the game says ([`Actions::describe`](super::Actions::describe)).
    pub does: Option<String>,
    /// Its sources, in the order the game bound them. `rebind` counts them from 0.
    pub slots: Vec<BoundSlot>,
}

/// A source bound to an action, from [`BoundAction::slots`].
///
/// A button has a slot for each of its bindings. An axis has two for each of its bindings, and a
/// pair of axes four.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BoundSlot {
    /// Which way the source takes the action.
    pub way: SlotWay,
    /// What's bound now. `None` once the player has given its source to another action.
    pub source: Option<Source>,
    /// Whether it's a gamepad's, and takes only a gamepad's sources. The others take keys and
    /// mouse buttons.
    pub pad: bool,
    /// Whether it can't be rebound: a stick's, and those the game bound to Escape, the key below
    /// it or a pad's Start.
    pub fixed: bool,
    /// What the game bound, which names the slot among the player's bindings.
    made: Source,
    /// Whether it's a button's, which reads a trigger's press and not its travel.
    button: bool,
}

impl BoundSlot {
    /// Whether the player changed what the game bound.
    pub(crate) fn changed(&self) -> bool {
        self.source != Some(self.made)
    }
}

/// Which way a slot's source takes its action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SlotWay {
    /// Holds a button.
    Press,
    /// Takes an axis toward -1 or 1, where its sources don't say which way that is.
    Negative,
    Positive,
    /// Takes a pair of axes this way, or an axis whose sources go left and right, or down and up.
    Left,
    Right,
    Down,
    Up,
}

impl SlotWay {
    /// What a controls screen writes after the action's label: `Left`, `+`, or nothing for a
    /// button.
    pub fn label(self) -> &'static str {
        match self {
            Self::Press => "",
            Self::Negative => "-",
            Self::Positive => "+",
            Self::Left => "Left",
            Self::Right => "Right",
            Self::Down => "Down",
            Self::Up => "Up",
        }
    }
}

/// A slot that lost its source to another, from [`Context::rebind`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Taken {
    /// The action's [`name`](BoundAction::name).
    pub name: String,
    /// The action's [`label`](BoundAction::label).
    pub label: String,
    /// Its slot's place in [`BoundAction::slots`].
    pub slot: usize,
}

/// The player's own bindings, and the layers' actions as a controls screen lists them.
#[derive(Debug, Default)]
pub(crate) struct PlayerBindings {
    own: Vec<Own>,
    /// Slots cleared to `None` when another slot took their source in this run, kept in memory so
    /// resetting the taking slot restores them if they are still empty and the source is free.
    displaced: Vec<Displaced>,
    /// Counts the changes, so actions know when to look again.
    revision: u32,
    /// The layers' actions, with the player's bindings over the game's.
    bound: Vec<BoundAction>,
    /// Whether a layer's actions changed since they were listed.
    stale: bool,
    /// Counts the listings.
    listed: u32,
}

/// A slot cleared to `None` when `(by_action, by_was)` took `source` from `(lost_action, lost_was)`.
#[derive(Debug, Clone, PartialEq)]
struct Displaced {
    by_action: String,
    by_was: Source,
    lost_action: String,
    lost_was: Source,
    source: Source,
}

/// A source the player changed: where the game bound `action` to `was`, the player has `now`.
#[derive(Debug, Clone, PartialEq)]
struct Own {
    action: String,
    was: Source,
    now: Option<Source>,
}

/// An [`Own`] as [`KEPT`] holds it.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Kept {
    action: String,
    was: ListedSource,
    now: Option<ListedSource>,
}

impl PlayerBindings {
    pub(crate) fn revision(&self) -> u32 {
        self.revision
    }

    /// The layers' actions, as last listed.
    pub(crate) fn bound(&self) -> &[BoundAction] {
        &self.bound
    }

    /// A number that moves whenever a prompt may write something else: as the actions are listed or
    /// bound again, or a key's label is learned.
    pub(crate) fn prompts(&self) -> u64 {
        u64::from(self.revision) + u64::from(self.listed) + super::label::learned()
    }

    /// Has the layers' actions listed again, because a layer's changed.
    pub(super) fn relist(&mut self) {
        self.stale = true;
    }

    /// Whether the layers' actions are to be [listed](Self::list) again.
    pub(crate) fn stale(&self) -> bool {
        self.stale
    }

    /// `binding`'s sources as the player has them, for the action named `action`.
    pub(crate) fn slots(&self, action: &str, binding: Binding) -> Slots {
        let mut slots = binding.slots();
        if self.own.iter().all(|own| own.action != action) {
            return slots;
        }
        let button = matches!(binding, Binding::Button(_));
        for slot in &mut slots {
            if let Some(made) = *slot {
                *slot = self.now(action, made, button);
            }
        }
        slots
    }

    /// What the player has where the game bound `action` to `made`. A binding that can't go there
    /// leaves the game's.
    fn now(&self, action: &str, made: Source, button: bool) -> Option<Source> {
        let own = (self.own.iter()).find(|own| own.action == action && own.was == made);
        match own.map(|own| own.now) {
            Some(now) => now.map(|now| fits(made, button, now).unwrap_or(made)),
            None => Some(made),
        }
    }

    /// Lists the layers' actions, given from the top layer down.
    ///
    /// Where two layers have an action of one name, the upper's is listed. The player's bindings
    /// of that name lie over both.
    pub(crate) fn list(&mut self, layers: Vec<(&'static str, Controls)>) {
        self.stale = false;
        self.listed += 1;
        let mut bound: Vec<BoundAction> = Vec::new();
        for (_, controls) in layers {
            let above = bound.len();
            for (name, binding) in controls.bindings {
                // No player rebinds the pointer.
                if binding == Binding::Pointer || bound[..above].iter().any(|a| a.name == name) {
                    continue;
                }
                let slots = self.slots_of(&name, binding);
                match bound.iter_mut().find(|action| action.name == name) {
                    Some(action) => action.slots.extend(slots),
                    None => bound.push(BoundAction {
                        label: words(&name),
                        does: (controls.described.iter())
                            .find(|(described, _)| *described == name)
                            .map(|(_, does)| does.clone()),
                        name,
                        slots,
                    }),
                }
            }
        }
        self.bound = bound;
    }

    pub(crate) fn slots_of(&self, action: &str, binding: Binding) -> Vec<BoundSlot> {
        let button = matches!(binding, Binding::Button(_));
        (binding.sources().zip(ways(binding)))
            .map(|(made, way)| BoundSlot {
                way,
                source: self.now(action, made, button),
                pad: made.on_pad(),
                fixed: fixed(made),
                made,
                button,
            })
            .collect()
    }

    /// Warns of each binding kept for an action, or for a source of one, that the game doesn't
    /// have. It stays kept, in case a later build of the game has it again.
    pub(crate) fn warn_unknown(&self) {
        for own in &self.own {
            let action = (self.bound.iter()).find(|action| action.name == own.action);
            let bound = action.map(|action| action.slots.iter().any(|slot| slot.made == own.was));
            let why = match bound {
                Some(true) => continue,
                Some(false) => format!("the game doesn't bind it to {:?}", own.was),
                None => "the game has no such action".to_owned(),
            };
            warn!(
                code = codes::ACTION_KEPT_BINDING.as_str(),
                action = own.action,
                "Skipped the player's binding of {} kept in {KEPT}: {why}",
                own.action
            );
        }
    }

    /// Binds slot `slot` of `name` to `source`, as [`Context::rebind`] says, keeping nothing.
    fn rebind(&mut self, name: &str, slot: usize, source: Source) -> Result<Vec<Taken>> {
        self.assign(name, slot, Some(source))
    }

    /// A reset restores the exact source, including a digital trigger on an axis.
    fn assign(&mut self, name: &str, slot: usize, given: Option<Source>) -> Result<Vec<Taken>> {
        let missing = |why: String| Err(Error::new(codes::ACTION_NO_SLOT, why));
        let Some(at) = self.bound.iter().position(|action| action.name == name) else {
            return missing(format!("no layer binds an action `{name}`"));
        };
        let action = &self.bound[at];
        let Some(&target) = action.slots.get(slot) else {
            let have = action.slots.len();
            return missing(format!(
                "`{name}` has {have} slots, so none numbered {slot}"
            ));
        };
        let source = given.unwrap_or(target.made);
        let refused = |why: String| {
            let message = format!("slot {slot} of `{name}` can't be bound to {source:?}: {why}");
            Error::new(codes::ACTION_CANT_BIND, message)
        };
        if target.fixed {
            return Err(refused(format!("it stays {:?}", target.made)));
        }
        let source = match given {
            Some(source) => fits(target.made, target.button, source).map_err(refused)?,
            None => target.made,
        };
        if target.source == Some(source) {
            return Ok(Vec::new());
        }
        let mut taken = Vec::new();
        let mut cleared = Vec::new();
        for (other, action) in self.bound.iter().enumerate() {
            for (index, held) in action.slots.iter().enumerate() {
                let has = held.source.map(control) == Some(control(source));
                // The game binds both to one source, so they act apart, as in its menu and in play.
                let shared = control(held.made) == control(target.made);
                if has && !shared && (other, index) != (at, slot) {
                    taken.push(Taken {
                        name: action.name.clone(),
                        label: action.label.clone(),
                        slot: index,
                    });
                    cleared.push((
                        action.name.clone(),
                        held.made,
                        held.source.expect("matched `has`"),
                    ));
                }
            }
        }
        let made = target.made;
        self.displaced.retain(|entry| {
            !(entry.lost_action == name && entry.lost_was == made)
                && !(entry.by_action == name && entry.by_was == made)
        });
        for (lost_action, lost_was, lost_source) in cleared {
            self.set(&lost_action, lost_was, None);
            self.displaced.push(Displaced {
                by_action: name.to_owned(),
                by_was: made,
                lost_action,
                lost_was,
                source: lost_source,
            });
        }
        self.set(name, made, Some(source));
        self.changed();
        Ok(taken)
    }

    /// Resets slot `slot` of `name` to what the game bound there, restoring any slots cleared by
    /// this slot in this run that are still unbound and whose displaced source is now free.
    fn reset_binding(&mut self, name: &str, slot: usize) -> Result<Vec<Taken>> {
        let action = (self.bound.iter()).find(|bound| bound.name == name);
        let Some(&target) = action.and_then(|action| action.slots.get(slot)) else {
            let message = format!("no layer binds a slot {slot} of `{name}`");
            return Err(Error::new(codes::ACTION_NO_SLOT, message));
        };
        let made = target.made;
        if target.fixed {
            let message =
                format!("slot {slot} of `{name}` can't be bound to {made:?}: it stays {made:?}");
            return Err(Error::new(codes::ACTION_CANT_BIND, message));
        }
        let restore: Vec<Displaced> = self
            .displaced
            .extract_if(.., |entry| entry.by_action == name && entry.by_was == made)
            .collect();
        let taken = self.assign(name, slot, None)?;
        // Evaluate eligibility against `self.bound` before mutating so slots that shared one
        // displaced control restore together while never colliding with a currently occupied one.
        let eligible: Vec<Displaced> = restore
            .into_iter()
            .filter(|entry| {
                let still_empty = self.bound.iter().any(|action| {
                    action.name == entry.lost_action
                        && action
                            .slots
                            .iter()
                            .any(|bound| bound.made == entry.lost_was && bound.source.is_none())
                });
                let occupied = self.bound.iter().any(|action| {
                    action
                        .slots
                        .iter()
                        .any(|bound| bound.source.map(control) == Some(control(entry.source)))
                });
                still_empty && !occupied
            })
            .collect();
        if !eligible.is_empty() {
            for entry in eligible {
                self.set(&entry.lost_action, entry.lost_was, Some(entry.source));
            }
            self.changed();
        }
        Ok(taken)
    }

    /// Has `now` where the game bound `action` to `was`. The game's own source is no change.
    fn set(&mut self, action: &str, was: Source, now: Option<Source>) {
        self.own
            .retain(|own| own.action != action || own.was != was);
        if now != Some(was) {
            self.own.push(Own {
                action: action.to_owned(),
                was,
                now,
            });
        }
    }

    /// Takes the player's bindings as changed, in the list too.
    fn changed(&mut self) {
        self.revision += 1;
        let mut bound = std::mem::take(&mut self.bound);
        for action in &mut bound {
            for slot in &mut action.slots {
                slot.source = self.now(&action.name, slot.made, slot.button);
            }
        }
        self.bound = bound;
    }

    /// The bindings as [`KEPT`] holds them.
    fn text(&self) -> String {
        let kept: Vec<Kept> = (self.own.iter())
            .map(|own| Kept {
                action: own.action.clone(),
                was: own.was.into(),
                now: own.now.map(ListedSource::from),
            })
            .collect();
        let pretty = ron::ser::PrettyConfig::new().depth_limit(1).new_line("\n");
        options()
            .to_string_pretty(&kept, pretty)
            .expect("bindings write as RON")
    }

    /// Takes the bindings `kept`, skipping with a warning each that can't be.
    fn take(&mut self, kept: Vec<Kept>) {
        for Kept { action, was, now } in kept {
            let read = was.source().and_then(|was| {
                if fixed(was) {
                    return Err(format!("{was:?} can't be rebound"));
                }
                let now = now.map(|now| now.source()).transpose()?;
                // Whether the slot is a button's, which settles how a trigger binds, isn't known
                // yet. It refuses nothing.
                now.map_or(Ok(was), |now| fits(was, false, now))?;
                Ok((was, now))
            });
            match read {
                Ok((was, now)) => self.set(&action, was, now),
                Err(why) => warn!(
                    code = codes::ACTION_KEPT_BINDING.as_str(),
                    action, "Skipped the player's binding of {action} kept in {KEPT}: {why}"
                ),
            }
        }
        self.changed();
    }
}

/// How [`KEPT`] is written and read: an `Option`'s value without `Some`, as actions files are.
fn options() -> ron::Options {
    ron::Options::default().with_default_extension(Extensions::IMPLICIT_SOME)
}

/// Whether `source` can't be bound: Escape and a pad's Start, which open menus, and the key below
/// Escape, which opens the debug overlays' bar.
fn reserved(source: Source) -> bool {
    matches!(
        source,
        Source::Key(Key::Escape | Key::Backquote) | Source::PadButton(PadButton::Start)
    )
}

/// Whether what the game bound to `made` stays so.
fn fixed(made: Source) -> bool {
    matches!(made, Source::PadStick(..)) || reserved(made)
}

/// The physical control `source` reads: a trigger's press and its travel are one.
fn control(source: Source) -> Source {
    match source {
        Source::PadTrigger(Trigger::Left) => Source::PadButton(PadButton::LeftTrigger),
        Source::PadTrigger(Trigger::Right) => Source::PadButton(PadButton::RightTrigger),
        source => source,
    }
}

/// `source` as it binds in a slot the game bound to `made`, a `button`'s or an axis's, or why it
/// can't.
///
/// A trigger binds by its press in a button's slot, and by its travel in an axis's.
fn fits(made: Source, button: bool, source: Source) -> std::result::Result<Source, String> {
    if reserved(source) {
        return Err("the engine keeps it for menus and the debug overlays".to_owned());
    }
    if matches!(source, Source::PadStick(..)) {
        return Err("a stick's way can't be rebound".to_owned());
    }
    if made.on_pad() != source.on_pad() {
        let takes = match made.on_pad() {
            true => "the slot is a gamepad's, which takes a gamepad's buttons and triggers",
            false => "the slot takes keys and mouse buttons",
        };
        return Err(takes.to_owned());
    }
    Ok(match source {
        Source::PadButton(PadButton::LeftTrigger) if !button => Source::PadTrigger(Trigger::Left),
        Source::PadButton(PadButton::RightTrigger) if !button => Source::PadTrigger(Trigger::Right),
        Source::PadTrigger(_) if button => control(source),
        source => source,
    })
}

/// Which way each of `binding`'s sources takes its action.
fn ways(binding: Binding) -> [SlotWay; 4] {
    use SlotWay::{Down, Left, Negative, Positive, Press, Right, Up};
    match binding {
        Binding::Button(_) | Binding::Pointer => [Press; 4],
        Binding::Axis { positive, .. } => match positive {
            Source::Key(Key::KeyD | Key::ArrowRight)
            | Source::PadButton(PadButton::DPadRight)
            | Source::PadStick(_, Direction::Right) => [Left, Right, Left, Right],
            Source::Key(Key::KeyW | Key::ArrowUp)
            | Source::PadButton(PadButton::DPadUp)
            | Source::PadStick(_, Direction::Up) => [Down, Up, Down, Up],
            _ => [Negative, Positive, Negative, Positive],
        },
        Binding::Axis2 { .. } => [Left, Right, Down, Up],
    }
}

impl Context {
    /// The layers' actions and what each is bound to now, for a controls screen: from the top layer
    /// down, each layer's in the order it bound them.
    ///
    /// They're the actions the layers list ([`Layer::actions`](crate::Layer::actions)), with the
    /// player's own bindings over the game's. A layer that binds actions as the run goes has them
    /// here from the frame after its next event. [`Source::label`] gives what to write for each.
    pub fn bound_actions(&self) -> &[BoundAction] {
        &self.player.bindings.bound
    }

    /// Binds slot `slot` of action `name` to `source` for this player, and keeps it for later runs.
    ///
    /// `slot` counts the action's [slots](BoundAction::slots). Every layer's actions of that name
    /// follow, unless fed through [`Actions::event_as_made`](super::Actions::event_as_made).
    ///
    /// - A source another slot has is taken from it, and that slot has none until it's bound again.
    ///   The slots that lost it are returned, for a screen to say so. Two slots the game bound to
    ///   one source may share another, because they act apart, as in a menu and in play.
    /// - A trigger binds by its travel to an axis and by its press to a button, whichever of the
    ///   two `source` names.
    /// - A layer that handles the press it binds keeps that press from the layers below. Otherwise
    ///   the press acts at once.
    /// - If the file can't be written, it warns `engine.state`, and the binding holds for the run.
    ///
    /// # Errors
    ///
    /// Nothing changes, and it fails with:
    ///
    /// - `action.no_slot` if no layer lists an action `name`, or it has no such slot.
    /// - `action.cant_bind` if `source` can't be bound there:
    ///   - the slot is [fixed](BoundSlot::fixed);
    ///   - `source` is Escape, the key below it, a pad's Start, or a stick's way;
    ///   - `source` is a gamepad's and the slot isn't, or the reverse.
    pub fn rebind(&mut self, name: &str, slot: usize, source: Source) -> Result<Vec<Taken>> {
        let before = self.player.bindings.revision;
        let taken = self.player.bindings.rebind(name, slot, source)?;
        if self.player.bindings.revision != before {
            self.keep_bindings();
        }
        Ok(taken)
    }

    /// Binds slot `slot` of action `name` to what the game bound there, like
    /// [`rebind`](Self::rebind): a slot that has it now loses it, and any slot this slot cleared
    /// in this run gets its binding back if it is still empty and that source is now free.
    pub(crate) fn reset_binding(&mut self, name: &str, slot: usize) -> Result<Vec<Taken>> {
        let before = self.player.bindings.revision;
        let taken = self.player.bindings.reset_binding(name, slot)?;
        if self.player.bindings.revision != before {
            self.keep_bindings();
        }
        Ok(taken)
    }

    /// Goes back to the game's own bindings, and keeps none of the player's.
    pub fn reset_bindings(&mut self) {
        self.player.bindings.displaced.clear();
        if self.player.bindings.own.is_empty() {
            return;
        }
        self.player.bindings.own.clear();
        self.player.bindings.changed();
        self.keep_bindings();
    }

    fn keep_bindings(&self) {
        self.keep_text(KEPT, self.player.bindings.text());
    }

    /// Takes the bindings the player kept in earlier runs, as a run starts.
    ///
    /// If they can't be read, it warns `engine.state`, and the game's hold.
    pub(crate) fn read_bindings(&mut self) {
        let named = ["the player's bindings", "the game's bindings hold"];
        let kept = self.kept(KEPT, named, Some("Your controls"), |text| {
            match text.len() {
                ..=MOST => options().from_str(text).map_err(|error| error.to_string()),
                _ => Err("it's over 1 MiB".to_owned()),
            }
        });
        if let Some(kept) = kept {
            self.player.bindings.take(kept);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::ops::ControlFlow;
    use std::path::Path;
    use std::rc::Rc;

    use gg_core::math::Vec2;

    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::layer::Stack;
    use crate::{Actions, Change, Event, Layer, Stick};

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Act {
        Move,
        Jump,
        Dash,
        Menu,
        /// The menu's own, sharing Jump's keys.
        Choose,
        Throttle,
    }

    const SPACE: Source = Source::Key(Key::Space);
    const SHIFT: Source = Source::Key(Key::ShiftLeft);
    const J: Source = Source::Key(Key::KeyJ);
    const D: Source = Source::Key(Key::KeyD);
    const ENTER: Source = Source::Key(Key::Enter);
    const SOUTH: Source = Source::PadButton(PadButton::South);
    const EAST: Source = Source::PadButton(PadButton::East);
    const START: Source = Source::PadButton(PadButton::Start);

    fn actions() -> Actions<Act> {
        let mut actions = Actions::default();
        let button = Binding::Button;
        let bound = actions.bind_all([
            (Act::Move, Binding::WASD),
            (Act::Move, Binding::stick(Stick::Left)),
            (Act::Jump, button(SPACE)),
            (Act::Jump, button(SOUTH)),
            (Act::Dash, button(SHIFT)),
            (Act::Dash, button(EAST)),
            (Act::Menu, button(Source::Key(Key::Escape))),
            (Act::Menu, button(START)),
            (Act::Choose, button(SPACE)),
            (Act::Choose, button(ENTER)),
            (
                Act::Throttle,
                Binding::Axis {
                    negative: Source::PadTrigger(Trigger::Left),
                    positive: Source::PadTrigger(Trigger::Right),
                },
            ),
        ]);
        bound.expect("bound");
        actions.describe(Act::Jump, "Jumps");
        actions
    }

    type Changes = Rc<RefCell<Vec<Change<Act>>>>;

    /// A game's layer, which feeds its actions and keeps what they gave.
    struct Game {
        actions: Actions<Act>,
        changes: Changes,
    }

    impl Layer for Game {
        fn actions(&self) -> Controls {
            self.actions.controls()
        }

        fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
            let changes = &self.changes;
            (self.actions).event_shared(cx, event, |change| changes.borrow_mut().push(change));
            ControlFlow::Continue(())
        }
    }

    /// A run of the game that keeps its state in `dir`, its layers attached.
    fn run(dir: &Path) -> (Stack, Context, Changes) {
        let mut cx = Context::seeded(1);
        cx.keep_state_in(dir.to_owned());
        cx.read_bindings();
        let changes = Changes::default();
        let mut stack = Stack::default();
        stack.push_layer(Game {
            actions: actions(),
            changes: changes.clone(),
        });
        stack.attach(&mut cx).expect("attached");
        (stack, cx, changes)
    }

    fn slot(cx: &Context, name: &str, slot: usize) -> Option<Source> {
        let action = cx.bound_actions().iter().find(|a| a.name == name);
        action.expect("listed").slots[slot].source
    }

    fn event(source: Source, pressed: bool) -> Event<'static> {
        match source {
            Source::Key(key) => Event::key(key, pressed, false),
            Source::PadButton(button) => Event::PadButton {
                pad: crate::Pad(0),
                button,
                pressed,
            },
            source => panic!("no event for {source:?}"),
        }
    }

    /// What a press and a release of `source` did.
    fn tap(stack: &mut Stack, cx: &mut Context, changes: &Changes, source: Source) -> Vec<Act> {
        changes.borrow_mut().clear();
        for pressed in [true, false] {
            let _ = stack.event(cx, &event(source, pressed));
        }
        let changes = changes.borrow();
        let pressed = changes.iter().filter_map(|change| match change {
            Change::Pressed(action) => Some(*action),
            _ => None,
        });
        pressed.collect()
    }

    #[test]
    fn the_layers_actions_are_listed_with_their_slots() {
        let scratch = Scratch::new("bindings-listed");
        let (_, cx, _) = run(&scratch.0);
        let names = cx.bound_actions().iter().map(|action| &*action.name);
        let names: Vec<&str> = names.collect();
        assert_eq!(
            names,
            ["Move", "Jump", "Dash", "Menu", "Choose", "Throttle"]
        );
        let walk = &cx.bound_actions()[0];
        let ways: Vec<&str> = walk.slots.iter().map(|slot| slot.way.label()).collect();
        let four = ["Left", "Right", "Down", "Up"];
        assert_eq!(ways, [four, four].concat());
        let fixed: Vec<bool> = walk.slots.iter().map(|slot| slot.fixed).collect();
        assert_eq!(fixed, [[false; 4], [true; 4]].concat(), "a stick's are");
        let jump = &cx.bound_actions()[1];
        assert_eq!(
            (&*jump.label, jump.does.as_deref()),
            ("Jump", Some("Jumps"))
        );
        assert_eq!(jump.slots[0].source, Some(SPACE));
        let pads: Vec<bool> = jump.slots.iter().map(|slot| slot.pad).collect();
        assert_eq!(pads, [false, true]);
        assert!(cx.bound_actions()[3].slots.iter().all(|slot| slot.fixed));
        let throttle = &cx.bound_actions()[5].slots;
        let ways = [throttle[0].way, throttle[1].way];
        assert_eq!(ways, [SlotWay::Negative, SlotWay::Positive]);
    }

    /// Rebinding changes which key acts with no code in the game, and a new run has it too. Going
    /// back to the game's bindings lasts as well.
    #[test]
    fn rebinding_changes_which_key_acts_in_this_run_and_later_ones() {
        let scratch = Scratch::new("bindings-kept");
        let (mut stack, mut cx, changes) = run(&scratch.0);
        assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), [Act::Dash]);
        assert_eq!(cx.rebind("Dash", 0, J).expect("bound"), []);
        assert_eq!(slot(&cx, "Dash", 0), Some(J));
        assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), []);
        assert_eq!(tap(&mut stack, &mut cx, &changes, J), [Act::Dash]);
        assert_eq!(tap(&mut stack, &mut cx, &changes, EAST), [Act::Dash]);

        let (mut stack, mut cx, changes) = run(&scratch.0);
        assert_eq!(slot(&cx, "Dash", 0), Some(J));
        assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), []);
        assert_eq!(tap(&mut stack, &mut cx, &changes, J), [Act::Dash]);
        cx.reset_bindings();
        assert_eq!(slot(&cx, "Dash", 0), Some(SHIFT));
        assert_eq!(tap(&mut stack, &mut cx, &changes, J), []);
        assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), [Act::Dash]);

        let (_, cx, _) = run(&scratch.0);
        assert_eq!(slot(&cx, "Dash", 0), Some(SHIFT));
    }

    /// Binding a source another action has takes it from that action, and says so. Binding the
    /// other again, to what it had, leaves the first with none.
    #[test]
    fn a_source_is_taken_from_the_action_that_has_it() {
        let scratch = Scratch::new("bindings-taken");
        let (mut stack, mut cx, changes) = run(&scratch.0);
        let taken = |name: &str, slot| Taken {
            name: name.to_owned(),
            label: name.to_owned(),
            slot,
        };
        let lost = cx.rebind("Jump", 0, SHIFT).expect("bound");
        assert_eq!(lost, [taken("Dash", 0)]);
        assert_eq!(slot(&cx, "Dash", 0), None);
        assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), [Act::Jump]);
        // A way of a pair of axes, taken: the others still go.
        let lost = cx.rebind("Dash", 0, D).expect("bound");
        assert_eq!(lost, [taken("Move", 1)]);
        changes.borrow_mut().clear();
        let _ = stack.event(&mut cx, &event(D, true));
        let _ = stack.event(&mut cx, &event(Source::Key(Key::KeyA), true));
        let did = [
            Change::Pressed(Act::Dash),
            Change::Axis2(Act::Move, Vec2::NEG_X),
        ];
        assert_eq!(*changes.borrow(), did);

        let (_, mut cx, _) = run(&scratch.0);
        assert_eq!(slot(&cx, "Move", 1), None, "kept as taken");
        let lost = cx.rebind("Move", 1, D).expect("bound");
        assert_eq!(lost, [taken("Dash", 0)]);
        assert_eq!(
            (slot(&cx, "Move", 1), slot(&cx, "Dash", 0)),
            (Some(D), None)
        );
        // Within one action too.
        let lost = cx.rebind("Move", 0, D).expect("bound");
        assert_eq!(lost, [taken("Move", 1)]);
    }

    /// Two actions the game binds to one key act apart, so neither takes the other's.
    #[test]
    fn actions_the_game_binds_to_one_source_share_it() {
        let scratch = Scratch::new("bindings-shared");
        let (mut stack, mut cx, changes) = run(&scratch.0);
        assert_eq!(cx.rebind("Jump", 0, J).expect("bound"), []);
        assert_eq!(tap(&mut stack, &mut cx, &changes, SPACE), [Act::Choose]);
        assert_eq!(cx.rebind("Choose", 0, J).expect("bound"), []);
        let both = [Act::Jump, Act::Choose];
        assert_eq!(tap(&mut stack, &mut cx, &changes, J), both);
        assert_eq!(cx.rebind("Jump", 0, SPACE).expect("bound"), []);
        assert_eq!(cx.rebind("Choose", 0, SPACE).expect("bound"), []);
        assert_eq!(tap(&mut stack, &mut cx, &changes, SPACE), both);
        assert!(cx.player.bindings.own.is_empty(), "the game's own again");
    }

    #[test]
    fn a_source_that_can_t_be_bound_is_refused_changing_nothing() {
        let scratch = Scratch::new("bindings-refused");
        let (_, mut cx, _) = run(&scratch.0);
        let before = cx.bound_actions().to_vec();
        let stick = Source::PadStick(Stick::Right, Direction::Up);
        for (name, slot, source, code) in [
            ("Jump", 0, Source::Key(Key::Escape), "action.cant_bind"),
            ("Jump", 0, Source::Key(Key::Backquote), "action.cant_bind"),
            ("Jump", 1, START, "action.cant_bind"),
            ("Jump", 1, stick, "action.cant_bind"),
            // A pad's button in a key's slot, and a key in a pad's.
            ("Jump", 0, EAST, "action.cant_bind"),
            ("Jump", 1, J, "action.cant_bind"),
            // A stick's slot, and the menu's.
            ("Move", 4, EAST, "action.cant_bind"),
            ("Menu", 0, J, "action.cant_bind"),
            ("Jump", 2, J, "action.no_slot"),
            ("Crouch", 0, J, "action.no_slot"),
        ] {
            let refused = cx.rebind(name, slot, source).expect_err("refused");
            assert_eq!(refused.code(), code, "{name} {slot} {source:?}: {refused}");
        }
        assert_eq!(cx.bound_actions(), before);
        assert!(!scratch.0.join(KEPT).exists(), "nothing kept");
    }

    #[test]
    fn resetting_a_trigger_restores_the_games_digital_axis() {
        let mut controls = Actions::default();
        let press = Source::PadButton(PadButton::RightTrigger);
        let axis = Binding::Axis {
            negative: SOUTH,
            positive: press,
        };
        controls.bind(Act::Throttle, axis).unwrap();
        let mut player = PlayerBindings::default();
        player.list(vec![("game", controls.controls())]);
        player.rebind("Throttle", 1, EAST).unwrap();
        player.reset_binding("Throttle", 1).unwrap();
        assert_eq!(player.slots("Throttle", axis), axis.slots());
        assert!(player.own.is_empty());
    }

    /// A trigger's press and its travel are one control, bound as the slot reads it.
    #[test]
    fn a_trigger_binds_by_its_travel_to_an_axis_and_by_its_press_to_a_button() {
        let scratch = Scratch::new("bindings-trigger");
        let (_, mut cx, _) = run(&scratch.0);
        let press = Source::PadButton(PadButton::RightTrigger);
        let travel = Source::PadTrigger(Trigger::Right);
        let lost = cx.rebind("Dash", 1, travel).expect("bound");
        assert_eq!((&*lost[0].name, lost[0].slot), ("Throttle", 1));
        assert_eq!(slot(&cx, "Dash", 1), Some(press));
        let lost = cx.rebind("Throttle", 1, press).expect("bound");
        assert_eq!((&*lost[0].name, lost[0].slot), ("Dash", 1));
        assert_eq!(slot(&cx, "Throttle", 1), Some(travel));
    }

    /// What was held under the old binding lets go at the next event, in the layer and in the
    /// tick's input. The key still down doesn't hold what it's bound to next.
    #[test]
    fn rebinding_lets_go_of_what_was_held() {
        let scratch = Scratch::new("bindings-held");
        let (mut stack, mut cx, changes) = run(&scratch.0);
        let _ = stack.event(&mut cx, &event(SHIFT, true));
        cx.rebind("Dash", 0, J).expect("bound");
        cx.rebind("Jump", 0, SHIFT).expect("bound");
        changes.borrow_mut().clear();
        cx.player.queued.clear();
        // Any event brings the new bindings, a key's repeat among them.
        let _ = stack.event(&mut cx, &Event::key(Key::ShiftLeft, true, true));
        assert_eq!(*changes.borrow(), [Change::Released(Act::Dash)]);
        assert_eq!(cx.player.queued.len(), 1, "a tick hears it");
        let _ = stack.event(&mut cx, &event(SHIFT, false));
        assert_eq!(changes.borrow().len(), 1, "its release does nothing more");
        assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), [Act::Jump]);
    }

    /// A kept binding of an action or source the game no longer has, or that can't be bound, is
    /// skipped. The rest hold, and a file that isn't bindings leaves the game's.
    #[test]
    fn a_kept_binding_the_game_no_longer_has_is_skipped() {
        let scratch = Scratch::new("bindings-unknown");
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        let keep = |text: &str| std::fs::write(scratch.0.join(KEPT), text).expect("written");
        keep(
            r#"[
                (action: "Crouch", was: key("KeyC"), now: key("KeyV")),
                (action: "Jump", was: key("KeyK"), now: key("KeyL")),
                (action: "Jump", was: pad_button(south), now: pad_button(start)),
                (action: "Dash", was: pad_button(east), now: key("KeyL")),
                (action: "Choose", was: key("Return"), now: key("KeyL")),
                (action: "Dash", was: key("ShiftLeft"), now: key("KeyJ")),
            ]"#,
        );
        let logged = crate::testing::logged();
        let (mut stack, mut cx, changes) = run(&scratch.0);
        let codes: Vec<String> = logged.codes.try_iter().collect();
        assert_eq!(codes, ["action.kept_binding"; 5], "one for each skipped");
        assert_eq!(tap(&mut stack, &mut cx, &changes, J), [Act::Dash]);
        assert_eq!(tap(&mut stack, &mut cx, &changes, EAST), [Act::Dash]);
        assert_eq!(tap(&mut stack, &mut cx, &changes, SOUTH), [Act::Jump]);
        let l = Source::Key(Key::KeyL);
        assert_eq!(tap(&mut stack, &mut cx, &changes, l), []);
        for broken in ["[(", "\u{0}", "[(action: 3)]"] {
            keep(broken);
            let (mut stack, mut cx, changes) = run(&scratch.0);
            let codes: Vec<String> = logged.codes.try_iter().collect();
            assert_eq!(codes, ["engine.state"], "{broken:?}");
            assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), [Act::Dash]);
        }
    }

    /// An action a layer binds as the run goes is listed after its next event, with the player's
    /// binding over the game's.
    #[test]
    fn an_action_bound_later_is_listed_and_followed() {
        let scratch = Scratch::new("bindings-later");
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        let kept = r#"[(action: "Dash", was: key("ShiftLeft"), now: key("KeyJ"))]"#;
        std::fs::write(scratch.0.join(KEPT), kept).expect("written");
        let mut cx = Context::seeded(1);
        cx.keep_state_in(scratch.0.clone());
        cx.read_bindings();
        let mut late = Actions::default();
        late.bind(Act::Jump, Binding::Button(SPACE)).expect("bound");
        let mut changes = Vec::new();
        late.event_shared(&mut cx, &event(SPACE, true), |change| changes.push(change));
        late.bind(Act::Dash, Binding::Button(SHIFT)).expect("bound");
        cx.player.bindings.list(vec![("Game", late.controls())]);
        late.event_shared(&mut cx, &event(J, true), |change| changes.push(change));
        assert!(cx.player.bindings.stale());
        assert!(changes.contains(&Change::Pressed(Act::Dash)), "{changes:?}");
        assert_eq!(slot(&cx, "Dash", 0), Some(J));
    }

    /// A plain `event` follows the player's bindings like `event_shared`, sharing nothing. A key
    /// held through a rebinding lets go first. `event_as_made` keeps the game's bindings.
    #[test]
    fn a_plain_event_follows_the_player_s_bindings_and_event_as_made_keeps_the_game_s() {
        let scratch = Scratch::new("bindings-plain");
        let mut cx = Context::seeded(1);
        cx.keep_state_in(scratch.0.clone());
        let (mut plain, mut made) = (actions(), actions());
        cx.player.bindings.list(vec![("Game", plain.controls())]);
        let mut fed = |cx: &mut Context, source, pressed| {
            let mut changes = Vec::new();
            plain.event(cx, &event(source, pressed), |change| changes.push(change));
            changes
        };
        let (pressed, released) = (Change::Pressed(Act::Dash), Change::Released(Act::Dash));
        assert_eq!(fed(&mut cx, SHIFT, true), [pressed]);
        assert_eq!(cx.rebind("Dash", 0, J).expect("bound"), []);
        // Shift, held through the rebinding, lets go first.
        assert_eq!(fed(&mut cx, J, true), [released, pressed]);
        assert_eq!(fed(&mut cx, J, false), [released]);
        let shift = [fed(&mut cx, SHIFT, false), fed(&mut cx, SHIFT, true)];
        assert!(shift.iter().all(Vec::is_empty), "Shift no longer dashes");
        assert!(cx.player.queued.is_empty(), "nothing shared");

        let mut changes = Vec::new();
        made.event_as_made(&event(J, true), |change| changes.push(change));
        assert!(changes.is_empty(), "J dashes only as the player bound it");
        made.event_as_made(&event(SHIFT, true), |change| changes.push(change));
        assert_eq!(changes, [Change::Pressed(Act::Dash)]);
    }

    /// Resetting a slot that stole another action's binding restores the displaced slot when it
    /// is still empty and its source is free, persisting the restored state to `bindings.ron`.
    #[test]
    fn resetting_a_slot_restores_the_binding_it_displaced() {
        let scratch = Scratch::new("bindings-restore-direct");
        let (mut stack, mut cx, changes) = run(&scratch.0);
        cx.rebind("Jump", 0, SHIFT).expect("bound");
        assert_eq!(
            (slot(&cx, "Jump", 0), slot(&cx, "Dash", 0)),
            (Some(SHIFT), None)
        );

        assert_eq!(cx.reset_binding("Jump", 0).expect("reset"), []);
        assert_eq!(
            (slot(&cx, "Jump", 0), slot(&cx, "Dash", 0)),
            (Some(SPACE), Some(SHIFT))
        );
        assert_eq!(tap(&mut stack, &mut cx, &changes, SHIFT), [Act::Dash]);
        assert!(cx.player.bindings.own.is_empty());

        // A fresh run reading `bindings.ron` sees both restored.
        let (_, cx, _) = run(&scratch.0);
        assert_eq!(
            (slot(&cx, "Jump", 0), slot(&cx, "Dash", 0)),
            (Some(SPACE), Some(SHIFT))
        );
    }

    /// Resetting a slot that displaced a custom binding puts back that custom source rather than
    /// the displaced slot's default.
    #[test]
    fn resetting_a_slot_restores_a_custom_displaced_source() {
        let scratch = Scratch::new("bindings-restore-custom");
        let (_, mut cx, _) = run(&scratch.0);
        cx.rebind("Dash", 0, J).expect("custom dash");
        cx.rebind("Jump", 0, J).expect("jump steals J");
        assert_eq!(
            (slot(&cx, "Jump", 0), slot(&cx, "Dash", 0)),
            (Some(J), None)
        );

        cx.reset_binding("Jump", 0).expect("reset jump");
        assert_eq!(
            (slot(&cx, "Jump", 0), slot(&cx, "Dash", 0)),
            (Some(SPACE), Some(J))
        );

        let (_, cx, _) = run(&scratch.0);
        assert_eq!(
            (slot(&cx, "Jump", 0), slot(&cx, "Dash", 0)),
            (Some(SPACE), Some(J))
        );
    }

    /// Resetting does not overwrite a displaced slot that was rebound in the meantime, nor steal
    /// back a source that another action has since taken.
    #[test]
    fn resetting_does_not_overwrite_rebound_slot_or_occupied_source() {
        let scratch = Scratch::new("bindings-restore-guarded");
        let (_, mut cx, _) = run(&scratch.0);
        let k = Source::Key(Key::KeyK);
        // Case 1: displaced slot was rebound to another key.
        cx.rebind("Jump", 0, SHIFT).expect("steal");
        cx.rebind("Dash", 0, k).expect("rebind displaced");
        cx.reset_binding("Jump", 0).expect("reset");
        assert_eq!(
            (slot(&cx, "Jump", 0), slot(&cx, "Dash", 0)),
            (Some(SPACE), Some(k))
        );

        // Case 2: displaced source was taken by a third action (`Move` slot 0 takes `SHIFT`).
        cx.reset_bindings();
        assert!(cx.player.bindings.displaced.is_empty());
        cx.rebind("Jump", 0, SHIFT)
            .expect("jump steals shift from dash");
        cx.rebind("Move", 0, SHIFT)
            .expect("move steals shift from jump");
        assert_eq!(
            (
                slot(&cx, "Move", 0),
                slot(&cx, "Jump", 0),
                slot(&cx, "Dash", 0)
            ),
            (Some(SHIFT), None, None)
        );
        cx.reset_binding("Jump", 0).expect("reset jump");
        assert_eq!(
            (
                slot(&cx, "Move", 0),
                slot(&cx, "Jump", 0),
                slot(&cx, "Dash", 0)
            ),
            (Some(SHIFT), Some(SPACE), None),
            "Move keeps SHIFT; Dash is not restored over it"
        );
    }

    /// Stealing a source shared by multiple slots and then resetting restores every displaced
    /// shared slot together.
    #[test]
    fn resetting_a_multi_slot_steal_restores_all_displaced_slots() {
        let scratch = Scratch::new("bindings-restore-multi");
        let (_, mut cx, _) = run(&scratch.0);
        // Both Jump and Choose default to SPACE.
        let lost = cx.rebind("Dash", 0, SPACE).expect("steal both");
        assert_eq!(lost.len(), 2, "both Jump and Choose lost SPACE");
        assert_eq!(
            (
                slot(&cx, "Dash", 0),
                slot(&cx, "Jump", 0),
                slot(&cx, "Choose", 0)
            ),
            (Some(SPACE), None, None)
        );

        cx.reset_binding("Dash", 0).expect("reset dash");
        assert_eq!(
            (
                slot(&cx, "Dash", 0),
                slot(&cx, "Jump", 0),
                slot(&cx, "Choose", 0)
            ),
            (Some(SHIFT), Some(SPACE), Some(SPACE))
        );
        assert!(cx.player.bindings.own.is_empty());
    }

    /// Resetting a slot never restores a displaced slot onto a source currently held by another
    /// action, even when that action shares the displaced slot's default control.
    #[test]
    fn resetting_does_not_restore_over_a_shared_default_action_holding_the_source() {
        let scratch = Scratch::new("bindings-restore-shared-occupied");
        let (_, mut cx, _) = run(&scratch.0);
        let k = Source::Key(Key::KeyK);
        // Jump and Choose share default SPACE.
        cx.rebind("Jump", 0, k).expect("jump bound to K");
        cx.rebind("Dash", 0, k).expect("dash steals K from jump");
        cx.rebind("Choose", 0, k)
            .expect("choose steals K from dash");
        assert_eq!(
            (
                slot(&cx, "Choose", 0),
                slot(&cx, "Dash", 0),
                slot(&cx, "Jump", 0)
            ),
            (Some(k), None, None)
        );

        cx.reset_binding("Dash", 0).expect("reset dash");
        assert_eq!(
            (
                slot(&cx, "Choose", 0),
                slot(&cx, "Dash", 0),
                slot(&cx, "Jump", 0)
            ),
            (Some(k), Some(SHIFT), None),
            "Jump must stay None instead of colliding with Choose on K"
        );
    }
}
