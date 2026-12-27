//! How far the player has come: the scene that Continue opens, and the levels unlocked.
//!
//! It's the player's, like their settings, and kept beside those. No world knows of it, so a game
//! goes the same however far its player came. What's done in a level is the game's to save.
//!
//! - Only a run that opens its menus reads or keeps it.
//! - A run in someone else's world, a guest's, adds nothing to it. The world's own run does.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use super::Level;
use crate::Context;

/// The file that keeps it, in the folder of the app's data.
const FILE: &str = "progress.ron";

/// What's kept. Scenes are by their paths from the asset root.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Progress {
    /// The scene last played, in a game that [continues](super::FrontEnd::continues). `None` before
    /// the first, and once the game has rolled its credits.
    last: Option<String>,
    /// The [locked](Level::locked) levels that the player may play.
    unlocked: BTreeSet<String>,
}

impl Context {
    /// Reads what an earlier run kept, as a run with a front end opens.
    pub(crate) fn read_progress(&mut self) {
        let named = ["how far the player came", "the game starts over"];
        let read = |text: &str| ron::from_str(text).map_err(|error| error.to_string());
        self.ui.front.progress = self
            .kept(FILE, named, Some("Your progress"), read)
            .unwrap_or_default();
    }

    /// Whether the player may not play `level` yet.
    pub(super) fn locked(&self, level: &Level) -> bool {
        level.locked && !self.ui.front.progress.unlocked.contains(&level.scene)
    }

    /// The scene that Continue opens.
    pub(super) fn continues(&self) -> Option<&str> {
        self.ui.front.progress.last.as_deref()
    }

    /// Notes that the player plays the scene there is. Reaching a locked level unlocks it.
    pub(super) fn note_played(&mut self) {
        let (Some(game), Some(scene)) = (self.ui.front.game.clone(), self.world().scene()) else {
            return;
        };
        let new = game.continues && self.continues() != Some(scene);
        let mut levels = game.levels.iter();
        let opens = levels.any(|level| level.scene == scene && self.locked(level));
        if !new && !opens {
            return;
        }
        let scene = scene.to_owned();
        self.change_progress(|progress| {
            if new {
                progress.last = Some(scene.clone());
            }
            if opens {
                progress.unlocked.insert(scene);
            }
        });
    }

    /// Unlocks the levels at `scenes`. One that isn't a locked level changes nothing.
    pub(crate) fn unlock_levels(&mut self, scenes: &[String]) {
        let Some(game) = self.ui.front.game.clone() else {
            return;
        };
        let locked = |scene: &&String| {
            let mut levels = game.levels.iter();
            levels.any(|level| level.scene == **scene && self.locked(level))
        };
        let opens: Vec<String> = scenes.iter().filter(locked).cloned().collect();
        if !opens.is_empty() {
            self.change_progress(|progress| progress.unlocked.extend(opens));
        }
    }

    /// Notes that the player saw the game to its end, so there's nothing to continue.
    pub(super) fn note_finished(&mut self) {
        if self.continues().is_some() {
            self.change_progress(|progress| progress.last = None);
        }
    }

    /// Changes it and keeps it, in a run whose progress is its player's own.
    fn change_progress(&mut self, change: impl FnOnce(&mut Progress)) {
        // A guest may leave and play on in the host's world with its unlocks still pending.
        if !self.has_menus() || self.guest() || self.session.took_world {
            return;
        }
        change(&mut self.ui.front.progress);
        let pretty = ron::ser::PrettyConfig::default();
        let text = ron::ser::to_string_pretty(&self.ui.front.progress, pretty);
        self.keep_text(FILE, text.expect("progress writes as RON"));
    }
}

#[cfg(test)]
mod tests {
    use crate::Key;
    use crate::front_end::FrontEnd;
    use crate::front_end::flow::Stage;
    use crate::front_end::screen::Page;
    use crate::front_end::testing::{Bench, with_levels};

    /// A front end with three levels, the last two locked.
    fn locked() -> FrontEnd {
        let mut menus = with_levels();
        for level in &mut menus.levels[1..] {
            level.locked = true;
        }
        menus
    }

    /// A run at its main menu, after one that last played `scene`.
    fn came_to(name: &str, scene: &str, menus: FrontEnd) -> Bench {
        let mut before = Bench::new(name, menus.clone());
        let last = Some(scene.to_owned());
        (before.cx).change_progress(|progress| progress.last = last);
        before.next_run(menus)
    }

    /// The entries of the main menu, or of the pause.
    fn entries(bench: &mut Bench) -> Vec<String> {
        let called = ["Continue", "Play", "New game", "Levels", "Next level"];
        let said = bench.texts();
        (said.into_iter())
            .filter(|text| called.iter().any(|entry| entry.eq_ignore_ascii_case(text)))
            .map(|text| text.to_lowercase())
            .collect()
    }

    /// Continue is there once a scene was played, first and focused, and opens that scene, also in
    /// the next run. A game that doesn't ask for it has none.
    #[test]
    fn continue_opens_the_scene_last_played() {
        let start = || FrontEnd::new("GAME").start("scenes/caves.ron");
        let mut bench = Bench::at_menu("progress-continue", start().continues());
        assert_eq!(entries(&mut bench), ["play"]);
        bench.press(Key::Enter);
        bench.seconds(2.0);
        assert_eq!(bench.stage(), Stage::Play);
        bench.in_tick(|world| world.open_level("scenes/forest.ron"));
        bench.seconds(3.0);
        assert_eq!(bench.cx.continues(), Some("scenes/forest.ron"));

        let mut next = bench.next_run(start().continues());
        assert_eq!(entries(&mut next), ["continue", "new game"]);
        assert_eq!(next.focused().as_deref(), Some("entry:continue"));
        next.press(Key::Enter);
        next.seconds(2.0);
        assert_eq!(next.stage(), Stage::Play);
        assert_eq!(next.cx.world().scene(), Some("scenes/forest.ron"));

        let mut other = next.next_run(start());
        assert_eq!(entries(&mut other), ["play"]);
    }

    /// A game of levels that names its first offers Play beside the list, and New game once there's
    /// one to continue.
    #[test]
    fn a_game_of_levels_with_a_start_offers_play_too() {
        let menus = || {
            let start = with_levels().start("scenes/forest.ron");
            start.continues()
        };
        let mut bench = Bench::at_menu("progress-campaign", menus());
        assert_eq!(entries(&mut bench), ["play", "levels"]);
        bench.press(Key::Enter);
        bench.seconds(2.0);
        assert_eq!(bench.stage(), Stage::Play);
        assert_eq!(bench.cx.world().scene(), Some("scenes/forest.ron"));
        let mut next = bench.next_run(menus());
        assert_eq!(entries(&mut next), ["continue", "new game", "levels"]);
    }

    /// A new game asks before it takes Continue's place, and staying leaves that as it was. Without
    /// anything to lose, it asks nothing.
    #[test]
    fn a_new_game_asks_before_it_takes_the_place_of_the_old() {
        let menus = || {
            let start = FrontEnd::new("GAME").start("scenes/caves.ron");
            start.continues()
        };
        let mut bench = came_to("progress-new", "scenes/harbor.ron", menus());
        bench.focus_down_to("entry:play");
        bench.press(Key::Enter);
        assert_eq!(bench.page(), Some(Page::Ask));
        bench.press(Key::Escape);
        assert_eq!(bench.page(), Some(Page::Menu));
        assert_eq!(bench.cx.continues(), Some("scenes/harbor.ron"));
        bench.press(Key::Enter);
        bench.press(Key::ArrowUp);
        bench.press(Key::Enter);
        bench.seconds(2.0);
        assert_eq!(bench.stage(), Stage::Play);
        assert_eq!(bench.cx.continues(), Some("scenes/caves.ron"));
    }

    /// The end of a game leaves nothing to continue. A scene that's gone since isn't offered.
    #[test]
    fn nothing_is_continued_after_the_credits() {
        let menus = || with_levels().continues();
        let mut bench = Bench::at_menu("progress-ends", menus());
        bench.press(Key::Enter);
        bench.press(Key::Enter);
        bench.seconds(2.0);
        assert_eq!(bench.cx.continues(), Some("scenes/caves.ron"));
        bench.in_tick(crate::World::roll_credits);
        bench.seconds(3.0);
        assert_eq!(bench.page(), Some(Page::Credits));
        assert_eq!(bench.cx.continues(), None);
        assert_eq!(entries(&mut bench.next_run(menus())), ["levels"]);
        let mut gone = came_to("progress-gone", "scenes/gone.ron", menus());
        assert_eq!(gone.cx.continues(), Some("scenes/gone.ron"));
        assert_eq!(entries(&mut gone), ["levels"]);
    }

    /// A locked level takes the focus and says so. It neither plays behind the list nor opens, and
    /// the pause doesn't go on to it.
    #[test]
    fn a_locked_level_says_so_and_stays_shut() {
        let mut bench = Bench::at_menu("progress-locked", locked());
        bench.press(Key::Enter);
        bench.seconds(1.0);
        assert_eq!(bench.cx.world().scene(), Some("scenes/caves.ron"));
        let says = "Locked";
        assert!(!bench.says(says) && bench.says("Play"));
        bench.press(Key::ArrowDown);
        bench.seconds(2.0);
        assert_eq!(bench.focused().as_deref(), Some("level:1"));
        assert!(bench.says(says) && !bench.says("Play"));
        assert!(
            !bench.says("All about the forest."),
            "what it is stays its own"
        );
        bench.press(Key::Enter);
        bench.click("level:2");
        bench.seconds(2.0);
        assert_eq!(bench.page(), Some(Page::Levels));
        assert_eq!(bench.cx.world().scene(), Some("scenes/caves.ron"));

        bench.focus_down_to("level:0");
        bench.frames(2);
        assert!(!bench.says(says) && bench.says("Play"));
        bench.press(Key::Enter);
        bench.seconds(2.0);
        bench.press(Key::Escape);
        assert_eq!(bench.page(), Some(Page::Pause));
        assert!(!entries(&mut bench).contains(&"next level".to_owned()));
    }

    /// A level is unlocked by reaching it, and by a tick that says so, for the runs after too. What
    /// isn't a locked level is let be.
    #[test]
    fn a_level_is_unlocked_by_reaching_it_or_by_a_tick() {
        let mut bench = Bench::in_play("progress-unlocks", locked());
        bench.in_tick(|world| {
            world.unlock_level("scenes/harbor.ron");
            world.unlock_level("scenes/caves.ron");
            world.unlock_level("scenes/none.ron");
        });
        bench.frames(3);
        let unlocked = |bench: &Bench| -> Vec<String> {
            (bench.cx.ui.front.progress.unlocked.iter())
                .cloned()
                .collect()
        };
        assert_eq!(unlocked(&bench), ["scenes/harbor.ron"]);
        bench.in_tick(|world| world.open_level("scenes/forest.ron"));
        bench.seconds(3.0);
        let both = ["scenes/forest.ron", "scenes/harbor.ron"];
        assert_eq!(unlocked(&bench), both);
        let next = bench.next_run(locked());
        assert_eq!(unlocked(&next), both);
    }

    /// Progress that doesn't read is told once, on the main menu, where its answer only goes on.
    /// Its backup is in its place, and the file is moved aside as the run next keeps it.
    #[test]
    fn progress_that_doesnt_read_is_told_and_its_backup_used() {
        let menus = || with_levels().continues();
        let keep = |bench: &mut Bench, scene: &str| {
            let last = Some(format!("scenes/{scene}.ron"));
            (bench.cx).change_progress(|progress| progress.last = last);
        };
        let mut bench = Bench::new("progress-unread", menus());
        keep(&mut bench, "caves");
        let mut bench = bench.next_run(menus());
        keep(&mut bench, "forest");
        let file = bench.kept(super::FILE);
        std::fs::write(&file, "torn").expect("written");

        let mut bench = bench.next_run(menus());
        assert_eq!(bench.page(), Some(Page::Ask));
        let says = "Your progress: loaded a backup";
        let texts = bench.texts().join(" ");
        assert!(texts.contains(says), "{texts}");
        assert_eq!(bench.cx.continues(), Some("scenes/caves.ron"));
        bench.press(Key::Enter);
        bench.seconds(1.0);
        assert_eq!(
            (bench.page(), bench.stage()),
            (Some(Page::Menu), Stage::Menu)
        );
        let aside = bench.kept("progress.ron.unread");
        assert!(!aside.exists(), "left as it is until it's written");
        keep(&mut bench, "harbor");
        assert_eq!(std::fs::read_to_string(aside).expect("kept"), "torn");
        let next = bench.next_run(menus());
        assert_eq!(next.page(), Some(Page::Menu), "nothing to tell");
        assert_eq!(next.cx.continues(), Some("scenes/harbor.ron"));
    }

    #[test]
    fn an_unlock_after_leaving_a_host_is_still_the_hosts() {
        let mut bench = Bench::in_play("progress-after-leaving", locked());
        let before = std::fs::read(bench.kept(super::FILE)).ok();
        bench.cx.session.took_world = true;
        assert!(!bench.cx.guest());
        bench.in_tick(|world| world.unlock_level("scenes/harbor.ron"));
        bench.frames(3);
        assert_eq!(std::fs::read(bench.kept(super::FILE)).ok(), before);
        assert!(bench.cx.ui.front.progress.unlocked.is_empty());
    }

    /// A run whose menus sleep, such as a tool's, leaves the player's progress alone.
    #[test]
    fn a_run_whose_menus_sleep_keeps_no_progress() {
        let mut bench = Bench::asleep("progress-asleep", locked().continues());
        bench.in_tick(|world| {
            world.unlock_level("scenes/harbor.ron");
            world.open_level("scenes/forest.ron");
        });
        bench.seconds(1.0);
        assert_eq!(bench.cx.world().scene(), Some("scenes/forest.ron"));
        assert_eq!(bench.cx.ui.front.progress, super::Progress::default());
    }
}
