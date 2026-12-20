//! Avoidance: chooses an agent's velocity among those that keep it clear of each neighbor for a
//! while.
//!
//! It uses optimal reciprocal collision avoidance (van den Berg, Guy, Lin and Manocha,
//! "Reciprocal n-Body Collision Avoidance", 2011). Each neighbor's velocity obstacle bounds a
//! half-plane of velocities. The agent takes half of what each pair must change. A small linear
//! program finds the velocity nearest the preferred one inside all the half-planes. If no velocity
//! is inside them all, it finds the one least deep in them.
//!
//! Ported from RVO2's `Agent.cpp` (`computeNewVelocity`, `linearProgram1` to `3`). It handles only
//! agents, because the navmesh and physics keep them from walls. It uses plain `f32` arithmetic and
//! square roots, which give the same bits on every platform.

use gg_core::math::Vec2;

use crate::Tick;

/// How far ahead, in seconds, an agent keeps clear of its neighbors.
///
/// Farther sees neighbors sooner and turns earlier and more widely.
pub(super) const TIME_HORIZON: f32 = 1.5;

/// The most neighbors an agent steers round, the nearest, like RVO2's `maxNeighbors`.
///
/// It bounds a tick's work per agent in a crowd. Avoidance's lines fit the room they first get.
pub(super) const MAX_NEIGHBORS: usize = 10;

/// How near parallel two lines count as parallel, RVO2's `RVO_EPSILON`.
const EPSILON: f32 = 0.000_01;

/// How far an agent facing a head-on neighbor nudges its preferred velocity to its right, as a
/// share of it.
///
/// The share is about a degree. Two agents heading straight at each other then part instead of
/// stopping face to face, because ORCA's half-planes are perfectly symmetric. RVO2's examples
/// perturb at random, but peers wouldn't agree on that. One nudge for all keeps agents to the right
/// of each other, and only fires on dead-ahead opposing constraints so parallel or passing agents
/// never drift.
const NUDGE: f32 = 0.02;

/// Squared sine of the 15° half-angle cone (`sin(15°)^2 ≈ 0.067`) within which an opposing
/// neighbor and its perpendicular ORCA line count as head-on symmetry.
const HEAD_ON_SIN_SQ: f32 = 0.067;

/// An agent as avoidance sees it, across.
///
/// For a neighbor, `side` is 1 or -1, by entity ID order. It says which way along X the other
/// agent leaves this neighbor if they're in one place. So two agents in one place part, each its
/// own way.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Disc {
    pub(super) position: Vec2,
    pub(super) velocity: Vec2,
    pub(super) radius: f32,
    pub(super) side: f32,
}

/// A directed line of the velocities' plane: the velocities on its left keep clear.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Line {
    point: Vec2,
    direction: Vec2,
}

/// What avoidance works in: each neighbor's line, and the lines the third program projects.
///
/// It's kept between agents and ticks, so avoidance allocates nothing once it has room.
#[derive(Default)]
pub(super) struct Lines {
    lines: Vec<Line>,
    projected: Vec<Line>,
}

/// `a` crossed with `b`, RVO2's `det`.
fn det(a: Vec2, b: Vec2) -> f32 {
    a.x * b.y - a.y * b.x
}

impl Lines {
    /// The velocity `agent` takes (RVO2's `computeNewVelocity`).
    ///
    /// It's at most `max_speed`, and nearest `preferred`, nudged to its right among neighbors. It's
    /// among the velocities keeping the agent clear of each of `neighbors` for [`TIME_HORIZON`],
    /// each agent taking half of what that needs. If no velocity does, it's the one least deep in
    /// them. A velocity that isn't a number becomes none.
    pub(super) fn velocity(
        &mut self,
        agent: Disc,
        neighbors: impl Iterator<Item = Disc>,
        preferred: Vec2,
        max_speed: f32,
    ) -> Vec2 {
        let inverse_horizon = 1.0 / TIME_HORIZON;
        let inverse_step = 1.0 / Tick::DT.as_secs_f32();
        self.lines.clear();
        self.lines.reserve(MAX_NEIGHBORS);
        self.projected
            .reserve(MAX_NEIGHBORS.saturating_sub(self.projected.len()));
        let pref_sq = preferred.length_squared();
        let mut head_on = false;
        for other in neighbors {
            let relative_position = other.position - agent.position;
            let relative_velocity = agent.velocity - other.velocity;
            let distance_squared = relative_position.length_squared();
            let combined_radius = agent.radius + other.radius;
            let combined_squared = combined_radius * combined_radius;
            let (direction, u);
            if distance_squared > combined_squared {
                // No collision: the velocity obstacle's cut-off circle or one of its legs.
                let w = relative_velocity - relative_position * inverse_horizon;
                let w_squared = w.length_squared();
                let dot = w.dot(relative_position);
                if dot < 0.0 && dot * dot > combined_squared * w_squared {
                    // Projected on the cut-off circle.
                    let w_length = w_squared.sqrt();
                    let unit = w / w_length;
                    direction = Vec2::new(unit.y, -unit.x);
                    u = unit * (combined_radius * inverse_horizon - w_length);
                } else {
                    // Projected on a leg.
                    let leg = (distance_squared - combined_squared).sqrt();
                    let p = relative_position;
                    direction = if det(p, w) > 0.0 {
                        Vec2::new(
                            p.x * leg - p.y * combined_radius,
                            p.x * combined_radius + p.y * leg,
                        ) / distance_squared
                    } else {
                        -Vec2::new(
                            p.x * leg + p.y * combined_radius,
                            -p.x * combined_radius + p.y * leg,
                        ) / distance_squared
                    };
                    u = direction * relative_velocity.dot(direction) - relative_velocity;
                }
            } else {
                // Collision: projected on the cut-off circle of a tick, so they part within a tick.
                // Where nothing tells which way, as for agents in one place at rest, ID order does.
                let w = relative_velocity - relative_position * inverse_step;
                let w_length = w.length();
                let unit = if w_length > 0.0 {
                    w / w_length
                } else {
                    Vec2::new(other.side, 0.0)
                };
                direction = Vec2::new(unit.y, -unit.x);
                u = unit * (combined_radius * inverse_step - w_length);
            }
            let line = Line {
                point: agent.velocity + u * 0.5,
                direction,
            };
            if !head_on && det(line.direction, line.point - preferred) > 0.0 {
                let ahead = relative_position.dot(preferred);
                if ahead > 0.0 {
                    let cross = det(relative_position, preferred);
                    let along = line.direction.dot(preferred);
                    if cross * cross <= HEAD_ON_SIN_SQ * distance_squared * pref_sq
                        && other.velocity.dot(preferred) <= 0.0
                        && along * along <= HEAD_ON_SIN_SQ * pref_sq
                    {
                        head_on = true;
                    }
                }
            }
            self.lines.push(line);
        }
        // The agent's right, across, is its way crossed with up.
        let optimum = if head_on {
            preferred + Vec2::new(-preferred.y, preferred.x) * NUDGE
        } else {
            preferred
        };
        let mut result = Vec2::ZERO;
        let failed = program2(&self.lines, max_speed, optimum, false, &mut result);
        if failed < self.lines.len() {
            program3(
                &self.lines,
                &mut self.projected,
                failed,
                max_speed,
                &mut result,
            );
        }
        if result.is_finite() {
            result
        } else {
            Vec2::ZERO
        }
    }
}

/// RVO2's `linearProgram1`: puts the point on `lines[line]` nearest `optimum` into `result`.
///
/// The point is bounded by the lines before it and the circle of `radius`. If `direction`, it's the
/// point farthest along `optimum`. Returns whether there is one.
fn program1(
    lines: &[Line],
    line: usize,
    radius: f32,
    optimum: Vec2,
    direction: bool,
    result: &mut Vec2,
) -> bool {
    let this = lines[line];
    let dot = this.point.dot(this.direction);
    let discriminant = dot * dot + radius * radius - this.point.length_squared();
    if discriminant < 0.0 {
        // The circle leaves out all of the line.
        return false;
    }
    let root = discriminant.sqrt();
    let (mut t_left, mut t_right) = (-dot - root, -dot + root);
    for other in &lines[..line] {
        let denominator = det(this.direction, other.direction);
        let numerator = det(other.direction, this.point - other.point);
        if denominator.abs() <= EPSILON {
            // Near parallel.
            if numerator < 0.0 {
                return false;
            }
            continue;
        }
        let t = numerator / denominator;
        // Compared, not `min`ed and `max`ed, because std leaves their zeros' signs to the platform.
        if denominator >= 0.0 {
            if t < t_right {
                t_right = t;
            }
        } else if t > t_left {
            t_left = t;
        }
        if t_left > t_right {
            return false;
        }
    }
    let at = |t: f32| this.point + this.direction * t;
    *result = if direction {
        if optimum.dot(this.direction) > 0.0 {
            at(t_right)
        } else {
            at(t_left)
        }
    } else {
        let t = this.direction.dot(optimum - this.point);
        if t < t_left {
            at(t_left)
        } else if t > t_right {
            at(t_right)
        } else {
            at(t)
        }
    };
    true
}

/// RVO2's `linearProgram2`: puts the point nearest `optimum` into `result`.
///
/// The point is within the circle of `radius`, on the good side of `lines`. If `direction`, it's
/// the point farthest along `optimum`. Returns how many lines it satisfied before one it couldn't,
/// or all of them if it satisfied every one.
fn program2(
    lines: &[Line],
    radius: f32,
    optimum: Vec2,
    direction: bool,
    result: &mut Vec2,
) -> usize {
    *result = if direction {
        optimum * radius
    } else if optimum.length_squared() > radius * radius {
        optimum.normalize() * radius
    } else {
        optimum
    };
    for (i, line) in lines.iter().enumerate() {
        if det(line.direction, line.point - *result) > 0.0 {
            // Not on the side that keeps clear, so take the best point on the line instead.
            let before = *result;
            if !program1(lines, i, radius, optimum, direction, result) {
                *result = before;
                return i;
            }
        }
    }
    lines.len()
}

/// RVO2's `linearProgram3`, for when the 2D program found no velocity on every line's side.
///
/// From line `failed` on, it puts the velocity least deep past any line into `result`, within the
/// circle of `radius`. It projects the lines before each line into `projected`.
fn program3(
    lines: &[Line],
    projected: &mut Vec<Line>,
    failed: usize,
    radius: f32,
    result: &mut Vec2,
) {
    let mut distance = 0.0;
    for i in failed..lines.len() {
        let line = lines[i];
        if det(line.direction, line.point - *result) <= distance {
            continue;
        }
        projected.clear();
        for other in &lines[..i] {
            let determinant = det(line.direction, other.direction);
            let point = if determinant.abs() <= EPSILON {
                if line.direction.dot(other.direction) > 0.0 {
                    // Parallel, the same way.
                    continue;
                }
                // Parallel, opposite ways.
                (line.point + other.point) * 0.5
            } else {
                let along = det(other.direction, line.point - other.point) / determinant;
                line.point + line.direction * along
            };
            projected.push(Line {
                point,
                direction: (other.direction - line.direction).normalize(),
            });
        }
        let before = *result;
        let toward = Vec2::new(-line.direction.y, line.direction.x);
        if program2(projected, radius, toward, true, result) < projected.len() {
            // Only rounding fails it, because what came before keeps the result within its bounds.
            *result = before;
        }
        distance = det(line.direction, line.point - *result);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two agents heading straight at each other each step aside by half, stay clear while they
    /// pass, and both get by. An agent without neighbors keeps its preference.
    #[test]
    fn two_agents_head_on_pass_each_other_clear() {
        let dt = Tick::DT.as_secs_f32();
        let mut lines = Lines::default();
        let (speed, radius) = (2.0, 0.5);
        let mut agents = [
            (Vec2::new(-4.0, 0.0), Vec2::ZERO, Vec2::X * speed, 1.0),
            (Vec2::new(4.0, 0.0), Vec2::ZERO, Vec2::NEG_X * speed, -1.0),
        ];
        let disc = |(position, velocity, _, side): (Vec2, Vec2, Vec2, f32)| Disc {
            position,
            velocity,
            radius,
            side,
        };
        let alone = lines.velocity(disc(agents[0]), std::iter::empty(), agents[0].2, speed);
        assert_eq!(alone, agents[0].2);
        let mut nearest = f32::INFINITY;
        for _ in 0..512 {
            let chosen: Vec<Vec2> = (0..2)
                .map(|i| {
                    let other = disc(agents[1 - i]);
                    let preferred = agents[i].2;
                    lines.velocity(disc(agents[i]), std::iter::once(other), preferred, speed)
                })
                .collect();
            for (agent, velocity) in agents.iter_mut().zip(chosen) {
                agent.1 = velocity;
                agent.0 += velocity * dt;
                assert!(velocity.length() <= speed + 1e-4, "{velocity}");
            }
            nearest = nearest.min(agents[0].0.distance(agents[1].0));
        }
        assert!(nearest >= 2.0 * radius * 0.98, "came within {nearest}");
        assert!(agents[0].0.x > 4.0 && agents[1].0.x < -4.0, "{agents:?}");
    }

    /// Parallel walkers, single-file followers, and offset opposing passers keep their exact
    /// preferred velocity with zero lateral drift from the head-on nudge.
    #[test]
    fn parallel_and_passing_agents_have_zero_nudge_drift() {
        let mut lines = Lines::default();
        let (speed, radius) = (2.0, 0.5);
        let preferred = Vec2::new(speed, 0.0);

        // Side-by-side parallel agents walking the same way.
        let me = Disc {
            position: Vec2::new(0.0, 0.0),
            velocity: preferred,
            radius,
            side: 1.0,
        };
        let beside = Disc {
            position: Vec2::new(0.0, 1.5),
            velocity: preferred,
            radius,
            side: -1.0,
        };
        let chosen = lines.velocity(me, std::iter::once(beside), preferred, speed);
        assert_eq!(chosen, preferred, "parallel side-by-side drifts");

        // Single-file agents walking the same way (one directly ahead).
        let ahead_same = Disc {
            position: Vec2::new(1.5, 0.0),
            velocity: preferred,
            radius,
            side: -1.0,
        };
        let chosen = lines.velocity(me, std::iter::once(ahead_same), preferred, speed);
        assert_eq!(chosen, preferred, "same-direction leader drifts");

        // Opposing agents on clear offset lanes (y offset > 2 * radius).
        let dt = Tick::DT.as_secs_f32();
        let mut a = (Vec2::new(-4.0, 0.0), preferred);
        let mut b = (Vec2::new(4.0, 1.5), -preferred);
        for _ in 0..256 {
            let da = Disc {
                position: a.0,
                velocity: a.1,
                radius,
                side: 1.0,
            };
            let db = Disc {
                position: b.0,
                velocity: b.1,
                radius,
                side: -1.0,
            };
            let va = lines.velocity(da, std::iter::once(db), preferred, speed);
            let vb = lines.velocity(db, std::iter::once(da), -preferred, speed);
            assert_eq!(va, preferred, "passing agent A drifted at {:?}", a.0);
            assert_eq!(vb, -preferred, "passing agent B drifted at {:?}", b.0);
            a.1 = va;
            b.1 = vb;
            a.0 += va * dt;
            b.0 += vb * dt;
        }
        assert_eq!(a.0.y, 0.0);
        assert_eq!(b.0.y, 1.5);
    }
}
