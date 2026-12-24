gg_diag::codes! {
    /// A command's arguments, or an MCP tool's, aren't ones it takes.
    GG_ARGS = "gg.args";
    /// gg can't read or write stdin, stdout, a capture or a file it writes.
    GG_IO = "gg.io";
    /// cargo can't describe the workspace, or names no target directory or root.
    GG_CARGO = "gg.cargo";
    /// `gg api` finds no engine, nothing of the name, or a file that doesn't parse, a warning.
    GG_API = "gg.api";
    /// The project's manifest names a game that isn't the package beside it.
    GG_PROJECT = "gg.project";
    /// A build of a package can't start or fails, or the workspace lacks the package or its binary.
    GG_BUILD = "gg.build";
    /// The game's build failed, so the game runs its code as it was, or none runs.
    GG_BUILD_FAILED = "gg.build_failed";
    /// A file of rustc's arguments, which may hold secrets, stays after a build: a warning.
    GG_ARGS_LEFT = "gg.args_left";
    /// The game's test code doesn't build, though the game does.
    GG_TESTS_BROKEN = "gg.tests_broken";
    /// `gg run` can't lock its package, find a free port, or say what it did.
    GG_RUN = "gg.run";
    /// A second `gg run` of a package is refused.
    GG_RUNNING = "gg.running";
    /// No `gg run` runs the game, so a command that needs one can't reach it.
    GG_NO_RUN = "gg.no_run";
    /// Several `gg run`s run games, and the command names none of them.
    GG_WHICH_RUN = "gg.which_run";
    /// No game is running for the command to talk to.
    GG_NO_GAME = "gg.no_game";
    /// Several games are running, and the command names none of them.
    GG_WHICH_GAME = "gg.which_game";
    /// gg found no session file under a target directory: a warning.
    GG_NO_SESSIONS = "gg.no_sessions";
    /// A game speaks another revision of the tool API than gg: a warning.
    GG_PROTOCOL = "gg.protocol";
    /// No game answers, because `gg run` is building, rebuilding or restarting it.
    GG_REBUILDING = "gg.rebuilding";
    /// No game answers, because `gg run` waits for an edit to rebuild it.
    GG_WAITING = "gg.waiting";
    /// No game answers yet, because it's starting.
    GG_STARTING = "gg.starting";
    /// `gg run` didn't do what it was asked within the timeout.
    GG_TIMEOUT = "gg.timeout";
    /// The `gg run` doesn't build the game itself, so it can't rebuild or hold.
    GG_NO_REBUILD = "gg.no_rebuild";
    /// `gg hold` holds the edits saved since, so the game runs its code as it was.
    GG_HELD = "gg.held";
    /// A wait's game crashed since the last answer.
    GG_CRASHED = "gg.crashed";
    /// A wait's game hung, and gg ended it.
    GG_HUNG = "gg.hung";
    /// A snapshot can't be kept for recovery.
    GG_RECOVERY = "gg.recovery";
    /// A call that changes a game went unanswered, and can't be kept to retry.
    GG_RETRY = "gg.retry";
    /// No call that changes the game went unanswered, so there's none to retry.
    GG_NO_RETRY = "gg.no_retry";
    /// The game's engine ignores keys, so a retry may do the call again.
    GG_NO_KEYS = "gg.no_keys";
    /// Patches are off for the run, saying why.
    GG_NO_PATCH = "gg.no_patch";
    /// Patches are off, because the package has a library beside its binary.
    GG_LIBRARY = "gg.library";
    /// Patches are off, because the package doesn't build with subsecond.
    GG_NO_SUBSECOND = "gg.no_subsecond";
    /// dx, which builds patches, can't run.
    GG_NO_DX = "gg.no_dx";
    /// dx isn't of the release of the game's subsecond.
    GG_DX_VERSION = "gg.dx_version";
    /// A thread sending a patch panicked.
    GG_PATCH = "gg.patch";
    /// A patch failed, so the game runs its code as it was: a note the game logs.
    GG_PATCH_FAILED = "gg.patch_failed";
    /// A patch built, but the game's answer to it never came.
    GG_PATCH_UNANSWERED = "gg.patch_unanswered";
    /// A restart in place with a patch failed: a note the game logs.
    GG_RESTART_FAILED = "gg.restart_failed";
    /// A rebuild failed, so the game runs its code as it was: a note the game logs.
    GG_REBUILD_FAILED = "gg.rebuild_failed";
    /// Edits changed code only a layer's `attach` runs, which a fresh start shows: a note.
    GG_ATTACH_CHANGED = "gg.attach_changed";
    /// gg can't tell the `LUAU_CXXFLAGS` cargo gives the build: a warning.
    GG_LUAU_FLAGS = "gg.luau_flags";
    /// A game's `clippy.toml` or toolchain pin isn't its engine's: a warning.
    GG_SETTINGS = "gg.settings";
    /// `gg new` can't make the game: a name, an engine or a manifest it refuses.
    GG_NEW = "gg.new";
    /// `gg fetch` can't fetch or write a file of the fetch list.
    GG_FETCH = "gg.fetch";
    /// curl, which fetches the files, doesn't start.
    GG_NO_CURL = "gg.no_curl";
    /// `gg setup` can't install a tool.
    GG_SETUP = "gg.setup";
    /// The Vulkan SDK that a macOS bundle needs isn't there.
    GG_NO_SDK = "gg.no_sdk";
    /// The Vulkan SDK's loader is too old, or of no release its name gives.
    GG_SDK_VERSION = "gg.sdk_version";
    /// `gg ship` refuses the game or can't build it: its license, identifier, icon or folder.
    GG_SHIP = "gg.ship";
    /// The game's package can't be cooked.
    GG_COOK = "gg.cook";
    /// A build left no symbols to keep, or they can't be copied.
    GG_SYMBOLS = "gg.symbols";
    /// The Visual C++ runtime a game shipped for Windows holds isn't there.
    GG_NO_REDIST = "gg.no_redist";
    /// A shipped game's notices can't be written.
    GG_NOTICES = "gg.notices";
    /// Signing a shipped game's executable can't run or fails.
    GG_SIGN = "gg.sign";
    /// A game shipped for Windows isn't signed, so SmartScreen warns its players: a warning.
    GG_UNSIGNED = "gg.unsigned";
    /// `gg logs` skipped events that fell off the buffer or passed 1 MiB: a warning.
    GG_LOGS_MISSED = "gg.logs_missed";
    /// `gg gates` can't run a gate.
    GG_GATES = "gg.gates";
    /// `gg render-lab` can't draw, trace or score a view.
    GG_RENDER_LAB = "gg.render_lab";
    /// `gg render-lab --check` finds a view worse than the baseline, or a scene or view of its gone.
    GG_RENDER_LAB_WORSE = "gg.render_lab_worse";
    /// gg can't move its executable aside for cargo, or `gg gates` can't move it back: a warning.
    GG_ASIDE = "gg.aside";
    /// `gg art bake` finds no cooker to bake with.
    ART_NO_COOKER = "art.no_cooker";
    /// `gg art bake` can't make the sheets' folder, or the cooker fails.
    ART_COOK = "art.cook";
    /// A recipe's outputs changed since it built them, so it won't overwrite them.
    ART_EDITED = "art.edited";
    /// At least one recipe checked by `gg art status --check` isn't fresh, or left an outline broken.
    ART_STALE = "art.stale";
    /// A recipe's script didn't write a file it lists.
    ART_UNWRITTEN = "art.unwritten";
    /// A model a recipe wrote has lint errors.
    ART_LINT = "art.lint";
}
