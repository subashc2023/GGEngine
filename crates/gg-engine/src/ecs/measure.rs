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
//! - Each table counts, empty or not, and so does what rapier keeps for each body, collider,
//!   character and joint, and what scripts' components that left their entities keep ([`Gone`]).
//! - What a [`Measured`] keeps makes a measure walk only the rows changed since the last.

use std::any::{Any, TypeId};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::ptr;
use std::rc::Rc;
use std::sync::{Arc, Weak};

use super::declared::{Declared, Kind, Slot};
use super::scene::Expanding;
use super::table::{ComponentId, Table};
use super::{Entity, Events, Gone, Parent, World, hash};
#[cfg(doc)]
use crate::Component;
use crate::assets::Assets;
use crate::reflect::{Ident, Reflect, Shape, Type, Types, Value};
use crate::{Prefab, PrefabRoot, SandCells, SwarmSpawner2D, Swarmer2D, Transform};

/// Bytes an entity measures beside its components: its slot, ID, place in its table and hash state.
pub(crate) const ENTITY_BYTES: u64 = 128;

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

/// Bytes rapier keeps for each 2D body, collider, character controller or joint beside its row:
/// its sets' entries, and its islands', broad phase's and graphs' parts of it.
const RAPIER_2D_BYTES: u64 = 1024;

/// Bytes rapier keeps for each 3D body, collider, character controller or joint beside its row,
/// as [`RAPIER_2D_BYTES`] counts them in 2D.
const RAPIER_3D_BYTES: u64 = 2048;

/// Bytes a reflection value measures beside its text and the values it holds: a [`Value`].
pub(crate) const VALUE_BYTES: u64 = 48;

/// Bytes a struct's field measures, as reflection holds it, beside its name's text and its value.
pub(crate) const FIELD_BYTES: u64 = 24;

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
pub(crate) struct Measured {
    /// Whether it measures content alone, leaving out what the engine may make of a row
    /// ([`Component::made_bytes`]): what a copy of the world holds ([`content`](Self::content)).
    content: bool,
    /// The world's serial and its types' revision, which the rest is of.
    of: Option<(u64, u64)>,
    /// What each component type's value measures, as types are met.
    types: BTreeMap<ComponentId, Cost>,
    /// By each table's place: the table's component types, and each column's rows as last walked.
    tables: Vec<Seen>,
    /// How many rows measures have walked, for tests of what a measure costs.
    #[cfg(test)]
    walked: u64,
    /// How many measures there were, for tests of what a mod's calls cost.
    #[cfg(test)]
    measures: u64,
}

/// What a component type's value measures.
struct Cost {
    /// The name of the type it was found for. A rewind can take a type away, and another can
    /// take its id.
    name: Box<str>,
    /// The declared type it was found for; `None` for a Rust type, which never changes.
    declared: Option<Arc<Declared>>,
    /// Its size in its row, at least: its described fields, 8 bytes a word, and what rapier keeps
    /// for it.
    size: u64,
    /// Whether each value's walk adds to its size: its values may hold strings or lists, or the
    /// engine makes more of them ([`Component::makes`]).
    walks: bool,
    /// Whether its values may hold strings or lists, so a walk of their content alone adds to
    /// their size.
    holds: bool,
    /// What a component at the type's default adds to a measure, once found.
    default: Option<u64>,
    /// Its text fields that read their text as more than it holds, as sand's cells read a run's
    /// count as that many cells, by index; once found.
    cells: Option<Box<[u32]>>,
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
    #[cfg(test)]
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
            #[cfg(test)]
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
    pub(crate) fn content() -> Self {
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
                    for seen in &mut self.tables {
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
            }
        }
        self.of = Some(of);
    }

    /// What a value of component type `id` measures.
    fn cost(&mut self, world: &World, id: ComponentId) -> &mut Cost {
        self.types.entry(id).or_insert_with(|| cost_of(world, id))
    }

    /// How many rows measures have walked.
    #[cfg(test)]
    pub(crate) fn walked(&self) -> u64 {
        self.walked
    }

    /// How many measures there were.
    #[cfg(test)]
    pub(crate) fn measures(&self) -> u64 {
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
    /// - Each table, empty or not, adds [`TABLE_BYTES`], and [`COLUMN_BYTES`] a column.
    /// - The events add what [`Events`] keeps of them, scripts' components that left their
    ///   entities what [`Gone`] keeps, and each declared type its fields' defaults
    ///   ([`declared_bytes`]).
    ///
    /// It walks only the rows `kept` hasn't seen since they changed. Where `kept` measures
    /// [content](Measured::content), it leaves out what the engine makes, and adds
    /// [`FREE_SLOT_BYTES`] for each slot no entity holds, which a copy holds too. It moves the
    /// change tick on, so marks made after it are told from those before. That's safe at any
    /// point, as a lockstep peer measures at each tick: each reader of marks asks which came after
    /// a tick it took, a cache kept by the tick only finds its values again, and no hash reads the
    /// tick itself.
    pub(crate) fn measure(&self, kept: &mut Measured) -> u64 {
        let _zone = gg_core::zone!();
        #[cfg(test)]
        {
            kept.measures += 1;
        }
        kept.fit(self);
        let now = self.change_tick.take();
        kept.tables.truncate(self.tables.len());
        let mut total = 0u64;
        for (at, table) in self.tables.iter().enumerate() {
            match kept.tables.get_mut(at) {
                Some(seen) if *seen.components == *table.components() => {}
                Some(seen) => *seen = Seen::of(table),
                None => kept.tables.push(Seen::of(table)),
            }
            let rows = table.entities().len() as u64;
            total = total.saturating_add(table_bytes(table.components().len()));
            total = total.saturating_add(rows.saturating_mul(ENTITY_BYTES));
            let content = kept.content;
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
                let column = kept.tables[at].columns[position].get_or_insert_with(Walked::default);
                total = total.saturating_add(column.walk(table, id, self, now, content));
                #[cfg(test)]
                {
                    kept.walked += std::mem::take(&mut column.walked);
                }
            }
        }
        let events = self.resource::<Events>().map_or(0, Events::bytes);
        let gone = self.resource::<Gone>().map_or(0, Gone::bytes);
        // A copy holds every slot, those its entities left too, which a world reuses as it spawns.
        // The slots are saved, so their count is alike on every peer.
        let free = match kept.content {
            true => {
                let living = self.tables.iter().map(|table| table.entities().len());
                let free = self.meta.len().saturating_sub(living.sum());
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
    pub(crate) fn table_bytes_gaining(&self, entity: Entity, id: Option<ComponentId>) -> u64 {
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
    pub(crate) fn table_bytes_losing(&self, entity: Entity, id: ComponentId) -> u64 {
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
    pub(crate) fn tables_bytes_from(&self, from: usize) -> u64 {
        let made = self.tables.get(from..).unwrap_or_default().iter();
        let made = made.map(|table| table_bytes(table.components().len()));
        made.fold(0, u64::saturating_add)
    }

    /// What a component of type `id` at its default adds to the world's measure: a row's bytes,
    /// its type's size, and its default's walk if the type walks.
    pub(crate) fn component_bytes(&self, kept: &mut Measured, id: ComponentId) -> u64 {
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
    pub(crate) fn given_text_bytes(
        &self,
        kept: &mut Measured,
        id: ComponentId,
        index: u32,
        text: &[u8],
    ) -> u64 {
        kept.fit(self);
        let known = kept.cost(self, id).cells.as_ref();
        let cells = match known.map(|cells| cells.contains(&index)) {
            Some(cells) => cells,
            None => {
                let found = self.cells_fields(id);
                let cells = found.contains(&index);
                kept.cost(self, id).cells = Some(found);
                cells
            }
        };
        text_measure(cells, text)
    }

    /// Type `id`'s text fields whose values are sand's cells, by index: none for a declared type,
    /// or a type without a default.
    fn cells_fields(&self, id: ComponentId) -> Box<[u32]> {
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
        let cells = texts.filter(|&(index, _)| {
            let any = column.part(0, index).map(|field| -> &dyn Any { field });
            any.is_some_and(<dyn Any>::is::<SandCells>)
        });
        cells.map(|(index, _)| index).collect()
    }

    /// What `root` and the entities under it measure, as [`measure`](Self::measure) counts them:
    /// an entity a spawn just made, with a prefab's instance if it has one.
    pub(crate) fn measure_tree(&self, kept: &mut Measured, root: Entity) -> u64 {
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

    /// What `entity`'s component of type `id` measures, as [`measure`](Self::measure) counts it; 0
    /// if it has none.
    pub(crate) fn row_bytes(&self, kept: &mut Measured, entity: Entity, id: ComponentId) -> u64 {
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
    pub(crate) fn makes(&self, id: ComponentId) -> bool {
        self.components.makes(id)
    }

    /// What the engine makes of `entity`'s component of type `id` beside its fields
    /// ([`Component::made_bytes`]); 0 if it has none.
    pub(crate) fn made_bytes(&self, entity: Entity, id: ComponentId) -> u64 {
        let Some(at) = self.location(entity) else {
            return 0;
        };
        let table = &self.tables[at.table as usize];
        let column = table.position(id).map(|position| table.column_at(position));
        column.map_or(0, |column| column.made_row(at.row as usize, self))
    }

    /// What field `index` of `entity`'s component of type `id` measures by its walk
    /// ([`hash::measure`]); 0 if it can't be reached.
    pub(crate) fn field_bytes(&self, entity: Entity, id: ComponentId, index: u32) -> u64 {
        let field = self.field_at(entity, id, index);
        field.map_or(0, |field| hash::measure(self, field))
    }

    /// What type `id` measures in the world's types if a script declared it, as the measure
    /// counts it ([`declared_bytes`]); 0 for a Rust type.
    pub(crate) fn type_bytes(&self, id: ComponentId) -> u64 {
        let declared = self.components.declared(id);
        declared.map_or(0, |declared| declared_type_bytes(declared))
    }

    /// What a spawner of `prefab` keeping `most` swarmers makes at most, as
    /// [`measure`](Self::measure) counts the entities of its instances: 0 for a `most` of 0, which
    /// spawns nothing.
    ///
    /// - A spawner spawns while the world holds fewer `Swarmer2D`s than its `most`, and so does
    ///   each spawner its instances hold, each instance a swarmer. So the instances of each prefab
    ///   they reach are at most the most `most` of its spawners, and all of them at most the most
    ///   of all their `most`s ([`Reach`]). It counts the smaller of those two sums. A prefab whose
    ///   spawners spawn it again counts so too.
    /// - An instance counts with the instance its swarmers drop as they die, so as many drops count
    ///   as instances. The world may hold more of a drop than that, up to 65,536
    ///   ([`Swarmer2D::drop`]): those count once they lie.
    /// - Spawners spawn apart from each other, so each counts its own most: a spawner in a spawned
    ///   instance counts again what its prefab reaches.
    /// - It loads each prefab's text once while the world's assets and types stay as they are
    ///   ([`Instances`]). So a spawner's writes and walks cost a lookup.
    pub(crate) fn spawned_bytes(&self, prefab: Prefab, most: u32) -> u64 {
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
            // A spawner keeping no swarmers spawns nothing.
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
            #[cfg(test)]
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
    #[cfg(test)]
    pub(crate) fn instance_bytes(&self, prefab: Prefab) -> u64 {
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
                let any: &dyn Any = &**column;
                let walk = if let Some(swarmers) = any.downcast_ref::<Vec<Swarmer2D>>() {
                    // What a swarmer drops counts by what its prefab reaches, as the drops are
                    // read, so a prefab that drops itself counts once.
                    instance
                        .drops
                        .extend(swarmers.iter().filter_map(|swarmer| swarmer.drop));
                    let measured = swarmers.iter().map(|swarmer| hash::measure(self, swarmer));
                    measured.fold(0, u64::saturating_add)
                } else if let Some(spawners) = any.downcast_ref::<Vec<SwarmSpawner2D>>() {
                    // What a spawner makes counts by what its prefab reaches.
                    let spawns = spawners.iter().filter_map(|spawner| {
                        (spawner.prefab).map(|prefab| (prefab, spawner.most))
                    });
                    instance.spawns.extend(spawns);
                    let measured = spawners.iter().map(|spawner| hash::measure(self, spawner));
                    measured.fold(0, u64::saturating_add)
                } else if walks {
                    column.measure_row(0, self)
                } else {
                    0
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
    #[cfg(test)]
    loaded: u64,
}

/// An instance of a prefab, as its text counts it.
struct Instance {
    /// What its entities measure, its spawners' rows included, except what they make.
    bytes: u64,
    /// Each of its spawners' prefab and `most`.
    spawns: Vec<(Prefab, u32)>,
    /// What its swarmers drop as they die.
    drops: Vec<Prefab>,
}

/// What a prefab's instances reach through the spawners they hold, and through those their spawns
/// hold, spawners keeping no swarmers left out. The prefab itself counts apart, since a spawner of
/// it adds its own `most`.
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
#[cfg(test)]
pub(crate) fn instances_loaded() -> u64 {
    INSTANCES.with_borrow(|instances| instances.loaded)
}

/// What `field`, which holds text, measures holding `text`: its bytes as a string's walk counts
/// them, or the grid sand's cells make of it ([`SandCells::text_bytes`]). Sand's cells are the one
/// engine type that reads text as more than it holds.
pub(crate) fn text_bytes(field: &dyn Reflect, text: &[u8]) -> u64 {
    let any: &dyn Any = field;
    text_measure(any.is::<SandCells>(), text)
}

/// What a table of `columns` columns measures, empty: [`TABLE_BYTES`], and [`COLUMN_BYTES`] a
/// column.
fn table_bytes(columns: usize) -> u64 {
    TABLE_BYTES.saturating_add(COLUMN_BYTES.saturating_mul(columns as u64))
}

/// What rapier keeps for each row of type `id` beside the row: [`RAPIER_2D_BYTES`] for a 2D body,
/// collider, character controller or joint, [`RAPIER_3D_BYTES`] for a 3D one, and 0 for other
/// types. A `TileMap`'s chunk colliders count as its tiles do.
fn rapier_bytes(world: &World, id: ComponentId) -> u64 {
    use crate::{
        BoxCollider2D, BoxCollider3D, CapsuleCollider3D, CharacterController2D,
        CharacterController3D, CircleCollider2D, Joint2D, Joint3D, MeshCollider3D, RigidBody2D,
        RigidBody3D, SphereCollider3D,
    };
    let dim2 = [
        TypeId::of::<RigidBody2D>(),
        TypeId::of::<BoxCollider2D>(),
        TypeId::of::<CircleCollider2D>(),
        TypeId::of::<CharacterController2D>(),
        TypeId::of::<Joint2D>(),
    ];
    let dim3 = [
        TypeId::of::<RigidBody3D>(),
        TypeId::of::<BoxCollider3D>(),
        TypeId::of::<SphereCollider3D>(),
        TypeId::of::<CapsuleCollider3D>(),
        TypeId::of::<MeshCollider3D>(),
        TypeId::of::<CharacterController3D>(),
        TypeId::of::<Joint3D>(),
    ];
    let is = |type_id: &TypeId| world.components.get(*type_id) == Some(id);
    match (dim2.iter().any(is), dim3.iter().any(is)) {
        (true, _) => RAPIER_2D_BYTES,
        (_, true) => RAPIER_3D_BYTES,
        _ => 0,
    }
}

/// What text measures as a field holds it: as sand's cells if `cells`, else as a string.
fn text_measure(cells: bool, text: &[u8]) -> u64 {
    match cells {
        true => SandCells::text_bytes(text),
        false => 8 + text.len() as u64,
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
/// [`declared_bytes`] counts it.
pub(crate) fn declaring_bytes(name: &str, fields: &[(Ident, Kind, Value)]) -> u64 {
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
            cells: None,
        };
    }
    let (size, holds) = described(&world.components.ty(id), world.components.types(), 0);
    Cost {
        name,
        declared: None,
        size: size.saturating_add(rapier_bytes(world, id)),
        walks: holds || world.components.makes(id),
        holds,
        default: None,
        cells: None,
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
    use crate::{Belt, BeltItem, BulletEmitter2D, Component, Name, Sand, TileWorld, Transform};

    /// A component holding a string and a list, which a measure walks.
    #[derive(Clone, Component)]
    struct Note {
        text: String,
        marks: Vec<u32>,
    }

    /// A world's measure counts entities, components, strings, lists, belts' items and room, tile
    /// edits, events and declared types, and grows with each.
    #[test]
    fn a_measure_counts_each_part_of_the_world() {
        let mut world = World::seeded(1);
        let mut kept = Measured::default();
        assert_eq!(
            world.measure(&mut kept),
            0,
            "an empty world measures nothing"
        );
        let plain = world.spawn(Transform::IDENTITY);
        let one = world.measure(&mut kept);
        assert!(one >= ENTITY_BYTES, "{one}");
        let note = world.spawn(Note {
            text: String::new(),
            marks: Vec::new(),
        });
        let noted = world.measure(&mut kept);
        world.get_mut::<Note>(note).expect("a note").text = "x".repeat(1000);
        let texted = world.measure(&mut kept);
        assert!(texted >= noted + 1000, "{noted} then {texted}");
        world.get_mut::<Note>(note).expect("a note").marks = vec![1; 100];
        assert!(world.measure(&mut kept) >= texted + 800);
        let line = world.spawn(Belt::default());
        let before = world.measure(&mut kept);
        let belt = world.get_mut::<Belt>(line).expect("a belt");
        belt.items.push(BeltItem { gap: 0, kind: 1 });
        belt.items.push(BeltItem { gap: 64, kind: 1 });
        assert!(world.measure(&mut kept) >= before + 2 * 8);
        // A belt counts the room it keeps for items, 8 bytes each, as soon as it's long.
        let before = world.measure(&mut kept);
        world.get_mut::<Belt>(line).expect("a belt").length = 1 << 20;
        let longer = world.measure(&mut kept);
        assert_eq!(longer - before, ((1 << 20) / 64 - 2048 / 64) * 8);
        let tiles = world.spawn((Transform::IDENTITY, TileWorld::default()));
        let before = world.measure(&mut kept);
        let tile_world = world.get_mut::<TileWorld>(tiles).expect("a tile world");
        for column in 0..100 {
            tile_world.set(None::<crate::Generator<'_>>, [column, 0], '#');
        }
        assert!(world.measure(&mut kept) >= before + 100 * 8);
        let before = world.measure(&mut kept);
        let event = Value::Struct(vec![(Ident::Borrowed("s"), Value::String("y".repeat(500)))]);
        world.send_value(plain, "Ping", event).expect("sent");
        assert!(world.measure(&mut kept) >= before + 500);
        // A declared type's default is held twice: as its slot and as its description's value.
        let before = world.measure(&mut kept);
        let default = Value::String("z".repeat(3000));
        let fields = vec![(Ident::Borrowed("s"), Kind::Text, default)];
        world.declare("Wide", "", fields).expect("declared");
        assert!(world.measure(&mut kept) >= before + 6000);
    }

    /// The engine's types that make more than their fields hold are walked row by row, which is
    /// where a measure reads what they make, though some hold no string or list.
    #[test]
    fn the_engine_s_types_that_make_more_are_walked() {
        let mut world = World::seeded(1);
        let registered = world.register_all::<(Sand, Belt, TileWorld, crate::PathGrid)>();
        registered.expect("described");
        let registered = world.register_all::<(
            crate::TileGen,
            crate::TerrainGen,
            crate::BulletEmitter2D,
            crate::SwarmSpawner2D,
            crate::Swarmer2D,
        )>();
        registered.expect("described");
        for name in [
            "Sand",
            "Belt",
            "TileWorld",
            "PathGrid",
            "TileGen",
            "TerrainGen",
            "BulletEmitter2D",
            "SwarmSpawner2D",
            "Swarmer2D",
        ] {
            let id = world.component_named(name).expect("registered");
            assert!(world.components.makes(id), "{name}");
            assert!(cost_of(&world, id).walks, "{name}");
        }
    }

    /// A prefab's instance measures before it's spawned what it measures once spawned, though the
    /// world has yet to register its root's `Transform` and `PrefabRoot`.
    #[test]
    fn a_prefab_s_instance_measures_alike_before_it_s_spawned() {
        let mut world = World::seeded(1);
        world.register::<Note>().expect("described");
        let mut scratch = world.scratch();
        let note = |text: &str, marks: Vec<u32>| Note {
            text: text.to_owned(),
            marks,
        };
        let root = scratch.spawn(note(&"n".repeat(100), vec![1, 2]));
        let child = scratch.spawn(note("", Vec::new()));
        scratch.set_parent(child, Some(root)).expect("parented");
        let text = scratch.save_scene(&[root]).expect("saved");
        let path = "notes.prefab";
        let assets = world.assets_mut();
        let prefab = assets.add_prefab(path.into(), path.into(), Some(text.into()));
        let counted = world.instance_bytes(prefab);
        assert!(world.component::<Transform>().is_none());
        assert!(world.component::<crate::PrefabRoot>().is_none());
        let spawned = prefab
            .spawn(&mut world, Transform::IDENTITY)
            .expect("spawned");
        let measured = world.measure_tree(&mut Measured::default(), spawned);
        assert_eq!(measured, counted);
    }

    /// A prefab's text, hand-written: a root named `root`, and under it a part for each of
    /// `spawns`, holding a spawner of that prefab, by path, keeping that most.
    fn spawning(spawns: &[(&str, u32)]) -> String {
        let root = "\"0000000000000a01\": (Name: (\"root\"))".to_owned();
        let parts = spawns.iter().enumerate().map(|(n, (prefab, most))| {
            format!(
                "\"{:016x}\": (SwarmSpawner2D: (prefab: Some(\"{prefab}\"), most: {most}), \
                 Parent: (\"0000000000000a01\"))",
                0xb01 + n
            )
        });
        let entities: Vec<String> = std::iter::once(root).chain(parts).collect();
        format!("(entities: {{{}}})\n", entities.join(", "))
    }

    /// A world that has loaded each of `prefabs`, a path and its text, and their handles.
    fn with_prefabs<P: AsRef<str>>(prefabs: &[(P, String)]) -> (World, Vec<Prefab>) {
        let mut world = World::seeded(1);
        let registered = world.register_all::<(Transform, Name, SwarmSpawner2D)>();
        registered.expect("described");
        let assets = world.assets_mut();
        let loaded = prefabs.iter().map(|(path, text)| {
            let path: Arc<str> = path.as_ref().into();
            assets.add_prefab(path.clone(), path, Some(text.as_str().into()))
        });
        let loaded = loaded.collect();
        (world, loaded)
    }

    /// A spawner loads each prefab its instances reach once, however many spawners reach it, and
    /// counts again once the world's assets or types change. It counts as many of the largest
    /// instance as the most of its `most` and theirs, however long the chain, or each prefab at
    /// the most of its spawners' `most`s where that's less.
    #[test]
    fn a_spawner_loads_each_prefab_it_reaches_once() {
        let (mut world, prefabs) = with_prefabs(&[
            ("leaf.prefab", spawning(&[])),
            ("middle.prefab", spawning(&[("leaf.prefab", 2); 3])),
            ("top.prefab", spawning(&[("middle.prefab", 2); 3])),
        ]);
        let [leaf, top] = [prefabs[0], prefabs[2]];
        let loaded = instances_loaded();
        let counted = world.spawned_bytes(top, 5);
        assert_eq!(instances_loaded() - loaded, 3, "each prefab once");
        let largest = world.instance_bytes(top);
        assert!(world.instance_bytes(leaf) < largest);
        assert_eq!(counted, 5 * largest, "five of the largest instance");
        assert_eq!(
            world.spawned_bytes(top, 1),
            2 * largest,
            "the most its spawns keep"
        );
        assert_eq!(instances_loaded() - loaded, 3, "counted already");
        world.register::<Belt>().expect("described");
        assert_eq!(world.spawned_bytes(top, 5), counted);
        assert_eq!(instances_loaded() - loaded, 6, "the types changed");
        world
            .assets_mut()
            .add_prefab("other".into(), "other".into(), None);
        assert_eq!(world.spawned_bytes(top, 5), counted);
        assert_eq!(instances_loaded() - loaded, 9, "the assets changed");
        // Each of 8 spawns the next, the last keeping 7 swarmers.
        let chain: Vec<(String, String)> = (0..8)
            .map(|n| {
                let next = format!("chain{}.prefab", n + 1);
                let spawns = match n {
                    0..6 => vec![(next.as_str(), 2)],
                    6 => vec![(next.as_str(), 7)],
                    _ => Vec::new(),
                };
                (format!("chain{n}.prefab"), spawning(&spawns))
            })
            .collect();
        let (world, prefabs) = with_prefabs(&chain);
        let largest = world.instance_bytes(prefabs[0]);
        assert_eq!(world.spawned_bytes(prefabs[0], 1), 7 * largest);
        // A large boss whose spawner keeps 100 small minions, beside 20 that keep none.
        let mut boss = vec![("minion.prefab", 100)];
        boss.extend([("minion.prefab", 0); 20]);
        let (world, prefabs) = with_prefabs(&[
            ("boss.prefab", spawning(&boss)),
            ("minion.prefab", spawning(&[])),
        ]);
        let [boss, minion] = [0, 1].map(|at| world.instance_bytes(prefabs[at]));
        assert!(boss + 100 * minion < 100 * boss, "{boss} and {minion}");
        assert_eq!(world.spawned_bytes(prefabs[0], 1), boss + 100 * minion);
    }

    /// A prefab whose spawners spawn it again, through any others, counts as many of the largest
    /// instance it reaches as the most its spawners keep, whichever is counted first: the world's
    /// swarmers hold them all to it. A spawner keeping none counts nothing, and its prefab isn't
    /// reached.
    #[test]
    fn a_prefab_that_spawns_itself_counts_the_most_its_spawners_keep() {
        let prefabs = [
            ("self.prefab", spawning(&[("self.prefab", 2)])),
            ("zero.prefab", spawning(&[("two.prefab", 0)])),
            ("two.prefab", spawning(&[("zero.prefab", 4)])),
            ("outer.prefab", spawning(&[("self.prefab", 0)])),
            ("apart.prefab", spawning(&[])),
        ];
        let (world, made) = with_prefabs(&prefabs);
        let first: Vec<u64> = (made.iter())
            .map(|&prefab| world.spawned_bytes(prefab, 3))
            .collect();
        let (world, made) = with_prefabs(&prefabs);
        let mut last: Vec<u64> = (made.iter().rev())
            .map(|&prefab| world.spawned_bytes(prefab, 3))
            .collect();
        last.reverse();
        assert_eq!(first, last, "alike whichever is counted first");
        let one = |at: usize| world.instance_bytes(made[at]);
        let expected = [
            3 * one(0),
            3 * one(1),
            4 * one(1).max(one(2)),
            3 * one(3),
            3 * one(4),
        ];
        assert_eq!(first, expected);
        assert_eq!(world.spawned_bytes(made[0], 1), 2 * one(0));
        assert_eq!(world.spawned_bytes(made[0], 0), 0, "a spawner keeping none");
    }

    /// A world holding a row that measures past any room measures past it, though another row of
    /// its column measures little: a column's rows sum exactly.
    #[test]
    fn a_row_past_any_room_keeps_the_world_past_it() {
        let mut world = World::seeded(1);
        world.register::<BulletEmitter2D>().expect("described");
        world.spawn(BulletEmitter2D {
            count: u32::MAX,
            ticks: u32::MAX,
            ..BulletEmitter2D::default()
        });
        world.spawn(BulletEmitter2D::default());
        assert_eq!(world.measure(&mut Measured::default()), u64::MAX);
    }

    /// A type declared or registered since a measure leaves what it walked of the others, so a
    /// mod's script that declares one doesn't make the next measure walk the world again. A type
    /// declared again walks its rows afresh.
    #[test]
    fn a_measure_keeps_what_it_walked_of_types_that_stay() {
        let mut world = World::seeded(1);
        let mut kept = Measured::default();
        let text = |default: &str| {
            let default = Value::String(default.to_owned());
            vec![(Ident::Borrowed("s"), Kind::Text, default)]
        };
        let said = world.declare("Said", "", text("")).expect("declared");
        for _ in 0..64 {
            let note = world.spawn(Note {
                text: "n".repeat(100),
                marks: Vec::new(),
            });
            world.add_default(note, "Said").expect("added");
        }
        let fresh = |world: &World| world.measure(&mut Measured::default());
        world.measure(&mut kept);
        assert_eq!(kept.walked(), 128, "each row of each type that walks");
        world.declare("Other", "", text("x")).expect("declared");
        world.register::<Belt>().expect("registered");
        assert_eq!(world.measure(&mut kept), fresh(&world));
        assert_eq!(kept.walked(), 128, "new types walk no row again");
        world
            .redeclare(said, "", text("y"))
            .expect("declared again");
        assert_eq!(world.measure(&mut kept), fresh(&world));
        assert_eq!(kept.walked(), 192, "a type declared again walks its rows");
    }

    /// A sand grid measures the cells its size calls for before a step makes them, and alike after:
    /// two bytes a cell and more. Cells read from text measure what their text said.
    #[test]
    fn a_sand_grid_measures_its_size_before_it_s_made() {
        let mut world = World::seeded(1);
        let mut kept = Measured::default();
        world.register::<Sand>().expect("described");
        let empty = world.measure(&mut kept);
        let grid = world.spawn(Sand {
            width: 4096,
            height: 4096,
            ..Sand::default()
        });
        let unmade = world.measure(&mut kept) - empty;
        assert!(unmade >= 2 << 24, "{unmade}");
        crate::sand::fill(&mut world);
        let cells = &world.get::<Sand>(grid).expect("a grid").cells;
        assert_eq!(cells.width(), 4096, "made");
        let text = cells.text();
        let counted = hash::measure(&world, cells);
        assert_eq!(world.measure(&mut kept) - empty, unmade, "alike once made");
        assert_eq!(
            SandCells::text_bytes(text.as_bytes()),
            counted,
            "a text counts what it makes"
        );
        assert_eq!(SandCells::text_bytes(b"not cells"), 16);
    }

    /// A measure kept between changes walks only the rows changed since, or whose entity did. So a
    /// world of large strings costs a measure what a changed row costs, and a row taken out costs
    /// the row that took its place.
    #[test]
    fn a_measure_walks_only_the_rows_changed_since() {
        let mut world = World::seeded(1);
        let mut kept = Measured::default();
        let notes: Vec<Entity> = (0..256)
            .map(|_| {
                world.spawn(Note {
                    text: "n".repeat(1 << 16),
                    marks: Vec::new(),
                })
            })
            .collect();
        let fresh = |world: &World| world.measure(&mut Measured::default());
        world.measure(&mut kept);
        assert_eq!(kept.walked(), 256, "a first measure walks each row");
        assert_eq!(world.measure(&mut kept), fresh(&world));
        assert_eq!(kept.walked(), 256, "an unchanged world walks none");
        world
            .get_mut::<Note>(notes[7])
            .expect("a note")
            .marks
            .push(1);
        assert_eq!(world.measure(&mut kept), fresh(&world));
        assert_eq!(kept.walked(), 257, "one row changed");
        world.despawn(notes[3]).expect("alive");
        assert_eq!(world.measure(&mut kept), fresh(&world));
        assert_eq!(
            kept.walked(),
            258,
            "the last row took the place of the one gone"
        );
    }

    /// A script's component that left its entity measures what it held while the world's `Gone`
    /// keeps it for the script's `removed`: a field of 1 MiB still counts once its entity goes.
    #[test]
    fn what_scripts_components_leave_counts_until_taken() {
        let mut world = World::seeded(1);
        let text = vec![(
            Ident::Borrowed("s"),
            Kind::Text,
            Value::String(String::new()),
        )];
        let said = world.declare("Said", "", text).expect("declared");
        let entity = world.spawn(());
        world.add_default(entity, "Said").expect("added");
        let field = world.field_to_set(entity, said, 0, None).expect("a field");
        field
            .set_value(&Value::String("s".repeat(1 << 20)))
            .expect("set");
        world.start(entity, said);
        world.despawn(entity).expect("alive");
        let measured = world.measure(&mut Measured::default());
        assert!(measured >= 1 << 20, "{measured}");
    }

    /// Physics' bodies, colliders, characters and joints count what rapier keeps for each beside
    /// their rows: a 2D body and its box at least 2 KiB, a 3D one's 4 KiB.
    #[test]
    fn physics_counts_what_rapier_keeps() {
        let measure = |dim3: bool| {
            let mut world = World::seeded(1);
            for _ in 0..100 {
                match dim3 {
                    false => world.spawn((
                        crate::RigidBody2D::default(),
                        crate::BoxCollider2D::default(),
                    )),
                    true => world.spawn((
                        crate::RigidBody3D::default(),
                        crate::BoxCollider3D::default(),
                    )),
                };
            }
            world.measure(&mut Measured::default())
        };
        assert!(measure(false) >= 100 * 2048, "{}", measure(false));
        assert!(measure(true) >= 100 * 4096, "{}", measure(true));
    }

    /// A row of 2 KiB.
    #[derive(Clone, Component)]
    struct Wide {
        cells: [u64; 256],
    }

    /// The world counts each table, empty or not, and a table gives back the room of rows it
    /// lost where the tables' room is large: 40,000 rows of 2 KiB despawned leave a table of no
    /// room within 16 ticks. A world of less room keeps it, so its tables allocate nothing.
    #[test]
    fn tables_count_and_give_back_their_room() {
        let room = |world: &World| -> usize {
            let memory = world.memory();
            let columns = memory.tables[0].columns.iter();
            columns.map(|(_, room, _)| room).sum()
        };
        let mut world = World::seeded(1);
        let wide = || Wide { cells: [0; 256] };
        let rows: Vec<Entity> = (0..40_000).map(|_| world.spawn(wide())).collect();
        world.spawn(Note {
            text: String::new(),
            marks: Vec::new(),
        });
        let full = world.measure(&mut Measured::default());
        for row in rows {
            world.despawn(row).expect("alive");
        }
        let emptied = world.measure(&mut Measured::default());
        assert!(emptied >= 2 * 256, "{emptied}: two tables");
        assert!(emptied < full / 1000, "{emptied} of {full}");
        for _ in 0..16 {
            world.begin_tick();
        }
        assert_eq!(room(&world), 0, "the room of 40,000 rows");
        let mut small = World::seeded(1);
        let rows: Vec<Entity> = (0..1_000).map(|_| small.spawn(wide())).collect();
        for row in rows {
            small.despawn(row).expect("alive");
        }
        for _ in 0..16 {
            small.begin_tick();
        }
        assert!(
            room(&small) >= 1_000 * 2048,
            "a world of 2 MiB keeps its room"
        );
    }

    /// A measure kept between changes counts what a fresh one does, through spawns, despawns,
    /// writes, moves between tables, copies and rewinds.
    #[test]
    fn a_kept_measure_counts_what_a_fresh_one_does() {
        let mut world = World::seeded(1);
        let mut kept = Measured::default();
        let fresh = |world: &World| world.measure(&mut Measured::default());
        let notes: Vec<Entity> = (0..50)
            .map(|i| {
                world.spawn(Note {
                    text: "n".repeat(i),
                    marks: vec![0; i % 7],
                })
            })
            .collect();
        assert_eq!(world.measure(&mut kept), fresh(&world));
        let snapshot = world.clone();
        let mut state = 7u64;
        for step in 0..200 {
            let bits = crate::ecs::splitmix64(&mut state);
            let note = notes[(bits % notes.len() as u64) as usize];
            if !world.contains(note) {
                continue;
            }
            match (bits >> 8) % 5 {
                0 => world.get_mut::<Note>(note).expect("a note").text.push('x'),
                1 => {
                    world.insert(note, Transform::IDENTITY).expect("alive");
                }
                2 => world.despawn(note).expect("alive"),
                3 => world.get_mut::<Note>(note).expect("a note").marks.clear(),
                _ => {
                    world.spawn(Note {
                        text: "s".repeat(step),
                        marks: Vec::new(),
                    });
                }
            }
            if step % 3 == 0 {
                assert_eq!(world.measure(&mut kept), fresh(&world), "step {step}");
            }
            if step == 100 {
                world.rewind(&snapshot);
                assert_eq!(world.measure(&mut kept), fresh(&world), "rewound");
            }
        }
        let copy = world.clone();
        assert_eq!(copy.measure(&mut kept), fresh(&world), "a copy");
        assert_eq!(world.measure(&mut kept), fresh(&world));
    }
}
