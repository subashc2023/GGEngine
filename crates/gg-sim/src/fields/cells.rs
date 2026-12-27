//! A [`TileFields`](super::TileFields)' values by chunk touched, and what its step keeps beside
//! them: which chunks are awake, and what it last saw of the tiles.

use std::collections::BTreeMap;
use std::sync::Arc;

use gg_core::{Error, Result};

use crate::Entity;
use crate::codes;
use crate::reflect::{Digest, ListTarget, Reflect, ReflectList, Type, Types, Value, downcast_ref};
use crate::tile_gen::mix;
use crate::tile_world::{AREA, ChunkKey, TileEdits};

/// How many fields a chunk holds: temperature, gas, liquid, then fire.
pub(crate) const FIELDS: usize = 4;

/// Bytes a chunk measures: its values, its place among the chunks and its digest.
pub(crate) const CHUNK_BYTES: u64 = (FIELDS * AREA * 4) as u64 + 64;

/// A chunk's values, as scenes and snapshot files write them.
///
/// Each field is runs over the chunk's 1,024 places, row by row: a count, then the value its places
/// hold. A field that is 0 everywhere in the chunk holds no runs.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct FieldChunk {
    /// The chunk's column of chunks: it holds the columns from 32 times it.
    pub x: i32,
    /// The chunk's row of chunks, down: it holds the rows from 32 times it.
    pub y: i32,
    /// Base temperature for this chunk's temperature field, in 256ths of a degree.
    pub base: Option<i32>,
    /// Its tiles' heat past `base`, in 256ths of a degree of open ground.
    pub temperature: Vec<i32>,
    /// Its tiles' gas, in 256ths.
    pub gas: Vec<i32>,
    /// Its tiles' liquid's depth, in 65,536ths of a level.
    pub liquid: Vec<i32>,
    /// The fuel fire has spent of each of its tiles, in 256ths: above 0 while the tile burns, and
    /// below 0 once it no longer does.
    pub fire: Vec<i32>,
    /// A tile and floor edit per nonzero fire value, in order, as the fire last saw them.
    /// Each is the symbol's code point plus one, or zero for no edit.
    pub fuel: Vec<u32>,
}

/// A chunk's values: each field's, place by place, a place being its row in the chunk times 32,
/// plus its column.
#[derive(Clone)]
pub(crate) struct Values {
    /// Base temperature for this chunk's temperature field, in 256ths of a degree, or `None` when
    /// untouched (tracking ambient).
    pub(crate) base: Option<i32>,
    pub(crate) fields: [[i32; AREA]; FIELDS],
    /// Of its key, base and values ([`digest`]): 0 while `base` is `None` and every value is 0.
    digest: u64,
    /// The symbols under spent fuel. Zero before the first observation or where no fuel is spent.
    fuel: u64,
}

impl Values {
    const ZERO: Self = Self {
        base: None,
        fields: [[0; AREA]; FIELDS],
        digest: 0,
        fuel: 0,
    };

    fn whole(&self) -> u64 {
        if self.fuel == 0 {
            self.digest
        } else {
            mix(self.digest ^ self.fuel)
        }
    }

    fn symbols<'a>(
        &'a self,
        key: ChunkKey,
        edits: &'a TileEdits,
        floors: &'a TileEdits,
    ) -> impl Iterator<Item = u32> + 'a {
        self.fields[3]
            .iter()
            .enumerate()
            .filter(|(_, fire)| **fire != 0)
            .flat_map(move |(place, _)| {
                [edits, floors]
                    .map(|layer| layer.get(key, place as u16).map_or(0, |c| u32::from(c) + 1))
            })
    }

    fn fuel_digest(&self, key: ChunkKey, edits: &TileEdits, floors: &TileEdits) -> u64 {
        self.symbols(key, edits, floors)
            .fold(0, |state, code| mix(state ^ u64::from(code)) | 1)
    }
}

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

/// Orders chunk keys as [`FieldCells`] keeps them: by row of chunks, then column.
pub(crate) fn order(key: &ChunkKey) -> (i32, i32) {
    (key[1], key[0])
}

/// The digest of chunk `key`'s `base` and `fields`: 0 while `base` is `None` and each field is 0,
/// otherwise odd.
fn digest(key: ChunkKey, base: Option<i32>, fields: &[[i32; AREA]; FIELDS]) -> u64 {
    if base.is_none() && fields.iter().flatten().all(|&value| value == 0) {
        return 0;
    }
    let [x, y] = key.map(|it| u64::from(it as u32));
    let mut state = mix(0x243f_6a88_85a3_08d3 ^ mix(x << 32 | y));
    if let Some(base) = base {
        state = mix(state ^ (u64::from(base as u32) | (1u64 << 32)));
    }
    for field in fields {
        let folded = field.iter().fold(state, |state, &value| {
            (state.rotate_left(5) ^ u64::from(value as u32)).wrapping_mul(0x517c_c1b7_2722_0a95)
        });
        state = mix(state ^ folded);
    }
    state | 1
}

/// What a step last saw of its tile world, which tells it what changed since.
#[derive(Clone, Default)]
pub(crate) struct Seen {
    /// The tiles changed from the generator's.
    pub(crate) edits: TileEdits,
    /// The floors laid on the tile world.
    pub(crate) floors: TileEdits,
    /// What reads the tiles as matter: the legend, the doors, the generator, the matter and rules.
    pub(crate) shape: u64,
    /// What rooms are flooded from: every tile and the decks.
    pub(crate) rooms: u64,
    /// The doors walkers or standing sprites opened, in order of rows, then columns.
    pub(crate) doors: Vec<[i64; 2]>,
}

/// A [`TileFields`](super::TileFields)' values, by chunk touched.
///
/// - **Touched.** A chunk is here while one of its values isn't 0, or while it's awake. A chunk
///   every value of which is 0 hashes, writes and measures as if it weren't. So two worlds of the
///   same values hold the same chunks, as text and the hash see them.
/// - **Text.** It reads and writes as a list of [`FieldChunk`]s, in order of their rows of chunks,
///   then their columns.
/// - **Hash.** Each chunk keeps a digest of its key, values and fuel symbols. The world's hash
///   reads the chunk count and the sum of the digests, so a step costs the chunks it changes.
/// - **Copies.** Chunks are shared until changed, so a snapshot copies pointers. A change after a
///   copy copies the list of chunks once, and each chunk changed.
/// - **Kept beside them.** A load wakes every chunk. Of the tiles the last step saw, only
///   those whose fire spent fuel matter. Replacing a tile gives its replacement fresh fuel.
#[derive(Clone, Default)]
pub struct FieldCells {
    chunks: Arc<BTreeMap<Ordered, Arc<Values>>>,
    /// The wrapping sum of the chunks' digests.
    sum: u64,
    /// The chunks holding a value other than 0.
    held: usize,
    /// The chunks the next step steps, held or not, in order of rows of chunks, then columns.
    pub(crate) awake: Vec<ChunkKey>,
    /// What the last step saw. `None` wakes every chunk, and the chunks beside them.
    pub(crate) seen: Option<Seen>,
}

impl FieldCells {
    /// How many chunks hold a value other than 0.
    pub fn len(&self) -> usize {
        self.held
    }

    /// Whether every value is 0.
    pub fn is_empty(&self) -> bool {
        self.held == 0
    }

    /// How many chunks the next step steps.
    pub fn awake(&self) -> usize {
        self.awake.len()
    }

    /// The value of field `field` at place `place` of chunk `key`: 0 where it's untouched.
    pub(crate) fn value(&self, field: usize, key: ChunkKey, place: u16) -> i32 {
        self.get(key)
            .map_or(0, |values| values.fields[field][usize::from(place)])
    }

    /// Chunk `key`'s base temperature, in 256ths of a degree, if temperature was written there.
    pub(crate) fn base(&self, key: ChunkKey) -> Option<i32> {
        self.get(key).and_then(|values| values.base)
    }

    /// Chunk `key`'s values, if it's held.
    pub(crate) fn get(&self, key: ChunkKey) -> Option<&Values> {
        self.chunks.get(&Ordered::of(key)).map(|values| &**values)
    }

    /// Whether chunk `key` is held.
    pub(crate) fn has(&self, key: ChunkKey) -> bool {
        self.chunks.contains_key(&Ordered::of(key))
    }

    /// Whether chunk `key` holds a value other than 0, as the world's measure counts it.
    pub(crate) fn is_held(&self, key: ChunkKey) -> bool {
        self.get(key).is_some_and(|values| values.digest != 0)
    }

    /// Each chunk held, in order of rows of chunks, then columns.
    pub(crate) fn keys(&self) -> impl Iterator<Item = ChunkKey> + '_ {
        self.chunks.keys().map(|key| key.key())
    }

    /// Changes chunk `key`'s base and fields by `change`, holding it if it isn't, and keeps its
    /// digest. Returns what `change` returned.
    pub(crate) fn change<R>(
        &mut self,
        key: ChunkKey,
        change: impl FnOnce(&mut Option<i32>, &mut [[i32; AREA]; FIELDS]) -> R,
    ) -> R {
        let chunks = Arc::make_mut(&mut self.chunks);
        let values = chunks
            .entry(Ordered::of(key))
            .or_insert_with(|| Arc::new(Values::ZERO));
        let values = Arc::make_mut(values);
        let changed = change(&mut values.base, &mut values.fields);
        let digest = digest(key, values.base, &values.fields);
        if digest != values.digest {
            self.sum = self.sum.wrapping_sub(values.whole());
            self.held = self.held + usize::from(digest != 0) - usize::from(values.digest != 0);
            values.digest = digest;
            self.sum = self.sum.wrapping_add(values.whole());
        }
        changed
    }

    /// A different tile or floor here next tick will reset the spent fuel.
    pub(crate) fn record_fuel(&mut self, key: ChunkKey, edits: &TileEdits, floors: &TileEdits) {
        let Some(values) = self.get(key) else { return };
        let fuel = values.fuel_digest(key, edits, floors);
        if values.fuel == fuel {
            return;
        }
        self.sum = self.sum.wrapping_sub(values.whole());
        let chunk = Arc::make_mut(&mut self.chunks)
            .get_mut(&Ordered::of(key))
            .expect("held");
        let values = Arc::make_mut(chunk);
        values.fuel = fuel;
        self.sum = self.sum.wrapping_add(values.whole());
    }

    /// A direct edit can supply older chunks without a rebuild. Their first step has no prior
    /// symbols to compare with the tiles.
    pub(super) fn saw_fuel(&self, key: ChunkKey, place: u16) -> bool {
        self.get(key)
            .is_some_and(|values| values.fuel != 0 && values.fields[3][usize::from(place)] != 0)
    }

    /// Older chunks with fire but no saved symbols start from the loaded tiles.
    pub(super) fn seed_fuel(&mut self, tiles: &crate::TileWorld) {
        if self.seen.as_ref().is_some_and(|seen| seen.shape != 0) {
            return;
        }
        let pending: Vec<_> = held(self)
            .filter(|(_, values)| values.fuel == 0 && values.fields[3].iter().any(|&v| v != 0))
            .map(|(key, _)| key.key())
            .collect();
        for key in pending {
            let seen = self.seen.get_or_insert_default();
            seen.edits.replace_chunk(key, tiles.edits.chunk(key));
            seen.floors.replace_chunk(key, tiles.floors.chunk(key));
            self.record_fuel(key, &tiles.edits, &tiles.floors);
        }
    }

    fn fuel<'a>(&'a self, key: Ordered, values: &'a Values) -> impl Iterator<Item = u32> + 'a {
        self.seen
            .iter()
            .filter(move |_| values.fuel != 0)
            .flat_map(move |seen| values.symbols(key.key(), &seen.edits, &seen.floors))
    }

    /// Lets chunk `key` go if each of its values is 0: none is touched.
    pub(crate) fn let_go_if_zero(&mut self, key: ChunkKey) {
        if self.get(key).is_some_and(|values| values.digest == 0) {
            Arc::make_mut(&mut self.chunks).remove(&Ordered::of(key));
        }
    }

    /// Wakes chunk `key` for the next step, held or not.
    pub(crate) fn wake(&mut self, key: ChunkKey) {
        if let Err(at) = self.awake.binary_search_by_key(&order(&key), order) {
            self.awake.insert(at, key);
        }
    }

    /// The bytes its chunks hold on the heap, for [`World::memory`](crate::World::memory).
    pub(crate) fn heap_bytes(&self) -> usize {
        // A B-tree's node holds up to 11 entries; count each entry's share of one.
        let entry = size_of::<(Ordered, Arc<Values>)>() + size_of::<Values>() + 32;
        let seen = self
            .seen
            .as_ref()
            .map_or(0, |seen| seen.doors.capacity() * 16);
        self.chunks.len() * entry + self.awake.capacity() * 8 + seen
    }

    /// Its chunks as text writes them: those holding a value other than 0, as runs.
    fn written(&self) -> Vec<FieldChunk> {
        let runs = |values: &[i32; AREA]| {
            let mut runs = Vec::new();
            if values.iter().all(|&value| value == 0) {
                return runs;
            }
            let mut at = 0;
            while at < AREA {
                let value = values[at];
                let count = values[at..].iter().take_while(|&&it| it == value).count();
                runs.extend([count as i32, value]);
                at += count;
            }
            runs
        };
        let held = self.chunks.iter().filter(|(_, values)| values.digest != 0);
        held.map(|(key, values)| FieldChunk {
            x: key.x,
            y: key.y,
            base: values.base,
            temperature: runs(&values.fields[0]),
            gas: runs(&values.fields[1]),
            liquid: runs(&values.fields[2]),
            fire: runs(&values.fields[3]),
            fuel: self.fuel(*key, values).collect(),
        })
        .collect()
    }

    /// The cells `written` holds, every chunk awake.
    ///
    /// Fails with `tile_fields.cells` for a chunk given twice, or a field's runs of an odd count,
    /// a count below 1, or counts that don't add up to the chunk's 1,024 places.
    pub(crate) fn read(written: &[FieldChunk]) -> Result<Self> {
        let mut cells = Self::default();
        let mut chunks = BTreeMap::new();
        for chunk in written {
            Self::insert_chunk(
                &mut chunks,
                &mut cells.sum,
                &mut cells.held,
                &mut cells.seen,
                chunk,
            )?;
        }
        cells.chunks = Arc::new(chunks);
        Ok(cells)
    }

    fn insert_chunk(
        chunks: &mut BTreeMap<Ordered, Arc<Values>>,
        sum: &mut u64,
        held: &mut usize,
        seen: &mut Option<Seen>,
        chunk: &FieldChunk,
    ) -> Result<()> {
        let refused = |why: &str| {
            let message = format!("chunk {}, {}'s fields {why}", chunk.x, chunk.y);
            Error::new(codes::TILE_FIELDS_CELLS, message)
        };
        let mut values = Values::ZERO;
        let written = [&chunk.temperature, &chunk.gas, &chunk.liquid, &chunk.fire];
        for (runs, field) in written.into_iter().zip(&mut values.fields) {
            if runs.is_empty() {
                continue;
            }
            if !runs.len().is_multiple_of(2) {
                return Err(refused("have a run without its value"));
            }
            let mut at = 0usize;
            for &[count, value] in runs.as_chunks::<2>().0 {
                let count = usize::try_from(count).unwrap_or(0);
                if count == 0 || at + count > AREA {
                    return Err(refused("have a run below 1 or past the chunk"));
                }
                field[at..at + count].fill(value);
                at += count;
            }
            if at != AREA {
                return Err(refused("have runs short of the chunk"));
            }
        }
        values.base = chunk
            .base
            .or_else(|| (!chunk.temperature.is_empty()).then_some(0));
        let key = [chunk.x, chunk.y];
        // Older files omit fuel. Their rebuild hook seeds both layers from the loaded tiles.
        if !chunk.fuel.is_empty() {
            let mut fuel = chunk.fuel.iter();
            let mut layers = [Vec::new(), Vec::new()];
            for (place, &fire) in values.fields[3].iter().enumerate() {
                if fire == 0 {
                    continue;
                }
                for layer in &mut layers {
                    let &code = fuel
                        .next()
                        .ok_or_else(|| refused("are short of fuel symbols"))?;
                    if code != 0 {
                        let symbol = char::from_u32(code - 1)
                            .ok_or_else(|| refused("have a bad fuel symbol"))?;
                        layer.push((place as u16, symbol));
                    }
                }
            }
            if fuel.next().is_some() {
                return Err(refused("have extra fuel symbols"));
            }
            let seen = seen.get_or_insert_default();
            seen.edits.replace_chunk(key, &layers[0]);
            seen.floors.replace_chunk(key, &layers[1]);
            values.fuel = values.fuel_digest(key, &seen.edits, &seen.floors);
        }
        values.digest = digest(key, values.base, &values.fields);
        if values.digest == 0 {
            return Ok(());
        }
        *sum = sum.wrapping_add(values.whole());
        *held += 1;
        if chunks.insert(Ordered::of(key), Arc::new(values)).is_some() {
            return Err(refused("are given twice"));
        }
        Ok(())
    }
}

/// Only the fuel symbols among the last step's observations affect future values.
impl PartialEq for FieldCells {
    fn eq(&self, other: &Self) -> bool {
        if Arc::ptr_eq(&self.chunks, &other.chunks) {
            return true;
        }
        if self.sum != other.sum || self.held != other.held {
            return false;
        }
        held(self).zip(held(other)).all(|((a, x), (b, y))| {
            a == b
                && x.base == y.base
                && x.fields == y.fields
                && self.fuel(a, x).eq(other.fuel(b, y))
        })
    }
}

/// The chunks of `cells` holding a value other than 0, in order.
fn held(cells: &FieldCells) -> impl Iterator<Item = (Ordered, &Values)> + '_ {
    let chunks = cells.chunks.iter();
    chunks
        .filter(|(_, values)| values.digest != 0)
        .map(|(key, values)| (*key, &**values))
}

impl std::fmt::Debug for FieldCells {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "FieldCells({} chunks)", self.held)
    }
}

/// Reflected as a list of [`FieldChunk`], set whole.
impl Reflect for FieldCells {
    fn describe(types: &mut Types) -> Result<Type> {
        <Vec<FieldChunk>>::describe(types)
    }

    fn to_value(&self) -> Value {
        self.written().to_value()
    }

    fn from_value(value: &Value) -> Result<Self> {
        Self::read(&<Vec<FieldChunk>>::from_value(value)?)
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

    /// The count of chunks held, then the sum of their digests: a step costs the chunks it
    /// changes. The world's measure counts each chunk held too.
    fn digest(&self, to: &mut Digest<'_>) {
        to.word(self.held as u64);
        to.word(self.sum);
        to.count((self.held as u64).saturating_mul(CHUNK_BYTES));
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
        Some(ListTarget::Boxed(Box::new(FieldCellsList {
            target: self,
            chunks: BTreeMap::new(),
            sum: 0,
            held: 0,
            seen: None,
            scratch: FieldChunk::default(),
        })))
    }
}

struct FieldCellsList<'a> {
    target: &'a mut FieldCells,
    chunks: BTreeMap<Ordered, Arc<Values>>,
    sum: u64,
    held: usize,
    seen: Option<Seen>,
    scratch: FieldChunk,
}

impl ReflectList for FieldCellsList<'_> {
    fn begin(&mut self, _hint: usize) {
        self.chunks.clear();
        self.sum = 0;
        self.held = 0;
        self.seen = None;
        *self.target = FieldCells::default();
    }

    fn element_bytes(&self) -> usize {
        size_of::<(Ordered, Arc<Values>)>() + size_of::<Values>() + 32
    }

    fn push(&mut self) -> Result<&mut dyn Reflect> {
        self.scratch.x = 0;
        self.scratch.y = 0;
        self.scratch.base = None;
        self.scratch.temperature.clear();
        self.scratch.gas.clear();
        self.scratch.liquid.clear();
        self.scratch.fire.clear();
        self.scratch.fuel.clear();
        Ok(&mut self.scratch)
    }

    fn end_element(&mut self) -> Result<()> {
        FieldCells::insert_chunk(
            &mut self.chunks,
            &mut self.sum,
            &mut self.held,
            &mut self.seen,
            &self.scratch,
        )
    }

    fn pop(&mut self) {
        self.scratch.base = None;
        self.scratch.temperature.clear();
        self.scratch.gas.clear();
        self.scratch.liquid.clear();
        self.scratch.fire.clear();
        self.scratch.fuel.clear();
    }

    fn finish(&mut self) -> Result<()> {
        *self.target = FieldCells {
            chunks: Arc::new(std::mem::take(&mut self.chunks)),
            sum: self.sum,
            held: self.held,
            awake: Vec::new(),
            seen: self.seen.take(),
        };
        Ok(())
    }
}
