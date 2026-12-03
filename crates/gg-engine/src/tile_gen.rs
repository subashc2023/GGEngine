//! Seeded worlds as data: a tile map filled from a seed and a few numbers.

use crate::ecs::ComponentId;
use crate::reflect::Value;
use crate::{Component, Entity, TileMap, World};

#[cfg(test)]
mod tests;

/// Fills the [`TileMap`] of its entity with a world made from `seed`: a surface of hills, dirt and
/// stone below it, caves, ore veins, and lava deep down.
///
/// - **When.** An empty map fills, and so does a map whose generator changed since it filled
///   (`made`). Ticks fill it before animation steps ([`step_animation`](crate::step_animation)),
///   and frames fill it before drawing, so a stopped game shows it too.
/// - **Layers.** Each column's surface is at row `surface`, up or down by as many as `hills`
///   rows, and topped with grass. Dirt goes `dirt` rows down, give or take 2; stone goes on to the
///   bottom. Caves take about `caves` of the ground, and tunnels wind through it, from 3 rows under
///   the surface. Ore veins take about `ore` of the stone. The caves of the last `lava` rows are
///   lava.
/// - **Characters.** `air`, `grass`, `dirt_tile`, `stone`, `ore_tile`, `lava_tile` and `cave` say
///   what each layer is. The map's legend says how they draw and which are solid.
/// - **Saving.** A scene file holds the generator, not the tiles: a map with a generator saves its
///   `tiles` empty, and fills again as it loads. So a dug world saves as made. Snapshots, as a
///   restart takes, keep the tiles as they are. Remove the generator to save the tiles.
/// - **Determinism.** Integer hashes and IEEE arithmetic only: every platform makes the same map,
///   bit for bit.
#[derive(Clone, Debug, PartialEq, Component)]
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
    /// The [`digest`](Self::digest) of the generator that last filled the map, 0 before it has.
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

/// The most tiles a generator makes.
const MOST: u64 = 1 << 26;

/// Half the width of a tunnel, in noise: where two-octave noise is this near its middle.
const TUNNEL: f32 = 0.03;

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
        let width = self.width.clamp(1, 16384);
        let height = self
            .height
            .clamp(1, 16384)
            .min((MOST / u64::from(width)) as u32);
        let [air, grass, dirt, stone, ore, lava, cave_tile] = [
            &self.air,
            &self.grass,
            &self.dirt_tile,
            &self.stone,
            &self.ore_tile,
            &self.lava_tile,
            &self.cave,
        ]
        .map(|symbol| one(symbol, ' '));
        let seeds = [1, 2, 3, 4, 5, 6].map(|n| mix(self.seed ^ mix(n)));
        // Each column's surface and dirt's bottom.
        let columns: Vec<(i64, i64)> = (0..i64::from(width))
            .map(|column| {
                let broad = noise1(seeds[0], column, 48) * 2.0 - 1.0;
                let fine = noise1(seeds[1], column, 12) * 2.0 - 1.0;
                let hills = self.hills as f32;
                let up = (broad * hills * 0.8 + fine * hills * 0.2).round() as i64;
                let surface = i64::from(self.surface) + up;
                let deeper = (noise1(seeds[2], column, 16) * 5.0) as i64 - 2;
                (surface, surface + i64::from(self.dirt) + deeper)
            })
            .collect();
        let lava_from = i64::from(height) - i64::from(self.lava);
        (0..i64::from(height))
            .map(|row| {
                let mut text = String::with_capacity(width as usize);
                for (column, &(surface, dirt_to)) in (0..).zip(&columns) {
                    let tile = if row < surface {
                        air
                    } else {
                        let cave = row > surface + 2 && {
                            let blob = noise2(seeds[3], column, row, [24, 10]);
                            let tunnel = noise2(seeds[4], column, row, [40, 16]);
                            blob > threshold(self.caves) || (tunnel - 0.5).abs() < TUNNEL
                        };
                        match () {
                            () if cave && row >= lava_from => lava,
                            () if cave => cave_tile,
                            () if row == surface => grass,
                            () if row <= dirt_to => dirt,
                            () if noise2(seeds[5], column, row, [6, 3]) > threshold(self.ore) => {
                                ore
                            }
                            () => stone,
                        }
                    };
                    text.push(tile);
                }
                text
            })
            .collect()
    }

    /// Whether it must fill `map`.
    fn fills(&self, map: &TileMap) -> bool {
        map.tiles.is_empty() || self.made != self.digest()
    }
}

/// Fills each [`TileGen`]'s map that's empty or whose generator changed since it filled.
///
/// It allocates nothing while no map needs filling.
pub(crate) fn fill(world: &mut World) {
    if world.component::<TileGen>().is_none() {
        return;
    }
    let fills =
        (world.query::<(&TileGen, &TileMap)>()).any(|(generator, map)| generator.fills(map));
    if !fills {
        return;
    }
    for (generator, map) in world.query_mut::<(&mut TileGen, &mut TileMap)>() {
        if generator.fills(map) {
            map.tiles = generator.generate();
            generator.made = generator.digest();
        }
    }
}

/// `value`, the value of `entity`'s `component`, as a scene saves it: a generated map's without
/// its tiles, which its [`TileGen`] makes again as the scene loads, and the generator's `made` 0.
/// So a scene saves alike before and after its map fills.
pub(crate) fn saved(world: &World, entity: Entity, component: ComponentId, value: Value) -> Value {
    let generated = world.get::<TileGen>(entity).is_some();
    let emptied = if Some(component) == world.component::<TileMap>() {
        ("tiles", Value::List(Vec::new()))
    } else if Some(component) == world.component::<TileGen>() {
        ("made", Value::UInt(0))
    } else {
        return value;
    };
    match value {
        Value::Struct(mut fields) if generated => {
            for (name, field) in &mut fields {
                if name == emptied.0 {
                    *field = emptied.1.clone();
                }
            }
            Value::Struct(fields)
        }
        value => value,
    }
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
fn mix(x: u64) -> u64 {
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
