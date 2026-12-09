//! Fields on tiles: temperature and gas per tile of a [`TileWorld`], flowing by the matter its
//! characters are made of, in chunks that sleep once settled.
//!
//! [`TileFields`] on a tile world's entity holds the values and the rules, [`FieldSource`]s on its
//! children add heat and gas, and [`step_fields`] steps them, as a system a layer's tick runs.
//! [`World::tile_field`](WorldFields::tile_field) and the rest read and change them.
//!
//! - **Flow.** Each tick, across each side between two tiles, a field moves a share of the
//!   difference between them: its rule's `rate`, times the lesser of the two tiles' [`Matter`]. A
//!   tile's temperature is its heat over its matter's capacity. An outdoor tile loses its rule's
//!   `vents` share of its difference from its outdoor value: the ambient temperature, or no gas.
//! - **Integers.** Values are whole 256ths, and every share rounds toward 0. A side's flow is
//!   the same number out of one tile as into the other, so a sealed room keeps its heat and gas to
//!   the unit. Differences under a share's unit stop flowing, so a field settles exactly.
//! - **Sleep.** A chunk sleeps once a step changes none of its values. A change of a value at a
//!   chunk's edge wakes the chunk across it; a tile or door changed, a room opened or a source
//!   wakes the chunks it reaches. A chunk asleep would change nothing if stepped, so sleeping is
//!   no state: hashes, snapshots and joiners carry only the values.
//! - **Determinism.** Each step reads the values as the tick found them and adds each tile's
//!   flows, sums of integers, so the order chunks step in changes no value, nor would threads.
//!   Outdoors is [`World::room_at`](crate::WorldColony::room_at)'s, and doors open as
//!   [`World::doors_passed`](crate::WorldColony::doors_passed) says, both from the tiles and
//!   walkers alone.

mod cells;
mod step;
#[cfg(test)]
mod tests;

use gg_core::math::DVec2;

pub(crate) use cells::FIELDS;
pub use cells::{FieldCells, FieldChunk};
pub use step::Fields;

use crate::ecs::Writable;
use crate::sealed::Sealed;
use crate::tile_gen::Generator;
use crate::tile_map::Lookup;
use crate::tile_world::{chunk_of, maker};
use crate::{
    Component, Entity, EntityId, PathGrid, Reflect, RoomAt, Tick, TileWorld, World, WorldColony,
};

/// Values a unit holds: a degree of open ground, or a unit of gas.
pub(crate) const UNIT: f64 = 256.0;

/// The most a tile's value reaches either way, in 256ths.
pub(crate) const MOST: i32 = 1 << 30;

/// Temperature and gas on each tile of its entity's [`TileWorld`], flowing as the module says.
///
/// - **Values.** `cells` holds them by chunk touched: heat past `ambient`, and gas. An untouched
///   tile is at `ambient` and holds no gas. So a world holds a chunk only where a field reached.
/// - **Matter.** Each character is the first of `matter` naming it. One none names is a wall if
///   the legend makes it solid, a door if the entity's [`PathGrid`]'s `doors` name it, and open
///   ground otherwise ([`Matter::WALL`], [`Matter::DOOR`], [`Matter::GROUND`]). A door a walker
///   passes is open: its sides pass heat and gas as open ground's do.
/// - **Outdoors.** With a [`PathGrid`], a tile [`World::room_at`](crate::WorldColony::room_at)
///   finds outdoors relaxes toward `ambient` and vents its gas. Without one, no tile is outdoors.
/// - **Sources.** A [`FieldSource`] on a child of the entity adds heat and gas at its tile.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct TileFields {
    /// The temperature of untouched tiles, which outdoor tiles relax toward, in degrees.
    #[reflect(default = 20.0)]
    pub ambient: f32,
    /// How temperature flows.
    #[reflect(default = FieldRule::TEMPERATURE)]
    pub temperature: FieldRule,
    /// How gas flows.
    #[reflect(default = FieldRule::GAS)]
    pub gas: FieldRule,
    /// What its characters are made of. The first that names a character counts.
    pub matter: Vec<Matter>,
    /// The values, by chunk touched.
    pub cells: FieldCells,
}

impl Default for TileFields {
    fn default() -> Self {
        Self {
            ambient: 20.0,
            temperature: FieldRule::TEMPERATURE,
            gas: FieldRule::GAS,
            matter: Vec::new(),
            cells: FieldCells::default(),
        }
    }
}

impl Component for TileFields {
    fn heap_bytes(&self) -> usize {
        let matter = self.matter.iter().map(|matter| matter.over.capacity());
        self.cells.heap_bytes()
            + self.matter.capacity() * size_of::<Matter>()
            + matter.sum::<usize>()
    }
}

impl Writable for TileFields {}

/// How a field of [`TileFields`] flows each tick.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct FieldRule {
    /// The share of the difference between two tiles of open ground that crosses their side.
    /// Past 0.15, a tile could pass its neighbors.
    #[reflect(min = 0.0, max = 0.15, default = 0.1)]
    pub rate: f32,
    /// The share of its difference from its outdoor value that an outdoor tile loses.
    #[reflect(min = 0.0, max = 0.25, default = 0.05)]
    pub vents: f32,
}

impl Default for FieldRule {
    fn default() -> Self {
        Self {
            rate: 0.1,
            vents: 0.05,
        }
    }
}

impl FieldRule {
    /// Temperature's by default: a tenth crosses a side, and an outdoor tile loses a fiftieth.
    pub const TEMPERATURE: Self = Self {
        rate: 0.1,
        vents: 0.02,
    };

    /// Gas's by default: a tenth crosses a side, and an outdoor tile loses a tenth.
    pub const GAS: Self = Self {
        rate: 0.1,
        vents: 0.1,
    };
}

/// What some characters of a [`TileWorld`] are made of, as [`TileFields`] read them.
///
/// A side between two tiles passes the lesser of their `conducts` for heat, and of their
/// `breathes` for gas, times the field's rate.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Matter {
    /// The characters it's of.
    pub over: String,
    /// How readily heat crosses its sides, from 0, none, to open ground's 1.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub conducts: f32,
    /// How readily gas crosses its sides, from 0, none, to open ground's 1.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub breathes: f32,
    /// The heat a degree takes, as many times open ground's. So stone of 4 warms a quarter as
    /// fast as the air beside it, and holds four times the heat.
    #[reflect(min = 1.0, max = 64.0, default = 1.0)]
    pub capacity: f32,
}

impl Default for Matter {
    fn default() -> Self {
        Self::GROUND
    }
}

impl Matter {
    /// Open ground's, and an open door's: it passes heat and gas whole.
    pub const GROUND: Self = Self {
        over: String::new(),
        conducts: 1.0,
        breathes: 1.0,
        capacity: 1.0,
    };

    /// A solid tile's that no matter names: it passes a twentieth of the heat, no gas, and holds
    /// four times the heat.
    pub const WALL: Self = Self {
        over: String::new(),
        conducts: 0.05,
        breathes: 0.0,
        capacity: 4.0,
    };

    /// A shut door's that no matter names: it passes a fifth of the heat and a twentieth of the
    /// gas, and holds twice the heat.
    pub const DOOR: Self = Self {
        over: String::new(),
        conducts: 0.2,
        breathes: 0.05,
        capacity: 2.0,
    };

    /// The characters of `over`, made of matter that passes `conducts` of the heat and `breathes`
    /// of the gas, and holds `capacity` times the heat.
    pub fn new(over: &str, conducts: f32, breathes: f32, capacity: f32) -> Self {
        Self {
            over: over.into(),
            conducts,
            breathes,
            capacity,
        }
    }
}

/// Adds heat and gas at its tile of its parent's [`TileFields`], each tick: how machines and
/// heaters trade with the fields.
///
/// - **Tile.** The tile holding its origin, in its parent's space, as a
///   [`Footprint`](crate::Footprint)'s front left.
/// - **Machines.** On an entity with a [`Machine`](crate::Machine), it adds only while the machine
///   crafts: from the craft's start until its `done_at`.
/// - **Rates.** A second's: `heat` warms a tile of open ground by that many degrees, and `gas`
///   adds that much gas. Below 0 they take, gas no further than none.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct FieldSource {
    /// Heat a second: the degrees it warms a tile of open ground by.
    pub heat: f32,
    /// Gas a second.
    pub gas: f32,
}

impl FieldSource {
    /// What it adds a tick to each field, in 256ths, rounded: heat, then gas.
    pub(crate) fn per_tick(self) -> [i32; FIELDS] {
        [self.heat, self.gas].map(|rate| {
            let per_tick = (f64::from(rate) * UNIT * f64::from(Tick::SECONDS)).round();
            per_tick.clamp(-f64::from(MOST), f64::from(MOST)) as i32
        })
    }
}

/// A field of [`TileFields`], as calls name it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FieldKind {
    /// In degrees.
    Temperature,
    /// In units of gas.
    Gas,
}

impl FieldKind {
    /// The field named `name`: `"temperature"` or `"gas"`.
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "temperature" => Some(Self::Temperature),
            "gas" => Some(Self::Gas),
            _ => None,
        }
    }

    /// Its name, as [`named`](Self::named) reads it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Temperature => "temperature",
            Self::Gas => "gas",
        }
    }

    /// Its place among a chunk's fields.
    pub(crate) fn index(self) -> usize {
        self as usize
    }
}

/// What fields add to [`World`]: reading and changing a [`TileFields`]' values by tile, and a
/// room's mean.
///
/// It's implemented only for `World`. The prelude brings it in scope. Each takes the entity of a
/// tile world with fields, and a tile's column and row.
pub trait WorldFields: Sealed {
    /// Field `field` at `tile` of `grid`'s [`TileFields`]: a temperature in degrees, or gas.
    /// `None` if `grid` has no fields on a tile world, or `tile` is past `i32`'s chunks.
    fn tile_field(&self, grid: Entity, field: FieldKind, tile: [i64; 2]) -> Option<f64>;

    /// Adds `amount` to field `field` at `tile` of `grid`'s [`TileFields`], and returns whether
    /// that changed it: heat that warms a tile of open ground by `amount` degrees, or gas. It
    /// rounds to a 256th, gas stops at none, and either at 2^22 units. It wakes the tile's chunk.
    fn add_tile_field(
        &mut self,
        grid: Entity,
        field: FieldKind,
        tile: [i64; 2],
        amount: f64,
    ) -> bool;

    /// Sets field `field` at `tile` of `grid`'s [`TileFields`] to `value`, a temperature in
    /// degrees or gas, as [`add_tile_field`](Self::add_tile_field) rounds and bounds it. Returns whether
    /// that changed it.
    fn set_tile_field(
        &mut self,
        grid: Entity,
        field: FieldKind,
        tile: [i64; 2],
        value: f64,
    ) -> bool;

    /// The mean of field `field` over the room `tile` of `grid` is in, as
    /// [`World::room_tiles`](crate::WorldColony::room_tiles) floods it, and how many tiles it
    /// holds. `None` for a wall, a door, outdoors, or a grid without fields or a path grid.
    fn room_field(&mut self, grid: Entity, field: FieldKind, tile: [i64; 2]) -> Option<(f64, u32)>;
}

impl WorldFields for World {
    fn tile_field(&self, grid: Entity, field: FieldKind, tile: [i64; 2]) -> Option<f64> {
        let fields = self.get::<TileFields>(grid)?;
        let (key, place) = chunk_of(tile)?;
        let value = fields.cells.value(field.index(), key, place);
        Some(match field {
            FieldKind::Temperature => {
                let capacity = capacity_at(self, grid, tile)?;
                step::degrees(fields.ambient, value, capacity)
            }
            FieldKind::Gas => f64::from(value) / UNIT,
        })
    }

    fn add_tile_field(
        &mut self,
        grid: Entity,
        field: FieldKind,
        tile: [i64; 2],
        amount: f64,
    ) -> bool {
        if self.get::<TileWorld>(grid).is_none() {
            return false;
        }
        let Some((key, place)) = chunk_of(tile) else {
            return false;
        };
        let Some(fields) = self.get::<TileFields>(grid) else {
            return false;
        };
        let now = fields.cells.value(field.index(), key, place);
        let added = (amount * UNIT).round();
        let then = (f64::from(now) + if added.is_nan() { 0.0 } else { added }) as i64;
        let fields = self.get_mut::<TileFields>(grid).expect("found");
        step::put(&mut fields.cells, field.index(), key, place, then)
    }

    fn set_tile_field(
        &mut self,
        grid: Entity,
        field: FieldKind,
        tile: [i64; 2],
        value: f64,
    ) -> bool {
        let Some((key, place)) = chunk_of(tile) else {
            return false;
        };
        let Some(fields) = self.get::<TileFields>(grid) else {
            return false;
        };
        let then = match field {
            FieldKind::Temperature => {
                let Some(capacity) = capacity_at(self, grid, tile) else {
                    return false;
                };
                let over = (value - f64::from(fields.ambient)) * UNIT;
                (over * f64::from(capacity) / 16.0).round()
            }
            FieldKind::Gas => (value * UNIT).round(),
        };
        let then = if then.is_nan() { 0 } else { then as i64 };
        let fields = self.get_mut::<TileFields>(grid).expect("found");
        step::put(&mut fields.cells, field.index(), key, place, then)
    }

    fn room_field(&mut self, grid: Entity, field: FieldKind, tile: [i64; 2]) -> Option<(f64, u32)> {
        self.get::<TileFields>(grid)?;
        self.get::<PathGrid>(grid)?;
        let mut tiles = Vec::new();
        let RoomAt::Room { tiles: count, .. } = self.room_tiles(grid, tile, &mut tiles)? else {
            return None;
        };
        let fields = self.get::<TileFields>(grid)?;
        let world = self.get::<TileWorld>(grid)?;
        let doors = self.get::<PathGrid>(grid).map_or("", |grid| &grid.doors);
        let maker = maker(Generator::of(self, grid));
        let table = step::Table::new(&fields.matter, Lookup::new(&world.legend), doors);
        let mut sum = 0.0;
        for &tile in &tiles {
            let Some((key, place)) = chunk_of(tile) else {
                continue;
            };
            let value = fields.cells.value(field.index(), key, place);
            sum += match field {
                FieldKind::Temperature => {
                    let capacity = table.of(world.tile_made(maker.as_ref(), tile)).capacity;
                    step::degrees(fields.ambient, value, capacity)
                }
                FieldKind::Gas => f64::from(value) / UNIT,
            };
        }
        Some((sum / f64::from(count.max(1)), count))
    }
}

/// The heat capacity of `tile` of `grid`'s tile world, in 16ths of open ground's, as its
/// [`TileFields`]' matter says.
fn capacity_at(world: &World, grid: Entity, tile: [i64; 2]) -> Option<u16> {
    let fields = world.get::<TileFields>(grid)?;
    let tiles = world.get::<TileWorld>(grid)?;
    let doors = world.get::<PathGrid>(grid).map_or("", |grid| &grid.doors);
    let maker = maker(Generator::of(world, grid));
    let symbol = tiles.tile_made(maker.as_ref(), tile);
    Some(step::Table::one(&fields.matter, &Lookup::new(&tiles.legend), doors, symbol).capacity)
}

/// The most bytes [`World::add_tile_field`](WorldFields::add_tile_field) at `tile` of `grid`
/// adds to the world's measure: a chunk, where its chunk holds no value yet.
pub fn add_tile_field_bytes(world: &World, grid: Entity, tile: [i64; 2]) -> u64 {
    let Some(fields) = world.get::<TileFields>(grid) else {
        return 0;
    };
    match chunk_of(tile) {
        Some((key, _)) if !fields.cells.is_held(key) => cells::CHUNK_BYTES,
        _ => 0,
    }
}

/// What reading temperatures of `grid`'s tiles looks at, `characters` of them: the entries of its
/// legend's lookup and of its matter's characters for each, and the words of its generator's
/// digest. A script's call pays for them first.
#[doc(hidden)]
pub fn fields_looked(world: &World, grid: Entity, characters: u64) -> (u64, u64) {
    let (Some(fields), Some(tiles)) = (world.get::<TileFields>(grid), world.get::<TileWorld>(grid))
    else {
        return (0, 0);
    };
    let named = fields
        .matter
        .iter()
        .map(|matter| matter.over.len() as u64 + 1);
    let named = named.sum::<u64>().saturating_mul(characters);
    let entries = crate::tile_map::lookup_entries(tiles.legend.len()).saturating_add(named);
    (entries, crate::tile_world::digested_of(world, grid))
}

/// The tile world with fields of lowest entity ID with the tile holding `at`, in the world: its
/// entity and the tile's column and row.
pub fn fields_at(world: &World, at: DVec2) -> Option<(Entity, [i64; 2])> {
    world.component::<TileFields>()?;
    let mut found: Option<(EntityId, Entity, [i64; 2])> = None;
    for (entity, ..) in world.query::<(Entity, &TileFields, &TileWorld)>() {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let local = (placed.matrix.inverse()).transform_point3(at.extend(0.0));
        let Some(tile) = TileWorld::tile_at(local.truncate()) else {
            continue;
        };
        let id = world.id(entity).expect("alive");
        if found.is_none_or(|(lowest, ..)| id < lowest) {
            found = Some((id, entity, tile));
        }
    }
    found.map(|(_, entity, tile)| (entity, tile))
}

/// Steps the fields of every [`TileFields`] on a [`TileWorld`], at tick `tick`, as a system a
/// layer's tick runs.
///
/// Run it after what moves walkers and changes tiles, such as [`step_colony`](crate::step_colony),
/// so doors and rooms are this tick's. A world without fields costs a lookup. Steady ticks
/// allocate nothing once the chunks awake have their memory. A tick costs the chunks awake and the
/// chunks beside them, and a look at the doors walkers pass and at the sources.
pub fn step_fields(world: &mut World, tick: Tick) {
    step::step_fields(world, tick.number);
}
