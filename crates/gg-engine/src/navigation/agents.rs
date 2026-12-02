//! Agents at the ticks.
//!
//! Each agent plans its path when its destination or the navmesh changes, heads for the next
//! corner, and steers round neighbors. Its velocity goes to what moves it. An agent no path reaches
//! searches again only once it stands on another polygon.

use gg_core::math::{Vec2, Vec3};
use tracing::{debug, warn};

use super::avoid::{Disc, Lines, MAX_NEIGHBORS, TIME_HORIZON};
use super::bake::across;
use super::mesh::NavMesh;
use super::path::Search;
use super::{NavAgent, Navigation, to_nav, to_world};
use crate::ecs::mix64;
use crate::{
    CharacterController2D, CharacterController3D, Entity, EntityId, RigidBody2D, RigidBody3D, Tick,
    Transform, World,
};

/// How far apart in height agents on different floors are, when no navmesh says how tall an agent
/// is.
///
/// Agents avoid each other only on the same floor.
const FLOOR_APART: f32 = 2.0;

/// An agent as a tick finds it.
///
/// It holds the velocities (across) the agent chose at the last tick, prefers at this tick and
/// chooses at this tick.
#[derive(Clone, Copy)]
struct Mover {
    entity: Entity,
    id: EntityId,
    position: Vec3,
    velocity: Vec2,
    radius: f32,
    speed: f32,
    preferred: Vec2,
    chosen: Vec2,
}

/// What agents' steps work in.
///
/// It's kept between ticks, so the steps allocate nothing once they have room. It holds:
///
/// - the agents by ID;
/// - an agent's neighbors as (distance squared, ID, place among the agents);
/// - avoidance's lines;
/// - the agents no path reached at the last tick, by ID, and those this tick, by ID.
#[derive(Default)]
pub(super) struct Crowd {
    movers: Vec<Mover>,
    near: Vec<(f32, EntityId, u32)>,
    lines: Lines,
    unreached: Vec<Unreached>,
    still_unreached: Vec<Unreached>,
}

/// An agent no path reached: its ID, its [`NavAgent::planned`], and the polygon it searched from.
///
/// Whether a path joins two polygons depends only on the navmesh. So while the agent's plan and
/// polygon stay as they were, a search would fail again, and the agent skips it. Skipping changes
/// nothing a tick does, so a copy of the world, which starts without these, steps alike.
#[derive(Clone, Copy)]
struct Unreached {
    id: EntityId,
    planned: u64,
    from: u32,
}

/// `value` as a speed or radius: 0 if negative or not a number.
fn size_of(value: f32) -> f32 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        0.0
    }
}

/// [`NavAgent::planned`]: the navmesh's fingerprint mixed with the destination's bits.
///
/// It's never 0, because 0 stands for no plan.
pub(super) fn plan_key(fingerprint: u64, to: Vec3) -> u64 {
    let [x, y, z] = to.to_array().map(|at| u64::from(at.to_bits()));
    mix64(mix64(fingerprint ^ x) ^ ((y << 32) | z)).max(1)
}

/// Steps `navigation`'s agents a tick.
///
/// The agents are those with a [`NavAgent`] and a [`Transform`], by ID, except those under a
/// parent. Each of those is warned of once. Each agent plans and heads for its next corner. Then
/// each steers round its neighbors. Then each velocity goes to what moves its agent.
///
/// On a 2D navmesh, agents work in its space ([`to_nav`]): their positions as found, and their
/// destinations and corners while they plan and head. Their corners go back to the world's plane
/// after.
pub(super) fn step(navigation: &mut Navigation, world: &mut World) {
    let Navigation {
        mesh,
        flat,
        fingerprint,
        search,
        crowd,
        children,
        alone,
        ..
    } = navigation;
    let mesh = mesh.as_deref();
    let flat = *flat;
    let Crowd {
        movers,
        near,
        lines,
        unreached,
        still_unreached,
    } = crowd;
    movers.clear();
    still_unreached.clear();
    children.retain(|&child| {
        world.get::<NavAgent>(child).is_some() && matches!(world.parent(child), Ok(Some(_)))
    });
    let mut waiting = None;
    for (entity, agent, transform) in world.query::<(Entity, &NavAgent, &Transform)>() {
        let id = world.id(entity).expect("found alive");
        if matches!(world.parent(entity), Ok(Some(_))) {
            if !children.contains(&entity) {
                warn!(
                    code = "navigation.child_agent",
                    entity = %id,
                    "Entity {id}'s NavAgent isn't moved: it's under a parent, whose space its \
                     transform is in"
                );
                children.push(entity);
            }
            continue;
        }
        if agent.destination.is_some() {
            waiting = Some(id);
        }
        movers.push(Mover {
            entity,
            id,
            // Navigation is in `f32`, which is precise enough within some 16 km of the origin.
            position: if flat {
                to_nav(transform.translation.as_vec3())
            } else {
                transform.translation.as_vec3()
            },
            velocity: if flat {
                agent.velocity.truncate()
            } else {
                across(agent.velocity)
            },
            radius: size_of(agent.radius),
            speed: size_of(agent.speed),
            preferred: Vec2::ZERO,
            chosen: Vec2::ZERO,
        });
    }
    if *fingerprint != 0 {
        *alone = false;
    } else if let Some(id) = waiting.filter(|_| !*alone) {
        warn!(
            code = "navigation.no_volume",
            entity = %id,
            "Entity {id}'s NavAgent has a destination, but the world has no NavMeshVolume or \
             NavMeshVolume2D to bake a navmesh from: its agents stand"
        );
        *alone = true;
    }
    movers.sort_unstable_by_key(|mover| mover.id);

    for mover in movers.iter_mut() {
        let agent = world.get_mut::<NavAgent>(mover.entity);
        let agent = agent.expect("found with one this tick");
        let unreached = (unreached.as_slice(), &mut *still_unreached);
        if flat {
            let destination = agent.destination;
            agent.destination = destination.map(to_nav);
            agent.corners.iter_mut().for_each(|at| *at = to_nav(*at));
            mover.preferred = head(agent, mover, mesh, (search, unreached), *fingerprint);
            agent.corners.iter_mut().for_each(|at| *at = to_world(*at));
            agent.destination = destination;
        } else {
            mover.preferred = head(agent, mover, mesh, (search, unreached), *fingerprint);
        }
    }
    std::mem::swap(unreached, still_unreached);

    let apart = mesh.map_or(FLOOR_APART, |mesh| mesh.height);
    // Room for every agent, so it grows only as agents come.
    near.clear();
    near.reserve(movers.len());
    // Every pair is compared, O(n²): some 0.2 ms a tick for 100 agents in a release build. The
    // ceiling is some hundreds of agents. Past it, a grid of cells as wide as the neighbors'
    // range, filled each tick, would find neighbors in linear time.
    for i in 0..movers.len() {
        let me = movers[i];
        near.clear();
        for (j, other) in movers.iter().enumerate() {
            // Compared this way, a height that isn't a number is on no floor.
            let same_floor = (other.position.y - me.position.y).abs() < apart;
            if j == i || !same_floor {
                continue;
            }
            let distance = across(other.position).distance_squared(across(me.position));
            let range = (me.speed + other.speed) * TIME_HORIZON + me.radius + other.radius;
            if distance < range * range {
                near.push((distance, other.id, j as u32));
            }
        }
        near.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
        near.truncate(MAX_NEIGHBORS);
        let disc = |mover: &Mover, side: f32| Disc {
            position: across(mover.position),
            velocity: mover.velocity,
            radius: mover.radius,
            side,
        };
        let neighbors = near.iter().map(|&(_, id, j)| {
            // Which way along X to leave a neighbor in the very same place, by ID order.
            let side = if me.id < id { 1.0 } else { -1.0 };
            disc(&movers[j as usize], side)
        });
        let chosen = lines.velocity(disc(&me, 0.0), neighbors, me.preferred, me.speed);
        movers[i].chosen = chosen;
    }

    for mover in movers.iter() {
        if flat {
            apply_flat(world, mesh, mover);
        } else {
            apply(world, mesh, mover);
        }
    }
}

/// The most corners an agent keeps, and the room its corners get when first planned.
///
/// A longer path keeps its first corners. The agent plans on from the last kept as it heads for it,
/// like Detour's corridor. So ticks allocate nothing once an agent has planned.
pub(super) const CORNERS: usize = 16;

/// Plans `agent`'s path from where `mover` is, and gives its preferred velocity.
///
/// It plans if the agent's destination or the navmesh (`fingerprint`) changed. It also plans while
/// the agent has a destination but no path. Such an agent started off the navmesh (falling or
/// knocked off), or no path reaches its destination. Off the navmesh, it plans each tick, which
/// costs little. With no path, it plans again only once it stands on another polygon. `unreached`
/// holds the agents no path reached at the last tick, by ID, and takes those of this tick in turn.
/// It plans on from where it is as it heads for the last of [`CORNERS`] corners short of its
/// destination.
///
/// It moves the agent past each corner from which the next corner is in sight on its floor. It
/// also moves it past each corner within reach while it stands on the corner's floor. Reach is its
/// radius or a tick's way, whichever is farther. So an agent pushed aside doesn't go back for a
/// corner it no longer needs. No agent takes a floor over or under its way for its own.
///
/// Returns the preferred velocity, across:
///
/// - toward the next corner at its speed, slowing to reach the last corner within a tick;
/// - none within its stopping distance of the last corner, on its floor;
/// - none without a path.
///
/// An agent coming over a corner on another floor (pushed off a platform) plans again next tick.
fn head(
    agent: &mut NavAgent,
    mover: &Mover,
    mesh: Option<&NavMesh>,
    (search, (unreached, still_unreached)): (&mut Search, (&[Unreached], &mut Vec<Unreached>)),
    fingerprint: u64,
) -> Vec2 {
    let planned = agent.destination.map_or(0, |to| plan_key(fingerprint, to));
    let unplanned = agent.destination.is_some() && agent.corners.is_empty();
    if planned != agent.planned || unplanned {
        let afresh = planned != agent.planned;
        agent.planned = planned;
        let id = mover.id;
        // The polygon it stands on, which a search would start from.
        let from = mesh
            .and_then(|mesh| mesh.nearest(mover.position, mesh.height))
            .map(|(polygon, _)| polygon);
        let was = (unreached.binary_search_by_key(&id, |it| it.id).ok())
            .map(|at| unreached[at])
            .filter(|was| !afresh && was.planned == planned && Some(was.from) == from);
        let found = match was {
            // Left as the search would leave it.
            Some(_) => {
                agent.corner = 0;
                agent.corners.clear();
                Some(false)
            }
            None => plan(agent, mover.position, mesh, search),
        };
        if let (Some(false), Some(from)) = (found, from) {
            // Agents come by ID, so these stay in ID order.
            still_unreached.push(Unreached { id, planned, from });
        }
        if let (Some(false), true, Some(to)) = (found, afresh, agent.destination) {
            debug!(
                code = "navigation.no_path",
                entity = %id,
                "Entity {id}'s NavAgent finds no path to {to}: it stands, searching again once \
                 the navmesh changes or it stands on another polygon"
            );
        }
    }
    let dt = Tick::DT.as_secs_f32();
    let reach = if mover.radius > mover.speed * dt {
        mover.radius
    } else {
        mover.speed * dt
    };
    let mut corner = pass(agent, mover, mesh, reach);
    if corner + 1 == CORNERS && cut_short(agent, mesh) {
        plan(agent, mover.position, mesh, search);
        corner = pass(agent, mover, mesh, reach);
    }
    let Some(last) = agent.corners.len().checked_sub(1) else {
        agent.arrived = false;
        return Vec2::ZERO;
    };
    let here = across(mover.position);
    // Whether the agent stands on a corner's floor. It always does without a navmesh.
    let on = |corner: Vec3| mesh.is_none_or(|mesh| mesh.stands(mover.position, corner.y));
    let target = agent.corners[corner];
    let way = across(target) - here;
    let distance = way.length();
    if distance <= reach && !on(target) {
        agent.planned = 0;
        agent.arrived = false;
        return Vec2::ZERO;
    }
    let arrived = corner == last && distance <= agent.stopping_distance && on(target);
    agent.arrived = arrived;
    // Compared this way, a way that isn't a number goes nowhere.
    let away = distance > 0.0;
    if arrived || !away {
        return Vec2::ZERO;
    }
    let speed = if corner == last && distance / dt < mover.speed {
        distance / dt
    } else {
        mover.speed
    };
    way * (speed / distance)
}

/// Replans `agent`'s corners from `from` to its destination, at most [`CORNERS`] of them.
///
/// Returns whether a path joins them, or `None` without a destination or `mesh`.
fn plan(
    agent: &mut NavAgent,
    from: Vec3,
    mesh: Option<&NavMesh>,
    search: &mut Search,
) -> Option<bool> {
    agent.corner = 0;
    agent.corners.clear();
    agent.corners.reserve(CORNERS);
    let (to, mesh) = (agent.destination?, mesh?);
    Some(mesh.find_path(search, (from, to), &mut agent.corners, CORNERS))
}

/// Moves `agent` past the corners it needs no more, as [`head`] says, and gives the one it heads
/// for. That's 0 without corners.
///
/// It passes a corner from which the next corner is in sight on its floor, or one within `reach`
/// while it stands on the corner's floor.
fn pass(agent: &mut NavAgent, mover: &Mover, mesh: Option<&NavMesh>, reach: f32) -> usize {
    let Some(last) = agent.corners.len().checked_sub(1) else {
        return 0;
    };
    let here = across(mover.position);
    let on = |corner: Vec3| mesh.is_none_or(|mesh| mesh.stands(mover.position, corner.y));
    let mut corner = (agent.corner as usize).min(last);
    let floor = mesh.and_then(|mesh| Some((mesh, mesh.floor_under(mover.position)?)));
    while corner < last {
        let at = agent.corners[corner];
        let reached = here.distance(across(at)) <= reach && on(at);
        let next = agent.corners[corner + 1];
        let seen = floor.is_some_and(|(mesh, floor)| mesh.in_sight(here, floor, next));
        if !(reached || seen) {
            break;
        }
        corner += 1;
    }
    agent.corner = corner as u32;
    corner
}

/// Whether `agent` keeps [`CORNERS`] corners, the last short of its destination snapped to `mesh`.
///
/// Its path then had more corners than it keeps.
fn cut_short(agent: &NavAgent, mesh: Option<&NavMesh>) -> bool {
    let (Some(to), Some(mesh), Some(&last)) = (agent.destination, mesh, agent.corners.last())
    else {
        return false;
    };
    let snapped = mesh.nearest(to, mesh.height);
    agent.corners.len() == CORNERS && snapped.is_none_or(|(_, to)| to != last)
}

/// Gives the velocity `mover` chose, across, to its [`NavAgent::velocity`] and to what moves it.
///
/// What moves it is its [`CharacterController3D`]'s velocity, else its [`RigidBody3D`]'s (the rest
/// is physics'), else its [`Transform`], moved along the navmesh by [`walk`]. Each is written only
/// if it changes.
fn apply(world: &mut World, mesh: Option<&NavMesh>, mover: &Mover) {
    let entity = mover.entity;
    let chosen = mover.chosen;
    let velocity = Vec3::new(chosen.x, 0.0, chosen.y);
    let agent = world
        .get::<NavAgent>(entity)
        .expect("found with one this tick");
    if agent.velocity != velocity {
        let agent = world.get_mut::<NavAgent>(entity).expect("found with one");
        agent.velocity = velocity;
    }
    let changes = |velocity: Vec3| (velocity.x, velocity.z) != (chosen.x, chosen.y);
    if let Some(controller) = world.get::<CharacterController3D>(entity) {
        if changes(controller.velocity) {
            let controller = world.get_mut::<CharacterController3D>(entity);
            let controller = controller.expect("found with one");
            controller.velocity.x = chosen.x;
            controller.velocity.z = chosen.y;
        }
        return;
    }
    if let Some(body) = world.get::<RigidBody3D>(entity) {
        if changes(body.velocity) {
            let body = world
                .get_mut::<RigidBody3D>(entity)
                .expect("found with one");
            body.velocity.x = chosen.x;
            body.velocity.z = chosen.y;
        }
        return;
    }
    if chosen == Vec2::ZERO {
        return;
    }
    let at = mover.position;
    let walked = walk(mesh, at, chosen * Tick::DT.as_secs_f32());
    if walked != at {
        let transform = world.get_mut::<Transform>(entity).expect("found with one");
        transform.translation = walked.as_dvec3();
    }
}

/// Gives the velocity `mover` chose to its [`NavAgent::velocity`] and to what moves it, on a 2D
/// navmesh.
///
/// What moves it is its [`CharacterController2D`]'s velocity, else its [`RigidBody2D`]'s, else
/// its [`Transform`], moved along the navmesh by [`walk`] and keeping its z. Each is written only if
/// it changes. The velocity is in the XY plane, up included, so a character it steers is one that
/// gravity doesn't pull, as seen from above.
fn apply_flat(world: &mut World, mesh: Option<&NavMesh>, mover: &Mover) {
    let entity = mover.entity;
    let chosen = mover.chosen;
    let agent = world
        .get::<NavAgent>(entity)
        .expect("found with one this tick");
    if agent.velocity != chosen.extend(0.0) {
        let agent = world.get_mut::<NavAgent>(entity).expect("found with one");
        agent.velocity = chosen.extend(0.0);
    }
    if let Some(controller) = world.get::<CharacterController2D>(entity) {
        if controller.velocity != chosen {
            let controller = world.get_mut::<CharacterController2D>(entity);
            controller.expect("found with one").velocity = chosen;
        }
        return;
    }
    if let Some(body) = world.get::<RigidBody2D>(entity) {
        if body.velocity != chosen {
            let body = world.get_mut::<RigidBody2D>(entity);
            body.expect("found with one").velocity = chosen;
        }
        return;
    }
    if chosen == Vec2::ZERO {
        return;
    }
    let at = mover.position;
    let walked = walk(mesh, at, chosen * Tick::DT.as_secs_f32());
    if walked != at {
        let transform = world.get_mut::<Transform>(entity).expect("found with one");
        let z = transform.translation.z;
        transform.translation = to_world(walked).as_dvec3();
        transform.translation.z = z;
    }
}

/// Where an agent at `at` that nothing else moves goes by `step` across.
///
/// It goes along the navmesh, its height following the floor, and is kept to the mesh. A step off
/// the mesh goes to the mesh's nearest point within the step's length on a floor it steps onto,
/// sliding along the edge. If there's no such point, the agent stays put. Without a floor under it,
/// or a mesh, it goes straight on at its height.
fn walk(mesh: Option<&NavMesh>, at: Vec3, step: Vec2) -> Vec3 {
    let there = Vec3::new(at.x + step.x, at.y, at.z + step.y);
    let Some((mesh, floor)) = mesh.and_then(|mesh| Some((mesh, mesh.floor_under(at)?))) else {
        return there;
    };
    if let Some(next) = mesh.floor_near(across(there), floor) {
        return Vec3::new(there.x, at.y + (next - floor), there.z);
    }
    let wanted = Vec3::new(there.x, floor, there.z);
    match mesh.nearest(wanted, step.length()) {
        Some((_, onto)) if (onto.y - floor).abs() <= mesh.step_height => {
            Vec3::new(onto.x, at.y + (onto.y - floor), onto.z)
        }
        _ => at,
    }
}
