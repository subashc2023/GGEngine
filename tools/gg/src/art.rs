//! `gg art`: workers, headless Blenders that run code sent to them, the Craft apps, pixel-art
//! passes, and looks (ARCHITECTURE.md's Art). The work is gg-art's; this module parses and shows
//! it, for the command and `gg mcp`'s `art` tool alike.
//!
//! The tool's arguments are defined once, here: [`properties`] lists them, [`from_arguments`]
//! reads them, and [`parse`] makes the command's arguments into them.

mod staging;

use std::{
    cell::Cell,
    collections::BTreeMap,
    ffi::OsString,
    io::{BufRead as _, BufReader, Read as _, Write as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Condvar, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use gg_api::{Failure, Look, Project};
use gg_art::craft::{self, App, Roots, Session, Step};
use gg_art::draw::Drawing;
use gg_art::lint;
use gg_art::pixel::{self, Passes};
use gg_art::recipe::{self, Frame, Place, Recipe};
use gg_art::view::{self, Joins, Viewing};
use gg_art::worker::{self, Record, Script, State};
use serde_json::{Map, Value, json};

use crate::codes;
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
    /// The states of the named recipes, or all of them. With `check`, each must be fresh.
    Status {
        names: Vec<String>,
        check: bool,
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
    /// Draws pixel art from text into sheets, then shows and checks them.
    Draw {
        drawings: Vec<PathBuf>,
        /// Where one drawing's sheet goes, without an extension, if not the state folder.
        sheet: Option<PathBuf>,
        /// How they're shown. Its pictures are the sheets drawn.
        viewing: Viewing,
        /// The project's manifest, whose asset root has the looks.
        manifest: Option<PathBuf>,
    },
    /// Shows art as a player sees it, and measures it.
    View(Viewing),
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
    /// The metres after which a backdrop's layer repeats across, if they are one.
    pub strip: Option<f32>,
    /// Rows each model faces, if not the look's.
    pub directions: Option<u32>,
    /// Degrees counterclockwise from +X that row 0 faces, if not the look's.
    pub front: Option<f32>,
    /// Frames a second drawn of clips, if not the cooker's.
    pub rate: Option<f32>,
    pub gutter: u32,
    pub columns: u32,
    /// Whether a shadow sheet is drawn, from the look's light.
    pub shadow: bool,
    /// How many times the look's pixels a metre it's drawn at. More than 1 leaves out the ink.
    pub fine: u32,
    /// The project's manifest, whose asset root has the look and whose engine has the cooker.
    pub manifest: Option<PathBuf>,
}

const USAGE: &str = "art up [N] [--tag NAME] | art ls | art down [PORT...] | art run [FILE.py] \
                     [--code CODE] [--args JSON] [--port P] [--timeout S] [--keep] | art look \
                     [NAME] | art bake MODEL... --sheet PATH --look NAME [--tile M | --strip M] [--directions \
                     N] [--front DEGREES] [--rate N] [--gutter PX] [--columns N] [--no-shadow] [--fine N] | art lint MODEL... | art \
                     status [RECIPE...] [--check] | art build [RECIPE...] [--force] [--timeout S] \
                     | art craft APP tools|commands [FILTER]|call TOOL [JSON]|run STEPS.json [--images DIR] \
                     [--timeout S] | art draw FILE.px... [--sheet PATH] [--over PNG] [--scale X] \
                     [--joins dual|sides] [--out PNG] | art view \
                     PICTURE... [--over PNG] [--scale X] [--joins dual|sides] [--out PNG] | art pixel \
                     [PICTURE...] [--sheet PATH] [--alpha N|none] \
                     [--colors N] [--outline #RRGGBB] [--normals N] [--inexact]";

/// How a `gg art` option's value becomes the `art` tool's argument.
#[derive(Clone, Copy)]
enum Given {
    Text,
    /// A number, or else the text, which [`from_arguments`] refuses as a number.
    Number,
    /// As `Number`, or `none` for null.
    NumberOrNone,
    Json,
    /// A switch, which gives this.
    Switch(bool),
}

/// Each action's options: the action, the flag, and the `art` tool's argument it gives.
const OPTIONS: [(&str, &str, &str, Given); 36] = [
    ("up", "--tag", "tag", Given::Text),
    ("run", "--code", "code", Given::Text),
    ("run", "--args", "args", Given::Json),
    ("run", "--port", "port", Given::Number),
    ("run", "--timeout", "timeout_s", Given::Number),
    ("run", "--keep", "keep", Given::Switch(true)),
    ("bake", "--sheet", "sheet", Given::Text),
    ("bake", "--look", "look", Given::Text),
    ("bake", "--tile", "tile", Given::Number),
    ("bake", "--strip", "strip", Given::Number),
    ("bake", "--directions", "directions", Given::Number),
    ("bake", "--front", "front", Given::Number),
    ("bake", "--rate", "rate", Given::Number),
    ("bake", "--gutter", "gutter", Given::Number),
    ("bake", "--columns", "columns", Given::Number),
    ("bake", "--no-shadow", "shadow", Given::Switch(false)),
    ("bake", "--fine", "fine", Given::Number),
    ("status", "--check", "check", Given::Switch(true)),
    ("build", "--force", "force", Given::Switch(true)),
    ("build", "--timeout", "timeout_s", Given::Number),
    ("craft", "--timeout", "timeout_s", Given::Number),
    ("draw", "--sheet", "sheet", Given::Text),
    ("draw", "--over", "over", Given::Text),
    ("draw", "--scale", "scale", Given::Number),
    ("draw", "--joins", "joins", Given::Text),
    ("draw", "--out", "out", Given::Text),
    ("view", "--over", "over", Given::Text),
    ("view", "--scale", "scale", Given::Number),
    ("view", "--joins", "joins", Given::Text),
    ("view", "--out", "out", Given::Text),
    ("pixel", "--sheet", "sheet", Given::Text),
    ("pixel", "--alpha", "alpha", Given::NumberOrNone),
    ("pixel", "--colors", "colors", Given::Number),
    ("pixel", "--outline", "outline", Given::Text),
    ("pixel", "--normals", "normals", Given::Number),
    ("pixel", "--inexact", "exact", Given::Switch(false)),
];

/// Parses `gg art`'s arguments into the `art` tool's, which [`from_arguments`] reads.
///
/// Fails with `gg.args` for arguments that aren't one of [`USAGE`]'s, and as [`from_arguments`]
/// does.
pub fn parse(parsed: &mut Parsed) -> Result<Art, Failure> {
    let given = parsed.positional(1, usize::MAX, USAGE)?;
    let given: Vec<&str> = given.iter().map(String::as_str).collect();
    let (&action, rest) = given.split_first().expect("one at least");
    let number = |text: &str| match (text.parse::<u64>(), text.parse::<f64>()) {
        (Ok(whole), _) => json!(whole),
        (_, Ok(real)) if real.is_finite() => json!(real),
        _ => json!(text),
    };
    let mut arguments = Map::from_iter([("action".to_owned(), json!(action))]);
    let mut put = |name: &str, value: Value| {
        arguments.insert(name.to_owned(), value);
    };
    match (action, rest) {
        ("ls" | "up" | "run" | "look" | "pixel", []) => {}
        ("up", [count]) => put("count", number(count)),
        ("run", [file]) => put("file", json!(file)),
        ("look", [name]) => put("name", json!(name)),
        ("down", ports) => put("ports", ports.iter().map(|port| number(port)).collect()),
        ("bake" | "lint", models) => put("models", json!(models)),
        ("status" | "build", recipes) => put("recipes", json!(recipes)),
        ("draw", drawings) => put("drawings", json!(drawings)),
        ("pixel" | "view", pictures) => put("pictures", json!(pictures)),
        ("craft", [app, crafting @ ..]) => {
            put("app", json!(app));
            let step = |tool: &str, args: Value| json!([{"tool": tool, "args": args}]);
            match crafting {
                [list @ ("tools" | "commands")] => put("list", json!(list)),
                ["commands", filter] => {
                    put("list", json!("commands"));
                    put("filter", json!(filter));
                }
                ["call", tool] => put("steps", step(tool, json!({}))),
                ["call", tool, args] => {
                    let args = serde_json::from_str(args).map_err(|error| {
                        bad(format!("a call's arguments are a JSON object: {error}"))
                    })?;
                    put("steps", step(tool, object(args)?));
                }
                ["run", file] => {
                    let text = std::fs::read_to_string(file)
                        .map_err(|error| bad(format!("can't read {file}: {error}")))?;
                    let steps = craft::steps(&text, &[])?;
                    put("steps", serde_json::to_value(steps).expect("JSON"));
                }
                _ => {
                    return Err(bad(format!(
                        "`gg art craft {app}` takes `tools`, `commands [FILTER]`, `call TOOL \
                         [JSON]` or `run STEPS.json`"
                    )));
                }
            }
        }
        ("craft", []) => {
            return Err(bad(format!(
                "`gg art craft` takes an app: it's `gg {USAGE}`"
            )));
        }
        ("ls" | "up" | "run" | "look", _) => return Err(bad(format!("it's `gg {USAGE}`"))),
        (other, _) => {
            return Err(bad(format!(
                "there's no `gg art {other}`: it's `gg {USAGE}`"
            )));
        }
    }
    for &(_, flag, name, given) in OPTIONS.iter().filter(|(of, ..)| *of == action) {
        let value = match given {
            Given::Switch(on) => parsed.switch(flag).then(|| json!(on)),
            _ => parsed.value(flag).map(|text| match given {
                Given::NumberOrNone if text == "none" => Value::Null,
                Given::Number | Given::NumberOrNone => number(&text),
                Given::Json => serde_json::from_str(&text).unwrap_or_else(|_| json!(text)),
                _ => json!(text),
            }),
        };
        if let Some(value) = value {
            put(name, value);
        }
    }
    let manifest = match action {
        "look" | "bake" | "draw" | "status" | "build" | "craft" => parsed.scope()?,
        _ => None,
    };
    let manifest = manifest.map(|scope| scope.manifest);
    let images = (action == "craft").then(|| parsed.value("--images"));
    let mut art = from_arguments(
        arguments,
        manifest.as_deref(),
        Duration::from_secs(RUN_TIMEOUT_S),
    )?;
    if let Art::Craft { images: saved, .. } = &mut art {
        *saved = images.flatten().map(PathBuf::from);
    }
    Ok(art)
}

/// The schema of the `art` tool's arguments: those [`from_arguments`] reads, which [`OPTIONS`] and
/// [`parse`] give from the command's.
pub fn properties() -> Value {
    let mut properties = json!({
        "action": {"type": "string", "enum": ["run", "up", "ls", "down", "look", "bake", "lint", "status", "build", "craft", "draw", "view", "pixel"]},
        "file": {"type": "string", "description": "A Python file to run"},
        "code": {"type": "string", "description": "Python to run"},
        "args": {"type": "object", "description": "The script's `args`"},
        "port": {"type": "integer", "description": "The worker to run on"},
        "timeout_s": {"type": "integer", "minimum": 1},
        "keep": {"type": "boolean", "description": "Keep a worker started for this run"},
        "count": {"type": "integer", "minimum": 1},
        "tag": {"type": "string"},
        "ports": {"type": "array", "items": {"type": "integer"}},
        "name": {"type": "string", "description": "A look's name"},
        "models": {"type": "array", "items": {"type": "string"}, "description": "glTF models' paths"},
        "sheet": {"type": "string", "description": "The sheets' path, without extension"},
        "look": {"type": "string", "description": "The look to bake in"},
        "tile": {"type": "number", "description": "Metres a side of the tile cells are framed round"},
        "strip": {"type": "number", "description": "Metres after which a backdrop's layer repeats across"},
        "directions": {"type": "integer", "minimum": 1},
        "front": {"type": "number", "description": "Degrees counterclockwise from +X that row 0 faces: 0 right, -90 toward the viewer"},
        "rate": {"type": "number", "description": "Frames a second drawn of the models' clips (12)"},
        "gutter": {"type": "integer", "minimum": 0},
        "columns": {"type": "integer", "minimum": 0},
        "shadow": {"type": "boolean", "description": "Draw a shadow sheet (true)"},
        "recipes": {"type": "array", "items": {"type": "string"}, "description": "Recipes' names"},
        "check": {"type": "boolean", "description": "Fail status if any recipe isn't fresh"},
        "force": {"type": "boolean"},
        "app": {"type": "string", "enum": ["photocraft", "vectorcraft", "anicraft"]},
        "steps": {"type": "array", "items": {"type": "object"}, "description": "Craft steps: {tool, args}"},
        "list": {"type": "string", "enum": ["tools", "commands"]},
        "filter": {"type": "string", "description": "Commands whose entries hold this"},
        "pictures": {"type": "array", "items": {"type": "string"}, "description": "PNGs' paths, taken as colors; to view, sheets' paths too"},
        "over": {"type": "string", "description": "A PNG of the game to view art on, such as a capture"},
        "scale": {"type": "number", "description": "The game's screen pixels a pixel of the art takes (1, or 3 for pixel art)"},
        "joins": {"type": "string", "enum": ["dual", "sides"], "description": "How a viewed tile set's pieces join (dual)"},
        "out": {"type": "string", "description": "Where the view goes, a PNG"},
        "alpha": {"type": ["integer", "null"], "minimum": 1, "maximum": 255},
        "colors": {"type": "integer", "minimum": 1, "maximum": 256},
        "outline": {"type": "string", "description": "#rrggbb"},
        "normals": {"type": "integer", "minimum": 1, "maximum": 256},
        "exact": {"type": "boolean", "description": "Mark them exact in their ID files (true)"},
    });
    // Apart, as one `json!` holds no more.
    properties["fine"] = json!({"type": "integer", "minimum": 1, "maximum": 32, "description": "Times the look's pixels a metre, without ink, to pose pixel art (1)"});
    properties["drawings"] = json!({"type": "array", "items": {"type": "string"}, "description": "Pixel art's `.px` files"});
    properties
}

/// `gg mcp`'s `art` tool's arguments as an [`Art`], with `manifest` the project `gg mcp` serves.
///
/// Fails with `gg.args` for arguments the tool doesn't take.
pub fn from_arguments(
    mut arguments: Map<String, Value>,
    manifest: Option<&Path>,
    timeout: Duration,
) -> Result<Art, Failure> {
    let action = match take(&mut arguments, "action") {
        Some(Value::String(action)) => action,
        _ => {
            let message = "`action` is one of `up`, `ls`, `down`, `run`, `look`, `bake`, `lint`, \
                           `status`, `build`, `craft`, `draw`, `view` and `pixel`";
            return Err(bad(message.to_owned()));
        }
    };
    let port = |value: Option<Value>| -> Result<Option<u16>, Failure> {
        value
            .map(|value| {
                (value.as_u64().and_then(|port| u16::try_from(port).ok()))
                    .ok_or_else(|| bad(format!("a port is a whole number, not {value}")))
            })
            .transpose()
    };
    let art = match action.as_str() {
        "up" => Art::Up {
            count: whole(take(&mut arguments, "count"), "count", 1, u32::MAX)?.unwrap_or(1),
            tag: optional_string(take(&mut arguments, "tag"), "tag")?,
        },
        "ls" => Art::Ls,
        "down" => {
            let ports = match take(&mut arguments, "ports") {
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
        "run" => {
            let file = optional_string(take(&mut arguments, "file"), "file")?.map(PathBuf::from);
            let code = optional_string(take(&mut arguments, "code"), "code")?;
            let script = match (file, code) {
                (Some(file), None) => Script::File(file),
                (None, Some(code)) => Script::Code(code),
                _ => return Err(bad("`run` takes a `file` or `code`, one".to_owned())),
            };
            let timeout = timeout_of(take(&mut arguments, "timeout_s"), timeout)?;
            Art::Run {
                script,
                args: object(take(&mut arguments, "args").unwrap_or_else(|| json!({})))?,
                port: port(take(&mut arguments, "port"))?,
                timeout,
                keep: optional_bool(take(&mut arguments, "keep"), "keep", false)?,
            }
        }
        "look" => {
            let name = optional_string(take(&mut arguments, "name"), "name")?;
            no_extra(&arguments)?;
            Art::Look {
                name,
                assets: assets(manifest)?,
            }
        }
        "bake" => {
            // A number that passes `fits`, which `what` says in words.
            let mut real = |name: &str, what: &str, fits: fn(f32) -> bool| {
                take(&mut arguments, name)
                    .map(|value| {
                        (value.as_f64().map(|number| number as f32))
                            .filter(|&number| number.is_finite() && fits(number))
                            .ok_or_else(|| bad(format!("`{name}` is {what}, not {value}")))
                    })
                    .transpose()
            };
            let tile = real("tile", "metres above 0", |side| side > 0.0)?;
            let strip = real("strip", "metres above 0", |width| width > 0.0)?;
            let front = real("front", "degrees", |_| true)?;
            let rate = real("rate", "frames a second above 0", |rate| rate > 0.0)?;
            if tile.is_some() && strip.is_some() {
                return Err(bad("a bake is a `tile` or a `strip`, not both".to_owned()));
            }
            Art::Bake(Baking {
                models: paths(take(&mut arguments, "models"), "models")?,
                sheet: PathBuf::from(required_string(
                    take(&mut arguments, "sheet"),
                    "sheet",
                    "bake",
                )?),
                look: required_string(take(&mut arguments, "look"), "look", "bake")?,
                tile,
                strip,
                front,
                rate,
                directions: whole(
                    take(&mut arguments, "directions"),
                    "directions",
                    1,
                    u32::MAX,
                )?,
                gutter: whole(take(&mut arguments, "gutter"), "gutter", 0, u32::MAX)?.unwrap_or(0),
                columns: whole(take(&mut arguments, "columns"), "columns", 0, u32::MAX)?
                    .unwrap_or(0),
                shadow: optional_bool(take(&mut arguments, "shadow"), "shadow", true)?,
                fine: whole(take(&mut arguments, "fine"), "fine", 1, 32)?.unwrap_or(1),
                manifest: manifest.map(Path::to_path_buf),
            })
        }
        "lint" => Art::Lint(paths(take(&mut arguments, "models"), "models")?),
        "status" => {
            let names = names(take(&mut arguments, "recipes"))?;
            let check = optional_bool(take(&mut arguments, "check"), "check", false)?;
            no_extra(&arguments)?;
            Art::Status {
                names,
                check,
                manifest: Some(project_of(manifest)?),
            }
        }
        "build" => {
            let names = names(take(&mut arguments, "recipes"))?;
            let force = optional_bool(take(&mut arguments, "force"), "force", false)?;
            let timeout = timeout_of(
                take(&mut arguments, "timeout_s"),
                Duration::from_secs(RUN_TIMEOUT_S),
            )?;
            no_extra(&arguments)?;
            Art::Build {
                names,
                force,
                timeout,
                manifest: Some(project_of(manifest)?),
            }
        }
        "craft" => {
            let name = required_string(take(&mut arguments, "app"), "app", "craft")?;
            let app = App::named(&name).map_err(|failure| bad(failure.message))?;
            let crafting = match (take(&mut arguments, "steps"), take(&mut arguments, "list")) {
                (Some(steps), None) => {
                    if !steps.is_array() {
                        return Err(bad(format!("`steps` is an array of steps, not {steps}")));
                    }
                    Crafting::Steps(craft::steps(&steps.to_string(), &[])?)
                }
                (None, Some(list)) if list == json!("tools") => Crafting::Tools,
                (None, Some(list)) if list == json!("commands") => {
                    Crafting::Commands(optional_string(take(&mut arguments, "filter"), "filter")?)
                }
                (None, Some(list)) => {
                    return Err(bad(format!("`list` is `tools` or `commands`, not {list}")));
                }
                _ => {
                    let message = "`craft` takes `steps`, or `list`: `tools` or `commands`, one";
                    return Err(bad(message.to_owned()));
                }
            };
            let timeout = timeout_of(
                take(&mut arguments, "timeout_s"),
                Duration::from_secs(CRAFT_TIMEOUT_S),
            )?;
            Art::Craft {
                app,
                crafting,
                manifest: manifest.map(Path::to_path_buf),
                images: None,
                timeout,
            }
        }
        "draw" | "view" => {
            let drawing = action == "draw";
            let named = if drawing { "drawings" } else { "pictures" };
            let pictures = paths(take(&mut arguments, named), named)?;
            let sheet = match drawing {
                true => optional_string(take(&mut arguments, "sheet"), "sheet")?,
                false => None,
            };
            if sheet.is_some() && pictures.len() > 1 {
                return Err(bad("`sheet` takes one drawing".to_owned()));
            }
            let scale = take(&mut arguments, "scale")
                .map(|value| {
                    (value.as_f64().map(|scale| scale as f32))
                        .filter(|scale| (0.05..=16.0).contains(scale))
                        .ok_or_else(|| bad(format!("`scale` is 0.05 to 16, not {value}")))
                })
                .transpose()?;
            let joins = match optional_string(take(&mut arguments, "joins"), "joins")?.as_deref() {
                None | Some("dual") => Joins::Dual,
                Some("sides") => Joins::Sides,
                Some(other) => {
                    return Err(bad(format!("`joins` is `dual` or `sides`, not {other:?}")));
                }
            };
            let out = match optional_string(take(&mut arguments, "out"), "out")? {
                Some(out) => PathBuf::from(out),
                None => {
                    // By the first picture's name, so views of one sheet replace each other.
                    let first = pictures.first().and_then(|path| path.file_stem());
                    let name = first.unwrap_or_default().to_string_lossy();
                    gg_art::state_dir()?
                        .join("views")
                        .join(format!("{name}.png"))
                }
            };
            let over = optional_string(take(&mut arguments, "over"), "over")?.map(PathBuf::from);
            let viewing = |pictures| Viewing {
                pictures,
                over,
                scale,
                joins,
                out,
            };
            match drawing {
                true => Art::Draw {
                    drawings: pictures,
                    sheet: sheet.map(PathBuf::from),
                    viewing: viewing(Vec::new()),
                    manifest: manifest.map(Path::to_path_buf),
                },
                false => Art::View(viewing(pictures)),
            }
        }
        "pixel" => {
            let alpha = match arguments.remove("alpha") {
                None => Some(128),
                Some(Value::Null) => None,
                Some(value) => Some(
                    (value
                        .as_u64()
                        .and_then(|alpha| u8::try_from(alpha).ok())
                        .filter(|&alpha| alpha >= 1))
                    .ok_or_else(|| bad(format!("`alpha` is 1 to 255 or null, not {value}")))?,
                ),
            };
            let passes = Passes {
                alpha,
                colors: whole(take(&mut arguments, "colors"), "colors", 1, 256)?,
                outline: optional_string(take(&mut arguments, "outline"), "outline")?,
                normals: whole(take(&mut arguments, "normals"), "normals", 1, 256)?,
                exact: optional_bool(take(&mut arguments, "exact"), "exact", true)?,
            };
            let sheet = optional_string(take(&mut arguments, "sheet"), "sheet")?.map(PathBuf::from);
            let pictures = match take(&mut arguments, "pictures") {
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
                           `status`, `build`, `craft`, `draw`, `view` and `pixel`";
            return Err(bad(message.to_owned()));
        }
    };
    no_extra(&arguments)?;
    Ok(art)
}

fn take(arguments: &mut Map<String, Value>, name: &str) -> Option<Value> {
    arguments.remove(name).filter(|value| !value.is_null())
}

fn no_extra(arguments: &Map<String, Value>) -> Result<(), Failure> {
    if let Some(name) = arguments.keys().next() {
        return Err(bad(format!(
            "the `art` tool's `{name}` isn't for this action"
        )));
    }
    Ok(())
}

fn optional_string(value: Option<Value>, name: &str) -> Result<Option<String>, Failure> {
    match value {
        None => Ok(None),
        Some(Value::String(text)) => Ok(Some(text)),
        Some(other) => Err(bad(format!("`{name}` is a string, not {other}"))),
    }
}

fn required_string(value: Option<Value>, name: &str, action: &str) -> Result<String, Failure> {
    match value {
        Some(Value::String(text)) => Ok(text),
        Some(other) => Err(bad(format!("`{name}` is a string, not {other}"))),
        None => Err(bad(format!("`{action}` takes `{name}`, a string"))),
    }
}

fn optional_bool(value: Option<Value>, name: &str, default: bool) -> Result<bool, Failure> {
    match value {
        None => Ok(default),
        Some(Value::Bool(on)) => Ok(on),
        Some(other) => Err(bad(format!("`{name}` is true or false, not {other}"))),
    }
}

fn whole(value: Option<Value>, name: &str, min: u32, max: u32) -> Result<Option<u32>, Failure> {
    value
        .map(|value| {
            value
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .filter(|n| (min..=max).contains(n))
                .ok_or_else(|| {
                    let message = if min == 0 && max == u32::MAX {
                        format!("`{name}` is a whole number, not {value}")
                    } else if min == 1 && max == u32::MAX {
                        format!("`{name}` is a whole number above 0, not {value}")
                    } else {
                        format!("`{name}` is {min} to {max}, not {value}")
                    };
                    bad(message)
                })
        })
        .transpose()
}

fn timeout_of(value: Option<Value>, default: Duration) -> Result<Duration, Failure> {
    match value {
        Some(seconds) => seconds
            .as_u64()
            .filter(|&seconds| seconds > 0)
            .map(Duration::from_secs)
            .ok_or_else(|| {
                bad(format!(
                    "`timeout_s` is a number of seconds above 0, not {seconds}"
                ))
            }),
        None => Ok(default),
    }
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
                    return Err(Failure::new(gg_art::codes::ART_NO_WORKER, message));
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
                Err(failure)
                    if failure.code == gg_art::codes::ART_NO_WORKER.as_str() && port.is_none() =>
                {
                    None
                }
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
        Art::Draw {
            drawings,
            sheet,
            viewing,
            manifest,
        } => draw(drawings, sheet.as_deref(), viewing, manifest.as_deref()),
        Art::View(viewing) => {
            Ok(serde_json::to_value(view::view(viewing)?).expect("a view serializes"))
        }
        Art::Lint(models) => {
            let linted = models.iter().map(|model| {
                let lint = lint::lint(model)?;
                Ok(json!({"model": model, "failed": lint.failed(), "lint": lint}))
            });
            Ok(Value::Array(linted.collect::<Result<_, Failure>>()?))
        }
        Art::Status {
            names,
            check,
            manifest,
        } => {
            let place = place_of(manifest.as_deref())?;
            let names = if names.is_empty() {
                place.names()?
            } else {
                for name in names {
                    recipe::check_name(name)?;
                }
                names.clone()
            };
            let mut states = Vec::with_capacity(names.len());
            let mut issues = Vec::new();
            for name in &names {
                let state = recipe::status(&place, name)?;
                let mut shown = serde_json::to_value(&state).expect("a state serializes");
                if *check && state != recipe::State::Fresh {
                    let label = shown["state"].as_str().expect("a state's tag");
                    issues.push(format!("{name} ({label})"));
                }
                shown["recipe"] = json!(name);
                states.push(shown);
            }
            if !issues.is_empty() {
                let message = format!(
                    "Run `gg art status` to see which files need attention for {}.",
                    issues.join(", ")
                );
                return Err(Failure::new(codes::ART_STALE, message));
            }
            Ok(Value::Array(states))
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
            return Err(Failure::new(codes::ART_NO_COOKER, message));
        }
        Ok(Self {
            args: ship::cooker(&engine, &engine, &engine.join("target")),
            dir: engine,
        })
    }
}

/// Draws `drawings` into sheets, one of them at `sheet` if given, and shows them as `viewing` says.
/// Returns what [`view::view`] does, with each drawing's sheet, frames and clips, and what's wrong
/// in it by its parts' rows.
///
/// # Errors
///
/// - `px.*`: a drawing doesn't read or draw.
/// - `gg.args`: a drawing isn't a `.px` file.
/// - As the manifest's read, writing sheets and viewing them fail.
fn draw(
    drawings: &[PathBuf],
    sheet: Option<&Path>,
    viewing: &Viewing,
    manifest: Option<&Path>,
) -> Result<Value, Failure> {
    let assets = assets(manifest)?.unwrap_or_else(|| PathBuf::from("."));
    let (mut pictures, mut drawn, mut findings) = (Vec::new(), Vec::new(), Vec::new());
    for path in drawings {
        let extension = path.extension().and_then(|extension| extension.to_str());
        if extension != Some(gg_art::draw::EXTENSION) {
            return Err(bad(format!("{} isn't a .px file", path.display())));
        }
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let made = Drawing::read(path)?.draw(&name, &assets, &|file| assets.join(file))?;
        let sheet = match sheet {
            Some(sheet) => sheet.to_path_buf(),
            None => gg_art::state_dir()?.join("drawn").join(&*name),
        };
        let clips = made.sheet.clips.iter();
        drawn.push(json!({
            "drawing": path,
            "wrote": made.write(&sheet)?,
            "cell": made.sheet.cell,
            "frames": made.frames.iter().map(|(frame, _)| frame).collect::<Vec<_>>(),
            "clips": clips.map(|clip| &clip.name).collect::<Vec<_>>(),
        }));
        findings.extend(made.findings);
        pictures.push(sheet);
    }
    let mut viewed = view::view(&Viewing {
        pictures,
        ..viewing.clone()
    })?;
    // The drawing's own say where in its text.
    viewed
        .findings
        .retain(|finding| !finding.code.starts_with("px."));
    viewed.findings.splice(0..0, findings);
    let mut viewed = serde_json::to_value(viewed).expect("a view serializes");
    viewed["drawn"] = Value::Array(drawn);
    Ok(viewed)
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
            Failure::new(codes::ART_COOK, message)
        })?;
    }
    let fine = match baking.fine {
        0 | 1 => None,
        times => Some(Look::find(assets, &baking.look)?.pixels_per_metre * times as f32),
    };
    let baked = |sheet: &Path, studio: Option<&str>| {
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
            ("--pixels-per-metre", fine.map(|scale| scale.to_string())),
            ("--ink", fine.map(|_| "none".to_owned())),
            ("--studio", studio.map(str::to_owned)),
            ("--tile", baking.tile.map(|side| side.to_string())),
            ("--strip", baking.strip.map(|width| width.to_string())),
            ("--directions", baking.directions.map(|n| n.to_string())),
            ("--front", baking.front.map(|degrees| degrees.to_string())),
            ("--rate", baking.rate.map(|rate| rate.to_string())),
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
    };
    let mut line = baked(&sheet, None)?;
    if fine.is_some() {
        // A drawing it poses picks materials by their own colors. Only those are kept.
        let own = sheet.with_added_extension("flat");
        baked(&own, Some("none"))?;
        for extension in [
            "sheet",
            "normal.png",
            "surface.png",
            "shadow.png",
            "glow.png",
            "tint.png",
        ] {
            let extra = own.with_added_extension(extension);
            match std::fs::remove_file(&extra) {
                Err(error) if error.kind() != std::io::ErrorKind::NotFound => {
                    let message = format!("can't remove {}: {error}", extra.display());
                    return Err(Failure::new(codes::ART_COOK, message));
                }
                _ => {}
            }
        }
        if let Some(sheets) = line["sheets"].as_array_mut() {
            sheets.push(json!(own.with_added_extension("png")));
        }
    }
    Ok(line)
}

/// Runs the cooker's `command`, echoing what cargo prints on stderr, and returns its line.
fn cooked(mut command: std::process::Command) -> Result<Value, Failure> {
    let failed = |message: String| Failure::new(codes::ART_COOK, message);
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
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a closed stderr leaves nowhere to report to"
                    )]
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
                error["code"].as_str().unwrap_or(codes::ART_COOK.as_str()),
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
                Err(failure)
                    if failure.code == gg_art::codes::ART_NO_WORKER.as_str()
                        || failure.code == gg_art::codes::ART_BUSY.as_str() =>
                {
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
    build_all_until(place, names, force, timeout, None)
}

/// A watcher can detach from a long bake. Hold its completion lock during publication so a
/// normal shutdown never exits between renaming the first output and replacing the stamp.
#[derive(Clone, Copy)]
struct Shutdown<'a> {
    stop: &'a AtomicBool,
    done: &'a Mutex<bool>,
    /// The inputs actually used by this attempt, even after another save.
    digest: &'a Cell<Option<String>>,
}

/// The stamp orders the paths. Hashing its JSON keeps boundaries between paths and hashes.
pub(crate) fn digest(files: &BTreeMap<String, String>) -> String {
    gg_sha256::sha256(&serde_json::to_vec(files).expect("a stamp serializes"))
}

impl Shutdown<'_> {
    fn requested(self) -> bool {
        self.stop.load(Ordering::Acquire)
    }
}

/// Like [`build_all`], stopping between recipes or before publishing on shutdown.
fn build_all_until(
    place: &Place,
    names: &[String],
    force: bool,
    timeout: Duration,
    shutdown: Option<Shutdown<'_>>,
) -> Result<Value, Failure> {
    let names = if names.is_empty() {
        place.names()?
    } else {
        for name in names {
            recipe::check_name(name)?;
        }
        names.to_vec()
    };
    let mut worker = Worker::default();
    let mut cooker = None;
    let mut built = Vec::new();
    let mut result = Ok(());
    for name in &names {
        if shutdown.is_some_and(Shutdown::requested) {
            break;
        }
        match build_one(
            place,
            name,
            force,
            &mut worker,
            &mut cooker,
            timeout,
            shutdown,
        ) {
            Ok(done) => built.push(done),
            Err(failure) => {
                result = Err(failure);
                break;
            }
        }
    }
    let stopped = worker.done();
    result?;
    stopped?;
    Ok(Value::Array(built))
}

/// Builds recipe `name` of `place`, unless it's fresh, or its outputs were edited, and not
/// `force`d. Runs its script on `worker`, waiting `timeout`, and bakes with `cooker`, found as
/// first needed.
///
/// # Errors
///
/// - `art.edited`: its outputs changed since it built them and it isn't forced, or an output or
///   stamp changed while it built.
/// - `art.stale`: inputs changed while it built.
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
    shutdown: Option<Shutdown<'_>>,
) -> Result<Value, Failure> {
    let start = Instant::now();
    recipe::check_name(name)?;
    match recipe::status(place, name)? {
        recipe::State::Fresh if !force => return Ok(json!({"recipe": name, "state": "fresh"})),
        recipe::State::Edited { outputs } if !force => {
            if let Some(watch) = shutdown
                && let Ok((_, inputs)) = place.build_inputs(name)
            {
                watch.digest.set(Some(digest(&inputs)));
            }
            let message = format!(
                "{name}'s outputs {} changed since it built them: `--force` overwrites them",
                outputs.join(", ")
            );
            return Err(Failure::new(codes::ART_EDITED, message));
        }
        _ => {}
    }
    let (recipe, inputs) = place.build_inputs(name)?;
    if let Some(watch) = shutdown {
        watch.digest.set(Some(digest(&inputs)));
    }
    let mut draft = staging::Draft::new(place, name, &recipe)?;
    let mut warnings = Vec::new();
    if let Some(blender) = &recipe.blender {
        let writes: Vec<PathBuf> = blender
            .writes
            .iter()
            .map(|path| draft.assets.join(path))
            .collect();
        let mut args = blender.args.clone();
        args["writes"] = json!(writes);
        args["assets"] = json!(draft.assets);
        args["source_assets"] = json!(place.assets);
        if let Some(stage) = &recipe.bake {
            // The game's colors and scale, so scripts take them instead of their own.
            args["look"] = json!(Look::find(&place.assets, &stage.look)?);
        }
        let script = Script::File(place.folder().join(&blender.script));
        worker::run(worker.get()?, &script, &args, Some(timeout)).map_err(|failure| {
            Failure::new(
                failure.code,
                format!("{name}'s script: {}", failure.message),
            )
        })?;
        for path in &writes {
            let shown = draft.record(path, "script")?;
            let model = (path.extension().and_then(|extension| extension.to_str()))
                .is_some_and(|extension| matches!(extension, "glb" | "gltf"));
            if model {
                let linted = lint::lint(path)?;
                let findings: Vec<String> = (linted.findings.iter())
                    .map(|finding| format!("{}: {}", finding.code, finding.message))
                    .collect();
                if linted.failed() {
                    let message = format!("{shown} has errors: {}", findings.join("; "));
                    return Err(Failure::new(codes::ART_LINT, message));
                }
                // A tile's or strip's pieces go on past their square, for their neighbors' light.
                let cut = (recipe.bake.as_ref()).is_some_and(|bake| bake.frame != Frame::Pivot);
                let below = gg_art::codes::LINT_BELOW.as_str();
                let kept =
                    (linted.findings.into_iter()).filter(|finding| !(cut && finding.code == below));
                warnings.extend(kept.map(|finding| {
                    json!({"model": shown, "code": finding.code, "message": finding.message})
                }));
            }
        }
    }
    if let Some(stage) = &recipe.bake {
        let baking = Baking {
            models: stage
                .models
                .iter()
                .map(|model| {
                    if recipe
                        .blender
                        .as_ref()
                        .is_some_and(|blender| blender.writes.contains(model))
                    {
                        draft.assets.join(model)
                    } else {
                        place.asset(model)
                    }
                })
                .collect(),
            sheet: draft.assets.join(&stage.sheet),
            look: stage.look.clone(),
            tile: match stage.frame {
                Frame::Tile(side) => Some(side),
                Frame::Pivot | Frame::Strip(_) => None,
            },
            strip: match stage.frame {
                Frame::Strip(width) => Some(width),
                Frame::Pivot | Frame::Tile(_) => None,
            },
            directions: stage.directions,
            front: stage.front,
            rate: stage.rate,
            gutter: stage.gutter,
            columns: stage.columns,
            shadow: stage.shadow,
            fine: stage.fine,
            manifest: None,
        };
        let cooker = match cooker {
            Some(cooker) => cooker,
            None => cooker.insert(Cooker::of(Some(&place.project))?),
        };
        let line = bake(&baking, cooker, &place.assets)?;
        let sheets = line["sheets"]
            .as_array()
            .filter(|list| !list.is_empty())
            .ok_or_else(|| {
                Failure::new(
                    codes::ART_UNWRITTEN,
                    format!("{name}'s bake listed no sheets"),
                )
            })?;
        for sheet in sheets {
            draft.record(Path::new(sheet.as_str().unwrap_or_default()), "bake")?;
        }
    }
    let mut findings = Vec::new();
    if !recipe.draw.is_empty() {
        draft.seed_ids()?;
    }
    for stage in &recipe.draw {
        let file = place.folder().join(&stage.file);
        let drawing = Path::new(&stage.file).file_stem().unwrap_or_default();
        let drawing = drawing.to_string_lossy();
        // The bake's own poses, else the project's.
        let find = |path: &str| match draft.assets.join(path) {
            baked if baked.is_file() => baked,
            _ => place.asset(path),
        };
        let drawn = Drawing::read(&file)?.draw(&drawing, &place.assets, &find)?;
        for path in drawn.write(&draft.assets.join(&stage.sheet))? {
            draft.record(&path, "drawing")?;
        }
        findings.extend(drawn.findings);
    }
    if let Some(stage) = &recipe.craft {
        let app = App::named(&stage.app)?;
        let art = place.folder();
        let roots = Roots {
            read: vec![art.clone(), place.assets.clone()],
            write: draft.assets.clone(),
        };
        let places = [
            ("assets", draft.assets.as_path()),
            ("art", art.as_path()),
            ("source_assets", place.assets.as_path()),
        ];
        let file = place.folder().join(&stage.steps);
        let text = std::fs::read_to_string(&file).map_err(|error| {
            let message = format!("can't read {}: {error}", file.display());
            Failure::new(gg_art::codes::RECIPE_READ, message)
        })?;
        let steps = craft::steps(&text, &places).map_err(|failure| {
            Failure::new(failure.code, format!("{name}'s steps: {}", failure.message))
        })?;
        let images = gg_art::state_dir()?.join("craft").join(name);
        let mut session =
            Session::start(app, &roots, &images, Duration::from_secs(CRAFT_TIMEOUT_S))?;
        // Craft refuses to replace a file. Only a previous stage's private copy can be here.
        for path in &stage.writes {
            let staged = draft.assets.join(path);
            if staged.is_file() {
                std::fs::remove_file(&staged).map_err(|error| {
                    let message = format!("can't prepare {path} for Craft: {error}");
                    Failure::new(gg_art::codes::RECIPE_WRITE, message)
                })?;
            }
        }
        craft::run(&mut session, &steps).map_err(|failure| {
            Failure::new(failure.code, format!("{name}'s steps: {}", failure.message))
        })?;
        drop(session);
        for path in &stage.writes {
            draft.record(&draft.assets.join(path), "steps")?;
        }
    }
    let mut palette = None;
    if let Some(stage) = &recipe.pixel {
        let sheet = recipe
            .bake
            .as_ref()
            .map(|bake| draft.assets.join(&bake.sheet));
        let pictures: Vec<PathBuf> = stage
            .pictures
            .iter()
            .map(|path| draft.assets.join(path))
            .collect();
        if stage.exact && recipe.draw.is_empty() {
            draft.seed_ids()?;
        }
        let applied = pixel::apply(&stage.passes(), sheet.as_deref(), &pictures)?;
        for path in &applied.written {
            draft.record(path, "pixel passes")?;
        }
        palette = Some(applied.palette);
    }
    let _publishing =
        shutdown.map(|watch| watch.done.lock().unwrap_or_else(PoisonError::into_inner));
    if shutdown.is_some_and(Shutdown::requested) {
        return Ok(json!({"recipe": name, "state": "cancelled"}));
    }
    let outputs = draft.publish(inputs, force)?;
    let mut built = json!({
        "recipe": name,
        "state": "built",
        "outputs": outputs,
        "lint": warnings,
        "ms": crate::run::millis(start.elapsed()),
    });
    if !findings.is_empty() {
        built["findings"] = json!(findings);
    }
    if let Some(palette) = palette.filter(|palette| !palette.is_empty()) {
        built["palette"] = json!(palette);
    }
    Ok(built)
}

/// How long dropping [`ArtWatch`] waits for the watcher thread before detaching it.
const WATCH_STOP_TIMEOUT: Duration = Duration::from_millis(250);

/// Handle to a running recipe watcher thread started by [`watch`].
///
/// Waits for any publication to finish. An earlier stage can still be working after
/// [`WATCH_STOP_TIMEOUT`], in which case it detaches and drops its results.
pub struct ArtWatch {
    stop: Arc<AtomicBool>,
    done: Arc<(Mutex<bool>, Condvar)>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for ArtWatch {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let (lock, cvar) = &*self.done;
        let done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        cvar.notify_all();
        let (done, _) = cvar
            .wait_timeout_while(done, WATCH_STOP_TIMEOUT, |done| !*done)
            .unwrap_or_else(PoisonError::into_inner);
        let finished = *done;
        drop(done);
        if finished && let Some(thread) = self.thread.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a panicked watcher thread has already reported its panic"
            )]
            let _ = thread.join();
        }
    }
}

/// Marks the watcher thread done and wakes dropping [`ArtWatch`] on any exit path.
struct WatcherDone(Arc<(Mutex<bool>, Condvar)>);

impl Drop for WatcherDone {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.0;
        let mut done = lock.lock().unwrap_or_else(PoisonError::into_inner);
        *done = true;
        cvar.notify_all();
    }
}

/// Watches the recipes of the project in `dir` on a thread of its own, for `gg run`: when a
/// recipe or a file it reads changes and has been quiet for 300 ms, it builds that recipe,
/// printing `art_built` or `art_failed`.
///
/// Dropping the returned [`ArtWatch`] ends the watch.
pub fn watch(
    dir: PathBuf,
    report: impl Fn(&str, Option<(&str, &Failure)>) + Send + 'static,
) -> ArtWatch {
    // Take the first scan before returning, so a save as the thread starts is seen.
    let recipes = Place::of(&dir).map(RecipeWatch::new);
    let stop = Arc::new(AtomicBool::new(false));
    let done = Arc::new((Mutex::new(false), Condvar::new()));
    let stopping = Arc::clone(&stop);
    let exiting = Arc::clone(&done);
    let thread = thread::spawn(move || {
        let _done = WatcherDone(Arc::clone(&exiting));
        let Ok(mut recipes) = recipes else {
            return;
        };
        while !stopping.load(Ordering::Acquire) {
            let (lock, cvar) = &*exiting;
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let (guard, _) = cvar
                .wait_timeout_while(guard, Duration::from_millis(250), |_| {
                    !stopping.load(Ordering::Acquire)
                })
                .unwrap_or_else(PoisonError::into_inner);
            drop(guard);
            while !stopping.load(Ordering::Acquire)
                && let Some(name) = recipes.ready(Instant::now())
            {
                report(&name, None);
                let digest = Cell::new(None);
                match build_all_until(
                    &recipes.place,
                    std::slice::from_ref(&name),
                    false,
                    Duration::from_secs(RUN_TIMEOUT_S),
                    Some(Shutdown {
                        stop: &stopping,
                        done: lock,
                        digest: &digest,
                    }),
                ) {
                    Ok(built) => {
                        if let Some(built) = built.as_array().and_then(|built| built.first())
                            && built["state"] == "built"
                        {
                            crate::run::event(&json!({"event": "art_built", "recipe": name,
                                "outputs": built["outputs"], "ms": built["ms"]}));
                        }
                    }
                    Err(failure) => {
                        if let Some(digest) = digest.take() {
                            report(&name, Some((&digest, &failure)));
                        }
                        let error = json!({"code": failure.code, "message": failure.message});
                        crate::run::event(
                            &json!({"event": "art_failed", "recipe": name, "error": error}),
                        );
                    }
                }
            }
        }
    });
    ArtWatch {
        stop,
        done,
        thread: Some(thread),
    }
}

type Watched = BTreeMap<String, Vec<(String, crate::run::Stamp)>>;

struct RecipeWatch {
    place: Place,
    seen: Watched,
    pending: BTreeMap<String, Instant>,
}

impl RecipeWatch {
    fn new(place: Place) -> Self {
        Self {
            seen: watched(&place).unwrap_or_default(),
            place,
            pending: BTreeMap::new(),
        }
    }

    /// Take one quiet recipe per scan. While it builds, its own inputs can change again,
    /// and its outputs can be another recipe's inputs.
    fn ready(&mut self, now: Instant) -> Option<String> {
        let files = watched(&self.place)?;
        if files != self.seen {
            self.pending.retain(|name, _| files.contains_key(name));
            for (name, inputs) in &files {
                if self.seen.get(name) != Some(inputs) {
                    self.pending.insert(name.clone(), now);
                }
            }
            self.seen = files;
        }
        self.pending
            .extract_if(.., |_, since| {
                now.duration_since(*since) >= Duration::from_millis(300)
            })
            .next()
            .map(|(name, _)| name)
    }
}

fn watched(place: &Place) -> Option<Watched> {
    let names = place.names().ok()?;
    let seen = names
        .into_iter()
        .map(|name| {
            let files = match place.recipe(&name).and_then(|path| Recipe::read(&path)) {
                Ok(recipe) => place.inputs(&name, &recipe),
                Err(_) => vec![format!("{}/{name}.{}", recipe::FOLDER, recipe::EXTENSION)],
            };
            let stamps = files.into_iter().map(|file| {
                let at = std::fs::metadata(place.project.join(&file))
                    .ok()
                    .and_then(crate::run::stamped);
                (file, at)
            });
            (name, stamps.collect())
        })
        .collect();
    Some(seen)
}

/// The manifest of the project, which recipes need.
///
/// Fails with `gg.project` outside a project.
fn project_of(manifest: Option<&Path>) -> Result<PathBuf, Failure> {
    manifest.map(Path::to_path_buf).ok_or_else(|| {
        let message = "recipes are a project's: run gg in one, or name it with `--project`";
        Failure::new(codes::GG_PROJECT, message)
    })
}

pub(crate) fn place_of(manifest: Option<&Path>) -> Result<Place, Failure> {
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
    use gg_art::recipe::Stamp;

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
                codes::GG_ARGS.as_str(),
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
        assert_eq!(
            parsed(&["up", "0"]).expect_err("refused").code,
            codes::GG_ARGS.as_str()
        );
        assert_eq!(
            parsed(&["nope"]).expect_err("refused").code,
            codes::GG_ARGS.as_str()
        );
        assert_eq!(
            parsed(&[]).expect_err("refused").code,
            codes::GG_ARGS.as_str()
        );
    }

    /// The command's options become the tool's arguments; an option of another action is refused.
    #[test]
    fn the_command_reads_its_options_as_the_tools_arguments() {
        let given = [
            "bake",
            "a.glb",
            "--sheet",
            "sheets/rock",
            "--look",
            "iso",
            "--tile",
            "2",
            "--directions=4",
            "--front",
            "-50",
            "--no-shadow",
        ];
        let Ok(Art::Bake(baking)) = parsed(&given) else {
            panic!("a bake");
        };
        let want = Baking {
            models: vec![PathBuf::from("a.glb")],
            sheet: PathBuf::from("sheets/rock"),
            look: "iso".to_owned(),
            tile: Some(2.0),
            strip: None,
            directions: Some(4),
            front: Some(-50.0),
            rate: None,
            gutter: 0,
            columns: 0,
            shadow: false,
            fine: 1,
            manifest: None,
        };
        assert_eq!(baking, want);
        let pixel = parsed(&["pixel", "--sheet", "s", "--alpha", "200", "--inexact"]);
        let Ok(Art::Pixel { passes, sheet, .. }) = pixel else {
            panic!("passes: {pixel:?}");
        };
        assert_eq!((passes.alpha, passes.exact), (Some(200), false));
        assert_eq!(sheet, Some(PathBuf::from("s")));
        for wrong in [
            &["up", "--keep"][..],
            &["ls", "--tag", "x"],
            &["look", "--images", "x"],
            &[
                "bake", "a.glb", "--sheet", "s", "--look", "iso", "--tile", "wide",
            ],
            &["pixel", "--sheet", "s", "--alpha", "300"],
            &["run", "--code", "x", "--timeout", "0"],
        ] {
            let code = parsed(wrong).expect_err("refused").code;
            assert_eq!(code, codes::GG_ARGS.as_str(), "{wrong:?}");
        }
    }

    /// Each option gives an argument the tool's schema lists, and each action the schema lists is
    /// a command's.
    #[test]
    fn the_commands_options_and_actions_are_the_tools() {
        let properties = properties();
        for (action, flag, name, _) in OPTIONS {
            assert!(properties.get(name).is_some(), "{action} {flag}: `{name}`");
        }
        for action in properties["action"]["enum"].as_array().expect("actions") {
            let action = action.as_str().expect("a name");
            let refused = parsed(&[action]).err().map(|failure| failure.message);
            let unknown = refused.is_some_and(|message| message.contains("there's no"));
            assert!(!unknown, "{action}");
        }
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
        assert_eq!(stray.expect_err("refused").code, codes::GG_ARGS.as_str());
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
            codes::GG_ARGS.as_str()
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
        assert_eq!(
            parsed(&["pixel"]).expect_err("nothing").code,
            codes::GG_ARGS.as_str()
        );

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
    /// in 4 colors and an outline, kept exact; then it's fresh. Skipped without PhotoCraft outside
    /// CI, and with `GG_SKIP_CRAFT_TESTS`.
    #[test]
    #[cfg_attr(gg_skip_craft_tests, ignore = "GG_SKIP_CRAFT_TESTS is set")]
    fn a_recipe_crafts_a_picture_and_makes_it_pixel_art() {
        let test = "a_recipe_crafts_a_picture_and_makes_it_pixel_art";
        let photocraft = || App::named("photocraft").and_then(|app| app.find());
        if !gg_art::test_runs(test, "GG_SKIP_CRAFT_TESTS", photocraft) {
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
        // Rebuilding in an empty directory still has to preserve the picture's ID.
        build_all(&place, &[], true, Duration::from_secs(60)).expect("rebuilt");
        let id = dir.join("icons/disc.png.meta");
        assert_eq!(gg_api::asset::Meta::read(&id).expect("same ID"), meta);

        let files = [dir.join("icons/disc.png"), id, dir.join("art/disc.stamp")];
        let contents = || {
            files
                .each_ref()
                .map(|path| std::fs::read(path).expect("kept"))
        };
        let kept = contents();
        let broken = json!([steps[0], {"tool": "missing_tool", "args": {}}]);
        std::fs::write(dir.join("art/disc.json"), broken.to_string()).expect("break after startup");
        let failure =
            build_all(&place, &[], false, Duration::from_secs(60)).expect_err("steps failed");
        assert_eq!(failure.code, gg_art::codes::CRAFT_ERROR.as_str());
        assert_eq!(contents(), kept, "no earlier output or stamp was touched");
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
        assert_eq!(names, [json!("iso"), json!("oblique"), json!("side")]);
        let z = &shown[1]["metre"]["z"];
        let z = [z[0].as_f64().expect("x"), z[1].as_f64().expect("y")];
        assert!(
            z[0].abs() < 1e-4 && (z[1] + 64.0).abs() < 1e-3,
            "a metre up is 64 pixels: {z:?}"
        );
    }

    /// A Craft build that fails before its session starts leaves existing outputs on disk.
    #[test]
    fn a_failed_craft_setup_keeps_existing_outputs() {
        let dir = std::env::temp_dir().join(format!("gg-art-craft-keep-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art")).expect("a project");
        std::fs::create_dir_all(dir.join("icons")).expect("icons");
        let project = "(\n    game: \"fixture\",\n    assets: \".\",\n    scenes: [\n        \
                       \"scenes\",\n    ],\n    start: \"scenes/main.ron\",\n)\n";
        std::fs::write(dir.join("project.ron"), project).expect("a manifest");
        let out = dir.join("icons/disc.png");
        std::fs::write(&out, b"kept-art").expect("existing art");
        let recipe = r#"(
            craft: Some((app: "photocraft", steps: "missing.json", writes: ["icons/disc.png"])),
        )"#;
        std::fs::write(dir.join("art/disc.art"), recipe).expect("a recipe");
        let place = Place::of(&dir).expect("a place");
        let failure = build_all(&place, &[], true, Duration::from_secs(5))
            .expect_err("the steps file is missing");
        assert_eq!(failure.code, gg_art::codes::RECIPE_MISSING.as_str());
        assert!(failure.message.contains("missing.json"), "{failure:?}");
        assert_eq!(std::fs::read(&out).ok().as_deref(), Some(&b"kept-art"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `status` and `build` reject recipe names that escape the `art/` folder or contain
    /// separators, colons, `..`, or control characters.
    #[test]
    fn bad_recipe_names_are_rejected_by_status_and_build() {
        let dir = std::env::temp_dir().join(format!("gg-art-bad-names-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art")).expect("a project");
        let project = "(\n    game: \"fixture\",\n    assets: \".\",\n    scenes: [\n        \
                       \"scenes\",\n    ],\n    start: \"scenes/main.ron\",\n)\n";
        let manifest = dir.join("project.ron");
        std::fs::write(&manifest, project).expect("a manifest");
        let place = Place::of(&dir).expect("a place");
        for bad in [
            "../escape",
            "a/b",
            "a\\b",
            "C:rock",
            "rock\0",
            "rock\n",
            "..",
        ] {
            let err = art(&Art::Status {
                names: vec![bad.to_owned()],
                check: false,
                manifest: Some(manifest.clone()),
            })
            .expect_err(bad);
            assert_eq!(err.code, gg_art::codes::RECIPE_BAD.as_str(), "{bad:?}");

            let err =
                build_all(&place, &[bad.to_owned()], false, Duration::from_secs(5)).expect_err(bad);
            assert_eq!(err.code, gg_art::codes::RECIPE_BAD.as_str(), "{bad:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn project(name: &str) -> Place {
        let dir = std::env::temp_dir().join(format!("gg-art-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("assets/models")).expect("assets");
        let project = r#"(
            game: "fixture", assets: "assets",
            scenes: ["assets/scenes"], start: "assets/scenes/main.ron",
        )"#;
        std::fs::write(dir.join(Project::FILE), project).expect("manifest");
        Place::of(&dir).expect("project")
    }

    const MODEL: &str = r#"(blender: Some((script: "rock.py", writes: ["models/rock.glb"])))"#;
    const SHEET: &str =
        r#"(bake: Some((models: ["models/rock.glb"], sheet: "rock", look: "iso")))"#;

    /// A drawing builds into its sheet without Blender. Its look is an input, and a rebuild keeps the
    /// picture's ID.
    #[test]
    fn a_drawing_builds_and_its_look_makes_it_stale() {
        let place = project("drawing");
        std::fs::create_dir_all(place.folder()).unwrap();
        std::fs::create_dir_all(place.asset("looks")).unwrap();
        let look = |leaf: &str| {
            let text = format!(
                r#"(pitch: 0.0, yaw: 0.0, square: false, pixels_per_metre: 4.0, directions: 1,
                    front: 0.0, light: (-0.6, 0.8, 0.0), palette: {{"leaf": "{leaf}"}})"#
            );
            std::fs::write(place.asset("looks/tiny.ron"), text).unwrap();
        };
        look("#4c9a6a");
        let coin = r##"(
            look: "tiny", size: (4, 3), outline: (key: 'k'),
            palette: {'k': "#2a1636", 'l': "leaf"},
            parts: {"dot": "l l"}, frames: {"dot": [(part: "dot", at: (1, 1))]},
        )"##;
        std::fs::write(place.folder().join("coin.px"), coin).unwrap();
        let recipe = r#"(draw: [(file: "coin.px", sheet: "textures/coin")])"#;
        std::fs::write(place.recipe("coin").unwrap(), recipe).unwrap();
        let mut worker = Worker {
            record: None,
            started: false,
        };
        let mut build = || {
            let built = build_one(
                &place,
                "coin",
                false,
                &mut worker,
                &mut None,
                Duration::from_secs(1),
                None,
            );
            built.expect("built")
        };
        let id = || std::fs::read_to_string(place.asset("textures/coin.png.meta")).unwrap();
        let leaf = || {
            let picture = pixel::Picture::read(&place.asset("textures/coin.png")).expect("reads");
            // Inside the gutter and the outline.
            let at = (2 * picture.size[0] as usize + 2) * 4;
            picture.pixels[at..at + 4].to_vec()
        };
        let built = build();
        let outputs = [
            "textures/coin.png",
            "textures/coin.sheet",
            "textures/coin.png.meta",
        ];
        assert_eq!(
            built["outputs"],
            json!(outputs.map(|path| format!("assets/{path}")))
        );
        assert_eq!(leaf(), [0x4c, 0x9a, 0x6a, 255]);
        let first = id();
        assert!(first.contains("exact: true"), "{first}");
        assert_eq!(build()["state"], "fresh");
        look("#a5d66f");
        assert_eq!(build()["state"], "built");
        assert_eq!((leaf(), id()), (vec![0xa5, 0xd6, 0x6f, 255], first));
        std::fs::remove_dir_all(&place.project).unwrap();
    }

    #[test]
    fn status_checks_the_named_recipes_and_build_protects_edits() {
        let place = project("check");
        let dir = place.project.to_str().expect("project path");
        let check = parsed(&["status", "--check", "--project", dir]).expect("check");
        let status = parsed(&["status", "--project", dir]).expect("status");
        std::fs::create_dir_all(place.folder()).expect("art");
        std::fs::write(place.folder().join("model.art"), MODEL).expect("model recipe");
        std::fs::write(place.folder().join("rock.py"), "pass").expect("script");
        let model = place.asset("models/rock.glb");
        std::fs::write(&model, "baked").expect("output");
        let stamp = Stamp {
            inputs: Stamp::hashes(&place, &["art/model.art".into(), "art/rock.py".into()])
                .expect("inputs"),
            outputs: Stamp::hashes(&place, &["assets/models/rock.glb".into()]).expect("output"),
        };
        stamp.write(&place, "model").expect("stamp");
        assert_eq!(
            art(&check),
            Ok(json!([{"recipe": "model", "state": "fresh"}]))
        );

        std::fs::write(place.folder().join("sheet.art"), SHEET).expect("sheet recipe");
        let tool = from_arguments(
            json!({"action": "status", "check": true, "recipes": ["model"]})
                .as_object()
                .expect("arguments")
                .clone(),
            Some(&place.project.join(Project::FILE)),
            Duration::ZERO,
        )
        .expect("tool");
        assert!(art(&tool).is_ok(), "only the model was requested");
        std::fs::write(place.folder().join("rock.py"), "# changed").expect("edit");
        let failure = art(&check).expect_err("two recipes to build");
        assert_eq!(failure.code, codes::ART_STALE.as_str());
        assert!(failure.message.contains("model (stale)"));
        assert!(failure.message.contains("sheet (unbuilt)"));
        assert_eq!(
            art(&status).expect("states")[0]["changed"],
            json!(["art/rock.py"])
        );
        std::fs::write(&model, "painted").expect("hand edit");
        let failure = art(&tool).expect_err("edited output");
        assert_eq!(failure.code, codes::ART_STALE.as_str());
        assert!(failure.message.contains("model (edited)"));
        let failure = build_all(&place, &[], false, Duration::ZERO).expect_err("refused");
        assert_eq!(failure.code, codes::ART_EDITED.as_str());
        assert_eq!(std::fs::read_to_string(&model).expect("kept"), "painted");
        let _ = std::fs::remove_dir_all(&place.project);
    }

    #[test]
    #[cfg_attr(gg_skip_blender_tests, ignore = "GG_SKIP_BLENDER_TESTS is set")]
    fn a_script_that_skips_an_output_cannot_stamp_the_previous_one() {
        let test = "a_script_that_skips_an_output_cannot_stamp_the_previous_one";
        if !gg_art::test_runs(
            test,
            "GG_SKIP_BLENDER_TESTS",
            gg_art::blender::Blender::find,
        ) {
            return;
        }
        let place = project("missing-write");
        std::fs::create_dir_all(place.folder()).unwrap();
        let recipe = MODEL.replace("rock.glb", "rock.txt");
        std::fs::write(place.recipe("model").unwrap(), recipe).unwrap();
        let script = place.folder().join("rock.py");
        let first = r#"from pathlib import Path
out = Path(args["assets"]) / "models" / "rock.txt"
assert out == Path(args["writes"][0])
out.write_text("original")
"#;
        std::fs::write(&script, first).unwrap();
        let mut worker = Worker {
            record: Some(worker::start(Some(test)).expect("started")),
            started: true,
        };
        let stop = AtomicBool::new(false);
        let done = Mutex::new(false);
        let mut build = || {
            build_one(
                &place,
                "model",
                false,
                &mut worker,
                &mut None,
                Duration::from_secs(60),
                Some(Shutdown {
                    stop: &stop,
                    done: &done,
                    digest: &Cell::new(None),
                }),
            )
        };
        let original = build();
        let stamp = Stamp::read(&place, "model").unwrap();
        std::fs::write(&script, "pass").unwrap();
        let missing = build();
        // A watcher detached during a long script must leave the last build in place too.
        std::fs::write(&script, first.replace("original", "late")).unwrap();
        stop.store(true, Ordering::Release);
        let cancelled = build();
        worker.done().expect("stopped");
        assert_eq!(
            original.unwrap()["outputs"],
            json!(["assets/models/rock.txt"])
        );
        assert_eq!(cancelled.unwrap()["state"], "cancelled");
        assert_eq!(missing.unwrap_err().code, codes::ART_UNWRITTEN.as_str());
        assert_eq!(
            std::fs::read_to_string(place.asset("models/rock.txt")).unwrap(),
            "original"
        );
        assert_eq!(Stamp::read(&place, "model").unwrap(), stamp);
        assert!(matches!(
            recipe::status(&place, "model"),
            Ok(recipe::State::Stale { .. })
        ));
        let _ = std::fs::remove_dir_all(&place.project);
    }

    /// No app is needed to exercise the publication checks on every CI host.
    #[test]
    fn publication_protects_concurrent_saves_and_rejects_an_obsolete_build() {
        use std::fs;
        let place = project("publish");
        fs::create_dir_all(place.folder()).unwrap();
        fs::write(place.recipe("model").unwrap(), MODEL).unwrap();
        let script = place.folder().join("rock.py");
        fs::write(&script, "first").unwrap();
        let (recipe, inputs) = place.build_inputs("model").unwrap();
        let model = place.asset("models/rock.glb");
        let make = |text| {
            let mut draft = staging::Draft::new(&place, "model", &recipe).unwrap();
            let out = draft.assets.join("models/rock.glb");
            fs::write(&out, text).unwrap();
            draft.record(&out, "script").unwrap();
            draft
        };
        let first = make("first");
        let slower = make("second");
        first.publish(inputs.clone(), false).unwrap();
        let code = |result: Result<Vec<String>, Failure>| result.unwrap_err().code;
        let edited = codes::ART_EDITED.as_str();
        assert_eq!(code(slower.publish(inputs.clone(), true)), edited);
        let stamp = place.stamp("model").unwrap();
        let previous = fs::read(&stamp).unwrap();

        let obsolete = make("obsolete");
        fs::write(&script, "second").unwrap();
        assert_eq!(
            code(obsolete.publish(inputs, false)),
            codes::ART_STALE.as_str()
        );
        assert_eq!(fs::read_to_string(&model).unwrap(), "first");
        let (_, inputs) = place.build_inputs("model").unwrap();
        for force in [false, true] {
            fs::write(&model, "first").unwrap();
            let pending = make("second");
            fs::write(&model, "painted").unwrap();
            assert_eq!(code(pending.publish(inputs.clone(), force)), edited);
            assert_eq!(fs::read_to_string(&model).unwrap(), "painted");
            assert_eq!(fs::read(&stamp).unwrap(), previous);
        }
        fs::write(&stamp, "{").unwrap();
        for force in [false, true] {
            let err = build_all(&place, &[], force, Duration::ZERO).unwrap_err();
            assert_eq!(err.code, gg_art::codes::RECIPE_READ.as_str());
        }
        fs::remove_file(&stamp).unwrap();
        assert_eq!(
            code(make("new").publish(inputs, false)),
            edited,
            "unstamped art"
        );
        assert_eq!(fs::read_to_string(&model).unwrap(), "painted");
        let _ = fs::remove_dir_all(&place.project);
    }

    #[test]
    fn a_bake_queues_saves_during_its_run_and_changes_to_its_dependents() {
        let place = project("queue");
        let mut recipes = RecipeWatch::new(place.clone());
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        std::fs::create_dir_all(place.folder()).expect("first art in the project");
        std::fs::write(place.folder().join("model.art"), MODEL).expect("model recipe");
        std::fs::write(place.folder().join("sheet.art"), SHEET).expect("sheet recipe");
        let script = place.folder().join("rock.py");
        let model = place.asset("models/rock.glb");
        std::fs::write(&script, "pass").expect("script");
        assert_eq!(recipes.ready(at(0)), None);
        assert_eq!(recipes.ready(at(300)).as_deref(), Some("model"));
        assert_eq!(recipes.ready(at(300)).as_deref(), Some("sheet"));
        assert_eq!(recipes.ready(at(600)), None);

        std::fs::write(&script, "# change").expect("first save");
        assert_eq!(recipes.ready(at(700)), None);
        assert_eq!(recipes.ready(at(1000)).as_deref(), Some("model"));
        // The script changes again while Blender is busy. Its output feeds the sheet.
        std::fs::write(&script, "# changed again").expect("second save");
        std::fs::write(&model, "a new model").expect("output");
        let removed = place.folder().join("temporary.art");
        std::fs::write(&removed, SHEET).expect("another recipe");
        assert_eq!(recipes.ready(at(6000)), None);
        std::fs::remove_file(removed).expect("removed before building");
        std::fs::write(&model, "a newer model").expect("another save");
        assert_eq!(recipes.ready(at(6200)), None);
        assert_eq!(recipes.ready(at(6300)).as_deref(), Some("model"));
        assert_eq!(recipes.ready(at(6499)), None);
        assert_eq!(recipes.ready(at(6500)).as_deref(), Some("sheet"));
        assert_eq!(recipes.ready(at(7000)), None);
        let _ = std::fs::remove_dir_all(&place.project);
    }

    /// Dropping [`ArtWatch`] signals the watcher thread to stop and joins it promptly.
    #[test]
    fn art_watch_stops_and_joins_on_drop() {
        let dir = std::env::temp_dir().join(format!("gg-art-watch-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art")).expect("a project");
        let project = "(\n    game: \"fixture\",\n    assets: \".\",\n    scenes: [\n        \
                       \"scenes\",\n    ],\n    start: \"scenes/main.ron\",\n)\n";
        std::fs::write(dir.join("project.ron"), project).expect("a manifest");
        let watcher = watch(dir.clone(), |_, _| {});
        thread::sleep(Duration::from_millis(20));
        let start = Instant::now();
        drop(watcher);
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "watcher join took {:?}",
            start.elapsed()
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Dropping [`ArtWatch`] detaches after [`WATCH_STOP_TIMEOUT`] when the watcher thread is
    /// blocked in a build.
    #[test]
    fn art_watch_drop_detaches_when_thread_is_blocked() {
        let stop = Arc::new(AtomicBool::new(false));
        let done = Arc::new((Mutex::new(false), Condvar::new()));
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let waiting = Arc::clone(&release);
        let exiting = Arc::clone(&done);
        let thread = thread::spawn(move || {
            let _done = WatcherDone(exiting);
            let (lock, cvar) = &*waiting;
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let _guard = cvar
                .wait_timeout_while(guard, Duration::from_secs(30), |go| !*go)
                .unwrap_or_else(PoisonError::into_inner);
        });
        let watcher = ArtWatch {
            stop: Arc::clone(&stop),
            done: Arc::clone(&done),
            thread: Some(thread),
        };
        let start = Instant::now();
        drop(watcher);
        let elapsed = start.elapsed();
        assert!(stop.load(Ordering::Acquire));
        assert!(
            elapsed < Duration::from_secs(2),
            "drop hung on blocked watcher thread: {elapsed:?}"
        );
        let (lock, cvar) = &*release;
        *lock.lock().unwrap_or_else(PoisonError::into_inner) = true;
        cvar.notify_all();
    }

    /// `build_all_until` stops before building recipes once `stop` is set.
    #[test]
    fn build_all_stops_when_flag_is_set() {
        let dir = std::env::temp_dir().join(format!("gg-art-build-stop-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("art")).expect("a project");
        let project = "(\n    game: \"fixture\",\n    assets: \".\",\n    scenes: [\n        \
                       \"scenes\",\n    ],\n    start: \"scenes/main.ron\",\n)\n";
        std::fs::write(dir.join("project.ron"), project).expect("a manifest");
        let place = Place::of(&dir).expect("a place");
        let stop = AtomicBool::new(true);
        let built = build_all_until(
            &place,
            &["missing".to_owned()],
            false,
            Duration::from_secs(5),
            Some(Shutdown {
                stop: &stop,
                done: &Mutex::new(false),
                digest: &Cell::new(None),
            }),
        )
        .expect("stopped before reading missing recipe");
        assert_eq!(built, json!([]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// `from_arguments` rejects wrong-typed fields, unknown keys, and values outside the schema's
    /// bounds (`directions: 0`, `alpha: 0`, `colors`/`normals` outside `1..=256`).
    #[test]
    fn from_arguments_rejects_wrong_types_unknown_keys_and_out_of_range_values() {
        let arguments = |value: Value| value.as_object().expect("an object").clone();
        let manifest = Path::new("project.ron");

        let valid = from_arguments(
            arguments(json!({
                "action": "bake",
                "models": ["a.glb"],
                "sheet": "sheets/rock",
                "look": "iso",
                "tile": 1.5,
                "directions": 1,
                "gutter": 0,
                "columns": 2,
                "shadow": false,
            })),
            None,
            Duration::from_secs(10),
        );
        assert!(matches!(
            valid,
            Ok(Art::Bake(Baking {
                directions: Some(1),
                shadow: false,
                ..
            }))
        ));
        let valid_pixel = from_arguments(
            arguments(json!({
                "action": "pixel",
                "sheet": "sheets/rock",
                "alpha": 1,
                "colors": 256,
                "outline": "#112233",
                "normals": 1,
                "exact": false,
            })),
            None,
            Duration::from_secs(10),
        );
        assert!(matches!(
            valid_pixel,
            Ok(Art::Pixel {
                passes: Passes {
                    alpha: Some(1),
                    colors: Some(256),
                    normals: Some(1),
                    exact: false,
                    ..
                },
                ..
            })
        ));

        for wrong in [
            // Wrong-typed fields across actions.
            json!({"action": "up", "tag": 123}),
            json!({"action": "run", "code": "x", "file": 123}),
            json!({"action": "run", "file": "a.py", "code": 123}),
            json!({"action": "run", "code": "x", "keep": "true"}),
            json!({"action": "look", "name": 42}),
            json!({"action": "bake", "models": ["a.glb"], "sheet": "s", "look": "iso", "shadow": "false"}),
            json!({"action": "build", "force": "yes"}),
            json!({"action": "status", "check": "yes"}),
            json!({"action": "craft", "app": "anicraft", "list": "commands", "filter": 7}),
            json!({"action": "craft", "app": "anicraft", "steps": "not-array"}),
            json!({"action": "craft", "app": "anicraft", "list": 42}),
            json!({"action": "pixel", "sheet": "s", "outline": 99}),
            json!({"action": "pixel", "sheet": "s", "exact": "false"}),
            json!({"action": "pixel", "pictures": ["a.png"], "sheet": 42}),
            // Out-of-range bounds matching schema `minimum`/`maximum`.
            json!({"action": "bake", "models": ["a.glb"], "sheet": "s", "look": "iso", "directions": 0}),
            json!({"action": "pixel", "sheet": "s", "alpha": 0}),
            json!({"action": "pixel", "sheet": "s", "alpha": 256}),
            json!({"action": "pixel", "sheet": "s", "colors": 0}),
            json!({"action": "pixel", "sheet": "s", "colors": 257}),
            json!({"action": "pixel", "sheet": "s", "normals": 0}),
            json!({"action": "pixel", "sheet": "s", "normals": 257}),
            // Unknown keys and stray keys from other actions (including `null` values).
            json!({"action": "ls", "unknown": 1}),
            json!({"action": "ls", "unknown": null}),
            json!({"action": "up", "bogus": true}),
            json!({"action": "status", "bogus": 1}),
            json!({"action": "build", "bogus": 1}),
            json!({"action": "craft", "app": "anicraft", "list": "tools", "filter": "draw"}),
            json!({"action": "pixel", "sheet": "s", "bogus": "x"}),
        ] {
            let err = from_arguments(
                arguments(wrong.clone()),
                Some(manifest),
                Duration::from_secs(10),
            )
            .expect_err(&format!("must reject {wrong}"));
            assert_eq!(
                err.code,
                codes::GG_ARGS.as_str(),
                "{wrong}: {}",
                err.message
            );
        }

        // Unknown keys on `status`/`build` fail with `gg.args` even outside a project.
        for outside in [
            json!({"action": "status", "bogus": 1}),
            json!({"action": "build", "bogus": 1}),
            json!({"action": "look", "bogus": 1}),
        ] {
            let err = from_arguments(arguments(outside.clone()), None, Duration::from_secs(10))
                .expect_err(&format!("must reject {outside}"));
            assert_eq!(
                err.code,
                codes::GG_ARGS.as_str(),
                "{outside}: {}",
                err.message
            );
        }
    }
}
