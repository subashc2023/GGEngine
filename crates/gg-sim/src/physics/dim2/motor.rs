//! Platformer motors: a player's actions turned into a 2D character's velocity at each tick, the
//! way precise platformers move their heroes.
//!
//! A motor runs, coyote time, jump buffering, variable jumps, air jumps, apex hang, dashes, wall
//! slides, wall jumps, corner correction and dodge rolls. Its state is its component's, so
//! snapshots, replays, rewinds and peers move it alike.

use std::f32::consts::FRAC_1_SQRT_2;
use std::mem;

use gg_core::math::{DVec3, Vec2, libm};
use rapier2d::parry::query::ShapeCastOptions;
use rapier2d::prelude::{Collider, ColliderHandle, Pose, QueryFilter, Shape, Vector};

use super::{CharacterController2D, Physics2D, one_way_up};
use crate::player_input::WorldInputInternal;
use crate::{Component, Entity, EntityId, Reflect, Tick, Transform, World};

#[cfg(test)]
mod tests;

/// Moves a [`CharacterController2D`] by a player's actions, as a precise platformer's hero moves.
///
/// [`step_physics`](crate::step_physics) runs it first in each tick, before characters move. It
/// sets its controller's `velocity` and `gravity` there, so a game leaves those to it. It reads
/// what the controller's last move left: `grounded`, and the walls and ceilings nearby.
///
/// - **Actions.** It reads `walk`, a pair of axes (across runs, down falls faster and aims dashes),
///   and the buttons `jump`, `dash` and `roll`, each named as `Debug` writes it. An action no layer
///   shares is at rest.
/// - **Running.** It speeds up toward `run_speed` and slows to a stop at its rates, each on the
///   ground and in the air. Turning round uses the faster `*_turn` rates.
/// - **Jumping.** A jump leaves at `jump_speed`. It's allowed `coyote_time` after leaving the
///   ground, and a press `jump_buffer` before landing jumps on landing. Letting go while rising
///   keeps `jump_cut` of the speed. Near the top, while jump is held, gravity is `apex_gravity` of
///   itself.
/// - **Air jumps.** A press in the air jumps again at `jump_speed`, `air_jumps` times between
///   landings. Only a press of that tick does: an older one waits for the ground. Coyote time and
///   a wall in reach come first, so they don't spend one.
/// - **Falling.** It falls at most `max_fall_speed`, or `fast_fall_speed` while `walk` is held down.
/// - **Dashing.** A dash goes `dash_distance` in `dash_time` along one of eight directions, with
///   gravity off, after a freeze of `dash_freeze`. It has `dashes` of them, refilled on the ground.
/// - **Walls.** Pressing into a wall within `wall_grace` while falling slides down it at
///   `wall_slide_speed`. A jump there pushes off at `wall_jump`, ignoring the input across for
///   `wall_jump_lock`.
/// - **Corners.** A rise that clips a ceiling's corner by up to `corner_correction` slides round
///   it. A dash across that clips a ledge's top by up to `ledge_pop` pops up onto it.
/// - **Rolling.** A roll on the ground goes `roll_distance` in `roll_time` the way it faces,
///   `invulnerable` for its first `roll_invulnerable`. [`Hitboxes`](crate::Hitboxes) don't strike
///   an invulnerable entity's hurt boxes.
///
/// It sends its entity the events `Jumped`, `WallJumped`, `Landed`, `Dashed` and `Rolled`, each a
/// [`MotorEvent`], for a game's effects. An air jump sends `Jumped`.
/// [`MotorJuice`](crate::MotorJuice) draws some.
///
/// Times are seconds, rounded to whole ticks. Speeds are units a second, and rates units a second
/// squared. Gravities are shares of [`Physics2D::gravity`]'s pull down. Its state, from `facing`
/// on, is the motor's to write and a game's to read.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct PlatformerMotor {
    /// The player whose actions it reads: 0 outside a session.
    pub player: u8,
    /// The pair of axes it runs by, across, and aims dashes and falls faster by.
    #[reflect(default = String::from("Walk"))]
    pub walk: String,
    /// The button it jumps by.
    #[reflect(default = String::from("Jump"))]
    pub jump: String,
    /// The button it dashes by.
    #[reflect(default = String::from("Dash"))]
    pub dash: String,
    /// The button it rolls by.
    #[reflect(default = String::from("Roll"))]
    pub roll: String,

    /// The fastest it runs.
    #[reflect(min = 0.0, default = 7.5)]
    pub run_speed: f32,
    /// How fast it speeds up running on the ground.
    #[reflect(min = 0.0, default = 75.0)]
    pub ground_acceleration: f32,
    /// How fast it slows to a stop on the ground, with nothing held across.
    #[reflect(min = 0.0, default = 90.0)]
    pub ground_deceleration: f32,
    /// How fast it turns round on the ground.
    #[reflect(min = 0.0, default = 150.0)]
    pub ground_turn: f32,
    /// How fast it speeds up in the air.
    #[reflect(min = 0.0, default = 50.0)]
    pub air_acceleration: f32,
    /// How fast it slows in the air, with nothing held across.
    #[reflect(min = 0.0, default = 25.0)]
    pub air_deceleration: f32,
    /// How fast it turns round in the air.
    #[reflect(min = 0.0, default = 90.0)]
    pub air_turn: f32,

    /// How fast a jump leaves the ground.
    #[reflect(min = 0.0, default = 13.5)]
    pub jump_speed: f32,
    /// The share of its speed up a jump keeps when jump is let go while rising.
    #[reflect(min = 0.0, max = 1.0, default = 0.4)]
    pub jump_cut: f32,
    /// How long after leaving the ground a jump is still allowed.
    #[reflect(min = 0.0, default = 0.1)]
    pub coyote_time: f32,
    /// How long before landing a press of jump still jumps on landing.
    #[reflect(min = 0.0, default = 0.1)]
    pub jump_buffer: f32,
    /// The jumps it has in the air between landings: 1 is a double jump.
    #[reflect(default = 0, hashed_when_set)]
    pub air_jumps: u32,
    /// Gravity on the ground and rising.
    #[reflect(min = 0.0, default = 3.5)]
    pub gravity: f32,
    /// Gravity falling.
    #[reflect(min = 0.0, default = 4.5)]
    pub fall_gravity: f32,
    /// The share of gravity near a jump's top while jump is held.
    #[reflect(min = 0.0, default = 0.5)]
    pub apex_gravity: f32,
    /// How slow it goes up or down to be near a jump's top.
    #[reflect(min = 0.0, default = 2.5)]
    pub apex_speed: f32,
    /// The fastest it falls.
    #[reflect(min = 0.0, default = 16.0)]
    pub max_fall_speed: f32,
    /// The fastest it falls while `walk` is held down.
    #[reflect(min = 0.0, default = 24.0)]
    pub fast_fall_speed: f32,

    /// The dashes it has between landings.
    #[reflect(default = 1)]
    pub dashes: u32,
    /// How far a dash goes.
    #[reflect(min = 0.0, default = 3.5)]
    pub dash_distance: f32,
    /// How long a dash takes, after its freeze.
    #[reflect(min = 0.0, default = 0.15)]
    pub dash_time: f32,
    /// How long it holds still as a dash starts: a freeze frame.
    #[reflect(min = 0.0, default = 0.05)]
    pub dash_freeze: f32,

    /// The fastest it slides down a wall it presses into.
    #[reflect(min = 0.0, default = 3.5)]
    pub wall_slide_speed: f32,
    /// How fast a wall jump leaves: away from the wall, and up.
    #[reflect(default = Vec2::new(9.0, 12.5))]
    pub wall_jump: Vec2,
    /// How long after a wall jump the input across is ignored, so it can't climb one wall.
    #[reflect(min = 0.0, default = 0.15)]
    pub wall_jump_lock: f32,
    /// How near a wall must be to slide down it and jump off it, in units.
    #[reflect(min = 0.0, default = 0.2)]
    pub wall_grace: f32,

    /// How far across a rise slides to get round a ceiling's corner, in units.
    #[reflect(min = 0.0, default = 0.25)]
    pub corner_correction: f32,
    /// How far up a dash across pops to get onto a ledge, in units.
    #[reflect(min = 0.0, default = 0.35)]
    pub ledge_pop: f32,

    /// How far a roll goes: none at 0.
    #[reflect(min = 0.0, default = 3.0)]
    pub roll_distance: f32,
    /// How long a roll takes.
    #[reflect(min = 0.0, default = 0.3)]
    pub roll_time: f32,
    /// How long from its start a roll is invulnerable.
    #[reflect(min = 0.0, default = 0.2)]
    pub roll_invulnerable: f32,

    /// Which way it faces: 1 right, -1 left.
    #[reflect(default = 1.0)]
    pub facing: f32,
    /// Whether it stood on the ground at its last tick.
    pub grounded: bool,
    /// The wall within `wall_grace` in the air: -1 on its left, 1 on its right, 0 none.
    pub wall: i8,
    /// Ticks left in which a jump from the air is allowed: coyote time.
    pub coyote: u32,
    /// Ticks left in which a buffered press of jump jumps.
    pub buffer: u32,
    /// Ticks left in which a wall jump ignores the input across.
    pub lock: u32,
    /// Whether it rises from a jump, which letting go of jump cuts.
    pub jumping: bool,
    /// Air jumps left before it lands.
    #[reflect(default = 0, hashed_when_set)]
    pub air_jumps_left: u32,
    /// Dashes left before it lands.
    #[reflect(default = 1)]
    pub dashes_left: u32,
    /// Ticks left of a dash's freeze.
    pub freeze: u32,
    /// Ticks left of a dash, its last slowing it to `run_speed`: 0 when not dashing.
    pub dashing: u32,
    /// Which way the dash goes, of length 1.
    pub dash_direction: Vec2,
    /// Where the dash started, in the world's space.
    pub dash_from: DVec3,
    /// Ticks left of a roll: 0 when not rolling.
    pub rolling: u32,
    /// Whether hits can't strike it, as at a roll's start.
    pub invulnerable: bool,
    /// The fastest it fell since it last stood, for `Landed`.
    pub fall: f32,
    /// Ticks since it last jumped, wall jumps too, up to 255.
    #[reflect(default = SINCE_MOST)]
    pub since_jump: u32,
    /// Ticks since it last landed, up to 255.
    #[reflect(default = SINCE_MOST)]
    pub since_land: u32,
    /// Ticks since its last dash started, up to 255.
    #[reflect(default = SINCE_MOST)]
    pub since_dash: u32,
}

/// The most a motor's `since_*` counts reach and stay at, so an idle motor's state stops changing.
pub(crate) const SINCE_MOST: u32 = 255;

impl Default for PlatformerMotor {
    /// Tuned for a world of tiles a unit wide, a hero about one tall, and the default gravity.
    ///
    /// It runs at 7.5, jumps about 2.7 high, and dashes 3.5 in 10 ticks.
    fn default() -> Self {
        Self {
            player: 0,
            walk: String::from("Walk"),
            jump: String::from("Jump"),
            dash: String::from("Dash"),
            roll: String::from("Roll"),
            run_speed: 7.5,
            ground_acceleration: 75.0,
            ground_deceleration: 90.0,
            ground_turn: 150.0,
            air_acceleration: 50.0,
            air_deceleration: 25.0,
            air_turn: 90.0,
            jump_speed: 13.5,
            jump_cut: 0.4,
            coyote_time: 0.1,
            jump_buffer: 0.1,
            air_jumps: 0,
            gravity: 3.5,
            fall_gravity: 4.5,
            apex_gravity: 0.5,
            apex_speed: 2.5,
            max_fall_speed: 16.0,
            fast_fall_speed: 24.0,
            dashes: 1,
            dash_distance: 3.5,
            dash_time: 0.15,
            dash_freeze: 0.05,
            wall_slide_speed: 3.5,
            wall_jump: Vec2::new(9.0, 12.5),
            wall_jump_lock: 0.15,
            wall_grace: 0.2,
            corner_correction: 0.25,
            ledge_pop: 0.35,
            roll_distance: 3.0,
            roll_time: 0.3,
            roll_invulnerable: 0.2,
            facing: 1.0,
            grounded: false,
            wall: 0,
            coyote: 0,
            buffer: 0,
            lock: 0,
            jumping: false,
            air_jumps_left: 0,
            dashes_left: 1,
            freeze: 0,
            dashing: 0,
            dash_direction: Vec2::ZERO,
            dash_from: DVec3::ZERO,
            rolling: 0,
            invulnerable: false,
            fall: 0.0,
            since_jump: SINCE_MOST,
            since_land: SINCE_MOST,
            since_dash: SINCE_MOST,
        }
    }
}

/// What a [`PlatformerMotor`] sends its entity as it jumps, lands, dashes or rolls.
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect)]
pub struct MotorEvent {
    /// Its velocity: as it leaves for a jump, dash or roll, and as it fell for a landing.
    pub velocity: Vec2,
}

/// An axis's values nearer 0 than this are at rest, so a pad's drift neither runs nor aims.
const DEAD_ZONE: f32 = 0.25;

/// How many steps a corner correction or ledge pop tries, each a share of its reach.
const TRIES: u32 = 8;

/// `seconds` in whole ticks, rounded: none for less than half a tick or a NaN.
fn ticks(seconds: f32) -> u32 {
    let ticks = libm::roundf(seconds / Tick::SECONDS);
    if ticks >= 1.0 { ticks as u32 } else { 0 }
}

/// What a motor's fields tune, in ticks where they're times.
#[derive(Clone, Copy)]
struct Tuning {
    run: f32,
    ground: [f32; 3],
    air: [f32; 3],
    jump: f32,
    cut: f32,
    coyote: u32,
    buffer: u32,
    air_jumps: u32,
    gravity: f32,
    fall_gravity: f32,
    apex_gravity: f32,
    apex_speed: f32,
    max_fall: f32,
    fast_fall: f32,
    dashes: u32,
    dash: u32,
    dash_speed: f32,
    freeze: u32,
    wall_slide: f32,
    wall_jump: Vec2,
    lock: u32,
    grace: f32,
    corner: f32,
    ledge: f32,
    roll: u32,
    roll_speed: f32,
    invulnerable: u32,
}

impl Tuning {
    fn of(motor: &PlatformerMotor) -> Self {
        let dash = ticks(motor.dash_time).max(1);
        let roll = if motor.roll_distance > 0.0 {
            ticks(motor.roll_time).max(1)
        } else {
            0
        };
        Self {
            run: motor.run_speed,
            ground: [
                motor.ground_acceleration,
                motor.ground_deceleration,
                motor.ground_turn,
            ],
            air: [
                motor.air_acceleration,
                motor.air_deceleration,
                motor.air_turn,
            ],
            jump: motor.jump_speed,
            cut: motor.jump_cut,
            coyote: ticks(motor.coyote_time),
            buffer: ticks(motor.jump_buffer).max(1),
            air_jumps: motor.air_jumps,
            gravity: motor.gravity,
            fall_gravity: motor.fall_gravity,
            apex_gravity: motor.apex_gravity,
            apex_speed: motor.apex_speed,
            max_fall: motor.max_fall_speed,
            fast_fall: motor.fast_fall_speed,
            dashes: motor.dashes,
            dash,
            // Exact over whole ticks, so a dash goes its distance.
            dash_speed: motor.dash_distance / (dash as f32 * Tick::SECONDS),
            freeze: ticks(motor.dash_freeze),
            wall_slide: motor.wall_slide_speed,
            wall_jump: motor.wall_jump,
            lock: ticks(motor.wall_jump_lock),
            grace: motor.wall_grace,
            corner: motor.corner_correction,
            ledge: motor.ledge_pop,
            roll,
            roll_speed: match roll {
                0 => 0.0,
                roll => motor.roll_distance / (roll as f32 * Tick::SECONDS),
            },
            invulnerable: ticks(motor.roll_invulnerable),
        }
    }
}

/// A motor's state: its fields from `facing` on.
#[derive(Clone, Copy)]
struct State {
    facing: f32,
    grounded: bool,
    wall: i8,
    coyote: u32,
    buffer: u32,
    lock: u32,
    jumping: bool,
    air_jumps_left: u32,
    dashes_left: u32,
    freeze: u32,
    dashing: u32,
    dash_direction: Vec2,
    dash_from: DVec3,
    rolling: u32,
    invulnerable: bool,
    fall: f32,
    since_jump: u32,
    since_land: u32,
    since_dash: u32,
}

impl State {
    fn of(motor: &PlatformerMotor) -> Self {
        Self {
            facing: motor.facing,
            grounded: motor.grounded,
            wall: motor.wall,
            coyote: motor.coyote,
            buffer: motor.buffer,
            lock: motor.lock,
            jumping: motor.jumping,
            air_jumps_left: motor.air_jumps_left,
            dashes_left: motor.dashes_left,
            freeze: motor.freeze,
            dashing: motor.dashing,
            dash_direction: motor.dash_direction,
            dash_from: motor.dash_from,
            rolling: motor.rolling,
            invulnerable: motor.invulnerable,
            fall: motor.fall,
            since_jump: motor.since_jump,
            since_land: motor.since_land,
            since_dash: motor.since_dash,
        }
    }

    fn write(self, motor: &mut PlatformerMotor) {
        motor.facing = self.facing;
        motor.grounded = self.grounded;
        motor.wall = self.wall;
        motor.coyote = self.coyote;
        motor.buffer = self.buffer;
        motor.lock = self.lock;
        motor.jumping = self.jumping;
        motor.air_jumps_left = self.air_jumps_left;
        motor.dashes_left = self.dashes_left;
        motor.freeze = self.freeze;
        motor.dashing = self.dashing;
        motor.dash_direction = self.dash_direction;
        motor.dash_from = self.dash_from;
        motor.rolling = self.rolling;
        motor.invulnerable = self.invulnerable;
        motor.fall = self.fall;
        motor.since_jump = self.since_jump;
        motor.since_land = self.since_land;
        motor.since_dash = self.since_dash;
    }
}

/// What a motor's tick does to its entity.
struct Planned {
    state: State,
    velocity: Vec2,
    gravity: f32,
    /// How far it slides round a corner or pops onto a ledge before it moves.
    nudge: Vector,
    /// Whether it drops through the one-way collider it stands on.
    drop: bool,
}

/// The motors' workspace, which a copy makes anew.
#[derive(Default)]
pub(crate) struct Motors {
    /// The entities with motors and controllers, by ID.
    found: Vec<(EntityId, Entity)>,
    /// The events of the tick, in the order sent.
    events: Vec<(Entity, &'static str, MotorEvent)>,
}

impl Clone for Motors {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Runs a tick of each [`PlatformerMotor`] with a [`CharacterController2D`], by ID, then sends
/// their events.
///
/// [`step_physics`](crate::step_physics) runs it first. It allocates nothing once its workspace
/// has grown, except as [`World::send`] does.
pub(crate) fn step(world: &mut World) {
    if world.query::<&PlatformerMotor>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let mut motors = (world.resource_mut::<Motors>()).map_or_else(Motors::default, mem::take);
    drive(world, &mut motors);
    for &(entity, name, event) in &motors.events {
        // Alive: the tick's motors despawn nothing.
        world.send(entity, name, &event).expect("alive");
    }
    match world.resource_mut::<Motors>() {
        Some(kept) => *kept = motors,
        None => drop(world.insert_resource(motors)),
    }
}

/// Runs each motor's tick, keeping its events in `motors`.
fn drive(world: &mut World, motors: &mut Motors) {
    let Motors { found, events } = motors;
    found.clear();
    events.clear();
    let moved = world.query::<(Entity, &PlatformerMotor, &CharacterController2D, &Transform)>();
    for (entity, ..) in moved {
        found.push((world.id(entity).expect("a queried entity is alive"), entity));
    }
    found.sort_unstable_by_key(|&(id, _)| id);
    for &(_, entity) in found.iter() {
        let planned = plan(world, entity, events);
        apply(world, entity, planned);
    }
}

/// Writes what `planned` does into `entity`'s components, each only where it changes.
fn apply(world: &mut World, entity: Entity, planned: Planned) {
    let controller = world.get::<CharacterController2D>(entity).expect("found");
    if controller.velocity != planned.velocity
        || controller.gravity.to_bits() != planned.gravity.to_bits()
        || (planned.drop && !controller.drop_through)
    {
        let controller = world
            .get_mut::<CharacterController2D>(entity)
            .expect("found");
        controller.velocity = planned.velocity;
        controller.gravity = planned.gravity;
        controller.drop_through |= planned.drop;
    }
    if planned.nudge != Vector::ZERO {
        let transform = world.get_mut::<Transform>(entity).expect("found");
        transform.translation.x += planned.nudge.x;
        transform.translation.y += planned.nudge.y;
    }
    let motor = world.get_mut::<PlatformerMotor>(entity).expect("found");
    planned.state.write(motor);
}

/// What the actions a motor reads hold this tick.
struct Input {
    walk: Vec2,
    jump_held: bool,
    jump: bool,
    dash: bool,
    roll: bool,
}

impl Input {
    fn of(world: &World, motor: &PlatformerMotor) -> Self {
        let player = motor.player;
        let walk = world.action(player, &motor.walk);
        let rest = |axis: f32| if axis.abs() < DEAD_ZONE { 0.0 } else { axis };
        Self {
            walk: Vec2::new(rest(walk.x), rest(walk.y)).clamp(Vec2::NEG_ONE, Vec2::ONE),
            jump_held: world.action(player, &motor.jump) != Vec2::ZERO,
            jump: world.action_pressed_by(&motor.jump, player),
            dash: world.action_pressed_by(&motor.dash, player),
            roll: world.action_pressed_by(&motor.roll, player),
        }
    }
}

/// The sign of `x`: 1, -1, or 0 for 0 and NaN.
fn sign(x: f32) -> f32 {
    if x > 0.0 {
        1.0
    } else if x < 0.0 {
        -1.0
    } else {
        0.0
    }
}

/// The lesser of `a` and `b`, normalizing zero to `+0.0`, because `f32::min`'s zeros' signs are
/// the platform's.
fn min_f32(a: f32, b: f32) -> f32 {
    let picked = if a.is_nan() || b < a { b } else { a };
    if picked == 0.0 { 0.0 } else { picked }
}

/// The greater of `a` and `b`, normalizing zero to `+0.0`, like [`min_f32`].
fn max_f32(a: f32, b: f32) -> f32 {
    let picked = if a.is_nan() || b > a { b } else { a };
    if picked == 0.0 { 0.0 } else { picked }
}

/// `from` moved toward `to` by at most `by`.
fn toward(from: f32, to: f32, by: f32) -> f32 {
    if from < to {
        min_f32(from + by, to)
    } else {
        max_f32(from - by, to)
    }
}

/// A motor's tick for `entity`: what it does and the events it sends, into `events`.
fn plan(
    world: &World,
    entity: Entity,
    events: &mut Vec<(Entity, &'static str, MotorEvent)>,
) -> Planned {
    let motor = world.get::<PlatformerMotor>(entity).expect("found");
    let controller = *world.get::<CharacterController2D>(entity).expect("found");
    let at = world.get::<Transform>(entity).expect("found").translation;
    let tuning = Tuning::of(motor);
    let input = Input::of(world, motor);
    let mut state = State::of(motor);
    let physics = world.resource::<Physics2D>();
    let pull = physics.map_or(9.81, |physics| -physics.gravity.y);
    let solid = |_: ColliderHandle, collider: &Collider| one_way_up(collider).is_none();
    let one_way = |_: ColliderHandle, collider: &Collider| one_way_up(collider).is_some();
    let probe = physics.and_then(|physics| Probe::new(physics, entity, at, &solid));
    let under = physics.and_then(|physics| Probe::new(physics, entity, at, &one_way));
    let mut planned = Planned {
        state,
        velocity: controller.velocity,
        gravity: tuning.gravity,
        nudge: Vector::ZERO,
        drop: false,
    };
    let mut event = |name: &'static str, velocity: Vec2| {
        events.push((entity, name, MotorEvent { velocity }));
    };
    let grounded = controller.grounded;
    let mut v = controller.velocity;
    for since in [
        &mut state.since_jump,
        &mut state.since_land,
        &mut state.since_dash,
    ] {
        *since = since.saturating_add(1).min(SINCE_MOST);
    }
    if grounded && !state.grounded {
        event("Landed", Vec2::new(v.x, -state.fall));
        state.since_land = 0;
    }
    state.grounded = grounded;
    if grounded {
        state.fall = 0.0;
        state.coyote = tuning.coyote;
        state.jumping = false;
        state.air_jumps_left = tuning.air_jumps;
        if state.dashing == 0 {
            state.dashes_left = tuning.dashes;
        }
    }
    state.wall = match &probe {
        Some(probe) if !grounded => probe.wall(tuning.grace, sign(input.walk.x)),
        _ => 0,
    };
    let across = input.walk.x;
    let steering = state.lock == 0 && state.dashing == 0 && state.rolling == 0;
    if across != 0.0 && steering {
        state.facing = sign(across);
    }
    if input.jump {
        state.buffer = tuning.buffer;
    }
    if input.dash && state.dashes_left > 0 && state.dashing == 0 && state.freeze == 0 {
        let aimed = Vec2::new(sign(input.walk.x), sign(input.walk.y));
        let direction = match aimed {
            Vec2::ZERO => Vec2::new(state.facing, 0.0),
            aimed if aimed.x != 0.0 && aimed.y != 0.0 => aimed * FRAC_1_SQRT_2,
            aimed => aimed,
        };
        state.dashes_left -= 1;
        state.freeze = tuning.freeze;
        state.dashing = tuning.dash.saturating_add(1);
        state.dash_direction = direction;
        state.dash_from = at;
        state.since_dash = 0;
        state.jumping = false;
        state.rolling = 0;
        state.lock = 0;
        if direction.x != 0.0 {
            state.facing = sign(direction.x);
        }
        event("Dashed", direction * tuning.dash_speed);
    }
    if input.roll && grounded && tuning.roll > 0 && state.dashing == 0 && state.rolling == 0 {
        state.rolling = tuning.roll;
        event("Rolled", Vec2::new(state.facing * tuning.roll_speed, 0.0));
    }
    let mut gravity;
    if state.freeze > 0 {
        // A freeze frame: it holds still, and the dash goes on after.
        state.freeze -= 1;
        v = Vec2::ZERO;
        gravity = 0.0;
    } else if state.dashing > 1 {
        state.dashing -= 1;
        v = state.dash_direction * tuning.dash_speed;
        gravity = 0.0;
        if let Some(probe) = &probe {
            let way = Vector::new(f64::from(v.x), f64::from(v.y)) * f64::from(Tick::SECONDS);
            let prefer = if v.x == 0.0 { state.facing } else { sign(v.x) };
            if v.y > 0.0 {
                planned.nudge += probe.round_corner(way.y, prefer.into(), tuning.corner.into());
            } else if v.x != 0.0 {
                planned.nudge += probe.pop_up(way.x, tuning.ledge.into());
            }
        }
    } else {
        if state.dashing == 1 {
            // The dash ends at running speed at most, whichever way it went.
            state.dashing = 0;
            let speed = v.length();
            if speed > 0.0 && speed > tuning.run {
                v *= tuning.run / speed;
            }
        }
        if state.rolling > 0 {
            v.x = state.facing * tuning.roll_speed;
            state.invulnerable = tuning.roll.saturating_sub(state.rolling) < tuning.invulnerable;
            state.rolling -= 1;
        } else if state.lock > 0 {
            state.lock -= 1;
            state.invulnerable = false;
        } else {
            state.invulnerable = false;
            let [speed_up, slow, turn] = if grounded { tuning.ground } else { tuning.air };
            let target = across * tuning.run;
            let rate = if across == 0.0 {
                slow
            } else if v.x != 0.0 && sign(v.x) != sign(across) {
                turn
            } else if v.x.abs() > target.abs() {
                // Faster than it runs, as after a dash: it slows as with nothing held.
                slow
            } else {
                speed_up
            };
            v.x = toward(v.x, target, rate * Tick::SECONDS);
        }
        if state.buffer > 0 {
            let standing = grounded || state.coyote > 0;
            let on_one_way = under.as_ref().is_some_and(Probe::standing_on);
            if grounded && input.walk.y < 0.0 && on_one_way {
                // Down and jump drop through the one-way collider it stands on.
                planned.drop = true;
                state.buffer = 0;
            } else if standing {
                v.y = tuning.jump;
                state.jumping = true;
                state.coyote = 0;
                state.buffer = 0;
                state.rolling = 0;
                state.invulnerable = false;
                state.since_jump = 0;
                event("Jumped", v);
            } else if state.wall != 0 {
                let away = -f32::from(state.wall);
                v = Vec2::new(away * tuning.wall_jump.x, tuning.wall_jump.y);
                state.lock = tuning.lock;
                state.facing = away;
                state.jumping = true;
                state.buffer = 0;
                state.since_jump = 0;
                event("WallJumped", v);
            } else if input.jump && state.air_jumps_left > 0 {
                // Only a press of this tick: a buffered one waits for the ground.
                v.y = tuning.jump;
                state.air_jumps_left -= 1;
                state.jumping = true;
                state.buffer = 0;
                state.rolling = 0;
                state.invulnerable = false;
                state.since_jump = 0;
                event("Jumped", v);
            }
        }
        if state.jumping && !input.jump_held && v.y > 0.0 {
            v.y *= tuning.cut;
            state.jumping = false;
        }
        if v.y <= 0.0 {
            state.jumping = false;
        }
        let near_top = v.y.abs() < tuning.apex_speed && input.jump_held && !grounded;
        gravity = if v.y > 0.0 || grounded {
            tuning.gravity
        } else {
            tuning.fall_gravity
        };
        if near_top {
            gravity *= tuning.apex_gravity;
        }
        let sliding = state.wall != 0 && across * f32::from(state.wall) > 0.0 && v.y <= 0.0;
        let most = if sliding {
            tuning.wall_slide
        } else if input.walk.y < 0.0 {
            tuning.fast_fall
        } else {
            tuning.max_fall
        };
        let falls = pull * gravity * Tick::SECONDS;
        if !grounded && v.y - falls < -most {
            // At its top speed down, it falls no faster; faster than that, it slows toward it.
            v.y = if v.y < -most {
                min_f32(v.y + falls, -most)
            } else {
                -most
            };
            gravity = 0.0;
        }
        let rise = v.y - pull * gravity * Tick::SECONDS;
        if rise > 0.0
            && let Some(probe) = &probe
        {
            let up = f64::from(rise) * f64::from(Tick::SECONDS);
            let prefer = if v.x == 0.0 { state.facing } else { sign(v.x) };
            planned.nudge += probe.round_corner(up, prefer.into(), tuning.corner.into());
        }
    }
    if !grounded {
        state.coyote = state.coyote.saturating_sub(1);
        let falling = pull * gravity * Tick::SECONDS - v.y;
        state.fall = max_f32(state.fall, falling);
    }
    state.buffer = state.buffer.saturating_sub(1);
    planned.state = state;
    planned.velocity = v;
    planned.gravity = gravity;
    planned
}

/// A character's collider where its entity is, and what it would overlap moved.
struct Probe<'a> {
    queries: rapier2d::pipeline::QueryPipeline<'a>,
    shape: &'a dyn Shape,
    at: Pose,
    /// The gap a character keeps from what it moves against, as its controller keeps it.
    gap: f64,
}

impl<'a> Probe<'a> {
    /// `entity`'s character's collider at `at`, among the colliders `colliders` picks. Solid ones
    /// only, of bodies that aren't dynamic, and not its own. None if its character isn't made yet.
    fn new(
        physics: &'a Physics2D,
        entity: Entity,
        at: DVec3,
        colliders: &'a impl Fn(ColliderHandle, &Collider) -> bool,
    ) -> Option<Self> {
        let character = physics.characters.get(entity)?;
        let rapier = &physics.rapier;
        let collider = rapier.colliders.get(character.collider)?;
        let body = rapier.bodies.get(character.body)?;
        let on_body = collider.position_wrt_parent().copied();
        let placed = Pose::from_parts(Vector::new(at.x, at.y), *body.rotation());
        let filter = QueryFilter::exclude_dynamic()
            .exclude_rigid_body(character.body)
            .exclude_sensors()
            .groups(collider.collision_groups())
            .predicate(colliders);
        let dispatcher = rapier.narrow_phase.query_dispatcher();
        let queries = (rapier.broad_phase).as_query_pipeline(
            dispatcher,
            &rapier.bodies,
            &rapier.colliders,
            filter,
        );
        let shape = collider.shape();
        let gap = 0.01 * shape.compute_local_aabb().extents().y;
        Some(Self {
            queries,
            shape,
            at: placed * on_body.unwrap_or(Pose::IDENTITY),
            gap: if gap > 0.0 && gap.is_finite() {
                gap
            } else {
                0.0
            },
        })
    }

    /// Whether the collider moved by `by` overlaps one of the colliders.
    fn overlaps(&self, by: Vector) -> bool {
        let moved = Pose::from_translation(by) * self.at;
        self.queries
            .intersect_shape(moved, self.shape)
            .next()
            .is_some()
    }

    /// Whether the collider stands on one of the colliders: within its gap and a little more.
    fn standing_on(&self) -> bool {
        self.overlaps(Vector::new(0.0, -(2.0 * self.gap + 0.05)))
    }

    /// The side of the wall within `grace` across: -1 left, 1 right, 0 none. The side `pressed`
    /// goes first.
    fn wall(&self, grace: f32, pressed: f32) -> i8 {
        let grace = f64::from(grace);
        if grace <= 0.0 {
            return 0;
        }
        let first = if pressed < 0.0 { -1.0 } else { 1.0 };
        for side in [first, -first] {
            let options = ShapeCastOptions {
                max_time_of_impact: grace,
                target_distance: 0.0,
                stop_at_penetration: false,
                compute_impact_geometry_on_penetration: true,
            };
            let toward = Vector::new(side, 0.0);
            let hit = self
                .queries
                .cast_shape(&self.at, toward, self.shape, options);
            // A wall faces back across, within 45 degrees.
            if hit.is_some_and(|(_, hit)| hit.normal1.x * side < -std::f64::consts::FRAC_1_SQRT_2) {
                return if side > 0.0 { 1 } else { -1 };
            }
        }
        0
    }

    /// How far across a rise of `up` slides to get round the ceiling it would meet: up to
    /// `reach`, the nearest first, `prefer`'s way first. None if it meets none or can't get round.
    fn round_corner(&self, up: f64, prefer: f64, reach: f64) -> Vector {
        let lift = up + self.gap;
        if reach <= 0.0 || !self.overlaps(Vector::new(0.0, lift)) {
            return Vector::ZERO;
        }
        let prefer = if prefer < 0.0 { -1.0 } else { 1.0 };
        for step in 1..=TRIES {
            let across = reach * f64::from(step) / f64::from(TRIES);
            for side in [prefer, -prefer] {
                let x = across * side;
                if !self.overlaps(Vector::new(x, self.gap)) && !self.overlaps(Vector::new(x, lift))
                {
                    return Vector::new(x, 0.0);
                }
            }
        }
        Vector::ZERO
    }

    /// How far up a move of `across` pops to get onto the ledge it would meet: up to `reach`, the
    /// least first, and a gap more. None if it meets none or can't get on.
    fn pop_up(&self, across: f64, reach: f64) -> Vector {
        if reach <= 0.0 || !self.overlaps(Vector::new(across, 0.0)) {
            return Vector::ZERO;
        }
        for step in 1..=TRIES {
            let up = reach * f64::from(step) / f64::from(TRIES) + self.gap;
            if !self.overlaps(Vector::new(0.0, up)) && !self.overlaps(Vector::new(across, up)) {
                return Vector::new(0.0, up);
            }
        }
        Vector::ZERO
    }
}
