//! Jobs and workers: a board of jobs posted at tiles, and workers that claim the best they can do,
//! walk there and work them.

use std::collections::HashMap;

use super::haul::{Ends, ready};
use super::search::octile;
use crate::ecs::Writable;
use crate::tile_world::{ChunkKey, SIDE, chunk_of};
use crate::{Component, Entity, EntityId, Reflect, World};

/// Ticks a worker leaves a job its walker found no way to, before it may pick it again.
pub(crate) const SKIP_TICKS: u64 = 256;

/// Ticks an idle worker that found no job sleeps, at most, before it looks again.
pub(crate) const IDLE_TICKS: u64 = 64;

/// A job posted on a [`PathGrid`](crate::PathGrid): work of kind `kind` at tile `at`, which a
/// [`Worker`] claims, walks to and works for `work` ticks.
///
/// A [`Haul`](crate::Haul) on its entity makes it a haul, whose worker carries items from `at` to
/// another tile, and works its `work` there.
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
/// - **Idle.** A worker with no job picks one, at most its grid's `picks` a tick, those waiting
///   longest first, then by entity ID. One that finds none sleeps
///   ([`Asleep`](crate::Asleep)) until its first need falls low, or 64 ticks, so idle workers cost
///   ticks nothing. It first finishes a step it's taking. Then it waits behind those that asked
///   before it.
/// - **Working.** It sets its walker's goal to its job, and once there, works it a tick at a time.
///   Its work is its own: a job dropped and picked again starts over.
/// - **Needs.** With [`Needs`](crate::Needs) on its entity, a low need has it pick among the jobs
///   that fill it first, whatever its `kinds`.
/// - **Carrying.** A haul's worker carries `load` items of kind `load_kind` from its pick-up to its
///   drop. One that lets a job go while it carries puts the load down where it stands, as a
///   [`Stock`](crate::Stock).
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct Worker {
    /// The kinds of job it does, a bit each: bit `k` for kind `k`.
    pub kinds: u64,
    /// The job it holds, if any.
    pub job: Option<Entity>,
    /// Ticks it has worked its job.
    pub worked: u32,
    /// The tick it last let a job go or found none, or was made: of idle workers, the one waiting
    /// longest picks first.
    pub idle_since: u64,
    /// A job its walker found no way to, which it leaves until tick `skip_until`.
    pub skip: Option<Entity>,
    /// The tick it may pick `skip` again from.
    pub skip_until: u64,
    /// How many jobs it has done.
    pub done: u32,
    /// How many items it carries: 0 for none.
    pub load: u32,
    /// The kind of the items it carries.
    pub load_kind: u32,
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
    pub(crate) at: [i64; 2],
    pub(crate) touch: bool,
    pub(crate) work: u32,
    pub(crate) done: bool,
    pub(crate) claimant: Option<Entity>,
    /// Its haul's place in `Board::hauls`, or [`NO_HAUL`] for a job that isn't one.
    pub(crate) haul: u32,
}

/// No haul: a job that isn't one.
const NO_HAUL: u32 = u32::MAX;

/// A job in a cell of the board's index, linked to the cell's others.
#[derive(Clone, Copy)]
struct Entry {
    entity: Entity,
    id: EntityId,
    kind: u32,
    at: [i64; 2],
    /// The cell's entries before and after it in `Board::entries`, or [`NO_ENTRY`].
    links: [u32; 2],
}

/// No entry: a cell's list's end.
const NO_ENTRY: u32 = u32::MAX;

/// A cell of the board's index: a grid, a priority and a chunk.
type Cell = (Entity, i32, ChunkKey);

/// A non-empty cell's first entry in `Board::entries`, and its chunk's place in `Level::chunks`.
#[derive(Clone, Copy)]
struct CellHead {
    first: u32,
    place: u32,
}

/// A job as the board's index holds it, by its entity's slot.
#[derive(Clone, Copy)]
struct Indexed {
    /// [`Entity::DEAD`] for none.
    entity: Entity,
    /// Its cell; `None` past the chunks a grid holds.
    cell: Option<Cell>,
    /// Its entry in `Board::entries`, if it has a cell.
    entry: u32,
    kind: u32,
    at: [i64; 2],
    /// The last scan that found it.
    seen: u64,
}

impl Indexed {
    const NONE: Self = Self {
        entity: Entity::DEAD,
        cell: None,
        entry: NO_ENTRY,
        kind: 0,
        at: [0, 0],
        seen: 0,
    };
}

/// The jobs of one grid and priority in the board's index.
struct Level {
    grid: Entity,
    priority: i32,
    /// How many jobs it holds.
    jobs: u32,
    /// Its non-empty chunks, each once.
    chunks: Vec<ChunkKey>,
    /// The kinds among its jobs, a bit each, and its jobs' least and most chunk keys each way.
    /// Each holds what its jobs have, and may hold more: they only grow.
    kinds: u64,
    least: ChunkKey,
    most: ChunkKey,
}

/// The world's jobs, scanned as each tick starts, and indexed by grid, priority and chunk for
/// workers to pick from.
///
/// It's made again from the jobs, so a copy starts empty and indexes afresh. A scan moves in the
/// index only the jobs that joined, left, moved, or changed their grid, kind or priority since the
/// last, each in place, so a tick costs the jobs, not a sort of them. The cells share one list of
/// entries, so steady ticks don't allocate.
#[derive(Default)]
pub(crate) struct Board {
    /// Each job's place in `infos`, by its entity's slot, or `u32::MAX`.
    slots: Vec<u32>,
    pub(crate) infos: Vec<Info>,
    /// The hauls' ends, as scanned, in no order.
    hauls: Vec<Ends>,
    /// Each slot's job as indexed, and the slots that hold one.
    indexed: Vec<Indexed>,
    held: Vec<u32>,
    /// Each cell's first entry and chunk place, while it has one. Looked up, never iterated.
    cells: HashMap<Cell, CellHead>,
    /// The cells' entries in no order, as [`best`](Self::best) picks the same in any. Those of
    /// `free` hold none.
    entries: Vec<Entry>,
    free: Vec<u32>,
    /// The levels by grid, then highest priority first.
    levels: Vec<Level>,
    scans: u64,
    /// Jobs put in the index and taken out, for tests.
    pub(crate) moved: u64,
}

impl Board {
    /// The job of `entity`, as scanned.
    pub(crate) fn info(&self, entity: Entity) -> Option<&Info> {
        let at = *self.slots.get(entity.slot())?;
        let info = self.infos.get(at as usize)?;
        (info.entity == entity).then_some(info)
    }

    /// The ends of `info`'s haul, as scanned, if it's a haul.
    pub(crate) fn haul(&self, info: &Info) -> Option<&Ends> {
        self.hauls.get(info.haul as usize)
    }

    /// Scans `world`'s jobs, a job without a grid on `default`'s, and moves in the index those
    /// that changed.
    pub(crate) fn scan(&mut self, world: &World, default: Entity) {
        for info in &self.infos {
            self.slots[info.entity.slot()] = u32::MAX;
        }
        self.infos.clear();
        if self.slots.len() < world.slots() {
            self.slots.resize(world.slots(), u32::MAX);
        }
        if self.indexed.len() < world.slots() {
            self.indexed.resize(world.slots(), Indexed::NONE);
        }
        self.scans += 1;
        let scan = self.scans;
        for (entity, job) in world.query::<(Entity, &Job)>() {
            let grid = job.grid.unwrap_or(default);
            let slot = entity.slot();
            self.slots[slot] = self.infos.len() as u32;
            self.infos.push(Info {
                entity,
                grid,
                at: job.at,
                touch: job.touch,
                work: job.work,
                done: job.done,
                claimant: job.claimant,
                haul: NO_HAUL,
            });
            let cell = chunk_of(job.at).map(|(chunk, _)| (grid, job.priority, chunk));
            let kept = &mut self.indexed[slot];
            if kept.entity == entity && kept.cell == cell && kept.kind == job.kind {
                kept.seen = scan;
                // A move within its chunk keeps its place among the cell's jobs.
                if kept.at != job.at {
                    kept.at = job.at;
                    if kept.entry != NO_ENTRY {
                        self.entries[kept.entry as usize].at = job.at;
                    }
                }
                continue;
            }
            if kept.entity == Entity::DEAD {
                self.held.push(slot as u32);
            } else {
                self.take_out(slot);
            }
            let id = world.id(entity).expect("a job found");
            let entry = Entry {
                entity,
                id,
                kind: job.kind,
                at: job.at,
                links: [NO_ENTRY; 2],
            };
            self.indexed[slot] = Indexed {
                entity,
                cell,
                entry: self.put_in(cell, entry),
                kind: job.kind,
                at: job.at,
                seen: scan,
            };
        }
        // Jobs no longer found leave.
        let mut at = 0;
        while at < self.held.len() {
            let slot = self.held[at] as usize;
            if self.indexed[slot].seen == scan {
                at += 1;
                continue;
            }
            self.take_out(slot);
            self.indexed[slot] = Indexed::NONE;
            self.held.swap_remove(at);
        }
        self.scan_hauls(world);
    }

    /// Notes each haul's ends on its job's info.
    fn scan_hauls(&mut self, world: &World) {
        self.hauls.clear();
        if world.component::<super::Haul>().is_none() {
            return;
        }
        for (entity, _, haul) in world.query::<(Entity, &Job, &super::Haul)>() {
            let at = self.slots[entity.slot()] as usize;
            self.infos[at].haul = u32::try_from(self.hauls.len()).expect("fewer than 2^32 jobs");
            self.hauls.push(Ends::of(world, haul));
        }
    }

    /// Puts `entry` first in `cell`'s list, and in its level. Returns its place in `entries`, or
    /// [`NO_ENTRY`] for no cell.
    fn put_in(&mut self, cell: Option<Cell>, mut entry: Entry) -> u32 {
        let Some(cell) = cell else { return NO_ENTRY };
        self.moved += 1;
        let first = self.cells.get(&cell).map_or(NO_ENTRY, |head| head.first);
        entry.links = [NO_ENTRY, first];
        let at = match self.free.pop() {
            Some(at) => {
                self.entries[at as usize] = entry;
                at
            }
            None => {
                self.entries.push(entry);
                u32::try_from(self.entries.len() - 1).expect("fewer than 2^32 jobs")
            }
        };
        if first != NO_ENTRY {
            self.entries[first as usize].links[0] = at;
        }
        let (grid, priority, chunk) = cell;
        let order = |level: &Level| (level.grid, std::cmp::Reverse(level.priority));
        let found = self
            .levels
            .binary_search_by_key(&(grid, std::cmp::Reverse(priority)), order);
        let level = match found {
            Ok(at) => &mut self.levels[at],
            Err(at) => {
                let level = Level {
                    grid,
                    priority,
                    jobs: 0,
                    chunks: Vec::new(),
                    kinds: 0,
                    least: chunk,
                    most: chunk,
                };
                self.levels.insert(at, level);
                &mut self.levels[at]
            }
        };
        if let Some(head) = self.cells.get_mut(&cell) {
            head.first = at;
        } else {
            let place = u32::try_from(level.chunks.len()).expect("fewer than 2^32 chunks");
            level.chunks.push(chunk);
            self.cells.insert(cell, CellHead { first: at, place });
        }
        level.jobs += 1;
        level.kinds |= 1u64.checked_shl(entry.kind).unwrap_or(0);
        level.least = [level.least[0].min(chunk[0]), level.least[1].min(chunk[1])];
        level.most = [level.most[0].max(chunk[0]), level.most[1].max(chunk[1])];
        at
    }

    /// Takes slot `slot`'s indexed job out of its cell and level. A cell left empty leaves the
    /// map, so the map holds only the cells that have jobs.
    fn take_out(&mut self, slot: usize) {
        let Indexed { cell, entry, .. } = self.indexed[slot];
        let Some(cell) = cell else { return };
        self.moved += 1;
        let (grid, priority, _) = cell;
        let order = |level: &Level| (level.grid, std::cmp::Reverse(level.priority));
        let level_at = self
            .levels
            .binary_search_by_key(&(grid, std::cmp::Reverse(priority)), order)
            .expect("an indexed job's level");
        let [before, after] = self.entries[entry as usize].links;
        if after != NO_ENTRY {
            self.entries[after as usize].links[0] = before;
        }
        if before != NO_ENTRY {
            self.entries[before as usize].links[1] = after;
        } else if after != NO_ENTRY {
            self.cells
                .get_mut(&cell)
                .expect("an indexed job's cell")
                .first = after;
        } else {
            let head = self.cells.remove(&cell).expect("an indexed job's cell");
            let chunks = &mut self.levels[level_at].chunks;
            chunks.swap_remove(head.place as usize);
            if let Some(&moved) = chunks.get(head.place as usize) {
                self.cells
                    .get_mut(&(grid, priority, moved))
                    .expect("a level's chunk")
                    .place = head.place;
            }
        }
        self.free.push(entry);
        self.levels[level_at].jobs -= 1;
    }

    /// The best job for a worker on `tile` of `grid`'s grid among kinds `kinds`, a bit each,
    /// leaving out `skip`: of highest priority, then nearest, then of least ID, among those
    /// `open` says no one holds.
    ///
    /// Each priority's jobs are searched by rings of chunks round the worker's, out until no
    /// farther chunk could hold a nearer job, or over the level's chunks once rings cost more.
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
        let least_cost = |ring: i64| -> u32 {
            let near = (ring - 1).max(0).saturating_mul(side) + i64::from(ring > 0);
            (near as u64)
                .saturating_mul(10)
                .min(u64::from(u32::MAX / 2)) as u32
        };
        for level in self.levels.iter().filter(|level| level.grid == grid) {
            if level.jobs == 0 || level.kinds & kinds == 0 {
                continue;
            }
            let [lx, ly] = level.least.map(i64::from);
            let [mx, my] = level.most.map(i64::from);
            let near_ring = [lx - hx, hx - mx, ly - hy, hy - my, 0]
                .into_iter()
                .max()
                .unwrap_or(0);
            let far = [hx - lx, mx - hx, hy - ly, my - hy, 0]
                .into_iter()
                .max()
                .unwrap_or(0);
            let mut best: Option<(u32, EntityId, Entity)> = None;
            let look = |chunk: ChunkKey, best: &mut Option<(u32, EntityId, Entity)>| {
                let key = (level.grid, level.priority, chunk);
                let mut at = self.cells.get(&key).map_or(NO_ENTRY, |head| head.first);
                while at != NO_ENTRY {
                    let entry = &self.entries[at as usize];
                    at = entry.links[1];
                    if kinds & 1u64.checked_shl(entry.kind).unwrap_or(0) == 0
                        || Some(entry.entity) == skip
                    {
                        continue;
                    }
                    // The least cost, then ID, of the open jobs, whatever the order.
                    let cost = octile(tile, entry.at);
                    if best.is_some_and(|(b, id, _)| (b, id) <= (cost, entry.id)) {
                        continue;
                    }
                    if open(entry.entity) {
                        *best = Some((cost, entry.id, entry.entity));
                    }
                }
            };
            let limit = level.chunks.len();
            let mut steps = 0usize;
            for ring in near_ring..=far {
                if best.is_some_and(|(cost, ..)| cost < least_cost(ring)) {
                    break;
                }
                if steps >= limit {
                    for &chunk in &level.chunks {
                        let [cx, cy] = chunk.map(i64::from);
                        let chunk_ring = (cx - hx).abs().max((cy - hy).abs());
                        if chunk_ring >= ring
                            && !best.is_some_and(|(cost, ..)| cost < least_cost(chunk_ring))
                        {
                            look(chunk, &mut best);
                        }
                    }
                    break;
                }
                steps += 1;
                for y in (hy - ring).max(ly)..=(hy + ring).min(my) {
                    let edge = (y - hy).abs() == ring;
                    let xs = match edge {
                        true => ((hx - ring).max(lx), (hx + ring).min(mx), 1),
                        false => (hx - ring, hx + ring, (2 * ring).max(1)),
                    };
                    let mut x = xs.0;
                    while x <= xs.1 {
                        steps += 1;
                        if x >= lx && x <= mx {
                            look([x as i32, y as i32], &mut best);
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
        let chunks: usize = self
            .levels
            .iter()
            .map(|level| level.chunks.capacity() * size_of::<ChunkKey>())
            .sum();
        self.slots.capacity() * 4
            + self.infos.capacity() * size_of::<Info>()
            + self.hauls.capacity() * size_of::<Ends>()
            + self.indexed.capacity() * size_of::<Indexed>()
            + self.held.capacity() * 4
            + self.entries.capacity() * size_of::<Entry>()
            + self.free.capacity() * 4
            + self.cells.capacity() * (size_of::<(Cell, CellHead)>() + 1)
            + self.levels.capacity() * size_of::<Level>()
            + chunks
    }
}

/// Whether `job` is open to a new claim: a job not done whose claimant, if any, is gone or holds
/// another job, and that is no haul or a haul that may be claimed.
pub(crate) fn open(world: &World, job: Entity) -> bool {
    let Some(found) = world.get::<Job>(job) else {
        return false;
    };
    !found.done && !held(world, job, found.claimant) && ready(world, job)
}

/// Whether `claimant` holds `job`: it's a worker naming it back.
pub(crate) fn held(world: &World, job: Entity, claimant: Option<Entity>) -> bool {
    let worker = claimant.and_then(|claimant| world.get::<Worker>(claimant));
    worker.is_some_and(|worker| worker.job == Some(job))
}
