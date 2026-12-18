//! A grid's step: each awake cell decays, reacts or moves, bottom row up.
//!
//! - **Order.** Rows go bottom up, so a column falls together. Each row's chunks and cells go one
//!   way or the other as the row's roll picks, so neither side is favored. A cell that moved or
//!   changed this step doesn't again.
//! - **Sleep.** A chunk's step looks only at the rectangle of its cells that may change: those
//!   round a change of the step before, and cells that may change by chance (decaying, or beside
//!   what they react with). A change wakes what's round it in this step too, if the step hasn't
//!   passed it yet. So a cell asleep is one that would do nothing, and a grid stepped with every
//!   chunk awake, as one read from text, steps alike.
//! - **Rolls.** Each cell's roll hashes the seed, the step and its place, so a run rolls the same
//!   on every platform, whatever's awake.

use std::mem;

use tracing::warn;

use super::cells::shade_of;
use super::{CHUNK, Rect, Sand, SandMotion, chance, index_of, materials_digest, mix, solid_of};
use crate::World;
use crate::codes;
use crate::ecs::Mut;

/// Steps every [`Sand`] grid that isn't paused, once. It makes each grid that isn't made first.
pub fn step(world: &mut World) {
    if world.component::<Sand>().is_none() {
        return;
    }
    super::fill(world);
    if world.query::<&Sand>().all(|sand| sand.paused) {
        return;
    }
    let _zone = gg_core::zone!();
    let mut stepping = (world.resource_mut::<Stepping>()).map_or_else(Stepping::default, mem::take);
    // A paused grid isn't written, so its cells aren't hashed again.
    for mut sand in world.query_mut::<Mut<Sand>>() {
        if !sand.paused {
            stepping.step(&mut sand);
        }
    }
    match world.resource_mut::<Stepping>() {
        Some(kept) => *kept = stepping,
        None => drop(world.insert_resource(stepping)),
    }
}

/// Workspaces for [`step`], which a copy makes anew, so a step allocates nothing once grown.
#[derive(Default)]
struct Stepping {
    table: Table,
    /// A bit per cell that moved or changed this step.
    moved: Vec<u64>,
    /// By chunk: what the next step looks at.
    next: Vec<Rect>,
}

impl Clone for Stepping {
    fn clone(&self) -> Self {
        let mut cloned = Self::default();
        cloned.table.warned = self.table.warned;
        cloned.table.warned_next = self.table.warned_next;
        cloned
    }
}

/// Distinct material digests warned for unknown names, kept inline so stepping never allocates.
const WARNED_DIGESTS: usize = 32;

/// A grid's materials, found by name and kept by index, so a step reads each cell's in a lookup.
struct Table {
    /// The digest of the materials found, 0 before any.
    digest: u64,
    /// Material digests already warned with `sand.unknown_material` (0 means unused).
    warned: [u64; WARNED_DIGESTS],
    warned_next: usize,
    motion: Vec<SandMotion>,
    density: Vec<f32>,
    /// Whether liquid or gas: what lets others through.
    fluid: Vec<bool>,
    flow: Vec<u8>,
    /// A threshold a roll's 24 bits fall under ([`chance`]).
    decay: Vec<u32>,
    decays_into: Vec<u8>,
    /// Whether a cell of it never does anything: static, without decay or reactions.
    inert: Vec<bool>,
    /// Each material's reactions, from `ranges`' start up to its end.
    reactions: Vec<Reaction>,
    ranges: Vec<(u32, u32)>,
    /// How far a change reaches across in a step ([`super::reach`]).
    reach: u32,
}

impl Default for Table {
    fn default() -> Self {
        Self {
            digest: 0,
            warned: [0; WARNED_DIGESTS],
            warned_next: 0,
            motion: Vec::new(),
            density: Vec::new(),
            fluid: Vec::new(),
            flow: Vec::new(),
            decay: Vec::new(),
            decays_into: Vec::new(),
            inert: Vec::new(),
            reactions: Vec::new(),
            ranges: Vec::new(),
            reach: 0,
        }
    }
}

/// A reaction found by index. [`KEEP`] keeps a cell as it is.
#[derive(Clone, Copy)]
struct Reaction {
    with: u8,
    becomes: u16,
    other: u16,
    chance: u32,
}

/// A reaction's cell that stays as it is.
const KEEP: u16 = u16::MAX;

/// A grid's materials at most.
const MATERIALS: usize = 256;

impl Table {
    /// Finds `sand`'s materials, unless they're the ones found last.
    fn find<'a>(&mut self, sand: &'a Sand, digest: u64) {
        if self.digest == digest {
            return;
        }
        self.digest = digest;
        let materials = &sand.materials;
        self.motion.clear();
        self.motion.resize(MATERIALS, SandMotion::Static);
        self.density.clear();
        self.density.resize(MATERIALS, 0.0);
        self.fluid.clear();
        self.fluid.resize(MATERIALS, false);
        self.flow.clear();
        self.flow.resize(MATERIALS, 0);
        self.decay.clear();
        self.decay.resize(MATERIALS, 0);
        self.decays_into.clear();
        self.decays_into.resize(MATERIALS, 0);
        self.inert.clear();
        self.inert.resize(MATERIALS, true);
        self.ranges.clear();
        self.ranges.resize(MATERIALS, (0, 0));
        self.reactions.clear();
        let mut unknown: Option<&'a str> = None;
        let mut named = |name: &'a str| -> u16 {
            if name.is_empty() {
                return KEEP;
            }
            index_of(materials, name).map_or_else(
                || {
                    unknown.get_or_insert(name);
                    KEEP
                },
                u16::from,
            )
        };
        // Air, the first, does nothing.
        for (index, material) in materials.iter().enumerate().take(MATERIALS).skip(1) {
            self.motion[index] = material.motion;
            self.density[index] = material.density;
            self.fluid[index] = matches!(material.motion, SandMotion::Liquid | SandMotion::Gas);
            self.flow[index] = material.flow.min(32) as u8;
            self.decay[index] = chance(material.decay);
            // An unknown name decays into air.
            self.decays_into[index] = match named(&material.decays_into) {
                KEEP => 0,
                into => into as u8,
            };
            let start = self.reactions.len() as u32;
            for reaction in &material.reactions {
                let with = named(&reaction.with);
                let (becomes, other) = (named(&reaction.becomes), named(&reaction.other_becomes));
                if with == KEEP || (becomes == KEEP && other == KEEP) {
                    continue;
                }
                self.reactions.push(Reaction {
                    with: with as u8,
                    becomes,
                    other,
                    chance: chance(reaction.chance),
                });
            }
            self.ranges[index] = (start, self.reactions.len() as u32);
            self.inert[index] = material.motion == SandMotion::Static
                && self.decay[index] == 0
                && start == self.reactions.len() as u32;
        }
        self.reach = super::reach(materials);
        if let Some(name) = unknown
            && !self.warned.contains(&digest)
        {
            self.warned[self.warned_next] = digest;
            self.warned_next = (self.warned_next + 1) % self.warned.len();
            warn!(
                code = codes::SAND_UNKNOWN_MATERIAL.as_str(),
                material = name,
                "a sand grid's material, reaction or decay names {name:?}, which none of its \
                 materials is; it keeps cells as they are, and decays into air"
            );
        }
    }
}

impl Stepping {
    /// Steps `sand` once.
    fn step(&mut self, sand: &mut Sand) {
        let digest = materials_digest(&sand.materials);
        self.table.find(sand, digest);
        let solid = solid_of(&sand.materials);
        let cells = &mut sand.cells;
        let (width, height) = (cells.width, cells.height);
        if width == 0 || height == 0 {
            return;
        }
        let [across, down] = cells.chunks();
        let chunks = (across * down) as usize;
        // Every chunk wakes when nothing says which are awake, or the materials changed.
        if cells.awake.len() != chunks || cells.materials_seen != digest {
            cells.awake.clear();
            cells.awake.extend((0..chunks as u32).map(|chunk| {
                let (cx, cy) = (chunk % across, chunk / across);
                Rect {
                    x0: cx * CHUNK,
                    y0: cy * CHUNK,
                    x1: ((cx + 1) * CHUNK).min(width),
                    y1: ((cy + 1) * CHUNK).min(height),
                }
            }));
            cells.materials_seen = digest;
        }
        if cells.solid.len() != chunks * CHUNK as usize || cells.solid_of != solid {
            find_solid(cells, solid);
        }
        let words = (width as usize * height as usize).div_ceil(64);
        self.moved.clear();
        self.moved.resize(words, 0);
        self.next.clear();
        self.next.resize(chunks, Rect::EMPTY);
        let base = mix(sand.seed ^ mix(sand.steps));
        let mut grid = Grid {
            width: width as usize,
            height: height as usize,
            across: across as usize,
            cells: &mut cells.cells,
            moved: &mut self.moved,
            now: &mut cells.awake,
            next: &mut self.next,
            solid: &mut cells.solid,
            solid_of: solid,
            table: &self.table,
            base,
        };
        for y in (0..height).rev() {
            let cy = y / CHUNK;
            let right = mix(base ^ u64::from(y).wrapping_mul(0xd6e8_feb8_6659_fd93)) & 1 == 0;
            for k in 0..across {
                let cx = if right { k } else { across - 1 - k };
                let chunk = (cy * across + cx) as usize;
                let awake = grid.now[chunk];
                if !awake.has_row(y) {
                    continue;
                }
                // The rectangle may grow as the row goes: reads its far end each cell.
                if right {
                    let mut x = awake.x0;
                    while x < grid.now[chunk].x1 {
                        grid.cell(x as usize, y as usize);
                        x += 1;
                    }
                } else {
                    let mut x = awake.x1;
                    while x > grid.now[chunk].x0 {
                        x -= 1;
                        grid.cell(x as usize, y as usize);
                    }
                }
            }
        }
        mem::swap(&mut cells.awake, &mut self.next);
        sand.steps = sand.steps.wrapping_add(1);
    }
}

/// Finds which of `cells` are solid by `solid`, each material's bit.
fn find_solid(cells: &mut super::SandCells, solid: [u64; 4]) {
    let [across, down] = cells.chunks();
    cells.solid.clear();
    cells
        .solid
        .resize((across * down) as usize * CHUNK as usize, 0);
    let width = cells.width as usize;
    for (i, &cell) in cells.cells.iter().enumerate() {
        let m = cell & 0xff;
        if solid[usize::from(m >> 6)] >> (m & 63) & 1 == 0 {
            continue;
        }
        let (x, y) = ((i % width) as u32, (i / width) as u32);
        let chunk = (y / CHUNK * across + x / CHUNK) as usize;
        cells.solid[chunk * CHUNK as usize + (y % CHUNK) as usize] |= 1 << (x % CHUNK);
    }
    cells.solid_of = solid;
}

/// A grid as a step changes it.
struct Grid<'a> {
    width: usize,
    height: usize,
    /// Chunks across.
    across: usize,
    cells: &'a mut [u16],
    moved: &'a mut [u64],
    /// By chunk: what this step looks at, growing as changes wake cells it hasn't passed.
    now: &'a mut [Rect],
    /// By chunk: what the next step looks at.
    next: &'a mut [Rect],
    solid: &'a mut [u64],
    solid_of: [u64; 4],
    table: &'a Table,
    /// This step's roll, which each cell's mixes with its place.
    base: u64,
}

/// A cell's eight neighbors, in the order a reaction looks from the one its roll picks.
const AROUND: [(isize, isize); 8] = [
    (0, 1),
    (1, 0),
    (0, -1),
    (-1, 0),
    (1, 1),
    (-1, 1),
    (1, -1),
    (-1, -1),
];

impl Grid<'_> {
    /// Steps the cell at `x` of row `y`: it decays, else reacts, else moves.
    fn cell(&mut self, x: usize, y: usize) {
        let i = y * self.width + x;
        let m = usize::from(self.cells[i] as u8);
        let table = self.table;
        if m == 0 || table.inert[m] || self.moved[i >> 6] >> (i & 63) & 1 != 0 {
            return;
        }
        let roll = mix(self.base ^ (i as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut restless = false;
        if table.decay[m] > 0 {
            restless = true;
            if ((roll >> 40) as u32) < table.decay[m] {
                let into = u16::from(table.decays_into[m]);
                self.change(x, y, into | shade_of(mix(roll)) << 8);
                return;
            }
        }
        let (start, end) = table.ranges[m];
        for (n, reaction) in (0u64..).zip(&table.reactions[start as usize..end as usize]) {
            let Some((nx, ny)) = self.neighbor(x, y, reaction.with, roll) else {
                continue;
            };
            restless = true;
            if ((mix(roll ^ n << 32) >> 40) as u32) >= reaction.chance {
                continue;
            }
            if reaction.other != KEEP {
                self.change(nx, ny, reaction.other | shade_of(mix(roll ^ 0x0f)) << 8);
            }
            if reaction.becomes != KEEP {
                self.change(x, y, reaction.becomes | shade_of(mix(roll ^ 0xf0)) << 8);
            } else {
                self.mark(i);
            }
            return;
        }
        if restless {
            self.restless(x, y);
        }
        let side = if roll & 1 == 0 { 1 } else { -1 };
        match table.motion[m] {
            SandMotion::Static => {}
            SandMotion::Powder => {
                self.fall(x, y, m, side);
            }
            SandMotion::Liquid => {
                if !self.fall(x, y, m, side) {
                    self.flow(x, y, m, side, true);
                }
            }
            SandMotion::Gas => {
                if !self.rise(x, y, m, side) {
                    self.flow(x, y, m, side, false);
                }
            }
        }
    }

    /// The first neighbor of `x`, `y` of material `with`, looking from the one `roll` picks.
    fn neighbor(&self, x: usize, y: usize, with: u8, roll: u64) -> Option<(usize, usize)> {
        let from = (roll >> 8) as usize;
        (0..8).find_map(|k| {
            let (dx, dy) = AROUND[(from + k) & 7];
            let nx = x.checked_add_signed(dx).filter(|&nx| nx < self.width)?;
            let ny = y.checked_add_signed(dy).filter(|&ny| ny < self.height)?;
            (self.cells[ny * self.width + nx] as u8 == with).then_some((nx, ny))
        })
    }

    /// Whether material `m` falls into cell `j`: air, or a lighter liquid or gas.
    fn sinks(&self, m: usize, j: usize) -> bool {
        let t = usize::from(self.cells[j] as u8);
        t == 0 || (self.table.fluid[t] && self.table.density[t] < self.table.density[m])
    }

    /// Whether material `m` rises into cell `j`: air, or a heavier liquid or gas.
    fn floats(&self, m: usize, j: usize) -> bool {
        let t = usize::from(self.cells[j] as u8);
        t == 0 || (self.table.fluid[t] && self.table.density[t] > self.table.density[m])
    }

    /// Moves the cell at `x`, `y` of material `m` down, else down to a side, `side` first.
    /// Returns whether it moved.
    fn fall(&mut self, x: usize, y: usize, m: usize, side: isize) -> bool {
        if y + 1 >= self.height {
            return false;
        }
        if self.sinks(m, (y + 1) * self.width + x) {
            self.swap(x, y, x, y + 1);
            return true;
        }
        for dx in [side, -side] {
            let Some(nx) = x.checked_add_signed(dx).filter(|&nx| nx < self.width) else {
                continue;
            };
            if self.sinks(m, (y + 1) * self.width + nx) {
                self.swap(x, y, nx, y + 1);
                return true;
            }
        }
        false
    }

    /// Moves the cell at `x`, `y` of material `m` up, else up to a side, `side` first. Returns
    /// whether it moved.
    fn rise(&mut self, x: usize, y: usize, m: usize, side: isize) -> bool {
        if y == 0 {
            return false;
        }
        if self.floats(m, (y - 1) * self.width + x) {
            self.swap(x, y, x, y - 1);
            return true;
        }
        for dx in [side, -side] {
            let Some(nx) = x.checked_add_signed(dx).filter(|&nx| nx < self.width) else {
                continue;
            };
            if self.floats(m, (y - 1) * self.width + nx) {
                self.swap(x, y, nx, y - 1);
                return true;
            }
        }
        false
    }

    /// Moves the liquid (`down`) or gas at `x`, `y` of material `m` up to its flow to a side,
    /// `side` first, to the nearest cell it can then fall or rise from. Returns whether it moved.
    fn flow(&mut self, x: usize, y: usize, m: usize, side: isize, down: bool) -> bool {
        let next = match down {
            true if y + 1 < self.height => y + 1,
            false if y > 0 => y - 1,
            _ => return false,
        };
        let goes = |grid: &Self, j: usize| match down {
            true => grid.sinks(m, j),
            false => grid.floats(m, j),
        };
        for dx in [side, -side] {
            for k in 1..=isize::from(self.table.flow[m]) {
                let Some(nx) = x.checked_add_signed(dx * k).filter(|&nx| nx < self.width) else {
                    break;
                };
                if !goes(self, y * self.width + nx) {
                    break;
                }
                if goes(self, next * self.width + nx) {
                    self.swap(x, y, nx, y);
                    return true;
                }
            }
        }
        false
    }

    /// Marks cell `i` as moved or changed this step.
    fn mark(&mut self, i: usize) {
        self.moved[i >> 6] |= 1 << (i & 63);
    }

    /// Puts `cell` at `x`, `y`, marks it and wakes what's round it.
    fn change(&mut self, x: usize, y: usize, cell: u16) {
        let i = y * self.width + x;
        self.put(x, y, cell);
        self.mark(i);
        self.wake(x, y);
    }

    /// Swaps the cells at `x`, `y` and `nx`, `ny`, marking both and waking what's round them.
    fn swap(&mut self, x: usize, y: usize, nx: usize, ny: usize) {
        let (i, j) = (y * self.width + x, ny * self.width + nx);
        let (a, b) = (self.cells[i], self.cells[j]);
        self.put(x, y, b);
        self.put(nx, ny, a);
        self.mark(i);
        self.mark(j);
        self.wake(x, y);
        self.wake(nx, ny);
    }

    /// Puts `cell` at `x`, `y`, keeping its solid bit.
    fn put(&mut self, x: usize, y: usize, cell: u16) {
        self.cells[y * self.width + x] = cell;
        let m = cell & 0xff;
        let solid = self.solid_of[usize::from(m >> 6)] >> (m & 63) & 1;
        let chunk = (y / CHUNK as usize) * self.across + x / CHUNK as usize;
        let (word, bit) = (
            chunk * CHUNK as usize + y % CHUNK as usize,
            x % CHUNK as usize,
        );
        self.solid[word] = (self.solid[word] & !(1 << bit)) | solid << bit;
    }

    /// Wakes the cells a change at `x`, `y` may move, in this step and the next: a row up and
    /// down, and as far across as anything flows.
    fn wake(&mut self, x: usize, y: usize) {
        let reach = self.table.reach as usize;
        let around = Rect {
            x0: x.saturating_sub(reach) as u32,
            y0: y.saturating_sub(1) as u32,
            x1: (x + reach + 1).min(self.width) as u32,
            y1: (y + 2).min(self.height) as u32,
        };
        self.add(around, true);
    }

    /// Wakes the cell at `x`, `y` for the next step, because it may change by chance.
    fn restless(&mut self, x: usize, y: usize) {
        let (x, y) = (x as u32, y as u32);
        let at = Rect {
            x0: x,
            y0: y,
            x1: x + 1,
            y1: y + 1,
        };
        self.add(at, false);
    }

    /// Adds `rect` to the next step's chunks, and to this step's if `now`.
    fn add(&mut self, rect: Rect, now: bool) {
        let chunk = CHUNK;
        for cy in rect.y0 / chunk..=(rect.y1 - 1) / chunk {
            for cx in rect.x0 / chunk..=(rect.x1 - 1) / chunk {
                let within = Rect {
                    x0: rect.x0.max(cx * chunk),
                    y0: rect.y0.max(cy * chunk),
                    x1: rect.x1.min((cx + 1) * chunk),
                    y1: rect.y1.min((cy + 1) * chunk),
                };
                let index = cy as usize * self.across + cx as usize;
                self.next[index].add(within);
                if now {
                    self.now[index].add(within);
                }
            }
        }
    }
}
