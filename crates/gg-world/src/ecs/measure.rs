//! A world's measure: what its entities, components, events and declared types take, counted from
//! their content. It bounds what mods' scripts add to a world (docs/LUAU.md's sandbox).
//!
//! - It reads lengths and rows, never a capacity or the allocator, so it's alike on every peer. A
//!   joiner's world is read from text, and a rollback peer's from copies, so their capacities
//!   differ.
//! - Each part counts about what it takes on a 64-bit platform, often more. It never reads the
//!   platform's sizes, which may differ between peers' platforms.
//! - It walks values with a digest that counts in place of mixing ([`hash::measure`]), so a string
//!   costs its length, not its bytes.
//! - What the engine makes of a row beside its fields counts too ([`Component::made_bytes`]),
//!   unless a [`Measured`] measures content alone, as a `Rewind`'s copies do.
//! - Each table counts, empty or not, and so does what the engine keeps outside the world for each
//!   row ([`Component::kept_bytes`]), such as rapier's for a body, and what scripts' components
//!   that left their entities keep ([`Gone`]).
//! - What a [`Measured`] keeps makes a measure walk only the rows changed since the last.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use super::declared::{Declared, Kind, Slot};
use super::hasher::Mixed;
use super::query_cache::{DenseCursor, TableBits};
use super::scene::Expanding;
use super::table::{ComponentId, Table};
use super::{Entity, Events, Gone, Parent, Spawns, World, hash};
#[cfg(doc)]
use crate::Component;
use crate::reflect::{Ident, Reflect, Shape, Type, Types, Value};
use crate::registry::Assets;
use crate::{Prefab, PrefabRoot, Transform};

/// Bytes an entity measures beside its components: its slot, ID, place in its table and hash state.
#[doc(hidden)]
pub const ENTITY_BYTES: u64 = 128;

/// Bytes a slot no entity holds measures in a copy of the world: its generation, place and links,
/// its ID's place, its place among the free, its hash state, and its share of the room the index
/// of entities by ID keeps, which a copy takes whole.
const FREE_SLOT_BYTES: u64 = 160;

/// Bytes a component's row measures beside its value: its change marks.
const ROW_BYTES: u64 = 16;

/// Bytes a field of a type a script declared measures in a row, beside its text: a [`Slot`].
pub(super) const SLOT_BYTES: u64 = 32;

/// Bytes a table measures beside its columns and rows: its place among the world's tables, its
/// entry by its types, and its hash's and change marks' state.
pub(crate) const TABLE_BYTES: u64 = 256;

/// Bytes each column of a table measures beside its rows: its type, its column's header and its
/// change marks' and hash's state.
pub(crate) const COLUMN_BYTES: u64 = 128;

/// Bytes a reflection value measures beside its text and the values it holds: a [`Value`].
#[doc(hidden)]
pub const VALUE_BYTES: u64 = 48;

/// Bytes a struct's field measures, as reflection holds it, beside its name's text and its value.
#[doc(hidden)]
pub const FIELD_BYTES: u64 = 24;

/// How deep a component's type is followed for its size. Past it, the type is measured value by
/// value, as one that may hold strings or lists.
const DEEPEST: u32 = 16;

// A slot and a value count at least what they take on the platform that builds, and so does a
// free slot: its generation, place and links, ID, place among the free, interpolation reset, and
// hash term, flags and places in the hash's lists.
const _: () = assert!(size_of::<Slot>() as u64 <= SLOT_BYTES);
const _: () = assert!(size_of::<Value>() as u64 <= VALUE_BYTES);
const _: () = assert!(
    (size_of::<super::Meta>() + size_of::<Option<super::EntityId>>() + 4 + 8 + 8 + 2 + 8) as u64
        <= FREE_SLOT_BYTES
);

/// What [`World::measure`] keeps between measures of one world, so a measure walks only the rows
/// changed since.
#[derive(Default)]
#[doc(hidden)]
pub struct Measured {
    /// Whether it measures content alone, leaving out what the engine may make of a row
    /// ([`Component::made_bytes`]): what a copy of the world holds ([`content`](Self::content)).
    content: bool,
    /// The world's serial and its types' revision, which the rest is of.
    of: Option<(u64, u64)>,
    /// What each component type's value measures, as types are met.
    types: BTreeMap<ComponentId, Cost>,
    /// By each table's index: the table's component types, and each column's rows as last walked.
    tables: HashMap<u32, Seen, Mixed>,
    /// Non-empty tables seen on the previous measure.
    active: TableBits,
    /// How many rows measures have walked, for tests of what a measure costs.
    #[cfg(any(test, feature = "testing"))]
    walked: u64,
    /// How many measures there were, for tests of what a mod's calls cost.
    #[cfg(any(test, feature = "testing"))]
    measures: u64,
}

/// What a component type's value measures.
struct Cost {
    /// The name of the type it was found for. A rewind can take a type away, and another can
    /// take its id.
    name: Box<str>,
    /// The declared type it was found for; `None` for a Rust type, which never changes.
    declared: Option<Arc<Declared>>,
    /// Its size in its row, at least: its described fields, 8 bytes a word, and what the engine
    /// keeps outside the world for it ([`Component::kept_bytes`]).
    size: u64,
    /// Whether each value's walk adds to its size: its values may hold strings or lists, or the
    /// engine makes more of them ([`Component::makes`]).
    walks: bool,
    /// Whether its values may hold strings or lists, so a walk of their content alone adds to
    /// their size.
    holds: bool,
    /// What a component at the type's default adds to a measure, once found.
    default: Option<u64>,
    /// Its text fields that read their text as more than it holds, by index, with what measures
    /// their text ([`Reflect::text_measure`]); once found.
    texts: Option<Box<[(u32, TextMeasure)]>>,
}

/// A table as a measure last saw it.
struct Seen {
    components: Box<[ComponentId]>,
    /// Each column's rows as last walked; `None` for a type that doesn't walk.
    columns: Vec<Option<Walked>>,
}

/// A column's rows as last walked.
#[derive(Default)]
struct Walked {
    /// The change tick the last walk took: a row marked after it changed since.
    at: u64,
    /// Each row's entity and bytes at the last walk. A row whose entity differs now took another's
    /// place, as a row taken out leaves its place to the last.
    rows: Vec<(Entity, u64)>,
    /// The sum of `rows`' bytes, exact: a row may measure `u64::MAX`, past any world's room, and
    /// 2^32 rows of it fit.
    sum: u128,
    /// The rows walked since [`World::measure`] last took the count into [`Measured`]'s.
    #[cfg(any(test, feature = "testing"))]
    walked: u64,
}

impl Seen {
    fn of(table: &Table) -> Self {
        Self {
            components: table.components().into(),
            columns: table.components().iter().map(|_| None).collect(),
        }
    }
}

impl Walked {
    /// Walks again the rows of `table`'s column of type `id` that changed since the last walk, or
    /// whose entity did, and returns what the column's rows measure by their walks: by their
    /// content alone if `content`. `now` is the change tick this measure took.
    fn walk(
        &mut self,
        table: &Table,
        id: ComponentId,
        world: &World,
        now: u64,
        content: bool,
    ) -> u64 {
        let entities = table.entities();
        let marks = table.changed(id).expect("a column of the table's");
        let column = table.column_at(table.position(id).expect("a column of the table's"));
        if self.rows.len() > entities.len() {
            let gone = self
                .rows
                .drain(entities.len()..)
                .map(|(_, bytes)| u128::from(bytes));
            self.sum -= gone.sum::<u128>();
        }
        let marked = marks.since(self.at);
        for (row, &entity) in entities.iter().enumerate() {
            let changed = marked && marks.row(row) > self.at;
            let kept = self.rows.get_mut(row);
            if let Some((was, _)) = &kept
                && *was == entity
                && !changed
            {
                continue;
            }
            let bytes = match content {
                true => column.content_row(row, world),
                false => column.measure_row(row, world),
            };
            #[cfg(any(test, feature = "testing"))]
            {
                self.walked += 1;
            }
            match kept {
                Some((was, held)) => {
                    self.sum = self.sum - u128::from(*held) + u128::from(bytes);
                    (*was, *held) = (entity, bytes);
                }
                None => {
                    self.sum += u128::from(bytes);
                    self.rows.push((entity, bytes));
                }
            }
        }
        self.at = now;
        u64::try_from(self.sum).unwrap_or(u64::MAX)
    }
}

impl Cost {
    /// Whether type `id` of `world` is the type this was found for: of its name, and for a
    /// declared type, of the same declaration.
    fn is_of(&self, world: &World, id: ComponentId) -> bool {
        let components = &world.components;
        components.name_of(id) == Some(&*self.name)
            && match (&self.declared, components.declared(id)) {
                (Some(was), Some(now)) => Arc::ptr_eq(was, now),
                (was, now) => was.is_none() && now.is_none(),
            }
    }
}

impl Measured {
    /// One that measures content alone: what a copy of the world holds, without what the engine
    /// may make later ([`Component::made_bytes`]), and with the slots no entity holds.
    pub fn content() -> Self {
        Self {
            content: true,
            ..Self::default()
        }
    }

    /// Forgets what it kept of another world, and of each type that changed since: one a script
    /// declared again, or one a rewind took away.
    ///
    /// A type declared or registered since leaves the others as they were, so a mod's script that
    /// declares one doesn't make the next measure walk the whole world again.
    fn fit(&mut self, world: &World) {
        let of = (world.serial, world.components.revision());
        match self.of {
            Some(was) if was == of => return,
            Some((serial, _)) if serial == world.serial => {
                let changed =
                    |(&id, cost): (&ComponentId, &Cost)| (!cost.is_of(world, id)).then_some(id);
                let changed: Vec<ComponentId> = self.types.iter().filter_map(changed).collect();
                for id in changed {
                    self.types.remove(&id);
                    #[expect(
                        clippy::iter_over_hash_type,
                        reason = "each table entry clears its own cached column independently"
                    )]
                    for seen in self.tables.values_mut() {
                        let at = seen.components.iter().position(|&of| of == id);
                        if let Some(at) = at {
                            seen.columns[at] = None;
                        }
                    }
                }
            }
            _ => {
                self.types.clear();
                self.tables.clear();
                self.active.clear_all();
            }
        }
        self.of = Some(of);
    }

    /// What a value of component type `id` measures.
    fn cost(&mut self, world: &World, id: ComponentId) -> &mut Cost {
        self.types.entry(id).or_insert_with(|| cost_of(world, id))
    }

    /// How many rows measures have walked.
    #[cfg(any(test, feature = "testing"))]
    pub fn walked(&self) -> u64 {
        self.walked
    }

    /// How many measures there were.
    #[cfg(any(test, feature = "testing"))]
    pub fn measures(&self) -> u64 {
        self.measures
    }
}

impl World {
    /// What the world measures, in bytes: its entities, their components, the events sent and the
    /// types scripts declared, from their content, alike on every peer.
    ///
    /// - An entity measures [`ENTITY_BYTES`], and each of its components a row's bytes and the
    ///   size its type describes.
    /// - A component whose type may hold strings or lists, or [makes](Component::makes) more,
    ///   adds its walk: 8 bytes for each word its digest writes, its strings' bytes
    ///   ([`hash::measure`]), and what the engine makes of it ([`Component::made_bytes`]).
    /// - Each table, empty or not, adds `TABLE_BYTES`, and `COLUMN_BYTES` a column.
    /// - The events add what [`Events`] keeps of them, scripts' components that left their
    ///   entities what [`Gone`] keeps, and each declared type its fields' defaults
    ///   (`declared_bytes`).
    ///
    /// It walks only the rows `kept` hasn't seen since they changed. Where `kept` measures
    /// [content](Measured::content), it leaves out what the engine makes, and adds
    /// `FREE_SLOT_BYTES` for each slot no entity holds, which a copy holds too. It moves the
    /// change tick on, so marks made after it are told from those before. That's safe at any
    /// point, as a lockstep peer measures at each tick: each reader of marks asks which came after
    /// a tick it took, a cache kept by the tick only finds its values again, and no hash reads the
    /// tick itself.
    #[doc(hidden)]
    pub fn measure(&self, kept: &mut Measured) -> u64 {
        let _zone = gg_core::zone!();
        #[cfg(any(test, feature = "testing"))]
        {
            kept.measures += 1;
        }
        kept.fit(self);
        let now = self.change_tick.take();
        let mut total = (self.tables.len() as u64)
            .saturating_mul(TABLE_BYTES)
            .saturating_add(self.total_table_columns.saturating_mul(COLUMN_BYTES));

        let mut emptied = DenseCursor::default();
        while let Some(idx) = emptied.next_and_not(&kept.active, &self.non_empty) {
            let key = idx as u32;
            if idx >= self.tables.len() {
                kept.tables.remove(&key);
            } else if let Some(seen) = kept.tables.get_mut(&key) {
                for walked in seen.columns.iter_mut().flatten() {
                    walked.rows.clear();
                    walked.sum = 0;
                    walked.at = 0;
                }
            }
        }

        let content = kept.content;
        let mut cursor = DenseCursor::default();
        while let Some(at) = cursor.next_one(&self.non_empty) {
            let table = &self.tables[at];
            let key = at as u32;
            match kept.tables.entry(key) {
                std::collections::hash_map::Entry::Occupied(mut entry) => {
                    if *entry.get().components != *table.components() {
                        entry.insert(Seen::of(table));
                    }
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(Seen::of(table));
                }
            }
            let rows = table.entities().len() as u64;
            total = total.saturating_add(rows.saturating_mul(ENTITY_BYTES));
            for (position, &id) in table.components().iter().enumerate() {
                let Cost {
                    size, walks, holds, ..
                } = *kept.cost(self, id);
                let row = ROW_BYTES.saturating_add(size);
                total = total.saturating_add(row.saturating_mul(rows));
                let walks = if content { holds } else { walks };
                if !walks {
                    continue;
                }
                let seen = kept.tables.get_mut(&key).expect("inserted above");
                let column = seen.columns[position].get_or_insert_with(Walked::default);
                total = total.saturating_add(column.walk(table, id, self, now, content));
                #[cfg(any(test, feature = "testing"))]
                {
                    kept.walked += std::mem::take(&mut column.walked);
                }
            }
        }
        kept.active.clone_from(&self.non_empty);
        let events = self.resource::<Events>().map_or(0, Events::bytes);
        let gone = self.resource::<Gone>().map_or(0, Gone::bytes);
        // A copy holds every slot, those its entities left too, which a world reuses as it spawns.
        // The slots are saved, so their count is alike on every peer.
        let free = match kept.content {
            true => {
                let free = self.meta.len().saturating_sub(self.by_id.len());
                (free as u64).saturating_mul(FREE_SLOT_BYTES)
            }
            false => 0,
        };
        total
            .saturating_add(events)
            .saturating_add(gone)
            .saturating_add(free)
            .saturating_add(declared_bytes(self))
    }

    /// What the table `entity` would move to as it gains a component of type `id` adds to the
    /// measure: a table's bytes where no table holds those types yet, else 0. `None` is a type not
    /// yet registered, which no table holds. 0 for an entity that's dead or has the type.
    #[doc(hidden)]
    pub fn table_bytes_gaining(&self, entity: Entity, id: Option<ComponentId>) -> u64 {
        let Some(at) = self.location(entity) else {
            return 0;
        };
        let from = self.tables[at.table as usize].components();
        let Some(id) = id else {
            return table_bytes(from.len() + 1);
        };
        let Err(place) = from.binary_search(&id) else {
            return 0;
        };
        let mut signature = Vec::with_capacity(from.len() + 1);
        signature.extend_from_slice(&from[..place]);
        signature.push(id);
        signature.extend_from_slice(&from[place..]);
        self.new_table_bytes(&signature)
    }

    /// What the table `entity` would move to as it loses its component of type `id` adds to the
    /// measure, as [`table_bytes_gaining`](Self::table_bytes_gaining) counts it. 0 for an entity
    /// that's dead or hasn't the type.
    #[doc(hidden)]
    pub fn table_bytes_losing(&self, entity: Entity, id: ComponentId) -> u64 {
        let Some(at) = self.location(entity) else {
            return 0;
        };
        let from = self.tables[at.table as usize].components();
        if from.binary_search(&id).is_err() {
            return 0;
        }
        let signature: Vec<ComponentId> = from.iter().copied().filter(|&of| of != id).collect();
        self.new_table_bytes(&signature)
    }

    /// What a table of sorted `signature` adds to the measure: its bytes if it isn't made yet.
    fn new_table_bytes(&self, signature: &[ComponentId]) -> u64 {
        match self.by_signature.contains_key(signature) {
            true => 0,
            false => table_bytes(signature.len()),
        }
    }

    /// What the tables made from the `from`th on measure, empty: those a spawn just made.
    #[doc(hidden)]
    pub fn tables_bytes_from(&self, from: usize) -> u64 {
        let made = self.tables.get(from..).unwrap_or_default().iter();
        let made = made.map(|table| table_bytes(table.components().len()));
        made.fold(0, u64::saturating_add)
    }

    /// What a component of type `id` at its default adds to the world's measure: a row's bytes,
    /// its type's size, and its default's walk if the type walks.
    #[doc(hidden)]
    pub fn component_bytes(&self, kept: &mut Measured, id: ComponentId) -> u64 {
        kept.fit(self);
        let cost = kept.cost(self, id);
        let (size, walks, default) = (cost.size, cost.walks, cost.default);
        let walk = match (walks, default) {
            (false, _) => 0,
            (true, Some(walk)) => walk,
            (true, None) => {
                let walk = self.default_walk(id);
                *kept.cost(self, id).default.insert(walk)
            }
        };
        ROW_BYTES.saturating_add(size).saturating_add(walk)
    }

    /// What type `id`'s default adds by its walk, as a row of its column would. 0 for a type
    /// without a default, which nothing makes so.
    fn default_walk(&self, id: ComponentId) -> u64 {
        let name = self.components.name(id);
        let built = (self.default_of(name)).and_then(|value| self.build(id, name, &value));
        built.map_or(0, |column| column.measure_row(0, self))
    }

    /// What field `index` of a component of type `id` measures holding `text`, as [`text_bytes`]
    /// counts it. A component at the type's default shows which fields read text as more than it
    /// holds.
    #[doc(hidden)]
    pub fn given_text_bytes(
        &self,
        kept: &mut Measured,
        id: ComponentId,
        index: u32,
        text: &[u8],
    ) -> u64 {
        kept.fit(self);
        let found = |texts: &[(u32, TextMeasure)]| {
            let found = texts.iter().find(|&&(at, _)| at == index);
            found.map(|&(_, measure)| measure)
        };
        let measure = match kept.cost(self, id).texts.as_deref() {
            Some(texts) => found(texts),
            None => {
                let texts = self.text_fields(id);
                let measure = found(&texts);
                kept.cost(self, id).texts = Some(texts);
                measure
            }
        };
        text_measure(measure, text)
    }

    /// Type `id`'s text fields that read their text as more than it holds, by index, with what
    /// measures their text ([`Reflect::text_measure`]): none for a declared type, or a type
    /// without a default.
    fn text_fields(&self, id: ComponentId) -> Box<[(u32, TextMeasure)]> {
        if self.components.declared(id).is_some() {
            return Box::new([]);
        }
        let name = self.components.name(id);
        let Ok(column) = (self.default_of(name)).and_then(|value| self.build(id, name, &value))
        else {
            return Box::new([]);
        };
        let fields = (0u32..).zip(self.fields_of(id));
        let texts = fields.filter(|(_, field)| field.ty == Type::String);
        let measured = texts.filter_map(|(index, _)| {
            let measure = column.part(0, index).and_then(|field| field.text_measure());
            measure.map(|measure| (index, measure))
        });
        measured.collect()
    }

    /// What `root` and the entities under it measure, as [`measure`](Self::measure) counts them:
    /// an entity a spawn just made, with a prefab's instance if it has one.
    #[doc(hidden)]
    pub fn measure_tree(&self, kept: &mut Measured, root: Entity) -> u64 {
        kept.fit(self);
        let mut total = 0u64;
        let mut left = vec![root];
        while let Some(entity) = left.pop() {
            left.extend(self.children(entity).into_iter().flatten());
            let Some(at) = self.location(entity) else {
                continue;
            };
            total = total.saturating_add(ENTITY_BYTES);
            for &id in self.tables[at.table as usize].components() {
                total = total.saturating_add(self.row_bytes(kept, entity, id));
            }
        }
        total
    }

    /// How many living entities `root` and the entities under it are: 0 if `root` is dead.
    #[doc(hidden)]
    pub fn tree_entities(&self, root: Entity) -> u32 {
        let mut count = 0u32;
        let mut left = vec![root];
        while let Some(entity) = left.pop() {
            if self.location(entity).is_none() {
                continue;
            }
            count = count.saturating_add(1);
            left.extend(self.children(entity).into_iter().flatten());
        }
        count
    }

    /// What `entity`'s component of type `id` measures, as [`measure`](Self::measure) counts it; 0
    /// if it has none.
    #[doc(hidden)]
    pub fn row_bytes(&self, kept: &mut Measured, entity: Entity, id: ComponentId) -> u64 {
        kept.fit(self);
        let Some(at) = self.location(entity) else {
            return 0;
        };
        let table = &self.tables[at.table as usize];
        let Some(position) = table.position(id) else {
            return 0;
        };
        let Cost { size, walks, .. } = *kept.cost(self, id);
        let walk = match walks {
            true => table.column_at(position).measure_row(at.row as usize, self),
            false => 0,
        };
        ROW_BYTES.saturating_add(size).saturating_add(walk)
    }

    /// Whether the engine may make more of a component of type `id` than its fields hold
    /// ([`Component::makes`]).
    #[doc(hidden)]
    pub fn makes(&self, id: ComponentId) -> bool {
        self.components.makes(id)
    }

    /// What the engine makes of `entity`'s component of type `id` beside its fields
    /// ([`Component::made_bytes`]); 0 if it has none.
    #[doc(hidden)]
    pub fn made_bytes(&self, entity: Entity, id: ComponentId) -> u64 {
        let Some(at) = self.location(entity) else {
            return 0;
        };
        let table = &self.tables[at.table as usize];
        let column = table.position(id).map(|position| table.column_at(position));
        column.map_or(0, |column| column.made_row(at.row as usize, self))
    }

    /// What field `index` of `entity`'s component of type `id` measures by its walk
    /// ([`hash::measure`]); 0 if it can't be reached.
    #[doc(hidden)]
    pub fn field_bytes(&self, entity: Entity, id: ComponentId, index: u32) -> u64 {
        let field = self.field_at(entity, id, index);
        field.map_or(0, |field| hash::measure(self, field))
    }

    /// What type `id` measures in the world's types if a script declared it, as the measure
    /// counts it (`declared_bytes`); 0 for a Rust type.
    #[doc(hidden)]
    pub fn type_bytes(&self, id: ComponentId) -> u64 {
        let declared = self.components.declared(id);
        declared.map_or(0, |declared| declared_type_bytes(declared))
    }

    /// What a spawner of `prefab` keeping `most` makes at most ([`Spawns::Kept`]), as
    /// [`measure`](Self::measure) counts the entities of its instances: 0 for a `most` of 0, which
    /// spawns nothing.
    ///
    /// - A spawner spawns while the world holds fewer than its `most` of what spawners keep, and so
    ///   does each spawner its instances hold, each instance one of those. So the instances of each
    ///   prefab they reach are at most the most `most` of its spawners, and all of them at most the
    ///   most of all their `most`s (`Reach`). It counts the smaller of those two sums. A prefab
    ///   whose spawners spawn it again counts so too.
    /// - An instance counts with the instances its parts drop as they die ([`Spawns::Dropped`]), so
    ///   as many drops count as instances. The world may hold more of a drop than that, as many as
    ///   its module lets lie, such as a horde's 65,536: those count once they lie.
    /// - Spawners spawn apart from each other, so each counts its own most: a spawner in a spawned
    ///   instance counts again what its prefab reaches.
    /// - It loads each prefab's text once while the world's assets and types stay as they are
    ///   (`Instances`). So a spawner's writes and walks cost a lookup.
    #[doc(hidden)]
    pub fn spawned_bytes(&self, prefab: Prefab, most: u32) -> u64 {
        if most == 0 {
            return 0;
        }
        let reach = self.spawns_reach(prefab);
        let own = u64::from(most.max(reach.own)).saturating_mul(reach.one);
        let each = own.saturating_add(reach.others);
        let all = u64::from(most.max(reach.most)).saturating_mul(reach.largest);
        each.min(all)
    }

    /// What instances of `prefab` reach through the spawners they hold, and through those their
    /// spawns hold, each prefab once.
    fn spawns_reach(&self, prefab: Prefab) -> Reach {
        if let Some(reach) = INSTANCES.with_borrow_mut(|instances| instances.reach(self, prefab)) {
            return reach;
        }
        // Each prefab reached, with the most `most` of the spawners reached that spawn it.
        let mut mosts = HashMap::from([(prefab, 0u32)]);
        let mut left = vec![prefab];
        let mut reached = Vec::new();
        while let Some(next) = left.pop() {
            let instance = self.prefab_instance(next);
            let drops = instance.drops.iter();
            let drops = drops.map(|&drop| self.prefab_instance(drop).bytes);
            reached.push((next, drops.fold(instance.bytes, u64::saturating_add)));
            // A spawner keeping none spawns nothing.
            for &(spawns, most) in instance.spawns.iter().filter(|&&(_, most)| most > 0) {
                match mosts.get_mut(&spawns) {
                    Some(kept) => *kept = (*kept).max(most),
                    None => {
                        mosts.insert(spawns, most);
                        left.push(spawns);
                    }
                }
            }
        }
        let mut reach = Reach::default();
        for (spawned, bytes) in reached {
            let most = mosts[&spawned];
            reach.most = reach.most.max(most);
            reach.largest = reach.largest.max(bytes);
            if spawned == prefab {
                (reach.own, reach.one) = (most, bytes);
            } else {
                let these = u64::from(most).saturating_mul(bytes);
                reach.others = reach.others.saturating_add(these);
            }
        }
        INSTANCES.with_borrow_mut(|instances| instances.reached.insert(prefab, reach));
        reach
    }

    /// An instance of `prefab`, as its text counts it ([`Instance`]).
    fn prefab_instance(&self, prefab: Prefab) -> Rc<Instance> {
        let found = INSTANCES.with_borrow_mut(|instances| instances.instance(self, prefab));
        if let Some(instance) = found {
            return instance;
        }
        // Counted outside the borrow, as a measure of a part's row may count what it makes.
        let instance = Rc::new(self.counted_instance(prefab));
        INSTANCES.with_borrow_mut(|instances| {
            #[cfg(any(test, feature = "testing"))]
            {
                instances.loaded += 1;
            }
            instances.counted.insert(prefab, Rc::clone(&instance));
        });
        instance
    }

    /// What an instance of `prefab` adds to the world's measure, as [`measure`](Self::measure)
    /// counts the entities it spawns, the root's `Transform` and `PrefabRoot` included, except
    /// what its spawners make. 0 for a prefab that doesn't load, of which nothing spawns.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub fn instance_bytes(&self, prefab: Prefab) -> u64 {
        self.prefab_instance(prefab).bytes
    }

    /// An instance of `prefab`, counted from its text.
    fn counted_instance(&self, prefab: Prefab) -> Instance {
        let _zone = gg_core::zone!();
        let mut instance = Instance {
            bytes: 0,
            spawns: Vec::new(),
            drops: Vec::new(),
        };
        let Ok(template) = Expanding::default().template(self, prefab) else {
            return instance;
        };
        let mut kept = Measured::default();
        kept.fit(self);
        // A part under another gets its `Parent`, which its template leaves out.
        let parent =
            (self.component::<Parent>()).map_or(0, |id| self.component_bytes(&mut kept, id));
        let mut total = 0u64;
        for part in &template.parts {
            let parented = part.parent.map_or(0, |_| parent);
            total = total.saturating_add(ENTITY_BYTES).saturating_add(parented);
            for (id, column) in &part.row {
                let Cost { size, walks, .. } = *kept.cost(self, *id);
                // What a part spawns or drops counts by what its prefab reaches, as the prefabs
                // are read, so a prefab that spawns or drops itself counts once. The part counts
                // its content alone.
                let walk = match column.spawns(0) {
                    Spawns::Kept { prefab, most } => {
                        instance.spawns.push((prefab, most));
                        column.content_row(0, self)
                    }
                    Spawns::Dropped(prefab) => {
                        instance.drops.push(prefab);
                        column.content_row(0, self)
                    }
                    Spawns::Nothing if walks => column.measure_row(0, self),
                    Spawns::Nothing => 0,
                };
                let row = ROW_BYTES.saturating_add(size).saturating_add(walk);
                total = total.saturating_add(row);
            }
        }
        // An instance's root gets a `Transform` and its `PrefabRoot` where the prefab gives none.
        // A world may not have registered them yet: they measure a row and their sizes, a
        // translation, a rotation and a scale (24, 32 and 24 bytes), and a prefab's handle.
        let root = template.parts.first().map_or(&[][..], |root| &root.row[..]);
        let given = [
            (self.component::<Transform>(), ROW_BYTES + 80),
            (self.component::<PrefabRoot>(), ROW_BYTES + 8),
        ];
        for (id, unregistered) in given {
            let bytes = match id {
                Some(id) if root.iter().any(|&(of, _)| of == id) => 0,
                Some(id) => self.component_bytes(&mut kept, id),
                None => unregistered,
            };
            total = total.saturating_add(bytes);
        }
        instance.bytes = total;
        instance
    }
}

thread_local! {
    /// What [`World::spawned_bytes`] counted on this thread.
    static INSTANCES: RefCell<Instances> = RefCell::default();
}

/// Prefabs' instances as [`World::spawned_bytes`] counted them, for one world's assets and types.
///
/// A count reads only the prefabs' texts, the assets that name what they hold, and the types. So
/// it's the same however it was reached, and on every peer.
#[derive(Default)]
struct Instances {
    /// The assets and the types' revision the counts are of. Holding the assets weakly keeps their
    /// allocation, so no other assets take its address, and a change to them (`Arc::make_mut`)
    /// moves them to another.
    of: Option<(Weak<Assets>, u64)>,
    /// Each prefab's instance, as its text counted.
    counted: HashMap<Prefab, Rc<Instance>>,
    /// What each prefab's instances reach through their spawners.
    reached: HashMap<Prefab, Reach>,
    /// How many prefabs' texts it has counted, for tests of what counts cost.
    #[cfg(any(test, feature = "testing"))]
    loaded: u64,
}

/// An instance of a prefab, as its text counts it.
struct Instance {
    /// What its entities measure, its spawners' rows included, except what they make.
    bytes: u64,
    /// Each of its spawners' prefab and `most`.
    spawns: Vec<(Prefab, u32)>,
    /// What its parts drop as they die.
    drops: Vec<Prefab>,
}

/// What a prefab's instances reach through the spawners they hold, and through those their spawns
/// hold, spawners keeping none left out. The prefab itself counts apart, since a spawner of it adds
/// its own `most`.
#[derive(Clone, Copy, Default)]
struct Reach {
    /// The most `most` of those spawners that spawn the prefab itself: 0 for none.
    own: u32,
    /// What an instance of the prefab measures.
    one: u64,
    /// The other prefabs they spawn: each one's instance times the most `most` of its spawners.
    others: u64,
    /// The most of all those spawners' `most`s: 0 for none.
    most: u32,
    /// The most an instance of the prefab, or of another they spawn, measures.
    largest: u64,
}

impl Instances {
    /// Forgets what it counted where `world`'s assets or types changed since.
    fn fit(&mut self, world: &World) {
        let (assets, revision) = (world.shared_assets(), world.components.revision());
        let same = |(was, of): &(Weak<Assets>, u64)| {
            ptr::eq(was.as_ptr(), Arc::as_ptr(assets)) && *of == revision
        };
        if !self.of.as_ref().is_some_and(same) {
            self.counted.clear();
            self.reached.clear();
            self.of = Some((Arc::downgrade(assets), revision));
        }
    }

    /// `prefab`'s instance in `world`, if counted.
    fn instance(&mut self, world: &World, prefab: Prefab) -> Option<Rc<Instance>> {
        self.fit(world);
        self.counted.get(&prefab).cloned()
    }

    /// What `prefab`'s instances in `world` reach, if counted.
    fn reach(&mut self, world: &World, prefab: Prefab) -> Option<Reach> {
        self.fit(world);
        self.reached.get(&prefab).copied()
    }
}

/// How many prefabs' texts [`World::spawned_bytes`] has counted on this thread.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub fn instances_loaded() -> u64 {
    INSTANCES.with_borrow(|instances| instances.loaded)
}

/// What `field`, which holds text, measures holding `text`: its bytes as a string's walk counts
/// them, or what its type reads of the text where it reads more than the text holds
/// ([`Reflect::text_measure`]).
#[doc(hidden)]
pub fn text_bytes(field: &dyn Reflect, text: &[u8]) -> u64 {
    text_measure(field.text_measure(), text)
}

/// What a table of `columns` columns measures, empty: [`TABLE_BYTES`], and [`COLUMN_BYTES`] a
/// column.
fn table_bytes(columns: usize) -> u64 {
    TABLE_BYTES.saturating_add(COLUMN_BYTES.saturating_mul(columns as u64))
}

/// What measures the text a type reads as more than the text holds ([`Reflect::text_measure`]).
type TextMeasure = fn(&[u8]) -> u64;

/// What text measures as a field holds it: as `measure` counts it, else as a string.
fn text_measure(measure: Option<TextMeasure>, text: &[u8]) -> u64 {
    match measure {
        Some(measure) => measure(text),
        None => 8 + text.len() as u64,
    }
}

/// What the types scripts declared measure in `world`: each type's name, and each field's name and
/// default, held as a slot and again as its description's default.
fn declared_bytes(world: &World) -> u64 {
    let types = world.components.declared_types();
    let types = types.map(|declared| declared_type_bytes(declared));
    types.fold(0, u64::saturating_add)
}

/// What declared type `declared` measures, as [`declared_bytes`] counts it.
fn declared_type_bytes(declared: &Declared) -> u64 {
    let fields = declared.fields.iter().zip(&declared.defaults);
    let fields = fields.map(|((name, _), default)| match default {
        Slot::Text(text) => declared_field(name, text.len()),
        Slot::Bool(_) | Slot::Number(_) | Slot::Vector(_) | Slot::Entity(_) => {
            declared_field(name, 0)
        }
    });
    fields.fold(declared.name.len() as u64, u64::saturating_add)
}

/// What a type named `name` declared with `fields` (name, kind, default) would measure, as
/// `declared_bytes` counts it.
#[doc(hidden)]
pub fn declaring_bytes(name: &str, fields: &[(Ident, Kind, Value)]) -> u64 {
    let fields = fields.iter().map(|(field, _, default)| match default {
        Value::String(text) => declared_field(field, text.len()),
        _ => declared_field(field, 0),
    });
    fields.fold(name.len() as u64, u64::saturating_add)
}

/// What a declared field named `name` measures with a default of `text` bytes of text: its name,
/// its slot, its description's value, and its text in each.
fn declared_field(name: &str, text: usize) -> u64 {
    let held = FIELD_BYTES + SLOT_BYTES + VALUE_BYTES + name.len() as u64;
    held.saturating_add((text as u64).saturating_mul(2))
}

/// Whether values of component type `id` make more than their fields hold, and whether a measure
/// walks their rows, for tests of the types that do.
#[cfg(any(test, feature = "testing"))]
#[doc(hidden)]
pub fn makes_and_walks(world: &World, id: ComponentId) -> (bool, bool) {
    (world.components.makes(id), cost_of(world, id).walks)
}

/// What a value of component type `id` measures in `world`.
fn cost_of(world: &World, id: ComponentId) -> Cost {
    let name = world.components.name(id).into();
    if let Some(declared) = world.components.declared(id) {
        let texts = declared.fields.iter().any(|&(_, kind)| kind == Kind::Text);
        return Cost {
            name,
            declared: Some(Arc::clone(declared)),
            size: declared.fields.len() as u64 * SLOT_BYTES,
            walks: texts,
            holds: texts,
            default: None,
            texts: None,
        };
    }
    let (size, holds) = described(&world.components.ty(id), world.components.types(), 0);
    Cost {
        name,
        declared: None,
        size: size.saturating_add(world.components.kept_bytes(id)),
        walks: holds || world.components.makes(id),
        holds,
        default: None,
        texts: None,
    }
}

/// The size a value of `ty` takes, at least, 8 bytes a word as its digest writes it, and whether it
/// may hold strings or lists. `depth` types hold it.
///
/// It's of the type's description alone, so it's alike on every platform. A field reflection
/// doesn't read (`Type::Opaque`) counts a word.
fn described(ty: &Type, types: &Types, depth: u32) -> (u64, bool) {
    if depth > DEEPEST {
        return (8, true);
    }
    let held = |ty: &Type| described(ty, types, depth + 1);
    let together = |sizes: &mut dyn Iterator<Item = (u64, bool)>| {
        sizes.fold((0u64, false), |(size, walks), (more, walk)| {
            (size.saturating_add(more), walks || walk)
        })
    };
    match ty {
        Type::String | Type::List(_) => (24, true),
        Type::Vec2 => (16, false),
        Type::Vec3 | Type::DVec3 => (24, false),
        Type::Vec4 | Type::Quat => (32, false),
        Type::Option(inner) => {
            let (size, walks) = held(inner);
            (size.saturating_add(8), walks)
        }
        Type::Array(inner, count) => {
            let (size, walks) = held(inner);
            (size.saturating_mul(u64::from(*count)), walks)
        }
        Type::Named(index) => match &types.info(*index).shape {
            Shape::Struct { fields, .. } => {
                together(&mut fields.iter().map(|field| held(&field.ty)))
            }
            Shape::Enum(variants) => {
                let variants = variants.iter().map(|variant| {
                    together(&mut variant.fields.iter().map(|field| held(&field.ty)))
                });
                let (size, walks) = variants.fold((0u64, false), |(size, walks), (more, walk)| {
                    (size.max(more), walks || walk)
                });
                (size.saturating_add(8), walks)
            }
            Shape::Opaque => (8, false),
        },
        Type::Bool
        | Type::Int { .. }
        | Type::F32
        | Type::F64
        | Type::Entity
        | Type::Texture
        | Type::Model
        | Type::Font
        | Type::Prefab
        | Type::Opaque => (8, false),
    }
}

/// What `value` measures as reflection holds it: [`VALUE_BYTES`] for it and for each value it
/// holds, its strings' bytes, and for each field [`FIELD_BYTES`] and its name's bytes.
pub(crate) fn value_bytes(value: &Value) -> u64 {
    let fields = |fields: &[(Ident, Value)]| {
        let field = |(name, value): &(Ident, Value)| {
            (FIELD_BYTES + name.len() as u64).saturating_add(value_bytes(value))
        };
        fields.iter().map(field).fold(0, u64::saturating_add)
    };
    let held = match value {
        Value::String(text) => text.len() as u64,
        Value::Option(Some(held)) => value_bytes(held),
        Value::List(values) => values.iter().map(value_bytes).fold(0, u64::saturating_add),
        Value::Struct(held) => fields(held),
        Value::Variant(name, held) => (name.len() as u64).saturating_add(fields(held)),
        _ => 0,
    };
    VALUE_BYTES.saturating_add(held)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_entities_counts_root_and_descendants() {
        let mut world = World::default();
        let root = world.spawn(());
        assert_eq!(world.tree_entities(root), 1);
        let left = world.spawn(());
        let right = world.spawn(());
        let leaf = world.spawn(());
        world.set_parent(left, Some(root)).expect("alive");
        world.set_parent(right, Some(root)).expect("alive");
        world.set_parent(leaf, Some(left)).expect("alive");
        assert_eq!(world.tree_entities(root), 4);
        assert_eq!(world.tree_entities(left), 2);
        assert_eq!(world.tree_entities(right), 1);
        world.despawn(root).expect("alive");
        assert_eq!(world.tree_entities(root), 0);
    }
}
