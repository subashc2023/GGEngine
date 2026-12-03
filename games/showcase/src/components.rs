//! The showcase's components, which its scenes give entities.

use gg_engine::Look;
use gg_engine::ecs::Writable;
use gg_engine::prelude::*;
#[cfg(doc)]
use gg_engine::{AnimationStates, Joint3D, ParticleEmitter, Text};

/// A sound of the showcase's, which a [`Chime`] rings.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub(crate) enum Tone {
    /// `sounds/bell.wav`, a struck bell.
    #[default]
    Bell,
    /// `sounds/pluck.wav`, a plucked string.
    Pluck,
}

/// Rings its tone from its entity every `every` seconds of the world's ticks.
/// It is the chimes of `sounds.ron` and `listen.ron`. A `Circle` on the entity flashes as it rings.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Chime {
    /// What it rings.
    pub(crate) tone: Tone,
    /// The seconds between its rings.
    #[reflect(min = 0.05, default = 1.0)]
    pub(crate) every: f32,
    /// The seconds since it last rang. A negative value is a wait before its first ring.
    pub(crate) time: f32,
}

/// Bursts its entity's [`ParticleEmitter`] every `every` seconds of the world's ticks.
/// It raises the emitter's count of bursts. It is the sparks of `particles.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Burster {
    /// The seconds between its bursts.
    #[reflect(min = 0.05, default = 1.0)]
    pub(crate) every: f32,
    /// The seconds since it last burst. A negative value is a wait before its first burst.
    pub(crate) time: f32,
}

/// Plays `music/loop.ogg` while its entity is in the world, in `music.ron`.
/// The music fades in, fades out once no jukebox is left, and plays on through a pause.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Jukebox {
    /// How loud the music's bus plays the music: 1 is as loud as the music is, and 0 is silent.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub(crate) volume: f32,
}

/// Has the showcase draw its HUD on the view's canvas while its entity is in the world.
/// It is used in `ui.ron`. Clicks on its button reach the world as commands.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Hud {
    /// The ticks it has been in the world for.
    pub(crate) ticks: u32,
    /// The clicks on its button.
    pub(crate) clicks: u32,
}

/// Has the showcase draw `ui/menu.ui` and give it input while its entity is in the world.
///
/// It is used in `menu.ron`. The menu's presses reach the world as commands, and the commands
/// record them here.
#[derive(Clone, Debug, PartialEq, Component)]
pub(crate) struct Menu {
    /// The ticks it has been in the world for.
    pub(crate) ticks: u32,
    /// The presses of its buttons and of back, then the name of the last one pressed.
    pub(crate) presses: u32,
    pub(crate) pressed: String,
}

/// Has the showcase draw `ui/widgets.ui` and give it input while its entity is in the world.
///
/// It is used in `widgets.ron`. The widgets' changes reach the world as commands, and the commands
/// record the last change here.
#[derive(Clone, Debug, PartialEq, Component)]
pub(crate) struct Widgets {
    /// How many changes and presses there have been, then the last: a widget's name and value.
    pub(crate) changes: u32,
    pub(crate) changed: String,
}

/// Has the showcase draw `ui/dialogue.ui` and give it input while its entity is in the world.
///
/// It is used in `talk.ron`, whose `Talker` script sets what the UI shows and reads its choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub(crate) struct Dialogue;

/// Has the game's shader, `shaders/plasma.slang`, draw its entity as a unit square of drifting
/// waves, once the world ticks. It is used in `shader.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Plasma {
    /// What the waves' colors are multiplied by, in linear RGB. Its alpha is unused.
    #[reflect(default = Vec4::ONE)]
    pub(crate) tint: Vec4,
    /// How many waves cross the square.
    #[reflect(min = 0.0, default = 1.0)]
    pub(crate) cells: f32,
    /// How fast the waves drift: 1 is a radian a second.
    #[reflect(default = 1.0)]
    pub(crate) speed: f32,
}

/// Has its entity's [`Text`] give `of`'s state machine's state and `speed`, in `states.ron`.
/// The text reads like `Move  ·  speed 3.3`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct StateLabel {
    /// The entity whose [`AnimationStates`] it tells of.
    pub(crate) of: Option<Entity>,
}

/// Stretches its entity, a model a unit tall along Y, between the anchors of the [`Joint3D`] on it.
/// It is the rope of `joints.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Tether {
    /// How wide and deep it is.
    #[reflect(min = 0.0, default = 0.03)]
    pub(crate) thickness: f32,
}

/// Fires its entity, a body, from `from` every `every` seconds of the world's ticks.
/// It is the balls of `joints.ron`, fired at a thin plate.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Launch {
    /// Where it's fired from.
    pub(crate) from: Vec3,
    /// How fast it's fired, in units a second.
    pub(crate) velocity: Vec3,
    /// The seconds between its firings.
    #[reflect(min = 0.05, default = 1.0)]
    pub(crate) every: f32,
    /// The seconds since it was last fired. A negative value is a wait before its first firing.
    pub(crate) time: f32,
}

/// A machine of `factory.ron`: it takes an item from the front of its `input` line, crafts for
/// `ticks` ticks, and puts what it `makes` at the start of its `output` line.
///
/// - Without an input it mines, making from nothing; without an output it sinks what it takes.
/// - It sleeps ([`Asleep`](gg_engine::Asleep)) while it crafts, and until its input's front wakes
///   it while starved: its input line should name it in `wakes`. While its output is full, it
///   tries again every 8 ticks.
/// - A [`Power`](gg_engine::Power) on its entity slows it to its network's satisfaction.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub(crate) struct Crafter {
    /// The line it takes from, if any.
    pub(crate) input: Option<Entity>,
    /// The line it puts on, if any.
    pub(crate) output: Option<Entity>,
    /// The kind of item it makes.
    pub(crate) makes: u32,
    /// Ticks a craft takes at full power.
    #[reflect(min = 1, default = 32)]
    pub(crate) ticks: u32,
    /// The tick its craft is done at, while it crafts.
    pub(crate) done_at: Option<u64>,
    /// How many it has made.
    pub(crate) made: u32,
}

impl Component for Crafter {
    fn cleared() -> &'static [&'static str] {
        &["input", "output"]
    }
}

impl Writable for Crafter {}

/// The ore of `colony.ron`'s grid: its entity's [`TileMap`](gg_engine::TileMap) tiles of `ore`,
/// each mined by a [`Job`](gg_engine::Job) the showcase posts, and growing back once mined.
///
/// - A mined tile becomes `ground`, and grows back `regrow` ticks later, once no colonist stands
///   on it.
/// - Its jobs are of `kind`, taking `work` ticks, worked from beside the tile.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub(crate) struct Quarry {
    /// The ore's character, and the ground's a mined tile becomes.
    pub(crate) ore: String,
    pub(crate) ground: String,
    /// The kind of job that mines it, and its ticks of work.
    pub(crate) kind: u32,
    #[reflect(min = 1, default = 90)]
    pub(crate) work: u32,
    /// Ticks a mined tile takes to grow back.
    #[reflect(min = 1, default = 1200)]
    pub(crate) regrow: u32,
    /// Tiles mined and not grown back, oldest first: each its column, row and the tick it grows
    /// back at.
    pub(crate) mined: Vec<[i64; 3]>,
}

impl Component for Quarry {}

impl Writable for Quarry {}

/// Registers the game's own components with `world`, and the engine's [`Look`], which the engine
/// leaves to games.
/// Its scenes, the Inspector's Add Component and the tool API then know them before any entity has
/// one.
pub(crate) fn register(world: &mut World) -> Result<(), Error> {
    world.register_all::<(Chime, Burster, Jukebox, Hud, Menu, Widgets, Plasma, Look)>()?;
    world.register_all::<(StateLabel, Tether, Launch, Dialogue, Crafter, Quarry)>()
}
