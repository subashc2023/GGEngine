//! The credits, which scroll by themselves like a film's: the game's, then the engine's and where
//! the licenses of what it's made with are. Where motion is reduced, they're three pages instead.

use super::Credit;
use super::screen::{Go, Here, Screen};
use crate::game_ui::UiEvent;
use crate::{Event, Key, PadButton};

/// How fast they scroll, in canvas units a second, and while a button is held.
const SPEED: f32 = 84.0;
const HELD: f32 = 700.0;

/// How long they rest at their end before the page closes, in seconds.
const END: f32 = 4.0;

/// How long each page shows where motion is reduced, in seconds. A press turns it sooner.
const PAGE: f32 = 5.0;

/// The pages: the game's, the engine's and the licenses'.
const PAGES: usize = 3;

/// What's the engine's of the credits, under the game's.
const ENGINE: [(&str, &[&str]); 5] = [
    ("Engine", &["GGEngine"]),
    ("Physics", &["Rapier by Dimforge"]),
    ("Scripts", &["Luau by Roblox"]),
    ("Sound", &["Kira by Andrew Minnich"]),
    (
        "Type",
        &[
            "Inter by The Inter Project Authors",
            "Noto Sans Arabic and Hebrew by The Noto Project Authors",
        ],
    ),
];

#[derive(Default)]
pub(super) struct Credits {
    /// How far they've scrolled.
    at: f32,
    /// Whether a button is held.
    held: bool,
    /// Seconds at the end.
    ended: f32,
    /// Where motion is reduced: the page shown, and its seconds.
    paged: bool,
    page: usize,
    shown: f32,
    /// Whether a press is to turn the page.
    turns: bool,
}

impl Screen for Credits {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/credits.ui");
        ("ui/front_end/credits.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        *self = Self {
            paged: here.cx.player_settings().reduce_motion,
            ..Self::default()
        };
        here.set("at", self.at);
        here.set("paged", self.paged);
        here.set("page", 0.0);
        let game = here.shared.game.clone();
        here.set("title", &*game.title);
        write(here, "game", &game.credits);
        let engine = ENGINE.map(|(heading, names)| Credit {
            heading: heading.to_owned(),
            names: names.iter().map(|&name| name.to_owned()).collect(),
        });
        write(here, "engine", &engine);
    }

    /// Any button speeds them up, except the one that goes back.
    fn raw(&mut self, _here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        match *event {
            Event::Focused(false) => self.held = false,
            Event::Key {
                key: Key::Escape, ..
            }
            | Event::PadButton {
                button: PadButton::East,
                ..
            } => {}
            Event::Key {
                pressed,
                repeat: false,
                ..
            }
            | Event::PadButton { pressed, .. }
            | Event::MouseButton { pressed, .. } => {
                self.turns |= pressed && !self.held;
                self.held = pressed;
            }
            _ => {}
        }
        None
    }

    fn on(&mut self, _here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Back => Go::Back,
            _ => Go::Stay,
        }
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        if self.paged {
            return self.turn(here, dt);
        }
        let tall = |here: &mut Here<'_>, name| here.ui.rect(here.cx, name).map(|rect| rect.size.y);
        // Nothing is placed before the first draw.
        let (Some(all), Some(view)) = (tall(here, "all"), tall(here, "view")) else {
            return Go::Stay;
        };
        let end = (all - view).max(0.0);
        self.at = (self.at + dt * if self.held { HELD } else { SPEED }).min(end);
        here.set("at", self.at);
        if self.at < end {
            return Go::Stay;
        }
        self.ended += dt;
        match self.ended >= END {
            true => Go::Back,
            false => Go::Stay,
        }
    }

    fn blur(&self) -> f32 {
        1.0
    }

    /// They're read without a press, and close by themselves.
    fn rests(&self) -> bool {
        false
    }
}

impl Credits {
    /// Shows each page for [`PAGE`] seconds, or until a press, and closes after the last.
    fn turn(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        self.shown += dt;
        if !std::mem::take(&mut self.turns) && self.shown < PAGE {
            return Go::Stay;
        }
        self.shown = 0.0;
        self.page += 1;
        if self.page == PAGES {
            return Go::Back;
        }
        here.set("page", self.page as f32);
        Go::Stay
    }
}

/// Writes `credits` to the list `name`, a line for each name, the first beside its heading.
fn write(here: &mut Here<'_>, name: &str, credits: &[Credit]) {
    let mut list = here.list(name);
    let mut key = 0_u32;
    for credit in credits {
        // A heading with no names stands alone.
        let names = credit.names.iter().map(String::as_str);
        let alone = credit.names.is_empty().then_some("");
        for (at, name) in names.chain(alone).enumerate() {
            let heading = if at == 0 { &*credit.heading } else { "" };
            (list.item(key))
                .set("first", at == 0)
                .set("heading", heading)
                .set("name", name);
            key += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front_end::screen::Page;
    use crate::front_end::testing::{Bench, with_levels};
    use crate::{MouseButton, Pad, PlayerSettings};

    /// A run as its credits open.
    fn rolling(name: &str, reduce_motion: bool) -> Bench {
        let mut bench = Bench::at_menu(name, with_levels());
        bench.cx.set_player_settings(PlayerSettings {
            reduce_motion,
            ..PlayerSettings::default()
        });
        bench.focus_down_to("entry:credits");
        bench.press(Key::Enter);
        assert_eq!(bench.page(), Some(Page::Credits));
        bench
    }

    /// How far they've scrolled after `seconds` more.
    fn after(bench: &mut Bench, seconds: f32) -> f32 {
        bench.seconds(seconds);
        -bench.rect("all").at.y
    }

    /// They come up from under the view by themselves: the game's, then the engine's, then where
    /// the licenses are. Having rested at their end, the page closes.
    #[test]
    fn the_credits_scroll_by_themselves_and_end() {
        let mut bench = rolling("credits-roll", false);
        bench.seconds(0.1);
        assert!(
            bench.texts().iter().all(|text| text != "GAME"),
            "below still"
        );
        let mut seen: Vec<String> = Vec::new();
        for _ in 0..120 {
            if bench.page() != Some(Page::Credits) {
                break;
            }
            let new = bench
                .texts()
                .into_iter()
                .filter(|text| !seen.contains(text));
            let new: Vec<String> = new.collect();
            seen.extend(new);
            bench.seconds(1.0);
        }
        assert_eq!(bench.page(), Some(Page::Menu), "{seen:?}");
        assert_eq!(bench.focused().as_deref(), Some("entry:credits"));
        let order = ["GAME", "MADE BY", "One", "Another", "ENGINE", "GGEngine"];
        let places = order.map(|text| seen.iter().position(|seen| seen == text));
        assert!(
            places.iter().all(Option::is_some) && places.is_sorted(),
            "{seen:?}"
        );
        assert!(seen.last().is_some_and(|last| last.contains("NOTICES.txt")));
    }

    /// Any held button speeds them up until it's let go, except the one that goes back.
    #[test]
    fn a_held_button_speeds_them_up() {
        let mut bench = rolling("credits-held", false);
        let pad = Pad(0);
        let holds: [fn(bool) -> Event<'static>; 3] = [
            |pressed| Event::key(Key::Space, pressed, false),
            |pressed| Event::MouseButton {
                button: MouseButton::Left,
                pressed,
            },
            |pressed| Event::PadButton {
                pad: Pad(0),
                button: PadButton::South,
                pressed,
            },
        ];
        let mut at = after(&mut bench, 0.2);
        for hold in holds {
            let mut goes = |bench: &mut Bench| {
                let now = after(bench, 0.4);
                now - std::mem::replace(&mut at, now)
            };
            let slow = goes(&mut bench);
            let _ = bench.send(&hold(true));
            let fast = goes(&mut bench);
            let _ = bench.send(&hold(false));
            assert!(fast > 5.0 * slow && slow > 0.0, "{slow} and {fast}");
            assert!(goes(&mut bench) < 2.0 * slow);
        }
        let _ = bench.send(&Event::PadButton {
            pad,
            button: PadButton::East,
            pressed: true,
        });
        assert_eq!(bench.page(), Some(Page::Menu));
    }

    /// With motion reduced they're pages that stand still: the game's, the engine's, then the
    /// licenses'. Each shows once, a press turns it, and the last closes the credits.
    #[test]
    fn with_motion_reduced_they_turn_by_pages() {
        let mut bench = rolling("credits-pages", true);
        let shows = |bench: &mut Bench| {
            let texts = bench.texts();
            let has = |text: &str| texts.iter().any(|seen| seen.contains(text));
            [has("GAME"), has("GGEngine"), has("NOTICES.txt")]
        };
        bench.seconds(1.0);
        assert_eq!(
            shows(&mut bench),
            [true, false, false],
            "{:?}",
            bench.texts()
        );
        bench.seconds(PAGE);
        assert_eq!(
            shows(&mut bench),
            [false, true, false],
            "{:?}",
            bench.texts()
        );
        let _ = bench.send(&Event::key(Key::Space, true, false));
        let _ = bench.send(&Event::key(Key::Space, false, false));
        bench.seconds(1.0);
        assert_eq!(
            shows(&mut bench),
            [false, false, true],
            "{:?}",
            bench.texts()
        );
        bench.seconds(PAGE);
        assert_eq!(bench.page(), Some(Page::Menu));
    }

    /// Losing window focus while holding fast-forward clears the held state and restores normal
    /// scroll speed.
    #[test]
    fn losing_focus_clears_held_fast_forward() {
        let mut bench = rolling("credits-focus-lost", false);
        let mut at = after(&mut bench, 0.2);
        let mut goes = |bench: &mut Bench| {
            let now = after(bench, 0.4);
            now - std::mem::replace(&mut at, now)
        };
        let slow = goes(&mut bench);
        let _ = bench.send(&Event::key(Key::Space, true, false));
        let fast = goes(&mut bench);
        assert!(fast > 5.0 * slow && slow > 0.0, "{slow} and {fast}");
        // Focus lost without receiving key release must still clear `held`.
        let _ = bench.send(&Event::Focused(false));
        let resumed = goes(&mut bench);
        assert!(resumed < 2.0 * slow, "{slow} and {resumed}");
    }
}
