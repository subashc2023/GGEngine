//! Agents at the ticks.
//!
//! Each agent plans its path when its destination or the navmesh changes, heads for the next
//! corner, and steers round neighbors. Its velocity goes to what moves it. An agent no path reaches
//! searches again only once it stands on another polygon. A flowing agent heads down its
//! destination's flow field instead.

use gg_core::math::{Vec2, Vec3};
use std::cmp::Ordering;
use tracing::{debug, warn};

use super::avoid::{Disc, Lines, MAX_NEIGHBORS, TIME_HORIZON};
use super::bake::across;
use super::flow::{Fields, Way};
use super::mesh::{CorridorWalk, NavMesh};
use super::near::Grid;
use super::path::Search;
use super::{NavAgent, Navigation, to_nav, to_world};
use crate::codes;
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

/// How far along its field from the destination a flowing agent settles on touching a settled one,
/// in its radius times the square root of the field's followers.
///
/// A crowd of `n` packs round its destination within some 1.1 radii times √n. The rest is room for
/// walls. Past it, an agent queued behind settled ones, as in a gap, keeps on while the queue moves.
const HEAP: f32 = 2.5;

/// How slow, as a share of its speed, a flowing agent past [`HEAP`] went down its field at the last
/// tick to settle on touching a settled one: blocked, as behind a crowd filling a gap. Jostled in a
/// crowd, it goes as fast but no way in particular.
const BLOCKED: f32 = 0.1;

/// How near two flowing agents count as touching, as a share of their radii's sum.
///
/// Avoidance keeps agents a little apart, so touching takes some slack. A quarter settles a crowd
/// of 36 in some 2.5 s, a tenth in some 7 s.
const TOUCH: f32 = 1.25;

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
    /// The key of the flow field it follows, or 0 for none.
    flow: u64,
    /// Whether it arrived at the last tick, following the same field.
    settled: bool,
    /// Whether it arrives this tick on touching a settled agent following the same field.
    stops: bool,
    /// Its distance along its field to the destination, then whether that's within the heap its
    /// field's crowd makes ([`HEAP`]).
    along: f32,
    heaped: bool,
}

/// What agents' steps work in.
///
/// It's kept between ticks, so the steps allocate nothing once they have room. It holds:
///
/// - the agents by ID;
/// - a grid of the agents' places, and an agent's neighbors as (distance squared, ID, place among
///   the agents);
/// - avoidance's lines;
/// - the agents no path reached at the last tick, by ID, and those this tick, by ID.
#[derive(Default)]
pub(super) struct Crowd {
    movers: Vec<Mover>,
    grid: Grid,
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
        fields,
        children,
        alone,
        ..
    } = navigation;
    let mesh = mesh.as_deref();
    let flat = *flat;
    let Crowd {
        movers,
        grid,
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
                    code = codes::NAVIGATION_CHILD_AGENT.as_str(),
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
        let flow = match (agent.flow, agent.destination) {
            (true, Some(to)) => plan_key(*fingerprint, if flat { to_nav(to) } else { to }),
            _ => 0,
        };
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
            flow,
            settled: flow != 0 && agent.arrived && agent.planned == flow,
            stops: false,
            along: f32::INFINITY,
            heaped: false,
        });
    }
    if *fingerprint != 0 {
        *alone = false;
    } else if let Some(id) = waiting.filter(|_| !*alone) {
        warn!(
            code = codes::NAVIGATION_NO_VOLUME.as_str(),
            entity = %id,
            "Entity {id}'s NavAgent has a destination, but the world has no NavMeshVolume or \
             NavMeshVolume2D to bake a navmesh from: its agents stand"
        );
        *alone = true;
    }
    movers.sort_unstable_by_key(|mover| mover.id);

    fields.begin();
    for mover in movers.iter_mut() {
        let agent = world.get_mut::<NavAgent>(mover.entity);
        let agent = agent.expect("found with one this tick");
        let unreached = (unreached.as_slice(), &mut *still_unreached);
        if agent.flow {
            let destination = agent.destination;
            if flat {
                agent.destination = destination.map(to_nav);
            }
            (mover.preferred, mover.along) = follow(agent, mover, mesh, fields);
            agent.destination = destination;
        } else if flat {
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
    for mover in movers.iter_mut().filter(|mover| mover.flow != 0) {
        let crowd = fields.followers(mover.flow) as f32;
        mover.heaped = mover.along <= HEAP * mover.radius * crowd.sqrt();
    }
    fields.end();

    let apart = mesh.map_or(FLOOR_APART, |mesh| mesh.height);
    // The farthest any agent reaches for neighbors, and how wide the grid's cells are: a few
    // agents across, so a packed crowd's nearest are in the cells next to an agent's.
    let (mut fastest, mut widest) = (0.0, 0.0);
    for mover in movers.iter() {
        fastest = if mover.speed > fastest {
            mover.speed
        } else {
            fastest
        };
        widest = if mover.radius > widest {
            mover.radius
        } else {
            widest
        };
    }
    let farthest = 2.0 * (fastest * TIME_HORIZON + widest);
    let size = if widest * 4.0 > farthest / 8.0 {
        widest * 4.0
    } else {
        farthest / 8.0
    };
    grid.fill(movers.len(), |i| across(movers[i].position), size);
    // Room for the nearest and one more, which goes as it comes.
    near.clear();
    near.reserve(MAX_NEIGHBORS + 1);
    let by_distance = |a: &(f32, EntityId, u32), b: &(f32, EntityId, u32)| {
        a.0.total_cmp(&b.0).then(a.1.cmp(&b.1))
    };
    for i in 0..movers.len() {
        let me = movers[i];
        near.clear();
        let reach = (me.speed + fastest) * TIME_HORIZON + me.radius + widest;
        let mut ring = 0;
        loop {
            let any = grid.ring(i, ring, |j| {
                let other = &movers[j];
                // Compared this way, a height that isn't a number is on no floor.
                let same_floor = (other.position.y - me.position.y).abs() < apart;
                if j == i || !same_floor {
                    return;
                }
                let distance = across(other.position).distance_squared(across(me.position));
                let range = (me.speed + other.speed) * TIME_HORIZON + me.radius + other.radius;
                // Kept sorted, and the nearest alone: in a crowd, sorting every agent in reach
                // cost most of a tick. By distance then ID the order is total, so this keeps what
                // a full sort would.
                let found = (distance, other.id, j as u32);
                let nearer = |kept: &(f32, EntityId, u32)| by_distance(kept, &found).is_lt();
                if distance < range * range {
                    let full = near.len() == MAX_NEIGHBORS;
                    if !full || !nearer(&near[MAX_NEIGHBORS - 1]) {
                        near.insert(near.partition_point(nearer), found);
                        near.truncate(MAX_NEIGHBORS);
                    }
                }
            });
            // Every agent past this ring is at least this far, so out of reach, or farther than
            // the nearest found.
            let past = ring as f32 * grid.size;
            if !any || past.partial_cmp(&reach) != Some(Ordering::Less) {
                break;
            }
            if near.len() == MAX_NEIGHBORS && near[MAX_NEIGHBORS - 1].0 < past * past {
                break;
            }
            ring += 1;
        }
        // A flowing agent touching a settled one following its field settles too, near the
        // destination or blocked.
        let ahead = me.velocity.dot(me.preferred.normalize_or_zero());
        let blocked = ahead <= BLOCKED * me.speed;
        if (me.heaped || blocked) && me.preferred != Vec2::ZERO {
            let touches = near.iter().any(|&(distance, _, j)| {
                let other = &movers[j as usize];
                let touch = (me.radius + other.radius) * TOUCH;
                other.flow == me.flow && other.settled && distance <= touch * touch
            });
            if touches {
                movers[i].preferred = Vec2::ZERO;
                movers[i].stops = true;
            }
        }
        let me = movers[i];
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

/// The most polygons an agent keeps in its corridor, and the room it reserves when planned.
pub(super) const CORRIDOR: usize = 64;

/// Plans `agent`'s path from where `mover` is, updates its polygon corridor, and gives its
/// preferred velocity.
///
/// It plans if the agent's destination or the navmesh (`fingerprint`) changed, unless its existing
/// corners rehydrate statelessly onto a valid polygon corridor on the new navmesh. It also plans
/// while the agent has a destination but no path. On steady ticks with a corridor, it trims passed
/// polygons, handles 1-polygon lateral drift via portal adjacency, replans on 2+ polygons off or a
/// half-consumed truncated corridor, and re-funnels from the agent's current position.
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
    let mut just_planned = false;
    if planned != agent.planned || unplanned {
        let afresh = planned != agent.planned;
        let rehydrated = afresh
            && agent.planned != 0
            && !unplanned
            && (agent.corner as usize) < agent.corners.len()
            && match (agent.destination, mesh) {
                (Some(to), Some(new_mesh)) => {
                    rehydrate_corridor(agent, mover.position, to, new_mesh, planned)
                }
                _ => false,
            };
        if !rehydrated {
            agent.planned = planned;
            let id = mover.id;
            // The polygon it stands on, which a search would start from.
            let from = mesh
                .and_then(|mesh| mesh.snap(mover.position))
                .map(|(polygon, _)| polygon);
            let was = (unreached.binary_search_by_key(&id, |it| it.id).ok())
                .map(|at| unreached[at])
                .filter(|was| !afresh && was.planned == planned && Some(was.from) == from);
            let found = match was {
                // Left as the search would leave it.
                Some(_) => {
                    agent.corner = 0;
                    agent.corners.clear();
                    agent.corridor.clear();
                    Some(false)
                }
                None => plan(agent, mover.position, mesh, search),
            };
            just_planned = found == Some(true);
            if let (Some(false), Some(from)) = (found, from) {
                // Agents come by ID, so these stay in ID order.
                still_unreached.push(Unreached { id, planned, from });
            }
            if let (Some(false), true, Some(to)) = (found, afresh, agent.destination) {
                debug!(
                    code = codes::NAVIGATION_NO_PATH.as_str(),
                    entity = %id,
                    "Entity {id}'s NavAgent finds no path to {to}: it stands, searching again once \
                     the navmesh changes or it stands on another polygon"
                );
            }
        }
    }
    if !just_planned
        && !agent.corridor.is_empty()
        && let (Some(to), Some(mesh)) = (agent.destination, mesh)
    {
        update_corridor(agent, mover.position, to, mesh, search);
    }
    let dt = Tick::DT.as_secs_f32();
    let reach = if mover.radius > mover.speed * dt {
        mover.radius
    } else {
        mover.speed * dt
    };
    let pass_reach = if agent.corridor.is_empty() {
        reach
    } else {
        mover.speed * dt
    };
    let mut corner = pass(agent, mover, mesh, pass_reach);
    if corner + 1 == CORNERS && cut_short(agent, mesh) {
        plan(agent, mover.position, mesh, search);
        let pass_reach = if agent.corridor.is_empty() {
            reach
        } else {
            mover.speed * dt
        };
        corner = pass(agent, mover, mesh, pass_reach);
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

/// Reconstructs `agent.corridor` on `new_mesh` statelessly from `(from, agent.corners,
/// agent.corner, to)` without running A*.
///
/// Walks each segment along `[from, agent.corners[corner..]]` by deterministic grid DDA, verifying
/// that the snapped goal still matches the path's last corner, every cell is walkable within step
/// height, and consecutive polygons connect via portals. On success, copies the walked corridor
/// into `agent.corridor` in-place and sets `agent.planned = planned`.
fn rehydrate_corridor(
    agent: &mut NavAgent,
    from: Vec3,
    to: Vec3,
    new_mesh: &NavMesh,
    planned: u64,
) -> bool {
    let start_corner = agent.corner as usize;
    let Some(&last_corner) = agent.corners.last() else {
        return false;
    };
    if start_corner >= agent.corners.len() {
        return false;
    }
    let Some((goal_poly, goal_at)) = new_mesh.snap(to) else {
        return false;
    };
    let dx = goal_at.x - last_corner.x;
    let dz = goal_at.z - last_corner.z;
    let close_across = dx * dx + dz * dz <= 1e-6;
    let close_y = (goal_at.y - last_corner.y).abs() <= new_mesh.step_height;
    if !(close_across && close_y) {
        return false;
    }
    let Some((start_poly, start_at)) = new_mesh.snap(from) else {
        return false;
    };
    let mut state = CorridorWalk {
        cell: new_mesh.cell_in(start_poly, across(start_at)),
        poly: start_poly,
        floor: start_at.y,
    };
    let mut buf = [0u32; CORRIDOR];
    buf[0] = start_poly;
    let mut len = 1usize;
    let mut seg_from = start_at;
    for &seg_to in &agent.corners[start_corner..] {
        if !new_mesh.walk_corridor_segment(seg_from, seg_to, &mut state, &mut buf, &mut len) {
            return false;
        }
        seg_from = seg_to;
    }
    if state.poly != goal_poly {
        let goal_cell = new_mesh.cell_in(goal_poly, across(goal_at));
        if !new_mesh.step_corridor_to(goal_cell, &mut state, &mut buf, &mut len) {
            return false;
        }
    }
    if len == 0 || buf[len - 1] != goal_poly {
        return false;
    }
    agent.corridor.clear();
    agent
        .corridor
        .reserve(CORRIDOR.saturating_sub(agent.corridor.len()));
    agent.corridor.extend_from_slice(&buf[..len]);
    agent.planned = planned;
    true
}

/// Maintains `agent.corridor` from current position `from` toward `to` and pulls corners taut.
///
/// Trims passed polygons when inside the corridor, prepends/trims when one portal-adjacent
/// polygon off, replans when two or more polygons off or a truncated corridor drops to half
/// capacity, and re-funnels `agent.corners` from `from`.
fn update_corridor(
    agent: &mut NavAgent,
    from: Vec3,
    to: Vec3,
    mesh: &NavMesh,
    search: &mut Search,
) {
    let Some((cur_poly, cur_at)) = mesh.snap(from) else {
        return;
    };
    let Some((goal_poly, goal_at)) = mesh.snap(to) else {
        plan(agent, from, Some(mesh), search);
        return;
    };
    if let Some(pos) = agent.corridor.iter().rposition(|&p| p == cur_poly) {
        if pos > 0 {
            agent.corridor.drain(..pos);
        }
    } else if let Some(idx) = agent
        .corridor
        .iter()
        .rposition(|&p| mesh.portal_between(cur_poly, p).is_some())
    {
        if idx == 0 {
            if agent.corridor.len() >= CORRIDOR {
                agent.corridor.pop();
            }
            agent.corridor.insert(0, cur_poly);
        } else {
            agent.corridor[idx - 1] = cur_poly;
            if idx > 1 {
                agent.corridor.drain(..idx - 1);
            }
        }
    } else {
        plan(agent, from, Some(mesh), search);
        return;
    }
    let truncated = agent.corridor.last() != Some(&goal_poly);
    if truncated && agent.corridor.len() <= CORRIDOR / 2 {
        plan(agent, from, Some(mesh), search);
        return;
    }
    let funnel_to = if truncated {
        let end_poly = *agent.corridor.last().expect("corridor non-empty");
        if (end_poly as usize) >= mesh.polygons.len() {
            plan(agent, from, Some(mesh), search);
            return;
        }
        let mid = mesh.middle(end_poly);
        Vec3::new(mid.x, mesh.floor_in(end_poly, mid), mid.y)
    } else {
        goal_at
    };
    agent
        .corners
        .reserve(CORNERS.saturating_sub(agent.corners.len()));
    if !mesh.funnel_corridor(
        search,
        &agent.corridor,
        cur_at,
        funnel_to,
        &mut agent.corners,
        CORNERS,
    ) {
        plan(agent, from, Some(mesh), search);
        return;
    }
    agent.corner = 0;
}

/// Replans `agent`'s corners and corridor from `from` to its destination, at most [`CORNERS`]
/// corners and [`CORRIDOR`] polygons.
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
    agent.corridor.clear();
    agent.corridor.reserve(CORRIDOR);
    let (to, mesh) = (agent.destination?, mesh?);
    Some(mesh.find_path_corridor(
        search,
        (from, to),
        &mut agent.corners,
        CORNERS,
        &mut agent.corridor,
        CORRIDOR,
    ))
}

/// Heads flowing `agent` down its destination's flow field from where `mover` is, and gives its
/// preferred velocity, across, and its distance along the field to the destination.
///
/// It finds the field in `fields`, or makes it. The agent keeps no corners, and its plan is the
/// field's key. Its preferred velocity is:
///
/// - none without a destination, a mesh or a way to the destination;
/// - none within its stopping distance of the destination, on its floor: it has arrived;
/// - straight for the destination near it, slowing to reach it within a tick;
/// - down the field at its speed, or back to the navmesh off it.
///
/// On a 2D navmesh, the agent's destination is in the navmesh's space here.
fn follow(
    agent: &mut NavAgent,
    mover: &Mover,
    mesh: Option<&NavMesh>,
    fields: &mut Fields,
) -> (Vec2, f32) {
    agent.corner = 0;
    agent.corners.clear();
    agent.corridor.clear();
    agent.arrived = false;
    agent.planned = mover.flow;
    let (Some(destination), Some(mesh)) = (agent.destination, mesh) else {
        return (Vec2::ZERO, f32::INFINITY);
    };
    let field = fields.follow(mesh, mover.flow, destination);
    let along = field.along(mesh, mover.position);
    let Some(goal) = field.goal else {
        return (Vec2::ZERO, along);
    };
    let here = across(mover.position);
    let toward = |at: Vec2, slow: bool| {
        let way = at - here;
        let distance = way.length();
        // Compared this way, a way that isn't a number goes nowhere.
        if distance.partial_cmp(&0.0) != Some(Ordering::Greater) {
            return Vec2::ZERO;
        }
        let dt = Tick::DT.as_secs_f32();
        let speed = if slow && distance / dt < mover.speed {
            distance / dt
        } else {
            mover.speed
        };
        way * (speed / distance)
    };
    let distance = here.distance(across(goal));
    if distance <= agent.stopping_distance && mesh.stands(mover.position, goal.y) {
        agent.arrived = true;
        return (Vec2::ZERO, along);
    }
    let preferred = match field.way(mesh, mover.position) {
        Way::Straight => toward(across(goal), true),
        Way::Down(way) => way * mover.speed,
        Way::Onto(point) => toward(across(point), false),
        Way::None => Vec2::ZERO,
    };
    (preferred, along)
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
    let snapped = mesh.snap(to);
    agent.corners.len() == CORNERS && snapped.is_none_or(|(_, to)| to != last)
}

/// Gives the velocity `mover` chose, across, to its [`NavAgent::velocity`] and to what moves it.
/// An agent that stopped on touching a settled one has arrived.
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
    if agent.velocity != velocity || mover.stops {
        let agent = world.get_mut::<NavAgent>(entity).expect("found with one");
        agent.velocity = velocity;
        agent.arrived |= mover.stops;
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
/// navmesh. An agent that stopped on touching a settled one has arrived.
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
    if agent.velocity != chosen.extend(0.0) || mover.stops {
        let agent = world.get_mut::<NavAgent>(entity).expect("found with one");
        agent.velocity = chosen.extend(0.0);
        agent.arrived |= mover.stops;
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
/// its floor snaps to the nearest mesh point on that floor (sliding along the edge instead of
/// sticking or dropping to a lower floor). Already off-mesh, it snaps onto the nearest mesh point
/// unboundedly. Without a mesh, or on an empty mesh, it goes straight on at its height.
pub(super) fn walk(mesh: Option<&NavMesh>, at: Vec3, step: Vec2) -> Vec3 {
    let there = Vec3::new(at.x + step.x, at.y, at.z + step.y);
    let Some(mesh) = mesh else {
        return there;
    };
    if let Some(floor) = mesh.floor_under(at) {
        if let Some(next) = mesh.floor_near(across(there), floor) {
            return Vec3::new(there.x, at.y + (next - floor), there.z);
        }
        let wanted = Vec3::new(there.x, floor, there.z);
        return match mesh.nearest_on_floor(wanted, floor, step.length()) {
            Some((_, onto)) => Vec3::new(onto.x, at.y + (onto.y - floor), onto.z),
            None => at,
        };
    }
    match mesh.nearest_unbounded(there) {
        Some((_, onto)) => {
            let y = if mesh.stands(at, onto.y) {
                at.y
            } else {
                onto.y
            };
            Vec3::new(onto.x, y, onto.z)
        }
        None => there,
    }
}
