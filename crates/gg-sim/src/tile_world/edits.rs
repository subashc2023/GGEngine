//! A tile world's changed tiles: by chunk, against what its generator makes there.

use std::collections::BTreeMap;
use std::ops::RangeInclusive;
use std::sync::Arc;

use gg_core::{Error, Result};

use super::{AREA, ChunkKey, SIDE};
use crate::Entity;
use crate::codes;
use crate::reflect::{Digest, ListTarget, Reflect, ReflectList, Type, Types, Value, downcast_ref};
use crate::tile_gen::mix;

/// A chunk's changed tiles, as scenes and snapshot files write them.
///
/// A tile's place in its chunk is its row in the chunk times 32, plus its column in the chunk.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct ChunkEdits {
    /// The chunk's column of chunks: it holds the columns from 32 times it.
    pub x: i32,
    /// The chunk's row of chunks, down: it holds the rows from 32 times it.
    pub y: i32,
    /// Runs of changed tiles, two numbers each: the first tile's place, then the run's length. The
    /// runs are in order, apart, and within the chunk's 1,024 places.
    pub runs: Vec<u16>,
    /// The changed tiles' characters, the runs' in order.
    pub tiles: String,
}

/// A [`TileWorld`](crate::TileWorld)'s tiles that differ from its generator's, by chunk.
///
/// - **Canonical.** A chunk is here only while one of its tiles differs. A tile set back to what the
///   generator makes there leaves. So two worlds with the same tiles hold the same edits.
/// - **Text.** It reads and writes as a list of [`ChunkEdits`], in order of their rows of chunks,
///   then their columns.
/// - **Hash.** Each chunk keeps a digest of its key and tiles, and the edits keep the digests'
///   wrapping sum. The world's hash reads the count and the sum, so a change costs its own chunk,
///   however many chunks are changed.
/// - **Copies.** The chunks are shared until changed, so a copy, as a snapshot takes, costs no more
///   than its pointer. A change after a copy copies the chunks' list once, and the chunk changed.
#[derive(Clone)]
pub struct TileEdits {
    chunks: Arc<BTreeMap<Ordered, Arc<Delta>>>,
    /// The wrapping sum of the chunks' digests.
    sum: u64,
    /// How many tiles the chunks hold, for the world's measure.
    tiles: usize,
}

/// No edits, shared, so a default allocates nothing.
static NONE: std::sync::LazyLock<Arc<BTreeMap<Ordered, Arc<Delta>>>> =
    std::sync::LazyLock::new(Arc::default);

impl Default for TileEdits {
    fn default() -> Self {
        Self {
            chunks: Arc::clone(&NONE),
            sum: 0,
            tiles: 0,
        }
    }
}

/// Bytes a changed chunk measures beside its tiles: its place among the chunks and its digest.
pub(crate) const CHUNK_BYTES: u64 = 64;

/// Bytes a changed tile measures: its place and character.
pub(crate) const TILE_BYTES: u64 = 8;

/// A chunk's key, ordered by row of chunks, then column.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Ordered {
    y: i32,
    x: i32,
}

impl Ordered {
    fn of([x, y]: ChunkKey) -> Self {
        Self { y, x }
    }

    fn key(self) -> ChunkKey {
        [self.x, self.y]
    }
}

/// A chunk's changed tiles: each place and character, in order of place.
#[derive(Clone, Debug, PartialEq)]
struct Delta {
    tiles: Vec<(u16, char)>,
    /// Of the key and `tiles` ([`digest`]).
    digest: u64,
}

/// The digest of chunk `key`'s changed `tiles`.
fn digest(key: ChunkKey, tiles: &[(u16, char)]) -> u64 {
    let [x, y] = key.map(|it| u64::from(it as u32));
    let start = mix(0x1319_8a2e_0370_7344 ^ mix(x << 32 | y));
    tiles.iter().fold(start, |state, &(place, symbol)| {
        mix(state ^ (u64::from(place) << 32 | u64::from(u32::from(symbol))))
    })
}

/// Calls `visit(place)` for every tile whose edit differs between two sorted chunk slices.
fn diff_tiles(now: &[(u16, char)], was: &[(u16, char)], mut visit: impl FnMut(u16)) {
    let (mut i, mut j) = (0, 0);
    while i < now.len() && j < was.len() {
        let (ap, ac) = now[i];
        let (bp, bc) = was[j];
        match ap.cmp(&bp) {
            std::cmp::Ordering::Less => {
                visit(ap);
                i += 1;
            }
            std::cmp::Ordering::Greater => {
                visit(bp);
                j += 1;
            }
            std::cmp::Ordering::Equal => {
                if ac != bc {
                    visit(ap);
                }
                i += 1;
                j += 1;
            }
        }
    }
    for &(place, _) in &now[i..] {
        visit(place);
    }
    for &(place, _) in &was[j..] {
        visit(place);
    }
}

/// Stable-sorts `tiles` by place and collapses duplicate places, keeping the last symbol for each.
fn compact_tiles(tiles: &mut Vec<(u16, char)>) {
    tiles.sort_by_key(|&(place, _)| place);
    let mut write = 0;
    for read in 0..tiles.len() {
        let item = tiles[read];
        if write > 0 && tiles[write - 1].0 == item.0 {
            tiles[write - 1].1 = item.1;
        } else {
            tiles[write] = item;
            write += 1;
        }
    }
    tiles.truncate(write);
}

/// Builds a [`TileEdits`] in bulk, digesting each chunk once at [`finish`](Self::finish).
#[derive(Default)]
pub(crate) struct TileEditsBatch {
    chunks: BTreeMap<Ordered, Arc<Delta>>,
}

impl TileEditsBatch {
    /// Appends every tile in `cols` × `rows` of chunk `key` with `symbol`, without digesting yet.
    pub(crate) fn push_chunk_rect(
        &mut self,
        key: ChunkKey,
        cols: RangeInclusive<u16>,
        rows: RangeInclusive<u16>,
        symbol: char,
    ) {
        if cols.is_empty() || rows.is_empty() {
            return;
        }
        debug_assert!(*cols.end() < SIDE as u16 && *rows.end() < SIDE as u16);
        let delta = self.chunks.entry(Ordered::of(key)).or_insert_with(|| {
            Arc::new(Delta {
                tiles: Vec::new(),
                digest: 0,
            })
        });
        let delta = Arc::make_mut(delta);
        let side = SIDE as u16;
        for ly in rows {
            let row_base = ly * side;
            for lx in cols.clone() {
                delta.tiles.push((row_base + lx, symbol));
            }
        }
        if delta.tiles.len() > 2 * AREA {
            compact_tiles(&mut delta.tiles);
        }
    }

    /// Finalizes every chunk in canonical order, computing each chunk's digest once.
    pub(crate) fn finish(mut self) -> TileEdits {
        if self.chunks.is_empty() {
            return TileEdits::default();
        }
        let mut sum = 0u64;
        let mut tiles = 0usize;
        for (&ordered, delta) in &mut self.chunks {
            let delta = Arc::make_mut(delta);
            if !delta.tiles.windows(2).all(|w| w[0].0 < w[1].0) {
                compact_tiles(&mut delta.tiles);
            }
            delta.digest = digest(ordered.key(), &delta.tiles);
            sum = sum.wrapping_add(delta.digest);
            tiles += delta.tiles.len();
        }
        TileEdits {
            chunks: Arc::new(self.chunks),
            sum,
            tiles,
        }
    }
}

impl TileEdits {
    /// How many chunks have changed tiles.
    pub fn len(&self) -> usize {
        self.chunks.len()
    }

    /// Whether no tile is changed.
    pub fn is_empty(&self) -> bool {
        self.chunks.is_empty()
    }

    /// The character set at place `place` of chunk `key`, if it's changed.
    pub fn get(&self, key: ChunkKey, place: u16) -> Option<char> {
        let delta = self.chunks.get(&Ordered::of(key))?;
        let at = delta.tiles.binary_search_by_key(&place, |&(at, _)| at);
        at.ok().map(|at| delta.tiles[at].1)
    }

    /// Chunk `key`'s changed tiles, each its place and character, in order of place. Empty for an
    /// unchanged chunk.
    pub fn chunk(&self, key: ChunkKey) -> &[(u16, char)] {
        (self.chunks.get(&Ordered::of(key))).map_or(&[], |delta| &delta.tiles)
    }

    /// The digest of chunk `key`'s changed tiles, 0 for an unchanged chunk. It changes as they do.
    #[doc(hidden)]
    pub fn digest_of(&self, key: ChunkKey) -> u64 {
        self.chunks
            .get(&Ordered::of(key))
            .map_or(0, |delta| delta.digest)
    }

    /// A digest of every changed tile: of the chunks' count and their digests' sum. It changes as
    /// any tile does.
    pub(crate) fn whole_digest(&self) -> u64 {
        mix(self.sum ^ mix(self.chunks.len() as u64 ^ 0x7e57))
    }

    /// Each changed chunk's key and changed tiles, in order of rows of chunks, then columns.
    pub fn iter(&self) -> impl Iterator<Item = (ChunkKey, &[(u16, char)])> + '_ {
        (self.chunks.iter()).map(|(key, delta)| (key.key(), &delta.tiles[..]))
    }

    /// Each changed chunk's key and changed tiles in rows of chunks up to `y`, `y`'s included, in
    /// order of rows of chunks, then columns.
    pub(crate) fn rows_to(&self, y: i32) -> impl Iterator<Item = (ChunkKey, &[(u16, char)])> + '_ {
        let last = Ordered { y, x: i32::MAX };
        (self.chunks.range(..=last)).map(|(key, delta)| (key.key(), &delta.tiles[..]))
    }

    /// Pushes onto `out` the keys of the chunks whose changed tiles differ from `before`'s, in
    /// order. It costs the chunks either holds, less where they share their list.
    pub(crate) fn changed_from(&self, before: &Self, out: &mut Vec<ChunkKey>) {
        if Arc::ptr_eq(&self.chunks, &before.chunks) {
            return;
        }
        let mut now = self.chunks.iter().peekable();
        let mut was = before.chunks.iter().peekable();
        loop {
            match (now.peek(), was.peek()) {
                (None, None) => break,
                (Some((key, _)), None) => {
                    out.push(key.key());
                    now.next();
                }
                (None, Some((key, _))) => {
                    out.push(key.key());
                    was.next();
                }
                (Some((a, x)), Some((b, y))) => match a.cmp(b) {
                    std::cmp::Ordering::Less => {
                        out.push(a.key());
                        now.next();
                    }
                    std::cmp::Ordering::Greater => {
                        out.push(b.key());
                        was.next();
                    }
                    std::cmp::Ordering::Equal => {
                        if !Arc::ptr_eq(x, y) && x.tiles != y.tiles {
                            out.push(a.key());
                        }
                        now.next();
                        was.next();
                    }
                },
            }
        }
    }

    /// Calls `visit(key, place)` for every tile whose edit differs between `self` and `before`, in
    /// chunk order and place order, without allocating.
    pub(crate) fn for_each_changed_place(
        &self,
        before: &Self,
        mut visit: impl FnMut(ChunkKey, u16),
    ) {
        if Arc::ptr_eq(&self.chunks, &before.chunks) {
            return;
        }
        let mut now = self.chunks.iter().peekable();
        let mut was = before.chunks.iter().peekable();
        loop {
            match (now.peek(), was.peek()) {
                (None, None) => break,
                (Some(&(key, delta)), None) => {
                    let key = key.key();
                    for &(place, _) in &delta.tiles {
                        visit(key, place);
                    }
                    now.next();
                }
                (None, Some(&(key, delta))) => {
                    let key = key.key();
                    for &(place, _) in &delta.tiles {
                        visit(key, place);
                    }
                    was.next();
                }
                (Some(&(a, x)), Some(&(b, y))) => match a.cmp(b) {
                    std::cmp::Ordering::Less => {
                        let key = a.key();
                        for &(place, _) in &x.tiles {
                            visit(key, place);
                        }
                        now.next();
                    }
                    std::cmp::Ordering::Greater => {
                        let key = b.key();
                        for &(place, _) in &y.tiles {
                            visit(key, place);
                        }
                        was.next();
                    }
                    std::cmp::Ordering::Equal => {
                        if !Arc::ptr_eq(x, y) {
                            let key = a.key();
                            diff_tiles(&x.tiles, &y.tiles, |place| visit(key, place));
                        }
                        now.next();
                        was.next();
                    }
                },
            }
        }
    }

    /// The most bytes [`set`](Self::set) of place `place` of chunk `key` adds to the world's
    /// measure: none where the place is changed already, as a set there replaces it or takes it
    /// away; [`TILE_BYTES`] where others of its chunk are; and [`CHUNK_BYTES`] more where none is.
    pub(crate) fn set_bytes(&self, key: ChunkKey, place: u16) -> u64 {
        let Some(delta) = self.chunks.get(&Ordered::of(key)) else {
            return TILE_BYTES + CHUNK_BYTES;
        };
        match delta.tiles.binary_search_by_key(&place, |&(at, _)| at) {
            Ok(_) => 0,
            Err(_) => TILE_BYTES,
        }
    }

    /// Sets place `place` of chunk `key` to `symbol`, or to the generator's with `None`, and
    /// returns whether the edits changed.
    pub(crate) fn set(&mut self, key: ChunkKey, place: u16, symbol: Option<char>) -> bool {
        let ordered = Ordered::of(key);
        let found = self.chunks.get(&ordered).map(|delta| {
            let at = delta.tiles.binary_search_by_key(&place, |&(at, _)| at);
            (at, at.ok().map(|at| delta.tiles[at].1))
        });
        let was = found.and_then(|(_, was)| was);
        if was == symbol {
            return false;
        }
        let chunks = Arc::make_mut(&mut self.chunks);
        let delta = chunks.entry(ordered).or_insert_with(|| {
            Arc::new(Delta {
                tiles: Vec::new(),
                digest: 0,
            })
        });
        let delta = Arc::make_mut(delta);
        self.sum = self.sum.wrapping_sub(delta.digest);
        let at = delta.tiles.binary_search_by_key(&place, |&(at, _)| at);
        match (at, symbol) {
            (Ok(at), Some(symbol)) => delta.tiles[at].1 = symbol,
            (Ok(at), None) => {
                delta.tiles.remove(at);
                self.tiles -= 1;
            }
            (Err(at), Some(symbol)) => {
                delta.tiles.insert(at, (place, symbol));
                self.tiles += 1;
            }
            (Err(_), None) => {}
        }
        if delta.tiles.is_empty() {
            chunks.remove(&ordered);
        } else {
            delta.digest = digest(key, &delta.tiles);
            self.sum = self.sum.wrapping_add(delta.digest);
        }
        true
    }

    /// Starts a bulk builder for [`TileEdits`].
    pub(crate) fn batch() -> TileEditsBatch {
        TileEditsBatch::default()
    }

    /// Replaces chunk `key`'s changed tiles with `tiles` (which must be strictly ascending by
    /// place), and returns whether the edits changed.
    pub(crate) fn replace_chunk(&mut self, key: ChunkKey, tiles: &[(u16, char)]) -> bool {
        debug_assert!(tiles.windows(2).all(|w| w[0].0 < w[1].0));
        debug_assert!(
            tiles
                .last()
                .is_none_or(|&(place, _)| usize::from(place) < AREA)
        );
        let ordered = Ordered::of(key);
        if tiles.is_empty() {
            if !self.chunks.contains_key(&ordered) {
                return false;
            }
            let chunks = Arc::make_mut(&mut self.chunks);
            if let Some(old) = chunks.remove(&ordered) {
                self.sum = self.sum.wrapping_sub(old.digest);
                self.tiles -= old.tiles.len();
                return true;
            }
            return false;
        }
        if let Some(existing) = self.chunks.get(&ordered)
            && existing.tiles.as_slice() == tiles
        {
            return false;
        }
        let new_digest = digest(key, tiles);
        let chunks = Arc::make_mut(&mut self.chunks);
        match chunks.get_mut(&ordered) {
            Some(slot) => {
                self.sum = self.sum.wrapping_sub(slot.digest);
                self.tiles = self.tiles - slot.tiles.len() + tiles.len();
                if let Some(delta) = Arc::get_mut(slot) {
                    delta.tiles.clear();
                    delta.tiles.extend_from_slice(tiles);
                    delta.digest = new_digest;
                } else {
                    *slot = Arc::new(Delta {
                        tiles: tiles.to_vec(),
                        digest: new_digest,
                    });
                }
            }
            None => {
                self.tiles += tiles.len();
                chunks.insert(
                    ordered,
                    Arc::new(Delta {
                        tiles: tiles.to_vec(),
                        digest: new_digest,
                    }),
                );
            }
        }
        self.sum = self.sum.wrapping_add(new_digest);
        true
    }

    /// The bytes its chunks hold on the heap, for [`World::memory`](crate::World::memory).
    pub(crate) fn heap_bytes(&self) -> usize {
        // A B-tree's node holds up to 11 entries; count each entry's share of one.
        let entry = size_of::<(Ordered, Arc<Delta>)>() + size_of::<Delta>() + 16;
        let tiles = self.chunks.values().map(|delta| delta.tiles.capacity() * 8);
        self.chunks.len() * entry + tiles.sum::<usize>()
    }

    /// Its chunks as text writes them: runs of places and their characters.
    fn written(&self) -> Vec<ChunkEdits> {
        let chunk = |(key, delta): (&Ordered, &Arc<Delta>)| {
            let mut runs: Vec<u16> = Vec::new();
            let mut tiles = String::with_capacity(delta.tiles.len());
            for &(place, symbol) in &delta.tiles {
                match runs.len() {
                    n if n >= 2 && runs[n - 2] + runs[n - 1] == place => runs[n - 1] += 1,
                    _ => runs.extend([place, 1]),
                }
                tiles.push(symbol);
            }
            ChunkEdits {
                x: key.x,
                y: key.y,
                runs,
                tiles,
            }
        };
        self.chunks.iter().map(chunk).collect()
    }

    /// The edits `written` holds.
    ///
    /// Fails with `tile_world.edits` for a chunk given twice, runs out of order, overlapping or
    /// past the chunk, or a count of characters other than the runs'.
    pub(super) fn read(written: &[ChunkEdits]) -> Result<Self> {
        let mut chunks = BTreeMap::new();
        let (mut sum, mut count) = (0u64, 0);
        for chunk in written {
            Self::insert_chunk(&mut chunks, &mut sum, &mut count, chunk)?;
        }
        Ok(Self {
            chunks: if chunks.is_empty() {
                Arc::clone(&NONE)
            } else {
                Arc::new(chunks)
            },
            sum,
            tiles: count,
        })
    }

    fn insert_chunk(
        chunks: &mut BTreeMap<Ordered, Arc<Delta>>,
        sum: &mut u64,
        count: &mut usize,
        chunk: &ChunkEdits,
    ) -> Result<()> {
        let refused = |why: &str| {
            let message = format!("chunk {}, {}'s edits {why}", chunk.x, chunk.y);
            Error::new(codes::TILE_WORLD_EDITS, message)
        };
        if !chunk.runs.len().is_multiple_of(2) {
            return Err(refused("have a run without its length"));
        }
        let mut tiles = Vec::with_capacity(chunk.tiles.len());
        let mut symbols = chunk.tiles.chars();
        let mut next = 0usize;
        for &run in chunk.runs.as_chunks::<2>().0 {
            let [start, len] = run.map(usize::from);
            if start < next || start + len > AREA {
                return Err(refused("have runs out of order or past the chunk"));
            }
            for place in start..start + len {
                let Some(symbol) = symbols.next() else {
                    return Err(refused("have fewer characters than their runs"));
                };
                tiles.push((place as u16, symbol));
            }
            next = start + len;
        }
        if symbols.next().is_some() {
            return Err(refused("have more characters than their runs"));
        }
        if tiles.is_empty() {
            return Ok(());
        }
        let key = [chunk.x, chunk.y];
        let digest = digest(key, &tiles);
        *count += tiles.len();
        let delta = Arc::new(Delta { tiles, digest });
        if chunks.insert(Ordered::of(key), delta).is_some() {
            return Err(refused("are given twice"));
        }
        *sum = sum.wrapping_add(digest);
        Ok(())
    }
}

impl PartialEq for TileEdits {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.chunks, &other.chunks)
            || (self.sum == other.sum && self.chunks == other.chunks)
    }
}

impl std::fmt::Debug for TileEdits {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "TileEdits({} chunks)", self.chunks.len())
    }
}

/// Reflected as a list of [`ChunkEdits`], set whole.
impl Reflect for TileEdits {
    fn describe(types: &mut Types) -> Result<Type> {
        <Vec<ChunkEdits>>::describe(types)
    }

    fn to_value(&self) -> Value {
        self.written().to_value()
    }

    fn from_value(value: &Value) -> Result<Self> {
        Self::read(&<Vec<ChunkEdits>>::from_value(value)?)
    }

    fn with_value(&self, value: &Value) -> Result<Self> {
        Self::from_value(value)
    }

    fn set_value(&mut self, value: &Value) -> Result<()> {
        *self = Self::from_value(value)?;
        Ok(())
    }

    fn part(&self, _: u32) -> Option<&dyn Reflect> {
        None
    }

    fn part_mut(&mut self, _: u32) -> Option<&mut dyn Reflect> {
        None
    }

    /// The count of changed chunks, then the sum of their digests: a change costs its chunk alone.
    /// The world's measure counts each chunk and tile too.
    fn digest(&self, to: &mut Digest<'_>) {
        to.word(self.chunks.len() as u64);
        to.word(self.sum);
        let chunks = self.chunks.len() as u64 * CHUNK_BYTES;
        to.count(chunks.saturating_add(self.tiles as u64 * TILE_BYTES));
    }

    fn entities_mut(&mut self, _: &mut dyn FnMut(&mut Entity)) {}

    fn placeholder() -> Result<Self> {
        Ok(Self::default())
    }

    fn clone_reflected(&self) -> Result<Self> {
        Ok(self.clone())
    }

    fn copy_from_reflected(&mut self, source: &dyn Reflect) -> Result<()> {
        self.clone_from(downcast_ref::<Self>(source)?);
        Ok(())
    }

    fn as_list_mut(&mut self) -> Option<ListTarget<'_>> {
        Some(ListTarget::Boxed(Box::new(TileEditsList {
            target: self,
            chunks: BTreeMap::new(),
            sum: 0,
            tiles: 0,
            scratch: ChunkEdits::default(),
        })))
    }
}

struct TileEditsList<'a> {
    target: &'a mut TileEdits,
    chunks: BTreeMap<Ordered, Arc<Delta>>,
    sum: u64,
    tiles: usize,
    scratch: ChunkEdits,
}

impl ReflectList for TileEditsList<'_> {
    fn begin(&mut self, _hint: usize) {
        self.chunks.clear();
        self.sum = 0;
        self.tiles = 0;
        *self.target = TileEdits::default();
    }

    fn element_bytes(&self) -> usize {
        size_of::<(Ordered, Arc<Delta>)>() + size_of::<Delta>() + 16
    }

    fn push(&mut self) -> Result<&mut dyn Reflect> {
        self.scratch.x = 0;
        self.scratch.y = 0;
        self.scratch.runs.clear();
        self.scratch.tiles.clear();
        Ok(&mut self.scratch)
    }

    fn end_element(&mut self) -> Result<()> {
        TileEdits::insert_chunk(
            &mut self.chunks,
            &mut self.sum,
            &mut self.tiles,
            &self.scratch,
        )
    }

    fn pop(&mut self) {
        self.scratch.runs.clear();
        self.scratch.tiles.clear();
    }

    fn finish(&mut self) -> Result<()> {
        *self.target = TileEdits {
            chunks: if self.chunks.is_empty() {
                Arc::clone(&NONE)
            } else {
                Arc::new(std::mem::take(&mut self.chunks))
            },
            sum: self.sum,
            tiles: self.tiles,
        };
        Ok(())
    }
}
