//! The world's hash. Two runs compare it at each tick to find where they part. It has two parts:
//! the content (components keyed by entity ID) and the layout (how the world holds them).
//!
//! A hash costs what changed since the last one, not the world's size. Both parts are sums of
//! terms that tables keep ([`hashed`](super::hashed)): a term per row for the content, and a
//! digest per block of 64 rows for the layout. A hash computes again only the terms of rows marked
//! changed since, and the digests of blocks whose rows moved. Sums wrap, so they don't depend on
//! the order terms are added in, and the threads that compute them never show.
//!
//! It's keyed by table and row, not by the simulation's chunks. Every row has change marks and a
//! table, but not every entity has a place, and an entity moving between chunks would move its term
//! between them. Rows are what changes mark.

use std::fmt;
use std::sync::PoisonError;

use super::file::Changes;
use super::hashed::{BLOCK as ROWS, HELD, NAMED, Stale};
use super::id::mix64;
use super::table::{AnyColumn, ComponentId};
use super::{Entity, EntityId, World};
use crate::cell_state::{Cell, CellState, Seen};
use crate::reflect::{Reflect, Shape, Type, TypeIndex, Types, Value};
#[doc(hidden)]
pub use crate::registry::AssetRefs;
use crate::registry::Counts;
use crate::{Font, Model, Prefab};
use gg_renderer::Texture;

// Starting states of a type's key, a content term, the layout, a block's digest and a parent's
// term. They are 64-bit words of π's fraction after the ID stream's words (id.rs). None is the
// zero that `mix64` keeps.
const TYPE: u64 = 0xa409_3822_299f_31d0;
const LAYOUT: u64 = 0x082e_fa98_ec4e_6c89;
const TERM: u64 = 0x4528_21e6_38d0_1377;
const CELLS: u64 = 0xbe54_66cf_34e9_0c6c;
const TEXT: u64 = 0xc0ac_29b7_c97c_50dd;
const BLOCK: u64 = 0x3f84_d5b5_b547_0917;
const TREE: u64 = 0x9216_d5d9_8979_fb1b;

// What every NaN hashes as. Arithmetic leaves a NaN's sign and payload to the platform, and x86's
// and ARM's differ. They are literals, because std doesn't promise `f32::NAN`'s bits.
const NAN32: u32 = 0x7fc0_0000;
const NAN64: u64 = 0x7ff8_0000_0000_0000;

/// A world's hash: equal at every tick for two runs of a simulation that go the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WorldHash {
    /// The components, each under its entity's ID and type name, summed.
    ///
    /// The sum means where the world holds them doesn't count. It reads what reflection reads,
    /// minus opaque fields. An entity a field holds counts as its ID, or 0 if dead. Undoing a log
    /// restores it. It leaves out componentless entities, slots, handles and type registration
    /// order.
    pub content: u64,
    /// How the world holds its entities. The layout decides query order. It reads, in order:
    ///
    /// - the tables in creation order, each with its types, its row count, and the sum of its
    ///   blocks' digests: each block of 64 rows digests its index and its rows' IDs in order;
    /// - the sum of each parent's term: its ID, its children's IDs in order, and their count;
    /// - the ID stream's state;
    /// - in a world of [cells](crate::Cells): the cells in, the cells refused, and each cell out's
    ///   kept entity text (omitted while the cells never came in).
    ///
    /// It leaves out slots, handles and type registration order. An undo can change it and needn't
    /// restore it, because undone rows go last in their table and drawn IDs stay drawn.
    pub layout: u64,
}

/// Writes the hash like recordings and the sandbox's `hashes.txt` do: content, then layout, 16 hex
/// digits each, such as `8c35cd01914c7df5 fb695ce29daa8479`.
impl fmt::Display for WorldHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:016x} {:016x}", self.content, self.layout)
    }
}

/// What [`Reflect::digest`] writes a value into, word by word. Each word is mixed into the state.
///
/// A digest that measures a value for the world's measure mixes nothing: it counts the bytes
/// written in place of the state.
pub struct Digest<'w> {
    state: u64,
    /// Supplies the IDs of entities a value holds.
    world: &'w World,
    /// Slots whose entities read as dead, because a client's view leaves them out.
    hidden: &'w [bool],
    /// [`HELD`] once it read an entity's ID, [`NAMED`] once it read an asset's name. A kept term
    /// that read either goes stale as entities die or names change.
    reads: u8,
    /// The slots of the entities it read, for a term the world keeps.
    held: Option<&'w mut Held>,
    /// The bytes written so far, while it measures; `None` while it hashes.
    measured: Option<u64>,
    /// Collects texture and model handles instead of hashing or measuring when `Some`.
    collect: Option<&'w mut AssetRefs>,
}

/// The slots of the entities a row's kept terms read, so a death makes stale only the terms that
/// read its entity: at most [`Held::MOST`] slots, or past them, any slot.
#[derive(Clone, Copy, Debug, Default)]
pub struct Held {
    slots: [u32; Held::MOST],
    /// How many it read, up to one past `MOST`, which stands for any.
    count: u8,
}

impl Held {
    const MOST: usize = 4;

    /// A slot no entity has: a word's half without a slot.
    const EMPTY: u32 = u32::MAX;

    /// A word's first half for a row that read more than `MOST`.
    const ANY: u32 = u32::MAX - 1;

    fn note(&mut self, slot: u32) {
        let count = usize::from(self.count).min(Self::MOST);
        if self.slots[..count].contains(&slot) {
            return;
        }
        if usize::from(self.count) < Self::MOST {
            self.slots[usize::from(self.count)] = slot;
        }
        self.count = (self.count + 1).min(Self::MOST as u8 + 1);
    }

    /// The slots kept as `words`, by [`words`](Self::words), to note more beside.
    pub(super) fn from_words(words: [u64; 2]) -> Self {
        let mut held = Self::default();
        if words[0] as u32 == Self::ANY {
            held.count = Self::MOST as u8 + 1;
            return held;
        }
        let slots = words
            .into_iter()
            .flat_map(|word| [word as u32, (word >> 32) as u32]);
        for slot in slots.take_while(|&slot| slot != Self::EMPTY) {
            held.note(slot);
        }
        held
    }

    /// It as two words to keep, of two slots each.
    pub(super) fn words(&self) -> [u64; 2] {
        let count = usize::from(self.count);
        let slot = |at: usize| match count {
            _ if count > Self::MOST => Self::ANY,
            _ if at < count => self.slots[at],
            _ => Self::EMPTY,
        };
        let pair = |a: usize| u64::from(slot(a)) | u64::from(slot(a + 1)) << 32;
        [pair(0), pair(2)]
    }

    /// Whether the row whose [`words`](Self::words) are `words` read an entity whose slot
    /// `lived` marks.
    pub(super) fn reads_any(words: [u64; 2], lived: &[bool]) -> bool {
        if words[0] as u32 == Self::ANY {
            return true;
        }
        let slots = words
            .into_iter()
            .flat_map(|word| [word as u32, (word >> 32) as u32]);
        slots
            .take_while(|&slot| slot != Self::EMPTY)
            .any(|slot| lived.get(slot as usize).copied().unwrap_or(false))
    }

    /// `(min_slot, max_slot, bloom)` across the slots held in `words`; `(u32::MAX, 0, 0)` if none.
    pub(super) fn summary(words: [u64; 2]) -> (u32, u32, u64) {
        if words[0] as u32 == Self::ANY {
            return (0, u32::MAX, u64::MAX);
        }
        let (mut min, mut max, mut bloom) = (u32::MAX, 0u32, 0u64);
        let slots = words
            .into_iter()
            .flat_map(|word| [word as u32, (word >> 32) as u32]);
        for slot in slots.take_while(|&slot| slot != Self::EMPTY) {
            min = min.min(slot);
            max = max.max(slot);
            bloom |= slot_bit(slot);
        }
        (min, max, bloom)
    }
}

/// 64-bit Bloom bit for `slot`, spreading adjacent and strided slots across all 64 bits.
#[inline]
pub(super) fn slot_bit(slot: u32) -> u64 {
    1u64 << ((slot ^ (slot >> 6) ^ (slot >> 12)) & 63)
}

impl Digest<'_> {
    /// Takes in `word`, or counts its 8 bytes while measuring.
    #[doc(hidden)]
    pub fn word(&mut self, word: u64) {
        if self.collect.is_some() {
            return;
        }
        match &mut self.measured {
            Some(bytes) => *bytes = bytes.saturating_add(8),
            None => self.state = absorb(self.state, word),
        }
    }

    /// Whether it [`measure`]s in place of hashing. A value whose digest reads many words, such as
    /// sand's cells, may then [`count`](Self::count) them at once.
    #[doc(hidden)]
    pub fn measuring(&self) -> bool {
        self.measured.is_some()
    }

    /// Counts `bytes` toward the value's [`measure`] without writing them; nothing while it hashes.
    /// A value whose digest is a sum, such as a belt's items, counts what the sum stands for.
    #[doc(hidden)]
    pub fn count(&mut self, bytes: u64) {
        if let Some(measured) = &mut self.measured {
            *measured = measured.saturating_add(bytes);
        }
    }

    pub(crate) fn int(&mut self, n: i64) {
        self.word(n as u64);
    }

    pub(crate) fn bool(&mut self, b: bool) {
        self.word(u64::from(b));
    }

    /// Writes `x` by its bits. Every NaN writes as one NaN, and -0.0 apart from 0.0.
    pub(crate) fn f32(&mut self, x: f32) {
        let bits = if x.is_nan() { NAN32 } else { x.to_bits() };
        self.word(u64::from(bits));
    }

    /// Writes `x` like [`f32`](Self::f32).
    pub(crate) fn f64(&mut self, x: f64) {
        self.word(if x.is_nan() { NAN64 } else { x.to_bits() });
    }

    /// Writes the number of bytes, then each 8 bytes, little-endian. A measure counts the number
    /// and the bytes, without reading them.
    pub(crate) fn bytes(&mut self, bytes: &[u8]) {
        if self.collect.is_some() {
            return;
        }
        match &mut self.measured {
            Some(measured) => *measured = measured.saturating_add(8 + bytes.len() as u64),
            None => self.state = absorb_bytes(self.state, bytes),
        }
    }

    /// Writes `entity` by its ID; 0 if dead or hidden. A client's load of a view without the
    /// entity finds it dead.
    pub(crate) fn entity(&mut self, entity: Entity) {
        if self.collect.is_some() {
            return;
        }
        if self.measuring() {
            self.word(0);
            return;
        }
        self.reads |= HELD;
        // `Entity::DEAD` has slot `Held::EMPTY`, which would end `Held`'s slots early.
        if entity.index != Held::EMPTY
            && let Some(held) = &mut self.held
        {
            held.note(entity.index);
        }
        let id = self
            .world
            .id(entity)
            .filter(|_| !hidden(self.hidden, entity));
        self.word(id.map_or(0, EntityId::get));
    }

    /// Writes `texture` by its name (ID, else path); 0 if none. So a texture file renamed with its
    /// ID file hashes as before. A measure counts a word, the handle a component holds, so names
    /// never change it.
    pub(crate) fn texture(&mut self, texture: Texture) {
        if let Some(collect) = &mut self.collect {
            collect.textures.push(texture);
            return;
        }
        if self.measuring() {
            self.word(0);
            return;
        }
        self.reads |= NAMED;
        match self.world.assets().name(texture) {
            Some(name) => self.bytes(name.as_bytes()),
            None => self.word(0),
        }
    }

    /// Writes `model` by its name, like a texture.
    pub(crate) fn model(&mut self, model: Model) {
        if let Some(collect) = &mut self.collect {
            collect.models.push(model);
            return;
        }
        if self.measuring() {
            self.word(0);
            return;
        }
        self.reads |= NAMED;
        let world = self.world;
        self.bytes(world.assets().model_name(model).as_bytes());
    }

    /// Writes `font` by its name, like a texture.
    pub(crate) fn font(&mut self, font: Font) {
        if self.collect.is_some() {
            return;
        }
        if self.measuring() {
            self.word(0);
            return;
        }
        self.reads |= NAMED;
        let world = self.world;
        self.bytes(world.assets().font_name(font).as_bytes());
    }

    /// Writes `prefab` by its name, like a texture.
    pub(crate) fn prefab(&mut self, prefab: Prefab) {
        if let Some(collect) = &mut self.collect {
            collect.prefabs.push(prefab);
            return;
        }
        if self.measuring() {
            self.word(0);
            return;
        }
        self.reads |= NAMED;
        let world = self.world;
        self.bytes(world.assets().prefab_name(prefab).as_bytes());
    }
}

pub(super) fn absorb(state: u64, word: u64) -> u64 {
    mix64(state ^ word)
}

fn absorb_bytes(mut state: u64, bytes: &[u8]) -> u64 {
    state = absorb(state, bytes.len() as u64);
    for chunk in bytes.chunks(8) {
        let mut word = [0; 8];
        word[..chunk.len()].copy_from_slice(chunk);
        state = absorb(state, u64::from_le_bytes(word));
    }
    state
}

/// The state block `block`'s digest starts from: its index, absorbed. Its rows' IDs follow.
pub(super) fn block_seed(block: usize) -> u64 {
    absorb(BLOCK, block as u64)
}

/// The key a component type is hashed under. It comes from the type's name, so it's the same in
/// every build and world, at any type registration order.
pub(super) fn type_key(name: &str) -> u64 {
    absorb_bytes(TYPE, name.as_bytes())
}

/// The key of a table of the types `names`, registered or not, like [`World::hash`] takes it.
pub(super) fn names_key(names: &[&str]) -> u64 {
    (names.iter()).fold(0, |types, name| types.wrapping_add(type_key(name)))
}

/// The digest of a cell's kept scene text; platform-independent. The hash reads the digest in the
/// text's place (see [`WorldHash::layout`]).
#[doc(hidden)]
pub fn text_digest(text: &str) -> u64 {
    bytes_digest(text.as_bytes())
}

/// The digest of `bytes`, like [`text_digest`]. A session's hello carries the executable's or
/// package's digest, so peers of other builds don't join.
#[doc(hidden)]
pub fn bytes_digest(bytes: &[u8]) -> u64 {
    absorb_bytes(TEXT, bytes)
}

/// Streams bytes into the digest [`bytes_digest`] computes when the total length is known.
#[doc(hidden)]
pub struct BytesDigest {
    state: u64,
    tail: [u8; 8],
    tail_len: usize,
}

impl BytesDigest {
    /// Starts a digest for a stream of `len` bytes.
    pub fn new(len: u64) -> Self {
        Self {
            state: absorb(TEXT, len),
            tail: [0; 8],
            tail_len: 0,
        }
    }

    /// Feeds the next chunk of `bytes` into the digest.
    pub fn update(&mut self, mut bytes: &[u8]) {
        if self.tail_len > 0 {
            let take = (8 - self.tail_len).min(bytes.len());
            self.tail[self.tail_len..self.tail_len + take].copy_from_slice(&bytes[..take]);
            self.tail_len += take;
            bytes = &bytes[take..];
            if self.tail_len == 8 {
                self.state = absorb(self.state, u64::from_le_bytes(self.tail));
                self.tail_len = 0;
            }
        }
        let (chunks, rem) = bytes.as_chunks::<8>();
        for &word in chunks {
            self.state = absorb(self.state, u64::from_le_bytes(word));
        }
        if !rem.is_empty() {
            self.tail[..rem.len()].copy_from_slice(rem);
            self.tail_len = rem.len();
        }
    }

    /// Finishes the digest, absorbing any remaining partial 8-byte tail padded with zeros.
    pub fn finish(self) -> u64 {
        if self.tail_len > 0 {
            let mut word = [0; 8];
            word[..self.tail_len].copy_from_slice(&self.tail[..self.tail_len]);
            absorb(self.state, u64::from_le_bytes(word))
        } else {
            self.state
        }
    }
}

/// A [`CellState`], absorbed.
///
/// Each list is absorbed in order after its count:
///
/// - cells in;
/// - cells coming;
/// - cells with files (plus file digest);
/// - cells that came as their files have them (plus digest of what they came as);
/// - cells out and keeping something (plus texts' digests);
/// - cells refused.
fn cells(cells: &CellState) -> u64 {
    let cell = |state: u64, cell: &Cell| {
        let [x, y, z] = cell.0.to_array().map(|axis| u64::from(axis as u32));
        absorb(absorb(absorb(state, x), y), z)
    };
    let mut state = absorb(CELLS, cells.cells_in.len() as u64);
    state = cells.cells_in.iter().fold(state, cell);
    state = absorb(state, cells.coming.len() as u64);
    state = cells.coming.iter().fold(state, cell);
    for digests in [&cells.files, &cells.came_as] {
        state = absorb(state, digests.len() as u64);
        for (at, &digest) in digests {
            state = absorb(cell(state, at), digest);
        }
    }
    state = absorb(state, cells.kept.len() as u64);
    for (at, kept) in &cells.kept {
        state = cell(state, at);
        state = absorb(state, kept.texts.len() as u64);
        state = kept
            .texts
            .iter()
            .fold(state, |state, text| absorb(state, text.digest));
    }
    state = absorb(state, cells.refused.len() as u64);
    cells.refused.iter().fold(state, cell)
}

/// Whether `hidden` has `entity`. `hidden` is by slot (a client's view's [`Seen::hidden`]), and
/// hides none past its end.
pub(super) fn hidden(hidden: &[bool], entity: Entity) -> bool {
    hidden.get(entity.slot()).copied().unwrap_or(false)
}

/// The sum of `values`' terms, skipping `hidden` ones ([`hidden()`]).
///
/// `values` are components of the type keyed `key` on `rows`. Each term comes from the entity's ID,
/// the key and what the value writes.
pub(super) fn terms<T: Reflect>(
    values: &[T],
    rows: &[Entity],
    key: u64,
    world: &World,
    hidden: &[bool],
) -> u64 {
    values.iter().zip(rows).fold(0, |sum, (value, &entity)| {
        if self::hidden(hidden, entity) {
            return sum;
        }
        let term = term(entity, key, world, hidden, &mut 0, None, |to| {
            value.digest(to)
        });
        sum.wrapping_add(term)
    })
}

/// The term of `entity`'s component of the type keyed `key`. `digest` writes the component's value.
/// `hidden` entities read as dead. Or-s into `reads` what the value read ([`Digest`]'s flags), and
/// notes in `held` the slots of the entities it read.
pub(super) fn term(
    entity: Entity,
    key: u64,
    world: &World,
    hidden: &[bool],
    reads: &mut u8,
    held: Option<&mut Held>,
    digest: impl FnOnce(&mut Digest<'_>),
) -> u64 {
    let id = world.id(entity).expect("a table's rows are alive");
    let state = absorb(absorb(TERM, id.get()), key);
    let mut to = Digest {
        state,
        world,
        hidden,
        reads: 0,
        held,
        measured: None,
        collect: None,
    };
    digest(&mut to);
    *reads |= to.reads;
    to.state
}

/// What `value` measures, in bytes: 8 for each word its digest writes, and a string's bytes.
///
/// - It walks the content the world's hash reads, so it's alike on every peer. It reads lengths,
///   never a capacity.
/// - It mixes nothing and reads no string's bytes, so a string costs its length alone.
/// - An entity or an asset counts a word, never its ID or name.
/// - A value whose digest sums what it holds counts that too ([`Digest::count`]).
#[doc(hidden)]
pub fn measure(world: &World, value: &dyn Reflect) -> u64 {
    let mut to = Digest {
        state: 0,
        world,
        hidden: &[],
        reads: 0,
        held: None,
        measured: Some(0),
        collect: None,
    };
    value.digest(&mut to);
    to.measured.unwrap_or(0)
}

/// The term of a parent of ID `parent`: its ID, then its children's IDs in order, then their
/// count. 0 for no children, so a parent's term is in the sum only while it has some.
pub(super) fn parent_term(parent: EntityId, children: impl Iterator<Item = EntityId>) -> u64 {
    let start = (absorb(TREE, parent.get()), 0u64);
    let (state, count) = children.fold(start, |(state, count), child| {
        (absorb(state, child.get()), count + 1)
    });
    if count == 0 { 0 } else { absorb(state, count) }
}

/// What a world keeps of its hash beside its tables' ([`hashed`](super::hashed)): each parent's
/// term, and what made kept terms stale.
///
/// It's copied with the world, like the tables' part, and starts afresh in a world made or loaded.
#[derive(Debug, Default)]
pub(crate) struct Hashes {
    /// Each parent's term by slot, as summed in `tree`; 0 for a slot that's no parent.
    terms: Vec<u64>,
    /// Slots whose children changed since the last hash, each once.
    dirty: Vec<u32>,
    /// Whether each slot is in `dirty`.
    flagged: Vec<bool>,
    /// The sum of `terms`.
    tree: u64,
    /// Whether `terms` holds every parent. A world made or loaded finds them at its first hash.
    whole: bool,
    /// The world's count of entities that died or came back, at the last hash.
    lives: u64,
    /// The slots whose entities died or came back since the last hash, each once, whether each
    /// is, and how many of the world's lives since they note. While they note every life, a hash
    /// computes again only the kept terms that read those slots' entities, and else every term
    /// that read an entity.
    lived: Vec<u32>,
    living: Vec<bool>,
    noted: u64,
    /// The assets' names' serial and counts at the last hash.
    names: Option<(u64, Counts)>,
    /// The component types' revision at the last hash.
    revision: u64,
}

impl Clone for Hashes {
    fn clone(&self) -> Self {
        let mut copy = Self::default();
        copy.clone_from(self);
        copy
    }

    /// Copies into the memory it holds, as the world's copies do.
    fn clone_from(&mut self, source: &Self) {
        let Self {
            terms,
            dirty,
            flagged,
            tree,
            whole,
            lives,
            lived,
            living,
            noted,
            names,
            revision,
        } = source;
        self.terms.clone_from(terms);
        self.dirty.clone_from(dirty);
        self.flagged.clone_from(flagged);
        self.tree = *tree;
        self.whole = *whole;
        self.lives = *lives;
        self.lived.clone_from(lived);
        self.living.clone_from(living);
        self.noted = *noted;
        self.names = *names;
        self.revision = *revision;
    }
}

/// The most slots [`Hashes`] notes between hashes. Past it, as in a world that never hashes, a hash
/// computes again every term that read an entity.
const MOST_LIVED: usize = 1 << 16;

impl Hashes {
    /// Notes that slot `slot`'s entity died or came back.
    ///
    /// It allocates only as slots past any before die, or more die between hashes than before.
    fn lived(&mut self, slot: u32) {
        let at = slot as usize;
        if self.living.get(at).copied().unwrap_or(false) {
            self.noted += 1;
            return;
        }
        if self.lived.len() >= MOST_LIVED {
            return;
        }
        if self.living.len() <= at {
            self.living.resize(at + 1, false);
        }
        self.living[at] = true;
        self.lived.push(slot);
        self.noted += 1;
    }

    /// Notes that each entity in `handles` (with greatest slot at most `max_slot`) died or came
    /// back, preserving [`MOST_LIVED`] and `noted` semantics.
    fn lived_batch(&mut self, handles: &[Entity], max_slot: usize) {
        if handles.is_empty() {
            return;
        }
        if self.lived.len() < MOST_LIVED {
            if self.living.len() <= max_slot {
                self.living.resize(max_slot + 1, false);
            }
            let room = (MOST_LIVED - self.lived.len()).min(handles.len());
            self.lived.reserve(room);
        }
        for &entity in handles {
            let slot = entity.index;
            let at = slot as usize;
            if self.living.get(at).copied().unwrap_or(false) {
                self.noted += 1;
                continue;
            }
            if self.lived.len() >= MOST_LIVED {
                continue;
            }
            if self.living.len() <= at {
                self.living.resize(at + 1, false);
            }
            self.living[at] = true;
            self.lived.push(slot);
            self.noted += 1;
        }
    }

    /// Forgets the slots noted, as a hash took them.
    fn hashed_lives(&mut self, lives: u64) {
        for &slot in &self.lived {
            self.living[slot as usize] = false;
        }
        self.lived.clear();
        self.noted = 0;
        self.lives = lives;
    }

    /// Notes that slot `slot`'s children changed.
    ///
    /// It allocates only as slots past any before become parents.
    fn reparented(&mut self, slot: u32) {
        if !self.whole {
            return;
        }
        let at = slot as usize;
        if self.flagged.len() <= at {
            self.flagged.resize(at + 1, false);
        }
        if !self.flagged[at] {
            self.flagged[at] = true;
            self.dirty.push(slot);
        }
    }

    /// The sum of every parent's term in `world`, computing again only the dirty ones.
    fn tree(&mut self, world: &World) -> u64 {
        if !self.whole {
            self.terms.clear();
            self.tree = 0;
            for slot in 0..world.slots() as u32 {
                self.set(slot, world.parent_term(slot));
            }
            self.dirty.clear();
            self.flagged.fill(false);
            self.whole = true;
            return self.tree;
        }
        for at in 0..self.dirty.len() {
            let slot = self.dirty[at];
            self.flagged[slot as usize] = false;
            self.set(slot, world.parent_term(slot));
        }
        self.dirty.clear();
        self.tree
    }

    /// Sets slot `slot`'s term in `terms` and `tree`.
    fn set(&mut self, slot: u32, term: u64) {
        let at = slot as usize;
        if self.terms.len() <= at {
            if term == 0 {
                return;
            }
            self.terms.resize(at + 1, 0);
        }
        let old = std::mem::replace(&mut self.terms[at], term);
        self.tree = self.tree.wrapping_add(term).wrapping_sub(old);
    }
}

impl World {
    /// Whether this world has ever computed [`World::hash`].
    pub(super) fn has_hashed(&self) -> bool {
        self.hashes
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .names
            .is_some()
    }

    /// The world's hash, compared at each tick by a run that must match another.
    ///
    /// It computes again only what changed since the last hash, on the job system's threads. It
    /// doesn't allocate once the world's size is steady. It moves the change tick on, so marks
    /// made after it are told from those before.
    pub fn hash(&self) -> WorldHash {
        let _zone = gg_core::zone!();
        let mut hashes = self.hashes.lock().unwrap_or_else(PoisonError::into_inner);
        let now = self.change_tick.take();
        let names = (self.assets.names(), self.assets.counts());
        let lives = self.lives.wrapping_sub(hashes.lives);
        let (mut lived_min, mut lived_max, mut lived_bloom) = (u32::MAX, 0u32, 0u64);
        let noted_all = lives == hashes.noted;
        if lives != 0 && noted_all {
            for &slot in &hashes.lived {
                lived_min = lived_min.min(slot);
                lived_max = lived_max.max(slot);
                lived_bloom |= slot_bit(slot);
            }
        }
        let stale = Stale {
            types: hashes.revision != self.components.revision(),
            lives: lives != 0,
            lived: noted_all.then_some(&hashes.living[..]),
            lived_min,
            lived_max,
            lived_bloom,
            names: hashes.names != Some(names),
        };
        let mut content = 0u64;
        let mut layout = absorb(LAYOUT, self.tables.len() as u64);
        for table in &self.tables {
            let (sum, digests) = table.rehash(self, now, stale);
            content = content.wrapping_add(sum);
            layout = absorb(layout, self.types_key(table.components()));
            layout = absorb(layout, table.entities().len() as u64);
            layout = absorb(layout, digests);
        }
        layout = absorb(layout, hashes.tree(self));
        hashes.revision = self.components.revision();
        hashes.hashed_lives(self.lives);
        hashes.names = Some(names);
        drop(hashes);
        WorldHash {
            content,
            layout: self.layout_tail(layout, None),
        }
    }

    /// The hash of what [`save_seen`](Self::save_seen) writes for `seen`, as loaded.
    ///
    /// Like [`hash`](Self::hash), except:
    ///
    /// - hidden entities' rows are skipped;
    /// - values naming hidden entities read as dead;
    /// - `seen`'s cell state replaces the world's.
    ///
    /// `None` sees everything. A view computes every term afresh, keeping none
    /// ([`hash_afresh`](Self::hash_afresh)).
    #[doc(hidden)]
    pub fn hash_seen(&self, seen: Option<&Seen>) -> WorldHash {
        match seen {
            Some(seen) => self.hash_afresh(Some(seen)),
            None => self.hash(),
        }
    }

    /// The hash of what `seen` sees, every term computed afresh and none kept. With `None`, it's
    /// what [`hash`](Self::hash) gives. Doesn't allocate.
    #[doc(hidden)]
    pub fn hash_afresh(&self, seen: Option<&Seen>) -> WorldHash {
        self.hash_with(seen, &[])
    }

    /// The hash this world, just loaded, was saved with, where `changes` is what its load changed
    /// and is empty.
    ///
    /// It's what [`hash`](Self::hash) gives with the empty tables that the load left out in place.
    #[doc(hidden)]
    pub fn hash_as_saved(&self, changes: &Changes) -> WorldHash {
        match &changes.emptied[..] {
            [] => self.hash(),
            emptied => self.hash_with(None, emptied),
        }
    }

    /// [`hash_afresh`](Self::hash_afresh), with an empty table of each types' key in `emptied` at
    /// its place among the tables.
    fn hash_with(&self, seen: Option<&Seen>, emptied: &[(usize, u64)]) -> WorldHash {
        let _zone = gg_core::zone!();
        let hidden = seen.map_or(&[][..], |seen| &seen.hidden[..]);
        let shown = |entity: &&Entity| !self::hidden(hidden, **entity);
        let id = |entity| self.id(entity).map_or(0, EntityId::get);
        let mut content = 0u64;
        let mut places = 0..self.tables.len() + emptied.len();
        let mut layout = absorb(LAYOUT, places.len() as u64);
        let mut emptied = emptied.iter().peekable();
        // The next table's place, once the empty ones before it are in.
        let mut place = |layout: &mut u64| {
            for at in places.by_ref() {
                let Some(&(_, key)) = emptied.next_if(|&&(empty, _)| empty == at) else {
                    return;
                };
                *layout = [key, 0, 0].into_iter().fold(*layout, absorb);
            }
        };
        for table in &self.tables {
            place(&mut layout);
            for (&component, column) in table.components().iter().zip(table.columns()) {
                let key = self.components.key(component);
                let sum = column.digest(table.entities(), key, self, hidden);
                content = content.wrapping_add(sum);
            }
            layout = absorb(layout, self.types_key(table.components()));
            let rows = table.entities().iter().filter(shown);
            layout = absorb(layout, rows.clone().count() as u64);
            let (mut digests, mut block) = (0u64, 0u64);
            for (at, &entity) in rows.enumerate() {
                if at.is_multiple_of(ROWS) {
                    digests = digests.wrapping_add(block);
                    block = block_seed(at / ROWS);
                }
                block = absorb(block, id(entity));
            }
            layout = absorb(layout, digests.wrapping_add(block));
        }
        place(&mut layout);
        // A view hides an entity with what's under it, so a parent shown has its children.
        let entities = self.tables.iter().flat_map(|table| table.entities());
        let tree = (entities.filter(shown)).fold(0u64, |tree, &entity| {
            tree.wrapping_add(self.parent_term(entity.index))
        });
        layout = absorb(layout, tree);
        WorldHash {
            content,
            layout: self.layout_tail(layout, seen),
        }
    }

    /// The key of a table's types as a set: their keys summed. So the registration order that
    /// sorts its columns doesn't change the set.
    fn types_key(&self, components: &[ComponentId]) -> u64 {
        (components.iter()).fold(0u64, |types, &component| {
            types.wrapping_add(self.components.key(component))
        })
    }

    /// `layout` with the ID stream and, in a world of cells, the cell state absorbed: `seen`'s, if
    /// given, in place of the world's.
    fn layout_tail(&self, mut layout: u64, seen: Option<&Seen>) -> u64 {
        layout = absorb(layout, self.stream.state());
        let state = self.resource::<CellState>();
        let state = match seen {
            Some(seen) => state.map(|_| &seen.cells),
            None => state,
        };
        // A world whose cells never came in hashes as it did before worlds had cells.
        if let Some(state) = state.filter(|state| !state.is_empty()) {
            layout = absorb(layout, cells(state));
        }
        layout
    }

    /// Notes that slot `slot`'s entity died or came back, for the next hash.
    pub(super) fn lived(&mut self, slot: u32) {
        let hashes = self.hashes.get_mut();
        hashes.unwrap_or_else(PoisonError::into_inner).lived(slot);
    }

    /// Notes that each entity in `handles` (greatest slot at most `max_slot`) died or came back,
    /// for the next hash.
    pub(super) fn lived_batch(&mut self, handles: &[Entity], max_slot: usize) {
        let hashes = self.hashes.get_mut();
        hashes
            .unwrap_or_else(PoisonError::into_inner)
            .lived_batch(handles, max_slot);
    }

    /// Notes that slot `slot`'s children changed, for the next hash.
    pub(super) fn reparented(&mut self, slot: u32) {
        let hashes = self.hashes.get_mut();
        hashes
            .unwrap_or_else(PoisonError::into_inner)
            .reparented(slot);
    }

    /// How many times entities have spawned, died, or returned in this world.
    #[doc(hidden)]
    pub fn lives_count(&self) -> u64 {
        self.lives
    }

    /// Appends every [`Texture`], [`Model`] and [`Prefab`] referenced by reflected components of
    /// living entities.
    #[doc(hidden)]
    pub fn live_referenced_assets(&self, out: &mut AssetRefs) {
        let _zone = gg_core::zone!();
        for table in &self.tables {
            let rows = table.entities().len();
            if rows == 0 {
                continue;
            }
            for (&component, column) in table.components().iter().zip(table.columns()) {
                collect_column_assets(self, component, &**column, 0..rows, out);
            }
        }
    }

    /// Appends every [`Texture`], [`Model`] and [`Prefab`] referenced by `roots` and their living
    /// descendants.
    #[doc(hidden)]
    pub fn entities_referenced_assets(&self, roots: &[Entity], out: &mut AssetRefs) {
        let _zone = gg_core::zone!();
        let mut walk: Vec<Entity> = roots.to_vec();
        while let Some(entity) = walk.pop() {
            let Ok(at) = self.locate(entity) else {
                continue;
            };
            let table = &self.tables[at.table as usize];
            for (&component, column) in table.components().iter().zip(table.columns()) {
                collect_column_assets(
                    self,
                    component,
                    &**column,
                    std::iter::once(at.row as usize),
                    out,
                );
            }
            walk.extend(self.children(entity).expect("alive"));
        }
    }
}

impl Types {
    /// Whether a reflected value of type `ty` can hold a [`Texture`], [`Model`] or [`Prefab`].
    #[doc(hidden)]
    pub fn has_gpu_assets(&self, ty: TypeIndex) -> bool {
        let mut seen = Vec::new();
        self.named_has_gpu_assets(ty, &mut seen)
    }

    fn type_has_gpu_assets(&self, ty: &Type, seen: &mut Vec<TypeIndex>) -> bool {
        match ty {
            Type::Texture | Type::Model | Type::Prefab => true,
            Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) => {
                self.type_has_gpu_assets(inner, seen)
            }
            Type::Named(index) => self.named_has_gpu_assets(*index, seen),
            _ => false,
        }
    }

    fn named_has_gpu_assets(&self, index: TypeIndex, seen: &mut Vec<TypeIndex>) -> bool {
        if seen.contains(&index) {
            return false;
        }
        seen.push(index);
        match &self.info(index).shape {
            Shape::Struct { fields, .. } => fields
                .iter()
                .any(|field| self.type_has_gpu_assets(&field.ty, seen)),
            Shape::Enum(variants) => variants.iter().any(|variant| {
                variant
                    .fields
                    .iter()
                    .any(|field| self.type_has_gpu_assets(&field.ty, seen))
            }),
            Shape::Opaque => false,
        }
    }
}

/// Appends every [`Texture`] and [`Model`] referenced by `rows` of `column` when `component` can
/// hold GPU assets.
pub(super) fn collect_column_assets(
    world: &World,
    component: ComponentId,
    column: &dyn AnyColumn,
    rows: impl Iterator<Item = usize>,
    out: &mut AssetRefs,
) {
    let Type::Named(index) = world.components.ty(component) else {
        return;
    };
    let types = world.components.types();
    if !types.has_gpu_assets(index) {
        return;
    }
    match &types.info(index).shape {
        Shape::Struct { fields, .. } => {
            let mut seen = Vec::new();
            if fields.len() <= 64 {
                let mut mask = 0u64;
                for (i, field) in fields.iter().enumerate() {
                    seen.clear();
                    if types.type_has_gpu_assets(&field.ty, &mut seen) {
                        mask |= 1u64 << i;
                    }
                }
                if mask == 0 {
                    return;
                }
                let mut to = Digest {
                    state: 0,
                    world,
                    hidden: &[],
                    reads: 0,
                    held: None,
                    measured: None,
                    collect: Some(out),
                };
                for row in rows {
                    let mut bits = mask;
                    while bits != 0 {
                        let i = bits.trailing_zeros();
                        bits &= bits - 1;
                        if let Some(part) = column.part(row, i) {
                            part.digest(&mut to);
                        }
                    }
                }
            } else {
                let mut indices = Vec::new();
                for (i, field) in fields.iter().enumerate() {
                    seen.clear();
                    if types.type_has_gpu_assets(&field.ty, &mut seen) {
                        indices.push(i as u32);
                    }
                }
                if indices.is_empty() {
                    return;
                }
                let mut to = Digest {
                    state: 0,
                    world,
                    hidden: &[],
                    reads: 0,
                    held: None,
                    measured: None,
                    collect: Some(out),
                };
                for row in rows {
                    for &i in &indices {
                        if let Some(part) = column.part(row, i) {
                            part.digest(&mut to);
                        }
                    }
                }
            }
        }
        Shape::Enum(_) => {
            for row in rows {
                collect_value_assets(&column.value(row), out);
            }
        }
        Shape::Opaque => {}
    }
}

fn collect_value_assets(value: &Value, out: &mut AssetRefs) {
    match value {
        Value::Texture(texture) => out.textures.push(*texture),
        Value::Model(model) => out.models.push(*model),
        Value::Prefab(prefab) => out.prefabs.push(*prefab),
        Value::Option(Some(inner)) => collect_value_assets(inner, out),
        Value::List(items) => {
            for item in items {
                collect_value_assets(item, out);
            }
        }
        Value::Struct(fields) | Value::Variant(_, fields) => {
            for (_, field) in fields {
                collect_value_assets(field, out);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use crate::WorldInternal;
    use gg_core::math::{Quat, Vec3};
    use gg_renderer::{Mipmaps, Textures};

    use gg_core::math::DVec3;

    use super::*;
    use crate::Transform;
    use crate::ecs::log::tests::random;
    use crate::ecs::ops::tests::{Fixture, Sealed, fixture};
    use crate::ecs::tests::Rng;
    use crate::ecs::{Log, Writable};
    use crate::reflect::fixtures::{Everything, Form, Handle, everything};
    use gg_renderer::{Sampler, Sprite};

    /// Values a hash tells apart only by where one field ends and the next begins.
    #[derive(Clone, Default, crate::Component)]
    struct Neighbors {
        options: [Option<u8>; 2],
        lists: [Vec<u8>; 2],
        texts: [String; 2],
    }

    /// What's changed, and how.
    type Change<T> = (&'static str, fn(&mut T));

    /// Two types whose values write the same words.
    #[derive(Clone, Copy, crate::Component)]
    struct Left(u32);

    #[derive(Clone, Copy, crate::Component)]
    struct Right(u32);

    /// A component as it was before fields were added to it.
    #[derive(Clone, Copy, crate::Component)]
    #[reflect(name = "Grown")]
    struct Before {
        size: f32,
    }

    /// The same component, with fields added that the hash reads only while they're set.
    #[derive(Clone, Copy, crate::Component)]
    #[reflect(name = "Grown")]
    struct After {
        size: f32,
        #[reflect(default = false, hashed_when_set)]
        on: bool,
        #[reflect(default = u32::MAX, hashed_when_set)]
        mask: u32,
        #[reflect(default = u32::MAX, hashed_when_set)]
        other: u32,
    }

    /// Fields marked `hashed_when_set` leave a component's hash as it was before they were added,
    /// while they hold their defaults. Each changes the hash once set, apart from the others.
    #[test]
    fn fields_hashed_when_set_leave_the_hash_as_it_was_until_set() {
        let hashed = |spawn: &dyn Fn(&mut World)| {
            let mut world = World::seeded(5);
            spawn(&mut world);
            world.hash().content
        };
        let before = hashed(&|world| {
            world.spawn(Before { size: 2.0 });
        });
        let after = |on, mask, other| {
            hashed(&move |world| {
                world.spawn(After {
                    size: 2.0,
                    on,
                    mask,
                    other,
                });
            })
        };
        assert_eq!(after(false, u32::MAX, u32::MAX), before);
        let set = [
            after(true, u32::MAX, u32::MAX),
            after(false, 3, u32::MAX),
            after(false, u32::MAX, 3),
        ];
        for (i, one) in set.iter().enumerate() {
            assert_ne!(*one, before, "{i}");
            for other in &set[i + 1..] {
                assert_ne!(one, other, "{i}");
            }
        }
    }

    /// Where entities are held changes the layout, not the content.
    ///
    /// A scene loaded into other worlds keeps its content and has one layout at any type
    /// registration order. In the source world, each of these changes only the layout:
    ///
    /// - a row moved to its table's end;
    /// - a table made in passing;
    /// - a child made its parent's last;
    /// - an ID drawn;
    /// - empty tables of other types.
    #[test]
    fn content_ignores_where_entities_are_and_layout_follows_it() {
        let Fixture {
            mut world,
            r,
            a,
            s,
            b,
            c,
            f,
            g,
            ..
        } = fixture();
        // Opaque, so a scene doesn't save it.
        world.despawn(g).expect("alive");
        let content = world.hash().content;
        let text = world.save_scene(&[r, f]).expect("saved");
        let loaded = |transform_first: bool| {
            let mut loaded = World::seeded(1);
            // Names the sprite's texture.
            loaded.assets = world.assets.clone();
            let registered = if transform_first {
                [
                    loaded.register::<Transform>(),
                    loaded.register::<Sprite>(),
                    loaded.register::<Everything>(),
                ]
            } else {
                [
                    loaded.register::<Everything>(),
                    loaded.register::<Sprite>(),
                    loaded.register::<Transform>(),
                ]
            };
            registered
                .into_iter()
                .for_each(|done| done.expect("registered"));
            loaded.load_scene(&text).expect("loaded");
            loaded.hash()
        };
        let hash = loaded(true);
        assert_eq!(hash, loaded(false), "the order types registered in");
        assert_eq!(hash.content, content, "loaded");

        let mut layout = world.hash().layout;
        let mut held_otherwise = |world: &World, what: &str| {
            let hash = world.hash();
            assert_eq!(hash.content, content, "{what}");
            assert_ne!(hash.layout, layout, "{what}");
            layout = hash.layout;
        };
        let through_sealed = |world: &mut World, entity| {
            world.insert(entity, Sealed(1)).expect("alive");
            world.remove::<Sealed>(entity).expect("alive");
        };
        // Through a new table, back to the end of its own.
        through_sealed(&mut world, s);
        held_otherwise(&world, "s through a table of its own");
        through_sealed(&mut world, c);
        held_otherwise(&world, "c moved to the end of its table");
        // Alone in its table, so only the table it passed through is new.
        through_sealed(&mut world, f);
        held_otherwise(&world, "a table made in passing");
        world.set_parent(b, Some(s)).expect("no cycle");
        world.set_parent(b, Some(a)).expect("no cycle");
        held_otherwise(&world, "b made a's last child");
        let spare = world.spawn(Transform::IDENTITY);
        world.despawn(spare).expect("alive");
        held_otherwise(&world, "an ID drawn");

        // Tables told apart only by type, left empty by a spawn and despawn. Queries search
        // them in another order.
        let emptied = |spawn: fn(&mut World) -> Entity| {
            let mut world = World::seeded(2);
            let entity = spawn(&mut world);
            world.despawn(entity).expect("alive");
            world.hash()
        };
        let one = emptied(|world| world.spawn(Sealed(1)));
        let other = emptied(|world| world.spawn(Transform::IDENTITY));
        assert_eq!(one.content, other.content, "empty tables");
        assert_ne!(one.layout, other.layout, "empty tables of other types");
    }

    /// The content hash with `entity`'s `T` changed by `change`, which is then set back as it was.
    fn changed<T: Writable + Clone>(
        world: &mut World,
        entity: Entity,
        change: impl FnOnce(&mut T),
    ) -> u64 {
        let kept = world.get::<T>(entity).expect("one").clone();
        change(world.get_mut(entity).expect("one"));
        let content = world.hash().content;
        *world.get_mut(entity).expect("one") = kept;
        content
    }

    /// Every field reflection reads changes the content hash, and setting it back restores it.
    /// Opaque fields don't change it. Covers:
    ///
    /// - each value kind;
    /// - variants with opaque fields;
    /// - values moved between fields;
    /// - same words of another type;
    /// - NaNs of any sign and payload (one hash);
    /// - -0.0 (not 0.0);
    /// - an entity held after its slot was reused (hashes as dead).
    #[test]
    fn every_field_reflection_reads_changes_the_content_hash() {
        let mut world = World::seeded(7);
        let other = world.spawn(Transform::IDENTITY);
        let stale = world.spawn(());
        world.despawn(stale).expect("alive");
        // In `stale`'s slot, the last freed.
        world.spawn(Transform::IDENTITY);
        let all = world.spawn(Everything {
            form: Form::Circle(1.0),
            ..everything()
        });
        let drawn = world.spawn((Transform::IDENTITY, Sprite::default()));
        let neighbors = world.spawn(Neighbors::default());
        // Last, so that its slot stays free.
        let dead = world.spawn(());
        world.despawn(dead).expect("alive");
        let start = world.hash().content;

        let fields: [Change<Everything>; 17] = [
            ("on", |e| e.on = false),
            ("count", |e| e.count = 43),
            ("byte", |e| e.byte = 8),
            ("weight", |e| e.weight = 2.75),
            ("angle", |e| e.angle = 0.25),
            ("tint", |e| e.tint.w = 0.5),
            ("offset, its -0.0", |e| e.offset.y = 0.0),
            ("turn", |e| e.turn = Quat::from_rotation_x(0.5)),
            ("inner.level", |e| e.inner.level = 0),
            ("inner.name", |e| e.inner.name.push('!')),
            ("form's field", |e| e.form = Form::Circle(2.0)),
            ("form's variant", |e| e.form = Form::Held(Handle(1))),
            ("maybe", |e| e.maybe = Some(e.inner.clone())),
            ("list", |e| e.list.push(3)),
            ("rect", |e| e.rect[1].y = 2.0),
            ("pair.0", |e| e.pair.0 = 4),
            ("pair.1", |e| e.pair.1 = -5),
        ];
        for (field, change) in fields {
            assert_ne!(changed(&mut world, all, change), start, "{field}");
            assert_eq!(world.hash().content, start, "{field} set back");
        }
        let sprites: [Change<Sprite>; 3] = [
            ("color", |sprite| sprite.color.w = 0.5),
            ("rect", |sprite| sprite.rect[0].x = 0.5),
            ("sampler", |sprite| sprite.sampler = Sampler::NearestRepeat),
        ];
        for (field, change) in sprites {
            assert_ne!(
                changed(&mut world, drawn, change),
                start,
                "the sprite's {field}"
            );
        }
        let transforms: [Change<Transform>; 3] = [
            ("translation", |at| at.translation.z = 1.0),
            ("rotation", |at| at.rotation = Quat::from_rotation_z(1.0)),
            ("scale", |at| at.scale = Vec3::splat(2.0)),
        ];
        for (field, change) in transforms {
            assert_ne!(changed(&mut world, drawn, change), start, "the {field}");
        }

        let handle = changed(&mut world, all, |e: &mut Everything| e.handle = Handle(8));
        assert_eq!(handle, start, "an opaque field");
        let held = |world: &mut World, handle| {
            changed(world, all, move |e: &mut Everything| {
                e.form = Form::Held(handle)
            })
        };
        let first = held(&mut world, Handle(1));
        assert_eq!(
            first,
            held(&mut world, Handle(2)),
            "an opaque field of a variant"
        );
        // Neither writes a field: only their indices tell them apart.
        let point = changed(&mut world, all, |e: &mut Everything| e.form = Form::Point);
        assert_ne!(point, first, "a variant, by its index");
        let texture = Textures::default().add("own", [1, 1], &[255, 0, 0, 255], Mipmaps::None);
        let texture = texture.expect("a texture");
        world
            .assets_mut()
            .add_texture(texture, "own.png".into(), "own.png".into());
        let textured = changed(&mut world, drawn, |sprite: &mut Sprite| {
            sprite.texture = Some(texture);
        });
        assert_ne!(textured, start, "a sprite's texture, by its name");

        let target = |world: &mut World, target: Option<Entity>| {
            changed(world, all, move |e: &mut Everything| e.target = target)
        };
        assert_ne!(target(&mut world, Some(other)), start, "a target");
        let dead_target = target(&mut world, Some(dead));
        assert_ne!(dead_target, start, "a dead target, which isn't none");
        assert_eq!(
            target(&mut world, Some(stale)),
            dead_target,
            "a target whose slot was taken again"
        );

        let angle = |world: &mut World, bits: u32| {
            changed(world, all, move |e: &mut Everything| {
                e.angle = f32::from_bits(bits)
            })
        };
        let weight = |world: &mut World, bits: u64| {
            changed(world, all, move |e: &mut Everything| {
                e.weight = f64::from_bits(bits)
            })
        };
        let nans = [0x7fc0_0000, 0xffc0_0000, 0x7f80_0001, 0xffc1_2345]
            .map(|bits| angle(&mut world, bits));
        assert!(nans.iter().all(|&nan| nan == nans[0]), "f32 NaNs");
        let nans = [
            0x7ff8_0000_0000_0000,
            0xfff8_0000_0000_0000,
            0x7ff0_0000_0000_0001,
            0xfff8_1234_5678_9abc,
        ]
        .map(|bits| weight(&mut world, bits));
        assert!(nans.iter().all(|&nan| nan == nans[0]), "f64 NaNs");

        let moved = |world: &mut World, to: Neighbors| {
            changed(world, neighbors, move |n: &mut Neighbors| *n = to)
        };
        let text = |text: &str| text.to_owned();
        let pairs = [
            (
                Neighbors {
                    options: [Some(0), None],
                    ..Neighbors::default()
                },
                Neighbors {
                    options: [None, Some(0)],
                    ..Neighbors::default()
                },
            ),
            (
                Neighbors {
                    lists: [vec![1], vec![2, 3]],
                    ..Neighbors::default()
                },
                Neighbors {
                    lists: [vec![1, 2], vec![3]],
                    ..Neighbors::default()
                },
            ),
            (
                Neighbors {
                    texts: [text(""), text("a")],
                    ..Neighbors::default()
                },
                Neighbors {
                    texts: [text("a"), text("")],
                    ..Neighbors::default()
                },
            ),
        ];
        for (one, other) in pairs {
            assert_ne!(moved(&mut world, one), moved(&mut world, other));
        }

        // On an entity of the same ID.
        let spawned = |spawn: fn(&mut World) -> Entity| {
            let mut world = World::seeded(3);
            spawn(&mut world);
            world.hash().content
        };
        let left = spawned(|world| world.spawn(Left(1)));
        assert_ne!(left, spawned(|world| world.spawn(Right(1))), "another type");
    }

    /// Panics unless `world`'s kept hash is the hash computed afresh.
    fn kept_is_afresh(world: &World, what: &str) -> WorldHash {
        let kept = world.hash();
        assert_eq!(kept, world.hash_afresh(None), "{what}");
        kept
    }

    /// A random change outside a log: spawns and despawns that free slots and leave references
    /// dead, parents set, columns changed whole by a query, rows changed one by one or a few by a
    /// query, and rows moved between tables.
    fn shake(world: &mut World, rng: &mut Rng) {
        let living: Vec<Entity> = world.entities(None).expect("every entity").collect();
        let pick = |rng: &mut Rng| living[rng.below(living.len())];
        match rng.below(8) {
            0 => {
                for n in 0..rng.below(90) {
                    let at = Transform::from_translation(DVec3::splat(n as f64));
                    world.spawn((at, Sprite::default()));
                }
            }
            1 if !living.is_empty() => {
                for _ in 0..rng.below(40) {
                    let entity = pick(rng);
                    if world.contains(entity) {
                        world.despawn(entity).expect("alive");
                    }
                }
            }
            2 if living.len() > 1 => {
                let (child, parent) = (pick(rng), pick(rng));
                let parent = (rng.below(4) != 0).then_some(parent);
                // A cycle is refused, changing nothing.
                let _ = world.set_parent(child, parent);
            }
            3 => world
                .query_mut::<&mut Transform>()
                .for_each(|at| at.translation.y += 1.0),
            4 if !living.is_empty() => {
                for _ in 0..rng.below(10) {
                    if let Some(at) = world.get_mut::<Transform>(pick(rng)) {
                        at.scale.x += 0.5;
                    }
                }
            }
            5 if !living.is_empty() => {
                let entity = pick(rng);
                if world.get::<Sealed>(entity).is_some() {
                    world.remove::<Sealed>(entity).expect("alive");
                } else {
                    world.insert(entity, Sealed(3)).expect("alive");
                }
            }
            6 if !living.is_empty() => {
                let target = (rng.below(3) != 0).then(|| pick(rng));
                world.spawn(Everything {
                    target,
                    ..everything()
                });
            }
            7 => {
                let every = 1 + rng.below(90);
                let rows = world.query_mut::<crate::ecs::Mut<Transform>>().enumerate();
                for (n, mut at) in rows {
                    if n % every == 0 {
                        at.translation.z += 1.0;
                    }
                }
            }
            _ => {}
        }
    }

    /// The kept hash equals one computed afresh, however the world changed since its last hash.
    ///
    /// Random steps edit through a log, spawn and despawn hundreds of rows across blocks, set
    /// parents, and change columns whole and rows alone. The world is hashed after some steps,
    /// copied, restored and rewound. A copy, a restore and a rewind hash like the world.
    #[test]
    fn the_kept_hash_is_the_hash_computed_afresh() {
        let Fixture { mut world, .. } = fixture();
        let mut log = Log::default();
        let mut rng = Rng(11);
        for n in 0..200 {
            world.spawn((Transform::from_translation(DVec3::splat(f64::from(n))),));
        }
        kept_is_afresh(&world, "spawned");
        let mut copies: Vec<World> = Vec::new();
        for step in 0..1500 {
            if rng.below(3) == 0 {
                let operation = random(&world, &mut rng, step);
                let _ = log.apply(&mut world, operation);
            } else {
                shake(&mut world, &mut rng);
            }
            match rng.below(12) {
                0..=3 => {
                    kept_is_afresh(&world, &format!("step {step}"));
                }
                4 => copies.push(world.clone()),
                5 if !copies.is_empty() => {
                    let copy = copies.swap_remove(rng.below(copies.len()));
                    // Computed afresh, so the copy's kept hash is behind as the world takes it.
                    let hash = copy.hash_afresh(None);
                    if rng.below(2) == 0 {
                        world.clone_from(&copy);
                        log = Log::default();
                    } else {
                        world.rewind(&copy);
                    }
                    assert_eq!(kept_is_afresh(&world, &format!("restored at {step}")), hash);
                    assert_eq!(kept_is_afresh(&copy, &format!("a copy at {step}")), hash);
                    // Changes after a rewind are told from its marks.
                    shake(&mut world, &mut rng);
                    kept_is_afresh(&world, &format!("changed after {step}'s restore"));
                }
                _ => {}
            }
        }
        let last = kept_is_afresh(&world, "the end");
        assert_eq!(world.clone().hash(), last, "a copy");
    }

    /// A despawn changes the kept terms that read the entity's ID.
    #[test]
    fn a_despawn_changes_the_terms_that_named_the_entity() {
        let Fixture {
            mut world, e, f, ..
        } = fixture();
        let target = world.get::<Everything>(f).and_then(|all| all.target);
        assert_eq!(target, Some(e));
        let before = kept_is_afresh(&world, "before");
        world.despawn(e).expect("alive");
        let after = kept_is_afresh(&world, "after");
        assert_ne!(before.content, after.content);
    }

    /// Entities named by others' fields: one, or many.
    #[derive(Clone, Default, crate::Component)]
    struct Names {
        one: Option<Entity>,
        many: Vec<Entity>,
    }

    /// Deaths and returns between hashes change the kept terms that read the entities, whether a
    /// row reads one entity or more than a row's slots note, and past the deaths noted between
    /// hashes.
    #[test]
    fn deaths_change_the_kept_terms_that_read_them_alone_or_among_many() {
        let mut world = World::seeded(5);
        let mut log = Log::default();
        let named: Vec<Entity> = (0..300).map(|_| world.spawn(Left(1))).collect();
        for (n, &one) in named.iter().enumerate() {
            let many = named.iter().copied().skip(n).step_by(7).take(6).collect();
            world.spawn(Names {
                one: Some(one),
                many: if n % 3 == 0 { many } else { Vec::new() },
            });
        }
        kept_is_afresh(&world, "spawned");
        let mut rng = Rng(3);
        for round in 0..40 {
            for _ in 0..rng.below(6) {
                let entity = named[rng.below(named.len())];
                if world.contains(entity) {
                    let id = world.id(entity).expect("alive");
                    let delete = crate::ecs::Operation::Delete { entity: id };
                    let _ = log.apply(&mut world, delete);
                }
            }
            if rng.below(3) == 0 {
                // An undone delete brings the entity back under its handle.
                let _ = log.undo(&mut world);
            }
            kept_is_afresh(&world, &format!("round {round}"));
        }
        // More deaths than a hash notes.
        let many: Vec<Entity> = (0..MOST_LIVED + 10).map(|_| world.spawn(Left(2))).collect();
        world.spawn(Names {
            one: many.last().copied(),
            many: Vec::new(),
        });
        kept_is_afresh(&world, "spawned many");
        for &entity in &many {
            world.despawn(entity).expect("alive");
        }
        kept_is_afresh(&world, "past the deaths noted");
    }

    /// `Entity::DEAD` before a live reference leaves the live reference noted for despawns.
    #[test]
    fn dead_entity_before_live_reference_invalidates_on_despawn() {
        let mut world = World::seeded(7);
        let live = world.spawn(Left(1));
        world.spawn(Names {
            one: Some(Entity::DEAD),
            many: vec![Entity::DEAD, live],
        });
        let before = kept_is_afresh(&world, "before despawn");
        world.despawn(live).expect("alive");
        let after = kept_is_afresh(&world, "after despawn");
        assert_eq!(after, world.clone().hash(), "matches a fresh world's hash");
        assert_ne!(before.content, after.content);
    }

    /// Assets that name a texture otherwise change the kept terms that read its name.
    #[test]
    fn renamed_assets_change_the_terms_that_name_them() {
        let Fixture { mut world, a, .. } = fixture();
        let texture = world.get::<Sprite>(a).and_then(|sprite| sprite.texture);
        let texture = texture.expect("a texture");
        let before = kept_is_afresh(&world, "before");
        let mut renamed = crate::registry::Assets::default();
        renamed.add_texture(texture, "own.png".into(), "5f3c9a1e07b2d846".into());
        *world.assets_mut() = renamed;
        let after = kept_is_afresh(&world, "after");
        assert_ne!(before.content, after.content);
    }

    /// A parent's children, in order, change the layout through the parent's term.
    #[test]
    fn children_change_the_layout_through_their_parents() {
        let Fixture {
            mut world, a, b, c, ..
        } = fixture();
        let start = kept_is_afresh(&world, "start");
        world.set_parent(b, None).expect("no cycle");
        let unparented = kept_is_afresh(&world, "b unparented");
        assert_ne!(start.layout, unparented.layout);
        world.set_parent(b, Some(a)).expect("no cycle");
        let last = kept_is_afresh(&world, "b a's last child");
        assert_ne!(last.layout, start.layout, "b moved after c");
        world.set_parent(c, None).expect("no cycle");
        world.set_parent(c, Some(a)).expect("no cycle");
        kept_is_afresh(&world, "c a's last child");
    }

    /// `BytesDigest` produces the same digest as `bytes_digest` across lengths and chunk sizes.
    #[test]
    fn streaming_bytes_digest_matches_bytes_digest() {
        let mut data = Vec::with_capacity(100);
        for len in 0..=100 {
            data.clear();
            for i in 0..len {
                data.push((i as u8).wrapping_mul(37).wrapping_add(13));
            }
            let expected = bytes_digest(&data);
            for chunk_size in 1..=19 {
                let mut digest = BytesDigest::new(len as u64);
                for chunk in data.chunks(chunk_size) {
                    digest.update(chunk);
                }
                assert_eq!(
                    digest.finish(),
                    expected,
                    "len={len}, chunk_size={chunk_size}"
                );
            }
            let mut digest = BytesDigest::new(len as u64);
            digest.update(&[]);
            for chunk in data.chunks(5) {
                digest.update(chunk);
                digest.update(&[]);
            }
            assert_eq!(digest.finish(), expected, "empty chunks, len={len}");
        }
    }
}
