//! What a first run asks before the title: what decides whether the rest can be seen and heard
//! ([`FIRST`]). One press of Continue, which has the focus, takes it all as it is.

use super::rows::{FIRST, Screens, Setting};
use super::screen::{Go, Here, Screen};
use super::settings::keeps;
use crate::game_ui::{UiEvent, UiValue, number_of};

/// What the panel says of the preset, which nobody has chosen yet.
const PICKED: &str = "How much the picture shows, and how fast it runs. This one was picked by timing \
                      your machine.";

#[derive(Default)]
pub(super) struct First {
    screens: Screens,
    /// What the panel is about.
    about: Option<Setting>,
    /// The settings the rows were last written by.
    written: Option<crate::PlayerSettings>,
    /// Room for a row's value in words.
    value: String,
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
        let mut rows = here.list("rows");
        for (key, setting) in (0_u32..).zip(FIRST) {
            if !setting.shows(&settings, &self.screens) {
                continue;
            }
            self.value.clear();
            setting.write(&settings, &self.screens, &mut self.value);
            (rows.item(key))
                .set("label", setting.label())
                .set("shape", setting.shape().id())
                .set("text", &*self.value)
                .set("fraction", setting.fraction(&settings))
                .set("on", setting.on(&settings));
        }
        self.written = Some(settings);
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
        let asks = setting == Setting::Hdr && settings.hdr;
        here.cx.try_settings(settings);
        self.fill(here);
        match asks {
            true => Go::Ask(keeps("HDR is on")),
            false => Go::Stay,
        }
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
        self.look(here);
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Pressed(name) if &**name == "continue" => {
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
                self.change(here, name, |setting, to, _| setting.slide(*along, to))
            }
            _ => Go::Stay,
        }
    }

    fn update(&mut self, here: &mut Here<'_>, _dt: f32) -> Go {
        // The window may have gone to a display that takes HDR, or to one that doesn't.
        if here.cx.hdr_supported() != self.screens.hdr {
            self.look(here);
        }
        // The graphics may still be picked.
        if self.written.as_ref() != Some(here.cx.player_settings()) {
            self.fill(here);
        }
        // Continue is the last look at the picture, so it shows what brightness is set by.
        let focused = here.ui.focused(here.cx);
        let about = focused.and_then(|name| setting_of(&name));
        let about = about.unwrap_or(Setting::Brightness);
        if self.about.replace(about) != Some(about) {
            here.set("about", about.label());
            here.set(
                "help",
                match about {
                    Setting::Preset => PICKED,
                    about => about.help(),
                },
            );
            let shows = match about {
                Setting::Brightness | Setting::Hdr => "marks",
                Setting::ColorFilter => "colors",
                _ => "none",
            };
            here.set("shows", shows);
        }
        Go::Stay
    }

    fn answered(&mut self, here: &mut Here<'_>, answer: usize) -> Go {
        if answer != 0 {
            let mut settings = here.cx.player_settings().clone();
            settings.hdr = false;
            here.cx.try_settings(settings);
            self.fill(here);
        }
        Go::Stay
    }

    fn rests(&self) -> bool {
        false
    }
}
