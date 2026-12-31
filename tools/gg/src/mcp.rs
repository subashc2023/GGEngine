//! `gg mcp`: serves the tool API to MCP agents over stdio, as JSON-RPC 2.0 lines.
//!
//! Each tool is an API method, or `gg`'s `sessions`. Each tool answers JSON text, and a capture
//! also answers its PNG if inlined. Each call connects afresh, so a restarted `gg run` is reached.
//! Each session has its own edit history unless given a shared name.
//!
//! Each tool call runs on a thread of its own, so a long `wait` holds up no other call. A call the
//! client cancels (`notifications/cancelled`) runs on, unanswered.

use std::collections::HashSet;
use std::fs;
use std::io::{self, BufRead, Write as _};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use gg_api::{Failure, LogEvents};
use serde_json::value::RawValue;
use serde_json::{Map, Value, json};

use crate::codes;
use crate::game::{self, Pick};
use crate::{pixel, runs};

/// The MCP versions served, latest first.
///
/// The server answers with the client's version if listed, else the latest. All three versions
/// agree on the three methods served. 2025-03-26 isn't served, because its servers take batches.
const VERSIONS: [&str; 3] = ["2025-11-25", "2025-06-18", "2024-11-05"];

/// The seconds `wait`, `rebuild`, `release` and `art`'s `run` wait without `timeout_s`.
///
/// Many MCP clients give a call 60 s. An agent calls `wait` again on `gg.timeout`.
const TIMEOUT_S: u64 = 50;

/// The seconds `hold` waits for the run to hold without `timeout_s`, as `gg hold` does.
const HOLD_TIMEOUT_S: u64 = 30;

/// The seconds `refine_sound` waits for the game's answer at least, under the 60 s many clients
/// give a call: its 1,000 tries take some 20 s on 18 cores of a development build.
const REFINE_TIMEOUT_S: u64 = 55;

/// The most pixels the longer side of an inlined capture's PNG has, unless `most_side` says.
///
/// Models scale larger images down to about this, and some clients refuse much larger ones.
const INLINED_SIDE: u32 = 1_568;

/// How each view mode reads, which `help` gives for the tools that take one, as gg-api's
/// `ViewMode` says.
const VIEW_MODE: &str = "\
A part of lit shading by name: `base_color` (sRGB, as a texture stores it), `normal` (which way \
the point faces in the world, with its normal map: each axis -1 to 1 as byte / 255 * 2 - 1, X red, \
Y green, Z blue), `vertex_normal` (the same without the map), `metallic`, `roughness` (0.045 to \
1) and `occlusion` (each 0 to 1 as byte / 255, gray), `emissive` (as `base_color`, past 1 shown as \
1), `specular_color` (what it reflects head-on, as `base_color`), `direct_light` (the frame's \
lights', shadows and all), `sky_light`, `reflection`, `traced_reflection` (before its blur, at any \
roughness, black where its ray found nothing), `reflection_rays` (why each ray found what it did: \
green trusted, red passed behind what's there, orange out of the last frame's view, magenta from \
behind a surface no back face bounds, gray nothing opaque, yellow its own surface, cyan turned \
back, navy past its reach, blue off the view, white out of steps), `diffuse_light` and \
`specular_light` (the light it diffuses and reflects, of all three), `bounce_light` (the light \
from all around that bounce light's probes bring, black without it), each light exposed and \
tonemapped as the view's. An \
unlit material, a sprite, a circle or text shows its base color, and black for the rest; \
particles don't show. Or `path_traced`: the light as \
paths traced through its models find it, a reference for the rest that keeps accumulating frame \
by frame until the view or scene changes, slower on a GPU without hardware for rays; a capture \
waits up to 25 s for at least 1,024 paths a pixel. Or \
an image the frame makes, by debug name: any other string, as `view depth`, or `{\"image\": name}` \
(at most 64 bytes), read by its kind: colors as they are, HDR tonemapped, depth as 1 + log2(depth) \
/ 24 (white at the near plane, a 24th darker per doubling of distance, black where nothing drew), \
IDs and visibility a color per value (black for 0), motion and normals as `normal`, a float as its \
value. An \
image the frame doesn't make shows black, warning `renderer.no_image`. A part of shading is drawn \
without antialiasing, fog, depth of field, motion blur, bloom, color grading, lens, exposure or \
sky (black); \
an image, from a frame drawn as the game's but without antialiasing, so every other pass's images \
are there, as `bloom 1` or `depth of field near`.";

/// The view modes' names, for the schemas; `VIEW_MODE` says how each reads.
const VIEW_MODES: &str = "\
A part of shading: `base_color`, `normal`, `vertex_normal`, `metallic`, `roughness`, `occlusion`, \
`emissive`, `specular_color`, `direct_light`, `sky_light`, `reflection`, `traced_reflection`, \
`reflection_rays`, `diffuse_light`, `specular_light`, `bounce_light` or `path_traced`; or an image \
the frame makes, by debug name, as `view depth`, or `{\"image\": name}`. `help` says how each reads";

/// The tools whose `help` adds how each view mode reads.
const VIEW_MODE_TOOLS: [&str; 3] = ["capture", "frames", "viewport"];

/// What `initialize` tells the client's model.
///
/// Clients cut long instructions short (Claude Code at about 4 KB), so these stay under 2 KB, and
/// each tool's reference is `help`'s.
const INSTRUCTIONS: &str = "\
These tools reach a GGEngine game's development build as it runs, usually under `gg run`: read its \
world, edit it, step it and capture it. Each tool's description says what it does and when to call \
it; `help` with a tool's name gives what it answers, field by field, and its failures' codes.
- Entities and assets (textures, models, fonts, prefabs, UIs) are named by IDs of 16 hex digits, \
which `entities` and `assets` list. An asset's ID is in its ID file, `<file>.meta`: commit and move \
it with its file.
- `set` and `apply` are edits, which `undo` takes back. A project's game plays a copy of the world \
as edited: edits apply to both, ticks to the copy alone, and `stop` brings the world as edited \
back. `scene`'s `save` writes the world as edited, never what play did.
- After saving an edit to the game's code, scenes, scripts, UIs or prefabs, call `wait` before \
checking what it did: it answers rustc's errors and the game's warnings.
- `viewport` settings are shared with the editor: give back, as null, what you set.
- `art` needs no game: it makes models, sprites and pixel art from text. Nor does `ui` with \
`check`, which checks UI files.";

/// Serves until stdin ends, then until each call under way is answered.
///
/// Fails with `gg.io` if stdin or stdout breaks.
pub(crate) fn serve(mut pick: Pick) -> Result<(), Failure> {
    crate::run::move_aside();
    let io =
        |error: io::Error| Failure::new(codes::GG_IO, format!("stdin or stdout broke: {error}"));
    let written = |answer: &Value| {
        let mut out = io::stdout().lock();
        writeln!(out, "{answer}").and_then(|()| out.flush())
    };
    // The IDs of the calls under way, as JSON. A cancel takes its call's out.
    let running = Mutex::new(HashSet::new());
    let running = &running;
    let lock = || running.lock().unwrap_or_else(PoisonError::into_inner);
    std::thread::scope(|threads| {
        let stdin = io::stdin();
        for line in stdin.lock().lines() {
            let line = line.map_err(io)?;
            if line.trim().is_empty() {
                continue;
            }
            match served(&line) {
                Served::Call(id, params) => {
                    // A client that skipped `initialize` still gets its own author.
                    identify(&mut pick, "mcp");
                    let key = id.to_string();
                    lock().insert(key.clone());
                    let pick = pick.clone();
                    threads.spawn(move || {
                        let answer = called(&pick, id, &params);
                        // A broken stdout ends the loop as it next writes or reads.
                        if lock().remove(&key) {
                            #[expect(
                                clippy::let_underscore_must_use,
                                reason = "a broken stdout ends the loop as it next writes or reads"
                            )]
                            let _ = written(&answer);
                        }
                    });
                }
                Served::Cancel(id) => {
                    lock().remove(&id.to_string());
                }
                Served::Other => {
                    if let Some(answer) = answer(&mut pick, &line) {
                        written(&answer).map_err(io)?;
                    }
                }
            }
        }
        Ok(())
    })
}

/// How [`serve`] serves a line.
enum Served {
    /// A `tools/call` with its ID and params, which runs on a thread of its own.
    Call(Value, Value),
    /// A `notifications/cancelled` of the request with this ID.
    Cancel(Value),
    /// Anything else, which [`answer`] answers.
    Other,
}

fn served(line: &str) -> Served {
    let Ok(message) = serde_json::from_str::<Value>(line) else {
        return Served::Other;
    };
    match (
        message.get("method").and_then(Value::as_str),
        message.get("id"),
    ) {
        (Some("tools/call"), Some(id)) => {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            Served::Call(id.clone(), params)
        }
        (Some("notifications/cancelled"), None) => match message.pointer("/params/requestId") {
            Some(id) => Served::Cancel(id.clone()),
            None => Served::Other,
        },
        _ => Served::Other,
    }
}

/// The answer to `tools/call` request `id` of `params`.
fn called(pick: &Pick, id: Value, params: &Value) -> Value {
    match call_tool(pick, params) {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err(message) => rpc_error(id, -32602, &message),
    }
}

/// Answers `line`, or returns `None` for a notification or a response.
fn answer(pick: &mut Pick, line: &str) -> Option<Value> {
    let message: Value = match serde_json::from_str(line) {
        Ok(message) => message,
        Err(error) => {
            return Some(rpc_error(
                Value::Null,
                -32700,
                &format!("not JSON: {error}"),
            ));
        }
    };
    let Some(method) = message.get("method").and_then(Value::as_str) else {
        // We make no requests, so a result or error is a stray response. Else it's not a message.
        let response = message.get("result").is_some() || message.get("error").is_some();
        let id = message.get("id").cloned().unwrap_or(Value::Null);
        return (!response).then(|| rpc_error(id, -32600, "not a JSON-RPC request"));
    };
    // No ID, as in `notifications/initialized`, means a notification, which gets no answer.
    let id = message.get("id")?.clone();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => initialize(pick, &params),
        "ping" => json!({}),
        "tools/list" => json!({ "tools": tools(pick.grant.as_deref()) }),
        "tools/call" => return Some(called(pick, id, &params)),
        other => return Some(rpc_error(id, -32601, &format!("no method `{other}`"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Names this MCP session once. The client names a product that many agents may share.
fn identify(pick: &mut Pick, client: &str) {
    if pick.client.is_empty() {
        let suffix = game::new_key();
        let room = crate::cli::MOST_AGENT - 1 - suffix.len();
        let mut prefix: String = client
            .chars()
            .take(room)
            .map(|c| if crate::cli::agent_char(c) { c } else { '-' })
            .collect();
        prefix.truncate(prefix.floor_char_boundary(room));
        pick.client = format!("{prefix}-{suffix}");
    }
}

fn initialize(pick: &mut Pick, params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked
        .filter(|asked| VERSIONS.contains(asked))
        .unwrap_or(VERSIONS[0]);
    let name = params
        .pointer("/clientInfo/name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .unwrap_or("mcp");
    identify(pick, name);
    let instructions = match &pick.grant {
        Some(grant) => format!(
            "Your GGEngine session `{}` is limited to `{}`. Some arguments need extra \
             capabilities. Use `help` for a tool's requirements.",
            pick.client,
            grant.join(",")
        ),
        None => format!(
            "{INSTRUCTIONS}\n- Your name for edits, waits and retries is `{}`.",
            pick.client
        ),
    };
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "gg", "version": env!("CARGO_PKG_VERSION")},
        "instructions": instructions,
    })
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// `properties` and `required` make the input's JSON Schema.
struct Tool {
    name: &'static str,
    description: &'static str,
    properties: fn() -> Value,
    required: &'static [&'static str],
}

const TOOLS: &[Tool] = &[
    Tool {
        name: "help",
        description: "A tool's full reference, as `gg help` gives its command's: what it answers, \
                      field by field, its defaults and its failures' codes. The tool takes the \
                      arguments its schema lists in place of the command's options.",
        properties: || json!({"tool": {"type": "string", "description": "A tool's name, such as `wait`"}}),
        required: &["tool"],
    },
    Tool {
        name: "sessions",
        description: "The running games: each one's app, process, address, log, and what it \
                      waits for.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "art",
        description: "Makes art, with no game; `action` picks what. `look` answers a look, the style \
                      sprites are drawn in; `model` makes `.model` files' `models` from text, shows them from \
                      all round and names their faults by line; `bake` draws models and their clips into sprite \
                      sheets at `sheet`; `font` shows the letters `.font` files draw; `view` draws sheets as a player sees them into a PNG and \
                      says what reads or moves badly; `compare` holds `pictures` to others by name, \
                      `style` measures how a set looks and where it differs from another by more than chance, and `lineup` hides it among others for a \
                      judge; `lint` finds what the engine would read wrongly in them. `status` \
                      and `build` check and build the project's recipes (art/NAME.art), and tell what's \
                      wrong in the art they made (`found`). `craft` \
                      runs `steps` in a headless Craft `app`; `pixel` makes sheets and `pictures` \
                      pixel art.",
        properties: crate::art::properties,
        required: &["action"],
    },
    Tool {
        name: "status",
        description: "The game's ticks, pause and stop state, frames, entities, view size, open \
                      scene's file (`scene`) and whether it's `unsaved` or `edited`, the other \
                      scenes edited in play (`also_unsaved`), and what your `input` holds down \
                      (`held`).",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "scenario",
        description: "List a project's checks, or run one by name. A local UI case can step and press in a fresh paused play. Check the first difference or incomplete evidence before acting.",
        properties: || {
            json!({
                "name":{"type":"string","description":"The name in scenarios/ without .json. Omit to list."},
                "timeout_s":{"type":"integer","minimum":1,"default":TIMEOUT_S}
            })
        },
        required: &[],
    },
    Tool {
        name: "wait",
        description: "Call after saving an edit to the game's code, scenes, scripts, UIs or \
                      prefabs, before checking what it does. Waits until the game under `gg run` \
                      runs it, patched in or rebuilt and restarted from a snapshot, and answers \
                      each outcome since your last `wait` (`reloads`), the files the game reloaded \
                      and the `warnings` it logged: read them. Fails with `gg.build_failed` and \
                      rustc's errors, or `gg.crashed` or `gg.hung`; on `gg.timeout`, call it \
                      again. Give a revision, recipe or peer_ticks to check just that condition.",
        properties: || {
            json!({
                "revision":{"type":"string","description":"Wait for a rendered frame at this observation revision and the current viewport."},
                "recipe":{"type":"string","description":"Check publication of the named recipe for the inputs at call time."},
                "loaded":{"type":"string","description":"Also require the game to accept this PNG or JPEG output by path from the asset root."},
                "peer_ticks":{"type":"integer","minimum":1,"maximum":10000,"description":"Require agreement on this many consecutive settled ticks, starting now."},
                "timeout_s": {"type": "integer", "minimum": 1, "default": TIMEOUT_S,
                                 "description": "How long to wait, in seconds: kept under the \
                                                 time the client gives a call"}})
        },
        required: &[],
    },
    Tool {
        name: "retry",
        description: "Resends your last unanswered change (`api.timeout`, `api.closed`) so the \
                      game answers as it did without doing it twice.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "rebuild",
        description: "Rebuilds the game under `gg run`, starts it again from a snapshot and \
                      answers as `wait` does. Call it to rerun startup code. \
                      `fresh` starts the game afresh, its \
                      layers' `attach` building the world again, for an edit in `attach`.",
        properties: || {
            json!({"timeout_s": {"type": "integer", "minimum": 1, "default": TIMEOUT_S,
                                 "description": "How long to wait, in seconds; on \
                                                 `gg.timeout`, `wait` waits on for the build"},
                   "fresh": {"type": "boolean", "default": false,
                             "description": "Start the game afresh, not from a snapshot"},
                   "discard": {"type": "boolean", "default": false,
                               "description": "With `fresh`: start afresh even though the open \
                                               scene has unsaved edits, losing them"}})
        },
        required: &[],
    },
    Tool {
        name: "hold",
        description: "Call before an edit across several files: `gg run` holds the edits saved \
                      from now on, so a half-done edit never restarts the game. `release` lets \
                      go; `wait` fails with `gg.held` meanwhile.",
        properties: || {
            json!({"timeout_s": {"type": "integer", "minimum": 1, "default": HOLD_TIMEOUT_S,
                                 "description": "How long to wait for the run to hold, in \
                                                 seconds"}})
        },
        required: &[],
    },
    Tool {
        name: "release",
        description: "Call once an edit `hold` held is whole: `gg run` acts on every edit saved \
                      since, and the answer is as `wait`'s.",
        properties: || {
            json!({"timeout_s": {"type": "integer", "minimum": 1, "default": TIMEOUT_S,
                                 "description": "How long to wait, in seconds"}})
        },
        required: &[],
    },
    Tool {
        name: "pause",
        description: "Pauses the game's simulation.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "resume",
        description: "Runs the game's simulation in real time again.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "play",
        description: "Plays a copy of the game's world as edited in its place, until `stop`: \
                      edits apply to both, its ticks to the copy alone. A game already playing is \
                      left as it is.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "stop",
        description: "Stops the game: no tick runs, and its world is the world as edited, what a \
                      playing copy's ticks did dropped. Recorded runs and lockstep peers refuse \
                      it.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "step",
        description: "Runs up to the requested ticks at 64 per second and stays paused. \
                      Use observe to measure peaks and transitions in paused local play.",
        properties: || {
            json!({
                "ticks": {"type": "integer", "minimum": 1, "maximum": 10000, "default": 1},
                "observe": observe(),
            })
        },
        required: &[],
    },
    Tool {
        name: "scene",
        description: "Saves, opens or empties the open scene, the scene file `status` names, and \
                      answers the status. A save writes the world as edited, never the entities \
                      the game's code made, and every other scene edited in play. `open` and \
                      `new` can't be undone.",
        properties: || {
            json!({
                "action": {
                    "type": "string",
                    "enum": ["save", "open", "new"],
                    "description": "`save` writes the scene to its file, or to `path`, its file \
                                    from then on; `open` puts the entities of the file at `path` \
                                    in place of the scene's; `new` empties it. `open` and `new` \
                                    are refused while the scene has unsaved edits \
                                    (`scene.unsaved`), unless `discard`",
                },
                "path": {
                    "type": "string",
                    "description": "The scene file, from the game's asset root, as \
                                    `scenes/level2.ron`, or absolute",
                },
                "discard": {
                    "type": "boolean",
                    "default": false,
                    "description": "For `open` and `new`: whether to discard the open scene's \
                                    unsaved edits",
                },
                "replace": {
                    "type": "boolean",
                    "default": false,
                    "description": "For `save` with a `path`: whether to replace another file \
                                    there, for which the save is refused otherwise \
                                    (`scene.exists`)",
                },
            })
        },
        required: &["action"],
    },
    Tool {
        name: "capture",
        description: "Writes the game's view as a PNG as it's shown, the viewport and the game's \
                      `.ui` menus and HUDs included, and answers its `path` and size; `inline` \
                      puts the PNG in the answer too. `view_mode` shows a part of shading or an \
                      image the frame makes in place of the light, for this capture alone.",
        properties: || {
            json!({
                "own": {"type": "boolean", "default": false,
                        "description": "As the game shows it on its own, without the viewport"},
                "view_mode": {
                    "anyOf": [view_mode(), {"type": "array", "minItems": 1, "items": view_mode()}],
                    "description": format!("What this capture alone shows in place of the \
                                            light. An array is captured in order from one world \
                                            and answers an array. {VIEW_MODES}"),
                },
                "rect": {
                    "type": "array",
                    "items": {"type": "integer", "minimum": 0},
                    "minItems": 4,
                    "maxItems": 4,
                    "description": "The part of the view to keep, [x, y, width, height] in pixels \
                                    from its top left",
                },
                "most_side": {
                    "type": "integer",
                    "minimum": 1,
                    "description": format!("The most pixels the PNG's longer side has, scaled \
                                            down to it; {INLINED_SIDE} by default with `inline`"),
                },
                "inline": {"type": "boolean", "default": false,
                           "description": "Whether the answer holds the PNG too"},
                "paths": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "With `path_traced`, the paths a pixel to wait for (1024), as \
                                    long as pixels keep taking them. For many, give `timeout_s`; \
                                    or have `viewport` show `path_traced`, which adds paths up \
                                    between calls, and capture without `view_mode` later",
                },
                "bounces": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": gg_api::MOST_BOUNCES,
                    "description": "With a `view_mode` of `path_traced`, the most times a path \
                                    bounces (16): at 0, only light straight from lights, emitters \
                                    and the sky shows",
                },
                "timeout_s": {"type": "integer", "minimum": 1,
                              "description": "How long to wait for each capture, in seconds, else \
                                              as `gg mcp` does (30); the game then ends one given \
                                              `paths`"},
            })
        },
        required: &[],
    },
    Tool {
        name: "frames",
        description: "Writes the game's next `count` frames in a row, none skipped, as PNGs in \
                      `dir`, to see how the view settles, shimmers or trails through scripted \
                      `viewpoints`. Pause the game first to see the view alone change.",
        properties: || {
            json!({
                "dir": {"type": "string",
                        "description": "An absolute path to a directory that exists"},
                "count": {"type": "integer", "minimum": 1, "maximum": gg_api::MOST_FRAMES},
                "viewpoints": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": viewpoint(),
                        "required": ["position", "rotation", "projection"],
                    },
                    "description": "Each frame's viewpoint in turn, as `viewport`'s, the last \
                                    held for the frames after it",
                },
                "rect": {
                    "type": "array",
                    "items": {"type": "integer", "minimum": 0},
                    "minItems": 4,
                    "maxItems": 4,
                    "description": "The part of each frame to keep, [x, y, width, height]",
                },
                "view_mode": {
                    "anyOf": [view_mode(), {"type": "null"}],
                    "description": "What to show in place of the light, as `capture` takes it",
                },
            })
        },
        required: &["dir", "count"],
    },
    Tool {
        name: "viewport",
        description: "Sets parts of the view's settings, which the editor and other clients set \
                      too, the last to set a part winning, and answers them. Leave a part out to \
                      keep it; null gives it back to the game: give back what you set when done.",
        properties: || {
            json!({
                "viewpoint": {
                    "type": ["object", "null"],
                    "description": "Where the view is seen from, in place of the game's camera; \
                                    +Y is up, and no rotation looks down -Z",
                    "properties": viewpoint(),
                    "required": ["position", "rotation", "projection"],
                },
                "outline": {
                    "type": ["object", "null"],
                    "description": "An outline round entities and every entity under each",
                    "properties": {
                        "ids": {"type": "array", "items": id()},
                        "color": numbers(4, "Linear RGBA"),
                        "width": {"type": "number", "exclusiveMinimum": 0,
                                  "description": "In the view's pixels, at most 8"},
                    },
                    "required": ["ids", "color", "width"],
                },
                "grid": {
                    "type": ["string", "null"],
                    "enum": ["xy", "xz", "yz", null],
                    "description": "The plane a grid is drawn in: `xy` for 2D, `xz` the ground",
                },
                "colliders": {
                    "type": ["boolean", "null"],
                    "description": "Whether colliders' outlines show",
                },
                "view_mode": {
                    "anyOf": [view_mode(), {"type": "null"}],
                    "description": format!("What the view shows in place of its light, and \
                                            captures without their own: {VIEW_MODES}"),
                },
                "skip": {
                    "type": ["array", "null"],
                    "items": {"enum": passes()},
                    "description": "The passes the view leaves out, to find which one makes what \
                                    it shows; `[]` or null gives them back",
                },
                "max_fps": {
                    "type": ["integer", "null"],
                    "minimum": 1,
                    "description": "The most frames a second an embedded run renders: at 2 to 10 \
                                    the view changes frame by frame",
                },
                "render_scale": {
                    "type": ["number", "null"],
                    "minimum": 0.25,
                    "maximum": 1,
                    "description": "The share of the view's pixels rendered across and down",
                },
            })
        },
        required: &[],
    },
    Tool {
        name: "overlays",
        description: "Turns the game's debug overlays on and off by name, and answers each one's \
                      `name`, `group` and whether it's `on`. World overlays (colliders, \
                      velocities, bounds, names...) draw with the world, so `capture` shows them; \
                      stats and panels are UI, which it doesn't. Kept for the game's next runs. \
                      Leave every part out to read them.",
        properties: || {
            json!({
                "on": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Names to turn on: the engine's, such as `fps`, `colliders`, \
                                    `velocities` or `names`, or the game's own",
                },
                "off": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Names to turn off",
                },
                "only": {
                    "type": "boolean",
                    "description": "Turn every overlay off before `on` and `off` apply",
                },
                "view_mode": {
                    "type": ["string", "null"],
                    "enum": ["base_color", "normal", "vertex_normal", "metallic", "roughness",
                             "occlusion", "emissive", "specular_color", "direct_light",
                             "sky_light", "reflection", "diffuse_light", "specular_light",
                             "bounce_light", "traced_reflection", "reflection_rays", null],
                    "description": "The part of shading the view shows, as the bar's Render menu \
                                    picks it; the viewport's `view_mode` wins over it",
                },
                "skip": {
                    "type": "array",
                    "items": {"enum": passes()},
                    "description": "The passes the view leaves out, with the viewport's own",
                },
                "bar": {
                    "type": "boolean",
                    "description": "Whether the overlays' bar shows over the top of the view",
                },
            })
        },
        required: &[],
    },
    Tool {
        name: "pick",
        description: "The entity the view shows at a pixel, as a capture's PNG has it: its ID \
                      and name, null where none draws. A model's node gives the model's root, \
                      unless `within` names the model.",
        properties: || {
            json!({
                "at": numbers(2, "The pixel, [x, y] from the view's top left"),
                "within": {"type": "string",
                           "description": "The ID or name of a model's root or node: answers \
                                           its node at the pixel"},
            })
        },
        required: &["at"],
    },
    Tool {
        name: "cast",
        description: "What a ray hits first of the colliders: the entity, `point`, `normal` and \
                      `distance`. It's what a shot would hit, where `pick` says what shows. It \
                      goes from the camera through a pixel, or the view's middle. In a 2D game, \
                      give `from` and `to` for a line through the world: a shot, or whether a \
                      wall is between two characters.",
        properties: || {
            json!({
                "at": numbers(2, "The pixel, [x, y] from the view's top left; the view's \
                                  middle without it"),
                "from": numbers(2, "Where a line through a 2D world starts, [x, y]; with `to`"),
                "to": numbers(2, "Where the line ends, [x, y]"),
                "exclude": {"type": "string",
                            "description": "The ID or name of an entity whose colliders the ray \
                                            passes through"},
            })
        },
        required: &[],
    },
    Tool {
        name: "world_to_screen",
        description: "Where the view shows an entity or a world point: `at`, the pixel as `pick` \
                      takes it, null off the view; `turn`, the radians [right, up] the camera \
                      turns to face it; and `distance`.",
        properties: || {
            json!({
                "entity": {"type": "string", "description": "An entity's ID or name"},
                "point": numbers(3, "A world point, [x, y, z]"),
            })
        },
        required: &[],
    },
    Tool {
        name: "images",
        description: "The images the next frame makes that a `view_mode` can name: each one's \
                      debug name, what it holds and its size.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "pixel",
        description: "What shading took and made at one pixel, as numbers: the way to find \
                      what's wrong there, rather than reading a PNG by eye. Answers `at`, `size`, \
                      `ticks`, `entity`; the parts of shading `base_color`, `emissive`, \
                      `specular_color`, `normal`, `vertex_normal`, `metallic`, `roughness`, \
                      `occlusion`, `direct_light`, `sky_light`, `reflection`, `diffuse_light` and \
                      `specular_light`; and `shown`, `depth`, `distance` and `quantized`. `help` \
                      gives each one's units.",
        properties: || {
            json!({
                "at": numbers(2, "The pixel, [x, y] from the view's top left"),
                "own": {"type": "boolean", "default": false,
                        "description": "Whether to read the view as the game shows it on its \
                                        own, without the viewport"},
            })
        },
        required: &["at"],
    },
    Tool {
        name: "input",
        description: "Hands the game's layers input events, in order, as its window would. \
                      Release each key and button you press, and bring sticks and triggers back \
                      to rest, or give `hold`: the game holds them until then. `wait` events run \
                      ticks between events, and `action` events set the game's actions by name. \
                      Use observe with hold and presses alone to sample a paused local game.",
        properties: || {
            json!({
                "events": input(),
                "observe": observe(),
                "hold": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                    "description": "Ticks (64 a second) to hold what the events leave down, \
                                    then let go; the answer is the status then",
                },
            })
        },
        required: &["events"],
    },
    Tool {
        name: "actions",
        description: "The game's controls, to learn them without reading its code: each \
                      action's `name`, `kind`, what it `does` and its `bindings`, named as `input` \
                      hands them; and `controls`, what its layers read apart from actions.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "press",
        description: "Clicks a `.ui` button or widget by name, as a player would, and answers the \
                      `events` the UIs gave the game's layers: none when no UI took the click. \
                      Refused for a node that's disabled, hidden, behind open options, or not a \
                      button or widget.",
        properties: || {
            json!({
                "node": {"type": "string",
                         "description": "The node's name, as `ui` lists it: `play`, or `row:vsync` \
                                         in a list"},
                "ui": {
                    "type": "string",
                    "description": "The UI's name: needed only where several have the node",
                },
                "ticks": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                    "description": "Ticks to run after the click before answering",
                },
            })
        },
        required: &["node"],
    },
    Tool {
        name: "entities",
        description: "A page of the world's entities: each one's ID, name, parent, children and \
                      components' types; with `fields`, their values, as many entities' positions \
                      in one call.",
        properties: || {
            json!({
                "with": {"type": "string", "description": "Only those with this component"},
                "roots": {"type": "boolean", "default": false,
                          "description": "Only roots, not the nodes a model spawns"},
                "parent": {"type": "string",
                           "description": "Only this entity's children, by ID or name"},
                "name": {"type": "string",
                         "description": "Only those whose name holds this text, in any case"},
                "children": children(),
                "skip": {"type": "integer", "minimum": 0, "default": 0},
                "take": {"type": "integer", "minimum": 0, "maximum": 10000, "default": 100},
                "fields": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Fields to read of each entity: a component's type, or its \
                                    type, `.` and a path, as `Transform.translation`",
                },
                "since": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "An earlier `revision`: answers `unchanged: true` with no \
                                    entities when the world's list still has it; without filters \
                                    or `fields`",
                },
            })
        },
        required: &[],
    },
    Tool {
        name: "entity",
        description: "An entity: its ID, name, parent, children and components' values; `bounds` \
                      and `box` round what it draws; `touching`, what its colliders touch; and \
                      for a prefab's instance, `instance`, with what differs from its prefab.",
        properties: || json!({"id": entity(), "children": children()}),
        required: &["id"],
    },
    Tool {
        name: "get",
        description: "A component's value, or its field at a path, such as `translation.x` or \
                      `rect[1]`.",
        properties: || {
            let mut properties = field();
            properties["context"] = json!({"type": "boolean", "description": "Return id, value and observation including the edit revision"});
            properties
        },
        required: &["id", "component"],
    },
    Tool {
        name: "explain",
        description: "Compare a field's live value, authored value and default. Find its scene \
                      line and the game's declared units, action, consumer and test when known. \
                      Use the returned ID and values to guard a set.",
        properties: field,
        required: &["id", "component"],
    },
    Tool {
        name: "types",
        description: "The world's component types and the types they hold: fields and variants, \
                      with their types, bounds, defaults and docs, by which values are read and \
                      written. All of them run to some 100 KB: name those to ask about.",
        properties: || {
            json!({
                "names": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Only these types, such as `PointLight`, and those they hold",
                },
                "docs": {"type": "boolean", "default": true,
                         "description": "Whether types and fields carry their docs"},
            })
        },
        required: &[],
    },
    Tool {
        name: "hash",
        description: "The world's hash, its content's and its layout's.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "cells",
        description: "The world's cells, where `Cells` streams scene files in around its sources: \
                      the sources, and each cell's state. `world` is null without cells.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "spectrogram",
        description: "Draws a sound's file as a spectrogram PNG, which shows it to an agent that \
                      can't hear: time across, frequency up in octaves, louder brighter, and red \
                      along the top where it clips. Answers its `path` and what the sound \
                      measures. With `against`, compares it with a target: orange where it's \
                      louder, cyan where quieter, and the regions that differ most.",
        properties: || {
            json!({
                "sound": {"type": "string",
                          "description": "The file, confined to the asset root (as \
                                          `sounds/hit.wav`, or an absolute path inside it): WAV, \
                                          Ogg Vorbis, FLAC, MP3 or `.sound`"},
                "against": {"type": "string",
                            "description": "A target's file, confined to the asset root, to \
                                            compare the sound with"},
                "seconds": {"type": "array", "items": {"type": "number"},
                            "minItems": 2, "maxItems": 2,
                            "description": "From and to, in seconds"},
                "hz": {"type": "array", "items": {"type": "number", "exclusiveMinimum": 0},
                       "minItems": 2, "maxItems": 2,
                       "description": "From and to, in Hz"},
                "width": {"type": "integer", "minimum": 1, "maximum": gg_api::MOST_SPECTROGRAM[0],
                          "default": 512, "description": "Columns: time"},
                "height": {"type": "integer", "minimum": 1, "maximum": gg_api::MOST_SPECTROGRAM[1],
                           "default": 256, "description": "Rows: frequency"},
                "inline": {"type": "boolean", "default": true,
                           "description": "Whether the answer holds the PNG too"},
            })
        },
        required: &["sound"],
    },
    Tool {
        name: "fit_sound",
        description: "Fits a recording with a sound file of sine tones and bands of noise, short \
                      text to read and edit, written at `path`, and answers how near it comes \
                      (`compared`). Draw it with `spectrogram`, edit it, and compare again.",
        properties: || {
            json!({
                "sound": {"type": "string",
                          "description": "The recording's file, confined to the asset root \
                                          (relative, or an absolute path inside it)"},
                "path": {"type": "string",
                         "description": "The sound file to write inside the asset root, ending \
                                         `.sound`"},
                "tones": {"type": "integer", "minimum": 0, "maximum": gg_api::MOST_FIT_LAYERS,
                          "default": 16,
                          "description": "The most tones; with `bands`, 32 at most"},
                "bands": {"type": "integer", "minimum": 0, "maximum": gg_api::MOST_FIT_LAYERS,
                          "default": 6, "description": "The most bands of noise"},
            })
        },
        required: &["sound", "path"],
    },
    Tool {
        name: "refine_sound",
        description: "Moves a sound file's numbers to bring it nearer a recording, keeping its \
                      layers, comments and layout, and writes it. Use it on a file from \
                      `fit_sound`, or one written by hand. Waits up to 55 s.",
        properties: || {
            json!({
                "sound": {"type": "string",
                          "description": "The sound file (`.sound`), confined to the asset root \
                                          (relative, or an absolute path inside it)"},
                "against": {"type": "string",
                            "description": "The recording, confined to the asset root, to bring \
                                            it nearer"},
                "path": {"type": "string",
                         "description": "Where the refined file goes inside the asset root: \
                                         `sound` itself unless given"},
                "tries": {"type": "integer", "minimum": 1,
                          "maximum": gg_api::MOST_REFINE_TRIES, "default": 1000,
                          "description": "The most renders"},
            })
        },
        required: &["sound", "against"],
    },
    Tool {
        name: "assets",
        description: "A page of the game's assets by path from its asset root: each one's ID, \
                      kind and any `problem` with its ID file; and `orphans`, ID files whose \
                      assets are gone.",
        properties: || {
            json!({
                "kind": {
                    "type": "string",
                    "enum": gg_api::asset::KINDS,
                    "description": "Only those of this kind",
                },
                "skip": {"type": "integer", "minimum": 0, "default": 0},
                "take": {"type": "integer", "minimum": 0, "maximum": 10000, "default": 100},
            })
        },
        required: &[],
    },
    Tool {
        name: "ui",
        description: "Each UI the game's layers added from a `.ui` file, laid out, to check a \
                      layout as data: its `data`, and each node's `name`, `kind`, `rect`, `pixels` \
                      (as a capture has them), `visible`, `text`, value and `states`. Click one \
                      with `press`, and type into a text field with `input`'s `text`. With \
                      `check`, it needs no game: it reads the `.ui` and `.theme` files named, and \
                      answers each fault `found`, with its `file`, `line`, `column`, `code` and \
                      what to write instead. Call it after writing a UI file that no running game \
                      has loaded.",
        properties: || {
            json!({
                "check": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Files to check in place of listing UIs, by path from where \
                                    gg runs, or else from the asset root; [] for every one of the \
                                    project",
                },
                "theme": {
                    "type": "string",
                    "description": "With `check`: the theme to check the UI files with, named as \
                                    they are (the project's, or else the engine's default)",
                },
            })
        },
        required: &[],
    },
    Tool {
        name: "snapshot",
        description: "Saves the world whole as a snapshot file, which a run given `--restore` \
                      starts from.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "apply",
        description: "Applies operations in order as one edit, all or none, which `undo` takes \
                      back, and answers the IDs of the entities it made.",
        properties: || {
            json!({"operations": {
                "type": "array",
                "items": {"type": "object"},
                "description": "Each an object of one key, its kind: {\"set\": {\"id\", \
                                \"component\", \"path\", \"value\"}}, {\"create\": {\"id\"?, \
                                \"parent\"?, \"components\": {name: value}}}, {\"duplicate\": \
                                {\"id\", \"copies\"?}}, {\"delete\": {\"id\"}}, {\"add\": {\"id\", \
                                \"component\", \"value\"?}}, {\"remove\": {\"id\", \
                                \"component\"}}, {\"reparent\": {\"id\", \"parent\", \
                                \"in_place\"?}}, {\"unlink\": {\"id\"}}, {\"revert\": {\"id\", \
                                \"component\", \"path\"?}}. Values are JSON as `entity` shows \
                                them; a struct missing fields takes their defaults",
            }, "play": play(), "expect": expected(), "if_revision": revision(), "preview": preview()})
        },
        required: &["operations"],
    },
    Tool {
        name: "save_prefab",
        description: "Saves an entity and its descendants as a new prefab, writing over nothing, \
                      and links the entity to it as one edit. Answers the prefab's path and \
                      asset ID.",
        properties: || {
            json!({
                "id": entity(),
                "path": {
                    "type": "string",
                    "description": "The prefab's file, from the asset root, ending in `.prefab`; \
                                    in `prefabs/`, named after the entity, by default",
                },
            })
        },
        required: &["id"],
    },
    Tool {
        name: "set",
        description: "Sets a component's field at a path, such as `translation.x`, or the whole \
                      component for an empty path, as one edit, which `undo` takes back.",
        properties: || {
            json!({
                "id": entity(),
                "component": {"type": "string"},
                "path": {"type": "string", "default": ""},
                "value": {"description": "As `entity` shows values"},
                "expect": expected(),
                "if_revision": revision(),
                "preview": preview(),
                "play": play(),
            })
        },
        required: &["id", "component", "value"],
    },
    Tool {
        name: "undo",
        description: "Undoes an author's last edit, yours by default, and answers it, or null. \
                      Refused where another author set the same since (`ops.overwrites`), unless \
                      `force`, and where another edit took out what it goes under \
                      (`ops.entity_out`), until that one is undone.",
        properties: || json!({"author": author(), "force": force()}),
        required: &[],
    },
    Tool {
        name: "redo",
        description: "Redoes the last edit an author undid, yours by default, and answers it, or \
                      null. Refused and forced as `undo` is.",
        properties: || json!({"author": author(), "force": force()}),
        required: &[],
    },
    Tool {
        name: "edits",
        description: "Each author's edits, or one author's: the last of those `undo` and `redo` \
                      step through.",
        properties: || {
            json!({
                "author": author(),
                "last": {"type": "integer", "minimum": 0, "default": crate::MOST_EDITS},
            })
        },
        required: &[],
    },
    Tool {
        name: "debug",
        description: "Debugs the game's Luau scripts: sets `breakpoints`, does `action`, waits up \
                      to `wait_ms` for a stop, and answers where a script `stopped`, with its \
                      stack's locals. While a script is stopped, the game waits, and so do the \
                      tools but `debug`, `logs` and `sessions`: `continue` when done.",
        properties: || {
            json!({
                "breakpoints": {
                    "type": "object",
                    "description": "A script's breakpoints, in place of those it had; no lines \
                                    clears them",
                    "properties": {
                        "script": {
                            "type": "string",
                            "description": "Its path from the project's root, such as \
                                            `scripts/spin.luau`",
                        },
                        "lines": {"type": "array", "items": {"type": "integer", "minimum": 1}},
                    },
                    "required": ["script", "lines"],
                    "additionalProperties": false,
                },
                "action": {
                    "type": "string",
                    "enum": ["pause", "continue", "step_into", "step_over", "step_out"],
                },
                "wait_ms": {"type": "integer", "minimum": 0, "maximum": 10000, "default": 0,
                            "description": "How long to wait for a script to stop, if none has"},
            })
        },
        required: &[],
    },
    Tool {
        name: "logs",
        description: "The game's log's events at `level` or above, each its JSON log's line: the \
                      `last` few, or those since an earlier answer's `next` and `run`.",
        properties: || {
            json!({
                "level": {
                    "type": "string",
                    "enum": gg_api::LEVELS,
                    "default": "warn",
                },
                "from": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "An earlier answer's `next`, with that answer's `run`",
                },
                "run": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "The earlier answer's `run`",
                },
                "last": {
                    "type": "integer",
                    "minimum": 0,
                    "default": crate::MOST_LOG_LINES,
                },
                "code": {
                    "type": "string",
                    "description": "Only events whose `code` starts with this, as `script.`",
                },
            })
        },
        required: &[],
    },
    Tool {
        name: "system",
        description: "What the machine does as the game runs, read each second: how busy the CPUs \
                      are and the game's share, the busiest other processes, memory, battery and \
                      low-power mode, heat, and the GPU. Call it when frames are slow or uneven, \
                      before blaming the game.",
        properties: || {
            json!({
                "last": {
                    "type": "integer",
                    "minimum": 0,
                    "maximum": gg_api::system::KEPT_READINGS,
                    "default": gg_api::system::RECENT_READINGS,
                    "description": "How many of the latest readings, a second apart",
                },
            })
        },
        required: &[],
    },
];

/// List a tool if some arguments could run. The game and gg still check each call, including
/// its arguments and the method a retry repeats.
fn available(name: &str, grant: &[String]) -> bool {
    let has = |need: &str| grant.iter().any(|given| given == need);
    let name = match name {
        "art" => return false,
        "help" | "sessions" | "retry" => return true,
        "wait" => return has("read"),
        "scenario" => return has("read") && has("files"),
        "hold" | "release" | "rebuild" => return has("patch"),
        "pixel" => return has("view"),
        "set" => "apply",
        method => method,
    };
    let Some(method) = gg_api::method(name) else {
        return false;
    };
    method.needs.iter().all(|need| {
        has(need)
            || match (method.name, *need) {
                ("get" | "explain", "read") => grant.iter().any(|c| c.starts_with("read:")),
                ("apply", "write") => grant.iter().any(|c| c.starts_with("write:")),
                _ => false,
            }
    })
}

fn tools(grant: Option<&[String]>) -> Value {
    let tool = |tool: &Tool| {
        json!({
            "name": tool.name,
            "description": tool.description,
            "inputSchema": {
                "type": "object",
                "properties": (tool.properties)(),
                "required": tool.required,
            },
        })
    };
    TOOLS
        .iter()
        .filter(|item| grant.is_none_or(|given| available(item.name, given)))
        .map(tool)
        .collect()
}

/// The schema of an entity, in the form the tool API takes.
fn entity() -> Value {
    json!({"type": "string",
           "description": "An entity's ID, 16 hex digits, or else the `Name` of the one entity \
                           with it"})
}

/// The schema of how many child IDs an entity gives.
fn children() -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "default": game::MOST_CHILDREN,
        "description": "The most child IDs each entity gives",
    })
}

fn id() -> Value {
    json!({"type": "string", "description": "An entity's ID, 16 hex digits"})
}

fn field() -> Value {
    json!({
        "id": entity(),
        "component": {"type": "string"},
        "path": {"type": "string", "default": ""},
    })
}

fn observe() -> Value {
    json!({
        "type": "object",
        "description": "Returns initial and last values, numeric maxima and boolean edges with \
                        absolute and elapsed ticks. A rising edge ends the run early.",
        "properties": {
            "entity": entity(),
            "fields": {"type": "array", "minItems": 1, "maxItems": 8, "uniqueItems": true,
                       "items": {"type": "string", "description": "Numeric or boolean Component.path"}},
            "until": {"type": "object", "required": ["rising_edge"],
                      "properties": {"rising_edge": {"type": "string", "description": "One of fields"}}}
        },
        "required": ["entity", "fields"]
    })
}

fn revision() -> Value {
    json!({"type":"string", "description":"Require observation.revision on a local edit. Read again on api.stale_revision."})
}

fn preview() -> Value {
    json!({"type":"boolean", "description":"Validate on private copies without applying. Needs read and write."})
}

fn expected() -> Value {
    json!({
        "type": "object",
        "description": "Guard a single local set. Fails with api.stale_value if either target differs.",
        "properties": {
            "value": {"description": "Expected live value, as get returns it"},
            "authored": {"description": "For a kept edit, expected authored value if different"}
        },
        "required": ["value"]
    })
}

fn play() -> Value {
    json!({
        "type": "boolean",
        "default": false,
        "description": "Whether the edit changes only the copy a project's game plays, as a \
                        test's setup, which `stop` drops and a scene save leaves out",
    })
}

fn force() -> Value {
    json!({
        "type": "boolean",
        "default": false,
        "description": "Whether to put the edit's values back over another author's later sets",
    })
}

fn author() -> Value {
    json!({
        "type": "string",
        "description": "A name from `edits`. Omit it to undo or redo your own edits, or to \
                        list everyone's.",
    })
}

fn numbers(count: usize, description: &str) -> Value {
    json!({
        "type": "array",
        "items": {"type": "number"},
        "minItems": count,
        "maxItems": count,
        "description": description,
    })
}

/// Each gamepad button as `input` names it.
const PAD_BUTTONS: [&str; 17] = [
    "south",
    "east",
    "north",
    "west",
    "left_shoulder",
    "right_shoulder",
    "left_trigger",
    "right_trigger",
    "select",
    "start",
    "mode",
    "left_thumb",
    "right_thumb",
    "dpad_up",
    "dpad_down",
    "dpad_left",
    "dpad_right",
];

/// The schema of an input event's gamepad.
fn pad() -> Value {
    json!({
        "type": "integer",
        "minimum": 0,
        "default": 0,
        "description": "The gamepad's number",
    })
}

/// The schema of an object with one key. gg-api writes an enum's variant with a value that way.
fn variant(name: &str, value: Value) -> Value {
    json!({
        "type": "object",
        "properties": {name: value},
        "required": [name],
        "additionalProperties": false,
    })
}

fn view_mode() -> Value {
    json!({"anyOf": [
        {"type": "string", "minLength": 1, "maxLength": 64},
        variant("image", json!({"type": "string", "minLength": 1, "maxLength": 64})),
    ]})
}

fn viewpoint() -> Value {
    json!({
        "position": numbers(3, "[x, y, z]"),
        "rotation": numbers(4, "A unit quaternion, [x, y, z, w]"),
        "projection": {
            "type": "object",
            "description": "{\"Orthographic\": {\"height\", \"near\", \"far\"}} or \
                            {\"Perspective\": {\"fov\", \"near\"}}, fov vertical, in radians, as \
                            `entity` shows a camera's",
        },
    })
}

/// The passes' names, built from the API so the list can't fall behind it.
fn passes() -> Vec<Value> {
    (gg_api::Pass::ALL.iter())
        .map(|pass| serde_json::to_value(pass).expect("a pass's name"))
        .collect()
}

fn input() -> Value {
    json!({
        "type": "array",
        "description": "The events, each an object of one key, its kind, or a string for one that \
                        holds nothing",
        "items": {"anyOf": [
            variant("key", json!({
                "type": "object",
                "description": "A key went down or up, by its W3C `code`, such as `KeyW`, \
                                `Space` or `ShiftLeft`",
                "properties": {
                    "key": {"type": "string"},
                    "pressed": {"type": "boolean"},
                    "repeat": {
                        "type": "boolean",
                        "default": false,
                        "description": "Whether it's a press a held key repeats",
                    },
                },
                "required": ["key", "pressed"],
                "additionalProperties": false,
            })),
            variant("text", json!({
                "type": "string",
                "description": "Text a key's press typed, after the press",
            })),
            variant("cursor", numbers(2, "The cursor moved to [x, y], pixels from the view's top \
                                          left")),
            {
                "type": "string",
                "enum": ["cursor_entered", "cursor_left"],
                "description": "The cursor came over the view, or left it",
            },
            variant("motion", numbers(2, "The mouse's raw motion [x, y], right and down, moving \
                                          no cursor: to look about with it grabbed")),
            variant("button", json!({
                "type": "object",
                "description": "A mouse button went down or up",
                "properties": {
                    "button": {"anyOf": [
                        {"type": "string", "enum": ["left", "right", "middle", "back", "forward"]},
                        variant("other", json!({
                            "type": "integer",
                            "minimum": 0,
                            "maximum": 65535,
                            "description": "Another button, by its platform's number",
                        })),
                    ]},
                    "pressed": {"type": "boolean"},
                },
                "required": ["button", "pressed"],
                "additionalProperties": false,
            })),
            variant("scroll", json!({
                "description": "The wheel or a touchpad scrolled: positive y up, positive x left",
                "anyOf": [
                    variant("lines", numbers(2, "[x, y], as a wheel's notches go")),
                    variant("pixels", numbers(2, "[x, y], as a touchpad's go")),
                ],
            })),
            variant("focused", json!({
                "type": "boolean",
                "description": "The view gained or lost the keys",
            })),
            variant("wait", json!({
                "type": "integer",
                "minimum": 0,
                "maximum": 10000,
                "description": "Ticks (64 a second) to run before the events after it, as a \
                                key held across a jump; the answer is then the status",
            })),
            variant("aim", json!({
                "anyOf": [
                    {"type": "string"},
                    {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3},
                ],
                "description": "The ID or name of an entity, or a world point [x, y, z], to move \
                                the cursor onto where the view shows it",
            })),
            variant("pad_button", json!({
                "type": "object",
                "description": "A gamepad's button went down or up, by position: `south` is \
                                Xbox's A",
                "properties": {
                    "pad": pad(),
                    "button": {"type": "string", "enum": PAD_BUTTONS},
                    "pressed": {"type": "boolean"},
                },
                "required": ["button", "pressed"],
                "additionalProperties": false,
            })),
            variant("pad_stick", json!({
                "type": "object",
                "description": "A gamepad's stick moved",
                "properties": {
                    "pad": pad(),
                    "stick": {"type": "string", "enum": ["left", "right"]},
                    "value": numbers(2, "[x, y]: right and up positive, of length at most 1, \
                                         [0, 0] at rest"),
                },
                "required": ["stick", "value"],
                "additionalProperties": false,
            })),
            variant("pad_trigger", json!({
                "type": "object",
                "description": "A gamepad's trigger moved",
                "properties": {
                    "pad": pad(),
                    "trigger": {"type": "string", "enum": ["left", "right"]},
                    "value": {
                        "type": "number",
                        "minimum": 0,
                        "maximum": 1,
                        "description": "0 at rest, 1 all the way",
                    },
                },
                "required": ["trigger", "value"],
                "additionalProperties": false,
            })),
            variant("action", json!({
                "type": "object",
                "description": "One of the game's actions, by name as `actions` lists it, set to \
                                `value` through its first binding that gives it",
                "properties": {
                    "name": {"type": "string"},
                    "value": {"anyOf": [
                        {
                            "type": "number",
                            "minimum": -1,
                            "maximum": 1,
                            "description": "A button's 1 (the default) or 0; an axis's -1 to 1",
                        },
                        numbers(
                            2,
                            "A pair of axes' [x, y], each -1 to 1; a point's [x, y] in the world",
                        ),
                    ]},
                },
                "required": ["name"],
                "additionalProperties": false,
            })),
        ]},
    })
}

/// A tool's error is a result with `isError` set, as MCP specifies.
///
/// Fails with a protocol error for an unknown tool, or for arguments that aren't an object.
fn call_tool(pick: &Pick, params: &Value) -> Result<Value, String> {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .ok_or("`tools/call` names a tool in `name`")?;
    if !TOOLS.iter().any(|tool| tool.name == name) {
        return Err(format!("there's no tool `{name}`"));
    }
    let arguments = match params.get("arguments") {
        None | Some(Value::Null) => Map::new(),
        Some(Value::Object(arguments)) => arguments.clone(),
        Some(_) => return Err("a tool's `arguments` are an object".to_owned()),
    };
    let text = |text: String| json!({"type": "text", "text": text});
    let done = match run(pick, name, arguments) {
        Ok(Ran::Json(result)) => json!({"content": [text(result)], "isError": false}),
        Ok(Ran::Check(result)) => {
            json!({"content":[text(result.to_string())],"isError": result["state"] != "ready"})
        }
        Ok(Ran::Image(result, pngs)) => {
            let mut content = vec![text(result)];
            for png in pngs {
                let data = gg_core::base64::encode(&png);
                content.push(json!({"type": "image", "data": data, "mimeType": "image/png"}));
            }
            json!({"content": content, "isError": false})
        }
        Err(failure) => {
            let error = json!({"error": failure});
            json!({"content": [text(error.to_string())], "isError": true})
        }
    };
    Ok(done)
}

enum Ran {
    /// The answer's text: JSON, but `help`'s plain text.
    Json(String),
    Check(Value),
    Image(String, Vec<Vec<u8>>),
}

/// `help`'s answer: the tool's command's section of `gg help`, and how each view mode reads for
/// the tools that take one.
///
/// Fails with `gg.args` without `tool`, or for a name no tool has.
fn help(arguments: &Map<String, Value>) -> Result<String, Failure> {
    let tool = match arguments.get("tool") {
        Some(Value::String(tool)) => tool.as_str(),
        Some(other) => {
            return Err(Failure::new(
                codes::GG_ARGS,
                format!("`tool` is a tool's name, a string, not {other}"),
            ));
        }
        None => "",
    };
    if tool == "help" || !TOOLS.iter().any(|listed| listed.name == tool) {
        let known: Vec<String> = (TOOLS.iter())
            .filter(|listed| listed.name != "help")
            .map(|listed| format!("`{}`", listed.name))
            .collect();
        let message = format!("`tool` names a tool: one of {}", known.join(", "));
        return Err(Failure::new(codes::GG_ARGS, message));
    }
    let mut text = crate::section(&tool.replace('_', "-"))?;
    if VIEW_MODE_TOOLS.contains(&tool) {
        text += "\n\nHow each view mode reads: ";
        text += VIEW_MODE;
    }
    Ok(text)
}

/// Checks that every key of `arguments` is listed in `name`'s schema.
///
/// Fails with `gg.args` for an unknown tool or an unexpected argument key.
fn check_keys(name: &str, arguments: &Map<String, Value>) -> Result<(), Failure> {
    let Some(tool) = TOOLS.iter().find(|tool| tool.name == name) else {
        return Err(Failure::new(
            codes::GG_ARGS,
            format!("there's no tool `{name}`"),
        ));
    };
    let properties = (tool.properties)();
    let allowed = properties.as_object().expect("properties are an object");
    if let Some(key) = arguments.keys().find(|key| !allowed.contains_key(*key)) {
        let message = if allowed.is_empty() {
            format!("`{name}` takes no arguments, not `{key}`")
        } else {
            format!("`{name}` takes no `{key}` argument")
        };
        return Err(Failure::new(codes::GG_ARGS, message));
    }
    Ok(())
}

/// Validates `arguments` against `name`'s `gg_api` request type and schema bounds.
///
/// Fails with `gg.args` for missing required fields, wrong types, or out-of-range values.
fn validate_api_args(name: &str, arguments: &Map<String, Value>) -> Result<(), Failure> {
    let args_err = |message: String| Failure::new(codes::GG_ARGS, message);
    macro_rules! parse {
        ($ty:ty) => {
            serde_json::from_value::<$ty>(Value::Object(arguments.clone()))
                .map_err(|error| args_err(format!("invalid `{name}` arguments: {error}")))?
        };
    }
    match name {
        "step" => {
            let step = parse!(gg_api::Step);
            if let Some(observe) = step.observe {
                observe.validate().map_err(|why| args_err(why.to_owned()))?;
            }
            if !(1..=10_000).contains(&step.ticks) {
                return Err(args_err(format!(
                    "`ticks` is 1 to 10000, not {}",
                    step.ticks
                )));
            }
        }
        "scene" => {
            let _ = parse!(gg_api::Scene);
        }
        "pick" => {
            let _ = parse!(gg_api::Pick);
        }
        "cast" => {
            let _ = parse!(gg_api::Cast);
        }
        "world_to_screen" => {
            let _ = parse!(gg_api::WorldToScreen);
        }
        "input" => {
            let input = parse!(gg_api::Input);
            if let Some(observe) = input.observe {
                observe.validate().map_err(|why| args_err(why.to_owned()))?;
                if input.hold.is_none() {
                    return Err(args_err("observing input needs a hold".to_owned()));
                }
            }
            if let Some(hold) = input.hold
                && !(1..=10_000).contains(&hold)
            {
                return Err(args_err(format!("`hold` is 1 to 10000, not {hold}")));
            }
        }
        "press" => {
            let press = parse!(gg_api::Press);
            if let Some(ticks) = press.ticks
                && !(1..=10_000).contains(&ticks)
            {
                return Err(args_err(format!("`ticks` is 1 to 10000, not {ticks}")));
            }
        }
        "get" | "explain" => {
            let _ = parse!(gg_api::Field);
        }
        "apply" => {
            let _ = parse!(gg_api::Apply);
        }
        "save_prefab" => {
            let _ = parse!(gg_api::SavePrefab);
        }
        "undo" | "redo" => {
            let _ = parse!(gg_api::Undo);
        }
        "assets" => {
            let assets = parse!(gg_api::Assets);
            if assets.take > 10_000 {
                return Err(args_err(format!(
                    "`take` is 0 to 10000, not {}",
                    assets.take
                )));
            }
        }
        "debug" => {
            let debug = parse!(gg_api::Debug);
            if debug.wait_ms > 10_000 {
                return Err(args_err(format!(
                    "`wait_ms` is 0 to 10000, not {}",
                    debug.wait_ms
                )));
            }
            if let Some(breakpoints) = debug.breakpoints
                && breakpoints.lines.contains(&0)
            {
                return Err(args_err("`lines` are from 1, not 0".to_owned()));
            }
        }
        "overlays" => {
            let overlays = parse!(gg_api::Overlays);
            if let Some(Some(
                view_mode @ (gg_api::ViewMode::PathTraced | gg_api::ViewMode::Image(_)),
            )) = overlays.view_mode
            {
                return Err(args_err(format!(
                    "`overlays`'s `view_mode` takes a part of shading, not {view_mode:?}"
                )));
            }
        }
        "types" => {
            let _ = parse!(gg_api::Describe);
        }
        "fit_sound" => {
            let fit = parse!(gg_api::FitSound);
            let most = gg_api::MOST_FIT_LAYERS;
            if let Some(tones) = fit.tones
                && tones > most
            {
                return Err(args_err(format!("`tones` is 0 to {most}, not {tones}")));
            }
            if let Some(bands) = fit.bands
                && bands > most
            {
                return Err(args_err(format!("`bands` is 0 to {most}, not {bands}")));
            }
        }
        "refine_sound" => {
            let refine = parse!(gg_api::RefineSound);
            let most = gg_api::MOST_REFINE_TRIES;
            if let Some(tries) = refine.tries
                && !(1..=most).contains(&tries)
            {
                return Err(args_err(format!("`tries` is 1 to {most}, not {tries}")));
            }
        }
        "system" => {
            let ask = parse!(gg_api::system::Ask);
            let most = gg_api::system::KEPT_READINGS;
            if let Some(last) = ask.last
                && last > most
            {
                return Err(args_err(format!("`last` is 0 to {most}, not {last}")));
            }
        }
        "entities" => {
            let entities = parse!(gg_api::Entities);
            if entities.take > 10_000 {
                return Err(args_err(format!(
                    "`take` is 0 to 10000, not {}",
                    entities.take
                )));
            }
        }
        "entity" => {
            let _ = parse!(gg_api::Entity);
        }
        "edits" => {
            let _ = parse!(gg_api::Edits);
        }
        "viewport" => {
            let viewport = parse!(gg_api::ViewportSettings);
            if let Some(Some(scale)) = viewport.render_scale
                && (!scale.is_finite() || !(0.25..=1.0).contains(&scale))
            {
                return Err(args_err(format!(
                    "`render_scale` is 0.25 to 1, not {scale}"
                )));
            }
        }
        "frames" => {
            let frames = parse!(gg_api::Frames);
            if !(1..=gg_api::MOST_FRAMES).contains(&frames.count) {
                return Err(args_err(format!(
                    "`count` is 1 to {}, not {}",
                    gg_api::MOST_FRAMES,
                    frames.count
                )));
            }
        }
        "spectrogram" => {
            let spec = parse!(gg_api::Spectrogram);
            if let Some(width) = spec.width
                && !(1..=gg_api::MOST_SPECTROGRAM[0]).contains(&width)
            {
                return Err(args_err(format!(
                    "`width` is 1 to {}, not {width}",
                    gg_api::MOST_SPECTROGRAM[0]
                )));
            }
            if let Some(height) = spec.height
                && !(1..=gg_api::MOST_SPECTROGRAM[1]).contains(&height)
            {
                return Err(args_err(format!(
                    "`height` is 1 to {}, not {height}",
                    gg_api::MOST_SPECTROGRAM[1]
                )));
            }
            if let Some([lo, hi]) = spec.hz
                && (!lo.is_finite() || !hi.is_finite() || lo <= 0.0 || hi <= 0.0)
            {
                return Err(args_err("`hz` is two positive numbers".to_owned()));
            }
            if let Some([from, to]) = spec.seconds
                && (!from.is_finite() || !to.is_finite())
            {
                return Err(args_err("`seconds` is two finite numbers".to_owned()));
            }
        }
        _ => {}
    }
    Ok(())
}

/// Fails with `gg.args` for an unknown tool or invalid arguments. Otherwise fails like the call it
/// makes.
fn run(pick: &Pick, name: &str, mut arguments: Map<String, Value>) -> Result<Ran, Failure> {
    // `art` writes the user's files, so its grant check runs before parsing its arguments.
    if name == "art" {
        game::granted(pick, name, None)?;
        let asked = crate::art::from_arguments(arguments, pick.project.as_deref())?;
        return crate::art::art(&asked).map(|done| Ran::Json(done.to_string()));
    }
    check_keys(name, &arguments)?;
    let call = |method: &str, params: Value| {
        game::call(pick, method, params).map(|result| Ran::Json(result.get().to_owned()))
    };
    match name {
        "help" => help(&arguments).map(Ran::Json),
        "retry" => game::retry(pick).map(|result| Ran::Json(result.get().to_owned())),
        "sessions" => {
            game::sessions(pick.project.as_deref()).map(|sessions| Ran::Json(sessions.to_string()))
        }
        "ui" if arguments.values().any(|given| !given.is_null()) => {
            game::granted(pick, name, Some("read"))?;
            let asked = crate::ui::Check::from_arguments(&arguments, pick.project.as_deref())?;
            crate::ui::check(&asked).map(|checked| Ran::Json(checked.answer()))
        }
        _ if crate::NO_PARAMETERS.contains(&name) || name == "snapshot" => call(name, Value::Null),
        // `scene`'s and `save_prefab`'s paths stay as given: from the asset root.
        "step" | "scene" | "pick" | "cast" | "world_to_screen" | "input" | "press" | "get"
        | "explain" | "apply" | "save_prefab" | "undo" | "redo" | "assets" | "debug"
        | "overlays" | "types" | "fit_sound" | "system" => {
            validate_api_args(name, &arguments)?;
            call(name, Value::Object(arguments))
        }
        "refine_sound" => {
            validate_api_args(name, &arguments)?;
            let pick = Pick {
                timeout: pick.timeout.max(Duration::from_secs(REFINE_TIMEOUT_S)),
                ..pick.clone()
            };
            let answer = game::call(&pick, name, Value::Object(arguments))?;
            Ok(Ran::Json(answer.get().to_owned()))
        }
        "entities" | "entity" => {
            let most = match arguments.remove("children") {
                None | Some(Value::Null) => game::MOST_CHILDREN,
                Some(given) => given
                    .as_u64()
                    .and_then(|most| usize::try_from(most).ok())
                    .ok_or_else(|| {
                        let message = format!("`children` is a whole number, not {given}");
                        Failure::new(codes::GG_ARGS, message)
                    })?,
            };
            arguments.insert("children".to_owned(), json!(most));
            validate_api_args(name, &arguments)?;
            let answer = game::call(pick, name, Value::Object(arguments))?;
            let answer = game::fewer_children(answer.get(), name == "entity", most);
            Ok(Ran::Json(answer))
        }
        "edits" => {
            if arguments.get("last").is_none_or(Value::is_null) {
                arguments.insert("last".to_owned(), json!(crate::MOST_EDITS));
            }
            validate_api_args(name, &arguments)?;
            call(name, Value::Object(arguments))
        }
        "viewport" | "frames" => {
            // A name that isn't a variant's names an image, like in `capture`.
            if let Some(view_mode) = arguments.get_mut("view_mode")
                && !view_mode.is_null()
            {
                *view_mode = game::view_mode(view_mode)?;
            }
            validate_api_args(name, &arguments)?;
            call(name, Value::Object(arguments))
        }
        "set" => {
            let revision = arguments.remove("if_revision");
            let preview = arguments.remove("preview");
            let expect = arguments.remove("expect");
            let play = match arguments.remove("play") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(play)) => play,
                Some(given) => {
                    return Err(Failure::new(
                        codes::GG_ARGS,
                        format!("`play` is true or false, not {given}"),
                    ));
                }
            };
            match arguments.get("path") {
                None | Some(Value::Null) => {
                    arguments.insert("path".to_owned(), json!(""));
                }
                Some(Value::String(_)) => {}
                Some(given) => {
                    return Err(Failure::new(
                        codes::GG_ARGS,
                        format!("`path` is a string, not {given}"),
                    ));
                }
            }
            if let Err(error) =
                serde_json::from_value::<gg_api::Operation>(json!({"set": &arguments}))
            {
                return Err(Failure::new(
                    codes::GG_ARGS,
                    format!("invalid `set` arguments: {error}"),
                ));
            }
            let mut params = json!({"operations": [{"set": arguments}]});
            if let Some(expect) = expect {
                params["expect"] = expect;
            }
            if let Some(revision) = revision {
                params["if_revision"] = revision;
            }
            if let Some(preview) = preview {
                params["preview"] = preview;
            }
            validate_api_args("apply", params.as_object().expect("an apply is an object"))?;
            // `play` is left out unless true, because an older game's API refuses it.
            if play {
                params["play"] = json!(true);
            }
            call("apply", params)
        }
        "spectrogram" => {
            let inline = inline_of(&mut arguments, true)?;
            validate_api_args(name, &arguments)?;
            let taken = game::call(pick, name, Value::Object(arguments))?;
            captured_as(&[taken], false, inline)
        }
        "capture" => {
            let timeout = timeout_of(&mut arguments, pick.timeout)?;
            let inline = inline_of(&mut arguments, false)?;
            let params = capture_params(&mut arguments, inline)?;
            // An array of view modes answers an array, even of one.
            let (view_modes, listed) = match arguments.remove("view_mode") {
                None | Some(Value::Null) => (Vec::new(), false),
                Some(Value::Array(given)) if given.is_empty() => {
                    let message = "`view_mode` is a name, or an array of at least one";
                    return Err(Failure::new(codes::GG_ARGS, message));
                }
                Some(Value::Array(given)) => (view_modes_of(&given)?, true),
                Some(given) => (view_modes_of(&[given])?, false),
            };
            let pick = Pick {
                timeout,
                ..pick.clone()
            };
            let taken = game::captures(&pick, params, &view_modes)?;
            captured_as(&taken, listed, inline)
        }
        "pixel" => {
            let bad = |message: String| Failure::new(codes::GG_ARGS, message);
            let at = arguments.get("at").and_then(Value::as_array);
            let at = match at.map(|at| at.iter().map(Value::as_f64).collect::<Vec<_>>()) {
                Some(at) => match at[..] {
                    [Some(x), Some(y)] => pixel::checked([x, y])?,
                    _ => return Err(bad("`at` is [x, y], two numbers".to_owned())),
                },
                None => return Err(bad("`at` is [x, y], two numbers".to_owned())),
            };
            let own = match arguments.get("own") {
                None | Some(Value::Null) => false,
                Some(Value::Bool(own)) => *own,
                Some(given) => return Err(bad(format!("`own` is true or false, not {given}"))),
            };
            pixel::run(pick, at, own).map(|read| Ran::Json(read.to_string()))
        }
        "scenario" | "wait" | "rebuild" | "hold" | "release" => {
            let default = if name == "hold" {
                HOLD_TIMEOUT_S
            } else {
                TIMEOUT_S
            };
            let timeout = timeout_of(&mut arguments, Duration::from_secs(default))?;
            let check = |request| {
                crate::scenario::run(
                    &Pick {
                        timeout,
                        ..pick.clone()
                    },
                    request,
                )
                .map(Ran::Check)
            };
            let told = match name {
                "scenario" => {
                    let named = match arguments.remove("name") {
                        Some(Value::String(s)) => Some(s),
                        None => None,
                        _ => return Err(crate::bad("A scenario name is text.".into())),
                    };
                    return check(crate::scenario::Request::Named(named));
                }
                "wait" => {
                    if arguments.values().any(Value::is_null) {
                        return Err(crate::bad(
                            "Omit unused wait conditions instead of passing null.".into(),
                        ));
                    }
                    let scope =
                        serde_json::from_value::<crate::scenario::Scope>(Value::Object(arguments))
                            .map_err(|err| crate::bad(err.to_string()))?;
                    if let Some(request) = scope.request()? {
                        return check(request);
                    }
                    runs::wait(pick, timeout)?
                }
                "hold" | "release" => runs::hold(pick, name == "release", timeout)?,
                _ => {
                    let switch = |name: &str| match arguments.get(name) {
                        None | Some(Value::Null) => Ok(false),
                        Some(Value::Bool(on)) => Ok(*on),
                        Some(given) => {
                            let message = format!("`{name}` is true or false, not {given}");
                            Err(Failure::new(codes::GG_ARGS, message))
                        }
                    };
                    runs::rebuild(pick, timeout, switch("fresh")?, switch("discard")?)?
                }
            };
            Ok(Ran::Json(told.to_string()))
        }
        "logs" => {
            let level = match arguments.get("level") {
                None | Some(Value::Null) => "warn".to_owned(),
                Some(Value::String(level)) => level.to_ascii_lowercase(),
                Some(given) => {
                    let message = format!(
                        "`level` is `error`, `warn`, `info`, `debug` or `trace`, not {given}"
                    );
                    return Err(Failure::new(codes::GG_ARGS, message));
                }
            };
            if !gg_api::LEVELS.contains(&level.as_str()) {
                let message = format!(
                    "`level` is `error`, `warn`, `info`, `debug` or `trace`, not `{level}`"
                );
                return Err(Failure::new(codes::GG_ARGS, message));
            }
            let number = |name: &str| match arguments.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(given) => given.as_u64().map(Some).ok_or_else(|| {
                    let message = format!("`{name}` is a whole number, not {given}");
                    Failure::new(codes::GG_ARGS, message)
                }),
            };
            let last = number("last")?.unwrap_or(crate::MOST_LOG_LINES as u64);
            let mut params = match (number("from")?, number("run")?) {
                // A cursor numbers one run's events, and a restart starts the numbers again.
                (Some(_), None) => {
                    let message = "takes `from` with the `run` of the answer it came from";
                    return Err(Failure::new(codes::GG_ARGS, message));
                }
                (Some(from), run) => json!({"level": level, "from": from, "run": run}),
                (None, _) => json!({"level": level, "last": last}),
            };
            // Left out unless given, because an older game's API refuses it.
            match arguments.get("code") {
                None | Some(Value::Null) => {}
                Some(Value::String(code)) => params["code"] = json!(code),
                Some(given) => {
                    let message = format!("`code` is a code's start, as `script.`, not {given}");
                    return Err(Failure::new(codes::GG_ARGS, message));
                }
            }
            let read: LogEvents = game::connect(pick)?.call_as("logs", params)?;
            let events: Vec<&str> = read.events.iter().map(|event| event.get()).collect();
            Ok(Ran::Json(format!(
                r#"{{"run":{},"next":{},"missed":{},"events":[{}]}}"#,
                read.run,
                read.next,
                read.missed,
                events.join(",")
            )))
        }
        other => Err(Failure::new(
            codes::GG_ARGS,
            format!("there's no tool `{other}`"),
        )),
    }
}

/// `capture`'s params of a tool's `arguments`, but its view modes.
///
/// An inlined PNG is scaled down to what a model reads ([`INLINED_SIDE`]), unless `most_side`
/// says otherwise. Parts not given are left out, because an older game's API refuses some.
///
/// Fails with `gg.args` for wrong-typed `own`, `rect`, `most_side`, `paths` or `bounces`, or a
/// `most_side` or `paths` of 0.
fn capture_params(arguments: &mut Map<String, Value>, inline: bool) -> Result<Value, Failure> {
    let mut params = Map::new();
    match arguments.remove("own") {
        None | Some(Value::Null) => {}
        Some(Value::Bool(own)) => {
            params.insert("own".to_owned(), json!(own));
        }
        Some(given) => {
            return Err(Failure::new(
                codes::GG_ARGS,
                format!("`own` is true or false, not {given}"),
            ));
        }
    }
    match arguments.remove("rect") {
        None | Some(Value::Null) => {}
        Some(given) => {
            let rect = serde_json::from_value::<[u32; 4]>(given.clone()).map_err(|_| {
                Failure::new(
                    codes::GG_ARGS,
                    format!("`rect` is [x, y, width, height], four whole numbers, not {given}"),
                )
            })?;
            params.insert("rect".to_owned(), json!(rect));
        }
    }
    match arguments.remove("most_side") {
        None | Some(Value::Null) => {}
        Some(given) => {
            let side = given
                .as_u64()
                .and_then(|side| u32::try_from(side).ok())
                .filter(|&side| side >= 1)
                .ok_or_else(|| {
                    Failure::new(
                        codes::GG_ARGS,
                        format!("`most_side` is a whole number above 0, not {given}"),
                    )
                })?;
            params.insert("most_side".to_owned(), json!(side));
        }
    }
    for (name, least) in [("paths", 1), ("bounces", 0)] {
        match arguments.remove(name) {
            None | Some(Value::Null) => {}
            Some(given) => {
                let count = given.as_u64().filter(|&count| count >= least);
                let count = count.ok_or_else(|| {
                    Failure::new(
                        codes::GG_ARGS,
                        format!("`{name}` is a whole number from {least}, not {given}"),
                    )
                })?;
                params.insert(name.to_owned(), json!(count));
            }
        }
    }
    if inline && !params.contains_key("most_side") {
        params.insert("most_side".to_owned(), json!(INLINED_SIDE));
    }
    Ok(Value::Object(params))
}

/// Takes `timeout_s` from `arguments`: `default` if not given.
///
/// Fails with `gg.args` for one that isn't a whole number of seconds above 0.
fn timeout_of(arguments: &mut Map<String, Value>, default: Duration) -> Result<Duration, Failure> {
    match arguments.remove("timeout_s") {
        None | Some(Value::Null) => Ok(default),
        Some(given) => match given.as_u64() {
            Some(seconds) if seconds > 0 => Ok(Duration::from_secs(seconds)),
            _ => {
                let message = format!("`timeout_s` is a whole number of seconds, not {given}");
                Err(Failure::new(codes::GG_ARGS, message))
            }
        },
    }
}

/// Takes `inline` from `arguments`: `default` if not given.
///
/// Fails with `gg.args` for a value that isn't true or false.
fn inline_of(arguments: &mut Map<String, Value>, default: bool) -> Result<bool, Failure> {
    match arguments.remove("inline") {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(inline)) => Ok(inline),
        Some(given) => {
            let message = format!("`inline` is true or false, not {given}");
            Err(Failure::new(codes::GG_ARGS, message))
        }
    }
}

/// Fails with `gg.args` for a view mode that isn't a name or an image's.
fn view_modes_of(given: &[Value]) -> Result<Vec<Value>, Failure> {
    given.iter().map(game::view_mode).collect()
}

/// The answers, naming each PNG's path so an agent's context needn't hold every capture.
///
/// The answer is an array if `listed`, else the one capture's answer. With `inline`, each PNG
/// follows too, in order.
///
/// Fails with `gg.io` if a PNG it inlines can't be read.
fn captured_as(taken: &[Box<RawValue>], listed: bool, inline: bool) -> Result<Ran, Failure> {
    let answer = match taken {
        [one] if !listed => one.get().to_owned(),
        _ => game::joined(taken),
    };
    if !inline {
        return Ok(Ran::Json(answer));
    }
    let mut pngs = Vec::with_capacity(taken.len());
    for captured in taken {
        let result: Value = serde_json::from_str(captured.get()).unwrap_or(Value::Null);
        let path = result
            .get("path")
            .and_then(Value::as_str)
            .unwrap_or_default();
        pngs.push(fs::read(path).map_err(|error| {
            Failure::new(
                codes::GG_IO,
                format!("can't read the capture {path}: {error}"),
            )
        })?);
    }
    Ok(Ran::Image(answer, pngs))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pick() -> Pick {
        Pick {
            pid: None,
            app: None,
            timeout: Duration::from_secs(1),
            client: "mcp".to_owned(),
            grant: None,
            project: None,
        }
    }

    #[test]
    fn mcp_profiles_list_only_tools_their_grants_can_use() {
        for profile in ["inspector", "playtester"] {
            let args = ["mcp", "--profile", profile].map(str::to_owned);
            let crate::cli::Command::Mcp(mut pick) = crate::cli::parse(&args).unwrap() else {
                panic!("expected an MCP session");
            };
            let greeting = initialize(&mut pick, &Value::Null);
            let instructions = greeting["instructions"].as_str().unwrap();
            assert!(instructions.contains("read,view"));
            let reply = answer(&mut pick, r#"{"id":1,"method":"tools/list"}"#).unwrap();
            let tools = reply["result"]["tools"].as_array().unwrap();
            let lists = |name: &str| tools.iter().any(|tool| tool["name"] == name);
            for name in ["help", "get", "capture", "pixel", "system", "wait"] {
                assert!(lists(name), "{profile}: {name}");
            }
            for name in ["step", "press", "input", "play", "actions"] {
                assert_eq!(lists(name), profile == "playtester", "{profile}: {name}");
            }
            for name in [
                "apply",
                "set",
                "rebuild",
                "hold",
                "release",
                "art",
                "scene",
                "snapshot",
                "scenario",
                "frames",
                "fit_sound",
                "debug",
            ] {
                assert!(!lists(name), "{profile}: {name}");
            }
        }
        let typed = ["read:Shard".to_owned(), "write:Sprite".to_owned()];
        for name in ["set", "apply", "get", "explain"] {
            assert!(available(name, &typed), "{name}");
        }
        for name in ["entities", "undo", "system", "logs", "save_prefab"] {
            assert!(!available(name, &typed), "{name}");
        }
    }

    /// Each tool reaches the game, or answers itself. A game of no process stands for one, so no
    /// running game is called.
    #[test]
    fn every_tool_is_run() {
        let pick = Pick {
            pid: Some(u32::MAX),
            ..pick()
        };
        for tool in TOOLS {
            // They wait for a game to start.
            if ["wait", "rebuild", "hold", "release"].contains(&tool.name) {
                continue;
            }
            if let Err(failure) = run(&pick, tool.name, Map::new()) {
                assert!(
                    !failure.message.starts_with("there's no tool"),
                    "{}: {}",
                    tool.name,
                    failure.message
                );
            }
        }
    }

    #[test]
    fn scenarios_list_without_a_game_and_check_every_grant_before_play() {
        let mut pick = pick();
        pick.project = Some(
            std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/project.ron"),
        );
        pick.grant = Some(vec![
            "files".to_owned(),
            "read".to_owned(),
            "play".to_owned(),
        ]);
        let named = |args| {
            let result = call_tool(&pick, &json!({"name":"scenario","arguments":args})).unwrap();
            let body: Value =
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
            (result["isError"].clone(), body)
        };
        let (error, index) = named(json!({}));
        assert_eq!(error, false);
        assert!(
            index["scenarios"]
                .as_array()
                .unwrap()
                .iter()
                .any(|case| case["name"] == "confirm"
                    && case["steps"] == json!(["step", "press"])
                    && case["requires"] == "paused_local_play"
                    && case["advances_play"] == true)
        );
        for (name, code) in [("confirm", "api.ungranted"), ("../confirm", "gg.args")] {
            let (error, body) = named(json!({"name":name}));
            assert_eq!(error, true);
            assert_eq!(body["error"]["code"], code);
        }
    }

    /// The tools gg does itself keep to `--grant` too. A game of no process stands for one, and
    /// each call is refused before it would run Python or reach a `gg run`.
    #[test]
    fn ggs_own_tools_keep_to_the_grant() {
        let granted = |grant: &[&str]| Pick {
            pid: Some(u32::MAX),
            grant: Some(
                grant
                    .iter()
                    .map(|&capability| capability.to_owned())
                    .collect(),
            ),
            ..pick()
        };
        let arguments = |tool: &str| match tool {
            "art" => json!({"action": "run"}),
            _ => json!({"timeout_s": 1}),
        };
        let code = |pick: &Pick, tool: &str| {
            let Value::Object(arguments) = arguments(tool) else {
                unreachable!("arguments are an object");
            };
            run(pick, tool, arguments).err().map(|failure| failure.code)
        };
        let ungranted = Some(gg_api::codes::API_UNGRANTED.as_str().to_owned());
        let tools = ["art", "rebuild", "hold", "release"];
        let seen = tools.map(|tool| code(&granted(&["read", "view", "play"]), tool));
        assert_eq!(seen, [(); 4].map(|()| ungranted.clone()), "{tools:?}");
        assert_eq!(code(&granted(&["read:Shard"]), "wait"), ungranted);
        // `art` runs Python as the user, which could do all the rest.
        assert_eq!(code(&granted(&["patch", "files"]), "art"), ungranted);
        // Without a grant, `art` reads its arguments: `run` takes `file` or `code`.
        assert_eq!(
            code(&pick(), "art"),
            Some(codes::GG_ARGS.as_str().to_owned())
        );
    }

    #[test]
    fn a_capture_inlines_its_png_only_if_asked() {
        let path = std::env::temp_dir().join(format!("gg-mcp-capture-{}.png", std::process::id()));
        fs::write(&path, b"a png").expect("written");
        let captured = json!({"path": path, "ticks": 3}).to_string();
        let taken = [RawValue::from_string(captured.clone()).expect("JSON")];
        let named = captured_as(&taken, false, false);
        let inlined = captured_as(&taken, false, true);
        let listed = captured_as(&taken, true, true);
        let _ = fs::remove_file(&path);
        assert!(matches!(named, Ok(Ran::Json(answer)) if answer == captured));
        assert!(matches!(inlined, Ok(Ran::Image(answer, pngs))
            if answer == captured && pngs == [b"a png"]));
        // A listed view mode answers an array, even of one.
        assert!(matches!(listed, Ok(Ran::Image(answer, pngs))
            if answer == format!("[{captured}]") && pngs.len() == 1));
        let gone = captured_as(&taken, true, true)
            .err()
            .map(|failure| failure.code);
        assert_eq!(gone.as_deref(), Some(codes::GG_IO.as_str()));
    }

    #[test]
    fn several_captures_answer_an_array_with_each_png() {
        let dir = std::env::temp_dir();
        let paths = ["a", "b"]
            .map(|name| dir.join(format!("gg-mcp-capture-{name}-{}.png", std::process::id())));
        let taken = paths.clone().map(|path| {
            fs::write(&path, path.to_string_lossy().as_bytes()).expect("written");
            RawValue::from_string(json!({"path": path}).to_string()).expect("JSON")
        });
        let named = captured_as(&taken, true, false);
        let inlined = captured_as(&taken, true, true);
        for path in &paths {
            let _ = fs::remove_file(path);
        }
        let Ok(Ran::Json(named)) = named else {
            panic!("JSON");
        };
        let named: Value = serde_json::from_str(&named).expect("JSON");
        assert_eq!(named, json!([{"path": paths[0]}, {"path": paths[1]}]));
        let Ok(Ran::Image(_, pngs)) = inlined else {
            panic!("images");
        };
        let want = paths.map(|path| path.to_string_lossy().into_owned().into_bytes());
        assert_eq!(pngs, want);
    }

    /// `capture`'s and `viewport`'s `view_mode` take a name or an image's (spaces allowed).
    /// `capture`'s `view_mode` also takes an array.
    #[test]
    fn view_mode_is_listed_for_capture_and_viewport_and_read_as_the_apis() {
        use gg_api::ViewMode;

        let listed = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let listed = answer(&mut pick(), listed).expect("answered");
        let tools = listed["result"]["tools"].as_array().expect("tools");
        let view_mode = |name: &str| {
            let tool = tools.iter().find(|tool| tool["name"] == name);
            tool.unwrap_or_else(|| panic!("a `{name}` tool"))["inputSchema"]["properties"]
                ["view_mode"]
                .clone()
        };
        let (capture, viewport) = (view_mode("capture"), view_mode("viewport"));
        assert!(capture["anyOf"][1]["type"] == "array", "{capture}");
        assert!(viewport["anyOf"][1]["type"] == "null", "{viewport}");
        // Both descriptions name each of the API's variants.
        let variants = [
            ViewMode::BaseColor,
            ViewMode::Normal,
            ViewMode::VertexNormal,
            ViewMode::Metallic,
            ViewMode::Roughness,
            ViewMode::Occlusion,
            ViewMode::Emissive,
            ViewMode::SpecularColor,
            ViewMode::DirectLight,
            ViewMode::SkyLight,
            ViewMode::Reflection,
            ViewMode::DiffuseLight,
            ViewMode::SpecularLight,
            ViewMode::BounceLight,
            ViewMode::TracedReflection,
            ViewMode::ReflectionRays,
            ViewMode::PathTraced,
        ];
        for description in [&capture["description"], &viewport["description"]] {
            let description = description.as_str().expect("described");
            for variant in &variants {
                let name = serde_json::to_value(variant).expect("a name");
                let name = name.as_str().expect("a string");
                assert!(description.contains(&format!("`{name}`")), "{name}");
            }
        }
        let view_modes = view_modes_of(&[
            json!("roughness"),
            json!("bounce_light"),
            json!("view depth"),
            json!({"image": "id"}),
        ]);
        let want = [
            json!("roughness"),
            json!("bounce_light"),
            json!({"image": "view depth"}),
            json!({"image": "id"}),
        ];
        assert_eq!(view_modes.expect("view modes"), want);
        assert!(view_modes_of(&[json!(3)]).is_err());
    }

    #[test]
    fn skip_is_listed_for_viewport_by_the_apis_names() {
        let listed = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let listed = answer(&mut pick(), listed).expect("answered");
        let tools = listed["result"]["tools"].as_array().expect("tools");
        let viewport = tools.iter().find(|tool| tool["name"] == "viewport");
        let skip = &viewport.expect("a `viewport` tool")["inputSchema"]["properties"]["skip"];
        assert_eq!(skip["type"], json!(["array", "null"]));
        let names = gg_api::Pass::ALL.map(|pass| serde_json::to_value(pass).expect("a name"));
        assert_eq!(skip["items"]["enum"], json!(names));
    }

    /// A field no request takes, so that its refusal lists the fields it takes.
    const NO_FIELD: &str = "\u{1}";

    /// The fields gg-api's request type `$ty` takes, as its refusal of an unknown field lists them.
    ///
    /// Every request type denies unknown fields. A macro names the type without naming serde's
    /// traits, which gg doesn't depend on.
    macro_rules! fields {
        ($ty:ty) => {{
            let unknown = Value::Object(Map::from_iter([(NO_FIELD.to_owned(), Value::Null)]));
            fields_listed(
                stringify!($ty),
                serde_json::from_value::<$ty>(unknown).err(),
            )
        }};
    }

    /// The fields serde's refusal of [`NO_FIELD`] lists: "unknown field `..`, expected one of `a`,
    /// `b`", "expected `a`", or "there are no fields".
    fn fields_listed(of: &str, refused: Option<serde_json::Error>) -> Vec<String> {
        let refused = refused.unwrap_or_else(|| panic!("{of} refuses unknown fields"));
        let refused = refused.to_string();
        let expected = (refused.strip_prefix("unknown field `\u{1}`, "))
            .unwrap_or_else(|| panic!("{of} refuses an unknown field so: {refused}"));
        if expected.starts_with("there are no fields") {
            return Vec::new();
        }
        let fields = expected.split('`').skip(1).step_by(2);
        fields.map(str::to_owned).collect()
    }

    /// Each tool's properties are its request's fields, as gg-api has them, so neither falls
    /// behind the other.
    ///
    /// A field a tool leaves out, or a property only gg reads, is listed with the reason. A tool
    /// gg answers itself is listed too, so that a new tool can't go unchecked.
    #[test]
    fn each_tools_properties_are_its_requests_fields() {
        let none = Vec::new;
        let mapped: Vec<Mapped> = vec![
            ("status", "status", none(), &[], &[]),
            ("pause", "pause", none(), &[], &[]),
            ("resume", "resume", none(), &[], &[]),
            ("play", "play", none(), &[], &[]),
            ("stop", "stop", none(), &[], &[]),
            ("hash", "hash", none(), &[], &[]),
            ("cells", "cells", none(), &[], &[]),
            // gg checks files itself.
            ("ui", "ui", none(), &[], &["check", "theme"]),
            ("images", "images", none(), &[], &[]),
            ("actions", "actions", none(), &[], &[]),
            ("step", "step", fields!(gg_api::Step), &[], &[]),
            ("scene", "scene", fields!(gg_api::Scene), &[], &[]),
            // The game names the PNG's path. Only `pixel` supplies `at` and `probe`.
            // gg reads the PNG to inline it, and gives up on one that takes too long.
            (
                "capture",
                "capture",
                fields!(gg_api::Capture),
                &["path", "at", "probe"],
                &["inline", "timeout_s"],
            ),
            ("frames", "frames", fields!(gg_api::Frames), &[], &[]),
            // The game names the PNG's path. gg reads the PNG to inline it.
            (
                "spectrogram",
                "spectrogram",
                fields!(gg_api::Spectrogram),
                &["path"],
                &["inline"],
            ),
            (
                "fit_sound",
                "fit_sound",
                fields!(gg_api::FitSound),
                &[],
                &[],
            ),
            (
                "refine_sound",
                "refine_sound",
                fields!(gg_api::RefineSound),
                &[],
                &[],
            ),
            (
                "viewport",
                "viewport",
                fields!(gg_api::ViewportSettings),
                &[],
                &[],
            ),
            ("overlays", "overlays", fields!(gg_api::Overlays), &[], &[]),
            ("pick", "pick", fields!(gg_api::Pick), &[], &[]),
            ("cast", "cast", fields!(gg_api::Cast), &[], &[]),
            (
                "world_to_screen",
                "world_to_screen",
                fields!(gg_api::WorldToScreen),
                &[],
                &[],
            ),
            ("input", "input", fields!(gg_api::Input), &[], &[]),
            ("press", "press", fields!(gg_api::Press), &[], &[]),
            ("entities", "entities", fields!(gg_api::Entities), &[], &[]),
            ("entity", "entity", fields!(gg_api::Entity), &[], &[]),
            ("get", "get", fields!(gg_api::Field), &[], &[]),
            (
                "explain",
                "explain",
                fields!(gg_api::Field),
                &["context"],
                &[],
            ),
            ("types", "types", fields!(gg_api::Describe), &[], &[]),
            ("assets", "assets", fields!(gg_api::Assets), &[], &[]),
            // The game names the file. Only the supervisor can hold the frame for a quit.
            (
                "snapshot",
                "snapshot",
                fields!(gg_api::Snapshot),
                &["path", "quit", "prepare"],
                &[],
            ),
            // A gesture is an editor's drag.
            ("apply", "apply", fields!(gg_api::Apply), &["gesture"], &[]),
            (
                "save_prefab",
                "save_prefab",
                fields!(gg_api::SavePrefab),
                &[],
                &[],
            ),
            // `set` is an `apply` of one `set` operation, and `play` is the apply's.
            (
                "set",
                "apply",
                set_fields(),
                &[],
                &["play", "expect", "if_revision", "preview"],
            ),
            ("undo", "undo", fields!(gg_api::Undo), &[], &[]),
            ("redo", "redo", fields!(gg_api::Undo), &[], &[]),
            ("edits", "edits", fields!(gg_api::Edits), &[], &[]),
            ("debug", "debug", fields!(gg_api::Debug), &[], &[]),
            // A wait would hold the call; `from` reads on from an answer.
            ("logs", "logs", fields!(gg_api::Logs), &["wait_ms"], &[]),
            ("system", "system", fields!(gg_api::system::Ask), &[], &[]),
        ];
        // Answered by gg itself, not by one of the game's methods.
        let gg_alone = [
            "help", "sessions", "wait", "scenario", "retry", "rebuild", "hold", "release", "pixel",
            "art",
        ];
        let listed = tools(None);
        let listed = listed.as_array().expect("tools");
        let names: Vec<&str> = (listed.iter())
            .map(|tool| tool["name"].as_str().expect("a name"))
            .collect();
        let checked: Vec<&str> = (mapped.iter().map(|&(tool, ..)| tool))
            .chain(gg_alone)
            .collect();
        let mut sorted = (names.clone(), checked.clone());
        sorted.0.sort_unstable();
        sorted.1.sort_unstable();
        assert_eq!(sorted.0, sorted.1, "each tool is checked once");
        // The methods no tool calls, each with why. So a method added to gg-api gets a tool, or a
        // reason here.
        let no_tool = [
            ("hello", "each call's connection says it"),
            ("prove", "each call's connection says it"),
            ("ping", "`sessions` and `wait` say whether a game answers"),
            ("view", "an editor's shared memory; `capture` is a tool's"),
            ("patch", "`gg run` patches a game, as `rebuild` asks"),
            ("note", "`gg run` notes what it does to a game"),
            ("quit", "no tool ends the game"),
        ];
        for method in gg_api::METHODS {
            let tooled = mapped.iter().any(|&(_, called, ..)| called == method);
            let why = no_tool.iter().find(|&&(named, _)| named == method);
            assert!(
                tooled != why.is_some(),
                "`{method}` is a tool's method, or `no_tool` says why it isn't, never both: {why:?}"
            );
        }
        for (tool, method, fields, left_out, added) in mapped {
            assert!(gg_api::METHODS.contains(&method), "{tool}: `{method}`");
            for field in left_out {
                assert!(fields.iter().any(|given| given == field), "{tool}: {field}");
            }
            for field in added {
                assert!(
                    !fields.iter().any(|given| given == field),
                    "{tool}: {field}"
                );
            }
            let mut want: Vec<&str> = (fields.iter().map(String::as_str))
                .filter(|field| !left_out.contains(field))
                .chain(added.iter().copied())
                .collect();
            want.sort_unstable();
            let at = names.iter().position(|&name| name == tool).expect("listed");
            let schema = &listed[at]["inputSchema"];
            let properties = schema["properties"].as_object().expect("properties");
            let mut properties: Vec<&str> = properties.keys().map(String::as_str).collect();
            properties.sort_unstable();
            assert_eq!(properties, want, "{tool}'s properties");
            for required in schema["required"].as_array().expect("required") {
                let required = required.as_str().expect("a name");
                assert!(properties.contains(&required), "{tool}: {required}");
            }
        }
    }

    /// A tool, its method, the request's fields, those the tool leaves out, those gg adds.
    type Mapped = (
        &'static str,
        &'static str,
        Vec<String>,
        &'static [&'static str],
        &'static [&'static str],
    );

    /// The fields of `apply`'s `set` operation.
    fn set_fields() -> Vec<String> {
        let unknown = Map::from_iter([(NO_FIELD.to_owned(), Value::Null)]);
        let set = json!({"set": unknown});
        let refused = serde_json::from_value::<gg_api::Operation>(set).err();
        fields_listed("`set`", refused)
    }

    #[test]
    fn fields_are_listed_as_serde_refuses_an_unknown_one() {
        assert_eq!(fields!(gg_api::Step), ["ticks", "observe"]);
        assert_eq!(fields!(gg_api::Entity), ["id", "children"]);
        assert_eq!(set_fields(), ["id", "component", "path", "value"]);
    }

    #[test]
    fn an_inlined_capture_is_scaled_down_unless_asked_otherwise() {
        let given = |arguments: Value| match arguments {
            Value::Object(arguments) => arguments,
            _ => panic!("an object"),
        };
        let params = capture_params(&mut given(json!({"own": true})), false).expect("params");
        assert_eq!(params, json!({"own": true}));
        let params =
            capture_params(&mut given(json!({"rect": [0, 0, 8, 8]})), true).expect("params");
        let want = json!({"rect": [0, 0, 8, 8], "most_side": INLINED_SIDE});
        assert_eq!(params, want);
        let params = capture_params(&mut given(json!({"most_side": 4000})), true).expect("params");
        assert_eq!(params, json!({"most_side": 4000}));
    }

    /// A tool call runs on a thread of its own; a cancel names its request. Anything else is
    /// answered in turn.
    #[test]
    fn calls_and_cancels_are_told_apart() {
        let call = r#"{"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"name":"status"}}"#;
        let Served::Call(id, params) = served(call) else {
            panic!("a call");
        };
        assert_eq!((id, &params["name"]), (json!(7), &json!("status")));
        let cancel =
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#;
        assert!(matches!(served(cancel), Served::Cancel(id) if id == json!(7)));
        for other in [
            r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#,
            r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{}}"#,
            // A call with no ID is a notification, which gets no answer.
            r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"status"}}"#,
            "{",
        ] {
            assert!(matches!(served(other), Served::Other), "{other}");
        }
    }

    #[test]
    fn sessions_of_one_client_have_their_own_names_unless_given_one() {
        let params = json!({"clientInfo": {"name": "Agent Code"}});
        let session = || {
            let mut pick = Pick {
                client: String::new(),
                ..pick()
            };
            initialize(&mut pick, &params);
            let name = pick.client.clone();
            assert!(name.starts_with("Agent-Code-"), "{name}");
            initialize(&mut pick, &params);
            assert_eq!(pick.client, name);
            name
        };
        assert_ne!(session(), session());
        let mut named = Pick {
            client: "art".to_owned(),
            ..pick()
        };
        initialize(&mut named, &params);
        assert_eq!(named.client, "art");
        let mut long = Pick {
            client: String::new(),
            ..pick()
        };
        let given = json!({"clientInfo": {"name": "é".repeat(256)}});
        let reply = initialize(&mut long, &given);
        assert!(long.client.len() <= crate::cli::MOST_AGENT);
        assert!(reply["instructions"].as_str().unwrap().len() < 2048);
    }

    #[test]
    fn a_client_initializes_and_lists_the_tools() {
        let mut pick = Pick {
            client: String::new(),
            ..pick()
        };
        let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"claude-code","version":"2.0"}}}"#
            .replace('\n', "");
        let answer = answer(&mut pick, &initialize).expect("answered");
        assert_eq!(answer["id"], 1);
        assert_eq!(answer["result"]["protocolVersion"], "2025-06-18");
        assert!(answer["result"]["capabilities"]["tools"].is_object());
        assert!(pick.client.starts_with("claude-code-"));
        let instructions = answer["result"]["instructions"].as_str();
        assert!(instructions.is_some_and(|text| text.contains("<file>.meta")));
        assert!(instructions.is_some_and(|text| text.contains(&pick.client)));
        // Clients cut long instructions short.
        assert!(INSTRUCTIONS.len() < 2_048, "{}", INSTRUCTIONS.len());
        let newer = r#"{"jsonrpc":"2.0","id":2,"method":"initialize","params":{"protocolVersion":"2099-01-01"}}"#;
        let answer = super::answer(&mut pick, newer).expect("answered");
        assert_eq!(answer["result"]["protocolVersion"], VERSIONS[0]);
        let notified = r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#;
        assert_eq!(super::answer(&mut pick, notified), None);
        let listed = super::answer(
            &mut pick,
            r#"{"jsonrpc":"2.0","id":"a","method":"tools/list"}"#,
        )
        .expect("answered");
        assert_eq!(listed["id"], "a");
        let tools = listed["result"]["tools"].as_array().expect("tools");
        let schema = |name: &str| {
            let tool = tools.iter().find(|tool| tool["name"] == name);
            &tool.unwrap_or_else(|| panic!("a `{name}` tool"))["inputSchema"]
        };
        for tool in TOOLS {
            assert_eq!(schema(tool.name)["type"], "object", "{}", tool.name);
        }
        assert_eq!(schema("help")["required"], json!(["tool"]));
        assert_eq!(schema("wait")["properties"]["timeout_s"]["type"], "integer");
        assert_eq!(schema("apply")["required"], json!(["operations"]));
        assert_eq!(
            schema("ui")["properties"]["check"]["items"]["type"],
            "string"
        );
        let kinds = &schema("assets")["properties"]["kind"]["enum"];
        assert_eq!(*kinds, json!(gg_api::asset::KINDS));
        let unknown = super::answer(&mut pick, r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#);
        assert_eq!(unknown.expect("answered")["error"]["code"], -32601);
        let broken = super::answer(&mut pick, "{").expect("answered");
        assert_eq!(broken["error"]["code"], -32700);
    }

    /// Each tool is a command with help, with `-` for `_`: `save_prefab` is `save-prefab`.
    #[test]
    fn each_tool_is_a_command_with_help() {
        for tool in tools(None).as_array().expect("tools") {
            let name = tool["name"].as_str().expect("a name");
            if name != "help" {
                assert!(crate::section(&name.replace('_', "-")).is_ok(), "{name}");
            }
        }
    }

    /// `help` answers a tool's command's help, with how view modes read where it takes one.
    #[test]
    fn help_answers_a_tools_reference() {
        let asked = |tool: Value| {
            let arguments = Map::from_iter([("tool".to_owned(), tool)]);
            run(&pick(), "help", arguments)
        };
        let Ok(Ran::Json(wait)) = asked(json!("wait")) else {
            panic!("wait's help");
        };
        assert!(
            wait.starts_with("Usage: gg wait") && wait.contains(codes::GG_BUILD_FAILED.as_str())
        );
        let Ok(Ran::Json(prefab)) = asked(json!("save_prefab")) else {
            panic!("save_prefab's help");
        };
        assert!(prefab.starts_with("Usage: gg save-prefab"));
        let Ok(Ran::Json(capture)) = asked(json!("capture")) else {
            panic!("capture's help");
        };
        assert!(capture.ends_with(VIEW_MODE));
        assert!(!wait.contains(VIEW_MODE));
        for refused in [json!("nope"), json!("help"), json!(3)] {
            let code = asked(refused).err().map(|failure| failure.code);
            assert_eq!(code.as_deref(), Some(codes::GG_ARGS.as_str()));
        }
    }

    /// Bad `at` or `own` fail with `gg.args` before any game is reached.
    #[test]
    fn pixel_is_listed_with_its_fields_and_refuses_odd_arguments() {
        let listed = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let listed = answer(&mut pick(), listed).expect("answered");
        let tools = listed["result"]["tools"].as_array().expect("tools");
        let pixel = tools.iter().find(|tool| tool["name"] == "pixel");
        let pixel = pixel.expect("a `pixel` tool");
        assert_eq!(pixel["inputSchema"]["required"], json!(["at"]));
        assert_eq!(pixel["inputSchema"]["properties"]["at"]["minItems"], 2);
        assert_eq!(pixel["inputSchema"]["properties"]["own"]["type"], "boolean");
        let description = pixel["description"].as_str().expect("described");
        for field in [
            "at",
            "size",
            "ticks",
            "base_color",
            "emissive",
            "normal",
            "vertex_normal",
            "metallic",
            "roughness",
            "occlusion",
            "direct_light",
            "sky_light",
            "reflection",
            "shown",
            "depth",
            "distance",
            "entity",
            "quantized",
        ] {
            assert!(description.contains(&format!("`{field}`")), "{field}");
        }
        for arguments in [
            r#"{}"#,
            r#"{"at":[1]}"#,
            r#"{"at":[1,"2"]}"#,
            r#"{"at":[-1,2]}"#,
            r#"{"at":[1,2],"own":"yes"}"#,
        ] {
            let call = format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"pixel","arguments":{arguments}}}}}"#
            );
            let answer = answer(&mut pick(), &call).expect("answered");
            assert_eq!(answer["result"]["isError"], true, "{arguments}");
            let text = answer["result"]["content"][0]["text"].as_str();
            assert!(
                text.is_some_and(|text| text.contains(codes::GG_ARGS.as_str())),
                "{arguments}"
            );
        }
    }

    #[test]
    fn debug_is_listed_with_the_apis_actions() {
        use gg_api::DebugAction::{Continue, Pause, StepInto, StepOut, StepOver};

        let listed = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let listed = answer(&mut pick(), listed).expect("answered");
        let tools = listed["result"]["tools"].as_array().expect("tools");
        let debug = tools.iter().find(|tool| tool["name"] == "debug");
        let actions =
            &debug.expect("a `debug` tool")["inputSchema"]["properties"]["action"]["enum"];
        assert_eq!(
            *actions,
            json!([Pause, Continue, StepInto, StepOver, StepOut])
        );
    }

    #[test]
    fn input_and_types_are_listed_with_the_apis_events() {
        use gg_api::{Button, InputEvent, Scroll};

        let listed = r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#;
        let listed = answer(&mut pick(), listed).expect("answered");
        let tools = listed["result"]["tools"].as_array().expect("tools");
        let schema = |name: &str| {
            let tool = tools.iter().find(|tool| tool["name"] == name);
            tool.unwrap_or_else(|| panic!("a `{name}` tool"))["inputSchema"].clone()
        };
        let nothing = json!({"type": "object", "properties": {}, "required": []});
        assert_eq!(schema("hash"), nothing);
        assert_eq!(schema("cells"), nothing);
        let input = schema("input");
        assert_eq!(input["required"], json!(["events"]));
        assert_eq!(input["properties"]["hold"]["minimum"], 1);
        let press = schema("press");
        assert_eq!(press["required"], json!(["node"]));
        assert_eq!(press["properties"]["ticks"]["maximum"], 10000);
        let fields = &schema("entities")["properties"]["fields"];
        assert_eq!(fields["items"]["type"], "string");
        let events = &input["properties"]["events"];
        assert_eq!(events["type"], "array");
        // A choice's kind is an object's one key, or a string's values.
        let choices = events["items"]["anyOf"].as_array().expect("choices");
        let mut named: Vec<&str> = (choices.iter())
            .flat_map(|choice| match choice["enum"].as_array() {
                Some(values) => values.iter().collect::<Vec<_>>(),
                None => (choice["required"].as_array().expect("its key").iter()).collect(),
            })
            .map(|name| name.as_str().expect("a kind"))
            .collect();
        // One event of each kind. The match stays exhaustive as kinds are added.
        let each = [
            InputEvent::Key {
                key: "KeyW".to_owned(),
                pressed: true,
                repeat: false,
            },
            InputEvent::Text("w".to_owned()),
            InputEvent::Cursor([1.0, 2.0]),
            InputEvent::CursorEntered,
            InputEvent::CursorLeft,
            InputEvent::Motion([3.0, -4.0]),
            InputEvent::Button {
                button: Button::Left,
                pressed: true,
            },
            InputEvent::Scroll(Scroll::Lines([0.0, 1.0])),
            InputEvent::Focused(true),
            InputEvent::Wait(3),
            InputEvent::Aim(gg_api::Aimed::Entity("Player".to_owned())),
            InputEvent::PadButton {
                pad: 0,
                button: gg_api::PadButton::South,
                pressed: true,
            },
            InputEvent::PadStick {
                pad: 0,
                stick: gg_api::Stick::Left,
                value: [0.0, 1.0],
            },
            InputEvent::PadTrigger {
                pad: 0,
                trigger: gg_api::Trigger::Left,
                value: 1.0,
            },
            InputEvent::Action {
                name: "Jump".to_owned(),
                value: None,
            },
        ];
        let mut kinds: Vec<String> = (each.iter())
            .map(|event| {
                match event {
                    InputEvent::Key { .. }
                    | InputEvent::Text(_)
                    | InputEvent::Cursor(_)
                    | InputEvent::CursorEntered
                    | InputEvent::CursorLeft
                    | InputEvent::Motion(_)
                    | InputEvent::Button { .. }
                    | InputEvent::Scroll(_)
                    | InputEvent::Focused(_)
                    | InputEvent::Wait(_)
                    | InputEvent::Aim(_)
                    | InputEvent::PadButton { .. }
                    | InputEvent::PadStick { .. }
                    | InputEvent::PadTrigger { .. }
                    | InputEvent::Action { .. } => {}
                }
                match serde_json::to_value(event).expect("an event") {
                    Value::String(kind) => kind,
                    Value::Object(event) => event.keys().next().expect("its kind").clone(),
                    other => panic!("an event as {other}"),
                }
            })
            .collect();
        named.sort_unstable();
        kinds.sort_unstable();
        assert_eq!(named, kinds);
        // Each button the schema names is one the protocol reads.
        for button in PAD_BUTTONS {
            let read = serde_json::from_value::<gg_api::PadButton>(json!(button));
            assert!(read.is_ok(), "{button}");
        }
    }

    /// A tool that fails before a game is reached answers `isError`. An unknown tool is a
    /// protocol error.
    #[test]
    fn a_tool_that_fails_answers_an_error_result() {
        for arguments in [
            r#"{"level":"loud"}"#,
            r#"{"from":"later"}"#,
            r#"{"from":3}"#,
            r#"{"inline":"yes"}"#,
            r#"{"view_mode":""}"#,
            r#"{"view_mode":[]}"#,
            r#"{"view_mode":["normal",3]}"#,
            r#"{"view_mode":{"other":"x"}}"#,
        ] {
            let name = if arguments.contains("inline") || arguments.contains("view_mode") {
                "capture"
            } else {
                "logs"
            };
            let call = format!(
                r#"{{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{{"name":"{name}","arguments":{arguments}}}}}"#
            );
            let answer = answer(&mut pick(), &call).expect("answered");
            assert_eq!(answer["result"]["isError"], true, "{arguments}");
            let text = answer["result"]["content"][0]["text"]
                .as_str()
                .expect("text");
            assert!(
                text.contains(codes::GG_ARGS.as_str()),
                "{arguments}: {text}"
            );
        }
        let call = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"nope"}}"#;
        let answer = super::answer(&mut pick(), call).expect("answered");
        assert_eq!(answer["error"]["code"], -32602);
        let odd = super::answer(&mut pick(), r#"{"jsonrpc":"2.0","id":6,"method":7}"#);
        assert_eq!(odd.expect("answered")["id"], 6);
    }

    /// Unknown keys, wrong-typed `play`/`level`, and schema-forbidden fields are rejected with
    /// `gg.args` before reaching a game.
    #[test]
    fn tools_reject_unknown_keys_and_wrong_typed_arguments() {
        let pick = Pick {
            pid: Some(u32::MAX),
            ..pick()
        };
        let call = |name: &str, arguments: Value| {
            let Value::Object(map) = arguments else {
                panic!("arguments must be an object");
            };
            run(&pick, name, map)
        };
        for (tool, arguments) in [
            // No-parameter tools must reject any key.
            ("status", json!({"extra": 1})),
            ("retry", json!({"extra": 1})),
            ("sessions", json!({"extra": 1})),
            ("pause", json!({"extra": 1})),
            ("resume", json!({"extra": 1})),
            ("play", json!({"extra": 1})),
            ("stop", json!({"extra": 1})),
            ("hash", json!({"extra": 1})),
            ("cells", json!({"extra": 1})),
            ("images", json!({"extra": 1})),
            ("actions", json!({"extra": 1})),
            ("snapshot", json!({"path": "/tmp/escape.snapshot"})),
            ("snapshot", json!({"quit": true})),
            ("snapshot", json!({"prepare": true})),
            // `help`, `ui`, `pixel`, `wait`/`hold`/`release`/`rebuild`: reject unknown keys.
            ("help", json!({"tool": "wait", "extra": 1})),
            ("ui", json!({"extra": 1})),
            ("ui", json!({"extra": null})),
            ("ui", json!({"check": ["a.ui"], "extra": 1})),
            ("pixel", json!({"at": [1, 2], "extra": 1})),
            ("wait", json!({"fresh": true})),
            ("hold", json!({"discard": true})),
            ("release", json!({"extra": 1})),
            ("rebuild", json!({"extra": 1})),
            // `set`: reject bad `play`, bad `path`, missing required fields, and unknown keys.
            (
                "set",
                json!({"id": "Player", "component": "Transform", "value": {}, "play": "true"}),
            ),
            (
                "set",
                json!({"id": "Player", "component": "Transform", "value": {}, "play": 1}),
            ),
            (
                "set",
                json!({"id": "Player", "component": "Transform", "path": 42, "value": {}}),
            ),
            (
                "set",
                json!({"id": 42, "component": "Transform", "value": {}}),
            ),
            (
                "set",
                json!({"id": "Player", "component": "Transform", "value": {}, "extra": 1}),
            ),
            // `logs`: reject non-string `level`, forbidden `wait_ms`, and unknown keys.
            ("logs", json!({"level": 123})),
            ("logs", json!({"level": true})),
            ("logs", json!({"level": ["warn"]})),
            ("logs", json!({"wait_ms": 100})),
            ("logs", json!({"extra": 1})),
            // `capture`: reject forbidden `path`/`at`, unknown keys, and wrong types/bounds.
            ("capture", json!({"path": "/tmp/out.png"})),
            ("capture", json!({"at": [1, 2]})),
            ("capture", json!({"extra": 1})),
            ("capture", json!({"own": "yes"})),
            ("capture", json!({"rect": [1, 2]})),
            ("capture", json!({"most_side": 0})),
            ("capture", json!({"timeout_s": 0})),
            // `spectrogram` & `apply`: reject schema-omitted fields (`path`, `gesture`) and bad types.
            (
                "spectrogram",
                json!({"sound": "a.wav", "path": "/tmp/out.png"}),
            ),
            ("spectrogram", json!({"sound": "a.wav", "width": 0})),
            ("apply", json!({"operations": [], "gesture": 1})),
            ("apply", json!({"operations": [], "play": "yes"})),
            // Pass-through tools: reject unknown keys, wrong types, and out-of-range bounds.
            ("step", json!({"ticks": 0})),
            ("step", json!({"observe":{"entity":"Hero","fields":[]}})),
            (
                "input",
                json!({"events":[],"observe":{"entity":"Hero","fields":["Motor.speed"]}}),
            ),
            (
                "set",
                json!({"id":"Hero","component":"Motor.speed","value":1,"expect":null}),
            ),
            ("step", json!({"ticks": "fast"})),
            ("step", json!({"extra": 1})),
            ("scene", json!({"action": "bogus"})),
            ("entities", json!({"take": 10001})),
            ("entity", json!({"id": 123})),
            ("edits", json!({"last": "all"})),
            ("viewport", json!({"render_scale": 0.1})),
            ("frames", json!({"dir": "/tmp", "count": 0})),
            ("overlays", json!({"view_mode": "path_traced"})),
            (
                "fit_sound",
                json!({"sound": "a.wav", "path": "a.sound", "tones": 99}),
            ),
            (
                "refine_sound",
                json!({"sound": "a.sound", "against": "a.wav", "tries": 0}),
            ),
            ("system", json!({"last": gg_api::system::KEPT_READINGS + 1})),
        ] {
            let err = call(tool, arguments.clone())
                .err()
                .unwrap_or_else(|| panic!("{tool} must reject {arguments}"));
            assert_eq!(
                err.code,
                codes::GG_ARGS.as_str(),
                "{tool} {arguments}: {}",
                err.message
            );
        }
    }
}
