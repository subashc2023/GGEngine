//! `gg help`: overview text and per-command reference sections.

use gg_api::Failure;

use crate::cli::bad;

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
  --agent <NAME>       Use this name for edits, waits and retries. Defaults to GG_AGENT, else
                       `gg` in a shell or a name per MCP session. Names take 1 to 64 bytes of
                       letters, digits, `-`, `_` or `.`. `editor` and `inspector` are reserved.
  --timeout <SECONDS>  How long to wait for its answer (30)
  --grant <LIST>       Keep the connection to these capabilities, not all: as `read,view`, which
                       the API's `hello` takes. `rebuild`, `hold` and `release` need `patch`;
                       `rebuild --fresh --discard` needs `scene` too; `quit` of a run without a
                       game needs `quit` (else `api.ungranted`)
Option for every command but `new`:
  --project <PATH>     Work in this project, by its directory or its `project.ron`

Each result is a line of JSON on stdout, but `api`'s, `render-lab`'s and `help`'s, which are text; an error, {\"error\":{\"code\":...,\"message\":...}} on stderr,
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
                        Unless the tool wrote a line `discard` first, gg keeps unsaved edits in a
                        separate snapshot (`kept`)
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

A crash or hang restarts the game from its last snapshot. After a rebuild each peer holds
its frame at its final save until all are ready to quit (`rebuilt`). A failed save leaves the
games running (`rebuild_failed`). Fix the write error and ask for `gg rebuild` again.
A game that ends before its first snapshot waits
for a rebuild (`waiting`); one that refuses its snapshot starts afresh (`refused`). So does a
rebuild `gg rebuild --fresh` asks for. `snapshot_failed` says why one fails; a game that hasn't
ticked since it started refuses one, and the next is asked for quietly. Pauses and stops last across
restarts, as does the world as edited a project's game plays a copy of (`gg help play`).
Local restarts keep undo and redo (`gg help undo`). A layer's own fields and
statics start over, and what `input` held down is up. Threads a layer started itself run their old
code through a restart in place until they end. A value the code put in a component, as a shot's
speed in its velocity, keeps the old constant's. A field a rebuild or restart in place adds takes
its default, the game warning `snapshot.changed`. A layer's `load` makes its assets; its `attach`,
which a restart skips, builds the world. If `load` reorders assets, a local restart matches each
draw by its mesh name, shader path and types. It warns `snapshot.changed` and skips draws it
can't match safely, including those whose parameters may refer to changed texture slots.

`run` ends as the game comes to its own end (its window closes, `quit` asks or its frames run out),
whatever its status; as a game that never served the API ends; and, with restarts off
(`--snapshot 0`, or `--record`, `--replay` or `--no-api` in ARGS), as the game ends at all. While it
waits with no game, as after a failed build, `gg quit` ends it (`quit`), and it keeps unsaved edits
in a separate snapshot (`kept`). A killed run leaves its last snapshot. If that holds unsaved
edits, or a scene whose file no longer loads, as after a prefab's file changed, the next run keeps
it in place of the one a killed run left before. A run given no
`--restore` lists every snapshot kept (`recoverable`), newest first. `-- --restore PATH` takes just
that one.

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
- an ordinary function body edit in PACKAGE's modules patches between ticks: `patched`
  with `build_ms`, `apply_ms` and `saved_ms` (from the save), or `patch_failed` with rustc's
  errors, the game running on. On macOS gg builds patches itself, from what the build recorded,
  reading the executable's symbols once a build; elsewhere, or with `GG_DX_PATCHES=1`, `dx tools
  hotpatch` builds each;
- so is a function added, removed or re-signed, free or an inherent impl's: not a `const fn`,
  `main`, one of another ABI, one given an attribute that may add code (a macro's, `#[no_mangle]`)
  or one declaring items, or holding a macro that may;
- so is a changed `use` whose names only its module's function bodies use, but for a `pub use` or a
  glob's;
- so is an edit to a `const`'s value that only function bodies use, rustc copying it into them.
  Values the code already put in components keep the old one;
- any other change to PACKAGE's modules is a patch with which the game restarts in place, if its
  app names its function (`App::hot`) and it runs alone or as lockstep peers (`restarted`, or
  `restart_failed`): any
  change outside function bodies, as a new type, `const`, field, module or trait impl's method; a
  change to a type, even one declared in a body; one to a macro in a body that may declare items,
  any but those known not to, as `println!` and tracing's; one to code run as the game started (a
  layer's `load`, `restored` and `ticks`, the app's function, and the functions they reach);
  a change to code a saved function pointer or the game's own trait object may call;
  a change that may affect a closure, future or `impl Trait` result's layout;
  an edit to a `const` a type, a `const fn` or that code uses, or to a `use` of a name used outside
  function bodies, by that code or by another module through it. The game snapshots its world, ends its layers, applies the patch, builds
  itself again with it and restores the snapshot, keeping its process, window and connections:
  `restarted` gives `build_ms`, `restart_ms`, `saved_ms` and the game's stages. Peers restart
  before the same tick, which the host picks, each into its own snapshot, keeping the session;
  `restarted` comes once a peer, and the run's outcome once, its `restart_ms` the slower's. Rollback
  peers rebuild, as either may have run past that tick on predictions. While a
  game's window is minimized, in a session whose ticks go on too, the restart waits until the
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
`run` follows calls by name across PACKAGE's modules and local macros. `Game::new` and `Self::new`
name the method, `x.fire()` any method `fire`. A possible call at startup counts even when the same
name occurs in a tick. A layer's and ticker's ordinary methods patch because the engine calls
them through the patch table. A function taken as a value may outlive a patch, so changing it
restarts the game even if it also has direct callers. An unfamiliar macro can keep a function
it appears to call.

Each patch library stays loaded for the life of its process. If the next edit would take the
run past 256 libraries, `run` rebuilds and restarts from a snapshot. Each peer counts separately.
Restarts in place count too. The switch waits while a peer is minimized or waiting for the user.

For game modules and embedded files up to 1 MiB, `run` also checks the bytes. If an edit keeps
or backdates the file's modification time, `saved_ms` counts from when `run` saw it.

A game waiting for a rebuild gets one at any change. A restarted one gets the edits since its
build patched in at once. An unanswered patch (`patch_unanswered`) is sent again with every edit
since the build. The game logs failures as warnings too: `gg.patch_failed`, `gg.rebuild_failed`. Once the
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

The game uses the engine's default log filter, ignoring RUST_LOG so it can't hide errors. A check
passes only on a clean exit with no errors and one complete new log with frame times. The reply
names the binary (`bin`), process (`pid`) and `log`. A missing or incomplete log sets `log_issue`.
Compare `requested_frames` with `frames` in `perf` if the game ended early.
",
            },
            Help {
                name: "ship",
                usage: "ship [PACKAGE] [--developer-id SHA1 [--notarize PROFILE]]",
                summary: "Build the game as it ships, with its cooked package, in `ship/PACKAGE`",
                details: "\
Builds PACKAGE (the project's game by default) without `dev`, in the shipping profile, and cooks its
project, with the cooker of the engine it builds against, into its package beside its executable.
Lays them out in `ship/PACKAGE` in the target directory, emptied first, named for the game with
PACKAGE capitalized (`Shards.exe`, `Shards.ggpk`), with NOTICES.txt: the project's CREDITS.txt and
the licenses of the crates it's built from, which cargo-about 0.9.2 writes from about.toml before
the build. That file's `accepted` must name each license, the game's own too (`gg.notices`).
- Windows: side by side, with the Visual C++ runtime from Visual Studio's redist (`gg.no_redist`).
  Signed with signtool (`gg.sign`) by the certificate whose thumbprint `GG_SIGN_CERT` gives,
  timestamped by `GG_SIGN_TIMESTAMP`'s server (DigiCert's by default). Unsigned, it warns
  `gg.unsigned`: SmartScreen warns each player who downloads it.
- Linux: side by side; GPUs' drivers install the Vulkan loader.
- macOS: an app bundle (`Shards.app`) with the project's icon, loader and KosmicKrisp. Set
  `VULKAN_SDK` to the `macOS` folder of Vulkan SDK 1.4.370.0 or later (`gg.no_sdk`, `gg.sdk_version`).
  The default ad hoc signature is for local testing. For distribution, use both options below.
  - `--developer-id SHA1` signs the libraries and app with hardened runtime and secure timestamps.
    Use the 40-digit fingerprint for Developer ID Application in `security find-identity -v -p codesigning`.
  - `--notarize PROFILE` uploads the signed app to Apple. Store credentials once with
    `xcrun notarytool store-credentials PROFILE`. Pass only the Keychain profile name to gg.
    gg waits for acceptance, staples the ticket to the app and checks it for distribution (`gg.sign`).
    `notarized` gives the submission ID for `xcrun notarytool log ID --keychain-profile PROFILE`.
Symbols go in `ship-symbols/PACKAGE-symbols`, with build.txt naming the build (`gg.symbols`): the PDB on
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
                usage: "gates [--tests [--quick] | --hardware [--windowed]] [--locked]",
                summary: "Run the engine's seven gates, the test binaries at once",
                details: "\
Runs the gates AGENTS.md lists, in the engine's workspace: fmt and the four clippy runs one after
another, cargo's output on stderr; then builds every test binary and runs them across the CPU's
cores, sharding gg-renderer's GPU tests four ways, while the docs build and the doc-tests run. Then
it runs the tests that wait on the clock alone: gg-engine's `net::` tests and client-driven runs,
and the editor's thumbnail test. On a Mac, whose GPU can go down under several processes, those that
draw take turns, with other runs' too. Gives the same verdicts as the seven commands in about a
third of the time (`gg.gates` outside the engine's workspace).
  --tests     Build and run the test binaries and doc-tests alone
  --quick     With --tests, leave out the showcase's tests and the doc-tests, as CI does at each push
  --hardware  Run only Vulkan device checks and the engine's headless frame allocation test.
              Checks uploads, compute, HDR, asset reload, picking, meshlets, tracing, lighting
              and low memory under synchronization validation. Requires Vulkan 1.4 and the
              Khronos validation layer. Ignores GG_SKIP_GPU_TESTS.
  --windowed  With --hardware, also check frame allocations in a window. Disconnect gamepads
              first and move the mouse over the window. Avoid pressing keys on Windows.
  --locked    Pass `--locked` to cargo
Prints a line per gate, `gate` with `passed` and `seconds`; a line per test binary as it ends,
`tests` with its counts, and for one that failed, the tests that did (`failures`) and its `log`,
in the target directory's `gg/gates`; then one for them all, `gates` as `passed` or `failed`, with
the tests' counts. With --hardware each line names its log in `gg/hardware` and lists skipped
paths. Each GPU check must pass on at least one path.
Each run names its own logs in the verdict. Each folder keeps four completed runs and the last
verdict in latest.json. All gates ignore GG_UPDATE_REFERENCES. Use cargo test to update references.
",
            },
            Help {
                name: "render-lab",
                usage: "render-lab [--scene <NAME>]... [--view <NAME>] [--parts] [--check | --update]
                [--paths <N>] [--size <W>x<H>] [--references <DIR>] [--fresh] [--game <EXE>]
       render-lab --time [--against <EXE>] [--scene <NAME>]... [--view <NAME>] [--check | --update]",
                summary: "Score how far the realtime raster is from the path tracer, view by view",
                details: "\
Runs the game that keeps a `render_lab.scores` beside its manifest, the showcase in the engine's
workspace, which names the lab's scenes and holds their baseline. Builds its release build, runs it
headless and paused, and captures each view's light twice, unrounded and before anything a camera
adds: as the raster draws it 480 frames after a cut, 8 s of them at 60 a second, and as paths traced
find it. Between the two, the view stands still until 1,920 frames after the cut, for `flicker`,
`crawl` and `settles`. Then it plays the views that `render_lab.played` names. Prints tables and writes
a page of the pictures, index.html in the target directory's `render-lab` (`gg.render_lab` if it
can't; the game's output is in game.log there).

Draws three views at once, and one on a Mac, whose GPU can go down under several: there it waits for
other processes' GPU tests and labs, and they for it. Kills its games and fails at the first
`gpu.slow_wait`, `gpu.hang` or `gpu.device_lost` in game.log (`gg.render_lab`).

A scene's views are its entities with a `View`, whose `order` keys 1 to 9, 0 and then V pick, as in
the showcase. A scene without any is one view.

Traced light is kept with its first 4 paths a pixel, which each run traces again. Paths are seeded by
their numbers, so while those come out as they were, the rest would too, and the light kept is
used. Once they don't, whatever changed it, the view is traced anew. The light kept stays, for the
build that finds it again.

  --scene NAME      Score this scene of the game's, not the lab's own. Repeat it, or separate names
                    with commas. The lab's scenes whose fetched models aren't here are skipped,
                    but by --check
  --view NAME       Score only the views of this name
  --paths N         Trace N paths a pixel (4096)
  --size WxH        Draw at this size (1280x720), which the baseline's scores are of
  --references DIR  Keep traced light in DIR, such as another checkout's, not `render-lab/references`
  --fresh           Trace again what's kept, as after a change that only later paths show
  --game EXE        Run this executable of the game rather than build it
  --check           Fail if a score is worse than the baseline by more than a margin, or a view of the
                    baseline's is gone (`gg.render_lab_worse`, naming them), or if a scene of its
                    can't be drawn here (`gg.render_lab`). `typical`, `past10` and `noise` are for
                    reading alone. --view looks for no other views
  --update          Write these views' scores into the baseline, and drop those of views gone. Prints
                    each score that --check would have failed
  --parts           Score parts of the light too, below
  --time            Time views' frames against another build's rather than score them, below
  --against EXE     With --time, that build's executable, not the one kept

The scores are of linear light, in blocks of 8 by 8 pixels, and only of blocks that show a surface:
both renderers take the sky from one image. A block's error is |ln(realtime / traced)| by luminance,
with 1% of those blocks' mean traced light added to both: about the share it's off by.
  light    Realtime's total over the traced total: 1 is right, as for `dark` and `bright`
  mean     The mean of the blocks' errors. The lab's number is its mean over the views
  typical  The median block's error
  p90      The error that 90% of the blocks are within
  past10   The share of the blocks whose error is over 0.1, and past25 over 0.25
  dark     The total ratio over the quarter of the blocks with the least traced light
  bright   The same over the quarter with the most
  color    The distance between blocks' chromaticities, in CIE u'v', that 90% are within: 0.004 is
           just seen
  flip     The two as shown, by the scene's tonemapper, and at the exposure it adapts to if it does:
           NVIDIA's LDR FLIP, the mean over pixels
  noise    What the traced light's own noise adds to `mean`: a difference below it says nothing
  sparks   Pixels over 3 times as bright as the median of the 5 by 5 round them, where the traced
           light has none: how many in 10,000

The rest are of one kind of surface each. A plain name is of smooth ones: blocks whose surroundings,
40 by 40 pixels, are flat and evenly colored, as a wall. `t.` is of textured, bumpy and curved ones
and `e.` of edges, where a surface ends or turns a corner. `-` stands for a view with next to none.
  grain    How much pixels differ within a block: the median
  patches  How unevenly realtime's light is off, in patches 30 to 600 pixels across: 90% of the blocks
           are within it, and patches99 99%. An eye finds 0.01 to 0.02 on a smooth surface
  flicker  How much what's shown changes from one frame to the next as the view stands still, as 95%
           of the blocks are within: the mean over 16 pairs of frames. An eye finds about 0.005
  flash    The same for the worst of the pairs, on whichever kind of surface it's worst
  crawl    The same from the picture scored to the one 300 frames later

The last of the first table is of the traced light, against a still that Cycles rendered of the view:
  cycles   `mean` of it. The still's own noise keeps it above 0: from 0.007 to 0.09 in the lamps' rooms.
           What the raster and the paths share shows in no score of one against the other: how models
           are read, and how materials shade. A still is of the materials as the scene gives them, so
           what the engine's lack, as light scattered below skin, shows here neither. `-` stands for a
           view without a still

The second table is of the view as it's played. The first three are of every view:
  shows    The seconds from a cut until the engine says that the light has settled, when a fade over
           the cut lifts, at 60 frames a second
  drift    How far 90% of the blocks then are, at most, from where they end, 1,920 frames after the cut
  settles  The seconds until 90% of the blocks stay within 0.02 of there
The rest are of the views that `render_lab.played`, beside the scores, has a line for: `walk VIEW` or
`turn VIEW`, and `live VIEW`. A view that walks or turns does it for 64 frames, by 2.3 cm or half a
degree each, at a render scale of 0.75, as a high-density display's player starts with. Its picture is
then held to its own from where it stops, held still for 480 frames: 0 is right, and 1 for `detail`.
A `p90` of 0.01 to 0.03 is no cost of moving, because a view that stands still has as much there.
  s.flip   `flip` at that scale, standing still, against the paths
  m.p90    `p90` of the last moving frame
  m.flip   `flip` of it
  m.detail How much its pixels differ from those beside them, over how much they do held still
  h.p90    `p90` 32 frames after it stopped, and h.detail its `detail`
A `live` view is of a world where something it doesn't see always moves, 2,500 frames after a cut, so
light that averages over frames holds no more than it does in play:
  l.mean   `mean`, and l.patches and l.flicker those of its smooth surfaces

Under the table, `worst in VIEW` names the four things the view shows whose light is farthest off, by
model and material, with a pixel of each and its own `mean`. The page has every thing that covers a
hundredth of what's drawn.

`--time` draws the views that `render_lab.played` has a `time VIEW` for at 3024x1890, a render scale of
0.75 and every pass on, in this build and in another, two turns each, because a warm machine slows
both. Prints the milliseconds a frame. A build of another checkout draws that checkout's scenes.
`--update` keeps this build as the one to time against, in the target directory. `--check` fails if a
view's frames take over 4% longer in each turn than in the mean of the other's
(`gg.render_lab_worse`). Close what else uses the GPU.

The tracer leaves out an atmosphere's haze over distance, which the raster can't: under `Atmosphere`,
far things are off by it.

`--parts` compares the same light in both, without the raster's reflections, whose light its bounce
light's probes then give. Light that doesn't bounce is traced by a quarter of the paths:
  straight  Light straight from the lights and the sky, and what things give off
  bounced   Light that came by way of other surfaces, or straight from ones that give off light: the
            raster's `bounce_light`
  lights    Light straight from the scene's lights alone, its sky taken away. Left out under an image
            sky, whose sun stands in for the scene's
A view with fog has no parts, because fog lights the way to what it shows too.
Reflections aren't a part: paths don't tell the light a surface reflects from what it diffuses.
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
`.gitignore` and `Cargo.lock`. AGENTS.md and CLAUDE.md point to the engine's docs. Claude Code, Pi,
Codex and Antigravity share the skills and subagents in `.agents` and use the installed `gg mcp`.
NAME can't be a package in the engine's lock, as `--package NAME` would name both.
",
        }],
    ),
    (
        "Look up the engine",
        &[Help {
            name: "api",
            usage: "api [<NAME>...]",
            summary: "The engine's Rust API as text: declarations, defaults and docs",
            details: "\
Reads the source of the engine the project builds against, so it needs no build and no running game,
and answers while code doesn't compile. It takes about a second: ask for several NAMEs at once.
Without one, it lists every name games can use, by module, in some 9 KB.

NAME is an item, a member or a module: `Sprite`, `World::spawn`, `cast_ray`, `gg_engine::math`.
- An item comes with its docs, then a line for each field, variant and method, with the first
  paragraph of its docs. `[..]` marks one that says more: ask for it as `Sprite::rect`.
- A field's `= VALUE` is what the type's `Default` gives it.
- Each names its file and line, to read the source from there.
- What games can use comes first. The engine's own items follow, `not in the games' API`.
Any other NAME is searched for in names, then in docs: `gg api \"one-way\"`.
  gg api Sprite Tween World::spawn

It expands no macros, so a type a macro makes, such as `Key`, comes as its place alone. Another
library's type, such as glam's `Vec2`, comes as its path there. Prints text, not JSON. A NAME that
nothing has is an error, and gg exits 1 after answering the rest (`gg.api`).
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
- `edited`: whether authors edited it since it was saved or opened, which ticks never set. A file
  that drops a generator or a grid's shapes sets it too: only the scene has what they made.
- `playing_scene`: the scene the game changed to as it played, where it isn't `scene`. Edits go to
  it.
- `also_unsaved`: the scenes other than `scene` with unsaved edits, made as the game played them.
- `cells`: in a world of cells, how many are in, and how many out keep what they held.
- `cursor_grabbed`: whether the game wants the cursor grabbed, so it looks about by `motion`.
- `held`: what `input` holds down, as `KeyR` or `mouse left`, until an event lets go of it.
- `frame_times`: what the last whole second's frames took, as means in ms: `frame_ms`, `gpu_ms`, and
  the GPU's time by stage (`gpu_stages`), which adds up to about `gpu_ms`, or to more where a
  compute queue runs some of it beside the rest.
- `observation` names the run, current world, edited scene, code and edit revisions and tick.
  Compare `scene_generation` across opens and `generation` across plays. A failed scene reload
  leaves the applied text in use. See the `error` code under `reload`.
- With the view grant, compare `frame` under `observation` with the observation's revision, ticks and
  viewport. The last frame can predate an edit or camera override. Its `source` says which
  camera it used. A rendered frame can still be streaming.
",
            },
            Help {
                name: "scenario",
                usage: "scenario [NAME] [--timeout <SECONDS>]",
                summary: "List a project's scenarios or run one up to its first unverified step",
                details: r#"
Run in the game or use --project. Without NAME, list cases without touching play.
Each entry gives its goal, steps, setup (requires) and whether it advances_play.
Cases requiring only files run without a game.
NAME reads scenarios/NAME.json. A case needs a goal and 1 to 32 ordered steps, within 32 KiB.
For example, with Cards playing from the start, paused:
  gg scenario end_turn
  {"goal":"End turn once","scene":"scenes/main.ron","steps":[
    {"step":1},{"ui":{"name":"fight","field":"turn","equals":1}},
    {"press":{"ui":"fight","node":"end_turn","ticks":1}},
    {"ui":{"name":"fight","field":"turn","equals":2}}]}
- step and press require a starting scene and advance a paused local play. Use a disposable run.
  A press must deliver a pressed event from that button. The case leaves play where it stopped.
  Start fresh before repeating. Inspect the game after a timeout. Never blindly repeat a press.
- ui checks a drawn UI's named data field at that tick against a number, boolean or string.
- {"peers":30} checks the next 30 settled ticks on two already connected peers.
- {"recipe":{"name":"colony_table"}} checks publication. Add "loaded":"textures/foo.png"
  inside recipe to require acceptance by the running game too. See `wait`.
All steps share the deadline (30 seconds by default). Tick counts are 1 to 10000.
A result lists verified steps. On failure, first names the step and its evidence.
Only state ready exits 0. A difference gives failed, a newer change superseded and missing
evidence incomplete. Each exits 1. A malformed case gives gg.args before any game input.
Needs files and read, plus play to step and input and play to press.
"#,
            },
            Help {
                name: "wait",
                usage: "wait [--revision REV | --recipe NAME [--loaded PATH] | --peer-ticks N] [--timeout <SECONDS>]",
                summary: "Wait until the game under `gg run` runs every edit saved before",
                details: "\
Choose one scope to check a specific condition without consuming ordinary wait results.
The result and exit codes follow `scenario`. Every wait needs read, including one without a scope.
- --revision REV waits for a rendered frame with observation.revision REV and the viewport
  current when the check starts. Needs view. Compare ticks separately. Rendering can precede
  GPU completion or streaming. A camera or revision change supersedes this wait.
- --recipe NAME in a project checks the current inputs against the publication stamp and all
  published bytes. Needs files. The watcher builds on save. This command never starts a build.
  --loaded PATH also waits for the game to accept that PNG or JPEG by its asset path. A matching
  load does not say that a frame used the texture.
- --peer-ticks N compares content and layout hashes for the next N settled ticks (1 to 10000).
  Start with both peers connected. A gap or dropped link leaves the comparison incomplete.

Without a scope each agent (`--agent` or GG_AGENT) sees reloads, files and warnings since its own last answer.
When present, logs_incomplete or warnings_incomplete reports missed events, remaining records,
the last confirmed cursor and any read error. Remaining records can be read with `logs`.
The run remembers plain `gg` and the last 256 named agents. An older one sees recent events again.
A wait with `--pid` follows that peer across a restart under the same `gg run`.
Waits at most `--timeout` (300 s) for code edits to be patched in or rebuilt, and for the game to
look at its scene, script, UI, prefab and other asset files since, then prints what `run` is
doing. `art` lists the recipes building now, and those built or failed since the last answer, with
what's wrong in the art they made. `reloads` lists every outcome the run had since the last `wait` or `rebuild` answered,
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
  and the Rust patches since the build applied again; `null`, started afresh; `waits`, why `run`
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
  latest's first error, the snapshot it restarted from, its log and, for a hang, its stacks.
  The error's `edits_at_risk` lists the processes with `set` or `apply` edits logged since their
  last recovery snapshot, or since launch before the first. Each gives the `pid`, the edit numbers
  `first` through `last` inclusive and the `latest` 20 with author, tick and first operation.
  Compare `pid` and `edit` with the answers you got. Check the world before retrying. A saved
  or undone edit may need no repair. A missing or full log can leave edits out.
  Without such logged edits the field is absent.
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
Use this to run startup code again in a new process. `run` takes the request at once.
Once no patch or build is under way, it rebuilds with every edit saved (`rebuilding`,
why `` `gg rebuild` asked ``) and restarts the game, as an edit no patch carries does. Then
`rebuild` waits at most `--timeout` (300 s) for the game to run the new build, and prints what
`gg wait` does.

`--fresh` starts the game afresh instead, its layers' `attach` building the world again: for an
edit in `attach` (`gg.attach_changed`). The world's state, and the edits made to it, are lost.
Each peer checks for unsaved edits at its final save, including edits made during the build.
Use `gg scene save` to keep them. Only `--fresh --discard` skips the final save and check.
Peers start afresh together. Fails with:
- `scene.unsaved`, for `--fresh` without `--discard` while the open scene, or one edited as the game
  played it, has unsaved edits;
- `api.ungranted`, under `--grant` without `patch`, or without `scene` for `--fresh --discard`;
- `gg.build_failed` if the build or a final snapshot fails. The game runs on as it was.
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

A game may change scene as it plays. Edits then go to the scene it plays, and are kept as that
scene's unsaved edits: the answers' `kept_in` names it. The game shows them whenever it comes back
to the scene, but with a lockstep joiner only once `gg scene save` writes them (`scene.as_saved`). An
undo of an edit made before the change is refused (`ops.scene_changed`) until `stop`. Three kinds of
edits aren't kept: of what the game's code spawned, of a cell's entity in such a scene, and of a
scene outside the project's scenes folders.
",
            },
            Help {
                name: "stop",
                usage: "stop",
                summary: "Stop it: no tick runs, and its world is the world as edited",
                details: "\
Only edits, scene files' saves, `scene open` and `scene new` change the world as edited. While a copy
plays, `stop` brings the world as edited back, with the edits made meanwhile; what the copy's ticks
did goes. Edits of other scenes the copy played stay unsaved (`also_unsaved` in `gg status`).
`play` then plays it again from there, its first tick applying again what the layers queued for it,
as their `attach` does. Recorded runs and lockstep peers refuse it.
",
            },
            Help {
                name: "step",
                usage: "step [N] [--observe <ENTITY> --fields <FIELDS> [--until-rising <FIELD>]]",
                summary: "Run N ticks (1), optionally measuring peaks and transitions, and stay paused",
                details: "\
Runs 1 to 10,000 ticks. Answers the status. While stopped, use `play` first.

To observe a local game, pause it first. Supply one ID or name and 1 to 8 comma-separated
Component.path fields. Each path takes up to 256 bytes and must reach a finite number or bool
outside an enum variant. The engine reads them before starting
and after every tick. `--until-rising` ends the step when a listed bool goes from false to true.
  gg step 20 --observe Player --fields Transform.translation.y,CharacterController2D.grounded

The answer gives the ID, start and final tick counts (`start`, `ticks`), `elapsed` ticks and
`reason` (`limit` or `rising_edge`). Each entry in `fields` gives `initial` and `last`. Numbers
give the first `max` including the initial value. Bools give `rising` and `falling` counts and
their first occurrence. Each extremum or edge gives the absolute `tick` and `elapsed` ticks.

Sampling needs read access to each component and to Name for a named entity. Start with no
steps or holds in flight. A reload, lost subject or competing change can interrupt the request
(`api.observation_changed`). Ticks already run still count.
",
            },
            Help {
                name: "scene",
                usage: "scene open <PATH> [--discard] | scene save [PATH [--replace]]
                | scene new [--discard]",
                summary: "Open, save or empty the open scene",
                // The text doesn't open with `"\`, because that would take the first line's indent.
                details: "  open <PATH>  Open the scene file at PATH, in one of the project's scenes folders: its
               entities in place of the open scene's, the game's own kept
  save [PATH]  Save the open scene's entities, never those the game's code made, to its file, or to
               PATH, its file from then on: as edited, not as a playing copy's ticks left them.
               Another file at PATH is replaced only with `--replace` (`scene.exists`).
               A lockstep host saves to its file alone, which both peers then apply at a tick as
               any save of it; a joiner refuses, saying to save through the host
  new          Delete the open scene's entities, leaving it untitled
`open` and `new` are refused while the scene has unsaved edits (`scene.unsaved`), unless
`--discard`. They start every author's edits afresh. A game playing a copy plays one of the new
scene.

Scenes edited as the game played them have unsaved edits too (`also_unsaved` in `gg status`):
- `save` writes each to its own file, a lockstep host's too. It leaves the open scene's file alone
  if only they have edits.
- `open` of one shows it as edited, still unsaved, and `undo` steps its edits.
- `--discard` drops the open scene's edits alone. To drop another's, open it, then open it again
  with `--discard`.
",
            },
            Help {
                name: "capture",
                usage: "capture [--own] [--view-mode <NAME>[,<NAME>...]]... [--rect X,Y,W,H]
                [--most-side <N>] [--paths <N>] [--bounces <N>] [PATH]",
                summary: "Write its view as a PNG, or a part of its shading or an image in place of its light",
                details: "\
Writes the view as it's shown, the viewport included, at PATH, or in `captures` beside the game,
which keeps the newest 32. A PATH that ends in `.pfm` holds the view's light instead, unrounded:
linear RGB in 32-bit floats, times the exposure, before tonemapping, bloom and the rest that follows
the light, and without the UI. It takes any view mode but an image, and no rectangle or size.
  --own              As the game shows it on its own
  --rect X,Y,W,H     Keep only this rectangle of pixels from the view's top left, as a HUD's corner
  --most-side N      Scale the PNG down so that its longer side has at most N pixels
  --view-mode NAME   That capture alone shows view mode NAME in place of the view's light, as the
                     viewport's `view_mode` does, each pixel's bytes as gg-api's `ViewMode` says: a
                     part of shading, or else an image's debug name (`--view-mode \"view depth\"`).
                     Several, as `--view-mode base_color,normal` or repeated, are captured in order
                     from one world, pausing the game for them if it plays, and print an array of
                     the answers; PATH refuses them
  --paths N          Where the view shows `path_traced`, wait for N paths a pixel, as long as pixels
                     keep taking them. Give `--timeout` too: past it, or 30 s, the game ends it
  --bounces N        With `--view-mode path_traced`, let paths bounce at most N times, 0 to 64 (16):
                     at 0, only light straight from lights, emitters and the sky shows
Parts of shading: `base_color`, `normal`, `vertex_normal`, `metallic`, `roughness`, `occlusion`,
`emissive`, `specular_color` (what it reflects head-on), `direct_light`, `sky_light`, `reflection`,
`traced_reflection` (before its blur, at any roughness, black where its ray found nothing),
`reflection_rays` (why each ray found what it did: green trusted, red passed behind what's there,
orange out of the last frame's view, magenta from behind a surface no back face bounds, gray
nothing opaque, yellow its own surface, cyan turned back, navy past its reach, blue off the view,
white out of steps), `diffuse_light` and `specular_light` (the light it diffuses and reflects, of
all three), `bounce_light` (the light from all around that bounce light's probes bring, black
without it). An unlit material, a sprite, a circle or text shows its base color, and black for the
rest; particles don't show. Or `path_traced`: the light as paths traced through its models find
it, a reference for the rest that keeps accumulating frame by frame until the view or scene
changes, slower on a GPU without hardware for rays; a capture waits up to 25 s for at least 1,024
paths a pixel, unless `--paths` says how many.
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
  {\"skip\":[\"reflections\",\"shadows\"]}, of `ambient_occlusion`, `bounce_light`, `reflections`,
  `shadows`, `fog`, `bloom`, `depth_of_field`, `motion_blur`, `antialiasing`, `color_grading`,
  `lens`, `auto_exposure`, `lights` and `sky`;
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
Passes, for `--skip`: `ambient_occlusion`, `bounce_light`, `reflections`, `shadows`, `fog`,
`bloom`, `depth_of_field`, `motion_blur`, `antialiasing`, `color_grading`, `lens`, `auto_exposure`,
`lights`, `sky`.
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
                usage: "cast [<X> <Y> | --from <X> <Y> --to <X> <Y>] [--exclude <ENTITY>]",
                summary: "What a ray from its camera, or a line through a 2D world, hits first",
                details: "\
Prints the entity whose collider it hits first, by ID and name, with the `point` hit, the surface's
`normal` there and the `distance` along the way; `null`s for none. It reads the colliders as the
last tick left them, as a game's own cast does, sensors skipped. `pick` says what shows rather than
what's solid.

A ray goes from the camera the last frame drew through the view's pixel X, Y, from its top left as
`pick` takes it, or without one through the view's middle, where a crosshair is. It hits a 2D
collider only where it crosses z = 0, its normal along Z toward the camera. It passes through
colliders the camera is inside, as a first-person player's.

`--from` and `--to` are points of the world, and cast a line between them through what's solid in
2D, tiles included: what a shot hits, or whether a wall hides a foe. It needs no camera. It hits the
collider it starts in, at distance 0. A world whose bodies are all 3D refuses it.

`--exclude` passes through ENTITY's colliders: the shooter's, or a player's in front of the camera.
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
pausing a playing game. Each capture uses the viewport, or with `--own`, the game's own view.
If the world or view changes between captures, the reading fails with `api.view_changed`.
Prints one JSON object:
- `base_color`, `emissive`, `specular_color` (what it reflects head-on): linear RGB, from 0;
- `normal` (with its normal map), `vertex_normal` (without): [x, y, z] in the world, -1 to 1;
- `metallic`, `roughness` (from 0.045), `occlusion` (the share of the light from all around that
  reaches the point): 0 to 1;
- `direct_light`, `sky_light`, `reflection`, `diffuse_light`, `specular_light`, `shown` (the view's
  pixel): sRGB bytes [r, g, b], 0 to 255, exposed and tonemapped as the view shows them, not linear;
- `depth`: the view's reversed depth, 1 at the near plane and smaller farther, 0 where nothing drew;
- `distance`: `near / depth` in world units, in front of the viewpoint, not from it; `null` where
  nothing drew and without a perspective;
- `entity`: the pick from the frame that drew `shown`; and `size`, `at` and `ticks`;
- `source`: the run, `own`, effective viewpoint, viewport and world revisions, and frame numbers
  for `shown`, each part of shading in gg-api's `pixel::SHADING` order, then `depth`;
- `quantized`: values are read from 8-bit bytes, good to about 1/255, `distance` to about 3%.
Every value is `null` for a pixel outside the view. On an unlit material, each part of shading but
`base_color` is 0, and normals [-1, -1, -1].
",
            },
            Help {
                name: "input",
                usage: "input [--hold <TICKS>] <EVENTS> [--observe <ENTITY> --fields <FIELDS> [--until-rising <FIELD>]]",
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

With `--observe`, give a hold and presses alone. Start paused with those controls at rest.
The game samples as in `gg help step` and releases the presses at the limit or the first rise.
  gg input --hold 96 '[{\"action\":{\"name\":\"Jump\"}}]' --observe Player \\
    --fields Transform.translation.y,CharacterController2D.grounded \\
    --until-rising CharacterController2D.grounded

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
A click can give no `events`, for example when a focused drop-down opens.

Refused, clicking nothing: `ui.disabled`, `ui.hidden` (it or a node above hidden, or scrolled or
clipped out of sight), `ui.covered` (another control, scroll bar or panel in that UI blocks the click),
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
                usage: "get [--context] <ENTITY> <COMPONENT>[.<PATH>]",
                summary: "A component's value, or its field at PATH, such as `translation.x`",
                details: "\
ENTITY is an ID or a name, as `entity` takes it. PATH follows its component's type and `.`, as
`entities --fields` takes it, or comes as an argument of its own:
  gg get Player Transform.translation.x
  gg get Player Transform translation.x

`--context` returns the resolved `id`, `value` and `observation` together. See `gg help status`.
Use its `revision` with `--if-revision` to guard an edit against other authors.
",
            },
            Help {
                name: "explain",
                usage: "explain <ENTITY> <COMPONENT>.<PATH>",
                summary: "Compare a field in play, as edited and in the scene file",
                details: "\
Takes the same ID or name and path as `get`. Returns the resolved ID, tick count, `live` value
and, when available, the `authored` value and component `default`. When `copy` is true, stopping
drops play-only changes. Use `authored` to see what a scene save would keep for a scene entity.

`scene` gives an explicit scalar field's path, line and value in the last applied scene text.
Nested and inherited fields can lack a location. `declared` gives the action, units, consumer
and test when the game describes the field. Use the ID with `set --expect` to guard an edit.
  gg explain Player PlatformerMotor.jump_speed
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
- loaded_sha256 identifies the PNG or JPEG bytes the texture loader accepted when known.
  A missing digest proves nothing about the bytes. A reserved handle can precede decoding.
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
to write, ending `.sound`, as `sounds/zap.sound`; a file there is replaced, unless it changed during
the fit, and a sounds folder's game adds it.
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
  for 120 s unless given `--timeout`. The search goes on after that.
- An edit of the file saved while the search runs stays: the search then fails with
  `api.sound_file` and writes nothing.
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
                usage: "apply [--play] [--preview] [--if-revision <REV>] [--expect <VALUE> [--expect-authored <VALUE>]] <OPERATIONS>",
                summary: "Apply operations as one edit, all or none, which `undo` takes back",
                details: "\
For a single set, `--expect` guards the edit as in `gg help set`.

`--preview` validates on private copies with the assets already loaded. Nothing applies.
`--if-revision` checks the revision from `get --context`, `explain` or `status` before the edit.
On `api.stale_revision`, read again. Ticks and viewport changes leave that revision alone.
Use `--expect` too for a field the game can change. Both options need a local game and
read access to the world. The `change` result names the target worlds, field writes tracked
for undo and current scene dirtiness. A preview reserves no IDs and leaves no undo entry.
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
The answer's `pid` and `edit` identify a nonempty edit if a later `wait` reports a crash or hang.
Prints the ticks, the IDs its creates and duplicates spawned and, without `--play`, a `note`
whether the scene as edited keeps the edit. It doesn't where it refused what the playing copy took,
as an edit of an entity the copy's code spawned, or one of a cell that came in only as the copy
played: `not_kept` then says why. `kept_in` names the scene that keeps it once the game has changed
scene (`gg help play`). A kinematic platform:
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
it as one edit, which `undo` unlinks, leaving the file and the entities as the file's edits have
made them since. Its entities keep their IDs. While a copy plays, it saves them as its scene as
edited has them, and refuses where play took one of them away: `gg stop` first. Prints the prefab's
path and name. ENTITY is an ID or a name, as `entity` takes it.
The run that saves it has it loaded; a run started afresh has it only where code loads it
(`Context::add_prefab`) or a scene names it, as a script's spawn needs.
",
            },
            Help {
                name: "set",
                usage: "set [--play] [--preview] [--if-revision <REV>] <ENTITY> <COMPONENT>[.<PATH>] <VALUE> [--expect <VALUE> [--expect-authored <VALUE>]]",
                summary: "Set a component's field, or the whole component, as one edit",
                details: "\
See `gg help apply` for `--preview` and `--if-revision`.
As with `apply`, keep the answer's `pid` and `edit` to check against `wait` after a crash or hang.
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

`--expect` checks the value you read before applying a local edit. Give the ID from `explain`
to keep the target through a rename. Checking requires read access. A stale value refuses the
edit in both worlds (`api.stale_value`). Read again before deciding whether to retry.

A kept edit checks both values when a copy plays. If they differ, supply the authored one
separately. A guarded `--play` requires a copy and checks only its value.
  gg set --play Player PlatformerMotor.jump_speed 12 --expect 11
  gg set Player PlatformerMotor.jump_speed 12 --expect 12 --expect-authored 11
",
            },
            Help {
                name: "undo",
                usage: "undo [--author <NAME>] [--force]",
                summary: "Undo your last edit, or author NAME's, printing it, or `null` if there's none",
                details: "\
Use `--agent NAME` or GG_AGENT to keep your edits together across commands. Without either,
the shell uses `gg` and each `gg mcp` session has its own name. `--author` chooses whose edit to
undo. `gg edits` lists authors, including scene files by path and the game's Inspector as
`inspector`. An undo that would change what another author set since is refused and
kept (`ops.overwrites`), naming them: undo theirs first, or `--force` it over theirs. What the
game's ticks changed refuses nothing. One that puts back what was under an entity that another edit
took out is refused and kept too (`ops.entity_out`), forced or not: undo the edit it names first.
While a copy plays, `not_kept` says that only the copy took the step, and `kept_in` names the scene
that took it, where that isn't the open scene. Once stopped, undo a scene's edits by opening it.
Local restarts keep each author's undo and redo, deletions too. The answer's `changed` says what
came back otherwise than it was taken, such as without a component the code no longer has. An
edit the restart couldn't keep fails (`ops.lost`) and is dropped, and those before it stay.
Damaged histories and those over 8 MiB in total are dropped. `snapshot.changed` reports omissions.
",
            },
            Help {
                name: "redo",
                usage: "redo [--author <NAME>] [--force]",
                summary: "Redo the last edit you or NAME undid",
                details: "Refused and forced like `undo`.\n",
            },
            Help {
                name: "edits",
                usage: "edits [--author <NAME>] [--last <N>]",
                summary: "Each author's edits, or NAME's: those to undo and those to redo",
                details: "\
The last N (20) of each, those `undo` and `redo` step first; `done_more` and `undone_more` count
the rest. A log keeps an author's last 1,000 edits. Once stopped, it lists the open scene's edits:
those of another scene in `also_unsaved` (`gg help status`) come back as it opens.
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
answering `{\"run\": PID}`, its process. That run keeps unsaved edits for the next one to list
(`gg help run`).
",
            },
            Help {
                name: "retry",
                usage: "retry",
                summary: "Resend your last unanswered change, done once",
                details: "\
Use the same agent (`--agent` or GG_AGENT) as the unanswered call. A command that changes the game
goes with a key. If no answer comes (`api.timeout`, `api.closed`), the game may have taken it,
and gg keeps it for that game and agent. `retry` sends it again with that key,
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
            usage: "art look [NAME]
                art bake MODEL... --sheet PATH --look NAME [--tile M | --strip M] [--directions N]
                    [--front DEGREES] [--rate N] [--clips NAME,... | --still] [--gutter PX] [--columns N]
                    [--no-shadow] [--fine N]
                art lint MODEL...
                art status [RECIPE...] [--check] | art build [RECIPE...] [--force]
                art craft APP tools | commands [FILTER] | call TOOL [JSON] | run STEPS.json
                    [--images DIR] [--timeout S]
                art draw FILE.px... [--sheet PATH] [--over PNG] [--scale X] [--joins dual|sides]
                    [--out PNG]
                art model FILE.model... [--look NAME] [--clips NAME,...|all] [--over PNG] [--scale X]
                    [--out PNG]
                art font [FONT...] [--words TEXT] [--over PNG] [--out PNG]
                art view PICTURE... [--over PNG] [--scale X] [--joins dual|sides] [--repeats]
                    [--out PNG]
                art compare OURS... --to THEIRS... [--look NAME [--tile M]] [--out PNG]
                art style PICTURE... [--like PICTURE...] [--look NAME [--tile M]]
                art lineup OURS... --among THEIRS... --out PNG [--seed N] [--look NAME [--tile M]]
                art lineup --key FILE --answers 1A,2B,...
                art pixel [PICTURE...] [--sheet PATH] [--alpha N|none] [--colors N]
                    [--outline #RRGGBB] [--normals N] [--inexact]",
            summary: "Make art: models and pixel art from text, sprites baked from models, recipes, \
                      and pictures from headless Craft apps",
            details: "  look        The look NAME, or every look: the project's `looks/NAME.ron`, else a built-in one
              (`iso`, `oblique`, `side` for a platformer, or a style's: `flat`, `toy` from above,
              `toy_ground` for floors, `toy_side`, `hd2d` for its people, `real` for grounds),
              with its camera's rotation and where a metre along each axis lands on screen. It's a game's style: its camera, the
              `studio` light painted into sprites, the `ink` round them and its `palette`
  bake        Draw models, glTF's or `.model` files, into sprite sheets in look NAME, with the
              cooker of the engine the project builds with, optimized, whose first build takes a
              minute or two. Each picture gets an ID file, unless it has one: PATH.png of colors, PATH.normal.png, PATH.surface.png, and
              PATH.shadow.png, PATH.glow.png (emissive materials), PATH.tint.png (materials
              named `..._tint`) and PATH.height.png (ground that's `per_pixel`, in a look with
              `height: true`) where they apply. PATH.sheet describes them. Mostly empty PNGs are then
              trimmed to what shows (`trimmed`), which games and these tools read as the whole
              sheet; a recipe's and a drawing's too. A model is a column
              of a cell per direction, every cell framed alike: round the models' origin, or
              --tile M, a square of ground M metres a side that tiles (a wall's, seen level), or
              --strip M, a backdrop's layer that repeats every M metres. A model with clips is a
              cell a frame instead, --rate N (12) a second, which PATH.sheet names for the game to
              play, with the speed a walk's feet go at. --clips draws those named, in that order,
              `idle@6` at 6 a second and `walk:4` as 4 frames. --still leaves clips out: a cell each, as `idle` starts.
              --front turns models: 0 faces right, -90 the viewer. --gutter repeats each cell's edge PX pixels round it;
              --columns wraps models into rows. --fine N draws N times the look's pixels a metre,
              without ink, and PATH.flat.png of unlit colors, for pixel art to take its poses from
              Files that didn't change since a bake alike aren't drawn again: `drawn` counts the others
  lint        What in each glTF model the engine or the baker would read wrongly: errors and
              warnings, with the triangles it draws and its bounds
  status      Each recipe, `art/NAME.art` beside the project's manifest, and its state: fresh,
              unbuilt, stale (the files that changed), missing or edited (outputs changed since
              it built them), failed (it doesn't read, and why), or orphaned (it was deleted, and
              what it left). A fresh one's `found` counts what its build found wrong, by code, with
              the first few whole in `findings`: `draw`, `model` and `build --force` tell all.
              Reads only the files and their stamps, `art/NAME.stamp`. `gg:biped` among the files
              that changed is the engine's own, which a model ran, and `gg:side.ron` a built-in look
              `sheet.moved` there is a scene or prefab that shows cells by number, which a new layout
              gave to other art. It goes once the entry shows other cells, or names its clip. For one
              that's right as it is, take it out of `moved` in the stamp
              --check fails with `art.stale` if any selected recipe isn't fresh, or was left with
              `px.unlined`, `px.corners` or `sheet.moved`. Without it, a failed recipe makes the exit code 1
  build       Build those recipes, or every one that isn't fresh, whatever others fail: lint the glTF models it bakes,
              bake its sheets, draw its `.px` files, run its Craft steps and passes, all in a private
              folder. Only then replace its outputs and write its stamp. --force rebuilds fresh
              recipes and replaces edited or unstamped outputs. A change during the build still stops publication.
              Restore a damaged stamp or check the outputs before moving it aside.
              It removes what the last build wrote and this one doesn't (`removed`), except what
              was edited (`kept`). A renamed sheet keeps its asset IDs (`renamed`). Naming a
              deleted recipe removes what it left. While another recipe doesn't read, which may
              write those files now, a build with some to remove fails and names it
              Under `gg run`, saving a recipe or an input builds it. `gg wait` tells how it went in
              `art`, and `gg wait --recipe NAME` waits for it, both with what's `found` wrong
  craft       Work in a headless session of Craft APP: photocraft, vectorcraft or anicraft. It
              reads the project's art/ and asset root and writes only under the asset root;
              outside a project, the current folder. `tools` lists its tools; `commands` its
              engine's commands with their parameters, those holding FILTER; `call` runs one
              tool; `run` runs STEPS.json, an array of {\"tool\", \"args\"}, in one session,
              where `{assets}` and `{art}` in strings are those folders' absolute paths. Images
              a tool gives are saved in --images DIR (the state folder's `craft`) and named.
              --timeout: seconds each answer may take (300)
  draw        Draw pixel art from text, FILE.px, whose palette, parts, frames, clips, ground tiles
              and walls the gg-pixel skill describes: into the sheet at --sheet PATH, else the state
              folder's `drawn`. Then show it as `view` does, enlarged between rulers. Its
              `findings` name what breaks pixel art's rules, by part, row and column: stray pixels,
              noise, jagged curves, pillow shading, banding, dull ramps, flicker and more
  model       Make models from text, FILE.model, whose shapes, paint, bones and clips the
              gg-model skill describes, and show each standing from eight sides, then its clips
              as look NAME (side) draws them: those of --clips, or `all`. Of more than 6, as a body
              has, idle, walk and run if none is named. A flat look, level with no studio and no ink,
              shows it as drawn alone. A set of pieces that join shows as a level instead, in a
              built-in look if NAME can't show it. `modeled` says each one's triangles, box,
              bones and clips. Its `findings` name the line of what hides inside another shape,
              floats, sinks under the ground, is too thin to mesh, or shows a seam
  font        Show the letters each FONT draws, a `.font` file or one of the engine's by name,
              as `gg:round` (all of the engine's): --words set large, every letter, and names at
              five sizes, outlined --over a capture and plain. `fonts` says each one's weight,
              letters, kerned pairs and what it `lacks` of ASCII, which draws in Inter
  view        Draw sheets and PNGs as a player sees them into one PNG (--out, else the state
              folder's `views`): each clip's frames in every direction it's drawn in, which `bands`
              names, at the game's size (--scale screen pixels an
              art pixel) on dark, on light and --over a capture, and enlarged; a tile set, 16
              pieces of one name numbered, as a level, whose pieces join by --joins; a backdrop twice, side by side. Its `findings`
              say what's cut off, flat, jumpy, still or seamed, and whose edge is lost against the
              capture where it stands. Pixel
              art, a sheet drawn or passed or a PNG marked `exact`, shows between rulers and is
              held to `draw`'s rules. Ground baked straight down, or PNGs said to be with --repeats,
              shows 3×3 in its own colors and under a low sun, and `grounds` measures it: contrast
              by size, tilt, roughness and how far its repeat shows
  compare     Hold each of OURS to the piece of its name in THEIRS: PNGs, sheets, `.px` files,
              models or folders of them. A piece is a PNG or a model by its file's name, or a
              sheet's or a drawing's frame by its own; FILE=NAME gives one another. `outline` is
              what both shapes cover over what either does, `color` how far apart their colors are
              in OKLab, `same` the share of equal pixels in pixel art at one scale, and `worst`
              where to look first. Pictures of unlike sizes are laid over each other by their
              bounds, ours `scaled`. Models stand as their `idle` starts, seen from eight sides, ours
              `turned` the quarter that fits best, in look NAME (side, from a little above). In a look
              of one direction a model is a sprite, round its origin or --tile M, to hold to pictures.
              The picture shows theirs, ours and the difference of each, the least alike first: red where ours
              lacks, blue where it adds, whiter where a color is farther off. `alone` lists the
              pieces without a partner
  style       How a set looks, in numbers: colors, shades, outline, contrast, light, saturation,
              softness, busyness, finest features, fill and symmetry, each as its middle and the
              range nine in ten pieces are in, with the set's palette, and `each` piece's own of 48
              or fewer. With --like, `against` gives both sets' middles, and `apart` says where they
              differ by more than chance, and what to do. Random halves of one set are told apart in
              1 of 20 comparisons at most. Fewer than 4 pieces to 4, or one to 19, are `too_few`
              It takes what `compare` takes; a model is seen from its front's right
  lineup      Lay each of OURS beside its like in THEIRS as A and B, in a chance order (--seed N
              sets it), for a judge who isn't told whose is which. PNG.key says it: keep it from the
              judge. With --key, mark the answers, each the letter taken for ours: how many were
              `found`, and the odds of as many `by_chance`. A judge who can't tell finds about half
  pixel       Make PICTUREs, and the sheets at --sheet PATH, pixel art, in place: alpha 0 or
              255 at --alpha (128; `none` leaves it), one palette of --colors fitted in OKLab,
              an --outline inside the silhouette, a sheet's normals cut to --normals directions.
              A sheet's normal and surface maps take its colors' alpha. Their ID files say
              `exact`, so packages keep them as RGBA8 rather than BC7, unless --inexact
A Craft app's command-line tool is GG_PHOTOCRAFT, GG_VECTORCRAFT or GG_ANICRAFT, else the
one `gg setup` installed. A recipe is RON: `bake: Some((models, sheet, look, frame, directions, front,
rate, clips, still, gutter, columns, shadow, fine))`, whose frame is `Pivot`, `Tile(METRES)` or
`Strip(METRES)`, `draw: [(file, sheet)]`, `craft: Some((app, steps, writes, uses))` and `pixel:
Some((pictures, alpha, colors, outline, normals, exact))`, run in that order. A bake's `.model` files are
beside the recipe, in `art/`, or in the asset root. In a recipe, Craft's placeholders name the private
folder as `assets` and the original asset root for reads as `source_assets`. ARCHITECTURE.md's Art says more.
",
        }],
    ),
    (
        "Serve agents",
        &[Help {
            name: "mcp",
            usage: "mcp [--profile <NAME> | --grant <LIST>]",
            summary: "Serve the tool API to an agent that speaks MCP, on stdin and stdout",
            details: "\
A tool for each command that talks to a game but `quit`, `call`, `logs --follow`, and `capture`'s
and `snapshot`'s PATHs; and `help`, which answers a tool's command's help, as tools' descriptions
are kept short. Its `capture` answers the PNG's path, and with `inline` the PNG; `scene`'s
and `save-prefab`'s paths are from the game's asset root. Each call reaches the game the options
choose, kept to what `--grant` grants. Each session has its own name, from the client's name
and a random suffix. `initialize` gives it in the instructions. Use `--agent NAME` or GG_AGENT
to share edits, waits and retries with another session or the shell.
Choose one profile at launch or use `--grant` for a custom list.
  inspector   read,view. Includes logs, machine readings, captures, viewport and overlay changes.
  playtester  read,view,play,input. Also steers the game and its menus.
  developer   All capabilities, including edits, patches and `art`. The default.
For example, set the MCP server's args to [\"mcp\", \"--profile\", \"inspector\"].
Restricted sessions list tools by grant. Arguments can require more. The game and gg check each
call (`api.ungranted`). Only unrestricted sessions can use `art`, which runs Python as the user.
Keep the session file and unrestricted commands outside a restricted client's sandbox. Anyone who
can read the file can open a new connection with every capability.
Calls run side by side, so a long `wait` holds up no other. A cancelled call goes unanswered.
`wait` and `rebuild` wait 50 s unless given `timeout_s`, under the minute clients give a call.
",
        }],
    ),
];

pub(crate) fn overview() -> String {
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
pub(crate) fn section(name: &str) -> Result<String, Failure> {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::{Command, parse};
    use crate::codes;

    fn parsed(args: &[&str]) -> Result<Command, Failure> {
        let args: Vec<String> = args.iter().map(|&arg| arg.to_owned()).collect();
        parse(&args)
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

    /// Each diagnostic code in the help has a declaration.
    #[test]
    fn the_help_names_declared_codes() {
        // Like gg-diag's registry, read these declarations without linking the engine into gg.
        mod engine {
            include!("../../../crates/gg-engine/src/codes.rs");
        }
        mod world {
            include!("../../../crates/gg-world/src/codes.rs");
        }
        mod gpu {
            include!("../../../crates/gg-gpu/src/codes.rs");
        }
        // Filenames and a field path that look like codes.
        const EXAMPLES: &[&str] = &[
            "about.toml",
            "actions.ron",
            "clippy.toml",
            "env.ps1",
            "env.sh",
            "fetch.ron",
            "project.ron",
            "render_lab.played",
            "render_lab.scores",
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
            engine::ALL,
            gpu::ALL,
            world::ALL,
        ];
        let declared = |name: &str| {
            alls.iter()
                .flat_map(|all| all.iter())
                .any(|&(code, _)| code == name)
        };
        for name in help
            .split('`')
            .skip(1)
            .step_by(2)
            .filter(|name| gg_diag::is_code(name))
        {
            assert!(
                declared(name) || EXAMPLES.contains(&name),
                "`gg help` names `{name}`, which no `codes.rs` declares"
            );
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
}
