//! The showcase's components, which its scenes give entities.

use crate::clouds::Cloudbank;
use gg_engine::ecs::Writable;
use gg_engine::prelude::*;
#[cfg(doc)]
use gg_engine::{AnimationStates, Joint3D, ParticleEmitter, Text};
use gg_engine::{Look, Prefab};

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
/// It is the chimes of `sound.ron`. A `Circle` on the entity flashes as it rings.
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
/// It raises the emitter's count of bursts. It is the sparks of `night.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Burster {
    /// The seconds between its bursts.
    #[reflect(min = 0.05, default = 1.0)]
    pub(crate) every: f32,
    /// The seconds since it last burst. A negative value is a wait before its first burst.
    pub(crate) time: f32,
}

/// Plays `music/loop.ogg` while it applies ([`shown`]), in `sound.ron`'s Music view.
/// The music fades in, fades out once no jukebox applies, and plays on through a pause.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Jukebox {
    /// How loud the music's bus plays the music: 1 is as loud as the music is, and 0 is silent.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub(crate) volume: f32,
}

/// Has the showcase draw its HUD on the view's canvas while it applies ([`shown`]).
/// It is used in `interface.ron`. Clicks on its button reach the world as commands.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Hud {
    /// The ticks it has been in the world for.
    pub(crate) ticks: u32,
    /// The clicks on its button.
    pub(crate) clicks: u32,
}

/// Has the showcase draw `ui/dialogue.ui` and give it input while its entity is in the world.
///
/// It is used in `talk.ron`, whose `Talker` script sets what the UI shows and reads its choices.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub(crate) struct Dialogue;

/// Has the showcase draw the world's navmesh and its agents' paths while it applies ([`shown`]).
///
/// It is used in `navigation.ron`, whose navmesh is what it shows. Elsewhere the lines would cover
/// play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub(crate) struct NavmeshLines;

/// Has the showcase draw `ui/themes.ui` and give it input while it applies ([`shown`]).
///
/// It is used in `interface.ron`. Alt on the page swaps the theme, as a command. Each press and
/// change on the page reaches the world as a command too, which records it here.
#[derive(Clone, Debug, PartialEq, Component)]
pub(crate) struct Themes {
    /// Whether the run's theme is `ui/brutal.theme`, and not the engine's own look.
    pub(crate) brutal: bool,
    /// The ticks it has been in the world for.
    pub(crate) ticks: u32,
    /// How many presses and changes there have been, then the last: a control's name, then its
    /// value or `pressed`. Back is `back pressed`.
    pub(crate) changes: u32,
    pub(crate) changed: String,
}

/// Has the game's shader, `shaders/plasma.slang`, draw its entity as a unit square of drifting
/// waves, once the world ticks. It is used in `sprites.ron`.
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

/// Has its entity's [`Text`] give `of`'s state machine's state and `speed`, in `fox.ron`.
/// The text reads like `Move  ·  speed 3.3`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct StateLabel {
    /// The entity whose [`AnimationStates`] it tells of.
    pub(crate) of: Option<Entity>,
}

/// Stretches its entity, a model a unit tall along Y, between the anchors of the [`Joint3D`] on it.
/// It is the rope of `physics3d.ron`.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Tether {
    /// How wide and deep it is.
    #[reflect(min = 0.0, default = 0.03)]
    pub(crate) thickness: f32,
}

/// Fires its entity, a body, from `from` every `every` seconds of the world's ticks.
/// It is the balls of `physics3d.ron`, fired at a thin plate.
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

/// Makes its entity's camera a view of its scene, which the views' bar shows as a tab named by the
/// entity's `Name`, in `order`.
///
/// - Keys 1 to 9 pick the views of `order` 1 to 9, and 0 the tenth. V and a pad's Select pick the
///   next, round. Each pick is a [`Command::View`](crate::Command::View).
/// - An [`Environment`](gg_engine::Environment) on the camera's entity applies while the view sees
///   through it.
/// - So do the showcase's [`Hud`], [`Themes`] and [`Jukebox`] there ([`shown`]).
///
/// A scene's views have orders of their own.
#[derive(Clone, Debug, PartialEq, Component)]
pub(crate) struct View {
    /// Its place in the bar, from 1 at the left.
    #[reflect(min = 1, default = 1)]
    pub(crate) order: u32,
    /// What the caption card says the view shows, in one sentence.
    pub(crate) caption: String,
}

/// Makes a [`View`]'s camera show a prefab of its own: while the view sees through it, the world
/// holds the prefab's instance in place of the other views' scenery.
///
/// A pick of the view ([`Command::View`](crate::Command::View)) takes the other views' scenery's
/// instances away, then spawns this one's at the identity unless the world holds one. So views
/// whose parts would light each other wherever they stood, as suns do, share one place. And a still
/// view's traced paths add up, though another view's parts move. The scene holds its primary view's
/// instance.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub(crate) struct Scenery {
    /// What the view shows: none for nothing of its own.
    pub(crate) prefab: Option<Prefab>,
}

/// `world`'s first `T` that applies now: one on an entity without a camera, or on the primary
/// camera's. So a [`View`]'s own `T` applies only while the view sees through it.
pub(crate) fn shown<T: Component>(world: &World) -> Option<&T> {
    let applies = |entity| {
        world
            .get::<Camera>(entity)
            .is_none_or(|camera| camera.primary)
    };
    let mut found = world.query::<(Entity, &T)>();
    found.find(|&(entity, _)| applies(entity)).map(|(_, t)| t)
}

/// Registers the game's own components with `world`, and the engine's [`Look`], which the engine
/// leaves to games.
/// Its scenes, the Inspector's Add Component and the tool API then know them before any entity has
/// one.
pub(crate) fn register(world: &mut World) -> Result<(), Error> {
    world.register_all::<(
        Chime,
        Burster,
        Jukebox,
        Hud,
        Plasma,
        Look,
        NavmeshLines,
        Cloudbank,
    )>()?;
    world.register_all::<(
        StateLabel,
        Tether,
        Launch,
        Dialogue,
        Themes,
        Quarry,
        View,
        Scenery,
    )>()
}
