//! `gg mcp`: serves the tool API to MCP agents over stdio, as JSON-RPC 2.0 lines.
//!
//! Each tool is an API method, or `gg`'s `sessions`. Each tool answers JSON text, and a capture
//! also answers its PNG if inlined. Each call connects afresh, so a restarted `gg run` is reached.
//! Edits are authored as the client that `initialize` names, else as `mcp`.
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

/// The tools' `view_mode`, as gg-api's `ViewMode` says.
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
`specular_light` (the light it diffuses and reflects, of all three), each light exposed and \
tonemapped as the view's. An \
unlit material, a sprite, a circle or text shows its base color, and black for the rest; \
particles don't show. Or `path_traced`: the light as \
1,024 paths a pixel traced through its models find it, a reference for the rest, black without \
ray queries; a capture waits up to 25 s for them. Or \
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

/// What `initialize` tells the client's model.
const INSTRUCTIONS: &str = "\
These tools reach a GGEngine game's development build as it runs, usually under `gg run`, through \
its tool API: read its world, step and capture it, and edit it. Entities are named by their IDs, \
16 hex digits, which `entities` lists with their names and components; `entity` shows one's \
components' values. An edit, `apply` or `set`, applies between ticks, paused or not, and `undo` \
takes back your last; a scene file saved while the game runs is an edit too, its author the file's \
path, which `undo` with that author takes back. A project's game under `gg run` plays a copy of \
its world as edited, as the editor's Play does: edits and scene files' saves apply to both, its \
ticks to the copy alone, and `stop` brings the world as edited back. `edits` lists each author's \
edits. `scene` saves the open scene, the scene file `status` names, from the world as edited, so \
not what play did; `unsaved` says whether it differs from the file, and `edited` whether you or \
another author edited it since. It writes its entities, never those \
the game's code made; or opens another scene file in its place, or empties it, neither of which \
can be undone. `viewport` sets parts of the view's settings, its viewpoint, an outline round \
entities, a grid, whether colliders' outlines show, and `view_mode`, which part of the lit shading \
or which image the frame makes the view shows in place of its light, which the editor and any \
other client set too, the last to set a part winning; give back, as null, what you set when you're \
done. `capture` shows the view with the viewport's settings, or with its own `view_mode`, for that \
capture alone, which an agent reads for what shading made of a pixel; several, taken together from \
one world, are an array; and `pick` names the entity at a pixel of it, as a capture's PNG has it; \
`pixel` reads the numbers of \
what shading took and made at one pixel, which is the way to find what's wrong there. \
Textures, models, fonts, prefabs and UIs have IDs, 16 hex digits, which `assets` lists with their \
paths: the game, but a lockstep session's joiner, whose host does, writes each one's in an ID file \
beside it, `<file>.meta`, such as `stone.png.meta`, as it starts and as it finds new files; commit it \
with its file. Rename or move a file with its ID file or alone: the game moves an ID file left behind \
beside the file it was renamed to, by what the file holds, as it runs or as it next starts, so \
that it keeps its ID, unless you edit it in the same step, or rename it in a clone the game hasn't \
run in yet; a warning then names the ID left behind. A texture's, a model's or a font's value is \
its ID where its file has one, as scenes save it, a lockstep joiner's its host's, and else its \
path; a value you give may name it either way, by its path from the asset root, and the game loads \
one it hasn't loaded yet. A model is placed as an entity with a `ModelRoot` of it, under which the \
game spawns the model's nodes, which you change through the model's file or the root, never \
themselves. An entity's `Text` draws its text where the entity is, in its font, or the engine's \
own for none. Edit the file of a shader, a texture, a model, a font, a UI, a sound or music the \
game has loaded, and it reloads within a second or so, warning in its logs if it doesn't compile, \
decode, bake or read, music playing on from where it was; in a recorded run or a lockstep session, \
a model's nodes and materials change only as the game next starts. A game's UI from a `.ui` file, \
its menus and HUDs, is laid out by the engine: `ui` lists each node's rectangle, text and state. \
You can't hear the game, but its \
logs say each sound and music it starts, `Sound started` and `Music started`, at the debug level. \
`debug` debugs its Luau scripts: set a script's breakpoints by its path and lines, then wait for \
a stop with `wait_ms`, and read the stack's locals; while a script has stopped, the game waits \
inside its tick, and so do the other tools' requests, but `logs` and `sessions`, until `debug` \
continues or steps. Under `gg run`, an edit to the game's code is patched in, or rebuilt and the \
game started again from a snapshot: `wait` waits until the game runs it, or says why it doesn't, \
with rustc's errors; while it rebuilds, the other tools fail with `gg.rebuilding`, and once a build \
has failed and the game has ended, with `gg.build_failed`. `art`, which needs no game, runs \
Python inside headless Blenders, workers, with `bpy` and the engine's modeling library `gg` in \
scope, to make models and bake their materials; and shows the looks, the cameras sprites are \
drawn from.";

/// Serves until stdin ends, then until each call under way is answered.
///
/// Fails with `gg.io` if stdin or stdout breaks.
pub(crate) fn serve(mut pick: Pick) -> Result<(), Failure> {
    let io = |error: io::Error| Failure::new("gg.io", format!("stdin or stdout broke: {error}"));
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
                    let key = id.to_string();
                    lock().insert(key.clone());
                    let pick = pick.clone();
                    threads.spawn(move || {
                        let answer = called(&pick, id, &params);
                        // A broken stdout ends the loop as it next writes or reads.
                        if lock().remove(&key) {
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
        "tools/list" => json!({ "tools": tools() }),
        "tools/call" => return Some(called(pick, id, &params)),
        other => return Some(rpc_error(id, -32601, &format!("no method `{other}`"))),
    };
    Some(json!({"jsonrpc": "2.0", "id": id, "result": result}))
}

/// Takes the client's `clientInfo` name as the edits' author.
fn initialize(pick: &mut Pick, params: &Value) -> Value {
    let asked = params.get("protocolVersion").and_then(Value::as_str);
    let version = asked
        .filter(|asked| VERSIONS.contains(asked))
        .unwrap_or(VERSIONS[0]);
    let name = params
        .pointer("/clientInfo/name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty());
    if let Some(name) = name {
        pick.client = name.to_owned();
    }
    json!({
        "protocolVersion": version,
        "capabilities": {"tools": {}},
        "serverInfo": {"name": "gg", "version": env!("CARGO_PKG_VERSION")},
        "instructions": INSTRUCTIONS,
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
        name: "sessions",
        description: "The running games: each one's app, process, address, engine, log, frames \
                      run, and what it waits for, if anything.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "art",
        description: "Makes art; needs no game. `run` runs `file` (a .py) or `code` inside a \
                      headless Blender, a worker, with `bpy`, `gg` (the engine's modeling library: \
                      `gg.empty`, `gg.edit`, `gg.gn`, `gg.unwrap`, `gg.bake`, `gg.export_glb`) and \
                      `args` in scope, and answers what it sets `result` to, JSON, with what it \
                      printed and its traceback if it raised; on worker `port`, else an idle one, \
                      else one started for it and stopped after unless `keep`. Blender's data \
                      persists between runs on a worker; Python's globals don't. It waits \
                      `timeout_s` (50), and a run past it goes on in the worker, which `down` \
                      stops. `up` starts `count` workers (1), `tag`ged; `ls` lists them; `down` \
                      stops those on `ports`, or every one. `look` answers the look `name`, or \
                      every look: the project's `looks/NAME.ron`, else built in (`iso`, \
                      `oblique`), with where a metre along each axis lands on screen. `bake` \
                      draws glTF `models` into sprite sheets at `sheet` (a path without extension) \
                      in `look`: colors, normals, surface, and shadow, glow and tint where they \
                      apply, with `sheet`.sheet describing them; cells framed round the origin, or \
                      a `tile` of ground that many metres a side; `gutter` pixels round each; \
                      `columns` models a row. `lint` finds what in glTF `models` the engine or \
                      baker would read wrongly. `status` answers each of the project's `recipes` \
                      (art/NAME.art), or every one: fresh, unbuilt, stale, missing or edited. \
                      `build` builds them, or every one not fresh: script, lint, bake, stamp; \
                      `force` rebuilds fresh ones and overwrites edited outputs. `bake` and \
                      `build` wait for cargo and Blender, past 50 s the first time. `craft` works \
                      in a headless session of Craft `app` (`photocraft`, `vectorcraft`, \
                      `anicraft`), reading the project's art/ and asset root and writing only \
                      under the asset root: `steps`, an array of {tool, args} run in order in one \
                      session, where `{assets}` and `{art}` in strings are those folders' absolute \
                      paths; or `list`: `tools`, or `commands` (the app's engine commands with \
                      their parameters, those holding `filter`). Images a step gives are saved as \
                      files and named. `pixel` makes `pictures` and the sheets at `sheet` pixel \
                      art: alpha hard at `alpha` (128; null leaves it), one palette of `colors` \
                      fitted in OKLab, an `outline` (#rrggbb) inside the silhouette, a sheet's \
                      normals cut to `normals` directions; their ID files say `exact` unless \
                      `exact` is false, so packages keep them uncompressed.",
        properties: || {
            json!({
                "action": {"type": "string", "enum": ["run", "up", "ls", "down", "look", "bake", "lint", "status", "build", "craft", "pixel"]},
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
                "directions": {"type": "integer", "minimum": 1},
                "gutter": {"type": "integer", "minimum": 0},
                "columns": {"type": "integer", "minimum": 0},
                "shadow": {"type": "boolean", "description": "Draw a shadow sheet (true)"},
                "recipes": {"type": "array", "items": {"type": "string"}, "description": "Recipes' names"},
                "force": {"type": "boolean"},
                "app": {"type": "string", "enum": ["photocraft", "vectorcraft", "anicraft"]},
                "steps": {"type": "array", "items": {"type": "object"}, "description": "Craft steps: {tool, args}"},
                "list": {"type": "string", "enum": ["tools", "commands"]},
                "filter": {"type": "string", "description": "Commands whose entries hold this"},
                "pictures": {"type": "array", "items": {"type": "string"}, "description": "PNGs' paths, taken as colors"},
                "alpha": {"type": ["integer", "null"], "minimum": 1, "maximum": 255},
                "colors": {"type": "integer", "minimum": 1, "maximum": 256},
                "outline": {"type": "string", "description": "#rrggbb"},
                "normals": {"type": "integer", "minimum": 1, "maximum": 256},
                "exact": {"type": "boolean", "description": "Mark them exact in their ID files (true)"},
            })
        },
        required: &["action"],
    },
    Tool {
        name: "status",
        description: "The game's ticks, pause and stop state, frames, entities, view size and open \
                      scene's file (`scene`); `unsaved`, whether the scene differs from its file, \
                      as a playing game's ticks make it; `edited`, whether authors edited it since \
                      it was saved or opened, which ticks don't; in a world of cells, `cells`: how \
                      many are in, and how many out keep what they held; `cursor_grabbed`, \
                      whether the game wants the cursor grabbed, so it looks about by `motion` \
                      events, not `cursor` moves; and `held`, what your `input` holds down until \
                      an event lets go of it.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "wait",
        description: "Call after editing the game's code, scenes, scripts, UIs or prefabs, before checking \
                      what the edit does: waits until the game under `gg run` runs the code of \
                      every edit saved before the call, patched, or rebuilt and restarted, and has \
                      looked at its scene, script, UI and prefab files since, and answers what the run is \
                      doing. Its `reloads` lists every outcome the run had since the last `wait` or \
                      `rebuild` answered, oldest first, at most 10 (`reloads_more` before them): \
                      save twice, wait once, and it shows both. Each is a patch (`patched`, with its `files`, \
                      `build_ms`, `apply_ms` and `saved_ms`, from the newest file's save), a restart \
                      in place (`restarted`, with its `files`, `why`, `build_ms`, `restart_ms` and \
                      `saved_ms`), a rebuild (`rebuilt`, with its `why`, \
                      `build_ms`, which leaves out `queued_ms`, the time it waited for another \
                      game's build, and, for a save's, `saved_ms` to when the game serves \
                      again), or a failed one (`patch_failed`, `restart_failed`, \
                      `rebuild_failed`, with its `error`), or the run's check of the game's test \
                      code, which builds leave out, finding it broken (`tests_broken`, with its \
                      `error`) or building again (`tests_fixed`), or a process of the game that \
                      crashed or hung (`crashed`, `hung`, with its `pid`, its exit `status` or the \
                      `seconds` its frames stopped, its first 5 `errors` and `errors_more`, its \
                      `log`, a hang's sampled `stacks`, and what followed: `restored` (`snapshot`, \
                      `ticks`, and `lost_ms`, the play lost since it was written, every edit since \
                      the build patched in again) or null for a fresh start, `waits` for a \
                      rebuild, or `ended`), with `at`, ms since the epoch; \
                      `reload` is the latest patch or \
                      rebuild. `files_looked` is when the game last looked at its scene, script \
                      and asset files, and `files` the last event it logged of each scene, script \
                      and asset file since the last `wait` answered, at most 20 files', with \
                      its `timestamp`: \
                      `scene.applied`, `script.reloaded`, `ui.reloaded`, `prefab.reloaded`, \
                      `shader.reloaded`, `texture.reloaded`, `model.reloaded`, `font.reloaded`, \
                      `sound.reloaded`, `music.reloaded`, a UI or sound added from its folder \
                      (`ui.added`, `sound.added`), the actions' file bound again \
                      (`actions.bound`), a warning why one didn't apply, a script's error. `warnings` lists the \
                      warnings the game logged since the last `wait` answered, and those the \
                      restarted games logged after each rebuild listed (`code`, `message`, \
                      `count` if repeated, at most 20, `warnings_more` more), as a restore's \
                      `snapshot.changed` or a script's `script.error`: read them. A script's \
                      tick runs after the reload a `wait` answers, so its error shows in the \
                      next. Fails with \
                      `gg.build_failed` and rustc's errors if the edits don't build (the game runs \
                      its old code); `gg.crashed` or `gg.hung` if a process of the game crashed \
                      or hung since the last answer, with the latest's first error, the snapshot \
                      it restarted from and its log; `gg.waiting` if the game ended and waits for \
                      a change; `gg.held` while `hold` holds the edits; `gg.no_run`, naming \
                      the target directories looked in; or \
                      `gg.timeout`, after which a `wait` again waits on. A `wait` that fails with \
                      `gg.build_failed`, `gg.crashed` or `gg.hung` answers the outcomes it failed \
                      for, so the next lists only those after.",
        properties: || {
            json!({"timeout_s": {"type": "integer", "minimum": 1, "default": TIMEOUT_S,
                                 "description": "How long to wait, in seconds: kept under the \
                                                 time the client gives a call"}})
        },
        required: &[],
    },
    Tool {
        name: "retry",
        description: "Sends the last call that changes the game and went unanswered \
                      (`api.timeout`, `api.closed`) again, with the key it went with, so the game \
                      that took it answers as it did rather than doing it again; it waits as the \
                      call did. The game's end forgets it. Fails with `gg.no_retry` if none is \
                      kept; `api.forgotten`, doing nothing, if the game no longer keeps its \
                      answer, having answered 64 keyed calls since; and `gg.no_keys` for a game \
                      of an older engine, which ignores keys.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "rebuild",
        description: "Call after an edit `wait` says was patched in, but that the game won't run \
                      again, as in a function reached only through `dyn` objects or function \
                      pointers of the game's own that it keeps. A layer's own methods (`update`, \
                      `tick`, `event`, `ui`, `commands`...) patch: the engine calls each through \
                      the patch table. `gg run` rebuilds by itself for code only `main` or a \
                      layer's `load` or `restored` reaches. Has \
                      `gg run` rebuild the game with every edit saved, once no patch or build is \
                      under way, and start it again from a snapshot, as an edit no patch carries \
                      does. Then waits until the game runs the new build, and answers as `wait` \
                      does, its `reload` the rebuild. Fails with `gg.build_failed` and rustc's \
                      errors if it doesn't build (the game runs its old code), `gg.no_rebuild` if \
                      the run doesn't build the game itself (`--no-patch`, or restarts off), \
                      `gg.waiting` if the game ended as it started again, or `gg.timeout`. With \
                      `fresh`, the game starts afresh instead, its layers' `attach` building the \
                      world again: for an edit in `attach` (`gg.attach_changed`). The world's \
                      state is lost, so `fresh` fails with `scene.unsaved` while the open scene \
                      has unsaved edits, unless `discard`: the `scene` tool's `save` writes them \
                      first.",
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
        description: "Call before an edit across several files. Has `gg run` hold the edits \
                      saved from now on: it watches the sources but neither patches, restarts \
                      nor rebuilds for them, so a half-done edit never restarts the game and \
                      drops field values. Answers with the run's state once it holds. `wait` \
                      fails with `gg.held` meanwhile. `release` lets go. Fails with \
                      `gg.no_rebuild` if the run doesn't build the game itself.",
        properties: || {
            json!({"timeout_s": {"type": "integer", "minimum": 1, "default": HOLD_TIMEOUT_S,
                                 "description": "How long to wait for the run to hold, in \
                                                 seconds"}})
        },
        required: &[],
    },
    Tool {
        name: "release",
        description: "Call once an edit `hold` held is whole. Has `gg run` act on every edit \
                      saved since `hold` at once, then waits and answers as `wait` does.",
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
                      edits apply to both, its ticks to the copy alone. A game already playing, \
                      as a project's game under `gg run` starts, is left as it is.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "stop",
        description: "Stops the game: no tick runs, and its world is the world as edited, which \
                      only edits, scene saves and `scene`'s `open` and `new` change. Stopping a \
                      playing copy brings the world as edited back, with the edits made \
                      meanwhile: what the copy's ticks did goes, and the IDs of what they made. \
                      Recorded runs and lockstep peers refuse it.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "step",
        description: "Runs ticks of the simulation, 64 a second, pausing it, and answers once \
                      they've run; refused while the game is stopped: `play` first.",
        properties: || {
            json!({
                "ticks": {"type": "integer", "minimum": 1, "maximum": 10000, "default": 1},
            })
        },
        required: &[],
    },
    Tool {
        name: "scene",
        description: "Saves, opens or empties the open scene (the scene file the game started in, \
                      or one opened since) and answers the status. The open scene owns its file's \
                      entities and those clients' edits made since, their creates and duplicates, \
                      never those the game's code made.",
        properties: || {
            json!({
                "action": {
                    "type": "string",
                    "enum": ["save", "open", "new"],
                    "description": "`save` writes the scene's entities to its file, or to `path`, \
                                    its file from then on (a lockstep host's to its file alone, \
                                    which both peers apply as any save of it; a joiner \
                                    refuses); `open` puts the entities of the file \
                                    at `path` in their place, keeping the game's own; `new` \
                                    deletes them, leaving the scene untitled. `open` and `new` \
                                    can't be undone, start every author's edits afresh, stop a \
                                    playing copy, and are refused while the scene has unsaved \
                                    edits (`scene.unsaved`), unless `discard`",
                },
                "path": {
                    "type": "string",
                    "description": "The scene file to open, or to save as: from the game's asset \
                                    root, as `status` names the open scene, such as \
                                    `scenes/level2.ron`, or absolute; in one of the project's \
                                    scenes folders, ending in `.ron`",
                },
                "discard": {
                    "type": "boolean",
                    "default": false,
                    "description": "For `open` and `new`: whether to discard the open scene's \
                                    unsaved edits",
                },
            })
        },
        required: &["action"],
    },
    Tool {
        name: "capture",
        description: "Writes the game's view as a PNG once a frame renders it, as it's shown, the \
                      viewport and the game's `.ui` menus and HUDs included, without egui's stats \
                      and panels; and answers its `path`, which a tool that reads images opens, \
                      and its size. The game keeps its newest 32 captures.",
        properties: || {
            json!({
                "own": {"type": "boolean", "default": false,
                        "description": "As the game shows it on its own: through its own \
                                        viewpoint, without the viewport"},
                "view_mode": {
                    "anyOf": [view_mode(), {"type": "array", "minItems": 1, "items": view_mode()}],
                    "description": format!("What this capture alone shows in place of the \
                                            view's light, the viewport unchanged, in a frame that \
                                            isn't published. An array is taken in order from \
                                            one world, the game paused for it if it plays, and \
                                            answers an array of captures. {VIEW_MODE}"),
                },
                "rect": {
                    "type": "array",
                    "items": {"type": "integer", "minimum": 0},
                    "minItems": 4,
                    "maxItems": 4,
                    "description": "The part of the view to keep, [x, y, width, height] in pixels \
                                    from its top left, as a HUD's corner",
                },
                "most_side": {
                    "type": "integer",
                    "minimum": 1,
                    "description": format!("The most pixels the PNG's longer side has, scaled \
                                            down to it; {INLINED_SIDE} by default with `inline`"),
                },
                "inline": {"type": "boolean", "default": false,
                           "description": "Whether the answer holds each PNG too, scaled down as \
                                           `most_side` says; `path` has that PNG"},
            })
        },
        required: &[],
    },
    Tool {
        name: "frames",
        description: "Writes the game's next frames in a row, none skipped, as PNGs in `dir`, to \
                      see how the view settles, shimmers, flickers or trails frame by frame \
                      through a scripted move and a hold. Pause the game first to see the view \
                      alone change. Answers `frames` once all are written: each one's `path`, \
                      size, `ticks`, `streaming` and `viewpoint`.",
        properties: || {
            json!({
                "dir": {"type": "string",
                        "description": "An absolute path to a directory that exists, which gets \
                                        `frame-0001.png` on"},
                "count": {"type": "integer", "minimum": 1, "maximum": gg_api::MOST_FRAMES,
                          "description": "How many frames, from the first with nothing on its \
                                          way to the GPU"},
                "viewpoints": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": viewpoint(),
                        "required": ["position", "rotation", "projection"],
                    },
                    "description": "Each frame's viewpoint in turn, as `viewport`'s, the last \
                                    held for the frames after it; without them, the view as it's \
                                    shown, the viewport included",
                },
                "rect": {
                    "type": "array",
                    "items": {"type": "integer", "minimum": 0},
                    "minItems": 4,
                    "maxItems": 4,
                    "description": "The part of each frame to keep, [x, y, width, height] in \
                                    pixels from the view's top left: the frames hold at most \
                                    1 GiB of pixels",
                },
                "view_mode": {
                    "anyOf": [view_mode(), {"type": "null"}],
                    "description": "What to show in place of the view's light, a name as \
                                    `capture`'s `view_mode` takes it",
                },
            })
        },
        required: &["dir", "count"],
    },
    Tool {
        name: "viewport",
        description: "Sets parts of the view's settings, which any client (such as the editor) \
                      sets, the last to set a part winning, until a client changes it or the game \
                      restarts. Leave a part out to keep it; null gives it back to the game, as \
                      you should what you set when done. Answers each part (null where it's the \
                      game's own), `by` (the client that set each), `revision` (changes in the \
                      run), `run`, and `seen` (the viewpoint the last frame drew from, null before \
                      the first or while it isn't finite).",
        properties: || {
            json!({
                "viewpoint": {
                    "type": ["object", "null"],
                    "description": "Where the view is seen from, in place of the game's camera. \
                                    World space is right-handed with +Y up, and a viewpoint \
                                    without rotation looks down -Z",
                    "properties": viewpoint(),
                    "required": ["position", "rotation", "projection"],
                },
                "outline": {
                    "type": ["object", "null"],
                    "description": "An outline round what the view shows of entities and of \
                                    every entity under each, one shape where they touch, with \
                                    a glow past its band, in place of any the game draws; no \
                                    IDs outline nothing",
                    "properties": {
                        "ids": {
                            "type": "array",
                            "items": id(),
                            "description": "The entities to outline, by ID",
                        },
                        "color": numbers(4, "Linear RGBA, alpha not multiplied in"),
                        "width": {
                            "type": "number",
                            "exclusiveMinimum": 0,
                            "description": "The band's width in the view's pixels, past 8 \
                                            drawing 8; the glow reaches as far again",
                        },
                    },
                    "required": ["ids", "color", "width"],
                },
                "grid": {
                    "type": ["string", "null"],
                    "enum": ["xy", "xz", "yz", null],
                    "description": "The plane a grid is drawn in, fitted to the view: `xy`, \
                                    where 2D games are, or `xz`, the ground",
                },
                "colliders": {
                    "type": ["boolean", "null"],
                    "description": "Whether colliders' outlines show, in place of whether the \
                                    game shows them",
                },
                "view_mode": {
                    "anyOf": [view_mode(), {"type": "null"}],
                    "description": format!("What the view shows in place of its light, to see \
                                            how it's made, and which any capture without its own \
                                            `view_mode` shows: {VIEW_MODE}"),
                },
                "skip": {
                    "type": ["array", "null"],
                    "items": {"enum": passes()},
                    "description": "The passes the view leaves out, to narrow down which one makes \
                                    what it shows, each by the name of the environment's field \
                                    that turns it on, or `shadows`: each left out as the game \
                                    would draw without it, the game itself unchanged, and a \
                                    capture with `own` showing it as it is. `[]` or null gives \
                                    them back",
                },
                "max_fps": {
                    "type": ["integer", "null"],
                    "minimum": 1,
                    "description": "The most frames a second an embedded run renders, as a \
                                    window's frame rate limit: at 2 to 10 the view changes frame \
                                    by frame. A run on its own takes its `--max-fps`",
                },
                "render_scale": {
                    "type": ["number", "null"],
                    "minimum": 0.25,
                    "maximum": 1,
                    "description": "The share of the view's pixels rendered across and down, in \
                                    place of the game's own, as its graphics settings set it",
                },
            })
        },
        required: &[],
    },
    Tool {
        name: "overlays",
        description: "Turns the game's debug overlays on and off, those its key below Esc's bar \
                      offers in a development build with `App::debug_overlays`, and answers each \
                      overlay's `name`, `group` (stats, inspect, world, game), whether it's \
                      `on` and, for a World overlay on, the lines and labels it `drew` in the last \
                      frame (0: nothing to show), the names on that no overlay has yet \
                      (`waiting`), the `view_mode`, the \
                      passes left out (`skip`) and whether the `bar` shows. World overlays \
                      (colliders, contacts, velocities, hitboxes, navigation, cells, bounds, axes, \
                      names, skeletons, cameras, lights, sounds) draw with the world, so \
                      `capture` shows them; stats and panels are UI, which it doesn't. Kept for \
                      the game's next runs. Leave every part out to read them.",
        properties: || {
            json!({
                "on": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Names to turn on, in any case, `_` or `-` for a space: the \
                                    engine's, such as `fps`, `memory`, `log`, `inspector`, \
                                    `colliders`, `velocities`, `bounds` or `names`, or the \
                                    game's own, which waits until the game asks for it",
                },
                "off": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Names to turn off; a name in both `on` and `off` is refused",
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
                             "traced_reflection", "reflection_rays", null],
                    "description": "The part of shading the view shows in place of its light, as \
                                    the bar's Render menu picks it; null for the light. The \
                                    viewport's `view_mode` wins over it",
                },
                "skip": {
                    "type": "array",
                    "items": {"enum": passes()},
                    "description": "The passes the view leaves out, in place of those before, \
                                    with the viewport's own; `[]` for none",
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
        description: "The entity the view shows at a pixel, as it's shown, the viewport included: \
                      its ID and name, then its `parent` and `parent_name`, as a unit's for its \
                      shape; all null outside the view or where none draws. A model's node gives \
                      the model's root, which tools change in its place. Answers about four \
                      frames on, and fails while the game runs no frames, as while its window is \
                      minimized.",
        properties: || {
            json!({
                "at": numbers(2, "The pixel, [x, y] from the view's top left, as a capture's PNG \
                                  has it"),
                "within": {"type": "string",
                           "description": "The ID or name of the model's root, or of one of its nodes: \
                                           answers the node drawn at the pixel, not the root"},
            })
        },
        required: &["at"],
    },
    Tool {
        name: "cast",
        description: "What a ray from the view's camera through a pixel, or the view's middle where \
                      a crosshair is, hits first of the colliders, sensors skipped, a 2D one \
                      where it holds the point the ray crosses z = 0: the entity's ID and name, \
                      the `point` hit, the surface's `normal` there and the `distance` from the \
                      camera; ID and name null for none. Reads the camera the last frame drew \
                      and the colliders as the last tick left them, as a game's shot does: what \
                      a shot would hit, where `pick` says what shows, a HUD included. Fails with \
                      api.no_view before a frame has drawn the view.",
        properties: || {
            json!({
                "at": numbers(2, "The pixel, [x, y] from the view's top left, as `pick` takes \
                                  it; the view's middle without it"),
                "exclude": {"type": "string",
                            "description": "The ID or name of an entity whose colliders the ray \
                                            passes through, as a player's in front of the camera. \
                                            Colliders the camera is inside are passed through \
                                            without it"},
            })
        },
        required: &[],
    },
    Tool {
        name: "world_to_screen",
        description: "Where the view shows an entity, by the middle of what it draws, else its \
                      origin, or a world point, from the camera the last frame drew: `at`, the \
                      pixel as `pick` takes it, null outside the view or behind the camera; `turn`, \
                      the radians [right, up] the camera turns to face it, about its own axes, \
                      null without perspective; `distance` from the camera. Hidden or not. To aim \
                      a camera turned by mouse motion, move by `turn` over the game's sensitivity; \
                      a camera orbiting its player moves as it turns, so ask again.",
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
        description: "The images the next frame makes that a `view_mode` (of `capture` or \
                      `viewport`) names, in the order made, each once: its debug name (`view \
                      depth`, `ambient occlusion`, `bloom 1`), what it holds (`color`, `hdr`, \
                      `ids`, `motion`, `visibility`, `depth` or `scalar`, which says how a view \
                      mode reads it) and its [width, height]. A frame showing a part of shading \
                      makes none after the \
                      view's passes, such as bloom's. Answers once a frame renders; fails while \
                      the game runs no frames, as while its window is minimized.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "pixel",
        description: "What shading took and made at one pixel of the view, as numbers: the way to \
                      find what's wrong there (its material, its normal, which light reaches it), \
                      rather than reading a PNG by eye. Captures the pixel as each part of \
                      shading, writing no PNG, with a `pick` and a `viewport`, from one world, the \
                      game paused for them if it plays. Answers `at`, `size` (the view's [width, \
                      height]), `ticks`; `base_color`, `emissive`, `specular_color` (reflected \
                      head-on): linear RGB from 0; `normal` (with its normal map), \
                      `vertex_normal` (without): [x, y, z] in the world, -1 to 1; `metallic`, \
                      `roughness` (from 0.045), `occlusion` (the share of the light from all \
                      around that reaches it): 0 to 1; `direct_light` (the frame's lights', \
                      shadows and all), `sky_light` (from all around, darkened by occlusion), \
                      `reflection`, `diffuse_light`, `specular_light` (diffused and reflected, of \
                      all three), `shown` (the view's pixel): sRGB bytes [r, g, b], exposed and \
                      tonemapped as shown, not linear; `depth`: reversed, 1 at the near plane and \
                      smaller farther, 0 where nothing drew; `distance`: `near / depth` in world \
                      units in front of the viewpoint, not from it, null where nothing drew or \
                      without a perspective; `entity`, `{id, name}` as `pick` answers; \
                      `quantized`: values are 8-bit, good to about 1/255, `distance` to about 3%. \
                      Every value is null for a pixel outside the view. On an unlit material, \
                      each part of shading but `base_color` is 0, and normals [-1, -1, -1].",
        properties: || {
            json!({
                "at": numbers(2, "The pixel, [x, y] from the view's top left, not negative, as a \
                                  capture's PNG has it"),
                "own": {"type": "boolean", "default": false,
                        "description": "Whether to read the view as the game shows it on its \
                                        own, through its own viewpoint, without the viewport"},
            })
        },
        required: &["at"],
    },
    Tool {
        name: "input",
        description: "Hands the game's layers input events, in order, as its window would, as a \
                      frame starts, a `wait` running ticks between them. Release each key and \
                      button you press, and bring sticks and triggers back to rest: the game \
                      holds them until then, or give `hold`. Set the game's actions by name, as \
                      `actions` lists them, with `action` events. \
                      A press of what's down already changes nothing. Without `hold` or a \
                      `wait`, it answers before a tick sees the events, with what your inputs \
                      hold down (`held`) and the presses that changed nothing (`already_down`); \
                      paused, no tick sees them until a `step`.",
        properties: || {
            json!({
                "events": input(),
                "hold": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                    "description": "Ticks (64 a second) to hold what the events press and leave \
                                    down or away from rest, after the last event. It's let go \
                                    after exactly that many, and the answer is the status then, \
                                    as `step`'s; the next tick sees the release. With none left \
                                    down, such as a click's, it just runs the ticks. Paused, the \
                                    hold steps its ticks; refused while stopped.",
                },
            })
        },
        required: &["events"],
    },
    Tool {
        name: "actions",
        description: "The game's controls, to learn them without reading its code. `actions`: \
                      each `name`, its `layer`, `kind` (`button`; `axis`, -1 to 1; `axis2`, \
                      [x, y]), `does` (what its value moves, in what units, and when) and \
                      `bindings`, each a list of sources named as `input` hands them: a button's \
                      one; an axis's negative then positive; a pair of axes' left, right, down \
                      and up. Set one by name with `input`'s `action` event. `controls`: what the \
                      layers read apart from actions, each with its `layer`, `reads` (a source, \
                      or \"motion\", \"scroll\" or \"cursor\", handed as `input`'s events of those \
                      names) and `does`. A layer lists them through `Layer::actions`; a game's \
                      layer that doesn't lists none.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "press",
        description: "Clicks a `.ui` button or widget by name, at the middle of what shows of it, \
                      as a player would: a button presses, a toggle flips, a drop-down opens or \
                      closes, a text field takes the focus, a slider takes its middle value. \
                      Answers the `ui` and `node`, the pixel clicked `at`, the `ticks`, and \
                      `events`: what the UIs gave the game's layers, each `{\"ui\", \"kind\", \
                      \"node\", \"value\"}` with `kind` `pressed`, `focused`, `changed` or `back`. \
                      Empty `events` means no UI took the click, as when another covers it. \
                      Refused, clicking nothing, for a node that's disabled (`ui.disabled`), \
                      doesn't show (`ui.hidden`), isn't a button or widget (`ui.wrong_kind`), or \
                      whose UI takes no input or didn't draw (`ui.no_input`).",
        properties: || {
            json!({
                "node": {"type": "string", "description": "The node's name, as `ui` lists it"},
                "ui": {
                    "type": "string",
                    "description": "The UI's name, as `ui` lists it: needed only where several \
                                    UIs have a node of the name",
                },
                "ticks": {
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 10000,
                    "description": "Ticks (64 a second) to run after the click before answering, \
                                    as `step` does, so the game has acted on it; refused while \
                                    stopped",
                },
            })
        },
        required: &["node"],
    },
    Tool {
        name: "entities",
        description: "A page of the world's entities: each one's ID, name, parent, first \
                      `children` (`children_more` counts the rest) and components' types, and with \
                      `fields`, each one's values of them, as `get` reads them: many entities' \
                      positions or health in one call. Pages follow the order queries find \
                      entities in, which shifts while the game plays, as an entity gains or loses \
                      a component.",
        properties: || {
            json!({
                "with": {"type": "string", "description": "Only those with this component"},
                "roots": {"type": "boolean", "default": false,
                          "description": "Only roots: the level's top, not the nodes a model \
                                          spawns"},
                "parent": {
                    "type": "string",
                    "description": "Only this entity's children, in order, by ID or name, as \
                                    `entity` takes it; not with `roots`",
                },
                "name": {"type": "string",
                         "description": "Only those whose name holds this text, in any case"},
                "children": children(),
                "skip": {"type": "integer", "minimum": 0, "default": 0},
                "take": {"type": "integer", "minimum": 0, "maximum": 10000, "default": 100},
                "fields": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Fields to read of each entity, answered in its `fields` by \
                                    field: a component's type for the whole component, or its \
                                    type, `.` and a path, as `Transform.translation` or \
                                    `Sprite.rect[1]`. An entity without the component goes \
                                    without the field.",
                },
            })
        },
        required: &[],
    },
    Tool {
        name: "entity",
        description: "An entity: its ID, name, parent, first `children` (`children_more` counts \
                      the rest, which `entities` with `parent` lists) and components' values; \
                      `bounds`, the sphere round what it and those under it draw, and `box`, the \
                      box along the world's axes round the same, `{\"min\", \"max\"}`; and \
                      `touching`, the entities its colliders touched at the last step of physics \
                      and those a character hit as it moved or stands on, or touch now \
                      for a body whose transform or colliders were set since, each \
                      `{\"id\", \"name\", \"sensor\"}`. For an instance's entity (its root, or \
                      one its prefab gives), `instance` too: the \
                      outermost instance's `root` and `prefab`; `link`, its own prefab, if it's an \
                      instance's root; `overrides`, each component differing from its prefab with \
                      the fields that differ (`\"\"` for the whole), as `revert` takes them; and \
                      `added`, the components its prefab doesn't give.",
        properties: || json!({"id": entity(), "children": children()}),
        required: &["id"],
    },
    Tool {
        name: "get",
        description: "A component's value, or its field at a path, such as `translation.x` or \
                      `rect[1]`. The path may instead follow the component's type and `.`, as \
                      `Transform.translation.x`.",
        properties: || {
            json!({
                "id": entity(),
                "component": {"type": "string"},
                "path": {"type": "string", "default": ""},
            })
        },
        required: &["id", "component"],
    },
    Tool {
        name: "types",
        description: "The world's component types in registration order, each with the value an \
                      `add` without one gives it, or why there's none; and the descriptions of the \
                      types they hold, by which values are read and written: fields and variants, \
                      with their types, bounds, defaults and docs. All of them run to some 100 KB: \
                      name the types to ask about in `names`.",
        properties: || {
            json!({
                "names": {
                    "type": "array",
                    "items": {"type": "string"},
                    "description": "Only these types, components or the types they hold, such as \
                                    `PointLight`, and the types they hold; refused with \
                                    `reflect.unknown_type` for a name no type has",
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
        description: "The world's cells, where `Cells` cuts it into scene files that come in \
                      around its streaming sources: its `Cells` entity, folder and cell size; \
                      its streaming sources, each where it is and its radius (the viewport's \
                      viewpoint among them while stopped, as the editor's camera is); and each \
                      cell in, coming, keeping what it held, refused, holding a streamed root or \
                      filed, with its streamed roots' count and whether a scene save would write \
                      it. `world` is null without cells.",
        properties: || json!({}),
        required: &[],
    },
    Tool {
        name: "spectrogram",
        description: "Decodes a sound's file whole and writes its spectrogram as a PNG, which \
                      shows it to an agent that can't hear: time left to right over the whole \
                      sound; frequency up, evenly in octaves from `low_hz` to `high_hz`; black at \
                      -80 dBFS or quieter, through purple and orange to pale yellow at 0 dBFS. \
                      Dashed gray lines mark 100 Hz, 1 kHz and 10 kHz, and a red strip along the \
                      top marks columns with a clipped sample. Answers the PNG's `path` and what \
                      the sound measures: `seconds`, `rate`, `peak_db` and `rms_db` (dBFS, -120 \
                      for silence), `clipped` (samples at full scale: more than a few is \
                      clipping), `silent` (seconds before and after the sound), `loudest_hz`, \
                      `centroid_hz` (higher is brighter) and `bands` (shares of energy below \
                      250 Hz, to 4 kHz, and above). With `against`, compares it with a target: \
                      both drawn from 0 to the longer's end over the frequencies both have, the \
                      PNG orange where the sound is louder, cyan where quieter (full at 30 dB), \
                      gray where they match. `compared` then holds the target's facts, \
                      `distance_db` (mean difference a pixel: smaller is closer, 0 the same) and \
                      the 8 `regions` that differ most, most first: `seconds`, `hz`, `level_db` \
                      (positive where the sound is louder), `share` of the difference, each \
                      sound's `loudest_hz` there and the `cents` between them. Draw a region again \
                      with its `seconds` and `hz` to see it finer: fewer octaves see pitch finer.",
        properties: || {
            json!({
                "sound": {"type": "string",
                          "description": "The file, from the asset root as `sounds/hit.wav`, or \
                                          absolute: WAV, Ogg Vorbis, FLAC or MP3, or a sound \
                                          file (`.sound`), whose take 0 it renders"},
                "against": {"type": "string",
                            "description": "A target's file to compare the sound with, named the \
                                            same way"},
                "seconds": {"type": "array", "items": {"type": "number"},
                            "minItems": 2, "maxItems": 2,
                            "description": "From and to, in seconds: all of it unless given"},
                "hz": {"type": "array", "items": {"type": "number", "exclusiveMinimum": 0},
                       "minItems": 2, "maxItems": 2,
                       "description": "From and to in Hz: 20 Hz to half the rate unless given"},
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
        description: "Fits a recording with a sound file, short text to read and edit, and \
                      writes it at `path`: sine tones, the recording's partials, their pitch and \
                      level as curves over time, and the noise left, in bands split evenly in \
                      octaves, each white noise through a band-pass, its level a curve. The fit \
                      is mono, and the window it hears through blurs time by some 20 ms either \
                      way. A tone or band stays only if the fit is nearer with it. Answers the \
                      `path`, the `tones` and `bands` it holds, and `compared`, \
                      as `spectrogram` with the fit as the sound and the recording as `against` \
                      answers it: `distance_db`, smaller nearer, and the regions that differ \
                      most. Draw one with `spectrogram` to see it, edit the file, and compare \
                      again.",
        properties: || {
            json!({
                "sound": {"type": "string",
                          "description": "The recording's file, from the asset root as \
                                          `sounds/hit.wav`, or absolute: WAV, Ogg Vorbis, FLAC \
                                          or MP3, or a sound file, whose take 0 it renders"},
                "path": {"type": "string",
                         "description": "The sound file to write, ending `.sound`, named the \
                                         same way. A file there is replaced, and a game whose \
                                         sounds folder holds it adds it"},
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
        description: "Brings a sound file nearer a recording by moving its numbers, and writes \
                      it: its frequencies, levels and times, a step up and down at a time, and a \
                      curve's or envelope's levels or frequencies together, keeping what brings \
                      it nearer and halving a step that doesn't, until each step is at its \
                      finest or `tries` renders are spent. Ranges, pans, the sound's length and \
                      names stay. Only the numbers it moved are rewritten, so comments and layout \
                      stay. Use it on a file from `fit_sound`, whose window blurs attacks, or on \
                      one written by hand with the layers the sound needs. Answers the `path`, \
                      `before_db`, the `numbers` it could move, how many it `changed`, the \
                      `tries` it took, and `compared`, as `fit_sound` answers it. A try takes \
                      some 20 ms on 18 cores in a development build; the call waits 55 s.",
        properties: || {
            json!({
                "sound": {"type": "string",
                          "description": "The sound file (`.sound`), from the asset root as \
                                          `sounds/hit.sound`, or absolute"},
                "against": {"type": "string",
                            "description": "The recording to bring it nearer, named the same \
                                            way: WAV, Ogg Vorbis, FLAC or MP3, or a sound file"},
                "path": {"type": "string",
                         "description": "Where the refined file goes, ending `.sound`: `sound` \
                                         itself unless given"},
                "tries": {"type": "integer", "minimum": 1,
                          "maximum": gg_api::MOST_REFINE_TRIES, "default": 1000,
                          "description": "The most renders"},
            })
        },
        required: &["sound", "against"],
    },
    Tool {
        name: "assets",
        description: "A page of the game's assets by path from its asset root, as `scene` names \
                      files: each one's ID (16 hex digits, null while it has none), kind, whether \
                      a layer added it, and `problem` with its ID file, as `asset.duplicate_id`; \
                      and `orphans`, ID files whose assets are gone, as after a rename made with \
                      an edit. Answers once the game has looked at the asset root since the call, \
                      so files added or renamed before it are listed. The game, but a lockstep \
                      joiner, writes each missing ID file, `<file>.meta` (commit it with its \
                      file), and moves one a lone rename left behind.",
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
        description: "Each UI the game's layers added from a `.ui` file, laid out for its view, to \
                      check a layout as data: `name`, its file's `asset` ID and `path`, whether \
                      the last frame `drawn` it, `input`, `focus`, and `nodes`, each after its \
                      parent: `name`, `kind`, `parent`, `rect` ([x, y, width, height] from the \
                      view's top left in canvas units, 1,080 to its height), `pixels` (the same in \
                      the view's pixels, as a capture has them), `visible`, `text`, a widget's \
                      `value` ({\"number\": 0.5}, {\"on\": true} or {\"choice\": 1}), `disabled`, \
                      `focused` and `pressed`. An edited file reloads, each node keeping what the \
                      game's code set. Press a button or widget by name with `press`; type into a \
                      text field pressed so with `input`'s `text`; scroll a list under the cursor \
                      with `input`'s `scroll`.",
        properties: || json!({}),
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
                      back, and answers the IDs of the entities it made. While a copy plays, \
                      `not_kept` says the world as edited refused what the copy took, as an edit \
                      of an entity the copy's code spawned: a stop drops it, and a scene save \
                      leaves it out.",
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
                                \"in_place\"?}}, keeping the entity's own transform, or with \
                                \"in_place\" true where it is in the world; {\"unlink\": \
                                {\"id\"}}, unlinking a prefab's instance into entities of its \
                                own; {\"revert\": {\"id\", \"component\", \"path\"?}}, setting a \
                                field of an instance's entity back to its prefab's. Values are \
                                JSON as `entity` shows them; a struct missing fields takes \
                                their defaults",
            }, "play": play()})
        },
        required: &["operations"],
    },
    Tool {
        name: "save_prefab",
        description: "Saves an entity and its descendants as a new prefab with its ID file, \
                      writing over nothing, its root at its origin, and links the entity to it as \
                      one edit, which `undo` unlinks, leaving the file; its entities keep their \
                      IDs. Answers the prefab's path from the asset root and its name, its asset \
                      ID. A run started afresh has it only where code loads it \
                      (`Context::add_prefab`) or a scene names it.",
        properties: || {
            json!({
                "id": entity(),
                "path": {
                    "type": "string",
                    "description": "The prefab's file, from the game's asset root, in a folder \
                                    there that its scan reaches (no hidden or `target` folder), \
                                    ending in `.prefab`; by default in `prefabs/`, named after \
                                    the entity",
                },
            })
        },
        required: &["id"],
    },
    Tool {
        name: "set",
        description: "Sets a component's field at a path, such as `translation.x`, or the whole \
                      component for an empty path, as an edit `undo` takes back. The path may \
                      instead follow the component's type and `.`, as `Transform.translation.x`. \
                      Answers as `apply` does, `not_kept` included.",
        properties: || {
            json!({
                "id": entity(),
                "component": {"type": "string"},
                "path": {"type": "string", "default": ""},
                "value": {"description": "As `entity` shows values"},
                "play": play(),
            })
        },
        required: &["id", "component", "value"],
    },
    Tool {
        name: "undo",
        description: "Undoes an author's last edit, yours by default, and answers it; null if \
                      there's none. Refused and kept where it would change what another author \
                      set since (`ops.overwrites`), which `force` overrides.",
        properties: || json!({"author": author(), "force": force()}),
        required: &[],
    },
    Tool {
        name: "redo",
        description: "Redoes the last edit an author undid, yours by default, and answers it; null \
                      if there's none. Refused and forced like `undo`.",
        properties: || json!({"author": author(), "force": force()}),
        required: &[],
    },
    Tool {
        name: "edits",
        description: "Each author's edits, or one author's: the last of those undo steps back \
                      through, and of those redo does, with `done_more` and `undone_more` counting \
                      the rest. A log keeps an author's last 1,000 edits.",
        properties: || {
            json!({
                "author": author(),
                "last": {"type": "integer", "minimum": 0, "default": crate::MOST_EDITS,
                         "description": "The most edits of each list, those undo and redo step \
                                         first"},
            })
        },
        required: &[],
    },
    Tool {
        name: "debug",
        description: "Debugs the game's Luau scripts: sets `breakpoints`, does `action`, waits up \
                      to `wait_ms` for a stop; then answers where a script `stopped` (its stack, \
                      each function's script, line, locals and upvalues), the pause or step \
                      `asked`, the `breakpoints` and the `scripts`. A stopped script waits inside \
                      its tick, and the game with it, the tools but `debug`, `logs` and `sessions` \
                      waiting too, until `debug` has it go on. A stop no `debug` asks about for 2 \
                      minutes goes on, every breakpoint cleared (`script.unattended`).",
        properties: || {
            json!({
                "breakpoints": {
                    "type": "object",
                    "description": "A script's breakpoints, in place of those it had, each at its \
                                    line or the next with code; no lines clears them",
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
                    "description": "`pause` stops the next line a script runs; from a stop, \
                                    `continue` goes on to the next, and the steps step",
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
                      `last` it keeps, or those since `from`. Answers them with `next` and \
                      `run`, for the next call, and how many it `missed`, dropped before they were \
                      read.",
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
                    "description": "An earlier answer's `next`, with that answer's `run`: the \
                                    events since it",
                },
                "run": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "The earlier answer's `run`, so that after the game restarts, \
                                    its events are read from the oldest kept",
                },
                "last": {
                    "type": "integer",
                    "minimum": 0,
                    "default": crate::MOST_LOG_LINES,
                    "description": "How many of the last events, without `from`",
                },
                "code": {
                    "type": "string",
                    "description": "Only events whose `code` starts with this, as `script.` for \
                                    every script's error",
                },
            })
        },
        required: &[],
    },
];

fn tools() -> Value {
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
    TOOLS.iter().map(tool).collect()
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

fn play() -> Value {
    json!({
        "type": "boolean",
        "default": false,
        "description": "Whether the edit changes the copy a project's game plays alone, as its \
                        ticks do: a test's setup, which `stop` drops and a scene save leaves out; \
                        `undo` and `redo` step it in the copy alone. Without it, an edit passes \
                        through to the world as edited. Refused while the game is stopped \
                        (`api.stopped`); any edit where no copy plays",
    })
}

fn force() -> Value {
    json!({
        "type": "boolean",
        "default": false,
        "description": "Whether to put the edit's values back over another author's later sets \
                        of what it changes, which refuse it otherwise; what the game's ticks \
                        changed refuses nothing",
    })
}

fn author() -> Value {
    json!({
        "type": "string",
        "description": "Whose edits: an MCP client's name, `gg`, or a scene file's path, such as \
                        `scenes/grid.ron`; yours without one",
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
                "description": "A key went down or up, by its position, as W3C UI Events' `code` \
                                names it, such as `KeyW`, `Space`, `ArrowLeft` or `ShiftLeft`",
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
            variant("cursor", numbers(2, "The cursor moved over the view, to [x, y], pixels from \
                                          its top left, as a capture's PNG has it")),
            {
                "type": "string",
                "enum": ["cursor_entered", "cursor_left"],
                "description": "The cursor came over the view, or left it",
            },
            variant("motion", numbers(2, "The mouse moved [x, y] in its own units, as its raw \
                                          motion goes, positive right and down, moving no \
                                          cursor: for looking about with the cursor grabbed")),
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
                            "description": "Another button, by its number, which differs from \
                                            one platform to another",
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
                "description": "Ticks (64 a second) to run before the events after it, stepped \
                                while paused: a key held across a jump, a click once a unit has \
                                walked. The answer is then the status once the last event is \
                                handed or the hold ends, as `step`'s. The waits and `hold` run \
                                10,000 ticks at most together",
            })),
            variant("aim", json!({
                "anyOf": [
                    {"type": "string"},
                    {"type": "array", "items": {"type": "number"}, "minItems": 3, "maxItems": 3},
                ],
                "description": "The ID or name of an entity, or a point of the world's [x, y, z], \
                                to move the cursor to, at the pixel `world_to_screen` answers for \
                                it, read as the event is handed so a moving target is aimed at \
                                where it is \
                                then. Fails with api.unseen, handing nothing after it, where the \
                                view doesn't show it",
            })),
            variant("pad_button", json!({
                "type": "object",
                "description": "A gamepad's button went down or up, by position: `south` is \
                                Xbox's A and PlayStation's Cross. A trigger's press as a button \
                                is `left_trigger` or `right_trigger`, apart from its travel",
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
                                `value`. It's handed as the events of the first binding that \
                                gives the value, as a player's keys or stick would, on pad 0, \
                                the others let go of: keys and buttons give -1, 0 and 1; sticks \
                                and triggers, values between. Fails with api.no_action, naming the actions, for a name \
                                no layer binds, handing nothing",
                "properties": {
                    "name": {"type": "string"},
                    "value": {"anyOf": [
                        {
                            "type": "number",
                            "minimum": -1,
                            "maximum": 1,
                            "description": "A button's 1, pressed, the default, or 0, released; \
                                            an axis's -1 to 1",
                        },
                        numbers(2, "A pair of axes' [x, y], each -1 to 1"),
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
        Ok(Ran::Image(result, pngs)) => {
            let mut content = vec![text(result)];
            for png in pngs {
                let data = base64(&png);
                content.push(json!({"type": "image", "data": data, "mimeType": "image/png"}));
            }
            json!({"content": content, "isError": false})
        }
        Err(failure) => {
            let error = json!({"error": {"code": failure.code, "message": failure.message}});
            json!({"content": [text(error.to_string())], "isError": true})
        }
    };
    Ok(done)
}

enum Ran {
    Json(String),
    Image(String, Vec<Vec<u8>>),
}

/// Fails with `gg.args` for an unknown tool. Otherwise fails like the call it makes.
fn run(pick: &Pick, name: &str, mut arguments: Map<String, Value>) -> Result<Ran, Failure> {
    let call = |method: &str, params: Value| {
        game::call(pick, method, params).map(|result| Ran::Json(result.get().to_owned()))
    };
    match name {
        "retry" => game::retry(pick).map(|result| Ran::Json(result.get().to_owned())),
        "sessions" => {
            game::sessions(pick.project.as_deref()).map(|sessions| Ran::Json(sessions.to_string()))
        }
        "art" => {
            let timeout = Duration::from_secs(TIMEOUT_S);
            let asked = crate::art::from_arguments(arguments, pick.project.as_deref(), timeout)?;
            crate::art::art(&asked).map(|done| Ran::Json(done.to_string()))
        }
        _ if crate::NO_PARAMETERS.contains(&name) || name == "snapshot" => call(name, Value::Null),
        // `scene`'s and `save_prefab`'s paths stay as given: from the asset root.
        "step" | "scene" | "pick" | "cast" | "world_to_screen" | "input" | "press" | "get"
        | "apply" | "save_prefab" | "undo" | "redo" | "assets" | "debug" | "overlays" | "types"
        | "fit_sound" => call(name, Value::Object(arguments)),
        "refine_sound" => {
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
                        Failure::new("gg.args", message)
                    })?,
            };
            let answer = game::call(pick, name, Value::Object(arguments))?;
            let answer = game::fewer_children(answer.get(), name == "entity", most);
            Ok(Ran::Json(answer))
        }
        "edits" => {
            arguments
                .entry("last")
                .or_insert_with(|| json!(crate::MOST_EDITS));
            call(name, Value::Object(arguments))
        }
        "viewport" | "frames" => {
            // A name that isn't a variant's names an image, like in `capture`.
            if let Some(view_mode) = arguments.get_mut("view_mode")
                && !view_mode.is_null()
            {
                *view_mode = game::view_mode(view_mode)?;
            }
            call(name, Value::Object(arguments))
        }
        "set" => {
            arguments.entry("path").or_insert_with(|| json!(""));
            let play = arguments.remove("play");
            let mut params = json!({"operations": [{"set": arguments}]});
            // `play` is left out unless true, because an older game's API refuses it.
            if let Some(play @ Value::Bool(true)) = play {
                params["play"] = play;
            }
            call("apply", params)
        }
        "spectrogram" => {
            let inline = inline_of(&mut arguments, true)?;
            let taken = game::call(pick, name, Value::Object(arguments))?;
            captured_as(&[taken], false, inline)
        }
        "capture" => {
            let inline = inline_of(&mut arguments, false)?;
            let params = capture_params(&mut arguments, inline);
            // An array of view modes answers an array, even of one.
            let (view_modes, listed) = match arguments.remove("view_mode") {
                None | Some(Value::Null) => (Vec::new(), false),
                Some(Value::Array(given)) if given.is_empty() => {
                    let message = "`view_mode` is a name, or an array of at least one";
                    return Err(Failure::new("gg.args", message));
                }
                Some(Value::Array(given)) => (view_modes_of(&given)?, true),
                Some(given) => (view_modes_of(&[given])?, false),
            };
            let taken = game::captures(pick, params, &view_modes)?;
            captured_as(&taken, listed, inline)
        }
        "pixel" => {
            let bad = |message: String| Failure::new("gg.args", message);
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
        "wait" | "rebuild" | "hold" | "release" => {
            let timeout = match arguments.get("timeout_s") {
                None | Some(Value::Null) if name == "hold" => HOLD_TIMEOUT_S,
                None | Some(Value::Null) => TIMEOUT_S,
                Some(given) => given
                    .as_u64()
                    .filter(|&seconds| seconds > 0)
                    .ok_or_else(|| {
                        let message =
                            format!("`timeout_s` is a whole number of seconds, not {given}");
                        Failure::new("gg.args", message)
                    })?,
            };
            let timeout = Duration::from_secs(timeout);
            let told = match name {
                "wait" => runs::wait(pick, timeout)?,
                "hold" | "release" => runs::hold(pick, name == "release", timeout)?,
                _ => {
                    let switch = |name: &str| match arguments.get(name) {
                        None | Some(Value::Null) => Ok(false),
                        Some(Value::Bool(on)) => Ok(*on),
                        Some(given) => {
                            let message = format!("`{name}` is true or false, not {given}");
                            Err(Failure::new("gg.args", message))
                        }
                    };
                    runs::rebuild(pick, timeout, switch("fresh")?, switch("discard")?)?
                }
            };
            Ok(Ran::Json(told.to_string()))
        }
        "logs" => {
            let level = arguments.get("level").and_then(Value::as_str);
            let level = level.unwrap_or("warn").to_ascii_lowercase();
            if !gg_api::LEVELS.contains(&level.as_str()) {
                let message = format!(
                    "`level` is `error`, `warn`, `info`, `debug` or `trace`, not `{level}`"
                );
                return Err(Failure::new("gg.args", message));
            }
            let number = |name: &str| match arguments.get(name) {
                None | Some(Value::Null) => Ok(None),
                Some(given) => given.as_u64().map(Some).ok_or_else(|| {
                    let message = format!("`{name}` is a whole number, not {given}");
                    Failure::new("gg.args", message)
                }),
            };
            let last = number("last")?.unwrap_or(crate::MOST_LOG_LINES as u64);
            let mut params = match (number("from")?, number("run")?) {
                // A cursor numbers one run's events, and a restart starts the numbers again.
                (Some(_), None) => {
                    let message = "takes `from` with the `run` of the answer it came from";
                    return Err(Failure::new("gg.args", message));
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
                    return Err(Failure::new("gg.args", message));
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
            "gg.args",
            format!("there's no tool `{other}`"),
        )),
    }
}

/// `capture`'s params of a tool's `arguments`, but its view modes.
///
/// An inlined PNG is scaled down to what a model reads ([`INLINED_SIDE`]), unless `most_side`
/// says otherwise. Parts not given are left out, because an older game's API refuses some.
fn capture_params(arguments: &mut Map<String, Value>, inline: bool) -> Value {
    let mut params = json!({});
    for part in ["own", "rect", "most_side"] {
        match arguments.remove(part) {
            None | Some(Value::Null) => {}
            Some(given) => params[part] = given,
        }
    }
    if inline && params.get("most_side").is_none() {
        params["most_side"] = json!(INLINED_SIDE);
    }
    params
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
            Err(Failure::new("gg.args", message))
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
            Failure::new("gg.io", format!("can't read the capture {path}: {error}"))
        })?);
    }
    Ok(Ran::Image(answer, pngs))
}

fn base64(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, &byte)| n | u32::from(byte) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(DIGITS[(n >> (18 - 6 * i) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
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
        assert_eq!(gone.as_deref(), Some("gg.io"));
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
            json!("view depth"),
            json!({"image": "id"}),
        ]);
        let want = [
            json!("roughness"),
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
            ("ui", "ui", none(), &[], &[]),
            ("images", "images", none(), &[], &[]),
            ("actions", "actions", none(), &[], &[]),
            ("step", "step", fields!(gg_api::Step), &[], &[]),
            ("scene", "scene", fields!(gg_api::Scene), &[], &[]),
            // The game names the PNG's path; `pixel` reads a pixel. gg reads the PNG to inline it.
            (
                "capture",
                "capture",
                fields!(gg_api::Capture),
                &["path", "at"],
                &["inline"],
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
            // gg cuts each entity's child IDs to `children`.
            (
                "entities",
                "entities",
                fields!(gg_api::Entities),
                &[],
                &["children"],
            ),
            (
                "entity",
                "entity",
                fields!(gg_api::Entity),
                &[],
                &["children"],
            ),
            ("get", "get", fields!(gg_api::Field), &[], &[]),
            ("types", "types", fields!(gg_api::Describe), &[], &[]),
            ("assets", "assets", fields!(gg_api::Assets), &[], &[]),
            // The game names the snapshot's file, and no tool ends the game.
            (
                "snapshot",
                "snapshot",
                fields!(gg_api::Snapshot),
                &["path", "quit"],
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
            ("set", "apply", set_fields(), &[], &["play"]),
            ("undo", "undo", fields!(gg_api::Undo), &[], &[]),
            ("redo", "redo", fields!(gg_api::Undo), &[], &[]),
            ("edits", "edits", fields!(gg_api::Edits), &[], &[]),
            ("debug", "debug", fields!(gg_api::Debug), &[], &[]),
            // A wait would hold the call; `from` reads on from an answer.
            ("logs", "logs", fields!(gg_api::Logs), &["wait_ms"], &[]),
        ];
        // Answered by gg itself, not by one of the game's methods.
        let gg_alone = [
            "sessions", "wait", "retry", "rebuild", "hold", "release", "pixel", "art",
        ];
        let listed = tools();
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
        // Each command gg calls with no parameters is a method.
        for method in crate::NO_PARAMETERS {
            assert!(gg_api::METHODS.contains(&method), "{method}");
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
        assert_eq!(fields!(gg_api::Step), ["ticks"]);
        assert_eq!(fields!(gg_api::Entity), ["id"]);
        assert_eq!(set_fields(), ["id", "component", "path", "value"]);
    }

    #[test]
    fn an_inlined_capture_is_scaled_down_unless_asked_otherwise() {
        let given = |arguments: Value| match arguments {
            Value::Object(arguments) => arguments,
            _ => panic!("an object"),
        };
        let params = capture_params(&mut given(json!({"own": true})), false);
        assert_eq!(params, json!({"own": true}));
        let params = capture_params(&mut given(json!({"rect": [0, 0, 8, 8]})), true);
        let want = json!({"rect": [0, 0, 8, 8], "most_side": INLINED_SIDE});
        assert_eq!(params, want);
        let params = capture_params(&mut given(json!({"most_side": 4000})), true);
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
    fn base64_is_rfc_4648s() {
        let cases = [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foobar", "Zm9vYmFy"),
        ];
        for (bytes, encoded) in cases {
            assert_eq!(base64(bytes.as_bytes()), encoded, "{bytes}");
        }
    }

    #[test]
    fn a_client_initializes_and_lists_the_tools() {
        let mut pick = pick();
        let initialize = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{
            "protocolVersion":"2025-06-18","capabilities":{},
            "clientInfo":{"name":"claude-code","version":"2.0"}}}"#
            .replace('\n', "");
        let answer = answer(&mut pick, &initialize).expect("answered");
        assert_eq!(answer["id"], 1);
        assert_eq!(answer["result"]["protocolVersion"], "2025-06-18");
        assert_eq!(pick.client, "claude-code");
        let instructions = answer["result"]["instructions"].as_str();
        assert!(instructions.is_some_and(|text| text.contains("<file>.meta")));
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
        let tools = listed["result"]["tools"].as_array().expect("tools");
        assert!(tools.len() > 10);
        for tool in tools {
            assert_eq!(tool["inputSchema"]["type"], "object", "{tool}");
        }
        let assets = tools.iter().find(|tool| tool["name"] == "assets");
        let kinds = &assets.expect("an `assets` tool")["inputSchema"]["properties"]["kind"]["enum"];
        assert_eq!(*kinds, json!(gg_api::asset::KINDS));
        assert!(tools.iter().any(|tool| tool["name"] == "ui"), "a `ui` tool");
        let unknown = super::answer(&mut pick, r#"{"jsonrpc":"2.0","id":3,"method":"nope"}"#);
        assert_eq!(unknown.expect("answered")["error"]["code"], -32601);
        let broken = super::answer(&mut pick, "{").expect("answered");
        assert_eq!(broken["error"]["code"], -32700);
    }

    /// Each tool is a command with help, with `-` for `_`: `save_prefab` is `save-prefab`.
    #[test]
    fn each_tool_is_a_command_with_help() {
        for tool in tools().as_array().expect("tools") {
            let name = tool["name"].as_str().expect("a name").replace('_', "-");
            assert!(crate::section(&name).is_ok(), "{name}");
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
                text.is_some_and(|text| text.contains("gg.args")),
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
            assert!(text.contains("gg.args"), "{arguments}: {text}");
        }
        let call = r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"nope"}}"#;
        let answer = super::answer(&mut pick(), call).expect("answered");
        assert_eq!(answer["error"]["code"], -32602);
        let odd = super::answer(&mut pick(), r#"{"jsonrpc":"2.0","id":6,"method":7}"#);
        assert_eq!(odd.expect("answered")["id"], 6);
    }
}
