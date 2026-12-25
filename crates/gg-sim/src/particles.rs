//! Particles: emitters are components of the world, and their particles belong to the frames.
//!
//! Each frame emits what the world's time owes each emitter since the frame before. `gg-renderer`
//! writes and draws it. So no hash, snapshot, scene, recording or rollback holds a particle, just
//! as none holds the frames' copies of where entities were.

use gg_core::math::{Vec3, Vec4};
pub use gg_renderer::EmitterShape;
#[cfg(doc)]
use gg_renderer::MAX_PARTICLES;

use crate::{Component, Entity, Reflect, Texture, Tick, World};

/// How an emitter's particles go over what's behind them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum ParticleBlend {
    /// By their alpha, like smoke, dust and water.
    #[default]
    Alpha,
    /// Adding their light, by their alpha, like fire, sparks and glows. A color past 1 is brighter.
    Additive,
}

/// Emits particles from where its entity draws (ancestors carry it).
///
/// Only the emitter is in the world, as an ordinary component: saved in scenes, editable, read by
/// the world hash. The frames own the particles.
///
/// - Births: `rate` a second, evenly. Particle `n` is born `n / rate` seconds of world time after
///   the emitter first draws. It is born at the emitter's position then, interpolated between the
///   frames around it.
/// - Bursts: `burst_size` particles at once each time a tick raises `burst_count`.
/// - Motion is a closed form of age, so frames between birth and now don't matter. It covers birth
///   velocity under `acceleration` and `drag`, and size, color, turn and cell by age over lifetime.
/// - World time stops while the simulation is paused or stopped, and so do particles. Headless
///   frames draw the same particles every run.
/// - Each particle's randomness hashes its emitter's ID and its number.
///
/// Particles outlive their emitter. Once a frame doesn't draw the emitter (its entity is gone, or
/// lost the component), its particles live out their lifetimes with births stopped, where they
/// are. They draw last of the world's draws, whatever their z. World time going back more
/// than a tick, like the tool API's `stop` does, lets go of them. A drawn emitter's births then
/// restart.
///
/// A one-shot effect adds [`DespawnWhenDone`], so its entity leaves the world once its particles
/// are gone.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct ParticleEmitter {
    /// Particles born a second: 0 for only bursts.
    #[reflect(min = 0.0, default = 20.0)]
    pub rate: f32,
    /// Particles per burst, at most [`MAX_PARTICLES`].
    pub burst_size: u32,
    /// How many times it has burst.
    ///
    /// A game raises it in a tick to burst. Each frame bursts once per increase. The burst is born
    /// at the latest tick's end, where that tick left the emitter. A rollback or correction that
    /// reruns the tick bursts once. One that lowers the count bursts none. A spawned emitter with a
    /// raised count bursts on its first draw.
    pub burst_count: u32,
    /// Least and most lifetime in seconds; each particle gets a random value between.
    #[reflect(min = 0.0, default = LIFETIME)]
    pub lifetime: [f32; 2],
    /// Least and most birth speed along the shape's direction, in world units a second, at any
    /// entity scale.
    #[reflect(default = SPEED)]
    pub speed: [f32; 2],
    /// Where particles are born and which way they go.
    pub shape: EmitterShape,
    /// Acceleration in world units a second squared. Gravity is (0, -9.81, 0). Fire rises.
    pub acceleration: Vec3,
    /// The share of velocity lost a second, by linear drag: 0 for none.
    #[reflect(min = 0.0)]
    pub drag: f32,
    /// Size across, in world units, at birth and at death. It changes over the particle's life.
    #[reflect(min = 0.0, default = SIZE)]
    pub size: [f32; 2],
    /// Linear RGBA at birth and at death, alpha not multiplied in.
    ///
    /// It changes over the particle's life. Past 1 is light, like fire.
    #[reflect(color, default = COLOR)]
    pub color: [Vec4; 2],
    /// Least and most turn a second, counterclockwise as seen.
    ///
    /// Each particle gets a random value between, from a random starting turn.
    #[reflect(degrees)]
    pub spin: [f32; 2],
    /// Seconds of motion each particle's length spans, along its velocity as seen: 0 for none.
    ///
    /// Sparks and rain streak. A stretched particle lies along its motion, behind where it is, and
    /// doesn't spin.
    #[reflect(min = 0.0)]
    pub stretch: f32,
    /// World units over which each particle fades out in front of what's opaque behind it: 0 for
    /// none.
    ///
    /// Smoke and fire that cross a floor or wall then show no hard line there. They fade only
    /// against models and cut sprites, which hide what's behind them, and not where nothing is.
    #[reflect(min = 0.0)]
    pub softness: f32,
    /// What a particle shows, tinted by its color. None is a soft disc, brightest at its middle.
    pub texture: Option<Texture>,
    /// Cells across and down the texture, cut evenly. A particle plays through them over its
    /// life, row by row from the top left. `[1, 1]` is the whole texture.
    #[reflect(min = 1, default = CELLS)]
    pub cells: [u32; 2],
    /// Whether particles go over what's behind them by their alpha, or add their light.
    pub blend: ParticleBlend,
    /// Whether the scene's light falls on them, as on smoke, dust and spray. Off, they show their
    /// color in any light, as fire and sparks do.
    ///
    /// A lit particle's color is the share of light it scatters, alike every way: near 1 for steam,
    /// about 0.3 for sooty smoke. The sky, bounce light and lights reach it past what shadows them.
    /// It casts no shadow. In a world with no light, it shows its color.
    pub lit: bool,
}

/// The default emitter's lifetimes, speeds, sizes, colors and cells, and the fields' defaults.
const LIFETIME: [f32; 2] = [1.0, 2.0];
const SPEED: [f32; 2] = [1.0, 2.0];
const SIZE: [f32; 2] = [0.2, 0.05];
const COLOR: [Vec4; 2] = [Vec4::ONE, Vec4::new(1.0, 1.0, 1.0, 0.0)];
const CELLS: [u32; 2] = [1, 1];

impl Default for ParticleEmitter {
    /// 20 particles a second: white discs that fade out as they shrink.
    ///
    /// They go up from a small cone and live a second or two.
    fn default() -> Self {
        Self {
            rate: 20.0,
            burst_size: 0,
            burst_count: 0,
            lifetime: LIFETIME,
            speed: SPEED,
            shape: EmitterShape::default(),
            acceleration: Vec3::ZERO,
            drag: 0.0,
            size: SIZE,
            color: COLOR,
            spin: [0.0; 2],
            stretch: 0.0,
            softness: 0.0,
            texture: None,
            cells: CELLS,
            blend: ParticleBlend::Alpha,
            lit: false,
        }
    }
}

impl ParticleEmitter {
    /// The most lifetime in ticks: infinite for one that isn't finite, and 0 for none.
    fn lifetime_ticks(&self) -> f64 {
        let lifetime = f64::from(self.lifetime[0].max(self.lifetime[1]));
        if lifetime.is_nan() || lifetime <= 0.0 {
            return 0.0;
        }
        lifetime / Tick::DT.as_secs_f64()
    }
}

/// `emitter`'s most lifetime in ticks: infinite for one that isn't finite, and 0 for none.
#[doc(hidden)]
pub fn lifetime_ticks(emitter: &ParticleEmitter) -> f64 {
    emitter.lifetime_ticks()
}

/// Despawns its entity, with its descendants, once its [`ParticleEmitter`] is done: for a one-shot
/// effect, such as an explosion or a hit's sparks.
///
/// Done is a `rate` of 0 and no burst for as long as the most lifetime, plus a tick, so the last
/// burst has drawn. [`step_animation`](crate::step_animation) counts that in `quiet` and despawns
/// the entity at a tick, so peers and replays agree. An entity without an emitter stays.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct DespawnWhenDone {
    /// Ticks since its emitter last bore particles: since its `rate` was more than 0, or its
    /// `burst_count` was other than `bursts`.
    pub quiet: u32,
    /// The emitter's `burst_count` that `quiet` counts from. Another count starts `quiet` again.
    pub bursts: u32,
}

/// Despawns the entities of `world` that are done, per [`DespawnWhenDone`], as a system at a tick.
///
/// It steps each one's `quiet`. It allocates only while it despawns.
pub(crate) fn finish_emitters(world: &mut World) {
    let mut done = None::<Vec<Entity>>;
    let finishing = world.query_mut::<(Entity, &ParticleEmitter, &mut DespawnWhenDone)>();
    for (entity, emitter, finish) in finishing {
        if emitter.rate > 0.0 || emitter.burst_count != finish.bursts {
            finish.quiet = 0;
            finish.bursts = emitter.burst_count;
            continue;
        }
        finish.quiet = finish.quiet.saturating_add(1);
        // A tick past the lifetime: the last burst's tick may end after the frame that drew it.
        if f64::from(finish.quiet) > emitter.lifetime_ticks() + 1.0 {
            done.get_or_insert_with(Vec::new).push(entity);
        }
    }
    for entity in done.into_iter().flatten() {
        // A descendant despawned earlier in the loop is already gone.
        #[expect(
            clippy::let_underscore_must_use,
            reason = "an entity an earlier despawn took is already gone"
        )]
        let _ = world.despawn(entity);
    }
}
