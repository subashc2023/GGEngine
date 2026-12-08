//! The front end's stages, from launch to exit, and the changes of scene between them.
//!
//! [`Flow`] knows nothing of how its screens look. It says which stage the run is in, how dark the
//! picture is, and whether the world holds. The screens draw by it and tell it what the player
//! chose.
//!
//! A change of scene is never seen. The picture goes dark, the game is asked for the scene
//! ([`Event::OpenScene`](crate::Event::OpenScene)), and the picture comes back once the scene is in
//! and what it needs has loaded. [`Cover`] says what goes dark: everything, or only the world
//! behind the menus.

use std::path::Path;

use tracing::warn;

use super::Opens;
use super::motion::Fade;
use crate::Context;
use crate::scene_change::{Refused, SceneIn};

/// Where the run is, from launch to exit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Stage {
    /// No player opened the run: the front end does nothing.
    #[default]
    Asleep,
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

/// The frames a new scene draws in the dark, so temporal effects have settled when it's seen.
const SETTLING: u32 = 8;

/// The longest a scene's loading keeps the picture dark, in seconds. What's left streams in view.
const LONGEST_LOAD: f32 = 10.0;

/// How long the game has to change to a scene asked for, in seconds. A change takes a tick.
const LONGEST_ASK: f32 = 3.0;

/// A scene on its way in.
#[derive(Clone, Debug)]
struct Travel {
    scene: String,
    cover: Cover,
    /// The stage it leads to, once dark.
    to: Stage,
    step: Step,
}

#[derive(Clone, Copy, Debug)]
enum Step {
    /// Going dark.
    Closing,
    /// Asked for, when the world had seen this many changes and refusals, this long ago.
    Asked {
        changes: u64,
        refused: u64,
        waited: f32,
    },
    /// In, and loading: the frames drawn and the time since.
    Loading { frames: u32, waited: f32 },
}

/// What happened in a frame that the screens answer to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Happened {
    /// The scene at this path is in, and the picture is coming back.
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
    /// The scene last arrived at, by its path.
    scene: Option<String>,
}

impl Flow {
    /// Starts as the run opens.
    pub(super) fn open(&mut self, opens: Opens) {
        let stage = match opens {
            Opens::Asleep => Stage::Asleep,
            Opens::InPlay => Stage::Play,
            Opens::OnMenus => Stage::Boot,
        };
        *self = Self {
            stage,
            // Black from the first frame, so the game's start scene never flashes by.
            curtain: Fade::new(f32::from(u8::from(stage == Stage::Boot))),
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

    /// The scene last arrived at, by its path. `None` in the scene the run started in.
    pub(super) fn scene(&self) -> Option<&str> {
        self.scene.as_deref()
    }

    /// Whether the world holds still: while paused, unless a scene on its way in needs a tick.
    pub(super) fn holds(&self) -> bool {
        self.stage == Stage::Pause && self.travel.is_none()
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
            scene: scene.to_owned(),
            cover,
            to: stage,
            step: Step::Closing,
        });
    }

    /// Goes on for a frame of `dt` seconds. Returns what happened, if anything did.
    pub(super) fn update(&mut self, cx: &mut Context, dt: f32) -> Option<Happened> {
        self.since += dt;
        let covered = self.travel.as_ref().map(|travel| travel.cover);
        let all = covered == Some(Cover::All) || matches!(self.stage, Stage::Boot | Stage::Leaving);
        let close = |on: bool| f32::from(u8::from(on));
        let (closing, opening) = times(Cover::All);
        let seconds = match (self.stage, all) {
            (Stage::Leaving, _) => LEAVING,
            (_, true) => closing,
            (_, false) => opening,
        };
        self.curtain.step(close(all), seconds, dt);
        let world = covered == Some(Cover::World);
        let (closing, opening) = times(Cover::World);
        let seconds = if world { closing } else { opening };
        self.veil.step(close(world), seconds, dt);
        self.go_on(cx, dt)
    }

    /// Takes the scene on its way a step further.
    fn go_on(&mut self, cx: &mut Context, dt: f32) -> Option<Happened> {
        let travel = self.travel.as_mut()?;
        let seen = changes(cx);
        match &mut travel.step {
            Step::Closing => {
                let dark = match travel.cover {
                    Cover::All => self.curtain,
                    Cover::World => self.veil,
                };
                if dark.at() < 1.0 {
                    return None;
                }
                cx.front.open = Some(travel.scene.clone());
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
                if changed && cx.world().scene() == Some(travel.scene.as_str()) {
                    travel.step = Step::Loading {
                        frames: 0,
                        waited: 0.0,
                    };
                    return None;
                }
                let refused = seen.1 > *refused;
                if !refused && *waited < LONGEST_ASK {
                    return None;
                }
                if !refused {
                    warn!(
                        code = "front_end.scene_ignored",
                        scene = &*travel.scene,
                        "The front end asked for {:?} {LONGEST_ASK} s ago and the world's scene \
                         hasn't changed. A layer of the game handles `Event::OpenScene` by a \
                         command whose tick calls `World::change_scene`",
                        travel.scene
                    );
                }
                let scene = self.travel.take().map(|travel| travel.scene);
                scene.map(Happened::Failed)
            }
            Step::Loading { frames, waited } => {
                *frames += 1;
                *waited += dt;
                let loaded = cx.loading().is_empty() && *frames >= SETTLING;
                if !loaded && *waited < LONGEST_LOAD {
                    return None;
                }
                let scene = self.travel.take()?.scene;
                self.scene = Some(scene.clone());
                Some(Happened::Arrived(scene))
            }
        }
    }
}

/// How many times the world's scene has changed, and how many changes were refused.
fn changes(cx: &Context) -> (u64, u64) {
    let world = cx.world();
    (
        world.resource::<SceneIn>().map_or(0, |scene| scene.changes),
        world
            .resource::<Refused>()
            .map_or(0, |refused| refused.count),
    )
}

/// Whether `scene`, a path from the asset root, is the scene the run starts in.
pub(super) fn starts_in(cx: &Context, scene: &str) -> bool {
    let start = cx.start.as_deref();
    start.is_some_and(|start| start == cx.resolve_path(Path::new(scene)))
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
            flow.open(opens);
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
            if let Some(scene) = self.cx.front.open.take() {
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
        while game.cx.front.open.is_none() {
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
        assert_eq!(ignores.until(LONGEST_ASK + 1.0), failed);
        ignores.until(1.0);
        assert_eq!(ignores.flow.curtain(), 0.0);
        assert!(!ignores.flow.travels());
    }

    /// A pause holds the world, but not while a scene on its way needs a tick to change by.
    #[test]
    fn a_pause_holds_the_world_until_a_scene_is_on_its_way() {
        let mut game = Game::new(Opens::InPlay);
        assert!(!game.flow.holds());
        game.flow.go(Stage::Pause);
        assert!(game.flow.holds());
        game.flow.travel("scenes/a.ron", Cover::All, Stage::Play);
        assert!(!game.flow.holds());
    }
}
