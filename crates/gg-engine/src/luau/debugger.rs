//! The debugger of a run's scripts, and what each host's VM keeps for it.
//!
//! The main thread runs the scripts and stops in them. It shares the debugger with the tool API's
//! connection threads (gg-api's `debug`). See [`Scripts`](super::Scripts).

use std::cell::{Cell, OnceCell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::c_int;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use gg_api::{Breakpoint, DebugAction, Debugging, StackFrame, Stop, StopReason, Variable};
use gg_core::{Error, Result};
use mlua::{Function, Lua};
use serde_json::Value as Json;
use tracing::{debug, info, warn};

use super::hooks::{self, Frame, Seen};
use crate::codes;
use crate::{Entity, World};

/// How long a stop waits at a time for what to do.
///
/// On Windows, between waits, it answers what other threads send the game's windows. It also
/// dispatches at most `PUMPED` posted messages (`windows_wait::pump`). So Windows sees a window
/// that waits, not one that hangs.
const LOOK: Duration = Duration::from_millis(15);
#[cfg(target_os = "windows")]
const PUMPED: usize = 64;

/// How long a stop waits with no `debug` asked before it goes on, with the breakpoints cleared.
///
/// The client that stopped it may have ended. The editor's debugger asks four times a second.
const LEASE: Duration = Duration::from_secs(120);

/// The debugger of a run's scripts.
///
/// The context gives it to each host. The tool API's connection threads ask it (gg-api's `debug`).
#[derive(Default)]
pub(crate) struct Debugger {
    state: Mutex<State>,
    /// Notified when a script stops, a stop is told what to do, or the breakpoints change.
    changed: Condvar,
    /// Whether a pause is asked. Interrupts and calls into scripts read it without the lock.
    pausing: AtomicBool,
    /// The breakpoints' revision, moved on by each change. Hosts read it without the lock to see
    /// whether to place the breakpoints again.
    revision: AtomicU64,
    /// Set when a script stops, until the main loop takes it to restart its clock.
    stopped: AtomicBool,
}

#[derive(Default)]
struct State {
    /// Each script's breakpoints: each line asked, in order, and where it's placed.
    breakpoints: BTreeMap<String, Vec<(u32, Option<u32>)>>,
    scripts: BTreeSet<String>,
    stop: Option<Stop>,
    stops: u64,
    asked: Option<DebugAction>,
    /// What the stop does next, once a client has said.
    go: Option<DebugAction>,
    /// When a client last asked `debug`, if one has.
    heard: Option<Instant>,
    /// Whether the last stop went on unattended; see [`LEASE`].
    lapsed: bool,
    /// [`LEASE`], or a test's.
    lease: Option<Duration>,
}

/// What a stop does next.
enum At {
    /// Places the breakpoints again, because they changed.
    Place,
    /// Goes on, the way `debug`'s action says.
    Go(DebugAction),
    /// Goes on with the breakpoints cleared, because no client has asked for [`LEASE`].
    Lapsed,
}

impl Debugger {
    /// Replaces `script`'s breakpoints with `lines`.
    ///
    /// Hosts place them when they next look: as a frame starts, and at a stop.
    pub(crate) fn set(&self, script: String, mut lines: Vec<u32>) {
        lines.sort_unstable();
        lines.dedup();
        let mut state = self.lock();
        if lines.is_empty() {
            state.breakpoints.remove(&script);
        } else {
            let lines = lines.into_iter().map(|line| (line, None)).collect();
            state.breakpoints.insert(script, lines);
        }
        self.revision.fetch_add(1, Ordering::Relaxed);
        self.changed.notify_all();
    }

    /// Does `action` (gg-api's `debug`).
    ///
    /// A pause stops at the next line a script runs. Any other action has the stop go on.
    ///
    /// Fails with `script.not_stopped` for a continue or a step while no script has stopped.
    pub(crate) fn act(&self, action: DebugAction) -> Result<()> {
        let mut state = self.lock();
        if action == DebugAction::Pause {
            if state.stop.is_none() {
                state.asked = Some(action);
                self.pausing.store(true, Ordering::Relaxed);
            }
            return Ok(());
        }
        if state.stop.is_none() {
            let lapsed = if state.lapsed {
                let lease = state.lease.unwrap_or(LEASE).as_secs();
                format!(
                    "; the last stop went on after {lease} s with no `debug` asked, its \
                     breakpoints cleared"
                )
            } else {
                String::new()
            };
            return Err(Error::new(
                codes::SCRIPT_NOT_STOPPED,
                format!(
                    "no script has stopped, so there's nothing to go on from: a breakpoint or a \
                     pause stops one{lapsed}"
                ),
            ));
        }
        state.stop = None;
        state.asked = (action != DebugAction::Continue).then_some(action);
        state.go = Some(action);
        self.changed.notify_all();
        Ok(())
    }

    /// Notes that a client asked `debug`. That keeps a stop waiting for [`LEASE`] from then.
    pub(crate) fn heard(&self) {
        self.lock().heard = Some(Instant::now());
    }

    /// Makes stops wait `lease` in place of [`LEASE`].
    #[cfg(test)]
    pub(crate) fn lease(&self, lease: Duration) {
        self.lock().lease = Some(lease);
    }

    /// The debugger's state once a script has stopped or `wait` has passed, whichever is first.
    ///
    /// The client is [`heard`](Self::heard) as it's answered.
    pub(crate) fn answer(&self, wait: Duration) -> Debugging {
        let until = Instant::now() + wait;
        let mut state = self.lock();
        while state.stop.is_none() {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            let (waited, _) = (self.changed.wait_timeout(state, left)).expect("never poisoned");
            state = waited;
        }
        state.heard = Some(Instant::now());
        let breakpoints = state.breakpoints.iter().flat_map(|(script, lines)| {
            lines.iter().map(|&(line, placed)| Breakpoint {
                script: script.clone(),
                line,
                placed,
            })
        });
        Debugging {
            stopped: state.stop.clone(),
            asked: state.asked,
            stops: state.stops,
            breakpoints: breakpoints.collect(),
            scripts: state.scripts.iter().cloned().collect(),
        }
    }

    /// Whether a script may stop: a breakpoint is set, a pause is asked, or a client has asked
    /// `debug` this run, so a step may be under way.
    pub(crate) fn armed(&self) -> bool {
        if self.pausing() {
            return true;
        }
        let state = self.lock();
        state.heard.is_some() || !state.breakpoints.is_empty()
    }

    /// Whether a script has stopped since this last answered. The main loop asks, so that no
    /// frame's time counts the stop.
    pub(crate) fn took_stop(&self) -> bool {
        self.stopped.swap(false, Ordering::Relaxed)
    }

    /// Whether a script has stopped and waits. `ping` says so, so that a tool doesn't treat the
    /// game as hung.
    pub(crate) fn stopped(&self) -> bool {
        self.lock().stop.is_some()
    }

    fn pausing(&self) -> bool {
        self.pausing.load(Ordering::Relaxed)
    }

    fn revision(&self) -> u64 {
        self.revision.load(Ordering::Relaxed)
    }

    fn lines(&self, script: &str) -> Vec<u32> {
        let state = self.lock();
        let lines = state.breakpoints.get(script).into_iter().flatten();
        lines.map(|&(line, _)| line).collect()
    }

    /// Records where `script`'s breakpoints at `lines` were `placed`, line by line, unless they've
    /// changed since.
    fn placed(&self, script: &str, lines: &[u32], placed: &[Option<u32>]) {
        let mut state = self.lock();
        let Some(kept) = state.breakpoints.get_mut(script) else {
            return;
        };
        if kept.iter().map(|&(line, _)| line).eq(lines.iter().copied()) {
            for ((_, at), &placed) in kept.iter_mut().zip(placed) {
                *at = placed;
            }
        }
    }

    fn loaded(&self, script: &str) {
        self.lock().scripts.insert(script.to_owned());
    }

    /// Stops a script at `frames` for `why`.
    ///
    /// It answers the requests waiting for a stop, then waits for a client to say what to do next.
    /// If the breakpoints change meanwhile, it places them again through `place`. Returns the
    /// client's action. Once no client has asked `debug` for [`LEASE`], it returns a continue
    /// instead, with the breakpoints and any pause cleared (`script.unattended`).
    fn stop(&self, why: StopReason, frames: Vec<StackFrame>, place: impl Fn()) -> DebugAction {
        let (script, line) = (frames.first()).map_or((String::new(), 0), |frame| {
            (frame.script.clone(), frame.line)
        });
        let why_named = match why {
            StopReason::Breakpoint => "a breakpoint",
            StopReason::Step => "a step",
            StopReason::Pause => "a pause",
        };
        {
            let mut state = self.lock();
            state.stops += 1;
            let number = state.stops;
            state.stop = Some(Stop {
                number,
                why,
                frames,
            });
            state.asked = None;
            state.go = None;
            state.lapsed = false;
            self.pausing.store(false, Ordering::Relaxed);
            self.stopped.store(true, Ordering::Relaxed);
            self.changed.notify_all();
        }
        info!(
            script,
            line,
            why = why_named,
            "Script stopped at {script}:{line}, for {why_named}; the game waits until a client has \
             it go on"
        );
        let (mut placed, since) = (self.revision(), Instant::now());
        // A session's links go on saying the run is there.
        let _stopped = crate::api::script_stopped();
        let go = loop {
            match self.wait(placed, since) {
                At::Place => {
                    placed = self.revision();
                    place();
                }
                At::Go(go) => break go,
                At::Lapsed => {
                    place();
                    let lease = self.lock().lease.unwrap_or(LEASE).as_secs();
                    warn!(
                        code = codes::SCRIPT_UNATTENDED.as_str(),
                        script,
                        line,
                        "No client asked `debug` for {lease} s while a script waited at \
                         {script}:{line}, so it goes on, every breakpoint cleared: the client that \
                         stopped it may have ended"
                    );
                    break DebugAction::Continue;
                }
            }
        };
        debug!(script, line, "Script went on");
        go
    }

    /// Waits for what a stop that started at `since` does next.
    ///
    /// - It places the breakpoints again once their revision isn't `placed`.
    /// - It goes on once a client has said.
    /// - Once no client has asked `debug` for [`LEASE`] since then, it clears the breakpoints and
    ///   goes on.
    fn wait(&self, placed: u64, since: Instant) -> At {
        let mut state = self.lock();
        loop {
            if let Some(go) = state.go.take() {
                return At::Go(go);
            }
            if self.revision() != placed {
                return At::Place;
            }
            let heard = state.heard.map_or(since, |heard| heard.max(since));
            if heard.elapsed() >= state.lease.unwrap_or(LEASE) {
                state.stop = None;
                state.asked = None;
                state.lapsed = true;
                state.breakpoints.clear();
                self.pausing.store(false, Ordering::Relaxed);
                self.revision.fetch_add(1, Ordering::Relaxed);
                self.changed.notify_all();
                return At::Lapsed;
            }
            let (waited, _) = (self.changed.wait_timeout(state, LOOK)).expect("never poisoned");
            state = waited;
            #[cfg(target_os = "windows")]
            {
                drop(state);
                crate::windows_wait::pump(PUMPED);
                state = self.lock();
            }
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().expect("never poisoned")
    }
}

/// What a host's VM keeps for the debugger.
///
/// - The run's debugger, once the context gives one: a run serving the tool API gives one.
/// - A handle on the VM, to place breakpoints.
/// - Each script's chunk with its placed breakpoints.
/// - The step under way.
///
/// Luau calls its hook before each instruction only in a call that entered stepping. A call into a
/// script enters stepping while the debugger is armed: a breakpoint placed, or a pause or step
/// asked. So a stop in that call can step on. A pause can break into a call that didn't enter
/// stepping, because the call was already running when the pause was asked. A step from that pause
/// goes on to the next line a script runs after that call.
pub(super) struct Hooked {
    debugger: OnceCell<Arc<Debugger>>,
    lua: Lua,
    chunks: RefCell<Vec<Chunked>>,
    /// The breakpoints' revision as last placed, and whether any is placed.
    placed: Cell<u64>,
    breaks: Cell<bool>,
    /// The calls into scripts made, ticks and chunks. It tells a step that its starting call has
    /// ended.
    calls: Cell<u64>,
    /// Active coroutine resumes nested inside the current call.
    resumes: Cell<u32>,
    stepping: Cell<Option<Stepping>>,
    /// Whether the VM's threads enter calls stepping, as last set.
    steps: Cell<bool>,
}

/// A script's chunk by path, and the lines its breakpoints are placed at.
struct Chunked {
    path: String,
    chunk: Function,
    lines: Vec<u32>,
}

/// A step under way: its kind, and the call, coroutine depth, stack depth and line it started at.
#[derive(Clone, Copy)]
struct Stepping {
    how: DebugAction,
    call: u64,
    resumes: u32,
    depth: c_int,
    line: c_int,
}

impl Hooked {
    pub(super) fn new(lua: Lua) -> Self {
        Self {
            debugger: OnceCell::new(),
            lua,
            chunks: RefCell::new(Vec::new()),
            placed: Cell::new(0),
            breaks: Cell::new(false),
            calls: Cell::new(0),
            resumes: Cell::new(0),
            stepping: Cell::new(None),
            steps: Cell::new(false),
        }
    }

    /// Takes the run's `debugger` unless it has one. Tells the debugger of the loaded scripts and
    /// places their breakpoints.
    pub(super) fn give(&self, debugger: &Arc<Debugger>) {
        if self.debugger.set(debugger.clone()).is_err() {
            return;
        }
        self.placed.set(debugger.revision());
        for chunked in self.chunks.borrow_mut().iter_mut() {
            debugger.loaded(&chunked.path);
            self.place_in(debugger, chunked);
        }
        self.count();
    }

    /// Keeps `chunk`, just loaded for the script at `path`, in place of its old chunk. Places the
    /// script's breakpoints in it.
    pub(super) fn loaded(&self, path: &str, chunk: Function) {
        let mut chunks = self.chunks.borrow_mut();
        let at = match chunks.iter().position(|chunked| chunked.path == path) {
            Some(at) => {
                let old = &mut chunks[at];
                for &line in &old.lines {
                    hooks::breakpoint(&self.lua, &old.chunk, line, false);
                }
                old.chunk = chunk;
                old.lines.clear();
                at
            }
            None => {
                chunks.push(Chunked {
                    path: path.to_owned(),
                    chunk,
                    lines: Vec::new(),
                });
                chunks.len() - 1
            }
        };
        if let Some(debugger) = self.debugger.get() {
            debugger.loaded(path);
            self.place_in(debugger, &mut chunks[at]);
        }
        drop(chunks);
        self.count();
    }

    pub(super) fn snapshot(&self) -> Vec<(String, Function)> {
        self.chunks
            .borrow()
            .iter()
            .map(|c| (c.path.clone(), c.chunk.clone()))
            .collect()
    }

    pub(super) fn restore(&self, prev: Vec<(String, Function)>) {
        let mut chunks = self.chunks.borrow_mut();
        for chunked in chunks.iter() {
            for &line in &chunked.lines {
                hooks::breakpoint(&self.lua, &chunked.chunk, line, false);
            }
        }
        let removed: Vec<String> = chunks
            .iter()
            .filter(|c| !prev.iter().any(|(path, _)| *path == c.path))
            .map(|c| c.path.clone())
            .collect();
        *chunks = prev
            .into_iter()
            .map(|(path, chunk)| Chunked {
                path,
                chunk,
                lines: Vec::new(),
            })
            .collect();
        if let Some(debugger) = self.debugger.get() {
            if !removed.is_empty() {
                let mut state = debugger.lock();
                for path in &removed {
                    state.scripts.remove(path);
                }
            }
            for chunked in chunks.iter_mut() {
                self.place_in(debugger, chunked);
            }
        }
        drop(chunks);
        self.count();
    }

    pub(super) fn restore_script(&self, path: &str, prev: Option<Function>) {
        match prev {
            Some(chunk) => self.loaded(path, chunk),
            None => {
                let mut chunks = self.chunks.borrow_mut();
                if let Some(at) = chunks.iter().position(|c| c.path == path) {
                    let old = chunks.remove(at);
                    for &line in &old.lines {
                        hooks::breakpoint(&self.lua, &old.chunk, line, false);
                    }
                }
                if let Some(debugger) = self.debugger.get() {
                    debugger.lock().scripts.remove(path);
                }
                drop(chunks);
                self.count();
            }
        }
    }

    /// Places the breakpoints again if they've changed since last placed.
    pub(super) fn place(&self) {
        let Some(debugger) = self.debugger.get() else {
            return;
        };
        let revision = debugger.revision();
        if self.placed.replace(revision) == revision {
            return;
        }
        for chunked in self.chunks.borrow_mut().iter_mut() {
            self.place_in(debugger, chunked);
        }
        self.count();
    }

    fn place_in(&self, debugger: &Debugger, chunked: &mut Chunked) {
        for &line in &chunked.lines {
            hooks::breakpoint(&self.lua, &chunked.chunk, line, false);
        }
        let lines = debugger.lines(&chunked.path);
        let placed: Vec<Option<u32>> = (lines.iter())
            .map(|&line| hooks::breakpoint(&self.lua, &chunked.chunk, line, true))
            .collect();
        chunked.lines = placed.iter().flatten().copied().collect();
        debugger.placed(&chunked.path, &lines, &placed);
    }

    /// Records whether any breakpoint is placed.
    fn count(&self) {
        let chunks = self.chunks.borrow();
        self.breaks
            .set(chunks.iter().any(|chunked| !chunked.lines.is_empty()));
    }

    fn armed(&self) -> bool {
        self.breaks.get() || self.stepping.get().is_some()
    }

    /// Counts a coroutine resume entering (`true`) or leaving (`false`), returning whether the
    /// debugger is armed.
    pub(super) fn resumed(&self, entering: bool) -> bool {
        let now = if entering {
            self.resumes.get().saturating_add(1)
        } else {
            self.resumes.get().saturating_sub(1)
        };
        self.resumes.set(now);
        self.armed()
    }

    /// Counts a call into a script.
    ///
    /// If a pause is asked, and none is under way, the call stops at its first line. While the
    /// debugger is armed, the VM enters the call stepping; see [`Hooked`].
    pub(super) fn call(&self) {
        self.calls.set(self.calls.get() + 1);
        self.resumes.set(0);
        let pausing = self.pausing();
        let paused = (self.stepping.get()).is_some_and(|step| step.how == DebugAction::Pause);
        if pausing && !paused {
            self.stepping.set(Some(Stepping {
                how: DebugAction::Pause,
                call: self.calls.get(),
                resumes: 0,
                depth: 0,
                line: 0,
            }));
        }
        let armed = self.armed();
        if self.steps.replace(armed) != armed {
            hooks::singlestep(&self.lua, armed);
        }
    }

    /// Whether a pause is asked.
    pub(super) fn pausing(&self) -> bool {
        self.debugger
            .get()
            .is_some_and(|debugger| debugger.pausing())
    }

    /// Whether the step under way ends at `line` and stack `depth`, before its instruction runs.
    /// If so, why it stops there:
    ///
    /// - Step into: at any other line or depth.
    /// - Step over: at another line of its function, or once it has returned.
    /// - Step out: once it has returned.
    /// - Pause: at once.
    ///
    /// Any of them stops at the next line a script runs once its starting call has ended.
    pub(super) fn stepped(&self, line: c_int, depth: c_int) -> Option<StopReason> {
        let step = self.stepping.get()?;
        let (at, from) = ((self.resumes.get(), depth), (step.resumes, step.depth));
        let ends = self.calls.get() != step.call
            || match step.how {
                DebugAction::StepInto => at != from || line != step.line,
                DebugAction::StepOver => at < from || (at == from && line != step.line),
                DebugAction::StepOut => at < from,
                DebugAction::Pause | DebugAction::Continue => true,
            };
        let why = match step.how {
            DebugAction::Pause => StopReason::Pause,
            _ => StopReason::Step,
        };
        ends.then_some(why)
    }

    /// Stops the script at `frames`, stack `depth`, for `why`, until a client says what to do next
    /// ([`Debugger::stop`]). Then starts the step the client asked for, if any, and returns whether
    /// the debugger stays armed.
    pub(super) fn stop(&self, why: StopReason, depth: c_int, frames: Vec<StackFrame>) -> bool {
        self.stepping.set(None);
        let Some(debugger) = self.debugger.get() else {
            return self.armed();
        };
        let line = (frames.first()).map_or(0, |frame| c_int::try_from(frame.line).unwrap_or(0));
        let how = debugger.stop(why, frames, || self.place());
        if how != DebugAction::Continue {
            self.stepping.set(Some(Stepping {
                how,
                call: self.calls.get(),
                resumes: self.resumes.get(),
                depth,
                line,
            }));
        }
        let armed = self.armed();
        self.steps.set(armed);
        armed
    }
}

/// `frames` as the debugger shows them: entities by their IDs in `world`.
pub(super) fn shown(frames: Vec<Frame>, world: &World) -> Vec<StackFrame> {
    let variables = |seen: Vec<(String, Seen)>| {
        let shown = seen.into_iter().map(|(name, seen)| Variable {
            name,
            value: json(seen, world),
        });
        shown.collect()
    };
    let frames = frames.into_iter().map(|frame| StackFrame {
        function: frame.function,
        script: frame.script,
        line: frame.line,
        locals: variables(frame.locals),
        upvalues: variables(frame.upvalues),
    });
    frames.collect()
}

/// `seen` as gg-api's [`Variable`] shows it.
fn json(seen: Seen, world: &World) -> Json {
    match seen {
        Seen::Nil => Json::Null,
        Seen::Bool(b) => Json::Bool(b),
        Seen::Number(x) => float(x),
        Seen::Vector(v) => Json::Array(v.iter().map(|&x| float(x.into())).collect()),
        Seen::String(text) => Json::String(text),
        Seen::Handle(0) => Json::Null,
        Seen::Handle(bits) if bits >> 32 == 0 => Json::String("(handle)".to_owned()),
        Seen::Handle(bits) => {
            let id = Entity::from_bits(bits).and_then(|entity| world.id(entity));
            id.map_or(Json::Null, |id| Json::String(id.to_string()))
        }
        Seen::Other(kind) => Json::String(format!("({kind})")),
    }
}

/// `x` as JSON: a number, or `NaN`, `inf` or `-inf` as a string, because JSON has no number for
/// those.
fn float(x: f64) -> Json {
    serde_json::Number::from_f64(x).map_or_else(
        || {
            let name = match (x.is_nan(), x > 0.0) {
                (true, _) => "NaN",
                (false, true) => "inf",
                (false, false) => "-inf",
            };
            Json::String(name.to_owned())
        },
        Json::Number,
    )
}
