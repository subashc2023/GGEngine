//! `gg`, the command-line tool for GGEngine's games (ARCHITECTURE.md's Agents and tools).
//!
//! It builds, runs and supervises games, checks and ships them, and fetches a project's missing
//! files. It talks to running games through the tool API, and makes new games. In a game's project,
//! it builds and reaches only that project's games. It prints JSON, a line at a time.

#![cfg_attr(
    test,
    allow(clippy::let_underscore_must_use, reason = "tests discard freely")
)]

#[cfg(test)]
mod agents_md;
mod art;
mod build;
mod classify;
/// The codes of gg's failures, warnings and notes.
mod codes;
mod dx;
mod fetch;
mod game;
mod gates;
mod hotpatch;
mod luau;
mod mcp;
mod new;
mod patch;
mod pixel;
mod reach;
mod run;
mod runs;
mod settings;
mod setup;
mod ship;
mod test_code;
mod ui;

use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::str::FromStr;
use std::time::Duration;

use gg_api::{Failure, Project};
use gg_diag::Code;
use serde_json::{Value, json};

use game::Pick;
use run::{Check, Run};
use ship::Ship;

/// `gg help`'s head.
const OVERVIEW: &str = "\
Usage: gg [options] <command> [options]   options before or after it: `gg --pid 7 status`
       gg help [<command>]               a command's options, output and codes; `--help` after it too

In a game's project (the directory of its `project.ron` beside its `Cargo.toml`, or one below it),
or the one `--project` names, gg builds the project's game, runs cargo in its directory and talks to
its games alone. Building that game, `run`, `check` and `ship` first check that it's the package
beside `project.ron` (`gg.project`). A manifest that doesn't read is an error. Elsewhere, gg works
on the whole workspace.
";

/// `gg help`'s tail.
const OPTIONS: &str = "\
Options for talking to a game:
  --pid <PID>          The game in process PID, when several run (else `gg.which_game`, naming
                       each); a lockstep session's peers are reached through the host, player 0,
                       whose edits and patches apply to both
  --app <NAME>         The game whose app is NAME, when several run
  --timeout <SECONDS>  How long to wait for its answer (30)
  --grant <LIST>       Keep the connection to these capabilities, not all: as `read,view`, which
                       the API's `hello` takes. `rebuild`, `hold` and `release` need `patch`;
                       `rebuild --fresh --discard` needs `scene` too; `quit` of a run without a
                       game needs `quit` (else `api.ungranted`)
Option for every command but `new`:
  --project <PATH>     Work in this project, by its directory or its `project.ron`

Each result is a line of JSON on stdout; an error, {\"error\":{\"code\":...,\"message\":...}} on stderr,
with \"about\":{...} where what it's about is known: its `entity`, `asset`, `path`, `line`,
`column`, `component` and `field`. A warning, {\"warning\":{\"code\":...,\"message\":...,\"path\":...}},
goes to stderr too, as `gg.protocol` where a game speaks another revision of the tool API than gg,
naming its session file. Exits 0 on success; 1 on an error, a check that failed or a run that
didn't end cleanly; 2 on bad arguments.
";

/// A command's help.
///
/// `gg help` lists its name and summary, and `gg help <name>` adds its usage and details.
struct Help {
    name: &'static str,
    /// What follows `gg `. Later lines are indented under its options.
    usage: &'static str,
    summary: &'static str,
    /// Empty where the summary says it all.
    details: &'static str,
}

/// The commands' help, by group, in `gg help`'s order.
const COMMANDS: &[(&str, &[Help])] = &[
    (
        "Set up",
        &[Help {
            name: "setup",
            usage: "setup",
            summary: "Install the tools the engine's builds and runs need, for this user",
            details: "\
Installs, without admin rights, and keeps what's already there:
- slangc, of the Slang release CI pins, checked against its digest, in the tools folder;
- on macOS, the Vulkan SDK `gg ship` bundles (loader, KosmicKrisp, validation layer), checked
  against its digest, in the tools folder, without the SDK's system-wide install;
- on Linux and Windows, dx of the workspace's subsecond release, for patches (on macOS, gg builds
  both patchable executables and patches itself);
- cargo-about 0.9.2, for `gg ship`'s notices.
The tools folder is `~/Library/Application Support/GGEngine/tools` on macOS,
`%LOCALAPPDATA%\\GGEngine\\tools` on Windows, else `~/.local/share/ggengine/tools`. Setup writes
`env.sh` and `env.ps1` there, which set `SLANGC` and, on macOS, `VULKAN_SDK`, `VK_DRIVER_FILES` and
`VK_ADD_LAYER_PATH`: source one in your shell's profile. On Linux and Windows, it says what to
install by hand for Vulkan, which takes admin rights. Prints a line per tool, `installed` or
`kept`, then one naming the env files and what to do next (`gg.setup`).
",
        }],
    ),
    (
        "Build and run",
        &[
            Help {
                name: "run",
                usage: "\
run [PACKAGE] [--release] [--no-patch] [--hang <SECONDS>] [--snapshot <SECONDS>]
              [--peers <N>] [--embedded] [-- <ARGS>...]",
                summary: "Build and run the game, supervised: edits patch in or restart it from a snapshot",
                details: "\
Builds PACKAGE's development build (the project's game by default; `built`, with its time) and runs
a copy with ARGS, the game's own flags. Each game gets `--supervised` and a stdin gg holds, so it
ends when gg does, however gg ends. A second `run` of PACKAGE is refused (`gg.running`).

  --release             Optimized, which no patch reaches
  --no-patch            No patches, no watching: a rebuild of the executable restarts it (`rebuilt`)
  --hang <SECONDS>      Frames stopped this long (10), while the game waits for nothing the user
                        does, are a hang: gg ends it. The first frame, and a load of a scene or
                        assets (`ping` says `loading`), get 120 s, or SECONDS if longer. 0: never
  --snapshot <SECONDS>  Snapshot the world this often (5) from the first frame. 0: no restarts
  --peers 2             A lockstep host (`--host`) and joiner (`--join`) from one build, at a free
                        loopback port, with the host's key that gg makes beside its snapshots
                        (`--key`); each `started` names its `player`. They patch and restart in
                        place together, and stop and restart together as either ends or the game is
                        rebuilt
  --embedded            For the tool that started gg, such as the editor: the game gets
                        `--embedded`, offscreen, the tool showing its view. When gg's stdin closes
                        (`closed`), after any build under way, gg stops the game and ends cleanly.
                        Unless the tool wrote a line `discard` first, edits the game says are
                        unsaved are kept in a snapshot (`kept`), which the next run names
                        (`recoverable`) and `-- --restore` restores
  -- <ARGS>             A headless game given `--real-time` ticks in real time, to be watched

Events, a JSON line each (the game's and cargo's output go to stderr): `started`, `serving` (the
tool API, with the `ms` since its launch; on macOS, a `hint` once if that was slow), and as it ends
`exited`, `crashed` or `hung`, with the errors its log holds. `hung` gives
the file its threads' stacks were sampled into before it was ended, as `stacks`: by `sample` on
macOS, `gdb` on Linux if it's installed and may attach; `null` where neither could. `gg wait` lists
each crash and hang in `reloads`, with what followed, and fails once with `gg.crashed` or
`gg.hung` (`gg help wait`).

As a project's game starts serving, gg writes its Luau definitions to `gg.d.luau` beside the
project's `project.ron`, as `gg types --luau` does. `luau_failed` says why it couldn't.

Restarts, from the last snapshot: after a crash or a hang; after a rebuild (`rebuilt`), from a
snapshot taken in the same request as the quit, so no edit is lost between them; and at once
(`killed`, with what it waits for) for a game waiting where it can't answer: at a script's
breakpoint, in a file dialog or in the window menu. A game that ends before its first snapshot waits
for a rebuild (`waiting`); one that refuses its snapshot starts afresh (`refused`). So does a
rebuild `gg rebuild --fresh` asks for. `snapshot_failed` says why one fails; a game that hasn't
ticked since it started refuses one, and the next is asked for quietly. Pauses and stops last across
restarts, as does the world as edited a project's game plays a copy of (`gg help play`). Only the
world, its entities' components, survives, a restart in place's too; a layer's own fields and
statics start over, and what `input` held down is up. Threads a layer started itself run their old
code through a restart in place until they end. A value the code put in a component, as a shot's
speed in its velocity, keeps the old constant's. A field a rebuild or restart in place adds takes
its default, the game warning `snapshot.changed`. A layer's `load` makes its assets; its `attach`,
which a restart skips, builds the world. A rebuilt `load` that adds assets ahead of its others
leaves out the draws code made of its meshes, warning `snapshot.changed`; models' nodes draw as
before.

`run` ends as the game comes to its own end (its window closes, `quit` asks or its frames run out),
whatever its status; as a game that never served the API ends; and, with restarts off
(`--snapshot 0`, or `--record`, `--replay` or `--no-api` in ARGS), as the game ends at all. While it
waits with no game, as after a failed build, `gg quit` ends it (`quit`).

On macOS, gg builds both patchable executables and patches itself; elsewhere, or with
`GG_DX_PATCHES=1`, patches need dx (Dioxus's tool) on the PATH, of the root Cargo.toml's `subsecond`
release. They're off with `--no-patch`, `--release`, restarts off, or a library beside PACKAGE's
binary, which no patch reaches (`patches_off` says why). gg builds the patchable executable (with
`cargo rustc` on macOS, else `dx build --fat-binary`), printing each stage and, while compiling,
progress every 5 s at most (`building`). One such build runs at a time in a target directory, as two
fat links at once can contend on the shared archive: the others are `queued`, and their `build_ms`
leaves that wait out, `queued_ms` beside it. After each, it removes archives of libraries, about
1 GB each, that no package's last build links against (`pruned`). It watches PACKAGE's modules, the
workspace's manifest and lock file, and the
path packages it builds with: the workspace's, and an engine by path (`watching`). Once a build
ends, it watches what the build read instead of those packages, as cargo's dep-info file beside
the executable lists it (`watching` again, with `dep_info`): each path package's compiled modules,
what they embed (`include_str!`), and what build scripts watch. So an edit to a package's docs, or
to a module built only for its tests, rebuilds nothing. Nor does one to a module's doc comments or
`#[cfg(test)]` items alone, since the build or a patch, nor a module's file saved before a `mod`
line declares it. Then:
- an edit inside function bodies of PACKAGE's modules is a patch, applied between ticks: `patched`
  with `build_ms`, `apply_ms` and `saved_ms` (from the save), or `patch_failed` with rustc's
  errors, the game running on. On macOS gg builds patches itself, from what the build recorded,
  reading the executable's symbols once a build; elsewhere, or with `GG_DX_PATCHES=1`, `dx tools
  hotpatch` builds each;
- so is a function added, removed or re-signed, free or an inherent impl's: not a `const fn`,
  `main`, one of another ABI, one given an attribute that may add code (a macro's, `#[no_mangle]`)
  or one declaring items, or holding a macro that may;
- so is a changed `use` whose names only function bodies use, but for a `pub use` or a glob's;
- so is an edit to a `const`'s value that only function bodies use, rustc copying it into them.
  Values the code already put in components keep the old one;
- any other change to PACKAGE's modules is a patch with which the game restarts in place, if its
  app names its function (`App::hot`) and it runs alone or as lockstep peers (`restarted`, or
  `restart_failed`): any
  change outside function bodies, as a new type, `const`, field, module or trait impl's method; a
  change to a type, even one declared in a body; one to a macro in a body that may declare items,
  any but those known not to, as `println!` and tracing's; one to code run as the game started (a
  layer's `load`, `restored` and `ticks`, the app's function, and the functions only they reach);
  an edit to a `const` a type, a `const fn` or that code uses, or to a `use` of a name used outside
  function bodies or by that code. The game snapshots its world, ends its layers, applies the patch, builds
  itself again with it and restores the snapshot, keeping its process, window and connections:
  `restarted` gives `build_ms`, `restart_ms`, `saved_ms` and the game's stages. Peers restart
  before the same tick, which the host picks, each into its own snapshot, keeping the session;
  `restarted` comes once a peer, and the run's outcome once, its `restart_ms` the slower's. Rollback
  peers rebuild, as either may have run past that tick on predictions. A game restarts in place
  only between frames, which pause while its window is minimized: the restart waits until the
  window shows again (`restart_held`, once, with the `pid`, `files` and `why`). From then on,
  edits are compared with what that restart built, until a new process runs the build again. A
  layer type a restart added, which the build lacks, takes patches on macOS, which map the
  restart's functions by name. Elsewhere, or with `GG_DX_PATCHES=1`, dx builds the patches, which
  can't: each edit restarts in place. A restart that fails after the layers ended ends the game,
  which then rebuilds from that snapshot, as does a crash or hang after a restart in place, since
  its build lays out its types as before: peers both, the joiner rejoining its host;
- the rest rebuilds (`rebuilding`, with the file and why, then `rebuilt` or
  `rebuild_failed`): an edit to `main` or the functions only it reaches; to a file outside
  PACKAGE's modules; any change a restart in place carries, for a game that can't take one (it
  names no app function, or its flags refuse one, as rollback peers', its `why` saying so) or
  that refused one; and any change after a failed rebuild;
- an edit to a layer's `attach` or `try_attach`, or to a function only they reach, or to a `const`
  or `use` they use, patches. The game warns `gg.attach_changed` once for each, against the build
  that built the world, after a rebuild too; `patched` names their modules in `attach`. Restarts
  keep the world, so it shows once `gg rebuild --fresh` starts the game afresh.
  `gg scene open <SCENE> --discard` reloads the open scene's entities from its file, a fresh world
  without a new run; entities the game's code made stay.
`run` follows calls by name across PACKAGE's modules, as a function taken as a value counts:
`Game::new` and `Self::new` name the method, `x.fire()` any method `fire`. A trait impl's method,
but for a layer's, and a function nothing names count as run as the game runs, where patches reach.
A game waiting for a rebuild gets one at any change; a restarted one gets the edits since its build
patched in at once. A layer's own methods (`update`, `tick`, `event`, `dev_ui`, `commands`...)
patch, as the engine calls each through the patch table. `gg rebuild` asks for a rebuild, as for an
edit patched in to code the game reaches only through `dyn` objects or function pointers of its own
that it keeps. A patch never answered (`patch_unanswered`) is sent again with every edit since the
build. The game logs failures as warnings too: `gg.patch_failed`, `gg.rebuild_failed`. Once the
sources match the running build again after a failed rebuild, `recovered` says so, and the failure
leaves the run's state.

Builds leave out PACKAGE's test code, so while the game runs every edit and nothing builds, `run`
checks it in the background: `cargo check --tests`, at a low priority, stopped by a change or
a build. Edits to PACKAGE's `tests` count. Test code that stops building is `tests_broken`, with
rustc's errors; once it builds again, `tests_fixed`. The first check builds every dependency's
metadata, and cargo commands in the target directory wait for a check under way.

Without dx, or where patches can't reach (as with `--release`), with restarts on and no
`--no-patch`, gg builds with cargo and watches all the same (`watching`, `patches` false): every
change rebuilds and restarts from a snapshot, rustc's errors in `rebuild_failed`. A failed first
build waits for a change (`build_failed`).

Scene and script files aren't Rust: `run` doesn't watch them. The game itself applies each save of a
scene or script file it loaded, within a second, logging `scene.applied` or `script.reloaded`, and
keeps its state; `gg wait` waits for it too.

While no game answers, the commands that talk to it fail with what `run` is doing: `gg.rebuilding`,
`gg.starting`, `gg.waiting`, or `gg.build_failed` with the last build's errors. `gg wait` waits
until the game runs an edit, and says which patch, rebuild, scene or script reload ran it.
",
            },
            Help {
                name: "check",
                usage: "check [PACKAGE] [--release] [--frames <N>] [--timeout <SECONDS>] [-- <ARGS>...]",
                summary: "Build the game and run it headless: its status, warnings, errors and frame times",
                details: "\
Builds PACKAGE (the project's game by default) and runs it headless with ARGS for N frames (60),
then prints its exit status, its warnings and errors, and its frame times. A run that takes longer
than `--timeout` (600 s) is ended. First it warns on stderr (`gg.settings`) where PACKAGE's
settings differ from the engine's: its clippy.toml lacks a method the engine's bans, or its
rust-toolchain.toml pins another Rust release.
",
            },
            Help {
                name: "ship",
                usage: "ship [PACKAGE]",
                summary: "Build the game as it ships, with its cooked package, in `ship/PACKAGE`",
                details: "\
Builds PACKAGE (the project's game by default) without `dev`, in the shipping profile, and cooks its
project, with the cooker of the engine it builds against, into its package beside its executable.
Lays them out in `ship/PACKAGE` in the target directory, emptied first, named for the game with
PACKAGE capitalized (`Shards.exe`, `Shards.ggpk`), with NOTICES.txt: the project's CREDITS.txt and
the licenses of the crates it's built from, which cargo-about 0.9.2 writes from about.toml
(`gg.notices`).
- Windows: side by side, with the Visual C++ runtime from Visual Studio's redist (`gg.no_redist`).
  Signed with signtool (`gg.sign`) by the certificate whose thumbprint `GG_SIGN_CERT` gives,
  timestamped by `GG_SIGN_TIMESTAMP`'s server (DigiCert's by default). Unsigned, it warns
  `gg.unsigned`: SmartScreen warns each player who downloads it.
- Linux: side by side; GPUs' drivers install the Vulkan loader.
- macOS: an app bundle (`Shards.app`) with the project's icon, signed ad hoc (`gg.sign`), with the
  loader and KosmicKrisp of the Vulkan SDK 1.4.363.0 or later, whose `macOS` folder `VULKAN_SDK`
  names (`gg.no_sdk`, `gg.sdk_version`).
Symbols go in `ship/PACKAGE-symbols`, with build.txt naming the build (`gg.symbols`): the PDB on
Windows, the unstripped executable (objcopy) on Linux, a dSYM (rustc's, packed as it links) on
macOS. Prints a line naming the folders and each file in them, with sizes.
",
            },
            Help {
                name: "fetch",
                usage: "fetch",
                summary: "Fetch the files the project's `fetch.ron` lists, which its repository doesn't hold",
                details: "\
Fetches each file the fetch list (`fetch.ron`, beside `project.ron`) names, as models whose licenses
keep them out of the repository: with curl, from a folder at a URL pinned to what it holds, into a
folder of the project the repository ignores. Each must match its SHA-256 before it takes its place
(`gg.fetch`); one there as the list has it is kept. A file whose size and modification time are
as when gg last hashed it, as the target directory's `gg/fetched.json` records, isn't hashed
again. Each that's an asset under the asset root (a
texture, model, font, prefab or UI) gets an ID file holding the ID the list gives it, or else, if
it has no ID file, a fresh one, as a development run would. Prints a `fetching` line as each
download starts, then a line per file, `fetched` or `kept`, with the `id` it wrote; each has
`file`, its place in the list, and `files`, the list's length. Then one for the list. On a
terminal, curl draws each download's progress on stderr.
",
            },
            Help {
                name: "gates",
                usage: "gates [--tests] [--locked]",
                summary: "Run the engine's seven gates, the test binaries at once",
                details: "\
Runs the gates AGENTS.md lists, in the engine's workspace: fmt and the four clippy runs one after
another, cargo's output on stderr; then builds every test binary and runs them across the CPU's
cores, sharding gg-renderer's GPU tests four ways, while the docs build and the doc-tests run. Then
it runs the tests that wait on the clock alone: gg-engine's `net::` tests and client-driven runs,
and the editor's thumbnail test. Gives the same verdicts as the seven commands in about a third of
the time (`gg.gates` outside the engine's workspace).
  --tests   Build and run the test binaries and doc-tests alone, without fmt, clippy or `cargo doc`
  --locked  Pass `--locked` to cargo
Prints a line per gate, `gate` with `passed` and `seconds`; a line per test binary as it ends,
`tests` with its counts, and for one that failed, the tests that did (`failures`) and its `log`,
in the target directory's `gg/gates`; then one for them all, `gates` as `passed` or `failed`, with
the tests' counts.
",
            },
        ],
    ),
    (
        "Make a game",
        &[Help {
            name: "new",
            usage: "new <NAME> [--engine <SOURCE>]",
            summary: "Write a new game, in the engine's workspace or in one of its own",
            details: "\
Writes over nothing: package NAME, whose binary `gg-NAME` is a development build of the engine's by
default; its project, whose start scene `scenes/main.ron` holds a camera and a square; and its main
module, whose layer moves the square by the arrow keys, WASD or a pad's left stick. Prints a line
naming its directory, its files and `next`, the command that runs it.

In the engine's workspace, the game is a member in `games/NAME`, which `new` adds to the root
`Cargo.toml`'s members: they name each game, so a removed game's leftovers break no build. Elsewhere
it's a workspace of its own in `NAME`, built against the engine `--engine` names: a checkout's
directory, or `<GIT URL>#<REVISION>`. It gets copies of the engine's `.cargo/config.toml` (less
its `cargo gg` alias), `clippy.toml`, `rust-toolchain.toml`, `about.toml`, `.gitattributes`,
`.gitignore`, `Cargo.lock`, and the skills and subagents in `.claude`, and an AGENTS.md and
CLAUDE.md pointing agents at the engine's docs.
NAME can't be a package in the engine's lock, as `--package NAME` would name both.
",
        }],
    ),
    (
        "Talk to a running game, through its tool API",
        &[
            Help {
                name: "sessions",
                usage: "sessions",
                summary: "List the running games",
                details: "\
gg finds them by their session files, under the target directory cargo builds in from here, and
under the one gg was built in. With none found, it warns `gg.no_sessions`, naming where it looked:
a game built with another CARGO_TARGET_DIR is under that directory, which gg then needs too.
",
            },
            Help {
                name: "status",
                usage: "status",
                summary: "Its ticks, pause and stop state, frames, entities, view and open scene",
                details: "\
- `scene`: the open scene's file.
- `unsaved`: whether the scene, as the world holds it now, differs from its file. A game playing
  from its start changes it as it ticks, so it's true once anything moves.
- `edited`: whether authors edited it since it was saved or opened, which ticks never set.
- `cells`: in a world of cells, how many are in, and how many out keep what they held.
- `cursor_grabbed`: whether the game wants the cursor grabbed, so it looks about by `motion`.
- `held`: what `input` holds down, as `KeyR` or `mouse left`, until an event lets go of it.
",
            },
            Help {
                name: "wait",
                usage: "wait [--timeout <SECONDS>]",
                summary: "Wait until the game under `gg run` runs every edit saved before",
                details: "\
Waits at most `--timeout` (300 s) for code edits to be patched in or rebuilt, and for the game to
look at its scene, script, UI, prefab and other asset files since, then prints what `run` is
doing. `reloads` lists every outcome the run had since the last `wait` or `rebuild` answered,
oldest first, at most 10 and `reloads_more` before them: save twice, wait once, and it shows both;
save, wait, save, wait, and the second shows the second. `reload` is the latest patch or rebuild.
Each has `at` (ms since the epoch, as `updated`):
- {\"event\":\"patched\",\"files\":[...],\"build_ms\":..,\"apply_ms\":..,\"saved_ms\":..,\"at\":..},
  the game's state untouched;
- {\"event\":\"restarted\",\"files\":[...],\"why\":..,\"build_ms\":..,\"restart_ms\":..,\"saved_ms\":..,
  \"at\":..}, the game restarted in place from a snapshot with the patch;
- {\"event\":\"rebuilt\",\"why\":..,\"build_ms\":..,\"saved_ms\":..,\"at\":..}, the game started again
  from a snapshot, `saved_ms` counted to when it serves again (every peer), for a rebuild a save
  started;
- {\"event\":\"patch_failed\", \"restart_failed\" or \"rebuild_failed\",\"error\":{..},\"at\":..}, a build
  that failed, or a restart in place, which rebuilds;
- {\"event\":\"tests_broken\",\"error\":{..},\"check_ms\":..,\"at\":..}, the game's test code no
  longer building, as `run`'s check found after the edits listed before it; `tests_fixed` once it
  builds again;
- {\"event\":\"crashed\" or \"hung\",\"pid\":..,\"status\" or \"seconds\":..,\"errors\":[...],
  \"errors_more\":..,\"log\":..,\"stacks\":..,\"restored\":{\"snapshot\":..,\"ticks\":..,
  \"lost_ms\":..} or null,\"waits\":..,\"ended\":..,\"at\":..}, a process of the game that crashed
  (its exit `status`) or hung (its frames stopped for `seconds`, and gg killed it). `errors` are the
  first 5 its log holds, `errors_more` the rest; `stacks`, a hang's sampled threads. Then one of:
  `restored`, the snapshot it restarted from, with the play since it was written lost (`lost_ms`),
  and every edit since the build patched in again; `null`, started afresh; `waits`, why `run`
  waits for a change to rebuild it; `ended`, true if `run` ended.
A rebuild's `build_ms` leaves out the time it waited for another game's build, `queued_ms` if it
waited. The game applies those files itself, as they're saved; `files_looked` is when it last
looked at them all. `files` has the last event it logged of each file since the last `wait`
answered, at most 20 files', with its `timestamp`: a scene's `scene.applied`, a script's `Script
reloaded`, a UI's `ui.reloaded`, a prefab's `prefab.reloaded`, a shader's `shader.reloaded` (by
its `path`), a texture's, model's or font's `texture.reloaded`, `model.reloaded` or
`font.reloaded`, a sound's or music's `sound.reloaded` or `music.reloaded`, a UI or sound added
from its folder (`ui.added`, `sound.added`), the actions' file bound again (`actions.bound`, by its
`path`), a warning why one didn't apply, a script's error. The first `wait` of a run lists
the latest 20.
`warnings` lists the warnings and errors the game logged since the last `wait` answered, and those
the restarted games logged after each rebuild or restart in place listed, as a restore's
`snapshot.changed` or `gg.attach_changed`, or a script's `script.error` at a tick after its reload:
each with its `code` and `message`, a `count` if it repeats, and under `--peers 2` the `pid` of the
peer that logged it; at most 20, `warnings_more` more. A script's tick runs after the reload a
`wait` answers, so its error shows in the next.
Fails with:
- `gg.build_failed` and rustc's errors, if the edits don't build;
- `gg.crashed` or `gg.hung`, if a process of the game crashed or hung since the last answer: the
  latest's first error, the snapshot it restarted from, its log and, for a hang, its stacks;
- `gg.waiting`, if the game ended and waits for a change;
- `gg.held`, while `gg hold` holds the edits;
- `gg.no_run`, without a `gg run`, naming the target directories gg looked in; `gg.which_run`,
  with several, which `--pid` tells apart;
- `gg.timeout`.
A wait that fails with `gg.build_failed`, `gg.crashed` or `gg.hung` answers the outcomes it failed
for, so the next `wait` lists only those after.
",
            },
            Help {
                name: "hold",
                usage: "hold [--timeout <SECONDS>]",
                summary: "Hold the edits saved from now on, for an edit across several files",
                details: "\
For an edit across several files. `run` builds each save once the sources are quiet for 50 ms, so
each file saved alone would be patched, restarted or rebuilt as it lands; a half-done edit that
builds could restart the game in place and drop field values the finished edit keeps. While held,
`run` watches the sources but acts on none of them (`held`); `gg rebuild` still rebuilds, and the
game runs its code as it was. `hold` returns once `run` holds, at most `--timeout` (30 s) after,
with `run`'s state. `gg release` lets go. The hold lasts until then or the run's end; `gg wait`
fails with `gg.held` meanwhile. Fails with:
- `gg.no_rebuild`, if the run doesn't build the game itself: with `--no-patch`, or restarts off;
- `gg.no_run`, without a `gg run`; `gg.which_run`, with several, which `--pid` tells apart;
- `gg.timeout`.
",
            },
            Help {
                name: "release",
                usage: "release [--timeout <SECONDS>]",
                summary: "Let go of the edits `gg hold` held, and wait for the game to run them",
                details: "\
`run` acts on every edit saved since `gg hold` at once (`released`), as on one save. Then `release`
waits at most `--timeout` (300 s) as `gg wait` does, and prints what it does. A release without a
hold only waits. Fails as `gg wait` does, and with `gg.no_rebuild` as `gg hold` does.
",
            },
            Help {
                name: "rebuild",
                usage: "rebuild [--fresh] [--discard] [--timeout <SECONDS>]",
                summary: "Rebuild the game under `gg run` and start it again from a snapshot",
                details: "\
For an edit patched in that the game won't run again, as in a function it reaches only through `dyn`
objects or function pointers of its own that it keeps. A layer's own methods (`update`, `event`,
`dev_ui`...) and its ticker's (`tick`, `commands`...) patch: the engine calls each through the
patch table. `run` restarts the game in place by itself for code only a layer's `load`, `restored`
or `ticks` reach, and rebuilds for code only `main` reaches. `run` takes the request at
once. Once no patch or build is under way, it rebuilds with every edit saved (`rebuilding`,
why `` `gg rebuild` asked ``) and restarts the game, as an edit no patch carries does. Then
`rebuild` waits at most `--timeout` (300 s) for the game to run the new build, and prints what
`gg wait` does.

`--fresh` starts the game afresh instead, its layers' `attach` building the world again: for an
edit in `attach` (`gg.attach_changed`). The world's state, and the edits made to it, are lost.
So `--fresh` is refused while the open scene has unsaved edits (`scene.unsaved`), unless given
`--discard`: `gg scene save` writes them first. Peers start afresh together. Fails with:
- `scene.unsaved`, for `--fresh` without `--discard` while the open scene has unsaved edits;
- `api.ungranted`, under `--grant` without `patch`, or without `scene` for `--fresh --discard`;
- `gg.build_failed` and rustc's errors, if the rebuild fails; the game runs on as it was;
- `gg.crashed` or `gg.hung`, as `gg wait` does;
- `gg.no_rebuild`, if the run doesn't build the game itself: with `--no-patch`, or restarts off;
- `gg.waiting`, if the game ended as it started again;
- `gg.no_run`, without a `gg run`, naming the target directories gg looked in; `gg.which_run`,
  with several, which `--pid` tells apart;
- `gg.timeout`.
",
            },
            Help {
                name: "pause",
                usage: "pause",
                summary: "Pause its simulation",
                details: "",
            },
            Help {
                name: "resume",
                usage: "resume",
                summary: "Run its simulation in real time again",
                details: "",
            },
            Help {
                name: "play",
                usage: "play",
                summary: "Play a copy of its world as edited, in its place, until `stop`",
                details: "\
A game already playing is left as it is. A project's game under `gg run` starts playing a copy of
the world its layers' `attach` built. Edits and scene files' saves while a copy plays apply to both
worlds; its ticks change the copy alone, as do `set --play` and `apply --play`. `undo` and `redo`
in the copy step on into the edits made before the `play`, in both worlds.
",
            },
            Help {
                name: "stop",
                usage: "stop",
                summary: "Stop it: no tick runs, and its world is the world as edited",
                details: "\
Only edits, scene files' saves, `scene open` and `scene new` change the world as edited. While a copy
plays, `stop` brings the world as edited back, with the edits made meanwhile; what the copy's ticks
did goes. `play` then plays it again from there, its first tick applying again what the layers
queued for it, as their `attach` does. Recorded runs and lockstep peers refuse it.
",
            },
            Help {
                name: "step",
                usage: "step [N]",
                summary: "Run N ticks (1) and stay paused; refused while it's stopped",
                details: "",
            },
            Help {
                name: "scene",
                usage: "scene open <PATH> [--discard] | scene save [PATH] | scene new [--discard]",
                summary: "Open, save or empty the open scene",
                // The text doesn't open with `"\`, because that would take the first line's indent.
                details: "  open <PATH>  Open the scene file at PATH, in one of the project's scenes folders: its
               entities in place of the open scene's, the game's own kept
  save [PATH]  Save the open scene's entities, never those the game's code made, to its file, or to
               PATH, its file from then on: as edited, not as a playing copy's ticks left them.
               A lockstep host saves to its file alone, which both peers then apply at a tick as
               any save of it; a joiner refuses, saying to save through the host
  new          Delete the open scene's entities, leaving it untitled
`open` and `new` are refused while the scene has unsaved edits (`scene.unsaved`), unless
`--discard`. They start every author's edits afresh. A game playing a copy plays one of the new
scene.
",
            },
            Help {
                name: "capture",
                usage: "capture [--own] [--view-mode <NAME>[,<NAME>...]]... [--rect X,Y,W,H]
                [--most-side <N>] [PATH]",
                summary: "Write its view as a PNG, or a part of its shading or an image in place of its light",
                details: "\
Writes the view as it's shown, the viewport included, at PATH, or in `captures` beside the game,
which keeps the newest 32.
  --own              As the game shows it on its own
  --rect X,Y,W,H     Keep only this rectangle of pixels from the view's top left, as a HUD's corner
  --most-side N      Scale the PNG down so that its longer side has at most N pixels
  --view-mode NAME   That capture alone shows view mode NAME in place of the view's light, as the
                     viewport's `view_mode` does, each pixel's bytes as gg-api's `ViewMode` says: a
                     part of shading, or else an image's debug name (`--view-mode \"view depth\"`).
                     Several, as `--view-mode base_color,normal` or repeated, are captured in order
                     from one world, pausing the game for them if it plays, and print an array of
                     the answers; PATH refuses them
Parts of shading: `base_color`, `normal`, `vertex_normal`, `metallic`, `roughness`, `occlusion`,
`emissive`, `specular_color` (what it reflects head-on), `direct_light`, `sky_light`, `reflection`,
`traced_reflection` (before its blur, at any roughness, black where its ray found nothing),
`reflection_rays` (why each ray found what it did: green trusted, red passed behind what's there,
orange out of the last frame's view, magenta from behind a surface no back face bounds, gray
nothing opaque, yellow its own surface, cyan turned back, navy past its reach, blue off the view,
white out of steps), `diffuse_light` and `specular_light` (the light it diffuses and reflects, of
all three). An unlit material, a sprite, a circle or text shows its base color, and black for the
rest; particles don't show. Or `path_traced`: the light as 1,024 paths a pixel traced through its
models find it, a reference for the rest, slower on a GPU without ray queries; a capture waits up
to 25 s for them.
",
            },
            Help {
                name: "frames",
                usage: "frames <N> [--viewpoints <FILE>] [--rect X,Y,W,H] [--view-mode <NAME>] <DIR>",
                summary: "Write its next N frames in a row, none skipped, as PNGs in DIR",
                details: "\
Writes `frame-0001.png` on, from the first frame with nothing on its way to the GPU. N is 1 to
1000, holding at most 1 GiB of pixels. Prints each frame's PNG, size, ticks and viewpoint. Pause the
game to see the view alone change.
  --viewpoints <FILE>  Draw each frame from the next viewpoint in FILE, a JSON array of them as
                       `viewport` takes its `viewpoint`, the last held for the frames after it; else
                       as the view's shown
  --rect X,Y,W,H       Crop each frame to this rectangle of pixels from the view's top left
  --view-mode <NAME>   Show view mode NAME, as `capture --view-mode` does
",
            },
            Help {
                name: "viewport",
                usage: "viewport [<SETTINGS>]",
                summary: "Read or set its viewport: viewpoint, outline, grid, colliders, view_mode, skip, max_fps, render_scale",
                details: "\
The viewport is the view's settings, which any client sets; the last to set a part wins. SETTINGS
is a JSON object of parts, as the API's `viewport` takes them, set before the viewport is printed;
`null` gives a part back to the game:
- `viewpoint`, `grid`, `colliders`;
- `outline`, round entities and every entity under each: a band `width` pixels wide and a glow as
  far again, {\"outline\":{\"ids\":[ID,ID],\"color\":[1,0.5,0,1],\"width\":3}};
- `view_mode`, what the view shows in place of its light, a name as `capture --view-mode` takes it:
  {\"view_mode\":\"roughness\"} or {\"view_mode\":{\"image\":\"view depth\"}};
- `skip`, the passes the view leaves out, to narrow down which one makes what it shows:
  {\"skip\":[\"reflections\",\"shadows\"]}, of `ambient_occlusion`, `reflections`, `shadows`,
  `fog`, `bloom`, `depth_of_field`, `motion_blur`, `antialiasing`, `color_grading`, `lens` and
  `auto_exposure`;
- `max_fps`, the most frames a second a game embedded in a tool renders, as the editor's game frame
  rate limit sets it: {\"max_fps\":10};
- `render_scale`, the share of the view's pixels rendered across and down, 0.25 to 1, in place of
  the game's own, as the editor's game render scale sets it: {\"render_scale\":0.5}.
",
            },
            Help {
                name: "overlays",
                usage: "overlays [--on <LIST>] [--off <LIST>] [--only] [--view-mode <NAME>] [--skip <LIST>] [--bar | --no-bar]",
                summary: "Read or set its debug overlays: stats, panels, lines in the world, a part of shading, passes",
                details: "\
A game shows them with `App::debug_overlays`, in a development build; the key below Esc opens their
bar, and `input` reaches its menus and panels as a person's clicks do. Prints each overlay's name,
group (stats, inspect, world, game), whether it's on and, for a World overlay on, the lines and
labels it `drew` in the last frame, 0 when it found nothing to show; then the names on that no
overlay has yet (`waiting`), the view mode, the passes left out and whether the bar shows. A LIST is
names separated by commas, in any case, `_` or `-` for a space. Which are on is kept for the game's
next runs, unless it starts with `-- --overlays <LIST>`.
  --on <LIST>         Turn these on; a name no overlay has yet waits for the game's own of that name
  --off <LIST>        Turn these off
  --only              Turn every overlay off first
  --view-mode <NAME>  Show a part of shading in place of the light, named as `capture --view-mode`
                      names it, or `light`; the viewport's `view_mode` wins over it
  --skip <LIST>       Leave out these passes, named as the viewport's `skip` names them, or `none`
  --bar, --no-bar     Show or hide the bar
Stats, numbers over the view: `fps`, `frame`, `memory`, `rendering`, `simulation`, `input`,
`network`, `log`. Inspect, panels: `performance`, `entities`, `inspector`. Game: the game's own, as
it names them. Stats and panels are UI, which `capture` doesn't show. World, lines and labels drawn
with the world, which `capture` shows; a shape round a first-person view's eye is left out:
  colliders   Outlines and joints, green
  contacts    Where colliders and characters touch: a cross, and an arrow along the push
  velocities  Arrows as far as bodies and characters go in a quarter second, arcs as they turn
  hitboxes    Hurt boxes blue and attack boxes red, as each flipbook's cell has them
  navigation  The navmesh, agents' paths and flow fields
  cells       The world's cells: blue in, red refused
  bounds      The box round what each root entity draws, violet
  axes        Arrows along each entity's X, Y and Z, half its scale along each long
  names       Each root entity's name, else its ID, above what it draws
  skeletons   Skinned models' joints, each joined to its parent
  cameras     Other cameras' frusta
  lights      Point lights' ranges, spot lights' cones, a directional light's arrow ahead
  sounds      Where sounds play, with circles as far as they're heard
Passes, for `--skip`: `ambient_occlusion`, `reflections`, `shadows`, `fog`, `bloom`,
`depth_of_field`, `motion_blur`, `antialiasing`, `color_grading`, `lens`, `auto_exposure`.
",
            },
            Help {
                name: "pick",
                usage: "pick <X> <Y> [--within <ENTITY>]",
                summary: "The entity its view shows at pixel X, Y",
                details: "\
Prints its ID and name, then its `parent` and `parent_name`, as a unit's for its shape; `null`s for
none. X, Y are from the view's top left, as a capture has it, the viewport included. A model's node
gives the model's root, but `--within` the root or one of its nodes gives the node itself, as the
editor picks parts. ENTITY is an ID or a name, as `entity` takes it. What the game draws over the
world shows on top: a crosshair or HUD gives `null`. `cast` says what a shot through the pixel would
hit.
",
            },
            Help {
                name: "cast",
                usage: "cast [<X> <Y>] [--exclude <ENTITY>]",
                summary: "What a ray from its camera through pixel X, Y, or the view's middle, hits",
                details: "\
Prints the entity whose collider it hits first, by ID and name, with the `point` hit, the surface's
`normal` there and the `distance` from the camera; `null`s for none. A 2D collider is hit where it
holds the point the ray crosses z = 0, its normal along Z toward the camera. It reads the camera
the last frame drew and the colliders as the last tick left them, as a game's own ray does, sensors
skipped. X, Y are from the view's top left, as `pick` takes them; without them, the view's middle,
where a crosshair is. It passes through colliders the camera is inside, as a first-person player's;
`--exclude` passes through ENTITY's too, as a player's in front of the camera. `pick` says what
shows rather than what's solid.
",
            },
            Help {
                name: "world-to-screen",
                usage: "world-to-screen <ENTITY | X Y Z>",
                summary: "Where its view shows an entity or a world point, and how far to turn to face it",
                details: "\
Prints `at`, the view's pixel [x, y] as `pick` takes it, or `null` outside the view or behind the
camera; `turn`, the radians [right, up] the camera turns to face it, about its own axes, `null`
without perspective; and `distance` from the camera. Hidden or not: `pick` at `at` says what shows.
An entity's point is the middle of what it draws, as `entity`'s `bounds`, else its origin; ENTITY is
an ID or a name. `input`'s {\"aim\":ENTITY} or {\"aim\":[X,Y,Z]} moves the cursor to `at`. To aim a game that
turns its camera by mouse motion, move the mouse by `turn` divided by the game's sensitivity in
radians per pixel, sign as the game reads it; a camera that orbits its player moves as it turns,
so `world-to-screen` again.
",
            },
            Help {
                name: "images",
                usage: "images",
                summary: "The images its next frame makes that `--view-mode` and the viewport's `view_mode` name",
                details: "\
Each one's debug name (as `bloom 1` or `view depth`), what it holds and its size, in the order the
frame makes them. A frame showing a part of shading makes none after the view's passes.
",
            },
            Help {
                name: "pixel",
                usage: "pixel <X> <Y> [--own]",
                summary: "What shading took and made at a pixel, as numbers",
                details: "\
To find what's wrong at a pixel: its material's values, its normal, and which light reaches it.
Captures pixel X, Y, from the view's top left, not negative, as each part of shading, writing no PNG,
with a pick and a read of the viewport, from one world, pausing the game for them if it plays. The
view is as the viewport shows it, or with `--own`, as the game shows it on its own. Prints one JSON
object:
- `base_color`, `emissive`, `specular_color` (what it reflects head-on): linear RGB, from 0;
- `normal` (with its normal map), `vertex_normal` (without): [x, y, z] in the world, -1 to 1;
- `metallic`, `roughness` (from 0.045), `occlusion` (the share of the light from all around that
  reaches the point): 0 to 1;
- `direct_light`, `sky_light`, `reflection`, `diffuse_light`, `specular_light`, `shown` (the view's
  pixel): sRGB bytes [r, g, b], 0 to 255, exposed and tonemapped as the view shows them, not linear;
- `depth`: the view's reversed depth, 1 at the near plane and smaller farther, 0 where nothing drew;
- `distance`: `near / depth` in world units, in front of the viewpoint, not from it; `null` where
  nothing drew and without a perspective;
- `entity`: what `pick` answers; and `size`, `at` and `ticks`;
- `quantized`: values are read from 8-bit bytes, good to about 1/255, `distance` to about 3%.
Every value is `null` for a pixel outside the view. On an unlit material, each part of shading but
`base_color` is 0, and normals [-1, -1, -1].
",
            },
            Help {
                name: "input",
                usage: "input [--hold <TICKS>] <EVENTS>",
                summary: "Hand its layers input events, as its window would",
                details: "\
EVENTS is a JSON array of the API's input events, handed over in order as a frame starts:
- a key down or up, by its W3C `code`: {\"key\":{\"key\":\"KeyW\",\"pressed\":true}};
- text: {\"text\":\"w\"};
- the cursor at a pixel of the view, from its top left: {\"cursor\":[X,Y]}; \"cursor_entered\",
  \"cursor_left\";
- the mouse's raw motion right and down, as with the cursor grabbed: {\"motion\":[X,Y]};
- a mouse button: {\"button\":{\"button\":\"left\",\"pressed\":true}};
- a scroll: {\"scroll\":{\"lines\":[0,1]}};
- the keys' focus: {\"focused\":true};
- N ticks before the events after it, 0 for none: {\"wait\":N};
- the cursor at the pixel `world-to-screen` gives an entity, by ID or name, or a point of the world:
  {\"aim\":\"Enemy 1\"}, {\"aim\":[26,0,-26]}. It's read as it's handed, after the waits before
  it, so a moving target is aimed at where it is then. It fails with `api.unseen` where the view
  doesn't show it, handing nothing after it;
- a gamepad's button, its stick at [X,Y] (right and up positive, length 1 at most), or its trigger
  from 0 to 1, on pad 0 unless `pad` says: {\"pad_button\":{\"button\":\"south\",\"pressed\":true}},
  {\"pad_stick\":{\"stick\":\"left\",\"value\":[0.5,0]}},
  {\"pad_trigger\":{\"trigger\":\"right\",\"value\":1}};
- an action, by name as `actions` lists it: {\"action\":{\"name\":\"Jump\"}} presses a button, and
  a `value` of 0 lets go; an axis takes -1 to 1, as {\"action\":{\"name\":\"Run\",\"value\":-1}},
  and a pair of axes [X,Y]. It's handed as the first binding that gives the value, the others let
  go of: keys and buttons give -1, 0 and 1; sticks and triggers, values between. A point takes
  [X,Y] in the world, and is handed as an `aim` there. `api.no_action` names the actions for a
  name no layer binds, and nothing is handed.

A key or button stays down, and a stick or trigger away from rest, until an event lets go of it.
A press of what's down already changes nothing: a layer sees a press only after a release. Without
`--hold` or a wait, `input` prints at once what the tool's inputs hold down, `held` (`KeyR`,
`mouse left`, `pad 0 south`...), and `already_down`, the presses that changed nothing; `{}` when
neither has any. Paused, no tick sees the events before a `step`. With a wait, frames run no tick
past it, and paused, it steps its ticks; it prints the status once the last event is handed, which
lists `held` too, as `gg status` does.

`--hold N` lets go of what the events press and leave down exactly N ticks (64 a second) after the
last event, then prints the status, as `step` does. Events that leave nothing down, such as a
click's, just run the N ticks. The next tick sees the release. Frames run no tick past it
meanwhile. Paused, it steps the N ticks. The waits and N run 10,000 ticks at most together;
past 30 s (1,920 ticks), give `--timeout`. Both are refused while the game is stopped.

A click at (400, 300), then a tick:
  gg input --hold 1 '[{\"cursor\":[400,300]}, {\"button\":{\"button\":\"left\",\"pressed\":true}},
    {\"button\":{\"button\":\"left\",\"pressed\":false}}]'
A drag from (330, 280) to (640, 390), the button down 8 ticks with the cursor at its end:
  gg input --hold 8 '[{\"cursor\":[330,280]}, {\"button\":{\"button\":\"left\",\"pressed\":true}},
    {\"cursor\":[640,390]}]'
A jump held 20 ticks while running right, then a click on an enemy where it is then:
  gg input --hold 1 '[{\"key\":{\"key\":\"KeyD\",\"pressed\":true}},
    {\"key\":{\"key\":\"Space\",\"pressed\":true}}, {\"wait\":20},
    {\"key\":{\"key\":\"Space\",\"pressed\":false}}, {\"aim\":\"Enemy 1\"},
    {\"button\":{\"button\":\"left\",\"pressed\":true}},
    {\"button\":{\"button\":\"left\",\"pressed\":false}}]'
A run right with a 20-tick jump, by the actions `gg actions` names, let go of a tick after:
  gg input --hold 1 '[{\"action\":{\"name\":\"Run\",\"value\":1}}, {\"action\":{\"name\":\"Jump\"}},
    {\"wait\":20}, {\"action\":{\"name\":\"Jump\",\"value\":0}}]'
A `.ui` button is pressed by name with `gg press`.
",
            },
            Help {
                name: "actions",
                usage: "actions",
                summary: "Its actions, what each control does, and the keys and pads bound to each",
                details: "\
Prints each action its layers bind, from the top layer down: `name`, `layer`, `kind`, `does` and
`bindings`. `kind` is `button`, `axis` (-1 to 1), `axis2` ([x, y]) or `point` ([x, y] in the
world, where the pointer meets z 0). `does` is what the game says it does: what its value moves,
in what units, and when. Each binding lists what it reads: a button's source; an axis's negative,
then positive; a pair of axes' left, right, down, up; a point's \"pointer\". Sources are named as
`input` hands them: {\"key\":\"Space\"}, {\"button\":\"left\"}, {\"pad_button\":\"south\"},
{\"pad_stick\":[\"left\",\"up\"]} or {\"pad_trigger\":\"right\"}.
They're as bound now, with the player's own bindings over the game's. \"unbound\" is one whose
source the player gave to another action.
`input` sets an action by name: {\"action\":{\"name\":\"Jump\"}}.

Then `controls`: what the layers read apart from their actions, each with its `layer`, `reads` and
`does`. `reads` is a source, or the mouse's \"motion\", \"scroll\" or \"cursor\", which `input`
hands as its events of those names. A look's `does` gives its radians a unit of motion.

A layer lists them through `Layer::actions`, from its `Actions`' `describe` and
`describe_control`; a game's layer that doesn't lists none. A game `new` made binds its actions in
`actions.ron`, which holds what this lists, as RON, and binds again as it's saved.
",
            },
            Help {
                name: "press",
                usage: "press <NODE> [--ui <UI>] [--ticks <N>]",
                summary: "Click a `.ui` button or widget by name, as a player would",
                details: "\
NODE is a node's name, as `ui` lists it, with its item's key in a list: `row:vsync`. `--ui` names
its UI, where several that take input have one so named. The click is at the middle of what shows of
it, through `input`:
- a button is pressed, a toggle flips, and a text field takes the focus, for `input`'s `text`;
- a stepper goes to its next option. Where a label is at its middle, Enter steps it;
- a slider takes its middle value. Where a label is at its middle it takes only the focus, and
  `input`'s `ArrowLeft` and `ArrowRight` step it;
- a drop-down opens or closes. With it open, `input`'s `ArrowDown` and `Enter` choose.
`--ticks N` then runs N ticks before answering, as `step` does, so the game has acted on it.

Prints the UI, the node, the pixel clicked `at`, the `ticks`, and `events`, what the UIs gave the
game's layers. Each has its `ui`, its `kind`, its `node` and, where it has one, a `value` or `by`:
- `pressed`; `focused`, the focus moved there; `changed`, with the `value` a widget took;
- `stepped`, for a widget whose value is code's, with `by`, -1 or 1;
- `next`, with `by`, `alt` and `back`, which have no node.
No `events` means that no UI took the click, as when a panel covers the node, or that nothing came
of it, as when a drop-down that had the focus opens.

Refused, clicking nothing: `ui.disabled`, `ui.hidden` (it or a node above hidden, or scrolled or
clipped out of sight), `ui.covered` (a drop-down's options are open, and take the click),
`ui.wrong_kind` (no button or widget), `ui.no_input` (its UI takes no input, is hidden or didn't
draw), `ui.no_node`, `ui.ambiguous_node` (give `--ui`), `ui.no_ui`.
",
            },
            Help {
                name: "snapshot",
                usage: "snapshot [PATH]",
                summary: "Write its world as a snapshot",
                details: "At PATH, or in `snapshots` beside the game, which keeps the newest 8.\n",
            },
            Help {
                name: "entities",
                usage: "entities [<COMPONENT>] [--roots | --parent <ENTITY>] [--name <TEXT>]
                [--fields <FIELDS>] [--skip <N>] [--take <N>] [--children <N>]",
                summary: "List its entities, those with COMPONENT, N at a time (100)",
                details: "\
Each one's ID, name, parent, its first N children (16; `children_more` counts the rest) and
components' types. `--with COMPONENT` is COMPONENT too.
  --roots            Only roots: the level's top, not the nodes a model spawns
  --parent ENTITY    Only ENTITY's children, in order, ENTITY as `entity` takes it
  --name TEXT        Only those whose name holds TEXT, in any case
  --fields FIELDS    Read fields of each too, under its `fields`, FIELDS split by `,`: a
                     component's type for the whole component, or its type, `.` and a path as
                     `get` takes it. An entity without the component goes without the field
Every unit's position and health in one call:
  gg entities Unit --fields Transform.translation,Unit.health
Pages follow the order queries find entities in. While the game plays, an entity that gains or
loses a component moves in it, so pages taken apart may skip it or list it twice.
",
            },
            Help {
                name: "entity",
                usage: "entity <ENTITY> [--children <N>]",
                summary: "An entity and its components' values",
                details: "\
ENTITY is an ID, or the name of the one entity with it: its `Name`, which `entities` lists. Prints
its ID, name, parent, its first N children (16; `children_more` counts the rest, and `entities
--parent` lists them) and components' values, and where they apply:
- `bounds`, the sphere round what it and those under it draw, and `box`, the box along the world's
  axes round the same, closer round a long wall or a scaled sprite;
- `touching`, the entities its colliders touched at the last step of physics, each by ID and name
  with whether a sensor's, and those a character hit as it moved or stands on.
  A body whose transform or colliders were set since, as by `set`, is tested as they are now;
- `instance`, for an instance's entity, its root or one its prefab gives: what differs from its
  prefab, each component's fields, and the components it adds.
",
            },
            Help {
                name: "get",
                usage: "get <ENTITY> <COMPONENT>[.<PATH>]",
                summary: "A component's value, or its field at PATH, such as `translation.x`",
                details: "\
ENTITY is an ID or a name, as `entity` takes it. PATH follows its component's type and `.`, as
`entities --fields` takes it, or comes as an argument of its own:
  gg get Player Transform.translation.x
  gg get Player Transform translation.x
",
            },
            Help {
                name: "types",
                usage: "types [<TYPE>...] [--no-docs] | types --luau",
                summary: "Its world's component types, their defaults and the types they hold",
                details: "\
Each with the value `add` gives it without one, and the descriptions of the types they hold, by
which values are read and written. Every component's runs to some 100 KB: name the TYPEs to ask
about, components or the types they hold, and only those come, with the types they hold.
`--no-docs` leaves the types' and fields' docs out, for their shapes alone.
  gg types PointLight RigidBody2D

`--luau` writes them as Luau definitions for luau-lsp instead, to `gg.d.luau` beside the project's
`project.ron`. Then `gg.component(\"Shard\")` returns the handles of `Shard`'s fields, and a
misspelt field is an error in a `--!strict` script. `gg run` writes the file as its game starts.
",
            },
            Help {
                name: "hash",
                usage: "hash",
                summary: "Its world's hash",
                details: "",
            },
            Help {
                name: "cells",
                usage: "cells",
                summary: "Its world's cells, in a world of cells",
                details: "\
Those in, coming, kept, refused or filed; the streamed roots in each; which a scene save would
write; and the streaming sources they come in around, the viewport's viewpoint among them while
it's stopped.
",
            },
            Help {
                name: "assets",
                usage: "assets [--kind <KIND>] [--skip <N>] [--take <N>]",
                summary: "List its textures, models, fonts, prefabs and UIs, with their IDs",
                details: "\
By path from the asset root, N at a time (100), those of `--kind` (`texture`, `model`, `font`,
`prefab` or `ui`): each one's ID, whether a layer has added it, and what's wrong with its ID file;
and the ID files left without their assets.
- ID files: the game, but a lockstep session's joiner, whose host does, writes each one's ID in a
  file beside it, `<file>.meta`, as it starts and as it finds new files: commit it with its file. A
  file renamed or moved alone keeps its ID, the game moving its ID file after it, unless it's edited
  in the same step.
- Reloads: an edited file of a texture, model, font, prefab, UI, sound or music the game has added
  reloads in it, as a shader's does, with the nodes its `ModelRoot`s spawn, the instances its
  `PrefabRoot`s link and the UIs of it. In a recorded run or a lockstep session, a model's nodes and
  materials and a prefab's instances change as it next starts.
",
            },
            Help {
                name: "spectrogram",
                usage: "spectrogram <SOUND> [--against <SOUND>] [--seconds <FROM,TO>] [--hz <LOW,HIGH>] [--width <N>] [--height <N>] [PATH]",
                summary: "Write a sound's spectrogram as a PNG, and print what the sound measures; or where it differs from another",
                details: "\
To see a sound, which an agent can't hear. SOUND, `--against`, and any recordings a `.sound` file
names are confined to the project's asset root (relative to it, as `sounds/hit.wav`, or an
absolute path inside it; else `asset.outside_root`, or `engine.no_root` without a root). SOUND is
WAV, Ogg Vorbis, FLAC or MP3, or a sound file (`.sound`), whose take 0 it renders. The game decodes
it whole and writes the PNG at PATH, or in `captures` beside the game like a capture.
- The image: time left to right over the whole sound or `--seconds`, 512 columns unless
  `--width`; frequency up, spaced evenly in octaves from `low_hz` to `high_hz` (`--hz`), 256 rows
  unless `--height`. Black is -80 dBFS or quieter, through purple and orange to pale yellow at 0
  dBFS. Dashed gray lines mark 100 Hz, 1 kHz and 10 kHz, and a red strip along the top marks
  columns with a clipped sample. Fewer octaves see pitch finer, a shorter stretch time.
- What it prints: `seconds`, `rate`, `peak_db` and `rms_db` (dBFS, -120 for silence), `clipped`
  (samples at full scale: more than a few is clipping), `silent` (seconds before and after the
  sound), `loudest_hz`, `centroid_hz` (higher is brighter), and `bands` (the shares of energy
  below 250 Hz, to 4 kHz, and above).
- `--against`: compares SOUND with another, the target, both drawn from 0 to the longer one's end
  over the frequencies both have. The image shows SOUND orange where it's louder, cyan where it's
  quieter (full at 30 dB), and gray where they match. `compared` holds the target's facts,
  `distance_db` (the mean difference a pixel, 0 for the same sound: smaller is closer), and the 8
  `regions` that differ most, most first: their `seconds`, `hz`, `level_db` (positive where SOUND
  is louder), `share` of the whole difference, each sound's `loudest_hz` there, and the `cents`
  between them (1,200 an octave). Draw a region again with its `--seconds` and `--hz` to see it
  finer.
",
            },
            Help {
                name: "fit-sound",
                usage: "fit-sound <RECORDING> <PATH> [--tones <N>] [--bands <N>]",
                summary: "Fit a recording with a sound file of tones and noise, and print how near it comes",
                details: "\
To make a sound like a recording as a sound file, short text to read and edit. RECORDING and PATH
are confined to the project's asset root, named as `spectrogram`'s SOUND is. PATH is the sound file
to write, ending `.sound`, as `sounds/zap.sound`; a file there is replaced, and a sounds folder's
game adds it.
- Tones are the recording's partials, at most `--tones` (16): sines whose pitch and level follow
  them as curves. Noise is what's left, in at most `--bands` (6) bands split evenly in octaves:
  white noise through a band-pass each, its level a curve. 32 together at most.
- A tone or band stays only if the fit is nearer the recording with it, so a fit may hold fewer.
- What it prints: the `path`, the `tones` and `bands` it holds, and `compared`, as `spectrogram
  PATH --against RECORDING` prints it: `distance_db`, smaller nearer, and the regions that differ
  most. Draw one with `spectrogram` to see it, edit the file, and compare again.
- The fit is mono, and the window it hears through blurs time by some 20 ms either way. `gg
  refine-sound PATH RECORDING` brings it nearer, sharpening what the window blurred.
",
            },
            Help {
                name: "refine-sound",
                usage: "refine-sound <SOUND> <RECORDING> [--path <PATH>] [--tries <N>]",
                summary: "Move a sound file's numbers to bring it nearer a recording, and print how near it comes",
                details: "\
To bring a sound file, written by hand or by `fit-sound`, nearer a recording. SOUND, RECORDING,
`--path`, and any recordings the `.sound` file names are confined to the project's asset root,
named as `spectrogram`'s SOUND is. The file is rewritten in place, or written at `--path`, only
where a number moved, so its comments and layout stay.
- The search moves frequencies, levels and times: a step up and down at a time, and a curve's or
  envelope's levels or frequencies together. It keeps what brings the file nearer and halves a
  step that doesn't. It ends when each step is at its finest, or after `--tries` (1,000) renders.
- Ranges, pans, the sound's length and names stay, so write the layers the sound needs first.
- What it prints: the `path`, `before_db`, the `numbers` it could move, how many it `changed`,
  the `tries` it took, and `compared`, as `fit-sound` prints it.
- A try takes some 20 ms on 18 cores in a development build, so it waits for the game's answer
  for 120 s unless given `--timeout`.
",
            },
            Help {
                name: "ui",
                usage: "ui | ui check [FILE...] [--theme <FILE>]",
                summary: "Each UI its layers added, laid out: nodes' rectangles and state. `ui check` checks UI files",
                details: "\
`ui` prints the `view`'s size in pixels and `uis`, in the order layers added them, the engine's own
pages among them. Each UI has:
- its `name`, as scripts and `press` know it, its `asset` and its file's `path`, and the run's
  `theme`, null for the engine's own;
- `showing`, whether it's shown or still leaving; `drawn`, whether the last frame drew anything of
  it, and in how many `runs` of draws; `input`, whether it takes any; and its `focus`;
- `data`, each name its file declares with the value it holds, whether code, the player or the file
  gave it. To see a state without playing to it, change the file's default;
- `nodes`, while it's showing, in the file's order.
Each node has:
- its `name`, its `kind`, and its `parent`'s place among the nodes;
- where it has them, the `key` of its list's item, its `style`, and the `component` it's written in;
- `rect`, [x, y, width, height] from the view's top left in canvas units, 1,080 to the view's
  height, and `pixels`, the same in the view's pixels, as `input` clicks at and `capture` has them;
- `visible`, whether it and those above it show; `text`, what it says; and a widget's `value`;
- `disabled`, `focused` and `pressed`, for a button or widget; `states`, the names of the states and
  flags that hold of it, as styles name them; `opacity`, below 1; and `offset`, if it's moved.
Press a button or widget by name with `press`.

`ui check` needs no game. It reads each FILE, a `.ui` file or a theme (`.theme`), and the files it
`use`s, as a game does, and looks in the project for the fonts, images and sounds they name. FILE is
a path from the working directory, or else from the project's asset root. Without one, it checks
every UI file and theme of the project.
  --theme <FILE>  Check the UI files with this theme over the engine's default, in place of the one
                  that `project.ron` names as the game's `theme`
Prints a line for each fault, then one for the check. A fault has:
- `file`, `line` and `column`, both from 1, the column in characters. One of the whole file, such as
  a file that isn't there, has only `file`;
- `level`: `error`, or `warning` for what a game takes though it's likely a mistake, such as a
  theme's token that nothing reads and that's nearly one of the engine's;
- `code`: `ui.*`, as gg-ui's reference lists them, or `asset.no_font`, `asset.no_texture` or
  `asset.no_sound` for an asset the project doesn't have;
- `message`: what's wrong, and what to write instead; and `source`, the line it's on.
The check's line has `ui_check`, `passed` or `failed`; how many `files`, `faults` and `warnings`;
the `theme`; and, if it failed, the `reference` of the language. Exits 1 on an error; a warning fails
nothing. A file's assets are looked for once the file has no other fault. A file outside every
project has its assets looked for in `--project`'s. The engine's own pages are checked in its
checkout, by name: `gg ui check crates/gg-engine/assets/front_end/*.ui`.
",
            },
            Help {
                name: "apply",
                usage: "apply [--play] <OPERATIONS>",
                summary: "Apply operations as one edit, all or none, which `undo` takes back",
                details: "\
OPERATIONS is a JSON array of the API's operations, applied between ticks, in order. Each `id` and
`parent` is an entity's ID or the name of the one entity with it. A value V is shaped as `entity`
shows it, a field left out taking its default; `types` describes each type's fields.
- {\"create\":{\"components\":{C:V,...},\"parent\":ENTITY,\"id\":ID}} spawns an entity, the last of
  `parent`'s children; without `parent`, a root; without `id` (16 hex digits), one drawn;
- {\"duplicate\":{\"id\":ENTITY,\"copies\":[ID,...]}} copies it and its descendants;
- {\"delete\":{\"id\":ENTITY}} despawns it and its descendants;
- {\"add\":{\"id\":ENTITY,\"component\":C,\"value\":V}} gives it C, as V or C's default;
- {\"remove\":{\"id\":ENTITY,\"component\":C}} takes C away;
- {\"set\":{\"id\":ENTITY,\"component\":C,\"path\":P,\"value\":V}} sets a field, as `set` does;
- {\"reparent\":{\"id\":ENTITY,\"parent\":ENTITY}} makes it the last of `parent`'s children, or a
  root for null, moving with it; `\"in_place\":true` keeps its place in the world;
- {\"unlink\":{\"id\":ENTITY}} unlinks a prefab's instance into entities of its own;
- {\"revert\":{\"id\":ENTITY,\"component\":C,\"path\":P}} sets a field of an instance's entity back
  to its prefab's.
Prints the ticks, the IDs its creates and duplicates spawned and, without `--play`, a `note`
whether the world as edited keeps the edit. It doesn't where it refused what the playing copy took,
as an edit of an entity the copy's code spawned: `not_kept` then says why. A kinematic platform:
  gg apply '[{\"create\":{\"components\":{\"Name\":\"Lift\",
    \"Transform\":{\"translation\":[5,1,0],\"scale\":[3,0.5,1]},
    \"RigidBody2D\":{\"body_type\":\"Kinematic\"},\"BoxCollider2D\":{}}}}]'
`gg scene save` then writes the world to its scene file.

While a project's game plays a copy of its world as edited, an edit passes through to that world
(`gg help play`). `--play` changes the copy alone, as its ticks do, for a test's setup: `stop`
drops it and a scene save leaves it out, and `undo` and `redo` step it in the copy alone. Where no
copy plays, it's any edit. Fails with `api.stopped` while the game is stopped.
",
            },
            Help {
                name: "save-prefab",
                usage: "save-prefab <ENTITY> [PATH]",
                summary: "Save an entity and its descendants as a new prefab, linked to it",
                details: "\
Writes the prefab and its ID file at PATH, in a folder under the asset root that its scan reaches,
made if missing, or in `prefabs` named after the entity, writing over nothing; and links ENTITY to
it as one edit, which `undo` unlinks, leaving the file. Its entities keep their IDs. While a copy
plays, it saves them as the world as edited has them. Prints the prefab's path and name. ENTITY is
an ID or a name, as `entity` takes it. The run that saves it has it loaded; a run started afresh has
it only where code loads it (`Context::add_prefab`) or a scene names it, as a script's spawn needs.
",
            },
            Help {
                name: "set",
                usage: "set [--play] <ENTITY> <COMPONENT>[.<PATH>] <VALUE>",
                summary: "Set a component's field, or the whole component, as one edit",
                details: "\
PATH is a field, such as `translation.x`; without one, VALUE is the whole component. It follows its
component's type and `.`, as `get` takes it, or comes as an argument of its own, empty for the
whole. VALUE is JSON, or else a string, shaped as `entity` shows values. ENTITY is an ID or a name.
`--play` changes the playing copy alone, as `apply`'s does: a test's setup, kept out of the world as
edited and its scene file. Without it, the answer's `note` says whether the world as edited keeps
the edit, as `apply`'s does. VALUE that starts as JSON does (`[`, `{`, `\"`, a digit, `-`, `true`,
`false` or `null`) must be JSON.
  gg set Player Player.speed 9
  gg set Player Transform translation '[0, 2, 0]'
  gg set --play Fight Fight.player_hp 0
",
            },
            Help {
                name: "undo",
                usage: "undo [--author <NAME>] [--force]",
                summary: "Undo gg's last edit, or author NAME's, printing it, or `null` if there's none",
                details: "\
An author is an MCP client's name, `gg`, a scene file's path, as `scenes/grid.ron`, or `inspector`,
the game's own Inspector. An undo that would change what another author set since is refused and
kept (`ops.overwrites`), naming them: undo theirs first, or `--force` it over theirs. What the
game's ticks changed refuses nothing.
",
            },
            Help {
                name: "redo",
                usage: "redo [--author <NAME>] [--force]",
                summary: "Redo the last edit gg, or NAME, undid",
                details: "Refused and forced like `undo`.\n",
            },
            Help {
                name: "edits",
                usage: "edits [--author <NAME>] [--last <N>]",
                summary: "Each author's edits, or NAME's: those to undo and those to redo",
                details: "\
The last N (20) of each, those `undo` and `redo` step first; `done_more` and `undone_more` count
the rest. A log keeps an author's last 1,000 edits.
",
            },
            Help {
                name: "logs",
                usage: "logs [<LEVEL>] [--code <CODE>] [--last <N>] [--follow]",
                summary: "Its log's last events at LEVEL (`warn`) and above",
                details: "\
Prints a line per event, as its JSON log has it, of the last N (200) of the 10,000 the game keeps;
with `--follow`, then each as it's logged, until the game ends. If events were skipped (dropped for
newer ones or over 1 MiB), a JSON warning (`gg.logs_missed`) naming `missed` goes to stderr. LEVEL is `error`, `warn`,
`info`, `debug` or `trace`, given alone or as `--level`. `--code` keeps only the events whose code
starts with CODE: `--code script.` for every script's error, `--code play.not_kept` for one code. A
game's own `info!` lines, such as a goal reached, need `gg logs info`. An agent can't hear the
game, but it logs each sound or music started, at `debug`: `Sound started` or `Music started`,
with `silent` where it has no output, as headless. Paused, as for the ticks `step` runs, none
starts.
",
            },
            Help {
                name: "system",
                usage: "system [--last <N>]",
                summary: "What the machine does as it runs: CPU, other processes, power, heat",
                details: "\
Prints the readings a thread of the game takes each second, so at most a second old, even while
frames hang: the first as it started (`start`), the latest (`now`), the last N (5) of the 300 it
keeps (`recent`), and all of them summed up (`run`). A reading has the CPUs' busy share, of them
all, 0 to 1; the game's share (`process_cpu`); the three busiest other processes; the load; memory;
the battery and low-power mode; macOS's thermal pressure, `nominal` to `sleeping`; Linux's sensors
in °C; and the GPU's busy share, with NVIDIA's temperature, clock and power. What an OS gives only
to root is left out: macOS and Windows give no temperature, and macOS only the user's own
processes, so `unlisted_cpu` is what root's, other users' and the kernel took. A game started with
`--no-system` reads nothing (`api.no_system`). Each run logs `engine.system` as it starts and ends,
the end's with the summary.
",
            },
            Help {
                name: "debug",
                usage: "debug [break <SCRIPT> [<LINE>...] | pause | continue | into | over | out]
                [--wait <SECONDS>]",
                summary: "Debug its Luau scripts: breakpoints, stepping, the stack and its locals",
                details: "\
Prints the debugger: where a script has stopped, with its stack and each function's locals and
upvalues; the pause or step under way; the breakpoints; and the scripts.
  break <SCRIPT> [<LINE>...]  Set SCRIPT's breakpoints, by its path from the project's root, such
                              as `scripts/spin.luau`, at each LINE or the next line with code, in
                              place of those it had; no LINE clears them
  pause                       Stop the next line a script runs
  continue                    From a stop, go on to the next
  into, over, out             From a stop, step
  --wait <SECONDS>            Wait up to SECONDS, at most 10, for a script to stop, if none has
A stopped script waits inside its tick, and the game with it. The commands but `debug`, `logs` and
`sessions` wait too, until `debug` has it go on. `gg run` doesn't take it for hung. A stop no
`debug` asks about for 2 minutes goes on, every breakpoint cleared, as its client may have ended
(`script.unattended`): ask `debug` meanwhile to keep it.
",
            },
            Help {
                name: "quit",
                usage: "quit",
                summary: "End it cleanly, as closing its window does, without asking",
                details: "\
With no game, as after a failed build, the `gg run` waiting for a change to rebuild it ends instead,
answering `{\"run\": PID}`, its process.
",
            },
            Help {
                name: "retry",
                usage: "retry",
                summary: "Send the last unanswered call that changed it again, done once",
                details: "\
A command that changes the game goes with a key. If no answer comes (`api.timeout`, `api.closed`),
the game may have taken it, and gg keeps it for that game: `retry` sends it again with that key,
and the game answers as it did rather than doing it again. The game's end forgets it. Fails with
`gg.no_retry` if none is kept; `api.forgotten`, doing nothing, if the game no longer keeps its
answer, having answered 64 keyed calls since; and `gg.no_keys` for a game of an older engine, which
ignores keys.
",
            },
            Help {
                name: "call",
                usage: "call <METHOD> [<PARAMS>]",
                summary: "Send METHOD with PARAMS, as JSON, and print what it answers",
                details: "",
            },
        ],
    ),
    (
        "Make art",
        &[Help {
            name: "art",
            usage: "art up [N] [--tag NAME] | art ls | art down [PORT...]
                art run [FILE.py] [--code CODE] [--args JSON] [--port P] [--timeout S] [--keep]
                art look [NAME]
                art bake MODEL... --sheet PATH --look NAME [--tile M] [--directions N]
                    [--gutter PX] [--columns N] [--no-shadow]
                art lint MODEL...
                art status [RECIPE...] | art build [RECIPE...] [--force] [--timeout S]
                art craft APP tools | commands [FILTER] | call TOOL [JSON] | run STEPS.json
                    [--images DIR] [--timeout S]
                art pixel [PICTURE...] [--sheet PATH] [--alpha N|none] [--colors N]
                    [--outline #RRGGBB] [--normals N] [--inexact]",
            summary: "Make art: run code in headless Blenders and Craft apps, bake sprites, make \
                      pixel art, build recipes",
            details: "  up [N]      Start N workers (1): Blenders without windows, reading none of the user's
              settings, that run code sent to them. They run on until `art down`
  ls          The workers: port, pid, Blender's version, log, and `idle` or `busy`
  down        Stop the workers on these ports, or every one, killing one that doesn't quit in
              10 s; never a process the OS gave a worker's pid since
  run         Run FILE.py, or CODE, inside Blender with `bpy`, `gg` (the engine's tools/blender
              library) and `args` (--args' object) in scope, and print what it sets `result` to,
              with what it printed. On the worker on --port, else an idle one, else on one
              started for the run and stopped after it, unless --keep. Blender's data persists
              between runs on a worker; Python's globals don't. --timeout: seconds (3600)
  look        The look NAME, or every look: the project's `looks/NAME.ron`, else a built-in one
              (`iso`, `oblique`), with its camera's rotation and where a metre along each axis
              lands on screen
  bake        Draw glTF models into sprite sheets in look NAME, with the cooker of the engine the
              project builds with: PATH.png of colors, PATH.normal.png, PATH.surface.png, and
              PATH.shadow.png, PATH.glow.png (emissive materials) and PATH.tint.png (materials
              named `..._tint`) where they apply. PATH.sheet describes them. A model is a column
              of a cell per direction, every cell framed alike: round the models' origin, or
              --tile M, a square of ground M metres a side that tiles. --gutter repeats each
              cell's edge PX pixels round it; --columns wraps models into rows
  lint        What in each glTF model the engine or the baker would read wrongly: errors and
              warnings, with the triangles it draws and its bounds
  status      Each recipe, `art/NAME.art` beside the project's manifest, and its state: fresh,
              unbuilt, stale (the files that changed), missing or edited (outputs changed since
              it built them). Reads only the files and their stamps, `art/NAME.stamp`
  build       Build those recipes, or every one that isn't fresh: run its script in a worker
              (an idle one, else one started for the build), lint the models it writes, bake its
              sheets, run its Craft steps, make its pixel art, then stamp it. --force builds
              fresh ones, and overwrites edited outputs. Under `gg run`, a recipe builds as it or
              a file it reads is saved
  craft       Work in a headless session of Craft APP: photocraft, vectorcraft or anicraft. It
              reads the project's art/ and asset root and writes only under the asset root;
              outside a project, the current folder. `tools` lists its tools; `commands` its
              engine's commands with their parameters, those holding FILTER; `call` runs one
              tool; `run` runs STEPS.json, an array of {\"tool\", \"args\"}, in one session,
              where `{assets}` and `{art}` in strings are those folders' absolute paths. Images
              a tool gives are saved in --images DIR (the state folder's `craft`) and named.
              --timeout: seconds each answer may take (300)
  pixel       Make PICTUREs, and the sheets at --sheet PATH, pixel art, in place: alpha 0 or
              255 at --alpha (128; `none` leaves it), one palette of --colors fitted in OKLab,
              an --outline inside the silhouette, a sheet's normals cut to --normals directions.
              A sheet's normal and surface maps take its colors' alpha. Their ID files say
              `exact`, so packages keep them as RGBA8 rather than BC7, unless --inexact
Blender is GG_BLENDER, else the OS's usual install, else `blender` on the PATH; version 5.3 or
later. A Craft app's command-line tool is GG_PHOTOCRAFT, GG_VECTORCRAFT or GG_ANICRAFT, else the
one `gg setup` installed. Workers' records and logs are in the user's GGEngine folder, under
`art`. A recipe is RON: `blender: Some((script, args, writes, uses))`, `bake: Some((models,
sheet, look, frame, directions, gutter, columns, shadow))`, `craft: Some((app, steps, writes,
uses))` and `pixel: Some((pictures, alpha, colors, outline, normals, exact))`, run in that
order; ARCHITECTURE.md's Art says more.
",
        }],
    ),
    (
        "Serve agents",
        &[Help {
            name: "mcp",
            usage: "mcp",
            summary: "Serve the tool API to an agent that speaks MCP, on stdin and stdout",
            details: "\
A tool for each command that talks to a game but `quit`, `call`, `logs --follow`, and `capture`'s
and `snapshot`'s PATHs; and `help`, which answers a tool's command's help, as tools' descriptions
are kept short. Its `capture` answers the PNG's path, and with `inline` the PNG; `scene`'s
and `save-prefab`'s paths are from the game's asset root. Each call reaches the game the options
choose, kept to what `--grant` grants, as the agent: its MCP client's name authors its edits.
`art` runs Python as the user, so `--grant` refuses it (`api.ungranted`). Calls run side by side,
so a long `wait` holds up no other; one the client cancels goes unanswered.
`wait` and `rebuild` wait 50 s unless given `timeout_s`, under the minute clients give a call.
",
        }],
    ),
];

fn overview() -> String {
    let mut text = OVERVIEW.to_owned() + "\n";
    for (group, commands) in COMMANDS {
        text += &format!("{group}:\n");
        for help in commands.iter() {
            text += &format!("  {:<12} {}\n", help.name, help.summary);
        }
    }
    text + "\n" + OPTIONS.trim_end()
}

/// The help of command `name`.
///
/// Fails with `gg.args` for an unknown name, and the failure names the known ones.
fn section(name: &str) -> Result<String, Failure> {
    let all = COMMANDS.iter().flat_map(|(_, commands)| commands.iter());
    let Some(help) = all.clone().find(|help| help.name == name) else {
        let known: Vec<String> = all.map(|help| format!("`{}`", help.name)).collect();
        return Err(bad(format!(
            "there's no command `{name}`: it's one of {}",
            known.join(", ")
        )));
    };
    let mut text = format!("Usage: gg {}\n\n{}.", help.usage, help.summary);
    if !help.details.is_empty() {
        text += "\n\n";
        text += help.details.trim_end();
    }
    Ok(text)
}

/// The project gg works in.
///
/// It holds the project's absolute manifest path, whose directory is where cargo runs, and its
/// game.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Scope {
    pub(crate) manifest: PathBuf,
    pub(crate) game: String,
}

impl Scope {
    pub(crate) fn dir(&self) -> &Path {
        self.manifest.parent().unwrap_or(Path::new("."))
    }
}

enum Command {
    Help(String),
    Run(Run),
    Check(Check),
    Ship(Ship),
    Fetch(Scope),
    Setup,
    Gates(gates::Gates),
    Art(art::Art),
    UiCheck(ui::Check),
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

fn main() -> ExitCode {
    // When gg runs as rustc's wrapper or linker for a patch or its base build, it does nothing else.
    if let Some(wrapped) = hotpatch::wrap_rustc() {
        return wrapped;
    }
    if let Some(linked) = hotpatch::link() {
        return linked;
    }
    let args: Result<Vec<String>, _> = std::env::args_os()
        .skip(1)
        .map(|arg| arg.into_string())
        .collect();
    let args = args.map_err(|arg| bad(format!("{arg:?} isn't valid Unicode")));
    let command = match args.and_then(|args| parse(&args)) {
        Ok(command) => command,
        Err(failure) => {
            report(&failure);
            // Bad arguments exit 2; an unreadable manifest, 1.
            return ExitCode::from(if failure.code == codes::GG_ARGS.as_str() {
                2
            } else {
                1
            });
        }
    };
    let done = match command {
        Command::Help(text) => {
            print(&text);
            Ok(true)
        }
        Command::Run(run) => run::run(&run),
        Command::Check(check) => run::check(&check),
        Command::Ship(ship) => ship::ship(&ship).map(|()| true),
        Command::Fetch(scope) => fetch::fetch(&scope).map(|()| true),
        Command::Setup => setup::setup().map(|()| true),
        Command::Gates(asked) => gates::gates(asked),
        Command::Art(asked) => art::art(&asked).map(|done| {
            print(&done.to_string());
            true
        }),
        Command::UiCheck(asked) => ui::check(&asked).map(|checked| {
            checked.lines().for_each(|line| print(&line));
            checked.passed()
        }),
        Command::New(name, engine) => new::new(&name, engine.as_ref()).map(|()| true),
        Command::Sessions(project) => game::sessions(project.as_deref()).map(|sessions| {
            print(&sessions.to_string());
            // A game built with another CARGO_TARGET_DIR wrote its session file elsewhere.
            let none = sessions.as_array().is_some_and(Vec::is_empty);
            if let Ok(targets) = game::targets(project.as_deref())
                && none
            {
                let message = format!(
                    "gg found no session file under {}; a game built with another \
                     CARGO_TARGET_DIR is under that directory: set it for gg too",
                    game::listed(&targets)
                );
                warn(codes::GG_NO_SESSIONS, &message, &targets[0]);
            }
            true
        }),
        Command::Logs(pick, asked) => game::logs(&pick, &asked).map(|()| true),
        Command::Call {
            pick,
            method,
            params,
            shown,
        } => game::call(&pick, &method, params).map(|result| {
            print(&shown.of(result.get()));
            true
        }),
        Command::Capture {
            pick,
            params,
            view_modes,
        } => game::captures(&pick, params, &view_modes).map(|taken| {
            print(&game::joined(&taken));
            true
        }),
        Command::Pixel { pick, at, own } => pixel::run(&pick, at, own).map(|read| {
            print(&read.to_string());
            true
        }),
        Command::Mcp(pick) => mcp::serve(pick).map(|()| true),
        Command::LuauTypes { pick, manifest } => game::connect(&pick)
            .and_then(|mut client| luau::write(&mut client, &manifest))
            .map(|written| {
                print(&written.to_string());
                true
            }),
        Command::Retry(pick) => game::retry(&pick).map(|result| {
            print(result.get());
            true
        }),
        Command::Wait(pick, timeout) => runs::wait(&pick, timeout).map(|told| {
            print(&told.to_string());
            true
        }),
        Command::Rebuild {
            pick,
            timeout,
            fresh,
            discard,
        } => runs::rebuild(&pick, timeout, fresh, discard).map(|told| {
            print(&told.to_string());
            true
        }),
        Command::Hold {
            pick,
            timeout,
            release,
        } => runs::hold(&pick, release, timeout).map(|told| {
            print(&told.to_string());
            true
        }),
    };
    match done {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(failure) => {
            report(&failure);
            ExitCode::FAILURE
        }
    }
}

/// Prints `line`, and ignores a closed stdout, such as under `| head`.
fn print(line: &str) {
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stdout, as when piped into head, leaves nowhere to print"
    )]
    let _ = writeln!(std::io::stdout().lock(), "{line}");
}

fn report(failure: &Failure) {
    let error = json!({"error": failure});
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stderr leaves nowhere to report to"
    )]
    let _ = writeln!(std::io::stderr().lock(), "{error}");
}

fn warn(code: Code, message: &str, path: &Path) {
    let code = code.as_str();
    let warning = json!({"warning": {"code": code, "message": message, "path": path}});
    #[expect(
        clippy::let_underscore_must_use,
        reason = "a closed stderr leaves nowhere to report to"
    )]
    let _ = writeln!(std::io::stderr().lock(), "{warning}");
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

fn bad(message: String) -> Failure {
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
const VALUED: [&str; 58] = [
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
    "--peers",
    "--author",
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
    "--args",
    "--port",
    "--tag",
    "--sheet",
    "--look",
    "--tile",
    "--directions",
    "--gutter",
    "--columns",
    "--images",
    "--alpha",
    "--colors",
    "--outline",
    "--normals",
];

/// The arguments after a command's name. What follows `--` is for the game.
#[derive(Default)]
struct Parsed {
    positional: Vec<String>,
    flags: Vec<(String, Option<String>)>,
    rest: Vec<String>,
}

impl Parsed {
    fn new(args: &[String]) -> Result<Self, Failure> {
        let mut parsed = Self::default();
        let mut args = args.iter();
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
            parsed.flags.push((name, value));
        }
        Ok(parsed)
    }

    fn switch(&mut self, name: &str) -> bool {
        self.take(name).is_some()
    }

    fn value(&mut self, name: &str) -> Option<String> {
        self.take(name).flatten()
    }

    fn values(&mut self, name: &str) -> Vec<String> {
        std::iter::from_fn(|| self.take(name)).flatten().collect()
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
        Ok(Pick {
            pid: self
                .value("--pid")
                .map(|pid| pid.parse())
                .transpose()
                .map_err(|_| bad("`--pid` takes a process's ID, a whole number".to_owned()))?,
            app: self.value("--app"),
            timeout: self.seconds("--timeout", 30)?,
            client: "gg".to_owned(),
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
    fn scope(&mut self) -> Result<Option<Scope>, Failure> {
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

    fn positional(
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

    fn finish(self, command: &str) -> Result<(), Failure> {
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
const NO_PARAMETERS: [&str; 10] = [
    "status", "pause", "resume", "play", "stop", "hash", "cells", "ui", "images", "actions",
];

/// Parses gg's arguments into a command.
///
/// Fails with `gg.args` for arguments that aren't a command's, and like `Parsed::scope` does.
fn parse(args: &[String]) -> Result<Command, Failure> {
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
        "wait" | "rebuild" | "hold" | "release" | "step" | "scene" | "snapshot" => {
            control_args(name, &mut parsed)?
        }
        "input" | "press" | "capture" | "frames" | "viewport" | "overlays" | "pick" | "cast"
        | "world-to-screen" | "pixel" => view_args(name, &mut parsed)?,
        "sessions" | "logs" | "system" | "entities" | "assets" | "entity" | "get"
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
            parsed.positional(0, 0, "gates [--tests] [--locked]")?;
            Command::Gates(gates::Gates {
                tests: parsed.switch("--tests"),
                locked: parsed.switch("--locked"),
            })
        }
        "art" => Command::Art(art::parse(&mut parsed)?),
        "ui" => ui_args(&mut parsed)?,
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
enum Shown {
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
    fn of(self, answer: &str) -> String {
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

/// The note on such an answer where the world as edited refused the edit (`not_kept`).
///
/// The edit then holds only in the playing copy, as an entity its code spawned does.
const NOT_KEPT: &str = "the playing copy alone took this edit, and the world as edited refused \
                        it, as `not_kept` says: `gg stop` drops it, and `gg scene save` leaves it \
                        out";

/// `answer`, an `apply`'s, with a field `note`: [`KEPT`], or [`NOT_KEPT`] where it has
/// `not_kept`. An answer that isn't an object stays as it is.
fn edit_noted(answer: &str) -> String {
    let Ok(Value::Object(mut fields)) = serde_json::from_str::<Value>(answer) else {
        return answer.to_owned();
    };
    let kept = fields.get("not_kept").is_none_or(Value::is_null);
    let note = if kept { KEPT } else { NOT_KEPT };
    fields.insert("note".to_owned(), json!(note));
    Value::Object(fields).to_string()
}

/// An `apply` of `params`, noted whether the world as edited keeps it ([`edit_noted`]), unless it
/// changes only the playing copy.
fn edit(parsed: &mut Parsed, params: Value) -> Result<Command, Failure> {
    let shown = match params.get("play") {
        None => Shown::Kept,
        Some(_) => Shown::Whole,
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
                && let Some(flag) = ["--host", "--join", "--relay", "--code", "--key", "--record"]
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
        "wait" => {
            parsed.positional(0, 0, "wait [--timeout <SECONDS>]")?;
            let timeout = parsed.seconds("--timeout", 300)?;
            Command::Wait(parsed.pick()?, timeout)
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
            call(parsed, "step", json!({"ticks": ticks}))?
        }
        "scene" => {
            let usage = "scene open <PATH> [--discard] | scene save [PATH] | scene new [--discard]";
            let given = parsed.positional(1, 2, usage)?;
            let params = match (given[0].as_str(), given.get(1)) {
                ("open", Some(path)) => {
                    let discard = parsed.switch("--discard");
                    json!({"action": "open", "path": absolute(path)?, "discard": discard})
                }
                ("save", None) => json!({"action": "save"}),
                ("save", Some(path)) => json!({"action": "save", "path": absolute(path)?}),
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
                         [--most-side <N>] [PATH]";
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
            let given = parsed.positional(0, 2, "cast [<X> <Y>] [--exclude <ENTITY>]")?;
            let coordinate = |given: &str| number("cast", "a pixel's X and Y", given);
            let at = match &given[..] {
                [] => None,
                [x, y] => Some([coordinate(x)?, coordinate(y)?]),
                _ => {
                    let what = "`gg cast` takes a pixel's X and Y, both or neither";
                    return Err(bad(what.to_owned()));
                }
            };
            let exclude = parsed.value("--exclude");
            let cast = serde_json::to_value(gg_api::Cast { at, exclude }).expect("JSON");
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
            let given = parsed.values("--fields");
            let fields = (given.iter().flat_map(|fields| fields.split(',')))
                .map(|field| field.trim().to_owned())
                .filter(|field| !field.is_empty())
                .collect();
            let roots = parsed.switch("--roots");
            let parent = parsed.value("--parent");
            if roots && parent.is_some() {
                return Err(bad(
                    "`--roots` lists roots, which have no `--parent`".to_owned()
                ));
            }
            let entities = gg_api::Entities {
                with,
                skip,
                take,
                fields,
                roots,
                parent,
                name: parsed.value("--name"),
            };
            let children = parsed.number("--children", game::MOST_CHILDREN)?;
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
            shown_as(parsed, "entity", json!({"id": id}), Shown::Entity(children))?
        }
        "get" => {
            let mut given = parsed.positional(2, 3, "get <ENTITY> <COMPONENT>[.<PATH>]")?;
            let path = if given.len() == 3 {
                given.remove(2)
            } else {
                String::new()
            };
            let (id, component) = (given.remove(0), given.remove(0));
            call(
                parsed,
                "get",
                json!({"id": id, "component": component, "path": path}),
            )?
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

fn mcp_args(parsed: &mut Parsed) -> Result<Command, Failure> {
    parsed.positional(0, 0, "mcp")?;
    // The MCP client's name replaces `mcp` once the client says it.
    let pick = parsed.pick()?;
    Ok(Command::Mcp(Pick {
        client: "mcp".to_owned(),
        ..pick
    }))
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
    }

    #[test]
    fn viewports_help_names_every_pass() {
        let viewport = section("viewport").expect("a `viewport` section");
        for pass in gg_api::Pass::ALL {
            let name = serde_json::to_value(pass).expect("a name");
            let name = name.as_str().expect("a string");
            assert!(viewport.contains(&format!("`{name}`")), "{name}");
        }
    }

    #[test]
    fn the_help_names_every_part_of_shading() {
        let capture = section("capture").expect("a `capture` section");
        let pixel = section("pixel").expect("a `pixel` section");
        for name in gg_api::pixel::SHADING {
            for help in [&capture, &pixel] {
                assert!(help.contains(&format!("`{name}`")), "{name}: {help}");
            }
        }
    }

    /// Each code `gg help` names is one that a `codes.rs` gg builds with declares, or one of
    /// `ELSEWHERE`'s. So the help can't name a code gg's crates no longer have.
    #[test]
    fn the_help_names_declared_codes() {
        // The engine's codes, which gg doesn't build with, and names shaped like codes.
        const ELSEWHERE: [&str; 29] = [
            "api.forgotten",
            "api.no_action",
            "api.no_system",
            "api.stopped",
            "api.unseen",
            "asset.no_font",
            "asset.no_sound",
            "asset.no_texture",
            "asset.outside_root",
            "engine.no_root",
            "ops.overwrites",
            "scene.applied",
            "script.error",
            "script.unattended",
            "snapshot.changed",
            "ui.ambiguous_node",
            "ui.covered",
            "ui.disabled",
            "ui.hidden",
            "ui.no_input",
            "ui.no_ui",
            "about.toml",
            "actions.ron",
            "clippy.toml",
            "env.ps1",
            "env.sh",
            "fetch.ron",
            "project.ron",
            "translation.x",
        ];
        let mut help = overview();
        for command in COMMANDS.iter().flat_map(|(_, commands)| commands.iter()) {
            help += &section(command.name).expect("a section");
        }
        let alls = [
            codes::ALL,
            gg_api::codes::ALL,
            gg_art::codes::ALL,
            gg_core::codes::ALL,
            gg_ui::codes::ALL,
        ];
        let declared = |name: &str| {
            alls.iter()
                .flat_map(|all| all.iter())
                .any(|&(code, _)| code == name)
        };
        let named: Vec<&str> = (help.split('`').skip(1).step_by(2))
            .filter(|&name| gg_diag::is_code(name))
            .collect();
        for name in &named {
            assert!(
                declared(name) || ELSEWHERE.contains(name),
                "`gg help` names `{name}`, which no `codes.rs` gg builds with declares"
            );
        }
        for name in ELSEWHERE {
            assert!(named.contains(&name), "`gg help` no longer names `{name}`");
        }
    }

    #[test]
    fn help_lists_each_command_and_prints_its_section() {
        let Ok(Command::Help(overview)) = parsed(&[]) else {
            panic!("help");
        };
        assert!(matches!(parsed(&["help"]), Ok(Command::Help(listed)) if listed == overview));
        for help in COMMANDS.iter().flat_map(|(_, commands)| commands.iter()) {
            let name = help.name;
            let listed = format!("  {name} ");
            let shown = overview.lines().any(|line| line.starts_with(&listed));
            assert!(shown, "{name}");
            let refused = parsed(&[name]).err().map(|failure| failure.message);
            let unknown = refused.is_some_and(|message| message.contains("there's no command"));
            assert!(!unknown, "{name}");
            for args in [["help", name], ["--help", name], [name, "--help"]] {
                let Ok(Command::Help(text)) = parsed(&args) else {
                    panic!("{args:?}");
                };
                assert!(text.starts_with(&format!("Usage: gg {name}")), "{text}");
                assert!(text.contains(help.summary), "{text}");
                assert!(text.contains(help.details.trim_end()), "{text}");
            }
        }
        let game_help = parsed(&["run", "sandbox", "--", "--help"]);
        assert!(
            !matches!(game_help, Ok(Command::Help(_))),
            "the game's own `--help`"
        );
        let refused = parsed(&["help", "nonsense"]).err().expect("refused");
        assert_eq!(refused.code, codes::GG_ARGS.as_str());
        for named in ["`nonsense`", "`run`", "`save-prefab`", "`gg help`"] {
            assert!(refused.message.contains(named), "{}", refused.message);
        }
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
        let Ok(Command::Call { params, .. }) = parsed(&[
            "entities", "--with", "Sprite", "--take", "5", "--app", "Sandbox",
        ]) else {
            panic!("a call");
        };
        assert_eq!(params, json!({"with": "Sprite", "skip": 0, "take": 5}));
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
        // An edit the world as edited refused is noted so.
        let refused = json!({"ticks": 3, "entities": [], "not_kept": {
            "code": "play.not_kept", "message": "refused"}});
        let answer: Value =
            serde_json::from_str(&Shown::Kept.of(&refused.to_string())).expect("JSON");
        assert_eq!(answer["note"], NOT_KEPT);
        assert_eq!(answer["not_kept"], refused["not_kept"]);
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
                json!({"with": null, "skip": 0, "take": 100, "roots": true, "name": "wall"}),
            ),
            (
                &["entities", "--parent", "Level", "--children", "4"],
                json!({"with": null, "skip": 0, "take": 100, "parent": "Level"}),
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
                tests: true,
                locked: true
            }
        );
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
            &["snapshot", "a", "b"],
            &["snapshot", "--own"],
            &["scene"],
            &["scene", "open"],
            &["scene", "close"],
            &["scene", "new", "a.ron"],
            &["scene", "save", "--discard"],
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
            &["ship", "a", "--", "--headless"],
            &["gates", "now"],
            &["gates", "--tests=yes"],
            &["gates", "--locked=yes"],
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
        let commands: [&[&str]; 29] = [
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
