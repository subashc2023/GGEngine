//! Walkers: entities that walk a path grid's tiles to a goal, a tile at a time, along paths the
//! colony's searches find.

use gg_core::math::{DAffine3, DVec3};

use super::search::{RUNS_MOST, STEPS, at_goal, unrun};
use crate::ecs::{RowMut, Writable};
use crate::{Component, Entity, Reflect, Transform};

/// Steps of progress in a tile, along an edge: a walker's `speed` and `progress` count in them.
pub const TILE_STEPS: u32 = 256;

/// Steps of progress across a tile diagonally: 256 times the square root of 2, rounded.
const DIAGONAL_STEPS: u32 = 362;

/// Walks its entity over a [`PathGrid`](crate::PathGrid)'s tiles to `goal`, along a path the
/// colony finds ([`step_colony`](crate::step_colony)).
///
/// - **Goals.** Setting `goal`, or `touch`, asks for a path there. `None` stands it where it is.
///   With `touch`, it arrives on reaching a tile beside the goal along an edge, as a miner beside
///   the rock it mines.
/// - **Searches.** A walker waits from the tick it asked, `asked`, until its grid's budget reaches
///   it, in the order of that tick, then its entity's ID. A path is runs of steps one way, at most
///   64 of the path's first; at their end it asks again. With none found, it's `stuck` until its
///   goal changes.
/// - **Walking.** It moves `speed` steps a tick, 256 a tile along an edge and 362 diagonally, from
///   tile to tile. Its [`Transform`]'s X and Y follow, in its grid's space, between the tile it's
///   on and the next. Its Z stays.
/// - **A changing grid.** A walker whose path a tile change blocks asks again from where it is. One
///   on a tile that became blocked walks off along a path from the regions beside it. One standing
///   still there, as a builder on the wall it built, steps to the first walkable tile beside it
///   along an edge: east, south, west, then north.
/// - **State.** It's a component, so the hash, snapshots, rewinds, peers and scene files carry its
///   path. A tile of a grid is a column and row, as a [`TileWorld`](crate::TileWorld)'s.
#[derive(Debug, PartialEq, Reflect)]
pub struct Walker {
    /// The entity of its [`PathGrid`](crate::PathGrid): `None` is the world's of least ID.
    pub grid: Option<Entity>,
    /// Steps a tick it moves: 256 is a tile a tick along an edge.
    #[reflect(default = 16)]
    pub speed: u32,
    /// The tile it's on, a column and row.
    pub tile: [i64; 2],
    /// The tile it's going to, if any.
    pub goal: Option<[i64; 2]>,
    /// Whether it arrives beside `goal` along an edge, as well as on it.
    pub touch: bool,
    /// Whether it's at its goal, as the last tick left it.
    pub arrived: bool,
    /// Whether the last search for its goal found no way there.
    pub stuck: bool,
    /// The tick it asked for a path, while it waits for one.
    pub asked: Option<u64>,
    /// The goal its path or search is for.
    pub planned: Option<[i64; 2]>,
    /// The `touch` its path or search is for.
    pub planned_touch: bool,
    /// The step it's taking, toward the next tile, if any: 0 east, then clockwise in eighths of a
    /// turn to 7 north-east, rows going down.
    pub moving: Option<u8>,
    /// Steps along the step it's taking.
    pub progress: u32,
    /// The rest of its path: runs of steps one way, each its count times 8 plus its direction, the
    /// last run first.
    pub path: Vec<u32>,
    /// The least column and row and the most column and row its path reaches, as planned: a tile
    /// change outside them leaves its path be.
    pub reach: [i64; 4],
}

impl Clone for Walker {
    fn clone(&self) -> Self {
        Self {
            path: self.path.clone(),
            ..*self
        }
    }

    /// Copies into its own path's memory, so a snapshot into a kept world doesn't allocate.
    fn clone_from(&mut self, source: &Self) {
        // Every field by name, so a field added can't be missed.
        let Self {
            grid,
            speed,
            tile,
            goal,
            touch,
            arrived,
            stuck,
            asked,
            planned,
            planned_touch,
            moving,
            progress,
            path,
            reach,
        } = source;
        self.grid = *grid;
        self.speed = *speed;
        self.tile = *tile;
        self.goal = *goal;
        self.touch = *touch;
        self.arrived = *arrived;
        self.stuck = *stuck;
        self.asked = *asked;
        self.planned = *planned;
        self.planned_touch = *planned_touch;
        self.moving = *moving;
        self.progress = *progress;
        self.path.clone_from(path);
        self.reach = *reach;
    }
}

impl Default for Walker {
    fn default() -> Self {
        Self {
            grid: None,
            speed: 16,
            tile: [0, 0],
            goal: None,
            touch: false,
            arrived: false,
            stuck: false,
            asked: None,
            planned: None,
            planned_touch: false,
            moving: None,
            progress: 0,
            path: Vec::new(),
            reach: [0; 4],
        }
    }
}

impl Component for Walker {
    fn cleared() -> &'static [&'static str] {
        &["grid"]
    }

    fn heap_bytes(&self) -> usize {
        self.path.capacity() * 4
    }
}

impl Writable for Walker {}

/// A step's cost in progress.
fn step_cost(dir: u8) -> u32 {
    match dir % 2 {
        0 => TILE_STEPS,
        _ => DIAGONAL_STEPS,
    }
}

/// `tile` moved `steps` tiles toward `dir`, clamped to `i64`'s ends.
fn step_by(tile: [i64; 2], dir: u8, steps: u32) -> [i64; 2] {
    let [dx, dy] = STEPS[usize::from(dir)];
    let n = i64::from(steps);
    [
        tile[0].saturating_add(dx * n),
        tile[1].saturating_add(dy * n),
    ]
}

impl Walker {
    /// A walker on `tile` of `grid`'s grid, at the default speed.
    pub fn on(grid: Option<Entity>, tile: [i64; 2]) -> Self {
        Self {
            grid,
            tile,
            ..Self::default()
        }
    }

    /// Its `moving` direction, if it's one of the eight.
    pub(crate) fn valid_moving(&self) -> Option<u8> {
        self.moving.filter(|&dir| usize::from(dir) < STEPS.len())
    }

    /// The tile it's stepping onto, else the one it's on: where its path starts from.
    pub fn next_tile(&self) -> [i64; 2] {
        self.from()
    }

    pub(crate) fn from(&self) -> [i64; 2] {
        match self.valid_moving() {
            Some(dir) => step_by(self.tile, dir, 1),
            None => self.tile,
        }
    }

    /// Takes on `runs`, a path found from [`from`](Self::from), or none.
    pub(crate) fn take_path(&mut self, runs: Option<&[u32]>) {
        self.asked = None;
        self.path.clear();
        let Some(runs) = runs else {
            self.stuck = true;
            return;
        };
        self.stuck = false;
        self.path.extend_from_slice(runs);
        let from = self.from();
        let mut reach = [from[0], from[1], from[0], from[1]];
        let mut at = from;
        for &run in self.path.iter().rev() {
            let (dir, count) = unrun(run);
            at = step_by(at, dir, count);
            reach = [
                reach[0].min(at[0]),
                reach[1].min(at[1]),
                reach[2].max(at[0]),
                reach[3].max(at[1]),
            ];
        }
        self.reach = reach;
    }

    /// Its path's legs, from the step it's taking on: each the tile it starts from, its direction
    /// and its count of steps.
    pub(crate) fn legs(&self) -> impl Iterator<Item = ([i64; 2], u8, u32)> + '_ {
        let moving = self.valid_moving().map(|dir| (self.tile, dir, 1));
        let mut at = self.from();
        let rest = self.path.iter().rev().map(move |&run| {
            let (dir, count) = unrun(run);
            let from = at;
            at = step_by(at, dir, count);
            (from, dir, count)
        });
        moving.into_iter().chain(rest)
    }

    /// Each step of its path, from the step it's taking on: the tile it starts from, and its
    /// direction.
    #[cfg(test)]
    pub(crate) fn steps(&self) -> impl Iterator<Item = ([i64; 2], u8)> + '_ {
        self.legs()
            .flat_map(|(from, dir, count)| (0..count).map(move |n| (step_by(from, dir, n), dir)))
    }

    /// Drops its path and asks again at tick `now`, from where its step ends. A step whose tile
    /// became blocked is taken back.
    pub(crate) fn ask_again(&mut self, now: u64, step_blocked: bool) {
        self.path.clear();
        if step_blocked {
            (self.moving, self.progress) = (None, 0);
        }
        self.arrived = false;
        self.asked = self.asked.or(self.goal.map(|_| now));
    }

    /// One tick's walk at tick `now`: a new goal asks for a path, and the walker steps along its
    /// path `speed` steps. At its path's end it has arrived, or asks again from there.
    pub(crate) fn walk(&mut self, now: u64) {
        // Room for any path, on its first tick, so later paths don't grow it.
        if self.path.capacity() < RUNS_MOST {
            self.path.reserve_exact(RUNS_MOST);
        }
        if self.goal != self.planned || self.touch != self.planned_touch {
            (self.planned, self.planned_touch) = (self.goal, self.touch);
            self.path.clear();
            (self.stuck, self.arrived) = (false, false);
            self.asked = self.goal.map(|_| now);
        }
        if self.valid_moving().is_none() {
            (self.moving, self.progress) = (None, 0);
        }
        let mut left = self.speed;
        loop {
            if let Some(dir) = self.moving {
                let cost = step_cost(dir);
                let needed = cost.saturating_sub(self.progress);
                if left < needed {
                    self.progress += left;
                    break;
                }
                left -= needed;
                self.tile = self.from();
                (self.moving, self.progress) = (None, 0);
            }
            let Some(last) = self.path.last_mut() else {
                break;
            };
            let (dir, count) = unrun(*last);
            if count == 0 {
                self.path.pop();
                continue;
            }
            let cost = step_cost(dir);
            let steps = (left / cost).min(count);
            if steps > 0 {
                left -= steps * cost;
                self.tile = step_by(self.tile, dir, steps);
            }
            if steps == count {
                self.path.pop();
                continue;
            }
            match count - steps {
                1 => _ = self.path.pop(),
                _ => *last -= (steps + 1) << 3,
            }
            self.moving = Some(dir);
            self.progress = left;
            break;
        }
        let Some(goal) = self.goal else {
            self.arrived = false;
            return;
        };
        if self.moving.is_none() && self.path.is_empty() {
            self.arrived = at_goal(self.tile, goal, self.touch);
            if !self.arrived && self.asked.is_none() && !self.stuck {
                self.asked = Some(now);
            }
        }
    }

    /// Where it stands in its grid's space: its tile's middle, moved along the step it's taking.
    pub(crate) fn place(&self) -> [f64; 2] {
        let middle = [self.tile[0] as f64 + 0.5, self.tile[1] as f64 + 0.5];
        let Some(dir) = self.valid_moving() else {
            return middle;
        };
        let [dx, dy] = STEPS[usize::from(dir)];
        let cost = step_cost(dir);
        let along = f64::from(self.progress.min(cost)) / f64::from(cost);
        [middle[0] + dx as f64 * along, middle[1] + dy as f64 * along]
    }

    /// Puts `transform`'s X and Y where it stands, under a grid placed by `placed`, if they differ.
    ///
    /// A walker that stands writes nothing, so its row isn't marked changed.
    pub(crate) fn place_in(&self, placed: &DAffine3, transform: &mut RowMut<'_, Transform>) {
        let [x, row] = self.place();
        let at = placed.transform_point3(DVec3::new(x, -row, 0.0));
        let to = DVec3::new(at.x, at.y, transform.translation.z);
        if transform.translation != to {
            transform.translation = to;
        }
    }
}
