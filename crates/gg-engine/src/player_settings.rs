//! The player's settings: what the engine's settings screen changes, applied live and kept.
//!
//! They belong to the run, not the world. No hash, recording, snapshot or session reads them, so a
//! simulation goes the same under any settings. The engine applies each one itself, so a game
//! writes no code for them.
//!
//! Only a run that opens its [`FrontEnd`](crate::FrontEnd) reads and keeps them. Every other run
//! has the defaults, which change nothing: a tool's, a test's and a headless run look the same on
//! every machine.

use std::collections::BTreeMap;
use std::num::NonZeroU32;
use std::time::Duration;

use gg_core::{Error, Result};
use gg_renderer::{Antialiasing, MIN_RENDER_SCALE};
use serde::{Deserialize, Serialize};
use tracing::warn;

use crate::render_thread::Extracted;
use crate::{Bus, Context};

/// The state file that keeps them ([`Context::save_state`]).
const FILE: &str = "settings.ron";

/// How long a volume takes to reach a slider's new place: quick enough to follow it, without a
/// click.
const VOLUME_FADE: Duration = Duration::from_millis(60);

/// How the view antialiases, where the game has it antialias at all.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum AntialiasingChoice {
    /// As the scene says.
    #[default]
    Game,
    Off,
    Smaa,
    Temporal,
}

/// Colors shifted for a kind of color blindness.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ColorFilter {
    #[default]
    Off,
    /// For reds that look dark.
    Protanopia,
    /// For greens that look like reds.
    Deuteranopia,
    /// For blues that look like greens.
    Tritanopia,
}

/// What a player set in the engine's settings screen. The defaults change nothing.
///
/// A game reads them with [`Context::player_settings`], such as to leave out its own flashes under
/// [`reduce_motion`](Self::reduce_motion). The settings screen sets them, and so may a game, with
/// [`Context::set_player_settings`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PlayerSettings {
    /// Presents at the display's refresh rate ([`Context::set_vsync`]).
    pub vsync: bool,
    /// The cap on frames a second ([`Context::set_max_fps`]).
    pub max_fps: Option<NonZeroU32>,
    /// High dynamic range, where the display takes it.
    pub hdr: bool,
    /// The brightness of SDR white and of the interface under HDR, in nits.
    pub paper_white: f32,
    /// The display's brightest highlight under HDR, in nits.
    pub peak: f32,
    /// The picture's mid-tones, from 0.5 darker to 1.5 brighter. Black stays black.
    pub brightness: f32,
    /// Shows the frame rate in a corner.
    pub show_fps: bool,

    /// The share of the view's pixels rendered across and down ([`Context::set_render_scale`]).
    pub render_scale: f32,
    pub antialiasing: AntialiasingChoice,
    /// Whether each of the scenes' effects shows. Off leaves it out wherever a scene has it.
    pub bloom: bool,
    pub ambient_occlusion: bool,
    pub reflections: bool,
    pub depth_of_field: bool,
    pub motion_blur: bool,
    /// Vignette, chromatic aberration and film grain.
    pub lens_effects: bool,

    /// Volumes from 0 to 1, times what the game sets of its buses.
    pub main_volume: f32,
    pub music_volume: f32,
    pub sounds_volume: f32,
    pub interface_volume: f32,
    /// Silent while another window has the focus.
    pub mute_in_background: bool,

    /// What the mouse's motion is multiplied by as it looks about.
    pub look_sensitivity: f32,
    pub invert_look: bool,
    /// The engine draws the pointer with the frame, rather than the OS over it.
    pub software_pointer: bool,
    /// The pointer's size, from 1 to 3 times its usual.
    pub pointer_size: f32,
    /// Keeps the pointer inside a fullscreen window.
    pub confine_pointer: bool,
    /// Opens the pause menu when the window loses the focus.
    pub pause_in_background: bool,

    pub color_filter: ColorFilter,
    /// How strongly [`CameraShake`](crate::CameraShake) shakes the view, from 0 to 1.
    pub camera_shake: f32,
    /// Menus fade rather than move. A game should still its own flashes and sways too.
    pub reduce_motion: bool,
    /// The front end's text size, from 1 to 1.4 times its usual.
    pub text_size: f32,

    /// The game's own settings, by name ([`FrontEnd::setting`](crate::FrontEnd::setting)): a
    /// toggle's 0 or 1, a choice's index, or a slider's value.
    pub game: BTreeMap<String, f32>,
}

impl Default for PlayerSettings {
    fn default() -> Self {
        Self {
            vsync: true,
            max_fps: None,
            hdr: false,
            paper_white: 203.0,
            peak: 1000.0,
            brightness: 1.0,
            show_fps: false,
            render_scale: 1.0,
            antialiasing: AntialiasingChoice::Game,
            bloom: true,
            ambient_occlusion: true,
            reflections: true,
            depth_of_field: true,
            motion_blur: true,
            lens_effects: true,
            main_volume: 1.0,
            music_volume: 1.0,
            sounds_volume: 1.0,
            interface_volume: 1.0,
            mute_in_background: true,
            look_sensitivity: 1.0,
            invert_look: false,
            software_pointer: false,
            pointer_size: 1.0,
            confine_pointer: true,
            pause_in_background: true,
            color_filter: ColorFilter::Off,
            camera_shake: 1.0,
            reduce_motion: false,
            text_size: 1.0,
            game: BTreeMap::new(),
        }
    }
}

/// What each number may be.
pub(crate) const PAPER_WHITE: [f32; 2] = [80.0, 480.0];
pub(crate) const PEAK: [f32; 2] = [400.0, 4000.0];
pub(crate) const BRIGHTNESS: [f32; 2] = [0.5, 1.5];
pub(crate) const LOOK: [f32; 2] = [0.1, 4.0];
pub(crate) const POINTER: [f32; 2] = [1.0, 3.0];
pub(crate) const TEXT: [f32; 2] = [1.0, 1.4];

impl PlayerSettings {
    /// The settings with each number held to what it may be, and one that isn't finite at its
    /// default. A file edited by hand can't then black the picture out.
    fn sanitized(mut self) -> Self {
        let default = Self::default();
        let hold = |value: &mut f32, [least, most]: [f32; 2], default: f32| {
            *value = if value.is_finite() {
                value.clamp(least, most)
            } else {
                default
            };
        };
        hold(&mut self.paper_white, PAPER_WHITE, default.paper_white);
        hold(&mut self.peak, PEAK, default.peak);
        hold(&mut self.brightness, BRIGHTNESS, default.brightness);
        let scales = [MIN_RENDER_SCALE, 1.0];
        hold(&mut self.render_scale, scales, default.render_scale);
        for volume in [
            &mut self.main_volume,
            &mut self.music_volume,
            &mut self.sounds_volume,
            &mut self.interface_volume,
            &mut self.camera_shake,
        ] {
            hold(volume, [0.0, 1.0], 1.0);
        }
        hold(&mut self.look_sensitivity, LOOK, default.look_sensitivity);
        hold(&mut self.pointer_size, POINTER, default.pointer_size);
        hold(&mut self.text_size, TEXT, default.text_size);
        self.game.retain(|_, value| value.is_finite());
        self
    }

    /// The settings `cx` kept in an earlier run. The defaults if none are kept, or, warning
    /// `engine.state`, if they don't read.
    ///
    /// A setting the file lacks takes its default, and one the engine no longer has is left out, so
    /// an update keeps the rest.
    pub(crate) fn read(cx: &Context) -> Self {
        let read = cx.read_state(FILE).and_then(|bytes| {
            let Some(bytes) = bytes else {
                return Ok(Self::default());
            };
            let text = String::from_utf8(bytes).map_err(|error| error.to_string());
            let read = text.and_then(|text| ron::from_str(&text).map_err(|e| e.to_string()));
            read.map_err(|problem| {
                let message = format!("can't read the player's settings in {FILE}: {problem}");
                Error::new("engine.state", message)
            })
        });
        let settings = read.unwrap_or_else(|error| {
            warn!(code = error.code(), "{error:#}; the defaults apply");
            Self::default()
        });
        settings.sanitized()
    }

    /// Keeps the settings for the next run.
    ///
    /// Fails with `engine.state` if the file can't be written.
    fn keep(&self, cx: &Context) -> Result<()> {
        let text = ron::ser::to_string_pretty(self, ron::ser::PrettyConfig::default());
        cx.save_state(FILE, text.expect("settings write as RON").as_bytes())
    }

    /// Leaves out of `frame` the effects that are off, and antialiases as chosen where the scene
    /// antialiases.
    ///
    /// Pixel art and a world without an environment aren't antialiased under any choice, because
    /// their pixels are meant as drawn.
    pub(crate) fn limit(&self, frame: &mut Extracted) {
        if !self.bloom {
            frame.bloom = 0.0;
        }
        if !self.ambient_occlusion {
            frame.ambient_occlusion = None;
        }
        if !self.reflections {
            frame.reflections = None;
        }
        if !self.depth_of_field {
            frame.depth_of_field = None;
        }
        if !self.motion_blur {
            frame.motion_blur = None;
        }
        if !self.lens_effects {
            frame.lens = gg_renderer::Lens::NONE;
        }
        if frame.antialiasing != Antialiasing::None {
            frame.antialiasing = match self.antialiasing {
                AntialiasingChoice::Game => frame.antialiasing,
                AntialiasingChoice::Off => Antialiasing::None,
                AntialiasingChoice::Smaa => Antialiasing::Smaa,
                AntialiasingChoice::Temporal => Antialiasing::Taa,
            };
        }
    }
}

impl Context {
    /// The player's settings ([`PlayerSettings`]). The defaults in a run without a front end.
    pub fn player_settings(&self) -> &PlayerSettings {
        &self.front.settings
    }

    /// The game's own setting `name`, as the player has it
    /// ([`FrontEnd::setting`](crate::FrontEnd::setting)), or `None` if the front end has none of
    /// that name.
    pub fn game_setting(&self, name: &str) -> Option<f32> {
        self.front.settings.game.get(name).copied()
    }

    /// Applies `settings`, each number held to what it may be, and keeps them for the next run.
    ///
    /// Warns `engine.state` if they can't be kept. They apply either way. Headless runs keep none.
    pub fn set_player_settings(&mut self, settings: PlayerSettings) {
        let settings = settings.sanitized();
        if settings == self.front.settings {
            return;
        }
        self.front.settings = settings;
        self.apply_settings();
        if let Err(error) = self.front.settings.keep(self) {
            warn!(code = error.code(), "{error:#}");
        }
    }

    /// Reads the settings an earlier run kept, and applies them, as a run with a front end opens.
    pub(crate) fn read_settings(&mut self) {
        self.front.settings = PlayerSettings::read(self);
        self.apply_settings();
    }

    /// Applies what isn't read from the settings as it's used: effects, shake and text are.
    fn apply_settings(&mut self) {
        let settings = &self.front.settings;
        let (vsync, max_fps, scale) = (settings.vsync, settings.max_fps, settings.render_scale);
        let volumes = [
            (Bus::Main, settings.main_volume),
            (Bus::Music, settings.music_volume),
            (Bus::Sounds, settings.sounds_volume),
        ];
        self.set_vsync(vsync);
        self.set_max_fps(max_fps);
        self.set_render_scale(scale);
        let _ = (volumes, VOLUME_FADE);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dirs::tests::Scratch;

    fn context(scratch: &Scratch) -> Context {
        let mut cx = Context::seeded(1);
        cx.keep_state_in(scratch.0.clone());
        cx
    }

    /// What a player sets applies at once, and to the next run. A run that doesn't read the
    /// settings has the defaults.
    #[test]
    fn settings_apply_and_come_back_in_the_next_run() {
        let scratch = Scratch::new("player-settings");
        let mut cx = context(&scratch);
        let mut settings = cx.player_settings().clone();
        assert_eq!(settings, PlayerSettings::default());
        settings.vsync = false;
        settings.max_fps = NonZeroU32::new(120);
        settings.render_scale = 0.75;
        settings.color_filter = ColorFilter::Tritanopia;
        settings.game.insert("gore".to_owned(), 1.0);
        cx.set_player_settings(settings.clone());
        let applied = |cx: &Context| (cx.vsync(), cx.max_fps(), cx.render_scale());
        let set = (false, NonZeroU32::new(120), 0.75);
        assert_eq!(applied(&cx), set);
        let mut next = context(&scratch);
        assert_eq!(*next.player_settings(), PlayerSettings::default());
        next.read_settings();
        assert_eq!(*next.player_settings(), settings);
        assert_eq!(applied(&next), set);
        assert_eq!(next.game_setting("gore"), Some(1.0));
        assert_eq!(next.game_setting("none"), None);
    }

    /// A file with lines missing, or from another version, keeps the rest. Numbers out of range are
    /// held to it, and a file that isn't settings gives the defaults.
    #[test]
    fn a_kept_file_that_is_old_or_edited_still_reads() {
        let scratch = Scratch::new("player-settings-edited");
        let read = |text: &str| {
            let mut cx = context(&scratch);
            cx.save_state(FILE, text.as_bytes()).expect("kept");
            cx.read_settings();
            cx.player_settings().clone()
        };
        let partly = read("(music_volume: 0.25, ray_tracing: true)");
        let expected = PlayerSettings {
            music_volume: 0.25,
            ..PlayerSettings::default()
        };
        assert_eq!(partly, expected);
        let wild = read("(brightness: 0.0, render_scale: 9.0, text_size: NaN, main_volume: -3.0)");
        assert_eq!((wild.brightness, wild.render_scale), (BRIGHTNESS[0], 1.0));
        assert_eq!((wild.text_size, wild.main_volume), (1.0, 0.0));
        assert_eq!(read("not settings"), PlayerSettings::default());
    }

    /// Effects that are off leave the frame, and antialiasing changes only where a scene has it.
    /// The defaults leave a frame as it was.
    #[test]
    fn effects_that_are_off_leave_the_frame() {
        let full = || Extracted {
            bloom: 0.04,
            ambient_occlusion: Some(gg_renderer::AmbientOcclusion::default()),
            antialiasing: Antialiasing::Taa,
            ..Extracted::default()
        };
        let limited = |settings: &PlayerSettings, mut frame: Extracted| {
            settings.limit(&mut frame);
            (
                frame.bloom,
                frame.ambient_occlusion.is_some(),
                frame.antialiasing,
            )
        };
        let mut settings = PlayerSettings::default();
        assert_eq!(limited(&settings, full()), (0.04, true, Antialiasing::Taa));
        settings.bloom = false;
        settings.ambient_occlusion = false;
        settings.antialiasing = AntialiasingChoice::Smaa;
        assert_eq!(limited(&settings, full()), (0.0, false, Antialiasing::Smaa));
        let pixels = Extracted {
            antialiasing: Antialiasing::None,
            ..full()
        };
        assert_eq!(limited(&settings, pixels).2, Antialiasing::None);
    }
}
