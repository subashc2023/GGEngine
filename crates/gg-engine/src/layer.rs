//! The layer stack: how an app's code, and the engine's tools, plug into the main loop.

mod adds;
#[cfg(feature = "dev")]
mod catalog;
mod cell_stream;
mod display;
mod folders;
mod frame;
mod here;
#[cfg(feature = "dev")]
mod kept;
mod named;
mod queued;
mod ray;
#[cfg(feature = "dev")]
mod reload;
mod run;
mod sound;
mod stack;
#[cfg(feature = "dev")]
mod through;
mod tick_thread;
mod ticks;
mod uis;
mod window;
mod world;

#[cfg(feature = "dev")]
pub(crate) use adds::cells_beside;
#[cfg(all(test, feature = "dev"))]
pub(crate) use adds::model_types;
pub use folders::UiFolder;
#[cfg(feature = "dev")]
pub(crate) use kept::{Keeper, KeptScene};
pub(crate) use queued::PLAYER_INPUT;
#[cfg(feature = "dev")]
pub(crate) use stack::Offered;
#[cfg(feature = "dev")]
pub(crate) use stack::ROLLBACK_RESTART;
pub(crate) use stack::Stack;
#[cfg(feature = "dev")]
pub(crate) use through::Passed;
pub(crate) use ticks::Share;
pub use ticks::{Queue, Queued, Ticker, Ticks};
pub(crate) use window::refresh_rate;
pub(crate) use window::toggles_mode;
pub use window::{Monitor, Window, WindowMode};

#[cfg(feature = "dev")]
use std::any::type_name;
#[cfg(feature = "dev")]
use std::collections::HashMap;
use std::fmt;
use std::num::NonZeroU32;
use std::ops::ControlFlow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use gg_core::Result;
use gg_core::math::{DVec3, Vec2, Vec4};
#[cfg(doc)]
use gg_renderer::MAX_PICKS;
use gg_renderer::{
    Antialiasing, Draws, Materials, Meshes, Scene, Shaders, Streaming, Textures, Viewpoint,
    Viewport,
};

#[cfg(doc)]
use crate::App;
#[cfg(feature = "dev")]
use crate::DevUi;
use crate::args::Conditions;
#[cfg(feature = "dev")]
use crate::asset_watch::AssetWatch;
#[cfg(doc)]
use crate::assets;
use crate::assets::{Assets, Loaded};
use crate::audio::Audio;
use crate::camera::{self, Tie};
use crate::canvas;
use crate::cells::CellRun;
use crate::draw::Scratch;
use crate::edits::Authors;
use crate::environment::{self, Environment};
use crate::font::Fonts;
use crate::game_ui;
#[cfg(doc)]
use crate::game_ui::GameUi;
#[cfg(feature = "dev")]
use crate::hot_reload::HotReload;
use crate::interpolation::Past;
use crate::light;
use crate::loader::Loader;
use crate::net::{Build, Session, SessionStatus};
use crate::opaque::OpaqueMeshes;
use crate::pace::Pace;
use crate::package::Files;
use crate::perf::Perf;
use crate::placed::Placements;
use crate::reflect::{Reflect, Value};
use crate::render_thread::LampsWait;
use crate::scene_files::SceneFiles;
#[cfg(feature = "dev")]
use crate::scene_files::{self, SceneFile};
use crate::state::Store;
use crate::{Controls, Entity, EntityId, Event, Input, Tick, World};

/// A part of an app that the main loop drives.
///
/// | When | Called |
/// |---|---|
/// | The run starts, bottom up | [`load`], then [`attach`] or [`try_attach`], or [`restored`] from a snapshot, then [`ticks`] |
/// | Each input event, top down | [`event`] |
/// | Each frame | [`update`], then [`dev_ui`] in a build with `dev` |
/// | The run ends, top down | [`detach`] |
/// | The run starts, an action is bound since, or the tool API asks | [`actions`] |
///
/// Every method defaults to nothing. Keeping `dev_ui`'s default also tells the engine the layer
/// draws no UI.
///
/// A layer is the frame's half of a part of an app. Its tick's half is a [`Ticker`], which the
/// layer hands over as the run starts ([`ticks`]). The ticker ticks 64 times a second at any frame
/// rate. The world changes only as layers attach and detach, and at the tickers' ticks. Otherwise a
/// layer reads the world and queues commands, data of its own, on a [`Queue`] for its ticker's
/// next tick to apply. A tick changes the world only through its commands and systems, so a
/// recording of the commands replays the run. A run restored from a snapshot (`--restore`), as
/// after a crash or rebuild, goes on where it was.
///
/// In a development build the engine calls each method through subsecond's `HotFn`, and each of
/// the ticker's too. A patch from `gg run` applies between ticks. It reaches the method and what
/// the method calls directly, such as the systems and scripts a tick runs. What the method calls
/// through a trait object or the game's own function pointer waits for the next rebuild. A patch
/// that changes the layer's or the ticker's fields comes with a restart in place ([`App::hot`]):
/// the layers detach and drop, and the app's function builds them again with the patch's code.
///
/// [`load`]: Self::load
/// [`attach`]: Self::attach
/// [`try_attach`]: Self::try_attach
/// [`restored`]: Self::restored
/// [`ticks`]: Self::ticks
/// [`event`]: Self::event
/// [`update`]: Self::update
/// [`dev_ui`]: Self::dev_ui
/// [`detach`]: Self::detach
/// [`actions`]: Self::actions
pub trait Layer {
    /// Called once at start, before any layer attaches, in a restored run too.
    ///
    /// Makes what the layer draws with (textures, meshes, shaders) and registers its world's
    /// component types. A restored run needs the types as much as a fresh one. Spawns nothing,
    /// because a restored world comes from the snapshot: a layer that spawns here panics.
    ///
    /// An `Err` is for what the layer can't run without. It ends the run before any layer attaches
    /// or is restored. The layers above don't load. The run logs the error by its code, last, and
    /// its status is 1. So:
    ///
    /// - a run fresh or from a snapshot, windowed, headless or a server, ends as it starts;
    /// - `gg run` reports it `crashed` and waits for a rebuild, as for a crash before a snapshot.
    ///   So does the editor's game, which `gg run` runs embedded;
    /// - a replay (`--replay`) ends with it.
    fn load(&mut self, _cx: &mut Context) -> Result<()> {
        Ok(())
    }

    /// Builds the world the simulation starts from.
    ///
    /// Called once at start, after every layer has loaded, before the first tick and update. A
    /// layer whose building can fail, such as by loading its start scene, writes
    /// [`try_attach`](Self::try_attach) instead.
    fn attach(&mut self, _cx: &mut Context) {}

    /// Like [`attach`](Self::attach), for a layer whose building can fail:
    /// `cx.load_start_scene()?; Ok(())`.
    ///
    /// The engine calls this method, and its default calls `attach`. So a layer writes one of the
    /// two. An `Err` fails the run like [`Context::fail`]: the run logs the error by its code, and
    /// its status is 1. The layers above still attach, and the layers detach as the run ends.
    fn try_attach(&mut self, cx: &mut Context) -> Result<()> {
        self.attach(cx);
        Ok(())
    }

    /// Called instead of [`attach`](Self::attach) when a restored run starts.
    ///
    /// It runs once every layer has loaded and the world is back as it was. Also called when:
    ///
    /// - the tool API's `stop` brings back the world as edited, each layer's queue emptied first;
    /// - the tool API's `scene new` and `scene open` renew the world, each layer's queue kept;
    /// - a lockstep joiner's world gives way to its host's.
    ///
    /// The layer picks up from the world, such as the values its panels show, and queues what its
    /// ticks need, such as letting go of what was held. The world changes only at ticks from here.
    fn restored(&mut self, _cx: &mut Context) {}

    /// Called once as the app ends, after the last tick.
    fn detach(&mut self, _cx: &mut Context) {}

    /// The layer's ticker: what it runs at each tick, apart from its frames.
    ///
    /// Called once as the run starts, after every layer has attached or picked up from a
    /// snapshot, and again after a restart in place. The ticker holds what the layer's ticks need,
    /// such as its scripts and its [`Queue`]'s [`Queued`] end. `None`, the default, is for a layer
    /// that changes nothing at ticks.
    fn ticks(&mut self) -> Option<Ticks> {
        None
    }

    /// The layer's controls, as [`Actions::controls`](crate::Actions::controls) gives them.
    ///
    /// They are its actions' bindings, what each does, and the controls it reads apart from them.
    /// A player sees and rebinds the actions on a controls screen ([`Context::bound_actions`]). The
    /// tool API's `actions` lists them all, so an agent learns the game's controls without reading
    /// its code. The tool API's `input` presses an action by name through them. The default is
    /// none.
    fn actions(&self) -> Controls {
        Controls::default()
    }

    /// Called every frame, with the time since the last frame.
    ///
    /// The time is zero for the first frame, and for the first after frames pause (a minimized
    /// window, an open file dialog). So a pause isn't one long frame. In a session, a minimized
    /// window's updates go on ([`Event::Minimized`]). It is for what's presented, such as the
    /// viewpoint, rather than the world, which changes at ticks.
    fn update(&mut self, _cx: &mut Context, _dt: Duration) {}

    /// Called for each event the layers above didn't handle.
    ///
    /// `Break` handles the event, so the layers below don't see it. Some events reach every layer,
    /// so none is left holding what it saw pressed: a key or button release, a gamepad stick or
    /// trigger back at rest, and the loss of focus. A stick or trigger that a layer handles away
    /// from rest reaches the layers below it at rest. So a menu's stick leaves the game below it
    /// still.
    fn event(&mut self, _cx: &mut Context, _event: &Event<'_>) -> ControlFlow<()> {
        ControlFlow::Continue(())
    }

    /// Called every frame, after the updates, to draw UI: dockable panels and anything else egui
    /// draws.
    ///
    /// Some apps run without egui from their second frame: those whose layers all keep this
    /// default, with OS-framed windows and no [view panel](crate::App::view_panel). Their frames
    /// neither collect egui's input nor tessellate an empty UI.
    ///
    /// Only a build with `dev` has this method, [`DevUi`] and egui. So a game that ships puts its
    /// own `dev_ui` behind its own `dev` feature: `#[cfg(feature = "dev")]`.
    #[cfg(feature = "dev")]
    fn dev_ui(&mut self, _cx: &mut Context, ui: &mut DevUi<'_>) {
        ui.default_dev_ui(type_name::<Self>());
    }
}

/// A layer's type-erased queue of commands, from [`Ticker::commands`].
///
/// The commands are the game's own inputs to its ticks, which recordings, replays and session peers
/// carry. It is not a buffer of deferred world edits like Bevy's `Commands`.
///
/// The engine reads it each tick to record, and fills it to replay, each command as a reflection
/// [`Value`]. A `Vec` of a [`Reflect`] type, such as an enum that derives it, is a queue.
pub trait Commands {
    /// How many are queued.
    fn len(&self) -> usize;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Command `i`, the first queued first, as a value.
    fn value(&self, i: usize) -> Value;

    /// Queues the command `value` makes, after those queued.
    ///
    /// Fails like [`Reflect::from_value`] if it makes none.
    fn push(&mut self, value: &Value) -> Result<()>;

    /// Checks that [`push`](Self::push) would queue the command `value` makes, without queuing it.
    ///
    /// A recording checks each command it records, so it holds none its replay would refuse. The
    /// default checks nothing. It is for a queue whose `push` takes every value its
    /// [`value`](Self::value) gives.
    ///
    /// Fails as `push` would.
    fn check(&self, value: &Value) -> Result<()> {
        let _ = value;
        Ok(())
    }

    /// Whether the commands are edits of the world, kept in a log their layer undoes through.
    ///
    /// A rollback session (`--rollback`) applies edits only at a tick it has both peers' inputs
    /// for, like edits from outside the layers. So each edit applies once: what applies the edits
    /// logs them, and a tick run again would log them again. The default, `false`, is a game's. A
    /// game's ticks go only by the world, the tick and their commands, and may run again.
    fn edits(&self) -> bool {
        false
    }

    /// Takes in the commands the layer pushed since the last tick, as each tick starts, before
    /// anything reads the queue.
    ///
    /// A [`Queued`]'s layer pushes from its frames while ticks run on their own thread. The
    /// default does nothing, for a queue that only the engine fills.
    fn receive(&mut self) {}

    /// Queues the tick's share of the motion the layer looks by ([`Queue::look`]): all that earlier
    /// frames left, and `part`, from 0 to 1, of what's left of the latest frame's.
    ///
    /// The default does nothing, for a queue that takes no motion.
    fn share(&mut self, _part: f32) {}

    /// The motion the layer looks by that the latest tick took, and that no tick has yet.
    fn motion(&self) -> LookMotion {
        LookMotion::default()
    }

    /// Empties the queue.
    fn clear(&mut self);
}

impl<C: Reflect> Commands for Vec<C> {
    fn len(&self) -> usize {
        Vec::len(self)
    }

    fn value(&self, i: usize) -> Value {
        self[i].to_value()
    }

    fn push(&mut self, value: &Value) -> Result<()> {
        Vec::push(self, C::from_value(value)?);
        Ok(())
    }

    /// Fails, saying where, for a command that holds something opaque: no value makes it.
    fn check(&self, value: &Value) -> Result<()> {
        C::from_value(value).map(drop)
    }

    fn clear(&mut self) {
        Vec::clear(self);
    }
}

/// The mouse's motion a layer looks by, as [`Commands::motion`] gives it: right and down.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct LookMotion {
    /// What the latest tick took.
    pub ticked: Vec2,
    /// What no tick has taken yet.
    pub waiting: Vec2,
}

/// A ticket [`Context::pick`] gives.
///
/// The pick's answer in [`Context::picked`] carries the ticket back. A later pick's ticket is
/// greater.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pick(pub(crate) u64);

/// What's still on its way to the GPU: [`Context::loading`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Loading {
    /// The textures whose images are decoding off the main thread.
    ///
    /// They show stand-ins until decoded and streamed.
    pub decoding: u32,
    /// The glyphs that the last frame's texts waited for, which baked as it was handed off.
    ///
    /// A text missing a glyph draws nothing until all its glyphs are baked.
    pub glyphs: u32,
    /// What the renderer was still streaming to the GPU after the last frame it handed back, the
    /// bytes left to copy, and the pipelines that other shaders stood in for in it.
    pub streaming: Streaming,
}

impl Loading {
    /// Whether nothing is on its way.
    ///
    /// Nothing is on its way when no image is decoding, the last frame's texts waited for no
    /// glyph, and the renderer's last handed-back frame drew every texture and mesh added before it,
    /// each material by its own shader. Later additions count once a frame has taken them, but images
    /// count as they decode.
    pub fn is_empty(&self) -> bool {
        self.decoding == 0 && self.glyphs == 0 && self.streaming.is_empty()
    }
}

/// Where a frame's viewpoint came from: a layer, the tool API's viewport, the world's primary
/// camera by ID, or none.
///
/// Each viewpoint the viewport sets is a jump. A frame whose source or projection kind differs from
/// the previous frame's is cut to, as [`gg_renderer::RenderData::cut`] says.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Seer {
    Layer,
    #[cfg(feature = "dev")]
    Viewport(Viewpoint),
    Camera(EntityId),
    Default,
}

impl fmt::Display for Seer {
    /// Names a frame's viewpoint in a diagnostic.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Layer => f.write_str("a layer's viewpoint"),
            #[cfg(feature = "dev")]
            Self::Viewport(_) => f.write_str("the viewport's viewpoint"),
            Self::Camera(id) => write!(f, "camera {id}"),
            Self::Default => f.write_str("the default viewpoint"),
        }
    }
}

/// Entities to outline in the view, with everything under each, in a color and width.
///
/// The viewport's outline sets it. A frame turns it into the renderer's outline of IDs. It is kept
/// as the viewport sets it, so frames don't rebuild it.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Outlining {
    pub(crate) ids: Vec<EntityId>,
    pub(crate) color: Vec4,
    pub(crate) width: f32,
}

/// What layers can see and change of the running app.
pub struct Context {
    // Apart from the world, the state is in parts by concern, so a function can borrow one part
    // while another is borrowed. Layers reach them only through the methods, which keep their
    // invariants.
    /// Changes only as the layers attach and detach, and at ticks
    /// ([`world_mut`](Self::world_mut)).
    world: World,
    /// The run's course: whether the layers have attached, how the run ends, and what it keeps for
    /// the user.
    pub(crate) run: RunPart,
    /// Where the run reads its files from, and the assets the layers added.
    pub(crate) project: ProjectPart,
    /// What the run puts out: its window and how it presents, its sound, and the clipboard.
    pub(crate) output: OutputPart,
    /// The player's input: what they hold and press, their devices, pointer and bindings.
    pub(crate) player: PlayerPart,
    /// The game's UIs, and the front end's menus with the player's settings.
    pub(crate) ui: UiPart,
    /// How the game's view renders and where it sees from.
    pub(crate) view: ViewPart,
    /// What the layers drew and asked this frame, and how long frames take.
    pub(crate) frame: FramePart,
    /// What the layers made to draw with, for the renderer to take.
    pub(crate) gpu: GpuPart,
    /// What drawing the world keeps between frames.
    pub(crate) drawing: DrawingPart,
    /// The world's scene files, the edits of it from outside the layers, and its cells.
    pub(crate) scene: ScenePart,
    /// The scripts' hosts and the run's mods.
    pub(crate) script: ScriptPart,
    /// The networked session the run takes part in, if any.
    pub(crate) session: SessionPart,
    /// What a development build keeps for its tools. A build without `dev` keeps nothing.
    pub(crate) dev: Dev,
}

/// A [`Context`]'s part: the run's course, and what it keeps for the user.
#[derive(Default)]
pub(crate) struct RunPart {
    /// Set from when the layers have attached until they detach. Meanwhile the world changes only
    /// at ticks.
    attached: bool,
    /// Set while a batch of ticks has the world on the tick thread. Meanwhile the context's world
    /// is a copy to draw, or an empty world, and nothing may change it.
    pub(crate) lent: bool,
    exiting: bool,
    failed: bool,
    /// When the engine started, until the run logs `engine.loaded`: see
    /// [`take_loaded`](Context::take_loaded).
    ///
    /// `None` after that, and in a test's or replay's context, which logs no `engine.loaded`.
    pub(crate) load_started: Option<Instant>,
    /// Whether the simulation is stopped, as the editor's world as edited is: fog then neither
    /// draws nor hides.
    stopped: bool,
    /// See [`read_state`](Context::read_state). Only a windowed run has one.
    state: Option<Store>,
    /// What ticks asked of the run that rollback may still take back, each with its tick, in order
    /// ([`Context::follow_asks_of`]).
    unsure: Vec<sound::Pending>,
    told_unsaved: bool,
}

/// A [`Context`]'s part: where the run reads its files from, and the assets the layers added.
pub(crate) struct ProjectPart {
    /// What the added assets' files are named from: [`App::root`].
    ///
    /// [`App::root`]: crate::App::root
    pub(crate) root: Option<PathBuf>,
    /// Where the files under the root are read: the game's package if the run reads one, or the
    /// disk. See [`App::project`].
    pub(crate) files: Files,
    /// The project's start scene, which [`load_start_scene`](Context::load_start_scene) loads. See
    /// [`App::project`].
    ///
    /// [`App::project`]: crate::App::project
    pub(crate) start: Option<PathBuf>,
    /// The project's theme, by its path from the asset root, which the UIs draw by unless a layer
    /// sets another. See [`App::project`].
    ///
    /// [`App::project`]: crate::App::project
    pub(crate) theme: Option<String>,
    /// The project's fallback fonts, by their paths from the asset root, which the run's start
    /// loads ([`add_fallback_fonts`](Context::add_fallback_fonts)).
    pub(crate) fallback_fonts: Vec<String>,
    /// The assets the layers added: the world's assets.
    ///
    /// A world a layer puts in the world's place takes them again
    /// ([`share_assets`](Context::share_assets)).
    assets: Arc<Assets>,
    /// The assets the layers added, by the file each resolves to.
    ///
    /// A second add of that file, by any path, gives the same asset.
    loaded: Loaded,
    /// The names of assets that [`load_scene_file`](Context::load_scene_file) couldn't load, so it
    /// refused their scene.
    ///
    /// A recording writes them, and its replay refuses them again in `load_scene_file` instead of
    /// standing in. So the replay's scene fails to load where its run's did.
    pub(crate) refused: Vec<Arc<str>>,
    /// The stand-ins whose warnings wait, while a restart takes its snapshot's notes again
    /// ([`load_restored_alone`](Context::load_restored_alone)).
    stood_in: Option<Vec<named::StandIn>>,
}

/// A [`Context`]'s part: what the run puts out, its window and how it presents, its sound, and the
/// clipboard.
#[derive(Default)]
pub(crate) struct OutputPart {
    window: Option<Window>,
    /// Whether a windowed run presents at the display's refresh rate.
    ///
    /// `--vsync` or the title bar's settings' Match monitor set it. The window hands it to the
    /// renderer each frame.
    vsync: bool,
    max_fps: Option<NonZeroU32>,
    /// The window's monitor's refresh rate, in whole frames a second, if the system says.
    pub(crate) refresh_rate: Option<NonZeroU32>,
    audio: Audio,
    pub(crate) copied: Option<String>,
}

/// A [`Context`]'s part: the player's input, what they hold and press, their devices, pointer and
/// bindings.
#[derive(Default)]
pub(crate) struct PlayerPart {
    input: Input,
    cursor_grabbed: bool,
    /// The player's own input settings, and the device they last used. None reaches the world.
    pub(crate) bindings: crate::actions::PlayerBindings,
    pub(crate) devices: crate::input_device::Devices,
    /// What the player's gamepad is to do. It doesn't reach the world either.
    pub(crate) rumbles: crate::rumble::Rumbles,
    pub(crate) pointers: crate::pointer::Pointers,
    /// What players did since the last tick, for the next (queued.rs).
    ///
    /// The layer stack carries it like a layer's queue.
    pub(crate) queued: Vec<crate::player_input::PlayerInput>,
    /// The pointer's point in the world that the layers last heard ([`Event::Pointed`]), so it's
    /// sent only as it changes. `None` sends the next.
    pub(crate) pointed: Option<gg_core::math::Vec2>,
}

/// A [`Context`]'s part: the game's UIs, and the front end's menus with the player's settings.
#[derive(Default)]
pub(crate) struct UiPart {
    /// What the engine's front end asks of the run, and the player's settings.
    pub(crate) front: crate::front_end::Front,
    uis: game_ui::Uis,
}

/// A [`Context`]'s part: how the game's view renders and where it sees from.
pub(crate) struct ViewPart {
    clear_color: [f32; 4],
    /// Set in place of the world's environment's antialiasing: see
    /// [`set_antialiasing`](Context::set_antialiasing).
    antialiasing: Option<Antialiasing>,
    /// See [`set_render_scale`](Context::set_render_scale).
    render_scale: f32,
    /// See [`set_display_output`](Context::set_display_output).
    display: display::Display,
    /// Set by a layer for this frame, in place of the world's camera.
    viewpoint: Option<Viewpoint>,
    origin: DVec3,
    /// Where the last handed-off frame's viewpoint came from, and whether it was perspective.
    ///
    /// Together they tell whether the next frame is cut to.
    seer: Option<(Seer, bool)>,
    /// See [`cut_camera`](Context::cut_camera). Taken by the next frame handed off.
    camera_cut: bool,
    /// Whether frames went unseen since the last handed off ([`Context::forget_frame`]).
    went_unseen: bool,
    /// The view's projection in the last frame of its source whose projection could project.
    ///
    /// Also whether this streak of frames whose projection can't project has warned. See
    /// [`camera::checked`].
    projection: camera::Projected<Seer>,
    /// Whether the fog's current streak of non-finite frames has warned.
    fog_warned: bool,
    /// Whether the image sky's current streak of non-finite frames has warned.
    sky_warned: bool,
    /// Where the game's view was in the last handed-off frame, while it had an area.
    area: Option<Viewport>,
    /// The viewpoint the last handed-off frame drew from, once one has.
    drawn: Option<Viewpoint>,
    /// Whether the world's colliders' outlines draw, over the rest.
    colliders: bool,
    /// Whether the world's navmesh and its agents' paths draw, over the rest.
    navmesh: bool,
    /// Whether the world's hitboxes draw, over the rest.
    hitboxes: bool,
}

impl Default for ViewPart {
    fn default() -> Self {
        Self {
            clear_color: [0.02, 0.02, 0.02, 1.0],
            antialiasing: None,
            render_scale: 1.0,
            display: display::Display::default(),
            viewpoint: None,
            origin: DVec3::ZERO,
            seer: None,
            camera_cut: false,
            went_unseen: false,
            projection: camera::Projected::default(),
            fog_warned: false,
            sky_warned: false,
            area: None,
            drawn: None,
            colliders: false,
            navmesh: false,
            hitboxes: false,
        }
    }
}

/// A [`Context`]'s part: what the layers drew and asked this frame, and how long frames take.
#[derive(Default)]
pub(crate) struct FramePart {
    /// What to draw this frame.
    draws: Draws,
    /// What to draw this frame over the rest, after the world: lines.
    over: Draws,
    /// What the layers drew on the canvas this frame, over everything.
    canvas: canvas::Drawn,
    /// The color and width a layer outlines `outline_root` in this frame.
    outline: Option<(Vec4, f32)>,
    /// The entity a layer outlines: at most one, in a list so frames don't allocate.
    outline_root: Vec<EntityId>,
    /// Scratch for walking the outlined subtrees, so frames don't allocate.
    outline_walk: Vec<Entity>,
    /// Whether a layer made all that was drawn so far black this frame, so nobody sees the view.
    dark: bool,
    /// The pixels the view shows in place of what's drawn, in three fields.
    ///
    /// - `shown`: their size, while the view shows any.
    /// - `shown_bytes`: the bytes [`show_pixels`](Context::show_pixels) last wrote, which the next
    ///   handed-off frame takes.
    /// - `shown_new`: whether the bytes are new since a frame was.
    /// - `shown_placed`: where they show and how large, as
    ///   [`place_pixels`](Context::place_pixels) last said. `None` shows them a pixel each from the
    ///   view's top left.
    shown: Option<[u32; 2]>,
    shown_bytes: Vec<u8>,
    shown_new: bool,
    shown_placed: Option<([i32; 2], [u32; 2])>,
    /// The number of the next pick's ticket.
    tickets: u64,
    /// The picks asked this frame, at most [`MAX_PICKS`], each with where, in the main window's
    /// pixels.
    picks: Vec<(Pick, [f64; 2])>,
    /// Picks the last handed-off frame asked outside the view.
    ///
    /// No frame reads them, so they are answered `None` with the next answers.
    unseen: Vec<Pick>,
    /// The answers that came back with the frame last taken back.
    picked: Vec<(Pick, Option<EntityId>)>,
    /// Measured by the main loop, shown by [`PerfPanel`](crate::PerfPanel).
    pub(crate) perf: Perf,
    /// Told by the main loop how long each frame's parts take.
    pub(crate) pace: Pace,
    /// Set once a layer has shown something that paused the frames, such as a file dialog.
    ///
    /// It stays set until the main loop takes it to restart its clock, so no frame counts the
    /// pause.
    pub(crate) paused: bool,
}

/// A [`Context`]'s part: what the layers made to draw with, for the renderer to take.
pub(crate) struct GpuPart {
    meshes: Meshes,
    shaders: Shaders,
    textures: Textures,
    materials: Materials,
    /// Decodes the textures' images, off the main thread in a run's context.
    loader: Loader,
    /// What the renderer was streaming after the last frame it handed back.
    pub(crate) streamed: Streaming,
    /// Whether bounce light or lamps' shadows were still settling in that frame.
    pub(crate) light_settling: bool,
    pub(crate) lamps_wait: LampsWait,
    /// The game's view's exposure value as its auto exposure adapted it, in the last frame the
    /// renderer handed back. A snapshot keeps it.
    pub(crate) adapted: Option<f32>,
    /// A restored run's exposure value for the game's view to adapt anew from, until a frame
    /// takes it to the renderer.
    pub(crate) adapt_from: Option<f32>,
    fonts: Fonts,
}

impl Default for GpuPart {
    fn default() -> Self {
        let mut textures = Textures::default();
        let fonts = Fonts::new(&mut textures);
        Self {
            meshes: Meshes::default(),
            shaders: Shaders::default(),
            textures,
            materials: Materials::default(),
            // Decodes on the calling thread, for a test or replay, because those draw nothing.
            loader: Loader::undrawn(),
            streamed: Streaming::default(),
            light_settling: false,
            lamps_wait: LampsWait::default(),
            adapted: None,
            adapt_from: None,
            fonts,
        }
    }
}

/// A [`Context`]'s part: what drawing the world keeps between frames.
#[derive(Default)]
pub(crate) struct DrawingPart {
    /// Sorted and computed while drawing the world, kept between frames.
    scratch: Scratch,
    /// Where the world's entities were as the latest tick started. Drawing draws them on from
    /// there.
    past: Past,
    /// Where the world's entities are, kept between frames, and where the entities on their way
    /// draw this frame.
    placed: Placements,
    /// The world's change tick as the latest tick started.
    ///
    /// Entities whose transforms changed at or after it draw on their way between ticks.
    tick_started: u64,
    /// The motion the layers look by, which the world as drawn lacks: its views draw turned by it
    /// ([`camera::led`]). `None` where frames draw the world as its ticks left it, and in a session,
    /// where the world's looks may be other players'.
    look_motion: Option<LookMotion>,
    /// What draws turned so, kept between frames for its memory.
    led: Vec<(EntityId, crate::Transform)>,
    /// The world last drawn, by serial, and how many entities had jumped in it by then
    /// ([`World::reset_interpolation`]).
    jumps: (u64, u64),
    /// Whether the camera the view sees through, or what carries it, jumped since the last frame.
    jumped: bool,
    /// What the renderer's scene holds of the world's batched meshes, and what's changed since a
    /// frame last took it.
    opaque: OpaqueMeshes,
    scene: Scene,
    /// Where the world's camera saw from as the world was last drawn, and its ID.
    seen: Option<(EntityId, Viewpoint)>,
    /// The tie among the world's cameras last warned of, while they've tied since.
    camera_tie: Option<Tie>,
    /// The world's environment as the world was last drawn.
    environment: Option<Environment>,
    /// The tie among the world's environments last warned of, while they've tied since.
    environment_tie: Option<environment::Tie>,
    /// The world's lights as last drawn. They keep their memory.
    lit: light::Lit,
    /// The simulation's time in seconds as the world was last drawn.
    time: f32,
    /// The source tick count and interpolation fraction. Ticks can run ahead of this frame.
    #[cfg(feature = "dev")]
    pub(crate) draw: (u64, f32),
}

/// A [`Context`]'s part: the world's scene files, the edits of it from outside the layers, and its
/// cells.
#[derive(Default)]
pub(crate) struct ScenePart {
    /// The edits of the authors outside the layers: the tool API's clients and the scene files a
    /// game loaded. Each author undoes its own.
    pub(crate) authors: Authors,
    /// The scene files the layers loaded, which development builds watch.
    pub(crate) scenes: SceneFiles,
    pub(crate) cells: CellRun,
    /// How many scene changes, and refused scene changes, the world's ticks had asked for, when a
    /// tick last took them as final.
    changes_seen: u64,
    refused_seen: u64,
}

/// A [`Context`]'s part: the scripts' hosts and the run's mods.
#[derive(Default)]
pub(crate) struct ScriptPart {
    pub(crate) hosts: crate::luau::Hosts,
    pub(crate) mods: crate::luau::RunMods,
}

impl ScriptPart {
    /// Replaces the run's mods with `mods` and, when `scripts` is `Some`, its game scripts with
    /// `scripts`.
    ///
    /// The run's own scripts that `scripts` lacks go, with a warning if the run `joins`
    /// ([`drop_others`](crate::luau::Hosts::drop_others)).
    ///
    /// Replaced mod types are forgotten before game scripts declare theirs, and so are the types of
    /// the scripts dropped, unless a Rust type registered after them. Else a host's mod couldn't
    /// declare such a name, or a script could name it on this peer only. Game-script types
    /// forgotten with them are re-declared before `scripts` load, which may name them, and before
    /// the new mods record their type baseline.
    pub(crate) fn take(
        &self,
        world: &mut World,
        scripts: Option<&[(String, String)]>,
        mods: &[crate::luau::ModText],
        joins: bool,
    ) {
        let dropped = scripts.map(|scripts| self.hosts.drop_others(scripts, joins));
        // The first type dropped of those since the last Rust type.
        let from = dropped.and_then(|dropped| {
            let types: Vec<&str> = world.component_types().collect();
            let rust = |name: &&str| {
                let id = world.component_named(name).expect("a type of the world's");
                world.declared(id).is_none()
            };
            let since = types.iter().rposition(rust).map_or(0, |last| last + 1);
            let gone = |at: &usize| dropped.iter().any(|component| component == types[*at]);
            (since..types.len()).find(gone)
        });
        if from.is_some() || self.mods.differs(mods) {
            self.mods.forget_loaded(world);
            if let Some(from) = from {
                gg_world::WorldInternal::forget_types(world, from);
            }
            self.hosts.migrate(world);
            if let Some(scripts) = scripts {
                self.hosts.take(world, scripts);
            }
            self.mods.load_taken(world, mods);
            self.hosts.migrate(world);
        } else if let Some(scripts) = scripts {
            self.hosts.take(world, scripts);
        }
    }
}

/// A [`Context`]'s part: the networked session the run takes part in, if any.
#[derive(Default)]
pub(crate) struct SessionPart {
    /// The local player, in a lockstep session.
    player: Option<u8>,
    /// Whether the run takes part in a networked session.
    ///
    /// It is set as the layers attach or pick up from a restore, or as a session a layer asked for
    /// starts or ends.
    networked: bool,
    pub(crate) own: OwnSessions,
    /// A session [`host`](Context::host) or [`join`](Context::join) started, or the end
    /// [`leave`](Context::leave) asked for.
    ///
    /// The stack takes it up as the next frame starts.
    pub(crate) asked: Option<Asked>,
    pub(crate) status: Option<SessionStatus>,
    /// Whether the run is a server's or one of its clients, as the layers attach or pick up from a
    /// restore.
    ///
    /// Their worlds name only the assets the layers loaded. So a client reads its server's states,
    /// and a scene change loads no assets ([`change_scene`](Context::change_scene)).
    pub(crate) served: bool,
    /// Whether the run is a server's client, as the layers attach or pick up from a restore.
    ///
    /// Its world's cells come in only with its server's states: see
    /// [`stream_cells`](Context::stream_cells).
    pub(crate) client: bool,
    /// Whether another run's world goes as this one's does, so what goes in must be alike in both,
    /// as of the last tick begun: a lockstep joiner's, a client's, and a host's once its world was
    /// sent.
    #[cfg(feature = "dev")]
    shared: bool,
    /// Whether the run follows another's, like a replay or a lockstep joiner.
    ///
    /// Such a run's texts name textures as the run it follows did. A texture they name that can't
    /// load then stands in, rather than refusing what names it: see
    /// [`load_named`](Context::load_named).
    pub(crate) follows: bool,
    /// Whether a lockstep host's or a server's world has come to take the place of the run's own.
    ///
    /// It's set once that world reads, before its restore, which may fail with the other run's code
    /// already loaded. It holds for the rest of the run, so the run writes no saves file: its
    /// world's saves are the other run's (`follow_scripts`). Snapshots keep it (their `took` line),
    /// so a run restored from one holds it too.
    pub(crate) took_world: bool,
}

/// How the sessions a game hosts and joins from its own UI start: [`Context::host`].
#[derive(Clone, Default)]
pub(crate) struct OwnSessions {
    /// The app, its build and its layers' names, bottom up. A session's hello names them.
    pub(crate) app: &'static str,
    pub(crate) build: Build,
    pub(crate) layers: Vec<&'static str>,
    /// The relay the sessions meet through, as `--relay` names it when given on its own.
    pub(crate) relay: Option<String>,
    /// What `--link` has the sessions' links do to what comes.
    pub(crate) link: Option<Conditions>,
    /// Whether their peers predict each other's inputs ([`App::rollback`]).
    pub(crate) rollback: bool,
    /// Whether the run is recorded.
    ///
    /// A recording holds only a run on its own, or a session from its start. So a session started
    /// partway can't be recorded.
    pub(crate) recorded: bool,
}

/// What a layer asked of the run's session. The stack takes it up as the next frame starts.
pub(crate) enum Asked {
    /// A session [`Context::host`] or [`Context::join`] started, to take part in.
    Start(Box<Session>),
    /// The end of the run's session: [`Context::leave`].
    Leave,
}

/// Run-local counters kept across a restart in place, independent of the code's layout.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct RevisionCounts {
    /// Successful changes from outside the simulation, including changes of the world in use.
    pub(crate) edits: u64,
    /// Changes that reached the world as edited. A play-only edit leaves this alone.
    pub(crate) authored: u64,
    pub(crate) scripts: u64,
    /// Attempts, including failures. A refused reload leaves the edits unchanged.
    pub(crate) reloads: u64,
}

/// What a development build's context keeps for its tools.
///
/// A build without `dev` has a twin that holds nothing. The twin's methods do nothing.
#[cfg(feature = "dev")]
pub(crate) struct Dev {
    /// When the frame being made started, by the machine's clock. The frames of a view published to
    /// a tool say it.
    pub(crate) started: std::time::SystemTime,
    /// The viewport the tool API's clients set. Frames draw with it over what the layers set.
    pub(crate) viewport: crate::api::ViewportSettings,
    /// Which debug overlays are on. Frames draw them under the viewport.
    pub(crate) overlays: crate::debug_overlays::State,
    /// What the tool API handed the window since egui's last pass, for that pass.
    pub(crate) handed: crate::api::Handed,
    /// The simulation as the main loop left it this frame, for the Simulation overlay.
    pub(crate) sim: Sim,
    /// The session's numbers as the main loop read them this frame, for the Network overlay.
    /// `None` without a session.
    pub(crate) net: Option<crate::net::NetStats>,
    /// The project's scenes folders. The tool API's `scene` opens and saves scene files in them.
    pub(crate) folders: Vec<PathBuf>,
    /// The project's directory, where its manifest is, and its fetch list. Only a project's game
    /// has them.
    ///
    /// An ID no asset has is looked for in the fetch list: see [`asset_path`](Context::asset_path).
    project_dir: Option<PathBuf>,
    /// The names given the textures the layers add, by path, in place of the asset database's IDs.
    ///
    /// See [`name_as`](Context::name_as). `None` while the run uses the database's IDs.
    given: Option<HashMap<Arc<str>, Arc<str>>>,
    /// Where the run keeps its assets' prints between runs, if it can: see [`assets::cache`].
    ///
    /// Only a run has one, never a test.
    asset_cache: Option<PathBuf>,
    /// The thread that keeps the asset database current as the root changes.
    ///
    /// Only a run that serves the tool API has it. [`start_assets`](Context::start_assets) starts
    /// it.
    asset_watch: Option<AssetWatch>,
    /// The thread that rereads the layers' assets as their files change.
    ///
    /// Only a run that serves the tool API has it. [`start_assets`](Context::start_assets) starts
    /// it.
    pub(crate) hot_reload: Option<HotReload>,
    /// File reloads and accepted local edits since startup. Either interrupts sampling.
    pub(crate) revisions: u64,
    pub(crate) counts: RevisionCounts,
    pub(crate) reload: Option<gg_api::SceneReload>,
    /// The script files the layers loaded, which development builds watch.
    pub(crate) scripts: crate::luau::Files,
    /// The actions the layers share, to check those scripts read.
    pub(crate) actions: crate::luau::Known,
    /// How the game uses its fields, by component name and path.
    pub(crate) field_uses: HashMap<(&'static str, &'static str), gg_api::FieldUse>,
    /// The folders of UIs, sounds and prefabs the layers added, which development builds watch
    /// for files added.
    ui_folders: Vec<folders::UiWatch>,
    sound_folders: Vec<folders::Added>,
    prefab_folders: Vec<folders::Added>,
    /// The prefabs whose files hold a text that was refused, each once.
    pub(crate) refused_prefabs: Vec<RefusedPrefab>,
    /// The files that text named and that didn't load, watched for a change.
    unread: folders::Unread,
    /// The world's `types_revision` as last seen, which moves as a component type is registered.
    types_seen: u64,
    /// Whether a prefab came or took a text since [`Context::retry_refused`] last looked.
    prefabs_came: bool,
    /// The world as edited, while a copy plays in its place ([`Stack::play`]).
    pub(crate) edited: Option<Edited>,
    /// The other scenes authors edited as a copy played them, in the order first edited.
    ///
    /// None is the open scene. They outlive the copy.
    pub(crate) kept: Vec<KeptScene>,
    /// The edits the game's own Inspectors made. The run applies them as a frame starts.
    pub(crate) authored: crate::edits::Authored,
    /// Another process's game's frames, as [`show_frame_times`](Context::show_frame_times) gave
    /// them, and the number of the last frame.
    pub(crate) game_perf: Option<(Perf, u64)>,
    /// The size the app opens its window at, in points
    /// ([`App::window_size`](crate::App::window_size)).
    ///
    /// The tool API's `status` reports it, for an editor to frame the game as its window shows it.
    pub(crate) window_size: [u32; 2],
    /// Whether the app doesn't call [`App::bounce_light`](crate::App::bounce_light), until a frame
    /// that needs it has warned.
    pub(crate) untraced: bool,
    /// Whether the app shows a game it embeds ([`App::embeds_game`](crate::App::embeds_game)).
    ///
    /// The next two fields hold the cap and the render scale the settings set on that game.
    pub(crate) embeds_game: bool,
    pub(crate) game_max_fps: Option<std::num::NonZeroU32>,
    pub(crate) game_render_scale: Option<f32>,
    /// Whether that cap follows the window's monitor's refresh rate (the settings' Match monitor).
    ///
    /// It follows until another cap replaces it.
    pub(crate) game_matches_monitor: bool,
    /// The pixels per point of the client an embedded run shows in, as the view's memory says.
    pub(crate) client_scale: Option<f32>,
}

#[cfg(feature = "dev")]
impl Dev {
    pub(crate) fn new() -> Self {
        Self {
            started: std::time::SystemTime::UNIX_EPOCH,
            viewport: crate::api::ViewportSettings::default(),
            overlays: crate::debug_overlays::State::default(),
            handed: crate::api::Handed::default(),
            sim: Sim::default(),
            net: None,
            folders: Vec::new(),
            project_dir: None,
            given: None,
            asset_cache: None,
            asset_watch: None,
            hot_reload: None,
            revisions: 0,
            counts: RevisionCounts::default(),
            reload: None,
            scripts: crate::luau::Files::default(),
            actions: crate::luau::Known::default(),
            field_uses: HashMap::new(),
            ui_folders: Vec::new(),
            sound_folders: Vec::new(),
            prefab_folders: Vec::new(),
            refused_prefabs: Vec::new(),
            unread: folders::Unread::default(),
            types_seen: 0,
            prefabs_came: false,
            edited: None,
            kept: Vec::new(),
            authored: crate::edits::Authored::default(),
            game_perf: None,
            window_size: [1280, 720],
            untraced: false,
            embeds_game: false,
            game_max_fps: None,
            game_render_scale: None,
            game_matches_monitor: false,
            client_scale: None,
        }
    }

    /// Sets [`started`](Self::started) to now.
    pub(crate) fn start_frame(&mut self) {
        self.started = std::time::SystemTime::now();
    }

    /// Counts each change once, even when it passed through a playing copy.
    pub(crate) fn advance_edit(&mut self, authored: bool) {
        self.counts.edits += 1;
        self.counts.authored += u64::from(authored);
    }
}

/// A prefab's text as its file holds it, which a reload refused.
#[cfg(feature = "dev")]
pub(crate) struct RefusedPrefab {
    pub(crate) prefab: crate::Prefab,
    path: PathBuf,
    pub(crate) text: String,
    /// Whether the next [`Context::retry_refused`] reloads it again.
    pub(crate) again: bool,
}

/// Where the simulation stands, copied from the stepper each frame.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sim {
    /// The number of the next tick: those run so far in this world.
    pub(crate) tick: u64,
    pub(crate) state: SimState,
}

/// Whether the simulation steps in real time, as the tool API's `pause` and `stop` set.
#[cfg(feature = "dev")]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SimState {
    #[default]
    Running,
    Paused,
    Stopped,
}

/// A build without `dev`'s [`Dev`]: nothing.
#[cfg(not(feature = "dev"))]
pub(crate) struct Dev;

#[cfg(not(feature = "dev"))]
impl Dev {
    pub(crate) fn new() -> Self {
        Self
    }

    pub(crate) fn start_frame(&mut self) {}
}

/// The world as edited, held aside while a copy plays in its place.
///
/// The tool API's `play` holds it aside, and `stop` brings it back. It holds:
///
/// - the world's ticks;
/// - its scene files as last applied;
/// - the texts kept for scene changes, cells' files among them, so a file saved while the copy
///   plays applies after;
/// - its open scene and the authors' edits of it.
#[cfg(feature = "dev")]
pub(crate) struct Edited {
    pub(crate) world: World,
    pub(crate) ticks: u64,
    pub(crate) scenes: Vec<SceneFile>,
    pub(crate) cached: Vec<SceneFile>,
    pub(crate) open: scene_files::Open,
    pub(crate) authors: Authors,
    /// Whether the copy is of the world the layers' `attach` built, played as the run started.
    ///
    /// The copy's first tick applies what the layers queued in `attach`. A snapshot before that
    /// tick would miss it.
    pub(crate) attached: bool,
    /// The edits authors made only of the copy (the API's `play`).
    ///
    /// Each is kept by its author and its place in the author's log in the copy, counted from the
    /// first it ever did ([`Log::first`](crate::ecs::Log::first)). Undoing or redoing one passes
    /// nothing through ([`Through`](through::Through)).
    pub(crate) played: Vec<(String, usize)>,
    /// Each layer's queue as the copy began to play, bottom up.
    ///
    /// A queue holds the commands for this world's next tick, such as the layer's `attach`'s at a
    /// run's start. `stop` puts them back.
    pub(crate) queued: Vec<Vec<Value>>,
}

#[cfg(test)]
mod tests;
