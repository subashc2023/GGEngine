//! A game's UIs, from `.ui` files under the asset root: the host that gives gg-ui's UIs their
//! files, fonts, images, sounds and input, and draws what they paint.
//!
//! The language of the files and themes is [gg-ui's](gg_ui). This module is what the engine adds.
//!
//! # Use
//!
//! - A layer adds a UI ([`Context::add_ui`]) and gets a [`GameUi`]. It passes the UI its events
//!   ([`GameUi::event`]), sets the data that the file reads, and draws it each frame
//!   ([`GameUi::draw`]).
//! - Data is set from a struct whole ([`GameUi::set_all`]), or by name ([`GameUi::set`],
//!   [`GameUi::list`]):
//!
//!   ```ignore
//!   let (mut uis, world) = cx.uis_and_world();
//!   let run = world.query::<&Run>().next().expect("a run");
//!   hud.set_all(&mut uis, run);                              // every field that hud.ui declares
//!   hud.set(&mut uis, "rich", run.gold > 100);               // what's worked out
//!   ```
//! - A pressed item of a list gives its key back as a number ([`number_of`]), in a tick too
//!   ([`World::ui_pressed_number`](crate::WorldInput::ui_pressed_number)).
//! - Code never sets a node. It sets data by name, and the file says what shows it and how. So the
//!   same value again costs a comparison, and a layer may set everything each frame.
//! - One theme is the run's ([`Context::set_ui_theme`]), over the engine's default.
//! - A UI moves by the frame's real time, so a menu moves while the world holds or runs slowly.
//!
//! # State
//!
//! The focus, the widgets' values, the data and what moves belong to the run, not the world. Each
//! lockstep peer has its own, and none is hashed, snapshot or recorded.
//!
//! What players press and change is input, though: the next tick reads it, and recordings and
//! peers carry it (the crate's `player_input` module). The rest of what [`GameUi::event`] gives is
//! the layer's alone.
//!
//! # Files
//!
//! A development build reads a file again as it's saved, one it uses and the theme too. Every UI
//! that uses it follows at its next draw, with its focus, its scrolls, its data and what moves as
//! they were. What can't be read warns with its place, and the UIs stay as they were until a save
//! mends it, in whichever file that is ([`files`]).
//!
//! # Its modules
//!
//! - [`uis`]: the UIs of a context, and what it keeps of each.
//! - [`fields`]: what data takes of a struct.
//! - [`files`]: where files are read, and reloads.
//! - [`host`]: what gg-ui asks for, from the fonts, the assets and the player's bindings.
//! - [`events`]: what the engine's events are to a UI.
//! - [`draw`]: a UI's pieces on the canvas.
//! - [`scripted`]: what ticks set of UIs, by name.

mod draw;
mod events;
mod fields;
mod files;
mod host;
mod scripted;
#[cfg(test)]
mod tests;
mod uis;

use std::fmt;
use std::sync::Arc;

use gg_core::Result;
use gg_renderer::Viewport;
#[doc(inline)]
pub use gg_ui::{
    Data as UiData, ItemWriter as UiItemWriter, Key as UiKey, ListWriter as UiListWriter,
    Rect as UiRect, UiEvent, UiValue, Way as UiWay, key_of, number_of,
};

use crate::canvas::Canvas;
use crate::reflect::Reflect;
use crate::{Context, Event, Input};

pub(crate) use files::{Checked, check, is_engines, read, refused};
pub(crate) use host::{BOLD, IMAGES, Lent, OwnImage, device};
pub(crate) use scripted::{Sets, WorldUi};
pub(crate) use uis::Uis;

/// A UI that [`Context::add_ui`] added: its index among its context's UIs.
///
/// A layer drives it each frame: it sets the data the UI's file reads, passes the UI its events
/// ([`event`](Self::event)) and draws it ([`draw`](Self::draw)). Its state belongs to the run (see
/// ARCHITECTURE.md's Events and layers).
///
/// ```no_run
/// use std::ops::ControlFlow;
/// use std::time::Duration;
///
/// use gg_engine::{Context, Event, GameUi, Layer, Result, UiEvent};
///
/// #[derive(Default)]
/// struct Hud(Option<GameUi>, u32);
///
/// impl Layer for Hud {
///     fn load(&mut self, cx: &mut Context) -> Result<()> {
///         self.0 = Some(cx.add_ui("hud", "ui/hud.ui")?);
///         Ok(())
///     }
///
///     fn update(&mut self, cx: &mut Context, _: Duration) {
///         let hud = self.0.expect("loaded");
///         hud.set(cx, "gold", self.1);
///         hud.draw(cx);
///     }
///
///     fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
///         match self.0.expect("loaded").event(cx, event) {
///             Some(UiEvent::Pressed(name)) if &*name == "buy" => self.1 -= 10,
///             _ => {}
///         }
///         ControlFlow::Continue(())
///     }
/// }
/// ```
///
/// Each method panics if the UI is another context's.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct GameUi(u32);

/// What [`GameUi`]'s methods set and read through: a [`Context`], or the [`GameUis`] it lends
/// beside its world ([`Context::uis_and_world`]).
///
/// [`event`](GameUi::event) and [`draw`](GameUi::draw) take the context itself. Only the engine's
/// types are hosts.
pub trait UiHost: sealed::Lends {}

mod sealed {
    use super::Parts;

    /// Lends the UIs' parts. It's out of reach, so the engine's types are the only hosts.
    pub trait Lends {
        fn parts(&mut self) -> Parts<'_>;
    }
}

impl sealed::Lends for Context {
    fn parts(&mut self) -> Parts<'_> {
        self.ui_parts()
    }
}

impl UiHost for Context {}

/// The game's UIs, which [`Context::uis_and_world`] lends beside the world.
///
/// [`GameUi`]'s methods that set and read take it in place of the context. So a layer sets its UI
/// from what it reads of the world, without copying that out first:
///
/// ```no_run
/// # use gg_engine::{Context, GameUi, Reflect};
/// # #[derive(Clone, Reflect)]
/// # struct Run {
/// #     gold: u32,
/// # }
/// # fn update(cx: &mut Context, hud: GameUi) {
/// let (mut uis, world) = cx.uis_and_world();
/// let run = world.resource::<Run>().expect("a run");
/// hud.set_all(&mut uis, run);
/// # }
/// ```
pub struct GameUis<'a>(pub(crate) Parts<'a>);

impl sealed::Lends for GameUis<'_> {
    fn parts(&mut self) -> Parts<'_> {
        let Parts { uis, view, input } = &mut self.0;
        Parts {
            uis,
            view: *view,
            input,
        }
    }
}

impl UiHost for GameUis<'_> {}

/// What [`Context::ui_parts`] lends to set and read UIs.
///
/// It's `pub` only so [`UiHost`]'s sealed trait can name it. Nothing outside the crate reaches it.
pub struct Parts<'a> {
    pub(crate) uis: &'a mut Uis,
    /// The game's view as the last frame handed it off, while it had an area.
    pub(crate) view: Option<Viewport>,
    pub(crate) input: &'a Input,
}

impl GameUi {
    /// Passes the UI `event`. At most one thing comes of it, for the layer to act on: `None` for
    /// nothing.
    ///
    /// | Control | Keys | Pad | Gives |
    /// |---|---|---|---|
    /// | move | the arrows | D-pad, left stick | [`Focused`], or a widget's change |
    /// | confirm | Enter, Space | South | [`Pressed`], or a widget's change |
    /// | back | Escape | East | [`Back`] |
    /// | previous, next | Q, E | the shoulders | [`Next`] |
    /// | alt | R | North | [`Alt`] |
    /// | scroll | Page Up, Page Down, the wheel | right stick | |
    /// | next focus | Tab, Shift+Tab | | [`Focused`] |
    ///
    /// [`Focused`]: UiEvent::Focused
    /// [`Pressed`]: UiEvent::Pressed
    /// [`Back`]: UiEvent::Back
    /// [`Next`]: UiEvent::Next
    /// [`Alt`]: UiEvent::Alt
    ///
    /// - W, A, S and D move too, if the file has `wasd: true`.
    /// - The pointer takes the focus along. A click presses on release, over what it went down on.
    ///   It drags a slider, a scroll's bar and a text field's selection.
    /// - A way that's held repeats. The engine times it and sends [`Event::UiRepeat`], which a
    ///   layer passes on like any event. The OS's key repeats move and press nothing.
    /// - While a text field has the focus, the keys that type or edit do only that. The text of the
    ///   key that opened a field isn't typed in it.
    /// - Escape, a pad's East or a click on no control takes the focus from a text field. The UI
    ///   then has none, so the next Escape reaches the layers below, until a move or a click gives
    ///   it one again.
    /// - A hidden UI ([`show`](Self::show)), or one told to take no input
    ///   ([`set_input`](Self::set_input)), hears nothing.
    ///
    /// The engine plays the sounds its styles ask for, and copies what a text field cut or copied.
    ///
    /// A UI that takes input and drew in the last frame takes some events from the layers below the
    /// layer that sent the event, as if that layer had handled them:
    ///
    /// - The mouse's buttons and wheel over a button, a widget or a scroll
    ///   ([`pointer_over`](Self::pointer_over)). So a click on a button isn't a click on the world
    ///   behind it.
    /// - A button's release after a press the UI holds.
    /// - The keys and typed text, while a text field has the focus. So typing a name doesn't walk
    ///   the player.
    ///
    /// Other keys and the pad go on down unless the layer handles them. So a layer with a menu open
    /// returns `Break`, and one press doesn't act twice.
    ///
    /// The engine also queues each press and change as input for the next tick, naming the run's
    /// player. Scripts read it in that tick (docs/LUAU.md's A game's UI).
    pub fn event(self, cx: &mut Context, event: &Event<'_>) -> Option<UiEvent> {
        let done = self.event_aside(cx, event);
        let player = cx.player().unwrap_or(0);
        let name = &cx.ui_parts().uis.state(self).name;
        let input = (done.as_ref()).and_then(|done| events::as_player_input(name, player, done));
        if let Some(input) = input {
            cx.queue_input(input);
        }
        done
    }

    /// Like [`event`](Self::event), and no tick hears of what comes of it. The front end's UIs are
    /// the run's own.
    pub(crate) fn event_aside(self, cx: &mut Context, event: &Event<'_>) -> Option<UiEvent> {
        let (uis, mut lent) = cx.ui_lent();
        let done = uis.event(self, &mut lent, event);
        let copied = uis.state(self).ui.copied();
        if let Some(copied) = copied {
            cx.copy(&copied);
        }
        cx.play_ui_sounds();
        done
    }

    /// Moves the UI on to this frame and draws it on the game's view's canvas.
    ///
    /// It's laid out for the view as the last frame handed it off. It moves by the frame's real
    /// time, whatever the world's time scale, the first time it's drawn in a frame. What its data
    /// names and isn't loaded loads now.
    ///
    /// A UI that was hidden ([`show`](Self::show)) draws until everything in it has left, so a
    /// layer goes on drawing it. It belongs to no entity, so a pick where it's on top finds none.
    pub fn draw(self, cx: &mut Context) {
        let _zone = gg_core::zone!("draw a UI");
        if !cx.step_ui(self) {
            cx.ui_parts().uis.state(self).runs = 0;
            return;
        }
        let (uis, lent, drawn, shaders) = cx.ui_canvas();
        let mut paint = std::mem::take(&mut uis.paint);
        paint.clear();
        let state = uis.state(self);
        state.ui.paint(&mut paint);
        let (view, cursor) = (lent.view, lent.input.cursor());
        let mut canvas = Canvas::new(drawn, lent.fonts, shaders, draw::ANCHOR, view, cursor);
        let runs = draw::draw(&paint, &mut canvas, lent.assets, &uis.names);
        uis.state(self).runs = runs;
        uis.paint = paint;
    }

    /// Sets `name` of the data that the UI's file declares: a number, a flag, text, a color or an
    /// image's name.
    ///
    /// The same value again changes nothing, so a layer may set it each frame. It holds as the file
    /// is read again, while the file declares the name with the same type.
    ///
    /// A name the file doesn't declare sets nothing and warns `ui.unbound`. So does a value of
    /// another type than the name's default, with `ui.wrong_type`. Each warns once for a name.
    pub fn set<'a>(self, cx: &mut impl UiHost, name: &str, value: impl Into<UiData<'a>>) {
        cx.parts().uis.state(self).ui.set(name, value);
    }

    /// Sets every name that the UI's file declares and `value` has a field of.
    ///
    /// ```no_run
    /// # use gg_engine::{Context, GameUi, Reflect};
    /// #[derive(Reflect)]
    /// struct Run {
    ///     gold: u32,                      // data { gold: 0
    ///     target: Option<String>,         //        target: "Nobody"
    ///     slots: Vec<Slot>,               //        slots: [ { key: 1, icon: "", count: 1 } ] }
    /// }
    ///
    /// #[derive(Reflect)]
    /// struct Slot {
    ///     id: u32,
    ///     icon: String,
    ///     count: u32,
    /// }
    ///
    /// # fn update(cx: &mut Context, hud: GameUi, run: &Run) {
    /// hud.set_all(cx, run);
    /// # }
    /// ```
    ///
    /// - A field the file doesn't declare is passed over, without a warning. So is one of an item.
    /// - An enum gives its variant's name, as text: `if outcome == "Won"`. A tuple struct of one
    ///   field gives what that does.
    /// - A `None` gives the file's default, and in an item its first item's.
    /// - A `Vec` or an array of structs is a list. An item's key is its field `key`, else `id`, if
    ///   that's a whole number, text or an enum. Without one it's the item's place, from 0.
    /// - A `Vec4` is a color, and a `Vec3` marked `#[reflect(color)]`.
    /// - A declared field of another type, such as a `Vec2` or a struct, warns `ui.wrong_type`
    ///   once.
    ///
    /// The same values again change nothing and allocate nothing, so a layer may set them each
    /// frame. What the player gives a widget is in the data too, so take what
    /// [`Changed`](UiEvent::Changed) says into `value`, or this puts the widget back.
    pub fn set_all(self, cx: &mut impl UiHost, value: &impl Reflect) {
        cx.parts().uis.set_all(self, value);
    }

    /// Like [`set`](Self::set), with text written from `value`:
    /// `format_args!("{minutes}:{left:02}")`.
    ///
    /// It's written in the UI's own memory, so setting a text that changes each frame allocates
    /// nothing.
    pub fn set_fmt(self, cx: &mut impl UiHost, name: &str, value: impl fmt::Display) {
        cx.parts().uis.state(self).ui.set_fmt(name, value);
    }

    /// Writes the list `name` of the UI's data whole: give each item in order, then drop the
    /// writer.
    ///
    /// ```no_run
    /// # use gg_engine::{Context, GameUi};
    /// # fn show(cx: &mut Context, hud: GameUi, slots: &[(u32, String, u32)]) {
    /// let mut list = hud.list(cx, "slots");
    /// for (id, icon, count) in slots {
    ///     list.item(*id).set("icon", icon).set_fmt("count", format_args!("x{count}"));
    /// }
    /// # }
    /// ```
    ///
    /// An item's nodes keep their state by its key as the list changes. A list written with the
    /// same keys and values changes nothing, so a layer may write it each frame. It warns like
    /// [`set`](Self::set), and `ui.duplicate_key` for a key that two items have.
    pub fn list<'a>(self, cx: &'a mut impl UiHost, name: &str) -> UiListWriter<'a> {
        cx.parts().uis.state(self).ui.list(name)
    }

    /// Shows the UI, its nodes entering, or hides it, its nodes leaving.
    ///
    /// A hidden UI takes no input, and keeps its focus and its data. Draw it all the same, so that
    /// what leaves is seen to.
    pub fn show(self, cx: &mut impl UiHost, shown: bool) {
        cx.parts().uis.state(self).show(shown);
    }

    /// Whether there's anything of the UI to draw. False once it's hidden and everything in it has
    /// left, as it was [drawn](Self::draw).
    pub fn showing(self, cx: &mut impl UiHost) -> bool {
        cx.parts().uis.state(self).showing()
    }

    /// Moves the focus to the button or widget `name`, scrolled into view, with no sound and no
    /// [`UiEvent::Focused`]. An item's node is named with its key: `row:vsync`.
    ///
    /// For a container, it goes to the control there that last had it, else to the first, such as a
    /// list's first entry. Before the first draw, or after a list was given new items, the focus
    /// moves as the UI next draws, if the node is there then.
    ///
    /// # Errors
    ///
    /// - `ui.no_node`: no node has the name.
    /// - `ui.wrong_kind`: the node takes no focus, and holds nothing that does.
    pub fn focus(self, cx: &mut impl UiHost, name: &str) -> Result<()> {
        cx.parts().uis.state(self).ui.focus(name)
    }

    /// Like [`focus`](Self::focus), to the first control of container `name`, whichever had the
    /// focus there: `fight.focus_first(cx, "hand")` as a new hand is dealt.
    ///
    /// It's the one that the container's group calls its `first`, else the first that isn't
    /// disabled.
    ///
    /// # Errors
    ///
    /// As [`focus`](Self::focus).
    pub fn focus_first(self, cx: &mut impl UiHost, name: &str) -> Result<()> {
        cx.parts().uis.state(self).ui.focus_first(name)
    }

    /// The name of the focused button or widget, an item's key after a colon.
    ///
    /// A focused node that goes away gives its focus to one near it as the UI next draws, with no
    /// [`UiEvent::Focused`]. So code that follows the focus asks here.
    pub fn focused(self, cx: &mut impl UiHost) -> Option<Arc<str>> {
        cx.parts().uis.state(self).ui.focused().cloned()
    }

    /// The name of the button or widget under the cursor, disabled or not, as of the last event and
    /// draw. `None` while it's over none.
    ///
    /// Unlike [`focused`](Self::focused), which stays where the cursor was, it goes with the
    /// cursor.
    pub fn hovered(self, cx: &mut impl UiHost) -> Option<Arc<str>> {
        cx.parts().uis.state(self).ui.hovered().cloned()
    }

    /// Whether the cursor is over a shown button, widget or scroll, within what clips it, or
    /// anywhere while a drop-down's options are open.
    ///
    /// The layers below don't get the mouse's buttons and wheel there, so a game keeps its own
    /// clicks and aiming off it. A panel, a text or an image isn't pointed at, so a HUD of them
    /// takes none of the game's clicks.
    ///
    /// `false` while the UI takes no input or is hidden, if it didn't draw in the last frame, and
    /// while the cursor is outside the view.
    pub fn pointer_over(self, cx: &mut impl UiHost) -> bool {
        let Parts { uis, view, input } = cx.parts();
        uis.is_over(self, view, input.cursor())
    }

    /// Whether the cursor is over the node `name`, where it was last drawn. `false` while it
    /// doesn't show, and while the cursor is outside the view.
    pub(crate) fn pointer_in(self, cx: &mut impl UiHost, name: &str) -> bool {
        let Parts { uis, view, input } = cx.parts();
        let at = events::cursor_on(view, input.cursor());
        let rect = uis.state(self).ui.rect(name);
        at.zip(rect).is_some_and(|(at, rect)| rect.contains(at))
    }

    /// The UI itself, for tests to look into.
    #[cfg(test)]
    pub(crate) fn ui(self, cx: &mut Context) -> &gg_ui::UiInstance {
        &cx.ui_parts().uis.state(self).ui
    }

    /// Has the focused button or widget answer for code what a UI can't judge by itself: a press
    /// that was `done`, such as a binding taken, or one refused. It sounds and pulses as its style
    /// says.
    pub(crate) fn answer(self, cx: &mut Context, done: bool) {
        cx.ui_parts().uis.state(self).ui.answer(done);
        cx.play_ui_sounds();
    }

    /// Has the UI take input or not ([`event`](Self::event)). It does until told otherwise.
    ///
    /// A menu that shows behind a question, for example, takes none. Turned off, it lets go of what
    /// it held pressed, closes a drop-down's options, and keeps its focus.
    pub fn set_input(self, cx: &mut impl UiHost, input: bool) {
        cx.parts().uis.state(self).set_input(input);
    }

    /// What the widget `name` holds, as of the last event and draw.
    ///
    /// # Errors
    ///
    /// - `ui.no_node`: no node has the name.
    /// - `ui.wrong_kind`: the node is no widget.
    pub fn value(self, cx: &mut impl UiHost, name: &str) -> Result<UiValue> {
        cx.parts().uis.state(self).ui.value(name)
    }

    /// What option `choice` of the stepper or drop-down `name` says, as its file or its list has
    /// it.
    ///
    /// ```no_run
    /// # use gg_engine::{Context, GameUi, UiEvent, UiValue};
    /// # fn event(cx: &mut Context, menu: GameUi, done: UiEvent) {
    /// if let UiEvent::Changed(name, UiValue::Choice(choice)) = done {
    ///     let hard = menu.option(cx, &name, choice) == Some("Hard");
    /// }
    /// # }
    /// ```
    ///
    /// `None` if it has no such option, or `name` is no stepper or drop-down.
    pub fn option<'a>(self, cx: &'a mut impl UiHost, name: &str, choice: usize) -> Option<&'a str> {
        cx.parts().uis.state(self).ui.option(name, choice)
    }

    /// Where the node `name` was last drawn, in canvas units from the view's top left, +Y down, if
    /// it shows.
    ///
    /// An `area` is there for code to draw in. The [canvas](Context::canvas) anchored at the top
    /// left has the same units, +Y up.
    pub fn rect(self, cx: &mut impl UiHost, name: &str) -> Option<UiRect> {
        cx.parts().uis.state(self).ui.rect(name)
    }
}

impl Uis {
    /// Whether any loaded UI other than `except` references image asset `asset` (such as
    /// `"gg:mark"`).
    pub(crate) fn image_used_by_other(&self, asset: &str, except: GameUi) -> bool {
        self.names
            .ui_files
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != except.0 as usize)
            .filter_map(|(_, &file)| self.names.file_ids.get(file).copied())
            .any(|id| {
                self.assets_of(id)
                    .into_iter()
                    .any(|(kind, name)| kind == gg_ui::AssetKind::Image && *name == *asset)
            })
    }
}
