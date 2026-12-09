//! The settings: every one applied as it changes, and kept.
//!
//! Its rows are [`rows`](super::rows)', the game's own and the player's bindings
//! ([`controls`](super::controls)). The page's file draws a list of them, and this writes it whole
//! as anything in it changes.
//!
//! - What changes the window waits until the player stops stepping, so that going from one size to
//!   another doesn't show those between.
//! - What could leave the player without a picture asks to be kept, and goes back by itself.

#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

use super::controls::{Bound, Cell, Controls};
use super::rows::{Screens, Setting, Shape, Tab, WindowAsk};
use super::screen::{Go, Here, Question, Screen, is_press};
use crate::game_ui::{UiEvent, UiValue, key_of};
use crate::{Bus, CameraShake, Context, Event, GameSetting, PlayerSettings, Viewpoint};

/// How long a slider rests before it's heard or felt at its new place, in seconds.
///
/// It's longer than a held direction takes to repeat, so the slider isn't heard on its way.
const RESTS: f32 = 0.4;

/// How long the steps of a window's choice rest before the window follows, in seconds.
const WINDOW_RESTS: f32 = 0.5;

/// How long a window has to do as it's asked, in seconds. Some systems animate it, and not every
/// change of it shows in the view's size.
const FOLLOWS: f32 = 1.5;

/// How long the player has to keep a display they changed, in seconds.
const KEEPS: f32 = 15.0;

/// The most steps of a slider that a held direction takes one at a time. It goes along a longer one
/// as fast.
const STEPS: f32 = 40.0;

/// How many repeats a held direction takes to go that fast.
const QUICKENS: f32 = 12.0;

/// How many canvas units of the camera shake's preview are one of the world's.
const SHAKE_UNITS: f32 = 60.0;

/// A row of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Setting(Setting),
    /// The game's own, by its place among them.
    Own(usize),
    Binding(Cell),
    /// The one that resets the tab.
    Reset,
}

impl Row {
    /// The row whose control the page's file names `name`.
    fn named(name: &str) -> Option<Self> {
        if let Some(cell) = Cell::named(name) {
            return Some(Self::Binding(cell));
        }
        let key = name.strip_prefix("row:")?;
        if key.starts_with(RESET) {
            return Some(Self::Reset);
        }
        if let Some(own) = key.strip_prefix("own") {
            return Some(Self::Own(own.parse().ok()?));
        }
        Setting::of_id(key).map(Self::Setting)
    }
}

/// What the key of [`Row::Reset`] starts with, before its tab's. So a tab's leaves with its rows.
const RESET: &str = "reset-";

/// What the question that shows is about.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asked {
    /// Whether to reset the tab.
    Reset,
    /// Whether to keep the window as it is. This takes it back.
    Window(WindowAsk),
    /// Whether to keep HDR on.
    Hdr,
}

#[derive(Default)]
pub(super) struct Settings {
    tab: Tab,
    /// The control that each tab was left on.
    left: [Option<Arc<str>>; Tab::ALL.len()],
    /// The control with the focus, and the row the panel is about. Over a tab that's still the row
    /// last focused.
    focused: Option<Arc<str>>,
    row: Option<Row>,
    /// The window as it is, and what the player stepped it to since, with how many seconds until
    /// that's asked of it.
    screens: Screens,
    stepped: Option<(WindowAsk, f32)>,
    /// The view's size and whether its display takes HDR, as `screens` was read.
    seen: ([u32; 2], bool),
    /// How many seconds until `screens` is read again, after a window that was on its way.
    follows: Option<f32>,
    asked: Option<Asked>,
    /// The settings the rows were written with.
    written: Option<PlayerSettings>,
    /// The slider that moved, and how many seconds until it counts as at rest.
    moved: Option<(Row, f32)>,
    /// How often the direction that's held has repeated.
    repeats: u32,
    controls: Controls,
    /// The camera shake's preview, and how many seconds it has shaken.
    shake: CameraShake,
    shaken: f32,
    /// The frame rate that the panel was last written by.
    rate: f32,
    /// Room for what's written.
    text: String,
}

impl Screen for Settings {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/settings.ui");
        ("ui/front_end/settings.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        let own = !here.shared.game.settings.is_empty();
        let mut tabs = here.list("tabs");
        for tab in Tab::ALL {
            if tab != Tab::Game || own {
                tabs.item(tab.id()).set("label", tab.label());
            }
        }
        drop(tabs);
        // A pad's Start may have closed the page as it stood.
        self.leave(here);
        (self.stepped, self.moved, self.asked) = (None, None, None);
        self.look(here.cx);
        self.show(here, self.tab);
    }

    fn raw(&mut self, here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        let go = self.controls.hear(here, event)?;
        if is_press(event) {
            self.write(here);
        }
        Some(go)
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Back => {
                if self.stepped.is_some() {
                    return self.ask_window(here);
                }
                self.leave(here);
                return Go::Back;
            }
            UiEvent::Next(by) => return self.turn(here, i32::from(*by)),
            UiEvent::Alt => self.reset_row(here),
            UiEvent::Focused(_) => {}
            UiEvent::Pressed(name) => return self.press(here, name),
            UiEvent::Changed(name, value) => {
                self.repeats = 0;
                match (Row::named(name), value) {
                    (Some(row), UiValue::On(_)) => return self.step(here, row, 1, true),
                    (Some(row), UiValue::Number(to)) => self.slide(here, row, *to),
                    _ => {}
                }
            }
            UiEvent::Stepped { name, by, repeat } => {
                self.repeats = if *repeat { self.repeats + 1 } else { 0 };
                if let Some(row) = Row::named(name) {
                    return self.step(here, row, *by, !repeat);
                }
            }
        }
        Go::Stay
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        let focused = here.ui.focused(here.cx);
        let moves = focused != self.focused;
        if moves {
            self.focused = focused;
            let row = self.focused.as_deref().and_then(Row::named);
            if row.is_some() && row != self.row {
                self.row = row;
                self.controls.said.clear();
                self.jolt(here.cx, false);
            }
        }
        let stopped = self.controls.update(dt);
        let relisted = self.tab == Tab::Controls && self.controls.read(here.cx);
        let late = self.follows.take().map(|left| left - dt);
        let seen = seen(here.cx) != self.seen || late.is_some_and(|left| left <= 0.0);
        self.follows = late.filter(|&left| left > 0.0);
        if seen {
            self.look(here.cx);
        }
        let changed = self.written.as_ref() != Some(here.cx.player_settings());
        if changed || seen || relisted || stopped {
            self.write(here);
        } else if moves {
            self.explain(here);
        }
        self.settle(here, dt);
        self.show_rate(here);
        self.show_shake(here, dt);
        match &mut self.stepped {
            Some((_, left)) if *left <= dt => self.ask_window(here),
            Some((_, left)) => {
                *left -= dt;
                Go::Stay
            }
            None => Go::Stay,
        }
    }

    fn answered(&mut self, here: &mut Here<'_>, answer: usize) -> Go {
        let yes = answer == 0;
        here.cx.ui.front.tries_window = false;
        match self.asked.take() {
            Some(Asked::Reset) if yes => self.reset_tab(here),
            Some(Asked::Window(back)) if !yes => back.ask(here.cx),
            Some(Asked::Hdr) => {
                let mut settings = here.cx.player_settings().clone();
                settings.hdr = yes;
                here.cx.try_settings(settings);
                here.cx.keep_settings();
            }
            _ => {}
        }
        self.look(here.cx);
        self.follows = Some(FOLLOWS);
        self.write(here);
        Go::Stay
    }

    /// The Graphics tab shows the world sharp beside its rows, to judge it by.
    fn blur(&self) -> f32 {
        match self.tab {
            Tab::Graphics => 0.0,
            _ => 1.0,
        }
    }

    fn clear(&self) -> bool {
        self.tab == Tab::Audio
    }
}

/// What says that the window may have changed, without asking the system.
fn seen(cx: &Context) -> ([u32; 2], bool) {
    let size = cx.view().map_or([0; 2], |view| view.size);
    (size, cx.hdr_supported())
}

impl Settings {
    /// Reads what the window and its displays are.
    fn look(&mut self, cx: &Context) {
        self.screens = Screens::read(cx);
        self.seen = seen(cx);
    }

    /// The window as the player has it, what they stepped it to counted.
    fn window(&self) -> Screens {
        match self.stepped {
            Some((to, _)) => self.screens.with(to),
            None => self.screens.clone(),
        }
    }

    /// Shows `tab`, with the focus on the control it was left on, else on the first row that can be
    /// changed.
    fn show(&mut self, here: &mut Here<'_>, tab: Tab) {
        self.tab = tab;
        let to = self.left[tab as usize].clone().unwrap_or_else(|| {
            let mut settings = tab.settings();
            let first = settings.find(|setting| setting.locked(&self.screens).is_none());
            match first {
                Some(setting) => format!("row:{}", setting.id()).into(),
                None => "row:own0".into(),
            }
        });
        // The focus moves as the page next draws. The panel is about its row from now on.
        self.focused = here.ui.focused(here.cx);
        self.row = Row::named(&to);
        self.write(here);
        here.focus(&to);
    }

    /// Leaves the tab that shows, noting where the focus was.
    fn leave(&mut self, here: &mut Here<'_>) {
        self.controls.stop();
        let focused = here.ui.focused(here.cx);
        if let Some(focused) = focused.filter(|name| Row::named(name).is_some()) {
            self.left[self.tab as usize] = Some(focused);
        }
    }

    /// Goes to the tab `by` from the one that shows, and round.
    fn turn(&mut self, here: &mut Here<'_>, by: i32) -> Go {
        let own = !here.shared.game.settings.is_empty();
        let count = Tab::ALL.len() - usize::from(!own);
        let to = (self.tab as i32 + by).rem_euclid(count as i32);
        self.go_to(here, Tab::ALL[to as usize])
    }

    fn go_to(&mut self, here: &mut Here<'_>, tab: Tab) -> Go {
        if self.stepped.is_some() {
            return self.ask_window(here);
        }
        if tab != self.tab {
            self.leave(here);
            self.show(here, tab);
        }
        Go::Stay
    }

    fn press(&mut self, here: &mut Here<'_>, name: &str) -> Go {
        match name {
            "previous" => return self.turn(here, -1),
            "next" => return self.turn(here, 1),
            _ => {}
        }
        if name.starts_with("tab:") {
            let tab = Tab::ALL
                .into_iter()
                .find(|tab| Some(tab.id()) == key_of(name));
            return tab.map_or(Go::Stay, |tab| self.go_to(here, tab));
        }
        match Row::named(name) {
            Some(Row::Reset) => {
                self.asked = Some(Asked::Reset);
                Go::Ask(resets(self.tab))
            }
            Some(Row::Binding(cell)) => {
                self.controls.listen(cell);
                self.write(here);
                Go::Stay
            }
            _ => Go::Stay,
        }
    }

    /// The setting of the game's own at `at`.
    fn own(here: &Here<'_>, at: usize) -> Option<GameSetting> {
        here.shared.game.settings.get(at).cloned()
    }

    /// Steps `row` one way or the other. `fresh` is a press that's no repeat of a held one.
    fn step(&mut self, here: &mut Here<'_>, row: Row, by: i32, fresh: bool) -> Go {
        let mut settings = here.cx.player_settings().clone();
        let by = by * self.stride(here, row);
        let (changed, asks, slides) = match row {
            Row::Setting(setting) => {
                let window = self.window();
                if setting.locked(&window).is_some() {
                    return Go::Stay;
                }
                let slides = setting.shape() == Shape::Slider;
                let (changed, asks) = setting.step(by, fresh, &mut settings, &window);
                (changed, asks, slides)
            }
            Row::Own(at) => {
                let Some(own) = Self::own(here, at) else {
                    return Go::Stay;
                };
                let slides = own.shape() == Shape::Slider;
                (own.step(by, fresh, &mut settings), None, slides)
            }
            Row::Binding(_) | Row::Reset => return Go::Stay,
        };
        if let Some(asks) = asks {
            // Back at what the window is, there's nothing to ask of it.
            let to = self.screens.with(asks);
            let same = (to.mode, to.monitor, to.size)
                == (self.screens.mode, self.screens.monitor, self.screens.size);
            self.stepped = (!same).then_some((asks, WINDOW_RESTS));
            self.write(here);
            return Go::Stay;
        }
        if !changed {
            return Go::Stay;
        }
        let tries_hdr = row == Row::Setting(Setting::Hdr) && settings.hdr;
        if tries_hdr {
            here.cx.try_settings(settings);
            self.write(here);
            self.asked = Some(Asked::Hdr);
            return Go::Ask(keeps("HDR is on"));
        }
        self.change(here, settings);
        if slides {
            self.moved = Some((row, RESTS));
        }
        Go::Stay
    }

    /// How many steps of `row`'s slider a step takes: more as a direction is held, on a long one.
    fn stride(&self, here: &Here<'_>, row: Row) -> i32 {
        let steps = match row {
            Row::Setting(setting) => setting.steps(),
            Row::Own(at) => Self::own(here, at).map_or(0.0, |own| own.steps()),
            Row::Binding(_) | Row::Reset => 0.0,
        };
        let held = (self.repeats as f32 / QUICKENS).min(1.0);
        let most = (steps / STEPS).max(1.0);
        (1.0 + (most - 1.0) * held).round() as i32
    }

    /// Slides `row` to `fraction` of its way.
    fn slide(&mut self, here: &mut Here<'_>, row: Row, fraction: f32) {
        let mut settings = here.cx.player_settings().clone();
        let changed = match row {
            Row::Setting(setting) => setting.slide(fraction, &mut settings),
            Row::Own(at) => {
                Self::own(here, at).is_some_and(|own| own.slide(fraction, &mut settings))
            }
            Row::Binding(_) | Row::Reset => false,
        };
        if changed {
            self.change(here, settings);
        }
        // A drag within a step moves the slider too, which settles on the step as it rests.
        if changed || self.moved.is_none() {
            self.moved = Some((row, RESTS));
        }
    }

    /// Applies `settings`, and shows them in the same frame.
    fn change(&mut self, here: &mut Here<'_>, settings: PlayerSettings) {
        here.cx.set_player_settings(settings);
        self.write(here);
    }

    /// Asks the window to be as it was stepped to, then the player whether to keep it.
    fn ask_window(&mut self, here: &mut Here<'_>) -> Go {
        let Some((asks, _)) = self.stepped.take() else {
            return Go::Stay;
        };
        self.asked = Some(Asked::Window(self.screens.back(asks)));
        here.cx.ui.front.tries_window = true;
        asks.ask(here.cx);
        Go::Ask(keeps("The display changed"))
    }

    /// Puts the focused row back as it is by default, if that changes it.
    fn reset_row(&mut self, here: &mut Here<'_>) {
        let mut settings = here.cx.player_settings().clone();
        let changed = match self.row {
            Some(Row::Setting(setting)) => setting.reset(&mut settings),
            Some(Row::Own(at)) => Self::own(here, at).is_some_and(|own| own.reset(&mut settings)),
            Some(Row::Binding(cell)) => self.controls.reset(here.cx, cell),
            Some(Row::Reset) | None => false,
        };
        if let (true, Some(row)) = (changed, self.row) {
            self.change(here, settings);
            self.moved = Some((row, RESTS));
        }
        here.ui.answer(here.cx, changed);
    }

    /// Puts every row of the tab back as it is by default.
    fn reset_tab(&mut self, here: &mut Here<'_>) {
        let mut settings = here.cx.player_settings().clone();
        for setting in self.tab.settings() {
            setting.reset(&mut settings);
        }
        match self.tab {
            Tab::Game => {
                for own in &here.shared.game.settings {
                    own.reset(&mut settings);
                }
            }
            Tab::Controls => here.cx.reset_bindings(),
            _ => {}
        }
        here.cx.set_player_settings(settings);
    }

    /// Writes the tab's rows, and what the panel says of the focused one.
    fn write(&mut self, here: &mut Here<'_>) {
        let settings = here.cx.player_settings().clone();
        let screens = self.window();
        self.controls.read(here.cx);
        let game = here.shared.game.clone();
        here.set("tab", self.tab.id());
        here.set("clear", self.tab == Tab::Graphics);
        let (tab, text) = (self.tab, &mut self.text);
        let mut rows = here.list("rows");
        for (name, group) in tab.groups() {
            rows.item(&format!("{}/{name}", tab.id()))
                .set("label", *name)
                .set("shape", "heading");
            for setting in group.iter().filter(|row| row.shows(&settings, &screens)) {
                text.clear();
                setting.write(&settings, &screens, text);
                rows.item(setting.id())
                    .set("label", setting.label())
                    .set("shape", setting.shape().id())
                    .set("text", &*text)
                    .set("fraction", setting.fraction(&settings))
                    .set("on", setting.on(&settings))
                    .set("enabled", setting.locked(&screens).is_none());
            }
        }
        if tab == Tab::Game {
            for (at, own) in game.settings.iter().enumerate() {
                text.clear();
                own.write(&settings, text);
                rows.item(&format!("own{at}"))
                    .set("label", &*own.label)
                    .set("shape", own.shape().id())
                    .set("text", &*text)
                    .set("fraction", own.fraction(&settings))
                    .set("on", own.value(&settings) > 0.0);
            }
        }
        if tab == Tab::Controls && !self.controls.lines.is_empty() {
            rows.item("actions")
                .set("label", "Actions")
                .set("shape", "columns");
            let listens = self.controls.listening();
            for (at, line) in self.controls.lines.iter().enumerate() {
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
                    .set("shape", "binding")
                    .set("again", line.again)
                    .set("hears", hears)
                    .set("text", &*source(keys))
                    .set("pad", &*source(pad))
                    .set("keys_there", keys.is_some())
                    .set("pad_there", pad.is_some())
                    .set("keys_fixed", keys.is_some_and(|bound| bound.fixed))
                    .set("pad_fixed", pad.is_some_and(|bound| bound.fixed));
            }
        }
        rows.item(&format!("{RESET}{}", tab.id()))
            .set("label", reset_label(tab))
            .set("shape", "reset");
        drop(rows);
        self.written = Some(settings);
        self.explain(here);
    }

    /// Writes what the panel and the footer say of the focused row.
    fn explain(&mut self, here: &mut Here<'_>) {
        let settings = here.cx.player_settings().clone();
        let screens = self.window();
        let mut says = Says::default();
        self.text.clear();
        match self.row {
            Some(Row::Setting(setting)) => {
                says.title = setting.label().into();
                says.help = setting.help().into();
                says.why = setting.locked(&screens).unwrap_or_default().into();
                says.preview = preview_of(setting);
                says.resets = setting.changed(&settings);
                says.confirm = match setting.shape() {
                    _ if !says.why.is_empty() => "",
                    Shape::Slider => "",
                    Shape::Toggle | Shape::Choice => "Change",
                };
                self.note(here.cx, setting, &screens);
            }
            Some(Row::Own(at)) => {
                if let Some(own) = here.shared.game.settings.get(at) {
                    says.title = own.label.clone().into();
                    says.help = own.help.clone().into();
                    says.resets = own.reset(&mut settings.clone());
                    says.confirm = match own.shape() {
                        Shape::Slider => "",
                        Shape::Toggle | Shape::Choice => "Change",
                    };
                }
            }
            Some(Row::Binding(cell)) => self.explain_binding(cell, &mut says),
            Some(Row::Reset) => {
                says.title = reset_label(self.tab).into();
                says.help = reset_help(self.tab).into();
                says.confirm = "Select";
            }
            None => {}
        }
        here.set("title", &*says.title);
        here.set("help", &*says.help);
        here.set("why", &*says.why);
        here.set("preview", says.preview);
        here.set("listens", self.controls.listening().is_some());
        here.set("confirm", says.confirm);
        here.set("alt", if says.resets { "Reset" } else { "" });
        here.ui.set(here.cx, "note", &*self.text);
    }

    fn explain_binding(&self, cell: Cell, says: &mut Says) {
        let Some((line, bound)) = self.controls.bound(cell) else {
            return;
        };
        says.title = line.label.clone().into();
        says.why = self.controls.said.clone().into();
        says.resets = bound.changed;
        if bound.fixed {
            says.help = "It stays as the game has it.".into();
        } else if self.controls.listening() == Some(cell) {
            let takes = match cell.pad {
                true => "Press a button of the controller.",
                false => "Press a key or a mouse button.",
            };
            let [escape, start] = [false, true].map(|pad| self.controls.stops(pad));
            says.help = format!("{takes} {escape} or {start} leaves it as it is.").into();
            says.resets = false;
        } else {
            says.help = match cell.pad {
                true => "Choose it, then press the controller's button to use.",
                false => "Choose it, then press the key or the mouse button to use.",
            }
            .into();
            says.confirm = "Rebind";
        }
    }

    /// Writes what `setting` comes to on this machine, where its value doesn't say.
    fn note(&mut self, cx: &Context, setting: Setting, screens: &Screens) {
        let text = &mut self.text;
        let written = match setting {
            Setting::RenderScale | Setting::Preset => {
                let size = cx.view().map_or([0; 2], |view| view.size);
                let scale = cx.player_settings().render_scale;
                let [width, height] = size.map(|side| (side as f32 * scale).round());
                write!(text, "Renders at {width} × {height}.")
            }
            Setting::Display => match screens.monitors.get(screens.monitor) {
                Some(monitor) => {
                    let name = monitor.name.as_deref().unwrap_or("Display");
                    let [width, height] = monitor.size;
                    let rate = monitor.refresh_rate;
                    let rate = rate.map_or(String::new(), |rate| format!(", {rate} Hz"));
                    write!(text, "{name}, {width} × {height}{rate}")
                }
                None => Ok(()),
            },
            _ if rates(Row::Setting(setting)) && self.rate > 0.0 => {
                write!(text, "{:.0} frames a second now.", self.rate)
            }
            _ => Ok(()),
        };
        written.expect("a string takes any text");
    }

    /// Once a slider rests, has it settle on its step, and be heard or felt there.
    fn settle(&mut self, here: &mut Here<'_>, dt: f32) {
        let Some((row, left)) = &mut self.moved else {
            return;
        };
        *left -= dt;
        if *left > 0.0 {
            return;
        }
        let row = *row;
        self.moved = None;
        self.write(here);
        let sample = |here: &mut Here<'_>, bus| here.shared.cues.sample(here.cx, bus);
        match row {
            Row::Setting(Setting::MainVolume) => sample(here, Bus::Main),
            Row::Setting(Setting::MusicVolume) => sample(here, Bus::Music),
            Row::Setting(Setting::SoundsVolume) => sample(here, Bus::Sounds),
            Row::Setting(Setting::InterfaceVolume) => sample(here, Bus::Interface),
            Row::Setting(Setting::Vibration) => here.cx.sample_rumble(),
            _ => self.jolt(here.cx, true),
        }
    }

    /// Shakes the camera shake's preview: as its row is focused, unless the player wants less
    /// motion, and as it `changed`.
    fn jolt(&mut self, cx: &Context, changed: bool) {
        let focused = self.row == Some(Row::Setting(Setting::CameraShake));
        if focused && (changed || !cx.player_settings().reduce_motion) {
            self.shake.add(1.0);
        }
    }

    /// Moves the preview as a hit moves the game's view, at the player's strength.
    fn show_shake(&mut self, here: &mut Here<'_>, dt: f32) {
        if self.shake.trauma == 0.0 {
            return;
        }
        self.shaken += dt;
        self.shake.trauma = (self.shake.trauma - self.shake.decay * dt).max(0.0);
        let still = Viewpoint::default();
        let seen = self.shake.shake(still, 0, f64::from(self.shaken));
        let strength = here.cx.player_settings().camera_shake;
        let by = (seen.position - still.position).as_vec3() * strength * SHAKE_UNITS;
        here.set("shake_x", by.x);
        here.set("shake_y", by.y);
    }

    /// Writes the frame rate beside the rows that change it, as it's read again.
    fn show_rate(&mut self, here: &mut Here<'_>) {
        let rate = here.shared.rate.now;
        if std::mem::replace(&mut self.rate, rate) != rate && self.row.is_some_and(rates) {
            let note = format_args!("{:.0} frames a second now.", self.rate);
            here.ui.set_fmt(here.cx, "note", note);
        }
    }
}

/// Whether the panel beside `row` says the frame rate.
fn rates(row: Row) -> bool {
    use Setting::{MaxFps, ShowFps, Vsync};
    matches!(row, Row::Setting(Vsync | MaxFps | ShowFps))
}

/// What the panel and the footer say of a row.
#[derive(Default)]
struct Says {
    title: Cow<'static, str>,
    help: Cow<'static, str>,
    /// Why it can't be changed, or what came of a change.
    why: Cow<'static, str>,
    preview: &'static str,
    /// What confirm does, if anything.
    confirm: &'static str,
    /// Whether alt puts it back.
    resets: bool,
}

/// What the page's file shows beside `setting` to judge it by.
fn preview_of(setting: Setting) -> &'static str {
    match setting {
        Setting::Brightness => "brightness",
        Setting::PaperWhite => "white",
        Setting::ColorFilter => "colors",
        Setting::ReduceMotion => "motion",
        Setting::CameraShake => "shake",
        _ => "",
    }
}

fn reset_label(tab: Tab) -> &'static str {
    match tab {
        Tab::Display => "Reset display settings",
        Tab::Graphics => "Reset graphics settings",
        Tab::Audio => "Reset audio settings",
        Tab::Controls => "Reset all controls",
        Tab::Accessibility => "Reset accessibility settings",
        Tab::Game => "Reset game settings",
    }
}

fn reset_help(tab: Tab) -> &'static str {
    match tab {
        Tab::Display => {
            "Puts everything on this page back as it was at first. The window stays as it is."
        }
        Tab::Controls => {
            "Puts everything on this page back as it was at first, and every key and button."
        }
        _ => "Puts everything on this page back as it was at first.",
    }
}

/// Asks whether to reset `tab`. Its first answer does.
fn resets(tab: Tab) -> Question {
    Question {
        title: reset_label(tab).to_owned(),
        text: reset_help(tab).to_owned(),
        answers: vec!["Reset".to_owned(), "Cancel".to_owned()],
        first: 1,
        back: 1,
        wait: None,
        quits: false,
    }
}

/// Asks whether to keep a display that `changed`. Its first answer does, and silence takes it back,
/// as from a player who can't see it.
pub(super) fn keeps(changed: &str) -> Question {
    Question {
        title: changed.to_owned(),
        text: "Keep it like this? It goes back by itself.".to_owned(),
        answers: vec!["Keep".to_owned(), "Go back".to_owned()],
        first: 1,
        back: 1,
        wait: Some((KEEPS, 1)),
        quits: false,
    }
}
