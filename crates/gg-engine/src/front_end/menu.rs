//! The title over the live scene, and the main menu it turns into.
//!
//! One file shows both, so the title glides to its place over the entries.

use super::flow::Stage;
use super::screen::{Cue, Go, Here, Page, Question, Screen, is_press};
use crate::Event;
use crate::game_ui::{UiEvent, key_of};

pub(super) struct Menu;

impl Screen for Menu {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/menu.ui");
        ("ui/front_end/menu.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        let game = here.shared.game.clone();
        here.set("title", &*game.title);
        here.set("stage", "none");
        let levels = !here.shared.levels.is_empty();
        let entries = [
            ("play", "Play", !levels),
            ("levels", &game.called[1], levels),
            ("settings", "Settings", true),
            ("credits", "Credits", !game.credits.is_empty()),
            ("quit", "Quit", true),
        ];
        let mut list = here.list("entries");
        for (key, label, _) in entries.into_iter().filter(|&(.., there)| there) {
            list.item(key).set("label", label);
        }
    }

    fn returned(&mut self, here: &mut Here<'_>) {
        here.set("glides", false);
    }

    fn raw(&mut self, here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        if here.shared.stage() != Stage::Title {
            return None;
        }
        if !is_press(event) {
            return Some(Go::Stay);
        }
        here.shared.cues.play(here.cx, Cue::Start);
        here.set("glides", true);
        Some(Go::Menu)
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        let name = match event {
            UiEvent::Back => return Go::Title,
            UiEvent::Pressed(name) => name,
            _ => return Go::Stay,
        };
        match key_of(name) {
            Some("play") => match here.shared.start.clone() {
                Some(start) => Go::Play(start),
                None => Go::Resume,
            },
            Some("levels") => Go::To(Page::Levels),
            Some("settings") => Go::To(Page::Settings),
            Some("credits") => Go::To(Page::Credits),
            Some("quit") => Go::Ask(quits()),
            _ => Go::Stay,
        }
    }

    fn update(&mut self, here: &mut Here<'_>, _dt: f32) -> Go {
        // In the dark of a scene that loads, the title waits, so that it's seen to arrive.
        let stage = match here.shared.stage() {
            Stage::Title if here.shared.travels() => "none",
            Stage::Title => "title",
            _ => "menu",
        };
        here.set("stage", stage);
        Go::Stay
    }

    fn answered(&mut self, _here: &mut Here<'_>, answer: usize) -> Go {
        match answer {
            0 => Go::Quit,
            _ => Go::Stay,
        }
    }
}

/// Asks whether to end the run. Its first answer does.
pub(super) fn quits() -> Question {
    Question {
        title: "Quit to the desktop?".to_owned(),
        text: String::new(),
        answers: vec!["Quit".to_owned(), "Stay".to_owned()],
        first: 1,
        back: 1,
        wait: None,
        quits: true,
    }
}
