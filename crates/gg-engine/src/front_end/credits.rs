//! The credits, which scroll by themselves like a film's: the game's, then the engine's and where
//! the licenses of what it's made with are.

use super::Credit;
use super::screen::{Go, Here, Screen};
use crate::game_ui::UiEvent;
use crate::{Event, Key, PadButton};

/// How fast they scroll, in canvas units a second, and while a button is held.
const SPEED: f32 = 84.0;
const HELD: f32 = 700.0;

/// How long they rest at their end before the page closes, in seconds.
const END: f32 = 4.0;

/// How far they go at once where motion is reduced, in canvas units: a view, less its fading edges.
const PAGE: f32 = 780.0;

/// What's the engine's of the credits, under the game's.
const ENGINE: [(&str, &str); 5] = [
    ("Engine", "GGEngine"),
    ("Physics", "Rapier by Dimforge"),
    ("Scripts", "Luau by Roblox"),
    ("Sound", "Kira by Andrew Minnich"),
    ("Type", "Inter by The Inter Project Authors"),
];

#[derive(Default)]
pub(super) struct Credits {
    /// How far they've scrolled.
    at: f32,
    /// Whether a button is held.
    held: bool,
    /// Seconds at the end.
    ended: f32,
}

impl Screen for Credits {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/credits.ui");
        ("ui/front_end/credits.ui", text)
    }

    fn open(&mut self, here: &mut Here<'_>) {
        *self = Self::default();
        // By pages, the first would be the empty one they scroll in from.
        if here.cx.player_settings().reduce_motion {
            self.at = PAGE;
        }
        here.set("at", self.at);
        let game = here.shared.game.clone();
        here.set("title", &*game.title);
        write(here, "game", &game.credits);
        let engine = ENGINE.map(|(heading, name)| Credit {
            heading: heading.to_owned(),
            names: vec![name.to_owned()],
        });
        write(here, "engine", &engine);
    }

    /// Any button speeds them up, except the one that goes back.
    fn raw(&mut self, _here: &mut Here<'_>, event: &Event<'_>) -> Option<Go> {
        match *event {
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
            | Event::MouseButton { pressed, .. } => self.held = pressed,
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
        let tall = |here: &mut Here<'_>, name| here.ui.rect(here.cx, name).map(|rect| rect.size.y);
        // Nothing is placed before the first draw.
        let (Some(all), Some(view)) = (tall(here, "all"), tall(here, "view")) else {
            return Go::Stay;
        };
        let end = (all - view).max(0.0);
        self.at = (self.at + dt * if self.held { HELD } else { SPEED }).min(end);
        let shown = match here.cx.player_settings().reduce_motion && self.at < end {
            true => (self.at / PAGE).floor() * PAGE,
            false => self.at,
        };
        here.set("at", shown);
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

    /// With motion reduced they stand still, a page at a time, and the first isn't the empty one.
    #[test]
    fn with_motion_reduced_they_turn_by_pages() {
        let mut bench = rolling("credits-pages", true);
        let at = after(&mut bench, 1.0);
        assert!(bench.says("GAME"), "{:?}", bench.texts());
        assert_eq!(after(&mut bench, 4.0), at);
        assert!(after(&mut bench, PAGE / SPEED) > at + PAGE / 2.0);
    }
}
