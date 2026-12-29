//! The tool API development builds serve through gg-api's protocol (ARCHITECTURE.md's Agents and
//! tools).
//!
//! It holds the calls the main loop makes. Each call is a no-op without `dev` or with `--no-api`.
//! It also holds what frames have paused for, which `ping` reports.

#[cfg(feature = "dev")]
mod handed;
#[cfg(feature = "dev")]
pub(crate) mod json;
#[cfg(feature = "dev")]
mod server;

use std::path::Path;
#[cfg(feature = "dev")]
use std::sync::atomic::AtomicU32;
use std::sync::atomic::{AtomicU8, Ordering};
use std::time::Duration;

use crate::Context;
use crate::layer::Stack;
use crate::main_loop::Stepper;
use crate::render_thread::{Render, RenderThread};

#[cfg(feature = "dev")]
pub use gg_api::FieldUse;
#[cfg(feature = "dev")]
pub(crate) use handed::Handed;
#[cfg(feature = "dev")]
pub(crate) use server::{Api, Trial, instanced};
#[cfg(feature = "dev")]
pub use server::{api_viewpoint, engine_viewpoint};

/// Builds without `dev` have no API.
#[cfg(not(feature = "dev"))]
pub(crate) enum Api {}

/// The viewport the API's clients set. [`Api`] updates it as it answers, and a frame draws with it.
///
/// Each part replaces the game's own where set. `revision` is what a published frame reports.
/// A `bare` frame ignores the viewport, `skip` included. A capture of the game's own view asks for
/// a bare frame. `captured` is the view mode a capture asks the frame for. It takes the place of
/// the viewport's, and `paths` are the most paths a pixel takes where the frame traces them. `seen`
/// is the viewpoint the last handed-off frame drew from.
#[cfg(feature = "dev")]
#[derive(Default)]
pub(crate) struct ViewportSettings {
    pub(crate) viewpoint: Option<gg_renderer::Viewpoint>,
    pub(crate) outline: Option<crate::layer::Outlining>,
    pub(crate) grid: Option<crate::grid::Plane>,
    pub(crate) colliders: Option<bool>,
    pub(crate) view_mode: Option<ViewMode>,
    /// The passes the frames leave out, empty for none.
    pub(crate) skip: Vec<gg_api::Pass>,
    /// The cap on an embedded run's frames ([`max_fps`]).
    pub(crate) max_fps: Option<std::num::NonZeroU32>,
    /// The view's render scale in place of the game's own, unless the frame is bare.
    pub(crate) render_scale: Option<f32>,
    pub(crate) revision: u64,
    pub(crate) bare: bool,
    pub(crate) captured: Option<ViewMode>,
    pub(crate) paths: Option<u32>,
    pub(crate) seen: Option<gg_renderer::Viewpoint>,
}

#[cfg(feature = "dev")]
impl ViewportSettings {
    /// The view mode the frame draws in. It's the capture's ask if any. Else it's the viewport's,
    /// unless the frame is bare.
    pub(crate) fn for_frame(&self) -> Option<ViewMode> {
        let set = self.view_mode.as_ref().filter(|_| !self.bare);
        let mut shown = self.captured.as_ref().or(set).cloned();
        if let Some(ViewMode::PathTraced { samples, .. }) = &mut shown {
            *samples = self.paths;
        }
        shown
    }

    /// Turns off each pass the viewport leaves out in `frame`, unless the frame is bare, as
    /// [`leave_out`] does.
    pub(crate) fn leave_out(&self, frame: &mut crate::render_thread::Extracted) {
        if !self.bare {
            leave_out(&self.skip, frame);
        }
    }
}

/// Turns off each pass in `skip` in `frame`, except the lights' ([`leave_out_of_lights`]). `frame` is
/// as extracted from the game's environment. See [`gg_api::Pass`].
#[cfg(feature = "dev")]
pub(crate) fn leave_out(skip: &[gg_api::Pass], frame: &mut crate::render_thread::Extracted) {
    use gg_api::Pass;
    for pass in skip {
        match pass {
            Pass::AmbientOcclusion => frame.ambient_occlusion = None,
            Pass::BounceLight => frame.bounce_light = None,
            Pass::Reflections => frame.reflections = None,
            // The frame takes its lights later (`leave_out_of_lights`).
            Pass::Shadows | Pass::Lights => {}
            Pass::Fog => frame.fog = None,
            Pass::Bloom => frame.bloom = 0.0,
            Pass::DepthOfField => frame.depth_of_field = None,
            Pass::MotionBlur => frame.motion_blur = None,
            Pass::Antialiasing => frame.antialiasing = gg_renderer::Antialiasing::None,
            Pass::ColorGrading => frame.color_grading = gg_renderer::ColorGrading::IDENTITY,
            Pass::Lens => frame.lens = gg_renderer::Lens::NONE,
            Pass::AutoExposure => frame.auto_exposure = None,
            Pass::Sky => {
                frame.sky = None;
                frame.atmosphere = None;
            }
        }
    }
}

/// Leaves the passes in `skip` that are the lights' out of a frame's `lights`, once it has them.
#[cfg(feature = "dev")]
pub(crate) fn leave_out_of_lights(
    skip: &[gg_api::Pass],
    lights: &mut Vec<gg_renderer::RenderLight>,
) {
    if skip.contains(&gg_api::Pass::Shadows) {
        for light in &mut *lights {
            light.shadow_distance = None;
        }
    }
    if skip.contains(&gg_api::Pass::Lights) {
        // A black one takes their place, because models draw unlit in a frame without lights.
        lights.clear();
        lights.push(BLACK_LIGHT);
    }
}

/// A light that keeps a frame's models lit, by nothing: a frame without lights or a sky draws them
/// unlit.
pub(crate) const BLACK_LIGHT: gg_renderer::RenderLight = gg_renderer::RenderLight {
    kind: gg_renderer::RenderLightKind::Directional,
    position: gg_core::math::Vec3::ZERO,
    direction: gg_core::math::Vec3::NEG_Z,
    color: gg_core::math::Vec3::ZERO,
    range: None,
    shadow_distance: None,
    size: 0.0,
};

/// Like [`gg_renderer::ViewMode`], with an owned image name so frames take it without allocating.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ViewMode {
    Shading(gg_renderer::Channel),
    /// Paths traced that bounce at most `bounces` times, `samples` of them a pixel, or ever more for
    /// `None`. Only the mode a frame draws in has a number ([`ViewportSettings::for_frame`]).
    PathTraced {
        samples: Option<u32>,
        bounces: u32,
    },
    Image(std::sync::Arc<str>),
}

#[cfg(feature = "dev")]
impl ViewMode {
    /// From the tool API's.
    pub(crate) fn of(view_mode: &gg_api::ViewMode) -> Self {
        use gg_api::ViewMode as Api;
        use gg_renderer::Channel;
        let channel = match view_mode {
            Api::Image(name) => return Self::Image(name.as_str().into()),
            Api::PathTraced => {
                return Self::PathTraced {
                    samples: None,
                    bounces: gg_renderer::TRACED_BOUNCES,
                };
            }
            Api::BaseColor => Channel::BaseColor,
            Api::Normal => Channel::Normal,
            Api::VertexNormal => Channel::VertexNormal,
            Api::Metallic => Channel::Metallic,
            Api::Roughness => Channel::Roughness,
            Api::Occlusion => Channel::Occlusion,
            Api::Emissive => Channel::Emissive,
            Api::SpecularColor => Channel::SpecularColor,
            Api::DirectLight => Channel::DirectLight,
            Api::SkyLight => Channel::SkyLight,
            Api::Reflection => Channel::Reflection,
            Api::DiffuseLight => Channel::DiffuseLight,
            Api::SpecularLight => Channel::SpecularLight,
            Api::BounceLight => Channel::BounceLight,
            Api::TracedReflection => Channel::TracedReflection,
            Api::ReflectionRays => Channel::ReflectionRays,
        };
        Self::Shading(channel)
    }

    /// Whether it shows paths traced, which bounce light's settling doesn't change.
    pub(crate) fn traces(view_mode: Option<&Self>) -> bool {
        matches!(view_mode, Some(Self::PathTraced { .. }))
    }

    /// As the renderer takes it.
    pub(crate) fn renderer(&self) -> gg_renderer::ViewMode<'_> {
        match self {
            Self::Shading(channel) => gg_renderer::ViewMode::Shading(*channel),
            Self::PathTraced { samples, bounces } => gg_renderer::ViewMode::PathTraced {
                samples: *samples,
                bounces: *bounces,
            },
            Self::Image(name) => gg_renderer::ViewMode::Image(name),
        }
    }
}

/// Starts serving the tool API for `app`, or returns `None` if `serve` is false or `dev` is off.
///
/// `hot` says whether the run can restart in place ([`gg_api::Session::hot`]), and why not if its
/// app names its function ([`gg_api::Session::cold`]). `log` is the JSON log's path, if any. The
/// log's last events are in gg-core's `log::EVENTS`. `player` is the peer's number in a lockstep
/// session. `project` is the project manifest's path. `system` is the machine's readings, if the
/// run reads them.
///
/// Fails with `api.start` if the API can't start, such as when its port can't be bound or its
/// session file can't be written. The run then goes on without the API and warns so. An embedded
/// run ends instead.
pub(crate) fn start(
    app: &str,
    hot: (bool, Option<&str>),
    log: Option<&Path>,
    player: Option<u8>,
    project: Option<&Path>,
    serve: bool,
    system: Option<std::sync::Arc<crate::system::Shared>>,
) -> gg_core::Result<Option<Api>> {
    #[cfg(feature = "dev")]
    if serve {
        let events = &gg_core::log::EVENTS;
        return Api::start(app, hot, log, events, player, project, system).map(Some);
    }
    let _ = (app, hot, log, player, project, serve, system);
    Ok(None)
}

/// Has the API's debugger debug `cx`'s scripts (`luau::Hosts::debug`), before the layers load them,
/// and hands `cx` the viewport the API's clients set ([`Api::hand_viewport`]).
///
/// A run calls it for each context it makes: as it starts, and as it restarts in place.
pub(crate) fn debug(api: &Option<Api>, cx: &mut Context) {
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        cx.script.hosts.debug(api.debugger());
        api.hand_viewport(cx);
    }
    let _ = (api, cx);
}

/// Runs as a frame starts, before its ticks, in a development build.
///
/// - Applies the edits the game's own Inspector made in the frame before ([`Stack::author`]).
/// - Takes the asset database (`Context::take_assets`) and the assets read again
///   (`Context::take_reloaded`), including watched `.ron` scene files
///   ([`scene_files::sync_watch`]).
/// - Applies scripts (`luau::look`) saved since, and
///   the UIs, sounds and prefabs saved to the layers' folders of them (`Context::look_folders`).
/// - Applies the files refused before that those let load (`Context::retry_refused`), so a request
///   answered in this frame finds them applied.
/// - Places the scripts' breakpoints again if they changed.
/// - Answers the waiting requests ([`Api::serve`]).
///
/// The run's first frame answers no request. Requests wait for the second frame, after the layers'
/// first update and UI ([`Api::serve_first`]). Returns whether a request asked the run to end.
///
/// [`scene_files::sync_watch`]: crate::scene_files
pub(crate) fn serve(
    api: &mut Option<Api>,
    cx: &mut Context,
    stack: &mut Stack,
    stepper: &mut Stepper,
) -> bool {
    #[cfg(feature = "dev")]
    {
        stack.author(cx);
        take_files(cx, stack);
    }
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        if !api.framed() {
            api.serve_first(cx);
            return false;
        }
        return api.serve(cx, stack, stepper);
    }
    let _ = (api, cx, stack, stepper);
    false
}

/// Applies the files saved since the last frame, as [`serve`] says.
#[cfg(feature = "dev")]
fn take_files(cx: &mut Context, stack: &mut Stack) {
    cx.take_assets();
    cx.take_reloaded(stack.records());
    crate::scene_files::sync_watch(cx, stack);
    // Before the scripts, so a script saved with a UI, sound or prefab it names finds it.
    cx.look_folders(stack.records());
    crate::luau::look(cx, stack);
    cx.retry_refused(stack.records());
    if !cx.scene.scenes.dev.reloaded.is_empty() {
        crate::scene_files::sync_watch(cx, stack);
    }
    cx.script.hosts.place();
}

/// The restart in place a `patch` asked for, with its snapshot written, for the main loop to do
/// between frames ([`Api::take_restart`]). `None` without `dev`.
#[cfg(feature = "dev")]
pub(crate) fn take_restart(api: &mut Option<Api>) -> Option<crate::restart::Restart> {
    api.as_mut()?.take_restart()
}

/// Answers the `patch` of the restart in place [`take_restart`] gave, with how it went
/// ([`Api::restarted`]).
#[cfg(feature = "dev")]
pub(crate) fn restarted(
    api: &mut Option<Api>,
    done: gg_core::Result<gg_api::Restarted>,
    ticks: u64,
) {
    if let Some(api) = api {
        api.restarted(done, ticks);
    }
}

/// Stops the playing copy of the world as an embedded run's layer asks the run to end.
///
/// A layer asks with [`Context::exit`] while a copy of the world as edited plays. The copy stops
/// like `stop` stops it, and the run goes on. So a game's Quit ends the editor's Play, like
/// Unreal's Quit Game ends Play In Editor. A [`Context::fail`] still ends the run. Returns whether
/// it stopped a copy.
pub(crate) fn stop_at_exit(
    api: &mut Option<Api>,
    cx: &mut Context,
    stack: &mut Stack,
    stepper: &mut Stepper,
) -> bool {
    #[cfg(feature = "dev")]
    if let Some(api) = api
        && cx.dev.edited.is_some()
        && cx.take_back_exit()
    {
        api.stop(cx, stack, stepper);
        return true;
    }
    let _ = (api, cx, stack, stepper);
    false
}

/// Like [`serve`], between frames while they pause. Requests that need frames fail with
/// `api.paused`.
pub(crate) fn serve_paused(
    api: &mut Option<Api>,
    cx: &mut Context,
    stack: &mut Stack,
    stepper: &mut Stepper,
) -> bool {
    #[cfg(feature = "dev")]
    take_files(cx, stack);
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        return api.serve_paused(cx, stack, stepper);
    }
    let _ = (api, cx, stack, stepper);
    false
}

/// Answers each waiting `assets` as frames pause, such as when the window is minimized.
///
/// The answers come from the database the watching thread last sent. A fresh look would wait for
/// the next request.
pub(crate) fn frames_paused(api: &mut Option<Api>, cx: &mut Context) {
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        cx.take_assets();
        api.frames_paused(cx);
    }
    let _ = (api, cx);
}

/// Runs with the renderer back from a frame ([`Api::frame_back`]).
///
/// It takes the view the renderer read back, and answers the picks whose answers came back. The
/// next frame shows the world after `stepper`'s ticks, as `stepper` runs. It has that frame read
/// its view back if captures wait or a client has the view published.
pub(crate) fn frame_back<R: Render>(
    api: &mut Option<Api>,
    render: &mut RenderThread<R>,
    cx: &Context,
    stepper: &Stepper,
) {
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        api.frame_back(render.frame_mut(), cx, stepper);
    }
    let _ = (api, render, cx, stepper);
}

/// The size the view's client asks frames to be while it's published, if it fits in the client's
/// memory. An embedded run renders at it. Call with the renderer back from a frame.
pub(crate) fn asked<R: Render>(render: &RenderThread<R>) -> Option<[u32; 2]> {
    #[cfg(feature = "dev")]
    if let Some(publish) = &render.frame().dev.publish {
        return publish.writer.asked();
    }
    let _ = render;
    None
}

/// The client's pixels per point while the view is published, if the client says. An embedded run
/// sizes what it draws in points by it ([`Context::scale`]). Call with the renderer back from a
/// frame.
pub(crate) fn scale<R: Render>(render: &RenderThread<R>) -> Option<f32> {
    #[cfg(feature = "dev")]
    if let Some(publish) = &render.frame().dev.publish {
        return publish.writer.scale();
    }
    let _ = render;
    None
}

/// How long an embedded run waits for its client to take a frame before running on. Ticks keep
/// time while the client takes no frame, such as when its window is minimized.
#[cfg(feature = "dev")]
pub(crate) const PACED: Duration = Duration::from_millis(100);

/// The frame's number as the client will take it, before the frame's handed off while the view is
/// published.
///
/// [`pace`] waits for this number. It's `None` for an unpublished frame, such as a capture of the
/// game's own view.
pub(crate) fn handing(api: &Option<Api>) -> Option<u64> {
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        return api.handing();
    }
    let _ = api;
    None
}

/// Once frame `handed` ([`handing`]) is handed off, waits up to [`PACED`] for the client to take
/// the frame before it. Returns how long it waited.
///
/// So the game runs one frame ahead of its client ([`gg_api::view::Pacer`]): it makes a frame while
/// the client holds the one before. The render thread publishes each frame once the client has
/// taken the one before, so the game renders no frame the client skips.
pub(crate) fn pace(api: &Option<Api>, handed: u64) -> Duration {
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        return api.pace(handed, PACED);
    }
    let _ = (api, handed);
    Duration::ZERO
}

/// The most frames a second a client's viewport caps the run at
/// ([`gg_api::ViewportSettings::max_fps`]). `None` means uncapped.
pub(crate) fn max_fps(cx: &Context) -> Option<std::num::NonZeroU32> {
    #[cfg(feature = "dev")]
    return cx.dev.viewport.max_fps;
    #[cfg(not(feature = "dev"))]
    {
        let _ = cx;
        None
    }
}

/// While the simulation is paused or stopped with nothing asked of the frames, waits for a request
/// for at most a tick's time, so a headless run doesn't spin at the GPU's speed.
pub(crate) fn idle(api: &mut Option<Api>, stepper: &Stepper) {
    #[cfg(feature = "dev")]
    if let Some(api) = api
        && api.is_idle(stepper)
    {
        api.wait(crate::Tick::DT);
    }
    let _ = (api, stepper);
}

/// Has `wake` wake the main loop as each request comes, so it answers them while frames pause.
pub(crate) fn set_waker(api: &mut Option<Api>, wake: impl Fn() + Send + 'static) {
    #[cfg(feature = "dev")]
    if let Some(api) = api {
        api.set_waker(Box::new(wake));
        return;
    }
    let _ = (api, wake);
}

/// What frames have paused for: 0 for nothing, else a [`Waiting`].
///
/// `ping` reads it from the connections' threads while the main thread waits. A process runs one
/// app at a time.
static WAITING: AtomicU8 = AtomicU8::new(0);

/// What frames pause for that's the user's doing, rather than a hang.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Waiting {
    /// The main window has no area.
    Minimized = 1,
    /// A file dialog is open (development builds only).
    #[cfg(feature = "dev")]
    Dialog = 2,
    /// The window menu is open, such as when the UI's title bar opens it. Windows runs that menu
    /// in its own loop (development builds only).
    #[cfg(feature = "dev")]
    Menu = 3,
}

impl Waiting {
    #[cfg(feature = "dev")]
    fn now() -> Option<Self> {
        match WAITING.load(Ordering::Relaxed) {
            1 => Some(Self::Minimized),
            2 => Some(Self::Dialog),
            3 => Some(Self::Menu),
            _ => None,
        }
    }

    /// The name `ping` gives.
    #[cfg(feature = "dev")]
    fn name(self) -> &'static str {
        match self {
            Self::Minimized => "minimized",
            Self::Dialog => "dialog",
            Self::Menu => "menu",
        }
    }
}

/// How many loads are under way, on any thread. `ping` says `loading` while no [`Waiting`] holds.
#[cfg(feature = "dev")]
static LOADS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Says the game loads until the result drops: a scene file or an asset a layer adds, a scene's
/// assets, or the render thread's uploads of new ones, which a development build can take seconds
/// over. `ping` says `loading`, and `gg run` gives the game longer before it has hung.
#[cfg(feature = "dev")]
pub(crate) fn loading() -> Loads {
    LOADS.fetch_add(1, Ordering::Relaxed);
    Loads(())
}

/// Whether a load is under way ([`loading`]).
#[cfg(feature = "dev")]
pub(crate) fn loads() -> bool {
    LOADS.load(Ordering::Relaxed) > 0
}

/// [`loading`]'s guard.
#[cfg(feature = "dev")]
pub(crate) struct Loads(());

#[cfg(feature = "dev")]
impl Drop for Loads {
    fn drop(&mut self) {
        LOADS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Says frames have paused for `waiting` until the result drops. The drop restores the previous
/// value.
pub(crate) fn waiting(waiting: Waiting) -> Waited {
    Waited(WAITING.swap(waiting as u8, Ordering::Relaxed))
}

/// [`waiting`]'s guard.
pub(crate) struct Waited(u8);

impl Drop for Waited {
    fn drop(&mut self) {
        WAITING.store(self.0, Ordering::Relaxed);
    }
}

/// How many scripts wait at a stop, on any thread. A stop holds its thread's frames.
#[cfg(feature = "dev")]
static STOPS: AtomicU32 = AtomicU32::new(0);

/// Says a script waits at a stop until the result drops.
///
/// `ping` reads the debugger itself. Only [`script_waits`] reads this, for links' threads and the
/// watchdog's.
#[cfg(feature = "dev")]
pub(crate) fn script_stopped() -> Stopped {
    STOPS.fetch_add(1, Ordering::Relaxed);
    Stopped(())
}

/// [`script_stopped`]'s guard.
#[cfg(feature = "dev")]
pub(crate) struct Stopped(());

#[cfg(feature = "dev")]
impl Drop for Stopped {
    fn drop(&mut self) {
        STOPS.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Whether frames have stopped for what isn't a hang, as `ping` tells one from the other.
///
/// That is the user ([`Waiting`]), or in a development build a script waiting at a stop or a load.
/// A session's links say the run is there while its frames count on or this holds (`net`'s link).
/// So a minimized window doesn't count: a session's frames go on in one, and can hang there.
pub(crate) fn frames_held() -> bool {
    #[cfg(feature = "dev")]
    let loads = loads();
    #[cfg(not(feature = "dev"))]
    let loads = false;
    let waiting = WAITING.load(Ordering::Relaxed);
    (waiting != 0 && waiting != Waiting::Minimized as u8) || script_waits() || loads
}

/// Whether a script waits at a debugger's stop, which only a development build has.
pub(crate) fn script_waits() -> bool {
    #[cfg(feature = "dev")]
    return STOPS.load(Ordering::Relaxed) > 0;
    #[cfg(not(feature = "dev"))]
    false
}
