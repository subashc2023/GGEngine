//! The fields' step: what wakes, the matter of the chunks stepped and those beside them, the
//! fires and the flows.

use std::collections::HashMap;

use super::cells::{FIELDS, FieldCells, Seen, order};
use super::{FieldSource, FireRule, MOST, Matter, TileFields, Trades, UNIT};
use crate::colony::grid::{DOOR, Source, decks_of};
use crate::colony::{GridRooms, RoomSync};
use crate::ecs::Measure;
use crate::tile_gen::{Generator, Maker, mix};
use crate::tile_map::Lookup;
use crate::tile_world::{
    AREA, ChunkKey, SIDE, TileEdits, TileWorld, chunk_corner, chunk_of, made_by, maker,
};
use crate::{
    Data, Entity, EntityId, Machine, Parent, PathGrid, Slope, Sprite, Stands, Transform, World,
    WorldColony,
};

/// Temperature's place among a chunk's fields.
const TEMPERATURE: usize = 0;

/// Gas's place among a chunk's fields.
const GAS: usize = 1;

/// Liquid's place among a chunk's fields.
const LIQUID: usize = 2;

/// Fire's place among a chunk's fields.
const FIRE: usize = 3;

/// How many of a chunk's fields flow: the first three. Fire stays where it burns.
pub(crate) const FLOWS: usize = 3;

/// A share of open ground, in 256ths: an open door's, for every flowing field.
const OPEN: u16 = 256;

/// Each tile's shares of a chunk, for each flowing field, in 256ths.
type Shares = [[u16; AREA]; FLOWS];

/// A unit's parts: heat, gas and fuel are kept in 256ths.
const PARTS: i64 = 256;

/// A level of ground's height, in liquid's parts: liquid is kept in 65,536ths of a level, so a pool
/// levels to within a few of them.
const LEVEL: i32 = 1 << 16;

/// The liquid a tile keeps, which no side takes: a 256th of a level, as surface tension holds a
/// spill's edge. So a spill on flat ground stops spreading once its edge is that thin.
const FILM: i32 = 1 << 8;

/// Maximum residual liquid depth through which fire still burns (and boils off): twice [`FILM`].
const DRY_FILM: i32 = FILM * 2;

/// Temperature above which radiative heat loss applies, in 256ths of a degree (250°C).
const RADIATE_AT: i64 = 250 * PARTS;

/// Right-shift applied to `over * over` for per-tick radiative heat loss.
const RADIATE_SHIFT: u32 = 20;

/// Open ground's heat capacity, in 16ths.
const GROUND: u16 = 16;

/// The most chunks of matter a grid keeps beside those a step needs.
const GROUNDS_KEPT: usize = 1024;

/// A side's flow is its conductance, in 65,536ths, times the difference.
const FLOW_ONE: i64 = 65_536;

/// A tile's matter as a step reads it: its shares of heat, gas and liquid in 256ths, its heat
/// capacity in 16ths, and which matter names it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Packed {
    pub(crate) shares: [u16; FLOWS],
    pub(crate) capacity: u16,
    pub(crate) door: bool,
    /// Its place among the matter, plus 1: 0 for matter none names, which doesn't burn.
    pub(crate) burns: u16,
}

/// `matter` packed, of a door or not, `burns` its place among the matter plus 1. A share that
/// isn't a number is 0, and a capacity 1.
fn pack(matter: &Matter, door: bool, burns: u16) -> Packed {
    // `as` makes NaN 0, alike on every platform.
    let share = |share: f32| (share.clamp(0.0, 1.0) * 256.0).round() as u16;
    let capacity = (matter.capacity.clamp(1.0, 64.0) * 16.0).round() as u16;
    Packed {
        shares: [
            share(matter.conducts),
            share(matter.breathes),
            share(matter.floods),
        ],
        capacity: capacity.max(GROUND),
        door,
        burns,
    }
}

/// Fuel of `fuel` units, in 256ths, from none to [`MOST`]. Fuel that isn't a number is none.
pub(crate) fn fuel_of(fuel: f32) -> i64 {
    // `as` makes NaN 0, alike on every platform.
    (f64::from(fuel) * UNIT).round().clamp(0.0, f64::from(MOST)) as i64
}

/// What fire reads of a matter.
#[derive(Clone, Copy, Debug)]
struct Burn {
    /// Its fuel, in 256ths.
    fuel: i64,
    /// The temperature it catches fire at, in 256ths of a degree: `i64::MAX` for one that isn't a
    /// number, which never comes.
    ignites: i64,
    /// What a tile of it becomes once its fuel is spent: `None` to stay, spent.
    burns_to: Option<char>,
}

/// What fire reads of each of `matter`, in its order, into `out`.
fn burns_of(matter: &[Matter], out: &mut Vec<Burn>) {
    out.clear();
    for (at, each) in matter.iter().enumerate() {
        // Burnt to its own matter, a tile would have its fuel back and burn again.
        let own = |to: &char| matter.iter().position(|named| named.over.contains(*to)) == Some(at);
        let ignites = match each.ignites.is_nan() {
            true => i64::MAX,
            false => (f64::from(each.ignites) * UNIT).round().clamp(-1e12, 1e12) as i64,
        };
        out.push(Burn {
            fuel: fuel_of(each.fuel),
            ignites,
            burns_to: each.burns_to.chars().next().filter(|to| !own(to)),
        });
    }
}

/// A [`FireRule`] as a step reads it.
struct Fire {
    /// The fuel a burning tile spends a tick, in 256ths: at least 1 for a rate above 0.
    spends: i64,
    /// What a unit of fuel gives, in 256ths: heat past open ground's degree, and gas.
    heat: i64,
    gas: i64,
}

impl Fire {
    fn of(rule: &FireRule) -> Self {
        // `as` makes NaN 0, alike on every platform.
        let rate = f64::from(rule.rate.clamp(0.0, 64.0));
        let spends = (rate * UNIT * f64::from(crate::Tick::SECONDS)).round() as i64;
        let given = |per: f32, most: f32| (f64::from(per.clamp(0.0, most)) * UNIT).round() as i64;
        Self {
            spends: if rate > 0.0 { spends.max(1) } else { 0 },
            heat: given(rule.heat, 100_000.0),
            gas: given(rule.gas, 10_000.0),
        }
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
        if let Some(at) = (matter.iter()).position(|matter| matter.over.contains(symbol)) {
            let burns = if fuel_of(matter[at].fuel) > 0 {
                u16::try_from(at + 1).unwrap_or(0)
            } else {
                0
            };
            return pack(&matter[at], door, burns);
        }
        match (solid, door) {
            (true, _) => pack(&Matter::WALL, door, 0),
            (false, true) => pack(&Matter::DOOR, door, 0),
            (false, false) => pack(&Matter::GROUND, door, 0),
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
    /// Each tile's ground's height, in half levels: its level's, and one more on a ramp.
    height: [u8; AREA],
    /// Each tile's matter, as [`Packed::burns`] names it.
    burns: [u16; AREA],
    /// A bit a tile whose `burns` came from its floor (`TileWorld::floors`) rather than its tile.
    floor_burn: [u64; 16],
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
            shares: [[0; AREA]; FLOWS],
            capacity: [GROUND; AREA],
            height: [0; AREA],
            burns: [0; AREA],
            floor_burn: [0; 16],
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

/// What the fields keep of a grid: its chunks' matter, what fire reads of its matter, and its
/// footprint-free rooms for outdoor venting.
struct GridFields {
    entity: Entity,
    /// Looked up, never iterated in an order that matters.
    grounds: HashMap<ChunkKey, Box<Ground>>,
    /// Each matter's, in order, and the shape they were read at ([`shape_of`]).
    burns: Vec<Burn>,
    burns_shape: Option<u64>,
    /// Footprint-free rooms for outdoor venting on this grid.
    rooms: GridRooms,
    /// Nonzero stamp matching `Ground::rooms` while valid; `0` until seeded or without `PathGrid`.
    rooms_gen: u64,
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
                + grid.burns.capacity() * size_of::<Burn>()
                + grid.rooms.bytes()
        });
        let scratch = &self.scratch;
        let buffers = scratch.values.capacity() * size_of::<[[i32; AREA]; FIELDS]>()
            + scratch.open.capacity() * size_of::<Shares>();
        let lists = scratch.potentials.capacity() + scratch.spends.capacity();
        grounds.sum::<usize>() + buffers + lists * 4
    }
}

/// A step's memory, kept so steady ticks don't allocate.
#[derive(Default)]
struct Scratch {
    grids: Vec<(EntityId, Entity)>,
    /// The doors walkers or standing sprites opened, in order.
    doors: Vec<[i64; 2]>,
    /// Chunks whose tiles, floors or doors changed.
    changed: Vec<ChunkKey>,
    /// The chunks this step steps, in order, and those beside them too.
    stepping: Vec<ChunkKey>,
    near: Vec<ChunkKey>,
    /// Sources: chunk, place and what each trades a tick, in order of chunks.
    sources: Vec<(ChunkKey, u16, Trades)>,
    /// Chunks to find outdoors in, and what was found.
    masks: Vec<(ChunkKey, [u64; 16])>,
    /// Each chunk stepped's values after the step, and whether any changed.
    values: Vec<Box<[[i32; AREA]; FIELDS]>>,
    moved: Vec<bool>,
    /// A chunk's potentials, of one field.
    potentials: Vec<i32>,
    /// The fuel a chunk's tiles spend burning.
    spends: Vec<i32>,
    /// Shares of chunks with an open door: the chunk, then its shares opened.
    opened: Vec<ChunkKey>,
    open: Vec<Box<Shares>>,
    /// Chunks a changed edge wakes.
    woken: Vec<ChunkKey>,
    /// Chunks woken by post-flow liquid displacement off solid tiles.
    displaced_woken: Vec<ChunkKey>,
    /// Grounds to let go: when last read, and the chunk.
    trim: Vec<(u64, (i32, i32))>,
    /// Tiles or floors whose fuel fire spent this step: `(tile, symbol, is_floor)`.
    burnt: Vec<Burnt>,
    /// Chunks whose rooms were invalidated in the latest `GridRooms::sync`.
    room_changes: Vec<ChunkKey>,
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

/// `ambient` in 256ths of a degree, bounded to `[-MOST, MOST]`.
pub(crate) fn ambient_256(ambient: f32) -> i32 {
    let value = f64::from(ambient) * UNIT;
    let value = if value.is_nan() { 0.0 } else { value.round() };
    value.clamp(-f64::from(MOST), f64::from(MOST)) as i32
}

/// A tile's temperature in degrees: chunk `base` (in 256ths) and its heat `value` over its
/// `capacity`, in 16ths.
pub(crate) fn degrees(base: i32, value: i32, capacity: u16) -> f64 {
    (f64::from(base) + f64::from(value) * 16.0 / f64::from(capacity)) / UNIT
}

/// The least field `field` holds: none of gas and liquid.
fn least(field: usize) -> i32 {
    match field {
        GAS | LIQUID => 0,
        _ => -MOST,
    }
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

/// What of field `field` crosses a side of conductance `k` into a tile of potential `to` holding
/// `held`, from one of `from` holding `has`. Liquid crosses at most a quarter of what its tile
/// holds past a [`FILM`], so its four sides never pass more than it has. The flow is the same
/// either way round.
fn side_flow(field: usize, k: i64, (to, held): (i32, i32), (from, has): (i32, i32)) -> i32 {
    let moving = flow(k, to, from);
    let spare = |holds: i32| holds.saturating_sub(FILM).max(0) / 4;
    match (field, moving > 0) {
        (LIQUID, true) => moving.min(spare(has)),
        (LIQUID, false) => moving.max(-spare(held)),
        _ => moving,
    }
}

/// A share of a field's rule, in 65,536ths, rounded down.
fn share(share: f32, most: f32) -> i64 {
    (share.clamp(0.0, most) * FLOW_ONE as f32) as i64
}

/// Sets field `field` at place `place` of chunk `key` of `cells` to `value`, bounded, waking its
/// chunk and the chunk across each edge it's on. Initializes the chunk's `base` to `ambient` on a
/// temperature write when `base` is `None`. Returns whether it changed.
pub(crate) fn put(
    cells: &mut FieldCells,
    field: usize,
    key: ChunkKey,
    place: u16,
    value: i64,
    ambient: i32,
) -> bool {
    let value = value.clamp(i64::from(least(field)), i64::from(MOST)) as i32;
    if cells.value(field, key, place) == value {
        return false;
    }
    cells.change(key, |base, fields| {
        if field == TEMPERATURE && base.is_none() {
            *base = Some(ambient);
        }
        fields[field][usize::from(place)] = value;
    });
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
/// size, its generator, and its fields' ambient, matter and rules. Another wakes every chunk.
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
        let numbers = [
            matter.conducts,
            matter.breathes,
            matter.floods,
            matter.capacity,
            matter.fuel,
            matter.ignites,
        ];
        for number in numbers {
            add(u64::from(number.to_bits()) ^ 0x500);
        }
        matter
            .burns_to
            .chars()
            .for_each(|symbol| add(u64::from(u32::from(symbol)) ^ 0x800));
        add(0x900);
    }
    for rule in [fields.temperature, fields.gas, fields.liquid] {
        add(u64::from(rule.rate.to_bits()) ^ 0x600);
        add(u64::from(rule.vents.to_bits()) ^ 0x700);
    }
    let fire = fields.fire;
    for number in [fire.rate, fire.heat, fire.gas, fields.ambient] {
        add(u64::from(number.to_bits()) ^ 0xa00);
    }
    state | 1
}

/// A digest of what `grid`'s rooms are flooded from, beside its `shape`: every tile changed and
/// its decks (footprints do not bound fields' outdoor rooms). Another finds outdoors again.
fn rooms_of(world: &World, grid: Entity, tiles: &TileWorld, shape: u64) -> u64 {
    let decks = decks_of(world, grid).map_or(0, |decks| {
        let mut state = decks.edits.whole_digest();
        for tile in &decks.legend {
            for symbol in tile.symbol.chars() {
                state = mix(state ^ u64::from(u32::from(symbol)));
            }
            state = mix(state ^ u64::from(tile.solid) ^ 0x100);
        }
        state
    });
    mix(shape ^ tiles.edits.whole_digest()) ^ mix(decks ^ 0xdec5)
}

/// What chunk `key`'s matter is made from, beside the `shape`: its tiles and floors changed.
fn made_of(tiles: &TileWorld, key: ChunkKey, shape: u64) -> u64 {
    let [x, y] = key.map(|it| u64::from(it as u32));
    mix(shape
        ^ mix(x << 32 | y)
        ^ tiles.edits.digest_of(key)
        ^ mix(tiles.floors.digest_of(key) ^ 0xf100))
        | 1
}

/// Makes `ground`'s matter from chunk `key`'s tiles and floors, read by `table`. `bytes` is
/// scratch.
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
    let mut floors = tiles.floors.chunk(key).iter().peekable();
    ground.door = [0; 16];
    ground.floor_burn = [0; 16];
    for place in 0..AREA {
        let symbol = match edits.next_if(|&&(at, _)| usize::from(at) == place) {
            Some(&(_, symbol)) => symbol,
            None => maker.map_or(' ', |maker| maker.symbol_of(bytes[place])),
        };
        let floor = floors
            .next_if(|&&(at, _)| usize::from(at) == place)
            .map(|&(_, symbol)| symbol);
        let mut packed = table.of(symbol);
        if packed.burns == 0
            && let Some(floor_symbol) = floor
        {
            let floor_packed = table.of(floor_symbol);
            if floor_packed.burns != 0 {
                packed.burns = floor_packed.burns;
                ground.floor_burn[place / 64] |= 1 << (place % 64);
            }
        }
        for (shares, share) in ground.shares.iter_mut().zip(packed.shares) {
            shares[place] = share;
        }
        ground.capacity[place] = packed.capacity;
        ground.burns[place] = packed.burns;
        // Levels are the generator's: edits change a tile's character, never its level.
        ground.height[place] = maker.map_or(0, |maker| {
            let byte = bytes[place];
            let ramp = u8::from(maker.slope_of(byte) == Slope::Ramp);
            maker.level_of(byte).saturating_mul(2).saturating_add(ramp)
        });
        if packed.door {
            ground.door[place / 64] |= 1 << (place % 64);
        }
    }
}

/// Appends the door tiles of `grid` that a child [`Stands`] [`Sprite`] stands on to `out`, then
/// sorts and deduplicates `out` in row-major order.
fn standing_doors(world: &World, grid: Entity, out: &mut Vec<[i64; 2]>) {
    if world.component::<Stands>().is_none() || world.component::<Sprite>().is_none() {
        return;
    }
    if world
        .get::<PathGrid>(grid)
        .is_none_or(|path| path.doors.is_empty())
    {
        return;
    }
    let Some(source) = Source::of(world, grid, None, TileEdits::default()) else {
        return;
    };
    let Ok(children) = world.children(grid) else {
        return;
    };
    let before = out.len();
    for child in children {
        if world.get::<Stands>(child).is_none() || world.get::<Sprite>(child).is_none() {
            continue;
        }
        let Some(transform) = world.get::<Transform>(child) else {
            continue;
        };
        let Some(tile) = TileWorld::tile_at(transform.translation.truncate()) else {
            continue;
        };
        if source.class(tile) == DOOR {
            out.push(tile);
        }
    }
    if out.len() > before {
        out.sort_unstable_by_key(|&[column, row]| (row, column));
        out.dedup();
    }
}

/// The sources on `grid` at tick `now`, into `out`: each one's chunk, place and what it trades a
/// tick, in order of chunks, places and trades. A source on a machine trades only while it crafts,
/// by its prototype in `data` where that says.
fn sources_of(
    world: &World,
    grid: Entity,
    (now, data): (u64, &Data),
    out: &mut Vec<(ChunkKey, u16, Trades)>,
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
        let machine = world.get::<Machine>(entity);
        if machine.is_some_and(|machine| machine.done_at.is_none_or(|done| done <= now)) {
            continue;
        }
        let at = transform.translation;
        let tile = TileWorld::tile_at(gg_core::math::DVec2::new(at.x, at.y));
        let Some((key, place)) = tile.and_then(chunk_of) else {
            continue;
        };
        let source = machine
            .and_then(|machine| FieldSource::of_machine(data, &machine.kind))
            .unwrap_or(*source);
        out.push((key, place, source.per_tick()));
    }
    // By every number, so sources on one tile take to their floors in an order that doesn't hang
    // on the query's.
    out.sort_unstable_by_key(|&(key, place, trades)| (order(&key), place, trades));
}

impl Fields {
    pub(super) fn step(&mut self, world: &mut World, now: u64, data: &Data) {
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
            self.step_grid(world, grid, (now, data));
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
                    burns: Vec::new(),
                    burns_shape: None,
                    rooms: GridRooms::new(grid),
                    rooms_gen: 0,
                });
                self.grids.len() - 1
            }
        }
    }

    fn step_grid(&mut self, world: &mut World, grid: Entity, (now, data): (u64, &Data)) {
        let at = self.grid_at(grid);
        let pass = self.pass;
        let Self { grids, scratch, .. } = self;
        let GridFields {
            grounds,
            burns,
            burns_shape,
            rooms: grid_rooms,
            rooms_gen,
            ..
        } = &mut grids[at];
        // What wakes: chunks whose tiles, floors or doors changed, and the chunks beside them,
        // sources' chunks, and chunks whose outdoors changed.
        world.doors_passed(grid, &mut scratch.doors);
        standing_doors(world, grid, &mut scratch.doors);
        let fields = world.get::<TileFields>(grid).expect("queried");
        let tiles = world.get::<TileWorld>(grid).expect("queried");
        let shape = shape_of(world, grid, fields, tiles);
        let rooms = rooms_of(world, grid, tiles, shape);
        let ambient = ambient_256(fields.ambient);
        sources_of(world, grid, (now, data), &mut scratch.sources);
        if *burns_shape != Some(shape) {
            burns_of(&fields.matter, burns);
            *burns_shape = Some(shape);
        }
        let cells = &fields.cells;
        scratch.changed.clear();
        scratch.stepping.clear();
        scratch.stepping.extend_from_slice(&cells.awake);
        let (fresh, same) = match &cells.seen {
            Some(seen) if seen.shape == shape => {
                tiles.edits.changed_from(&seen.edits, &mut scratch.changed);
                tiles
                    .floors
                    .changed_from(&seen.floors, &mut scratch.changed);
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
        let edits = tiles.edits.clone();
        let floors = tiles.floors.clone();
        let quiet = same && scratch.stepping.is_empty();
        if quiet {
            return;
        }
        let has_path = world.get::<PathGrid>(grid).is_some();
        let reset = if !has_path {
            let _ = grid_rooms.sync(world);
            if *rooms_gen != 0 {
                let fields = world.get::<TileFields>(grid).expect("queried");
                let cells = &fields.cells;
                #[expect(
                    clippy::iter_over_hash_type,
                    reason = "woken keys are sorted and deduped immediately after"
                )]
                for (&key, ground) in grounds.iter_mut() {
                    if !fresh && cells.has(key) && ground.outdoors != [0; 16] {
                        scratch.stepping.push(key);
                    }
                    ground.rooms = 0;
                    ground.outdoors = [0; 16];
                }
                *rooms_gen = 0;
            }
            0
        } else {
            let sync_all = match grid_rooms.sync(world) {
                RoomSync::All => true,
                RoomSync::None => {
                    scratch.room_changes.clear();
                    false
                }
                RoomSync::Chunks(affected) => {
                    scratch.room_changes.clear();
                    scratch.room_changes.extend_from_slice(affected);
                    false
                }
            };
            if sync_all || *rooms_gen == 0 {
                let prev_gen = *rooms_gen;
                let next_gen = prev_gen.wrapping_add(1).max(1);
                if next_gen == 1 {
                    #[expect(
                        clippy::iter_over_hash_type,
                        reason = "clearing cached room stamps is order-independent"
                    )]
                    for ground in grounds.values_mut() {
                        ground.rooms = 0;
                    }
                }
                *rooms_gen = next_gen;
                if !fresh {
                    scratch.masks.clear();
                    let fields = world.get::<TileFields>(grid).expect("queried");
                    scratch
                        .masks
                        .extend(fields.cells.keys().map(|key| (key, [0; 16])));
                    if !scratch.masks.is_empty() {
                        grid_rooms.outdoors(world, &mut scratch.masks);
                        for &(key, mask) in &scratch.masks {
                            let ground = grounds.entry(key).or_insert_with(Ground::new);
                            let was_known = prev_gen != 0 && ground.rooms == prev_gen;
                            if !was_known || ground.outdoors != mask {
                                scratch.stepping.push(key);
                            }
                            (ground.outdoors, ground.rooms) = (mask, next_gen);
                        }
                    }
                }
                next_gen
            } else if !scratch.room_changes.is_empty() {
                if fresh {
                    for &key in &scratch.room_changes {
                        if let Some(ground) = grounds.get_mut(&key) {
                            ground.rooms = 0;
                        }
                    }
                } else {
                    scratch.masks.clear();
                    let fields = world.get::<TileFields>(grid).expect("queried");
                    let cells = &fields.cells;
                    for &key in &scratch.room_changes {
                        if cells.has(key) {
                            scratch.masks.push((key, [0; 16]));
                        } else if let Some(ground) = grounds.get_mut(&key) {
                            ground.rooms = 0;
                        }
                    }
                    if !scratch.masks.is_empty() {
                        grid_rooms.outdoors(world, &mut scratch.masks);
                        for &(key, mask) in &scratch.masks {
                            let ground = grounds.entry(key).or_insert_with(Ground::new);
                            let was_known = ground.rooms == *rooms_gen;
                            if !was_known || ground.outdoors != mask {
                                scratch.stepping.push(key);
                            }
                            (ground.outdoors, ground.rooms) = (mask, *rooms_gen);
                        }
                    }
                }
                *rooms_gen
            } else {
                *rooms_gen
            }
        };
        scratch.stepping.sort_unstable_by_key(order);
        scratch.stepping.dedup();
        scratch.near.clear();
        for &key in &scratch.stepping {
            scratch.near.push(key);
            scratch.near.extend(sides(key).into_iter().flatten());
        }
        scratch.near.sort_unstable_by_key(order);
        scratch.near.dedup();
        // Each chunk stepped and beside, its matter made from its tiles and floors where changed.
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
                let table = Table::new(&fields.matter, tiles.lookup(), doors);
                (table, maker(Generator::of(world, grid)))
            });
            make(ground, (table, tiles, maker.as_ref()), key, &mut bytes);
            ground.made = stamp;
        }
        drop(made);
        // Outdoors, where rooms changed since it was found.
        scratch.masks.clear();
        if reset != 0 {
            let unknown = scratch
                .stepping
                .iter()
                .filter(|key| grounds[*key].rooms != reset);
            scratch.masks.extend(unknown.map(|&key| (key, [0; 16])));
            if !scratch.masks.is_empty() {
                grid_rooms.outdoors(world, &mut scratch.masks);
                for &(key, mask) in &scratch.masks {
                    let ground = grounds.get_mut(&key).expect("made");
                    (ground.outdoors, ground.rooms) = (mask, reset);
                }
            }
        }
        // Row 360: clear FIRE on places whose tile or burning floor changed since last seen.
        let seen_pair = world
            .get::<TileFields>(grid)
            .expect("queried")
            .cells
            .seen
            .as_ref()
            .map(|seen| (seen.edits.clone(), seen.floors.clone()));
        if let Some((seen_edits, seen_floors)) = seen_pair {
            let cells = &mut world.get_mut::<TileFields>(grid).expect("queried").cells;
            edits.for_each_changed_place(&seen_edits, |key, place| {
                if cells.saw_fuel(key, place) {
                    let p = usize::from(place);
                    cells.change(key, |_, fields| fields[FIRE][p] = 0);
                }
            });
            floors.for_each_changed_place(&seen_floors, |key, place| {
                let p = usize::from(place);
                if cells.saw_fuel(key, place)
                    && let Some(ground) = grounds.get(&key)
                    && (ground.burns[p] == 0 || bit(&ground.floor_burn, p))
                {
                    cells.change(key, |_, fields| fields[FIRE][p] = 0);
                }
            });
        }
        open_doors(scratch, grounds);
        let fields = world.get::<TileFields>(grid).expect("queried");
        flows(scratch, grounds, fields, burns);
        // The values changed, and the chunks they wake.
        let fields = world.get_mut::<TileFields>(grid).expect("queried");
        let cells = &mut fields.cells;
        cells.awake.clear();
        for (index, &key) in scratch.stepping.iter().enumerate() {
            if !scratch.moved[index] {
                continue;
            }
            let values = &scratch.values[index];
            cells.change(key, |base, fields| {
                if base.is_none() && values[TEMPERATURE].iter().any(|&value| value != 0) {
                    *base = Some(ambient);
                }
                *fields = **values;
            });
            cells.awake.push(key);
        }
        // Row 361: displace liquid off non-floodable tiles onto open cardinal neighbors after
        // flows write back, so newly wetted chunk edges wake their cross-edge neighbors before the
        // next tick's symmetric flow pass.
        displace_liquid(scratch, grounds, cells);
        cells.awake.extend_from_slice(&scratch.woken);
        cells.awake.extend_from_slice(&scratch.displaced_woken);
        cells.awake.sort_unstable_by_key(order);
        cells.awake.dedup();
        for (index, &key) in scratch.stepping.iter().enumerate() {
            if !same || scratch.moved[index] {
                cells.record_fuel(key, &edits, &floors);
            }
            if cells
                .awake
                .binary_search_by_key(&order(&key), order)
                .is_err()
            {
                if let Some(values) = cells.get(key)
                    && let Some(base) = values.base
                    && let Some(ground) = grounds.get(&key)
                {
                    let delta = i64::from(ambient) - i64::from(base);
                    let at_ambient = (0..AREA).all(|place| {
                        let target = (delta * i64::from(ground.capacity[place]) / i64::from(GROUND))
                            .clamp(-i64::from(MOST), i64::from(MOST))
                            as i32;
                        values.fields[TEMPERATURE][place] == target
                    });
                    if at_ambient {
                        cells.change(key, |base, fields| {
                            *base = None;
                            fields[TEMPERATURE].fill(0);
                        });
                    }
                }
                cells.let_go_if_zero(key);
            }
        }
        match &mut cells.seen {
            Some(seen) => {
                (seen.edits, seen.floors, seen.shape, seen.rooms) = (edits, floors, shape, rooms);
                seen.doors.clone_from(&scratch.doors);
            }
            None => {
                cells.seen = Some(Seen {
                    edits,
                    floors,
                    shape,
                    rooms,
                    doors: scratch.doors.clone(),
                });
            }
        }
        // Tiles or floors whose fuel was spent become what they burn to. What was seen is the
        // tiles before, so the next step finds their chunks changed.
        if !scratch.burnt.is_empty() {
            let maker = maker(Generator::of(world, grid));
            let tiles = world.get_mut::<TileWorld>(grid).expect("queried");
            for &(tile, symbol, is_floor) in &scratch.burnt {
                if is_floor {
                    tiles.set_floor(tile, (symbol != ' ').then_some(symbol));
                } else {
                    tiles.set_made(maker.as_ref(), tile, symbol);
                }
            }
        }
        if let Some(most) = world.get::<PathGrid>(grid).map(|path| path.most) {
            grid_rooms.trim(most as usize);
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
                    scratch.open.push(Box::new([[0; AREA]; FLOWS]));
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

/// Displaces liquid off non-floodable tiles (`shares == 0`) onto open cardinal neighbors in
/// `[W, E, N, S]` order after flows run, preserving total liquid and waking every affected chunk
/// and cross-edge neighbor for the next tick.
fn displace_liquid(
    scratch: &mut Scratch,
    grounds: &HashMap<ChunkKey, Box<Ground>>,
    cells: &mut FieldCells,
) {
    scratch.displaced_woken.clear();
    let doors = (&scratch.opened[..], &scratch.open[..]);
    let side = SIDE as usize;
    for i in 0..scratch.stepping.len() {
        let key = scratch.stepping[i];
        let ground = &grounds[&key];
        let shares = shares_of(key, LIQUID, doors, ground);
        let has_trapped = cells.get(key).is_some_and(|values| {
            shares
                .iter()
                .zip(values.fields[LIQUID].iter())
                .any(|(&share, &liquid)| share == 0 && liquid > 0)
        });
        if !has_trapped {
            continue;
        }
        let neighbor_chunks = sides(key);
        for place in 0..AREA {
            if shares[place] != 0 {
                continue;
            }
            let liquid = cells.value(LIQUID, key, place as u16);
            if liquid <= 0 {
                continue;
            }
            let (col, row) = (place % side, place / side);
            let candidates = [
                if col > 0 {
                    Some((key, place - 1))
                } else {
                    neighbor_chunks[0].map(|k| (k, row * side + side - 1))
                },
                if col + 1 < side {
                    Some((key, place + 1))
                } else {
                    neighbor_chunks[1].map(|k| (k, row * side))
                },
                if row > 0 {
                    Some((key, place - side))
                } else {
                    neighbor_chunks[2].map(|k| (k, (side - 1) * side + col))
                },
                if row + 1 < side {
                    Some((key, place + side))
                } else {
                    neighbor_chunks[3].map(|k| (k, col))
                },
            ];
            let mut open = [([0, 0], 0usize, 0i32); 4];
            let mut count = 0usize;
            for (nk, np) in candidates.into_iter().flatten() {
                let Some(nground) = grounds.get(&nk) else {
                    continue;
                };
                if shares_of(nk, LIQUID, doors, nground)[np] == 0 {
                    continue;
                }
                let cur = cells.value(LIQUID, nk, np as u16);
                let room = MOST.saturating_sub(cur);
                if room > 0 {
                    open[count] = (nk, np, room);
                    count += 1;
                }
            }
            if count == 0 {
                continue;
            }
            let base = liquid / count as i32;
            let rem = (liquid % count as i32) as usize;
            let mut total_given = 0i32;
            for (idx, &(nk, np, room)) in open[..count].iter().enumerate() {
                let give = (base + i32::from(idx < rem)).min(room);
                if give > 0 {
                    cells.change(nk, |_, fields| fields[LIQUID][np] += give);
                    total_given += give;
                    scratch.displaced_woken.push(nk);
                    let nsides = sides(nk);
                    for edge in edges_of(np) {
                        scratch.displaced_woken.extend(nsides[edge]);
                    }
                }
            }
            if total_given > 0 {
                cells.change(key, |_, fields| fields[LIQUID][place] -= total_given);
                scratch.displaced_woken.push(key);
                for edge in edges_of(place) {
                    scratch.displaced_woken.extend(neighbor_chunks[edge]);
                }
            }
        }
    }
}

/// A tile or floor whose fuel fire spent this step: `(tile, symbol, is_floor)`.
type Burnt = ([i64; 2], char, bool);

/// A chunk across an edge of the chunk being stepped: its key, values, base temperature, and ground.
type Across<'a> = Option<(ChunkKey, Option<&'a Values>, i32, &'a Ground)>;

/// A chunk's values, each field's.
type Values = [[i32; AREA]; FIELDS];

/// Field `field` at `place` of a chunk's `values`: 0 where the chunk is untouched.
fn value_of(values: Option<&Values>, field: usize, place: usize) -> i32 {
    values.map_or(0, |values| values[field][place])
}

/// What a tile does this tick as fire reads it, from its values as the tick began.
struct Burns {
    /// The fuel it spends, in 256ths: 0 if it doesn't burn.
    spends: i64,
    /// Its fire after: the fuel spent, below 0 once it no longer burns.
    fire: i64,
    /// What it becomes, its fuel spent.
    burnt_to: Option<char>,
}

/// What tile `place` of a chunk of `values`, `base` and `ground` does this tick, by `fire` and
/// `burns`.
///
/// A dry tile (`liquid <= DRY_FILM`) with fuel left burns if it burned, or if it's at its matter's
/// `ignites`. A tile of matter without fuel holds no fire, nor fuel spent: a tile built over a
/// fire's puts it out, and what's built there later has its fuel whole.
fn burns_at(
    (values, base, ground, place): (Option<&Values>, i32, &Ground, usize),
    (fire, burns): (&Fire, &[Burn]),
) -> Burns {
    let none = |fire| Burns {
        spends: 0,
        fire,
        burnt_to: None,
    };
    let was = value_of(values, FIRE, place);
    let matter = ground.burns[place].checked_sub(1);
    let burn = matter.and_then(|at| burns.get(usize::from(at)));
    let Some(burn) = burn.filter(|burn| burn.fuel > 0) else {
        return none(0);
    };
    let spent = i64::from(was).abs();
    let fuel = burn.fuel - spent;
    let dry = value_of(values, LIQUID, place) <= DRY_FILM;
    if !dry || fuel <= 0 || fire.spends == 0 {
        return none(-spent);
    }
    let heat = value_of(values, TEMPERATURE, place);
    let hot = i64::from(base) + i64::from(potential(heat, ground.capacity[place])) >= burn.ignites;
    if was <= 0 && !hot {
        return none(-spent);
    }
    let spends = fire.spends.min(fuel);
    let (fire, burnt_to) = match (spends < fuel, burn.burns_to) {
        (true, _) => (spent + spends, None),
        (false, Some(symbol)) => (0, Some(symbol)),
        (false, None) => (-burn.fuel, None),
    };
    Burns {
        spends,
        fire,
        burnt_to,
    }
}

/// Burns chunk `key`'s tiles for a tick, from `here` and `here_base`, its values as the tick began.
///
/// - Each tile's fire goes into `out`'s, and a tile whose fuel is spent and that becomes another
///   into `burnt`. A fire changed on an edge wakes the chunk across, into `woken`: its flames
///   reach the tile across. `spends` is scratch, a place's fuel spent.
/// - A burning tile with a residual liquid film (`0 < wet <= DRY_FILM`) boils off the film via
///   `out[LIQUID][place] = -wet`.
/// - A burning tile's flames give its fuel's heat to it and the four tiles beside it, a fifth
///   each, across chunks' edges too: the tiles beyond, `across`, burn as their own chunks find.
///   Its gas is its own. What they give is added to `out`'s, with a bit in `burning`.
///
/// Returns whether a fire changed.
fn burn(
    (key, ground, here, here_base): (ChunkKey, &Ground, Option<&Values>, i32),
    across: &[Across<'_>; 4],
    rules: (&Fire, &[Burn]),
    (spends, out, burning): (&mut [i32], &mut Values, &mut [u64; 16]),
    (burnt, woken): (&mut Vec<Burnt>, &mut Vec<ChunkKey>),
) -> bool {
    let mut moved = false;
    let mut flames = false;
    let [left, top] = chunk_corner(key);
    let side = SIDE as usize;
    for place in 0..AREA {
        let was = value_of(here, FIRE, place);
        let tile = burns_at((here, here_base, ground, place), rules);
        if let Some(symbol) = tile.burnt_to {
            let at = [left + (place % side) as i64, top + (place / side) as i64];
            burnt.push((at, symbol, bit(&ground.floor_burn, place)));
        }
        if tile.spends > 0 {
            let wet = value_of(here, LIQUID, place);
            if wet > 0 && wet <= DRY_FILM {
                out[LIQUID][place] = -wet;
            }
        }
        // At most the fuel a tick spends, 2^8.
        spends[place] = tile.spends as i32;
        flames |= tile.spends > 0;
        let now = (tile.fire).clamp(-i64::from(MOST), i64::from(MOST)) as i32;
        out[FIRE][place] = now;
        if now != was {
            moved = true;
            let sides = sides(key);
            woken.extend(edges_of(place).filter_map(|edge| sides[edge]));
        }
    }
    // Flames from the tiles across each edge: left, right, up and down, as `sides` numbers them.
    let mut beyond = [[0i64; SIDE as usize]; 4];
    for (edge, across) in across.iter().enumerate() {
        let Some((_, values, other_base, ground)) = *across else {
            continue;
        };
        for (at, spent) in beyond[edge].iter_mut().enumerate() {
            let place = match edge {
                0 => at * side + side - 1,
                1 => at * side,
                2 => (side - 1) * side + at,
                _ => at,
            };
            *spent = burns_at((values, other_base, ground, place), rules).spends;
            flames |= *spent > 0;
        }
    }
    if !flames {
        return moved;
    }
    let (fire, _) = rules;
    for place in 0..AREA {
        let (column, row) = (place % side, place / side);
        let mut spent = i64::from(spends[place]);
        spent += match column {
            0 => beyond[0][row],
            _ => i64::from(spends[place - 1]),
        };
        spent += match column + 1 == side {
            true => beyond[1][row],
            false => i64::from(spends[place + 1]),
        };
        spent += match row {
            0 => beyond[2][column],
            _ => i64::from(spends[place - side]),
        };
        spent += match row + 1 == side {
            true => beyond[3][column],
            false => i64::from(spends[place + side]),
        };
        if spent == 0 {
            continue;
        }
        // At most 5 times 2^8 times 2^25: it fits, and so does what it gives.
        let heat = (spent * fire.heat / (5 * PARTS)) as i32;
        let gas = (i64::from(spends[place]) * fire.gas / PARTS) as i32;
        out[TEMPERATURE][place] = out[TEMPERATURE][place].saturating_add(heat);
        out[GAS][place] = out[GAS][place].saturating_add(gas);
        burning[place / 64] |= 1 << (place % 64);
    }
    moved
}

/// Each chunk stepping's values after this tick's fires and flows, into `scratch.values`, whether
/// any moved into `scratch.moved`, the chunks across each edge a value moved on into
/// `scratch.woken`, and the tiles whose fuel fire spent into `scratch.burnt`.
fn flows(
    scratch: &mut Scratch,
    grounds: &HashMap<ChunkKey, Box<Ground>>,
    fields: &TileFields,
    burns: &[Burn],
) {
    let rules = [fields.temperature, fields.gas, fields.liquid];
    let rates = rules.map(|rule| share(rule.rate, 0.15));
    let vents = rules.map(|rule| share(rule.vents, 0.25));
    let ambient = ambient_256(fields.ambient);
    let fire = Fire::of(&fields.fire);
    let cells = &fields.cells;
    let side = SIDE as usize;
    let floor_t = RADIATE_AT.max(i64::from(ambient));
    scratch.moved.clear();
    scratch.woken.clear();
    scratch.burnt.clear();
    scratch.potentials.resize(AREA, 0);
    scratch.spends.resize(AREA, 0);
    while scratch.values.len() < scratch.stepping.len() {
        scratch.values.push(Box::new([[0; AREA]; FIELDS]));
    }
    let doors = (&scratch.opened[..], &scratch.open[..]);
    for (index, &key) in scratch.stepping.iter().enumerate() {
        let ground: &Ground = &grounds[&key];
        let here = cells.get(key).map(|values| &values.fields);
        let here_base = cells.base(key).unwrap_or(ambient);
        let across = sides(key).map(|key| {
            let key = key?;
            Some((
                key,
                cells.get(key).map(|values| &values.fields),
                cells.base(key).unwrap_or(ambient),
                &*grounds[&key],
            ))
        });
        let sources = &scratch.sources;
        let from = sources.partition_point(|&(at, ..)| order(&at) < order(&key));
        let sources = sources[from..].iter().take_while(|&&(at, ..)| at == key);
        let out = &mut scratch.values[index];
        for delta in &mut out[..FLOWS] {
            delta.fill(0);
        }
        // Fires first, as the tick found them: what they give is added as the flows are.
        let mut burning = [0u64; 16];
        let chunk = (key, ground, here, here_base);
        let into = (&mut scratch.spends[..], &mut **out, &mut burning);
        let lists = (&mut scratch.burnt, &mut scratch.woken);
        let mut moved = burn(chunk, &across, (&fire, burns), into, lists);
        for field in 0..FLOWS {
            // What a field flows by at a tile: absolute temperature, gas, or liquid's surface.
            let level = |values: Option<&Values>, base: i32, ground: &Ground, place: usize| {
                let value = value_of(values, field, place);
                match field {
                    TEMPERATURE => base.saturating_add(potential(value, ground.capacity[place])),
                    LIQUID => value.saturating_add(i32::from(ground.height[place]) * LEVEL / 2),
                    _ => value,
                }
            };
            let shares = shares_of(key, field, doors, ground);
            let potentials = &mut scratch.potentials;
            for (place, potential) in potentials.iter_mut().enumerate() {
                *potential = level(here, here_base, ground, place);
            }
            let held = |place: usize| value_of(here, field, place);
            let delta = &mut out[field];
            // A bit a tile that something crossed into or out of, or that burned.
            let mut crossed = if field == LIQUID { [0; 16] } else { burning };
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
                        let ends = ((potentials[a], held(a)), (potentials[b], held(b)));
                        let moving = side_flow(field, k, ends.0, ends.1);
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
                let Some((other, values, other_base, beyond)) = *across else {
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
                    let there = (
                        level(values, other_base, beyond, b),
                        value_of(values, field, b),
                    );
                    let moving = side_flow(field, k, (potentials[a], held(a)), there);
                    if moving != 0 {
                        delta[a] = delta[a].saturating_add(moving);
                        cross(a);
                    }
                }
            }
            // Sources, after the flows: one that takes leaves its floor, of what its tile holds
            // after them.
            for &(_, place, (adds, floors)) in sources.clone() {
                let place = usize::from(place);
                let mut adds = adds[field];
                if adds < 0 {
                    let floor = match field {
                        TEMPERATURE => {
                            let capacity = i64::from(ground.capacity[place]);
                            (i64::from(floors[field]) - i64::from(here_base)) * capacity
                                / i64::from(GROUND)
                        }
                        _ => i64::from(floors[field]),
                    };
                    let holds = i64::from(held(place)) + i64::from(delta[place]);
                    let most = (floor - holds).clamp(-i64::from(MOST), 0) as i32;
                    adds = adds.max(most);
                }
                delta[place] = delta[place].saturating_add(adds);
                cross(place);
            }
            // Outdoors and high-temperature radiative loss.
            let vent = vents[field];
            let least = least(field);
            let base_delta = i64::from(ambient) - i64::from(here_base);
            for (place, slot) in delta.iter_mut().enumerate() {
                let was = held(place);
                let capacity = i64::from(ground.capacity[place]);
                let target = match field {
                    TEMPERATURE => base_delta * capacity / i64::from(GROUND),
                    _ => 0,
                };
                let outdoors = vent != 0 && bit(&ground.outdoors, place);
                let mut now = i64::from(was) + i64::from(*slot);
                if outdoors {
                    let diff = i64::from(was) - target;
                    now -= vent * diff / FLOW_ONE;
                }
                let mut radiated = false;
                if field == TEMPERATURE {
                    let temp = i64::from(here_base) + now * i64::from(GROUND) / capacity;
                    if temp > floor_t {
                        let over = (temp - floor_t).min(1 << 30);
                        let cap_over = over * capacity / i64::from(GROUND);
                        let loss = ((over * over) >> RADIATE_SHIFT).min(cap_over / 2);
                        if loss > 0 {
                            now -= loss;
                            radiated = true;
                        }
                    }
                }
                let mut now = now.clamp(i64::from(least), i64::from(MOST)) as i32;
                if outdoors
                    && !radiated
                    && vent * (i64::from(was) - target) / FLOW_ONE == 0
                    && !bit(&crossed, place)
                {
                    now = target.clamp(i64::from(least), i64::from(MOST)) as i32;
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

pub(super) fn step_fields(world: &mut World, now: u64, data: &Data) {
    if world.component::<TileFields>().is_none() || world.query::<&TileFields>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    if world.resource::<Fields>().is_none() {
        world.insert_resource(Fields::default());
        world.measure_resource::<Fields>();
    }
    world.resource_scope(|world, fields: &mut Fields| fields.step(world, now, data));
}
