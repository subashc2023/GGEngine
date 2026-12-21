gg_diag::codes! {
    /// A client can't connect to a game: no nonce, no socket, or the address won't take it.
    API_CONNECT = "api.connect";
    /// A game refused `hello`'s challenge, so its engine is older than the client's.
    API_OLD_ENGINE = "api.old_engine";
    /// What listens at a session's address doesn't prove it holds the session's token.
    API_UNPROVEN = "api.unproven";
    /// A game refused a first request other than `hello`, or a proof that isn't its token's.
    API_UNAUTHORIZED = "api.unauthorized";
    /// The connection to the game closed or broke before it answered.
    API_CLOSED = "api.closed";
    /// The game didn't answer in time; it may be hung or busy.
    API_TIMEOUT = "api.timeout";
    /// A game's answer isn't one the protocol has, or answers another request.
    API_PROTOCOL = "api.protocol";
    /// A pixel's captures came from different views or worlds.
    API_VIEW_CHANGED = "api.view_changed";
    /// A game refused a method its engine doesn't know.
    API_UNKNOWN_METHOD = "api.unknown_method";
    /// A game refused a request's params: a field or variant its engine doesn't know, or a value.
    API_BAD_PARAMS = "api.bad_params";
    /// A request needs a capability that the connection's grant doesn't give.
    API_UNGRANTED = "api.ungranted";
    /// `snapshot` before the first tick of a game playing from its start.
    API_NOT_TICKED = "api.not_ticked";
    /// A client's edit applied. Its number and process identify it across a crash.
    API_APPLIED = "api.applied";
    /// The last edit included in a snapshot written to disk.
    API_SNAPSHOTTED = "api.snapshotted";
    /// A game refused a restart in place or the quit for an expired snapshot.
    API_RESTART = "api.restart";
    /// A restart in place failed once the layers had ended, so the game ends.
    API_RESTART_FAILED = "api.restart_failed";
    /// A fresh start, or the open scene's `open` or `new`, would lose its unsaved edits.
    SCENE_UNSAVED = "scene.unsaved";
    /// Text that isn't an asset's ID: 16 lowercase hex digits, not all zero.
    ASSET_BAD_ID = "asset.bad_id";
    /// An asset's ID file can't be read, or doesn't read as one.
    ASSET_BAD_META = "asset.bad_meta";
    /// An asset's ID file whose name differs from `<file>.meta` only in case or Unicode form.
    ASSET_META_CASE = "asset.meta_case";
    /// A project's manifest can't be read.
    PROJECT_READ = "project.read";
    /// A project's manifest doesn't read as one, or fails its checks.
    PROJECT_BAD = "project.bad";
    /// A project's fetch list can't be read.
    FETCH_READ = "fetch.read";
    /// A project's fetch list doesn't read as one, or fails its checks.
    FETCH_BAD = "fetch.bad";
    /// A look isn't in the looks' folder, nor built in.
    LOOK_MISSING = "look.missing";
    /// A look's file can't be read.
    LOOK_READ = "look.read";
    /// A look's text isn't a look's, or fails its checks.
    LOOK_BAD = "look.bad";
    /// A sheet's description can't be read.
    SHEET_READ = "sheet.read";
    /// A sheet's description doesn't read as one.
    SHEET_BAD = "sheet.bad";
    /// A game's build script found cargo's environment, `cargo metadata` or `rustc -vV` amiss.
    BUILD_METADATA = "build.metadata";
    /// A game's build script can't read a file its source digest needs.
    BUILD_READ = "build.read";
    /// A game's icon isn't a PNG of 256 by 256 pixels.
    BUILD_ICON = "build.icon";
    /// Windows' version info can't hold the package's version.
    BUILD_VERSION = "build.version";
    /// A game's build script can't write its Windows resource file.
    BUILD_WRITE = "build.write";
    /// Luau's C++ would build without `-ffp-contract=off`, so scripts' bits could vary by platform.
    BUILD_FLAGS = "build.flags";
    /// Luau's C++ is crates.io's, without the engine's patch.
    BUILD_UNPATCHED = "build.unpatched";
    /// A UI file saved and read again: `ui` names it.
    UI_RELOADED = "ui.reloaded";
    /// A UI file saved to a layer's folder of them and added: `ui` names it.
    UI_ADDED = "ui.added";
    /// A prefab file saved and read again: `prefab` names it.
    PREFAB_RELOADED = "prefab.reloaded";
    /// A shader saved and compiled again: `shader` names it, and `path` its file.
    SHADER_RELOADED = "shader.reloaded";
    /// A texture saved and read again: `texture` names it.
    TEXTURE_RELOADED = "texture.reloaded";
    /// A model saved and read again: `model` names it.
    MODEL_RELOADED = "model.reloaded";
    /// A font saved and baked again: `font` names it.
    FONT_RELOADED = "font.reloaded";
    /// A sound saved and decoded again: `sound` names it.
    SOUND_RELOADED = "sound.reloaded";
    /// A sound saved to a layer's folder of them and added: `sound` names it.
    SOUND_ADDED = "sound.added";
    /// Music saved and read again: `music` names it.
    MUSIC_RELOADED = "music.reloaded";
    /// The actions' file saved and bound again: `path` names it.
    ACTIONS_BOUND = "actions.bound";
}
