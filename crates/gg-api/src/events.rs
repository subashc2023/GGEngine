//! The codes and fields of the log events that tools read, which the engine emits.
//!
//! A run's JSON log is a contract like the protocol: `gg wait` lists what changed from these
//! events alone. Tools match on these, so a renamed code breaks the build instead of `gg wait`.
//!
//! - gg-api's [`codes`] declares the codes of events that only development builds log.
//! - gg-core's `codes` declares the three that builds without gg-api log too. gg-api doesn't use
//!   gg-core, so their constants here are text, which a test of `gg` holds to gg-core's. Each such
//!   const says so.
//!
//! An asset's event names its file by the asset's field, a path relative to the asset root.

use crate::codes;

/// A UI file saved and read again: `ui` names it.
pub const UI_RELOADED: &str = codes::UI_RELOADED.as_str();
/// A UI file saved to a layer's folder of them and added: `ui` names it.
pub const UI_ADDED: &str = codes::UI_ADDED.as_str();
/// A prefab file saved and read again: `prefab` names it.
pub const PREFAB_RELOADED: &str = codes::PREFAB_RELOADED.as_str();
/// A shader saved and compiled again: `shader` names it, and `path` its file.
pub const SHADER_RELOADED: &str = codes::SHADER_RELOADED.as_str();
/// A texture saved and read again: `texture` names it.
pub const TEXTURE_RELOADED: &str = codes::TEXTURE_RELOADED.as_str();
/// A model saved and read again: `model` names it.
pub const MODEL_RELOADED: &str = codes::MODEL_RELOADED.as_str();
/// A font saved and baked again: `font` names it.
pub const FONT_RELOADED: &str = codes::FONT_RELOADED.as_str();
/// A sound saved and decoded again: `sound` names it.
pub const SOUND_RELOADED: &str = codes::SOUND_RELOADED.as_str();
/// A sound saved to a layer's folder of them and added: `sound` names it.
pub const SOUND_ADDED: &str = codes::SOUND_ADDED.as_str();
/// Music saved and read again: `music` names it.
pub const MUSIC_RELOADED: &str = codes::MUSIC_RELOADED.as_str();
/// A script saved and loaded again: `script` names it. gg-core's `SCRIPT_RELOADED`, as text.
pub const SCRIPT_RELOADED: &str = "script.reloaded";
/// The actions' file saved and bound again: `path` names it.
pub const ACTIONS_BOUND: &str = codes::ACTIONS_BOUND.as_str();
/// The actions' file refused: `path` names it. gg-core's `ENGINE_BAD_ACTIONS`, as text.
pub const BAD_ACTIONS: &str = "engine.bad_actions";
/// What every event of a scene file starts with: `path` names the file.
pub const SCENE_PREFIX: &str = "scene.";
/// A run's frame times and memory, as it ends without an error. gg-core's `ENGINE_PERF`, as text.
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
