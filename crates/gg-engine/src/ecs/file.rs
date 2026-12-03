//! The world saved whole as text and loaded back.
//!
//! So a restart in another process goes on where the world was. A snapshot holds:
//!
//! - Each slot with its generation: the free ones in the order they're taken, and every other
//!   entity-less slot (kept vacant by a log, or retired). So a load makes no more slots than lines
//!   name.
//! - Each table in creation order, empty ones too, with its rows in order. A row holds the entity's
//!   slot, ID and component values. Values are written like a recording writes them, by field
//!   names.
//! - Each parent's children in order.
//! - The ID stream.
//! - The resources that save themselves ([`Saved`](super::Saved)).
//!
//! A load is the world saved, hash for hash, except:
//!
//! - Slots a log kept vacant are freed, because no log in another process gives them back.
//! - What's opaque comes back only into a process whose layers added the same assets in the same
//!   order. Otherwise it's left out.
//!
//! A component whose type changed since is matched to the new type by field names
//! ([`World::load_whole`]).

use std::any::{TypeId, type_name};
use std::collections::{BTreeMap, HashMap};
use std::num::NonZeroU32;
use std::sync::Mutex;

use gg_core::math::Quat;
use gg_core::{Error, Result};

use super::MAX_DEPTH;
use super::hierarchy::Links;
use super::id::IdStream;
use super::packed::{Columns, Schema};
use super::scene::NO_HINTS;
use super::table::ComponentId;
use super::{Component, Deferred, Entity, EntityId, Meta, Parent, World, next_serial};
use crate::cells::Seen;
use crate::recording::text::Text;
use crate::reflect::{Field, Ident, Meta as Hints, Shape, Type, Value};

/// What a load changed to match the types as they are: each change once, with its count.
///
/// It is for warnings about what a restart gave up.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    noted: BTreeMap<String, u64>,
    /// Models' nodes whose draws named other assets, given their parts' draws again. They draw as
    /// before, so they aren't warned of. Where the world holds them can differ.
    redrawn: u64,
}

impl Changes {
    pub(crate) fn note(&mut self, change: String) {
        *self.noted.entry(change).or_default() += 1;
    }

    /// Whether the load changed nothing, so the world hashes as it was saved.
    pub(crate) fn is_empty(&self) -> bool {
        self.noted.is_empty() && self.redrawn == 0
    }

    /// Each change to warn of with its count, in text order.
    pub(crate) fn iter(&self) -> impl Iterator<Item = (&str, u64)> {
        self.noted
            .iter()
            .map(|(change, &count)| (change.as_str(), count))
    }

    /// How many models' nodes took their parts' draws again.
    pub(crate) fn redrawn(&self) -> u64 {
        self.redrawn
    }

    /// Adds `other`'s changes and counts to these.
    pub(super) fn merge(&mut self, other: Self) {
        for (change, count) in other.noted {
            *self.noted.entry(change).or_default() += count;
        }
        self.redrawn += other.redrawn;
    }
}

/// A world as a load reads it from text or bytes, before it's built ([`World::build_world`]).
pub(super) struct Read<'t> {
    pub(super) stream: u64,
    pub(super) slots: usize,
    /// Each slot's generation other than the least, with where it was given.
    pub(super) generations: Vec<(usize, u32, NonZeroU32)>,
    pub(super) free: Vec<(usize, u32)>,
    pub(super) vacant: Vec<(usize, u32)>,
    pub(super) tables: Vec<ReadTable<'t>>,
    /// Each parent's ID and its children's, in order.
    pub(super) children: Vec<(usize, EntityId, Vec<EntityId>)>,
    /// Each saved resource's name and text.
    pub(super) resources: Vec<(usize, &'t str, &'t str)>,
    /// What a place in the read is counted in, for errors: `line` or `byte`.
    pub(super) unit: &'static str,
    /// The types bytes describe their values by; empty for text.
    pub(super) schema: Schema,
}

pub(super) struct ReadTable<'t> {
    pub(super) line: usize,
    pub(super) types: Vec<&'t str>,
    pub(super) rows: Vec<ReadRow<'t>>,
    /// Its rows column by column, if read from bytes.
    pub(super) packed: Option<Columns<'t>>,
}

impl ReadTable<'_> {
    /// Each row's place in the read, slot and ID.
    fn entries(&self) -> impl Iterator<Item = (usize, u32, EntityId)> + '_ {
        let rows = self.rows.iter().map(|row| (row.line, row.slot, row.id));
        let packed = self.packed.iter().flat_map(|packed| {
            let entries = packed.slots.iter().zip(&packed.ids);
            entries.map(|(&slot, &id)| (self.line, slot, id))
        });
        rows.chain(packed)
    }

    fn len(&self) -> usize {
        self.rows.len() + self.packed.as_ref().map_or(0, |packed| packed.slots.len())
    }
}

/// What a load's rows changed to match the types, and the opaque state they left out.
pub(super) struct Built<'c, 't> {
    pub(super) changes: &'c mut Changes,
    pub(super) unnamed: &'c mut Vec<(Entity, ComponentId, &'t str)>,
}

/// A row as a load reads it: values in table order, and opaque state by column place.
pub(super) struct ReadRow<'t> {
    pub(super) line: usize,
    pub(super) slot: u32,
    pub(super) id: EntityId,
    pub(super) values: Vec<Text>,
    pub(super) opaque: Vec<(usize, &'t str)>,
}

impl World {
    /// Writes the world whole, as the module says.
    ///
    /// Fails like [`Saved::save`](super::Saved::save), and with:
    ///
    /// - `snapshot.bad_name`: a component's or saved resource's type name isn't a word, so its line
    ///   wouldn't read back.
    /// - `snapshot.too_deep`: a value nests deeper than a scene's limit, so no load would read it.
    /// - `snapshot.line_break`: opaque state or a resource's text breaks its line.
    pub(crate) fn save_whole(&self, out: &mut String) -> Result<()> {
        self.save_seen(out, None)
    }

    /// Like [`save_whole`](Self::save_whole), but only what `seen` sees: a server's client's state.
    ///
    /// Hidden entities' slots are written retired at the highest generation. So a load spawns
    /// nothing there, and later spawns take the same slots as here. In a world with cells, `seen`'s
    /// cell state replaces the world's. `None` sees everything.
    ///
    /// Fails like `save_whole`.
    pub(crate) fn save_seen(&self, out: &mut String, seen: Option<&Seen>) -> Result<()> {
        use std::fmt::Write as _;

        let _zone = gg_core::zone!();
        let hidden = seen.map_or(&[][..], |seen| &seen.hidden[..]);
        self.save_head(out, hidden);
        for table in 0..self.tables.len() {
            self.save_table(out, table, hidden)?;
        }
        self.save_children(out, hidden);
        for (name, text) in self.save_resources(seen)? {
            writeln!(out, "resource {name} {text}").expect("a string takes any text");
        }
        Ok(())
    }

    /// Writes [`save_seen`](Self::save_seen)'s lines before the tables.
    ///
    /// They are the stream, slots, generations, and free and vacant slots. The entities `hidden`
    /// marks are hidden like [`Seen`]'s.
    pub(crate) fn save_head(&self, out: &mut String, hidden: &[bool]) {
        use std::fmt::Write as _;

        let text = "a string takes any text";
        writeln!(out, "stream {:016x}", self.stream.state()).expect(text);
        writeln!(out, "slots {}", self.meta.len()).expect(text);
        for (index, meta) in self.meta.iter().enumerate() {
            if hidden.get(index) == Some(&true) {
                writeln!(out, "generation {index} {}", NonZeroU32::MAX).expect(text);
            } else if meta.generation != NonZeroU32::MIN {
                writeln!(out, "generation {index} {}", meta.generation).expect(text);
            }
        }
        out.push_str("free");
        for index in &self.free {
            write!(out, " {index}").expect(text);
        }
        out.push('\n');
        let mut vacant: Vec<bool> = (self.meta.iter().enumerate())
            .map(|(index, meta)| meta.location.is_none() || hidden.get(index) == Some(&true))
            .collect();
        for &index in &self.free {
            vacant[index as usize] = false;
        }
        out.push_str("vacant");
        for (index, _) in vacant.iter().enumerate().filter(|&(_, &vacant)| vacant) {
            write!(out, " {index}").expect(text);
        }
        out.push('\n');
    }

    /// Writes table `table`: its `table` line and rows, each followed by its `opaque` lines,
    /// skipping entities `hidden` marks.
    ///
    /// Fails like `save_seen` for names and values.
    pub(crate) fn save_table(&self, out: &mut String, table: usize, hidden: &[bool]) -> Result<()> {
        use std::fmt::Write as _;

        use crate::recording::text;

        let text = "a string takes any text";
        let id = |entity: Entity| self.id(entity).expect("a row's entity is alive");
        let table = &self.tables[table];
        out.push_str("table");
        for &component in table.components() {
            let name = self.components.name(component);
            one_word(name)?;
            write!(out, " {name}").expect(text);
        }
        out.push('\n');
        for (row, &entity) in table.entities().iter().enumerate() {
            if super::hash::hidden(hidden, entity) {
                continue;
            }
            write!(out, "row {} {} ", entity.index, id(entity)).expect(text);
            let values: Vec<Value> = (table.columns().iter())
                .map(|column| column.value(row))
                .collect();
            let name = |at: usize| self.components.name(table.components()[at]);
            if let Some(at) = values.iter().position(|value| depth(value) > MAX_DEPTH) {
                return Err(Error::new(
                    "snapshot.too_deep",
                    format!(
                        "entity {}'s `{}` is more than {MAX_DEPTH} levels deep, the most a \
                         snapshot nests, as a scene does",
                        id(entity),
                        name(at)
                    ),
                ));
            }
            text::write(out, &Value::List(values), self);
            out.push('\n');
            for (at, column) in table.columns().iter().enumerate() {
                if let Some(opaque) = column.opaque(row) {
                    let what = format!("entity {}'s `{}`", id(entity), name(at));
                    one_line(&opaque, &what)?;
                    writeln!(out, "opaque {at} {opaque}").expect(text);
                }
            }
        }
        Ok(())
    }

    /// Writes [`save_seen`](Self::save_seen)'s `children` lines: each parent's, in table and row
    /// order, skipping entities `hidden` marks.
    pub(crate) fn save_children(&self, out: &mut String, hidden: &[bool]) {
        use std::fmt::Write as _;

        let text = "a string takes any text";
        let id = |entity: Entity| self.id(entity).expect("a row's entity is alive");
        // A view hides an entity with its subtree, so a shown parent has all its children shown.
        for table in &self.tables {
            let shown = |&&entity: &&Entity| !super::hash::hidden(hidden, entity);
            for &entity in table.entities().iter().filter(shown) {
                let mut children = self.children(entity).expect("a row's entity is alive");
                let Some(first) = children.next() else {
                    continue;
                };
                write!(out, "children {} {}", id(entity), id(first)).expect(text);
                for child in children {
                    write!(out, " {}", id(child)).expect(text);
                }
                out.push('\n');
            }
        }
    }

    /// The text of each self-saving resource, by name, for [`save_seen`](Self::save_seen)'s
    /// `resource` lines.
    ///
    /// They come in the order their types first came. Each shows what `seen` sees
    /// ([`Saved::save_seen`](super::Saved::save_seen)), with cells' state replacing the world's.
    ///
    /// Fails like a resource's `save_seen`, and with:
    ///
    /// - `snapshot.bad_name` for a name that isn't a word;
    /// - `snapshot.line_break` for text with a line break.
    pub(crate) fn save_resources(
        &self,
        seen: Option<&Seen>,
    ) -> Result<Vec<(&'static str, String)>> {
        self.resources.save(self, seen)
    }

    /// Replaces this world's entities, resources and ID stream with the world `lines` give.
    ///
    /// Each line comes with its file line number, as [`save_whole`](Self::save_whole) wrote them.
    /// The world keeps its component types and assets. Returns what the load changed to match the
    /// types as they are, so the world may differ from what was saved.
    ///
    /// A component whose type changed is matched by field and variant names:
    ///
    /// - A field the type lacks is dropped. A field the value lacks takes its default.
    /// - A number of another kind is taken where it's exactly a number of the field's kind.
    /// - A texture is found by name or file path, and an entity by ID.
    /// - A component whose value can't be given, or whose type is gone, is left out. Its entity
    ///   goes on without it.
    ///
    /// A component opaque as a whole is left out too. The exception is when `opaque` says the
    /// process's layers added the same assets in the same order, so the component's state names
    /// them. When opaque state is left out, models' nodes take their parts' draws again, unwarned
    /// ([`Changes::redrawn`]). A resource is made by the [`Saved`](super::Saved) type of its name,
    /// and left out if there's none. A held resource whose type the file lacks stays as the layers
    /// made it.
    ///
    /// Fails, changing nothing, with:
    ///
    /// - `snapshot.syntax` for a line that isn't one;
    /// - `snapshot.bad` for lines that don't make a world: a slot count other than the slots
    ///   named, a slot past the count or given twice, an ID given twice, a child with two parents,
    ///   a parent its child doesn't name, or an entity among its own ancestors.
    pub(crate) fn load_whole<'t>(
        &mut self,
        lines: impl IntoIterator<Item = (usize, &'t str)>,
        opaque: bool,
    ) -> Result<Changes> {
        let _zone = gg_core::zone!();
        let bad =
            |line: usize, what: String| Error::new("snapshot.bad", format!("line {line}: {what}"));
        let syntax =
            |line: usize, what: &str| Error::new("snapshot.syntax", format!("line {line}: {what}"));
        let (mut stream, mut slots) = (None, None);
        let mut generations = Vec::new();
        let mut free = Vec::new();
        let mut vacant = Vec::new();
        let mut tables: Vec<ReadTable<'t>> = Vec::new();
        let mut children = Vec::new();
        let mut resources = Vec::new();
        for (line, text) in lines {
            let (word, rest) = text.split_once(' ').unwrap_or((text, ""));
            let number = |text: &str| {
                text.parse::<u32>()
                    .map_err(|_| syntax(line, "not a number"))
            };
            let id = |text: &str| {
                text.parse::<EntityId>()
                    .map_err(|error| bad(line, format!("{error:#}")))
            };
            match word {
                "stream" => {
                    let state = u64::from_str_radix(rest, 16);
                    stream = Some(state.map_err(|_| syntax(line, "not 16 hex digits"))?);
                }
                "slots" => slots = Some(number(rest)? as usize),
                "generation" => {
                    let (index, generation) = rest
                        .split_once(' ')
                        .ok_or_else(|| syntax(line, "not a slot and its generation"))?;
                    let generation = NonZeroU32::new(number(generation)?);
                    let generation = generation.ok_or_else(|| syntax(line, "generation 0"))?;
                    generations.push((line, number(index)?, generation));
                }
                "free" => {
                    for index in rest.split_whitespace() {
                        free.push((line, number(index)?));
                    }
                }
                "vacant" => {
                    for index in rest.split_whitespace() {
                        vacant.push((line, number(index)?));
                    }
                }
                "table" => tables.push(ReadTable {
                    line,
                    types: rest.split_whitespace().collect(),
                    rows: Vec::new(),
                    packed: None,
                }),
                "row" => {
                    let mut parts = rest.splitn(3, ' ');
                    let (Some(slot), Some(entity), Some(values)) =
                        (parts.next(), parts.next(), parts.next())
                    else {
                        return Err(syntax(line, "not a slot, an ID and values"));
                    };
                    let table = tables
                        .last_mut()
                        .ok_or_else(|| syntax(line, "a row before a table"))?;
                    let from = text.len() - values.len() + 1;
                    let values = Text::parse(values, from)
                        .map_err(|error| syntax(line, &format!("{error:#}")))?;
                    let Text::List(values) = values else {
                        return Err(syntax(line, "a row's values are a list"));
                    };
                    if values.len() != table.types.len() {
                        return Err(bad(
                            line,
                            format!("{} values for {} types", values.len(), table.types.len()),
                        ));
                    }
                    table.rows.push(ReadRow {
                        line,
                        slot: number(slot)?,
                        id: id(entity)?,
                        values,
                        opaque: Vec::new(),
                    });
                }
                "opaque" => {
                    let (at, state) = rest
                        .split_once(' ')
                        .ok_or_else(|| syntax(line, "not a column and its state"))?;
                    let row = tables.last_mut().and_then(|table| table.rows.last_mut());
                    let row = row.ok_or_else(|| syntax(line, "opaque state before a row"))?;
                    row.opaque.push((number(at)? as usize, state));
                }
                "children" => {
                    let mut ids = rest.split_whitespace();
                    let parent = id(ids.next().ok_or_else(|| syntax(line, "no parent"))?)?;
                    let kids: Result<Vec<EntityId>> = ids.map(id).collect();
                    children.push((line, parent, kids?));
                }
                "resource" => {
                    let (name, state) = rest
                        .split_once(' ')
                        .ok_or_else(|| syntax(line, "not a name and its state"))?;
                    resources.push((line, name, state));
                }
                _ => return Err(syntax(line, &format!("`{word}` isn't a line of a world's"))),
            }
        }
        let (Some(stream), Some(slots)) = (stream, slots) else {
            return Err(Error::new(
                "snapshot.bad",
                "it has no `stream` or no `slots`",
            ));
        };
        let read = Read {
            stream,
            slots,
            generations,
            free,
            vacant,
            tables,
            children,
            resources,
            unit: "line",
            schema: Schema::default(),
        };
        self.build_world(read, opaque)
    }

    /// Replaces this world's entities, resources and ID stream with the world `read` gives, like
    /// [`load_whole`](Self::load_whole).
    ///
    /// Fails, changing nothing, like `load_whole`.
    pub(super) fn build_world(&mut self, read: Read<'_>, opaque: bool) -> Result<Changes> {
        let Read {
            stream,
            slots,
            generations,
            free,
            vacant,
            tables,
            children,
            resources,
            unit,
            schema,
        } = read;
        let bad = |line: usize, what: String| {
            Error::new("snapshot.bad", format!("{unit} {line}: {what}"))
        };
        // Checks that the slots are as many as the lines name, before any slot is made.
        let rows: usize = tables.iter().map(ReadTable::len).sum();
        let named = free.len() + vacant.len() + rows;
        if named != slots {
            return Err(Error::new(
                "snapshot.bad",
                format!("it has {slots} slots, but names {named}: each is free, vacant or a row's"),
            ));
        }
        let mut world = World {
            meta: vec![
                Meta {
                    generation: NonZeroU32::MIN,
                    location: None,
                    links: Links::NONE,
                };
                slots
            ],
            free: Vec::new(),
            entity_ids: vec![None; slots],
            resets: vec![0; slots],
            reset_count: 0,
            by_id: HashMap::default(),
            id_room: 0,
            kept: HashMap::default(),
            stream: IdStream::new(stream),
            serial: next_serial(),
            version: 0,
            change_tick: self.change_tick.clone(),
            lives: self.lives,
            hashes: Mutex::default(),
            ticks_begun: self.ticks_begun,
            tables: Vec::new(),
            by_signature: HashMap::new(),
            components: self.components.clone(),
            scratch: Vec::new(),
            lists: Vec::new(),
            deferred: Deferred::default(),
            resources: self.resources.emptied(),
            assets: self.assets.clone(),
        };
        let slot = |line: usize, index: u32| {
            ((index as usize) < slots)
                .then_some(index)
                .ok_or_else(|| bad(line, format!("slot {index} is past the {slots} slots")))
        };
        for (line, index, generation) in generations {
            world.meta[slot(line, index)? as usize].generation = generation;
        }
        // Each slot is at most one of free, vacant or a row's. The counts match, so each slot is
        // exactly one.
        let mut taken = vec![false; slots];
        for (line, index) in free {
            let index = slot(line, index)?;
            if std::mem::replace(&mut taken[index as usize], true) {
                return Err(bad(line, format!("slot {index} is given twice")));
            }
            world.free.push(index);
        }
        let mut vacant: Vec<u32> = (vacant.into_iter())
            .map(|(line, index)| {
                let index = slot(line, index)?;
                if std::mem::replace(&mut taken[index as usize], true) {
                    return Err(bad(line, format!("slot {index} is given twice")));
                }
                Ok(index)
            })
            .collect::<Result<_>>()?;
        world.by_id.reserve(rows);
        for (line, index, id) in tables.iter().flat_map(ReadTable::entries) {
            let index = slot(line, index)?;
            if std::mem::replace(&mut taken[index as usize], true) {
                return Err(bad(line, format!("slot {index} is given twice")));
            }
            let entity = Entity {
                index,
                generation: world.meta[index as usize].generation,
            };
            world.entity_ids[index as usize] = Some(id);
            if world.find_by_id(id, entity).is_some() {
                return Err(bad(line, format!("entity {id} is given twice")));
            }
        }
        // Makes each table in place, empty ones too, so tables made later (of rows that lost a
        // component) come after.
        let mut changes = Changes::default();
        // Opaque state left out, because its indices would name other assets, or its bytes would
        // be misread.
        let mut unnamed: Vec<(Entity, ComponentId, &str)> = Vec::new();
        let mut mapped = Vec::with_capacity(tables.len());
        for table in &tables {
            let ids: Vec<Option<ComponentId>> = (table.types.iter())
                .map(|&name| world.components.named(name))
                .collect();
            let mut signature: Vec<ComponentId> = ids.iter().flatten().copied().collect();
            signature.sort_unstable();
            if signature.windows(2).any(|pair| pair[0] == pair[1]) {
                return Err(bad(table.line, "a table has a type twice".to_owned()));
            }
            world.table(&signature);
            mapped.push(ids);
        }
        for (table, ids) in tables.iter().zip(&mapped) {
            for row in &table.rows {
                world.build_row(table, ids, row, opaque, &mut changes, &mut unnamed);
            }
            if let Some(packed) = &table.packed {
                let mut built = Built {
                    changes: &mut changes,
                    unnamed: &mut unnamed,
                };
                world.build_packed(table, ids, packed, &schema, opaque, &mut built)?;
            }
        }
        for (line, parent, kids) in children {
            let found = |world: &World, id: EntityId| {
                (world.entity(id)).ok_or_else(|| bad(line, format!("there's no entity {id}")))
            };
            let parent = found(&world, parent)?;
            for kid in kids {
                let child = found(&world, kid)?;
                if world.get::<Parent>(child).map(|up| up.0) != Some(parent) {
                    let says = format!("entity {kid}'s parent isn't the one its line gives");
                    return Err(bad(line, says));
                }
                if world.parent(child)?.is_some() {
                    return Err(bad(line, format!("entity {kid} is given two parents")));
                }
                world.append(parent.index, child.index);
            }
        }
        // Only rows with a `Parent` have a parent, so only their tables are looked through.
        let parented = world.components.get(TypeId::of::<Parent>());
        let parented =
            |table: &&super::table::Table| parented.is_some_and(|id| table.position(id).is_some());
        for table in world.tables.iter().filter(parented) {
            for &entity in table.entities() {
                let parent = world.get::<Parent>(entity).map(|up| up.0);
                if parent.is_some() && world.parent(entity)? != parent {
                    let id = world.id(entity).expect("alive");
                    let says = format!("entity {id} has a parent, but no line gives it as a child");
                    return Err(Error::new("snapshot.bad", says));
                }
            }
        }
        // Each entity's parents must end at one without a parent, or a walk up would never end.
        // Each slot is unseen (0), on the current walk (1), or known to reach the top (2).
        let (mut walked, mut walk) = (vec![0u8; slots], Vec::new());
        let tables = world.tables.iter().filter(parented);
        for &entity in tables.flat_map(|table| table.entities()) {
            let mut at = Some(entity);
            while let Some(up) = at
                && walked[up.slot()] != 2
            {
                if walked[up.slot()] == 1 {
                    let id = world.id(up).expect("alive");
                    let says = format!("entity {id} is among its own ancestors");
                    return Err(Error::new("snapshot.bad", says));
                }
                walked[up.slot()] = 1;
                walk.push(up);
                at = world.parent(up)?;
            }
            for up in walk.drain(..) {
                walked[up.slot()] = 2;
            }
        }
        // Log-vacant slots are freed in order, because no log here gives them back. Retired slots
        // stay retired.
        vacant.sort_unstable();
        for index in vacant {
            world.free_slot(index);
        }
        for (line, name, state) in resources {
            let Some(saved) = world.resources.saved(name) else {
                let why = "left out, since no resource saves under that name";
                changes.note(format!("resource `{name}`: {why}"));
                continue;
            };
            match (saved.load)(state, &world) {
                Ok(resource) => world.resources.restore(saved.type_id, resource),
                Err(error) => {
                    let why = format!("line {line}: {error:#}, so it's left out");
                    changes.note(format!("resource `{name}`: {why}"));
                }
            }
        }
        world.resources.keep(std::mem::take(&mut self.resources));
        // Models' nodes stay as kept, code's changes included, except their draws. A run of other
        // assets leaves the draws out, like other opaque state, and the nodes take their parts'
        // draws again.
        if !opaque {
            world.redraw_nodes();
        }
        for (entity, id, name) in unnamed {
            if world.has(entity, id) {
                changes.redrawn += 1;
            } else {
                changes.note(format!(
                    "`{name}`: the layers added other assets than the snapshot's run did, or in \
                     another order, so it's left out: its entities lack it until code adds it \
                     again, as `gg rebuild --fresh` does"
                ));
            }
        }
        *self = world;
        Ok(changes)
    }

    /// Places `row`, a row of `table` read from text, whose component types are `ids`.
    ///
    /// A component whose value can't be given, or whose type is gone, is left out and noted in
    /// `changes`. Opaque state left out goes in `unnamed`.
    pub(super) fn build_row<'t>(
        &mut self,
        table: &ReadTable<'t>,
        ids: &[Option<ComponentId>],
        row: &ReadRow<'t>,
        opaque: bool,
        changes: &mut Changes,
        unnamed: &mut Vec<(Entity, ComponentId, &'t str)>,
    ) {
        let entity = Entity {
            index: row.slot,
            generation: self.meta[row.slot as usize].generation,
        };
        let mut built = Vec::with_capacity(ids.len());
        for (at, (&name, id)) in table.types.iter().zip(ids).enumerate() {
            let Some(id) = *id else {
                changes.note(format!("`{name}`: left out, since no type has its name"));
                continue;
            };
            let mut column = self.components.new_column(id);
            let ty = self.components.ty(id);
            let made = if ty.is_opaque(self.components.types()) {
                let state = row.opaque.iter().find(|&&(column, _)| column == at);
                match state {
                    Some((_, state)) if opaque => column
                        .push_opaque(state)
                        .map_err(|error| format!("{error:#}")),
                    Some(_) => {
                        unnamed.push((entity, id, name));
                        continue;
                    }
                    None => Err("it's opaque, and keeps nothing".to_owned()),
                }
            } else {
                let value = &row.values[at];
                migrate(self, &ty, &NO_HINTS, value, name, changes).and_then(|value| {
                    column
                        .push_value(&value)
                        .map_err(|error| format!("{error:#}"))
                })
            };
            match made {
                Ok(()) => built.push((id, column)),
                Err(why) => changes.note(format!("`{name}`: {why}, so it's left out")),
            }
        }
        built.sort_unstable_by_key(|&(id, _)| id);
        self.place(entity, row.id, built);
    }

    /// The `T` that `text` gives.
    ///
    /// `text` is a recording-style value written for `T` as it was. It is matched to `T` as it is,
    /// like [`load_whole`](Self::load_whole). This is for a resource that keeps components, like
    /// physics keeps what its last step left in them.
    ///
    /// Fails with `snapshot.syntax` for text that isn't a value, and `snapshot.changed` if it no
    /// longer makes a `T` or `T` isn't registered.
    pub(crate) fn component_from_text<T: Component>(&self, text: &str) -> Result<T> {
        let changed = |why: String| Error::new("snapshot.changed", why);
        let parsed = Text::parse(text, 1)
            .map_err(|error| Error::new("snapshot.syntax", format!("{error:#}")))?;
        let id = self.components.get(TypeId::of::<T>());
        let id = id.ok_or_else(|| changed(format!("`{}` isn't registered", type_name::<T>())))?;
        let name = self.components.name(id);
        let ty = self.components.ty(id);
        let value = migrate(self, &ty, &NO_HINTS, &parsed, name, &mut Changes::default());
        let value = value.map_err(changed)?;
        let made = T::base().map_or_else(|| T::from_value(&value), |base| base.with_value(&value));
        made.map_err(|error| changed(format!("{error:#}")))
    }
}

/// The value of type `ty` (under its field's `hints`) that `text` gives as the type is now.
///
/// `text` was written for the type as it was. It is matched like [`World::load_whole`] does, in
/// `world`, whose entities are all there. Each change is noted in `changes` at `path`. A note
/// names the value's kind, never the value, and list or array elements share `[..]`. So one change
/// to a type is noted once, however many values it changed.
///
/// Fails, saying why, where `text` gives no value, such as for a variant the type no longer has.
pub(super) fn migrate(
    world: &World,
    ty: &Type,
    hints: &Hints,
    text: &Text,
    path: &str,
    changes: &mut Changes,
) -> Result<Value, String> {
    let types = world.components.types();
    let unheld = || "it's no longer a number its type holds".to_owned();
    // A number taken as another kind hashes differently, so it's noted. Then a restore that is
    // otherwise equal isn't mistaken for a lossy one.
    let mut converted = |to: &str| {
        changes.note(format!("`{path}`: its `{}` taken as {to}", text.kind()));
    };
    let value = match (ty, text) {
        (Type::Opaque, _) => Value::Opaque,
        (&Type::Named(index), _) if matches!(types.info(index).shape, Shape::Opaque) => {
            Value::Opaque
        }
        (Type::Bool, &Text::Bool(b)) => Value::Bool(b),
        (
            &Type::Int { bits, signed },
            Text::Int(_) | Text::UInt(_) | Text::F32(_) | Text::F64(_),
        ) => {
            let n = match *text {
                Text::Int(n) => Some(i128::from(n)),
                Text::UInt(n) => Some(i128::from(n)),
                Text::F32(x) => whole(f64::from(x)),
                Text::F64(x) => whole(x),
                _ => None,
            };
            let (least, most) = match signed {
                true => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1),
                false => (0, (1i128 << bits) - 1),
            };
            let n = n
                .filter(|n| (least..=most).contains(n))
                .ok_or_else(unheld)?;
            if let Text::F32(_) | Text::F64(_) = text {
                converted("an integer");
            }
            if signed {
                Value::Int(n as i64)
            } else {
                Value::UInt(n as u64)
            }
        }
        (Type::F32, &Text::F32(x)) => Value::F32(x),
        (Type::F64, &Text::F64(x)) => Value::F64(x),
        // Compared in `i128`, because it holds every 64-bit integer and a float's cast back. So a
        // saturating cast isn't taken for exact.
        (Type::F32, Text::F64(_) | Text::Int(_) | Text::UInt(_)) => {
            let x = match *text {
                Text::F64(x) if x.is_nan() || f64::from(x as f32) == x => Some(x as f32),
                Text::Int(n) if n as f32 as i128 == i128::from(n) => Some(n as f32),
                Text::UInt(n) if n as f32 as i128 == i128::from(n) => Some(n as f32),
                _ => None,
            };
            let x = x.ok_or_else(unheld)?;
            converted("an `F32`");
            Value::F32(x)
        }
        (Type::F64, Text::F32(_) | Text::Int(_) | Text::UInt(_)) => {
            let x = match *text {
                Text::F32(x) => Some(f64::from(x)),
                Text::Int(n) if n as f64 as i128 == i128::from(n) => Some(n as f64),
                Text::UInt(n) if n as f64 as i128 == i128::from(n) => Some(n as f64),
                _ => None,
            };
            let x = x.ok_or_else(unheld)?;
            converted("an `F64`");
            Value::F64(x)
        }
        (Type::String, Text::String(text)) => Value::String(text.clone()),
        (Type::Vec2, &Text::Vec2(x, y)) => Value::Vec2([x, y].into()),
        (Type::Vec3, &Text::Vec3(x, y, z)) => Value::Vec3([x, y, z].into()),
        (Type::Vec4, &Text::Vec4(x, y, z, w)) => Value::Vec4([x, y, z, w].into()),
        (Type::DVec3, &Text::DVec3(x, y, z)) => Value::DVec3([x, y, z].into()),
        // Like a translation was before it was `f64`, widened exactly.
        (Type::DVec3, &Text::Vec3(x, y, z)) => {
            converted("a `DVec3`");
            Value::DVec3([x, y, z].map(f64::from).into())
        }
        (Type::Quat, &Text::Quat(x, y, z, w)) => {
            let rotation = Quat::from_xyzw(x, y, z, w);
            let length = rotation.length();
            if rotation.is_normalized() {
                Value::Quat(rotation)
            } else if length.is_finite() && length > 0.0 {
                // Rounding takes a rotation off unit length as it's multiplied tick after tick.
                // A rotation can't be set to such a value.
                changes.note(format!(
                    "`{path}`: it wasn't a unit quaternion, so it's normalized"
                ));
                Value::Quat(rotation / length)
            } else {
                return Err("it isn't a rotation, which a unit quaternion is".to_owned());
            }
        }
        (Type::Entity, Text::Entity(id)) => {
            Value::Entity(world.entity(id.0).unwrap_or(Entity::DEAD))
        }
        (Type::Entity, Text::Dead) => Value::Entity(Entity::DEAD),
        (Type::Texture, Text::Texture(at)) => match world.assets().texture(at) {
            Some(texture) => Value::Texture(texture),
            None => return Err(world.assets().not_found("texture", at)),
        },
        (Type::Model, Text::Model(at)) => match world.assets().model(at) {
            Some(model) => Value::Model(model),
            None => return Err(world.assets().not_found("model", at)),
        },
        (Type::Font, Text::Font(at)) => match world.assets().font(at) {
            Some(font) => Value::Font(font),
            None => return Err(world.assets().not_found("font", at)),
        },
        (Type::Prefab, Text::Prefab(at)) => match world.assets().prefab(at) {
            Some(prefab) => Value::Prefab(prefab),
            None => return Err(world.assets().not_found("prefab", at)),
        },
        (Type::Option(_), Text::None) => Value::Option(None),
        (Type::Option(inner), Text::Some(text)) => {
            match migrate(world, inner, hints, text, path, changes) {
                Ok(value) => Value::Option(Some(Box::new(value))),
                Err(why) => {
                    changes.note(format!("`{path}`: {why}, so it's none"));
                    Value::Option(None)
                }
            }
        }
        (Type::List(inner), Text::List(items)) => {
            let at = format!("{path}[..]");
            let mut values = Vec::with_capacity(items.len());
            for item in items {
                match migrate(world, inner, hints, item, &at, changes) {
                    Ok(value) => values.push(value),
                    Err(why) => changes.note(format!("`{at}`: {why}, so it's dropped")),
                }
            }
            Value::List(values)
        }
        (&Type::Array(ref inner, len), Text::List(items)) => {
            if items.len() != len as usize {
                changes.note(format!(
                    "`{path}`: it had {} elements where its type holds {len}, matched by their \
                     places",
                    items.len()
                ));
            }
            let at = format!("{path}[..]");
            let mut values = Vec::with_capacity(len as usize);
            for i in 0..len as usize {
                let value = items
                    .get(i)
                    .map(|item| migrate(world, inner, hints, item, &at, changes));
                // Defaults are under the field's bounds, like a new component's elements.
                let value = match value {
                    Some(Ok(value)) => value,
                    Some(Err(why)) => {
                        changes.note(format!("`{at}`: {why}, so it takes its default"));
                        default(types.default_value(inner, hints))?
                    }
                    None => default(types.default_value(inner, hints))?,
                };
                values.push(value);
            }
            Value::List(values)
        }
        (&Type::Named(index), Text::Struct(given)) => match &types.info(index).shape {
            Shape::Struct { fields, .. } => {
                Value::Struct(fields_of(world, fields, given, path, changes)?)
            }
            _ => return Err("it's no longer a struct".to_owned()),
        },
        (&Type::Named(index), Text::Variant(name, given)) => match &types.info(index).shape {
            Shape::Enum(variants) => {
                let Some(variant) = variants.iter().find(|variant| variant.name == *name) else {
                    return Err(format!("its type no longer has a variant `{name}`"));
                };
                let path = format!("{path}.{name}");
                let fields = fields_of(world, &variant.fields, given, &path, changes)?;
                Value::Variant(variant.name.clone(), fields)
            }
            _ => return Err("it's no longer an enum".to_owned()),
        },
        _ => {
            return Err(format!(
                "its `{}` is no longer of its type's kind",
                text.kind()
            ));
        }
    };
    Ok(value)
}

/// The values of `fields` that `given` gives, matched by name like [`migrate`] does.
///
/// Each field `given` lacks, or whose value gives none, takes its default.
///
/// Fails, saying why, if such a field has no default.
fn fields_of(
    world: &World,
    fields: &[Field],
    given: &[(String, Text)],
    path: &str,
    changes: &mut Changes,
) -> Result<Vec<(Ident, Value)>, String> {
    let types = world.components.types();
    let mut values = Vec::with_capacity(fields.len());
    for field in fields {
        let at = format!("{path}.{}", field.name);
        let found = given.iter().find(|(name, _)| *name == field.name);
        let value = match found {
            _ if field.ty.is_opaque(types) => Value::Opaque,
            Some((_, text)) => match migrate(world, &field.ty, &field.meta, text, &at, changes) {
                Ok(value) => value,
                Err(why) => {
                    changes.note(format!("`{at}`: {why}, so it takes its default"));
                    default(types.field_default(field))?
                }
            },
            None => {
                changes.note(format!("`{at}`: added, at its default"));
                default(types.field_default(field))?
            }
        };
        values.push((field.name.clone(), value));
    }
    let given_names = given.iter().map(|(name, _)| name.as_str());
    let names = fields.iter().map(|field| &*field.name);
    for name in given_names.clone() {
        if !names.clone().any(|field| field == name) {
            changes.note(format!(
                "`{path}.{name}`: dropped, since its type no longer has a field of that name"
            ));
        }
    }
    // Notes the fields both have in another order, because the hash digests them otherwise.
    if !given_names.clone().eq(names.clone()) {
        let theirs = given_names.filter(|&name| names.clone().any(|field| field == name));
        let ours = (names.clone()).filter(|&field| given.iter().any(|(name, _)| name == field));
        if !theirs.eq(ours) {
            changes.note(format!(
                "`{path}`: its fields are in another order, matched by name"
            ));
        }
    }
    Ok(values)
}

fn default(made: Result<Value>) -> Result<Value, String> {
    made.map_err(|error| format!("{error:#}"))
}

/// `x` as an integer, if it's exactly one. A cast that rounds or saturates gives another integer.
fn whole(x: f64) -> Option<i128> {
    let n = x as i128;
    (n as f64 == x).then_some(n)
}

/// Refuses a type's `name` unless it's a word, because a snapshot's lines split at whitespace.
pub(super) fn one_word(name: &str) -> Result<()> {
    if !name.is_empty() && !name.contains(char::is_whitespace) {
        return Ok(());
    }
    Err(Error::new(
        "snapshot.bad_name",
        format!("`{name}` isn't a name a snapshot writes, which is a word, without whitespace"),
    ))
}

/// Refuses `text` if it breaks the line. `what` keeps `text` on a snapshot's line.
pub(super) fn one_line(text: &str, what: &str) -> Result<()> {
    if !text.contains(['\n', '\r']) {
        return Ok(());
    }
    Err(Error::new(
        "snapshot.line_break",
        format!("{what} writes a line break, which would end its line of the snapshot"),
    ))
}

/// How many levels `value` nests, counted as [`MAX_DEPTH`] counts.
fn depth(value: &Value) -> u32 {
    let inner = match value {
        Value::Option(Some(value)) => depth(value),
        Value::List(items) => items.iter().map(depth).max().unwrap_or(0),
        Value::Struct(fields) | Value::Variant(_, fields) => {
            let depths = fields.iter().map(|(_, value)| depth(value));
            depths.max().unwrap_or(0)
        }
        _ => 0,
    };
    1 + inner
}

// The tests save worlds, and only development builds do.
#[cfg(all(test, feature = "dev"))]
mod tests {
    use gg_core::math::{DVec3, Vec2, Vec3};

    use super::*;
    use crate::ecs::hierarchy::tests::check_links;
    use crate::ecs::id::tests::{check_ids, vacated};
    use crate::ecs::ops::tests::{Sealed, fixture};
    use crate::ecs::{Log, Operation, Saved, Writable};
    use crate::reflect::tests::{Everything, same_snapshots, snapshot};
    use crate::{Component, Reflect, Sprite, Transform};

    fn lines(text: &str) -> impl Iterator<Item = (usize, &str)> {
        (1..).zip(text.lines())
    }

    /// The fixture's types in its registration order, `from`'s assets, and saved [`Count`].
    fn fixture_types(seed: u64, from: &World) -> World {
        let mut world = World::seeded(seed);
        let registered = [
            world.register::<Transform>(),
            world.register::<Sprite>(),
            world.register::<Everything>(),
            world.register::<Sealed>(),
        ];
        registered
            .into_iter()
            .for_each(|done| done.expect("registered"));
        world.assets = from.assets.clone();
        world.register_saved::<Count>().expect("saved");
        world
    }

    /// Panics unless `saved` loads from its bytes ([`World::save_packed`]) as from its text, into
    /// worlds `into` makes: the same changes, slots, tables, rows, values and hash.
    fn packed_alike(saved: &World, into: impl Fn() -> World, opaque: bool) {
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let mut bytes = Vec::new();
        saved.save_packed(&mut bytes, None).expect("saved");
        let mut from_text = into();
        let text_changes = from_text.load_whole(lines(&text), opaque).expect("loaded");
        let mut from_bytes = into();
        let changes = from_bytes.load_packed(&bytes, opaque).expect("loaded");
        let notes = |changes: &Changes| -> Vec<(String, u64)> {
            let notes = changes.iter();
            notes
                .map(|(change, count)| (change.to_owned(), count))
                .collect()
        };
        assert_eq!(notes(&changes), notes(&text_changes));
        assert_eq!(changes.redrawn(), text_changes.redrawn());
        let [from_text_text, from_bytes_text] = [&from_text, &from_bytes].map(|world| {
            let mut text = String::new();
            world.save_whole(&mut text).expect("saved");
            text
        });
        assert_eq!(from_bytes_text, from_text_text);
        assert_eq!(from_bytes.meta, from_text.meta, "the slots");
        assert_eq!(from_bytes.free, from_text.free, "the free slots");
        assert_eq!(from_bytes.hash(), from_text.hash());
        assert_eq!(from_bytes.hash_afresh(None), from_text.hash());
        check_ids(&from_bytes);
        check_links(&from_bytes);
    }

    #[derive(Clone, Debug, PartialEq)]
    struct Count(u32);

    impl Saved for Count {
        const NAME: &'static str = "Count";

        fn save(&self, _: &World) -> Result<String> {
            Ok(self.0.to_string())
        }

        fn load(text: &str, _: &World) -> Result<Self> {
            let count = text
                .parse()
                .map_err(|_| Error::new("test.count", "not a count"));
            count.map(Self)
        }
    }

    /// A loaded world equals the saved one.
    ///
    /// The slots, generations, free order, handles, IDs, tables, rows, values, hierarchy, ID
    /// stream, saved resources and hash match. Later spawns give the same handles and IDs.
    #[test]
    fn a_world_loaded_from_its_file_is_the_world_saved() {
        let mut x = fixture();
        // Opaque as a whole, and keeps nothing.
        x.world.despawn(x.g).expect("alive");
        // Slots freed, and one taken again, at its next generation.
        let [one, two] = [0, 1].map(|_| x.world.spawn(Transform::IDENTITY));
        x.world.despawn(one).expect("alive");
        x.world.despawn(two).expect("alive");
        x.world.spawn(Transform::IDENTITY);
        x.world.register_saved::<Count>().expect("saved");
        x.world.insert_resource(Count(3));
        let mut text = String::new();
        x.world.save_whole(&mut text).expect("saved");
        packed_alike(
            &x.world,
            || {
                let mut world = fixture_types(99, &x.world);
                world.insert_resource(Count(0));
                world.insert_resource("loaded");
                world
            },
            true,
        );
        let mut loaded = fixture_types(99, &x.world);
        // Resources as layers make them. The file's resource replaces the world's of its type, and
        // others stay.
        loaded.insert_resource(Count(0));
        loaded.insert_resource("loaded");
        let changes = loaded.load_whole(lines(&text), true).expect("loaded");
        assert!(changes.is_empty(), "{changes:?}");
        assert_eq!(loaded.resource::<&str>(), Some(&"loaded"));
        for world in [&x.world, &loaded] {
            check_ids(world);
            check_links(world);
        }
        assert_eq!(loaded.hash(), x.world.hash());
        assert_eq!(loaded.meta, x.world.meta, "the slots");
        assert_eq!(loaded.free, x.world.free, "the free slots");
        assert_eq!(loaded.entity_ids, x.world.entity_ids, "the IDs");
        assert_eq!(loaded.stream, x.world.stream, "the stream");
        let tables = |world: &World| -> Vec<(Box<[ComponentId]>, Vec<Entity>)> {
            let tables = world.tables.iter();
            tables
                .map(|table| (table.components().into(), table.entities().to_vec()))
                .collect()
        };
        assert_eq!(
            tables(&loaded),
            tables(&x.world),
            "the tables and their rows"
        );
        assert!(same_snapshots(&snapshot(&loaded), &snapshot(&x.world)));
        assert_eq!(loaded.resource::<Count>(), Some(&Count(3)));
        assert_ne!(loaded.serial, x.world.serial, "another world");
        for world in [&mut x.world, &mut loaded] {
            world.spawn((Transform::IDENTITY, Sprite::default()));
        }
        assert_eq!(loaded.hash(), x.world.hash(), "a spawn after");
        assert_eq!(loaded.entity_ids, x.world.entity_ids, "a spawn after");
    }

    /// Slots a log keeps vacant for undo are freed, because no log in the loaded world gives them
    /// back.
    #[test]
    fn the_slots_a_log_kept_are_freed() {
        let mut x = fixture();
        x.world.despawn(x.g).expect("alive");
        let mut log = Log::default();
        let delete = Operation::Delete { entity: x.id(x.b) };
        log.apply(&mut x.world, delete).expect("deleted");
        let kept = vacated(&x.world);
        assert!(kept > 0, "the delete keeps slots");
        let mut text = String::new();
        x.world.save_whole(&mut text).expect("saved");
        packed_alike(&x.world, || fixture_types(1, &x.world), true);
        let mut loaded = fixture_types(1, &x.world);
        loaded.load_whole(lines(&text), true).expect("loaded");
        assert_eq!(vacated(&loaded), 0);
        assert_eq!(loaded.free.len(), x.world.free.len() + kept);
        assert_eq!(loaded.hash(), x.world.hash());
        check_ids(&loaded);
    }

    /// A component as saved; [`After`] replaces it.
    #[derive(Clone, crate::Component)]
    #[reflect(name = "Shape")]
    struct Before {
        a: f32,
        b: u32,
        c: String,
        mode: OldMode,
        at: [Vec2; 2],
        path: Vec<Vec2>,
        turn: Quat,
        big: u64,
        far: Vec3,
    }

    #[derive(Clone, crate::Reflect)]
    #[reflect(name = "Mode")]
    enum OldMode {
        Idle,
        Gone(u8),
    }

    /// [`Before`] as its type changed.
    ///
    /// - its fields reordered, one dropped and one added;
    /// - a number widened;
    /// - a variant gone;
    /// - an array longer, under bounds;
    /// - a list's elements of another kind;
    /// - a number taken by a type that can't hold it exactly;
    /// - a vector widened, like a translation was;
    /// - its rotation as it was, but written off unit length.
    #[derive(Clone, Debug, PartialEq, crate::Component)]
    #[reflect(name = "Shape")]
    struct After {
        b: u64,
        a: f64,
        #[reflect(default = Vec2::new(1.0, 2.0))]
        d: Vec2,
        mode: NewMode,
        #[reflect(min = 1.5)]
        at: [Vec2; 3],
        path: Vec<Vec3>,
        turn: Quat,
        big: f64,
        far: DVec3,
    }

    #[derive(Clone, Debug, PartialEq, crate::Reflect)]
    #[reflect(name = "Mode")]
    enum NewMode {
        Idle,
        Kept,
    }

    /// A component whose type changed is matched by field and variant names. Each change is said
    /// once with its count, at any values. A component whose type is gone is left out, and its
    /// entity goes on.
    #[test]
    fn a_component_whose_type_changed_is_matched_by_its_fields_names() {
        let mut saved = World::seeded(3);
        let before = |mode, path| Before {
            a: 1.5,
            b: 7,
            c: "dropped".to_owned(),
            mode,
            at: [Vec2::splat(2.0), Vec2::splat(3.0)],
            path,
            turn: Quat::from_xyzw(0.0, 0.0, 0.0, 2.0),
            big: u64::MAX,
            far: Vec3::new(1.0e6, 0.1, -2.5),
        };
        let kept = saved.spawn((
            Transform::IDENTITY,
            before(OldMode::Idle, vec![Vec2::X, Vec2::Y]),
        ));
        let gone = saved.spawn((
            Transform::IDENTITY,
            before(OldMode::Gone(3), vec![Vec2::ONE]),
        ));
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let changed = || {
            let mut world = World::seeded(4);
            world.register::<After>().expect("registered");
            world.register::<Transform>().expect("registered");
            world
        };
        packed_alike(&saved, changed, true);
        let unchanged = || {
            let mut world = World::seeded(4);
            world.register::<Before>().expect("registered");
            world.register::<Transform>().expect("registered");
            world
        };
        packed_alike(&saved, unchanged, true);
        let without = || {
            let mut world = World::seeded(5);
            world.register::<Transform>().expect("registered");
            world
        };
        packed_alike(&saved, without, true);
        let mut loaded = World::seeded(4);
        loaded.register::<After>().expect("registered");
        loaded.register::<Transform>().expect("registered");
        let changes = loaded.load_whole(lines(&text), true).expect("loaded");
        let after = |mode| After {
            b: 7,
            a: 1.5,
            d: Vec2::new(1.0, 2.0),
            mode,
            at: [Vec2::splat(2.0), Vec2::splat(3.0), Vec2::splat(1.5)],
            path: Vec::new(),
            turn: Quat::IDENTITY,
            big: 0.0,
            far: DVec3::new(1.0e6, f64::from(0.1f32), -2.5),
        };
        assert_eq!(loaded.get::<After>(kept), Some(&after(NewMode::Idle)));
        assert_eq!(loaded.get::<After>(gone), Some(&after(NewMode::Idle)));
        let changes: Vec<(String, u64)> = (changes.iter())
            .map(|(change, count)| (change.to_owned(), count))
            .collect();
        let want = [
            ("`Shape.a`: its `F32` taken as an `F64`", 2),
            (
                "`Shape.at`: it had 2 elements where its type holds 3, matched by their places",
                2,
            ),
            (
                "`Shape.big`: it's no longer a number its type holds, so it takes its default",
                2,
            ),
            (
                "`Shape.c`: dropped, since its type no longer has a field of that name",
                2,
            ),
            ("`Shape.d`: added, at its default", 2),
            ("`Shape.far`: its `Vec3` taken as a `DVec3`", 2),
            (
                "`Shape.mode`: its type no longer has a variant `Gone`, so it takes its default",
                1,
            ),
            (
                "`Shape.path[..]`: its `Vec2` is no longer of its type's kind, so it's dropped",
                3,
            ),
            (
                "`Shape.turn`: it wasn't a unit quaternion, so it's normalized",
                2,
            ),
            (
                "`Shape`: its fields are in another order, matched by name",
                2,
            ),
        ];
        let want: Vec<(String, u64)> = (want.iter())
            .map(|&(change, count)| (change.to_owned(), count))
            .collect();
        assert_eq!(changes, want);
        // A world without the type.
        let mut without = World::seeded(5);
        without.register::<Transform>().expect("registered");
        let changes = without.load_whole(lines(&text), true).expect("loaded");
        let left_out: Vec<_> = changes.iter().collect();
        assert_eq!(
            left_out,
            [("`Shape`: left out, since no type has its name", 2)]
        );
        assert_eq!(without.get::<Transform>(kept), Some(&Transform::IDENTITY));
        check_ids(&without);
    }

    /// Opaque as a whole, keeping its state in snapshots.
    #[derive(Clone, Debug, PartialEq, Reflect)]
    #[reflect(opaque)]
    struct Kept(u32);

    impl Component for Kept {
        fn save_opaque(&self) -> Option<String> {
            Some(self.0.to_string())
        }

        fn load_opaque(text: &str) -> Result<Self> {
            let kept = text
                .parse()
                .map_err(|_| Error::new("test.kept", "not a number"));
            kept.map(Self)
        }
    }

    impl Writable for Kept {}

    /// An opaque component comes back from what it keeps only into a world with the assets it was
    /// saved with. Otherwise it's left out, like one that keeps nothing.
    #[test]
    fn what_is_opaque_comes_back_only_where_the_assets_are_the_same() {
        let mut saved = World::seeded(6);
        let entity = saved.spawn((Transform::IDENTITY, Kept(42), Sealed(7)));
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let registered = || {
            let mut world = World::seeded(7);
            world.register::<Transform>().expect("registered");
            world.register::<Kept>().expect("registered");
            world.register::<Sealed>().expect("registered");
            world
        };
        packed_alike(&saved, registered, true);
        packed_alike(&saved, registered, false);
        let mut same = registered();
        let changes = same.load_whole(lines(&text), true).expect("loaded");
        assert_eq!(same.get::<Kept>(entity), Some(&Kept(42)));
        assert_eq!(same.get::<Sealed>(entity), None);
        let left_out: Vec<_> = changes.iter().collect();
        assert_eq!(
            left_out,
            [(
                "`Sealed`: it's opaque, and keeps nothing, so it's left out",
                1
            )]
        );
        let mut other = registered();
        let changes = other.load_whole(lines(&text), false).expect("loaded");
        assert_eq!(other.get::<Kept>(entity), None);
        assert_eq!(other.get::<Transform>(entity), Some(&Transform::IDENTITY));
        assert!(
            changes
                .iter()
                .any(|(change, _)| change.starts_with("`Kept`: the layers added other assets"))
        );
    }

    /// Worlds of random edits load from their bytes as from their text, in chunks of rows.
    #[test]
    fn bytes_load_as_text_does() {
        let mut x = fixture();
        for n in 0..5_000 {
            let at = Transform::from_translation(DVec3::splat(f64::from(n)));
            x.world.spawn((at, Sprite::default()));
        }
        let mut log = Log::default();
        let mut rng = crate::ecs::tests::Rng(5);
        for step in 0..300 {
            let operation = crate::ecs::log::tests::random(&x.world, &mut rng, step);
            let _ = log.apply(&mut x.world, operation);
            if step % 60 == 0 {
                packed_alike(&x.world, || fixture_types(2, &x.world), true);
                packed_alike(&x.world, || fixture_types(2, &x.world), false);
            }
        }
    }

    /// Bytes that don't make a world are refused, changing nothing.
    #[test]
    fn bytes_that_dont_make_a_world_are_refused() {
        let mut x = fixture();
        // Opaque as a whole, and keeps nothing, so a load leaves it out.
        x.world.despawn(x.g).expect("alive");
        let mut bytes = Vec::new();
        x.world.save_packed(&mut bytes, None).expect("saved");
        let mut other_version = bytes.clone();
        other_version[0] = 0;
        let mut longer = bytes.clone();
        longer.push(0);
        for (bytes, code) in [
            (&bytes[..bytes.len() - 1], "snapshot.syntax"),
            (&bytes[..bytes.len() / 2], "snapshot.syntax"),
            (&other_version[..], "snapshot.syntax"),
            (&longer[..], "snapshot.syntax"),
            (&[][..], "snapshot.syntax"),
        ] {
            let mut world = fixture_types(3, &x.world);
            let serial = world.serial;
            let error = world.load_packed(bytes, true).expect_err("refused");
            assert_eq!(error.code(), code, "{error}");
            assert_eq!(world.serial, serial, "unchanged");
        }
        let mut world = fixture_types(3, &x.world);
        world.load_packed(&bytes, true).expect("loaded");
        assert_eq!(world.hash(), x.world.hash());
    }

    /// Lines that don't make a world are refused, changing nothing.
    #[test]
    fn lines_that_dont_make_a_world_are_refused() {
        let mut saved = World::seeded(8);
        let parent = saved.spawn(Transform::IDENTITY);
        let child = saved.spawn(Transform::IDENTITY);
        saved.set_parent(child, Some(parent)).expect("no cycle");
        let mut text = String::new();
        saved.save_whole(&mut text).expect("saved");
        let row = text
            .lines()
            .find(|line| line.starts_with("row 1 "))
            .expect("a row");
        let children = text
            .lines()
            .find(|line| line.starts_with("children"))
            .expect("children");
        let id = |entity| saved.id(entity).expect("alive").to_string();
        let entity = |entity| format!("Entity(\"{}\")", id(entity));
        // The child made its own parent, with its line and its row agreeing.
        let looped = (text.replace(&entity(parent), &entity(child)))
            .replace(children, &format!("children {} {}", id(child), id(child)));
        for (text, code) in [
            (text.replace("slots 2", "slots 1"), "snapshot.bad"),
            // More slots than it names, as many as an index takes, are refused before they're
            // made.
            (text.replace("slots 2", "slots 4294967295"), "snapshot.bad"),
            (text.replace("slots 2", "slots 3"), "snapshot.bad"),
            (text.replacen("free", "free 0", 1), "snapshot.bad"),
            (
                text.replace("slots 2", "slots 3")
                    .replace("vacant", "vacant 1"),
                "snapshot.bad",
            ),
            (text.replace(&id(child), &id(parent)), "snapshot.bad"),
            (text.replace(&format!("{children}\n"), ""), "snapshot.bad"),
            (format!("{text}{row}\n"), "snapshot.bad"),
            (looped.clone(), "snapshot.bad"),
            (text.replace("stream", "streem"), "snapshot.syntax"),
        ] {
            let mut world = World::seeded(9);
            world.register::<Transform>().expect("registered");
            let serial = world.serial;
            let error = world.load_whole(lines(&text), true).expect_err(&text);
            assert_eq!(error.code(), code, "{error}");
            assert_eq!(world.serial, serial, "unchanged");
        }
        let mut world = World::seeded(9);
        world.register::<Transform>().expect("registered");
        let error = world.load_whole(lines(&looped), true).expect_err("a loop");
        assert!(error.to_string().contains("its own ancestors"), "{error}");
    }

    #[derive(Clone, crate::Component)]
    #[reflect(name = "Two Words")]
    struct Spaced;

    /// Opaque, keeping text that breaks its line.
    #[derive(Clone, Reflect)]
    #[reflect(opaque)]
    struct Broken;

    impl Component for Broken {
        fn save_opaque(&self) -> Option<String> {
            Some("two\nlines".to_owned())
        }
    }

    impl Writable for Broken {}

    #[derive(Clone, crate::Component)]
    struct Nest {
        kids: Vec<Nest>,
    }

    /// A world no load could read isn't saved. The cases are a type whose name isn't a word,
    /// opaque state that breaks its line, and a value nested deeper than a load reads.
    #[test]
    fn a_world_no_load_could_read_is_refused() {
        let mut nest = Nest { kids: Vec::new() };
        for _ in 0..40 {
            nest = Nest { kids: vec![nest] };
        }
        let spawn: [&dyn Fn(&mut World); 3] = [
            &|world| {
                let _ = world.spawn(Spaced);
            },
            &|world| {
                let _ = world.spawn(Broken);
            },
            &|world| {
                let _ = world.spawn(nest.clone());
            },
        ];
        let codes = spawn.map(|spawn| {
            let mut world = World::seeded(10);
            spawn(&mut world);
            let saved = world.save_whole(&mut String::new());
            saved.err().map(|error| error.code().to_owned())
        });
        let want = [
            "snapshot.bad_name",
            "snapshot.line_break",
            "snapshot.too_deep",
        ];
        assert_eq!(codes, want.map(|code| Some(code.to_owned())));
    }
}
