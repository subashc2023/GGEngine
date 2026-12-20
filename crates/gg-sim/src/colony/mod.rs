//! Colonies on grids of tiles, as colony simulations such as RimWorld have them.
//!
//! Walkers find paths over tile maps and tile worlds in two tiers, rooms and reach go over
//! regions, workers claim jobs one each, needs send them to jobs, and hauls have them carry items
//! between stocks. The doors walkers pass follow from their tiles and steps
//! ([`World::doors_passed`](WorldColony::doors_passed)).
//!
//! [`step_colony`] steps them, as a system a layer's tick runs. Its state is components:
//! [`PathGrid`] on a tile map's or tile world's entity, [`Walker`], [`Worker`] and [`Needs`] on a
//! colonist's, [`Job`] and [`Haul`] on a job's, and [`Stock`] on what holds items. What it keeps
//! about them, regions, rooms, the jobs' index and searches' memory, is the world's [`Colony`], a
//! resource whose copy is empty and that makes again what it needs from the components.
//!
//! - **Tiers.** A grid's chunks of 32 by 32 tiles are cut into regions: walkable tiles of one
//!   class, open or door, that touch along edges. A search finds the regions a path crosses by A*
//!   over regions, then the path by A* over those regions' tiles. So a search costs the regions it
//!   crosses and the tiles along the way, not the grid.
//! - **Changes.** A tile map's rows are compared with the last tick's when the map changed, and a
//!   tile world's edits with the last tick's when they changed, so each tick knows the chunks whose
//!   tiles changed. Only those chunks' regions are made again, only rooms reaching them are
//!   forgotten, and only walkers whose paths reach them look again.
//! - **Determinism.** Costs are whole numbers and every tie breaks by tiles, regions or entity IDs.
//!   Regions, rooms and paths follow from the tiles alone, whatever was kept, so a restored world, a
//!   joiner and a replay find the same paths. A world copied, or a grid changed beyond its tiles,
//!   looks at every walker's path once. Searches run on the job system's threads, each on its own,
//!   and claims, pick-ups, drops and loads put down are made one at a time in a fixed order.

pub(crate) mod grid;
mod haul;
use gg_world::WorldInternal;
mod needs;
#[cfg(test)]
mod probe;
mod regions;
mod rooms;
mod search;
#[cfg(test)]
mod tests;
mod walk;
mod work;

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, PoisonError};

use gg_core::math::DAffine3;

pub use grid::PathGrid;
pub use haul::{Haul, Stock};
pub use needs::{Need, Needs};
pub use rooms::{RoomAt, RoomId};
pub use walk::{TILE_STEPS, Walker};
pub use work::{Job, Worker};

use self::grid::{BLOCKED, DOOR, Source, changed_since, decks_of, width};
use self::regions::{RegionKey, Regions};
use self::rooms::Rooms;
use self::search::{BlockPool, High, Low, STEPS, steps};
use self::work::{Board, IDLE_TICKS, SKIP_TICKS, held, open};
use crate::ecs::{Measure, Mut, Without};
use crate::happenings::{Happening, WorldHappenings};
use crate::sealed::Sealed;
use crate::tile_world::{ChunkKey, SIDE, TileEdits, chunk_corner, chunk_of};
use crate::{
    Asleep, Entity, EntityId, Tick, TileMap, TileWorld, Transform, World, WorldSleep, jobs,
    wake_due,
};

/// Tile searches' memories: the most threads that search at once. A search's result doesn't hang
/// on the memory it took.
const LOWS: usize = 16;

/// Regions a search's corridor holds before its buffer grows.
const CORRIDOR_ROOM: usize = 512;

/// The most regions [`World::connected`](WorldColony::connected) floods before it answers `None`.
const REACH_MOST: usize = 65_536;

/// Most unique room-affected chunks buffered for [`TileFields`](crate::TileFields) before falling
/// back to a full reseed.
const FIELDS_AFFECTED_CAP: usize = 4096;

/// Process-unique nonzero counter stamped whenever a grid's [`Rooms`] cache is created or cleared.
static NEXT_ROOMS_RESET: AtomicU64 = AtomicU64::new(1);

fn next_rooms_reset() -> u64 {
    NEXT_ROOMS_RESET.fetch_add(1, Ordering::Relaxed)
}

/// What the colony keeps about a grid.
struct GridState {
    entity: Entity,
    /// The serial of the world it was made for.
    serial: u64,
    /// What reads the tiles ([`Source::digest`]).
    digest: u64,
    /// A tile map's widest row, as last looked.
    width: i64,
    /// The change tick at which a tile map was last looked at.
    seen: u64,
    /// A tile map's rows, and a tile world's edits, as last looked.
    rows: Vec<String>,
    edits: TileEdits,
    /// Its decks' edits, as last looked.
    deck_edits: TileEdits,
    /// The tiles its footprints block, and the `(grid_gen, solid_epoch)` last seen. Empty unless
    /// it `reads_footprints`.
    footprints: TileEdits,
    footprint_seen: Option<(u64, u64)>,
    /// Whether solid footprints block its tiles: the colony's do; drawing's rooms, which only walls
    /// and doors bound, don't.
    reads_footprints: bool,
    regions: Regions,
    rooms: Rooms,
    /// Last seen [`PathGrid::room_most`], to detect changes even before the first room flood.
    room_most: Option<u32>,
    /// Process-unique nonzero generation bumped whenever `rooms` is cleared as a whole.
    rooms_reset: u64,
    /// Chunks whose rooms were invalidated in the most recent sync.
    rooms_affected: Vec<ChunkKey>,
    /// Whether `fields_affected` accumulates room invalidations for `TileFields`.
    track_fields: bool,
    /// Chunks whose rooms were invalidated since `TileFields` last drained them.
    fields_affected: Vec<ChunkKey>,
    /// Whether `fields_affected` exceeded [`FIELDS_AFFECTED_CAP`] since last drained.
    fields_overflow: bool,
    /// Chunks whose tiles changed since walkers last looked at their paths, in order, each once.
    changed: Vec<ChunkKey>,
    /// Whether every walker should look at its path: the world was copied, or the grid changed
    /// beyond its tiles.
    all: bool,
    /// The grid's place in the world.
    placed: DAffine3,
}

impl GridState {
    fn new(entity: Entity) -> Self {
        Self {
            entity,
            serial: 0,
            digest: 0,
            width: 0,
            seen: 0,
            rows: Vec::new(),
            edits: TileEdits::default(),
            deck_edits: TileEdits::default(),
            footprints: TileEdits::default(),
            footprint_seen: None,
            reads_footprints: true,
            regions: Regions::default(),
            rooms: Rooms::default(),
            room_most: None,
            rooms_reset: next_rooms_reset(),
            rooms_affected: Vec::new(),
            track_fields: false,
            fields_affected: Vec::new(),
            fields_overflow: false,
            changed: Vec::new(),
            all: true,
            placed: DAffine3::IDENTITY,
        }
    }

    /// Brings its regions and rooms up to date with `world`'s tiles, noting the chunks that
    /// changed. Returns whether a tile map was looked at, which moves the change tick on.
    fn sync(&mut self, world: &World) -> bool {
        let grid = self.entity;
        let fresh = self.serial != world.serial();
        self.serial = world.serial();
        self.placed = world
            .global_transform(grid)
            .map_or(DAffine3::IDENTITY, |placed| placed.matrix);
        if let Some(most) = world.get::<PathGrid>(grid).map(|path| path.room_most) {
            let was = self.rooms.most();
            if (was != 0 && was != most) || self.room_most.is_some_and(|prev| prev != most) {
                self.rooms.clear();
                self.rooms_reset = next_rooms_reset();
                self.rooms_affected.clear();
                self.fields_affected.clear();
                self.fields_overflow = false;
            }
            self.room_most = Some(most);
        }
        let start = self.changed.len();
        if self.reads_footprints {
            self.sync_footprints(world, fresh);
        }
        if let Some(map) = world.get::<TileMap>(grid) {
            let id = world.component::<TileMap>().expect("a map's component");
            let looked = fresh || changed_since(world, grid, id, self.seen);
            if looked {
                self.width = width(map);
                self.seen = world.change_tick();
            }
            let footprints = self.footprints.clone();
            let Some(source) = Source::of(world, grid, Some(self.width), footprints) else {
                return looked;
            };
            let digest = source.digest(world, grid);
            if fresh || digest != self.digest || self.rows.len() != map.tiles.len() {
                self.reset(digest);
                self.rows.clone_from(&map.tiles);
                return looked;
            }
            if looked {
                rows_changed(&map.tiles, &mut self.rows, self.width, &mut self.changed);
            }
            self.remake(start, &source);
            return looked;
        }
        let Some(tiles) = world.get::<TileWorld>(grid) else {
            return false;
        };
        let Some(source) = Source::of(world, grid, None, self.footprints.clone()) else {
            return false;
        };
        let digest = source.digest(world, grid);
        let decks = decks_of(world, grid).map(|decks| &decks.edits);
        if fresh || digest != self.digest {
            self.reset(digest);
            self.edits = tiles.edits.clone();
            self.deck_edits = decks.cloned().unwrap_or_default();
            return false;
        }
        tiles.edits.changed_from(&self.edits, &mut self.changed);
        if self.changed.len() > start {
            self.edits = tiles.edits.clone();
        }
        let decked = self.changed.len();
        let no_decks = TileEdits::default();
        decks
            .unwrap_or(&no_decks)
            .changed_from(&self.deck_edits, &mut self.changed);
        if self.changed.len() > decked {
            self.deck_edits = decks.cloned().unwrap_or_default();
        }
        self.remake(start, &source);
        false
    }

    /// Brings the tiles its footprints block up to date from
    /// [`FootprintIndex`](crate::footprint::FootprintIndex), noting the chunks that changed unless
    /// the world is `fresh`.
    fn sync_footprints(&mut self, world: &World, fresh: bool) {
        crate::footprint::sync_colony_grid(
            world,
            self.entity,
            fresh,
            &mut self.footprint_seen,
            &mut self.footprints,
            &mut self.changed,
        );
    }

    /// Forgets every region and room, for tiles read another way.
    fn reset(&mut self, digest: u64) {
        self.digest = digest;
        self.regions.clear();
        self.rooms.clear();
        self.rooms_reset = next_rooms_reset();
        self.rooms_affected.clear();
        self.fields_affected.clear();
        self.fields_overflow = false;
        self.changed.clear();
        self.all = true;
    }

    /// Makes again the regions of the chunks noted changed from `start` on, and forgets the rooms
    /// reaching them.
    fn remake(&mut self, start: usize, source: &Source<'_>) {
        if self.changed.len() == start {
            return;
        }
        let affected_start = self.rooms_affected.len();
        for &key in &self.changed[start..] {
            self.regions.remake(key, source);
            self.rooms.changed(key, &mut self.rooms_affected);
        }
        // Sort and dedup newly affected chunks before accumulating for TileFields.
        self.rooms_affected[affected_start..].sort_unstable_by_key(|&[x, y]| (y, x));
        let mut write = affected_start;
        for read in affected_start..self.rooms_affected.len() {
            let key = self.rooms_affected[read];
            if write == affected_start || self.rooms_affected[write - 1] != key {
                self.rooms_affected[write] = key;
                write += 1;
            }
        }
        self.rooms_affected.truncate(write);
        if self.track_fields && !self.fields_overflow {
            let added = &self.rooms_affected[affected_start..];
            if self.fields_affected.len() + added.len() > FIELDS_AFFECTED_CAP {
                self.fields_affected.sort_unstable_by_key(|&[x, y]| (y, x));
                self.fields_affected.dedup();
            }
            if self.fields_affected.len() + added.len() > FIELDS_AFFECTED_CAP {
                self.fields_affected.clear();
                self.fields_overflow = true;
            } else {
                self.fields_affected.extend_from_slice(added);
            }
        }
        if self.reads_footprints {
            // Colony doesn't expose `rooms_affected` directly; only `GridRooms` reads it.
            self.rooms_affected.clear();
        }
        self.changed.sort_unstable_by_key(|&[x, y]| (y, x));
        self.changed.dedup();
    }

    /// Whether the step from `from` toward `dir` reaches a changed chunk: the tile it lands on, or
    /// for a diagonal step, a tile beside it.
    fn step_reaches_change(&self, from: [i64; 2], dir: u8) -> bool {
        let side = i64::from(SIDE);
        let [dx, dy] = STEPS[usize::from(dir)];
        let xs = [
            from[0].div_euclid(side),
            from[0].saturating_add(dx).div_euclid(side),
        ];
        let ys = [
            from[1].div_euclid(side),
            from[1].saturating_add(dy).div_euclid(side),
        ];
        let reached = |&[x, y]: &ChunkKey| xs.contains(&i64::from(x)) && ys.contains(&i64::from(y));
        self.changed.iter().any(reached)
    }

    /// Whether a path reaching `reach`, least column and row then most, reaches a changed chunk.
    fn reaches_change(&self, reach: [i64; 4]) -> bool {
        let side = i64::from(SIDE);
        self.changed.iter().any(|&key| {
            let [left, top] = chunk_corner(key);
            reach[0] < left + side && reach[2] >= left && reach[1] < top + side && reach[3] >= top
        })
    }
}

/// Pushes onto `changed` the chunks of the rows of `now` that differ from `kept`, and copies them
/// into `kept`. Rows are compared a chunk's 32 columns at a time where both are ASCII.
fn rows_changed(now: &[String], kept: &mut [String], width: i64, changed: &mut Vec<ChunkKey>) {
    let side = SIDE as usize;
    for (row, (now, kept)) in (0..).zip(now.iter().zip(kept.iter_mut())) {
        if now == kept {
            continue;
        }
        let y = (row / i64::from(SIDE)) as i32;
        let chunks = (width.max(0) as usize).div_ceil(side).max(1);
        let ascii = now.is_ascii() && kept.is_ascii();
        let part = |bytes: &[u8], x: usize| {
            let from = (x * side).min(bytes.len());
            [from, ((x + 1) * side).min(bytes.len())]
        };
        let (a, b) = (now.as_bytes(), kept.as_bytes());
        for x in 0..chunks {
            let ([af, at], [bf, bt]) = (part(a, x), part(b, x));
            if !ascii || a[af..at] != b[bf..bt] {
                changed.push([x as i32, y]);
            }
        }
        kept.clone_from(now);
    }
}

/// A walker waiting for a search: its grid's place in the colony, the tick it asked, its ID and
/// entity.
type Waiting = (usize, u64, EntityId, Entity);

/// A path search asked for, as this tick serves it.
struct Request {
    entity: Entity,
    ends: [[i64; 2]; 2],
    touch: bool,
    corridor: Vec<RegionKey>,
    planned: bool,
    runs: Vec<u32>,
    found: bool,
}

impl Default for Request {
    fn default() -> Self {
        Self {
            entity: Entity::DEAD,
            ends: [[0; 2]; 2],
            touch: false,
            // Room for most corridors and every path, so steady searches don't grow them.
            corridor: Vec::with_capacity(CORRIDOR_ROOM),
            planned: false,
            runs: Vec::with_capacity(2 * search::RUNS_MOST),
            found: false,
        }
    }
}

/// What a worker's tick asks of the jobs and the other workers, which apply one at a time in the
/// order of the workers' IDs.
#[derive(Clone, Copy)]
enum Ask {
    /// It has no job: it picks one, if the budget reaches it, first putting down what it carries.
    Pick { since: u64, carrying: bool },
    /// It came to its haul's pick-up.
    PickUp(Entity),
    /// It worked its job through.
    Done(Entity),
    /// Its job names another claimant.
    Contest(Entity),
    /// It let its job go.
    LetGo(Entity),
}

/// Counts of what the colony did, since it was made, for probes and tests.
#[derive(Clone, Copy, Debug, Default)]
pub struct Counts {
    /// Path searches served, and those that found a path.
    pub searched: u64,
    pub found: u64,
    /// Walkers left waiting for a later tick's search, summed over ticks.
    pub waited: u64,
    /// Walkers that looked at their paths after a change, and those that asked again.
    pub checked: u64,
    pub rerouted: u64,
    /// Jobs picked, and done.
    pub picked: u64,
    pub done: u64,
}

/// What the world's colonies keep: each grid's regions and rooms, the jobs' index, and the
/// searches' memory. A [`Resource`](crate::Resource) that [`step_colony`] adds.
///
/// Nothing in it is the world's state: it's made again from the components. So its copy is empty,
/// a snapshot pays nothing for it, and a restored world or a joiner makes afresh what it needs.
#[derive(Default)]
pub struct Colony {
    /// Each grid's, in order of its entity's bits.
    grids: Vec<GridState>,
    board: Board,
    high: High,
    lows: Vec<Low>,
    pool: BlockPool,
    /// Each behind a lock only so that the searches' threads can take them one at a time.
    requests: Vec<Mutex<Request>>,
    waiting: Vec<Waiting>,
    asks: Mutex<Vec<(Entity, Ask)>>,
    sorted: Vec<(EntityId, Entity, Ask)>,
    picking: Vec<(u64, EntityId, Entity)>,
    placed: Vec<(Entity, DAffine3)>,
    rerouting: Vec<(Entity, bool)>,
    /// Walkers standing on a tile that became blocked, and the way each steps off.
    stepping: Vec<(Entity, u8)>,
    #[doc(hidden)]
    pub counts: Counts,
    /// The last step's phases, in seconds, for probes: sync, paths, work, walk, search.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub phases: [f64; 5],
}

/// Empty, as nothing kept is the world's state.
impl Clone for Colony {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Measure for Colony {
    fn bytes(&self) -> usize {
        let grids = self.grids.iter().map(|grid| {
            let rows = grid.rows.iter().map(String::capacity).sum::<usize>();
            size_of::<GridState>()
                + grid.regions.bytes()
                + rows
                + (grid.changed.capacity()
                    + grid.rooms_affected.capacity()
                    + grid.fields_affected.capacity())
                    * 8
        });
        let lows = self.lows.iter().map(Low::bytes).sum::<usize>();
        let requests = self.requests.iter().map(|request| {
            let request = request.lock().unwrap_or_else(PoisonError::into_inner);
            size_of::<Mutex<Request>>()
                + request.corridor.capacity() * 12
                + request.runs.capacity() * 4
        });
        grids.sum::<usize>()
            + self.board.bytes()
            + self.high.bytes()
            + lows
            + self.pool.bytes()
            + requests.sum::<usize>()
    }
}

/// The world's [`PathGrid`] of least ID, if any: where walkers and jobs without a grid are.
fn first_grid(world: &World) -> Option<Entity> {
    let grids = world.query::<(Entity, &PathGrid)>();
    let ids = grids.filter_map(|(entity, _)| Some((world.id(entity)?, entity)));
    ids.min().map(|(_, entity)| entity)
}

/// Adds the world's [`Colony`] if it has none.
fn added(world: &mut World) {
    if world.resource::<Colony>().is_none() {
        world.insert_resource(Colony::default());
        world.measure_resource::<Colony>();
    }
}

/// Steps the world's colonies at tick `tick`, as a system a layer's tick runs.
///
/// As the module says: due sleepers wake, regions follow the tiles, workers claim, work and let go
/// of jobs, walkers walk, and the waiting searches the budgets reach are served.
///
/// A world without a [`PathGrid`] costs a lookup. Steady ticks allocate nothing once walkers' paths
/// and the searches' memory have grown to what they need. Only a grid's legend of more than 256
/// distinct one-character symbols outside ASCII, or of 65,535 tiles or more with more than 256 in
/// all, allocates each tick: its lookup's table, 8 bytes a symbol.
pub fn step_colony(world: &mut World, tick: Tick) {
    world.set_now(tick.number);
    if world.component::<PathGrid>().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let Some(default) = first_grid(world) else {
        return;
    };
    wake_due(world, tick);
    added(world);
    world.resource_scope(|world, colony: &mut Colony| colony.step(world, tick.number, default));
}

impl Colony {
    fn step(&mut self, world: &mut World, now: u64, default: Entity) {
        #[cfg(any(test, feature = "testing"))]
        let mut start = std::time::Instant::now();
        #[cfg(any(test, feature = "testing"))]
        let mut timed = |phases: &mut [f64; 5], at: usize| {
            phases[at] = start.elapsed().as_secs_f64();
            start = std::time::Instant::now();
        };
        self.sync(world);
        #[cfg(any(test, feature = "testing"))]
        timed(&mut self.phases, 0);
        self.check_paths(world, now, default);
        #[cfg(any(test, feature = "testing"))]
        timed(&mut self.phases, 1);
        self.work(world, now, default);
        #[cfg(any(test, feature = "testing"))]
        timed(&mut self.phases, 2);
        self.walk(world, now, default);
        #[cfg(any(test, feature = "testing"))]
        timed(&mut self.phases, 3);
        self.search(world, default);
        #[cfg(any(test, feature = "testing"))]
        timed(&mut self.phases, 4);
        for state in &mut self.grids {
            let most = world
                .get::<PathGrid>(state.entity)
                .map_or(8192, |grid| grid.most);
            state.regions.trim(most as usize);
        }
    }

    /// Brings every grid's regions up to date, dropping those of entities no longer grids.
    fn sync(&mut self, world: &mut World) {
        let _zone = gg_core::zone!();
        crate::footprint::sync(world);
        self.grids
            .retain(|state| world.get::<PathGrid>(state.entity).is_some());
        let mut looked = false;
        for (entity, _) in world.query::<(Entity, &PathGrid)>() {
            let at = self
                .grids
                .binary_search_by_key(&entity.to_bits(), |state| state.entity.to_bits());
            let at = at.unwrap_or_else(|at| {
                self.grids.insert(at, GridState::new(entity));
                at
            });
            let state = &mut self.grids[at];
            state.regions.next_pass();
            looked |= state.sync(world);
        }
        if looked {
            // Marks from here on are past the tick the maps were looked at.
            world.advance();
        }
    }

    /// The place of `entity`'s grid state, brought up to date, if it's a grid.
    fn state(&mut self, world: &mut World, grid: Entity) -> Option<usize> {
        world.get::<PathGrid>(grid)?;
        crate::footprint::sync(world);
        let at = self
            .grids
            .binary_search_by_key(&grid.to_bits(), |state| state.entity.to_bits());
        let at = at.unwrap_or_else(|at| {
            self.grids.insert(at, GridState::new(grid));
            at
        });
        if self.grids[at].sync(world) {
            world.advance();
        }
        Some(at)
    }

    /// Has each walker whose path reaches a changed chunk look at it, and ask again if a tile on
    /// it is now blocked. A walker standing still on a tile now blocked, as a wall it built, steps
    /// off to the first walkable tile beside it along an edge: east, south, west, then north.
    ///
    /// What a walker finds follows from its path and the tiles alone. So looking at more paths
    /// than changed, as a copied world does, finds what looking at fewer would.
    fn check_paths(&mut self, world: &mut World, now: u64, default: Entity) {
        let _zone = gg_core::zone!();
        for state in &mut self.grids {
            if !state.all && state.changed.is_empty() {
                continue;
            }
            self.rerouting.clear();
            self.stepping.clear();
            if let Some(source) = Source::of(
                world,
                state.entity,
                Some(state.width),
                state.footprints.clone(),
            ) {
                let regions = &state.regions;
                let class = |tile: [i64; 2]| regions.class(tile, &source);
                for (entity, walker) in world.query::<(Entity, &Walker)>() {
                    if walker.grid.unwrap_or(default) != state.entity {
                        continue;
                    }
                    if walker.path.is_empty() && walker.valid_moving().is_none() {
                        let changed = chunk_of(walker.tile)
                            .is_some_and(|(key, _)| state.changed.contains(&key));
                        if (state.all || changed) && class(walker.tile) == BLOCKED {
                            let off = [0, 2, 4, 6].into_iter().find(|&dir| {
                                let [dx, dy] = STEPS[usize::from(dir)];
                                class([
                                    walker.tile[0].saturating_add(dx),
                                    walker.tile[1].saturating_add(dy),
                                ]) != BLOCKED
                            });
                            self.stepping.extend(off.map(|dir| (entity, dir)));
                        }
                        continue;
                    }
                    if !(state.all || state.reaches_change(walker.reach)) {
                        continue;
                    }
                    self.counts.checked += 1;
                    // Steps clear of the changed chunks were walkable when last looked at.
                    let all = state.all;
                    let blocked = |(from, dir, count): ([i64; 2], u8, u32)| {
                        let [dx, dy] = STEPS[usize::from(dir)];
                        let to = [
                            from[0].saturating_add(dx * i64::from(count)),
                            from[1].saturating_add(dy * i64::from(count)),
                        ];
                        let reach = [
                            from[0].min(to[0]),
                            from[1].min(to[1]),
                            from[0].max(to[0]),
                            from[1].max(to[1]),
                        ];
                        (all || state.reaches_change(reach))
                            && (0..i64::from(count)).any(|n| {
                                let from = [
                                    from[0].saturating_add(dx * n),
                                    from[1].saturating_add(dy * n),
                                ];
                                (all || state.step_reaches_change(from, dir))
                                    && !steps(from, dir, class)
                            })
                    };
                    let mut legs = walker.legs();
                    let moving_blocked =
                        walker.valid_moving().is_some() && legs.next().is_some_and(blocked);
                    if moving_blocked || legs.any(blocked) {
                        self.rerouting.push((entity, moving_blocked));
                    }
                }
            }
            for &(entity, step_blocked) in &self.rerouting {
                let walker = world.get_mut::<Walker>(entity).expect("found");
                walker.ask_again(now, step_blocked);
                self.counts.rerouted += 1;
            }
            for &(entity, dir) in &self.stepping {
                let walker = world.get_mut::<Walker>(entity).expect("found");
                (walker.moving, walker.progress, walker.arrived) = (Some(dir), 0, false);
                world.wake(entity).expect("found");
            }
            state.changed.clear();
            state.all = false;
        }
    }

    /// The workers' tick: each awake worker checks its job, sets its walker's goal and works, on the
    /// job system's threads; then what touches jobs and other workers applies in the order of the
    /// workers' IDs; then idle workers pick jobs, and those that find none sleep.
    fn work(&mut self, world: &mut World, now: u64, default: Entity) {
        let _zone = gg_core::zone!();
        if world.component::<Worker>().is_none() {
            return;
        }
        self.board.scan(world, default);
        let board = &self.board;
        let asks = &self.asks;
        asks.lock().expect("no thread panics holding it").clear();
        let workers = world.query_mut::<(Entity, &mut Worker, &mut Walker, Without<Asleep>)>();
        workers.par_for_each(|(entity, worker, walker, ())| {
            let ask = tend(entity, worker, walker, board, now, default);
            if let Some(ask) = ask {
                asks.lock()
                    .expect("no thread panics holding it")
                    .push((entity, ask));
            }
        });
        self.sorted.clear();
        let asks = self.asks.get_mut().expect("no thread panics holding it");
        for &(entity, ask) in asks.iter() {
            let id = world.id(entity).expect("a worker found this tick");
            self.sorted.push((id, entity, ask));
        }
        self.sorted.sort_unstable_by_key(|&(id, ..)| id);
        self.picking.clear();
        for &(id, entity, ask) in &self.sorted {
            match ask {
                Ask::Pick { since, carrying } => {
                    if carrying {
                        haul::put_down(world, entity, default);
                    }
                    self.picking.push((since, id, entity));
                }
                Ask::PickUp(job) => {
                    let emptied = pick_up(world, entity, job, now, default);
                    self.board.refresh(world, job);
                    if let Some(stock) = emptied {
                        self.board.refresh_stock(world, stock);
                    }
                }
                Ask::Done(job) => {
                    let (finished, refilled) = done(world, entity, job, now, default);
                    self.counts.done += u64::from(finished);
                    self.board.refresh(world, job);
                    if let Some(stock) = refilled {
                        self.board.refresh_stock(world, stock);
                    }
                }
                Ask::Contest(job) => {
                    contest(world, entity, job, now, default);
                    self.board.refresh(world, job);
                }
                Ask::LetGo(job) => {
                    if let Some(found) = world.get_mut::<Job>(job)
                        && found.claimant == Some(entity)
                    {
                        found.claimant = None;
                    }
                    haul::put_down(world, entity, default);
                    self.board.refresh(world, job);
                }
            }
        }
        self.pick(world, now, default);
    }

    /// Lets idle workers pick jobs, those waiting longest first, then by ID, at most each grid's
    /// `picks`. Those that find none wait from now, and sleep unless they're taking a step.
    fn pick(&mut self, world: &mut World, now: u64, default: Entity) {
        self.picking.sort_unstable();
        for state in &self.grids {
            let picks = world
                .get::<PathGrid>(state.entity)
                .map_or(0, |grid| grid.picks);
            let mut left = picks;
            for &(_, _, entity) in &self.picking {
                let walker = world
                    .get::<Walker>(entity)
                    .expect("a worker found this tick");
                if walker.grid.unwrap_or(default) != state.entity {
                    continue;
                }
                if left == 0 {
                    break;
                }
                left -= 1;
                let tile = walker.from();
                let worker = world
                    .get::<Worker>(entity)
                    .expect("a worker found this tick");
                let skip = (now < worker.skip_until).then_some(worker.skip).flatten();
                let kinds = worker.kinds;
                let needs = world.get::<Needs>(entity);
                let is_open = |job: Entity| open(world, job);
                let low = needs.into_iter().flat_map(|needs| &needs.needs);
                let low = low.filter(|need| need.is_low(now));
                let wanted = low.filter_map(|need| 1u64.checked_shl(need.job));
                let found = wanted
                    .chain([kinds])
                    .find_map(|kinds| self.board.best(state.entity, tile, kinds, skip, is_open));
                match found {
                    Some(job) => {
                        claim(world, entity, job);
                        self.board.refresh(world, job);
                        self.counts.picked += 1;
                    }
                    None => {
                        // It asks again behind those waiting since before now.
                        let worker = world.get_mut::<Worker>(entity).expect("found this tick");
                        worker.idle_since = now;
                        let woke = world.get::<Needs>(entity).and_then(|n| n.low_from(now));
                        let until = woke.filter(|&tick| tick > now).unwrap_or(u64::MAX);
                        let until = until.min(now.saturating_add(IDLE_TICKS));
                        let walker = world.get_mut::<Walker>(entity).expect("found this tick");
                        if walker.goal.is_some() {
                            walker.goal = None;
                        }
                        if walker.moving.is_none() {
                            world
                                .sleep(entity, Some(until))
                                .expect("a worker found this tick");
                        }
                    }
                }
            }
        }
    }

    /// Walks every awake walker, on the job system's threads, and places its transform.
    ///
    /// Awake workers stand at their work for many ticks, so only the transforms that move are
    /// written.
    fn walk(&mut self, world: &mut World, now: u64, default: Entity) {
        let _zone = gg_core::zone!();
        self.placed.clear();
        self.placed
            .extend(self.grids.iter().map(|state| (state.entity, state.placed)));
        let placed = &self.placed;
        let walkers = world.query_mut::<(&mut Walker, Mut<Transform>, Without<Asleep>)>();
        walkers.par_for_each(|(walker, mut transform, ())| {
            walker.walk(now);
            let grid = walker.grid.unwrap_or(default);
            let found = placed.binary_search_by_key(&grid.to_bits(), |(it, _)| it.to_bits());
            if let Ok(at) = found {
                walker.place_in(&placed[at].1, &mut transform);
            }
        });
    }

    /// Serves the waiting searches each grid's budget reaches, in the order the walkers asked,
    /// then of their IDs: the corridors one at a time, as they make the chunks they reach, then
    /// the paths on the job system's threads.
    fn search(&mut self, world: &mut World, default: Entity) {
        let _zone = gg_core::zone!();
        self.waiting.clear();
        for (entity, walker) in world.query::<(Entity, &Walker)>() {
            let Some(asked) = walker.asked else {
                continue;
            };
            let grid = walker.grid.unwrap_or(default);
            let Ok(at) = self
                .grids
                .binary_search_by_key(&grid.to_bits(), |state| state.entity.to_bits())
            else {
                continue;
            };
            let id = world.id(entity).expect("found");
            self.waiting.push((at, asked, id, entity));
        }
        if self.waiting.is_empty() {
            return;
        }
        self.waiting.sort_unstable();
        if self.lows.len() < LOWS {
            self.lows.resize_with(LOWS, Low::default);
            self.pool.warm(search::POOL_ROOM);
        }
        let mut next = 0;
        while next < self.waiting.len() {
            let grid = self.waiting[next].0;
            let run = self.waiting[next..].partition_point(|waiting| waiting.0 == grid);
            let state = &mut self.grids[grid];
            let budget = world
                .get::<PathGrid>(state.entity)
                .map_or(0, |grid| grid.searches) as usize;
            let served = run.min(budget);
            self.counts.waited += (run - served) as u64;
            let taken = &self.waiting[next..next + served];
            next += run;
            if self.requests.len() < served {
                self.requests.resize_with(served, Mutex::default);
            }
            let requests = &mut self.requests[..served];
            let Some(source) = Source::of(
                world,
                state.entity,
                Some(state.width),
                state.footprints.clone(),
            ) else {
                continue;
            };
            for (request, &(.., entity)) in requests.iter_mut().zip(taken) {
                let request = request.get_mut().unwrap_or_else(PoisonError::into_inner);
                let walker = world.get::<Walker>(entity).expect("found");
                request.entity = entity;
                request.ends = [walker.from(), walker.planned.unwrap_or(walker.from())];
                request.touch = walker.planned_touch;
                request.planned = walker.planned.is_some()
                    && self.high.corridor(
                        &mut state.regions,
                        &source,
                        request.ends,
                        request.touch,
                        &mut request.corridor,
                    );
            }
            let used = self.lows.len().min(requests.len());
            let first_left = AtomicUsize::new(0);
            solve(
                requests,
                &first_left,
                &mut self.lows[..used],
                &self.pool,
                &state.regions,
                &source,
            );
            for request in requests.iter_mut() {
                let request = request.get_mut().unwrap_or_else(PoisonError::into_inner);
                self.counts.searched += 1;
                self.counts.found += u64::from(request.found);
                let walker = world.get_mut::<Walker>(request.entity).expect("found");
                walker.take_path(request.found.then_some(&request.runs[..]));
            }
        }
    }
}

/// Finds each request's path over its corridor, `lows` split among the job system's threads.
///
/// Each low takes the next request `next` names until none is left, so a long search holds up only
/// the low that took it.
fn solve(
    requests: &[Mutex<Request>],
    next: &AtomicUsize,
    lows: &mut [Low],
    pool: &BlockPool,
    regions: &Regions,
    source: &Source<'_>,
) {
    if let [low] = lows {
        while let Some(request) = requests.get(next.fetch_add(1, Ordering::Relaxed)) {
            let mut request = request.lock().unwrap_or_else(PoisonError::into_inner);
            let request = &mut *request;
            request.found = request.planned
                && low.path(
                    pool,
                    regions,
                    source,
                    request.ends,
                    request.touch,
                    &request.corridor,
                    &mut request.runs,
                );
        }
        return;
    }
    if lows.is_empty() {
        return;
    }
    let (low, high) = lows.split_at_mut(lows.len() / 2);
    jobs::join(
        || solve(requests, next, low, pool, regions, source),
        || solve(requests, next, high, pool, regions, source),
    );
}

/// One awake worker's tick, on its own: what it asks of the jobs and other workers, if anything.
fn tend(
    entity: Entity,
    worker: &mut Worker,
    walker: &mut Walker,
    board: &Board,
    now: u64,
    default: Entity,
) -> Option<Ask> {
    let Some(job) = worker.job else {
        return Some(Ask::Pick {
            since: worker.idle_since,
            carrying: worker.load > 0,
        });
    };
    let grid = walker.grid.unwrap_or(default);
    let Some(info) = board
        .info(job)
        .filter(|info| !info.done && info.grid == grid)
    else {
        worker.let_go(now);
        walker.goal = None;
        return Some(Ask::LetGo(job));
    };
    if info.claimant != Some(entity) {
        return Some(Ask::Contest(job));
    }
    // A haul's worker goes to its pick-up, then, carrying, to its drop.
    let haul = board.haul(info);
    let carrying = haul.is_some() && worker.load > 0;
    if haul.is_some_and(|ends| !ends.hold(carrying, worker.load_kind)) {
        worker.let_go(now);
        walker.goal = None;
        return Some(Ask::LetGo(job));
    }
    let goal = match haul {
        Some(ends) if carrying => ends.to,
        _ => info.at,
    };
    if walker.goal != Some(goal) || walker.touch != info.touch {
        (walker.goal, walker.touch) = (Some(goal), info.touch);
        return None;
    }
    if walker.stuck {
        worker.let_go(now);
        (worker.skip, worker.skip_until) = (Some(job), now.saturating_add(SKIP_TICKS));
        walker.goal = None;
        return Some(Ask::LetGo(job));
    }
    if walker.arrived {
        if haul.is_some() && !carrying {
            return Some(Ask::PickUp(job));
        }
        worker.worked = worker.worked.saturating_add(1);
        if worker.worked >= info.work {
            return Some(Ask::Done(job));
        }
    }
    None
}

/// Has `worker` claim `job`, and walk there.
fn claim(world: &mut World, worker: Entity, job: Entity) {
    let found = world.get_mut::<Job>(job).expect("an open job");
    found.claimant = Some(worker);
    let (at, touch) = (found.at, found.touch);
    let held = world.get_mut::<Worker>(worker).expect("a worker");
    (held.job, held.worked) = (Some(job), 0);
    let walker = world.get_mut::<Walker>(worker).expect("a worker's walker");
    (walker.goal, walker.touch) = (Some(at), touch);
}

/// Has `worker` let its job go at tick `now`, and stand, putting down what it carries on a tile of
/// its grid, `default`'s for a walker without one.
fn let_go(world: &mut World, worker: Entity, now: u64, default: Entity) {
    if let Some(held) = world.get_mut::<Worker>(worker) {
        held.let_go(now);
    }
    if let Some(walker) = world.get_mut::<Walker>(worker) {
        walker.goal = None;
    }
    haul::put_down(world, worker, default);
}

/// Has `worker` let `job` go at tick `now`, as [`let_go`] does, and `job` forget it.
fn release(world: &mut World, worker: Entity, job: Entity, now: u64, default: Entity) {
    if let Some(found) = world.get_mut::<Job>(job)
        && found.claimant == Some(worker)
    {
        found.claimant = None;
    }
    let_go(world, worker, now, default);
}

/// Has `worker` take its haul `job`'s load at tick `now`, if it still holds the job. It lets the job
/// go if it finds nothing to take. Returns the source stock entity if taking emptied it.
fn pick_up(
    world: &mut World,
    worker: Entity,
    job: Entity,
    now: u64,
    default: Entity,
) -> Option<Entity> {
    if !world
        .get::<Worker>(worker)
        .is_some_and(|w| w.job == Some(job))
    {
        return None;
    }
    match haul::take(world, job) {
        Some(taken) if taken.load.count > 0 => {
            let held = world.get_mut::<Worker>(worker).expect("a worker");
            (held.load, held.load_kind, held.worked) = (taken.load.count, taken.load.kind, 0);
            taken.emptied
        }
        _ => {
            release(world, worker, job, now, default);
            None
        }
    }
}

/// Finishes `job` for `worker` at tick `now`, if it still holds it: a haul's load goes into its
/// destination first. Returns whether it finished and the destination stock if delivery refilled it
/// from empty.
fn done(
    world: &mut World,
    worker: Entity,
    job: Entity,
    now: u64,
    default: Entity,
) -> (bool, Option<Entity>) {
    let held = world
        .get::<Worker>(worker)
        .is_some_and(|w| w.job == Some(job));
    if !held || world.get::<Job>(job).is_none_or(|found| found.done) {
        return (false, None);
    }
    let delivered = haul::deliver(world, worker, job);
    if !delivered.ok {
        release(world, worker, job, now, default);
        return (false, None);
    }
    let found = world.get_mut::<Job>(job).expect("a job found");
    found.times = found.times.saturating_add(1);
    found.done = !found.repeat;
    found.claimant = None;
    let kind = found.kind;
    let_go(world, worker, now, default);
    let held = world.get_mut::<Worker>(worker).expect("a worker");
    held.done = held.done.saturating_add(1);
    if let Some(needs) = world.get_mut::<Needs>(worker) {
        needs.met(kind, now);
    }
    world.happened(Happening::JobDone { job, worker });
    (true, delivered.refilled)
}

/// Settles whose `job` is when `worker` names it and its claimant isn't `worker`: a claimant that
/// holds it and has the lesser ID keeps it, else `worker` takes it and the claimant lets go.
fn contest(world: &mut World, worker: Entity, job: Entity, now: u64, default: Entity) {
    if world
        .get::<Worker>(worker)
        .is_none_or(|w| w.job != Some(job))
    {
        return;
    }
    let Some(found) = world.get::<Job>(job) else {
        return let_go(world, worker, now, default);
    };
    let holder = found.claimant.filter(|&holder| holder != worker);
    let holder = holder.filter(|&holder| held(world, job, Some(holder)));
    if let Some(holder) = holder {
        if world.id(holder) < world.id(worker) {
            return let_go(world, worker, now, default);
        }
        let_go(world, holder, now, default);
    }
    world.get_mut::<Job>(job).expect("alive").claimant = Some(worker);
}

/// What colonies add to [`World`]: the rooms of a [`PathGrid`], whether its tiles connect, and the
/// doors its walkers pass.
///
/// It's implemented only for `World`. The prelude brings it in scope.
pub trait WorldColony: Sealed {
    /// What `tile` of `grid`'s [`PathGrid`] is in: a room, outdoors, a door or a wall. `None` if
    /// `grid` isn't a path grid.
    ///
    /// A room is flooded from the tile's region over the open regions that touch it, up to doors
    /// and blocked tiles, and kept until a change of the tiles reaches it. So asking again costs a
    /// lookup. A flood that passes the grid's `room_most` tiles stops: the tile is outdoors. So
    /// does one that meets an outdoors flood: the answer doesn't hang on what was asked first.
    fn room_at(&mut self, grid: Entity, tile: [i64; 2]) -> Option<RoomAt>;

    /// Puts into `out` the tiles of the room that `tile` of `grid`'s [`PathGrid`] is in, and
    /// returns what `tile` is in, as [`room_at`](Self::room_at) says. `None` if `grid` isn't a
    /// path grid.
    ///
    /// The tiles go chunk by chunk, rows of chunks first, and row by row in each. So they follow
    /// from the tiles alone, as the room does. `out` is left empty for a wall, a door or outdoors.
    fn room_tiles(
        &mut self,
        grid: Entity,
        tile: [i64; 2],
        out: &mut Vec<[i64; 2]>,
    ) -> Option<RoomAt>;

    /// Whether a walker on tile `a` of `grid`'s [`PathGrid`] reaches tile `b`, through doors:
    /// flooded over regions from `a`'s. `None` if `grid` isn't a path grid, either tile is
    /// blocked, or the flood passes 65,536 regions without finding `b`'s.
    fn connected(&mut self, grid: Entity, a: [i64; 2], b: [i64; 2]) -> Option<bool>;

    /// Puts into `out` the doors of `grid`'s [`PathGrid`] that its [`Walker`]s pass: each that a
    /// walker stands on or steps onto, in order of rows, then columns, once each. Empty if `grid`
    /// isn't a path grid.
    ///
    /// A door is open while one passes. Open isn't the world's state: it follows from the walkers,
    /// so every peer, replay and restored world finds it alike. Paths walk doors open or shut, and
    /// [`TileFields`](crate::TileFields) pass heat, gas and liquid through an open one as open ground
    /// does.
    fn doors_passed(&self, grid: Entity, out: &mut Vec<[i64; 2]>);
}

impl WorldColony for World {
    fn room_at(&mut self, grid: Entity, tile: [i64; 2]) -> Option<RoomAt> {
        added(self);
        self.resource_scope(|world, colony: &mut Colony| {
            let at = colony.state(world, grid)?;
            let most = world.get::<PathGrid>(grid)?.room_most;
            let state = &mut colony.grids[at];
            let source = Source::of(world, grid, Some(state.width), state.footprints.clone())?;
            Some(state.rooms.room_at(&mut state.regions, &source, tile, most))
        })
        .flatten()
    }

    fn room_tiles(
        &mut self,
        grid: Entity,
        tile: [i64; 2],
        out: &mut Vec<[i64; 2]>,
    ) -> Option<RoomAt> {
        out.clear();
        added(self);
        self.resource_scope(|world, colony: &mut Colony| {
            let at = colony.state(world, grid)?;
            let most = world.get::<PathGrid>(grid)?.room_most;
            let state = &mut colony.grids[at];
            let source = Source::of(world, grid, Some(state.width), state.footprints.clone())?;
            let regions = &mut state.regions;
            Some(state.rooms.tiles(regions, &source, (tile, most), out))
        })
        .flatten()
    }

    fn connected(&mut self, grid: Entity, a: [i64; 2], b: [i64; 2]) -> Option<bool> {
        added(self);
        self.resource_scope(|world, colony: &mut Colony| {
            let at = colony.state(world, grid)?;
            let state = &mut colony.grids[at];
            let source = Source::of(world, grid, Some(state.width), state.footprints.clone())?;
            let regions = &mut state.regions;
            state.rooms.connected(regions, &source, [a, b], REACH_MOST)
        })
        .flatten()
    }

    fn doors_passed(&self, grid: Entity, out: &mut Vec<[i64; 2]>) {
        out.clear();
        if self.component::<Walker>().is_none() {
            return;
        }
        let Some(default) = first_grid(self) else {
            return;
        };
        // A door's class is its character's: a footprint over a door blocks paths, not opening.
        let Some(source) = Source::of(self, grid, None, TileEdits::default()) else {
            return;
        };
        for walker in self.query::<&Walker>() {
            if walker.grid.unwrap_or(default) != grid {
                continue;
            }
            for tile in [walker.tile, walker.from()] {
                if source.class(tile) == DOOR {
                    out.push(tile);
                }
            }
        }
        out.sort_unstable_by_key(|&[column, row]| (row, column));
        out.dedup();
    }
}

/// Fills the mask beside each chunk of `chunks` with which of its tiles of `grid`'s path grid are
/// outdoors, as [`World::room_at`](WorldColony::room_at) says: a bit a tile, row by row from the
/// least bit. Leaves every mask clear if `grid` isn't a path grid.
///
/// It asks a room of one tile of each region, so a chunk costs its regions' lookups once rooms
/// are kept.
pub(crate) fn outdoors(world: &mut World, grid: Entity, chunks: &mut [(ChunkKey, [u64; 16])]) {
    for (_, mask) in chunks.iter_mut() {
        *mask = [0; 16];
    }
    if world.get::<PathGrid>(grid).is_none() {
        return;
    }
    added(world);
    world.resource_scope(|world, colony: &mut Colony| {
        let Some(at) = colony.state(world, grid) else {
            return;
        };
        let most = world.get::<PathGrid>(grid).map_or(0, |grid| grid.room_most);
        let state = &mut colony.grids[at];
        let Some(source) = Source::of(world, grid, Some(state.width), state.footprints.clone())
        else {
            return;
        };
        let side = SIDE as usize;
        // By region of a chunk: 0 not yet asked, 1 outdoors, 2 not.
        let mut found = [0u8; crate::tile_world::AREA];
        for (key, mask) in chunks.iter_mut() {
            if source.outside(*key) {
                continue;
            }
            let slot = state.regions.made(*key, &source);
            let cells = *state.regions.chunk(slot).cells;
            let [left, top] = chunk_corner(*key);
            found.fill(0);
            for (place, &local) in cells.iter().enumerate() {
                if local == self::regions::NONE {
                    continue;
                }
                let asked = &mut found[usize::from(local)];
                if *asked == 0 {
                    let tile = [left + (place % side) as i64, top + (place / side) as i64];
                    let room = (state.rooms).room_at(&mut state.regions, &source, tile, most);
                    *asked = if room == RoomAt::Outdoors { 1 } else { 2 };
                }
                if *asked == 1 {
                    mask[place / 64] |= 1 << (place % 64);
                }
            }
        }
    });
}

/// Room invalidations accumulated for [`TileFields`](crate::TileFields) since the last drain.
pub(crate) struct RoomChanges {
    /// Process-unique nonzero generation of the grid's [`Rooms`] cache.
    pub(crate) reset: u64,
    /// Whether the buffered chunk list overflowed or tracking just started.
    pub(crate) overflow: bool,
}

/// Drains into `out` the chunks whose rooms were invalidated on `grid` since the last call.
///
/// Returns `None` if `grid` has no [`PathGrid`].
pub(crate) fn take_room_changes(
    world: &mut World,
    grid: Entity,
    out: &mut Vec<ChunkKey>,
) -> Option<RoomChanges> {
    out.clear();
    world.get::<PathGrid>(grid)?;
    added(world);
    world
        .resource_scope(|world, colony: &mut Colony| {
            let at = colony.state(world, grid)?;
            let state = &mut colony.grids[at];
            let reset = state.rooms_reset;
            if !state.track_fields {
                state.track_fields = true;
                state.fields_affected.clear();
                state.fields_overflow = false;
                return Some(RoomChanges {
                    reset,
                    overflow: true,
                });
            }
            let overflow = state.fields_overflow;
            state.fields_overflow = false;
            if !overflow && !state.fields_affected.is_empty() {
                out.extend_from_slice(&state.fields_affected);
                state.fields_affected.clear();
                out.sort_unstable_by_key(|&[x, y]| (y, x));
                out.dedup();
            } else {
                state.fields_affected.clear();
            }
            Some(RoomChanges { reset, overflow })
        })
        .flatten()
}

/// What changed in a tile world's rooms since [`GridRooms::sync`] last ran.
#[doc(hidden)]
#[derive(Debug, PartialEq, Eq)]
pub enum RoomSync<'a> {
    /// No room-affecting change occurred.
    None,
    /// Rooms reset as a whole (new world, legend, generator, or `room_most`).
    All,
    /// Rooms in only these chunks were invalidated.
    Chunks(&'a [ChunkKey]),
}

/// A tile world's regions and rooms, kept apart from the world's [`Colony`]: drawing's, which
/// reads a world it doesn't change, as edited or as it ticks.
///
/// They're made from the tiles as the colony's are, but footprints don't block them. So they're
/// the rooms walls and doors enclose, furniture and all, where
/// [`World::room_at`](WorldColony::room_at)'s flood round solid footprints. Only a tile world's: a
/// tile map's changes are found by change ticks, which drawing doesn't move on.
#[doc(hidden)]
pub struct GridRooms {
    state: GridState,
    most: Option<u32>,
}

/// A grid's rooms as [`GridRooms::asking`] lends them: what's kept, and the tiles they're made from.
#[doc(hidden)]
pub struct RoomsAsked<'a, 'w> {
    rooms: &'a mut Rooms,
    regions: &'a mut Regions,
    source: Source<'w>,
    most: u32,
    /// Scratch for a room's tiles.
    tiles: &'a mut Vec<[i64; 2]>,
}

impl RoomsAsked<'_, '_> {
    /// What `tile` is in, as [`World::room_at`](WorldColony::room_at) says.
    #[doc(hidden)]
    pub fn room_at(&mut self, tile: [i64; 2]) -> RoomAt {
        (self.rooms).room_at(self.regions, &self.source, tile, self.most)
    }

    /// The tiles of the room `tile` is in, as [`World::room_tiles`](WorldColony::room_tiles)
    /// gives them, and what `tile` is in.
    #[doc(hidden)]
    pub fn room_tiles(&mut self, tile: [i64; 2]) -> (RoomAt, &[[i64; 2]]) {
        let at = self.rooms.tiles(
            self.regions,
            &self.source,
            (tile, self.most),
            &mut *self.tiles,
        );
        (at, &self.tiles[..])
    }
}

impl GridRooms {
    /// The rooms of `grid`'s tile world, none made yet.
    #[doc(hidden)]
    pub fn new(grid: Entity) -> Self {
        Self {
            state: GridState {
                reads_footprints: false,
                ..GridState::new(grid)
            },
            most: None,
        }
    }

    /// Brings its regions up to date with `world`'s tiles, forgetting the rooms a change reaches.
    ///
    /// Returns [`RoomSync::None`] if nothing changed, [`RoomSync::All`] on a whole-grid reset
    /// (including `PathGrid::room_most` changes), or [`RoomSync::Chunks`] naming the chunks whose
    /// rooms were invalidated.
    #[doc(hidden)]
    pub fn sync(&mut self, world: &World) -> RoomSync<'_> {
        self.state.regions.next_pass();
        self.state.rooms_affected.clear();
        let prev_reset = self.state.rooms_reset;
        let most = world
            .get::<PathGrid>(self.state.entity)
            .map(|path| path.room_most);
        // A tile world's sync never looks at a tile map, so the change tick needn't move on.
        let _ = self.state.sync(world);
        let most_changed = self.most.is_some_and(|was| Some(was) != most);
        if most_changed {
            self.state.rooms.clear();
            self.state.rooms_reset = next_rooms_reset();
        }
        self.most = most;
        let reset = self.state.all || self.state.rooms_reset != prev_reset;
        self.state.changed.clear();
        self.state.all = false;
        if reset {
            self.state.rooms_affected.clear();
            return RoomSync::All;
        }
        if self.state.rooms_affected.is_empty() {
            return RoomSync::None;
        }
        self.state
            .rooms_affected
            .sort_unstable_by_key(|&[x, y]| (y, x));
        self.state.rooms_affected.dedup();
        RoomSync::Chunks(&self.state.rooms_affected)
    }

    /// Lends its rooms, made from `world`'s tiles, with `tiles` as scratch for a room's: `None`
    /// unless its grid is a path grid on a tile world.
    #[doc(hidden)]
    pub fn asking<'a, 'w>(
        &'a mut self,
        world: &'w World,
        tiles: &'a mut Vec<[i64; 2]>,
    ) -> Option<RoomsAsked<'a, 'w>> {
        let grid = self.state.entity;
        world.get::<TileWorld>(grid)?;
        let most = world.get::<PathGrid>(grid)?.room_most;
        let state = &mut self.state;
        let source = Source::of(world, grid, None, state.footprints.clone())?;
        Some(RoomsAsked {
            rooms: &mut state.rooms,
            regions: &mut state.regions,
            source,
            most,
            tiles,
        })
    }

    /// Drops the chunks of regions least lately used past `most`, but those this pass used.
    #[doc(hidden)]
    pub fn trim(&mut self, most: usize) {
        self.state.regions.trim(most);
    }
}
