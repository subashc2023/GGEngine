//! The gallery: every level in its groups, the one the player rests on playing behind the list.

use super::flow::Happened;
use super::screen::{Go, Here, Screen};
use super::{Level, over_play};
use crate::InputDevice;
use crate::game_ui::{UiEvent, number_of};

/// How long the player rests on a level before it plays behind the list, in seconds. Going down the
/// list asks for none on the way.
const REST: f32 = 0.3;

/// How long a level is on its way before the page says so, in seconds. Most are there sooner.
const MOMENT: f32 = 0.6;

#[derive(Default)]
pub(super) struct Levels {
    /// The focused level's place among the levels, and the device that its controls were shown for.
    at: Option<usize>,
    device: InputDevice,
    /// Seconds on it, and whether it was asked for.
    rested: f32,
    asked: bool,
    /// The levels that couldn't be opened, by their places.
    failed: Vec<usize>,
    /// Whether the one focused is locked, as the page was last told.
    locked: bool,
}

impl Screen for Levels {
    fn file(&self) -> (&'static str, &'static str) {
        let text = include_str!("../../assets/front_end/levels.ui");
        ("ui/front_end/levels.ui", text)
    }

    /// Opens on the level there is, else on the one last left.
    fn open(&mut self, here: &mut Here<'_>) {
        self.at = None;
        let game = here.shared.game.clone();
        here.set("title", &*game.called[1]);
        self.list(here);
        if let Some((at, _)) = here.shared.level() {
            here.focus(&format!("level:{at}"));
        }
    }

    fn on(&mut self, here: &mut Here<'_>, event: &UiEvent) -> Go {
        match event {
            UiEvent::Back => Go::Back,
            UiEvent::Pressed(name) => {
                match number_of::<usize>(name).and_then(|at| here.shared.levels.get(at)) {
                    // A game's own file may have a button for it.
                    Some(level) if here.cx.locked(level) => Go::Stay,
                    Some(level) => {
                        // Nor may it play behind the list now, in place of that.
                        self.asked = true;
                        Go::Play(level.scene.as_str().into())
                    }
                    None => Go::Stay,
                }
            }
            _ => Go::Stay,
        }
    }

    fn update(&mut self, here: &mut Here<'_>, dt: f32) -> Go {
        // Asked for, not heard: a list that changes moves the focus with no event.
        let focused = here.ui.focused(here.cx);
        let at = focused.as_deref().and_then(number_of).or(self.at);
        let device = here.cx.input_device();
        if (at, device) != (self.at, self.device) {
            if at != self.at {
                (self.rested, self.asked) = (0.0, false);
            }
            (self.at, self.device) = (at, device);
            self.tell(here);
        }
        self.rested += dt;
        let Some(at) = at else {
            return Go::Stay;
        };
        let locked = (here.shared.levels.get(at)).is_some_and(|level| here.cx.locked(level));
        // Told only as it changes: a file made for a game without locked levels needn't have it.
        if std::mem::replace(&mut self.locked, locked) != locked {
            here.set("confirm", if locked { "" } else { "Play" });
        }
        if locked {
            here.set("state", "locked");
            return Go::Stay;
        }
        let coming = self.asked && here.shared.travels() && self.rested >= REST + MOMENT;
        let state = match (self.failed.contains(&at), coming) {
            (true, false) => "failed",
            (_, true) => "loading",
            (false, false) => "",
        };
        here.set("state", state);
        if self.asked || self.rested < REST {
            return Go::Stay;
        }
        self.asked = true;
        match here.shared.levels.get(at) {
            Some(level) => Go::Preview(level.scene.as_str().into()),
            None => Go::Stay,
        }
    }

    fn happened(&mut self, here: &mut Here<'_>, what: &Happened) -> Go {
        let (Happened::Arrived(scene) | Happened::Failed(scene)) = what;
        let place = |level: &Level| level.scene == *scene;
        let Some(at) = here.shared.levels.iter().position(place) else {
            return Go::Stay;
        };
        let known = self.failed.contains(&at);
        match what {
            Happened::Arrived(_) if known => self.failed.retain(|&other| other != at),
            Happened::Failed(_) if !known => self.failed.push(at),
            _ => return Go::Stay,
        }
        self.list(here);
        Go::Stay
    }
}

impl Levels {
    /// Writes the levels, each group's heading before its first. A level's key is its place, and a
    /// heading's is past them all.
    fn list(&self, here: &mut Here<'_>) {
        let levels = &here.shared.levels;
        let locked: Vec<bool> = levels.iter().map(|level| here.cx.locked(level)).collect();
        let mut list = here.ui.list(here.cx, "rows");
        let mut group = "";
        for (at, level) in levels.iter().enumerate() {
            if level.group != group {
                group = &level.group;
                let heading = list.item((levels.len() + at) as u32);
                heading.set("name", group).set("heading", true);
            }
            let failed = self.failed.contains(&at);
            let item = (list.item(at as u32))
                .set("name", &level.name)
                .set("failed", failed);
            // A file made for a game without locked levels needn't have it.
            if locked[at] {
                item.set("locked", true);
            }
        }
    }

    /// Says what the focused level is, and what plays it. A locked one has only its name.
    fn tell(&self, here: &mut Here<'_>) {
        let level = self.at.and_then(|at| here.shared.levels.get(at));
        let Some(level) = level else {
            return;
        };
        let shut = Level {
            name: level.name.clone(),
            group: level.group.clone(),
            ..Level::default()
        };
        let level = match here.cx.locked(level) {
            true => &shut,
            false => level,
        };
        here.ui.set(here.cx, "name", &level.name);
        here.ui.set(here.cx, "group", &level.group);
        here.ui.set(here.cx, "about", &level.about);
        over_play::show_controls(here.cx, here.ui, level);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::front_end::FrontEnd;
    use crate::front_end::flow::Stage;
    use crate::front_end::screen::Page;
    use crate::front_end::testing::{Bench, with_levels};
    use crate::{Key, PadButton, Source};

    /// A run on its list of levels, the first focused.
    fn listed(name: &str, front_end: FrontEnd) -> Bench {
        let mut bench = Bench::at_menu(name, front_end);
        bench.press(Key::Enter);
        assert_eq!(bench.page(), Some(Page::Levels));
        bench
    }

    fn level(scene: &str, name: &str, group: &str) -> Level {
        Level {
            scene: format!("scenes/{scene}.ron"),
            name: name.to_owned(),
            group: group.to_owned(),
            ..Level::default()
        }
    }

    /// 66 levels in six groups stand under their headings. The focused one is always in view, clear
    /// of the edges where rows fade, at any text size. Past the last is the first.
    #[test]
    fn a_long_list_keeps_the_focused_level_in_view() {
        let levels = (0..66).map(|at| {
            let group = format!("Group {}", at / 11);
            level("caves", &format!("Level {at}"), &group)
        });
        for text_size in [1.0, 1.4] {
            let menus = FrontEnd::new("GAME").levels(levels.clone());
            let mut bench = listed(&format!("levels-long-{text_size}"), menus);
            bench.cx.set_player_settings(crate::PlayerSettings {
                text_size,
                ..crate::PlayerSettings::default()
            });
            bench.seconds(1.0);
            assert!(bench.says("GROUP 0") && bench.says("Level 1"));
            for at in 0..66 {
                let row = format!("level:{at}");
                assert_eq!(bench.focused().as_deref(), Some(&*row));
                bench.seconds(0.3);
                let (list, rect) = (bench.rect("rows"), bench.rect(&row));
                let below = rect.at.y - list.at.y >= 100.0 || at < 2;
                let above = list.end().y - rect.end().y >= 100.0;
                assert!(below && above, "{row}: {rect:?} in {list:?}");
                bench.press(Key::ArrowDown);
            }
            assert_eq!(bench.focused().as_deref(), Some("level:0"));
        }
    }

    /// What the focused level is stands beside the list, both in the view, at the narrowest view
    /// and the largest text.
    #[test]
    fn the_words_stand_beside_the_list() {
        let mut bench = listed("levels-narrow", with_levels());
        bench.cx.set_player_settings(crate::PlayerSettings {
            text_size: 1.4,
            ..crate::PlayerSettings::default()
        });
        bench.view([1440, 1080]);
        bench.seconds(1.0);
        let (list, about) = (bench.rect("rows"), bench.rect("about"));
        assert!(list.at.x >= 0.0 && list.end().x <= about.at.x, "{list:?}");
        assert!(about.at.y >= 0.0 && about.end().x <= 1440.0, "{about:?}");
    }

    /// Resting on a level plays it behind the list, asked for once. Its name and what it's about
    /// are there at once.
    #[test]
    fn resting_on_a_level_plays_it_behind_the_list() {
        let mut bench = listed("levels-rest", with_levels());
        assert!(bench.says("All about the caves."));
        bench.seconds(REST - 0.1);
        assert_eq!((bench.changes(), bench.cx.world().scene()), (0, None));
        bench.seconds(1.0);
        assert_eq!(bench.cx.world().scene(), Some("scenes/caves.ron"));
        bench.seconds(3.0);
        assert_eq!(bench.changes(), 1);
        assert_eq!(
            (bench.stage(), bench.page()),
            (Stage::Menu, Some(Page::Levels))
        );
        assert!(bench.cx.in_menus() && !bench.cx.world_held());
        bench.press(Key::ArrowDown);
        assert!(bench.says("Forest") && bench.says("All about the forest."));
        assert_eq!(
            bench.cx.world().scene(),
            Some("scenes/caves.ron"),
            "not yet"
        );
    }

    /// Moving on before a level is in asks the game only for the one that's rested on last.
    #[test]
    fn moving_on_asks_for_the_last_level_alone() {
        let mut bench = listed("levels-moves", with_levels());
        bench.seconds(REST + 0.04);
        bench.press(Key::ArrowDown);
        bench.press(Key::ArrowDown);
        bench.seconds(2.0);
        // The first was on its way as the player went on. No scene came between it and the last.
        assert_eq!(bench.cx.world().scene(), Some("scenes/harbor.ron"));
        assert!(bench.changes() <= 2, "{}", bench.changes());
        let changes = bench.changes();
        for _ in 0..8 {
            bench.press(Key::ArrowUp);
            bench.seconds(REST / 2.0);
        }
        assert_eq!(bench.changes(), changes, "none was rested on");
    }

    /// Confirm plays a level from its start, also one that isn't behind the list yet.
    #[test]
    fn confirm_plays_the_level() {
        for rests in [0.0, REST + 0.1, 2.0] {
            let mut bench = listed(&format!("levels-plays-{rests}"), with_levels());
            bench.seconds(rests);
            let changes = bench.changes();
            bench.press(Key::Enter);
            bench.seconds(2.0);
            assert_eq!(
                (bench.stage(), bench.page()),
                (Stage::Play, None),
                "{rests}"
            );
            assert_eq!(bench.cx.world().scene(), Some("scenes/caves.ron"));
            assert!(bench.changes() > changes && !bench.cx.in_menus());
        }
    }

    /// The mouse works the list too: pointing at a level rests on it, and a click plays it.
    #[test]
    fn a_click_plays_the_level_it_is_on() {
        let mut bench = listed("levels-click", with_levels());
        bench.seconds(0.5);
        bench.click("level:2");
        bench.seconds(2.0);
        assert_eq!(bench.stage(), Stage::Play);
        assert_eq!(bench.cx.world().scene(), Some("scenes/harbor.ron"));
    }

    /// A level that can't be opened says so, and the player is still in the list, also after
    /// choosing it. The others open as ever.
    #[test]
    fn a_level_that_cant_be_opened_says_so() {
        let menus = with_levels().levels([level("none", "None", "ABOVE")]);
        let mut bench = listed("levels-fails", menus);
        bench.press(Key::ArrowUp);
        let fails = "It can't be opened.";
        assert!(bench.says("None") && !bench.says(fails));
        for _ in 0..2 {
            bench.seconds(2.0);
            assert!(bench.says(fails), "{:?}", bench.texts());
            assert_eq!(
                (bench.stage(), bench.page()),
                (Stage::Menu, Some(Page::Levels))
            );
            assert_eq!(bench.focused().as_deref(), Some("level:3"));
            bench.press(Key::Enter);
        }
        bench.seconds(2.0);
        bench.press(Key::ArrowUp);
        assert!(!bench.says(fails));
        bench.seconds(2.0);
        assert_eq!(bench.cx.world().scene(), Some("scenes/harbor.ron"));
    }

    /// A level's controls are the player's own bindings, for the device last used. What that device
    /// has nothing for isn't there.
    #[test]
    fn a_levels_controls_are_the_players_own() {
        let mut bench = listed("levels-controls", with_levels());
        assert!(bench.says("Dig") && bench.says("F"));
        assert!(
            bench.says("Wander") && bench.says("W A S D"),
            "what it does here"
        );
        bench
            .cx
            .rebind("Dig", 0, Source::Key(Key::KeyG))
            .expect("bound");
        bench.frames(2);
        assert!(bench.says("G") && !bench.says("F"));
        bench.press_pad(PadButton::DPadDown);
        bench.press_pad(PadButton::DPadUp);
        assert!(
            bench.says("[Left Stick]") && !bench.says("Dig"),
            "{:?}",
            bench.texts()
        );
        bench.press(Key::ArrowDown);
        bench.seconds(0.2);
        assert!(!bench.says("Wander"), "the forest has none");
    }

    /// From a level's pause, the list opens on that level, which plays on behind it. Back leads to
    /// the main menu, over its own scene again.
    #[test]
    fn the_list_opens_on_the_level_there_is_and_leads_back_home() {
        let mut bench = listed("levels-home", with_levels());
        bench.press(Key::ArrowDown);
        bench.press(Key::Enter);
        bench.seconds(2.0);
        bench.press(Key::Escape);
        bench.focus_down_to("entry:levels");
        let changes = bench.changes();
        bench.press(Key::Enter);
        bench.seconds(1.0);
        assert_eq!(bench.page(), Some(Page::Levels));
        assert_eq!(bench.focused().as_deref(), Some("level:1"));
        assert_eq!(bench.changes(), changes, "it plays on");
        bench.press(Key::Escape);
        assert_eq!(bench.page(), Some(Page::Menu));
        bench.seconds(1.0);
        assert_eq!(bench.cx.world().scene(), Some("scenes/home.ron"));
        bench.press(Key::Enter);
        bench.seconds(0.1);
        assert_eq!(
            bench.focused().as_deref(),
            Some("level:1"),
            "where it was left"
        );
    }
}
