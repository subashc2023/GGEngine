//! The settings screen's rows: what each setting is called, says, holds and does.
//!
//! A [`Setting`] is one row. Matches over it are exhaustive, so a new setting can't be shown
//! without its label, its help and what it changes.

use std::fmt::Write as _;
use std::num::NonZeroU32;

use gg_renderer::MIN_RENDER_SCALE;

use super::{Gpus, Launch};
use crate::audio::Speaker;
use crate::player_settings::{BRIGHTNESS, LOOK, PAPER_WHITE, PEAK, POINTER, TEXT};
use crate::{
    AntialiasingChoice, ColorFilter, Context, DisplayLight, GameSetting, GameSettingKind, Graphics,
    Hdr, Monitor, PadKind, PlayerSettings, ShadowChoice, WindowMode,
};

/// The settings screen's pages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum Tab {
    #[default]
    Display,
    Graphics,
    Audio,
    Controls,
    Accessibility,
    /// The game's own settings, if it has any.
    Game,
    /// The launcher's, a few of the others' ([`launcher`](super::settings::launcher)). Last, and
    /// not among [`Tab::ALL`], those of the settings page.
    Launch,
}

impl Tab {
    pub(super) const ALL: [Self; 6] = [
        Self::Display,
        Self::Graphics,
        Self::Audio,
        Self::Controls,
        Self::Accessibility,
        Self::Game,
    ];

    /// Its key in the page's list of tabs.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Display => "display",
            Self::Graphics => "graphics",
            Self::Audio => "audio",
            Self::Controls => "controls",
            Self::Accessibility => "accessibility",
            Self::Game => "game",
            Self::Launch => "launch",
        }
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Display => "Display",
            Self::Graphics => "Graphics",
            Self::Audio => "Audio",
            Self::Controls => "Controls",
            Self::Accessibility => "Accessibility",
            Self::Game => "Game",
            Self::Launch => "Launcher",
        }
    }

    /// Its settings in their groups, each group's name first, which an empty one has no heading
    /// for. Those that aren't there in this run are left out as it's shown ([`Setting::shows`]).
    pub(super) fn groups(self) -> &'static [(&'static str, &'static [Setting])] {
        use Setting as S;
        match self {
            Self::Display => &[
                (
                    "Window",
                    &[
                        S::WindowMode,
                        S::Display,
                        S::WindowSize,
                        S::PauseInBackground,
                        S::Launcher,
                    ],
                ),
                ("Picture", &[S::Brightness, S::Hdr, S::PaperWhite, S::Peak]),
                ("Frame rate", &[S::Vsync, S::MaxFps, S::ShowFps]),
            ],
            Self::Graphics => &[
                (
                    "Quality",
                    &[
                        S::Preset,
                        S::RenderScale,
                        S::DynamicResolution,
                        S::Antialiasing,
                        S::Shadows,
                    ],
                ),
                (
                    "Lighting",
                    &[
                        S::GlobalIllumination,
                        S::AmbientOcclusion,
                        S::Reflections,
                        S::VolumetricFog,
                        S::Bloom,
                    ],
                ),
                ("Effects", &[S::DepthOfField, S::MotionBlur, S::LensEffects]),
                ("Hardware", &[S::Gpu]),
            ],
            Self::Audio => &[
                ("Output", &[S::Sound, S::Speakers]),
                (
                    "Volume",
                    &[
                        S::MainVolume,
                        S::MusicVolume,
                        S::SoundsVolume,
                        S::InterfaceVolume,
                        S::MuteInBackground,
                    ],
                ),
            ],
            Self::Controls => &[
                ("Mouse", &[S::LookSensitivity, S::InvertLook]),
                (
                    "Cursor",
                    &[S::SoftwarePointer, S::PointerSize, S::ConfinePointer],
                ),
                (
                    "Controller",
                    &[
                        S::Prompts,
                        S::StickSensitivity,
                        S::InvertStick,
                        S::Vibration,
                    ],
                ),
            ],
            Self::Accessibility => &[
                ("Visual", &[S::TextSize, S::ColorFilter]),
                ("Motion", &[S::ReduceMotion, S::CameraShake]),
                ("Audio", &[S::Mono]),
            ],
            Self::Game => &[],
            // One group without a heading, so that the rows fit in the view.
            Self::Launch => &[(
                "",
                &[
                    S::WindowMode,
                    S::Display,
                    S::WindowSize,
                    S::Vsync,
                    S::Preset,
                    S::Gpu,
                    S::Sound,
                    S::Speakers,
                    S::Prompts,
                    S::Launcher,
                ],
            )],
        }
    }

    /// Its settings, in order.
    pub(super) fn settings(self) -> impl Iterator<Item = Setting> {
        self.groups()
            .iter()
            .flat_map(|(_, settings)| *settings)
            .copied()
    }
}

/// What a first run asks before the title: what decides whether the rest can be seen and heard, and
/// the graphics it picked ([`tune`](super::tune)).
pub(super) const FIRST: [Setting; 8] = [
    Setting::Brightness,
    Setting::Hdr,
    Setting::Preset,
    Setting::RenderScale,
    Setting::MainVolume,
    Setting::TextSize,
    Setting::ColorFilter,
    Setting::ReduceMotion,
];

/// The lights that the pictures HDR is set by show, in nits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Lights {
    /// The display's peak: what the OS says of it, else the player's.
    pub(super) peak: f32,
    /// Three lights from the paper white up to the peak, each as many times the one before.
    pub(super) steps: [f32; 3],
}

impl Lights {
    pub(super) fn read(cx: &Context) -> Self {
        let settings = cx.player_settings();
        Self::of(
            settings.paper_white,
            cx.display_peak().unwrap_or(settings.peak),
        )
    }

    fn of(white: f32, peak: f32) -> Self {
        let peak = peak.max(white);
        let third = crate::math::libm::cbrtf(peak / white);
        Self {
            peak,
            steps: [white * third, white * third * third, peak],
        }
    }

    /// Sets them in a page's data: `peak`, and `light_a`, `light_b` and `light_c`.
    pub(super) fn set(self, here: &mut super::screen::Here<'_>) {
        let [a, b, c] = self.steps;
        here.set("peak", self.peak);
        here.set("light_a", a);
        here.set("light_b", b);
        here.set("light_c", c);
    }
}

/// A setting of the engine's, a row of the settings screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Setting {
    WindowMode,
    Display,
    WindowSize,
    Launcher,
    Vsync,
    MaxFps,
    Hdr,
    PaperWhite,
    Peak,
    Brightness,
    ShowFps,
    Gpu,
    Preset,
    RenderScale,
    DynamicResolution,
    Antialiasing,
    Shadows,
    GlobalIllumination,
    AmbientOcclusion,
    Reflections,
    VolumetricFog,
    Bloom,
    DepthOfField,
    MotionBlur,
    LensEffects,
    Sound,
    Speakers,
    MainVolume,
    MusicVolume,
    SoundsVolume,
    InterfaceVolume,
    MuteInBackground,
    LookSensitivity,
    InvertLook,
    Prompts,
    StickSensitivity,
    InvertStick,
    Vibration,
    SoftwarePointer,
    PointerSize,
    ConfinePointer,
    PauseInBackground,
    TextSize,
    ColorFilter,
    ReduceMotion,
    CameraShake,
    Mono,
}

/// What the window and its displays are, as the settings screen last read them.
#[derive(Clone, Debug, Default)]
pub(super) struct Screens {
    /// `None` in a run without a window.
    pub(super) mode: Option<WindowMode>,
    pub(super) monitors: Vec<Monitor>,
    /// The monitor the window is on, among `monitors`.
    pub(super) monitor: usize,
    /// The view's size in physical pixels.
    pub(super) size: [u32; 2],
    /// Whether the display takes HDR.
    pub(super) hdr: bool,
    /// The display's peak now, where the OS says ([`Context::display_peak`]). HDR follows it there,
    /// so the player sets none.
    pub(super) peak: Option<f32>,
    /// What the OS says of the display's light ([`Context::display_light`]), which HDR's settings
    /// start from.
    pub(super) light: DisplayLight,
    /// Whether frames wait for the display whatever's asked ([`Context::vsync_forced`]).
    pub(super) vsync_forced: bool,
    /// Whether the window's display is dense ([`DENSE`]), so that the view renders fewer pixels
    /// than it shows until the player sets a scale. Not where it shows pixel art ([`dense`]).
    pub(super) dense: bool,
    /// The output devices, as the sound's thread last listed them.
    pub(super) speakers: Vec<Speaker>,
    pub(super) gpus: Gpus,
    /// Whether the game has a launcher ([`FrontEnd::launcher`](crate::FrontEnd::launcher)).
    pub(super) launcher: bool,
}

/// Physical pixels per logical pixel from which a display is dense, as a Retina display is.
const DENSE: f64 = 2.0;

/// Whether `cx`'s window is on a dense display, as [`Screens::dense`] says, without asking the
/// system for the rest. Not in a run without a window.
///
/// Nor while the view sees through a camera's [`PixelArt`](crate::PixelArt). Its texels are whole
/// pixels of the view, so fewer pixels would blur their edges and have them shimmer as it moves.
pub(crate) fn dense(cx: &Context) -> bool {
    if cx.sees_pixel_art() {
        return false;
    }
    #[cfg(test)]
    if let Some(window) = &cx.ui.front.window {
        return window.dense;
    }
    cx.window().is_some_and(|window| window.scale() >= DENSE)
}

/// The settings as they are by default on the machine of `settings`, on a display whose light is
/// `light`: the first run picked their graphics, and HDR's start from the light, to the sliders'
/// steps. The render scale is the display's ([`PlayerSettings::render_scale`]).
fn defaults(settings: &PlayerSettings, light: DisplayLight) -> PlayerSettings {
    let mut default = PlayerSettings::default();
    let picked = settings.picked_preset.as_deref();
    if let Some((_, preset)) = PRESETS.iter().find(|(name, _)| picked == Some(name)) {
        default.set_graphics(*preset);
    }
    let shown = [
        (Setting::Peak, light.peak, &mut default.peak),
        (
            Setting::PaperWhite,
            light.sdr_white,
            &mut default.paper_white,
        ),
    ];
    for (setting, light, value) in shown {
        if let Some(light) = light {
            let ([least, most], step) = setting.range();
            *value = stepped(light, least, most, step);
        }
    }
    default
}

impl Screens {
    /// Reads them. It asks the system, so it's for when a screen opens or a setting changes.
    ///
    /// In the launcher's run, the window is the game's as the player chose it, not the launcher's.
    pub(super) fn read(cx: &Context) -> Self {
        let screens = Self::read_window(cx);
        match &cx.ui.front.launch {
            Some(launch) => screens.launched(launch),
            None => screens,
        }
    }

    /// As the game's window will be, as its launcher's player chose it in `launch`.
    fn launched(self, launch: &Launch) -> Self {
        let filled = self
            .monitors
            .get(launch.monitor)
            .map(|monitor| monitor.size);
        let (mode, size) = match launch.fullscreen {
            true => (
                WindowMode::Fullscreen {
                    monitor: Some(launch.monitor),
                },
                filled.unwrap_or(launch.windowed),
            ),
            false => (WindowMode::Windowed, launch.windowed),
        };
        Self {
            mode: Some(mode),
            monitor: launch.monitor,
            size,
            ..self
        }
    }

    fn read_window(cx: &Context) -> Self {
        #[cfg(test)]
        if let Some(window) = &cx.ui.front.window {
            return window.clone();
        }
        let Some(window) = cx.window() else {
            return Self {
                size: cx.view().map_or([0; 2], |view| view.size),
                ..Self::default()
            };
        };
        Self {
            mode: Some(window.mode()),
            monitors: window.monitors(),
            monitor: window.monitor().unwrap_or(0),
            size: window.size(),
            hdr: cx.hdr_supported(),
            peak: cx.display_peak(),
            light: cx.display_light(),
            vsync_forced: cx.vsync_forced(),
            dense: dense(cx),
            speakers: cx.speakers().devices,
            gpus: cx.ui.front.gpus.clone(),
            launcher: (cx.ui.front.game.as_ref()).is_some_and(|game| game.launcher),
        }
    }

    /// The sizes offered for the window: [`SIZES`] that fit on its monitor.
    fn sizes(&self) -> impl Iterator<Item = [u32; 2]> + '_ {
        let most = self.monitors.get(self.monitor).map(|monitor| monitor.size);
        (SIZES.into_iter())
            .filter(move |size| most.is_none_or(|most| size[0] <= most[0] && size[1] <= most[1]))
    }

    /// As they'll be once the window does as `asked`.
    pub(super) fn with(&self, asked: WindowAsk) -> Self {
        let mut then = self.clone();
        match asked {
            WindowAsk::Size(size) => then.size = size,
            WindowAsk::Mode(mode) => {
                then.mode = Some(mode);
                if let WindowMode::Fullscreen { monitor } = mode {
                    then.monitor = monitor.unwrap_or(self.monitor);
                    let filled = self.monitors.get(then.monitor);
                    then.size = filled.map_or(self.size, |monitor| monitor.size);
                }
            }
        }
        then
    }

    /// What asks the window to go back to these from `asked`.
    pub(super) fn back(&self, asked: WindowAsk) -> WindowAsk {
        match (asked, self.mode) {
            (WindowAsk::Size(_), _) => WindowAsk::Size(self.size),
            (WindowAsk::Mode(_), Some(WindowMode::Fullscreen { .. })) => {
                let monitor = Some(self.monitor);
                WindowAsk::Mode(WindowMode::Fullscreen { monitor })
            }
            (WindowAsk::Mode(_), _) => WindowAsk::Mode(WindowMode::Windowed),
        }
    }
}

/// What a choice asks of the window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum WindowAsk {
    Mode(WindowMode),
    Size([u32; 2]),
}

impl WindowAsk {
    /// Asks it. The window follows in its own time, and may not.
    ///
    /// In the launcher's run, it's the player's choice of the game's window instead, at once.
    pub(super) fn ask(self, cx: &mut Context) {
        if let Some(launch) = &mut cx.ui.front.launch {
            match self {
                Self::Mode(WindowMode::Windowed) => launch.fullscreen = false,
                Self::Mode(WindowMode::Fullscreen { monitor }) => {
                    launch.fullscreen = true;
                    launch.monitor = monitor.unwrap_or(launch.monitor);
                }
                Self::Size(size) => launch.windowed = size,
            }
            return;
        }
        #[cfg(test)]
        if let Some(window) = &mut cx.ui.front.window {
            *window = window.with(self);
            return;
        }
        match (cx.window(), self) {
            (Some(window), Self::Mode(mode)) => window.set_mode(mode),
            (Some(window), Self::Size(size)) => window.set_size(size),
            (None, _) => {}
        }
    }
}

/// The window's sizes offered, in physical pixels.
const SIZES: [[u32; 2]; 8] = [
    [1280, 720],
    [1280, 800],
    [1600, 900],
    [1920, 1080],
    [1920, 1200],
    [2560, 1440],
    [3200, 1800],
    [3840, 2160],
];

/// The frame rate caps offered, before none.
const RATES: [u32; 8] = [30, 60, 90, 120, 144, 165, 240, 360];

/// How a row shows its value.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Shape {
    Toggle,
    Choice,
    Slider,
}

impl Shape {
    /// What the library's `SettingRow` calls it.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Toggle => "toggle",
            Self::Choice => "choice",
            Self::Slider => "slider",
        }
    }
}

/// The reference to `$settings`' field that `$setting` is, shared or `mut`, if it's one of those.
///
/// The render scale's is none, because it's the player's only once they set it
/// ([`Setting::number`]).
macro_rules! number {
    ($setting:expr, $settings:ident $(, $mut:tt)?) => {
        match $setting {
            Setting::PaperWhite => Some(&$($mut)? $settings.paper_white),
            Setting::Peak => Some(&$($mut)? $settings.peak),
            Setting::Brightness => Some(&$($mut)? $settings.brightness),
            Setting::MainVolume => Some(&$($mut)? $settings.main_volume),
            Setting::MusicVolume => Some(&$($mut)? $settings.music_volume),
            Setting::SoundsVolume => Some(&$($mut)? $settings.sounds_volume),
            Setting::InterfaceVolume => Some(&$($mut)? $settings.interface_volume),
            Setting::LookSensitivity => Some(&$($mut)? $settings.look_sensitivity),
            Setting::StickSensitivity => Some(&$($mut)? $settings.stick_sensitivity),
            Setting::Vibration => Some(&$($mut)? $settings.vibration),
            Setting::PointerSize => Some(&$($mut)? $settings.pointer_size),
            Setting::TextSize => Some(&$($mut)? $settings.text_size),
            Setting::CameraShake => Some(&$($mut)? $settings.camera_shake),
            _ => None,
        }
    };
}

/// Like [`number`], for what's on or off.
macro_rules! flag {
    ($setting:expr, $settings:ident $(, $mut:tt)?) => {
        match $setting {
            Setting::Vsync => Some(&$($mut)? $settings.vsync),
            Setting::Launcher => Some(&$($mut)? $settings.launcher),
            Setting::Hdr => Some(&$($mut)? $settings.hdr),
            Setting::ShowFps => Some(&$($mut)? $settings.show_fps),
            Setting::DynamicResolution => Some(&$($mut)? $settings.dynamic_resolution),
            Setting::GlobalIllumination => Some(&$($mut)? $settings.global_illumination),
            Setting::AmbientOcclusion => Some(&$($mut)? $settings.ambient_occlusion),
            Setting::Reflections => Some(&$($mut)? $settings.reflections),
            Setting::VolumetricFog => Some(&$($mut)? $settings.volumetric_fog),
            Setting::Bloom => Some(&$($mut)? $settings.bloom),
            Setting::DepthOfField => Some(&$($mut)? $settings.depth_of_field),
            Setting::MotionBlur => Some(&$($mut)? $settings.motion_blur),
            Setting::LensEffects => Some(&$($mut)? $settings.lens_effects),
            Setting::Sound => Some(&$($mut)? $settings.sound),
            Setting::MuteInBackground => Some(&$($mut)? $settings.mute_in_background),
            Setting::InvertLook => Some(&$($mut)? $settings.invert_look),
            Setting::InvertStick => Some(&$($mut)? $settings.invert_stick),
            Setting::Mono => Some(&$($mut)? $settings.mono),
            Setting::SoftwarePointer => Some(&$($mut)? $settings.software_pointer),
            Setting::ConfinePointer => Some(&$($mut)? $settings.confine_pointer),
            Setting::PauseInBackground => Some(&$($mut)? $settings.pause_in_background),
            Setting::ReduceMotion => Some(&$($mut)? $settings.reduce_motion),
            _ => None,
        }
    };
}

/// A graphics preset: what it's called, and what it sets.
///
/// The last is the highest of every setting it sets, and the defaults are it. None sets the render
/// scale, which is the display's until the player sets it ([`PlayerSettings::render_scale`]).
const PRESETS: [(&str, Graphics); 4] = [
    (
        "Performance",
        Graphics {
            antialiasing: AntialiasingChoice::Smaa,
            shadows: ShadowChoice::Low,
            ambient_occlusion: false,
            global_illumination: false,
            reflections: false,
            volumetric_fog: false,
            bloom: true,
            depth_of_field: false,
            motion_blur: false,
            lens_effects: false,
        },
    ),
    (
        "Balanced",
        Graphics {
            antialiasing: AntialiasingChoice::Game,
            shadows: ShadowChoice::High,
            ambient_occlusion: true,
            global_illumination: true,
            reflections: false,
            volumetric_fog: true,
            bloom: true,
            depth_of_field: true,
            motion_blur: false,
            lens_effects: true,
        },
    ),
    (
        "Quality",
        Graphics {
            antialiasing: AntialiasingChoice::Game,
            shadows: ShadowChoice::High,
            ambient_occlusion: true,
            global_illumination: true,
            reflections: true,
            volumetric_fog: true,
            bloom: true,
            depth_of_field: true,
            motion_blur: false,
            lens_effects: true,
        },
    ),
    (
        "Cinematic",
        Graphics {
            antialiasing: AntialiasingChoice::Game,
            shadows: ShadowChoice::VeryHigh,
            ambient_occlusion: true,
            global_illumination: true,
            reflections: true,
            volumetric_fog: true,
            bloom: true,
            depth_of_field: true,
            motion_blur: true,
            lens_effects: true,
        },
    ),
];

/// The preset of `graphics`, by its place among [`PRESETS`]. `None` for the player's own.
fn preset_of(graphics: Graphics) -> Option<usize> {
    PRESETS.iter().position(|(_, preset)| *preset == graphics)
}

/// Keeps the graphics of `settings` as the player's own, if they're no preset's, before a preset
/// takes their place.
fn keep_custom(settings: &mut PlayerSettings) {
    let graphics = settings.graphics();
    if preset_of(graphics).is_none() {
        settings.custom = Some(graphics);
    }
}

/// Takes `settings` a preset down. Returns the name of that one. `None` at the lowest, and for
/// graphics of the player's own.
pub(super) fn lower(settings: &mut PlayerSettings) -> Option<&'static str> {
    let at = preset_of(settings.graphics())?;
    let (name, lower) = PRESETS[at.checked_sub(1)?];
    settings.set_graphics(lower);
    Some(name)
}

/// Takes the render scale of `settings` down at the lowest preset, on a display that's `dense` or
/// not, where a frame took the GPU `ms` milliseconds. Returns the scale, which it keeps as picked.
///
/// The scale goes to what would take the GPU [`MOST`](super::tune::MOST) if the time went with the
/// pixels, by a step at least, and no lower than the slider's least. Frames' time also has a part
/// the pixels don't change, so the next timing may take it down again. `None` above the lowest
/// preset, at the least, and for a scale or graphics of the player's own.
pub(super) fn lower_scale(settings: &mut PlayerSettings, dense: bool, ms: f32) -> Option<f32> {
    if preset_of(settings.graphics()) != Some(0) || settings.render_scale.is_some() {
        return None;
    }
    let ([least, most], step) = Setting::RenderScale.range();
    let scale = settings.render_scale_on(dense);
    if scale < least + step * 0.5 {
        return None;
    }
    let fits = scale * (super::tune::MOST / ms).sqrt();
    let to = stepped(fits.min(scale - step), least, most, step);
    settings.picked_render_scale = Some(to);
    Some(to)
}

const ANTIALIASING: [(AntialiasingChoice, &str); 4] = [
    (AntialiasingChoice::Game, "Auto"),
    (AntialiasingChoice::Off, "Off"),
    (AntialiasingChoice::Smaa, "SMAA"),
    (AntialiasingChoice::Temporal, "TAA"),
];

const SHADOWS: [(ShadowChoice, &str); 3] = [
    (ShadowChoice::Low, "Low"),
    (ShadowChoice::High, "High"),
    (ShadowChoice::VeryHigh, "Ultra"),
];

const PROMPTS: [(Option<PadKind>, &str); 4] = [
    (None, "Auto"),
    (Some(PadKind::Xbox), "Xbox"),
    (Some(PadKind::PlayStation), "PlayStation"),
    (Some(PadKind::Nintendo), "Nintendo"),
];

const FILTERS: [(ColorFilter, &str); 4] = [
    (ColorFilter::Off, "Off"),
    (ColorFilter::Protanopia, "Protanopia"),
    (ColorFilter::Deuteranopia, "Deuteranopia"),
    (ColorFilter::Tritanopia, "Tritanopia"),
];

impl Setting {
    /// Its key in the page's list of rows.
    pub(super) fn id(self) -> &'static str {
        match self {
            Self::WindowMode => "window_mode",
            Self::Display => "display",
            Self::WindowSize => "window_size",
            Self::Launcher => "launcher",
            Self::Vsync => "vsync",
            Self::MaxFps => "max_fps",
            Self::Hdr => "hdr",
            Self::PaperWhite => "paper_white",
            Self::Peak => "peak",
            Self::Brightness => "brightness",
            Self::ShowFps => "show_fps",
            Self::Gpu => "gpu",
            Self::Preset => "preset",
            Self::RenderScale => "render_scale",
            Self::DynamicResolution => "dynamic_resolution",
            Self::Antialiasing => "antialiasing",
            Self::Shadows => "shadows",
            Self::GlobalIllumination => "global_illumination",
            Self::AmbientOcclusion => "ambient_occlusion",
            Self::Reflections => "reflections",
            Self::VolumetricFog => "volumetric_fog",
            Self::Bloom => "bloom",
            Self::DepthOfField => "depth_of_field",
            Self::MotionBlur => "motion_blur",
            Self::LensEffects => "lens_effects",
            Self::Sound => "sound",
            Self::Speakers => "speakers",
            Self::MainVolume => "main_volume",
            Self::MusicVolume => "music_volume",
            Self::SoundsVolume => "sounds_volume",
            Self::InterfaceVolume => "interface_volume",
            Self::MuteInBackground => "mute_in_background",
            Self::LookSensitivity => "look_sensitivity",
            Self::InvertLook => "invert_look",
            Self::Prompts => "prompts",
            Self::StickSensitivity => "stick_sensitivity",
            Self::InvertStick => "invert_stick",
            Self::Vibration => "vibration",
            Self::SoftwarePointer => "software_pointer",
            Self::PointerSize => "pointer_size",
            Self::ConfinePointer => "confine_pointer",
            Self::PauseInBackground => "pause_in_background",
            Self::TextSize => "text_size",
            Self::ColorFilter => "color_filter",
            Self::ReduceMotion => "reduce_motion",
            Self::CameraShake => "camera_shake",
            Self::Mono => "mono",
        }
    }

    /// The setting whose row has the key `id`.
    pub(super) fn of_id(id: &str) -> Option<Self> {
        let mut all = Tab::ALL.into_iter().flat_map(Tab::settings);
        all.find(|setting| setting.id() == id)
    }

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::WindowMode => "Window mode",
            Self::Display => "Monitor",
            Self::WindowSize => "Resolution",
            Self::Launcher => "Show launcher",
            Self::Vsync => "V-Sync",
            Self::MaxFps => "Frame rate limit",
            Self::Hdr => "HDR",
            Self::PaperWhite => "Paper white",
            Self::Peak => "Peak brightness",
            Self::Brightness => "Brightness",
            Self::ShowFps => "Show FPS",
            Self::Gpu => "GPU",
            Self::Preset => "Quality preset",
            Self::RenderScale => "Render resolution",
            Self::DynamicResolution => "Dynamic resolution",
            Self::Antialiasing => "Anti-aliasing",
            Self::Shadows => "Shadow quality",
            Self::GlobalIllumination => "Global illumination",
            Self::AmbientOcclusion => "Ambient occlusion",
            Self::Reflections => "Screen-space reflections",
            Self::VolumetricFog => "Volumetric fog",
            Self::Bloom => "Bloom",
            Self::DepthOfField => "Depth of field",
            Self::MotionBlur => "Motion blur",
            Self::LensEffects => "Lens effects",
            Self::Sound => "Sound",
            Self::Speakers => "Output device",
            Self::MainVolume => "Master volume",
            Self::MusicVolume => "Music volume",
            Self::SoundsVolume => "Sound effects",
            Self::InterfaceVolume => "UI sounds",
            Self::MuteInBackground => "Mute in background",
            Self::LookSensitivity => "Mouse sensitivity",
            Self::InvertLook => "Invert mouse Y-axis",
            Self::Prompts => "Button prompts",
            Self::StickSensitivity => "Controller sensitivity",
            Self::InvertStick => "Invert controller Y-axis",
            Self::Vibration => "Vibration",
            Self::SoftwarePointer => "Cursor",
            Self::PointerSize => "Cursor size",
            Self::ConfinePointer => "Lock cursor to window",
            Self::PauseInBackground => "Pause in background",
            Self::TextSize => "Text size",
            Self::ColorFilter => "Colorblind mode",
            Self::ReduceMotion => "Reduce motion",
            Self::CameraShake => "Camera shake",
            Self::Mono => "Mono audio",
        }
    }

    /// What it does, and when to change it, for the panel beside the rows.
    pub(super) fn help(self) -> &'static str {
        match self {
            Self::WindowMode => "Switches between borderless fullscreen and a window.",
            Self::Display => "Selects the monitor used in fullscreen.",
            Self::WindowSize => "Sets the window size. Drag its edges for other sizes.",
            Self::Launcher => "Shows the launcher each time the game starts.",
            Self::Vsync => "Syncs frames to the display to prevent tearing. Off lowers input lag.",
            Self::MaxFps => "Caps frames per second. A steady cap looks smoother.",
            Self::Hdr => "Shows brighter highlights on an HDR display.",
            Self::PaperWhite => "Adjust until the white panel matches your desktop's white.",
            Self::Peak => "Raise until the logo just disappears.",
            Self::Brightness => "Adjust until the logo is barely visible.",
            Self::ShowFps => "Shows the frame rate in the top-right corner.",
            Self::Gpu => "Selects the graphics card the game renders on.",
            Self::Preset => "Sets every graphics option except resolution.",
            Self::RenderScale => "Scales the 3D resolution. Lower values improve performance.",
            Self::DynamicResolution => "Lowers render resolution in heavy scenes to hold 60 FPS.",
            Self::Antialiasing => "Smooths jagged edges. TAA is smoothest; SMAA is sharpest.",
            Self::Shadows => "Sets shadow detail. Ultra uses 256 MB of video memory.",
            Self::GlobalIllumination => "Lets light bounce off surfaces into shade. Off is faster.",
            Self::AmbientOcclusion => "Adds soft shadows where surfaces meet.",
            Self::Reflections => "Adds reflections to shiny surfaces. High performance cost.",
            Self::VolumetricFog => "Lets light shafts and lamps show in fog. Off is faster.",
            Self::Bloom => "Adds a glow around bright lights.",
            Self::DepthOfField => "Blurs objects outside the camera's focus.",
            Self::MotionBlur => "Blurs fast movement.",
            Self::LensEffects => "Adds film grain, vignetting and chromatic aberration.",
            Self::Sound => "Turns all sound on or off. Volumes stay as set.",
            Self::Speakers => "Selects the speakers or headphones to play on.",
            Self::MainVolume => "Sets the overall volume.",
            Self::MusicVolume => "Sets the music volume.",
            Self::SoundsVolume => "Sets the volume of game sounds.",
            Self::InterfaceVolume => "Sets the volume of menu sounds.",
            Self::MuteInBackground => "Mutes the game when it isn't in focus.",
            Self::LookSensitivity => "Sets how fast the mouse turns the camera.",
            Self::InvertLook => "Inverts vertical mouse look.",
            Self::Prompts => "Sets the controller buttons shown in prompts.",
            Self::StickSensitivity => "Sets how fast the stick turns the camera.",
            Self::InvertStick => "Inverts vertical stick look.",
            Self::Vibration => "Sets controller vibration strength.",
            Self::SoftwarePointer => {
                "System has the least lag. In-game shows in screen recordings."
            }
            Self::PointerSize => "Sets the cursor size.",
            Self::ConfinePointer => "Keeps the cursor on the game's monitor in fullscreen.",
            Self::PauseInBackground => "Pauses the game when it isn't in focus.",
            Self::TextSize => "Sets the size of menu and game text.",
            Self::ColorFilter => "Adjusts colors for red-green or blue-yellow colorblindness.",
            Self::ReduceMotion => "Replaces menu animations with fades.",
            Self::CameraShake => "Sets the strength of camera shake.",
            Self::Mono => "Plays the same sound in both ears.",
        }
    }

    /// Whether it has a row, as `screens` and `settings` are.
    pub(super) fn shows(self, settings: &PlayerSettings, screens: &Screens) -> bool {
        match self {
            Self::Hdr => screens.hdr,
            Self::PaperWhite => screens.hdr && settings.hdr,
            Self::Peak => screens.hdr && settings.hdr && screens.peak.is_none(),
            Self::Launcher => screens.launcher,
            // Only temporal antialiasing hides a change of scale ([`RenderData::frame_time`]).
            Self::DynamicResolution => matches!(
                settings.antialiasing,
                AntialiasingChoice::Game | AntialiasingChoice::Temporal
            ),
            _ => true,
        }
    }

    /// Why it can't be changed now, for the panel beside the rows. `None` if it can.
    pub(super) fn locked(self, screens: &Screens) -> Option<&'static str> {
        let windowed = screens.mode == Some(WindowMode::Windowed);
        match self {
            Self::ConfinePointer if cfg!(target_os = "macos") => Some("Not available on macOS."),
            Self::WindowMode | Self::Display | Self::WindowSize | Self::ConfinePointer
                if screens.mode.is_none() =>
            {
                Some("Not available without a window.")
            }
            Self::Display if screens.monitors.len() < 2 => Some("Only one monitor is connected."),
            Self::Display if windowed => Some("Available in fullscreen only."),
            Self::WindowSize if !windowed => Some("Available in windowed mode only."),
            Self::ConfinePointer if windowed => Some("Available in fullscreen only."),
            Self::Vsync if screens.vsync_forced => Some("Your graphics driver forces V-Sync on."),
            Self::Speakers if screens.speakers.is_empty() => Some("No output devices found."),
            Self::Gpu if screens.gpus.named => Some("Set by the --gpu option."),
            Self::Gpu if screens.gpus.names.len() < 2 => Some("Only one suitable GPU found."),
            _ => None,
        }
    }

    pub(super) fn shape(self) -> Shape {
        let settings = PlayerSettings::default();
        if self == Self::SoftwarePointer {
            Shape::Choice
        } else if flag!(self, settings).is_some() {
            Shape::Toggle
        } else if self == Self::RenderScale || number!(self, settings).is_some() {
            Shape::Slider
        } else {
            Shape::Choice
        }
    }

    /// Whether it's on, for a toggle.
    pub(super) fn on(self, settings: &PlayerSettings) -> bool {
        flag!(self, settings).is_some_and(|&on| on)
    }

    /// A slider's least, most and step.
    fn range(self) -> ([f32; 2], f32) {
        match self {
            Self::PaperWhite => (PAPER_WHITE, 1.0),
            Self::Peak => (PEAK, 50.0),
            Self::Brightness => (BRIGHTNESS, 0.05),
            Self::RenderScale => ([MIN_RENDER_SCALE.max(0.5), 1.0], 0.05),
            Self::LookSensitivity | Self::StickSensitivity => (LOOK, 0.1),
            Self::PointerSize => (POINTER, 0.25),
            Self::TextSize => (TEXT, 0.1),
            _ => ([0.0, 1.0], 0.05),
        }
    }

    /// How many steps its slider has from end to end. None for what's no slider.
    pub(super) fn steps(self) -> f32 {
        match self.shape() {
            Shape::Slider => {
                let ([least, most], step) = self.range();
                (most - least) / step
            }
            Shape::Toggle | Shape::Choice => 0.0,
        }
    }

    /// A slider's value on the display of `screens`. `None` for what's no slider.
    fn number(self, settings: &PlayerSettings, screens: &Screens) -> Option<f32> {
        match self {
            Self::RenderScale => Some(settings.render_scale_on(screens.dense)),
            _ => number!(self, settings).copied(),
        }
    }

    /// Sets a slider's value to `to`, on the display of `screens`. Returns whether it changed. The
    /// render scale becomes the player's once it moves.
    fn set_number(self, to: f32, settings: &mut PlayerSettings, screens: &Screens) -> bool {
        if self == Self::RenderScale {
            let moved = settings.render_scale_on(screens.dense) != to;
            if moved {
                settings.render_scale = Some(to);
            }
            return moved;
        }
        number!(self, settings, mut).is_some_and(|value| std::mem::replace(value, to) != to)
    }

    /// How far along a slider is on the display of `screens`, from 0 to 1.
    pub(super) fn fraction(self, settings: &PlayerSettings, screens: &Screens) -> f32 {
        let ([least, most], _) = self.range();
        let value = self.number(settings, screens).unwrap_or(least);
        ((value - least) / (most - least)).clamp(0.0, 1.0)
    }

    /// Sets a slider to the step nearest `fraction` along, on the display of `screens`. Returns
    /// whether it changed.
    pub(super) fn slide(
        self,
        fraction: f32,
        settings: &mut PlayerSettings,
        screens: &Screens,
    ) -> bool {
        if self.number(settings, screens).is_none() {
            return false;
        }
        let ([least, most], step) = self.range();
        let to = stepped(
            least + fraction.clamp(0.0, 1.0) * (most - least),
            least,
            most,
            step,
        );
        self.set_number(to, settings, screens)
    }

    /// Its choice and how many there are, for a choice. A count of 0 has none.
    ///
    /// A choice at the count or past it is none of those offered, such as a window the player
    /// dragged to a size of their own.
    fn choice(self, settings: &PlayerSettings, screens: &Screens) -> (usize, usize) {
        let place = |at: Option<usize>, count: usize| (at.unwrap_or(count), count);
        match self {
            Self::WindowMode => match screens.mode {
                Some(WindowMode::Windowed) => (0, 2),
                Some(WindowMode::Fullscreen { .. }) => (1, 2),
                // A run without a window renders its whole view.
                None => (1, 0),
            },
            Self::Display => (screens.monitor, screens.monitors.len()),
            Self::WindowSize => place(
                screens.sizes().position(|size| size == screens.size),
                screens.sizes().count(),
            ),
            Self::MaxFps => match settings.max_fps {
                Some(rate) => place(
                    RATES.iter().position(|&offered| offered == rate.get()),
                    RATES.len() + 1,
                ),
                None => (RATES.len(), RATES.len() + 1),
            },
            // Custom follows the presets, once there are graphics of the player's own.
            Self::Preset => {
                let at = preset_of(settings.graphics());
                let custom = at.is_none() || settings.custom.is_some();
                (
                    at.unwrap_or(PRESETS.len()),
                    PRESETS.len() + usize::from(custom),
                )
            }
            Self::Antialiasing => {
                let now = settings.antialiasing;
                let at = ANTIALIASING.iter().position(|&(choice, _)| choice == now);
                place(at, ANTIALIASING.len())
            }
            Self::Shadows => {
                let now = settings.shadows;
                let at = SHADOWS.iter().position(|&(choice, _)| choice == now);
                place(at, SHADOWS.len())
            }
            // The engine's pick, then each GPU.
            Self::Gpu => {
                let names = &screens.gpus.names;
                let at = match &settings.gpu {
                    None => Some(0),
                    Some(name) => {
                        (names.iter().position(|offered| offered == name)).map(|at| at + 1)
                    }
                };
                place(at, names.len() + 1)
            }
            // The system's default, then each device.
            Self::Speakers => {
                let devices = &screens.speakers;
                let at = match &settings.speakers {
                    None => Some(0),
                    Some(id) => {
                        (devices.iter().position(|device| device.id == *id)).map(|at| at + 1)
                    }
                };
                place(at, devices.len() + 1)
            }
            Self::Prompts => {
                let now = settings.prompts;
                let at = PROMPTS.iter().position(|&(kind, _)| kind == now);
                place(at, PROMPTS.len())
            }
            Self::SoftwarePointer => (usize::from(settings.software_pointer), 2),
            Self::ColorFilter => {
                let now = settings.color_filter;
                let at = FILTERS.iter().position(|&(filter, _)| filter == now);
                place(at, FILTERS.len())
            }
            _ => (0, 0),
        }
    }

    /// Takes choice `at` of those offered. Returns what it asks of the window, if anything.
    fn choose(
        self,
        at: usize,
        settings: &mut PlayerSettings,
        screens: &Screens,
    ) -> Option<WindowAsk> {
        match self {
            Self::WindowMode => {
                let mode = match at {
                    0 => WindowMode::Windowed,
                    _ => WindowMode::Fullscreen { monitor: None },
                };
                return Some(WindowAsk::Mode(mode));
            }
            Self::Display => {
                let monitor = Some(at);
                return Some(WindowAsk::Mode(WindowMode::Fullscreen { monitor }));
            }
            Self::WindowSize => return screens.sizes().nth(at).map(WindowAsk::Size),
            Self::MaxFps => settings.max_fps = RATES.get(at).copied().and_then(NonZeroU32::new),
            Self::Preset => {
                keep_custom(settings);
                match PRESETS.get(at) {
                    Some(&(_, preset)) => settings.set_graphics(preset),
                    None => settings.set_graphics(settings.custom.unwrap_or(settings.graphics())),
                }
            }
            Self::Antialiasing => settings.antialiasing = ANTIALIASING[at].0,
            Self::Shadows => settings.shadows = SHADOWS[at].0,
            Self::Gpu => {
                settings.gpu =
                    (at.checked_sub(1)).and_then(|at| screens.gpus.names.get(at).cloned());
            }
            Self::Speakers => {
                let device = at.checked_sub(1).and_then(|at| screens.speakers.get(at));
                settings.speakers = device.map(|device| device.id.clone());
            }
            Self::Prompts => settings.prompts = PROMPTS[at].0,
            Self::SoftwarePointer => settings.software_pointer = at == 1,
            Self::ColorFilter => settings.color_filter = FILTERS[at].0,
            _ => {}
        }
        None
    }

    /// Steps it `by` one way or the other. Returns whether it changed, and what it asks of the
    /// window.
    ///
    /// Sliders stop at their ends. A toggle flips either way. Choices go round, if `round`: a held
    /// key stops at the end instead.
    pub(super) fn step(
        self,
        by: i32,
        round: bool,
        settings: &mut PlayerSettings,
        screens: &Screens,
    ) -> (bool, Option<WindowAsk>) {
        match self.shape() {
            Shape::Toggle => {
                let on = flag!(self, settings, mut).expect("a toggle is a flag");
                *on = !*on;
                (true, None)
            }
            Shape::Slider => {
                let ([least, most], step) = self.range();
                let value = self
                    .number(settings, screens)
                    .expect("a slider is a number");
                let to = stepped(value + by as f32 * step, least, most, step);
                (self.set_number(to, settings, screens), None)
            }
            Shape::Choice => {
                let (at, count) = self.choice(settings, screens);
                match next(at, count, by, round) {
                    Some(to) => (true, self.choose(to, settings, screens)),
                    None => (false, None),
                }
            }
        }
    }

    /// Puts it back as it is by default on this machine and the display of `screens`
    /// ([`defaults`]). Returns whether it changed. What's the window's stays.
    pub(super) fn reset(self, settings: &mut PlayerSettings, screens: &Screens) -> bool {
        let default = defaults(settings, screens.light);
        let before = settings.clone();
        if let (Some(value), Some(to)) = (number!(self, settings, mut), number!(self, default)) {
            *value = *to;
        } else if let (Some(on), Some(to)) = (flag!(self, settings, mut), flag!(self, default)) {
            *on = *to;
        } else {
            match self {
                Self::RenderScale => settings.render_scale = default.render_scale,
                Self::MaxFps => settings.max_fps = default.max_fps,
                Self::Preset => {
                    keep_custom(settings);
                    settings.set_graphics(default.graphics());
                }
                Self::Antialiasing => settings.antialiasing = default.antialiasing,
                Self::Shadows => settings.shadows = default.shadows,
                Self::Gpu => settings.gpu = default.gpu,
                Self::Speakers => settings.speakers = default.speakers,
                Self::Prompts => settings.prompts = default.prompts,
                Self::ColorFilter => settings.color_filter = default.color_filter,
                _ => {}
            }
        }
        *settings != before
    }

    /// Whether it isn't as it is by default, so that [`reset`](Self::reset) would change it.
    pub(super) fn changed(self, settings: &PlayerSettings, screens: &Screens) -> bool {
        self.reset(&mut settings.clone(), screens)
    }

    /// Writes its value onto `into`, as the row shows it.
    pub(super) fn write(self, settings: &PlayerSettings, screens: &Screens, into: &mut String) {
        let written = match self {
            // Where the OS says the display's peak, no light is absolute: the paper white is a
            // share of the desktop's white.
            Self::PaperWhite if screens.peak.is_some() => {
                let share = settings.paper_white / Hdr::default().paper_white;
                write!(into, "{:.0}%", share * 100.0)
            }
            Self::PaperWhite | Self::Peak => {
                let nits = number!(self, settings).copied().unwrap_or(0.0);
                write!(into, "{nits:.0} nits")
            }
            Self::LookSensitivity => write!(into, "{:.1}", settings.look_sensitivity),
            Self::StickSensitivity => write!(into, "{:.1}", settings.stick_sensitivity),
            _ => match self.shape() {
                Shape::Toggle if self.on(settings) => write!(into, "On"),
                Shape::Toggle => write!(into, "Off"),
                Shape::Slider => {
                    let value = self.number(settings, screens).unwrap_or(0.0);
                    write!(into, "{:.0}%", value * 100.0)
                }
                Shape::Choice => self.write_choice(settings, screens, into),
            },
        };
        written.expect("a string takes any text");
    }

    fn write_choice(
        self,
        settings: &PlayerSettings,
        screens: &Screens,
        into: &mut String,
    ) -> std::fmt::Result {
        let (at, _) = self.choice(settings, screens);
        match self {
            Self::WindowMode => into.write_str(["Windowed", "Fullscreen"][at.min(1)]),
            // Systems give displays names of any length, so the panel beside the rows has those.
            Self::Display => write!(into, "Monitor {}", at + 1),
            Self::WindowSize => write!(into, "{} × {}", screens.size[0], screens.size[1]),
            Self::MaxFps => match settings.max_fps {
                Some(rate) => write!(into, "{rate} FPS"),
                None => into.write_str("Unlimited"),
            },
            Self::Preset => into.write_str(PRESETS.get(at).map_or("Custom", |(name, _)| name)),
            Self::Antialiasing => into.write_str(ANTIALIASING[at].1),
            Self::Shadows => into.write_str(SHADOWS[at].1),
            Self::Gpu => match at.checked_sub(1) {
                None => into.write_str("Auto"),
                Some(at) => into.write_str(
                    (screens.gpus.names.get(at)).map_or("Not available", String::as_str),
                ),
            },
            Self::Speakers => match at.checked_sub(1) {
                None => into.write_str("System default"),
                Some(at) => into.write_str(
                    (screens.speakers.get(at)).map_or("Not connected", |device| &device.name),
                ),
            },
            Self::Prompts => into.write_str(PROMPTS[at].1),
            Self::SoftwarePointer => into.write_str(["System", "In-game"][at.min(1)]),
            Self::ColorFilter => into.write_str(FILTERS[at].1),
            _ => Ok(()),
        }
    }
}

/// `value` at the step from `least` nearest it, held between `least` and `most`.
///
/// Stepping from the least each time leaves no drift, so a slider comes back to its default.
fn stepped(value: f32, least: f32, most: f32, step: f32) -> f32 {
    let steps = ((value - least) / step).round();
    // To a ten-thousandth, so a file and a screen show 0.35 and not 0.35000002.
    let value = ((least + steps * step) * 10_000.0).round() / 10_000.0;
    value.clamp(least, most)
}

/// The choice `by` from `at` of `count`, or `None` where there's no other. Past an end it goes
/// round, if `round`. From a choice that's none of them, at `count`, it goes to the nearest end.
fn next(at: usize, count: usize, by: i32, round: bool) -> Option<usize> {
    if count == 0 {
        return None;
    }
    if at >= count {
        return Some(if by < 0 { count - 1 } else { 0 });
    }
    let to = at as i64 + i64::from(by);
    let last = count as i64 - 1;
    let to = if round && to < 0 {
        last
    } else if round && to > last {
        0
    } else {
        to.clamp(0, last)
    } as usize;
    (to != at).then_some(to)
}

impl GameSetting {
    pub(super) fn shape(&self) -> Shape {
        match self.kind {
            GameSettingKind::Toggle { .. } => Shape::Toggle,
            GameSettingKind::Choice { .. } => Shape::Choice,
            GameSettingKind::Slider { .. } => Shape::Slider,
        }
    }

    /// Like [`Setting::steps`].
    pub(super) fn steps(&self) -> f32 {
        match self.kind {
            GameSettingKind::Slider {
                range: [least, most],
                step,
                ..
            } => (most - least) / step,
            _ => 0.0,
        }
    }

    pub(super) fn default_value(&self) -> f32 {
        match self.kind {
            GameSettingKind::Toggle { default } => f32::from(u8::from(default)),
            GameSettingKind::Choice { default, .. } => default as f32,
            GameSettingKind::Slider { default, .. } => default,
        }
    }

    pub(crate) fn value(&self, settings: &PlayerSettings) -> f32 {
        let kept = settings.game.get(&self.name).copied();
        kept.unwrap_or_else(|| self.default_value())
    }

    pub(super) fn fraction(&self, settings: &PlayerSettings) -> f32 {
        match self.kind {
            GameSettingKind::Slider {
                range: [least, most],
                ..
            } => ((self.value(settings) - least) / (most - least)).clamp(0.0, 1.0),
            _ => self.value(settings),
        }
    }

    /// Sets it to `value`. Returns whether it changed.
    pub(super) fn set(&self, value: f32, settings: &mut PlayerSettings) -> bool {
        let before = self.value(settings);
        settings.game.insert(self.name.clone(), value);
        before != value
    }

    /// Like [`Setting::slide`].
    pub(super) fn slide(&self, fraction: f32, settings: &mut PlayerSettings) -> bool {
        match self.kind {
            GameSettingKind::Slider {
                range: [least, most],
                step,
                ..
            } => {
                let value = least + fraction.clamp(0.0, 1.0) * (most - least);
                self.set(stepped(value, least, most, step), settings)
            }
            _ => false,
        }
    }

    /// Like [`Setting::step`].
    pub(super) fn step(&self, by: i32, round: bool, settings: &mut PlayerSettings) -> bool {
        let now = self.value(settings);
        match &self.kind {
            GameSettingKind::Toggle { .. } => self.set(1.0 - now, settings),
            GameSettingKind::Choice { options, .. } => {
                let to = next(now.max(0.0) as usize, options.len(), by, round);
                to.is_some_and(|to| self.set(to as f32, settings))
            }
            &GameSettingKind::Slider {
                range: [least, most],
                step,
                ..
            } => self.set(stepped(now + by as f32 * step, least, most, step), settings),
        }
    }

    /// Like [`Setting::reset`].
    pub(super) fn reset(&self, settings: &mut PlayerSettings) -> bool {
        let before = self.value(settings);
        settings.game.remove(&self.name);
        before != self.value(settings)
    }

    /// Like [`Setting::write`].
    pub(super) fn write(&self, settings: &PlayerSettings, into: &mut String) {
        let now = self.value(settings);
        let written = match &self.kind {
            GameSettingKind::Toggle { .. } if now > 0.0 => into.write_str("On"),
            GameSettingKind::Toggle { .. } => into.write_str("Off"),
            GameSettingKind::Choice { options, .. } => {
                let option = options.get(now.max(0.0) as usize);
                into.write_str(option.map_or("", String::as_str))
            }
            GameSettingKind::Slider { step, .. } if *step >= 1.0 => write!(into, "{now:.0}"),
            GameSettingKind::Slider { .. } => write!(into, "{now:.2}"),
        };
        written.expect("a string takes any text");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::front_end::Opens;
    use crate::front_end::testing::screens;
    use crate::render_thread::Extracted;

    const FULL: WindowMode = WindowMode::Fullscreen { monitor: Some(0) };

    fn all() -> impl Iterator<Item = Setting> {
        Tab::ALL.into_iter().flat_map(Tab::settings)
    }

    fn written(setting: Setting, settings: &PlayerSettings, screens: &Screens) -> String {
        let mut value = String::new();
        setting.write(settings, screens, &mut value);
        value
    }

    /// Each setting is on one page, can be changed in some run, and says what it is, what it does
    /// and what it's set to.
    #[test]
    fn every_setting_shows_once_and_says_what_it_is() {
        let settings = PlayerSettings {
            hdr: true,
            ..PlayerSettings::default()
        };
        let (windowed, full) = (screens(WindowMode::Windowed), screens(FULL));
        let mut labels = std::collections::HashSet::new();
        for setting in all() {
            assert!(labels.insert(setting.label()), "{setting:?} shows twice");
            assert!(setting.help().ends_with('.'), "{setting:?}");
            assert_eq!(Setting::of_id(setting.id()), Some(setting));
            assert!(setting.shows(&settings, &windowed), "{setting:?}");
            let open = [&windowed, &full].map(|screens| setting.locked(screens).is_none());
            let mac = setting == Setting::ConfinePointer && cfg!(target_os = "macos");
            assert!(open.contains(&true) || mac, "{setting:?} never changes");
            let value = written(setting, &settings, &windowed);
            assert!(!value.is_empty(), "{setting:?} shows no value");
        }
        assert_eq!(labels.len(), 47);
        // Without a window there's none to change, nor HDR.
        let none = Screens::default();
        let hidden = all().filter(|setting| !setting.shows(&settings, &none));
        assert_eq!(hidden.count(), 4, "HDR's, and the launcher's without one");
        let locked = all().filter(|setting| setting.locked(&none).is_some());
        assert_eq!(
            locked.count(),
            6,
            "the window's three, the pointer's hold, the speakers and the GPU"
        );
        // What changes only a window says why not in fullscreen, and the other way round.
        assert!(Setting::WindowSize.locked(&full).is_some());
        assert!(Setting::Display.locked(&windowed).is_some());
        // V-sync says why not where a driver always has it.
        let forced = Screens {
            vsync_forced: true,
            ..full.clone()
        };
        assert!(Setting::Vsync.locked(&forced).is_some());
        // White and peak show only while HDR is on.
        let off = PlayerSettings::default();
        assert!(Setting::Hdr.shows(&off, &windowed) && !Setting::Peak.shows(&off, &windowed));
        // Where the OS says the display's peak, the player sets none, and white is a share of the
        // desktop's.
        let told = Screens {
            peak: Some(812.0),
            ..windowed.clone()
        };
        assert!(!Setting::Peak.shows(&settings, &told));
        assert!(Setting::PaperWhite.shows(&settings, &told));
        let white = |screens: &Screens| written(Setting::PaperWhite, &settings, screens);
        assert_eq!([&windowed, &told].map(white), ["203 nits", "100%"]);
    }

    /// The pictures' lights go from the paper white to the peak in even steps, and a peak below
    /// the paper white is the paper white.
    #[test]
    fn the_pictures_lights_step_evenly_to_the_peak() {
        let lights = Lights::of(100.0, 800.0);
        assert_eq!((lights.peak, lights.steps), (800.0, [200.0, 400.0, 800.0]));
        let low = Lights::of(300.0, 100.0);
        assert_eq!((low.peak, low.steps), (300.0, [300.0; 3]));
    }

    /// What asks the window to go back leaves it as it was, from any change.
    #[test]
    fn a_window_goes_back_to_what_it_was() {
        let before = [screens(WindowMode::Windowed), screens(FULL)];
        let full = |monitor| WindowAsk::Mode(WindowMode::Fullscreen { monitor });
        for before in before {
            for asked in [
                WindowAsk::Mode(WindowMode::Windowed),
                full(None),
                full(Some(1)),
                WindowAsk::Size([1920, 1080]),
            ] {
                let changed = before.with(asked);
                let after = changed.with(before.back(asked));
                if let WindowAsk::Size(size) = asked {
                    assert_eq!(changed.size, size);
                    assert_eq!(after.size, before.size);
                }
                assert_eq!(after.mode, before.mode, "{asked:?}");
                // The system puts a window back where it was.
                if before.mode == Some(FULL) {
                    assert_eq!(after.monitor, before.monitor, "{asked:?}");
                }
            }
        }
    }

    /// A step of each setting changes the player's settings or asks it of the window, and changes
    /// what the row shows. Reset takes the settings back.
    #[test]
    fn a_step_of_every_setting_does_something_and_resets() {
        for setting in all() {
            let screens = match setting {
                Setting::Display => screens(FULL),
                _ => screens(WindowMode::Windowed),
            };
            // Up from its least, or down from its most.
            let default = PlayerSettings::default();
            let mut settings = default.clone();
            let before = written(setting, &default, &screens);
            let (mut changed, mut asks) = setting.step(1, false, &mut settings, &screens);
            if !changed {
                (changed, asks) = setting.step(-1, false, &mut settings, &screens);
            }
            assert!(changed, "{setting:?}");
            if let Some(ask) = asks {
                assert_eq!(settings, default, "{setting:?} is the window's");
                assert_ne!(
                    written(setting, &settings, &screens.with(ask)),
                    before,
                    "{setting:?}"
                );
                continue;
            }
            assert_ne!(settings, default, "{setting:?}");
            assert_ne!(written(setting, &settings, &screens), before, "{setting:?}");
            assert!(setting.reset(&mut settings, &screens), "{setting:?}");
            assert_eq!(settings, default, "{setting:?}");
            assert!(!setting.reset(&mut settings, &screens), "{setting:?} again");
        }
    }

    /// HDR's settings go back to what the OS says of the display, to their sliders' steps, and to
    /// the defaults where it says nothing.
    #[test]
    fn hdr_resets_to_what_the_os_says_of_the_display() {
        let told = Screens {
            light: DisplayLight {
                peak: Some(456.0),
                sdr_white: Some(240.0),
            },
            ..screens(WindowMode::Windowed)
        };
        let mut settings = PlayerSettings {
            hdr: true,
            ..PlayerSettings::default()
        };
        for setting in [Setting::Peak, Setting::PaperWhite] {
            assert!(setting.changed(&settings, &told), "{setting:?}");
            assert!(setting.reset(&mut settings, &told), "{setting:?}");
        }
        assert_eq!((settings.peak, settings.paper_white), (450.0, 240.0));
        let untold = screens(WindowMode::Windowed);
        assert!(Setting::Peak.reset(&mut settings, &untold));
        assert_eq!(settings.peak, PlayerSettings::default().peak);
    }

    /// Graphics go back to the preset that the first run picked, each setting alone too. One that
    /// this engine doesn't have is as none. The render scale goes back to the display's, whatever
    /// the preset.
    #[test]
    fn graphics_reset_to_the_preset_picked_for_the_machine() {
        let none = Screens::default();
        let graphics = [Setting::Preset, Setting::RenderScale, Setting::Reflections];
        for (picked, reflections) in [
            (Some("Balanced"), false),
            (Some("Quality"), true),
            (Some("Ultra"), true),
            (None, true),
        ] {
            for setting in graphics {
                let mut settings = PlayerSettings {
                    render_scale: Some(0.5),
                    reflections: !reflections,
                    picked_preset: picked.map(str::to_owned),
                    ..PlayerSettings::default()
                };
                assert!(setting.reset(&mut settings, &none), "{setting:?}");
                let scaled = settings.render_scale.is_none();
                let reflects = settings.reflections == reflections;
                let wants = match setting {
                    Setting::RenderScale => (true, false),
                    _ => (false, true),
                };
                assert_eq!((scaled, reflects), wants, "{setting:?} of {picked:?}");
                assert!(!setting.changed(&settings, &none), "{setting:?} again");
            }
        }
    }

    /// A slider stops at both ends, comes back to where it was step for step, and goes where it's
    /// dragged.
    #[test]
    fn sliders_stop_at_their_ends_and_dont_drift() {
        let none = Screens::default();
        for setting in all().filter(|setting| setting.shape() == Shape::Slider) {
            let mut settings = PlayerSettings::default();
            setting.slide(1.0, &mut settings, &none);
            assert_eq!(setting.fraction(&settings, &none), 1.0, "{setting:?}");
            let steps = setting.steps().round() as usize;
            for (by, end) in [(-1, 0.0), (1, 1.0)] {
                for at in 0..steps {
                    let moved = setting.step(by, true, &mut settings, &none).0;
                    assert!(
                        moved,
                        "{setting:?} stopped at step {at} of {steps} toward {end}"
                    );
                }
                assert_eq!(setting.fraction(&settings, &none), end, "{setting:?}");
                assert!(
                    !setting.step(by, true, &mut settings, &none).0,
                    "{setting:?} past {end}"
                );
            }
            assert!(setting.slide(0.0, &mut settings, &none));
            assert_eq!(setting.fraction(&settings, &none), 0.0, "{setting:?}");
            assert!(!setting.slide(-1.0, &mut settings, &none), "past its end");
        }
    }

    /// A choice goes round on a fresh press and stops at its end while a key is held. One that's
    /// none of those offered, like a window dragged to another size, goes to the nearest end.
    #[test]
    fn choices_go_round_only_on_a_fresh_press() {
        let first = [1280, 720];
        let dragged = [1333, 777];
        let mut window = screens(WindowMode::Windowed);
        let mut settings = PlayerSettings::default();
        for (display, last) in [([2560, 1080], [1920, 1080]), ([1600, 1200], [1600, 900])] {
            window.monitors[0].size = display;
            for (size, by, round, to) in [
                (last, 1, true, Some(first)),
                (last, 1, false, None),
                (first, -1, true, Some(last)),
                (first, -1, false, None),
                (dragged, 1, true, Some(first)),
                (dragged, 1, false, Some(first)),
                (dragged, -1, false, Some(last)),
            ] {
                window.size = size;
                let step = Setting::WindowSize.step(by, round, &mut settings, &window);
                assert_eq!(
                    step,
                    (to.is_some(), to.map(WindowAsk::Size)),
                    "{size:?} on {display:?}, step {by}, round {round}"
                );
            }
        }
        window.monitors[0].size = [800, 600];
        assert_eq!(
            Setting::WindowSize.step(1, true, &mut settings, &window),
            (false, None)
        );
    }

    /// The highest preset sets each graphics setting it sets to its highest, and the defaults are
    /// it.
    #[test]
    fn the_highest_preset_is_the_highest_of_each() {
        let (_, highest) = PRESETS[PRESETS.len() - 1];
        let shadows = SHADOWS.last().map(|(choice, _)| *choice);
        assert_eq!(Some(highest.shadows), shadows);
        assert_eq!(highest, PlayerSettings::default().graphics());
    }

    /// A render scale the player never set is the display's: three quarters on a dense display.
    /// The presets and the preset's Reset leave it alone, and the scale leaves the preset. Once the
    /// player moves it, it's theirs on any display, until its Reset.
    #[test]
    fn an_unset_scale_is_the_displays_whatever_the_preset() {
        let other = Screens::default();
        let dense = Screens {
            dense: true,
            ..Screens::default()
        };
        let shown = |settings: &PlayerSettings| {
            [&dense, &other].map(|screens| written(Setting::RenderScale, settings, screens))
        };
        let mut settings = PlayerSettings::default();
        assert_eq!(shown(&settings), ["75%", "100%"]);
        assert_eq!(written(Setting::Preset, &settings, &dense), "Cinematic");
        assert!(!Setting::RenderScale.changed(&settings, &dense));
        assert!(!Setting::RenderScale.changed(&settings, &other));
        assert_eq!(lower(&mut settings), Some("Quality"));
        assert!(Setting::Preset.step(-1, false, &mut settings, &dense).0);
        assert_eq!(written(Setting::Preset, &settings, &dense), "Balanced");
        assert_eq!(settings.render_scale, None);
        let (moved, _) = Setting::RenderScale.step(-1, false, &mut settings, &dense);
        assert!(moved);
        assert_eq!(written(Setting::Preset, &settings, &dense), "Balanced");
        assert_eq!(shown(&settings), ["70%", "70%"]);
        settings.picked_preset = Some("Balanced".to_owned());
        assert!(!Setting::Preset.changed(&settings, &dense));
        assert!(Setting::RenderScale.changed(&settings, &other));
        assert!(Setting::RenderScale.reset(&mut settings, &other));
        assert_eq!(shown(&settings), ["75%", "100%"]);
        // A slider let go where it was leaves the scale the display's.
        assert!(!Setting::RenderScale.slide(0.5, &mut settings, &dense));
        assert_eq!(settings.render_scale, None);
    }

    /// A render scale the player never set follows the display that the window is on: a first
    /// run's, a later run's, and as the window moves, unless a flag set the run's. Once the player
    /// sets one, it holds on any display.
    #[test]
    fn a_scale_the_player_never_set_follows_the_display() {
        let scratch = Scratch::new("display-scale");
        let run = |dense: bool| {
            let mut cx = Context::seeded(1);
            cx.keep_state_in(scratch.0.clone());
            cx.ui.front.opens = Opens::OnMenus;
            cx.ui.front.window = Some(Screens {
                dense,
                ..Screens::default()
            });
            cx.read_settings();
            cx
        };
        let moves = |cx: &mut Context, dense: bool| {
            cx.ui.front.window.as_mut().expect("a window").dense = dense;
            cx.follow_display();
            cx.render_scale()
        };
        assert_eq!(run(false).render_scale(), 1.0);
        let mut cx = run(true);
        let scales = (cx.render_scale(), cx.player_settings().render_scale);
        assert_eq!(scales, (0.75, None));
        let mut settings = cx.player_settings().clone();
        settings.music_volume = 0.5;
        cx.set_player_settings(settings);
        cx.keep_settled(0.0, true);
        assert_eq!(run(false).render_scale(), 1.0);
        assert_eq!(moves(&mut cx, false), 1.0);
        assert_eq!(moves(&mut cx, true), 0.75);
        cx.set_render_scale(0.5);
        assert_eq!(moves(&mut cx, false), 0.5, "the flag's");
        let mut settings = cx.player_settings().clone();
        settings.render_scale = Some(0.6);
        cx.set_player_settings(settings);
        cx.keep_settled(0.0, true);
        assert_eq!(moves(&mut cx, true), 0.6);
        assert_eq!(run(false).render_scale(), 0.6);
    }

    /// Pixel art renders every pixel of a dense display until the player sets a scale, and the
    /// settings say so. A scene without it goes back to the display's scale.
    #[test]
    fn pixel_art_renders_whole_on_a_dense_display() {
        let mut cx = Context::seeded(1);
        cx.ui.front.window = Some(Screens {
            dense: true,
            ..Screens::default()
        });
        cx.read_settings();
        assert_eq!(cx.render_scale(), 0.75);
        let camera = crate::Camera {
            projection: crate::Projection::Orthographic {
                height: 1.0,
                near: -1.0,
                far: 1.0,
            },
            primary: true,
        };
        let art = crate::PixelArt::default();
        let seen = (cx.world_mut()).spawn((crate::Transform::IDENTITY, camera, art));
        let scale = |cx: &mut Context| {
            cx.draw_world(1.0, 0.0, 0);
            let viewport = gg_renderer::Viewport {
                origin: [0; 2],
                size: [64, 32],
            };
            cx.extract(&mut Extracted::default(), viewport);
            cx.follow_display();
            cx.render_scale()
        };
        assert_eq!(scale(&mut cx), 1.0);
        assert!(!dense(&cx), "the settings' own row says 100%");
        let mut settings = cx.player_settings().clone();
        settings.render_scale = Some(0.6);
        cx.set_player_settings(settings.clone());
        assert_eq!(scale(&mut cx), 0.6, "the player's");
        settings.render_scale = None;
        cx.set_player_settings(settings);
        assert_eq!(scale(&mut cx), 1.0);
        let removed = cx.world_mut().remove::<crate::PixelArt>(seen);
        assert!(removed.is_ok());
        assert_eq!(scale(&mut cx), 0.75);
    }

    /// A first run on a machine too slow for the lowest preset takes the render scale down, from
    /// the display's, by what the GPU's time asks and a step at least, no lower than 0.5. It
    /// leaves a higher preset's, and one the player set. The display's scale then stays under it,
    /// and the scale's Reset goes back to it.
    #[test]
    fn a_first_run_takes_the_scale_down_past_the_lowest_preset() {
        let (performance, balanced) = (PRESETS[0].1, PRESETS[1].1);
        let mut settings = PlayerSettings::default();
        settings.set_graphics(balanced);
        assert_eq!(
            lower_scale(&mut settings, false, 40.0),
            None,
            "above the lowest"
        );
        settings.set_graphics(performance);
        // 13 ms of 40 keeps about 0.57 of each side.
        assert_eq!(lower_scale(&mut settings, false, 40.0), Some(0.55));
        assert_eq!(settings.picked_render_scale, Some(0.55));
        assert_eq!(settings.render_scale_on(true), 0.55);
        assert_eq!(
            lower_scale(&mut settings, false, 13.5),
            Some(0.5),
            "a step at least"
        );
        assert_eq!(
            lower_scale(&mut settings, false, 40.0),
            None,
            "at the least"
        );
        let mut dense = PlayerSettings::default();
        dense.set_graphics(performance);
        assert_eq!(lower_scale(&mut dense, true, 14.0), Some(0.7));
        assert_eq!(dense.render_scale_on(false), 0.7);
        let screens = Screens::default();
        assert!(!Setting::RenderScale.changed(&dense, &screens));
        assert!(Setting::RenderScale.step(1, false, &mut dense, &screens).0);
        assert_eq!(dense.render_scale, Some(0.75));
        assert_eq!(lower_scale(&mut dense, true, 40.0), None, "the player's");
        assert!(Setting::RenderScale.reset(&mut dense, &screens));
        assert_eq!(dense.render_scale_on(false), 0.7);
    }

    /// Custom brings back the latest edit after choosing another preset or resetting the row.
    #[test]
    fn custom_graphics_survive_a_preset_and_a_reset() {
        let none = Screens::default();
        let mut settings = PlayerSettings::default();
        let name = |settings: &PlayerSettings| written(Setting::Preset, settings, &none);
        assert_eq!(name(&settings), "Cinematic");
        assert!(Setting::Preset.step(1, true, &mut settings, &none).0);
        assert_eq!(name(&settings), "Performance");
        assert_eq!((settings.render_scale, settings.reflections), (None, false));

        assert!(Setting::Bloom.step(1, true, &mut settings, &none).0);
        assert_eq!(name(&settings), "Custom");
        let own = settings.graphics();
        assert!(Setting::Preset.step(1, true, &mut settings, &none).0);
        assert_eq!(name(&settings), "Performance", "round, from Custom");
        assert!(Setting::Preset.step(-1, true, &mut settings, &none).0);
        assert_eq!((&*name(&settings), settings.graphics()), ("Custom", own));

        assert!(Setting::Reflections.step(1, true, &mut settings, &none).0);
        let edited = settings.graphics();
        assert_ne!(edited, own);
        assert!(Setting::Preset.reset(&mut settings, &none));
        assert_eq!(name(&settings), "Cinematic");
        let after = Setting::Preset.step(1, false, &mut settings, &none).0;
        assert!(after, "Custom is after the last preset");
        assert_eq!((&*name(&settings), settings.graphics()), ("Custom", edited));
    }

    /// The game's own settings step, slide, show and read back as the engine's do.
    #[test]
    fn a_games_own_settings_step_and_show() {
        let setting = |kind| GameSetting {
            name: "own".to_owned(),
            label: "Own".to_owned(),
            help: "The game's.".to_owned(),
            kind,
        };
        let shown = |setting: &GameSetting, settings: &PlayerSettings| {
            let mut value = String::new();
            setting.write(settings, &mut value);
            value
        };
        let mut settings = PlayerSettings::default();
        let toggle = setting(GameSettingKind::Toggle { default: true });
        assert_eq!(shown(&toggle, &settings), "On");
        assert!(toggle.step(1, true, &mut settings));
        assert_eq!(
            (shown(&toggle, &settings), settings.game["own"]),
            ("Off".to_owned(), 0.0)
        );
        settings.game.clear();
        let choice = setting(GameSettingKind::Choice {
            options: ["Easy", "Hard"].map(str::to_owned).to_vec(),
            default: 1,
        });
        assert_eq!(shown(&choice, &settings), "Hard");
        assert!(!choice.step(1, false, &mut settings), "held at its end");
        assert!(choice.step(1, true, &mut settings));
        assert_eq!(shown(&choice, &settings), "Easy");
        settings.game.clear();
        let slider = setting(GameSettingKind::Slider {
            range: [60.0, 110.0],
            step: 5.0,
            default: 90.0,
        });
        assert_eq!(shown(&slider, &settings), "90");
        assert!(slider.slide(1.0, &mut settings));
        assert_eq!(
            (shown(&slider, &settings), slider.fraction(&settings)),
            ("110".to_owned(), 1.0)
        );
    }
}
