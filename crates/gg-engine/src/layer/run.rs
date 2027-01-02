//! Making a context, and the run it's in: its sessions, window, clipboard, user's state, input.

use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use gg_core::{Error, Result};
use gg_renderer::{Circle, Sprite};
use gg_world::WorldInternal;
use tracing::warn;

use super::{
    Asked, Context, Dev, DrawingPart, FramePart, GpuPart, Layer, OutputPart, PlayerPart,
    ProjectPart, RunPart, ScenePart, ScriptPart, SessionPart, UiPart, ViewPart, Window,
};
#[cfg(any(test, doc))]
use crate::Event;
use crate::args::{Endpoint, Listen, Net};
#[cfg(feature = "dev")]
use crate::assets;
use crate::assets::{Assets, Loaded};
use crate::audio::Audio;
use crate::camera::Camera;
use crate::cells::{CellState, Preparing};
use crate::codes;
use crate::environment::Environment;
use crate::font;
use crate::front_end::Opens;
use crate::light::Light;
use crate::loader::Loader;
use crate::navigation::{NavAgent, NavMeshVolume, NavMeshVolume2D};
use crate::net::{Given, Invite, JoinCode, Key, Session, SessionStatus};
use crate::package::Files;
use crate::physics::{
    BoxCollider3D, CapsuleCollider3D, CharacterController2D, CharacterController3D,
    CircleCollider2D, Joint2D, Joint3D, MeshCollider3D, Physics2D, Physics3D, RigidBody3D,
    SphereCollider3D,
};
use crate::state::{Kept, Store};
use crate::{
    AnimationPlayer, AnimationStates, App, BoxCollider2D, Flipbook, Input, MeshDraw, ModelNode,
    ModelRoot, Name, Owner, ParticleEmitter, PrefabRoot, RigidBody2D, Transform, Tweens, World,
    dirs,
};

impl Context {
    pub(crate) fn new(window: Option<Window>) -> Self {
        Self::with_world(window, World::default())
    }

    /// A context for `app`'s run, in `window` if any.
    ///
    /// Entity IDs come from the app's seed, else from a random one. Textures decode off the main
    /// thread. It plays sound if `aloud` is set ([`add_sound`](Self::add_sound)).
    pub(crate) fn of_run(window: Option<Window>, app: &App, aloud: bool) -> Self {
        let world = app.seed.map_or_else(World::default, World::seeded);
        // The player's data: saves and mods, keyed by the app's identifier.
        let state = window.as_ref().and_then(|_| app.user_dir(dirs::Kind::Data));
        let mut cx = Self::with_world(window, world);
        cx.gpu.loader = Loader::threaded();
        cx.scene.cells.preparing = Preparing::threaded();
        cx.script.mods.game = app.name.to_owned();
        cx.script.mods.dir = (app.mods.clone()).or_else(|| Some(state.as_ref()?.join("mods")));
        cx.script.mods.record.clone_from(&app.mods_in_play);
        cx.run.state = state.map(Store::new);
        cx.read_script_saves();
        cx.read_bindings();
        cx.player.pointers.give(app.pointer);
        cx.ui.front.game.clone_from(&app.front_end);
        cx.ui.front.again.clone_from(&app.again);
        if aloud {
            cx.output.audio = Audio::aloud();
        }
        cx.project.root.clone_from(&app.root);
        cx.project.files = app.files.clone();
        cx.project.start.clone_from(&app.start);
        cx.project.theme.clone_from(&app.theme);
        cx.project.fallback_fonts.clone_from(&app.fallback_fonts);
        cx.run.load_started = app.started;
        cx.session.own = app.own_sessions.clone();
        #[cfg(feature = "dev")]
        {
            cx.dev.untraced = !app.bounce_light;
            cx.dev.embeds_game = app.embeds_game;
            cx.dev.window_size = app.window_size;
        }
        #[cfg(feature = "dev")]
        if !cx.reads_package() {
            if let Some(manifest) = app.manifest() {
                cx.dev.folders.clone_from(&manifest.scenes);
                cx.dev.project_dir = manifest.path.parent().map(Path::to_owned);
            }
            cx.dev.asset_cache =
                (cx.project.root.as_deref()).and_then(|root| assets::cache(app.name, root));
        }
        cx
    }

    /// Whether the run reads its asset root's files from its game's package, not the disk.
    ///
    /// See [`App::project`](crate::App::project). Such a run reloads nothing. It has no asset
    /// database, no scene files to open or save, and no ID files.
    pub(crate) fn reads_package(&self) -> bool {
        self.project.files.packaged().is_some()
    }

    /// A context without a window, renderer or stack, drawing entity IDs from `seed`.
    ///
    /// It lets a game's tests call a layer's [`attach`](Layer::attach) and tick its ticker
    /// directly ([`tick_with`](Self::tick_with)). The seed makes the simulation the same on every
    /// run and machine.
    ///
    /// Textures decode on the calling thread as they're added. Pixels that don't decode load and
    /// warn, as in a run. No frame is drawn, so [`view`](Self::view) and [`ray`](Self::ray) have
    /// nothing.
    pub fn seeded(seed: u64) -> Self {
        Self::with_world(None, World::seeded(seed))
    }

    /// Names assets by their paths relative to `root` ([`App::root`](crate::App::root)).
    ///
    /// In a development build, it names them by the IDs in the ID files under `root`. It reads
    /// those files and never writes them. This is for a [`seeded`](Self::seeded) context that
    /// loads a game's scenes. The world's hash reads textures' names, so the names must match the
    /// game's runs wherever its files are.
    #[must_use]
    pub fn root(mut self, root: impl Into<PathBuf>) -> Self {
        self.project.root = Some(root.into());
        #[cfg(feature = "dev")]
        self.scan_assets(false);
        self
    }

    /// Makes the game the project whose manifest is in `dir`, for a [`seeded`](Self::seeded)
    /// context.
    ///
    /// See [`App::project`](crate::App::project). It names assets like [`root`](Self::root),
    /// loads the project's start scene, draws UIs by the project's theme, and has text fall back
    /// to its fallback fonts, like a run.
    ///
    /// Fails like reading the manifest does in `App::project`.
    #[doc(hidden)]
    pub fn project(self, dir: impl AsRef<Path>) -> Result<Self> {
        let manifest = crate::Manifest::read(dir.as_ref())?;
        let mut cx = self.root(manifest.root);
        cx.project.start = Some(manifest.start);
        #[cfg(feature = "dev")]
        {
            cx.project.theme = manifest.theme;
            cx.project.fallback_fonts = manifest.fallback_fonts;
            cx.dev.folders = manifest.scenes;
            cx.dev.project_dir = Some(dir.as_ref().to_owned());
        }
        cx.add_fallback_fonts();
        Ok(cx)
    }

    /// Has the layers' [`Mods`](crate::Mods) load the mods in `dir` for game `game`, like `--mods`.
    ///
    /// For a [`seeded`](Self::seeded) context.
    #[doc(hidden)]
    #[must_use]
    pub fn mods(mut self, game: &str, dir: impl Into<PathBuf>) -> Self {
        self.script.mods.game = game.to_owned();
        self.script.mods.dir = Some(dir.into());
        self
    }

    /// Checks that the start scene of the project in `dir` saves to its own bytes, once `layer` has
    /// loaded. Returns the [`seeded`](Self::seeded) context, the scene loaded.
    ///
    /// It is a game's test that a `gg scene save` changes only what was edited, and that no type
    /// changed under the scene.
    ///
    /// # Panics
    ///
    /// - If the manifest doesn't read, the layer doesn't load, or the scene doesn't load or save.
    /// - If the scene saves to other bytes.
    #[doc(hidden)]
    #[track_caller]
    pub fn assert_start_scene_saves(dir: impl AsRef<Path>, layer: &mut dyn Layer) -> Self {
        let mut cx = Self::seeded(1).project(dir).expect("the manifest reads");
        layer.load(&mut cx).expect("the layer loads");
        let start = (cx.project.start.clone()).expect("a project has a start scene");
        let text = std::fs::read_to_string(&start).expect("the start scene reads");
        let roots = cx.load_start_scene().expect("the start scene loads");
        let saved = cx.world().save_scene(&roots).expect("saved");
        assert_eq!(saved, text, "{} saves to other bytes", start.display());
        cx
    }

    fn with_world(window: Option<Window>, mut world: World) -> Self {
        // Register the engine's names first, before any entity has one, so a game's types can't
        // take them.
        let registered = world.register::<Transform>().and_then(|()| {
            world.register::<Sprite>()?;
            world.register::<MeshDraw>()?;
            world.register::<Camera>()?;
            world.register::<Environment>()?;
            world.register::<Light>()?;
            world.register::<Name>()?;
            world.register::<RigidBody2D>()?;
            world.register::<BoxCollider2D>()?;
            world.register::<Circle>()?;
            world.register::<CircleCollider2D>()?;
            world.register::<RigidBody3D>()?;
            world.register::<BoxCollider3D>()?;
            world.register::<SphereCollider3D>()?;
            world.register::<CapsuleCollider3D>()?;
            world.register::<MeshCollider3D>()?;
            world.register::<CharacterController3D>()?;
            world.register::<CharacterController2D>()?;
            world.register::<crate::Bullet2D>()?;
            world.register::<crate::BulletEmitter2D>()?;
            world.register::<Joint2D>()?;
            world.register::<Joint3D>()?;
            world.register::<NavMeshVolume>()?;
            world.register::<NavMeshVolume2D>()?;
            world.register::<NavAgent>()?;
            world.register::<Flipbook>()?;
            world.register::<ParticleEmitter>()?;
            world.register::<Tweens>()?;
            world.register::<AnimationPlayer>()?;
            world.register::<AnimationStates>()?;
            world.register::<ModelRoot>()?;
            world.register::<ModelNode>()?;
            world.register::<font::Text>()?;
            world.register::<font::TextEffects>()?;
            world.register::<Owner>()?;
            world.register::<PrefabRoot>()?;
            world.register::<crate::Cells>()?;
            world.register::<crate::StreamingSource>()?;
            world.register::<crate::Streamed>()?;
            world.register::<crate::SoundLoop>()?;
            world.register::<crate::Tint>()?;
            world.register::<crate::Emissive>()?;
            world.register::<crate::Parallax>()?;
            world.register::<crate::Billboard>()?;
            world.register::<crate::Hitboxes>()?;
            world.register::<crate::FogOfWar>()?;
            world.register::<crate::Sight>()?;
            world.register::<crate::HideInFog>()?;
            world.register::<crate::Minimap>()?;
            world.register::<crate::MapMarker>()?;
            world.register::<crate::Rewind>()?;
            world.register::<crate::TileRules>()?;
            world.register::<crate::Sand>()?;
            world.register::<crate::CameraFollow>()?;
            world.register::<crate::CameraShake>()?;
            world.register::<crate::DespawnWhenDone>()?;
            world.register::<crate::PixelArt>()?;
            world.register::<crate::TileMap>()?;
            world.register::<crate::TileGen>()?;
            world.register::<crate::TerrainGen>()?;
            world.register::<crate::TileWorld>()?;
            world.register::<crate::TileLight>()?;
            world.register::<crate::TileLamp>()?;
            world.register::<crate::Clock>()?;
            world.register::<crate::Schedule>()?;
            world.register::<crate::PlatformerMotor>()?;
            world.register::<crate::MotorJuice>()?;
            world.register::<crate::Swarmer2D>()?;
            world.register::<crate::SwarmSpawner2D>()?;
            world.register::<crate::Strike2D>()?;
            world.register::<crate::Pickup2D>()?;
            world.register::<crate::Collector2D>()?;
            world.register::<crate::Asleep>()?;
            world.register::<crate::Belt>()?;
            world.register::<crate::Machine>()?;
            world.register::<crate::ItemLooks>()?;
            world.register::<crate::ItemNames>()?;
            world.register::<crate::Pipe>()?;
            world.register::<crate::PipeNetwork>()?;
            world.register::<crate::Power>()?;
            world.register::<crate::PowerNetwork>()?;
            world.register::<crate::PathGrid>()?;
            world.register::<crate::Walker>()?;
            world.register::<crate::Job>()?;
            world.register::<crate::Worker>()?;
            world.register::<crate::Needs>()?;
            world.register::<crate::Stock>()?;
            world.register::<crate::Haul>()?;
            world.register::<crate::JobClip>()?;
            world.register::<crate::Stands>()?;
            world.register::<crate::Peeks>()?;
            world.register::<crate::Footprint>()?;
            world.register::<crate::TileFields>()?;
            world.register::<crate::FieldSource>()?;
            world.register::<crate::Fired>()?;
            world.register::<crate::SheetClip>()?;
            world.register::<crate::Gait>()?;
            world.register_saved::<Physics2D>()?;
            world.register_saved::<Physics3D>()?;
            world.register_saved::<crate::scene_change::SceneIn>()?;
            world.register_saved::<crate::scene_files::AsSaved>()?;
            world.register_saved::<crate::luau::Random>()?;
            world.register_saved::<crate::luau::saves::Saves>()?;
            world.register_saved::<crate::player_input::Acting>()?;
            world.register_saved::<crate::ecs::Gone>()?;
            world.register_saved::<crate::ecs::Started>()?;
            world.register_saved::<crate::ecs::Events>()?;
            world.register_saved::<crate::happenings::Happenings>()?;
            world.register_saved::<crate::time_scale::TimeScale>()?;
            world.register_saved::<CellState>()
        });
        registered.expect("the engine's components describe themselves");
        let gpu = GpuPart::default();
        let mut assets = Assets::default();
        for &page in gpu.fonts.pages() {
            assets.add_unnamed(page);
        }
        let assets = Arc::new(assets);
        world.share_assets(&assets);
        let project = ProjectPart {
            root: None,
            files: Files::default(),
            start: None,
            theme: None,
            fallback_fonts: Vec::new(),
            assets,
            loaded: Loaded::default(),
            refused: Vec::new(),
            stood_in: None,
        };
        Self {
            world,
            run: RunPart::default(),
            project,
            output: OutputPart {
                window,
                ..OutputPart::default()
            },
            player: PlayerPart::default(),
            ui: UiPart::default(),
            view: ViewPart::default(),
            frame: FramePart::default(),
            gpu,
            drawing: DrawingPart::default(),
            scene: ScenePart::default(),
            script: ScriptPart::default(),
            session: SessionPart::default(),
            dev: Dev::new(),
        }
    }

    /// What the game's own Inspector edits through.
    ///
    /// That's the world in place, author `author`'s log of it, and the queue the Inspector's edits
    /// go in for the run to apply.
    #[cfg(feature = "dev")]
    pub(crate) fn authoring(
        &mut self,
        author: &str,
    ) -> (
        &World,
        Option<&crate::ecs::Log>,
        &mut crate::edits::Authored,
    ) {
        let mut logs = self.scene.authors.logs(&self.world);
        let log = logs.find(|&(name, _)| name == author).map(|(_, log)| log);
        (&self.world, log, &mut self.dev.authored)
    }

    /// The player this run plays.
    ///
    /// - 0 for a lockstep host (`--host`, [`host`](Self::host)).
    /// - 1 for its joiner (`--join`, [`join`](Self::join)).
    /// - For a client (`--connect`), the one its server gives it.
    ///
    /// `None` for a server and outside a session, also once a session the game started ends.
    ///
    /// Each peer runs every player's world. Its layers queue commands only for their own player,
    /// naming that player in them. Some commands have a variant or struct with an integer field
    /// `player`. If that field names a player other than the one whose inputs the command came
    /// in, every run of the session alike refuses the command (`net.bad_command`).
    pub fn player(&self) -> Option<u8> {
        self.session.player
    }

    /// Whether the run plays in a session whose world another run has: a server's client, or a
    /// lockstep joiner. Such a run opens no scene.
    pub(crate) fn guest(&self) -> bool {
        self.session.client
            || self.session.networked && self.session.player.is_some_and(|player| player > 0)
    }

    /// Whether the run takes part in a networked session.
    ///
    /// That's a lockstep host (`--host`) or joiner (`--join`), or a server (`--serve`) or client
    /// (`--connect`). It isn't a run on its own, a replay or a test's context.
    ///
    /// A game uses it to tell what only a run on its own has, such as a player it plays itself. A
    /// server's world must not have that player, though a server's [`player`](Self::player) is
    /// `None` like a lone run's. It changes from the frame after a hosted or joined session starts
    /// or ends. A layer that sets up such a player follows, taking its bot off and putting it
    /// back.
    pub fn networked(&self) -> bool {
        self.session.networked
    }

    /// Has the run be in a session or not, for tests of what only looks different in one.
    #[cfg(test)]
    pub(crate) fn set_networked(&mut self, networked: bool) {
        self.session.networked = networked;
    }

    /// Hosts a lockstep session through the run's relay from the next frame.
    ///
    /// This is like `--host` with only `--relay`. The run becomes player 0 and plays on alone
    /// until a run joins by the code [`session`](Self::session) gives, for the game's UI to show.
    /// The run makes a key for the session, which the code names, so each session has a code of
    /// its own. Its peers predict each other's inputs if the app's sessions do
    /// ([`App::rollback`]).
    ///
    /// The relay is the one `--relay` names without a session flag, else the project
    /// manifest's (a build without `dev` reads it from its package). Games' sessions use one,
    /// because runs behind routers need one.
    ///
    /// Fails if the run:
    ///
    /// - takes part in a session already, or has one started (`net.busy`);
    /// - names no relay (`net.no_relay`);
    /// - is recorded (`net.recorded`), because a recording holds a lone run or a session from its
    ///   start;
    /// - has a mod that its deadline turned off (`net.mod_off`; [`Mods`](crate::Mods)), because the
    ///   other run would run the mod, and their worlds would part;
    /// - can't read its build (`net.build`) or make the key (`net.start`).
    ///
    /// It reads the run's executable to name its build, like a session does as it starts. That
    /// takes some milliseconds on the calling thread.
    pub fn host(&mut self) -> Result<()> {
        let relay = self.startable()?;
        let key = Key::make().map_err(|error| {
            Error::new(codes::NET_START, "can't make the session's key").with_source(error)
        })?;
        let net = Net::Host(Listen::through(relay));
        self.start_session(&net, Given::Key(key), None)
    }

    /// Whether the run can offer a single-use invitation through its configured TLS relay.
    ///
    /// Checks the same session rules and address as [`invite`](Self::invite). It doesn't
    /// contact the relay. Wait for [`SessionStatus::invitation`] before showing the code.
    pub fn can_invite(&self) -> bool {
        self.session
            .own
            .relay
            .as_deref()
            .is_some_and(crate::args::invitation_relay)
            && self.check_session().is_ok()
    }

    /// Hosts a session with a single-use invitation through a TLS relay.
    ///
    /// Like [`host`](Self::host), with a 12-symbol invitation in [`session`](Self::session).
    /// Give it to one player. It expires after five minutes or five attempts.
    /// The same joining run can reconnect without using it again.
    pub fn invite(&mut self) -> Result<()> {
        let relay = self.startable()?;
        if !crate::args::invitation_relay(&relay) {
            return Err(Error::new(codes::NET_START, "invitations need a TLS relay"));
        }
        self.start_session(&Net::Host(Listen::through(relay)), Self::offer()?, None)
    }

    pub(crate) fn offer() -> Result<Given> {
        let failed =
            |error| Error::new(codes::NET_START, "can't make an invitation").with_source(error);
        Ok(Given::Offer(
            Key::make().map_err(failed)?,
            Invite::make().map_err(failed)?,
        ))
    }

    /// Joins the lockstep session `code` names through the run's relay, as player 1, from the
    /// next frame.
    ///
    /// This is like `--join` with only `--relay` and `--code`. It runs no tick until the host's
    /// world replaces its own. Input queued for the solo player is discarded as the session
    /// starts. Its layers then pick up as [`Layer::restored`] says.
    /// [`session`](Self::session) says how it goes meanwhile, such as refused by a run that
    /// answered for the host without its key. `code` is read as a player types it: any case,
    /// hyphens and spaces skipped, `I` and `L` as `1`, `O` as `0`.
    ///
    /// Also accepts an [invitation](Self::invite) through a TLS relay.
    /// Fails like [`host`](Self::host), and if `code` isn't a session's (`net.code`). The error
    /// omits the code, because the code is a session's key.
    pub fn join(&mut self, code: &str) -> Result<()> {
        let relay = self.startable()?;
        let code: JoinCode = code.parse().map_err(|why: String| {
            Error::new(
                codes::NET_CODE,
                format!("that isn't a session's code: {why}"),
            )
        })?;
        if matches!(code, JoinCode::Short(_)) && !crate::args::invitation_relay(&relay) {
            return Err(Error::new(codes::NET_START, "invitations need a TLS relay"));
        }
        self.start_session(&Net::Join(Endpoint::Relay(relay.into())), code.into(), None)
    }

    /// The relay for [`host`](Self::host) and [`join`](Self::join), if the run can start a session.
    fn startable(&self) -> Result<String> {
        self.check_session()?;
        self.session.own.relay.clone().ok_or_else(|| {
            let why = "the run names no relay, which `--relay` or its project's manifest gives, \
                       for the sessions it starts";
            Error::new(codes::NET_NO_RELAY, why)
        })
    }

    pub(crate) fn check_session(&self) -> Result<()> {
        if self.session.networked || matches!(self.session.asked, Some(Asked::Start(_))) {
            let why = "the run takes part in a session already, which it leaves first";
            return Err(Error::fixed(codes::NET_BUSY, why));
        }
        if self.session.own.recorded {
            let why = "the run is recorded, and a recording holds a run alone, or a session from \
                       its start";
            return Err(Error::fixed(codes::NET_RECORDED, why));
        }
        if self.script.mods.any_off() {
            let why = "a mod of the run is off, its calls in a tick past their deadline, and the \
                       other run would run it: start the game again to play together";
            return Err(Error::fixed(codes::NET_MOD_OFF, why));
        }
        Ok(())
    }

    /// Starts the session `net` says, as `given` names it, for the stack to take up next frame.
    pub(crate) fn start_session(
        &mut self,
        net: &Net,
        given: Given,
        region: Option<&str>,
    ) -> Result<()> {
        let own = &self.session.own;
        let (rollback, link) = (own.rollback, own.link);
        let (app, build, layers) = (own.app, &own.build, &own.layers);
        let mut session = Session::begin(net, given, app, build, layers, rollback, link)?;
        if let Some(tag) = region {
            session.show_region(tag);
        }
        self.session.asked = Some(Asked::Start(Box::new(session)));
        Ok(())
    }

    /// Leaves the run's session, if any, from the next frame.
    ///
    /// The run plays on alone from its world (a joiner's world is its host's). It's no longer
    /// [`networked`](Self::networked), and its [`player`](Self::player) is `None`. The other run
    /// loses it, as when a connection closes. A session started this frame ends before it takes
    /// part.
    pub fn leave(&mut self) {
        self.session.asked = match self.session.asked.take() {
            // The session isn't taken up yet. It ends as it drops, with the threads that find the
            // other run.
            Some(Asked::Start(_)) => None,
            _ if self.session.networked => Some(Asked::Leave),
            asked => asked,
        };
    }

    /// The run's session for a game's own UI ([`SessionStatus`]).
    ///
    /// It's as the frame's turn left it, before its ticks. `None` for a lone run, and for a server
    /// or client.
    pub fn session(&self) -> Option<&SessionStatus> {
        self.session.status.as_ref()
    }

    /// Puts `text` on the OS's clipboard once the frame ends.
    ///
    /// A headless or embedded run has no clipboard and warns (`ui.clipboard`). A focused text
    /// field copies and pastes on its own, by Ctrl+C, Ctrl+X and Ctrl+V (Cmd on macOS).
    pub fn copy(&mut self, text: &str) {
        self.output.copied = Some(text.to_owned());
    }

    /// The app's window; `None` in a headless run.
    pub fn window(&self) -> Option<&Window> {
        self.output.window.as_ref()
    }

    /// The window's physical pixels per logical pixel ([`Window::scale`]).
    ///
    /// An embedded run takes its client's, as the view's memory says, such as the editor's on a
    /// high-density display. Other headless runs take 1.
    pub fn scale(&self) -> f64 {
        if let Some(window) = &self.output.window {
            return window.scale();
        }
        #[cfg(feature = "dev")]
        if let Some(scale) = self.dev.client_scale {
            return f64::from(scale);
        }
        1.0
    }

    /// Sets the client's pixels per point, which [`scale`](Self::scale) gives in a run without a
    /// window. `None` gives 1.
    pub(crate) fn set_client_scale(&mut self, scale: Option<f32>) {
        #[cfg(feature = "dev")]
        {
            self.dev.client_scale = scale;
        }
        let _ = scale;
    }

    /// What [`save_state`](Self::save_state) last saved as file `name`, such as settings.
    ///
    /// The state is for this user and machine, and for the app as [`App::identifier`] keys it.
    /// `None` if nothing was saved, and in headless runs. `name`, such as `projects.json`, is a
    /// file in the OS's per-user directory for the app's data, beside its mods. On Windows, that
    /// directory is `%LOCALAPPDATA%\GGEngine\<app>`; on Linux, `~/.local/share/ggengine/<app>`.
    /// The file `scripts.saves` holds the scripts' saves (docs/LUAU.md).
    ///
    /// [`load_state`](Self::load_state) also has the file's backup, if the file is damaged.
    ///
    /// Fails with `engine.state`, naming the file, if `name` isn't only a file name, or the file
    /// exists but can't be read or isn't a regular file.
    pub fn read_state(&self, name: &str) -> Result<Option<Vec<u8>>> {
        let Some(store) = self.store(name)? else {
            return Ok(None);
        };
        store.read(name).map_err(|e| {
            let path = store.path(name);
            let message = format!("can't read what the app kept in {}", path.display());
            Error::new(codes::ENGINE_STATE, message).with_source(e)
        })
    }

    /// What [`save_state`](Self::save_state) last saved as file `name`, as `read` reads its bytes,
    /// such as a game's saves.
    ///
    /// A file that can't be read, or that `read` fails for with why, loses nothing:
    ///
    /// - What its backup holds comes in its place: the file as the last run that changed it found
    ///   it. `None` if that doesn't read either, or nothing was saved.
    /// - It warns `engine.state`, and the [front end](crate::FrontEnd)'s main menu tells the
    ///   player.
    /// - The next save moves the file aside, as `<name>.unread`, and never writes over it.
    ///
    /// Fails with `engine.state` if `name` isn't only a file name.
    pub fn load_state<T>(
        &self,
        name: &str,
        read: impl Fn(&[u8]) -> std::result::Result<T, String>,
    ) -> Result<Option<T>> {
        let loaded = self.load_file(name, read)?;
        Ok(self.taken(loaded, Some(name), |why, backup| {
            let instead = match backup {
                true => "its backup holds",
                false => "the app goes on without it",
            };
            warn!(
                code = codes::ENGINE_STATE.as_str(),
                file = name,
                "can't read what the app kept in {name}: {why}; {instead}"
            );
        }))
    }

    /// State file `name` as `read` reads its bytes ([`Store::load`]).
    ///
    /// Fails with `engine.state` if `name` isn't only a file name.
    pub(crate) fn load_file<T>(
        &self,
        name: &str,
        read: impl Fn(&[u8]) -> std::result::Result<T, String>,
    ) -> Result<Kept<T>> {
        let store = self.store(name)?;
        Ok(store.map_or(Kept::None, |store| store.load(name, read)))
    }

    /// What `loaded` has. If its file was bad, calls `warns` with why and whether there's a backup,
    /// and notes it for the player as `called`, if they'd miss it ([`Front::unread`]).
    ///
    /// [`Front::unread`]: crate::front_end::Front::unread
    pub(crate) fn taken<T>(
        &self,
        loaded: Kept<T>,
        called: Option<&str>,
        warns: impl FnOnce(&str, bool),
    ) -> Option<T> {
        match loaded {
            Kept::None => None,
            Kept::Read(value) => Some(value),
            Kept::Bad(why, backup) => {
                warns(&why, backup.is_some());
                if let Some(called) = called {
                    let unread = (called.to_owned(), backup.is_some());
                    self.ui.front.unread.borrow_mut().push(unread);
                }
                backup
            }
        }
    }

    /// Keeps `data` as file `name` for [`read_state`](Self::read_state) in later runs.
    ///
    /// Headless runs keep nothing.
    ///
    /// - A thread writes the file, so a frame never waits for the disk. A read in this run waits
    ///   until it's written, and so does the run's end. Of several saves in quick succession, only
    ///   the last may be written.
    /// - The file is written whole or not at all, so a crash leaves what the file held.
    /// - The run's first save of a file it read keeps that one beside it, as `<name>.backup`. One
    ///   that couldn't be read is moved aside.
    /// - A file that can't be written, or moved aside, stays as it was and warns `engine.state`.
    ///
    /// Fails with `engine.state` if `name` isn't only a file name.
    pub fn save_state(&self, name: &str, data: &[u8]) -> Result<()> {
        self.save_bytes(name, data.to_vec())
    }

    /// [`save_state`](Self::save_state), of bytes that are its own.
    pub(crate) fn save_bytes(&self, name: &str, data: Vec<u8>) -> Result<()> {
        if let Some(store) = self.store(name)? {
            store.write(name, data);
            // A test's next run starts beside this one, which hasn't ended.
            #[cfg(test)]
            store.wait();
        }
        Ok(())
    }

    /// What an earlier run [kept](Self::keep_text) as file `name`, as `read` reads its text.
    ///
    /// `None` if none did. If it can't be read, it warns `engine.state` that `what` can't be, and
    /// gives its backup, or `None`, where `instead` holds. `yours` is what the player is told that
    /// they miss, such as `Your settings`, if it's theirs.
    pub(crate) fn kept<T>(
        &self,
        name: &str,
        [what, instead]: [&str; 2],
        yours: Option<&str>,
        read: impl Fn(&str) -> std::result::Result<T, String>,
    ) -> Option<T> {
        let text = |bytes: &[u8]| {
            let text = str::from_utf8(bytes).map_err(|error| error.to_string());
            text.and_then(&read)
        };
        let loaded = self.load_file(name, text).expect("the engine's file names");
        self.taken(loaded, yours, |why, backup| {
            let instead = if backup {
                "their backup holds"
            } else {
                instead
            };
            warn!(
                code = codes::ENGINE_STATE.as_str(),
                file = name,
                "can't read {what} kept in {name}: {why}; {instead}"
            );
        })
    }

    /// Keeps `text` as file `name` for later runs ([`save_state`](Self::save_state)).
    pub(crate) fn keep_text(&self, name: &str, text: String) {
        let kept = self.save_bytes(name, text.into_bytes());
        kept.expect("the engine's file names");
    }

    /// Keeps the user's state in `dir` instead of the OS's directory, for a test's context.
    #[cfg(test)]
    pub(crate) fn keep_state_in(&mut self, dir: PathBuf) {
        self.run.state = Some(Store::new(dir));
    }

    /// The state files, for the one called `name` ([`read_state`](Self::read_state)). `None` in a
    /// run that keeps no state.
    fn store(&self, name: &str) -> Result<Option<&Store>> {
        let alone = Path::new(name).file_name() == Some(std::ffi::OsStr::new(name));
        if !alone {
            let message =
                format!("{name:?} isn't a file's name alone, which the app's state takes");
            return Err(Error::new(codes::ENGINE_STATE, message));
        }
        Ok(self.run.state.as_ref())
    }

    /// What's held down and where the cursor is, for layers that poll rather than follow events.
    ///
    /// While the [front end](crate::FrontEnd)'s menus take the player's input, nothing is held and
    /// the cursor is nowhere.
    pub fn input(&self) -> &Input {
        static NONE: LazyLock<Input> = LazyLock::new(Input::default);
        match self.ui.front.takes_input {
            true => &NONE,
            false => &self.player.input,
        }
    }

    /// What's held down and where the cursor is, whoever takes the input.
    pub(crate) fn raw_input(&self) -> &Input {
        &self.player.input
    }

    /// Notes what `event` holds down or lets go, for tests that skip the stack.
    #[cfg(test)]
    pub(crate) fn record_input(&mut self, event: &Event<'_>) {
        self.player.input.record(event);
    }

    /// Whether layers want the cursor grabbed ([`set_cursor_grabbed`](Self::set_cursor_grabbed)),
    /// whether or not it's grabbed now. False while the [front end](crate::FrontEnd)'s menus show,
    /// which need the pointer.
    pub fn cursor_grabbed(&self) -> bool {
        self.player.cursor_grabbed && !self.ui.front.takes_input
    }

    /// Grabs the cursor or lets it go.
    ///
    /// A grab is for looking about with the mouse, like first-person games do. A grabbed cursor is
    /// hidden and held in the window: locked in place on Windows, macOS and Wayland, kept inside
    /// on X11. So the raw motion, [`Event::MouseMotion`], looks about however far it goes.
    ///
    /// - The grab holds while the window has focus, and in a dockspace while the view has the
    ///   keys. It lets go as either goes and returns with it.
    /// - A grab that starts with the cursor off the view first moves the cursor to the view's
    ///   center, where the platform can.
    /// - A grab that returns with the window's focus doesn't move the cursor, except in a
    ///   dockspace. It hides the cursor over the view, and holds it once it's seen there. So does
    ///   the grab of a window that moved or changed size.
    /// - Headless runs have no cursor.
    /// - In a game the editor plays, the editor grabs its own window's cursor while Play gives the
    ///   game its input. It lets go at Escape or Stop and grabs again at a click in the view.
    ///
    /// The setting applies as the next frame starts, so the layer that asks last has its way.
    pub fn set_cursor_grabbed(&mut self, grabbed: bool) {
        self.player.cursor_grabbed = grabbed;
    }

    /// The cap on frames a second a windowed run renders ([`set_max_fps`](Self::set_max_fps)).
    /// `None` while uncapped.
    pub fn max_fps(&self) -> Option<NonZeroU32> {
        self.output.max_fps
    }

    /// Caps a windowed run's frames at `max` a second, or uncaps them with `None`.
    ///
    /// A game's settings menu does this. Before each frame, the main loop waits out the rest of
    /// the frame's share of a second. The wait counts from when the last frame was due, so the
    /// rate holds though a wait ends late. Once frames fall a whole share behind, it counts from
    /// the frame's start, so no burst follows a slow frame. Ticks go on in real time however fast
    /// frames come.
    ///
    /// - `--max-fps` sets it at the start.
    /// - In a development build, the title bar's settings
    ///   ([`DevUi::settings`](crate::DevUi::settings)) set it and keep it for the user. In an app
    ///   that embeds a game, they also set [`game_max_fps`](Self::game_max_fps).
    /// - Headless runs (as fast as they can, or `--real-time`) ignore it.
    /// - Embedded runs take their tool's cap ([`gg_api::ViewportSettings::max_fps`]).
    pub fn set_max_fps(&mut self, max: Option<NonZeroU32>) {
        self.output.max_fps = max;
    }

    /// Whether a windowed run presents at the display's refresh rate ([`set_vsync`]).
    ///
    /// [`set_vsync`]: Self::set_vsync
    pub fn vsync(&self) -> bool {
        self.output.vsync
    }

    /// Presents at the display's refresh rate from the next frame, or as fast as frames render.
    ///
    /// A game's settings menu does this, beside [`set_max_fps`](Self::set_max_fps). Presenting at
    /// the refresh rate never tears, and frames that render within a refresh don't judder.
    /// [`Window::refresh_rate`] says what the rate is.
    /// Off, frames tear on drivers that have no way around it, and
    /// [`vsync_forced`](Self::vsync_forced) says where it can't be off.
    ///
    /// - A build without `dev` starts with it on, and so does any on macOS, unless `--max-fps` sets
    ///   a cap.
    /// - `--vsync` sets it at the start. In a development build, the settings' Match monitor sets
    ///   it after.
    /// - Changing it rebuilds the swapchain. Headless and embedded runs ignore it.
    pub fn set_vsync(&mut self, vsync: bool) {
        self.output.vsync = vsync;
    }

    /// The cap on frames a second that the title bar's settings set on the game an app shows.
    ///
    /// See [`App::embeds_game`](crate::App::embeds_game). The app sends the cap to the game in its
    /// viewport ([`gg_api::ViewportSettings::max_fps`]). `None` while uncapped.
    #[cfg(feature = "dev")]
    pub fn game_max_fps(&self) -> Option<NonZeroU32> {
        self.dev.game_max_fps
    }

    /// Sets [`game_max_fps`](Self::game_max_fps), as when another client caps the game.
    ///
    /// A cap other than the one in force ends the settings' Match monitor.
    #[cfg(feature = "dev")]
    pub fn set_game_max_fps(&mut self, max: Option<NonZeroU32>) {
        if max != self.dev.game_max_fps {
            self.dev.game_max_fps = max;
            self.dev.game_matches_monitor = false;
        }
    }

    /// The render scale that the title bar's settings set on the game an app shows.
    ///
    /// See [`App::embeds_game`](crate::App::embeds_game). The app sends the scale to the game in
    /// its viewport ([`gg_api::ViewportSettings::render_scale`]). `None` for the game's own scale.
    #[cfg(feature = "dev")]
    pub fn game_render_scale(&self) -> Option<f32> {
        self.dev.game_render_scale
    }

    /// Sets [`game_render_scale`](Self::game_render_scale), as when another client scales the game.
    ///
    /// A scale outside [`MIN_RENDER_SCALE`](crate::MIN_RENDER_SCALE) to 1 is the game's to refuse,
    /// like the game refuses the viewport settings that carry it.
    #[cfg(feature = "dev")]
    pub fn set_game_render_scale(&mut self, scale: Option<f32>) {
        self.dev.game_render_scale = scale;
    }

    /// Whether the world holds still: frames go on, but no tick runs ([`hold_world`]).
    ///
    /// [`hold_world`]: Self::hold_world
    pub fn world_held(&self) -> bool {
        self.ui.front.held && !self.session.networked
    }

    /// Holds the world still from the next frame, as behind a pause menu, or lets it go on.
    ///
    /// No tick runs meanwhile, so nothing in the simulation knows of it: a recording, a replay and
    /// the world's hash go as if the time hadn't passed. The world's sounds hold where they are and
    /// go on with it, and none starts meanwhile. Music and the interface's sounds play on. Rumbles
    /// stop ([`rumble`](Self::rumble)). Layers still get events and updates, and what they queue
    /// waits for the next tick. The tool API's `step` and a held `input` still run the ticks they
    /// ask for. A run in a session never holds, because its other players play on.
    /// The engine's [`FrontEnd`](crate::FrontEnd) holds it while its pause menu shows, so a game
    /// with one needn't.
    pub fn hold_world(&mut self, held: bool) {
        self.ui.front.held = held;
    }

    /// Whether the [front end](crate::FrontEnd)'s menus show over the game: its title, its menus,
    /// its pause, or the dark that a level loads in.
    ///
    /// A game draws its own HUD and screens only while they don't, because the menus are there
    /// instead. Its world plays on behind the title and the menus, and holds behind the pause.
    pub fn in_menus(&self) -> bool {
        self.ui.front.takes_input
    }

    /// Whether the run opens its game's [front end](crate::FrontEnd), so that Escape pauses.
    ///
    /// A player's run does. A tool's, a headless one and a server's don't, unless `--menu` asks, so
    /// what only a player should see, such as a fade, can stay out of what tools capture.
    pub fn has_menus(&self) -> bool {
        self.ui.front.opens != Opens::Asleep
    }

    /// Says whether leaving the level now would lose something the player did.
    ///
    /// The [front end](crate::FrontEnd) then asks before its pause menu restarts or leaves, and
    /// before the window closes. A game says so as it's played, and takes it back as it saves. A
    /// scene the front end opens starts with nothing to lose.
    pub fn set_unsaved(&mut self, unsaved: bool) {
        self.ui.front.unsaved = unsaved;
    }

    /// What [`set_unsaved`](Self::set_unsaved) said.
    pub(crate) fn unsaved(&self) -> bool {
        self.ui.front.unsaved
    }

    /// Ends the run before its next frame, for a game's Quit.
    ///
    /// This is like closing the run's window when no layer handles that. Embedded in a tool, as in
    /// the editor's Play, it instead stops the copy of the world as edited that plays, like the
    /// tool API's `stop`.
    pub fn exit(&mut self) {
        self.run.exiting = true;
    }

    /// Whether a layer has asked the run to end, by [`exit`](Self::exit) or [`fail`](Self::fail).
    pub fn exiting(&self) -> bool {
        self.run.exiting
    }

    /// Takes back an [`exit`](Self::exit), but not a [`fail`](Self::fail), for
    /// [`api::stop_at_exit`](crate::api::stop_at_exit). Returns whether it took one back.
    #[cfg(feature = "dev")]
    pub(crate) fn take_back_exit(&mut self) -> bool {
        let taken = self.run.exiting && !self.run.failed;
        if taken {
            self.run.exiting = false;
        }
        taken
    }

    /// Like [`exit`](Self::exit), but logs `error` at once by its code.
    ///
    /// Use it instead of a panic for what a layer can't go on without, such as a script or scene
    /// that doesn't load. The layers still detach and the run logs `engine.perf`. It doesn't log
    /// `Exited cleanly`, and its status is 1. A replay logs the error too. A replay's status says
    /// whether its hashes matched.
    pub fn fail(&mut self, error: Error) {
        gg_core::log_error!(error);
        self.end_failed();
    }

    /// Ends the run like [`fail`](Self::fail), with the error already logged.
    pub(crate) fn end_failed(&mut self) {
        self.run.exiting = true;
        self.run.failed = true;
    }

    /// The paths of the files the game's package holds, in the order of the paths' bytes.
    ///
    /// The package is from [`App::from_package`](crate::App::from_package), or a project's game
    /// built without `dev`. Each path is joined to the asset root, the way layers name files for
    /// [`Scripts::load`](crate::Scripts::load), [`load_scene_file`](Self::load_scene_file) and
    /// adds such as [`add_texture`](Self::add_texture). None for a run that reads the disk. A
    /// player loads a game's scripts by these paths, running a game without its code.
    pub fn package_files(&self) -> Vec<PathBuf> {
        self.project.files.paths()
    }

    /// Shows `dialog`, the OS's file dialog, modal over the main window, and returns the path
    /// chosen.
    ///
    /// `None` if cancelled, or if there's no window (headless runs and tests). It's for tools'
    /// menus, from [`Layer::dev_ui`]. Frames pause while it's open, and the render thread finishes
    /// the frame it has. No frame's time counts the pause: the next update gets none, like the
    /// first update after a restore from minimized.
    #[cfg(feature = "dev")]
    pub fn pick_file(
        &mut self,
        dialog: &crate::dialog::FileDialog<'_>,
    ) -> Option<std::path::PathBuf> {
        let Some(window) = &self.output.window else {
            tracing::debug!(
                code = codes::ENGINE_NO_DIALOG.as_str(),
                title = dialog.title,
                "No window to show the file dialog {:?} over, so it isn't shown",
                dialog.title
            );
            return None;
        };
        let waiting = crate::api::waiting(crate::api::Waiting::Dialog);
        let picked = dialog.show(&window.raw);
        drop(waiting);
        self.frame.paused = true;
        tracing::debug!(
            title = dialog.title,
            picked = picked.as_ref().map(|path| path.display().to_string()),
            "File dialog closed"
        );
        picked
    }
}
