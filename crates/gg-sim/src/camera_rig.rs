//! Camera rigs: components that move a camera after a target and shake its view.
//!
//! [`CameraFollow`] moves its entity at ticks, so the camera interpolates with its target and
//! replays alike. [`CameraShake`] steps its trauma at ticks, and moves only the drawn view. So no
//! hash, scene or recording holds the shake's offset. [`step_cameras`] steps both.

use std::mem;

use gg_core::math::{DVec3, Mat3, Quat, Vec3, libm};
use gg_renderer::Viewpoint;

use crate::ecs::mix64 as mix;
use crate::physics::{CastShape, Ray};
use crate::{Component, Entity, Look, Tick, Transform, World, WorldPhysics};

/// Moves its entity, a camera, after a target at each tick, smoothly.
///
/// [`step_cameras`] steps it. It sets the entity's [`Transform`]: its translation always, and its
/// rotation when it looks at the target or turns with its look. Under a parent, it sets them in
/// the parent's space.
///
/// Where its target jumps ([`World::teleport`]), or it does, it goes straight to its place and jumps
/// too, whatever its lag. So call that before the step.
///
/// - A side-scroller: `offset` (0, 0, 10) in the world's axes, not looking.
/// - Behind a character: `offset` (0, 2, 6) turned with the target, looking at its head, pulled
///   in by walls.
/// - A first-person eye: `offset` (0, 0.7, 0), no lag, turned with the target's [`Look`].
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct CameraFollow {
    /// The entity it follows. None, or one gone, holds it still.
    pub target: Option<Entity>,
    /// Where it sits from the target's origin, in world units.
    #[reflect(default = OFFSET)]
    pub offset: Vec3,
    /// Whether `offset` and `aim` turn with the target, so it stays behind a turning character.
    ///
    /// Otherwise they're in the world's axes.
    pub turn_with_target: bool,
    /// The point it looks at and casts from, from the target's origin, such as a character's head.
    #[reflect(default = AIM)]
    pub aim: Vec3,
    /// Whether it turns to look at `aim`, upright. Otherwise its rotation stays as set.
    #[reflect(default = true)]
    pub look_at: bool,
    /// Whether its rotation is the target's [`Look`]'s, as a first-person eye's. It then doesn't
    /// look at `aim`. A target without a look leaves its rotation as set.
    #[reflect(default = false, hashed_when_set)]
    pub turn_with_look: bool,
    /// Seconds it takes to close 63% of the way to where it should be: 0 keeps it there exactly.
    #[reflect(min = 0.0, default = LAG)]
    pub lag: f32,
    /// The radius of a sphere cast from `aim` to where it goes: 0 casts none.
    ///
    /// A 3D collider in between pulls it in at once, so walls don't hide the target. It eases back
    /// out by `lag`. The target's own colliders don't count.
    #[reflect(min = 0.0)]
    pub pull_in: f32,
}

const OFFSET: Vec3 = Vec3::new(0.0, 2.0, 6.0);
const AIM: Vec3 = Vec3::new(0.0, 1.0, 0.0);
const LAG: f32 = 0.15;

impl Default for CameraFollow {
    /// Following nothing yet: 6 behind and 2 above in the world's axes, looking a unit above the
    /// target, closing 63% of the way in 0.15 s.
    fn default() -> Self {
        Self {
            target: None,
            offset: OFFSET,
            turn_with_target: false,
            aim: AIM,
            look_at: true,
            turn_with_look: false,
            lag: LAG,
            pull_in: 0.0,
        }
    }
}

impl CameraFollow {
    /// A follower of `target`, as the default is otherwise.
    pub fn of(target: Entity) -> Self {
        Self {
            target: Some(target),
            ..Self::default()
        }
    }
}

/// Shakes the view of its entity's camera by its trauma, which decays at each tick.
///
/// A hit adds trauma ([`add`](Self::add)). The view moves along its right and up, and rolls, by
/// smooth noise of the world's time, seeded by the entity's ID. Only drawing moves: no hash, scene
/// or recording holds the offset, only the component. A paused world's view holds still.
///
/// It shakes the view while the view sees through the entity's `Camera`. A layer
/// that sets its own viewpoint shakes it with [`shake`](Self::shake).
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct CameraShake {
    /// How shaken it is, from 0 to 1. The shake goes as its square, so small hits shake little.
    #[reflect(min = 0.0, max = 1.0)]
    pub trauma: f32,
    /// Trauma lost a second.
    #[reflect(min = 0.0, default = DECAY)]
    pub decay: f32,
    /// The most offset along the view's right and up at full trauma, in world units.
    #[reflect(min = 0.0, default = AMPLITUDE)]
    pub amplitude: f32,
    /// The most roll at full trauma.
    #[reflect(degrees, min = 0.0, default = ROLL)]
    pub roll: f32,
    /// How fast it shakes: the noise's turns a second.
    #[reflect(min = 0.0, default = FREQUENCY)]
    pub frequency: f32,
}

const DECAY: f32 = 1.0;
const AMPLITUDE: f32 = 0.3;
const ROLL: f32 = 0.05;
const FREQUENCY: f32 = 15.0;

impl Default for CameraShake {
    /// Still: up to 0.3 units and 3° at full trauma, 15 times a second, over a second.
    fn default() -> Self {
        Self {
            trauma: 0.0,
            decay: DECAY,
            amplitude: AMPLITUDE,
            roll: ROLL,
            frequency: FREQUENCY,
        }
    }
}

impl CameraShake {
    /// Adds `amount` of trauma, up to 1. Call it in a tick, as a hit lands.
    pub fn add(&mut self, amount: f32) {
        self.trauma = (self.trauma + amount).clamp(0.0, 1.0);
    }

    /// `viewpoint` shaken as this shake shakes it at `seconds` of the world's time.
    ///
    /// `seed` picks the noise, such as an entity's ID as a number. The same seed and time give the
    /// same shake.
    pub fn shake(&self, viewpoint: Viewpoint, seed: u64, seconds: f64) -> Viewpoint {
        let trauma = self.trauma.clamp(0.0, 1.0);
        let shaken = trauma * trauma;
        if shaken == 0.0 || shaken.is_nan() {
            return viewpoint;
        }
        let t = seconds * f64::from(self.frequency);
        let [x, y, roll] = [0, 1, 2].map(|channel| noise(mix(seed ^ channel), t));
        let offset = Vec3::new(x, y, 0.0) * self.amplitude * shaken;
        let roll = Quat::from_rotation_z(roll * self.roll * shaken);
        Viewpoint {
            position: viewpoint.position + (viewpoint.rotation * offset).as_dvec3(),
            rotation: viewpoint.rotation * roll,
            ..viewpoint
        }
    }
}

/// Steps `world`'s camera rigs one [`Tick::DT`], as a system in a layer's tick.
///
/// Run it last in the tick, after physics, so followers go where their targets ended up. It
/// decays each [`CameraShake`]'s trauma, then moves each [`CameraFollow`]'s entity. It allocates
/// nothing once its buffer has grown.
///
/// A world that holds rigs that no layer steps warns `camera.unstepped`, once.
pub fn step_cameras(world: &mut World) {
    let _zone = gg_core::zone!();
    let dt = Tick::DT.as_secs_f32();
    for shake in world.query_mut::<&mut CameraShake>() {
        let decay = if shake.decay > 0.0 { shake.decay } else { 0.0 };
        shake.trauma = (shake.trauma - decay * dt).clamp(0.0, 1.0);
    }
    let mut moves = world.resource_mut::<Moves>().map(mem::take);
    let moves = moves.get_or_insert_with(Moves::default);
    for (entity, follow, at) in world.query::<(Entity, &CameraFollow, &Transform)>() {
        if let Some(moved) = followed(world, entity, follow, at) {
            moves.0.push(moved);
        }
    }
    for &(entity, translation, rotation, jumps) in &moves.0 {
        let at = world.get_mut::<Transform>(entity).expect("a follower");
        at.translation = translation;
        if let Some(rotation) = rotation {
            at.rotation = rotation;
        }
        if jumps {
            world.reset_interpolation(entity).expect("a follower");
        }
    }
    moves.0.clear();
    let moves = mem::take(moves);
    match world.resource_mut::<Moves>() {
        Some(kept) => *kept = moves,
        None => drop(world.insert_resource(moves)),
    }
}

/// The followers' new translations and rotations, and whether they jump there, kept between ticks
/// so stepping allocates nothing. It's empty between ticks.
///
/// It also marks a world whose rigs a layer has stepped, so the engine warns of rigs where none
/// does ([`unstepped`]).
#[derive(Clone, Default)]
struct Moves(Vec<Moved>);

type Moved = (Entity, DVec3, Option<Quat>, bool);

/// A rig's component while `world` holds one and no layer has stepped its rigs, so the camera
/// neither follows nor shakes; else `None`.
pub fn unstepped(world: &World) -> Option<&'static str> {
    if world.resource::<Moves>().is_some() {
        return None;
    }
    if world.query::<&CameraFollow>().next().is_some() {
        Some("CameraFollow")
    } else if world.query::<&CameraShake>().next().is_some() {
        Some("CameraShake")
    } else {
        None
    }
}

/// Where `follow` moves `entity`, now at `at`, in its parent's space: `None` without a target.
fn followed(world: &World, entity: Entity, follow: &CameraFollow, at: &Transform) -> Option<Moved> {
    let target = follow.target?;
    let placed = world.global_transform(target).ok()?;
    let origin = placed.matrix.translation;
    let turn = match follow.turn_with_target {
        true => placed.rotation,
        false => Quat::IDENTITY,
    };
    let aim = origin + (turn * follow.aim).as_dvec3();
    let wants = origin + (turn * follow.offset).as_dvec3();
    let parent = world.parent(entity).ok().flatten();
    let parent = parent.and_then(|parent| world.global_transform(parent).ok());
    let now = match parent {
        Some(parent) => parent.matrix.transform_point3(at.translation),
        None => at.translation,
    };
    // Closes 1 - e^(-dt / lag) of the way each tick, the same share at any distance.
    let lag = f64::from(follow.lag);
    let jumps = world.jumped(target) || world.jumped(entity);
    let close = match lag > 0.0 && !jumps {
        true => 1.0 - libm::exp(-Tick::DT.as_secs_f64() / lag),
        false => 1.0,
    };
    let mut eye = now + (wants - now) * close;
    if !eye.is_finite() {
        eye = wants;
    }
    if follow.pull_in > 0.0 {
        let way = eye - aim;
        let distance = way.length() as f32;
        let ray = Ray::new(aim, way.as_vec3()).within(distance);
        let shape = CastShape::Sphere {
            radius: follow.pull_in,
        };
        if let Some(hit) = world.cast_shape(shape, Quat::IDENTITY, ray.excluding(target)) {
            eye = aim + way.normalize_or_zero() * f64::from(hit.distance);
        }
    }
    let rotation = match follow.turn_with_look {
        true => world.get::<Look>(target).map(Look::rotation),
        false => follow.look_at.then(|| looking(aim - eye)).flatten(),
    };
    match parent {
        Some(parent) => {
            let local = parent.matrix.inverse().transform_point3(eye);
            let rotation = rotation.map(|rotation| parent.rotation.inverse() * rotation);
            Some((entity, local, rotation, jumps))
        }
        None => Some((entity, eye, rotation, jumps)),
    }
}

/// The upright rotation that looks along `way` (a camera looks along its -Z): `None` for a way
/// that's 0, straight up or down, or not finite.
fn looking(way: DVec3) -> Option<Quat> {
    let forward = way.as_vec3().try_normalize()?;
    let right = forward.cross(Vec3::Y).try_normalize()?;
    let up = right.cross(forward);
    Some(Quat::from_mat3(&Mat3::from_cols(right, up, -forward)).normalize())
}

/// Smooth noise from -1 to 1 at `t`: a random value at each whole `t`, eased between.
fn noise(seed: u64, t: f64) -> f32 {
    if !t.is_finite() {
        return 0.0;
    }
    let whole = t.floor();
    let along = (t - whole) as f32;
    let at = |i: i64| {
        let bits = mix(seed ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)) >> 40;
        bits as f32 / (1u64 << 23) as f32 - 1.0
    };
    let i = whole as i64;
    let (from, to) = (at(i), at(i.wrapping_add(1)));
    let eased = along * along * (3.0 - 2.0 * along);
    from + (to - from) * eased
}

#[cfg(test)]
mod tests {
    use std::f32::consts::FRAC_PI_2;

    use gg_core::math::Vec2;
    use gg_world::WorldInternal;

    use super::*;
    use crate::{BodyType, BoxCollider3D, RigidBody3D};

    /// A target at `x` on the X axis, turned a quarter turn about Y.
    fn target(world: &mut World, x: f64) -> Entity {
        let at = Transform {
            translation: DVec3::new(x, 0.0, 0.0),
            rotation: Quat::from_rotation_y(FRAC_PI_2),
            ..Transform::IDENTITY
        };
        world.spawn(at)
    }

    fn close(a: DVec3, b: DVec3) -> bool {
        a.distance(b) < 1e-5
    }

    /// Without lag, a follower sits at its offset from the target and looks at its aim.
    ///
    /// The offset is in the world's axes, or turned with the target. Under a parent, the follower's
    /// transform is in the parent's space.
    #[test]
    fn a_follower_sits_at_its_offset_and_looks_at_its_aim() {
        let mut world = World::default();
        let followed = target(&mut world, 10.0);
        let still = CameraFollow {
            lag: 0.0,
            ..CameraFollow::of(followed)
        };
        let camera = world.spawn((Transform::IDENTITY, still));
        let turning = CameraFollow {
            turn_with_target: true,
            ..still
        };
        let turned = world.spawn((Transform::IDENTITY, turning));
        let parent = world.spawn(Transform {
            translation: DVec3::new(0.0, 5.0, 0.0),
            ..Transform::IDENTITY
        });
        let child = world.spawn((Transform::IDENTITY, still));
        world.set_parent(child, Some(parent)).expect("alive");
        step_cameras(&mut world);
        let at = |world: &World, entity| *world.get::<Transform>(entity).expect("alive");
        let seen = at(&world, camera);
        assert!(close(seen.translation, DVec3::new(10.0, 2.0, 6.0)));
        // It looks down at the aim, 6 ahead and a unit below.
        let forward = seen.rotation * -Vec3::Z;
        let want = Vec3::new(0.0, -1.0, -6.0).normalize();
        assert!(forward.abs_diff_eq(want, 1e-5), "{forward}");
        assert!((seen.rotation * Vec3::X).y.abs() < 1e-6, "upright");
        // A quarter turn about Y takes the offset's +Z to +X.
        let turned = at(&world, turned).translation;
        assert!(close(turned, DVec3::new(16.0, 2.0, 0.0)), "{turned}");
        let child = at(&world, child);
        assert!(close(child.translation, DVec3::new(10.0, -3.0, 6.0)));
        assert!(child.rotation.abs_diff_eq(seen.rotation, 1e-6));
        // A target gone holds it still.
        world.despawn(followed).expect("alive");
        step_cameras(&mut world);
        assert_eq!(at(&world, camera), seen);
    }

    /// A follower goes straight to its place, and jumps too, in the tick its target teleports in,
    /// and eases there at any other.
    #[test]
    fn a_follower_jumps_with_its_target() {
        let mut world = World::default();
        let followed = target(&mut world, 0.0);
        let camera = world.spawn((Transform::IDENTITY, CameraFollow::of(followed)));
        let tick = |world: &mut World, x: f64, teleports: bool| {
            world.begin_tick();
            let to = Transform::from_translation(DVec3::new(x, 0.0, 0.0));
            match teleports {
                true => world.teleport(followed, to).expect("alive"),
                false => *world.get_mut(followed).expect("alive") = to,
            }
            step_cameras(world);
            let at = world.get::<Transform>(camera).expect("alive").translation;
            (
                at.distance(to.translation + OFFSET.as_dvec3()),
                world.jumped(camera),
            )
        };
        assert_eq!(tick(&mut world, 100.0, true), (0.0, true));
        let (short, jumped) = tick(&mut world, 200.0, false);
        assert!(short > 80.0 && !jumped, "{short} short of its place");
        assert_eq!(tick(&mut world, 300.0, true), (0.0, true));
    }

    /// A follower that turns with its target's look sits at its offset as an eye, turned as the
    /// look is, not looking at its aim. A target without a look leaves its rotation as set.
    #[test]
    fn a_follower_turns_with_its_targets_look() {
        let mut world = World::default();
        let followed = target(&mut world, 10.0);
        let look = Look {
            yaw: 0.5,
            pitch: -0.25,
            turns: crate::LookTurns::Nothing,
            ..Look::default()
        };
        world.insert(followed, look).expect("alive");
        let eye = CameraFollow {
            offset: Vec3::new(0.0, 0.7, 0.0),
            turn_with_look: true,
            lag: 0.0,
            ..CameraFollow::of(followed)
        };
        let camera = world.spawn((Transform::IDENTITY, eye));
        let lookless = target(&mut world, -10.0);
        let still = Quat::from_rotation_z(0.3);
        let blind = CameraFollow {
            turn_with_look: true,
            ..CameraFollow::of(lookless)
        };
        let blind = world.spawn((Transform::IDENTITY.with_rotation(still), blind));
        step_cameras(&mut world);
        let seen = *world.get::<Transform>(camera).expect("alive");
        assert!(close(seen.translation, DVec3::new(10.0, 0.7, 0.0)));
        assert_eq!(seen.rotation, look.rotation());
        assert_eq!(
            world.get::<Transform>(blind).expect("alive").rotation,
            still
        );
        // The look turns, and the eye with it at the next step.
        world
            .get_mut::<Look>(followed)
            .expect("alive")
            .turn(Vec2::new(40.0, 0.0));
        step_cameras(&mut world);
        let turned = world.get::<Look>(followed).expect("alive").rotation();
        assert_eq!(
            world.get::<Transform>(camera).expect("alive").rotation,
            turned
        );
    }

    /// A world's follower or shake is unstepped until a layer steps its rigs, and a world without
    /// rigs has none.
    #[test]
    fn rigs_are_unstepped_until_stepped() {
        let mut world = World::default();
        assert_eq!(unstepped(&world), None, "no rigs");
        let shaking = world.spawn((Transform::IDENTITY, CameraShake::default()));
        assert_eq!(unstepped(&world), Some("CameraShake"));
        world.spawn((Transform::IDENTITY, CameraFollow::default()));
        assert_eq!(unstepped(&world), Some("CameraFollow"));
        step_cameras(&mut world);
        assert_eq!(unstepped(&world), None, "stepped");
        world.despawn(shaking).expect("alive");
        assert_eq!(unstepped(&world), None, "still stepped");
    }

    /// With lag, a follower closes the same share of the way each tick: 1 - e^(-dt / lag).
    #[test]
    fn a_lagging_follower_eases_toward_its_place() {
        let mut world = World::default();
        let followed = target(&mut world, 0.0);
        let follow = CameraFollow {
            offset: Vec3::new(0.0, 0.0, 10.0),
            look_at: false,
            lag: 0.25,
            ..CameraFollow::of(followed)
        };
        let camera = world.spawn((Transform::IDENTITY, follow));
        let share = 1.0 - libm::exp(-Tick::DT.as_secs_f64() / 0.25);
        let mut z = 0.0;
        for _ in 0..64 {
            step_cameras(&mut world);
            z += (10.0 - z) * share;
            let at = world.get::<Transform>(camera).expect("alive");
            assert!((at.translation.z - z).abs() < 1e-9);
            assert_eq!(at.rotation, Quat::IDENTITY);
        }
        // After a second, four lags, it is within 2% of its place.
        assert!(z > 9.8 && z < 10.0, "{z}");
    }

    /// A wall between the aim and the follower's place pulls it in front of the wall.
    #[test]
    fn a_wall_pulls_a_follower_in() {
        let mut world = World::default();
        let followed = target(&mut world, 0.0);
        let wall = Transform {
            translation: DVec3::new(0.0, 1.0, 3.0),
            scale: Vec3::new(4.0, 4.0, 0.2),
            ..Transform::IDENTITY
        };
        let fixed = RigidBody3D {
            body_type: BodyType::Static,
            ..RigidBody3D::default()
        };
        world.spawn((wall, fixed, BoxCollider3D::default()));
        crate::step_physics(&mut world);
        let follow = CameraFollow {
            offset: Vec3::new(0.0, 1.0, 6.0),
            lag: 0.0,
            pull_in: 0.25,
            ..CameraFollow::of(followed)
        };
        let camera = world.spawn((Transform::IDENTITY, follow));
        step_cameras(&mut world);
        let at = world.get::<Transform>(camera).expect("alive").translation;
        // The wall's near face is at z 2.9, so the sphere stops 0.25 short of it.
        assert!(close(at, DVec3::new(0.0, 1.0, 2.65)), "{at}");
    }

    /// Trauma decays at ticks. The shake moves the view by the trauma's square, smoothly, the same
    /// for the same entity and time, and not at all without trauma.
    #[test]
    fn a_shake_moves_only_the_view_by_its_decaying_trauma() {
        let mut world = World::default();
        let mut shake = CameraShake::default();
        shake.add(0.75);
        shake.add(0.5);
        assert_eq!(shake.trauma, 1.0);
        let camera = world.spawn((Transform::IDENTITY, shake));
        let id = world.id(camera).expect("alive").get();
        let viewpoint = Viewpoint {
            position: DVec3::new(1.0, 2.0, 3.0),
            rotation: Quat::IDENTITY,
            ..Viewpoint::default()
        };
        let shake_at = |world: &World, t: f32| {
            world
                .get::<CameraShake>(camera)
                .expect("alive")
                .shake(viewpoint, id, f64::from(t))
        };
        let seen = shake_at(&world, 0.37);
        let moved = seen.position - viewpoint.position;
        assert!(moved.length() > 0.0 && moved.length() <= 0.3 * 2f64.sqrt());
        assert_eq!(moved.z, 0.0);
        assert_eq!(shake_at(&world, 0.37), seen);
        // A millisecond later, a little further.
        let later = shake_at(&world, 0.371);
        assert!(later.position.distance(seen.position) < 0.05);
        for _ in 0..32 {
            step_cameras(&mut world);
        }
        let trauma = world.get::<CameraShake>(camera).expect("alive").trauma;
        assert!((trauma - 0.5).abs() < 1e-5, "{trauma}");
        for _ in 0..33 {
            step_cameras(&mut world);
        }
        assert_eq!(world.get::<CameraShake>(camera).expect("alive").trauma, 0.0);
        assert_eq!(shake_at(&world, 0.37), viewpoint);
        assert_eq!(world.get::<Transform>(camera), Some(&Transform::IDENTITY));
    }

    /// Noise stays within -1 to 1 and is continuous at whole times.
    #[test]
    fn noise_is_smooth_and_bounded() {
        for i in 0..1000 {
            let t = f64::from(i) * 0.013 - 3.0;
            assert!((-1.0..=1.0).contains(&noise(5, t)));
        }
        assert!((noise(5, 2.0 - 1e-9) - noise(5, 2.0)).abs() < 1e-6);
    }

    /// Extreme shake frequency wraps the noise sample index instead of overflowing `i64`.
    #[test]
    fn extreme_shake_frequency_does_not_overflow_noise() {
        assert!((-1.0..=1.0).contains(&noise(5, 1.0e20)));
        let shake = CameraShake {
            trauma: 1.0,
            frequency: 1.0e20,
            ..CameraShake::default()
        };
        let shaken = shake.shake(Viewpoint::default(), 7, 1.0);
        assert!(shaken.position.is_finite());
        assert!(shaken.rotation.is_finite());
    }
}
