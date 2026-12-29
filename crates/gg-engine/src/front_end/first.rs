//! What a first run asks before the title: what decides whether the rest can be seen and heard
//! ([`FIRST`]). One press of Continue, which has the focus, takes it all as it is.
//!
//! On a display that takes HDR, the picture is set first, a step at a time
//! ([`calibrate`](super::calibrate)). This page then has no row for it.

use super::rows::{FIRST, Screens, Setting};
use super::screen::{Go, Here, Page, Screen};
use crate::game_ui::{UiEvent, UiValue, number_of};

/// What the panel says of the preset while it's the one that the run's timing picks.
const PICKED: &str = "Sets every graphics option except resolution. Recommended for your hardware.";

#[derive(Default)]
pub(super) struct First {
    screens: Screens,
    /// What the panel is about, and what it says of it.
    about: Option<(Setting, &'static str)>,
    /// The settings the rows were last written by.
    written: Option<crate::PlayerSettings>,
    /// Whether the preset is the one that the run's timing picks, not one the player chose.
    picked: bool,
    /// Room for a row's value in words.
    value: String,
    /// Whether the picture's steps have opened, which they do once.
    calibrated: bool,
}

impl First {
    /// Reads what the window and its display are, and writes the rows by that.
    fn look(&mut self, here: &mut Here<'_>) {
        self.screens = Screens::read(here.cx);
        self.screens.hdr = here.cx.hdr_supported();
        self.fill(here);
    }

    /// Writes the rows as the settings are.
    fn fill(&mut self, here: &mut Here<'_>) {
        let settings = here.cx.player_settings().clone();
        self.picked = here.cx.ui.front.tunes && !Setting::Preset.changed(&settings, &self.screens);
        let mut rows = here.list("rows");
        for (key, setting) in (0_u32..).zip(FIRST) {
            if !self.asks(setting, &settings) {
                continue;
            }
            self.value.clear();
            setting.write(&settings, &self.screens, &mut self.value);
            (rows.item(key))
                .set("label", setting.label())
                .set("shape", setting.shape().id())
                .set("text", &*self.value)
                .set("fraction", setting.fraction(&settings, &self.screens))
                .set("on", setting.on(&settings));
        }
        self.written = Some(settings);
    }

    /// Whether the page has a row for `setting`. HDR is set in the picture's steps alone, and so is
    /// brightness on a display that takes HDR. The render scale has one where the first run lowered
    /// it.
    fn asks(&self, setting: Setting, settings: &crate::PlayerSettings) -> bool {
        match setting {
            Setting::Hdr => false,
            Setting::Brightness => !self.screens.hdr,
            Setting::RenderScale => settings.picked_render_scale.is_some(),
            setting => setting.shows(settings, &self.screens),
        }
    }

    /// Changes the setting of row `name` by `does`, which says whether it changed anything.
    ///
    /// Nothing is kept until Continue. So a run that ends before it, such as one whose display
    /// shows nothing in HDR, asks all of it again.
    fn change(
        &mut self,
        here: &mut Here<'_>,
        name: &str,
        does: impl FnOnce(Setting, &mut crate::PlayerSettings, &Screens) -> bool,
    ) -> Go {
        let Some(setting) = setting_of(name) else {
            return Go::Stay;
        };
        let mut settings = here.cx.player_settings().clone();
        if !does(setting, &mut settings, &self.screens) {
            return Go::Stay;
        }
        here.cx.try_settings(settings);
        self.fill(here);
        Go::Stay
    }
}

/// The setting of the row named `name`.
fn setting_of(name: &str) -> Option<Setting> {
    FIRST.get(number_of::<usize>(name)?).copied()
}

impl Screen for First {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/first.ui");
        ("ui/front_end/first.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        self.calibrated = false;
        self.look(here);
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Pressed(name) if &**name == "continue" => {
                here.cx.ui.front.settings.first_run = false;
                here.cx.keep_settings();
                Go::Back
            }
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
        // The window may have gone to a display that takes HDR, or to one that doesn't.
        if here.cx.hdr_supported() != self.screens.hdr {
            self.look(here);
        }
        if self.screens.hdr && !std::mem::replace(&mut self.calibrated, true) {
            return Go::To(Page::Calibrate);
        }
        // The graphics may still be picked.
        if self.written.as_ref() != Some(here.cx.player_settings()) {
            self.fill(here);
        }
        // Continue is the last look at the picture, so it shows what brightness is set by, where
        // this page sets it.
        let focused = here.ui.focused(here.cx);
        let about = focused.and_then(|name| setting_of(&name));
        let about = about.unwrap_or(match self.screens.hdr {
            true => Setting::Preset,
            false => Setting::Brightness,
        });
        let help = match about {
            Setting::Preset if self.picked => PICKED,
            about => about.help(),
        };
        if self.about.replace((about, help)) != Some((about, help)) {
            here.set("about", about.label());
            here.set("help", help);
            let shows = match about {
                Setting::Brightness => "marks",
                Setting::ColorFilter => "colors",
                _ => "none",
            };
            here.set("shows", shows);
        }
        Go::Stay
    }

    fn rests(&self) -> bool {
        false
    }
}
