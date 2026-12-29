//! Tile maps: grids of a sheet's cells, written as text, whose solid tiles collide in 2D physics.

use std::ops::Range;
use std::sync::{Arc, OnceLock};

use gg_core::math::{UVec2, Vec2, Vec3, Vec4};
use gg_renderer::{Sampler, Texture};

use crate::{Component, Entity, EntityId, Joins, Reflect, World};

/// A grid of tiles, each a cell of a sheet, drawn as sprites a unit square each.
///
/// The map is text: `tiles` holds a string per row, top row first, and a character per tile. The
/// `legend` says what each character draws and whether it's solid. A space, and a character the
/// legend lacks, is no tile. So an agent or a person edits a room by editing its rows.
///
/// - **Placement.** Column `c` of row `r` covers x from `c` to `c + 1` and y from `-r - 1` to
///   `-r`, in the entity's space. So the map's top left is at its entity's origin, and rows go
///   down. [`TileMap::tile_at`] and [`TileMap::middle`] convert.
/// - **Drawing.** Tiles draw before the entity's z's sprites, in row order, then column order. The
///   entity's [`Tint`](crate::Tint) and `color` multiply each tile's sheet colors.
/// - **Baked sheets.** A sheet with a `.sheet` beside its file, as `gg art bake` writes, draws by
///   that description: its cells lie inside their gutters, stand on their tiles at their size, so
///   a cliff or a tree rises over the rows behind it, and are lit by its normal and surface maps.
/// - **Collision.** On an entity with a [`RigidBody2D`](crate::RigidBody2D), the solid tiles
///   collide as one collider of boxes, each a run of solid tiles merged into a rectangle. It's in
///   the groups `membership` says and meets those `filter` says, like a
///   [`BoxCollider2D`](crate::BoxCollider2D). A map changed while the game runs is taken in at
///   the next step.
/// - **Variants and frames.** A [`Tile`] of several `variants` picks one by its column and row, so
///   a floor looks worn without a character per look. One of several `frames` plays them at
///   `rate` a second, as drawn, like a torch's flame. Neither reaches the world or its hash.
/// - **Glow.** A [`Tile`] with a `glow` draws its colors times it, past every light, so lava and
///   fire bloom.
/// - **Joins.** A [`Tile`] that [`Joins`] its neighbors by their sides picks its cell by which
///   are alike, so walls connect. Ground tiles draw on the dual grid, between tiles, so coasts
///   round, and draw before every object. An object's `under` tile draws beneath it.
/// - **Walls.** For walls seen from above and in front, give one character [`Joins::Walls`] and type
///   it where the wall stands. Its top, its face and every join draw themselves.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct TileMap {
    /// The sheet the tiles are cells of. `None` is the engine's white texture, so each tile is a
    /// square of its tint.
    pub sheet: Option<Texture>,
    /// Cells across the sheet, edge to edge, like a [`Flipbook`](crate::Flipbook)'s. A baked
    /// sheet's description lays its cells out instead.
    #[reflect(min = 1, default = 1)]
    pub columns: u32,
    /// Cells down the sheet, unless it's a baked sheet.
    #[reflect(min = 1, default = 1)]
    pub rows: u32,
    /// The map: a string per row, top row first, a character per tile.
    pub tiles: Vec<String>,
    /// What each character draws. Of two entries for one character, the first counts.
    pub legend: TileLegend,
    /// Linear RGBA multiplying every tile's colors. White by default.
    #[reflect(color, default = Vec4::ONE)]
    pub color: Vec4,
    /// How the sheet is sampled: [`Sampler::NearestClamp`] by default, for pixel art.
    #[reflect(default = Sampler::NearestClamp)]
    pub sampler: Sampler,
    /// The groups its solid tiles are in, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub membership: u32,
    /// The groups whose colliders its solid tiles meet, a bit for each: all by default.
    #[reflect(default = u32::MAX, hashed_when_set)]
    pub filter: u32,
    /// A digest of the tiles a [`TileGen`](crate::TileGen) or a [`TerrainGen`](crate::TerrainGen)
    /// last filled it with, 0 before one has. By it, a generator tells them from tiles drawn or dug
    /// since, which it keeps.
    #[reflect(default = 0, hashed_when_set)]
    pub made_tiles: u64,
}

impl Default for TileMap {
    fn default() -> Self {
        Self {
            sheet: None,
            columns: 1,
            rows: 1,
            tiles: Vec::new(),
            legend: TileLegend::default(),
            color: Vec4::ONE,
            sampler: Sampler::NearestClamp,
            membership: u32::MAX,
            filter: u32::MAX,
            made_tiles: 0,
        }
    }
}

/// What a [`TileMap`]'s character draws, and whether it collides.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Tile {
    /// The character, one of the map's. A string of another length matches no tile.
    pub symbol: String,
    /// The sheet's cell it draws, counted row by row from the top left. Past the sheet's last
    /// cell, it draws the last.
    pub cell: u32,
    /// Looks to pick from: `cell` and the cells after it. Each tile's column and row pick one, the
    /// same each frame.
    #[reflect(min = 1, default = 1)]
    pub variants: u32,
    /// Frames to play, each `variants` cells after the last.
    #[reflect(min = 1, default = 1)]
    pub frames: u32,
    /// Frames a second. At 0 it shows its first frame.
    #[reflect(min = 0.0, default = 4.0)]
    pub rate: f32,
    /// How bright it shows, as times its colors, whatever light reaches it: 0 (default) for a tile
    /// that light shades.
    ///
    /// Past 1 it blooms, as lava and fire do. It takes no tile light, level shade or light of the
    /// frame's. It lights nothing: a [`TileLight`](crate::TileLight)'s shine for its character
    /// lights the tiles round it.
    #[reflect(min = 0.0)]
    pub glow: f32,
    /// Whether it collides, as a wall does.
    pub solid: bool,
    /// How it picks its cell by its neighbors, and whether it's ground: an object alone, by
    /// default.
    pub joins: Joins,
    /// The other characters that join it as its own does: for [`Joins::Sides`].
    pub joins_with: String,
    /// The character of the tile under an object: none for none. Ground under it draws as the
    /// ground of its tile, so its edges meet the ground round it. An object under it draws its
    /// whole cell first.
    pub under: String,
}

impl Default for Tile {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            cell: 0,
            variants: 1,
            frames: 1,
            rate: 4.0,
            glow: 0.0,
            solid: false,
            joins: Joins::Alone,
            joins_with: String::new(),
            under: String::new(),
        }
    }
}

impl Tile {
    /// A tile of `symbol` drawing `cell`, neither solid nor varied.
    pub fn new(symbol: char, cell: u32) -> Self {
        Self {
            symbol: symbol.into(),
            cell,
            ..Self::default()
        }
    }

    /// This tile, solid.
    #[must_use]
    pub fn solid(self) -> Self {
        Self {
            solid: true,
            ..self
        }
    }

    /// Whether it's the tile of `symbol`.
    fn is(&self, symbol: char) -> bool {
        let mut chars = self.symbol.chars();
        chars.next() == Some(symbol) && chars.next().is_none()
    }

    /// This tile, joined to its neighbors as `joins` says, those of `with` too, over the tile of
    /// `under`.
    #[must_use]
    pub fn joined(self, joins: Joins, with: &str, under: &str) -> Self {
        Self {
            joins,
            joins_with: with.into(),
            under: under.into(),
            ..self
        }
    }
}

/// `text`'s one character, if it's one.
#[doc(hidden)]
pub fn one(text: &str) -> Option<char> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(symbol), None) => Some(symbol),
        _ => None,
    }
}

/// Columns and rows of a map, each from the first up to the last, left out. The rest of the map is
/// outside.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Window {
    pub(crate) columns: [u32; 2],
    pub(crate) rows: [u32; 2],
}

impl Window {
    /// The whole map, however large.
    pub(crate) const ALL: Self = Self {
        columns: [0, u32::MAX],
        rows: [0, u32::MAX],
    };
}

#[cfg(test)]
thread_local! {
    /// The characters [`Lookup`]s compared on this thread, as they were made and looked in, for
    /// tests.
    static LOOKED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// The lookups made of legends ([`Lookup::new`]), for tests of what a call reads.
    pub static LOOKUPS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Counts `count` of a [`Lookup`]'s comparisons in a test. Nothing otherwise.
fn looked(count: u64) {
    #[cfg(test)]
    LOOKED.with(|looked| looked.set(looked.get() + count));
    #[cfg(not(test))]
    let _ = count;
}

/// The characters [`Lookup`]s compared on this thread while `run` ran, as they were made and
/// looked in, and what it returned.
#[cfg(test)]
pub(crate) fn looks<R>(run: impl FnOnce() -> R) -> (u64, R) {
    let before = LOOKED.with(std::cell::Cell::get);
    let returned = run();
    (LOOKED.with(std::cell::Cell::get) - before, returned)
}

/// The most sorted characters a [`Lookup`] holds without allocating.
const IN_PLACE: usize = 256;

/// A tile legend: a list of [`Tile`]s whose symbol lookup table is cached across reads.
///
/// Any mutable access invalidates the cache so the next lookup rebuilds it. To reflection, scene
/// files, snapshots and the world's hash it is a list of [`Tile`]s.
#[derive(Debug, Default)]
pub struct TileLegend {
    tiles: Vec<Tile>,
    cached: OnceLock<Arc<LookupTable>>,
}

impl TileLegend {
    /// A lookup of this legend's tiles, built on first use and cached until the legend mutates.
    #[doc(hidden)]
    pub fn lookup(&self) -> Lookup<'_> {
        let table = self
            .cached
            .get_or_init(|| Arc::new(LookupTable::build(&self.tiles)));
        Lookup::from_cached(&self.tiles, table)
    }
}

impl Clone for TileLegend {
    fn clone(&self) -> Self {
        let cached = match self.cached.get() {
            Some(table) => OnceLock::from(Arc::clone(table)),
            None => OnceLock::new(),
        };
        Self {
            tiles: self.tiles.clone(),
            cached,
        }
    }

    fn clone_from(&mut self, source: &Self) {
        self.tiles.clone_from(&source.tiles);
        self.cached = match source.cached.get() {
            Some(table) => OnceLock::from(Arc::clone(table)),
            None => OnceLock::new(),
        };
    }
}

impl PartialEq for TileLegend {
    fn eq(&self, other: &Self) -> bool {
        self.tiles == other.tiles
    }
}

impl From<Vec<Tile>> for TileLegend {
    fn from(tiles: Vec<Tile>) -> Self {
        Self {
            tiles,
            cached: OnceLock::new(),
        }
    }
}

impl FromIterator<Tile> for TileLegend {
    fn from_iter<I: IntoIterator<Item = Tile>>(iter: I) -> Self {
        Self::from(Vec::from_iter(iter))
    }
}

impl std::ops::Deref for TileLegend {
    type Target = Vec<Tile>;

    fn deref(&self) -> &Vec<Tile> {
        &self.tiles
    }
}

impl std::ops::DerefMut for TileLegend {
    fn deref_mut(&mut self) -> &mut Vec<Tile> {
        self.cached.take();
        &mut self.tiles
    }
}

impl AsRef<[Tile]> for TileLegend {
    fn as_ref(&self) -> &[Tile] {
        &self.tiles
    }
}

impl<I: std::slice::SliceIndex<[Tile]>> std::ops::Index<I> for TileLegend {
    type Output = I::Output;

    fn index(&self, index: I) -> &Self::Output {
        &self.tiles[index]
    }
}

impl<I: std::slice::SliceIndex<[Tile]>> std::ops::IndexMut<I> for TileLegend {
    fn index_mut(&mut self, index: I) -> &mut Self::Output {
        self.cached.take();
        &mut self.tiles[index]
    }
}

impl IntoIterator for TileLegend {
    type Item = Tile;
    type IntoIter = std::vec::IntoIter<Tile>;

    fn into_iter(self) -> Self::IntoIter {
        self.tiles.into_iter()
    }
}

impl<'a> IntoIterator for &'a TileLegend {
    type Item = &'a Tile;
    type IntoIter = std::slice::Iter<'a, Tile>;

    fn into_iter(self) -> Self::IntoIter {
        self.tiles.iter()
    }
}

impl<'a> IntoIterator for &'a mut TileLegend {
    type Item = &'a mut Tile;
    type IntoIter = std::slice::IterMut<'a, Tile>;

    fn into_iter(self) -> Self::IntoIter {
        self.cached.take();
        self.tiles.iter_mut()
    }
}

/// A list of [`Tile`]s to reflection, scene files, snapshots and the world's hash.
impl Reflect for TileLegend {
    fn describe(types: &mut crate::reflect::Types) -> gg_core::Result<crate::reflect::Type> {
        Vec::<Tile>::describe(types)
    }

    fn to_value(&self) -> crate::reflect::Value {
        self.tiles.to_value()
    }

    fn from_value(value: &crate::reflect::Value) -> gg_core::Result<Self> {
        Vec::from_value(value).map(Self::from)
    }

    fn with_value(&self, value: &crate::reflect::Value) -> gg_core::Result<Self> {
        self.tiles.with_value(value).map(Self::from)
    }

    fn set_value(&mut self, value: &crate::reflect::Value) -> gg_core::Result<()> {
        self.cached.take();
        self.tiles.set_value(value)
    }

    fn part(&self, index: u32) -> Option<&dyn Reflect> {
        self.tiles.part(index)
    }

    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        self.cached.take();
        self.tiles.part_mut(index)
    }

    fn digest(&self, to: &mut crate::reflect::Digest<'_>) {
        self.tiles.digest(to);
    }

    fn entities_mut(&mut self, each: &mut dyn FnMut(&mut Entity)) {
        self.tiles.entities_mut(each);
    }

    fn placeholder() -> gg_core::Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> gg_core::Result<Self> {
        Ok(self.clone())
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> gg_core::Result<()> {
        let other = crate::reflect::downcast_ref::<Self>(source)?;
        self.clone_from(other);
        Ok(())
    }

    fn as_list_mut(&mut self) -> Option<crate::reflect::ListTarget<'_>> {
        self.cached.take();
        self.tiles.as_list_mut()
    }
}

/// Deterministic 64-bit digest of every tile's visual and collision fields.
fn legend_digest(legend: &[Tile]) -> u64 {
    use crate::tile_gen::mix;

    let mix_str = |mut state: u64, text: &str| {
        state = mix(state ^ (text.len() as u64));
        for chunk in text.as_bytes().chunks(8) {
            let mut word = 0u64;
            for (i, &byte) in chunk.iter().enumerate() {
                word |= u64::from(byte) << (i * 8);
            }
            state = mix(state ^ word);
        }
        state
    };
    let mut state = mix(legend.len() as u64);
    for tile in legend {
        // Destructure by field so any field added to `Tile` is included.
        let Tile {
            symbol,
            cell,
            variants,
            frames,
            rate,
            glow,
            solid,
            joins,
            joins_with,
            under,
        } = tile;
        state = mix_str(state, symbol);
        state = mix(state ^ (u64::from(*cell) | u64::from(*variants) << 32));
        state = mix(state ^ (u64::from(*frames) | u64::from(rate.to_bits()) << 32));
        state = mix(state
            ^ (u64::from(glow.to_bits())
                | u64::from(*solid) << 32
                | u64::from(*joins as u8) << 33));
        state = mix_str(state, joins_with);
        state = mix_str(state, under);
    }
    state
}

/// Finds `symbol`'s ground tile index using `index_of`.
fn ground_slow(
    legend: &[Tile],
    index_of: impl Fn(char) -> Option<usize>,
    symbol: char,
) -> Option<u16> {
    let index = index_of(symbol)?;
    let tile = &legend[index];
    let index = match tile.joins.ground() {
        true => index,
        false => index_of(one(&tile.under)?)?,
    };
    let ground = legend[index].joins.ground() && index < usize::from(Lookup::NONE);
    ground.then_some(index as u16)
}

/// Cached symbol-to-tile tables for a [`TileLegend`], shared across lookups and clones until
/// mutated.
#[derive(Debug)]
struct LookupTable {
    ascii: [u16; 128],
    grounds: [u16; 128],
    sorted: Box<[(char, u32)]>,
    has_ground: bool,
    has_sides: bool,
    has_animated: bool,
    digest: u64,
}

impl LookupTable {
    fn build(legend: &[Tile]) -> Self {
        #[cfg(any(test, feature = "testing"))]
        LOOKUPS.with(|made| made.set(made.get() + 1));
        let mut ascii = [Lookup::NONE; 128];
        let mut has_ground = false;
        let mut has_sides = false;
        let mut has_animated = false;
        // Last to first, so the first for a character counts.
        for (index, tile) in legend.iter().enumerate().rev() {
            has_ground |= tile.joins.ground();
            has_sides |= tile.joins == Joins::Sides;
            has_animated |= tile.frames > 1 && tile.rate > 0.0 && tile.rate.is_finite();
            if let Some(symbol) = one(&tile.symbol)
                && symbol.is_ascii()
                && index < usize::from(Lookup::NONE)
            {
                ascii[symbol as usize] = index as u16;
            }
        }
        let sorted = if legend.len() > Lookup::SCAN {
            let whole = legend.len() >= usize::from(Lookup::NONE);
            let mut entries: Vec<(char, u32)> = (0u32..)
                .zip(legend)
                .filter_map(|(index, tile)| {
                    let symbol = one(&tile.symbol)?;
                    (whole || !symbol.is_ascii()).then_some((symbol, index))
                })
                .collect();
            if !entries.is_empty() {
                // Stable, so each character's first tile leads its run, and the rest of the run
                // goes.
                entries.sort_by(|a, b| {
                    looked(1);
                    a.0.cmp(&b.0)
                });
                entries.dedup_by_key(|&mut (symbol, _)| symbol);
            }
            entries.into_boxed_slice()
        } else {
            Box::default()
        };
        let mut table = Self {
            ascii,
            grounds: [Lookup::NONE; 128],
            sorted,
            has_ground,
            has_sides,
            has_animated,
            digest: legend_digest(legend),
        };
        if has_ground {
            for byte in 0..128u8 {
                let ground = ground_slow(legend, |c| table.index(legend, c), char::from(byte));
                table.grounds[usize::from(byte)] = ground.unwrap_or(Lookup::NONE);
            }
        }
        table
    }

    fn index(&self, legend: &[Tile], symbol: char) -> Option<usize> {
        if symbol.is_ascii() && legend.len() < usize::from(Lookup::NONE) {
            let index = self.ascii[symbol as usize];
            return (index != Lookup::NONE).then_some(usize::from(index));
        }
        if legend.len() <= Lookup::SCAN {
            return legend.iter().position(|tile| {
                looked(1);
                tile.is(symbol)
            });
        }
        let found = Lookup::search(&self.sorted, symbol);
        found.ok().map(|at| self.sorted[at].1 as usize)
    }
}

/// Stack-allocated symbol-to-tile tables for [`Lookup::new`] on an uncached slice.
#[derive(Clone)]
struct StackTable {
    ascii: [u16; 128],
    grounds: [u16; 128],
    in_place: [(char, u32); IN_PLACE],
    held: u16,
    spilled: Option<Arc<[(char, u32)]>>,
    has_ground: bool,
    has_sides: bool,
    has_animated: bool,
    digest: u64,
}

impl StackTable {
    fn build(legend: &[Tile]) -> Self {
        #[cfg(any(test, feature = "testing"))]
        LOOKUPS.with(|made| made.set(made.get() + 1));
        let mut ascii = [Lookup::NONE; 128];
        let mut has_ground = false;
        let mut has_sides = false;
        let mut has_animated = false;
        // Last to first, so the first for a character counts.
        for (index, tile) in legend.iter().enumerate().rev() {
            has_ground |= tile.joins.ground();
            has_sides |= tile.joins == Joins::Sides;
            has_animated |= tile.frames > 1 && tile.rate > 0.0 && tile.rate.is_finite();
            if let Some(symbol) = one(&tile.symbol)
                && symbol.is_ascii()
                && index < usize::from(Lookup::NONE)
            {
                ascii[symbol as usize] = index as u16;
            }
        }
        let mut table = Self {
            ascii,
            grounds: [Lookup::NONE; 128],
            in_place: [('\0', 0); IN_PLACE],
            held: 0,
            spilled: None,
            has_ground,
            has_sides,
            has_animated,
            digest: legend_digest(legend),
        };
        if legend.len() > Lookup::SCAN {
            table.sort(legend);
        }
        if has_ground {
            for byte in 0..128u8 {
                let ground = ground_slow(legend, |c| table.index(legend, c), char::from(byte));
                table.grounds[usize::from(byte)] = ground.unwrap_or(Lookup::NONE);
            }
        }
        table
    }

    /// Sorts the legend's characters that `ascii` doesn't hold into `in_place`, or into `spilled`
    /// past [`IN_PLACE`] of them.
    fn sort(&mut self, legend: &[Tile]) {
        let whole = legend.len() >= usize::from(Lookup::NONE);
        let symbols = (0u32..).zip(legend).filter_map(move |(index, tile)| {
            let symbol = one(&tile.symbol)?;
            (whole || !symbol.is_ascii()).then_some((symbol, index))
        });
        // First to last, so each character keeps its first tile.
        for (symbol, index) in symbols.clone() {
            let held = usize::from(self.held);
            let Err(at) = Lookup::search(&self.in_place[..held], symbol) else {
                continue;
            };
            if held == IN_PLACE {
                let mut spilled: Vec<(char, u32)> = symbols.collect();
                // Stable, so each character's first tile leads its run, and the rest of the run
                // goes.
                spilled.sort_by(|a, b| {
                    looked(1);
                    a.0.cmp(&b.0)
                });
                spilled.dedup_by_key(|&mut (symbol, _)| symbol);
                self.spilled = Some(Arc::from(spilled));
                return;
            }
            self.in_place.copy_within(at..held, at + 1);
            self.in_place[at] = (symbol, index);
            self.held += 1;
        }
    }

    fn index(&self, legend: &[Tile], symbol: char) -> Option<usize> {
        if symbol.is_ascii() && legend.len() < usize::from(Lookup::NONE) {
            let index = self.ascii[symbol as usize];
            return (index != Lookup::NONE).then_some(usize::from(index));
        }
        if legend.len() <= Lookup::SCAN {
            return legend.iter().position(|tile| {
                looked(1);
                tile.is(symbol)
            });
        }
        let held = &self.in_place[..usize::from(self.held)];
        let sorted = self.spilled.as_deref().unwrap_or(held);
        let found = Lookup::search(sorted, symbol);
        found.ok().map(|at| sorted[at].1 as usize)
    }
}

#[expect(
    clippy::large_enum_variant,
    reason = "Lookup::new keeps its stack table inline without allocating; TileLegend::lookup borrows a cached LookupTable"
)]
#[derive(Clone)]
enum Table<'m> {
    Borrowed(&'m LookupTable),
    Owned(StackTable),
}

/// What each character of a legend is: the index of its tile, the legend's first for it.
///
/// It finds an ASCII character's tile and ground in tables. It finds any other's by going through
/// a legend of at most [`SCAN`](Self::SCAN) tiles, and by a binary search of a longer one's
/// one-character symbols, sorted as it's made. So a lookup costs at most `SCAN` comparisons or the
/// log of the legend's length, and a legend's text can't make each tile of a map go through it all.
///
/// [`TileLegend::lookup`] borrows a cached table built once per mutation with zero per-frame
/// allocations. [`Lookup::new`] builds a stack table holding up to [`IN_PLACE`] sorted characters
/// in place (2 KB), spilling to the heap only past that.
#[doc(hidden)]
#[derive(Clone)]
pub struct Lookup<'m> {
    table: Table<'m>,
    legend: &'m [Tile],
}

impl<'m> Lookup<'m> {
    /// No tile, in `ascii`.
    const NONE: u16 = u16::MAX;

    /// The most tiles of a legend that a lookup outside ASCII goes through one by one.
    const SCAN: usize = 32;

    #[doc(hidden)]
    pub fn new(legend: &'m [Tile]) -> Self {
        Self {
            table: Table::Owned(StackTable::build(legend)),
            legend,
        }
    }

    fn from_cached(legend: &'m [Tile], table: &'m LookupTable) -> Self {
        Self {
            table: Table::Borrowed(table),
            legend,
        }
    }

    /// Where `symbol` is in `sorted`, or where it would go.
    fn search(sorted: &[(char, u32)], symbol: char) -> Result<usize, usize> {
        sorted.binary_search_by(|&(at, _)| {
            looked(1);
            at.cmp(&symbol)
        })
    }

    /// Whether any tile is ground ([`Joins::ground`]).
    #[doc(hidden)]
    pub fn has_ground(&self) -> bool {
        match &self.table {
            Table::Borrowed(table) => table.has_ground,
            Table::Owned(table) => table.has_ground,
        }
    }

    /// Whether any tile joins by its sides ([`Joins::Sides`]).
    #[doc(hidden)]
    pub fn has_sides(&self) -> bool {
        match &self.table {
            Table::Borrowed(table) => table.has_sides,
            Table::Owned(table) => table.has_sides,
        }
    }

    /// A deterministic 64-bit digest of every tile in the legend.
    #[doc(hidden)]
    pub fn digest(&self) -> u64 {
        match &self.table {
            Table::Borrowed(table) => table.digest,
            Table::Owned(table) => table.digest,
        }
    }

    /// Whether any tile in the legend animates across frames.
    #[doc(hidden)]
    pub fn has_animated(&self) -> bool {
        match &self.table {
            Table::Borrowed(table) => table.has_animated,
            Table::Owned(table) => table.has_animated,
        }
    }

    /// The index of `symbol`'s ground in the legend: its tile's if that's ground, else its
    /// `under` tile's if that is.
    #[doc(hidden)]
    pub fn ground(&self, symbol: char) -> Option<u16> {
        match symbol.is_ascii() {
            true => {
                let grounds = match &self.table {
                    Table::Borrowed(table) => &table.grounds,
                    Table::Owned(table) => &table.grounds,
                };
                Some(grounds[symbol as usize]).filter(|&at| at != Self::NONE)
            }
            false => ground_slow(self.legend, |c| self.index(c), symbol),
        }
    }

    /// The legend's tile at `index`.
    #[doc(hidden)]
    pub fn at(&self, index: u16) -> &'m Tile {
        &self.legend[usize::from(index)]
    }

    /// `tile`'s `under` tile, if it's an object's: ground draws apart.
    #[doc(hidden)]
    pub fn under(&self, tile: &Tile) -> Option<&'m Tile> {
        let under = self.tile(one(&tile.under)?)?;
        (!tile.joins.ground() && !under.joins.ground()).then_some(under)
    }

    /// The index of `symbol`'s tile in the legend.
    #[doc(hidden)]
    pub fn index(&self, symbol: char) -> Option<usize> {
        match &self.table {
            Table::Borrowed(table) => table.index(self.legend, symbol),
            Table::Owned(table) => table.index(self.legend, symbol),
        }
    }

    /// `symbol`'s tile.
    #[doc(hidden)]
    pub fn tile(&self, symbol: char) -> Option<&'m Tile> {
        self.index(symbol).map(|index| &self.legend[index])
    }

    /// Whether `symbol`'s tile is solid.
    #[doc(hidden)]
    pub fn solid(&self, symbol: char) -> bool {
        self.tile(symbol).is_some_and(|tile| tile.solid)
    }
}

/// The entries of a legend of `legend` tiles that [`Lookup::new`] reads and compares, and its
/// lookups of the 128 ASCII characters' grounds, each counted as an entry. Each tile counts once.
/// A legend longer than [`Lookup::SCAN`] adds n·⌈log2 n⌉ for the sort of its characters.
/// A legend too long for its table adds all of them twice more for each ASCII character, as a
/// scan would find the character's tile and that tile's `under`.
pub(crate) fn lookup_entries(legend: usize) -> u64 {
    let n = legend as u64;
    let read = match n < u64::from(Lookup::NONE) {
        true => n,
        false => n.saturating_mul(257),
    };
    // `Lookup::sort`'s comparisons: a search for each character, and past `IN_PLACE` of them a
    // sort of all, about n·⌈log2 n⌉ either way.
    let sorted = match legend > Lookup::SCAN {
        true => n.saturating_mul(u64::from(u64::BITS - (n - 1).leading_zeros())),
        false => 0,
    };
    read.saturating_add(sorted).saturating_add(128)
}

/// The characters of `text` from column `from` up to column `to`, as many as it has.
///
/// A row that is ASCII as far as `to` is read by its bytes, without counting its characters.
#[doc(hidden)]
pub fn row_chars(text: &str, from: u32, to: u32) -> RowChars<'_> {
    let end = (to as usize).min(text.len());
    let bytes = &text.as_bytes()[..end];
    if bytes.is_ascii() {
        return RowChars::Ascii(bytes[(from as usize).min(end)..].iter());
    }
    let count = to.saturating_sub(from) as usize;
    RowChars::Other(text.chars().skip(from as usize).take(count))
}

/// Puts in `done` the [`TileMap::solid_rects`] of `rows`, each a row's characters from column
/// `at.x`, the first at row `at.y`, as if the rest of the map had none. `lookup` says which tiles
/// are solid.
pub(crate) fn solid_rects_of<C: Iterator<Item = char>>(
    lookup: &Lookup<'_>,
    rows: impl Iterator<Item = C>,
    at: UVec2,
    done: &mut Vec<[UVec2; 2]>,
) {
    done.clear();
    // Runs of the row above still open: start column, end column, top row.
    let mut open: Vec<(u32, u32, u32)> = Vec::new();
    let mut runs: Vec<(u32, u32)> = Vec::new();
    // A run open above that row `row` continues stays open. The rest close.
    let mut merge = |runs: &[(u32, u32)], row: u32| {
        open.retain(|&(from, to, top)| {
            let continued = runs.contains(&(from, to));
            if !continued {
                done.push([UVec2::new(from, top), UVec2::new(to - from, row - top)]);
            }
            continued
        });
        for &(from, to) in runs {
            if !open.iter().any(|&(f, t, _)| (f, t) == (from, to)) {
                open.push((from, to, row));
            }
        }
    };
    let mut row = at.y;
    for symbols in rows {
        runs.clear();
        let mut start = None;
        let mut column = at.x;
        for symbol in symbols {
            match (lookup.solid(symbol), start) {
                (true, None) => start = Some(column),
                (false, Some(from)) => {
                    runs.push((from, column));
                    start = None;
                }
                _ => {}
            }
            column += 1;
        }
        runs.extend(start.map(|from| (from, column)));
        merge(&runs, row);
        row += 1;
    }
    merge(&[], row);
    done.sort_unstable_by_key(|[at, _]| (at.y, at.x));
}

/// [`row_chars`]' iterator.
#[doc(hidden)]
pub enum RowChars<'t> {
    Ascii(std::slice::Iter<'t, u8>),
    Other(std::iter::Take<std::iter::Skip<std::str::Chars<'t>>>),
}

impl Iterator for RowChars<'_> {
    type Item = char;

    fn next(&mut self) -> Option<char> {
        match self {
            Self::Ascii(bytes) => bytes.next().map(|&byte| char::from(byte)),
            Self::Other(chars) => chars.next(),
        }
    }
}

impl TileMap {
    /// The tile of `symbol`, the legend's first for it.
    pub fn tile(&self, symbol: char) -> Option<&Tile> {
        self.legend.lookup().tile(symbol)
    }

    /// The character at `column` of `row`, if the map has one there.
    pub fn symbol(&self, column: u32, row: u32) -> Option<char> {
        let row = self.tiles.get(row as usize)?;
        row_chars(row, column, column.saturating_add(1)).next()
    }

    /// Puts `symbol` at `column` of `row`, and returns whether that changed the map.
    ///
    /// A row shorter than `column` is filled out with spaces, up to the map's widest row. A place
    /// past that, or below the last row, isn't set.
    pub fn set(&mut self, column: u32, row: u32, symbol: char) -> bool {
        let mut encoded = [0; 4];
        let with = &*symbol.encode_utf8(&mut encoded);
        match self.put(column, row, symbol) {
            Put::Nowhere => false,
            Put::Over(was) => {
                self.tiles[row as usize].replace_range(was, with);
                true
            }
            Put::After(spaces) => {
                let text = &mut self.tiles[row as usize];
                text.extend(std::iter::repeat_n(' ', spaces));
                text.push_str(with);
                true
            }
        }
    }

    /// The bytes [`set`](Self::set) would add to the map's rows: a row's spaces up to `column`,
    /// and `symbol`'s bytes past those of the character it replaces.
    pub(crate) fn set_bytes(&self, column: u32, row: u32, symbol: char) -> u64 {
        match self.put(column, row, symbol) {
            Put::Nowhere => 0,
            Put::Over(was) => symbol.len_utf8().saturating_sub(was.len()) as u64,
            Put::After(spaces) => (spaces + symbol.len_utf8()) as u64,
        }
    }

    /// Where [`set`](Self::set) puts `symbol` at `column` of `row`.
    fn put(&self, column: u32, row: u32, symbol: char) -> Put {
        let Some(text) = self.tiles.get(row as usize) else {
            return Put::Nowhere;
        };
        let at = column as usize;
        let found = match text.as_bytes().get(..=at).is_some_and(<[u8]>::is_ascii) {
            true => Some((at, char::from(text.as_bytes()[at]))),
            false => text.char_indices().nth(at),
        };
        match found {
            Some((_, was)) if was == symbol => Put::Nowhere,
            Some((start, was)) => Put::Over(start..start + was.len_utf8()),
            // Past its row's end is a space already.
            None if symbol == ' ' => Put::Nowhere,
            None => {
                let width = self.tiles.iter().map(|text| text.chars().count()).max();
                if at >= width.unwrap_or(0) {
                    return Put::Nowhere;
                }
                Put::After(at - text.chars().count())
            }
        }
    }

    /// The column and row of the tile holding `point`, in the entity's space, if it's on the map's
    /// grid: right of its left edge and below its top. A point on an edge between tiles is in the
    /// tile right of it or below it.
    pub fn tile_at(point: Vec2) -> Option<UVec2> {
        let (column, row) = (point.x.floor(), (-point.y).floor());
        let fits = |x: f32| (0.0..=u32::MAX as f32).contains(&x);
        (fits(column) && fits(row)).then(|| UVec2::new(column as u32, row as u32))
    }

    /// The middle of the tile at `column` of `row`, in the entity's space.
    pub fn middle(column: u32, row: u32) -> Vec2 {
        Vec2::new(column as f32 + 0.5, -(row as f32) - 0.5)
    }

    /// Whether the tile at `column` of `row` is solid. A place without a tile isn't.
    pub fn is_solid(&self, column: u32, row: u32) -> bool {
        let symbol = self.symbol(column, row);
        symbol
            .and_then(|symbol| self.tile(symbol))
            .is_some_and(|tile| tile.solid)
    }

    /// The solid tiles as rectangles, each its top left tile's column and row, then its columns
    /// and rows. They cover every solid tile once.
    ///
    /// Each row's runs of solid tiles merge with the runs of the same columns in the rows below.
    pub fn solid_rects(&self) -> Vec<[UVec2; 2]> {
        let mut done = Vec::new();
        self.solid_rects_in(Window::ALL, &mut done);
        done
    }

    /// Puts in `done` the [`solid_rects`](Self::solid_rects) of `window`'s tiles alone, as if the
    /// rest of the map had none.
    pub(crate) fn solid_rects_in(&self, window: Window, done: &mut Vec<[UVec2; 2]>) {
        self.solid_rects_by(&self.legend.lookup(), window, done);
    }

    /// [`solid_rects_in`](Self::solid_rects_in), by `lookup`, of the map's legend: one lookup for
    /// many windows.
    pub(crate) fn solid_rects_by(
        &self,
        lookup: &Lookup<'_>,
        window: Window,
        done: &mut Vec<[UVec2; 2]>,
    ) {
        let [first, end] = window.rows;
        let rows = u32::try_from(self.tiles.len()).unwrap_or(u32::MAX).min(end);
        let [from, to] = window.columns;
        let texts = self
            .tiles
            .get(first as usize..rows as usize)
            .unwrap_or_default();
        let texts = texts.iter().map(|text| row_chars(text, from, to));
        solid_rects_of(lookup, texts, UVec2::new(from, first), done);
    }

    /// Puts `with` in place of each solid tile whose middle is within `radius` of `at`, in the
    /// entity's space, and returns how many it replaced.
    ///
    /// It's how terrain is destroyed: a blast carves a round hole, and physics rebuilds the map's
    /// colliders at its next step. Tiles that aren't solid stay, so a hole carved twice changes
    /// nothing the second time. A point or radius that isn't finite, or a radius below 0, carves
    /// nothing.
    ///
    /// Determinism: plain f32 arithmetic, so every platform carves the same tiles.
    pub fn carve(&mut self, at: Vec2, radius: f32, with: char) -> u32 {
        let mut hit = Vec::new();
        self.reached(at, radius, |row, was| hit.push((row, was)));
        self.carve_hit(&hit, with)
    }

    /// Puts `with` in place of each tile of `hit`, as [`reached`](Self::reached) gives them, and
    /// returns how many.
    fn carve_hit(&mut self, hit: &[(usize, Range<usize>)], with: char) -> u32 {
        let mut encoded = [0; 4];
        let with = &*with.encode_utf8(&mut encoded);
        // Last to first, so each row's byte ranges still hold their tiles.
        for (row, was) in hit.iter().rev() {
            self.tiles[*row].replace_range(was.clone(), with);
        }
        hit.len() as u32
    }

    /// The rows [`carve`](Self::carve) at `at` within `radius` walks, as places in `tiles`, and
    /// the first and last columns in reach: `reached`'s, from the map's size and the arguments
    /// alone. `None` where it reaches none.
    fn carve_span(&self, at: Vec2, radius: f32) -> Option<(Range<usize>, u64, u64)> {
        if !(at.is_finite() && radius.is_finite() && radius >= 0.0) {
            return None;
        }
        let span = |from: f32| {
            let first = (from - radius - 0.5).ceil();
            let last = (from + radius - 0.5).floor();
            let first = if first > 0.0 { first as u64 } else { 0 };
            (last >= 0.0).then_some((first, last as u64))
        };
        let (Some((top, bottom)), Some((left, right))) = (span(-at.y), span(at.x)) else {
            return None;
        };
        if top > bottom || left > right {
            return None;
        }
        let end = usize::try_from(bottom.saturating_add(1)).unwrap_or(usize::MAX);
        let end = end.min(self.tiles.len());
        let start = usize::try_from(top).unwrap_or(usize::MAX).min(end);
        Some((start..end, left, right))
    }

    /// What [`carve`](Self::carve) at `at` within `radius` looks at before it steps along a row,
    /// from the lengths of the map's rows and legend alone: the rows in reach, and, where it
    /// reaches any, the legend's entries its lookup reads ([`lookup_entries`]).
    pub(crate) fn carve_reach(&self, at: Vec2, radius: f32) -> (u64, u64) {
        let rows = self
            .carve_span(at, radius)
            .map_or(0, |(rows, ..)| rows.len() as u64);
        let entries = match rows {
            0 => 0,
            _ => lookup_entries(self.legend.len()),
        };
        (rows, entries)
    }

    /// The most work [`carve`](Self::carve) at `at` within `radius` does along its rows in reach:
    /// the bytes it steps over, from each row's start to the last column in reach; the bytes it may
    /// move, a row's for each tile in reach of it that it replaces with a character of other bytes;
    /// and the legend's entries it may compare, all of them for each tile it looks at, more than a
    /// lookup of a character past ASCII compares ([`Lookup`]).
    pub(crate) fn carve_work(&self, at: Vec2, radius: f32) -> (u64, u64, u64) {
        let Some((rows, left, right)) = self.carve_span(at, radius) else {
            return (0, 0, 0);
        };
        let legend = self.legend.len() as u64;
        let (mut stepped, mut shifted, mut compared) = (0u64, 0u64, 0u64);
        for row in &self.tiles[rows] {
            let bytes = row.len() as u64;
            // A character takes up to 4 bytes.
            stepped = stepped.saturating_add(bytes.min(right.saturating_add(1).saturating_mul(4)));
            let tiles = (right - left).saturating_add(1).min(bytes);
            shifted = shifted.saturating_add(tiles.saturating_mul(bytes));
            compared = compared.saturating_add(tiles.saturating_mul(legend));
        }
        (stepped, shifted, compared)
    }

    /// Gives `each` each solid tile whose middle is within `radius` of `at`, in the entity's space:
    /// its row, and where its character's bytes lie in the row. Rows go down, and each row's tiles
    /// left to right.
    ///
    /// It reads the legend for its lookup only where it reaches a row ([`carve_reach`](
    /// Self::carve_reach)).
    fn reached(&self, at: Vec2, radius: f32, mut each: impl FnMut(usize, Range<usize>)) {
        // The rows and columns whose middles can be within reach, clamped to the map.
        let Some((rows, left, right)) = self.carve_span(at, radius) else {
            return;
        };
        if rows.is_empty() {
            return;
        }
        let columns = usize::try_from(left).unwrap_or(usize::MAX)
            ..=usize::try_from(right).unwrap_or(usize::MAX);
        let reach = radius * radius;
        let lookup = self.legend.lookup();
        for row in rows {
            let text = &self.tiles[row];
            let y = -(row as f32) - 0.5 - at.y;
            let mut places = (text.char_indices()).skip(*columns.start());
            let mut column = *columns.start();
            while column <= *columns.end() {
                let Some((start, symbol)) = places.next() else {
                    break;
                };
                let x = column as f32 + 0.5 - at.x;
                if lookup.solid(symbol) && x * x + y * y <= reach {
                    each(row, start..start + symbol.len_utf8());
                }
                column += 1;
            }
        }
    }

    /// The middle and size of each of [`solid_rects`](Self::solid_rects), in the entity's space,
    /// scaled across and up by `scale`.
    pub(crate) fn solid_boxes(&self, scale: Vec3) -> impl Iterator<Item = (Vec2, Vec2)> {
        let scale = scale.truncate();
        self.solid_rects().into_iter().map(move |[at, size]| {
            let size = size.as_vec2();
            let middle = Vec2::new(at.x as f32 + size.x / 2.0, -(at.y as f32) - size.y / 2.0);
            (middle * scale, size * scale)
        })
    }
}

/// `map`'s solid rectangles' middles and sizes in its entity's space, scaled across and up by
/// `scale`.
#[doc(hidden)]
pub fn solid_boxes(map: &TileMap, scale: Vec3) -> impl Iterator<Item = (Vec2, Vec2)> {
    map.solid_boxes(scale)
}

/// Carves every [`TileMap`] and [`TileWorld`](crate::TileWorld) at `at`, in the world, putting
/// `with` in place of each solid tile whose middle is within `radius`, and returns how many tiles it
/// replaced.
///
/// It's [`TileMap::carve`] in each map's space, and
/// [`TileWorld::carve`](crate::TileWorld::carve) in each world's: a map scaled by 0.25 loses four
/// times as many columns. A scaled map's radius follows its scale across.
pub fn carve_tiles(world: &mut World, at: Vec2, radius: f32, with: char) -> u32 {
    let hit = carve_reached(world, at, radius);
    carve_hit(world, at, radius, with, hit)
}

/// Each map's solid tiles [`carve_tiles`] at `at` within `radius` replaces: each map, and its
/// tiles' rows and bytes (`TileMap::reached`). It reads each legend once, for its lookup.
///
/// It walks every map, each placed in the world, and the rows in reach: a caller pays for those
/// first ([`carve_reach`], [`carve_work`]).
pub fn carve_reached(world: &World, at: Vec2, radius: f32) -> Carved {
    let mut maps = Vec::new();
    for_each_placed(world, at, radius, |entity, map, at, radius| {
        let mut hit = Vec::new();
        map.reached(at, radius, |row, was| hit.push((row, was)));
        maps.push((entity, hit));
    });
    maps
}

/// Each map's tiles a carve replaces, as [`carve_reached`] finds them.
pub(crate) type Carved = Vec<(Entity, Vec<(usize, Range<usize>)>)>;

/// [`carve_tiles`] of the maps' tiles `hit` ([`carve_reached`]): it carves every tile world at
/// `at` within `radius`, and puts `with` in place of each tile of `hit`.
pub fn carve_hit(world: &mut World, at: Vec2, radius: f32, with: char, hit: Carved) -> u32 {
    let (at_world, radius_world) = (at.as_dvec2(), f64::from(radius));
    let mut carved = crate::tile_world::carve_worlds(world, at_world, radius_world, with);
    for (entity, hit) in hit {
        let map = world.get_mut::<TileMap>(entity).expect("queried");
        carved += map.carve_hit(&hit, with);
    }
    carved
}

/// What [`carve_tiles`] at `at` within `radius` looks at in each map before it steps along a row.
///
/// It counts from what the world holds: the rows in reach, and the legend's entries a lookup reads
/// (`TileMap::carve_reach`). Tile worlds' legends are counted with their tiles
/// ([`carve_tiles_looked`](crate::tile_world::carve_tiles_looked)).
///
/// It walks every map, each placed in the world, as the carve does: a caller pays for that first.
pub fn carve_reach(world: &World, at: Vec2, radius: f32) -> (u64, u64) {
    let (mut rows, mut entries) = (0u64, 0u64);
    for_each_placed(world, at, radius, |_, map, at, radius| {
        let (reached, read) = map.carve_reach(at, radius);
        rows = rows.saturating_add(reached);
        entries = entries.saturating_add(read);
    });
    (rows, entries)
}

/// The most work [`carve_tiles`] at `at` within `radius` does along maps' rows in reach.
///
/// It counts from what the world holds: the bytes it steps over and may move, and the legend's
/// entries it may compare (`TileMap::carve_work`).
///
/// It walks the rows in reach: a caller pays for them first ([`carve_reach`]).
pub fn carve_work(world: &World, at: Vec2, radius: f32) -> (u64, u64, u64) {
    let (mut stepped, mut shifted, mut compared) = (0u64, 0u64, 0u64);
    for_each_placed(world, at, radius, |_, map, at, radius| {
        let (steps, moves, compares) = map.carve_work(at, radius);
        stepped = stepped.saturating_add(steps);
        shifted = shifted.saturating_add(moves);
        compared = compared.saturating_add(compares);
    });
    (stepped, shifted, compared)
}

/// Gives `each` every map, with `at` and `radius` in its space, as [`carve_tiles`] takes them.
fn for_each_placed(
    world: &World,
    at: Vec2,
    radius: f32,
    mut each: impl FnMut(Entity, &TileMap, Vec2, f32),
) {
    if world.component::<TileMap>().is_none() {
        return;
    }
    for (entity, map) in world.query::<(Entity, &TileMap)>() {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let placed = placed.matrix;
        let scale = placed.matrix3.x_axis.length();
        let local = (placed.inverse())
            .transform_point3(at.as_dvec2().extend(0.0))
            .truncate()
            .as_vec2();
        each(entity, map, local, (f64::from(radius) / scale) as f32);
    }
}

/// The most bytes [`carve_hit`] of `hit` within `radius` would add to the world's measure: each
/// map's tiles grown to `with`'s bytes, and the tile worlds' edits within reach.
pub fn carve_bytes(world: &World, hit: &Carved, radius: f32, with: char) -> u64 {
    let bytes = crate::tile_world::carve_bound(world, f64::from(radius));
    let with = with.len_utf8();
    let tiles = hit.iter().flat_map(|(_, hit)| hit);
    let grown = tiles.map(|(_, was)| with.saturating_sub(was.len()) as u64);
    grown.fold(bytes, u64::saturating_add)
}

/// The map whose tile holds `at`, in the world, with that tile's column and row: of the maps whose
/// rows reach `at`, the one of the lowest entity ID.
///
/// A map's rows reach a point right of its left edge, below its top and above its last row's
/// bottom, however long the row.
fn map_at(world: &World, at: Vec2) -> Option<(EntityId, Entity, UVec2)> {
    world.component::<TileMap>()?;
    let mut found: Option<(EntityId, Entity, UVec2)> = None;
    for (entity, map) in world.query::<(Entity, &TileMap)>() {
        let Ok(placed) = world.global_transform(entity) else {
            continue;
        };
        let local = (placed.matrix.inverse())
            .transform_point3(at.as_dvec2().extend(0.0))
            .truncate()
            .as_vec2();
        let Some(tile) = TileMap::tile_at(local).filter(|tile| (tile.y as usize) < map.tiles.len())
        else {
            continue;
        };
        let id = world.id(entity).expect("alive");
        if found.is_none_or(|(lowest, ..)| id < lowest) {
            found = Some((id, entity, tile));
        }
    }
    found
}

/// The tile holding `at`, in the world: a map's or a tile world's.
#[derive(Clone, Copy)]
pub enum Found {
    Map(Entity, UVec2),
    World(Entity, [i64; 2]),
}

impl Found {
    /// The map's or tile world's entity.
    pub fn entity(self) -> Entity {
        match self {
            Self::Map(entity, _) | Self::World(entity, _) => entity,
        }
    }
}

/// Where [`TileMap::set`] puts a character in its row.
enum Put {
    /// Nowhere: the character is there already, or the place is past the map.
    Nowhere,
    /// In place of the character whose bytes these are.
    Over(Range<usize>),
    /// At the row's end, after this many spaces.
    After(usize),
}

/// The tile holding `at`, in the world: of the maps whose rows reach it and the tile worlds, which
/// reach every point, the one of the lowest entity ID.
///
/// It places every map and tile world: a script's call pays for that first.
pub fn tile_found(world: &World, at: Vec2) -> Option<Found> {
    let map = map_at(world, at);
    let tiles = crate::tile_world::lowest_at(world, at.as_dvec2());
    match (map, tiles) {
        (Some((map_id, map, tile)), Some((world_id, _, _))) if map_id < world_id => {
            Some(Found::Map(map, tile))
        }
        (_, Some((_, tiles, tile))) => Some(Found::World(tiles, tile)),
        (Some((_, map, tile)), None) => Some(Found::Map(map, tile)),
        (None, None) => None,
    }
}

/// The character at `at`, in the world, on a [`TileMap`] or [`TileWorld`](crate::TileWorld).
///
/// It's the tile of the map whose rows reach `at`, or the tile world, which reaches everywhere: of
/// several, the one of the lowest entity ID. A space past a map's row's end. `None` where no map's
/// rows reach and there's no tile world.
///
/// It reads the tiles as they are now, as [`set_world_tile`] left them. `at` is `f32`, so it names
/// a tile exactly only within 2^24 units of the origin. Farther out, call
/// [`TileWorld::tile`](crate::TileWorld::tile) with the tile's column and row.
pub fn world_tile(world: &World, at: Vec2) -> Option<char> {
    tile_in(world, tile_found(world, at))
}

/// The character of tile `found` ([`tile_found`]), as [`world_tile`] reads it.
///
/// A map's row is walked to the tile's column: a script's call pays first for the bytes
/// [`stepped_to`] counts.
pub fn tile_in(world: &World, found: Option<Found>) -> Option<char> {
    match found? {
        Found::Map(entity, tile) => {
            let map = world.get::<TileMap>(entity).expect("found");
            Some(map.symbol(tile.x, tile.y).unwrap_or(' '))
        }
        Found::World(entity, tile) => Some(crate::tile_world::tile_of(world, entity, tile)),
    }
}

/// Puts `symbol` at `at`, in the world, on the map or tile world [`world_tile`] reads, and returns
/// whether that changed it. See [`TileMap::set`] and [`TileWorld::set`](crate::TileWorld::set).
///
/// It's how a game digs and builds tile by tile. Physics takes the change in at its next step,
/// rebuilding only the colliders of the chunks it changed.
pub fn set_world_tile(world: &mut World, at: Vec2, symbol: char) -> bool {
    set_in(world, tile_found(world, at), symbol)
}

/// Puts `symbol` at tile `found` ([`tile_found`]), as [`set_world_tile`] does.
///
/// A map's row is walked to the tile's column, and past its end every row is read for the widest:
/// a script's call pays first for [`stepped_to`] and [`widest_read`].
pub fn set_in(world: &mut World, found: Option<Found>, symbol: char) -> bool {
    match found {
        Some(Found::Map(entity, tile)) => {
            let map = world.get_mut::<TileMap>(entity).expect("found");
            map.set(tile.x, tile.y, symbol)
        }
        Some(Found::World(entity, tile)) => {
            crate::tile_world::set_tile_of(world, entity, tile, symbol)
        }
        None => false,
    }
}

/// The most bytes [`set_in`] would add to the world's measure: a map's row's spaces and
/// `symbol`'s bytes (`TileMap::set_bytes`), or a tile world's edit where its tile holds none
/// (`set_tile_bytes`).
///
/// It walks as [`set_in`] does.
pub fn set_in_bytes(world: &World, found: Option<Found>, symbol: char) -> u64 {
    match found {
        Some(Found::Map(entity, tile)) => {
            let map = world.get::<TileMap>(entity).expect("found");
            map.set_bytes(tile.x, tile.y, symbol)
        }
        Some(Found::World(entity, tile)) => crate::tile_world::set_tile_bytes(world, entity, tile),
        None => 0,
    }
}

/// The bytes a read or set of tile `found` steps over along its map's row to the tile's column:
/// the row's, up to 4 a character (`row_chars`). None for a tile world's.
///
/// It reads the row's length alone.
pub fn stepped_to(world: &World, found: Option<Found>) -> u64 {
    let Some(Found::Map(entity, tile)) = found else {
        return 0;
    };
    let map = world.get::<TileMap>(entity).expect("found");
    row_stepped(map, tile.x, tile.y)
}

/// The bytes a walk of `map`'s `row` to `column` steps over: the row's, up to 4 a character.
fn row_stepped(map: &TileMap, column: u32, row: u32) -> u64 {
    let bytes = map.tiles.get(row as usize).map_or(0, String::len) as u64;
    bytes.min((u64::from(column) + 1).saturating_mul(4))
}

/// The map whose every row a set of `symbol` at tile `found` reads, for its widest: where the tile
/// is past its row's end, and `symbol` isn't a space, which is there already
/// ([`TileMap::set`]).
///
/// It walks the tile's row to its column: a caller pays for that first ([`stepped_to`]).
pub fn widest_read(world: &World, found: Option<Found>, symbol: char) -> Option<&TileMap> {
    let Some(Found::Map(entity, tile)) = found else {
        return None;
    };
    let map = world.get::<TileMap>(entity).expect("found");
    let past = symbol != ' ' && map.symbol(tile.x, tile.y).is_none();
    past.then_some(map)
}

/// Whether a [`Footprint`](crate::Footprint) of `size` fits from the tile holding `at`, its front
/// left, on the map or tile world [`world_tile`] reads, as [`fits`](crate::fits) says. False where
/// there's none.
pub fn world_fits(world: &World, at: Vec2, size: [u32; 2]) -> bool {
    fits_in(world, tile_found(world, at), size)
}

/// Whether a footprint of `size` fits from tile `found` ([`tile_found`]), as [`world_fits`] says.
///
/// It walks the children of the map or tile world, reads its legend, and walks each of the
/// footprint's rows on a map to its columns: a script's call pays first for those
/// ([`fits_read`]).
pub fn fits_in(world: &World, found: Option<Found>, size: [u32; 2]) -> bool {
    match found {
        Some(Found::Map(entity, tile)) => {
            let tile = [i64::from(tile.x), i64::from(tile.y)];
            crate::fits(world, entity, tile, size, None)
        }
        Some(Found::World(entity, tile)) => crate::fits(world, entity, tile, size, None),
        None => false,
    }
}

/// What [`fits_in`] of `size` at tile `found` reads besides each tile's symbol and the grid's
/// children.
///
/// It counts as if it read every tile: the entries of the legend its lookup reads
/// (`lookup_entries`), and all of the legend for each tile, more than a lookup of a character
/// past ASCII compares; and the bytes the footprint's tiles step over along a map's rows to their columns
/// (`row_stepped`).
///
/// It reads the lengths of the footprint's rows alone, at most [`MOST_ACROSS`](crate::MOST_ACROSS)
/// of them.
pub fn fits_read(world: &World, found: Option<Found>, size: [u32; 2]) -> (u64, u64) {
    let rect = |at: [i64; 2]| {
        let [columns, rows] = size;
        let footprint = crate::Footprint {
            columns,
            rows,
            solid: true,
        };
        footprint.tiles(at)
    };
    let entries = |legend: usize, [left, top, right, bottom]: [i64; 4]| {
        // At most `MOST_ACROSS` a side.
        let tiles = ((right - left + 1) * (bottom - top + 1)) as u64;
        lookup_entries(legend).saturating_add(tiles.saturating_mul(legend as u64))
    };
    match found {
        Some(Found::Map(entity, tile)) => {
            let map = world.get::<TileMap>(entity).expect("found");
            let rect = rect([i64::from(tile.x), i64::from(tile.y)]);
            let [left, top, right, bottom] = rect;
            let mut stepped = 0u64;
            for row in top.max(0)..=bottom {
                for column in left.max(0)..=right {
                    let (Ok(column), Ok(row)) = (u32::try_from(column), u32::try_from(row)) else {
                        continue;
                    };
                    stepped = stepped.saturating_add(row_stepped(map, column, row));
                }
            }
            (entries(map.legend.len(), rect), stepped)
        }
        Some(Found::World(entity, tile)) => {
            let tiles = world.get::<crate::TileWorld>(entity).expect("found");
            (entries(tiles.legend.len(), rect(tile)), 0)
        }
        None => (0, 0),
    }
}

/// The words of a generator's digest a call at tile `found` reads, as it makes the maker of the
/// tile's tile world (`digested_of`). None for a map's tile.
///
/// It reads lengths alone: a script's call pays for them first.
pub fn maker_digested(world: &World, found: Option<Found>) -> u64 {
    match found {
        Some(Found::World(entity, _)) => crate::tile_world::digested_of(world, entity),
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Transform;

    fn walled() -> TileMap {
        TileMap {
            columns: 4,
            rows: 2,
            tiles: vec![
                "#####".into(),
                "#..##".into(),
                "#...#".into(),
                "#####".into(),
            ],
            legend: vec![Tile::new('#', 4).solid(), Tile::new('.', 0)].into(),
            ..TileMap::default()
        }
    }

    /// Solid runs merge down while the rows below repeat them, and every solid tile is in one
    /// rectangle.
    #[test]
    fn solid_tiles_merge_into_rectangles() {
        let map = walled();
        let rects = map.solid_rects();
        let rect = |x, y, w, h| [UVec2::new(x, y), UVec2::new(w, h)];
        assert_eq!(
            rects,
            vec![
                rect(0, 0, 5, 1),
                rect(0, 1, 1, 2),
                rect(3, 1, 2, 1),
                rect(4, 2, 1, 1),
                rect(0, 3, 5, 1),
            ]
        );
        let mut covered = [[false; 5]; 4];
        for [at, size] in rects {
            for row in at.y..at.y + size.y {
                for column in at.x..at.x + size.x {
                    let tile = &mut covered[row as usize][column as usize];
                    assert!(!*tile, "{column}, {row} is covered once");
                    *tile = true;
                }
            }
        }
        for (row, tiles) in (0..).zip(covered) {
            for (column, tile) in (0..).zip(tiles) {
                assert_eq!(tile, map.is_solid(column, row), "{column}, {row}");
            }
        }
    }

    /// A lookup of a long legend allocates nothing while its characters outside ASCII fit in place,
    /// however often they repeat, as drawing and colonies make one each frame and tick. Past that,
    /// it allocates, and still finds each character's first tile. A legend past 65,535 tiles
    /// allocates nothing while all its characters fit.
    #[test]
    fn a_lookup_allocates_only_past_what_it_holds_in_place() {
        let legend = |distinct: usize| -> Vec<Tile> {
            let ascii = (b'a'..=b'z').map(char::from);
            let other = (0x4e00..).filter_map(char::from_u32).take(distinct);
            let again = std::iter::repeat_n('\u{4e00}', 300);
            let symbols = ascii.chain(other).chain(again);
            symbols.map(|symbol| Tile::new(symbol, 0)).collect()
        };
        let most = IN_PLACE;
        for (distinct, allocates) in [(1, false), (most, false), (most + 1, true)] {
            let legend = legend(distinct);
            let (allocated, lookup) = crate::allocations::counted(|| Lookup::new(&legend));
            let told = format!("{distinct} characters: {allocated} allocations");
            assert_eq!(allocated > 0, allocates, "{told}");
            assert_eq!(lookup.index('\u{4e00}'), Some(26), "{told}");
            assert_eq!(lookup.index('m'), Some(12), "{told}");
            let last = char::from_u32(0x4e00 + distinct as u32 - 1).expect("a character");
            assert_eq!(lookup.index(last), Some(25 + distinct), "{told}");
            assert_eq!(lookup.index('é'), None, "{told}");
        }
        // Past 65,535 tiles, ASCII's characters are in the table too, still in place.
        let symbols = (b'a'..=b'z').map(char::from).chain(['\u{4e00}']).cycle();
        let whole: Vec<Tile> = (symbols.take(70_000)).map(|at| Tile::new(at, 0)).collect();
        let (allocated, lookup) = crate::allocations::counted(|| Lookup::new(&whole));
        assert_eq!(allocated, 0, "70,000 tiles of 27 characters");
        assert_eq!(lookup.index('m'), Some(12));
        assert_eq!(lookup.index('\u{4e00}'), Some(26));
        assert_eq!(lookup.index('é'), None);
    }

    /// A lookup finds each character's first tile in the legend, as going through it finds it, in
    /// a short legend, long ones whose characters it holds in place or spills, and one past 65,535
    /// tiles. A character the legend lacks, or has only in a symbol of several, finds none.
    #[test]
    fn a_lookup_finds_each_character_s_first_tile() {
        let symbol = |index: u32| -> String {
            match index % 7 {
                0 => char::from_u32(0xe0 + index % 40)
                    .expect("a character")
                    .into(),
                1 => char::from(b'!' + (index % 90) as u8).into(),
                2 => "ab".into(),
                3 => String::new(),
                _ => char::from_u32(0x4e00 + index % 5_000)
                    .expect("a character")
                    .into(),
            }
        };
        let asked: Vec<char> = (0..100)
            .filter_map(|it| char::from_u32(0x4e00 + it * 61))
            .chain((0..128).map(char::from))
            .chain((0xe0..0x120).filter_map(char::from_u32))
            .collect();
        for length in [5, 32, 33, 300, 1_000, 70_000] {
            let tile = |index| Tile {
                symbol: symbol(index),
                ..Tile::new('.', 0)
            };
            let legend: Vec<Tile> = (0..length).map(tile).collect();
            let lookup = Lookup::new(&legend);
            for &it in &asked {
                let scanned = legend.iter().position(|tile| tile.is(it));
                assert_eq!(lookup.index(it), scanned, "{it:?} of {length}");
            }
        }
    }

    /// Carving replaces the solid tiles within reach, keeps the rest, and clips at the map's edges.
    #[test]
    fn carving_clears_solid_tiles_within_reach() {
        let mut map = walled();
        assert_eq!(map.carve(TileMap::middle(4, 1), 1.0, ' '), 4);
        assert_eq!(map.tiles, ["#### ", "#..  ", "#... ", "#####"]);
        assert_eq!(
            map.carve(TileMap::middle(4, 1), 1.0, ' '),
            0,
            "a hole stays a hole"
        );
        let mut map = walled();
        assert_eq!(map.carve(Vec2::new(-3.0, 3.0), 2.0, ' '), 0, "off the map");
        assert_eq!(map.carve(Vec2::new(0.5, -0.5), f32::NAN, ' '), 0);
        assert_eq!(map.carve(Vec2::new(0.5, -0.5), -1.0, ' '), 0);
        assert_eq!(map.carve(Vec2::new(0.5, -0.5), 0.0, ' '), 1);
        map.tiles[3] = "é####".into();
        map.legend.push(Tile::new('é', 1).solid());
        assert_eq!(map.carve(Vec2::new(1.0, -4.0), 0.75, '.'), 2);
        assert_eq!(map.tiles[3], "..###");
    }

    /// Carving the world carves each map in its own space.
    #[test]
    fn carving_the_world_follows_each_maps_transform() {
        let mut world = World::seeded(1);
        let right = Transform::from_translation(gg_core::math::DVec3::new(10.0, 0.0, 0.0));
        let big = world.spawn((right, walled()));
        let small = world.spawn((
            Transform {
                scale: Vec3::splat(0.5),
                ..Transform::default()
            },
            walled(),
        ));
        // A blast at the small map's tile 0, 3, which the big map doesn't reach.
        let carved = carve_tiles(&mut world, Vec2::new(0.25, -1.75), 0.3, ' ');
        assert_eq!(carved, 1);
        assert_eq!(
            world.get::<TileMap>(small).expect("a map").tiles[3],
            " ####"
        );
        assert_eq!(world.get::<TileMap>(big), Some(&walled()));
    }

    /// Points map to the tiles holding them, and back to those tiles' middles.
    #[test]
    fn points_find_their_tiles() {
        assert_eq!(
            TileMap::tile_at(Vec2::new(2.5, -0.25)),
            Some(UVec2::new(2, 0))
        );
        assert_eq!(
            TileMap::tile_at(Vec2::new(2.0, -1.0)),
            Some(UVec2::new(2, 1))
        );
        assert_eq!(TileMap::tile_at(Vec2::new(-0.1, -1.0)), None);
        assert_eq!(TileMap::tile_at(Vec2::new(0.5, 0.1)), None);
        assert_eq!(TileMap::middle(2, 1), Vec2::new(2.5, -1.5));
        assert_eq!(
            TileMap::tile_at(TileMap::middle(7, 3)),
            Some(UVec2::new(7, 3))
        );
    }

    /// A tile set replaces its character, a short row fills out to it with spaces, and a place past
    /// the widest row or the last isn't set.
    #[test]
    fn setting_a_tile_changes_only_its_character() {
        let mut map = TileMap {
            tiles: vec!["#é#".into(), "#".into()],
            ..TileMap::default()
        };
        assert!(map.set(2, 0, '.'));
        assert!(!map.set(2, 0, '.'), "already so");
        assert!(map.set(2, 1, '*'));
        assert!(!map.set(1, 1, ' '), "past the row's end is a space");
        assert_eq!(map.tiles, ["#é.", "# *"]);
        assert!(!map.set(3, 0, '#'), "past the widest row");
        assert!(!map.set(0, 2, '#'), "below the last row");
        assert!(map.set(1, 0, 'x'));
        assert_eq!(map.symbol(1, 0), Some('x'));
    }

    /// Repeated [`TileLegend::lookup`] calls reuse the cached table with zero rebuilds and zero
    /// allocations, even for legends with >256 non-ASCII symbols or >65,535 tiles.
    #[test]
    fn cached_legend_lookup_reuses_table_without_allocating() {
        let short: TileLegend = vec![
            Tile::new('#', 0).solid(),
            Tile::new('g', 1).joined(Joins::Dual, "", ""),
            Tile::new('t', 2).joined(Joins::Sides, "#", "g"),
        ]
        .into();
        let wide_unicode: TileLegend = (0..400u32)
            .map(|i| {
                let c = char::from_u32(0x4e00 + i).expect("a char");
                Tile::new(c, i).solid()
            })
            .collect();
        let huge: TileLegend = (0..70_000u32)
            .map(|i| {
                let c = char::from_u32(0x4e00 + (i % 300)).expect("a char");
                Tile::new(c, i)
            })
            .collect();

        for (name, legend, probe, expected_index) in [
            ("short", &short, 't', Some(2)),
            ("wide_unicode", &wide_unicode, '\u{4e00}', Some(0)),
            ("huge", &huge, '\u{4e10}', Some(16)),
        ] {
            LOOKUPS.set(0);
            let first = legend.lookup();
            assert_eq!(LOOKUPS.get(), 1, "{name} first lookup builds once");
            assert_eq!(first.index(probe), expected_index, "{name} first probe");
            let first_digest = first.digest();
            let first_ground = first.has_ground();
            let first_sides = first.has_sides();

            let (allocated, ()) = crate::allocations::counted(|| {
                for _ in 0..100 {
                    let lookup = legend.lookup();
                    assert_eq!(lookup.index(probe), expected_index);
                    assert_eq!(lookup.digest(), first_digest);
                    assert_eq!(lookup.has_ground(), first_ground);
                    assert_eq!(lookup.has_sides(), first_sides);
                }
            });
            assert_eq!(LOOKUPS.get(), 1, "{name} repeated lookups rebuild nothing");
            assert_eq!(allocated, 0, "{name} repeated lookups allocate nothing");
        }
    }

    /// Mutating a [`TileLegend`] through any mutable path invalidates its cached lookup so the
    /// next read rebuilds and observes the edit.
    #[test]
    fn mutating_a_tile_legend_invalidates_its_cached_lookup() {
        let mut legend: TileLegend = vec![Tile::new('#', 0).solid(), Tile::new('.', 1)].into();
        let warm_and_check = |legend: &TileLegend, label: &str| {
            LOOKUPS.set(0);
            let _ = legend.lookup();
            assert_eq!(LOOKUPS.get(), 1, "{label}: rebuilds once after mutation");
            let _ = legend.lookup();
            assert_eq!(LOOKUPS.get(), 1, "{label}: stays cached");
        };
        warm_and_check(&legend, "initial");
        assert!(legend.lookup().solid('#'));
        assert!(!legend.lookup().solid('.'));

        // IndexMut: solid field.
        legend[1].solid = true;
        assert!(legend.cached.get().is_none());
        warm_and_check(&legend, "index_mut solid");
        assert!(legend.lookup().solid('.'));

        // IndexMut: symbol field.
        legend[0].symbol = "@".into();
        warm_and_check(&legend, "index_mut symbol");
        assert_eq!(legend.lookup().index('#'), None);
        assert_eq!(legend.lookup().index('@'), Some(0));

        // DerefMut: push.
        legend.push(Tile::new('~', 2).joined(Joins::Dual, "", ""));
        warm_and_check(&legend, "deref_mut push");
        assert!(legend.lookup().has_ground());
        assert_eq!(legend.lookup().ground('~'), Some(2));

        // IntoIterator for &mut TileLegend.
        for tile in &mut legend {
            tile.joins = Joins::Sides;
        }
        warm_and_check(&legend, "iter_mut");
        assert!(!legend.lookup().has_ground());
        assert!(legend.lookup().has_sides());

        // Reflect::part_mut.
        {
            let part = legend.part_mut(0).expect("part 0");
            part.set_value(&Tile::new('!', 9).solid().to_value())
                .expect("set part");
        }
        warm_and_check(&legend, "reflect part_mut");
        assert_eq!(legend.lookup().index('!'), Some(0));
        assert_eq!(legend.lookup().index('@'), None);

        // Reflect::set_value.
        legend
            .set_value(&vec![Tile::new('X', 5).solid()].to_value())
            .expect("set_value");
        warm_and_check(&legend, "reflect set_value");
        assert_eq!(legend.len(), 1);
        assert!(legend.lookup().solid('X'));
        assert_eq!(legend.lookup().index('!'), None);

        // Reflect::as_list_mut.
        {
            let mut list = legend.as_list_mut().expect("as_list_mut");
            list.begin(2);
            list.push()
                .expect("push 0")
                .set_value(&Tile::new('A', 0).to_value())
                .expect("set 0");
            list.end_element().expect("end 0");
            list.push()
                .expect("push 1")
                .set_value(&Tile::new('B', 1).solid().to_value())
                .expect("set 1");
            list.end_element().expect("end 1");
            list.finish().expect("finish");
        }
        warm_and_check(&legend, "reflect as_list_mut");
        assert_eq!(legend.lookup().index('A'), Some(0));
        assert_eq!(legend.lookup().index('B'), Some(1));
        assert!(legend.lookup().solid('B'));
        assert_eq!(legend.lookup().index('X'), None);
    }

    /// Cloning and `clone_from` share the cached [`Arc<LookupTable>`], and mutating one clone
    /// invalidates only that clone without aliasing the other.
    #[test]
    fn cloning_a_tile_legend_shares_the_cached_table_without_aliasing() {
        let a: TileLegend = vec![Tile::new('#', 0).solid(), Tile::new('.', 1)].into();
        let _ = a.lookup();
        let a_arc = Arc::clone(a.cached.get().expect("warmed"));

        LOOKUPS.set(0);
        let mut b = a.clone();
        assert!(Arc::ptr_eq(
            &a_arc,
            b.cached.get().expect("shared on clone")
        ));
        assert!(b.lookup().solid('#'));
        assert_eq!(LOOKUPS.get(), 0, "clone lookup hits shared cache");

        let mut c = TileLegend::default();
        c.clone_from(&a);
        assert!(Arc::ptr_eq(
            &a_arc,
            c.cached.get().expect("shared on clone_from")
        ));
        assert!(c.lookup().solid('#'));
        assert_eq!(LOOKUPS.get(), 0, "clone_from lookup hits shared cache");

        // Mutating `b` drops only `b`'s cache; `a` and `c` keep theirs intact.
        b[0].solid = false;
        assert!(b.cached.get().is_none());
        assert!(Arc::ptr_eq(&a_arc, a.cached.get().expect("a unchanged")));
        assert!(Arc::ptr_eq(&a_arc, c.cached.get().expect("c unchanged")));
        assert!(a.lookup().solid('#'));
        assert!(c.lookup().solid('#'));
        assert_eq!(LOOKUPS.get(), 0);
        assert!(!b.lookup().solid('#'));
        assert_eq!(LOOKUPS.get(), 1);
        assert!(!Arc::ptr_eq(&a_arc, b.cached.get().expect("b rebuilt")));
    }

    /// [`TileLegend`] describes, reflects and hashes identically to `Vec<Tile>`, and populating
    /// its cache does not change [`World::hash`].
    #[test]
    fn tile_legend_reflects_and_hashes_like_a_list_of_tiles() {
        let tiles = vec![
            Tile::new('#', 3).solid(),
            Tile {
                variants: 4,
                frames: 2,
                rate: 6.0,
                glow: 1.5,
                ..Tile::new('~', 1).joined(Joins::Dual, "", "")
            },
            Tile::new('t', 2).joined(Joins::Sides, "#", "~"),
        ];
        let legend = TileLegend::from(tiles.clone());
        let (mut types_legend, mut types_vec) = (
            crate::reflect::Types::default(),
            crate::reflect::Types::default(),
        );
        assert_eq!(
            TileLegend::describe(&mut types_legend).expect("described"),
            Vec::<Tile>::describe(&mut types_vec).expect("described")
        );
        assert_eq!(legend.to_value(), tiles.to_value());
        let restored = TileLegend::from_value(&legend.to_value()).expect("from_value");
        assert_eq!(restored, legend);
        let updated = TileLegend::default()
            .with_value(&tiles.to_value())
            .expect("with_value");
        assert_eq!(updated, legend);

        let mut world = World::seeded(42);
        let map = TileMap {
            tiles: vec!["#~t".into()],
            legend,
            ..TileMap::default()
        };
        let entity = world.spawn((Transform::IDENTITY, map));
        let before = world.hash();
        assert!(
            world
                .get::<TileMap>(entity)
                .expect("map")
                .legend
                .lookup()
                .has_ground()
        );
        assert_eq!(
            world.hash(),
            before,
            "caching a lookup does not alter world hash"
        );
    }

    /// [`Lookup::digest`] changes whenever any field of any [`Tile`] changes, and cached and
    /// stack-built lookups compute the same digest, `has_ground`, and `has_sides`.
    #[test]
    fn lookup_digest_changes_when_any_tile_field_changes() {
        let base = Tile {
            symbol: "#".into(),
            cell: 2,
            variants: 3,
            frames: 4,
            rate: 5.0,
            glow: 0.5,
            solid: true,
            joins: Joins::Sides,
            joins_with: "+".into(),
            under: ".".into(),
        };
        let legend = TileLegend::from(vec![base.clone()]);
        let cached = legend.lookup();
        let stack = Lookup::new(legend.as_slice());
        assert_eq!(cached.digest(), stack.digest());
        assert_eq!(cached.has_ground(), stack.has_ground());
        assert_eq!(cached.has_sides(), stack.has_sides());
        assert!(!cached.has_ground());
        assert!(cached.has_sides());
        let base_digest = cached.digest();

        type TileEdit = (&'static str, fn(&mut Tile));
        let edits: [TileEdit; 10] = [
            ("symbol", |t| t.symbol = "@".into()),
            ("cell", |t| t.cell += 1),
            ("variants", |t| t.variants += 1),
            ("frames", |t| t.frames += 1),
            ("rate", |t| t.rate = 8.0),
            ("glow", |t| t.glow = 2.0),
            ("solid", |t| t.solid = false),
            ("joins", |t| t.joins = Joins::Dual),
            ("joins_with", |t| t.joins_with = "=".into()),
            ("under", |t| t.under = ",".into()),
        ];
        for (name, edit) in edits {
            let mut mutated = TileLegend::from(vec![base.clone()]);
            edit(&mut mutated[0]);
            let d_cached = mutated.lookup().digest();
            let d_stack = Lookup::new(mutated.as_slice()).digest();
            assert_eq!(d_cached, d_stack, "{name}: cached and stack digests match");
            assert_ne!(d_cached, base_digest, "{name}: digest changed");
        }
        let mut longer = TileLegend::from(vec![base.clone(), Tile::new('.', 0)]);
        assert_ne!(longer.lookup().digest(), base_digest, "length change");
        longer.pop();
        assert_eq!(longer.lookup().digest(), base_digest, "restored");
    }

    /// Concurrent [`TileLegend::lookup`] calls across job threads race safely through `OnceLock`
    /// and observe identical lookups.
    #[test]
    fn concurrent_tile_legend_lookups_share_one_cached_table() {
        let mut tiles: Vec<Tile> = (0..400u32)
            .map(|i| {
                let c = char::from_u32(0x4e00 + i).expect("a char");
                Tile::new(c, i).solid()
            })
            .collect();
        tiles.push(Tile::new('g', 400).joined(Joins::Turned, "", ""));
        tiles.push(Tile::new('#', 401).joined(Joins::Sides, "", "g").solid());
        let legend = TileLegend::from(tiles);

        let check = || {
            let lookup = legend.lookup();
            assert!(lookup.has_ground());
            assert!(lookup.has_sides());
            assert_eq!(lookup.index('\u{4e00}'), Some(0));
            assert_eq!(lookup.index('\u{4f8f}'), Some(399));
            assert_eq!(lookup.ground('#'), Some(400));
            assert!(lookup.solid('#'));
            lookup.digest()
        };
        let ((d0, d1), (d2, d3)) = crate::jobs::on_threads(4, || {
            crate::jobs::join(
                || crate::jobs::join(check, check),
                || crate::jobs::join(check, check),
            )
        });
        assert_eq!([d0, d1, d2, d3], [d0; 4]);
        assert!(legend.cached.get().is_some());
    }
}
