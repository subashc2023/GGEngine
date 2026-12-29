//! A path grid: the tiles of a tile map or a tile world that walkers walk, read as blocked, open or
//! door, and what changed in them since the colony last looked.

use crate::ecs::{Budget, ComponentId, Hooks, Writable};
use crate::tile_gen::{Generator, Maker, mix};
use crate::tile_map::{Lookup, row_chars};
use crate::tile_world::{AREA, ChunkKey, SIDE, TileEdits, chunk_corner, chunk_of, maker};
use crate::{
    BoxCollider2D, CircleCollider2D, Component, Entity, Reflect, RigidBody2D, TileMap, TileWorld,
    Transform, World,
};

/// A tile walkers can't enter: solid, or off a tile map.
pub(crate) const BLOCKED: u8 = 0;
/// A tile walkers walk, in a room or outdoors.
pub(crate) const OPEN: u8 = 1;
/// A tile walkers walk that parts rooms.
pub(crate) const DOOR: u8 = 2;

/// Makes its entity's [`TileMap`] or [`TileWorld`] a grid that [`Walker`](crate::Walker)s find
/// paths over, that holds rooms, and that [`Job`](crate::Job)s are posted on.
///
/// - **Tiles.** A tile is blocked if the legend makes it solid, on a tile map if it's off the
///   map (left of column 0, above row 0, below the last row or right of the widest), and on a tile
///   world if it's at a cliff's foot ([`Slope::Foot`](crate::Slope::Foot)). So walkers change
///   level only by ramps. Of the others, `doors`' characters are doors and the rest open.
/// - **Decks.** A tile world's first child with a [`TileWorld`] and no generator is its decks,
///   as bridges are: drawn above it, at its own z. Where a deck has a tile, walkers walk the deck,
///   by the deck's legend, in place of the tile under it. So a bridge crosses water, and things at
///   a z between the two pass under it.
/// - **Footprints.** The tiles of a solid [`Footprint`](crate::Footprint) on a child of its
///   entity are blocked, whatever is under them.
/// - **Tiers.** Paths are found as [`step_colony`](crate::step_colony) says: over regions, each a
///   chunk's open or door tiles that touch, then over the tiles of the regions found.
/// - **Rooms.** A room is open tiles that touch, bounded by blocked tiles and doors
///   ([`World::room_at`](crate::WorldColony::room_at)). One of more than `room_most` tiles is
///   outdoors.
/// - **Budgets.** A tick serves at most `searches` of its walkers' path searches, and lets at most
///   `picks` of its idle workers pick a job. The rest wait for later ticks, in the order they asked.
/// - **What's kept.** Regions and rooms are the world's [`Colony`](crate::Colony), a resource whose
///   copy is empty, rebuilt from the tiles: at most `most` chunks of regions, 2.6 KB each.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct PathGrid {
    /// The characters that are doors: walked through, but parting rooms. A door the legend makes
    /// solid is shut, so blocked.
    pub doors: String,
    /// Path searches a tick, at most, shared by the walkers on it.
    #[reflect(min = 1, default = 64)]
    pub searches: u32,
    /// Workers that pick a job a tick, at most.
    #[reflect(min = 1, default = 64)]
    pub picks: u32,
    /// The most tiles a room holds: an area of more is outdoors.
    #[reflect(min = 1, default = 4096)]
    pub room_most: u32,
    /// The most chunks of regions the colony keeps for it. Past it, the least lately used are
    /// dropped as a tick ends, to be made again from the tiles when needed.
    #[reflect(min = 16, default = 8192)]
    pub most: u32,
}

impl Default for PathGrid {
    fn default() -> Self {
        Self {
            doors: String::new(),
            searches: 64,
            picks: 64,
            room_most: 4096,
            most: 8192,
        }
    }
}

impl Component for PathGrid {
    /// The chunks of regions the colony keeps for it at most, 3 KB each: two bytes a tile, and
    /// the regions and links found in it.
    fn made_bytes(&self, _world: &World) -> u64 {
        u64::from(self.most) * (AREA as u64 * 3)
    }

    fn makes() -> bool {
        true
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&HOOKS)
    }
}

impl Writable for PathGrid {}

/// What colonies do beside the ECS: a load of another run's world charges each path grid's solid
/// footprints against the load's budget unless 2D physics already does ([`rebuild`]).
static HOOKS: Hooks = Hooks {
    name: "colony",
    saved: None,
    tells_of: None,
    rebuild: Some(rebuild),
    refits: None,
    cleared: None,
};

/// Whether 2D physics's rebuild links `entity` and streams its tile world's footprints against
/// the load budget (matching `physics::dim2::take_in` and `world_tiles::stream_with`).
fn physics_charges_footprints(world: &World, entity: Entity) -> bool {
    if world.get::<TileWorld>(entity).is_none() || !matches!(world.parent(entity), Ok(None)) {
        return false;
    }
    let Some(transform) = world.get::<Transform>(entity) else {
        return false;
    };
    if !(transform.translation.is_finite()
        && transform.rotation.is_finite()
        && transform.scale.is_finite())
    {
        return false;
    }
    let side = transform.scale.x.abs().min(transform.scale.y.abs());
    if !(side.is_finite() && side > 0.0) {
        return false;
    }
    let Some(body) = world.get::<RigidBody2D>(entity) else {
        return false;
    };
    if !(body.velocity.is_finite() && body.angular_velocity.is_finite()) {
        return false;
    }
    if let Some(boxed) = world.get::<BoxCollider2D>(entity) {
        let finite = boxed.offset.is_finite()
            && boxed.size.is_finite()
            && boxed.density.is_finite()
            && boxed.friction.is_finite()
            && boxed.restitution.is_finite();
        if !finite {
            return false;
        }
    }
    if let Some(circle) = world.get::<CircleCollider2D>(entity) {
        let finite = circle.offset.is_finite()
            && circle.radius.is_finite()
            && circle.density.is_finite()
            && circle.friction.is_finite()
            && circle.restitution.is_finite();
        if !finite {
            return false;
        }
    }
    crate::footprint::digest_on(world, entity) != 0
}

/// Charges `budget` for the solid footprints each [`PathGrid`] blocks when a loaded world builds
/// its colony index, skipping root tile worlds that 2D physics already charges.
fn rebuild(world: &mut World, budget: &Budget, _before: Option<&World>) -> gg_core::Result<()> {
    if world.component::<PathGrid>().is_none() {
        return Ok(());
    }
    let place = || "colony footprints made again from the world's components".to_owned();
    for (entity, _) in world.query::<(Entity, &PathGrid)>() {
        if physics_charges_footprints(world, entity) {
            continue;
        }
        for bytes in crate::footprint::blocked_bytes(world, entity) {
            budget.charge(bytes as u64, place)?;
        }
    }
    Ok(())
}

/// What each character of a grid is: blocked, open or a door.
#[derive(Clone)]
pub(crate) struct Classes<'w> {
    lookup: Lookup<'w>,
    doors: &'w str,
    /// The ASCII characters' classes.
    ascii: [u8; 128],
}

impl<'w> Classes<'w> {
    fn new(lookup: Lookup<'w>, doors: &'w str) -> Self {
        let mut classes = Self {
            lookup,
            doors,
            ascii: [BLOCKED; 128],
        };
        for byte in 0..128u8 {
            classes.ascii[usize::from(byte)] = classes.slow(char::from(byte));
        }
        classes
    }

    fn slow(&self, symbol: char) -> u8 {
        match (self.lookup.solid(symbol), self.doors.contains(symbol)) {
            (true, _) => BLOCKED,
            (false, true) => DOOR,
            (false, false) => OPEN,
        }
    }

    /// `symbol`'s class.
    pub(crate) fn of(&self, symbol: char) -> u8 {
        match symbol.is_ascii() {
            true => self.ascii[symbol as usize],
            false => self.slow(symbol),
        }
    }
}

/// Where a grid's tiles come from, as they are now.
#[expect(
    clippy::large_enum_variant,
    reason = "made on the stack each tick: boxing its table would allocate"
)]
pub(crate) enum Source<'w> {
    Map {
        map: &'w TileMap,
        classes: Classes<'w>,
        /// Columns in the widest row, and rows.
        size: [i64; 2],
        /// The tiles its footprints block.
        footprints: TileEdits,
    },
    World {
        tiles: &'w TileWorld,
        maker: Option<Maker>,
        classes: Classes<'w>,
        /// The class of each byte the generator makes.
        layers: [u8; 256],
        /// The decks over it, and their tiles' classes.
        decks: Option<(&'w TileWorld, Classes<'w>)>,
        /// The tiles its footprints block.
        footprints: TileEdits,
    },
}

/// The first child of `grid` with a tile world and no generator: its decks.
pub(crate) fn decks_of(world: &World, grid: Entity) -> Option<&TileWorld> {
    let mut children = world.children(grid).ok()?;
    let deck = children.find(|&child| {
        world.get::<TileWorld>(child).is_some() && Generator::of(world, child).is_none()
    })?;
    world.get::<TileWorld>(deck)
}

/// The columns of `map`'s widest row.
pub(crate) fn width(map: &TileMap) -> i64 {
    let row = |text: &String| match text.is_ascii() {
        true => text.len(),
        false => text.chars().count(),
    };
    map.tiles.iter().map(row).max().unwrap_or(0) as i64
}

impl<'w> Source<'w> {
    /// The tiles of `grid`, a path grid, if it has a tile map or a tile world, `footprints` blocking
    /// theirs. A tile map whose widest row is `width` columns: `None` measures it.
    pub(crate) fn of(
        world: &'w World,
        grid: Entity,
        width: Option<i64>,
        footprints: TileEdits,
    ) -> Option<Self> {
        let doors = &world.get::<PathGrid>(grid)?.doors;
        if let Some(map) = world.get::<TileMap>(grid) {
            let width = width.unwrap_or_else(|| self::width(map));
            return Some(Self::Map {
                map,
                classes: Classes::new(map.legend.lookup(), doors),
                size: [width, map.tiles.len() as i64],
                footprints,
            });
        }
        let tiles = world.get::<TileWorld>(grid)?;
        let maker = maker(Generator::of(world, grid));
        let classes = Classes::new(tiles.lookup(), doors);
        let mut layers = [classes.of(' '); 256];
        if let Some(maker) = &maker {
            for (byte, class) in (0..=u8::MAX).zip(layers.iter_mut()) {
                *class = match maker.foot(byte) {
                    true => BLOCKED,
                    false => classes.of(maker.symbol_of(byte)),
                };
            }
        }
        let decks = decks_of(world, grid).map(|decks| (decks, Classes::new(decks.lookup(), doors)));
        Some(Self::World {
            tiles,
            maker,
            classes,
            layers,
            decks,
            footprints,
        })
    }

    /// A digest of what reads the tiles: the kind of grid, its legend, its doors, its generator
    /// and a map's size. Regions made under another are dropped.
    pub(crate) fn digest(&self, world: &World, grid: Entity) -> u64 {
        let (legend, doors, kind, decks) = match self {
            Self::Map { map, size, .. } => {
                let size = mix(size[0] as u64) ^ size[1] as u64;
                (map.legend.as_slice(), 0, size, None)
            }
            Self::World { tiles, decks, .. } => {
                let made = Generator::of(world, grid).map_or(0, Generator::digest);
                let decks = decks.as_ref().map(|(decks, _)| decks.legend.as_slice());
                (tiles.legend.as_slice(), 1, mix(made ^ 0x5a5a), decks)
            }
        };
        let mut state = mix(kind ^ doors);
        let legends = std::iter::once(legend).chain(decks);
        for (index, legend) in (0u64..).zip(legends) {
            state = mix(state ^ index ^ 0x300);
            for tile in legend {
                for symbol in tile.symbol.chars() {
                    state = mix(state ^ u64::from(u32::from(symbol)));
                }
                state = mix(state ^ u64::from(tile.solid) ^ 0x100);
            }
        }
        let doors = world.get::<PathGrid>(grid).map_or("", |grid| &grid.doors);
        for symbol in doors.chars() {
            state = mix(state ^ u64::from(u32::from(symbol)) ^ 0x200);
        }
        state
    }

    /// Whether chunk `key` is wholly off a tile map, so all blocked, and holds no region.
    pub(crate) fn outside(&self, key: ChunkKey) -> bool {
        let Self::Map { size, .. } = self else {
            return false;
        };
        let [left, top] = chunk_corner(key);
        let side = i64::from(SIDE);
        left >= size[0] || top >= size[1] || left + side <= 0 || top + side <= 0
    }

    /// The class of the tile at `at`, a column and row.
    pub(crate) fn class(&self, [column, row]: [i64; 2]) -> u8 {
        match self {
            Self::Map {
                map,
                classes,
                size,
                footprints,
            } => {
                if column < 0 || row < 0 || column >= size[0] || row >= size[1] {
                    return BLOCKED;
                }
                if blocks(footprints, [column, row]) {
                    return BLOCKED;
                }
                let text = &map.tiles[row as usize];
                let column = column as u32;
                let symbol = row_chars(text, column, column + 1).next().unwrap_or(' ');
                classes.of(symbol)
            }
            Self::World {
                tiles,
                maker,
                classes,
                layers,
                decks,
                footprints,
            } => {
                let Some((key, place)) = chunk_of([column, row]) else {
                    return BLOCKED;
                };
                if footprints.get(key, place).is_some() {
                    return BLOCKED;
                }
                let deck = decks.as_ref().and_then(|(decks, classes)| {
                    let symbol = decks.edits.get(key, place).filter(|&symbol| symbol != ' ');
                    symbol.map(|symbol| classes.of(symbol))
                });
                if let Some(deck) = deck {
                    return deck;
                }
                let byte = maker.as_ref().map(|maker| maker.byte_at(column, row));
                let foot = (maker.as_ref().zip(byte)).is_some_and(|(maker, byte)| maker.foot(byte));
                match (tiles.edits.get(key, place), byte) {
                    _ if foot => BLOCKED,
                    (Some(symbol), _) => classes.of(symbol),
                    (None, Some(byte)) => layers[usize::from(byte)],
                    (None, None) => classes.of(' '),
                }
            }
        }
    }

    /// Fills `out` with the classes of chunk `key`'s tiles, row by row.
    pub(crate) fn fill(&self, key: ChunkKey, out: &mut [u8; AREA]) {
        self.fill_tiles(key, out);
        let (Self::Map { footprints, .. } | Self::World { footprints, .. }) = self;
        for &(place, _) in footprints.chunk(key) {
            out[usize::from(place)] = BLOCKED;
        }
    }

    /// Fills `out` with the classes of chunk `key`'s tiles, row by row, as their footprints leave
    /// them.
    fn fill_tiles(&self, key: ChunkKey, out: &mut [u8; AREA]) {
        let side = SIDE as usize;
        let [left, top] = chunk_corner(key);
        match self {
            Self::Map {
                map, classes, size, ..
            } => {
                out.fill(BLOCKED);
                let from = left.clamp(0, size[0]);
                let to = (left + i64::from(SIDE)).clamp(0, size[0]);
                if from >= to {
                    return;
                }
                for y in 0..side {
                    let row = top + y as i64;
                    if row < 0 || row >= size[1] {
                        continue;
                    }
                    let text = &map.tiles[row as usize];
                    let start = y * side + (from - left) as usize;
                    let cells = &mut out[start..start + (to - from) as usize];
                    let mut symbols = row_chars(text, from as u32, to as u32);
                    for cell in cells {
                        *cell = classes.of(symbols.next().unwrap_or(' '));
                    }
                }
            }
            Self::World {
                tiles,
                maker,
                classes,
                layers,
                decks,
                ..
            } => {
                let decks = || {
                    let (decks, classes) = decks.as_ref()?;
                    let tiles = decks.edits.chunk(key).iter();
                    Some(
                        tiles
                            .filter(|&&(_, symbol)| symbol != ' ')
                            .map(|&(place, symbol)| (place, classes.of(symbol))),
                    )
                };
                let Some(maker) = maker else {
                    out.fill(classes.of(' '));
                    for &(place, symbol) in tiles.edits.chunk(key) {
                        out[usize::from(place)] = classes.of(symbol);
                    }
                    for (place, class) in decks().into_iter().flatten() {
                        out[usize::from(place)] = class;
                    }
                    return;
                };
                maker.square([left, top], side, out);
                let mut edits = tiles.edits.chunk(key).iter().peekable();
                for (place, cell) in (0..).zip(out.iter_mut()) {
                    let byte = *cell;
                    *cell = match edits.next_if(|&&(at, _)| at == place) {
                        _ if maker.foot(byte) => BLOCKED,
                        Some(&(_, symbol)) => classes.of(symbol),
                        None => layers[usize::from(byte)],
                    };
                }
                for (place, class) in decks().into_iter().flatten() {
                    out[usize::from(place)] = class;
                }
            }
        }
    }
}

/// Whether `footprints` block the tile at `at`, a column and row.
fn blocks(footprints: &TileEdits, at: [i64; 2]) -> bool {
    chunk_of(at).is_some_and(|(key, place)| footprints.get(key, place).is_some())
}

/// Whether `entity`'s component `id` changed, or the entity joined its table, after change tick
/// `tick`.
pub(crate) fn changed_since(world: &World, entity: Entity, id: ComponentId, tick: u64) -> bool {
    let Some((table, row)) = world.table_row(entity) else {
        return true;
    };
    let rows = &world.tables()[table as usize];
    let row = row as usize;
    rows.joined().row(row) > tick || rows.changed(id).is_none_or(|marks| marks.row(row) > tick)
}
