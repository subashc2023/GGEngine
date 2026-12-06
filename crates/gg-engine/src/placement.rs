//! Where a windowed run's window opens, and how a build without `dev` keeps that for its next run.
//!
//! A build without `dev` keeps the window's size, place, maximized state and fullscreen monitor in
//! [`FILE`], in the app's state directory, as the run ends. A window with no area then, minimized on
//! Windows, leaves what was kept. A development build opens at the app's size each run, as tools
//! expect.

use std::path::Path;

use serde::{Deserialize, Serialize};
use tracing::warn;
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::monitor::MonitorHandle;
use winit::window::Window;

use crate::dirs;

/// The file in the app's state directory that keeps the window's placement.
pub(crate) const FILE: &str = "window.ron";

/// Room a first window leaves on its monitor for the taskbar, the menu bar and its own frame, in
/// logical pixels across and down.
///
/// winit gives no monitor's work area. Without this, a 1280 by 720 window on a 1366 by 768 laptop
/// would put its bottom under Windows' taskbar.
const BARS: [f64; 2] = [32.0, 96.0];

/// How the window was as a run ended.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct Placement {
    /// The inner size, windowed, in logical pixels.
    pub(crate) size: [u32; 2],
    /// The outer position in physical pixels. `None` where the system doesn't say, as on Wayland.
    pub(crate) position: Option<[i32; 2]>,
    pub(crate) maximized: bool,
    /// Whether it filled a monitor ([`WindowMode::Fullscreen`](crate::WindowMode::Fullscreen)).
    pub(crate) fullscreen: bool,
    /// The name of the monitor it was on, if the system names it.
    pub(crate) monitor: Option<String>,
}

impl Placement {
    /// How `window` is now, keeping `windowed` as its size while maximized or fullscreen.
    ///
    /// `None` while it has no area, as Windows gives a minimized window, so the placement kept
    /// before holds.
    pub(crate) fn of(window: &Window, windowed: [u32; 2]) -> Option<Self> {
        let fullscreen = window.fullscreen().is_some();
        let maximized = window.is_maximized();
        let size: LogicalSize<u32> = window.inner_size().to_logical(window.scale_factor());
        let size = kept_size([size.width, size.height], windowed, fullscreen || maximized)?;
        Some(Self {
            size,
            position: (!fullscreen)
                .then(|| window.outer_position().ok())
                .flatten()
                .map(|at| [at.x, at.y]),
            maximized,
            fullscreen,
            monitor: window.current_monitor().and_then(|monitor| monitor.name()),
        })
    }

    /// The placement kept in `path`. `None` if none is, or if it doesn't read, which warns
    /// `engine.state`.
    pub(crate) fn read(path: &Path) -> Option<Self> {
        let bytes = match dirs::read_file(path, 1 << 16) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
            Err(error) => {
                let path = path.display();
                warn!(
                    code = "engine.state",
                    "Can't read the window's placement in {path}: {error}; it opens at the app's size"
                );
                return None;
            }
        };
        let read = std::str::from_utf8(&bytes)
            .map_err(|error| error.to_string())
            .and_then(|text| ron::from_str(text).map_err(|error| error.to_string()));
        read.inspect_err(|error| {
            let path = path.display();
            warn!(
                code = "engine.state",
                "The window's placement in {path} isn't one: {error}; it opens at the app's size"
            );
        })
        .ok()
    }

    /// Keeps the placement in `path`, warning `engine.state` if it can't.
    pub(crate) fn save(&self, path: &Path) {
        let text = ron::to_string(self).expect("a placement writes as RON");
        if let Err(error) = dirs::write(path, text.as_bytes()) {
            let path = path.display();
            warn!(
                code = "engine.state",
                "Can't keep the window's placement in {path}: {error}"
            );
        }
    }
}

/// The size to keep for a window of inner size `now`: `windowed` while it fills its screen,
/// maximized or fullscreen (`filling`).
///
/// `None` while it has no area, as Windows gives a minimized window. A window opened at that size
/// would have no area either.
fn kept_size(now: [u32; 2], windowed: [u32; 2], filling: bool) -> Option<[u32; 2]> {
    if filling {
        Some(windowed)
    } else {
        (!now.contains(&0)).then_some(now)
    }
}

/// The windowed size a window opens at: the one `kept`, unless it has no area, else the app's.
pub(crate) fn opening_size(kept: Option<[u32; 2]>, app: [u32; 2]) -> [u32; 2] {
    kept.filter(|size| !size.contains(&0)).unwrap_or(app)
}

/// `size` in logical pixels, held within `monitor`'s logical size less [`BARS`].
pub(crate) fn fit(size: [u32; 2], monitor: Option<&MonitorHandle>) -> LogicalSize<f64> {
    let [mut width, mut height] = size.map(f64::from);
    if let Some(monitor) = monitor {
        let most: LogicalSize<f64> = monitor.size().to_logical(monitor.scale_factor());
        [width, height] = fit_within([width, height], [most.width, most.height]);
    }
    LogicalSize::new(width, height)
}

/// `size` held within `most` less [`BARS`], but no less than a quarter of `most`.
fn fit_within(size: [f64; 2], most: [f64; 2]) -> [f64; 2] {
    let mut fitted = size;
    for axis in 0..2 {
        let room = (most[axis] - BARS[axis]).max(most[axis] / 4.0);
        fitted[axis] = fitted[axis].min(room);
    }
    fitted
}

/// The monitor among `monitors` named `name`.
pub(crate) fn named(monitors: &[MonitorHandle], name: Option<&str>) -> Option<MonitorHandle> {
    let name = name?;
    (monitors.iter())
        .find(|monitor| monitor.name().as_deref() == Some(name))
        .cloned()
}

/// `position` if a window's top left there lies on one of `monitors`, as `(position, size)` in
/// physical pixels. A monitor unplugged since takes the window back to the system's choice.
pub(crate) fn on_screen(
    position: [i32; 2],
    monitors: impl IntoIterator<Item = (PhysicalPosition<i32>, PhysicalSize<u32>)>,
) -> Option<PhysicalPosition<i32>> {
    let [x, y] = position.map(i64::from);
    monitors
        .into_iter()
        .any(|(at, size)| {
            let (left, top) = (i64::from(at.x), i64::from(at.y));
            (left..left + i64::from(size.width)).contains(&x)
                && (top..top + i64::from(size.height)).contains(&y)
        })
        .then_some(PhysicalPosition::new(position[0], position[1]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dirs::tests::Scratch;

    /// A first window fits its monitor less room for the taskbar and title bar, as a 1280 by 720
    /// window on a 1366 by 768 laptop does.
    #[test]
    fn a_window_fits_its_monitor_leaving_room_for_its_bars() {
        assert_eq!(
            fit_within([1280.0, 720.0], [1366.0, 768.0]),
            [1280.0, 672.0]
        );
        assert_eq!(
            fit_within([1280.0, 720.0], [2560.0, 1440.0]),
            [1280.0, 720.0]
        );
        assert_eq!(fit_within([4000.0, 4000.0], [100.0, 100.0]), [68.0, 25.0]);
        assert_eq!(fit([1280, 720], None), LogicalSize::new(1280.0, 720.0));
    }

    /// A window keeps its size, or its windowed size while it fills its screen. One without an
    /// area, as Windows gives a minimized window, keeps none.
    #[test]
    fn a_window_without_an_area_keeps_no_size() {
        let windowed = [1280, 720];
        assert_eq!(kept_size([1600, 900], windowed, false), Some([1600, 900]));
        assert_eq!(kept_size([2560, 1377], windowed, true), Some(windowed));
        assert_eq!(kept_size([0, 0], windowed, true), Some(windowed));
        assert_eq!(kept_size([0, 0], windowed, false), None);
        assert_eq!(kept_size([1600, 0], windowed, false), None);
    }

    /// A kept size opens the window, unless it has no area, as an older build kept for a window
    /// closed minimized.
    #[test]
    fn a_kept_size_without_an_area_opens_at_the_apps() {
        let app = [1280, 720];
        assert_eq!(opening_size(Some([1600, 900]), app), [1600, 900]);
        assert_eq!(opening_size(None, app), app);
        assert_eq!(opening_size(Some([0, 0]), app), app);
        assert_eq!(opening_size(Some([0, 900]), app), app);
    }

    /// A kept position holds only on a monitor there still.
    #[test]
    fn a_kept_position_holds_only_on_a_monitor() {
        let monitors = [
            (PhysicalPosition::new(0, 0), PhysicalSize::new(1920, 1080)),
            (
                PhysicalPosition::new(-1280, 0),
                PhysicalSize::new(1280, 1024),
            ),
        ];
        let at = |x, y| on_screen([x, y], monitors);
        assert_eq!(at(100, 50), Some(PhysicalPosition::new(100, 50)));
        assert_eq!(at(-1000, 900), Some(PhysicalPosition::new(-1000, 900)));
        assert_eq!(at(1920, 10), None);
        assert_eq!(at(-1000, 1024), None);
        assert_eq!(on_screen([0, 0], []), None);
    }

    /// A placement reads back as it was kept. What isn't one warns and is left out.
    #[test]
    fn a_placement_reads_back_as_kept_and_a_bad_one_is_none() {
        let scratch = Scratch::new("placement");
        let path = scratch.0.join(FILE);
        assert_eq!(Placement::read(&path), None, "none kept");
        let kept = Placement {
            size: [1600, 900],
            position: Some([-1200, 40]),
            maximized: false,
            fullscreen: true,
            monitor: Some("DELL U2720Q".to_owned()),
        };
        kept.save(&path);
        assert_eq!(Placement::read(&path), Some(kept));
        let logged = crate::testing::logged();
        std::fs::write(&path, "(size: [1600])").expect("written");
        assert_eq!(Placement::read(&path), None);
        assert!(logged.codes.try_iter().any(|code| code == "engine.state"));
    }
}
