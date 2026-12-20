//! Fields on tiles: temperature, gas, liquid and fire per tile of a [`TileWorld`], flowing and
//! burning by the matter its characters are made of, in chunks that sleep once settled.
//!
//! [`TileFields`] on a tile world's entity holds the values and the rules, [`FieldSource`]s on its
//! children add to and take from them, and [`step_fields`] steps them, as a system a layer's tick
//! runs. [`World::tile_field`](WorldFields::tile_field) and the rest read and change them.
//!
//! - **Flow.** Each tick, across each side between two tiles, temperature, gas and liquid each
//!   move a share of the difference between them: the field's rule's `rate`, times the lesser of
//!   the two tiles' [`Matter`]. A tile's temperature is its heat over its matter's capacity.
//!   Liquid flows by its surface: the ground's level, plus its depth. A side passes at most a
//!   quarter of the liquid its tile holds past a film of a 256th of a level, which it keeps. An
//!   outdoor tile loses its rule's `vents` share of its difference from its outdoor value: the
//!   ambient temperature, or none.
//! - **Fire.** A dry tile whose matter has fuel catches fire at its matter's `ignites`. It burns
//!   until its fuel is spent or liquid covers it, each tick spending its rule's share of fuel. Its
//!   flames give that fuel's heat to it and the four tiles beside it, a fifth each, and its gas to
//!   it, so what burns beside it catches. Spent, a tile becomes its matter's `burns_to`.
//! - **Integers.** Values are whole 256ths, liquid's 65,536ths, and every share rounds toward 0. A
//!   side's flow is the same number out of one tile as into the other, so a sealed room keeps its
//!   heat, gas and liquid to the unit. Differences under a share's unit stop flowing, so a field
//!   settles exactly.
//! - **Sleep.** A chunk sleeps once a step changes none of its values. A change of a value at a
//!   chunk's edge wakes the chunk across it; a tile or door changed, a room opened or a source
//!   wakes the chunks it reaches. A chunk asleep would change nothing if stepped, so sleeping is
//!   no state: hashes, snapshots and joiners carry only the values.
//! - **Determinism.** Each step reads the values as the tick found them and adds each tile's
//!   flows, sums of integers, so the order chunks step in changes no value, nor would threads.
//!   Outdoors is [`World::room_at`](crate::WorldColony::room_at)'s, doors open as
//!   [`World::doors_passed`](crate::WorldColony::doors_passed) says, and the ground's levels are
//!   its generator's, all from the tiles and walkers alone.

mod cells;
mod step;
#[cfg(test)]
mod tests;

use gg_core::math::DVec2;

pub use cells::{FieldCells, FieldChunk};
pub use step::Fields;

use crate::ecs::{Budget, Hooks, Mut, Writable};
use crate::sealed::Sealed;
use crate::tile_gen::Generator;
use crate::tile_world::{chunk_of, maker};
use crate::{
    Component, Data, DataValue, Entity, EntityId, PathGrid, Reflect, RoomAt, Tick, TileWorld,
    World, WorldColony,
};

/// Values a unit holds: a degree of open ground, or a unit of gas or fuel.
pub(crate) const UNIT: f64 = 256.0;

/// Values a level's depth of liquid holds, so a pool levels to within a few of them.
pub(crate) const LIQUID_UNIT: f64 = 65_536.0;

/// The most a tile's value reaches either way, in 256ths.
pub(crate) const MOST: i32 = 1 << 30;

/// Temperature, gas, liquid and fire on each tile of its entity's [`TileWorld`], flowing and
/// burning as the module says.
///
/// - **Values.** `cells` holds them by chunk touched: heat past `ambient` and gas in 256ths,
///   liquid's depth in 65,536ths of a level, and the fuel fire has spent in 256ths. An untouched
///   tile is at `ambient`, holds no gas or liquid, and has all its matter's fuel. So a world holds
///   a chunk only where a field reached.
/// - **Matter.** Each character is the first of `matter` naming it. One none names is a wall if
///   the legend makes it solid, a door if the entity's [`PathGrid`]'s `doors` name it, and open
///   ground otherwise ([`Matter::WALL`], [`Matter::DOOR`], [`Matter::GROUND`]). A door a walker
///   passes is open: its sides pass heat, gas and liquid as open ground's do.
/// - **Levels.** Liquid's surface is the ground's level, as the entity's generator makes it, plus
///   its depth, in levels: a level of ground holds back a level's depth of liquid. A ramp is half
///   a level up. Without a generator, the ground is flat.
/// - **Outdoors.** With a [`PathGrid`], a tile [`World::room_at`](crate::WorldColony::room_at)
///   finds outdoors relaxes toward `ambient` and vents its gas and liquid. Without one, no tile is
///   outdoors.
/// - **Sources.** A [`FieldSource`] on a child of the entity adds and takes at its tile.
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
    /// How liquid flows.
    #[reflect(default = FieldRule::LIQUID)]
    pub liquid: FieldRule,
    /// How fire burns.
    #[reflect(default = FireRule::DEFAULT)]
    pub fire: FireRule,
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
            liquid: FieldRule::LIQUID,
            fire: FireRule::DEFAULT,
            matter: Vec::new(),
            cells: FieldCells::default(),
        }
    }
}

impl Component for TileFields {
    fn heap_bytes(&self) -> usize {
        let matter =
            (self.matter.iter()).map(|matter| matter.over.capacity() + matter.burns_to.capacity());
        self.cells.heap_bytes()
            + self.matter.capacity() * size_of::<Matter>()
            + matter.sum::<usize>()
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&HOOKS)
    }
}

impl Writable for TileFields {}

/// What fields do beside the ECS: a loaded world seeds `seen.edits` and `seen.floors` from its
/// loaded tile world so subsequent tile or floor swaps clear stale fire state ([`rebuild`]).
static HOOKS: Hooks = Hooks {
    name: "fields",
    saved: None,
    rebuild: Some(rebuild),
    cleared: None,
};

fn rebuild(world: &mut World, _budget: &Budget, _before: Option<&World>) -> gg_core::Result<()> {
    if world.component::<TileFields>().is_none() || world.component::<TileWorld>().is_none() {
        return Ok(());
    }
    for (mut fields, tiles) in world.query_mut::<(Mut<TileFields>, &TileWorld)>() {
        if fields.cells.seen.is_none() {
            fields.cells.seen = Some(cells::Seen {
                edits: tiles.edits.clone(),
                floors: tiles.floors.clone(),
                shape: 0,
                rooms: 0,
                doors: Vec::new(),
            });
        }
    }
    Ok(())
}

/// How a flowing field of [`TileFields`] flows each tick: temperature, gas or liquid.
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

    /// Liquid's by default: 0.15 crosses a side, so a pool levels to within 7 65,536ths of a level
    /// a side, and none dries outdoors.
    pub const LIQUID: Self = Self {
        rate: 0.15,
        vents: 0.0,
    };
}

/// How fire burns on the tiles of a [`TileFields`].
///
/// A burning tile spends `rate` of its fuel a second. Each unit spent gives `heat` to its tile and
/// the four beside it, its flames, a fifth each, and `gas` to its tile. What burns beside it
/// catches once that heat brings it to its `ignites`.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct FireRule {
    /// The fuel a burning tile spends a second, rounded to a quarter: a tick spends whole 256ths,
    /// at least one. 0 burns nothing.
    #[reflect(min = 0.0, max = 64.0, default = 0.5)]
    pub rate: f32,
    /// The heat a unit of fuel gives, over its tile and the four beside it: the degrees it would
    /// warm a tile of open ground by.
    #[reflect(min = 0.0, max = 100_000.0, default = 12_000.0)]
    pub heat: f32,
    /// The gas a unit of fuel gives its tile: its smoke.
    #[reflect(min = 0.0, max = 10_000.0, default = 2.0)]
    pub gas: f32,
}

impl Default for FireRule {
    fn default() -> Self {
        Self::DEFAULT
    }
}

impl FireRule {
    /// A burning tile spends half a unit of fuel a second, and each unit gives 12,000 degrees of
    /// open ground's heat and 2 of gas. So outdoors, at the other rules' defaults, wood of 4 units,
    /// a tenth's conductor and twice open ground's capacity burns for 8 seconds, and lights the
    /// wood beside it in about half a second.
    pub const DEFAULT: Self = Self {
        rate: 0.5,
        heat: 12_000.0,
        gas: 2.0,
    };
}

/// What some characters of a [`TileWorld`] are made of, as [`TileFields`] read them.
///
/// A side between two tiles passes the lesser of their `conducts` for heat, of their `breathes`
/// for gas, and of their `floods` for liquid, times the field's rate.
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
    /// How readily liquid crosses its sides, from 0, none, to open ground's 1. A wall's 0 holds
    /// liquid out, and in.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub floods: f32,
    /// The heat a degree takes, as many times open ground's. So stone of 4 warms a quarter as
    /// fast as the air beside it, and holds four times the heat.
    #[reflect(min = 1.0, max = 64.0, default = 1.0)]
    pub capacity: f32,
    /// The fuel a tile of it holds, in units, which fire spends. 0 doesn't burn.
    #[reflect(min = 0.0, max = 4_000_000.0, default = 0.0)]
    pub fuel: f32,
    /// The temperature at which a dry tile of it with fuel left catches fire, in degrees.
    #[reflect(default = 300.0)]
    pub ignites: f32,
    /// The character a tile of it becomes once fire spends its fuel, such as bare ground. Empty,
    /// or a character of the same matter, leaves the tile as it is, its fuel spent.
    pub burns_to: String,
}

impl Default for Matter {
    fn default() -> Self {
        Self::GROUND
    }
}

impl Matter {
    /// Open ground's, and an open door's: it passes heat, gas and liquid whole, and doesn't burn.
    pub const GROUND: Self = Self {
        over: String::new(),
        conducts: 1.0,
        breathes: 1.0,
        floods: 1.0,
        capacity: 1.0,
        fuel: 0.0,
        ignites: 300.0,
        burns_to: String::new(),
    };

    /// A solid tile's that no matter names: it passes a twentieth of the heat, no gas or liquid,
    /// holds four times the heat, and doesn't burn.
    pub const WALL: Self = Self {
        over: String::new(),
        conducts: 0.05,
        breathes: 0.0,
        floods: 0.0,
        capacity: 4.0,
        fuel: 0.0,
        ignites: 300.0,
        burns_to: String::new(),
    };

    /// A shut door's that no matter names: it passes a fifth of the heat and a twentieth of the
    /// gas and liquid, holds twice the heat, and doesn't burn.
    pub const DOOR: Self = Self {
        over: String::new(),
        conducts: 0.2,
        breathes: 0.05,
        floods: 0.05,
        capacity: 2.0,
        fuel: 0.0,
        ignites: 300.0,
        burns_to: String::new(),
    };

    /// `like`, of the characters of `over`: `Matter::of("#", Matter::WALL)` for stone walls.
    pub fn of(over: &str, like: Self) -> Self {
        Self {
            over: over.into(),
            ..like
        }
    }
}

/// Adds to and takes from the fields at its tile of its parent's [`TileFields`], each tick: how
/// machines and heaters trade with the fields.
///
/// - **Tile.** The tile holding its origin, in its parent's space, as a
///   [`Footprint`](crate::Footprint)'s front left.
/// - **Machines.** On an entity with a [`Machine`](crate::Machine), it trades only while the
///   machine crafts: from the craft's start until its `done_at`. Where the machine's prototype has
///   `fields`, they say its trades in place of the component's, as docs/LUAU.md's data stage says.
/// - **Rates.** A second's: temperature's warms a tile of open ground by that many degrees, gas's
///   adds that much gas, and liquid's that many levels deep. Below 0 they take, no further than
///   the field's `floor`. Fire is lit by heat, not traded.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct FieldSource {
    /// Heat it trades, in degrees of open ground, its floor in degrees.
    #[reflect(default = FieldTrade::HEAT)]
    pub temperature: FieldTrade,
    /// Gas it trades.
    pub gas: FieldTrade,
    /// Liquid it trades, in levels deep.
    pub liquid: FieldTrade,
}

impl Default for FieldSource {
    fn default() -> Self {
        Self {
            temperature: FieldTrade::HEAT,
            gas: FieldTrade::default(),
            liquid: FieldTrade::default(),
        }
    }
}

/// What a [`FieldSource`] trades with one field each second.
#[derive(Clone, Copy, Debug, Default, PartialEq, Reflect)]
pub struct FieldTrade {
    /// What it adds a second, in the field's units. Below 0 it takes.
    pub rate: f32,
    /// The value its tile keeps while it takes: a temperature in degrees, or gas or liquid. It
    /// takes only what the tile holds past it.
    pub floor: f32,
}

impl FieldTrade {
    /// Heat's by default: no trade, and a floor at absolute zero.
    pub const HEAT: Self = Self {
        rate: 0.0,
        floor: -273.15,
    };

    /// Adds `rate` a second, or takes it below 0, down to `floor`.
    pub fn new(rate: f32, floor: f32) -> Self {
        Self { rate, floor }
    }
}

/// What a source trades with each flowing field a tick, and the floor each keeps, in the field's
/// parts: temperature's floor in absolute 256ths of a degree.
pub(crate) type Trades = ([i32; step::FLOWS], [i32; step::FLOWS]);

impl FieldSource {
    /// Warms its tile by `heat` degrees of open ground a second and adds `gas`, as a stove does.
    pub fn heats(heat: f32, gas: f32) -> Self {
        Self {
            temperature: FieldTrade::new(heat, FieldTrade::HEAT.floor),
            gas: FieldTrade::new(gas, 0.0),
            ..Self::default()
        }
    }

    /// What it trades a tick with each flowing field, rounded to the field's parts, 256ths or
    /// liquid's 65,536ths, and the floors: temperature (absolute), gas, then liquid.
    pub(crate) fn per_tick(&self) -> Trades {
        let trades = [self.temperature, self.gas, self.liquid];
        let bound = |value: f64| {
            let value = if value.is_nan() { 0.0 } else { value.round() };
            value.clamp(-f64::from(MOST), f64::from(MOST)) as i32
        };
        let units = [UNIT, UNIT, LIQUID_UNIT];
        let mut rates = [0; step::FLOWS];
        let mut floors = [0; step::FLOWS];
        for (at, (trade, unit)) in trades.into_iter().zip(units).enumerate() {
            rates[at] = bound(f64::from(trade.rate) * unit * f64::from(Tick::SECONDS));
            floors[at] = bound(f64::from(trade.floor) * unit);
        }
        (rates, floors)
    }

    /// The trades a machine's prototype in `data` says, if it says any: its `fields`, each field's
    /// name to a second's rate or to a table of its `rate` and `floor`.
    pub fn of_machine(data: &Data, kind: &str) -> Option<Self> {
        let fields = data.get("machine", kind)?.get("fields")?.table()?;
        let trade = |name: &str, empty: FieldTrade| match fields.get(name) {
            Some(DataValue::Number(rate)) => FieldTrade::new(*rate as f32, empty.floor),
            Some(DataValue::Table(trade)) => {
                let number = |key: &str| trade.get(key).and_then(DataValue::number);
                FieldTrade::new(
                    number("rate").unwrap_or(0.0) as f32,
                    number("floor").map_or(empty.floor, |floor| floor as f32),
                )
            }
            _ => empty,
        };
        Some(Self {
            temperature: trade("temperature", FieldTrade::HEAT),
            gas: trade("gas", FieldTrade::default()),
            liquid: trade("liquid", FieldTrade::default()),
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
    /// A liquid's depth, in levels.
    Liquid,
    /// The fuel a burning tile has left, in units: 0 where none burns. It's read, never set: heat
    /// lights fire, and liquid puts it out.
    Fire,
}

impl FieldKind {
    /// The field named `name`: `"temperature"`, `"gas"`, `"liquid"` or `"fire"`.
    pub fn named(name: &str) -> Option<Self> {
        match name {
            "temperature" => Some(Self::Temperature),
            "gas" => Some(Self::Gas),
            "liquid" => Some(Self::Liquid),
            "fire" => Some(Self::Fire),
            _ => None,
        }
    }

    /// Its name, as [`named`](Self::named) reads it.
    pub fn name(self) -> &'static str {
        match self {
            Self::Temperature => "temperature",
            Self::Gas => "gas",
            Self::Liquid => "liquid",
            Self::Fire => "fire",
        }
    }

    /// Its place among a chunk's fields.
    pub(crate) fn index(self) -> usize {
        self as usize
    }

    /// The values a unit of it holds: liquid's are 65,536ths of a level, the rest 256ths.
    fn unit(self) -> f64 {
        match self {
            Self::Liquid => LIQUID_UNIT,
            _ => UNIT,
        }
    }

    /// Whether it reads the matter of the tile: temperature's capacity, or fire's fuel.
    pub fn reads_matter(self) -> bool {
        matches!(self, Self::Temperature | Self::Fire)
    }
}

/// What fields add to [`World`]: reading and changing a [`TileFields`]' values by tile, and a
/// room's mean.
///
/// It's implemented only for `World`. The prelude brings it in scope. Each takes the entity of a
/// tile world with fields, and a tile's column and row.
pub trait WorldFields: Sealed {
    /// Field `field` at `tile` of `grid`'s [`TileFields`]: a temperature in degrees, gas, a
    /// liquid's depth in levels, or the fuel a fire has left. `None` if `grid` has no fields on a
    /// tile world, or `tile` is past `i32`'s chunks.
    fn tile_field(&self, grid: Entity, field: FieldKind, tile: [i64; 2]) -> Option<f64>;

    /// Adds `amount` to field `field` at `tile` of `grid`'s [`TileFields`], and returns whether
    /// that changed it: heat that warms a tile of open ground by `amount` degrees, gas, or liquid
    /// `amount` levels deep. It rounds to a 256th, liquid to a 65,536th, gas and liquid stop at
    /// none, and each at 2^22 units, liquid at 2^14 levels. It wakes the tile's chunk. Fire isn't
    /// added: it returns false.
    fn add_tile_field(
        &mut self,
        grid: Entity,
        field: FieldKind,
        tile: [i64; 2],
        amount: f64,
    ) -> bool;

    /// Sets field `field` at `tile` of `grid`'s [`TileFields`] to `value`, a temperature in
    /// degrees, gas or a liquid's depth, as [`add_tile_field`](Self::add_tile_field) rounds and
    /// bounds it. Returns whether that changed it. Fire isn't set: it returns false.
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
            FieldKind::Gas | FieldKind::Liquid => f64::from(value) / field.unit(),
            FieldKind::Temperature | FieldKind::Fire => {
                let packed = packed_at(self, grid, tile)?;
                read(fields, field, fields.cells.base(key), value, packed)
            }
        })
    }

    fn add_tile_field(
        &mut self,
        grid: Entity,
        field: FieldKind,
        tile: [i64; 2],
        amount: f64,
    ) -> bool {
        if field == FieldKind::Fire || self.get::<TileWorld>(grid).is_none() {
            return false;
        }
        let Some((key, place)) = chunk_of(tile) else {
            return false;
        };
        let Some(fields) = self.get::<TileFields>(grid) else {
            return false;
        };
        let now = fields.cells.value(field.index(), key, place);
        let added = (amount * field.unit()).round();
        let then = (f64::from(now) + if added.is_nan() { 0.0 } else { added }) as i64;
        let ambient = step::ambient_256(fields.ambient);
        let fields = self.get_mut::<TileFields>(grid).expect("found");
        step::put(&mut fields.cells, field.index(), key, place, then, ambient)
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
        let ambient = step::ambient_256(fields.ambient);
        let then = match field {
            FieldKind::Temperature => {
                let Some(packed) = packed_at(self, grid, tile) else {
                    return false;
                };
                let base = fields.cells.base(key).unwrap_or(ambient);
                let over = value * UNIT - f64::from(base);
                (over * f64::from(packed.capacity) / 16.0).round()
            }
            FieldKind::Gas | FieldKind::Liquid => (value * field.unit()).round(),
            FieldKind::Fire => return false,
        };
        let then = if then.is_nan() { 0 } else { then as i64 };
        let fields = self.get_mut::<TileFields>(grid).expect("found");
        step::put(&mut fields.cells, field.index(), key, place, then, ambient)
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
        let table = step::Table::new(&fields.matter, world.lookup(), doors);
        let mut sum = 0.0;
        for &tile in &tiles {
            let Some((key, place)) = chunk_of(tile) else {
                continue;
            };
            let value = fields.cells.value(field.index(), key, place);
            sum += match field {
                FieldKind::Gas | FieldKind::Liquid => f64::from(value) / field.unit(),
                FieldKind::Temperature | FieldKind::Fire => {
                    let mut packed = table.of(world.tile_made(maker.as_ref(), tile));
                    if packed.burns == 0
                        && let Some(floor) = world.floor(tile)
                    {
                        let floor_packed = table.of(floor);
                        if floor_packed.burns != 0 {
                            packed.burns = floor_packed.burns;
                        }
                    }
                    read(fields, field, fields.cells.base(key), value, packed)
                }
            };
        }
        Some((sum / f64::from(count.max(1)), count))
    }
}

/// Temperature or fire's `value` at a tile of matter `packed`, as [`WorldFields`] reads it: its
/// degrees, or the fuel a burning tile has left, in units.
fn read(
    fields: &TileFields,
    field: FieldKind,
    base: Option<i32>,
    value: i32,
    packed: step::Packed,
) -> f64 {
    match field {
        FieldKind::Temperature => match base {
            Some(base) => step::degrees(base, value, packed.capacity),
            None => f64::from(fields.ambient),
        },
        _ if value <= 0 => 0.0,
        _ => {
            let burns = usize::from(packed.burns);
            let fuel = (burns.checked_sub(1).and_then(|at| fields.matter.get(at)))
                .map_or(0, |matter| step::fuel_of(matter.fuel));
            (fuel - i64::from(value)).max(0) as f64 / UNIT
        }
    }
}

/// The matter of `tile` of `grid`'s tile world, as its [`TileFields`]' matter says.
fn packed_at(world: &World, grid: Entity, tile: [i64; 2]) -> Option<step::Packed> {
    let fields = world.get::<TileFields>(grid)?;
    let tiles = world.get::<TileWorld>(grid)?;
    let doors = world.get::<PathGrid>(grid).map_or("", |grid| &grid.doors);
    let maker = maker(Generator::of(world, grid));
    let lookup = tiles.lookup();
    let symbol = tiles.tile_made(maker.as_ref(), tile);
    let mut packed = step::Table::one(&fields.matter, &lookup, doors, symbol);
    if packed.burns == 0
        && let Some(floor) = tiles.floor(tile)
    {
        let floor_packed = step::Table::one(&fields.matter, &lookup, doors, floor);
        if floor_packed.burns != 0 {
            packed.burns = floor_packed.burns;
        }
    }
    Some(packed)
}

/// The most bytes [`World::add_tile_field`](WorldFields::add_tile_field) at `tile` of `grid`
/// adds to the world's measure: a chunk, where its chunk holds no value yet.
#[doc(hidden)]
pub fn add_tile_field_bytes(world: &World, grid: Entity, tile: [i64; 2]) -> u64 {
    let Some(fields) = world.get::<TileFields>(grid) else {
        return 0;
    };
    match chunk_of(tile) {
        Some((key, _)) if !fields.cells.is_held(key) => cells::CHUNK_BYTES,
        _ => 0,
    }
}

/// What reading temperatures or fires of `grid`'s tiles looks at, `characters` of them: the
/// entries of its legend's lookup and of its matter's characters for each, and the words of its
/// generator's digest. A script's call pays for them first.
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
/// layer's tick runs. Machines' trades are their prototypes' in `data`, where those say any.
///
/// Run it after what moves walkers, changes tiles and crafts, such as
/// [`step_colony`](crate::step_colony) and [`step_machines`](crate::step_machines), so doors,
/// rooms and crafts are this tick's. A world without fields costs a lookup. Steady ticks allocate
/// nothing once the chunks awake have their memory. A tick costs the chunks awake and the chunks
/// beside them, and a look at the doors walkers pass and at the sources. A tile burnt to another
/// changes the tile world, as [`TileWorld::set`] does.
pub fn step_fields(world: &mut World, tick: Tick, data: &Data) {
    step::step_fields(world, tick.number, data);
}
