//! How long a game's frames take at a player's settings, against another build of it.
//!
//! The two take turns, because a frame's time drifts by a tenth as a machine warms, more than most
//! changes cost. So a time says nothing by itself, and no file holds one.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Instant;

use gg_api::Failure;
use serde_json::json;

use super::game::{Game, View};
use super::played::{How, PLAYED, SCALE};
use super::{Held, Lab, codes, failed, filed, print, told};

/// The size of a player's view: a 14-inch MacBook Pro's display under its menu bar.
const SIZE: [u32; 2] = [3024, 1890];

/// The frames drawn once the light has settled before any is timed, and the least time that a turn's
/// are timed for.
const WARMS: u64 = 60;
const LASTS: f32 = 4.0;

/// The most that frames may take over the other build's, as a share, before they're slower. Two builds
/// that draw alike came out at most 0.003 apart, on an M5 Max that slowed by 7% meanwhile.
const SLOWER: f32 = 0.04;

/// A view's milliseconds a frame, in two turns of each build.
#[derive(Clone, Debug, PartialEq)]
struct Times {
    view: String,
    theirs: [f32; 2],
    ours: [f32; 2],
}

impl Times {
    /// How much longer our frames take than theirs, as a share.
    fn longer(&self) -> f32 {
        let [ours, theirs] = [self.ours, self.theirs].map(|[a, b]| a + b);
        ours / theirs - 1.0
    }

    /// Whether each of our turns is slower than the mean of theirs by more than [`SLOWER`]. So a turn
    /// that something else slowed down fails nothing, nor does a machine that warms.
    fn slower(&self) -> bool {
        let quicker = self.ours[0].min(self.ours[1]);
        quicker > (1.0 + SLOWER) * 0.5 * (self.theirs[0] + self.theirs[1])
    }

    /// As a line under [`HEAD`].
    fn line(&self) -> String {
        let [theirs, ours] = [self.theirs, self.ours].map(|[a, b]| format!("{a:.2} {b:.2}"));
        let longer = self.longer() * 100.0;
        format!("{theirs:>15} {ours:>15} {longer:>+7.1}%  {}", self.view)
    }
}

const HEAD: &str = "         theirs            ours   change  view";

impl Lab<'_> {
    /// Times the frames of the views of `scenes` that the game's file says to, by turns with those of
    /// `against`, or else of the build kept, and prints them. `--update` then keeps this build.
    ///
    /// Fails with `gg.render_lab_worse` if `--check` finds a view slower.
    pub(super) fn time(
        &self,
        scenes: &[(&str, PathBuf)],
        against: Option<&Path>,
    ) -> Result<(), Failure> {
        let kept = self
            .out
            .join("timed")
            .join(self.exe.file_name().unwrap_or_default());
        let theirs = match against {
            Some(exe) => Some(exe),
            None => kept.is_file().then_some(kept.as_path()),
        };
        let updates = self.asked.held == Held::Updated;
        match theirs {
            Some(theirs) => self.compared(scenes, theirs)?,
            None if updates => told("no build is kept yet to time this one against"),
            None => {
                return Err(failed(format!(
                    "no build to time this one against: `--against` names one's executable, and \
                     `--time --update` keeps this one as {}",
                    kept.display()
                )));
            }
        }
        if updates {
            let folder = kept.parent().unwrap_or(&self.out);
            filed(fs::create_dir_all(folder), "make", folder)?;
            filed(fs::copy(&self.exe, &kept), "write", &kept)?;
        }
        Ok(())
    }

    /// Times and prints the views of `scenes` in both builds.
    fn compared(&self, scenes: &[(&str, PathBuf)], theirs: &Path) -> Result<(), Failure> {
        let mut views = self.named(scenes)?;
        views.retain(|(name, ..)| self.played.has(How::Timed, name));
        if views.is_empty() {
            let file = self.project.join(PLAYED);
            let message = format!("{} says to `time` none of these views", file.display());
            return Err(failed(message));
        }
        let mut times = Vec::new();
        for (name, path, view) in views {
            // What drifts evenly over the four adds as much to one build as to the other.
            let first = self.turn(theirs, path, &view)?;
            let ours = [
                self.turn(&self.exe, path, &view)?,
                self.turn(&self.exe, path, &view)?,
            ];
            let time = Times {
                theirs: [first, self.turn(theirs, path, &view)?],
                ours,
                view: name,
            };
            told(&time.line());
            times.push(time);
        }
        let lines: Vec<String> = times.iter().map(Times::line).collect();
        let [width, height] = SIZE;
        print(&format!(
            "milliseconds a frame at {width}x{height}, a render scale of {SCALE}, two turns each\n\
             {HEAD}\n{}",
            lines.join("\n")
        ))?;
        let slower: Vec<String> = (times.iter().filter(|time| time.slower()))
            .map(|time| {
                let longer = time.longer() * 100.0;
                format!("{}: its frames take {longer:.1}% longer", time.view)
            })
            .collect();
        if slower.is_empty() || self.asked.held != Held::Checked {
            return Ok(());
        }
        Err(Failure::new(codes::GG_RENDER_LAB_WORSE, slower.join("; ")))
    }

    /// How many milliseconds a frame of `view`, in the scene at `path`, takes the game `exe`, with every
    /// pass on. A build of another checkout draws its own checkout's scene of that name.
    fn turn(&self, exe: &Path, path: &Path, view: &View) -> Result<f32, Failure> {
        let log = self.out.join("game.log");
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let game = &mut Game::start(exe, SIZE, &log, &self.pick)?;
        game.viewport(json!({"render_scale": SCALE}))?;
        game.open(Path::new(&format!("scenes/{file}")))?;
        game.show(view)?;
        game.lit()?;
        let warm = game.frames()? + WARMS;
        game.reach(warm)?;
        // A call is answered between two frames, so both ends of the time are frames' own.
        let (first, started) = (game.frames()?, Instant::now());
        loop {
            let (drawn, lasted) = (game.frames()? - first, started.elapsed().as_secs_f32());
            if lasted >= LASTS && drawn > 0 {
                return Ok(lasted * 1e3 / drawn as f32);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A build is slower once both its turns are, by more than the margin.
    #[test]
    fn a_build_is_slower_past_doubt() {
        let times = |theirs, ours| Times {
            view: "hall/Day".to_owned(),
            theirs,
            ours,
        };
        assert!(times([20.0, 20.4], [22.0, 22.2]).slower());
        assert!(!times([20.0, 20.4], [20.6, 20.6]).slower(), "within it");
        assert!(!times([20.0, 20.4], [20.3, 26.0]).slower(), "a busy turn");
        assert!(times([20.0, 22.0], [22.0, 22.4]).slower(), "as it warms");
        assert!(!times([20.0, 22.0], [20.7, 21.3]).slower(), "as it warms");
        assert!(!times([20.0, 20.4], [10.0, 10.0]).slower());
        let line = times([20.0, 20.0], [22.0, 22.0]).line();
        assert_eq!(line, "    20.00 20.00     22.00 22.00   +10.0%  hall/Day");
        assert_eq!(line.find("hall"), HEAD.find("view"));
    }
}
