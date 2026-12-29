//! What a first run on an HDR display sets its picture by, before the rest of what it asks
//! ([`first`](super::first)): HDR, then the peak, the paper white and brightness, a step each.
//! Settings opens it too, as Calibrate display.
//!
//! - Each step shows the picture its setting is judged by, which its file draws through what the
//!   setting changes.
//! - Continue takes a step as it is. Back goes to the step before, and from Settings' first step
//!   back to Settings.
//! - HDR left off skips the peak and the paper white, which change nothing then. So does a display
//!   whose peak the OS says ([`Context::display_peak`](crate::Context::display_peak)), for the
//!   peak.
//! - A first run starts the peak and the paper white from what the OS says of the display
//!   ([`Context::display_light`](crate::Context::display_light)), so a player may only confirm
//!   them. One the player set before it, as in a first start that opened in play, stays.
//! - While the peak's picture shows, the display is told its own peak
//!   ([`Tells::Display`](crate::Tells::Display)).
//! - A first run keeps nothing until its own Continue, like the rest of what it asks. From
//!   Settings, each step is kept as it's set, and HDR once the player says to keep it. So no way
//!   out of the page, such as a pad's Start, loses any.

use super::rows::{Lights, Screens, Setting};
use super::screen::{Go, Here, Page, Screen};
use super::settings::keeps;
use crate::PlayerSettings;
use crate::game_ui::{UiEvent, UiValue};

/// The steps, in order.
const STEPS: [Setting; 4] = [
    Setting::Hdr,
    Setting::Peak,
    Setting::PaperWhite,
    Setting::Brightness,
];

#[derive(Default)]
pub(super) struct Calibrate {
    /// The step that shows, among [`STEPS`].
    step: usize,
    /// Whether a first run opened it, not Settings.
    first: bool,
    screens: Screens,
    /// The settings and the pictures' lights that the step was last written by.
    written: Option<(PlayerSettings, Lights)>,
    /// Room for the row's value in words.
    value: String,
}

impl Calibrate {
    fn setting(&self) -> Setting {
        STEPS[self.step]
    }

    /// The step after `from` that has something to set, or the one before it. `None` past either
    /// end.
    fn next(&self, here: &Here<'_>, from: usize, forward: bool) -> Option<usize> {
        let settings = here.cx.player_settings();
        let shows = |&step: &usize| {
            let setting = STEPS[step];
            setting == Setting::Brightness || setting.shows(settings, &self.screens)
        };
        match forward {
            true => (from + 1..STEPS.len()).find(shows),
            false => (0..from).rev().find(shows),
        }
    }

    /// Reads the display, and shows the step by it.
    fn look(&mut self, here: &mut Here<'_>) {
        self.screens = Screens::read(here.cx);
        self.screens.hdr = here.cx.hdr_supported();
        self.screens.peak = here.cx.display_peak();
        self.screens.light = here.cx.display_light();
        self.write(here);
    }

    /// Starts the peak and the paper white from what the OS says of the display, each unless the
    /// player set it.
    fn start_from_display(&mut self, here: &mut Here<'_>) {
        let mut settings = here.cx.player_settings().clone();
        // By a display that the OS says nothing of, only what the player set has changed.
        let untold = Screens::default();
        let started = [Setting::Peak, Setting::PaperWhite].map(|setting| {
            !setting.changed(&settings, &untold) && setting.reset(&mut settings, &self.screens)
        });
        if started.contains(&true) {
            here.cx.try_settings(settings);
            self.write(here);
        }
    }

    /// Shows step `step`, with the focus on its row.
    fn go(&mut self, here: &mut Here<'_>, step: usize) {
        self.step = step;
        self.write(here);
        here.focus("row");
    }

    /// Writes the step as the settings are.
    fn write(&mut self, here: &mut Here<'_>) {
        let settings = here.cx.player_settings().clone();
        let setting = self.setting();
        let step = match setting {
            Setting::Hdr => "hdr",
            Setting::Peak => "peak",
            Setting::PaperWhite => "white",
            _ => "brightness",
        };
        self.value.clear();
        setting.write(&settings, &self.screens, &mut self.value);
        here.set("step", step);
        // The peak and brightness are set against black. The others are judged over the scene.
        here.set(
            "scene",
            matches!(setting, Setting::Hdr | Setting::PaperWhite),
        );
        here.set("help", setting.help());
        here.set("label", setting.label());
        here.set("shape", setting.shape().id());
        here.set("text", &*self.value);
        here.set("fraction", setting.fraction(&settings, &self.screens));
        here.set("on", setting.on(&settings));
        let back = !self.first || self.next(here, self.step, false).is_some();
        here.set("back", if back { "Back" } else { "" });
        let lights = Lights::read(here.cx);
        lights.set(here);
        self.written = Some((settings, lights));
    }

    /// Changes the step's setting by `does`, which says whether it changed anything.
    fn change(
        &mut self,
        here: &mut Here<'_>,
        name: &str,
        does: impl FnOnce(Setting, &mut PlayerSettings, &Screens) -> bool,
    ) -> Go {
        if name != "row" {
            return Go::Stay;
        }
        let setting = self.setting();
        let mut settings = here.cx.player_settings().clone();
        if !does(setting, &mut settings, &self.screens) {
            return Go::Stay;
        }
        let asks = setting == Setting::Hdr && settings.hdr;
        match self.first || asks {
            true => here.cx.try_settings(settings),
            false => here.cx.set_player_settings(settings),
        }
        self.write(here);
        match asks {
            true => Go::Ask(keeps("hdr")),
            false => Go::Stay,
        }
    }
}

impl Screen for Calibrate {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/calibrate.ui");
        ("ui/front_end/calibrate.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        self.first = here.shared.opener == Some(Page::First);
        self.step = 0;
        self.look(here);
        if self.first {
            self.start_from_display(here);
        }
        here.focus("row");
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Pressed(name) if &**name == "continue" => {
                match self.next(here, self.step, true) {
                    Some(step) => self.go(here, step),
                    None => return Go::Back,
                }
                Go::Stay
            }
            UiEvent::Back => match self.next(here, self.step, false) {
                Some(step) => {
                    self.go(here, step);
                    Go::Stay
                }
                None if self.first => Go::Stay,
                None => Go::Back,
            },
            UiEvent::Stepped { name, by, repeat } => self.change(here, name, |setting, to, on| {
                setting.step(*by, !repeat, to, on).0
            }),
            UiEvent::Changed(name, UiValue::On(_)) => self.change(here, name, |setting, to, on| {
                setting.step(1, true, to, on).0
            }),
            UiEvent::Changed(name, UiValue::Number(along)) => {
                self.change(here, name, |setting, to, on| setting.slide(*along, to, on))
            }
            _ => Go::Stay,
        }
    }

    fn update(&mut self, here: &mut Here<'_>, _dt: f32) -> Go {
        // The window may have gone to a display that takes no HDR, which has only brightness to
        // set. The first run's page shows that itself, and so does Settings.
        if !here.cx.hdr_supported() {
            return Go::Back;
        }
        // The window may have gone to another monitor, whose light the OS says otherwise.
        if here.cx.display_peak().is_some() != self.screens.peak.is_some()
            || here.cx.display_light() != self.screens.light
        {
            self.look(here);
            if !self
                .setting()
                .shows(here.cx.player_settings(), &self.screens)
            {
                self.go(here, 0);
            }
        }
        // The graphics may still be picked. The peak follows the screen's brightness where the OS
        // says it, frame by frame as the OS eases it, so that writes the lights alone.
        let lights = Lights::read(here.cx);
        match &mut self.written {
            Some((settings, written)) if settings == here.cx.player_settings() => {
                if std::mem::replace(written, lights) != lights {
                    lights.set(here);
                }
            }
            _ => self.write(here),
        }
        Go::Stay
    }

    fn answered(&mut self, here: &mut Here<'_>, answer: usize) -> Go {
        let mut settings = here.cx.player_settings().clone();
        settings.hdr = answer == 0;
        here.cx.try_settings(settings);
        if !self.first {
            here.cx.keep_settings();
        }
        self.write(here);
        Go::Stay
    }

    fn rests(&self) -> bool {
        false
    }

    fn shows_peak(&self) -> bool {
        self.setting() == Setting::Peak
    }
}
