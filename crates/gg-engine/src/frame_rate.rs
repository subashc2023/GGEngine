//! Frame-rate caps for windowed runs and embedded ones.
//!
//! A windowed run is capped as [`Context::set_max_fps`] says, and an embedded one as a client's
//! viewport says. In development builds, the title bar's settings hold the frame rate limits, kept
//! across runs, above the render scale of a game ([`game_scale`]).

use std::num::NonZeroU32;
use std::time::{Duration, Instant};

#[cfg(feature = "dev")]
use egui::{Align, ComboBox, Layout};
#[cfg(feature = "dev")]
use serde::Deserialize;

use crate::alarm::Alarm;
use crate::{Context, Tick};
#[cfg(feature = "dev")]
use crate::{DevUi, game_scale};

/// The file keeping the settings' limit on the app's own frames for later runs.
///
/// It holds RON as [`Limit`] has it: `Rate(60)`, `Uncapped` or `Monitor`. It isn't `max_fps.ron`,
/// which kept another format, and in the editor kept a cap from before it embedded games.
#[cfg(feature = "dev")]
const KEPT: &str = "frame_rate.ron";

/// The file keeping the game's limit, in an app that embeds a game.
#[cfg(feature = "dev")]
const KEPT_GAME: &str = "game_frame_rate.ron";

/// The limits offered, in order.
#[cfg(feature = "dev")]
const OFFERED: [Limit; 7] = [
    Limit::rate(30),
    Limit::rate(60),
    Limit::rate(120),
    Limit::rate(144),
    Limit::rate(240),
    Limit::Uncapped,
    Limit::Monitor,
];

#[cfg(feature = "dev")]
const TIP: &str = "The most frames a second this app renders. Match monitor presents at the \
                   display's refresh rate. Kept for its next runs, unless --vsync or --max-fps \
                   sets another";

#[cfg(feature = "dev")]
const GAME_TIP: &str = "The most frames a second the game this app shows renders, which renders \
                        no more than this app shows either way. Match monitor holds it to this \
                        window's monitor's refresh rate. Kept for its next runs";

/// A frame rate limit the title bar's settings offer and keep.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
enum Limit {
    /// At most this many frames a second.
    Rate(NonZeroU32),
    /// As fast as frames render.
    Uncapped,
    /// The display's refresh rate.
    ///
    /// The app's own frames present at that rate. Its game's frames are capped at the window's
    /// monitor's rate.
    Monitor,
}

#[cfg(feature = "dev")]
impl Limit {
    /// # Panics
    ///
    /// - If `rate` is 0.
    const fn rate(rate: u32) -> Self {
        Self::Rate(NonZeroU32::new(rate).expect("a rate isn't 0"))
    }

    /// What the settings show for it.
    fn text(self) -> String {
        match self {
            Self::Rate(rate) => format!("{rate} fps"),
            Self::Uncapped => "Uncapped".to_owned(),
            Self::Monitor => "Match monitor".to_owned(),
        }
    }

    /// How it's kept, in RON.
    fn kept_text(self) -> String {
        match self {
            Self::Rate(rate) => format!("Rate({rate})"),
            Self::Uncapped => "Uncapped".to_owned(),
            Self::Monitor => "Monitor".to_owned(),
        }
    }

    /// The app's own frames under it: whether they present at the display's refresh rate, and
    /// their cap.
    fn own(self) -> (bool, Option<NonZeroU32>) {
        match self {
            Self::Rate(rate) => (false, Some(rate)),
            Self::Uncapped => (false, None),
            Self::Monitor => (true, None),
        }
    }
}

/// The most frames a second a run without the tool API renders while its window lacks focus.
///
/// A game behind another window would otherwise render as fast as the GPU goes, spinning fans
/// and draining batteries. At 30 frames a second, a tick-a-frame game still ticks in real time.
pub(crate) const UNFOCUSED: NonZeroU32 = NonZeroU32::new(30).expect("not 0");

/// The most frames a second a run without the tool API renders while its window is covered.
///
/// Its frames still tick the world, at about 4 ticks each, within a frame's most.
pub(crate) const COVERED: NonZeroU32 = NonZeroU32::new(15).expect("not 0");

/// The frames a second of a session's game in a minimized window, which nobody sees: a tick's time
/// apart, like a server's ([`run_unseen`](crate::main_loop::run_unseen)).
///
/// So each tick's inputs go out as evenly as a shown game's.
pub(crate) const UNSEEN: NonZeroU32 = NonZeroU32::new(64).expect("not 0");
const _: () = assert!(UNSEEN.get() as u128 * Tick::DT.as_nanos() == 1_000_000_000);

/// The cap a windowed run's frames wait under: `max`, held to [`UNFOCUSED`] or [`COVERED`].
///
/// A run serving the tool API isn't held, because an agent's capture of a window in the
/// background needs its frames.
pub(crate) fn cap(
    max: Option<NonZeroU32>,
    serves: bool,
    focused: bool,
    covered: bool,
) -> Option<NonZeroU32> {
    let most = match (serves, focused, covered) {
        (true, ..) | (false, true, false) => return max,
        (false, _, true) => COVERED,
        (false, false, false) => UNFOCUSED,
    };
    Some(max.map_or(most, |max| max.min(most)))
}

/// Holds frames to [`Context::set_max_fps`]'s rate by sleeping between them, like Unreal and Godot
/// do.
///
/// Winit's `ControlFlow::WaitUntil` doesn't wake while the user moves or resizes the window on
/// Windows. A sleep paces those frames too. The sleep ends a frame, so the next takes the input that
/// came during it.
#[derive(Default)]
pub(crate) struct Limiter {
    /// When the next frame is due, while capped.
    due: Option<Instant>,
    /// Wakes on time, where an ordinary sleep's length would vary with the work before it: on an
    /// M5 Max, 60 frames a second started 1.8 ms from even (rms), and 0.01 ms by this.
    alarm: Alarm,
}

impl Limiter {
    /// Sleeps until the next frame is due under `max`, if capped. Returns the wait.
    pub(crate) fn wait(&mut self, max: Option<NonZeroU32>) -> Duration {
        self.wait_with(max, Instant::now, Alarm::wait_until)
    }

    /// Runs [`wait`](Self::wait) with `clock` and `sleep`, so tests drive time without waiting on
    /// the OS scheduler.
    fn wait_with(
        &mut self,
        max: Option<NonZeroU32>,
        mut clock: impl FnMut() -> Instant,
        mut sleep: impl FnMut(&Alarm, Instant),
    ) -> Duration {
        let Some(max) = max else {
            self.due = None;
            return Duration::ZERO;
        };
        let now = clock();
        let due = self.due.unwrap_or(now);
        let (start, waited) = if due > now {
            sleep(&self.alarm, due);
            let start = clock();
            (start, start.saturating_duration_since(now))
        } else {
            (now, Duration::ZERO)
        };
        self.due = Some(next_due(due, start, Duration::from_secs(1) / max.get()));
        waited
    }
}

/// When the next frame is due, after a frame due at `due` that started at `start`.
///
/// It is a period after `due`, so a late sleep doesn't slow the rate. Once `start` is a period or
/// more past `due` (a slow frame, a pause), it is a period after `start` instead. So no burst
/// follows to catch up.
fn next_due(due: Instant, start: Instant, period: Duration) -> Instant {
    let next = due + period;
    if start >= next { start + period } else { next }
}

/// Whether a window presents at the display's refresh rate unless a flag or what's kept says
/// otherwise, in an app that `embeds` a game or doesn't.
///
/// Builds without `dev` do, and so do apps that embed a game. On macOS all do: its driver has no
/// mailbox, so uncapped frames tear, and under `gg run` they keep a laptop's GPU busy in the
/// background too.
pub(crate) fn matches_monitor(embeds: bool) -> bool {
    cfg!(not(feature = "dev")) || embeds || cfg!(target_os = "macos")
}

/// Applies the limits the settings kept, as a windowed run starts.
///
/// In an app that embeds a game, it applies the game's limit to `cx`. Returns whether the app's
/// own frames present at the display's refresh rate, and their cap. Both come from the kept limit,
/// else from Match monitor where [`matches_monitor`] says, and Uncapped elsewhere. Call it once the
/// window's refresh rate is noted ([`set_refresh_rate`]).
#[cfg(feature = "dev")]
pub(crate) fn start(cx: &mut Context) -> (bool, Option<NonZeroU32>) {
    let embeds = cx.dev.embeds_game;
    if embeds {
        let game = kept(cx, KEPT_GAME).unwrap_or(Limit::Uncapped);
        set_game(cx, game);
    }
    let default = match matches_monitor(embeds) {
        true => Limit::Monitor,
        false => Limit::Uncapped,
    };
    kept(cx, KEPT).unwrap_or(default).own()
}

/// Notes the window's monitor's refresh rate ([`refresh_rate`](crate::layer::refresh_rate)).
///
/// It's called as the window opens and as it moves to another monitor. A game matching the
/// monitor follows the rate.
pub(crate) fn set_refresh_rate(cx: &mut Context, rate: Option<NonZeroU32>) {
    cx.output.refresh_rate = rate;
    #[cfg(feature = "dev")]
    if cx.dev.game_matches_monitor {
        set_game(cx, Limit::Monitor);
    }
}

/// Caps the game `cx` shows by `limit`.
///
/// Match monitor caps it at the window's monitor's refresh rate, or leaves it uncapped while that
/// rate is unknown.
#[cfg(feature = "dev")]
fn set_game(cx: &mut Context, limit: Limit) {
    let max = match limit {
        Limit::Rate(rate) => Some(rate),
        Limit::Uncapped => None,
        Limit::Monitor => cx.output.refresh_rate,
    };
    cx.set_game_max_fps(max);
    cx.dev.game_matches_monitor = limit == Limit::Monitor;
}

/// Adds the frame rate limits to the title bar's settings ([`DevUi::settings`]), a line each.
///
/// - The app's own limit, called the editor's in an app that embeds a game.
/// - In such an app, the game's limit ([`Context::game_max_fps`]).
/// - In such an app, then the game's render scale ([`game_scale::settings`]).
///
/// A pick applies from the next frame and is kept for the next runs ([`start`]). A cap set
/// elsewhere, such as another client's 10, shows as it is.
#[cfg(feature = "dev")]
pub(crate) fn settings(ui: &mut DevUi<'_>, cx: &mut Context) {
    let embeds = cx.dev.embeds_game;
    let own = match (cx.vsync(), cx.max_fps()) {
        (_, Some(rate)) => Limit::Rate(rate),
        (true, None) => Limit::Monitor,
        (false, None) => Limit::Uncapped,
    };
    let game = match (cx.dev.game_matches_monitor, cx.game_max_fps()) {
        (true, _) => Limit::Monitor,
        (false, Some(rate)) => Limit::Rate(rate),
        (false, None) => Limit::Uncapped,
    };
    let (mut own_picked, mut game_picked) = (None, None);
    ui.settings(|ui| {
        let label = if embeds {
            "Editor frame rate"
        } else {
            "Frame rate limit"
        };
        own_picked = line(ui, label, TIP, own);
        if embeds {
            game_picked = line(ui, "Game frame rate", GAME_TIP, game);
            game_scale::settings(ui, cx);
        }
    });
    if let Some(limit) = own_picked {
        let (vsync, max) = limit.own();
        cx.set_vsync(vsync);
        cx.set_max_fps(max);
        cx.keep_text(KEPT, limit.kept_text());
    }
    if let Some(limit) = game_picked {
        set_game(cx, limit);
        cx.keep_text(KEPT_GAME, limit.kept_text());
    }
}

/// A limit's line: `label`, then a dropdown of the limits offered, showing `shown`.
///
/// Returns the limit picked, if it's another.
#[cfg(feature = "dev")]
fn line(ui: &mut egui::Ui, label: &str, tip: &str, shown: Limit) -> Option<Limit> {
    let mut picked = shown;
    ui.horizontal(|ui| {
        ui.label(label).on_hover_text(tip);
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            let dropdown = ComboBox::from_id_salt(label)
                .width(crate::chrome::DROPDOWN)
                .selected_text(shown.text());
            dropdown.show_ui(ui, |ui| {
                for limit in OFFERED {
                    ui.selectable_value(&mut picked, limit, limit.text());
                }
            });
        });
    });
    (picked != shown).then_some(picked)
}

/// The limit kept in `file`.
///
/// `None` if none is kept. Also `None`, with an `engine.state` warning, if it can't be read.
#[cfg(feature = "dev")]
fn kept(cx: &Context, file: &str) -> Option<Limit> {
    let named = ["the frame rate limit", "the default limit applies"];
    cx.kept(file, named, None, read_kept)
}

#[cfg(feature = "dev")]
fn read_kept(text: &str) -> Result<Limit, String> {
    ron::from_str(text).map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A window in the background renders at most [`UNFOCUSED`] or [`COVERED`] frames a second,
    /// or less if capped lower, unless the run serves the tool API.
    #[test]
    fn a_window_in_the_background_renders_fewer_frames_unless_tools_watch() {
        let rate = NonZeroU32::new;
        assert_eq!(cap(None, false, true, false), None);
        assert_eq!(cap(rate(144), false, true, false), rate(144));
        assert_eq!(cap(None, false, false, false), Some(UNFOCUSED));
        assert_eq!(cap(rate(240), false, false, false), Some(UNFOCUSED));
        assert_eq!(cap(rate(10), false, false, false), rate(10));
        for focused in [false, true] {
            assert_eq!(cap(None, false, focused, true), Some(COVERED));
            assert_eq!(cap(None, true, focused, true), None, "watched by tools");
        }
        assert_eq!(cap(rate(60), true, false, false), rate(60));
    }

    #[test]
    fn a_capped_frame_is_due_a_share_of_a_second_after_the_last_was_due() {
        let (due, period) = (Instant::now(), Duration::from_millis(16));
        let ms = Duration::from_millis;
        // A frame that started late, as a sleep ends late, keeps the rate.
        assert_eq!(next_due(due, due, period), due + period);
        assert_eq!(next_due(due, due + ms(1), period), due + period);
        assert_eq!(next_due(due, due + ms(15), period), due + period);
        // One a whole period late, after a slow frame or a pause, counts from its own start.
        assert_eq!(next_due(due, due + period, period), due + 2 * period);
        assert_eq!(next_due(due, due + ms(500), period), due + ms(516));
    }

    #[test]
    fn a_limiter_waits_out_the_frames_share_of_a_second_while_capped() {
        use std::cell::Cell;

        let now = Cell::new(Instant::now());
        let slept = Cell::new(Duration::ZERO);
        let oversleep = Cell::new(Duration::ZERO);
        let clock = || now.get();
        let sleep = |_: &Alarm, due: Instant| {
            let duration = due - now.get();
            slept.set(slept.get() + duration);
            now.set(now.get() + duration + oversleep.get());
        };
        let mut limiter = Limiter::default();
        let hundred = NonZeroU32::new(100);
        let period = Duration::from_millis(10);

        // The first frame is due at once, and the next a hundredth of a second after.
        assert_eq!(limiter.wait_with(hundred, clock, sleep), Duration::ZERO);
        assert_eq!(slept.get(), Duration::ZERO);
        assert_eq!(limiter.wait_with(hundred, clock, sleep), period);
        assert_eq!(slept.get(), period);

        // Frame work taking 3 ms leaves 7 ms to sleep; oversleeping by 2 ms keeps the cadence so
        // the next frame sleeps 2 ms less.
        now.set(now.get() + Duration::from_millis(3));
        oversleep.set(Duration::from_millis(2));
        assert_eq!(
            limiter.wait_with(hundred, clock, sleep),
            Duration::from_millis(9)
        );
        oversleep.set(Duration::ZERO);
        assert_eq!(
            limiter.wait_with(hundred, clock, sleep),
            Duration::from_millis(8)
        );

        // A frame past its due time sleeps nothing and returns zero without re-reading the clock.
        now.set(now.get() + Duration::from_millis(25));
        assert_eq!(limiter.wait_with(hundred, clock, sleep), Duration::ZERO);

        // Uncapped, no frame waits. Neither does the first frame after a cap comes back.
        assert_eq!(limiter.wait_with(None, clock, sleep), Duration::ZERO);
        assert_eq!(limiter.wait_with(None, clock, sleep), Duration::ZERO);
        assert_eq!(limiter.wait_with(hundred, clock, sleep), Duration::ZERO);

        // The real-clock entry point returns zero immediately when due <= now or uncapped.
        let mut live = Limiter::default();
        assert_eq!(live.wait(hundred), Duration::ZERO);
        assert_eq!(live.wait(None), Duration::ZERO);
    }

    /// Runs frame `frame` in a 1280 by 720 point window at 60 frames a second. Returns each text
    /// drawn, with its middle.
    #[cfg(feature = "dev")]
    fn texts(
        (stack, cx, dock, egui): (
            &mut crate::layer::Stack,
            &mut Context,
            &mut crate::dock::Dock,
            &egui::Context,
        ),
        frame: u32,
        events: Vec<egui::Event>,
    ) -> Vec<(String, egui::Pos2)> {
        let input = egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1280.0, 720.0),
            )),
            time: Some(f64::from(frame) / 60.0),
            events,
            ..Default::default()
        };
        let mut stepper = crate::main_loop::Stepper::default();
        let ui = Some((egui, dock, input));
        let dt = Duration::from_millis(16);
        let passed = crate::main_loop::run_frame(stack, cx, dt, &mut stepper, ui);
        let (mut output, _) = passed.expect("a pass");
        output.textures_delta.clear();
        let painted = crate::testing::painted(&output.shapes).into_iter();
        let texts = painted.filter_map(|shape| match shape {
            egui::Shape::Text(text) => {
                let rect = text.galley.rect.translate(text.pos.to_vec2());
                Some((text.galley.text().to_owned(), rect.center()))
            }
            _ => None,
        });
        texts.collect()
    }

    /// The gear opens the settings, a line per limit: its label, and right of it a dropdown
    /// showing it.
    ///
    /// A pick applies and is kept in that limit's own file. A rate caps, and Uncapped uncaps.
    /// Match monitor presents at the display's rate, or caps the game at the monitor's. In an app
    /// that embeds a game, the editor's line and the game's act apart. The game's render scale has
    /// a line of its own, kept in its own file.
    #[cfg(feature = "dev")]
    #[test]
    fn the_settings_frame_rate_limits_apply_each_pick_and_keep_it() {
        use egui::{Event, Modifiers, PointerButton, Pos2};

        use crate::chrome::{BAR, BUTTON, Chrome, TOOL};

        let rate = NonZeroU32::new;
        for embeds in [false, true] {
            let scratch = crate::dirs::tests::Scratch::new("frame-rate");
            let context = || {
                let mut cx = Context::new(None);
                cx.keep_state_in(scratch.0.clone());
                cx.dev.embeds_game = embeds;
                cx
            };
            let mut cx = context();
            cx.output.refresh_rate = rate(165);
            let mut stack = crate::layer::Stack::default();
            let mut dock = crate::dock::Dock::new(None, Chrome::InWindowsFrame, None, true, &[]);
            let egui = crate::egui_context();
            let mut frame = 0;
            let mut run = |cx: &mut Context, events| {
                frame += 1;
                texts((&mut stack, cx, &mut dock, &egui), frame, events)
            };
            // The dock lays out a frame before it draws.
            run(&mut cx, Vec::new());
            run(&mut cx, Vec::new());
            let mut click = |cx: &mut Context, at: Pos2| {
                let button = |pressed| Event::PointerButton {
                    pos: at,
                    button: PointerButton::Primary,
                    pressed,
                    modifiers: Modifiers::NONE,
                };
                for events in [
                    vec![Event::PointerMoved(at)],
                    vec![button(true)],
                    vec![button(false)],
                ] {
                    run(cx, events);
                }
                // Its sizing pass, and the next that shows it.
                run(cx, Vec::new());
                run(cx, Vec::new())
            };
            // The text right of `label` on its line: its dropdown's.
            let dropdown = |shown: &[(String, Pos2)], label: &str| {
                let at = shown.iter().find(|(text, _)| text == label);
                let at = at.unwrap_or_else(|| panic!("{label:?} shows")).1;
                let right = shown.iter().filter(|(_, pos)| (pos.y - at.y).abs() < 1.0);
                let right: Vec<_> = right.filter(|(_, pos)| pos.x > at.x).collect();
                assert_eq!(right.len(), 1, "{label:?}'s line: {right:?}");
                right[0].clone()
            };
            let (own, game) = match embeds {
                false => ("Frame rate limit", None),
                true => ("Editor frame rate", Some("Game frame rate")),
            };
            let gear = egui::pos2(1280.0 - 3.0 * BUTTON - 3.5 * TOOL, BAR / 2.0);
            let shown = click(&mut cx, gear);
            assert_eq!(dropdown(&shown, own).0, "Uncapped");
            // Opens `label`'s dropdown and picks `limit` from its list, below it and off the
            // lines. Returns what the line shows then.
            let mut shown = Some(shown);
            let mut pick = |cx: &mut Context, label: &str, limit: &str| {
                let before = shown.take().expect("the settings show");
                let scale = game.map(|_| game_scale::LABEL);
                let line = |text: &str| {
                    let labels = [own].into_iter().chain(game).chain(scale);
                    labels.into_iter().any(|label| label == text)
                };
                let lines: Vec<_> = before.iter().filter(|(text, _)| line(text)).collect();
                let below = dropdown(&before, label).1;
                let listed = click(cx, below);
                let entry = listed.iter().find(|(text, at)| {
                    let on_line = lines.iter().any(|(_, line)| (line.y - at.y).abs() < 1.0);
                    text == limit && at.y > below.y && !on_line
                });
                let entry = entry
                    .unwrap_or_else(|| panic!("{limit:?} listed: {listed:?}"))
                    .1;
                let after = click(cx, entry);
                let showing = dropdown(&after, label).0;
                shown = Some(after);
                showing
            };
            let own_caps = |cx: &Context| (cx.vsync(), cx.max_fps());
            let kept_in = |file| kept(&context(), file);
            assert_eq!(pick(&mut cx, own, "60 fps"), "60 fps");
            assert_eq!(own_caps(&cx), (false, rate(60)));
            assert_eq!(kept_in(KEPT), Some(Limit::rate(60)));
            assert!(!scratch.0.join(KEPT_GAME).exists(), "{embeds}");
            assert_eq!(pick(&mut cx, own, "Match monitor"), "Match monitor");
            assert_eq!(
                (own_caps(&cx), kept_in(KEPT)),
                ((true, None), Some(Limit::Monitor))
            );
            assert_eq!(pick(&mut cx, own, "Uncapped"), "Uncapped");
            assert_eq!(
                (own_caps(&cx), kept_in(KEPT)),
                ((false, None), Some(Limit::Uncapped))
            );
            assert_eq!(cx.game_max_fps(), None, "{embeds}");
            if let Some(game) = game {
                assert_eq!(pick(&mut cx, game, "Match monitor"), "Match monitor");
                assert_eq!(cx.game_max_fps(), rate(165));
                assert_eq!(kept_in(KEPT_GAME), Some(Limit::Monitor));
                assert_eq!(pick(&mut cx, game, "144 fps"), "144 fps");
                assert_eq!(cx.game_max_fps(), rate(144));
                assert_eq!(kept_in(KEPT_GAME), Some(Limit::rate(144)));
                assert_eq!(
                    (own_caps(&cx), kept_in(KEPT)),
                    ((false, None), Some(Limit::Uncapped))
                );
                // The game's render scale: the game's own until a pick, kept in its own file.
                let kept_scale = || crate::game_scale::kept(&context());
                assert_eq!(cx.game_render_scale(), None);
                assert_eq!(pick(&mut cx, game_scale::LABEL, "50%"), "50%");
                assert_eq!(cx.game_render_scale(), Some(0.5));
                assert_eq!(kept_scale(), Some(Some(0.5)));
                assert_eq!(pick(&mut cx, game_scale::LABEL, "Game's own"), "Game's own");
                assert_eq!(cx.game_render_scale(), None);
                assert_eq!(kept_scale(), Some(None));
                assert_eq!(cx.game_max_fps(), rate(144), "the frame rate is its own");
            } else {
                let shown = shown.expect("the settings show");
                let labels: Vec<_> = shown.iter().map(|(text, _)| text.as_str()).collect();
                assert!(!labels.contains(&game_scale::LABEL), "no game to scale");
            }
        }
    }

    /// A run starts at the limits kept, else at Match monitor in an app that embeds a game or on
    /// macOS, and Uncapped elsewhere.
    ///
    /// A game matching the monitor follows its refresh rate until another cap replaces it. It
    /// keeps following through the editor's sync of the same cap each frame.
    #[cfg(feature = "dev")]
    #[test]
    fn a_run_starts_at_the_kept_limits_and_a_game_matching_the_monitor_follows_it() {
        let scratch = crate::dirs::tests::Scratch::new("frame-rate-start");
        let context = |embeds| {
            let mut cx = Context::new(None);
            cx.keep_state_in(scratch.0.clone());
            cx.dev.embeds_game = embeds;
            cx
        };
        let rate = NonZeroU32::new;
        let mac = cfg!(target_os = "macos");
        assert_eq!(start(&mut context(false)), (mac, None));
        let mut cx = context(true);
        assert_eq!((start(&mut cx), cx.game_max_fps()), ((true, None), None));
        cx.keep_text(KEPT, Limit::rate(30).kept_text());
        cx.keep_text(KEPT_GAME, Limit::Monitor.kept_text());
        let mut cx = context(true);
        set_refresh_rate(&mut cx, rate(144));
        let started = (start(&mut cx), cx.game_max_fps());
        assert_eq!(started, ((false, rate(30)), rate(144)));
        cx.set_game_max_fps(rate(144));
        set_refresh_rate(&mut cx, rate(60));
        assert_eq!(cx.game_max_fps(), rate(60));
        cx.set_game_max_fps(rate(10));
        set_refresh_rate(&mut cx, rate(240));
        assert_eq!(cx.game_max_fps(), rate(10), "another client's cap holds");
    }

    #[cfg(feature = "dev")]
    #[test]
    fn a_kept_limit_reads_back_as_it_was_kept_and_what_isnt_one_is_refused() {
        for limit in OFFERED.into_iter().chain([Limit::rate(1)]) {
            assert_eq!(read_kept(&limit.kept_text()), Ok(limit));
        }
        for bad in [
            "Rate(0)", "Rate(-1)", "Some(60)", "None", "60fps", "", "\u{fffd}",
        ] {
            assert!(read_kept(bad).is_err(), "{bad:?}");
        }
    }
}
