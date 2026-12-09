//! The player's bindings on the settings page: the lines they're listed in, and how one takes the
//! next press.
//!
//! A line is one way of an action with two cells: a key or a mouse button, and a pad's button. An
//! action bound to several of either has a line for each.

use std::borrow::Cow;

use super::screen::{Go, Here};
use crate::{BoundAction, Context, Event, InputDevice, Key, PadButton, PadKind, Source};

/// How long a cell listens before it gives up, in seconds. A player whose pad is off has no other
/// way out than the keyboard's.
const LISTENS: f32 = 10.0;

/// A cell, by its line and whether it's the pad's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Cell {
    pub(super) line: usize,
    pub(super) pad: bool,
}

impl Cell {
    /// The cell whose button the page's file names `name`: `keys:line3` or `pad:line3`.
    pub(super) fn named(name: &str) -> Option<Self> {
        let (kind, line) = name.split_once(":line")?;
        let pad = match kind {
            "keys" => false,
            "pad" => true,
            _ => return None,
        };
        let line = line.parse().ok()?;
        Some(Self { line, pad })
    }
}

/// A line of the page: one way of an action.
pub(super) struct Line {
    action: String,
    /// The action and its way: `Walk Left`.
    pub(super) label: String,
    /// Whether the line above is the same way's.
    pub(super) again: bool,
    /// Its key and its pad's button, where the game bound any.
    pub(super) bound: [Option<Bound>; 2],
}

/// What a cell shows.
pub(super) struct Bound {
    /// Its place in [`BoundAction::slots`].
    slot: usize,
    /// What's bound, `None` once another action took it.
    pub(super) source: Option<String>,
    pub(super) fixed: bool,
    pub(super) changed: bool,
}

#[derive(Default)]
pub(super) struct Controls {
    pub(super) lines: Vec<Line>,
    /// What `lines` were read at: the bindings' and the labels' revision, and whose names the pad's
    /// buttons go by.
    read: Option<(u64, PadKind)>,
    /// The kind of the pad last used.
    pads: PadKind,
    /// The cell that takes the next press, and for how many seconds more.
    listens: Option<(Cell, f32)>,
    /// What came of the last press, for the panel beside the rows.
    pub(super) said: String,
}

impl Controls {
    /// Reads the actions again if any is bound otherwise, or goes by another name, since. Returns
    /// whether it did.
    pub(super) fn read(&mut self, cx: &Context) -> bool {
        if let InputDevice::Pad(kind) = cx.input_device() {
            self.pads = kind;
        }
        let now = Some((cx.player.bindings.prompts(), self.pads));
        if self.read == now {
            return false;
        }
        self.read = now;
        self.lines.clear();
        for action in cx.bound_actions() {
            self.list(action);
        }
        true
    }

    fn list(&mut self, action: &BoundAction) {
        let mut ways = Vec::new();
        for slot in &action.slots {
            if !ways.contains(&slot.way) {
                ways.push(slot.way);
            }
        }
        for way in ways {
            let of = |pad: bool| {
                let slots = action.slots.iter().enumerate();
                slots.filter(move |(_, slot)| slot.way == way && slot.pad == pad)
            };
            let label = format!("{} {}", action.label, way.label());
            for nth in 0..of(false).count().max(of(true).count()) {
                let bound = [false, true].map(|pad| {
                    let (slot, bound) = of(pad).nth(nth)?;
                    let source = bound.source;
                    Some(Bound {
                        slot,
                        source: source.map(|source| source.label(self.pads).into_owned()),
                        fixed: bound.fixed,
                        changed: bound.changed(),
                    })
                });
                self.lines.push(Line {
                    action: action.name.clone(),
                    label: label.trim_end().to_owned(),
                    again: nth > 0,
                    bound,
                });
            }
        }
    }

    pub(super) fn bound(&self, cell: Cell) -> Option<(&Line, &Bound)> {
        let line = self.lines.get(cell.line)?;
        Some((line, line.bound[usize::from(cell.pad)].as_ref()?))
    }

    /// The cell that takes the next press.
    pub(super) fn listening(&self) -> Option<Cell> {
        self.listens.map(|(cell, _)| cell)
    }

    /// Has `cell` take the next press, if it can be bound. Its style sounds one that can't.
    pub(super) fn listen(&mut self, cell: Cell) {
        self.said.clear();
        if self.bound(cell).is_some_and(|(_, bound)| !bound.fixed) {
            self.listens = Some((cell, LISTENS));
        }
    }

    /// Gives `event` to the cell that listens, if one does. Nothing else hears it, except what lets
    /// go of something the page still holds.
    ///
    /// Escape and a pad's Start stop it, which can't be bound. So does what couldn't go there: a
    /// pad's East for a key, and a click for a pad's button.
    pub(super) fn hear(&mut self, here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        let (cell, _) = self.listens?;
        if let Some(rest) = event.let_go() {
            let _ = here.ui.event_aside(here.cx, &rest);
            return Some(Go::Stay);
        }
        let source = match *event {
            Event::Key {
                key,
                pressed: true,
                repeat: false,
            } => Source::Key(key),
            Event::MouseButton {
                button,
                pressed: true,
            } => Source::Button(button),
            Event::PadButton {
                button,
                pressed: true,
                ..
            } => Source::PadButton(button),
            _ => return Some(Go::Stay),
        };
        let stops = match source {
            Source::Key(Key::Escape) | Source::PadButton(PadButton::Start) => true,
            Source::PadButton(PadButton::East) => !cell.pad,
            Source::Button(_) => cell.pad,
            _ => false,
        };
        if stops {
            self.listens = None;
            // Its page sounds as it does going back.
            let back = Event::Key {
                key: Key::Escape,
                pressed: true,
                repeat: false,
            };
            let _ = here.ui.event_aside(here.cx, &back);
            return Some(Go::Stay);
        }
        let done = self.bind(here.cx, cell, Some(source));
        if done {
            self.listens = None;
        } else {
            self.listens = Some((cell, LISTENS));
            let label = source.label(self.pads);
            self.said = match source.on_pad() == cell.pad {
                true => format!("{label} can't be used. Press another."),
                false => format!("{label} can't go there."),
            };
        }
        here.ui.answer(here.cx, done);
        Some(Go::Stay)
    }

    /// Puts `cell` back to what the game bound. Returns whether it changed.
    pub(super) fn reset(&mut self, cx: &mut Context, cell: Cell) -> bool {
        self.said.clear();
        let changed = self.bound(cell).is_some_and(|(_, bound)| bound.changed);
        changed && self.bind(cx, cell, None)
    }

    /// Binds `cell` to `source`, or to what the game bound, and says what lost it. Returns false if
    /// it can't be.
    fn bind(&mut self, cx: &mut Context, cell: Cell, source: Option<Source>) -> bool {
        let Some((line, bound)) = self.bound(cell) else {
            return false;
        };
        let (action, slot) = (&line.action, bound.slot);
        let taken = match source {
            Some(source) => cx.rebind(action, slot, source),
            None => cx.reset_binding(action, slot),
        };
        let Ok(taken) = taken else {
            return false;
        };
        self.said.clear();
        for lost in taken {
            let mut actions = cx.bound_actions().iter();
            let Some(action) = actions.find(|action| action.name == lost.name) else {
                continue;
            };
            let way = action.slots[lost.slot].way;
            let mut bound = action.slots.iter().filter(|slot| slot.source.is_some());
            let left = bound.any(|slot| (slot.way, slot.pad) == (way, cell.pad));
            let name = format!("{} {}", lost.label, way.label());
            let name = name.trim_end();
            if !self.said.is_empty() {
                self.said.push(' ');
            }
            self.said += &match (left, cell.pad) {
                (true, _) => format!("Taken from {name}."),
                (false, false) => format!("Taken from {name}, which has no key now."),
                (false, true) => format!("Taken from {name}, which has no button now."),
            };
        }
        true
    }

    /// Goes on for a frame `dt` seconds after the last. Returns whether a cell stopped listening.
    pub(super) fn update(&mut self, dt: f32) -> bool {
        let Some((_, left)) = &mut self.listens else {
            return false;
        };
        *left -= dt;
        let over = *left <= 0.0;
        if over {
            self.listens = None;
        }
        over
    }

    /// Stops listening, as the page is left.
    pub(super) fn stop(&mut self) {
        self.listens = None;
        self.said.clear();
    }

    /// What the panel calls the press that ends the listening, on a pad or the keyboard.
    pub(super) fn stops(&self, pad: bool) -> Cow<'static, str> {
        let stops = match pad {
            true => Source::PadButton(PadButton::Start),
            false => Source::Key(Key::Escape),
        };
        stops.label(self.pads)
    }
}
