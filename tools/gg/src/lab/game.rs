//! The game as the lab runs it: a release build, headless and paused, stopped with the lab.
//!
//! It ends at the first word in its log that the GPU stalls, because a GPU that keeps getting work
//! then can take the display down with it.

use std::fs::{File, OpenOptions};
use std::io::{BufRead as _, BufReader, Seek as _, SeekFrom};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use gg_api::{
    Applied, Captured, Client, EntityList, Failure, Framed, Listed, Picked, Status, Viewpoint,
    ViewportState,
};
use gg_core::gpu_turn::GpuTurn;
use gg_core::math::{DVec3, Quat, Vec3};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::codes;
use crate::game::{Pick, connect_beside};
use crate::ops::kill_and_wait;

/// The longest it may take to start serving.
const START: Duration = Duration::from_secs(120);

/// The longest a call may take but one that waits for paths, which the game itself ends once
/// pixels take none.
const ANSWER: Duration = Duration::from_secs(120);

/// The longest a view's meshes and textures may take to reach the GPU.
const LOAD: Duration = Duration::from_secs(300);

/// The frames drawn between the engine saying a view's light has settled and a capture of a part of it.
///
/// The engine says so once bounce light's probes have (`Captured::streaming` is false), but what
/// averages over frames, such as antialiasing, ambient occlusion, reflections and the probes'
/// own slow end, goes on.
pub(super) const SETTLE: u64 = 128;

/// The frames after a cut at which a view's light is scored: 8 s of them at 60 a second.
///
/// They're counted from the cut, not from when the engine says that light has settled. Then a change
/// to what the engine says moves no score but its own, unless it says so later than this: a capture
/// waits for it.
pub(super) const SCORED: u64 = 480;

/// The ticks a scene runs before its capture: a second, so what falls has landed.
pub(super) const TICKS: u64 = 64;

/// The codes by which a game's log says that the GPU stalls: gg-gpu's.
const STALLS: [&str; 3] = ["gpu.slow_wait", "gpu.hang", "gpu.device_lost"];

/// A running game, which ends as this drops, or as its GPU stalls.
pub(super) struct Game {
    child: Arc<Mutex<Child>>,
    /// Held open: the game ends as it closes, so also if gg is killed.
    stdin: Option<ChildStdin>,
    client: Client,
    pid: u32,
    /// What finds it for another connection.
    exe: PathBuf,
    pick: Pick,
    /// The stall its log told of.
    stalled: Arc<OnceLock<&'static str>>,
    log: PathBuf,
    /// Dropped last, once the game has ended.
    _turn: GpuTurn,
}

/// A view of the open scene.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct View {
    /// Its name and its place among the scene's, or `None` for a scene with one camera.
    pub(super) named: Option<(String, u32)>,
    pub(super) look: Look,
}

/// What the lab reads of a view's environment.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Look {
    /// Its tonemapper, as a scene file names it.
    pub(super) tonemapper: String,
    /// Its kind of sky, likewise.
    pub(super) sky: String,
    pub(super) exposure: Exposure,
    /// Whether it has fog.
    pub(super) fog: bool,
}

/// How a view is exposed in play.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Exposure {
    Fixed,
    /// It adapts to the mean of what's between two `percentiles`, as shares, and shows it
    /// `compensation` stops brighter.
    Adapts {
        compensation: f32,
        percentiles: [f32; 2],
    },
}

impl Game {
    /// Starts `exe` with a view of `size`, its output at the end of the file `log`, once the GPU is
    /// free.
    pub(super) fn start(
        exe: &Path,
        size: [u32; 2],
        log: &Path,
        pick: &Pick,
    ) -> Result<Self, Failure> {
        let failed = |what: String| Failure::new(codes::GG_RENDER_LAB, what);
        let turn = GpuTurn::take(|| super::told("waiting for another process's turn on the GPU"))
            .map_err(|error| failed(format!("can't take the GPU's turn: {error}")))?;
        let (file, told) = (OpenOptions::new().create(true).append(true).open(log))
            .and_then(|file| {
                let told = file.metadata()?.len();
                Ok(((file.try_clone()?, file), told))
            })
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
        let pid = child.id();
        let child = Arc::new(Mutex::new(child));
        let stalled = Arc::default();
        thread::spawn({
            let (child, stalled, log) = (Arc::clone(&child), Arc::clone(&stalled), log.to_owned());
            move || watch(&child, &log, told, &stalled)
        });
        let pick = Pick {
            pid: Some(pid),
            ..pick.clone()
        };
        let started = Instant::now();
        let client = loop {
            let ended = held(&child).try_wait();
            if let Ok(Some(status)) = ended {
                if let Some(code) = stalled.get() {
                    return Err(stall(code, log));
                }
                let log = log.display();
                return Err(failed(format!(
                    "the game ended as it started, {status}: see {log}"
                )));
            }
            match connect_beside(exe, &pick) {
                Ok(client) => break client,
                Err(failure) if started.elapsed() > START => {
                    kill_and_wait(&mut held(&child));
                    return Err(failure);
                }
                Err(_) => thread::sleep(Duration::from_millis(100)),
            }
        };
        let mut game = Self {
            child,
            stdin,
            client,
            pid,
            exe: exe.to_owned(),
            pick,
            stalled,
            log: log.to_owned(),
            _turn: turn,
        };
        game.client.set_timeout(Some(ANSWER))?;
        Ok(game)
    }

    /// Fails with the GPU's stall if that's what ended the game.
    fn call<T: DeserializeOwned>(&mut self, method: &str, params: Value) -> Result<T, Failure> {
        let answer = self.client.call_as(method, params);
        answer.map_err(|failure| match self.stalled.get() {
            Some(code) => stall(code, &self.log),
            None => failure,
        })
    }

    pub(super) fn pid(&self) -> u32 {
        self.pid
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
        // An environment apart from the cameras' applies to each view without its own.
        let mut shared = None;
        for entity in self.with("Environment")? {
            let whole: Value = self.call("entity", json!({"id": entity.id}))?;
            let components = &whole["components"];
            if components["Camera"].is_null() || components["Camera"]["primary"] == true {
                shared = shared.or_else(|| Look::of(components));
            }
        }
        let shared = shared.unwrap_or_else(|| Look {
            tonemapper: "None".to_owned(),
            sky: "ClearColor".to_owned(),
            exposure: Exposure::Fixed,
            fog: false,
        });
        let mut views = Vec::new();
        for entity in self.with("View")? {
            let whole: Value = self.call("entity", json!({"id": entity.id}))?;
            let components = &whole["components"];
            let order = components["View"]["order"].as_u64().unwrap_or(1);
            views.push(View {
                named: Some((entity.name.unwrap_or(entity.id), order as u32)),
                look: Look::of(components).unwrap_or_else(|| shared.clone()),
            });
        }
        views.sort_by_key(|view| view.named.as_ref().map(|(_, order)| *order));
        if views.is_empty() {
            views.push(View {
                named: None,
                look: shared,
            });
        }
        Ok(views)
    }

    /// Sets the viewport's `settings`, and answers the viewport.
    pub(super) fn viewport(&mut self, settings: Value) -> Result<ViewportState, Failure> {
        self.call("viewport", settings)
    }

    /// Waits until the view shows everything it holds and its light has settled, then for [`SETTLE`]
    /// frames.
    pub(super) fn settle(&mut self) -> Result<(), Failure> {
        self.lit()?;
        let first = self.frames()?;
        self.reach(first + SETTLE)
    }

    /// Waits until the view shows everything it holds and the engine says that its light has settled.
    pub(super) fn lit(&mut self) -> Result<(), Failure> {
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
        Ok(())
    }

    /// Cuts to the view it shows, which then keeps nothing of the frames before, and answers the frames
    /// drawn till then.
    pub(super) fn cut(&mut self) -> Result<u64, Failure> {
        // The engine cuts as a view goes from the viewport's viewpoint back to the game's own.
        let seen = self.seen()?;
        self.viewport(json!({ "viewpoint": seen }))?;
        let first = self.frames()?;
        self.reach(first + 3)?;
        self.viewport(json!({"viewpoint": null}))?;
        let cut = self.frames()?;
        // Until a frame has started over, the engine says of the last ones that their light has settled.
        self.reach(cut + 3)?;
        Ok(cut)
    }

    /// Where the view is seen from.
    pub(super) fn seen(&mut self) -> Result<Viewpoint, Failure> {
        let seen = self.viewport(json!({}))?.seen;
        let message = "the game draws from no viewpoint";
        seen.ok_or_else(|| Failure::new(codes::GG_RENDER_LAB, message))
    }

    /// Does `work` in a world where something always moves: a cube of a centimeter behind the view
    /// that `seen` is, which changes no light that shows. It moves by a connection of its own, so what
    /// `work` captures and films is of a world that moves meanwhile.
    pub(super) fn stirred<T>(
        &mut self,
        seen: Viewpoint,
        work: impl FnOnce(&mut Self) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let back = Quat::from_array(seen.rotation) * Vec3::Z;
        let [x, y, z] = (DVec3::from(seen.position) + back.as_dvec3() * 0.5).to_array();
        // The copy that plays has it, and `stop` drops it.
        let cube = json!({"play": true, "operations": [{"create": {"components": {
            "ModelRoot": {"0": "gg:cube"},
            "Transform": {"translation": [x, y, z], "scale": [0.01, 0.01, 0.01]},
        }}}]});
        let made: Applied = self.call("apply", cube)?;
        let id = made.entities.first().cloned().unwrap_or_default();
        let mut mover = connect_beside(&self.exe, &self.pick)?;
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            let moves = scope.spawn(|| -> Result<(), Failure> {
                let mut aside = false;
                while !done.load(Ordering::Relaxed) {
                    aside = !aside;
                    let x = if aside { x + 0.01 } else { x };
                    let moved = json!({"play": true, "operations": [{"set": {
                        "id": id, "component": "Transform", "path": "translation.x", "value": x,
                    }}]});
                    let _: Value = mover.call_as("apply", moved)?;
                }
                Ok(())
            });
            let worked = work(self);
            done.store(true, Ordering::Relaxed);
            let moved = moves.join().expect("moving a cube doesn't panic");
            let worked = worked?;
            moved.map(|()| worked)
        })
    }

    /// The frames the run has drawn.
    pub(super) fn frames(&mut self) -> Result<u64, Failure> {
        Ok(self.call::<Status>("status", json!({}))?.frames)
    }

    /// Waits until the run has drawn `frames` frames.
    ///
    /// It asks at every frame, because a paused game that nothing is asked of draws 64 a second.
    pub(super) fn reach(&mut self, frames: u64) -> Result<(), Failure> {
        while self.frames()? < frames {}
        Ok(())
    }

    /// Captures `count` frames in a row, none skipped, as the view shows them: PNGs in `folder`,
    /// which is there, in their order. Each is drawn from the next of `viewpoints`, if any.
    pub(super) fn film(
        &mut self,
        folder: &Path,
        count: u32,
        viewpoints: &[Viewpoint],
    ) -> Result<Vec<PathBuf>, Failure> {
        let asked = json!({"dir": folder, "count": count, "viewpoints": viewpoints});
        let frames = self.call::<Framed>("frames", asked)?.frames;
        Ok(frames.into_iter().map(|frame| frame.path).collect())
    }

    /// The name of what the view shows at the pixel `at`: a model's node by its own and its model's,
    /// as `Glass: Green bottle`.
    pub(super) fn shown_at(&mut self, at: [u32; 2]) -> Result<Option<String>, Failure> {
        let whole: Picked = self.call("pick", json!({ "at": at }))?;
        let Some(id) = whole.id else {
            return Ok(None);
        };
        let part: Picked = self.call("pick", json!({"at": at, "within": id}))?;
        let name = whole.name.unwrap_or_else(|| id.clone());
        Ok(Some(match part.name {
            Some(part_name) if part.id.as_ref() != Some(&id) => format!("{name}: {part_name}"),
            _ => name,
        }))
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
            if matches!(held(&self.child).try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        kill_and_wait(&mut held(&self.child));
    }
}

fn held(child: &Mutex<Child>) -> std::sync::MutexGuard<'_, Child> {
    child.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The failure of a game whose log, at `log`, told of a stall by `code`.
fn stall(code: &str, log: &Path) -> Failure {
    let log = log.display();
    let message = format!("the GPU stalled (`{code}`), so the lab ended its game: see {log}");
    Failure::new(codes::GG_RENDER_LAB, message)
}

/// Kills `child` once the log at `path` tells of a stall past its first `told` bytes, noting it in
/// `stalled`, and returns as `child` ends.
///
/// Games that run at once share the log, so a stall ends them all.
fn watch(child: &Mutex<Child>, path: &Path, told: u64, stalled: &OnceLock<&'static str>) {
    let Ok(mut log) = File::open(path) else {
        return;
    };
    if log.seek(SeekFrom::Start(told)).is_err() {
        return;
    }
    let mut log = BufReader::new(log);
    let mut line = Vec::new();
    loop {
        // What the game writes as it ends is read too.
        let ended = matches!(held(child).try_wait(), Ok(Some(_)) | Err(_));
        while log.read_until(b'\n', &mut line).is_ok_and(|read| read > 0) {
            if let Some(code) = stall_in(&String::from_utf8_lossy(&line)) {
                #[expect(clippy::let_underscore_must_use, reason = "the first is kept")]
                let _ = stalled.set(code);
                kill_and_wait(&mut held(child));
                return;
            }
            // A line half written is read again with its rest.
            if line.ends_with(b"\n") {
                line.clear();
            }
        }
        if ended {
            return;
        }
        thread::sleep(Duration::from_millis(250));
    }
}

/// The code by which `line` says that the GPU stalls.
fn stall_in(line: &str) -> Option<&'static str> {
    STALLS.into_iter().find(|code| line.contains(code))
}

/// The keys that pick a scene's view of `order`: 1 to 9 and 0 for the tenth, then V for each past
/// it.
fn keys(order: u32) -> impl Iterator<Item = String> {
    let digit = format!("Digit{}", order.clamp(1, 10) % 10);
    let next = (10..order).flat_map(|_| ["KeyV".to_owned()]);
    std::iter::once(digit).chain(next)
}

impl Look {
    /// By an entity's `components`, or none for one without an environment.
    fn of(components: &Value) -> Option<Self> {
        let environment = &components["Environment"];
        // One that holds something is an object of its name.
        let variant = |field: &str| match &environment[field] {
            Value::String(name) => Some(name.clone()),
            Value::Object(variant) => variant.keys().next().cloned(),
            _ => None,
        };
        let adapts = &environment["auto_exposure"];
        let number = |field: &str| adapts[field].as_f64().unwrap_or_default() as f32;
        Some(Self {
            tonemapper: variant("tonemapper")?,
            sky: variant("sky")?,
            exposure: match adapts.is_object() {
                true => Exposure::Adapts {
                    compensation: number("compensation"),
                    percentiles: ["low_percentile", "high_percentile"].map(number),
                },
                false => Exposure::Fixed,
            },
            fog: !environment["fog"].is_null(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The codes watched for are the ones gg-gpu logs.
    #[test]
    fn stalls_are_gg_gpus_codes() {
        // Read as gg-diag's registry reads it, without linking gg-gpu into gg.
        mod gpu {
            include!("../../../../crates/gg-gpu/src/codes.rs");
        }
        for stall in STALLS {
            assert!(gpu::ALL.iter().any(|&(code, _)| code == stall), "{stall}");
        }
    }

    /// A game is killed at its log's first word of a stall, and not for one of an earlier game's.
    #[cfg(unix)]
    #[test]
    fn a_stall_in_its_log_ends_a_game() {
        let log = std::env::temp_dir().join(format!("gg-lab-stall-{}", std::process::id()));
        let earlier = "0.1 WARN gpu [gpu.hang] vkWaitSemaphores waited 9 s\n";
        std::fs::write(&log, earlier).expect("written");
        let run = |says: &str| {
            let script = format!(
                "printf '0.2 INFO engine Loa'; sleep 0.3; printf '{says}'; {}",
                if says.contains("gpu.") {
                    "sleep 60"
                } else {
                    "true"
                }
            );
            let out = OpenOptions::new().append(true).open(&log).expect("the log");
            let child = Command::new("sh").args(["-c", &script]).stdout(out).spawn();
            let child = Mutex::new(child.expect("a shell"));
            let stalled = OnceLock::new();
            let told = std::fs::metadata(&log).expect("the log").len();
            watch(&child, &log, told, &stalled);
            assert!(matches!(held(&child).try_wait(), Ok(Some(_))), "it ended");
            stalled.get().copied()
        };
        assert_eq!(run("ded\\n"), None);
        assert_eq!(
            run("ded\\n0.3 WARN gpu [gpu.slow_wait] waited 2 s\\n"),
            Some("gpu.slow_wait")
        );
        std::fs::remove_file(&log).expect("removed");
    }

    /// A view is read by its own environment, one that adapts by how it does.
    #[test]
    fn an_environment_says_how_its_view_looks() {
        let adapts = json!({
            "min": 0.0, "max": 18.0, "compensation": -1.5, "speed_up": 3.0, "speed_down": 1.0,
            "low_percentile": 0.125, "high_percentile": 0.75,
        });
        let of = |auto_exposure: Value| {
            Look::of(&json!({"Environment": {
                "tonemapper": "Agx", "sky": {"Image": "00112233445566aa"},
                "auto_exposure": auto_exposure, "fog": {"density": 0.1},
            }}))
        };
        let look = of(Value::Null).expect("an environment");
        assert_eq!((&*look.tonemapper, &*look.sky), ("Agx", "Image"));
        assert!(look.fog);
        assert_eq!(look.exposure, Exposure::Fixed);
        let exposure = Exposure::Adapts {
            compensation: -1.5,
            percentiles: [0.125, 0.75],
        };
        assert_eq!(of(adapts).expect("an environment").exposure, exposure);
        assert_eq!(Look::of(&json!({"Camera": {}})), None);
    }

    #[test]
    fn views_past_the_tenth_are_stepped_to() {
        let keys = |order| keys(order).collect::<Vec<_>>();
        assert_eq!(keys(1), ["Digit1"]);
        assert_eq!(keys(10), ["Digit0"]);
        assert_eq!(keys(12), ["Digit0", "KeyV", "KeyV"]);
    }
}
