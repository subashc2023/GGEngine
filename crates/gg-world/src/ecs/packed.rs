//! The world saved whole as bytes, column by column, and loaded back: a snapshot file's world.
//!
//! It holds what [`World::save_seen`]'s text holds, and loads like [`World::load_whole_within`]:
//! the same world, the same changes to match types that changed, the same errors. Text stays for
//! what people and diffs read: scenes, a server's states, and a desync's parted world.
//!
//! In order, with counts and lengths as LEB128 varints, IDs and floats little-endian:
//!
//! - [`VERSION`], one byte;
//! - the ID stream's state (8 bytes) and the slot count;
//! - each slot's generation other than the least: slot, then generation;
//! - the free slots in the order they're taken, then every other entity-less slot;
//! - the schema: each named type the columns reach, in first-reached order, with its name and
//!   shape. A struct is `0`, then its fields' names and types. An enum is `1`, then each
//!   variant's name and fields. An opaque type is `2`;
//! - each table in creation order, empty ones too: its components' names and types; its rows'
//!   count, slots and IDs; each column's rows in chunks of [`CHUNK`], the chunks' byte lengths
//!   first; then opaque state as (row, column, text);
//! - each parent with children: its ID, then its children's count and IDs, in order;
//! - each saved resource's name and text.
//!
//! A type is a tag byte, as [`Saved`]'s variants are numbered, with what the tag needs after it:
//! an integer's bits and sign, an option's, list's or array's element type and an array's length,
//! a named type's place in the schema.
//!
//! A value is written by its type, without tags:
//!
//! - A bool is a byte. An integer is its bits' bytes, little-endian. A float is its bits.
//! - A vector or quaternion is its components; a string, its length and UTF-8.
//! - An entity is its ID, or 0 if it isn't alive or a view hides it.
//! - A texture is its name's length plus one and its name, or 0 if it has none. A model, font or
//!   prefab is its name.
//! - An option is 0, or 1 and its value. A list or array is its length and elements.
//! - A struct is its fields in order; an enum, its variant's index and fields. Opaque fields and
//!   types write nothing: their state, if they keep one, is the table's opaque state.
//!
//! A load reads a column whose type is as saved straight into pre-reserved chunk columns on the
//! job system's threads, and migrates a column whose type changed directly from its schema's bytes
//! in place. Opaque columns load after reflected columns succeed. If any of a table's rows would
//! lose a component, the table loads a row at a time into its columns, so a load from bytes makes
//! the world a load from text makes.

use std::collections::HashMap;
use std::num::NonZeroU32;

use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4};
use gg_core::{Error, Result};

use super::budget::{Budget, Tally};
use super::file::{
    Built, Changes, MigrateError, Note, Read, ReadTable, RowTarget, SKIP_WORK, Then, Why,
    charge_opaque, set_default_at, set_field_default_at, set_migrated_f32_f64,
    set_migrated_f32_int, set_migrated_f32_uint, set_migrated_f64_int, set_migrated_f64_uint,
    set_migrated_int, set_migrated_quat, set_migrated_str, set_migrated_value, whole,
};
use super::scene::NO_HINTS;
use super::table::{AnyColumn, ComponentId};
use super::{Entity, EntityId, Location, MAX_DEPTH, World};
use crate::cell_state::Seen;
use crate::codes;
use crate::jobs;
use crate::reflect::{Field, Meta as Hints, Reflect, Shape, Type, TypeIndex, Types, Value};

/// The packed world's version: its first byte. A change to the layout bumps it.
const VERSION: u8 = 1;

/// Rows a column's chunk holds, the last chunk fewer. A chunk is a job of a save or load.
const CHUNK: usize = 4096;

/// How many more elements a count may give than bytes are left, for lists of empty values.
const EMPTY: usize = 1 << 16;

/// The deepest a saved type nests.
const TYPE_DEPTH: u32 = 64;

impl World {
    /// Writes the world whole as bytes, as the module says, seeing only what `seen` sees.
    ///
    /// It writes what [`save_seen`](Self::save_seen) writes: hidden entities' slots retired at the
    /// highest generation, `seen`'s cell state in the world's place, and resources as another run
    /// reads them if `sent`.
    ///
    /// Fails like `save_seen`, with `snapshot.too_deep` for a value nested deeper than a scene's
    /// limit, and like a resource's save.
    #[doc(hidden)]
    pub fn save_packed(&self, out: &mut Vec<u8>, seen: Option<&Seen>, sent: bool) -> Result<()> {
        let _zone = gg_core::zone!();
        let hidden = seen.map_or(&[][..], |seen| &seen.hidden[..]);
        let is_hidden = |index: usize| hidden.get(index) == Some(&true);
        out.push(VERSION);
        out.extend_from_slice(&self.stream.state().to_le_bytes());
        varint(out, self.meta.len() as u64);
        let generations = (self.meta.iter().enumerate()).filter_map(|(index, meta)| {
            let generation = match is_hidden(index) {
                true => NonZeroU32::MAX,
                false => meta.generation,
            };
            (generation != NonZeroU32::MIN).then_some((index, generation))
        });
        let generations: Vec<(usize, NonZeroU32)> = generations.collect();
        varint(out, generations.len() as u64);
        for (index, generation) in generations {
            varint(out, index as u64);
            varint(out, u64::from(generation.get()));
        }
        varint(out, self.free.len() as u64);
        for &index in &self.free {
            varint(out, u64::from(index));
        }
        let mut vacant: Vec<bool> = (self.meta.iter().enumerate())
            .map(|(index, meta)| meta.location.is_none() || is_hidden(index))
            .collect();
        for &index in &self.free {
            vacant[index as usize] = false;
        }
        varint(out, vacant.iter().filter(|&&vacant| vacant).count() as u64);
        for (index, _) in vacant.iter().enumerate().filter(|&(_, &vacant)| vacant) {
            varint(out, index as u64);
        }
        let types = self.components.types();
        let mut schema = SchemaOut::default();
        for table in &self.tables {
            for &component in table.components() {
                schema.add(&self.components.ty(component), types);
            }
        }
        schema.write(out, types);
        // Each table's shown rows, then a job per chunk of each column.
        let shown: Vec<Vec<u32>> = (self.tables.iter())
            .map(|table| {
                let rows = table.entities().iter().enumerate();
                let rows = rows.filter(|&(_, &entity)| !super::hash::hidden(hidden, entity));
                rows.map(|(row, _)| row as u32).collect()
            })
            .collect();
        let mut chunks = Vec::new();
        for (table, rows) in self.tables.iter().zip(&shown) {
            for at in 0..table.components().len() {
                for chunk in 0..rows.len().div_ceil(CHUNK) {
                    chunks.push((table, rows, at, chunk));
                }
            }
        }
        let writer = Writer {
            world: self,
            hidden,
            types,
        };
        let written = jobs::in_order(chunks, &|(table, rows, at, chunk)| {
            writer.chunk(
                table,
                &rows[chunk * CHUNK..rows.len().min((chunk + 1) * CHUNK)],
                at,
            )
        });
        let mut written = written.into_iter();
        varint(out, self.tables.len() as u64);
        for (table, rows) in self.tables.iter().zip(&shown) {
            varint(out, table.components().len() as u64);
            for &component in table.components() {
                string(out, self.components.name(component));
                schema.ty(out, &self.components.ty(component));
            }
            varint(out, rows.len() as u64);
            let entities = rows.iter().map(|&row| table.entities()[row as usize]);
            for entity in entities.clone() {
                varint(out, u64::from(entity.index));
            }
            for entity in entities {
                let id = self.id(entity).expect("a row's entity is alive");
                out.extend_from_slice(&id.get().to_le_bytes());
            }
            let mut opaque = Vec::new();
            for at in 0..table.components().len() {
                let count = rows.len().div_ceil(CHUNK);
                let column: Vec<Chunk> = (written.by_ref().take(count)).collect::<Result<_>>()?;
                varint(out, count as u64);
                for (bytes, _) in &column {
                    varint(out, bytes.len() as u64);
                }
                for (chunk, (bytes, states)) in column.into_iter().enumerate() {
                    out.extend_from_slice(&bytes);
                    let first = (chunk * CHUNK) as u32;
                    opaque.extend(
                        states
                            .into_iter()
                            .map(|(row, text)| (first + row, at, text)),
                    );
                }
            }
            opaque.sort_unstable_by_key(|&(row, at, _)| (row, at));
            varint(out, opaque.len() as u64);
            for (row, at, text) in opaque {
                varint(out, u64::from(row));
                varint(out, at as u64);
                string(out, &text);
            }
        }
        let mut parents = 0;
        let mut children = Vec::new();
        for table in &self.tables {
            let shown = table.entities().iter();
            // A view hides an entity with its subtree, so a shown parent has all its children shown.
            for &entity in shown.filter(|&&entity| !super::hash::hidden(hidden, entity)) {
                let kids: Vec<Entity> = self.children(entity).expect("alive").collect();
                if kids.is_empty() {
                    continue;
                }
                parents += 1;
                let id = |entity: Entity| self.id(entity).expect("a row's entity is alive").get();
                children.extend_from_slice(&id(entity).to_le_bytes());
                varint(&mut children, kids.len() as u64);
                for kid in kids {
                    children.extend_from_slice(&id(kid).to_le_bytes());
                }
            }
        }
        varint(out, parents);
        out.extend_from_slice(&children);
        let resources = self.save_resources(seen, sent)?;
        varint(out, resources.len() as u64);
        for (name, text) in resources {
            string(out, name);
            string(out, &text);
        }
        Ok(())
    }

    /// Replaces this world's entities, resources and ID stream with the world `bytes` give, as
    /// [`save_packed`](Self::save_packed) wrote them.
    ///
    /// It loads like [`load_whole_within`](Self::load_whole_within), with what's opaque as
    /// `opaque` says, charging `budget`.
    ///
    /// Fails, changing nothing, like `load_whole_within`, places named by byte: `snapshot.syntax`
    /// for bytes that aren't a world's, `snapshot.bad` for a world that doesn't hold together, and
    /// `snapshot.too_large` past the budget.
    #[doc(hidden)]
    pub fn load_packed_within(
        &mut self,
        bytes: &[u8],
        opaque: bool,
        budget: &Budget,
    ) -> Result<Changes> {
        let _zone = gg_core::zone!();
        budget.read(bytes.len());
        let read = read(bytes, budget)?;
        self.build_world(read, opaque, budget)
    }

    /// [`load_packed_within`](Self::load_packed_within) unbounded, as tests and probes load.
    #[cfg(any(test, feature = "testing"))]
    #[doc(hidden)]
    pub fn load_packed(&mut self, bytes: &[u8], opaque: bool) -> Result<Changes> {
        self.load_packed_within(bytes, opaque, &Budget::default())
    }

    /// Places the rows `packed` holds of `table`, whose component types are `ids`, like
    /// [`build_text_table`](Self::build_text_table) places rows of text.
    ///
    /// Columns load on the job system's threads, straight into their rows. If a row would lose a
    /// component, every row loads one at a time instead.
    ///
    /// Fails with `snapshot.syntax` for bytes that aren't values of their types, and with
    /// `snapshot.too_large` past `built`'s budget.
    pub(super) fn build_packed<'t>(
        &mut self,
        table: &ReadTable<'t>,
        ids: &[Option<ComponentId>],
        full_into: u32,
        packed: &Columns<'t>,
        schema: &Schema,
        built: &mut Built<'_, 't>,
    ) -> Result<()> {
        let types = self.components.types();
        let modes: Vec<Mode> = (ids.iter().zip(&packed.columns))
            .map(|(id, column)| {
                let Some(id) = *id else {
                    return Mode::Unknown;
                };
                let ty = self.components.ty(id);
                if ty.is_opaque(types) {
                    return if built.opaque {
                        Mode::Opaque
                    } else {
                        Mode::LeftOut
                    };
                }
                if same(&column.ty, schema, &ty, types, &mut Vec::new()) {
                    Mode::Same
                } else {
                    Mode::Migrate
                }
            })
            .collect();
        let decoded = self.decode(table, ids, packed, schema, &modes, built.budget)?;
        let Some((columns, changes)) = decoded else {
            return self.build_packed_rows(table, ids, full_into, packed, schema, built);
        };
        built.changes.merge(changes);
        built.changes.at(table.line);
        let entity_at = |meta: &[super::Meta], index: u32| Entity {
            index,
            generation: meta[index as usize].generation,
        };
        // Like text, a column left out is noted by what each row keeps: its state goes in
        // `unnamed`, and the rows that keep nothing are noted. The opaque state is in row and
        // column order, so one pass finds each row's, and a row's state given twice counts once.
        let mut keeping = vec![0u64; modes.len()];
        let mut last = None;
        for &(row, at, _) in &packed.opaque {
            let (row, at) = (row as usize, at as usize);
            if let (Mode::LeftOut, Some(id)) = (modes[at], ids[at])
                && last != Some((row, at))
            {
                let entity = entity_at(&self.meta, packed.slots[row]);
                built.unnamed.push((entity, id, table.types[at]));
                keeping[at] += 1;
            }
            last = Some((row, at));
        }
        let total = packed.slots.len();
        let mut signature = Vec::new();
        for (at, ((&name, id), mode)) in table.types.iter().zip(ids).zip(&modes).enumerate() {
            match (mode, id) {
                // Noted once for the table's rows ([`World::build_world`]).
                (Mode::Unknown, _) => {}
                (Mode::LeftOut, _) => {
                    let note =
                        format!("`{name}`: it's opaque, and keeps nothing, so it's left out");
                    let rows = total as u64 - keeping[at];
                    built.changes.note_times(note, rows);
                }
                (_, &Some(id)) => signature.push(id),
                (_, None) => unreachable!("a column without a type is unknown"),
            }
        }
        signature.sort_unstable();
        let into = self.table(&signature);
        let tick = self.change_tick.now();
        let rows = &mut self.tables[into as usize];
        for (chunks, &id) in columns.into_iter().zip(ids) {
            let (Some(chunks), Some(id)) = (chunks, id) else {
                continue;
            };
            let position = rows.position(id).expect("its table holds its type");
            let mut iter = chunks.into_iter();
            if rows.column_raw_mut(position).is_empty() {
                if let Some(mut first_chunk) = iter.next() {
                    let rest = total.saturating_sub(first_chunk.len());
                    if rest > 0 {
                        first_chunk.reserve_exact(rest);
                    }
                    for mut chunk in iter {
                        first_chunk.append(&mut *chunk);
                    }
                    rows.replace_column(position, &mut first_chunk);
                }
            } else {
                rows.column_raw_mut(position).reserve_exact(total);
                for mut chunk in iter {
                    rows.append(position, &mut *chunk);
                }
            }
        }
        rows.reserve_meta_exact(total);
        let first = rows.entities().len();
        for (row, &slot) in packed.slots.iter().enumerate() {
            let entity = Entity {
                index: slot,
                generation: self.meta[slot as usize].generation,
            };
            rows.push_entity(entity, tick);
            let at = Location {
                table: into,
                row: (first + row) as u32,
            };
            self.meta[slot as usize].location = Some(at);
        }
        self.lives += total as u64;
        self.version += 1;
        Ok(())
    }

    /// Streams `packed` row by row into `full_into` when a column lost or changed a row's value,
    /// without building intermediate [`Text`](crate::reflect::text::Text) or [`Value`] trees.
    fn build_packed_rows<'t>(
        &mut self,
        table: &ReadTable<'t>,
        ids: &[Option<ComponentId>],
        full_into: u32,
        packed: &Columns<'t>,
        schema: &Schema,
        built: &mut Built<'_, 't>,
    ) -> Result<()> {
        let total = packed.slots.len();
        self.tables[full_into as usize].reserve_exact(total);
        let registered = self.tables[full_into as usize].components().len();
        let types = self.components.types();
        let plans: Vec<Option<(ComponentId, usize, Type, bool)>> = ids
            .iter()
            .map(|id| {
                let id = (*id)?;
                let pos = self.tables[full_into as usize]
                    .position(id)
                    .expect("its table holds its type");
                let ty = self.components.ty(id);
                let is_opaque = ty.is_opaque(types);
                Some((id, pos, ty, is_opaque))
            })
            .collect();
        let mut scratch_cols: Vec<Option<Box<dyn AnyColumn>>> = plans
            .iter()
            .map(|plan| {
                plan.as_ref()
                    .map(|&(id, ..)| self.components.new_column(id))
            })
            .collect();
        let mut readers: Vec<(usize, Reader<'t>)> = packed
            .columns
            .iter()
            .map(|column| {
                let (base, bytes) = column.chunks.first().copied().unwrap_or((0, &[]));
                (0, Reader::new(bytes, base))
            })
            .collect();
        let mut opaque_cursor = 0usize;
        let mut row_opaque: Vec<(usize, &'t str)> = Vec::new();
        let mut pushed = vec![false; registered];
        let mut tally = Tally::new(built.budget, "byte");

        for row in 0..total {
            pushed.fill(false);
            let mut row_start = None;
            for (column, (chunk, r)) in packed.columns.iter().zip(&mut readers) {
                if row > 0 && row.is_multiple_of(CHUNK) {
                    if !r.done() {
                        return Err(r.fail("a chunk holds more than its rows"));
                    }
                    *chunk += 1;
                    let (base, bytes) = column.chunks[*chunk];
                    *r = Reader::new(bytes, base);
                }
                row_start.get_or_insert(r.base + r.at);
            }
            let row_line = row_start.unwrap_or(table.line);
            row_opaque.clear();
            while let Some(&(at_row, at, text)) = packed.opaque.get(opaque_cursor)
                && at_row as usize == row
            {
                tally.at(row_line);
                tally.charge(3 * size_of::<(usize, &str)>())?;
                row_opaque.push((at as usize, text));
                opaque_cursor += 1;
            }
            let entity = Entity {
                index: packed.slots[row],
                generation: self.meta[packed.slots[row] as usize].generation,
            };

            for (at, (column, (_, r))) in packed.columns.iter().zip(&mut readers).enumerate() {
                let col_byte = r.base + r.at;
                tally.at(col_byte);
                built.changes.at(row_line);
                let name = table.types[at];
                match &plans[at] {
                    None => {
                        schema.skip(r, &column.ty, 1, &mut tally)?;
                    }
                    Some((id, pos, _, true)) => {
                        let (id, pos) = (*id, *pos);
                        schema.skip(r, &column.ty, 1, &mut tally)?;
                        tally.at(row_line);
                        let state = row_opaque.iter().find(|&&(col, _)| col == at);
                        match state {
                            Some((_, state)) if built.opaque => {
                                charge_opaque(state, &mut tally)?;
                                let col = self.tables[full_into as usize].column_raw_mut(pos);
                                match col.push_opaque(state) {
                                    Ok(()) => pushed[pos] = true,
                                    Err(error) => {
                                        let root = built.changes.root(name);
                                        let why = Why::Said(format!("{error:#}").into());
                                        built.changes.note_at(
                                            self,
                                            root,
                                            Note::Failed(why, Then::LeftOut),
                                        );
                                    }
                                }
                            }
                            Some(_) => built.unnamed.push((entity, id, name)),
                            None => {
                                let root = built.changes.root(name);
                                let why = Why::Said("it's opaque, and keeps nothing".into());
                                built
                                    .changes
                                    .note_at(self, root, Note::Failed(why, Then::LeftOut));
                            }
                        }
                    }
                    Some((_, pos, ty, false)) => {
                        let pos = *pos;
                        let pushed_row = self.tables[full_into as usize]
                            .column_raw_mut(pos)
                            .push_placeholder();
                        match pushed_row {
                            Err(error) => {
                                schema.skip(r, &column.ty, 1, &mut tally)?;
                                let root = built.changes.root(name);
                                let why = Why::Said(format!("{error:#}").into());
                                built
                                    .changes
                                    .note_at(self, root, Note::Failed(why, Then::LeftOut));
                            }
                            Ok(target_row) => {
                                let root = built.changes.root(name);
                                let temp_col = scratch_cols[at].as_mut().expect("scratch column");
                                self.tables[full_into as usize].replace_column(pos, temp_col);
                                let res = schema.migrate_into(
                                    self,
                                    r,
                                    &column.ty,
                                    ty,
                                    &NO_HINTS,
                                    RowTarget::Column {
                                        column: &mut **temp_col,
                                        row: target_row,
                                    },
                                    1,
                                    root,
                                    built.changes,
                                    &mut tally,
                                );
                                self.tables[full_into as usize].replace_column(pos, temp_col);
                                match res {
                                    Ok(()) => pushed[pos] = true,
                                    Err(MigrateBinaryError::Bytes(err)) => {
                                        for (p, &was_pushed) in pushed.iter().enumerate() {
                                            if was_pushed {
                                                self.tables[full_into as usize]
                                                    .column_raw_mut(p)
                                                    .pop();
                                            }
                                        }
                                        self.tables[full_into as usize].column_raw_mut(pos).pop();
                                        return Err(err);
                                    }
                                    Err(MigrateBinaryError::Migrate(MigrateError::Over)) => {
                                        for (p, &was_pushed) in pushed.iter().enumerate() {
                                            if was_pushed {
                                                self.tables[full_into as usize]
                                                    .column_raw_mut(p)
                                                    .pop();
                                            }
                                        }
                                        self.tables[full_into as usize].column_raw_mut(pos).pop();
                                        tally.check()?;
                                        built.budget.check()?;
                                        unreachable!("MigrateError::Over comes from budget failure")
                                    }
                                    Err(MigrateBinaryError::Migrate(err)) => {
                                        self.tables[full_into as usize].column_raw_mut(pos).pop();
                                        tally.check()?;
                                        let why = err.into_why();
                                        built.changes.at(row_line);
                                        built.changes.note_at(
                                            self,
                                            root,
                                            Note::Failed(why, Then::LeftOut),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
            }
            tally.at(row_line);
            self.finish_streamed_row(full_into, entity, &pushed, &mut tally)?;
            tally.built()?;
        }

        match readers.iter().find(|(_, r)| !r.done()) {
            Some((_, r)) => Err(r.fail("a chunk holds more than its rows")),
            None => Ok(()),
        }
    }

    /// The columns of `packed` that `modes` keep, each in chunks, and what matching their types
    /// changed; `None` if a row would lose a component.
    ///
    /// Reflected columns decode first, and opaque columns decode only once reflected columns
    /// succeed, so a fallback table never double-charges [`OPAQUE_LOAD`](super::budget::OPAQUE_LOAD).
    fn decode(
        &self,
        table: &ReadTable<'_>,
        ids: &[Option<ComponentId>],
        packed: &Columns<'_>,
        schema: &Schema,
        modes: &[Mode],
        budget: &Budget,
    ) -> Result<Option<Decoded>> {
        let rows = packed.slots.len();
        // Verify that every `Mode::Opaque` column has an opaque entry for every row before running
        // any chunk job.
        for (at, mode) in modes.iter().enumerate() {
            if matches!(mode, Mode::Opaque)
                && !(0..rows).all(|row| packed.opaque(row, at).is_some())
            {
                return Ok(None);
            }
        }
        let decoder = Decoder {
            world: self,
            types: self.components.types(),
        };
        let kept = |at: usize| matches!(modes[at], Mode::Same | Mode::Migrate | Mode::Opaque);
        let reflected = |at: usize| matches!(modes[at], Mode::Same | Mode::Migrate);
        let chunk_count = rows.div_ceil(CHUNK);

        let decode_chunk =
            |(at, chunk): (usize, usize)| -> Got<(Box<dyn AnyColumn>, Changes, u64)> {
                let id = ids[at].expect("a kept column has a type");
                let ty = self.components.ty(id);
                let first = chunk * CHUNK;
                let end = rows.min(first + CHUNK);
                let mut column = self.components.new_column(id);
                column.reserve_exact(end - first);
                let mut changes = Changes::within(budget, "byte");
                let mut tally = Tally::new(budget, "byte");
                let (base, bytes) = packed.columns[at].chunks[chunk];
                let mut r = Reader::new(bytes, base);
                let root =
                    matches!(modes[at], Mode::Migrate).then(|| changes.root(table.types[at]));
                let mut read = || -> Got<()> {
                    for row in first..end {
                        tally.at(base + r.at);
                        changes.at(base + r.at);
                        match modes[at] {
                            Mode::Same => {
                                let target_row =
                                    column.push_placeholder().map_err(|_| Fail::Value)?;
                                decoder.row(&mut r, &ty, &mut *column, target_row, &mut tally)?;
                            }
                            Mode::Migrate => {
                                let target_row =
                                    column.push_placeholder().map_err(|_| Fail::Value)?;
                                let saved = &packed.columns[at].ty;
                                let root = root.expect("a changed type's path");
                                let res = schema.migrate_into(
                                    self,
                                    &mut r,
                                    saved,
                                    &ty,
                                    &NO_HINTS,
                                    RowTarget::Column {
                                        column: &mut *column,
                                        row: target_row,
                                    },
                                    1,
                                    root,
                                    &mut changes,
                                    &mut tally,
                                );
                                if let Err(err) = res {
                                    column.pop();
                                    match err {
                                        MigrateBinaryError::Bytes(e) => return Err(Fail::Bytes(e)),
                                        MigrateBinaryError::Migrate(_) => {
                                            tally.check()?;
                                            return Err(Fail::Value);
                                        }
                                    }
                                }
                            }
                            Mode::Opaque => {
                                let state = packed.opaque(row, at).ok_or(Fail::Value)?;
                                charge_opaque(state, &mut tally)?;
                                column.push_opaque(state).map_err(|_| Fail::Value)?;
                            }
                            Mode::Unknown | Mode::LeftOut => {
                                unreachable!("only kept columns are read")
                            }
                        }
                        tally.built()?;
                    }
                    if !matches!(modes[at], Mode::Opaque) && !r.done() {
                        return Err(r.fail("a chunk holds more than its rows").into());
                    }
                    Ok(())
                };
                match read() {
                    Ok(()) => {
                        let kept = tally.kept();
                        Ok((column, changes, kept))
                    }
                    Err(fail) => {
                        tally.drop_kept();
                        Err(fail)
                    }
                }
            };

        // Stage 1: decode reflected (`Mode::Same | Mode::Migrate`) columns first.
        let stage1_jobs: Vec<(usize, usize)> = (0..modes.len())
            .filter(|&at| reflected(at))
            .flat_map(|at| (0..chunk_count).map(move |chunk| (at, chunk)))
            .collect();
        let stage1_decoded = jobs::in_order(stage1_jobs.clone(), &decode_chunk);
        let mut columns: Vec<Option<Vec<Box<dyn AnyColumn>>>> =
            (0..modes.len()).map(|at| kept(at).then(Vec::new)).collect();
        let mut changes = Changes::within(budget, "byte");
        let (mut lost, mut held) = (false, 0u64);
        for ((at, _), decoded) in stage1_jobs.into_iter().zip(stage1_decoded) {
            match decoded {
                Ok((column, more, kept)) => {
                    columns[at].as_mut().expect("kept").push(column);
                    changes.merge(more);
                    held += kept;
                }
                Err(Fail::Value) => lost = true,
                Err(Fail::Bytes(error)) => return Err(error),
            }
        }
        budget.check()?;
        if lost {
            budget.give_back(held);
            return Ok(None);
        }

        // Stage 2: decode `Mode::Opaque` columns only after reflected columns succeeded.
        let stage2_jobs: Vec<(usize, usize)> = (0..modes.len())
            .filter(|&at| matches!(modes[at], Mode::Opaque))
            .flat_map(|at| (0..chunk_count).map(move |chunk| (at, chunk)))
            .collect();
        if !stage2_jobs.is_empty() {
            let stage2_decoded = jobs::in_order(stage2_jobs.clone(), &decode_chunk);
            for ((at, _), decoded) in stage2_jobs.into_iter().zip(stage2_decoded) {
                match decoded {
                    Ok((column, more, kept)) => {
                        columns[at].as_mut().expect("kept").push(column);
                        changes.merge(more);
                        held += kept;
                    }
                    Err(Fail::Value) => lost = true,
                    Err(Fail::Bytes(error)) => return Err(error),
                }
            }
            budget.check()?;
            if lost {
                budget.give_back(held);
                return Ok(None);
            }
        }

        Ok(Some((columns, changes)))
    }
}

/// A chunk of a column's rows written: their bytes, and their opaque state by row in the chunk.
type Chunk = (Vec<u8>, Vec<(u32, String)>);

/// Each column a load keeps, in chunks, or `None`; and what matching types changed.
type Decoded = (Vec<Option<Vec<Box<dyn AnyColumn>>>>, Changes);

/// How a load reads a table's column.
#[derive(Clone, Copy)]
enum Mode {
    /// No type has its name: left out.
    Unknown,
    /// Opaque, without the assets its state names: left out.
    LeftOut,
    /// Opaque: each row from its opaque state.
    Opaque,
    /// Its type is as saved: streamed straight into pre-reserved chunk rows in place.
    Same,
    /// Its type changed: migrated straight from its saved schema into chunk rows in place.
    Migrate,
}

/// A table's rows as bytes hold them, column by column.
pub(super) struct Columns<'b> {
    pub(super) slots: Vec<u32>,
    pub(super) ids: Vec<EntityId>,
    columns: Vec<Column<'b>>,
    /// Opaque state by row and column, in that order.
    opaque: Vec<(u32, u32, &'b str)>,
}

impl<'b> Columns<'b> {
    /// Row `row`'s opaque state of column `at`.
    fn opaque(&self, row: usize, at: usize) -> Option<&'b str> {
        let key = (row as u32, at as u32);
        let found = self
            .opaque
            .binary_search_by_key(&key, |&(row, at, _)| (row, at));
        found.ok().map(|found| self.opaque[found].2)
    }
}

/// A column as bytes hold it: its type as saved, and its chunks with where each starts.
struct Column<'b> {
    ty: Saved,
    chunks: Vec<(usize, &'b [u8])>,
}

/// The world `bytes` give, read but not built, each count charged to `budget` before the room it
/// makes.
///
/// Fails with `snapshot.syntax` for bytes that aren't a world's, `snapshot.bad` for an ID that
/// isn't one, and `snapshot.too_large` past the budget.
fn read<'b>(bytes: &'b [u8], budget: &Budget) -> Result<Read<'b>> {
    let mut r = Reader::new(bytes, 0);
    let mut tally = Tally::new(budget, "byte");
    let version = r.u8()?;
    if version != VERSION {
        return Err(r.fail(format!(
            "its world is packed at version {version}, where this engine packs version {VERSION}"
        )));
    }
    let stream = r.u64()?;
    let slots = r.count()?;
    let count = r.count()?;
    let mut generations = room(&mut tally, &r, count)?;
    for _ in 0..count {
        let at = r.at;
        let index = r.u32()?;
        let generation = NonZeroU32::new(r.u32()?).ok_or_else(|| r.fail("generation 0"))?;
        generations.push((at, index, generation));
    }
    let count = r.count()?;
    let mut free = room(&mut tally, &r, count)?;
    for _ in 0..count {
        free.push((r.at, r.u32()?));
    }
    let count = r.count()?;
    let mut vacant = room(&mut tally, &r, count)?;
    for _ in 0..count {
        vacant.push((r.at, r.u32()?));
    }
    let schema = Schema::read(&mut r, &mut tally)?;
    let id = |r: &Reader<'_>, number: u64| {
        EntityId::new(number).ok_or_else(|| {
            Error::new(
                codes::SNAPSHOT_BAD,
                format!("byte {}: {number:016x} isn't an entity's ID", r.at),
            )
        })
    };
    let count = r.count()?;
    let mut tables = room(&mut tally, &r, count)?;
    for _ in 0..count {
        let line = r.at;
        let count = r.count()?;
        let mut types = room(&mut tally, &r, count)?;
        let mut saved = room(&mut tally, &r, count)?;
        for _ in 0..count {
            types.push(r.str()?);
            saved.push(schema.read_type(&mut r, &mut tally)?);
        }
        let rows = r.count()?;
        let mut slots = room(&mut tally, &r, rows)?;
        for _ in 0..rows {
            slots.push(r.u32()?);
        }
        let mut ids = room(&mut tally, &r, rows)?;
        for _ in 0..rows {
            let number = r.u64()?;
            ids.push(id(&r, number)?);
        }
        let mut columns = room(&mut tally, &r, saved.len())?;
        for ty in saved {
            let count = r.count()?;
            if count != rows.div_ceil(CHUNK) {
                return Err(r.fail(format!("{count} chunks for {rows} rows")));
            }
            let mut lengths = room(&mut tally, &r, count)?;
            for _ in 0..count {
                lengths.push(r.count()?);
            }
            // A chunk may take no bytes, as a chunk of empty structs does.
            let mut chunks = room(&mut tally, &r, count)?;
            for length in lengths {
                let base = r.at;
                push_within(&mut chunks, count, (base, r.take(length)?));
            }
            columns.push(Column { ty, chunks });
        }
        let count = r.count()?;
        let mut opaque = room(&mut tally, &r, count)?;
        for _ in 0..count {
            let (row, at) = (r.u32()?, r.u32()?);
            if row as usize >= rows || at as usize >= types.len() {
                return Err(r.fail("opaque state of a row or column the table hasn't"));
            }
            opaque.push((row, at, r.str()?));
        }
        if !opaque.is_sorted_by_key(|&(row, at, _)| (row, at)) {
            return Err(r.fail("opaque state out of row and column order"));
        }
        tables.push(ReadTable {
            line,
            types,
            rows: Vec::new(),
            opaque: Vec::new(),
            packed: Some(Columns {
                slots,
                ids,
                columns,
                opaque,
            }),
        });
    }
    let count = r.count()?;
    let mut children = room(&mut tally, &r, count)?;
    for _ in 0..count {
        let line = r.at;
        let number = r.u64()?;
        let parent = id(&r, number)?;
        let count = r.count()?;
        let mut kids = room(&mut tally, &r, count)?;
        for _ in 0..count {
            let number = r.u64()?;
            kids.push(id(&r, number)?);
        }
        children.push((line, parent, kids));
    }
    let count = r.count()?;
    let mut resources = room(&mut tally, &r, count)?;
    for _ in 0..count {
        let line = r.at;
        resources.push((line, r.str()?, r.str()?));
    }
    if !r.done() {
        return Err(r.fail("bytes follow its world"));
    }
    Ok(Read {
        stream,
        slots,
        generations,
        free,
        vacant,
        tables,
        children,
        resources,
        unit: "byte",
        schema,
    })
}

/// Room for `count` elements that `r` reads next, which the world's read keeps, charged to `tally`
/// at `r`'s place first.
///
/// It makes room for as many as `r`'s bytes left hold, at a byte each ([`room_in`]).
///
/// Fails with `snapshot.too_large` past the budget.
fn room<T>(tally: &mut Tally<'_>, r: &Reader<'_>, count: usize) -> Result<Vec<T>> {
    tally.at(r.base + r.at);
    tally.keep(count.saturating_mul(size_of::<T>()))?;
    Ok(room_in(r, count))
}

/// Room for `count` elements that `r` reads next: as many as its bytes left hold, at a byte each.
///
/// So a count that its bytes can't hold reserves no more than they allow. Only values that take no
/// bytes, such as empty structs, pass it: a list of them grows as it's read ([`push_within`]).
fn room_in<T>(r: &Reader<'_>, count: usize) -> Vec<T> {
    Vec::with_capacity(count.min(r.left()))
}

/// Pushes `item` onto `items`, a list of `count` elements made by [`room_in`].
///
/// Once its room is full, it makes room for the rest at once, so it never holds more than
/// `count`, which a bounded load charged before.
fn push_within<T>(items: &mut Vec<T>, count: usize, item: T) {
    if items.len() == items.capacity() {
        items.reserve_exact(count.saturating_sub(items.len()));
    }
    items.push(item);
}

/// A type as bytes saved it. Each variant's tag is its place, from 0.
#[derive(Clone, Debug, PartialEq)]
enum Saved {
    Bool,
    Int {
        bits: u8,
        signed: bool,
    },
    F32,
    F64,
    String,
    Vec2,
    Vec3,
    Vec4,
    DVec3,
    Quat,
    Entity,
    Texture,
    Model,
    Font,
    Prefab,
    Option(Box<Saved>),
    List(Box<Saved>),
    Array(Box<Saved>, u32),
    /// A named type, by its place in the schema.
    Named(u32),
    Opaque,
}

/// The named types a packed world's values were written by, as its schema saved them.
#[derive(Default)]
pub(super) struct Schema {
    named: Vec<(String, SavedShape)>,
}

enum SavedShape {
    Struct(Vec<(String, Saved)>),
    Enum(Vec<(String, Vec<(String, Saved)>)>),
    Opaque,
}

impl Schema {
    /// Reads the schema's named types, charging `tally` for what it keeps of them.
    ///
    /// Fails with `snapshot.syntax` for bytes that aren't one, such as a type naming a place past
    /// the schema's, and with `snapshot.too_large` past the budget.
    fn read(r: &mut Reader<'_>, tally: &mut Tally<'_>) -> Result<Self> {
        let count = r.count()?;
        // A name, kept and charged.
        let read_name = |r: &mut Reader<'_>, tally: &mut Tally<'_>| {
            let name = r.str()?;
            tally.keep(name.len())?;
            Ok::<_, Error>(name.to_owned())
        };
        // Fields' types name places among all the schema's types, read or not yet.
        let fields = |r: &mut Reader<'_>, tally: &mut Tally<'_>| {
            let fields_count = r.count()?;
            let mut fields = room(tally, r, fields_count)?;
            for _ in 0..fields_count {
                let name = read_name(r, tally)?;
                fields.push((name, read_type(r, count, 0, tally)?));
            }
            Ok::<_, Error>(fields)
        };
        let mut named = room(tally, r, count)?;
        for _ in 0..count {
            let name = read_name(r, tally)?;
            let shape = match r.u8()? {
                0 => SavedShape::Struct(fields(r, tally)?),
                1 => {
                    let variants_count = r.count()?;
                    let mut variants = room(tally, r, variants_count)?;
                    for _ in 0..variants_count {
                        let variant = read_name(r, tally)?;
                        variants.push((variant, fields(r, tally)?));
                    }
                    SavedShape::Enum(variants)
                }
                2 => SavedShape::Opaque,
                tag => return Err(r.fail(format!("`{tag}` isn't a shape's tag"))),
            };
            named.push((name, shape));
        }
        Ok(Self { named })
    }

    /// Reads a type, whose named types are among the schema's, charging `tally` for what it keeps
    /// of it.
    fn read_type(&self, r: &mut Reader<'_>, tally: &mut Tally<'_>) -> Result<Saved> {
        read_type(r, self.named.len(), 0, tally)
    }

    /// Consumes and validates a binary value of saved type `ty` at nesting `depth` without
    /// allocating, charging [`SKIP_WORK`] transient bytes per skipped node.
    fn skip(
        &self,
        r: &mut Reader<'_>,
        ty: &Saved,
        depth: u32,
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(r.fail(format!("a value nests deeper than {MAX_DEPTH}")));
        }
        match ty {
            Saved::Bool => r.bool().map(drop),
            &Saved::Int { bits, signed } => r.int(bits, signed).map(drop),
            Saved::F32 => r.f32().map(drop),
            Saved::F64 => r.f64().map(drop),
            Saved::String | Saved::Model | Saved::Font | Saved::Prefab => {
                let s = r.str()?;
                tally.charge(s.len())
            }
            Saved::Vec2 => {
                r.f32()?;
                r.f32().map(drop)
            }
            Saved::Vec3 => {
                r.f32()?;
                r.f32()?;
                r.f32().map(drop)
            }
            Saved::Vec4 | Saved::Quat => {
                r.f32()?;
                r.f32()?;
                r.f32()?;
                r.f32().map(drop)
            }
            Saved::DVec3 => {
                r.f64()?;
                r.f64()?;
                r.f64().map(drop)
            }
            Saved::Entity => match r.u64()? {
                0 => Ok(()),
                number => EntityId::new(number)
                    .map(drop)
                    .ok_or_else(|| r.fail(format!("{number:016x} isn't an entity's ID"))),
            },
            Saved::Texture => match r.texture()? {
                Some(name) => tally.charge(name.len()),
                None => Ok(()),
            },
            Saved::Option(inner) => match r.u8()? {
                0 => Ok(()),
                1 => {
                    tally.charge(SKIP_WORK)?;
                    self.skip(r, inner, depth + 1, tally)
                }
                tag => Err(r.fail(format!("`{tag}` isn't an option's tag"))),
            },
            Saved::List(inner) | Saved::Array(inner, _) => {
                let count = r.count()?;
                tally.charge(count.saturating_mul(SKIP_WORK))?;
                for _ in 0..count {
                    self.skip(r, inner, depth + 1, tally)?;
                }
                Ok(())
            }
            &Saved::Named(at) => match &self.named[at as usize].1 {
                SavedShape::Struct(fields) => self.skip_fields(r, fields, depth, tally),
                SavedShape::Enum(variants) => {
                    let index = r.count()?;
                    let (name, fields) = variants
                        .get(index)
                        .ok_or_else(|| r.fail(format!("variant {index} of {}", variants.len())))?;
                    tally.charge(name.len())?;
                    self.skip_fields(r, fields, depth, tally)
                }
                SavedShape::Opaque => Ok(()),
            },
            Saved::Opaque => Ok(()),
        }
    }

    fn skip_fields(
        &self,
        r: &mut Reader<'_>,
        fields: &[(String, Saved)],
        depth: u32,
        tally: &mut Tally<'_>,
    ) -> Result<()> {
        let names: usize = fields.iter().map(|(name, _)| name.len()).sum();
        tally.charge(fields.len().saturating_mul(SKIP_WORK).saturating_add(names))?;
        for (_, ty) in fields {
            self.skip(r, ty, depth + 1, tally)?;
        }
        Ok(())
    }

    /// Migrates a binary value of `saved_ty` directly into `target` (of current type `ty` under
    /// `hints`), without intermediate [`Text`](crate::reflect::text::Text) or [`Value`] trees.
    #[expect(
        clippy::too_many_arguments,
        reason = "migrating binary values directly into a target threads schema, types, paths, and budget"
    )]
    fn migrate_into(
        &self,
        world: &World,
        r: &mut Reader<'_>,
        saved_ty: &Saved,
        ty: &Type,
        hints: &Hints,
        mut target: RowTarget<'_>,
        depth: u32,
        path: u32,
        changes: &mut Changes,
        tally: &mut Tally<'_>,
    ) -> std::result::Result<(), MigrateBinaryError> {
        if tally.over() {
            return Err(MigrateBinaryError::Migrate(MigrateError::Over));
        }
        if depth > MAX_DEPTH {
            return Err(MigrateBinaryError::Bytes(
                r.fail(format!("a value nests deeper than {MAX_DEPTH}")),
            ));
        }
        let types = world.components.types();
        if ty.is_opaque(types) {
            self.skip(r, saved_ty, depth, tally)?;
            return Ok(());
        }
        match saved_ty {
            Saved::Bool => {
                let b = r.bool()?;
                match ty {
                    Type::Bool => set_migrated_value(&mut target, Value::Bool(b))?,
                    _ => return Err(MigrateError::Why(Why::Kind("Bool")).into()),
                }
            }
            &Saved::Int { bits, signed } => {
                let kind = if signed { "Int" } else { "UInt" };
                match r.int(bits, signed)? {
                    Value::Int(n) => match ty {
                        &Type::Int {
                            bits: tb,
                            signed: ts,
                        } => set_migrated_int(
                            world,
                            &mut target,
                            tb,
                            ts,
                            kind,
                            Some(i128::from(n)),
                            false,
                            path,
                            changes,
                        )?,
                        Type::F32 => {
                            set_migrated_f32_int(world, &mut target, kind, n, path, changes)?;
                        }
                        Type::F64 => {
                            set_migrated_f64_int(world, &mut target, kind, n, path, changes)?;
                        }
                        _ => return Err(MigrateError::Why(Why::Kind(kind)).into()),
                    },
                    Value::UInt(n) => match ty {
                        &Type::Int {
                            bits: tb,
                            signed: ts,
                        } => set_migrated_int(
                            world,
                            &mut target,
                            tb,
                            ts,
                            kind,
                            Some(i128::from(n)),
                            false,
                            path,
                            changes,
                        )?,
                        Type::F32 => {
                            set_migrated_f32_uint(world, &mut target, kind, n, path, changes)?;
                        }
                        Type::F64 => {
                            set_migrated_f64_uint(world, &mut target, kind, n, path, changes)?;
                        }
                        _ => return Err(MigrateError::Why(Why::Kind(kind)).into()),
                    },
                    _ => unreachable!("an integer is read as one"),
                }
            }
            Saved::F32 => {
                let x = r.f32()?;
                match ty {
                    Type::F32 => set_migrated_value(&mut target, Value::F32(x))?,
                    Type::F64 => {
                        changes.note_at(world, path, Note::Converted("F32", "an `F64`"));
                        set_migrated_value(&mut target, Value::F64(f64::from(x)))?;
                    }
                    &Type::Int { bits, signed } => set_migrated_int(
                        world,
                        &mut target,
                        bits,
                        signed,
                        "F32",
                        whole(f64::from(x)),
                        true,
                        path,
                        changes,
                    )?,
                    _ => return Err(MigrateError::Why(Why::Kind("F32")).into()),
                }
            }
            Saved::F64 => {
                let x = r.f64()?;
                match ty {
                    Type::F64 => set_migrated_value(&mut target, Value::F64(x))?,
                    Type::F32 => {
                        set_migrated_f32_f64(world, &mut target, "F64", x, path, changes)?;
                    }
                    &Type::Int { bits, signed } => set_migrated_int(
                        world,
                        &mut target,
                        bits,
                        signed,
                        "F64",
                        whole(x),
                        true,
                        path,
                        changes,
                    )?,
                    _ => return Err(MigrateError::Why(Why::Kind("F64")).into()),
                }
            }
            Saved::String => {
                let s = r.str()?;
                match ty {
                    Type::String => set_migrated_str(&mut target, s, tally)?,
                    _ => {
                        tally.charge(s.len())?;
                        return Err(MigrateError::Why(Why::Kind("String")).into());
                    }
                }
            }
            Saved::Vec2 => {
                let (x, y) = (r.f32()?, r.f32()?);
                match ty {
                    Type::Vec2 => set_migrated_value(&mut target, Value::Vec2([x, y].into()))?,
                    _ => return Err(MigrateError::Why(Why::Kind("Vec2")).into()),
                }
            }
            Saved::Vec3 => {
                let (x, y, z) = (r.f32()?, r.f32()?, r.f32()?);
                match ty {
                    Type::Vec3 => set_migrated_value(&mut target, Value::Vec3([x, y, z].into()))?,
                    Type::DVec3 => {
                        changes.note_at(world, path, Note::Converted("Vec3", "a `DVec3`"));
                        set_migrated_value(
                            &mut target,
                            Value::DVec3([x, y, z].map(f64::from).into()),
                        )?;
                    }
                    _ => return Err(MigrateError::Why(Why::Kind("Vec3")).into()),
                }
            }
            Saved::Vec4 => {
                let (x, y, z, w) = (r.f32()?, r.f32()?, r.f32()?, r.f32()?);
                match ty {
                    Type::Vec4 => {
                        set_migrated_value(&mut target, Value::Vec4([x, y, z, w].into()))?;
                    }
                    _ => return Err(MigrateError::Why(Why::Kind("Vec4")).into()),
                }
            }
            Saved::DVec3 => {
                let (x, y, z) = (r.f64()?, r.f64()?, r.f64()?);
                match ty {
                    Type::DVec3 => set_migrated_value(&mut target, Value::DVec3([x, y, z].into()))?,
                    _ => return Err(MigrateError::Why(Why::Kind("DVec3")).into()),
                }
            }
            Saved::Quat => {
                let (x, y, z, w) = (r.f32()?, r.f32()?, r.f32()?, r.f32()?);
                match ty {
                    Type::Quat => {
                        set_migrated_quat(world, &mut target, x, y, z, w, path, changes)?;
                    }
                    _ => return Err(MigrateError::Why(Why::Kind("Quat")).into()),
                }
            }
            Saved::Entity => match r.u64()? {
                0 => match ty {
                    Type::Entity => set_migrated_value(&mut target, Value::Entity(Entity::DEAD))?,
                    _ => return Err(MigrateError::Why(Why::Kind("Dead")).into()),
                },
                number => {
                    let id = EntityId::new(number)
                        .ok_or_else(|| r.fail(format!("{number:016x} isn't an entity's ID")))?;
                    match ty {
                        Type::Entity => {
                            let e = world.entity(id).unwrap_or(Entity::DEAD);
                            set_migrated_value(&mut target, Value::Entity(e))?;
                        }
                        _ => return Err(MigrateError::Why(Why::Kind("Entity")).into()),
                    }
                }
            },
            Saved::Texture => match r.texture()? {
                Some(name) => match ty {
                    Type::Texture => match world.assets().texture(name) {
                        Some(t) => set_migrated_value(&mut target, Value::Texture(t))?,
                        None => {
                            return Err(MigrateError::Why(Why::NoAsset(
                                "texture",
                                changes.child(path, name),
                            ))
                            .into());
                        }
                    },
                    _ => {
                        tally.charge(name.len())?;
                        return Err(MigrateError::Why(Why::Kind("Texture")).into());
                    }
                },
                None => return Err(MigrateError::Why(Why::Kind("Opaque")).into()),
            },
            Saved::Model => {
                let name = r.str()?;
                match ty {
                    Type::Model => match world.assets().model(name) {
                        Some(m) => set_migrated_value(&mut target, Value::Model(m))?,
                        None => {
                            return Err(MigrateError::Why(Why::NoAsset(
                                "model",
                                changes.child(path, name),
                            ))
                            .into());
                        }
                    },
                    _ => {
                        tally.charge(name.len())?;
                        return Err(MigrateError::Why(Why::Kind("Model")).into());
                    }
                }
            }
            Saved::Font => {
                let name = r.str()?;
                match ty {
                    Type::Font => match world.assets().font(name) {
                        Some(f) => set_migrated_value(&mut target, Value::Font(f))?,
                        None => {
                            return Err(MigrateError::Why(Why::NoAsset(
                                "font",
                                changes.child(path, name),
                            ))
                            .into());
                        }
                    },
                    _ => {
                        tally.charge(name.len())?;
                        return Err(MigrateError::Why(Why::Kind("Font")).into());
                    }
                }
            }
            Saved::Prefab => {
                let name = r.str()?;
                match ty {
                    Type::Prefab => match world.assets().prefab(name) {
                        Some(p) => set_migrated_value(&mut target, Value::Prefab(p))?,
                        None => {
                            return Err(MigrateError::Why(Why::NoAsset(
                                "prefab",
                                changes.child(path, name),
                            ))
                            .into());
                        }
                    },
                    _ => {
                        tally.charge(name.len())?;
                        return Err(MigrateError::Why(Why::Kind("Prefab")).into());
                    }
                }
            }
            Saved::Option(saved_inner) => match r.u8()? {
                0 => match ty {
                    Type::Option(_) => target.set_none().map_err(MigrateError::Invalid)?,
                    _ => return Err(MigrateError::Why(Why::Kind("None")).into()),
                },
                1 => match ty {
                    Type::Option(inner) => match target.set_some() {
                        Err(err) => {
                            tally.charge(SKIP_WORK)?;
                            self.skip(r, saved_inner, depth + 1, tally)?;
                            return Err(MigrateError::Invalid(err).into());
                        }
                        Ok(dst) => {
                            let res = self.migrate_into(
                                world,
                                r,
                                saved_inner,
                                inner,
                                hints,
                                RowTarget::Reflect(dst),
                                depth + 1,
                                path,
                                changes,
                                tally,
                            );
                            match res {
                                Ok(()) => {}
                                Err(MigrateBinaryError::Migrate(MigrateError::Why(why))) => {
                                    changes.note_at(world, path, Note::Failed(why, Then::Nothing));
                                    target.set_none().map_err(MigrateError::Invalid)?;
                                }
                                Err(other) => return Err(other),
                            }
                        }
                    },
                    _ => {
                        tally.charge(SKIP_WORK)?;
                        self.skip(r, saved_inner, depth + 1, tally)?;
                        return Err(MigrateError::Why(Why::Kind("Some")).into());
                    }
                },
                tag => return Err(r.fail(format!("`{tag}` isn't an option's tag")).into()),
            },
            Saved::List(saved_inner) | Saved::Array(saved_inner, _) => match ty {
                Type::List(inner) => {
                    let count = r.count()?;
                    let Some(mut list) = target.as_list_mut() else {
                        tally.charge(count.saturating_mul(SKIP_WORK))?;
                        for _ in 0..count {
                            self.skip(r, saved_inner, depth + 1, tally)?;
                        }
                        return Err(MigrateError::Why(Why::Kind("List")).into());
                    };
                    tally
                        .keep(count.saturating_mul(list.element_bytes()))
                        .map_err(|_| MigrateError::Over)?;
                    list.begin(count.min(r.left()));
                    let at = changes.elements(path);
                    let mut first_invalid: Option<MigrateError> = None;
                    for i in 0..count {
                        if first_invalid.is_some() {
                            self.skip(r, saved_inner, depth + 1, tally)?;
                            continue;
                        }
                        let elem = match list.push() {
                            Ok(elem) => elem,
                            Err(err) => {
                                self.skip(r, saved_inner, depth + 1, tally)?;
                                first_invalid =
                                    Some(MigrateError::Invalid(err).within_step(&format!("[{i}]")));
                                continue;
                            }
                        };
                        let res = self.migrate_into(
                            world,
                            r,
                            saved_inner,
                            inner,
                            hints,
                            RowTarget::Reflect(elem),
                            depth + 1,
                            at,
                            changes,
                            tally,
                        );
                        match res {
                            Ok(()) => {
                                if let Err(err) = list.end_element() {
                                    first_invalid = Some(
                                        MigrateError::Invalid(err).within_step(&format!("[{i}]")),
                                    );
                                }
                            }
                            Err(MigrateBinaryError::Migrate(MigrateError::Why(why))) => {
                                list.pop();
                                changes.note_at(world, at, Note::Failed(why, Then::Dropped));
                            }
                            Err(MigrateBinaryError::Migrate(MigrateError::Over)) => {
                                return Err(MigrateError::Over.into());
                            }
                            Err(MigrateBinaryError::Migrate(err)) => {
                                list.pop();
                                first_invalid = Some(err.within_step(&format!("[{i}]")));
                            }
                            Err(MigrateBinaryError::Bytes(err)) => return Err(err.into()),
                        }
                    }
                    if let Some(err) = first_invalid {
                        return Err(err.into());
                    }
                    list.finish().map_err(MigrateError::Invalid)?;
                }
                &Type::Array(ref inner, len) => {
                    let count = r.count()?;
                    if count != len as usize {
                        changes.note_at(world, path, Note::Elements(count, len));
                    }
                    let at = changes.elements(path);
                    let mut first_err: Option<MigrateError> = None;
                    for i in 0..count {
                        if first_err.is_some() || i >= len as usize {
                            self.skip(r, saved_inner, depth + 1, tally)?;
                            continue;
                        }
                        let elem = target.part_mut(i as u32).expect("array element");
                        let res = self.migrate_into(
                            world,
                            r,
                            saved_inner,
                            inner,
                            hints,
                            RowTarget::Reflect(elem),
                            depth + 1,
                            at,
                            changes,
                            tally,
                        );
                        match res {
                            Ok(()) => {}
                            Err(MigrateBinaryError::Migrate(MigrateError::Why(why))) => {
                                changes.note_at(world, at, Note::Failed(why, Then::Default));
                                let elem = target.part_mut(i as u32).expect("array element");
                                match set_default_at(types, elem, inner, hints, tally) {
                                    Ok(()) => {}
                                    Err(MigrateError::Over) => {
                                        return Err(MigrateError::Over.into());
                                    }
                                    Err(err) => first_err = Some(err),
                                }
                            }
                            Err(MigrateBinaryError::Migrate(MigrateError::Over)) => {
                                return Err(MigrateError::Over.into());
                            }
                            Err(MigrateBinaryError::Migrate(err)) => {
                                first_err = Some(err.within_step(&format!("[{i}]")));
                            }
                            Err(MigrateBinaryError::Bytes(err)) => return Err(err.into()),
                        }
                    }
                    if let Some(err) = first_err {
                        return Err(err.into());
                    }
                    for i in count..len as usize {
                        let elem = target.part_mut(i as u32).expect("array element");
                        set_default_at(types, elem, inner, hints, tally)?;
                    }
                }
                _ => {
                    let count = r.count()?;
                    tally.charge(count.saturating_mul(SKIP_WORK))?;
                    for _ in 0..count {
                        self.skip(r, saved_inner, depth + 1, tally)?;
                    }
                    return Err(MigrateError::Why(Why::Kind("List")).into());
                }
            },
            &Saved::Named(saved_at) => match &self.named[saved_at as usize].1 {
                SavedShape::Struct(saved_fields) => match ty {
                    &Type::Named(index) => match &types.info(index).shape {
                        Shape::Struct { fields, .. } => {
                            self.migrate_fields(
                                world,
                                r,
                                saved_fields,
                                fields,
                                false,
                                &mut target,
                                depth,
                                path,
                                changes,
                                tally,
                            )?;
                            target.validate().map_err(MigrateError::Invalid)?;
                        }
                        _ => {
                            self.skip_fields(r, saved_fields, depth, tally)?;
                            return Err(MigrateError::Why(Why::NotStruct).into());
                        }
                    },
                    _ => {
                        self.skip_fields(r, saved_fields, depth, tally)?;
                        return Err(MigrateError::Why(Why::Kind("Struct")).into());
                    }
                },
                SavedShape::Enum(saved_variants) => {
                    let v_idx = r.count()?;
                    let (v_name, saved_fields) = saved_variants.get(v_idx).ok_or_else(|| {
                        r.fail(format!("variant {v_idx} of {}", saved_variants.len()))
                    })?;
                    match ty {
                        &Type::Named(index) => match &types.info(index).shape {
                            Shape::Enum(variants) => {
                                let v_path = changes.child(path, v_name);
                                let Some(target_vi) =
                                    variants.iter().position(|v| v.name == *v_name)
                                else {
                                    tally.charge(v_name.len())?;
                                    self.skip_fields(r, saved_fields, depth, tally)?;
                                    return Err(MigrateError::Why(Why::NoVariant(v_path)).into());
                                };
                                if let Err(err) = target.set_variant(target_vi) {
                                    self.skip_fields(r, saved_fields, depth, tally)?;
                                    return Err(MigrateError::Invalid(err).into());
                                }
                                self.migrate_fields(
                                    world,
                                    r,
                                    saved_fields,
                                    &variants[target_vi].fields,
                                    true,
                                    &mut target,
                                    depth,
                                    v_path,
                                    changes,
                                    tally,
                                )?;
                                target.validate().map_err(MigrateError::Invalid)?;
                            }
                            _ => {
                                tally.charge(v_name.len())?;
                                self.skip_fields(r, saved_fields, depth, tally)?;
                                return Err(MigrateError::Why(Why::NotEnum).into());
                            }
                        },
                        _ => {
                            tally.charge(v_name.len())?;
                            self.skip_fields(r, saved_fields, depth, tally)?;
                            return Err(MigrateError::Why(Why::Kind("Variant")).into());
                        }
                    }
                }
                SavedShape::Opaque => return Err(MigrateError::Why(Why::Kind("Opaque")).into()),
            },
            Saved::Opaque => return Err(MigrateError::Why(Why::Kind("Opaque")).into()),
        }
        Ok(())
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "migrating struct or variant fields threads saved schema, target fields, and budget"
    )]
    fn migrate_fields(
        &self,
        world: &World,
        r: &mut Reader<'_>,
        saved_fields: &[(String, Saved)],
        fields: &[Field],
        is_variant: bool,
        target: &mut RowTarget<'_>,
        depth: u32,
        path: u32,
        changes: &mut Changes,
        tally: &mut Tally<'_>,
    ) -> std::result::Result<(), MigrateBinaryError> {
        let types = world.components.types();
        let plan = match changes.cached_plan(path, fields).filter(|plan| {
            plan.given.len() == saved_fields.len()
                && plan
                    .given
                    .iter()
                    .zip(saved_fields)
                    .all(|(a, (b, _))| **a == **b)
        }) {
            Some(plan) => {
                changes.bump_plan(&plan);
                plan
            }
            None => {
                let names: Vec<&str> = saved_fields.iter().map(|(n, _)| n.as_str()).collect();
                changes.match_names(world, fields, &names, path)
            }
        };

        let mut first_err: Option<MigrateError> = None;
        for (place, (_, saved_ty)) in saved_fields.iter().enumerate() {
            if first_err.is_some() {
                self.skip(r, saved_ty, depth + 1, tally)?;
                continue;
            }
            let Some(at) = plan.actions[place] else {
                self.skip(r, saved_ty, depth + 1, tally)?;
                continue;
            };
            let field = &fields[at];
            if field.ty.is_opaque(types) {
                self.skip(r, saved_ty, depth + 1, tally)?;
                continue;
            }
            let field_path = plan.paths[at];
            let part = target
                .field_part_mut(is_variant, at as u32)
                .expect("non-opaque field has a part");
            let res = self.migrate_into(
                world,
                r,
                saved_ty,
                &field.ty,
                &field.meta,
                RowTarget::Reflect(part),
                depth + 1,
                field_path,
                changes,
                tally,
            );
            match res {
                Ok(()) => {}
                Err(MigrateBinaryError::Migrate(MigrateError::Why(why))) => {
                    changes.note_at(world, field_path, Note::Failed(why, Then::Default));
                    let part = target
                        .field_part_mut(is_variant, at as u32)
                        .expect("non-opaque field has a part");
                    match set_field_default_at(types, part, field, tally) {
                        Ok(()) => {}
                        Err(MigrateError::Over) => return Err(MigrateError::Over.into()),
                        Err(err) => first_err = Some(err),
                    }
                }
                Err(MigrateBinaryError::Migrate(MigrateError::Over)) => {
                    return Err(MigrateError::Over.into());
                }
                Err(MigrateBinaryError::Migrate(err)) => {
                    first_err = Some(err.within_step(&field.name));
                }
                Err(MigrateBinaryError::Bytes(err)) => return Err(err.into()),
            }
        }
        if let Some(err) = first_err {
            return Err(err.into());
        }
        for &at in &plan.missing {
            let field = &fields[at];
            let part = target
                .field_part_mut(is_variant, at as u32)
                .expect("non-opaque field has a part");
            set_field_default_at(types, part, field, tally)?;
        }
        Ok(())
    }
}

enum MigrateBinaryError {
    Bytes(Error),
    Migrate(MigrateError),
}

impl From<Error> for MigrateBinaryError {
    fn from(err: Error) -> Self {
        if err.code() == codes::SNAPSHOT_TOO_LARGE {
            Self::Migrate(MigrateError::Over)
        } else {
            Self::Bytes(err)
        }
    }
}

impl From<MigrateError> for MigrateBinaryError {
    fn from(err: MigrateError) -> Self {
        Self::Migrate(err)
    }
}

/// Reads a type at nesting `depth`, whose named types are among `named` places, charging `tally`
/// for what it keeps of it.
///
/// Fails with `snapshot.syntax` for bytes that aren't a type's, and with `snapshot.too_large` past
/// the budget.
fn read_type(r: &mut Reader<'_>, named: usize, depth: u32, tally: &mut Tally<'_>) -> Result<Saved> {
    if depth > TYPE_DEPTH {
        return Err(r.fail(format!("a type nests deeper than {TYPE_DEPTH}")));
    }
    let inner = |r: &mut Reader<'_>, tally: &mut Tally<'_>| {
        tally.keep(size_of::<Saved>())?;
        read_type(r, named, depth + 1, tally).map(Box::new)
    };
    Ok(match r.u8()? {
        0 => Saved::Bool,
        1 => {
            let bits = r.u8()?;
            if !(1..=64).contains(&bits) {
                return Err(r.fail(format!("an integer of {bits} bits")));
            }
            Saved::Int {
                bits,
                signed: r.u8()? != 0,
            }
        }
        2 => Saved::F32,
        3 => Saved::F64,
        4 => Saved::String,
        5 => Saved::Vec2,
        6 => Saved::Vec3,
        7 => Saved::Vec4,
        8 => Saved::DVec3,
        9 => Saved::Quat,
        10 => Saved::Entity,
        11 => Saved::Texture,
        12 => Saved::Model,
        13 => Saved::Font,
        14 => Saved::Prefab,
        15 => Saved::Option(inner(r, tally)?),
        16 => Saved::List(inner(r, tally)?),
        17 => {
            let element = inner(r, tally)?;
            Saved::Array(element, r.u32()?)
        }
        18 => {
            let at = r.u32()?;
            if at as usize >= named {
                return Err(r.fail(format!("a type names place {at} of {named}")));
            }
            Saved::Named(at)
        }
        19 => Saved::Opaque,
        tag => return Err(r.fail(format!("`{tag}` isn't a type's tag"))),
    })
}

/// Whether `saved`, a type of `schema`, is `ty` of `types`: the same kinds, names and shapes.
///
/// Named types `assumed` alike are taken as alike, so a type that holds itself ends.
fn same(
    saved: &Saved,
    schema: &Schema,
    ty: &Type,
    types: &Types,
    assumed: &mut Vec<(u32, TypeIndex)>,
) -> bool {
    let fields = |theirs: &[(String, Saved)], ours: &[Field], assumed: &mut Vec<_>| {
        theirs.len() == ours.len()
            && (theirs.iter().zip(ours)).all(|((name, saved), field)| {
                *name == field.name && same(saved, schema, &field.ty, types, assumed)
            })
    };
    match (saved, ty) {
        (Saved::Bool, Type::Bool)
        | (Saved::F32, Type::F32)
        | (Saved::F64, Type::F64)
        | (Saved::String, Type::String)
        | (Saved::Vec2, Type::Vec2)
        | (Saved::Vec3, Type::Vec3)
        | (Saved::Vec4, Type::Vec4)
        | (Saved::DVec3, Type::DVec3)
        | (Saved::Quat, Type::Quat)
        | (Saved::Entity, Type::Entity)
        | (Saved::Texture, Type::Texture)
        | (Saved::Model, Type::Model)
        | (Saved::Font, Type::Font)
        | (Saved::Prefab, Type::Prefab)
        | (Saved::Opaque, Type::Opaque) => true,
        (&Saved::Int { bits, signed }, &Type::Int { bits: b, signed: s }) => {
            bits == b && signed == s
        }
        (Saved::Option(saved), Type::Option(ty)) | (Saved::List(saved), Type::List(ty)) => {
            same(saved, schema, ty, types, assumed)
        }
        (Saved::Array(saved, n), Type::Array(ty, m)) => {
            n == m && same(saved, schema, ty, types, assumed)
        }
        (&Saved::Named(at), &Type::Named(index)) => {
            if assumed.contains(&(at, index)) {
                return true;
            }
            assumed.push((at, index));
            let (name, shape) = &schema.named[at as usize];
            let info = types.info(index);
            *name == info.name
                && match (shape, &info.shape) {
                    (SavedShape::Struct(theirs), Shape::Struct { fields: ours, .. }) => {
                        fields(theirs, ours, assumed)
                    }
                    (SavedShape::Enum(theirs), Shape::Enum(ours)) => {
                        theirs.len() == ours.len()
                            && (theirs.iter().zip(ours)).all(|((name, theirs), variant)| {
                                *name == variant.name && fields(theirs, &variant.fields, assumed)
                            })
                    }
                    (SavedShape::Opaque, Shape::Opaque) => true,
                    _ => false,
                }
        }
        _ => false,
    }
}

/// The named types a save's columns reach, numbered as first reached.
#[derive(Default)]
struct SchemaOut {
    order: Vec<TypeIndex>,
    /// Each type's place in `order`. Only looked up; never iterated.
    places: HashMap<TypeIndex, u32>,
}

impl SchemaOut {
    /// Numbers `ty`'s named types and those they reach, if not yet numbered.
    fn add(&mut self, ty: &Type, types: &Types) {
        match ty {
            Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) => {
                self.add(inner, types);
            }
            &Type::Named(index) => {
                if self.places.contains_key(&index) {
                    return;
                }
                self.places.insert(index, self.order.len() as u32);
                self.order.push(index);
                match &types.info(index).shape {
                    Shape::Struct { fields, .. } => {
                        for field in fields {
                            self.add(&field.ty, types);
                        }
                    }
                    Shape::Enum(variants) => {
                        for field in variants.iter().flat_map(|variant| &variant.fields) {
                            self.add(&field.ty, types);
                        }
                    }
                    Shape::Opaque => {}
                }
            }
            _ => {}
        }
    }

    /// Writes the numbered types: each one's name and shape.
    fn write(&self, out: &mut Vec<u8>, types: &Types) {
        let fields = |out: &mut Vec<u8>, fields: &[Field]| {
            varint(out, fields.len() as u64);
            for field in fields {
                string(out, &field.name);
                self.ty(out, &field.ty);
            }
        };
        varint(out, self.order.len() as u64);
        for &index in &self.order {
            let info = types.info(index);
            string(out, &info.name);
            match &info.shape {
                Shape::Struct { fields: of, .. } => {
                    out.push(0);
                    fields(out, of);
                }
                Shape::Enum(variants) => {
                    out.push(1);
                    varint(out, variants.len() as u64);
                    for variant in variants {
                        string(out, &variant.name);
                        fields(out, &variant.fields);
                    }
                }
                Shape::Opaque => out.push(2),
            }
        }
    }

    /// Writes `ty`, whose named types are numbered.
    fn ty(&self, out: &mut Vec<u8>, ty: &Type) {
        match ty {
            Type::Bool => out.push(0),
            &Type::Int { bits, signed } => out.extend_from_slice(&[1, bits, u8::from(signed)]),
            Type::F32 => out.push(2),
            Type::F64 => out.push(3),
            Type::String => out.push(4),
            Type::Vec2 => out.push(5),
            Type::Vec3 => out.push(6),
            Type::Vec4 => out.push(7),
            Type::DVec3 => out.push(8),
            Type::Quat => out.push(9),
            Type::Entity => out.push(10),
            Type::Texture => out.push(11),
            Type::Model => out.push(12),
            Type::Font => out.push(13),
            Type::Prefab => out.push(14),
            Type::Option(inner) => {
                out.push(15);
                self.ty(out, inner);
            }
            Type::List(inner) => {
                out.push(16);
                self.ty(out, inner);
            }
            Type::Array(inner, len) => {
                out.push(17);
                self.ty(out, inner);
                varint(out, u64::from(*len));
            }
            Type::Named(index) => {
                out.push(18);
                varint(out, u64::from(self.places[index]));
            }
            Type::Opaque => out.push(19),
        }
    }
}

/// Writes values by their types, as the module says.
struct Writer<'w> {
    world: &'w World,
    /// Slots whose entities a view hides, which values name as dead.
    hidden: &'w [bool],
    types: &'w Types,
}

impl Writer<'_> {
    /// The bytes of `rows` of `table`'s column `at`, and their opaque state by place among `rows`.
    ///
    /// Fails with `snapshot.too_deep` for a value nested deeper than a scene's limit.
    fn chunk(&self, table: &super::table::Table, rows: &[u32], at: usize) -> Result<Chunk> {
        let column = &*table.columns()[at];
        let component = table.components()[at];
        let ty = self.world.components.ty(component);
        let (mut out, mut opaque) = (Vec::new(), Vec::new());
        for (place, &row) in rows.iter().enumerate() {
            let row = row as usize;
            if self.row(&mut out, &ty, column, row).is_err() {
                let entity = table.entities()[row];
                let id = self.world.id(entity).expect("a row's entity is alive");
                let name = self.world.components.name(component);
                let error = Error::new(
                    codes::SNAPSHOT_TOO_DEEP,
                    format!(
                        "entity {id}'s `{name}` is more than {MAX_DEPTH} levels deep, the most a \
                         snapshot nests, as a scene does"
                    ),
                );
                let about = gg_diag::About::default().entity(id.get()).component(name);
                return Err(error.with_about(about));
            }
            if let Some(state) = column.opaque(row) {
                opaque.push((place as u32, state));
            }
        }
        Ok((out, opaque))
    }

    /// Writes `row` of `column`, of type `ty`: a struct field by field, without building its value.
    fn row(&self, out: &mut Vec<u8>, ty: &Type, column: &dyn AnyColumn, row: usize) -> Deep {
        let start = out.len();
        if let Some(fields) = self.fields_of(ty) {
            for (index, field) in (0..).zip(fields) {
                if field.ty.is_opaque(self.types) {
                    continue;
                }
                let Some(part) = column.part(row, index) else {
                    out.truncate(start);
                    return self.value(out, ty, &column.value(row), 1);
                };
                self.reflect(out, &field.ty, part, 2)?;
            }
            return Ok(());
        }
        self.value(out, ty, &column.value(row), 1)
    }

    /// Writes `value`, of type `ty` at nesting `depth`, a struct field by field.
    fn reflect(&self, out: &mut Vec<u8>, ty: &Type, value: &dyn Reflect, depth: u32) -> Deep {
        if depth > MAX_DEPTH {
            return Err(TooDeep);
        }
        let start = out.len();
        if let Some(fields) = self.fields_of(ty) {
            for (index, field) in (0..).zip(fields) {
                if field.ty.is_opaque(self.types) {
                    continue;
                }
                let Some(part) = value.part(index) else {
                    out.truncate(start);
                    return self.value(out, ty, &value.to_value(), depth);
                };
                self.reflect(out, &field.ty, part, depth + 1)?;
            }
            return Ok(());
        }
        self.value(out, ty, &value.to_value(), depth)
    }

    /// A struct type's fields; `None` for other types.
    fn fields_of(&self, ty: &Type) -> Option<&[Field]> {
        let &Type::Named(index) = ty else {
            return None;
        };
        match &self.types.info(index).shape {
            Shape::Struct { fields, .. } => Some(fields),
            _ => None,
        }
    }

    /// Writes `value`, of type `ty` at nesting `depth`.
    ///
    /// # Panics
    ///
    /// - `value` isn't of `ty`'s kind, which reflection never gives.
    fn value(&self, out: &mut Vec<u8>, ty: &Type, value: &Value, depth: u32) -> Deep {
        if depth > MAX_DEPTH {
            return Err(TooDeep);
        }
        let world = self.world;
        let floats = |out: &mut Vec<u8>, floats: &[f32]| {
            for x in floats {
                out.extend_from_slice(&x.to_bits().to_le_bytes());
            }
        };
        match (ty, value) {
            (Type::Opaque, _) => {}
            (&Type::Named(index), _) if matches!(self.types.info(index).shape, Shape::Opaque) => {}
            (Type::Bool, &Value::Bool(b)) => out.push(u8::from(b)),
            (&Type::Int { bits, .. }, &Value::Int(n)) => int(out, n as u64, bits),
            (&Type::Int { bits, .. }, &Value::UInt(n)) => int(out, n, bits),
            (Type::F32, &Value::F32(x)) => floats(out, &[x]),
            (Type::F64, &Value::F64(x)) => out.extend_from_slice(&x.to_bits().to_le_bytes()),
            (Type::String, Value::String(text)) => string(out, text),
            (Type::Vec2, Value::Vec2(v)) => floats(out, &v.to_array()),
            (Type::Vec3, Value::Vec3(v)) => floats(out, &v.to_array()),
            (Type::Vec4, Value::Vec4(v)) => floats(out, &v.to_array()),
            (Type::Quat, Value::Quat(q)) => floats(out, &q.to_array()),
            (Type::DVec3, Value::DVec3(v)) => {
                for x in v.to_array() {
                    out.extend_from_slice(&x.to_bits().to_le_bytes());
                }
            }
            (Type::Entity, &Value::Entity(entity)) => {
                let id = world.id(entity);
                let id = id.filter(|_| !super::hash::hidden(self.hidden, entity));
                out.extend_from_slice(&id.map_or(0, EntityId::get).to_le_bytes());
            }
            (Type::Texture, &Value::Texture(texture)) => match world.assets().name(texture) {
                Some(name) => {
                    varint(out, name.len() as u64 + 1);
                    out.extend_from_slice(name.as_bytes());
                }
                None => out.push(0),
            },
            (Type::Model, &Value::Model(model)) => string(out, world.assets().model_name(model)),
            (Type::Font, &Value::Font(font)) => string(out, world.assets().font_name(font)),
            (Type::Prefab, &Value::Prefab(prefab)) => {
                string(out, world.assets().prefab_name(prefab));
            }
            (Type::Option(_), Value::Option(None)) => out.push(0),
            (Type::Option(inner), Value::Option(Some(value))) => {
                out.push(1);
                self.value(out, inner, value, depth + 1)?;
            }
            (Type::List(inner) | Type::Array(inner, _), Value::List(items)) => {
                varint(out, items.len() as u64);
                for item in items {
                    self.value(out, inner, item, depth + 1)?;
                }
            }
            (&Type::Named(index), Value::Struct(given)) => {
                let Shape::Struct { fields, .. } = &self.types.info(index).shape else {
                    panic!("a struct's value is of a struct type");
                };
                self.fields(out, fields, given, depth)?;
            }
            (&Type::Named(index), Value::Variant(name, given)) => {
                let Shape::Enum(variants) = &self.types.info(index).shape else {
                    panic!("a variant's value is of an enum type");
                };
                let at = variants.iter().position(|variant| variant.name == *name);
                let at = at.expect("a variant's value names one of its type's variants");
                varint(out, at as u64);
                self.fields(out, &variants[at].fields, given, depth)?;
            }
            (ty, value) => panic!("a value of kind {value:?} for a field of type {ty:?}"),
        }
        Ok(())
    }

    /// Writes `given`, the value's fields by name, in the order of `fields`.
    fn fields(
        &self,
        out: &mut Vec<u8>,
        fields: &[Field],
        given: &[(crate::reflect::Ident, Value)],
        depth: u32,
    ) -> Deep {
        for (at, field) in fields.iter().enumerate() {
            if field.ty.is_opaque(self.types) {
                continue;
            }
            let value = (given.get(at).filter(|(name, _)| *name == field.name))
                .or_else(|| given.iter().find(|(name, _)| *name == field.name));
            let (_, value) = value.expect("a struct's value holds each field");
            self.value(out, &field.ty, value, depth + 1)?;
        }
        Ok(())
    }
}

/// A value nested deeper than [`MAX_DEPTH`], which no load reads.
struct TooDeep;

type Deep = std::result::Result<(), TooDeep>;

/// Why a column's chunk didn't load straight into rows.
enum Fail {
    /// Its bytes aren't values of its type.
    Bytes(Error),
    /// A value the type refuses as it is, or which text's matching would leave out.
    Value,
}

impl From<Error> for Fail {
    fn from(error: Error) -> Self {
        Self::Bytes(error)
    }
}

type Got<T> = std::result::Result<T, Fail>;

/// Reads values of the types as they are, which are the types as saved, directly in place.
///
/// It charges `tally` for the strings and list elements a component keeps, with zero intermediate
/// [`Value`] trees.
struct Decoder<'w> {
    world: &'w World,
    types: &'w Types,
}

impl Decoder<'_> {
    /// Reads row `row` of `column`, of type `ty`, into the row in place.
    fn row(
        &self,
        r: &mut Reader<'_>,
        ty: &Type,
        column: &mut dyn AnyColumn,
        row: usize,
        tally: &mut Tally<'_>,
    ) -> Got<()> {
        self.into(r, ty, RowTarget::Column { column, row }, 1, tally)
    }

    /// Reads a value of type `ty` at nesting `depth` into `target` in place.
    ///
    /// Fails with [`Fail::Value`] where text's matching would change the value: a rotation off
    /// unit length, an asset not found, or an array of another length.
    fn into(
        &self,
        r: &mut Reader<'_>,
        ty: &Type,
        mut target: RowTarget<'_>,
        depth: u32,
        tally: &mut Tally<'_>,
    ) -> Got<()> {
        if depth > MAX_DEPTH {
            return Err(r
                .fail(format!("a value nests deeper than {MAX_DEPTH}"))
                .into());
        }
        let assets = self.world.assets();
        match ty {
            Type::Opaque => Ok(()),
            &Type::Named(index) if matches!(self.types.info(index).shape, Shape::Opaque) => Ok(()),
            Type::Bool => {
                let b = r.bool()?;
                target.set_value(&Value::Bool(b)).map_err(|_| Fail::Value)
            }
            &Type::Int { bits, signed } => {
                let v = r.int(bits, signed)?;
                target.set_value(&v).map_err(|_| Fail::Value)
            }
            Type::F32 => {
                let x = r.f32()?;
                target.set_value(&Value::F32(x)).map_err(|_| Fail::Value)
            }
            Type::F64 => {
                let x = r.f64()?;
                target.set_value(&Value::F64(x)).map_err(|_| Fail::Value)
            }
            Type::String => {
                let text = r.str()?;
                let reflect = target.reflect_mut().ok_or(Fail::Value)?;
                let pre = reflect.text_measure().map_or(text.len(), |measure| {
                    (measure(text.as_bytes()) as usize).max(text.len())
                });
                tally.keep(pre)?;
                let actual = reflect.set_str(text).map_err(|_| Fail::Value)?;
                if actual > pre {
                    tally.keep(actual - pre)?;
                }
                Ok(())
            }
            Type::Vec2 => {
                let v = Vec2::new(r.f32()?, r.f32()?);
                target.set_value(&Value::Vec2(v)).map_err(|_| Fail::Value)
            }
            Type::Vec3 => {
                let v = Vec3::new(r.f32()?, r.f32()?, r.f32()?);
                target.set_value(&Value::Vec3(v)).map_err(|_| Fail::Value)
            }
            Type::Vec4 => {
                let v = Vec4::new(r.f32()?, r.f32()?, r.f32()?, r.f32()?);
                target.set_value(&Value::Vec4(v)).map_err(|_| Fail::Value)
            }
            Type::DVec3 => {
                let v = DVec3::new(r.f64()?, r.f64()?, r.f64()?);
                target.set_value(&Value::DVec3(v)).map_err(|_| Fail::Value)
            }
            Type::Quat => {
                let rotation = Quat::from_xyzw(r.f32()?, r.f32()?, r.f32()?, r.f32()?);
                if !rotation.is_normalized() {
                    return Err(Fail::Value);
                }
                target
                    .set_value(&Value::Quat(rotation))
                    .map_err(|_| Fail::Value)
            }
            Type::Entity => {
                let entity = match r.u64()? {
                    0 => Entity::DEAD,
                    number => {
                        let id = EntityId::new(number)
                            .ok_or_else(|| r.fail(format!("{number:016x} isn't an ID")))?;
                        self.world.entity(id).unwrap_or(Entity::DEAD)
                    }
                };
                target
                    .set_value(&Value::Entity(entity))
                    .map_err(|_| Fail::Value)
            }
            Type::Texture => {
                let name = r.texture()?.ok_or(Fail::Value)?;
                let tex = assets.texture(name).ok_or(Fail::Value)?;
                target
                    .set_value(&Value::Texture(tex))
                    .map_err(|_| Fail::Value)
            }
            Type::Model => {
                let model = assets.model(r.str()?).ok_or(Fail::Value)?;
                target
                    .set_value(&Value::Model(model))
                    .map_err(|_| Fail::Value)
            }
            Type::Font => {
                let font = assets.font(r.str()?).ok_or(Fail::Value)?;
                target
                    .set_value(&Value::Font(font))
                    .map_err(|_| Fail::Value)
            }
            Type::Prefab => {
                let prefab = assets.prefab(r.str()?).ok_or(Fail::Value)?;
                target
                    .set_value(&Value::Prefab(prefab))
                    .map_err(|_| Fail::Value)
            }
            Type::Option(inner) => match r.u8()? {
                0 => target.set_none().map_err(|_| Fail::Value),
                1 => {
                    let dst = target.set_some().map_err(|_| Fail::Value)?;
                    self.into(r, inner, RowTarget::Reflect(dst), depth + 1, tally)
                }
                tag => Err(r.fail(format!("`{tag}` isn't an option's tag")).into()),
            },
            Type::List(inner) => {
                let count = r.count()?;
                let mut list = target.as_list_mut().ok_or(Fail::Value)?;
                tally.keep(count.saturating_mul(list.element_bytes()))?;
                list.begin(count.min(r.left()));
                for _ in 0..count {
                    let elem = list.push().map_err(|_| Fail::Value)?;
                    self.into(r, inner, RowTarget::Reflect(elem), depth + 1, tally)?;
                    list.end_element().map_err(|_| Fail::Value)?;
                }
                list.finish().map_err(|_| Fail::Value)
            }
            &Type::Array(ref inner, len) => {
                let count = r.count()?;
                if count != len as usize {
                    return Err(Fail::Value);
                }
                for i in 0..len {
                    let elem = target.part_mut(i).ok_or(Fail::Value)?;
                    self.into(r, inner, RowTarget::Reflect(elem), depth + 1, tally)?;
                }
                Ok(())
            }
            &Type::Named(index) => match &self.types.info(index).shape {
                Shape::Struct { fields, .. } => {
                    for (i, field) in (0u32..).zip(fields) {
                        if field.ty.is_opaque(self.types) {
                            continue;
                        }
                        let part = target.part_mut(i).ok_or(Fail::Value)?;
                        self.into(r, &field.ty, RowTarget::Reflect(part), depth + 1, tally)?;
                    }
                    target.validate().map_err(|_| Fail::Value)
                }
                Shape::Enum(variants) => {
                    let at = r.count()?;
                    let variant = variants
                        .get(at)
                        .ok_or_else(|| r.fail(format!("variant {at} of {}", variants.len())))?;
                    target.set_variant(at).map_err(|_| Fail::Value)?;
                    for (i, field) in (0u32..).zip(&variant.fields) {
                        if field.ty.is_opaque(self.types) {
                            continue;
                        }
                        let part = target.field_part_mut(true, i).ok_or(Fail::Value)?;
                        self.into(r, &field.ty, RowTarget::Reflect(part), depth + 1, tally)?;
                    }
                    target.validate().map_err(|_| Fail::Value)
                }
                Shape::Opaque => unreachable!("an opaque type reads as opaque"),
            },
        }
    }
}

/// Bytes read in order, each error naming where it is: `base` plus the place.
struct Reader<'b> {
    bytes: &'b [u8],
    at: usize,
    base: usize,
}

impl<'b> Reader<'b> {
    fn new(bytes: &'b [u8], base: usize) -> Self {
        Self { bytes, at: 0, base }
    }

    /// A `snapshot.syntax` error, at the place reached.
    fn fail(&self, what: impl std::fmt::Display) -> Error {
        Error::new(
            codes::SNAPSHOT_SYNTAX,
            format!("byte {}: {what}", self.base + self.at),
        )
    }

    fn done(&self) -> bool {
        self.at == self.bytes.len()
    }

    /// The bytes not yet read.
    fn left(&self) -> usize {
        self.bytes.len() - self.at
    }

    fn take(&mut self, count: usize) -> Result<&'b [u8]> {
        let end = (self.at.checked_add(count)).filter(|&end| end <= self.bytes.len());
        let end = end.ok_or_else(|| self.fail("the world's bytes end early"))?;
        let taken = &self.bytes[self.at..end];
        self.at = end;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N]> {
        Ok(self.take(N)?.try_into().expect("N bytes"))
    }

    fn u8(&mut self) -> Result<u8> {
        Ok(self.array::<1>()?[0])
    }

    fn bool(&mut self) -> Result<bool> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            byte => Err(self.fail(format!("`{byte}` isn't a bool"))),
        }
    }

    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.array()?))
    }

    fn f32(&mut self) -> Result<f32> {
        Ok(f32::from_bits(u32::from_le_bytes(self.array()?)))
    }

    fn f64(&mut self) -> Result<f64> {
        Ok(f64::from_bits(self.u64()?))
    }

    /// An integer of `bits`, little-endian, sign-extended if `signed`.
    fn int(&mut self, bits: u8, signed: bool) -> Result<Value> {
        let width = usize::from(bits.div_ceil(8));
        let mut word = [0; 8];
        word[..width].copy_from_slice(self.take(width)?);
        let n = u64::from_le_bytes(word);
        let shift = 64 - u32::from(bits);
        Ok(match signed {
            true => Value::Int(((n << shift) as i64) >> shift),
            false => Value::UInt(n),
        })
    }

    /// A LEB128 varint of at most 64 bits.
    fn varint(&mut self) -> Result<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let byte = self.u8()?;
            if shift == 63 && byte > 1 {
                break;
            }
            n |= u64::from(byte & 0x7f) << shift;
            if byte & 0x80 == 0 {
                return Ok(n);
            }
        }
        Err(self.fail("a number past 64 bits"))
    }

    fn u32(&mut self) -> Result<u32> {
        let n = self.varint()?;
        u32::try_from(n).map_err(|_| self.fail(format!("{n} is past 32 bits")))
    }

    /// A count of what follows, which can't be much more than the bytes left.
    fn count(&mut self) -> Result<usize> {
        let n = self.varint()?;
        let room = self.left() + EMPTY;
        let n = usize::try_from(n).ok().filter(|&n| n <= room);
        n.ok_or_else(|| self.fail("a count past what's left"))
    }

    fn str(&mut self) -> Result<&'b str> {
        let count = self.count()?;
        let bytes = self.take(count)?;
        std::str::from_utf8(bytes).map_err(|_| self.fail("text that isn't UTF-8"))
    }

    /// A texture's name, or `None` for one without.
    fn texture(&mut self) -> Result<Option<&'b str>> {
        let Some(count) = self.count()?.checked_sub(1) else {
            return Ok(None);
        };
        let bytes = self.take(count)?;
        let name = std::str::from_utf8(bytes).map_err(|_| self.fail("text that isn't UTF-8"));
        name.map(Some)
    }
}

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 0x80 {
        out.push(n as u8 | 0x80);
        n >>= 7;
    }
    out.push(n as u8);
}

fn string(out: &mut Vec<u8>, text: &str) {
    varint(out, text.len() as u64);
    out.extend_from_slice(text.as_bytes());
}

/// Writes the low `bits` of `n`, a whole number of bytes, little-endian.
fn int(out: &mut Vec<u8>, n: u64, bits: u8) {
    let width = usize::from(bits.div_ceil(8));
    out.extend_from_slice(&n.to_le_bytes()[..width]);
}
