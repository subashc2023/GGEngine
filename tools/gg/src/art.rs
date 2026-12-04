//! `gg art`: workers, headless Blenders that run code sent to them, the Craft apps, pixel-art
//! passes, and looks (ARCHITECTURE.md's Art). The work is gg-art's; this module parses and shows
//! it, for the command and `gg mcp`'s `art` tool alike.

use std::{
    ffi::OsString,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::Stdio,
    thread,
    time::{Duration, Instant, SystemTime},
};

use gg_api::{Failure, Look, Project};
use gg_art::craft::{self, App, Roots, Session, Step};
use gg_art::lint;
use gg_art::pixel::{self, Passes};
use gg_art::recipe::{self, Frame, Place, Recipe, Stamp};
use gg_art::worker::{self, Record, Script, State};
use serde_json::{Map, Value, json};

use crate::{Parsed, bad, build, ship};

/// How long `gg art run` waits for a script, unless given `--timeout`.
const RUN_TIMEOUT_S: u64 = 3600;

/// How long a Craft app's session waits for each answer, unless given `--timeout`.
const CRAFT_TIMEOUT_S: u64 = 300;

/// What `gg art` does.
#[derive(Debug)]
pub enum Art {
    /// Starts `count` workers, tagged `tag`.
    Up { count: u32, tag: Option<String> },
    /// Lists the workers.
    Ls,
    /// Stops the workers on these ports, or every one.
    Down(Vec<u16>),
    /// Runs a script on the worker on `port`, else an idle one, else one started for it alone
    /// and stopped after, unless `keep`.
    Run {
        script: Script,
        args: Value,
        port: Option<u16>,
        timeout: Duration,
        keep: bool,
    },
    /// The look named `name`, or every look, of the project whose asset root is `assets`.
    Look {
        name: Option<String>,
        assets: Option<PathBuf>,
    },
    /// Draws models into sheets with the cooker of the project's engine.
    Bake(Baking),
    /// Lints models.
    Lint(Vec<PathBuf>),
    /// The states of recipes `names`, or of every one, of the project whose manifest is
    /// `manifest`.
    Status {
        names: Vec<String>,
        manifest: Option<PathBuf>,
    },
    /// Builds recipes `names`, or every one not fresh, of the project whose manifest is
    /// `manifest`; fresh ones and those whose outputs were edited too if `force`.
    Build {
        names: Vec<String>,
        force: bool,
        manifest: Option<PathBuf>,
        timeout: Duration,
    },
    /// Works in a headless session of a Craft app, confined to the project's folders, or to the
    /// current folder outside a project.
    Craft {
        app: App,
        crafting: Crafting,
        manifest: Option<PathBuf>,
        /// Where images it gives are saved, if not the state folder's `craft`.
        images: Option<PathBuf>,
        timeout: Duration,
    },
    /// Runs pixel-art passes over the sheets at `sheet`, a path without extension, and
    /// `pictures`.
    Pixel {
        passes: Passes,
        sheet: Option<PathBuf>,
        pictures: Vec<PathBuf>,
    },
}

/// What `gg art craft` does in its session.
#[derive(Debug, PartialEq)]
pub enum Crafting {
    /// Lists the app's tools.
    Tools,
    /// Lists its engine's commands, those whose names hold the filter if given.
    Commands(Option<String>),
    /// Runs steps, in one session. `{assets}` and `{art}` in them are filled in as it starts.
    Steps(Vec<Step>),
}

/// A bake: models drawn into sheets in a look.
#[derive(Debug, Clone, PartialEq)]
pub struct Baking {
    pub models: Vec<PathBuf>,
    /// The sheets' path without its extension.
    pub sheet: PathBuf,
    pub look: String,
    /// The side in metres of the tile cells are framed round, if not the models' origin.
    pub tile: Option<f32>,
    /// Rows each model faces, if not the look's.
    pub directions: Option<u32>,
    pub gutter: u32,
    pub columns: u32,
    /// Whether a shadow sheet is drawn, from the look's light.
    pub shadow: bool,
    /// The project's manifest, whose asset root has the look and whose engine has the cooker.
    pub manifest: Option<PathBuf>,
}

const USAGE: &str = "art up [N] [--tag NAME] | art ls | art down [PORT...] | art run [FILE.py] \
                     [--code CODE] [--args JSON] [--port P] [--timeout S] [--keep] | art look \
                     [NAME] | art bake MODEL... --sheet PATH --look NAME [--tile M] [--directions \
                     N] [--gutter PX] [--columns N] [--no-shadow] | art lint MODEL... | art \
                     status [RECIPE...] | art build [RECIPE...] [--force] [--timeout S] | art craft \
                     APP tools|commands [FILTER]|call TOOL [JSON]|run STEPS.json [--images DIR] \
                     [--timeout S] | art pixel [PICTURE...] [--sheet PATH] [--alpha N|none] \
                     [--colors N] [--outline #RRGGBB] [--normals N] [--inexact]";

/// Parses `gg art`'s arguments.
///
/// Fails with `gg.args` for arguments that aren't one of [`USAGE`]'s.
pub fn parse(parsed: &mut Parsed) -> Result<Art, Failure> {
    let given = parsed.positional(1, usize::MAX, USAGE)?;
    let (action, rest) = given.split_first().expect("one at least");
    let most = |count: usize| {
        if rest.len() > count {
            return Err(bad(format!("it's `gg {USAGE}`")));
        }
        Ok(())
    };
    let art = match action.as_str() {
        "up" => {
            most(1)?;
            let count = match rest.first() {
                Some(count) => count
                    .parse()
                    .ok()
                    .filter(|count| *count > 0)
                    .ok_or_else(|| {
                        bad(format!(
                            "`gg art up` takes a number of workers above 0, not `{count}`"
                        ))
                    })?,
                None => 1,
            };
            Art::Up {
                count,
                tag: parsed.value("--tag"),
            }
        }
        "ls" => {
            most(0)?;
            Art::Ls
        }
        "down" => {
            let ports = rest
                .iter()
                .map(|port| port_of(port))
                .collect::<Result<_, _>>()?;
            Art::Down(ports)
        }
        "run" => {
            most(1)?;
            let file = rest.first().map(PathBuf::from);
            let code = parsed.value("--code");
            let script = match (file, code) {
                (Some(file), None) => Script::File(file),
                (None, Some(code)) => Script::Code(code),
                _ => return Err(bad("`gg art run` takes a FILE or `--code`, one".to_owned())),
            };
            let args = match parsed.value("--args") {
                Some(text) => serde_json::from_str(&text)
                    .map_err(|error| bad(format!("`--args` takes a JSON object: {error}")))?,
                None => json!({}),
            };
            let port = parsed
                .value("--port")
                .map(|port| port_of(&port))
                .transpose()?;
            Art::Run {
                script,
                args: object(args)?,
                port,
                timeout: parsed.seconds("--timeout", RUN_TIMEOUT_S)?,
                keep: parsed.switch("--keep"),
            }
        }
        "look" => {
            most(1)?;
            Art::Look {
                name: rest.first().cloned(),
                assets: assets(parsed.scope()?.map(|scope| scope.manifest).as_deref())?,
            }
        }
        "bake" => {
            if rest.is_empty() {
                return Err(bad("`gg art bake` takes one or more models".to_owned()));
            }
            let needed = |value: Option<String>, flag: &str| {
                value.ok_or_else(|| bad(format!("`gg art bake` takes `{flag}`")))
            };
            let whole = |flag: &str, parsed: &mut Parsed| -> Result<Option<u32>, Failure> {
                (parsed.value(flag))
                    .map(|value| {
                        (value.parse())
                            .map_err(|_| bad(format!("`{flag}` is a whole number, not `{value}`")))
                    })
                    .transpose()
            };
            let tile = (parsed.value("--tile"))
                .map(|value| {
                    (value
                        .parse::<f32>()
                        .ok()
                        .filter(|side| side.is_finite() && *side > 0.0))
                    .ok_or_else(|| bad(format!("`--tile` is metres above 0, not `{value}`")))
                })
                .transpose()?;
            Art::Bake(Baking {
                models: rest.iter().map(PathBuf::from).collect(),
                sheet: PathBuf::from(needed(parsed.value("--sheet"), "--sheet")?),
                look: needed(parsed.value("--look"), "--look")?,
                tile,
                directions: whole("--directions", parsed)?,
                gutter: whole("--gutter", parsed)?.unwrap_or(0),
                columns: whole("--columns", parsed)?.unwrap_or(0),
                shadow: !parsed.switch("--no-shadow"),
                manifest: parsed.scope()?.map(|scope| scope.manifest),
            })
        }
        "lint" => {
            if rest.is_empty() {
                return Err(bad("`gg art lint` takes one or more models".to_owned()));
            }
            Art::Lint(rest.iter().map(PathBuf::from).collect())
        }
        "status" => Art::Status {
            names: rest.to_vec(),
            manifest: Some(project(parsed.scope()?)?),
        },
        "build" => Art::Build {
            names: rest.to_vec(),
            force: parsed.switch("--force"),
            timeout: parsed.seconds("--timeout", RUN_TIMEOUT_S)?,
            manifest: Some(project(parsed.scope()?)?),
        },
        "craft" => {
            let (name, rest) = rest
                .split_first()
                .ok_or_else(|| bad(format!("`gg art craft` takes an app: it's `gg {USAGE}`")))?;
            let app = App::named(name).map_err(|failure| bad(failure.message))?;
            let crafting = match rest {
                [what] if what == "tools" => Crafting::Tools,
                [what] if what == "commands" => Crafting::Commands(None),
                [what, filter] if what == "commands" => Crafting::Commands(Some(filter.clone())),
                [what, tool] if what == "call" => Crafting::Steps(vec![Step {
                    tool: tool.clone(),
                    args: json!({}),
                }]),
                [what, tool, args] if what == "call" => Crafting::Steps(vec![Step {
                    tool: tool.clone(),
                    args: object(serde_json::from_str(args).map_err(|error| {
                        bad(format!("a call's arguments are a JSON object: {error}"))
                    })?)?,
                }]),
                [what, file] if what == "run" => {
                    let text = std::fs::read_to_string(file)
                        .map_err(|error| bad(format!("can't read {file}: {error}")))?;
                    Crafting::Steps(craft::steps(&text, &[])?)
                }
                _ => {
                    return Err(bad(format!(
                        "`gg art craft {name}` takes `tools`, `commands [FILTER]`, `call TOOL \
                         [JSON]` or `run STEPS.json`"
                    )));
                }
            };
            Art::Craft {
                app,
                crafting,
                manifest: parsed.scope()?.map(|scope| scope.manifest),
                images: parsed.value("--images").map(PathBuf::from),
                timeout: parsed.seconds("--timeout", CRAFT_TIMEOUT_S)?,
            }
        }
        "pixel" => {
            let whole = |flag: &str, parsed: &mut Parsed| -> Result<Option<u32>, Failure> {
                (parsed.value(flag))
                    .map(|value| {
                        (value.parse())
                            .map_err(|_| bad(format!("`{flag}` is a whole number, not `{value}`")))
                    })
                    .transpose()
            };
            let alpha =
                match parsed.value("--alpha").as_deref() {
                    None => Some(128),
                    Some("none") => None,
                    Some(value) => Some(value.parse().map_err(|_| {
                        bad(format!("`--alpha` is 1 to 255 or `none`, not `{value}`"))
                    })?),
                };
            let passes = Passes {
                alpha,
                colors: whole("--colors", parsed)?,
                outline: parsed.value("--outline"),
                normals: whole("--normals", parsed)?,
                exact: !parsed.switch("--inexact"),
            };
            let sheet = parsed.value("--sheet").map(PathBuf::from);
            if sheet.is_none() && rest.is_empty() {
                return Err(bad(
                    "`gg art pixel` takes pictures, `--sheet`, or both".to_owned()
                ));
            }
            Art::Pixel {
                passes,
                sheet,
                pictures: rest.iter().map(PathBuf::from).collect(),
            }
        }
        other => {
            return Err(bad(format!(
                "there's no `gg art {other}`: it's `gg {USAGE}`"
            )));
        }
    };
    Ok(art)
}

/// `gg mcp`'s `art` tool's arguments as an [`Art`], with `manifest` the project `gg mcp` serves.
///
/// Fails with `gg.args` for arguments the tool doesn't take.
pub fn from_arguments(
    mut arguments: Map<String, Value>,
    manifest: Option<&Path>,
    timeout: Duration,
) -> Result<Art, Failure> {
    let mut take = |name: &str| arguments.remove(name).filter(|value| !value.is_null());
    let action = take("action").and_then(|value| value.as_str().map(str::to_owned));
    let port = |value: Option<Value>| -> Result<Option<u16>, Failure> {
        value
            .map(|value| {
                (value.as_u64().and_then(|port| u16::try_from(port).ok()))
                    .ok_or_else(|| bad(format!("a port is a whole number, not {value}")))
            })
            .transpose()
    };
    let art = match action.as_deref() {
        Some("up") => Art::Up {
            count: match take("count") {
                Some(count) => count
                    .as_u64()
                    .and_then(|count| u32::try_from(count).ok())
                    .filter(|count| *count > 0)
                    .ok_or_else(|| bad(format!("`count` is a number above 0, not {count}")))?,
                None => 1,
            },
            tag: take("tag").and_then(|tag| tag.as_str().map(str::to_owned)),
        },
        Some("ls") => Art::Ls,
        Some("down") => {
            let ports = match take("ports") {
                Some(Value::Array(ports)) => {
                    let ports = ports.into_iter().map(|value| port(Some(value)));
                    ports
                        .map(|port| port.map(|port| port.expect("given")))
                        .collect::<Result<_, _>>()?
                }
                Some(other) => return Err(bad(format!("`ports` is an array, not {other}"))),
                None => Vec::new(),
            };
            Art::Down(ports)
        }
        Some("run") => {
            let file = take("file").and_then(|file| file.as_str().map(PathBuf::from));
            let code = take("code").and_then(|code| code.as_str().map(str::to_owned));
            let script = match (file, code) {
                (Some(file), None) => Script::File(file),
                (None, Some(code)) => Script::Code(code),
                _ => return Err(bad("`run` takes a `file` or `code`, one".to_owned())),
            };
            let timeout = match take("timeout_s") {
                Some(seconds) => Duration::from_secs(
                    (seconds.as_u64().filter(|seconds| *seconds > 0)).ok_or_else(|| {
                        bad(format!(
                            "`timeout_s` is a number of seconds above 0, not {seconds}"
                        ))
                    })?,
                ),
                None => timeout,
            };
            Art::Run {
                script,
                args: object(take("args").unwrap_or_else(|| json!({})))?,
                port: port(take("port"))?,
                timeout,
                keep: take("keep").is_some_and(|keep| keep == json!(true)),
            }
        }
        Some("look") => Art::Look {
            name: take("name").and_then(|name| name.as_str().map(str::to_owned)),
            assets: assets(manifest)?,
        },
        Some("bake") => {
            let whole = |value: Option<Value>, name: &str| -> Result<Option<u32>, Failure> {
                (value)
                    .map(|value| {
                        (value.as_u64().and_then(|n| u32::try_from(n).ok()))
                            .ok_or_else(|| bad(format!("`{name}` is a whole number, not {value}")))
                    })
                    .transpose()
            };
            let text = |value: Option<Value>, name: &str| -> Result<String, Failure> {
                (value.and_then(|value| value.as_str().map(str::to_owned)))
                    .ok_or_else(|| bad(format!("`bake` takes `{name}`, a string")))
            };
            let tile = (take("tile"))
                .map(|value| {
                    (value
                        .as_f64()
                        .filter(|side| side.is_finite() && *side > 0.0))
                    .map(|side| side as f32)
                    .ok_or_else(|| bad(format!("`tile` is metres above 0, not {value}")))
                })
                .transpose()?;
            Art::Bake(Baking {
                models: paths(take("models"), "models")?,
                sheet: PathBuf::from(text(take("sheet"), "sheet")?),
                look: text(take("look"), "look")?,
                tile,
                directions: whole(take("directions"), "directions")?,
                gutter: whole(take("gutter"), "gutter")?.unwrap_or(0),
                columns: whole(take("columns"), "columns")?.unwrap_or(0),
                shadow: take("shadow") != Some(json!(false)),
                manifest: manifest.map(Path::to_path_buf),
            })
        }
        Some("lint") => Art::Lint(paths(take("models"), "models")?),
        Some("status") => Art::Status {
            names: names(take("recipes"))?,
            manifest: Some(project_of(manifest)?),
        },
        Some("build") => Art::Build {
            names: names(take("recipes"))?,
            force: take("force") == Some(json!(true)),
            timeout: match take("timeout_s") {
                Some(seconds) => Duration::from_secs(
                    (seconds.as_u64().filter(|seconds| *seconds > 0)).ok_or_else(|| {
                        bad(format!(
                            "`timeout_s` is a number of seconds above 0, not {seconds}"
                        ))
                    })?,
                ),
                None => Duration::from_secs(RUN_TIMEOUT_S),
            },
            manifest: Some(project_of(manifest)?),
        },
        Some("craft") => {
            let name = take("app").and_then(|name| name.as_str().map(str::to_owned));
            let name = name.ok_or_else(|| bad("`craft` takes `app`, a string".to_owned()))?;
            let app = App::named(&name).map_err(|failure| bad(failure.message))?;
            let crafting = match (take("steps"), take("list")) {
                (Some(steps), None) => Crafting::Steps(craft::steps(&steps.to_string(), &[])?),
                (None, Some(list)) if list == json!("tools") => Crafting::Tools,
                (None, Some(list)) if list == json!("commands") => Crafting::Commands(
                    take("filter").and_then(|filter| filter.as_str().map(str::to_owned)),
                ),
                _ => {
                    let message = "`craft` takes `steps`, or `list`: `tools` or `commands`, one";
                    return Err(bad(message.to_owned()));
                }
            };
            let timeout = match take("timeout_s") {
                Some(seconds) => Duration::from_secs(
                    (seconds.as_u64().filter(|seconds| *seconds > 0)).ok_or_else(|| {
                        bad(format!(
                            "`timeout_s` is a number of seconds above 0, not {seconds}"
                        ))
                    })?,
                ),
                None => Duration::from_secs(CRAFT_TIMEOUT_S),
            };
            Art::Craft {
                app,
                crafting,
                manifest: manifest.map(Path::to_path_buf),
                images: None,
                timeout,
            }
        }
        Some("pixel") => {
            let whole = |value: Option<Value>, name: &str| -> Result<Option<u32>, Failure> {
                (value)
                    .map(|value| {
                        (value.as_u64().and_then(|n| u32::try_from(n).ok()))
                            .ok_or_else(|| bad(format!("`{name}` is a whole number, not {value}")))
                    })
                    .transpose()
            };
            let alpha = match arguments.remove("alpha") {
                None => Some(128),
                Some(Value::Null) => None,
                Some(value) => Some(
                    (value.as_u64().and_then(|alpha| u8::try_from(alpha).ok()))
                        .ok_or_else(|| bad(format!("`alpha` is 1 to 255 or null, not {value}")))?,
                ),
            };
            let mut take = |name: &str| arguments.remove(name).filter(|value| !value.is_null());
            let passes = Passes {
                alpha,
                colors: whole(take("colors"), "colors")?,
                outline: take("outline").and_then(|outline| outline.as_str().map(str::to_owned)),
                normals: whole(take("normals"), "normals")?,
                exact: take("exact") != Some(json!(false)),
            };
            let sheet = take("sheet").and_then(|sheet| sheet.as_str().map(PathBuf::from));
            let pictures = match take("pictures") {
                Some(pictures) => paths(Some(pictures), "pictures")?,
                None => Vec::new(),
            };
            if sheet.is_none() && pictures.is_empty() {
                return Err(bad("`pixel` takes `pictures`, `sheet`, or both".to_owned()));
            }
            Art::Pixel {
                passes,
                sheet,
                pictures,
            }
        }
        _ => {
            let message = "`action` is one of `up`, `ls`, `down`, `run`, `look`, `bake`, `lint`, \
                           `status`, `build`, `craft` and `pixel`";
            return Err(bad(message.to_owned()));
        }
    };
    if let Some(name) = arguments.keys().next() {
        return Err(bad(format!(
            "the `art` tool's `{name}` isn't for this action"
        )));
    }
    Ok(art)
}

/// Does `art`, returning what to print.
///
/// Fails like gg-art's calls fail.
pub fn art(art: &Art) -> Result<Value, Failure> {
    match art {
        Art::Up { count, tag } => {
            let started = (0..*count)
                .map(|_| worker::start(tag.as_deref()).map(|record| record.shown()))
                .collect::<Result<Vec<_>, _>>()?;
            Ok(Value::Array(started))
        }
        Art::Ls => {
            let workers = worker::list()?.into_iter().map(|(record, state)| {
                let mut shown = record.shown();
                shown["state"] = json!(match state {
                    State::Idle => "idle",
                    State::Busy => "busy",
                });
                shown
            });
            Ok(Value::Array(workers.collect()))
        }
        Art::Down(ports) => {
            let workers = worker::list()?;
            let mut stopped = Vec::new();
            for port in ports {
                if !workers.iter().any(|(record, _)| record.port == *port) {
                    let message = format!("no worker on port {port}: `gg art ls` lists them");
                    return Err(Failure::new("art.no_worker", message));
                }
            }
            for (record, _) in &workers {
                if ports.is_empty() || ports.contains(&record.port) {
                    worker::stop(record)?;
                    stopped.push(record.port);
                }
            }
            Ok(json!({"stopped": stopped}))
        }
        Art::Run {
            script,
            args,
            port,
            timeout,
            keep,
        } => {
            let found = match worker::find(*port) {
                Ok(record) => Some(record),
                Err(failure) if failure.code == "art.no_worker" && port.is_none() => None,
                Err(failure) => return Err(failure),
            };
            let (record, started) = match found {
                Some(record) => (record, false),
                None => (worker::start(None)?, true),
            };
            let ran = worker::run(&record, script, args, Some(*timeout));
            if started && !keep {
                worker::stop(&record)?;
            }
            let mut ran = ran?;
            ran["port"] = json!(record.port);
            if started {
                ran["worker"] = json!(if *keep {
                    "started, kept"
                } else {
                    "started, stopped"
                });
            }
            Ok(ran)
        }
        Art::Look { name, assets } => {
            let root = assets.as_deref().unwrap_or(Path::new(""));
            match name {
                Some(name) => Ok(shown_look(name, &Look::find(root, name)?, root)),
                None => {
                    let mut names: Vec<String> = Look::BUILT_IN
                        .iter()
                        .map(|(name, _)| (*name).to_owned())
                        .collect();
                    let folder = root.join(Look::FOLDER);
                    for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
                        let path = entry.path();
                        if path.extension().is_some_and(|extension| extension == "ron")
                            && let Some(stem) = path.file_stem().and_then(|stem| stem.to_str())
                            && !names.iter().any(|name| name == stem)
                        {
                            names.push(stem.to_owned());
                        }
                    }
                    let looks = names.iter().map(|name| {
                        Look::find(root, name).map(|look| shown_look(name, &look, root))
                    });
                    Ok(Value::Array(looks.collect::<Result<_, _>>()?))
                }
            }
        }
        Art::Bake(baking) => {
            let dir = baking.manifest.as_deref().and_then(Path::parent);
            let assets = match dir {
                Some(dir) => Project::read(dir)?.assets_dir(dir),
                None => PathBuf::from("."),
            };
            bake(baking, &Cooker::of(dir)?, &assets)
        }
        Art::Lint(models) => {
            let linted = models.iter().map(|model| {
                let lint = lint::lint(model)?;
                Ok(json!({"model": model, "failed": lint.failed(), "lint": lint}))
            });
            Ok(Value::Array(linted.collect::<Result<_, Failure>>()?))
        }
        Art::Status { names, manifest } => {
            let place = place_of(manifest.as_deref())?;
            let names = if names.is_empty() {
                place.names()?
            } else {
                names.clone()
            };
            let states = names.iter().map(|name| {
                let mut shown = serde_json::to_value(recipe::status(&place, name)?)
                    .expect("a state serializes");
                shown["recipe"] = json!(name);
                Ok(shown)
            });
            Ok(Value::Array(states.collect::<Result<_, Failure>>()?))
        }
        Art::Build {
            names,
            force,
            manifest,
            timeout,
        } => build_all(&place_of(manifest.as_deref())?, names, *force, *timeout),
        Art::Craft {
            app,
            crafting,
            manifest,
            images,
            timeout,
        } => {
            let (roots, places) = craft_roots(manifest.as_deref())?;
            let images = match images {
                Some(images) => images.clone(),
                None => gg_art::state_dir()?.join("craft"),
            };
            let mut session = Session::start(*app, &roots, &images, *timeout)?;
            match crafting {
                Crafting::Tools => {
                    let tools = session.tools()?.into_iter().map(|tool| {
                        let description = tool["description"].as_str().unwrap_or("");
                        let first = description.lines().next().unwrap_or("");
                        json!({"name": tool["name"], "description": first})
                    });
                    Ok(Value::Array(tools.collect()))
                }
                Crafting::Commands(filter) => session.commands(filter.as_deref()),
                Crafting::Steps(steps) => {
                    let places: Vec<(&str, &Path)> = places
                        .iter()
                        .map(|(name, path)| (*name, path.as_path()))
                        .collect();
                    let steps =
                        craft::steps(&serde_json::to_string(steps).expect("JSON"), &places)?;
                    craft::run(&mut session, &steps).map(Value::Array)
                }
            }
        }
        Art::Pixel {
            passes,
            sheet,
            pictures,
        } => {
            let applied = pixel::apply(passes, sheet.as_deref(), pictures)?;
            Ok(serde_json::to_value(applied).expect("serializes"))
        }
    }
}

/// Craft steps' placeholders, such as `assets`, and the absolute paths they stand for.
type Places = Vec<(&'static str, PathBuf)>;

/// The folders a Craft app's session may read and write, and what `{assets}` and `{art}` in its
/// steps stand for: in the project whose manifest is `manifest`, it reads the recipes' folder and
/// the asset root and writes the asset root; outside one, the current folder.
///
/// # Errors
///
/// - As the manifest's read fails.
/// - `gg.args`: the current folder can't be told.
fn craft_roots(manifest: Option<&Path>) -> Result<(Roots, Places), Failure> {
    let absolute = |path: &Path| {
        std::path::absolute(path)
            .map_err(|error| bad(format!("can't tell where {} is: {error}", path.display())))
    };
    match manifest {
        Some(manifest) => {
            let place = Place::of(manifest.parent().unwrap_or(Path::new(".")))?;
            let (art, assets) = (absolute(&place.folder())?, absolute(&place.assets)?);
            let roots = Roots {
                read: vec![art.clone(), assets.clone()],
                write: assets.clone(),
            };
            Ok((roots, vec![("assets", assets), ("art", art)]))
        }
        None => {
            let here = absolute(Path::new("."))?;
            let roots = Roots {
                read: vec![here.clone()],
                write: here.clone(),
            };
            Ok((roots, vec![("assets", here.clone()), ("art", here)]))
        }
    }
}

/// How to run the cooker: cargo's arguments up to the cooker's own, and the folder to run cargo
/// in.
struct Cooker {
    args: Vec<OsString>,
    dir: PathBuf,
}

impl Cooker {
    /// The cooker of the engine the project in `dir` builds with, else of the engine checkout gg
    /// was built from.
    ///
    /// # Errors
    ///
    /// - As the project's manifest and cargo's metadata fail.
    /// - `art.no_cooker`: outside a project, gg's checkout has no `tools/cook`.
    fn of(dir: Option<&Path>) -> Result<Self, Failure> {
        if let Some(dir) = dir {
            let project = Project::read(dir)?;
            let package = build::package(&project.game, Some(dir))?;
            if let Some(engine) = &package.engine {
                return Ok(Self {
                    args: ship::cooker(engine, &package.root, &package.target),
                    dir: dir.to_path_buf(),
                });
            }
        }
        let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let engine = engine.canonicalize().unwrap_or(engine);
        if !engine.join("tools/cook/Cargo.toml").is_file() {
            let message = format!(
                "no project's engine to bake with, and no tools/cook in {}, the engine gg was \
                 built from: run gg in a project",
                engine.display()
            );
            return Err(Failure::new("art.no_cooker", message));
        }
        Ok(Self {
            args: ship::cooker(&engine, &engine, &engine.join("target")),
            dir: engine,
        })
    }
}

/// Bakes as `baking` says with `cooker`, looks from asset root `assets`. Returns the cooker's
/// line: the sheets written and their description.
///
/// # Errors
///
/// - `art.cook`: cargo can't run, or the cooker fails without saying why.
/// - As the cooker fails: `bake.*`, `look.*`, `cook.*`.
fn bake(baking: &Baking, cooker: &Cooker, assets: &Path) -> Result<Value, Failure> {
    let absolute = |path: &Path| {
        std::path::absolute(path)
            .map_err(|error| bad(format!("can't tell where {} is: {error}", path.display())))
    };
    let sheet = absolute(&baking.sheet)?;
    if let Some(folder) = sheet.parent() {
        std::fs::create_dir_all(folder).map_err(|error| {
            let message = format!("can't make {}: {error}", folder.display());
            Failure::new("art.cook", message)
        })?;
    }
    let mut command = build::cargo(Some(&cooker.dir));
    command.args(&cooker.args).arg("bake");
    for model in &baking.models {
        command.arg(absolute(model)?);
    }
    command.arg(sheet);
    command
        .arg("--look")
        .arg(&baking.look)
        .arg("--assets")
        .arg(absolute(assets)?);
    let numbers = [
        ("--tile", baking.tile.map(|side| side.to_string())),
        ("--directions", baking.directions.map(|n| n.to_string())),
        ("--gutter", Some(baking.gutter.to_string())),
        ("--columns", Some(baking.columns.to_string())),
        ("--light", (!baking.shadow).then(|| "none".to_owned())),
    ];
    for (flag, value) in numbers {
        if let Some(value) = value {
            command.arg(flag).arg(value);
        }
    }
    cooked(command)
}

/// Runs the cooker's `command`, echoing what cargo prints on stderr, and returns its line.
fn cooked(mut command: std::process::Command) -> Result<Value, Failure> {
    let failed = |message: String| Failure::new("art.cook", message);
    let mut child = (command.stdout(Stdio::piped()).stderr(Stdio::piped()))
        .spawn()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let stderr = child.stderr.take().expect("piped");
    // Cargo's lines go on to gg's stderr as they come; the cooker's error is kept.
    let echo = thread::spawn(move || {
        let mut error = None;
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            match serde_json::from_str::<Value>(&line) {
                Ok(value) if value.get("error").is_some() => error = Some(value["error"].clone()),
                _ => {
                    let _ = writeln!(std::io::stderr().lock(), "{line}");
                }
            }
        }
        error
    });
    let mut out = String::new();
    let read = child.stdout.take().expect("piped").read_to_string(&mut out);
    let status = child
        .wait()
        .map_err(|error| failed(format!("can't wait for cargo: {error}")))?;
    let error = echo.join().ok().flatten();
    if !status.success() {
        return Err(match error {
            Some(error) => Failure::new(
                error["code"].as_str().unwrap_or("art.cook"),
                error["message"].as_str().unwrap_or("the cooker failed"),
            ),
            None => failed("the cooker failed, as cargo said above".to_owned()),
        });
    }
    read.map_err(|error| failed(format!("can't read the cooker's output: {error}")))?;
    (out.lines().last())
        .and_then(|line| serde_json::from_str(line).ok())
        .ok_or_else(|| failed(format!("the cooker printed no line of JSON: {out:?}")))
}

/// A worker for a build, found or started as first needed, and stopped after if started.
#[derive(Default)]
struct Worker {
    record: Option<Record>,
    started: bool,
}

impl Worker {
    fn get(&mut self) -> Result<&Record, Failure> {
        if self.record.is_none() {
            let found = match worker::find(None) {
                Ok(record) => Some(record),
                Err(failure) if failure.code == "art.no_worker" || failure.code == "art.busy" => {
                    None
                }
                Err(failure) => return Err(failure),
            };
            self.started = found.is_none();
            self.record = Some(match found {
                Some(record) => record,
                None => worker::start(Some("build"))?,
            });
        }
        Ok(self.record.as_ref().expect("found or started"))
    }

    fn done(self) -> Result<(), Failure> {
        match self.record {
            Some(record) if self.started => worker::stop(&record),
            _ => Ok(()),
        }
    }
}

/// Builds recipes `names` of `place`, or every one that isn't fresh, stopping at the first that
/// fails. Returns what each did.
///
/// # Errors
///
/// - As [`build_one`] fails, and as the worker it started fails to stop.
fn build_all(
    place: &Place,
    names: &[String],
    force: bool,
    timeout: Duration,
) -> Result<Value, Failure> {
    let names = if names.is_empty() {
        place.names()?
    } else {
        names.to_vec()
    };
    let mut worker = Worker::default();
    let mut cooker = None;
    let mut built = Vec::new();
    let mut result = Ok(());
    for name in &names {
        match build_one(place, name, force, &mut worker, &mut cooker, timeout) {
            Ok(done) => built.push(done),
            Err(failure) => {
                result = Err(failure);
                break;
            }
        }
    }
    worker.done()?;
    result.map(|()| Value::Array(built))
}

/// Builds recipe `name` of `place`, unless it's fresh, or its outputs were edited, and not
/// `force`d. Runs its script on `worker`, waiting `timeout`, and bakes with `cooker`, found as
/// first needed.
///
/// # Errors
///
/// - `art.edited`: its outputs changed since it built them, and it isn't forced.
/// - `art.unwritten`: its script or steps didn't write a file they list.
/// - `art.lint`: a model its script wrote has errors the lint finds.
/// - As reading it, its script's run, the bake, the steps, the passes and its stamp's write fail.
fn build_one(
    place: &Place,
    name: &str,
    force: bool,
    worker: &mut Worker,
    cooker: &mut Option<Cooker>,
    timeout: Duration,
) -> Result<Value, Failure> {
    let start = Instant::now();
    let recipe = Recipe::read(&place.recipe(name))?;
    match recipe::status(place, name)? {
        recipe::State::Fresh if !force => return Ok(json!({"recipe": name, "state": "fresh"})),
        recipe::State::Edited { outputs } if !force => {
            let message = format!(
                "{name}'s outputs {} changed since it built them: `--force` overwrites them",
                outputs.join(", ")
            );
            return Err(Failure::new("art.edited", message));
        }
        _ => {}
    }
    let inputs = Stamp::hashes(place, &place.inputs(name, &recipe))?;
    let (mut outputs, mut warnings) = (Vec::new(), Vec::new());
    if let Some(blender) = &recipe.blender {
        let writes: Vec<PathBuf> = blender
            .writes
            .iter()
            .map(|path| place.asset(path))
            .collect();
        for folder in writes.iter().filter_map(|path| path.parent()) {
            std::fs::create_dir_all(folder).map_err(|error| {
                let message = format!("can't make {}: {error}", folder.display());
                Failure::new("recipe.write", message)
            })?;
        }
        let mut args = blender.args.clone();
        args["writes"] = json!(writes);
        args["assets"] = json!(place.assets);
        let script = Script::File(place.folder().join(&blender.script));
        worker::run(worker.get()?, &script, &args, Some(timeout)).map_err(|failure| {
            Failure::new(
                failure.code,
                format!("{name}'s script: {}", failure.message),
            )
        })?;
        for path in &writes {
            if !path.is_file() {
                let message = format!(
                    "{name}'s script didn't write {}, which it lists",
                    path.display()
                );
                return Err(Failure::new("art.unwritten", message));
            }
            let model = (path.extension().and_then(|extension| extension.to_str()))
                .is_some_and(|extension| matches!(extension, "glb" | "gltf"));
            if model {
                let linted = lint::lint(path)?;
                let shown: Vec<String> = (linted.findings.iter())
                    .map(|finding| format!("{}: {}", finding.code, finding.message))
                    .collect();
                if linted.failed() {
                    let message = format!("{} has errors: {}", path.display(), shown.join("; "));
                    return Err(Failure::new("art.lint", message));
                }
                warnings.extend(linted.findings.into_iter().map(|finding| {
                    json!({"model": place.shown(path), "code": finding.code, "message": finding.message})
                }));
            }
            outputs.push(place.shown(path));
        }
    }
    if let Some(stage) = &recipe.bake {
        let baking = Baking {
            models: stage
                .models
                .iter()
                .map(|model| place.asset(model))
                .collect(),
            sheet: place.asset(&stage.sheet),
            look: stage.look.clone(),
            tile: match stage.frame {
                Frame::Pivot => None,
                Frame::Tile(side) => Some(side),
            },
            directions: stage.directions,
            gutter: stage.gutter,
            columns: stage.columns,
            shadow: stage.shadow,
            manifest: None,
        };
        let cooker = match cooker {
            Some(cooker) => cooker,
            None => cooker.insert(Cooker::of(Some(&place.project))?),
        };
        let line = bake(&baking, cooker, &place.assets)?;
        for sheet in line["sheets"].as_array().into_iter().flatten() {
            if let Some(sheet) = sheet.as_str() {
                outputs.push(place.shown(Path::new(sheet)));
            }
        }
    }
    if let Some(stage) = &recipe.craft {
        let writes: Vec<PathBuf> = stage.writes.iter().map(|path| place.asset(path)).collect();
        for path in &writes {
            if let Some(folder) = path.parent() {
                std::fs::create_dir_all(folder).map_err(|error| {
                    let message = format!("can't make {}: {error}", folder.display());
                    Failure::new("recipe.write", message)
                })?;
            }
            // The apps refuse or ask before replacing a file.
            let _ = std::fs::remove_file(path);
        }
        let app = App::named(&stage.app)?;
        let (roots, places) = craft_roots(Some(&place.project.join(Project::FILE)))?;
        let places: Vec<(&str, &Path)> = places
            .iter()
            .map(|(name, path)| (*name, path.as_path()))
            .collect();
        let file = place.folder().join(&stage.steps);
        let text = std::fs::read_to_string(&file).map_err(|error| {
            let message = format!("can't read {}: {error}", file.display());
            Failure::new("recipe.read", message)
        })?;
        let steps = craft::steps(&text, &places).map_err(|failure| {
            Failure::new(failure.code, format!("{name}'s steps: {}", failure.message))
        })?;
        let images = gg_art::state_dir()?.join("craft").join(name);
        let mut session =
            Session::start(app, &roots, &images, Duration::from_secs(CRAFT_TIMEOUT_S))?;
        craft::run(&mut session, &steps).map_err(|failure| {
            Failure::new(failure.code, format!("{name}'s steps: {}", failure.message))
        })?;
        drop(session);
        for path in &writes {
            if !path.is_file() {
                let message = format!(
                    "{name}'s steps didn't write {}, which they list",
                    path.display()
                );
                return Err(Failure::new("art.unwritten", message));
            }
            outputs.push(place.shown(path));
        }
    }
    let mut palette = None;
    if let Some(stage) = &recipe.pixel {
        let sheet = recipe.bake.as_ref().map(|bake| place.asset(&bake.sheet));
        let pictures: Vec<PathBuf> = stage
            .pictures
            .iter()
            .map(|path| place.asset(path))
            .collect();
        let applied = pixel::apply(&stage.passes(), sheet.as_deref(), &pictures)?;
        for path in &applied.written {
            let shown = place.shown(path);
            if !outputs.contains(&shown) {
                outputs.push(shown);
            }
        }
        palette = Some(applied.palette);
    }
    let stamp = Stamp {
        inputs,
        outputs: Stamp::hashes(place, &outputs)?,
    };
    stamp.write(place, name)?;
    let mut built = json!({
        "recipe": name,
        "state": "built",
        "outputs": outputs,
        "lint": warnings,
        "ms": crate::run::millis(start.elapsed()),
    });
    if let Some(palette) = palette.filter(|palette| !palette.is_empty()) {
        built["palette"] = json!(palette);
    }
    Ok(built)
}

/// Watches the recipes of the project in `dir` on a thread of its own, for `gg run`: when a
/// recipe or a file it reads changes and has been quiet for 300 ms, it builds that recipe,
/// printing `art_built` or `art_failed`.
pub fn watch(dir: PathBuf) {
    thread::spawn(move || {
        let Ok(place) = Place::of(&dir) else {
            return;
        };
        let mut seen = watched(&place);
        let mut pending: Vec<String> = Vec::new();
        let mut since = Instant::now();
        loop {
            thread::sleep(Duration::from_millis(250));
            let now = watched(&place);
            if now != seen {
                for (name, files) in &now {
                    let was = seen.iter().find(|(seen, _)| seen == name);
                    if was.is_none_or(|(_, was)| was != files) && !pending.contains(name) {
                        pending.push(name.clone());
                    }
                }
                (seen, since) = (now, Instant::now());
                continue;
            }
            if pending.is_empty() || since.elapsed() < Duration::from_millis(300) {
                continue;
            }
            for name in std::mem::take(&mut pending) {
                let names = [name.clone()];
                match build_all(&place, &names, false, Duration::from_secs(RUN_TIMEOUT_S)) {
                    Ok(built) => {
                        let built = &built[0];
                        if built["state"] == "built" {
                            crate::run::event(&json!({"event": "art_built", "recipe": name,
                                "outputs": built["outputs"], "ms": built["ms"]}));
                        }
                    }
                    Err(failure) => {
                        let error = json!({"code": failure.code, "message": failure.message});
                        crate::run::event(
                            &json!({"event": "art_failed", "recipe": name, "error": error}),
                        );
                    }
                }
            }
            seen = watched(&place);
        }
    });
}

/// Each recipe of `place`, and when each file it reads was last written and its length.
type Watched = Vec<(String, Vec<(String, Option<(SystemTime, u64)>)>)>;

fn watched(place: &Place) -> Watched {
    let stamp = |path: &Path| {
        let meta = std::fs::metadata(path).ok()?;
        Some((meta.modified().ok()?, meta.len()))
    };
    let names = place.names().unwrap_or_default();
    names
        .into_iter()
        .map(|name| {
            let files = match Recipe::read(&place.recipe(&name)) {
                Ok(recipe) => place.inputs(&name, &recipe),
                Err(_) => vec![format!("{}/{name}.{}", recipe::FOLDER, recipe::EXTENSION)],
            };
            let stamps = files.into_iter().map(|file| {
                let at = stamp(&place.project.join(&file));
                (file, at)
            });
            (name, stamps.collect())
        })
        .collect()
}

/// The manifest of the project `scope` names, which recipes need.
///
/// Fails with `gg.project` outside a project.
fn project(scope: Option<crate::Scope>) -> Result<PathBuf, Failure> {
    project_of(scope.as_ref().map(|scope| scope.manifest.as_path()))
}

fn project_of(manifest: Option<&Path>) -> Result<PathBuf, Failure> {
    manifest.map(Path::to_path_buf).ok_or_else(|| {
        let message = "recipes are a project's: run gg in one, or name it with `--project`";
        Failure::new("gg.project", message)
    })
}

fn place_of(manifest: Option<&Path>) -> Result<Place, Failure> {
    let manifest = project_of(manifest)?;
    Place::of(manifest.parent().unwrap_or(Path::new(".")))
}

/// A list of paths in an MCP tool's arguments.
fn paths(value: Option<Value>, name: &str) -> Result<Vec<PathBuf>, Failure> {
    let list = names(value)?;
    if list.is_empty() {
        return Err(bad(format!("`{name}` is a list of one or more paths")));
    }
    Ok(list.into_iter().map(PathBuf::from).collect())
}

/// A list of strings in an MCP tool's arguments; none if absent.
fn names(value: Option<Value>) -> Result<Vec<String>, Failure> {
    match value {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .into_iter()
            .map(|item| match item {
                Value::String(text) => Ok(text),
                other => Err(bad(format!("a list of strings holds {other}"))),
            })
            .collect(),
        Some(other) => Err(bad(format!("a list of strings, not {other}"))),
    }
}

/// A look as `gg art look` shows it: its fields, where it's from, and its camera's numbers.
fn shown_look(name: &str, look: &Look, root: &Path) -> Value {
    let file = root.join(Look::FOLDER).join(format!("{name}.ron"));
    let from = if file.is_file() {
        json!(file)
    } else {
        json!("built in")
    };
    json!({
        "name": name,
        "from": from,
        "look": look,
        "rotation": look.rotation(),
        "y_scale": look.y_scale(),
        // Where a metre along each world axis lands on screen, in pixels.
        "metre": {
            "x": look.screen([1.0, 0.0, 0.0]),
            "y": look.screen([0.0, 1.0, 0.0]),
            "z": look.screen([0.0, 0.0, 1.0]),
        },
    })
}

/// The asset root of the project whose manifest is `manifest`.
fn assets(manifest: Option<&Path>) -> Result<Option<PathBuf>, Failure> {
    let Some(dir) = manifest.and_then(Path::parent) else {
        return Ok(None);
    };
    let project = Project::read(dir)?;
    Ok(Some(dir.join(project.assets)))
}

fn port_of(text: &str) -> Result<u16, Failure> {
    text.parse()
        .map_err(|_| bad(format!("a port is a whole number, not `{text}`")))
}

fn object(value: Value) -> Result<Value, Failure> {
    if !value.is_object() {
        return Err(bad(format!(
            "a script's args are a JSON object, not {value}"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parsed(args: &[&str]) -> Result<Art, Failure> {
        let args: Vec<String> = args.iter().map(|arg| (*arg).to_owned()).collect();
        let mut parsed = Parsed::new(&args)?;
        let art = parse(&mut parsed)?;
        parsed.finish("art")?;
        Ok(art)
    }

    #[test]
    fn runs_take_a_file_or_code() {
        let Art::Run { script, args, .. } =
            parsed(&["run", "make.py", "--args", r#"{"seed":3}"#]).expect("parsed")
        else {
            panic!("a run");
        };
        assert!(matches!(script, Script::File(path) if path == Path::new("make.py")));
        assert_eq!(args, json!({"seed": 3}));
        assert!(matches!(
            parsed(&["run", "--code", "result = 1"]),
            Ok(Art::Run {
                script: Script::Code(_),
                ..
            })
        ));
        for wrong in [
            &["run"][..],
            &["run", "a.py", "--code", "x"],
            &["run", "a.py", "--args", "[1]"],
        ] {
            assert_eq!(
                parsed(wrong).expect_err("refused").code,
                "gg.args",
                "{wrong:?}"
            );
        }
    }

    #[test]
    fn ups_and_downs_take_numbers() {
        assert!(matches!(
            parsed(&["up", "2", "--tag", "trees"]),
            Ok(Art::Up { count: 2, .. })
        ));
        assert!(
            matches!(parsed(&["down", "5000", "5001"]), Ok(Art::Down(ports)) if ports == [5000, 5001])
        );
        assert_eq!(parsed(&["up", "0"]).expect_err("refused").code, "gg.args");
        assert_eq!(parsed(&["nope"]).expect_err("refused").code, "gg.args");
        assert_eq!(parsed(&[]).expect_err("refused").code, "gg.args");
    }

    #[test]
    fn the_tool_takes_the_commands_arguments() {
        let arguments = |value: Value| value.as_object().expect("an object").clone();
        let run = from_arguments(
            arguments(json!({"action": "run", "code": "result = 2", "timeout_s": 5})),
            None,
            Duration::from_secs(50),
        );
        assert!(matches!(run, Ok(Art::Run { timeout, .. }) if timeout == Duration::from_secs(5)));
        let down = from_arguments(
            arguments(json!({"action": "down", "ports": [7]})),
            None,
            Duration::ZERO,
        );
        assert!(matches!(down, Ok(Art::Down(ports)) if ports == [7]));
        let stray = from_arguments(
            arguments(json!({"action": "ls", "code": "x"})),
            None,
            Duration::ZERO,
        );
        assert_eq!(stray.expect_err("refused").code, "gg.args");
    }

    #[test]
    fn crafts_and_passes_take_their_arguments() {
        let craft = parsed(&["craft", "photocraft", "call", "doc_new", "{\"width\": 8}"]);
        let Ok(Art::Craft { app, crafting, .. }) = craft else {
            panic!("a craft: {craft:?}");
        };
        assert_eq!(app.name, "photocraft");
        let step = Step {
            tool: "doc_new".to_owned(),
            args: json!({"width": 8}),
        };
        assert_eq!(crafting, Crafting::Steps(vec![step]));
        let commands = parsed(&["craft", "anicraft", "commands", "draw"]);
        assert!(matches!(
            commands,
            Ok(Art::Craft { crafting: Crafting::Commands(Some(filter)), .. }) if filter == "draw"
        ));
        assert_eq!(
            parsed(&["craft", "krita", "tools"])
                .expect_err("no app")
                .code,
            "gg.args"
        );
        let pixel = parsed(&["pixel", "a.png", "--colors", "16", "--alpha", "none"]);
        let Ok(Art::Pixel {
            passes,
            sheet,
            pictures,
        }) = pixel
        else {
            panic!("passes: {pixel:?}");
        };
        assert_eq!(
            (passes.alpha, passes.colors, passes.exact),
            (None, Some(16), true)
        );
        assert_eq!((sheet, pictures), (None, vec![PathBuf::from("a.png")]));
        assert_eq!(parsed(&["pixel"]).expect_err("nothing").code, "gg.args");

        let arguments = |value: Value| value.as_object().expect("an object").clone();
        let listed = from_arguments(
            arguments(json!({"action": "craft", "app": "vectorcraft", "list": "tools"})),
            None,
            Duration::ZERO,
        );
        assert!(matches!(
            listed,
            Ok(Art::Craft {
                crafting: Crafting::Tools,
                ..
            })
        ));
        let steps = json!([{"tool": "export", "args": {"path": "{assets}/a.png"}}]);
        let stepped = from_arguments(
            arguments(json!({"action": "craft", "app": "vectorcraft", "steps": steps})),
            None,
            Duration::ZERO,
        );
        assert!(
            matches!(stepped, Ok(Art::Craft { crafting: Crafting::Steps(steps), .. }) if steps.len() == 1)
        );
        let passes = from_arguments(
            arguments(json!({"action": "pixel", "sheet": "s/rock", "alpha": null, "normals": 6})),
            None,
            Duration::ZERO,
        );
        assert!(matches!(
            passes,
            Ok(Art::Pixel {
                passes: Passes {
                    alpha: None,
                    normals: Some(6),
                    ..
                },
                ..
            })
        ));
    }

    /// A recipe's Craft steps draw a soft disc in PhotoCraft, and its pixel stage leaves it hard,
    /// in 4 colors and an outline, kept exact; then it's fresh. Skipped without PhotoCraft.
    #[test]
    fn a_recipe_crafts_a_picture_and_makes_it_pixel_art() {
        if let Err(failure) = App::named("photocraft").and_then(|app| app.find()) {
            println!("skipped: {}", failure.message);
            return;
        }
        let dir = std::env::temp_dir().join(format!("gg-art-craft-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art")).expect("a project");
        let project = "(\n    game: \"fixture\",\n    assets: \".\",\n    scenes: [\n        \
                       \"scenes\",\n    ],\n    start: \"scenes/main.ron\",\n)\n";
        std::fs::write(dir.join("project.ron"), project).expect("a manifest");
        let steps = json!([
            {"tool": "doc_new", "args": {"width": 24, "height": 24, "background": "transparent"}},
            {"tool": "command_run", "args": {"id": "shape.create", "params": {
                "kind": "ellipse", "rect": [3, 3, 18, 18], "fill": "#f2c14e"}}},
            {"tool": "command_run", "args": {"id": "shape.create", "params": {
                "kind": "ellipse", "rect": [8, 6, 8, 8], "fill": "#e85d4a"}}},
            {"tool": "doc_export", "args": {"path": "{assets}/icons/disc.png"}},
        ]);
        std::fs::write(dir.join("art/disc.json"), steps.to_string()).expect("steps");
        let recipe = r##"(
            craft: Some((app: "photocraft", steps: "disc.json", writes: ["icons/disc.png"])),
            pixel: Some((pictures: ["icons/disc.png"], colors: Some(4), outline: Some("#16111a"))),
        )"##;
        std::fs::write(dir.join("art/disc.art"), recipe).expect("a recipe");
        let place = Place::of(&dir).expect("a place");
        let built = build_all(&place, &[], false, Duration::from_secs(60))
            .unwrap_or_else(|failure| panic!("{}: {}", failure.code, failure.message));
        assert_eq!(built[0]["state"], "built", "{built}");
        assert_eq!(
            built[0]["outputs"],
            json!(["icons/disc.png", "icons/disc.png.meta"])
        );
        assert_eq!(built[0]["palette"].as_array().map(Vec::len), Some(4));
        let picture = pixel::Picture::read(&dir.join("icons/disc.png")).expect("reads");
        let mut colors: Vec<&[u8]> = picture
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|texel| texel[3] > 0)
            .map(|texel| &texel[..3])
            .collect();
        assert!(
            picture
                .pixels
                .as_chunks::<4>()
                .0
                .iter()
                .all(|texel| matches!(texel[3], 0 | 255))
        );
        colors.sort_unstable();
        colors.dedup();
        assert!(colors.len() <= 5, "4 colors and the outline: {colors:?}");
        assert!(colors.contains(&&[0x16, 0x11, 0x1a][..]), "the outline");
        let meta = gg_api::asset::Meta::read(&dir.join("icons/disc.png.meta")).expect("an ID file");
        assert!(meta.exact);
        assert_eq!(recipe::status(&place, "disc"), Ok(recipe::State::Fresh));
        let again = build_all(&place, &[], false, Duration::from_secs(60)).expect("built");
        assert_eq!(again[0]["state"], "fresh");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn every_look_is_shown_with_its_numbers() {
        let shown = art(&Art::Look {
            name: None,
            assets: None,
        })
        .expect("shown");
        let names: Vec<_> = shown
            .as_array()
            .expect("looks")
            .iter()
            .map(|look| look["name"].clone())
            .collect();
        assert_eq!(names, [json!("iso"), json!("oblique")]);
        let z = &shown[1]["metre"]["z"];
        let z = [z[0].as_f64().expect("x"), z[1].as_f64().expect("y")];
        assert!(
            z[0].abs() < 1e-4 && (z[1] + 64.0).abs() < 1e-3,
            "a metre up is 64 pixels: {z:?}"
        );
    }
}
