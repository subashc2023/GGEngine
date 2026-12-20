//! Fog of war: a tile map's tiles stay dark until a unit with sight comes near, and dim once it
//! leaves, as real-time strategy games' maps do.

use std::mem;

use gg_core::math::{DVec3, Vec2, Vec4};

use crate::{Component, Entity, TileMap, World};

#[cfg(test)]
mod tests;

/// The character in [`FogOfWar::explored`] for a tile explored.
pub const EXPLORED: char = '#';

/// The most dense tiles a fog grid expands to, so a wide, sparse map can't allocate gigabytes.
const MOST_TILES: usize = 1 << 22;

/// Fog over a [`TileMap`] on the same entity: its tiles are dark until a [`Sight`] sees them, and
/// dim once none does.
///
/// A tile is in one of three states:
///
/// | State | When | Drawn |
/// |---|---|---|
/// | Seen | A sight whose groups it `sees` is within its radius of the tile's middle | Clear |
/// | Explored | Seen at some tick, and not now | Under `remembered` |
/// | Hidden | Never seen | Under `hidden` |
///
/// - **The tick.** [`step_navigation`](crate::step_navigation) marks each tile its sights see in
///   `explored`, after agents move. So snapshots, hashes and peers carry what's been explored. A
///   scene may start with some explored.
/// - **Drawing.** Each frame finds what's seen where sights draw. The fog draws over the world, in
///   runs of tiles of one state, as squares with hard edges. Entities with [`HideInFog`] on a tile
///   that isn't seen don't draw.
/// - **Editing.** A stopped game draws no fog and hides nothing, so the editor shows the whole map.
/// - **Space.** Tiles are the map's, in its entity's space. A sight's radius is in world units, and
///   the map's scale across turns it into tiles.
///
/// Sights don't look round walls: a sight sees every tile within its radius.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct FogOfWar {
    /// A string per row of the map, top row first, a character per tile: [`EXPLORED`] for a tile
    /// explored, any other for one not. A missing row or character is a tile not explored.
    pub explored: Vec<String>,
    /// The [`Sight`] groups that see through the fog, a bit for each of 32: all by default.
    #[reflect(default = u32::MAX)]
    pub sees: u32,
    /// Linear RGBA over tiles never seen: near black by default.
    #[reflect(color, default = HIDDEN)]
    pub hidden: Vec4,
    /// Linear RGBA over tiles explored and not seen now: half-dark by default.
    #[reflect(color, default = REMEMBERED)]
    pub remembered: Vec4,
}

/// [`FogOfWar::hidden`]'s default.
const HIDDEN: Vec4 = Vec4::new(0.01, 0.01, 0.02, 1.0);
/// [`FogOfWar::remembered`]'s default.
const REMEMBERED: Vec4 = Vec4::new(0.01, 0.01, 0.02, 0.55);

impl Default for FogOfWar {
    fn default() -> Self {
        Self {
            explored: Vec::new(),
            sees: u32::MAX,
            hidden: HIDDEN,
            remembered: REMEMBERED,
        }
    }
}

impl FogOfWar {
    /// Whether the tile at `column` of `row` is explored.
    pub fn is_explored(&self, column: u32, row: u32) -> bool {
        let row = self.explored.get(row as usize);
        row.and_then(|row| row.chars().nth(column as usize)) == Some(EXPLORED)
    }
}

/// What a unit sees through a [`FogOfWar`]: the tiles within `radius` of it.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct Sight {
    /// How far it sees, in world units.
    #[reflect(min = 0.0, default = 5.0)]
    pub radius: f32,
    /// The groups it's in, a bit for each of 32: the first by default. A fog shows what the
    /// sights in the groups it [`sees`](FogOfWar::sees) see.
    #[reflect(default = 1)]
    pub groups: u32,
}

impl Default for Sight {
    fn default() -> Self {
        Self {
            radius: 5.0,
            groups: 1,
        }
    }
}

/// Hides an entity, and what it carries, while it's on a fogged tile that isn't seen, as a foe out
/// of sight is.
///
/// Only drawing hides it: it still ticks, collides and hashes. On no fogged map, it shows. A hidden
/// emitter's particles don't draw.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct HideInFog;

/// A tile's state: never seen.
#[doc(hidden)]
pub const UNSEEN: u8 = 0;
/// A tile's state: explored, and not seen now.
#[doc(hidden)]
pub const DIM: u8 = 1;
/// A tile's state: seen now.
#[doc(hidden)]
pub const SEEN: u8 = 2;

/// Marks [`SEEN`] each tile of a `columns`-wide grid whose middle is within `radius` of `at`, all
/// in the map's space.
///
/// Plain `f32` arithmetic and comparisons, so every platform marks the same tiles.
#[doc(hidden)]
pub fn mark(states: &mut [u8], columns: usize, at: Vec2, radius: f32) {
    if !(radius >= 0.0 && radius.is_finite() && at.is_finite()) || columns == 0 {
        return;
    }
    let rows = states.len() / columns;
    // Rows go down: row `r`'s middle is at y = -r - 0.5.
    let (low_x, high_x) = (at.x - radius - 0.5, at.x + radius - 0.5);
    let (low_row, high_row) = (-at.y - radius - 0.5, -at.y + radius - 0.5);
    let span = |low: f32, high: f32, count: usize| {
        let first = if low > 0.0 { low.ceil() } else { 0.0 };
        let last = if high < count as f32 - 1.0 {
            high.floor()
        } else {
            count as f32 - 1.0
        };
        (first <= last).then_some((first as usize, last as usize))
    };
    let (Some((first_column, last_column)), Some((first_row, last_row))) =
        (span(low_x, high_x, columns), span(low_row, high_row, rows))
    else {
        return;
    };
    let reach = radius * radius;
    for row in first_row..=last_row {
        let dy = TileMap::middle(0, row as u32).y - at.y;
        for column in first_column..=last_column {
            let dx = TileMap::middle(column as u32, 0).x - at.x;
            if dx * dx + dy * dy <= reach {
                states[row * columns + column] = SEEN;
            }
        }
    }
}

/// The map's size in tiles: its longest row's characters, and its rows.
#[doc(hidden)]
pub fn size(map: &TileMap) -> (usize, usize) {
    let columns = map.tiles.iter().map(|row| row.chars().count()).max();
    (columns.unwrap_or(0), map.tiles.len())
}

/// Remaining bytes [`explore`] would add to `fog`'s [`explored`](FogOfWar::explored) grid over
/// `map`, or `0` if `map` is empty or past [`MOST_TILES`].
#[doc(hidden)]
pub fn made_bytes(map: &TileMap, fog: &FogOfWar) -> u64 {
    let (columns, rows) = size(map);
    let Some(tiles) = columns.checked_mul(rows) else {
        return 0;
    };
    if tiles == 0 || tiles > MOST_TILES {
        return 0;
    }
    let target = (rows as u64).saturating_mul((columns as u64).saturating_add(8));
    let held = fog
        .explored
        .iter()
        .take(rows)
        .fold(0u64, |sum, row| sum.saturating_add(8 + row.len() as u64));
    target.saturating_sub(held)
}

/// Marks in each [`FogOfWar`]'s `explored` the tiles its sights see, where the tick leaves them.
///
/// A fog is written only when a tile is newly explored, so a fog no sight explores further stays
/// unmarked. It allocates nothing once its buffers and the fog's rows have grown.
pub(crate) fn explore(world: &mut World) {
    if world.query::<&FogOfWar>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let mut exploring =
        (world.resource_mut::<Exploring>()).map_or_else(Exploring::default, mem::take);
    exploring.explore(world);
    match world.resource_mut::<Exploring>() {
        Some(kept) => *kept = exploring,
        None => drop(world.insert_resource(exploring)),
    }
}

/// Workspaces for [`explore`], which a copy makes anew, so it allocates nothing once grown.
#[derive(Default)]
struct Exploring {
    /// Each sight: where it is in the world, its radius and its groups.
    sights: Vec<(DVec3, f32, u32)>,
    /// The fogs' entities.
    fogs: Vec<Entity>,
    /// A fog's tiles, row by row.
    states: Vec<u8>,
}

impl Clone for Exploring {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Exploring {
    fn explore(&mut self, world: &mut World) {
        let Self {
            sights,
            fogs,
            states,
        } = self;
        sights.clear();
        for (entity, sight) in world.query::<(Entity, &Sight)>() {
            let at = world
                .global_transform(entity)
                .expect("alive")
                .matrix
                .translation;
            sights.push((at, sight.radius, sight.groups));
        }
        fogs.clear();
        fogs.extend(
            world
                .query::<(Entity, &FogOfWar, &TileMap)>()
                .map(|(entity, ..)| entity),
        );
        for &entity in fogs.iter() {
            let placed = world.global_transform(entity).expect("alive").matrix;
            let (fog, map) = (world.get::<FogOfWar>(entity), world.get::<TileMap>(entity));
            let (fog, map) = (fog.expect("queried"), map.expect("queried"));
            let (columns, rows) = size(map);
            let Some(tiles) = columns.checked_mul(rows) else {
                continue;
            };
            if tiles == 0 || tiles > MOST_TILES {
                continue;
            }
            states.clear();
            states.resize(tiles, UNSEEN);
            let (inverse, scale) = (placed.inverse(), placed.matrix3.x_axis.length());
            for &(at, radius, groups) in sights.iter() {
                if groups & fog.sees != 0 {
                    let local = inverse.transform_point3(at).truncate().as_vec2();
                    mark(states, columns, local, (f64::from(radius) / scale) as f32);
                }
            }
            // Whether a row has a tile seen that isn't explored yet.
            let new = |row: usize| {
                let seen = &states[row * columns..(row + 1) * columns];
                let mut chars = fog.explored.get(row).map_or("", String::as_str).chars();
                seen.iter()
                    .any(|&state| chars.next() != Some(EXPLORED) && state == SEEN)
            };
            if !(0..rows).any(new) {
                continue;
            }
            let fog = world.get_mut::<FogOfWar>(entity).expect("queried");
            write(fog, states, columns, rows);
        }
    }
}

/// Writes each tile `states` marks seen into `fog`'s `explored`, `columns` wide and `rows` down.
///
/// A row that's the wrong length or has other than ASCII is written again whole, keeping what it
/// marked explored. Others change in place.
fn write(fog: &mut FogOfWar, states: &[u8], columns: usize, rows: usize) {
    if fog.explored.len() < rows {
        fog.explored.resize(rows, String::new());
    }
    for (row, text) in fog.explored.iter_mut().take(rows).enumerate() {
        let seen = &states[row * columns..(row + 1) * columns];
        if text.len() != columns || !text.is_ascii() {
            let mut chars = text.chars();
            let kept: String = (0..columns)
                .map(|_| match chars.next() {
                    Some(EXPLORED) => EXPLORED,
                    _ => ' ',
                })
                .collect();
            *text = kept;
        }
        for (column, &state) in seen.iter().enumerate() {
            if state == SEEN && text.as_bytes()[column] != EXPLORED as u8 {
                // ASCII for ASCII, so the string keeps its length and allocates nothing.
                text.replace_range(column..=column, "#");
            }
        }
    }
}

#[cfg(test)]
mod made_bytes_tests {
    use super::*;

    #[test]
    fn made_bytes_accounts_for_unexplored_grid_and_caps_at_most_tiles() {
        let empty = TileMap::default();
        let mut fog = FogOfWar::default();
        assert_eq!(made_bytes(&empty, &fog), 0);

        // Sparse map: row 0 is 2048 wide, remaining 2047 rows are empty -> 2048 * 2048 == MOST_TILES.
        let mut sparse = TileMap::default();
        sparse.tiles.push(".".repeat(2048));
        sparse.tiles.resize(2048, String::new());
        let expected = 2048u64 * (2048 + 8);
        assert_eq!(made_bytes(&sparse, &fog), expected);

        // Partially explored reduces remaining bytes; fully explored drops to 0.
        fog.explored.push("#".repeat(2048));
        assert_eq!(made_bytes(&sparse, &fog), expected - (2048 + 8));
        fog.explored = vec!["#".repeat(2048); 2048];
        assert_eq!(made_bytes(&sparse, &fog), 0);

        // Past MOST_TILES: explore skips it, so made_bytes is 0.
        let mut huge = TileMap::default();
        huge.tiles.push(".".repeat(2049));
        huge.tiles.resize(2048, String::new());
        assert_eq!(made_bytes(&huge, &FogOfWar::default()), 0);
    }
}
