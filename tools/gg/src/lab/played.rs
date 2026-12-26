//! A view as a player has it: at their render scale, as it moves, and in a world where something
//! always moves. A game's [`PLAYED`] says which views are played and how, because where there's room
//! to walk is the scene's.

use std::fs;

use gg_api::{Failure, Viewpoint};
use gg_core::math::{DVec3, Quat, Vec3};
use gg_lab::played::{Named, live, moved};
use gg_lab::show::{self, Tonemapper};
use gg_lab::surface::Blocks;
use gg_lab::{Image, Surfaces, flip};
use serde_json::json;

use super::game::{Game, SCORED};
use super::{Lab, SKIPPED, failed, filed, filmed};

/// The file beside a game's scores with a line a view it plays: how, then the view's name. `#` starts
/// a comment line.
pub(super) const PLAYED: &str = "render_lab.played";

/// The render scale that a player's settings start with on a high-density display.
pub(super) const SCALE: f32 = 0.75;

/// The frames of a move: those before the view sets off, those it moves for, about a second, and those
/// it then stands still for.
const WAITS: u32 = 8;
const MOVES: u32 = 64;
const RESTS: u32 = 32;

/// How far a frame of walking goes, in units: 1.4 m/s at 60 frames a second.
const STEP: f64 = 0.023;

/// How far a frame of turning goes, in radians: half a degree, some 6 pixels of a view 720 high.
const TURN: f32 = 0.5 * std::f32::consts::PI / 180.0;

/// The frames that a world lives for before its light counts. A probe's mean over a still world fades
/// from what it holds in some 40 updates, which come up to 30 frames apart.
const LIVES: u64 = 2_500;

/// How a view is played.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum How {
    /// It walks the way it faces.
    Walk,
    /// It turns to its left.
    Turn,
    /// Something it doesn't see keeps moving.
    Live,
    /// Its frames are timed against another build's.
    Timed,
}

impl How {
    fn named(name: &str) -> Option<Self> {
        Some(match name {
            "walk" => Self::Walk,
            "turn" => Self::Turn,
            "live" => Self::Live,
            "time" => Self::Timed,
            _ => return None,
        })
    }

    /// Whether the view moves.
    fn moves(self) -> bool {
        matches!(self, Self::Walk | Self::Turn)
    }

    /// Each frame's viewpoint of a move from `start`.
    fn path(self, start: Viewpoint) -> Vec<Viewpoint> {
        let facing = Quat::from_array(start.rotation);
        let ahead = (facing * Vec3::NEG_Z).as_dvec3().with_y(0.0);
        let ahead = ahead.normalize_or_zero();
        let frames = 0..WAITS + MOVES + RESTS;
        let steps = frames.map(|frame| (frame + 1).saturating_sub(WAITS).min(MOVES));
        let at = |steps: u32| match self {
            Self::Walk => Viewpoint {
                position: (DVec3::from(start.position) + ahead * STEP * f64::from(steps)).into(),
                ..start
            },
            _ => Viewpoint {
                rotation: (Quat::from_rotation_y(TURN * steps as f32) * facing).into(),
                ..start
            },
        };
        steps.map(at).collect()
    }
}

/// The views played, by a [`PLAYED`]'s lines.
#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct Played(Vec<(How, String)>);

impl Played {
    /// Those of a file's `text`, or its first line that doesn't read and why.
    pub(super) fn read(text: &str) -> Result<Self, (usize, String)> {
        let mut played: Vec<(How, String)> = Vec::new();
        for (at, line) in (1..).zip(text.lines()) {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let (how, view) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
            let view = view.trim_start();
            let Some(named) = How::named(how) else {
                let why = format!("it starts with `{how}`, not `walk`, `turn`, `live` or `time`");
                return Err((at, why));
            };
            if view.is_empty() {
                return Err((at, format!("it names no view to `{how}`")));
            }
            let again = |&(how, ref of): &(How, String)| {
                of == view && (how == named || how.moves() && named.moves())
            };
            if played.iter().any(again) {
                return Err((at, format!("{view} has a line of its kind already")));
            }
            played.push((named, view.to_owned()));
        }
        Ok(Self(played))
    }

    /// Whether `view` is played so.
    pub(super) fn has(&self, how: How, view: &str) -> bool {
        self.0.iter().any(|(of, name)| *of == how && name == view)
    }

    /// How `view` moves, if it does.
    fn motion(&self, view: &str) -> Option<How> {
        let mut played = self.0.iter();
        let found = played.find(|(how, name)| how.moves() && name == view);
        found.map(|&(how, _)| how)
    }

    /// The first view named whose scene isn't `known`.
    pub(super) fn astray(&self, known: impl Fn(&str) -> bool) -> Option<&str> {
        let mut named = self.0.iter().map(|(_, view)| view.as_str());
        named.find(|view| !known(view.split('/').next().unwrap_or(view)))
    }

    /// The first view named that `there` doesn't have, though it has others of its scene.
    pub(super) fn gone(&self, there: &[String]) -> Option<&str> {
        let scene = |view: &str| view.split('/').next().map(str::to_owned);
        let named = self.0.iter().map(|(_, view)| view);
        let mut gone = named.filter(|&view| {
            let of_scene = there.iter().any(|known| scene(known) == scene(view));
            of_scene && !there.contains(view)
        });
        gone.next().map(String::as_str)
    }
}

/// A view as it stood still, which its playing is held to.
#[derive(Clone, Copy)]
pub(super) struct Stood<'a> {
    pub(super) name: &'a str,
    pub(super) seen: Viewpoint,
    pub(super) surfaces: &'a Surfaces,
    pub(super) traced: &'a Image,
    /// What its light is multiplied by to be shown, and how it's shown.
    pub(super) brighter: f32,
    pub(super) tonemapper: Tonemapper,
}

/// What playing a view found: its scores, and it moving and held still at the same place, if it moved.
#[derive(Default)]
pub(super) struct Found {
    pub(super) scores: Named,
    pub(super) moved: Option<[Image; 2]>,
}

impl Lab<'_> {
    /// Plays the view that `stood`, as the game's file says to. It's left as the game has it, with some
    /// passes left out.
    pub(super) fn play(&self, game: &mut Game, stood: Stood<'_>) -> Result<Found, Failure> {
        let mut found = Found::default();
        if let Some(motion) = self.played.motion(stood.name) {
            let frames = WAITS + MOVES + RESTS;
            // Only a size asked for by hand is as large.
            if filmed(self.asked.size, frames) < frames {
                super::told(&format!(
                    "{}: not moved, because a view this large can't be filmed for {frames} frames",
                    stood.name
                ));
            } else {
                let shown = self.scaled(game, stood, &mut found)?;
                self.moved(game, stood, motion, &shown, &mut found)?;
            }
        }
        if self.played.has(How::Live, stood.name) {
            self.live(game, stood, &mut found)?;
        }
        Ok(found)
    }

    /// Scores the view at a player's render scale against the paths. Answers it as shown and its light
    /// alone, which differ where the game's UI covers it.
    fn scaled(
        &self,
        game: &mut Game,
        stood: Stood<'_>,
        found: &mut Found,
    ) -> Result<[Blocks; 2], Failure> {
        game.viewport(json!({"skip": SKIPPED, "render_scale": SCALE}))?;
        let cut = game.cut()?;
        game.reach(cut + SCORED)?;
        let light = self.light(game, json!({}))?;
        let [seen] = self.filmed(game, 1, &[], [0])?;
        let bare = show::shown(&light, stood.tonemapper);
        let [light, traced] = [&light, stood.traced].map(|light| {
            let light = gg_lab::mixed(&[(stood.brighter, light)]);
            show::shown(&light, stood.tonemapper)
        });
        let flip = flip::mean(&traced, &light, stood.surfaces).map_err(failed)?;
        found.scores.push(("s.flip", Some(flip)));
        Ok([seen, bare].map(|picture| Blocks::of(&picture)))
    }

    /// Moves the view at a player's render scale, and scores its picture against its own once it's held
    /// still where it stopped.
    fn moved(
        &self,
        game: &mut Game,
        stood: Stood<'_>,
        motion: How,
        [seen, bare]: &[Blocks; 2],
        found: &mut Found,
    ) -> Result<(), Failure> {
        // What a player sees, but for the exposure, which takes seconds to follow by design.
        let shown = json!({"skip": ["auto_exposure"], "render_scale": SCALE});
        game.viewport(shown)?;
        let cut = game.cut()?;
        game.reach(cut + SCORED)?;
        let path = motion.path(stood.seen);
        let [last, after] =
            [WAITS + MOVES, WAITS + MOVES + RESTS].map(|frames| frames as usize - 1);
        let stopped = path[after];
        let [last, after] = self.filmed(game, path.len() as u32, &path, [last, after])?;

        game.viewport(json!({"viewpoint": stopped}))?;
        let first = game.frames()?;
        game.reach(first + SCORED)?;
        let [held] = self.filmed(game, 1, &[], [0])?;
        // Parts of the light come as large as they're drawn.
        game.viewport(json!({"render_scale": null}))?;
        let (mut surfaces, _) = self.showing(game)?;
        surfaces.leave_out_ui(seen, bare).map_err(failed)?;
        game.viewport(json!({"viewpoint": null}))?;
        found
            .scores
            .extend(moved(&surfaces, &held, &last, &after).map_err(failed)?);
        found.moved = Some([last, held]);
        Ok(())
    }

    /// The frames `kept` of the next `count`, as the view shows them, each from the next of `path` if it
    /// has any.
    fn filmed<const N: usize>(
        &self,
        game: &mut Game,
        count: u32,
        path: &[Viewpoint],
        kept: [usize; N],
    ) -> Result<[Image; N], Failure> {
        let folder = self.out.join(format!("moves-{}", game.pid()));
        filed(fs::create_dir_all(&folder), "make", &folder)?;
        let read = game.film(&folder, count, path).and_then(|frames| {
            let read = |at: usize| {
                let path = &frames[at];
                let file = filed(fs::read(path), "read", path)?;
                show::read_png(&file).map_err(|why| failed(format!("{}: {why}", path.display())))
            };
            kept.into_iter().map(read).collect::<Result<Vec<_>, _>>()
        });
        filed(fs::remove_dir_all(&folder), "remove", &folder)?;
        let read: [Image; N] = read?.try_into().expect("a frame of each kept");
        Ok(read)
    }

    /// Scores the view in a world that has moved long enough for its probes to forget it stood still.
    fn live(&self, game: &mut Game, stood: Stood<'_>, found: &mut Found) -> Result<(), Failure> {
        game.viewport(json!({"skip": SKIPPED, "render_scale": null}))?;
        let cut = game.cut()?;
        let (light, film) = game.stirred(stood.seen, |game| {
            game.reach(cut + LIVES)?;
            let light = self.light(game, json!({}))?;
            let film = self.film(game, light.size)?;
            Ok((light, film))
        })?;
        let scores = live(stood.surfaces, &light, stood.traced, &film).map_err(failed)?;
        found.scores.extend(scores);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use gg_api::Projection;

    use super::*;

    #[test]
    fn a_games_file_says_how_its_views_are_played() {
        let text = "# How.\n\nwalk bistro\n  live hall/Night room \ntime hall/Night room\n";
        let played = Played::read(text).expect("a file");
        assert_eq!(played.motion("bistro"), Some(How::Walk));
        assert_eq!(played.motion("hall/Night room"), None);
        assert!(played.has(How::Live, "hall/Night room"));
        assert!(played.has(How::Timed, "hall/Night room"));
        assert!(!played.has(How::Timed, "bistro"));
        for (text, line, says) in [
            ("walk a\nrun b", 2, "not `walk`"),
            ("turn", 1, "names no view"),
            ("walk a b\nturn a b", 2, "a b has a line of its kind"),
            ("time a\n#\ntime a", 3, "already"),
        ] {
            let (at, why) = Played::read(text).expect_err("a broken file");
            assert!(at == line && why.contains(says), "{at}: {why}");
        }

        // A scene that isn't drawn here says nothing of its views.
        let there = ["hall/Day"].map(str::to_owned);
        assert_eq!(played.gone(&there), Some("hall/Night room"));
        assert_eq!(played.gone(&["yard".to_owned()]), None);
        assert_eq!(
            played.astray(|scene| scene == "bistro"),
            Some("hall/Night room")
        );
        assert_eq!(
            played.astray(|scene| ["bistro", "hall"].contains(&scene)),
            None
        );
    }

    /// The view waits, moves for a second and stops: a walk by 1.5 units over the ground it faces, and
    /// a turn by 32 degrees to the left.
    #[test]
    fn a_view_walks_and_turns() {
        // Facing -X, and down by 45 degrees.
        let facing = Quat::from_rotation_y(std::f32::consts::FRAC_PI_2)
            * Quat::from_rotation_x(-std::f32::consts::FRAC_PI_4);
        let start = Viewpoint {
            position: [100.0, 2.0, 3.0],
            rotation: facing.into(),
            projection: Projection::Perspective {
                fov: 1.0,
                near: 0.1,
            },
        };
        let [walk, turn] = [How::Walk, How::Turn].map(|how| how.path(start));
        for path in [&walk, &turn] {
            assert_eq!(path.len(), 104);
            assert_eq!(path[7], start);
            assert_ne!(path[8], start);
            assert_ne!(path[70], path[71]);
            assert_eq!(path[71], path[103]);
        }
        let gone = DVec3::from(walk[103].position) - DVec3::from(start.position);
        assert!(gone.distance(DVec3::NEG_X * 1.472) < 1e-4, "{gone}");
        assert_eq!(walk[103].rotation, start.rotation);
        let turned = Quat::from_array(turn[103].rotation);
        let left = (turned * Vec3::NEG_Z).with_y(0.0).normalize();
        let degrees = left.angle_between(Vec3::NEG_X) * 180.0 / std::f32::consts::PI;
        assert!((degrees - 32.0).abs() < 0.01, "{degrees}");
        assert!(left.z > 0.0, "to the left of -X is +Z: {left}");
        assert_eq!(turn[103].position, start.position);
    }
}
