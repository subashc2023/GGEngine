//! `gg new`: makes a new game, as ARCHITECTURE.md's Game code describes.
//!
//! In the engine's workspace, the game is a member at `games/<NAME>`, which `gg new` adds to the
//! root manifest's members ([`joined`]). Elsewhere it's a workspace of its own at `<NAME>`. That
//! workspace builds against the `--engine` and has copies of the engine's settings.

use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::Write as _;
use std::path::{Component, Path, PathBuf};

use gg_api::{Failure, Project};
use serde_json::{Value, json};

use crate::build;
use crate::codes;

const MANIFEST: &str = r#"[package]
name = "{name}"
version.workspace = true
edition.workspace = true
{license}publish.workspace = true

# GPU drivers apply per-game profiles by executable name: engine executables get a `gg-` prefix to
# stay clear of such matches.
[[bin]]
name = "gg-{name}"
path = "src/main.rs"

[dependencies]
gg-engine.workspace = true

[build-dependencies]
# Digests what the game's code is compiled from, which its sessions name its build by.
gg-api.workspace = true

[features]
default = ["dev"]
# A development build serves the tool API, applies its scene file's saves and reloads its assets as
# they change. A build without it runs from the game's package, as shipping builds do.
dev = ["gg-engine/dev"]

[lints]
workspace = true
"#;

/// The workspace [`MANIFEST`] inherits from; `{engine}` is [`Source::dependencies`] and `{patch}`
/// [`Source::patch`].
const WORKSPACE: &str = r#"# The game's own workspace. The crates its members use, the engine's among them, are declared once
# here. Each member names them with `workspace = true`, as in the engine's workspace.
[workspace]
resolver = "3"

[workspace.package]
version = "0.1.0"
edition = "2024"
publish = false

[workspace.dependencies]
# The engine the game builds against, as `gg new --engine` named it.
{engine}

# Luau's C++ as the engine patches it, so that Luau's own work pays from a script's budget. Cargo
# takes a patch only from the root manifest of the workspace it builds, so the game names the
# engine's here; the engine's build refuses Luau without it.
[patch.crates-io]
{patch}

[workspace.lints.rust]
# A crate or one of its modules opts in to unsafe code with a stated reason, as the engine's
# AGENTS.md says.
unsafe_code = "deny"

[workspace.lints.clippy]
undocumented_unsafe_blocks = "warn"
too_long_first_doc_paragraph = "warn"
# A hash map's order differs between runs, so a `for` over one that reaches the simulation or the
# wire parts peers' worlds. A loop whose order can't matter says why in an `#[expect]`.
iter_over_hash_type = "warn"
# A `#[must_use]` value thrown away by `let _ =` hides a failure. A discard that is fine says why in
# an `#[expect]`; tests discard freely, by an `allow` at the root of each crate whose tests do.
let_underscore_must_use = "warn"
# A `_` arm that stands for one variant names it, so a variant added later isn't taken unseen.
match_wildcard_for_single_variants = "warn"

"#;

const BUILD: &str = r#"//! Tells the game's code `GG_SOURCE`, the digest of what it's compiled from.
//!
//! The game's sessions name its build by that digest. This also gives the game's Windows executable
//! its version info. gg-api's `build` says how.

fn main() -> Result<(), gg_api::Failure> {
    gg_api::build::emit()
}
"#;

const MAIN: &str = r#"//! {name}, a game made with GGEngine.
//!
//! Its start scene, `scenes/main.ron`, holds a camera and the player, a square that the arrow keys,
//! WASD or a pad's left stick move, as `actions.ron` binds them and the HUD, `ui/hud.ui`, says. A
//! development build applies the scene's saves as it runs, and binds the actions again as their
//! file is saved.
//! The Luau scripts in `scripts/` load as the game starts, and a development build loads one added
//! there as it's saved. So do the UI files in `ui/`, the sounds in `sounds/` and the prefabs in
//! `prefabs/`. Scripts name the UIs, the sounds and the music in `music/` by their file names, and
//! the prefabs by their paths.

// A build without `dev`, which is how the game ships, opens no console window on Windows. Its JSON
// log still records the run. What it prints still reaches a process it's piped to, such as a tool
// or CI.
#![cfg_attr(not(feature = "dev"), windows_subsystem = "windows")]

use std::ops::ControlFlow;
use std::process::ExitCode;
use std::time::Duration;

use gg_engine::prelude::*;

fn main() -> ExitCode {
    gg_engine::run(app())
}

/// The game, with the engine's debug overlays: what `main` runs, what its recordings replay, and
/// what a restart in place builds again (`App::hot`).
///
/// Its front end is the engine's: a title over the start scene, a pause, the player's settings and
/// a Quit. A player's run opens on it, and `gg run` starts in the game, unless given `-- --menu`.
/// `FrontEnd`'s methods name its levels, its credits and its music.
fn app() -> App {
    let app = gg_engine::game!("{name}").hot(app);
    app.layer(Game::new())
        .debug_overlays()
        .front_end(FrontEnd::new("{name}"))
}

/// What the player steers: it moves `speed` units a second along `heading`.
///
/// A number of the Rust code's to tune live is best in a component, such as `speed`, which `gg set`
/// changes as the game runs. A script's is best in a local of its chunk, which a reload changes
/// (docs/LUAU.md's Reload).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
struct Player {
    #[reflect(min = 0.0, default = 4.0)]
    speed: f32,
    /// The steer as the last tick read it, of length at most 1.
    heading: Vec2,
}

/// The actions Rust reads, by the names `actions.ron` gives them. Scripts read the rest by name.
#[derive(Clone, Copy, Debug)]
enum Act {
    /// Moves the player.
    Steer,
}

/// The game's layer: its frames, and the ticker it hands the engine as the run starts.
struct Game {
    /// What `actions.ron` binds.
    actions: ActionFile,
    /// The UIs of `ui/`, drawn in the order of their names, so the last is on top.
    uis: UiFolder,
    /// What runs at each tick, which `load` makes and `ticks` hands over.
    play: Option<Play>,
}

impl Game {
    fn new() -> Self {
        Self {
            actions: ActionFile::default(),
            uis: UiFolder::default(),
            play: None,
        }
    }
}

impl Layer for Game {
    /// Registers the player, which the start scene names. Then binds the actions, adds the UIs,
    /// sounds, music and prefabs, which scripts name, and loads the scripts, which may name the
    /// player too. Paths are from the game's directory, wherever the game runs.
    fn load(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.world_mut().register::<Player>()?;
        self.actions = cx.load_actions("actions.ron")?;
        self.uis = cx.add_uis("ui")?;
        cx.add_sounds("sounds")?;
        cx.add_music_folder("music")?;
        cx.add_prefabs("prefabs")?;
        let mut scripts = Scripts::new()?;
        scripts.load_folder(cx, "scripts")?;
        self.play = Some(Play { scripts });
        Ok(())
    }

    /// Loads the start scene. Development builds watch it as the game runs and apply its saves. A
    /// scene that doesn't load ends the run with its error.
    fn try_attach(&mut self, cx: &mut Context) -> Result<(), Error> {
        cx.load_start_scene()?;
        Ok(())
    }

    /// Hands the engine the ticker, which ticks apart from the frames from here on.
    fn ticks(&mut self) -> Option<Ticks> {
        self.play.take().map(Ticks::new)
    }

    fn update(&mut self, cx: &mut Context, _: Duration) {
        // Binds the actions again once their file is saved. What was held lets go.
        self.actions.look(cx, |_| {});
        // Adds the UI files saved to `ui/` since, in a development build.
        self.uis.draw(cx);
    }

    /// What `gg actions` lists, and `gg input` presses by name.
    fn actions(&self) -> Controls {
        self.actions.controls()
    }

    fn event(&mut self, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
        // The top UI first. The engine queues what a UI does as input, which scripts read
        // (`gg.ui.pressed`, `gg.ui.pressed_item`, `gg.ui.changed`).
        self.uis.event(cx, event);
        // Queued as input for the next tick, which reads it (`World::action_state`), as scripts do
        // (`gg.action`). Recordings and peers carry it.
        self.actions.event_shared(cx, event, |_| {});
        ControlFlow::Continue(())
    }
}

/// What the game runs at each tick, 64 a second at any frame rate, apart from its frames.
///
/// It gets only the world. What the frames do reaches it as the input they queue, which it reads
/// from the world (`World::action_state`).
struct Play {
    /// They run after the player moves, at each tick.
    scripts: Scripts,
}

impl Ticker for Play {
    fn tick(&mut self, world: &mut World, _: Tick) {
        // A tick a scene's `Rewind` plays back is the past's: nothing else runs.
        if step_rewind(world) {
            return;
        }
        // The steer as the input left it. The run's player is 0 outside a session.
        let heading = world.action_state(0, Act::Steer).value;
        for (player, at) in world.query_mut::<(&mut Player, &mut Transform)>() {
            player.heading = heading;
            let by = player.heading * player.speed * Tick::SECONDS;
            at.translation += by.extend(0.0).as_dvec3();
        }
        self.scripts.run(world);
        // After the scripts, so what they start moves in the tick it starts: tweens and clips,
        // then agents' paths, then bodies, which take in where animation and agents put them, then
        // the cameras that follow them. Each returns at once in a world without what it steps.
        step_animation(world);
        step_navigation(world);
        step_physics(world);
        step_cameras(world);
    }
}
"#;

/// The actions, as `Context::load_actions` reads them: the steer, which Rust's tick reads.
const ACTIONS: &str = r#"// What the keys, mouse and pads do. A development build binds this file again as it's saved.
//
// - Scripts read each action by its name (`gg.action`). Rust acts on `Steer`.
// - `gg actions` lists what each does, in the words of its `does`. Say what the value moves, in
//   what units, and name the fields that set them, so an agent plays without reading the code.
// - Each binding lists its sources: a button's one, an axis's negative then positive, and a pair of
//   axes' left, right, down and up. gg-engine's `ActionFile` says how to name them.
[
    (
        name: "Steer",
        kind: axis2,
        does: "Moves the player: [x, y], right and up; 1 is `Player.speed` units a second",
        bindings: [
            [key("KeyA"), key("KeyD"), key("KeyS"), key("KeyW")],
            [key("ArrowLeft"), key("ArrowRight"), key("ArrowDown"), key("ArrowUp")],
            [pad_stick(left, left), pad_stick(left, right), pad_stick(left, down), pad_stick(left, up)],
        ],
    ),
]
"#;

/// The HUD, which takes no code: what moves the player, by the action's name.
const HUD: &str = r#"// The HUD: how the player moves, by the keys or the pad, as last used.
//
// - The whole language is in gg-ui's root, `crates/gg-ui/src/lib.rs` in the engine. `gg ui check`
//   checks this file without running the game.
// - To show a number, declare it with `data { gold: 0 }`, show it with
//   `text "{gold}" { style: hud.value }`, and set it from a script: `gg.ui.set("hud", "gold", 12)`.
row {
    anchor: start end
    margin: $space.xl
    Prompt { action: "Steer"; label: "Move" }
}
"#;

/// The HUD's ID file, as the engine would give it one. An ID is a project's own, so every new
/// game's is the same.
const HUD_META: &str = "(\n    id: \"9d3c61f0a47be825\",\n)\n";

/// The start scene, in canonical text: a camera, and the player's square.
const SCENE: &str = r#"(
    entities: {
        "2f6c3a91d8e4b057": (
            Camera: (
                projection: Orthographic(
                    height: 10.0,
                    near: 0.1,
                    far: 100.0,
                ),
                primary: true,
            ),
            Name: ("Camera"),
            Transform: (
                translation: (0.0, 0.0, 10.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            ),
        ),
        "7b1e94c2a05d63f8": (
            Name: ("Player"),
            Player: (
                speed: 4.0,
                heading: (0.0, 0.0),
            ),
            Sprite: (
                color: (0.2, 0.6, 1.0, 1.0),
                texture: None,
                rect: [
                    (0.0, 0.0),
                    (1.0, 1.0),
                ],
                sampler: LinearClamp,
                lit: false,
                normal_map: None,
                surface_map: None,
                cutoff: None,
                snap: false,
            ),
            Transform: (
                translation: (0.0, 0.0, 0.0),
                rotation: (0.0, 0.0, 0.0, 1.0),
                scale: (1.0, 1.0, 1.0),
            ),
        ),
    },
)
"#;

/// Luau's settings for luau-lsp: scripts are checked strictly, so a misspelt field is an error.
const LUAURC: &str = r#"{
    "languageMode": "strict"
}
"#;

/// VS Code's settings for luau-lsp: standard Luau, typed by the game's definitions.
const VSCODE: &str = r#"{
    "luau-lsp.platform.type": "standard",
    "luau-lsp.sourcemap.enabled": false,
    "luau-lsp.types.definitionFiles": { "gg": "gg.d.luau" }
}
"#;

/// The AGENTS.md of a game outside the engine's workspace; `{engine}`, `{docs}` and `{install}`
/// come from [`Source`].
const AGENTS: &str = r#"# {name}

A game made with GGEngine. It is a workspace of its own, and it builds against
{engine}.

## Set up

A machine builds the game once `gg setup` has installed slangc, the shader compiler, and on macOS
the Vulkan SDK. Install `gg` first, as `gg` below says. Then:

```sh
gg setup
```

Add the line it prints, which sources its `env.sh` (or `env.ps1`), to your shell's profile, and
open a new shell. A build that panics naming `gg setup` means this step was skipped.

## What `gg new` made

- The start scene, `scenes/main.ron`, holds a camera and a square with the game's `Player`
  component.
- `actions.ron` binds the arrow keys, WASD and a pad's left stick to the action `Steer`.
- `src/main.rs` registers `Player`. Its layer, `Game`, hands its ticker, `Play`, to the engine,
  which ticks it apart from the frames. At each tick `Play` first plays a tick back if a scene's
  `Rewind` says to (`step_rewind`), and stops there. Otherwise it moves the square by `Steer` as the
  input left it (`World::action_state`), and runs the scripts. Then it steps animation, navigation,
  physics and cameras (`step_animation`, `step_navigation`, `step_physics`, `step_cameras`). So
  scripts' tweens and clips, `NavAgent`s, bodies and characters move, casts and contacts find what's
  there, and a `CameraFollow` follows its target. A world that holds bodies or agents that no layer
  steps warns `physics.unstepped` or `navigation.unstepped`, and a `CameraFollow` or `CameraShake`
  that no layer steps warns `camera.unstepped`.
- `project.ron`'s `identifier` names the folders of the player's saves, settings and mods, and the
  macOS app. It starts as a placeholder, `com.example.<NAME>`, which `gg ship` refuses. Make it the
  studio's own, such as `com.studio.<NAME>`, and keep it once the game has players: with another,
  they'd start over.
- The front end is the engine's, as `FrontEnd` in `src/main.rs` configures it: the title, the menus,
  the settings and the pause. `gg run` starts in the game, and `gg run -- --menu` as a player does.
  A script goes on to the next level behind its fade by `gg.open_level`, and starts this one again
  by `gg.restart_level`.
- `ui/hud.ui` is the HUD, which says what moves the player.
- `scripts/` holds the game's Luau scripts, `ui/` its UI files, `sounds/` its sounds, `music/` its
  music and `prefabs/` its prefabs. `gg new` makes only `ui/`. A missing folder holds nothing, so
  save the first file at its path, folder and all. It loads as it's saved, except music, which loads
  as the game starts again.
- The layer adds each UI file, sound and piece of music by its name within its folder, without the
  extension (`Context::add_uis`, `Context::add_sounds`, `Context::add_music_folder`). So scripts
  name `ui/hud.ui` as `"hud"` (`gg.ui.set("hud", ...)`), `sounds/coin.wav` as `"coin"`
  (`gg.play_sound("coin")`) and `music/theme.ogg` as `"theme"` (`gg.play_music("theme")`). The
  layer draws the UIs and passes them input, so their buttons and widgets work (`UiFolder`). A
  shown UI's buttons take keys the actions bind as well: the arrows move its focus, and Enter,
  Space and a pad's South press the focused button. A hidden button takes nothing.
- A sound may be a sound file, `sounds/<name>.sound`: tones, noise and recordings as text, which
  the engine renders as it loads (gg-engine's `audio/synth.rs` describes them). Check one with
  `gg spectrogram`, and against a recording with `--against`. `gg fit-sound` writes one near a
  recording, to start from, and `gg refine-sound` moves a sound file's numbers nearer one.
- The layer adds each prefab in `prefabs/` (`Context::add_prefabs`). Scripts spawn
  `prefabs/<name>.prefab` by that path, which `gg.spawn`'s `prefab` option names.
- `gg actions` lists the game's actions with what each does, in the words of `actions.ron`'s
  `does`. Keep those words true as controls change.
- Scripts read the actions by name, such as `gg.action.axis2("Steer")`, because the layer feeds
  them through `Actions::event_shared`.

## What to read

The engine's rules hold here as in its own games. Read these in {docs}:

| File | What it holds |
|---|---|
| `AGENTS.md` | How to work with the engine |
| `ARCHITECTURE.md` | Its design, and what keeps a simulation the same on every platform |
| `crates/gg-engine/src/lib.rs`, gg-engine's root | What games use |
| `docs/LUAU.md` | What scripts can use |
| `crates/gg-ui/src/lib.rs`, gg-ui's root | The language of UI files and themes |

The engine's games, in its `games/`, show how:

- `topdown` is a 2D game in one file. It binds actions, spawns and removes entities, and draws a
  HUD from a UI file. It also draws random numbers from the world, adds a debug overlay of its own,
  and tests seeded ticks.
- `tps` is a 3D game in one file. It walks a capsule by a character controller, steps physics at
  each tick (`step_physics`), follows the capsule with a camera and lights its world.
- `fps` is 3D too.
- `cards` is a game of UI, with a theme of its own.
- `showcase` shows each feature, with a scene each in `showcase/scenes` and their code in its
  `src`: navigation, sounds and music, particles, prefabs, tweens and models' clips.

Scenes name the engine's shapes as models, such as `ModelRoot("gg:cube")`, and code spawns a model
by `Model::spawn`.

## Scripts, UI files and prefabs

- A script added to `scripts/` loads as it's saved, and scripts reload as they're saved. A script
  declares a component, so it acts once an entity has that component.
- UI files and sounds load and reload as they're saved too, once added to `ui/` or `sounds/`.
- The same holds for a prefab, in any run after the one that saved it, even a prefab a script
  spawns by path.
- Scripts share numbers and functions through modules: a file in `scripts/` that returns a table
  and declares no component, which a script loads by `require("./tuning")`. Saving a module
  reloads the scripts that require it.
- A script's component can ride on a Rust one (`gg.declare`'s `on`).
- A new action, key or button is an edit to `actions.ron`, which binds again as it's saved.
  Scripts read actions by name (`gg.action`). Rust reads only `Steer`, by its name.
- A script plays music and sets a bus's volume (`gg.play_music`, `gg.set_volume`), keeps the
  player's progress (`gg.save`, `gg.load`) and ends the game (`gg.quit`).
- An editor with luau-lsp types the scripts by `gg.d.luau`, which `gg run` writes as the game
  starts. `.luaurc` makes them strict, so a misspelt field is an error, and
  `.vscode/settings.json` sets VS Code up. `docs/LUAU.md`'s Editors says more.

## UI files

A UI file says what shows, how it looks and how it moves. Code sets its data, by name, and hears
what the player did.

```text
data {
    gold: 0
    cards: [ { key: 7, title: "Strike" } ]
}
column {
    anchor: start end
    margin: $space.xl
    text "{gold}" { style: hud.value }
    for card in cards { button card "{card.title}" }
}
```

- `data` declares each name the file reads, with a default, which shows until code sets another.
  Braces read data, `$` reads the theme, and a bare word is a literal.
- A script sets data with `gg.ui.set("hud", "gold", 12)`, and a list whole with `gg.ui.list`. Rust
  has `GameUi::set` and `GameUi::list`.
- A button is heard by its name (`gg.ui.pressed`), and one in a `for` by its item's key
  (`gg.ui.pressed_item`). A widget's new value is `gg.ui.changed`'s.
- A widget also writes the data it shows. What the player gives `slider volume { value: {volume} }`
  shows wherever the file reads `{volume}`, with no code between.
- Styles hold looks, states such as `focus`, motion and sounds. The engine's library has styles and
  components to start from, such as `menu.item`, `hud.value` and `Menu`, and every file sees them.
- A theme, a `.theme` file, gives the whole game other colors, type, motion and sounds. Name it in
  `project.ron`, after `start`: `theme: Some("ui/night.theme"),`.
- Text draws Latin, Greek, Cyrillic, Arabic and Hebrew, right to left where it runs so. For
  Chinese, Japanese or Korean, name a font of them in `project.ron`, after the theme:
  `fallback_fonts: ["fonts/NotoSansJP-Regular.otf"],`.
- `gg ui check` checks every UI file and theme without running the game, and says what to write
  instead. Run it after an edit.

gg-ui's root has the rest: every kind, property and style.

## Working on the running game

Run the game under `gg run`, in the background. It serves the tool API and applies each edit as
it's saved. Four skills in `.claude/skills`, copies of the engine's, say how to work on it. Claude
Code loads one as its task needs it, and so does Pi once it trusts the project. Another agent reads
its `SKILL.md` before that task.

| Skill | Read it before |
|---|---|
| `gg-live` | Running the game, editing it as it runs, or calling `gg` or the gg MCP tools on it |
| `gg-debug` | Reading logs, measuring frames and memory, overlays, captures and view modes, replays |
| `gg-sound` | Making or checking sounds and music, which an agent can't hear |
| `gg-art` | Making models, sprites and sheets with `gg art`: headless Blenders and Craft apps |

Two subagents in `.claude/agents` look so that images never fill the main context, and answer in
words: `gg-looker` captures the running game and reads its pixels without editing it, and
`gg-artist` makes and checks art with `gg art`.

## `gg`

`gg`, the engine's command-line tool, runs here as in the engine's workspace:

- `gg run` runs the game supervised, reloading it as it's edited.
- `gg check` runs it headless.
- `gg ship` lays it out as it ships, in `target/ship`. It needs cargo-about 0.9.2 installed, and
  the game's manifest must name the game's license, which the game's notices list.
- `gg help` says the rest.

The engine's docs write `cargo gg`, which is `gg`'s alias in the engine's workspace. Here, run
`gg`. Install it from the engine the game builds against:

```sh
{install}
```

Install it again when the game moves to another revision of the engine. `gg` warns (`gg.protocol`)
when it reaches a game whose engine speaks another revision of the tool API than its own.

## Gates

A change is done when these pass:

```sh
cargo fmt --all --check
cargo clippy --all-targets -- -D warnings
cargo clippy --no-default-features --all-targets -- -D warnings
cargo test
```

## Files kept the same as the engine's

These files are copies of the engine's, and `Cargo.lock` started as the engine's:

| File | What it sets |
|---|---|
| `.cargo/config.toml`, without the engine's `cargo gg` alias | The settings the engine's games build with, Luau's C++ flags among them |
| `clippy.toml` | The banned float methods, whose bits differ by platform |
| `rust-toolchain.toml` | The engine's Rust release |
| `about.toml` | The licenses a shipped game's notices accept |
| `.gitattributes` | LF line endings, because the digest a session names a build by reads files' bytes |

Keep them as the engine's are, and copy them again when the game moves to another revision of the
engine. `gg check` warns (`gg.settings`) where `clippy.toml` lacks a method the engine's bans, or
`rust-toolchain.toml` pins another release.
"#;

/// The engine's files copied into games outside the engine's workspace, as `gg` was built with
/// them.
const ENGINE_CONFIG: &str = include_str!("../../../.cargo/config.toml");
const ENGINE_CLIPPY: &str = include_str!("../../../clippy.toml");
const ENGINE_TOOLCHAIN: &str = include_str!("../../../rust-toolchain.toml");
const ENGINE_ABOUT: &str = include_str!("../../../about.toml");
const ENGINE_ATTRIBUTES: &str = include_str!("../../../.gitattributes");
const ENGINE_IGNORE: &str = include_str!("../../../.gitignore");
const ENGINE_CLAUDE: &str = include_str!("../../../CLAUDE.md");
const ENGINE_LOCK: &str = include_str!("../../../Cargo.lock");
const ENGINE_PI_SETTINGS: &str = include_str!("../../../.pi/settings.json");
/// Pi's `gg mcp`, which runs the workspace's own `gg`; a game's runs the installed one.
const ENGINE_PI_MCP: &str = include_str!("../../../.pi/mcp.json");
/// The engine's skills and subagents, which a game outside its workspace gets copies of.
const ENGINE_SKILLS: [(&str, &str); 6] = [
    (
        ".claude/skills/gg-live/SKILL.md",
        include_str!("../../../.claude/skills/gg-live/SKILL.md"),
    ),
    (
        ".claude/skills/gg-debug/SKILL.md",
        include_str!("../../../.claude/skills/gg-debug/SKILL.md"),
    ),
    (
        ".claude/skills/gg-sound/SKILL.md",
        include_str!("../../../.claude/skills/gg-sound/SKILL.md"),
    ),
    (
        ".claude/skills/gg-art/SKILL.md",
        include_str!("../../../.claude/skills/gg-art/SKILL.md"),
    ),
    (
        ".claude/agents/gg-looker.md",
        include_str!("../../../.claude/agents/gg-looker.md"),
    ),
    (
        ".claude/agents/gg-artist.md",
        include_str!("../../../.claude/agents/gg-artist.md"),
    ),
];

/// The `.mcp.json` of a game outside the engine's workspace: the installed `gg mcp`.
const MCP: &str = r#"{
  "mcpServers": {
    "gg": {
      "command": "gg",
      "args": ["mcp"]
    }
  }
}
"#;

/// The project of new game `name`.
pub(crate) fn project(name: &str) -> Project {
    Project {
        game: name.to_owned(),
        identifier: Some(format!(
            "{}{}",
            Project::PLACEHOLDER,
            name.replace('_', "-")
        )),
        assets: ".".to_owned(),
        scenes: vec!["scenes".to_owned()],
        start: "scenes/main.ron".to_owned(),
        theme: None,
        fallback_fonts: Vec::new(),
        relay: None,
        icon: None,
        textures: Vec::new(),
    }
}

/// The engine `--engine` names.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Engine {
    /// A checkout's directory, relative to the working directory or absolute.
    Path(PathBuf),
    /// A git repository at a revision.
    Git { url: String, rev: String },
}

impl Engine {
    /// Parses `--engine`: `<URL>#<REVISION>` if it has `://` (`https://`, `ssh://`, `file://`),
    /// else a checkout's directory.
    ///
    /// Fails for nothing given or a URL without a revision.
    pub(crate) fn parse(given: &str) -> Result<Self, String> {
        if !given.contains("://") {
            if given.is_empty() {
                return Err(
                    "`--engine` takes an engine checkout's directory, or `<GIT URL>#<REVISION>`"
                        .to_owned(),
                );
            }
            return Ok(Self::Path(PathBuf::from(given)));
        }
        match given.rsplit_once('#') {
            Some((url, rev)) if !url.is_empty() && !rev.is_empty() => Ok(Self::Git {
                url: url.to_owned(),
                rev: rev.to_owned(),
            }),
            _ => Err(format!(
                "a git engine is `<URL>#<REVISION>`, pinned to a revision, not `{given}`"
            )),
        }
    }

    /// What a game below `here` writes about the engine.
    ///
    /// Fails like [`checkout`] does.
    fn source(&self, here: &Path) -> Result<Source, Failure> {
        match self {
            Self::Path(given) => checkout(given, here),
            Self::Git { url, rev } => {
                let git = format!(
                    "{{ git = {}, rev = {} }}",
                    toml_string(url),
                    toml_string(rev)
                );
                Ok(Source {
                    dependencies: format!("gg-engine = {git}\ngg-api = {git}"),
                    patch: format!("luau0-src = {git}"),
                    engine: format!("the engine's repository, `{url}`, at revision `{rev}`"),
                    docs: format!(
                        "the engine's repository at revision `{rev}`. Cargo keeps a copy of it \
                         once the game builds: `cargo metadata --format-version 1` names \
                         gg-engine's `manifest_path` there, at `crates/gg-engine/Cargo.toml` \
                         below the engine's root"
                    ),
                    install: format!("cargo install --locked --git \"{url}\" --rev \"{rev}\" gg"),
                })
            }
        }
    }
}

/// The checkout at `given`, by its path from the game's directory.
///
/// `given` is relative to `here`, or absolute. An absolute `given` stays as it is.
///
/// Fails with `gg.new` if `given` lacks gg-engine or gg-api, or its path isn't Unicode.
fn checkout(given: &Path, here: &Path) -> Result<Source, Failure> {
    let failed = |message: String| Failure::new(codes::GG_NEW, message);
    for member in ["gg-engine", "gg-api"] {
        let manifest = here.join(given).join("crates").join(member);
        if !manifest.join("Cargo.toml").is_file() {
            return Err(failed(format!(
                "{} holds no engine checkout, without `crates/{member}/Cargo.toml`; a git engine \
                 is a URL, as `ssh://git@host/owner/repo.git#<REVISION>`",
                here.join(given).display()
            )));
        }
    }
    let relative = given.components().all(|part| {
        matches!(
            part,
            Component::Normal(_) | Component::CurDir | Component::ParentDir
        )
    });
    let at: PathBuf = if relative {
        let parts = given.components().filter(|&part| part != Component::CurDir);
        Path::new("..").components().chain(parts).collect()
    } else {
        let absolute = std::path::absolute(given)
            .map_err(|error| failed(format!("can't tell where {} is: {error}", given.display())))?;
        absolute.components().collect()
    };
    let at =
        (at.to_str()).ok_or_else(|| failed(format!("{} isn't valid Unicode", at.display())))?;
    // Uses `/` on Windows too, because cargo takes it and it reads better.
    let at = if cfg!(windows) {
        at.replace('\\', "/")
    } else {
        at.to_owned()
    };
    let path = |member: &str| toml_string(&format!("{at}/crates/{member}"));
    Ok(Source {
        dependencies: format!(
            "gg-engine = {{ path = {} }}\ngg-api = {{ path = {} }}",
            path("gg-engine"),
            path("gg-api")
        ),
        patch: format!(
            "luau0-src = {{ path = {} }}",
            path("gg-engine/vendor/luau0-src")
        ),
        engine: format!("the engine's checkout at `{at}`"),
        docs: format!("the engine's checkout, `{at}`"),
        install: format!("cargo install --locked --path \"{at}/tools/gg\""),
    })
}

struct Source {
    /// `[workspace.dependencies]` lines for gg-engine and gg-api.
    dependencies: String,
    /// The `[patch.crates-io]` line for luau0-src: the engine's patch of Luau, in gg-engine's
    /// `vendor/`.
    patch: String,
    /// Where AGENTS.md says the engine is.
    engine: String,
    /// Where AGENTS.md says the engine's docs are, ending its sentence.
    docs: String,
    /// AGENTS.md's command to install gg.
    install: String,
}

/// Writes new game `name`.
///
/// Prints a JSON line of the game's directory, its files and `next`, the command that runs it.
///
/// The engine's workspace is cargo's workspace from the working directory, if it has gg-engine. In
/// the engine's workspace, the game is a member in `games` and takes no `engine`. Elsewhere the
/// game is a workspace in the working directory, building against `engine`.
///
/// Fails with `gg.new` for:
/// - `engine` given in the engine's workspace, or missing outside it;
/// - `name` a package of the engine's workspace or lock, in which case nothing is written;
/// - a game that doesn't join the workspace, in which case its files are kept;
/// - the failures of [`write_files`] and [`checkout`].
///
/// Fails with `gg.cargo` if cargo can't describe a workspace there.
pub(crate) fn new(name: &str, engine: Option<&Engine>) -> Result<(), Failure> {
    let failed = |message: String| Failure::new(codes::GG_NEW, message);
    if locked(name) {
        return Err(failed(format!(
            "the engine's lock has a package `{name}`, which cargo couldn't tell from the game's, \
             as `--package {name}`, with which gg builds a game, would name both"
        )));
    }
    let here = std::env::current_dir()
        .map_err(|error| failed(format!("can't tell which directory gg runs in: {error}")))?;
    // With no manifest up to the root, cargo finds no workspace and errors.
    let manifest = here.ancestors().any(|dir| dir.join("Cargo.toml").is_file());
    let workspace = manifest.then(|| build::metadata(false, None)).transpose()?;
    let in_engine = workspace.filter(|metadata| has(metadata, "gg-engine"));
    let (dir, files) = match (in_engine, engine) {
        (Some(metadata), None) => {
            if has(&metadata, name) {
                return Err(failed(format!(
                    "the workspace has a package `{name}` already"
                )));
            }
            let root = metadata["workspace_root"].as_str().ok_or_else(|| {
                Failure::new(codes::GG_CARGO, "`cargo metadata` named no workspace root")
            })?;
            let dir = Path::new(root).join("games").join(name);
            let files = write_files(&dir, &files(name))?;
            join(&Path::new(root).join("Cargo.toml"), name)?;
            if !has(&build::metadata(false, None)?, name) {
                return Err(failed(format!(
                    "{} doesn't join the workspace, whose members leave out `games/{name}`; its \
                     files are kept",
                    dir.display()
                )));
            }
            (dir, files)
        }
        (Some(_), Some(_)) => {
            return Err(failed(
                "in the engine's workspace, a new game is a member, in `games`, building against \
                 the workspace's engine: `--engine` is for a game of its own outside it"
                    .to_owned(),
            ));
        }
        (None, Some(engine)) => {
            let source = engine.source(&here)?;
            let dir = here.join(name);
            let files = write_files(&dir, &files_outside(name, &source))?;
            (dir, files)
        }
        (None, None) => {
            return Err(failed(
                "outside the engine's workspace, a new game is a workspace of its own, which takes \
                 the engine it builds against: `--engine <PATH>`, an engine checkout's directory, \
                 or `--engine <GIT URL>#<REVISION>`"
                    .to_owned(),
            ));
        }
    };
    // Outside the engine's workspace, `next` runs from where gg ran, because the game is below it.
    let next = match engine {
        None => format!("cargo gg run {name}"),
        Some(_) => format!("gg run --project {name}"),
    };
    crate::print(&json!({"new": name, "dir": dir, "files": files, "next": next}).to_string());
    Ok(())
}

/// Adds `games/<name>` to the members of the workspace whose root manifest is `manifest`
/// ([`joined`]).
///
/// Fails with `gg.new` if the manifest doesn't read, parse or write.
fn join(manifest: &Path, name: &str) -> Result<(), Failure> {
    let failed = |what: String| Failure::new(codes::GG_NEW, what);
    let text = fs::read_to_string(manifest)
        .map_err(|error| failed(format!("can't read {}: {error}", manifest.display())))?;
    let Some(joined) = joined(&text, name) else {
        let message = format!("{} has no `[workspace]` with `members`", manifest.display());
        return Err(failed(message));
    };
    if joined != text {
        fs::write(manifest, joined)
            .map_err(|error| failed(format!("can't write {}: {error}", manifest.display())))?;
    }
    Ok(())
}

/// The root manifest `text` with `games/<name>` last among its workspace's members, its layout
/// kept. `text` as it is if a member names the game already. `None` if `text` doesn't parse or
/// has no `workspace.members` array.
///
/// The members name each game rather than `games/*`. A game removed with git leaves its directory
/// behind, as its ignored `gg.d.luau` keeps it, and cargo fails every command on a member that
/// has no manifest.
fn joined(text: &str, name: &str) -> Option<String> {
    let mut manifest: toml_edit::DocumentMut = text.parse().ok()?;
    let members = manifest.get_mut("workspace")?.get_mut("members")?;
    let members = members.as_array_mut()?;
    let member = format!("games/{name}");
    if members
        .iter()
        .any(|given| given.as_str() == Some(member.as_str()))
    {
        return Some(text.to_owned());
    }
    // A member on a line of its own puts the game on one too.
    let prefix = (members.iter().last())
        .and_then(|last| last.decor().prefix())
        .and_then(|prefix| prefix.as_str())
        .filter(|prefix| prefix.contains('\n'))
        .map_or(" ".to_owned(), str::to_owned);
    members.push_formatted(toml_edit::Value::from(member).decorated(prefix, ""));
    Some(manifest.to_string())
}

fn has(metadata: &Value, name: &str) -> bool {
    let packages = metadata["packages"].as_array();
    packages.is_some_and(|packages| packages.iter().any(|package| package["name"] == name))
}

/// Whether the engine's `Cargo.lock` has package `name`, its own or a dependency's.
fn locked(name: &str) -> bool {
    let names = ENGINE_LOCK
        .lines()
        .filter_map(|line| line.strip_prefix("name = \""));
    names
        .filter_map(|rest| rest.strip_suffix('"'))
        .any(|locked| locked == name)
}

/// New game `name`'s files in the engine's workspace, by `/`-separated path from its directory.
///
/// The manifest takes the workspace's license, so `gg ship` can list it in the game's notices.
fn files(name: &str) -> Vec<(&'static str, String)> {
    vec![
        ("Cargo.toml", manifest(name, "license.workspace = true\n")),
        ("build.rs", BUILD.to_owned()),
        (Project::FILE, project(name).text()),
        ("actions.ron", ACTIONS.to_owned()),
        ("scenes/main.ron", SCENE.to_owned()),
        ("ui/hud.ui", HUD.to_owned()),
        ("ui/hud.ui.meta", HUD_META.to_owned()),
        ("src/main.rs", MAIN.replace("{name}", name)),
        (crate::luau::FILE, gg_api::luau::DEFINITIONS.to_owned()),
        (".luaurc", LUAURC.to_owned()),
        (".vscode/settings.json", VSCODE.to_owned()),
    ]
}

/// New game `name`'s files outside the engine's workspace.
///
/// They are [`files`] with a workspace before the manifest, plus copies of the engine's:
/// - settings, with the config lacking the `cargo gg` alias, which works only in the engine's
///   workspace;
/// - `Cargo.lock`, so the crates resolve as the engine's tests ran them;
/// - `.gitignore` and CLAUDE.md, which imports the game's AGENTS.md;
/// - the skills in `.claude/skills` and the subagents in `.claude/agents`.
///
/// Its manifest names no license, because the game's is its own to choose; `gg ship` asks for one.
/// It also has `.mcp.json`, which registers the installed `gg mcp`, and `.pi`, which gives Pi the
/// same tools and the skills.
fn files_outside(name: &str, source: &Source) -> Vec<(&'static str, String)> {
    let workspace =
        (WORKSPACE.replace("{engine}", &source.dependencies)).replace("{patch}", &source.patch);
    let mut files: Vec<(&str, String)> = (files(name).into_iter())
        .map(|(file, text)| match file {
            "Cargo.toml" => (file, workspace.clone() + &manifest(name, "")),
            _ => (file, text),
        })
        .collect();
    let agents = (AGENTS.replace("{name}", name))
        .replace("{engine}", &source.engine)
        .replace("{docs}", &source.docs)
        .replace("{install}", &source.install);
    files.extend([
        (".cargo/config.toml", config().to_owned()),
        ("clippy.toml", ENGINE_CLIPPY.to_owned()),
        ("rust-toolchain.toml", ENGINE_TOOLCHAIN.to_owned()),
        ("about.toml", ENGINE_ABOUT.to_owned()),
        (".gitattributes", ENGINE_ATTRIBUTES.to_owned()),
        ("Cargo.lock", ENGINE_LOCK.to_owned()),
        (".gitignore", ENGINE_IGNORE.to_owned()),
        ("AGENTS.md", agents),
        ("CLAUDE.md", ENGINE_CLAUDE.to_owned()),
        (".mcp.json", MCP.to_owned()),
        (
            ".pi/mcp.json",
            ENGINE_PI_MCP.replace("target/debug/gg", "gg"),
        ),
        (".pi/settings.json", ENGINE_PI_SETTINGS.to_owned()),
    ]);
    files.extend(ENGINE_SKILLS.map(|(file, text)| (file, text.to_owned())));
    files
}

/// Game `name`'s manifest, with `license`, a line or nothing.
fn manifest(name: &str, license: &str) -> String {
    MANIFEST
        .replace("{name}", name)
        .replace("{license}", license)
}

/// The engine's config without its first paragraph, the `cargo gg` alias.
fn config() -> &'static str {
    let (_alias, rest) = (ENGINE_CONFIG.split_once("\n\n"))
        .expect("the engine's config has more after its alias, as gg's tests check");
    rest
}

/// `text` as a TOML basic string.
pub(crate) fn toml_string(text: &str) -> String {
    let mut quoted = String::from('"');
    for c in text.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            c if c.is_control() => {
                write!(quoted, "\\u{:04X}", u32::from(c)).expect("a string takes any text");
            }
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

/// Writes `files` in `dir` and returns their paths.
///
/// Each file is named by its `/`-separated path from `dir`.
///
/// Fails with `gg.new` if `dir` is there, and then writes nothing. Also fails with `gg.new` if a
/// file can't be written, and then keeps the files already written.
fn write_files(dir: &Path, files: &[(&str, String)]) -> Result<Vec<PathBuf>, Failure> {
    let failed = |message: String| Failure::new(codes::GG_NEW, message);
    if dir.exists() {
        return Err(failed(format!("{} is there already", dir.display())));
    }
    let mut written = Vec::new();
    for (file, text) in files {
        let path = file
            .split('/')
            .fold(dir.to_owned(), |path, part| path.join(part));
        let wrote = fs::create_dir_all(path.parent().unwrap_or(dir))
            .and_then(|()| File::create_new(&path))
            .and_then(|mut created| created.write_all(text.as_bytes()));
        wrote.map_err(|error| failed(format!("can't write {}: {error}", path.display())))?;
        written.push(path);
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agents_md::root;

    /// A new game joins the workspace's members by name, on a line of its own where they each
    /// have one. A game named already, or a manifest without members, is left alone.
    #[test]
    fn a_new_game_joins_the_members_by_name() {
        let lines =
            "[workspace]\n# Each game.\nmembers = [\n    \"crates/*\",\n    \"games/cards\",\n]\n";
        assert_eq!(
            joined(lines, "probe").as_deref(),
            Some(
                "[workspace]\n# Each game.\nmembers = [\n    \"crates/*\",\n    \"games/cards\",\n    \
                 \"games/probe\",\n]\n"
            )
        );
        let one = "[workspace]\nmembers = [\"crates/*\"]\n";
        assert_eq!(
            joined(one, "probe").as_deref(),
            Some("[workspace]\nmembers = [\"crates/*\", \"games/probe\"]\n")
        );
        assert_eq!(joined(lines, "cards").as_deref(), Some(lines));
        assert_eq!(joined("[package]\nname = \"x\"\n", "probe"), None);
        // The engine's own lists each game by name, and no glob of `games`.
        let engine = include_str!("../../../Cargo.toml");
        let manifest: toml_edit::DocumentMut = engine.parse().expect("the engine's manifest");
        let members = manifest["workspace"]["members"]
            .as_array()
            .expect("members");
        let games: Vec<&str> = (members.iter().filter_map(toml_edit::Value::as_str))
            .filter(|member| member.starts_with("games/"))
            .collect();
        assert!(!games.is_empty() && !games.iter().any(|game| game.contains('*')));
    }

    fn table<'a>(text: &'a str, header: &str) -> Vec<&'a str> {
        let lines = text.lines().skip_while(|&line| line != header).skip(1);
        let lines = lines.take_while(|line| !line.starts_with('['));
        let keys = lines.filter(|line| !line.is_empty() && !line.starts_with('#'));
        keys.collect()
    }

    #[test]
    fn a_new_game_is_its_manifest_its_project_its_main_and_its_start_scene() {
        let games = std::env::temp_dir().join(format!("gg-new-{}", std::process::id()));
        let _ = fs::remove_dir_all(&games);
        let dir = games.join("probe");
        let files = write_files(&dir, &files("probe")).expect("written");
        let read = |file: &str| fs::read_to_string(dir.join(file)).expect("written");
        let (manifest, build, scene, main) = (
            read("Cargo.toml"),
            read("build.rs"),
            read("scenes/main.ron"),
            read("src/main.rs"),
        );
        let project = Project::read(&dir);
        let editor = [crate::luau::FILE, ".luaurc", ".vscode/settings.json"].map(read);
        // A directory that's there gets nothing.
        let there = games.join("there");
        fs::create_dir_all(&there).expect("a directory");
        let refused = write_files(&there, &super::files("there"))
            .err()
            .map(|failure| failure.code);
        let empty = fs::read_dir(&there).expect("there").next().is_none();
        let _ = fs::remove_dir_all(&games);
        assert_eq!(files.len(), 11);
        assert_eq!(project, Ok(super::project("probe")));
        // An editor's luau-lsp types the scripts by the engine's definitions until `gg run`
        // writes the game's.
        assert_eq!(editor[0], gg_api::luau::DEFINITIONS);
        assert!(editor[1].contains("\"strict\""), "{}", editor[1]);
        assert!(editor[2].contains("\"gg\": \"gg.d.luau\""), "{}", editor[2]);
        assert!(manifest.contains("name = \"gg-probe\""), "{manifest}");
        // The workspace's license, which `gg ship`'s notices need.
        assert!(
            manifest.contains("\nlicense.workspace = true\n"),
            "{manifest}"
        );
        // Sessions name the build by its source, which the build script digests.
        assert!(
            manifest.contains("[build-dependencies]\n# Digests") && build.contains("emit()"),
            "{manifest}{build}"
        );
        assert_eq!(scene, SCENE);
        // A project's game named by its source, which a restart in place builds again.
        assert!(
            main.contains("gg_engine::game!(\"probe\").hot(app)"),
            "{main}"
        );
        // Its saves and mods are its own, by an identifier, whatever another game's name.
        let identifier = super::project("probe").identifier;
        assert_eq!(identifier.as_deref(), Some("com.example.probe"));
        assert_eq!(super::project("_my_game").check(), Ok(()));
        // Bodies, characters, agents and camera rigs that scenes, scripts or `gg add` give it move.
        for step in [
            "step_animation(world);",
            "step_navigation(world);",
            "step_physics(world);",
            "step_cameras(world);",
        ] {
            assert!(main.contains(step), "{step}");
        }
        // Scripts name what the folders hold, from the game's directory wherever it runs.
        for added in [
            "cx.add_uis(\"ui\")?",
            "cx.add_sounds(\"sounds\")?",
            "cx.add_prefabs(\"prefabs\")?",
            "cx.add_music_folder(\"music\")?",
            "scripts.load_folder(cx, \"scripts\")?",
        ] {
            assert!(main.contains(added), "{added}");
        }
        // Only `game!` names the game's directory, and paths are from it.
        assert!(!main.contains("CARGO_MANIFEST_DIR"), "{main}");
        // A start scene that fails to load ends the run with its error, not a panic.
        assert!(
            main.contains("cx.load_start_scene()?") && !main.contains("panic!"),
            "{main}"
        );
        assert_eq!(refused.as_deref(), Some(codes::GG_NEW.as_str()));
        assert!(empty);
    }

    /// A new game's HUD is in the UI language, with a prompt for the action it binds, and has an ID
    /// file. So is the example its AGENTS.md gives.
    #[test]
    fn a_new_games_ui_reads() {
        struct NoFiles;
        impl gg_ui::Source for NoFiles {
            fn read(&mut self, path: &str) -> Result<String, String> {
                Err(format!("a new game has no {path}"))
            }
        }
        let example = AGENTS.split("```text\n").nth(1).expect("an example");
        let example = example.split("```").next().expect("its end");
        for text in [HUD, example] {
            let read = gg_ui::Library::new().load("ui/hud.ui", text, &mut NoFiles);
            assert!(read.is_ok(), "{read:?}");
        }
        assert!(HUD.contains("action: \"Steer\"") && ACTIONS.contains("name: \"Steer\""));
        assert!(gg_api::asset::Meta::parse(HUD_META).is_ok());
    }

    /// A game outside the engine's workspace is a workspace of its own. It names the engine by path
    /// and has copies of the engine's files.
    #[test]
    fn a_game_outside_is_a_workspace_of_its_own_with_the_engines_settings() {
        let here = std::env::temp_dir().join(format!("gg-new-outside-{}", std::process::id()));
        let _ = fs::remove_dir_all(&here);
        for member in ["gg-engine", "gg-api"] {
            let crate_dir = here.join("engine").join("crates").join(member);
            fs::create_dir_all(&crate_dir).expect("a directory");
            fs::write(crate_dir.join("Cargo.toml"), "").expect("written");
        }
        let source = Engine::Path(PathBuf::from("./engine/")).source(&here);
        let dir = here.join("probe");
        let written = source.map(|source| write_files(&dir, &files_outside("probe", &source)));
        let read = |file: &str| fs::read_to_string(dir.join(file)).expect("written");
        let files = [
            "Cargo.toml",
            ".cargo/config.toml",
            "clippy.toml",
            "rust-toolchain.toml",
            "about.toml",
            ".gitattributes",
            "Cargo.lock",
            ".gitignore",
            "AGENTS.md",
            "CLAUDE.md",
            ".mcp.json",
            ".pi/mcp.json",
            ".pi/settings.json",
        ];
        let [
            manifest,
            config,
            clippy,
            toolchain,
            about,
            attributes,
            lock,
            ignore,
            agents,
            claude,
            mcp,
            pi_mcp,
            pi_settings,
        ] = files.map(read);
        let skills = ENGINE_SKILLS.map(|(file, _)| read(file));
        let project = Project::read(&dir);
        let _ = fs::remove_dir_all(&here);
        let engine = |file: &str| fs::read_to_string(root().join(file)).expect("the engine's");
        assert_eq!(written.expect("an engine").expect("written").len(), 29);
        assert_eq!(project, Ok(super::project("probe")));
        assert!(manifest.starts_with(WORKSPACE.split("{engine}").next().expect("a head")));
        // The game's license is its own to name.
        assert!(manifest.ends_with(&super::manifest("probe", "")));
        assert!(!manifest.contains("license"), "{manifest}");
        assert!(
            manifest.contains(concat!(
                "gg-engine = { path = \"../engine/crates/gg-engine\" }\n",
                "gg-api = { path = \"../engine/crates/gg-api\" }\n"
            )),
            "{manifest}"
        );
        // Luau as the engine patches it, which only the root manifest can name.
        assert!(
            manifest.contains(concat!(
                "[patch.crates-io]\n",
                "luau0-src = { path = \"../engine/crates/gg-engine/vendor/luau0-src\" }\n"
            )),
            "{manifest}"
        );
        // The engine's lints, which members take with `workspace = true`.
        for header in ["[workspace.lints.rust]", "[workspace.lints.clippy]"] {
            let engines = engine("Cargo.toml");
            assert_eq!(
                table(&manifest, header),
                table(&engines, header),
                "{header}"
            );
            assert!(!table(&manifest, header).is_empty(), "{header}");
        }
        // The engine's config except its alias, which works only in the engine's workspace.
        let engines = engine(".cargo/config.toml");
        let alias = engines.strip_suffix(&config).expect("the config's end");
        assert!(alias.starts_with("[alias]\n"), "{alias}");
        assert!(alias.contains("--package gg"), "{alias}");
        assert!(!config.contains("[alias]"), "{config}");
        assert!(config.contains("[env]\nLUAU_CXXFLAGS"), "{config}");
        assert!(config.contains("[profile.shipping]"), "{config}");
        for (copy, file) in [
            (&clippy, "clippy.toml"),
            (&toolchain, "rust-toolchain.toml"),
            (&about, "about.toml"),
            (&attributes, ".gitattributes"),
            (&lock, "Cargo.lock"),
            (&ignore, ".gitignore"),
            (&claude, "CLAUDE.md"),
        ] {
            assert_eq!(copy, &engine(file), "{file}");
        }
        assert!(claude.contains("@AGENTS.md"), "{claude}");
        // The banned methods' reasons name the path a game reaches.
        assert!(!clippy.contains("use gg_core::"), "{clippy}");
        assert!(
            clippy.contains("use gg_engine::math::libm::sinf"),
            "{clippy}"
        );
        let mcp: Value = serde_json::from_str(&mcp).expect("JSON");
        assert_eq!(
            mcp["mcpServers"]["gg"],
            json!({"command": "gg", "args": ["mcp"]})
        );
        // Pi runs the installed `gg` too, and finds the skills beside its settings' folder.
        let pi_mcp: Value = serde_json::from_str(&pi_mcp).expect("JSON");
        let pi_gg = &pi_mcp["mcpServers"]["gg"];
        assert_eq!(pi_gg["command"], "gg");
        assert_eq!(pi_gg["args"], json!(["mcp"]));
        let pi_settings: Value = serde_json::from_str(&pi_settings).expect("JSON");
        assert_eq!(pi_settings["skills"], json!(["../.claude/skills"]));
        assert!(agents.starts_with("# probe\n"), "{agents}");
        // The engine's skills and subagents, which the game's AGENTS.md names.
        for ((file, text), copy) in ENGINE_SKILLS.into_iter().zip(skills) {
            assert_eq!(copy, engine(file), "{file}");
            assert_eq!(text, engine(file), "{file}");
            let name = (file.split('/').nth(2))
                .map(|name| name.trim_end_matches(".md"))
                .expect("a skill's folder or a subagent's file");
            assert!(agents.contains(&format!("`{name}`")), "{name}");
            // Pi loads no skill whose header isn't YAML, where `: ` can't be in unquoted text.
            let description = (text.lines())
                .find_map(|line| line.strip_prefix("description: "))
                .expect("a description");
            assert!(
                description.starts_with('"') || !description.contains(": "),
                "{file}'s description needs quotes"
            );
        }
        assert!(agents.contains("\ngg setup\n"), "{agents}");
        assert!(
            agents.contains("Read these in the engine's checkout, `../engine`:"),
            "{agents}"
        );
        for placeholder in ["{name}", "{engine}", "{docs}", "{install}"] {
            assert!(
                !agents.contains(placeholder),
                "{placeholder} left: {agents}"
            );
        }
        assert!(
            agents.contains("\nthe engine's checkout at `../engine`.\n"),
            "{agents}"
        );
        assert!(
            agents.contains("```sh\ncargo install --locked --path \"../engine/tools/gg\"\n```"),
            "{agents}"
        );
    }

    /// `--engine` names a checkout or a git repository at a revision.
    ///
    /// A checkout is named by its path from a game a folder below, or by an absolute path. A
    /// checkout without the engine's crates is refused.
    #[test]
    fn engines_are_checkouts_by_path_or_git_repositories_at_a_revision() {
        let parsed = |given: &str| Engine::parse(given);
        let git = Engine::Git {
            url: "https://example.com/engine.git".to_owned(),
            rev: "4f2a91c".to_owned(),
        };
        assert_eq!(
            parsed("https://example.com/engine.git#4f2a91c"),
            Ok(git.clone())
        );
        assert_eq!(
            parsed("../engine"),
            Ok(Engine::Path(PathBuf::from("../engine")))
        );
        for refused in [
            "",
            "https://example.com/engine.git",
            "https://example.com/engine.git#",
        ] {
            assert!(parsed(refused).is_err(), "{refused}");
        }
        let source = git.source(Path::new("nowhere")).expect("a source");
        assert_eq!(
            source.dependencies,
            concat!(
                "gg-engine = { git = \"https://example.com/engine.git\", rev = \"4f2a91c\" }\n",
                "gg-api = { git = \"https://example.com/engine.git\", rev = \"4f2a91c\" }"
            )
        );
        assert_eq!(
            source.patch,
            "luau0-src = { git = \"https://example.com/engine.git\", rev = \"4f2a91c\" }"
        );
        assert_eq!(
            source.install,
            "cargo install --locked --git \"https://example.com/engine.git\" --rev \"4f2a91c\" gg"
        );
        // The docs are in cargo's copy of that revision, which `cargo metadata` names.
        assert!(source.docs.contains("`4f2a91c`"), "{}", source.docs);
        assert!(source.docs.contains("cargo metadata"), "{}", source.docs);

        let here = std::env::temp_dir().join(format!("gg-new-engines-{}", std::process::id()));
        let _ = fs::remove_dir_all(&here);
        let crates = here.join("work").join("engine").join("crates");
        for member in ["gg-engine", "gg-api"] {
            fs::create_dir_all(crates.join(member)).expect("a directory");
            fs::write(crates.join(member).join("Cargo.toml"), "").expect("written");
        }
        let from = |given: &Path| Engine::Path(given.to_owned()).source(&here.join("work"));
        let up = from(Path::new("../work/engine")).map(|source| source.dependencies);
        let absolute = from(&here.join("work").join("engine")).map(|source| source.dependencies);
        fs::remove_file(crates.join("gg-api").join("Cargo.toml")).expect("removed");
        let without = from(Path::new("engine")).err().map(|failure| failure.code);
        let _ = fs::remove_dir_all(&here);
        let up = up.expect("a source");
        assert!(up.starts_with("gg-engine = { path = \"../../work/engine/crates/gg-engine\" }"));
        let absolute = absolute.expect("a source");
        let at = here.join("work").join("engine").join("crates");
        let at = at.to_str().expect("a UTF-8 path").replace('\\', "/");
        assert!(
            absolute.contains(&toml_string(&format!("{at}/gg-api"))),
            "{absolute}"
        );
        assert_eq!(without.as_deref(), Some(codes::GG_NEW.as_str()));
        assert_eq!(toml_string("a\"b\\c\u{7f}"), "\"a\\\"b\\\\c\\u007F\"");
    }

    /// Names in the engine's lock are taken, because `--package` would name both.
    #[test]
    fn the_names_in_the_engines_lock_are_taken() {
        for taken in ["gg", "gg-api", "gg-engine", "glam", "serde"] {
            assert!(locked(taken), "{taken}");
        }
        for free in ["probe", "gla"] {
            assert!(!locked(free), "{free}");
        }
    }
}
