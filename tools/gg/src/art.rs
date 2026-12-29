//! `gg art`: models and pixel art from text, sheets, recipes, looks and the Craft apps (ARCHITECTURE.md's Art). The work is gg-art's; this module parses and shows
//! it, for the command and `gg mcp`'s `art` tool alike.
//!
//! The tool's arguments are defined once, here: [`properties`] lists them, [`from_arguments`]
//! reads them, and [`parse`] makes the command's arguments into them.

mod pieces;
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

use gg_api::asset::{AssetId, AssetKind, Meta, reached};
use gg_api::{Failure, Look, Project, Sheet};
use gg_art::cells::{self, Layout, Moved};
use gg_art::compare;
use gg_art::craft::{self, App, Roots, Session, Step};
use gg_art::draw::Drawing;
use gg_art::font;
use gg_art::lineup;
use gg_art::lint;
use gg_art::pixel::{self, Passes};
use gg_art::recipe::{self, Found, Frame, Place, Recipe, Stamp};
use gg_art::style;
use gg_art::trim;
use gg_art::view::{self, Joins, Viewing};
use serde_json::{Map, Value, json};

use crate::codes;
use crate::{Parsed, bad, build, ship};

/// How long a Craft app's session waits for each answer, unless given `--timeout`.
const CRAFT_TIMEOUT_S: u64 = 300;

/// What `gg art` does.
#[derive(Debug)]
pub enum Art {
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
    /// Makes `.model` files' models and shows them from all round and moving, with what their
    /// artist should know.
    Model {
        models: Vec<PathBuf>,
        /// The look whose colors, light and scale they're shown in.
        look: String,
        /// The clips shown, all if it's `all` alone. If empty, all of a few, or [`USUAL`] of more.
        clips: Vec<String>,
        viewing: Viewing,
        /// The project's manifest, whose asset root has the look and whose engine has the cooker.
        manifest: Option<PathBuf>,
    },
    /// Shows the letters that `.font` files draw, at the sizes games use.
    Font(font::Showing),
    /// Shows art as a player sees it, and measures it.
    View(Viewing),
    /// Measures how far each of `ours` is from the piece of its name in `theirs`, and draws both.
    Compare {
        ours: Vec<PathBuf>,
        theirs: Vec<PathBuf>,
        dress: Dress,
        out: PathBuf,
        manifest: Option<PathBuf>,
    },
    /// Measures how a set of pieces looks, beside `like`'s if any are given.
    Style {
        pictures: Vec<PathBuf>,
        like: Vec<PathBuf>,
        dress: Dress,
        manifest: Option<PathBuf>,
    },
    /// Lays pairs of `ours` and `theirs` out in a chance order, without names, for a judge.
    Lineup {
        ours: Vec<PathBuf>,
        theirs: Vec<PathBuf>,
        dress: Dress,
        /// What the order comes from, if not chance.
        seed: Option<u64>,
        out: PathBuf,
        manifest: Option<PathBuf>,
    },
    /// Marks a judge's answers, such as `1A`, by the lineup's key.
    Mark { key: PathBuf, answers: Vec<String> },
    /// Runs pixel-art passes over the sheets at `sheet`, a path without extension, and
    /// `pictures`.
    Pixel {
        passes: Passes,
        sheet: Option<PathBuf>,
        pictures: Vec<PathBuf>,
    },
}

/// How models among a set's pieces are drawn, as [`pieces::Maker`] takes it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dress {
    pub look: Option<String>,
    pub tile: Option<f32>,
}

impl Dress {
    fn maker<'a>(&'a self, manifest: Option<&'a Path>) -> pieces::Maker<'a> {
        pieces::Maker {
            look: self.look.as_deref(),
            tile: self.tile,
            manifest,
        }
    }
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
    /// The clips drawn, by name and in this order, or all if empty.
    pub clips: Vec<String>,
    /// Whether models stand, a cell each, their clips left out.
    pub still: bool,
    pub gutter: u32,
    pub columns: u32,
    /// Whether a shadow sheet is drawn, from the look's light.
    pub shadow: bool,
    /// How many times the look's pixels a metre it's drawn at. More than 1 leaves out the ink.
    pub fine: u32,
    /// The project's manifest, whose asset root has the look and whose engine has the cooker.
    pub manifest: Option<PathBuf>,
}

const USAGE: &str = "art look [NAME] | art bake MODEL... --sheet PATH --look NAME [--tile M | --strip M] [--directions \
                     N] [--front DEGREES] [--rate N] [--clips NAME,... | --still] [--gutter PX] [--columns N] [--no-shadow] [--fine N] | art lint MODEL... | art \
                     status [RECIPE...] [--check] | art build [RECIPE...] [--force] \
                     | art craft APP tools|commands [FILTER]|call TOOL [JSON]|run STEPS.json [--images DIR] \
                     [--timeout S] | art draw FILE.px... [--sheet PATH] [--over PNG] [--scale X] \
                     [--joins dual|sides] [--out PNG] | art model FILE.model... [--look NAME] [--clips NAME,...|all] [--over PNG] \
                     [--scale X] [--out PNG] | art font [FONT...] [--words TEXT] [--over PNG] [--out PNG] | art view \
                     PICTURE... [--over PNG] [--scale X] [--joins dual|sides] [--repeats] [--out PNG] | art compare OURS... --to THEIRS... \
                     [--look NAME [--tile M]] [--out PNG] | art style PICTURE... [--like PICTURE...] \
                     [--look NAME [--tile M]] \
                     | art lineup OURS... --among THEIRS... --out PNG [--seed N] \
                     [--look NAME [--tile M]] | art lineup --key FILE --answers 1A,2B,... | art pixel [PICTURE...] [--sheet PATH] [--alpha N|none] \
                     [--colors N] [--outline #RRGGBB] [--normals N] [--inexact]";

/// How a `gg art` option's value becomes the `art` tool's argument.
#[derive(Clone, Copy)]
enum Given {
    Text,
    /// Every argument up to the next option, as a list.
    Texts,
    /// A number, or else the text, which [`from_arguments`] refuses as a number.
    Number,
    /// As `Number`, or `none` for null.
    NumberOrNone,
    /// A switch, which gives this.
    Switch(bool),
}

/// Each action's options: the action, the flag, and the `art` tool's argument it gives.
const OPTIONS: [(&str, &str, &str, Given); 54] = [
    ("bake", "--sheet", "sheet", Given::Text),
    ("bake", "--look", "look", Given::Text),
    ("bake", "--tile", "tile", Given::Number),
    ("bake", "--strip", "strip", Given::Number),
    ("bake", "--directions", "directions", Given::Number),
    ("bake", "--front", "front", Given::Number),
    ("bake", "--rate", "rate", Given::Number),
    ("bake", "--clips", "clips", Given::Text),
    ("bake", "--still", "still", Given::Switch(true)),
    ("bake", "--gutter", "gutter", Given::Number),
    ("bake", "--columns", "columns", Given::Number),
    ("bake", "--no-shadow", "shadow", Given::Switch(false)),
    ("bake", "--fine", "fine", Given::Number),
    ("status", "--check", "check", Given::Switch(true)),
    ("build", "--force", "force", Given::Switch(true)),
    ("craft", "--timeout", "timeout_s", Given::Number),
    ("draw", "--sheet", "sheet", Given::Text),
    ("draw", "--over", "over", Given::Text),
    ("draw", "--scale", "scale", Given::Number),
    ("draw", "--joins", "joins", Given::Text),
    ("draw", "--out", "out", Given::Text),
    ("model", "--look", "look", Given::Text),
    ("model", "--clips", "clips", Given::Text),
    ("model", "--over", "over", Given::Text),
    ("model", "--scale", "scale", Given::Number),
    ("model", "--out", "out", Given::Text),
    ("font", "--words", "words", Given::Text),
    ("font", "--over", "over", Given::Text),
    ("font", "--out", "out", Given::Text),
    ("view", "--over", "over", Given::Text),
    ("view", "--scale", "scale", Given::Number),
    ("view", "--joins", "joins", Given::Text),
    ("view", "--repeats", "repeats", Given::Switch(true)),
    ("view", "--out", "out", Given::Text),
    ("compare", "--to", "to", Given::Texts),
    ("compare", "--look", "look", Given::Text),
    ("compare", "--tile", "tile", Given::Number),
    ("compare", "--out", "out", Given::Text),
    ("style", "--like", "like", Given::Texts),
    ("style", "--look", "look", Given::Text),
    ("style", "--tile", "tile", Given::Number),
    ("lineup", "--among", "among", Given::Texts),
    ("lineup", "--look", "look", Given::Text),
    ("lineup", "--tile", "tile", Given::Number),
    ("lineup", "--seed", "seed", Given::Number),
    ("lineup", "--out", "out", Given::Text),
    ("lineup", "--key", "key", Given::Text),
    ("lineup", "--answers", "answers", Given::Text),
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
        ("ls" | "up" | "run" | "look" | "pixel" | "lineup" | "font", []) => {}
        ("look", [name]) => put("name", json!(name)),
        ("bake" | "lint" | "model", models) => put("models", json!(models)),
        ("status" | "build", recipes) => put("recipes", json!(recipes)),
        ("draw", drawings) => put("drawings", json!(drawings)),
        ("font", fonts) => put("fonts", json!(fonts)),
        ("pixel" | "view" | "compare" | "style" | "lineup", pictures) => {
            put("pictures", json!(pictures))
        }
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
        ("look", _) => return Err(bad(format!("it's `gg {USAGE}`"))),
        (other, _) => {
            return Err(bad(format!(
                "there's no `gg art {other}`: it's `gg {USAGE}`"
            )));
        }
    }
    for &(_, flag, name, given) in OPTIONS.iter().filter(|(of, ..)| *of == action) {
        let value = match given {
            Given::Switch(on) => parsed.switch(flag).then(|| json!(on)),
            Given::Texts => Some(parsed.values(flag))
                .filter(|texts| !texts.is_empty())
                .map(|texts| json!(texts)),
            _ => parsed.value(flag).map(|text| match given {
                Given::NumberOrNone if text == "none" => Value::Null,
                Given::Number | Given::NumberOrNone => number(&text),
                _ => json!(text),
            }),
        };
        if let Some(value) = value {
            put(name, value);
        }
    }
    let manifest = match action {
        "look" | "bake" | "draw" | "model" | "status" | "build" | "craft" | "compare" | "style"
        | "lineup" => parsed.scope()?,
        _ => None,
    };
    let manifest = manifest.map(|scope| scope.manifest);
    let images = (action == "craft").then(|| parsed.value("--images"));
    let mut art = from_arguments(arguments, manifest.as_deref())?;
    if let Art::Craft { images: saved, .. } = &mut art {
        *saved = images.flatten().map(PathBuf::from);
    }
    Ok(art)
}

/// The schema of the `art` tool's arguments: those [`from_arguments`] reads, which [`OPTIONS`] and
/// [`parse`] give from the command's.
pub fn properties() -> Value {
    let mut properties = json!({
        "action": {"type": "string", "enum": ["look", "bake", "lint", "status", "build", "craft", "draw", "model", "font", "view", "compare", "style", "lineup", "pixel"]},
        "timeout_s": {"type": "integer", "minimum": 1, "description": "Seconds each answer of a Craft app may take (300)"},
        "name": {"type": "string", "description": "A look's name"},
        "models": {"type": "array", "items": {"type": "string"}, "description": "Models' paths: glTF, or `.model` files, which `model` takes alone"},
        "sheet": {"type": "string", "description": "The sheets' path, without extension"},
        "look": {"type": "string", "description": "The look to bake in, or to show models in (side)"},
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
        "pictures": {"type": "array", "items": {"type": "string"}, "description": "PNGs' paths, taken as colors; to view, sheets' paths too; to compare, style or line up, `.px` files, models and folders as well"},
        "over": {"type": "string", "description": "A PNG of the game to view art on, such as a capture"},
        "scale": {"type": "number", "description": "The game's screen pixels a pixel of the art takes (1, or 3 for pixel art)"},
        "joins": {"type": "string", "enum": ["dual", "sides"], "description": "How a viewed tile set's pieces join (dual)"},
        "out": {"type": "string", "description": "Where the view, comparison or lineup goes, a PNG"},
        "alpha": {"type": ["integer", "null"], "minimum": 1, "maximum": 255},
        "colors": {"type": "integer", "minimum": 1, "maximum": 256},
        "outline": {"type": "string", "description": "#rrggbb"},
        "normals": {"type": "integer", "minimum": 1, "maximum": 256},
        "exact": {"type": "boolean", "description": "Mark them exact in their ID files (true)"},
    });
    // Apart, as one `json!` holds no more.
    properties["fine"] = json!({"type": "integer", "minimum": 1, "maximum": 32, "description": "Times the look's pixels a metre, without ink, to pose pixel art (1)"});
    properties["clips"] = json!({"type": "string", "description": "The models' clips to draw, by name with commas between, as `idle,run`. All to bake. To show, `all`, or idle, walk and run of more than 6"});
    properties["still"] = json!({"type": "boolean", "description": "Bake models standing, a cell each, their clips left out (false)"});
    properties["repeats"] = json!({"type": "boolean", "description": "Whether the pictures to view are ground that repeats, though no sheet says so (false)"});
    properties["to"] = json!({"type": "array", "items": {"type": "string"}, "description": "The pieces `compare`'s `pictures` are held to, by name"});
    properties["like"] = json!({"type": "array", "items": {"type": "string"}, "description": "The pieces whose style `style`'s `pictures` are held to"});
    properties["among"] = json!({"type": "array", "items": {"type": "string"}, "description": "The pieces `lineup` hides `pictures` among, by name"});
    properties["seed"] = json!({"type": "integer", "minimum": 0, "description": "What a lineup's order comes from (chance)"});
    properties["key"] =
        json!({"type": "string", "description": "A lineup's key, to mark `answers` by"});
    properties["answers"] = json!({"type": "string", "description": "Which of each numbered pair a judge took for `pictures`, as `1A,2B`"});
    properties["fonts"] = json!({"type": "array", "items": {"type": "string"}, "description": "`.font` files, or the engine's fonts by name, as `gg:round` (all of those)"});
    properties["words"] =
        json!({"type": "string", "description": "What `font` sets large, in each font"});
    properties["drawings"] = json!({"type": "array", "items": {"type": "string"}, "description": "Pixel art's `.px` files"});
    properties
}

/// `gg mcp`'s `art` tool's arguments as an [`Art`], with `manifest` the project `gg mcp` serves.
///
/// Fails with `gg.args` for arguments the tool doesn't take.
pub fn from_arguments(
    mut arguments: Map<String, Value>,
    manifest: Option<&Path>,
) -> Result<Art, Failure> {
    let action = match take(&mut arguments, "action") {
        Some(Value::String(action)) => action,
        _ => {
            let message = "`action` is one of `look`, `bake`, `lint`, `status`, \
                           `build`, `craft`, `draw`, `model`, `font`, `view`, `compare`, `style`, \
                           `lineup` and `pixel`";
            return Err(bad(message.to_owned()));
        }
    };
    let art = match action.as_str() {
        "look" => {
            let name = optional_string(take(&mut arguments, "name"), "name")?;
            no_extra(&arguments)?;
            Art::Look {
                name,
                assets: assets(manifest)?,
            }
        }
        "bake" => {
            let clips = listed(take(&mut arguments, "clips"), "clips")?;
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
                clips,
                still: optional_bool(take(&mut arguments, "still"), "still", false)?,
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
            no_extra(&arguments)?;
            Art::Build {
                names,
                force,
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
        "draw" | "model" | "view" => {
            let drawing = action == "draw";
            let named = match action.as_str() {
                "draw" => "drawings",
                "model" => "models",
                _ => "pictures",
            };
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
                    let first = pictures.first().map(PathBuf::as_path);
                    let name = first.and_then(Path::file_stem).unwrap_or_default();
                    previews("views", first)?.join(format!("{}.png", name.to_string_lossy()))
                }
            };
            let over = optional_string(take(&mut arguments, "over"), "over")?.map(PathBuf::from);
            let repeats = action == "view"
                && optional_bool(take(&mut arguments, "repeats"), "repeats", false)?;
            let viewing = |pictures| Viewing {
                pictures,
                round: Vec::new(),
                sets: Vec::new(),
                repeats,
                over,
                scale,
                joins,
                out,
            };
            let manifest = manifest.map(Path::to_path_buf);
            match action.as_str() {
                "draw" => Art::Draw {
                    drawings: pictures,
                    sheet: sheet.map(PathBuf::from),
                    viewing: viewing(Vec::new()),
                    manifest,
                },
                "model" => Art::Model {
                    models: pictures,
                    look: optional_string(take(&mut arguments, "look"), "look")?
                        .unwrap_or_else(|| "side".to_owned()),
                    clips: listed(take(&mut arguments, "clips"), "clips")?,
                    viewing: viewing(Vec::new()),
                    manifest,
                },
                _ => Art::View(viewing(pictures)),
            }
        }
        "font" => {
            let fonts = match arguments.contains_key("fonts") {
                true => paths(take(&mut arguments, "fonts"), "fonts")?,
                false => font::own().map(PathBuf::from).collect(),
            };
            let out = match optional_string(take(&mut arguments, "out"), "out")? {
                Some(out) => PathBuf::from(out),
                None => {
                    // By the first font's name. A colon, as in `gg:round`, isn't one of a file's.
                    let first = fonts.first().and_then(|path| path.file_stem());
                    let name = first.unwrap_or_default().to_string_lossy();
                    let file = format!("{}.font.png", name.replace(':', "_"));
                    previews("views", fonts.first().map(PathBuf::as_path))?.join(file)
                }
            };
            Art::Font(font::Showing {
                fonts,
                words: optional_string(take(&mut arguments, "words"), "words")?,
                over: optional_string(take(&mut arguments, "over"), "over")?.map(PathBuf::from),
                out,
            })
        }
        "lineup" if arguments.contains_key("key") => Art::Mark {
            key: PathBuf::from(required_string(
                take(&mut arguments, "key"),
                "key",
                "lineup",
            )?),
            answers: listed(take(&mut arguments, "answers"), "answers")?,
        },
        "compare" | "style" | "lineup" => {
            let pictures = paths(take(&mut arguments, "pictures"), "pictures")?;
            let tile = take(&mut arguments, "tile")
                .map(|value| {
                    (value.as_f64().map(|side| side as f32))
                        .filter(|side| side.is_finite() && *side > 0.0)
                        .ok_or_else(|| bad(format!("`tile` is metres above 0, not {value}")))
                })
                .transpose()?;
            let dress = Dress {
                look: optional_string(take(&mut arguments, "look"), "look")?,
                tile,
            };
            let out = optional_string(take(&mut arguments, "out"), "out")?.map(PathBuf::from);
            let manifest = manifest.map(Path::to_path_buf);
            match action.as_str() {
                "compare" => Art::Compare {
                    theirs: paths(take(&mut arguments, "to"), "to")?,
                    out: match out {
                        Some(out) => out,
                        None => {
                            let first = pictures.first().map(PathBuf::as_path);
                            let name = first.and_then(Path::file_stem).unwrap_or_default();
                            let file = format!("{}.compared.png", name.to_string_lossy());
                            previews("views", first)?.join(file)
                        }
                    },
                    ours: pictures,
                    dress,
                    manifest,
                },
                "style" => {
                    let like = match take(&mut arguments, "like") {
                        Some(like) => paths(Some(like), "like")?,
                        None => Vec::new(),
                    };
                    if out.is_some() {
                        return Err(bad("`style` draws nothing, so it takes no `out`".to_owned()));
                    }
                    Art::Style {
                        pictures,
                        like,
                        dress,
                        manifest,
                    }
                }
                _ => Art::Lineup {
                    ours: pictures,
                    theirs: paths(take(&mut arguments, "among"), "among")?,
                    dress,
                    seed: take(&mut arguments, "seed")
                        .map(|seed| {
                            let message = format!("`seed` is a whole number, not {seed}");
                            seed.as_u64().ok_or_else(|| bad(message))
                        })
                        .transpose()?,
                    out: out.ok_or_else(|| bad("`lineup` takes `out`, a PNG".to_owned()))?,
                    manifest,
                },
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
            let message = "`action` is one of `look`, `bake`, `lint`, `status`, \
                           `build`, `craft`, `draw`, `model`, `font`, `view`, `compare`, `style`, \
                           `lineup` and `pixel`";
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

/// Names with commas between.
fn listed(value: Option<Value>, name: &str) -> Result<Vec<String>, Failure> {
    let names = optional_string(value, name)?.unwrap_or_default();
    let names = names.split(',').map(str::trim);
    Ok(names
        .filter(|name| !name.is_empty())
        .map(str::to_owned)
        .collect())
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
            let mut line = bake(baking, &Cooker::of(dir)?, &assets)?;
            line["trimmed"] = json!(trim::trim(&baking.sheet)?);
            line["ids"] = json!(identified(&line, &assets)?);
            Ok(line)
        }
        Art::Draw {
            drawings,
            sheet,
            viewing,
            manifest,
        } => draw(drawings, sheet.as_deref(), viewing, manifest.as_deref()),
        Art::Model {
            models,
            look,
            clips,
            viewing,
            manifest,
        } => model(models, look, clips, viewing, manifest.as_deref()),
        Art::Font(showing) => {
            Ok(serde_json::to_value(font::show(showing)?).expect("a specimen serializes"))
        }
        Art::View(viewing) => {
            Ok(serde_json::to_value(view::view(viewing)?).expect("a view serializes"))
        }
        Art::Compare {
            ours,
            theirs,
            dress,
            out,
            manifest,
        } => {
            let maker = dress.maker(manifest.as_deref());
            let [ours, theirs] = maker.both(ours, theirs)?;
            let compared = compare::compare(&ours, &theirs, out)?;
            Ok(serde_json::to_value(compared).expect("a comparison serializes"))
        }
        Art::Style {
            pictures,
            like,
            dress,
            manifest,
        } => {
            let maker = dress.maker(manifest.as_deref());
            let ours = maker.make(pictures)?;
            let theirs = match like.is_empty() {
                true => Vec::new(),
                false => maker.make(like)?,
            };
            let styled = style::style(&ours, &theirs)?;
            Ok(serde_json::to_value(styled).expect("a style serializes"))
        }
        Art::Lineup {
            ours,
            theirs,
            dress,
            seed,
            out,
            manifest,
        } => {
            let maker = dress.maker(manifest.as_deref());
            let [ours, theirs] = maker.both(ours, theirs)?;
            let lined = lineup::lineup(&ours, &theirs, *seed, out)?;
            Ok(serde_json::to_value(lined).expect("a lineup serializes"))
        }
        Art::Mark { key, answers } => {
            Ok(serde_json::to_value(lineup::mark(key, answers)?).expect("marks serialize"))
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
            let states: Vec<Value> = match names.is_empty() {
                true => {
                    let states = place.names()?.into_iter().map(|name| state(&place, &name));
                    states.chain(orphans(&place)?).collect()
                }
                false => {
                    for name in names {
                        recipe::check_name(name)?;
                    }
                    names.iter().map(|name| state(&place, name)).collect()
                }
            };
            let issues: Vec<String> = states.iter().filter_map(issue).collect();
            if *check && !issues.is_empty() {
                let message = format!(
                    "Run `gg art status` to see what needs attention for {}.",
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
        } => build_all(&place_of(manifest.as_deref())?, names, *force),
        Art::Craft {
            app,
            crafting,
            manifest,
            images,
            timeout,
        } => {
            let (mut roots, places) = craft_roots(manifest.as_deref())?;
            let images = match images {
                Some(images) => images.clone(),
                None => gg_art::state_dir()?.join("craft"),
            };
            let evened = images.join("even");
            roots.read.push(evened.clone());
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
                    let mut steps =
                        craft::steps(&serde_json::to_string(steps).expect("JSON"), &places)?;
                    craft::even(&mut steps, &evened)?;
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

/// Whether what [`art`] returned, `done`, has nothing that failed: a recipe among others doesn't stop
/// them.
pub fn passed(done: &Value) -> bool {
    let states = done.as_array().into_iter().flatten();
    let mut states = states.filter_map(|told| told["state"].as_str());
    !states.any(|state| matches!(state, "failed" | "skipped"))
}

/// Recipe `name`'s state in `place`, as `gg art status` tells it: with what its build found wrong while
/// it's fresh, or why it doesn't read.
fn state(place: &Place, name: &str) -> Value {
    let spelled = place.spelled(name);
    let name = spelled.as_deref().unwrap_or(name);
    let state = recipe::status(place, name);
    let found = match &state {
        Ok(recipe::State::Fresh) => Stamp::read(place, name).ok().flatten(),
        _ => None,
    };
    let mut told = match &state {
        Ok(state) => serde_json::to_value(state).expect("a state serializes"),
        Err(failure) => json!({"state": "failed", "error": failure}),
    };
    if let Some(why) = state.as_ref().ok().and_then(|state| why(name, state)) {
        told["why"] = json!(why);
    }
    if let Some(stamp) = found {
        tell(&mut told, &found_now(place, &stamp).0);
    }
    told["recipe"] = json!(name);
    told
}

/// The states of the recipes that are gone and left files.
fn orphans(place: &Place) -> Result<Vec<Value>, Failure> {
    let states = place.orphans()?.into_iter().map(|name| state(place, &name));
    let empty = |told: &Value| told["outputs"].as_array().is_some_and(Vec::is_empty);
    Ok(states.filter(|told| !empty(told)).collect())
}

/// What the build of `stamp` found wrong, with the scenes and prefabs that a sheet of it moved from under
/// and that haven't followed yet, whose findings come whole too.
fn found_now(place: &Place, stamp: &Stamp) -> (Found, Vec<Value>) {
    let live = |sheet: &str| Layout::read(&place.asset(sheet));
    let left = cells::standing(place, &stamp.moved, live);
    let left: Vec<Value> = left.into_iter().map(|(_, finding)| finding).collect();
    (stamp.found.clone().and(&left), left)
}

/// Adds what a build found wrong to what's `told` of its recipe: how many of each code, and the first of
/// them whole.
fn tell(told: &mut Value, found: &Found) {
    if !found.is_empty() {
        told["found"] = json!(found.counts);
        told["findings"] = json!(found.findings);
    }
}

/// Why a recipe of this `state` fails a check, if it does: it isn't fresh, has an outline that's broken,
/// or moved art from under a scene.
fn issue(told: &Value) -> Option<String> {
    let name = told["recipe"].as_str().unwrap_or_default();
    let state = told["state"].as_str().unwrap_or_default();
    if state != "fresh" {
        return Some(match told["error"]["message"].as_str() {
            Some(why) => format!("{name} ({state}: {why})"),
            None => format!("{name} ({state})"),
        });
    }
    let faults = recipe::FAULTS.iter().filter_map(|&code| {
        let count = told["found"][code].as_u64()?;
        Some(format!("{count} {code}"))
    });
    let faults: Vec<String> = faults.collect();
    (!faults.is_empty()).then(|| format!("{name} ({})", faults.join(", ")))
}

/// What to do about recipe `name`'s `state` where its files don't say it.
fn why(name: &str, state: &recipe::State) -> Option<String> {
    let changed = match state {
        recipe::State::Stale { changed } => changed,
        recipe::State::Orphaned { .. } => {
            return Some(format!(
                "its recipe is gone: `gg art build {name}` removes what it left"
            ));
        }
        _ => return None,
    };
    let modules: Vec<_> = (changed.iter())
        .filter_map(|input| input.strip_prefix(recipe::OWN))
        .collect();
    (!modules.is_empty()).then(|| {
        let modules = modules.join(" and ");
        format!("the engine's {modules} changed: build it for what they make now")
    })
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

/// The folder that `gg art` keeps previews in, of `kind` and of the file `of`: one a source folder, so
/// that two projects' files of one name don't replace each other's.
fn previews(kind: &str, of: Option<&Path>) -> Result<PathBuf, Failure> {
    let of = std::path::absolute(of.unwrap_or(Path::new("."))).unwrap_or_default();
    let folder = of.parent().unwrap_or(&of).to_string_lossy();
    let key = gg_sha256::sha256(folder.as_bytes());
    Ok(gg_art::state_dir()?.join(kind).join(&key[..12]))
}

/// Writes an ID file with a fresh ID for each asset of a bake's `line` that has none, under the asset root
/// `assets` where a scan finds it. Returns those it wrote.
fn identified(line: &Value, assets: &Path) -> Result<Vec<PathBuf>, Failure> {
    let root = std::path::absolute(assets).unwrap_or_else(|_| assets.to_path_buf());
    let mut wrote = Vec::new();
    for sheet in line["sheets"].as_array().into_iter().flatten() {
        let path = Path::new(sheet.as_str().unwrap_or_default());
        let id = Meta::path(path);
        let inside = path.strip_prefix(&root).ok();
        let named = inside.map(|path| path.to_string_lossy().replace('\\', "/"));
        let found = named.is_some_and(|path| reached(assets, &path));
        if AssetKind::of(path).is_none() || !found || id.exists() {
            continue;
        }
        std::fs::write(&id, Meta::new(AssetId::draw()).text()).map_err(|error| {
            let message = format!("can't write {}: {error}", id.display());
            Failure::new(codes::ART_COOK, message)
        })?;
        wrote.push(id);
    }
    Ok(wrote)
}

/// The engine checkout gg was built from.
fn own_checkout() -> PathBuf {
    let engine = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    engine.canonicalize().unwrap_or(engine)
}

/// How to run the cooker: cargo's arguments up to the cooker's own, the folder to run cargo in, and
/// where bakes keep each model's cells for the next.
struct Cooker {
    args: Vec<OsString>,
    dir: PathBuf,
    cache: PathBuf,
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
                    args: ship::cooker(engine, &package.root, &package.target, true),
                    dir: dir.to_path_buf(),
                    cache: Self::cache(&package.target),
                });
            }
        }
        let engine = own_checkout();
        if !engine.join("tools/cook/Cargo.toml").is_file() {
            let message = format!(
                "no project's engine to bake with, and no tools/cook in {}, the engine gg was \
                 built from: run gg in a project",
                engine.display()
            );
            return Err(Failure::new(codes::ART_NO_COOKER, message));
        }
        let target = engine.join("target");
        Ok(Self {
            args: ship::cooker(&engine, &engine, &target, true),
            dir: engine,
            cache: Self::cache(&target),
        })
    }

    /// The bakes' folder in target directory `target`.
    fn cache(target: &Path) -> PathBuf {
        target.join("gg").join("bakes")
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
        let kept = sheet.is_some();
        let sheet = match sheet {
            Some(sheet) => sheet.to_path_buf(),
            None => previews("drawn", Some(path))?.join(&*name),
        };
        let clips = made.sheet.clips.iter();
        let wrote = made.write(&sheet)?;
        if kept {
            trim::trim(&sheet)?;
        }
        drawn.push(json!({
            "drawing": path,
            "wrote": wrote,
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

/// Pixels a side of the cells a model is shown from all round in.
const ROUND: u32 = 224;

/// The clips shown of a model with more than [`FEW`], as a body has, where it has them.
const USUAL: [&str; 3] = ["idle", "walk", "run"];
const FEW: usize = 6;

/// Makes each of `models`, `.model` files, and shows it standing from eight sides, then its clips
/// `clips` as look `look` draws them. A flat look, level with no studio and no ink, shows it as drawn
/// alone. Returns what [`view::view`] does, with what each made and what its artist
/// should know, by line.
///
/// # Errors
///
/// - `gg.args`: a file isn't a `.model` file.
/// - `asset.bad_model`: one has a mistake, with its line.
/// - As baking and viewing fail.
fn model(
    models: &[PathBuf],
    look: &str,
    clips: &[String],
    viewing: &Viewing,
    manifest: Option<&Path>,
) -> Result<Value, Failure> {
    let dir = manifest.and_then(Path::parent);
    let assets = assets(manifest)?.unwrap_or_else(|| PathBuf::from("."));
    let seen = Look::find(&assets, look)?;
    // A look that says no front turns its sprites from the right, which shows a model's side alone.
    let facing = (seen.front == 0.0).then_some(-90.0);
    let flat = seen.pitch == 0.0 && seen.studio.is_none() && seen.ink.is_none();
    let cooker = Cooker::of(dir)?;
    let (mut pictures, mut rounds, mut sets) = (Vec::new(), Vec::new(), Vec::new());
    let (mut made, mut findings) = (Vec::new(), Vec::new());
    for path in models {
        let extension = path.extension().and_then(|extension| extension.to_str());
        if extension != Some(recipe::MODEL) {
            return Err(bad(format!("{} isn't a .model file", path.display())));
        }
        let name = path.file_stem().unwrap_or_default().to_string_lossy();
        let folder = previews("modeled", Some(path))?;
        let round = Baking {
            models: vec![path.clone()],
            sheet: match flat {
                true => folder.join(&*name),
                false => folder.join(format!("{name}.round")),
            },
            look: look.to_owned(),
            tile: None,
            strip: None,
            directions: Some(if flat { 1 } else { 8 }),
            front: Some(-90.0),
            rate: None,
            clips: Vec::new(),
            still: true,
            gutter: 0,
            columns: 0,
            shadow: false,
            fine: 1,
            manifest: None,
        };
        let mut extra = vec!["--sets".to_owned(), "tiles".to_owned()];
        if !flat {
            extra.extend(["--fit".to_owned(), ROUND.to_string()]);
        }
        let line = baked(&round, &cooker, &assets, &round.sheet, &extra)?;
        // Pieces that join are drawn as tiles, to lay out as a level.
        let set = line["modeled"][0]["set"].as_str().map(str::to_owned);
        let joins = match set.as_deref() {
            None | Some("several") => None,
            Some("sides") => Some(view::Joins::Sides),
            Some("floor" | "wall") => Some(view::Joins::Whole),
            Some(_) => Some(view::Joins::Dual),
        };
        let mut told = line["modeled"][0].clone();
        if let Some(told) = told.as_object_mut()
            && let Some(Value::Array(found)) = told.remove("findings")
        {
            findings.extend(found);
        }
        if let Some(joins) = joins {
            sets.push((round.sheet, joins));
        } else {
            let has: Vec<&str> = (told["clips"].as_array().into_iter().flatten())
                .filter_map(|clip| clip["name"].as_str())
                .collect();
            if flat && has.is_empty() {
                pictures.push(round.sheet);
                made.push(told);
                continue;
            }
            if !flat {
                rounds.push(round.sheet.clone());
            }
            let shown: Vec<String> = match clips {
                [all] if all == "all" => Vec::new(),
                [] if has.len() > FEW => {
                    let usual = USUAL.iter().filter(|name| has.contains(name));
                    let usual: Vec<String> = usual.map(|name| (*name).to_owned()).collect();
                    match usual.is_empty() {
                        true => has[..FEW].iter().map(|name| (*name).to_owned()).collect(),
                        false => usual,
                    }
                }
                clips => clips.to_vec(),
            };
            if !shown.is_empty() {
                told["shown"] = json!(shown);
            }
            let played = Baking {
                clips: shown,
                still: false,
                sheet: folder.join(&*name),
                directions: Some(1),
                front: facing,
                ..round
            };
            baked(&played, &cooker, &assets, &played.sheet, &[])?;
            pictures.push(played.sheet);
        }
        made.push(told);
    }
    let viewed = view::view(&Viewing {
        pictures,
        round: rounds,
        sets,
        ..viewing.clone()
    })?;
    let mut viewed = serde_json::to_value(viewed).expect("a view serializes");
    let noticed = viewed["findings"].take();
    let noticed = noticed.as_array().into_iter().flatten();
    // Plain colors are what a flat look is for.
    findings.extend((noticed.filter(|told| !(flat && told["code"] == "view.flat"))).cloned());
    viewed["findings"] = Value::Array(findings);
    viewed["modeled"] = Value::Array(made);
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
    let fine = match baking.fine {
        0 | 1 => None,
        times => Some(Look::find(assets, &baking.look)?.pixels_per_metre * times as f32),
    };
    let extra = fine.map(|scale| {
        ["--pixels-per-metre", &scale.to_string(), "--ink", "none"]
            .map(str::to_owned)
            .to_vec()
    });
    let mut extra = extra.unwrap_or_default();
    let sheet = &baking.sheet;
    let mut line = baked(baking, cooker, assets, sheet, &extra)?;
    if fine.is_some() {
        // A drawing it poses picks materials by their own colors. Only those are kept.
        let own = sheet.with_added_extension("flat");
        extra.extend(["--studio".to_owned(), "none".to_owned()]);
        baked(baking, cooker, assets, &own, &extra)?;
        let maps = Sheet::MAPS.iter().filter(|map| **map != "color");
        let maps = maps.map(|map| Sheet::picture(&own, map));
        for extra in maps.chain([own.with_added_extension(Sheet::EXTENSION)]) {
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

/// Runs `cooker` once to bake `baking` into sheets at `sheet`, with `extra` arguments last, and
/// returns its line.
fn baked(
    baking: &Baking,
    cooker: &Cooker,
    assets: &Path,
    sheet: &Path,
    extra: &[String],
) -> Result<Value, Failure> {
    let absolute = |path: &Path| {
        std::path::absolute(path)
            .map_err(|error| bad(format!("can't tell where {} is: {error}", path.display())))
    };
    let sheet = absolute(sheet)?;
    if let Some(folder) = sheet.parent() {
        std::fs::create_dir_all(folder).map_err(|error| {
            let message = format!("can't make {}: {error}", folder.display());
            Failure::new(codes::ART_COOK, message)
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
        .arg(absolute(assets)?)
        .arg("--cache")
        .arg(&cooker.cache);
    let numbers = [
        ("--tile", baking.tile.map(|side| side.to_string())),
        ("--strip", baking.strip.map(|width| width.to_string())),
        ("--directions", baking.directions.map(|n| n.to_string())),
        ("--front", baking.front.map(|degrees| degrees.to_string())),
        ("--rate", baking.rate.map(|rate| rate.to_string())),
        (
            "--clips",
            (!baking.clips.is_empty()).then(|| baking.clips.join(",")),
        ),
        ("--still", baking.still.then(|| "yes".to_owned())),
        ("--gutter", Some(baking.gutter.to_string())),
        ("--columns", Some(baking.columns.to_string())),
        ("--light", (!baking.shadow).then(|| "none".to_owned())),
    ];
    for (flag, value) in numbers {
        if let Some(value) = value {
            command.arg(flag).arg(value);
        }
    }
    cooked(command.args(extra))
}

/// Runs the cooker's `command`, echoing what cargo prints on stderr, and returns its line.
fn cooked(command: &mut std::process::Command) -> Result<Value, Failure> {
    let failed = |message: String| Failure::new(codes::ART_COOK, message);
    let mut child = (command.stdout(Stdio::piped()).stderr(Stdio::piped()))
        .spawn()
        .map_err(|error| failed(format!("can't run cargo: {error}")))?;
    let stderr = child.stderr.take().expect("piped");
    // Cargo's lines go on to gg's stderr as they come; the cooker's error is kept.
    let echo = thread::spawn(move || {
        let (mut error, mut said) = (None, Vec::new());
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            match serde_json::from_str::<Value>(&line) {
                Ok(value) if value.get("error").is_some() => error = Some(value["error"].clone()),
                _ => {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "a closed stderr leaves nowhere to report to"
                    )]
                    let _ = writeln!(std::io::stderr().lock(), "{line}");
                    said.push(line);
                }
            }
        }
        (error, said)
    });
    let mut out = String::new();
    let read = child.stdout.take().expect("piped").read_to_string(&mut out);
    let status = child
        .wait()
        .map_err(|error| failed(format!("can't wait for cargo: {error}")))?;
    let (error, said) = echo.join().unwrap_or_default();
    if !status.success() {
        return Err(match error {
            Some(error) => Failure::new(
                error["code"].as_str().unwrap_or(codes::ART_COOK.as_str()),
                error["message"].as_str().unwrap_or("the cooker failed"),
            ),
            // Cargo's words too, because an MCP client never sees gg's stderr.
            None => failed(format!("the cooker failed: {}", complaint(&said))),
        });
    }
    read.map_err(|error| failed(format!("can't read the cooker's output: {error}")))?;
    (out.lines().last())
        .and_then(|line| serde_json::from_str(line).ok())
        .ok_or_else(|| failed(format!("the cooker printed no line of JSON: {out:?}")))
}

/// What went wrong in the lines cargo and the cooker `said` on stderr: from the first error on, or the
/// last of them.
fn complaint(said: &[String]) -> String {
    /// The most lines and bytes of it.
    const LINES: usize = 40;
    const BYTES: usize = 4000;
    let from = (said.iter())
        .position(|line| line.starts_with("error") || line.contains("panicked at"))
        .unwrap_or(said.len().saturating_sub(LINES));
    let mut told = said[from..(from + LINES).min(said.len())].join("\n");
    told.truncate(told.floor_char_boundary(BYTES));
    match told.is_empty() {
        true => "it said nothing".to_owned(),
        false => told,
    }
}

/// Builds recipes `names` of `place`, or every one that isn't fresh. Returns what each did, among
/// them why one failed. That stops the others only if the cooker itself doesn't run, or, for one with
/// files to remove, if a recipe doesn't read ([`staging::Draft::publish`]).
///
/// # Errors
///
/// - As [`build_one`] fails, for one recipe asked for by name.
fn build_all(place: &Place, names: &[String], force: bool) -> Result<Value, Failure> {
    let mut cooker = None;
    if let [name] = names {
        let built = build_one(place, name, force, &mut cooker, None)?;
        return Ok(Value::Array(vec![built]));
    }
    let (names, left) = match names.is_empty() {
        true => (place.names()?, orphans(place)?),
        false => (names.to_vec(), Vec::new()),
    };
    let mut broken = false;
    let mut built = Vec::with_capacity(names.len());
    for name in &names {
        if broken {
            built.push(json!({"recipe": name, "state": "skipped"}));
            continue;
        }
        built.push(match build_one(place, name, force, &mut cooker, None) {
            Ok(built) => built,
            Err(failure) => {
                let every = [codes::ART_COOK, codes::ART_NO_COOKER].map(|code| code.as_str());
                broken = every.contains(&failure.code.as_str());
                json!({"recipe": name, "state": "failed", "error": failure})
            }
        });
    }
    built.extend(left);
    Ok(Value::Array(built))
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

/// Builds recipe `name` of `place`, unless it's fresh, or its outputs were edited, and not
/// `force`d. One whose recipe is gone has what it left removed. Bakes with `cooker`, found as first
/// needed.
///
/// # Errors
///
/// - `art.edited`: its outputs changed since it built them and it isn't forced, or an output or
///   stamp changed while it built.
/// - `art.stale`: inputs changed while it built.
/// - `art.unwritten`: its steps didn't write a file they list.
/// - `art.lint`: a glTF model it bakes has errors the lint finds.
/// - As reading it, the bake, the steps, the passes and its stamp's write fail.
fn build_one(
    place: &Place,
    name: &str,
    force: bool,
    cooker: &mut Option<Cooker>,
    shutdown: Option<Shutdown<'_>>,
) -> Result<Value, Failure> {
    let start = Instant::now();
    let name = &*place.spelled(name)?;
    match recipe::status(place, name)? {
        recipe::State::Fresh if !force => return Ok(state(place, name)),
        recipe::State::Orphaned { .. } => {
            let mut told = json!({"recipe": name, "state": "removed"});
            tell_files(&mut told, &staging::clear(place, name)?);
            return Ok(told);
        }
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
    let warnings = match &recipe.bake {
        Some(stage) => linted(place, stage)?,
        None => Vec::new(),
    };
    let mut findings: Vec<Value> = Vec::new();
    let mut read = BTreeMap::new();
    if let Some(stage) = &recipe.bake {
        let baking = Baking {
            models: stage
                .models
                .iter()
                .map(|model| place.model(model))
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
            clips: stage.clips.clone(),
            still: stage.still,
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
        let ran = line["read"].as_object().into_iter().flatten();
        read.extend(ran.filter_map(|(file, hash)| Some((file.clone(), hash.as_str()?.to_owned()))));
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
        // A tile's or strip's pieces go on past their square, for their neighbors' light.
        let cut = stage.frame != Frame::Pivot;
        for modeled in line["modeled"].as_array().into_iter().flatten() {
            let told = modeled["findings"].as_array().into_iter().flatten();
            findings.extend(
                // A sheet costs the same however many triangles its bake drew.
                told.filter(|told| told["code"] != "model.heavy")
                    .filter(|told| !(cut && told["code"] == "model.below"))
                    .map(|told| {
                        let mut told = told.clone();
                        // The stamp holds it, which is committed.
                        if let Some(file) = told["file"].as_str() {
                            told["file"] = json!(place.shown(Path::new(file)));
                        }
                        told
                    }),
            );
        }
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
        let told = drawn.findings.iter().map(|finding| json!(finding));
        findings.extend(told);
    }
    if let Some(stage) = &recipe.craft {
        let app = App::named(&stage.app)?;
        let art = place.folder();
        let images = previews("craft", Some(&place.recipe(name)?))?.join(name);
        let evened = images.join("even");
        let roots = Roots {
            read: vec![art.clone(), place.assets.clone(), evened.clone()],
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
        let mut steps = craft::steps(&text, &places).map_err(|failure| {
            Failure::new(failure.code, format!("{name}'s steps: {}", failure.message))
        })?;
        craft::even(&mut steps, &evened)?;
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
        let applied = pixel::apply(&stage.passes(), sheet.as_deref(), &pictures)?;
        for path in &applied.written {
            draft.record(path, "pixel passes")?;
        }
        palette = Some(applied.palette);
    }
    // Last, because the other stages work on even sheets.
    let baked = recipe.bake.iter().map(|stage| &stage.sheet);
    for sheet in baked.chain(recipe.draw.iter().map(|stage| &stage.sheet)) {
        trim::trim(&draft.assets.join(sheet))?;
    }
    let _publishing =
        shutdown.map(|watch| watch.done.lock().unwrap_or_else(PoisonError::into_inner));
    if shutdown.is_some_and(Shutdown::requested) {
        return Ok(json!({"recipe": name, "state": "cancelled"}));
    }
    // What the last builds moved and scenes still show, then what this one moves, by the layouts that
    // its files are about to replace. A scene that hasn't followed the last ones was made for neither.
    let laid = |sheet: &str| Layout::read(&draft.assets.join(sheet));
    let last = Stamp::read(place, name)?.unwrap_or_default().moved;
    let mut moved: Vec<Moved> = cells::standing(place, &last, laid)
        .into_iter()
        .map(|(its, _)| its)
        .collect();
    let baked = recipe.bake.iter().map(|stage| &stage.sheet);
    for sheet in baked.chain(recipe.draw.iter().map(|stage| &stage.sheet)) {
        if let (Some(old), Some(new)) = (Layout::read(&place.asset(sheet)), laid(sheet)) {
            let (more, unread) = cells::moved(place, sheet, &old, &new);
            findings.extend(unread);
            let more: Vec<Moved> = (more.into_iter())
                .filter(|its| !last.iter().any(|held| held.same(its)))
                .collect();
            moved.extend(more);
        }
    }
    let all: Vec<Value> = findings.iter().chain(&warnings).cloned().collect();
    let stamp = Stamp {
        inputs: place.stamped(name, &recipe, inputs, read),
        outputs: BTreeMap::new(),
        found: Found::of(&all),
        moved,
    };
    let done = draft.publish(stamp.clone(), force)?;
    if done.already {
        return Ok(state(place, name));
    }
    let mut built = json!({
        "recipe": name,
        "state": "built",
        "outputs": done.outputs,
        "lint": warnings,
        "ms": crate::run::millis(start.elapsed()),
    });
    tell_files(&mut built, &done);
    let (found, moved) = found_now(place, &stamp);
    tell(&mut built, &found);
    findings.splice(..0, moved);
    if !findings.is_empty() {
        built["findings"] = json!(findings);
    }
    if let Some(palette) = palette.filter(|palette| !palette.is_empty()) {
        built["palette"] = json!(palette);
    }
    Ok(built)
}

/// Adds to what's `told` of a recipe the files of its last build that `done` removed, left as they were
/// edited, or renamed.
fn tell_files(told: &mut Value, done: &staging::Published) {
    if !done.removed.is_empty() {
        told["removed"] = json!(done.removed);
    }
    if !done.kept.is_empty() {
        told["kept"] = json!(done.kept);
    }
    if !done.renamed.is_empty() {
        told["renamed"] = json!(done.renamed);
    }
}

/// What the lint warns of in the glTF models that `stage` bakes, made by someone else.
///
/// # Errors
///
/// - `art.lint`: one has errors.
/// - As a model's read fails.
fn linted(place: &Place, stage: &recipe::Bake) -> Result<Vec<Value>, Failure> {
    let mut warnings = Vec::new();
    for path in stage.models.iter().map(|model| place.model(model)) {
        let extension = path.extension().and_then(|extension| extension.to_str());
        if !matches!(extension, Some("glb" | "gltf")) {
            continue;
        }
        let shown = place.shown(&path);
        let linted = lint::lint(&path)?;
        if linted.failed() {
            let told: Vec<String> = (linted.findings.iter())
                .map(|finding| format!("{}: {}", finding.code, finding.message))
                .collect();
            let message = format!("{shown} has errors: {}", told.join("; "));
            return Err(Failure::new(codes::ART_LINT, message));
        }
        // A tile's or strip's pieces go on past their square, for their neighbors' light.
        let cut = stage.frame != Frame::Pivot;
        let below = gg_art::codes::LINT_BELOW.as_str();
        let kept = (linted.findings.into_iter()).filter(|finding| !(cut && finding.code == below));
        warnings.extend(kept.map(
            |finding| json!({"model": shown, "code": finding.code, "message": finding.message}),
        ));
    }
    Ok(warnings)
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

/// How a watched recipe's build goes.
#[derive(Clone, Copy, Debug)]
pub enum Report<'a> {
    Building,
    /// What it did, in short, or its state if nothing was to do.
    Built(&'a Value),
    /// Why it failed, with the digest of the inputs it read, if it did.
    Failed(Option<&'a str>, &'a Failure),
}

/// What recipe `name`'s build did, `built`, without its state's tag's repeats and with its findings as
/// its stamp holds them.
fn in_short(place: &Place, name: &str, mut built: Value) -> Value {
    if built["state"] == "built" {
        let stamp = Stamp::read(place, name).ok().flatten().unwrap_or_default();
        if let Some(built) = built.as_object_mut() {
            built.remove("lint");
            built.remove("findings");
        }
        tell(&mut built, &found_now(place, &stamp).0);
    }
    built
}

/// Watches the recipes of the project in `dir` on a thread of its own, for `gg run`: when a
/// recipe or a file it reads changes and has been quiet for 300 ms, it builds that recipe,
/// printing `art_built`, with what's wrong in the art, or `art_failed`.
///
/// Dropping the returned [`ArtWatch`] ends the watch.
pub fn watch(dir: PathBuf, report: impl Fn(&str, Report<'_>) + Send + 'static) -> ArtWatch {
    // Take the first scan before returning, so a save as the thread starts is seen.
    let recipes = placed(&dir).map(RecipeWatch::new);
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
                report(&name, Report::Building);
                let digest = Cell::new(None);
                let shutdown = Shutdown {
                    stop: &stopping,
                    done: lock,
                    digest: &digest,
                };
                match build_one(&recipes.place, &name, false, &mut None, Some(shutdown)) {
                    Ok(built) => {
                        let built = in_short(&recipes.place, &name, built);
                        report(&name, Report::Built(&built));
                        if built["state"] == "built" {
                            let mut event = built;
                            event["event"] = json!("art_built");
                            crate::run::event(&event);
                        }
                    }
                    Err(failure) => {
                        report(&name, Report::Failed(digest.take().as_deref(), &failure));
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
                Ok(recipe) => place.known(&name, &recipe),
                Err(_) => vec![format!("{}/{name}.{}", recipe::FOLDER, recipe::EXTENSION)],
            };
            let stamps = files.into_iter().map(|file| {
                let at = std::fs::metadata(place.file(&file))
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
    placed(manifest.parent().unwrap_or(Path::new(".")))
}

/// The place of the project in `dir`, with the engine whose cooker it bakes with ([`Cooker::of`]).
fn placed(dir: &Path) -> Result<Place, Failure> {
    let place = Place::of(dir)?;
    // Cargo complains on stderr where it finds no workspace.
    let builds = std::path::absolute(dir)
        .is_ok_and(|dir| (dir.ancestors()).any(|dir| dir.join("Cargo.toml").is_file()));
    let engine =
        (builds.then(|| crate::api::engine(Some(dir)).ok()).flatten()).unwrap_or_else(own_checkout);
    Ok(Place {
        engine: Some(engine).filter(|engine| engine.is_dir()),
        ..place
    })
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

    /// Every option that takes a value takes it as the next argument.
    #[test]
    fn options_take_their_values() {
        for (action, flag, _, given) in OPTIONS {
            let switch = matches!(given, Given::Switch(_));
            assert_eq!(
                crate::cli::VALUED.contains(&flag),
                !switch,
                "{action} {flag}"
            );
        }
        let model = parsed(&["model", "a.model", "--clips", "slash, die"]);
        assert!(
            matches!(model, Ok(Art::Model { clips, .. }) if clips == ["slash", "die"]),
            "its clips are apart"
        );
        let bake = [
            "bake", "a.glb", "--sheet", "a", "--look", "side", "--fine", "2", "--still",
        ];
        assert!(matches!(
            parsed(&bake),
            Ok(Art::Bake(Baking {
                fine: 2,
                still: true,
                ..
            }))
        ));
    }

    #[test]
    fn unknown_actions_are_refused() {
        for wrong in [&["nope"][..], &[], &["run", "make.py"], &["look", "a", "b"]] {
            assert_eq!(
                parsed(wrong).expect_err("refused").code,
                codes::GG_ARGS.as_str(),
                "{wrong:?}"
            );
        }
    }

    /// `--to`, `--like` and `--among` take every argument up to the next option, and a lineup's key
    /// has its answers marked.
    #[test]
    fn a_set_is_held_to_another() {
        let list = |names: &[&str]| names.iter().map(PathBuf::from).collect::<Vec<_>>();
        let given = [
            "compare", "a.px", "b", "--to", "c.png", "d", "--out", "o.png",
        ];
        let Ok(Art::Compare {
            ours, theirs, out, ..
        }) = parsed(&given)
        else {
            panic!("a comparison");
        };
        assert_eq!(
            (ours, theirs),
            (list(&["a.px", "b"]), list(&["c.png", "d"]))
        );
        assert_eq!(out, PathBuf::from("o.png"));
        let style = parsed(&["style", "a", "--like", "b", "c"]);
        assert!(matches!(style, Ok(Art::Style { like, .. }) if like == list(&["b", "c"])));
        let given = [
            "lineup", "a", "--among", "b", "--seed", "4", "--out", "o.png",
        ];
        let lineup = parsed(&given);
        assert!(matches!(lineup, Ok(Art::Lineup { seed: Some(4), .. })));
        let marked = parsed(&["lineup", "--key", "o.png.key", "--answers", "1A, 2b"]);
        assert!(matches!(marked, Ok(Art::Mark { answers, .. }) if answers == ["1A", "2b"]));
        for wrong in [
            &["compare", "a.png"][..],
            &["compare", "--to", "a.png"],
            &["style", "a.png", "--out", "o.png"],
            &["lineup", "a.png", "--among", "b.png"],
            &["lineup", "a.png", "--key", "k", "--answers", "1A"],
        ] {
            let code = parsed(wrong).expect_err("refused").code;
            assert_eq!(code, codes::GG_ARGS.as_str(), "{wrong:?}");
        }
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
            clips: Vec::new(),
            still: false,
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
            &["look", "--images", "x"][..],
            &["view", "a.png", "--timeout", "5"],
            &[
                "bake", "a.glb", "--sheet", "s", "--look", "iso", "--tile", "wide",
            ],
            &["pixel", "--sheet", "s", "--alpha", "300"],
            &["craft", "anicraft", "tools", "--timeout", "0"],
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
        let craft = json!({"action": "craft", "app": "anicraft", "list": "tools", "timeout_s": 5});
        let craft = from_arguments(arguments(craft), None);
        assert!(
            matches!(craft, Ok(Art::Craft { timeout, .. }) if timeout == Duration::from_secs(5))
        );
        let lint = from_arguments(
            arguments(json!({"action": "lint", "models": ["a.glb"]})),
            None,
        );
        assert!(matches!(lint, Ok(Art::Lint(models)) if models == [Path::new("a.glb")]));
        let stray = from_arguments(
            arguments(json!({"action": "lint", "models": ["a.glb"], "force": true})),
            None,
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
        );
        assert!(
            matches!(stepped, Ok(Art::Craft { crafting: Crafting::Steps(steps), .. }) if steps.len() == 1)
        );
        let passes = from_arguments(
            arguments(json!({"action": "pixel", "sheet": "s/rock", "alpha": null, "normals": 6})),
            None,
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
        let built = build_all(&place, &[], false)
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
        let again = build_all(&place, &[], false).expect("built");
        assert_eq!(again[0]["state"], "fresh");
        // Rebuilding in an empty directory still has to preserve the picture's ID.
        build_all(&place, &[], true).expect("rebuilt");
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
        let failure = build_all(&place, &["disc".to_owned()], false).expect_err("steps failed");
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
        assert_eq!(names, Look::BUILT_IN.map(|(name, _)| json!(name)));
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
        let failure = build_all(&place, &["disc".to_owned()], true);
        let failure = failure.expect_err("the steps file is missing");
        assert_eq!(failure.code, gg_art::codes::RECIPE_MISSING.as_str());
        assert!(failure.message.contains("missing.json"), "{failure:?}");
        assert_eq!(std::fs::read(&out).ok().as_deref(), Some(&b"kept-art"[..]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A recipe stale by the engine's own Luau says so.
    #[test]
    fn a_change_to_the_engines_bodies_is_told() {
        let stale = |changed: &[&str]| {
            let changed = changed.iter().map(ToString::to_string).collect();
            why("hero", &recipe::State::Stale { changed })
        };
        assert_eq!(stale(&["art/hero.model"]), None);
        assert_eq!(
            stale(&["art/hero.model", "gg:biped", "gg:kit"]).as_deref(),
            Some("the engine's biped and kit changed: build it for what they make now")
        );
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

            let err = build_all(&place, &[bad.to_owned()], false).expect_err(bad);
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

    const MODEL: &str =
        r#"(craft: Some((app: "anicraft", steps: "rock.json", writes: ["models/rock.glb"])))"#;
    const SHEET: &str =
        r#"(bake: Some((models: ["models/rock.glb"], sheet: "rock", look: "iso")))"#;

    /// A recipe's sparse sheet is trimmed once its other stages are done, reads as its even grid, and
    /// is trimmed again after `gg art pixel` changes it in place.
    #[test]
    fn a_sparse_sheet_is_trimmed_last() {
        let place = project("trimmed");
        std::fs::create_dir_all(place.folder()).unwrap();
        let frames = (0..8).map(|at| format!(r#""f{at}": [(part: "dot", at: ({at}, 90))]"#));
        let frames = frames.collect::<Vec<_>>().join(", ");
        let dots = format!(
            r##"(size: (100, 100), pixels_per_metre: 16.0, palette: {{'l': "#4c9a6a"}}, parts: {{"dot": "l l"}},
                frames: {{{frames}}})"##
        );
        std::fs::write(place.folder().join("dots.px"), dots).unwrap();
        let recipe = r#"(draw: [(file: "dots.px", sheet: "dots")])"#;
        std::fs::write(place.recipe("dots").unwrap(), recipe).unwrap();
        build_one(&place, "dots", false, &mut None, None).expect("built");
        assert_eq!(
            recipe::status(&place, "dots").unwrap(),
            recipe::State::Fresh
        );
        let sheet = || gg_api::Sheet::read(&place.asset("dots.sheet")).expect("a sheet");
        let picture = || pixel::Picture::read(&place.asset("dots.png")).expect("reads");
        let was = (sheet(), picture());
        assert!(was.0.packed.is_some(), "{:?}", was.0.size);
        assert_eq!(was.1.size, was.0.size);
        let passes = Passes {
            colors: Some(2),
            ..Passes::default()
        };
        let pixel = Art::Pixel {
            passes,
            sheet: None,
            pictures: vec![place.asset("dots.png")],
        };
        art(&pixel).expect("passes");
        assert_eq!((sheet(), picture()), was);

        // Passes that fail, as at another picture, leave it as it was.
        let failing = Art::Pixel {
            passes: Passes::default(),
            sheet: None,
            pictures: vec![place.asset("dots.png"), place.asset("typo.png")],
        };
        let bytes = || ["png", "sheet"].map(|it| std::fs::read(place.asset(&format!("dots.{it}"))));
        let held = bytes().map(Result::unwrap);
        art(&failing).expect_err("no such picture");
        assert!(bytes().map(Result::unwrap) == held, "{:?}", sheet().packed);
        std::fs::remove_dir_all(&place.project).unwrap();
    }

    /// A drawing builds into its sheet. Its look is an input, and a rebuild keeps the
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
        let build = || build_one(&place, "coin", false, &mut None, None).expect("built");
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
        std::fs::write(place.folder().join("rock.json"), "pass").expect("steps");
        let model = place.asset("models/rock.glb");
        std::fs::write(&model, "baked").expect("output");
        let stamp = Stamp {
            inputs: Stamp::hashes(&place, &["art/model.art".into(), "art/rock.json".into()])
                .expect("inputs"),
            outputs: Stamp::hashes(&place, &["assets/models/rock.glb".into()]).expect("output"),
            ..Stamp::default()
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
        )
        .expect("tool");
        assert!(art(&tool).is_ok(), "only the model was requested");
        std::fs::write(place.folder().join("rock.json"), "# changed").expect("edit");
        let failure = art(&check).expect_err("two recipes to build");
        assert_eq!(failure.code, codes::ART_STALE.as_str());
        assert!(failure.message.contains("model (stale)"));
        assert!(failure.message.contains("sheet (unbuilt)"));
        assert_eq!(
            art(&status).expect("states")[0]["changed"],
            json!(["art/rock.json"])
        );
        std::fs::write(&model, "painted").expect("hand edit");
        let failure = art(&tool).expect_err("edited output");
        assert_eq!(failure.code, codes::ART_STALE.as_str());
        assert!(failure.message.contains("model (edited)"));
        // No cooker runs, as neither builds: the model isn't glTF.
        let built = build_all(&place, &[], false).expect("what each did");
        assert!(!passed(&built));
        assert_eq!(built[0]["error"]["code"], codes::ART_EDITED.as_str());
        assert_eq!(std::fs::read_to_string(&model).expect("kept"), "painted");
        let _ = std::fs::remove_dir_all(&place.project);
    }

    /// A drawing of a square of `rows`, a pixel in from each side of its frame.
    fn drawn(place: &Place, file: &str, outline: &str, rows: &str) {
        let tall = rows.split(' ').count();
        let size = tall + 2;
        let rows = rows.replace(' ', "\\n");
        let text = format!(
            r##"(look: "side", size: ({size}, {size}), {outline} palette: {{'l': "#4c9a6a", 'k': "#2a1636"}},
                parts: {{"dot": "{rows}"}}, frames: {{"dot": [(part: "dot", at: (1, 1))]}})"##
        );
        std::fs::create_dir_all(place.folder()).unwrap();
        std::fs::write(place.folder().join(file), text).unwrap();
    }

    const LINE: &str = "outline: (key: 'k'),";

    /// What's wrong in a recipe's art stays told while it's fresh, and an outline that's cut off fails
    /// the check.
    #[test]
    fn a_fresh_recipe_tells_its_standing_findings() {
        let place = project("standing");
        // Its shape reaches the frame's side, so the line is cut.
        drawn(
            &place,
            "dot.px",
            "outline: (key: 'k', wide: 2),",
            "llll llll llll llll",
        );
        let recipe = r#"(draw: [(file: "dot.px", sheet: "dot")])"#;
        std::fs::write(place.recipe("dot").unwrap(), recipe).unwrap();
        let names = ["dot".to_owned()];
        let build = || build_all(&place, &names, false).expect("built")[0].clone();
        let built = build();
        assert_eq!(built["state"], "built");
        let count = built["found"]["px.unlined"].as_u64().expect("a cut line");
        for told in [build(), state(&place, "dot")] {
            assert_eq!(told["state"], "fresh");
            assert_eq!(told["found"], built["found"]);
            assert_eq!(told["findings"][0]["code"], "px.unlined", "{told}");
        }
        let short = in_short(&place, "dot", built.clone());
        assert_eq!(
            (&short["found"], &short["lint"]),
            (&built["found"], &Value::Null)
        );
        let check = parsed(&[
            "status",
            "--check",
            "--project",
            place.project.to_str().unwrap(),
        ]);
        let check = check.expect("a check");
        let failure = art(&check).expect_err("never left");
        assert!(
            failure
                .message
                .contains(&format!("dot ({count} px.unlined)")),
            "{failure:?}"
        );
        drawn(
            &place,
            "dot.px",
            "outline: (key: 'k', wide: 1),",
            "llll llll llll llll",
        );
        assert_eq!(build().get("found"), None);
        assert_eq!(
            art(&check),
            Ok(json!([{"recipe": "dot", "state": "fresh"}]))
        );
        std::fs::remove_dir_all(&place.project).unwrap();
    }

    /// A sheet laid out anew tells the scenes that show other art by its cells' numbers now. It fails the
    /// check, over builds that move nothing more too, until they follow.
    #[test]
    fn a_sheet_laid_out_anew_tells_the_scenes_it_moved_from_under() {
        let place = project("moved");
        let draw = |names: &[&str]| {
            let frame = |name: &&str| format!(r#""{name}": [(part: "dot")]"#);
            let frames: Vec<String> = names.iter().map(frame).collect();
            let text = format!(
                r##"(look: "side", size: (4, 4), palette: {{'l': "#4c9a6a"}},
                    parts: {{"dot": "ll\nll"}}, frames: {{{}}})"##,
                frames.join(", ")
            );
            std::fs::create_dir_all(place.folder()).unwrap();
            std::fs::write(place.folder().join("props.px"), text).unwrap();
        };
        let build = || build_all(&place, &["props".to_owned()], false).expect("built")[0].clone();
        draw(&["crate", "torch", "skull", "banner"]);
        let recipe = r#"(draw: [(file: "props.px", sheet: "props")])"#;
        std::fs::write(place.recipe("props").unwrap(), recipe).unwrap();
        assert_eq!(build()["found"].get("sheet.moved"), None);
        let meta = Meta::read(&Meta::path(&place.asset("props.png"))).expect("an ID");
        let scene = place.asset("scenes/main.ron");
        std::fs::create_dir_all(scene.parent().unwrap()).unwrap();
        let hang = |cell: u32| {
            let text = format!(
                r#"(entities: {{
                    "00000000000000a1": (Name: ("Wall"), TileMap: (sheet: Some("{}"), legend: [
                        (symbol: "t", cell: {cell}, variants: 1, frames: 1, joins: Alone),
                        (symbol: "c", cell: 0, variants: 1, frames: 1, joins: Alone),
                    ])),
                }})"#,
                meta.id
            );
            std::fs::write(&scene, text).unwrap();
        };
        hang(1);
        let check = ["status", "--check", "--project"];
        let check = parsed(&[&check[..], &[place.project.to_str().unwrap()]].concat());
        let check = check.expect("a check");
        assert!(art(&check).is_ok());

        // The skull takes the torch's cell.
        draw(&["crate", "skull", "banner", "torch"]);
        let built = build();
        assert_eq!(built["found"]["sheet.moved"], 1, "{built}");
        let finding = &built["findings"][0];
        assert_eq!(finding["file"], "assets/scenes/main.ron");
        assert_eq!(finding["entity"], "00000000000000a1");
        let message = finding["message"].as_str().expect("words");
        assert!(
            message.starts_with("Wall's TileMap \"t\" showed torch by cell 1"),
            "{message}"
        );
        assert!(message.contains("torch is cell 3 now"), "{message}");
        let stands = |told: &Value| {
            assert_eq!(told["found"]["sheet.moved"], 1, "{told}");
            let failure = art(&check).expect_err("a scene to see to");
            assert!(
                failure.message.contains("props (1 sheet.moved)"),
                "{failure:?}"
            );
        };
        stands(&state(&place, "props"));
        stands(&in_short(&place, "props", built));
        // A build that moves nothing more keeps it, and names what the scene first showed.
        draw(&["crate", "skull", "banner", "torch", "eggs"]);
        let again = build();
        stands(&again);
        assert!(
            again["findings"][0]["message"]
                .as_str()
                .unwrap()
                .contains("showed torch")
        );

        // The sheet as it was suits the scene again.
        draw(&["crate", "torch", "skull", "banner"]);
        assert_eq!(build().get("found"), None);
        assert!(art(&check).is_ok());
        draw(&["crate", "skull", "banner", "torch"]);
        stands(&build());

        hang(3);
        assert_eq!(state(&place, "props").get("found"), None);
        assert!(art(&check).is_ok());
        std::fs::remove_dir_all(&place.project).unwrap();
    }

    /// A sheet renamed in its recipe takes its ID along and leaves nothing behind, except what was
    /// edited. A deleted recipe's files are told, and removed when asked.
    #[test]
    fn what_a_recipe_no_longer_writes_goes() {
        use std::fs;
        let place = project("gone");
        drawn(&place, "dot.px", LINE, "ll ll");
        drawn(&place, "bar.px", LINE, "l l");
        let recipe = |dot: &str, bar: &str| {
            let text = format!(
                r#"(draw: [(file: "dot.px", sheet: "{dot}"), (file: "bar.px", sheet: "{bar}")])"#
            );
            fs::write(place.recipe("two").unwrap(), text).unwrap();
        };
        let build = || build_one(&place, "two", false, &mut None, None).expect("built");
        let id = |name: &str| {
            Meta::read(&place.asset(&format!("{name}.png.meta")))
                .unwrap()
                .id
        };
        recipe("dot", "bar");
        build();
        let (dot, bar) = (id("dot"), id("bar"));
        recipe("round", "long");
        let built = build();
        assert_eq!((id("round"), id("long")), (dot, bar));
        let renamed =
            json!({"assets/dot.png": "assets/round.png", "assets/bar.png": "assets/long.png"});
        assert_eq!(built["renamed"], renamed);
        assert_eq!(built["removed"].as_array().unwrap().len(), 6, "{built}");
        assert!(!place.asset("dot.png").exists() && !place.asset("dot.png.meta").exists());

        // Another drawing in the only new sheet is still that sheet. The edited one stays.
        fs::write(place.asset("long.png"), "painted").unwrap();
        drawn(&place, "dot.px", LINE, "lll lll lll");
        recipe("ball", "long");
        let failure = build_one(&place, "two", false, &mut None, None).unwrap_err();
        assert_eq!(failure.code, codes::ART_EDITED.as_str());
        fs::copy(place.asset("round.png"), place.asset("long.png")).unwrap();
        let built = build_one(&place, "two", true, &mut None, None).expect("forced");
        assert_eq!((id("ball"), id("long")), (dot, bar));
        assert_eq!(
            built["renamed"],
            json!({"assets/round.png": "assets/ball.png"})
        );
        fs::write(place.asset("ball.sheet"), "painted").unwrap();
        recipe("disc", "long");
        let built = build_one(&place, "two", true, &mut None, None).expect("forced");
        assert_eq!(built["kept"], json!(["assets/ball.sheet"]));

        // A renamed recipe takes its files over.
        fs::rename(place.recipe("two").unwrap(), place.recipe("pair").unwrap()).unwrap();
        assert_eq!(
            build_one(&place, "pair", false, &mut None, None).unwrap()["state"],
            "built"
        );
        assert_eq!(id("disc"), dot);
        assert_eq!(orphans(&place), Ok(Vec::new()));
        fs::remove_file(place.recipe("pair").unwrap()).unwrap();
        fs::remove_file(place.stamp("two").unwrap()).unwrap();
        let left = orphans(&place).expect("states");
        assert_eq!(
            (&left[0]["recipe"], &left[0]["state"]),
            (&json!("pair"), &json!("orphaned"))
        );
        assert_eq!(left[0]["outputs"].as_array().unwrap().len(), 6);
        // Editing only the ID protects both files.
        let meta = place.asset("long.png.meta");
        let edited = Meta::new(AssetId::draw()).text();
        fs::write(&meta, &edited).unwrap();
        let cleared = build_one(&place, "pair", false, &mut None, None).unwrap();
        assert_eq!(cleared["state"], "removed");
        assert!(!place.asset("disc.png").exists() && !place.stamp("pair").unwrap().exists());
        assert_eq!(
            cleared["kept"],
            json!(["assets/long.png", "assets/long.png.meta"])
        );
        assert!(place.asset("long.png").exists());
        assert_eq!(fs::read_to_string(meta).unwrap(), edited);
        fs::remove_dir_all(&place.project).unwrap();
    }

    /// What a recipe that doesn't read writes can't be told, so nothing that another left is removed
    /// until it's fixed.
    #[test]
    fn a_broken_recipe_may_write_what_another_left() {
        use std::fs;
        let place = project("claimed");
        drawn(&place, "dot.px", LINE, "ll ll");
        drawn(&place, "bar.px", LINE, "l l");
        let recipe = |name: &str, drawings: &[&str]| {
            let draws = drawings.iter();
            let draws = draws.map(|name| format!(r#"(file: "{name}.px", sheet: "{name}")"#));
            let text = format!("(draw: [{}])", draws.collect::<Vec<_>>().join(", "));
            fs::write(place.recipe(name).unwrap(), text).unwrap();
        };
        let build = |name: &str| build_one(&place, name, false, &mut None, None);
        let ids = || {
            let id = |name: &str| Meta::read(&place.asset(&format!("{name}.png.meta")));
            ["dot", "bar"].map(|name| id(name).map(|meta| meta.id))
        };
        recipe("two", &["dot", "bar"]);
        build("two").expect("built");
        let was = ids();

        // One of its drawings moves to a recipe with a slip in it.
        recipe("two", &["dot"]);
        fs::write(place.recipe("other").unwrap(), "(draw: [").unwrap();
        let refused = build("two");
        assert_eq!(ids(), was);
        let refused = refused.expect_err("what `other` writes can't be told");
        assert_eq!(refused.code, gg_art::codes::RECIPE_BAD.as_str());
        for named in ["assets/bar.png", "other.art"] {
            assert!(refused.message.contains(named), "{refused:?}");
        }
        recipe("other", &["bar"]);
        for name in ["two", "other"] {
            assert_eq!(build(name).expect("built")["state"], "built");
        }
        assert_eq!(ids(), was);

        // And one is renamed with a slip in it.
        fs::remove_file(place.recipe("two").unwrap()).unwrap();
        fs::write(place.recipe("pair").unwrap(), "(draw: [").unwrap();
        let refused = build("two");
        assert_eq!(ids(), was);
        assert!(refused.unwrap_err().message.contains("pair.art"));
        recipe("pair", &["dot"]);
        assert_eq!(build("pair").expect("built")["state"], "built");
        assert_eq!(ids(), was);
        fs::remove_dir_all(&place.project).unwrap();
    }

    /// A sheet renamed only in case is the same files on a disk that ignores case, as macOS's and
    /// Windows' do. It keeps its ID, and its stamp names its files as the disk does.
    #[test]
    fn a_sheet_renamed_in_case_keeps_its_id() {
        use std::fs;
        let place = project("case");
        drawn(&place, "dot.px", LINE, "ll ll");
        let say = |name: &str, sheet: &str| {
            let text = format!(r#"(draw: [(file: "dot.px", sheet: "{sheet}")])"#);
            fs::write(place.recipe(name).unwrap(), text).unwrap();
        };
        let build = |name: &str, sheet: &str| {
            say(name, sheet);
            build_one(&place, name, false, &mut None, None).expect("built")
        };
        let id = |sheet: &str| {
            let read = Meta::read(&place.asset(&format!("{sheet}.png.meta")));
            read.unwrap().id
        };
        let stamped = |name: &str| {
            let stamp = Stamp::read(&place, name).unwrap().unwrap();
            for output in stamp.outputs.keys() {
                let path = Path::new(output).ancestors();
                for part in path.take_while(|path| *path != Path::new("assets")) {
                    let folder = place.project.join(part.parent().unwrap());
                    let listed = fs::read_dir(folder).unwrap();
                    let mut listed = listed.map(|entry| entry.unwrap().file_name());
                    let there = listed.any(|its| Some(&*its) == part.file_name());
                    assert!(there, "{output} has another name on disk");
                }
            }
            assert_eq!(recipe::status(&place, name), Ok(recipe::State::Fresh));
        };
        build("dot", "dot");
        let was = id("dot");
        let built = build("dot", "Dot");
        assert_eq!(id("Dot"), was);
        let renamed = json!({"assets/dot.png": "assets/Dot.png"});
        assert_eq!(built["renamed"], renamed);
        stamped("dot");
        // With another drawing in it.
        drawn(&place, "dot.px", LINE, "lll lll lll");
        build("dot", "DOT");
        assert_eq!(id("DOT"), was);
        stamped("dot");
        // With its picture gone, which leaves only its ID file.
        for (from, to) in [("DOT", "dot"), ("dot", "round")] {
            fs::remove_file(place.asset(&format!("{from}.png"))).unwrap();
            let built = build("dot", to);
            assert_eq!(id(to), was);
            let [from, to] = [from, to].map(|sheet| format!("assets/{sheet}.png"));
            assert_eq!(built["renamed"], json!({from: to}));
            stamped("dot");
        }
        // In a folder, which others' files can be in, so it keeps its name.
        for sheet in ["sprites/dot", "Sprites/dot"] {
            build("dot", sheet);
            assert_eq!(id(sheet), was);
            stamped("dot");
        }
        // And with its recipe gone, for another's that writes the same file.
        say("other", "Sprites/Dot");
        fs::remove_file(place.asset("Sprites/dot.png")).unwrap();
        fs::remove_file(place.recipe("dot").unwrap()).unwrap();
        build_one(&place, "dot", false, &mut None, None).expect("removed");
        build("other", "Sprites/Dot");
        let ignores_case = place.asset("SPRITES").exists();
        assert_eq!(id("Sprites/Dot") == was, ignores_case);
        stamped("other");
        fs::remove_dir_all(&place.project).unwrap();
    }

    /// A recipe renamed only in case is one recipe, not a second that's never fresh.
    #[test]
    fn a_recipe_renamed_in_case_is_one() {
        use std::fs;
        let place = project("recipe-case");
        drawn(&place, "dot.px", LINE, "ll ll");
        let recipe = r#"(draw: [(file: "dot.px", sheet: "dot")])"#;
        fs::write(place.recipe("dot").unwrap(), recipe).unwrap();
        build_all(&place, &[], false).expect("built");
        fs::rename(place.recipe("dot").unwrap(), place.recipe("Dot").unwrap()).unwrap();
        let built = build_all(&place, &[], false).expect("built");
        assert_eq!(built.as_array().unwrap().len(), 1, "{built}");
        assert_eq!(built[0]["state"], "built");
        let fresh = json!([{"recipe": "Dot", "state": "fresh"}]);
        assert_eq!(build_all(&place, &[], false), Ok(fresh.clone()));
        let mut listed = fs::read_dir(place.folder()).unwrap();
        assert!(listed.any(|entry| entry.unwrap().file_name() == "Dot.stamp"));
        // By its last name too, where the disk still finds it.
        if place.recipe("dot").unwrap().exists() {
            let names = ["dot".to_owned()];
            assert_eq!(build_all(&place, &names, false), Ok(fresh));
            assert_eq!(state(&place, "dot")["recipe"], "Dot");
        }
        fs::remove_dir_all(&place.project).unwrap();
    }

    /// A recipe that doesn't read is told among the others, which are still built.
    #[test]
    fn a_broken_recipe_stops_no_other() {
        let place = project("broken");
        drawn(&place, "dot.px", LINE, "ll ll");
        std::fs::write(place.recipe("a").unwrap(), "(draw: [").unwrap();
        let recipe = r#"(draw: [(file: "dot.px", sheet: "dot")])"#;
        std::fs::write(place.recipe("b").unwrap(), recipe).unwrap();
        let built = build_all(&place, &[], false).expect("what each did");
        assert_eq!(
            (&built[0]["state"], &built[1]["state"]),
            (&json!("failed"), &json!("built"))
        );
        assert_eq!(
            built[0]["error"]["code"],
            gg_art::codes::RECIPE_BAD.as_str()
        );
        assert!(!passed(&built));
        let dir = place.project.to_str().unwrap();
        let states = art(&parsed(&["status", "--project", dir]).unwrap()).expect("states");
        assert_eq!(
            (&states[0]["state"], &states[1]["state"]),
            (&json!("failed"), &json!("fresh"))
        );
        assert!(!passed(&states));
        std::fs::remove_dir_all(&place.project).unwrap();
    }

    /// What stops cargo is in the answer, where an MCP client reads it.
    #[test]
    fn a_cooker_that_fails_says_what_cargo_said() {
        let mut cargo = build::cargo(None);
        let failure = cooked(cargo.arg("--no-such-flag")).expect_err("cargo refuses");
        assert_eq!(failure.code, codes::ART_COOK.as_str());
        assert!(failure.message.contains("--no-such-flag"), "{failure:?}");
    }

    /// Two folders' files of one name have previews of their own.
    #[test]
    fn previews_are_kept_by_their_files_folder() {
        let of = |path: &str| previews("drawn", Some(Path::new(path))).expect("a folder");
        assert_ne!(of("one/hero.px"), of("two/hero.px"));
        assert_eq!(of("one/hero.px"), of("one/./hero.px"));
    }

    /// A bake outside a recipe gives its pictures ID files, and keeps those there are.
    #[test]
    fn a_bakes_pictures_have_ids() {
        let place = project("ids");
        let line = json!({"sheets": [place.asset("rock.png"), place.asset("rock.sheet")]});
        let id = place.asset("rock.png.meta");
        assert_eq!(identified(&line, &place.assets), Ok(vec![id.clone()]));
        assert!(Meta::read(&id).is_ok());
        assert_eq!(identified(&line, &place.assets), Ok(Vec::new()));
        // Not where no scan looks.
        let hidden = json!({"sheets": [place.asset(".poses/rock.png")]});
        assert_eq!(identified(&hidden, &place.assets), Ok(Vec::new()));
        std::fs::remove_dir_all(&place.project).unwrap();
    }

    /// A watcher detached during a long build leaves the last one's outputs and stamp in place.
    #[test]
    fn a_build_cancelled_before_it_publishes_leaves_the_last_one() {
        let place = project("cancel");
        std::fs::create_dir_all(place.folder()).unwrap();
        let coin = |color: &str| {
            let text = format!(
                r##"(look: "side", size: (2, 2), palette: {{'l': "{color}"}},
                    parts: {{"dot": "l l"}}, frames: {{"dot": [(part: "dot", at: (0, 0))]}})"##
            );
            std::fs::write(place.folder().join("coin.px"), text).unwrap();
        };
        let recipe = r#"(draw: [(file: "coin.px", sheet: "textures/coin")])"#;
        std::fs::write(place.recipe("coin").unwrap(), recipe).unwrap();
        let (stop, done) = (AtomicBool::new(false), Mutex::new(false));
        let build = || {
            let digest = Cell::new(None);
            let shutdown = Shutdown {
                stop: &stop,
                done: &done,
                digest: &digest,
            };
            build_one(&place, "coin", false, &mut None, Some(shutdown)).expect("built")
        };
        coin("#4c9a6a");
        assert_eq!(build()["state"], "built");
        let kept = || {
            let picture = std::fs::read(place.asset("textures/coin.png")).unwrap();
            (picture, Stamp::read(&place, "coin").unwrap())
        };
        let first = kept();
        coin("#a5d66f");
        stop.store(true, Ordering::Release);
        assert_eq!(build()["state"], "cancelled");
        assert_eq!(kept(), first);
        assert!(matches!(
            recipe::status(&place, "coin"),
            Ok(recipe::State::Stale { .. })
        ));
        std::fs::remove_dir_all(&place.project).unwrap();
    }

    /// No app is needed to exercise the publication checks on every CI host.
    #[test]
    fn publication_protects_concurrent_saves_and_rejects_an_obsolete_build() {
        use std::fs;
        let place = project("publish");
        fs::create_dir_all(place.folder()).unwrap();
        fs::write(place.recipe("model").unwrap(), MODEL).unwrap();
        let script = place.folder().join("rock.json");
        fs::write(&script, "first").unwrap();
        let (recipe, inputs) = place.build_inputs("model").unwrap();
        let model = place.asset("models/rock.glb");
        let make = |text| {
            let mut draft = staging::Draft::new(&place, "model", &recipe).unwrap();
            let out = draft.assets.join("models/rock.glb");
            fs::write(&out, text).unwrap();
            draft.record(&out, "steps").unwrap();
            draft
        };
        // One that wrote nothing can't stamp the file an earlier build left.
        let mut skipped = staging::Draft::new(&place, "model", &recipe).unwrap();
        let out = skipped.assets.join("models/rock.glb");
        assert_eq!(
            skipped.record(&out, "steps").unwrap_err().code,
            codes::ART_UNWRITTEN.as_str()
        );
        let first = make("first");
        let slower = make("second");
        let stamped = |inputs: &BTreeMap<String, String>| Stamp {
            inputs: inputs.clone(),
            ..Stamp::default()
        };
        let published = first.publish(stamped(&inputs), false).unwrap();
        // With an ID file, to commit beside it.
        let outputs = ["assets/models/rock.glb", "assets/models/rock.glb.meta"];
        assert_eq!(published.outputs, outputs);
        assert!(Meta::read(&Meta::path(&model)).is_ok());
        let code = |result: Result<staging::Published, Failure>| result.unwrap_err().code;
        let edited = codes::ART_EDITED.as_str();
        // The slower of two builds of the same inputs has nothing left to do.
        assert!(slower.publish(stamped(&inputs), false).unwrap().already);
        assert_eq!(fs::read_to_string(&model).unwrap(), "first");
        let stamp = place.stamp("model").unwrap();
        let previous = fs::read(&stamp).unwrap();

        let obsolete = make("obsolete");
        fs::write(&script, "second").unwrap();
        assert_eq!(
            code(obsolete.publish(stamped(&inputs), false)),
            codes::ART_STALE.as_str()
        );
        assert_eq!(fs::read_to_string(&model).unwrap(), "first");
        let (_, inputs) = place.build_inputs("model").unwrap();
        for force in [false, true] {
            fs::write(&model, "first").unwrap();
            let pending = make("second");
            fs::write(&model, "painted").unwrap();
            assert_eq!(code(pending.publish(stamped(&inputs), force)), edited);
            assert_eq!(fs::read_to_string(&model).unwrap(), "painted");
            assert_eq!(fs::read(&stamp).unwrap(), previous);
        }
        fs::write(&stamp, "{").unwrap();
        for force in [false, true] {
            let err = build_all(&place, &["model".to_owned()], force).unwrap_err();
            assert_eq!(err.code, gg_art::codes::RECIPE_READ.as_str());
        }
        fs::remove_file(&stamp).unwrap();
        assert_eq!(
            code(make("new").publish(stamped(&inputs), false)),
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
        let script = place.folder().join("rock.json");
        let model = place.asset("models/rock.glb");
        std::fs::write(&script, "pass").expect("steps");
        assert_eq!(recipes.ready(at(0)), None);
        assert_eq!(recipes.ready(at(300)).as_deref(), Some("model"));
        assert_eq!(recipes.ready(at(300)).as_deref(), Some("sheet"));
        assert_eq!(recipes.ready(at(600)), None);

        std::fs::write(&script, "# change").expect("first save");
        assert_eq!(recipes.ready(at(700)), None);
        assert_eq!(recipes.ready(at(1000)).as_deref(), Some("model"));
        // The steps change again while their app is busy. Its output feeds the sheet.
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
            json!({"action": "look", "unknown": 1}),
            json!({"action": "look", "unknown": null}),
            json!({"action": "lint", "models": ["a.glb"], "bogus": true}),
            json!({"action": "status", "bogus": 1}),
            json!({"action": "build", "bogus": 1}),
            json!({"action": "craft", "app": "anicraft", "list": "tools", "filter": "draw"}),
            json!({"action": "pixel", "sheet": "s", "bogus": "x"}),
        ] {
            let err = from_arguments(arguments(wrong.clone()), Some(manifest))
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
            let err = from_arguments(arguments(outside.clone()), None)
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
