//! Where a windowed run's window opens, and how a player's run keeps that for its next one.
//!
//! A build without `dev`, or one that opens its menus, keeps the window's size, place, maximized
//! state and fullscreen monitor in [`FILE`], in the app's state directory. It does as the window
//! comes to rest ([`RESTS`]) and as the run ends, so a crash loses none. A window with no area
//! then, minimized on Windows, leaves what was kept. Other development runs open at the app's size,
//! as tools expect.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use tracing::{debug, warn};
use winit::dpi::{LogicalSize, PhysicalPosition, PhysicalSize};
use winit::monitor::MonitorHandle;
use winit::window::{Fullscreen, Window};

use crate::codes;
use crate::front_end::Launch;
use crate::state::{Kept, Store};

/// The file in the app's state directory that keeps the window's placement.
pub(crate) const FILE: &str = "window.ron";

/// How long the window holds still before its placement is kept. A change of mode takes about as
/// long to show, and a drag moves it many times a second.
pub(crate) const RESTS: Duration = Duration::from_secs(1);

/// How long a window that opens fullscreen has to fill its monitor before it's asked again.
const FILLS: Duration = Duration::from_secs(1);

/// How many times it's asked again.
const TRIES: u32 = 5;

/// Room a first window leaves on its monitor for the taskbar, the menu bar and its own frame, in
/// logical pixels across and down.
///
/// winit gives no monitor's work area. Without this, a 1280 by 720 window on a 1366 by 768 laptop
/// would put its bottom under Windows' taskbar.
const BARS: [f64; 2] = [32.0, 96.0];

/// How the window was as it last came to rest.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct WindowPlacement {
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

impl WindowPlacement {
    /// How `window` is now, keeping `windowed` as its size while maximized or fullscreen.
    ///
    /// While fullscreen, it's `maximized` as it was before: macOS calls any fullscreen window
    /// maximized. `None` while it has no area, as Windows gives a minimized window, so the
    /// placement kept before holds.
    pub(crate) fn of(window: &Window, windowed: [u32; 2], maximized: bool) -> Option<Self> {
        let fullscreen = window.fullscreen().is_some();
        let maximized = if fullscreen {
            maximized
        } else {
            window.is_maximized()
        };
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

    /// The placement kept in `store`, or its backup if it doesn't read, which warns `engine.state`.
    pub(crate) fn read(store: &Store) -> Option<Self> {
        let take = |bytes: &[u8]| {
            let text = std::str::from_utf8(bytes).map_err(|error| error.to_string())?;
            ron::from_str(text).map_err(|error| error.to_string())
        };
        match store.load(FILE, take) {
            Kept::None => None,
            Kept::Read(placement) => Some(placement),
            Kept::Bad(why, backup) => {
                let path = store.path(FILE);
                let instead = match backup {
                    Some(_) => "where it was before",
                    None => "at the app's size",
                };
                warn!(
                    code = codes::ENGINE_STATE.as_str(),
                    "can't read the window's placement in {}: {why}; it opens {instead}",
                    path.display()
                );
                // At once, because a window that ends where the backup has it keeps nothing new.
                if let Some(backup) = &backup {
                    backup.save(store);
                }
                backup
            }
        }
    }

    /// Keeps the placement in `store`.
    pub(crate) fn save(&self, store: &Store) {
        let text = ron::to_string(self).expect("a placement writes as RON");
        store.write(FILE, text.into_bytes());
    }
}

/// A window's opening in fullscreen, asked for again while the system refuses it.
///
/// macOS refuses it while it moves between spaces, which takes about a second. It does as the run
/// starts from a fullscreen app, and just after a fullscreen run ended.
pub(crate) struct Filling {
    on: Option<MonitorHandle>,
    asked: Instant,
    tries: u32,
}

impl Filling {
    /// Has `window` fill the monitor `on`, or its own.
    pub(crate) fn start(window: &Window, on: Option<MonitorHandle>) -> Self {
        window.set_fullscreen(Some(Fullscreen::Borderless(on.clone())));
        Self {
            on,
            asked: Instant::now(),
            tries: TRIES,
        }
    }

    /// Asks `window` again if it was refused, while it's `focused`: the system also refuses a
    /// window that's behind another app or a locked screen. Gives whether it's still to fill its
    /// monitor.
    pub(crate) fn goes_on(&mut self, window: &Window, focused: bool) -> bool {
        if self.asked.elapsed() < FILLS {
            return true;
        }
        if window.fullscreen().is_some() {
            return false;
        }
        if focused && self.tries > 0 {
            debug!(
                tries = self.tries,
                "Fullscreen refused, so it's asked again"
            );
            *self = Self {
                tries: self.tries - 1,
                ..Self::start(window, self.on.take())
            };
        }
        true
    }

    /// Whether it may still be asked again.
    pub(crate) fn tries(&self) -> bool {
        self.tries > 0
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

/// Where a window without a frame, of `size` in logical pixels, sits centered on `monitor`, as its
/// outer position in physical pixels.
pub(crate) fn centered(size: LogicalSize<f64>, monitor: &MonitorHandle) -> PhysicalPosition<i32> {
    let size: PhysicalSize<i32> = size.to_physical(monitor.scale_factor());
    let (at, room) = (monitor.position(), monitor.size().cast::<i32>());
    PhysicalPosition::new(
        at.x + (room.width - size.width) / 2,
        at.y + (room.height - size.height) / 2,
    )
}

/// The placement the game's window opens in, as its launcher's player chose it in `launch`, on a
/// monitor called `name` of `scale` physical pixels per logical one.
///
/// It's placed as `kept` was, and maximized as it was unless the player chose another size.
pub(crate) fn launched(
    launch: &Launch,
    name: Option<String>,
    scale: f64,
    kept: Option<&WindowPlacement>,
) -> WindowPlacement {
    let size: LogicalSize<f64> = PhysicalSize::<u32>::from(launch.windowed).to_logical(scale);
    let size = [size.width, size.height].map(|side| side.round() as u32);
    WindowPlacement {
        size,
        position: kept.and_then(|kept| kept.position),
        maximized: kept.is_some_and(|kept| kept.maximized && kept.size == size),
        fullscreen: launch.fullscreen,
        monitor: name,
    }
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

    /// The game's window opens as its launcher's player chose it, in logical pixels by the chosen
    /// monitor's scale. It keeps its place, and stays maximized only at the size it had.
    #[test]
    fn the_games_window_opens_as_its_launcher_chose() {
        let kept = WindowPlacement {
            size: [1280, 720],
            position: Some([40, 30]),
            maximized: true,
            fullscreen: true,
            monitor: Some("A".to_owned()),
        };
        let chose = |fullscreen, windowed| Launch {
            fullscreen,
            monitor: 1,
            windowed,
            plays: true,
        };
        let windowed = launched(
            &chose(false, [1600, 900]),
            Some("B".into()),
            1.25,
            Some(&kept),
        );
        let expected = WindowPlacement {
            fullscreen: false,
            monitor: Some("B".to_owned()),
            ..kept.clone()
        };
        assert_eq!(windowed, expected, "the same size");
        let resized = launched(&chose(true, [2400, 1350]), None, 1.5, Some(&kept));
        let expected = WindowPlacement {
            size: [1600, 900],
            maximized: false,
            monitor: None,
            ..kept.clone()
        };
        assert_eq!(resized, expected);
        let first = launched(&chose(true, [1600, 900]), Some("A".into()), 1.25, None);
        let expected = WindowPlacement {
            position: None,
            maximized: false,
            ..kept
        };
        assert_eq!(first, expected, "a first run's");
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
        let store = Store::new(scratch.0.clone());
        assert_eq!(WindowPlacement::read(&store), None, "none kept");
        let kept = WindowPlacement {
            size: [1600, 900],
            position: Some([-1200, 40]),
            maximized: false,
            fullscreen: true,
            monitor: Some("DELL U2720Q".to_owned()),
        };
        kept.save(&store);
        assert_eq!(WindowPlacement::read(&store), Some(kept));
        let logged = crate::testing::logged();
        std::fs::write(store.path(FILE), "(size: [1600])").expect("written");
        assert_eq!(WindowPlacement::read(&store), None);
        assert!(logged.codes.try_iter().any(|code| code == "engine.state"));
    }

    /// A placement that can't be read is as its backup has it, and is written from it at once. So
    /// the next run reads it without a warning, though nothing moved the window.
    #[test]
    fn a_bad_placement_is_mended_from_its_backup() {
        let scratch = Scratch::new("placement-mended");
        let placed = |size| WindowPlacement {
            size,
            position: None,
            maximized: false,
            fullscreen: true,
            monitor: None,
        };
        // Each run reads it before it writes it, which keeps the one before.
        for size in [[800, 600], [1600, 900]] {
            let store = Store::new(scratch.0.clone());
            WindowPlacement::read(&store);
            placed(size).save(&store);
        }
        let store = Store::new(scratch.0.clone());
        std::fs::write(store.path(FILE), "(size: [1600])").expect("written");
        let backup = WindowPlacement::read(&store).expect("its backup reads");
        drop(store);
        let logged = crate::testing::logged();
        let next = Store::new(scratch.0.clone());
        assert_eq!(WindowPlacement::read(&next), Some(backup));
        assert_eq!(logged.codes.try_iter().count(), 0, "it warns again");
    }
}
