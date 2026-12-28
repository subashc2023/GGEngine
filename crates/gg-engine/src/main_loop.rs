//! The main loop's frame, which windowed and headless runs share.
//!
//! A frame runs the ticks its time owes, at a fixed rate at any frame rate. It updates the layers
//! and has them draw their UI, then hands the frame to the render thread. This module also holds
//! headless runs, which render offscreen, and what a run reports as it has loaded and as it ends.

use std::mem;
use std::process::ExitCode;
use std::time::{Duration, Instant};

use gg_core::Result;
use gg_renderer::{
    Arenas, GpuChoice, MemoryBudget, Renderer, Settings, Tracing, Validation, Viewport, Vulkan,
};
use tracing::{debug, error, info, warn};

use crate::Tick;
use crate::alarm::Alarm;
use crate::api::{self, Api};
use crate::args::{Args, Net};
use crate::audio;
#[cfg(feature = "dev")]
use crate::chrome::Chrome;
use crate::codes;
#[cfg(feature = "dev")]
use crate::dock::{DevUi, Dock};
use crate::frame_rate;
use crate::frame_rate::Limiter;
use crate::front_end::{self, Opens};
use crate::interrupt;
use crate::layer::{Context, Share, Stack};
use crate::memory;
use crate::perf::{self, Perf, Summary};
use crate::pipeline_cache;
#[cfg(feature = "dev")]
use crate::render_thread::TextureChanges;
use crate::render_thread::{FrameUi, Render, RenderThread};
#[cfg(feature = "dev")]
use crate::restart::{self, Restart};
use crate::snapshot::Snapshot;
use crate::{App, BUILD, Event};

/// Renders offscreen at 1280 by 720 or `--size`, as fast as the GPU allows, one tick per frame, so
/// a set number of frames runs as many ticks on any machine.
///
/// `api` serves tools as each frame starts. While `api` has paused or stopped the simulation with
/// nothing asked of the frames, each frame waits up to a tick for a request. The run starts as
/// [`start`] says, its renderer on `vulkan`. It ends at `--frames`, Ctrl+C, or, under
/// `--supervised`, stdin's end. A server's client (`--connect`) and `--real-time` runs step in real
/// time, frames a tick apart.
///
/// Embedded (`--embedded`), the run also steps in real time, with no UI, playing sound and keeping
/// the pipeline cache. Its view fills its image at the size its client asks for. It runs one frame
/// ahead of the client ([`api::pace`]). No frame comes faster than a client's viewport caps
/// it ([`api::max_fps`]). Until one has it published, frames come a tick apart or more. A layer's
/// exit while a copy plays stops the copy ([`api::stop_at_exit`]).
pub(crate) fn run_headless(
    app: &mut App,
    args: &Args,
    vulkan: Vulkan,
    mut api: Option<Api>,
    snapshot: Option<Snapshot>,
) -> Result<Ran> {
    let embedded = args.embedded;
    // A client's ticks keep pace with its server's. `--real-time` paces a headless run the same
    // way, for an agent watching it play. A peer then waits for the other's inputs, and its ticks
    // are owed meanwhile.
    let real_time = embedded || args.real_time || matches!(args.net, Some(Net::Connect(_)));
    let [mut width, mut height] = args.size.unwrap_or([1280, 720]);
    // An embedded run keeps the pipeline cache's file, because a tool rebuilds and restarts the
    // run at each change it can neither patch in nor restart in place. Other runs keep none
    // (`pipeline_cache`).
    let pipelines = embedded
        .then(|| {
            pipeline_cache::path(app.name, std::env::consts::OS, |name| {
                std::env::var_os(name)
            })
        })
        .flatten();
    let cached = pipelines.as_deref().map(pipeline_cache::load);
    let settings = Settings {
        pipeline_cache: cached.as_deref(),
        pipeline_cache_file: pipelines.as_deref(),
        ..settings(app, args)
    };
    let opens = app.opens(args, snapshot.is_some());
    if opens != Opens::Asleep {
        audio::own::warm();
    }
    let renderer = Renderer::headless(vulkan, &settings, width, height)?;
    // The device holds what it loaded of the cache.
    drop(cached);
    let mut render = RenderThread::start(renderer)?;
    // An embedded run is the game a tool shows, as the editor plays it, sounds included.
    let mut cx = Context::of_run(None, app, embedded);
    cx.frame.pace.may_rest = !embedded && app.headless_step.is_none();
    cx.ui.front.opens = opens;
    if let Some(scale) = args.render_scale {
        cx.set_render_scale(scale);
    }
    api::debug(&api, &mut cx);
    crate::debug_overlays::start(&mut cx, args.overlays.as_deref());
    let mut clock = Clock::default();
    let mut stepper = headless_stepper(app, real_time);
    #[cfg(feature = "dev")]
    let mut egui = crate::egui_context();
    // Headless runs neither read nor save the layout, to stay reproducible, and have no window to
    // frame.
    #[cfg(feature = "dev")]
    let mut dock = Dock::new(
        None,
        Chrome::Os,
        app.view_panel,
        app.custom_title_bar,
        &app.docked,
    );
    #[cfg(feature = "dev")]
    let mut egui_runs = !embedded;
    // The frames handed over to render, and those rendered.
    let (mut handed, mut frames) = (0, 0);
    let mut limiter = Limiter::default();
    let alarm = Alarm::default();
    let started = start(
        &mut app.stack,
        &mut cx,
        &mut stepper,
        snapshot,
        args.stopped,
        args.paused,
        api.is_some(),
    );
    // Each frame waits for its ticks, so a headless run's frames draw what they ran.
    let rendered = started
        .and_then(|()| app.stack.tick_away(false))
        .and_then(|()| {
            while args.frames.is_none_or(|limit| handed < limit) {
                // A client's cap, as a window's frame rate limit; the frame before's wait to be due.
                if embedded {
                    cx.frame.perf.limited(limiter.wait(api::max_fps(&cx)));
                }
                // A frame its client takes waits for that instead, paused, stopped or playing
                // (`api::pace`).
                if !embedded || api::handing(&api).is_none() {
                    api::idle(&mut api, &stepper);
                }
                if api::serve(&mut api, &mut cx, &mut app.stack, &mut stepper) {
                    debug!("A tool asked the run to end");
                    break;
                }
                // The renderer, the context and egui's state go too, as `restart::Restart` says.
                #[cfg(feature = "dev")]
                if let Some(restart) = api::take_restart(&mut api) {
                    let _loading = api::loading();
                    let ticks = stepper.ticks;
                    let teardown = Instant::now();
                    Restart::tear_down(&mut app.stack, &mut cx);
                    egui = crate::egui_context();
                    egui_runs = !embedded;
                    let teardown_ms = millis(teardown);
                    let restored = restart.build(app, ticks, teardown_ms).and_then(|restored| {
                        let started = Instant::now();
                        render.renew(|old| {
                            // The old renderer's pipelines reach the new one through the file.
                            let cache = pipelines.as_deref().map(|path| {
                                pipeline_cache::save(path, &old);
                                pipeline_cache::load(path)
                            });
                            drop(old);
                            let settings = Settings {
                                pipeline_cache: cache.as_deref(),
                                pipeline_cache_file: pipelines.as_deref(),
                                ..self::settings(app, args)
                            };
                            Renderer::headless(load_vulkan(app, args), &settings, width, height)
                        })?;
                        cx = Context::of_run(None, app, embedded);
                        cx.frame.pace.may_rest = !embedded && app.headless_step.is_none();
                        cx.ui.front.opens = app.opens(args, true);
                        if let Some(scale) = args.render_scale {
                            cx.set_render_scale(scale);
                        }
                        api::debug(&api, &mut cx);
                        crate::debug_overlays::start(&mut cx, args.overlays.as_deref());
                        stepper = headless_stepper(app, real_time);
                        let serves = api.is_some();
                        restored.resume(app, &mut cx, &mut stepper, serves, started)
                    });
                    restart::answer(&mut api, restored, ticks, stepper.ticks);
                }
                if embedded
                    && cx.exiting()
                    && api::stop_at_exit(&mut api, &mut cx, &mut app.stack, &mut stepper)
                {
                    debug!("A layer asked the run to end while a copy played: the copy stopped");
                }
                if cx.exiting() {
                    debug!("A layer asked the run to end");
                    break;
                }
                if interrupt::interrupted() {
                    info!("Ending the run, as Ctrl+C asks");
                    break;
                }
                if interrupt::orphaned() {
                    info!("Ending the run, as stdin has ended with its supervisor");
                    break;
                }
                // One point is one pixel, as on a display without scaling.
                #[cfg(feature = "dev")]
                let input = egui_runs.then(|| egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(width as f32, height as f32),
                    )),
                    max_texture_side: Some(MAX_TEXTURE_SIDE),
                    time: Some(clock.elapsed().as_secs_f64()),
                    ..Default::default()
                });
                // So no frame's time counts a script's stop.
                if mem::take(&mut cx.frame.paused) {
                    clock.resume();
                }
                // The clock starts every frame, even with a step set: egui and the run's end read it.
                let since_last = clock.start_frame();
                let frame_started = Instant::now();
                let dt = app.headless_step.unwrap_or(since_last);
                // A step sets how far frames go, not how long they take.
                if app.headless_step.is_some() {
                    cx.frame.perf.measure_as(since_last);
                }
                #[cfg(feature = "dev")]
                let ui = input.map(|input| (&egui, &mut dock, input));
                #[cfg(not(feature = "dev"))]
                let ui = None;
                let pass = run_frame(&mut app.stack, &mut cx, dt, &mut stepper, ui);
                if cx.output.copied.take().is_some() {
                    warn!(
                        code = codes::UI_CLIPBOARD.as_str(),
                        "A layer copied text, but a headless or embedded run has no clipboard"
                    );
                }
                let (ui, tessellated, view) = match pass {
                    #[cfg(feature = "dev")]
                    Some((mut output, layers_draw)) => {
                        egui_runs = keeps_egui(&app.stack, layers_draw, Chrome::Os, &dock);
                        let (ui, tessellated) = tessellate(&egui, &mut output);
                        let view = Viewport::from_points(dock.view(), ui.pixels_per_point);
                        (ui, tessellated, view)
                    }
                    None => {
                        let view = Viewport {
                            origin: [0, 0],
                            size: [width, height],
                        };
                        (FrameUi::default(), Duration::ZERO, view)
                    }
                };
                if take_back(&mut render, &mut cx, tessellated)?.is_some() {
                    frames += 1;
                }
                api::frame_back(&mut api, &mut render, &cx, &stepper);
                let mut view = view;
                if embedded {
                    if let Some(asked) = api::asked(&render)
                        && asked != [width, height]
                    {
                        [width, height] = asked;
                        render.renderer().resize(width, height);
                    }
                    cx.set_client_scale(api::scale(&render));
                    view = Viewport {
                        origin: [0, 0],
                        size: [width, height],
                    };
                }
                let handing = api::handing(&api).filter(|_| embedded);
                hand_off(&mut render, &mut cx, view, ui);
                handed += 1;
                rest(&mut render, &mut cx);
                match handing {
                    // A wait for the frame to be due, as under the frame rate limit.
                    Some(frame) => cx.frame.perf.limited(api::pace(&api, frame)),
                    None if real_time => alarm.wait_until(frame_started + crate::Tick::DT),
                    None => {}
                }
                // Don't spin, unpaced, while a lockstep peer's inputs are on their way.
                if !real_time && !app.stack.net_ready(stepper.ticks) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                app.stack.recorded()?;
            }
            Ok(())
        });
    // The last frame ends here. The frame handed over last renders before the run's end is timed.
    cx.frame.perf.finish(clock.since_last(Instant::now()));
    let (renderer, last) = render.stop();
    let rendered = rendered.and_then(|()| {
        if let Some(last) = last {
            last.presented?;
            frames += 1;
        }
        Ok(())
    });
    let stopping = Instant::now();
    let _zone = gg_core::zone!("shutdown");
    let world_bytes = cx.world().memory().total();
    app.stack.detach(&mut cx);
    if let Some(path) = &pipelines {
        pipeline_cache::save(path, &renderer);
    }
    rendered?;
    app.stack.recorded()?;
    let perf = mem::take(&mut cx.frame.perf);
    Ok(Ran::finish(
        Some(renderer),
        frames,
        &clock,
        &stepper,
        perf,
        stopping,
        world_bytes,
    ))
}

/// A headless run's stepper.
///
/// It steps in real time for a client's, `--real-time` or an embedded run, or with frames spaced by
/// [`App::headless_step`]. Otherwise it steps a tick a frame.
fn headless_stepper(app: &App, real_time: bool) -> Stepper {
    match app.headless_step {
        Some(_) => Stepper::default(),
        None if real_time => Stepper::default(),
        None => Stepper::lockstep(),
    }
}

/// Milliseconds since `started`.
#[cfg(feature = "dev")]
fn millis(started: Instant) -> u64 {
    started.elapsed().as_millis() as u64
}

/// Runs a server (`--serve`) with no window, GPU or tool API, which looks at frames.
///
/// Frames come a tick apart. Each takes what clients sent ([`Stack::net_turn`]) and runs the ticks
/// owed in real time ([`Stepper::step`]). Frames go on until `--frames` frames, Ctrl+C, stdin's end
/// under `--supervised` or a layer's [`Context::exit`]. Layers load their assets and run ticks, but
/// not updates, because nothing takes their drawing. The run starts as [`start`] says.
pub(crate) fn run_server(app: &mut App, args: &Args, snapshot: Option<Snapshot>) -> Result<Ran> {
    let mut cx = Context::of_run(None, app, false);
    let mut clock = Clock::default();
    let mut stepper = Stepper::default();
    start(
        &mut app.stack,
        &mut cx,
        &mut stepper,
        snapshot,
        false,
        false,
        false,
    )?;
    let mut frames = 0;
    while args.frames.is_none_or(|limit| frames < limit) {
        if cx.exiting() {
            debug!("A layer asked the run to end");
            break;
        }
        if interrupt::interrupted() {
            info!("Ending the run, as Ctrl+C asks");
            break;
        }
        if interrupt::orphaned() {
            info!("Ending the run, as stdin has ended with its supervisor");
            break;
        }
        let dt = clock.start_frame();
        let start = Instant::now();
        gg_core::profile::frame_mark();
        cx.frame.perf.start_frame(dt);
        if let Some(ticks) = app.stack.net_turn(&mut cx, stepper.ticks) {
            stepper.jump_to(ticks);
        }
        let scale = f64::from(cx.world().time_scale());
        let stack = &mut app.stack;
        let tick = |tick: Tick| stack.tick(&mut cx, tick);
        stepper.step(dt.mul_f64(scale), tick, || start.elapsed().mul_f64(scale));
        // The level a tick asked for, which every client follows.
        front_end::go_at_once(&mut cx);
        if let Some(scene) = cx.ui.front.open.take() {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "which layer handled the event doesn't matter here"
            )]
            let _ = app.stack.event(&mut cx, &Event::OpenScene(&scene));
        }
        let ticked = start.elapsed();
        cx.frame.perf.ran(ticked, Duration::ZERO, Duration::ZERO);
        frames += 1;
        app.stack.net_wait(start + crate::Tick::DT);
    }
    cx.frame.perf.finish(clock.since_last(Instant::now()));
    let stopping = Instant::now();
    let _zone = gg_core::zone!("shutdown");
    let world_bytes = cx.world().memory().total();
    app.stack.detach(&mut cx);
    let perf = mem::take(&mut cx.frame.perf);
    Ok(Ran::finish(
        None,
        frames,
        &clock,
        &stepper,
        perf,
        stopping,
        world_bytes,
    ))
}

/// Starts the run in `cx`, windowed or not.
///
/// With a `snapshot`, the run starts from the snapshot's world at its ticks, not the world the
/// layers attach. It is stopped or playing as the snapshot's run was ([`Stack::restore`], given
/// whether a tool API `serves` the run). It is paused if the snapshot's run was (development builds
/// only). Without a snapshot, the run starts from the attached world, stopped if `stopped`
/// (`--stopped`) and paused if `paused` (`--paused`). A project's game the API serves, which can
/// stop, plays a copy of that world. That world is held aside as the world as edited
/// ([`Stack::play`]).
///
/// A development build first scans the assets under the app's root, before the layers load
/// (`Context::start_assets`). It has a thread watch them if the API serves the run. Then, unless
/// the run joins a lockstep session, it writes the missing ID files and moves those renames left
/// behind. For a joiner, only its host writes them. A joiner's textures go by its host's names,
/// and by path until the host's world comes. The snapshot's textures are found where the run's
/// database has their IDs, as after a rename (`Snapshot::follow`).
///
/// The project's fallback fonts load next, before the layers (`Context::add_fallback_fonts`).
///
/// Fails as `Stack::attach` and `Stack::restore` do.
pub(crate) fn start(
    stack: &mut Stack,
    cx: &mut Context,
    stepper: &mut Stepper,
    snapshot: Option<Snapshot>,
    stopped: bool,
    paused: bool,
    serves: bool,
) -> Result<()> {
    #[cfg(feature = "dev")]
    let mut snapshot = snapshot;
    #[cfg(feature = "dev")]
    {
        // The run hosts or plays alone, rather than joins.
        let own = stack.watches_files();
        cx.start_assets(serves, serves && own);
        if own && let Some(snapshot) = &mut snapshot {
            snapshot.follow(cx.catalog());
        }
        if !own {
            cx.name_as([]);
        }
        // Before the layers load, so music they play as they load waits for the run to play. A
        // snapshot's playing run follows the same way from its first frame.
        let snapshot = snapshot.as_ref();
        cx.follow_playback(
            stopped || snapshot.is_some_and(|snapshot| snapshot.stopped),
            snapshot.map_or(paused, |snapshot| snapshot.paused),
        );
    }
    cx.add_fallback_fonts();
    let (stopped, paused) = match snapshot {
        Some(snapshot) => {
            let (ticks, stopped) = stack.restore(cx, &snapshot, serves)?;
            stepper.start_at(ticks);
            #[cfg(feature = "dev")]
            let paused = snapshot.paused;
            #[cfg(not(feature = "dev"))]
            let paused = false;
            (stopped, paused)
        }
        None => {
            stack.attach(cx)?;
            // A project's game plays a copy of the world as it attached, so a scene save writes
            // what edits and scene files made of it, not what its ticks did.
            #[cfg(feature = "dev")]
            if serves && !stopped && cx.project.start.is_some() && stack.refuses_stop().is_none() {
                stack.play(cx, stepper.ticks);
                cx.dev.edited.as_mut().expect("a copy plays").attached = true;
            }
            (stopped, paused)
        }
    };
    #[cfg(feature = "dev")]
    if stopped {
        stepper.stop();
    }
    #[cfg(feature = "dev")]
    if paused {
        stepper.pause();
    }
    let _ = (stopped, paused);
    Ok(())
}

/// The most pixels a side of egui's textures may have: what every supported device takes. Every
/// window's pass gives the same limit, because egui remakes its font atlas when the limit changes.
#[cfg(feature = "dev")]
pub(crate) const MAX_TEXTURE_SIDE: usize = gg_renderer::MAX_TEXTURE_SIZE as usize;

/// What [`run_frame`] runs a pass of egui's with: egui, the dock and egui's input.
#[cfg(feature = "dev")]
pub(crate) type EguiPass<'a> = (&'a egui::Context, &'a mut Dock, egui::RawInput);

/// A pass's output, and whether any layer draws UI ([`Stack::dev_ui`]).
#[cfg(feature = "dev")]
pub(crate) type Passed = (egui::FullOutput, bool);

// Never built: a build without `dev` runs no pass.
#[cfg(not(feature = "dev"))]
pub(crate) type EguiPass<'a> = (std::convert::Infallible, std::marker::PhantomData<&'a ()>);

#[cfg(not(feature = "dev"))]
pub(crate) type Passed = std::convert::Infallible;

/// The first half of a main-loop turn. In order, for a frame `dt` after the last:
///
/// 1. Starts the frame, for Tracy and the frame's measure. Hands the layers the scene the front
///    end asked for ([`Event::OpenScene`]), the keys and pads still held as its menus gave the
///    input back, what a stick does in the mouse's place, where the pointer points in the world
///    ([`Event::Pointed`]), and the ways held on UIs that are due again ([`Event::UiRepeat`]).
/// 2. Takes what the session sent ([`Stack::net_turn`]).
/// 3. Runs the ticks the time owes, as `stepper` steps them. A peer runs a little fewer, and a
///    client a little more or fewer ([`Stack::paced`]). The world's time scale stretches the time
///    owed ([`World::set_time_scale`](crate::World::set_time_scale)). It runs only the ticks a
///    lockstep peer's inputs have come for. Each tick copies where the world's entities are as it
///    starts. A held world runs none ([`Context::hold_world`]), except those the tool API asks for:
///    the steps of a paused run, and the ticks a held `input` waits for.
/// 4. Updates the layers.
/// 5. Draws the world after them, between where the last tick found it and where it left it, as
///    far on as the frame is past the tick. A client's other players are drawn by
///    [`Stack::interpolate`].
/// 6. Given egui, the dock and egui's input in `ui`, adds the engine's settings (the frame rate
///    limits and an embedded game's render scale, [`frame_rate::settings`]) and has the layers
///    draw their UI in the dock.
///
/// Returns that pass's output and whether any layer draws UI. [`tessellate`] starts the second
/// half.
///
/// egui allocates here and in [`tessellate`], so frames running its pass allocate. An app that
/// draws no UI stops running it ([`keeps_egui`]). A build without `dev` runs none.
pub(crate) fn run_frame(
    stack: &mut Stack,
    cx: &mut Context,
    dt: Duration,
    stepper: &mut Stepper,
    ui: Option<EguiPass<'_>>,
) -> Option<Passed> {
    gg_core::profile::frame_mark();
    let _zone = gg_core::zone!();
    let start = Instant::now();
    let (ticked, alpha, ticks) = advance(stack, cx, dt, stepper, start);
    stack.interpolate(cx, dt);
    gg_core::plot!("alpha", f64::from(alpha));
    cx.draw_world(alpha, time_at(ticks, alpha), ticks);
    stack.serve_ticks(cx);
    let updated = Instant::now();
    #[cfg(feature = "dev")]
    if ui.is_none() {
        cx.dev.handed.no_pass();
    }
    let pass = ui.map(|ui| run_dev_ui(stack, cx, ui));
    (cx.frame.perf).ran(ticked - start, updated - ticked, updated.elapsed());
    pass
}

/// Runs a frame nobody sees, `dt` after the last: the ticks and updates of [`run_frame`]'s, and
/// nothing drawn.
///
/// What the layers draw is forgotten ([`Context::forget_frame`]), and the frame isn't measured.
pub(crate) fn run_unseen(stack: &mut Stack, cx: &mut Context, dt: Duration, stepper: &mut Stepper) {
    gg_core::profile::frame_mark();
    let _zone = gg_core::zone!();
    advance(stack, cx, dt, stepper, Instant::now());
    // A session's ticks never run away, but one that ends lets the frame's.
    stack.collect(cx, stepper);
    cx.forget_frame();
    (cx.frame.perf).rendered(Duration::ZERO, Duration::ZERO, None);
}

/// Runs steps 1 to 4 of [`run_frame`], for a frame that started at `start`.
///
/// Returns when the ticks ended, and how far on the world draws from which tick.
fn advance(
    stack: &mut Stack,
    cx: &mut Context,
    dt: Duration,
    stepper: &mut Stepper,
    start: Instant,
) -> (Instant, f32, u64) {
    cx.frame.perf.start_frame(dt);
    cx.frame.pace.starts(dt);
    let _zone = gg_core::zone!();
    cx.dev.start_frame();
    stack.take_asked(cx);
    // Before the ticks, so the layer's command is this frame's.
    if let Some(scene) = cx.ui.front.open.take() {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "which layer handled the event doesn't matter here"
        )]
        let _ = stack.event(cx, &Event::OpenScene(&scene));
    }
    for event in front_end::given_back(cx) {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "which layer handled the event doesn't matter here"
        )]
        let _ = stack.event(cx, &event);
    }
    stack.steer(cx, dt);
    stack.point(cx);
    stack.repeat_ui(cx, dt);
    if let Some(ticks) = stack.net_turn(cx, stepper.ticks) {
        stepper.jump_to(ticks);
    }
    cx.session.status = stack.session_status();
    #[cfg(feature = "dev")]
    {
        cx.dev.net = stack.net_stats();
    }
    // The world's time scale turns the frame's real time into the simulation's.
    let scale = f64::from(cx.world().time_scale());
    let mut owed = stack.paced(dt).mul_f64(scale);
    // As the requests served before the frame left it, before its ticks queue sounds.
    cx.follow_playback(stepper.stopped(), stepper.paused());
    cx.hold_sounds();
    // A lockstep run's frames draw whole ticks only, so its ticks copy nothing to draw between.
    let between = !stepper.lockstep;
    let held = cx.world_held();
    let catch_up = stack.client_needs_tick(stepper.ticks)
        && scale > 0.0
        && !held
        && !stepper.paused()
        && !stepper.stopped();
    if catch_up && stepper.owed.saturating_add(owed) < Tick::DT {
        owed = Tick::DT.saturating_sub(stepper.owed);
    }
    // Frames whose ticks run away from the main thread draw the world as the frame before would
    // have, from the world before them, while they run.
    let behind = stack.draws_behind(cx);
    let before = (stepper.alpha(), stepper.ticks);
    // Held, the world runs only the ticks the tool API waits for: a paused run's steps, which its
    // `step` waits for, and those before a held `input`'s barrier. Else it owes no more time, so
    // letting it go on doesn't catch up.
    let mut ran = 0;
    if !held || stepper.paused() || stepper.barrier.is_some() {
        ran = stepper.step_batch(owed, |first, most, share| {
            stack.run_ticks(cx, first, most, between, share, start, scale)
        });
    } else {
        stepper.hold();
        if between {
            stack.hold_looks(cx);
        }
    }
    #[cfg(feature = "dev")]
    {
        cx.dev.sim = stepper.sim();
    }
    // In a world edited while no tick runs, cells come and go around the viewport's viewpoint.
    if stepper.stopped() {
        cx.stream_stopped();
        cx.look_ahead(None);
    }
    // A script that stopped in a tick paused the frames while it waited.
    if cx.script.hosts.took_stop() {
        cx.frame.paused = true;
    }
    let ticked = Instant::now();
    cx.follow_viewport();
    stack.update(cx, dt);
    stack.serve_ticks(cx);
    let (alpha, ticks) = match behind {
        true => before,
        false if catch_up && ran == 1 => (1.0, stepper.ticks),
        false => (stepper.alpha(), stepper.ticks),
    };
    (ticked, alpha, ticks)
}

/// Has the layers draw their UI in a pass of egui's ([`run_frame`]).
#[cfg(feature = "dev")]
fn run_dev_ui(
    stack: &mut Stack,
    cx: &mut Context,
    (egui, dock, mut input): EguiPass<'_>,
) -> Passed {
    let _zone = gg_core::zone!("egui");
    cx.dev.handed.take(egui, &mut input);
    let mut layers_draw = false;
    // egui may run the pass again in a frame, if it asks.
    let output = egui.run_ui(input, |root| {
        dock.begin(root);
        let mut ui = DevUi::new(root, dock);
        // The engine's settings come before the layers'.
        frame_rate::settings(&mut ui, cx);
        layers_draw |= stack.dev_ui(cx, &mut ui);
        dock.end(root);
    });
    (output, layers_draw)
}

/// Never runs: a build without `dev` has no pass to run.
#[cfg(not(feature = "dev"))]
fn run_dev_ui(_: &mut Stack, _: &mut Context, (never, _): EguiPass<'_>) -> Passed {
    match never {}
}

/// Whether egui runs from the next frame on.
///
/// `layers_draw` says whether any of `stack`'s layers drew UI in the pass. egui would show nothing
/// if no layer draws UI, the OS frames the windows (`chrome`) and the game's view isn't in `dock`'s
/// panel. Then egui stops for the run, because whether a layer draws UI is its type's, which never
/// changes.
#[cfg(feature = "dev")]
pub(crate) fn keeps_egui(stack: &Stack, layers_draw: bool, chrome: Chrome, dock: &Dock) -> bool {
    let keeps = layers_draw || chrome != Chrome::Os || dock.is_dockspace();
    if !keeps {
        debug!(
            layers = ?stack.names(),
            "No layer draws UI, so frames run without egui from the next"
        );
    }
    keeps
}

/// Tessellates the main window's UI: the second half of a main-loop turn, while the frame before
/// renders.
///
/// Takes the UI and its texture changes from `output`. Returns the tessellated UI, without other
/// windows' yet, and the time taken.
#[cfg(feature = "dev")]
pub(crate) fn tessellate(
    egui: &egui::Context,
    output: &mut egui::FullOutput,
) -> (FrameUi, Duration) {
    let _zone = gg_core::zone!("tessellate UI");
    let start = Instant::now();
    let textures = TextureChanges(mem::take(&mut output.textures_delta));
    let primitives = egui.tessellate(mem::take(&mut output.shapes), output.pixels_per_point);
    let ui = FrameUi {
        primitives,
        textures,
        pixels_per_point: output.pixels_per_point,
        windows: Vec::new(),
    };
    (ui, start.elapsed())
}

/// Takes the renderer back from rendering the frame before.
///
/// The frame is measured with this frame's `tessellated` time. Gives `cx` the answers to picks
/// that came in meanwhile, replacing the last answers. Also gives `cx` what was left streaming to
/// the GPU ([`Context::loading`]), and logs `engine.loaded` once nothing is ([`loaded`]). Returns
/// whether that frame presented, or `None` if none was rendering.
pub(crate) fn take_back<R: Render>(
    render: &mut RenderThread<R>,
    cx: &mut Context,
    tessellated: Duration,
) -> Result<Option<bool>> {
    let start = Instant::now();
    let rendered = render.take();
    let waited = start.elapsed();
    (cx.frame.perf).rendered(tessellated, waited, rendered.as_ref());
    (cx.frame.pace).took_back(waited, rendered.as_ref());
    if let Some(rendered) = &rendered {
        cx.gpu.adapted = rendered.adapted;
    }
    let answers = if rendered.is_some() {
        cx.gpu.streamed = render.frame().streaming;
        let lamps = cx.gpu.lamps_wait.settle(render.frame());
        cx.gpu.light_settling = render.frame().bounce_light_settling || lamps;
        if let Some(started) = cx.take_loaded() {
            loaded(started, render.renderer().memory_budget());
        }
        &render.frame().picked[..]
    } else {
        &[]
    };
    cx.take_answers(answers);
    rendered.map(|rendered| rendered.presented).transpose()
}

/// Logs `engine.loaded` once a run.
///
/// It logs at the first frame back after the layers attach with nothing decoding or streaming. It
/// logs milliseconds since the engine `started`, the process's memory and peak as
/// [`memory::resident`] reads them, and the GPU's memory in use and budget (`gpu`). Counts the OS
/// or GPU doesn't give are left out.
fn loaded(started: Instant, gpu: Option<MemoryBudget>) {
    let memory = memory::resident();
    info!(
        code = codes::ENGINE_LOADED.as_str(),
        load_ms = perf::millis(started.elapsed()),
        memory_bytes = memory.now,
        memory_peak_bytes = memory.peak,
        gpu_memory_bytes = gpu.map(|gpu| gpu.usage),
        gpu_budget_bytes = gpu.map(|gpu| gpu.budget),
        "Loaded"
    );
}

/// Hands the frame to the render thread: the layers' drawing in the game's view (`view`, in the
/// main window's pixels), and `ui`.
pub(crate) fn hand_off<R: Render>(
    render: &mut RenderThread<R>,
    cx: &mut Context,
    view: Viewport,
    ui: FrameUi,
) {
    render.hand(|frame| {
        cx.extract(frame, view);
        frame.ui = ui;
        frame.rest = cx.frame.pace.hands();
    });
}

/// Rests before the next frame reads its input, where that shows newer input at the same rate
/// ([`Pace`](crate::pace::Pace)). Call it once the main thread is done with the frame, before the
/// OS gives the events that came meanwhile.
pub(crate) fn rest<R: Render>(render: &mut RenderThread<R>, cx: &mut Context) {
    if cx.frame.pace.ends() {
        let start = Instant::now();
        render.rest();
        cx.frame.perf.rested(start.elapsed());
    }
}

/// Measures frames: the time between them, and since the first.
#[derive(Default)]
pub(crate) struct Clock {
    first: Option<Instant>,
    last: Option<Instant>,
}

impl Clock {
    /// Starts a frame. Returns the time since the last, or zero for the first frame and the first
    /// after [`Clock::resume`].
    pub(crate) fn start_frame(&mut self) -> Duration {
        let now = Instant::now();
        let dt = self.last.map_or(Duration::ZERO, |last| now - last);
        self.first.get_or_insert(now);
        self.last = Some(now);
        dt
    }

    /// Has the next frame count from its own start. Call as a pause without frames, such as a
    /// minimized window, starts and ends. Otherwise the layers and frame times see one long frame.
    pub(crate) fn resume(&mut self) {
        self.last = None;
    }

    /// The time since the first frame started, which is egui's time. Zero before it.
    #[cfg(any(feature = "dev", test))]
    fn elapsed(&self) -> Duration {
        self.first.map_or(Duration::ZERO, |first| first.elapsed())
    }

    /// The time from the last frame's start to `at`. Zero before the first frame.
    pub(crate) fn since_last(&self, at: Instant) -> Duration {
        self.last
            .map_or(Duration::ZERO, |last| at.saturating_duration_since(last))
    }
}

/// The simulation's time in seconds as a frame draws the world `alpha` of the way through the
/// latest of `ticks` ticks. It is 0 before any tick. It goes by the world's ticks, so it stops with
/// the simulation and a replay's frames draw at their run's times.
fn time_at(ticks: u64, alpha: f32) -> f32 {
    let ticks = (ticks as f64 - 1.0 + f64::from(alpha)).max(0.0);
    (ticks * Tick::DT.as_secs_f64()) as f32
}

/// The most ticks a frame runs: 125 ms of the simulation. Past them, the simulation falls behind
/// real time instead of dragging the frame rate down.
const MOST_TICKS: u64 = 8;

/// Turns frames' time into as many ticks as it owes, so the simulation steps at its fixed rate at
/// any frame rate. Paused or stopped, it steps as the tool API asks.
#[derive(Default)]
pub(crate) struct Stepper {
    /// The time not yet simulated: less than a tick, between frames.
    owed: Duration,
    /// The frames in a row, to the latest, that took two ticks' time or more.
    slow: u32,
    /// Whether a frame's first tick takes all its motion, as slow frames' does.
    whole: bool,
    /// The world's ticks run, which number the next. They go back when the tool API's `stop`
    /// brings back the world as edited.
    pub(crate) ticks: u64,
    /// The ticks the run has run, in whichever world.
    ticked: u64,
    /// Whether the run started from a snapshot.
    #[cfg(feature = "dev")]
    restored: bool,
    /// The whole ticks the time owed held that no frame ran.
    dropped: u64,
    /// One tick every frame, whatever its time.
    lockstep: bool,
    /// Set while the tool API has paused the simulation: frames run only `steps` ticks and draw
    /// the world as the last tick left it.
    paused: bool,
    /// Set while the tool API has stopped the simulation: frames run no ticks and draw the world
    /// as edits leave it. Development builds only.
    stopped: bool,
    /// The ticks still to run while paused, at most [`MOST_TICKS`] a frame.
    steps: u64,
    /// The monotonic tick count ([`ran`](Self::ran)) no frame passes, so the tool API lets go of
    /// a held `input` after the exact number of ticks run, even across [`jump_to`](Self::jump_to).
    /// Ticks it holds back stay owed.
    barrier: Option<u64>,
    /// The ticks owed and their room before the barrier, while a batch of them runs away from the
    /// main thread ([`step_batch`](Self::step_batch)).
    away: Option<(u64, u64)>,
}

impl Stepper {
    /// A tick every frame, as headless runs step.
    fn lockstep() -> Self {
        Self {
            lockstep: true,
            ..Self::default()
        }
    }

    /// Numbers the ticks on from the starting snapshot's `ticks`.
    pub(crate) fn start_at(&mut self, ticks: u64) {
        self.ticks = ticks;
        #[cfg(feature = "dev")]
        {
            self.restored = true;
        }
    }

    /// Numbers the ticks on from `ticks`, those of a world that replaced the world mid-run.
    ///
    /// That happens when a joiner's world gives way to its host's, or the world as edited returns
    /// at `stop`. Owes no time.
    pub(crate) fn jump_to(&mut self, ticks: u64) {
        self.ticks = ticks;
        self.owed = Duration::ZERO;
    }

    /// The ticks the run has run, in whichever world.
    pub(crate) fn ran(&self) -> u64 {
        self.ticked
    }

    /// The fractional time not yet simulated, for tests mirroring [`run_frame`]'s catch-up logic.
    #[cfg(test)]
    pub(crate) fn owed(&self) -> Duration {
        self.owed
    }

    /// The whole ticks owed that no frame ran, because the frames' ticks took longer than they
    /// simulated ([`step`](Self::step)).
    #[cfg(test)]
    pub(crate) fn dropped(&self) -> u64 {
        self.dropped
    }

    /// Whether the run started from the layers' attached world and hasn't ticked, so what they
    /// queued as they attached applies at its first tick. A snapshot's run attached nothing.
    #[cfg(feature = "dev")]
    pub(crate) fn fresh(&self) -> bool {
        !self.restored && self.ticked == 0
    }

    /// Runs through `tick` the ticks a frame `dt` after the last owes, numbered on from the last.
    /// Returns how many ran.
    ///
    /// - Normally, one per whole tick owed, at most [`MOST_TICKS`]. None more run once `took` (the
    ///   frame's ticks' time so far) exceeds the time they've simulated. So a slow simulation slows
    ///   down instead of catching up every frame. Whole ticks not run are dropped, and the fraction
    ///   carries to the next frame.
    /// - In lockstep, exactly one.
    /// - Paused, the steps asked for at any frame time, as many as their time allows. The rest
    ///   wait for the next frame.
    /// - If `tick` returns `false` (waiting for a lockstep peer's inputs), the frame's ticks stop
    ///   and those owed stay owed, up to [`MOST_TICKS`].
    /// - Stopped, none, owing and dropping none.
    /// - None numbered from the barrier [`stop_before`](Self::stop_before) sets on. Ticks the
    ///   barrier holds back stay owed.
    pub(crate) fn step(
        &mut self,
        dt: Duration,
        mut tick: impl FnMut(Tick) -> bool,
        took: impl Fn() -> Duration,
    ) -> u64 {
        self.step_batch(dt, |first, most, _| {
            let mut ran = 0;
            while ran < most {
                if !tick(Tick {
                    number: first + ran,
                }) {
                    return Some((ran, true));
                }
                ran += 1;
                // Slower than real time: the ticks left would only fall further behind.
                if took() > Tick::DT * ran as u32 {
                    break;
                }
            }
            Some((ran, false))
        })
    }

    /// Like [`step`](Self::step), with `batch` running the ticks.
    ///
    /// `batch` gets the first tick's number, the most ticks to run, and how they share the motion
    /// the layers look by. That's `None` where ticks don't go by the frame's time, so the first
    /// takes all of it. It returns how many ran, and whether the tick after them waits. Or it
    /// returns `None` for ticks still running away from the main thread:
    /// [`ran_away`](Self::ran_away) counts them once they're back, and this returns 0 meanwhile.
    pub(crate) fn step_batch(
        &mut self,
        dt: Duration,
        batch: impl FnOnce(u64, u64, Option<Share>) -> Option<(u64, bool)>,
    ) -> u64 {
        debug_assert!(self.away.is_none(), "one batch is away at a time");
        if self.stopped {
            return 0;
        }
        let due = if self.paused {
            self.steps
        } else if self.lockstep {
            1
        } else {
            self.owed += dt;
            let step = Tick::DT.as_nanos();
            let owed = self.owed.as_nanos();
            self.owed = Duration::from_nanos((owed % step) as u64);
            (owed / step) as u64
        };
        let room = (self.barrier).map_or(u64::MAX, |until| until.saturating_sub(self.ticked));
        // Slow frames each run two ticks or more, and draw evenly however those share motion. So
        // the first takes it all, and no motion is a tick later than it need be.
        //
        // Each change between the two draws a step uneven by up to a tick's motion. So it takes
        // four slow frames in a row, and lasts until one well under two ticks' time. A frame just
        // under it that runs one tick draws nearly all of that tick, so it's nearly even still.
        self.slow = match dt >= Tick::DT * 2 {
            true => self.slow.saturating_add(1),
            false => 0,
        };
        self.whole = self.slow >= 4 || (self.whole && dt >= Tick::DT * 7 / 4);
        // Up to a barrier too, the first tick takes all that the tool API's `input` gave.
        let whole = self.whole || self.barrier.is_some();
        let ticks = |time: Duration| time.as_secs_f64() / Tick::DT.as_secs_f64();
        let share = (!self.paused && !self.lockstep).then(|| Share {
            frame: if whole { 0.0 } else { ticks(dt) },
            after: ticks(self.owed),
        });
        match batch(self.ticks, due.min(MOST_TICKS).min(room), share) {
            Some((ran, waiting)) => self.count(due, room, ran, waiting),
            None => {
                self.away = Some((due, room));
                0
            }
        }
    }

    /// Counts the ticks of the batch that ran away from the main thread ([`step_batch`]): `ran` of
    /// them, and whether the tick after them waits. Returns `ran`.
    ///
    /// [`step_batch`]: Self::step_batch
    pub(crate) fn ran_away(&mut self, ran: u64, waiting: bool) -> u64 {
        let (due, room) = self.away.take().expect("a batch is away");
        self.count(due, room, ran, waiting)
    }

    /// Counts `ran` ticks of the `due` a frame owed, `room` of them before the barrier, and
    /// whether the tick after them waits. Returns `ran`.
    fn count(&mut self, due: u64, room: u64, ran: u64, waiting: bool) -> u64 {
        self.ticks += ran;
        self.ticked += ran;
        let held = ran == room && ran < due;
        if self.paused {
            self.steps -= ran;
        } else if (waiting || held) && !self.lockstep {
            let owed = self.owed + Tick::DT * (due - ran) as u32;
            self.owed = owed.min(Tick::DT * MOST_TICKS as u32);
        } else if !waiting && !held {
            self.dropped += due - ran;
        }
        ran
    }

    /// How far the frame is past its last tick, from 0 to less than 1 of a tick.
    ///
    /// The world draws that far on from where the tick found it to where it left it. It is 1 in
    /// lockstep, and while paused or stopped, so a frame draws the world as its tick left it or the
    /// tool API reads it.
    fn alpha(&self) -> f32 {
        if self.lockstep || self.paused || self.stopped {
            return 1.0;
        }
        // Past a tick while waiting for a lockstep peer: draws the last tick as it left it.
        (self.owed.as_nanos() as f64 / Tick::DT.as_nanos() as f64).min(1.0) as f32
    }

    /// Owes no time that would tick, as a held world's frames do. The part of a tick that the last
    /// frame drew stays owed: without it, what moves would step back to where that tick began.
    fn hold(&mut self) {
        self.owed = self.owed.min(Tick::DT - Duration::from_nanos(1));
    }

    /// Pauses the simulation (the tool API's `pause`): frames run only the ticks
    /// [`step_by`](Self::step_by) asks for, and their time isn't owed.
    #[cfg(feature = "dev")]
    pub(crate) fn pause(&mut self) {
        self.paused = true;
        self.owed = Duration::ZERO;
    }

    /// Runs in real time again (the tool API's `resume`), dropping unrun steps. The first frame
    /// after owes only its own time, so the simulation doesn't catch up with the pause.
    #[cfg(feature = "dev")]
    pub(crate) fn resume(&mut self) {
        self.paused = false;
        self.steps = 0;
        self.owed = Duration::ZERO;
    }

    /// Pauses and has the next frames run `ticks` more (the tool API's `step`).
    #[cfg(feature = "dev")]
    pub(crate) fn step_by(&mut self, ticks: u64) {
        self.pause();
        self.steps += ticks;
    }

    /// Whether the simulation is paused: never in a build without `dev`.
    pub(crate) fn paused(&self) -> bool {
        self.paused
    }

    #[cfg(feature = "dev")]
    pub(crate) fn steps(&self) -> u64 {
        self.steps
    }

    /// A sampled step owns the whole queue. An early stop discards the rest of its allowance.
    #[cfg(feature = "dev")]
    pub(crate) fn finish_steps(&mut self) {
        self.steps = 0;
    }

    /// Has frames run no tick once [`ran`](Self::ran) reaches `until`, until it's changed. `None`
    /// lifts it.
    #[cfg(feature = "dev")]
    pub(crate) fn stop_before(&mut self, until: Option<u64>) {
        self.barrier = until;
    }

    /// Stops the simulation (the tool API's `stop`): frames run no ticks, whatever their time, and
    /// unrun steps are dropped, until [`play`](Self::play). A pause lasts across it.
    #[cfg(feature = "dev")]
    pub(crate) fn stop(&mut self) {
        self.stopped = true;
        self.owed = Duration::ZERO;
        self.steps = 0;
    }

    /// Runs the simulation again after [`stop`](Self::stop) (the tool API's `play`): in real time,
    /// or paused if it was. The first frame owes only its own time.
    #[cfg(feature = "dev")]
    pub(crate) fn play(&mut self) {
        self.stopped = false;
        self.owed = Duration::ZERO;
    }

    /// Whether the simulation is stopped: never in a build without `dev`.
    pub(crate) fn stopped(&self) -> bool {
        self.stopped
    }

    /// The tick and state the Simulation overlay shows.
    #[cfg(feature = "dev")]
    fn sim(&self) -> crate::layer::Sim {
        use crate::layer::SimState;
        let state = match (self.stopped, self.paused) {
            (true, _) => SimState::Stopped,
            (false, true) => SimState::Paused,
            (false, false) => SimState::Running,
        };
        crate::layer::Sim {
            tick: self.ticks,
            state,
        }
    }
}

/// Starts loading Vulkan for `app`'s renderer, which has a window unless `args` say otherwise.
pub(crate) fn load_vulkan(app: &App, args: &Args) -> Vulkan {
    Vulkan::load(app.name, args.validation, !args.headless && !args.embedded)
}

pub(crate) fn settings<'a>(app: &'a App, args: &'a Args) -> Settings<'a> {
    Settings {
        gpu: args
            .gpu
            .as_deref()
            .map_or(GpuChoice::Best, GpuChoice::Named),
        // Before the limit kept is read. If that's another, the first frame makes the swapchain
        // again.
        vsync: args.vsync
            || !args.headless
                && args.max_fps.is_none()
                && frame_rate::matches_monitor(app.embeds_game),
        uploads: None,
        mesh_shaders: None,
        // Only development views trace: `Tracing::Off` says what tracing costs a renderer
        // before any view asks for it.
        tracing: if cfg!(feature = "dev") {
            Tracing::Best
        } else {
            Tracing::Off
        },
        // Development builds keep tracing ready so scenes can toggle bounce light live; shipping
        // builds only pay the ray-query and BVH cost when the app opts in.
        bounce_light: app.bounce_light || cfg!(feature = "dev"),
        micromaps: None,
        visibility_buffer: true,
        gathers_light: std::env::var_os("GG_GATHER").is_some_and(|v| v == "1"),
        half_size_occlusion: None,
        reflection_rays: None,
        upload_budget: gg_renderer::DEFAULT_UPLOAD_BUDGET,
        // Shaders compile lazily per variant on first use, so startup builds only Tier 0.
        shaders: &[],
        stand_in_after: Some(gg_renderer::DEFAULT_STAND_IN_AFTER),
        pipeline_cache: None,
        pipeline_cache_file: None,
        capture: args.capture,
        watched: cfg!(feature = "dev"),
        // 10 to 12 s in a window with focus. A player can't leave a frozen window by its menus. A
        // development build's tools still reach the run, to undo the edit that filled the GPU.
        most_skipped: (!cfg!(feature = "dev")).then_some(600),
    }
}

/// What a run did, reported when it ends.
pub(crate) struct Ran {
    frames: u64,
    /// The ticks run, in whichever world. Counted past a snapshot's, if restored from one.
    ticks: u64,
    /// The whole ticks the frames' time held that they didn't run: how far the simulation fell
    /// behind.
    ticks_dropped: u64,
    /// How the run was validated, its GPU, and the GPU's memory in use as it ended, before the
    /// renderer let go. None for a server, which renders nothing.
    validation: Option<Validation>,
    gpu: Option<String>,
    gpu_memory: Option<u64>,
    /// Whether its windows presented at the display's refresh rate as it ended. The title bar's
    /// settings switch it.
    vsync: bool,
    /// What the frames' arenas held as the run ended, and the most a frame took.
    arenas: Arenas,
    /// The GPU memory the frames' own images, the view's among them, held as the run ended.
    transient_bytes: u64,
    /// The most memory the process held, as [`memory::resident`] reads it, if the OS says.
    memory_peak: Option<u64>,
    /// What the world held as the last frame left it ([`World::memory`](crate::World::memory)).
    world_bytes: usize,
    /// When its first frame started, if one did.
    first_frame_at: Option<Instant>,
    shutdown: Duration,
    perf: Summary,
    /// Whether the run was the game's launcher, and its player chose Play.
    pub(crate) plays: bool,
}

impl Ran {
    /// Shuts the renderer down, if any (a server has none), after reading the GPU's memory in use
    /// and the frames' arenas.
    ///
    /// So validation's reports on the way count too, such as objects left undestroyed. `stopping`
    /// is when the run began to end, after its last frame rendered. `perf` is what it measured of
    /// its frames, the last one finished. `world_bytes` is what the world held before the layers
    /// detached.
    pub(crate) fn finish(
        renderer: Option<Renderer>,
        frames: u64,
        clock: &Clock,
        stepper: &Stepper,
        perf: Perf,
        stopping: Instant,
        world_bytes: usize,
    ) -> Self {
        let validation = renderer.as_ref().map(Renderer::validation);
        let gpu = renderer
            .as_ref()
            .map(|renderer| renderer.gpu_name().to_owned());
        let gpu_memory = renderer
            .as_ref()
            .map(|renderer| renderer.memory_budget().usage);
        let vsync = renderer.as_ref().is_some_and(Renderer::vsync);
        let arenas = renderer.as_ref().map(Renderer::arenas).unwrap_or_default();
        let transient_bytes = (renderer.as_ref())
            .map(Renderer::transient_bytes)
            .unwrap_or_default();
        drop(renderer);
        Self {
            frames,
            ticks: stepper.ran(),
            ticks_dropped: stepper.dropped,
            validation,
            gpu,
            gpu_memory,
            vsync,
            arenas,
            transient_bytes,
            memory_peak: memory::resident().peak,
            world_bytes,
            first_frame_at: clock.first,
            shutdown: stopping.elapsed(),
            perf: perf.summary(),
            plays: false,
        }
    }

    /// Logs `engine.perf` (times in milliseconds), then how the run ended.
    ///
    /// `engine.perf` comes first, so a run that fails validation has it too. So does a run that
    /// `failed` through [`Context::fail`], which logged why. `started` is when the engine started.
    pub(crate) fn report(self, started: Instant, args: &Args, failed: bool) -> ExitCode {
        let perf = &self.perf;
        info!(
            code = gg_core::codes::ENGINE_PERF.as_str(),
            frames = self.frames,
            ticks = self.ticks,
            ticks_dropped = self.ticks_dropped,
            measured = perf.measured,
            percentile_frames = perf.percentile_frames,
            startup_ms = self
                .first_frame_at
                .map(|first| perf::millis(first.saturating_duration_since(started))),
            first_frame_ms = perf.first_frame,
            shutdown_ms = perf::millis(self.shutdown),
            frame_ms_p50 = perf.frame.p50,
            frame_ms_p95 = perf.frame.p95,
            frame_ms_p99 = perf.frame.p99,
            frame_ms_mean = perf.frame.mean,
            frame_ms_max = perf.frame.max,
            ticks_ms_mean = perf.ticks.mean,
            ticks_ms_p95 = perf.ticks.p95,
            update_ms_mean = perf.update.mean,
            update_ms_p95 = perf.update.p95,
            ui_ms_mean = perf.ui.mean,
            ui_ms_p95 = perf.ui.p95,
            handoff_ms_mean = perf.handoff.mean,
            handoff_ms_p95 = perf.handoff.p95,
            limit_ms_mean = perf.limit.mean,
            limit_ms_p95 = perf.limit.p95,
            render_ms_mean = perf.render.mean,
            render_ms_p95 = perf.render.p95,
            wait_ms_mean = perf.wait.mean,
            wait_ms_p95 = perf.wait.p95,
            publish_ms_mean = perf.publish.mean,
            publish_ms_p95 = perf.publish.p95,
            gpu_ms_mean = perf.gpu.mean,
            gpu_ms_p95 = perf.gpu.p95,
            gpu_stages_ms_mean = perf.gpu_stages,
            draws_max = perf.draws_max,
            instances_max = perf.instances_max,
            triangles_max = perf.triangles_max,
            memory_peak_bytes = self.memory_peak,
            world_bytes = self.world_bytes,
            gpu_memory_bytes = self.gpu_memory,
            arena_bytes = self.arenas.held,
            arena_peak_bytes = self.arenas.peak,
            transient_bytes = self.transient_bytes,
            gpu = self.gpu.as_deref(),
            build = BUILD,
            headless = args.headless,
            embedded = args.embedded,
            vsync = self.vsync,
            validated = self.validated(),
            "Frame times"
        );
        // A frame past `--frames` is refused, but an early window close ends a run before it.
        if let Some(frame) = args.capture
            && self.frames < frame.get()
        {
            warn!(
                code = codes::ENGINE_NOT_CAPTURED.as_str(),
                frame = frame.get(),
                frames = self.frames,
                "Frame {frame} wasn't captured: the run ended after {} frames",
                self.frames
            );
        }
        let messages = self.validation.as_ref().map_or(0, Validation::messages);
        if messages > 0 {
            error!(
                code = codes::ENGINE_VALIDATION.as_str(),
                messages,
                "Vulkan validation reported {messages} problem(s); the warnings and errors above say what"
            );
            return ExitCode::FAILURE;
        }
        if failed {
            return ExitCode::FAILURE;
        }
        info!(
            frames = self.frames,
            validated = self.validated(),
            "Exited cleanly"
        );
        ExitCode::SUCCESS
    }

    /// Whether the run ran under Vulkan's validation layer. A server's didn't.
    fn validated(&self) -> bool {
        self.validation.as_ref().is_some_and(Validation::enabled)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::f32::consts::FRAC_PI_2;
    use std::iter;
    use std::rc::Rc;

    use gg_core::math::{DVec3, Mat4, Quat, Vec2, Vec3, Vec4};
    use gg_renderer::Draws;

    use super::*;
    #[cfg(feature = "dev")]
    use crate::Inspector;
    use crate::testing::{Shared, applying};
    use crate::{
        Align, Camera, Entity, Layer, Look, LookTurns, Projection, Queue, Sprite, Ticks, Transform,
        Viewpoint, World, render_thread, turn_looks,
    };

    /// Notes its ticks, its updates and the scenes it's asked for.
    #[derive(Default)]
    struct Counts(Shared<(u64, u64, Vec<String>)>);

    impl Layer for Counts {
        fn ticks(&mut self) -> Option<Ticks> {
            let counts = self.0.clone();
            Some(Ticks::each(move |_, _| counts.borrow_mut().0 += 1))
        }

        fn update(&mut self, _: &mut Context, _: Duration) {
            self.0.borrow_mut().1 += 1;
        }

        fn event(&mut self, _: &mut Context, event: &Event<'_>) -> std::ops::ControlFlow<()> {
            if let Event::OpenScene(path) = event {
                self.0.borrow_mut().2.push((*path).to_owned());
            }
            std::ops::ControlFlow::Continue(())
        }
    }

    /// A held world runs no tick while its frames go on, whether they step in real time or a tick
    /// a frame. Let go, it owes only the next frame's time.
    #[test]
    fn a_held_world_runs_no_tick_and_doesnt_catch_up() {
        for mut stepper in [Stepper::default(), Stepper::lockstep()] {
            let counts = Counts::default();
            let seen = counts.0.clone();
            let mut stack = Stack::default();
            stack.push_layer(counts);
            let mut cx = Context::seeded(1);
            stack.attach(&mut cx).expect("attached");
            let mut frames = |cx: &mut Context, count: u32| {
                for _ in 0..count {
                    assert!(run_frame(&mut stack, cx, Tick::DT, &mut stepper, None).is_none());
                }
            };
            frames(&mut cx, 3);
            let counted = |seen: &Shared<(u64, u64, Vec<String>)>| {
                let seen = seen.borrow();
                (seen.0, seen.1)
            };
            assert_eq!(counted(&seen), (3, 3));
            cx.hold_world(true);
            assert!(cx.world_held());
            frames(&mut cx, 10);
            assert_eq!(counted(&seen), (3, 13));
            cx.hold_world(false);
            frames(&mut cx, 1);
            assert_eq!(seen.borrow().0, 4);
        }
    }

    /// A held world runs the steps the tool API asks for, which its `step` waits for, and only
    /// those.
    #[cfg(feature = "dev")]
    #[test]
    fn a_held_world_runs_the_steps_the_tool_api_asks_for() {
        let counts = Counts::default();
        let seen = counts.0.clone();
        let mut stack = Stack::default();
        stack.push_layer(counts);
        let (mut cx, mut stepper) = (Context::seeded(1), Stepper::default());
        stack.attach(&mut cx).expect("attached");
        let mut frames = |cx: &mut Context, stepper: &mut Stepper| {
            for _ in 0..3 {
                assert!(run_frame(&mut stack, cx, Tick::DT, stepper, None).is_none());
            }
        };
        cx.hold_world(true);
        // As the tool API's `step` asks: it answers once the run's ticks reach `until`.
        stepper.step_by(3);
        let until = stepper.ticks + stepper.steps();
        frames(&mut cx, &mut stepper);
        assert_eq!((stepper.ticks, seen.borrow().0), (until, 3), "stepped");
        frames(&mut cx, &mut stepper);
        assert_eq!(seen.borrow().0, 3, "paused, and no more asked for");
        stepper.resume();
        frames(&mut cx, &mut stepper);
        assert_eq!(seen.borrow().0, 3, "held");
    }

    /// A held world runs the ticks a held `input` of the tool API waits for, though the run isn't
    /// paused, and only those. Once the input lets go, the world owes none of the time held back.
    #[cfg(feature = "dev")]
    #[test]
    fn a_held_world_runs_the_ticks_a_held_input_waits_for() {
        let counts = Counts::default();
        let seen = counts.0.clone();
        let mut stack = Stack::default();
        stack.push_layer(counts);
        let (mut cx, mut stepper) = (Context::seeded(1), Stepper::default());
        stack.attach(&mut cx).expect("attached");
        // Each frame owes two ticks.
        let mut frames = |cx: &mut Context, stepper: &mut Stepper, count: u32| {
            for _ in 0..count {
                assert!(run_frame(&mut stack, cx, Tick::DT * 2, stepper, None).is_none());
            }
        };
        cx.hold_world(true);
        // As the tool API holds an `input` 3 ticks: it answers once the run's ticks reach `until`.
        let until = stepper.ran() + 3;
        stepper.stop_before(Some(until));
        frames(&mut cx, &mut stepper, 3);
        assert_eq!(
            (stepper.ticks, seen.borrow().0),
            (until, 3),
            "held to the barrier"
        );
        // The API lets go of the input as the next frame starts, and lifts the barrier.
        stepper.stop_before(None);
        frames(&mut cx, &mut stepper, 3);
        assert_eq!(seen.borrow().0, 3, "held");
        cx.hold_world(false);
        frames(&mut cx, &mut stepper, 1);
        assert_eq!(seen.borrow().0, 5, "only the frame's two ticks");
    }

    /// Moves a sprite, a camera and an emitter of particles a step a tick.
    struct Moving;

    impl Layer for Moving {
        fn attach(&mut self, cx: &mut Context) {
            let world = cx.world_mut();
            world.spawn((Transform::IDENTITY, red()));
            let camera = Camera {
                projection: Viewpoint::default().projection,
                primary: true,
            };
            world.spawn((Transform::IDENTITY, camera));
            let emitter = crate::ParticleEmitter {
                rate: 200.0,
                ..crate::ParticleEmitter::default()
            };
            world.spawn((Transform::IDENTITY, emitter));
        }

        fn ticks(&mut self) -> Option<Ticks> {
            Some(Ticks::each(|world, _| {
                for transform in world.query_mut::<&mut Transform>() {
                    transform.translation.x += 1.0;
                }
            }))
        }
    }

    /// A held world draws the same each frame, as the last before it was held did, with no particles
    /// born after the first. The renderer keeps a blurred view only then.
    #[test]
    fn a_held_world_draws_the_same_each_frame() {
        let mut stack = Stack::default();
        stack.push_layer(Moving);
        let (mut cx, mut stepper) = (Context::seeded(1), Stepper::default());
        start(&mut stack, &mut cx, &mut stepper, None, false, false, false).expect("a run");
        let view = Viewport {
            origin: [0, 0],
            size: [64, 32],
        };
        let mut frame = |cx: &mut Context| {
            let dt = Tick::DT * 3 / 5;
            assert!(run_frame(&mut stack, cx, dt, &mut stepper, None).is_none());
            let mut frame = render_thread::Extracted::default();
            cx.extract(&mut frame, view);
            frame
        };
        // The last is two fifths past its tick.
        let playing: Vec<_> = (0..9).map(|_| frame(&mut cx)).collect();
        let [.., before, last] = &playing[..] else {
            unreachable!("nine frames");
        };
        assert!(before.draws != last.draws && before.time != last.time);
        cx.hold_world(true);
        let paused = frame(&mut cx);
        assert_eq!(
            (paused.time, paused.viewpoint),
            (last.time, last.viewpoint),
            "stepped back"
        );
        let held = [frame(&mut cx), frame(&mut cx)];
        for held in &held {
            let [particles] = held.draws.particles() else {
                panic!("an emitter draws");
            };
            assert_eq!(particles.births.count, 0, "born, though no time passes");
            assert!(!held.cut);
        }
        let [first, second] = &held;
        assert_eq!(first.draws, second.draws);
        assert_eq!(first.viewpoint, second.viewpoint);
        assert_eq!((first.time, first.origin), (second.time, second.origin));
    }

    /// The scene the front end asks for reaches the layers once, before the frame's ticks.
    #[test]
    fn a_scene_asked_for_reaches_the_layers_once() {
        let counts = Counts::default();
        let seen = counts.0.clone();
        let mut stack = Stack::default();
        stack.push_layer(counts);
        let (mut cx, mut stepper) = (Context::seeded(1), Stepper::default());
        cx.ui.front.open = Some("scenes/a.ron".to_owned());
        for _ in 0..3 {
            assert!(run_frame(&mut stack, &mut cx, Tick::DT, &mut stepper, None).is_none());
        }
        assert_eq!(seen.borrow().2, ["scenes/a.ron"]);
    }

    /// Spawns a red sprite as it attaches, draws one each update, and another on the canvas, 100
    /// units across, 50 left of and below the view's top right.
    struct Drawer;

    fn top_right() -> Mat4 {
        Mat4::from_translation(Vec3::new(-50.0, -50.0, 0.0)) * Mat4::from_scale(Vec3::splat(100.0))
    }

    pub(crate) fn red() -> Sprite {
        Sprite {
            color: Vec4::new(1.0, 0.0, 0.0, 1.0),
            ..Sprite::default()
        }
    }

    impl Layer for Drawer {
        fn attach(&mut self, cx: &mut Context) {
            cx.world_mut().spawn((Transform::IDENTITY, red()));
        }

        fn update(&mut self, cx: &mut Context, _: Duration) {
            cx.draw_sprite(Mat4::IDENTITY, Sprite::default());
            let mut canvas = cx.canvas([Align::End, Align::Start]);
            canvas.draw_sprite(top_right(), Sprite::default());
        }
    }

    /// Spawns two sprites as it attaches, and one at x 5 at tick 2.
    ///
    /// - The slider starts at x 0 and moves 1 in x each tick.
    /// - The jumper starts at x 10, jumps 90 at tick 3 and resets its interpolation.
    ///
    /// Each has its own z, so they draw in that order.
    #[derive(Default)]
    struct Slider {
        slider: Option<Entity>,
        jumper: Option<Entity>,
    }

    fn slid(x: f32, z: f32) -> Transform {
        Transform {
            translation: Vec3::new(x, 0.0, z).as_dvec3(),
            ..Transform::IDENTITY
        }
    }

    impl Layer for Slider {
        fn attach(&mut self, cx: &mut Context) {
            let world = cx.world_mut();
            self.slider = Some(world.spawn((slid(0.0, 0.0), red())));
            self.jumper = Some(world.spawn((slid(10.0, 0.1), red())));
        }

        fn ticks(&mut self) -> Option<Ticks> {
            let [slider, jumper] = [self.slider, self.jumper].map(|it| it.expect("attached"));
            Some(Ticks::each(move |world, tick| {
                slide(world, tick, slider, jumper)
            }))
        }
    }

    /// Moves [`Slider`]'s sprites at `tick`.
    fn slide(world: &mut World, tick: Tick, slider: Entity, jumper: Entity) {
        world
            .get_mut::<Transform>(slider)
            .expect("alive")
            .translation
            .x += 1.0;
        match tick.number {
            2 => {
                world.spawn((slid(5.0, 0.2), red()));
            }
            3 => {
                world
                    .get_mut::<Transform>(jumper)
                    .expect("alive")
                    .translation
                    .x += 90.0;
                world.reset_interpolation(jumper).expect("alive");
            }
            _ => {}
        }
    }

    /// Runs a frame of a 640 by 360 view. Returns what it drew.
    fn drawn(stack: &mut Stack, cx: &mut Context, dt: Duration, stepper: &mut Stepper) -> Draws {
        assert!(run_frame(stack, cx, dt, stepper, None).is_none());
        let mut frame = render_thread::Extracted::default();
        let viewport = Viewport {
            origin: [0, 0],
            size: [640, 360],
        };
        cx.extract(&mut frame, viewport);
        frame.draws
    }

    /// What [`Slider`]'s sprites draw as, each with its entity's ID, found by z.
    fn slider_draws(world: &World, slider: f32, jumper: f32, spawned: bool) -> Draws {
        let id = |z: f32| {
            let mut placed = world.query::<(Entity, &Transform)>();
            let found = placed.find(|(_, at)| at.translation.z == f64::from(z));
            let (entity, _) = found.expect("a sprite at each z");
            world.id(entity).expect("alive").get()
        };
        let mut want = Draws::default();
        want.draw_scene();
        let mut sprite = |x: f32, z: f32| {
            want.extend_sprites(iter::once((
                slid(x, z).matrix_from(DVec3::ZERO),
                red(),
                id(z),
            )));
        };
        sprite(slider, 0.0);
        sprite(jumper, 0.1);
        if spawned {
            sprite(5.0, 0.2);
        }
        want
    }

    /// Spawns an entity as it attaches, turns it a quarter turn a second each tick, and notes each
    /// tick.
    pub(crate) struct Turner(pub(crate) Shared<Vec<Tick>>);

    impl Layer for Turner {
        fn attach(&mut self, cx: &mut Context) {
            cx.world_mut().spawn(Transform::IDENTITY);
        }

        fn ticks(&mut self) -> Option<Ticks> {
            let ticks = self.0.clone();
            Some(Ticks::each(move |world, tick| {
                let turn = Quat::from_rotation_z(FRAC_PI_2 * Tick::DT.as_secs_f32());
                for transform in world.query_mut::<&mut Transform>() {
                    transform.rotation = (turn * transform.rotation).normalize();
                }
                ticks.borrow_mut().push(tick);
            }))
        }
    }

    /// Notes its ticks and updates in order.
    struct Order(Shared<Vec<String>>);

    impl Layer for Order {
        fn ticks(&mut self) -> Option<Ticks> {
            let calls = self.0.clone();
            Some(Ticks::each(move |_, tick| {
                calls.borrow_mut().push(format!("tick {}", tick.number));
            }))
        }

        fn update(&mut self, _: &mut Context, _: Duration) {
            self.0.borrow_mut().push("update".to_owned());
        }
    }

    #[test]
    fn the_simulation_steps_at_a_fixed_rate_whatever_the_frame_rate() {
        let ms = Duration::from_millis;
        // Each a second of frames.
        let runs = [
            vec![ms(1); 1000],
            vec![ms(10); 100],
            vec![Tick::DT; 64],
            vec![ms(40); 25],
            [ms(2), ms(48)].repeat(20),
        ];
        let mut first = None;
        for frames in runs {
            let ticks = Shared::new(Vec::new());
            let mut stack = Stack::default();
            stack.push_layer(Turner(ticks.clone()));
            let mut cx = Context::new(None);
            stack.attach(&mut cx).expect("loaded");
            let mut stepper = Stepper::default();
            for dt in frames {
                // A frame without time, as the first and the first after a pause, runs no tick.
                for dt in [Duration::ZERO, dt] {
                    stepper.step(dt, |tick| stack.tick(&mut cx, tick), || Duration::ZERO);
                }
            }
            let ticks = ticks.borrow();
            let numbers: Vec<_> = ticks.iter().map(|tick| tick.number).collect();
            assert_eq!(numbers, (0..64).collect::<Vec<_>>());
            let last = ticks.last().map(|tick| tick.time());
            assert_eq!(last, Some(Duration::from_secs(1)));
            let turned = cx.world().query::<&Transform>().next();
            let turned = turned.map(|transform| transform.rotation.to_array().map(f32::to_bits));
            assert_eq!(turned, *first.get_or_insert(turned));
        }
    }

    /// Sets the world's time scale to a quarter at its first tick, and back to 1 at its fifth.
    struct Slower(Shared<Vec<Tick>>);

    impl Layer for Slower {
        fn ticks(&mut self) -> Option<Ticks> {
            let ticks = self.0.clone();
            Some(Ticks::each(move |world, tick| {
                match tick.number {
                    0 => world.set_time_scale(0.25),
                    4 => world.set_time_scale(1.0),
                    _ => {}
                }
                ticks.borrow_mut().push(tick);
            }))
        }
    }

    /// A time scale a tick sets runs the next frames' ticks that much slower.
    ///
    /// Each tick still steps [`Tick::DT`]: only the real time between them changes. A lockstep
    /// stepper, as a replay steps, runs a tick a frame whatever the scale.
    #[test]
    fn a_time_scale_stretches_the_ticks_real_time() {
        let ran = |stepper: Stepper| {
            let ticks = Shared::new(Vec::new());
            let mut stack = Stack::default();
            stack.push_layer(Slower(ticks.clone()));
            let mut cx = Context::new(None);
            stack.attach(&mut cx).expect("loaded");
            let mut stepper = stepper;
            let mut per_frame = Vec::new();
            for _ in 0..20 {
                let before = stepper.ticks;
                assert!(run_frame(&mut stack, &mut cx, Tick::DT, &mut stepper, None).is_none());
                per_frame.push(stepper.ticks - before);
            }
            let numbers: Vec<_> = ticks.borrow().iter().map(|tick| tick.number).collect();
            assert_eq!(numbers, (0..numbers.len() as u64).collect::<Vec<_>>());
            per_frame
        };
        // Tick 0 runs at real time and sets a quarter. Ticks 1 to 4 take four frames each, and
        // tick 4 sets it back.
        let mut want = vec![1];
        want.extend([0, 0, 0, 1].repeat(4));
        want.extend([1; 3]);
        assert_eq!(ran(Stepper::default()), want);
        assert_eq!(ran(Stepper::lockstep()), [1; 20]);
    }

    #[test]
    fn a_frame_runs_at_most_8_ticks_keeping_the_fraction() {
        let mut stepper = Stepper::default();
        let fast = || Duration::ZERO;
        // 64.32 ticks' time: 8 run, 56 are dropped, 5 ms is left.
        assert_eq!(stepper.step(Duration::from_millis(1005), |_| true, fast), 8);
        assert_eq!(stepper.dropped, 56);
        // A whole tick, with the 5 ms.
        assert_eq!(
            stepper.step(Duration::from_micros(10_625), |_| true, fast),
            1
        );
        assert_eq!(stepper.step(Duration::ZERO, |_| true, fast), 0);
        assert_eq!((stepper.ticks, stepper.dropped), (9, 56));
    }

    #[test]
    fn ticks_that_run_slow_stop_the_frame() {
        let mut stepper = Stepper::default();
        let mut numbers = Vec::new();
        let ran = Cell::new(0);
        for _ in 0..2 {
            ran.set(0);
            // Each tick takes two ticks' time.
            let took = || Tick::DT * 2 * ran.get();
            let owed = Tick::DT * MOST_TICKS as u32;
            let tick = |tick: Tick| {
                ran.set(ran.get() + 1);
                numbers.push(tick.number);
                true
            };
            assert_eq!(stepper.step(owed, tick, took), 1);
        }
        assert_eq!(numbers, [0, 1]);
        assert_eq!(stepper.dropped, 2 * (MOST_TICKS - 1));
    }

    /// A tick waiting for a lockstep peer stops the frame's ticks. Time owed stays owed up to 8
    /// ticks, and the frame draws the world as the last tick left it.
    #[test]
    fn ticks_waiting_for_a_peer_stay_owed() {
        let mut stepper = Stepper::default();
        let fast = || Duration::ZERO;
        let mut until = 2;
        let mut tick = |tick: Tick| tick.number < until;
        assert_eq!(stepper.step(Tick::DT * 5, &mut tick, fast), 2);
        assert_eq!((stepper.ticks, stepper.dropped), (2, 0));
        assert_eq!(stepper.alpha(), 1.0);
        assert_eq!(stepper.step(Tick::DT * 20, &mut tick, fast), 0);
        until = 100;
        let mut tick = |tick: Tick| tick.number < until;
        assert_eq!(stepper.step(Duration::ZERO, &mut tick, fast), MOST_TICKS);
        assert_eq!((stepper.ticks, stepper.dropped), (2 + MOST_TICKS, 0));
    }

    /// A barrier, like the one a held `input` sets, stops a frame's ticks before it. Ticks held
    /// back stay owed, none dropped, and run once the barrier lifts.
    #[cfg(feature = "dev")]
    #[test]
    fn ticks_held_back_by_a_barrier_stay_owed() {
        let mut stepper = Stepper::default();
        let fast = || Duration::ZERO;
        stepper.stop_before(Some(2));
        assert_eq!(stepper.step(Tick::DT * 5, |_| true, fast), 2);
        assert_eq!(stepper.step(Tick::DT, |_| true, fast), 0);
        assert_eq!((stepper.ticks, stepper.dropped), (2, 0));
        stepper.stop_before(None);
        assert_eq!(stepper.step(Duration::ZERO, |_| true, fast), 4);
        // Paused, steps wait for the barrier too.
        stepper.step_by(3);
        stepper.stop_before(Some(7));
        assert_eq!(stepper.step(Duration::ZERO, |_| true, fast), 1);
        stepper.stop_before(None);
        assert_eq!(stepper.step(Duration::ZERO, |_| true, fast), 2);
        assert_eq!((stepper.ticks, stepper.dropped), (9, 0));
    }

    /// A barrier tracks monotonic ticks run (`Stepper::ran`), so a `jump_to` forward or backward
    /// between `stop_before` and `step` neither stalls nor overshoots the barrier.
    #[cfg(feature = "dev")]
    #[test]
    fn barrier_tracks_monotonic_ticks_across_mid_frame_jump_to() {
        let mut stepper = Stepper::default();
        let fast = || Duration::ZERO;
        // Advance 10 ticks so `ticks == 10` and `ran() == 10`.
        assert_eq!(stepper.step(Tick::DT * 8, |_| true, fast), 8);
        assert_eq!(stepper.step(Tick::DT * 2, |_| true, fast), 2);
        assert_eq!((stepper.ticks, stepper.ran()), (10, 10));

        // Set barrier 3 ticks ahead (ran == 13), then jump forward to 500 BEFORE stepping:
        // must still run exactly 3 ticks without stalling.
        stepper.stop_before(Some(stepper.ran() + 3));
        stepper.jump_to(500);
        assert_eq!(stepper.step(Tick::DT * 6, |_| true, fast), 3);
        assert_eq!((stepper.ticks, stepper.ran()), (503, 13));
        assert_eq!(stepper.step(Tick::DT * 2, |_| true, fast), 0);

        // Set barrier 2 ticks ahead (ran == 15), then jump backward to 2 BEFORE stepping:
        // must stop at exactly 2 ticks without overshooting.
        stepper.stop_before(Some(stepper.ran() + 2));
        stepper.jump_to(2);
        assert_eq!(stepper.step(Tick::DT * 6, |_| true, fast), 2);
        assert_eq!((stepper.ticks, stepper.ran()), (4, 15));
        assert_eq!(stepper.step(Tick::DT * 2, |_| true, fast), 0);
    }

    /// A frame draws the world at the simulation's time: part way through the latest tick, 0
    /// before any, at its end in lockstep.
    #[test]
    fn frames_draw_the_world_at_the_simulations_time() {
        let fast = || Duration::ZERO;
        let mut stepper = Stepper::default();
        assert_eq!(time_at(stepper.ticks, stepper.alpha()), 0.0);
        assert_eq!(stepper.step(Tick::DT * 5 / 2, |_| true, fast), 2);
        assert_eq!(time_at(stepper.ticks, stepper.alpha()), 1.5 / 64.0);
        let mut lockstep = Stepper::lockstep();
        for _ in 0..3 {
            assert_eq!(lockstep.step(Duration::ZERO, |_| true, fast), 1);
        }
        assert_eq!(time_at(lockstep.ticks, lockstep.alpha()), 3.0 / 64.0);
    }

    /// Paused, frames run only the ticks asked for, at most 8 a frame, and draw the world as the
    /// last tick left it. Resumed, the pause is owed nothing and unrun steps are dropped.
    #[cfg(feature = "dev")]
    #[test]
    fn a_paused_simulation_runs_only_the_steps_asked_for() {
        let mut stepper = Stepper::default();
        let fast = || Duration::ZERO;
        assert_eq!(stepper.step(Tick::DT / 2, |_| true, fast), 0);
        stepper.pause();
        assert_eq!(stepper.step(Tick::DT * 3, |_| true, fast), 0);
        assert_eq!(stepper.alpha(), 1.0);
        stepper.step_by(10);
        let mut numbers = Vec::new();
        for ran in [MOST_TICKS, 2, 0] {
            let tick = |tick: Tick| {
                numbers.push(tick.number);
                true
            };
            assert_eq!(stepper.step(Duration::ZERO, tick, fast), ran);
        }
        assert_eq!(numbers, (0..10).collect::<Vec<_>>());
        assert_eq!(
            (stepper.ticks, stepper.dropped, stepper.steps()),
            (10, 0, 0)
        );
        stepper.step_by(5);
        stepper.resume();
        assert_eq!((stepper.paused(), stepper.steps()), (false, 0));
        assert_eq!(stepper.step(Tick::DT, |_| true, fast), 1);
        assert_eq!(stepper.alpha(), 0.0);
    }

    /// Stopped, frames run no ticks, owing and dropping none, and draw the world as the tool API
    /// reads it. Played, the stop is owed nothing. The run's ticks count a world `stop` takes back.
    #[cfg(feature = "dev")]
    #[test]
    fn a_stopped_simulation_runs_no_ticks() {
        let mut stepper = Stepper::default();
        let fast = || Duration::ZERO;
        assert_eq!(stepper.step(Tick::DT * 5 / 2, |_| true, fast), 2);
        stepper.step_by(3);
        stepper.stop();
        for dt in [Tick::DT * 3, Duration::from_secs(1)] {
            assert_eq!(stepper.step(dt, |_| true, fast), 0);
        }
        assert_eq!(stepper.alpha(), 1.0);
        assert_eq!((stepper.ticks, stepper.dropped, stepper.steps()), (2, 0, 0));
        stepper.resume();
        stepper.play();
        assert_eq!(stepper.step(Tick::DT / 2, |_| true, fast), 0);
        assert_eq!(stepper.alpha(), 0.5);
        assert_eq!(stepper.step(Tick::DT / 2, |_| true, fast), 1);
        // As `stop` brings back the world as edited, at tick 0.
        stepper.jump_to(0);
        assert_eq!((stepper.ticks, stepper.ran()), (0, 3));
    }

    /// A development build's run scans the assets under its root as it starts, before its layers
    /// load. A run serving the tool API writes the missing ID files. A run that doesn't, or that
    /// joins a lockstep session whose host writes them, writes none and warns of each asset without
    /// one.
    #[cfg(feature = "dev")]
    #[test]
    fn a_run_writes_missing_id_files_as_it_starts_only_if_it_serves_the_api() {
        /// Notes, as it loads, whether the ID file exists.
        struct Looks(std::path::PathBuf, Rc<Cell<Option<bool>>>);

        impl Layer for Looks {
            fn load(&mut self, _: &mut Context) -> Result<()> {
                self.1.set(Some(self.0.exists()));
                Ok(())
            }
        }

        let scratch = crate::dirs::tests::Scratch::new("start-scans");
        std::fs::create_dir_all(&scratch.0).expect("a directory");
        std::fs::write(scratch.0.join("a.png"), "").expect("an asset");
        let meta = scratch.0.join("a.png.meta");
        let logged = crate::testing::logged();
        // Whether the run serves the API and whether it joins. The writing case is last.
        for (serves, joins) in [(false, false), (true, true), (true, false)] {
            let found = Rc::new(Cell::new(None));
            let mut stack = Stack::default();
            stack.push_layer(Looks(meta.clone(), Rc::clone(&found)));
            if joins {
                // It connects at its first turn, which this run never takes.
                let join = crate::args::Net::Join(crate::args::Endpoint::Address(
                    "127.0.0.1:9".to_owned(),
                ));
                let code = crate::net::TESTED;
                let net =
                    crate::net::Lockstep::start(&join, code, "Tested", crate::net::BUILD, &[])
                        .expect("joining");
                stack.lockstep(net);
            }
            let mut cx = Context::new(None);
            cx.project.root = Some(scratch.0.clone());
            let stepper = &mut Stepper::default();
            start(&mut stack, &mut cx, stepper, None, false, false, serves).expect("started");
            let writes = serves && !joins;
            let case = format!("serves: {serves}, joins: {joins}");
            assert_eq!(found.get(), Some(writes), "{case}");
            let codes = logged
                .codes
                .try_iter()
                .filter(|code| code.starts_with("asset."));
            let expected = if writes {
                "asset.id_written"
            } else {
                "asset.no_id"
            };
            assert_eq!(codes.collect::<Vec<_>>(), [expected], "{case}");
        }
    }

    #[test]
    fn headless_frames_tick_once_before_the_layers_update() {
        let mut stepper = Stepper::lockstep();
        for dt in [Duration::ZERO, Duration::from_secs(1)] {
            assert_eq!(stepper.step(dt, |_| true, || Duration::from_secs(1)), 1);
        }
        assert_eq!((stepper.ticks, stepper.dropped), (2, 0));

        let calls = Shared::new(Vec::new());
        let mut stack = Stack::default();
        stack.push_layer(Order(calls.clone()));
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let mut clock = Clock::default();
        let mut stepper = Stepper::lockstep();
        for _ in 0..2 {
            let (cx, clock, stepper) = (&mut cx, &mut clock, &mut stepper);
            let dt = clock.start_frame();
            assert!(run_frame(&mut stack, cx, dt, stepper, None).is_none());
        }
        assert_eq!(*calls.borrow(), ["tick 0", "update", "tick 1", "update"]);
    }

    #[cfg(feature = "dev")]
    #[test]
    fn each_frame_copies_the_simulations_tick_and_state_to_the_context() {
        use crate::layer::{Sim, SimState};
        let mut stack = Stack::default();
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let mut stepper = Stepper::lockstep();
        let mut frame = |stepper: &mut Stepper| {
            assert!(run_frame(&mut stack, &mut cx, Duration::ZERO, stepper, None).is_none());
            cx.dev.sim
        };
        let at = |tick, state| Sim { tick, state };
        assert_eq!(frame(&mut stepper), at(1, SimState::Running));
        assert_eq!(frame(&mut stepper), at(2, SimState::Running));
        stepper.pause();
        assert_eq!(frame(&mut stepper), at(2, SimState::Paused));
        stepper.step_by(2);
        assert_eq!(frame(&mut stepper), at(4, SimState::Paused));
        stepper.stop();
        assert_eq!(frame(&mut stepper), at(4, SimState::Stopped));
        stepper.play();
        stepper.resume();
        assert_eq!(frame(&mut stepper), at(5, SimState::Running));
        assert_eq!(cx.dev.net, None);
    }

    /// A stopped run's frames bring a world's cells in around the viewport's viewpoint, as the
    /// editor's camera is.
    #[cfg(feature = "dev")]
    #[test]
    fn a_stopped_runs_frames_bring_cells_in_around_the_look() {
        use crate::cells::tests::{look_at, project, xs};

        let dir = crate::dirs::tests::Scratch::new("main-loop-stopped-cells");
        let mut stack = Stack::default();
        let mut cx = Context::seeded(1).root(project(&dir.0));
        cx.world_mut().spawn(crate::Cells {
            folder: "cells".to_owned(),
            size: 10.0,
        });
        stack.attach(&mut cx).expect("loaded");
        look_at(&mut cx, 15.0);
        let mut clock = Clock::default();
        let mut stepper = Stepper::default();
        stepper.stop();
        // One frame notes the cells coming and prepares them. The next frame brings them in.
        for _ in 0..2 {
            let (cx, clock, stepper) = (&mut cx, &mut clock, &mut stepper);
            let dt = clock.start_frame();
            assert!(run_frame(&mut stack, cx, dt, stepper, None).is_none());
        }
        assert_eq!(xs(cx.world()), [0, 1, 2, 3]);
        assert_eq!(stepper.ticks, 0);
    }

    #[test]
    fn the_world_draws_over_the_layers_draws() {
        let mut stack = Stack::default();
        stack.push_layer(Drawer);
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let mut clock = Clock::default();
        let mut stepper = Stepper::default();
        let (cx, dt, stepper) = (&mut cx, clock.start_frame(), &mut stepper);
        assert!(run_frame(&mut stack, cx, dt, stepper, None).is_none());
        // The layer's sprite, of no entity, then the world's with its entity's ID, which keeps the
        // scene's place from joining the layer's run.
        let world = cx.world();
        let red_one = world.query::<(Entity, &Sprite)>().next();
        let (red_one, _) = red_one.expect("the sprite the layer spawned");
        let id = world.id(red_one).expect("alive").get();
        let mut expected = Draws::default();
        expected.push_sprite(Mat4::IDENTITY, Sprite::default());
        expected.draw_scene();
        let red_one = (Transform::IDENTITY.matrix_from(DVec3::ZERO), red(), id);
        expected.extend_sprites(iter::once(red_one));
        let viewport = Viewport {
            origin: [0, 0],
            size: [640, 360],
        };
        let mut frame = render_thread::Extracted::default();
        cx.extract(&mut frame, viewport);
        assert_eq!(frame.draws, expected);
        // Apart, in the view's pixels from its top right, a third of a pixel a unit.
        let mut canvas = Draws::default();
        let anchor = Mat4::from_translation(Vec3::new(640.0, 360.0, 0.0));
        let scale = Mat4::from_scale(Vec3::new(1.0 / 3.0, 1.0 / 3.0, 1.0));
        canvas.push_sprite(anchor * scale * top_right(), Sprite::default());
        assert_eq!(frame.canvas, canvas);
        // The context's buffers and those the frame's draws return in all start empty.
        for _ in 0..2 {
            cx.extract(&mut frame, viewport);
            assert!(
                frame.draws.is_empty() && frame.canvas.is_empty(),
                "the context keeps none of a frame's draws for the next"
            );
        }
    }

    /// A frame nobody sees ticks and updates. It leaves the next none of what its layers drew, and
    /// answers its picks. The next one seen keeps nothing of the view before.
    #[test]
    fn frames_nobody_sees_tick_and_leave_nothing_drawn() {
        let mut stack = Stack::default();
        stack.push_layer(Drawer);
        let (mut cx, mut stepper) = (Context::seeded(1), Stepper::default());
        start(&mut stack, &mut cx, &mut stepper, None, false, false, false).expect("a run");
        let view = Viewport {
            origin: [0, 0],
            size: [64, 32],
        };
        let seen = |stack: &mut Stack, cx: &mut Context, stepper: &mut Stepper| {
            assert!(run_frame(stack, cx, Tick::DT, stepper, None).is_none());
            let mut frame = render_thread::Extracted::default();
            cx.extract(&mut frame, view);
            frame
        };
        let before = seen(&mut stack, &mut cx, &mut stepper);
        for _ in 0..3 {
            let pick = cx.pick([0.0; 2]).expect("room for a pick");
            run_unseen(&mut stack, &mut cx, Tick::DT, &mut stepper);
            assert_eq!(cx.picked(), [(pick, None)]);
        }
        assert_eq!(stepper.ticks, 4);
        let after = seen(&mut stack, &mut cx, &mut stepper);
        assert_eq!(
            (&after.draws, &after.canvas),
            (&before.draws, &before.canvas)
        );
        assert!(after.jumped && !before.jumped);
        assert!(!seen(&mut stack, &mut cx, &mut stepper).jumped);
    }

    /// Spawns a camera as it attaches, and sets its own viewpoint in updates while `own`.
    struct Overlooker {
        own: Rc<Cell<bool>>,
    }

    const OVERLOOKING: Viewpoint = Viewpoint {
        position: DVec3::new(0.0, 0.0, 5.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Orthographic {
            height: 3.0,
            near: -1.0,
            far: 1.0,
        },
    };

    const ITS_CAMERA: Viewpoint = Viewpoint {
        position: DVec3::new(1.0, 2.0, 0.0),
        rotation: Quat::IDENTITY,
        projection: Projection::Orthographic {
            height: 6.0,
            near: -1.0,
            far: 1.0,
        },
    };

    impl Layer for Overlooker {
        fn attach(&mut self, cx: &mut Context) {
            let at = Transform {
                translation: ITS_CAMERA.position,
                ..Transform::IDENTITY
            };
            let camera = Camera {
                projection: ITS_CAMERA.projection,
                primary: true,
            };
            cx.world_mut().spawn((at, camera));
        }

        fn update(&mut self, cx: &mut Context, _: Duration) {
            if self.own.get() {
                cx.set_viewpoint(OVERLOOKING);
            }
        }
    }

    /// The view sees from the default, the world's camera or a layer's viewpoint.
    ///
    /// - Without a camera, it sees from the default.
    /// - In frames where no layer sets a viewpoint, it sees through the world's camera.
    /// - In the frame a layer sets its viewpoint, it sees from that viewpoint, only in that frame.
    #[test]
    fn the_view_sees_from_a_layers_viewpoint_for_its_frame_and_else_through_the_worlds_camera() {
        let viewport = Viewport {
            origin: [0, 0],
            size: [640, 360],
        };
        let mut frame = render_thread::Extracted::default();
        let own = Rc::new(Cell::new(false));
        let mut stack = Stack::default();
        stack.push_layer(Overlooker { own: own.clone() });
        let mut cx = Context::new(None);
        cx.extract(&mut frame, viewport);
        assert_eq!(frame.viewpoint, Viewpoint::default());
        stack.attach(&mut cx).expect("loaded");
        let mut stepper = Stepper::lockstep();
        for (set, seen) in [
            (false, ITS_CAMERA),
            (true, OVERLOOKING),
            (false, ITS_CAMERA),
        ] {
            own.set(set);
            let dt = Duration::ZERO;
            assert!(run_frame(&mut stack, &mut cx, dt, &mut stepper, None).is_none());
            cx.extract(&mut frame, viewport);
            assert_eq!(frame.viewpoint, seen, "a viewpoint set: {set}");
        }
    }

    /// Spawns [`ITS_CAMERA`] shaken at full trauma as it attaches.
    struct Shaken;

    impl Layer for Shaken {
        fn attach(&mut self, cx: &mut Context) {
            let at = Transform {
                translation: ITS_CAMERA.position,
                ..Transform::IDENTITY
            };
            let camera = Camera {
                projection: ITS_CAMERA.projection,
                primary: true,
            };
            cx.world_mut().spawn((at, camera, SHAKE));
        }
    }

    const SHAKE: crate::CameraShake = crate::CameraShake {
        trauma: 1.0,
        decay: 0.0,
        amplitude: 0.5,
        roll: 0.1,
        frequency: 10.0,
    };

    /// A shaken camera's view moves by its shake at the world's time. Its entity doesn't.
    #[test]
    fn a_shaken_cameras_view_moves_and_its_entity_stays() {
        let viewport = Viewport {
            origin: [0, 0],
            size: [640, 360],
        };
        let mut frame = render_thread::Extracted::default();
        let mut stack = Stack::default();
        stack.push_layer(Shaken);
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let mut stepper = Stepper::lockstep();
        for _ in 0..3 {
            assert!(run_frame(&mut stack, &mut cx, Duration::ZERO, &mut stepper, None).is_none());
            cx.extract(&mut frame, viewport);
            let (camera, _) = cx.world().query::<(Entity, &Camera)>().next().expect("one");
            let id = cx.world().id(camera).expect("alive").get();
            let seconds = f64::from(time_at(stepper.ticks, 1.0));
            assert_eq!(frame.viewpoint, SHAKE.shake(ITS_CAMERA, id, seconds));
            assert_ne!(frame.viewpoint, ITS_CAMERA);
            let at = cx.world().get::<Transform>(camera).expect("alive");
            assert_eq!(at.translation, ITS_CAMERA.position);
        }
    }

    /// Frames between ticks draw the world part way from where the latest tick found it to where it
    /// left it.
    ///
    /// The test pins frames a quarter tick apart, and frames two and a half ticks apart (two or
    /// three ticks). A frame before the first tick draws the world as attached. An entity reset or
    /// spawned at a tick draws where the tick left it.
    #[test]
    fn frames_draw_between_the_ticks_around_them() {
        let mut stack = Stack::default();
        stack.push_layer(Slider::default());
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let mut stepper = Stepper::default();
        let quarters = iter::repeat_n(Tick::DT / 4, 16);
        let dts = quarters.chain(iter::repeat_n(Tick::DT * 5 / 2, 3));
        // How far each frame is past its last tick: a quarter more each frame from the fourth,
        // whose tick is the first; then half, none, half.
        let alphas = [0.0; 3]
            .into_iter()
            .chain((0..13).map(|frame| (frame % 4) as f32 / 4.0));
        let alphas = alphas.chain([0.5, 0.0, 0.5]);
        for (frame, (dt, alpha)) in (1..).zip(dts.zip(alphas)) {
            let draws = drawn(&mut stack, &mut cx, dt, &mut stepper);
            // Each tick moves the slider 1. Frames 2.5 ticks apart run two or three, fewer on a
            // stalled machine. The stepper counts.
            let slider = match stepper.ticks {
                0 => 0.0,
                ticks => (ticks - 1) as f32 + alpha,
            };
            // Tick 2 runs in frame 12, and tick 3 in frame 16.
            let jumper = if frame < 16 { 10.0 } else { 100.0 };
            let want = slider_draws(cx.world(), slider, jumper, frame >= 12);
            assert_eq!(draws, want, "frame {frame}, after {} ticks", stepper.ticks);
        }
        stack.detach(&mut cx);
    }

    /// Frames that draw while their ticks run away from the main thread draw what frames waiting
    /// for their ticks drew a frame before, and leave the world as those do.
    ///
    /// Frames come a quarter of a tick apart, so each runs a tick at most.
    #[test]
    fn frames_drawing_while_their_ticks_run_draw_a_frame_behind() {
        let run = |away: bool| {
            let mut stack = Stack::default();
            stack.push_layer(Slider::default());
            let mut cx = Context::seeded(1);
            stack.attach(&mut cx).expect("loaded");
            if away {
                stack.tick_away(true).expect("started");
            }
            let mut stepper = Stepper::default();
            let mut frames = Vec::new();
            for _ in 0..24 {
                let draws = drawn(&mut stack, &mut cx, Tick::DT / 4, &mut stepper);
                stack.collect(&mut cx, &mut stepper);
                frames.push((draws, cx.world().hash().content, stepper.ticks));
            }
            stack.detach(&mut cx);
            frames
        };
        let waiting = run(false);
        let away = run(true);
        assert_eq!(
            waiting.last().map(|frame| frame.2),
            Some(6),
            "a tick each fourth frame"
        );
        for (frame, (away, waiting)) in away.iter().zip(&waiting).enumerate() {
            assert_eq!(
                (away.1, away.2),
                (waiting.1, waiting.2),
                "after frame {frame}"
            );
        }
        for frame in 1..away.len() {
            assert_eq!(away[frame].0, waiting[frame - 1].0, "frame {frame}");
        }
    }

    /// Where a run's ticks stay short, frames that could draw while they run come to wait for them,
    /// and draw what frames waiting all along do.
    #[test]
    fn frames_wait_for_ticks_that_stay_short() {
        let runs = [false, true].map(|away| {
            let mut stack = Stack::default();
            stack.push_layer(Slider::default());
            let mut cx = Context::seeded(1);
            stack.attach(&mut cx).expect("loaded");
            if away {
                stack.tick_away(true).expect("started");
            }
            (stack, cx, Stepper::default())
        });
        let [mut waiting, mut away] = runs;
        let mut waited = 0;
        // Some batches may be long on a busy machine.
        for frame in 0..4000 {
            let waits = !away.0.draws_behind(&away.1);
            let [a, b] = [&mut waiting, &mut away].map(|(stack, cx, stepper)| {
                let draws = drawn(stack, cx, Tick::DT / 4, stepper);
                stack.collect(cx, stepper);
                draws
            });
            if waits {
                assert_eq!(a, b, "frame {frame}");
                waited += 1;
            }
            if waited == 16 {
                break;
            }
        }
        assert_eq!(waited, 16);
        for (mut stack, mut cx, _) in [waiting, away] {
            stack.detach(&mut cx);
        }
    }

    /// A camera the mouse turns, whose look turns also by `drift` a tick. A `rig` places its camera
    /// from the look itself, as one on an orbit does.
    struct Looker {
        turns: Queue<Vec2>,
        rig: bool,
        drift: f32,
    }

    impl Layer for Looker {
        fn attach(&mut self, cx: &mut Context) {
            let camera = Camera {
                projection: Viewpoint::default().projection,
                primary: true,
            };
            let turns = match self.rig {
                true => LookTurns::Nothing,
                false => LookTurns::All,
            };
            let look = Look {
                turns,
                sensitivity: 1.0,
                ..Look::default()
            };
            cx.world_mut().spawn((Transform::IDENTITY, camera, look));
        }

        fn ticks(&mut self) -> Option<Ticks> {
            let drift = Vec2::new(self.drift, 0.0);
            Some(applying(self.turns.queued(), move |world, _, turns| {
                for by in turns.drain() {
                    turn_looks(world, by);
                }
                turn_looks(world, drift);
                for (look, at) in world.query_mut::<(&Look, &mut Transform)>() {
                    at.rotation = look.rotation();
                }
            }))
        }
    }

    /// What the mouse turns, turns as evenly as the mouse at any frame rate, though ticks don't come
    /// evenly among frames, and stops where the mouse does. The rest of its turn draws between ticks.
    ///
    /// A first-person view shows all the motion up to its frame, and stays as the world is held. A
    /// rig's comes with the ticks. Frames now over two ticks' time and now under it leave it nearly
    /// even.
    #[test]
    fn a_view_turns_evenly_at_any_frame_rate() {
        const SPEED: f64 = 1.5;
        // Frames a second, and how much shorter each fifth frame is, in seconds.
        let even = [20.0, 30.0, 45.0, 60.0, 75.0, 120.0, 144.0, 500.0].map(|fps| (fps, 0.0));
        let frames = even.into_iter().chain([(29.5, 0.005)]);
        let runs = [(false, 0.0), (true, 0.0), (false, 0.01), (true, 0.01)];
        for ((rig, drift), away) in runs.into_iter().flat_map(|run| [(run, false), (run, true)]) {
            // Whether a run ran all its ticks.
            let turns_evenly = |fps: f64, shorter: f64| {
                let what = format!("{fps} fps, a rig: {rig}, drifting {drift}, away: {away}");
                let turns = Queue::new();
                let mut stack = Stack::default();
                stack.push_layer(Looker {
                    turns: turns.clone(),
                    rig,
                    drift,
                });
                let mut cx = Context::seeded(1);
                stack.attach(&mut cx).expect("loaded");
                if away {
                    stack.tick_away(true).expect("started");
                }
                let mut stepper = Stepper::default();
                let took = |frame: u32| match frame % 5 {
                    4 => 1.0 / fps - shorter,
                    _ => 1.0 / fps,
                };
                let mut seen = 0.0;
                let mut turned = 0.0;
                let mut frame = |motion: f64, dt: f64, held: bool| {
                    let dt = Duration::from_secs_f64(dt);
                    turned += motion;
                    cx.hold_world(held);
                    turns.look(Vec2::new(motion as f32, 0.0), |by| by);
                    assert!(run_frame(&mut stack, &mut cx, dt, &mut stepper, None).is_none());
                    stack.collect(&mut cx, &mut stepper);
                    let mut frame = render_thread::Extracted::default();
                    let view = Viewport {
                        origin: [0, 0],
                        size: [64, 32],
                    };
                    cx.extract(&mut frame, view);
                    let forward = frame.viewpoint.rotation * Vec3::NEG_Z;
                    // Right turns right, so the yaw falls as the motion adds up.
                    let yaw = f64::from(-gg_core::math::libm::atan2f(-forward.x, -forward.z));
                    let by = (yaw - seen).rem_euclid(std::f64::consts::TAU);
                    seen = yaw;
                    let behind = (turned - yaw).rem_euclid(std::f64::consts::TAU);
                    (by, behind, stepper.dropped() == 0)
                };
                // The first frames have no two ticks to draw between, or aren't slow for long.
                let settled = (fps as u32 / 5).max(6);
                for i in 0..fps as u32 {
                    let (by, behind, whole) = frame(SPEED * took(i), took(i), false);
                    if !whole {
                        return false;
                    }
                    if i < settled {
                        continue;
                    }
                    // A frame beside its ticks shows a rig as the frame before left it.
                    let shows = if rig && away { i - 1 } else { i };
                    let even = (SPEED + f64::from(drift) * 64.0) * took(shows);
                    let near = if shorter > 0.0 { 0.2 } else { 0.01 };
                    assert!((by - even).abs() < even * near, "{by}, not {even}: {what}");
                    let shown = behind.min(std::f64::consts::TAU - behind);
                    if !rig && drift == 0.0 {
                        assert!(shown < 1e-4, "{shown} behind: {what}");
                    }
                }
                if drift == 0.0 && !rig {
                    let held = (0..3).map(|i| frame(0.0, took(i), true).1);
                    let moved = held.map(|behind| behind.min(std::f64::consts::TAU - behind));
                    assert!(
                        moved.fold(0.0, f64::max) < 1e-4,
                        "the view moves, held: {what}"
                    );
                }
                if drift == 0.0 {
                    let stopped = (0..10).map(|i| frame(0.0, took(i), false)).last();
                    let behind = stopped.expect("ten frames").1;
                    let shown = behind.min(std::f64::consts::TAU - behind);
                    let late = if fps > 200.0 { 0.03 } else { 1e-4 };
                    assert!(shown < late, "stopped {shown} short: {what}");
                }
                true
            };
            for (fps, shorter) in frames.clone() {
                // A busy machine can hold up a tick past its own time, and the next is then dropped.
                let evenly = (0..8).any(|_| turns_evenly(fps, shorter));
                assert!(evenly, "ticks were dropped in each of 8 runs");
            }
        }
    }

    /// A lockstep headless frame draws the world as its tick left it, bit for bit.
    #[test]
    fn a_headless_frame_draws_the_tick_it_ran() {
        let mut stack = Stack::default();
        stack.push_layer(Slider::default());
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let mut stepper = Stepper::lockstep();
        for frame in 1..=5 {
            let draws = drawn(&mut stack, &mut cx, Duration::ZERO, &mut stepper);
            let jumper = if frame < 4 { 10.0 } else { 100.0 };
            let want = slider_draws(cx.world(), frame as f32, jumper, frame >= 3);
            assert_eq!(draws, want, "frame {frame}");
        }
        stack.detach(&mut cx);
    }

    #[cfg(feature = "dev")]
    #[test]
    fn the_inspector_lists_the_world_in_the_dock() {
        let mut stack = Stack::default();
        stack.push_layer(Drawer);
        stack.push_overlay(Inspector::default());
        let mut cx = Context::new(None);
        stack.attach(&mut cx).expect("loaded");
        let input = || egui::RawInput {
            screen_rect: Some(egui::Rect::from_min_size(
                egui::Pos2::ZERO,
                egui::vec2(1600.0, 1200.0),
            )),
            ..Default::default()
        };
        let mut dock = Dock::new(None, Chrome::Os, None, false, &[]);
        let mut clock = Clock::default();
        let mut stepper = Stepper::default();
        let egui = crate::egui_context();
        let mut texts = Vec::new();
        // The dock places a panel in its first frame, and draws it from the next.
        for _ in 0..3 {
            let (cx, dt, stepper) = (&mut cx, clock.start_frame(), &mut stepper);
            let ui = Some((&egui, &mut dock, input()));
            let (mut output, _) = run_frame(&mut stack, cx, dt, stepper, ui).expect("a pass");
            output.textures_delta.clear();
            let painted = crate::testing::painted(&output.shapes).into_iter();
            let shown = painted.filter_map(|shape| match shape {
                egui::Shape::Text(text) => Some(text.galley.text().to_owned()),
                _ => None,
            });
            texts = shown.collect();
        }
        for text in [
            "1 entity",
            "Nothing picked: pick an entity in the Entities panel",
        ] {
            assert!(texts.iter().any(|shown| shown == text), "{text}: {texts:?}");
        }
    }

    #[test]
    fn the_frame_after_a_pause_counts_from_its_own_start() {
        let mut clock = Clock::default();
        assert_eq!(clock.start_frame(), Duration::ZERO);
        std::thread::sleep(Duration::from_millis(1));
        assert!(clock.start_frame() > Duration::ZERO);
        std::thread::sleep(Duration::from_millis(1));
        clock.resume();
        assert_eq!(clock.start_frame(), Duration::ZERO);
        // The run's time still counts the pause.
        assert!(clock.elapsed() >= Duration::from_millis(2));
    }

    /// A server opens the level that a tick asks for, though it has no menus and runs no updates.
    #[test]
    fn a_server_opens_the_level_a_tick_asks_for() {
        struct Goes(Shared<Option<String>>);

        impl Layer for Goes {
            fn ticks(&mut self) -> Option<Ticks> {
                let seen = self.0.clone();
                Some(Ticks::each(move |world, tick| {
                    if tick.number == 2 {
                        world.open_level("scenes/next.ron");
                    }
                    *seen.borrow_mut() = world.scene().map(str::to_owned);
                }))
            }
        }

        let scratch = crate::dirs::tests::Scratch::new("server-level");
        let scenes = scratch.0.join("scenes");
        std::fs::create_dir_all(&scenes).expect("a folder");
        std::fs::write(scenes.join("next.ron"), "(\n    entities: {},\n)\n").expect("a scene");
        let seen = Shared::new(None);
        let layer = Goes(seen.clone());
        let mut app = App::new("Server").root(&scratch.0).layer(layer);
        let args = crate::args::parse_strs(&["--headless", "--frames", "40"]);
        let args = args.expect("arguments").expect("a run");
        run_server(&mut app, &args, None).expect("it ran");
        assert_eq!(seen.borrow().as_deref(), Some("scenes/next.ron"));
    }
}
