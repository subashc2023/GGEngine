//! The engine's ECS:
//!
//! - entities, which are handles, and their components, data of any reflected type, kept in
//!   archetype tables (a table for each set of component types) and found by queries or by name;
//! - entities' persistent IDs;
//! - the hierarchy, in which parents carry their children along;
//! - scenes, the world's entities as text;
//! - operations, the authoring changes made to it, each with its inverse, and their log;
//! - snapshots, the world copied whole, which restore it;
//! - the world's hash, which two runs compare at each tick;
//! - what tells two worlds apart, field by field;
//! - resources, what a world holds beside its entities;
//! - the hooks the simulation's modules give their types, so the ECS names none of them.

mod authored;
mod budget;
mod by_name;
mod copies;
mod declared;
mod deferred;
mod diff;
mod events;
mod file;
mod gone;
mod hash;
mod hashed;
#[doc(hidden)]
pub mod hasher;
mod hierarchy;
mod hooks;
mod id;
mod log;
mod measure;
mod memory;
mod nodes;
mod ops;
mod packed;
mod prefab;
mod query;
mod query_cache;
mod resources;
pub(crate) mod scene;
mod snapshot;
mod table;

use std::any::TypeId;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::fmt;
use std::hash::{BuildHasher, RandomState};
use std::mem;
use std::num::NonZeroU32;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};

use gg_core::{Error, Result};

pub use budget::{Budget, MOST_LOADED};
pub use by_name::Entities;
#[cfg(feature = "dev")]
#[doc(hidden)]
pub use by_name::ScalarField;
pub use copies::PrefabCopies;
pub use declared::{Declared, Kind, Slot};
pub use deferred::Deferred;
pub use diff::Difference;
#[cfg(feature = "dev")]
pub use diff::SceneEdit;
pub use events::{Events, SENT_BYTES, field};
#[doc(hidden)]
pub use file::Opaque;
pub use gone::{Gone, Started};
#[cfg(any(test, feature = "testing"))]
pub use hash::measure as value_bytes;
pub use hash::{BytesDigest, Digest, WorldHash, bytes_digest, text_digest};
use hasher::Keyed;
use hierarchy::Links;
pub use hierarchy::{GlobalTransform, MAX_HIERARCHY_DEPTH, Parent};
pub use hooks::{Hooks, ReadOnly, Spawns};
pub use id::EntityId;
use id::IdStream;
#[cfg(all(any(test, feature = "testing"), feature = "dev"))]
pub use id::unlinked;
#[cfg(any(test, feature = "testing"))]
pub use id::{check_ids, linked};
pub use id::{mix64, splitmix64};
pub use log::Log;
#[cfg(feature = "dev")]
#[doc(hidden)]
pub use log::{RestoredLogs, SavedLogs};
pub use measure::{ENTITY_BYTES, FIELD_BYTES, Measured, VALUE_BYTES, declaring_bytes, text_bytes};
#[cfg(any(test, feature = "testing"))]
pub use measure::{instances_loaded, makes_and_walks};
pub use memory::{Memory, TableMemory, map_bytes};
pub use nodes::node_id;
#[doc(hidden)]
pub use ops::Angle;
pub(crate) use ops::Inverse;
pub use ops::Operation;
#[cfg(all(any(test, feature = "testing"), feature = "dev"))]
pub use prefab::Overrides;
pub use query::{Mut, Query, QueryIter, QueryIterMut, ReadOnlyQuery, RowMut, Without};
use query_cache::{CachedTables, DenseCursor, QueryCache, QueryKey, SPARSE_CAP, TableBits};
use resources::Resources;
pub use resources::{Measure, Resource, Saved};
#[cfg(feature = "dev")]
pub(crate) use scene::save_cell_roots;
#[cfg(feature = "dev")]
#[doc(hidden)]
pub use scene::{Cut, cells_folders, write_scenes};
pub use scene::{
    MAX_DEPTH, MOST_SCENE, Parsed, SceneName, check_scene_save, float, quote, read_scene,
    scene_text, write_scene,
};
use table::{AnyColumn, Components, Row};
pub use table::{ComponentId, RUN, Table, marked_since};

use crate::Transform;
use crate::codes;
use crate::reflect::Reflect;
use crate::registry::Assets;

/// Data an entity can have: a struct or enum with `#[derive(Clone, Component)]`.
///
/// The derive also implements [`Writable`], and [`Reflect`] so tools reach the type by name.
/// `Clone` lets snapshots copy the world. `Send + Sync` lets
/// [`par_for_each`](QueryIterMut::par_for_each) hand rows to job threads. A type registers when an
/// entity first has one, or through [`World::register`].
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a component",
    note = "a type becomes one with `#[derive(Clone, gg_engine::Component)]`"
)]
pub trait Component: Reflect + Clone {
    /// What a scene builds its component on, to supply what's opaque.
    ///
    /// An opaque field is one marked `#[reflect(opaque)]`, which scenes leave out. The scene
    /// builds on the base with [`with_value`](Reflect::with_value). `None`, the derive's, makes
    /// the scene use [`from_value`](Reflect::from_value) instead. That fails on an opaque field,
    /// so a type with one implements `Component` by hand to load.
    fn base() -> Option<Self> {
        None
    }

    /// Its exclusive field, if any: a `bool` field of a struct with named fields that
    /// [`Operation`]s keep true on at most one entity.
    ///
    /// `Camera`'s `primary` is one.
    ///
    /// - An operation that makes it true on an entity (a create, an add, a set or a prefab's
    ///   entities) makes it false on every other. Undoing restores them, as one edit.
    /// - An undo or redo that makes it true again, like a delete undone, makes it false on each
    ///   entity made true since, and back.
    /// - A scene, prefab or cell that loads holding it true makes it false on the world's others
    ///   too.
    ///
    /// Code setting it, and a scene holding it true on several entities, may leave several true.
    /// `None`, the derive's.
    fn exclusive() -> Option<&'static str> {
        None
    }

    /// Its fields that a delete clears: `Option<Entity>` fields of a struct with named fields.
    ///
    /// A [`Log`]'s delete of an entity, or of what's under it, first sets each such field to
    /// `None` on every surviving entity whose field names a deleted one. That is part of the same
    /// edit. The undo sets the field to the entity remade under the named one's ID, like a scene
    /// file's relink of an instance. So a component that holds two entities together, such as a
    /// joint's bodies, never names one gone. A scene couldn't save a component that did
    /// (`ecs.no_entity`). Empty, the derive's.
    fn cleared() -> &'static [&'static str] {
        &[]
    }

    /// What a snapshot file keeps of a component whose type is opaque as a whole, such as
    /// [`MeshDraw`](gg_renderer::MeshDraw).
    ///
    /// It's a line of text that [`load_opaque`](Self::load_opaque) reads back. The reading run's
    /// layers must add the same assets in the same order, except for game draws the engine remaps.
    /// `None`, the derive's, keeps nothing, so a restart leaves the component out.
    fn save_opaque(&self) -> Option<String> {
        None
    }

    /// Makes a component from `text`, which [`save_opaque`](Self::save_opaque) gave.
    ///
    /// The text may come from another run, such as a lockstep host's or a server's world. A load
    /// of such a world charges its budget before this runs, and keeps only part of the charge:
    ///
    /// - 64 bytes for each byte of `text`, for what this builds on the way, given back once its
    ///   row is built. Build no more.
    /// - `text`'s length, for what the component holds on the heap, kept while it's in the world.
    ///   Hold no more.
    ///
    /// Fails with `snapshot.opaque` by default, for a type that keeps nothing. Otherwise fails as
    /// the type says for text it doesn't take.
    fn load_opaque(_text: &str) -> Result<Self> {
        Err(Error::new(
            codes::SNAPSHOT_OPAQUE,
            "its type keeps nothing opaque in snapshots",
        ))
    }

    /// The bytes it holds on the heap, such as a list's room, for [`World::memory`].
    ///
    /// 0, the derive's, leaves them out of the count. A belt counts its items.
    fn heap_bytes(&self) -> usize {
        0
    }

    /// The most bytes the engine makes of it beside its fields, read from its fields and from
    /// `world`'s assets. The world's measure counts them, which holds what mods add to the world
    /// (docs/LUAU.md's sandbox). 0, the derive's.
    ///
    /// - A sand grid counts the cells its size calls for that a step has yet to make, and a belt
    ///   the room it keeps for items.
    /// - A map's generator counts the map its size calls for, a bullet emitter the bullets it keeps
    ///   flying, and a horde's spawner its most swarmers ([`spawns`](Self::spawns)).
    /// - The measure reads it only for a type whose [`makes`](Self::makes) says so, row by row.
    /// - A script's write of a number counts what it adds to them. A script's text counts only
    ///   itself, so they mustn't grow as a text grows: sand's shrink as its cells grow.
    /// - It reads only fields a tween can't ease: integers, text and handles, never a float or a
    ///   vector. A tween writes as the world steps, past the count.
    /// - A mod's write of a number calls it twice, so it must be cheap.
    fn made_bytes(&self, _world: &World) -> u64 {
        0
    }

    /// Whether [`made_bytes`](Self::made_bytes) may count more than 0. False, the derive's.
    fn makes() -> bool {
        false
    }

    /// The bytes the engine keeps outside the world for each row of it, such as what the physics
    /// engine keeps for a body. The world's measure counts them in the row's size. 0, the
    /// derive's.
    fn kept_bytes() -> u64 {
        0
    }

    /// What it spawns of a prefab as the world steps ([`Spawns`]). Nothing, the derive's.
    ///
    /// A prefab's part that spawns measures its content alone, and what it spawns by what the
    /// prefab reaches (`World::spawned_bytes`). So its [`made_bytes`](Self::made_bytes) counts
    /// only what it spawns.
    fn spawns(&self) -> Spawns {
        Spawns::Nothing
    }

    /// Why the engine keeps its values, if it does ([`ReadOnly`]). `None`, the derive's.
    fn read_only() -> Option<ReadOnly> {
        None
    }

    /// What its module does beside the ECS as a world saves, loads or clears ([`Hooks`]). A world
    /// the type registers in keeps them. `None`, the derive's.
    fn hooks() -> Option<&'static Hooks> {
        None
    }
}

/// A component code may spawn, insert, remove and edit.
///
/// That is through [`World::spawn`], [`World::insert`], [`World::remove`], [`World::get_mut`], and
/// `&mut T` and [`Mut<T>`] in [`World::query_mut`]. The derive implements it, and a hand-written
/// component implements it beside `Component`. Every engine component is one except [`Parent`].
/// The world keeps `Parent` so the hierarchy stays whole: only [`World::set_parent`] changes it.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a component that code changes",
    note = "a type becomes one with `#[derive(Clone, gg_engine::Component)]`, or with \
            `impl gg_engine::ecs::Writable` beside its own `impl Component`; the world keeps \
            `Parent`, which `World::set_parent` changes"
)]
pub trait Writable: Component {}

/// Makes a struct or enum a [`Component`] and [`Writable`].
pub use gg_macros::Component;

/// What an entity is spawned with: a [`Writable`] component, or a tuple of up to 8 of different
/// types.
#[diagnostic::on_unimplemented(
    message = "`{Self}` isn't a bundle of components",
    note = "`World::spawn` takes a component, a type that derives `gg_engine::Component`, or \
            a tuple of up to 8 of different types; `World::insert` takes one; the world keeps \
            `Parent`, which `World::set_parent` gives"
)]
pub trait Bundle: seal::Bundle {}

/// A handle to an entity.
///
/// It never names another entity once despawned, unless its world is restored from a snapshot taken
/// before the spawn. It prints as slot and generation, such as `7v2`. It's the world's own: files,
/// tools and diagnostics use the [`EntityId`].
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Entity {
    /// Its slot.
    index: u32,
    /// Which use of the slot it is.
    generation: NonZeroU32,
}

impl Entity {
    /// Names no entity in any world, for one dead where it's read. Its slot is the hierarchy's
    /// "none", which no entity takes.
    #[doc(hidden)]
    pub const DEAD: Self = Self {
        index: u32::MAX,
        generation: NonZeroU32::MIN,
    };

    /// Its slot as an index. No other living entity has it.
    #[doc(hidden)]
    pub fn slot(self) -> usize {
        self.index as usize
    }

    /// As a script holds it: slot in the low 32 bits, generation (never 0) in the high 32.
    #[doc(hidden)]
    pub fn to_bits(self) -> u64 {
        u64::from(self.generation.get()) << 32 | u64::from(self.index)
    }

    /// The entity whose [`to_bits`](Self::to_bits) are `bits`; `None` if no entity's are.
    #[doc(hidden)]
    pub fn from_bits(bits: u64) -> Option<Self> {
        Some(Self {
            index: bits as u32,
            generation: NonZeroU32::new((bits >> 32) as u32)?,
        })
    }
}

impl fmt::Display for Entity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}v{}", self.index, self.generation)
    }
}

impl fmt::Debug for Entity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(self, f)
    }
}

/// Entities and their components.
///
/// Each set of component types has a table. Its rows are the entities with exactly those types, in
/// the order they joined. Its columns are each type's values. Despawning an entity, or giving or
/// taking a component, moves the table's last row into its place. So query order follows from the
/// changes made and is the same every time. But a game shouldn't depend on it: order anything
/// (such as what's drawn over what) by component values or entity IDs.
///
/// A copy of the world is a snapshot. [`clone`](Clone::clone) takes one, and
/// [`clone_from`](Clone::clone_from) restores the world from one, or takes one into a copy kept
/// from before. A copy holds all of the world:
///
/// - each slot under its generation, the free ones in the order they're taken, and those kept for
///   entities a [`Log`] can put back, with their IDs;
/// - each entity under its handle and ID, in its table and row, with its parent, children and
///   last interpolation reset;
/// - the tables in the order made (a restore cuts those made since);
/// - the ID stream, the component types, and the [`Resource`]s.
///
/// So a restored world goes on like the original did. Given the same changes, it spawns the same
/// handles with the same IDs, and its queries find the same order. But it's another world. Drawing
/// sorts its rows again and doesn't interpolate into it from the world before. The world refuses
/// what undoes an operation applied before. So the slots kept when the snapshot was taken stay
/// vacant, with their IDs, until [`clear`](Self::clear) or [`replace_scene`](Self::replace_scene)
/// frees them.
///
/// A snapshot taken or restored again copies into the memory the world holds. Its larger tables'
/// columns, its resources and its entities' records copy beside each other on the job system's
/// threads. That allocates nothing while the tables, component types and world size stay as they
/// were, once each value's room has grown to what it holds.
///
/// This holds for components and resources whose `clone_from` copies into their own memory. A
/// derived `Clone` allocates every heap field again, so a component holding a `String` or a `Vec`
/// writes its own `clone_from`, copying each field into its own.
///
/// ```
/// # extern crate gg_world as gg_engine;
/// use gg_engine::{Transform, World};
///
/// let mut world = World::default();
/// let entity = world.spawn(Transform::IDENTITY);
/// let id = world.id(entity);
/// let snapshot = world.clone();
/// world.despawn(entity)?;
/// world.clone_from(&snapshot);
/// assert_eq!(world.id(entity), id);
/// # Ok::<(), gg_core::Error>(())
/// ```
pub struct World {
    /// Each slot's generation, and where its entity is if it's alive.
    meta: Vec<Meta>,
    /// The slots free for new entities, the last freed taken first.
    free: Vec<u32>,
    /// Each slot's persistent ID. It's kept beside `Meta`, which every handle lookup reads, so
    /// `Meta` stays small. Read through [`World::id`], which checks the handle. `None` while the
    /// slot is free, vacant or retired.
    entity_ids: Vec<Option<EntityId>>,
    /// Each slot's entity's last [`reset_interpolation`](World::reset_interpolation), as the
    /// count of resets it made; 0 if none. It's beside `Meta` like the IDs, because only drawing
    /// and followers read it. Neither it nor the counts are hashed, saved or recorded.
    ///
    /// It reaches only as far as the last slot reset: a slot past it reads 0. So a world whose
    /// entities never jump keeps none.
    resets: Vec<u64>,
    /// How many interpolation resets there have been. It numbers each reset.
    reset_count: u64,
    /// How many there had been as the latest tick began, so a tick's systems see only its own.
    tick_resets: u64,
    /// Each living entity by ID, looked up and never iterated. Its hasher is keyed at random, so
    /// IDs from files can't be chosen to collide.
    by_id: HashMap<EntityId, Entity, Keyed>,
    /// The room `by_id` got when it last grew. Removals' leftover entries hide it from `capacity`.
    /// [`find_by_id`](Self::find_by_id) keeps it at most half full.
    id_room: usize,
    /// How many vacant slots keep each ID. These are IDs of entities a delete took. No draw gives
    /// them to another entity while an undo can give them back. Looked up, never iterated, hashed
    /// like `by_id`.
    kept: HashMap<EntityId, u32, Keyed>,
    stream: IdStream,
    /// Which world this is among the process's worlds.
    ///
    /// So what's kept per world (drawing's order, a pass of scripts' entity list, undo entries)
    /// never passes for another's, like when a game replaces its world. A copy takes another
    /// serial. So does a world restored, cleared, renewed or given a scene's entities.
    serial: u64,
    /// How many times entities' rows have changed (spawned, despawned, moved to other tables).
    /// Drawing keeps its sorted order while this and `serial` stay.
    version: u64,
    /// What each table marks changed rows with (see [`Changed`](table::Changed)).
    ///
    /// The engine moves it on (see [`advance`](crate::WorldInternal::advance)), and so does each
    /// hash. So drawing finds what changed since it last drew, a server finds what changed since a
    /// client's state, and a hash finds what changed since the last. Neither it nor the marks are
    /// hashed, saved or recorded.
    change_tick: Ticks,
    /// How many times an entity died or came back under its handle. A kept hash term that read an
    /// entity's ID may read 0 now, or the ID again. Not hashed, saved or recorded.
    lives: u64,
    /// Per-slot change tick of the last spawn, return or departure, indexed by `slot`.
    slot_lived: Vec<u64>,
    /// Latest change tick at which any slot in each 64-slot block spawned, came back or left.
    life_runs: Vec<u64>,
    /// Latest change tick at which any entity spawned, came back or left.
    life_tick: u64,
    /// Last change to slots other than a spawn, return or departure: a move between tables,
    /// a change of parent or a vacant slot freed by a log. Drawing checks both worlds' marks.
    meta_tick: u64,
    /// What the world's hash keeps beside its tables' ([`hash::Hashes`]).
    hashes: Mutex<hash::Hashes>,
    /// How many ticks have begun on it ([`begin_tick`](crate::WorldInternal::begin_tick)),
    /// counting a copy's from its source's.
    ///
    /// A log appends to an edit only while no tick has begun since ([`Log::append`]). It only
    /// grows, like `change_tick`, and nothing hashes, saves or records it.
    ticks_begun: u64,
    /// The tables in the order made, which is the order queries search them.
    tables: Vec<Table>,
    /// Each table by sorted component types. Looked up, never iterated, so its random order never
    /// shows.
    by_signature: HashMap<Box<[ComponentId]>, u32, Keyed>,
    /// Ascending table indices holding each [`ComponentId`], indexed by `id.0`.
    by_component: Vec<Vec<u32>>,
    /// Two-level bitset of non-empty tables in `tables`.
    non_empty: TableBits,
    /// Total number of columns summed across all tables in `tables`.
    total_table_columns: u64,
    /// Generation identifying the exact ordered sequence of table signatures, or `0` when empty.
    tables_shape: u64,
    /// Two-level bitset of tables holding any allocated room (`base_room_bytes > 0 || hashed_room_bytes > 0`).
    room_tables: TableBits,
    /// Sum of [`Table::base_room_bytes`] across all tables in `tables`.
    table_room_bytes: u64,
    /// Sum of [`Table::hashed_room_bytes`] across all tables in `tables`.
    pub(super) hashed_room_bytes: AtomicU64,
    /// Living row count per [`ComponentId`], indexed by `id.0`.
    rows_per_component: Vec<u64>,
    /// Deterministic write counter per [`ComponentId`], indexed by `id.0`.
    component_writes: Vec<u64>,
    /// Count of non-empty log releases (`let_go`) on this world.
    author_releases: u64,
    /// Cached matching tables per query key, incrementally updated when new tables are created.
    query_cache: RwLock<QueryCache>,
    components: Components,
    /// The component types of the table an entity moves to.
    scratch: Vec<ComponentId>,
    /// Lists of entities kept for their memory, for what lists entities while changing the world
    /// (a model spawning, a pass of scripts). There are as many as were ever taken at once,
    /// because a pass of scripts run within another takes its own.
    lists: Vec<Vec<Entity>>,
    /// The edits queued while entities were borrowed. It's empty as each tick ends, so nothing
    /// hashes, saves or copies it.
    deferred: Deferred,
    resources: Resources,
    /// Names the textures its components show, where they cross into text. It's the context's,
    /// shared with copies. The context gives it again after each layer's tick.
    assets: Arc<Assets>,
    /// Cached parsed prefab templates, shared across copies and invalidated by asset or component
    /// revisions.
    templates: Arc<Mutex<scene::TemplateCache>>,
}

/// The world's change tick, from 1 on.
///
/// It's atomic because [`World::hash`], which reads the world shared, moves it on too. It only
/// grows, so a later mark is always past an earlier one.
#[derive(Debug)]
struct Ticks(AtomicU64);

impl Ticks {
    fn new(tick: u64) -> Self {
        Self(AtomicU64::new(tick))
    }

    fn now(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn advance(&mut self) {
        *self.0.get_mut() += 1;
    }

    /// Moves on to at least `tick`.
    fn reach(&mut self, tick: u64) {
        let now = self.0.get_mut();
        *now = (*now).max(tick);
    }

    /// Moves on, and returns the tick before: marks made since are past it.
    fn take(&self) -> u64 {
        self.0.fetch_add(1, Ordering::Relaxed)
    }
}

impl Clone for Ticks {
    fn clone(&self) -> Self {
        Self::new(self.now())
    }
}

impl Default for World {
    /// An empty world with [`Parent`] registered.
    ///
    /// So tools find `Parent`, `set_field` refuses it by name in any world, and no game's type
    /// takes its name. The world's IDs come from a randomly seeded stream, so each world's IDs are
    /// its own.
    fn default() -> Self {
        // std seeds its hashers' keys from the OS's randomness once a thread, and steps them for
        // each `RandomState`. So each world gets another seed.
        Self::seeded(RandomState::new().hash_one(()))
    }
}

fn hash_cache(hashes: hash::Hashes) -> Mutex<hash::Hashes> {
    let cache = Mutex::new(hashes);
    // On macOS the first lock allocates. Rollback can reuse a snapshot as a destination for
    // many ticks before it first locks the cache to copy from that snapshot.
    #[cfg(target_vendor = "apple")]
    drop(cache.lock().expect("a new hash cache"));
    cache
}

/// How many worlds the process has made. It numbers each world.
static WORLDS: AtomicU64 = AtomicU64::new(0);

/// Monotonic non-zero counter for [`World::tables_shape`].
static TABLE_SHAPES: AtomicU64 = AtomicU64::new(1);

/// A serial no other world has had: for a world made, copied, restored, cleared, renewed or
/// replaced, and for [`Components::revision`].
///
/// [`Components::revision`]: table::Components::revision
pub(crate) fn next_serial() -> u64 {
    WORLDS.fetch_add(1, Ordering::Relaxed)
}

/// Returns a fresh non-zero generation for [`World::tables_shape`].
pub(super) fn next_tables_shape() -> u64 {
    TABLE_SHAPES.fetch_add(1, Ordering::Relaxed)
}

#[inline]
pub(super) fn add_rows(counts: &mut Vec<u64>, id: ComponentId, count: u64) {
    let at = id.0 as usize;
    if counts.len() <= at {
        counts.resize(at + 1, 0);
    }
    counts[at] += count;
}

#[inline]
pub(super) fn sub_rows(counts: &mut [u64], id: ComponentId, count: u64) {
    let at = id.0 as usize;
    debug_assert!(counts[at] >= count);
    counts[at] -= count;
}

#[inline]
pub(super) fn bump_write(writes: &mut Vec<u64>, id: ComponentId) {
    let at = id.0 as usize;
    if writes.len() <= at {
        writes.resize(at + 1, 0);
    }
    writes[at] = writes[at].wrapping_add(1);
}

/// Returns the resulting `meta` length after allocating `count` slots, or `None` if it would
/// exceed `u32::MAX` (leaving index `u32::MAX` reserved for [`Entity::DEAD`] and hierarchy links).
fn checked_slot_end(meta_len: usize, free_len: usize, count: usize) -> Option<usize> {
    let fresh = count.saturating_sub(free_len);
    meta_len
        .checked_add(fresh)
        .filter(|&end| end <= u32::MAX as usize)
}

/// A slot of the world's entities: its generation, its entity's row and its links.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)]
pub struct Meta {
    generation: NonZeroU32,
    /// `None` while the slot is free, vacant or retired. A vacant slot is kept for an entity a
    /// delete took, which the delete's inverse puts back.
    location: Option<Location>,
    /// Its entity's parent and children; a free slot has none.
    links: Links,
}

#[derive(Clone, Copy, Debug, PartialEq)]
/// Where an entity's row is: its table's index in [`World::tables`], and the row in it.
#[doc(hidden)]
pub struct Location {
    pub table: u32,
    pub row: u32,
}

/// The most components a bundle has.
const MOST: usize = 8;

/// Ticks from one trim of the tables' room to the next
/// ([`World::begin_tick`](crate::WorldInternal::begin_tick)).
const TRIMMED: u64 = 8;

/// The bytes of room the tables' rows keep together past which a trim gives room back: 64 MiB, a
/// sixteenth of what a mod's scripts fill the world to.
const TRIM_ROOM: usize = 64 << 20;

impl World {
    /// An empty world like [`World::default`], with IDs drawn from `seed`.
    #[doc(hidden)]
    pub fn seeded(seed: u64) -> Self {
        let mut components = Components::default();
        components
            .register::<Parent>()
            .expect("the world's own component describes itself");
        Self {
            meta: Vec::new(),
            free: Vec::new(),
            entity_ids: Vec::new(),
            resets: Vec::new(),
            reset_count: 0,
            tick_resets: 0,
            by_id: HashMap::default(),
            id_room: 0,
            kept: HashMap::default(),
            stream: IdStream::new(seed),
            serial: next_serial(),
            version: 0,
            change_tick: Ticks::new(1),
            lives: 0,
            slot_lived: Vec::new(),
            life_runs: Vec::new(),
            life_tick: 0,
            meta_tick: 0,
            hashes: hash_cache(hash::Hashes::default()),
            ticks_begun: 0,
            tables: Vec::new(),
            by_signature: HashMap::default(),
            by_component: Vec::new(),
            non_empty: TableBits::default(),
            total_table_columns: 0,
            tables_shape: 0,
            room_tables: TableBits::default(),
            table_room_bytes: 0,
            hashed_room_bytes: AtomicU64::new(0),
            rows_per_component: Vec::new(),
            component_writes: Vec::new(),
            author_releases: 0,
            query_cache: RwLock::default(),
            components,
            scratch: Vec::new(),
            lists: Vec::new(),
            deferred: Deferred::default(),
            resources: Resources::default(),
            assets: Arc::default(),
            templates: Arc::default(),
        }
    }

    /// The assets that the world's handles name.
    #[doc(hidden)]
    pub fn assets(&self) -> &Assets {
        &self.assets
    }

    /// [`assets`](Self::assets), as the context's worlds and copies share them.
    #[doc(hidden)]
    pub fn shared_assets(&self) -> &Arc<Assets> {
        &self.assets
    }

    /// Makes an entity with `components`.
    ///
    /// # Panics
    ///
    /// - If `components` has a type twice: an entity has one of each.
    /// - If a type fails to [`register`](Self::register).
    pub fn spawn<B: Bundle>(&mut self, components: B) -> Entity {
        self.spawn_as(None, components)
    }

    /// Makes an entity for each bundle in `bundles` and returns their handles in order.
    ///
    /// Produces the same handles, IDs, table rows and world state as calling [`spawn`](Self::spawn)
    /// in a loop, without per-entity archetype lookups, downcasts or metadata resizes.
    ///
    /// # Panics
    ///
    /// - If `B` has a component type twice: an entity has one of each (checked even when `bundles`
    ///   is empty).
    /// - If a component type fails to [`register`](Self::register) when `bundles` is non-empty.
    pub fn spawn_batch<B: Bundle>(&mut self, bundles: impl IntoIterator<Item = B>) -> Vec<Entity> {
        let mut type_ids = [TypeId::of::<()>(); MOST];
        let type_ids = &mut type_ids[..B::COUNT];
        B::type_ids(type_ids);
        for (i, id) in type_ids.iter().enumerate() {
            if type_ids[i + 1..].contains(id) {
                let mut ids = [ComponentId::default(); MOST];
                let ids = &mut ids[..B::COUNT];
                B::ids(&mut self.components, ids);
                let mut signature = [ComponentId::default(); MOST];
                let signature = &mut signature[..B::COUNT];
                signature.copy_from_slice(ids);
                signature.sort_unstable();
                let twice = signature
                    .windows(2)
                    .find(|pair| pair[0] == pair[1])
                    .expect("duplicate TypeId implies duplicate ComponentId");
                panic!(
                    "a bundle has `{}` twice, but an entity has one of each component",
                    self.components.name(twice[0])
                );
            }
        }
        let mut iter = bundles.into_iter();
        let Some(first) = iter.next() else {
            return Vec::new();
        };
        let mut ids = [ComponentId::default(); MOST];
        let ids = &mut ids[..B::COUNT];
        B::ids(&mut self.components, ids);
        let mut signature = [ComponentId::default(); MOST];
        let signature = &mut signature[..B::COUNT];
        signature.copy_from_slice(ids);
        signature.sort_unstable();
        let table = self.table(signature);
        let mut positions = [0usize; MOST];
        let positions = &mut positions[..B::COUNT];
        let old_len = {
            let into = &self.tables[table as usize];
            for (pos, &id) in positions.iter_mut().zip(ids.iter()) {
                *pos = into.position(id).expect("the table has the component");
            }
            into.entities().len()
        };
        let (meta_len, free_len) = (self.meta.len(), self.free.len());

        struct ColumnRollback<'a> {
            world: &'a mut World,
            table: usize,
            old_len: usize,
            armed: bool,
        }
        impl Drop for ColumnRollback<'_> {
            fn drop(&mut self) {
                if self.armed {
                    for column in self.world.tables[self.table].columns_mut() {
                        while column.len() > self.old_len {
                            column.pop();
                        }
                    }
                    self.world.sync_table_room(self.table);
                }
            }
        }

        let mut rollback = ColumnRollback {
            world: self,
            table: table as usize,
            old_len,
            armed: true,
        };
        let count = B::push_batch(
            first,
            iter,
            &mut rollback.world.tables[table as usize],
            positions,
        );
        assert!(
            checked_slot_end(meta_len, free_len, count).is_some(),
            "fewer than 2^32 - 1 entities"
        );
        rollback.armed = false;
        drop(rollback);

        let entities = self.take_slots_batch(count);
        self.reserve_by_id(count);
        let mut batch_sorted = true;
        let mut first_id = 0u64;
        let mut last_id = 0u64;
        let mut max_slot = 0usize;
        for (i, &entity) in entities.iter().enumerate() {
            let id = self.draw_id_reserved(entity, &[]);
            let raw = id.get();
            if i == 0 {
                first_id = raw;
            } else if raw <= last_id {
                batch_sorted = false;
            }
            last_id = raw;
            let slot = entity.index as usize;
            max_slot = max_slot.max(slot);
            self.entity_ids[slot] = Some(id);
            self.meta[slot].location = Some(Location {
                table,
                row: (old_len + i) as u32,
            });
        }
        let tick = self.change_tick.now();
        self.tables[table as usize].push_entities_batch(
            &entities,
            batch_sorted,
            first_id,
            last_id,
            tick,
        );
        self.non_empty.set(table as usize);
        self.sync_table_room(table as usize);
        self.note_rows_added(table as usize, count as u64);
        self.note_slot_life_batch(&entities, max_slot);
        self.version += count as u64;
        entities
    }

    /// Like [`spawn`](Self::spawn), with ID `id` if given, like a model's node's, else a drawn ID.
    /// No living entity has `id`.
    fn spawn_as<B: Bundle>(&mut self, id: Option<EntityId>, components: B) -> Entity {
        let mut ids = [ComponentId::default(); MOST];
        let ids = &mut ids[..B::COUNT];
        B::ids(&mut self.components, ids);
        let mut signature = [ComponentId::default(); MOST];
        let signature = &mut signature[..B::COUNT];
        signature.copy_from_slice(ids);
        signature.sort_unstable();
        if let Some(twice) = signature.windows(2).find(|pair| pair[0] == pair[1]) {
            panic!(
                "a bundle has `{}` twice, but an entity has one of each component",
                self.components.name(twice[0])
            );
        }
        let table = self.table(signature);
        let entity = self.take_slot();
        let id = match id {
            Some(id) => {
                let given = self.find_by_id(id, entity);
                assert!(
                    given.is_none(),
                    "a spawn gives ID {id}, which a living entity has"
                );
                id
            }
            None => self.draw_id(entity, &[]),
        };
        self.entity_ids[entity.index as usize] = Some(id);
        let into = &mut self.tables[table as usize];
        let row = into.entities().len() as u32;
        components.push(into, ids);
        into.push_entity(entity, id, self.change_tick.now());
        self.non_empty.set(table as usize);
        self.sync_table_room(table as usize);
        self.note_rows_added(table as usize, 1);
        self.meta[entity.index as usize].location = Some(Location { table, row });
        self.note_slot_life(entity.index);
        self.version += 1;
        entity
    }

    /// Draws an ID for `entity` from the stream, and finds `entity` by that ID from now on.
    ///
    /// A draw reseeds the stream and draws again if it meets:
    ///
    /// - a living entity's ID, like when the stream has walked into the run of the session that
    ///   saved a loaded scene;
    /// - an ID a delete keeps for its undo;
    /// - one of `given` (a duplicate's not-yet-placed copies).
    fn draw_id(&mut self, entity: Entity, given: &[EntityId]) -> EntityId {
        self.reserve_by_id(1);
        self.draw_id_reserved(entity, given)
    }

    /// Whether a log keeps `id` vacant, for an undo or redo that gives it back.
    #[doc(hidden)]
    pub fn keeps_id(&self, id: EntityId) -> bool {
        self.kept.contains_key(&id)
    }

    /// Whether a log keeps any ID vacant ([`keeps_id`](Self::keeps_id)).
    #[doc(hidden)]
    pub fn keeps_ids(&self) -> bool {
        !self.kept.is_empty()
    }

    /// Whether no draw may give `id`: a living entity has it, or a delete keeps it for its undo.
    fn reserved(&self, id: EntityId) -> bool {
        self.by_id.contains_key(&id) || self.kept.contains_key(&id)
    }

    /// Reserves slot and ID capacity for `count` entities about to be spawned.
    pub(super) fn reserve_slots(&mut self, count: usize) {
        let new_slots = count.saturating_sub(self.free.len());
        if new_slots > 0 {
            self.meta.reserve(new_slots);
            self.entity_ids.reserve(new_slots);
        }
        self.reserve_by_id(count);
    }

    /// An empty list in memory kept by [`keep_list`](Self::keep_list).
    ///
    /// It's for what lists entities while changing the world, such as
    /// [`Model::spawn`](crate::Model::spawn) and `run_scripts`. It allocates nothing once the world
    /// has listed as many entities, in as many lists at once.
    #[doc(hidden)]
    pub fn take_list(&mut self) -> Vec<Entity> {
        let mut list = self.lists.pop().unwrap_or_default();
        list.clear();
        list
    }

    /// Keeps `list`'s memory for the next [`take_list`](Self::take_list).
    #[doc(hidden)]
    pub fn keep_list(&mut self, list: Vec<Entity>) {
        self.lists.push(list);
    }

    /// Puts `entity`, found by `id` already, into the table of the components in `row`.
    fn place(&mut self, entity: Entity, id: EntityId, row: Row) {
        let mut signature = mem::take(&mut self.scratch);
        signature.clear();
        signature.extend(row.iter().map(|&(component, _)| component));
        let table = self.table(&signature);
        self.scratch = signature;
        self.entity_ids[entity.index as usize] = Some(id);
        // It may come back under a handle values hold, as an undone delete does.
        self.lives += 1;
        self.lived(entity.index);
        self.note_slot_life(entity.index);
        let into = &mut self.tables[table as usize];
        let row_at = into.entities().len() as u32;
        for (position, (_, mut from)) in row.into_iter().enumerate() {
            into.push_from(position, &mut *from);
        }
        into.push_entity(entity, id, self.change_tick.now());
        self.non_empty.set(table as usize);
        self.sync_table_room(table as usize);
        self.note_rows_added(table as usize, 1);
        let at = Location { table, row: row_at };
        self.meta[entity.index as usize].location = Some(at);
        self.version += 1;
    }

    /// Gives `entity` `component`, replacing one of its type.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive, and like [`register`](Self::register) if `T`
    /// can't register.
    pub fn insert<T: Writable>(&mut self, entity: Entity, component: T) -> Result<()> {
        self.put(entity, component)
    }

    /// [`insert`](Self::insert) for any component, such as [`Parent`].
    pub(crate) fn put<T: Component>(&mut self, entity: Entity, component: T) -> Result<()> {
        let at = self.locate(entity)?;
        let id = self.components.register::<T>()?;
        let (row, tick) = (at.row as usize, self.change_tick.now());
        if let Some(value) = self.tables[at.table as usize].get_mut::<T>(id, row, tick) {
            *value = component;
            self.note_component_write(id);
            return Ok(());
        }
        let to = self.table_with(at, id);
        self.move_entity(entity, at, to);
        self.tables[to as usize].push(id, component);
        self.sync_table_room(to as usize);
        add_rows(&mut self.rows_per_component, id, 1);
        self.note_table_writes(to as usize);
        Ok(())
    }

    /// Takes `entity`'s component of type `T` away, and returns it; `None` if it has none.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive.
    pub fn remove<T: Writable>(&mut self, entity: Entity) -> Result<Option<T>> {
        self.take(entity)
    }

    /// [`remove`](Self::remove) for any component, such as [`Parent`].
    pub(crate) fn take<T: Component>(&mut self, entity: Entity) -> Result<Option<T>> {
        let at = self.locate(entity)?;
        let Some(id) = self.components.get(TypeId::of::<T>()) else {
            return Ok(None);
        };
        let table = &mut self.tables[at.table as usize];
        let Some(component) = table.take::<T>(id, at.row as usize) else {
            return Ok(None);
        };
        let to = self.table_without(at, id);
        self.move_entity(entity, at, to);
        sub_rows(&mut self.rows_per_component, id, 1);
        self.note_table_writes(at.table as usize);
        Ok(Some(component))
    }

    /// [`put`](Self::put) for an unknown type. Gives `entity`, at `at` and without component
    /// `id`, the value in one-row `column`.
    fn give(
        &mut self,
        entity: Entity,
        at: Location,
        id: ComponentId,
        mut column: Box<dyn AnyColumn>,
    ) {
        let to = self.table_with(at, id);
        self.move_entity(entity, at, to);
        let into = &mut self.tables[to as usize];
        let position = into.position(id).expect("the table has the component");
        into.push_from(position, &mut *column);
        self.sync_table_room(to as usize);
        add_rows(&mut self.rows_per_component, id, 1);
        self.note_table_writes(to as usize);
    }

    /// [`take`](Self::take) for an unknown type. Takes `entity`'s component `id`, at `at`, into a
    /// one-row column.
    fn take_out(&mut self, entity: Entity, at: Location, id: ComponentId) -> Box<dyn AnyColumn> {
        self.going(entity, Some(id), self.parent_of(entity.index));
        let mut column = self.components.new_column(id);
        let from = &mut self.tables[at.table as usize];
        let position = from.position(id).expect("the entity has the component");
        from.take_out(position, at.row as usize, &mut *column);
        let to = self.table_without(at, id);
        self.move_entity(entity, at, to);
        sub_rows(&mut self.rows_per_component, id, 1);
        self.note_table_writes(at.table as usize);
        column
    }

    /// The table of the types of the entity at `at` plus `id`, which it lacks.
    fn table_with(&mut self, at: Location, id: ComponentId) -> u32 {
        let mut signature = mem::take(&mut self.scratch);
        signature.clear();
        signature.extend_from_slice(self.tables[at.table as usize].components());
        let place = signature.binary_search(&id).unwrap_err();
        signature.insert(place, id);
        let to = self.table(&signature);
        self.scratch = signature;
        to
    }

    /// The table of the types of the entity at `at` minus `id`.
    fn table_without(&mut self, at: Location, id: ComponentId) -> u32 {
        let mut signature = mem::take(&mut self.scratch);
        signature.clear();
        let from = self.tables[at.table as usize].components();
        signature.extend(from.iter().filter(|&&other| other != id));
        let to = self.table(&signature);
        self.scratch = signature;
        to
    }

    /// `entity`'s component of type `T`; `None` if it has none, or isn't alive.
    pub fn get<T: Component>(&self, entity: Entity) -> Option<&T> {
        let at = self.location(entity)?;
        let id = self.components.get(TypeId::of::<T>())?;
        self.tables[at.table as usize]
            .column::<T>(id)?
            .get(at.row as usize)
    }

    /// `entity`'s component of type `T`, to change; `None` if it has none, or isn't alive.
    pub fn get_mut<T: Writable>(&mut self, entity: Entity) -> Option<&mut T> {
        let at = self.location(entity)?;
        let id = self.components.get(TypeId::of::<T>())?;
        let tick = self.change_tick.now();
        let value = self.tables[at.table as usize].get_mut(id, at.row as usize, tick)?;
        bump_write(&mut self.component_writes, id);
        Some(value)
    }

    /// `entity`'s components as query `Q` takes them, such as
    /// `world.fetch::<(&Transform, &Tint)>(entity)`; `None` if it lacks one, or isn't alive.
    ///
    /// It finds the entity's row once, where a `get` for each component finds it again.
    ///
    /// # Panics
    ///
    /// If `Q` names a component twice.
    pub fn fetch<Q: ReadOnlyQuery>(&self, entity: Entity) -> Option<Q::Item<'_>> {
        let at = self.location(entity)?;
        let table = &self.tables[at.table as usize];
        query::row::<Q>(table, &self.components, at.row as usize)
    }

    /// Like [`fetch`](Self::fetch), with `&mut T` and [`Mut<T>`] terms too, such as
    /// `world.fetch_mut::<(&mut Health, &mut Transform)>(entity)`.
    ///
    /// Only the entity's components that `&mut` terms take count as changed, as with
    /// [`get_mut`](Self::get_mut), and those that `Mut` terms take once written.
    ///
    /// # Panics
    ///
    /// If `Q` names a component twice: two terms would reach the same value.
    pub fn fetch_mut<Q: Query>(&mut self, entity: Entity) -> Option<Q::Item<'_>> {
        let at = self.location(entity)?;
        let table = &mut self.tables[at.table as usize];
        let writes = &mut self.component_writes;
        query::row_mut::<Q>(
            table,
            &self.components,
            at.row as usize,
            self.change_tick.now(),
            |id| bump_write(writes, id),
        )
    }

    /// Whether `entity` is alive.
    pub fn contains(&self, entity: Entity) -> bool {
        self.location(entity).is_some()
    }

    /// Draws `entity`'s own transform where this tick leaves it, until its next tick.
    ///
    /// The transform isn't interpolated from where the tick found it. This is for a move that
    /// jumps, such as a teleport or a wrap ([`teleport`](Self::teleport) does both). Call it before
    /// or after the move, within the tick. Its descendants jump with it, and its ancestors still
    /// carry it on their way.
    ///
    /// - Motion blur doesn't streak what jumped, and a view whose camera jumped starts sharp.
    /// - A `CameraFollow` that jumped, or whose target did, goes straight to its place, if the tick
    ///   steps cameras after.
    /// - No hash, scene or recording holds it.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive.
    pub fn reset_interpolation(&mut self, entity: Entity) -> Result<()> {
        self.locate(entity)?;
        self.reset_count += 1;
        let slot = entity.slot();
        if self.resets.len() <= slot {
            self.resets.resize(slot + 1, 0);
        }
        self.resets[slot] = self.reset_count;
        Ok(())
    }

    /// Moves `entity` to `to` at once, in its parent's space, drawn there from this tick on
    /// ([`reset_interpolation`](Self::reset_interpolation)).
    ///
    /// Fails, changing nothing, with:
    ///
    /// - `ecs.no_entity` if it isn't alive;
    /// - `reflect.missing_component` if it has no [`Transform`].
    pub fn teleport(&mut self, entity: Entity, to: Transform) -> Result<()> {
        self.locate(entity)?;
        let Some(at) = self.get_mut::<Transform>(entity) else {
            return Err(Error::new(
                codes::REFLECT_MISSING_COMPONENT,
                format!("{entity} has no `Transform` to teleport by"),
            ));
        };
        *at = to;
        self.reset_interpolation(entity)
    }

    /// Whether `entity` or an ancestor jumped in the latest tick so far
    /// ([`reset_interpolation`](Self::reset_interpolation)). False if it isn't alive.
    pub fn jumped(&self, entity: Entity) -> bool {
        self.carried_since(entity, self.tick_resets)
    }

    /// Whether living `entity` or an ancestor was reset after `count` resets.
    fn carried_since(&self, entity: Entity, count: u64) -> bool {
        // Most worlds never reset any.
        if self.reset_count == count {
            return false;
        }
        let mut up = self.contains(entity).then_some(entity);
        while let Some(at) = up {
            if self.reset_since(at, count) {
                return true;
            }
            up = self.parent(at).ok().flatten();
        }
        false
    }

    /// Despawns every entity and lets go of what logs keep for undos (the slots and IDs of
    /// deleted entities).
    ///
    /// So no handle from before names an entity. The component types and [`Resource`]s stay, and
    /// no ID drawn before is drawn again. The world becomes another (see
    /// [`serial`](Self::serial)) and refuses what undoes an earlier operation. So clear any
    /// [`Log`] of it too. Scripts' `removed` doesn't run for what went, as for a scene changed.
    /// Events sent go too, and what modules keep of the entities ([`Hooks`]).
    pub fn clear(&mut self) {
        let _zone = gg_core::zone!();
        let mut emptied = self.emptied();
        emptied.resources = mem::take(&mut self.resources);
        // Queued edits stay: spawns still apply, and edits of entities gone are skipped.
        emptied.deferred = mem::take(&mut self.deferred);
        *self = emptied;
        self.forget_all_marks();
        self.forget_hooked();
        self.forget_events();
        self.forget_by_hooks();
    }

    /// The entities with every component `Q` reads, table by table, such as
    /// `world.query::<(Entity, &Transform)>()`. It's read-only. [`query_mut`](Self::query_mut)
    /// may change components.
    ///
    /// # Panics
    ///
    /// If `Q` names a component twice.
    pub fn query<Q: ReadOnlyQuery>(&self) -> QueryIter<'_, Q> {
        QueryIter::new(
            &self.tables,
            &self.by_component,
            &self.components,
            &self.non_empty,
            &self.query_cache,
        )
    }

    /// Like [`query`](Self::query), with terms that change components too, such as
    /// `world.query_mut::<(&Velocity, &mut Transform)>()`. `for_each` is the tightest loop,
    /// over each table's columns.
    ///
    /// What a term marks changed decides what the world's hash, drawing's placement and a server's
    /// states pay for, because each costs what changed:
    ///
    /// - `&mut T` marks every row of its column, in each table the query reaches, as it reaches
    ///   the table, whether or not a row is written. That suits a system that changes every row:
    ///   one write marks them all.
    /// - [`Mut<T>`] marks a row only as it's written. It's the cheap choice for a system that
    ///   changes a few of many rows, such as only those a condition picks.
    /// - A marker with [`Without`], such as one for rows asleep, keeps rows that won't change out
    ///   of the query's tables.
    ///
    /// # Panics
    ///
    /// If `Q` names a component twice: two terms would reach the same values.
    pub fn query_mut<Q: Query>(&mut self) -> QueryIterMut<'_, Q> {
        let writes = &mut self.component_writes;
        query::for_each_written::<Q>(&self.components, |id| bump_write(writes, id));
        QueryIterMut::new(
            &mut self.tables,
            &self.by_component,
            &self.components,
            &self.non_empty,
            &mut self.query_cache,
            self.change_tick.now(),
        )
    }

    /// Ascending table indices holding component `id`.
    #[doc(hidden)]
    pub fn tables_with(&self, id: ComponentId) -> &[u32] {
        self.by_component
            .get(id.0 as usize)
            .map_or(&[], Vec::as_slice)
    }

    /// The tables holding component `id`, by ascending index.
    #[doc(hidden)]
    pub fn tables_holding(&self, id: ComponentId) -> impl Iterator<Item = &Table> + Clone {
        (self.tables_with(id).iter()).map(|&index| &self.tables[index as usize])
    }

    /// Ascending table indices of non-empty tables holding component `id`.
    #[doc(hidden)]
    pub fn non_empty_tables_with(&self, id: ComponentId) -> NonEmptyComponentTables<'_> {
        if self.rows_of(id) == 0 {
            return NonEmptyComponentTables(ComponentTablesScan::Empty);
        }
        let indices = self.tables_with(id);
        if indices.len() <= SPARSE_CAP {
            return NonEmptyComponentTables(ComponentTablesScan::Sparse {
                indices: indices.iter(),
                non_empty: &self.non_empty,
            });
        }
        let key = QueryKey::from_slices(&[id], &[]);
        let hit = {
            let guard = self
                .query_cache
                .read()
                .unwrap_or_else(PoisonError::into_inner);
            guard.get(&key)
        };
        let cached = match hit {
            Some(cached) => cached,
            None => {
                let built = QueryCache::build_tables(&key, &self.tables, &self.by_component);
                let mut guard = self
                    .query_cache
                    .write()
                    .unwrap_or_else(PoisonError::into_inner);
                guard.insert(key, built, &self.by_component)
            }
        };
        NonEmptyComponentTables(ComponentTablesScan::Dense {
            cached,
            non_empty: &self.non_empty,
            cursor: DenseCursor::default(),
        })
    }

    /// The non-empty tables holding component `id`, by ascending index.
    #[doc(hidden)]
    pub fn non_empty_tables_holding(&self, id: ComponentId) -> impl Iterator<Item = &Table> + '_ {
        self.non_empty_tables_with(id)
            .map(|index| &self.tables[index as usize])
    }

    /// Deterministic counter bumped on every write or structural change to component `id`.
    #[doc(hidden)]
    pub fn component_writes(&self, id: ComponentId) -> u64 {
        self.component_writes
            .get(id.0 as usize)
            .copied()
            .unwrap_or(0)
    }

    /// Count of non-empty log releases (`let_go`) on this world.
    #[doc(hidden)]
    pub fn author_releases(&self) -> u64 {
        self.author_releases
    }

    /// Sorted ascending reflection [`TypeIndex`] values reachable from unhidden non-empty tables'
    /// components and present saved resources.
    #[doc(hidden)]
    pub fn present_type_indices(
        &self,
        seen: Option<&crate::cell_state::Seen>,
    ) -> Vec<crate::reflect::TypeIndex> {
        use crate::reflect::{Shape, Type, TypeIndex};

        let types = self.types();
        let mut visited = vec![false; types.iter().len()];
        let mut stack = Vec::new();
        let mut push_index = |index: TypeIndex| {
            let slot = index.index();
            if !visited[slot] {
                visited[slot] = true;
                stack.push(index);
            }
        };

        let mut cursor = DenseCursor::default();
        while let Some(at) = cursor.next_one(&self.non_empty) {
            let table = &self.tables[at];
            if let Some(seen) = seen
                && table
                    .entities()
                    .iter()
                    .all(|&entity| hash::hidden(&seen.hidden, entity))
            {
                continue;
            }
            for &id in table.components() {
                push_index(self.components.type_index(id));
            }
        }

        for (type_id, name) in self.resources.present_saved() {
            if let Some(index) = types.find_type(type_id).or_else(|| types.find(name)) {
                push_index(index);
            }
        }

        fn collect_type(ty: &Type, visited: &mut [bool], stack: &mut Vec<TypeIndex>) {
            let mut current = ty;
            loop {
                match current {
                    Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) => {
                        current = inner;
                    }
                    Type::Named(index) => {
                        let slot = index.index();
                        if !visited[slot] {
                            visited[slot] = true;
                            stack.push(*index);
                        }
                        break;
                    }
                    _ => break,
                }
            }
        }

        while let Some(index) = stack.pop() {
            match &types.info(index).shape {
                Shape::Struct { fields, .. } => {
                    for field in fields {
                        collect_type(&field.ty, &mut visited, &mut stack);
                    }
                }
                Shape::Enum(variants) => {
                    for variant in variants {
                        for field in &variant.fields {
                            collect_type(&field.ty, &mut visited, &mut stack);
                        }
                    }
                }
                Shape::Opaque => {}
            }
        }

        types
            .iter()
            .filter_map(|(index, _)| visited[index.index()].then_some(index))
            .collect()
    }

    /// Whether `slot` spawned, returned, or left after `tick`.
    pub(crate) fn slot_lived_since(&self, slot: usize, tick: u64) -> bool {
        self.slot_lived.get(slot).is_some_and(|&t| t > tick)
    }

    /// The world's tables: one for each set of component types.
    #[doc(hidden)]
    pub fn tables(&self) -> &[Table] {
        &self.tables
    }

    /// `T`'s id, if registered ([`Parent`] is in every world).
    #[doc(hidden)]
    pub fn component<T: Component>(&self) -> Option<ComponentId> {
        self.components.get(TypeId::of::<T>())
    }

    /// Which world this is among the process's worlds.
    ///
    /// A copy is another world, and so is a world restored, [cleared](Self::clear) or
    /// [replaced](Self::replace_scene). Another world refuses a [`Log`]'s earlier entries. So
    /// whoever keeps a log, or entities picked, lets go of them when the serial changes.
    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// The serial, and how many times entities' rows have changed. Drawing keeps its sorted order
    /// while both stay. A pass of scripts ends once the world isn't the one it listed.
    #[doc(hidden)]
    pub fn version(&self) -> (u64, u64) {
        (self.serial, self.version)
    }

    /// The change tick, from 1 on. Tables mark changed rows with it (see
    /// `Changed`). Only [`advance`](crate::WorldInternal::advance) moves it, so later marks are
    /// past earlier ones.
    #[doc(hidden)]
    pub fn change_tick(&self) -> u64 {
        self.change_tick.now()
    }

    /// How many ticks have begun on it, counting a copy's from its source's.
    pub(super) fn ticks_begun(&self) -> u64 {
        self.ticks_begun
    }

    /// How many interpolation resets there have been. Drawing keeps it before a tick.
    pub(crate) fn resets(&self) -> u64 {
        self.reset_count
    }

    /// Whether living `entity`'s interpolation was reset after `count` resets.
    pub(crate) fn reset_since(&self, entity: Entity, count: u64) -> bool {
        self.resets
            .get(entity.slot())
            .is_some_and(|&reset| reset > count)
    }

    /// Component type `id`'s name, as scenes name it.
    #[doc(hidden)]
    pub fn component_name(&self, id: ComponentId) -> &str {
        self.components.name(id)
    }

    /// How many slots, free or not. Every entity's [`slot`](Entity::slot) is below it.
    #[doc(hidden)]
    pub fn slots(&self) -> usize {
        self.meta.len()
    }

    /// `entity`'s table and row, as [`location`](Self::location) gives them.
    #[doc(hidden)]
    pub fn table_row(&self, entity: Entity) -> Option<(u32, u32)> {
        self.location(entity).map(|at| (at.table, at.row))
    }

    /// Where `entity`'s row is; `None` unless it's alive.
    #[doc(hidden)]
    pub fn location(&self, entity: Entity) -> Option<Location> {
        let meta = self.meta.get(entity.index as usize)?;
        meta.location
            .filter(|_| meta.generation == entity.generation)
    }

    fn locate(&self, entity: Entity) -> Result<Location> {
        self.location(entity).ok_or_else(|| {
            Error::new(
                codes::ECS_NO_ENTITY,
                format!(
                    "entity {entity} isn't in the world: it was despawned, or is another world's"
                ),
            )
        })
    }

    fn table(&mut self, signature: &[ComponentId]) -> u32 {
        if let Some(&table) = self.by_signature.get(signature) {
            return table;
        }
        let table = u32::try_from(self.tables.len()).expect("fewer than 2^32 tables");
        for &id in signature {
            let at = id.0 as usize;
            if self.by_component.len() <= at {
                self.by_component.resize_with(at + 1, Vec::new);
            }
            self.by_component[at].push(table);
        }
        self.tables.push(Table::new(signature, &self.components));
        self.by_signature.insert(signature.into(), table);
        self.non_empty.push_empty(table as usize);
        self.room_tables.push_empty(table as usize);
        self.total_table_columns += signature.len() as u64;
        self.tables_shape = next_tables_shape();
        self.query_cache
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .on_new_table(table, &self.tables[table as usize]);
        table
    }

    /// A slot for a new entity, the last freed if there's one, and the entity in it.
    fn take_slot(&mut self) -> Entity {
        if let Some(index) = self.free.pop() {
            let generation = self.meta[index as usize].generation;
            // Its last entity's resets aren't the new one's.
            if let Some(reset) = self.resets.get_mut(index as usize) {
                *reset = 0;
            }
            return Entity { index, generation };
        }
        // The last index is the hierarchy's for none.
        let index = u32::try_from(self.meta.len())
            .ok()
            .filter(|&index| index != u32::MAX)
            .expect("fewer than 2^32 - 1 entities");
        let generation = NonZeroU32::MIN;
        self.meta.push(Meta {
            generation,
            location: None,
            links: Links::NONE,
        });
        self.entity_ids.push(None);
        Entity { index, generation }
    }

    /// Allocates `count` entity slots in the exact order repeated [`take_slot`](Self::take_slot)
    /// calls would: freed slots LIFO first, then fresh consecutive slots.
    fn take_slots_batch(&mut self, count: usize) -> Vec<Entity> {
        let from_free = count.min(self.free.len());
        let old_meta = self.meta.len();
        let new_meta = checked_slot_end(old_meta, self.free.len(), count)
            .expect("fewer than 2^32 - 1 entities");
        let fresh = new_meta - old_meta;
        let mut entities = Vec::with_capacity(count);
        let free_start = self.free.len() - from_free;
        for &index in self.free[free_start..].iter().rev() {
            let generation = self.meta[index as usize].generation;
            if let Some(reset) = self.resets.get_mut(index as usize) {
                *reset = 0;
            }
            entities.push(Entity { index, generation });
        }
        self.free.truncate(free_start);
        if fresh > 0 {
            self.meta.resize(
                new_meta,
                Meta {
                    generation: NonZeroU32::MIN,
                    location: None,
                    links: Links::NONE,
                },
            );
            self.entity_ids.resize(new_meta, None);
            for index in old_meta..new_meta {
                entities.push(Entity {
                    index: index as u32,
                    generation: NonZeroU32::MIN,
                });
            }
        }
        entities
    }

    /// Allocates `expected.len()` slots in bulk, asserting each matches the handle predicted by
    /// [`next_slots`](Self::next_slots).
    pub(super) fn take_slots_matching(&mut self, expected: &[Entity]) {
        let count = expected.len();
        let from_free = count.min(self.free.len());
        let fresh = count - from_free;
        let old_meta = self.meta.len();
        let new_meta = old_meta
            .checked_add(fresh)
            .filter(|&len| len <= u32::MAX as usize)
            .expect("fewer than 2^32 - 1 entities");
        let free_start = self.free.len() - from_free;
        for (i, &index) in self.free[free_start..].iter().rev().enumerate() {
            let generation = self.meta[index as usize].generation;
            if let Some(reset) = self.resets.get_mut(index as usize) {
                *reset = 0;
            }
            assert_eq!(
                Entity { index, generation },
                expected[i],
                "a scene's entity takes the handle predicted for it"
            );
        }
        self.free.truncate(free_start);
        if fresh > 0 {
            self.meta.resize(
                new_meta,
                Meta {
                    generation: NonZeroU32::MIN,
                    location: None,
                    links: Links::NONE,
                },
            );
            self.entity_ids.resize(new_meta, None);
            for (offset, index) in (old_meta..new_meta).enumerate() {
                assert_eq!(
                    Entity {
                        index: index as u32,
                        generation: NonZeroU32::MIN,
                    },
                    expected[from_free + offset],
                    "a scene's entity takes the handle predicted for it"
                );
            }
        }
    }

    /// The handles the next spawns take, like [`take_slot`](Self::take_slot) gives them: free
    /// slots, last freed first, then new ones.
    fn next_slots(&self) -> impl Iterator<Item = Entity> + '_ {
        let free = self.free.iter().rev().map(|&index| Entity {
            index,
            generation: self.meta[index as usize].generation,
        });
        let new = (self.meta.len()..).map(|index| Entity {
            index: u32::try_from(index)
                .ok()
                .filter(|&index| index != u32::MAX)
                .expect("fewer than 2^32 - 1 entities"),
            generation: NonZeroU32::MIN,
        });
        free.chain(new)
    }

    /// Removes the living entity in slot `index`, without parent or children, and its components.
    fn remove_slot(&mut self, index: u32) {
        let at = self.meta[index as usize].location;
        let at = at.expect("the slot's entity is alive");
        let table = &mut self.tables[at.table as usize];
        let moved = table.swap_remove(at.row as usize, &self.entity_ids);
        if table.entities().is_empty() {
            self.non_empty.clear(at.table as usize);
        }
        self.sync_table_room(at.table as usize);
        self.note_rows_removed(at.table as usize, 1);
        let id = self.leave(index, at, moved);
        self.free_slot(index);
        self.forget_marks(id);
    }

    /// Like [`remove_slot`](Self::remove_slot), but returns the entity's components and leaves the
    /// slot vacant, not free.
    ///
    /// A vacant slot keeps its generation and takes no entity until freed. So the entity can come
    /// back under its handle, like an undone delete does. Its ID stays out of draws until then.
    fn vacate(&mut self, index: u32) -> Row {
        let at = self.meta[index as usize].location;
        let at = at.expect("the slot's entity is alive");
        let table = &mut self.tables[at.table as usize];
        let (row, moved) = table.take_row(at.row as usize, &self.components, &self.entity_ids);
        if table.entities().is_empty() {
            self.non_empty.clear(at.table as usize);
        }
        self.sync_table_room(at.table as usize);
        self.note_rows_removed(at.table as usize, 1);
        let id = self.leave(index, at, moved);
        *self.kept.entry(id).or_insert(0) += 1;
        row
    }

    /// Finishes taking slot `index`'s entity, at `at`, out of its table. `moved` (if any) took the
    /// entity's row. Returns its ID, which goes from the world with it.
    fn leave(&mut self, index: u32, at: Location, moved: Option<Entity>) -> EntityId {
        if let Some(moved) = moved {
            self.meta[moved.index as usize].location = Some(at);
        }
        let id = self.entity_ids[index as usize].take();
        let id = id.expect("a living entity has an ID");
        self.by_id.remove(&id);
        self.version += 1;
        self.lives += 1;
        self.lived(index);
        self.note_slot_life(index);
        self.meta[index as usize].location = None;
        id
    }

    /// Marks `slot` and its 64-slot block as having spawned, come back or left at the current
    /// change tick.
    fn note_slot_life(&mut self, slot: u32) {
        let tick = self.change_tick.now();
        self.life_tick = tick;
        let at = slot as usize;
        if self.slot_lived.len() <= at {
            self.slot_lived.resize(at + 1, 0);
        }
        self.slot_lived[at] = tick;
        let block = at / RUN;
        if self.life_runs.len() <= block {
            self.life_runs.resize(block + 1, 0);
        }
        self.life_runs[block] = tick;
    }

    /// Marks every entity's slot in `entities` (greatest slot at most `max_slot`) and their
    /// 64-slot blocks as having spawned, come back or left at the current change tick.
    pub(super) fn note_slot_life_batch(&mut self, entities: &[Entity], max_slot: usize) {
        if entities.is_empty() {
            return;
        }
        let tick = self.change_tick.now();
        self.life_tick = tick;
        if self.slot_lived.len() <= max_slot {
            self.slot_lived.resize(max_slot + 1, 0);
        }
        let max_block = max_slot / RUN;
        if self.life_runs.len() <= max_block {
            self.life_runs.resize(max_block + 1, 0);
        }
        for &entity in entities {
            let at = entity.index as usize;
            self.slot_lived[at] = tick;
            self.life_runs[at / RUN] = tick;
        }
    }

    /// Releases one vacant slot's keeping of `id`, when its entity comes back or the slot is freed.
    /// Another slot may still keep the ID: a create or load gave it to another entity meanwhile,
    /// and a delete took that entity too.
    fn free_id(&mut self, id: EntityId) {
        let Entry::Occupied(mut kept) = self.kept.entry(id) else {
            unreachable!("a vacant slot keeps its entity's ID");
        };
        if *kept.get() > 1 {
            *kept.get_mut() -= 1;
        } else {
            kept.remove();
        }
    }

    /// Frees slot `index`, which no entity is in, under its next generation, so the old handle
    /// never names another entity.
    fn free_slot(&mut self, index: u32) {
        self.meta_tick = self.change_tick.now();
        let meta = &mut self.meta[index as usize];
        // A slot whose generation can't go higher retires, so no handle names another entity. Its
        // `Meta` stays: one for every 4 billion entities spawned in the slot.
        if let Some(next) = meta.generation.checked_add(1) {
            meta.generation = next;
            self.free.push(index);
        }
    }

    /// Keeps a slot vacant for each of `entities`, gone from the world a snapshot was taken of, and
    /// returns the handles they can come back under.
    ///
    /// Each keeps its own slot, which the load freed, unless something has taken that since. If they
    /// were `moved` here from another world, whose handles may name others in this one, each takes a
    /// free slot.
    #[cfg(feature = "dev")]
    fn keep_vacant(&mut self, entities: &[(Entity, EntityId)], moved: bool) -> Vec<Entity> {
        let own = |world: &Self, entity: Entity| {
            if moved {
                return None;
            }
            let slot = world.meta.get(entity.index as usize)?;
            // A slot at the highest generation retired instead of being freed.
            let next = entity
                .generation
                .checked_add(1)
                .unwrap_or(entity.generation);
            (slot.location.is_none() && slot.generation == next).then_some(entity.index)
        };
        let slots: std::collections::HashSet<u32> = entities
            .iter()
            .filter_map(|&(entity, _)| own(self, entity))
            .collect();
        self.free.retain(|index| !slots.contains(index));
        let handles = entities.iter().map(|&(entity, id)| {
            *self.kept.entry(id).or_insert(0) += 1;
            if slots.contains(&entity.index) {
                self.meta[entity.index as usize].generation = entity.generation;
                entity
            } else {
                self.take_slot()
            }
        });
        let handles = handles.collect();
        self.meta_tick = self.change_tick.now();
        handles
    }

    /// This world without its entities.
    ///
    /// Each slot that held one, or that a log kept for a deleted one, is
    /// freed under its next generation. The slots are freed after the free ones
    /// and in slot order, like despawning each in turn would, so no old handle names an entity.
    /// It keeps the component types, ID stream (so none is drawn twice) and reset count. It has no
    /// tables, like a new world, so it costs the slots, not the components. It has no resources
    /// either: the caller moves them over, because copying would allocate.
    #[doc(hidden)]
    pub fn emptied(&self) -> World {
        let slots = self.meta.len();
        let mut was_free = vec![false; slots];
        for &index in &self.free {
            was_free[index as usize] = true;
        }
        let meta = self.meta.iter().map(|meta| Meta {
            location: None,
            links: Links::NONE,
            ..*meta
        });
        let mut world = World {
            meta: meta.collect(),
            free: self.free.clone(),
            entity_ids: vec![None; slots],
            resets: Vec::new(),
            reset_count: self.reset_count,
            tick_resets: self.tick_resets,
            by_id: HashMap::default(),
            id_room: 0,
            kept: HashMap::default(),
            stream: self.stream,
            serial: next_serial(),
            // Its rows changed, as the serial says too.
            version: self.version + 1,
            change_tick: self.change_tick.clone(),
            lives: self.lives,
            slot_lived: Vec::new(),
            life_runs: Vec::new(),
            life_tick: self.change_tick.now(),
            meta_tick: self.change_tick.now(),
            hashes: hash_cache(hash::Hashes::default()),
            ticks_begun: self.ticks_begun,
            tables: Vec::new(),
            by_signature: HashMap::default(),
            by_component: Vec::new(),
            non_empty: TableBits::default(),
            total_table_columns: 0,
            tables_shape: 0,
            room_tables: TableBits::default(),
            table_room_bytes: 0,
            hashed_room_bytes: AtomicU64::new(0),
            rows_per_component: Vec::new(),
            component_writes: Vec::new(),
            author_releases: 0,
            query_cache: RwLock::default(),
            components: self.components.clone(),
            scratch: Vec::new(),
            lists: Vec::new(),
            deferred: Deferred::default(),
            resources: Resources::default(),
            assets: self.assets.clone(),
            templates: Arc::clone(&self.templates),
        };
        // Alive, vacant or retired; a retired slot stays so.
        for (index, free) in (0..).zip(was_free) {
            if !free {
                world.free_slot(index);
            }
        }
        world
    }

    /// A world of no entities with this one's component types and assets.
    ///
    /// It's for a prefab's text to load its template into, and for a scene to parse in (see
    /// [parse_scene](Self::parse_scene)). It costs neither this world's slots nor tables.
    #[doc(hidden)]
    pub fn scratch(&self) -> World {
        let mut world = World::seeded(0);
        world.components = self.components.clone();
        world.assets = Arc::clone(&self.assets);
        world.templates = Arc::clone(&self.templates);
        world
    }

    /// Moves `entity`, at `at`, to the end of table `to` with the components `to` has. The others
    /// must have left already.
    fn move_entity(&mut self, entity: Entity, at: Location, to: u32) {
        let id = self.entity_ids[entity.index as usize].expect("a living entity has an ID");
        let [from, into] = self
            .tables
            .get_disjoint_mut([at.table as usize, to as usize])
            .expect("an entity moves between two tables");
        let row = into.entities().len() as u32;
        if let Some(moved) = from.move_row(
            at.row as usize,
            into,
            entity,
            id,
            self.change_tick.now(),
            &self.entity_ids,
        ) {
            self.meta[moved.index as usize].location = Some(at);
        }
        if from.entities().is_empty() {
            self.non_empty.clear(at.table as usize);
        }
        self.non_empty.set(to as usize);
        self.sync_table_room(at.table as usize);
        self.sync_table_room(to as usize);
        self.meta[entity.index as usize].location = Some(Location { table: to, row });
        self.meta_tick = self.change_tick.now();
        self.version += 1;
    }

    /// Synchronizes table `at`'s tracked room bytes and `room_tables` bit with its current capacity.
    pub(super) fn sync_table_room(&mut self, at: usize) {
        let table = &mut self.tables[at];
        let old_base = table.tracked_base_room();
        let new_base = table.base_room_bytes(&self.components);
        if new_base != old_base {
            self.table_room_bytes = self
                .table_room_bytes
                .wrapping_sub(old_base as u64)
                .wrapping_add(new_base as u64);
            table.set_tracked_base_room(new_base);
        }
        let new_hashed = table.hashed_room_bytes();
        let old_hashed = table.tracked_hashed_room_mut();
        if new_hashed != *old_hashed {
            let total_hashed = self.hashed_room_bytes.get_mut();
            *total_hashed = total_hashed
                .wrapping_sub(*old_hashed as u64)
                .wrapping_add(new_hashed as u64);
            *old_hashed = new_hashed;
        }
        if new_base != 0 || new_hashed != 0 {
            self.room_tables.set(at);
        } else {
            self.room_tables.clear(at);
        }
    }

    /// Recomputes `total_table_columns`, `table_room_bytes`, `hashed_room_bytes`, and `room_tables`
    /// from scratch across `self.tables`.
    pub(super) fn rebuild_table_accounting(&mut self) {
        self.total_table_columns = 0;
        self.table_room_bytes = 0;
        *self.hashed_room_bytes.get_mut() = 0;
        self.room_tables.clear_all();
        if !self.tables.is_empty() {
            self.room_tables.push_empty(self.tables.len() - 1);
        }
        for (at, table) in self.tables.iter_mut().enumerate() {
            self.total_table_columns += table.components().len() as u64;
            let base = table.base_room_bytes(&self.components);
            let hashed = table.hashed_room_bytes();
            table.set_tracked_base_room(base);
            *table.tracked_hashed_room_mut() = hashed;
            self.table_room_bytes += base as u64;
            *self.hashed_room_bytes.get_mut() += hashed as u64;
            if base != 0 || hashed != 0 {
                self.room_tables.set(at);
            }
        }
    }

    /// Records `count` rows added to `table_idx`, updating `rows_per_component` and
    /// `component_writes`.
    pub(super) fn note_rows_added(&mut self, table_idx: usize, count: u64) {
        if count == 0 {
            return;
        }
        for &id in self.tables[table_idx].components() {
            add_rows(&mut self.rows_per_component, id, count);
            bump_write(&mut self.component_writes, id);
        }
    }

    /// Records `count` rows removed from `table_idx`, updating `rows_per_component` and
    /// `component_writes`.
    pub(super) fn note_rows_removed(&mut self, table_idx: usize, count: u64) {
        if count == 0 {
            return;
        }
        for &id in self.tables[table_idx].components() {
            sub_rows(&mut self.rows_per_component, id, count);
            bump_write(&mut self.component_writes, id);
        }
    }

    /// Bumps the deterministic write counter for component `id`.
    #[inline]
    pub(super) fn note_component_write(&mut self, id: ComponentId) {
        bump_write(&mut self.component_writes, id);
    }

    /// Bumps the deterministic write counter for every component in `table_idx`.
    pub(super) fn note_table_writes(&mut self, table_idx: usize) {
        for &id in self.tables[table_idx].components() {
            bump_write(&mut self.component_writes, id);
        }
    }

    /// Asserts that `non_empty`, `room_tables`, `query_cache`, incremental room/column accounting,
    /// `tables_shape`, and `rows_per_component` match naive scans of `tables`.
    #[cfg(all(test, debug_assertions))]
    pub(super) fn assert_query_index_consistent(&self) {
        self.non_empty.assert_consistent(&self.tables);
        self.room_tables
            .assert_consistent_with(self.tables.len(), |idx| {
                self.tables[idx].room_bytes(&self.components) > 0
            });
        self.query_cache
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .assert_consistent(&self.tables);

        assert_eq!(
            self.tables_shape == 0,
            self.tables.is_empty(),
            "tables_shape zero iff tables is empty"
        );
        let naive_columns: u64 = self
            .tables
            .iter()
            .map(|table| table.components().len() as u64)
            .sum();
        assert_eq!(
            self.total_table_columns, naive_columns,
            "total_table_columns"
        );

        let mut naive_base = 0u64;
        let mut naive_hashed = 0u64;
        for (idx, table) in self.tables.iter().enumerate() {
            let base = table.base_room_bytes(&self.components);
            let hashed = table.hashed_room_bytes();
            assert_eq!(
                table.tracked_base_room(),
                base,
                "tracked_base_room for table {idx}"
            );
            naive_base += base as u64;
            naive_hashed += hashed as u64;
        }
        assert_eq!(self.table_room_bytes, naive_base, "table_room_bytes");
        assert_eq!(
            self.hashed_room_bytes.load(Ordering::Relaxed),
            naive_hashed,
            "hashed_room_bytes"
        );
        let slots = self.meta.capacity() * size_of::<Meta>()
            + self.entity_ids.capacity() * size_of::<Option<EntityId>>()
            + self.resets.capacity() * size_of::<u64>()
            + self.free.capacity() * size_of::<u32>();
        assert_eq!(
            self.room_bytes(),
            naive_base + naive_hashed + slots as u64,
            "room_bytes matches naive scan"
        );

        let expected_unmeasured = (self.tables.len() as u64)
            .saturating_mul(memory::TABLE_ROOM - measure::TABLE_BYTES)
            .saturating_add(
                naive_columns.saturating_mul(memory::COLUMN_ROOM - measure::COLUMN_BYTES),
            );
        assert_eq!(
            self.tables_unmeasured(),
            expected_unmeasured,
            "tables_unmeasured matches naive scan"
        );

        let comp_count = self.components.len().max(self.rows_per_component.len());
        let mut naive_rows = vec![0u64; comp_count];
        for table in &self.tables {
            let rows = table.entities().len() as u64;
            for &id in table.components() {
                naive_rows[id.0 as usize] += rows;
            }
        }
        for (idx, expected) in naive_rows.into_iter().enumerate() {
            assert_eq!(
                self.rows_of(ComponentId(idx as u32)),
                expected,
                "rows_of for component {idx}"
            );
        }
    }
}

/// Ascending indices of non-empty tables holding a component.
#[doc(hidden)]
pub struct NonEmptyComponentTables<'w>(ComponentTablesScan<'w>);

enum ComponentTablesScan<'w> {
    Empty,
    Sparse {
        indices: std::slice::Iter<'w, u32>,
        non_empty: &'w TableBits,
    },
    Dense {
        cached: Arc<CachedTables>,
        non_empty: &'w TableBits,
        cursor: DenseCursor,
    },
}

impl Iterator for NonEmptyComponentTables<'_> {
    type Item = u32;

    #[inline]
    fn next(&mut self) -> Option<u32> {
        match &mut self.0 {
            ComponentTablesScan::Empty => None,
            ComponentTablesScan::Sparse { indices, non_empty } => {
                for &idx in indices.by_ref() {
                    if non_empty.is_set(idx as usize) {
                        return Some(idx);
                    }
                }
                None
            }
            ComponentTablesScan::Dense {
                cached,
                non_empty,
                cursor,
            } => match &**cached {
                CachedTables::Dense { words, summary } => cursor
                    .next_and_slices(words, summary, non_empty.words(), non_empty.summary())
                    .map(|idx| idx as u32),
                CachedTables::Sparse(_) => unreachable!("len > SPARSE_CAP promoted to Dense"),
            },
        }
    }
}

// The world can move to another thread, and be read from several.
const _: () = {
    const fn send_and_sync<T: Send + Sync>() {}
    send_and_sync::<World>();
};

/// What only this module implements.
mod seal {
    use std::any::TypeId;

    use gg_core::Result;

    use super::World;
    use super::table::{ComponentId, Components, Table};

    pub trait Bundle: Send + Sync + 'static {
        /// How many components it has.
        const COUNT: usize;

        /// Writes its components' [`TypeId`]s to `out`, `COUNT` of them, in its order.
        fn type_ids(out: &mut [TypeId]);

        /// Writes its components' ids to `ids`, `COUNT` of them, in its order.
        fn ids(components: &mut Components, ids: &mut [ComponentId]);

        /// Pushes its components onto their columns of `table`, whose ids are `ids`, in its order.
        fn push(self, table: &mut Table, ids: &[ComponentId]);

        /// Pushes `first` followed by `rest` onto their columns of `table` at `positions`,
        /// returning the number of rows pushed.
        fn push_batch(
            first: Self,
            rest: impl Iterator<Item = Self>,
            table: &mut Table,
            positions: &[usize],
        ) -> usize;

        /// [`World::register_all`].
        fn register(world: &mut World) -> Result<()>;
    }
}

impl<T: Writable> seal::Bundle for T {
    const COUNT: usize = 1;

    fn type_ids(out: &mut [TypeId]) {
        out[0] = TypeId::of::<T>();
    }

    fn ids(components: &mut Components, ids: &mut [ComponentId]) {
        ids[0] = components.id::<T>();
    }

    fn push(self, table: &mut Table, ids: &[ComponentId]) {
        table.push(ids[0], self);
    }

    fn push_batch(
        first: Self,
        rest: impl Iterator<Item = Self>,
        table: &mut Table,
        positions: &[usize],
    ) -> usize {
        let col = table.columns_mut()[positions[0]].vec_mut::<T>();
        col.reserve(1usize.saturating_add(rest.size_hint().0));
        col.push(first);
        let mut count = 1usize;
        for item in rest {
            col.push(item);
            count += 1;
        }
        count
    }

    fn register(world: &mut World) -> Result<()> {
        world.register::<T>()
    }
}

impl<T: Writable> Bundle for T {}

impl seal::Bundle for () {
    const COUNT: usize = 0;

    fn type_ids(_: &mut [TypeId]) {}

    fn ids(_: &mut Components, _: &mut [ComponentId]) {}

    fn push(self, _: &mut Table, _: &[ComponentId]) {}

    fn push_batch(_: Self, rest: impl Iterator<Item = Self>, _: &mut Table, _: &[usize]) -> usize {
        1 + rest.count()
    }

    fn register(_: &mut World) -> Result<()> {
        Ok(())
    }
}

impl Bundle for () {}

macro_rules! tuple_bundle {
    ($($T:ident $v:ident $i:tt),+) => {
        impl<$($T: Writable),+> seal::Bundle for ($($T,)+) {
            const COUNT: usize = <[&str]>::len(&[$(stringify!($T)),+]);

            fn type_ids(out: &mut [TypeId]) {
                $(out[$i] = TypeId::of::<$T>();)+
            }

            fn ids(components: &mut Components, ids: &mut [ComponentId]) {
                $(ids[$i] = components.id::<$T>();)+
            }

            fn push(self, table: &mut Table, ids: &[ComponentId]) {
                $(table.push(ids[$i], self.$i);)+
            }

            fn push_batch(
                first: Self,
                rest: impl Iterator<Item = Self>,
                table: &mut Table,
                positions: &[usize],
            ) -> usize {
                let [$($v),+] = table
                    .columns_mut()
                    .get_disjoint_mut([$(positions[$i]),+])
                    .expect("bundle has distinct component positions");
                $(let $v = $v.vec_mut::<$T>();)+
                let reserve = 1usize.saturating_add(rest.size_hint().0);
                $($v.reserve(reserve);)+
                $($v.push(first.$i);)+
                let mut count = 1usize;
                for item in rest {
                    $($v.push(item.$i);)+
                    count += 1;
                }
                count
            }

            fn register(world: &mut World) -> Result<()> {
                $(world.register::<$T>()?;)+
                Ok(())
            }
        }

        impl<$($T: Writable),+> Bundle for ($($T,)+) {}
    };
}

tuple_bundle!(A a 0);
tuple_bundle!(A a 0, B b 1);
tuple_bundle!(A a 0, B b 1, C c 2);
tuple_bundle!(A a 0, B b 1, C c 2, D d 3);
tuple_bundle!(A a 0, B b 1, C c 2, D d 3, E e 4);
tuple_bundle!(A a 0, B b 1, C c 2, D d 3, E e 4, F f 5);
tuple_bundle!(A a 0, B b 1, C c 2, D d 3, E e 4, F f 5, G g 6);
tuple_bundle!(A a 0, B b 1, C c 2, D d 3, E e 4, F f 5, G g 6, H h 7);

impl World {
    /// Frees vacant deleted-entity slots, drops kept undo values, and advances the world's serial
    /// and version so earlier inverses can no longer apply.
    fn retire_inverses(&mut self) {
        let mut free = vec![false; self.meta.len()];
        for &index in &self.free {
            free[index as usize] = true;
        }
        // Vacant or retired; a retired slot stays so.
        for (index, free) in (0..).zip(free) {
            if !free && self.meta[index as usize].location.is_none() {
                self.free_slot(index);
            }
        }
        self.kept.clear();
        self.serial = next_serial();
        self.version += 1;
    }
}

impl crate::WorldInternal for World {
    fn advance(&mut self) {
        self.change_tick.advance();
    }

    fn interpolation_resets(&self) -> u64 {
        self.reset_count
    }

    fn jumped_since(&self, entity: Entity, count: u64) -> bool {
        self.carried_since(entity, count)
    }

    fn begin_tick(&mut self) {
        self.tick_resets = self.reset_count;
        self.ticks_begun += 1;
        if self.ticks_begun.is_multiple_of(TRIMMED) {
            if self.room_tables.is_empty() {
                return;
            }
            let gives = self.room_bytes() > TRIM_ROOM as u64;
            let mut cursor = DenseCursor::default();
            while let Some(at) = cursor.next_one(&self.room_tables) {
                self.tables[at].trim(gives);
                if gives {
                    self.sync_table_room(at);
                }
            }
        }
    }

    fn turn_events(&mut self) {
        events::turn_events(self);
    }

    fn drop_deferred(&mut self) -> usize {
        deferred::drop_deferred(self)
    }

    fn renew(&mut self) {
        self.forget_all_marks();
        self.slot_lived.clear();
        self.life_runs.clear();
        self.life_tick = 0;
        self.retire_inverses();
    }

    fn apply(&mut self, operation: &mut ops::Operation) -> Result<Inverse> {
        World::apply(self, operation)
    }

    fn undo(&mut self, inverse: &mut Inverse) -> Result<()> {
        World::undo(self, inverse)
    }

    fn roll_back(&mut self, inverse: &mut Inverse) -> Result<()> {
        World::roll_back(self, inverse)
    }

    fn release(&mut self, inverse: Inverse) {
        self.release_inverse(inverse);
    }

    fn share_assets(&mut self, assets: &Arc<Assets>) {
        if !Arc::ptr_eq(&self.assets, assets) {
            self.assets.clone_from(assets);
        }
    }

    #[cfg(any(test, feature = "testing"))]
    fn assets_mut(&mut self) -> &mut Assets {
        Arc::make_mut(&mut self.assets)
    }

    fn mods_loaded(&mut self) {
        self.components.mods_loaded = true;
    }

    fn forget_types(&mut self, len: usize) {
        let forgotten = |id: &ComponentId| id.0 as usize >= len;
        if (self.tables.iter()).any(|table| table.components().iter().any(forgotten)) {
            let mut strip = Vec::new();
            for table in &self.tables {
                let ids: Vec<ComponentId> = table
                    .components()
                    .iter()
                    .copied()
                    .filter(forgotten)
                    .collect();
                if !ids.is_empty() {
                    for &entity in table.entities() {
                        for &id in &ids {
                            strip.push((entity, id));
                        }
                    }
                }
            }
            for (entity, id) in strip {
                if let Some(at) = self.location(entity)
                    && self.tables[at.table as usize].has(id)
                {
                    drop(self.take_out(entity, at, id));
                }
            }
            let mut remap = vec![u32::MAX; self.tables.len()];
            let mut kept = Vec::with_capacity(self.tables.len());
            for (old, table) in self.tables.drain(..).enumerate() {
                if table.components().iter().any(forgotten) {
                    debug_assert!(
                        table.entities().is_empty(),
                        "stripped every entity of forgotten types"
                    );
                } else {
                    remap[old] = kept.len() as u32;
                    kept.push(table);
                }
            }
            self.tables = kept;
            self.by_signature.retain(|signature, index| {
                let keep = !signature.iter().any(forgotten);
                if keep {
                    *index = remap[*index as usize];
                }
                keep
            });
            for slot in &mut self.meta {
                if let Some(at) = &mut slot.location {
                    at.table = remap[at.table as usize];
                }
            }
            for list in &mut self.by_component {
                list.clear();
            }
            for (index, table) in self.tables.iter().enumerate() {
                let index = index as u32;
                for &id in table.components() {
                    let at = id.0 as usize;
                    if self.by_component.len() <= at {
                        self.by_component.resize_with(at + 1, Vec::new);
                    }
                    self.by_component[at].push(index);
                }
            }
            self.non_empty.rebuild(&self.tables);
            self.rebuild_table_accounting();
            self.tables_shape = if self.tables.is_empty() {
                0
            } else {
                next_tables_shape()
            };
            self.retire_inverses();
        }
        self.query_cache
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.by_component.truncate(len);
        self.rows_per_component.truncate(len);
        for writes in self.component_writes.get_mut(len..).into_iter().flatten() {
            *writes = writes.wrapping_add(1);
        }
        self.components.forget(len);
        debug_assert!(
            (self.tables.iter().flat_map(Table::components))
                .all(|&id| self.components.name_of(id).is_some()),
            "no table holds a forgotten type"
        );
    }

    fn take_asks(&mut self) -> crate::asks::Asks {
        self.take_asks_internal()
    }

    fn take_asked_scene(&mut self) -> Option<String> {
        self.take_asked_scene_internal()
    }

    fn asks_scene(&self) -> bool {
        self.asks_scene_internal()
    }

    fn types_revision(&self) -> u64 {
        self.components.revision()
    }

    fn take_change_tick(&self) -> u64 {
        self.change_tick.take()
    }

    fn any_changed_since(&self, tick: u64) -> bool {
        self.tables.iter().any(|table| table.changed_since(tick))
    }

    fn component_tables_changed<T: Component>(&self, tick: u64) -> bool {
        let Some(id) = self.component::<T>() else {
            return false;
        };
        self.tables
            .iter()
            .any(|table| table.has(id) && table.changed_since(tick))
    }

    fn component_changed_since<T: Component>(&self, tick: u64) -> bool {
        let Some(id) = self.component::<T>() else {
            return false;
        };
        self.tables
            .iter()
            .any(|table| table.changed(id).is_some_and(|changed| changed.since(tick)))
    }

    fn entity_changed_since(&self, entity: Entity, tick: u64) -> bool {
        self.location(entity).is_some_and(|at| {
            self.tables[at.table as usize].row_changed_since(at.row as usize, tick)
        })
    }

    fn entities_changed_since(&self, tick: u64, out: &mut Vec<Entity>) {
        out.clear();
        let mut cursor = DenseCursor::default();
        while let Some(at) = cursor.next_one(&self.non_empty) {
            self.tables[at].push_changed_since(tick, out);
        }
    }

    fn lived_since(&self, tick: u64) -> bool {
        self.life_tick > tick
    }

    fn any_slot_lived_since(&self, slot_mask: &[u64], tick: u64) -> bool {
        if self.life_tick <= tick {
            return false;
        }
        for (block, &mask) in slot_mask.iter().enumerate() {
            if mask == 0 || self.life_runs.get(block).is_none_or(|&t| t <= tick) {
                continue;
            }
            let base = block * RUN;
            let mut bits = mask;
            while bits != 0 {
                let bit = bits.trailing_zeros() as usize;
                if self.slot_lived.get(base + bit).is_some_and(|&t| t > tick) {
                    return true;
                }
                bits &= bits - 1;
            }
        }
        false
    }

    #[cfg(feature = "dev")]
    fn prepare_saved_set(&self, owned: &[Entity], set: &mut scene::SavedSet) -> Result<()> {
        scene::prepare_saved_set(self, owned, set)
    }

    #[cfg(feature = "dev")]
    fn entity_matches_baseline(
        &self,
        set: &mut scene::SavedSet,
        id: EntityId,
        entity: Entity,
        expected: &str,
        scratch_out: &mut String,
    ) -> bool {
        scene::entity_matches_baseline(self, set, id, entity, expected, scratch_out)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;
    use std::iter;

    use super::hierarchy::tests::check_links;
    use super::id::splitmix64;
    use super::id::{check_ids, vacated};
    use super::ops::tests::fixture;
    use super::*;
    use crate::WorldInternal;
    use crate::reflect::Value;

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Index(u32);

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Marked;

    /// The change tick at which `entity`'s `T` last changed.
    fn changed_at<T: Component>(world: &World, entity: Entity) -> u64 {
        let at = world.location(entity).expect("alive");
        let table = &world.tables[at.table as usize];
        let id = world.component::<T>().expect("registered");
        table.changed(id).expect("it has one").row(at.row as usize)
    }

    /// `marked_since` finds the rows that each row's own tick finds, as rows change, leave and take
    /// leavers' places across runs.
    #[test]
    fn marked_since_finds_the_rows_marked_since_a_tick() {
        let mut world = World::default();
        let mut entities: Vec<Entity> = (0..300).map(|i| world.spawn(Index(i))).collect();
        let (mut state, mut marked) = (3u64, 0);
        for round in 0..30 {
            world.advance();
            let since = world.change_tick() - 1;
            for _ in 0..5 {
                let bits = splitmix64(&mut state);
                let at = (bits % entities.len() as u64) as usize;
                if bits & 0x100 == 0 {
                    world.get_mut::<Index>(entities[at]).expect("alive").0 += 1;
                } else {
                    world.despawn(entities.swap_remove(at)).expect("alive");
                }
            }
            if round % 3 == 0 {
                entities.push(world.spawn(Index(round)));
            }
            let id = world.component::<Index>().expect("registered");
            let table = &world.tables[world.location(entities[0]).expect("alive").table as usize];
            let marks = [table.changed(id).expect("it has one"), table.joined()];
            let len = table.entities().len();
            let found: Vec<usize> = marked_since(&marks, len, since).collect();
            let each = (0..len).filter(|&row| marks.iter().any(|m| m.row(row) > since));
            assert_eq!(found, each.collect::<Vec<_>>(), "round {round}");
            marked += found.len();
        }
        assert!(marked > 30, "{marked}");
    }

    /// Rows keep the tick they last changed at.
    ///
    /// - On spawn or a move into a table: in every column.
    /// - Through `get_mut`, `insert` or a set: in that component only.
    /// - Through a query's `&mut` term: in its column's rows only.
    ///
    /// A row keeps its ticks when it takes a leaver's place. A rewind changes every row.
    #[test]
    fn rows_keep_the_tick_they_last_changed_at() -> Result<()> {
        let mut world = World::default();
        let start = world.change_tick();
        let [a, b, c] = [0, 1, 2].map(|i| world.spawn((Index(i), crate::Transform::IDENTITY)));
        let snapshot = world.clone();
        let at = |world: &World, entity| {
            let index = changed_at::<Index>(world, entity) - start;
            (index, changed_at::<crate::Transform>(world, entity) - start)
        };
        assert_eq!([a, b, c].map(|entity| at(&world, entity)), [(0, 0); 3]);
        let index = world.component::<Index>().expect("registered");
        let table = &world.tables[world.location(a).expect("alive").table as usize];
        assert!(!table.changed(index).expect("it has one").since(start));

        world.advance();
        world.get_mut::<Index>(b).expect("it has one").0 = 9;
        world.advance();
        world.insert(c, Index(7))?;
        world.advance();
        world.set_field(a, "Transform", "translation.x", &Value::F64(2.5))?;
        assert_eq!(
            [a, b, c].map(|entity| at(&world, entity)),
            [(0, 3), (1, 0), (2, 0)],
        );
        let table = &world.tables[world.location(a).expect("alive").table as usize];
        assert!(table.changed(index).expect("it has one").since(start + 1));
        assert!(!table.changed(index).expect("it has one").since(start + 2));

        world.advance();
        for (_, transform) in world.query_mut::<(&Index, &mut crate::Transform)>() {
            transform.translation.y = 1.0;
        }
        assert_eq!(
            [a, b, c].map(|entity| at(&world, entity)),
            [(0, 4), (1, 4), (2, 4)],
        );

        world.advance();
        world.insert(b, Marked)?;
        assert_eq!(at(&world, b), (5, 5));
        assert_eq!(changed_at::<Marked>(&world, b) - start, 5);
        // `c` takes `a`'s row as `a` goes.
        world.despawn(a)?;
        assert_eq!(at(&world, c), (2, 4));

        world.rewind(&snapshot);
        // A rewind marks at the tick before the one it leaves, so marks after are past the hash's.
        let tick = world.change_tick() - 1 - start;
        assert!(tick > 5);
        assert_eq!(
            [a, b, c].map(|entity| at(&world, entity)),
            [(tick, tick); 3]
        );
        Ok(())
    }

    #[test]
    fn entities_keep_their_handles_and_ids_as_others_are_removed() {
        let mut world = World::default();
        let first: Vec<Entity> = (0..1000).map(|i| world.spawn(Index(i))).collect();
        let id = |world: &World, entity: Entity| world.id(entity).expect("alive");
        let ids: Vec<EntityId> = first.iter().map(|&entity| id(&world, entity)).collect();
        let gone = |i: usize| i.is_multiple_of(3);
        let marked = |i: usize| !gone(i) && i.is_multiple_of(5);
        for (i, &entity) in first.iter().enumerate() {
            if gone(i) {
                // The table's last row fills the gap.
                world.despawn(entity).expect("alive");
            } else if marked(i) {
                // Moves its row to another table.
                world.insert(entity, Marked).expect("alive");
            }
        }
        let second: Vec<Entity> = (1000..1400).map(|i| world.spawn(Index(i))).collect();
        let slots: HashSet<u32> = first.iter().map(|entity| entity.index).collect();
        let reused = second.iter().filter(|entity| slots.contains(&entity.index));
        assert_eq!(
            reused.count(),
            334,
            "the new entities take the freed slots first"
        );
        for (i, &entity) in first.iter().enumerate() {
            if gone(i) {
                assert!(!world.contains(entity), "{entity}");
                assert_eq!(world.get::<Index>(entity), None, "{entity}");
                assert_eq!(world.id(entity), None, "{entity}");
                assert_eq!(world.entity(ids[i]), None, "{entity}'s ID");
                let error = world.despawn(entity).expect_err("a dead entity");
                assert_eq!(error.code(), "ecs.no_entity");
                assert!(error.to_string().contains(&entity.to_string()), "{error}");
            } else {
                assert_eq!(world.get::<Index>(entity), Some(&Index(i as u32)));
                assert_eq!(world.get::<Marked>(entity).is_some(), marked(i), "{entity}");
                assert_eq!(world.id(entity), Some(ids[i]), "{entity}");
                assert_eq!(world.entity(ids[i]), Some(entity), "{entity}'s ID");
            }
        }
        for (i, &entity) in (1000..).zip(&second) {
            assert_eq!(world.get::<Index>(entity), Some(&Index(i)));
        }
        assert_eq!(world.query::<Entity>().count(), 1000 - 334 + 400);
        // Each drawn once, the new entities in reused slots among them.
        let seconds = second.iter().map(|&entity| id(&world, entity));
        let drawn: HashSet<EntityId> = ids.iter().copied().chain(seconds).collect();
        assert_eq!(drawn.len(), 1400);
        check_ids(&world);
    }

    #[test]
    fn a_slot_retires_rather_than_wrap() {
        let mut world = World::default();
        let first = world.spawn(Index(0));
        // As though its slot had held 4 billion entities.
        world.meta[first.index as usize].generation = NonZeroU32::MAX;
        let last = Entity {
            index: first.index,
            generation: NonZeroU32::MAX,
        };
        let id = world.id(last).expect("alive");
        world.despawn(last).expect("alive");
        assert_eq!(world.entity(id), None, "a retired slot's ID");
        check_ids(&world);
        let next = world.spawn(Index(1));
        assert_ne!(next.index, last.index, "a retired slot takes no entity");
        for entity in [first, last] {
            assert!(!world.contains(entity), "{entity}");
            assert_eq!(world.get::<Index>(entity), None, "{entity}");
            let error = world.despawn(entity).expect_err("a dead entity");
            assert_eq!(error.code(), "ecs.no_entity");
        }
        assert_eq!(world.get::<Index>(next), Some(&Index(1)));
    }

    /// Clearing frees every slot that held an entity, or that a log kept for a deleted one, under
    /// its next generation, after the free ones. A slot at its highest generation retires. No old
    /// handle names an entity after, and no ID is drawn again. The component types stay. The
    /// world is another and refuses the log's entries.
    #[test]
    fn clearing_the_world_frees_every_slot_and_keeps_the_types() {
        let mut x = fixture();
        let worn = x.world.spawn(Index(0));
        let worn_id = x.world.id(worn).expect("alive");
        // As though its slot had held 4 billion entities.
        x.world.meta[worn.slot()].generation = NonZeroU32::MAX;
        x.world.despawn(x.g).expect("alive");
        let mut log = Log::default();
        let delete = Operation::Delete { entity: x.id(x.a) };
        log.apply(&mut x.world, delete).expect("deleted");
        assert_eq!(vacated(&x.world), 5, "a and its descendants, kept");
        let handles = [x.g, x.r, x.a, x.s, x.b, x.c, x.d, x.e, x.f];
        let mut ids: HashSet<EntityId> = handles.iter().map(|&entity| x.id(entity)).collect();
        ids.insert(worn_id);
        let types: Vec<String> = x.world.component_types().map(str::to_owned).collect();
        let serial = x.world.serial();
        let world = &mut x.world;
        world.clear();
        assert_ne!(world.serial(), serial);
        check_ids(world);
        check_links(world);
        assert_eq!(world.entities(None).expect("every entity").len(), 0);
        for entity in handles.into_iter().chain([worn]) {
            assert!(!world.contains(entity), "{entity}");
        }
        assert!(ids.iter().all(|&id| world.entity(id).is_none()));
        let listed = world.component_types().map(str::to_owned);
        assert!(listed.eq(types), "the component types");
        // g's slot, freed before, then the others in slot order, those the log kept among them.
        // The worn slot retired.
        let slots = handles.map(|entity| entity.index);
        assert_eq!(world.free, slots);
        assert_eq!(vacated(world), 0, "the slots the log kept");
        // Its entries are another world's: refused, not put back, and cleared, freeing nothing.
        let error = log.undo(world).expect_err("another world's");
        assert_eq!(error.code(), "ops.other_world", "{error}");
        log.clear(world);
        assert_eq!(world.free, slots, "freed once");
        // The freed slots take new entities, under handles and IDs of their own. Then a new slot
        // does, never the retired one.
        let spawned: Vec<Entity> = (1..11).map(|i| world.spawn(Index(i))).collect();
        assert_eq!(
            spawned.last().map(|entity| entity.index),
            Some(worn.index + 1)
        );
        for &entity in &spawned {
            assert!(!handles.contains(&entity), "{entity}");
            let id = world.id(entity).expect("alive");
            assert!(!ids.contains(&id), "{id} drawn again");
        }
        check_ids(world);
        check_links(world);
    }

    /// Renewing frees each slot a log kept for a deleted entity, under its next generation, and
    /// lets its ID go. Entities stay as they were. The world is another, its version moved on, and
    /// it refuses the log's entries.
    #[cfg(feature = "dev")]
    #[test]
    fn renewing_the_world_frees_what_logs_kept_and_keeps_the_entities() {
        let mut x = fixture();
        let mut log = Log::default();
        let a = x.id(x.a);
        log.apply(&mut x.world, Operation::Delete { entity: a })
            .expect("deleted");
        assert_eq!(vacated(&x.world), 5, "a and its descendants, kept");
        let (hash, (serial, version)) = (x.world.hash(), x.world.version());
        let living = x.world.entities(None).expect("every entity").len();
        x.world.renew();
        let world = &mut x.world;
        assert_eq!((world.hash(), vacated(world)), (hash, 0));
        assert_eq!(world.entities(None).expect("every entity").len(), living);
        let (renewed, moved_on) = world.version();
        assert!(renewed != serial && moved_on > version);
        check_ids(world);
        check_links(world);
        let error = log.undo(world).expect_err("another world's");
        assert_eq!(error.code(), "ops.other_world", "{error}");
        assert_eq!(world.entity(a), None);
        // The freed slots take new entities, under handles of their own.
        let taken = [x.a, x.b, x.c, x.d, x.e];
        let spawned: Vec<Entity> = (0..5).map(|i| world.spawn(Index(i))).collect();
        let mut slots: Vec<u32> = spawned.iter().map(|entity| entity.index).collect();
        slots.sort_unstable();
        assert_eq!(slots, taken.map(|entity| entity.index));
        assert!(spawned.iter().all(|entity| !taken.contains(entity)));
        log.clear(world);
        check_ids(world);
    }

    /// A reset belongs only to its slot and changes neither the hash nor the version, which
    /// drawing sorts by. Snapshots keep it and the count. A slot's next entity starts without its
    /// last entity's reset.
    #[test]
    fn a_reset_touches_its_slot_alone() {
        let mut world = World::seeded(1);
        let [reset, other] = [0, 1].map(|i| world.spawn(Index(i)));
        let (hash, version) = (world.hash(), world.version());
        let before = world.resets();
        world.reset_interpolation(reset).expect("alive");
        assert!(world.reset_since(reset, before));
        assert!(!world.reset_since(other, before));
        assert!(!world.reset_since(reset, world.resets()), "not since");
        assert_eq!((world.hash(), world.version()), (hash, version));

        let snapshot = world.clone();
        assert!(snapshot.reset_since(reset, before), "in the snapshot");
        assert_eq!(snapshot.resets(), world.resets(), "the snapshot's count");
        let more = world.spawn(Index(2));
        world.reset_interpolation(more).expect("alive");
        // Restored with fewer slots than it had, then given more again.
        world.clone_from(&snapshot);
        assert!(world.reset_since(reset, before), "restored");
        let again = world.spawn(Index(3));
        assert!(!world.reset_since(again, before), "a slot made again");
        world.reset_interpolation(again).expect("alive");
        assert!(world.reset_since(again, snapshot.resets()));

        world.despawn(reset).expect("alive");
        let error = world.reset_interpolation(reset).expect_err("a dead entity");
        assert_eq!(error.code(), "ecs.no_entity");
        let next = world.spawn(Index(4));
        assert_eq!(next.slot(), reset.slot(), "the slot freed");
        assert!(!world.reset_since(next, 0), "its last entity's reset");
    }

    /// A teleport moves an entity and jumps it with what it carries, until the next tick. An entity
    /// without a transform, or gone, is refused.
    #[test]
    fn a_teleport_jumps_what_it_carries_for_its_tick() {
        let mut world = World::seeded(1);
        let [body, child, other] = [0; 3].map(|_| world.spawn(Transform::IDENTITY));
        world.set_parent(child, Some(body)).expect("alive");
        let to = Transform::from_xyz(3.0, 2.0, 1.0);
        world.begin_tick();
        world.teleport(body, to).expect("alive");
        assert_eq!(world.get::<Transform>(body), Some(&to));
        let jumped = |world: &World| [body, child, other].map(|entity| world.jumped(entity));
        assert_eq!(jumped(&world), [true, true, false]);
        world.begin_tick();
        assert_eq!(jumped(&world), [false; 3], "a tick later");
        assert!(world.jumped_since(child, 0));

        let bare = world.spawn(Index(0));
        let refused = world.teleport(bare, to).expect_err("no transform");
        assert_eq!(refused.code(), "reflect.missing_component");
        world.despawn(body).expect("alive");
        let refused = world.teleport(body, to).expect_err("gone");
        assert_eq!(refused.code(), "ecs.no_entity");
        assert!(!world.jumped(body));
    }

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct A(u32);

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct B(u64);

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct C;

    /// Not `Copy`, and on the heap, so a value dropped or cloned where it should move shows.
    #[derive(Clone, Debug, PartialEq, Component)]
    struct D(String);

    #[derive(Clone, Debug, Default, PartialEq)]
    struct Has {
        a: Option<A>,
        b: Option<B>,
        c: bool,
        d: Option<D>,
        parent: Option<Entity>,
        id: Option<EntityId>,
    }

    impl Has {
        fn of(world: &World, entity: Entity) -> Self {
            Self {
                a: world.get(entity).copied(),
                b: world.get(entity).copied(),
                c: world.get::<C>(entity).is_some(),
                d: world.get(entity).cloned(),
                parent: world.get::<Parent>(entity).map(|parent| parent.0),
                id: world.id(entity),
            }
        }
    }

    /// Saves every root and loads the scene into another world (types registered in another
    /// order, slots freed). Then checks against the model: each entity by ID with components and
    /// parent, children in ID order, `world`'s content hash, and a save that matches the first.
    fn scene_matches_the_model(world: &World, live: &[(Entity, Has)], step: usize) {
        let roots = live.iter().filter(|(_, has)| has.parent.is_none());
        let roots: Vec<Entity> = roots.map(|&(entity, _)| entity).collect();
        let text = world
            .save_scene(&roots)
            .unwrap_or_else(|error| panic!("step {step}: {error}"));
        let mut other = World::seeded(step as u64);
        let registered = [
            other.register::<D>(),
            other.register::<C>(),
            other.register::<B>(),
            other.register::<A>(),
        ];
        registered
            .into_iter()
            .for_each(|done| done.expect("registered"));
        let spare: Vec<Entity> = (0..step % 7).map(|_| other.spawn(())).collect();
        for entity in spare {
            other.despawn(entity).expect("alive");
        }
        let loaded = other
            .load_scene(&text)
            .unwrap_or_else(|error| panic!("step {step}: {error}"));
        check_ids(&other);
        check_links(&other);
        let content = |world: &World| world.hash().content;
        assert_eq!(content(&other), content(world), "step {step}: the content");
        assert_eq!(
            other.save_scene(&loaded).expect("saved"),
            text,
            "step {step}"
        );
        assert_eq!(other.query::<Entity>().count(), live.len(), "step {step}");
        let copy = |entity: Entity| {
            let id = world.id(entity).expect("alive");
            other.entity(id).expect("loaded")
        };
        let ids = |world: &World, entity| -> Vec<EntityId> {
            let children = world.children(entity).expect("alive");
            children
                .map(|child| world.id(child).expect("alive"))
                .collect()
        };
        for (entity, has) in live {
            let expected = Has {
                parent: has.parent.map(copy),
                ..has.clone()
            };
            assert_eq!(
                Has::of(&other, copy(*entity)),
                expected,
                "{entity} at step {step}"
            );
            let mut kids = ids(world, *entity);
            kids.sort();
            assert_eq!(
                ids(&other, copy(*entity)),
                kids,
                "{entity}'s children at step {step}"
            );
        }
    }

    /// SplitMix64, seeded, so a test takes the same steps every run.
    pub(super) struct Rng(pub(super) u64);

    impl Rng {
        pub(super) fn below(&mut self, n: usize) -> usize {
            (splitmix64(&mut self.0) % n as u64) as usize
        }
    }

    /// Takes random steps and checks the world against a model after each.
    ///
    /// The steps spawn, despawn, give, take, change through queries and by name, set parents, and
    /// now and then clear. The checks cover each living entity's components, parent and ID, and
    /// when it became its parent's child.
    #[test]
    fn the_world_matches_a_model() {
        // Seeded, so its IDs are the same every run too.
        let mut world = World::seeded(0x5eed);
        let mut rng = Rng(7);
        let mut live: Vec<(Entity, Has)> = Vec::new();
        let mut dead: Vec<(Entity, EntityId)> = Vec::new();
        // Each ID drawn. No ID is drawn again.
        let mut seen = HashSet::new();
        let mut spawned = |world: &World, entity: Entity, mut has: Has| {
            let id = world.id(entity).expect("alive");
            assert!(seen.insert(id), "{id} drawn twice");
            has.id = Some(id);
            (entity, has)
        };
        // The step at which each child became its parent's, which orders its siblings.
        let mut joined: HashMap<Entity, usize> = HashMap::new();
        // How many steps cleared the world.
        let mut cleared = 0;
        // Order A, C, B, D puts C's column between A's and B's. So a query of B then A takes them
        // out of the tables' order.
        let first = world.spawn((A(0), C, B(0), D("0".to_owned())));
        let all = |n: u32| Has {
            a: Some(A(n)),
            b: Some(B(n.into())),
            c: true,
            d: Some(D(n.to_string())),
            parent: None,
            id: None,
        };
        live.push(spawned(&world, first, all(0)));
        for step in 1..2000 {
            let n = step as u32;
            match rng.below(11) {
                0 | 1 if live.len() < 200 => {
                    let (entity, has) = match rng.below(6) {
                        0 => (world.spawn(()), Has::default()),
                        1 => (
                            world.spawn(A(n)),
                            Has {
                                a: Some(A(n)),
                                ..Has::default()
                            },
                        ),
                        2 => {
                            let has = Has {
                                a: Some(A(n)),
                                b: Some(B(n.into())),
                                ..Has::default()
                            };
                            (world.spawn((B(n.into()), A(n))), has)
                        }
                        3 => {
                            let has = Has {
                                b: Some(B(n.into())),
                                c: true,
                                ..Has::default()
                            };
                            (world.spawn((C, B(n.into()))), has)
                        }
                        4 => {
                            let has = Has {
                                c: true,
                                d: Some(D(n.to_string())),
                                ..Has::default()
                            };
                            (world.spawn((D(n.to_string()), C)), has)
                        }
                        _ => (
                            world.spawn((A(n), C, B(n.into()), D(n.to_string()))),
                            all(n),
                        ),
                    };
                    live.push(spawned(&world, entity, has));
                }
                2 if rng.below(40) == 0 => {
                    // Every entity at once.
                    let serial = world.serial();
                    world.clear();
                    assert_ne!(world.serial(), serial, "step {step}");
                    let gone = live.drain(..).map(|(entity, has)| (entity, has.id));
                    dead.extend(
                        gone.map(|(entity, id)| (entity, id.expect("drawn as it spawned"))),
                    );
                    cleared += 1;
                }
                2 if !live.is_empty() => {
                    // With its descendants.
                    let entity = live[rng.below(live.len())].0;
                    world.despawn(entity).expect("alive");
                    let mut gone = vec![entity];
                    let mut next = 0;
                    while let Some(&parent) = gone.get(next) {
                        let children = live.iter().filter(|(_, has)| has.parent == Some(parent));
                        gone.extend(children.map(|&(child, _)| child));
                        next += 1;
                    }
                    let id = |entity: &Entity| {
                        let found = live.iter().find(|(other, _)| other == entity);
                        found
                            .and_then(|(_, has)| has.id)
                            .expect("drawn as it spawned")
                    };
                    let gone: Vec<(Entity, EntityId)> = gone.iter().map(|e| (*e, id(e))).collect();
                    live.retain(|(entity, _)| gone.iter().all(|(gone, _)| gone != entity));
                    dead.extend(gone);
                }
                3 if !dead.is_empty() => {
                    let entity = dead[rng.below(dead.len())].0;
                    let code = |error: Error| error.code();
                    assert_eq!(
                        world.despawn(entity).map_err(code),
                        Err(codes::ECS_NO_ENTITY)
                    );
                    let inserted = world.insert(entity, A(n)).map_err(code);
                    assert_eq!(inserted, Err(codes::ECS_NO_ENTITY));
                    let removed = world.remove::<A>(entity).map_err(code);
                    assert_eq!(removed, Err(codes::ECS_NO_ENTITY));
                    assert_eq!(world.get_mut::<A>(entity), None);
                    let orphaned = world.set_parent(entity, None).map_err(code);
                    assert_eq!(orphaned, Err(codes::ECS_NO_ENTITY));
                    if let Some(&(child, _)) = live.first() {
                        let adopted = world.set_parent(child, Some(entity)).map_err(code);
                        assert_eq!(adopted, Err(codes::ECS_NO_ENTITY));
                    }
                }
                4 if !live.is_empty() => {
                    let picked = rng.below(live.len());
                    let (entity, has) = &mut live[picked];
                    let inserted = match rng.below(4) {
                        0 => world.insert(*entity, *has.a.insert(A(n))),
                        1 => world.insert(*entity, *has.b.insert(B(n.into()))),
                        2 => {
                            has.c = true;
                            world.insert(*entity, C)
                        }
                        _ => world.insert(*entity, has.d.insert(D(n.to_string())).clone()),
                    };
                    inserted.expect("alive");
                }
                5 if !live.is_empty() => {
                    let picked = rng.below(live.len());
                    let (entity, has) = &mut live[picked];
                    let entity = *entity;
                    match rng.below(4) {
                        0 => assert_eq!(world.remove(entity).expect("alive"), has.a.take()),
                        1 => assert_eq!(world.remove(entity).expect("alive"), has.b.take()),
                        2 => {
                            let removed = world.remove::<C>(entity).expect("alive");
                            assert_eq!(removed.is_some(), mem::take(&mut has.c));
                        }
                        _ => assert_eq!(world.remove(entity).expect("alive"), has.d.take()),
                    }
                }
                6 => {
                    // Terms out of the tables' order, with an entity among them. Each way of
                    // writing (a `for` loop, `for_each`, or one then `for_each`) takes rows
                    // differently.
                    let mut found = Vec::new();
                    let mut write = |(b, entity, a): (&mut B, Entity, &mut A)| {
                        b.0 += 1;
                        a.0 += 1;
                        found.push(entity);
                    };
                    let mut query = world.query_mut::<(&mut B, Entity, &mut A)>();
                    match rng.below(3) {
                        0 => {
                            for item in query {
                                write(item);
                            }
                        }
                        1 => query.for_each(write),
                        _ => {
                            if let Some(item) = query.next() {
                                write(item);
                            }
                            query.for_each(write);
                        }
                    }
                    let mut expected = Vec::new();
                    for (entity, has) in &mut live {
                        if let (Some(a), Some(b)) = (&mut has.a, &mut has.b) {
                            a.0 += 1;
                            b.0 += 1;
                            expected.push(*entity);
                        }
                    }
                    found.sort();
                    expected.sort();
                    assert_eq!(found, expected, "step {step}");
                }
                7 if !live.is_empty() => {
                    let picked = rng.below(live.len());
                    let (entity, has) = &mut live[picked];
                    if let Some(d) = world.get_mut::<D>(*entity) {
                        d.0.push('!');
                    }
                    if let Some(d) = &mut has.d {
                        d.0.push('!');
                    }
                }
                9 if !dead.is_empty() && rng.below(4) == 0 => {
                    let entity = dead[rng.below(dead.len())].0;
                    let set = world.set_field(entity, "A", "0", &Value::UInt(n.into()));
                    let error = set.expect_err("a dead entity");
                    assert_eq!(error.code(), "ecs.no_entity", "{entity} at step {step}");
                    // By its handle, never by the ID of the entity now in its slot.
                    let message = error.to_string();
                    assert!(message.contains(&entity.to_string()), "{message}");
                    let occupant = live.iter().find(|(other, _)| other.index == entity.index);
                    if let Some((_, has)) = occupant {
                        let id = has.id.expect("drawn as it spawned").to_string();
                        assert!(!message.contains(&id), "{message}");
                    }
                }
                9 if !live.is_empty() => {
                    // Like tools set fields, on an entity with the component or without it.
                    let picked = rng.below(live.len());
                    let (entity, has) = &mut live[picked];
                    let (component, value, old) = match rng.below(3) {
                        0 => {
                            let old = has.a.as_mut().map(|a| mem::replace(&mut a.0, n).into());
                            ("A", Value::UInt(n.into()), old.map(Value::UInt))
                        }
                        1 => {
                            let old = has.b.as_mut().map(|b| mem::replace(&mut b.0, n.into()));
                            ("B", Value::UInt(n.into()), old.map(Value::UInt))
                        }
                        _ => {
                            let text = n.to_string();
                            let old = has.d.as_mut().map(|d| mem::replace(&mut d.0, text.clone()));
                            ("D", Value::String(text), old.map(Value::String))
                        }
                    };
                    let set = world.set_field(*entity, component, "0", &value);
                    let expected = old.ok_or(codes::REFLECT_MISSING_COMPONENT);
                    assert_eq!(set.map_err(|error| error.code()), expected, "step {step}");
                    let got = world.get_field(*entity, component, "0").ok();
                    assert_eq!(got, expected.is_ok().then_some(value), "step {step}");
                }
                10 if !live.is_empty() => {
                    // A parent, or none. A cycle, as the model predicts it, is refused.
                    let child = live[rng.below(live.len())].0;
                    let parent = match rng.below(4) {
                        0 => None,
                        _ => Some(live[rng.below(live.len())].0),
                    };
                    let parent_of = |entity: Entity| {
                        let found = live.iter().find(|&&(other, _)| other == entity);
                        found.and_then(|(_, has)| has.parent)
                    };
                    let mut up = iter::successors(parent, |&at| parent_of(at));
                    let cycle = up.any(|ancestor| ancestor == child);
                    let old = parent_of(child);
                    let set = world.set_parent(child, parent);
                    if cycle {
                        let code = set.map_err(|error| error.code());
                        assert_eq!(code, Err(codes::ECS_PARENT_CYCLE), "step {step}");
                    } else {
                        assert_eq!(set.expect("no cycle"), old, "step {step}");
                        if parent != old {
                            let at = live.iter_mut().find(|(entity, _)| *entity == child);
                            at.expect("alive").1.parent = parent;
                            joined.insert(child, step);
                        }
                    }
                    let by_name = Value::Entity(child);
                    let set = world.set_field(child, "Parent", "0", &by_name);
                    let code = set.map_err(|error| error.code());
                    assert_eq!(code, Err(codes::REFLECT_READ_ONLY), "step {step}");
                }
                8 => {
                    // A query of one term, in a `for` loop, through `for_each` or through
                    // `par_for_each`.
                    let query = world.query_mut::<&mut B>();
                    match rng.below(3) {
                        0 => {
                            for b in query {
                                b.0 += 1;
                            }
                        }
                        1 => query.for_each(|b| b.0 += 1),
                        _ => query.par_for_each(|b| b.0 += 1),
                    }
                    for (_, has) in &mut live {
                        if let Some(b) = &mut has.b {
                            b.0 += 1;
                        }
                    }
                }
                _ => {}
            }

            for (entity, has) in &live {
                assert_eq!(Has::of(&world, *entity), *has, "{entity} at step {step}");
                let id = has.id.expect("drawn as it spawned");
                assert_eq!(world.entity(id), Some(*entity), "{id} at step {step}");
            }
            check_links(&world);
            check_ids(&world);
            #[cfg(debug_assertions)]
            world.assert_query_index_consistent();
            if step % 100 == 0 {
                scene_matches_the_model(&world, &live, step);
            }
            // Each parent's children in the order they became its.
            let mut children: Vec<(Entity, usize, Entity)> = live
                .iter()
                .filter_map(|&(child, ref has)| Some((has.parent?, joined[&child], child)))
                .collect();
            children.sort();
            for siblings in children.chunk_by(|a, b| a.0 == b.0) {
                let parent = siblings[0].0;
                let listed: Vec<Entity> = world.children(parent).expect("alive").collect();
                let expected: Vec<Entity> = siblings.iter().map(|&(_, _, child)| child).collect();
                assert_eq!(listed, expected, "{parent}'s children at step {step}");
            }
            // Every dead entity now and then, and some of them every step.
            let checked: Vec<(Entity, EntityId)> = if step % 100 == 0 {
                dead.clone()
            } else {
                let recent = dead.iter().rev().take(64).copied();
                let some = (0..16.min(dead.len())).map(|_| dead[rng.below(dead.len())]);
                recent.chain(some).collect()
            };
            for (entity, id) in checked {
                assert!(!world.contains(entity), "{entity} at step {step}");
                assert_eq!(world.entity(id), None, "{id} at step {step}");
                assert_eq!(
                    Has::of(&world, entity),
                    Has::default(),
                    "{entity} at step {step}"
                );
            }
            // All one by one, or the first and then the rest through `for_each`.
            let mut query = world
                .query::<(Entity, &A)>()
                .map(|(entity, a)| (entity, *a));
            let mut found: Vec<(Entity, A)> = if rng.below(2) == 0 {
                query.by_ref().collect()
            } else {
                query.next().into_iter().collect()
            };
            query.for_each(|item| found.push(item));
            let mut expected: Vec<(Entity, A)> = live
                .iter()
                .filter_map(|(entity, has)| Some((*entity, has.a?)))
                .collect();
            found.sort_by_key(|&(entity, _)| entity);
            expected.sort_by_key(|&(entity, _)| entity);
            assert_eq!(found, expected, "step {step}");
            assert_eq!(world.query::<Entity>().count(), live.len(), "step {step}");
            let listed = world.entities(None).expect("every entity");
            assert_eq!(listed.len(), live.len(), "step {step}");
            assert_eq!(
                world.query_mut::<Entity>().count(),
                live.len(),
                "step {step}"
            );
        }
        assert!(cleared > 0, "no step cleared the world");
    }

    #[test]
    #[should_panic(expected = "a query names `gg_world::ecs::tests::A` twice")]
    fn a_query_of_a_component_twice_is_a_bug() {
        let mut world = World::default();
        world.spawn(A(0));
        let _ = world.query_mut::<(&mut A, &mut A)>();
    }

    #[test]
    #[should_panic(expected = "a query names `gg_world::ecs::tests::A` twice")]
    fn a_query_of_a_component_twice_is_a_bug_before_any_entity_has_it() {
        let mut world = World::default();
        let _ = world.query_mut::<(Entity, &A, &mut A)>();
    }

    #[test]
    #[should_panic(expected = "a bundle has `A` twice")]
    fn a_bundle_of_a_component_twice_is_a_bug() {
        World::default().spawn((A(0), B(0), A(1)));
    }

    #[test]
    fn spawn_batch_matches_loop_spawn_exactly() {
        // Empty iterator makes zero mutations.
        let mut untouched = World::seeded(11);
        let before = (
            untouched.version(),
            untouched.tables().len(),
            untouched.slots(),
            untouched.stream_state(),
            untouched.types_revision(),
        );
        assert!(untouched.spawn_batch(iter::empty::<(A, B)>()).is_empty());
        assert_eq!(
            (
                untouched.version(),
                untouched.tables().len(),
                untouched.slots(),
                untouched.stream_state(),
                untouched.types_revision(),
            ),
            before
        );

        // Duplicate component types panic even when the iterator is empty, with exact message.
        let mut dup_world = World::seeded(12);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dup_world.spawn_batch(iter::empty::<(A, B, A)>())
        }));
        let payload = panicked.expect_err("duplicate component type must panic");
        let message = payload
            .downcast_ref::<String>()
            .map(String::as_str)
            .or_else(|| payload.downcast_ref::<&str>().copied())
            .unwrap_or("");
        assert_eq!(
            message,
            "a bundle has `A` twice, but an entity has one of each component"
        );

        // Mid-iterator panic rolls back pushed column elements cleanly.
        let mut rollback_world = World::seeded(13);
        let existing = rollback_world.spawn((A(10), B(20), D("keep".to_owned())));
        let before_hash = rollback_world.hash();
        let before_version = rollback_world.version();
        let rolled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            rollback_world.spawn_batch((0..5u32).map(|i| {
                assert!(i < 3, "boom mid-batch");
                (A(i), B(u64::from(i)), D(format!("item-{i}")))
            }));
        }));
        assert!(rolled.is_err());
        assert_eq!(rollback_world.version(), before_version);
        assert_eq!(rollback_world.hash(), before_hash);
        check_ids(&rollback_world);
        let after = rollback_world.spawn((A(99), B(100), D("after".to_owned())));
        assert_eq!(rollback_world.get::<A>(existing), Some(&A(10)));
        assert_eq!(rollback_world.get::<D>(after), Some(&D("after".to_owned())));
        check_ids(&rollback_world);

        // Slot-cap boundary check matches `take_slot` (`0..u32::MAX` valid indices).
        let cap = u32::MAX as usize;
        assert_eq!(checked_slot_end(cap - 1, 0, 1), Some(cap));
        assert_eq!(checked_slot_end(cap, 0, 1), None);
        assert_eq!(checked_slot_end(cap, 3, 3), Some(cap));
        assert_eq!(checked_slot_end(cap, 3, 4), None);
        assert_eq!(checked_slot_end(1, 0, usize::MAX), None);

        // Parity against loop `spawn` across free-slot reuse, resets, active hash cache,
        // collisions/reseeds, and 0/1/multi-component bundles.
        let setup = |seed: u64| {
            let mut world = World::seeded(seed);
            // Register in reverse order so tuple positions differ from column positions.
            world.register::<D>().expect("registered");
            world.register::<C>().expect("registered");
            world.register::<B>().expect("registered");
            world.register::<A>().expect("registered");
            // Seed a living entity whose ID will collide with a later stream draw.
            let mut probe = IdStream::new(seed);
            for _ in 0..40 {
                let _ = probe.draw();
            }
            let clash = probe.draw();
            let scene = format!("(entities: {{\"{clash}\": (A: (7))}})\n");
            world.load_scene(&scene).expect("loaded");
            let initial: Vec<Entity> = (0..25)
                .map(|i| world.spawn((A(i), B(u64::from(i)), C, D(format!("init-{i}")))))
                .collect();
            for &entity in initial.iter().step_by(3) {
                world.reset_interpolation(entity).expect("alive");
                world.despawn(entity).expect("alive");
            }
            // Populate `Hashed` on existing tables so `Hashed::push_many` is exercised.
            let _ = world.hash();
            world.advance();
            world
        };
        let mut batched = setup(77);
        let mut looped = setup(77);

        let units_b = batched.spawn_batch(iter::repeat_n((), 30));
        let units_l: Vec<Entity> = (0..30).map(|_| looped.spawn(())).collect();
        assert_eq!(units_b, units_l);

        let bare_b = batched.spawn_batch((0..40u32).map(A));
        let bare_l: Vec<Entity> = (0..40u32).map(|i| looped.spawn(A(i))).collect();
        assert_eq!(bare_b, bare_l);

        let one_b = batched.spawn_batch((0..15u32).map(|i| (B(u64::from(i)),)));
        let one_l: Vec<Entity> = (0..15u32)
            .map(|i| looped.spawn((B(u64::from(i)),)))
            .collect();
        assert_eq!(one_b, one_l);

        let tuple_b = batched
            .spawn_batch((0..150u32).map(|i| (A(i), B(u64::from(i) * 3), C, D(format!("v-{i}")))));
        let tuple_l: Vec<Entity> = (0..150u32)
            .map(|i| looped.spawn((A(i), B(u64::from(i) * 3), C, D(format!("v-{i}")))))
            .collect();
        assert_eq!(tuple_b, tuple_l);

        check_ids(&batched);
        assert_eq!(batched.version().1, looped.version().1);
        assert_eq!(batched.stream_state(), looped.stream_state());
        assert_eq!(batched.hash(), looped.hash());
        assert_eq!(batched.hash_afresh(None), batched.hash());
        assert_eq!(batched.tables().len(), looped.tables().len());
        for (tb, tl) in batched.tables().iter().zip(looped.tables()) {
            assert_eq!(tb.entities(), tl.entities());
            assert_eq!(tb.is_id_sorted(), tl.is_id_sorted());
        }
        for &entity in units_b.iter().chain(&bare_b).chain(&one_b).chain(&tuple_b) {
            assert_eq!(batched.id(entity), looped.id(entity));
            assert_eq!(Has::of(&batched, entity), Has::of(&looped, entity));
            assert_eq!(
                batched.reset_since(entity, 0),
                looped.reset_since(entity, 0)
            );
            assert_eq!(
                batched.slot_lived_since(entity.slot(), 0),
                looped.slot_lived_since(entity.slot(), 0)
            );
        }
    }

    #[test]
    fn table_id_sorted_tracks_appends_removals_and_copies() {
        let mut world = World::seeded(19);
        world.register::<A>().expect("registered");
        world.register::<B>().expect("registered");

        // Canonical ascending IDs load as sorted.
        let scene = "(entities: {\
            \"0000000000000001\": (A: (1)),\
            \"0000000000000002\": (A: (2)),\
            \"0000000000000003\": (A: (3)),\
            \"0000000000000004\": (A: (4)),\
            \"0000000000000005\": (A: (5)),\
        })\n";
        let loaded = world.load_scene(scene).expect("loaded");
        let t_a = world.location(loaded[0]).expect("alive").table as usize;
        assert!(world.tables()[t_a].is_id_sorted());

        // Clone, clone_from, and copy_to_draw preserve `is_id_sorted`.
        let cloned = world.clone();
        assert!(cloned.tables()[t_a].is_id_sorted());
        let mut draw_copy = World::default();
        let drawn = draw_copy.copy_to_draw(&mut world, None);
        assert!(draw_copy.tables()[t_a].is_id_sorted());

        // Removing the tail keeps ascending order.
        world.despawn(loaded[4]).expect("alive");
        assert!(world.tables()[t_a].is_id_sorted());

        // Removing the second-to-last row swaps the tail into its place, preserving order.
        world.despawn(loaded[2]).expect("alive");
        assert!(world.tables()[t_a].is_id_sorted());

        // Appending a strictly greater ID keeps ascending order.
        world
            .load_scene("(entities: {\"000000000000000a\": (A: (10))})\n")
            .expect("loaded");
        assert!(world.tables()[t_a].is_id_sorted());

        // Moving rows into another table in ascending ID order keeps destination sorted; moving
        // an earlier row breaks source order.
        world.insert(loaded[1], B(2)).expect("alive");
        let t_ab = world.location(loaded[1]).expect("alive").table as usize;
        assert!(world.tables()[t_ab].is_id_sorted());
        // Source had [1, 2, 4, 10]; removing row 1 swapped 10 into row 1 -> [1, 10, 4] (unsorted).
        assert!(!world.tables()[t_a].is_id_sorted());

        // Packed save/load preserves sortedness flags (t_a is [1, 10, 4], t_ab is [2]).
        let mut bytes = Vec::new();
        world.save_packed(&mut bytes, None, false).expect("saved");
        let mut restored = World::seeded(1);
        restored.register::<A>().expect("registered");
        restored.register::<B>().expect("registered");
        restored.load_packed(&bytes, true).expect("loaded");
        assert_eq!(
            restored.tables()[t_a].is_id_sorted(),
            world.tables()[t_a].is_id_sorted()
        );
        assert_eq!(
            restored.tables()[t_ab].is_id_sorted(),
            world.tables()[t_ab].is_id_sorted()
        );

        // `copy_to_draw` and `clone` propagate `false` for `t_a` and `true` for `t_ab`.
        let drawn = draw_copy.copy_to_draw(&mut world, Some(drawn));
        assert!(!draw_copy.tables()[t_a].is_id_sorted());
        assert!(draw_copy.tables()[t_ab].is_id_sorted());
        assert!(!world.clone().tables()[t_a].is_id_sorted());

        // Moving a smaller ID after a larger ID into `t_ab` marks `t_ab` unsorted, and a
        // same-shape `copy_to_draw` (`copy_stale`) propagates it.
        world.insert(loaded[0], B(1)).expect("alive");
        assert!(!world.tables()[t_ab].is_id_sorted());
        let _ = draw_copy.copy_to_draw(&mut world, Some(drawn));
        assert!(!draw_copy.tables()[t_a].is_id_sorted());
        assert!(!draw_copy.tables()[t_ab].is_id_sorted());

        // Shrinking an unsorted table down to 1 row and then 0 rows restores `is_id_sorted()`.
        world.despawn(loaded[3]).expect("alive");
        assert_eq!(world.tables()[t_a].entities().len(), 1);
        assert!(world.tables()[t_a].is_id_sorted());
        let last_a = world.tables()[t_a].entities()[0];
        world.despawn(last_a).expect("alive");
        assert!(world.tables()[t_a].entities().is_empty());
        assert!(world.tables()[t_a].is_id_sorted());

        // Large table (`>= 1024` rows) exercises `copy_on_jobs` and preserves `is_id_sorted()`.
        let mut big = World::seeded(29);
        big.register::<A>().expect("registered");
        let mut text = String::from("(entities: {\n");
        for i in 1..=1100u64 {
            use std::fmt::Write as _;
            writeln!(text, "    \"{i:016x}\": (A: ({i})),").expect("string");
        }
        text.push_str("})\n");
        big.load_scene(&text).expect("loaded");
        let t_big = big
            .tables()
            .iter()
            .position(|t| t.entities().len() == 1100)
            .expect("big table");
        assert!(big.tables()[t_big].is_id_sorted());
        let mut target = big.clone();
        target.clone_from(&big);
        assert!(target.tables()[t_big].is_id_sorted());
        // Vacating row 0 via `Log` breaks sortedness and propagates via `copy_on_jobs`.
        let first_id = EntityId::new(1).expect("non-zero");
        let mut log = Log::default();
        log.apply(&mut big, Operation::Delete { entity: first_id })
            .expect("deleted");
        assert!(!big.tables()[t_big].is_id_sorted());
        target.clone_from(&big);
        assert!(!target.tables()[t_big].is_id_sorted());
    }

    #[test]
    fn incremental_table_accounting_and_measure_stay_consistent() {
        let mut world = World::seeded(7);
        let check = |_w: &World| {
            #[cfg(debug_assertions)]
            _w.assert_query_index_consistent();
        };

        let mut kept_full = Measured::default();
        let mut kept_content = Measured::content();
        let check_measure = |w: &World, full: &mut Measured, content: &mut Measured| {
            check(w);
            assert_eq!(w.measure(full), w.measure(&mut Measured::default()));
            assert_eq!(w.measure(content), w.measure(&mut Measured::content()));
        };

        check_measure(&world, &mut kept_full, &mut kept_content);

        // Spawn, batch spawn, insert, remove, despawn across multiple archetypes.
        let batch = world.spawn_batch((0..200u32).map(|i| (A(i), B(u64::from(i)))));
        let extra = world.spawn((A(999), D("hello".into())));
        check_measure(&world, &mut kept_full, &mut kept_content);

        // Hash populates `Table::hashed` (hashed_room_bytes > 0).
        let _ = world.hash();
        assert!(world.hashed_room_bytes.load(Ordering::Relaxed) > 0);
        check_measure(&world, &mut kept_full, &mut kept_content);

        // Clone and same-shape copy_from (including re-hashing and emptying tables).
        let snap = world.clone();
        check(&snap);
        assert_eq!(world.hash(), snap.hash());
        check(&snap);

        world.insert(extra, B(7)).expect("alive");
        world.remove::<B>(batch[0]).expect("alive");
        for &e in &batch[1..] {
            world.despawn(e).expect("alive");
        }
        check_measure(&world, &mut kept_full, &mut kept_content);

        // Declared component + redeclare migrates column and syncs room.
        let dyn_id = world
            .declare(
                "DynRoom",
                "",
                vec![("x".into(), Kind::Number, Value::F64(1.0))],
            )
            .expect("declared");
        world.add_default(extra, "DynRoom").expect("added");
        world
            .redeclare(
                dyn_id,
                "",
                vec![
                    ("x".into(), Kind::Number, Value::F64(1.0)),
                    ("label".into(), Kind::Text, Value::String("wide".into())),
                ],
            )
            .expect("redeclared");
        check_measure(&world, &mut kept_full, &mut kept_content);

        // Trigger periodic `begin_tick` table trimming (`TRIMMED = 64`), both below and above
        // `TRIM_ROOM` by spawning a large temporary batch and despawning it.
        let big = world.spawn_batch((0..40_000u32).map(|i| (A(i), D(format!("item-{i}")))));
        let _ = world.hash();
        check(&world);
        for e in big {
            world.despawn(e).expect("alive");
        }
        check_measure(&world, &mut kept_full, &mut kept_content);
        for _ in 0..128 {
            world.begin_tick();
        }
        check_measure(&world, &mut kept_full, &mut kept_content);

        // Same-shape & different-shape `clone_from`, plus `rewind`, plus `forget_types`.
        let mut copy = snap.clone();
        copy.clone_from(&world);
        check(&copy);
        let types_before = snap.components.len();
        world.rewind(&snap);
        check_measure(&world, &mut kept_full, &mut kept_content);
        copy.forget_types(types_before);
        check(&copy);
        copy.clone_from(&snap);
        check(&copy);

        // Empty everything and repopulate to exercise `Measured` `next_and_not` cleanup & reuse.
        world.clear();
        check_measure(&world, &mut kept_full, &mut kept_content);
        world.spawn((A(1), B(2)));
        check_measure(&world, &mut kept_full, &mut kept_content);
    }

    #[test]
    fn rows_of_non_empty_tables_and_component_writes_cover_all_paths() {
        let mut world = World::seeded(13);
        world.register::<A>().expect("A");
        world.register::<B>().expect("B");
        world.register::<C>().expect("C");
        let id_a = world.component_named("A").expect("A");
        let id_b = world.component_named("B").expect("B");

        // Empty scan returns nothing.
        assert_eq!(world.rows_of(id_a), 0);
        assert_eq!(world.non_empty_tables_with(id_a).count(), 0);
        assert_eq!(world.non_empty_tables_holding(id_a).count(), 0);

        // Declare 9 tag components so 2^9 combinations push `id_a` past `SPARSE_CAP = 256` into
        // the `Dense` path while keeping most tables empty.
        let tag_names: Vec<String> = (0..9)
            .map(|i| {
                let name = format!("Tag{i}");
                world.declare(&name, "", Vec::new()).expect("tag declared");
                name
            })
            .collect();
        let mut live_a = Vec::new();
        for mask in 0..270usize {
            let e = world.spawn(A(mask as u32));
            for (bit, name) in tag_names.iter().enumerate() {
                if (mask & (1 << bit)) != 0 {
                    world.add_default(e, name).expect("added");
                }
            }
            if mask % 30 == 0 {
                live_a.push(e);
            } else {
                world.despawn(e).expect("despawned");
            }
        }
        assert!(world.by_component[id_a.0 as usize].len() > query_cache::SPARSE_CAP);
        assert_eq!(world.rows_of(id_a), live_a.len() as u64);

        // `non_empty_tables_with` / `holding` in Dense mode matches `list_with` and `entities`.
        let dense_entities: Vec<Entity> = world
            .non_empty_tables_holding(id_a)
            .flat_map(|t| t.entities().iter().copied())
            .collect();
        let mut listed = Vec::new();
        world.list_with(id_a, &mut listed);
        assert_eq!(dense_entities, listed);
        assert_eq!(dense_entities.len(), live_a.len());
        assert_eq!(
            world.entities(Some("A")).expect("entities").len(),
            live_a.len()
        );

        // Sparse path (`id_b` on 1 non-empty table + 1 empty table).
        let b1 = world.spawn((B(1), C));
        let b2 = world.spawn(B(2));
        world.despawn(b2).expect("despawned");
        assert_eq!(world.rows_of(id_b), 1);
        assert_eq!(world.non_empty_tables_with(id_b).count(), 1);
        assert_eq!(
            world
                .non_empty_tables_holding(id_b)
                .flat_map(|t| t.entities().iter().copied())
                .collect::<Vec<_>>(),
            vec![b1]
        );
        let mut changed = Vec::new();
        world.entities_changed_since(0, &mut changed);
        assert!(changed.contains(&b1));
        assert!(changed.len() > live_a.len());

        // Verify `component_writes` bumps on EVERY write / structural / rewind path and NOT on
        // read-only queries.
        let mut w = World::seeded(19);
        w.register::<A>().expect("A");
        w.register::<B>().expect("B");
        w.register::<C>().expect("C");
        let a = w.component_named("A").expect("A");
        let b = w.component_named("B").expect("B");
        let c = w.component_named("C").expect("C");

        let e = w.spawn(A(1));
        let wa = w.component_writes(a);
        assert!(wa > 0);
        assert_eq!(w.component_writes(b), 0);

        // `spawn_batch` bumps each bundled component.
        let batch = w.spawn_batch([(A(2), B(2)), (A(3), B(3))]);
        assert!(w.component_writes(a) > wa);
        let wb = w.component_writes(b);
        assert!(wb > 0);

        // In-place `insert` bumps only the replaced component.
        let (wa, wb) = (w.component_writes(a), w.component_writes(b));
        w.insert(batch[0], A(20)).expect("alive");
        assert!(w.component_writes(a) > wa);
        assert_eq!(w.component_writes(b), wb);

        // Structural `insert` bumps ALL components in `to_table`.
        let (wa, wb, wc) = (
            w.component_writes(a),
            w.component_writes(b),
            w.component_writes(c),
        );
        w.insert(batch[0], C).expect("alive");
        assert!(w.component_writes(a) > wa);
        assert!(w.component_writes(b) > wb);
        assert!(w.component_writes(c) > wc);

        // `remove` bumps ALL components in `from_table`.
        let (wa, wb, wc) = (
            w.component_writes(a),
            w.component_writes(b),
            w.component_writes(c),
        );
        w.remove::<C>(batch[0]).expect("alive");
        assert!(w.component_writes(a) > wa);
        assert!(w.component_writes(b) > wb);
        assert!(w.component_writes(c) > wc);

        // `despawn` bumps all components of the despawned entity's table.
        let (wa, wb) = (w.component_writes(a), w.component_writes(b));
        w.despawn(batch[1]).expect("alive");
        assert!(w.component_writes(a) > wa);
        assert!(w.component_writes(b) > wb);

        // `get_mut` bumps the requested component only.
        let (wa, wb) = (w.component_writes(a), w.component_writes(b));
        w.get_mut::<A>(e).expect("A").0 = 10;
        assert!(w.component_writes(a) > wa);
        assert_eq!(w.component_writes(b), wb);

        // `fetch_mut`: `&T` does NOT bump, `&mut T` and `Mut<T>` DO bump.
        let (wa, wb) = (w.component_writes(a), w.component_writes(b));
        let _ = w.fetch_mut::<(&A, &B)>(batch[0]);
        assert_eq!((w.component_writes(a), w.component_writes(b)), (wa, wb));
        let _ = w.fetch_mut::<(&mut A, &B)>(batch[0]);
        assert!(w.component_writes(a) > wa);
        assert_eq!(w.component_writes(b), wb);
        let wb = w.component_writes(b);
        let _ = w.fetch_mut::<Mut<B>>(batch[0]);
        assert!(w.component_writes(b) > wb);

        // `query_mut`: read-only `&A`, `Entity`, `Without<C>` do NOT bump; `&mut A` and `Mut<B>` DO.
        let (wa, wb, wc) = (
            w.component_writes(a),
            w.component_writes(b),
            w.component_writes(c),
        );
        assert!(w.query_mut::<(Entity, &A, Without<C>)>().count() > 0);
        assert_eq!(
            (
                w.component_writes(a),
                w.component_writes(b),
                w.component_writes(c)
            ),
            (wa, wb, wc)
        );
        for (mut ma, b_ref) in w.query_mut::<(Mut<A>, &mut B)>() {
            ma.0 += 1;
            b_ref.0 += 1;
        }
        assert!(w.component_writes(a) > wa);
        assert!(w.component_writes(b) > wb);
        assert_eq!(w.component_writes(c), wc);

        // `query_deferred` bumps written terms only.
        let (wa, wb) = (w.component_writes(a), w.component_writes(b));
        {
            let (iter, _) = w.query_deferred::<(&mut A, &B)>();
            for (ma, _) in iter {
                ma.0 += 1;
            }
        }
        assert!(w.component_writes(a) > wa);
        assert_eq!(w.component_writes(b), wb);

        // `set_field` and `field_to_set` bump the component.
        let wa = w.component_writes(a);
        w.set_field(e, "A", "0", &Value::UInt(42)).expect("set");
        assert!(w.component_writes(a) > wa);
        let wa = w.component_writes(a);
        let _ = w
            .field_to_set(e, a, 0, Some(&Value::UInt(43)))
            .expect("set");
        assert!(w.component_writes(a) > wa);

        // Declared component + `redeclare` + `forget_types`.
        let before_types = w.components.len();
        let dyn_c = w
            .declare(
                "WriteDyn",
                "",
                vec![("v".into(), Kind::Number, Value::F64(0.0))],
            )
            .expect("declared");
        w.add_default(e, "WriteDyn").expect("added");
        let wd = w.component_writes(dyn_c);
        w.redeclare(dyn_c, "", vec![("v".into(), Kind::Number, Value::F64(2.0))])
            .expect("redeclared");
        assert!(w.component_writes(dyn_c) > wd);

        // `Log` edit / undo / duplicate bump `component_writes`.
        let mut log = Log::default();
        let e_id = w.id(e).expect("id");
        let wa = w.component_writes(a);
        log.apply(
            &mut w,
            Operation::Set {
                entity: e_id,
                component: "A".into(),
                path: "0".into(),
                value: Value::UInt(77),
            },
        )
        .expect("applied");
        assert!(w.component_writes(a) > wa);
        let wa = w.component_writes(a);
        log.undo(&mut w).expect("undone");
        assert!(w.component_writes(a) > wa);
        let wa = w.component_writes(a);
        log.apply(
            &mut w,
            Operation::Duplicate {
                entity: e_id,
                copies: Vec::new(),
            },
        )
        .expect("duplicated");
        assert!(w.component_writes(a) > wa);

        // `rewind` sets each write counter strictly past `old.max(snap)`.
        let snap = w.clone();
        w.get_mut::<A>(e).expect("A").0 = 99;
        let old_a = w.component_writes(a);
        let snap_a = snap.component_writes(a);
        let old_b = w.component_writes(b);
        let snap_b = snap.component_writes(b);
        w.rewind(&snap);
        assert!(w.component_writes(a) > old_a.max(snap_a));
        assert!(w.component_writes(b) > old_b.max(snap_b));

        // `forget_types` bumps remaining components when tables are dropped.
        let wa = w.component_writes(a);
        w.forget_types(before_types);
        assert!(w.component_writes(a) > wa);
        #[cfg(debug_assertions)]
        w.assert_query_index_consistent();
    }
}
