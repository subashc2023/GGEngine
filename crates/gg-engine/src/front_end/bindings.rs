//! The player's bindings: a page over the settings that lists them, and has one take the next press.
//!
//! A line is one way of an action with two cells: a key or a mouse button, and a pad's button. An
//! action bound to several of either has a line for each.

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::sync::Arc;

use super::screen::{Go, Here, Screen, is_press};
use super::settings::resets;
use crate::game_ui::UiEvent;
use crate::{BoundAction, Context, Event, InputDevice, Key, PadButton, PadKind, Source};

/// How long a cell listens before it gives up, in seconds. A player whose pad is off has no other
/// way out than the keyboard's.
const LISTENS: f32 = 10.0;

/// The name of the button that resets every binding, what it's called and what it does.
const RESET: &str = "reset";
const RESET_LABEL: &str = "Reset to defaults";
const RESET_HELP: &str = "Restores the default keys and buttons for every action.";

/// Whether the game has anything to bind, so that the settings open this page.
pub(super) fn any(cx: &Context) -> bool {
    cx.bound_actions()
        .iter()
        .any(|action| !action.slots.is_empty())
}

/// A cell, by its line and whether it's the pad's.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Cell {
    line: usize,
    pad: bool,
}

impl Cell {
    /// The cell whose button the page's file names `name`: `keys:line3` or `pad:line3`.
    fn named(name: &str) -> Option<Self> {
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
struct Line {
    action: String,
    /// The action and its way: `Walk Left`.
    label: String,
    /// Whether the line above is the same way's.
    again: bool,
    /// Its key and its pad's button, where the game bound any.
    bound: [Option<Bound>; 2],
}

/// What a cell shows.
struct Bound {
    /// Its place in [`BoundAction::slots`].
    slot: usize,
    /// What's bound, `None` once another action took it.
    source: Option<String>,
    fixed: bool,
    changed: bool,
}

#[derive(Default)]
pub(super) struct Bindings {
    lines: Vec<Line>,
    /// What `lines` were read at: the bindings' and the labels' revision, and whose names the pad's
    /// buttons go by.
    read: Option<(u64, PadKind)>,
    /// The kind of the pad last used.
    pads: PadKind,
    /// The cell that takes the next press, and for how many seconds more.
    listens: Option<(Cell, f32)>,
    /// What came of the last press, for the panel beside the lines.
    said: String,
    /// The control with the focus, which the panel is about.
    focused: Option<Arc<str>>,
}

impl Screen for Bindings {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/bindings.ui");
        ("ui/front_end/bindings.ui", text)
    }

    /// Opens on the first line.
    fn open(&mut self, here: &mut Here<'_>) {
        self.stop();
        self.write(here);
        // A game's own file may not have the list.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a game's own file may not have the list"
        )]
        let _ = here.ui.focus_first(here.cx, "rows");
    }

    fn raw(&mut self, here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        let go = self.hear(here, event)?;
        if is_press(event) {
            self.write(here);
        }
        Some(go)
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Back => {
                self.stop();
                Go::Back
            }
            UiEvent::Alt => {
                self.reset_focused(here);
                Go::Stay
            }
            UiEvent::Pressed(name) if &**name == RESET => Go::Ask(resets(RESET_HELP)),
            UiEvent::Pressed(name) => {
                if let Some(cell) = Cell::named(name) {
                    self.listen(cell);
                    self.write(here);
                }
                Go::Stay
            }
            _ => Go::Stay,
        }
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        let focused = here.ui.focused(here.cx);
        let moves = focused != self.focused;
        if moves {
            self.focused = focused;
            self.said.clear();
        }
        let stopped = self.wait(dt);
        if self.read(here.cx) || stopped {
            self.write(here);
        } else if moves {
            self.explain(here);
        }
        Go::Stay
    }

    /// Its first answer resets every binding.
    fn answered(&mut self, here: &mut Here<'_>, answer: usize) -> Go {
        if answer == 0 {
            here.cx.reset_bindings();
        }
        self.said.clear();
        self.write(here);
        Go::Stay
    }

    fn blur(&self) -> f32 {
        1.0
    }
}

impl Bindings {
    /// Reads the actions again if any is bound otherwise, or goes by another name, since. Returns
    /// whether it did.
    fn read(&mut self, cx: &Context) -> bool {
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

    fn bound(&self, cell: Cell) -> Option<(&Line, &Bound)> {
        let line = self.lines.get(cell.line)?;
        Some((line, line.bound[usize::from(cell.pad)].as_ref()?))
    }

    /// The cell that takes the next press.
    fn listening(&self) -> Option<Cell> {
        self.listens.map(|(cell, _)| cell)
    }

    /// Has `cell` take the next press, if it can be bound. Its style sounds one that can't.
    fn listen(&mut self, cell: Cell) {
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
    fn hear(&mut self, here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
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
            self.said = match source.on_pad() {
                pad if pad == cell.pad => format!("{label} can't be bound."),
                true => format!("{label} is a controller button."),
                false => format!("{label} is a keyboard key."),
            };
        }
        here.ui.answer(here.cx, done);
        Some(Go::Stay)
    }

    /// Puts the focused cell back to what the game bound, if that changes it.
    fn reset_focused(&mut self, here: &mut Here<'_>) {
        self.said.clear();
        let cell = self.focused.as_deref().and_then(Cell::named);
        let changed = cell.is_some_and(|cell| {
            let changed = self.bound(cell).is_some_and(|(_, bound)| bound.changed);
            changed && self.bind(here.cx, cell, None)
        });
        if changed {
            self.write(here);
        }
        here.ui.answer(here.cx, changed);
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
            let name = format!("{} {}", lost.label, way.label());
            let name = name.trim_end();
            if !self.said.is_empty() {
                self.said.push(' ');
            }
            // The other's cell shows that it has none left, if so.
            self.said += &format!("Unbound from {name}.");
        }
        true
    }

    /// Goes on for a frame `dt` seconds after the last. Returns whether a cell stopped listening.
    fn wait(&mut self, dt: f32) -> bool {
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

    /// Stops listening, as the page opens or is left.
    fn stop(&mut self) {
        self.listens = None;
        self.said.clear();
    }

    /// Writes the lines, and what the panel says of the focused cell.
    fn write(&mut self, here: &mut Here<'_>) {
        self.read(here.cx);
        let listens = self.listening();
        let mut rows = here.list("rows");
        for (at, line) in self.lines.iter().enumerate() {
            let hears = match listens {
                Some(cell) if cell.line == at && cell.pad => "pad",
                Some(cell) if cell.line == at => "keys",
                _ => "",
            };
            let [keys, pad] = line.bound.each_ref().map(Option::as_ref);
            let source = |bound: Option<&Bound>| {
                let source = bound.and_then(|bound| bound.source.clone());
                source.unwrap_or_default()
            };
            rows.item(&format!("line{at}"))
                .set("label", &*line.label)
                .set("again", line.again)
                .set("hears", hears)
                .set("text", &*source(keys))
                .set("pad", &*source(pad))
                .set("keys_there", keys.is_some())
                .set("pad_there", pad.is_some())
                .set("keys_fixed", keys.is_some_and(|bound| bound.fixed))
                .set("pad_fixed", pad.is_some_and(|bound| bound.fixed));
        }
        drop(rows);
        self.explain(here);
    }

    /// Writes what the panel and the footer say of the focused control.
    fn explain(&self, here: &mut Here<'_>) {
        let mut title = Cow::Borrowed("");
        let mut help = Cow::Borrowed("");
        let mut why = "";
        let (mut confirm, mut resets) = ("", false);
        let focused = self.focused.as_deref();
        let cell = focused.and_then(Cell::named);
        let bound = cell.and_then(|cell| Some((cell, self.bound(cell)?)));
        if focused == Some(RESET) {
            (title, help, confirm) = (RESET_LABEL.into(), RESET_HELP.into(), "Select");
        } else if let Some((cell, (line, bound))) = bound {
            title = line.label.as_str().into();
            why = &self.said;
            resets = bound.changed;
            if bound.fixed {
                help = "This binding can't be changed.".into();
            } else if self.listening() == Some(cell) {
                let takes = match cell.pad {
                    true => "Press a controller button.",
                    false => "Press a key or mouse button.",
                };
                let [escape, start] = [false, true].map(|pad| self.stops(pad));
                help = format!("{takes} {escape} or {start} cancels.").into();
                resets = false;
            } else {
                help = match cell.pad {
                    true => "Changes the controller button for this action.",
                    false => "Changes the key or mouse button for this action.",
                }
                .into();
                confirm = "Rebind";
            }
        }
        here.set("title", &*title);
        here.set("help", &*help);
        here.set("why", why);
        here.set("listens", self.listening().is_some());
        here.set("confirm", confirm);
        here.set("alt", if resets { "Reset" } else { "" });
    }

    /// What the panel calls the press that ends the listening, on a pad or the keyboard.
    fn stops(&self, pad: bool) -> Cow<'static, str> {
        let stops = match pad {
            true => Source::PadButton(PadButton::Start),
            false => Source::Key(Key::Escape),
        };
        stops.label(self.pads)
    }
}
