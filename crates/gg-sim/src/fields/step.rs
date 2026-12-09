//! The fields' step: what wakes, the matter of the chunks stepped and those beside them, and the
//! flows.

use std::collections::HashMap;

use super::cells::{FIELDS, FieldCells, Seen, order};
use super::{FieldSource, MOST, Matter, TileFields, UNIT};
use crate::colony::grid::decks_of;
use crate::ecs::Measure;
use crate::tile_gen::{Generator, Maker, mix};
use crate::tile_map::Lookup;
use crate::tile_world::{AREA, ChunkKey, SIDE, TileWorld, chunk_corner, chunk_of, made_by, maker};
use crate::{Entity, EntityId, Machine, Parent, PathGrid, Transform, World, WorldColony};

/// Gas's place among a chunk's fields. Temperature's is 0.
const GAS: usize = 1;

/// A share of open ground, in 256ths: an open door's, for heat and gas alike.
const OPEN: u16 = 256;

/// Each tile's shares of a chunk, heat's then gas's, in 256ths.
type Shares = [[u16; AREA]; FIELDS];

/// Open ground's heat capacity, in 16ths.
const GROUND: u16 = 16;

/// The most chunks of matter a grid keeps beside those a step needs.
const GROUNDS_KEPT: usize = 1024;

/// A side's flow is its conductance, in 65,536ths, times the difference.
const FLOW_ONE: i64 = 65_536;

/// A tile's matter as a step reads it: its shares of heat and gas in 256ths, and its heat
/// capacity in 16ths.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Packed {
    pub(crate) shares: [u16; FIELDS],
    pub(crate) capacity: u16,
    pub(crate) door: bool,
}

/// `matter` packed, of a door or not. A share that isn't a number is 0, and a capacity 1.
fn pack(matter: &Matter, door: bool) -> Packed {
    // `as` makes NaN 0, alike on every platform.
    let share = |share: f32| (share.clamp(0.0, 1.0) * 256.0).round() as u16;
    let capacity = (matter.capacity.clamp(1.0, 64.0) * 16.0).round() as u16;
    Packed {
        shares: [share(matter.conducts), share(matter.breathes)],
        capacity: capacity.max(GROUND),
        door,
    }
}

/// The matter of each character of a tile world, as its fields read it.
pub(crate) struct Table<'w> {
    /// The ASCII characters'.
    ascii: [Packed; 128],
    matter: &'w [Matter],
    lookup: Lookup<'w>,
    doors: &'w str,
}

impl<'w> Table<'w> {
    /// The matter of a legend `lookup` reads, `matter` naming some, of a path grid's `doors`.
    pub(crate) fn new(matter: &'w [Matter], lookup: Lookup<'w>, doors: &'w str) -> Self {
        let mut table = Self {
            ascii: [Packed::default(); 128],
            matter,
            lookup,
            doors,
        };
        for byte in 0..128u8 {
            table.ascii[usize::from(byte)] = table.slow(char::from(byte));
        }
        table
    }

    fn slow(&self, symbol: char) -> Packed {
        Self::one(self.matter, &self.lookup, self.doors, symbol)
    }

    /// `symbol`'s matter, of a legend `lookup` reads, `matter` naming some, of a path grid's
    /// `doors`, without a table.
    pub(crate) fn one(matter: &[Matter], lookup: &Lookup<'_>, doors: &str, symbol: char) -> Packed {
        let solid = lookup.solid(symbol);
        let door = !solid && doors.contains(symbol);
        if let Some(named) = (matter.iter()).find(|matter| matter.over.contains(symbol)) {
            return pack(named, door);
        }
        match (solid, door) {
            (true, _) => pack(&Matter::WALL, door),
            (false, true) => pack(&Matter::DOOR, door),
            (false, false) => pack(&Matter::GROUND, door),
        }
    }

    /// `symbol`'s matter.
    pub(crate) fn of(&self, symbol: char) -> Packed {
        match symbol.is_ascii() {
            true => self.ascii[symbol as usize],
            false => self.slow(symbol),
        }
    }
}

/// A chunk's matter, and which of its tiles are outdoors, made from its tiles and kept while they
/// stay.
struct Ground {
    /// Each tile's shares, as a shut door's.
    shares: Shares,
    capacity: [u16; AREA],
    /// A bit a door tile, row by row from the least bit.
    door: [u64; 16],
    /// A bit an outdoor tile.
    outdoors: [u64; 16],
    /// The digest of what its matter was made from ([`made_of`]): 0 for none.
    made: u64,
    /// What rooms its outdoors was found by: 0 for none.
    rooms: u64,
    /// The last pass that read it.
    used: u64,
}

impl Ground {
    fn new() -> Box<Self> {
        Box::new(Self {
            shares: [[0; AREA]; FIELDS],
            capacity: [GROUND; AREA],
            door: [0; 16],
            outdoors: [0; 16],
            made: 0,
            rooms: 0,
            used: 0,
        })
    }
}

/// Whether bit `place` of `bits` is set.
fn bit(bits: &[u64; 16], place: usize) -> bool {
    bits[place / 64] >> (place % 64) & 1 == 1
}

/// What the fields keep of a grid: its chunks' matter.
struct GridFields {
    entity: Entity,
    /// Looked up, never iterated in an order that matters.
    grounds: HashMap<ChunkKey, Box<Ground>>,
}

/// What the world's fields keep between ticks: each grid's chunks' matter, which tiles of them are
/// outdoors, and the steps' memory. A [`Resource`](crate::Resource) that
/// [`step_fields`](crate::step_fields) adds.
///
/// Nothing in it is the world's state: it's made again from the tiles. So its copy is empty, a
/// snapshot pays nothing for it, and a restored world or a joiner makes afresh what it needs.
#[derive(Default)]
pub struct Fields {
    serial: u64,
    /// Each grid's, in the order they were met.
    grids: Vec<GridFields>,
    /// Steps since it was made.
    pass: u64,
    scratch: Scratch,
}

/// Empty, as nothing kept is the world's state.
impl Clone for Fields {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Measure for Fields {
    fn bytes(&self) -> usize {
        let grounds = self.grids.iter().map(|grid| {
            let each = size_of::<Ground>() + size_of::<(ChunkKey, Box<Ground>)>() + 1;
            grid.grounds.capacity() * each
        });
        let scratch = &self.scratch;
        let buffers = (scratch.values.capacity() + scratch.open.capacity())
            * size_of::<[[i32; AREA]; FIELDS]>();
        grounds.sum::<usize>() + buffers + scratch.potentials.capacity() * 4
    }
}

/// A step's memory, kept so steady ticks don't allocate.
#[derive(Default)]
struct Scratch {
    grids: Vec<(EntityId, Entity)>,
    /// The doors walkers pass, in order.
    doors: Vec<[i64; 2]>,
    /// Chunks whose tiles or doors changed.
    changed: Vec<ChunkKey>,
    /// The chunks this step steps, in order, and those beside them too.
    stepping: Vec<ChunkKey>,
    near: Vec<ChunkKey>,
    /// Sources: chunk, place and what each adds a tick, in order of chunks.
    sources: Vec<(ChunkKey, u16, [i32; FIELDS])>,
    /// Chunks to find outdoors in, and what was found.
    masks: Vec<(ChunkKey, [u64; 16])>,
    /// Each chunk stepped's values after the step, and whether any changed.
    values: Vec<Box<[[i32; AREA]; FIELDS]>>,
    moved: Vec<bool>,
    /// A chunk's potentials, of one field.
    potentials: Vec<i32>,
    /// Shares of chunks with an open door: the chunk, then its shares opened.
    opened: Vec<ChunkKey>,
    open: Vec<Box<Shares>>,
    /// Chunks a changed edge wakes.
    woken: Vec<ChunkKey>,
    /// Grounds to let go: when last read, and the chunk.
    trim: Vec<(u64, (i32, i32))>,
}

/// The chunks beside `key` along its edges: left, right, up and down. `None` past `i32`'s chunks.
fn sides([x, y]: ChunkKey) -> [Option<ChunkKey>; 4] {
    [
        x.checked_sub(1).map(|x| [x, y]),
        x.checked_add(1).map(|x| [x, y]),
        y.checked_sub(1).map(|y| [x, y]),
        y.checked_add(1).map(|y| [x, y]),
    ]
}

/// The sides of its chunk tile `place` is on, as [`sides`] numbers them.
fn edges_of(place: usize) -> impl Iterator<Item = usize> {
    let side = SIDE as usize;
    let (column, row) = (place % side, place / side);
    [column == 0, column == side - 1, row == 0, row == side - 1]
        .into_iter()
        .enumerate()
        .filter_map(|(at, on)| on.then_some(at))
}

/// A tile's temperature in degrees: `ambient` and its heat `value` over its `capacity`, in 16ths.
pub(crate) fn degrees(ambient: f32, value: i32, capacity: u16) -> f64 {
    f64::from(ambient) + f64::from(value) * 16.0 / f64::from(capacity) / UNIT
}

/// What a field flows by at a tile holding `value`, of heat `capacity` in 16ths: its temperature
/// past ambient's, in 256ths, rounded toward 0.
fn potential(value: i32, capacity: u16) -> i32 {
    match capacity {
        GROUND => value,
        _ => (i64::from(value) * i64::from(GROUND) / i64::from(capacity)) as i32,
    }
}

/// The conductance of a side between tiles of shares `a` and `b`, in 65,536ths, at a field's
/// `rate`, in 65,536ths too.
fn conductance(rate: i64, a: u16, b: u16) -> i64 {
    (rate * i64::from(a.min(b))) >> 8
}

/// What crosses a side of conductance `k` into a tile of potential `to` from one of `from`,
/// rounded toward 0. So the flow out of one tile is the flow into the other.
fn flow(k: i64, to: i32, from: i32) -> i32 {
    (k * (i64::from(from) - i64::from(to)) / FLOW_ONE) as i32
}

/// A share of a field's rule, in 65,536ths, rounded down.
fn share(share: f32, most: f32) -> i64 {
    (share.clamp(0.0, most) * FLOW_ONE as f32) as i64
}

/// Sets field `field` at place `place` of chunk `key` of `cells` to `value`, bounded, waking its
/// chunk and the chunk across each edge it's on. Returns whether it changed.
pub(crate) fn put(
    cells: &mut FieldCells,
    field: usize,
    key: ChunkKey,
    place: u16,
    value: i64,
) -> bool {
    let least = if field == GAS { 0 } else { -MOST };
    let value = value.clamp(i64::from(least), i64::from(MOST)) as i32;
    if cells.value(field, key, place) == value {
        return false;
    }
    cells.change(key, |fields| fields[field][usize::from(place)] = value);
    cells.wake(key);
    let sides = sides(key);
    for edge in edges_of(usize::from(place)) {
        if let Some(across) = sides[edge] {
            cells.wake(across);
        }
    }
    true
}

/// A digest of what reads `grid`'s tiles as matter: its legend, its path grid's doors and rooms'
/// size, its generator, and its fields' matter and rules. Another wakes every chunk.
fn shape_of(world: &World, grid: Entity, fields: &TileFields, tiles: &TileWorld) -> u64 {
    let mut state = mix(0x5ade_f1e1 ^ made_by(Generator::of(world, grid)));
    let mut add = |word: u64| state = mix(state ^ word);
    for tile in &tiles.legend {
        tile.symbol
            .chars()
            .for_each(|symbol| add(u64::from(u32::from(symbol))));
        add(u64::from(tile.solid) ^ 0x100);
    }
    if let Some(path) = world.get::<PathGrid>(grid) {
        path.doors
            .chars()
            .for_each(|symbol| add(u64::from(u32::from(symbol)) ^ 0x200));
        add(u64::from(path.room_most) ^ 0x300);
    }
    for matter in &fields.matter {
        matter
            .over
            .chars()
            .for_each(|symbol| add(u64::from(u32::from(symbol)) ^ 0x400));
        for share in [matter.conducts, matter.breathes, matter.capacity] {
            add(u64::from(share.to_bits()) ^ 0x500);
        }
    }
    for rule in [fields.temperature, fields.gas] {
        add(u64::from(rule.rate.to_bits()) ^ 0x600);
        add(u64::from(rule.vents.to_bits()) ^ 0x700);
    }
    state
}

/// A digest of what `grid`'s rooms are flooded from, beside its `shape`: every tile changed, its
/// footprints and its decks. Another finds outdoors again.
fn rooms_of(world: &World, grid: Entity, tiles: &TileWorld, shape: u64) -> u64 {
    let decks = decks_of(world, grid).map_or(0, |decks| decks.edits.whole_digest());
    let footprints = crate::footprint::digest_on(world, grid);
    mix(shape ^ tiles.edits.whole_digest()) ^ mix(footprints ^ 0xf007) ^ mix(decks ^ 0xdec5)
}

/// What chunk `key`'s matter is made from, beside the `shape`: its tiles changed.
fn made_of(tiles: &TileWorld, key: ChunkKey, shape: u64) -> u64 {
    let [x, y] = key.map(|it| u64::from(it as u32));
    mix(shape ^ mix(x << 32 | y) ^ tiles.edits.digest_of(key)) | 1
}

/// Makes `ground`'s matter from chunk `key`'s tiles, read by `table`. `bytes` is scratch.
fn make(
    ground: &mut Ground,
    (table, tiles, maker): (&Table<'_>, &TileWorld, Option<&Maker>),
    key: ChunkKey,
    bytes: &mut [u8; AREA],
) {
    let [left, top] = chunk_corner(key);
    if let Some(maker) = maker {
        maker.square([left, top], SIDE as usize, bytes);
    }
    let mut edits = tiles.edits.chunk(key).iter().peekable();
    ground.door = [0; 16];
    for place in 0..AREA {
        let symbol = match edits.next_if(|&&(at, _)| usize::from(at) == place) {
            Some(&(_, symbol)) => symbol,
            None => maker.map_or(' ', |maker| maker.symbol_of(bytes[place])),
        };
        let packed = table.of(symbol);
        for (shares, share) in ground.shares.iter_mut().zip(packed.shares) {
            shares[place] = share;
        }
        ground.capacity[place] = packed.capacity;
        if packed.door {
            ground.door[place / 64] |= 1 << (place % 64);
        }
    }
}

/// The sources on `grid` at tick `now`, into `out`: each one's chunk, place and what it adds a
/// tick, in order of chunks, then places. A source on a machine adds only while it crafts.
fn sources_of(
    world: &World,
    grid: Entity,
    now: u64,
    out: &mut Vec<(ChunkKey, u16, [i32; FIELDS])>,
) {
    out.clear();
    if world.component::<FieldSource>().is_none() {
        return;
    }
    let sources = world.query::<(Entity, &FieldSource, &Parent, &Transform)>();
    for (entity, source, parent, transform) in sources {
        if parent.0 != grid {
            continue;
        }
        let crafting = world
            .get::<Machine>(entity)
            .is_none_or(|machine| machine.done_at.is_some_and(|done| done > now));
        let at = transform.translation;
        let tile = TileWorld::tile_at(gg_core::math::DVec2::new(at.x, at.y));
        let Some((key, place)) = tile.and_then(chunk_of) else {
            continue;
        };
        if crafting {
            out.push((key, place, source.per_tick()));
        }
    }
    out.sort_unstable_by_key(|&(key, place, _)| (order(&key), place));
}

impl Fields {
    pub(super) fn step(&mut self, world: &mut World, now: u64) {
        if self.serial != world.serial() {
            self.grids.clear();
            self.serial = world.serial();
        }
        self.pass += 1;
        let mut grids = std::mem::take(&mut self.scratch.grids);
        grids.clear();
        let found = world.query::<(Entity, &TileFields, &TileWorld)>();
        grids.extend(found.filter_map(|(entity, ..)| Some((world.id(entity)?, entity))));
        grids.sort_unstable();
        (self.grids).retain(|kept| grids.iter().any(|&(_, entity)| entity == kept.entity));
        for &(_, grid) in &grids {
            self.step_grid(world, grid, now);
        }
        self.scratch.grids = grids;
    }

    /// The place of `grid`'s, made if it has none.
    fn grid_at(&mut self, grid: Entity) -> usize {
        match self.grids.iter().position(|kept| kept.entity == grid) {
            Some(at) => at,
            None => {
                self.grids.push(GridFields {
                    entity: grid,
                    grounds: HashMap::new(),
                });
                self.grids.len() - 1
            }
        }
    }

    fn step_grid(&mut self, world: &mut World, grid: Entity, now: u64) {
        let at = self.grid_at(grid);
        let pass = self.pass;
        let Self { grids, scratch, .. } = self;
        let grounds = &mut grids[at].grounds;
        // What wakes: chunks whose tiles or doors changed, and the chunks beside them, sources'
        // chunks, and chunks whose outdoors changed.
        world.doors_passed(grid, &mut scratch.doors);
        let fields = world.get::<TileFields>(grid).expect("queried");
        let tiles = world.get::<TileWorld>(grid).expect("queried");
        let shape = shape_of(world, grid, fields, tiles);
        let rooms = rooms_of(world, grid, tiles, shape);
        sources_of(world, grid, now, &mut scratch.sources);
        let cells = &fields.cells;
        scratch.changed.clear();
        scratch.stepping.clear();
        scratch.stepping.extend_from_slice(&cells.awake);
        let (fresh, same) = match &cells.seen {
            Some(seen) if seen.shape == shape => {
                tiles.edits.changed_from(&seen.edits, &mut scratch.changed);
                doors_changed(&seen.doors, &scratch.doors, &mut scratch.changed);
                let same = scratch.changed.is_empty() && seen.rooms == rooms;
                (false, same)
            }
            _ => (true, false),
        };
        let reached = |key: ChunkKey| {
            cells.has(key) || sides(key).into_iter().flatten().any(|key| cells.has(key))
        };
        if fresh {
            // Every chunk, and those beside: a chunk let go beside one held may be due a flow.
            for key in cells.keys() {
                scratch.stepping.push(key);
                scratch.stepping.extend(sides(key).into_iter().flatten());
            }
        } else {
            for index in 0..scratch.changed.len() {
                let key = scratch.changed[index];
                let around = std::iter::once(Some(key)).chain(sides(key)).flatten();
                scratch.stepping.extend(around.filter(|&key| reached(key)));
            }
        }
        scratch
            .stepping
            .extend(scratch.sources.iter().map(|&(key, ..)| key));
        scratch.masks.clear();
        if !fresh && cells.seen.as_ref().is_some_and(|seen| seen.rooms != rooms) {
            // Rooms changed: each chunk held is found outdoors again, and wakes if it changed.
            scratch.masks.extend(cells.keys().map(|key| (key, [0; 16])));
        }
        let seen_rooms = cells.seen.as_ref().map_or(0, |seen| seen.rooms);
        let edits = tiles.edits.clone();
        let quiet = same && scratch.stepping.is_empty();
        if quiet {
            return;
        }
        if !scratch.masks.is_empty() {
            crate::colony::outdoors(world, grid, &mut scratch.masks);
            for &(key, mask) in &scratch.masks {
                let ground = grounds.entry(key).or_insert_with(Ground::new);
                if ground.rooms != seen_rooms || ground.outdoors != mask {
                    scratch.stepping.push(key);
                }
                (ground.outdoors, ground.rooms) = (mask, rooms);
            }
        }
        scratch.stepping.sort_unstable_by_key(order);
        scratch.stepping.dedup();
        scratch.near.clear();
        for &key in &scratch.stepping {
            scratch.near.push(key);
            scratch.near.extend(sides(key).into_iter().flatten());
        }
        scratch.near.sort_unstable_by_key(order);
        scratch.near.dedup();
        // Each chunk stepped and beside, its matter made from its tiles where they changed.
        let fields = world.get::<TileFields>(grid).expect("queried");
        let tiles = world.get::<TileWorld>(grid).expect("queried");
        let doors = world.get::<PathGrid>(grid).map_or("", |grid| &grid.doors);
        let mut made: Option<(Table<'_>, Option<Maker>)> = None;
        let mut bytes = [0u8; AREA];
        for &key in &scratch.near {
            let ground = grounds.entry(key).or_insert_with(Ground::new);
            ground.used = pass;
            let stamp = made_of(tiles, key, shape);
            if ground.made == stamp {
                continue;
            }
            let (table, maker) = made.get_or_insert_with(|| {
                let table = Table::new(&fields.matter, Lookup::new(&tiles.legend), doors);
                (table, maker(Generator::of(world, grid)))
            });
            make(ground, (table, tiles, maker.as_ref()), key, &mut bytes);
            ground.made = stamp;
        }
        drop(made);
        // Outdoors, where rooms changed since it was found.
        scratch.masks.clear();
        let unknown = scratch
            .stepping
            .iter()
            .filter(|key| grounds[*key].rooms != rooms);
        scratch.masks.extend(unknown.map(|&key| (key, [0; 16])));
        if !scratch.masks.is_empty() {
            crate::colony::outdoors(world, grid, &mut scratch.masks);
            for &(key, mask) in &scratch.masks {
                let ground = grounds.get_mut(&key).expect("made");
                (ground.outdoors, ground.rooms) = (mask, rooms);
            }
        }
        let fields = world.get::<TileFields>(grid).expect("queried");
        open_doors(scratch, grounds);
        flows(scratch, grounds, fields);
        // The values changed, and the chunks they wake.
        let fields = world.get_mut::<TileFields>(grid).expect("queried");
        let cells = &mut fields.cells;
        cells.awake.clear();
        for (index, &key) in scratch.stepping.iter().enumerate() {
            if !scratch.moved[index] {
                continue;
            }
            let values = &scratch.values[index];
            cells.change(key, |fields| *fields = **values);
            cells.awake.push(key);
        }
        cells.awake.extend_from_slice(&scratch.woken);
        cells.awake.sort_unstable_by_key(order);
        cells.awake.dedup();
        for &key in &scratch.stepping {
            if cells
                .awake
                .binary_search_by_key(&order(&key), order)
                .is_err()
            {
                cells.let_go_if_zero(key);
            }
        }
        match &mut cells.seen {
            Some(seen) => {
                (seen.edits, seen.shape, seen.rooms) = (edits, shape, rooms);
                seen.doors.clone_from(&scratch.doors);
            }
            None => {
                cells.seen = Some(Seen {
                    edits,
                    shape,
                    rooms,
                    doors: scratch.doors.clone(),
                });
            }
        }
        trim(grounds, scratch, pass);
    }
}

/// Pushes onto `out` the chunk of each door in one of `was` and `now` and not the other, both in
/// order of rows, then columns.
fn doors_changed(was: &[[i64; 2]], now: &[[i64; 2]], out: &mut Vec<ChunkKey>) {
    let (mut a, mut b) = (was.iter().peekable(), now.iter().peekable());
    let by = |&[column, row]: &[i64; 2]| (row, column);
    loop {
        let door = match (a.peek(), b.peek()) {
            (None, None) => break,
            (Some(&&door), None) => {
                a.next();
                door
            }
            (None, Some(&&door)) => {
                b.next();
                door
            }
            (Some(&&x), Some(&&y)) => match by(&x).cmp(&by(&y)) {
                std::cmp::Ordering::Less => {
                    a.next();
                    x
                }
                std::cmp::Ordering::Greater => {
                    b.next();
                    y
                }
                std::cmp::Ordering::Equal => {
                    a.next();
                    b.next();
                    continue;
                }
            },
        };
        out.extend(chunk_of(door).map(|(key, _)| key));
    }
}

/// Opens the doors walkers pass among the chunks near the step: each such chunk's shares, copied,
/// with its open doors' at open ground's.
fn open_doors(scratch: &mut Scratch, grounds: &HashMap<ChunkKey, Box<Ground>>) {
    scratch.opened.clear();
    for &door in &scratch.doors {
        let Some((key, place)) = chunk_of(door) else {
            continue;
        };
        let place = usize::from(place);
        let Some(ground) = grounds.get(&key) else {
            continue;
        };
        if scratch
            .near
            .binary_search_by_key(&order(&key), order)
            .is_err()
            || !bit(&ground.door, place)
        {
            continue;
        }
        let at = match scratch.opened.iter().position(|&opened| opened == key) {
            Some(at) => at,
            None => {
                let at = scratch.opened.len();
                if scratch.open.len() == at {
                    scratch.open.push(Box::new([[0; AREA]; FIELDS]));
                }
                *scratch.open[at] = ground.shares;
                scratch.opened.push(key);
                at
            }
        };
        for shares in scratch.open[at].iter_mut() {
            shares[place] = OPEN;
        }
    }
}

/// The shares of chunk `key`'s tiles, of field `field`, with its open doors open.
fn shares_of<'a>(
    key: ChunkKey,
    field: usize,
    (opened, open): (&[ChunkKey], &'a [Box<Shares>]),
    ground: &'a Ground,
) -> &'a [u16; AREA] {
    match opened.iter().position(|&opened| opened == key) {
        Some(at) => &open[at][field],
        None => &ground.shares[field],
    }
}

/// Each chunk stepping's values after this tick's flows, into `scratch.values`, whether any moved
/// into `scratch.moved`, and the chunks across each edge a value moved on into `scratch.woken`.
fn flows(scratch: &mut Scratch, grounds: &HashMap<ChunkKey, Box<Ground>>, fields: &TileFields) {
    let rules = [fields.temperature, fields.gas];
    let rates = rules.map(|rule| share(rule.rate, 0.15));
    let vents = rules.map(|rule| share(rule.vents, 0.25));
    let cells = &fields.cells;
    let side = SIDE as usize;
    scratch.moved.clear();
    scratch.woken.clear();
    scratch.potentials.resize(AREA, 0);
    while scratch.values.len() < scratch.stepping.len() {
        scratch.values.push(Box::new([[0; AREA]; FIELDS]));
    }
    let doors = (&scratch.opened[..], &scratch.open[..]);
    for (index, &key) in scratch.stepping.iter().enumerate() {
        let ground = &grounds[&key];
        let here = cells.get(key).map(|values| &values.fields);
        let across = sides(key).map(|key| {
            let key = key?;
            Some((
                key,
                cells.get(key).map(|values| &values.fields),
                &*grounds[&key],
            ))
        });
        let sources = &scratch.sources;
        let from = sources.partition_point(|&(at, ..)| order(&at) < order(&key));
        let sources = sources[from..].iter().take_while(|&&(at, ..)| at == key);
        let out = &mut scratch.values[index];
        let mut moved = false;
        for field in 0..FIELDS {
            let capacity = |ground: &Ground, place: usize| match field {
                0 => ground.capacity[place],
                _ => GROUND,
            };
            let value = |values: Option<&[[i32; AREA]; FIELDS]>, place: usize| {
                values.map_or(0, |values| values[field][place])
            };
            let shares = shares_of(key, field, doors, ground);
            let potentials = &mut scratch.potentials;
            for (place, potential) in potentials.iter_mut().enumerate() {
                *potential = self::potential(value(here, place), capacity(ground, place));
            }
            let delta = &mut out[field];
            delta.fill(0);
            // A bit a tile that something crossed into or out of.
            let mut crossed = [0u64; 16];
            let mut cross = |place: usize| crossed[place / 64] |= 1 << (place % 64);
            let rate = rates[field];
            // Sides within the chunk, each once: what leaves one tile enters the other.
            for row in 0..side {
                for column in 0..side {
                    let a = row * side + column;
                    for b in [a + 1, a + side] {
                        if (b == a + 1 && column + 1 == side) || b >= AREA {
                            continue;
                        }
                        let k = conductance(rate, shares[a], shares[b]);
                        if k == 0 {
                            continue;
                        }
                        let moving = flow(k, potentials[a], potentials[b]);
                        if moving != 0 {
                            delta[a] = delta[a].saturating_add(moving);
                            delta[b] = delta[b].saturating_sub(moving);
                            cross(a);
                            cross(b);
                        }
                    }
                }
            }
            // Sides across the chunk's edges, this chunk's half: the chunk across steps too, or
            // asleep, would take nothing from them.
            for (edge, across) in across.iter().enumerate() {
                let Some((other, values, beyond)) = *across else {
                    continue;
                };
                let theirs = shares_of(other, field, doors, beyond);
                for at in 0..side {
                    let (a, b) = match edge {
                        0 => (at * side, at * side + side - 1),
                        1 => (at * side + side - 1, at * side),
                        2 => (at, (side - 1) * side + at),
                        _ => ((side - 1) * side + at, at),
                    };
                    let k = conductance(rate, shares[a], theirs[b]);
                    if k == 0 {
                        continue;
                    }
                    let there = self::potential(value(values, b), capacity(beyond, b));
                    let moving = flow(k, potentials[a], there);
                    if moving != 0 {
                        delta[a] = delta[a].saturating_add(moving);
                        cross(a);
                    }
                }
            }
            for &(_, place, adds) in sources.clone() {
                let place = usize::from(place);
                delta[place] = delta[place].saturating_add(adds[field]);
                cross(place);
            }
            // Outdoors: a share of each tile's value leaves, and a value too small to lose a
            // unit, which nothing crossed into or out of, is none.
            let vent = vents[field];
            let least = if field == GAS { 0 } else { -MOST };
            for (place, slot) in delta.iter_mut().enumerate() {
                let was = value(here, place);
                let outdoors = vent != 0 && bit(&ground.outdoors, place);
                let mut now = i64::from(was) + i64::from(*slot);
                if outdoors {
                    now -= vent * i64::from(was) / FLOW_ONE;
                }
                let mut now = now.clamp(i64::from(least), i64::from(MOST)) as i32;
                if outdoors && vent * i64::from(was) / FLOW_ONE == 0 && !bit(&crossed, place) {
                    now = 0;
                }
                *slot = now;
                if now != was {
                    moved = true;
                    let sides = sides(key);
                    for edge in edges_of(place) {
                        scratch.woken.extend(sides[edge]);
                    }
                }
            }
        }
        scratch.moved.push(moved);
    }
}

/// Lets go of `grounds` no step read lately, past those this step read and
/// [`GROUNDS_KEPT`] more.
fn trim(grounds: &mut HashMap<ChunkKey, Box<Ground>>, scratch: &mut Scratch, pass: u64) {
    let most = GROUNDS_KEPT + scratch.near.len();
    if grounds.len() <= most {
        return;
    }
    scratch.trim.clear();
    let old = grounds.iter().filter(|(_, ground)| ground.used != pass);
    scratch
        .trim
        .extend(old.map(|(key, ground)| (ground.used, order(key))));
    scratch.trim.sort_unstable();
    let over = grounds.len() - most;
    for &(_, (y, x)) in scratch.trim.iter().take(over) {
        grounds.remove(&[x, y]);
    }
}

pub(super) fn step_fields(world: &mut World, now: u64) {
    if world.component::<TileFields>().is_none() || world.query::<&TileFields>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    if world.resource::<Fields>().is_none() {
        world.insert_resource(Fields::default());
        world.measure_resource::<Fields>();
    }
    world.resource_scope(|world, fields: &mut Fields| fields.step(world, now));
}
