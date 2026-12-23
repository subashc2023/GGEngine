//! Bullets: thousands of short-lived shots, which 2D physics flies and sweeps against colliders
//! without bodies of their own.
//!
//! A rapier body for each shot costs too much for a shooter. On an M5 Max in release, 4,000
//! dynamic swept bodies take about 14 ms a tick and 4,000 kinematic sensors about 8 ms, of a
//! tick's 15.6 ms. 4,000 bullets take about 0.1 ms (`bullets_probe`).

use std::f32::consts::TAU;

use gg_core::math::{DVec3, Quat, Vec2, Vec4, libm};
use rapier2d::parry::query::ShapeCastOptions;
use rapier2d::parry::shape::Ball;
use rapier2d::prelude::{Pose, QueryFilter};

use super::{Physics2D, angle, at, body_entity, groups, vector};
use crate::ecs::{Hooks, ReadOnly, Writable};
use crate::{
    Circle, Component, Entity, Horde2D, Light, Parent, Reflect, Sprite, Texture, Tick, Transform,
    World,
};
use gg_renderer::Sampler;
use gg_world::registry::Assets;

/// A bullet that 2D physics flies in the XY plane and sweeps against colliders, without a body.
///
/// It flies in the ticks a layer runs [`step_physics`](crate::step_physics) in, after characters
/// move and before bodies do. Each step:
///
/// - turns `velocity` by `turn`, and changes its speed by `acceleration`;
/// - sweeps a circle of `radius` from where the bullet is along a tick of `velocity`;
/// - moves the entity's translation's x and y there, and turns a turning bullet's entity to face
///   `velocity`;
/// - counts `ticks` down, and despawns the bullet as it reaches 0.
///
/// The first collider the sweep meets stops it. The bullet despawns there, and the collider's
/// entity is sent the event `BulletHit` ([`BulletHit`]), which scripts receive the tick after.
/// A [`Swarmer2D`](crate::Swarmer2D) stops it as a collider would, nearer first. It takes the
/// bullet's `damage` from the swarmer's health instead, and sends no `BulletHit`.
///
/// - It meets the colliders whose groups meet its `membership` and `filter`, as colliders meet
///   each other. Sensors count, so a hurtbox may be one.
/// - It passes through its `owner`'s colliders.
/// - Bullets never meet each other, so thousands cost what each one's sweep costs.
/// - A bullet under a parent doesn't fly.
/// - One an emitter fired carries its [`Fired`] mark, which holds the emitter's bullets.
///
/// Its state is the world's, so replays and peers fly it alike. Its arithmetic is libm's and
/// parry's.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct Bullet2D {
    /// Its velocity, in units a second.
    pub velocity: Vec2,
    /// How fast its velocity turns, counterclockwise, in radians a second: none at 0.
    #[reflect(degrees)]
    pub turn: f32,
    /// How fast its speed grows, in units a second squared: shrinks below 0. Its speed stops at 0.
    pub acceleration: f32,
    /// Its circle's radius, in units, which it sweeps. Its look is its entity's sprite or circle,
    /// of any size.
    #[reflect(min = 0.0, default = 0.1)]
    pub radius: f32,
    /// The ticks it has left. It despawns at the step that counts it to 0. One spawned with 0
    /// flies until it hits something.
    #[reflect(default = 240)]
    pub ticks: u32,
    /// What its hits are worth, for its game, such as damage. Hits carry it.
    #[reflect(default = 1)]
    pub damage: u32,
    /// The groups it's in, as a collider's: what meets it is what has these in its filter.
    #[reflect(default = u32::MAX)]
    pub membership: u32,
    /// The groups it meets, as a collider's filter.
    #[reflect(default = u32::MAX)]
    pub filter: u32,
    /// What fired it, whose colliders it passes through: none for none.
    pub owner: Option<Entity>,
}

impl Component for Bullet2D {
    fn hooks() -> Option<&'static Hooks> {
        Some(&crate::physics::HOOKS)
    }
}

impl Writable for Bullet2D {}

impl Default for Bullet2D {
    fn default() -> Self {
        Self {
            velocity: Vec2::ZERO,
            turn: 0.0,
            acceleration: 0.0,
            radius: 0.1,
            ticks: 240,
            damage: 1,
            membership: u32::MAX,
            filter: u32::MAX,
            owner: None,
        }
    }
}

/// The [`BulletEmitter2D`] that fired a bullet, which counts it while the bullet lives.
///
/// A volley gives each of its bullets one. Scripts read it, but can't give it, write it or take it
/// away (`reflect.read_only`). So a bullet a script stops counting down, reparents or strips of
/// its [`Bullet2D`] still counts toward its emitter's most, until it's despawned.
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect)]
pub struct Fired(pub Option<Entity>);

impl Component for Fired {
    fn read_only() -> Option<ReadOnly> {
        Some(ReadOnly {
            set: "the engine keeps it, as it counts a bullet toward the emitter that fired it",
            given: "the engine gives a bullet its `Fired` as an emitter fires it, and counts the \
                    bullet toward the emitter while it lives: a script gives and takes away none",
        })
    }
}

impl Writable for Fired {}

/// What a [`Bullet2D`] sends the entity whose collider it hit, as the event `BulletHit`.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct BulletHit {
    /// The bullet's owner: none for none.
    pub owner: Option<Entity>,
    /// Where the bullet's middle was as it hit, in the world's space.
    pub point: Vec2,
    /// The bullet's velocity as it hit, in units a second.
    pub velocity: Vec2,
    /// The bullet's `damage`.
    pub damage: u32,
}

/// Fires volleys of [`Bullet2D`]s from where its entity is, at the ticks a layer runs
/// [`step_physics`](crate::step_physics) in.
///
/// While `firing`, it fires a volley each `every` ticks. Its first comes at the first step `wait`
/// is 0. A volley is `count` bullets, spread evenly across `spread` about its aim:
///
/// - Its aim is `angle`, counterclockwise from its entity's +X as turned, or toward `target`
///   while that's alive.
/// - `angle` turns by `spin` after each volley, for spirals.
/// - A `spread` of a full turn or more is a ring: its bullets are a turn apart over `count`.
///
/// Each bullet starts at the entity's place, with its `z`, facing its way, `size` across. It draws
/// as a disc of `color` ([`Circle`]), or with a `texture`, as a sprite of it tinted `color`. It
/// carries `light`, if any, as its entity's [`Light`]. It flies in the same step. Its owner is the
/// entity's root, so a ship's guns don't hit the ship. The rest of it is this emitter's fields of
/// its name.
///
/// So that a game's bullets come from one sheet, `cell` picks one of a sheet `gg art` made. Pixel
/// art stays crisp with a `sampler` of `NearestClamp`.
///
/// It keeps at most `count` bullets for each of their `ticks` alive, or for 640 volleys
/// where `ticks` is 0, as the world's measure counts them. Its bullets count by their [`Fired`]
/// marks, whatever scripts write of them: a volley past that most isn't fired.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
#[reflect(component)]
pub struct BulletEmitter2D {
    /// Whether it fires: a game sets it, such as while a button is held.
    #[reflect(default = true)]
    pub firing: bool,
    /// Ticks from a volley to the next.
    #[reflect(min = 1, default = 8)]
    pub every: u32,
    /// Ticks until it may fire again. It counts down whether firing or not, so a tap after a
    /// pause fires at once.
    pub wait: u32,
    /// Bullets a volley.
    #[reflect(min = 1, default = 1)]
    pub count: u32,
    /// The angle a volley's bullets spread across, in radians.
    #[reflect(degrees, min = 0.0)]
    pub spread: f32,
    /// Its aim, counterclockwise from its entity's +X as turned, in radians.
    #[reflect(degrees)]
    pub angle: f32,
    /// How far `angle` turns after each volley, counterclockwise, in radians.
    #[reflect(degrees)]
    pub spin: f32,
    /// What it aims at while that's alive, instead of `angle`: none for none.
    pub target: Option<Entity>,
    /// Its bullets' speed, in units a second.
    #[reflect(default = 6.0)]
    pub speed: f32,
    /// Its bullets' `acceleration`.
    pub acceleration: f32,
    /// Its bullets' `turn`.
    #[reflect(degrees)]
    pub turn: f32,
    /// Its bullets' `radius`.
    #[reflect(min = 0.0, default = 0.1)]
    pub radius: f32,
    /// Its bullets' `ticks`.
    #[reflect(default = 240)]
    pub ticks: u32,
    /// Its bullets' `damage`.
    #[reflect(default = 1)]
    pub damage: u32,
    /// Its bullets' `membership`.
    #[reflect(default = u32::MAX)]
    pub membership: u32,
    /// Its bullets' `filter`.
    #[reflect(default = u32::MAX)]
    pub filter: u32,
    /// Its bullets' width and height as drawn, in units. A `cell` that isn't square keeps its
    /// shape: this is its width.
    #[reflect(min = 0.0, default = 0.25)]
    pub size: f32,
    /// Its bullets' color.
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
    /// Its bullets' texture: `None` draws a disc.
    pub texture: Option<Texture>,
    /// The cell of the texture's sheet its bullets show, without its gutter, counted row by row
    /// from 0 at the top left. `u32::MAX`, the default, shows the whole texture, as does a texture
    /// without a `.sheet` beside it.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub cell: u32,
    /// How its bullets sample the texture: [`Sampler::LinearClamp`] by default.
    #[reflect(default = Sampler::LinearClamp, hashed_when_set)]
    pub sampler: Sampler,
    /// The light each of its bullets carries, from the bullet's place: `None` for none.
    ///
    /// A point light of short range lights the lit sprites round a bullet. A frame keeps at most
    /// 4,096 lights, so past that some bullets go dark.
    pub light: Option<Light>,
}

impl Default for BulletEmitter2D {
    fn default() -> Self {
        Self {
            firing: true,
            every: 8,
            wait: 0,
            count: 1,
            spread: 0.0,
            angle: 0.0,
            spin: 0.0,
            target: None,
            speed: 6.0,
            acceleration: 0.0,
            turn: 0.0,
            radius: 0.1,
            ticks: 240,
            damage: 1,
            membership: u32::MAX,
            filter: u32::MAX,
            size: 0.25,
            color: Vec4::ONE,
            texture: None,
            cell: u32::MAX,
            sampler: Sampler::LinearClamp,
            light: None,
        }
    }
}

impl BulletEmitter2D {
    /// The most of its bullets alive: a volley of `count` for each of their `ticks`, or for
    /// [`FLIGHT`] volleys of bullets that fly until they hit.
    fn most(&self) -> u64 {
        let volleys = match self.ticks {
            0 => FLIGHT,
            ticks => ticks,
        };
        u64::from(self.count.max(1)).saturating_mul(u64::from(volleys))
    }

    /// The part of its texture its bullets show, and their width and height as drawn.
    fn look(&self, assets: &Assets) -> ([Vec2; 2], Vec2) {
        let size = Vec2::splat(self.size);
        let sheet = (self.texture.filter(|_| self.cell != u32::MAX))
            .and_then(|texture| assets.sheet(texture));
        match sheet {
            Some(sheet) => {
                let [across, down] = sheet.cells.cell.map(|side| side.max(1) as f32);
                let shape = Vec2::new(1.0, down / across);
                (sheet.cells.rect(self.cell), size * shape)
            }
            None => (Sprite::default().rect, size),
        }
    }
}

impl Component for BulletEmitter2D {
    /// The bullets it keeps alive at most, 576 bytes each and 112 more with a light: a volley of
    /// `count` for each of their `ticks`, or for 640 volleys of bullets that fly until they hit.
    /// Its bullets' marks hold it to that ([`Fired`]), however often scripts have it fire.
    ///
    /// It counts while they fly, as entities the world's measure counts too. So the world counts
    /// its bullets alive and to come, up to twice as many as can be alive.
    fn made_bytes(&self, _world: &World) -> u64 {
        let lit = if self.light.is_some() { LIGHT_BYTES } else { 0 };
        self.most().saturating_mul(BULLET_BYTES + lit)
    }

    fn makes() -> bool {
        true
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&crate::physics::HOOKS)
    }
}

impl Writable for BulletEmitter2D {}

/// What a bullet an emitter fires adds to the world's measure at most: its entity, and its
/// `Transform`, `Bullet2D`, `Fired` and `Sprite` or `Circle`.
pub(crate) const BULLET_BYTES: u64 = 576;

/// What a bullet's `Light` adds to [`BULLET_BYTES`] at most, where its emitter has a `light`.
pub(crate) const LIGHT_BYTES: u64 = 112;

/// The volleys an emitter whose bullets fly until they hit (`ticks` 0) keeps alive at most.
pub(crate) const FLIGHT: u32 = 640;

/// A bullet to spawn: where it starts and what it is.
#[derive(Clone, Copy)]
pub(super) struct Shot {
    /// The emitter that fired it.
    emitter: Entity,
    at: DVec3,
    bullet: Bullet2D,
    size: Vec2,
    color: Vec4,
    texture: Option<Texture>,
    rect: [Vec2; 2],
    sampler: Sampler,
    light: Option<Light>,
}

/// The bullets' and emitters' state between steps: workspaces only, which a copy makes anew.
#[derive(Default)]
pub(super) struct Bullets {
    due: Vec<(Entity, BulletEmitter2D)>,
    /// The emitters of the world's bullets, by their marks, sorted.
    fired: Vec<Entity>,
    shots: Vec<Shot>,
    /// The bullets under a parent, which don't fly, by handle.
    children: Vec<Entity>,
    spent: Vec<Entity>,
    hits: Vec<(Entity, BulletHit)>,
}

impl Clone for Bullets {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Physics2D {
    /// Fires each emitter that's due, then flies each bullet.
    pub(super) fn fly_bullets(&mut self, world: &mut World) {
        self.fire(world);
        self.fly(world);
    }

    /// Spawns the volleys of the emitters that are due, in the emitters' order, each while its
    /// bullets alive and the volley fit its most.
    fn fire(&mut self, world: &mut World) {
        let Bullets {
            shots, due, fired, ..
        } = &mut self.bullets;
        due.clear();
        for (entity, emitter) in world.query_mut::<(Entity, &mut BulletEmitter2D)>() {
            emitter.wait = emitter.wait.saturating_sub(1);
            if !emitter.firing || emitter.wait > 0 {
                continue;
            }
            emitter.wait = emitter.every.max(1);
            due.push((entity, *emitter));
            emitter.angle = turned(emitter.angle, emitter.spin);
        }
        shots.clear();
        fired.clear();
        if !due.is_empty() {
            fired.extend(world.query::<&Fired>().filter_map(|fired| fired.0));
            fired.sort_unstable();
        }
        for (entity, emitter) in due.iter() {
            let first = fired.partition_point(|fired| fired < entity);
            let alive = fired[first..].partition_point(|fired| fired == entity) as u64;
            if alive + u64::from(emitter.count.max(1)) <= emitter.most() {
                volley(world, *entity, emitter, shots);
            }
        }
        for shot in shots.iter() {
            let at = Transform::from_translation(shot.at)
                .with_rotation(Quat::from_rotation_z(heading(shot.bullet.velocity)))
                .with_scale(shot.size.extend(1.0));
            if shot.texture.is_some() {
                let sprite = Sprite {
                    color: shot.color,
                    texture: shot.texture,
                    rect: shot.rect,
                    sampler: shot.sampler,
                    ..Sprite::default()
                };
                spawn(world, shot, at, sprite);
            } else {
                let disc = Circle {
                    color: shot.color,
                    ..Circle::default()
                };
                spawn(world, shot, at, disc);
            }
        }
    }

    /// Moves each bullet a tick, sends the hits, and despawns the bullets that hit or ran out.
    ///
    /// Bullets hit the world's horde's swarmers too, where it has one.
    fn fly(&mut self, world: &mut World) {
        if world.resource::<Horde2D>().is_some() {
            world.resource_scope(|world, horde: &mut Horde2D| self.fly_among(world, Some(horde)));
        } else {
            self.fly_among(world, None);
        }
    }

    /// [`fly`](Self::fly), with the horde whose swarmers bullets hit, if any.
    fn fly_among(&mut self, world: &mut World, mut horde: Option<&mut Horde2D>) {
        let Self {
            rapier,
            links,
            characters,
            bullets,
            ..
        } = self;
        let Bullets {
            children,
            spent,
            hits,
            ..
        } = bullets;
        children.clear();
        children.extend((world.query::<(Entity, &Bullet2D, &Parent)>()).map(|(entity, ..)| entity));
        children.sort_unstable();
        spent.clear();
        hits.clear();
        let dispatcher = rapier.narrow_phase.query_dispatcher();
        let dt = Tick::DT.as_secs_f32();
        let flying = world.query_mut::<(Entity, &mut Bullet2D, &mut Transform)>();
        for (entity, bullet, transform) in flying {
            if children.binary_search(&entity).is_ok() {
                continue;
            }
            bullet.velocity = steered(bullet, dt);
            let way = bullet.velocity * dt;
            let from = transform.translation.truncate();
            let met = groups(bullet.membership, bullet.filter);
            let mut filter = QueryFilter::new().groups(met);
            let owner = bullet.owner.and_then(|owner| {
                let body = links.get(owner).map(|linked| linked.body);
                body.or_else(|| characters.get(owner).map(|character| character.body))
            });
            if let Some(owner) = owner {
                filter = filter.exclude_rigid_body(owner);
            }
            let queries = (rapier.broad_phase).as_query_pipeline(
                dispatcher,
                &rapier.bodies,
                &rapier.colliders,
                filter,
            );
            let radius = if bullet.radius > 0.0 && bullet.radius.is_finite() {
                bullet.radius
            } else {
                0.0
            };
            let ball = Ball::new(f64::from(radius));
            let options = ShapeCastOptions {
                max_time_of_impact: 1.0,
                target_distance: 0.0,
                stop_at_penetration: true,
                compute_impact_geometry_on_penetration: false,
            };
            let start = Pose::from_translation(at(from));
            let hit = queries.cast_shape(&start, vector(way), &ball, options);
            let struck = hit
                .and_then(|(handle, hit)| Some((body_entity(rapier, handle)?, hit.time_of_impact)));
            let swept = (from.as_vec2(), way, radius);
            let swarmer = (horde.as_deref())
                .and_then(|horde| {
                    horde.sweep(swept, (bullet.membership, bullet.filter), bullet.owner)
                })
                .filter(|&(_, time)| struck.is_none_or(|(_, then)| f64::from(time) < then));
            if let (Some((index, _)), Some(horde)) = (swarmer, horde.as_deref_mut()) {
                horde.shot(index, bullet.damage, bullet.velocity, bullet.owner);
                spent.push(entity);
                continue;
            }
            if let Some((struck, time)) = struck {
                let point = from + way.as_dvec2() * time;
                hits.push((
                    struck,
                    BulletHit {
                        owner: bullet.owner,
                        point: point.as_vec2(),
                        velocity: bullet.velocity,
                        damage: bullet.damage,
                    },
                ));
                spent.push(entity);
                continue;
            }
            transform.translation.x += f64::from(way.x);
            transform.translation.y += f64::from(way.y);
            if bullet.turn != 0.0 {
                transform.rotation = Quat::from_rotation_z(heading(bullet.velocity));
            }
            if bullet.ticks > 0 {
                bullet.ticks -= 1;
                if bullet.ticks == 0 {
                    spent.push(entity);
                }
            }
        }
        for (struck, hit) in hits.drain(..) {
            // Each is alive: the step began by unlinking the bodies of entities gone, and a script
            // that despawns one on a hit runs next tick.
            world.send(struck, "BulletHit", &hit).expect("alive");
        }
        for entity in spent.drain(..) {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "an entity an earlier despawn took is already gone"
            )]
            let _ = world.despawn(entity);
        }
    }
}

/// `bullet`'s velocity a tick later, turned and sped up as it says.
fn steered(bullet: &Bullet2D, dt: f32) -> Vec2 {
    let mut velocity = bullet.velocity;
    if bullet.turn != 0.0 {
        let (sin, cos) = (libm::sinf(bullet.turn * dt), libm::cosf(bullet.turn * dt));
        velocity = Vec2::new(
            velocity.x * cos - velocity.y * sin,
            velocity.x * sin + velocity.y * cos,
        );
    }
    if bullet.acceleration != 0.0 {
        let speed = libm::sqrtf(velocity.dot(velocity));
        if speed > 0.0 {
            let faster = (speed + bullet.acceleration * dt).max(0.0);
            velocity *= faster / speed;
        }
    }
    velocity
}

/// `angle` turned by `by`, kept within a turn either way, so a spinning emitter's angle doesn't
/// grow until it loses precision.
fn turned(angle: f32, by: f32) -> f32 {
    libm::remainderf(angle + by, TAU)
}

/// The angle of `velocity`, counterclockwise from +X: 0 for none.
fn heading(velocity: Vec2) -> f32 {
    libm::atan2f(velocity.y, velocity.x)
}

/// Spawns `shot` at `at`, drawn by `drawn`, with its mark and any light.
fn spawn(world: &mut World, shot: &Shot, at: Transform, drawn: impl Writable) {
    let fired = Fired(Some(shot.emitter));
    match shot.light {
        Some(light) => world.spawn((at, drawn, shot.bullet, fired, light)),
        None => world.spawn((at, drawn, shot.bullet, fired)),
    };
}

/// Adds `emitter`'s volley from `entity` to `shots`.
fn volley(world: &World, entity: Entity, emitter: &BulletEmitter2D, shots: &mut Vec<Shot>) {
    let Ok(placed) = world.global_transform(entity) else {
        return;
    };
    let from = placed.matrix.translation;
    let toward = emitter
        .target
        .filter(|&target| world.contains(target))
        .and_then(|target| world.global_transform(target).ok())
        .map(|target| target.matrix.translation - from)
        .filter(|apart| apart.x != 0.0 || apart.y != 0.0);
    let aim = match toward {
        Some(apart) => libm::atan2f(apart.y as f32, apart.x as f32),
        None => angle(placed.rotation) as f32 + emitter.angle,
    };
    let count = emitter.count.max(1);
    // A ring's bullets are a turn apart over its count. Otherwise the first and last are at the
    // spread's edges.
    let (first, apart) = if emitter.spread >= TAU {
        (aim, TAU / count as f32)
    } else if count == 1 {
        (aim, 0.0)
    } else {
        let apart = emitter.spread / (count - 1) as f32;
        (aim - emitter.spread / 2.0, apart)
    };
    let mut owner = entity;
    while let Ok(Some(parent)) = world.parent(owner) {
        owner = parent;
    }
    let (rect, size) = emitter.look(world.assets());
    for n in 0..count {
        let way = first + apart * n as f32;
        let velocity = Vec2::new(libm::cosf(way), libm::sinf(way)) * emitter.speed;
        let bullet = Bullet2D {
            velocity,
            turn: emitter.turn,
            acceleration: emitter.acceleration,
            radius: emitter.radius,
            ticks: emitter.ticks,
            damage: emitter.damage,
            membership: emitter.membership,
            filter: emitter.filter,
            owner: Some(owner),
        };
        shots.push(Shot {
            emitter: entity,
            at: from,
            bullet,
            size,
            color: emitter.color,
            texture: emitter.texture,
            rect,
            sampler: emitter.sampler,
            light: emitter.light,
        });
    }
}

#[cfg(test)]
mod tests;
