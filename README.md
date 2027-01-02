# GGEngine

[![GGEngine packages and their dependencies](docs/atlas.png)](tools/atlas/README.md)

An agent-native, cross-platform game engine in Rust on Vulkan 1.4, built by people and agents
together.

The v0.1 goal: change a running game by asking. You tell a coding agent what to change, and the
running game picks up each edit with its state intact.

**Status:** pre-release. Phases 0 to 22 of [the roadmap](docs/PLAN.md) are done, except
[what's open](docs/PLAN.md#open): a hand check of the sandbox on Linux and a match played on other
networks. Nothing is published to crates.io, and the APIs still change.

## What it is

- **Game code is Rust.** A game is a stack of layers over an ECS world, with Luau for scripts and
  mods.
- **Agents are first-class.** Development builds serve a JSON tool API (`gg`, or MCP) to
  inspect, capture, set, undo and step the game. `cargo gg run` hot-patches code edits, restarts
  the game in place for edits to its types, and rebuilds from a snapshot when neither can apply.
- **Project state is text.** Scenes, prefabs, manifests and asset IDs are RON files that diff and
  merge.
- **Modern rendering.** Bindless resources, a render graph and GPU-driven culling. Also PBR,
  shadows, AO, reflections, TAA, bloom, sky and atmosphere, particles and 2D sprites.
- **Deterministic simulation.** Seeded runs hash the world each tick, and CI checks the hashes on
  every platform. Multiplayer covers lockstep, rollback, client-server and a relay for NAT.
- **Shipping builds.** A cooker turns glTF, textures, fonts and shaders into one package, and
  `cargo gg ship` lays out a folder, or a signed `.app` on macOS, with license notices and symbols.
- **Games of their own.** `gg new --engine` makes a game in a repository of its own, against a
  checkout or a pinned revision of the engine.
- **Platforms:** Windows and Linux on x86-64 and ARM64, and macOS on Apple Silicon (through
  KosmicKrisp).

## Requirements

After cloning, run `cargo gg setup`. It installs, for your user and without admin rights, the tools
marked † below, and keeps those already there. Then add the line it prints to your shell's profile,
which sets the variables the build and runs find them by.

- Rust 1.99.1. [rust-toolchain.toml](rust-toolchain.toml) pins it, so rustup installs it for you.
- A GPU and driver with Vulkan 1.4. Debug builds and tests also need the Khronos validation layer.
  - macOS: Apple Silicon and macOS 26, through KosmicKrisp. † The Vulkan SDK holds the loader,
    KosmicKrisp and the layer.
  - Linux: your distribution's loader, driver and layer (Debian: `libvulkan1`,
    `mesa-vulkan-drivers`, `vulkan-validationlayers`).
  - Windows: the GPU's driver, and the layer from [LunarG's Vulkan SDK](https://vulkan.lunarg.com).
- † `slangc`, the Slang shader compiler, of the release
  [CI's action](.github/actions/slangc/action.yml) pins, whose SPIR-V the reference images expect.
  The build uses `SLANGC`, then the Vulkan SDK's, then the first on the `PATH`.
- A C and C++ compiler, for VMA, Luau, zstd, meshoptimizer and AWS-LC. On Windows ARM64,
  install the Clang tools for Visual Studio for AWS-LC.
- On Linux: `pkgconf`, `libudev-dev`, `libasound2-dev` and, for dx's build, `libssl-dev` (Debian
  names).
- On Linux and macOS, the relay's offline tests use `/usr/bin/python3`.
  The [local relay launcher](apps/relay/demand/README.md) needs Python with TLS 1.3 and OpenSSL.
- † On Linux and Windows, for edits that patch into a running game: `dx`, dioxus-cli at the
  release of the workspace's `subsecond` (on macOS, `gg` builds patchable executables and patches
  itself). Without it there, `cargo gg run` rebuilds and restarts the game for every edit. Setup
  goes on without dx where its build can't run, and says why.
- On macOS, for quick restarts: your terminal, or the app running your agent, under System
  Settings › Privacy & Security › Developer Tools. Otherwise macOS scans each new build as it
  first launches: about 3 s a restart for a game's 200 MB debug executable, and 2.4 s more for a
  new game's first patch.
- † For `cargo gg ship`: cargo-about 0.9.2.
- † For `gg art craft`, on macOS: the command-line tools of PhotoCraft, VectorCraft and AniCraft,
  about 300 MB. Elsewhere, build them and name them by `GG_PHOTOCRAFT` and the like.

## Quick start

```sh
cargo gg setup                      # slangc, dx, cargo-about; on macOS, Vulkan and Craft
cargo run -p editor                 # the editor's hub: open a project, such as games/shards
cargo run -p sandbox                # 10,000 sprites and a scene file; --release, 100,000
cargo run -p sandbox -- --help      # the flags every app shares
cargo gg help                       # the command-line tool and the tool API

cargo gg new mygame                 # a new game in games/mygame: a square the keys move
cargo gg run mygame                 # run it supervised: edits patch in as you save

cd games/shards && cargo gg run --peers 2   # the networked demo: a host and a joiner
cd games/showcase && cargo gg fetch         # Sponza and Bistro, which git doesn't hold
cargo gg ship shards                        # a shipping build in target/ship/shards
```

For [Shards online](ARCHITECTURE.md#networking), give both games the same approved TLS relay
with `--relay tls://relay.example.com:7801`. Press Escape or Start and choose **Multiplayer**.
The demo has no default internet relay. You can also [play locally](apps/relay/demand/README.md).

To change a running game with an agent, run it under `cargo gg run`, then ask the agent. It edits
the code and uses `target/debug/gg`, which `cargo gg run` built, to see the result. `cargo gg`
would wait on the build's lock while the game rebuilds.

Open the project root in Claude Code, Pi, Codex or Antigravity. Each has a project configuration
for `gg mcp` and shares the [skills and subagents](AGENTS.md#running-games-debugging-sound-and-art).
Build the server with `cargo build -p gg` before connecting. Approve the project and server when
your client prompts. Standalone games made by `gg new` use the installed `gg` instead.

## Layout

`crates/` holds the libraries, `apps/` the sandbox, editor, player and relay, `games/` the engine's
demos, `tools/` `gg` and its helpers, and `docs/` the roadmap, defects and scripting API. The map of
each crate is in [AGENTS.md](AGENTS.md#where-things-are), and the layering in
[ARCHITECTURE.md](ARCHITECTURE.md#crates).

Explore the [interactive atlas](tools/atlas/README.md) to zoom from crates to functions, follow calls
or see how the workspace changed across commits.

## Docs

- [ARCHITECTURE.md](ARCHITECTURE.md): the design and the reasons behind it.
- [AGENTS.md](AGENTS.md): how to work here, for people and agents. It covers commands, gates,
  debugging and the rules.
- [docs/PLAN.md](docs/PLAN.md): what's done, what's open, what's deferred.
- [docs/DEFECTS.md](docs/DEFECTS.md): known defects and when each fix pays.
- [docs/LUAU.md](docs/LUAU.md): every `gg` function scripts and mods can call.
- The API: `cargo doc --no-deps --open`. Start at `gg_engine`.

## Contributing

A change is done when the gates in [AGENTS.md](AGENTS.md#gates) pass. Without a GPU, the GPU tests
run on lavapipe.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.

The [art styles](.agents/skills/gg-art/SKILL.md) were held to public-domain (CC0) work by
[Kenney](https://kenney.nl), [Kay Lousberg](https://www.kaylousberg.com) and
[ambientCG](https://ambientcg.com). None of their files are here.
