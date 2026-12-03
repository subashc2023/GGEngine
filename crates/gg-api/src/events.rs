//! The codes and fields of the log events that tools read, which the engine emits.
//!
//! A run's JSON log is a contract like the protocol: `gg wait` lists what changed from these
//! events alone. The engine logs each code from here where its build has gg-api, and tools match
//! on these, so a renamed code breaks the build instead of `gg wait`. The engine's few emitters
//! built without `dev` write the code's text; each such const says so.
//!
//! An asset's event names its file by the asset's field, a path relative to the asset root.

/// A UI file saved and read again: `ui` names it.
pub const UI_RELOADED: &str = "ui.reloaded";
/// A UI file saved to a layer's folder of them and added: `ui` names it.
pub const UI_ADDED: &str = "ui.added";
/// A prefab file saved and read again: `prefab` names it.
pub const PREFAB_RELOADED: &str = "prefab.reloaded";
/// A shader saved and compiled again: `shader` names it, and `path` its file.
pub const SHADER_RELOADED: &str = "shader.reloaded";
/// A texture saved and read again: `texture` names it.
pub const TEXTURE_RELOADED: &str = "texture.reloaded";
/// A model saved and read again: `model` names it.
pub const MODEL_RELOADED: &str = "model.reloaded";
/// A font saved and baked again: `font` names it.
pub const FONT_RELOADED: &str = "font.reloaded";
/// A sound saved and decoded again: `sound` names it.
pub const SOUND_RELOADED: &str = "sound.reloaded";
/// A sound saved to a layer's folder of them and added: `sound` names it.
pub const SOUND_ADDED: &str = "sound.added";
/// Music saved and read again: `music` names it.
pub const MUSIC_RELOADED: &str = "music.reloaded";
/// A script saved and loaded again: `script` names it. Built without `dev` too, so the engine
/// writes its text.
pub const SCRIPT_RELOADED: &str = "script.reloaded";
/// The actions' file saved and bound again: `path` names it.
pub const ACTIONS_BOUND: &str = "actions.bound";
/// The actions' file refused: `path` names it. Built without `dev` too, so the engine writes its
/// text.
pub const BAD_ACTIONS: &str = "engine.bad_actions";
/// What every event of a scene file starts with: `path` names the file.
pub const SCENE_PREFIX: &str = "scene.";
/// A run's frame times and memory, as it ends without an error. Built without `dev` too, so the
/// engine writes its text.
pub const ENGINE_PERF: &str = "engine.perf";

/// The field naming a UI file.
pub const UI: &str = "ui";
/// The field naming a prefab file.
pub const PREFAB: &str = "prefab";
/// The field naming a shader. Its file is [`PATH`].
pub const SHADER: &str = "shader";
/// The field naming a texture file.
pub const TEXTURE: &str = "texture";
/// The field naming a model file.
pub const MODEL: &str = "model";
/// The field naming a font file.
pub const FONT: &str = "font";
/// The field naming a sound file.
pub const SOUND: &str = "sound";
/// The field naming a music file.
pub const MUSIC: &str = "music";
/// The field naming a script file.
pub const SCRIPT: &str = "script";
/// The field naming a file by its path: a shader's, a scene's or the actions'.
pub const PATH: &str = "path";

/// The codes of assets reloaded, or added from a folder, each with the field naming its file.
pub const RELOADED: [(&str, &str); 10] = [
    (UI_RELOADED, UI),
    (UI_ADDED, UI),
    (PREFAB_RELOADED, PREFAB),
    (SHADER_RELOADED, PATH),
    (TEXTURE_RELOADED, TEXTURE),
    (MODEL_RELOADED, MODEL),
    (FONT_RELOADED, FONT),
    (SOUND_RELOADED, SOUND),
    (SOUND_ADDED, SOUND),
    (MUSIC_RELOADED, MUSIC),
];

/// The codes of events that name their file by [`PATH`], besides a scene's ([`SCENE_PREFIX`]).
pub const BY_PATH: [&str; 2] = [ACTIONS_BOUND, BAD_ACTIONS];

/// The fields a warning about an asset names its file by, besides a shader's [`PATH`].
pub const ASSET_FIELDS: [&str; 7] = [UI, PREFAB, TEXTURE, MODEL, FONT, SOUND, MUSIC];
