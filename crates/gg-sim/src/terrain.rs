//! Terrain seen from above, made from a seed: biomes from noise, rivers, ore deposits, and sites
//! built by wave function collapse.

pub(crate) mod noise;
#[cfg(test)]
mod tests;
pub(crate) mod wfc;

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use gg_core::math::Vec2;

use crate::ecs::{Hooks, Writable};
use crate::tile_gen::{self, map_bytes, map_size, mix};
use crate::{Component, Reflect, World};

use noise::{octaves, share};
use wfc::Model;

/// Fills the [`TileMap`](crate::TileMap) or [`TileWorld`](crate::TileWorld) of its entity with
/// terrain seen from above, made from `seed`: seas, coasts and biomes, rivers, ore deposits, and
/// sites built from examples.
///
/// - **Biomes.** Two fields of noise, height and moisture, are read at every tile as shares: a
///   height of 0.3 is higher than 30% of places. A tile is the first of `biomes` whose ranges
///   hold both, else a space. So `height` from 0 to 0.2 is the lowest fifth of the world,
///   whatever the seed. `scale` is the size of continents and lakes, and `warp` how far coasts
///   wander from the noise's smooth lines.
/// - **Levels.** A tile's level is how many of `terraces` its height reaches, so the land rises
///   in flat steps with cliffs between. A tile beside a higher one, diagonals too, is at a
///   cliff's foot: walkers can't stand there and it collides ([`Slope::Foot`]). About `ramps` of
///   the feet below a straight cliff of a single step, on characters `ramps_on` lists, are ramps
///   up it instead ([`Slope::Ramp`]). Levels and slopes are the ground's: an edit changes a tile's character,
///   never its level.
/// - **Rivers** wind where a third field is near its middle, about `rivers` of places across,
///   through the biomes `river_through` lists, as `river`.
/// - **Caves** wind through the biomes `caves_in` lists, mountains by default, where a fourth field
///   crosses its middle, 2 tiles wide and wider by `caves`, their turns about `cave_scale` tiles
///   apart.
///   A cave's tile is `cave`, or `mouth` where a side of it meets ground outside its mountain, so
///   walkers come in there. A [`TileWorld`](crate::TileWorld)'s `roofs` draw the mountain over a
///   cave until a viewer stands in it.
/// - **Deposits.** Each of `deposits` takes about its `share` of the tiles it may be `on`, in blobs
///   about `size` tiles across. The first that takes a tile has it.
/// - **Sites.** Each of `sites` stands in at most one place of each square of `every` tiles, by
///   its `chance`, where every tile it builds is on one it may be `on`. Its tiles are made by wave
///   function collapse to look like its `example`. Its `keep` character shows the terrain, and
///   holds the site's border, so a site meets what's round it.
/// - **Drawn and dug tiles, and saving.** As [`TileGen`](crate::TileGen)'s.
/// - **Determinism.** A tile depends on the seed, the generator and its own column and row alone,
///   so chunks made in any order, on any thread or peer, are alike. Integer hashes and IEEE adds
///   and multiplies only: every platform makes the same tiles, bit for bit.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct TerrainGen {
    /// What picks the world: each seed makes another.
    pub seed: u64,
    /// Columns across a map it fills. A world has no edges, and doesn't read it.
    #[reflect(min = 1, max = 16384, default = 256)]
    pub width: u32,
    /// Rows down a map it fills. A map is at most 2^26 tiles: past that, fewer rows.
    #[reflect(min = 1, max = 16384, default = 256)]
    pub height: u32,
    /// Tiles between the broadest rises and falls of height and moisture: the size of its
    /// continents, lakes and biomes.
    #[reflect(min = 4.0, max = 1_000_000.0, default = 160.0)]
    pub scale: f32,
    /// Tiles its coasts and the edges of its biomes wander by.
    #[reflect(min = 0.0, max = 10_000.0, default = 24.0)]
    pub warp: f32,
    /// The heights, as shares, from which each level above the lowest starts. The first 7 count,
    /// for levels 0 to 7.
    #[reflect(default = default_terraces())]
    pub terraces: Vec<f32>,
    /// About how many of the tiles at a cliff's foot are ramps up it, from 0 to 1.
    #[reflect(min = 0.0, max = 1.0, default = 0.05)]
    pub ramps: f32,
    /// The characters ramps may be on, so none is under a tree or a wall; empty for any.
    #[reflect(default = ".dg^".to_owned())]
    pub ramps_on: String,
    /// What each tile is by its height and moisture, the first whose ranges hold both counting.
    #[reflect(default = default_biomes())]
    pub biomes: Vec<Biome>,
    /// About how much of the land rivers cross, from 0 for none to 1.
    #[reflect(min = 0.0, max = 1.0, default = 0.03)]
    pub rivers: f32,
    /// Rivers' character.
    #[reflect(default = "w".to_owned())]
    pub river: String,
    /// The characters of the biomes rivers cross.
    #[reflect(default = ".dgT".to_owned())]
    pub river_through: String,
    /// How much wider than 2 tiles caves are, from 0 for none to 1: about the share of the biomes
    /// `caves_in` lists they take past that.
    #[reflect(min = 0.0, max = 1.0, default = 0.06)]
    pub caves: f32,
    /// Tiles between caves' turns.
    #[reflect(min = 4.0, max = 1_000_000.0, default = 40.0)]
    pub cave_scale: f32,
    /// The characters of the biomes caves wind through: mountains, by default.
    #[reflect(default = "M".to_owned())]
    pub caves_in: String,
    /// A cave's floor's character.
    #[reflect(default = "v".to_owned())]
    pub cave: String,
    /// The character of a cave's tile with a side on ground outside its mountain: its mouth.
    #[reflect(default = "o".to_owned())]
    pub mouth: String,
    /// Ore and other blobs over the biomes, the first that takes a tile counting.
    #[reflect(default = default_deposits())]
    pub deposits: Vec<Deposit>,
    /// Places built from examples, over everything else.
    #[reflect(default = default_sites())]
    pub sites: Vec<Site>,
    /// The [`digest`](Self::digest) of the generator that last filled the map, 0 before it has.
    pub made: u64,
    /// A digest of the tiles it last filled the map with, 0 before it has, as a
    /// [`TileGen`](crate::TileGen)'s.
    pub made_tiles: u64,
}

/// One of [`TerrainGen`]'s biomes: a character for a range of heights and moistures.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Biome {
    /// Its character.
    pub symbol: String,
    /// The shares of heights it takes, from `x` up to `y`, each from 0 to 1.
    #[reflect(min = 0.0, max = 1.0, default = Vec2::new(0.0, 1.0))]
    pub height: Vec2,
    /// The shares of moistures it takes, from `x` up to `y`, each from 0 to 1.
    #[reflect(min = 0.0, max = 1.0, default = Vec2::new(0.0, 1.0))]
    pub moisture: Vec2,
}

impl Default for Biome {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            height: Vec2::new(0.0, 1.0),
            moisture: Vec2::new(0.0, 1.0),
        }
    }
}

impl Biome {
    /// The biome of `symbol` for heights from `height[0]` to `height[1]` and moistures from
    /// `moisture[0]` to `moisture[1]`.
    pub fn new(symbol: char, height: [f32; 2], moisture: [f32; 2]) -> Self {
        Self {
            symbol: symbol.into(),
            height: height.into(),
            moisture: moisture.into(),
        }
    }
}

/// One of [`TerrainGen`]'s deposits: blobs of a character, such as an ore, over some biomes.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Deposit {
    /// Its character.
    pub symbol: String,
    /// The characters it may take the place of.
    pub on: String,
    /// About how much of those it takes, from 0 to 1.
    #[reflect(min = 0.0, max = 1.0, default = 0.03)]
    pub share: f32,
    /// About how far apart its blobs are, in tiles.
    #[reflect(min = 2.0, max = 1_000_000.0, default = 48.0)]
    pub size: f32,
}

impl Default for Deposit {
    fn default() -> Self {
        Self {
            symbol: String::new(),
            on: String::new(),
            share: 0.03,
            size: 48.0,
        }
    }
}

impl Deposit {
    /// Blobs of `symbol` on the characters of `on`, about `share` of them, about `size` tiles
    /// apart.
    pub fn new(symbol: char, on: &str, share: f32, size: f32) -> Self {
        Self {
            symbol: symbol.into(),
            on: on.into(),
            share,
            size,
        }
    }
}

/// One of [`TerrainGen`]'s sites: a place built to look like an example, by wave function
/// collapse.
///
/// Every 3 by 3 window of a site shows in its example, turned or mirrored if `turns`. So an
/// example of rooms makes rooms, and one of a winding wall makes walls that wind.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct Site {
    /// What it looks like: a string per row, top row first, a character per tile.
    pub example: Vec<String>,
    /// The character that shows the terrain under the site. The site's border is all of it, so
    /// the example needs it round its edges.
    #[reflect(default = "?".to_owned())]
    pub keep: String,
    /// Its columns.
    #[reflect(min = 3, max = 256, default = 20)]
    pub across: u32,
    /// Its rows.
    #[reflect(min = 3, max = 256, default = 16)]
    pub down: u32,
    /// The side of the squares of tiles each of which holds one site at most. At least the site's
    /// own size.
    #[reflect(min = 3, max = 1_000_000, default = 96)]
    pub every: u32,
    /// The chance a square holds one, from 0 to 1.
    #[reflect(min = 0.0, max = 1.0, default = 0.5)]
    pub chance: f32,
    /// The characters every tile it builds must stand on. Where its middle isn't one, it isn't
    /// built.
    pub on: String,
    /// Whether the example's windows count turned and mirrored too.
    #[reflect(default = true)]
    pub turns: bool,
}

impl Default for Site {
    fn default() -> Self {
        Self {
            example: Vec::new(),
            keep: "?".to_owned(),
            across: 20,
            down: 16,
            every: 96,
            chance: 0.5,
            on: String::new(),
            turns: true,
        }
    }
}

/// What a tile's ground is between levels, as a [`TerrainGen`] makes it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Slope {
    /// Level ground, or ground with nothing higher beside it.
    #[default]
    Flat,
    /// The foot of a cliff: beside a higher tile, so walkers can't stand there, and it collides.
    Foot,
    /// A ramp up a cliff, from its own level to the level above.
    Ramp,
}

/// Three steps inland: plains, uplands and hills.
fn default_terraces() -> Vec<f32> {
    vec![0.5, 0.65, 0.8]
}

/// Deep and shallow water, sand, dry ground, grass, forest, hills and mountains.
fn default_biomes() -> Vec<Biome> {
    vec![
        Biome::new('~', [0.0, 0.2], [0.0, 1.0]),
        Biome::new('w', [0.2, 0.3], [0.0, 1.0]),
        Biome::new('.', [0.3, 0.35], [0.0, 1.0]),
        Biome::new('d', [0.35, 0.8], [0.0, 0.3]),
        Biome::new('g', [0.35, 0.8], [0.3, 0.68]),
        Biome::new('T', [0.35, 0.8], [0.68, 1.0]),
        Biome::new('^', [0.8, 0.92], [0.0, 1.0]),
        Biome::new('M', [0.92, 1.0], [0.0, 1.0]),
    ]
}

/// Iron, copper, coal and stone.
fn default_deposits() -> Vec<Deposit> {
    vec![
        Deposit::new('i', "dgT^", 0.025, 56.0),
        Deposit::new('c', "dgT^", 0.02, 56.0),
        Deposit::new('k', "dgT", 0.02, 48.0),
        Deposit::new('s', "^dg", 0.02, 40.0),
    ]
}

/// Ruins: rooms of broken walls and paved floors on open ground.
fn default_sites() -> Vec<Site> {
    let example = [
        "??????????????????????",
        "?#########??????????? ",
        "?#===#===#????######??",
        "?#===#===#????#====#??",
        "?#=======#????#====#??",
        "?#===#===#????#=====??",
        "?##=######????#====#??",
        "??????????????##=###??",
        "??????????????????????",
    ];
    vec![Site {
        example: example.iter().map(|row| row.replace(' ', "?")).collect(),
        on: ".dgT".to_owned(),
        ..Site::default()
    }]
}

impl Default for TerrainGen {
    fn default() -> Self {
        Self {
            seed: 0,
            width: 256,
            height: 256,
            scale: 160.0,
            warp: 24.0,
            terraces: default_terraces(),
            ramps: 0.05,
            ramps_on: ".dg^".to_owned(),
            biomes: default_biomes(),
            rivers: 0.03,
            river: "w".to_owned(),
            river_through: ".dgT".to_owned(),
            caves: 0.06,
            cave_scale: 40.0,
            caves_in: "M".to_owned(),
            cave: "v".to_owned(),
            mouth: "o".to_owned(),
            deposits: default_deposits(),
            sites: default_sites(),
            made: 0,
            made_tiles: 0,
        }
    }
}

impl Component for TerrainGen {
    /// The map its size calls for, as a [`TileGen`](crate::TileGen)'s does.
    fn made_bytes(&self, _world: &World) -> u64 {
        map_bytes(self.width, self.height)
    }

    fn makes() -> bool {
        true
    }

    /// Maps' generators', as a [`TileGen`](crate::TileGen)'s.
    fn hooks() -> Option<&'static Hooks> {
        Some(&tile_gen::HOOKS)
    }
}

impl Writable for TerrainGen {}

/// The most sites a maker keeps solved, before it forgets them all.
const MOST_SOLVED: usize = 1024;

/// The most `TerrainGen` makers a script pass treats as cached for deterministic charging.
#[doc(hidden)]
pub const MOST_KEPT_MAKERS: usize = 8;

#[cfg(any(test, feature = "testing"))]
thread_local! {
    /// The makers asked for ([`TerrainGen::maker`]), each a digest, for tests of what a call reads.
    pub static MAKERS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// The most levels: terraces past the 7th don't count.
const MOST_LEVELS: usize = 8;

impl TerrainGen {
    /// Checks that every site's example and wave stay within [`wfc`]'s bounds, and charges
    /// `budget` for a solve's wave state on a load from another run.
    pub(crate) fn check_loaded(
        &self,
        id: crate::EntityId,
        budget: &crate::ecs::Budget,
    ) -> gg_core::Result<()> {
        for site in &self.sites {
            let keep = one(&site.keep).unwrap_or('?');
            let size = [site.across, site.down].map(|side| side.clamp(3, 256) as usize);
            let bytes =
                wfc::check_example(&site.example, site.turns, keep, size).map_err(|why| {
                    gg_core::Error::new(
                        gg_world::codes::SNAPSHOT_TOO_LARGE,
                        format!("entity {id}'s TerrainGen isn't loaded: {why}"),
                    )
                })?;
            budget.charge(bytes, || {
                format!("entity {id}'s TerrainGen site wave function collapse")
            })?;
        }
        Ok(())
    }

    /// The highest level it makes: how many of its terraces count.
    pub(crate) fn highest(&self) -> u8 {
        self.terraces.len().min(MOST_LEVELS - 1) as u8
    }

    /// A hash of every field but `made` and `made_tiles`: the generator's tiles change as it does.
    pub fn digest(&self) -> u64 {
        let mut state = 0x510e_527f_ade6_82d1;
        let mut word = |word: u64| state = mix(state ^ word);
        let text = |word: &mut dyn FnMut(u64), text: &str| {
            word(text.len() as u64);
            text.bytes().for_each(|byte| word(u64::from(byte)));
        };
        word(self.seed);
        word(u64::from(self.width));
        word(u64::from(self.height));
        word(u64::from(self.scale.to_bits()));
        word(u64::from(self.warp.to_bits()));
        word(self.terraces.len() as u64);
        (self.terraces.iter()).for_each(|at| word(u64::from(at.to_bits())));
        word(u64::from(self.ramps.to_bits()));
        text(&mut word, &self.ramps_on);
        word(self.biomes.len() as u64);
        for biome in &self.biomes {
            text(&mut word, &biome.symbol);
            let ranges = [
                biome.height.x,
                biome.height.y,
                biome.moisture.x,
                biome.moisture.y,
            ];
            ranges
                .into_iter()
                .for_each(|at| word(u64::from(at.to_bits())));
        }
        word(u64::from(self.rivers.to_bits()));
        text(&mut word, &self.river);
        text(&mut word, &self.river_through);
        word(u64::from(self.caves.to_bits()));
        word(u64::from(self.cave_scale.to_bits()));
        text(&mut word, &self.caves_in);
        text(&mut word, &self.cave);
        text(&mut word, &self.mouth);
        word(self.deposits.len() as u64);
        for deposit in &self.deposits {
            text(&mut word, &deposit.symbol);
            text(&mut word, &deposit.on);
            word(u64::from(deposit.share.to_bits()));
            word(u64::from(deposit.size.to_bits()));
        }
        word(self.sites.len() as u64);
        for site in &self.sites {
            word(site.example.len() as u64);
            site.example.iter().for_each(|row| text(&mut word, row));
            text(&mut word, &site.keep);
            [site.across, site.down, site.every]
                .into_iter()
                .for_each(|at| word(u64::from(at)));
            word(u64::from(site.chance.to_bits()));
            text(&mut word, &site.on);
            word(u64::from(site.turns));
        }
        // Never 0, which means not made.
        state | 1
    }

    /// The words [`digest`](Self::digest) mixes, a string's length and each of its bytes
    /// included. It reads the lengths of the lists and strings alone, so a script's call pays for
    /// the digest before `TerrainGen::maker` builds or looks up a maker.
    #[doc(hidden)]
    pub fn digested(&self) -> u64 {
        let text = |text: &str| 1 + text.len() as u64;
        let biomes = (self.biomes.iter()).fold(0u64, |words, biome| {
            words.saturating_add(text(&biome.symbol) + 4)
        });
        let deposits = (self.deposits.iter()).fold(0u64, |words, deposit| {
            words.saturating_add(text(&deposit.symbol) + text(&deposit.on) + 2)
        });
        let sites = (self.sites.iter()).fold(0u64, |words, site| {
            let rows =
                (site.example.iter()).fold(0u64, |words, row| words.saturating_add(text(row)));
            let rest = 1 + text(&site.keep) + 4 + text(&site.on) + 1;
            words.saturating_add(rows).saturating_add(rest)
        });
        // The seed, size, scale, warp, ramps, rivers, caves and cave scale; the lists' lengths.
        let words = 9 + 4 + self.terraces.len() as u64;
        let texts = [
            &self.ramps_on,
            &self.river,
            &self.river_through,
            &self.caves_in,
            &self.cave,
            &self.mouth,
        ];
        let texts = texts.into_iter().map(|it| text(it)).sum::<u64>();
        [biomes, deposits, sites, texts]
            .into_iter()
            .fold(words, u64::saturating_add)
    }

    /// Bounds the work of building this generator's maker: `(entries, site_pairs)`.
    ///
    /// Deterministic from the generator's fields alone, respecting `wfc`'s `MOST_EXAMPLE_CELLS`
    /// and `MOST_PATTERNS` caps.
    #[doc(hidden)]
    pub fn maker_work(&self) -> (u64, u64) {
        let mut entries = self.terraces.len().min(MOST_LEVELS - 1) as u64;
        entries = entries.saturating_add(self.biomes.len() as u64);
        entries = entries.saturating_add(self.ramps_on.len() as u64);
        entries = entries.saturating_add(self.river_through.len() as u64);
        entries = entries.saturating_add(self.caves_in.len() as u64);
        for deposit in &self.deposits {
            entries = entries
                .saturating_add(1)
                .saturating_add(deposit.on.len() as u64);
        }
        let mut site_pairs = 0u64;
        for site in &self.sites {
            entries = entries
                .saturating_add(1)
                .saturating_add(site.on.len() as u64);
            let height = site.example.len();
            let width = site
                .example
                .iter()
                .map(|row| row.chars().count())
                .max()
                .unwrap_or(0);
            let Some(cells) = width
                .checked_mul(height)
                .filter(|&cells| width >= 3 && height >= 3 && cells <= wfc::MOST_EXAMPLE_CELLS)
            else {
                continue;
            };
            entries = entries.saturating_add(cells as u64);
            let windows = ((width - 2) as u64).saturating_mul((height - 2) as u64);
            let looks = windows.saturating_mul(if site.turns { 8 } else { 1 });
            let patterns = looks.min(wfc::MOST_PATTERNS as u64);
            site_pairs = site_pairs.saturating_add(patterns.saturating_mul(patterns));
        }
        (entries, site_pairs)
    }

    /// The tiles [`generate`](Self::generate) makes for a [`TileMap`](crate::TileMap).
    #[doc(hidden)]
    pub fn fill_tiles(&self) -> u64 {
        let (width, height) = map_size(self.width, self.height);
        u64::from(width) * u64::from(height)
    }

    /// Whether the next tick's fill looks at `map`, as [`TileGen::needs_fill`] says.
    ///
    /// [`TileGen::needs_fill`]: crate::TileGen::needs_fill
    #[doc(hidden)]
    pub fn needs_fill(&self, map: &crate::TileMap) -> bool {
        map.tiles.is_empty() || self.made != self.digest()
    }

    /// The map's rows, top first, each `width` characters.
    pub fn generate(&self) -> Vec<String> {
        let _zone = gg_core::zone!();
        let (width, height) = map_size(self.width, self.height);
        let maker = self.maker();
        (0..i64::from(height))
            .map(|row| {
                (0..i64::from(width))
                    .map(|column| maker.symbol_at(column, row))
                    .collect()
            })
            .collect()
    }

    /// What makes its tiles one at a time, anywhere.
    ///
    /// Makers are kept by digest, a few at most, so asking again is cheap and the sites one has
    /// solved are solved for the next.
    pub(crate) fn maker(&self) -> Arc<TerrainMaker> {
        /// The makers kept, the last asked for last.
        static KEPT: Mutex<Vec<(u64, Arc<TerrainMaker>)>> = Mutex::new(Vec::new());
        const MOST_KEPT: usize = 32;
        #[cfg(any(test, feature = "testing"))]
        MAKERS.with(|asked| asked.set(asked.get() + 1));
        let digest = self.digest();
        let mut kept = KEPT.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = kept.iter().position(|(it, _)| *it == digest) {
            let found = kept.remove(at);
            let maker = found.1.clone();
            kept.push(found);
            return maker;
        }
        let maker = Arc::new(TerrainMaker::new(self));
        if kept.len() >= MOST_KEPT {
            kept.remove(0);
        }
        kept.push((digest, maker.clone()));
        maker
    }
}

/// A set of a maker's bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Bytes([u64; 4]);

impl Bytes {
    fn has(&self, byte: u8) -> bool {
        self.0[usize::from(byte >> 6)] & (1 << (byte & 63)) != 0
    }

    fn put(&mut self, byte: u8) {
        self.0[usize::from(byte >> 6)] |= 1 << (byte & 63);
    }
}

/// A site's tiles, each its byte or `None` for the terrain's, or `None` where it doesn't stand.
type Solved = Option<Arc<[Option<u8>]>>;

/// A [`TerrainGen`] ready to make tiles one at a time, at any column and row `i64` holds.
///
/// A tile is a byte, so a chunk holds one per tile: its character's index in the palette times
/// `stride`, plus its level times 3, plus its [`Slope`]. So the palette holds `256 / stride`
/// characters at most, a space for any past that. Inside the maker, a character is its index.
#[derive(Debug)]
pub struct TerrainMaker {
    /// Each character by its index. Index 0 is a space.
    palette: Vec<char>,
    /// Bytes from one character to the next: 3 a level.
    stride: u8,
    /// The heights each level starts from, past the lowest.
    terraces: Vec<f32>,
    /// The chance a foot that may be a ramp is, out of 2^32.
    ramps: u64,
    /// The characters ramps may be on; none for any.
    ramps_on: Bytes,
    seeds: Seeds,
    scale: f64,
    warp: f64,
    biomes: Vec<(u8, [f32; 4])>,
    /// Half the band of the rivers' noise they take, as a share.
    rivers: f32,
    river: u8,
    river_through: Bytes,
    caves: Option<CaveMaker>,
    deposits: Vec<DepositMaker>,
    sites: Vec<SiteMaker>,
    /// Each site's tiles by its square, or `None` where it doesn't stand.
    solved: Mutex<HashMap<(usize, [i64; 2]), Solved>>,
}

#[derive(Clone, Copy, Debug)]
struct Seeds {
    height: u64,
    moisture: u64,
    warp: [u64; 2],
    rivers: u64,
    ramps: u64,
}

/// Caves' tunnels, as a [`TerrainMaker`] digs them.
#[derive(Debug)]
struct CaveMaker {
    /// Half the band of the caves' noise they take, as a share.
    band: f32,
    scale: f64,
    within: Bytes,
    cave: u8,
    mouth: u8,
    seed: u64,
}

#[derive(Debug)]
struct DepositMaker {
    byte: u8,
    on: Bytes,
    /// The share of places the deposit's noise must pass.
    above: f32,
    size: f64,
    seed: u64,
}

#[derive(Debug)]
struct SiteMaker {
    /// `None` for an example it can't learn: such a site stands nowhere.
    model: Option<Arc<Model>>,
    /// Each of the model's characters as a byte: `None` for `keep`.
    bytes: Vec<Option<u8>>,
    keep: char,
    size: [i64; 2],
    every: i64,
    /// The chance a square holds one, out of 2^32.
    chance: u64,
    on: Bytes,
    seed: u64,
}

impl TerrainMaker {
    fn new(generator: &TerrainGen) -> Self {
        let terraces: Vec<f32> = generator
            .terraces
            .iter()
            .copied()
            .take(MOST_LEVELS - 1)
            .collect();
        let stride = 3 * (terraces.len() + 1);
        let most = 256 / stride;
        let mut palette = Palette {
            symbols: vec![' '],
            most,
        };
        let mut byte = |text: &str| palette.index(one(text));
        let biomes: Vec<(u8, [f32; 4])> = (generator.biomes.iter())
            .map(|biome| {
                let [h, m] = [biome.height, biome.moisture];
                (byte(&biome.symbol), [h.x, h.y, m.x, m.y])
            })
            .collect();
        let river = byte(&generator.river);
        let set = |palette: &mut Palette, text: &str| {
            let mut set = Bytes::default();
            text.chars()
                .for_each(|symbol| set.put(palette.index(Some(symbol))));
            set
        };
        let river_through = set(&mut palette, &generator.river_through);
        let ramps_on = set(&mut palette, &generator.ramps_on);
        let seed = generator.seed;
        let deposits = (0u64..)
            .zip(&generator.deposits)
            .map(|(index, deposit)| DepositMaker {
                byte: palette.index(one(&deposit.symbol)),
                on: set(&mut palette, &deposit.on),
                above: 1.0 - deposit.share.clamp(0.0, 1.0),
                size: f64::from(deposit.size.max(2.0)),
                // The salt spells "patc". Another would move every seed's deposits.
                seed: mix(seed ^ mix(0x7061_7463 ^ index)),
            })
            .collect();
        let sites = (0u64..)
            .zip(&generator.sites)
            .map(|(index, site)| {
                let keep = one(&site.keep).unwrap_or('?');
                let model = site_model(&site.example, site.turns, keep);
                let bytes = (model.iter().flat_map(|model| model.palette()))
                    .map(|&symbol| (symbol != keep).then(|| palette.index(Some(symbol))))
                    .collect();
                let size = [site.across, site.down].map(|side| i64::from(side.clamp(3, 256)));
                SiteMaker {
                    model,
                    bytes,
                    keep,
                    size,
                    every: i64::from(site.every).max(size[0]).max(size[1]),
                    chance: (f64::from(site.chance.clamp(0.0, 1.0)) * 4_294_967_296.0) as u64,
                    on: set(&mut palette, &site.on),
                    seed: mix(seed ^ mix(0x7369_7465 ^ index)),
                }
            })
            .collect();
        let caves = (generator.caves > 0.0).then(|| CaveMaker {
            band: generator.caves.clamp(0.0, 1.0) / 2.0,
            scale: f64::from(generator.cave_scale.max(4.0)),
            within: set(&mut palette, &generator.caves_in),
            cave: palette.index(one(&generator.cave)),
            mouth: palette.index(one(&generator.mouth)),
            seed: mix(seed ^ mix(0x6361_7665)),
        });
        let seeds = [1, 2, 3, 4, 5, 6].map(|n| mix(seed ^ mix(n)));
        Self {
            palette: palette.symbols,
            stride: stride as u8,
            terraces,
            ramps: (f64::from(generator.ramps.clamp(0.0, 1.0)) * 4_294_967_296.0) as u64,
            ramps_on,
            seeds: Seeds {
                height: seeds[0],
                moisture: seeds[1],
                warp: [seeds[2], seeds[3]],
                rivers: seeds[4],
                ramps: seeds[5],
            },
            scale: f64::from(generator.scale.max(4.0)),
            warp: f64::from(generator.warp.max(0.0)),
            biomes,
            rivers: generator.rivers.clamp(0.0, 1.0) / 2.0,
            river,
            river_through,
            caves,
            deposits,
            sites,
            solved: Mutex::new(HashMap::new()),
        }
    }

    /// The character of `byte`, as [`square`](Self::square) writes it.
    pub(crate) fn symbol_of(&self, byte: u8) -> char {
        let index = usize::from(byte / self.stride);
        self.palette.get(index).copied().unwrap_or(' ')
    }

    /// The highest level it makes.
    pub(crate) fn highest(&self) -> u8 {
        self.terraces.len() as u8
    }

    /// The level of `byte`, as [`square`](Self::square) writes it.
    pub(crate) fn level_of(&self, byte: u8) -> u8 {
        byte % self.stride / 3
    }

    /// The slope of `byte`, as [`square`](Self::square) writes it.
    pub(crate) fn slope_of(byte: u8) -> Slope {
        match byte % 3 {
            0 => Slope::Flat,
            1 => Slope::Foot,
            _ => Slope::Ramp,
        }
    }

    /// The character at `column` of `row`.
    pub(crate) fn symbol_at(&self, column: i64, row: i64) -> char {
        self.palette[usize::from(self.tile(column, row))]
    }

    /// The tile at `column` of `row`, as a byte.
    pub(crate) fn byte_at(&self, column: i64, row: i64) -> u8 {
        let level = |dx: i64, dy: i64| self.level_at(column + dx, row + dy);
        let at = level(0, 0);
        let tile = self.tile(column, row);
        let slope = self.slope([column, row], at, tile, level);
        self.byte(tile, at, slope)
    }

    /// Fills `out` with the tiles, as bytes, of the square of `side` tiles whose top left tile is
    /// at `column` of `row`, row by row.
    ///
    /// It reads each tile's level once, from a buffer each thread keeps.
    pub(crate) fn square(&self, [column, row]: [i64; 2], side: usize, out: &mut [u8]) {
        thread_local! {
            /// The levels of a square and a tile round it.
            static LEVELS: RefCell<Vec<u8>> = const { RefCell::new(Vec::new()) };
        }
        if self.terraces.is_empty() {
            for (at, tile) in out.iter_mut().enumerate().take(side * side) {
                let [x, y] = [(at % side) as i64, (at / side) as i64];
                *tile = self.byte(self.tile(column + x, row + y), 0, Slope::Flat);
            }
            return;
        }
        let around = side + 2;
        LEVELS.with_borrow_mut(|levels| {
            levels.clear();
            levels.resize(around * around, 0);
            for (at, level) in levels.iter_mut().enumerate() {
                let [x, y] = [(at % around) as i64, (at / around) as i64];
                *level = self.level_at(column + x - 1, row + y - 1);
            }
            for (at, tile) in out.iter_mut().enumerate().take(side * side) {
                let [x, y] = [at % side, at / side];
                let level = |dx: i64, dy: i64| {
                    let [x, y] = [x as i64 + 1 + dx, y as i64 + 1 + dy];
                    levels[y as usize * around + x as usize]
                };
                let [x, y] = [column + x as i64, row + y as i64];
                let symbol = self.tile(x, y);
                let slope = self.slope([x, y], level(0, 0), symbol, level);
                *tile = self.byte(symbol, level(0, 0), slope);
            }
        });
    }

    /// The byte of character `symbol` at `level` and `slope`.
    fn byte(&self, symbol: u8, level: u8, slope: Slope) -> u8 {
        symbol * self.stride + level * 3 + slope as u8
    }

    /// The slope at `column` of `row`, whose level is `level`, its neighbors' levels as `near`
    /// gives them by their column and row from it, and its character `tile`.
    fn slope(
        &self,
        [column, row]: [i64; 2],
        level: u8,
        tile: u8,
        near: impl Fn(i64, i64) -> u8,
    ) -> Slope {
        // The sides first, up, right, down and left, then the diagonals.
        let around = [
            [0, -1],
            [1, 0],
            [0, 1],
            [-1, 0],
            [1, -1],
            [1, 1],
            [-1, 1],
            [-1, -1],
        ]
        .map(|[dx, dy]| near(dx, dy));
        if around.iter().all(|&at| at <= level) {
            return Slope::Flat;
        }
        // A ramp climbs one step from a side, along a straight cliff: level ground behind it and
        // beside it, and the tiles beside the one it climbs to as high as that one.
        let beside = [[4, 7], [4, 5], [5, 6], [6, 7]];
        let climbs = (0..4).any(|side| {
            let [high, low] = [level + 1, level];
            around[side] == high
                && beside[side].iter().all(|&at| around[at] == high)
                && [2, 1, 3]
                    .iter()
                    .all(|turn| around[(side + turn) % 4] == low)
        });
        let one_step = around.iter().all(|&at| at <= level + 1);
        let roll = mix(self.seeds.ramps ^ mix(column as u64 ^ mix(row as u64))) >> 32;
        let on = self.ramps_on.has(tile) || self.ramps_on == Bytes::default();
        match on && climbs && one_step && roll < self.ramps {
            true => Slope::Ramp,
            false => Slope::Foot,
        }
    }

    /// The level at `column` of `row`: how many terraces its height reaches.
    fn level_at(&self, column: i64, row: i64) -> u8 {
        if self.terraces.is_empty() {
            return 0;
        }
        let [x, y] = self.warped(column, row);
        let height = share(octaves(self.seeds.height, x, y, self.scale));
        self.terraces.iter().filter(|&&at| height >= at).count() as u8
    }

    /// Where the noise is read for `column` of `row`: its middle, moved by the coasts' wander.
    fn warped(&self, column: i64, row: i64) -> [f64; 2] {
        let [x, y] = [column as f64 + 0.5, row as f64 + 0.5];
        let [wx, wy] = match self.warp > 0.0 {
            true => (self.seeds.warp).map(|seed| f64::from(octaves(seed, x, y, self.scale / 2.0))),
            false => [0.0; 2],
        };
        // Up to about 0.7 of `warp` each way.
        [x + wx * self.warp * 1.4, y + wy * self.warp * 1.4]
    }

    /// The character at `column` of `row`.
    fn tile(&self, column: i64, row: i64) -> u8 {
        for index in 0..self.sites.len() {
            if let Some(byte) = self.site_at(index, column, row) {
                return byte;
            }
        }
        self.ground(column, row)
    }

    /// The biome at `column` of `row`, read at `x` and `y` of the noise.
    fn biome(&self, [x, y]: [f64; 2]) -> u8 {
        let seeds = &self.seeds;
        let height = share(octaves(seeds.height, x, y, self.scale));
        let moisture = share(octaves(seeds.moisture, x, y, self.scale));
        let biome = self.biomes.iter().find(|(_, [h0, h1, m0, m1])| {
            let within = |at: f32, from: f32, to: f32| from <= at && (at < to || to >= 1.0);
            within(height, *h0, *h1) && within(moisture, *m0, *m1)
        });
        biome.map_or(0, |&(byte, _)| byte)
    }

    /// The tile at `column` of `row` before sites: its biome, a cave, a river, or a deposit.
    fn ground(&self, column: i64, row: i64) -> u8 {
        let [x, y] = self.warped(column, row);
        let seeds = &self.seeds;
        let mut tile = self.biome([x, y]);
        if let Some(caves) = &self.caves
            && caves.within.has(tile)
            && caves.digs([column, row], |at| self.warped(at[0], at[1]))
        {
            // A mouth where a side meets a biome caves don't wind through.
            let outside = [[0, -1], [1, 0], [0, 1], [-1, 0]].iter().any(|[dx, dy]| {
                let side = self.biome(self.warped(column + dx, row + dy));
                !caves.within.has(side)
            });
            tile = if outside { caves.mouth } else { caves.cave };
        }
        if self.rivers > 0.0 && self.river_through.has(tile) {
            let river = share(octaves(seeds.rivers, x, y, self.scale));
            if (river - 0.5).abs() < self.rivers {
                tile = self.river;
            }
        }
        for deposit in &self.deposits {
            if deposit.on.has(tile)
                && share(octaves(deposit.seed, x, y, deposit.size)) > deposit.above
            {
                return deposit.byte;
            }
        }
        tile
    }

    /// Site `index`'s tile at `column` of `row`, if it stands there and doesn't keep the
    /// terrain's.
    fn site_at(&self, index: usize, column: i64, row: i64) -> Option<u8> {
        let site = &self.sites[index];
        let square = [column.div_euclid(site.every), row.div_euclid(site.every)];
        let roll = mix(site.seed ^ mix(square[0] as u64 ^ mix(square[1] as u64)));
        if roll >> 32 >= site.chance {
            return None;
        }
        let corner = site.corner(square, roll);
        let [x, y] = [column - corner[0], row - corner[1]];
        if !(0..site.size[0]).contains(&x) || !(0..site.size[1]).contains(&y) {
            return None;
        }
        let tiles = self.solved(index, square, corner)?;
        tiles[(y * site.size[0] + x) as usize]
    }

    /// Site `index`'s tiles in `square`, its top left tile at `corner`: each its byte, `None`
    /// keeping the terrain's. `None` where it doesn't stand.
    fn solved(&self, index: usize, square: [i64; 2], corner: [i64; 2]) -> Solved {
        let lock = || self.solved.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(found) = lock().get(&(index, square)) {
            return found.clone();
        }
        // Solved unlocked: two threads may solve one site, alike.
        let site = &self.sites[index];
        let [across, down] = site.size;
        let on = |[x, y]: [i64; 2]| site.on.has(self.ground(corner[0] + x, corner[1] + y));
        let solved = (site.model.as_ref())
            .filter(|_| on([across / 2, down / 2]))
            .and_then(|model| {
                let seed = mix(site.seed ^ mix(square[0] as u64) ^ mix(mix(square[1] as u64)));
                model.solve([across as usize, down as usize], seed, Some(site.keep))
            })
            .map(|tiles| {
                (tiles.into_iter())
                    .map(|at| site.bytes[usize::from(at)])
                    .collect::<Arc<[Option<u8>]>>()
            })
            .filter(|tiles| {
                let places = (0..down).flat_map(|y| (0..across).map(move |x| [x, y]));
                (places.zip(tiles.iter())).all(|(at, tile)| tile.is_none() || on(at))
            });
        let mut solved_all = lock();
        if solved_all.len() >= MOST_SOLVED {
            solved_all.clear();
        }
        solved_all.insert((index, square), solved.clone());
        solved
    }
}

impl SiteMaker {
    /// The top left tile of the site in `square`, whose roll is `roll`.
    fn corner(&self, square: [i64; 2], roll: u64) -> [i64; 2] {
        let [across, down] = self.size;
        let room = [self.every - across + 1, self.every - down + 1];
        let spread = mix(roll);
        let offset = [
            (spread & 0xffff_ffff) as i64 % room[0],
            (spread >> 32) as i64 % room[1],
        ];
        [
            square[0] * self.every + offset[0],
            square[1] * self.every + offset[1],
        ]
    }
}

impl CaveMaker {
    /// Whether a cave is at `column` of `row`, its noise read where `warped` says.
    ///
    /// Where the field is within the band of its middle, or crosses it between the tile and one
    /// of its sides: so a tunnel is joined by sides, never only at its corners, and is 2 tiles
    /// wide at least.
    fn digs(&self, [column, row]: [i64; 2], warped: impl Fn([i64; 2]) -> [f64; 2]) -> bool {
        let field = |at: [i64; 2]| {
            let [x, y] = warped(at);
            share(octaves(self.seed, x, y, self.scale)) - 0.5
        };
        let here = field([column, row]);
        here.abs() < self.band
            || [[0, -1], [1, 0], [0, 1], [-1, 0]]
                .iter()
                .any(|[dx, dy]| (field([column + dx, row + dy]) < 0.0) != (here < 0.0))
    }
}

/// A maker's characters, as they're found.
struct Palette {
    symbols: Vec<char>,
    /// The most it holds.
    most: usize,
}

impl Palette {
    /// `symbol`'s index, put in if it isn't: 0, a space, for `None` or past the most.
    fn index(&mut self, symbol: Option<char>) -> u8 {
        let Some(symbol) = symbol else {
            return 0;
        };
        if let Some(at) = self.symbols.iter().position(|&it| it == symbol) {
            return at as u8;
        }
        if self.symbols.len() >= self.most {
            return 0;
        }
        self.symbols.push(symbol);
        (self.symbols.len() - 1) as u8
    }
}

/// Deterministic digest of a site's WFC inputs (`example`, `turns`, `keep`), independent of seed.
fn site_model_digest(example: &[String], turns: bool, keep: char) -> u64 {
    let mut state = 0x7369_7465_6d6f_646c;
    let mut word = |word: u64| state = mix(state ^ word);
    word(example.len() as u64);
    for row in example {
        word(row.len() as u64);
        for byte in row.bytes() {
            word(u64::from(byte));
        }
    }
    word(u64::from(turns));
    word(u64::from(keep as u32));
    state
}

/// Learned site model kept by deterministic digest of `(example, turns, keep)`, most recent last.
///
/// Sharing learned models across seeds lets seed mutations build a new maker without re-running
/// `Model::learn`.
fn site_model(example: &[String], turns: bool, keep: char) -> Option<Arc<Model>> {
    static MODELS: Mutex<Vec<(u64, Option<Arc<Model>>)>> = Mutex::new(Vec::new());
    const MOST_MODELS: usize = 16;
    let digest = site_model_digest(example, turns, keep);
    {
        let mut models = MODELS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = models.iter().position(|(it, _)| *it == digest) {
            let found = models.remove(at);
            let model = found.1.clone();
            models.push(found);
            return model;
        }
    }
    let model = Model::learn(example, turns, keep).map(Arc::new);
    let mut models = MODELS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(at) = models.iter().position(|(it, _)| *it == digest) {
        let found = models.remove(at);
        let existing = found.1.clone();
        models.push(found);
        return existing;
    }
    if models.len() >= MOST_MODELS {
        models.remove(0);
    }
    models.push((digest, model.clone()));
    model
}

/// `text`'s one character, else `None`.
fn one(text: &str) -> Option<char> {
    let mut chars = text.chars();
    match (chars.next(), chars.next()) {
        (Some(symbol), None) => Some(symbol),
        _ => None,
    }
}
