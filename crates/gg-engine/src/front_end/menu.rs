//! The title over the live scene, and the main menu it turns into.
//!
//! One file shows both, so the title glides to its place over the entries.

use std::sync::Arc;

use super::flow::Stage;
use super::screen::{Cue, Go, Here, Page, Question, Screen, is_press};
use super::there;
use crate::Event;
use crate::game_ui::{UiEvent, key_of};

#[derive(Default)]
pub(super) struct Menu {
    asked: Asked,
}

/// What the question asked is about.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Asked {
    #[default]
    Quit,
    NewGame,
    /// Nothing: it tells of files that couldn't be read.
    Unread,
}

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
        let continues = continued(here).is_some();
        let play = if continues { "New game" } else { "Play" };
        // A list of levels alone is a gallery, which the player picks from.
        let plays = !levels || game.start.is_some();
        let entries = [
            ("continue", "Continue", continues),
            ("play", play, plays),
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
            Some("continue") => continued(here).map_or(Go::Stay, Go::Play),
            Some("play") if continued(here).is_some() => {
                self.asked = Asked::NewGame;
                Go::Ask(starts_over())
            }
            Some("play") => play(here),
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
        if stage != "menu" {
            return Go::Stay;
        }
        match here.cx.ui.front.unread.take() {
            unread if unread.is_empty() => Go::Stay,
            unread => {
                self.asked = Asked::Unread;
                Go::Ask(tells(&unread))
            }
        }
    }

    fn answered(&mut self, here: &mut Here<'_>, answer: usize) -> Go {
        match (std::mem::take(&mut self.asked), answer) {
            (Asked::NewGame, 0) => play(here),
            (Asked::Quit, 0) => Go::Quit,
            _ => Go::Stay,
        }
    }
}

/// Plays the game from its start.
fn play(here: &Here<'_>) -> Go {
    match here.shared.start.clone() {
        Some(start) => Go::Play(start),
        None => Go::Resume,
    }
}

/// The scene that Continue opens, in a game that has it, unless an update took the scene away.
fn continued(here: &Here<'_>) -> Option<Arc<str>> {
    let last = here.cx.continues().filter(|_| here.shared.game.continues)?;
    there(here.cx)(last).then(|| last.into())
}

/// Tells what couldn't be `unread` of what earlier runs kept, and whether a backup is used
/// ([`Front::unread`](super::Front::unread)).
fn tells(unread: &[(String, bool)]) -> Question {
    let tell = |(what, backup): &(String, bool)| {
        let instead = match backup {
            true => "loaded a backup",
            false => "no backup found",
        };
        format!("{what}: {instead}")
    };
    let text: Vec<String> = unread.iter().map(tell).collect();
    Question {
        title: "Some save files couldn't be loaded".to_owned(),
        text: text.join("\n"),
        answers: vec!["OK".to_owned()],
        first: 0,
        back: 0,
        wait: None,
        quits: false,
        picture: "",
    }
}

/// Asks whether to play from the start, where Continue would go on. Its first answer does.
fn starts_over() -> Question {
    Question {
        title: "Start a new game?".to_owned(),
        text: "Your current progress will be lost.".to_owned(),
        answers: vec!["New game".to_owned(), "Cancel".to_owned()],
        first: 1,
        back: 1,
        wait: None,
        quits: false,
        picture: "",
    }
}

/// Asks whether to end the run. Its first answer does.
pub(super) fn quits() -> Question {
    Question {
        title: "Quit to desktop?".to_owned(),
        text: String::new(),
        answers: vec!["Quit".to_owned(), "Cancel".to_owned()],
        first: 1,
        back: 1,
        wait: None,
        quits: true,
        picture: "",
    }
}
