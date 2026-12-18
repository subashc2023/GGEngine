//! Logging, client notes, and Luau script debugger protocol types.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use serde_json::value::RawValue;

/// The names `logs`' `level` takes, the most severe first.
pub const LEVELS: [&str; 5] = ["error", "warn", "info", "debug", "trace"];

/// What `logs` takes: where to read from, how many, how severe, and how long to wait.
///
/// - `from`: the event to read from, an earlier answer's `next`, with its `run`. Without it, the
///   `last` events, or else all, from the oldest kept.
/// - `level`: the least severe to read, one of [`LEVELS`]. Without it, all the game's filter let
///   through.
/// - `code`: only events whose `code` starts with this, as `script.` or `play.not_kept`. `last`
///   then counts only those. Left out when `None`, so an engine older than it takes the request.
/// - `wait_ms`: how long to wait for an event if none is there, in milliseconds, 0 by default and
///   at most 10,000.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Logs {
    #[serde(default)]
    pub from: Option<u64>,
    #[serde(default)]
    pub run: Option<u64>,
    #[serde(default)]
    pub last: Option<usize>,
    #[serde(default)]
    pub level: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default)]
    pub wait_ms: u64,
}

/// What `logs` answers: the events read, and where to read on.
///
/// - `run`: drawn at random as the API started, for the next `logs` to give with `next`.
/// - `next`: the event to read from then.
/// - `end`: the next event's number.
/// - `missed`: how many events of any level it skipped between where it read and `next`. They were
///   dropped for newer ones, or too long to keep, as a line over 1 MiB is.
/// - `events`: in order, each the JSON log's line as written, without its line break.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LogEvents {
    pub run: u64,
    pub next: u64,
    pub end: u64,
    pub missed: u64,
    pub events: Vec<Box<RawValue>>,
}

/// The most bytes a [`Note`]'s code may have.
pub const MOST_NOTE_CODE: usize = 64;

/// The most bytes a [`Note`]'s message may have, and its fields as JSON.
///
/// It's enough for a build's errors as rustc renders them, in a log line the game keeps. Such a
/// line may have 1 MiB.
pub const MOST_NOTE: usize = 64 << 10;

/// What `note` takes: an event's code, level, message and fields.
///
/// - The code is a stable code, as the API's errors have, such as `gg.patch_failed`.
/// - The message says what happened, naming what it's about.
/// - The fields, if any, are a JSON object. The game logs them as one field, `fields`, with their
///   JSON as a string.
///
/// The game logs the event with the `hello`'s client name as `client`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub code: String,
    pub level: NoteLevel,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Option<serde_json::Map<String, Value>>,
}

/// A note's level: `"info"` or `"warn"`.
///
/// It's never an error, because a headless run's status counts the run's own errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NoteLevel {
    Info,
    Warn,
}

/// What `debug` takes, each part optional, done in this order.
///
/// - `breakpoints`: the breakpoints to set in a script, in place of its own.
/// - `action`.
/// - `wait_ms`: how long to wait for a script to stop if none has, in milliseconds, 0 by default
///   and at most 10,000.
///
/// `{}` answers the debugger as it is.
///
/// A stop no `debug` asks about for 2 minutes goes on, with every breakpoint cleared, because its
/// client may have ended. The game warns `script.unattended`.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Debug {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub breakpoints: Option<Breakpoints>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<DebugAction>,
    #[serde(default)]
    pub wait_ms: u64,
}

/// A script's breakpoints: its path from the project's root, as [`Debugging::scripts`] names it,
/// and their lines, from 1.
///
/// No lines clears them. A script no layer has loaded keeps them until one does.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Breakpoints {
    pub script: String,
    pub lines: Vec<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DebugAction {
    /// Stops at the next line a script runs, breaking into a running one, such as an endless loop.
    /// Does nothing while one has stopped.
    Pause,
    /// From a stop, goes on to the next.
    Continue,
    /// From a stop, stops at the next line that runs, in a function it calls too.
    StepInto,
    /// From a stop, stops at the stopped function's next line, past its calls except for a
    /// breakpoint in one. Once the function returns, it stops at its caller's next line.
    StepOver,
    /// From a stop, stops at the caller's next line once the stopped function returns.
    StepOut,
}

/// What `debug` answers: where a script has stopped, and the debugger's state.
///
/// - `stopped`: where a script has stopped, while one has.
/// - `asked`: the pause or step under way, which a stop to come answers.
/// - `stops`: the run's stops so far, which number them.
/// - `breakpoints`: in order of script path, then line asked.
/// - `scripts`: those the layers have loaded, by path from the project's root, in order.
///
/// A step out of a call into a script, from a tick or a chunk loading, or a step over its last
/// line, stops at the next line a script runs, such as the next entity's tick. A call steps only
/// if it started while the debugger was armed, by a breakpoint placed or a pause or step asked. So
/// a step from where a pause broke into another call stops at the next line a script runs after
/// it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Debugging {
    pub stopped: Option<Stop>,
    pub asked: Option<DebugAction>,
    pub stops: u64,
    pub breakpoints: Vec<Breakpoint>,
    pub scripts: Vec<String>,
}

/// A breakpoint: its script, the line asked, and the line Luau placed it at.
///
/// Luau places it at the next line with code, from the line asked. `placed` is `None` while its
/// script hasn't loaded, or has no code there or after. A breakpoint is placed once its script's
/// chunk has run, so none stops the chunk as it loads.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Breakpoint {
    pub script: String,
    pub line: u32,
    pub placed: Option<u32>,
}

/// Where a script has stopped: the stop's number, from 1; why; and the stack.
///
/// The stack lists the stopped function first, then its caller, and so on to the call into the
/// script.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Stop {
    pub number: u64,
    pub why: StopReason,
    pub frames: Vec<StackFrame>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StopReason {
    Breakpoint,
    Step,
    Pause,
}

/// A function on a stopped script's stack: its name, its script's path, its line, and its locals
/// and upvalues there.
///
/// The name is `(chunk)` for a chunk's top level, and `(anonymous)` for a function without one.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StackFrame {
    pub function: String,
    pub script: String,
    pub line: u32,
    pub locals: Vec<Variable>,
    pub upvalues: Vec<Variable>,
}

/// A local or an upvalue, its value as JSON.
///
/// - `nil`: `null`.
/// - A number or a string: as its kind is, the string cut to [`MOST_SHOWN`] bytes.
/// - A vector: `[x, y, z, w]`.
/// - An entity: its ID, or `null` for `gg.entity` and one not alive.
/// - Anything else: its kind in parentheses, such as `(table)`, `(function)`, or `(handle)` for a
///   field's handle.
///
/// A float that isn't finite is `inf`, `-inf` or `NaN`, as a value's is.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Variable {
    pub name: String,
    pub value: Value,
}

/// The most bytes of a string a [`Variable`] shows.
pub const MOST_SHOWN: usize = 1 << 10;
