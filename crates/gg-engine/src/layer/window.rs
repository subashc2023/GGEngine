//! The app's window, as layers see it: its size, its monitors and whether it fills one.

use std::cell::Cell;
use std::num::NonZeroU32;
use std::sync::Arc;

use tracing::{debug, warn};
use winit::monitor::MonitorHandle;
use winit::window::Fullscreen;

use crate::{Input, Key, codes};

/// The app's window.
pub struct Window {
    pub(super) raw: Arc<winit::window::Window>,
    /// Whether the player or the game has set its mode.
    asked: Cell<bool>,
}

/// How the window shows ([`Window::set_mode`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowMode {
    /// In its frame, where the player sized and placed it.
    #[default]
    Windowed,
    /// Filling a monitor, without a frame: borderless fullscreen.
    ///
    /// `monitor` indexes [`Window::monitors`]. `None`, or an index past them, is the monitor the
    /// window is on.
    Fullscreen { monitor: Option<usize> },
}

/// A monitor the window can fill ([`Window::monitors`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// What the system calls it, if it says.
    pub name: Option<String>,
    /// Its size in physical pixels.
    pub size: [u32; 2],
    /// Its refresh rate in whole frames a second, if the system says: 59.94 Hz is 60.
    pub refresh_rate: Option<NonZeroU32>,
}

impl Window {
    pub(crate) fn new(raw: Arc<winit::window::Window>) -> Self {
        Self {
            raw,
            asked: Cell::new(false),
        }
    }

    /// The drawable area's width and height in physical pixels.
    pub fn size(&self) -> [u32; 2] {
        let size = self.raw.inner_size();
        [size.width, size.height]
    }

    /// Physical pixels per logical pixel, such as 2 on a high-density display.
    pub fn scale(&self) -> f64 {
        self.raw.scale_factor()
    }

    /// The refresh rate of the monitor the window is on, in whole frames a second.
    ///
    /// A game's "match monitor" setting caps frames at it ([`Context::set_max_fps`]), or presents
    /// at it ([`Context::set_vsync`]). `None` if the system doesn't say. Reading it asks the
    /// system.
    ///
    /// [`Context::set_max_fps`]: crate::Context::set_max_fps
    /// [`Context::set_vsync`]: crate::Context::set_vsync
    pub fn refresh_rate(&self) -> Option<NonZeroU32> {
        Self::refresh_rate_of(&self.raw)
    }

    /// [`refresh_rate`](Self::refresh_rate) of a window the context holds no handle on yet.
    pub(crate) fn refresh_rate_of(window: &winit::window::Window) -> Option<NonZeroU32> {
        refresh_rate(window.current_monitor().as_ref())
    }

    /// The monitors the window can fill, in the system's order, for a game's display setting.
    pub fn monitors(&self) -> Vec<Monitor> {
        (self.raw.available_monitors())
            .map(|monitor| {
                let size = monitor.size();
                Monitor {
                    name: monitor.name(),
                    size: [size.width, size.height],
                    refresh_rate: refresh_rate(Some(&monitor)),
                }
            })
            .collect()
    }

    /// The monitor the window is on, by its index among [`monitors`](Self::monitors). `None` if the
    /// system doesn't say.
    pub fn monitor(&self) -> Option<usize> {
        let on = self.raw.current_monitor()?;
        self.raw.available_monitors().position(|other| other == on)
    }

    /// Asks for a windowed window `size` physical pixels inside its frame, for a game's display
    /// setting. The system may give another, such as the most its screen has room for.
    pub fn set_size(&self, size: [u32; 2]) {
        let [width, height] = size;
        debug!(width, height, "Window size asked");
        #[expect(
            clippy::let_underscore_must_use,
            reason = "the system may give another size, and it isn't an error"
        )]
        let _ = (self.raw).request_inner_size(winit::dpi::PhysicalSize::new(width, height));
    }

    /// How the window shows now.
    pub fn mode(&self) -> WindowMode {
        match self.raw.fullscreen() {
            None => WindowMode::Windowed,
            Some(Fullscreen::Borderless(Some(on))) => WindowMode::Fullscreen {
                monitor: self
                    .raw
                    .available_monitors()
                    .position(|monitor| monitor == on),
            },
            Some(_) => WindowMode::Fullscreen { monitor: None },
        }
    }

    /// Shows the window as `mode` says, from the system's next turn.
    ///
    /// Alt+Enter (Ctrl+Cmd+F on macOS) toggles it between windowed and fullscreen on the window's
    /// monitor, unless a layer handles that key. A build without `dev` keeps the mode for the next
    /// run, with the window's size and place. On macOS, fullscreen takes a space of its own, as
    /// the window's green button does.
    pub fn set_mode(&self, mode: WindowMode) {
        let fullscreen = match mode {
            WindowMode::Windowed => None,
            WindowMode::Fullscreen { monitor } => {
                let on = monitor.and_then(|index| self.raw.available_monitors().nth(index));
                Some(Fullscreen::Borderless(on))
            }
        };
        debug!(?mode, "Window mode");
        self.asked.set(true);
        self.raw.set_fullscreen(fullscreen);
    }

    /// Whether [`set_mode`](Self::set_mode) has set its mode, in place of the one it opened in.
    pub(crate) fn mode_asked(&self) -> bool {
        self.asked.get()
    }

    /// Moves the window with the pointer while the button that pressed stays down, as a title bar
    /// does: for the launcher's window, which has none of the system's. It's called as the press
    /// comes. Warns `engine.window` where the system can't.
    pub(crate) fn drag(&self) {
        if let Err(error) = self.raw.drag_window() {
            warn!(
                code = codes::ENGINE_WINDOW.as_str(),
                "Can't move the window with the pointer: {error}"
            );
        }
    }

    pub(crate) fn minimize(&self) {
        self.raw.set_minimized(true);
    }

    /// Toggles between windowed and fullscreen on the window's monitor.
    pub(crate) fn toggle_mode(&self) {
        self.set_mode(match self.mode() {
            WindowMode::Windowed => WindowMode::Fullscreen { monitor: None },
            WindowMode::Fullscreen { .. } => WindowMode::Windowed,
        });
    }
}

/// `monitor`'s refresh rate, to the nearest whole frame a second: 59.94 Hz is 60.
pub(crate) fn refresh_rate(monitor: Option<&MonitorHandle>) -> Option<NonZeroU32> {
    let millihertz = monitor?.refresh_rate_millihertz()?;
    NonZeroU32::new((millihertz + 500) / 1000)
}

/// Whether the press of `key`, with `input` held, toggles fullscreen ([`Window::set_mode`]).
///
/// That's Alt+Enter, or Ctrl+Cmd+F on macOS, where `macos` is set. A held key's repeats don't.
pub(crate) fn toggles_mode(key: Key, repeat: bool, input: &Input, macos: bool) -> bool {
    let down = |keys: [Key; 2]| keys.into_iter().any(|key| input.key_down(key));
    let [alt, control, command] = [
        [Key::AltLeft, Key::AltRight],
        [Key::ControlLeft, Key::ControlRight],
        [Key::SuperLeft, Key::SuperRight],
    ]
    .map(down);
    !repeat
        && if macos {
            key == Key::KeyF && control && command && !alt
        } else {
            matches!(key, Key::Enter | Key::NumpadEnter) && alt && !control
        }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Event;

    fn held(keys: &[Key]) -> Input {
        let mut input = Input::default();
        for &key in keys {
            input.record(&Event::Key {
                key,
                pressed: true,
                repeat: false,
            });
        }
        input
    }

    /// Alt+Enter toggles fullscreen, and Ctrl+Cmd+F on macOS. Their repeats, and other chords,
    /// don't.
    #[test]
    fn alt_enter_and_on_macos_ctrl_cmd_f_toggle_fullscreen() {
        let alt = held(&[Key::AltLeft, Key::Enter]);
        assert!(toggles_mode(Key::Enter, false, &alt, false));
        assert!(toggles_mode(
            Key::NumpadEnter,
            false,
            &held(&[Key::AltRight]),
            false
        ));
        assert!(!toggles_mode(Key::Enter, true, &alt, false), "a repeat");
        assert!(!toggles_mode(Key::Enter, false, &held(&[]), false));
        let control_alt = held(&[Key::AltLeft, Key::ControlLeft]);
        assert!(!toggles_mode(Key::Enter, false, &control_alt, false));
        assert!(!toggles_mode(Key::Enter, false, &alt, true), "not on macOS");
        let mac = held(&[Key::ControlLeft, Key::SuperRight]);
        assert!(toggles_mode(Key::KeyF, false, &mac, true));
        assert!(!toggles_mode(
            Key::KeyF,
            false,
            &held(&[Key::SuperLeft]),
            true
        ));
        assert!(
            !toggles_mode(Key::KeyF, false, &mac, false),
            "only on macOS"
        );
    }
}
