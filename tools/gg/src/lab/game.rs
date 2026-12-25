//! The game as the lab runs it: a release build, headless and paused, stopped with the lab.

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{Captured, Client, EntityList, Failure, Framed, Listed, Status, ViewportState};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::codes;
use crate::game::{Pick, connect};
use crate::ops::kill_and_wait;

/// The longest it may take to start serving.
const START: Duration = Duration::from_secs(120);

/// The longest a call may take but one that waits for paths, which the game itself ends once
/// pixels take none.
const ANSWER: Duration = Duration::from_secs(120);

/// The longest a view's meshes and textures may take to reach the GPU.
const LOAD: Duration = Duration::from_secs(300);

/// The frames drawn between the engine saying a view's light has settled and its capture.
///
/// The engine says so once bounce light's probes have (`Captured::streaming` is false), but what
/// averages over frames, such as antialiasing, ambient occlusion, reflections and the probes'
/// own slow end, goes on. So the scores are of what a view shows a few seconds in: after 1,500
/// frames, the median error of the lab's window room is 0.01 less, and its room of emitters' is the
/// same.
pub(super) const SETTLE: u64 = 128;

/// The ticks a scene runs before its capture: a second, so what falls has landed.
pub(super) const TICKS: u64 = 64;

/// A running game, which ends as this drops.
pub(super) struct Game {
    child: Child,
    /// Held open: the game ends as it closes, so also if gg is killed.
    stdin: Option<ChildStdin>,
    client: Client,
}

/// A view of the open scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct View {
    /// Its name and its place among the scene's, or `None` for a scene with one camera.
    pub(super) named: Option<(String, u32)>,
    /// Its environment's tonemapper, as a scene file names it.
    pub(super) tonemapper: String,
    /// Its environment's kind of sky, likewise.
    pub(super) sky: String,
}

impl Game {
    /// Starts `exe` with a view of `size`, its output at the end of the file `log`.
    pub(super) fn start(
        exe: &Path,
        size: [u32; 2],
        log: &Path,
        pick: &Pick,
    ) -> Result<Self, Failure> {
        let failed = |what: String| Failure::new(codes::GG_RENDER_LAB, what);
        let file = (OpenOptions::new().create(true).append(true).open(log))
            .and_then(|file| Ok((file.try_clone()?, file)))
            .map_err(|error| failed(format!("can't write {}: {error}", log.display())))?;
        let mut command = Command::new(exe);
        command
            .args([
                "--headless",
                "--no-menu",
                "--stopped",
                "--paused",
                "--supervised",
            ])
            .args(["--size", &format!("{}x{}", size[0], size[1])])
            .stdin(Stdio::piped())
            .stdout(file.0)
            .stderr(file.1);
        let mut child = command
            .spawn()
            .map_err(|error| failed(format!("can't run {}: {error}", exe.display())))?;
        let stdin = child.stdin.take();
        let pick = Pick {
            pid: Some(child.id()),
            ..pick.clone()
        };
        let started = Instant::now();
        let client = loop {
            if let Ok(Some(status)) = child.try_wait() {
                let log = log.display();
                return Err(failed(format!(
                    "the game ended as it started, {status}: see {log}"
                )));
            }
            match connect(&pick) {
                Ok(client) => break client,
                Err(failure) if started.elapsed() > START => {
                    kill_and_wait(&mut child);
                    return Err(failure);
                }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        };
        let mut game = Self {
            child,
            stdin,
            client,
        };
        game.client.set_timeout(Some(ANSWER))?;
        Ok(game)
    }

    fn call<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> Result<T, Failure> {
        self.client.call_as(method, params)
    }

    pub(super) fn pid(&self) -> u32 {
        self.child.id()
    }

    /// The digest of the path tracer it was built with.
    pub(super) fn tracer(&mut self) -> Result<String, Failure> {
        let state: ViewportState = self.call("viewport", json!({}))?;
        state.tracer.ok_or_else(|| {
            let message = "the game's engine is older than the lab: it names no tracer";
            Failure::new(codes::GG_RENDER_LAB, message)
        })
    }

    /// Opens the scene at `path` afresh, as edited: its first tick is still to run.
    pub(super) fn open(&mut self, path: &Path) -> Result<(), Failure> {
        let _: Value = self.call("stop", json!({}))?;
        let open = json!({"action": "open", "path": path, "discard": true});
        let _: Value = self.call("scene", open)?;
        let _: Value = self.call("play", json!({}))?;
        Ok(())
    }

    /// Picks `view` in the scene just opened, as its key does, and runs it for [`TICKS`].
    ///
    /// So each run draws the same moment, whichever views it draws.
    pub(super) fn show(&mut self, view: &View) -> Result<(), Failure> {
        let mut left = TICKS;
        for key in view.named.iter().flat_map(|(_, order)| keys(*order)) {
            let press = json!([{"key": {"key": key, "pressed": true}}]);
            let _: Value = self.call("input", json!({"events": press, "hold": 1}))?;
            left -= 1;
        }
        let _: Value = self.call("step", json!({"ticks": left}))?;
        Ok(())
    }

    /// Every entity with `component`.
    pub(super) fn with(&mut self, component: &str) -> Result<Vec<Listed>, Failure> {
        let asked = json!({"with": component, "take": 1000});
        Ok(self.call::<EntityList>("entities", asked)?.entities)
    }

    /// The open scene's views, in their order, or its one view.
    pub(super) fn views(&mut self) -> Result<Vec<View>, Failure> {
        let mut views = Vec::new();
        for entity in self.with("View")? {
            let whole: Value = self.call("entity", json!({"id": entity.id}))?;
            let components = &whole["components"];
            let order = components["View"]["order"].as_u64().unwrap_or(1);
            views.push(View {
                named: Some((entity.name.unwrap_or(entity.id), order as u32)),
                tonemapper: of_environment(components, "tonemapper"),
                sky: of_environment(components, "sky"),
            });
        }
        views.sort_by_key(|view| view.named.as_ref().map(|(_, order)| *order));
        // An environment apart from the cameras' applies to each view without its own.
        let mut shared = None;
        for entity in self.with("Environment")? {
            let whole: Value = self.call("entity", json!({"id": entity.id}))?;
            let components = &whole["components"];
            if components["Camera"].is_null() || components["Camera"]["primary"] == true {
                let of = |field| of_environment(components, field);
                shared.get_or_insert_with(|| [of("tonemapper"), of("sky")]);
            }
        }
        let shared = shared.unwrap_or_else(|| ["None", "ClearColor"].map(str::to_owned));
        let [tonemapper, sky] = shared;
        if views.is_empty() {
            return Ok(vec![View {
                named: None,
                tonemapper,
                sky,
            }]);
        }
        for view in views.iter_mut().filter(|view| view.tonemapper.is_empty()) {
            view.tonemapper.clone_from(&tonemapper);
            view.sky.clone_from(&sky);
        }
        Ok(views)
    }

    /// Sets the viewport's `settings`, and answers the viewport.
    pub(super) fn viewport(&mut self, settings: Value) -> Result<ViewportState, Failure> {
        self.call("viewport", settings)
    }

    /// Waits until the view shows everything it holds and its light has settled.
    pub(super) fn settle(&mut self) -> Result<(), Failure> {
        let started = Instant::now();
        loop {
            // A pixel alone waits as a capture does, up to 10 s, and writes nothing.
            let seen: Captured = self.call("capture", json!({"at": [0, 0]}))?;
            if !seen.streaming {
                break;
            }
            if started.elapsed() > LOAD {
                let message = "the view's meshes, textures or bounce light didn't settle in 300 s";
                return Err(Failure::new(codes::GG_RENDER_LAB, message));
            }
        }
        let first = self.frames()?;
        self.reach(first + SETTLE)
    }

    /// The frames the run has drawn.
    pub(super) fn frames(&mut self) -> Result<u64, Failure> {
        Ok(self.call::<Status>("status", json!({}))?.frames)
    }

    /// Waits until the run has drawn `frames` frames.
    pub(super) fn reach(&mut self, frames: u64) -> Result<(), Failure> {
        while self.frames()? < frames {
            thread::sleep(Duration::from_millis(10));
        }
        Ok(())
    }

    /// Captures `count` frames in a row, none skipped, as the view shows them: PNGs in `folder`,
    /// which is there, in their order.
    pub(super) fn film(&mut self, folder: &Path, count: u32) -> Result<Vec<PathBuf>, Failure> {
        let asked = json!({"dir": folder, "count": count});
        let frames = self.call::<Framed>("frames", asked)?.frames;
        Ok(frames.into_iter().map(|frame| frame.path).collect())
    }

    /// Captures the view's light at `path`, with `more` of the capture's parameters.
    pub(super) fn capture(&mut self, path: &Path, more: Value) -> Result<Captured, Failure> {
        let mut params = more;
        params["path"] = json!(path);
        let waits = !params["paths"].is_null();
        // The game fails one whose pixels take no more paths, so no answer here means that it
        // still traces, or that it ended, which closes the connection.
        self.client.set_timeout((!waits).then_some(ANSWER))?;
        let captured = self.call("capture", params);
        self.client.set_timeout(Some(ANSWER))?;
        captured
    }
}

impl Drop for Game {
    /// Ends it as `quit` does, or kills it after a few seconds.
    fn drop(&mut self) {
        drop(self.stdin.take());
        let started = Instant::now();
        while started.elapsed() < Duration::from_secs(5) {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        kill_and_wait(&mut self.child);
    }
}

/// The keys that pick a scene's view of `order`: 1 to 9 and 0 for the tenth, then V for each past
/// it.
fn keys(order: u32) -> impl Iterator<Item = String> {
    let digit = format!("Digit{}", order.clamp(1, 10) % 10);
    let next = (10..order).flat_map(|_| ["KeyV".to_owned()]);
    std::iter::once(digit).chain(next)
}

/// The variant that `field` of an entity's environment is, or nothing for one without.
fn of_environment(components: &Value, field: &str) -> String {
    match &components["Environment"][field] {
        Value::String(name) => name.clone(),
        // One that holds something is an object of its name.
        Value::Object(variant) => variant.keys().next().cloned().unwrap_or_default(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn views_past_the_tenth_are_stepped_to() {
        let keys = |order| keys(order).collect::<Vec<_>>();
        assert_eq!(keys(1), ["Digit1"]);
        assert_eq!(keys(10), ["Digit0"]);
        assert_eq!(keys(12), ["Digit0", "KeyV", "KeyV"]);
    }
}
