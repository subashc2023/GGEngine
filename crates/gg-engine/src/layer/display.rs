//! How the game's view reaches the player's display, as a game's settings and menus set it.

use gg_renderer::{DisplayLight, DisplayOutput};

use super::Context;
use crate::render_thread::Extracted;

/// What a run's context holds of its display. No world, hash, recording or snapshot does.
#[derive(Default)]
pub(super) struct Display {
    output: DisplayOutput,
    view_blur: f32,
    hdr_supported: bool,
    /// [`Context::display_peak`].
    peak: Option<f32>,
    /// [`Context::display_light`].
    light: DisplayLight,
    vsync_forced: bool,
}

impl Display {
    /// Hands `frame` what to show by.
    pub(super) fn extract(&self, frame: &mut Extracted) {
        frame.display = self.output;
        frame.view_blur = self.view_blur;
    }
}

impl Context {
    /// How the game's view and its UI show on the player's display, by the player's settings
    /// ([`set_player_settings`](Self::set_player_settings)).
    ///
    /// - HDR shows only in a window whose display takes it
    ///   ([`hdr_supported`](Self::hdr_supported)). Elsewhere the run shows SDR, and it goes to HDR
    ///   once the window's display takes it. Going between the two rebuilds the swapchain.
    /// - Brightness and color vision show everywhere, headless runs and captures included.
    /// - The development UI shows without them.
    ///
    /// Like the [render scale](Self::set_render_scale), it's the run's own: no hash, scene,
    /// snapshot or recording holds it.
    pub fn display_output(&self) -> DisplayOutput {
        self.view.display.output
    }

    /// Shows the game's view and its UI by `output` from this frame on. Only the player's settings
    /// set it, because they would write over a game's.
    pub(crate) fn set_display_output(&mut self, output: DisplayOutput) {
        self.view.display.output = output;
    }

    /// Whether the window's display takes HDR now. False headless.
    ///
    /// It can change as the window moves to another monitor, or as the player changes the monitor's
    /// settings.
    pub fn hdr_supported(&self) -> bool {
        self.view.display.hdr_supported
    }

    pub(crate) fn set_hdr_supported(&mut self, supported: bool) {
        self.view.display.hdr_supported = supported;
    }

    /// Whether the window shows HDR now: the player turned it on, and the display takes it.
    pub fn shows_hdr(&self) -> bool {
        self.view.display.output.hdr.is_some() && self.view.display.hdr_supported
    }

    /// The brightest light the window's display shows now, in nits as [`Hdr`](crate::Hdr) counts
    /// them, where the OS says. `None` elsewhere, and headless.
    ///
    /// Only macOS says. HDR's highlights there roll off to it, whatever the player's peak is, and
    /// it changes as the player sets the screen's brightness.
    pub fn display_peak(&self) -> Option<f32> {
        self.view.display.peak
    }

    pub(crate) fn set_display_peak(&mut self, peak: Option<f32>) {
        self.view.display.peak = peak;
    }

    /// What the OS says of the light of the window's display, in nits. Only Windows says: nothing
    /// elsewhere, and headless.
    ///
    /// The player's settings start from it: the peak from its peak, the paper white from its SDR
    /// white. It can change as the window moves to another monitor, or as the player changes the
    /// system's settings.
    pub fn display_light(&self) -> DisplayLight {
        self.view.display.light
    }

    pub(crate) fn set_display_light(&mut self, light: DisplayLight) {
        self.view.display.light = light;
    }

    /// Whether the window presents at the display's refresh rate whatever
    /// [`set_vsync`](Self::set_vsync) asks, because the display driver offers nothing else. False
    /// headless.
    pub fn vsync_forced(&self) -> bool {
        self.view.display.vsync_forced
    }

    pub(crate) fn set_vsync_forced(&mut self, forced: bool) {
        self.view.display.vsync_forced = forced;
    }

    /// Blurs the game's view under its UI from this frame on, 0 for none to 1, as a menu does
    /// behind itself.
    ///
    /// The whole view goes softly out of focus, with an [`Environment`](crate::Environment) or
    /// without. The UI stays sharp. It widens evenly, so a menu opens by easing it up from 0, frame
    /// by frame. Out of range clamps, and NaN is 0, which costs nothing.
    ///
    /// Over a world that [holds](Self::hold_world), with nothing else that moves in the view,
    /// frames soon keep the blurred view and draw only the UI. So a pause menu costs little.
    ///
    /// Like [`display_output`](Self::display_output), it's the run's own.
    pub fn set_view_blur(&mut self, blur: f32) {
        self.view.display.view_blur = if blur.is_nan() {
            0.0
        } else {
            blur.clamp(0.0, 1.0)
        };
    }

    /// How far the game's view is blurred: see [`set_view_blur`](Self::set_view_blur).
    pub fn view_blur(&self) -> f32 {
        self.view.display.view_blur
    }
}

#[cfg(test)]
mod tests {
    use gg_renderer::{ColorVision, Hdr};

    use super::*;

    /// A frame shows SDR unblurred until a layer sets otherwise, and then by what's set, frame
    /// after frame. A headless run takes no HDR.
    #[test]
    fn frames_show_by_what_the_layers_set() {
        let mut cx = Context::seeded(1);
        let shown = |cx: &Context| {
            let mut frame = Extracted::default();
            cx.view.display.extract(&mut frame);
            (frame.display, frame.view_blur)
        };
        assert_eq!(shown(&cx), (DisplayOutput::default(), 0.0));
        assert!(!cx.hdr_supported());
        let output = DisplayOutput {
            hdr: Some(Hdr::default()),
            brightness: 1.5,
            color_vision: ColorVision::Deuteranopia,
        };
        cx.set_display_output(output);
        cx.set_view_blur(0.5);
        for _ in 0..2 {
            assert_eq!(shown(&cx), (output, 0.5));
        }
        assert_eq!((cx.display_output(), cx.view_blur()), (output, 0.5));
        for (blur, want) in [(2.0, 1.0), (-1.0, 0.0), (f32::NAN, 0.0)] {
            cx.set_view_blur(blur);
            assert_eq!(cx.view_blur(), want, "{blur}");
        }
    }
}
