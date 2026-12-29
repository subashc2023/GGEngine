//! Seeded worlds as data: a tile map filled from a seed and a few numbers.

use std::cell::Cell;
use std::sync::Arc;

use tracing::{info, warn};

use crate::codes;
use crate::ecs::{ComponentId, Hooks, Writable};
use crate::reflect::Value;
use crate::terrain::{Slope, TerrainMaker};
use crate::{Component, Entity, Reflect, TerrainGen, TileMap, World};

#[cfg(test)]
mod tests;

/// Fills the [`TileMap`] of its entity with a world made from `seed`: a surface of hills, dirt and
/// stone below it, caves, ore veins, and lava deep down.
///
/// - **When.** An empty map fills, and so does a map whose generator changed since it filled
///   (`made`). Ticks fill it before animation steps ([`step_animation`](crate::step_animation)),
///   and frames fill it before drawing, so a stopped game shows it too.
/// - **Drawn and dug tiles.** A map whose tiles aren't those a generator last made
///   ([`TileMap::made_tiles`]) keeps them as its generator changes, warning (`tile_gen.kept`). One
///   drawn by hand keeps them as its first generator comes, and the log says so. Empty its `tiles`
///   to have it made again.
/// - **Layers.** Each column's surface is at row `surface`, up or down by as many as `hills`
///   rows, and topped with grass. Dirt goes `dirt` rows down, give or take 2; stone goes on to the
///   bottom. Caves take about `caves` of the ground, and tunnels wind through it, from 3 rows under
///   the surface. Ore veins take about `ore` of the stone. The caves of the last `lava` rows are
///   lava.
/// - **Characters.** `air`, `grass`, `dirt_tile`, `stone`, `ore_tile`, `lava_tile` and `cave` say
///   what each layer is. The map's legend says how they draw and which are solid.
/// - **Saving.** A scene file holds the generator, not the tiles it makes: a map as made saves its
///   `tiles` empty, and fills again as it loads. A map drawn on or dug since saves its tiles whole,
///   and so does one that goes out with its cell. Snapshots, as a restart takes, always hold the
///   tiles.
/// - **Determinism.** Integer hashes and IEEE arithmetic only: every platform makes the same map,
///   bit for bit.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct TileGen {
    /// What picks the world: each seed makes another.
    pub seed: u64,
    /// Columns across.
    #[reflect(min = 1, max = 16384, default = 400)]
    pub width: u32,
    /// Rows down. A map is at most 2^26 tiles: past that, fewer rows.
    #[reflect(min = 1, max = 16384, default = 200)]
    pub height: u32,
    /// The surface's middle row, from the top.
    #[reflect(default = 40)]
    pub surface: u32,
    /// Rows the surface goes up or down by at most.
    #[reflect(default = 12)]
    pub hills: u32,
    /// Rows of dirt under the surface, give or take 2.
    #[reflect(default = 8)]
    pub dirt: u32,
    /// About how much of the ground is caves, from 0 for none to 1 for all, besides tunnels.
    #[reflect(min = 0.0, max = 1.0, default = 0.25)]
    pub caves: f32,
    /// About how much of the stone is ore, from 0 to 1.
    #[reflect(min = 0.0, max = 1.0, default = 0.06)]
    pub ore: f32,
    /// Rows at the bottom whose caves are lava.
    #[reflect(default = 30)]
    pub lava: u32,
    /// The sky's and caves' character. Each layer's is one character: a string of another length
    /// is a space.
    #[reflect(default = " ".to_owned())]
    pub air: String,
    /// The surface's character.
    #[reflect(default = "g".to_owned())]
    pub grass: String,
    /// Dirt's character.
    #[reflect(default = "d".to_owned())]
    pub dirt_tile: String,
    /// Stone's character.
    #[reflect(default = "#".to_owned())]
    pub stone: String,
    /// Ore's character.
    #[reflect(default = "o".to_owned())]
    pub ore_tile: String,
    /// Lava's character.
    #[reflect(default = "~".to_owned())]
    pub lava_tile: String,
    /// The caves' and tunnels' character: air's by default. A wall behind them, drawn and not
    /// solid, shows caves dark where no light reaches, apart from the sky.
    #[reflect(default = " ".to_owned())]
    pub cave: String,
    /// The [`digest`](Self::digest) of the generator that last filled the map, or let drawn tiles
    /// be, by bitwise XOR with the map's [`made_tiles`](TileMap::made_tiles). 0 before one has.
    pub made: u64,
}

impl Default for TileGen {
    fn default() -> Self {
        Self {
            seed: 0,
            width: 400,
            height: 200,
            surface: 40,
            hills: 12,
            dirt: 8,
            caves: 0.25,
            ore: 0.06,
            lava: 30,
            air: " ".to_owned(),
            grass: "g".to_owned(),
            dirt_tile: "d".to_owned(),
            stone: "#".to_owned(),
            ore_tile: "o".to_owned(),
            lava_tile: "~".to_owned(),
            cave: " ".to_owned(),
            made: 0,
        }
    }
}

impl Component for TileGen {
    /// The map its size calls for, at 4 bytes a tile, the most a character takes, and 8 a row. It
    /// counts while its map holds those tiles too, since it may fill the map again.
    fn made_bytes(&self, _world: &World) -> u64 {
        map_bytes(self.width, self.height)
    }

    fn makes() -> bool {
        true
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&HOOKS)
    }
}

impl Writable for TileGen {}

/// What maps' generators do beside the ECS, which [`TileGen`] and [`TerrainGen`] bring: a scene
/// saves a map as its generator made it without its tiles ([`saved`]), a load from another run
/// checks site examples ([`rebuild`]), and a map is made before a prefab takes its generator away
/// ([`refits`]).
pub(crate) static HOOKS: Hooks = Hooks {
    name: "tile_gen",
    saved: Some(saved),
    tells_of: Some(tells_of),
    rebuild: Some(rebuild),
    refits: Some(refits),
    cleared: None,
};

fn rebuild(
    world: &mut World,
    budget: &crate::ecs::Budget,
    _before: Option<&World>,
) -> gg_core::Result<()> {
    if world.component::<TerrainGen>().is_some() {
        for (entity, generator) in world.query::<(Entity, &TerrainGen)>() {
            let id = world.id(entity).expect("found alive");
            generator.check_loaded(id, budget)?;
        }
    }
    Ok(())
}

/// The most tiles a generator makes.
const MOST: u64 = 1 << 26;

/// The columns and rows of a map that a generator of `width` by `height` fills: each from 1 to
/// 16,384, and at most [`MOST`] tiles, past which it has fewer rows.
pub(crate) fn map_size(width: u32, height: u32) -> (u32, u32) {
    let width = width.clamp(1, 16384);
    let height = height.clamp(1, 16384).min((MOST / u64::from(width)) as u32);
    (width, height)
}

/// What a map that a generator of `width` by `height` fills adds to the world's measure at most: a
/// string a row, at 8 bytes and 4 a tile, the most a character takes, and the list's 8. So it
/// counts the map whatever its characters, which a script's text sets.
pub(crate) fn map_bytes(width: u32, height: u32) -> u64 {
    let (columns, rows) = map_size(width, height);
    let row = 8 + 4 * u64::from(columns);
    8 + u64::from(rows) * row
}

/// Half the width of a tunnel, in noise: where two-octave noise is this near its middle.
const TUNNEL: f32 = 0.03;

/// What a side view's generator makes at a place. [`SideMaker::symbol`] gives its character.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Layer {
    Air,
    Grass,
    Dirt,
    Stone,
    Ore,
    Lava,
    Cave,
}

/// What makes a tile map's or a tile world's tiles: its entity's [`TileGen`], a side view, or its
/// [`TerrainGen`], seen from above.
#[derive(Clone, Copy, Debug)]
pub enum Generator<'g> {
    /// A side view's, as a platformer's.
    Side(&'g TileGen),
    /// Terrain seen from above, as a colony's.
    Terrain(&'g TerrainGen),
}

impl<'g> From<&'g TileGen> for Generator<'g> {
    fn from(generator: &'g TileGen) -> Self {
        Self::Side(generator)
    }
}

impl<'g> From<&'g TerrainGen> for Generator<'g> {
    fn from(generator: &'g TerrainGen) -> Self {
        Self::Terrain(generator)
    }
}

impl<'g> Generator<'g> {
    /// `entity`'s generator: its [`TileGen`], else its [`TerrainGen`].
    pub fn of(world: &'g World, entity: Entity) -> Option<Self> {
        let side = world.get::<TileGen>(entity).map(Self::Side);
        side.or_else(|| world.get::<TerrainGen>(entity).map(Self::Terrain))
    }

    /// The highest level it makes: 0 in a side view.
    pub(crate) fn levels(self) -> u8 {
        match self {
            Self::Side(_) => 0,
            Self::Terrain(generator) => generator.highest(),
        }
    }

    /// A hash of what it makes: its own generator's digest.
    pub fn digest(self) -> u64 {
        match self {
            Self::Side(generator) => generator.digest(),
            Self::Terrain(generator) => generator.digest(),
        }
    }

    /// The tiles it makes for a [`TileMap`].
    fn generate(self) -> Vec<String> {
        match self {
            Self::Side(generator) => generator.generate(),
            Self::Terrain(generator) => generator.generate(),
        }
    }

    /// Whether the next tick's fill looks at `map`: it makes its tiles again, unless some were
    /// drawn or dug.
    ///
    /// `made` holds the digest of the map's tiles too. So a generator put back as it was before
    /// another filled the map fills it again.
    #[doc(hidden)]
    pub fn needs_fill(self, map: &TileMap) -> bool {
        map.tiles.is_empty() || self.made() != self.digest() ^ map.made_tiles
    }

    /// Its `made`: 0 before it has filled a map, or let its tiles be.
    fn made(self) -> u64 {
        match self {
            Self::Side(generator) => generator.made,
            Self::Terrain(generator) => generator.made,
        }
    }

    /// The words [`world_maker`](Self::world_maker) digests to find a maker it keeps: a
    /// [`TerrainGen`]'s ([`TerrainGen::digested`]). None for a [`TileGen`], whose maker it makes
    /// from its numbers.
    pub(crate) fn digested(self) -> u64 {
        match self {
            Self::Side(_) => 0,
            Self::Terrain(generator) => generator.digested(),
        }
    }

    /// What makes its tiles in a world without edges: the caves of a side view's rows from
    /// `height - lava` down are lava.
    pub(crate) fn world_maker(self) -> Maker {
        match self {
            Self::Side(made) => {
                Maker::Side(made.maker(i64::from(made.height) - i64::from(made.lava)))
            }
            Self::Terrain(made) => Maker::Terrain(made.maker()),
        }
    }
}

/// The highest level `generator` makes: 0 in a side view.
#[doc(hidden)]
pub fn levels(generator: Generator<'_>) -> u8 {
    generator.levels()
}

/// What makes a generator's tiles one at a time, at any column and row `i64` holds, as bytes a
/// chunk holds one of per tile.
///
/// A tile depends on the seed, the generator's numbers, and its own column and row alone. So tiles
/// made in any order, a chunk at a time or a map at a time, are alike.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub enum Maker {
    Side(SideMaker),
    Terrain(Arc<TerrainMaker>),
}

/// What a column's tiles share, as [`Maker::profile`] gives it: a side view's surface row and
/// dirt's last row.
#[doc(hidden)]
pub type Profile = (i64, i64);

impl Maker {
    /// The character of the tile whose byte is `byte`, as [`square`](Self::square) writes it.
    #[doc(hidden)]
    pub fn symbol_of(&self, byte: u8) -> char {
        match self {
            Self::Side(maker) => maker.symbol_of(byte),
            Self::Terrain(maker) => maker.symbol_of(byte),
        }
    }

    /// The character at `column` of `row`.
    #[doc(hidden)]
    pub fn symbol_at(&self, column: i64, row: i64) -> char {
        match self {
            Self::Side(maker) => maker.symbol_at(column, row),
            Self::Terrain(maker) => maker.symbol_at(column, row),
        }
    }

    /// The highest level it makes: 0 in a side view.
    #[doc(hidden)]
    pub fn levels(&self) -> u8 {
        match self {
            Self::Side(_) => 0,
            Self::Terrain(maker) => maker.highest(),
        }
    }

    /// The level of the tile whose byte is `byte`: 0 in a side view.
    #[doc(hidden)]
    pub fn level_of(&self, byte: u8) -> u8 {
        match self {
            Self::Side(_) => 0,
            Self::Terrain(maker) => maker.level_of(byte),
        }
    }

    /// The slope of the tile whose byte is `byte`: flat in a side view.
    #[doc(hidden)]
    pub fn slope_of(&self, byte: u8) -> Slope {
        match self {
            Self::Side(_) => Slope::Flat,
            Self::Terrain(_) => TerrainMaker::slope_of(byte),
        }
    }

    /// Whether the tile whose byte is `byte` is at a cliff's foot, so blocked whatever its
    /// character.
    pub(crate) fn foot(&self, byte: u8) -> bool {
        self.slope_of(byte) == Slope::Foot
    }

    /// The tile at `column` of `row`, as a byte.
    #[doc(hidden)]
    pub fn byte_at(&self, column: i64, row: i64) -> u8 {
        match self {
            Self::Side(maker) => maker.layer(column, row, maker.column(column)) as u8,
            Self::Terrain(maker) => maker.byte_at(column, row),
        }
    }

    /// What `column`'s tiles share, for [`symbol_in`](Self::symbol_in).
    #[doc(hidden)]
    pub fn profile(&self, column: i64) -> Profile {
        match self {
            Self::Side(maker) => maker.column(column),
            Self::Terrain(_) => (0, 0),
        }
    }

    /// The character at `column` of `row`, whose column's [`profile`](Self::profile) is
    /// `profile`.
    #[doc(hidden)]
    pub fn symbol_in(&self, column: i64, row: i64, profile: Profile) -> char {
        match self {
            Self::Side(maker) => maker.symbol(maker.layer(column, row, profile)),
            Self::Terrain(maker) => maker.symbol_at(column, row),
        }
    }

    /// The sky's character: a space, seen from above.
    #[doc(hidden)]
    pub fn air(&self) -> char {
        match self {
            Self::Side(maker) => maker.symbol(Layer::Air),
            Self::Terrain(_) => ' ',
        }
    }

    /// Fills `out` with the tiles, as bytes, of the square of `side` tiles whose top left tile is
    /// at `column` of `row`, row by row.
    pub(crate) fn square(&self, corner: [i64; 2], side: usize, out: &mut [u8]) {
        match self {
            Self::Side(maker) => maker.square(corner, side, out),
            Self::Terrain(maker) => maker.square(corner, side, out),
        }
    }
}

/// A [`TileGen`] ready to make tiles one at a time, at any column and row `i64` holds.
#[doc(hidden)]
#[derive(Clone, Debug)]
pub struct SideMaker {
    seeds: [u64; 6],
    surface: i64,
    hills: f32,
    dirt: i64,
    /// The thresholds of the caves' and the ore's noise.
    caves: f32,
    ore: f32,
    lava_from: i64,
    /// Each layer's character, by [`Layer`].
    symbols: [char; 7],
}

impl SideMaker {
    /// `column`'s surface row and dirt's last row.
    #[doc(hidden)]
    pub fn column(&self, column: i64) -> (i64, i64) {
        let broad = noise1(self.seeds[0], column, 48) * 2.0 - 1.0;
        let fine = noise1(self.seeds[1], column, 12) * 2.0 - 1.0;
        let hills = self.hills;
        let up = (broad * hills * 0.8 + fine * hills * 0.2).round() as i64;
        let surface = self.surface + up;
        let deeper = (noise1(self.seeds[2], column, 16) * 5.0) as i64 - 2;
        (surface, surface + self.dirt + deeper)
    }

    /// The layer at `column` of `row`, whose column's surface and dirt's last row are `profile`,
    /// as [`column`](Self::column) gives them.
    #[doc(hidden)]
    pub fn layer(&self, column: i64, row: i64, (surface, dirt_to): (i64, i64)) -> Layer {
        if row < surface {
            return Layer::Air;
        }
        let cave = row > surface + 2 && {
            let blob = noise2(self.seeds[3], column, row, [24, 10]);
            let tunnel = noise2(self.seeds[4], column, row, [40, 16]);
            blob > self.caves || (tunnel - 0.5).abs() < TUNNEL
        };
        match () {
            () if cave && row >= self.lava_from => Layer::Lava,
            () if cave => Layer::Cave,
            () if row == surface => Layer::Grass,
            () if row <= dirt_to => Layer::Dirt,
            () if noise2(self.seeds[5], column, row, [6, 3]) > self.ore => Layer::Ore,
            () => Layer::Stone,
        }
    }

    /// `layer`'s character.
    #[doc(hidden)]
    pub fn symbol(&self, layer: Layer) -> char {
        self.symbols[layer as usize]
    }

    /// The first row whose caves are lava.
    #[doc(hidden)]
    pub fn lava_from(&self) -> i64 {
        self.lava_from
    }

    /// The character of the layer whose byte is `byte`, as [`square`](Self::square) writes it.
    pub(crate) fn symbol_of(&self, byte: u8) -> char {
        self.symbols.get(usize::from(byte)).copied().unwrap_or(' ')
    }

    /// The character at `column` of `row`.
    pub(crate) fn symbol_at(&self, column: i64, row: i64) -> char {
        self.symbol(self.layer(column, row, self.column(column)))
    }

    /// Fills `out` with the layers, as bytes, of the square of `side` tiles whose top left tile is
    /// at `column` of `row`, row by row.
    pub(crate) fn square(&self, [column, row]: [i64; 2], side: usize, out: &mut [u8]) {
        let side = side as i64;
        for x in 0..side {
            let profile = self.column(column + x);
            for y in 0..side {
                let layer = self.layer(column + x, row + y, profile);
                out[(y * side + x) as usize] = layer as u8;
            }
        }
    }
}

impl TileGen {
    /// A hash of every field but `made`: the generator's map changes as it does.
    pub fn digest(&self) -> u64 {
        let words = [
            self.seed,
            u64::from(self.width),
            u64::from(self.height),
            u64::from(self.surface),
            u64::from(self.hills),
            u64::from(self.dirt),
            u64::from(self.caves.to_bits()),
            u64::from(self.ore.to_bits()),
            u64::from(self.lava),
        ];
        let symbols = [
            &self.air,
            &self.grass,
            &self.dirt_tile,
            &self.stone,
            &self.ore_tile,
            &self.lava_tile,
            &self.cave,
        ];
        let symbols = symbols.map(|symbol| u64::from(one(symbol, ' ')));
        let all = words.into_iter().chain(symbols);
        // Never 0, which means not made.
        all.fold(0x6a09_e667_f3bc_c909, |state, word| mix(state ^ word)) | 1
    }

    /// The map's rows, top first, each `width` characters.
    pub fn generate(&self) -> Vec<String> {
        let _zone = gg_core::zone!();
        let (width, height) = map_size(self.width, self.height);
        let maker = self.maker(i64::from(height) - i64::from(self.lava));
        // Each column's surface and dirt's bottom.
        let columns: Vec<(i64, i64)> = (0..i64::from(width))
            .map(|column| maker.column(column))
            .collect();
        (0..i64::from(height))
            .map(|row| {
                let mut text = String::with_capacity(width as usize);
                for (column, &profile) in (0..).zip(&columns) {
                    text.push(maker.symbol(maker.layer(column, row, profile)));
                }
                text
            })
            .collect()
    }

    /// What makes its tiles one at a time, anywhere: the caves of rows from `lava_from` down are
    /// lava.
    pub(crate) fn maker(&self, lava_from: i64) -> SideMaker {
        let symbols = [
            &self.air,
            &self.grass,
            &self.dirt_tile,
            &self.stone,
            &self.ore_tile,
            &self.lava_tile,
            &self.cave,
        ]
        .map(|symbol| one(symbol, ' '));
        SideMaker {
            seeds: [1, 2, 3, 4, 5, 6].map(|n| mix(self.seed ^ mix(n))),
            surface: i64::from(self.surface),
            hills: self.hills as f32,
            dirt: i64::from(self.dirt),
            caves: threshold(self.caves),
            ore: threshold(self.ore),
            lava_from,
            symbols,
        }
    }

    /// The tiles [`generate`](Self::generate) makes for a [`TileMap`].
    #[doc(hidden)]
    pub fn fill_tiles(&self) -> u64 {
        let (width, height) = map_size(self.width, self.height);
        u64::from(width) * u64::from(height)
    }
}

thread_local! {
    /// What [`fill`] makes maps within on this thread ([`mark_making`]).
    static MAKING: Cell<fn(&mut dyn FnMut())> = const { Cell::new(just_make) };
}

/// Makes what `make` makes, unmarked: [`MAKING`]'s own.
fn just_make(make: &mut dyn FnMut()) {
    make();
}

/// Has [`fill`] on this thread make its maps within `mark`, which calls what it's given.
///
/// The largest map, 8,192 by 8,192 tiles, takes 26 s on a fast machine in release: longer than a
/// tick or a frame may hold the main thread. So a run marks the making as a load of content,
/// which its watchdog gives longer (gg-engine's `hang`).
pub fn mark_making(mark: fn(&mut dyn FnMut())) {
    MAKING.set(mark);
}

/// Fills each map with a [`Generator`] that's empty or whose generator changed since it filled,
/// within what [`mark_making`] gave.
///
/// A map drawn on or dug since keeps its tiles, warning (`tile_gen.kept`). So does one drawn by
/// hand whose first generator came, without the warning.
///
/// It allocates nothing while no map needs filling. It writes only the maps it fills, so the
/// others, whose tiles the hash reads whole, aren't marked changed.
pub fn fill(world: &mut World) {
    MAKING.get()(&mut || fill_maps(world, None));
}

/// Like [`fill`], for `entity`'s map alone.
pub fn fill_one(world: &mut World, entity: Entity) {
    MAKING.get()(&mut || fill_maps(world, Some(entity)));
}

/// Has the maps of a world that neither ticks nor draws, such as the scene as edited while a copy
/// plays, take up their generators' changes without making any.
///
/// A map drawn on or dug since keeps its tiles, as [`fill`] has it. One as made empties, digests
/// too, and its generator makes it again at the next [`fill`] or [`fill_one`].
pub fn settle(world: &mut World) {
    for entity in stale(world) {
        let map = world.get::<TileMap>(entity).expect("found with one");
        if map.tiles.is_empty() && map.made_tiles == 0 {
            continue;
        }
        if !as_made(map) {
            fill_one(world, entity);
            continue;
        }
        let map = world.get_mut::<TileMap>(entity).expect("found with one");
        (map.tiles, map.made_tiles) = (Vec::new(), 0);
        note(world, entity, 0);
    }
}

/// Makes `entity`'s map before its prefab takes its last generator away ([`Hooks::refits`]), because
/// removing a generator keeps the tiles, and nothing makes them after.
fn refits(world: &mut World, entity: Entity, changed: &[ComponentId], gone: &[ComponentId]) {
    let map = world.component::<TileMap>();
    let goes = |component: Option<ComponentId>| component.is_some_and(|it| gone.contains(&it));
    let stays = |component: Option<ComponentId>, has: bool| {
        component.is_some_and(|it| changed.contains(&it) || (has && !gone.contains(&it)))
    };
    let (side, terrain) = (
        world.component::<TileGen>(),
        world.component::<TerrainGen>(),
    );
    if goes(map)
        || stays(side, world.get::<TileGen>(entity).is_some())
        || stays(terrain, world.get::<TerrainGen>(entity).is_some())
    {
        return;
    }
    if (world.get::<TileMap>(entity)).is_some_and(|map| map.tiles.is_empty()) {
        fill_one(world, entity);
    }
}

/// The maps that [`fill`] fills.
fn stale(world: &World) -> Vec<Entity> {
    let mut stale: Vec<Entity> = Vec::new();
    if world.component::<TileGen>().is_some() {
        let maps = world.query::<(Entity, &TileGen, &TileMap)>();
        let maps = maps.filter(|&(_, it, map)| Generator::from(it).needs_fill(map));
        stale.extend(maps.map(|(entity, ..)| entity));
    }
    if world.component::<TerrainGen>().is_some() {
        let maps = world.query::<(Entity, &TerrainGen, &TileMap)>();
        // A map with both generators is its `TileGen`'s.
        let maps = maps.filter(|&(entity, it, map)| {
            Generator::from(it).needs_fill(map) && world.get::<TileGen>(entity).is_none()
        });
        stale.extend(maps.map(|(entity, ..)| entity));
    }
    stale
}

/// The work of [`fill`], or for `only` that of [`fill_one`].
fn fill_maps(world: &mut World, only: Option<Entity>) {
    let stale = match only {
        // Not found among every map: an edit may fill thousands, one at a time.
        Some(entity) => {
            let map = Generator::of(world, entity).zip(world.get::<TileMap>(entity));
            let needs = map.is_some_and(|(generator, map)| generator.needs_fill(map));
            needs.then_some(entity).into_iter().collect()
        }
        None => stale(world),
    };
    for entity in stale {
        let generator = Generator::of(world, entity).expect("found with one");
        let map = world.get::<TileMap>(entity).expect("found with one");
        let digest = generator.digest();
        let made_tiles = if as_made(map) {
            let tiles = generator.generate();
            let made_tiles = tiles_digest(&tiles);
            let map = world.get_mut::<TileMap>(entity).expect("found with one");
            (map.tiles, map.made_tiles) = (tiles, made_tiles);
            made_tiles
        } else {
            let id = world.id(entity).expect("found alive");
            // Without digests, no generator has filled the map or let its tiles be, so none
            // changed: its first one came, or a file written by hand gives both.
            if (generator.made(), map.made_tiles) == (0, 0) {
                info!(
                    entity = %id,
                    "Entity {id}'s TileMap has tiles its generator didn't make, so the map keeps \
                     them; empty them to have it made"
                );
            } else {
                warn!(
                    code = codes::TILE_GEN_KEPT.as_str(),
                    entity = %id,
                    "Entity {id}'s generator changed, but its TileMap was drawn on or dug, so the \
                     map keeps its tiles; empty them to have it made again"
                );
            }
            map.made_tiles
        };
        note(world, entity, digest ^ made_tiles);
    }
}

/// Sets the `made` of `entity`'s generator.
fn note(world: &mut World, entity: Entity, made: u64) {
    if let Some(generator) = world.get_mut::<TileGen>(entity) {
        generator.made = made;
    } else if let Some(generator) = world.get_mut::<TerrainGen>(entity) {
        generator.made = made;
    }
}

/// Whether `map`'s tiles are those a generator last made, or none, so making them again loses
/// nothing.
fn as_made(map: &TileMap) -> bool {
    map.tiles.is_empty() || map.made_tiles == tiles_digest(&map.tiles)
}

/// A digest of a map's `tiles`, never 0.
fn tiles_digest(tiles: &[String]) -> u64 {
    let rows = tiles.iter().fold(0xa409_3822_299f_31d0, |state, row| {
        let state = mix(state ^ row.len() as u64);
        row.as_bytes().chunks(8).fold(state, |state, chunk| {
            let mut word = [0; 8];
            word[..chunk.len()].copy_from_slice(chunk);
            mix(state ^ u64::from_le_bytes(word))
        })
    });
    rows | 1
}

/// `value`, the value of `entity`'s `component`, as a scene saves it: a map as a generator made it
/// without its tiles, which its [`TileGen`] or [`TerrainGen`] makes again as the scene loads, and
/// `made_tiles` and the generator's `made` 0. So a scene saves alike before and after its map
/// fills ([`Hooks::saved`]). A map drawn on or dug since saves whole.
///
/// So does a map whose generator is gone, as if it were drawn by hand: `made_tiles` 0, so that no
/// generator replaces its tiles once the scene loads.
fn saved(world: &World, entity: Entity, component: ComponentId, value: Value) -> Value {
    let map = Some(component) == world.component::<TileMap>();
    let generator = Some(component) == world.component::<TileGen>()
        || Some(component) == world.component::<TerrainGen>();
    let generated = Generator::of(world, entity).is_some();
    let made = || !generated || world.get::<TileMap>(entity).is_none_or(as_made);
    match value {
        Value::Struct(mut fields) if (map || generator) && made() => {
            for (name, field) in &mut fields {
                match &**name {
                    "tiles" if map && generated => *field = Value::List(Vec::new()),
                    "made_tiles" if map => *field = Value::UInt(0),
                    "made" if generator => *field = Value::UInt(0),
                    _ => {}
                }
            }
            Value::Struct(fields)
        }
        value => value,
    }
}

/// The map's tiles for `made_tiles` and a generator's `made`, which say what made them
/// ([`Hooks::tells_of`]).
fn tells_of(
    world: &World,
    component: ComponentId,
    field: &str,
) -> Option<(ComponentId, &'static str)> {
    let map = world.component::<TileMap>()?;
    let made = match field {
        "made_tiles" => component == map,
        "made" => {
            Some(component) == world.component::<TileGen>()
                || Some(component) == world.component::<TerrainGen>()
        }
        _ => false,
    };
    made.then_some((map, "tiles"))
}

/// `symbol`'s one character, else `or`.
fn one(symbol: &str, or: char) -> char {
    let mut chars = symbol.chars();
    match (chars.next(), chars.next()) {
        (Some(symbol), None) => symbol,
        _ => or,
    }
}

/// A hash of `row`'s bytes, for tests that every platform makes the same map.
#[cfg(test)]
fn hash_row(row: &str) -> u64 {
    (row.bytes()).fold(0x243f_6a88_85a3_08d3, |hash, byte| {
        mix(hash ^ u64::from(byte))
    })
}

/// splitmix64's finalizer.
pub fn mix(x: u64) -> u64 {
    let mut x = x.wrapping_add(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// A number from 0 up to 1 for lattice point `x`, `y` of `seed`.
fn lattice(seed: u64, x: i64, y: i64) -> f32 {
    let hash = mix(seed ^ mix(x as u64 ^ mix(y as u64)));
    (hash >> 40) as f32 / (1u64 << 24) as f32
}

/// Smoothstep's curve: from 0 to 1 with no slope at either end.
fn smooth(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

/// How far `at` is through its cell of `period`, and the cell.
fn cell(at: i64, period: i64) -> (i64, f32) {
    (
        at.div_euclid(period),
        at.rem_euclid(period) as f32 / period as f32,
    )
}

/// Value noise along a line at `x`, with lattice points `period` apart: from 0 up to 1.
fn noise1(seed: u64, x: i64, period: i64) -> f32 {
    let (cell, t) = cell(x, period);
    let [a, b] = [lattice(seed, cell, 0), lattice(seed, cell + 1, 0)];
    a + (b - a) * smooth(t)
}

/// Value noise at `x`, `y`, with lattice points `periods[0]` apart across and `periods[1]` down:
/// from 0 up to 1.
fn value2(seed: u64, x: i64, y: i64, [across, down]: [i64; 2]) -> f32 {
    let ((cx, tx), (cy, ty)) = (cell(x, across), cell(y, down));
    let corner = |dx, dy| lattice(seed, cx + dx, cy + dy);
    let (sx, sy) = (smooth(tx), smooth(ty));
    let top = corner(0, 0) + (corner(1, 0) - corner(0, 0)) * sx;
    let bottom = corner(0, 1) + (corner(1, 1) - corner(0, 1)) * sx;
    top + (bottom - top) * sy
}

/// Two octaves of [`value2`], the second's lattice half as far apart and half as strong: from 0
/// up to 1.
fn noise2(seed: u64, x: i64, y: i64, periods: [i64; 2]) -> f32 {
    let halved = periods.map(|period| (period / 2).max(1));
    (value2(seed, x, y, periods) * 2.0 + value2(mix(seed), x, y, halved)) / 3.0
}

/// The value [`noise2`] passes at about `share` of places, from 0 to 1: its measured quantiles,
/// joined by lines.
fn threshold(share: f32) -> f32 {
    const QUANTILES: [(f32, f32); 10] = [
        (0.0, 1.0),
        (0.003, 0.9),
        (0.012, 0.85),
        (0.031, 0.8),
        (0.067, 0.75),
        (0.123, 0.7),
        (0.199, 0.65),
        (0.291, 0.6),
        (0.508, 0.5),
        (1.0, 0.0),
    ];
    let share = if share.is_nan() {
        0.0
    } else {
        share.clamp(0.0, 1.0)
    };
    let above = QUANTILES
        .iter()
        .position(|&(at, _)| at >= share)
        .unwrap_or(9)
        .max(1);
    let ((a, low), (b, high)) = (QUANTILES[above - 1], QUANTILES[above]);
    low + (high - low) * (share - a) / (b - a)
}
