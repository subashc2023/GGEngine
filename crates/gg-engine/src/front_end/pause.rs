//! The pause menu, over the held world. In a session, whose world runs on, it says so.

use super::menu::quits;
use super::over_play::show_controls;
use super::screen::{Go, Here, Page, Question, Screen};
use super::{FrontEnd, Level};
use crate::game_ui::{UiEvent, key_of};
use crate::{Context, InputDevice};

/// What the player chose and is asked about.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Asked {
    Restart,
    Next,
    Levels,
    Home,
    Quit,
}

#[derive(Default)]
pub(super) struct Pause {
    asked: Option<Asked>,
    /// The device that the level's controls were shown for.
    device: InputDevice,
}

impl Screen for Pause {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/pause.ui");
        ("ui/front_end/pause.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        let alone = !here.cx.networked();
        let (cx, shared) = (&mut *here.cx, &*here.shared);
        let game = shared.game.clone();
        let level = shared.level().map(|(_, level)| level);
        (here.ui).set(cx, "name", level.map_or("", |level| &*level.name));
        (here.ui).set(cx, "group", level.map_or("", |level| &*level.group));
        here.ui.set(cx, "session", !alone);
        self.device = cx.input_device();
        show_controls(cx, here.ui, level.unwrap_or(&Level::default()));
        // A scene changed in a session changes for everyone in it, so those entries leave it first
        // or aren't there.
        let entries = [
            ("resume", "Resume", true),
            ("restart", "Restart", alone && shared.scene().is_some()),
            ("next", &next_called(&game), alone && next(here).is_some()),
            ("settings", "Settings", true),
            ("levels", &game.called[1], !shared.levels.is_empty()),
            ("home", "Main menu", true),
            ("quit", "Quit", true),
        ];
        let mut list = here.list("entries");
        for (key, label, _) in entries.into_iter().filter(|&(.., there)| there) {
            list.item(key).set("label", label);
        }
        drop(list);
        here.focus("entry:resume");
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        let name = match event {
            UiEvent::Back => return Go::Resume,
            UiEvent::Pressed(name) => name,
            _ => return Go::Stay,
        };
        let asked = match key_of(name) {
            Some("resume") => return Go::Resume,
            Some("settings") => return Go::To(Page::Settings),
            Some("restart") => Asked::Restart,
            Some("next") => Asked::Next,
            Some("levels") => Asked::Levels,
            Some("home") => Asked::Home,
            Some("quit") => Asked::Quit,
            _ => return Go::Stay,
        };
        match question(here, asked) {
            Some(question) => {
                self.asked = Some(asked);
                Go::Ask(question)
            }
            None => go(here, asked),
        }
    }

    fn update(&mut self, here: &mut Here<'_>, _: f32) -> Go {
        here.set("lost_pad", here.shared.lost_pad);
        let device = here.cx.input_device();
        if std::mem::replace(&mut self.device, device) != device
            && let Some((_, level)) = here.shared.level()
        {
            show_controls(here.cx, here.ui, level);
        }
        Go::Stay
    }

    fn answered(&mut self, here: &mut Here<'_>, answer: usize) -> Go {
        match self.asked.take() {
            Some(asked) if answer == 0 => go(here, asked),
            _ => Go::Stay,
        }
    }

    fn blur(&self) -> f32 {
        1.0
    }
}

/// The scene of the level after the one that plays, unless that's locked.
fn next(here: &Here<'_>) -> Option<std::sync::Arc<str>> {
    let (at, _) = here.shared.level()?;
    let next = here.shared.levels.get(at + 1)?;
    (!here.cx.locked(next)).then(|| next.scene.as_str().into())
}

/// The entry that plays it.
fn next_called(game: &FrontEnd) -> String {
    format!("Next {}", game.called[0].to_lowercase())
}

/// What leaving the level or ending the run would lose, if anything, as its question says it.
pub(super) fn loses(cx: &Context) -> Option<&'static str> {
    match (cx.networked(), cx.unsaved()) {
        (true, _) => Some("You'll leave the session."),
        (false, true) => Some("Unsaved progress will be lost."),
        (false, false) => None,
    }
}

/// What's asked before `asked` is done, if anything would be lost by it. Quitting always asks. The
/// first answer does it.
fn question(here: &Here<'_>, asked: Asked) -> Option<Question> {
    let loses = loses(here.cx);
    if asked == Asked::Quit {
        let quits = quits();
        let text = loses.map_or(quits.text, str::to_owned);
        return Some(Question { text, ..quits });
    }
    let game = &here.shared.game;
    let (title, does) = match asked {
        Asked::Restart => ("Restart".to_owned(), "Restart"),
        Asked::Next => (next_called(game), "Continue"),
        Asked::Levels => (game.called[1].clone(), "Leave"),
        Asked::Home | Asked::Quit => ("Main menu".to_owned(), "Leave"),
    };
    Some(Question {
        title,
        text: loses?.to_owned(),
        answers: vec![does.to_owned(), "Cancel".to_owned()],
        first: 1,
        back: 1,
        wait: None,
        quits: false,
        picture: "",
    })
}

fn go(here: &mut Here<'_>, asked: Asked) -> Go {
    if asked != Asked::Quit {
        here.cx.leave();
    }
    match asked {
        Asked::Restart => Go::Restart,
        Asked::Next => next(here).map_or(Go::Stay, Go::Play),
        Asked::Levels => Go::MenuAt(Page::Levels),
        Asked::Home => Go::Home,
        Asked::Quit => Go::Quit,
    }
}

#[cfg(test)]
mod tests {
    use crate::front_end::FrontEnd;
    use crate::front_end::flow::Stage;
    use crate::front_end::screen::Page;
    use crate::front_end::testing::{Bench, with_levels};
    use crate::{Event, Key, PadButton};

    const SAVED: &str = "Unsaved progress will be lost.";

    /// A run paused in its level `caves`.
    fn paused(name: &str) -> Bench {
        let mut bench = Bench::in_play(name, with_levels());
        let _ = bench.send(&Event::OpenScene("scenes/caves.ron"));
        bench.seconds(0.2);
        bench.press(Key::Escape);
        bench.seconds(1.0);
        bench
    }

    fn choose(bench: &mut Bench, entry: &str) {
        bench.focus_down_to(&format!("entry:{entry}"));
        bench.press(Key::Enter);
    }

    /// The menu says which level it's over, offers only what there is, and starts on Resume each
    /// time. A game without levels has neither their list nor a next.
    #[test]
    fn the_pause_offers_what_there_is() {
        let mut bench = paused("pause-offers");
        let offers = [
            "PAUSED",
            "Caves",
            "RESUME",
            "RESTART",
            "NEXT LEVEL",
            "SETTINGS",
            "LEVELS",
            "MAIN MENU",
            "QUIT",
        ];
        let texts = bench.texts();
        assert!(texts.starts_with(&offers.map(str::to_owned)), "{texts:?}");
        assert!(bench.says("Wander") && bench.says("W"), "{texts:?}");
        bench.press(Key::ArrowDown);
        bench.press(Key::Escape);
        bench.press(Key::Escape);
        assert_eq!(bench.focused().as_deref(), Some("entry:resume"));
        // The controls are the device's in use. A pad has nothing for Dig.
        bench.press_pad(PadButton::DPadDown);
        bench.frames(2);
        assert!(bench.says("[Left Stick]") && !bench.says("Dig"));

        let mut bench = Bench::in_play("pause-plain", FrontEnd::new("GAME"));
        bench.press(Key::Escape);
        bench.seconds(1.0);
        let offers = [
            "PAUSED",
            "RESUME",
            "RESTART",
            "SETTINGS",
            "MAIN MENU",
            "QUIT",
        ];
        let texts = bench.texts();
        assert!(texts.starts_with(&offers.map(str::to_owned)), "{texts:?}");
    }

    /// All of it is in the view at the largest text.
    #[test]
    fn the_pause_fits_at_the_largest_text() {
        let mut bench = paused("pause-large");
        bench.cx.set_player_settings(crate::PlayerSettings {
            text_size: 1.4,
            ..crate::PlayerSettings::default()
        });
        bench.seconds(1.0);
        let (title, quit) = (bench.rect("title"), bench.rect("entry:quit"));
        assert!(
            title.at.y >= 76.0 && quit.end().y <= 1080.0 - 76.0 + 1.0,
            "{title:?}"
        );
    }

    /// Restart plays the level from its start, and Next level the one after it. With nothing to
    /// lose, neither asks.
    #[test]
    fn a_level_restarts_and_gives_way_to_the_next() {
        let mut bench = paused("pause-restarts");
        for (entry, scene) in [("restart", "caves"), ("next", "forest"), ("next", "harbor")] {
            let changes = bench.changes();
            choose(&mut bench, entry);
            bench.seconds(2.0);
            assert_eq!(
                (bench.stage(), bench.page()),
                (Stage::Play, None),
                "{entry}"
            );
            assert_eq!(bench.changes(), changes + 1);
            let scene = format!("scenes/{scene}.ron");
            assert_eq!(bench.cx.world().scene(), Some(&*scene));
            assert!(!bench.cx.world_held());
            bench.press(Key::Escape);
            bench.seconds(1.0);
        }
        assert!(!bench.says("NEXT LEVEL"), "the last has none");
    }

    /// What would lose something asks first. Staying loses nothing and goes back to the entry. A
    /// level that restarts has nothing to lose again.
    #[test]
    fn leaving_asks_if_something_would_be_lost() {
        let mut bench = paused("pause-asks");
        bench.cx.set_unsaved(true);
        let changes = bench.changes();
        for entry in ["restart", "next", "levels", "home", "quit"] {
            choose(&mut bench, entry);
            assert_eq!(bench.page(), Some(Page::Ask), "{entry}");
            bench.seconds(1.0);
            assert!(bench.says(SAVED), "{entry}: {:?}", bench.texts());
            bench.press(Key::Escape);
            assert_eq!(bench.page(), Some(Page::Pause));
            assert_eq!(bench.focused(), Some(format!("entry:{entry}")));
        }
        assert_eq!(bench.changes(), changes);
        bench.focus_down_to("entry:resume");
        choose(&mut bench, "restart");
        bench.press(Key::ArrowUp);
        bench.press(Key::Enter);
        bench.seconds(2.0);
        assert_eq!((bench.stage(), bench.changes()), (Stage::Play, changes + 1));
        assert!(!bench.cx.unsaved());
    }

    /// In a session the world runs on, and the menu says so. What would change the others' scene
    /// isn't there, and what leaves them asks.
    #[test]
    fn a_sessions_pause_says_that_it_goes_on() {
        let goes_on = "The game is still running.";
        assert!(!paused("pause-alone").says(goes_on));
        let mut bench = Bench::in_play("pause-session", with_levels());
        bench.cx.set_networked(true);
        bench.press(Key::Escape);
        bench.seconds(1.0);
        assert!(bench.says(goes_on) && !bench.cx.world_held());
        assert!(!bench.says("RESTART") && !bench.says("NEXT LEVEL"));
        choose(&mut bench, "home");
        bench.seconds(1.0);
        assert!(bench.says("You'll leave the session."));
    }
}
