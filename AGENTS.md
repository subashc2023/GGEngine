# GGEngine

An agent-native, cross-platform game engine in Rust on Vulkan 1.4, built by people and agents
together. The v0.1 goal: change a running game by asking. The user tells a coding agent what to
change, and the game picks up each edit with its state intact.

This file says how to work here. The design and its reasons are in
[ARCHITECTURE.md](ARCHITECTURE.md): read it before moving code between crates, adding a crate, or
adding or removing a dependency.

## Where things are

```text
crates/
  gg-core/        math, logging, profiling, errors, base64, files written whole, turns on a Mac's GPU
                  and its end
  gg-diag/        diagnostics' codes, declared in each crate's codes.rs, and what one is about
  gg-gpu/         Vulkan through ash, and the render graph: the only crate that touches Vulkan
  gg-renderer/    passes and materials; gets plain render data, never the scene
  gg-bvh/         the hierarchies the path tracer walks without ray queries, optimized in
                  development builds
  gg-world/       the ECS, reflection and the world's state, which gg-engine re-exports
  gg-sim/         the simulations on the world: physics, animation, navigation, tiles, sand, hordes,
                  factories, colonies, players' input; gg-engine re-exports them
  gg-engine/      what games use: main loop, window, input, scene, assets, hot reload, tool API;
                  vendor/luau0-src, Luau's C++ as the engine patches it
  gg-macros/      the derives gg-engine re-exports
  gg-model/       models made of shapes that blend and ground that joins, for `.model` files,
                  optimized in development builds
  gg-type/        fonts drawn as text, for `.font` files, and the engine's own such fonts,
                  optimized in development builds
  gg-msdf/        glyphs' distance fields from their outlines, optimized in development builds
  gg-bidi/        text's directions and scripts by Unicode's rules, optimized in development builds
  gg-ui/          a game's UI: the language of `.ui` files and themes, layout, motion, focus
  gg-api/         the tool API's protocol, a game's shared view, manifests, asset ID files
  gg-sha256/      SHA-256 and HMAC-SHA-256, optimized in development builds
  gg-relay/       the relay that sessions behind routers meet through
apps/             sandbox (up to 100,000 sprites), editor, player (a package's scenes and scripts,
                  no game code), relay (the relay's executable)
games/            the engine's demos: shards (2D, networked), showcase (each feature once), and
                  six one-file genre demos: cards, fps, platformer, rts, topdown, tps. Games for
                  players are repositories of their own (ARCHITECTURE.md's Game code)
tools/            gg/ (`cargo gg`), cook/ (the cooker of games' packages), art/ (`gg art`: recipes,
                  views, pixel art), lab/ (`gg render-lab`: scores, FLIP, its page), blender/ (the
                  scripts that render the tracer's references in Blender, GPL-3.0-or-later; no crate)
docs/             PLAN.md (roadmap), DEFECTS.md (known defects), LUAU.md (the Luau API)
```

Dependencies point down: apps → gg-engine → gg-sim → gg-world → gg-renderer → gg-gpu → gg-core →
gg-diag, and any crate may use gg-core and gg-diag. gg-engine also uses gg-world, whose paths it
re-exports, and gg-renderer, whose thread it runs. `cargo deny check bans` ([deny.toml](deny.toml))
catches skip-level edges and a crate using a library another crate owns (`ash`, `winit`,
`rapier2d`…). It can't catch every layering rule in ARCHITECTURE.md: check the rest yourself.

## Where to look

`cargo gg api NAME...` prints an item of the engine's Rust API: its declaration, defaults, docs, file
and line. It takes a crate's or module's name too, for the `//!` that opens it.

- What games use (`App`, `Layer`, `Context`, `DevUi`, the world, assets, input): [gg-engine's
  root](crates/gg-engine/src/lib.rs) and its `prelude`. Working in it: [its
  AGENTS.md](crates/gg-engine/AGENTS.md). The world, the ECS and reflection: [gg-world's
  root](crates/gg-world/src/lib.rs). The simulations: [gg-sim's root](crates/gg-sim/src/lib.rs).
- Rendering: [ARCHITECTURE.md's Rendering](ARCHITECTURE.md#rendering), [gg-renderer's
  root](crates/gg-renderer/src/lib.rs), and each shader's header in [its
  shaders](crates/gg-renderer/shaders). Vulkan: [gg-gpu's root](crates/gg-gpu/src/lib.rs).
  Profiling and GPU captures: [gg-renderer's AGENTS.md](crates/gg-renderer/AGENTS.md).
- Art: [ARCHITECTURE.md's Art](ARCHITECTURE.md#art) and `gg help art`. Models: [gg-model's
  root](crates/gg-model/src/lib.rs), and the Luau over it,
  [modeler.rs](crates/gg-engine/src/luau/modeler.rs) and its ready
  [bodies](crates/gg-engine/src/luau/bodies) and [flat art](crates/gg-engine/src/luau/flat.luau).
- The tool API: `cargo gg help`. The protocol: [gg-api's root](crates/gg-api/src/lib.rs). How a game
  serves it: [Agents and tools](ARCHITECTURE.md#agents-and-tools) and [the
  server](crates/gg-engine/src/api/server.rs).
- The flags every app shares: `--help`, from [args.rs](crates/gg-engine/src/args.rs).
- Scripts and mods: [docs/LUAU.md](docs/LUAU.md). Sound files (`.sound`):
  [synth.rs](crates/gg-engine/src/audio/synth.rs). Fonts drawn as text (`.font`): [gg-type's
  root](crates/gg-type/src/lib.rs).
- A game's UI: the language of `.ui` and `.theme` files, [gg-ui's root](crates/gg-ui/src/lib.rs);
  its components and styles, [gg.ui](crates/gg-ui/assets/gg.ui); driving one from Rust,
  [game_ui's root](crates/gg-engine/src/game_ui/mod.rs). Title, menus, settings and pause, the same
  in every game: [front_end's root](crates/gg-engine/src/front_end/mod.rs).
- Scene files, prefabs, asset IDs and manifests: [Project state](ARCHITECTURE.md#project-state).
  Every feature at work: [the showcase's scenes](games/showcase/scenes).
- The simulation: [ECS](ARCHITECTURE.md#ecs), [Networking](ARCHITECTURE.md#networking),
  [Physics](ARCHITECTURE.md#physics), [Animation](ARCHITECTURE.md#animation),
  [Navigation](ARCHITECTURE.md#navigation), [Audio](ARCHITECTURE.md#audio). The demo's rules:
  [Shards' AGENTS.md](games/shards/AGENTS.md).
- Diagnostics and their codes: [Diagnostics](ARCHITECTURE.md#diagnostics).
- A game of its own, outside the workspace, and the installed `gg`: [Game
  code](ARCHITECTURE.md#game-code). The AGENTS.md it gets: [gg new's template](tools/gg/src/new.rs).
- The editor's panels, menus and controls: [its game layer's root](apps/editor/src/game.rs).
- Tests to imitate: images against references, [gg-renderer's GPU
  tests](crates/gg-renderer/tests/gpu/main.rs); frames that don't allocate,
  [frames.rs](crates/gg-engine/tests/frames.rs); a run embedded in a tool,
  [embedded.rs](crates/gg-engine/tests/embedded.rs); UI driven by egui's input, [the
  dock's](crates/gg-engine/src/dock/ui.rs).
- The roadmap and defects kept: [docs/PLAN.md](docs/PLAN.md), [docs/DEFECTS.md](docs/DEFECTS.md).

## Context

Each request sends the whole conversation again, so what you read first costs the most.

- Look an item up with `cargo gg api NAME...` before you search or read source, and ask for several
  at once. `cargo gg api WORDS` searches names, then docs. Then read source by range, from the line
  it gives.
- Find who calls a Rust, Luau, or Slang function, or what it calls, with repograph's `code_graph`
  tool, or `repograph callers NAME` in a shell, instead of `grep`.
- Send a question that spans many files to a subagent, and keep its answer instead of the files.
- Give a subagent one job that fits in about 200K tokens. Split a larger job, or start a fresh
  agent from the last one's report.
- A pipe hides a failure, because it answers its last command's exit code. Run builds, tests and
  `gg` as `COMMAND > FILE 2>&1; echo "exit $?"; tail -20 FILE`, and call nothing done before its 0.

## Commands

```sh
cargo gg setup                                   # slangc, dx, cargo-about; on macOS, Vulkan and Craft
cargo run -p editor                              # the hub opens a project; in games/shards, Shards
cargo run -p sandbox -- --help                   # the flags every app shares
cargo run -p sandbox -- --headless --frames 60   # does the engine run? 0 means cleanly
cargo run -p sandbox -- --record target/run.recording   # a run's seed, commands and hashes
cargo run -p sandbox -- --replay target/run.recording   # no GPU needed: 0 means every hash matched
cargo run -p sandbox --release --features tracy  # with Tracy zones
cargo test -p gg-renderer --test gpu -- picks    # the GPU tests whose names contain "picks"
cargo test -p gg --bin gg -- --ignored dx::live  # load two native patches without Vulkan
cargo test -p gg --test hotpatch -- --ignored    # steer a game across live edits, with Vulkan
cargo gg ui check [FILE...]                      # in a game: its UI files and themes, not running
cargo gg help                                    # every command; `cargo gg help <command>` for one
cargo gg api Sprite World::spawn                 # the engine's Rust API as text, from its source
cargo gg run sandbox                             # supervised, serving the tool API
cargo gg run --peers 2 [-- --rollback]           # in games/shards: a host and a joiner
cargo gg new <NAME>                              # a new game in games/NAME: a square keys move
cargo install --locked --path tools/gg           # `gg`, for games of their own
gg new <NAME> --engine <ENGINE>                  # outside: ./NAME; ENGINE a checkout or URL#REV
cargo run -p cook -- games/shards target/debug/gg-shards.ggpk   # for a build --no-default-features
cargo run -p cook -- bake MODEL.glb target/prop  # a sprite's sheets: colors, normals, surface
cargo gg render-lab --check                      # is the raster as near the path tracer as it was?
cargo gg art view SHEET --over CAPTURE.png       # art as a player sees it, and what's wrong
cargo gg art draw art/hero.px                    # pixel art from text, and the rules it breaks
cargo gg art font fonts/names.font               # a font's letters, at the sizes games use
cargo gg art model art/hero.model                # a model from text, from all round, and its faults
```

Requirements are in [README.md](README.md#requirements); `cargo gg setup` installs what it can. The
build warns when `slangc` isn't the release [CI's action](.github/actions/slangc/action.yml) pins,
whose SPIR-V can differ. Development builds compile games' shaders with it as they run; builds
without `dev` use the package's.

### Running games, debugging, sound and art

Claude Code, Pi, Codex and Antigravity share the skills in [.agents/skills](.agents/skills).
Read the relevant `SKILL.md` before each task if your client hasn't loaded it.

| Skill | Read it before |
|---|---|
| [gg-live](.agents/skills/gg-live/SKILL.md) | Running a game, editing it as it runs, or calling `gg` or the gg MCP tools on it |
| [gg-debug](.agents/skills/gg-debug/SKILL.md) | Reading logs, measuring frames and memory, overlays, captures and view modes, replays |
| [gg-sound](.agents/skills/gg-sound/SKILL.md) | Making or checking sounds and music, which an agent can't hear |
| [gg-art](.agents/skills/gg-art/SKILL.md) | Making a game's look, models, clips, sprites, tiles and backdrops with `gg art` |
| [gg-model](.agents/skills/gg-model/SKILL.md) | Making anything with volume as text, `.model` files: characters, props, buildings, their bones and clips, and ground that joins |
| [gg-pixel](.agents/skills/gg-pixel/SKILL.md) | Making pixel art as text, `.px` files: characters, items, tiles and their animations |

Two subagents report in words so images stay out of the main context.
[gg-looker](.agents/agents/gg-looker.md) inspects a running game without editing it.
[gg-artist](.agents/agents/gg-artist.md) makes and checks art with `gg art`.
A third, [gg-worker](.agents/agents/gg-worker.md), makes one scoped change. It starts with far less
context than a general-purpose agent.

Pi's subagent extension needs `agentScope: "project"` or `"both"`. Without the extension, run
`pi --no-session -p --append-system-prompt .pi/agents/gg-looker.md "QUESTION"` from the project root.
Use `gg-artist.md` for art.

## Gates

A change is done when all seven pass:

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p gg-core -p gg-gpu -p sandbox --all-targets --features gg-core/tracy,sandbox/tracy -- -D warnings
cargo clippy -p player -p shards -p showcase -p cards -p fps -p platformer -p rts -p topdown -p tps --no-default-features --all-targets -- -D warnings
cargo clippy -p gg-world -p gg-sim -p gg-engine --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps --document-private-items
cargo test --workspace
```

`cargo gg gates` runs all seven in about a third of the time. It runs the test binaries at once,
beside the docs' build, where `cargo test` runs them one at a time. On a Mac, those that draw take
turns on the GPU. It prints a line per gate and test binary, then the verdict.

The `tracy` gate checks gg-core's `profile` module, gg-gpu's `ENABLED` checks, and `sandbox` for
`zone!` and `plot!` call sites across the engine.

GPU tests render offscreen and compare with reference images, within a tolerance.

- `cargo gg gates --hardware --locked` checks uploads, rendering and frame allocations on one
  machine. It runs even with `GG_SKIP_GPU_TESTS` set. Read the skipped paths and the logs in
  `target/gg/hardware` to see which device features it exercised.
- Add `--windowed` at a desktop with no gamepad connected. Move the mouse over the Frames window.
  [Phase 10](docs/PLAN.md#open) lists the Linux checks that still need someone at the machine.
- They need a Vulkan 1.4 driver and the Khronos validation layer. Without a GPU, use lavapipe
  (Debian or Ubuntu: `mesa-vulkan-drivers` from Mesa 25.0, and `vulkan-validationlayers`).
- A test whose image differs says where it wrote its own.
- After an intended change, `GG_UPDATE_REFERENCES=1` rewrites the references. Look at them before
  committing.

World hashes are references too, checked on every platform at each tick of a seeded run.

- They cover the sandbox, the demo and the showcase's crossing.
- They change with those simulations, with what the hash reads, and with glam, libm, rapier or
  Luau.
- `GG_UPDATE_REFERENCES=1 cargo test -p sandbox -p shards -p showcase` rewrites them. Of the demo's
  live recording it rewrites only the hashes.
- gg-sim's `physics/` (seven), `animation/` (one) and `navigation/` (three) hold more, edited by
  hand, and so does gg-engine's `sim_tests/` (two, of animation).
- A difference on only some platforms is a bug.
- Some changes need a new live recording: [Shards' AGENTS.md](games/shards/AGENTS.md) says which.

CI runs in three tiers, each a list of jobs whose steps are in
[checks.yml](.github/workflows/checks.yml).

| Tier | When | What runs |
|---|---|---|
| [ci.yml](.github/workflows/ci.yml) | Every push that changes more than docs | On Linux and Windows x86-64: the plain clippy, the showcase's art stamps, and the tests without the GPU's, the showcase's and the doc-tests (`gg gates --tests --quick`). On Linux: fmt, the `tracy` clippy, the layering and license checks, and the player as it ships |
| [nightly.yml](.github/workflows/nightly.yml) | Each night, on `main` | On Linux and Windows (x86-64 and ARM64) and macOS (ARM64): the tests without the GPU's, and native patches. On Linux x86-64: the gates and tests without `dev`, the docs' gate, headless runs of the apps and the demo's peers, the demo as it ships, the games `gg new` makes, and hot reload. On Linux ARM64: the hardware checks on lavapipe. On macOS: a clippy of `gg-gpu`, `gg-engine` and `gg` |
| [weekly.yml](.github/workflows/weekly.yml) | Sundays, on `main` | The nightly's, and the GPU tests on lavapipe |

- A pushed commit isn't checked on the other platforms until the night. Start a tier sooner, or on a
  branch, with `gh workflow run nightly.yml --ref BRANCH`, for what another OS could break.
- lavapipe has no transfer queue. After changing uploads, run the GPU tests on a GPU with one, such
  as NVIDIA's.
- The push's tests run on our own machines for `main`, where the repository variables `LINUX_RUNNER`
  and `WINDOWS_RUNNER` name their labels.
  - A job waits up to 24 hours for a machine that's off, and later pushes to `main` wait behind it.
    To go back to GitHub's runners, run `gh variable delete WINDOWS_RUNNER`, cancel the run, then
    `gh workflow run ci.yml`.
  - Keep pull requests limited to collaborators while those runners are registered: a stranger's
    could run code on the machines.
- Run [ship.yml](.github/workflows/ship.yml) only when asked.
- GitHub's runners are free while the repository is public. If it's private, their minutes are
  billed, macOS at ten times Linux.

### Where tests run

Each check runs at the earliest stage that can catch its failure, because later stages take longer.

| Stage | What runs | Time |
|---|---|---|
| While working | The tests of what changed, by name: `cargo test -p <crate> <filter>` | Seconds |
| Before a commit | `cargo gg gates` | Minutes |
| After a push, each night and each week | CI, as the table above says | Minutes, then tens of minutes |

- A test kept in the tree guards behavior that players, games or other crates see. Delete a test
  that only helped build something before the commit.
- Every gates run pays for each test kept, and so does CI, so size a new one like its neighbors.
  Most GPU tests take about a second on lavapipe, where the weekly run draws them.
- A GPU test that needs far longer on lavapipe, such as paths converging, skips it if shorter tests
  run its shaders there. The gates still run it on a GPU:
  `paths_traced_through_the_cornell_box_match_cycles` shows how. On lavapipe, a test that converges
  further than its bounds need draws fewer frames or paths (`unless_lavapipe`).
- A test that fails only sometimes is a bug: fix it instead of rerunning until it passes.
- Keep working while CI runs. Read a failed job's log before rerunning it: a rerun takes as long
  again, and can land on a runner as slow.

## Rust

- Stable Rust, the release `rust-toolchain.toml` pins; edition 2024, resolver 3.
- Every member manifest inherits `version`, `edition`, `license` and `publish` from
  `[workspace.package]` and has `[lints] workspace = true`. Without that line, neither the unsafe
  denial nor the SAFETY lint reaches the crate. A game `gg new` makes outside the workspace names
  its own license instead.
- Dependencies, internal and third-party, are declared once in the root `[workspace.dependencies]`;
  members write `name.workspace = true`.
- `unsafe_code` is denied. Modules that need it opt in with `#[allow(unsafe_code)]` on their `mod`
  line and state why; gg-gpu opts in per Vulkan submodule at its root, while pure-safe modules such
  as `frame/graph` and `frame/batches` stay denied. Integration tests opt in on their own. Every
  unsafe block has a `// SAFETY:` comment, and unsafe stays behind safe APIs: code that calls gg-gpu
  never needs it.
- Each crate root opens with a `//!` doc saying what the crate owns.
- Anything that can fail at runtime (device loss, out of memory, missing or malformed assets)
  returns an error. Panics are for broken invariants.
- Test `dev` with `--features dev -p gg-engine`.

## Engine rules

- Validation errors are test failures. Debug builds and tests run under the Khronos validation layer
  with synchronization validation, and any validation message fails a test. GPU tests also fail
  without synchronization validation, which needs a layer that takes `VK_EXT_layer_settings`. It
  sees attachments, copies, layouts, indirect draws and ray structures' builds, but nothing a shader
  reads or writes. So take a buffer's address from the pass that uses it, which panics unless it
  declared the buffer.
- Name and time everything. Every Vulkan object gets a debug name and every pass a debug label. Work
  of about 10 µs or more gets a zone (`gg_core::zone!`), but no draw, sprite or other item of a loop
  over a frame's content does.
- Diagnostics are data: log through `tracing` with fields, never print. Every error and warning has
  a stable code and names what it's about ([Diagnostics](ARCHITECTURE.md#diagnostics)).
- Steady-state frames don't allocate: per-frame data lives in frame arenas and ring buffers.
  [gg-engine's AGENTS.md](crates/gg-engine/AGENTS.md) says how it's checked.

## Workflow

- Commit only when the user asks. Git history is the work log: a milestone's commit message says
  what was done, what was deferred and how it was verified, as short bullets of results and
  numbers, not the story of the session.
- `docs/PLAN.md` holds the open work, deferred work and open questions. Read it before roadmap work,
  and update it in the same commit as the work it tracks. When a milestone is done, fold it into its
  phase's line under Done, with the date, and move what was skipped to Deferred. A Done entry is one
  or two lines naming what the engine gained: its details and numbers are the commit's.
- A defect left in goes in `docs/DEFECTS.md`, by area: what it costs, the fix, and when the fix
  would be worth it.
- Open questions are the user's to decide: bring a recommendation instead of settling one yourself.
  Once one is decided, the answer goes in ARCHITECTURE.md and the question leaves docs/PLAN.md.

## Keeping the docs lean

- Each fact has one home: README.md introduces the engine, this file says how to work here,
  ARCHITECTURE.md holds the design, code docs the reference, docs/PLAN.md the work and
  docs/DEFECTS.md the defects kept. Link instead of copying.
- Docs state current decisions, not history or research. Rewrite or delete old text instead of
  adding a note below it; no feature matrices, version surveys or source lists. A finished
  milestone's details go in its commit message, and a source that justifies code in a comment
  beside it.
- This file loads into every agent session; `CLAUDE.md` only imports it. A rule for one crate goes
  in that crate's `AGENTS.md`, beside a `CLAUDE.md` that imports it. A workflow only some tasks
  need goes in `.agents/skills/<name>/SKILL.md`. List it in this file's table.
- Edit subagents in `.agents/agents`. [gg new](tools/gg/src/new/agents.rs) makes each client's
  entries for the engine and standalone games. After changing discovery metadata, refresh them
  with `GG_UPDATE_REFERENCES=1 cargo test -p gg --bin gg agent_entries`.
- No session logs, ADR files or agent notes in the repo. A lesson that holds only on one machine
  goes in the agent's own memory.

### Writing style, for docs, comments and commit messages

- Get to the point. A section, a bullet or a comment opens with its claim in one plain sentence,
  and the details follow.
- One idea per sentence, about 25 words at most, subject and verb first.
- No narrative: say what is true, not how the work went. A bullet of more than three sentences
  becomes a lead sentence and sub-bullets. Three or more items with attributes become a table.
- Plain words in plain order: "except", "only" and "because", not "but for", "alone" and "as it
  does". Repeat a noun instead of chaining "which".
- Say only what code can't: intent, invariants, units and sentinels, external quirks, the why and
  the why not.
- Link to a fact's home instead of re-explaining it.
- A doc opens with one short sentence; clippy's `too_long_first_doc_paragraph` checks public ones.
- `# Panics` and `# Errors` are bullet lists of conditions.
- Private items and fields get docs only for an invariant or a why.
- Never cut SAFETY notes, invariants, drop order, diagnostic codes, wire formats or determinism
  notes.

### Player-facing text

Menus, settings, questions and other text a player reads follow games' conventions, not the style
above.

- Labels are the names players know from other games, in sentence case and 1 to 3 words:
  "Colorblind mode", "Master volume", "Invert mouse Y-axis", "V-Sync".
- Help is one sentence of about 12 words at most, opening with a verb. A second short sentence
  states a trade-off only: "Syncs frames to the display to prevent tearing. Off lowers input lag."
- Questions and answers use the standard formulas: "Keep these settings?" with Keep and Revert,
  "Reset to defaults?" with Reset and Cancel.
- No metaphors, no explaining how a feature works, no narration.
