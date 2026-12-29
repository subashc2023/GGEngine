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

use gg_renderer::{Antialiasing, MIN_RENDER_SCALE, ShadowQuality};
use serde::{Deserialize, Serialize};

use crate::render_thread::Extracted;
use crate::state::Kept;
use crate::{Bus, ColorVision, Context, DisplayOutput, Hdr, PadKind, Pointer, PointerKind, Tells};

/// The state file that keeps them ([`Context::save_state`]).
const FILE: &str = "settings.ron";

/// How long a volume takes to reach a slider's new place: quick enough to follow it, without a
/// click.
const VOLUME_FADE: Duration = Duration::from_millis(60);

/// How long settings are left unchanged before they're kept, in seconds. A slider changes them many
/// times a second, and keeping them waits for the disk.
const KEPT_AFTER: f32 = 0.4;

/// The render scale of a high-density display ([`dense`](crate::front_end::dense)), where the
/// player set none and the view isn't pixel art's. At 2 physical pixels per logical pixel, 0.75
/// still draws 1.5. ARCHITECTURE.md's The view says what it saves.
const DENSE_SCALE: f32 = 0.75;

/// The frame rate that a view renders smaller to hold ([`PlayerSettings::dynamic_resolution`]).
const DYNAMIC_FPS: u32 = 60;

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

/// How finely shadows are drawn ([`ShadowQuality`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShadowChoice {
    /// Coarser, without those of small things far off.
    Low,
    High,
    /// Twice as fine, for a GPU with memory to spare. The first run lowers it on a slow machine.
    #[default]
    VeryHigh,
}

/// The graphics settings that a quality preset sets ([`PlayerSettings::custom`]).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Graphics {
    pub antialiasing: AntialiasingChoice,
    pub shadows: ShadowChoice,
    pub ambient_occlusion: bool,
    pub global_illumination: bool,
    pub reflections: bool,
    pub volumetric_fog: bool,
    pub bloom: bool,
    pub depth_of_field: bool,
    pub motion_blur: bool,
    pub lens_effects: bool,
}

impl Default for Graphics {
    fn default() -> Self {
        PlayerSettings::default().graphics()
    }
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
    /// The brightness of SDR white under HDR, the view's and the interface's alike, in nits. On
    /// macOS, 203 is the desktop's white ([`Hdr`]).
    ///
    /// The front end's default is the system's SDR white, where the OS says
    /// ([`Context::display_light`]).
    pub paper_white: f32,
    /// The display's brightest highlight under HDR, in nits. Unused where the OS says the
    /// display's now ([`Context::display_peak`]).
    ///
    /// The front end's default is the display's peak, where the OS says
    /// ([`Context::display_light`]).
    pub peak: f32,
    /// The picture's mid-tones, the view's and the interface's alike, from 0.5 darker to 1.5
    /// brighter. Black and white stay, and so does HDR's light past white.
    pub brightness: f32,
    /// Shows the frame rate in a corner.
    pub show_fps: bool,

    /// The GPU the run renders on, by its name. `None` for the engine's pick. It takes effect as the
    /// next run starts, and `--gpu` overrides it. One that's gone or can't run the engine gives way
    /// to the engine's pick.
    pub gpu: Option<String>,
    /// The share of the view's pixels rendered across and down ([`Context::set_render_scale`]), as
    /// the player set it. `None` until they set one: the run then renders at its display's own
    /// scale, 0.75 on a high-density display and 1 elsewhere. A high-density display has 2 or more
    /// physical pixels per logical pixel, as a Retina display has. A camera's
    /// [`PixelArt`](crate::PixelArt) renders at 1 there too. A scale that the first run
    /// picked for the machine caps it ([`picked_render_scale`](Self::picked_render_scale)).
    pub render_scale: Option<f32>,
    /// Renders a view with temporal antialiasing below `render_scale` while the GPU takes too long over
    /// it for 60 frames a second, or for `max_fps` or, under `vsync`, the display's rate where that's
    /// less. At the least, two thirds of it.
    /// A scale that a flag or [`Context::set_render_scale`] sets isn't lowered.
    pub dynamic_resolution: bool,
    pub antialiasing: AntialiasingChoice,
    pub shadows: ShadowChoice,
    /// Whether each of the scenes' effects shows. Off leaves it out wherever a scene has it.
    pub bloom: bool,
    pub ambient_occlusion: bool,
    /// Light bounced into shade (`BounceLight` in gg-renderer).
    pub global_illumination: bool,
    pub reflections: bool,
    /// Fog that takes the sun's shadows and lamps' light (`Fog::volume` in gg-renderer).
    pub volumetric_fog: bool,
    pub depth_of_field: bool,
    pub motion_blur: bool,
    /// Vignette, chromatic aberration and film grain.
    pub lens_effects: bool,

    /// Whether the run is heard at all. Off silences it and keeps the volumes.
    pub sound: bool,
    /// The output device the run plays on, by cpal's ID of it, which stays across runs. `None` for
    /// the system's default. A device that's gone plays on the default until it's back.
    pub speakers: Option<String>,
    /// Volumes from 0 to 1, over what the game sets of its buses. Each is heard as it reads: 0.5 is
    /// about half as loud, 10 dB down.
    pub main_volume: f32,
    pub music_volume: f32,
    pub sounds_volume: f32,
    pub interface_volume: f32,
    /// Silent while another window has the focus.
    pub mute_in_background: bool,
    /// Plays both sides alike, for a player who hears with one ear.
    pub mono: bool,

    /// What the mouse's motion is multiplied by as it looks about.
    pub look_sensitivity: f32,
    pub invert_look: bool,
    /// What a stick that stands in for the mouse is multiplied by, as it looks about and as it
    /// moves the pointer ([`Context::set_stick_as_mouse`]).
    pub stick_sensitivity: f32,
    pub invert_stick: bool,
    /// How strongly gamepads shake, from 0 to 1: what every [`Rumble`](crate::Rumble) is multiplied
    /// by.
    pub vibration: f32,
    /// Whose buttons prompts show while a gamepad is in use. `None` for the pad's own
    /// ([`Context::input_device`]).
    pub prompts: Option<PadKind>,
    /// The engine draws the pointer with the frame, rather than the OS over it.
    pub software_pointer: bool,
    /// The pointer's size, from 1 to 3 times its usual.
    pub pointer_size: f32,
    /// Keeps the pointer inside a fullscreen window.
    pub confine_pointer: bool,
    /// Opens the pause menu when the window loses the focus.
    pub pause_in_background: bool,
    /// Shows the launcher as the game starts, in a game that has one
    /// ([`FrontEnd::launcher`](crate::FrontEnd::launcher)).
    pub launcher: bool,

    pub color_filter: ColorFilter,
    /// How strongly [`CameraShake`](crate::CameraShake) shakes the view, from 0 to 1.
    pub camera_shake: f32,
    /// Menus fade rather than move. A game should still its own flashes and sways too.
    pub reduce_motion: bool,
    /// The size of text in UIs, the game's own too, from 1 to 1.4 times its usual.
    pub text_size: f32,

    /// Whether the first run is still to ask its questions, as when the game's launcher kept
    /// these settings before the game's own first run. The engine sets it, and
    /// [`Context::set_player_settings`] leaves it as it is.
    pub first_run: bool,
    /// The graphics preset that the first run picked for this machine by timing it, such as
    /// `Balanced`. The settings screen resets the graphics to it. `None` if the machine runs the
    /// highest.
    pub picked_preset: Option<String>,
    /// The render scale that the first run picked for this machine past the lowest preset, by
    /// timing it, such as 0.6. `None` if the machine runs a preset at its display's own scale.
    pub picked_render_scale: Option<f32>,
    /// The graphics of the player's own, kept as a preset was picked over them, which the quality
    /// preset's Custom picks back. `None` until then.
    pub custom: Option<Graphics>,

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
            gpu: None,
            render_scale: None,
            dynamic_resolution: true,
            antialiasing: AntialiasingChoice::Game,
            shadows: ShadowChoice::VeryHigh,
            bloom: true,
            ambient_occlusion: true,
            global_illumination: true,
            reflections: true,
            volumetric_fog: true,
            depth_of_field: true,
            motion_blur: true,
            lens_effects: true,
            sound: true,
            speakers: None,
            main_volume: 1.0,
            music_volume: 1.0,
            sounds_volume: 1.0,
            interface_volume: 1.0,
            mute_in_background: true,
            mono: false,
            look_sensitivity: 1.0,
            invert_look: false,
            stick_sensitivity: 1.0,
            invert_stick: false,
            vibration: 1.0,
            prompts: None,
            software_pointer: false,
            pointer_size: 1.0,
            confine_pointer: true,
            pause_in_background: true,
            launcher: true,
            color_filter: ColorFilter::Off,
            camera_shake: 1.0,
            reduce_motion: false,
            text_size: 1.0,
            first_run: false,
            picked_preset: None,
            picked_render_scale: None,
            custom: None,
            game: BTreeMap::new(),
        }
    }
}

/// What each number may be.
pub(crate) const PAPER_WHITE: [f32; 2] = [80.0, 480.0];
/// The peak's least is well below DisplayHDR 400 and True Black 400 panels' ~450 nits, so the mark
/// that sets it shows there before it goes.
pub(crate) const PEAK: [f32; 2] = [200.0, 4000.0];
pub(crate) const BRIGHTNESS: [f32; 2] = [0.5, 1.5];
pub(crate) const LOOK: [f32; 2] = [0.1, 4.0];
pub(crate) const POINTER: [f32; 2] = [1.0, 3.0];
pub(crate) const TEXT: [f32; 2] = [1.0, 1.4];

impl PlayerSettings {
    /// Its graphics, which a quality preset sets.
    pub(crate) fn graphics(&self) -> Graphics {
        Graphics {
            antialiasing: self.antialiasing,
            shadows: self.shadows,
            ambient_occlusion: self.ambient_occlusion,
            global_illumination: self.global_illumination,
            reflections: self.reflections,
            volumetric_fog: self.volumetric_fog,
            bloom: self.bloom,
            depth_of_field: self.depth_of_field,
            motion_blur: self.motion_blur,
            lens_effects: self.lens_effects,
        }
    }

    pub(crate) fn set_graphics(&mut self, graphics: Graphics) {
        Graphics {
            antialiasing: self.antialiasing,
            shadows: self.shadows,
            ambient_occlusion: self.ambient_occlusion,
            global_illumination: self.global_illumination,
            reflections: self.reflections,
            volumetric_fog: self.volumetric_fog,
            bloom: self.bloom,
            depth_of_field: self.depth_of_field,
            motion_blur: self.motion_blur,
            lens_effects: self.lens_effects,
        } = graphics;
    }

    /// The render scale that the run renders at on a display that's `dense` or not
    /// ([`render_scale`](Self::render_scale)).
    pub(crate) fn render_scale_on(&self, dense: bool) -> f32 {
        let own = if dense { DENSE_SCALE } else { 1.0 };
        let picked = self.picked_render_scale.unwrap_or(1.0);
        self.render_scale.unwrap_or(own.min(picked))
    }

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
        // A scale that isn't finite is none.
        let scale = |scale: Option<f32>| {
            let scale = scale.filter(|scale| scale.is_finite());
            scale.map(|scale| scale.clamp(MIN_RENDER_SCALE, 1.0))
        };
        self.render_scale = scale(self.render_scale);
        self.picked_render_scale = scale(self.picked_render_scale);
        for volume in [
            &mut self.main_volume,
            &mut self.music_volume,
            &mut self.sounds_volume,
            &mut self.interface_volume,
            &mut self.vibration,
            &mut self.camera_shake,
        ] {
            hold(volume, [0.0, 1.0], 1.0);
        }
        hold(&mut self.look_sensitivity, LOOK, default.look_sensitivity);
        hold(&mut self.stick_sensitivity, LOOK, default.stick_sensitivity);
        hold(&mut self.pointer_size, POINTER, default.pointer_size);
        hold(&mut self.text_size, TEXT, default.text_size);
        // Another maker's pad prints Xbox's names, which the choices have.
        if self.prompts == Some(PadKind::Other) {
            self.prompts = Some(PadKind::Xbox);
        }
        self.game.retain(|_, value| value.is_finite());
        self
    }

    /// The settings `cx` kept in an earlier run. The defaults if none are kept, or, warning
    /// `engine.state`, if they don't read.
    ///
    /// A setting the file lacks takes its default, and one the engine no longer has is left out, so
    /// an update keeps the rest.
    pub(crate) fn read(cx: &Context) -> Self {
        let named = ["the player's settings", "the defaults apply"];
        let read = |text: &str| ron::from_str(text).map_err(|error| error.to_string());
        let settings: Option<Self> = cx.kept(FILE, named, Some("Your settings"), read);
        settings.unwrap_or_default().sanitized()
    }

    /// The settings an earlier run of `app` kept, read before the run reads them in full: whether
    /// the run is the game's launcher, and the GPU before the renderer starts.
    ///
    /// `None` if none are kept, or if the file doesn't read and has no backup. The run warns of that
    /// as it reads them in full ([`read`](Self::read)).
    pub(crate) fn kept_early(app: &crate::App) -> Option<Self> {
        let store = crate::state::Store::new(app.user_dir(crate::dirs::Kind::Data)?);
        let read = |bytes: &[u8]| {
            let text = str::from_utf8(bytes).map_err(|error| error.to_string())?;
            ron::from_str::<Self>(text).map_err(|error| error.to_string())
        };
        match store.load(FILE, read) {
            Kept::Read(settings) | Kept::Bad(_, Some(settings)) => Some(settings),
            Kept::None | Kept::Bad(_, None) => None,
        }
    }

    /// Leaves out of `frame` the effects that are off, draws shadows as chosen, and antialiases as
    /// chosen where the scene antialiases.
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
        if !self.global_illumination {
            frame.bounce_light = None;
        }
        if !self.reflections {
            frame.reflections = None;
        }
        if !self.volumetric_fog
            && let Some(fog) = &mut frame.fog
        {
            fog.volume = 0.0;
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
        frame.shadow_quality = match self.shadows {
            ShadowChoice::Low => ShadowQuality::Low,
            ShadowChoice::High => ShadowQuality::High,
            ShadowChoice::VeryHigh => ShadowQuality::VeryHigh,
        };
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
        &self.ui.front.settings
    }

    /// The game's own setting `name` ([`FrontEnd::setting`](crate::FrontEnd::setting)): as the
    /// player set it, else its default. `None` if the front end has none of that name.
    pub fn game_setting(&self, name: &str) -> Option<f32> {
        let game = self.ui.front.game.as_ref()?;
        let setting = game.settings.iter().find(|setting| setting.name == name)?;
        Some(setting.value(&self.ui.front.settings))
    }

    /// Applies `settings`, each number held to what it may be.
    ///
    /// A run that opens its [front end](crate::FrontEnd) also keeps them for the next run, once
    /// they've been left alone for a moment. It warns `engine.state` if it can't. Another run
    /// neither reads the player's nor keeps its own over them. Headless runs keep none.
    pub fn set_player_settings(&mut self, settings: PlayerSettings) {
        if !self.change_settings(settings) {
            return;
        }
        // A run whose menus sleep never read the player's, so it would keep its own over them.
        if self.has_menus() {
            self.ui.front.unkept = Some(KEPT_AFTER);
        }
    }

    /// Applies `settings` like [`set_player_settings`](Self::set_player_settings), and leaves those
    /// kept as they were: for what the player is asked about first.
    ///
    /// [`keep_settings`](Self::keep_settings) keeps them, and so does the next change.
    pub(crate) fn try_settings(&mut self, settings: PlayerSettings) {
        if self.ui.front.unkept.is_some() {
            self.keep_settings();
        }
        self.change_settings(settings);
    }

    /// Applies `settings`. Returns whether they changed.
    fn change_settings(&mut self, settings: PlayerSettings) -> bool {
        let mut settings = settings.sanitized();
        settings.first_run = self.ui.front.settings.first_run;
        if settings == self.ui.front.settings {
            return false;
        }
        let before = std::mem::replace(&mut self.ui.front.settings, settings);
        self.apply_settings(Some(&before));
        true
    }

    /// Keeps the settings as they are for the next run, though nothing changed: a first run's.
    ///
    /// Warns `engine.state` if they can't be kept.
    pub(crate) fn keep_settings(&mut self) {
        self.ui.front.unkept = None;
        let pretty = ron::ser::PrettyConfig::default();
        let text = ron::ser::to_string_pretty(&self.ui.front.settings, pretty);
        self.keep_text(FILE, text.expect("settings write as RON"));
    }

    /// Keeps the settings that changed, `dt` seconds after the last frame, once it's time, or at
    /// once as the run is `ending`.
    pub(crate) fn keep_settled(&mut self, dt: f32, ending: bool) {
        let Some(left) = &mut self.ui.front.unkept else {
            return;
        };
        *left -= dt;
        if ending || *left <= 0.0 {
            self.keep_settings();
        }
    }

    /// Notes whether another window has the focus, where the player may want the run silent.
    pub(crate) fn set_away(&mut self, away: bool) {
        if std::mem::replace(&mut self.ui.front.away, away) != away {
            self.apply_volumes();
        }
    }

    /// Notes whether the menus show the picture that the peak is set by, for which the display is
    /// told its own peak ([`Tells::Display`]).
    pub(crate) fn set_peak_picture(&mut self, shows: bool) {
        if std::mem::replace(&mut self.ui.front.peak_picture, shows) != shows {
            self.apply_output();
        }
    }

    /// Reads the settings an earlier run kept, and applies them, as a run with a front end opens.
    /// The first run is still to come if none are kept, or if they say so.
    pub(crate) fn read_settings(&mut self) {
        let none = matches!(self.read_state(FILE), Ok(None));
        let mut settings = PlayerSettings::read(self);
        settings.first_run |= none;
        // Graphics other than the default are the player's choice, as in the launcher.
        self.ui.front.tunes = settings.first_run && settings.graphics() == Graphics::default();
        self.ui.front.settings = settings;
        self.apply_settings(None);
    }

    /// Applies what isn't read from the settings as it's used: effects, shake, vibration and text
    /// are.
    ///
    /// Of what a flag may have set for the run, it applies only what isn't as `before`.
    fn apply_settings(&mut self, before: Option<&PlayerSettings>) {
        let settings = &self.ui.front.settings;
        let (vsync, max_fps) = (settings.vsync, settings.max_fps);
        let scales =
            |settings: &PlayerSettings| (settings.render_scale, settings.picked_render_scale);
        let scale = before.is_none_or(|before| scales(before) != scales(settings));
        let scale = scale.then(|| settings.render_scale_on(crate::front_end::dense(self)));
        let kind = match settings.software_pointer {
            true => PointerKind::Software,
            false => PointerKind::Hardware,
        };
        let pointer = Pointer {
            kind,
            size: settings.pointer_size,
            confined: settings.confine_pointer,
        };
        if before.is_none_or(|before| before.vsync != vsync) {
            self.set_vsync(vsync);
        }
        if before.is_none_or(|before| before.max_fps != max_fps) {
            self.set_max_fps(max_fps);
        }
        if let Some(scale) = scale {
            self.scale_by_settings(scale);
        }
        self.follow_speakers();
        self.apply_volumes();
        self.apply_output();
        self.set_pointer(pointer);
    }

    fn scale_by_settings(&mut self, scale: f32) {
        self.set_render_scale(scale);
        (self.ui.front.scale, self.ui.front.scales) = (Some(scale), true);
    }

    /// Renders at the scale of the display that the window is on now, and of what the view shows,
    /// where the player set none ([`PlayerSettings::render_scale`]). A scale that a flag or the
    /// game set for the run holds.
    pub(crate) fn follow_display(&mut self) {
        let Some(applied) = self.ui.front.scale else {
            return;
        };
        let dense = crate::front_end::dense(self);
        let scale = self.ui.front.settings.render_scale_on(dense);
        if scale != applied && self.render_scale() == applied {
            self.scale_by_settings(scale);
        }
    }

    /// The time that the game's view keeps to by rendering smaller
    /// ([`PlayerSettings::dynamic_resolution`]): [`DYNAMIC_FPS`]'s, or a longer one of the cap's or
    /// of the display's under V-Sync, before which no frame could show.
    ///
    /// `None` where the settings don't set the render scale, as in a tool's run and under
    /// `--render-scale`; as a first run times its graphics; and through a camera's
    /// [`PixelArt`](crate::PixelArt), whose texels are whole pixels.
    pub(crate) fn dynamic_frame_time(&self) -> Option<Duration> {
        let front = &self.ui.front;
        let presents = self.vsync() || self.vsync_forced();
        let display = self.output.refresh_rate.filter(|_| presents);
        let rate = ([self.max_fps(), display].into_iter().flatten())
            .fold(DYNAMIC_FPS, |rate, most| rate.min(most.get()));
        let holds = front.settings.dynamic_resolution && front.scales && !front.tuning;
        (holds && !self.sees_pixel_art()).then(|| Duration::from_secs_f64(f64::from(rate).recip()))
    }

    fn apply_output(&mut self) {
        let front = &self.ui.front;
        let settings = &front.settings;
        let output = DisplayOutput {
            hdr: settings.hdr.then_some(Hdr {
                paper_white: settings.paper_white,
                peak: settings.peak,
                tells: match front.peak_picture {
                    true => Tells::Display,
                    false => Tells::Peak,
                },
            }),
            brightness: settings.brightness,
            color_vision: match settings.color_filter {
                ColorFilter::Off => ColorVision::Off,
                ColorFilter::Protanopia => ColorVision::Protanopia,
                ColorFilter::Deuteranopia => ColorVision::Deuteranopia,
                ColorFilter::Tritanopia => ColorVision::Tritanopia,
            },
        };
        self.set_display_output(output);
    }

    fn apply_volumes(&mut self) {
        let settings = &self.ui.front.settings;
        let mono = settings.mono;
        let silent = !settings.sound || self.ui.front.away && settings.mute_in_background;
        let volumes = [
            (Bus::Main, if silent { 0.0 } else { settings.main_volume }),
            (Bus::Music, settings.music_volume),
            (Bus::Sounds, settings.sounds_volume),
            (Bus::Interface, settings.interface_volume),
        ];
        for (bus, volume) in volumes {
            self.set_player_volume(bus, volume, VOLUME_FADE);
        }
        self.set_mono(mono);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::front_end::Opens;

    fn context(scratch: &Scratch) -> Context {
        let mut cx = Context::seeded(1);
        cx.keep_state_in(scratch.0.clone());
        cx
    }

    /// What a player sets applies at once, and to the next run that opens its menus. A run whose
    /// menus sleep has the defaults, and leaves what's kept alone.
    #[test]
    fn settings_apply_and_come_back_in_the_next_run() {
        let scratch = Scratch::new("player-settings");
        let mut cx = context(&scratch);
        cx.ui.front.opens = Opens::InPlay;
        let mut settings = cx.player_settings().clone();
        assert_eq!(settings, PlayerSettings::default());
        settings.vsync = false;
        settings.max_fps = NonZeroU32::new(120);
        settings.render_scale = Some(0.75);
        settings.interface_volume = 0.5;
        settings.hdr = true;
        settings.peak = 1_600.0;
        settings.brightness = 1.1;
        settings.invert_look = true;
        settings.pointer_size = 2.0;
        settings.color_filter = ColorFilter::Tritanopia;
        settings.game.insert("gore".to_owned(), 1.0);
        cx.set_player_settings(settings.clone());
        cx.keep_settled(0.0, true);
        let applied = |cx: &Context| {
            let volumes = [Bus::Main, Bus::Interface].map(|bus| cx.player_volume(bus));
            let hands = (cx.player_settings().invert_look, cx.pointer().size);
            let output = cx.display_output();
            let shown = (
                output.hdr.map(|hdr| hdr.peak),
                output.brightness,
                output.color_vision,
            );
            let frames = (cx.vsync(), cx.max_fps(), cx.render_scale());
            (frames, volumes, hands, shown)
        };
        let frames = (false, NonZeroU32::new(120), 0.75);
        let shown = (Some(1_600.0), 1.1, ColorVision::Tritanopia);
        let set = (frames, [1.0, 0.5], (true, 2.0), shown);
        assert_eq!(applied(&cx), set);
        let mut next = context(&scratch);
        assert_eq!(*next.player_settings(), PlayerSettings::default());
        next.set_player_settings(PlayerSettings {
            vsync: false,
            ..PlayerSettings::default()
        });
        next.keep_settled(0.0, true);
        next.read_settings();
        assert_eq!(*next.player_settings(), settings);
        assert_eq!(applied(&next), set);
    }

    /// What a flag set for the run holds until the player changes that very setting. Dynamic resolution
    /// lowers the settings' scale alone, to hold 60 frames a second, the player's cap or the display's
    /// rate under V-Sync.
    #[test]
    fn another_settings_change_leaves_what_a_flag_set() {
        let mut cx = Context::seeded(1);
        cx.set_render_scale(0.5);
        cx.set_max_fps(NonZeroU32::new(30));
        let mut settings = cx.player_settings().clone();
        settings.music_volume = 0.5;
        cx.set_player_settings(settings.clone());
        assert_eq!(
            (cx.render_scale(), cx.max_fps()),
            (0.5, NonZeroU32::new(30))
        );
        assert_eq!(
            cx.dynamic_frame_time(),
            None,
            "a flag's scale isn't lowered"
        );
        settings.render_scale = Some(0.75);
        cx.set_player_settings(settings.clone());
        assert_eq!(
            (cx.render_scale(), cx.max_fps()),
            (0.75, NonZeroU32::new(30))
        );
        let holds = |rate: f64| Some(Duration::from_secs_f64(rate.recip()));
        assert_eq!(cx.dynamic_frame_time(), holds(30.0));
        // A higher cap, or none, asks no more than 60 of the resolution.
        settings.max_fps = NonZeroU32::new(144);
        cx.set_player_settings(settings.clone());
        assert_eq!(cx.dynamic_frame_time(), holds(60.0));
        for (vsync, display, rate) in [(false, 50, 60.0), (true, 50, 50.0), (true, 120, 60.0)] {
            settings.vsync = vsync;
            cx.set_player_settings(settings.clone());
            crate::frame_rate::set_refresh_rate(&mut cx, NonZeroU32::new(display));
            assert_eq!(cx.dynamic_frame_time(), holds(rate), "{vsync} {display}");
        }
        settings.dynamic_resolution = false;
        cx.set_player_settings(settings);
        assert_eq!(cx.dynamic_frame_time(), None);
    }

    /// A run with its menus open keeps a change once it's been left alone, and at once as it ends.
    #[test]
    fn a_slider_on_its_way_isnt_kept() {
        let scratch = Scratch::new("player-settings-settle");
        let mut cx = context(&scratch);
        cx.ui.front.opens = Opens::OnMenus;
        let kept = |cx: &Context| cx.read_state(FILE).expect("read").is_some();
        let mut settings = cx.player_settings().clone();
        for step in 1..10 {
            settings.music_volume = 1.0 - step as f32 * 0.05;
            cx.set_player_settings(settings.clone());
            cx.keep_settled(KEPT_AFTER * 0.5, false);
            assert!(!kept(&cx));
        }
        cx.keep_settled(KEPT_AFTER, false);
        assert!(kept(&cx));
        assert_eq!(PlayerSettings::read(&cx), settings);
        settings.music_volume = 0.1;
        cx.set_player_settings(settings.clone());
        cx.keep_settled(0.0, true);
        assert_eq!(PlayerSettings::read(&cx), settings);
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
        assert_eq!(partly.vibration, 1.0, "a file from before it shakes fully");
        assert_eq!(read("(vibration: 2.5)").vibration, 1.0);
        assert_eq!(read("(vibration: NaN)").vibration, 1.0);
        let wild = "(brightness: 0.0, render_scale: Some(9.0), text_size: NaN, main_volume: -3.0)";
        let wild = read(wild);
        assert_eq!(
            (wild.brightness, wild.render_scale),
            (BRIGHTNESS[0], Some(1.0))
        );
        assert_eq!((wild.text_size, wild.main_volume), (1.0, 0.0));
        assert_eq!(read("(render_scale: Some(NaN))").render_scale, None);
        assert_eq!(read("(peak: 300.0)").peak, 300.0, "below a 450-nit panel's");
        // Older saved Custom graphics structs without `global_illumination` keep their fields and
        // default `global_illumination` to true instead of wiping all settings.
        let legacy_custom = read(
            "(music_volume: 0.4, custom: Some((antialiasing: Smaa, shadows: High, \
             ambient_occlusion: false, reflections: false, volumetric_fog: false, bloom: true, \
             depth_of_field: false, motion_blur: false, lens_effects: false)))",
        );
        assert_eq!(legacy_custom.music_volume, 0.4);
        assert_eq!(
            legacy_custom.custom,
            Some(Graphics {
                antialiasing: AntialiasingChoice::Smaa,
                shadows: ShadowChoice::High,
                ambient_occlusion: false,
                global_illumination: true,
                reflections: false,
                volumetric_fog: false,
                bloom: true,
                depth_of_field: false,
                motion_blur: false,
                lens_effects: false,
            })
        );
        assert_eq!(read("not settings"), PlayerSettings::default());
    }

    /// Effects that are off leave the frame, and antialiasing changes only where a scene has it.
    /// Volumetric fog off leaves the fog without its volume. The defaults leave a frame as it was.
    #[test]
    fn effects_that_are_off_leave_the_frame() {
        let full = || Extracted {
            bloom: 0.04,
            ambient_occlusion: Some(gg_renderer::AmbientOcclusion::default()),
            bounce_light: Some(gg_renderer::BounceLight::default()),
            fog: Some(gg_renderer::Fog::default()),
            antialiasing: Antialiasing::Taa,
            ..Extracted::default()
        };
        let limited = |settings: &PlayerSettings, mut frame: Extracted| {
            settings.limit(&mut frame);
            (
                frame.bloom,
                frame.ambient_occlusion.is_some(),
                frame.bounce_light.is_some(),
                frame.fog.map(|fog| fog.volume),
                frame.antialiasing,
            )
        };
        let mut settings = PlayerSettings::default();
        let volume = gg_renderer::Fog::default().volume;
        assert_eq!(
            limited(&settings, full()),
            (0.04, true, true, Some(volume), Antialiasing::Taa)
        );
        settings.bloom = false;
        settings.ambient_occlusion = false;
        settings.global_illumination = false;
        settings.volumetric_fog = false;
        settings.antialiasing = AntialiasingChoice::Smaa;
        assert_eq!(
            limited(&settings, full()),
            (0.0, false, false, Some(0.0), Antialiasing::Smaa)
        );
        let pixels = Extracted {
            antialiasing: Antialiasing::None,
            ..full()
        };
        assert_eq!(limited(&settings, pixels).4, Antialiasing::None);
    }
}
