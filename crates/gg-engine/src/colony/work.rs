//! Jobs and workers: a board of jobs posted at tiles, and workers that claim the best they can do,
//! walk there and work them.

use std::collections::HashMap;

use super::search::octile;
use crate::ecs::Writable;
use crate::tile_gen::mix;
use crate::tile_world::{ChunkKey, SIDE, chunk_of};
use crate::{Component, Entity, EntityId, Reflect, World};

/// Ticks a worker leaves a job its walker found no way to, before it may pick it again.
pub(crate) const SKIP_TICKS: u64 = 256;

/// Ticks an idle worker that found no job sleeps, at most, before it looks again.
pub(crate) const IDLE_TICKS: u64 = 64;

/// A job posted on a [`PathGrid`](crate::PathGrid): work of kind `kind` at tile `at`, which a
/// [`Worker`] claims, walks to and works for `work` ticks.
///
/// - **Picking.** An idle worker picks, of the jobs it can do and no one holds, the one of highest
///   `priority`, then of least octile distance from its tile, then of least entity ID. A worker
///   with a low [`Need`](crate::Need) first picks among the jobs of the need's kind.
/// - **Claims.** `claimant` is the worker holding it, which names it in its own `job`. Only one
///   worker holds a job: claims are made one worker at a time, in a fixed order, even when ticks
///   run on many threads. A claim is let go when the job is done, when it's despawned or `done`
///   is set, when the worker is despawned or drops it, and when the worker's walker finds no way
///   there. A `claimant` that is despawned, or doesn't name the job back, holds nothing.
/// - **Done.** A job worked for `work` ticks is done: `times` counts it, the worker's needs of its
///   kind fill, and `done` is set, unless it `repeat`s, as a bed or a table does. A game reacts to
///   `done` and despawns the job, or sets it back.
/// - **Touch.** With `touch`, the worker works it from a tile beside `at` along an edge, as a miner
///   beside the rock.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Job {
    /// The entity of its [`PathGrid`](crate::PathGrid): `None` is the world's of least ID.
    pub grid: Option<Entity>,
    /// What kind of work it is, from 0 to 63: a [`Worker`]'s `kinds` has a bit for each it does.
    pub kind: u32,
    /// Higher goes first.
    pub priority: i32,
    /// The tile it's at, a column and row.
    pub at: [i64; 2],
    /// Whether it's worked from beside `at`, as well as on it.
    pub touch: bool,
    /// Ticks of work it takes.
    #[reflect(default = 64)]
    pub work: u32,
    /// Whether it stays open once done, as a bed's or a table's.
    pub repeat: bool,
    /// Whether it's done. A done job is left alone.
    pub done: bool,
    /// How many times it was done.
    pub times: u32,
    /// The worker holding it, if any.
    pub claimant: Option<Entity>,
}

impl Default for Job {
    fn default() -> Self {
        Self {
            grid: None,
            kind: 0,
            priority: 0,
            at: [0, 0],
            touch: false,
            work: 64,
            repeat: false,
            done: false,
            times: 0,
            claimant: None,
        }
    }
}

impl Component for Job {
    fn cleared() -> &'static [&'static str] {
        &["grid", "claimant"]
    }
}

impl Writable for Job {}

/// Works [`Job`]s of its `kinds`, walking to them with the [`Walker`](crate::Walker) on its
/// entity.
///
/// - **Idle.** A worker with no job picks one, at most its grid's `picks` a tick, those idle
///   longest first, then by entity ID. One that finds none sleeps
///   ([`Asleep`](crate::Asleep)) until its first need falls low, or 64 ticks, so idle workers cost
///   ticks nothing.
/// - **Working.** It sets its walker's goal to its job, and once there, works it a tick at a time.
///   Its work is its own: a job dropped and picked again starts over.
/// - **Needs.** With [`Needs`](crate::Needs) on its entity, a low need has it pick among the jobs
///   that fill it first, whatever its `kinds`.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct Worker {
    /// The kinds of job it does, a bit each: bit `k` for kind `k`.
    pub kinds: u64,
    /// The job it holds, if any.
    pub job: Option<Entity>,
    /// Ticks it has worked its job.
    pub worked: u32,
    /// The tick it last let a job go, or was made: of idle workers, the longest idle pick first.
    pub idle_since: u64,
    /// A job its walker found no way to, which it leaves until tick `skip_until`.
    pub skip: Option<Entity>,
    /// The tick it may pick `skip` again from.
    pub skip_until: u64,
    /// How many jobs it has done.
    pub done: u32,
}

impl Component for Worker {
    fn cleared() -> &'static [&'static str] {
        &["job", "skip"]
    }
}

impl Writable for Worker {}

impl Worker {
    /// A worker of `kinds`, a bit each.
    pub fn of(kinds: u64) -> Self {
        Self {
            kinds,
            ..Self::default()
        }
    }

    /// Lets its job go at tick `now`.
    pub(crate) fn let_go(&mut self, now: u64) {
        (self.job, self.worked, self.idle_since) = (None, 0, now);
    }
}

/// A job as the board scanned it at the tick's start.
#[derive(Clone, Copy)]
pub(crate) struct Info {
    pub(crate) entity: Entity,
    /// Its grid's entity, resolved.
    pub(crate) grid: Entity,
    pub(crate) kind: u32,
    pub(crate) at: [i64; 2],
    pub(crate) touch: bool,
    pub(crate) work: u32,
    pub(crate) done: bool,
    pub(crate) claimant: Option<Entity>,
}

/// A job in the board's index.
#[derive(Clone, Copy)]
struct Entry {
    entity: Entity,
    id: EntityId,
    kind: u32,
    at: [i64; 2],
}

/// Where a job sorts in the board's index: by grid, highest priority first, then chunk row and
/// column, then ID.
type Order = (Entity, i32, i32, i32, EntityId);

/// The jobs of one grid and priority, as a run of the index's entries.
struct Level {
    grid: Entity,
    priority: i32,
    /// The kinds among them, a bit each.
    kinds: u64,
    /// The least and most chunk keys among them, each way.
    least: ChunkKey,
    most: ChunkKey,
}

/// The world's jobs, scanned as each tick starts, and indexed by grid, priority and chunk for
/// workers to pick from.
///
/// It's made again from the jobs, so a copy starts empty and indexes afresh. The index is made
/// again only when a job joins, leaves, moves, or changes its grid, kind or priority.
#[derive(Default)]
pub(crate) struct Board {
    /// Each job's place in `infos`, by its entity's slot, or `u32::MAX`.
    slots: Vec<u32>,
    pub(crate) infos: Vec<Info>,
    /// The wrapping sum of a digest of each job's entity, grid, kind, priority and tile.
    digest: u64,
    indexed: bool,
    entries: Vec<Entry>,
    /// Each grid, priority and chunk's run of entries. Looked up, never iterated.
    cells: HashMap<(Entity, i32, ChunkKey), (u32, u32)>,
    levels: Vec<Level>,
    /// Scratch for sorting.
    sorting: Vec<(Order, u32)>,
    pub(crate) rebuilt: u64,
}

impl Board {
    /// The job of `entity`, as scanned.
    pub(crate) fn info(&self, entity: Entity) -> Option<&Info> {
        let at = *self.slots.get(entity.slot())?;
        let info = self.infos.get(at as usize)?;
        (info.entity == entity).then_some(info)
    }

    /// Scans `world`'s jobs, a job without a grid on `default`'s, and indexes them again if they
    /// changed.
    pub(crate) fn scan(&mut self, world: &World, default: Entity) {
        for info in &self.infos {
            self.slots[info.entity.slot()] = u32::MAX;
        }
        self.infos.clear();
        if self.slots.len() < world.slots() {
            self.slots.resize(world.slots(), u32::MAX);
        }
        let mut digest = 0u64;
        for (entity, job) in world.query::<(Entity, &Job)>() {
            let grid = job.grid.unwrap_or(default);
            self.slots[entity.slot()] = self.infos.len() as u32;
            self.infos.push(Info {
                entity,
                grid,
                kind: job.kind,
                at: job.at,
                touch: job.touch,
                work: job.work,
                done: job.done,
                claimant: job.claimant,
            });
            let words = [
                entity.to_bits(),
                grid.to_bits(),
                u64::from(job.kind) << 32 | u64::from(job.priority as u32),
                job.at[0] as u64,
                job.at[1] as u64,
            ];
            let one = words.iter().fold(0x9e37, |state, &word| mix(state ^ word));
            digest = digest.wrapping_add(one);
        }
        if self.indexed && digest == self.digest {
            return;
        }
        self.digest = digest;
        self.indexed = true;
        self.index(world);
    }

    /// Makes the index again from the jobs scanned.
    fn index(&mut self, world: &World) {
        self.rebuilt += 1;
        self.sorting.clear();
        self.entries.clear();
        self.cells.clear();
        self.levels.clear();
        for (at, info) in (0..).zip(&self.infos) {
            let job = world.get::<Job>(info.entity).expect("scanned");
            let Some((chunk, _)) = chunk_of(info.at) else {
                continue;
            };
            let id = world.id(info.entity).expect("scanned");
            let key = (info.grid, -job.priority, chunk[1], chunk[0], id);
            self.sorting.push((key, at));
        }
        self.sorting.sort_unstable_by_key(|&(key, _)| key);
        for &((grid, priority, y, x, id), at) in &self.sorting {
            let info = &self.infos[at as usize];
            let priority = -priority;
            let index = self.entries.len() as u32;
            self.entries.push(Entry {
                entity: info.entity,
                id,
                kind: info.kind,
                at: info.at,
            });
            let chunk = [x, y];
            let cell = self
                .cells
                .entry((grid, priority, chunk))
                .or_insert((index, index));
            cell.1 = index + 1;
            let bit = 1u64.checked_shl(info.kind).unwrap_or(0);
            match self.levels.last_mut() {
                Some(level) if level.grid == grid && level.priority == priority => {
                    level.kinds |= bit;
                    level.least = [level.least[0].min(x), level.least[1].min(y)];
                    level.most = [level.most[0].max(x), level.most[1].max(y)];
                }
                _ => self.levels.push(Level {
                    grid,
                    priority,
                    kinds: bit,
                    least: chunk,
                    most: chunk,
                }),
            }
        }
    }

    /// The best job for a worker on `tile` of `grid`'s grid among kinds `kinds`, a bit each,
    /// leaving out `skip`: of highest priority, then nearest, then of least ID, among those
    /// `open` says no one holds.
    ///
    /// Each priority's jobs are searched by rings of chunks round the worker's, out until no
    /// farther chunk could hold a nearer job.
    pub(crate) fn best(
        &self,
        grid: Entity,
        tile: [i64; 2],
        kinds: u64,
        skip: Option<Entity>,
        open: impl Fn(Entity) -> bool,
    ) -> Option<Entity> {
        let (home, _) = chunk_of(tile)?;
        let [hx, hy] = home.map(i64::from);
        let side = i64::from(SIDE);
        for level in self.levels.iter().filter(|level| level.grid == grid) {
            if level.kinds & kinds == 0 {
                continue;
            }
            let [lx, ly] = level.least.map(i64::from);
            let [mx, my] = level.most.map(i64::from);
            let far = [hx - lx, mx - hx, hy - ly, my - hy]
                .into_iter()
                .max()
                .unwrap_or(0);
            let mut best: Option<(u32, EntityId, Entity)> = None;
            for ring in 0..=far.max(0) {
                let near = (ring - 1).max(0) * side + i64::from(ring > 0);
                let least_cost = (near as u64 * 10).min(u64::from(u32::MAX)) as u32;
                if best.is_some_and(|(cost, ..)| cost < least_cost) {
                    break;
                }
                for y in (hy - ring).max(ly)..=(hy + ring).min(my) {
                    let edge = (y - hy).abs() == ring;
                    let xs = match edge {
                        true => ((hx - ring).max(lx), (hx + ring).min(mx), 1),
                        false => (hx - ring, hx + ring, (2 * ring).max(1)),
                    };
                    let mut x = xs.0;
                    while x <= xs.1 {
                        if x >= lx && x <= mx {
                            let key = (level.grid, level.priority, [x as i32, y as i32]);
                            if let Some(&(from, to)) = self.cells.get(&key) {
                                for entry in &self.entries[from as usize..to as usize] {
                                    if kinds & 1u64.checked_shl(entry.kind).unwrap_or(0) == 0
                                        || Some(entry.entity) == skip
                                    {
                                        continue;
                                    }
                                    let cost = octile(tile, entry.at);
                                    if best.is_some_and(|(b, id, _)| (b, id) <= (cost, entry.id)) {
                                        continue;
                                    }
                                    if open(entry.entity) {
                                        best = Some((cost, entry.id, entry.entity));
                                    }
                                }
                            }
                        }
                        x += xs.2;
                    }
                }
            }
            if let Some((.., entity)) = best {
                return Some(entity);
            }
        }
        None
    }

    /// The bytes it holds.
    pub(crate) fn bytes(&self) -> usize {
        self.slots.capacity() * 4
            + self.infos.capacity() * size_of::<Info>()
            + self.entries.capacity() * size_of::<Entry>()
            + self.cells.capacity() * 40
            + self.levels.capacity() * size_of::<Level>()
            + self.sorting.capacity() * 48
    }
}

/// Whether `job` is open to a new claim: a job not done whose claimant, if any, is gone or holds
/// another job.
pub(crate) fn open(world: &World, job: Entity) -> bool {
    let Some(found) = world.get::<Job>(job) else {
        return false;
    };
    !found.done && !held(world, job, found.claimant)
}

/// Whether `claimant` holds `job`: it's a worker naming it back.
pub(crate) fn held(world: &World, job: Entity, claimant: Option<Entity>) -> bool {
    let worker = claimant.and_then(|claimant| world.get::<Worker>(claimant));
    worker.is_some_and(|worker| worker.job == Some(job))
}
