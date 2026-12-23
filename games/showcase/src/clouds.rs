//! `scout.ron`'s sky: cloud over the land no scout has seen, its shadow, and dusk over the land
//! remembered.
//!
//! The land's `FogOfWar` still says what's explored and hides its foes, and draws nothing itself.

use gg_engine::ecs::Mut;
use gg_engine::math::Vec2;
use gg_engine::prelude::*;
use gg_engine::{Sight, TileMap};

/// Lays cloud and dusk over a field by what every [`Sight`] sees, on the tile maps [`LAYERS`] names.
///
/// The field's tiles run right and down from the world's origin. The maps cover it and `margin`
/// tiles round it, which a scout near its edge sees into. Their rows are empty in the scene, so a
/// stopped game shows the whole field, and the first tick lays them.
#[derive(Clone, Debug, PartialEq, Component)]
pub(crate) struct Cloudbank {
    /// The field's tiles across.
    pub(crate) columns: u32,
    /// The field's tiles down.
    pub(crate) rows: u32,
    /// Tiles round the field that the maps cover too.
    pub(crate) margin: u32,
    /// The covered tiles, a row a string: [`CLEAR`] for one a sight has seen. Empty before the
    /// first tick.
    pub(crate) cleared: Vec<String>,
}

impl Default for Cloudbank {
    fn default() -> Self {
        Self {
            columns: 48,
            rows: 30,
            margin: 14,
            cleared: Vec::new(),
        }
    }
}

/// A tile of [`Cloudbank::cleared`] that a sight has seen, and one that none has.
const CLEAR: u8 = b' ';
const CLOUD: u8 = b'c';

/// The maps' entities: the cloud's shadow and its flat middle, a tile a tile, the puffs that roll
/// along its edge, and two dusks on half tiles, the second starting farther from the scouts, so
/// that it falls in two steps.
const LAYERS: [&str; 5] = ["Cloud shadow", "Clouds", "Cloud puffs", "Dusk", "Deep dusk"];

/// How far past a sight's radius each dusk starts, in tiles.
const DUSK: [f32; 2] = [0.3, 1.1];

/// Clears the cloud round each sight, and lays the maps again where that or a sight's step changed
/// them.
pub(crate) fn drift(world: &mut World) {
    let Some((columns, rows, margin)) = world
        .query::<&Cloudbank>()
        .next()
        .map(|bank| (bank.columns, bank.rows, bank.margin))
    else {
        return;
    };
    let [wide, high] = [columns + 2 * margin, rows + 2 * margin];
    // The maps' own space, whose tiles run right and down from its corner.
    let corner = Vec2::new(-(margin as f32), margin as f32);
    let sights: Vec<(Vec2, f32)> = (world.query::<(&Sight, &Transform)>())
        .map(|(sight, at)| {
            let at = at.translation.as_vec3().truncate() - corner;
            (Vec2::new(at.x, -at.y), sight.radius)
        })
        .collect();
    let mut bank = world.query_mut::<&mut Cloudbank>();
    let Some(bank) = bank.next() else { return };
    let fresh = bank.cleared.is_empty();
    let mut sky: Vec<Vec<u8>> = if fresh {
        vec![vec![CLOUD; wide as usize]; high as usize]
    } else {
        bank.cleared
            .iter()
            .map(|row| row.as_bytes().to_vec())
            .collect()
    };
    let mut changed = fresh;
    for (y, row) in sky.iter_mut().enumerate() {
        for (x, tile) in row.iter_mut().enumerate() {
            if *tile != CLEAR && seen(&sights, x, y, 1.0, 0.0) {
                *tile = CLEAR;
                changed = true;
            }
        }
    }
    let mut layers: [Option<Vec<String>>; 5] = [const { None }; 5];
    if changed {
        bank.cleared = text(&sky);
        let [mut flat, mut puffs] = [sky.clone(), sky.clone()];
        for y in 0..sky.len() {
            for x in 0..sky[y].len() {
                if sky[y][x] == CLEAR {
                    continue;
                }
                let near = |reach: usize| {
                    (y.saturating_sub(reach)..=y + reach).any(|row| {
                        (x.saturating_sub(reach)..=x + reach).any(|column| {
                            let tile = sky.get(row).and_then(|row| row.get(column));
                            tile == Some(&CLEAR)
                        })
                    })
                };
                let chance = mixed(x, y);
                (flat[y][x], puffs[y][x]) = match (near(1), near(2)) {
                    (true, _) if chance < 60 => (CLEAR, b'B'),
                    (true, _) => (CLEAR, b's'),
                    (_, true) if chance < 25 => (CLOUD, b'B'),
                    (false, false) if chance < 3 => (CLOUD, b'w'),
                    _ => (CLOUD, CLEAR),
                };
            }
        }
        layers[0] = Some(text(&sky));
        layers[1] = Some(text(&flat));
        layers[2] = Some(text(&puffs));
    }
    for (layer, past) in layers[3..].iter_mut().zip(DUSK) {
        let dusk = |y: u32| -> String {
            (0..wide * 2)
                .map(|x| match seen(&sights, x as usize, y as usize, 0.5, past) {
                    true => ' ',
                    false => 'd',
                })
                .collect()
        };
        *layer = Some((0..high * 2).map(dusk).collect());
    }
    for (name, mut map) in world.query_mut::<(&Name, Mut<TileMap>)>() {
        let layer = LAYERS.iter().position(|&layer| layer == name.0);
        let laid = layer.and_then(|layer| layers[layer].take());
        if let Some(laid) = laid.filter(|laid| *laid != map.tiles) {
            map.tiles = laid;
        }
    }
}

/// Whether a sight sees the middle of the tile at `x` and `y` of a grid of `side`, from `past`
/// farther than its radius.
fn seen(sights: &[(Vec2, f32)], x: usize, y: usize, side: f32, past: f32) -> bool {
    let middle = (Vec2::new(x as f32, y as f32) + 0.5) * side;
    (sights.iter()).any(|&(at, radius)| at.distance(middle) <= radius + past)
}

/// A number under 100 that looks random, from a tile's column and row: so a tile's puff stays.
fn mixed(x: usize, y: usize) -> usize {
    let mut bits = (x * 73_856_093) ^ (y * 19_349_663);
    bits ^= bits >> 13;
    bits = bits.wrapping_mul(0x5bd1_e995) & 0xffff_ffff;
    (bits ^ (bits >> 15)) % 100
}

fn text(rows: &[Vec<u8>]) -> Vec<String> {
    let row = |row: &Vec<u8>| row.iter().map(|&tile| char::from(tile)).collect();
    rows.iter().map(row).collect()
}
