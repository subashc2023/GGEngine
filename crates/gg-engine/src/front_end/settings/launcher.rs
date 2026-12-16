//! The launcher: what a player picks before the game starts, on the settings' rows of
//! [`Tab::Launch`], in a run of its own that loads nothing of the game
//! ([`App::launches`](crate::App::launches)).
//!
//! Play keeps them and ends the run, which then starts the game ([`launch`](crate::launch)).

use super::Settings;
use crate::front_end::rows::Tab;
use crate::front_end::screen::{Go, Here, Screen};
use crate::game_ui::UiEvent;
use crate::{Event, MouseButton};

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
    /// Plays: the game starts as the launcher's run ends, and reads them as it starts.
    fn play(here: &mut Here<'_>) -> Go {
        here.cx.keep_settings();
        if let Some(launch) = &mut here.cx.ui.front.launch {
            launch.plays = true;
        }
        Go::Quit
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

    /// A press of the main button on the title bar, off its buttons, moves the window. The window
    /// moves only while that press is still held, so it's asked as the press comes.
    fn raw(&mut self, here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        let Event::MouseButton {
            button: MouseButton::Left,
            pressed: true,
        } = event
        else {
            return None;
        };
        let on_bar = here.ui.pointer_in(here.cx, "bar") && here.ui.hovered(here.cx).is_none();
        if !on_bar {
            return None;
        }
        #[cfg(test)]
        {
            here.cx.ui.front.drags += 1;
        }
        if let Some(window) = here.cx.window() {
            window.drag();
        }
        Some(Go::Stay)
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Pressed(name) if &**name == "play" => Self::play(here),
            // The window's Close: the launcher has no Quit of its own.
            UiEvent::Pressed(name) if &**name == "close" => Go::Quit,
            UiEvent::Pressed(name) if &**name == "minimize" => {
                if let Some(window) = here.cx.window() {
                    window.minimize();
                }
                Go::Stay
            }
            // It has one tab, and no page under it to go back to.
            UiEvent::Next(_) | UiEvent::Back => Go::Stay,
            event => self.rows.on(here, event),
        }
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        let go = self.rows.update(here, dt);
        // Over Play and the window's buttons, the footer says what they do, not what the last row
        // did.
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
