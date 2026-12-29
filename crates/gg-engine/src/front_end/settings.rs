//! The settings: every one applied as it changes, and kept.
//!
//! Its rows are [`rows`](super::rows)' and the game's own, one that opens the player's bindings
//! ([`bindings`]), and on an HDR display one that walks through its picture again
//! ([`calibrate`](super::calibrate)). The page's file draws a list of them, and this writes it
//! whole as anything in it changes.
//!
//! - What changes the window waits until the player stops stepping, so that going from one size to
//!   another doesn't show those between.
//! - What could leave the player without a picture asks to be kept, and goes back by itself.
//! - In the launcher, what's the window's is the player's choice of the game's window, which asks
//!   nothing of the launcher's own.
//! - The output devices are listed as the page opens and every [`LISTS`] seconds while it's open, on
//!   the sound's thread, so one plugged in meanwhile shows.

pub(super) mod launcher;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::fmt::Write as _;
use std::sync::Arc;

pub(super) use launcher::Launcher;

use super::rows::{Lights, Screens, Setting, Shape, Tab, WindowAsk};
use super::screen::{Go, Here, Page, Question, Screen};
use super::{bindings, pause};
use crate::game_ui::{UiEvent, UiValue, key_of};
use crate::{Bus, Context, GameSetting, PlayerSettings};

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

/// How often the output devices are listed again while the page is open, in seconds.
const LISTS: f32 = 2.0;

/// The most steps of a slider that a held direction takes one at a time. It goes along a longer one
/// as fast.
const STEPS: f32 = 40.0;

/// How many repeats a held direction takes to go that fast.
const QUICKENS: f32 = 12.0;

/// A row of the page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Row {
    Setting(Setting),
    /// The game's own, by its place among them.
    Own(usize),
    /// The one that opens the player's bindings.
    Bindings,
    /// The one that sets the picture a step at a time, as a first run does.
    Calibrate,
    /// The one that resets the tab.
    Reset,
}

impl Row {
    /// The row whose control the page's file names `name`.
    fn named(name: &str) -> Option<Self> {
        let key = name.strip_prefix("row:")?;
        if key.starts_with(RESET) {
            return Some(Self::Reset);
        }
        if key == BINDINGS {
            return Some(Self::Bindings);
        }
        if key == CALIBRATE {
            return Some(Self::Calibrate);
        }
        if let Some(own) = key.strip_prefix("own") {
            return Some(Self::Own(own.parse().ok()?));
        }
        Setting::of_id(key).map(Self::Setting)
    }
}

/// What the key of [`Row::Reset`] starts with, before its tab's. So a tab's leaves with its rows.
const RESET: &str = "reset-";

/// The key of [`Row::Bindings`], and what it's called.
const BINDINGS: &str = "bindings";
const BINDINGS_LABEL: &str = "Key bindings";

/// The key of [`Row::Calibrate`], and what it's called.
const CALIBRATE: &str = "calibrate";
const CALIBRATE_LABEL: &str = "Calibrate display";

/// What the question that shows is about.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Asked {
    /// Whether to reset the tab.
    Reset,
    /// Whether to keep the window as it is. This takes it back.
    Window(WindowAsk),
    /// Whether to keep HDR on.
    Hdr,
    /// Whether to start the game again, on the GPU chosen.
    Restart,
}

#[derive(Default)]
pub(super) struct Settings {
    tab: Tab,
    /// The control that each tab was left on, the launcher's too.
    left: [Option<Arc<str>>; Tab::Launch as usize + 1],
    /// The control with the focus, and the row the panel is about. Over a tab that's still the row
    /// last focused.
    focused: Option<Arc<str>>,
    row: Option<Row>,
    /// The window as it is, and what the player stepped it to since, with how many seconds until
    /// that's asked of it.
    screens: Screens,
    stepped: Option<(WindowAsk, f32)>,
    /// What [`seen`] said as `screens` was read.
    seen: Seen,
    /// How many seconds until the output devices are listed again.
    listing: f32,
    /// How many seconds until `screens` is read again, after a window that was on its way.
    follows: Option<f32>,
    asked: Option<Asked>,
    /// The settings the rows were written with.
    written: Option<PlayerSettings>,
    /// The slider that moved, and how many seconds until it counts as at rest.
    moved: Option<(Row, f32)>,
    /// How often the direction that's held has repeated.
    repeats: u32,
    /// Whether the game has bindings, as the rows were written ([`bindings::any`]).
    binds: bool,
    /// The frame rate that the panel was last written by.
    rate: f32,
    /// The lights that the panel's pictures were last written by.
    lights: Option<Lights>,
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
        self.open_rows(here);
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
            }
        }
        self.listing -= dt;
        if self.listing <= 0.0 {
            here.cx.list_speakers();
            self.listing = LISTS;
        }
        let late = self.follows.take().map(|left| left - dt);
        let seen = seen(here.cx) != self.seen || late.is_some_and(|left| left <= 0.0);
        self.follows = late.filter(|&left| left > 0.0);
        if seen {
            self.look(here.cx);
        }
        let changed = self.written.as_ref() != Some(here.cx.player_settings())
            || bindings::any(here.cx) != self.binds;
        if changed || seen {
            self.write(here);
        } else if moves {
            self.explain(here);
        }
        self.settle(here, dt);
        self.show_lights(here);
        self.show_rate(here);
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
            Some(Asked::Restart) if yes => {
                // The next run reads the GPU from the settings as it starts.
                here.cx.keep_settings();
                if super::start_again(here.cx) {
                    return Go::Quit;
                }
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

/// The view's size, whether its display takes HDR, and how many times the output devices were
/// listed.
type Seen = ([u32; 2], bool, u64);

/// What says that the window or the devices may have changed, without asking the system.
fn seen(cx: &Context) -> Seen {
    let size = cx.view().map_or([0; 2], |view| view.size);
    (size, cx.hdr_supported(), cx.speakers_listed())
}

impl Settings {
    /// Opens on the rows of its tab, as the page does and the launcher.
    fn open_rows(&mut self, here: &mut Here<'_>) {
        // A pad's Start may have closed the page as it stood.
        self.leave(here);
        (self.stepped, self.moved, self.asked) = (None, None, None);
        here.cx.list_speakers();
        self.listing = LISTS;
        self.look(here.cx);
        self.show(here, self.tab, true);
    }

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

    /// Shows `tab`. With `focus`, the focus goes to the control the tab was left on, else to its
    /// first row that can be changed. The panel is about that row either way.
    fn show(&mut self, here: &mut Here<'_>, tab: Tab, focus: bool) {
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
        if focus {
            here.focus(&to);
        }
    }

    /// Leaves the tab that shows, noting where the focus was.
    fn leave(&mut self, here: &mut Here<'_>) {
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
            // A click leaves the focus on the tab, or the arrow, under the pointer. Moving it
            // would show the highlight away from the pointer until the pointer next moves.
            let pointed = here.cx.player.devices.pointing();
            self.show(here, tab, !pointed);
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
                Go::Ask(resets(reset_note(self.tab, self.binds)))
            }
            Some(Row::Bindings) => Go::To(Page::Bindings),
            Some(Row::Calibrate) => Go::To(Page::Calibrate),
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
            Row::Bindings | Row::Calibrate | Row::Reset => return Go::Stay,
        };
        if let Some(asks) = asks {
            // The launcher chooses the game's window, which nobody sees meanwhile, so it asks
            // nothing of its own and needs neither a rest nor a question.
            if here.cx.ui.front.launch.is_some() {
                asks.ask(here.cx);
                self.look(here.cx);
                self.write(here);
                return Go::Stay;
            }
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
        // The launcher's game starts on the GPU chosen anyway.
        let restarts = row == Row::Setting(Setting::Gpu)
            && self.screens.gpus.restarts(&settings)
            && here.cx.ui.front.again.is_some()
            && here.cx.ui.front.launch.is_none();
        if restarts {
            self.change(here, settings);
            self.asked = Some(Asked::Restart);
            return Go::Ask(restarts_now(pause::loses(here.cx)));
        }
        let tries_hdr = row == Row::Setting(Setting::Hdr) && settings.hdr;
        if tries_hdr {
            here.cx.try_settings(settings);
            self.write(here);
            self.asked = Some(Asked::Hdr);
            return Go::Ask(keeps("hdr"));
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
            Row::Bindings | Row::Calibrate | Row::Reset => 0.0,
        };
        let held = (self.repeats as f32 / QUICKENS).min(1.0);
        let most = (steps / STEPS).max(1.0);
        (1.0 + (most - 1.0) * held).round() as i32
    }

    /// Slides `row` to `fraction` of its way.
    fn slide(&mut self, here: &mut Here<'_>, row: Row, fraction: f32) {
        let mut settings = here.cx.player_settings().clone();
        let changed = match row {
            Row::Setting(setting) => setting.slide(fraction, &mut settings, &self.screens),
            Row::Own(at) => {
                Self::own(here, at).is_some_and(|own| own.slide(fraction, &mut settings))
            }
            Row::Bindings | Row::Calibrate | Row::Reset => false,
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
        Go::Ask(keeps(""))
    }

    /// Puts the focused row back as it is by default, if that changes it.
    fn reset_row(&mut self, here: &mut Here<'_>) {
        let mut settings = here.cx.player_settings().clone();
        let changed = match self.row {
            Some(Row::Setting(setting)) => setting.reset(&mut settings, &self.screens),
            Some(Row::Own(at)) => Self::own(here, at).is_some_and(|own| own.reset(&mut settings)),
            Some(Row::Bindings | Row::Calibrate | Row::Reset) | None => false,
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
            setting.reset(&mut settings, &self.screens);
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
        self.binds = bindings::any(here.cx);
        let game = here.shared.game.clone();
        here.set("tab", self.tab.id());
        here.set("clear", self.tab == Tab::Graphics);
        let (tab, text) = (self.tab, &mut self.text);
        let mut rows = here.list("rows");
        for (name, group) in tab.groups() {
            if !name.is_empty() {
                rows.item(&format!("{}/{name}", tab.id()))
                    .set("label", *name)
                    .set("shape", "heading");
            }
            for setting in group.iter().filter(|row| row.shows(&settings, &screens)) {
                text.clear();
                setting.write(&settings, &screens, text);
                rows.item(setting.id())
                    .set("label", setting.label())
                    .set("shape", setting.shape().id())
                    .set("text", &*text)
                    .set("fraction", setting.fraction(&settings, &screens))
                    .set("on", setting.on(&settings))
                    .set("enabled", setting.locked(&screens).is_none());
            }
            // After the settings it walks through.
            if group.contains(&Setting::Hdr) && screens.hdr {
                rows.item(CALIBRATE)
                    .set("label", CALIBRATE_LABEL)
                    .set("shape", "button")
                    .set("text", "");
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
        if tab == Tab::Controls && self.binds {
            rows.item("actions")
                .set("label", "Actions")
                .set("shape", "heading");
            rows.item(BINDINGS)
                .set("label", BINDINGS_LABEL)
                .set("shape", "button")
                .set("text", "");
        }
        rows.item(&format!("{RESET}{}", tab.id()))
            .set("label", RESET_LABEL)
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
                says.resets = setting.changed(&settings, &screens);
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
            Some(Row::Bindings) => {
                says.title = BINDINGS_LABEL.into();
                says.help = "Changes the keys and buttons for each action.".into();
                says.confirm = "Select";
            }
            Some(Row::Calibrate) => {
                says.title = CALIBRATE_LABEL.into();
                says.help = "Adjusts HDR and brightness one step at a time.".into();
                says.confirm = "Select";
            }
            Some(Row::Reset) => {
                says.title = RESET_LABEL.into();
                says.help = reset_help(self.tab, self.binds).into();
                says.confirm = "Select";
            }
            None => {}
        }
        here.set("title", &*says.title);
        here.set("help", &*says.help);
        here.set("why", &*says.why);
        here.set("preview", says.preview);
        self.show_lights(here);
        here.set("confirm", says.confirm);
        here.set("alt", if says.resets { "Reset" } else { "" });
        here.ui.set(here.cx, "note", &*self.text);
    }

    /// Writes what `setting` comes to on this machine, where its value doesn't say.
    fn note(&mut self, cx: &Context, setting: Setting, screens: &Screens) {
        let text = &mut self.text;
        let written = match setting {
            Setting::RenderScale => {
                let size = cx.view().map_or([0; 2], |view| view.size);
                let scale = cx.player_settings().render_scale_on(screens.dense);
                let [width, height] = size.map(|side| (side as f32 * scale).round());
                write!(text, "Renders at {width} × {height}.")
            }
            Setting::Gpu if !screens.gpus.in_use.is_empty() => {
                write!(text, "In use: {}", screens.gpus.in_use)
            }
            Setting::Display => match screens.monitors.get(screens.monitor) {
                Some(monitor) => {
                    let name = monitor.name.as_deref().unwrap_or("Monitor");
                    let [width, height] = monitor.size;
                    let rate = monitor.refresh_rate;
                    let rate = rate.map_or(String::new(), |rate| format!(", {rate} Hz"));
                    write!(text, "{name}, {width} × {height}{rate}")
                }
                None => Ok(()),
            },
            _ if rates(Row::Setting(setting)) && self.rate > 0.0 => {
                write!(text, "Current: {:.0} FPS", self.rate)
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
            _ => {}
        }
    }

    /// Writes the lights of the pictures HDR is set by, as they change: with the settings, and with
    /// the screen's brightness where the OS says the display's peak.
    fn show_lights(&mut self, here: &mut Here<'_>) {
        let lights = Lights::read(here.cx);
        if self.lights.replace(lights) != Some(lights) {
            lights.set(here);
        }
    }

    /// Writes the frame rate beside the rows that change it, as it's read again.
    fn show_rate(&mut self, here: &mut Here<'_>) {
        let rate = here.shared.rate.now;
        if std::mem::replace(&mut self.rate, rate) != rate && self.row.is_some_and(rates) {
            let note = format_args!("Current: {:.0} FPS", self.rate);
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
        Setting::Hdr => "hdr",
        Setting::Peak => "peak",
        Setting::PaperWhite => "white",
        Setting::ColorFilter => "colors",
        _ => "",
    }
}

/// What [`Row::Reset`] is called, on every tab.
const RESET_LABEL: &str = "Reset to defaults";

/// What resetting `tab` does, in a game that has `bindings` or not, for the panel.
fn reset_help(tab: Tab, bindings: bool) -> &'static str {
    match tab {
        Tab::Display => "Resets this page. Window settings stay as they are.",
        Tab::Controls if bindings => "Resets this page and all key bindings.",
        _ => "Resets all settings on this page.",
    }
}

/// What the question to reset `tab` adds, if anything: what's reset beyond the page, or kept on it.
fn reset_note(tab: Tab, bindings: bool) -> &'static str {
    match tab {
        Tab::Display => "Window settings stay as they are.",
        Tab::Controls if bindings => "Resets this page and all key bindings.",
        _ => "",
    }
}

/// Asks whether to reset to defaults, with `text` under the question. Its first answer does.
pub(super) fn resets(text: &str) -> Question {
    Question {
        title: "Reset to defaults?".to_owned(),
        text: text.to_owned(),
        answers: vec!["Reset".to_owned(), "Cancel".to_owned()],
        first: 1,
        back: 1,
        wait: None,
        quits: false,
        picture: "",
    }
}

/// Asks whether to start the game again now, to render on the GPU chosen, saying what that `loses`
/// if anything. Its first answer does.
fn restarts_now(loses: Option<&str>) -> Question {
    let after = "The game uses the new GPU after a restart.";
    Question {
        title: "Restart now?".to_owned(),
        text: loses.map_or(after.to_owned(), |loses| format!("{after} {loses}")),
        answers: vec!["Restart".to_owned(), "Later".to_owned()],
        first: 1,
        back: 1,
        wait: None,
        quits: false,
        picture: "",
    }
}

/// Asks whether to keep a display that changed, beside `picture` ([`Question::picture`]). Its first
/// answer does, and silence takes it back, as from a player who can't see it.
pub(super) fn keeps(picture: &'static str) -> Question {
    Question {
        title: "Keep these settings?".to_owned(),
        text: String::new(),
        answers: vec!["Keep".to_owned(), "Revert".to_owned()],
        first: 1,
        back: 1,
        wait: Some((KEEPS, 1)),
        quits: false,
        picture,
    }
}
