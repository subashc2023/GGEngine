//! Particles: emitters are components of the world, and their particles belong to the frames.
//!
//! Each frame emits what the world's time owes each emitter since the frame before. `gg-renderer`
//! writes and draws it. So no hash, snapshot, scene, recording or rollback holds a particle, just
//! as none holds the frames' copies of where entities were.

use std::collections::HashMap;

use gg_core::math::{DVec3, Mat4, Vec3, Vec4};
pub use gg_renderer::EmitterShape;
use gg_renderer::{Births, Bursts, Draws, Emission, MAX_PARTICLES, Particles};

use crate::{Component, Entity, EntityId, Reflect, Texture, Tick, World};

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
    /// What a particle shows, tinted by its color. None is a soft disc, brightest at its middle.
    pub texture: Option<Texture>,
    /// Cells across and down the texture, cut evenly. A particle plays through them over its
    /// life, row by row from the top left. `[1, 1]` is the whole texture.
    #[reflect(min = 1, default = CELLS)]
    pub cells: [u32; 2],
    /// Whether particles go over what's behind them by their alpha, or add their light.
    pub blend: ParticleBlend,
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
            texture: None,
            cells: CELLS,
            blend: ParticleBlend::Alpha,
        }
    }
}

impl ParticleEmitter {
    /// What the renderer takes of the emitter, beside its frame's births and bursts.
    fn emission(&self) -> Emission {
        Emission {
            shape: self.shape,
            speed: self.speed,
            lifetime: self.lifetime,
            spin: self.spin,
            acceleration: self.acceleration,
            drag: self.drag,
            size: self.size,
            color: self.color,
            texture: self.texture,
            cells: self.cells,
            additive: self.blend == ParticleBlend::Additive,
        }
    }

    /// The most lifetime in ticks: infinite for one that isn't finite, and 0 for none.
    fn lifetime_ticks(&self) -> f64 {
        let lifetime = f64::from(self.lifetime[0].max(self.lifetime[1]));
        if lifetime.is_nan() || lifetime <= 0.0 {
            return 0.0;
        }
        lifetime / Tick::DT.as_secs_f64()
    }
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

/// The world's time for a frame.
///
/// `ticked` is the ticks run. Bursts and an emitter's first birth are born at the latest tick's
/// end. `drawn` is the frame's time in ticks, `alpha` through the latest tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clock {
    pub ticked: u64,
    pub drawn: f64,
}

impl Clock {
    /// The time at `alpha` through the latest of `ticks` ticks. It is 0 before any tick.
    pub fn new(ticks: u64, alpha: f32) -> Self {
        Self {
            ticked: ticks,
            drawn: (ticks as f64 - 1.0 + f64::from(alpha)).max(0.0),
        }
    }
}

/// The frames' state of emitters by entity ID, outside the world.
///
/// An emitter a frame doesn't draw lingers: [`finish`](Emitters::finish) draws its particles,
/// with no births, until the last could have died. Its state is dropped then, or as the scene
/// changes.
#[derive(Default)]
pub struct Emitters {
    by_id: HashMap<EntityId, Emitting>,
    /// The world's count of scene changes as the last frame had it.
    scene: u64,
    /// Frames begun. Each emitter's `seen` is the number of a frame.
    frame: u64,
    /// The last frame's origin. Each `from` is relative to it.
    origin: DVec3,
    /// The emitters [`finish`](Self::finish) draws, kept so it doesn't allocate.
    lingering: Vec<EntityId>,
}

/// What a frame emits an emitter's particles from.
#[derive(Clone, Copy, Debug)]
struct Emitting {
    seen: u64,
    /// Births at `rate` started at `start` world ticks, numbered from `base`.
    ///
    /// Birth `n` is at `start + (n - base) * every(rate)`.
    start: f64,
    base: u64,
    rate: f32,
    /// Births so far, which is the next birth's number.
    emitted: u64,
    /// The burst count the frame before saw. It is 0 before any frame drew the emitter.
    burst_count: u32,
    /// Where the frame before drew the emitter, and that frame's world time in ticks.
    from: Mat4,
    then: f64,
    /// The world time in ticks by which every particle born so far has died: infinite for an
    /// emitter whose lifetime isn't finite.
    until: f64,
    /// The last drawn emitter's most alive at once and emission, which its lingering draws by.
    most: u32,
    emission: Emission,
}

impl Emitters {
    /// Begins a frame relative to `origin`, of a world whose scene has changed `scene` times.
    ///
    /// It moves the emitters' last positions into `origin`'s space. Those of another scene are let
    /// go of, so their particles don't drift through this one.
    pub fn begin(&mut self, origin: DVec3, scene: u64) {
        self.frame += 1;
        if std::mem::replace(&mut self.scene, scene) != scene {
            self.by_id.clear();
        }
        let moved = (self.origin - origin).as_vec3();
        self.origin = origin;
        if moved != Vec3::ZERO {
            let moved = Mat4::from_translation(moved);
            #[expect(
                clippy::iter_over_hash_type,
                reason = "each emitter moves apart from the others"
            )]
            for emitting in self.by_id.values_mut() {
                emitting.from = moved * emitting.from;
            }
        }
    }

    /// This frame's particles of `emitter` (entity `id`), per [`ParticleEmitter`].
    ///
    /// `drawn` is the emitter's draw position, and `ticked` is where the latest tick left it.
    ///
    /// - Births: those due by `clock` since the last frame, placed between the two draws. The
    ///   oldest drop past the most alive at once.
    /// - Bursts: one per rise of the emitter's count, born at the latest tick's end.
    pub fn emit(
        &mut self,
        id: EntityId,
        emitter: &ParticleEmitter,
        drawn: Mat4,
        ticked: Mat4,
        clock: Clock,
    ) -> Particles {
        let (now, latest) = (clock.drawn, clock.ticked as f64);
        // NaN and less than 0 count as none.
        let rate = if emitter.rate > 0.0 && emitter.rate.is_finite() {
            emitter.rate
        } else {
            0.0
        };
        let size = emitter.burst_size.min(MAX_PARTICLES);
        let lifetime = emitter.lifetime[0].max(emitter.lifetime[1]).max(0.0);
        let alive = (f64::from(rate) * f64::from(lifetime)).ceil();
        // Saturating: infinity exceeds any count.
        let most = (alive as u32).saturating_add(size);
        let emission = emitter.emission();
        let started = Emitting {
            seen: self.frame,
            start: latest,
            base: 0,
            rate,
            emitted: 0,
            burst_count: 0,
            from: drawn,
            then: now,
            until: latest,
            most,
            emission,
        };
        let mut fresh = false;
        let emitting = self.by_id.entry(id).or_insert_with(|| {
            fresh = true;
            started
        });
        // The world's time went back further than the tick a pause's end draws back by, like the
        // tool API's `stop` does. Births start again as if new. The burst count is kept.
        if !fresh && now < emitting.then - 1.0 {
            fresh = true;
            *emitting = Emitting {
                burst_count: emitting.burst_count,
                ..started
            };
        }
        emitting.seen = self.frame;
        // A rate changed. Births go on at the new rate from where the next birth was due at the old
        // rate. If the old rate was none, they go on from the latest tick's end.
        if rate.to_bits() != emitting.rate.to_bits() {
            let old = emitting.rate;
            let since = (emitting.emitted - emitting.base) as f64;
            emitting.start = if old > 0.0 {
                emitting.start + since * every(old)
            } else {
                latest
            };
            emitting.base = emitting.emitted;
            emitting.rate = rate;
        }
        let limit = most.min(MAX_PARTICLES);
        let births = births(emitting, now, drawn, limit);
        let bursts = bursts(emitting, emitter.burst_count, size, latest, ticked, limit);
        emitting.from = drawn;
        emitting.then = now;
        // Births and bursts are born by the latest tick's end.
        emitting.until = latest + emitter.lifetime_ticks();
        emitting.most = most;
        emitting.emission = emission;
        Particles {
            id: id.get(),
            fresh,
            most,
            now,
            tick: Tick::DT.as_secs_f32(),
            births,
            bursts,
            emission,
        }
    }

    /// Ends a frame at `clock`: draws into `draws` the particles of each emitter the frame didn't
    /// draw, until the last could have died.
    ///
    /// They draw where they are, with no births or bursts, after the frame's other draws. An
    /// emitter whose particles are all dead, or whose world time went back more than a tick, is
    /// dropped. So is one whose lifetime isn't finite, whose particles would never go.
    pub fn finish(&mut self, clock: Clock, draws: &mut Draws) {
        let (frame, now) = (self.frame, clock.drawn);
        let lingering = &mut self.lingering;
        lingering.clear();
        self.by_id.retain(|&id, emitting| {
            if emitting.seen == frame {
                return true;
            }
            let alive = emitting.until.is_finite() && now < emitting.until;
            let kept = alive && now >= emitting.then - 1.0;
            if kept {
                lingering.push(id);
            }
            kept
        });
        // In ID order, so the draws' order doesn't follow the map's.
        lingering.sort_unstable();
        for id in &self.lingering {
            let emitting = &self.by_id[id];
            draws.push_particles(Particles {
                id: id.get(),
                fresh: false,
                most: emitting.most,
                now,
                tick: Tick::DT.as_secs_f32(),
                births: Births::none(emitting.from),
                bursts: Bursts::none(emitting.from),
                emission: emitting.emission,
            });
        }
    }
}

/// The ticks between births at `rate` births a second, more than 0.
fn every(rate: f32) -> f64 {
    1.0 / (f64::from(rate) * Tick::DT.as_secs_f64())
}

/// `emitting`'s births due by world time `now`, placed between the last frame's draw and `drawn`.
///
/// Births past `limit` drop, oldest first.
fn births(emitting: &mut Emitting, now: f64, drawn: Mat4, limit: u32) -> Births {
    let none = Births::none(drawn);
    if emitting.rate == 0.0 || now < emitting.start {
        return none;
    }
    let every = every(emitting.rate);
    // Births from `base` on that are due at or before now. The cast saturates.
    let due = ((now - emitting.start) / every).floor() + 1.0;
    let end = emitting.base.saturating_add(due as u64);
    if end <= emitting.emitted {
        return none;
    }
    let first = emitting.emitted.max(end - u64::from(limit).min(end));
    emitting.emitted = end;
    let time = emitting.start + (first - emitting.base) as f64 * every;
    // Where between the frames each is born.
    let span = now - emitting.then;
    let (along, step) = match span > 0.0 {
        true => (
            ((time - emitting.then) / span) as f32,
            (every / span) as f32,
        ),
        false => (1.0, 0.0),
    };
    Births {
        first,
        count: (end - first) as u32,
        time,
        every,
        from: emitting.from,
        to: drawn,
        along,
        step,
    }
}

/// One burst of `size` per rise of the count to `counter`.
///
/// The bursts are born at `latest` (the latest tick's end), at `ticked`. The first particles past
/// `limit` drop. A lowered count bursts nothing.
fn bursts(
    emitting: &mut Emitting,
    counter: u32,
    size: u32,
    latest: f64,
    ticked: Mat4,
    limit: u32,
) -> Bursts {
    let first = emitting.burst_count;
    let rise = counter.wrapping_sub(first);
    emitting.burst_count = counter;
    if rise == 0 || rise > u32::MAX / 2 || size == 0 {
        return Bursts::none(ticked);
    }
    let dropped = (u64::from(rise) * u64::from(size)).saturating_sub(u64::from(limit));
    let whole = (dropped / u64::from(size)) as u32;
    Bursts {
        first: first.wrapping_add(whole),
        count: rise - whole,
        size,
        skip: (dropped % u64::from(size)) as u32,
        time: latest,
        at: ticked,
    }
}
