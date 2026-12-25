//! Particle emitters' frame state: emitting births and bursts due since the frame before, and
//! finishing lingering emitters' particles once an emitter leaves the world.

use std::collections::HashMap;

use gg_core::math::{DVec3, Mat4, Vec3};
use gg_renderer::{Births, Bursts, Draws, Emission, MAX_PARTICLES, Particles};

use crate::particles::lifetime_ticks;
use crate::{EntityId, ParticleBlend, ParticleEmitter, Tick};

/// What the renderer takes of `emitter`, beside its frame's births and bursts.
fn emission(emitter: &ParticleEmitter) -> Emission {
    Emission {
        shape: emitter.shape,
        speed: emitter.speed,
        lifetime: emitter.lifetime,
        spin: emitter.spin,
        acceleration: emitter.acceleration,
        drag: emitter.drag,
        size: emitter.size,
        color: emitter.color,
        texture: emitter.texture,
        cells: emitter.cells,
        additive: emitter.blend == ParticleBlend::Additive,
        lit: emitter.lit,
        stretch: emitter.stretch,
        softness: emitter.softness,
    }
}

/// The world's time for a frame.
///
/// `ticked` is the ticks run. Bursts and an emitter's first birth are born at the latest tick's
/// end. `drawn` is the frame's time in ticks, `alpha` through the latest tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Clock {
    pub(crate) ticked: u64,
    pub(crate) drawn: f64,
}

impl Clock {
    /// The time at `alpha` through the latest of `ticks` ticks. It is 0 before any tick.
    pub(crate) fn new(ticks: u64, alpha: f32) -> Self {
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
pub(crate) struct Emitters {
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
    pub(crate) fn begin(&mut self, origin: DVec3, scene: u64) {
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
    pub(crate) fn emit(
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
        let emission = emission(emitter);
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
        emitting.until = latest + lifetime_ticks(emitter);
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
    pub(crate) fn finish(&mut self, clock: Clock, draws: &mut Draws) {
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
