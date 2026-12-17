//! Tile rules: a tile map's tiles changed by their neighbors a step at a time, so fire spreads,
//! water flows and lava cools as data says.

use std::cmp::Ordering;
use std::mem;

use crate::{Component, Entity, Reflect, Tick, TileMap, World};

#[cfg(test)]
mod tests;

/// Rules that change the tiles of the [`TileMap`] on its entity by their neighbors, `rate` steps a
/// second: a simulation written as text, as Dwarf Fortress's materials or a falling-sand game's.
///
/// - **A step.** Each tile takes the first of `rules` that holds for it: its character is the
///   rule's `tile`, a neighbor the rule looks at is one of `near`, and its chance comes up. A rule
///   that doesn't hold passes to the next.
/// - **Changes** (`moves` false) make the tile `becomes`. They read the map as the step started,
///   so fire spreads the same way in every direction.
/// - **Moves** (`moves` true) swap the tile with that neighbor, so water falls and steam rises.
///   They read the map as the step has left it, from the bottom row up. A tile that moved or
///   changed doesn't again that step, but the place a tile left can be moved into, so a column of
///   water falls together.
/// - **Edges.** Past the map's edges are no neighbors, so water doesn't flow off the map. The map
///   is as wide as its longest row. Past a shorter row's end are spaces, which are neighbors like
///   any other character. A row a step changes keeps its length, longer only to hold a tile moved
///   past its end.
/// - **Chances.** Each tile's roll mixes `steps`, its column and row and the rule's index. So a run
///   rolls the same on every platform, and the world's random numbers aren't drawn.
///
/// It steps in [`step_animation`](crate::step_animation), before physics, which rebuilds the
/// colliders of a map whose solid tiles changed. A map that changes every step rebuilds every step.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct TileRules {
    /// The rules, the first that holds for a tile counting.
    pub rules: Vec<TileRule>,
    /// Steps a second. At 0 it doesn't step.
    #[reflect(min = 0.0, default = 8.0)]
    pub rate: f32,
    /// Steps taken, which pick each step's rolls.
    pub steps: u64,
    /// Seconds until the next step.
    #[reflect(min = 0.0)]
    pub wait: f32,
}

impl Default for TileRules {
    fn default() -> Self {
        Self {
            rules: Vec::new(),
            rate: 8.0,
            steps: 0,
            wait: 0.0,
        }
    }
}

/// One of [`TileRules`]' rules: what a tile becomes, or where it moves, beside what.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub struct TileRule {
    /// The character it changes. A string of another length matches no tile.
    pub tile: String,
    /// The characters a neighbor it looks at must be one of. Empty needs no neighbor.
    pub near: String,
    /// The neighbors it looks at.
    pub at: Neighbors,
    /// What the tile becomes, as one character. Unused by a move.
    pub becomes: String,
    /// Whether the tile swaps with the neighbor instead.
    pub moves: bool,
    /// The chance it holds at a step, from 0 to 1.
    #[reflect(min = 0.0, max = 1.0, default = 1.0)]
    pub chance: f32,
}

impl Default for TileRule {
    fn default() -> Self {
        Self {
            tile: String::new(),
            near: String::new(),
            at: Neighbors::Around,
            becomes: String::new(),
            moves: false,
            chance: 1.0,
        }
    }
}

impl TileRule {
    /// A rule making `tile` into `becomes` beside one of `near`.
    pub fn change(tile: char, near: &str, becomes: char) -> Self {
        Self {
            tile: tile.into(),
            near: near.into(),
            becomes: becomes.into(),
            ..Self::default()
        }
    }

    /// A rule moving `tile` into a neighbor at `at` that is one of `into`.
    pub fn moving(tile: char, at: Neighbors, into: &str) -> Self {
        Self {
            tile: tile.into(),
            near: into.into(),
            at,
            moves: true,
            ..Self::default()
        }
    }

    /// This rule, holding at `chance` of steps.
    #[must_use]
    pub fn chance(self, chance: f32) -> Self {
        Self { chance, ..self }
    }

    /// This rule, looking at the neighbors `at`.
    #[must_use]
    pub fn at(self, at: Neighbors) -> Self {
        Self { at, ..self }
    }
}

/// The neighbors a [`TileRule`] looks at.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Reflect)]
pub enum Neighbors {
    /// The eight round it.
    #[default]
    Around,
    /// Left and right, in an order each tile's roll picks.
    Sides,
    /// The one below.
    Below,
    /// The one above.
    Above,
}

/// Most steps a tick takes, so a high rate can't stall a tick.
const MOST_A_TICK: u32 = 8;

/// The most dense tiles a rule step expands a map to, so a wide, sparse map can't blow up memory.
const MOST_TILES: usize = 1 << 22;

/// Steps every [`TileRules`] one tick.
pub(crate) fn step(world: &mut World) {
    if world.query::<&TileRules>().next().is_none() {
        return;
    }
    let _zone = gg_core::zone!();
    let mut stepping = (world.resource_mut::<Stepping>()).map_or_else(Stepping::default, mem::take);
    stepping.ruled.clear();
    (stepping.ruled).extend((world.query::<(Entity, &TileRules, &TileMap)>()).map(|(e, ..)| e));
    for index in 0..stepping.ruled.len() {
        let entity = stepping.ruled[index];
        let rules = world.get_mut::<TileRules>(entity).expect("queried");
        let mut due = 0;
        if rules.rate > 0.0 && rules.rate.is_finite() {
            rules.wait -= Tick::SECONDS;
            while rules.wait < 0.0 && due < MOST_A_TICK {
                rules.wait += 1.0 / rules.rate;
                due += 1;
            }
            // Behind by more than a tick's most: drops the rest.
            if rules.wait < 0.0 {
                rules.wait = 1.0 / rules.rate;
            }
        }
        for _ in 0..due {
            stepping.step(world, entity);
        }
    }
    match world.resource_mut::<Stepping>() {
        Some(kept) => *kept = stepping,
        None => drop(world.insert_resource(stepping)),
    }
}

/// Workspaces for [`step`], which a copy makes anew, so it allocates nothing once grown.
#[derive(Default)]
struct Stepping {
    /// The entities with rules.
    ruled: Vec<Entity>,
    /// The map as the step started, row by row, `width` a row, spaces past a row's end.
    was: Vec<char>,
    /// The map as the step leaves it.
    next: Vec<char>,
    /// Each row's length in characters as the step started.
    lengths: Vec<usize>,
    /// Whether a tile has changed this step.
    taken: Vec<bool>,
    /// A rule's tile, becomes and whether its strings are one character, by index.
    parsed: Vec<Option<(char, char)>>,
}

impl Clone for Stepping {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl Stepping {
    /// Steps the rules of `entity` once.
    fn step(&mut self, world: &mut World, entity: Entity) {
        let rules = world.get::<TileRules>(entity).expect("queried");
        let map = world.get::<TileMap>(entity).expect("queried");
        let (rows, width) = (
            map.tiles.len(),
            map.tiles.iter().map(|row| row.chars().count()),
        );
        let width = width.max().unwrap_or(0);
        let Some(tiles) = rows.checked_mul(width) else {
            return;
        };
        if tiles == 0 || tiles > MOST_TILES {
            return;
        }
        let Self {
            was,
            next,
            lengths,
            taken,
            parsed,
            ..
        } = self;
        was.clear();
        lengths.clear();
        for row in &map.tiles {
            let count = was.len();
            lengths.push(row.chars().count());
            was.extend(row.chars());
            was.resize(count + width, ' ');
        }
        next.clone_from(was);
        taken.clear();
        taken.resize(was.len(), false);
        parsed.clear();
        parsed.extend(rules.rules.iter().map(|rule| {
            let tile = one(&rule.tile)?;
            Some((
                tile,
                if rule.moves {
                    tile
                } else {
                    one(&rule.becomes)?
                },
            ))
        }));
        let step = rules.steps;
        let grid = Grid { width, rows };
        // Bottom row up, so what falls falls together; each step's columns run the other way,
        // so what flows sideways favors neither side.
        for row in (0..rows).rev() {
            for across in 0..width {
                let column = if step.is_multiple_of(2) {
                    across
                } else {
                    width - 1 - across
                };
                let cell = row * width + column;
                let tile = was[cell];
                if taken[cell] {
                    continue;
                }
                for (index, (rule, parsed)) in rules.rules.iter().zip(parsed.iter()).enumerate() {
                    let Some((of, becomes)) = *parsed else {
                        continue;
                    };
                    if of != tile {
                        continue;
                    }
                    let roll = roll(step, column, row, index);
                    // Holds below its chance: never at 0 or NaN, always at 1.
                    if rule.chance.partial_cmp(&roll) != Some(Ordering::Greater) {
                        continue;
                    }
                    let flip = roll_bit(step, column, row, index);
                    let near = |at: char| rule.near.contains(at);
                    if rule.moves {
                        let into = grid
                            .neighbors(column, row, rule.at, flip)
                            .find(|&n| !taken[n] && near(next[n]));
                        if let Some(into) = into {
                            next.swap(cell, into);
                            taken[into] = true;
                            break;
                        }
                    } else {
                        let found = rule.near.is_empty()
                            || grid
                                .neighbors(column, row, rule.at, flip)
                                .any(|n| near(was[n]));
                        if found {
                            next[cell] = becomes;
                            taken[cell] = true;
                            break;
                        }
                    }
                }
            }
        }
        let rules = world.get_mut::<TileRules>(entity).expect("queried");
        rules.steps = rules.steps.wrapping_add(1);
        let map = world.get_mut::<TileMap>(entity).expect("queried");
        for (row, text) in map.tiles.iter_mut().enumerate() {
            let (was, next) = (&was[row * width..][..width], &next[row * width..][..width]);
            if was == next {
                continue;
            }
            let last = next.iter().rposition(|&tile| tile != ' ');
            let keep = lengths[row].max(last.map_or(0, |last| last + 1));
            text.clear();
            text.extend(&next[..keep]);
        }
    }
}

/// The character `text` is, if it's one.
fn one(text: &str) -> Option<char> {
    let mut chars = text.chars();
    chars.next().filter(|_| chars.next().is_none())
}

/// A map's size, row by row.
#[derive(Clone, Copy)]
struct Grid {
    width: usize,
    rows: usize,
}

impl Grid {
    /// The cells round `column` of `row` at `at`, in order. `flip` swaps left for right.
    fn neighbors(
        self,
        column: usize,
        row: usize,
        at: Neighbors,
        flip: bool,
    ) -> impl Iterator<Item = usize> {
        const AROUND: [(isize, isize); 8] = [
            (0, 1),
            (-1, 0),
            (1, 0),
            (0, -1),
            (-1, 1),
            (1, 1),
            (-1, -1),
            (1, -1),
        ];
        let offsets: &[(isize, isize)] = match at {
            Neighbors::Around => &AROUND,
            Neighbors::Sides => &[(-1, 0), (1, 0)],
            Neighbors::Below => &[(0, 1)],
            Neighbors::Above => &[(0, -1)],
        };
        offsets.iter().filter_map(move |&(x, y)| {
            let x = if flip { -x } else { x };
            let column = column.checked_add_signed(x).filter(|&c| c < self.width)?;
            let row = row.checked_add_signed(y).filter(|&r| r < self.rows)?;
            Some(row * self.width + column)
        })
    }
}

/// The bits of a tile's roll at `step` for rule `index`.
fn bits(step: u64, column: usize, row: usize, index: usize) -> u64 {
    // splitmix64's finalizer, over the step and the tile's place and rule.
    let place = (column as u64) << 40 ^ (row as u64) << 16 ^ index as u64;
    let mut x =
        (step.wrapping_mul(0x9e37_79b9_7f4a_7c15) ^ place).wrapping_add(0x6a09_e667_f3bc_c909);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

/// A tile's roll, from 0 up to 1: 24 bits, which an f32 holds exactly.
fn roll(step: u64, column: usize, row: usize, index: usize) -> f32 {
    (bits(step, column, row, index) >> 40) as f32 / (1u32 << 24) as f32
}

/// A tile's coin toss, apart from its roll's bits.
fn roll_bit(step: u64, column: usize, row: usize, index: usize) -> bool {
    bits(step, column, row, index) & 1 == 1
}
