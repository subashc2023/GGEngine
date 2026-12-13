//! The launcher: what a player picks before the game starts, on the settings' rows of
//! [`Tab::Launch`]. Each applies as it changes, as in the settings, with the same questions.
//!
//! Play goes on to the boot. Where the player chose another GPU than the one in use, it starts the
//! game again instead, which goes on past the launcher on that GPU.

use super::Settings;
use crate::front_end::rows::Tab;
use crate::front_end::screen::{Go, Here, Screen};
use crate::game_ui::UiEvent;

pub(in crate::front_end) struct Launcher {
    /// The rows, as the settings page has them.
    rows: Settings,
}

impl Default for Launcher {
    fn default() -> Self {
        let rows = Settings {
            tab: Tab::Launch,
            ..Settings::default()
        };
        Self { rows }
    }
}

impl Launcher {
    /// Plays. A window the player stepped to is asked about first.
    fn play(&mut self, here: &mut Here<'_>) -> Go {
        if self.rows.stepped.is_some() {
            return self.rows.ask_window(here);
        }
        // The game started again reads them as it starts.
        here.cx.keep_settings();
        let restarts = (here.cx.ui.front.gpus).restarts(here.cx.player_settings());
        if restarts && crate::front_end::start_again(here.cx) {
            return Go::Quit;
        }
        Go::Boot
    }
}

impl Screen for Launcher {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../../assets/front_end/launcher.ui");
        ("ui/front_end/launcher.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        let game = here.shared.game.clone();
        here.set("game", &*game.title);
        self.rows.open_rows(here);
        // Most players only start the game.
        here.focus("play");
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Pressed(name) if &**name == "play" => self.play(here),
            UiEvent::Pressed(name) if &**name == "quit" => Go::Quit,
            // It has one tab, and no page under it to go back to.
            UiEvent::Next(_) | UiEvent::Back => Go::Stay,
            event => self.rows.on(here, event),
        }
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        let go = self.rows.update(here, dt);
        // Over Play and Quit, the footer says what they do, not what the last row did.
        let focused = here.ui.focused(here.cx);
        if !focused.is_some_and(|name| name.starts_with("row:")) {
            here.set("confirm", "Select");
            here.set("alt", "");
        }
        go
    }

    fn answered(&mut self, here: &mut Here<'_>, answer: usize) -> Go {
        self.rows.answered(here, answer)
    }

    fn rests(&self) -> bool {
        false
    }
}
