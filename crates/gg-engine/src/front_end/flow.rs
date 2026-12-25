//! The front end's stages, from launch to exit, and the changes of scene between them.
//!
//! [`Flow`] knows nothing of how its screens look. It says which stage the run is in, how dark the
//! picture is, and whether the world holds. The screens draw by it and tell it what the player
//! chose.
//!
//! A change of scene is never seen. The picture goes dark, the game is asked for the scene
//! ([`Event::OpenScene`](crate::Event::OpenScene)), and the picture comes back once the scene is in,
//! what it needs has loaded and its bounce light has settled. [`Cover`] says what goes dark:
//! everything, or only the world behind the menus. Threads read the scene's models before the game is
//! asked, so the menus never wait for them.

use std::time::Duration;

use tracing::warn;

use super::Opens;
use super::motion::Fade;
use crate::Context;
use crate::codes;
use crate::scene_change::{Refused, SceneIn};

/// Where the run is, from launch to exit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Stage {
    /// No player opened the run: the front end does nothing.
    #[default]
    Asleep,
    /// The game's launcher, in a run of its own, over the world kept dark.
    Launch,
    /// The engine's mark, then the game's cards, on black.
    Boot,
    /// The game's title over the backdrop, until any button.
    Title,
    /// The menus over the backdrop or a level's preview.
    Menu,
    /// The game, with nothing over it but a toast.
    Play,
    /// The pause menu over the held world.
    Pause,
    /// The picture and the sound fade, then the run ends.
    Leaving,
}

/// What a change of scene darkens.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Cover {
    /// The whole picture, menus too.
    All,
    /// The world behind the menus.
    World,
}

/// How long the picture takes to go dark, and to come back, in seconds, by what's covered.
fn times(cover: Cover) -> (f32, f32) {
    match cover {
        Cover::All => (0.3, 0.6),
        Cover::World => (0.16, 0.45),
    }
}

/// How long the picture takes to fade as the run ends, in seconds. The sound fades with it.
pub(super) const LEAVING: f32 = 0.5;

/// The frames a new scene draws in the dark at least once all of it has loaded, so temporal effects
/// have settled when it's seen. How its bounce light is comes back in fewer.
const SETTLING: u32 = 8;

/// The most, for bounce light that never counts as settled, as where a lamp flickers. A load's takes
/// some 55.
const LONGEST_SETTLING: u32 = 64;

/// The longest a scene's loading keeps the picture dark, in seconds. What's left streams in view.
const LONGEST_LOAD: f32 = 10.0;

/// How long the game has to change to a scene asked for. A change takes a tick.
pub(super) const LONGEST_ASK: Duration = Duration::from_secs(3);

/// A scene on its way in.
#[derive(Clone, Debug)]
struct Travel {
    /// `None` for the scene there is, which only loads.
    scene: Option<String>,
    cover: Cover,
    /// The stage it leads to, once dark.
    to: Stage,
    step: Step,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    /// Going dark, while threads read the scene's models if it `reads`.
    Closing { reads: bool },
    /// Asked for, when the world had seen this many changes and refusals, this long ago.
    Asked {
        changes: u64,
        refused: u64,
        waited: f32,
    },
    /// In, and loading: the frames drawn and the time since, and the frames drawn since all of it had
    /// loaded.
    Loading {
        frames: u32,
        loaded: u32,
        waited: f32,
    },
}

/// What happened in a frame that the screens answer to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Happened {
    /// The scene at this path is in, and the picture is coming back if it was dark.
    Arrived(String),
    /// The scene at this path didn't load, so the world is as it was.
    Failed(String),
}

/// The front end's state, apart from its screens.
#[derive(Debug, Default)]
pub(super) struct Flow {
    stage: Stage,
    /// Seconds in the stage.
    since: f32,
    travel: Option<Travel>,
    /// How dark the whole picture is, and the world behind the menus.
    curtain: Fade,
    veil: Fade,
    /// The scene there is, by its path, once one changed in.
    scene: Option<String>,
}

impl Flow {
    /// Starts as the run opens, in `scene` if its world changed to one before. A run on its menus
    /// opens on the launcher if it `launches`.
    pub(super) fn open(&mut self, opens: Opens, scene: Option<&str>, launches: bool) {
        let stage = match opens {
            Opens::Asleep => Stage::Asleep,
            Opens::InPlay => Stage::Play,
            Opens::OnMenus if launches => Stage::Launch,
            Opens::OnMenus => Stage::Boot,
        };
        let dark = |dark: bool| Fade::new(f32::from(u8::from(dark)));
        *self = Self {
            stage,
            // Black from the first frame, so the game's start scene never flashes by.
            curtain: dark(stage == Stage::Boot),
            veil: dark(stage == Stage::Launch),
            scene: scene.map(str::to_owned),
            ..Self::default()
        };
    }

    pub(super) fn stage(&self) -> Stage {
        self.stage
    }

    /// Seconds since the stage began.
    pub(super) fn since(&self) -> f32 {
        self.since
    }

    /// How dark the whole picture is, from 0 to 1.
    pub(super) fn curtain(&self) -> f32 {
        self.curtain.eased()
    }

    /// How dark the world behind the menus is, from 0 to 1.
    pub(super) fn veil(&self) -> f32 {
        self.veil.eased()
    }

    /// Whether a scene is on its way in.
    pub(super) fn travels(&self) -> bool {
        self.travel.is_some()
    }

    /// Whether the scene there is gives way to another: the player is on their way out of it.
    pub(super) fn leaves(&self) -> bool {
        let step = self.travel.as_ref().map(|travel| travel.step);
        matches!(step, Some(Step::Closing { .. } | Step::Asked { .. }))
    }

    /// What's dark for a scene on its way in.
    pub(super) fn covered(&self) -> Option<Cover> {
        self.travel.as_ref().map(|travel| travel.cover)
    }

    /// The scene there is, by its path. `None` in the scene the run started in.
    pub(super) fn scene(&self) -> Option<&str> {
        self.scene.as_deref()
    }

    /// Whether the world holds still:
    ///
    /// - Behind the launcher, whose run plays nothing of the game.
    /// - While paused, until a scene on its way in needs a tick. That's once it's dark, so a paused
    ///   picture fades out as it stands.
    /// - While a level loads in the dark, so that it doesn't play unseen. Its first ticks run,
    ///   because what they spawn loads too.
    /// - While the one after it is read in the dark, for the same reason.
    pub(super) fn holds(&self) -> bool {
        match (self.stage, self.travel.as_ref().map(|travel| travel.step)) {
            (Stage::Launch, _) => true,
            (Stage::Pause, None | Some(Step::Closing { .. })) => true,
            (Stage::Play, Some(Step::Loading { frames, .. })) => frames >= SETTLING,
            (Stage::Play, Some(Step::Closing { .. })) => self.curtain.at() >= 1.0,
            _ => false,
        }
    }

    /// Goes to `stage` at once, the world as it is.
    pub(super) fn go(&mut self, stage: Stage) {
        if self.stage != stage {
            self.stage = stage;
            self.since = 0.0;
        }
    }

    /// Changes to the scene at `scene` behind `cover`, going to `stage` once it's dark.
    ///
    /// A change asked for while another is on its way takes its place, so moving quickly down a
    /// list of previews shows only the last. The game may already have been asked for the other:
    /// then it changes twice, and the picture stays dark until the last is in.
    pub(super) fn travel(&mut self, scene: &str, cover: Cover, stage: Stage) {
        self.travel = Some(Travel {
            scene: Some(scene.to_owned()),
            cover,
            to: stage,
            step: Step::Closing { reads: false },
        });
    }

    /// Goes to `stage` from the dark of the boot, once what's behind it has loaded: the scene on
    /// its way in, or the one there is.
    pub(super) fn reveal(&mut self, stage: Stage) {
        match &mut self.travel {
            Some(travel) => travel.to = stage,
            None => {
                self.travel = Some(Travel {
                    scene: None,
                    cover: Cover::All,
                    to: stage,
                    step: Step::Loading {
                        frames: 0,
                        loaded: 0,
                        waited: 0.0,
                    },
                });
            }
        }
        self.go(stage);
    }

    /// Goes on for a frame of `dt` seconds. Returns what happened, if anything did.
    pub(super) fn update(&mut self, cx: &mut Context, dt: f32) -> Option<Happened> {
        self.since += dt;
        // A scene still on its way would take the run to its own stage.
        if self.stage == Stage::Leaving {
            self.travel = None;
        }
        let covered = self.covered();
        // The launcher shows over the world kept dark, as its run has nothing to show.
        let launch = self.stage == Stage::Launch;
        let all = !launch
            && (covered == Some(Cover::All) || matches!(self.stage, Stage::Boot | Stage::Leaving));
        let close = |on: bool| f32::from(u8::from(on));
        let (closing, opening) = times(Cover::All);
        let seconds = match (self.stage, all) {
            (Stage::Leaving, _) => LEAVING,
            (_, true) => closing,
            (_, false) => opening,
        };
        self.curtain.step(close(all), seconds, dt);
        // The world that's dark stays so until the whole picture is, so that it never shows between.
        let under = all && self.veil.at() > 0.0 && self.curtain.at() < 1.0;
        let world = covered == Some(Cover::World) || launch || under;
        let (closing, opening) = times(Cover::World);
        let seconds = if world { closing } else { opening };
        self.veil.step(close(world), seconds, dt);
        self.go_on(cx, dt)
    }

    /// Takes the scene on its way a step further. Without one, it notes the scene that the game
    /// itself changed to, such as its next level.
    fn go_on(&mut self, cx: &mut Context, dt: f32) -> Option<Happened> {
        let Some(travel) = &mut self.travel else {
            let scene = cx.world().scene();
            let scene = scene.filter(|&scene| self.scene.as_deref() != Some(scene))?;
            self.scene = Some(scene.to_owned());
            return Some(Happened::Arrived(scene.to_owned()));
        };
        let seen = changes(cx);
        match &mut travel.step {
            Step::Closing { reads } => {
                if let Some(scene) = &travel.scene
                    && !std::mem::replace(reads, true)
                {
                    cx.read_ahead(scene);
                }
                let dark = match travel.cover {
                    Cover::All => self.curtain,
                    Cover::World => self.veil,
                };
                if dark.at() < 1.0 || !cx.has_read_ahead() {
                    return None;
                }
                // Those a pause held would play on over the next scene.
                cx.stop_sounds();
                cx.ui.front.open.clone_from(&travel.scene);
                travel.step = Step::Asked {
                    changes: seen.0,
                    refused: seen.1,
                    waited: 0.0,
                };
                let to = travel.to;
                self.go(to);
                None
            }
            Step::Asked {
                changes,
                refused,
                waited,
            } => {
                *waited += dt;
                // Not for a scene asked for before this one, still on its way in.
                let changed = seen.0 > *changes;
                if changed && cx.world().scene() == travel.scene.as_deref() {
                    cx.set_unsaved(false);
                    travel.step = Step::Loading {
                        frames: 0,
                        loaded: 0,
                        waited: 0.0,
                    };
                    return None;
                }
                let refused = seen.1 > *refused;
                if !refused && *waited < LONGEST_ASK.as_secs_f32() {
                    return None;
                }
                let scene = self.travel.take()?.scene?;
                if !refused {
                    warn!(
                        code = codes::FRONT_END_SCENE_IGNORED.as_str(),
                        scene,
                        "The front end asked for {scene:?} {LONGEST_ASK:?} ago and the world's \
                         scene hasn't changed. A layer of the game that handles `Event::OpenScene` \
                         changes to it by a command whose tick calls `World::change_scene`"
                    );
                }
                Some(Happened::Failed(scene))
            }
            Step::Loading {
                frames,
                loaded,
                waited,
            } => {
                *frames += 1;
                *waited += dt;
                *loaded = if cx.loading().is_empty() {
                    *loaded + 1
                } else {
                    0
                };
                let settled =
                    *loaded >= SETTLING && (!cx.light_settling() || *loaded >= LONGEST_SETTLING);
                if !settled && *waited < LONGEST_LOAD {
                    return None;
                }
                let scene = self.travel.take()?.scene?;
                self.scene = Some(scene.clone());
                Some(Happened::Arrived(scene))
            }
        }
    }
}

/// How many times the world's scene has changed, and how many changes were refused.
pub(super) fn changes(cx: &Context) -> (u64, u64) {
    let world = cx.world();
    (
        world.resource::<SceneIn>().map_or(0, |scene| scene.changes),
        world
            .resource::<Refused>()
            .map_or(0, |refused| refused.count),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const FRAME: f32 = 1.0 / 60.0;

    /// A game that changes to each scene it's asked for `late` frames after, unless it refuses.
    struct Game {
        cx: Context,
        flow: Flow,
        late: u32,
        refuses: bool,
        asked: Vec<(String, u32)>,
        asks: u32,
    }

    impl Game {
        fn new(opens: Opens) -> Self {
            let mut flow = Flow::default();
            flow.open(opens, None, false);
            Self {
                cx: Context::seeded(1),
                flow,
                late: 1,
                refuses: false,
                asked: Vec::new(),
                asks: 0,
            }
        }

        fn frame(&mut self) -> Option<Happened> {
            if let Some(scene) = self.cx.ui.front.open.take() {
                self.asks += 1;
                self.asked.push((scene, self.late));
            }
            for (_, left) in &mut self.asked {
                *left = left.saturating_sub(1);
            }
            while self.asked.first().is_some_and(|&(_, left)| left == 0) {
                let (path, _) = self.asked.remove(0);
                let (changes, refused) = changes(&self.cx);
                let world = self.cx.world_mut();
                if self.refuses {
                    world.insert_resource(Refused {
                        count: refused + 1,
                        last: None,
                    });
                } else {
                    let changes = changes + 1;
                    world.insert_resource(SceneIn { changes, path });
                }
            }
            self.flow.update(&mut self.cx, FRAME)
        }

        /// Runs frames until something happens, for at most `seconds`.
        fn until(&mut self, seconds: f32) -> Option<Happened> {
            (0..(seconds / FRAME) as u32).find_map(|_| self.frame())
        }
    }

    /// A run opens black on its mark, in the game, or asleep.
    #[test]
    fn a_run_opens_black_on_its_mark_or_clear_in_play() {
        let boots = Game::new(Opens::OnMenus);
        assert_eq!(
            (boots.flow.stage(), boots.flow.curtain()),
            (Stage::Boot, 1.0)
        );
        let plays = Game::new(Opens::InPlay);
        assert_eq!(
            (plays.flow.stage(), plays.flow.curtain()),
            (Stage::Play, 0.0)
        );
        let sleeps = Game::new(Opens::Asleep);
        assert_eq!(
            (sleeps.flow.stage(), sleeps.flow.curtain()),
            (Stage::Asleep, 0.0)
        );
    }

    /// The game is asked for a scene only once the picture is dark, and the picture comes back
    /// only once the scene is in. The stage changes in the dark between.
    #[test]
    fn a_scene_changes_only_in_the_dark() {
        let mut game = Game::new(Opens::InPlay);
        game.flow.travel("scenes/a.ron", Cover::All, Stage::Menu);
        while game.cx.ui.front.open.is_none() {
            assert_eq!(game.flow.stage(), Stage::Play, "not yet dark");
            game.frame();
        }
        assert_eq!((game.flow.stage(), game.flow.curtain()), (Stage::Menu, 1.0));
        let arrived = loop {
            let happened = game.frame();
            if happened.is_some() {
                break happened;
            }
            assert_eq!(game.flow.curtain(), 1.0, "dark until it's in");
        };
        assert_eq!(arrived, Some(Happened::Arrived("scenes/a.ron".to_owned())));
        assert_eq!(game.flow.scene(), Some("scenes/a.ron"));
        assert_eq!(game.until(1.0), None);
        assert_eq!(game.flow.curtain(), 0.0);
    }

    /// Only the last of several previews asked for arrives, though the game was asked for an
    /// earlier one first and is slow to change to it.
    #[test]
    fn the_last_of_several_previews_arrives() {
        let mut game = Game::new(Opens::InPlay);
        game.late = 6;
        game.flow.go(Stage::Menu);
        game.flow.travel("scenes/a.ron", Cover::World, Stage::Menu);
        while game.asks == 0 {
            assert_eq!(game.frame(), None);
        }
        game.flow.travel("scenes/b.ron", Cover::World, Stage::Menu);
        let arrived = game.until(5.0);
        assert_eq!(arrived, Some(Happened::Arrived("scenes/b.ron".to_owned())));
        assert_eq!(game.cx.world().scene(), Some("scenes/b.ron"));
        assert_eq!(game.flow.curtain(), 0.0, "the menus never went dark");
        // Moved on before it was dark, the game is asked for the last alone.
        let asks = game.asks;
        game.until(1.0);
        game.flow.travel("scenes/a.ron", Cover::World, Stage::Menu);
        game.frame();
        game.flow.travel("scenes/c.ron", Cover::World, Stage::Menu);
        let arrived = game.until(5.0);
        assert_eq!(arrived, Some(Happened::Arrived("scenes/c.ron".to_owned())));
        assert_eq!(game.asks, asks + 1);
    }

    /// A scene that's refused, or that no layer changes to, gives the picture back.
    #[test]
    fn a_scene_that_doesnt_come_gives_the_picture_back() {
        let failed = Some(Happened::Failed("scenes/a.ron".to_owned()));
        let mut refuses = Game::new(Opens::InPlay);
        refuses.refuses = true;
        (refuses.flow).travel("scenes/a.ron", Cover::All, Stage::Play);
        assert_eq!(refuses.until(1.0), failed);
        let mut ignores = Game::new(Opens::InPlay);
        ignores.late = u32::MAX;
        (ignores.flow).travel("scenes/a.ron", Cover::All, Stage::Play);
        assert_eq!(ignores.until(LONGEST_ASK.as_secs_f32() + 1.0), failed);
        ignores.until(1.0);
        assert_eq!(ignores.flow.curtain(), 0.0);
        assert!(!ignores.flow.travels());
    }

    /// The boot opens on the scene there is once that has loaded, or on the one on its way in.
    #[test]
    fn the_boot_opens_once_whats_behind_it_is_in() {
        let mut game = Game::new(Opens::OnMenus);
        game.flow.reveal(Stage::Title);
        assert_eq!(game.flow.stage(), Stage::Title);
        for _ in 0..SETTLING - 1 {
            assert_eq!(game.frame(), None);
            assert_eq!(game.flow.curtain(), 1.0, "dark until it has settled");
        }
        assert_eq!(game.until(1.0), None, "no scene changed");
        assert_eq!((game.flow.curtain(), game.asks), (0.0, 0));

        let mut game = Game::new(Opens::OnMenus);
        game.late = 5;
        game.flow.travel("scenes/a.ron", Cover::All, Stage::Boot);
        game.frame();
        game.flow.reveal(Stage::Title);
        assert_eq!((game.frame(), game.flow.curtain()), (None, 1.0));
        let arrived = game.until(1.0);
        assert_eq!(arrived, Some(Happened::Arrived("scenes/a.ron".to_owned())));
        assert_eq!((game.flow.stage(), game.asks), (Stage::Title, 1));
    }

    /// A scene that the game changes to itself, such as its next level, is the one there is.
    #[test]
    fn a_scene_the_game_changes_to_is_the_one_there_is() {
        let mut game = Game::new(Opens::InPlay);
        assert_eq!(game.until(0.1), None);
        game.asked.push(("scenes/b.ron".to_owned(), 1));
        let arrived = Some(Happened::Arrived("scenes/b.ron".to_owned()));
        assert_eq!(game.until(0.1), arrived);
        assert_eq!((game.flow.scene(), game.asks), (Some("scenes/b.ron"), 0));
        assert_eq!(game.until(0.1), None, "once");
        let mut restored = Flow::default();
        restored.open(Opens::InPlay, Some("scenes/b.ron"), false);
        assert_eq!(restored.update(&mut game.cx, FRAME), None);
    }

    /// A pause holds the world until it's dark, when a scene on its way needs a tick to change by.
    #[test]
    fn a_pause_holds_the_world_until_a_scene_needs_its_tick() {
        let mut game = Game::new(Opens::InPlay);
        assert!(!game.flow.holds());
        game.flow.go(Stage::Pause);
        assert!(game.flow.holds());
        for to in [Stage::Play, Stage::Pause] {
            game.flow.go(Stage::Pause);
            game.flow.travel("scenes/a.ron", Cover::All, to);
            while game.cx.ui.front.open.is_none() {
                assert!(game.flow.holds(), "as it goes dark");
                assert_eq!(game.frame(), None);
            }
            assert_eq!(game.flow.curtain(), 1.0);
            assert!(!game.flow.holds(), "once the game is asked for it");
            assert!(game.until(2.0).is_some());
        }
    }

    /// A level that takes long to load holds still in the dark after its first frames, and goes on
    /// as it's seen.
    #[test]
    fn a_level_waits_for_the_picture() {
        let mut game = Game::new(Opens::OnMenus);
        game.flow.go(Stage::Menu);
        game.flow.travel("scenes/a.ron", Cover::All, Stage::Play);
        game.cx.gpu.streamed.assets = 1;
        let loads = |flow: &Flow| match flow.travel.as_ref().map(|travel| travel.step) {
            Some(Step::Loading { frames, .. }) => Some(frames),
            _ => None,
        };
        for _ in 0..120 {
            assert_eq!(game.frame(), None);
            let held = loads(&game.flow).is_some_and(|frames| frames >= SETTLING);
            assert_eq!(game.flow.holds(), held);
        }
        assert!(game.flow.holds());
        // Counted from when all of it is there, not from when the scene changed.
        game.cx.gpu.streamed.assets = 0;
        let shows = |game: &mut Game| (1..200).find(|_| game.frame().is_some());
        assert_eq!(shows(&mut game), Some(SETTLING));
        assert!(!game.flow.holds());
    }

    /// The picture comes back once the bounce light has settled round all that loaded, or after
    /// [`LONGEST_SETTLING`] frames if it never does.
    #[test]
    fn a_scene_shows_once_its_light_has_settled() {
        let shows = |settles: u32| {
            let mut game = Game::new(Opens::InPlay);
            game.flow.travel("scenes/a.ron", Cover::All, Stage::Play);
            game.cx.gpu.light_settling = true;
            game.cx.gpu.streamed.assets = 1;
            assert_eq!(game.until(2.0), None);
            game.cx.gpu.streamed.assets = 0;
            (1..200).find(|&frame| {
                game.cx.gpu.light_settling = frame < settles;
                game.frame().is_some()
            })
        };
        assert_eq!(shows(45), Some(45));
        assert_eq!(shows(200), Some(LONGEST_SETTLING));
    }
}
