//! Command-line parsing for `gg` subcommands and options.

use std::fs;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::time::Duration;

use gg_api::{Failure, Project};
use serde_json::{Value, json};

use crate::game::{self, Pick};
use crate::help::{overview, section};
use crate::run::{Check, Run};
use crate::ship::{Ship, Signing};
use crate::{Scope, api, art, codes, gates, lab, new, pixel, ui};

pub(crate) enum Command {
    Help(String),
    Run(Run),
    Check(Check),
    Ship(Ship),
    Fetch(Scope),
    Setup,
    Gates(gates::Gates),
    RenderLab(lab::Asked),
    Art(art::Art),
    UiCheck(ui::Check),
    Api(api::Asked),
    /// A new game's name, and the engine a game outside the workspace builds against.
    New(String, Option<new::Engine>),
    /// The running games, only those of the project whose manifest it names.
    Sessions(Option<PathBuf>),
    Logs(Pick, game::LogsAsked),
    Call {
        pick: Pick,
        method: String,
        params: Value,
        shown: Shown,
    },
    /// Captures of several view modes of one world. `params` are `capture`'s, except `view_mode`.
    Capture {
        pick: Pick,
        params: Value,
        view_modes: Vec<Value>,
    },
    /// A pixel's shading, in the view as shown, or with `own`, in the game's own view.
    Pixel {
        pick: Pick,
        at: [f64; 2],
        own: bool,
    },
    Mcp(Pick),
    /// Writes the picked game's Luau definitions beside the project's manifest.
    LuauTypes {
        pick: Pick,
        manifest: PathBuf,
    },
    /// Waits until the picked `gg run` runs the saved edits' code, at most the time given.
    Wait(Pick, Duration),
    Scenario(Pick, crate::scenario::Request),
    /// Sends again the last unanswered call that changes the game, with its key.
    Retry(Pick),
    /// Has the picked `gg run` rebuild the game, and waits at most the time given for it to run.
    /// With `fresh`, the game starts afresh; with `discard`, even though its open scene has
    /// unsaved edits.
    Rebuild {
        pick: Pick,
        timeout: Duration,
        fresh: bool,
        discard: bool,
    },
    /// Has the picked `gg run` hold the edits saved from now on, or with `release`, act on them
    /// and wait at most the time given for the game to run them.
    Hold {
        pick: Pick,
        timeout: Duration,
        release: bool,
    },
}

/// Parses `given`, the `what` that `gg COMMAND` takes, as a finite number.
fn number(command: &str, what: &str, given: &str) -> Result<f64, Failure> {
    let number = given
        .parse::<f64>()
        .ok()
        .filter(|number| number.is_finite());
    number.ok_or_else(|| {
        bad(format!(
            "`gg {command}` takes {what}, numbers, not `{given}`"
        ))
    })
}

pub(crate) fn bad(message: String) -> Failure {
    Failure::new(
        codes::GG_ARGS,
        format!("{message}; `gg help` lists the commands"),
    )
}

/// Makes `path` absolute, because the game's working directory may not be gg's.
///
/// Fails with `gg.args` if gg can't tell where `path` is.
fn absolute(path: &str) -> Result<PathBuf, Failure> {
    std::path::absolute(Path::new(path))
        .map_err(|error| bad(format!("can't tell where `{path}` is: {error}")))
}

/// The flags that take a value: `--name value` or `--name=value`.
pub(crate) const VALUED: [&str; 92] = [
    "--developer-id",
    "--notarize",
    "--words",
    "--revision",
    "--recipe",
    "--loaded",
    "--peer-ticks",
    "--parent",
    "--name",
    "--children",
    "--last",
    "--code",
    "--most-side",
    "--engine",
    "--viewpoints",
    "--rect",
    "--project",
    "--grant",
    "--profile",
    "--peers",
    "--author",
    "--agent",
    "--pid",
    "--app",
    "--timeout",
    "--hang",
    "--snapshot",
    "--frames",
    "--with",
    "--kind",
    "--skip",
    "--take",
    "--level",
    "--wait",
    "--view-mode",
    "--within",
    "--exclude",
    "--hold",
    "--observe",
    "--until-rising",
    "--expect",
    "--expect-authored",
    "--if-revision",
    "--fields",
    "--ui",
    "--theme",
    "--ticks",
    "--on",
    "--off",
    "--width",
    "--height",
    "--against",
    "--seconds",
    "--hz",
    "--tones",
    "--bands",
    "--path",
    "--tries",
    "--sheet",
    "--look",
    "--tile",
    "--directions",
    "--strip",
    "--over",
    "--scale",
    "--joins",
    "--out",
    "--front",
    "--rate",
    "--clips",
    "--fine",
    "--gutter",
    "--columns",
    "--images",
    "--alpha",
    "--colors",
    "--outline",
    "--normals",
    "--from",
    "--to",
    "--like",
    "--among",
    "--seed",
    "--key",
    "--answers",
    "--bounces",
    "--game",
    "--paths",
    "--references",
    "--scene",
    "--size",
    "--view",
];

/// The flags of [`VALUED`] that take every argument up to the next flag, one at least.
const LISTS: [&str; 4] = ["--from", "--to", "--like", "--among"];

/// The arguments after a command's name. What follows `--` is for the game.
#[derive(Default)]
pub(crate) struct Parsed {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
    rest: Vec<String>,
}

impl Parsed {
    pub(crate) fn new(args: &[String]) -> Result<Self, Failure> {
        let mut parsed = Self::default();
        let mut args = args.iter().peekable();
        while let Some(arg) = args.next() {
            if arg == "--" {
                parsed.rest = args.cloned().collect();
                break;
            }
            if !arg.starts_with("--") {
                parsed.positional.push(arg.clone());
                continue;
            }
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) => (name.to_owned(), Some(value.to_owned())),
                None => (arg.clone(), None),
            };
            let value = match (VALUED.contains(&name.as_str()), value) {
                (true, Some(value)) => Some(value),
                (true, None) => {
                    let value = args
                        .next()
                        .ok_or_else(|| bad(format!("`{name}` needs a value")))?;
                    Some(value.clone())
                }
                (false, Some(_)) => return Err(bad(format!("`{name}` takes no value"))),
                (false, None) => None,
            };
            let lists = LISTS.contains(&name.as_str());
            parsed.flags.push((name.clone(), value));
            while let Some(more) = args.next_if(|arg| lists && !arg.starts_with("--")) {
                parsed.flags.push((name.clone(), Some(more.clone())));
            }
        }
        Ok(parsed)
    }

    pub(crate) fn switch(&mut self, name: &str) -> bool {
        self.take(name).is_some()
    }

    pub(crate) fn value(&mut self, name: &str) -> Option<String> {
        self.take(name).flatten()
    }

    pub(crate) fn values(&mut self, name: &str) -> Vec<String> {
        std::iter::from_fn(|| self.take(name)).flatten().collect()
    }

    fn fields(&mut self) -> Vec<String> {
        self.values("--fields")
            .iter()
            .flat_map(|fields| fields.split(','))
            .map(|field| field.trim().to_owned())
            .filter(|field| !field.is_empty())
            .collect()
    }

    fn observe(&mut self, params: &mut Value) -> Result<(), Failure> {
        if let Some(entity) = self.value("--observe") {
            let observe = gg_api::Observe {
                entity,
                fields: self.fields(),
                until: self
                    .value("--until-rising")
                    .map(|rising_edge| gg_api::Until { rising_edge }),
            };
            observe
                .validate()
                .map_err(|why| bad(format!("--observe {why}")))?;
            params["observe"] = json!(observe);
        }
        Ok(())
    }

    fn number<T: FromStr>(&mut self, name: &str, default: T) -> Result<T, Failure> {
        match self.value(name) {
            Some(value) => value
                .parse()
                .map_err(|_| bad(format!("`{name}` takes a whole number, not `{value}`"))),
            None => Ok(default),
        }
    }

    /// Fails with `gg.args` for 0, which would give up before any answer.
    fn seconds(&mut self, name: &str, default: u64) -> Result<Duration, Failure> {
        match self.number(name, default)? {
            0 => Err(bad(format!(
                "`{name}` takes a number of seconds more than 0"
            ))),
            seconds => Ok(Duration::from_secs(seconds)),
        }
    }

    fn take(&mut self, name: &str) -> Option<Option<String>> {
        let at = self.flags.iter().position(|(given, _)| given == name)?;
        Some(self.flags.remove(at).1)
    }

    fn pick(&mut self) -> Result<Pick, Failure> {
        self.pick_as("gg")
    }

    fn pick_as(&mut self, default: &str) -> Result<Pick, Failure> {
        let client = agent(self.value("--agent"), std::env::var("GG_AGENT"), default)?;
        Ok(Pick {
            pid: self
                .value("--pid")
                .map(|pid| pid.parse())
                .transpose()
                .map_err(|_| bad("`--pid` takes a process's ID, a whole number".to_owned()))?,
            app: self.value("--app"),
            timeout: self.seconds("--timeout", 30)?,
            client,
            grant: (self.value("--grant")).map(|grant| {
                grant
                    .split(',')
                    .map(|capability| capability.trim().to_owned())
                    .collect()
            }),
            project: self.scope()?.map(|scope| scope.manifest),
        })
    }

    /// The project gg works in, or `None` outside one.
    ///
    /// It's `--project`'s project, else the working directory's, which gg-api's `Project::find`
    /// finds.
    ///
    /// Fails with `gg.args` if gg can't tell where the working directory or `--project` is. Fails
    /// with `project.read` or `project.bad` for a manifest that doesn't read, like `Project::read`
    /// does, rather than working on the whole workspace.
    pub(crate) fn scope(&mut self) -> Result<Option<Scope>, Failure> {
        let dir = match self.value("--project") {
            Some(given) => {
                let path = std::path::absolute(&given)
                    .map_err(|error| bad(format!("can't tell where `{given}` is: {error}")))?;
                match (path.file_name(), path.parent()) {
                    (Some(name), Some(dir)) if name == Project::FILE => dir.to_owned(),
                    _ => path,
                }
            }
            None => {
                let here = std::env::current_dir().map_err(|error| {
                    bad(format!("can't tell which directory gg runs in: {error}"))
                })?;
                let Some(dir) = Project::find(&here) else {
                    return Ok(None);
                };
                dir
            }
        };
        let project = Project::read(&dir)?;
        Ok(Some(Scope {
            manifest: dir.join(Project::FILE),
            game: project.game,
        }))
    }

    /// The package given, else `scope`'s game. Fails with `gg.args` if there's neither.
    fn package(&mut self, command: &str, scope: Option<&Scope>) -> Result<String, Failure> {
        let given = self
            .positional(0, 1, &format!("{command} [PACKAGE]"))?
            .pop();
        let package = given.or_else(|| Some(scope?.game.clone()));
        package.ok_or_else(|| bad(format!("outside a project, `gg {command}` takes a PACKAGE")))
    }

    pub(crate) fn positional(
        &mut self,
        least: usize,
        most: usize,
        usage: &str,
    ) -> Result<Vec<String>, Failure> {
        let given = self.positional.len();
        if !(least..=most).contains(&given) {
            return Err(bad(format!("it's `gg {usage}`")));
        }
        Ok(std::mem::take(&mut self.positional))
    }

    pub(crate) fn finish(self, command: &str) -> Result<(), Failure> {
        if let Some((flag, _)) = self.flags.first() {
            return Err(bad(format!("`gg {command}` takes no `{flag}`")));
        }
        if !self.rest.is_empty() {
            return Err(bad(format!("`gg {command}` takes nothing after `--`")));
        }
        Ok(())
    }
}

/// `args` with the command's name first.
///
/// Options before the name move after it, as in `gg --pid 7 status`. `--help` stays, as a command.
///
/// Fails with `gg.args` for options no command follows.
fn command_first(args: &[String]) -> Result<Vec<String>, Failure> {
    let mut at = 0;
    while let Some(arg) = args.get(at)
        && arg.starts_with("--")
        && arg != "--"
        && arg != "--help"
    {
        let valued = VALUED.contains(&arg.as_str());
        at += if valued { 2 } else { 1 };
    }
    let Some(name) = args.get(at) else {
        if at == 0 {
            return Ok(Vec::new());
        }
        return Err(bad(format!(
            "`{}` comes with a command",
            args.first().map_or("", String::as_str)
        )));
    };
    let options = &args[..at];
    let rest = &args[at + 1..];
    Ok([std::slice::from_ref(name), options, rest].concat())
}

/// The game's methods that gg's commands and MCP's tools of the same name call with no parameters.
///
/// Each side adds one method. gg adds `quit`, which MCP has no tool for. MCP adds `snapshot`,
/// because gg's `snapshot` takes a path.
pub(crate) const NO_PARAMETERS: [&str; 10] = [
    "status", "pause", "resume", "play", "stop", "hash", "cells", "ui", "images", "actions",
];

/// Parses gg's arguments into a command.
///
/// Fails with `gg.args` for arguments that aren't a command's, and like `Parsed::scope` does.
pub(crate) fn parse(args: &[String]) -> Result<Command, Failure> {
    let args = command_first(args)?;
    let Some((name, args)) = args.split_first() else {
        return Ok(Command::Help(overview()));
    };
    // `gg COMMAND --help` is `gg help COMMAND`, because agents try it first. After `--`, `--help`
    // is the game's.
    let asked = (args.iter().take_while(|arg| *arg != "--")).any(|arg| arg == "--help");
    if asked && !matches!(name.as_str(), "help" | "-h" | "--help") {
        return section(name).map(Command::Help);
    }
    let mut parsed = Parsed::new(args)?;
    let command = match name.as_str() {
        "help" | "-h" | "--help" => help_args(&mut parsed)?,
        "run" | "check" | "ship" => build_args(name, &mut parsed)?,
        "fetch" | "new" => project_args(name, &mut parsed)?,
        "scenario" | "wait" | "rebuild" | "hold" | "release" | "step" | "scene" | "snapshot" => {
            control_args(name, &mut parsed)?
        }
        "input" | "press" | "capture" | "frames" | "viewport" | "overlays" | "pick" | "cast"
        | "world-to-screen" | "pixel" => view_args(name, &mut parsed)?,
        "sessions" | "logs" | "system" | "entities" | "assets" | "entity" | "get" | "explain"
        | "spectrogram" | "fit-sound" | "refine-sound" => read_args(name, &mut parsed)?,
        "apply" | "save-prefab" | "set" | "undo" | "redo" | "edits" => {
            edit_args(name, &mut parsed)?
        }
        "debug" => debug_args(&mut parsed)?,
        "retry" => {
            parsed.positional(0, 0, "retry")?;
            Command::Retry(parsed.pick()?)
        }
        "setup" => {
            parsed.positional(0, 0, "setup")?;
            Command::Setup
        }
        "gates" => {
            parsed.positional(
                0,
                0,
                "gates [--tests [--quick] | --hardware [--windowed]] [--locked]",
            )?;
            let quick = parsed.switch("--quick");
            let mode = if parsed.switch("--hardware") {
                if parsed.switch("--tests") {
                    return Err(bad(
                        "`--hardware` and `--tests` don't go together".to_owned()
                    ));
                }
                gates::Mode::Hardware {
                    windowed: parsed.switch("--windowed"),
                }
            } else if parsed.switch("--windowed") {
                return Err(bad("`--windowed` needs `--hardware`".to_owned()));
            } else if parsed.switch("--tests") {
                gates::Mode::Tests { quick }
            } else {
                gates::Mode::All
            };
            if quick && mode != (gates::Mode::Tests { quick }) {
                return Err(bad("`--quick` needs `--tests`".to_owned()));
            }
            Command::Gates(gates::Gates {
                mode,
                locked: parsed.switch("--locked"),
            })
        }
        "render-lab" => Command::RenderLab(lab::parse(&mut parsed)?),
        "art" => Command::Art(art::parse(&mut parsed)?),
        "ui" => ui_args(&mut parsed)?,
        "api" => Command::Api(api::Asked {
            names: parsed.positional(0, usize::MAX, "api [<NAME>...]")?,
            project: parsed.scope()?.map(|scope| scope.dir().to_owned()),
        }),
        "mcp" => mcp_args(&mut parsed)?,
        "call" => call_args(&mut parsed)?,
        "types" if parsed.switch("--luau") => {
            parsed.positional(0, 0, "types --luau")?;
            let pick = parsed.pick()?;
            let Some(manifest) = pick.project.clone() else {
                let message = "`types --luau` writes beside a project's `project.ron`: run it in \
                               the project, or give `--project`";
                return Err(bad(message.to_owned()));
            };
            Command::LuauTypes { pick, manifest }
        }
        "types" => {
            let names = parsed.positional(0, usize::MAX, "types [<TYPE>...] [--no-docs]")?;
            let describe = gg_api::Describe {
                names,
                docs: !parsed.switch("--no-docs"),
            };
            call(
                &mut parsed,
                "types",
                serde_json::to_value(describe).expect("JSON"),
            )?
        }
        method if NO_PARAMETERS.contains(&method) || method == "quit" => {
            parsed.positional(0, 0, method)?;
            call(&mut parsed, method, Value::Null)?
        }
        other => return Err(bad(format!("there's no command `{other}`"))),
    };
    parsed.finish(name)?;
    Ok(command)
}

fn call(parsed: &mut Parsed, method: &str, params: Value) -> Result<Command, Failure> {
    shown_as(parsed, method, params, Shown::Whole)
}

fn shown_as(
    parsed: &mut Parsed,
    method: &str,
    params: Value,
    shown: Shown,
) -> Result<Command, Failure> {
    Ok(Command::Call {
        pick: parsed.pick()?,
        method: method.to_owned(),
        params,
        shown,
    })
}

/// How gg prints a call's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shown {
    /// As the game answers it.
    Whole,
    /// An `apply`'s that passes through to the world as edited, noted whether that world kept it
    /// ([`edit_noted`]).
    Kept,
    /// An `entities`' with at most this many child IDs an entity ([`game::fewer_children`]).
    Entities(usize),
    /// An `entity`'s with at most this many child IDs.
    Entity(usize),
}

impl Shown {
    pub(crate) fn of(self, answer: &str) -> String {
        match self {
            Self::Whole => answer.to_owned(),
            Self::Kept => edit_noted(answer),
            Self::Entities(most) => game::fewer_children(answer, false, most),
            Self::Entity(most) => game::fewer_children(answer, true, most),
        }
    }
}

/// The last edits of each list of each author `gg edits` prints without `--last`.
pub(crate) const MOST_EDITS: usize = 20;

/// The last events `gg logs` prints without `--last`.
pub(crate) const MOST_LOG_LINES: usize = 200;

/// The seconds `gg refine-sound` waits for the game's answer without `--timeout`: its 1,000 tries
/// on 8 cores of a development build, and more.
const REFINE_TIMEOUT_S: u64 = 120;

/// The note on the answer of `set` or `apply` without `--play`, where the world as edited took the
/// edit.
///
/// An agent may set a value for a test's setup and forget that a later scene save writes it.
const KEPT: &str = "the world as edited keeps this edit, and `gg scene save` writes it; `--play` \
                    changes the playing copy alone, as for a test's setup";

/// The note on such an answer where another scene than the open one keeps the edit (`kept_in`),
/// because the playing copy changed to it.
const KEPT_IN: &str = "the scene in `kept_in`, which the game changed to, keeps this edit: `gg \
                       scene save` writes it with the open scene's, and once the game stops, `gg \
                       scene open` of that scene shows it";

/// The note on such an answer where the scene as edited refused the edit (`not_kept`).
///
/// The edit then holds only in the playing copy, as an entity its code spawned does.
const NOT_KEPT: &str = "the playing copy alone took this edit, and the scene as edited refused \
                        it, as `not_kept` says: `gg stop` drops it, and `gg scene save` leaves it \
                        out";

/// `answer`, an `apply`'s, with a field `note`: [`KEPT`], [`KEPT_IN`] where it has `kept_in`, or
/// [`NOT_KEPT`] where it has `not_kept`. An answer that isn't an object stays as it is.
fn edit_noted(answer: &str) -> String {
    let Ok(Value::Object(mut fields)) = serde_json::from_str::<Value>(answer) else {
        return answer.to_owned();
    };
    let has = |field: &str| fields.get(field).is_some_and(|value| !value.is_null());
    let note = match (has("not_kept"), has("kept_in")) {
        (true, _) => NOT_KEPT,
        (false, true) => KEPT_IN,
        (false, false) => KEPT,
    };
    fields.insert("note".to_owned(), json!(note));
    Value::Object(fields).to_string()
}

/// An `apply` of `params`, noted whether the world as edited keeps it ([`edit_noted`]), unless it
/// changes only the playing copy.
fn edit(parsed: &mut Parsed, mut params: Value) -> Result<Command, Failure> {
    if let Some(raw) = parsed.value("--expect") {
        let value = value_of(raw)?;
        let authored = parsed
            .value("--expect-authored")
            .map(value_of)
            .transpose()?;
        params["expect"] = json!(gg_api::Expected { value, authored });
    }
    if let Some(revision) = parsed.value("--if-revision") {
        params["if_revision"] = json!(revision);
    }
    let shown = if parsed.switch("--preview") {
        params["preview"] = json!(true);
        Shown::Whole
    } else if params.get("play").is_some() {
        Shown::Whole
    } else {
        Shown::Kept
    };
    shown_as(parsed, "apply", params, shown)
}

fn help_args(parsed: &mut Parsed) -> Result<Command, Failure> {
    let given = parsed.positional(0, 1, "help [<COMMAND>]")?;
    Ok(Command::Help(match given.first() {
        Some(name) => section(name)?,
        None => overview(),
    }))
}

fn build_args(name: &str, parsed: &mut Parsed) -> Result<Command, Failure> {
    let command = match name {
        "run" => {
            let project = parsed.scope()?;
            let run = Run {
                package: parsed.package("run", project.as_ref())?,
                project,
                release: parsed.switch("--release"),
                patches: !parsed.switch("--no-patch"),
                // 0 turns hang detection off.
                hang: Some(parsed.number("--hang", 10)?)
                    .filter(|&seconds| seconds > 0)
                    .map(Duration::from_secs),
                // 0 turns restarts off.
                snapshot: Duration::from_secs(parsed.number("--snapshot", 5)?),
                peers: parsed.number("--peers", 1)?,
                embedded: parsed.switch("--embedded"),
                args: std::mem::take(&mut parsed.rest),
            };
            if run.embedded && run.peers > 1 {
                return Err(bad(
                    "`--embedded` runs the game for the tool that started gg, which shows one \
                     game's view, so it takes no `--peers 2`"
                        .to_owned(),
                ));
            }
            if !(1..=2).contains(&run.peers) {
                return Err(bad(format!(
                    "`--peers` takes 1, a game alone, or 2, a lockstep session's host and joiner, \
                     not {}",
                    run.peers
                )));
            }
            if run.peers > 1
                && let Some(flag) = [
                    "--host",
                    "--join",
                    "--relay",
                    "--relays",
                    "--relay-host-cert",
                    "--relay-host-key",
                    "--code",
                    "--key",
                    "--record",
                ]
                .into_iter()
                .find(|&flag| run.given(flag))
            {
                return Err(bad(format!(
                    "`--peers 2` gives the peers their `--host`, `--join` and `--key` itself, on \
                     this machine and without a relay, and a joiner records nothing, so the game's \
                     arguments take no `{flag}`"
                )));
            }
            Command::Run(run)
        }
        "check" => {
            let project = parsed.scope()?;
            Command::Check(Check {
                package: parsed.package("check", project.as_ref())?,
                project,
                release: parsed.switch("--release"),
                frames: parsed.number("--frames", 60)?,
                timeout: parsed.seconds("--timeout", 600)?,
                args: std::mem::take(&mut parsed.rest),
            })
        }
        "ship" => {
            let project = parsed.scope()?;
            Command::Ship(Ship {
                package: parsed.package("ship", project.as_ref())?,
                signing: Signing::new(parsed.value("--developer-id"), parsed.value("--notarize"))?,
                project,
            })
        }
        _ => unreachable!("`parse` passes the build commands alone"),
    };
    Ok(command)
}

fn project_args(name: &str, parsed: &mut Parsed) -> Result<Command, Failure> {
    let command = match name {
        "fetch" => {
            parsed.positional(0, 0, "fetch")?;
            let scope = parsed.scope()?.ok_or_else(|| {
                bad(
                    "`gg fetch` fetches a project's files: run it in a project, or name one with \
                     `--project`"
                        .to_owned(),
                )
            })?;
            Command::Fetch(scope)
        }
        "new" => {
            let name = parsed
                .positional(1, 1, "new <NAME> [--engine <SOURCE>]")?
                .remove(0);
            if new::project(&name).check().is_err() {
                return Err(bad(format!(
                    "`gg new` takes a package's name, of ASCII letters, digits, `-` and `_`, \
                     starting with a letter or `_`, and not one Windows keeps for a device, as \
                     `con`, not `{name}`"
                )));
            }
            let engine = parsed
                .value("--engine")
                .map(|given| new::Engine::parse(&given));
            Command::New(name, engine.transpose().map_err(bad)?)
        }
        _ => unreachable!("`parse` passes the project commands alone"),
    };
    Ok(command)
}

fn control_args(name: &str, parsed: &mut Parsed) -> Result<Command, Failure> {
    let command = match name {
        "scenario" => {
            let name = parsed.positional(0, 1, "scenario [NAME]")?.pop();
            Command::Scenario(parsed.pick()?, crate::scenario::Request::Named(name))
        }
        "wait" => {
            parsed.positional(0, 0, "wait [--revision REV | --recipe NAME [--loaded PATH] | --peer-ticks N] [--timeout <SECONDS>]")?;
            let timeout = parsed.seconds("--timeout", 300)?;
            let scope = crate::scenario::Scope {
                revision: parsed.value("--revision"),
                recipe: parsed.value("--recipe"),
                loaded: parsed.value("--loaded"),
                peer_ticks: parsed
                    .value("--peer-ticks")
                    .map(|text| {
                        text.parse()
                            .map_err(|_| bad("--peer-ticks takes a whole number".to_owned()))
                    })
                    .transpose()?,
            };
            let mut pick = parsed.pick()?;
            if let Some(request) = scope.request()? {
                pick.timeout = timeout;
                Command::Scenario(pick, request)
            } else {
                Command::Wait(pick, timeout)
            }
        }
        "rebuild" => {
            parsed.positional(0, 0, "rebuild [--fresh] [--discard] [--timeout <SECONDS>]")?;
            let timeout = parsed.seconds("--timeout", 300)?;
            let fresh = parsed.switch("--fresh");
            let discard = parsed.switch("--discard");
            Command::Rebuild {
                pick: parsed.pick()?,
                timeout,
                fresh,
                discard,
            }
        }
        "hold" | "release" => {
            let usage = format!("{name} [--timeout <SECONDS>]");
            parsed.positional(0, 0, &usage)?;
            let release = name == "release";
            let timeout = parsed.seconds("--timeout", if release { 300 } else { 30 })?;
            Command::Hold {
                pick: parsed.pick()?,
                timeout,
                release,
            }
        }
        "step" => {
            let ticks = parsed.positional(0, 1, "step [N]")?;
            let ticks = match ticks.first() {
                Some(ticks) => ticks.parse::<u64>().map_err(|_| {
                    bad(format!("`gg step` takes a number of ticks, not `{ticks}`"))
                })?,
                None => 1,
            };
            let mut params = json!({"ticks": ticks});
            parsed.observe(&mut params)?;
            call(parsed, "step", params)?
        }
        "scene" => {
            let usage = "scene open <PATH> [--discard] | scene save [PATH [--replace]] | scene new \
                         [--discard]";
            let given = parsed.positional(1, 2, usage)?;
            let params = match (given[0].as_str(), given.get(1)) {
                ("open", Some(path)) => {
                    let discard = parsed.switch("--discard");
                    json!({"action": "open", "path": absolute(path)?, "discard": discard})
                }
                ("save", None) => json!({"action": "save"}),
                ("save", Some(path)) => {
                    let mut params = json!({"action": "save", "path": absolute(path)?});
                    if parsed.switch("--replace") {
                        params["replace"] = true.into();
                    }
                    params
                }
                ("new", None) => json!({"action": "new", "discard": parsed.switch("--discard")}),
                _ => return Err(bad(format!("it's `gg {usage}`"))),
            };
            call(parsed, "scene", params)?
        }
        "snapshot" => {
            let path = parsed.positional(0, 1, "snapshot [PATH]")?;
            let params = match path.first() {
                Some(path) => json!({"path": absolute(path)?}),
                None => json!({}),
            };
            call(parsed, "snapshot", params)?
        }
        _ => unreachable!("`parse` passes the control commands alone"),
    };
    Ok(command)
}

fn view_args(name: &str, parsed: &mut Parsed) -> Result<Command, Failure> {
    let command = match name {
        "input" => {
            let given = parsed.positional(1, 1, "input [--hold <TICKS>] <EVENTS>")?;
            let events: Value = serde_json::from_str(&given[0])
                .map_err(|error| bad(format!("EVENTS isn't JSON: {error}")))?;
            if !events.is_array() {
                return Err(bad("EVENTS is a JSON array of input events".to_owned()));
            }
            let mut params = json!({"events": events});
            if let Some(hold) = parsed.value("--hold") {
                let ticks = hold
                    .parse::<u64>()
                    .map_err(|_| bad(format!("`--hold` takes a number of ticks, not `{hold}`")))?;
                params["hold"] = json!(ticks);
            }
            parsed.observe(&mut params)?;
            if params.get("observe").is_some() && params.get("hold").is_none() {
                return Err(bad("input --observe needs --hold".to_owned()));
            }
            call(parsed, "input", params)?
        }
        "press" => {
            let usage = "press <NODE> [--ui <UI>] [--ticks <N>]";
            let node = parsed.positional(1, 1, usage)?.remove(0);
            let ticks = parsed.value("--ticks").map(|ticks| {
                ticks
                    .parse::<u64>()
                    .map_err(|_| bad(format!("`--ticks` takes a number of ticks, not `{ticks}`")))
            });
            let press = gg_api::Press {
                node,
                ui: parsed.value("--ui"),
                ticks: ticks.transpose()?,
            };
            call(parsed, "press", serde_json::to_value(press).expect("JSON"))?
        }
        "capture" => {
            let usage = "capture [--own] [--view-mode <NAME>[,<NAME>...]]... [--rect X,Y,W,H] \
                         [--most-side <N>] [--paths <N>] [--bounces <N>] [PATH]";
            let path = parsed.positional(0, 1, usage)?;
            let mut params = json!({});
            if let Some(path) = path.first() {
                params["path"] = json!(absolute(path)?);
            }
            if parsed.switch("--own") {
                params["own"] = json!(true);
            }
            if let Some(rect) = rect(parsed)? {
                params["rect"] = json!(rect);
            }
            if let Some(side) = parsed.value("--most-side") {
                let side = side.parse::<u32>().ok().filter(|&side| side > 0);
                params["most_side"] = json!(side.ok_or_else(|| {
                    bad("`--most-side` takes a whole number of pixels from 1".to_owned())
                })?);
            }
            for (flag, param) in [("--paths", "paths"), ("--bounces", "bounces")] {
                if let Some(given) = parsed.value(flag) {
                    let count = given.parse::<u32>().map_err(|_| {
                        bad(format!("`{flag}` takes a whole number, not `{given}`"))
                    })?;
                    params[param] = json!(count);
                }
            }
            let given = parsed.values("--view-mode");
            let view_modes = (given.iter().flat_map(|names| names.split(',')))
                .map(|name| {
                    game::view_mode(&json!(name.trim())).map_err(|failure| bad(failure.message))
                })
                .collect::<Result<Vec<Value>, Failure>>()?;
            match view_modes.as_slice() {
                [] => call(parsed, "capture", params)?,
                [view_mode] => {
                    params["view_mode"] = view_mode.clone();
                    call(parsed, "capture", params)?
                }
                _ if !path.is_empty() => {
                    return Err(bad(
                        "a PATH holds one PNG, so `gg capture` takes it with one `--view-mode` at \
                         most"
                            .to_owned(),
                    ));
                }
                _ => Command::Capture {
                    pick: parsed.pick()?,
                    params,
                    view_modes,
                },
            }
        }
        "frames" => {
            let usage =
                "frames <N> [--viewpoints <FILE>] [--rect X,Y,W,H] [--view-mode <NAME>] <DIR>";
            let given = parsed.positional(2, 2, usage)?;
            let count = given[0].parse::<u32>().map_err(|_| {
                let what = &given[0];
                bad(format!(
                    "`gg frames` takes how many frames, a whole number, not `{what}`"
                ))
            })?;
            let mut params = json!({"dir": absolute(&given[1])?, "count": count});
            if let Some(file) = parsed.value("--viewpoints") {
                let text = fs::read_to_string(&file)
                    .map_err(|error| bad(format!("can't read the viewpoints `{file}`: {error}")))?;
                // Checked here to name the wrong file, then passed on as written.
                let viewpoints = serde_json::from_str::<Value>(&text).and_then(|viewpoints| {
                    serde_json::from_value::<Vec<gg_api::Viewpoint>>(viewpoints.clone())
                        .map(|_| viewpoints)
                });
                params["viewpoints"] = viewpoints.map_err(|error| {
                    bad(format!(
                        "`{file}` holds a JSON array of viewpoints, as `viewport` takes its \
                         `viewpoint`: {error}"
                    ))
                })?;
            }
            if let Some(rect) = rect(parsed)? {
                params["rect"] = json!(rect);
            }
            if let Some(name) = parsed.value("--view-mode") {
                params["view_mode"] =
                    game::view_mode(&json!(name.trim())).map_err(|failure| bad(failure.message))?;
            }
            call(parsed, "frames", params)?
        }
        "viewport" => {
            let given = parsed.positional(0, 1, "viewport [<SETTINGS>]")?;
            let settings: Value = match given.first() {
                Some(settings) => serde_json::from_str(settings)
                    .map_err(|error| bad(format!("SETTINGS isn't JSON: {error}")))?,
                None => json!({}),
            };
            if !settings.is_object() {
                return Err(bad(
                    "SETTINGS is a JSON object of the viewport's parts".to_owned()
                ));
            }
            call(parsed, "viewport", settings)?
        }
        "overlays" => {
            let usage = "overlays [--on <LIST>] [--off <LIST>] [--only] [--view-mode <NAME>] \
                         [--skip <LIST>] [--bar | --no-bar]";
            parsed.positional(0, 0, usage)?;
            let names = |given: Vec<String>| -> Vec<String> {
                (given.iter().flat_map(|names| names.split(',')))
                    .map(str::trim)
                    .filter(|name| !name.is_empty())
                    .map(str::to_owned)
                    .collect()
            };
            let mut params = json!({});
            let on = names(parsed.values("--on"));
            if !on.is_empty() {
                params["on"] = json!(on);
            }
            let off = names(parsed.values("--off"));
            if !off.is_empty() {
                params["off"] = json!(off);
            }
            if parsed.switch("--only") {
                params["only"] = json!(true);
            }
            if let Some(view_mode) = parsed.value("--view-mode") {
                params["view_mode"] = match view_mode.trim() {
                    "light" => Value::Null,
                    view_mode => json!(view_mode),
                };
            }
            if let Some(skip) = parsed.value("--skip") {
                params["skip"] = match skip.trim() {
                    "none" => json!([]),
                    _ => json!(names(vec![skip])),
                };
            }
            match (parsed.switch("--bar"), parsed.switch("--no-bar")) {
                (true, true) => {
                    return Err(bad("`--bar` and `--no-bar` don't go together".to_owned()));
                }
                (bar, no_bar) if bar || no_bar => params["bar"] = json!(bar),
                _ => {}
            }
            call(parsed, "overlays", params)?
        }
        "pick" => {
            let given = parsed.positional(2, 2, "pick <X> <Y> [--within <ENTITY>]")?;
            let coordinate = |given: &str| number("pick", "a pixel's X and Y", given);
            let at = [coordinate(&given[0])?, coordinate(&given[1])?];
            // `within` stays out unless given: a game of an older engine refuses unknown fields.
            let within = parsed.value("--within");
            let pick = serde_json::to_value(gg_api::Pick { at, within }).expect("JSON");
            call(parsed, "pick", pick)?
        }
        "cast" => {
            let usage = "cast [<X> <Y> | --from <X> <Y> --to <X> <Y>] [--exclude <ENTITY>]";
            let given = parsed.positional(0, 2, usage)?;
            let point = |given: &[String], what: &str| match given {
                [] => Ok(None),
                [x, y] => Ok(Some([number("cast", what, x)?, number("cast", what, y)?])),
                _ => Err(bad(format!("`gg cast` takes {what}, both or neither"))),
            };
            let at = point(&given, "a pixel's X and Y")?;
            let from = point(&parsed.values("--from"), "`--from`'s X and Y")?;
            let to = point(&parsed.values("--to"), "`--to`'s X and Y")?;
            if from.is_some() != to.is_some() || (at.is_some() && from.is_some()) {
                let what = "`gg cast` takes a pixel, or a line `--from` a point `--to` another";
                return Err(bad(what.to_owned()));
            }
            let cast = gg_api::Cast {
                at,
                from,
                to,
                exclude: parsed.value("--exclude"),
            };
            let cast = serde_json::to_value(cast).expect("JSON");
            call(parsed, "cast", cast)?
        }
        "world-to-screen" => {
            let given = parsed.positional(1, 3, "world-to-screen <ENTITY | X Y Z>")?;
            let asked = match &given[..] {
                [entity] => gg_api::WorldToScreen {
                    entity: Some(entity.clone()),
                    point: None,
                },
                [x, y, z] => {
                    let coordinate =
                        |given: &str| number("world-to-screen", "a point's X, Y and Z", given);
                    gg_api::WorldToScreen {
                        entity: None,
                        point: Some([coordinate(x)?, coordinate(y)?, coordinate(z)?]),
                    }
                }
                _ => {
                    return Err(bad(
                        "`gg world-to-screen` takes an entity, or a point's X, Y and Z".to_owned(),
                    ));
                }
            };
            call(
                parsed,
                "world_to_screen",
                serde_json::to_value(asked).expect("JSON"),
            )?
        }
        "pixel" => {
            let given = parsed.positional(2, 2, "pixel <X> <Y> [--own]")?;
            let at = given.iter().map(|given| {
                given.parse::<f64>().map_err(|_| {
                    bad(format!(
                        "`gg pixel` takes a pixel's X and Y, numbers, not `{given}`"
                    ))
                })
            });
            let at: [f64; 2] = at
                .collect::<Result<Vec<f64>, Failure>>()?
                .try_into()
                .expect("two numbers, as many as `positional` took");
            Command::Pixel {
                at: pixel::checked(at).map_err(|failure| bad(failure.message))?,
                own: parsed.switch("--own"),
                pick: parsed.pick()?,
            }
        }
        _ => unreachable!("`parse` passes the view commands alone"),
    };
    Ok(command)
}

/// The `--rect X,Y,W,H` given, if any.
///
/// Fails with `gg.args` for anything but four whole numbers.
fn rect(parsed: &mut Parsed) -> Result<Option<[u32; 4]>, Failure> {
    let Some(rect) = parsed.value("--rect") else {
        return Ok(None);
    };
    let numbers = (rect.split(','))
        .map(|number| number.trim().parse::<u32>())
        .collect::<Result<Vec<u32>, _>>();
    let numbers = numbers
        .ok()
        .and_then(|numbers| <[u32; 4]>::try_from(numbers).ok());
    numbers.map(Some).ok_or_else(|| {
        bad(format!(
            "`--rect` takes X,Y,WIDTH,HEIGHT, four whole numbers, not `{rect}`"
        ))
    })
}

fn read_args(name: &str, parsed: &mut Parsed) -> Result<Command, Failure> {
    let command = match name {
        "sessions" => {
            parsed.positional(0, 0, "sessions")?;
            Command::Sessions(parsed.scope()?.map(|scope| scope.manifest))
        }
        "logs" => {
            let usage = "logs [<LEVEL>] [--code <CODE>] [--last <N>] [--follow]";
            let given = parsed.positional(0, 1, usage)?;
            let level = given.into_iter().next().or_else(|| parsed.value("--level"));
            let level = level.unwrap_or_else(|| "warn".to_owned());
            let level = level.to_ascii_lowercase();
            if !gg_api::LEVELS.contains(&level.as_str()) {
                return Err(bad(format!(
                    "LEVEL is `error`, `warn`, `info`, `debug` or `trace`, not `{level}`"
                )));
            }
            let asked = game::LogsAsked {
                level,
                code: parsed.value("--code").filter(|code| !code.is_empty()),
                last: parsed.number("--last", MOST_LOG_LINES)?,
                follow: parsed.switch("--follow"),
            };
            Command::Logs(parsed.pick()?, asked)
        }
        "system" => {
            parsed.positional(0, 0, "system [--last <N>]")?;
            let last = gg_api::system::RECENT_READINGS;
            let ask = gg_api::system::Ask {
                last: Some(parsed.number("--last", last)?),
            };
            call(parsed, "system", serde_json::to_value(ask).expect("JSON"))?
        }
        "entities" => {
            let usage = "entities [<COMPONENT>] [--roots | --parent <ENTITY>] [--name <TEXT>] \
                         [--fields <FIELDS>] [--skip <N>] [--take <N>] [--children <N>]";
            let given = parsed.positional(0, 1, usage)?;
            let with = given.into_iter().next().or_else(|| parsed.value("--with"));
            let skip: usize = parsed.number("--skip", 0)?;
            let take: usize = parsed.number("--take", 100)?;
            let fields = parsed.fields();
            let roots = parsed.switch("--roots");
            let parent = parsed.value("--parent");
            if roots && parent.is_some() {
                return Err(bad(
                    "`--roots` lists roots, which have no `--parent`".to_owned()
                ));
            }
            let children = parsed.number("--children", game::MOST_CHILDREN)?;
            let entities = gg_api::Entities {
                with,
                skip,
                take,
                fields,
                roots,
                parent,
                name: parsed.value("--name"),
                since: None,
                children: Some(children),
            };
            let params = serde_json::to_value(entities).expect("JSON");
            shown_as(parsed, "entities", params, Shown::Entities(children))?
        }
        "assets" => {
            parsed.positional(0, 0, "assets [--kind <KIND>] [--skip <N>] [--take <N>]")?;
            // The game refuses an unknown kind.
            let kind = parsed.value("--kind");
            let skip: usize = parsed.number("--skip", 0)?;
            let take: usize = parsed.number("--take", 100)?;
            call(
                parsed,
                "assets",
                json!({"kind": kind, "skip": skip, "take": take}),
            )?
        }
        "spectrogram" => {
            let usage = "spectrogram <SOUND> [--against <SOUND>] [--seconds <FROM,TO>] \
                         [--hz <LOW,HIGH>] [--width <N>] [--height <N>] [PATH]";
            let given = parsed.positional(1, 2, usage)?;
            let mut params = json!({"sound": given[0]});
            if let Some(path) = given.get(1) {
                params["path"] = json!(absolute(path)?);
            }
            if let Some(against) = parsed.value("--against") {
                params["against"] = json!(against);
            }
            for range in ["seconds", "hz"] {
                if let Some(given) = parsed.value(&format!("--{range}")) {
                    let numbers = (given.split(','))
                        .map(|number| number.trim().parse::<f64>().ok())
                        .collect::<Option<Vec<f64>>>();
                    let pair = numbers.and_then(|numbers| <[f64; 2]>::try_from(numbers).ok());
                    params[range] = json!(pair.ok_or_else(|| {
                        bad(format!(
                            "`--{range}` takes two numbers, FROM,TO, not `{given}`"
                        ))
                    })?);
                }
            }
            for side in ["width", "height"] {
                if let Some(pixels) = parsed.value(&format!("--{side}")) {
                    let pixels = pixels.parse::<u32>().ok().filter(|&pixels| pixels > 0);
                    params[side] = json!(pixels.ok_or_else(|| {
                        bad(format!("`--{side}` takes a whole number of pixels from 1"))
                    })?);
                }
            }
            call(parsed, "spectrogram", params)?
        }
        "fit-sound" => {
            let usage = "fit-sound <RECORDING> <PATH> [--tones <N>] [--bands <N>]";
            let given = parsed.positional(2, 2, usage)?;
            let mut params = json!({"sound": given[0], "path": given[1]});
            for count in ["tones", "bands"] {
                if let Some(given) = parsed.value(&format!("--{count}")) {
                    let most = gg_api::MOST_FIT_LAYERS;
                    let number = given.parse::<u32>().ok().filter(|&n| n <= most);
                    params[count] = json!(number.ok_or_else(|| {
                        bad(format!("`--{count}` takes a whole number from 0 to {most}"))
                    })?);
                }
            }
            call(parsed, "fit_sound", params)?
        }
        "refine-sound" => {
            let usage = "refine-sound <SOUND> <RECORDING> [--path <PATH>] [--tries <N>]";
            let given = parsed.positional(2, 2, usage)?;
            let mut params = json!({"sound": given[0], "against": given[1]});
            if let Some(path) = parsed.value("--path") {
                params["path"] = json!(path);
            }
            if let Some(given) = parsed.value("--tries") {
                let most = gg_api::MOST_REFINE_TRIES;
                let tries = given.parse::<u32>().ok().filter(|n| (1..=most).contains(n));
                params["tries"] = json!(tries.ok_or_else(|| {
                    bad(format!("`--tries` takes a whole number from 1 to {most}"))
                })?);
            }
            let timeout = parsed.seconds("--timeout", REFINE_TIMEOUT_S)?;
            let mut command = call(parsed, "refine_sound", params)?;
            if let Command::Call { pick, .. } = &mut command {
                pick.timeout = timeout;
            }
            command
        }
        "entity" => {
            let id = parsed
                .positional(1, 1, "entity <ENTITY> [--children <N>]")?
                .remove(0);
            let children = parsed.number("--children", game::MOST_CHILDREN)?;
            shown_as(
                parsed,
                "entity",
                json!({"id": id, "children": children}),
                Shown::Entity(children),
            )?
        }
        "get" | "explain" => {
            let mut given =
                parsed.positional(2, 3, &format!("{name} <ENTITY> <COMPONENT>[.<PATH>]"))?;
            let path = if given.len() == 3 {
                given.remove(2)
            } else {
                String::new()
            };
            let (id, component) = (given.remove(0), given.remove(0));
            let mut params = json!({"id": id, "component": component, "path": path});
            if name == "get" && parsed.switch("--context") {
                params["context"] = json!(true);
            }
            call(parsed, name, params)?
        }
        _ => unreachable!("`parse` passes the read commands alone"),
    };
    Ok(command)
}

/// `apply`'s `params`, with `play` if `--play` asks for an edit of the playing copy alone. Without
/// it, `play` is left out, which an older game's API refuses.
fn alone(parsed: &mut Parsed, mut params: Value) -> Value {
    if parsed.switch("--play") {
        params["play"] = json!(true);
    }
    params
}

/// `set`'s VALUE: JSON, or else a string, unless it starts as JSON does.
///
/// A string saves quoting. JSON with a typo mustn't go as a string, or the game's error would blame
/// its kind.
///
/// Fails with `gg.args` for text that starts as JSON does and isn't JSON.
fn value_of(raw: String) -> Result<Value, Failure> {
    let error = match serde_json::from_str(&raw) {
        Ok(value) => return Ok(value),
        Err(error) => error,
    };
    let text = raw.trim_start();
    let word = |word: &str| {
        (text.strip_prefix(word))
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    };
    let json_like = text.starts_with(['[', '{', '"', '-'])
        || text.starts_with(|c: char| c.is_ascii_digit())
        || ["true", "false", "null"].into_iter().any(word);
    if json_like {
        return Err(bad(format!(
            "VALUE starts as JSON does, and isn't JSON: {error}; quote a string that starts so, \
             as '\"2nd\"'"
        )));
    }
    Ok(Value::String(raw))
}

fn edit_args(name: &str, parsed: &mut Parsed) -> Result<Command, Failure> {
    let command = match name {
        "apply" => {
            let given = parsed.positional(1, 1, "apply <OPERATIONS>")?;
            let operations: Value = serde_json::from_str(&given[0])
                .map_err(|error| bad(format!("OPERATIONS isn't JSON: {error}")))?;
            if !operations.is_array() {
                return Err(bad("OPERATIONS is a JSON array of operations".to_owned()));
            }
            let params = alone(parsed, json!({"operations": operations}));
            edit(parsed, params)?
        }
        "save-prefab" => {
            let given = parsed.positional(1, 2, "save-prefab <ENTITY> [PATH]")?;
            let mut params = json!({"id": given[0]});
            if let Some(path) = given.get(1) {
                params["path"] = json!(absolute(path)?);
            }
            call(parsed, "save_prefab", params)?
        }
        "set" => {
            let mut given = parsed.positional(3, 4, "set <ENTITY> <COMPONENT>[.<PATH>] <VALUE>")?;
            // The game moves a path given after the type's `.` into `path`.
            let raw = given.pop().expect("three or four");
            let path = if given.len() == 3 {
                given.pop().expect("four")
            } else {
                String::new()
            };
            let value = value_of(raw)?;
            let set = json!({"id": given[0], "component": given[1], "path": path, "value": value});
            let params = alone(parsed, json!({"operations": [{"set": set}]}));
            edit(parsed, params)?
        }
        method @ ("undo" | "redo") => {
            parsed.positional(0, 0, &format!("{method} [--author <NAME>] [--force]"))?;
            let author = parsed.value("--author");
            let mut params = json!({"author": author});
            // `force` is left out unless forced, because an older game's API refuses it.
            if parsed.switch("--force") {
                params["force"] = json!(true);
            }
            call(parsed, method, params)?
        }
        "edits" => {
            parsed.positional(0, 0, "edits [--author <NAME>] [--last <N>]")?;
            let author = parsed.value("--author");
            let last: usize = parsed.number("--last", MOST_EDITS)?;
            call(parsed, "edits", json!({"author": author, "last": last}))?
        }
        _ => unreachable!("`parse` passes the edit commands alone"),
    };
    Ok(command)
}

fn debug_args(parsed: &mut Parsed) -> Result<Command, Failure> {
    let usage = "debug [break <SCRIPT> [<LINE>...] | pause | continue | into | over | out] \
                 [--wait <SECONDS>]";
    let given = parsed.positional(0, usize::MAX, usage)?;
    let wait: u64 = parsed.number("--wait", 0)?;
    let mut params = json!({"wait_ms": wait.saturating_mul(1000)});
    match given.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [] => {}
        ["break", script, ref lines @ ..] => {
            let lines = lines.iter().map(|line| {
                line.parse::<u32>()
                    .ok()
                    .filter(|&line| line > 0)
                    .ok_or_else(|| {
                        bad(format!("`gg debug break` takes lines from 1, not `{line}`"))
                    })
            });
            let lines = lines.collect::<Result<Vec<u32>, Failure>>()?;
            params["breakpoints"] = json!({"script": script, "lines": lines});
        }
        [action @ ("pause" | "continue")] => params["action"] = json!(action),
        [step @ ("into" | "over" | "out")] => params["action"] = json!(format!("step_{step}")),
        _ => return Err(bad(format!("it's `gg {usage}`"))),
    }
    call(parsed, "debug", params)
}

/// `ui` alone is the game's method, and `ui check` needs no game.
fn ui_args(parsed: &mut Parsed) -> Result<Command, Failure> {
    let usage = "ui | ui check [FILE...] [--theme <FILE>]";
    let mut given = parsed.positional(0, usize::MAX, usage)?;
    match given.first().map(String::as_str) {
        None => call(parsed, "ui", Value::Null),
        Some("check") => {
            let files = given.split_off(1);
            let theme = parsed.value("--theme");
            let project = parsed.scope()?.map(|scope| scope.dir().to_owned());
            ui::Check::new(files, theme, project).map(Command::UiCheck)
        }
        Some(_) => Err(bad(format!("it's `gg {usage}`"))),
    }
}

/// A name travels in each edit and can appear in the MCP client's instructions.
pub(crate) const MOST_AGENT: usize = 64;

pub(crate) fn agent_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '-' | '_' | '.')
}

fn agent(
    flag: Option<String>,
    env: Result<String, std::env::VarError>,
    default: &str,
) -> Result<String, Failure> {
    let name = match (flag, env) {
        (Some(name), _) | (None, Ok(name)) => name,
        (None, Err(std::env::VarError::NotPresent)) => return Ok(default.to_owned()),
        (None, Err(_)) => return Err(bad("GG_AGENT isn't valid Unicode".to_owned())),
    };
    if name.is_empty() || name.len() > MOST_AGENT || !name.chars().all(agent_char) {
        return Err(bad(format!(
            "`--agent` or GG_AGENT needs a name of 1 to {MOST_AGENT} bytes of letters, digits, `-`, `_` or `.`"
        )));
    }
    if matches!(name.as_str(), "editor" | "inspector") {
        return Err(bad(format!(
            "`{name}` is reserved for the game's own tools"
        )));
    }
    Ok(name)
}

fn mcp_args(parsed: &mut Parsed) -> Result<Command, Failure> {
    parsed.positional(0, 0, "mcp")?;
    // An unnamed MCP session takes a name once, when it initializes.
    let mut pick = parsed.pick_as("")?;
    if let Some(profile) = parsed.value("--profile") {
        if pick.grant.is_some() {
            return Err(bad("give either `--profile` or `--grant`".to_owned()));
        }
        let capabilities: &[&str] = match profile.as_str() {
            "inspector" => &["read", "view"],
            "playtester" => &["read", "view", "play", "input"],
            "developer" => return Ok(Command::Mcp(pick)),
            _ => {
                return Err(bad(format!(
                    "unknown profile `{profile}`. Choose inspector, playtester or developer"
                )));
            }
        };
        pick.grant = Some(capabilities.iter().map(|&name| name.to_owned()).collect());
    }
    Ok(Command::Mcp(pick))
}

fn call_args(parsed: &mut Parsed) -> Result<Command, Failure> {
    let mut given = parsed.positional(1, 2, "call <METHOD> [<PARAMS>]")?;
    let params = match given.get(1) {
        Some(params) => serde_json::from_str(params)
            .map_err(|error| bad(format!("PARAMS isn't JSON: {error}")))?,
        None => Value::Null,
    };
    let method = given.remove(0);
    call(parsed, &method, params)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Command, Failure> {
        let args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
        parse(&args)
    }

    #[test]
    fn an_agent_flag_takes_precedence_over_the_environment_and_then_the_default() {
        let absent = || Err(std::env::VarError::NotPresent);
        assert_eq!(agent(None, absent(), "gg").unwrap(), "gg");
        assert_eq!(agent(None, absent(), "").unwrap(), "");
        let env = || Ok("team".to_owned());
        for default in ["gg", ""] {
            assert_eq!(agent(None, env(), default).unwrap(), "team");
            assert_eq!(agent(Some("me".to_owned()), env(), default).unwrap(), "me");
            assert!(agent(None, Ok(String::new()), default).is_err());
        }
    }

    #[test]
    fn an_agent_names_the_client_even_when_undoing_another_authors_edit() {
        let Ok(Command::Call { pick, params, .. }) =
            parsed(&["--agent", "art", "undo", "--author", "game"])
        else {
            panic!("an undo");
        };
        assert_eq!(pick.client, "art");
        assert_eq!(params["author"], "game");
        let Ok(Command::Wait(pick, _)) = parsed(&["wait", "--agent=art"]) else {
            panic!("a wait");
        };
        assert_eq!(pick.client, "art");
        let Ok(Command::Mcp(pick)) = parsed(&["mcp", "--agent", "art"]) else {
            panic!("an MCP server");
        };
        assert_eq!(pick.client, "art");
        for name in ["", " ", "../game", "editor", "inspector", &"é".repeat(33)] {
            assert!(parsed(&["--agent", name, "undo"]).is_err(), "{name:?}");
        }
    }

    #[test]
    fn retry_takes_a_pick_alone() {
        let Ok(Command::Retry(pick)) = parsed(&["--pid", "7", "retry"]) else {
            panic!("a retry");
        };
        assert_eq!(pick.pid, Some(7));
        assert!(parsed(&["retry", "apply"]).is_err());
    }

    /// `gg ui` is the game's method, and `gg ui check` gg's own, which picks no game.
    #[test]
    fn ui_check_takes_files_and_a_theme() {
        let given = ["ui", "check", "a.ui", "b.theme", "--theme", "b.theme"];
        let Ok(Command::UiCheck(asked)) = parsed(&given) else {
            panic!("a check");
        };
        let files = vec!["a.ui".to_owned(), "b.theme".to_owned()];
        let want = ui::Check::new(files, Some("b.theme".to_owned()), None);
        assert_eq!(Ok(asked), want);
        let called = parsed(&["ui"]);
        assert!(matches!(called, Ok(Command::Call { method, .. }) if method == "ui"));
    }

    #[test]
    fn wait_and_rebuild_take_a_timeout_and_a_pick() {
        let Ok(Command::Wait(pick, timeout)) = parsed(&["wait"]) else {
            panic!("a wait");
        };
        assert_eq!((pick.pid, timeout), (None, Duration::from_secs(300)));
        let Ok(Command::Wait(pick, timeout)) = parsed(&["--pid", "7", "wait", "--timeout=5"])
        else {
            panic!("a wait");
        };
        assert_eq!((pick.pid, timeout), (Some(7), Duration::from_secs(5)));
        for rejected in [
            &["wait", "--peer-ticks", "0"][..],
            &["wait", "--recipe", "table", "--revision", "7"],
            &["wait", "--loaded", "a.png"],
            &["wait", "--recipe", "table", "--loaded", "../a.png"],
        ] {
            assert!(parsed(rejected).is_err(), "{rejected:?}");
        }
        let Ok(Command::Scenario(pick, _)) =
            parsed(&["--pid", "7", "wait", "--peer-ticks", "30", "--timeout", "2"])
        else {
            panic!("scoped wait");
        };
        assert_eq!((pick.pid, pick.timeout), (Some(7), Duration::from_secs(2)));
        let Ok(Command::Rebuild {
            pick,
            timeout,
            fresh,
            discard,
        }) = parsed(&["rebuild"])
        else {
            panic!("a rebuild");
        };
        assert_eq!(
            (pick.pid, timeout, fresh, discard),
            (None, Duration::from_secs(300), false, false)
        );
        let given = parsed(&[
            "--pid",
            "7",
            "rebuild",
            "--fresh",
            "--discard",
            "--timeout=9",
        ]);
        let Ok(Command::Rebuild {
            pick,
            timeout,
            fresh,
            discard,
        }) = given
        else {
            panic!("a rebuild");
        };
        assert_eq!(
            (pick.pid, timeout, fresh, discard),
            (Some(7), Duration::from_secs(9), true, true)
        );
        // A hold returns once taken; a release waits as `wait` does.
        for (args, held) in [
            (&["hold"][..], (false, 30)),
            (&["release"][..], (true, 300)),
            (&["release", "--timeout=4"][..], (true, 4)),
        ] {
            let Ok(Command::Hold {
                timeout, release, ..
            }) = parsed(args)
            else {
                panic!("a hold: {args:?}");
            };
            assert_eq!((release, timeout), (held.0, Duration::from_secs(held.1)));
        }
        assert!(parsed(&["hold", "now"]).is_err());
    }

    #[test]
    fn grant_names_the_capabilities_a_connection_is_kept_to() {
        let granted = |args: &[&str]| match parsed(args) {
            Ok(Command::Call { pick, .. } | Command::Mcp(pick)) => pick.grant,
            _ => panic!("{args:?}"),
        };
        let read_view = Some(vec!["read".to_owned(), "view".to_owned()]);
        assert_eq!(granted(&["mcp", "--grant", "read, view"]), read_view);
        assert_eq!(granted(&["status", "--grant=read,view"]), read_view);
        assert_eq!(granted(&["status"]), None);
        assert_eq!(granted(&["mcp", "--profile", "inspector"]), read_view);
        assert_eq!(
            granted(&["--profile=playtester", "mcp"]),
            granted(&["mcp", "--grant", "read,view,play,input"])
        );
        assert_eq!(granted(&["mcp", "--profile", "developer"]), None);
        assert_eq!(granted(&["mcp"]), None);
        for args in [
            &["mcp", "--profile=unknown"][..],
            &["mcp", "--profile=inspector", "--grant=patch"],
            &["mcp", "--grant=read", "--profile=developer"],
            &["mcp", "--profile=developer", "--profile=inspector"],
            &["status", "--profile=inspector"],
        ] {
            assert!(parsed(args).is_err(), "{args:?}");
        }
    }

    #[test]
    fn sampled_input_and_a_guarded_set_keep_their_targets() {
        let Ok(Command::Call { params, .. }) = parsed(&[
            "input",
            "--hold",
            "96",
            r#"[{"action":{"name":"Jump"}}]"#,
            "--observe",
            "Hero",
            "--fields",
            "Transform.translation.y, Motor.grounded",
            "--until-rising",
            "Motor.grounded",
        ]) else {
            panic!("an input");
        };
        assert_eq!(params["hold"], 96);
        assert_eq!(
            params["observe"],
            json!({
                "entity":"Hero", "fields":["Transform.translation.y","Motor.grounded"],
                "until":{"rising_edge":"Motor.grounded"}
            })
        );
        let Ok(Command::Call { params, .. }) = parsed(&[
            "set",
            "Hero",
            "Motor.target",
            "null",
            "--expect",
            "null",
            "--expect-authored",
            "other",
        ]) else {
            panic!("a set");
        };
        assert_eq!(params["expect"], json!({"value":null,"authored":"other"}));
    }

    #[test]
    fn commands_parse_into_their_calls_with_their_options() {
        let Ok(Command::Call {
            pick,
            method,
            params,
            ..
        }) = parsed(&[
            "get",
            "00000000000000ff",
            "Transform",
            "translation.x",
            "--pid=7",
        ])
        else {
            panic!("a call");
        };
        assert_eq!(
            (pick.pid, pick.app, pick.timeout),
            (Some(7), None, Duration::from_secs(30))
        );
        assert_eq!(method, "get");
        let want =
            json!({"id": "00000000000000ff", "component": "Transform", "path": "translation.x"});
        assert_eq!(params, want);
        let Ok(Command::Call { params, .. }) = parsed(&["get", "Hero", "Name", "--context"]) else {
            panic!("a contextual read");
        };
        assert_eq!(params["context"], true);
        let Ok(Command::Call { params, shown, .. }) = parsed(&[
            "set",
            "Hero",
            "Name",
            "Next",
            "--preview",
            "--if-revision",
            "one",
        ]) else {
            panic!("a guarded preview");
        };
        assert_eq!(params["if_revision"], "one");
        assert_eq!(params["preview"], true);
        assert!(
            matches!(shown, Shown::Whole),
            "no note claiming the edit was kept"
        );
        let Ok(Command::Call { params, .. }) = parsed(&[
            "entities", "--with", "Sprite", "--take", "5", "--app", "Sandbox",
        ]) else {
            panic!("a call");
        };
        assert_eq!(
            params,
            json!({"with": "Sprite", "skip": 0, "take": 5, "children": 16})
        );
        let fields = [
            "entities",
            "--fields",
            "Transform.translation, Unit",
            "--fields",
            "Name",
        ];
        let Ok(Command::Call { params, .. }) = parsed(&fields) else {
            panic!("a call");
        };
        let fields = json!(["Transform.translation", "Unit", "Name"]);
        assert_eq!(params["fields"], fields);
        // The game splits a path after the type's `.`. VALUE is JSON, or else a string.
        for (given, path, value) in [
            (&["set", "Hero", "Player.speed", "9"][..], "", json!(9)),
            (
                &["set", "Hero", "Name", "", "Hero 2"][..],
                "",
                json!("Hero 2"),
            ),
            (
                &["set", "Hero", "Name", "", "nullable"][..],
                "",
                json!("nullable"),
            ),
            (
                &["set", "Hero", "Player", "speed", "9"][..],
                "speed",
                json!(9),
            ),
        ] {
            let Ok(Command::Call {
                method,
                params,
                shown,
                ..
            }) = parsed(given)
            else {
                panic!("a call");
            };
            let set = &params["operations"][0]["set"];
            assert_eq!((method.as_str(), &set["path"]), ("apply", &json!(path)));
            assert_eq!(set["value"], value, "{given:?}");
            assert!(
                params.get("play").is_none(),
                "left out, which older games refuse"
            );
            assert_eq!(shown, Shown::Kept, "noted as kept");
        }
        // An edit of only the playing copy, by either command.
        let play = [
            &["set", "--play", "Fight", "Fight.player_hp", "0"][..],
            &["apply", "--play", "[]"][..],
        ];
        for given in play {
            let Ok(Command::Call {
                method,
                params,
                shown,
                ..
            }) = parsed(given)
            else {
                panic!("a call");
            };
            assert_eq!((method.as_str(), &params["play"]), ("apply", &json!(true)));
            assert_eq!(shown, Shown::Whole, "not noted");
        }
        // A forced undo or redo. Unforced, `force` is left out, because older games refuse it.
        for (given, force) in [
            (&["undo", "--force"][..], Some(&json!(true))),
            (
                &["redo", "--author", "editor", "--force"][..],
                Some(&json!(true)),
            ),
            (&["undo"][..], None),
        ] {
            let Ok(Command::Call { method, params, .. }) = parsed(given) else {
                panic!("a call");
            };
            assert_eq!((method.as_str(), params.get("force")), (given[0], force));
        }
        assert!(
            parsed(&["edits", "--force"]).is_err(),
            "edits take no force"
        );
        // The note joins an answer's fields. An answer that isn't an object stays as it is.
        let answer: Value = serde_json::from_str(&Shown::Kept.of(r#"{"ticks":3}"#)).expect("JSON");
        assert_eq!(answer, json!({"ticks": 3, "note": KEPT}));
        assert_eq!(Shown::Kept.of("null"), "null");
        assert_eq!(Shown::Whole.of(r#"{"ticks":3}"#), r#"{"ticks":3}"#);
        // An edit the scene as edited refused is noted so, and one another scene keeps.
        let refused = json!({"ticks": 3, "entities": [], "not_kept": {
            "code": "play.not_kept", "message": "refused"}});
        let answer: Value =
            serde_json::from_str(&Shown::Kept.of(&refused.to_string())).expect("JSON");
        assert_eq!(answer["note"], NOT_KEPT);
        assert_eq!(answer["not_kept"], refused["not_kept"]);
        let kept = Shown::Kept.of(r#"{"ticks":3,"kept_in":"scenes/level2.ron"}"#);
        let answer: Value = serde_json::from_str(&kept).expect("JSON");
        assert_eq!(answer["note"], KEPT_IN);
        let Ok(Command::Call { method, params, .. }) =
            parsed(&["press", "end_turn", "--ui", "fight", "--ticks", "2"])
        else {
            panic!("a call");
        };
        let press = json!({"node": "end_turn", "ui": "fight", "ticks": 2});
        assert_eq!((method.as_str(), params), ("press", press));
        let Ok(Command::Call { params, .. }) = parsed(&["press", "play"]) else {
            panic!("a call");
        };
        assert_eq!(params, json!({"node": "play"}), "unasked options stay out");
        let Ok(Command::Call {
            pick,
            method,
            params,
            ..
        }) = parsed(&["--pid", "7", "--timeout=5", "step", "2", "--app", "Sandbox"])
        else {
            panic!("a call");
        };
        assert_eq!(
            (pick.pid, pick.app.as_deref(), pick.timeout),
            (Some(7), Some("Sandbox"), Duration::from_secs(5))
        );
        assert_eq!((method.as_str(), params), ("step", json!({"ticks": 2})));
        let w = r#"[{"key":{"key":"KeyW","pressed":true}}]"#;
        let Ok(Command::Call { params, .. }) = parsed(&["input", "--hold", "64", w]) else {
            panic!("a call");
        };
        let events = json!([{"key": {"key": "KeyW", "pressed": true}}]);
        assert_eq!(params, json!({"events": events, "hold": 64}));
        let Ok(Command::Run(run)) = parsed(&["--no-patch", "run", "sandbox", "--", "--vsync"])
        else {
            panic!("a run");
        };
        assert_eq!((run.patches, run.args), (false, vec!["--vsync".to_owned()]));
        assert!(matches!(parsed(&["--help"]), Ok(Command::Help(_))));
        let Ok(Command::Run(run)) = parsed(&["run", "sandbox", "--hang", "30", "--", "--vsync"])
        else {
            panic!("a run");
        };
        assert_eq!(
            (run.package.as_str(), run.release, run.patches),
            ("sandbox", false, true)
        );
        assert_eq!(
            (run.hang, run.snapshot, run.args),
            (
                Some(Duration::from_secs(30)),
                Duration::from_secs(5),
                vec!["--vsync".to_owned()]
            )
        );
        // `--hang 0` never reports a hang.
        for (args, hang) in [
            (&["run", "sandbox"][..], Some(Duration::from_secs(10))),
            (&["run", "sandbox", "--hang", "0"], None),
        ] {
            let Ok(Command::Run(run)) = parsed(args) else {
                panic!("a run");
            };
            assert_eq!(run.hang, hang, "{args:?}");
        }
        let Ok(Command::Run(run)) = parsed(&["run", "sandbox", "--snapshot=0", "--no-patch"])
        else {
            panic!("a run");
        };
        assert_eq!(
            (run.snapshot, run.patches, run.peers),
            (Duration::ZERO, false, 1)
        );
        let Ok(Command::Run(run)) = parsed(&["run", "shards", "--peers", "2"]) else {
            panic!("a run");
        };
        assert_eq!((run.peers, run.embedded), (2, false));
        let Ok(Command::Run(run)) = parsed(&["run", "shards", "--embedded"]) else {
            panic!("a run");
        };
        assert!(run.embedded);
        let refused = parsed(&["run", "shards", "--embedded", "--peers", "2"]).err();
        assert_eq!(
            refused.map(|failure| failure.code).as_deref(),
            Some(codes::GG_ARGS.as_str())
        );
        // Tests run outside any project.
        assert_eq!(run.project, None);
        let dir = std::env::temp_dir().join(format!("gg-args-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("a directory");
        let manifest = dir.join(Project::FILE);
        fs::write(&manifest, new::project("probe").text()).expect("written");
        let at = dir.to_str().expect("a UTF-8 path");
        for given in [at, manifest.to_str().expect("a UTF-8 path")] {
            let Ok(Command::Run(run)) = parsed(&["run", "--project", given]) else {
                panic!("a run");
            };
            assert_eq!(run.package, "probe", "{given}");
            let scoped = run.project.map(|scope| scope.manifest);
            assert_eq!(scoped.as_ref(), Some(&manifest), "{given}");
        }
        let Ok(Command::Check(check)) = parsed(&["check", "sandbox", &format!("--project={at}")])
        else {
            panic!("a check");
        };
        assert_eq!(
            (check.package.as_str(), check.project.is_some()),
            ("sandbox", true)
        );
        let Ok(Command::Call { pick, .. }) = parsed(&["status", "--project", at]) else {
            panic!("a call");
        };
        assert_eq!(pick.project.as_ref(), Some(&manifest));
        // `types --luau` writes beside the project's manifest, so it needs a project.
        let Ok(Command::LuauTypes {
            manifest: beside, ..
        }) = parsed(&["types", "--luau", "--project", at])
        else {
            panic!("Luau's types");
        };
        assert_eq!(beside, manifest);
        let outside = parsed(&["types", "--luau"])
            .err()
            .map(|failure| failure.code);
        assert_eq!(outside.as_deref(), Some(codes::GG_ARGS.as_str()));
        let Ok(Command::Ship(ship)) = parsed(&["ship", "shards"]) else {
            panic!("a ship");
        };
        assert_eq!((ship.package.as_str(), ship.project), ("shards", None));
        assert!(matches!(ship.signing, Signing::AdHoc));
        let Ok(Command::Ship(ship)) = parsed(&["ship", "--project", at]) else {
            panic!("a ship");
        };
        assert_eq!(ship.package, "probe");
        assert_eq!(ship.project.map(|scope| scope.manifest), Some(manifest));
        fs::remove_dir_all(&dir).expect("removed");
        let Ok(Command::New(name, None)) = parsed(&["new", "probe"]) else {
            panic!("a new game");
        };
        assert_eq!(name, "probe");
        let Ok(Command::New(_, Some(engine))) = parsed(&["new", "probe", "--engine", "../engine"])
        else {
            panic!("a new game");
        };
        assert_eq!(engine, new::Engine::Path(PathBuf::from("../engine")));
        let Ok(Command::New(_, Some(engine))) = parsed(&[
            "--engine=https://example.com/engine.git#4f2a91c",
            "new",
            "probe",
        ]) else {
            panic!("a new game");
        };
        let url = "https://example.com/engine.git".to_owned();
        let rev = "4f2a91c".to_owned();
        assert_eq!(engine, new::Engine::Git { url, rev });
        let snapshot = std::path::absolute("world.snapshot").unwrap();
        let png = std::path::absolute("view.png").unwrap();
        let level = std::path::absolute("scenes/level2.ron").unwrap();
        let frames = std::path::absolute("frames").unwrap();
        for (args, want) in [
            (
                &["scene", "open", "scenes/level2.ron"][..],
                json!({"action": "open", "path": level, "discard": false}),
            ),
            (
                &["scene", "open", "scenes/level2.ron", "--discard"],
                json!({"action": "open", "path": level, "discard": true}),
            ),
            (&["scene", "save"], json!({"action": "save"})),
            (
                &["scene", "save", "scenes/level2.ron"],
                json!({"action": "save", "path": level}),
            ),
            (
                &["scene", "save", "scenes/level2.ron", "--replace"],
                json!({"action": "save", "path": level, "replace": true}),
            ),
            (
                &["scene", "new"],
                json!({"action": "new", "discard": false}),
            ),
            (
                &["scene", "new", "--discard"],
                json!({"action": "new", "discard": true}),
            ),
            (&["snapshot"][..], json!({})),
            (&["snapshot", "world.snapshot"], json!({"path": snapshot})),
            (&["capture"], json!({})),
            (&["capture", "--own"], json!({"own": true})),
            (
                &["capture", "view.png", "--own"],
                json!({"path": png, "own": true}),
            ),
            (
                &["capture", "--view-mode", "roughness"],
                json!({"view_mode": "roughness"}),
            ),
            (
                &["capture", "--view-mode", "bounce_light"],
                json!({"view_mode": "bounce_light"}),
            ),
            (
                &["capture", "--view-mode", "view depth", "--own", "view.png"],
                json!({"path": png, "own": true, "view_mode": {"image": "view depth"}}),
            ),
            (
                &["frames", "8", "frames"],
                json!({"dir": frames, "count": 8}),
            ),
            (
                &[
                    "frames",
                    "3",
                    "--rect",
                    "1, 2,3,4",
                    "--view-mode=view depth",
                    "frames",
                ],
                json!({"dir": frames, "count": 3, "rect": [1, 2, 3, 4],
                    "view_mode": {"image": "view depth"}}),
            ),
            (&["viewport"], json!({})),
            (
                &["viewport", r#"{"grid":"xz","outline":null}"#],
                json!({"grid": "xz", "outline": null}),
            ),
            (
                &["viewport", r#"{"view_mode":{"image":"view depth"}}"#],
                json!({"view_mode": {"image": "view depth"}}),
            ),
            (
                &["viewport", r#"{"skip":["fog","shadows"]}"#],
                json!({"skip": ["fog", "shadows"]}),
            ),
            (&["overlays"], json!({})),
            (
                &[
                    "overlays",
                    "--on",
                    "fps, colliders",
                    "--on=Enemy aim",
                    "--off",
                    "log",
                ],
                json!({"on": ["fps", "colliders", "Enemy aim"], "off": ["log"]}),
            ),
            (
                &[
                    "overlays",
                    "--only",
                    "--view-mode",
                    "normal",
                    "--skip",
                    "fog,bloom",
                    "--bar",
                ],
                json!({"only": true, "view_mode": "normal", "skip": ["fog", "bloom"], "bar": true}),
            ),
            (
                &[
                    "overlays",
                    "--view-mode",
                    "light",
                    "--skip",
                    "none",
                    "--no-bar",
                ],
                json!({"view_mode": null, "skip": [], "bar": false}),
            ),
            // A pixel outside the view is taken too, and the game answers none.
            (&["pick", "3", "-4.5"], json!({"at": [3.0, -4.5]})),
            (&["cast"], json!({})),
            (
                &["cast", "480", "254.5", "--exclude", "Player"],
                json!({"at": [480.0, 254.5], "exclude": "Player"}),
            ),
            (
                &[
                    "cast",
                    "--from",
                    "-3",
                    "2.5",
                    "--to",
                    "8",
                    "-2",
                    "--exclude",
                    "Player",
                ],
                json!({"from": [-3.0, 2.5], "to": [8.0, -2.0], "exclude": "Player"}),
            ),
            (&["world-to-screen", "Target"], json!({"entity": "Target"})),
            (
                &["world-to-screen", "1", "-2.5", "3"],
                json!({"point": [1.0, -2.5, 3.0]}),
            ),
            (
                &["pick", "3", "4", "--within", "00000000000000ff"],
                json!({"at": [3.0, 4.0], "within": "00000000000000ff"}),
            ),
            // Unasked options stay out, because an older game's API refuses them.
            (&["types"], json!({})),
            (
                &["types", "PointLight", "Transform", "--no-docs"],
                json!({"names": ["PointLight", "Transform"], "docs": false}),
            ),
            (&["edits"], json!({"author": null, "last": 20})),
            (
                &["edits", "--author", "gg", "--last", "3"],
                json!({"author": "gg", "last": 3}),
            ),
            (
                &["entities", "--roots", "--name", "wall"],
                json!({"with": null, "skip": 0, "take": 100, "roots": true, "name": "wall", "children": 16}),
            ),
            (
                &["entities", "--parent", "Level", "--children", "4"],
                json!({"with": null, "skip": 0, "take": 100, "parent": "Level", "children": 4}),
            ),
            (
                &["capture", "--rect", "0,0,64,32", "--most-side", "16"],
                json!({"rect": [0, 0, 64, 32], "most_side": 16}),
            ),
            (&["cells"], Value::Null),
            (&["images"], Value::Null),
            (
                &[
                    "spectrogram",
                    "sounds/hit.wav",
                    "--width",
                    "64",
                    "--height=32",
                ],
                json!({"sound": "sounds/hit.wav", "width": 64, "height": 32}),
            ),
            (
                &[
                    "spectrogram",
                    "sounds/hit.wav",
                    "--against",
                    "sounds/target.wav",
                    "--seconds",
                    "0.1, 0.4",
                    "--hz=500,2000",
                ],
                json!({"sound": "sounds/hit.wav", "against": "sounds/target.wav",
                       "seconds": [0.1, 0.4], "hz": [500.0, 2000.0]}),
            ),
            (
                &[
                    "fit-sound",
                    "sounds/hit.wav",
                    "sounds/hit-fit.sound",
                    "--bands=2",
                ],
                json!({"sound": "sounds/hit.wav", "path": "sounds/hit-fit.sound", "bands": 2}),
            ),
            (
                &[
                    "refine-sound",
                    "sounds/hit.sound",
                    "sounds/hit.wav",
                    "--tries=200",
                    "--path",
                    "sounds/near.sound",
                ],
                json!({"sound": "sounds/hit.sound", "against": "sounds/hit.wav", "tries": 200,
                       "path": "sounds/near.sound"}),
            ),
            (
                &[
                    "input",
                    r#"[{"key":{"key":"KeyW","pressed":true}},"cursor_left"]"#,
                ],
                json!({"events": [{"key": {"key": "KeyW", "pressed": true}}, "cursor_left"]}),
            ),
            (&["assets"], json!({"kind": null, "skip": 0, "take": 100})),
            (
                &["assets", "--kind", "model", "--take", "5"],
                json!({"kind": "model", "skip": 0, "take": 5}),
            ),
            (&["ui"], Value::Null),
            (&["actions"], Value::Null),
            (&["debug"], json!({"wait_ms": 0})),
            (
                &["debug", "break", "scripts/spin.luau", "10", "12"],
                json!({
                    "wait_ms": 0,
                    "breakpoints": {"script": "scripts/spin.luau", "lines": [10, 12]},
                }),
            ),
            (
                &["debug", "break", "scripts/spin.luau"],
                json!({"wait_ms": 0, "breakpoints": {"script": "scripts/spin.luau", "lines": []}}),
            ),
            (
                &["debug", "continue", "--wait", "5"],
                json!({"wait_ms": 5000, "action": "continue"}),
            ),
            (
                &["debug", "out"],
                json!({"wait_ms": 0, "action": "step_out"}),
            ),
        ] {
            let Ok(Command::Call { method, params, .. }) = parsed(args) else {
                panic!("a call");
            };
            // A command's `-` is its method's `_`: `world-to-screen` is `world_to_screen`.
            let named = args[0].replace('-', "_");
            assert_eq!(
                (method.as_str(), params),
                (named.as_str(), want),
                "{args:?}"
            );
        }
        for args in [
            &[
                "capture",
                "--view-mode",
                "base_color,normal",
                "--view-mode",
                "view depth",
            ][..],
            &[
                "capture",
                "--view-mode=base_color",
                "--view-mode",
                "normal,view depth",
            ],
        ] {
            let Ok(Command::Capture {
                params, view_modes, ..
            }) = parsed(args)
            else {
                panic!("captures");
            };
            let want = [json!("base_color"), json!("normal")];
            assert_eq!(view_modes[..2], want, "{args:?}");
            assert_eq!(view_modes[2], json!({"image": "view depth"}), "{args:?}");
            assert_eq!(params, json!({}));
        }
        let Ok(Command::Capture {
            params, view_modes, ..
        }) = parsed(&["capture", "--own", "--view-mode", "normal,roughness"])
        else {
            panic!("captures");
        };
        assert_eq!((params, view_modes.len()), (json!({"own": true}), 2));
        let file = std::env::temp_dir().join(format!("gg-viewpoints-{}.json", std::process::id()));
        let viewpoint = json!({"position": [0.0, 1.0, 2.0], "rotation": [0.0, 0.0, 0.0, 1.0],
            "projection": {"Perspective": {"fov": 1.0, "near": 0.1}}});
        fs::write(&file, json!([viewpoint, viewpoint]).to_string()).unwrap();
        let path = file.to_str().unwrap();
        let read = parsed(&["frames", "2", "--viewpoints", path, "frames"]);
        fs::write(&file, r#"[{"position": [0, 1, 2]}]"#).unwrap();
        let refused = parsed(&["frames", "2", "--viewpoints", path, "frames"]);
        fs::remove_file(&file).unwrap();
        let Ok(Command::Call { params, .. }) = read else {
            panic!("frames");
        };
        assert_eq!(params["viewpoints"], json!([viewpoint, viewpoint]));
        assert_eq!(
            refused.err().map(|error| error.code).as_deref(),
            Some(codes::GG_ARGS.as_str())
        );
        for (args, want_own) in [
            (&["pixel", "3", "4.5"][..], false),
            (&["pixel", "--own", "3", "4.5"], true),
        ] {
            let Ok(Command::Pixel { at, own, .. }) = parsed(args) else {
                panic!("a pixel");
            };
            assert_eq!((at, own), ([3.0, 4.5], want_own), "{args:?}");
        }
        let Ok(Command::Logs(_, asked)) = parsed(&["logs", "--level", "INFO"]) else {
            panic!("logs");
        };
        assert_eq!(
            (asked.level.as_str(), asked.follow, asked.last),
            ("info", false, MOST_LOG_LINES)
        );
        assert_eq!(asked.code, None);
        let Ok(Command::Logs(_, asked)) = parsed(&["logs", "--follow"]) else {
            panic!("logs");
        };
        assert_eq!((asked.level.as_str(), asked.follow), ("warn", true));
        let given = parsed(&["logs", "debug", "--code", "script.", "--last", "5"]);
        let Ok(Command::Logs(_, asked)) = given else {
            panic!("logs");
        };
        assert_eq!((asked.code.as_deref(), asked.last), (Some("script."), 5));
        let Ok(Command::Gates(default_gates)) = parsed(&["gates"]) else {
            panic!("gates");
        };
        assert_eq!(default_gates, gates::Gates::default());
        let Ok(Command::Gates(asked_gates)) = parsed(&["gates", "--tests", "--locked"]) else {
            panic!("gates");
        };
        assert_eq!(
            asked_gates,
            gates::Gates {
                mode: gates::Mode::Tests { quick: false },
                locked: true
            }
        );
        let Ok(Command::Gates(quick_gates)) = parsed(&["gates", "--tests", "--quick"]) else {
            panic!("gates");
        };
        assert_eq!(quick_gates.mode, gates::Mode::Tests { quick: true });
    }

    #[test]
    fn hardware_checks_open_a_window_only_when_asked() {
        for (args, windowed) in [
            (&["gates", "--hardware", "--locked"][..], false),
            (&["gates", "--locked", "--hardware", "--windowed"], true),
        ] {
            let Ok(Command::Gates(asked)) = parsed(args) else {
                panic!("{args:?}");
            };
            assert_eq!(asked.mode, gates::Mode::Hardware { windowed });
            assert!(asked.locked);
        }
    }

    #[test]
    fn bad_arguments_are_refused_with_a_code() {
        for args in [
            &["nonsense"][..],
            &["help", "nonsense"],
            &["help", "run", "check"],
            &["help", "run", "--pid", "7"],
            &["--pid", "7"],
            &["--pid"],
            &["--release", "status"],
            &["wait", "now"],
            &["wait", "--timeout", "0"],
            &["wait", "--follow"],
            &["rebuild", "now"],
            &["rebuild", "--timeout", "0"],
            &["rebuild", "--fresh=yes"],
            &["rebuild", "--discard=yes"],
            &["run"],
            &["run", "a", "b"],
            &["run", "a", "--snapshot", "often"],
            &["run", "a", "--peers", "3"],
            &["run", "a", "--peers", "0"],
            &["run", "a", "--hang", "soon"],
            // Zero waits would kill a check at its start and give up before any answer.
            &["check", "a", "--timeout", "0"],
            &["status", "--timeout", "0"],
            &["mcp", "--timeout=0"],
            &["run", "a", "--peers", "2", "--", "--host", "0.0.0.0:7700"],
            &[
                "run",
                "a",
                "--peers",
                "2",
                "--",
                "--code",
                "7KQ2-9XMB-4TZD-P0WH-3RNA",
            ],
            &["run", "a", "--peers", "2", "--", "--key", "a.key"],
            &[
                "run",
                "a",
                "--peers",
                "2",
                "--",
                "--relay-host-cert=host.pem",
            ],
            &[
                "run",
                "a",
                "--peers",
                "2",
                "--",
                "--relay-host-key",
                "host.key",
            ],
            &["run", "a", "--peers", "2", "--", "--record=run.recording"],
            &[
                "run",
                "a",
                "--peers",
                "2",
                "--",
                "--relay",
                "127.0.0.1:7800",
            ],
            &["run", "a", "--peers", "2", "--", "--relays=EU=tls://eu:1"],
            &["snapshot", "a", "b"],
            &["snapshot", "--own"],
            &["scene"],
            &["scene", "open"],
            &["scene", "close"],
            &["scene", "new", "a.ron"],
            &["scene", "save", "--discard"],
            &["scene", "save", "--replace"],
            &["scene", "save", "a.ron", "b.ron"],
            &["capture", "a", "b"],
            &["capture", "--own=yes"],
            &["capture", "--view-mode"],
            &["capture", "--view-mode", ""],
            &["capture", "--view-mode", "normal,"],
            // A PATH holds one PNG.
            &["capture", "--view-mode", "normal,roughness", "view.png"],
            &[
                "capture",
                "--view-mode",
                "normal",
                "--view-mode",
                "roughness",
                "view.png",
            ],
            &["frames", "3"],
            &["frames", "three", "frames"],
            &["frames", "-1", "frames"],
            &["frames", "3", "frames", "more"],
            &["frames", "3", "frames", "--rect", "1,2,3"],
            &["frames", "3", "frames", "--rect", "1,2,3,a"],
            &["frames", "3", "frames", "--view-mode", ""],
            &["frames", "3", "frames", "--viewpoints", "no such file.json"],
            &["viewport", "{not json"],
            &["viewport", "[]"],
            &["viewport", "{}", "{}"],
            &["overlays", "fps"],
            &["overlays", "--bar", "--no-bar"],
            &["overlays", "--on"],
            &["pick", "1"],
            &["pick", "1", "2", "3"],
            &["pick", "left", "2"],
            &["pick", "1", "NaN"],
            &["cast", "1"],
            &["cast", "1", "2", "3"],
            &["cast", "left", "2"],
            &["cast", "--from", "1", "2"],
            &["cast", "--from", "1", "--to", "2", "3"],
            &["cast", "1", "2", "--from", "1", "2", "--to", "3", "4"],
            &["world-to-screen"],
            &["world-to-screen", "1", "2"],
            &["world-to-screen", "1", "2", "z"],
            &["world-to-screen", "1", "2", "3", "4"],
            &["pixel"],
            &["pixel", "1"],
            &["pixel", "1", "2", "3"],
            &["pixel", "left", "2"],
            &["pixel", "1", "NaN"],
            // Pixels count from the view's top left, never negative.
            &["pixel", "-1", "2"],
            &["pixel", "1", "2", "--view-mode", "normal"],
            &["pixel", "1", "2", "--own=yes"],
            &["types", "--luau", "Sprite"],
            &["types", "--docs=no"],
            &["input"],
            &["input", "{not json"],
            &["input", r#"{"key":{"key":"KeyW","pressed":true}}"#],
            &["input", "[]", "[]"],
            &["input", "--hold", "long", "[]"],
            &["press"],
            &["press", "play", "quit"],
            &["press", "play", "--ticks", "soon"],
            &["status", "--frames", "2"],
            &["status", "extra"],
            &["step", "many"],
            &["step", "--observe", "Hero"],
            &["step", "--until-rising", "Motor.grounded"],
            &[
                "input",
                "[]",
                "--observe",
                "Hero",
                "--fields",
                "Motor.grounded",
            ],
            &["set", "Hero", "Motor.speed", "2", "--expect-authored", "1"],
            &["entities", "--take"],
            &["entities", "--roots", "--parent", "Hero"],
            &["entities", "--children", "some"],
            &["entity", "Hero", "--children", "-1"],
            &["edits", "--last", "few"],
            &["logs", "--last", "many"],
            &["capture", "--rect", "1,2,3"],
            &["capture", "--most-side", "0"],
            &["spectrogram"],
            &["spectrogram", "a.wav", "a.png", "b.png"],
            &["spectrogram", "a.wav", "--width", "0"],
            &["spectrogram", "a.wav", "--height", "tall"],
            &["spectrogram", "a.wav", "--seconds", "1"],
            &["spectrogram", "a.wav", "--hz", "low,high"],
            &["fit-sound", "a.wav"],
            &["fit-sound", "a.wav", "a.sound", "--tones", "many"],
            &["fit-sound", "a.wav", "a.sound", "--bands", "33"],
            &["refine-sound", "a.sound"],
            &["refine-sound", "a.sound", "a.wav", "--tries", "0"],
            &["refine-sound", "a.sound", "a.wav", "--tries", "100001"],
            // JSON with a typo isn't sent as a string.
            &["set", "Player", "Transform", "translation", "[0, 2 0]"],
            &["set", "Player", "Health", "1e"],
            &["set", "Player", "Flag", "true e"],
            &["assets", "x"],
            &["ui", "menu"],
            &["ui", "check"],
            &["ui", "check", "project.ron"],
            &["ui", "check", "ui/hud.ui", "--theme", "ui/hud.ui"],
            &["ui", "check", "ui/hud.ui", "--pid", "7"],
            &["ui", "--theme", "ui/night.theme"],
            &["cells", "0_0_0"],
            &["images", "bloom"],
            &["logs", "--level", "loud"],
            &["debug", "break"],
            &["debug", "break", "scripts/spin.luau", "0"],
            &["debug", "break", "scripts/spin.luau", "ten"],
            &["debug", "step"],
            &["debug", "continue", "now"],
            &["debug", "--wait", "soon"],
            &["call", "status", "{not json"],
            &["status", "--release=yes"],
            &["status", "--", "x"],
            &["check"],
            &["ship"],
            &["ship", "a", "b"],
            &["ship", "a", "--release"],
            &["ship", "a", "--notarize", "profile"],
            &["ship", "a", "--developer-id", "-"],
            &["ship", "a", "--developer-id", "1234"],
            &["ship", "a", "--", "--headless"],
            &["gates", "now"],
            &["gates", "--tests=yes"],
            &["gates", "--locked=yes"],
            &["gates", "--tests", "--hardware"],
            &["gates", "--windowed"],
            &["gates", "--tests", "--windowed"],
            &["gates", "--quick"],
            &["gates", "--hardware", "--quick"],
            &["new"],
            &["new", "2probe"],
            &["new", "-probe"],
            &["new", "aux"],
            &["new", "a", "b"],
            &["new", "probe", "--project", "elsewhere"],
            &["new", "probe", "--engine"],
            &["new", "probe", "--engine="],
            &["new", "probe", "--engine", "https://example.com/engine.git"],
        ] {
            let error = parsed(args).err().map(|error| error.code);
            assert_eq!(error.as_deref(), Some(codes::GG_ARGS.as_str()), "{args:?}");
        }
        // An unreadable manifest fails, but not as bad arguments.
        let error = parsed(&["status", "--project", "src"]).err();
        assert_eq!(
            error.map(|error| error.code).as_deref(),
            Some(gg_api::codes::PROJECT_READ.as_str())
        );
    }

    /// The method that the command of `args` calls.
    #[test]
    fn system_parses_with_its_last() {
        let Ok(Command::Call { method, params, .. }) = parsed(&["system", "--last", "2"]) else {
            panic!("a call");
        };
        assert_eq!((method.as_str(), params), ("system", json!({"last": 2})));
        let Ok(Command::Call { params, .. }) = parsed(&["system"]) else {
            panic!("a call");
        };
        assert_eq!(params, json!({"last": gg_api::system::RECENT_READINGS}));
    }

    fn method_called(args: &[&str]) -> String {
        match parsed(args) {
            Ok(Command::Call { method, .. }) => method,
            Ok(Command::Logs(..)) => "logs".to_owned(),
            Err(failure) => panic!("{args:?}: {}", failure.message),
            Ok(_) => panic!("{args:?} calls no method"),
        }
    }

    /// Each of the game's methods is a command's, or `no_command` says why it has none. So a method
    /// added to gg-api gets a command, or a reason here.
    #[test]
    fn each_method_is_a_commands_or_says_why_not() {
        let commands: [&[&str]; 30] = [
            &["step"],
            &["scene", "save"],
            &["capture"],
            &["frames", "2", "frames"],
            &["input", "[]"],
            &["press", "play"],
            &["viewport"],
            &["overlays"],
            &["pick", "1", "2"],
            &["cast"],
            &["world-to-screen", "Player"],
            &["spectrogram", "hit.wav"],
            &["fit-sound", "hit.wav", "hit.sound"],
            &["refine-sound", "hit.sound", "hit.wav"],
            &["entities"],
            &["entity", "Player"],
            &["get", "Player", "Transform"],
            &["explain", "Player", "Transform.translation.x"],
            &["types"],
            &["assets"],
            &["snapshot"],
            &["apply", "[]"],
            &["save-prefab", "Player"],
            &["undo"],
            &["redo"],
            &["edits"],
            &["logs"],
            &["system"],
            &["quit"],
            &["debug"],
        ];
        let no_command = [
            ("hello", "each call's connection says it"),
            ("prove", "each call's connection says it"),
            ("ping", "`sessions` and `wait` say whether a game answers"),
            (
                "view",
                "an editor's shared memory; `capture` is a command's",
            ),
            ("patch", "`gg run` patches a game, as `rebuild` asks"),
            ("note", "`gg run` notes what it does to a game"),
        ];
        let mut called: Vec<String> = commands.iter().map(|args| method_called(args)).collect();
        // Each command gg calls with no parameters calls the method of its name.
        for method in NO_PARAMETERS {
            assert_eq!(method_called(&[method]), method);
            called.push(method.to_owned());
        }
        for method in gg_api::METHODS {
            let commanded = called.iter().any(|called| called == method);
            let why = no_command.iter().find(|&&(named, _)| named == method);
            assert!(
                commanded != why.is_some(),
                "`{method}` is a command's method, or `no_command` says why it isn't, never both: \
                 {why:?}"
            );
        }
    }
}
