# Architecture

This file is GGEngine's design: how it fits together, and why.

- [README.md](README.md) introduces the engine.
- [AGENTS.md](AGENTS.md) holds the rules the code follows.
- [docs/PLAN.md](docs/PLAN.md) holds the work, including unbuilt parts.
- Reference material (limits, codes, formats, algorithms) lives in the code docs beside its code.

A change to the design updates this file in the same commit.

## Goals

- **v0.1: change a running game by asking.** The running game picks up each change with its state
  intact.
  - The user tells their coding agent what to change. Claude Code, Pi, Codex and Antigravity
    share the [skills and subagents](AGENTS.md#running-games-debugging-sound-and-art).
  - The agent edits the game's code or works through the [tool API](#agents-and-tools).
- **People and agents build together.** Many people and agents work on one project at once.
  - Project state is text that diffs and merges.
  - Every authoring action is an operation an agent can perform.
  - Every result is machine-readable.
- **Any kind of game, at any scale, single-player or multiplayer.** Game code is native Rust. The
  engine supplies what each multiplayer model needs.
- **Grown with games.** The engine grows through small demos first, each exercising part of it.
  - The v0.1 loop is tested on the first demo, a simple networked game.
  - The showcase sets the engine's priorities while flagship games are on hold: each feature is
    polished in its scene.
  - Flagship games come after, and shipping them proves the engine. The first two are 2D: a colony
    and factory simulation seen from above, and a game that digs and fights seen from the side. 3D
    flagships come after both.
  - Demos walk through 2D games' history, each era's games asking for what they need
    ([docs/PLAN.md's Roadmap](docs/PLAN.md#roadmap)).
- Rendering like current AAA engines: bindless resources, a render graph, GPU-driven rendering.
- Simulation and rendering pipelined across threads.
- An offline asset pipeline that cooks content for a shipping player.
- Windows and Linux on x86-64 and ARM64, and macOS on Apple Silicon.
  - Consoles, mobile and the web wait until the desktop engine is solid.

The engine grows what changing a running game by asking runs through:

- the main loop, the ECS, scenes, snapshots, hot reload, the tool API and `gg`;
- assets, cooking and the player;
- scripts, input and the editor's panels;
- the renderer's speed and correctness.

A colony and factory game at scale, the first flagship's kind, adds:

- simulation at scale: millions of items and hundreds of thousands of machines at 60 ticks a
  second, deterministic across threads, with only busy things ticked;
- worlds made chunk by chunk as they're explored, billions of tiles across, and their saves,
  snapshots and lockstep joiners at that size;
- 2D navigation over such grids, for many walkers at once;
- 2D rendering at that scale: tiles by chunk, sprites culled on the GPU, a map view zoomed out;
- mods, which such games live on.

New feature work follows the active games rather than adding speculative 3D effects, skeletal
animation, torn-off windows or networking modes before a game asks for them. Every subsystem stays
malleable: no external compatibility rule freezes an interface when a cleaner design serves the
engine better, as long as its tests, showcase scene and gates pass.

## Crates

```text
sandbox  editor  player  cook   apps/: executables; cook, gg, art, lab in tools/
      \     \     /     /  |                            gg - art, lab
       \     \   /     /   |    crates/: libraries     / |    |
        gg-engine <---+    |                          /  |    |
            |  \  \        +-------------------------|---+----+-> gg-api - gg-sha256
            |   \  \_________________________________|______________^
            |    \  \_________ gg-relay - relay      v              |
            |     \  \________ gg-msdf, gg-model   gg-ui            |
            |      \__________ gg-bidi, gg-type    ^   ^            |
            |       \______________________________+   |            |
          gg-sim --------------------------------------+            |
            |                                                       |
        gg-world - gg-macros ---------------------------------------+
            |
       gg-renderer - gg-bvh, gg-macros
            |
          gg-gpu
            |
         gg-core                every crate may use gg-core
            |
         gg-diag                and gg-diag
```

Each crate's root doc says what the crate owns. This list holds what the design needs beyond that:
how crates depend on each other, and why each is a crate of its own.

- **`gg-diag`:** a crate of its own because `gg-api`, which doesn't use `gg-core`, declares codes
  too and carries `About` on the wire ([Diagnostics](#diagnostics)). It uses no `gg-*` crate.
- **`gg-gpu`:** safe types over `ash`, including the render graph.
  - Safe code can't break the CPU side. Each type checks that its inputs came from its own device.
  - A leaked frame or pass fails the next call.
  - GPU-side inputs (SPIR-V, addresses, texture indices) are trusted. A bad one can fault the
    device. So gg-renderer validates games' shaders and makes every address a draw reads.
  - A world's draw draws only through a game's or a model shader, and only with a mesh, sizes and
    model material that fit what the run holds. Any other draws nothing. The first is warned of
    (`renderer.bad_draw`), except one whose shader or mesh was removed. What a game's shader's
    parameters name goes unchecked.
- **`gg-renderer`:** owns the GPU resources and hands out handles to them. It names itself
  `::gg_engine` too, for the code that `#[derive(ShaderData)]` writes.
- **`gg-bvh`:** a crate of its own so that development builds can optimize it without optimizing
  `gg-renderer`. They build a mesh's hierarchy as a view first traces it without ray queries
  ([Reference path tracer](#reference-path-tracer)). Of the `gg-*` crates, it uses only `gg-core`.
- **`gg-world`:** names nothing above it: no window, input, sound, physics or scripts. The
  simulation's modules hook their types into the ECS ([ECS](#ecs)).
  - It uses `gg-renderer` only for the plain data its components hold, such as sprites and
    projections, which it reflects. `gg-renderer` still never sees the scene.
  - Games use it through `gg-engine`'s re-exports, at the same paths. The derives' code names
    `::gg_engine`, so `gg-world` gives itself that name too.
  - Its `testing` feature exposes what `gg-engine`'s tests share with its own, such as the
    counting allocator and reflection's fixtures. Only development and test builds turn it on.
- **`gg-sim`:** names nothing above it: no layer, window, sound or scripts. Frame drawing and its
  tests that need a context are `gg-engine`'s ([draw](crates/gg-engine/src/draw/mod.rs),
  [sim_tests](crates/gg-engine/src/sim_tests/mod.rs)).
  - Like `gg-world`, it uses `gg-renderer` only for the plain data its components hold.
  - Games use it through `gg-engine`'s re-exports, at the same paths. It names `gg-world` as
    `gg_engine`, so the derives' code resolves.
  - Making a whole map marks the run's watchdog's region of content through a hook the run sets
    (`tile_gen::mark_making`), as a map can take longer than a tick may.
  - Its `testing` feature exposes what `gg-engine`'s tests read of the simulations' internals.
    Only development and test builds turn it on.
- **`gg-engine`:** what apps and games build on. It adds hot reload and the tool API in development
  builds, and runs `gg-renderer` on the render thread, handing it the world's render data.
- **`gg-macros`:** a crate of its own because Rust requires it for derives. Games use the derives
  through `gg-engine`'s re-exports.
  - A derive on a mirror (`#[reflect(remote = ..)]`) describes a struct of another crate, such as
    gg-renderer's ([ECS](#ecs)).
- **`gg-msdf`:** a crate of its own so that development builds can optimize it without optimizing
  `gg-engine`. They bake glyphs as text first draws them ([Text](#text)). Of the `gg-*` crates, it
  uses only `gg-core`.
- **`gg-type`:** a crate of its own so that development builds can optimize it without optimizing
  `gg-engine`, and so that `gg-art` can show the letters a game draws. They space and kern a `.font`
  file's letters as they load it ([Text](#text)). Of the `gg-*` crates, it uses only `gg-core`.
- **`gg-model`:** a crate of its own so that development builds can optimize it without optimizing
  `gg-engine`. They mesh `.model` files as they load them ([Art](#art)). Of the `gg-*` crates, it
  uses only `gg-core`. It runs no Luau: `gg-engine`'s script module does, and hands it shapes.
- **`gg-bidi`:** a crate of its own so that development builds can optimize it without optimizing
  `gg-engine`. They resolve each text's directions and scripts as it's shaped ([Text](#text)). It
  uses no `gg-*` crate.
- **`gg-ui`:** opens no window, file, font or sound. The engine lends it what it needs to know and
  draws the shapes and texts it gives back ([A game's UI](#a-games-ui)).
  - Of the `gg-*` crates, it uses only `gg-core` and `gg-diag`. So `gg ui check` reads UI files
    without the engine.
- **`gg-api`:** the [tool API](#agents-and-tools)'s protocol and client, and the text of projects'
  manifests and assets' ID files ([Project state](#project-state)).
  - Of the `gg-*` crates, `gg-api` uses only `gg-diag` and `gg-sha256`. So tools build without
    the engine.
  - `gg-engine`'s and `gg-world`'s code use `gg-api` only in development builds. So only
    development builds read a manifest or an ID file. Shipping builds start from cooked data.
  - `gg-engine`'s build script uses `gg-api` in every build, to check Luau's C++ flags and that
    Luau is the engine's patch of it ([Technology](#technology)).
- **`gg-sha256`:** a crate of its own so that development builds can optimize the hash without
  optimizing its users.
- **`gg-relay`:** holds both ends of the relay's protocol, and the relay that the `relay` app runs
  ([Networking](#networking)). It has a systemd unit for a server
  ([gg-relay.service](apps/relay/gg-relay.service)).
  - Of the `gg-*` crates, it uses only `gg-core`, `gg-diag` and `gg-sha256`. So a relay runs on a
    server without Vulkan, sound or input libraries.
- **`sandbox`:** the engine's development app and benchmark: 100,000 sprites and a scene file.
- **`editor`:** one more client of the tool API, through `gg-api`, with no world of its own.
  - The editor runs the project's game like an agent does, wherever the project is.
  - It uses `gg run --embedded`, run by the gg of the engine the editor is built from.
  - The game runs stopped at the world as edited. The editor shows the game's view in a panel of
    its dock, and its panels and handles edit the game through the API.
  - Play and Simulate are the API's `play`. Stop is the API's `stop`.
  - A game's ticks are all its own code. So Simulate is Play seen through the editor's camera, with
    no input to the game.
  - [game.rs](apps/editor/src/game.rs) describes each panel, menu and control.
- **`player`:** the reference player. It runs a game's package without the game's code.
- **`tools/gg`:** a client of the tool API that also runs, ships and fetches games.
  - In the engine's workspace, it is `cargo gg`, through its alias.
  - In a game's own workspace, it is an installed `gg`.
  - It isn't installed as `cargo-gg`, because the alias would shadow that name.
- **`tools/cook`:** `gg-cook`, the offline cooker of a game's [package](#project-state). It reuses
  `gg-engine`'s code to make each asset, so a package holds what a run would make.
- **`tools/art`:** `gg-art`, `gg art`'s work ([Art](#art)): recipes, pixel art and views. It needs `gg-api` and `gg-core`, not `gg-engine`, so `gg` builds without the engine.
- **`tools/lab`:** `gg-lab`, the arithmetic and the page of `gg render-lab`
  ([Reference path tracer](#reference-path-tracer)). It's a crate of its own so that development
  builds, as `cargo gg`'s, can optimize it. It needs `gg-api` and `gg-core`.
- **`tools/blender`:** the script that renders the [tracer's references](#reference-path-tracer) in
  Blender's Cycles, GPL-3.0-or-later. It's no crate: the workspace excludes it.

Games build on `gg-engine` like apps do ([Game code](#game-code)). The v0.1 loop is tested on
Shards. The showcase has a scene for each feature and grows with the engine.

### Layering rules

1. **Dependencies point down only.** Each crate depends on the crate below it, even before it uses
   it. So reaching up closes a cycle, which Cargo rejects.
   - Cargo allows cycles through dev-dependencies. Don't reach up through them.
2. **`gg-diag` and `gg-core` are the base:** `gg-diag` has no `gg-*` dependencies, and `gg-core`
   only `gg-diag`. Neither has anything GPU- or window-specific.
3. **`gg-gpu` owns Vulkan** and knows nothing of meshes, materials or scenes.
   - This keeps the unsafe surface small and reviewable.
   - It also lets rendering techniques change quickly on safe types.
4. **`gg-renderer` never sees the scene.** The engine hands it plain [render data](#rendering)
   each frame.
   - This lets rendering run on its own thread, a frame behind simulation ([Threads](#threads)).
   - It also lets renderer tests run without the engine.
5. **The engine reaches the GPU only through `gg-renderer`.**
6. **`main` is thin.** It describes the app or game and hands control to `gg-engine`. The relay's
   `main` hands control to `gg-relay`. So there is no entry-point crate.

Checks enforce some rules, and review checks the rest:

- Cargo's cycle check enforces rule 1.
- Cargo's cycle check enforces rule 2, except for the crates that don't depend on a base crate:
  `gg-macros`, `gg-api`, `gg-sha256` and `gg-bidi` for `gg-core`, and `gg-macros`, `gg-sha256`
  and `gg-bidi` for `gg-diag`.
- Cargo's cycle check doesn't see skip-level edges, such as `gg-engine` → `gg-gpu`.
- [deny.toml](deny.toml) bans skip-level edges, `gg-sim` outside `gg-engine`, `gg-world` outside
  those two, `gg-macros` outside `gg-world` and `gg-renderer`, and a library's use outside the
  crate that owns it.
- Review checks rule 4, that the base crates don't use those crates, and how a crate uses its
  dependencies.

### Builds

`gg-engine`'s development tooling is behind its `dev` feature
([its Cargo.toml](crates/gg-engine/Cargo.toml)). The tooling includes the tool API and debug UI.

- Development builds turn `dev` on.
- Shipping builds never do, and run only cooked data.
- Cargo merges the features of every package a command selects. So `--workspace`, a bare
  `cargo build` or `--bin gg-player` would hand the player `dev`. A shipping build selects only the
  player or one game.
- A game's own `dev` is on by default and turns on gg-engine's. So `--no-default-features` builds
  the game as it ships.

Only `dev` has egui, so shipped games link none of it.

- `Layer::dev_ui`, `DevUi` and the `gg_engine::egui` re-export are behind `dev`. A game that ships
  puts its own `dev_ui` behind its own `dev`.
- `dev` turns on gg-renderer's `egui`, the pass that draws egui's meshes.
- The Inspector and the debug overlays stay as layers that do nothing, because recordings name an
  app's layers.
- Games draw their own UI on the [canvas](#events-and-layers).

Two gates build without `dev` ([AGENTS.md](AGENTS.md#gates)):

- The shipping gate builds `gg-engine` like the player and games do. It also builds the games'
  tests, which run with `dev` because they read their projects.
- `gg-world`'s, `gg-sim`'s and `gg-engine`'s own tests get a separate gate. Their
  dev-dependencies' features would otherwise merge into the player's build.

Shipping builds use the `shipping` profile of [.cargo/config.toml](.cargo/config.toml). The profile
holds every setting a game's build takes from the engine.

- `cargo gg ship` cooks the package with the cooker of the engine the game builds against. It lays
  out both the build and the package under the game's name ([ship.rs](tools/gg/src/ship.rs)).
- The folder holds what a shipped build owes:
  - `NOTICES.txt`, the project's `CREDITS.txt` and every crate's license, build dependencies
    included, as Luau's C++ is compiled in through one, which cargo-about writes, refusing a
    license `about.toml` doesn't accept;
  - on Windows, the Visual C++ runtime, which Windows lacks.
- The build's symbols go in `target/ship-symbols/PACKAGE-symbols`, clear of games under
  `target/ship` ([Diagnostics](#diagnostics)).
- ship.yml builds Linux's builds in Valve's Steam Runtime 3 SDK image. So they run on glibc 2.31
  and later.
- Tracy is a feature, `tracy`. It is off by default and in no shipping build.
- Vulkan validation is a runtime switch instead, on by default in debug builds. So tests run with
  validation at any features.

The docs are a gate: rustdoc's warnings, including private items.

- Doc comments are most of what people and agents read of the code.
- So a link that breaks, or comes to name two items, fails the change that broke it.

### Growth

A module becomes its own crate once it has its own responsibility and a second user, not before.

- The package's formats stay in `gg-engine` although the cooker uses them.
- The cooker builds with the engine anyway, checking fonts and compiling shaders through its
  hidden `cook` module.

## Game code

Game code is Rust, as fast and unrestricted as the engine's own. Each game is a crate on
`gg-engine` and a [project](#project-state), both made by `gg new`. The crate builds the game's own
player, statically linked and optimized for shipping. Game crates deny `unsafe`, so a bug in game
code panics instead of corrupting memory. Only the engine's demos and test beds are workspace members in
`games/`, so one change can span engine and demo. The engine's code and tests depend on none of
them, and CI's layering check confirms it. Every game made for players, the flagships among
them, is a workspace and repository of its own, because its builds, lock, CI and releases are its
own.

- **A game of its own is a workspace of its own.** `gg new <NAME> --engine <ENGINE>` makes it
  outside the engine's workspace.
  - It depends on the engine by a checkout's path, or by git at a revision its `Cargo.lock` names.
    Either way, the engine's commit reaches the digest that the game's sessions name its build by
    ([Networking](#networking)).
  - Its root manifest names the engine's patch of Luau under `[patch.crates-io]`, by the same path
    or revision as the engine, as `gg new` writes it: cargo takes a patch only from the root
    manifest. gg-engine's build refuses Luau without it (`build.unpatched`,
    [Technology](#technology)).
  - The digest reads a package that the workspace's `[patch]` names by path as it reads a path
    dependency, and its C and C++ sources and headers wherever they are, because Luau's C++ lies
    outside its crate's `src/` ([build.rs](crates/gg-api/src/build.rs)). A patch by git reaches it
    through `Cargo.lock`'s commit. A patch cargo takes from outside the workspace's files, such as
    the user's own cargo config, doesn't reach it.
  - `gg new` copies the engine's settings: `.cargo/config.toml` except its alias, `clippy.toml`,
    `rust-toolchain.toml`, `about.toml`, `.gitattributes`, and `Cargo.lock`. The copied
    `Cargo.lock` makes the crates beneath the engine resolve as the engine's tests ran them.
  - `gg check` warns where the game's `clippy.toml` or toolchain pin isn't the engine's
    (`gg.settings`).
  - The game's `gg` is installed from the engine it builds against. That `gg` warns of a game that
    speaks another revision of the tool API.
- **The game runs in its own process.** The tools launch its development build and work on it
  through the [tool API](#agents-and-tools).
  - A crash, panic or hang stops only the game. The tools restart it from its last snapshot.
  - The same split gives dedicated servers, local multiplayer tests with a server and several
    clients, and headless runs in which agents check their work.
  - The editor shows its game in its view. A game run alone has its own window.

`gg run` handles each kind of edit to a running game in one of these ways. The bullets below give
the details.

| Edit | What happens | Why |
| --- | --- | --- |
| Ordinary function bodies, functions added, removed or re-signed, constants and imports only those bodies use | `subsecond` patch, applied between ticks | `HotFn` reaches the new code |
| Types, fields, components, modules, constants a type uses, and code `load`, `restored`, `ticks` or the `App::hot` function reach | Restart in place if the app names its building function (`App::hot`) | The game builds its layers again with the new code |
| Code a saved function pointer or a game's own trait object may call | Restart in place | A stored address can keep calling old code |
| A function whose closures, futures or `impl Trait` result may change layout | Restart in place | Old values of these types can survive in a layer |
| Code only `attach` or `try_attach` reaches | Patched, but shows only after `gg rebuild --fresh` | Restarts start from snapshots |
| Code only `main` reaches; a file outside the game's crate; any change to a game with no app function, or whose flags refuse a restart in place | Rebuild, then restart from a snapshot taken just before | `main` runs once a process |
| Any change, without `dx` on Linux or Windows (or `--no-patch`) | Rebuild and restart | - |

- **Hot reload keeps the world.** `gg run` builds a patchable executable (itself with `cargo rustc`
  on macOS, or with Dioxus's `dx` on Linux and Windows) and watches its sources.
  - A patch reaches calls made through `HotFn`. A development build calls each layer method through
    `HotFn`, so a patch reaches the systems and scripts those methods call.
  - `gg run` follows calls by name across modules and local `macro_rules!` definitions. A possible
    call at startup still counts when the same name occurs in code that runs each tick.
  - An unfamiliar macro can keep a function its arguments appear to call, or build a closure.
    Edits that could change those values restart the game.
- **Other edits to the game's crate restart it in place**, if its app names the function that
  builds it (`App::hot`).
  - A patch carries them all. The reason they restart instead is subsecond's one rule: no value old
    code laid out may reach new code.
  - A type keeps its `TypeId` as its fields change, so nothing would catch a breach of that rule.
  - A restart in place runs these steps, in the same process, window and connections:
    1. The game snapshots its world with the code it runs.
    2. It ends its layers and drops everything the run held, including the renderer and egui's
       state.
    3. The patch applies.
    4. The game builds itself again with the patch's code.
    5. The snapshot restores.
  - An embedded run restarts in place too, so the editor's game takes a type edit in a patch's
    time. Its tool's connections, the view's memory and the viewport the tool set stay.
  - A patch holds its own copies of the crate's statics, which start over.
  - A restart in place takes a patch's build plus a tenth of a second. A rebuild takes seconds, and
    macOS scans each new executable.
  - Patches stay against the build, and each carries every edit since the build.
  - Each patch also maps where the last restart in place's patch put each function. The layers
    that patch built call those functions.
    - The engine maps the functions the build has.
    - On macOS, gg's own patches map the rest by name, such as a layer type that restart added.
      They find them from where the game says it loaded that patch.
    - dx's patches can't map them. So on Linux and Windows, such a layer takes later edits only by
      restarting in place again.
  - `gg run` compares later edits with the sources that restart built.
  - A new process runs the build's layouts again. So after a crash or a hang, the game is rebuilt
    before its snapshot restores.
  - A process keeps its patch libraries and jump tables because callbacks can still run their code.
    Before a patch would exceed 256 libraries across the run's processes, gg rebuilds from a
    snapshot. gg removes old libraries after the processes that loaded them have ended.
- **Lockstep peers restart in place together.** A restart reaches them like a patch does.
  - The restart is numbered and falls due before the tick the host picks. That tick waits for it on
    both peers.
  - Each peer snapshots the world the previous tick left, restarts into its own snapshot, and runs
    that tick. Both restore from the same text, so they hash alike.
  - The session stays, with its link, except its world copies, which the old code laid out.
  - The host keeps its scenes as edited beside the copy that plays. The authors' logs start afresh
    on both peers.
  - Both go on with what their prefabs held, whatever the files hold now, and also where one doesn't
    load (`asset.prefab_changed`). So no instance changes on one peer alone, and a save writes none
    of its values as its own.
  - A desync on a tick whose copy went can't name its field (`net.desync_unnamed`).
  - Rollback peers rebuild instead, because either peer may have run past that tick on predictions.
  - Servers, clients, and recorded and sync-tested runs rebuild too.
- **The rest rebuilds** and restarts the game from a snapshot taken just before, as the table says.
  - A game's flags refuse a restart in place for rollback peers, for example.
  - A restore matches changed components by field name. A new field takes its default.
  - subsecond patches only the binary's crate. So a game's crate is a binary with no library.
  - The crate's statics start over at each patch. So a game keeps its state in the world.
  - An edit to code only `attach` reaches is patched. Restarts start from snapshots, so the edit
    shows only once `gg rebuild --fresh` starts the game afresh.
  - `gg run` compares that `attach` code with the build that built the world. So the game warns of
    each such edit once (`gg.attach_changed`).
  - `gg run` watches what Cargo lists in the build's dep-info. Before building, it checks the
    last build's inputs and literal includes. A patch that changes the files rustc embeds triggers
    a rebuild so Cargo lists the new inputs too.
  - Each full scan checks the contents of game modules and embedded files up to 1 MiB each.
    Larger inputs use metadata so checking a large `include_bytes!` doesn't block the supervisor.
- **gg builds patchable executables and patches itself on macOS.** Linux and Windows still run dx.
  - For a base build, gg runs `cargo rustc` in `target/debug` with itself as the binary crate's
    wrapper and linker, then links the fat executable against a cached archive of its dependencies'
    Rust objects. That avoids dx's ~2.1 s of stages and shares Cargo's cache with `cargo check` and
    `cargo test`.
  - For a patch, gg runs rustc as the build recorded, with gg as the linker to take the link's
    arguments. Then gg links the patch and makes subsecond's jump table.
  - gg reads the executable's symbols once a build. `dx tools hotpatch` pays about 0.35 s a patch
    to start, load cargo's metadata and read the symbols again.
  - gg also reads the last restart in place's patch's symbols once, to map its functions.
  - Linux and Windows use `dx` for ELF and PE. CI runs the [live edit test](tools/gg/tests/hotpatch.rs)
    on Linux x86-64 with Vulkan. On macOS, Windows and Linux ARM64 a
    [smaller test](tools/gg/src/dx/live.rs) loads two patches without Vulkan.
- **Luau runs in every build, for mods and quick scripts.** Players install sandboxed mods.
  Quests, dialogue and level events reload in milliseconds.
  - A script file declares one component, its fields and a tick per entity, like a native `Script`
    does. Adding the component attaches the script. Its `added` and `removed` run as it comes to an
    entity and after the component leaves; the world keeps what they await, so rollback and
    joiners run them alike.
  - Rust code and scripts send events to entities (`World::send`, `gg.send`). Scripts'
    `received` hook gets each in the tick after, so the order scripts run in doesn't change what
    they receive. An event sent with a delay waits in the world (`World::send_after`), so a timer
    is an event a script sends itself.
  - Scripts hear what factories and colonies did, as events: `crafted`, `arrived` and `job_done`
    hooks run in the tick after, in the order the systems ran. The world records them as a saved
    resource only once a script that hears has run, so other worlds pay nothing. A happening is an
    entity and a number, so hearing allocates no table.
  - Scripts keep what outlives a scene or a run as saves (`gg.save`). The world holds them as a
    saved resource, and the run writes them to the player's data folder once the tick has run. A
    recording holds the saves its run started with, so a replay reads no disk.
  - A run whose world a lockstep host or a server sent writes no saves for the rest of the run.
    Its world's saves are the other run's, and the player's own file stays as it was.
  - Script state is numbers, bools, vectors, entities and strings, and scripts reach Rust's
    strings and fieldless enums by name. Declared rotations, colors and lists wait until a game
    needs them.
  - A game loads a folder of scripts, so a script added there loads as it's saved, without Rust.
  - Scripts reach Rust components through reflection, without hand-written bindings.
  - What scripts can use is in [docs/LUAU.md](docs/LUAU.md). Their rules are on
    [`Scripts`](crates/gg-engine/src/luau/mod.rs).
  - The rules follow from the simulation's rules:
    - A tick changes the world at once, drawing IDs and slots from the world. So a spawn gives the
      same entity on every peer, in a replay and in rollback.
    - A chunk runs again when a lockstep joiner or a restored run loads it. So a chunk changes
      nothing (`script.loading`) and keeps no state (`script.state`). A script's state is its
      components.
    - Scripts run alike everywhere. They use libm's math, for `^` too, and garbage collection at
      set points instead of by the clock. Every build has the same bytecode, with Luau's full debug
      information.
    - A budget of interrupts per call fails a loop that never ends, alike on every peer. Otherwise
      the loop would hang the game, which `gg run` would restart into. Luau's own work and a
      library call pay from it for their work as the work grows, and an engine call for its
      arguments and what it reads of the world, by their sizes ([Technology](#technology)), except
      where
      [DEFECTS.md](docs/DEFECTS.md)'s Scripts says. So a loop of calls on long strings or tables
      fails alike, and a call that does little fits.
    - A call into a game's script has 64 times the budget of a mod's whole tick, because a game's
      own work is as large as its world. It also has a most of calls, returns and loop turns, so its
      endless loop fails as soon as a mod's.
    - A game's VM and a load of mods have separate 1 GiB limits. A mod's share follows accepted
      load order ([the sandbox](docs/LUAU.md#the-sandbox)). A joiner and a replay see that order,
      even when they never see the mods refused along the way.
    - Ticks don't allocate, except for a string or table Rust gives a script, such as a text
      field's read. Under the memory limit, mlua makes each in a protected call, whose garbage the
      set points collect.
  - Luau doesn't guard against crafted bytecode. So mods ship as source, and only a game's own
    packages hold bytecode.
- **Scripts are debugged where they run**, through the tool API's `debug`, with Luau's own hooks:
  breakpoints, a pause and steps.
  - A stop holds the main thread inside the tick. The frames and the main thread's requests wait.
    The connections' threads answer the debugger meanwhile.
  - `ping` reports the stop. So `gg run` neither treats the game as hung nor snapshots it.
  - If no `debug` request asks about a stop for two minutes, the game goes on with every breakpoint
    cleared. The stop's client may have ended.
  - A stop changes nothing in the world. A recording replays across one, and a lockstep peer waits
    like it does for a slow peer.
- **Mods are scripts a player installs**, as Luau source beside a manifest, `mod.ron`.
  - Each mod runs in its own VM. The VM is kept to:
    - the capabilities the mod asks for, which the game must grant;
    - a memory limit;
    - an interrupt budget per tick, and one for each stage of its load;
    - a deadline by the clock for its calls in a tick;
    - 512 entities spawned a tick (`mod.spawns`);
    - a print rate;
    - what its scripts add to the world ([Trust](#trust)).
  - A load's limits on mods, files and bytes, and its reruns after a refusal, are on
    [`Mods`](crates/gg-engine/src/luau/mods.rs). A refusal runs the load again without the mod, so
    broken mods don't take working ones down.
  - A refused mod's component types leave the world. So the run's mods and data are what a load of
    those mods alone gives a replay.
  - A refused mod warns, and the game runs without it. A restored run instead loads it as its
    snapshot held it, or all the mods so where it fails beside the others' files. A mistake in a
    mod's file must not take the mod's components from the world, and from the scene at its next
    save.
  - A mod past its deadline is off for the run (`mod.deadline`): its calls end there, and its hooks
    run no more.
    - Its texts, types, components and data stay. So nothing is torn out of the world, and other
      runs' checks of the run's mods and data still pass.
    - The deadline ends what the budget misses. The budget stays, because it alone fails a script
      alike on every peer.
    - A load has no deadline, because a joiner must load the mods its host did. The watchdog guards
      loads ([Trust](#trust)).
    - Replays and SyncTests have none, because their ticks must go as they went.
  - A game registers its component types before it loads mods, which may take any free name
    (`ecs.registered_late`).
  - Mods go whole into snapshots and recordings. So a lockstep joiner runs its host's mods, and a
    replay runs its recording's.
  - Mods load in two stages, as Factorio's do. Load order is dependencies first, then names.
    - **Data.** Every mod's data scripts run in one VM, in load order, filling `data.raw` with
      prototypes: items, recipes, machines and the game's own kinds. A later mod changes what
      earlier ones left. What's left is frozen as the run's `Data`, ordered by name, so Rust and
      scripts read it alike everywhere.
    - **Control.** Each mod's scripts then load in its own VM, reading the data.
  - Data is not world state. A snapshot or recording carries the mods' text, and the data stage
    runs again from it, so data is never saved apart from the mods that made it.
  - The data's digest goes in each hello, beside the build. A host refuses a peer whose data
    differs, as it refuses another build: the peers' mods differ in what things are, not only in
    what scripts do. So a joiner needs mods declaring its host's data installed. Data of no mod is
    named `-`, so a joiner whose mods only control still joins and runs its host's mods, as
    before.
  - A mod reaches factories and colonies only through the types it's granted. A `crafted`,
    `arrived` or `job_done` hook runs only with `read` of `Machine`, `Belt` or `Job`, so a mod's
    own component put on a machine tells it nothing it couldn't read. Each call needs `read` or
    `write` of the type it reaches, and `gg.cancel_job`, which despawns, `write` of each type its
    entity holds.
  - The data stage reaches no world and is granted nothing. Reading data needs no capability:
    prototypes describe kinds of things, not entities, so a mod learns nothing it couldn't read in
    other mods' files.
  - **What it costs** is measured by the mods probe
    ([probe.rs](crates/gg-engine/src/luau/probe.rs)).
  - [`Mods`](crates/gg-engine/src/luau/mods.rs) has the layout, limits and refusals.

## Agents and tools

Agents work on a game the way people do, through the same interfaces. Nothing a person can do in
the editor is out of an agent's reach. The editor is one more client, with no ability an agent
lacks.

### The tool API

A development build serves the tool API on the loopback. The API is lines of JSON over TCP, at a
port the OS picks. Clients can:

- query and edit the world, and play, stop and step it;
- open and save the [open scene](#project-state);
- capture and share the view, and read UIs' layouts as data;
- send input, snapshot, patch code, debug scripts and follow the log.

[gg-api](crates/gg-api/src/lib.rs) owns the protocol, and each method's answer, limits and codes.
[The server](crates/gg-engine/src/api/server.rs) says how a game answers.

- **Trust.** Only the user's own processes can reach the game.
  - A run writes a session file beside its executable, holding its port and a token. Only the user
    can read the file.
  - A connection opens with a mutual challenge: each side proves it holds the token with
    HMAC-SHA-256 over both sides' nonces. The token never crosses the socket.
  - The client sends nothing more until the game has proved itself. So a process that takes a
    crashed game's port gets neither the token nor a request.
  - Proofs are compared in constant time.
  - A `hello` can limit its connection to some capabilities. A request outside them fails with
    `api.ungranted`.
  - The limit restrains only a client that can't read the session file, such as a sandboxed agent.
    Any process that can read the file can do everything.
  - A trusted launcher can set `gg mcp --profile` for a client that can't run its own commands.
    `gg help mcp` lists the profiles. The server lists tools by grant and checks calls separately.
  - gg's `--grant` also limits the tools gg answers itself that change a run, with
    `api.ungranted`. `rebuild`, `hold` and `release` need `patch`. `rebuild --fresh --discard`
    needs `scene` too, like a game's `scene` that discards unsaved edits. `quit` of a run without a
    game needs `quit`. `art` runs Python as the user, so `gg mcp --grant` refuses it.
- **Revisions.** The session file and `prove`'s answer name the protocol's revision, gg-api's
  `PROTOCOL`.
  - Requests are strict: a game refuses a method or field its engine doesn't know, so an agent's
    typo is never read as a default. Answers and the session file are lenient.
  - So `PROTOCOL` is bumped by hand at each change one side would refuse or misread, a method or
    request field added included. Its docs list them.
  - `gg` warns of a game whose revision isn't its own (`gg.protocol`). A game built against another
    engine may have one. A client adds both revisions to a refusal of what the game doesn't know.
  - The revision is a number, not the engine's commit. A commit would rebuild games and `gg` at
    every commit, and `gg` would warn of every game running across one.
- **Who answers.** Each connection's thread answers some requests itself, and the main loop answers
  the rest.
  - Each connection's thread reads at most `MOST_IN_FLIGHT` requests ahead of its answers. So TCP
    holds back a client that sends too fast, and the game doesn't buffer it.
  - The thread answers `ping`, `logs`, `note` and `debug` itself. So a tool can tell a hung game
    from a busy or paused one.
  - The main loop answers the rest as a frame starts, before its ticks. It answers only requests
    that came before the frame, so clients can't stall it.
  - The run's first frame answers none. So a read straight after a restart shows what the layers'
    first update made of the restored world.
- **Play and stop.** `play` runs a copy of the world, and `stop` returns to the world as edited.
  - Stopped (`stop`, or `--stopped`), no tick runs. The world is the world as edited. Only authors'
    edits, scene files' saves, and the open scene's New and Open change it.
  - `play` runs a copy. Until `stop`, it holds aside the world as edited, its scene files, authors'
    logs, and what the layers queued for its next tick. So two plays of one world, given the same
    inputs, go alike. Only the scripts' saves outlast the copy, in a run that writes their file.
  - A project's game that can stop starts so, playing a copy of the world its layers attached. So
    a scene save writes what authors made, not what play did.
  - Authors' edits and scene files' saves pass through to the world as edited, by ID, as the copy's
    log applied them. They do so on the host of a session the copy's game started, at the tick that
    applies them.
  - A gesture on a tile map's rows, such as a stroke of the editor's Paint or a row typed in the
    Inspector, passes only the tiles it changed. So craters dug in play stay the copy's.
    [`Apply`](crates/gg-api/src/world.rs) says how they are compared. A stroke changes only its own
    tiles in the copy too, so craters dug as it goes on stay.
  - A reparent in place keeps the entity's place in each world by that world's own transforms. So
    what the copy's ticks moved stays out of the scene.
  - The copy plays with copies of the authors' logs. So its undo steps on into edits made before
    `play`. An undo passes through only where both logs would step the same edit.
  - The world as edited refuses edits of what the copy's ticks made (`play.not_kept`).
  - Once the copy's ticks change scene, edits go to the scene that plays. Each scene edited so, of
    those in the project's scenes folders, has a
    [world of its own](crates/gg-engine/src/layer/kept.rs), made of its file's text, which never
    ticks. An edit of any other scene isn't kept (`play.not_kept`).
    - Those edits outlast the copy as that scene's unsaved edits, and a restart keeps them.
    - The copy shows a scene as edited whenever it changes to it. So a level that restarts keeps an
      author's change.
    - Once a lockstep joiner has the host's world, a scene plays as its file has it
      (`scene.as_saved`). The joiner has only the file, so the peers' worlds would part otherwise.
      The host's save brings the edits to both, in the scene as it plays.
    - A stop brings back the open scene. The view and `undo` stay with it. Opening another scene
      shows its edits and its authors' history.
  - An edit `play` marks (`gg set --play`) changes only the copy, like ticks do. So a test's setup
    stays out of the scene file.
    - The copy's log marks the edit's place, so the copy's undo passes nothing through either.
    - The edit is refused while stopped, because no copy plays.
  - Paused frames draw the world as the last tick left it. So a capture shows what a query reads.
  - Recorded runs and lockstep peers refuse `stop` (`api.no_stop`). `stop` replaces the world and
    takes ticks back, which neither a replay nor the other peer could follow.
- **Testing a field change.** Local tools can compare a trial with the world as edited.
  - `explain` reads both worlds by entity ID. The scene location comes from the last applied text.
    A game can declare where it uses a field through `Context::describe_field`.
  - A paused step or hold can lend a sampler to the tick thread with the world. The sampler
    reads resolved scalar fields after each tick and can end a batch early.
  - A guarded set checks both targets between ticks before applying the edit. A play-only trial
    checks just the playing copy. The [protocol](crates/gg-api/src/world.rs) defines the guards.
- **Concurrent edits.** The editor and tools read a value and its world revision together.
  - The revision changes with the world, code and edits. Ticks and the viewport advance separately.
    Each [frame](crates/gg-api/src/drawn.rs) carries the readings at handoff to the renderer.
  - Local edits can require the revision read. An Inspector drag follows only its own accepted
    edits. A conflict ends the drag and the Inspector reads again.
  - A preview applies a batch to private copies with the assets already loaded. It leaves the
    worlds and undo logs alone. An accepted edit still needs a scene save to reach disk.
- **Checking a change.** The CLI and MCP run the same bounded [scenarios](tools/gg/src/scenario.rs).
  A game keeps its checks in `scenarios/`. Each names an effect and stops at the first unverified step.
  - One connection follows one run. A paused UI case checks the scene, edit revision, tick and
    delivered button event. It never repeats an unanswered input or resets the game.
  - A recipe's inputs identify its publication. The stamp and output files must agree. The texture
    loader identifies the exact PNG or JPEG bytes it accepted, including after a reload.
  - Each peer compares hashes after both inputs settle. A gap or resync ends the continuous
    range. The most recent disagreement survives recovery so a later poll can still report it.
  - A scoped wait checks one condition without reading through an author's reload and log history.
    The [command reference](tools/gg/src/help.rs) describes each condition's limits.
- **The view** is shared through memory the client makes: a triple buffer neither end waits on.
  - The view isn't shared through the game's window. Only Windows and X11 let a process embed
    another's window, and the embedding process can't draw over it.
  - An embedded run (`--embedded`) renders at the client's size. It renders a frame once the client
    has taken the last one, and no faster than the viewport's cap.
  - The memory's header carries the client's scale, which an embedded run sizes its points by. It
    also carries the game's count of its asset database's changes. The editor lists the assets only
    once the count moves, because a listing reads the whole database on the game's main thread.
  - Each frame in the memory says whether the game was paused or stopped as it handed the frame
    off, and in which of its frames. The editor's title bar follows another client's `play`, `stop`
    and `pause` by it within a frame. Of a frame and an answer, it takes the later.
  - The editor takes one frame per display refresh by default (`App::embeds_game`). The editor's
    game limit sets the cap.
  - Clients share one viewport, part by part. The last setter of each part wins. The parts are:
    viewpoint, outline, grid, colliders, the view mode (what shows in place of the light), passes
    left out, the cap, and the render scale.
  - Any run takes the render scale. The editor's title bar sets the game's render scale, like
    games' settings menus set their players' render scale.
  - Extraction drops a pass left out. So the world is unchanged, and the renderer has nothing to
    skip.
  - Each frame carries its viewpoint and the viewport's revision, so what a client draws over it
    lines up. Each frame also carries the game's last frame times, for the client's Performance panel.
- **Captures** show the view as shown.
  - When only one pixel is requested, the frame reads back one texel and reports the view's
    dimensions. A film, a shared frame or several captures need the whole image.
  - On request, a capture shows the view as the game shows it alone, or shows a part of shading in
    place of the light. These captures come from frames that aren't shared, so the user's view
    doesn't change.
  - `frames` captures frames in a row along a scripted path, to see how the view settles or
    shimmers.

### Clients

- **`gg`** ([main.rs](tools/gg/src/main.rs)) builds and runs games, talks to them, runs headless
  checks and makes games. Its results are machine-readable, except `gg help`'s and `gg api`'s text.
  - Inside a project, `gg` builds the project's game. It reaches only runs whose session files name
    its manifest.
  - `gg mcp` gives agents that speak MCP the same reach. It connects afresh at each call, so it
    reaches a restarted game.
  - Each MCP session gets its own author name. CLI calls share `gg`. Both accept `--agent`
    or `GG_AGENT` to reuse a name across processes. The option takes precedence.
  - Each name has its own undo history, unanswered change for `retry` and place in `wait`'s
    reloads and logs. Grants still control permissions.
  - `gg mcp`'s tools load into every agent's context, so their descriptions say only what each
    does and when to call it. The reference, each answer's fields and failures, is `gg help`'s,
    which the `help` tool answers. Its instructions stay under 2 KB: Claude Code cuts them at about
    4 KB.
  - On Windows, `gg mcp` and `gg run` move their executable aside to `gg-running-<pid>.exe` and
    leave a copy at its path, so cargo can rebuild gg while they run. Windows won't replace a
    running executable, but lets it be renamed.
- **`gg run`** ([run.rs](tools/gg/src/run.rs)) supervises one game.
  - It runs a copy of the executable, so the game can build meanwhile.
  - It patches or rebuilds the game as its code changes ([Game code](#game-code)).
  - It snapshots the game every 5 seconds, or as often as `--snapshot` says.
  - It starts the game again from the last snapshot after a crash, a hang or a rebuild. The next
    `gg wait` reports a crash or hang with its first error and how old the snapshot was.
    - Each successful nonempty `set` or `apply` has a number within its process. The reply names
      both as `edit` and `pid`. The game logs the number before replying.
    - A snapshot records the last accepted number when it copies the world. Only a successful
      write logs that number. So edits during the write still appear in `edits_at_risk`.
    - The report gives the range since the supervisor's snapshot and up to 20 recent edits
      per process. A saved or undone edit can appear too. Nothing replays these edits.
  - After a rebuild each peer saves its final snapshot and holds its frame. Only when all saves
    succeed does gg ask each peer to quit on the same connection. A disconnect or timeout
    releases a held frame. A failed save leaves the games running.
    - A fresh start checks every final snapshot for unsaved edits. Only an explicit discard
      skips the saves and the check.
    - A command waiting on a process follows its peer through the same supervisor's run file.
  - An embedded game reports unsaved edits as it takes its final snapshot. If the editor ends
    without discarding them, gg keeps that snapshot separately from every unanswered recovery.
    - Each launch without `--restore` offers the recoveries newest first. Recover preserves edits
      made while the prompt was open. Discard removes only the selected snapshot.
    - A selected snapshot stays until the restored game serves and its run ends cleanly.
    - `gg quit` on a run that waits without a game keeps unsaved edits the same way.
    - A killed run leaves its last snapshot, which says whether it holds unsaved edits, or a scene
      whose file no longer loads, as after a prefab's file changed. The next run offers it too if
      it does, in place of the one that a killed run left before.
  - It holds a restart in place while the game's window is minimized, because the game restarts
    only between frames. A rebuild would reopen the window.
  - `--supervised` ends each game when gg ends, however gg ends. A game that doesn't end cleanly
    within 3 s, such as a hung one, ends at once.

### Headless runs

Every app runs without a window (`--headless`). `--frames N` ends the run after N frames, with a
status:

| Status | Meaning |
| --- | --- |
| 0 | A clean run |
| 1 | An error or any validation message |
| 2 | Bad arguments |

Dedicated servers, CI and agents checking their work run this way. Rendering checks render
offscreen. Simulation-only runs need no GPU. A run embedded in a tool renders offscreen in real
time.

### Art

Agents make a game's art the way they make its code: from source in the game's repository,
rebuilt on save. The engine's own modeler makes models from text, and its baker draws sprites of
them. Pixel art is text too, and the Craft apps make flat art. `gg art` drives them all, from a shell or through `gg mcp`.

| Part | Where | Language |
|---|---|---|
| Recipes and stamps, glTF lint, views, pixel art and its rules, the Craft apps' client | `tools/art` | Rust |
| `.model` files: shapes, meshing, paint, bones, clips, ground that joins, checks | [`gg-model`](crates/gg-model/src/lib.rs) | Rust |
| The Luau that makes them, and the model an engine reads | gg-engine's [`luau/modeler.rs`](crates/gg-engine/src/luau/modeler.rs) and [`modeler.rs`](crates/gg-engine/src/modeler.rs) | Rust |
| Looks, and sheets' descriptions (`.sheet`) | gg-api | Rust |
| Sprite sheets of models: drawing, framing, maps, packing | gg-engine's [`bake.rs`](crates/gg-engine/src/bake.rs) | Rust |

- **One look per game.** A look (`looks/<name>.ron`) is the style every sprite is drawn in, so sheets
  made apart match. It's the camera (pitch, yaw, whether height is stretched to square tiles, pixels
  per metre, directions, where row 0 faces), the key light's direction, the `studio` light, the `ink`
  and the `palette`.
  - The baker and the game's camera both read it, so a sprite lands on the pixels its model would.
  - `oblique` is the top-down view: yaw 0, pitch 45°, height stretched by √2. A metre of height
    is as tall as a metre of ground is deep, so screen y is −(y + z).
  - `side` is a platformer's view: pitch 0, its sprites the models as made, lit by a studio.
  - Styles have looks of their own: `flat`, `toy` from above, `toy_ground` for its floors without a
    line, `toy_side`, `hd2d` for its people, and `real` for grounds. A project's own look of the same name wins.
  - **The studio's light is painted into the colors**, by its `amount`. It gives sprites form in a game
    that lights them little or not at all, as most 2D games do. The maps still let the game's own
    lights shade them on top. Without a studio, colors are the materials' own.
  - The studio is a sky of broad lamps that paths traced through the models find, 768 a pixel. So
    shadows are soft, light bounces, and a flame lights its own wax. It's the renderer's path tracer,
    so no second renderer.
  - **Ink** is a line round the silhouette, outside it, and along folds of the surface.
- **A `.model` file is a model format, not a tool's source.** It's Luau that returns shapes, bones and
  clips, and the one reader of models takes it as it takes glTF. So a game loads it, hot reload
  follows it and its modules, the cooker packs what it makes, and the baker draws it. Nothing is
  exported or committed twice.
  - The VM is the engine's Luau with libm's math, a set seed and a budget, and no world. So a file
    gives the same model on every platform. Shipped games hold models cooked, and run none of it.
  - Each error names its line and what would do, because the artist is mostly an agent. The line is
    the model's own where a module's or the engine's function was called, then the module's.
- **Shapes are distance functions, meshed by dual contouring.** They blend, cut and repeat, and carry
  their paint, surface and bones through every operation.
  - A vertex goes where the surface's planes in its cell meet, so edges stay sharp at any step.
  - A wall thinner than a step has a vertex on each side of it in a cell, so it's whole at any step.
  - Shapes that melt by one reach are one join, whatever their order. A shape nests at most 400 deep,
    which is what a thread's stack holds.
  - Space is a tree of blocks. Each keeps only the shapes that its bounds say can matter there, so
    400 shingles cost little more than a few.
  - Where shapes melt together, so do their colors and their pull on bones. Where they meet in a
    crease, the colors meet in a line.
  - The baker asks for a step a pixel, and a game for a 110th of the model's length, as far as what
    shows of it reaches. A part with something thinner gets a finer step by itself, as long as that
    costs little. A mesh that still misses some of a shape says how much, by line.
  - A game's mesh then sheds the triangles its flat sides don't need, staying within 0.06 of a step
    of the shapes. A bake keeps them, because it draws each pose once.
  - A game's part whose faces are all flat takes no grid: it's meshed as those faces, split only where
    another face, a hard spot or a ramp's end crosses them. Blends, noise, soft spots and several bones
    need the grid. A bake does so only for a part given in `facets`, `sides` or a `shading`, so that
    other sheets stay as they are.
  - Colors are by vertex, with no UV maps or textures. A 3D ground too large for that takes its textures
    from a bake: a `gg.floor` seen straight down, whose colors, normals and surface a text glTF names.
    The showcase's desert does ([`ground.gltf`](games/showcase/models/world/ground.gltf)). A model's levels of detail come from the
    engine's own simplifier, as a glTF model's do. A level's error counts how far normals, texture
    coordinates, colors and joints stray, not places alone. So a wall keeps its shading, a belt stays
    sharp and a robe bends right from afar.
- **Bones move along the model's axes, and limbs may reach.** A bone's `to` puts its end at a point,
  and it and its parent bend there. So a planted foot stays planted, which turns alone never manage.
  A mirrored clip makes a walk's second half from its first.
  - A bone may `aim` a way in the model instead, whatever its parent does and however it rests. So one
    clip fits any proportions.
  - A `loose` bone takes no poses. It's a damped spring, stepped as a clip is sampled and settled over a
    loop's rounds, blown by the clip's `speed`. So a cape or a tail moves in clips that never heard of it.
- **Bodies are Luau in the engine, on the modeler's own functions.** `gg.biped`, `gg.quadruped`,
  `gg.flyer`, `gg.crawler`, `gg.blob` and `gg.serpent` ([bodies](crates/gg-engine/src/luau/bodies)) each
  give shapes, bones and clips made for the proportions asked.
  - A clip is a function of the body's measures, not keys moved over from another skeleton. Lengths are
    shares of a leg, and time goes by the root of its length, as a pendulum's does. So feet hold the
    ground on every body, and a test checks that they do at the farthest settings.
  - Bodies of a kind have the same bones and clips. A state machine, a script or a weapon's bone made
    for one works for all.
  - Clothes are the body's parts grown and melted together. So they carry its bones and fit any
    proportions. What they cover is left out of the mesh, because it would show through at a bend.
    Sleeves and trouser legs are surfaces of their own (`Shape::apart`), because one surface would
    tear between limbs that touch at rest.
  - A tool shows in its own clips and not in the rest, where its bone is a thousandth of its size. So
    whatever plays the clips shows it right. It counts for nothing at rest, and what it lies over stays.
  - A file runs only the clips it asks for. Bones that never move or change size have no channel.
- **What an artist can't see is told.** The mesher knows what each line of a file made. So it names
  the line whose shape hides inside another, floats, sinks or is too thin to mesh. It counts the
  triangles a game draws by line, and names the costliest of a model over 50,000.
- **The engine's own renderer draws every sheet.** So a sheet's colors, normals and surface are what the
  engine's materials make of the model, with no second renderer to keep in step.
- **Recipes run no modeling app.** Models as text mesh in a fraction of a second, for many agents at
  once, which an app's start, bakes and exports don't allow. A model made elsewhere is taken as glTF.
- **The baker draws in the look.** `gg art bake` and a recipe's bake call it through the cooker.
  - **The square stretch.** A look's stretched height is drawn at one scale both ways, then
    averaged down across. So normals stay true, and only the pixels stretch.
  - **Framing.** A tile frame cuts every cell to the tile's ground square, seen in the look, plus
    whatever rises above it; things on a tile line up with no offset. A pivot frame fits the
    models round their origin at the look's pixels per metre, so sprites of one look share a
    scale. Without pixels per metre, a pivot frame fits the cell. In a level view, a tile's square is a
    wall's and stands on the origin. A strip frame is a backdrop's layer: a cell as wide as it
    repeats, where what crosses one side comes in at the other.
  - **A model's cells are its own.** Each is drawn in a window that holds that model's motion facing one
    way, on the pixels it covers in the sheet's shared cell, then laid there. So its cells depend on
    its files and the bake's settings, and not on the models beside it, except for the brightest
    emission, and the scale where none is given.
  - **An edit draws one file again.** A bake keeps each file's cells and findings in `target/gg/bakes`, by
    the SHA-256 of all they're made from: every file it reads, the palette, the settings and the
    cooker's executable ([kept.rs](crates/gg-engine/src/bake/kept.rs)). A set's pieces are one file's.
    A bake then runs each file's Luau, to learn what it reads, and meshes and draws only what changed.
  - **A bake packs each pose whole**, with no levels of detail or meshlets, since it draws each once.
    `gg art` runs the cooker optimized.
  - **Clips.** A model with clips is a cell a frame, clip by clip, edge to edge for a `Flipbook`. Skins
    are posed on the CPU, because every pose frames the cell. A clip that ends where it starts loops
    and leaves out its last pose. A `.model` file says so itself, because a blow ends as it started and
    plays once. The sheet's description names each clip, with the speed a walk goes at. A recipe names
    the clips it bakes, one at its own rate as `idle@12`, since a plain breath needs fewer cells.
  - **Directions.** A sprite's row 0 faces +X, as a turning sprite's rows count from there. A
    tile's piece belongs to the grid, so its row 0 is the model as made, front to −Y, and later
    rows turn it from there. The sheet's `front` says where row 0 faces.
  - **Shadow.** The key light squashes each model onto the ground. The map is black, its alpha
    the shadow's coverage, so the game draws it under the sprite at any strength. A light below
    the horizon draws none.
  - **Glow.** Emission alone, divided by the brightest emission of the bake, sRGB-encoded. The
    sheet's description says what 255 stands for.
  - **Tint.** White where a material's glTF name ends `_tint`, any case, else clear. The game
    multiplies those pixels by a team's or a dye's color.
  - **Packing and description.** A model is a column of cells, a cell per direction. Gutters round
    each cell repeat its edge pixels in every map, so mipmaps and a linear sampler don't bleed.
    `<name>.sheet` (RON) beside the PNGs describes the sheet ([`Sheet`](crates/gg-api/src/sheet.rs)).
    The size limits are on [`bake`](crates/gg-engine/src/bake.rs).
- **Soft edges draw without rims.** A PNG's transparent pixels hold the black or white that its tool
  left there, and a linear filter mixes colors before alpha weighs them.
  - So a load, and the cooker, give the transparent pixels within 4 of a visible one its color, in
    each mip level (`clear_rims`). Alpha and visible pixels don't change, nor does the file.
  - It's done to sheets, to other textures drawn as colors whose ID files don't say `exact`, and to a
    model's image that shows by its own alpha alone. Maps and opaque materials' colors stay as they
    are.
  - Multiplying colors by alpha instead would change what each shader that samples them must do, a
    game's own included.
- **Finished sheets are trimmed.** A cell is as large as the largest pose in its sheet, so most of an
  even sheet is empty. The last step of a recipe, a plain `gg art bake` and a plain `gg art draw` cuts
  the PNGs down to the boxes of the cells where something shows
  ([`trim.rs`](tools/art/src/trim.rs)). It halves the showcase's sheets.
  - **The even grid stays the sheet's layout.** Its size, cells, clips and pivots, a sprite's `rect`, a
    texture's size and hitboxes all mean the even sheet, so no scene, script or hash knows.
  - The description's `packed` says where the PNGs hold each cell. Every map is trimmed alike.
  - `Draws` turns each sprite and emitter's cell into the box its texture holds, a smaller square in
    the same place ([`packed_sheets.rs`](crates/gg-renderer/src/packed_sheets.rs)). So everything that
    draws a sprite gets it, and none can miss it. A texture that isn't trimmed costs a branch.
  - The view shows the same to within rounding, at the even sheet's own mips. An even sheet of an odd
    size has slightly uneven mips, which trimming mends.
  - Tiles keep their whole ground square, by which they join. Small sheets, single cells, strips and
    full tiles stay even, so what shows a texture whole, as a model or a UI's mask does, never meets a
    trimmed one.
  - Every tool that reads a sheet's PNG gets its even grid back, so passes, views and comparisons know
    nothing of it.
- **The engine draws a baked sheet by its description.** A texture loaded with a `.sheet` beside
  it loads the normal and surface maps it names. A tile map's or tile world's sheet then needs no
  `columns` or `rows`.
  - Its cells lie inside their gutters, counted row by row of the sheet's grid.
  - A `SheetClip` sizes its entity for the cell inside its gutter, and has its `Flipbook` show that.
    A `Flipbook` alone cuts its texture evenly, gutters and all.
  - Each stands where its pivot says: a tile's piece has its ground square on its tile or corner,
    and what rises above stands over the rows behind. So tiles draw nearest last, row by row,
    across a tile world's chunks.
  - A ground's piece, and an object's `under` tile, draw their ground square alone. Nothing
    rises above them, and pieces whose squares ended inside their sprites would leave a line of
    pixels between rows wherever a pixel's centre fell on a square's edge.
  - Its sprites are lit, by the frame's lights, through its normal and surface maps.
  - [`World::baked`](crates/gg-sim/src/animation/baked.rs) gives what shows a model or clip by name.
    Its entity keeps the name, in a `SheetClip`, and each tick finds the cells under it. So a scene,
    a script or `gg set` changes a clip by its name, and a sheet baked again plays on, in a running
    game and in one restored from a snapshot.
  - [`Gait`](crates/gg-sim/src/animation/gait.rs) on what moves has its character stand, walk, run,
    jump, fall or fly by itself, facing the way it goes, its stride as fast as it goes within limits.
    It goes by the entity's own movement, so whatever moves it needs no code for its picture: an
    agent, a colonist, a motor, a script or a tween. It finds clips by the names the ready bodies use.
    A colonist's shows its load and its work too: the job says which clip, so one body does any work.
  - Flat maps viewed straight down can filter across tile edges. Without TAA or scene lights,
    opaque samples share a pixel by coverage. Bright steps fade over a wider area. Filters follow
    neighbors across chunks and stay inside each cell on the sheet
    ([`Draws::fill_tiles`](crates/gg-renderer/src/draws.rs)).
  - Packages cook the description into what the engine draws by, since shipping builds read no
    gg-api format.
- **Styles are kits in the engine, so any game has them with nothing copied.** There are seven. `gg.flat`, `gg.toys`, `gg.people`,
  `gg.beasts` and `gg.diorama` are Luau that a `.model` file names, and `gg:tiny`, `gg:onebit` and `gg:hd2d` are kits that a
  `.px` file `uses`.
  - `gg.toys` holds every ramp by name, so a color is the same in a prop, a person and a beast. The look's
    `palette` comes before the kits' own colors, so a game's look repaints all of them.
  - A person's head and face are settings, and hats and hair are made round whatever head it has. So a
    game's people can have a look of their own on the kit's bones, clips and clothes.
  - `gg.motion` and a biped's `pose` and `cells` are how a game writes clips of its own on a ready body.
  - A mistake in what they're given is told at the artist's line, with the names there are.
  - A recipe's stamp holds them as inputs, and those they use in turn.
  - Their rules are the gg-art skill's `styles`, a file each, which `gg new` gives a game.
- **HD-2D's people are posed in 3D and drawn as pixels, and its world is blocks.** One recipe bakes a cast from four sides, and
  one drawing's `poses` cuts every frame to the kit's ramps.
  - **A face is laid, not baked**, since eyes 2 pixels wide don't survive the cut. The model has spots of a color that no
    pixel takes, and the drawing puts the eyes where it finds them.
  - `gg.diorama` ([diorama.luau](crates/gg-engine/src/luau/diorama.luau)) makes each patch of color a thin block on the
    people's grid of 24 pixels a metre, so the scene's light finds an edge on it. Nothing in the world has a texture.
- **Flat 2D art is a drawing in layers, by the same modeler.** `gg.flat`
  ([flat.luau](crates/gg-engine/src/luau/flat.luau)) lays shapes one before another in pixels, and
  shades each by one rule: light on tops, shade under what hangs over.
  - It needs no renderer or format of its own. A shape goes right through from front to back, so
    adding, cutting and meeting work as on a drawing.
  - Its look is level, with no studio and no ink. `lit: false` leaves out the normal and surface maps,
    which hold nothing in art with no light.
  - `flat.extras` makes the pieces that the 16 lack from the function that draws those: slopes at 45°
    and thin platforms. A map lays them by their own characters, because the dual grid knows only whole
    tiles. The game gives slopes their colliders.
- **Ground that joins is one function, cut into pieces.** A `.model` file's `gg.ground`, `gg.cliff` or
  `gg.ledge` hands its function the ground of each of the dual grid's pieces, and the function
  finishes it ([`lot.rs`](crates/gg-model/src/lot.rs)). `gg.sides` makes the 16 pieces of
  `Joins::Sides`: walls, fences, bridges. `gg.floor` and `gg.wall` make whole tiles that lie side by
  side in any order, `Joins::Alone`.
  - **Pieces meet by how they're made.** A piece's outline depends only on the two tiles beside each
    of its sides. Noise, patterns and what's scattered repeat every metre. A step is a whole share
    of a metre, so the vertices of two pieces that meet are the same.
  - **A seam is told by its line.** The modeler compares the vertices of every two pieces that may lie
    side by side. So an artist who places a thing by hand across a side learns which one.
  - **A piece goes on 0.3 m past its square** where the baker cuts it off, so a studio's light falls on
    it as it would among its neighbors. What a tile map would draw over a row it shouldn't is cut
    from the mesh: its back, its underside, and the front of what rises.
  - **Ground sets** are `Joins::Dual`'s 16 pieces, never `Turned`'s 5. Pieces are lit by their
    normals, which a quarter turn would point wrong.
  - **Cliffs** rise a metre by default, which is a tile's height on screen in `oblique`. Nothing of
    one rises over its height, because the ground on it is drawn there.
  - **A bridge's front is a set of its own**, the rails in front of the tile's middle row, which draws
    over what crosses. Its ends slope up from the land to a run half a metre up, so it reads as
    raised over a river at its banks' level.
  - **A game's 3D world takes no set yet.** `add_model` refuses one, because a set is tiles for a sheet.
  - **One sheet a tile world.** Every cell of a sheet is as tall as its tallest piece, so a
    terrain's grounds are drawn in cells as tall as its trees.
  - The showcase's terrain is made so, 292 cells from `art/terrain`'s 20 files. tools/cook's `kinds`
    test bakes sets of the same kinds, its own, and checks their seams.
- **A project's `art` folder holds sources, not assets.** Where the asset root is the project's own
  folder, the asset scan skips `art`. So its `.model` files get no asset IDs, and no package holds them.
- **`gg art view` shows art as a player sees it.** Art fails in ways a sheet on a clear ground hides:
  too small to read, lost on its backdrop, seamed, or a loop that hitches. The view stands sheets at
  the game's size on a capture, lays tile sets out as a level, and measures those faults in OKLab.
  What it can't judge, such as appeal, is for whoever looks at it.
- **Art is held to other art by number and by eye.** `gg art compare` measures how far a piece is from
  the one it's made after, and where. `gg art style` says where two sets differ by more than chance, by
  splitting their pieces again and again, and what to do about it. `gg art lineup` hides ours among
  theirs for a judge and marks the answers, because only an eye that doesn't know whose is which can say
  that a set belongs.
- **Recipes are source; their outputs are committed.** A recipe (`art/<name>.art`, RON, beside
  `project.ron`) names its stages and the files it writes under the asset root. Its stages run in
  this order, each optional: a bake in the look, drawings, Craft steps, then
  pixel-art passes. Its sheets are trimmed last. A bake takes `.model` files from beside the recipes.
  Craft steps come after the bake, so they can paint over its sheets.
  - A stamp beside each recipe (`art/<name>.stamp`) holds the SHA-256 of every file it read and
    wrote. So `gg art status` tells fresh, unbuilt, stale, missing and edited recipes apart
    without building. CI runs `gg art status --check` on the showcase to catch any recipe that
    isn't fresh.
  - The stamp also holds what the build found wrong in the art, in short. So a fresh recipe's faults
    are told again, and an outline that's cut off fails the check.
  - Scenes hold cells' numbers, so a sheet laid out anew would silently give them other art. A build
    compares the layout it replaces with its own, by the cells' names, and looks for what scenes and
    prefabs show by number. The stamp holds what moved from under them until they follow, which a
    check refuses (`sheet.moved`). Art renamed where it stands hasn't moved. A run warns only of a
    flipbook whose grid isn't its sheet's (`animation.miscut`), as it can't tell what was meant.
  - The cooker says which modules each model ran, and of the engine's own Luau what it used, with
    their hashes as they ran. The stamp holds those, the engine's own by name (`gg:biped`), as it does
    a built-in look (`gg:side.ron`) and a drawing's kit (`gg:tiny.px`). So a change to a body makes stale
    only the recipes whose models ran it.
  - `gg:baker` stands for the Rust that bakes, by the hash of a picture that a test of the cooker's
    holds it to. A change to what it draws rewrites the picture, and so makes every bake stale. Other
    edits of the engine make none so.
  - The stamp names what a build no longer writes: the build removes it unless it was edited. A renamed
    sheet's IDs go with it, so scenes still find it. Each picture's ID file is an output too.
    A recipe that doesn't read may write any file, so while there's one, a build with files to remove
    fails instead.
  - `gg art build` lints the glTF models a recipe bakes, which someone else made. A lint error stops
    the build.
  - A recipe builds in a private folder under the asset root, hidden from asset scans. Craft sees
    that folder as `assets` and can read the original assets through `source_assets`. Pixel passes
    keep existing asset IDs.
  - A build checks the inputs, outputs and stamp again before publishing. A damaged stamp stops
    the build. Replacing edited or unstamped art requires `--force`, even for a new recipe.
    A concurrent edit stops publication even with `--force`. A build of the same inputs that published
    first is no edit: the second is done.
  - Publishers take turns. Each backs up changed files, replaces them by rename and writes the
    stamp last. A failure rolls back the replacements. A later edit wins over rollback, with the
    backup folder named in the error.
  - Under `gg run`, saving a recipe or any input rebuilds it once its files settle. The watcher
    checks again after each build to catch saves during a bake and changes to other recipes' inputs.
  - Packages cook the committed outputs, so cooking and CI need no Craft apps.
- **The Craft apps are installed tools.** PhotoCraft, VectorCraft and AniCraft are storytold's,
  MIT OR Apache-2.0. `gg setup` installs their command-line tools on macOS, each a release
  gg-art pins with its digest, as slangc's is. storytold ships them for macOS only, so elsewhere
  `GG_PHOTOCRAFT` and the like name one built from source.
  - `gg art craft` and a recipe's Craft steps run an app's MCP server headless: a session with no
    window, whose documents last as long as it does. A server starts in milliseconds.
  - A session reads the recipes' folder and the asset root. Recipe steps can write only in the
    private folder. Standalone `gg art craft` writes under the asset root.
    Steps use absolute paths through `{assets}` and `{art}`, and in recipes `{source_assets}` too.
  - The variables named for an app are removed from its server's environment, because they could
    bridge it to the user's open window. The user's open apps are theirs.
  - Images a tool answers with are saved as files and named, so an agent opens them.
  - The apps take what is flat to begin with: icons, pickups, UI, effects, and paint-overs of
    baked sheets. What has volume is a `.model` file.
- **Pixel art is text.** A `.px` file ([`draw.rs`](tools/art/src/draw.rs)) holds a palette, parts in
  rows of characters, and frames that place the parts. A recipe's `draw` stage draws it into a sheet
  like any other, so clips, tile maps, hot reload and packages need nothing of their own.
  - Agents place pixels well in short rows of text, and badly in pictures. A mistake is named by its
    part, row and column, and a change is a line of a diff.
  - Parts make animation cheap: a frame moves them by a pixel. The outline is drawn round the whole
    frame, so limbs join.
  - A part can be layers of others, and a layer can repeat over an area or be copied by a step, each
    copy one of several parts by a seed. So a whole backdrop is source that a person can edit,
    without a scripting language in the format.
  - `lined` draws the same line round a door or a window inside a shape, so its corners match.
  - `walls` makes `Joins::Walls`' 16 pieces from a top and a face, lined by the drawing's outline. So
    every edge of a top has its line, the front one too, and no join is left to draw.
  - The sheet's gutters repeat the edge of tiles and of what has no outline. Round an outlined shape
    they're clear, because a sprite that shows its cell's gutter would draw the line a pixel wider.
  - A ground's 16 joining pieces come from up to 7 parts of half a tile a side.
  - A sheet of pixel art says `crisp`, and its sprites sample the nearest texel.
- **Pixel art's rules are checked.** [`rules.rs`](tools/art/src/rules.rs) measures what artists send
  back: stray pixels, noise, uneven curves, pillow shading, banding, dull ramps, flicker. They're
  advice, so they never fail a build. A test holds the showcase to two of them: outlines whole at
  the frame's edge, and corners cut alike.
- **A model can pose pixel art.** Its bake, `fine` times finer than the art, is drawn lit and unlit.
  The unlit color picks a pixel's ramp by vote, and the light picks its shade. Shrinking a lit
  picture instead mixes materials' colors and loses small ones. A face is drawn by hand over it.
- **Pictures become pixel art by passes.** `gg art pixel` and a recipe's pixel stage change pictures
  in place, keeping their size, so cells, pivots and the other maps stay put.
  - Alpha goes hard at a level, 128 by default.
  - One palette is fitted to all the colors passed together, by median cut then k-means in OKLab,
    whose distances follow how different colors look.
  - An outline goes on the opaque pixels beside clear ones, inside the silhouette. A picture's edge
    doesn't count, so a piece that fills its cell gets no line where its neighbor goes on.
  - A sheet's normals are cut to a few directions, so the engine's smooth lights fall in flat
    facets: cel shading under any light. Its normal and surface maps take its colors' alpha.
  - Each picture's ID file says `exact`, so a package keeps its pixels.
- **Checks run against the engine.** A bake must land on the pixels the engine draws. Tests that
  need a Craft app run where it's found and skip elsewhere, CI's jobs included.

## Project state

A project's state is text that people and agents edit, diff and merge with ordinary tools. The
engine writes it canonically: the same state gives the same bytes, and an edit changes only its own
lines.

- **Projects.** A game's project is its crate's directory.
  - Its manifest, `project.ron`, names the package, asset root, scenes folders and start scene
    ([project.rs](crates/gg-api/src/project.rs)).
  - The manifest may also name the relay its sessions meet through, its icon, its UIs' theme, the
    fonts its text falls back to (`fallback_fonts`, [Text](#text)), and the images its code loads
    as textures by path (`textures`).
  - Its `identifier`, such as `com.studio.game`, names the folders of a player's saves, settings and
    mods, and the macOS bundle. `gg ship` refuses the placeholder that `gg new` writes, because a
    game that changes it later loses its players' saves.
  - Tools never rewrite the manifest.
  - A `CREDITS.txt` beside the manifest heads a shipped folder's notices.
  - Its fetch list, `fetch.ron`, pins files the repository can't hold by URL and SHA-256
    ([fetch.rs](crates/gg-api/src/fetch.rs)). An example is models whose licenses keep them out.
- **Packages.** Shipping builds start from cooked data.
  - A project's game built without `dev` reads no manifest and nothing under its asset root. It
    reads only its package.
  - The package is one file, written by the [cooker](tools/cook/src/lib.rs)
    ([format](crates/gg-engine/src/package.rs)).
    - Each file in it that zstd makes an eighth smaller or more is compressed by itself, so a run
      still reads one without the others.
    - Textures are compressed already, so they and the models made of them stay as they are.
  - It holds the manifest's asset root, start scene, relay, theme and fallback fonts, and what runs
    load.
  - Anything a load would make is cooked: SPIR-V, compressed textures, optimized meshes. So a
    shipped run needs no slangc and decodes no PNG. A font goes as its file, because every build
    bakes glyphs as text first draws them.
  - A model holds its images cooked, so the package leaves out an image that only models name.
    - Text that names the image keeps it as a texture: a scene, prefab, UI or script, by its ID or
      path.
    - So does the manifest's `textures`, because the cooker can't see what code or mods load.
      Mods are the player's, so the package holds none of their text.
    - A shipped run that loads a left-out image fails as for any missing file. The cooker lists
      what it left out (`cook.model_images`).
  - It leaves out a Luau module that only `.model` files require too (`cook.model_modules`). The
    player runs every `.luau` file its package holds, and such a module may use what only a model's
    Luau has. A script that requires the module keeps it.
  - The cooker reads each scene, cell and prefab as a run does, and refuses a package that lacks an
    asset they name, listing every one.
    - The cooker has none of a game's own types. So in their components, any string with an asset's
      extension or an ID's form counts as a name.
    - What it can't refuse, it warns of: files of the fetch list not fetched (`cook.unfetched`),
      assets that nothing reaches (`cook.unnamed`), and paths in scripts that lead nowhere
      (`cook.unsure`).
  - A run finds its files by exact path, so a package runs the same wherever it's copied.
  - A package, a texture or a model can be a stranger's. The readers of packages, KTX2 and Radiance
    HDR are the engine's own, and check every length and place a file gives before they use it.
  - The cooker refuses ID files that a development run would warn of. So a package names assets the
    same way and replays recordings to every hash.
  - Cooking a project again gives the same bytes.
- **Canonical text.** Scenes, prefabs, manifests and ID files are RON. UIs and themes are in gg-ui's
  own language ([its root](crates/gg-ui/src/lib.rs)).
  - RON maps Rust's enums and tuples directly.
  - RON's trailing commas keep an added entry off its neighbors' lines.
  - The engine writes scenes itself, so their bytes depend on no library, line ending or Rust
    release. `ron` only reads them, through reflection
    ([the form](crates/gg-world/src/ecs/scene/mod.rs)).
  - A scene writes every field and no type's name, so a rename touches only its keys.
  - A field renamed in code keeps its old name as an alias (`#[reflect(alias = "...")]`). Scenes,
    prefabs and snapshots that give the old name load, and save the new one.
  - A load gives any field left out its default, so a scene written by hand names only what
    differs.
  - A load checks everything before it spawns anything.
  - A refusal names its line and column, and its entity, component and field.
- **Stable IDs.** Every entity has a persistent ID, separate from its runtime handle.
  - Files, operations, diagnostics and network messages name the entity by this ID.
  - IDs are random, not sequential. So entities added on two branches neither collide nor land on
    the same lines.
  - A prefab instance's entities and a model's entities mix their IDs from the root's ID. So the
    root's ID alone gives them their IDs wherever the root is loaded, made or restored
    ([id.rs](crates/gg-world/src/ecs/id.rs)).
- **Asset IDs.** Each texture, model, font, prefab and UI has an ID that outlives its file's name.
  - The ID lives in an ID file beside the asset (`stone.png.meta`), committed and moved with it.
  - An ID file also holds the asset's import settings, each left out at its default. A texture's
    `exact: true` has packages keep it as RGBA8, not BC7: BC7 moves a few levels of a 4 by 4 block
    of several colors, which pixel art can't take, and costs a quarter of RGBA8's bytes. It also has
    runs keep the colors of transparent pixels, which data in an image's channels needs
    ([Art](#art)'s soft edges).
  - Everything that names an asset, from scenes to the world's hash, names it by ID. Where an asset
    has no ID, it's named by path.
  - An asset that loads before its ID file comes goes by its path until a scan finds the ID, and by
    the ID from then on. In a session or a recorded run it keeps its path, because the other run
    was told that.
  - Once an asset's file moves, no text finds it by the old path, as in the next run. Only a scene's
    file as last applied reads by it, to compare the next save with.
  - A development run serving the tool API maintains ID files, except a lockstep joiner
    ([asset.rs](crates/gg-api/src/asset.rs), [assets.rs](crates/gg-engine/src/assets.rs),
    [asset_watch.rs](crates/gg-engine/src/asset_watch.rs)). Such a run:
    - writes the ID files that are missing;
    - moves a renamed file's old ID file beside it, paired by content;
    - renames an ID file that differs from its asset's name only in case or Unicode form.
  - `gg fetch` writes the ID files of what it fetches.
  - A run never rewrites an ID file it can't read. That file may be a merge's conflict.
  - A setting this engine doesn't know, as a newer engine's or a misspelt one, leaves the ID
    readable. A run warns of it (`asset.meta_unknown`) and ignores it. Tools that rewrite an ID
    file keep the setting's text, after the settings they know. The cooker refuses it, because a
    package can't honour it.
  - A run's names travel with what other processes read of it. So a replay or a lockstep joiner
    runs as the original did, at any ID files its disk holds.
  - A stand-in (`asset.stand_in`) takes the place of an asset that won't load. A local restart
    warns only of those that something still names. The others go by no name from then on, in the
    runs that follow too.
  - A removed asset's name still finds it inside ticks. So nothing the simulation reads depends on
    when the asset was removed.
- **Prefabs.** A `.prefab` file is a scene of one subtree.
  - An entity with a `PrefabRoot` is a linked instance. The prefab's entities spawn under it.
  - An instance's overrides are what differs from the prefab. They're found by comparison, never
    stored separately.
  - A scene saves only the overrides. So an edit to the prefab reaches every instance, live in a
    development run.
  - A snapshot keeps the text of each prefab its instances link. So they also take the edits a
    local restart finds in their prefabs' files, in every scene it keeps. It keeps the older texts
    too that made instances an edit took out. So one that an undo puts back takes each edit since. A
    text that the history has no room for costs only those edits, and the undo says so.
  - Tools can change an instance's fields and give it components and children. They can't remove
    anything its prefab gives (`ecs.prefab_entity`).
  - What a scene puts under a prefab's entity stays as the instance is given another prefab, or the
    prefab's file drops that entity. It goes under the new prefab's entity of the same ID, or else
    to the nearest ancestor that stays (`ecs.prefab_left`).
  - An entity that a prefab's file gives, and the scene has as its own, joins the instance
    (`ecs.prefab_took`). It goes under its parent there, gains the components it lacks, and keeps
    its values as overrides. A scene file saved before that change opens the same way. The prefab's
    file is refused where the scene's own links another prefab (`ecs.id_taken`).
  - Tools can unlink, link and revert an instance.
  - `save_prefab` links a subtree to a new prefab without changing an ID.
  - Prefabs nest. A cycle is refused, and so is a variant (a root linking another prefab)
    ([prefab.rs](crates/gg-engine/src/prefab.rs),
    [ecs/prefab.rs](crates/gg-world/src/ecs/prefab.rs)).
- **Models in scenes.** A `ModelRoot` spawns the model's nodes under it.
  - Scenes save only the root, and tools edit no node. So the model's file stays the nodes' one
    source.
  - A change code makes to a node lasts for the run ([model.rs](crates/gg-engine/src/model.rs)).
    What code attaches to a node stays as the model's file drops the node, or an edit gives the root
    another model. It goes under the node of the same ID, or else the root (`ecs.node_left`).
  - Built-in shapes are models without a file ([shape.rs](crates/gg-engine/src/shape.rs)).
    - Text names them `gg:cube`, `gg:sphere`, `gg:capsule` and `gg:plane`.
    - These are reserved names that find no file.
    - Every run makes them the same way.
- **UIs.** A `.ui` file is a UI's tree and the data it reads, and a `.theme` file its colors, sizes
  and sounds ([A game's UI](#a-games-ui)).
  - People and agents write them. The engine never does.
  - Every button and widget has a name. Code is told of its presses and changes by that name, and
    tools find it by that name.
  - The cooker checks each UI and theme. It refuses a package that lacks a font, an image or a sound
    they name.
- **Operations.** Every authoring change, by a person or an agent, is an operation with an inverse.
  - The operations are create, duplicate, delete, add, remove, set, reparent, and unlink, link or
    revert an instance ([ops.rs](crates/gg-world/src/ecs/ops.rs)).
  - An operation names entities by ID, including references inside values. Each world resolves
    the IDs when it applies the operation. Inverses keep that world's handles.
  - A refused batch preserves row order, sibling order, pending script hooks and the next ID. So
    does a refused undo or redo.
  - An operation checks everything before anything changes.
  - An operation keeps what it takes out, typed. So an undo brings back even what's opaque.
  - Each author has its own log, so several authors can edit at once. An author is one of:
    - a client, by its `hello` name;
    - a scene file, by its path;
    - the game's own Inspector, as `inspector`.
  - A log undoes edits whole and merges a gesture's sets
    ([log.rs](crates/gg-world/src/ecs/log.rs), [edits.rs](crates/gg-engine/src/edits.rs)).
  - The world marks each field an edit sets with the log whose set the field holds.
  - The world also marks each exclusive field the edit makes false, such as other cameras'
    `primary`.
  - An undo or redo that would change a field another author set since is refused and kept
    (`ops.overwrites`). It stays refused until that author undoes theirs, or until it's forced.
  - One that puts back what its edit took out, under an entity that another author's edit took out
    since, is refused and kept too (`ops.entity_out`). It goes ahead once that author undoes theirs.
    Where no undo or redo can bring that entity back, the edit is dropped.
  - An undo or redo goes ahead where a prefab no longer loads, as when a rebuild took away a
    component that its file names. The instance then counts as what it was made from.
  - An undo gives its fields back the marks they had, as if its edit had never applied.
  - The game's ticks mark nothing, so they never block an undo.
  - Edits apply between ticks, and recordings keep them.
  - A scene file saved while the game runs applies as operations, from what the file held to what
    it holds. Changes the game made that the file doesn't make are kept
    ([scene_files.rs](crates/gg-engine/src/scene_files.rs)).
  - A scene or prefab file refused because something it names doesn't load applies once that does.
- **The open scene.** A project's game has one scene open.
  - The tool API's `scene` opens, saves and empties it.
  - The open scene owns its file's entities and the edits the authors above made in it. It never
    owns the game's code's changes. So a save writes only the scene.
  - A save refuses a file changed since it last applied (`scene.changed`). To another path, it
    refuses a file there unless asked to replace it (`scene.exists`).
  - A save refuses a scene that wouldn't load again, as after code moved a prefab's entity out and
    an author gave it another prefab.
  - A save writes the open scene and its cells' files only into the project's scenes folders,
    wherever its file and its world's cells' folder are (`scene.bad_path`).
  - A save with changed cells stages every file and backs up the originals before replacing any.
    A failed replacement rolls the save back. On Unix, these saves refuse hard-linked files.
  - While `<scene>.gg-save` exists, opening, saving and cooking the scene fail with
    `scene.file`. If the writer stopped, restore the remaining backups and remove new files
    as the list says. Remove the list last.
  - A save also writes each other scene that authors edited as the game played it, to its own file.
  - New and Open start every author's log afresh, because the world goes on as another world. A
    scene edited in play brings the logs of its own edits.
- **Scene changes.** A tick changes the scene (`World::change_scene`).
  - Every entity goes, the scene's entities take their place, and resources stay.
  - The change belongs to the simulation, like a command. So replays, peers, rollback and servers'
    clients make it at the same tick, with nothing recorded.
  - What the run keeps beside the world follows once the tick is final.
  - Edits from before the change don't undo (`ops.scene_changed`), because the scene may reuse their
    IDs ([scene_change.rs](crates/gg-world/src/scene_change.rs)).
- **Worlds of cells.** A world too large to hold at once is a scene whose `Cells` cuts space into
  cubes.
  - Each cell is a scene file or is made by code. Listed cell files sit in a chunked spatial index
    (`CellIndex`) queried only within streaming sources' reach, and verified against the kept
    listing instead of re-reading directories per cell.
  - Cells come in near a `StreamingSource`. The world alone decides this, as each tick ends. So
    replays, rollback and peers stream the same way.
  - A cell that changed goes out as kept text and comes back from that text. Clean leaving cells
    evict their cached texts and decrement cell-only texture and model refcounts once their tick is
    settled and past `Rewind`, unloading assets at zero when nothing pinned or live references them.
  - Threads of their own prepare cells, and a tick waits for them
    ([cells.rs](crates/gg-engine/src/cells.rs)).
  - While stopped, as the editor edits, cells come in around the viewport's viewpoint and are edited
    as files.
  - A save writes each streamed root to the file of the cell it stands in.
- **Generated worlds save as their generator.** A `TileGen`, a side view, or a `TerrainGen`, seen
  from above, fills its entity's `TileMap` from a seed, so a scene holds a few numbers, not
  millions of tiles.
  - A scene saves a map as made with its `tiles` empty, and the map fills again as the scene
    loads. The map keeps a digest of the tiles a generator last made, by which a save and any
    generator it's given later tell them from tiles drawn or dug.
  - A map drawn on or dug since saves its tiles whole, in a scene and in a streamed cell that goes
    out. It keeps them as its generator changes, warning (`tile_gen.kept`), until its `tiles` are
    emptied. So nothing a person drew or a player dug is lost to a generator.
  - Snapshots, as restarts, rollback and recordings take, keep the tiles as they are.
  - Removing the generator saves the tiles, for a map made by hand from a generated start.
  - Integer hashes, value and gradient noise and IEEE arithmetic make the same map on every
    platform.
  - A `Sand` grid as its `shapes` make it saves the same way: its cells empty, made again from the
    shapes as the scene loads. Another grid saves its cells as text of runs, `index*count`, so a
    settled grid of 512 by 512 cells is about 3 KB.
  - Frames of a stopped game show the grid a new size or shape calls for, and the `Sand` keeps the
    cells it holds, so an undo finds them. A step takes the grid as shown.
    - A save of a grid without shapes writes the cells it holds, past a smaller size too.
    - A save of a grid given its first shape leaves its drawing out, as of any grid whose shapes
      changed.
    - A grid whose last shape goes shows the cells its first shape hid, or keeps what its shapes
      painted if it had shapes since it was made.
- **Worlds without edges are their generator and their edits.** A `TileWorld` beside a `TileGen`
  or a `TerrainGen` is a world of tiles 2^37 across each way, made a chunk of 32 by 32 tiles at a
  time ([tile_world.rs](crates/gg-sim/src/tile_world.rs)).
  - A tile depends on the seed, the generator's numbers and its own column and row alone. So
    chunks made in any order, on any thread or peer, are alike. Columns and rows are `i64`, chunk
    keys `i32`, and the noise reads a place's fraction by `rem_euclid`, so a chunk a billion tiles
    out is made as exactly as one at the origin.
  - The component holds only `edits`: by chunk, the tiles that differ from the generator's. A tile
    set back to what the generator makes leaves them, so two worlds with the same tiles hold the
    same edits. Scenes, snapshot files and a lockstep joiner's world carry them, never a made tile.
  - Made chunks are a resource whose copies are empty (`TileChunks`), as the simulation's indexes
    are. Each tick keeps those within each `StreamingSource`'s radius, plus a chunk so a source on
    an edge doesn't flip them, and physics keeps those near what moves. The rest are dropped, a
    world keeping at most its `most`, 4,096 by default, 1 KB each. Slots are reused, so a source
    standing still allocates nothing.
  - The hash reads the edits, never the chunks made. Peers with different viewers make different
    chunks, so a hash of them would part peers whose worlds are alike. Each chunk's edits keep a
    digest of its key and tiles, and the component's digest is their count and wrapping sum. So a
    dig rehashes its own chunk, however much of the world is dug.
  - 10,000 dug chunks are 0.5 MB of a snapshot file's world and 0.1 MB packed for a joiner. A
    scene's text holds them in 5.7 MB, so scenes should hold a world's start and few edits.
- **Terrain from above is noise read as shares, and sites solved by wave function collapse.** A
  `TerrainGen` ([terrain.rs](crates/gg-sim/src/terrain.rs)) makes biomes, rivers, ore
  deposits and sites, each tile from its place alone, so it streams as a `TileGen` does.
  - Height and moisture are gradient noise, read through the noise's measured quantiles as the
    share of places below. So a biome's range says how much of the world it takes, whatever the
    seed or scale, and data can name "the lowest fifth" without knowing the noise.
  - A site stands in at most one place of each square of `every` tiles, at a place the square's
    hash picks, so whichever chunk asks first, the site is the same. Its tiles are solved whole
    from the square's seed and kept by the maker, a few hundred at most, never in the world.
  - Wave function collapse runs on integer counts and hashes, so a site is the same on every
    platform. A solve that contradicts itself tries the next seed, 8 at most, then the site isn't
    built.
- **Tiles join their neighbors by data.** A legend's `Tile` says how it joins its neighbors
  (`Joins`), so coasts round and walls connect with no character per look. Joining is drawing
  alone: the world's state and physics read characters.
  - Objects, as walls and fences, join by sides: 16 cells.
  - Ground is drawn on the dual grid: a piece at each corner where four tiles meet, picked by which
    of them have it. 16 pieces make every edge and corner, or 5 turned a quarter at a time for
    ground alike every way round, where the blob set takes 47.
  - Grounds stack in legend order, each covering the tiles of every later one, so each ground's
    edges show the one below. An object stands on its `under` tile's ground.
  - Walls seen from above and in front are ground whose pieces stand (`Joins::Walls`). A map says
    where a wall stands, and its top shows a row behind. So a map can't leave a gap between two tops,
    as one that places tops and faces by hand can.
  - Walls draw among the objects, row by row: they hide what's behind them, and what's on a wall's
    own tile draws over its face.
  - A cell as large as its tile fills it, whatever its sheet's pivot, so a map draws where it says.
- **Terrain has levels, drawn as cliffs.** A tile's level is how many of `terraces` its height
  reaches, so land rises in flat steps. Levels are the generator's: edits change characters, never
  levels.
  - A tile beside a higher one is a cliff's foot: walkers can't stand there, and it collides. A few
    feet below a straight cliff of one step are ramps up it. The slope is part of the tile's byte,
    so the path grid, physics and drawing read it without asking the generator.
  - Levels draw raised, as `oblique` sees a metre of height: a tile on level `L` draws `L` tiles
    up, with its ground, ramp and objects. So a cliff piece's top meets the terrace's ground, and
    a ramp's top meets the level it climbs to.
  - A corner draws up its levels: the lowest level's ground under all four tiles, then for each
    step a cliff's piece standing on the level below, and that level's ground over the tiles that
    reach it. A cliff's piece is picked by which of the corner's tiles reach its step. Each level
    below the highest draws `level_shade` darker.
  - What stands draws nearest last, three slots a row. A row's ramps and objects draw after the
    corners above it that rise no higher in front than behind. They draw before those whose front
    rises over the row, so a terrace hides the feet of what stands behind it. A sprite that
    `Stands` on the world draws after its row's objects, raised to its ground and rising up ramps.
  - A point's tile as drawn is the first, from the highest level `L` down, of the tiles `L` rows
    nearer that reaches level `L` (`TileWorld::tile_seen`).
- **Caves are the mountain's tiles dug out, under a roof drawn as the mountain.** Mountains are
  rock on the land's top level, not a level of their own, so a cave needs no second level per
  tile and digging needs no new rules. A `TerrainGen` winds caves where a fourth field crosses its
  middle, so a tunnel is joined by sides and 2 tiles wide at least. A cave's tile with a side
  outside its mountain is its mouth, unroofed, where walkers come in.
- **Roofs are drawing: a roof draws over what it covers until a viewer stands under it.** A
  tile world has two kinds, and edits move both with the tiles.
  - The legend's: `roofs` name the characters each covers and the tile it draws as, in its place.
    A cave draws as the mountain round it, and a generated ruin as shingles. They need no path
    grid, so terrain roofs what its generator makes.
  - Rooms': with a `PathGrid`, `room_roof` covers each room, the walls and doors at its sides and
    corners, and `eaves` tiles beyond them. It draws as a ground on the dual grid, `height` tiles
    up, each piece after what stands on the nearer row. So past its eaves' depth, the front walls'
    faces show below it.
  - Built houses are roofed by their rooms, so a room built is roofed and a
    floor outdoors isn't. The legend's roofs stay for caves and ruins, which have no path grid.
  - Drawing keeps its own regions and rooms of a roofed world, as it keeps its own chunks. So the
    world as edited is roofed, and none of it is the colony's. Only walls and doors bound them: a
    bed or a storehouse is under the roof. A tile changed forgets every chunk's roof, made again as
    it's drawn.
  - A `Peeks` sprite lifts the legend's roof over the roofed tiles joined to its own by sides
    through open ones, and the walls beside them: a flood each frame, up to 4096 tiles a viewer.
    It lifts a room's roof whole, walls and eaves, from inside the room or from its door.
  - What `Stands` under a roof no viewer lifts doesn't draw. On a room's door or eaves it does.
  - Roofs are never the world's state: collision, paths, the hash and snapshots don't read them.
    Who views is drawing's question, and each peer draws its own.
- **Doors open as walkers pass.** A door draws as its `open_doors` look while a `Walker` stands on
  it or steps onto it, or a `Stands` sprite stands on it. Open isn't state: it follows from
  walkers' tiles and steps (`World::doors_passed`), so peers, replays and restored worlds draw it
  alike, and [fields](#fields-on-tiles) pass heat, gas and liquid through it alike. Paths walk
  doors open or shut.
- **Decks are a tile world above another.** A grid's first child with a `TileWorld` and no
  generator is its decks, as bridges: where a deck has a tile, the path grid reads the deck's
  class, not the ground's. What crosses or passes under it is drawing order: a boat's lower `z`
  draws under the deck, a walker's higher one over it. The rails in front of a deck's middle row
  are a tile world of their own over the walker, so a near rail hides the lower half of a walker
  behind it. It repeats the deck's tiles: the engine doesn't keep the two in step. A walker that
  `Stands` on the ground draws
  in the ground's order, so under a deck. The engine doesn't know a deck's heights, which are
  its art's: a walker rises over a deck by its own script (the showcase's `Crossing`). A deck's
  end lands on dry ground in its own row and the row in front of it, which shows below its foot.
  Across a diagonal river, that takes a tile more on the downstream bank.
- **Building is RimWorld's grid with Stardew's buildings placed whole.**
  Colonists build from blueprints, a creative mode places at once, and what's built is the grid's,
  so today's sheets and the later 3D view draw the same data. A blueprint is the game's: an entity
  whose `Stock` hauls fill, then whose `Job` a colonist works over time
  ([Colonies](#colonies)).
  - **A tile is a character and a floor.** A `TileWorld`'s `floors` lay ground over its tiles,
    so F floors and W walls need F + W legend tiles, not F × W. A floor draws as its tile's
    ground under the tile's object. Walls and doors stay characters, joined by `Joins::Sides`. A
    room's roof covers its floors and walls, whatever they are. Floors are state: hashed, saved
    and sent to joiners. Paths and collision don't read them.
  - **A building of several tiles is an entity with a `Footprint`,** a child of its tile world:
    a bed, a furnace, a barn. Buildings hold state, such as an inventory or a recipe, and are
    few, so entities suit them, as RimWorld's and Stardew's do. It covers its size from its
    origin's tile, its front left, so its `Stands` sprite draws after the rows it covers.
  - A solid footprint blocks its tiles on the path grid and in its tile world's colliders. The
    colony and physics each keep a digest of the grid's children's footprints, and on a change
    rebuild only the chunks whose blocked tiles changed. Neither is the world's state: a load
    looks again, and a chunk's collider digest says whether it changed.
  - `fits` is the engine's half of placing: open tiles, flat and on one level, under no other
    footprint. What else a tile may hold is the game's rule.

## ECS

The world lives in our own ECS, built for what the tools, hot reload and multiplayer need:

- **Reflection:** every component type registers at runtime with a description of its fields.
  - This holds for Rust's component types and scripts'.
  - Saving, operations, the Inspector, snapshots, replication and Luau's bindings all work from
    these descriptions.
  - A component holds gg-renderer's plain data as it is, such as an environment's `Lens`.
    gg-renderer knows nothing of reflection, so gg-world describes those types.
    - The derive describes one through a mirror (`#[reflect(remote = ..)]`): a declaration of the
      struct's fields with their hints and docs. It checks the mirror against the struct as it
      compiles.
    - Others are described by hand
      ([renderer_components.rs](crates/gg-world/src/renderer_components.rs)).
- **Snapshots:** the whole world saves and restores fast enough to take one every frame. Snapshots
  serve rollback and client-side prediction as well as hot reload.
- **Commands:** only a command applied at a tick changes the simulation's state from outside it.
  - A command is player input, a network message or an [operation](#project-state).
  - A command is data, never a closure. So a snapshot and the commands after it replay from there,
    for rollback.
  - For the same reason, a recording (`--record`) replays (`--replay`) without a window or a GPU.
    This gives bug reports an agent can rerun.
- **Determinism:** the simulation is deterministic, so lockstep and rollback stay in sync. It rests
  on:
  - the fixed timestep;
  - a fixed order of systems and of iteration;
  - math with the same bits on every platform: [Cargo.toml](Cargo.toml)'s glam,
    [clippy.toml](clippy.toml), and Luau held to the same. Luau's C++ is built with no multiply
    fused into an add, which gg-engine's build checks.
  - Cargo.toml pins every crate the simulation's bits go through, and those beneath them. It pins
    them to the releases CI's reference hashes were made with.
    - So neither `cargo update` nor a game's own lock moves one.
    - A new release rewrites the hashes.
  - A recording hashes the world after every tick. So its replay finds the first tick that goes
    another way.
  - One thing goes by the clock: a mod's deadline ([Game code](#game-code)'s Mods). A peer whose mod
    passes it leaves its session before it sends that tick's hash. A recording notes it, and a
    replay stops before that tick (`replay.deadline`).
- **Ticks run again:** `--sync-test` runs each tick again on a copy of the world as it started. It
  ends where the two part (`sync_test.diverged`).
  - This checks, as a game runs, what rollback needs: that a tick goes only by the world, its
    commands and its layer's setup.
  - It also checks that a copy holds everything the tick reads.

The world is a `World` of entities and their components, in safe Rust:

- An entity is a handle: its slot and the slot's generation. So a despawned entity's handle never
  names another entity.
  - A delete keeps its slots vacant until its inverse puts them back or is dropped. So an undone
    delete's entities get their handles back.
  - Files, operations and diagnostics name an entity by its `EntityId`. This is a persistent 64-bit
    ID from its world's own stream, seeded at random. So two sessions' IDs meet only by chance.
  - A `Name` is for people. It's optional and not unique.
- A component derives `Component`.
  - It's `Clone`, for snapshots, and `Send` and `Sync`, for the job system.
  - It lives in an archetype table, one per set of types.
  - Each column is its type's own `Vec` behind a trait object, not raw pointers.
  - Queries borrow the world: shared to read it, exclusively to change it. So the borrow checker
    keeps them apart.
  - A loop over a query queues spawns, despawns, inserts and removes in the world's `Deferred`.
    They apply in the order queued as each layer's tick returns, so every peer and rerun applies
    them alike. The queue is plain data that keeps its memory, so steady ticks don't allocate.
- Systems are plain functions run at ticks in a fixed order.
  - `par_for_each` splits a query's rows across [threads](#threads).
  - Query order follows only from the changes made, and no hash map is iterated. So the order is the
    same every run.
  - The order means nothing, though: anything ordered sorts by values or IDs.
- A native script, a `Script`, is a component that acts.
  - Its state is the component, so scenes, operations, the hash and snapshots reach it.
  - Adding the component by name attaches the behavior.
  - Scripts run one entity at a time on the tick's thread. So anything a game has thousands of is a
    system.
  - Each type's pass is a generic function, not a table of functions. So subsecond's patches reach
    it like they reach its layer.
- Each column marks when each of its rows last changed.
  - Only its table reaches a column, so nothing changes a row unmarked.
  - Drawing and a server's states cost what changed, not the world's size.
  - A query's `&mut T` marks its column's every row at once, which suits a system that writes
    every row. `Mut<T>` marks a row only as it's written, so a system that writes few rows costs
    what it writes.
- A child's `Parent` names its parent, and its `Transform` is relative to the parent's.
  - A despawn takes the descendants.
  - Only `World::set_parent` changes a `Parent`, which isn't `Writable`. So the hierarchy stays
    whole.
  - Drawing keeps world matrices outside the world and places again only what changed.
    `World::global_transform` gives the same matrices, bit for bit.
- Resources are a value of each type beside the entities, such as physics' bodies.
  - Snapshots copy resources. No scene, hash or recording holds them.
  - Resources hold only what the simulation carries on from, or makes again from, the entities.

A `Value` is what reflection reads and sets. Its set of kinds is closed:

- Integers have fixed sizes, and `f32` is separate from `f64`. So a value means the same on every
  machine.
- An entity is held as its handle.
- A texture is held as the renderer's texture. So no value makes an index that shaders sample
  unchecked.
- `Opaque` holds what reflection keeps but doesn't read.

The Inspector reads only through reflection and edits only through operations. The tool API serves
both too. So a remote Inspector shows a game in another process like the editor's Inspector does.

A snapshot is the world copied (`World` is `Clone`).

- `clone_from` reuses the memory the copy holds. So a snapshot taken every frame allocates nothing
  in steady state.
- A restored world goes on as the copied world did, spawning the same handles and IDs.
- A copy is another world with a serial of its own (`World::serial`). So is a world cleared,
  replaced or renewed.
  - The serial refuses inverses from a different world. A local restart rebuilds compatible
    inverses for the new serial from [saved history](crates/gg-engine/src/snapshot/history.rs).
    - Each author keeps undo, redo and the marks that guard other authors' writes. Entities
      match by ID and textures by name.
    - What an edit took out, such as a deleted entity, is saved as a world of its own. So it
      comes back by the rules the world does, under its handle and ID, and what named it does
      again. The undo's answer says what types or assets that changed did to it.
    - An edit the restart couldn't keep fails when an undo or redo reaches it (`ops.lost`), and
      is dropped. The edits before it stay.
    - A scene edited in play comes back from its text, in other slots. So its history also gives
      the IDs of living entities. It holds the components that name one that's gone, which text
      leaves out.
    - The histories together have 8 MiB for the copy and 8 MiB on disk. Past the first none is
      kept. On disk each world has the same share: the copy's, the one as edited and each scene
      edited in play. Past its share a world's oldest edits aren't kept. A missing or damaged
      history leaves the world usable. Recordings and network sessions omit it.
  - State kept about a world is kept by its serial.
  - Rollback's `World::rewind` keeps the serial. So state kept by the serial expects the world to
    go back: drawing's chunk index lets go of tables a rewind cut.
- A snapshot file holds lines of text around the world's bytes, for a restart in another process
  ([snapshot.rs](crates/gg-engine/src/snapshot.rs)).
  - The world is bytes, column by column ([packed.rs](crates/gg-world/src/ecs/packed.rs)): a
    million entities write in about 20 ms and read in about 60, against about 1 s and 8 s as
    text, which spends its time formatting and parsing numbers and field names.
  - A column whose type is as saved reads straight into its rows, chunks of 4,096 rows on the job
    system's threads. Rows start as copies of the first, so a type holding lists or strings reads
    each row's value whole. A column whose type changed goes through the text path's matching by
    name, so a load from bytes makes the world a load from text makes, changes and warnings alike.
  - The bytes carry the types they were written by, so a load needs nothing of the run that wrote
    them to match.
  - Text stays where people and diffs read it: scenes, a server's states and a desync's parted
    world. Version 2 files, whose worlds are text, still load.
  - A local restart can restore a game's draws after assets change order. It matches each unique
    mesh name and shader path with their recorded types, sizes and blend. Parameters can hold
    texture indices, so a draw with parameters also needs the same paths in the saved slots.
    Worlds from peers and servers still require assets in order.
- The world's hash reads its entities by ID. It reads neither slots, handles nor resources. So a
  scene loaded into another world keeps its content hash
  ([hash.rs](crates/gg-world/src/ecs/hash.rs)).
  - Its content is a wrapping sum of a term per entity's component. Its layout sums, per table,
    the digests of the table's 64-row blocks, and adds a term per parent for its children in
    order. Sums wrap, so neither threads nor the order blocks are visited change either half.
  - Each table keeps its values' terms and its blocks' digests
    ([hashed.rs](crates/gg-world/src/ecs/hashed.rs)). A hash computes again only values
    marked since the last hash, the digests of blocks whose rows moved, and terms that read what
    changed elsewhere: an entity that died or came back, or an asset's name. So it costs what
    changed: a tick that changed 1% of a million rows hashes in about 0.3 ms, against 29 ms afresh.
  - It's kept by table row, not by chunk. Every row has change marks and a table, but not every
    entity has a place, and an entity crossing chunks would move its term between them.
  - A copy keeps its source's terms. A rewind hashes the snapshot, then marks the rows it puts
    back as already hashed, so lockstep's rollback doesn't hash the whole world again.
  - `hash_seen`, which reads only what a client was shown, computes afresh.

The simulation steps in ticks, 64 a second at any frame rate (`Tick::DT`).

- A simulation slower than real time slows down, rather than spending every frame catching up.
- A headless frame runs exactly one tick.
- `World::set_time_scale` runs ticks faster or slower than real time, for slow motion and hit-stop
  ([time_scale.rs](crates/gg-world/src/time_scale.rs)).
  - Each tick still steps `Tick::DT`, so the scale changes only when ticks run, never what they do.
  - It is a saved world resource that ticks set. So lockstep peers, rollback and restarts agree.
  - Replays and headless frames run a tick a frame whatever the scale.
- `step_rewind` plays time backwards: a `Rewind` keeps a copy of the world as each tick starts, and
  a tick while its action is held puts the newest back instead of running
  ([rewind.rs](crates/gg-engine/src/rewind.rs)).
  - The copies are rollback's `World::rewind` into a ring, so a full ring reuses its memory. The
    ring counts at most 1 GiB of copies, dropping the oldest past it ([Trust](#trust)).
  - Players' actions and the tick's input stay the present's, so letting go runs forward. So do the
    scripts' saves, as their file holds them. So do authors' edits: an edit drops the copies kept
    before it, so a log's entries never hold a world that a rewind took back.
  - The ring is a resource the world's copies share, so a SyncTest's rerun and rollback's play
    back alike. Snapshot files and hashes hold none.
  - Copies that never tick let go of the ring: lockstep's to compare and its spares, a server's to
    write states, and a client's of the server's world. Rollback's and a SyncTest's copies keep it,
    so the world copies itself afresh each tick ([DEFECTS](docs/DEFECTS.md)).
  - A restore drops the ring, and so does a lockstep host's renewal for its joiner, so the peers
    keep alike from the join. A server keeps its ring as clients join, and a client's goes at each
    correction, so states correct its playback ([DEFECTS](docs/DEFECTS.md)).
  - Whether a tick plays back is input, so replays and peers play back alike.
- Once the layers have attached, the world changes only at their ticks.
  - `Context::world_mut` panics elsewhere.
  - A tick gets the world but no `Context`. So a tick goes only by the world, its commands and its
    layer's setup, never by the frame's time, input or drawing.
- A replay runs the ticks with nothing between them. So between ticks a layer keeps only its setup
  and its queue.
- Operations are authoring's commands, and they apply between ticks. They come from the tool API,
  scene files and the game's own Inspector.

## Networking

Every multiplayer model runs on the same snapshots, commands and hashes. Each run simulates every
player's world.

| Model    | Flags                              | How it works                                   |
| -------- | ---------------------------------- | ---------------------------------------------- |
| Lockstep | `--host`, `--join`                 | Two peers run in lockstep.                     |
| Rollback | `--rollback`, on both peers        | Two peers predict each other and roll back.    |
| Server   | `--serve`; its clients `--connect` | A server owns the world that its clients play. |

- Any of these models can meet through one relay (`--relay`) or choose from several (`--relays`).
- `Context::player` names the run's own player. The run's layers queue that player's commands,
  naming the player in them.
- `Context::networked` says whether the run is in a session at all. A game uses it to leave out of
  a session what only a run outside one has, such as a bot playing the other player.
- A minimized window's game goes on in a session, because the others in it do
  (`main_loop::run_unseen`).
  - Its ticks and its layers' updates run a tick's time apart, and nothing is drawn. Its input is at
    rest, as a window without focus has it.
  - Outside a session it stops until the window is back, so that no player's game goes on unseen.
- Each run shows its own player's part of the one world.
  - The view sees through the camera the run's player owns (`Owner`), else the primary camera.
  - Scripts set a UI for one player's run alone (`gg.ui.of`), such as a HUD of that player's hero.
  - Every run simulates every player's camera and queues every player's UI sets, so the world
    stays alike on each. Only what a run draws differs.
- [net.rs](crates/gg-engine/src/net.rs) and its modules, and [gg-relay's
  root](crates/gg-relay/src/lib.rs), have the wire formats, the limits and the rest.

A game can also host and join sessions from its own UI, so its players need no flags.

- `Context::host` starts a lockstep session through the run's relay: `--relay`'s, or else its
  project's. The host plays on from its world as player 0.
- `Context::can_invite` checks the run and its TLS relay address without contacting it.
  `Context::invite` hosts a pair. Show the one-use invitation only while registration is live.
- `Context::join` joins by the code or invitation a player types or pastes. The host's world takes the run's
  place. A joiner drops input queued for its solo player before sending its own inputs as player 1.
- `Context::leave` ends either.
- `Context::session` says where the session stands, with its code, for the UI to show. `networked`
  and `player` follow it.
- `App::rollback` makes such sessions predict each other's inputs and roll back misses.
  - Over a 150 ms round trip, lockstep answered a player's own character some 160 ms late.
  - Predicting answered in 31 ms.
- Shards offers **Multiplayer** with a single TLS relay in its package, manifest or `--relay`.
  Both players use the same build and relay. Menu sessions use rollback.
  - Choose **Host game**, then **Copy code**. Give the 12 symbols privately to one player.
    They choose **Join game** and type or paste the invitation. Both choose **Leave game** to play alone.
  - The [local launcher](apps/relay/demand/README.md) takes precedence, even if its setup fails.
    Local play never falls back to the online relay.
- A recorded run starts no session. A recording holds either a run outside any session or a session
  from its start.
- A run with a mod off, past its deadline, starts no session either (`net.mod_off`), because the
  other run would run that mod.

### Peers

- **A tick runs only on its inputs.**
  - Its inputs are each layer's commands, the host's first, and the edits from outside the layers
    that apply before it. A recording keeps them the same way.
  - A lockstep peer runs a tick once it has the other peer's inputs. It draws frames while it waits.
- **Rollback predicts that the other peer's inputs hold nothing.**
  - Commands set what lasts, such as a disc's heading. So the other player goes on as its last
    commands set it.
  - Where the inputs did hold something, the peer takes the world itself back (`World::rewind`) and
    runs the ticks again.
  - The layers are told nothing. A tick goes only by the world, its commands and what its layer set
    up. `--sync-test` checks this.
- **Peers keep alike in time.** The peer that is ahead runs its ticks slower, like GGPO's time sync.
  - Without this, a rollback peer ahead predicts far, and a lockstep peer ahead stalls at each
    jitter.
- **Edits and patches are inputs too.**
  - They are the tool API's and the game's own Inspector's edits, scene files' and scripts' saves,
    `gg run`'s patches, and commands of a queue that edits (`Commands::edits`).
  - Each applies once, at a tick run on both peers' inputs. So the authors' logs undo through a
    world taken back. A file's save that no tick had applied applies as the host leaves.
  - Only the host watches scene files and scripts, and the host picks each patch's tick.
  - So both peers refuse a joiner's edit of a script or a scene file's text, its scene file's save
    and its renewal (`net.bad_command`). A joiner's text never runs as its host's game code.
  - So only the host saves scenes: the open one, and those authors edited as its copy played them.
    It writes each file and keeps nothing yet. Its watch then sends the text to both peers, and
    both keep it as last applied at the same tick.
  - Why the host keeps nothing at once: its last applied text would part from the joiner's. The next
    save would then apply differently on each peer.
  - Neither peer applies the host's own save, because its worlds hold those edits already. Applied,
    it would set back what the ticks did since.
  - Both apply it where the scene that plays went in without those edits (`scene.as_saved`). The host
    sends with each save the scene change up to which its worlds held them, so both tell alike.
  - Only development builds take edits and saves from a peer. A build without `dev` drops a peer
    that sends one, because both peers would apply a forged edit alike, unseen by the hashes.
- **A joiner starts from the host's world**, sent as a snapshot file compressed by zstd. So a
  restarted peer rejoins.
  - Its physics comes as components, with only gravity, the speed cap and contacts beside them.
    Host and joiner make the rest again from the components as the world is sent
    ([Physics](#physics)).
  - A joiner that loses its host waits for it.
  - A host that loses its joiner plays on alone. The joiner's player stays in the world.
  - A peer is lost once nothing comes from it for 10 s. Its link says it's there only while its
    frames count on, or wait for the user, a script's stop or a load, as `ping` tells them from a
    hang. So a peer whose main thread hangs is lost like one that stopped.
- **Desyncs name their field.**
  - After each tick run on both peers' inputs, the peers compare the world's hash (`net.desync`).
  - Where the hashes part, the joiner names the first entity, component and field that differ, with
    both values (`net.desync_field`). It does so before the difference spreads.
  - The host then sends its world again, and the peers carry on in sync.
- **A peer's copies of the world stay within budgets in bytes**, by the world's measure
  ([measure.rs](crates/gg-world/src/ecs/measure.rs)) and the room of its slots, IDs and
  tables.
  - A peer keeps a copy after each tick until the hashes compare: up to 1 GiB together. Past it,
    ticks keep no copy, so a desync among them can't name its field (`net.desync_unnamed`). So a
    friend that withholds its hashes holds no more.
  - A rollback peer keeps one as each predicted tick starts: up to 1 GiB together. A copy that
    shares a `Rewind`'s ring counts twice, for the ring's copy it keeps alive. Past it, the peer
    predicts no further and waits, like a lockstep peer.
  - Each budget warns once a link as it binds (`net.copies_full`).
  - Copies let go of stay as spares for their memory, while all of them hold at most 2 GiB.

### A server and its clients

- **The server owns the world.** It runs headless, in real time.
  - After every second tick, it sends each client what that client sees, against the latest state
    the client has. Sending every second tick halves a client's download.
  - A thread of its own writes the states. So the main thread's time doesn't grow with the clients
    or the world.
  - A client refuses the tool API's edits (`net.no_edit`), because the server's next state would
    take them away.
- **Clients predict their own player, and correct.**
  - A client runs ahead of the server by the round trip plus a margin, only on its own inputs.
  - It predicts its own player exactly, and the other players as their last commands set them.
  - A client compares each state's world hash and sent resources with its prediction. When they
    differ, it takes the server's world and runs the later ticks again, like rollback does.
  - A thread of its own, `gg-net-read`, reads each state into the client's copy of the server's
    world. So a state's load holds a frame at most 4 ms: the frame that starts a read waits that
    long for it, and a later frame takes it. The main thread still decodes each state: it
    decompresses and rebuilds at most 64 MiB.
  - A state read more than half a second behind the client's ticks corrects nothing, and a run of
    them warns once (`net.late_state`). So a correction runs at most that many ticks again.
  - A client makes its physics again from each state ([Physics](#physics)). So it predicts bodies
    in contact only near the server's, and corrects at each state while they touch.
  - Commands of a queue that edits go only to the server.
  - A client runs its own scripts, never its server's text ([Trust](#trust)). It loads them only as
    it starts, so a script saved during a session reaches a client at its next start.
  - A development client whose scripts differ from its server's warns `net.scripts_differ` as it
    joins. Its predictions then part from the server's, and states correct them. Where their
    components differ, it may also log `snapshot.changed` and `net.desync`.
- **Each client sees the cells near its own streaming sources.** Its streaming sources are those
  whose `Owner` names its player.
  - The client's states, its hash (`World::hash_seen`) and its physics hold only that view.
  - A client brings no cell in itself.
- **The other players draw between the server's states**, about five ticks behind the latest.
  - So a collision with another player happens where the client predicted it, ahead of where it's
    drawn.
- **A server holds what it keeps for its clients within bytes.** The states it keeps, the worlds in
  flight to joiners and a joiner's time to take its world are on
  [the server's root](crates/gg-engine/src/net/server.rs).

### Trust and transport

- **A session takes only runs of its own build.**
  - A host or a server refuses a run of another app, engine, layers or build (`net.refused`).
    Builds that simulate differently part at every tick.
  - A game names its build by two digests: of its source, which its build script makes
    ([build.rs](crates/gg-api/src/build.rs)), and of the package it reads.
  - So runs of one source and package join each other, at any OS or machine that built them. CI's
    reference hashes keep the simulation alike on each.
  - An app that names no source, such as the sandbox, is named by its executable's bytes. Those
    bytes differ between machines, because rustc writes paths into them.
- **A session is kept to the runs given its code, and hosted only by the run that holds its key.**
  - A host or server holds a key, an X25519 key pair. Its code is the first 100 bits of an HMAC of
    the key's public half: 20 symbols in fours, as `7KQ2-9XMB-4TZD-P0WH-3RNA`, to type or paste.
  - A host or server prints its code (`code <CODE>`). A joiner or client is given it (`--code` or
    `GG_CODE`), or the host's key file, as `gg run --peers 2` gives both peers.
  - A host makes a key for each session, so each session has a code of its own. `--key` keeps a
    host's or server's key in a file, so its code stays the same across restarts. By default the
    file is beside the game's settings, in its per-user folder. Only the user reads it, and no log
    names the key or the code.
  - The code keys each connection's Noise `NXpsk0` handshake, through `snow`. Lockstep and rollback
    peers, servers and clients all shake hands so, direct and through a relay.
  - The handshake refuses a run without the code at its first message.
  - The host's answer holds its key, sealed, and proves the host holds the key's private half. The
    joiner refuses a key the code doesn't name (`net.not_host`). So a run given the code can join,
    as any client can, but can't pose as the host.
  - Why NX: NK would need the whole key before the first message, 52 symbols to type. XK and XX
    send the joiner's key too, which nothing checks.
  - Why 100 bits: a first message recorded on the path lets someone test codes against it offline,
    2¹⁰⁰ of them. A run with the code that would pose as the host must find a key with the same
    code: 2¹⁰⁰ keys, or 2⁸⁰ to match any one of a million codes.
  - The first message holds nothing fresh, so one recorded on the way passes again. So a
    connection takes a joiner's place, or becomes a client, only once its first frame opens under
    the handshake's keys. A recording can't seal one.
  - The handshake's keys seal the stream and each packet (ChaCha20-Poly1305). So what the runs send
    after the handshake can't be read, forged or played again.
  - Each end's own keys go into the handshake's keys. So a code found later opens no link made
    before.
  - Why not QUIC: it would rewrite every link for congestion control and migration, which the
    engine doesn't need yet.
  - Why not a MAC only: it would leave a server's states readable on the path.
- **A one-use invitation pairs two players without typing the full code.**
  - Use `--host --invite --relay tls://relay.example.com:7800` for a fresh session.
    Give the invitation to one player. They use `--join` on the same relay with `GG_CODE` or `--code`.
    Both players need the same game build. Servers and saved keys use full codes.
  - The first five of twelve random symbols select the relay room. The remaining seven stay
    private. [SPAKE2](crates/gg-engine/src/net/secure/invite.rs) supplies the first Noise handshake's
    pre-shared key. Anyone given the invitation can take either role before pairing.
  - The host accepts at most five pairing attempts in five minutes. A joining run tries once.
    The first authenticated exchange spends the invitation before the games compare builds.
    A failed pairing can require a fresh invitation.
  - The joiner keeps the full code of the authenticated host in memory for reconnects.
    Reconnects to the same room use the ordinary handshake, even after the invitation expires.
  - A relay that requires host certificates needs a host started with the explicit credential
    flags. A game's menu never reads these files.
- **A listening run holds each connection to one deadline, and caps the handshakes under way.**
  - A connection's handshake and first frame must end within 5 s together, whatever it sends.
  - The caps are by address and through the relay, and a handshake keeps its place until the main
    thread takes its end. So strangers without the code hold bounded threads and memory, even while
    the run draws no frames ([handshake.rs](crates/gg-engine/src/net/handshake.rs)).
  - A run shuts a link's connection as it drops the link: a server's to a client, a client's to
    its server, and a lockstep peer's to the other, refused ones included. So the link's threads
    end whatever the other end sends.
  - A hello comes once a link, and a second loses the link. A run refuses a link only before its
    world is sent, so a refused link has only a few short lines to write, its refusal last.
- **A link holds what it reads ahead and what it has to write within bounds.**
  - Its reading thread reads no further while the lines the main thread hasn't taken pass 32 MiB,
    or 1 MiB on a server's link to a client. TCP then holds the other end back, so a run whose
    frames stop, such as for a file dialog, holds no more.
  - Lines that wait so for 10 s lose the link, as the other end's writes stop for as long.
  - A frame takes at most 4,096 of a link's packets, and leaves the rest to the OS.
  - A text that would take what a link holds unsent past a world and 32 MiB isn't sent, and the
    link is lost. So an end that reads at a trickle holds at most about a world of the other's
    memory, such as a peer that says it joined and desyncs again and again.
- **Runs behind routers meet through a relay** (`gg-relay`). Each run connects out to it.
  - A regular session's room on the relay is an HMAC of the code, and so comes from the host's key.
  - The relay sees the room. It can't find the code, nor read or forge what it carries.
  - A run given another full code asks for a room no host holds. A run with the room but not the code
    fails the handshake. A run with the code but not the key that takes the room fails every
    joiner's and client's handshake. Only the runs check the key that owns the session.
  - Use `tls://relay.example.com:7800` in the manifest or `--relay` for an internet relay.
    The relay takes `--tls-cert` and `--tls-key` together and requires TLS 1.3
    on every TCP connection. The game verifies the configured name or IP. A TLS failure ends
    that attempt. Bare `host:port` keeps registration in plain text for older relays.
  - A fresh command-line session can choose a region with
    `--relays EU=tls://eu.example.com:7800,NA=tls://na.example.com:7800` on both runs.
    - Give each region one to three letters, the same on both ends. Each address must lead to
      one relay that accepts the host without a client certificate. Keep saved keys and host
      certificates on a single `--relay`.
    - Before printing a code, the host or server probes up to eight regions in parallel for
      three seconds. Each probe verifies TLS without sending a room or credentials.
      The shortest TCP and TLS setup wins, excluding DNS. Configuration order breaks ties.
      If none succeeds, the run ends with `net.relay` before printing a code.
    - Share the whole code, including the prefix such as `EU:`. A guest looks up that region in
      its own list. It never takes an address from a code or tries the invitation elsewhere.
      Reconnects and registration retries stay in that region because only its relay holds the room.
    - This measures the host's path. The guest's path and permission to register are unknown
      until the runs connect.
  - The [local launcher](apps/relay/demand/README.md) starts a temporary relay only for a host.
    Guests look up an existing region without sending the invitation. The launcher keeps the host token.
    - A command-line session gets a temporary trust bundle before the timed probes.
    - A game's menu asks on a worker when the player chooses to host or join.
      The session pins one loopback relay certificate through registration, ticket pickup and reconnects.
      A later session asks again. The process's system trust stays unchanged.
  - A temporary relay can exit after an idle interval (`--idle-exit`, in seconds).
    The interval begins once rooms, reconnect leases, waiting tickets and pairs are gone.
    Probes never reset it. The relay closes registration under the room lock before stopping.
  - The relay polls both identity files every second, independently of host trust. A single
    PEM path for both gives one atomic replacement. A bad update leaves the active key and
    chain in service. A good one starts a fresh TLS session cache for new connections.
    Existing connections keep their configuration, registrations and pairs.
  - On Unix, a separate [scheduled job](apps/relay/gg-renew@.service) can renew a relay or
    host bundle. Only this job runs the operator's issuer. It checks the key, usage, chain
    and relay name against independent trust before replacing the file. A separate check
    can confirm the active fingerprint before the operator retires the old certificate.
  - A [local monitor](apps/relay/monitor/README.md) checks the listener, renewal, resources and
    recent errors every five minutes under systemd. It opens no game room.
  - The game loads trusted roots once. [rustls-native-certs](https://docs.rs/rustls-native-certs/latest/rustls_native_certs/fn.load_native_certs.html)
    reads the system's roots unless `SSL_CERT_FILE` or `SSL_CERT_DIR` names a replacement.
  - TLS protects the room, lease and tickets on the way to the relay. The host's registration
    stays in TLS. Each paired stream leaves TLS before the runs start Noise. UDP binds and proofs
    are unchanged. TLS authenticates the relay to a run. The runs still authenticate each other.
  - A relay accepts any host by default. With `--host-ca`, it checks a TLS client certificate
    against a dedicated set of issuers on each registration and lease reclaim. This authorizes
    hosting on the relay. It grants no particular room or session key.
    - Only an explicit `--host` or `--serve` with one `--relay tls://host:port` takes
      `--relay-host-cert` and `--relay-host-key`. The host loads both files before listening.
      Never put these credentials in a game package. See [deployment](apps/relay/gg-relay.service).
    - The host watches both files and checks them again on reconnect. A second TLS connection
      proves the replacement key while the registration keeps taking joiners. TLS exporters
      bind the renewal to both connections. The lease alone cannot renew a live registration.
    - The relay checks both chains against current trust before replacing the registration's
      chain. The room, lease and pending tickets stay with the original connection. A failed
      renewal leaves its authorization and expiry in effect.
    - `--host-crl` requires one full numbered revocation list per issuer in the chain.
      The host's chain needs current lists signed by its issuers.
    - Each issuer name keeps its highest published CRL number and issue time across reloads,
      even after removal. Reusing a number requires identical signed fields.
      `--host-crl-state` verifies signatures with operator-supplied certificates and saves
      that history before activating a bundle. Only `--host-ca` grants trust to a root.
    - The relay polls the host trust files every second. It rechecks registered hosts on a
      change and every 30 seconds for expiry. A failed update keeps the previous trust
      in effect, including its expiration times.
    - Monitoring checks the active certificates and lists even on an idle relay. It compares
      saved history with the relay's copy without changing either. The verifier still
      enforces certificate validity and CRL freshness on each host's chain.
    - Losing authorization ends the registration and cancels its pending tickets. The usual
      lease still applies. Established pairs keep their streams and datagrams.
    - `--host-ip` also limits registrations, renewals and reclaims by source IP. Everyone sharing an IP
      passes the same address check. Neither check applies to joins or ticket pickups.
  - Packets go direct by UDP hole punching where the routers let them. They go direct only while
    both ends hear each other directly, so a path that works in only one direction is never taken.
    A direct path that stops, as while one end stops at a script's breakpoint, is probed until it
    works again.
  - Each end probes the addresses the other names, and where the other's packets come from.
    Packets go direct only to one of them the other end proved (below).
  - The stream stays on the relay, because TCP's hole punching gets through fewer routers.
  - Why not TURN: it relays only UDP. Why not iroh: it would rewrite the links on QUIC. The engine's
    relay carries both UDP and TCP.
  - The relay builds on gg-core, gg-diag and gg-sha256, and on no other engine crate.
- **A relay sends a pair's datagrams only to an address that its end proved it receives at.**
  - A bind from an address the relay hasn't bound is answered with a proof: an HMAC of the address
    and the end's token under the relay's own secret. The bind that echoes it binds the address.
  - So neither a forged source nor a token seen on the way aims a pair's datagrams at an address
    that never received its proof. The relay sends an address it hasn't bound only proofs, each
    smaller than the bind it answers.
  - An end proves its address again every 15 s, and the relay forwards nothing to an address proved
    30 s before. So an address an end has left, such as a router's port since given to someone
    else, gets its datagrams for 30 s at most.
  - Why a proof the relay keeps nothing for: a flood of binds from forged sources costs it no
    memory.
- **A room stays its host's for a lease after its host's connection to the relay ends.** So a run
  with the room can't take it from a host that loses its relay for a moment, and keep the joiners
  and clients that come meanwhile out.
  - Before registration or after a lease ends, another allowed host with the room can take it.
    It can't pose as the host, but it can keep joiners out ([DEFECTS.md](docs/DEFECTS.md)).
- **A relay caps open connections and new connections per second** (`relay.refused`).
  - All listeners share both limits, in all and per IPv4 address or IPv6 /64. Closing a
    connection frees a slot. Only time refills the allowance for new connections.
  - Each end also has stream and datagram rates (`relay.limited`). See
    [gg-relay's root](crates/gg-relay/src/lib.rs) for the limits.
- **A player's commands steer only that player.**
  - Each field `player` of a command that holds an integer must name the player whose inputs carry
    it. Otherwise every run refuses the command alike (`net.bad_command`).
  - The field may be at any depth: the command's own, or a struct's, variant's, list's or option's
    within it. An integer in an option or a one-field tuple struct counts too.
  - A server's own commands may steer any player, and aren't checked.
- **TCP carries what must come whole and in order. UDP normally carries the other inputs and states.**
  - Relayed links carry packets on the sealed stream until authenticated datagrams confirm both
    directions. They return to the stream when confirmation stops. UDP probes continue during fallback.
  - `net.stream` reports switches. `net.traffic` counts packets carried on the stream and those
    dropped at its backlog limit. Each packet uses one path.
  - The stream sends each new tick's inputs once. Each UDP packet repeats the inputs the other
    end hasn't acknowledged. A lost packet loses no inputs.
  - Packets go direct only to an address the other end has proven it receives at. An end first
    probes the address, at most ten times a second, with a 33-byte packet carrying a random
    challenge. The other end echoes the challenge on the stream.
  - Without a relay, every packet goes direct, to the port the other's hello or `world` names, at
    the connection's IP. Packets sent before its proof are lost. A proof runs out after 30 s
    without another answer, as while the other end stops at a script's breakpoint. The end then
    probes on, so packets go again once the other end answers.
  - So an end can't aim the other's packets at an address it never received at, by the addresses
    and ports it names or by a forged source. Such an address gets only probes.

## Trust

A run takes each party that reaches it as trusted, as a friend, or as a stranger. What a friend or a
stranger can reach is held in full. What it can cost is held by budgets, and by backstops that end
what the budgets miss.

| Who | Is | So |
|---|---|---|
| The user's own processes | Trusted | They hold the tool API's token ([the tool API](#the-tool-api)'s Trust) |
| A lockstep peer | A friend | A joiner runs its host's mods, held to its own grant. A development build's joiner runs its host's scripts too, as it takes its host's edits. It drops those of its own that its host lacks (`net.scripts_differ`). A joiner without `dev` runs only its own scripts, and leaves a host whose scripts differ (`net.scripts_differ`). A joiner writes no saves file, nor does a run restored from a snapshot of its world. Only the host sends scripts, scene files and renewals |
| A mod | A stranger | It's held to its grant, budget, deadline, spawns, prints and memory, and what it adds to the world ([Game code](#game-code)'s Mods) |
| A server and its clients | Strangers both ways | A client's commands steer only its player. A client runs its own scripts and writes no saves file, nor does a run restored from a snapshot of its world. It holds its server's mods to its own grant. A client holds the code but not the server's key, which the code names, so it can't pose as its server to other clients |
| Anyone without the session's code, and the relay | Strangers | [Trust and transport](#trust-and-transport) |

**What it reaches.** Checks hold these where a party's data and calls enter the run. A way past one
is a defect to fix at once.

- Neither a friend nor a stranger faults the run: no panic, and no read or write out of bounds.
- Neither does lasting damage: harm that outlasts the run, as to its files, saves, settings or disk.
- Neither aims the run's traffic at anyone else ([Trust and transport](#trust-and-transport)).
- A stranger runs no code with the game's grants, and reaches nothing past its own.

**What it costs.** Time and memory, up to a run that hangs or runs out of memory.

- A friend may cheat, desync (`net.desync`), stall the session or end it.
- A stranger may slow a run, and may end it once. It can't keep a run hung, and a game that starts
  again after it starts without it, until the player lets it back.
- Budgets come first. They count alike on every peer, so a script past one fails as an error and its
  session goes on. The rest of this section lists them, with a mod's in [Game code](#game-code)'s
  Mods and a link's in [Trust and transport](#trust-and-transport).
- Backstops end what budgets miss, by the clock:

| Past | Ends | Then |
|---|---|---|
| 1 s of a mod's calls in a tick | The mod, for the run (`mod.deadline`) | The run plays on without its scripts. A lockstep or rollback peer leaves its session first, because the other peer's clock differs (`net.mod_deadline`) |
| 15 s in one tick or one drawing of the world, a load several times as long as a fair one takes, or minutes of any of them at over 2 s each | The run, once a stranger is in play (`engine.hung`) | A shipped windowed game starts again by itself, outside the session, and only once ([hang.rs](crates/gg-engine/src/hang.rs)) |
| A run that ended badly with installed mods in play | Their next load (`mod.held`) | A shipped windowed game asks, as it starts, whether to play without them ([mods_in_play.rs](crates/gg-engine/src/mods_in_play.rs)) |

- A build with debug assertions gives longer, because it runs slower.
- A run out of memory ends itself. So it's ended once, like a hung one, though it starts nothing
  again.

- A cost the budgets miss goes in [DEFECTS.md](docs/DEFECTS.md), like any defect. It's due only
  where it hangs a run that no backstop ends, or where fair games and players meet it.
- A limit meant for strangers leaves fair games and players room. A game's own scripts get more than
  a mod's, and a player on a slow link still joins.

The budgets on memory:

- An allocation past its VM's memory limit fails as a script error. The limit bounds the VM's own
  heap, which holds the engine's errors a script gets, as strings. What the VM keeps outside its
  heap for as long as it lives, its handles, lowers its limit as they're made.
- What a mod's scripts add to the world fails past 1 GiB of world (`script.world_full`), declared
  defaults included. A game's own scripts add and save without bound, like Rust code.
  - The world is measured from its content, never from capacities or a VM's memory, so every peer
    refuses at the same call. It counts each table, empty or not, what rapier keeps for each body,
    collider, character and joint, scripts' components that left their entities, and the most that
    the engine's types in [docs/LUAU.md](docs/LUAU.md)'s sandbox make, such as a generated map's
    tiles. What else the engine makes counts once made, or not at all
    ([DEFECTS.md](docs/DEFECTS.md)).
  - Each call counts what it adds before it copies, with the table it moves an entity to where none
    holds those types yet. What it makes past that count, such as a prefab's instance or the room
    a number calls for, counts once made, and the call is undone past the bound. Those counts read
    only integers, text and handles, which tweens don't ease.
  - Calls that count nothing pass in a full world: a text, number or save that makes no more, a
    floor taken up or laid over another, a tile world's tile set again, and calls that only take
    away to a table made already. A carve counts the most it could add.
  - The engine's steps hold what they make to a most: an emitter's bullets by its count for their
    ticks, by marks scripts can't take away; a spawner's instances by its `most`; their
    drops by 65,536 of each prefab, or that `most` where it's more; a tick's hits and a swing's
    struck. A swarmer counts what it drops.
  - Once the tables' room passes 64 MiB together, every 8 ticks a table that held at most a
    quarter of its room keeps room for twice its rows, so the room a mod fills and frees doesn't
    outlast its rows. Below that, tables keep their room, so their rows come and go without
    allocating.
- A `Rewind`'s copies of the world count at most 1 GiB together, past which the oldest go. A copy
  past that alone is kept alone. The room counts the world once, so a `Rewind` a mod gives, raises
  or tweens counts as any component.
  - A copy counts its content as the world's measure does, the slots its entities left, and a
    constant for the rest, the record of a refused scene change at its most among it. The count
    reads only what every peer holds alike, so every peer drops the same copies.
  - Copies share the world's component types. A copy goes into the memory of a slot whose room
    is at most 4 times its count, else into memory of its own. Spare slots, left by a join's
    forget, a playback or an author's edit, keep their old copies until reused. They count within
    the 1 GiB with the copies kept, and past it they go. So beside what DEFECTS.md lists, the
    ring's memory, spare slots and all, stays within about 5 times its count
    ([DEFECTS.md](docs/DEFECTS.md)'s Scripts).
- A world from another run loads within a budget past its bytes, which
  [budget.rs](crates/gg-world/src/ecs/budget.rs) holds with its charges (`snapshot.too_large`).
  - That holds a joiner's load of its host's world or parted world, and a client's of its server's
    first world and of each state after. A load past it changes nothing. A joiner leaves, and so
    does a client refused its first world. A client refused a later state drops it.
  - A client loads each state off the main thread ([A server and its
    clients](#a-server-and-its-clients)).
  - A game's loader that builds or keeps more than its charge passes the bound unseen
    ([DEFECTS.md](docs/DEFECTS.md)'s Networking).
  - A restore warns of its load's first 16 changes one by one, and of the rest by their count
    (`snapshot.changed`).
  - Such a world holds none of rapier's state. The load makes physics again from the components,
    charging each part before it's made ([Physics](#physics)).
  - A host's or server's snapshot holds only what a run sends, in at most 2^20 lines, its scene
    files' texts at most 16 MiB ([snapshot.rs](crates/gg-engine/src/snapshot.rs)). So does each
    scene text its cells keep.
- What a session holds of the world beside the world itself is bounded in bytes: a peer's copies
  ([Peers](#peers)), a server's kept states and joining worlds ([A server and its
  clients](#a-server-and-its-clients)), and what a link reads ahead and holds unsent ([Trust and
  transport](#trust-and-transport)). Beside the world's measure, a peer's copies count the room
  of its slots, IDs and tables. They leave out rapier's contact pairs and islands, and resources
  other than events and `Gone`, which the measure leaves out too, and the room a copy's lists grew
  to in a spare's memory ([DEFECTS.md](docs/DEFECTS.md)).
- A run's log file stops at 1 GiB. A run's start keeps 1 GiB of its app's earlier files, removing
  the oldest ([Diagnostics](#diagnostics)).
- A run finds the scene files that come with another run's world by their authors, under its own
  asset root, whatever paths that world names. A save writes the open scene and its cells' files
  only into the project's scenes folders, whatever cells' folder that world names ([Project
  state](#project-state)).
- Known gaps are [DEFECTS.md](docs/DEFECTS.md) rows whose last column says they're due.

## Diagnostics

Diagnostics are data, so agents and tools can act on them as reliably as people read them.

- **Logs** go through `tracing` with structured fields, filtered by `RUST_LOG`.
  - A run prints readable lines to stderr. It keeps stdout for machine-readable output.
  - The JSON log keeps edit numbers and snapshot boundaries even with a quiet console. Each
    edit names its first operation without its values. Neither event prints to stderr.
  - A run writes every event as a JSON line to a file, and logs the file's path as it starts
    ([log.rs](crates/gg-core/src/log.rs); for where, see `log_dir` in [gg-engine's
    root](crates/gg-engine/src/lib.rs)). The file's size, and how many earlier files a start keeps,
    are bounded there.
  - A run's last events stay in memory for the tool API's `logs`.
  - An embedded run prints no lines, because its tool shows its events.
- **Errors and warnings name their subject.** Each one carries:
  - a stable code, a dotted name such as `gpu.device_lost`;
  - what it's about: an entity's ID (a despawned one's handle), an asset path, a render pass, a
    shader's file and line, or a scene's line and column;
  - the next step, where there is one, such as `cargo gg fetch`.
  - What outlives an entity, such as a pick or a queued message, keeps the entity's ID, not its
    handle.
  - A layer that can't go on ends the run through `Context::fail`, not a panic. The layers detach,
    and the status is 1.
  - A layer that can't load returns the error from `Layer::load`. That ends the run before any layer
    attaches.
  - A panic logs `log.panic` before the process ends.
- **Codes are declared once**, by the crate that emits them, in its `codes.rs` ([gg-diag's
  root](crates/gg-diag/src/lib.rs)).
  - gg-diag's `codes!` makes a constant for each code, whose one doc line says what it means. It
    makes `ALL` too: each code with its meaning.
  - A code is `area.name`, each part snake_case. Its constant is the code in upper case with `_`
    for `.`, as `RELAY_START` is `relay.start`'s. The build refuses any other, so a code read in a
    log finds its constant.
  - gg-diag's registry test compiles every crate's `codes.rs`. It refuses a code two crates
    declare, and a `codes.rs` it doesn't include. Another crate emits a code by its declarer's
    constant. Crates above gg-engine name gg-world's as `gg_engine::world_codes`.
  - gg-core's `Error` takes only a `Code`, so every error's code is one that a `codes!` declares.
    A log event gives its code as text (`code = codes::RELAY_START.as_str()`), which the log's
    readers match.
  - A game declares its own codes the same way, in its `src/codes.rs`, through gg-engine's
    re-export `gg_engine::codes!`. They are the game's own: the registry reads only the engine's
    `crates`, `apps` and `tools`, so it neither includes nor checks them.
  - A test that stands in for a game declares its codes in a `codes!` block of its own.
- **What a diagnostic is about is data**, gg-diag's `About`: an entity's ID, an asset's ID, a file's
  path, line and column, and a component and its field, each known or not.
  - gg-core's `Error` carries one (`Error::with_about`). The message still names the subject, for
    people.
  - The tool API answers a failure as gg-api's `Failure`: its code, its message, and its `about`,
    left out of the JSON while nothing is known. Every failure an answer or the session file holds
    is one: an error, `types`' `refused`, `assets`' `problem`, `apply`'s `not_kept` and `cold`.
- **Panics in shipped builds.** `log.panic` holds the backtrace, at any `RUST_BACKTRACE` setting.
  - `log.panic` also holds its `frames`, each a module and offset, such as `Shards.exe+0x12a4f0`
    ([frames.rs](crates/gg-core/src/log/frames.rs)).
  - `Starting GGEngine` names the build's source digest, like the symbols' `build.txt` does.
  - The symbols `gg ship` keeps turn frames into lines offline. A player's machine can't do that.
    - Windows: `llvm-symbolizer --obj <symbols>/Shards.exe --relative-address <offset>...`. Visual
      Studio installs `llvm-symbolizer`, which finds the PDB beside the executable.
    - Linux: `addr2line -f -C -e <symbols>/Shards <offset>...` (binutils 2.36 or later demangles
      Rust's symbols).
    - macOS: `atos -o <symbols>/Shards.dSYM/Contents/Resources/DWARF/<executable> -l 0x100000000`
      and each offset plus `0x100000000`.
- **Validation messages** become events with their VUID and the debug names of the objects
  involved.
  - A run that can't validate synchronization warns `gpu.no_sync_validation`, saying why.
- **Captures.** Under RenderDoc's layer, `--capture N` captures frame N, headless too.
  - The run logs the capture file's path.
  - Everything the engine makes shows by its debug name ([gg-renderer's
    AGENTS.md](crates/gg-renderer/AGENTS.md)).
- **Profiling.** Zones (`gg_core::zone!`) show in Tracy beside each pass's GPU timestamp.
  - Zones compile to nothing without the `tracy` feature.
  - The engine also times every frame itself, part by part, for the Performance panel.
  - A run that doesn't end in an engine error logs `engine.perf`. It holds the frame times and where
    they went, the ticks, the process's and the world's memory, GPU and build. Agents compare builds by these runs.
  - A rendering run logs `engine.loaded` once loaded. Each load logs its time under its own code
    ([main_loop.rs](crates/gg-engine/src/main_loop.rs)).
  - Each run logs `engine.system` as it starts and ends: what the machine was doing, so a slow run
    shows whether another process, the battery or heat slowed it. The tool API's `system` answers
    the readings as the run goes ([system.rs](crates/gg-engine/src/system.rs)).

## Events and layers

An app is a stack of layers, then overlays above them. Its `main` describes the stack on `App`.

- Each layer first loads: it makes what it draws with and registers its component types.
- Each layer then attaches, building the world.
- A run restored from a snapshot calls `Layer::restored` instead of attaching. So a layer that
  spawns as it loads panics.
- [`Layer`](crates/gg-engine/src/layer.rs) has the rest of the lifecycle.
- The engine turns winit's, gilrs's and GameController's events into its own, so apps and games
  never see their types.
- Gamepads come through gilrs, and on macOS through Apple's GameController where it takes the pad.
  - GameController has rumble and knows each pad's layout. gilrs has no rumble on macOS.
  - A pad reports through only one of them ([claims.rs](crates/gg-engine/src/pads/claims.rs)).
  - A pad that reconnects keeps its number, known by its name where nothing better tells.
- Events go down from the top overlay until a layer handles one.
  - Releases, sticks and triggers back at rest, and the loss of focus, reach every layer. So no
    layer is left holding what it saw pressed.
  - A stick or trigger that a layer handles away from rest reaches the layers below it at rest.
- Ticks, updates and UI go up from the bottom.
- Headless runs have no window or gamepad events. Their layers still tick, update and draw UI.

egui is the development UI. In development builds, egui is the top overlay.

- egui sees every event first and keeps what it wants, but never keeps a release.
- The tool API's input takes the same path. egui's next pass hears it, and the layers get what egui
  doesn't keep.
- An app that draws no egui UI stops running egui.
- The dock, through `DevUi`, is the engine's own, because egui's docking crates can't put a panel
  in a window of its own.
  - Panels dock around a central area that stays the game's.
  - Panels can also float, over the main window or in windows of their own.
- Tools take a dockspace (`App::view_panel`). There the game's view is a panel too but never leaves
  the main window, whose input alone reaches the layers.
- Tools draw their windows' title bars (`App::custom_title_bar`). Games keep the OS's frame.

A game starts as just the game. Its development build's debug overlays (`App::debug_overlays`) show
nothing until turned on.

- The key below Esc opens the overlays' bar. The bar takes the mouse while open, so a grabbed cursor
  is let go.
- `--overlays` and the tool API's `overlays` also set them. The last set is kept for the next run.
- Stats and the Inspector's panels are egui's.
- World overlays draw lines with the world, as colliders' outlines do, so captures show them.
- The Render menu's view mode and passes go under the viewport's.
- A game names its own overlays as it asks whether each is on (`Context::debug_overlay`).

A game's own UI is separate from egui ([A game's UI](#a-games-ui)). It draws on the view's canvas
(`Context::canvas`): panels, text and sprites, anchored to the view and scaled with its height. They
draw into the view, so captures show them.

Input enters the simulation only as commands.

- A layer polls `Context::input` for what's presented, or binds `Actions` and queues each change of
  an action's value.
- A layer may share its actions' changes (`Actions::event_shared`), so a game needs no Rust to act
  on them.
  - Each change is input of the engine's own, in the queue a UI's presses take, naming the action
    and the run's player.
  - The world keeps each player's values from change to change, in a saved resource. So rollback,
    snapshots and joiners have them. Scripts read them through `gg.action`
    ([docs/LUAU.md](docs/LUAU.md#actions)), and Rust ticks through `World::action_state`, with no
    commands of their own.
  - A world brought back between ticks lets go of the run's player's actions, by input, because
    its layers no longer see them held.
- A layer may bind its actions from a data file (`Context::load_actions`), so a game binds a new
  key without Rust.
  - The file holds what `gg actions` lists, as RON, and names each action by a string.
  - A development build binds the file again as it's saved, letting go of what was held.
  - A game `gg new` made binds its actions so. Its Rust acts on its own action, the steer, by name.
- Otherwise what an action holds is a component that its commands set.
  - So a tap between two frames applies at one tick, and a hold applies at every tick.
  - Snapshots and replays keep it.
- A recording holds actions' changes, never keys. So binding actions to other keys changes nothing
  in a recording.
- A layer lists its controls (`Layer::actions`). The list holds its bindings, what each action does
  in the game's units, and what it reads apart from actions, such as a look or a click.
  - So an agent learns a game's controls from the tool API, not from its code.
- The tool API's `input` sets an action by name through a binding's events. The game hears what a
  player's keys or stick would send, nothing more.
- Mouse look adds up the mouse's raw motion into a command of its own (`Queue::look`). Motion is a
  distance moved, not a value like an action holds.
  - Frames and ticks beat, so a frame's motion is shared among ticks by the time each simulates. Were
    the next tick to take it all, a view at 60 frames a second would nearly stop 4 times a second.
  - A command pushed after motion comes after all of it, so a shot goes where the player looked.
- Where the pointer points in the world is an action's value (`Binding::Pointer`), so scripts build
  and dig where a player points with no layer of the game's passing it.
  - The point depends on the peer's camera, so the engine reads it where input is read: as each
    frame starts, where the cursor meets the plane z = 0 through the view as drawn.
  - It's shared like any action's change, so peers, rollback and recordings carry each player's
    own. A tick takes one point an action, the last its frames read.
- A gamepad's stick can stand in for the mouse (`Context::set_stick_as_mouse`). It moves the pointer,
  or looks about while the cursor is grabbed. So a game that aims, builds or looks with the mouse
  plays by gamepad with no second way to aim, and recordings hold the same commands.
- Losing focus lets go of everything held: keys, buttons, actions and pads. Not every platform
  reports the releases that happen out of focus.
- Escape and a pad's Start are the game's. What it leaves pauses a game with a
  [front end](#front-end).

### A game's UI

A UI file says how a UI looks and moves, and code says what's true. Code sets data by name and hears
events by name, and never builds or styles a node.

- Markup suits what people and agents change most: they save a file, and a running game shows it.
- The language isn't HTML and CSS. It has no cascade, selectors or arithmetic: a node names one
  style, a style has blocks for states such as `focus`, and code computes. So what a node looks like
  is in one place.
- One theme restyles everything, the engine's menus too: its corners, colors, type, timing and
  sounds. Brutalist or soft is a theme's choice.
- What moves is said once, in a style: how a property gets to a new value, and how a node enters and
  leaves. Under the player's reduced motion, every UI only fades.

The engine is gg-ui's host ([game_ui](crates/gg-engine/src/game_ui/mod.rs)).

- A layer adds a UI (`Context::add_ui`), or a folder's (`Context::add_uis`), and drives it through
  `GameUi`. Scripts set the same data by name from their ticks, and their sets apply as each tick
  ends.
- Setting the same value again costs a comparison, so a layer sets everything each frame. It reads
  the world as it does (`Context::uis_and_world`). A steady frame allocates nothing.
- A UI moves by real time, whatever the world's time scale, so a menu moves over a held world.
- It's laid out in units of the view's height over 1,080, and text is drawn from distance fields. So
  it's as sharp at 4K as at 1080p.
- Keys, pads and the mouse work every UI without a game's code. Prompts show what the player's own
  bindings are, for the device they used last. A pad's buttons and the mouse's are pictures, which the
  engine's fonts draw as characters ([icons.rs](crates/gg-engine/src/font/icons.rs)).
- A save is taken with the focus, the data and what moves kept. One that's refused warns with its
  line and column, and the UI stays as it was until a save mends it.

A UI's state belongs to the run, not the world. Each lockstep peer has its own, and none of it is
hashed, snapshot or recorded.

- So a script sets UI state but never reads it.
- What players press and change is input of the engine's own, so a game needs no Rust to act on it.
  - `GameUi::event` queues each press and change, naming the UI, the node and the run's player.
  - The queue travels like a layer's, at the index past the layers. Recordings, peers, rollback
    and SyncTest carry it.
  - The next tick reads it, and only that tick: scripts through `gg.ui.pressed`,
    `gg.ui.pressed_item` and `gg.ui.changed` ([docs/LUAU.md](docs/LUAU.md#a-games-ui)), Rust through
    `World::ui_pressed`, `World::ui_pressed_item` and `World::ui_changed`.
  - The layer still gets each press, for Rust to act on.

### Front end

A front end is what a game shows from launch to exit around its play: the engine's mark, the game's
title over a live scene, its menus, its settings and its pause
([front_end](crates/gg-engine/src/front_end/mod.rs)). A game adds one with `App::front_end`, and
needs no other code.

- Its pages are UI files like a game's. A game's file at a page's path replaces that page, and its
  theme restyles them all.
- It's the run's own. No world, hash, recording, snapshot or session knows of it. The scenes it opens
  are input that the engine queues for the next tick, so recordings and peers carry them. A layer may
  take them instead (`Event::OpenScene`).
- A tick or a script takes the player elsewhere behind the same fade: to the next level, to this one
  again, to the menu or to the credits (`World::open_level`).
- It remembers how far the player has come, apart from the game's saves: the scene that Continue
  opens (`FrontEnd::continues`), and the locked levels they've reached (`Level::locked`). No tick
  reads it, and a guest in another's world adds nothing to it
  ([progress.rs](crates/gg-engine/src/front_end/progress.rs)).
- What an app keeps for its user is never written over unread: saves, settings, controls and
  progress. Each file has a backup, which takes its place if it's damaged, and the main menu says
  so. A thread writes the files, because a flush to the disk can take longer than a frame
  ([state.rs](crates/gg-engine/src/state.rs)).
- A shipped game first opens fullscreen, unless it asks for a window (`App::windowed`), and then as
  the player left it. So a first run times its graphics at the size they're played at. Development
  builds open windowed.
- A game may open on a launcher (`FrontEnd::launcher`): the game's window, V-Sync, the quality
  preset, the GPU, the sound and its output device, and the button prompts, then Play
  ([launch.rs](crates/gg-engine/src/launch.rs)).
  - It's a run of the game's own executable that loads nothing of the game. So one executable
    ships, with one UI and one settings file, and a pad works it.
  - Its small window has no title bar of the system's: its page draws one, whose buttons minimize
    and close it, so it has no Quit. Windows 11 and macOS round the window's corners and shadow
    it.
  - Its window rows choose the game's window and ask nothing of its own, which is never
    fullscreen.
  - Play starts the executable again with `--launched`, and the launcher waits for the game to end
    with its exit code. So whatever started the launcher sees one run, and a store or anti-cheat
    has one process to start.
  - It shows at each start until the player turns it off in Settings.
  - What it keeps doesn't count as the first run. The game's own run after it still asks a first
    run's questions, and times its graphics unless the player chose a preset in the launcher.
  - It offers no render API and no VR: the engine has one backend and no XR, and a choice that does
    nothing would mislead.
- It takes the player's input above every layer while it shows, and in the dark that a level loads
  in. The game then hears only what's let go, polls nothing held, and has no grab on the cursor.
  Once the input is the game's again, it hears what's still held.
- It holds the world while the game is paused, and while a level loads unseen. In a session, whose
  other players play on, the menus show over the running world.
- A run that nobody can play pauses: its window lost the focus, if the player has it so, or the
  gamepad in use is gone. If that comes as a level loads, the level arrives paused.
- Closing the window fades out like Quit, and asks first if something would be lost. On macOS, Cmd+Q
  and the Dock's Quit close the window ([mac_quit.rs](crates/gg-engine/src/mac_quit.rs)).
- The display stays on while the game is played, because an OS doesn't count a gamepad as use
  ([awake.rs](crates/gg-engine/src/awake.rs)).
- A game draws its HUD only while `Context::in_menus` is false.
- Before it asks the game for a scene, it reads the scene's models on threads. So the menus go on
  meanwhile.
- It sleeps in a run that no player opened: a tool's, a test's or a headless one, unless `--menu`
  wakes it. So what an agent captures and what CI runs is the game as its start scene has it.

The player's settings work in every game without its code
([player_settings.rs](crates/gg-engine/src/player_settings.rs)).

- They're applied as they change and kept for the user, apart from the game's saves. No simulation
  reads them, so a game goes the same under any settings.
- They're written 0.4 s after the last change. A display mode being tried is written only once the
  player keeps it, and a first run's answers once the player continues.
- A first run picks its graphics preset by timing the scene behind the title on the GPU, from the top
  down, while the mark and the first run's pages are up
  ([tune.rs](crates/gg-engine/src/front_end/tune.rs)). A reset of the graphics goes back to that
  preset.
- Past the lowest preset, the first run takes the render scale down, to what the GPU's time asks
  if it went with the pixels, until the machine runs the scene. The first run's page then shows the
  scale beside the preset.
- Each setting of the picture is judged by a picture drawn through what the setting changes
  ([gg.ui](crates/gg-ui/assets/gg.ui)). Settings shows it beside the row. A first run on an HDR
  display goes through them a step at a time, and so does Settings' Calibrate display
  ([calibrate.rs](crates/gg-engine/src/front_end/calibrate.rs)).

  | Setting | Its picture | Why it's exact |
  |---|---|---|
  | HDR | The mark at the paper white, then at three lights up to the peak | In SDR all four are one white |
  | Peak brightness | The mark at the peak, on a field of 10,000 nits | Both are absolute, and the display clips them to one once the peak reaches its own. The display is told its own peak meanwhile, so one that tone-maps by what it's told clips there too |
  | Paper white | The interface's white, beside the mark at the peak | The paper white moves the first and not the second |
  | Brightness | A dark mark on black | Brightness bends every color below white, the canvas's too |

  The paper white scales the view's shadows too, so it's set before brightness.
- The peak and the paper white start from what the OS says of the display, where it says
  (`Context::display_light`): on Windows, DXGI's peak and the SDR content brightness, to the
  sliders' steps. A first run takes them, except where the player already set one, and a reset
  goes back to them. So most players only confirm the steps.
- The quality preset's Custom is the player's own graphics. Picking a preset over them keeps them,
  and Custom picks them back.
- The output device is kept by cpal's ID, which stays across runs and tells two devices of one name
  apart. One that's gone plays on the default until a listing finds it back.
- The GPU is kept by name, and read from the file before the renderer starts. A change takes the
  game's start, so Settings asks to restart, while the launcher's game starts on it anyway. One
  that's gone or can't run the engine gives way to the engine's pick, and `--gpu` overrides it.
- Only GPUs of the best kind present are offered. So a discrete GPU hides integrated ones, and any
  GPU hides a CPU renderer: those run games far slower. `--gpu` still picks any that can run.
- With V-sync off, frames don't wait for the display. They tear only on drivers that can't replace a
  frame that waits, such as macOS's. Where a driver always waits, the setting says so.
- They lie over what the game asks for and don't replace it. A bus is heard at the game's volume
  and the player's, and an effect the player turned off is left out wherever a scene has it.
- The player's bindings lie over the game's, by the action's name and the source the game bound. So
  they outlive a game's update that reorders its controls.
- A game adds settings of its own (`FrontEnd::setting`) and reads them with
  `Context::game_setting`.

## World space

World space is right-handed with +Y up, like glTF's.

- A camera without rotation looks down -Z, with +X to its right.
- glTF assets need no conversion, and scenes, physics and the editor share the axes.

Positions are `f64`, so a world 1,000 km across is as precise at its edges as at its origin. At
those edges, `f32` steps 6 cm.

- These are `f64`: translations, world matrices (glam's `DAffine3`, with rotation and scale staying
  `f32`), physics (rapier's `f64` builds), cells, sounds, bounds, interpolation, the editor's
  handles and the tool API.
- The GPU stays `f32`. Each frame draws relative to an origin of its own (`Context::origin`). The
  origin follows the view in steps of 1,024.
- As the origin moves, the engine and the renderer move what they kept from the frame before. So
  the view goes on without a cut.
- Fog's height and the atmosphere's altitude stay absolute.
- Navigation, Luau's vectors and models' local spaces stay `f32`, as [DEFECTS.md](docs/DEFECTS.md)
  weighs.

## Physics

Physics is rapier's, in gg-sim's `physics` module.

- rapier2d handles bodies in the XY plane, and rapier3d handles bodies in space.
- Both are `f64` builds with `enhanced-determinism`, so a step gives the same bits on every
  platform.
- Games reach physics through components. An entity with a `Transform` and a `RigidBody2D` or a
  `RigidBody3D` is a body.
- A body's collider components are its shape, in its entity's space.
- `step_physics` is a system that a layer's tick runs. It steps 2D, then 3D. A world holding
  bodies, characters or bullets that no layer steps warns `physics.unstepped`, once.

- **Physics' state is the world's.**
  - The state is rapier's bodies, colliders, joints, contacts and what sleeps. It lives in the
    `Physics2D` and `Physics3D` resources.
  - Snapshots copy these resources. Snapshot files hold them through rapier's own serialization.
  - Bodies made again from only their components wouldn't step like the world did.
- **A world from another run holds none of rapier's state.** A joiner's world, a client's states
  and a parted world hold only gravity, the speed cap and contacts, because nothing could check
  rapier's.
  - The run that loads one makes physics again from its components, as a step makes bodies
    ([physics/mod.rs](crates/gg-sim/src/physics/mod.rs)'s `rebuild`). Bodies, characters and
    joints each come in query order, which lockstep's layout hash keeps alike on both peers. Each
    collider goes into the broad phase at once, so characters, motors and casts find their floors
    at the first tick.
  - A lockstep host does it too as it sends its world (`Edit::Renew`), so host and joiner step
    alike from the join. A client does it at each state.
  - Physics starts cold there: contacts' warm starts, sleep, and swept bodies' and one-way pairs'
    state are gone. So a client's predictions of bodies in contact part from its server's at the
    bits, and each state corrects them.
  - A mesh collider is made of the loading run's own model, so a joiner needs its host's model
    files.
- **What would spread is refused.**
  - A body under a parent isn't moved (`physics.child_body`).
  - A component that isn't finite is refused (`physics.not_finite`), so a NaN doesn't spread
    through contacts.
- **A joint is a component of its own**: a `Joint2D` or a `Joint3D` naming both bodies.
  - The joint sits on an entity of its own or on either body's entity. It is not on one body naming
    the other.
  - So a body is in as many joints as name it. A chain's link is in two, and a ragdoll's torso is in
    four. No rule decides where a second joint goes.
  - A joint comes and goes, as an edit's create or delete, without changing either body's
    components. Otherwise prefab instances' overrides would hold those changes.
  - An entity holds one joint, of any kind.
  - A joint's frames, limits and motor are its fields. So the component alone says where the joint
    holds.
  - Scenes save the component. The Inspector, the tool API and scripts edit it. The hash reads it.
- **A tile map's solid tiles are a collider per chunk** of 32 by 32 tiles, on the `RigidBody2D` on
  its entity, beside any box or circle.
  - Within a chunk, each row's runs of solid tiles merge down while the rows below repeat them,
    into a compound of boxes. So a room's walls are tens of boxes, not a box a tile. A map no larger
    than a chunk collides exactly as one collider did.
  - The map is text in its component, so a scene diff shows a room's edit, and a step takes in a
    changed map as it takes in a changed box.
  - A step compares each row with the map it last took and rebuilds only the chunks whose tiles
    changed. So a dig costs a chunk, not the world.
  - Terrain is destroyed by carving and digging: `carve_tiles` and Luau's `gg.carve` replace the
    solid tiles within a radius of a point, and `set_world_tile` and `gg.set_tile` set one tile, in
    each map's space. A fine map, such as tiles a quarter unit wide, makes round craters.
  - Snapshot files hold the chunks' colliders with a ball of no size in place of each shape, and a
    load builds the shapes again from the map as the last step took it. So a world of 4,000 by
    1,200 tiles saves whole in 13 MB, not 46. rapier marks a collider whose shape is set as
    changed, which a step would take as new, so the swap goes through rapier's text with the mark
    taken out ([world_tiles.rs](crates/gg-sim/src/physics/dim2/world_tiles.rs)).
- **A tile world's solid tiles are a collider per chunk near what moves.** Each step, before
  characters move, the chunks within a chunk of each body that isn't fixed, each bullet and each
  emitter get colliders, built as a tile map's chunks are, and the others lose theirs.
  - A chunk's collider sits at the chunk's corner in `f64`, its boxes about the corner, so a chunk
    a billion tiles out collides as precisely as one at the origin.
  - A chunk keeps its collider while the digest of its edits does. So a dig rebuilds its chunk.
  - Snapshot files hold them as they hold a tile map's: placeholders built again from the edits.
- **A sand grid's solid cells are a collider per chunk** of 64 by 64 cells, on the `RigidBody2D`
  on its entity, merged into boxes as a tile map's are. Static and powder cells are solid; liquids
  and gases aren't.
  - The step keeps a word per row of each chunk's solid cells. A physics step compares each chunk's
    words with those it last took and rebuilds only the chunks that differ, so falling sand costs
    the chunks it falls through.
  - A save keeps the words only where they differ from the grid's own, which they never do after a
    step.
- **A character** is a `CharacterController3D` beside a `CapsuleCollider3D`, or a
  `CharacterController2D` beside a `BoxCollider2D` or `CircleCollider2D`.
  - A kinematic character controller of the engine's moves it at the `velocity` its game sets. It
    casts, steps and snaps as rapier's does. rapier2d's measures slopes' angles signed, so it would
    climb any slope facing +X. rapier3d's drops a walk where a hit's normal rounds to straight up
    (its issue 1019).
  - In space a slide keeps out of the planes the move hit, as Quake's does, and a walk takes a
    slope too steep to climb for a vertical wall, as Jolt's does.
  - It stands only on a slope it climbs, on the edge of one, or wedged where it can't slide down.
    So it slides down steeper slopes and can't jump from them. An edge counts by the top beside
    it, as Kinematic Character Controller's ledges do, and a wedge as Jolt's does.
  - Kinematic bodies carry, push and crush characters alike in both dimensions.
  - A one-way 2D box stops only what meets its top. Characters test it as they cast. Dynamic
    bodies go through rapier's hook for it, which keeps each pair's state in its contacts, so
    snapshots hold it. Its flag is the collider's hook, so rapier's state alone says which are.
  - Its state is its components' and the world's. So replays, snapshots and peers move it alike.
- **A 2D bullet is an entity without a body**, a `Bullet2D` that physics flies and sweeps as a
  circle through rapier's queries.
  - A rapier body each costs about a hundred times as much: 4,000 swept bodies take most of a
    tick.
  - Bullets meet colliders, never each other. So each costs its own sweep.
  - A hit despawns the bullet and sends the struck entity the event `BulletHit`. Events are the
    world's, so rollback and replays keep hits.
  - A `BulletEmitter2D` fires volleys: rings, spirals and fans aimed at an entity. Its bullets show a
    cell of a sheet, so a game's shots share one texture.
- **Hitboxes are boxes per flipbook cell, which `step_physics` resolves last.** A `Hitboxes`
  holds hurt and attack boxes, each out on a run of its entity's flipbook's cells.
  - They resolve after bodies and characters move, so boxes are where the tick leaves entities and
    cells. A tick's hits are all found before any applies, so attacks that meet trade.
  - Attackers go in the order of their IDs, then boxes in list order, then defenders by ID. So every
    peer and replay finds the same hits.
  - Boxes stay upright in the world: rapier and its broad phase stay out of it. A fight has a few
    boxes, and `f64` adds and multiplies give the same bits on every platform.
  - A swing hits each entity once. The attacker's component keeps the swing and what it struck, so
    snapshots and rollback keep them.
  - A hit is the events `Hit` and `HitLanded`, as bullets' hits are. Hit-stop is a count on the
    component and a wait on the flipbook's `delay`, so it needs no time scale.
- **A kinematic body goes where its game sets it** by a velocity for that step, unless the speed
  cap or rapier's turn limit couldn't take it there. So a tween or script moving a lift carries what
  rides it. A body set further is put there.
- **Joints are one source for both dimensions**, compiled into each, as rapier's are. Bodies and
  colliders stay apart until a fix has to land twice.
- **Contacts and casts read rapier's state as the last step left it**, or as physics made again
  places it. They are ordered by entities' IDs, so every platform, peer and replay has them alike.
  The tool API's `touching` is the exception: it tests a body whose transform or colliders were
  set since as its components are now. It only reads.
  - **2D casts read a tile world's tiles, not its colliders.** Only its chunks near what moves have
    colliders, and which do differs between a run and one that joined it. So a cast walks the tiles
    along its way as they are now, no farther than 1,024, and tests each solid one as a collider.
  - **2D casts sweep circles and boxes in closed form.** Every 2D collider is one or made of them.
    rapier's search is iterative: on a grid, where a circle's middle goes along a box's side, it
    missed up to 1 box in 60. The 3D casts still use it.
  - Of 2D colliders hit as far as each other, a cast answers the lowest entity ID. rapier's own
    search answers the first its tree reaches, which follows the tree's history.
- **Speed is capped**, at `max_speed` on `Physics2D` and `Physics3D`: 400 units a second, rapier's
  default. The cap is part of the simulation, so snapshots hold it.
- **Determinism.**
  - Joints, motors and swept bodies (`continuous_collision`) are rapier's arithmetic. Reference
    hashes of each kind of joint and of a swept body, 2D and 3D, check them on every platform.
  - 2D bullets are parry's casts and libm's arithmetic. A reference hash of a barrage checks them.
  - A mesh collider's triangles are ordered by where they are, not as the cooker leaves them. So a
    run from glTF and a run from its package collide alike.
  - The hash reads colliders' `sensor`, `membership` and `filter` only while they aren't their
    defaults (`#[reflect(hashed_when_set)]`). So a world that sets none of them hashes as it would
    without them.
- **A platformer's feel is a `PlatformerMotor`**, which turns actions into its 2D character's
  velocity first in `step_physics`, before characters move.
  - Each feel is a field: acceleration on the ground and in the air, coyote time, jump buffering,
    a cut jump, air jumps, apex hang, fall caps, 8-way dashes, wall slides and jumps, corner
    correction, a dash's ledge pop and a dodge roll whose invulnerability hitboxes skip.
  - Times are whole ticks, rounded once, so a dash covers its distance exactly. Probes are rapier's
    queries in the order of entities' IDs. So the motor is deterministic as characters are.
  - Its state is its component's, so the hash, snapshots and rewinds hold it, and scripts read it.
  - Its juice is drawn only: `MotorJuice` squashes, stretches and trails afterimages from the
    motor's tick counters and the frame's alpha, so the hash never sees it. Dust and shake are the
    particle and camera components' own, which a script sets on the motor's events.
- **A horde's foe is a `Swarmer2D`, a circle without a body**, which `step_physics` moves first.
  - A rapier body each would cost too much: tens of thousands of foes must step in a few
    milliseconds.
  - A uniform grid, navigation's neighbor grid, keeps them apart and finds them for hits. Bullets
    sweep it beside rapier, and `Strike2D`s (auras, blades) and `strike_swarm` query it.
  - A foe heads for its target straight or by a flow field over the flat navmesh. It stops once
    heaped, against the target or a heaped foe nearer it, so a crowd settles without crushing.
  - Each reads the others as the tick found them, so threads steer them alike. Hits, deaths and
    drops go in the order of entity IDs. So peers and replays step alike.
  - Hits are counts and pushes on the component, and events are opt-in (`events`), because an
    event allocates and a horde's hits are thousands a tick.
  - A foe dies when a step leaves it without health. Its `drop`, such as a gem's `Pickup2D`,
    flies to the nearest `Collector2D` within its pull.
  - `SwarmSpawner2D`s spawn foes round a view's edge. A spawn copies the prefab's root row,
    kept once, so a steady horde allocates nothing.

## Animation

Animation is gg-sim's `animation` module.

- Its state is in components: `Flipbook`, `SheetClip`, `Gait`, `Tweens`, `AnimationPlayer` and
  `AnimationStates`. So
  snapshots, replays and peers see it alike.
- `step_animation` steps it. `step_animation` is a system that a layer's tick runs.
  - It runs after what starts tweens and plays clips, such as scripts.
  - It runs before physics, because physics takes bodies in where animation put them.

- An `AnimationPlayer` plays a model's glTF clips on its nodes, blended by their weights.
  - The joints it moves are nodes. So snapshots, replays and peers see a pose like any transform.
  - What the joints move of a skinned mesh belongs to drawing, as [Rendering](#rendering) says.
- `AnimationStates` is a state machine of the animation player's clips.
  - It drives the animation player and leaves the sampling to the animation player.
  - Its state and its time in that state are its fields, so a machine resumes exactly.
- **Tile rules simulate a tile map's materials as text.** `TileRules` on a tile map holds rules,
  each "this character beside one of those becomes that" or "moves into that", with a chance per
  step. `step_animation` steps them first, before physics.
  - Rules are data, so an agent changes how fire spreads or water flows by editing a scene, while
    the game runs.
  - Changes read the step's start, so they spread alike in every direction. Moves read the step
    as it goes, bottom row up, so a column falls together.
  - Rolls hash the step count, the tile's place and the rule's index. So runs roll alike on every
    platform, and rules draw nothing from the world's random numbers.
  - It's a grid of characters, so its scale is a map's, not millions of tiles: a tile world's
    per-tile values are [Fields on tiles](#fields-on-tiles)'.
- **Sand grids simulate a material per pixel.** A `Sand` is a grid of cells, each a byte naming
  one of its materials, and the materials as data: motion (static, powder, liquid or gas),
  density, flow, decay, reactions and color. `step_animation` steps each grid once a tick, after
  tile rules and before physics ([sand/step.rs](crates/gg-sim/src/sand/step.rs)).
  - It's a component of its own, not a `TileMap` with `TileRules`. A tile map is rows of
    characters drawn as a sprite a tile, which a grid of a quarter of a million cells changing
    each tick can't afford. A grid is bytes, drawn as one texture.
  - A step goes bottom row up, each row's direction a roll, so piles and flows lean neither way.
    A cell moves once a step.
  - Only awake cells step: a rectangle per chunk of 64 by 64 cells, grown by each change round it,
    for this step and the next. A cell asleep would do nothing if stepped. So a grid read back from
    its text, every chunk awake, steps exactly as the grid it was written from, and snapshots,
    rewind and the world's hash need only the cells.
  - Rolls hash the seed, the step count and the cell's place, as tile rules' do. Densities and
    chances compare as `f32` and 24-bit integers. So every platform, replay and peer steps alike.
- **Determinism.**
  - Curves are libm's functions, rotations are glam's slerp, and the rest is `f32` arithmetic.
  - Three reference hashes in `animation/` check them on every platform. They cover tweens and
    flipbooks, clips, and the Fox driven through its states.

## Navigation

Navigation is gg-sim's `navigation` module. It is our own rather than a crate's, because no crate
promises the same bits on every platform.

- It bakes a navmesh from the world's static 3D colliders.
  - A 2D world's (`NavMeshVolume2D`) is baked from its static 2D colliders and tile maps, in the
    XY plane. It's the same navmesh with every floor at 0: the world's X and Y are its X and Z. So
    paths, agents and their steering are the 3D ones', and only the bake and the edges where
    positions come in and go out differ.
- It finds paths over the navmesh (`World::find_path`).
- It walks `NavAgent`s along the paths, round each other. Agents heading for one destination can
  share a flow field instead (`NavAgent::flow`).
- `step_navigation` steps it. `step_navigation` is a system that a layer's tick runs. A world
  holding agents that no layer steps warns `navigation.unstepped`, once.
  - It runs after what sets the agents' destinations, such as scripts.
  - It runs before physics, because physics moves the characters the agents steer.
- Its state is the agents' components and the world's `Navigation` resource, which holds the
  navmesh.

- **The bake follows Recast's pipeline as far as the erosion.**
  - It then cuts the walkable cells into rectangles.
  - The rectangles stay correct across slopes, steps and floors over floors, as
    [bake.rs](crates/gg-sim/src/navigation/bake.rs) says.
- **The navmesh follows the world.**
  - It bakes again when a fingerprint of what it's baked from changes.
  - Every step and search brings it up to date first.
  - The fingerprint's static bodies' part is kept until a static body changes. The world's change
    ticks tell that, so a step or search with none changed costs a look over the bodies' tables.
  - The bake is deterministic, so snapshot files don't hold the navmesh. A restored world bakes the
    same one, and its agents' paths hold.
- **Agents steer round each other by ORCA**, like RVO2 does.
  - Each agent steers among its ten nearest within reach on the same floor.
  - A grid of the agents' places finds each one's nearest, so a step costs each agent its
    neighborhood, not the crowd.
- **Flow fields are for crowds.** A field is each navmesh cell's distance to one destination,
  found by fast marching, and every agent flowing there heads down it.
  - One field serves any number of agents. It's made when an agent first heads there, and let go
    after a step none does.
  - Fields aren't state: they follow from the navmesh and the destinations, so copies and
    snapshots make them anew.
  - A flowing crowd settles in a heap round its destination, each agent stopping on touching one
    stopped, as [`NavAgent::flow`](crates/gg-sim/src/navigation/mod.rs) says.
- **Fog of war is a tile map's explored tiles, written in the tick.** A `FogOfWar` on a tile map
  marks the tiles its `Sight`s see as explored, after agents step.
  - What's explored is rows of text in the component, like the map's own, so snapshots, hashes,
    peers and scene files carry it. A row is written only when a tile is newly explored.
  - What's seen now is drawing's alone: each frame marks it from where sights draw. So it costs
    the simulation nothing and needs no state between ticks.
  - Sights see every tile within their radius, through walls. Lines of sight wait for a game whose
    walls should hide.
  - `HideInFog` hides an entity on a tile not seen, at draw time only, like parallax's shift.
  - A stopped game draws no fog and hides nothing, so the editor shows the map whole.
- **Determinism.**
  - Navigation uses plain `f32` arithmetic, libm's trigonometry and order by entities' IDs, as
    [navigation's root](crates/gg-sim/src/navigation/mod.rs) says.
  - A reference hash in `navigation/` checks every bit on every platform.
- **Schedules walk entities by the game's clock**, as farming and village games' folk keep their
  days.
  - A `Clock` is a component on an entity of its own, like `Environment`, not a resource. So
    hashes, snapshots, rewinds, peers and scene files carry it, and a scene sets its day's length,
    weekdays, seasons and daylight curve as data. `step_animation` moves it a tick of the game at
    each tick, so it follows the time scale as ticks do.
  - Its minutes are an `f64`, because a tick's step added to an `f32` day drifts within hours.
  - Daylight is a color the clock's curve gives at each time of day. Games and scripts tint with
    it; the clock lights nothing itself.
  - A `Schedule` picks its entry from the clock in `step_navigation`, before agents step, and sets
    its agent's destination when the entry changes. So the walking is the agents' own, and a
    schedule adds no path search. After agents step, it marks arrivals and sends `Arrived`.
  - The most specific of a day's entries replace the rest for the whole day, as such games'
    schedules for a weekday or a season replace the everyday one. Mixing them hour by hour would
    send a villager from a Saturday's beach back to a weekday's lunch.

## Simulation at scale

A factory's tick costs what's busy, not what exists. Five pieces of gg-engine make that so, each a
system a layer's tick runs: [chunk_index.rs](crates/gg-sim/src/chunk_index.rs),
[sleep.rs](crates/gg-sim/src/sleep.rs), [belts.rs](crates/gg-sim/src/belts.rs),
[networks.rs](crates/gg-sim/src/networks.rs) and [machines.rs](crates/gg-sim/src/machines.rs).

| Piece | What it keeps | A tick costs |
|---|---|---|
| `ChunkIndex<T>` | Root entities with a `T`, by 32-unit chunk, sorted by ID | The rows changed since it last looked |
| `Asleep` | A row's tick to wake at, or none | The rows that fell asleep or wake |
| `Belt` | A line's items as gaps to the item ahead | About one gap's change a line |
| `Pipe`, `Power` | Networks of pieces that reach each other | The networks, and what changes touch |
| `Machine` | A craft of a mods' recipe: its inputs held, its end, its outputs put, its rest | The machines whose rest ends |

- **State is components; what's kept about it is resources whose copies are empty.** Items,
  sleepers and networks' contents are components, so hashes, snapshots, rewinds, peers and scene
  files carry them, and a new component costs a world without it nothing. The index, the sleepers'
  heap and the networks' sums are resources rebuilt from the components. So a snapshot pays
  nothing for them, and a restored world or a joiner looks afresh once.
- **The index shares only the chunk size and key with drawing's.** Drawing's holds sprites' rows
  by table, with their reach and cuts outside the world, and keeps quads. The simulation's holds
  entities by ID, for queries every peer answers alike. One structure for both would make each pay
  for the other's.
- **Sleeping is a table move; a machine's rest isn't.** An `Asleep` row goes to a table of its
  own, so a query with `Without<Asleep>` skips it whole. `wake_due` wakes by tick number in (tick,
  ID) order; an event, such as an item arriving at a line's front (`Belt::wakes`), wakes at once
  (`World::wake`).
  - A machine rests in a field of its own (`Machine::asleep`), because a wave of crafts would move
    thousands of rows a tick. `step_machines` keeps the rests' ends in a wheel, as the sleepers'
    is, and visits only the machines due, in ID order.
- **A line's items are gaps, as Factorio's transport lines are.** Moving them changes one gap: the
  first that isn't packed. Lines move on the job system's threads. Hand-offs follow, each line
  taking at most one item a tick, from the waiting feeder of least ID. So the outcome doesn't hang
  on the order lines are visited.
  - Positions are integer steps, 256 a unit, so lines move alike on every platform.
  - A line reserves room for its most items once, so ticks don't allocate.
  - The hash reads a line's items as two words, their count and a polynomial of their gaps and
    kinds (`BeltItems`), not two mixes an item. Most lines move each tick, so most are hashed
    again each tick.
  - Items draw where the tick left them, culled by the straight-down view, a line at a time and
    then an item at a time.
- **A change to a network costs what it touches.** A piece new or moved joins the networks it
  reaches whole. A piece gone or moved searches from its old neighbors in lockstep until they meet
  or a smaller split branch empties, flooding only split-off parts (falling back to the whole
  network when its least piece ID moves or splits, or more than 64 frontiers open). Otherwise sums
  change by what changed rows add and take. Sums are integers, so they equal fresh ones bit for
  bit.
  - Networks are a function of the pieces alone: in order of their least piece ID, each keeping
    the entity its first member named if no network took it first. So a copied, restored or
    loaded world, which makes every network afresh once, agrees with one kept by changes. A test
    holds the two equal through random changes.
  - Fluid is one pool per network, as Factorio 2.0's fluid segments are. Fluid past capacity
    spills at the next tick, as it would in a network made afresh. Power is producers and
    consumers with a satisfaction, and nothing stored.
- **Machines craft what mods' data says.** A `Machine` names a `machine` and a `recipe` of the
  frozen `Data`, by name, so scene files and mods name them alike. A visit reads the prototypes
  afresh, a few lookups, so no prototype kept can go stale when mods load again.
  - Items on belts, in stocks and in hands are numbers: an item's place among the data's items,
    which another item changes. A scene's `ItemNames` lists the items its numbers stand for. As a
    tick starts, `number_items` renumbers the world to the data's numbers, by name.
  - An item the data lost keeps a number past the data's, warning (`items.gone`), so it's itself
    again once the data has it back.
  - A machine rests through its craft, and while starved until its input's front wakes it. An
    arrival during a craft takes the next craft's input, so a fed machine never waits between
    crafts.
  - It draws its prototype's power only while it crafts. A craft's ticks follow the share of its
    network's ask that production would cover with its own draw counted, from integer sums, so
    peers agree.
  - Recipes take and make at most 4 kinds of items, so a machine's held items are a fixed array
    and its ticks don't allocate.
  - Held items are counts by the recipe's input, so a digest beside them says which recipe and
    inputs they're for. A machine set to another drops them and its craft under way, and starts on
    the new one at the next tick. One without a recipe it can craft keeps them for the recipe it
    had, and starts at the next tick once it has one.
- **A world counts its own memory** (`World::memory`), by table and component, beside what it keeps
  for them ([memory.rs](crates/gg-world/src/ecs/memory.rs)). `engine.perf` logs its total as
  `world_bytes`, and the scale probes print it by part.
  - The ID index's map keeps twice the room it uses, in a power of two of buckets, so churn never
    grows it.
  - Values' heap memory counts only where a type says, through `Component::heap_bytes`, as
    `Belt` does for its items. Resources count only where they say, as chunk indexes do.

## Colonies

Colonists walk tile grids, claim jobs, tend needs and haul items, as RimWorld's do. It's gg-sim's
`colony` module, and `step_colony` steps it, a system a layer's tick runs.

| Component | On | Holds |
|---|---|---|
| `PathGrid` | A `TileMap`'s or `TileWorld`'s entity | Its doors' characters, and its budgets |
| `Walker` | A colonist | Its tile, goal, step under way and path, as runs of steps |
| `Worker` | A colonist | The job kinds it does, the job it holds, and the load it carries |
| `Needs` | A colonist | Levels that fall by the tick, and the job kinds that fill them |
| `Job` | An entity of its own | Its tile, kind, priority, work and claimant |
| `Haul` | A job's entity | The stocks it carries from and to, the tile it's brought to, and how many at once |
| `JobClip` | A job's entity | The clip a `Gait` has its worker play there, and the way it faces |
| `Stock` | A pile, a building, a blueprint | A count of items of one kind |

- **Grids sit beside the navmesh, not on it.** A navmesh is a float mesh baked whole from a
  bounded world's colliders. A colony's grid is tiles, unbounded in a tile world, dug and built a
  tile at a time. So paths here are integer A* over chunks of tiles, made lazily and made again a
  chunk at a time. Agents that steer round each other in open 3D stay the navmesh's.
- **Paths are found in two tiers, as HPA\* finds them.**
  - A chunk's walkable tiles of one class, open or door, that touch along edges are a region.
    Regions are numbered in scan order, so they follow from the tiles alone.
  - A search finds a corridor by A* over regions, from anchor tile to anchor tile. Then it finds
    the path by A* over the corridor's tiles, 8 ways, never cutting a corner.
  - Estimates are weighted: 1.5 times the octile distance over regions, 1.25 over tiles. Doors
    make the plain distance fall short, and the weights cut the regions a search closes by 13
    and its tiles by 2, for paths within the weight of the best.
  - A walker keeps its path's first 64 runs, and searches again where they end.
- **Changes reach only what they touch.** A tick compares a tile map's rows, or a tile world's
  edits, with the last tick's, when the change ticks say they changed. It makes again only the
  changed chunks' regions, and forgets only the rooms beside them. Only walkers whose paths cross
  them look at their steps there. A walker whose step is blocked asks again, and one standing on a
  tile that became blocked, as a builder on its wall, steps off it.
- **Searches are budgeted.** A grid serves at most `searches` a tick, in the order walkers asked,
  then by ID; the rest wait. Corridors are found one at a time, since they make chunks; paths are
  found on the job system's threads, each with its own memory.
- **Rooms are flooded over regions** (`World::room_at`), stopping at doors and walls, and kept
  until a change reaches them. A flood of more than `room_most` tiles is outdoors.
  `World::connected` floods through doors.
  - `World::room_tiles` lists a room's tiles chunk by chunk, then row by row, so the order follows
    from the tiles. Scripts read rooms through `gg.room_at`.
  - A tile map's edge bounds its rooms, as a wall does. A tile world has no edge, so only
    `room_most` makes an area outdoors.
- **A claim is the worker's.** `Worker::job` is the truth and `Job::claimant` mirrors it.
  - Workers tend their jobs on the job system's threads. What touches a job or another worker
    applies after, one at a time by worker ID: done, let go, or contested.
  - A contest goes to the least ID, so two workers never hold one job, even when both claimed it
    in one tick or a copy disagreed.
  - A claim goes with completion, cancellation (the job despawned or done), the worker's despawn
    (its job sees a claimant that isn't a worker naming it), and a path not found: the worker then
    leaves that job for 256 ticks.
- **Workers pick by priority, then distance, then ID.** A board indexes the jobs by grid, priority
  and chunk, and searches rings of chunks outward until no farther chunk could hold a nearer job.
  Distance is the octile distance, not the path's: the path search finds what's out of reach.
- **A haul is a job with two ends, and items are never doubled.**
  - One claim holds both ends: the worker picks up at the job's tile and puts down at the haul's.
    Pick-ups and drops apply in the workers' order with the other claims.
  - Items are always in a stock or a worker's load. A worker that lets a haul go while it carries,
    because its destination went or it was cancelled, puts the load down where it stands as a new
    stock, a child of its grid. Only a worker despawned with a load takes it away.
  - A haul is open while its source holds items and its destination is a stock of their kind. One
    that can't go on is left alone until the game cancels it, as a done job is.
  - What a blueprint costs, where items come from and what a frame becomes are the game's rules, in
    data and scripts: the engine has no blueprints, only stocks, hauls and jobs that take work.
- **Needs are worked out when read.** A level falls `decay` a tick from where it was set, so a need
  costs nothing a tick. A low need sends its worker to the jobs that fill it first. A worker with
  nothing to do sleeps (`Asleep`) until a need falls low, or 64 ticks.
- **State is components; regions, rooms, the board and searches' memory are the `Colony`
  resource**, whose copy is empty. A restored world, a joiner or a replay makes them afresh, and
  looks at every walker's path once. What it finds follows from the tiles and components alone.
- **What it costs** is measured by the colony probe
  ([probe.rs](crates/gg-sim/src/colony/probe.rs)).

## Fields on tiles

Temperature, gas, liquid and fire live on a tile world's tiles, flowing and burning by the matter
its characters are made of. It's gg-sim's `fields` module, and `step_fields` steps it, a system a
layer's tick runs after the colony's and the machines'.

| Type | On | Holds |
|---|---|---|
| `TileFields` | A `TileWorld`'s entity | The ambient temperature, each field's rule, matter by character, and the values by chunk touched |
| `FieldSource` | A child of the tile world | What it adds to or takes from temperature, gas and liquid a second at its tile, and the floor taking leaves; on a `Machine`, only while it crafts, by its prototype's `fields` where they're given |
| `Fields` | The world, as a resource | Each chunk's matter, levels and outdoors, made from the tiles. Its copy is empty |

- **Values are integers.** A step does no float arithmetic, so every platform, peer and replay
  steps alike.
  - Heat, gas and fuel are 256ths. Liquid is 65,536ths of a level's depth, so a pool levels to
    within a few of them.
  - Heat is kept past the ambient temperature, so an untouched tile is ambient and holds no gas or
    liquid. A world holds a chunk only where a field reached, and lets go of a chunk of zeros once
    it sleeps.
  - A tile's temperature is its heat over its matter's capacity, from 1 for open ground to 64. So
    stone warms slowly and holds heat.
  - Fire's value is the fuel spent of the tile's matter: above 0 while it burns, below 0 once it
    doesn't. Matter without fuel holds none, so a tile built over a fire's puts it out.
- **Each side passes a share of the difference across it, rounded toward 0.** The share is the
  field's `rate` times the lesser of the two tiles' matter: `conducts` for heat, `breathes` for
  gas, `floods` for liquid.
  - What leaves one tile enters the other, so a sealed room keeps its heat, gas and liquid to the
    unit.
  - Every flow reads the values the tick began with, and a tile adds its flows. Sums of integers
    don't hang on order, so neither the order chunks step in nor threads change a value.
  - `rate` is at most 0.15 and `vents` 0.25, so a tile's four sides and its vent take less than it
    holds: gas never goes below none, and no tile passes its neighbors. Each step that moves
    anything lowers the sum of the values' squares, so a field without sources settles.
  - Neighbors that differ by less than a unit over their share stop flowing. At the default rate
    of 0.1, a settled room keeps differences under 10 256ths a side, a few tenths of a degree
    across a room.
- **Liquid flows by its surface seen from above: the ground's level, plus its depth.**
  - Levels are the generator's, as `TileWorld::level` gives them: a level of ground holds back a
    level's depth of liquid, and a ramp is half a level up. An edit changes a tile's character,
    never its level, so levels cost a chunk's matter nothing more to make. Without a generator,
    the ground is flat.
  - A side passes at most a quarter of what its tile holds past a film of a 256th of a level. So
    four sides never pass more than a tile holds, and a spill stops spreading once its edge is
    that thin, as surface tension holds a puddle's. Films stay on high ground a spill crossed.
  - A wall's `floods` of 0 holds liquid out, and in. A shut door's passes a twentieth.
- **Fire burns by heat what matter says burns.** Matter's `fuel` is what a tile of it burns, and
  `ignites` the temperature it catches at.
  - A dry tile with fuel left burns if it burned, or once it's at its `ignites`. Liquid on a tile
    puts its fire out and keeps it out.
  - A burning tile spends the fire rule's `rate` of fuel a second. Each unit gives the rule's heat
    to its tile and the four beside it, a fifth each, and its gas to its tile. So what burns beside
    it reaches near its temperature and catches, and fire spreads only through what burns: a path
    of ground that doesn't burn stops it.
  - Heat given by the flames alone wouldn't do: a tile beside one hot tile reaches at most a
    quarter of its warmth, so fire would need thousands of degrees to cross a line of wood.
  - Its fuel spent, a tile becomes its matter's `burns_to`, which changes the tile world as an edit
    does. Without one, it stays, spent, and heat no longer lights it.
- **Matter is data by character, never pairs.** `TileFields`' `matter` names characters with their
  `conducts`, `breathes`, `floods`, `capacity`, `fuel`, `ignites` and `burns_to`, as a tile
  world's `roofs` and `open_doors` name theirs. A character none names is a wall if the legend
  makes it solid, a door if the path grid's `doors` name it, and open ground otherwise.
  - Matter is on `TileFields`, not the legend's `Tile`. A field added to `Tile` would change the
    hash of every tile map and the text of every scene with a legend, for worlds without fields.
- **Machines trade by their prototypes.** A `Machine` with a `FieldSource` trades only while it
  crafts. Its prototype's `fields`, in the mods' data, say its trades in place of the component's,
  so a mod changes what a stove or pump does. The source marks the machines that trade, so a step
  looks at sources, never at every machine.
  - Taking leaves the tile at least its floor, of what it holds after the tick's flows. So a
    scrubber in a sealed room takes gas down to its floor, and the room evens out above it.
- **A door a walker passes is open: its sides pass every field as open ground's do.** Open follows
  from walkers' tiles and steps (`World::doors_passed`), which are state. So every peer, replay
  and copy opens the same doors at the same tick.
- **Outdoors vents.** A tile `World::room_at` finds outdoors loses `vents` of its difference from
  its outdoor value each tick: the ambient temperature, or none. Walls and doors are no room's, so
  they don't vent. Without a path grid, no tile is outdoors. Liquid's `vents` is 0 by default: it
  doesn't dry.
  - A tile whose loss rounds to nothing, and that nothing crossed into or out of, takes its
    outdoor value. So the outdoors goes back to untouched, while a tile beside an open door keeps
    what keeps arriving.
- **A chunk sleeps once a step changes none of its values, and a chunk asleep would change nothing
  if stepped.** So sleeping is no state: the hash, snapshots and joiners carry only the values.
  Cells read from text or bytes wake every chunk, and step exactly as their source did.
  - A value changed on a chunk's edge wakes the chunk across it, a fire's too, since its flames
    reach the tile across. A tile changed wakes its chunk and the chunks beside it, and so does a
    door passed or no longer passed. A chunk whose outdoors changed wakes, and so does a source's,
    every tick. A value set from outside the step wakes its chunk.
  - A change to the matter, the rules or the ambient wakes every chunk.
  - A sleep that wasn't exact would part a joiner from its host where one slept and the other
    stepped.
- **What's kept beside the values follows from the world.** `FieldCells` keeps the chunks awake
  and what the last step saw of the tiles and doors, which copies carry and text drops. The `Fields`
  resource keeps each chunk's matter, levels and outdoors, made again from the tiles where they
  changed.
- **Values are hashed, saved by chunk touched and sent to joiners.** They're a component. The hash
  reads the count of chunks held and the sum of their digests, so a step rehashes the chunks it
  changed. Text and snapshot files write each chunk's runs of values, a field at a time.
- **What a tick costs.** Each chunk awake: its 1,024 tiles' fires, and their sides for three
  fields. Each chunk beside one awake, for the sides and flames along their edge. A chunk's
  matter, made once from its tiles until they change: a generator's chunk is made again. A look at
  the doors walkers pass and at the sources. A settled world pays those looks and nothing a chunk.
  A tile changed finds outdoors again only in the held chunks of the rooms the change reached.

## Rendering

`gg-renderer` turns each frame's [`RenderData`](crates/gg-renderer/src/lib.rs) into images.
`RenderData` is plain data the engine extracts from the world. The renderer never sees the world,
the ECS or game code. So the render thread renders one frame while the main thread runs the next.
Three choices shape it:

- **Bindless.** Nothing is bound per draw.
  - One descriptor set per frame in flight holds every texture, sampler, storage image and the
    handle-to-slot table at binding 3 ([`bindless.rs`](crates/gg-gpu/src/bindless.rs)).
  - Public texture, material and mesh handles stay monotonic while freed physical bindless slots,
    material table rows and meshlet bounds ranges recycle through deferred free lists once in-flight
    frames finish. Removed handles keep resolving to their kind's stand-in or default material row
    0.
  - Shaders pick textures by index and read buffers through device addresses.
  - So a texture change is only a parameter change.
  - A texture slot that no texture holds shows a stand-in of transparent black, from the start and
    once a freed slot's frames finish. So a stale index samples black, not a destroyed view.
- **A render graph.** No pass records a barrier itself.
  - Each frame declares its passes in order, and how each pass uses each image and buffer.
  - Each accepted pass extends its images' lifetimes and marks buffers it writes. Validation,
    attachment stores and aliasing use these same records.
  - gg-gpu's `Graph` places every barrier and layout transition.
  - No validation layer sees what a shader reaches by address. So GPU tests read from each kernel's
    SPIR-V which of the addresses pushed it writes through, and fail a pass that didn't declare it
    ([`kernels.rs`](crates/gg-gpu/src/kernels.rs)).
  - The `Graph` aliases the graph's own images in shared memory.
  - The `Graph` splits passes between the graphics and compute queues.
- **GPU-driven opaque geometry.** The CPU's cost per frame follows what changed, not what's drawn.
  - The world's opaque meshes, and its glass, stay on the GPU from frame to frame.
  - Compute passes cull them and pick their levels of detail.
  - Opaque meshlets draw into a visibility buffer, and a compute pass shades it.

### The view

The view renders into its own images, at its area's size in pixels. It remakes them as that size
changes.

- The frame shows them pixel for pixel: under the UI, or where a dock panel's
  [`ViewCallback`](crates/gg-renderer/src/egui_frame.rs) paints them.
- Post-processing and captures use the view's own coordinates, so nothing stretches.

A render scale below 1 draws the view at that share of its pixels each way
([`Context::set_render_scale`](crates/gg-engine/src/layer/frame.rs), `--render-scale`).

- Under TAA, the resolve upscales, like FSR 2: each shown pixel gathers the drawn samples that land
  near it over the offsets, and the history is the view's size. The passes after the resolve run at
  the view's size, reading depth and motion at the drawn size.
  - The history is as many frames long at each scale, so a moving view at 0.75 is as sharp as at 1.
    What flickers keeps as many samples instead, over more frames, so it strobes less.
- Each pixel of TAA's history says how much its frames weighed, in alpha past 1. So what a moving
  view uncovers averages its first frames in equal shares, as a cut's do.
- TAA's history follows an edge by the motion of the surface's rim, not of the surface inside it,
  which turns under a view that circles it (`taa.slang`'s Rims).
- Without TAA, the passes after the draws run at the drawn size. A pass then upscales the colors
  to the view's size, by a Catmull-Rom filter clamped to the nearest texels. It filters light past
  white rolled off toward twice white, so edges beside lamps stay smooth. The tonemapping
  sharpens them at half of RCAS's strength, within the range of the pixels beside each. Sharpening
  trades softness for flicker in motion, so it stops at half ([DEFECTS.md](docs/DEFECTS.md)'s
  Rendering).
- IDs stay at the drawn size until a pass upscales them by the nearest texel, for the canvas and
  what reads them.
- Textures are sampled at the levels that the view's own size takes, so they blur once, not twice.
  Apple's GPUs ignore a level's bias under anisotropic samplers, so there models draw a scaled
  view by pipelines of their own, which scale the derivatives instead.
- The canvas, tonemap, outline, picks and captures keep the view's own pixels.
- Retina screens make it worth having. At 3024×1890 on an M5 Max, a settled Bistro with traced
  reflections takes 36 ms at a scale of 1, 24 at 0.75 and 16 at 0.5. About 10 ms doesn't go with the
  scale: its probes take 2 ms at each, and TAA's resolve and what follows 2.4 at 1 and 3.2 at 0.5.

A view may be held to a time by drawing it smaller while the GPU takes longer
(`RenderData::frame_time`, [`dynamic_scale.rs`](crates/gg-renderer/src/dynamic_scale.rs)).

- The scale goes by the GPU's time of the last 15 frames, in steps of 0.05, down to two thirds of the
  view's own scale and no lower than 0.5. It falls within a second, once frames both take the GPU
  too long and come late on average. It rises a step at a time, or as far as is sure to fit.
  - Up to three quarters of a frame's time doesn't go with its pixels. So a step up is tried where it
    may not fit, and one that didn't doubles the wait for the next, up to a minute's.
  - Some frames count only past one and a half times their time, because a smaller scale would answer
    them too late. About 50 after a cut start bounce light's probes over, updating up to 12 times as many
    as the view then needs, and the 48 after those bring in more. About 50 after a lamp or a door
    changes update 3 times as many.
- A change of scale doesn't show. What passes keep over frames is in images of the most that the view is
  drawn at, from their first texel on, and each frame says at what size it drew. So antialiasing,
  occlusion, reflections and the fog's volume go on from what the last size held.
  - From 0.75 to 0.5, Bistro's still view changes by 0.5 levels of 255 in the first frame, where a scale
    set anew, which starts them over, changes it by 7.3. Walking, no frame stands out from the motion.
  - The offsets antialiasing cycles through stay 16 at any such scale, so a slow frame makes no images
    for more: 183 MB on a Retina screen. A moving view's pixels are a tenth noisier at 0.5 than by 32.
- Only TAA hides a change, so a view without it is drawn at its own scale.
- Tried and dropped: at the least scale, half the reflections' rays too. It saved an eighth of Bistro's
  frame, and its light in squares of 8 pixels strayed a quarter more as the view walks.

Until the player sets a render scale, a run with menus renders at its display's own: 0.75 on a
high-density display, and 1 elsewhere. Such a display has 2 or more physical pixels per logical
pixel, as a Retina screen has. A camera's `PixelArt` renders at 1 there too, because its texels are
whole pixels of the view.

- The run follows the display that its window is on, as the window moves between displays.
- Dynamic resolution, on unless the player turns it off, holds the view to 60 frames a second, or to
  the player's cap or, under V-Sync, the display's rate where that's less. Bistro on a Retina screen
  goes from 41 frames a second to 60. A scale from a flag or a game, a first run being timed, and
  pixel art are drawn as they're set.
- The graphics presets leave the render scale alone. Past the lowest preset, a first run's tuning
  takes it down, no lower than 0.5, and the display's own scale stays under that. The scale's Reset
  goes back to the display's own.
- A scale that the player sets holds on any display.
- Every other run starts at 1: a tool's, a test's and a headless run, and an app's without menus. So
  what an agent captures is the same on every screen.
- `--render-scale` holds over the player's scale and the display's.
- A game's settings menu sets its players' scale, trading sharpness for speed.
- The editor's title bar sets its game's scale.
- On a Mac, the 16 Bistros at 1280×720 are held to 16.7 ms at the 95th percentile, 60 frames a
  second.

A blurred view that holds still is kept, as behind a pause menu
([`kept_view.rs`](crates/gg-renderer/src/kept_view.rs)). Frames then run only the canvas's pass and
those after it. Sponza at 3840×2160 goes from 11.5 ms a frame to 0.2 on an M5 Max, the menu apart.

- The renderer decides from the frame's data alone, so a menu or a game asks for nothing. Any change
  to what the view is drawn from draws it again at once, such as a layer that still draws.
  - The settings are compared each frame. The draws are compared only once the time stands still,
    against a copy. So a view blurred over a running world costs nothing more.
- It's kept once 128 frames drew it alike. Until then antialiasing, ambient occlusion and reflections
  settle. A view drawn at half its size takes 512, because a shown pixel then takes a quarter as much
  light a frame.
- A sharp view is always drawn, because it would show the noise of the frame it stopped at. So a
  page of graphics settings shows what each setting does.
- What's kept is the blurred view's own image, before tonemapping. So the display's settings, HDR
  and the canvas change over it.
- The graph holds every other image and buffer meanwhile. What accumulates over frames counts only
  the frames that drew. So the game goes on without a hitch, as if the pause had been those alone.

- Colors are linear 16-bit floats, which games' pipelines are made for.
  - A shader's float can be infinite. So passes that read colors treat NaN as 0 and infinity as
    65,504.
- Shaders compute in 32-bit floats. Vulkan 1.4 doesn't promise 16-bit ones (`shaderFloat16`), so
  each shader that used them would be compiled twice.
  - Arithmetic alone takes a third less in 16 bits on an M5 Max, but it's little of a pass's time.
    With about half of it or more in 16 bits, occlusion and TAA's resolve took 3 to 4% less and the
    reflections' about 2%. The view's shading and glass took no less. That's 0.2 of Bistro's 30 ms.
  - Halves pay in what shaders keep in memory, by `packHalf2x16`, which needs no feature.
- Every draw writes its 64-bit ID beside its color. Every draw that writes depth also writes its
  motion. A draw that blends marks the motion's W by how much it covers, which TAA reads.
- Depth is a reversed 32-bit float: 1 at the near plane, 0 far away.
  - Reversed depth keeps precision where it's needed and lets perspective see infinitely far.
  - The test is greater-or-equal. So at one depth the later draw goes over, the way 2D games stack
    draws at one z.
- Tonemapping maps the colors into what the display shows and lays the canvas over them: 8-bit sRGB,
  or on an HDR display that the player turned on, scRGB, else HDR10.
  - Under HDR, mid-tones match SDR's at the player's paper white, and highlights roll off to their
    display's peak. The paper white scales the view and the canvas alike.
  - The peak is the player's, except where the OS says what the display shows now. macOS does, and
    it changes with the screen's brightness, so the frame reads it every frame and the player sets
    none. macOS has no absolute light either: 203 nits stand for the desktop's white.
  - The display is told the peak as HDR metadata. While the peak's picture shows, it's told its own
    instead, where the OS says (`Hdr::tells`).
  - The canvas's white is the paper white. Its light past white shows in HDR as bright as it's
    drawn, past the peak too, up to 10,000 nits. So a UI file can draw in absolute light (gg-ui's
    `light`), which the pictures that HDR is set by need.
  - The player's brightness and color filter apply to the view and the canvas together, in the last
    pass. They keep black at 0, for OLED displays.
  - The canvas's colors keep the share of the view that shows through them, not how much they cover.
    Half floats hold that finely where a shade is nearly opaque, so dark pages show no bands.
  - It dithers in the output's steps and rounds to one itself. Without a tonemapper, it dithers only
    what the canvas covers and a blurred view, and leaves 8-bit colors on an opaque canvas alone.
  - It writes the `view` image only when something reads it after: the outline, a capture, or a
    UI that paints the view. Otherwise the frame's pass tonemaps the view as it shows it, which
    saves about 0.05 ms at 3024×1890 on an M5 Max.
- Lit shading takes light in physical units, scaled by the exposure (EV100).
  - The scaling keeps a sunny day's light within half floats.
  - Emission is light too. An emission of 1 gives off the environment's `emission_luminance`, by
    default what shows white at its `exposure`. So shading, reflections, bounce light and paths
    traced take one light from an emitter, however the exposure adapts, and a scene can be
    exposed anew without lighting it anew.
  - Sprites, text and unlit materials draw their colors unchanged. So they show as authored at
    any exposure, then tonemapped like the rest of the world. An unlit surface lights others as
    an emission of its color would.
  - The canvas isn't tonemapped, so a game's UI shows its colors as authored under any
    environment. Its lit draws show their light clamped to 1.
- Colors are linear. `math::srgb` and `math::hex`, and `.ui` files' `#rrggbb`, take a design's
  sRGB colors.

A world's [`Environment`](crates/gg-world/src/environment.rs) sets how the view shows light.

- It applies to every viewpoint, including the editor's and tools' viewports. So they show what the
  game shows.
- A camera's own Environment applies instead while the view sees through that camera, as Godot's
  and Unreal's cameras carry theirs. So a scene's views, or a cutscene's grade, are each a camera.
- A world without one isn't tonemapped, antialiased, bloomed or graded, so 2D sprites show as
  colored.
- Ties between environments, and between primary cameras, go to the lowest entity ID, because
  scenes keep no order.

### Passes in frame order

A pass runs only when its feature is on and has something to do. So a feature that's off costs
nothing.

- Labels are the passes' debug labels, as RenderDoc and Tracy show them.
- Names in parentheses are the debug names of the graph's own resources that a pass makes.
  `cargo gg capture --view-mode` shows those that are images.
- Paths are under `crates/gg-renderer/src/`.

| Pass | What it does | Labels (images) | Code |
|---|---|---|---|
| Writes and uploads | Before any pass: the material table, the scene's changed records, streamed meshes and textures. For tracing paths and bounce light: static BLASes and compaction queries, instances, or without ray queries the meshes' and instances' 4-wide hierarchies or Metal's structures | `build BLAS`, `build accel` | `frame.rs`, `traced.rs`, `trace.rs`, gg-gpu `frame/upload.rs`, `frame/builds.rs` |
| Atmosphere | Its tables, each as what it's made from changes: the air, then the sun and the viewer's height, then the view's way | `atmosphere transmittance`, `… multiple scattering`, `… sky view`, `… aerial perspective` | `atmosphere.rs` |
| Sky light | Finds an image sky's sun and reads it back. Only as the sky changes, prefilters it into diffuse and specular cubes; makes the split sum's table once | `sky sun`, `read sky sun`, `sky cube`, `sky levels`, `sky light`, `split sum` | `sky.rs` |
| Skin | Moves skinned meshes' vertices by their joints, then where rays walk hierarchies, fits those meshes' round them, a level a pass | `skin`, `pose` (`skinned vertices`) | `skin.rs` |
| Particle births | Writes the frame's births into the particle pool | `particle pool growth`, `particles moved`, `particles` | `particles.rs` |
| Cull | Gathers opaque instances, culls them for the view, each cascade and the fog's cover, picks levels, culls meshlets; on the compute queue | `cull gather`, `cull choose`, `cull offsets`, `cull write`, `cull meshlets` | `mesh/cull.rs` |
| Shadows | Where something opaque draws: the depth of what holds still, into four cascades' kept maps and one past them, only the tiles a map lacks, drawn into their bounds of a scratch map and copied. Then what moves, over a copy of the tiles under it in a second map a cascade. Then, where glass casts, what it lets through, into a map of its own a cascade | `shadow cascade 0`–`3`, `shadow past cascades`, each with ` tiles` for its copy, `shadow cascade 0 still`–`3 still`, `shadow cascade 0 moving`–`3 moving`, `shadow cascade 0 passing`–`3 passing` (`shadow scratch`, `shadow cascade 0 passing`–`3 passing`) | `shadow.rs`, `shadow/cache.rs` |
| Light clusters | Bins lights into the view's 16×9×24 clusters; on the compute queue, beside the shadows | `light clusters` | `cluster.rs` |
| Bounce light | Four toroidal cascades of 24×12×24 DDGI probes over the traced scene: clears or resets entering cells, schedules probes deterministically, those that the view reads first, picks ways round lamps, traces 64 primary, 16 aimed and 16 emitter-NEE rays, updates offsets and states, and integrates sqrt-encoded geometry irradiance, sky visibility, whole and by direction, and the moments of how near rays end; reads opaque depth to track view focus and mark the probes that light it | `bounce light clear`, `bounce light entering`, `bounce light schedule`, `bounce light ways`, `bounce light rays`, `bounce light states`, `bounce light irradiance`, `bounce light distances`, `bounce light focus`, `bounce light seen` (`bounce light irradiance`, `bounce light distances`, `bounce light states`, `bounce light sky`) | `bounce_light.rs`, `traced.rs` |
| View, first pass | Draws what was unhidden last frame: into the visibility buffer, as depth only, or shaded | `view visibility`, `opaque depth` or `view` (`view visibility`, `view ids`, `view depth`, `view colors`, `view motion`) | `frame/plan.rs`, `frame/record.rs`, `mesh.rs` |
| Occlusion cull | Builds the depth pyramid from the first pass, culls the rest against it | `depth pyramid`, `cull choose second` … `cull meshlets second` | `mesh/cull.rs` |
| View, second pass | Draws what came into view | `view visibility second`, `opaque depth second` or `view second` | `frame/plan.rs`, `frame/record.rs` |
| Early depth, normals | With a visibility buffer, the depth of what draws forward; normals for reflections, marked where the surface shows none | `opaque depth`, `view normals`, `opaque normals` | `frame/plan.rs`, `frame/record.rs`, `mesh/visibility.rs` |
| Back faces | For reflections, the depth of the far sides of what the view's passes kept | `opaque back faces` (`opaque back depth`) | `frame/plan.rs`, `frame/record.rs`, `mesh/draw.rs` |
| Ambient occlusion | XeGTAO from the depth, denoised, accumulated over frames; at half the drawn size where the view has more than 1920×1080 pixels, upsampled by depth. Under bounce light it weighs what's near by the light that showed there | `ambient occlusion prefilter`, `ambient occlusion`, `ambient occlusion denoise`, `ambient occlusion upsample`, `ambient occlusion light` | `ao.rs` |
| Reflections | Mirror rays traced through a pyramid of the nearest front and farthest back depths; levels of the reflections and their surfaces, by which shading blurs them | `reflections depth`, `reflections`, `reflections blur` | `reflections.rs` |
| Shading | Shades the visibility buffer, then draws the rest: sky, other opaque runs, what blends. Without a buffer, the forward `view` pass | `view shading`, `view rest`, `view` | `mesh/visibility.rs`, `mesh.rs` |
| Distances | Where soft particles draw over something opaque: how far ahead along the view what's opaque is, from depth | `view distances` (`view distances`) | `particles.rs` |
| Fog | Under a perspective: finds the light bounce light's probes bring to the air, or without them draws what covers the fog from above, after the shadows; lights a volume of froxels within its reach, blended into the last frame's, and sums it front to back. Fogs what's opaque from depth | `fog cover` (`fog cover`), `fog volume air`, `fog volume light`, `fog volume sums`, `fog` | `fog.rs`, `fog/cover.rs` |
| What blends, apart | Under fog or soft particles, or where what blends splits at glass: what blends, fogging itself, soft particles fading by the distances. Before it where it splits, the depth of the nearest glass; after the rest, what blends behind that glass | `glass depth` (`glass depth`), `view blended` | `frame/plan.rs`, `frame/record.rs`, `behind.rs` |
| Glass | Where the view draws glass: the back faces of solids' glass that bends light, and what such glass past them takes of the light; a copy of the view's colors (and 6 mip levels only when any glass draw is rough) and depth; where the frame traces reflections, the nearest glass's normals and depth, and mirror rays from its pixels; then glass, and what blends in front of it | `glass back faces` (`glass back depth`, `glass back normals`), `glass beyond` (`glass beyond`), `behind glass`, `behind glass level`, `glass front` (`glass front normals`, `glass front depth`), `glass rays reset`, `glass rays`, `glass rays dispatch`, `glass reflections` (`glass reflections`), `view glass` (`behind glass`, optional `behind glass 1`–`6`, `behind glass depth`) | `behind.rs`, `reflections/glass.rs`, `frame/plan.rs`, `frame/record.rs` |
| Antialiasing | TAA's resolve, at the view's size; or SMAA | `taa resolve` (`view resolved`); `smaa edges`, `smaa weights`, `smaa blend` (`view antialiased`) | `taa.rs`, `smaa.rs` |
| Keep | Copies the antialiased colors, and how far ahead they are, for the next frame's reflections | `reflections keep` | `reflections.rs` |
| Exposure meter | Luminance histogram and mean, read back two frames later | `exposure clear`, `exposure histogram`, `exposure average`, `read exposure` | `exposure.rs` |
| Depth of field | Near and far fields gathered at height-scaled reduced size (2 px up to 1,200 rows, 3 up to 1,800, 4 up to 2,400), with optional temporal CoC resolve under TAA and a bilateral prefilter past the rings' reach | `depth of field coc resolve`, `depth of field downsample`, `… prefilter`, `… tiles`, `… dilate`, `… gather`, `depth of field` (`depth of field reduced`, `depth of field prefiltered`) | `depth_of_field.rs` |
| Motion blur | McGuire et al.'s reconstruction filter | `motion blur velocity`, `… tiles`, `… neighbors`, `motion blur` (`view blurred`) | `motion_blur.rs` |
| Bloom | Downsample chain, upsample, blend. No last pass where the tonemapping blends the bloom in | `bloom down 1`–`8`, `bloom up 1`–`7`, `bloom` (`bloom 1`–`8`) | `bloom.rs` |
| Lens | Chromatic aberration, vignette, grain | `lens` (`view lensed`) | `lens.rs` |
| View blur | The view out of focus under its canvas, down and up bloom's chain | `view blur down 1`–`8`, `view blur up 1`–`7`, `view blur` (`view blur 1`–`8`, `view defocused`) | `view_blur.rs` |
| Upscale | Below a render scale of 1, the colors to the view's size unless TAA resolved them there, and the IDs where something reads them | `upscale` (`view upscaled`, `view ids upscaled`) or `upscale ids` (`view ids upscaled`) | `upscale.rs` |
| Canvas | The game's UI, in the view's pixels, into colors of its own; its IDs into the view's | `canvas` (`canvas colors`) | `frame/record.rs` |
| View mode | An image, by its debug name, in place of the view's light | `view mode` (`view shown`) | `view_mode.rs` |
| Path trace | Skips raster view, shadow, bounce light and effect passes (keeping skinning, sky prefiltering, and a minimal ID pass only when picks need IDs); runs opacity bakes, unified BLAS compaction, skinned refit and TLAS builds, parallel emitter light-tree build or refit, sky distribution, and paths in place of the view's light | `path traced opacity`, `build accel`, `path traced emitters *`, `path traced sky weights`, `path traced sky`, `path trace` (`path traced`) | `traced.rs`, `trace.rs`, `frame/plan.rs` |
| Picks | Reads the IDs at picked pixels, in a frame where a pick waits | `read ids` | `pick.rs` |
| Tonemap | Sharpens what the upscale drew, blends late bloom, grades colors from an uploaded buffer, and tonemaps into 8-bit sRGB, dithered, with the canvas over; only for the outline, a capture or a UI painting the view. For those of an HDR output, into 16-bit floats | `tonemap` (`view`), `tonemap hdr` (`view hdr`) | `tonemap.rs`, `color_grading.rs` |
| Outline | Draws what's outlined alone, so nothing in front cuts its shape: its depth, then the IDs of what has no depth pipeline. Then row distances, then band and glow | `outlined depth`, `outlined`, `outline distances`, `outline` | `mesh/outlined.rs`, `view.rs` |
| Frame | Shows the view under the UI, tonemapping it there unless the tonemap pass ran; the other windows' UI | `frame`, `window` | `frame.rs` |

### The graph and the GPU

- The graph's own images last a frame and share memory where their uses don't overlap.
  - Their memory is kept for later frames that declare them alike. An image left undeclared by
    gg-gpu's `UNDECLARED_FRAMES` (60) frames begun in a row frees its memory, like the shadows'
    scratch map once their maps hold all the view reads.
- The graph's buffers last from frame to frame by name and start as zeros. The culling's record of
  what was unhidden is one.
- A frame can show an image that an earlier frame's graph left, where nothing used its memory since
  (`Graph::held`). Such a frame lets go of nothing, so a kept view needs no image of its own.
- A buffer holds at most the smaller of the device's `maxBufferSize` and `maxMemoryAllocationSize`,
  in whole 64 KiB. One asked past that fails with `gpu.buffer_too_large` before Vulkan sees it.
  - The frames' arenas and the graph's buffers grow to the limit and no further.
  - A mesh past it never draws, warned of once (`renderer.mesh_too_large`).
- A frame finds GPU memory for what the world can grow before it acquires an image. That is the
  graph's buffers and images, the scene's table, and room in its arena for the frame's uploads
  (gg-gpu's `Frames::reserve`).
  - A frame that memory has no room for is skipped, and the run goes on. The window keeps its last
    image. Each run of skipped frames warns `renderer.frame_skipped` once.
  - A build without `dev` ends after 600 skipped in a row, with `gpu.out_of_memory`. Its message box
    says the game ran out of video memory. So a short spike recovers, and a player isn't left with a
    frozen window, whose menus don't draw.
    - 600 take 10 to 12 s. They take about 20 s in a window without focus and 40 s in a covered one,
      whose frames are capped.
  - A development build skips for as long as the world doesn't fit. Its tool API goes on, so an
    agent can undo the edit that filled the GPU.
  - A skipped frame keeps the arena's buffers, the graph's buffers and images, and the scene's
    tables that the frames before it had. Only an image it declares at another size, or makes
    again because its uses now overlap another's, goes at once.
  - What a skipped frame made stays held until frames that begin go without it. A graph buffer
    goes with the first such frame, and an image after 60 in a row. A scene's table it grew waits
    beside the old one, and the next frame that begins takes it or lets it go. So a world that drew
    before a run of skipped frames needs no more memory after it, unless the run replaced its
    images, or rendered the view without TAA, ambient occlusion, reflections or an atmosphere,
    whose kept images it let go of: making those again can end the run.
  - The scene's table needs room only up to its last held slot, and a frame writes only held slots'
    records. So a world that drops its instances needs no room for them.
  - Each skipped frame waits for the frames before it to finish, so what it let go of is freed
    before the next frame tries.
  - A skipped frame pauses 16 ms, because no display paces a frame that presents nothing.
  - Memory running out elsewhere ends the renderer ([DEFECTS.md](docs/DEFECTS.md)).
- Compute-queue passes run on a compute queue when the device has a compute family separate from
  graphics and uploads, like the RTX 4090 and AMD's GPUs. Otherwise they run on the graphics queue,
  like on lavapipe.
  - These passes use only buffers, which every queue shares, so nothing changes queue family.
- Readbacks (picks, the culling's counts, the exposure's meter) come back as the frame two frames
  later begins. So no frame waits for the GPU.
- GPU waits wait 5 s at a time and warn `gpu.slow_wait` after each
  ([`wait.rs`](crates/gg-gpu/src/wait.rs)).
  - A wait for the GPU's work fails with `gpu.hang` past 60 s. Drivers without a watchdog, like
    lavapipe, and missed signals hang so.
  - The device is then hung: drops leak what the GPU may still use, the instance included.
  - A wait for the display only warns, because a hidden window may hold its images for good.
  - In development builds, a frame's messages of a slow wait, a hang and a lost device name the pass
    the GPU was in, or on a Mac the few it may have been in
    ([`marks.rs`](crates/gg-gpu/src/frame/marks.rs)).
  - Waiting for queues to idle waits on a timeline each submission signals, because
    `vkDeviceWaitIdle` has no timeout.
- Every Vulkan object has a debug name and every pass a label.
  - Runs of draws are labeled with their shader's name.
  - Each queue writes a timestamp as a frame's first pass begins and as its last pass ends. These
    feed `engine.perf`'s `gpu_ms_mean` and `gpu_ms_p95`.
  - Development builds write one more as each stage of a frame begins, such as the shadows or the
    reflections ([`plan.rs`](crates/gg-renderer/src/frame/plan.rs) names them). They feed
    `engine.perf`'s `gpu_stages_ms_mean`, the Performance panel and the tool API's `status`.
  - With the `tracy` feature, every pass writes two timestamps, for Tracy's GPU timelines. On an M3
    under KosmicKrisp, those timestamps idle the GPU 3.8 ms a frame.

### Drawing

- **Batching.** Each run of consecutive draws of one mesh with one shader, drawing the same faces,
  is one instanced draw.
  - Nothing caps a run: the frame's arenas grow, rather than a fixed buffer splitting the run.
  - A frame's draws, and its canvas, are capped in draws, parameters, skins' joints and skinned
    vertices ([draws.rs](crates/gg-renderer/src/draws.rs)). Past a cap, later draws and emitters
    don't draw, and skins that don't fit draw as bound. Each cap warns `renderer.too_many_draws`
    once a run.
  - These caps, with the scene's, the culling's and the lights', keep each buffer a frame makes
    within the device's limits, each at least 1 GiB.
  - Text is capped before it's shaped ([font.rs](crates/gg-engine/src/font.rs)).
    - A text draws, measures and wraps only its first 64 KiB (`engine.text_too_long`).
    - A frame lays out at most 1 MiB of text, in the order drawn: the layers' own, the canvas's
      included, before the world's `Text`s. A text that would pass it draws nothing that frame
      (`engine.too_much_text`). Measuring and wrapping text, as a game's UI does, isn't counted
      against it.
    - Each warns once a run.
    - Texts stay shaped for 60 frames unused. Past 1 MiB or 2^20 glyphs kept, only the last
      frame's stay. So what text keeps shaped stays within a few hundred MiB, whoever wrote it,
      at a glyph a byte. A font that decomposes characters can shape about 1.5 glyphs a byte, and
      keep that much more.
- **Order.** Opaque draws come first, then what blends, then lines, then the canvas.
  - Everything opaque draws in the view's two culled passes.
  - What blends draws back to front by its depth along the view, and by entity ID within one
    depth. Seen straight down, as a 2D camera sees, the depth is world z, bit for bit.
  - A skinned mesh sorts by its origin moved as far as its model's joints have moved from rest on
    average, so a clip or a ragdoll that leaves the origin sorts where it is. A model's parts move
    alike, so their order among themselves holds. Seen straight down without perspective, its z
    stays its layer.
  - A tile map sorts by its farthest corner, so what stands on it draws over it.
  - Lines draw over everything except nearer opaque meshes, as debugging wants.
  - The canvas draws at the near plane, over everything.
  - A point per draw orders blended draws among themselves correctly only for draws facing the
    view and layers parallel to XY, as billboards and tile maps are. Props wider than a tile can
    sort wrong against each other. Against opaque draws, the order is always right.
  - Of two opaque draws at one depth, the later goes over. The exception is the frame in which the
    earlier one comes into view, because it then draws in the second pass.
- **What blends draws apart under fog or soft particles**, or where it splits at glass, in a pass
  after what's opaque.
  - Both read the view's depth, which no pass samples while it tests it. The fog's pass fogs what's
    opaque from it. A compute pass turns it into distances along the view for soft particles.
  - The split falls between the culled runs and the rest, so the order holds.
  - Soft particles fade only against what's culled, which writes depth: models and cut sprites.
    What blends writes none, and opaque runs past the culling's budget draw after the distances.
  - A frame without any of them doesn't split: on a tile GPU, the split stores and loads the
    view's images once more.
- **Glass.** A lit material with transmission draws by a glass model shader, whatever its alpha
  mode: glass that bends light or blurs it, a solid's or a rough wall's, by its own.
  - It draws with what blends, from what both culled passes kept: after what's opaque, and before
    what draws after the scene's place. Glass that bends light draws first, then other glass.
  - Glass reads the view as drawn before it ([behind.rs](crates/gg-renderer/src/behind.rs)): what
    it reflects, and what glass that bends light lets through. On a frame that draws any glass,
    the pass that draws glass splits there. A copy of the view's colors and depth, its colors in
    levels, sits between the halves. Before it, the back faces of solids' glass that bends light
    draw into a depth and normals of their own. Then every face of such glass adds what it takes of
    the light past them into an image, in any order: a bottle's far wall, or a bottle behind it.
  - Glass reflects what the view shows. Its mirror's way steps through the copy's depth, as the
    view's reflections step, and takes the colors where it passes behind what's shown, blurred by
    its lobe; else the sky's light. `the_rasters_glass_reflects_what_the_view_shows` holds a
    pane's reflection to what its slab reflects.
  - Where the frame traces its opaque reflections, smooth glass takes what the view doesn't show
    from a mirror ray of its own a pixel ([glass.rs](crates/gg-renderer/src/reflections/glass.rs)):
    a window facing the camera mirrors the street behind it. Under TAA, every other pixel traces
    each frame, by turns. Only the nearest layer of glass traces,
    since a ray a layer would cost as much again for what the nearest mostly hides.
    `the_rasters_glass_reflects_whats_behind_the_camera` holds it to the slab.
  - It draws once, its own light over what it lets through, and writes depth. So only the nearest
    such glass shows. Other solids' glass behind it dims and colors what shows through it, straight
    along the view's way, without its own light or bending.
  - Other glass draws twice: first multiplying what's behind by what passes through it, then adding
    its own light. Two panes in the wrong order differ only by a share of their own light. So glass
    is batched by mesh in the GPU scene and culled as opaque meshes are, unsorted.
  - Sorted by z per frame instead, 16 Bistros split it into one run per pane, costing the render
    thread 4 ms.
  - What blends splits at the nearest glass, a fragment at a time
    ([behind.rs](crates/gg-renderer/src/behind.rs)). The nearest glass's depth draws alone, either
    face. Then the pass of what blends apart draws what blends after the scene's place, keeping
    only the fragments behind that depth. Glass covers them as it covers what's opaque. The
    glass's pass draws it again, keeping the rest.
    `what_blends_splits_at_the_rasters_nearest_glass` holds both sides, of a sheet and of
    particles, to what panes show of a floor.
    - Each fragment meets the nearest glass in its right order, so smoke crossing a window splits
      where it crosses. Sorting by object would draw it wholly on one side, and break glass's
      batches. Weighted blended transparency needs no order, but its colors are approximate, and it
      would change how everything that blends looks.
    - The engine's shaders that blend discard the other side, by the frame's data. Games' shaders
      can't be made to, so they draw whole, after glass, as does the grid, which is for seeing by.
    - It costs what blends after the scene's place a second draw, and a load of the glass's depth
      a fragment. It also costs the depth's pass and, without fog or soft particles, the split.
- **Parallax is drawing's alone.** A `Parallax` entity, and what it carries, draws shifted by the
  game's view: its camera's, or a viewpoint a layer sets.
  - Transforms, physics, hashes and snapshots never see the shift, so layers cost the simulation
    nothing and rollback ignores them.
  - The editor's own view shifts layers as the game's camera sees them, so placing by eye matches
    play while that camera stays near the layers' anchor.
  - Overlays draw where an entity is, not where it's shifted to.
  - A layer that fills the view draws again each repeat, so a strip a repeat wide covers any view. A
    sheet's cell can't tile as a texture, because its gutter would show between tiles.
- **Isometric views are 2D worlds seen tilted.** Gameplay stays on the XY ground, so tile maps,
  physics, navigation and fog work unchanged. A camera turned over the ground shows it in
  isometric.
  - A `Billboard` sprite, circle or text draws turned to face the view, standing on its pivot.
    Like parallax, only drawing turns it.
  - A lit sprite shades as a model does under the frame's lights, from normal and surface maps in
    its texture's layout. It takes the sun's shadows. It takes no reflections, because sprites
    write no normals.
  - `gg-cook bake` draws a glTF model offscreen through the renderer's shading views into sheets
    of base color, normals and surface: a row per direction, 4 by 4 samples a pixel, edges bled.
    Its default camera is the isometric one, pitched 30° and turned 45°, whose tiles are 2:1
    diamonds. It draws every sheet [Art](#art) makes of models.
- **HD-2D is pixel-art sprites in a lit 3D world.** Sprites stand among models as billboards,
  shadowed and casting shadows, under a tilt-shift.
  - A sprite with a `cutoff` draws opaque through its own engine shader, `sprite cut`. Below the
    cutoff it shows nothing; at it, it shows whole. It writes depth and motion like a model. So
    depth orders it against everything, AO darkens round it, and TAA keeps it.
  - TAA follows a cut sprite from where the frame before drew it, found by its entity's ID. Only
    its texels unlike those it showed in the last 6 frames, such as a flipbook's new cell's, take
    each frame fast, as what blends does. So the rest of its pixel art settles as a model does,
    instead of shimmering at TAA's offsets.
  - Cut sprites draw into the shadow cascades through the shader's cut-out depth pass, as masked
    models do. A billboard casts as it faces the view, so a sun from the side casts it thin.
  - What blends casts no shadow, so a sprite must be cut to cast one. Lit sprites, cut or blended,
    take the cascades' shadows.
  - Culling keeps cut sprites always: the quad's sphere is unbounded.
  - `snap` moves a sprite's origin to whole texels of its texture along its own axes. So a walking
    character steps a texel at a time, as pixel art does. `NearestClamp` keeps its texels square.
- **Minimaps draw on the canvas from the world.** A `Minimap` draws each tile map's tiles shrunk,
  the fog, each `MapMarker` and the camera's view, in a corner of the view.
  - It reads the world as drawn and keeps no state, so it's a component a scene places, without a
    layer's code.
  - Tiles draw as their cells shrunk, each a sprite, so a minimap costs a sprite per tile. A map
    too large for that would bake its picture into a texture instead.
- **IDs every frame.** The view renders its IDs whether or not anything picks.
  - A pipeline is made for its pass's targets. Leaving the IDs out would take a second pipeline per
    shader, or `VK_EXT_dynamic_rendering_unused_attachments`.
  - IDs don't blend, so blending shaders discard what's fully transparent.
  - A pick answers about four frames later. The main thread runs a frame ahead of the render
    thread, and the GPU finishes two frames after that.
- **The scene.** Each entity with a `Transform` and an opaque `MeshDraw` is a record in a GPU table.
  - A record is written only when it changes, so 16 Bistros cost the CPU about what one does.
  - The table keeps a slot for each entity slot, up to a cap
    ([scene.rs](crates/gg-renderer/src/mesh/scene.rs)).
- **Culling.** Instances are culled by their spheres for the view and each cascade whose maps the
  frame draws.
  - A cascade keeps the instances whose shadows can fall on what the view sees, within the shadows'
    reach. Drawing some tiles of a kept map, it keeps the instances over those tiles: those that
    hold still for its still map, and those that move for its moving map.
  - The view's first pass draws what the last frame found unhidden. A depth pyramid built from that
    pass culls the rest for the second pass.
  - What comes into view draws in the frame it comes into view.
  - A frame culls at most so many instances, and so many bytes a view of their transforms, IDs and
    parameters ([cull.rs](crates/gg-renderer/src/mesh/cull.rs)).
  - The scene's runs come first, each culled as far as it fits. Its instances past that draw
    nothing.
  - A run of the draws is culled whole if it fits. Otherwise it draws unculled, after what's
    culled. In a frame that culls anything, it casts no shadow.
- **Meshlets.** Opaque and masked meshes that aren't skinned draw by meshlets.
  - A run from glTF optimizes each primitive, makes its levels of detail and cuts its meshlets as
    it adds the model, on the job system's threads. The cooker packs through the same code, so a
    run draws the same meshes from glTF as from its package.
  - A coarser level of a masked mesh draws the leaves it keeps larger, to cover what the finest level's
    do. A tree would thin at each level otherwise, because the simplifier can only drop cards apart.
  - Built-in shapes draw whole and forward. A frame of a few large triangles shades faster that
    way: the FPS demo's shapes took 0.6 ms more of a 3024×1890 frame through the visibility buffer
    on an M5 Max.
  - They draw through mesh shaders where the device has them. Otherwise culling writes kept
    meshlets' triangles into a transient index buffer drawn by `vkCmdDrawIndexedIndirect`, reusing
    shaded vertices through first-vertex provoking for visibility IDs. Which vertices a triangle
    reuses is worked out as its mesh uploads, so each thread writes a whole meshlet by itself.
  - Up to 16 workgroups share the meshlets of a block of 64 instances, because the frame waits for
    the last of them. When one workgroup took a whole dense mesh, a meshlet at a time, Bistro's
    frame was 1.1 ms longer at 2268×1418 on an M5 Max.
  - The shadow cascades cull and draw by meshlets only through mesh shaders. Through vertex shaders,
    cascades draw by their levels' indices, which reuse shaded vertices without allocating extra
    index buffers across cascade views. Depth alone needs no meshlet IDs.
  - A view's room for meshlets is capped. So runs of many instances, such as foliage, can't ask for
    more memory than the GPU gives and end the renderer.
  - A run without room draws by its indices that frame.
  - What blends keeps its triangles' order, so it draws by indices too.
- **Visibility buffer.** The model shaders' meshlet draws write only which run, meshlet and triangle
  each pixel shows.
  - A compute pass finds the triangle again and shades it with the code the forward model shaders
    share.
  - With `Settings::visibility_buffer` off, draws shade as they draw, for tests.
- **Views seen straight down draw only what they see.** Through an orthographic camera looking
  straight down, a tile map draws the tiles in the view's rectangle and a tile round it, and root
  sprites draw from the chunks the view overlaps. Other views draw every tile and every sprite.
  - A tile world draws the chunks its view overlaps, at most 17 by 17 chunks, and in other views
    those within 96 tiles of the frame's origin. Drawing makes its own chunks, apart from the
    world's, caches each chunk's sprites in chunk-local space until its inputs change, and keeps
    them 120 frames after the view leaves them. Each chunk's matrix is placed in
    `f64` from the frame's origin.
- **Root sprites and root lines' items are indexed by chunks of 32 by 32 units.** A frame then
  visits only the chunks its view overlaps, grown by half a chunk
  ([draw/chunks.rs](crates/gg-engine/src/draw/chunks.rs)).
  - Only tables whose only drawing is root sprites, or only lines' items (`Belt`), are indexed: no
    parent, parallax, motor juice, or other drawn component. Other tables draw every row, as
    before.
  - A frame moves only the rows that joined, moved or changed sprite since the last, found on the
    job system's threads from the ECS's change ticks. A row whose entity differs from the last
    frame's is looked at afresh, because taking a row out moves the last row in unmarked.
  - A row that may draw more than half a chunk from its translation, by its scale or by how far it
    moved in the latest tick, draws every frame. So does a cut sprite, whose shadow can fall in view
    from outside it.
  - Culled frames draw what unculled frames draw, minus what's out of view, bit for bit and in the
    same order. Tests compare the two.
- **Seen sprites' quads are built on the job system's threads.** A depth's sprites, 2,048 or more,
  fill room the draws make for them, in runs of 1,024, each sprite in its sorted place. Cut sprites
  are left out and drawn after, as before.
- **Still sprites keep their quads.** An indexed row seen keeps the quad it last drew, by row,
  while its entity, transform, sprite, flipbook, billboard and tint are unchanged and it didn't
  move in the latest tick.
  - A change of origin or view rotation, tile light or fog draws every quad afresh.
- **The GPU places indexed sprites between ticks.** In a straight-down view without tile light or
  hidden fog, a seen row's sprite is a record in a table the renderer keeps by entity slot
  ([kept_sprites.rs](crates/gg-renderer/src/kept_sprites.rs)).
  - A record holds the row's poses at the latest two ticks, relative to the frame's origin, and its
    sprite. The sprite shader blends the poses by the frame's alpha. So frames between ticks write
    no record, and a frame after a tick writes only the rows that moved or changed.
  - A change of origin, view rotation, tile light or fog writes every record afresh.
  - Billboards, cut sprites and rows that draw every frame build their quads on the CPU, and so
    do slots past 2^21.
  - Tests draw the records as quads and compare them with an unculled frame's.
- **Zoomed out, root sprites draw as a map.** `Context::set_map_view` names the view pixels per
  unit below which a straight-down view shows it ([draw/map.rs](crates/gg-engine/src/draw/map.rs)).
  - Each chunk draws as one sprite of its image, a texel a unit, colored by the topmost sprite over
    each texel's middle: by color and tint, not texture or light.
  - Images live in written textures of 2,048 texels a side, 4,096 images a page, 16 pages at most.
    An image is drawn again, on the job system's threads, only after a member joins, leaves or
    changes. Without a free slot, the chunk least lately seen gives up its own.
  - It's drawing's alone, like tile light. The map draws with no entity ID, so picks find nothing on
    it.
- **Sand grids draw as a texture, written where cells changed.** Each grid has a texture of a pixel
  a cell, sampled nearest, drawn as one sprite. A frame compares each chunk's cells with those the
  texture shows and writes only the chunks that differ
  ([draw/sand.rs](crates/gg-engine/src/draw/sand.rs)).
  - It's drawing's alone, like tile light, so a texture follows whatever world a frame draws,
    rewound or restored.
  - gg-renderer's written textures (`Textures::add_written`, `Textures::write`) take the regions.
    The render thread copies them through the frame's arena on the graphics queue, so they need no
    transfer queue, which lavapipe lacks.
  - Each cell's shade varies its material's color. Shades move with cells but are drawing's: the
    hash and the text read only materials.
- **Tile light floods a tile map or tile world each frame, from the tiles in view.** A `TileLight`
  on either lights it by tile: the sky down open columns, glowing tiles, and `TileLamp` entities.
  - It's drawing's alone, like parallax: ticks, hashes and snapshots never see it.
  - A tile world lights from the chunks drawing keeps made, placed in `f64` from the frame's
    origin, so it lights as precisely a billion tiles out. Its sky comes from above the
    generator's surface and its highest edit, because a world has no top.
  - Light spreads a channel at a time by integer levels through a bucket queue, losing `falloff` a
    tile and more through solid tiles. It floods only the view and the farthest any light reaches
    round it.
  - Each tile draws lit at its corners, each corner the mean of the four tiles round it, blended
    across the tile. So light falls off smoothly, without blocks. The sprite shader takes the
    corners, 7 bits a channel, in the texture slots an unlit sprite leaves unused and its sampler's
    spare bits, so the sprite grows no larger. Gray light stays gray.
  - A glowing tile (`Tile::glow`) draws its colors times its glow, unlit, with white corners so it
    blooms past every light; its `TileLight` shine lights surrounding tiles.
  - Sprites on the map take the light where they stand. A lit sprite takes the corners' mean as its
    color, beside the frame's lights.
  - The world's `Clock` colors each map's sky by its daylight, so night darkens the surface and a
    day's cycle needs no script.

### Text

Text is shaped by harfrust and drawn glyph by glyph from multi-channel distance fields
([font.rs](crates/gg-engine/src/font.rs)).

- **Glyphs bake as text first draws them**, in every build, from fonts' files.
  - A frame's end bakes the glyphs its texts lacked, on the job system's threads: at most 64, and
    about 64 letters' texels.
  - A text missing a glyph draws nothing until all its glyphs are baked, so no text shows in part.
    The run counts the glyphs waited for as loading, so a capture waits for them.
  - Packages hold fonts' files only. The icons' outlines are code, in every build.
- **A font can be text, a `.font` file** ([gg-type](crates/gg-type/src/lib.rs)). Reading it makes a
  TrueType font, and a package holds that. So text shapes, wraps, outlines and falls back in it as in
  any other font.
  - **Letters are strokes of a pen**, not outlines. So one drawing has every weight, width and slant,
    and an agent draws a letter in a line of text. gg-msdf joins the strokes' outlines as it bakes.
  - **The engine spaces and kerns them**, by how near two letters' edges come. Digits take one width.
  - A letter is drawn by its outside, so it stands on its lines at any weight.
  - The engine's own are drawn from type design's rules, copy no font's outlines, and need no license
    but the engine's: `gg:round`, `gg:carved`, `gg:punch`, `gg:pixel` and `gg:arcade`. A game's file
    cuts one: `(from: "gg:round", weight: 12)`.
  - **A pixel font is rows of pixels.** An em is 10 or so of its rows. Text whose size is a whole
    number of times those rows, in the screen's pixels, from a whole pixel, draws with sharp edges.
- **Text in the world takes `TextEffects`**, as the canvas's does: an outline, a shadow and tracking,
  in a component beside its `Text`. So a name reads over a scene without a box. A `Tint` fades them
  with the letters. Glyphs' fields reach 6 texels of an em's 48, so an outline is up to about 0.11.
- **Light and dark text look alike heavy.** Colors blend as light, which makes white on black look up
  to twice as heavy as black on white. So a glyph's edges cover less the lighter its color is, and
  more the darker ([text.rs](crates/gg-renderer/src/text.rs)).
- **Pages hold the glyphs.** A page is a texture of data 1,024 texels square, shared by every
  font.
  - A run reserves 16 pages' texture slots as it starts, so no other texture's index depends on
    when text first draws. A page takes its 4 MiB of the GPU's memory from its first glyph on.
  - Once every page is full, the page drawn least lately empties, and its glyphs bake again when
    next drawn. A page drawn this frame never empties, so a frame draws what it baked.
  - Glyphs a frame's texts want past what the pages hold wait, and warn `engine.glyphs_full` once.
- **A character a text's font lacks falls back.** A text's chain of faces is its own font, the
  game's `fallback_fonts`, Inter, Noto Sans Arabic, Noto Sans Hebrew, then the icons.
  - A font of weight 600 or more falls back to the engine's bold faces.
  - Each character draws from the first face that has it. Marks and joiners stay in the face of
    the character before them. So do spaces, digits and punctuation, if that face has them. So a
    word shapes whole.
  - A character no face has draws the text's own font's `.notdef`.
  - The engine ships no Chinese, Japanese or Korean font, because one takes several MiB, up to
    some 20. A game that writes them names one in `fallback_fonts`, which holds at most 8 fonts.
- **Text runs both ways.** gg-bidi resolves each line's directions by UAX #9 and its scripts by
  UAX #24. harfrust shapes each run of one face, script and direction.
  - A text's first strong character sets the direction of all its lines. `Align::Start` and `End`
    are that direction's start and end sides.
  - Latin, Greek and Cyrillic runs shape without optional ligatures and contextual alternates, so
    carets and wraps fall between every letter. Arabic and Hebrew shape with the font's defaults.
  - A text field places carets and clicks visually. Left and Right move visually on a line of one
    direction, and by the text's order across directions.
- Latin, Greek, Cyrillic, Arabic and Hebrew are covered. Line breaking by UAX #14, vertical text,
  kashida and mirrored UIs aren't ([docs/PLAN.md](docs/PLAN.md)'s Deferred).

### Light

- Models shade by the BRDF paths traced take (`shading.slang`'s `brdf`): glTF's
  metallic-roughness, its dielectric a coat over its base, as the
  [reference path tracer](#reference-path-tracer) says. Lights are KHR_lights_punctual's, binned
  into clusters.
  - Each point shades by the lights that light everywhere, then by up to 128 binned lights in its
    cluster, ranked by peak irradiance at the cluster box and stored in the frame's order.
  - A frame keeps at most 4,096 lights, collected from an incremental multi-scale 3D spatial index
    over the active view volume (unbounded for path tracing and bounce light, expanded for hybrid
    ray-traced reflections). Past 4,096 it keeps the shadows' caster, then directional lights, then
    those nearest the view with sticky distance hysteresis across smooth camera motion. A light at
    NaN is never the nearest. The cap warns `renderer.too_many_draws` once a run.
- Each GGX's light scattered more than once comes back as Cycles' Multiscatter GGX adds it. A
  factor from Cycles' tables of GGX's albedo scales a metal's GGX, read once a pixel
  (`ggx_albedo.slang`). The coat's albedo holds its own, read from the coat's tables toward the
  view once a pixel and toward each light (`dielectric.slang`).
- The sky's specular light follows each view's own GGX lobe under TAA, and the split sum without.
  - Under TAA, what's opaque or masked takes taps each frame, each the reflection off a normal
    visible from the view, on a lattice turned by the pixel's noise. TAA averages the frames
    (`shading.slang`'s `sky_lobe`). So the light converges on the paths', a bright window's
    stretched reflection included.
  - A point that shows a quarter or more of the sky's light by reflection, as metal does, takes 16
    taps, and any other 8. The taps' grain scales with that share. No tap sets the count, so both
    counts converge on the same light. Where the view's reflection replaces it all, there's none.
  - A point that shows under about 2% of it takes the split sum, as most do in a street or a room. How
    much of the sky shows there errs by more than its lookup, and Bistro's frame takes 1 ms of 22 less.
  - Each tap reads the cube the sky is prefiltered from, at the level whose texels span the solid
    angle it stands for: Křivánek and Colbert's filtered importance sampling. Its blur is kept
    above the surface's horizon, so the ground below adds nothing.
  - The cube is kept for the taps: up to 17 MB for an image sky.
  - Without TAA, and on what blends, whose history TAA keeps less of, it's the split sum: a
    lookup in the prefiltered cube along the view's GGX lobe, weighed by that lobe's shares of the
    sky above the horizon and the ground below (`shading.slang`'s `split_sum_light`).
    - The lobe is a linearly transformed cosine fitted to GGX's (src/ggx_ltc.rs). Its shares above
      planes are Lambert's formula's, and its axis holds a wide lobe's lean toward the normal.
    - The cube's lobe reaches below the horizon as far as above it, and a glancing view's doesn't.
      So the lookup's light is split into the sky's and the ground's, the ground looked up just
      below the horizon in its heading. The lookup is scaled by the view's lobe's light over its
      own. So it keeps what it sees, and under a sky even above and below the horizon, it's the
      paths' light.
    - What's left is the cube's lobe's round shape, where a glancing view's is stretched
      ([docs/DEFECTS.md](docs/DEFECTS.md)).
- The GPU tests hold the raster's lights to Cycles pixel by pixel, in two Cornell boxes lit only
  by point lights and the sun (`the_rasters_lights_match_cycles_in_the_cornell_box`). One's blocks
  are rough gold. The other's surfaces are normal-mapped: glossy gold and black plastic seen near
  grazing, a wall the sun lights from behind, and a smooth sphere.
  - Cycles renders the box's direct light with no object casting shadows, a sample at each
    pixel's middle. The raster draws it without shadows or antialiasing, and its light is read
    back before tonemapping. So only the BRDFs and the lights' units and falloff can differ.
  - Each pixel is held within Cycles' noise, the raster's rounding to half floats, and 0.02% of its
    light for the raster's packed corners and normals. Over each square of 8 pixels and the image,
    the rounding and that 0.02% count in full, because neighbors round alike.
  - Pixels beside an edge between quads or a map's texels are left out. Cycles takes about one
    sample in 1,000 up to half a pixel from the middle, whatever its filter, which shows past its
    noise across an edge.
- The sky's light takes the coat as lights do. Its specular reflects the coat's albedo toward the
  view, A(v), and its base the sky's irradiance times 1 − A(v), as under a uniform sky. So a white
  dielectric shows all of a white sky, smooth or rough. A specular-glossiness material's diffuse
  loses to Fresnel what glTF's BRDF loses, the way its lights compute it.
- So lit by lights alone, unshadowed, the raster shows what paths traced show without bounces.
  The GPU tests hold its sky light to the paths', by the split sum
  (`the_rasters_sky_light_matches_paths_traced`) and under TAA
  (`the_rasters_sky_light_under_taa_matches_paths_traced`,
  `a_windows_reflection_under_taa_streaks_as_the_paths_do`).
- A clearcoat lies over the rest, and a cloth's sheen over both, as paths traced layer them
  ([layers.slang](crates/gg-renderer/shaders/layers.slang)).
  - Materials with either, with a dielectric's specular color, or that let diffuse light through,
    draw through shaders of their own: the model shaders again, compiled with `LAYERED`. RGB coats
    for every dielectric cost a view of them up to an eighth of its frame. In the visibility buffer,
    a second pass shades their pixels alone, which the first leaves.
  - Each light reflects off both layers, as a point or by its size, each layer above its own horizon.
  - The sky's and bounce light reflect off each layer by its own lobe. What's below keeps what the
    clearcoat passes toward the view. The sky's taps on GGX below it weigh what it passes each way,
    or metal showed up to 18% too much ground near a ball's outline.
  - A sheen's lobe is wide. So 8 taps of the sky by its cosine do, it takes bounce light as the
    diffuse does, and a light of a size lights it from its middle.
  - `clearcoats_match_paths_traced`, `sheens_match_paths_traced` and
    `a_dielectrics_specular_color_matches_paths_traced` hold them to the paths, on balls under a
    lamp, a sky and beside a bright block.
- A leaf or a curtain lets through diffuse light from behind it, as paths traced do (`let_through`
  in [shading.slang](crates/gg-renderer/shaders/shading.slang)).
  - A light behind it lights its far side, by the shadows there, as a point or by its size.
  - The sky's and bounce light come through from round its far side by the probes, darkened by the
    view's ambient occlusion, which sees its near side alone.
  - What probes', the gather's and reflections' rays find lets light through too, so a leaf lights
    the ground under it, and a mirror shows it glowing. Its shadow is as dark as an opaque one's.
  - `leaves_match_paths_traced` holds a leaf to the paths, bare and under layers, with a lamp behind
    it and under a sky, and a metal ball that reflects a curtain with a lamp behind it.
- Glass takes its share as paths traced weigh it, (1 − metallic) times the transmission, and its
  coat and base the rest. It reflects by GGX of Fresnel 1.
  - A smooth thin wall passes and reflects what Cycles' thin wall does at the view's cosine, as
    paths traced take a smooth one, and passes what's behind it straight through.
  - A solid's glass bends what's behind it as paths traced do, by Snell's law at each face, and
    darkens it by Beer and Lambert's law over the way inside, which its rays find in screen space
    ([refraction.slang](crates/gg-renderer/shaders/refraction.slang)). What its far face reflects
    back inside takes the sky's light its way, or between parallel faces what the front face's
    reflection found, so a clear solid in a uniform sky shows the sky whole. A hollow solid's far
    wall takes its share of the light past the near one, from the sum of all such faces along the
    view's way. `the_rasters_solid_glass_bends_light_as_paths_traced_do` holds both to the paths.
  - Rough glass blurs what's behind it by GGX's own lobe: its slopes are Student's t of 2 degrees
    of freedom, a mixture of Gaussians that the copy's levels take shares of. So the blur keeps
    GGX's long tails, which a Gaussian as wide at half height would cut to half the width of the
    paths' at an edge. `the_rasters_frosted_glass_blurs_as_paths_traced_do` holds it to the paths.
  - It casts what it lets through of the sun's light, colored, into maps of its own (below). It
    reflects what the view shows by its own steps through the copy, not by the reflections pass,
    and the rest by its own rays where the frame traces reflections. As what blends, it takes no
    ambient occlusion.
- A light of a size lights by all of its sphere or disk, in closed form (`sized_brdf` in
  [shading.slang](crates/gg-renderer/shaders/shading.slang)). One a fifth as wide as the lobe or
  less, above the horizon, lights as a point, which is within 1%.
  - Its highlight is GGX's distribution integrated over the light exactly (`sized_specular`). The
    light's image among the normals is an elliptic cone, whose clamped cosine has a closed form.
    Smith's visibility and Fresnel are taken at one way, the image's middle.
  - It takes a lobe's normal, roughness and view alone, so any lobe can call it. It needs no table.
  - What a surface sees of a light its plane cuts is taken as a smaller cone about the middle of
    what's left.
  - `a_lamps_highlights_match_paths` holds it to the paths: metal and plastic, of roughness 0.1 to
    0.5, under lamps of 5 and 30 cm. Half the squares are within 0.2%, and nine in ten within 1%.
- One directional light casts shadows: the brightest one that casts. It uses four cascades, kept
  steady in the world as the view moves. Point and spot lights cast by maps of their own (below).
  - Past the cascades, a fifth map shades to ten times their reach, a kilometer by default. Its
    texels are as much wider: 0.7 units for a view of 36 degrees. It holds only what holds still and
    reaches 2 of its texels from its middle, so it costs its memory and few draws. Reflections trace
    a ray past the cascades instead.
  - Where one map gives way to the next, their shadows blend over a tenth of the way. Under TAA each
    pixel reads one of the two, a different one each frame, so the blend costs no read. Without, it
    reads both there.
  - The player's shadow quality sets how fine their maps are. The lowest also leaves out casters
    too small to show, because drawing the casters is most of shadows' cost.
  - Each cascade's map of what holds still is kept from frame to frame, in 32 by 32 tiles
    ([cache.rs](crates/gg-renderer/src/shadow/cache.rs)). A frame draws it only when it lacks a
    tile the view's shadows are read from: where the view came to look, or where something that
    holds still came or went. It then draws the tiles the map lacks within a tile of those. A
    still view of a still world draws none.
  - What moves is drawn over a copy of that map: a second map a cascade, which the view reads
    while anything moves over the cascade. A frame copies into it the tiles the still map drew and
    those under what moved, then draws what moves over them. So a caster that moves costs a copy
    of the tiles under it and its own draws, and no draw of what holds still
    ([casters.rs](crates/gg-renderer/src/mesh/casters.rs)).
    - A scene's instance moves from when it's set or changed until it has held still for 32
      frames. The still map then takes it in, which draws its tiles once. So an instance set
      every few frames, by a simulation that ticks slower than frames are drawn, stays out
      between.
    - A skinned mesh's instances always move.
    - A frame's own draws hold still: each frame makes them anew. One that differs from the
      frame before is drawn into the still map again, where it was and where it is.
    - The second maps are made once something moves, and take as much memory as the cascades' first.
  - A map holds a box a tile wider than what its cascade shadows, and the box moves a tile at a
    time. So a view that moves draws a map once per tile's width it moves by, not every frame. The
    spare tile costs a cascade a thirty-second of its map's texels across.
  - A map is addressed round its edges. So as a cascade's box moves over the world, its texels stay
    where they are in the map, and none is copied.
  - A kept tile holds every caster over it, not only those the view's outline keeps, so it stays
    right as the view turns.
  - A frame draws every map afresh, as a renderer that keeps nothing would, when anything may have
    changed: the light turns, the cascades change size, the origin moves, or a mesh, texture or
    shader comes or changes. A material that changes, or a texture's pixels, change only the tiles
    under the casters they cut out.
  - What a game's own shader draws moves, and is drawn anew each frame, because the shader may
    move its vertices by the frame's time or camera. Only the engine's opaque and masked model
    shaders keep their shadows.
  - A light of an `angle`, as the sun's 0.53 degrees, casts penumbrae as lamps do, below
    (`sun_penumbra` in [shading.slang](crates/gg-renderer/shaders/shading.slang)).
    - The reads reach 32 texels at most. So its cascades keep their points that much farther
      inside, which makes their texels 3% wider.
    - A map holds depths up to 7 of its cascade's radii toward the light. A caster past them
      casts as wide a penumbra as one there.
    - `a_suns_penumbrae_match_paths` holds them to the paths, and across cascades' borders.
  - Glass casts what it lets through, colored, into a map of its own a cascade, half the shadow
    map's texels each way ([shadow.rs](crates/gg-renderer/src/shadow.rs)). Each texel sums the
    optical depth of the glass nearer the light than what the shadow map holds there, and keeps
    the nearest glass's depth. A point behind that glass takes the light it lets through.
    - A thin wall lets through what its slab does along the light, as paths traced pass a smooth
      wall's light to their shadow rays. `the_rasters_glass_passes_sunlight_as_paths_traced_do`
      holds it to the paths.
    - A solid lets through what each face's Fresnel leaves, and absorbs by Beer and Lambert's law
      along the light's straight way inside. Each face adds or takes away its distance toward the
      light, stopped at what the shadow map holds. So a solid partly behind what's lit absorbs
      only to there. `the_rasters_solid_glass_absorbs_the_sunlight_it_passes` holds it to the
      formulas.
    - The maps are drawn afresh each frame glass casts, after the shadow maps, from one culling
      view of the glass in all four cascades.
- Lamps, the point and spot lights, cast shadows into tiles of one atlas, kept from frame to frame
  ([lamps.rs](crates/gg-renderer/src/lamps.rs)).
  - A point light takes six tiles, the faces of a cube. A spot takes one, or six past 50 degrees
    from its axis. Each tile holds 8 texels past its face's sides, so the filter reads one tile
    across a cube's edges. The filter is the cascades'.
  - A tile's side follows how large its lamp's reach is on screen, from 128 texels to an eighth of
    the atlas's, or a spot's to a quarter. The atlas takes as much memory as the cascades' still
    maps at each shadow quality.
    - Where the lamps don't fit, tiles get coarser, to 64 texels at the least. The lamps out of view
      give way first. Those in view keep texels of like width on screen, so the near ones keep finer
      tiles than the far ones. In Bistro, 1,417 rows high, the nearest five of its 96 lamps have 512
      texels and the farthest 64.
    - So 160 point lights cast at the least quality, and 256 lights at the rest. Past that, those
      that send the view least light shade unshadowed. A lamp that gains or loses its shadow in view
      fades over 16 frames.
  - A tile is drawn again only when its lamp moves by a millimeter or turns, something that holds
    still over it comes, goes or changes, or its size changes. So a scene and a view that hold
    still cost the lamps' lookups alone, and a view that moves draws a lamp's tiles anew each time
    its reach on screen has grown or shrunk by about 1.7 times. Where the lamps don't all fit, it also
    does as lamps come into view and leave it.
    - A texture's pixels or a material that change count only for the casters they cut out. A mesh,
      a texture or a shader that comes, as while a scene loads, counts for every tile.
    - A tile picks its casters' levels of detail by its own texels, not the view's. The shader's
      offset takes a pixel of the view more, because the view may draw a coarser level.
    - The offset is all along the normal. Toward the light, as the cascades' last texel is, it
      would take a point at a thin wall's foot through the wall. It grows with the tile's slope to
      the surface, which jumps where two of a cube's faces meet. So near an edge each face takes on
      the offset of the one beside it, and a shadow crosses unbroken.
  - What moves is drawn over a copy of the tile, in a second atlas that the view reads there. Only
    the lamps whose light reaches the view take it.
  - A frame draws at most 48 tiles of what holds still, in a scratch map, and copies them. A lamp
    shows its shadow once all its tiles are there. `gg capture` and `Context::light_settling` wait
    for them, up to 240 frames from when nothing loads. A lamp that moves has all its tiles drawn at
    once, half as fine, so its shadow never mixes two places.
    - A cut draws as many as the scratch map holds, and each new lamp's coarsest first where they
      don't all fit. So a view of up to 170 new point lights at the default quality, and 42 at the
      least, opens with the shadows of all that has loaded. What comes to be drawn later casts once
      the 48 tiles a frame have gone round.
    - Past 48, as with more than eight point lights that move, lamps take turns. A lamp's wait
      counts more the longer it is, and four times as much where the lamp or a caster moved, so
      none waits for good.
    - A lamp that waits keeps the shadow it had, whole, cast from where it was. Shaders read that
      place with its tiles.
  - The CPU finds each tile's casters. The cascades' culling is a view a map on the GPU, and a draw
    a run in each. A lamp's tile sees few of a scene's runs, and dozens of tiles may be drawn in
    one frame, so finding them first costs less than drawing the empty runs.
  - A light's `radius` is a sphere that shades nothing: a caster inside it isn't drawn, and one
    that reaches out is cut there, as Cycles' rays stop at the sphere. So a bulb's mesh doesn't
    shut its lamp in.
  - A lamp of a `radius` casts penumbrae, by percentage-closer soft shadows (`lamp_penumbra` in
    [shading.slang](crates/gg-renderer/shaders/shading.slang)). Eight reads of the tile, out to
    where something a quarter of the way from the lamp shades, find what stands between. Eight
    more filter as wide as the lamp's disk is there, at the mean depth found.
    - The reads turn by a pixel's and a frame's noise, which TAA averages. Without TAA, penumbrae
      show grain.
    - Each compares with the depth of the point's own plane where it falls, so the point needs no
      offset. The shadow then stays at its caster's foot, however wide the filter.
    - The filter is a texel wide at least, so a shadow is sharper at its caster's foot than one of
      a lamp of no size, whose filter is the cascades'.
    - Where nothing found shades, or everything does, the second eight are skipped.
    - A lamp too dim there for its penumbra to show casts a hard shadow, which costs less: one
      whose light the surface shows at under a 600th of white.
    - In ray-traced reflections, lamps shine from points and cast hard shadows.
    - `a_lamps_penumbrae_match_paths` holds penumbrae to the paths: within 2% of the lamp's light
      in half their squares, and 8% in nine of ten.
  - Both sides of a triangle cast, as paths traced take them, so a lamp in a closed shade lights
    nothing outside. `a_point_lights_shadows_match_paths_on_every_face` holds them to the paths,
    pixel by pixel off the edges.
  - `shadow_distance` is how near what the lamp lights must be to the view for it to cast, fading
    over the last tenth.
  - Glass and what blends cast nothing. The fog's volume takes the shadows by one lookup a lamp,
    and ray-traced reflections take them hard.
- A sky is an image or an atmosphere, prefiltered on the GPU only when it changes.
  - Image skies prefilter unturned (with specular faces at least 128 texels wide and 5 levels), and
    shaders turn their cube lookups by `sky_turn` so turning a sky costs no prefilter or allocation.
    Frames that render a view without a sky release the sky's cube and filtered light.
  - A sky and its sun are one.
  - The atmosphere is made from the brightest shining directional light.
  - An image's sun is found by its contrast with the sky around it. It lights as a directional
    light in place of the frame's, and shadows as far as the brightest directional light would. Its
    angle is that of an even disk whose light is spread as wide as the image's.
  - Swapping an image, or turning it about up, relights the world with no light to aim.
  - Either sky's light leaves its sun out, except to the path tracer, which takes an image's sun
    from the image ([Reference path tracer](#reference-path-tracer)).
- An image's sun is found on the CPU, by the thread that decodes the image. So it lights from the
  first frame showing the image. Until then the directional lights do.
  - The cooker finds it in the image's floats and keeps it in the texture's file. A block of BC6H
    holds a line or two of color, so its few brightest texels take one hue: found in blocks, the
    showcase's sky's sun is 12% short of blue against red, or 400 K warmer.
- The atmosphere is Hillaire's.
  - Its shaders work in kilometers above the ground, not in radii, at which f32s are half a meter
    apart. So every GPU finds the same values near the ground.
  - The CPU dims the sun's light reaching the world, once a frame.
  - A set sun casts no shadows. The next caster takes over.
- Height fog: a pass fogs what's opaque from depth, including the sky and the clear color.
  - What blends fogs itself as it draws. A pass over the colors would fog it as far away as what's
    behind it.
  - A game's blending shader draws unfogged unless it fogs itself, like `shaders/fog.slang` does.
  - Within its volume's reach under a perspective, the fog is lit in 3D images of froxels, 8 pixels
    across through 1080p (aspect-preserving up to 240 along the longer side, matching 240×135×64 at
    4K) and 64 slices deep: the sun's light and lamps' shadowed. Each frame's light
    samples antithetic pairs for density, sun shadows and sky cover across an 8-frame cycle
    dividing TAA's offsets, blends a tenth into the previous frame reprojected at each froxel's
    middle, and sums front to back. The fog's pass and what blends read the sums, and the closed
    form goes on past them.
  - Froxels, not a march per pixel: what blends reads the same volume, and the cost is per froxel.
    So a shaft narrower than a froxel blurs.
  - Within the volume, the light from all around is what bounce light's probes find in the air: the
    sky's in the shares they see of it, and what surfaces send. So shafts show in daylight fog
    indoors, and a covered hall's fog glows as dimly as its walls.
    - Fog takes it as irradiance from ahead of the eye's way and from behind it, in the shares that
      match its phase function's slope. An average over all ways would light a street's fog by the
      sky overhead, which fog that scatters forward sends down, not along the street.
    - It's found in cells of 2 froxels each way, because probes stand far apart.
    - No froxel is lit farther than its column shows, so what's lit behind a thin wall doesn't
      shine through. Once what hid a froxel leaves, it starts over, so nothing trails behind it.
  - Without bounce light, a cover hides the sky from the air: the depth of what's opaque drawn
    straight down round the eye each frame. Each froxel's point takes the share of the sky above its
    horizon, weighed by the phase function: none under a roof. A height map can't see under
    overhangs, so air there sees no sky past the overhang's side.
  - Rays off the view, the screen's reflections' and glass's, cross fog that the volume doesn't hold.
    All of such a way is lit as the air halfway through its fog is: from all around by the probes,
    and by the sun where its shadows let it (`shaders/air.slang`). The froxels hold light scattered
    toward the eye, not along the ray.
  - Lit particles (`ParticleEmitter::lit`) take the air's light too: from all around by the probes,
    and from every light past its shadows. They scatter it alike every way, so they need no normal.
    - Each looks it up at four points, in its vertex shader: 1.4 ms for 100,000 in view on an M5
      Max, and nothing for those off it. A volume that they shared with the fog would hold the light
      that the fog's phase function sends the eye, not the mean, and leak through walls as thick as
      its cells.
  - Views without bounce light keep the whole sky's light on surfaces, so covered rooms don't go
    black. Views with bounce light (`Environment::bounce_light`) replace flat sky diffuse and
    specular with probe-weighted geometry bounce and sky visibility (`bounce_light.rs`,
    `shaders/bounce.slang`), and cap AO's radius at a cell of the cascade that lights the point.
- Bounce light's probes hold the light of paths, as far apart as they stand. The GPU tests hold them
  to paths traced in the Cornell boxes, a sunlit room and a court.
  - A probe's light is the mean of its updates, each of 64 rays that go on through one
    low-discrepancy sequence. In a still scene the mean holds up to 256 updates, and all stop after some
    2,500 frames in a room. In one that changes it holds what a probe takes in 400 frames, and at least
    83, each new one of which then weighs 2.5%. The sequence runs on past what the mean holds: updates
    picked by frame instead leave a room's light straying 1.8% over time, not 1.1%.
  - A probe keeps its light by 7 by 7 ways, from edge to edge of an octahedron, so each axis is one of
    them. Read between ways that lean 19 degrees off it, a sunlit room's ceiling comes out 4% dark.
  - A point takes the light of the probes round it that see it, by how near each one's rays end on
    average that way, and how much that varies (`seen_weight` in `shaders/bounce.slang`).
    - It goes by how near, not how far: by distance, the few rays that pass a roof's edge let a probe on
      the sunlit roof light the wall under it, in a pale patch by each probe.
    - A probe must see a spot a little toward the eye, which is clear for sure. A spot along the point's
      normal can lie under the floor, as by the bevel at a wall's foot, and shows as dots of sky light.
  - 16 more rays go round the four lamps that light the probe most, within 35 cm of each and more often
    the nearer. A lampshade's inside is a few square centimeters far brighter than its room, and gives
    the render lab's lamp room over half of its bounced light. Rays spread evenly find it by luck, and
    probes that did showed on walls as round patches.
  - Within 35 cm of a lamp, a ray goes on over what it hits as a path does, four times at most, and
    only then reads probes. No probe stands inside a shade, and light bounces about a white one's
    inside several times before it leaves. It goes on only while a fifth of the light there would come
    that way: a lantern's black iron isn't worth two walks more.
  - Those rays go by the lamps' places alone, not by what a probe's rays found before. Both kinds of
    ray would go on through sequences that depend on each other, which counted light 2% too bright a
    bounce, and a white room 10%.
  - Light bounces on by the probes a ray's hit reads. A probe's second to fifth updates step 1.35 times
    as far as the light they find, which has yet to bounce on. Longer steps, as the Chebyshev
    iteration's, find light sooner where no ray is noisy. But they magnify the noise of an update's
    rays: the render lab's cloth settled 7% too bright, and took 2,000 frames to lose it.
  - What a ray finds sends on what it diffuses and what its metal or coat reflects, at a roughness of
    0.25 or more. A smoother lobe is found by too few rays.
  - A ray reads textures by the patch it stands for, 0.44 times as wide as it is far, and no normal
    map. One texel would stand for all of the patch, so a texture's contrast would show as noise.
    Its texels are small beside its triangle, because texels that reach past a lamp's panel in an
    atlas dim it by the black round it.
  - A ray's end is lit by one light, picked by how much it lights that point, and shadowed by a ray.
    Lamps' shadow maps would save up to 7% of a Bistro frame that traces the most rays. But they're
    drawn over the frames after a cut, just when those rays are traced, and change with the view.
  - The sky's light at a point is its irradiance times the share that nothing hides, weighed by the
    sky's light each way. A court open to the zenith sees none of a bright horizon.
  - A reflection's share of the sky is its own lobe's. Each probe also keeps how much of the sky shows
    round each of 100 ways, some 15 degrees apart, a byte each (`bounce.slang`'s `sky_share`). By a
    hemisphere's share, a lobe toward a wall takes the light of the sky overhead: in a model of Sponza,
    what's smoother than a roughness of 0.4 then reflects 7 to 23 times too much of it.
    - A lobe up to a roughness of 0.5 takes the share round its way. A rougher one leans to the
      hemisphere's, because it's nearly as wide.
    - It's a share and not the light seen, so a sky that turns or brightens needs no new rays.
    - Metals and coats that a reflection's rays hit take it too. A metal floor before a dark wall then
      shows 0.12 of the sky in a mirror, where a hemisphere's share gave 0.29 and paths find 0.05.
  - Probes keep no other light by direction, because rough reflections would gain nothing. In a model of
    Sponza's three views, points of a roughness of 0.5 to 0.65 stray from paths by 0.16 to 0.20 in log2
    as they are. By one read of a 16 by 16 image of each probe's light they stray by 0.19 to 0.28, and by
    reads all over the lobe by 0.16 to 0.23. Even by all that a probe sees they stray by 0.14 to 0.18,
    because it stands elsewhere than the surface.
  - Probes stand 0.2 cells off walls. Light is read on surfaces only, and between a wall and its
    probes nothing interpolates. A probe half a cell off is nearer all that lights the wall, and
    found too much in every room.
  - The wall is the plane through all of an update's hits on it. The nearest ray's way leans off it,
    and by a floor too few hits lie on the plane across that. Probes then stand 0.2 or 0.9 cells off
    by luck, and blotch the wall's foot by up to half its light. A second wall moves a probe along the
    first only, or a pedestal across from a wall would draw it off the wall.
  - A probe also keeps two walls' planes, those that the most of its hits share, and is hidden from a
    surface past one if the wall reaches there (`past_walls`). Its distances alone can't tell a point from
    a wall a tenth of a cell before it. So probes outside a room with thin walls lit its edges, in a
    ragged band that went in and out once a probe. The plane it stands by won't do: by an edge it goes
    through both faces' hits and is neither's.
  - The finest cascade's probes are half a `BounceLight::spacing` apart where the view looks near.
  - Each cascade's middle is what the view looks at, so a view that turns on the spot swaps probes too.
    Middles that lean back toward the eye keep them. But the finest cascade then reaches less of what the
    view shows: the render lab's window room comes out 2.6 points further off, and a walk down a gallery
    ends 2.0% uneven, not 1.4%.
  - A probe in open air turns on once a ray finds something near it. It turns off again if its rays find
    nothing near, but only while it warms, or once its cascade is no longer the coarsest. Few rays find a
    lamp's cord. So a warm probe that turned off would go on and off for good, and its light never settle.
  - Probes are the world's, not the view's. So a cut within a world keeps those that the new view stands
    among, and its first frame shows their light. In a test hall the typical block is then within 4% of
    where it ends. Probes that start over show black for some ten frames.
  - They start over at a cut to another world: one where fewer than half of the scene's instances or of
    the lamps stayed, or whose sky or sun is off by a fifth. They also do where the view leaves the
    reach of all but the coarsest cascade.
  - Where a lesser part of the scene as large as a door comes, goes or moves with a cut, every probe looks
    whether it sees through what's new. In a test room, 2% of the light that a wall now stops is left 24
    frames later. Without the look, a third of it is left after 200.
  - Until such probes have settled the view shows light that flashes and mottles. So a frame updates up to
    a cascade's probes until then, seven to twelve times as many, which takes some 45 to 60 frames. A fade
    that hides the cut lasts until `Context::light_settling` is false. The front end keeps a change of
    scene dark so, and the showcase fades between views so ([fade.rs](games/showcase/src/fade.rs)).
  - A scene that a cut swaps for another puts its probes by, and a cut back takes them up again. So a room
    that was there before has its light in the first frame.
    - It's the same scene if seven eighths of what came is what went: the same meshes and materials at the
      same places. What has changed of its lights since is looked for as between cuts.
    - A scene's probes take 61 MB. Up to 12 are put by, in a 32nd of the memory that the driver gives the
      process, and none past three quarters of it. They go once any mesh does, as with a change of scene
      file, or once a frame, what streams or what rays trace finds no room.
  - A cut to a scene that still loads starts them over again once all of it is there, images that
    threads still decode too. They would find its walls and colors by slower rounds otherwise.
  - A view that turns or walks on from its cut keeps bringing in probes, so its light never counts as
    settled. The reset ends all the same, after as many updates as it can need, and by then what the
    view shows is about as right as a still one. So a fade needs a limit in frames too.
  - The probes that light what the view shows update first. The view's opaque depth marks them, at every
    eighth pixel each way, and the next frame's schedule reads the marks. In a room 6 meters wide they're
    about a tenth of those that are on, because a cascade is far larger than a room.
    - Those that have yet to update go first, then those that warm, then marked ones with fewer than 32
      updates, which a patch of sun leaves uneven. The others wait their turn, marked ones an eighth as
      long. So a room's marked probes update every 5 frames, and not every 32, for the same cost.
    - So what a walk brings into view is as even when the walk ends as it was four seconds later while all
      probes took equal turns.
    - After a cut, light counts as settled once the marked ones have had 32 updates.
    - The rest still update, because the light they hold reaches the view over a bounce.
  - A probe tells by itself that its light has changed, as when a crate lands or a screen plays on, which
    no look below finds. It keeps the mean of its last 8 updates, and how far chance takes one of
    them off it. Where that mean is off what the probe holds by four times what chance explains, and by
    5%, the probe counts as just warm. So its next updates come first and outweigh what it held. Under a
    patch of sun chance explains much, and small changes there still take hundreds of frames.
  - Reflections found while probes start over aren't averaged on. They're mostly of a sky that nothing
    hides. A mean that held them would keep itself wrong, because the view it's drawn into is what the
    next frame's rays find: Bistro's lamp posts and cobbles shone for three seconds.
  - Probes' rays take a lamp that flickers by the mean of its light over half a second, and follow that
    where it strays 5%. A change they follow adds the noise of an update's few rays, so a torch would leave
    its room 3% uneven, and not 0.3%. A lamp that's switched, or that holds still again, they take as it is.
    One that goes dark for up to four frames only flickers.
  - When a lamp, the sky or a surface's material changes, each active probe traces its last update's
    rays again, and its light changes by as much as what they find. So a room follows a lamp that dims
    or turns on in about 60 frames, and one too far to light it leaves it as it was. Lamps are matched by
    where they are in the world, so they stay the same where the frame's origin moves.
    - One new update beside the mean can't tell. Where a patch of sun lights a room, half of them are a
      fifth off by chance, and probes that started over for that left its walls 15% uneven while any
      lamp flickered.
    - They look four times, because light bounces on between a room's probes. Settled ones take no new
      rays meanwhile, unless lights keep changing for longer than that.
    - The more of a probe's light is new, the fewer updates its mean counts as. One with mostly new light
      warms anew, in step with the others. Till it has, it counts for a tenth beside warm ones, because its
      first rays are noisy. Where all those round a point warm, their cascade still lights it. Were its
      share handed down, as by those that scroll in, a dark room's walls would flash with the light of the
      probes outside them.
    - A round waits 32 frames at most for those that warm. One that warms changes what the probes round it
      find, and some would start each other over for good.
    - They also look when something as large as a door comes, goes, sets off or comes to rest, or a quarter
      as large takes another material or emissive. What goes on moving starts no look, nor does a skinned
      body. In a sunlit test room, 5% of the light is left 60 frames after a shutter has slid shut, where a
      third was left after 200. Where rays that such a look traces again end elsewhere within two cells of
      a probe, it starts over with its distances.
    - And when a frame first writes into a texture that a material samples, such as a screen in the world.
      One that's written every few frames only keeps the probes awake, and they follow it by new rays.
    - Those looks are paid back over three times as many frames. So where machines stir for good,
      probes look in a third of the frames at most, and at no higher budget.
  - When the sun comes, goes or turns by a fifth within a round of looks, new rays look, and a probe a
    fifth off warms anew. Rays that missed the sun's patch before can't tell that it's gone.
  - When meshes come or go, all probes look, those turned off too. One whose rays reach elsewhere
    than it held starts over from them. Else a room whose walls load late keeps the open sky's light
    for minutes. Where an eighth of the sky it saw goes or comes, its shares of the sky by direction
    start over from the same rays. Textures that only sprites show, such as pages of glyphs, start no
    look.
- Under bounce light, ambient occlusion holds how much of the probes' light reaches a point, not how open
  the point is ([ao.slang](crates/gg-renderer/shaders/ao.slang)). Probes a cell apart already hold the
  light of the walls near them. Scaled by the open share too, the edges where the render lab's lamp room's
  walls meet came out a fifth darker than the walls.
  - It's the probes' light, less what they hold from the ways that something near blocks, plus the light
    that thing shows. What faces away counts a fifth of the light at the point, for its far side: by none, a
    curtain's folds beside a window showed dark smears. So it's 1 wherever every way sends the same light.
  - The less that's blocked, the narrower the lobe about its way that says what the probes hold there. A
    cosine's takes in the open sky over a low thing. With the narrower one, the render lab's view of
    metals comes 12% nearer the paths, by the shaded steps between them, and Sponza's views, the courtyard
    and the window room 3 to 5%.
  - That light is the frame before's. Each frame keeps how bright its view is before fog and glass, a
    number for each pixel of the occlusion. Frames that show a channel go on by the last one's.
  - Occluders reach a cell of the cascade that lights the point, up to the scene's radius: past that the
    probes see what hides light.
  - It's one number, by luminance. In the render lab's views near light's own color came no closer to the
    paths. But near things give back none of the sky's color, so shading takes the less of that, the less
    is let through. And it's at most 1, so a small lamp on screen lights nothing that the probes don't.
  - `occlusion_keeps_an_even_rooms_edges_and_darkens_a_black_boxs_foot` holds both sides of it.
- With `Settings::gathers_light` (`GG_GATHER=1`), rays of the view's own find what the probes can't:
  contacts, creases and what near surfaces color
  ([near_rays.slang](crates/gg-renderer/shaders/near_rays.slang),
  [near_light.slang](crates/gg-renderer/shaders/near_light.slang)). It's off by default, for its
  cost ([docs/PLAN.md](docs/PLAN.md#open)).
  - It takes the place of ambient occlusion and of the probes' light on what's opaque. So nothing
    near is counted twice, and nothing far is left out.
  - A quarter of the pixels trace a ray a frame, by turns, over the plane the depth shows. In a view
    of more than 1920×1080 pixels, it gathers at half the drawn size.
  - A ray that hits a cell of the probes or more away takes their light there. Nearer, as inside a
    shelf, probes see over what hides the hit. There it takes what the view gathered last frame, or
    goes on as a path does.
  - A ray's way is one of twelve, picked by how much light a probe near the point found that way
    ([bounce.slang](crates/gg-renderer/shaders/bounce.slang)'s guides), and nine of them are drawn by
    the cosine, three round lamps. The ray counts by how likely it was picked, so the mean stays right.
    - The probe is one that's on and before the surface. Beside a wall half of those near the point are
      in the wall. A ray picked without a probe finds a lamp's inside once in 10,000, which showed as
      sparks.
    - The twelve stand in a lattice round the pixel's noise, so neighbors pick from other ways and
      don't miss a bright spot together.
  - What a ray lights where it ends has a roughness of 0.6 at least. A lamp's glare off its own brass
    is found by few of a thousand rays, and showed as sparks.
  - The lights at a hit are shadowed by rays. The shadow maps keep only the tiles the view reads, so
    a hit off the view reads lit.
  - Rays average over frames, 64 at most, then over neighbors on their plane. A point that comes into
    view starts from the probes' light, which its first 16 rays outweigh by the square of their count.
  - While the view moves, each frame reads a pixel's mean from between texels, which wears creases away.
    So it's read by Catmull and Rom's weights, which blur less than linear ones, and holds 12 rays at
    most.
  - Where light changes, and only there, a pixel forgets what it held. So a walk or one flickering lamp
    costs the rest of the view none of its rays.
    - Each pixel keeps the light of its last 4 rays apart. The blurs carry how far that is off the mean,
      and how far the rays' spread alone would put it off. Past three times that, the pixel goes on from
      its last rays. A clamp to the last rays' own spread would darken light that few rays find: by 10 to
      13% in a model.
    - Points that probes light which warm to a changed lamp hold 3 rays.
    - After every probe starts over, so does every pixel. A longer mean would keep the light they showed
      bouncing between what the view shows.
  - The more rays a pixel holds, the less far its blur reaches past what they found near it: a fifth of
    that distance at 64 rays. So a vase's shadow on a table sharpens as the view holds still, and a
    wall far from all else stays smooth. The history keeps the mean of 1 over those distances.
  - Each pixel keeps the way its light came by too. So bumps lean toward it, and rough surfaces
    reflect it.
  - `gathered_bounce_light_in_the_cornell_box_matches_paths` holds it to the paths.
- Ambient occlusion and reflections need opaque depth before anything shades.
  - Without a visibility buffer, the view's two passes draw only depth, and a third draws everything
    shaded.
  - The reason: a game's opaque shader may discard, and two pipelines aren't bound to place a vertex
    alike.
  - So forward opaque vertices draw twice, and the model shaders' vertices draw a third time for
    reflections' normals.
  - With reflections on, every culled run draws once more, by indices, for its far sides' depth.
- Reflections are traced from depth before shading. So the visibility buffer's shading and forward
  shaders take them alike.
  - A composite after shading would need normal, roughness and specular weight in images. Every
    pipeline, games' too, would have to draw those images.
  - The pass that finds normals writes each surface's roughness and head-on reflectance beside them,
    so the trace knows each lobe before anything shades.
  - Under a clearcoat, a surface has two lobes and a pixel holds one. Where both reflect sharply
    enough and their roughnesses are more than 0.1 apart, they share its pixels: the rougher's has
    one in 4, traced every frame. Shading reads each layer's from the pixels nearest that have it, a
    sharp one's along its edges. One lobe for both lost a metal's block or a clearcoat's mirror.
  - Without TAA, each ray is the mirror's, so both layers blur the same rays, each by its roughness.
- Under TAA, a reflection is the light over each pixel's own GGX lobe, as paths traced find it
  ([resolve.slang](crates/gg-renderer/shaders/resolve.slang)). So it sharpens where what it shows
  touches the floor, and stretches at a glance.
  - Each pixel's ray leaves off a normal visible from the view, turned by the frame's noise. Rays are
    dealt by need, one from every frame to every 16th:
    - A surface that the last frame didn't show goes by its material. Below roughness 0.2 it traces
      each frame, and above every second, or every fourth where it shows less than a quarter of what
      it reflects.
    - One that it showed waits for longer where its lobe spans many pixels, as long as those still
      trace 3 times the rays that it takes from them. So each pixel averages as many rays as ever,
      and a contact, whose reflection is sharp, keeps its own. Two pixels beside each other take
      more of the same rays, so a glossy floor's light strays by up to a quarter more as the view
      moves.
    - Where 1 pixel in 4 or fewer is due, they take their noise by their places among each other,
      not by their own. By their own, their ways clumped, and floors showed blotches.
    - Past a budget of rays through the scene (`Settings::reflection_rays`), all wait for longer
      alike. The pace comes from the last frame's count, so no frame waits for its own.
    - The rays due are listed first and marched together. A SIMD group of neighbors takes as long
      for one ray as for 32.
  - A ray that escapes a ray-traced scene takes the sky its way. So what hides the sky from a lobe
    hides that part of it alone.
  - A ray that hits beside an outline on screen is traced through the scene, because the kept colors
    mix both its sides. So is one that hits within a pixel of where something nearer stood in the last
    frame: from there, floors took the light of what had just slid off them.
  - What a highlight adds past 1.5 times white is traced too: the kept colors hold it where the view
    sees it, not where the ray does.
  - Without ray tracing, a ray that meets its own surface within 2 pixels is left out, and its
    neighbors stand for it. Taken as the sky's, it drew a light line at every contact.
  - Each pixel then takes its neighbors' hits as its own, weighed by what its lobe reflects from
    them over the density they were drawn by. This ratio estimator adds rays without widening the
    lobe. The weights hold the Fresnel's shape, and shading multiplies its size and the albedo in.
  - Neighbors come from as many pixels as the lobe spans, fewer on a curve, whose rays part faster.
    On a ball of roughness 0.25, taking them as from a floor left the light 1.6% off, not 0.3%.
    Bumps don't count as curves, because a few pixels' rays leave a lamp-lit street in specks.
  - A lobe thinner than half a pixel takes its own ray, over 8 frames while nothing moves. More would
    blur what antialiasing averages. Where that ray strays by more than white, it takes neighbors and
    frames too, because antialiasing weighs light by 1 / (1 + its luminance) and would dim it.
  - Up to 128 frames average. The last frame's are found at the reflection's image: as far behind the
    surface as its rays went, and nearer behind one that bulges. Where the surface there was another,
    they're found where the surface was.
  - A lobe shows things near and far at once, and one place of the last frame holds the light of one.
    So as the view steps, the history shortens by how fast their images part beside how wide the lobe
    blurs them: at a walk, to about 3 frames at roughness 0.2 and 8 at 0.45. Where a ray round the
    pixel lately hit what moves, it's 2.
  - A pixel the last frame didn't show, as after a cut, takes how far its reflection is from 5 rays
    round it, not from its own, which may wait for a later frame. Taken as at the surface, it had
    neighbors within 1.5 pixels alone, and the fourth frame after a cut was half as grainy again.
  - Changes in place are found by the light. A mean of the last 4 frames or so holds the long one,
    and this frame's holds each of its channels, within the spread the rays show. No clamp to
    neighbors' colors does, because it would darken a small bright light's reflection.
  - One ray adds at most half of what the frame's others and the last few frames found, times the
    frames held, past its share of them. So lamps don't sparkle on bumpy streets as the view moves.
    A lamp of 100 times white is 5 to 8% dim on a still floor, most of it by antialiasing.
  - Light is averaged linearly, and rounded up or down by noise as it's kept. Half floats rounded
    toward 0 each frame settled 2.5% too dark.
  - The lobes are right at any roughness, so they fade into the sky's light over the last tenth
    below `max_roughness`. Blurred mirrors fade over the last quarter.
  - What's rougher than `max_roughness` takes the probes' light and share of the sky over its lobe, for
    no rays. In Bistro that comes as near the paths from a roughness of 0.5 as from 0.65, so its rays end
    there. Sponza's and the render lab's end at 0.65. From 0.5, Sponza's atrium would stray 4% farther, the
    lab's night street 6%, and its metals, the rough ones of which show the ground under them, 16%.
  - `rough_reflections_match_paths_traced` holds floors and balls of roughness 0.045 to 0.5 to the
    paths, and `rough_reflections_follow_what_moves` a view and a block that move, the floor that the
    block uncovers, and a block that changes color.
  - Shading reads one texel in place of the blurs' levels, and takes no taps of the sky where the
    rays found it.
  - Bistro at 3024×1890 and a render scale of 0.75 takes 24 ms on an M5 Max, 6 of them reflections.
    With rays up to a roughness of 0.65 it takes 28, 9.6 of them reflections: the march through the
    view 1, the rays through the scene 4.1, and the mean over each lobe 3.8. It then traces 0.31 million
    rays through the scene a frame, where rays dealt by material alone were 0.66 million.
  - Lobes average at the drawn size. Four pixels sharing a quarter of the rays each saved 1 ms, and
    strayed a third more.
- Without TAA, each pixel traces its mirror's ray, and shading blurs what the rays found by
  roughness. Nothing would average a lobe's noise away, as with the sky's light. So a rough floor
  shows a blurred mirror: evenly wide, at the contact and at a glance.
- Ray-traced reflections send screen-space misses through the shared [traced scene](#reference-path-tracer).
  - Their rays reach any distance. `Reflections::distance` bounds the rays through the view alone.
  - They need nothing of the frame before. So the first frame after a cut, and each frame of a
    resize, traces all its rays through the scene, because the view has no colors yet to find.
  - What a ray finds is shaded before a ray toward the sun leaves it, and the sun's light waits for
    that ray. So a walk holds its ray and none of the point, as the paths' do.
  - A lobe's ray lights one thing, by one lamp and one probe, picked at random by how much each
    counts. The mean over a lobe holds hundreds of rays, and so all of them. In Bistro, the rays take
    4.1 ms so, not 5.5, and the lab's views stray no farther from the paths, still or as they walk.
    - It goes past what blends and past glass by chance, every other time where they're clear, and
      lights what it stops at. Lighting each pane it passes, one ray held up the others of its SIMD
      group. Stopping only as often as a pane holds light back, few rays stood for all of the sky it
      mirrors, and were dimmed as specks.
    - The lamp is picked by its light before its shadow, and its shadow alone is read. The sun's light
      adds to it.
    - The probe is one of a cascade's eight, picked as often as it weighs.
    - The rays' mean is as bright as if each lit all, but the resolve's isn't. Fewer rays find a lamp
      behind glass, each brighter, and the resolve dims more of them as specks. So Bistro's reflections
      are 4% dimmer, most of it in its lanterns and on what they light.
    - Rays of lobes under a roughness of 0.08, those of mirrors without TAA, and glass's light all they
      find by all of it, because few rays average there.
  - No cache keeps the light of places that rays hit, as id Tech 8's and SHaRC's do. Lighting the hits
    takes under 2.4 ms in Bistro and 0.7 in Sponza. A cache would save a part of that, settle after
    each cut, and leak where a ray is shorter than its cells.
  - Tried and dropped: on a Mac that traces by hardware, a ray through the scene for each one due, which
    took the last frame's color where the view showed its hit, in place of the march through the view's
    depth. The view shows 40% of the hits in Bistro. A quarter of the rays could take their color, as
    more hit beside an outline or a face's far side, where the march answers a sixth. It saved 0.2 to
    0.4 ms, and the light came no nearer the paths.
- A model surface too rough to show a reflection, or a dielectric whose specular is off, traces no
  ray. The pass that finds the normals marks it. Sponza at 3840×2160 goes from 15 ms a frame to 10.5
  on an M5 Max.
- A ray hits between the depth and the nearest back faces behind it.
  - So closed meshes' hidden sides reflect, in their fronts' colors.
  - Rays go on past what they pass behind.
  - Where no back face bounds the depth, as for open and double-sided meshes, a constant thickness
    stands in.
  - The back faces cost another depth-only draw of what the view kept, 0.5 ms of Bistro's frame at
    2268×1418 on an M5 Max. They save more where reflections are ray-traced: without them hits behind
    a front are trusted less, so more rays go to the scene, and the frame takes 1.5 ms longer.
  - A second depth layer, or rays traced in the world, would show what's behind the first.

### Reference path tracer

A path tracer over the scene the raster draws renders light as it travels, as Cycles does
([`trace.rs`](crates/gg-renderer/src/trace.rs)), sharing the traced scene structures (`TracedScene`
in [`traced.rs`](crates/gg-renderer/src/traced.rs)) with bounce light. The GPU tests hold it to
Cycles pixel by pixel, and tests and agents check the raster's light against it by numbers. It's not
a mode games ship with.

- Its rays find what they hit in a compute pass, one of three ways.
  - Through ray queries, on a device that has them. The TLAS is reached by address, like buffers
    are, so nothing is bound. That needs `shaderInt64`.
  - By a Mac's own hardware, on Apple GPU family 9 or newer (M3 on), where no driver has ray queries
    ([`metal.rs`](crates/gg-gpu/src/metal.rs)).
    - KosmicKrisp writes each shader anew in Metal's language and has Metal compile that. A shader
      marks each step of a ray with a volatile load or store of an address that is no memory's. The
      engine stands between the driver and Metal's compiler, by the Objective-C runtime, and writes
      each marked step as a step of Metal's `intersection_query`.
    - So every kernel traces where it did, in Vulkan's command buffers, and nothing crosses between
      two APIs in a frame. Handing reflections' first rays to Metal and back, with two waits on the
      CPU, took only 6 ms off Bistro's 83 at full scale.
    - Alone in a kernel on an M5 Max, Bistro's 1.6 million reflection rays take 1.5 ms, masks' tests
      included, where KosmicKrisp's walk takes 11.2. In frames at 3024×1890 and a scale of 0.75, it
      took a third off Bistro's traced reflections, half off its probes and a quarter off all of its
      GPU time. Much of what's left of the reflections is the light of what rays hit.
    - Metal builds what rays hit on a queue of its own. The GPU waits on a timeline for each build.
      Before presenting a window, the render thread waits for pending builds to signal that timeline,
      including builds from offscreen frames. New meshes also need a wait to size their compact copies.
    - A device tries it as it opens, on a shader of three marks. A driver that writes its shaders
      otherwise leaves rays to walks, with a warning (`gpu.metal`).
    - Skinned meshes are walked, as Metal could take a pose only between two of Vulkan's
      submissions. So a ray also walks the hierarchies of what a frame poses, if anything is posed.
  - Else by walking 4-wide hierarchies of boxes (`Node4`) in the shader, which
    [gg-bvh](crates/gg-bvh/src/lib.rs) builds on the CPU with SAH leaf early-out and height-safe
    collapse.
    - A mesh's hierarchy is over its triangles, with up to eight per leaf. The scene's is over
      parts of its instances' meshes: where instances' boxes overlap, as a building's meshes by
      material do, it opens an instance into subtrees of its mesh, so a ray enters only those near
      it.
    - The scene's hierarchy is built in the world turned to its largest instances' axes, where
      that makes boxes smaller. A box turned from its axes is loose around what it holds.
    - A walk is one loop over both 4-wide hierarchies, sorting hit children front-to-back and
      skipping stacked nodes past `reach` on pop. A GPU's threads run in step, so a loop of a mesh
      inside a loop of the scene cost every thread its neighbors' meshes: scattered rays took 5
      times as long as neighbors'. So a walk goes through three boxes at most before it tests
      the triangles it came to, and sorts by choices, not branches. Alone in a kernel, Bistro's
      reflection rays then took 22% less time, and Sponza's 12%.
    - Nodes of eight boxes took such a kernel a tenth to a third longer. Threads that took another
      ray as they finished one took as long on Bistro's reflections and a tenth longer on Sponza's,
      but a fifth less on probes' rays.
  - All find the same triangles, front faces and masks, and shadow rays pass the same glass and
    blends, so all show the same light. The GPU tests hold each to the same numbers and references: a
    Mac's hardware stands in for ray queries there.
- Builds with `dev`, and shipped apps that opt in with `App::bounce_light()`, open tracing
  (`Settings::bounce_light`) so bounce light can run. Shipped apps that don't opt in hold no
  tracing memory; asking for `path_traced` shows black and warns, and asking for bounce light warns
  `renderer.no_bounce_light`. Development runs of such an app warn `engine.untraced` where a scene
  asks for bounce light or ray-traced reflections, as they trace both.
  - A device with ray queries takes about 10 MiB more of the GPU's memory.
  - Without them, each model mesh keeps its positions and level 0's indices on the CPU until Metal
    takes them, or its hierarchy is built and uploaded.
  - Probe atlases (~58 MiB) allocate lazily only when a frame renders with bounce light active.
- Each model mesh's level 0 has a BLAS, which reads its packed vertices in place, as counts.
  Without ray queries, it has a structure of Metal's or a 4-wide hierarchy over the same triangles
  in the same counts.
  - Each instance's transform unpacks them.
  - Static and micromap BLASes compact asynchronously after a two-frame-delayed size query without
    restarting accumulation.
  - Skinned meshes trace as they're posed, through ray queries by building and refitting a
    `DynamicBlas` directly over `"skinned vertices"`.
  - Where rays walk, a skinned mesh's hierarchy is built once, over the mesh as bound, for all the
    characters that each draw a copy of the mesh. Each frame that traces moves a copy of its
    triangles and fits its boxes round them, from the deepest level up
    ([`pose.slang`](crates/gg-renderer/shaders/pose.slang)). The copy is in the same buffer as the
    skinned vertices, so every pass that reads those waits for it. A scene's hierarchy knows only
    the mesh's grid, which holds every pose, so a pose rebuilds nothing on the CPU.
  - During animation or instance moves, the TLAS and skinned dynamic BLASes refit in place and
    rebuild once motion settles (or after a refit cap) without restarting settled samples.
    Characters that keep moving take turns to rebuild, each every 17 frames, and a frame's builds of
    them may overlap on the GPU.
  - A walk meets a mesh's triangles from its ray's origin, or from far off, from where the ray
    passes nearest the mesh's middle, sheared by a precomputed permuted basis so the ray runs
    along an axis. A corner shears the same for every triangle that has it, so no ray passes
    between two triangles that share an edge.
  - Static scene instances cache across unchanged frames, so unchanged frames skip gathering and
    rebuilds. A frame that doesn't trace costs nothing.
- Tracing a view (`ViewRaster::None` or `ViewRaster::IdsOnly`) skips redundant raster passes
  (culling, shadows, bounce light, ambient occlusion, reflections, fog, shading and post effects),
  freeing their targets and measuring only tracing time for sample pacing. Skinning, sky
  prefiltering, and a minimal ID-only pass (when picks or entity outlines need IDs) still run.
- On devices with opacity micromaps, a mesh under a masked material gets a BLAS over one, baked on
  the GPU from its alpha (`opacity.slang`).
  - Each triangle is cut into 1,024 micro-triangles. One is marked opaque or transparent only
    where the alpha test's answer is certain, else left to the test. So rays skip most tests and
    find what testing finds.
  - It's baked the frame after paths are first traced through the mesh, and dropped as a mesh,
    material, texture or shader changes.
  - Bounce light and traced reflections bake none. A bake takes up to 76 ms of a frame in Bistro
    (RTX 4090), and by their count their rays would win back less than 1 ms.
  - Only ray queries have them, not walks. They change no image, only time.
- The paths are textbook: unidirectional, with next-event estimation, as pbrt-v4's
  `PathIntegrator` traces them. Nothing is clamped or blurred, and what's taken by chance, a light,
  a lobe or a path's going on, is weighed by 1 over its chance. So the mean of the paths is the
  light, and their only error is noise.
  - At each point, next-event estimation proposes up to four unshadowed candidates — one delta
    light and one light of a size, each picked in one pass by luminance, one emitter picked by a
    light tree, and one sky direction — chooses one by streaming weighted reservoir sampling, and
    traces at most one shadow ray per bounce. That ray is traced last, once the next way is drawn,
    so its walk holds the path and none of the point's lobes.
  - Nor does a walk hold the scene, the path's light, a light of a size the path is on its way to, or
    more of the frame than its exposure. Each is read where it's used, and light goes into the
    pixel's sums as it's found. What's held across a walk, KosmicKrisp can lose
    ([DEFECTS.md](docs/DEFECTS.md)).
  - A frame with a clearcoat, with a light of a size, with both, or with a sheen or something
    translucent traces by a pipeline of its own, made as a frame first needs it. So a frame without
    them holds and pays nothing for them.
  - The emitter light tree (shared with bounce light via `TracedScene`) builds and refits on the
    GPU in 10 multi-workgroup compute stages using at most 16 KiB of workgroup shared memory per
    pass, with a deterministic 30-bit radix sort and Karras wavefront reduction.
  - Emitters and the sky are found both ways, by next-event estimation and by bouncing into them,
    weighed by the power heuristic.
  - Emission lights what it faces, and an unlit material's color is its emission. The raster's
    reflections show it. Past that, the raster lights by it only through bounce light: its probes, as
    coarsely as they stand, and the light gathered at close range, where that's on. So the two differ
    near emitters, and by all that emitters light in a view without bounce light.
- A light of a size shines as Cycles' does. `Light::radius` makes a point or a spot a sphere, and
  `Light::angle` makes a directional light a disk of the sky. The sized box holds them to Cycles.
  - A sphere gives off its intensity over its disk's area, π r², and a disk of half-angle a its
    light over π sin² a. So each lights what faces it as it would without a size.
  - A sphere is no surface. Rays pass on through it, lit, and shadow rays stop at it, so a lamp's
    own bulb doesn't shut it in. Bounce light's probes stop theirs there too. Traced reflections
    trace shadows only from the sun, whose rays go on to the sky.
  - Next-event estimation draws a way uniform over the cone a light spans, and bounces find it too,
    weighed by the power heuristic. Once a bounce's walk says how far its way goes, it scans the
    lights for those it met before there, a test of a sphere each, as next-event estimation scans
    them to weigh each by its BRDF.
  - The camera's own rays don't see one, as Cycles' don't by default: they see the bulb. Nor do they
    past blends and smooth glass that leaves their way straight, so a window put before a lamp
    doesn't show its sphere. Cycles' rays see one past the first pane. Reflections and refractions
    show it.
  - It shines outward alone, as pbrt-v4's sphere does, so nothing inside is lit by it. Cycles' lights
    the inside too, and a white bulb there gives back nearly half as much light again, which only
    bounces find, as fireflies.
  - A switch only the GPU tests set takes both as Cycles does.
  - A spot's cone dims it by the way its light goes. glTF's cone fades as the square of how far a
    cosine is into it, over a thousandth of the cosine at least, where Cycles' fades by a
    smoothstep. The box holds a hard edge, which both have.
  - glTF's range dims a light by how far its middle is from what it lights. Cycles has none, so a
    test holds it to the light of a point of the same range.
- An image sky lights as Cycles' world lights by an Environment Texture: its image read along each
  way, sun and all, filtered bilinearly. Its sun lights from the image and not as a light, so it
  shows in mirrors, its shadows have penumbrae, and bounces find it. The open sky's scene holds it
  to Cycles.
  - Ways are drawn toward it by a distribution over its texels, halved until 1,024 across: each
    weighed by its light over it times its solid angle, then a point uniform across it. The
    distribution lies over the image unturned, and turning the sky turns the ways drawn.
  - Its chances are counts of 2^32ths, drawn by a 32-bit word, so each cell's chance is exactly the
    density weighed against bounces. Float sums of half a million cells round dim cells' chances by
    a few percent.
  - Ways are mapped into the image by arccosines and arctangents of their own, within 1e-6: a GPU's
    may stray by 4096 ULP. KosmicKrisp's stepped an image's horizon by a fortieth of a texel.
  - The atmosphere's sky is still its cube, which leaves out the sun's disk, and its sun a light.
- A metal shades as Blender's glTF importer makes it Cycles' Principled BSDF: GGX of Schlick's
  Fresnel of its color. Its light scattered more than once comes back as Cycles' Multiscatter GGX
  adds it, the Principled BSDF's default. A factor from Cycles' own tables of GGX's albedo scales
  its GGX, so a white metal loses none (`ggx_albedo.slang`).
- A dielectric is a coat over a Lambertian base, and the light that bounces between them is summed
  (`dielectric.slang`). The raster shades it alike.
  - The coat is the Principled BSDF's specular, as Blender's glTF importer makes it: the material's
    IOR (KHR_materials_ior), its Specular IOR Level half the specular factor, and its Specular Tint
    the specular color (KHR_materials_specular). Its GGX takes the dielectric's own Fresnel, scaled
    by Multiscatter GGX. The black plastic box holds it to Cycles, and the coated box an IOR of 1.8.
  - An IOR past the coat's tables, 2.7, reflects as 2.7. Diamond's is 2.42.
  - The base gives off the same light each way, so the series sums in closed form: b (1 − A(wi))
    (1 − A(wo)) / (π (1 − Ā)), A the coat's albedo and Ā its mean. b, glTF's base color, is the
    albedo seen through the coat.
  - The closed form is reciprocal, and of white it reflects all of a white sky seen from any way.
    The coat itself is reciprocal within 0.25%, as Multiscatter GGX scales GGX by the view.
  - It's exact where the coat is reciprocal and loses nothing. Heitz et al.'s random walk on the
    coat's microsurface, simulated in f64 over a Lambertian base, holds it there (`tests/coat.rs`).
  - Cycles' Principled BSDF scales the diffuse by 1 less its estimate of the specular's albedo
    toward the view alone, so it's not reciprocal. Of white, lit at a cosine of 0.05, it reflects
    up to 36% more than it's lit by at roughness 0.25, and lit head-on 4.4% less.
- A clearcoat (KHR_materials_clearcoat) is Cycles' Principled BSDF's Coat over the whole material,
  metal or dielectric: GGX of IOR 1.5 about a normal of its own
  ([`clearcoat.slang`](crates/gg-renderer/shaders/clearcoat.slang)). The raster layers it alike,
  except over glass, which it draws bare.
  - Its factor is the share of the surface it covers, so a point mixes the material bare and coated.
    The base color is the albedo seen through the clearcoat, as glTF and Cycles take it.
  - A coated white metal reflects all of a white sky seen from any way, within 0.3%. Of a lobe below,
    the clearcoat lets through p(v) p(l) / (H(v) H(l)): p is what it passes at a way's cosine, and H
    is solved for that by Sinkhorn's scaling, from tables
    ([`ggx_layers.rs`](crates/gg-renderer/src/ggx_layers.rs)). A dielectric's base takes the coat's
    closed form, over both coats.
  - Where the layers share a normal, they reflect the same light either way, within 0.25%.
  - Where a normal map turns one from the other, only p(v) takes the clearcoat's normal. So the
    layers still show no more than a white sky's light seen from any way, and a metal all of it
    within 0.5% from a cosine of 0.1 up. They aren't reciprocal then, as no normal-mapped surface is.
  - A coated white dielectric loses up to 1.8% of a white sky, because its Fresnel leans its lobe
    toward grazing, and more where the normals part ([DEFECTS.md](docs/DEFECTS.md)). Tests in f64
    hold all of these.
  - Cycles scales what's below by 1 less its estimate of the clearcoat's albedo toward the view
    alone, so its light seen the other way differs by up to half. The coated box's test holds the
    clearcoat, its sampling and all else to Cycles by layering as Cycles does, through a switch only
    the GPU tests set. White cubes and normal-mapped squares that vanish in a uniform sky hold the
    rest.
  - It dims light given off below it by its albedo toward the view, for bounces and next-event
    estimation alike. Of glass below, it keeps that share too, from either side, as Cycles does. A
    coated panel's light and a coated pane's hold both to their integrals.
- A sheen (KHR_materials_sheen) is Cycles' Principled BSDF's Sheen over all of the material, its
  clearcoat too: cloth's, as Blender's glTF importer makes it
  ([`cloth.slang`](crates/gg-renderer/shaders/cloth.slang)). The raster layers it alike, except over
  glass, which it draws bare.
  - It's the light that fibers standing off a surface scatter, fitted by linearly transformed cosines
    (Zeltner, Burley and Chiang, 2022), from Cycles' own table. Bounces draw ways by the same cosine.
  - The fit isn't quite reciprocal. Over every pair of ways, 4.5% of a white sheen's light differs from
    the way back's at roughness 1, 13% at 0.42 and 54% at 0.1. Paths keep it, as Cycles does.
  - What it passes at a cosine to its normal is p: 1 less its albedo there by its color's strongest
    channel, so it doesn't tint what's below. Of a dielectric's base, it lets through p(v) p(l) over
    their mean, solved from a table ([`cloth.rs`](crates/gg-renderer/src/cloth.rs)), so white linen
    shows all of a white sky.
  - Of GGX, and of what a clearcoat covers, it lets through the lesser of p(v) and p(l),
    KHR_materials_sheen's own scaling. White velvet loses up to 1.6% of a white sky, and a white metal
    under a white sheen up to 16% ([DEFECTS.md](docs/DEFECTS.md)).
  - So what's below reflects alike either way, and the layers never add light. Cycles scales it by p(v)
    alone. The cloth box's test takes that by the switch that layers clearcoats as Cycles does, and
    holds the sheen's own light, its sampling and all else to Cycles.
  - It dims light given off below it, and glass below, as a clearcoat does.
- The diffuse light a leaf or a curtain lets through (KHR_materials_diffuse_transmission) is Cycles'
  Translucent BSDF: Lambertian about the normal turned over, in a color of its own.
  - It takes its share of what the base diffuses, below the same coats. The far side's coat passes
    light in as the near side's does, so it's the same either way, and a white curtain shows all of a
    white sky.
  - Cycles scales it by what the coats pass toward the view alone, which the cloth box's test takes
    by its switch. A linen curtain and a lacquered lantern there hold it to Cycles, lit from both
    sides.
- A specular-glossiness material keeps glTF's BRDF: Lambertian diffuse less Fresnel at v·h, and
  GGX of Schlick's Fresnel ([DEFECTS.md](docs/DEFECTS.md)).
- Paths read a material's maps at their full size, as Cycles reads images without its texture
  cache, so a pixel's paths average the texels its filter covers. A normal map turns the normal in
  MikkTSpace's frame as its bakers and Cycles take it: the interpolated tangent as it is, along U,
  shorter than a unit between unlike corners and not square to the normal, and the bitangent up
  the texture. The raster takes the same frame.
  - A normal map can turn the normal away from the view. GGX then reflects nothing, in paths and in
    the raster, a clearcoat's and glass's too, as in Cycles without its bump map correction.
  - A smooth mesh's interpolated normal faces away at its outline, where paths reflect nothing
    either. The raster, bounce light's probes and traced reflections first pull it toward the
    triangle's, until it and what it mirrors face the view (shading.slang's `adapt_normal`), so
    outlines show no black rims ([DEFECTS.md](docs/DEFECTS.md)).
  - Where it turns the normal past the interpolated normal's horizon, ways below that horizon light
    nothing, except a specular bounce's, as Cycles' `bump_shadowing_term` has it. In the raster, a
    model's lights and sky light nothing from there either. A sprite's quad only stands for a solid
    seen from the front, so its normal maps take light from behind it.
    - The raster's diffuse takes the sky's irradiance toward the normal, less the light of the lune
      that normal's cosine reaches behind the horizon (shading.slang's `hidden_sky`). The lune's
      part above the world's horizon is a spherical triangle, whose cosine-weighted area is
      Lambert's formula's. The ground below is taken as even, and the sky above as its light round
      the lune's middle. So it's exact under a sky even above and below the world's horizon, and on
      floors over an even ground. Elsewhere it's near ([DEFECTS.md](docs/DEFECTS.md)).
    - Under TAA, the reflections' taps below the horizon take no light (`sky_tap`).
    - Without TAA, the split sum weighs its lookup by GGX's lobe's shares above that horizon too
      (`split_sum_light`), so the bumps reflect nothing from below it.
- Paths shade a smooth mesh by its interpolated normals, as Cycles does.
  - Next-event estimation takes a light below a triangle's horizon if it's above the interpolated
    normal's, and the shadow ray decides. Bounces below the triangle's horizon end, as Cycles'
    samples do.
  - Where only one way can find a light, it takes all the weight: next-event estimation below a
    triangle's horizon, and a specular bounce below the interpolated normal, where next-event
    estimation takes none. Cycles weighs both against the other way's density all the same, and
    loses that way's share: 1% of its ceiling light at a normal-mapped sphere's terminator, where
    a point light close by made its tree of lights rarely pick the ceiling's.
  - Near a terminator, a shadow ray starts lifted off its facet toward the smooth surface the
    corners' normals stand for: Hanika's offset, as Cycles' Geometry Offset of 0.1, its default,
    lifts it. So a coarse smooth mesh's terminator doesn't step from facet to facet. A flat face,
    whose corners' normals are alike, lifts none and takes its own normal, as Cycles takes it.
  - The GPU filters sRGB texels as linear light. Cycles filters them as stored, then decodes them,
    which darkens a blend of two colors. So the textured box samples the nearest texel, where the
    two agree.
- A path bounces at most as many times as the view mode says, counted as Cycles' Max Bounces
  counts them: 16 by default. From the second bounce, Russian roulette ends dim paths sooner, as
  pbrt-v4's does: a path goes on with the chance of its throughput's largest part, below 1.
- The GPU tests hold the paths to Cycles in the Cornell box, at 1 and at 8 bounces: every pixel's
  mean within its standard errors and Cycles'
  (`paths_traced_through_the_cornell_box_match_cycles`). The box is lit by its ceiling's emitter,
  then by point lights and the sun, a hundredfold apart, then by lamps, a spot and a sun with sizes,
  one lamp round an opaque bulb, then by its emitter and the sun with blocks of rough silver and
  gold, then with blocks of glossy and rough black plastic, then with blocks of car paint and of
  lacquer and a sphere of IOR 1.8, then with that paint and lacquer under lights of a size, then with
  blocks of velvet and cotton and a sphere of dusty car paint. Then its surfaces are textured: a floor
  of tiles, normal maps on a Lambertian wall and a copper face, a block's metallic and roughness from
  maps, and a patterned emitter. Then its blocks are coarse
  smooth spheres of chalk, of a normal map's knobs and of brass, lit by its emitter and the sun,
  their terminators toward the camera. Then its blocks are solids of smooth glass: a block that
  absorbs toward cyan, and clear and amber spheres. Then that glass is rough. Then thin walls of
  glass stand in it: a tinted pane, a frosted one and a floating bubble.
  - A headless Blender renders the references from the same scene file
    ([`cycles_reference.py`](tools/blender/cycles_reference.py)). It sets Cycles to a plain path
    tracer: no clamping, glossy filter, light threshold, adaptive sampling, denoising, texture
    cache or bump map correction, and a box filter a pixel wide.
  - The showcase shows each box as a view of one scene, for the editor's Render to trace
    ([its doc](games/showcase/src/main.rs)). Its tests write each box's model from the same file.
  - Each pixel is held to Cycles within 6 of their standard errors, each 8-pixel square within 5,
    and the image within 4: at 1,024 paths a pixel, a bias of 0.25% of the light fails.
  - A pixel's error is the larger of its own and its neighbors' mean. A pixel whose paths missed
    the rare bright ones, as roulette makes, reads dark and claims little noise.
  - Other tests hold paths to their BSDF integrated in f64.
- Glass is Cycles' Principled BSDF's: it takes (1 − metallic) times the transmission of the
  dielectric, and the coat and base the rest.
  - Each of its lobes is GGX, scaled for the light it scatters more than once as Multiscatter GGX
    scales it. Smooth, a lobe is a delta, as Cycles takes roughness 0.
  - Each reflection and refraction is a bounce, as Cycles counts them.
- Glass without a volume is a thin wall, as KHR_materials_transmission has it, taken as the
  Principled BSDF takes Thin Wall: OpenPBR's thin-walled dielectric.
  - Its two faces return light between them, summed, and light crossing it takes its base color to
    the power of 1 over its cosine inside. Head-on, a clear pane lets through 92.3% and reflects
    7.7%, where glTF's single face would let through 96%.
  - It reflects by GGX of Fresnel 1, and lets light through by GGX of the view mirrored through
    it, roughened as Kulla and Conty roughen two refractions.
  - Past the camera's ray, a smooth wall passes light as Cycles' transparent closure does. Shadow
    rays pass a smooth wall times what it lets through, so sunlight reaches rooms behind windows,
    and none of a rough one, as Cycles' pass only what's transparent.
  - Blender's glTF importer never sets Thin Wall: it makes every glass a solid, so its import of a
    pane refracts. The references set it.
- A solid's glass, in a volume of KHR_materials_volume's, is Cycles' GGX glass of the material's
  IOR (KHR_materials_ior).
  - Off each normal of its microsurface, the dielectric's Fresnel reflects, white, and the rest
    refracts by Walter et al.'s BTDF, tinted by the base color's square root each way. Cycles'
    tables of GGX glass's albedo scale it ([`ggx_glass.rs`](crates/gg-renderer/src/ggx_glass.rs)).
  - A microsurface's normal that faces away from either way scatters nothing, as pbrt-v4 and
    Mitsuba take it, so a white cube of rough glass vanishes in a uniform sky. Cycles' evaluation
    doesn't check (a TODO in its source): it takes light that rough glass can't bend toward the
    view, and shows that cube 5% too bright at roughness 0.5. The box's test holds the rest of
    rough glass to Cycles by tracing it as Cycles evaluates it, through a switch only the GPU
    tests set.
  - Inside, light falls by Beer and Lambert's law, by the volume's attenuation. A path tracks up to
    four nested solids in a register-only volume stack (`VolumeStack`), computing relative IOR
    across interfaces and restoring the enclosing medium on exit. Matched-index (`ior == 1`) solid
    boundaries pass straight through without singular half-vectors.
  - Shadow rays pass none of it, as Cycles' pass nothing that refracts.
  - Rays find its back faces whatever its sides, because paths leave it through them.
- Next-event estimation takes light through rough glass (`l.z < 0`), by shadow rays from its far
  side, and picks emitters on both sides of it. Light comes through smooth glass by bounces alone,
  so none of a light that's a delta does.
- A blended surface covers its alpha's share. Paths pass it by that chance, and shadow rays times
  the rest. Passing a blend or a smooth wall isn't a bounce, as Cycles' transparent bounces
  aren't.
- Shadow rays meet each triangle once, as what they pass multiplies.
  - A ray query's BLAS is built for that while an instance of its mesh lets light through, and
    gg-bvh holds each triangle in one leaf.
  - An exact copy of an instance is traced once, because shadow rays would pass both.
- Light accumulates over frames until the samples asked for, or without a cap while the view stays
  still (`samples: None`, as the viewport uses it; captures wait for at least 1,024 paths a pixel,
  or as many as they ask).
  Each pixel sums paths in 4,096-path blocks folded into a total slot so long runs keep `f32`
  precision. Accumulation starts over when anything it reads changes.
  - A frame takes the paths that come nearest 33 ms on the GPU, by the time of the last frame
    measured: one at least, and 4 at most as tracing starts over. So cheap paths aren't held to
    the frame rate, and dear ones don't hold the frames up.
  - The image is the same however frames share the paths.
- It sees models, skinned meshes as they're posed, and height fog, without an atmosphere's haze or
  games' own shaders.
- Height fog scatters paths on their way. The foggy box holds it to Cycles within 0.3%, and an integral
  holds how it thins with height.
  - Where a path scatters is drawn by the light that the fog takes out, in closed form, because the
    density is exponential in height. Its next way is drawn by the phase function. Lights are found
    from the air as from a surface, dimmed by the fog between.
  - Light scatters as often as paths bounce, where the raster's fog scatters it once. So dense pale fog
    is brighter by paths.
  - `Fog::start` and `Fog::opacity` are of the look, so only the camera's own way takes them.
  - A frame with fog traces by a kernel of its own. So the others hold none of its code, and their
    light is the same to the bit.
- The render lab, `gg render-lab`, scores the raster against it in views of real scenes
  ([`lab.rs`](tools/gg/src/lab.rs)), which the GPU tests' small scenes don't stand for.
  - A game keeps a lab by a `render_lab.scores` beside its manifest: the lab's scenes, and each
    view's scores, which `--check` holds a change to. The showcase keeps the engine's.
  - Captures to a `.pfm` give it both renderers' light unrounded, in the same units, before what
    a camera adds. Scores are of linear light in blocks of 8 by 8 pixels, so a pixel's noise and
    edges don't count as light. FLIP scores the two as a person sees them, at the exposure a view
    adapts to.
  - Only blocks that show a surface count, because both renderers take the sky from one image. The
    lab's number is a mean of errors, not a median, which would land on what's easy to get right.
  - Smooth surfaces, textured ones and edges, told apart by the view's normals and base colors, have
    scores of their own: how unevenly the light is off, and what changes over the next frames as the
    view stands still. Those frames come after the capture the other scores read. A view without a
    kind of surface has no score of it, which isn't a perfect one.
  - A view's light is scored 480 frames after a cut to it, not once the engine says that it has
    settled, so a change to what the engine says moves no score but its own. How long light takes to
    settle, and how far it still drifts as it first shows, are scores too.
  - `render_lab.played`, beside the scores, says which views are played, and how: they walk or turn at
    a player's render scale, or something they don't see keeps moving. A moving view is held to its
    own picture from the same place, held still, not to the paths, so its scores are what moving costs.
  - `--time` holds frames' time to another build's by turns, at a player's size. No file holds a time,
    because one machine's drifts by a tenth as it warms, more than most changes cost.
  - On a Mac, views draw one at a time, in turn with other processes' GPU tests (`gg_core::gpu_turn`),
    because its GPU has gone down under several processes at once.
  - Traced light is kept with its pilot, its first 4 paths a pixel, which each run traces again. A
    pixel's paths are seeded by their numbers, so a pilot that comes out as it was says that the rest
    would too. So a change to a comment, to the raster or to how frames share paths keeps a reference,
    and one to how models are read, or to anything else paths meet, has it traced anew.
  - The raster and the paths read one importer's materials and shade by one `brdf`, so a fault there
    shows in no score of one against the other. For that, the traced light of the lab's rooms is held
    to stills that Cycles renders from the same files, read apart from the engine
    ([`cycles_view.py`](tools/blender/cycles_view.py)).
  - Each view is drawn in a run of its own, at the same tick, so runs of one build agree. In one
    run, a view's bounce light settles within a few percent of that, by what was drawn before.

### Antialiasing and post-processing

- Order: antialiasing, the copy for reflections, the meter, depth of field, motion blur, bloom,
  lens, upscaling, color grading and tonemap with the canvas over it.
  - Depth of field and motion blur come before bloom, like Unreal orders them.
  - Color grading runs in the tonemapping from an uploaded buffer after sharpening and late bloom.
    Where no lens, blur or upscale reads the view after the bloom, the tonemapping also blends the
    bloom in as it reads the view, skipping bloom's last pass and TAA's second resolve write.
- Depth of field is a thin lens, or a tilt-shift's band of rows.
  - Reduced texels scale with view height (2 px up to 1,200 rows, 3 up to 1,800, 4 up to 2,400) so
    the largest circle spans at most 12 texels and 4K gather work matches 1080p.
  - Past the five rings' reach, a bilateral prefilter averages the center texel with 8 bilinear taps
    of the same field; the gather samples bilinearly with conservative `GatherAlpha` silhouette
    circles so bokeh discs fill evenly without halos.
  - Under TAA, a full-size temporal CoC resolve steadies focused edges across Halton offsets while
    refusing to average opposite-sign near-over-far silhouettes through zero.
  - A tilt-shift's circle grows with a row's distance past the band, whatever the depth. So a
    perspective or orthographic view looks a miniature, as HD-2D's dioramas do.
  - Its circles are all far-field. So what's blurrier never spreads over what's sharper.
  - All the effects come before the canvas. So a game's UI is not antialiased, blurred, bloomed,
    graded, seen through the lens or tonemapped.
- TAA resolves before tonemapping, and the canvas draws after the resolve. So UI stays sharp and out
  of the history.
  - Particles draw before the resolve, so they sort by z among what blends.
  - What blends, particles, sprites, text and circles among it, marks the pixels it covers. The
    resolve takes up to half of each frame there, because the history follows what's opaque
    behind. So a moving or animating sprite leaves no trail, and shimmers a little.
  - The IDs are jittered too, so a pick at an edge can move a pixel.
- [`PixelArt`](crates/gg-engine/src/camera.rs) on a 2D camera shows each texel a whole number of
  pixels, from a camera on the pixel grid, without antialiasing. A Retina screen draws them all.
- The exposure adapts on the CPU, from a meter read back two frames later, by the simulation's time.
  - So the same frames show the same exposure, and a paused game's exposure holds.
  - A snapshot keeps the game's view's adapted exposure. A run restored from it adapts anew from
    there, so `gg run`'s restarts don't flash.
  - A tool's viewport adapts separately. So looking around a dark room changes neither the game's
    view nor its captures.
  - The meter leaves out what isn't lit, and takes emission as the light it is.
  - After a cut it takes each metering at once until bounced light settles, at most 64 frames.
    Then it moves at its speeds.
- The view mode shows a part of shading, or a graph image by its debug name, in place of the view's
  light ([`view_mode.rs`](crates/gg-renderer/src/view_mode.rs)). The tool API's viewport, captures
  and the editor's toolbar ask for it.

### Shaders and assets

- Shaders are Slang, compiled by slangc as a layer adds them. So a bad shader fails there.
  - All compile unoptimized. Drivers optimize anyway.
  - slangc's optimizer reads a struct through an address one field at a time, which AMD's driver
    miscompiles.
- Shaders pull vertices through addresses, and Slang lays out a pointer's target like `#[repr(C)]`
  does.
  - Vulkan checks none of this. So the engine checks slangc's SPIR-V against `Shaders::add`'s
    contract (`renderer.shader_mismatch`).
  - Vertices and parameters derive `ShaderData`, which lists their fields for the check. Fields in
    another order, or floats on one side alone, warn (`renderer.shader_fields`) and still draw.
    They don't refuse the shader, because a game may mean to read a type's bits as another's.
  - The check reads SPIR-V because Slang's reflection names what a pointer points at but none of its
    fields.
  - The frame's data only grows at its end. So games' shaders that read a prefix keep to the
    contract.
- Games' shaders index the bindless set only within it. A draw's parameters can come from another
  run, and Vulkan leaves a read past the set undefined.
  - The engine patches each index in a game's SPIR-V. For 2D images, it resolves monotonic texture
    handles through set 0 binding 3 (`texture_slots`), falling back to slot 0 (`WHITE`) out of
    bounds; other arrays clamp past their end to slot 0 (`WHITE` or `LinearClamp`).
  - Why not robustness features: none bounds an index into an array of descriptors.
  - The engine's own shaders stay as built. It checks what a world's draws name for them
    (`renderer.bad_draw`).
- glTF is read over serde_json, not the `gltf` crate, whose public calls panic on some malformed
  files.
- A model's lamps take the radius of their bulbs as the model is read, from its triangles alone
  ([`lamps.rs`](crates/gg-engine/src/gltf/lamps.rs)). glTF's lights are points, and in Bistro 72 of
  96 sit inside a closed bulb, which shuts them in. A cooked model holds the radii.
- Meshes and textures stream within 16 MiB for each sixtieth of a second since the last frame, at most
  64 MiB, so no frame waits for copies and a scene of slow frames loads as fast as another.
  - Under a black picture (`Context::darken`), a frame takes 128 MiB, because nobody sees how long it
    takes. It traces no reflections until all is there and bounce light has settled.
  - The view's sky goes first. An image sky with a sun lights in place of the scene's directional
    lights, and Bistro's own is 75 times as bright as its sky's.
  - They stream through a transfer queue where there is one.
  - A transfer queue of granularity (0, 0, 0) copies only whole images, not streamed rows. Uploads
    then use free host image copies or the graphics queue instead of taking the compute queue's
    family.
  - A texture shows a stand-in until it arrives.
  - A bindless set per frame in flight lets a slot change without waiting.
  - Past the driver's memory budget an asset waits. The oldest waiting asset still goes ahead
    alone, so a game comes up on a GPU others have filled.
- Hot reload ([`hot_reload.rs`](crates/gg-engine/src/hot_reload.rs)) swaps an asset under its
  handle.
  - The asset draws as it was until the new bytes stream.
  - A change that fails warns.
  - A baked sheet's description reloads with its colors or alone. One that disagrees with the colors
    waits for them, so no frame cuts one bake's cells out of another's pixels.
- A rendering error ends the renderer, because a failed frame can leave copies half done.
  - A reloaded shader whose pipeline can't be made only warns.
  - A frame skipped for want of GPU memory began nothing, so it's no error until [the limit on
    skipped frames](#the-graph-and-the-gpu).

### State outside the world

What only drawing needs never enters the world. No hash, scene or recording holds it, and a snapshot
holds only the game's view's adapted exposure, beside its world. So lockstep peers and replays agree
no matter what each draws or chooses.

- **Between ticks.** Frames draw the world between ticks, from a copy of where entities were as the
  latest tick started ([`interpolation.rs`](crates/gg-world/src/interpolation.rs)).
  - A child blends its own and its ancestors' transforms, then composes them, so it keeps to its
    orbit.
  - The order is the tick's, so drawing never sorts again.
  - Drawing runs up to a tick behind the simulation, on top of the render thread's frame.
  - What jumps draws where it lands and writes no motion (`World::teleport`, or
    `World::reset_interpolation` beside a move of the game's own).
  - Headless frames, a tick each, draw each tick as it ends.
- **Viewpoints.** The viewpoint moves every frame, while the world changes only at ticks.
  - The viewpoint is the primary camera between ticks, or a layer's `Context::set_viewpoint`.
  - A first-person view turns with the mouse at each frame. A frame draws it turned by the motion no
    tick has taken yet (`camera::led`), so it's neither late nor uneven. A rig that a tick places from
    a look, such as an orbit's, shows the motion of whole ticks, a tick late.
  - Camera rigs are components ([camera_rig.rs](crates/gg-sim/src/camera_rig.rs)).
    `CameraFollow` moves its camera at ticks, so it interpolates with its target, and jumps when its
    target does. `CameraShake`
    steps its trauma at ticks and moves only the drawn view, by noise of the world's time.
    `step_cameras` steps both in a layer's tick. A world holding rigs that no layer steps warns
    `camera.unstepped`, once.
  - A frame cuts when the viewpoint's source or projection kind changes, or a game calls
    `Context::cut_camera`. A cut frame keeps nothing of the view before: TAA, ambient occlusion,
    the fog's volume and motion blur start over. Bounce light's probes are the world's, and go on where
    they still light what the view shows.
  - A camera that jumps in a tick, or is carried by what does, is taken to look as far as before. So its
    probes move along at once.
  - A tool's viewport cuts with every move of its viewpoint, so TAA, ambient occlusion and the
    fog's volume keep their histories there. Their reprojections follow a move.
- **Particles.** The world holds emitters, which its hash reads. Particles belong to the frames.
  - Each particle is a birth record. Its age gives its motion and look in closed form.
  - Its randomness is a hash of its emitter's ID and its number.
  - So particles draw alike at any frame rate and stop while paused.
  - A rollback that runs a tick again bursts once.
  - An emitter's particles outlive it. Frames draw them, with no births, until the last dies.
  - `DespawnWhenDone` ends a one-shot effect's entity at a tick, so peers agree.
- **A player's choices.** `Context::set_antialiasing` overrides the environment for only the run.
  - The environment is the world's, so a choice written into it would part lockstep peers.

## Audio

Sounds and music are kira's, mixed on cpal's audio thread. The simulation's state never reaches that
thread: what plays follows from the world, and never feeds it.

- **The output is the engine's own, between the two** (`audio/output.rs`). A thread opens the
  default device and keeps one playing.
  - kira's backend goes silent for good once the only device goes.
  - While there's no device the mix goes on unheard. So sounds end and music keeps its place, and
    nothing bursts out as a device comes back.
- **Ticks queue sounds, music and volumes in the world** (`World::play_sound`, `play_music`,
  `set_volume`). The engine plays and empties the queue once each tick has run.
  - So no snapshot, hash, recording or scene holds a sound.
  - Each lockstep peer plays what its own ticks queue. A tick run again by rollback plays no sound
    twice. A predicted tick's music and volumes wait until it settles.
  - Scripts queue sounds and music by the name a layer added them as. The engine finds them by name
    as it plays, so a name with nothing never fails a tick.
  - Each play may have its own volume and pitch (`SoundOptions`), so a sound heard often varies.
  - Sounds play at the world's time scale, pitch included, so slow motion slows them. Music plays
    at its own rate, because a score that slowed at each hit-stop would drag.
  - The interface's sounds play outside the world's time scale and its hold
    (`Context::play_interface_sound`). UIs play theirs so, as their styles say.
- **What goes on and on is a component** (`SoundLoop`), such as a fire or an engine. Each frame
  starts, moves and ends the loops by what the world holds.
  - So a scene, a restore, a joined session or a tick run again leaves the right ones playing.
  - The loudest 32 play, each from a place of its own in the sound.
  - A sound file that `loops` blends its end over its start, because noise never meets itself.
- **What plays mixes through four buses:** music, the world's sounds, the interface's, and a main
  bus over them. A bus is heard at the game's volume and the player's, each with its own fade.
  - Layers and ticks set the game's, such as a menu that ducks the music. It's an amplitude.
  - The player's is as loud as its slider looks: half the way is 10 dB down, about half as loud.
  - A limiter of the engine's own comes last. It hears 2 ms ahead, so it turns many sounds at once
    down before they clip, and leaves what's under -1 dB as it is.
  - A held world pauses only its sounds, over 80 ms, so a menu's music and clicks go on.
  - Behind a pause, all but the interface is muffled, by a low-pass of the engine's own. kira's
    filter mixes by power, so it would sum up to 3 dB too loud halfway.
  - A player who hears with one ear has the main bus in mono.
  - An interlude, such as a menu's music, plays in place of the game's. What the game asks for
    meanwhile is noted, and plays once it ends.
- **Sounds decode whole as they load; music streams.**
  - Music is held in memory as compressed as its file is. So a long piece takes little memory, and
    a play never reads the disk.
  - One music plays at a time. A tick's last ask, or a layer's, replaces it.
- **Sound files (`.sound`) render whole as they load, like a decoded sound.**
  - A sound file describes tones, noise and recordings as text, so an agent writes and edits it.
    [synth.rs](crates/gg-engine/src/audio/synth.rs) holds the format.
  - Rendered at load, it plays like any sound, so an agent's loop of target, file and distance
    works. Live synthesis is PLAN's Deferred.
  - It renders the same on every machine, through the engine's seeded `Rng` and libm.
  - Its ranges give variants: each take draws them anew, and plays go round the takes.
- **The decoder is the engine's, over symphonia.**
  - kira's decoder would hold everything a crafted file decodes to.
  - kira's decoder also leaves the codec as it was across a loop's seek.
- **A sound at a point or on an entity is panned and faded as the game's view hears it.**
  - In a view without perspective, by where the sound shows.
  - From a camera with perspective, by the sound's direction and distance.
  - The engine does this for each play itself, as [audio.rs](crates/gg-engine/src/audio.rs) says,
    rather than through kira's spatial tracks.
- **Rumble is shaped like sound.** Ticks queue it for a player (`World::rumble`), and layers start
  it (`Context::rumble`). No hash, recording or snapshot holds it, and a tick run again starts none
  twice.
  - Only its player's run feels it, on the pad last used. Each motor runs at the strongest rumble.
  - It stops for good as the world holds, the run pauses, focus goes or the pad disconnects.
  - A motor is told to run for a second at most, so a hung game leaves none running.
- **Sounds are seen as spectrograms** in development builds, because agents can't hear.
  - The tool API's `spectrogram` decodes a file as a sound loads and draws it on the PNG thread, so
    frames go on. The editor's Assets panel draws one on a thread of its own.
  - The editor zooms one in time and frequency and draws what's shown again at its pixels. A frame
    of the spectrum widens as the zoom favors pitch and narrows as it favors time, because one
    window can't see both finely.
  - The editor plays a sound to listen to it on its own output's main bus, outside its run, so
    pausing, stopping and the time scale don't touch it.
  - Frequencies are spaced in octaves, as ears hear them, with levels from -80 dBFS as Audacity
    shows them. The answer's numbers say what the image can't: peak, RMS, clipping, silences and
    the spectrum's centroid and bands.
- **A sound is judged by its distance from a target**, because an agent can't hear whether it's
  right.
  - The distance is the mean difference in dB between the two spectrograms' pixels, each floored
    at -80 dBFS, over the pixels where either is louder. It's 0 for the same sound, and a search
    over a sound's numbers brings it down.
  - Both are drawn over one span and one window, so their pixels pair. Neither is aligned or
    stretched to the other: a sound late by a frame of the spectrum differs.
  - Regions name where it differs, by time, octave, level and pitch, so an agent knows what to
    change. Pitch is each sound's loudest frequency in a region, as fine as the window: a region
    drawn again over fewer octaves sees it finer.
- **A recording fits as a sound file**, so an agent starts from text near the target and edits
  it ([fit.rs](crates/gg-engine/src/audio/fit.rs) says how).
  - Tones are the recording's partials, tracked through its spectrum; noise is what's left, in
    bands split evenly in octaves. Both are curves over time, simplified to a few points.
  - Rendered and measured again, each tone's and band's levels are corrected toward the
    recording's. A layer stays only if the fit is nearer with it, so a fit holds what matters.
- **A sound file is refined by moving its numbers**, so a fit, or a file an agent wrote, comes
  nearer its target as the same text ([refine.rs](crates/gg-engine/src/audio/refine.rs) says
  how).
  - Each number steps up and down in its own units: cents, dB or milliseconds. What brings the
    file nearer is kept, and a step that doesn't is halved.
  - It never adds or removes a layer or a point, so what the sound is made of stays its author's.
  - Its budget is a count of renders, not seconds. A round's tries run on every core but one, and
    what's kept depends only on their distances, so a refine comes out alike everywhere.
- **A spectrogram's lines edit its sound file; its paint edits a recording.**
  - The editor draws a sound file's tones' frequencies and its noise's bands over its spectrogram.
    A drag rewrites only the number it moves, so the file stays readable text.
  - A brush paints or erases any sound's spectrogram, and Griffin-Lim makes up the phases of
    what it painted ([paint.rs](crates/gg-engine/src/audio/paint.rs) says how). Bins under no
    brush keep their values, so only what's painted can smear.
  - The result is a WAV beside the sound, never the sound file: a painted file's text would be
    its pixels, which no one edits, and Griffin-Lim is too slow to run at each load.
- **The editor records from the default input device** through cpal, which kira already brings,
  into a WAV in the folder the Assets panel shows. A tool records, never a game.
- **Windowed and embedded runs play sound**, the editor's game among them.
  - They open the system's default output when their first sound or music loads.
  - Headless runs, replays and tests play none.
  - What plays follows how the run plays, as the tool API pauses and stops it.

## Threads

The main thread runs the OS event loop, which macOS requires, the layers' frames and the tool API.
Ticks run on a thread of their own, `gg-tick`, while the main thread runs frames
([tick_thread.rs](crates/gg-engine/src/layer/tick_thread.rs)).

- A layer's ticks are a `Ticker` apart from the layer. The tickers move to the tick thread with the
  scripts, the mods and the recorder. Layers stay on the main thread, so they needn't be `Send`.
- A batch is the ticks a frame owes. The main thread lends the batch the world, and takes it back
  once the batch has run.
- A windowed frame draws a copy of the world while its batch runs: the world as the batch before
  left it. So frames draw a frame behind their ticks.
  - The copy keeps the world's serial, so drawing keeps what it kept of the world, such as
    interpolation's copies.
  - Each copy copies only what changed since the last (`World::copy_to_draw`): rows a tick marked,
    rows that left, and resources given out to change. So steady frames allocate nothing for an
    unchanged component's heap.
  - The copy keeps its ID index and slots while neither world changes them. If both worlds move
    rows, drawing checks their entities because equal removal counts can hide different swaps.
  - Nothing changes the copy except the maps and grids drawing makes, which the next copy takes
    back. Tool requests and edits apply between batches, to the world.
  - While batches stay under 1 ms, frames wait for theirs instead, so what ticks move shows a frame
    sooner. Each change between the two shows a frame's motion twice over, or none. So waiting takes
    about two seconds of short batches to begin, and eight batches over 2 ms to end.
- A headless frame waits for its batch. So it draws the tick it ran, as a replay and a lockstep
  peer must.
- A tick's steps that only the context does go to the main thread and back: a scene change, cells
  coming and going, and a failure. The main thread serves them after its update, after its drawing,
  and as it takes the batch back.
- Sounds, rumbles, UI sets and what ticks asked of the run wait in the world. They start as the
  main thread takes the batch back.
- Ticks run on the main thread instead while a session runs, while what a session's ticks asked is
  unsure, while the debugger may stop a script, and while a development build's restart in place is
  due.
- A tick's systems hand rows to the job system and wait. So the world changes only within a
  system's call.
- The job system is rayon-core's pool of `--threads` threads, with the main thread among them, and
  the tick thread besides. Each runs jobs while it waits.
- Results don't depend on how many threads there are or which thread takes what, because:
  - A job changes only its own rows.
  - Work splits at a fixed number of rows.
  - No thread changes its floating-point environment.

Rendering runs on its own thread, `gg-render`, a frame behind.

- The main thread hands the renderer over with each frame's render data and takes it back for the
  next ([render_thread.rs](crates/gg-engine/src/render_thread.rs)). So the main thread is at most a
  frame ahead, and the GPU works on up to two frames behind that.
- Where both threads' work is short beside a frame, the main thread rests before it reads the next
  frame's input ([pace.rs](crates/gg-engine/src/pace.rs)). Else a picture would show input four
  frames old, because each frame waits in line behind three others.
  - It waits until the renderer is back, the GPU has finished the frame before the one handed over,
    and the display has let go of an image, which the swapchain keeps for the next frame.
  - While the GPU still works then, it sleeps until the GPU has about as much left to do as the
    threads need. So little waits for the GPU, which runs dry only where a frame is suddenly cheaper.
  - Where the threads' work fills most of a frame, they work side by side, because taking turns
    would lower the rate.
- Windows and macOS give out a window's handle only on the window's own thread, and macOS closes a
  window there. So the main thread makes and drops the surfaces, and the render thread never holds
  a window's last reference.
- A frame-rate cap (`Context::set_max_fps`) sleeps as each frame ends, before the OS gives the input
  that came meanwhile. It sleeps in the frame because Windows doesn't run the event loop while a
  window is moved or resized.
- Images decode on their own threads, `gg-load`. So neither a layer's add nor a tick that names an
  asset waits for a decode.

Vulkan loads on its own thread, `gg-vulkan`, while the job system starts and the window opens.

- Loading the GPU's drivers takes about 90 ms on an M5 Max, and opening the window about as long.
- The window system isn't known yet, so the instance has the surface extension of each one the
  loader offers. A window's own system is checked as its surface is made.
- The renderer starts by waiting for it, so its failures are reported where the renderer's are.

Pipelines are made on their own threads, `gg-pipelines`, which start and end with each batch.

- Startup builds only the output tonemap pipeline, optional ray-tracing structures, and any engine
  shaders named explicitly in `Settings::shaders`.
- Before a frame acquires its swapchain image, `prepare_pipelines` checks every pass, target
  format and shader variant the planned frame needs, plus streaming-asset anticipation for 3D views
  whose models or sky are still uploading, and builds all missing pipelines together in one
  `thread::scope`.
- A frame doesn't wait for a model shader that another stands in for, because a freeze is worse than
  paint without its lacquer for a moment. A Mac's driver takes about 2 s over a shader with layers.
  - Materials with layers draw as if they had none, and masked ones by the opaque shader where the
    depth drawn first has their holes. A frame waits for the stand-in's pipeline if that's missing
    too, 0.65 s on a Mac.
  - The frame that first lacks a pipeline gives it 16 ms, so a stand-in doesn't flash by where
    `gg-ahead` made the pipeline. The pipeline cache gives those in microseconds.
  - Each missing pipeline is made on a thread of its own, and the first frame to start with it made
    changes over, as if the material had changed.
  - `Renderer::streaming` counts them, so loading curtains and captures wait. `Settings` turns this
    on for a game's renderer, and baking and tests wait in the frame.
  - Nothing stands in for the first glass, blended model or shader of a game's own, so a frame waits
    for those that weren't made ahead. Drawing nothing meanwhile would hide a foe that can hit.
  - One that can't be made is made again by the next frame that needs it, which fails as it says.
- Shaders compile per variant on first use rather than when registered; hot-reloaded replacement
  shaders rebuild only their already-built variants and keep old pipelines on error.
- Drivers compile shaders as pipelines are made, and Metal compiles each anew the first time an app
  starts. Skipping unused passes and variants cuts cold-start compile work and driver memory.
- `gg-ahead` makes what play could need next, so the first sprite or glass of a run doesn't freeze
  it. It starts once 30 frames in a row have loaded nothing, and again after a level brings more.
  - It makes them through the pipeline cache and drops them. A frame that needs one has it from the
    cache, and the driver holds only what draws.
  - They're the variants the view would draw by of the engine's flat shaders, of each shader the
    game added, and of the model shaders that a loaded material takes. Passes that those or an
    environment switch on follow. In a scene of the showcase's, they take the driver 2 s and add
    55 MB to the cache; with every model shader, they'd take 10 s and add 115 MB.
  - It rests as long as each took, so frames keep the driver's compiler half the time.
  - Runs without a pipeline cache, as headless ones, make nothing ahead: nothing would hold it.
- Pipelines don't use the job system's threads: gg-renderer doesn't own them, and a tick may hold
  them.

Sounds have two kinds of threads beside kira's.

- The output opens and follows the OS's default device on `gg-sound-out`, because opening a device
  takes 20 to 60 ms and more as one goes.
- The engine's own sounds render on `gg-own-sounds`, a thread each, as a run with menus starts.

On macOS, rumble plays on its own thread, `gg-rumble`, from the run's first rumble, because opening
a pad's haptics blocks. Elsewhere gilrs's own thread plays it, from the run's start.

The machine's state is read on its own thread, `gg-system`, a quarter second after the run starts,
then each second, and as it ends.

- A reading lists every process, some 5 ms of work, which the main thread mustn't wait on or
  allocate for.
- The tool API's connections answer `system` from what it keeps, so the answer comes while frames
  hang.
- `--no-system` leaves it out, as the allocation test does: it allocates as it reads.

A watchdog's thread, `gg-hang`, ends a run whose main thread hangs with a stranger in play
([Trust](#trust)).

- It watches only the regions a stranger can hang, such as a tick, and never whole frames. So a
  dialog, the OS's menus and the game's own start take as long as they like.
- It counts the main thread's regions and the tick thread's apart, so frames go on counting while a
  long tick runs.
- It ends the process, because nothing can end a hung thread.

## Platforms

- **Vulkan 1.4**, with a few features Vulkan doesn't require but every target has
  ([candidate.rs](crates/gg-gpu/src/device/candidate.rs)).
  - Newer features are taken up as drivers ship them, with a fallback wherever a target lacks one.
- **Windows and Linux:** native Vulkan drivers.
- **macOS: KosmicKrisp,** LunarG's Vulkan 1.4 driver on Metal, for Apple Silicon and macOS 26 or
  later.
  - Not MoltenVK, which Khronos deprecated.
  - KosmicKrisp has no mesh shaders or ray queries. `gg-gpu` has its shaders
    [trace by the GPU's hardware](#reference-path-tracer) all the same.
  - A run has KosmicKrisp leave out its way round one fault of Metal's, which slows every load
    from a buffer ([`driver.rs`](crates/gg-gpu/src/driver.rs)). The few kernels that read back what
    their own dispatch wrote do so by volatile loads and stores.
  - macOS has no Vulkan loader. So a shipped game is a bundle holding the SDK's loader and
    KosmicKrisp ([Builds](#builds)).
  - `gg ship` signs the libraries and app ad hoc by default. `--developer-id` selects a distribution
    identity. Only `--notarize` submits the signed app to Apple and staples the returned ticket.
  - A run ends only once the driver's queues are gone ([`metal.rs`](crates/gg-gpu/src/metal.rs)).
    Metal lets them go on a thread of its own, and a process that ends meanwhile can crash the
    kernel of macOS 26.
- **x86-64 and ARM64:** built and tested on both from the start. macOS is ARM64 only.
- **No GPU:** lavapipe, Mesa's CPU Vulkan driver, runs the GPU tests headless.

## Technology

The root [Cargo.toml](Cargo.toml) lists the crates used, with the reasons for their features and
pins.

The engine vendors Luau's C++, luau0-src, in
[crates/gg-engine/vendor/luau0-src](crates/gg-engine/vendor/luau0-src/README.md), and patches it.

- Luau interrupts only at calls, returns and loops. The patch charges Luau's own work between them
  to a script's budget by its size: walks of a table's room and rehashes, copies, comparisons,
  conversions and joins of long strings, `...` given again, straight-line code, `__index` chains,
  and caught errors by the calls they unwind. So a mod's call fails alike on every peer, in a
  session that goes on.
- The patch computes `^` with libm's `pow`, in Luau's VM and its compiler, because the C library's
  differs between platforms. It drops Luau's shortcuts for constant exponents, which have other bits
  than `pow`'s. The copy leaves out Luau's JIT, so scripts run only in the VM. Each edit is listed
  in [the vendored README](crates/gg-engine/vendor/luau0-src/README.md).
- A mod's deadline can't replace the charges, because Luau reads no clock between interrupts. It
  ends what the patch undercharges, such as `table.move`'s growth of its destination
  ([DEFECTS.md](docs/DEFECTS.md)'s Scripts).
- The root manifest names it under `[patch.crates-io]`, and so does a game of its own
  ([Game code](#game-code)). gg-engine's build refuses crates.io's luau0-src (`build.unpatched`).
  A game's source digest reads its C++ and its build script, so builds whose Luau differs don't
  join.

| Area | Choice |
|---|---|
| Game code | Rust; Luau through `mlua`, in every build, for mods and quick scripts |
| GPU API | Vulkan through `ash`; on macOS, Metal's rays inside Vulkan's shaders |
| GPU memory | VMA, through our own binding: budgets, aliasing, pools and defragmentation |
| A game's UI | Our own, `gg-ui`, drawn on the canvas |
| Text | Shaped by `harfrust`, ordered by our own `gg-bidi`, drawn from distance fields by our own `gg-msdf`; Inter, then Noto Sans Arabic and Hebrew |
| Development UI | egui, drawn by `gg-renderer`, with a dock of our own |
| Project state | RON in a canonical form, and UIs and themes in `gg-ui`'s language ([Project state](#project-state)) |
| ECS, navigation | Our own ([ECS](#ecs), [Navigation](#navigation)) |
| Agent access | MCP and a command-line tool, both clients of the [tool API](#agents-and-tools) |
| Shaders | Slang compiled to SPIR-V by the Vulkan SDK's `slangc` |
| Assets | A package of our own format, read at offsets; glTF 2.0, KTX2 and Radiance HDR in, through our own readers |
| Networking | Our own, over std's TCP and UDP sockets, sealed by Noise's `NXpsk0` through `snow`. TLS 1.3 through `rustls` for `tls://` relay registration |

The license is `MIT OR Apache-2.0`, at the user's choice, like most Rust crates
([LICENSE-MIT](LICENSE-MIT), [LICENSE-APACHE](LICENSE-APACHE)).

- Contributions come under the same terms.
- A file beside a license of its own keeps that license, such as the fonts' OFL, Unicode's data's
  license and the fox's CC BY 4.0.
- A game links the engine into its own executable. So a copyleft license such as the GPL would bind
  every game made with the engine, console games too, whose SDKs can't be opened.

Areas not listed here are undecided.
