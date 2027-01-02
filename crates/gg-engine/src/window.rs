//! Windowed runs: the winit event loop hands the main window's events to the layers.
//!
//! The loop runs a frame whenever the window can show one. Each frame renders on the render thread
//! while the next runs, or before the next starts where frames rest ([`Pace`](crate::pace::Pace)).
//!
//! A minimized window's frames pause. A session's game goes on, because the other peer or the
//! server does: its ticks and updates run at the ticks' rate, and nothing draws
//! ([`run_unseen`]).

use std::any::Any;
use std::mem;
use std::ops::ControlFlow;
use std::panic::{self, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

#[cfg(feature = "dev")]
use egui::ViewportId;
use gg_core::{Error, Result};
use gg_renderer::{GpuChoice, Renderer, Settings, Viewport, Vulkan};
use tracing::{debug, info, trace, warn};
use winit::application::ApplicationHandler;
#[cfg(feature = "dev")]
use winit::dpi::Position;
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::error::ExternalError;
#[cfg(feature = "dev")]
use winit::event::ElementState;
use winit::event::{DeviceEvent, DeviceId, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
#[cfg(feature = "dev")]
use winit::keyboard::{Key, NamedKey};
use winit::monitor::MonitorHandle;
use winit::window::{Icon, Window, WindowAttributes, WindowButtons, WindowId};

use crate::api::{self, Api, Waited, Waiting};
use crate::args::Args;
use crate::audio;
use crate::awake::{Awake, Keeps};
#[cfg(feature = "dev")]
use crate::chrome::{self, Chrome};
use crate::codes;
use crate::dirs;
#[cfg(feature = "dev")]
use crate::dock::{self, Dock, Under};
#[cfg(feature = "dev")]
use crate::egui_context;
use crate::frame_rate::{self, Limiter};
use crate::front_end::{self, Gpus, Launch, Opens};
use crate::input::Modifiers;
use crate::interrupt;
use crate::layer::Stack;
#[cfg(target_os = "macos")]
use crate::mac_quit;
use crate::main_loop::{
    Clock, Ran, Stepper, hand_off, rest, run_frame, run_unseen, settings, start, take_back,
};
#[cfg(feature = "dev")]
use crate::main_loop::{keeps_egui, load_vulkan, tessellate};
use crate::pads::Gamepads;
use crate::pipeline_cache;
use crate::placement::{self, Filling, WindowPlacement};
use crate::pointer::{self, Shown, WindowPointer};
use crate::render_thread::{FrameUi, RenderThread};
#[cfg(feature = "dev")]
use crate::render_thread::{Publish, Render};
#[cfg(feature = "dev")]
use crate::restart::{self, Restart};
use crate::snapshot::Snapshot;
use crate::state::Store;
#[cfg(feature = "dev")]
use crate::view_input::{Reach, ViewInput};
#[cfg(feature = "dev")]
use crate::viewports::{self, Viewports, WindowInput};
#[cfg(all(target_os = "windows", feature = "dev"))]
use crate::windows_frame::Frame;
use crate::{App, Context, Event, PlayerSettings, event};

/// The size of the game's launcher's window, in logical pixels ([`App::launches`]).
const LAUNCHER: [u32; 2] = [960, 600];

/// Runs `app` in a window until it closes or, under `--supervised`, stdin ends.
///
/// The window opens while `vulkan` loads, which the renderer then starts on. `api` serves tools as
/// each frame starts. It also serves them while the window is minimized, woken by each request.
pub(crate) fn run(
    app: &mut App,
    args: &Args,
    vulkan: Vulkan,
    mut api: Option<Api>,
    snapshot: Option<Snapshot>,
) -> Result<Ran> {
    let event_loop = EventLoop::new().map_err(|error| {
        Error::new(
            codes::ENGINE_WINDOW,
            "can't connect to the window system; run with --headless to render without a window",
        )
        .with_source(error)
    })?;
    let proxy = event_loop.create_proxy();
    api::set_waker(&mut api, move || {
        // Fails only once the loop has ended, and then the run has ended too.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "fails only once the loop has ended, and then the run has ended too"
        )]
        let _ = proxy.send_event(());
    });
    #[cfg(target_os = "macos")]
    mac_quit::asks(event_loop.create_proxy());
    if args.supervised {
        // Frames look for stdin's end, but outside a session none runs while the window is
        // minimized.
        let proxy = event_loop.create_proxy();
        interrupt::watch_stdin(move || {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "fails only once the loop has ended, and then the run has ended too"
            )]
            let _ = proxy.send_event(());
        });
    }
    #[cfg(feature = "dev")]
    let dev = HandlerDev::new(app);
    let pipelines = pipeline_cache::path(app.name, std::env::consts::OS, |name| {
        std::env::var_os(name)
    });
    let opens = app.opens(args, snapshot.is_some());
    if opens != Opens::Asleep {
        audio::own::warm();
    }
    // A development build opens at the app's size each run, as tools expect, unless it opens as a
    // player's run does.
    let placements = (!cfg!(feature = "dev") || opens != Opens::Asleep)
        .then(|| app.user_dir(dirs::Kind::State))
        .flatten()
        .map(Store::new);
    let mut handler = Handler {
        pipelines,
        opens,
        placements,
        placed: None,
        filling: None,
        moved: None,
        windowed: app.window_size,
        app,
        args,
        vulkan: Some(vulkan),
        snapshot,
        window: None,
        render: None,
        #[cfg(feature = "dev")]
        dev,
        resized: None,
        monitor: None,
        display_moved: false,
        gamepads: Gamepads::default(),
        clipboard: Clipboard::default(),
        modifiers: Modifiers::default(),
        cx: Context::new(None),
        clock: Clock::default(),
        limiter: Limiter::default(),
        stepper: Stepper::default(),
        api,
        frames: 0,
        minimized: false,
        focused: false,
        covered: false,
        shown: false,
        visible: None,
        grab: Grab::default(),
        awake: Awake::default(),
        pointer: WindowPointer::default(),
        waiting: None,
        error: None,
        ran: None,
        panic: None,
    };
    let ran = event_loop.run_app(&mut handler);
    if let Some(panic) = handler.panic.take() {
        panic::resume_unwind(panic);
    }
    ran.map_err(|error| {
        Error::new(
            codes::ENGINE_WINDOW,
            "the window system's event loop failed",
        )
        .with_source(error)
    })?;
    match (handler.error, handler.ran) {
        (Some(error), _) => Err(error),
        (None, Some(ran)) => Ok(ran),
        (None, None) => Err(Error::new(
            codes::ENGINE_WINDOW,
            "the event loop ended before the window opened",
        )),
    }
}

/// The event loop's state. The layers attach while the renderer exists.
struct Handler<'a> {
    app: &'a mut App,
    args: &'a Args,
    /// What the renderer starts on once the window opens.
    vulkan: Option<Vulkan>,
    /// The snapshot the run starts from, restored once the window opens.
    snapshot: Option<Snapshot>,
    window: Option<Arc<Window>>,
    /// Renders each frame while the next runs.
    ///
    /// It is declared before `dev`'s viewports and `cx`, which hold windows too. So it drops first
    /// and returns the renderer, and the renderer drops before its windows.
    render: Option<RenderThread>,
    #[cfg(feature = "dev")]
    dev: HandlerDev,
    /// The pipeline cache's file. It is loaded as the renderer starts and saved as it ends.
    pipelines: Option<PathBuf>,
    /// How the run opens its front end.
    opens: Opens,
    /// What keeps the window's placement, in a run that does ([`placement`]).
    placements: Option<Store>,
    /// The placement that `placements` has.
    placed: Option<WindowPlacement>,
    /// The window's opening in fullscreen, until it fills its monitor or its mode is set. While
    /// there's one, its placement isn't kept, because the player didn't choose it.
    filling: Option<Filling>,
    /// When the window last moved, or was resized, if its placement since isn't kept yet.
    moved: Option<Instant>,
    /// The window's size in logical pixels as it was last windowed, kept while maximized or
    /// fullscreen.
    windowed: [u32; 2],
    /// The main window's size since the renderer was last told. The renderer is told once back
    /// from rendering.
    resized: Option<PhysicalSize<u32>>,
    /// The main window's monitor, as of the window's last move.
    monitor: Option<MonitorHandle>,
    /// Whether the main window may have come to another display since the renderer last asked what
    /// its display takes, or the display's settings may have changed.
    display_moved: bool,
    /// Opened with the window, because Windows gives a pad's input only to a focused window.
    gamepads: Gamepads,
    clipboard: Clipboard,
    /// The modifiers the main window says are held. The layers get them where they missed them.
    modifiers: Modifiers,
    cx: Context,
    clock: Clock,
    limiter: Limiter,
    stepper: Stepper,
    api: Option<Api>,
    frames: u64,
    /// Set while the window has no area to render into.
    minimized: bool,
    /// Whether the window has the keyboard's focus, and whether other windows cover it whole, as
    /// the system last said. They cap frames without the tool API ([`frame_rate::cap`]).
    focused: bool,
    covered: bool,
    /// Whether the window has shown, once the layers loaded. It opens hidden.
    shown: bool,
    /// Shared visibility flag read by the main swapchain's paced acquire wait on the render thread.
    visible: Option<Arc<AtomicBool>>,
    /// The cursor's grab, as [`hold_cursor`](Self::hold_cursor) last left it.
    grab: Grab,
    awake: Awake,
    pointer: WindowPointer,
    /// Tells `ping` that frames have paused while minimized.
    waiting: Option<Waited>,
    error: Option<Error>,
    ran: Option<Ran>,
    /// A panic rendering the last frame as the loop ends.
    ///
    /// It resumes after the loop, because winit on Windows drops a panic that leaves `exiting`.
    panic: Option<Box<dyn Any + Send>>,
}

/// What a development build's event loop adds: the UI, the windows panels tear off into, and what
/// routes input between them and the layers.
///
/// Its fields drop in this order, after the renderer.
#[cfg(feature = "dev")]
struct HandlerDev {
    chrome: Chrome,
    /// Windows' frame around the main window, when the UI draws its title bar.
    #[cfg(target_os = "windows")]
    frame: Option<Frame>,
    egui: egui::Context,
    /// Whether frames run egui's pass, until one shows it has nothing to draw.
    egui_runs: bool,
    egui_winit: Option<WindowInput>,
    /// Which main-window input reaches the layers through the game's view, in a dockspace.
    view_input: Option<ViewInput>,
    /// The windows panels tear off into.
    viewports: Option<Viewports>,
    dock: Dock,
}

#[cfg(feature = "dev")]
impl HandlerDev {
    /// `app`'s UI, before its window opens. The dock reads its saved layout.
    fn new(app: &App) -> Self {
        let layout = dock::path(app.name, std::env::consts::OS, |name| {
            std::env::var_os(name)
        });
        let chrome = Chrome::new(app.custom_title_bar);
        Self {
            chrome,
            #[cfg(target_os = "windows")]
            frame: None,
            egui: egui_context(),
            egui_runs: true,
            egui_winit: None,
            view_input: app.view_panel.map(|_| ViewInput::new()),
            viewports: None,
            dock: Dock::new(
                layout,
                chrome,
                app.view_panel,
                app.custom_title_bar,
                &app.docked,
            ),
        }
    }
}

impl Handler<'_> {
    fn open(&mut self, event_loop: &ActiveEventLoop) -> Result<()> {
        let _zone = gg_core::zone!();
        // As the player left it, else the app's size on the primary monitor, fitting the monitor.
        self.placed = self.placements.as_ref().and_then(WindowPlacement::read);
        let kept = self.placed.clone();
        let monitors: Vec<_> = event_loop.available_monitors().collect();
        let monitor = (kept.as_ref())
            .and_then(|kept| placement::named(&monitors, kept.monitor.as_deref()))
            .or_else(|| event_loop.primary_monitor());
        self.windowed =
            placement::opening_size(kept.as_ref().map(|kept| kept.size), self.app.window_size);
        // The launcher's window is its own, centered on the monitor the game opens on.
        let launcher = self.app.launcher;
        let size = placement::fit(
            if launcher { LAUNCHER } else { self.windowed },
            monitor.as_ref(),
        );
        let icon = self.app.icon.and_then(|png| {
            window_icon(png)
                .inspect_err(|error| gg_core::log_warn!(error))
                .ok()
        });
        // Hidden until the layers have loaded, so the player doesn't watch an empty window that
        // can't be moved or closed meanwhile. Wayland shows a window at its first frame anyway.
        let attributes = Window::default_attributes()
            .with_title(self.app.name)
            .with_inner_size(size)
            .with_visible(false);
        let rects = monitors
            .iter()
            .map(|monitor| (monitor.position(), monitor.size()));
        let at = match launcher {
            true => monitor
                .as_ref()
                .map(|monitor| placement::centered(size, monitor)),
            false => (kept.as_ref())
                .and_then(|kept| kept.position)
                .and_then(|at| placement::on_screen(at, rects)),
        };
        let maximized = !launcher && kept.as_ref().is_some_and(|kept| kept.maximized);
        let attributes = attributes.with_maximized(maximized);
        let attributes = match at {
            Some(at) => attributes.with_position(at),
            None => attributes,
        };
        let fullscreen = match &kept {
            _ if launcher => false,
            Some(kept) => kept.fullscreen,
            None => self.app.opens_fullscreen(self.opens),
        };
        // The taskbar and Alt+Tab show the big icon. winit sets it apart from the title bar's.
        #[cfg(target_os = "windows")]
        let attributes = {
            use winit::platform::windows::WindowAttributesExtWindows as _;
            attributes.with_taskbar_icon(icon.clone())
        };
        let attributes = attributes.with_window_icon(icon);
        #[cfg(feature = "dev")]
        let attributes = chrome::attributes(self.dev.chrome, attributes);
        let attributes = match launcher {
            true => launcher_attributes(attributes),
            false => attributes,
        };
        let window = event_loop.create_window(attributes).map_err(|error| {
            Error::new(codes::ENGINE_WINDOW, "can't create the window").with_source(error)
        })?;
        #[cfg(all(target_os = "windows", feature = "dev"))]
        if self.dev.chrome == Chrome::InWindowsFrame {
            self.dev.frame = Some(Frame::install(&window)?);
        }
        let window = Arc::new(window);
        // macOS opens the window's inside there, and its title bar above. Each run would open it
        // higher than the last left it.
        if cfg!(target_os = "macos")
            && let Some(at) = at.filter(|_| !maximized)
        {
            window.set_outer_position(at);
        }
        let size = window.inner_size();
        info!(
            width = size.width,
            height = size.height,
            scale = window.scale_factor(),
            "Window opened"
        );
        let pipelines = (self.pipelines.as_deref())
            .map(pipeline_cache::load)
            .unwrap_or_default();
        let mut settings = Settings {
            pipeline_cache: Some(&pipelines),
            pipeline_cache_file: self.pipelines.as_deref(),
            ..settings(self.app, self.args)
        };
        // The player's GPU, where no flag names one.
        let kept = (self.opens != Opens::Asleep)
            .then(|| PlayerSettings::kept_early(self.app).and_then(|kept| kept.gpu));
        if let (GpuChoice::Best, Some(Some(kept))) = (settings.gpu, &kept) {
            settings.gpu = GpuChoice::Preferred(kept);
        }
        let vulkan = (self.vulkan.take()).expect("the window opens once");
        let PhysicalSize { width, height } = size;
        let renderer = Renderer::windowed(vulkan, &settings, window.clone(), width, height)?;
        self.visible = renderer.visibility();
        self.render = Some(RenderThread::start(renderer)?);
        #[cfg(feature = "dev")]
        self.start_egui(event_loop, &window);
        self.gamepads = Gamepads::open(window.has_focus());
        self.window = Some(window);
        self.start_context();
        let snapshot = self.snapshot.take();
        start(
            &mut self.app.stack,
            &mut self.cx,
            &mut self.stepper,
            snapshot,
            self.args.stopped,
            self.args.paused,
            self.api.is_some(),
        )?;
        // Frames draw while their ticks run, a frame behind them, unless those are short.
        self.app.stack.tick_away(true)?;
        // Fullscreen before it shows, so it never shows windowed. On macOS once shown, because a
        // fullscreen window gets a space of its own, which the system moves it to.
        if let Some(window) = &self.window {
            let mut fill = |now: bool| {
                if fullscreen && now {
                    self.filling = Some(Filling::start(window, monitor.clone()));
                }
            };
            fill(cfg!(not(target_os = "macos")));
            window.set_visible(true);
            fill(cfg!(target_os = "macos"));
            self.shown = true;
            self.sync_visible();
            self.focused = window.has_focus();
        }
        Ok(())
    }

    /// Has egui take the main window's input, and tear panels off into windows of their own.
    #[cfg(feature = "dev")]
    fn start_egui(&mut self, event_loop: &ActiveEventLoop, window: &Arc<Window>) {
        self.dev.egui_winit = Some(WindowInput::new(&self.dev.egui, ViewportId::ROOT, window));
        self.dev.viewports = Some(Viewports::new(
            &self.dev.egui,
            event_loop,
            window.clone(),
            self.dev.chrome,
        ));
    }

    /// The run's context, in the opened window, set up as the settings and flags say.
    fn start_context(&mut self) {
        let window = (self.window.clone()).expect("the context starts once the window opened");
        self.cx = Context::of_run(Some(crate::Window::new(window.clone())), self.app, true);
        self.cx.frame.pace.may_rest = true;
        self.monitor = window.current_monitor();
        let rate = crate::layer::refresh_rate(self.monitor.as_ref());
        frame_rate::set_refresh_rate(&mut self.cx, rate);
        // Vsync and a cap: what the settings kept, else the app's default. Flags override them for
        // the run. A build without `dev` presents at the display's rate, so a menu doesn't render
        // thousands of frames a second.
        #[cfg(feature = "dev")]
        let kept = {
            crate::game_scale::start(&mut self.cx);
            frame_rate::start(&mut self.cx)
        };
        #[cfg(not(feature = "dev"))]
        let kept = (true, None);
        self.cx.ui.front.opens = self.opens;
        let kept = if self.opens == Opens::Asleep {
            kept
        } else {
            self.cx.read_settings();
            self.cx.read_progress();
            (self.cx.vsync(), self.cx.max_fps())
        };
        let (vsync, max) = match (self.args.vsync, self.args.max_fps) {
            (false, None) => kept,
            flags => flags,
        };
        self.cx.set_vsync(vsync);
        self.cx.set_max_fps(max);
        // The flag's scale holds over the player's.
        if let Some(scale) = self.args.render_scale {
            self.cx.set_render_scale(scale);
        }
        if let Some(render) = &mut self.render {
            let renderer = render.renderer();
            self.cx.set_hdr_supported(renderer.hdr_supported());
            self.cx.set_display_peak(renderer.display_peak());
            self.cx.set_display_light(renderer.display_light());
            self.cx.set_vsync_forced(renderer.vsync_forced());
            self.cx.ui.front.gpus = Gpus {
                names: renderer.gpus().to_vec(),
                in_use: renderer.gpu_name().to_owned(),
                named: self.args.gpu.is_some(),
            };
        }
        self.cx.ui.front.launch = self.app.launcher.then(|| self.offered(&window));
        #[cfg(feature = "dev")]
        self.cx
            .dev
            .handed
            .set_dockspace(self.dev.view_input.is_some());
        api::debug(&self.api, &mut self.cx);
        crate::debug_overlays::start(&mut self.cx, self.args.overlays.as_deref());
    }

    /// Keeps the window's placement for the next run, if it changed.
    ///
    /// Not if the window never showed, because the run failed as it started, nor while it's still
    /// to fill its monitor or the player is asked whether to keep its mode. Not the launcher's
    /// window, which isn't the game's.
    fn keep_placement(&mut self) {
        let keeps = self.shown
            && self.filling.is_none()
            && !self.cx.ui.front.tries_window
            && !self.app.launcher;
        let (Some(store), Some(window), true) = (&self.placements, &self.window, keeps) else {
            return;
        };
        self.moved = None;
        let maximized = (self.placed.as_ref()).is_some_and(|placed| placed.maximized);
        let Some(placement) = WindowPlacement::of(window, self.windowed, maximized) else {
            return;
        };
        self.windowed = placement.size;
        if self.placed.as_ref() != Some(&placement) {
            placement.save(store);
            self.placed = Some(placement);
        }
    }

    /// The game's window as its launcher first offers it, the launcher's window being `window`: as
    /// the player left it, else as a first run opens it.
    fn offered(&self, window: &Window) -> Launch {
        let monitors: Vec<_> = window.available_monitors().collect();
        let kept = self.placed.as_ref();
        let on = (kept.and_then(|kept| placement::named(&monitors, kept.monitor.as_deref())))
            .or_else(|| window.primary_monitor());
        let monitor = on
            .as_ref()
            .and_then(|on| monitors.iter().position(|it| it == on));
        let scale = on.as_ref().map_or(1.0, MonitorHandle::scale_factor);
        let windowed: PhysicalSize<u32> =
            placement::fit(self.windowed, on.as_ref()).to_physical(scale);
        Launch {
            fullscreen: kept.map_or_else(
                || self.app.opens_fullscreen(self.opens),
                |kept| kept.fullscreen,
            ),
            monitor: monitor.unwrap_or(0),
            windowed: [windowed.width, windowed.height],
            plays: false,
        }
    }

    /// Keeps the game's window as its launcher's player chose it, for the game's run, if they
    /// chose Play. Returns whether they did. A run with nowhere to keep it plays all the same.
    fn keep_launch(&self) -> bool {
        let front = &self.cx.ui.front;
        let Some(launch) = front.launch.as_ref().filter(|launch| launch.plays) else {
            return false;
        };
        if let (Some(store), Some(window)) = (&self.placements, &self.window) {
            let on = window.available_monitors().nth(launch.monitor);
            let scale = on.as_ref().map_or(1.0, MonitorHandle::scale_factor);
            let name = on.and_then(|on| on.name());
            placement::launched(launch, name, scale, self.placed.as_ref()).save(store);
        }
        true
    }

    /// Restarts the run in place, as `restart` says ([`Restart`]), in the window it has.
    ///
    /// The renderer, egui's state and the windows that panels tore off into go too. The renderer
    /// goes first, because it presents to those windows.
    #[cfg(feature = "dev")]
    fn restart(&mut self, event_loop: &ActiveEventLoop, restart: Restart) {
        let _loading = api::loading();
        self.still();
        let ticks = self.stepper.ticks;
        let teardown = Instant::now();
        Restart::tear_down(&mut self.app.stack, &mut self.cx);
        // The old renderer's pipelines reach the new one through the file.
        let mut publish = None;
        self.visible = None;
        if let Some(render) = self.render.take() {
            let (renderer, kept) = stop_for_restart(render);
            publish = kept;
            if let Some(path) = &self.pipelines {
                pipeline_cache::save(path, &renderer);
            }
        }
        let cache = self.pipelines.as_deref().map(pipeline_cache::load);
        let window = (self.window.clone()).expect("a run restarts once its window opened");
        self.dev.egui = egui_context();
        self.dev.egui_runs = true;
        self.start_egui(event_loop, &window);
        let teardown_ms = teardown.elapsed().as_millis() as u64;
        let restored = restart
            .build(self.app, ticks, teardown_ms)
            .and_then(|restored| {
                let started = Instant::now();
                let settings = Settings {
                    pipeline_cache: cache.as_deref(),
                    pipeline_cache_file: self.pipelines.as_deref(),
                    ..settings(self.app, self.args)
                };
                let vulkan = load_vulkan(self.app, self.args);
                let PhysicalSize { width, height } = window.inner_size();
                let renderer =
                    Renderer::windowed(vulkan, &settings, window.clone(), width, height)?;
                self.visible = renderer.visibility();
                self.sync_visible();
                self.render = Some(start_restarted(renderer, publish.take())?);
                self.opens = self.app.opens(self.args, true);
                self.start_context();
                self.stepper = Stepper::default();
                let serves = self.api.is_some();
                restored.resume(self.app, &mut self.cx, &mut self.stepper, serves, started)
            });
        restart::answer(&mut self.api, restored, ticks, self.stepper.ticks);
    }

    fn frame(&mut self, event_loop: &ActiveEventLoop) {
        let _zone = gg_core::zone!();
        // Before the frame's ticks, which apply what the pads did.
        let Self {
            gamepads, app, cx, ..
        } = self;
        cx.player.devices.know(gamepads.kinds());
        gamepads.poll(|event| {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = dispatch(&mut app.stack, cx, &event);
        });
        self.take_pause();
        if api::serve(
            &mut self.api,
            &mut self.cx,
            &mut self.app.stack,
            &mut self.stepper,
        ) {
            debug!("A tool asked the run to end");
            event_loop.exit();
            return;
        }
        #[cfg(feature = "dev")]
        if let Some(restart) = api::take_restart(&mut self.api) {
            self.restart(event_loop, restart);
        }
        if self.cx.exiting() {
            debug!("A layer asked the run to end");
            event_loop.exit();
            return;
        }
        if interrupt::orphaned() {
            info!("Ending the run, as stdin has ended with its supervisor");
            event_loop.exit();
            return;
        }
        let played = self.focused && front_end::keeps_awake(&self.cx);
        self.awake.keep(played.then_some(Keeps::Display));
        if let (Some(filling), Some(window)) = (&mut self.filling, &self.window) {
            let asked = self.cx.window().is_some_and(crate::Window::mode_asked);
            if asked || !filling.goes_on(window, self.focused) {
                self.filling = None;
            }
        }
        self.cx.ui.front.fills = self.filling.as_ref().is_some_and(Filling::tries);
        if (self.moved).is_some_and(|moved| moved.elapsed() >= placement::RESTS) {
            self.keep_placement();
        }
        // As the frames before asked.
        self.hold_cursor();
        if let Some(window) = &self.window {
            (self.pointer).confine(window, &self.cx, self.grab.held, self.focused);
        }
        #[cfg(feature = "dev")]
        let (Some(window), Some(render), Some(egui_winit), Some(viewports)) = (
            &self.window,
            &mut self.render,
            &mut self.dev.egui_winit,
            &self.dev.viewports,
        ) else {
            return;
        };
        #[cfg(not(feature = "dev"))]
        let (Some(window), Some(render)) = (&self.window, &mut self.render) else {
            return;
        };
        #[cfg(feature = "dev")]
        let input = self.dev.egui_runs.then(|| viewports.input(egui_winit));
        #[cfg(all(target_os = "windows", feature = "dev"))]
        if let Some(frame) = &self.dev.frame {
            self.dev.dock.set_maximize(frame.maximize());
        }
        #[cfg(feature = "dev")]
        if let Some(view_input) = &self.dev.view_input {
            self.dev.dock.set_view_focused(view_input.focused());
        }
        // egui opens the panel windows during the main window's pass.
        #[cfg(feature = "dev")]
        let pass = viewports::with_event_loop(event_loop, || {
            run_frame(
                &mut self.app.stack,
                &mut self.cx,
                self.clock.start_frame(),
                &mut self.stepper,
                input.map(|input| (&self.dev.egui, &mut self.dev.dock, input)),
            )
        });
        #[cfg(feature = "dev")]
        let mut output = pass.map(|(output, layers_draw)| {
            self.dev.egui_runs = keeps_egui(
                &self.app.stack,
                layers_draw,
                self.dev.chrome,
                &self.dev.dock,
            );
            output
        });
        // After the pass, so after the press that asked and took the keys.
        #[cfg(feature = "dev")]
        if self.dev.dock.take_focus_asked()
            && let Some(view_input) = &mut self.dev.view_input
        {
            view_input.give_focus(&self.dev.egui);
        }
        #[cfg(feature = "dev")]
        let (mut ui, tessellated) = match &mut output {
            Some(output) => tessellate(&self.dev.egui, output),
            None => (FrameUi::default(), Duration::ZERO),
        };
        // Without `dev` there's no UI: frames run no egui pass and hand the renderer none.
        #[cfg(not(feature = "dev"))]
        let (ui, tessellated) = {
            let dt = self.clock.start_frame();
            run_frame(
                &mut self.app.stack,
                &mut self.cx,
                dt,
                &mut self.stepper,
                None,
            );
            (FrameUi::default(), Duration::ZERO)
        };
        self.gamepads.rumble(&mut self.cx);
        if let Some(copied) = self.cx.output.copied.take() {
            self.clipboard.copy(copied);
        }
        // The game's pointer over its view, and no cursor while it's grabbed. egui keeps its own
        // cursors over its panels.
        let (grabbed, focused) = (self.grab.hidden, self.focused);
        #[cfg(feature = "dev")]
        let in_egui = if let Some(output) = &mut output {
            let over = match &self.dev.view_input {
                Some(_) => under(&self.dev.dock, &self.dev.egui, Some(egui_winit)) == Under::View,
                None => !self.dev.egui.egui_wants_pointer_input(),
            };
            let output = &mut output.platform_output;
            (self.pointer).show_in_egui(&mut self.cx, output, over, grabbed, focused);
            true
        } else {
            false
        };
        #[cfg(not(feature = "dev"))]
        let in_egui = false;
        if !in_egui {
            (self.pointer).show(event_loop, window, &mut self.cx, grabbed, focused);
        }
        // The frame before, which rendered meanwhile.
        let (mut minimized, mut failed) = (false, None);
        match take_back(render, &mut self.cx, tessellated) {
            Ok(Some(true)) => {
                self.frames += 1;
                if self.args.frames.is_some_and(|limit| self.frames >= limit) {
                    event_loop.exit();
                }
            }
            // Nothing was presented. Without a window area, rendering waits for a resize.
            // Otherwise the swapchain is rebuilt for the next frame.
            Ok(Some(false)) => {
                let size = window.inner_size();
                minimized = size.width == 0 || size.height == 0;
            }
            Ok(None) => {}
            Err(error) => {
                failed = Some(error);
                event_loop.exit();
            }
        }
        api::frame_back(&mut self.api, render, &self.cx, &self.stepper);
        // An ending run hands over no more frames, because a frame past `--frames` would present.
        #[cfg(feature = "dev")]
        let mut close = false;
        if !event_loop.exiting() {
            let renderer = render.renderer();
            if let Some(size) = self.resized.take() {
                renderer.resize(size.width, size.height);
            }
            renderer.set_vsync(self.cx.vsync());
            renderer.set_visible(self.shown && !self.covered && !self.minimized);
            if mem::take(&mut self.display_moved) {
                renderer.check_display();
            }
            renderer.watch_display();
            self.cx.set_hdr_supported(renderer.hdr_supported());
            self.cx.set_display_peak(renderer.display_peak());
            self.cx.set_display_light(renderer.display_light());
            self.cx.set_vsync_forced(renderer.vsync_forced());
            // The game's view, which is the whole window without egui.
            let size = window.inner_size();
            let view = Viewport {
                origin: [0, 0],
                size: [size.width, size.height],
            };
            #[cfg(feature = "dev")]
            let view = match &mut output {
                Some(output) => {
                    let outputs = mem::take(&mut output.viewport_output);
                    (ui.windows, close) =
                        viewports.end_frame(&self.dev.egui, egui_winit, outputs, renderer);
                    Viewport::from_points(self.dev.dock.view(), ui.pixels_per_point)
                }
                None => view,
            };
            hand_off(render, &mut self.cx, view, ui);
        }
        // The ticks that ran while the frame drew, before anything between frames reads the world.
        self.app.stack.collect(&mut self.cx, &mut self.stepper);
        #[cfg(all(target_os = "windows", feature = "dev"))]
        if let Some(frame) = &self.dev.frame {
            let ppp = egui_winit::pixels_per_point(&self.dev.egui, window);
            frame.set_caption(self.dev.dock.caption(), ppp);
        }
        // egui's requests of the main window (the cursor) don't wait for the render.
        #[cfg(feature = "dev")]
        if let Some(output) = output {
            viewports::copy_out(&output.platform_output);
            (egui_winit.state).handle_platform_output_with_event_loop(
                window,
                event_loop,
                output.platform_output,
            );
        }
        if minimized {
            self.set_minimized(true);
        }
        if let Some(error) = failed {
            self.fail(event_loop, error);
        }
        if let Err(error) = self.app.stack.recorded() {
            self.fail(event_loop, error);
        }
        #[cfg(feature = "dev")]
        if close {
            self.close(event_loop);
        }
        if self.can_frame(event_loop) {
            self.rest();
        }
    }

    /// Waits until the next frame is to start. The frame that ends counts the wait, and the next
    /// one takes the input that came meanwhile, which the event loop gives in between.
    fn rest(&mut self) {
        if let Some(render) = &mut self.render {
            rest(render, &mut self.cx);
        }
        let serves = self.api.is_some();
        let max = frame_rate::cap(self.cx.max_fps(), serves, self.focused, self.covered);
        let waited = self.limiter.wait(max);
        self.cx.frame.perf.limited(waited);
    }

    /// Opens the OS's window menu where the title bar was right-clicked, between frames.
    ///
    /// On Windows the menu's loop passes on no redraws. So frames pause, and the clock restarts as
    /// the menu closes. Wayland's compositor shows the menu while frames go on.
    #[cfg(feature = "dev")]
    fn show_window_menu(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let ppp = egui_winit::pixels_per_point(&self.dev.egui, window);
        let at = (self.dev.dock.take_window_menu())
            .map(|pos| Position::from(PhysicalPosition::new(pos.x * ppp, pos.y * ppp)));
        // In Windows' frame, the free space is the OS's, and the frame keeps its right-click.
        #[cfg(target_os = "windows")]
        let at = (self.dev.frame.as_ref())
            .and_then(Frame::take_window_menu)
            .map(Position::from)
            .or(at);
        if let Some(at) = at {
            let waiting = api::waiting(Waiting::Menu);
            window.show_window_menu(at);
            drop(waiting);
            #[cfg(target_os = "windows")]
            self.clock.resume();
        }
    }

    /// Grabs or releases the cursor as the layers want ([`Context::set_cursor_grabbed`]).
    ///
    /// It grabs only while the window has focus, the debug overlays' bar is closed and, in a
    /// dockspace, the view shows and has the keys. A grabbed cursor is hidden, and held once it's
    /// on the view ([`cursor_on_view`](Self::cursor_on_view)).
    fn hold_cursor(&mut self) {
        let Some(window) = self.window.clone() else {
            return;
        };
        // The debug overlays' bar takes the mouse while it's open.
        #[cfg(feature = "dev")]
        let view = (self.dev.view_input.as_ref())
            .is_none_or(|input| input.focused() && self.dev.dock.view().is_positive())
            && !self.cx.dev.overlays.bar;
        #[cfg(not(feature = "dev"))]
        let view = true;
        let wants = self.cx.cursor_grabbed() && view;
        // Whether the layers ask now, and didn't as the last frame started.
        let asked = wants && !mem::replace(&mut self.grab.wanted, wants);
        let grab = wants && window.has_focus();
        let hold = grab && self.cursor_on_view(&window, asked);
        self.grab_cursor(&window, grab, hold);
    }

    /// Whether the cursor is on the view, for a grab to hold it there.
    ///
    /// The platforms that lock a cursor lock it where it is, and hide it only over the window. So
    /// a cursor held off the view would stay in sight there, and on macOS what's under it would
    /// take its clicks. A grab that finds the cursor off the view does one of these:
    ///
    /// - In a dockspace, it moves the cursor to the view's center as it starts
    ///   ([`Dock::grab_at`]), where the platform can, and holds the cursor either way.
    /// - Elsewhere, a grab the layers newly `asked` for moves the cursor to the view's center.
    /// - Any other grab waits until the cursor is seen on the view
    ///   ([`Pointers::seen_at`](crate::pointer::Pointers::seen_at)). The focus may have come back
    ///   by a press on the title bar, and a cursor moved under that press would drag the window.
    ///   A window that moved or changed size lets go the same way, because the lock holds the
    ///   cursor at a place on the screen.
    fn cursor_on_view(&mut self, window: &Window, asked: bool) -> bool {
        #[cfg(feature = "dev")]
        if let Some(input) = &self.dev.view_input {
            // A hold tried again leaves the cursor where the player moved it since.
            if !self.grab.hidden
                && !self.grab.refused
                && let Some(at) = self.dev.dock.grab_at(
                    &self.dev.egui,
                    (self.dev.egui_winit.as_ref())
                        .filter(|_| input.inside())
                        .map(WindowInput::cursor),
                )
            {
                let ppp = egui_winit::pixels_per_point(&self.dev.egui, window);
                let at = PhysicalPosition::new(at.x * ppp, at.y * ppp);
                match window.set_cursor_position(at) {
                    Ok(()) => debug!(x = at.x, y = at.y, "Cursor moved onto the view"),
                    // Wayland moves no cursor it hasn't locked. The grab goes on where the cursor
                    // is.
                    Err(error) => debug!("The cursor can't move onto the view: {error}"),
                }
            }
            return true;
        }
        let size = window.inner_size();
        let [width, height] = [size.width, size.height].map(f64::from);
        let pointers = &mut self.cx.player.pointers;
        let on_view = |[x, y]: [f64; 2]| (0.0..width).contains(&x) && (0.0..height).contains(&y);
        if pointers.seen_at().is_some_and(on_view) {
            return true;
        }
        if !asked {
            return false;
        }
        let at = PhysicalPosition::new(width / 2.0, height / 2.0);
        match window.set_cursor_position(at) {
            Ok(()) => {
                debug!(x = at.x, y = at.y, "Cursor moved onto the view");
                // macOS sends no move for it.
                pointers.put([at.x, at.y]);
                true
            }
            // Wayland moves no cursor it hasn't locked. The grab waits for the cursor.
            Err(error) => {
                debug!("The cursor can't move onto the view: {error}");
                false
            }
        }
    }

    /// Hides the cursor for a grab (`grab`) and holds it there (`hold`), or shows it and lets it
    /// go, where either changed.
    ///
    /// It locks the cursor where the platform can (Windows, macOS, Wayland). Otherwise it confines
    /// the cursor (X11, which still reports raw motion past the edges). A hold the OS refuses for
    /// now is tried again each frame, and the cursor shows meanwhile ([`Grab`]). If neither works,
    /// it warns `engine.cursor_grab` and keeps the cursor hidden.
    fn grab_cursor(&mut self, window: &Window, grab: bool, hold: bool) {
        use winit::window::CursorGrabMode;
        if self.grab.wants(hold) {
            if hold {
                let held = (window.set_cursor_grab(CursorGrabMode::Locked))
                    .or_else(|_| window.set_cursor_grab(CursorGrabMode::Confined));
                match held {
                    Ok(()) => {
                        self.grab.tried(true, false);
                        debug!("Cursor held");
                    }
                    Err(error @ ExternalError::Os(_)) => {
                        if self.grab.tried(true, true) {
                            warn!(
                                code = codes::ENGINE_CURSOR_GRAB.as_str(),
                                "The cursor can't be grabbed yet: {error}; each frame tries \
                                 again, and the cursor shows meanwhile"
                            );
                        }
                    }
                    Err(error) => {
                        self.grab.tried(true, false);
                        warn!(
                            code = codes::ENGINE_CURSOR_GRAB.as_str(),
                            "The cursor can't be grabbed: {error}; it's hidden, and the mouse's \
                             raw motion still comes"
                        );
                    }
                }
            } else {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "a window that can't grab the cursor holds no grab to release"
                )]
                let _ = window.set_cursor_grab(CursorGrabMode::None);
                self.grab.tried(false, false);
                debug!("Cursor let go");
            }
        }
        // A hold the OS refused for now shows the cursor, so it can't wander off unseen.
        let hidden = grab && !self.grab.refused;
        if hidden != self.grab.hidden {
            self.grab.hidden = hidden;
            // A pointer hidden apart from a grab is a clear cursor on Windows, which the pointer
            // shows.
            let pointer = self.cx.player.pointers.hidden() && pointer::HIDES == Shown::Hidden;
            window.set_cursor_visible(!hidden && !pointer);
            debug!(grabbed = hidden, "Cursor grab");
        }
    }

    /// Lets go of the cursor at once, where the next frame may be late or never come: a window out
    /// of focus mustn't hold it, and a minimized one draws no frames.
    fn let_go_of_cursor(&mut self) {
        if let Some(window) = self.window.clone() {
            self.grab_cursor(&window, false, false);
        }
    }

    /// Restarts the clock if a layer paused the frames, so no frame counts the pause.
    ///
    /// An open file dialog pauses the frames. This is called at frame start and run end, not frame
    /// end. So it covers a dialog shown for an event between frames, such as the OS's close button.
    fn take_pause(&mut self) {
        if mem::take(&mut self.cx.frame.paused) {
            self.clock.resume();
        }
    }

    /// Asks the layers whether to close the main window, and exits unless one handles it.
    ///
    /// A layer that handles it keeps the window open to ask something in frames, such as whether
    /// to save. So the window is restored if minimized, because a minimized window draws no frames.
    /// It also comes to the front, as after a close from the taskbar.
    fn close(&mut self, event_loop: &ActiveEventLoop) {
        if self.dispatch(&Event::CloseRequested).is_continue() {
            debug!("Window closed");
            event_loop.exit();
            return;
        }
        if let Some(window) = &self.window {
            if self.minimized || window.is_minimized() == Some(true) {
                debug!("Window restored, because a layer kept it open as it was asked to close");
                window.set_minimized(false);
            }
            window.focus_window();
        }
    }

    /// Notes the main window's monitor's refresh rate once it moves to another monitor
    /// ([`frame_rate::set_refresh_rate`]). Reading the rate asks the system, so it isn't read at
    /// each move.
    fn follow_monitor(&mut self) {
        let Some(window) = &self.window else {
            return;
        };
        let monitor = window.current_monitor();
        if monitor != self.monitor {
            let rate = crate::layer::refresh_rate(monitor.as_ref());
            frame_rate::set_refresh_rate(&mut self.cx, rate);
            self.monitor = monitor;
        }
    }

    /// Publishes the main window's current visibility immediately so an in-flight display wait on
    /// the render thread sees minimize or occlusion transitions before `take_back` blocks.
    fn sync_visible(&self) {
        if let Some(visible) = &self.visible {
            visible.store(
                self.shown && !self.covered && !self.minimized,
                Ordering::Relaxed,
            );
        }
    }

    /// Tells the layers the window lost or regained its area, pausing or resuming rendering.
    ///
    /// The clock restarts at both, so no frame counts the pause. That holds even for the last
    /// frame, if the app quits minimized. In a session, whose ticks go on, it runs on too.
    fn set_minimized(&mut self, minimized: bool) {
        if self.minimized == minimized {
            return;
        }
        self.minimized = minimized;
        self.sync_visible();
        self.waiting = minimized.then(|| api::waiting(Waiting::Minimized));
        if !self.cx.networked() {
            self.clock.resume();
        }
        if minimized {
            debug!("Window minimized; rendering pauses until it's restored");
            self.still();
            self.let_go_of_cursor();
            self.awake.keep(None);
            api::frames_paused(&mut self.api, &mut self.cx);
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = self.dispatch(&Event::Minimized);
        } else {
            debug!("Window restored; rendering resumes");
            let Self {
                gamepads, app, cx, ..
            } = self;
            gamepads.restored(|event| {
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "which layer handled the event doesn't matter here"
                )]
                let _ = dispatch(&mut app.stack, cx, &event);
            });
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = self.dispatch(&Event::Restored);
        }
    }

    fn dispatch(&mut self, event: &Event<'_>) -> ControlFlow<()> {
        dispatch(&mut self.app.stack, &mut self.cx, event)
    }

    /// Ends every rumble at once, where the next frame may be late or never come.
    fn still(&mut self) {
        self.gamepads.still(&mut self.cx);
    }

    /// Gives the layers the modifier presses and releases they missed ([`Modifiers::missing`]).
    ///
    /// The layers get a press of each modifier the window says is held, where they hold neither
    /// key of its family. They get no presses while egui has the keys. They get a release of each
    /// press given that was since let go.
    fn give_modifiers(&mut self) {
        #[cfg(feature = "dev")]
        let presses = !self.dev.egui.egui_wants_keyboard_input();
        #[cfg(not(feature = "dev"))]
        let presses = true;
        for event in self.modifiers.missing(self.cx.raw_input(), presses) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = self.dispatch(&event);
        }
    }

    /// What of `event` reaches the layers, given whether egui `consumed` it. In a dockspace, the
    /// view decides.
    #[cfg(feature = "dev")]
    fn view_reach(&mut self, event: &Event<'_>, consumed: bool) -> Reach {
        let Some(input) = &mut self.dev.view_input else {
            return Reach::Event;
        };
        let under = under(&self.dev.dock, &self.dev.egui, self.dev.egui_winit.as_ref());
        let shown = self.dev.dock.view().is_positive();
        input.route(&self.dev.egui, event, consumed, under, shown)
    }

    /// Whether keys reach the layers.
    ///
    /// In a dockspace, its view decides: no egui modal open, the view shown, and the view has the
    /// keys or the cursor. Otherwise keys reach the layers while no egui widget has focus.
    #[cfg(feature = "dev")]
    fn keys(&self) -> bool {
        match &self.dev.view_input {
            Some(input) => {
                let under = under(&self.dev.dock, &self.dev.egui, self.dev.egui_winit.as_ref());
                input.keys(&self.dev.egui, under, self.dev.dock.view().is_positive())
            }
            None => !self.dev.egui.egui_wants_keyboard_input(),
        }
    }

    fn fail(&mut self, event_loop: &ActiveEventLoop, error: Error) {
        self.error.get_or_insert(error);
        event_loop.exit();
    }

    /// Whether a frame can run: the window is open with an area to render into, and the run isn't
    /// ending.
    fn can_frame(&self, event_loop: &ActiveEventLoop) -> bool {
        !self.minimized && !event_loop.exiting() && self.window.is_some()
    }

    /// Whether a frame can run that nobody sees: the window is minimized in a session, and the run
    /// isn't ending.
    fn can_run_unseen(&self, event_loop: &ActiveEventLoop) -> bool {
        self.minimized && self.cx.networked() && !event_loop.exiting()
    }

    /// Runs a frame nobody sees, then waits until the next is due.
    ///
    /// Input is at rest: the keys and pads let go as the window lost the focus, and no pad is
    /// polled or shaken.
    fn unseen(&mut self, event_loop: &ActiveEventLoop) {
        let _zone = gg_core::zone!();
        self.take_pause();
        self.serve_minimized(event_loop);
        if event_loop.exiting() {
            return;
        }
        let dt = self.clock.start_frame();
        run_unseen(&mut self.app.stack, &mut self.cx, dt, &mut self.stepper);
        self.still();
        if let Err(error) = self.app.stack.recorded() {
            self.fail(event_loop, error);
            return;
        }
        // Now, as no other frame comes if the session ended too.
        if self.cx.exiting() {
            debug!("A layer asked the run to end");
            event_loop.exit();
            return;
        }
        // Not once the session has ended: no frame comes until the window is back.
        let goes_on = self.cx.networked();
        self.awake.keep(goes_on.then_some(Keeps::Pace));
        self.limiter.wait(Some(frame_rate::UNSEEN));
    }

    /// Runs a frame, unless the window has no area to render into.
    fn redraw(&mut self, event_loop: &ActiveEventLoop) {
        // No frame runs without a window area, because it would count the pause.
        if !self.minimized {
            self.give_modifiers();
            self.frame(event_loop);
            #[cfg(feature = "dev")]
            self.show_window_menu();
        }
    }

    /// Handles a tool API request, and stdin's end under `--supervised`, while the window is
    /// minimized.
    ///
    /// Requests that need a drawn frame fail with `api.paused`.
    fn serve_minimized(&mut self, event_loop: &ActiveEventLoop) {
        if interrupt::orphaned() {
            info!("Ending the run, as stdin has ended with its supervisor");
            event_loop.exit();
            return;
        }
        #[cfg(feature = "dev")]
        loop {
            if api::serve_paused(
                &mut self.api,
                &mut self.cx,
                &mut self.app.stack,
                &mut self.stepper,
            ) {
                debug!("A tool asked the run to end");
                event_loop.exit();
                return;
            }
            if let Some(restart) = api::take_restart(&mut self.api) {
                self.restart(event_loop, restart);
                if self.cx.exiting() {
                    debug!("A layer asked the run to end");
                    event_loop.exit();
                    return;
                }
                continue;
            }
            if self.cx.exiting() {
                debug!("A layer asked the run to end");
                event_loop.exit();
                return;
            }
            break;
        }
        #[cfg(not(feature = "dev"))]
        if api::serve_paused(
            &mut self.api,
            &mut self.cx,
            &mut self.app.stack,
            &mut self.stepper,
        ) || self.cx.exiting()
        {
            debug!("A tool or layer asked the run to end");
            event_loop.exit();
        }
    }

    /// Asks for a frame, unless it can't run. On macOS it asks for none, because `about_to_wait`
    /// runs the frames.
    fn request_frame(&self, event_loop: &ActiveEventLoop) {
        #[cfg(target_os = "macos")]
        let _ = event_loop;
        #[cfg(not(target_os = "macos"))]
        if self.can_frame(event_loop)
            && let Some(window) = &self.window
        {
            window.request_redraw();
        }
    }
}

/// Moves drown the rest. Key names alone can reveal a session code, even without the text.
fn traceable(event: &Event<'_>) -> bool {
    !matches!(
        event,
        Event::CursorMoved { .. }
            | Event::MouseMotion { .. }
            | Event::Paste(_)
            | Event::Text(_)
            | Event::Key { .. }
    )
}

fn dispatch(stack: &mut Stack, cx: &mut Context, event: &Event<'_>) -> ControlFlow<()> {
    if traceable(event) {
        trace!(?event, "Event");
    }
    stack.event(cx, event)
}

/// The OS's clipboard, opened at the first paste or copy.
///
/// On Linux, opening it connects to the display server. A failed open, read or write warns
/// (`ui.clipboard`), and that paste or copy does nothing.
#[derive(Default)]
pub(crate) struct Clipboard(Option<arboard::Clipboard>);

impl Clipboard {
    fn opened(&mut self) -> Option<&mut arboard::Clipboard> {
        if self.0.is_none() {
            match arboard::Clipboard::new() {
                Ok(clipboard) => self.0 = Some(clipboard),
                Err(error) => warn!(
                    code = codes::UI_CLIPBOARD.as_str(),
                    "Can't open the OS's clipboard: {error}"
                ),
            }
        }
        self.0.as_mut()
    }

    pub(crate) fn paste(&mut self) -> Option<String> {
        match self.opened()?.get_text() {
            Ok(text) => Some(text),
            Err(arboard::Error::ContentNotAvailable) => None,
            Err(error) => {
                warn!(
                    code = codes::UI_CLIPBOARD.as_str(),
                    "Can't read the OS's clipboard: {error}"
                );
                None
            }
        }
    }

    pub(crate) fn copy(&mut self, text: String) {
        if let Some(clipboard) = self.opened()
            && let Err(error) = clipboard.set_text(text)
        {
            warn!(
                code = codes::UI_CLIPBOARD.as_str(),
                "Can't write the OS's clipboard: {error}"
            );
        }
    }
}

/// What's at the cursor in the main window, as `dock` drew it last frame.
#[cfg(feature = "dev")]
fn under(dock: &Dock, egui: &egui::Context, input: Option<&WindowInput>) -> Under {
    let cursor = input.map(WindowInput::cursor);
    cursor.map_or(Under::Other, |cursor| dock.under(egui, cursor))
}

impl ApplicationHandler for Handler<'_> {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        // Desktop platforms resume once, at startup.
        if self.window.is_some() {
            return;
        }
        if let Err(error) = self.open(event_loop) {
            self.fail(event_loop, error);
        } else if self.args.frames == Some(0) {
            event_loop.exit();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
        #[cfg(feature = "dev")]
        if let (Some(window), Some(viewports)) = (&self.window, &self.dev.viewports)
            && window.id() != id
        {
            viewports.window_event(id, &event);
            return;
        }
        // Without `dev` there's no UI and only one window. Events go straight to the layers.
        #[cfg(not(feature = "dev"))]
        let _ = id;
        // egui, the top overlay, sees each event first and keeps what it wants: clicks on its
        // panels, and keys while a widget has focus. egui-winit keeps every Tab press to move
        // focus. So while keys reach the layers (see `keys`), Tab skips egui. Once egui has
        // stopped running, as in an app with no UI, it sees nothing.
        #[cfg(feature = "dev")]
        let tab_for_layers = matches!(
            &event,
            WindowEvent::KeyboardInput { event, .. }
                if event.logical_key == Key::Named(NamedKey::Tab)
        ) && self.keys();
        #[cfg(feature = "dev")]
        let mut consumed = false;
        #[cfg(feature = "dev")]
        if self.dev.egui_runs
            && !matches!(event, WindowEvent::RedrawRequested)
            && !tab_for_layers
            && let (Some(window), Some(egui_winit)) = (&self.window, &mut self.dev.egui_winit)
        {
            consumed = egui_winit.on_window_event(window, &event).consumed;
        }
        // Releases always reach the layers. Otherwise egui would keep the release of a key held
        // before a text field took focus, or of a button pressed over the scene and released over
        // a panel.
        #[cfg(feature = "dev")]
        {
            consumed &= !matches!(
                &event,
                WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Released
            ) && !matches!(
                event,
                WindowEvent::MouseInput {
                    state: ElementState::Released,
                    ..
                }
            );
        }
        // A press while an egui menu is open closes it, and only the menu gets it. egui doesn't
        // count a press outside its areas as its own.
        #[cfg(feature = "dev")]
        {
            consumed |= self.dev.egui_runs
                && matches!(
                    event,
                    WindowEvent::MouseInput {
                        state: ElementState::Pressed,
                        ..
                    }
                )
                && egui::Popup::is_any_open(&self.dev.egui);
        }
        // Outside a dockspace, a press one of egui's widgets senses within its interact radius is
        // egui's: egui's hit test arms the widget, though egui-winit keeps only presses over its
        // areas. In a dockspace, the view's own widget senses presses beside the view's edge.
        #[cfg(feature = "dev")]
        {
            consumed |= self.dev.egui_runs
                && self.dev.view_input.is_none()
                && matches!(
                    event,
                    WindowEvent::MouseInput {
                        state: ElementState::Pressed,
                        ..
                    }
                )
                && (self.dev.egui_winit.as_ref())
                    .is_some_and(|input| crate::dock::senses_press(&self.dev.egui, input.cursor()));
        }
        // In a dockspace, the view decides what reaches the layers, among what egui keeps.
        #[cfg(feature = "dev")]
        let kept = consumed && self.dev.view_input.is_none();
        if let WindowEvent::ModifiersChanged(modifiers) = &event {
            self.modifiers.set(event::modifier_bits(modifiers));
        }
        self.cx.player.pointers.window_event(&event);
        // A player changes a display's settings in the system's, then comes back to the window.
        self.display_moved |= matches!(
            event,
            WindowEvent::Moved(_)
                | WindowEvent::Resized(_)
                | WindowEvent::ScaleFactorChanged { .. }
                | WindowEvent::Focused(true)
        );
        if matches!(event, WindowEvent::Moved(_) | WindowEvent::Resized(_)) {
            self.moved = Some(Instant::now());
        }
        match event {
            WindowEvent::Resized(size) => {
                self.resized = Some(size);
                if size.width == 0 || size.height == 0 {
                    self.set_minimized(true);
                    return;
                }
                self.set_minimized(false);
                #[expect(
                    clippy::let_underscore_must_use,
                    reason = "which layer handled the event doesn't matter here"
                )]
                let _ = self.dispatch(&Event::Resized {
                    width: size.width,
                    height: size.height,
                });
                // Frames stop without a window area. Windows doesn't call `about_to_wait` to
                // restart them while the user drags an edge.
                self.request_frame(event_loop);
            }
            // A window covered by other windows renders fewer frames, but as many while tools
            // watch, because an agent's capture needs them ([`frame_rate::cap`]). macOS keeps a
            // minimized window's area and says only that it's hidden.
            WindowEvent::Occluded(occluded) => {
                self.covered = occluded;
                #[cfg(target_os = "macos")]
                if let Some(minimized) =
                    (self.window.as_ref()).and_then(|window| window.is_minimized())
                {
                    self.set_minimized(minimized);
                }
                self.sync_visible();
            }
            WindowEvent::RedrawRequested => {
                // A redraw asked for before minimizing still comes, and Windows sends one on
                // restoring, before the resize that ends the pause. On macOS only AppKit's
                // redraws come.
                self.redraw(event_loop);
                // Windows doesn't call `about_to_wait` while it moves or resizes a window in its
                // own loop, so each frame asks for the next. Otherwise winit calls it between
                // frames, and the two requests make one.
                self.request_frame(event_loop);
            }
            WindowEvent::Moved(_) => self.follow_monitor(),
            // These events stay private even before conversion to the engine's events.
            #[cfg(feature = "dev")]
            WindowEvent::CursorMoved { .. }
            | WindowEvent::KeyboardInput { .. }
            | WindowEvent::Ime(_)
                if kept => {}
            #[cfg(feature = "dev")]
            _ if kept => trace!(?event, "Event kept by the UI"),
            WindowEvent::CloseRequested => self.close(event_loop),
            other => event::convert(&other, self.modifiers.held(), |event| {
                if !self.modifiers.admits(&event) {
                    return;
                }
                if let Event::Focused(focused) = event {
                    self.focused = focused;
                    if !focused {
                        self.still();
                        self.let_go_of_cursor();
                    }
                }
                #[cfg(feature = "dev")]
                match self.view_reach(&event, consumed) {
                    Reach::Nothing => {
                        if traceable(&event) {
                            trace!(?event, "Event kept from the layers");
                        }
                        return;
                    }
                    Reach::MoveThen { x, y } => {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "which layer handled the event doesn't matter here"
                        )]
                        let _ = self.dispatch(&Event::CursorMoved { x, y });
                    }
                    Reach::Event => {}
                }
                // The pads release first, as the window loses focus.
                if let Event::Focused(focused) = event {
                    let Self {
                        gamepads, app, cx, ..
                    } = &mut *self;
                    gamepads.focus(focused, |event| {
                        #[expect(
                            clippy::let_underscore_must_use,
                            reason = "which layer handled the event doesn't matter here"
                        )]
                        let _ = dispatch(&mut app.stack, cx, &event);
                    });
                }
                let handled = self.dispatch(&event).is_break();
                // Alt+Enter, or Ctrl+Cmd+F on macOS, toggles fullscreen unless a layer took it.
                if let Event::Key {
                    key,
                    pressed: true,
                    repeat,
                } = event
                    && !handled
                    && crate::layer::toggles_mode(
                        key,
                        repeat,
                        self.cx.raw_input(),
                        cfg!(target_os = "macos"),
                    )
                    && !self.app.launcher
                    && let Some(window) = self.cx.window()
                {
                    window.toggle_mode();
                }
                // What's on the clipboard, after the key that pasted it. AltGr+V types instead.
                if let Event::Key {
                    key: crate::Key::KeyV,
                    pressed: true,
                    ..
                } = event
                    && self.cx.raw_input().shortcut_down()
                    && let Some(pasted) = self.clipboard.paste()
                {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "which layer handled the event doesn't matter here"
                    )]
                    let _ = self.dispatch(&Event::Paste(&pasted));
                }
            }),
        }
    }

    /// The mouse's raw motion.
    ///
    /// winit reports it while the window has focus (`WhenFocused`, its default). In a dockspace,
    /// it reaches the layers only while keys do, or during a drag the view started.
    fn device_event(&mut self, _: &ActiveEventLoop, _: DeviceId, event: DeviceEvent) {
        let Some(event) = event::device(&event) else {
            return;
        };
        #[cfg(feature = "dev")]
        if self.view_reach(&event, false) == Reach::Nothing {
            return;
        }
        #[expect(
            clippy::let_underscore_must_use,
            reason = "which layer handled the event doesn't matter here"
        )]
        let _ = self.dispatch(&event);
    }

    fn about_to_wait(&mut self, event_loop: &ActiveEventLoop) {
        // Frames run back to back, paced by the render thread. Presentation paces the render
        // thread: the GPU under mailbox and immediate, the display under FIFO (`--vsync`).
        #[cfg(not(target_os = "macos"))]
        self.request_frame(event_loop);
        // winit's macOS loop takes its whole list of windows to redraw each turn, dropping its
        // memory, so each `request_redraw` would allocate. Frames run here instead, and so do those
        // nobody sees, for which no system asks. The loop polls while frames run here and waits
        // while none do.
        use winit::event_loop::ControlFlow as Flow;
        let can = cfg!(target_os = "macos") && self.can_frame(event_loop);
        let unseen = self.can_run_unseen(event_loop);
        event_loop.set_control_flow(if can || unseen {
            Flow::Poll
        } else {
            Flow::Wait
        });
        if can {
            self.redraw(event_loop);
        } else if unseen {
            self.unseen(event_loop);
        }
    }

    /// Handles macOS's Quit, and a tool API request or stdin's end under `--supervised` while
    /// minimized.
    ///
    /// Frames handle the last two as they start. While the window is minimized, this handles them
    /// as they come ([`serve_minimized`](Handler::serve_minimized)).
    fn user_event(&mut self, event_loop: &ActiveEventLoop, (): ()) {
        #[cfg(target_os = "macos")]
        if mac_quit::take_asked() {
            self.close(event_loop);
            return;
        }
        if self.minimized {
            self.serve_minimized(event_loop);
        }
    }

    fn exiting(&mut self, _: &ActiveEventLoop) {
        self.still();
        // A frame keeps them as the run ends by a layer's word, and may not have come.
        self.cx.keep_settled(0.0, true);
        // The last frame ends here. The frame handed over last renders, and counts, before the
        // run's end is timed.
        self.take_pause();
        (self.cx.frame.perf).finish(self.clock.since_last(Instant::now()));
        let stopped = self.render.take().and_then(|render| {
            match panic::catch_unwind(AssertUnwindSafe(|| render.stop())) {
                Ok(stopped) => Some(stopped),
                Err(panic) => {
                    self.panic = Some(panic);
                    None
                }
            }
        });
        let stopping = Instant::now();
        let _zone = gg_core::zone!("shutdown");
        #[cfg(feature = "dev")]
        self.dev.dock.save();
        self.keep_placement();
        let plays = self.keep_launch();
        if let Some((renderer, last)) = stopped {
            match last.map(|last| last.presented) {
                Some(Ok(true)) => self.frames += 1,
                Some(Err(error)) => {
                    self.error.get_or_insert(error);
                }
                _ => {}
            }
            let world_bytes = self.cx.world().memory().total();
            self.app.stack.detach(&mut self.cx);
            // The recording's end, which detaching writes.
            if let Err(error) = self.app.stack.recorded() {
                self.error.get_or_insert(error);
            }
            if let Some(path) = &self.pipelines {
                pipeline_cache::save(path, &renderer);
            }
            let perf = mem::take(&mut self.cx.frame.perf);
            let mut ran = Ran::finish(
                Some(renderer),
                self.frames,
                &self.clock,
                &self.stepper,
                perf,
                stopping,
                world_bytes,
            );
            ran.plays = plays;
            self.ran = Some(ran);
        }
        // A clean end, for the record of mods in play: with no error, the last frame's and the
        // layers' among them.
        if self.error.is_none()
            && self.panic.is_none()
            && !self.app.stack.failed()
            && let Some(record) = &self.cx.script.mods.record
        {
            record.ended();
        }
        #[cfg(feature = "dev")]
        {
            self.dev.viewports = None;
        }
        self.gamepads = Gamepads::default();
        self.cx = Context::new(None);
        #[cfg(feature = "dev")]
        {
            self.dev.egui_winit = None;
        }
        self.visible = None;
        self.window = None;
        // Waits for its last write, because a Mac that shuts down ends the process from here.
        self.placements = None;
    }
}

/// The launcher's window: without the system's title bar, which its page draws, and never resized
/// or maximized. Windows 11 and macOS round its corners and shadow it, as their own windows.
///
/// - Windows rounds a window without a frame only when asked, from Windows 11. Its border takes
///   the page's frame's gold, dimmed.
/// - macOS rounds only a titled window, so the launcher's has a title bar, hidden: clear, under
///   the page, without its title or buttons.
fn launcher_attributes(attributes: WindowAttributes) -> WindowAttributes {
    let attributes = attributes
        .with_resizable(false)
        .with_enabled_buttons(WindowButtons::CLOSE | WindowButtons::MINIMIZE);
    #[cfg(target_os = "windows")]
    let attributes = {
        use winit::platform::windows::{Color, CornerPreference, WindowAttributesExtWindows as _};
        attributes
            .with_decorations(false)
            .with_undecorated_shadow(true)
            .with_corner_preference(CornerPreference::Round)
            .with_border_color(Some(Color::from_rgb(0x5c, 0x4a, 0x26)))
    };
    #[cfg(target_os = "macos")]
    let attributes = {
        use winit::platform::macos::WindowAttributesExtMacOS as _;
        attributes
            .with_titlebar_transparent(true)
            .with_fullsize_content_view(true)
            .with_title_hidden(true)
            .with_titlebar_buttons_hidden(true)
    };
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    let attributes = attributes.with_decorations(false);
    attributes
}

/// The cursor's grab: hidden while the layers want it, and held once it's on the view. What's
/// held changes only once a try settles it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Grab {
    /// Whether the layers wanted the cursor grabbed as `hold_cursor` last ran.
    wanted: bool,
    /// Whether the cursor is grabbed, and so hidden. A hold the OS refused for now shows it.
    hidden: bool,
    /// Whether the window holds the cursor: locked or confined, or hidden where the platform can
    /// do neither.
    held: bool,
    /// Whether the OS refused the hold wanted, for now, since a try last settled it.
    ///
    /// An X server refuses while another client holds the pointer, such as a window manager's
    /// switcher as the focus comes back. The cursor shows meanwhile, so it can't wander off unseen.
    refused: bool,
}

impl Grab {
    /// Whether to try to hold the cursor, if `wanted`, or let it go: what's held isn't that. A
    /// refusal ends once its hold isn't wanted.
    fn wants(&mut self, wanted: bool) -> bool {
        self.refused &= wanted;
        wanted != self.held
    }

    /// Notes a try at holding the cursor, if `wanted`, or letting it go, which the OS `refused`
    /// for now or settled. Returns whether it's the first refusal since a try settled it.
    fn tried(&mut self, wanted: bool, refused: bool) -> bool {
        if refused {
            return !mem::replace(&mut self.refused, true);
        }
        (self.held, self.refused) = (wanted, false);
        false
    }
}

/// Stops `render` for a windowed restart in place, returning its renderer and its view publisher.
///
/// The old renderer drops before egui's torn-off windows do, while the view publisher rides across
/// to the new render thread ([`start_restarted`]) so a tool's `view` stream stays connected.
#[cfg(feature = "dev")]
fn stop_for_restart<R: Render>(mut render: RenderThread<R>) -> (R, Option<Publish>) {
    let _ = render.take();
    let publish = render.frame_mut().dev.publish.take();
    let (renderer, _) = render.stop();
    (renderer, publish)
}

/// Starts a render thread on `renderer` for a windowed restart in place, restoring `publish`.
#[cfg(feature = "dev")]
fn start_restarted<R: Render>(renderer: R, publish: Option<Publish>) -> Result<RenderThread<R>> {
    let mut render = RenderThread::start(renderer)?;
    render.frame_mut().dev.publish = publish;
    Ok(render)
}

/// The window's icon from `png`, decoded to RGBA.
///
/// Fails with `engine.icon` if it doesn't decode.
fn window_icon(png: &[u8]) -> Result<Icon> {
    let failed = |why: String| {
        let message = format!("can't give the window its icon, which {why}; it opens without one");
        Error::new(codes::ENGINE_ICON, message)
    };
    let image = crate::image::decode_png(png).map_err(failed)?;
    let [width, height] = image.size;
    Icon::from_rgba(image.pixels, width, height).map_err(|error| failed(error.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn event_traces_omit_typed_and_pasted_codes() {
        for pressed in [true, false] {
            assert!(!traceable(&Event::Key {
                key: crate::Key::KeyW,
                pressed,
                repeat: false,
            }));
        }
        assert!(!traceable(&Event::Text("w")));
        assert!(!traceable(&Event::Paste("1234-5678-9ABC")));
        assert!(traceable(&Event::Focused(true)));
    }

    /// A PNG of RGBA, `width` by `height` pixels.
    fn png(width: u32, height: u32) -> Vec<u8> {
        let mut file = Vec::new();
        let mut encoder = png::Encoder::new(&mut file, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("a header");
        let pixels = [200, 120, 40, 255].repeat(width as usize * height as usize);
        writer.write_image_data(&pixels).expect("written");
        writer.finish().expect("finished");
        file
    }

    /// A hold the OS refuses is tried again each frame until it's held, and warned of once.
    #[test]
    fn a_refused_grab_is_tried_again_until_held() {
        let mut grab = Grab::default();
        assert!(grab.wants(true));
        assert!(grab.tried(true, true), "the first refusal is warned of");
        assert!(grab.wants(true), "the next frame tries again");
        assert!(!grab.tried(true, true), "once");
        assert!(!grab.tried(true, false));
        assert!(!grab.wants(true) && grab.held, "held");
        assert!(grab.wants(false));
        assert!(!grab.tried(false, false) && !grab.held);
        // A refusal of a grab no longer wanted is forgotten.
        assert!(grab.wants(true) && grab.tried(true, true));
        assert!(!grab.wants(false));
        assert!(
            grab.wants(true) && grab.tried(true, true),
            "warned of again"
        );
    }

    /// winit takes the icon's RGBA only if it's as long as its size says.
    #[test]
    fn an_icon_decodes_to_rgba_of_its_size_and_anything_else_is_refused() {
        assert!(window_icon(&png(256, 256)).is_ok());
        assert!(window_icon(&png(3, 5)).is_ok());
        for refused in [&b"not a png"[..], &png(4, 4)[..20]] {
            let code = window_icon(refused)
                .err()
                .map(|error| error.code().as_str());
            assert_eq!(code, Some("engine.icon"));
        }
    }

    /// A windowed restart stops and drops the old renderer before recreating egui viewports, while
    /// keeping the published `view` stream intact on the new render thread.
    #[cfg(feature = "dev")]
    #[test]
    fn a_windowed_restart_keeps_the_published_view_stream_across_renderer_recreation() {
        use crate::render_thread::{Extracted, Rendered};

        struct Fake(Arc<AtomicBool>);

        impl Drop for Fake {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }

        impl Render for Fake {
            fn render(&mut self, _: &mut Extracted) -> Rendered {
                Rendered {
                    presented: Ok(true),
                    render: Duration::ZERO,
                    wait: Duration::ZERO,
                    publish: Duration::ZERO,
                    drawn: gg_renderer::DrawCounts {
                        draws: 0,
                        instances: 0,
                        triangles: 0,
                    },
                    gpu: None,
                    stages: crate::perf::StageTimes::default(),
                    adapted: None,
                }
            }
        }

        let reader = gg_api::view::Reader::create(8, 4).expect("memory for the view");
        let writer = gg_api::view::Writer::open(reader.name()).expect("its writer");
        let old_dropped = Arc::new(AtomicBool::new(false));
        let mut render = RenderThread::start(Fake(Arc::clone(&old_dropped))).expect("started");
        render.frame_mut().dev.publish = Some(Publish {
            writer,
            skip: false,
            ticks: 0,
            started: std::time::SystemTime::now(),
            failed: None,
        });
        // Even with a frame in flight on the render thread, stopping brings it back and keeps
        // the publisher.
        render.hand(|_| {});
        let (old_renderer, publish) = stop_for_restart(render);
        drop(old_renderer);
        assert!(
            old_dropped.load(Ordering::SeqCst),
            "old renderer dropped before viewports teardown"
        );
        let new_dropped = Arc::new(AtomicBool::new(false));
        let restarted = start_restarted(Fake(new_dropped), publish).expect("restarted");
        let kept = restarted
            .frame()
            .dev
            .publish
            .as_ref()
            .expect("view publisher preserved");
        assert_eq!(kept.writer.asked(), Some([8, 4]));
    }
}
