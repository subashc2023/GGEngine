//! Worlds of cells, as the world holds them.
//!
//! [`Cells`] cuts space into cubes, each with its entities in a scene file. A cell comes in as a
//! [`StreamingSource`] nears. It goes out, kept as text, when every streaming source leaves. Only
//! the world decides which cells are in, as each tick ends (`Context::stream_cells`). So replays,
//! rollback, SyncTest reruns and lockstep peers bring the same cells in at the same tick. What the
//! world keeps is a saved resource the hash reads, so snapshots, joiners and clients carry it.
//!
//! The engine's `cells` lists the cells' files, makes the game's cells and prepares cells ahead.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fmt;
use std::mem;
use std::ops::Range;
use std::sync::Arc;

use gg_core::math::{DVec3, IVec3};
use gg_core::{Error, Result};
use serde::{Deserialize, Serialize};
use tracing::warn;

#[cfg(feature = "dev")]
use crate::WorldInternal;
use crate::codes;
use crate::ecs::Saved;
use crate::ecs::{MOST_SCENE, Parsed, text_digest};
#[cfg(feature = "dev")]
use crate::registry::Assets;
use crate::sealed::Sealed;
use crate::{Component, Entity, EntityId, Owner, Transform, World};

/// The most cells in a world at once. Past it, only the nearest come in and the run warns
/// (`cells.full`), so a too-wide radius can't load a world into memory.
pub const MOST_CELLS: usize = 4096;

/// The most cells in [`looked`]'s box per streaming source per tick: eight times [`MOST_CELLS`].
///
/// So the box holds the nearest [`MOST_CELLS`] at bounded cost. They make a sphere of about 10
/// cells' radius, or a disc of about 36 in a one-cell-deep world.
const MOST_LOOKED: u64 = 8 * MOST_CELLS as u64;

/// The box of cells (first, last on each axis) of side `size` within `reach` of `at`.
///
/// The box is clipped to `within`, and to as many cells either way of `at`'s cell as fit
/// [`MOST_LOOKED`]. So a flat world's search reaches farther than a deep one's.
fn looked(at: [f64; 3], reach: f64, size: f64, within: (IVec3, IVec3)) -> (IVec3, IVec3) {
    let cell_of = |x: f64| (x / size).floor() as i32;
    let [low, high] = [-reach, reach].map(|by| IVec3::from_array(at.map(|x| cell_of(x + by))));
    let middle = IVec3::from_array(at.map(cell_of));
    let clip = |away: i32| {
        let away = IVec3::splat(away);
        let low = low.max(middle.saturating_sub(away)).max(within.0);
        (low, high.min(middle.saturating_add(away)).min(within.1))
    };
    let cells = |(low, high): (IVec3, IVec3)| {
        let side = |axis: usize| (i64::from(high[axis]) - i64::from(low[axis]) + 1).max(0);
        (0..3).fold(1u64, |cells, axis| cells.saturating_mul(side(axis) as u64))
    };
    // Binary search for the farthest reach that fits; one cell always does.
    let (mut fits, mut over) = (0, i32::MAX);
    if cells(clip(over)) <= MOST_LOOKED {
        return clip(over);
    }
    while over - fits > 1 {
        let away = fits + (over - fits) / 2;
        match cells(clip(away)) <= MOST_LOOKED {
            true => fits = away,
            false => over = away,
        }
    }
    clip(fits)
}

/// On an entity of a world's scene: cuts space into cubes `size` units on a side from the origin.
///
/// A cell's entities are in the scene file in `folder` named by the cell's grid place. For example,
/// the cube (768, 0, -512) to (1024, 256, -256) at size 256 is `cells/3_0_-2.ron`. A cell without a
/// file is empty unless the game makes it (`Context::make_cells`). As each tick ends, cells near a
/// [`StreamingSource`] come in. Cells far from every streaming source go out, kept as text
/// ([`Streamed`]). One per world; of several, the lowest ID wins with a warning (`cells.tie`). A 2D
/// game's cells have z 0.
///
/// Roots come in as the file holds them, each given [`Streamed`]. A root placed outside its cell's
/// cube belongs to the cell it's in. The folder is listed once a run: from the package if the run
/// reads one, else from the disk. Only cell file names count. An unlistable folder brings no cell
/// in from a file, warning (`cells.listing`). A missing folder is fine for made cells.
#[derive(Clone, Debug, PartialEq, Component)]
pub struct Cells {
    /// The cells' scene files' folder, from the asset root, `/` between its parts.
    pub folder: String,
    /// A cell's side, in units. It must be finite and positive, else no cell comes in or goes out,
    /// warning (`cells.bad_size`).
    #[reflect(default = 256.0)]
    pub size: f32,
}

/// On an entity the world streams cells around.
///
/// As each tick ends, cells whose nearest point is within `radius` of its
/// [`World::global_transform`] come in. Cells farther than `radius` plus half a cell from every
/// streaming source go out, so a streaming source on a cell's edge doesn't flip it in and out. A
/// streaming source, or what holds one, never goes out with a cell.
#[derive(Clone, Copy, Debug, PartialEq, Component)]
pub struct StreamingSource {
    /// How far from it, in units, cells come in: 512 by default, two default cells.
    #[reflect(min = 0.0, default = 512.0)]
    pub radius: f32,
}

/// On a root that streams.
///
/// The root goes out when its cell goes out, kept with what its cell keeps. Its cell is found by
/// its [`Transform`], or is the origin's without one. It also goes out at once if the tick left it
/// in a cell that's out. It comes back with the cell as it was.
///
/// A cell's load gives this component to the cell's roots. A game gives it to what it spawns that
/// should stream, like a dropped item. What's under a root goes with it. References from outside
/// find it gone while it's out, as if despawned, and don't find it again on return.
///
/// A root holds its cell in, warning (`cells.held`), if it refers to an entity that goes with
/// neither it nor its cell, because no scene could save that. So does a root whose texture wasn't
/// loaded from a file.
#[derive(Clone, Copy, Debug, Default, PartialEq, Component)]
pub struct Streamed;

/// A cell's place on the grid: the cube from `n * size` to `(n + 1) * size` on each axis. Ordered
/// by x, then y, then z.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Cell(pub IVec3);

impl Ord for Cell {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.to_array().cmp(&other.0.to_array())
    }
}

impl PartialOrd for Cell {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

/// Its file's name without `.ron`: x, y and z, `_` between, like `3_0_-2`.
impl fmt::Display for Cell {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let IVec3 { x, y, z } = self.0;
        write!(f, "{x}_{y}_{z}")
    }
}

impl Cell {
    /// The cell `point` is in: each axis's `floor(point / size)`.
    ///
    /// It's computed in `f64` like positions, and clamped to `i32`. A NaN lands at 0.
    #[doc(hidden)]
    pub fn at(point: DVec3, size: f32) -> Self {
        let size = f64::from(size);
        let axis = |x: f64| (x / size).floor() as i32;
        Self(IVec3::new(axis(point.x), axis(point.y), axis(point.z)))
    }

    /// The cell whose file is `name`, like `3_0_-2.ron`.
    ///
    /// The name is three integers with `_` between, written as Rust writes them, so each cell has
    /// one name.
    #[doc(hidden)]
    pub fn of_file(name: &str) -> Option<Self> {
        let stem = name.strip_suffix(".ron")?;
        let mut axes = stem.split('_').map(|axis| {
            let n: i32 = axis.parse().ok()?;
            (n.to_string() == axis).then_some(n)
        });
        let (x, y, z) = (axes.next()??, axes.next()??, axes.next()??);
        axes.next().is_none().then_some(Self(IVec3::new(x, y, z)))
    }

    /// The squared distance from `point` to the cell's nearest point.
    ///
    /// It's in `f64`, like the world's, for IEEE arithmetic on every platform. Returns
    /// `f64::INFINITY` if any axis of `point` isn't finite.
    fn distance_squared(self, point: [f64; 3], size: f64) -> f64 {
        let low = self.0.to_array().map(|n| f64::from(n) * size);
        let mut total = 0.0;
        for axis in 0..3 {
            if !point[axis].is_finite() {
                return f64::INFINITY;
            }
            let (low, high) = (low[axis], low[axis] + size);
            let away = (low - point[axis]).max(point[axis] - high).max(0.0);
            total += away * away;
        }
        total
    }
}

/// Shifts cell coordinates right by 2 bits to group listed cells into 4×4×4 chunks.
const CHUNK_SHIFT: u32 = 2;

/// Small cell listings scan linearly without chunk probing.
const LINEAR_CELLS: usize = 64;

#[inline]
fn chunk_of(coord: IVec3) -> IVec3 {
    IVec3::new(
        coord.x >> CHUNK_SHIFT,
        coord.y >> CHUNK_SHIFT,
        coord.z >> CHUNK_SHIFT,
    )
}

/// Spatial index of listed cell files grouped into 4×4×4 chunks for reach-bounded queries.
#[derive(Clone)]
#[doc(hidden)]
pub struct CellIndex {
    cells: Arc<[Cell]>,
    bounds: Option<(IVec3, IVec3)>,
    chunks: HashMap<IVec3, Range<u32>, crate::ecs::hasher::Mixed>,
    chunk_cells: Box<[Cell]>,
    chunk_bounds: Option<(IVec3, IVec3)>,
    exact_folder: bool,
}

impl Default for CellIndex {
    fn default() -> Self {
        Self::from_sorted(Arc::from([]), false)
    }
}

impl fmt::Debug for CellIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CellIndex")
            .field("len", &self.cells.len())
            .field("bounds", &self.bounds)
            .field("chunks", &self.chunks.len())
            .field("exact_folder", &self.exact_folder)
            .finish()
    }
}

impl CellIndex {
    /// Builds a spatial index from `cells`, sorting and deduplicating them.
    pub fn new(mut cells: Vec<Cell>, exact_folder: bool) -> Self {
        cells.sort_unstable();
        cells.dedup();
        Self::from_sorted(Arc::from(cells), exact_folder)
    }

    /// Builds a spatial index from strictly ascending, deduplicated `cells`.
    pub fn from_sorted(cells: Arc<[Cell]>, exact_folder: bool) -> Self {
        debug_assert!(cells.windows(2).all(|pair| pair[0] < pair[1]));
        if cells.is_empty() {
            return Self {
                cells,
                bounds: None,
                chunks: HashMap::with_hasher(crate::ecs::hasher::Mixed),
                chunk_cells: Box::new([]),
                chunk_bounds: None,
                exact_folder,
            };
        }
        let mut min_c = cells[0].0;
        let mut max_c = cells[0].0;
        let mut grouped: Vec<([i32; 3], Cell)> = Vec::with_capacity(cells.len());
        for &cell in cells.iter() {
            min_c = min_c.min(cell.0);
            max_c = max_c.max(cell.0);
            grouped.push((chunk_of(cell.0).to_array(), cell));
        }
        grouped.sort_unstable_by_key(|&(chunk, cell)| (chunk, cell));

        let mut chunks = HashMap::with_hasher(crate::ecs::hasher::Mixed);
        let mut chunk_cells = Vec::with_capacity(grouped.len());
        let first_k = IVec3::from_array(grouped[0].0);
        let (mut min_k, mut max_k) = (first_k, first_k);
        let mut run_start = 0usize;
        while run_start < grouped.len() {
            let key_arr = grouped[run_start].0;
            let mut run_end = run_start + 1;
            while run_end < grouped.len() && grouped[run_end].0 == key_arr {
                run_end += 1;
            }
            let key = IVec3::from_array(key_arr);
            min_k = min_k.min(key);
            max_k = max_k.max(key);
            let start = u32::try_from(run_start).expect("fewer than 2^32 listed cells");
            let end = u32::try_from(run_end).expect("fewer than 2^32 listed cells");
            chunks.insert(key, start..end);
            for &(_, cell) in &grouped[run_start..run_end] {
                chunk_cells.push(cell);
            }
            run_start = run_end;
        }
        Self {
            cells,
            bounds: Some((min_c, max_c)),
            chunks,
            chunk_cells: chunk_cells.into_boxed_slice(),
            chunk_bounds: Some((min_k, max_k)),
            exact_folder,
        }
    }

    /// Returns an index containing all cells of `self` plus `cell`.
    pub fn with_cell(&self, cell: Cell) -> Self {
        let Err(at) = self.cells.binary_search(&cell) else {
            return self.clone();
        };
        let mut next = Vec::with_capacity(self.cells.len() + 1);
        next.extend_from_slice(&self.cells[..at]);
        next.push(cell);
        next.extend_from_slice(&self.cells[at..]);
        Self::from_sorted(Arc::from(next), self.exact_folder)
    }

    /// All listed cells, sorted ascending and deduplicated.
    pub fn cells(&self) -> &[Cell] {
        &self.cells
    }

    /// Iterates over all listed cells in ascending order.
    pub fn iter(&self) -> std::slice::Iter<'_, Cell> {
        self.cells.iter()
    }

    /// Whether the index holds no cells.
    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// How many cells the index holds.
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// Whether the cells' folder path matched the filesystem case byte-for-byte when listed.
    pub fn exact_folder(&self) -> bool {
        self.exact_folder
    }

    /// Whether `cell` is listed in this index.
    pub fn contains(&self, cell: Cell) -> bool {
        self.cells.binary_search(&cell).is_ok()
    }

    /// Calls `f` for every listed cell that could lie within `radius + 1.5 * size` of any source.
    ///
    /// Overlapping sources may visit a cell more than once; callers deduplicate.
    pub fn visit_within(&self, sources: &[(DVec3, f32)], size: f32, f: impl FnMut(Cell)) {
        self.visit_within_slice(
            sources,
            |&(at, radius)| (at.to_array(), f64::from(radius)),
            f64::from(size),
            f,
        );
    }

    fn visit_within_f64(&self, sources: &[([f64; 3], f64)], size: f64, f: impl FnMut(Cell)) {
        self.visit_within_slice(sources, |&source| source, size, f);
    }

    fn visit_within_slice<S>(
        &self,
        sources: &[S],
        extract: impl Fn(&S) -> ([f64; 3], f64),
        size: f64,
        mut f: impl FnMut(Cell),
    ) {
        if self.cells.is_empty() || sources.is_empty() || !(size.is_finite() && size > 0.0) {
            return;
        }
        if self.cells.len() <= LINEAR_CELLS {
            for &cell in self.cells.iter() {
                f(cell);
            }
            return;
        }
        let Some((min_c, max_c)) = self.bounds else {
            return;
        };
        let Some((min_k, max_k)) = self.chunk_bounds else {
            return;
        };
        enum BoxResult {
            Empty,
            Chunks(IVec3, IVec3),
            ScanAll,
        }
        let chunk_box = |at: [f64; 3], reach: f64| -> BoxResult {
            let mut low_c = [0i32; 3];
            let mut high_c = [0i32; 3];
            for axis in 0..3 {
                let slop = (at[axis].abs() + reach) * (4.0 * f64::EPSILON);
                if !slop.is_finite() || slop >= size {
                    return BoxResult::ScanAll;
                }
                let low_f = ((at[axis] - reach - slop) / size).floor() - 1.0;
                let high_f = ((at[axis] + reach + slop) / size).floor() + 1.0;
                let min_f = f64::from(min_c[axis]);
                let max_f = f64::from(max_c[axis]);
                if high_f < min_f || low_f > max_f {
                    return BoxResult::Empty;
                }
                low_c[axis] = if low_f <= min_f {
                    min_c[axis]
                } else {
                    (low_f as i32).max(min_c[axis])
                };
                high_c[axis] = if high_f >= max_f {
                    max_c[axis]
                } else {
                    (high_f as i32).min(max_c[axis])
                };
            }
            let low_k = chunk_of(IVec3::from_array(low_c)).max(min_k);
            let high_k = chunk_of(IVec3::from_array(high_c)).min(max_k);
            if low_k.x <= high_k.x && low_k.y <= high_k.y && low_k.z <= high_k.z {
                BoxResult::Chunks(low_k, high_k)
            } else {
                BoxResult::Empty
            }
        };

        let mut total_probes = 0u128;
        let chunks_len = self.chunks.len() as u128;
        let cells_len = self.cells.len() as u128;
        for source in sources {
            let (at, radius) = extract(source);
            if !at.iter().all(|axis| axis.is_finite()) {
                continue;
            }
            let reach = radius + 1.5 * size;
            if reach.is_nan() || reach < 0.0 {
                continue;
            }
            if !reach.is_finite() {
                for &cell in self.cells.iter() {
                    f(cell);
                }
                return;
            }
            let (low_k, high_k) = match chunk_box(at, reach) {
                BoxResult::Empty => continue,
                BoxResult::ScanAll => {
                    for &cell in self.cells.iter() {
                        f(cell);
                    }
                    return;
                }
                BoxResult::Chunks(low_k, high_k) => (low_k, high_k),
            };
            let dx = (i64::from(high_k.x) - i64::from(low_k.x) + 1) as u128;
            let dy = (i64::from(high_k.y) - i64::from(low_k.y) + 1) as u128;
            let dz = (i64::from(high_k.z) - i64::from(low_k.z) + 1) as u128;
            let vol = dx.saturating_mul(dy).saturating_mul(dz);
            total_probes = total_probes.saturating_add(vol);
            if vol >= chunks_len || total_probes >= cells_len {
                for &cell in self.cells.iter() {
                    f(cell);
                }
                return;
            }
        }

        for source in sources {
            let (at, radius) = extract(source);
            if !at.iter().all(|axis| axis.is_finite()) {
                continue;
            }
            let reach = radius + 1.5 * size;
            if reach.is_nan() || reach < 0.0 {
                continue;
            }
            let BoxResult::Chunks(low_k, high_k) = chunk_box(at, reach) else {
                continue;
            };
            for x in low_k.x..=high_k.x {
                for y in low_k.y..=high_k.y {
                    for z in low_k.z..=high_k.z {
                        if let Some(range) = self.chunks.get(&IVec3::new(x, y, z)) {
                            for &cell in &self.chunk_cells[range.start as usize..range.end as usize]
                            {
                                f(cell);
                            }
                        }
                    }
                }
            }
        }
    }
}

/// What a world holds of its cells beside its entities.
///
/// - The cells in, and those coming in as the next tick starts.
/// - The digest of each came-in cell's file (or the game's text). So what the cell keeps stands for
///   it, and a peer or replay with another file is told.
/// - For a cell in that came only from that text: the digest of what its roots save as they came
///   ([`came_as`]). A cell going out unchanged keeps nothing and returns from its source.
/// - What each cell out keeps.
/// - Cells whose load was refused. They retry only after every streaming source has gone.
///
/// Saved, so snapshots, joiners and server clients have it. A world without [`Cells`] holds
/// nothing, so its hash reads none.
#[derive(Clone, Debug, Default, PartialEq)]
#[doc(hidden)]
pub struct CellState {
    pub cells_in: BTreeSet<Cell>,
    pub coming: BTreeSet<Cell>,
    pub files: BTreeMap<Cell, u64>,
    pub came_as: BTreeMap<Cell, u64>,
    pub kept: BTreeMap<Cell, Kept>,
    pub refused: BTreeSet<Cell>,
}

/// What a cell out keeps: its entities as scene texts that come back in order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Kept {
    pub texts: Vec<KeptText>,
}

/// A scene text a cell keeps, and its digest.
///
/// The text is shared, so copies copy a pointer. The world's hash reads the digest in the text's
/// place.
#[derive(Clone, Debug, PartialEq)]
pub struct KeptText {
    pub text: Arc<str>,
    pub digest: u64,
}

impl KeptText {
    fn new(text: &str) -> Self {
        Self {
            digest: text_digest(text),
            text: text.into(),
        }
    }
}

impl CellState {
    /// Whether it holds nothing; the world's hash then leaves it out.
    pub fn is_empty(&self) -> bool {
        self.cells_in.is_empty()
            && self.coming.is_empty()
            && self.files.is_empty()
            && self.came_as.is_empty()
            && self.kept.is_empty()
            && self.refused.is_empty()
    }
}

/// [`CellState`] as a snapshot file holds it.
#[derive(Serialize, Deserialize)]
struct SavedCells {
    cells_in: Vec<[i32; 3]>,
    coming: Vec<[i32; 3]>,
    files: Vec<([i32; 3], u64)>,
    // Empty in older snapshots: each cell in keeps what it holds as it goes.
    #[serde(default)]
    came_as: Vec<([i32; 3], u64)>,
    kept: Vec<SavedKept>,
    refused: Vec<[i32; 3]>,
}

#[derive(Serialize, Deserialize)]
struct SavedKept {
    cell: [i32; 3],
    texts: Vec<String>,
}

/// As JSON on one line: its strings keep a scene text's line breaks escaped.
impl Saved for CellState {
    const NAME: &'static str = "cells";

    /// Covers JSON deserialization into [`SavedCells`] and conversion into [`CellState`] before
    /// [`kept_bytes`](Saved::kept_bytes) releases the transient parse slack.
    const GROWTH: usize = 32;

    fn save(&self, _: &World) -> Result<String> {
        let cells = |cells: &BTreeSet<Cell>| cells.iter().map(|cell| cell.0.to_array()).collect();
        let digests = |digests: &BTreeMap<Cell, u64>| {
            (digests.iter())
                .map(|(cell, &digest)| (cell.0.to_array(), digest))
                .collect()
        };
        let saved = SavedCells {
            cells_in: cells(&self.cells_in),
            coming: cells(&self.coming),
            files: digests(&self.files),
            came_as: digests(&self.came_as),
            kept: (self.kept.iter())
                .map(|(cell, kept)| SavedKept {
                    cell: cell.0.to_array(),
                    texts: kept
                        .texts
                        .iter()
                        .map(|kept| kept.text.to_string())
                        .collect(),
                })
                .collect(),
            refused: cells(&self.refused),
        };
        serde_json::to_string(&saved)
            .map_err(|error| Error::new(codes::SNAPSHOT_BAD, error.to_string()))
    }

    fn load(text: &str, _: &World) -> Result<Self> {
        let saved: SavedCells = serde_json::from_str(text).map_err(|error| {
            let message = format!("the cells' state isn't one: {error}");
            Error::new(codes::SNAPSHOT_BAD, message)
        })?;
        let cell = |at: [i32; 3]| Cell(IVec3::from_array(at));
        let kept = saved.kept.into_iter().map(|kept| {
            let texts = kept
                .texts
                .into_iter()
                .map(|text| KeptText::new(&text))
                .collect();
            (cell(kept.cell), Kept { texts })
        });
        let digests = |digests: Vec<([i32; 3], u64)>| {
            let digests = digests.into_iter();
            digests.map(|(at, digest)| (cell(at), digest)).collect()
        };
        Ok(Self {
            cells_in: saved.cells_in.into_iter().map(cell).collect(),
            coming: saved.coming.into_iter().map(cell).collect(),
            files: digests(saved.files),
            came_as: digests(saved.came_as),
            kept: kept.collect(),
            refused: saved.refused.into_iter().map(cell).collect(),
        })
    }

    /// Like [`load`](Saved::load), refusing a kept scene text past
    /// [`MOST_SCENE`] bytes, the most a run reads of a scene file
    /// (`snapshot.too_large`). Such a text would parse into far more as its cell came in.
    fn load_sent(text: &str, world: &World) -> Result<Self> {
        let state = Self::load(text, world)?;
        let texts = state.kept.values().flat_map(|kept| &kept.texts);
        if let Some(long) = texts
            .map(|kept| kept.text.len())
            .find(|&len| len > MOST_SCENE)
        {
            let message = format!(
                "a cell keeps a scene text of {long} bytes, past the {MOST_SCENE} a run reads of a \
                 scene file"
            );
            return Err(Error::new(codes::SNAPSHOT_TOO_LARGE, message));
        }
        Ok(state)
    }

    fn kept_bytes(&self) -> Option<usize> {
        const BTREE_ENTRY: usize = 64;
        const ARC_HEADER: usize = 2 * size_of::<usize>();
        let entries = self
            .cells_in
            .len()
            .saturating_add(self.coming.len())
            .saturating_add(self.files.len())
            .saturating_add(self.came_as.len())
            .saturating_add(self.kept.len())
            .saturating_add(self.refused.len());
        let texts: usize = self
            .kept
            .values()
            .map(|kept| {
                let vec_room = kept.texts.capacity().saturating_mul(size_of::<KeptText>());
                let strings: usize = kept
                    .texts
                    .iter()
                    .map(|kept| ARC_HEADER.saturating_add(kept.text.len()))
                    .sum();
                vec_room.saturating_add(strings)
            })
            .sum();
        Some(
            size_of::<Self>()
                .saturating_add(entries.saturating_mul(BTREE_ENTRY))
                .saturating_add(texts),
        )
    }
}

/// What a server's client sees ([`World::seen_by`](WorldCellsInternal::seen_by)), held by its
/// states ([`World::save_seen`], [`World::hash_seen`]).
///
/// - By slot, whether the entity is hidden. A hidden entity is a streamed root of an unseen cell,
///   or is under one. So no shown entity has a hidden child, and none lies past the end.
/// - The cells' state in place of the server's: only the cells it sees in.
#[derive(Debug, Default, PartialEq)]
pub struct Seen {
    pub hidden: Vec<bool>,
    pub cells: CellState,
}

/// The squared distance from `cell` to the nearest of `sources` (position, radius) whose radius
/// plus `reach` reaches it.
fn nearest_source(sources: &[([f64; 3], f64)], cell: Cell, reach: f64, size: f64) -> Option<f64> {
    let near = sources.iter().filter_map(|&(at, radius)| {
        let distance = cell.distance_squared(at, size);
        let reach = radius + reach;
        (distance.is_finite() && reach >= 0.0 && distance <= reach * reach).then_some(distance)
    });
    near.min_by(f64::total_cmp)
}

/// What a cell brings in, each text parsed by [`World::parse_scene`].
///
/// - Its file's text with the digest, if the cell is yet to come in.
/// - Each text it keeps, in turn.
/// - If it brings only its file's text: what its roots save as they come ([`came_as`]).
pub struct Entering {
    pub file: Option<(u64, Parsed)>,
    pub kept: Vec<Parsed>,
    pub came_as: Option<u64>,
}

/// The digest of what `file`'s roots save as once given [`Streamed`].
///
/// `file` is a cell's file text or the game's making. It's loaded in a scratch world of `world`'s
/// types and assets, on any thread. The digest is what the roots save as going out if nothing
/// changed them. `None` for a text that doesn't load or save there, such as one referring to an
/// outside entity. Its cell then keeps what it holds as it goes out.
pub fn came_as(world: &World, file: &str) -> Option<u64> {
    let _zone = gg_core::zone!();
    let mut loaded = world.scratch();
    let roots = loaded.load_scene(file).ok()?;
    for &root in &roots {
        loaded.insert(root, Streamed).expect("loaded");
    }
    let saved = loaded.save_scene(&roots).ok()?;
    Some(text_digest(&saved))
}

/// What the cells' step does as a tick ends
/// ([`World::plan_cells`](WorldCellsInternal::plan_cells)). Kept between ticks so a quiet tick
/// allocates nothing once it has grown. Cells are in order.
#[derive(Default)]
pub struct Plan {
    pub leaving: Vec<Cell>,
    pub entering: Vec<Cell>,
    /// The streamed roots the tick left in cells out, and the roots of the cells going out. Each
    /// is sorted by cell, then ID. Roots left in cells out go out at once into their cells' keep.
    pub strays: Vec<(Cell, Entity)>,
    pub leavers: Vec<(Cell, Entity)>,
    /// The refused cells whose streaming sources have gone, which may retry.
    pub forgotten: Vec<Cell>,
    pub full: bool,
    /// The cells out within a streaming source's radius plus 1.5 cells: those to prepare ahead (the
    /// engine's `Preparing`).
    ///
    /// Each has how far past that radius it is. They're nearest first, at most [`MOST_CELLS`].
    /// Preparing them changes nothing in the world.
    pub ahead: Vec<(f64, Cell)>,
    /// `ahead`'s cells, in order, to search.
    pub nearby: Vec<Cell>,
    /// Scratch for [`World::plan_cells`](WorldCellsInternal::plan_cells).
    ///
    /// - Streaming sources (position, radius).
    /// - Streamed roots with cell and ID.
    /// - Made cells near a streaming source.
    /// - Would-be cells in, with squared distance to the nearest streaming source.
    /// - The walk under a root for a streaming source.
    sources: Vec<([f64; 3], f64)>,
    roots: Vec<(Cell, EntityId, Entity)>,
    made: Vec<Cell>,
    near: Vec<(f64, Cell)>,
    walk: Vec<Entity>,
}

impl Plan {
    pub fn is_empty(&self) -> bool {
        self.leaving.is_empty()
            && self.entering.is_empty()
            && self.strays.is_empty()
            && self.forgotten.is_empty()
            && !self.full
    }
}

/// What worlds of cells add to [`World`]: the cells in, and the cell a point is in.
///
/// It's implemented only for `World`. The prelude brings it in scope.
pub trait WorldCells: Sealed {
    /// The cells in, in order; none without [`Cells`].
    fn cells_in(&self) -> impl Iterator<Item = Cell> + '_;

    /// The cell `point` is in, under the world's [`Cells`]. `None` without one, or if its size
    /// isn't finite and positive.
    fn cell_at(&self, point: DVec3) -> Option<Cell>;
}

impl WorldCells for World {
    fn cells_in(&self) -> impl Iterator<Item = Cell> + '_ {
        let state = self.resource::<CellState>();
        state
            .into_iter()
            .flat_map(|state| state.cells_in.iter().copied())
    }

    fn cell_at(&self, point: DVec3) -> Option<Cell> {
        let (_, cells, _) = self.world_cells()?;
        let size = cells.size;
        (size.is_finite() && size > 0.0).then(|| Cell::at(point, size))
    }
}

/// The engine's own part of cells in [`World`]: planning the cells' step, bringing cells in and
/// out, and what their files hold.
#[doc(hidden)]
pub trait WorldCellsInternal {
    /// Cells in, and cells out that keep something, for the tool API's `status`. `None` if no cell
    /// ever came in.
    #[cfg(feature = "dev")]
    fn cell_counts(&self) -> Option<(usize, usize)>;

    /// The world's [`Cells`] (the lowest ID's), that ID, and how many entities have one.
    fn world_cells(&self) -> Option<(EntityId, &Cells, usize)>;

    /// Empties what the world holds of its cells, like a scene change empties its entities.
    ///
    /// The resource stays, because a client keeps a resource its server's state lacks. So the
    /// client's copy empties too.
    fn empty_cells(&mut self);

    /// Fills `plan` with what the cells' step does as this tick ends, for cells of side `size`.
    ///
    /// `listed` are the cells with files, in order. `made` is the first and last cell the game
    /// makes.
    ///
    /// - A cell farther than a streaming source's radius plus half a cell from every streaming
    ///   source goes out, with its streamed roots except those that are or hold a streaming source.
    /// - A cell out within a streaming source's radius comes in if it has a file, is made, keeps
    ///   something or holds a streamed root, and isn't refused. Past [`MOST_CELLS`], the nearest
    ///   come in.
    /// - A streamed root in a cell out that doesn't come in goes out at once.
    /// - A refused cell beyond that reach of every streaming source is forgotten.
    ///
    /// `extra` (position, radius) is a streaming source too: a development build's viewport
    /// viewpoint while the run is stopped (`Context::stream_stopped`).
    fn plan_cells(
        &self,
        size: f32,
        listed: &CellIndex,
        made: Option<(Cell, Cell)>,
        extra: Option<([f64; 3], f64)>,
        plan: &mut Plan,
    );

    /// Fills `roots` with the streamed roots, each with its cell and ID, ordered by cell, then ID.
    /// A root's cell is found by its [`Transform`], or is the origin's without one.
    fn streamed_roots(&self, size: f32, roots: &mut Vec<(Cell, EntityId, Entity)>);

    /// What player `player`'s client sees, as a server's states send it.
    ///
    /// `had` are the cells it saw. It sees:
    ///
    /// - Each cell in that's within the radius of a [`StreamingSource`] of its own, and each cell
    ///   in it saw within the radius plus half a cell. A streaming source is its own when its or an
    ///   ancestor's [`Owner`] names the player.
    /// - Every entity except the streamed roots of unseen cells and what's under them. A root that
    ///   is or holds a streaming source of its own stays seen.
    ///
    /// A streaming source no player owns is no client's. Without [`Cells`], or with a size that
    /// isn't finite and positive, nothing is hidden and no cell is seen.
    fn seen_by(&self, player: u8, had: &BTreeSet<Cell>) -> Seen;

    /// Takes `roots`, streamed roots of `cell`, out of the world with everything under them.
    ///
    /// They go into the cell's keep as a scene text after its others. If `leaving`, they go with
    /// the cell going out; else they go at once into a cell out. A cell going out whose roots save
    /// as they came ([`came_as`]) keeps nothing. Its file is then no longer noted as come in, so it
    /// returns from its source. Returns how many roots went.
    ///
    /// Fails like [`save_scene`](World::save_scene), taking none out. For example, a root may refer
    /// to an entity that doesn't go with it.
    fn keep_cell(&mut self, cell: Cell, roots: &[Entity], leaving: bool) -> Result<usize>;

    /// Takes `cell` out while the run is stopped (`Context::stream_stopped`).
    ///
    /// `roots`, its streamed roots, go with everything under them, keeping nothing. Its file is no
    /// longer noted as come in, so the cell comes in from its file again.
    #[cfg(feature = "dev")]
    fn forget_cell(&mut self, cell: Cell, roots: &[Entity]);

    /// Notes that `cell`'s file, of digest `digest`, now holds the cell as the world does. So the
    /// cell is in, even one that a root was moved to and the save made the file of, and doesn't
    /// come in from it. Also forgets what its roots came as.
    #[cfg(feature = "dev")]
    fn note_filed(&mut self, cell: Cell, digest: u64);

    /// Forgets what `cell`'s roots came as ([`came_as`]) when their source text changes. The cell
    /// then keeps what it holds as it goes out, because returning from the old text would lose an
    /// edit.
    fn forget_came_as(&mut self, cell: Cell);

    /// Has the texts that cells out keep name the assets at `paths` as the world does now, where the
    /// texts name them by path. So the texts outlive a rename of the files.
    ///
    /// `before` are the world's assets before they were named so. A cell in whose roots saved as they
    /// came ([`came_as`]) is noted to save so by the names now too.
    #[cfg(feature = "dev")]
    fn rename_in_cells(&mut self, before: &Arc<Assets>, paths: &[Arc<str>]);

    /// The cell whose file has path `author` from the asset root, under the world's [`Cells`].
    fn cell_of_file(&self, author: &str) -> Option<Cell>;

    /// Like [`cell_of_file`](Self::cell_of_file), but only if the cell is in and its file has come
    /// in, so a save of the file applies.
    #[cfg(feature = "dev")]
    fn filed_cell_in(&self, author: &str) -> Option<Cell>;

    /// Saves `roots` and their descendants directly without [`Streamed`] on the roots, optionally
    /// writing the saved entities into `members`, and returns `(canonical_text, reads_entities)`.
    ///
    /// Fails like [`save_scene`](World::save_scene) for `roots`.
    #[cfg(feature = "dev")]
    fn save_cell_roots(
        &self,
        roots: &[Entity],
        members: Option<&mut Vec<Entity>>,
    ) -> Result<(String, bool)>;

    /// What a cell's file should be written as, if that differs from `file`.
    ///
    /// The text comes from `roots`: the cell's streamed roots, with everything under them. `file`
    /// is the file's text as last applied, `None` if it hasn't come in. Returns nothing for a
    /// rootless cell whose file hasn't come in. Texts are compared and written
    /// [canonical](Self::cell_canonical). A `file` that no longer loads differs.
    ///
    /// Fails like [`save_scene`](World::save_scene) for `roots`.
    #[cfg(feature = "dev")]
    fn cell_written(&self, file: Option<&str>, roots: &[Entity]) -> Result<Option<String>>;

    /// Scene `text` as a cell's file holds it: [canonical](World::scene_canonical), with roots
    /// lacking the [`Streamed`] a cell's load gives them.
    ///
    /// Fails like `scene_canonical`.
    #[cfg(feature = "dev")]
    fn cell_canonical(&self, text: &str) -> Result<String>;

    /// Scene `text` canonical with its roots given [`Streamed`], as a cell brings them in. It's
    /// used to compare a cell file's save with the cell in.
    ///
    /// Fails like [`scene_canonical`](World::scene_canonical).
    #[cfg(feature = "dev")]
    fn streamed_text(&self, text: &str) -> Result<String>;

    /// Notes that `cells` come in as the next tick starts ([`enter_cell`](Self::enter_cell)).
    fn note_coming(&mut self, cells: &[Cell]);

    /// Takes the cells coming in, in order. They're no longer noted.
    fn take_coming(&mut self) -> BTreeSet<Cell>;

    /// Brings `cell` in with `entering`'s texts in turn, each root given [`Streamed`].
    ///
    /// It notes the file's digest and what the roots came as, if given. Returns how many roots
    /// came. All or none: if a text is refused, the cell stays as it was.
    ///
    /// Fails like `commit_scene`, such as for an ID a live entity has
    /// (`ecs.id_taken`).
    fn enter_cell(&mut self, cell: Cell, entering: Entering) -> Result<usize>;

    /// Notes that `cell`'s load was refused, so it doesn't retry while a streaming source stays
    /// near.
    fn refuse_cell(&mut self, cell: Cell);

    /// Forgets that `cells` were refused, so they retry as a streaming source comes near.
    fn forget_refused(&mut self, cells: &[Cell]);

    /// `cell`'s file's path from the asset root, under the world's [`Cells`]. Without one, the
    /// folder is `?`.
    fn cell_file(&self, cell: Cell) -> String;

    /// The first cell, in order, that both worlds brought in from files of different digests.
    /// Returns its [path](Self::cell_file), and the digests of this world's file and `other`'s.
    fn cell_file_parted(&self, other: &World) -> Option<(String, u64, u64)>;
}

impl WorldCellsInternal for World {
    #[cfg(feature = "dev")]
    fn cell_counts(&self) -> Option<(usize, usize)> {
        let state = self.resource::<CellState>()?;
        Some((state.cells_in.len(), state.kept.len()))
    }

    fn world_cells(&self) -> Option<(EntityId, &Cells, usize)> {
        let mut lowest: Option<(EntityId, &Cells)> = None;
        let mut count = 0;
        for (entity, cells) in self.query::<(Entity, &Cells)>() {
            let id = self.id(entity).expect("a query's entities are alive");
            count += 1;
            if lowest.is_none_or(|(low, _)| id < low) {
                lowest = Some((id, cells));
            }
        }
        lowest.map(|(id, cells)| (id, cells, count))
    }

    fn empty_cells(&mut self) {
        if let Some(state) = self.resource_mut::<CellState>() {
            *state = CellState::default();
        }
    }

    fn plan_cells(
        &self,
        size: f32,
        listed: &CellIndex,
        made: Option<(Cell, Cell)>,
        extra: Option<([f64; 3], f64)>,
        plan: &mut Plan,
    ) {
        let _zone = gg_core::zone!();
        let Plan {
            leaving,
            entering,
            strays,
            leavers,
            forgotten,
            full,
            ahead,
            nearby,
            sources,
            roots,
            made: made_near,
            near,
            walk,
        } = plan;
        leaving.clear();
        entering.clear();
        forgotten.clear();
        strays.clear();
        leavers.clear();
        near.clear();
        ahead.clear();
        *full = false;
        sources.clear();
        for (entity, source) in self.query::<(Entity, &StreamingSource)>() {
            let at = self
                .global_transform(entity)
                .expect("alive")
                .matrix
                .translation;
            if at.is_finite() {
                sources.push((at.to_array(), f64::from(source.radius)));
            }
        }
        if let Some((at, radius)) = extra
            && at.iter().all(|axis| axis.is_finite())
        {
            sources.push((at, radius));
        }
        self.streamed_roots(size, roots);
        let size = f64::from(size);
        // The made cells within each streaming source's reach, for preparing ahead, by [`looked`]'s
        // box.
        made_near.clear();
        if let Some((from, to)) = made {
            for &(at, radius) in sources.iter() {
                let reach = radius + 1.5 * size;
                if reach < 0.0 || reach.is_nan() {
                    continue;
                }
                let (low, high) = looked(at, reach, size, (from.0, to.0));
                for x in low.x..=high.x {
                    for y in low.y..=high.y {
                        for z in low.z..=high.z {
                            made_near.push(Cell(IVec3::new(x, y, z)));
                        }
                    }
                }
            }
        }
        let nearest = |cell: Cell, reach: f64| nearest_source(sources, cell, reach, size);
        let empty = CellState::default();
        let state = self.resource::<CellState>().unwrap_or(&empty);
        for &cell in &state.cells_in {
            if nearest(cell, size / 2.0).is_none() {
                leaving.push(cell);
            }
        }
        for &cell in &state.refused {
            if nearest(cell, size / 2.0).is_none() {
                forgotten.push(cell);
            }
        }
        let out = |cell: &Cell| {
            !state.cells_in.contains(cell)
                && !state.coming.contains(cell)
                && !state.refused.contains(cell)
        };
        let kept = state.kept.keys();
        let rooted = roots.iter().map(|&(cell, ..)| cell);
        // How far `cell` is past the nearest streaming source's radius, if within one's radius plus
        // 1.5 cells. It takes a square root, so it's only for ordering what's prepared ahead, never
        // for the plan.
        let past = |cell: Cell| {
            let past = sources.iter().filter_map(|&(at, radius)| {
                let reach = radius + 1.5 * size;
                let distance = cell.distance_squared(at, size);
                (distance.is_finite() && reach >= 0.0 && distance <= reach * reach)
                    .then(|| distance.sqrt() - radius)
            });
            past.min_by(f64::total_cmp)
        };
        let mut eval_near_ahead = |cell: Cell| {
            if !out(&cell) {
                return;
            }
            if let Some(distance) = nearest(cell, 0.0) {
                near.push((distance, cell));
            }
            if let Some(past) = past(cell) {
                ahead.push((past, cell));
            }
        };
        listed.visit_within_f64(sources, size, &mut eval_near_ahead);
        for &cell in made_near.iter() {
            if !listed.contains(cell) {
                eval_near_ahead(cell);
            }
        }
        for cell in kept.copied().chain(rooted) {
            eval_near_ahead(cell);
        }
        let by_distance =
            |a: &(f64, Cell), b: &(f64, Cell)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1));
        near.sort_unstable_by(by_distance);
        near.dedup_by_key(|&mut (_, cell)| cell);
        ahead.sort_unstable_by(by_distance);
        ahead.dedup_by_key(|&mut (_, cell)| cell);
        ahead.truncate(MOST_CELLS);
        nearby.clear();
        nearby.extend(ahead.iter().map(|&(_, cell)| cell));
        nearby.sort_unstable();
        let room = MOST_CELLS.saturating_sub(state.cells_in.len() - leaving.len());
        if near.len() > room {
            *full = true;
            near.truncate(room);
        }
        entering.extend(near.iter().map(|&(_, cell)| cell));
        entering.sort_unstable();
        for &(cell, _, root) in roots.iter() {
            let going = leaving.binary_search(&cell).is_ok();
            let staying = !going && state.cells_in.contains(&cell);
            if staying
                || entering.binary_search(&cell).is_ok()
                || holds_streaming_source(self, root, walk)
            {
                continue;
            }
            match going {
                true => leavers.push((cell, root)),
                false => strays.push((cell, root)),
            }
        }
    }

    fn streamed_roots(&self, size: f32, roots: &mut Vec<(Cell, EntityId, Entity)>) {
        roots.clear();
        for (entity, _) in self.query::<(Entity, &Streamed)>() {
            if self.parent(entity).expect("alive").is_some() {
                continue;
            }
            let at = self
                .get::<Transform>(entity)
                .map_or(DVec3::ZERO, |at| at.translation);
            let id = self.id(entity).expect("alive");
            roots.push((Cell::at(at, size), id, entity));
        }
        roots.sort_unstable_by_key(|&(cell, id, _)| (cell, id));
    }

    fn seen_by(&self, player: u8, had: &BTreeSet<Cell>) -> Seen {
        let _zone = gg_core::zone!();
        let mut seen = Seen::default();
        let size = self.world_cells().map(|(_, cells, _)| cells.size);
        let Some(size) = size.filter(|size| size.is_finite() && *size > 0.0) else {
            return seen;
        };
        let (mut sources, mut own) = (Vec::new(), Vec::new());
        for (entity, source) in self.query::<(Entity, &StreamingSource)>() {
            let mut root = entity;
            let mut owner = None;
            loop {
                owner = owner.or(self.get::<Owner>(root).map(|owner| owner.player));
                match self.parent(root).expect("alive") {
                    Some(parent) => root = parent,
                    None => break,
                }
            }
            if owner == Some(player) {
                let at = self
                    .global_transform(entity)
                    .expect("alive")
                    .matrix
                    .translation;
                if at.is_finite() {
                    sources.push((at.to_array(), f64::from(source.radius)));
                }
                own.push(root);
            }
        }
        let wide = f64::from(size);
        let state = self.resource::<CellState>();
        for &cell in state.iter().flat_map(|state| &state.cells_in) {
            let reach = if had.contains(&cell) { wide / 2.0 } else { 0.0 };
            if nearest_source(&sources, cell, reach, wide).is_some() {
                seen.cells.cells_in.insert(cell);
            }
        }
        let mut walk = Vec::new();
        for (root, _) in self.query::<(Entity, &Streamed)>() {
            let at = self
                .get::<Transform>(root)
                .map_or(DVec3::ZERO, |at| at.translation);
            if self.parent(root).expect("alive").is_some()
                || own.contains(&root)
                || seen.cells.cells_in.contains(&Cell::at(at, size))
            {
                continue;
            }
            walk.push(root);
            while let Some(entity) = walk.pop() {
                let slot = entity.slot();
                if seen.hidden.len() <= slot {
                    seen.hidden.resize(slot + 1, false);
                }
                seen.hidden[slot] = true;
                walk.extend(self.children(entity).expect("alive"));
            }
        }
        seen
    }

    fn keep_cell(&mut self, cell: Cell, roots: &[Entity], leaving: bool) -> Result<usize> {
        let state = self.resource::<CellState>();
        let came_as = state.and_then(|state| state.came_as.get(&cell).copied());
        let came_as = came_as.filter(|_| leaving);
        // A cell that came with roots and goes with none saves as a scene of none.
        let text = match (roots, came_as) {
            ([], None) => None,
            (roots, _) => {
                let (text, gone) = self.save_scene_noting(roots)?;
                for gone in gone {
                    let (entity, component, to) = (gone.entity, &gone.component, gone.to);
                    warn!(
                        code = codes::SCENE_GONE_REFERENCE.as_str(),
                        %cell,
                        %entity,
                        component,
                        "Cell {cell}: entity {entity}'s `{component}` refers to entity {to}, which \
                         was despawned, so the text the cell keeps {}",
                        gone.saved_as()
                    );
                }
                Some(text)
            }
        };
        let unchanged = came_as.is_some() && came_as == text.as_deref().map(text_digest);
        for &root in roots {
            self.despawn(root).expect("a streamed root is alive");
        }
        let state = cell_state_mut(self);
        if leaving {
            state.cells_in.remove(&cell);
            state.came_as.remove(&cell);
        }
        if unchanged {
            state.files.remove(&cell);
        } else if let Some(text) = text.filter(|_| !roots.is_empty()) {
            state
                .kept
                .entry(cell)
                .or_default()
                .texts
                .push(KeptText::new(&text));
        }
        Ok(roots.len())
    }

    #[cfg(feature = "dev")]
    fn forget_cell(&mut self, cell: Cell, roots: &[Entity]) {
        for &root in roots {
            self.despawn(root).expect("a streamed root is alive");
        }
        let state = cell_state_mut(self);
        state.cells_in.remove(&cell);
        state.files.remove(&cell);
        state.came_as.remove(&cell);
    }

    #[cfg(feature = "dev")]
    fn note_filed(&mut self, cell: Cell, digest: u64) {
        let state = cell_state_mut(self);
        state.files.insert(cell, digest);
        state.cells_in.insert(cell);
        self.forget_came_as(cell);
    }

    fn forget_came_as(&mut self, cell: Cell) {
        if let Some(state) = self.resource_mut::<CellState>() {
            state.came_as.remove(&cell);
        }
    }

    #[cfg(feature = "dev")]
    fn rename_in_cells(&mut self, before: &Arc<Assets>, paths: &[Arc<str>]) {
        let Some(CellState { kept, came_as, .. }) = self.resource::<CellState>() else {
            return;
        };
        let (mut kept, mut came_as) = (kept.clone(), came_as.clone());
        let quoted = paths.iter().map(|path| {
            let mut quoted = String::new();
            crate::ecs::quote(&mut quoted, path);
            quoted
        });
        let quoted: Vec<String> = quoted.collect();
        let names = |text: &str| quoted.iter().any(|path| text.contains(path));
        for kept in kept.values_mut().flat_map(|kept| &mut kept.texts) {
            if names(&kept.text)
                && let Ok(text) = self.scene_canonical(&kept.text)
            {
                *kept = KeptText::new(&text);
            }
        }
        let mut roots = Vec::new();
        if let Some((_, cells, _)) = self.world_cells() {
            self.streamed_roots(cells.size, &mut roots);
        }
        let saved = |world: &Self, cell: Cell| {
            let roots = roots.iter().filter(|(of, ..)| *of == cell);
            let roots: Vec<Entity> = roots.map(|&(.., root)| root).collect();
            world.save_scene(&roots).ok()
        };
        let now = Arc::clone(self.shared_assets());
        self.share_assets(before);
        came_as.retain(|&cell, digest| {
            let text = saved(self, cell);
            text.is_some_and(|text| names(&text) && text_digest(&text) == *digest)
        });
        self.share_assets(&now);
        for (&cell, digest) in &mut came_as {
            if let Some(text) = saved(self, cell) {
                *digest = text_digest(&text);
            }
        }
        let state = cell_state_mut(self);
        state.kept = kept;
        state.came_as.extend(came_as);
    }

    fn cell_of_file(&self, author: &str) -> Option<Cell> {
        let (_, cells, _) = self.world_cells()?;
        let name = author
            .strip_prefix(cells.folder.as_str())?
            .strip_prefix('/')?;
        Cell::of_file(name)
    }

    #[cfg(feature = "dev")]
    fn filed_cell_in(&self, author: &str) -> Option<Cell> {
        let cell = self.cell_of_file(author)?;
        let state = self.resource::<CellState>()?;
        (state.cells_in.contains(&cell) && state.files.contains_key(&cell)).then_some(cell)
    }

    #[cfg(feature = "dev")]
    fn save_cell_roots(
        &self,
        roots: &[Entity],
        members: Option<&mut Vec<Entity>>,
    ) -> Result<(String, bool)> {
        crate::ecs::save_cell_roots(self, roots, members)
    }

    #[cfg(feature = "dev")]
    fn cell_written(&self, file: Option<&str>, roots: &[Entity]) -> Result<Option<String>> {
        if roots.is_empty() && file.is_none() {
            return Ok(None);
        }
        let (now, _) = self.save_cell_roots(roots, None)?;
        let was = file.map(|file| self.cell_canonical(file));
        Ok((!matches!(was, Some(Ok(was)) if was == now)).then_some(now))
    }

    #[cfg(feature = "dev")]
    fn cell_canonical(&self, text: &str) -> Result<String> {
        let mut loaded = self.scratch();
        let roots = loaded.load_scene(text)?;
        for &root in &roots {
            loaded.remove::<Streamed>(root).expect("loaded");
        }
        loaded.save_scene(&roots)
    }

    #[cfg(feature = "dev")]
    fn streamed_text(&self, text: &str) -> Result<String> {
        let mut loaded = self.scratch();
        let roots = loaded.load_scene(text)?;
        for &root in &roots {
            loaded.insert(root, Streamed).expect("loaded");
        }
        loaded.save_scene(&roots)
    }

    fn note_coming(&mut self, cells: &[Cell]) {
        cell_state_mut(self).coming.extend(cells);
    }

    fn take_coming(&mut self) -> BTreeSet<Cell> {
        let state = self.resource_mut::<CellState>();
        state.map_or_else(BTreeSet::new, |state| mem::take(&mut state.coming))
    }

    fn enter_cell(&mut self, cell: Cell, entering: Entering) -> Result<usize> {
        let Entering {
            file,
            kept,
            came_as,
        } = entering;
        let (digest, file) = file.unzip();
        let mut roots = Vec::new();
        for parsed in file.into_iter().chain(kept) {
            match self.commit_scene(parsed) {
                Ok(loaded) => roots.extend(loaded),
                Err(error) => {
                    for &root in &roots {
                        self.despawn(root).expect("loaded");
                    }
                    return Err(error);
                }
            }
        }
        for &root in &roots {
            self.insert(root, Streamed).expect("loaded");
        }
        let state = cell_state_mut(self);
        state.kept.remove(&cell);
        state.cells_in.insert(cell);
        if let Some(digest) = digest {
            state.files.insert(cell, digest);
        }
        if let Some(came_as) = came_as {
            state.came_as.insert(cell, came_as);
        }
        Ok(roots.len())
    }

    fn refuse_cell(&mut self, cell: Cell) {
        cell_state_mut(self).refused.insert(cell);
    }

    fn forget_refused(&mut self, cells: &[Cell]) {
        let state = cell_state_mut(self);
        for cell in cells {
            state.refused.remove(cell);
        }
    }

    fn cell_file(&self, cell: Cell) -> String {
        let folder = self
            .world_cells()
            .map(|(_, cells, _)| cells.folder.as_str());
        format!("{}/{cell}.ron", folder.unwrap_or("?"))
    }

    fn cell_file_parted(&self, other: &World) -> Option<(String, u64, u64)> {
        let (ours, theirs) = (
            self.resource::<CellState>()?,
            other.resource::<CellState>()?,
        );
        let (cell, ours, theirs) = ours.files.iter().find_map(|(&cell, &ours)| {
            let &theirs = theirs.files.get(&cell)?;
            (ours != theirs).then_some((cell, ours, theirs))
        })?;
        Some((self.cell_file(cell), ours, theirs))
    }
}

fn holds_streaming_source(world: &World, root: Entity, walk: &mut Vec<Entity>) -> bool {
    walk.clear();
    walk.push(root);
    while let Some(entity) = walk.pop() {
        if world.get::<StreamingSource>(entity).is_some() {
            return true;
        }
        walk.extend(world.children(entity).expect("alive"));
    }
    false
}

fn cell_state_mut(world: &mut World) -> &mut CellState {
    if world.resource::<CellState>().is_none() {
        world.insert_resource(CellState::default());
    }
    world.resource_mut::<CellState>().expect("inserted")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ecs::Budget;

    fn cell_world(seed: u64) -> World {
        let mut world = World::seeded(seed);
        world.register_saved::<CellState>().expect("saved");
        world
    }

    fn saved_cells(bytes: usize) -> (CellState, String) {
        let inside = Cell(IVec3::new(-1, 2, 3));
        let kept = Kept {
            texts: vec![KeptText::new("first\n"), KeptText::new(&"x".repeat(bytes))],
        };
        let cells = CellState {
            cells_in: [inside].into(),
            coming: [Cell(IVec3::X)].into(),
            files: [(inside, 11)].into(),
            came_as: [(inside, 23)].into(),
            kept: [(Cell(IVec3::Y), kept)].into(),
            refused: [Cell(IVec3::Z)].into(),
        };
        let mut saved = cell_world(1);
        saved.insert_resource(cells.clone());
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        (cells, text)
    }

    /// A world from another run whose cells keep a scene text past 16 MiB, the most a run reads of
    /// a scene file, has its cells' state refused and noted. The run's own world keeps it.
    #[test]
    fn a_kept_text_from_another_run_past_a_scene_file_s_most_is_refused() {
        let bytes = (16 << 20) + 1;
        let (cells, text) = saved_cells(bytes);
        let mut sent = cell_world(2);
        let lines = (1..).zip(text.lines());
        let budget = Budget::another_run();
        let changes = sent
            .load_whole_within(lines, true, &budget)
            .expect("loaded");
        let notes: Vec<_> = changes.iter().collect();
        let [(why, 1)] = notes.as_slice() else {
            panic!("expected one refusal, got {notes:?}");
        };
        assert!(why.starts_with("resource `cells`"), "{why}");
        assert!(why.contains(&format!("{bytes} bytes")), "{why}");
        assert!(sent.resource::<CellState>().is_none(), "refused");
        assert!(budget.used() < 1 << 20, "the refused texts were released");
        let mut own = cell_world(2);
        own.load_whole((1..).zip(text.lines()), true)
            .expect("loaded");
        assert!(own.resource::<CellState>() == Some(&cells));
    }

    /// Once an asset goes by its ID, what a cell out keeps names it so, and a cell in that nothing
    /// changed still goes out unchanged.
    #[cfg(feature = "dev")]
    #[test]
    fn cells_name_an_asset_anew_with_the_world() {
        let (path, id): (Arc<str>, Arc<str>) = ("late.prefab".into(), "00000000000000f0".into());
        let mut world = cell_world(1);
        world.register::<Transform>().expect("described");
        world.register::<crate::PrefabRoot>().expect("described");
        let prefab = "(entities: {\"00000000000000c1\": (Transform: ())})";
        let assets = world.assets_mut();
        let late = assets.add_prefab(path.clone(), path.clone(), Some(prefab.into()));
        world.spawn(Cells {
            folder: "cells".to_owned(),
            size: 10.0,
        });
        let text =
            |root| format!("(entities: {{\"{root}\": (PrefabRoot: (\"{path}\"), Transform: ())}})");
        let [out, inside] = [5, 0].map(|x| Cell(IVec3::new(x, 0, 0)));
        let roots = world.load_scene(&text("00000000000000b1")).expect("loaded");
        world.keep_cell(out, &roots, false).expect("kept");
        let file = text("00000000000000a1");
        let entering = Entering {
            file: Some((1, world.parse_scene(&file).expect("parsed"))),
            kept: Vec::new(),
            came_as: came_as(&world, &file),
        };
        world.enter_cell(inside, entering).expect("entered");

        let before = Arc::clone(world.shared_assets());
        let named = [(crate::reflect::Value::Prefab(late), id.clone())];
        world.assets_mut().name_anew(named);
        world.rename_in_cells(&before, &[path]);
        let mut roots = Vec::new();
        world.streamed_roots(10.0, &mut roots);
        let roots: Vec<Entity> = roots.into_iter().map(|(.., root)| root).collect();
        assert_eq!(world.keep_cell(inside, &roots, true).expect("out"), 1);
        let kept = &world.resource::<CellState>().expect("held").kept;
        assert_eq!(kept.keys().collect::<Vec<_>>(), [&out]);
        assert!(kept[&out].texts[0].text.contains(&*id));
    }

    /// Loading `CellState` from another run pre-charges `GROWTH` while parsing JSON and releases
    /// the transient slack down to the retained bytes once `load_sent` completes.
    #[test]
    fn cell_state_releases_transient_growth_slack_after_loading() {
        let (cells, text) = saved_cells(256 << 10);
        let mut sent = cell_world(2);
        let budget = Budget::new(10 << 20);
        let changes = sent
            .load_whole_within((1..).zip(text.lines()), true, &budget)
            .expect("loaded within 10 MiB");
        assert!(changes.is_empty(), "{changes:?}");
        assert!(sent.resource::<CellState>() == Some(&cells));
        assert!(
            (256 << 10..1 << 20).contains(&budget.used()),
            "retained charge {} bytes",
            budget.used()
        );
    }

    /// Non-finite streaming source coordinates sit infinitely far from every cell and are skipped
    /// by `plan_cells` and `seen_by`, even when `radius == f32::INFINITY`.
    #[test]
    fn nan_coordinates_are_infinitely_far_from_every_cell() {
        let origin = Cell(IVec3::ZERO);
        let far = Cell(IVec3::new(10, -5, 3));
        for point in [
            [f64::NAN, 0.0, 0.0],
            [0.0, f64::NAN, 0.0],
            [0.0, 0.0, f64::NAN],
            [f64::NAN, f64::NAN, f64::NAN],
            [f64::INFINITY, 0.0, 0.0],
            [0.0, f64::NEG_INFINITY, 0.0],
        ] {
            assert_eq!(origin.distance_squared(point, 256.0), f64::INFINITY);
            assert_eq!(far.distance_squared(point, 256.0), f64::INFINITY);
            assert_eq!(
                nearest_source(&[(point, f64::INFINITY)], origin, 0.0, 256.0),
                None,
                "non-finite source must never match even with infinite radius"
            );
        }

        let mut world = World::seeded(1);
        world.spawn(Cells {
            folder: "cells".into(),
            size: 256.0,
        });
        world.spawn((
            Transform::from_translation(DVec3::new(f64::NAN, 0.0, 0.0)),
            StreamingSource { radius: 512.0 },
        ));
        world.spawn((
            Transform::from_translation(DVec3::new(f64::NAN, 0.0, 0.0)),
            StreamingSource {
                radius: f32::INFINITY,
            },
            Owner { player: 0 },
        ));
        let listed = CellIndex::new(vec![origin, far], true);
        let made = Some((Cell(IVec3::splat(-2)), Cell(IVec3::splat(2))));
        let extra = Some(([f64::NAN, 0.0, 0.0], f64::INFINITY));
        let mut plan = Plan::default();
        world.plan_cells(256.0, &listed, made, extra, &mut plan);
        assert!(plan.entering.is_empty(), "NaN source must enter no cells");
        assert!(plan.ahead.is_empty(), "NaN source must prepare no cells");
        assert!(
            plan.made.is_empty(),
            "NaN source must never probe `looked` around Cell(0, 0, 0)"
        );

        world.insert_resource(CellState {
            cells_in: [origin, far].into(),
            ..CellState::default()
        });
        let seen = world.seen_by(0, &BTreeSet::new());
        assert!(
            seen.cells.cells_in.is_empty(),
            "NaN source with infinite radius must see no cells in `seen_by`"
        );
    }

    struct BrutePlan {
        leaving: Vec<Cell>,
        entering: Vec<Cell>,
        forgotten: Vec<Cell>,
        ahead: Vec<(f64, Cell)>,
        full: bool,
    }

    /// Reference brute-force `plan_cells` scanning every listed cell linearly for parity checks.
    fn brute_force_plan(
        world: &World,
        size: f32,
        listed: &[Cell],
        made: Option<(Cell, Cell)>,
        extra: Option<([f64; 3], f64)>,
    ) -> BrutePlan {
        let mut sources = Vec::new();
        for (entity, source) in world.query::<(Entity, &StreamingSource)>() {
            let at = world
                .global_transform(entity)
                .expect("alive")
                .matrix
                .translation;
            if at.is_finite() {
                sources.push((at.to_array(), f64::from(source.radius)));
            }
        }
        if let Some((at, radius)) = extra
            && at.iter().all(|axis| axis.is_finite())
        {
            sources.push((at, radius));
        }
        let mut roots = Vec::new();
        world.streamed_roots(size, &mut roots);
        let size = f64::from(size);
        let mut made_near = Vec::new();
        if let Some((from, to)) = made {
            for &(at, radius) in &sources {
                let reach = radius + 1.5 * size;
                if reach < 0.0 || reach.is_nan() {
                    continue;
                }
                let (low, high) = looked(at, reach, size, (from.0, to.0));
                for x in low.x..=high.x {
                    for y in low.y..=high.y {
                        for z in low.z..=high.z {
                            made_near.push(Cell(IVec3::new(x, y, z)));
                        }
                    }
                }
            }
        }
        let empty = CellState::default();
        let state = world.resource::<CellState>().unwrap_or(&empty);
        let nearest = |cell: Cell, reach: f64| nearest_source(&sources, cell, reach, size);
        let leaving: Vec<Cell> = state
            .cells_in
            .iter()
            .copied()
            .filter(|&cell| nearest(cell, size / 2.0).is_none())
            .collect();
        let forgotten: Vec<Cell> = state
            .refused
            .iter()
            .copied()
            .filter(|&cell| nearest(cell, size / 2.0).is_none())
            .collect();
        let out = |cell: &Cell| {
            !state.cells_in.contains(cell)
                && !state.coming.contains(cell)
                && !state.refused.contains(cell)
        };
        let past = |cell: Cell| {
            sources
                .iter()
                .filter_map(|&(at, radius)| {
                    let reach = radius + 1.5 * size;
                    let distance = cell.distance_squared(at, size);
                    (distance.is_finite() && reach >= 0.0 && distance <= reach * reach)
                        .then(|| distance.sqrt() - radius)
                })
                .min_by(f64::total_cmp)
        };
        let mut near = Vec::new();
        let mut ahead = Vec::new();
        for cell in listed
            .iter()
            .copied()
            .chain(made_near)
            .chain(state.kept.keys().copied())
            .chain(roots.iter().map(|&(cell, ..)| cell))
        {
            if !out(&cell) {
                continue;
            }
            if let Some(distance) = nearest(cell, 0.0) {
                near.push((distance, cell));
            }
            if let Some(p) = past(cell) {
                ahead.push((p, cell));
            }
        }
        let by_distance =
            |a: &(f64, Cell), b: &(f64, Cell)| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1));
        near.sort_unstable_by(by_distance);
        near.dedup_by_key(|&mut (_, cell)| cell);
        ahead.sort_unstable_by(by_distance);
        ahead.dedup_by_key(|&mut (_, cell)| cell);
        ahead.truncate(MOST_CELLS);
        let room = MOST_CELLS.saturating_sub(state.cells_in.len() - leaving.len());
        let full = near.len() > room;
        if full {
            near.truncate(room);
        }
        let mut entering: Vec<Cell> = near.iter().map(|&(_, cell)| cell).collect();
        entering.sort_unstable();
        BrutePlan {
            leaving,
            entering,
            forgotten,
            ahead,
            full,
        }
    }

    fn assert_plan_matches_brute_force(
        world: &World,
        size: f32,
        cells: &[Cell],
        made: Option<(Cell, Cell)>,
        extra: Option<([f64; 3], f64)>,
        label: &str,
    ) {
        let index = CellIndex::new(cells.to_vec(), true);
        let mut plan = Plan::default();
        world.plan_cells(size, &index, made, extra, &mut plan);
        let expected = brute_force_plan(world, size, index.cells(), made, extra);
        assert_eq!(plan.leaving, expected.leaving, "{label}: leaving");
        assert_eq!(plan.entering, expected.entering, "{label}: entering");
        assert_eq!(plan.forgotten, expected.forgotten, "{label}: forgotten");
        assert_eq!(plan.ahead, expected.ahead, "{label}: ahead");
        assert_eq!(plan.full, expected.full, "{label}: full");
        let mut expected_nearby: Vec<Cell> = expected.ahead.iter().map(|&(_, c)| c).collect();
        expected_nearby.sort_unstable();
        assert_eq!(plan.nearby, expected_nearby, "{label}: nearby");
    }

    /// `CellIndex` `plan_cells` matches brute-force planning bit-for-bit across dense 2D/3D grids,
    /// sparse negative coordinates, multi-source overlaps, and `f32::INFINITY` radii.
    #[test]
    fn cell_index_plan_cells_matches_brute_force() {
        // Dense 2D grid (25x25 = 625 cells > LINEAR_CELLS).
        let dense_2d: Vec<Cell> = (-12..=12)
            .flat_map(|x| (-12..=12).map(move |y| Cell(IVec3::new(x, y, 0))))
            .collect();
        let mut world = World::seeded(1);
        world.spawn((
            Transform::from_translation(DVec3::new(10.0, -30.0, 0.0)),
            StreamingSource { radius: 22.0 },
        ));
        world.insert_resource(CellState {
            cells_in: [Cell(IVec3::new(0, -3, 0)), Cell(IVec3::new(11, 11, 0))].into(),
            refused: [Cell(IVec3::new(1, -3, 0)), Cell(IVec3::new(-10, 10, 0))].into(),
            ..CellState::default()
        });
        assert_plan_matches_brute_force(&world, 10.0, &dense_2d, None, None, "dense 2D");

        // Dense 3D grid (10x10x10 = 1000 cells) with overlapping sources and `made` overlap.
        let dense_3d: Vec<Cell> = (-5..5)
            .flat_map(|x| {
                (-5..5).flat_map(move |y| (-5..5).map(move |z| Cell(IVec3::new(x, y, z))))
            })
            .collect();
        let mut world_3d = World::seeded(2);
        world_3d.spawn((
            Transform::from_translation(DVec3::new(-15.0, 12.0, 5.0)),
            StreamingSource { radius: 18.0 },
        ));
        world_3d.spawn((
            Transform::from_translation(DVec3::new(5.0, 14.0, 8.0)),
            StreamingSource { radius: 15.0 },
        ));
        world_3d.spawn((
            Transform::from_translation(DVec3::new(500.0, 500.0, 500.0)),
            StreamingSource { radius: 10.0 },
        ));
        assert_plan_matches_brute_force(
            &world_3d,
            10.0,
            &dense_3d,
            Some((Cell(IVec3::splat(-2)), Cell(IVec3::splat(6)))),
            Some(([0.0, 0.0, 0.0], 12.0)),
            "dense 3D multi-source overlap",
        );

        // Sparse negative and far coordinates (200 cells across wide range).
        let mut sparse = Vec::new();
        for i in -100..100 {
            sparse.push(Cell(IVec3::new(i * 17 - 5, i * -23 + 3, (i % 7) * 19)));
        }
        let mut world_sparse = World::seeded(3);
        world_sparse.spawn((
            Transform::from_translation(DVec3::new(-17.0 * 10.0 * 16.0, 23.0 * 10.0 * 16.0, 0.0)),
            StreamingSource { radius: 500.0 },
        ));
        world_sparse.spawn((
            Transform::from_translation(DVec3::new(-50.0, 30.0, 0.0)),
            StreamingSource { radius: 200.0 },
        ));
        assert_plan_matches_brute_force(
            &world_sparse,
            16.0,
            &sparse,
            None,
            None,
            "sparse negative coords",
        );

        // Infinite radius source falls back to scanning every listed cell.
        let mut world_inf = World::seeded(4);
        world_inf.spawn((
            Transform::from_translation(DVec3::new(0.0, 0.0, 0.0)),
            StreamingSource {
                radius: f32::INFINITY,
            },
        ));
        assert_plan_matches_brute_force(
            &world_inf,
            10.0,
            &sparse,
            None,
            None,
            "f32::INFINITY radius",
        );

        // IEEE-754 cancellation at large coordinates (`at[axis] - reach` loses cell precision).
        let cancel_cells: Vec<Cell> = (-20..80).map(|x| Cell(IVec3::new(x, 0, 0))).collect();
        let mut world_cancel = World::seeded(5);
        world_cancel.spawn((
            Transform::from_translation(DVec3::new(1e17, 0.0, 0.0)),
            StreamingSource { radius: 1e17_f32 },
        ));
        assert_plan_matches_brute_force(
            &world_cancel,
            1.0,
            &cancel_cells,
            None,
            None,
            "IEEE-754 cancellation at 1e17",
        );

        let mut world_exact_cancel = World::seeded(6);
        world_exact_cancel.spawn((
            Transform::from_translation(DVec3::new(f64::from(1e17_f32), 0.0, 0.0)),
            StreamingSource { radius: 1e17_f32 },
        ));
        assert_plan_matches_brute_force(
            &world_exact_cancel,
            1.0,
            &cancel_cells,
            None,
            None,
            "IEEE-754 exact cancellation at f64::from(1e17_f32)",
        );

        // Verify `with_cell`, `exact_folder`, `contains`, and `visit_within`.
        let base = CellIndex::new(vec![Cell(IVec3::new(2, 0, 0)), Cell(IVec3::ZERO)], false);
        assert!(!base.exact_folder());
        assert!(base.contains(Cell(IVec3::ZERO)));
        assert!(!base.contains(Cell(IVec3::X)));
        let added = base.with_cell(Cell(IVec3::X));
        assert_eq!(
            added.cells(),
            &[Cell(IVec3::ZERO), Cell(IVec3::X), Cell(IVec3::new(2, 0, 0))]
        );
        let mut visited = Vec::new();
        added.visit_within(&[(DVec3::ZERO, 15.0)], 10.0, |c| visited.push(c));
        assert_eq!(visited.len(), 3);
    }
}
