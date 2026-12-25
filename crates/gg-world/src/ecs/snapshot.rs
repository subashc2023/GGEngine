//! Snapshots, which copy the whole world.
//!
//! The tool API's `play` runs a copy, and `stop` returns to the original. Rollback
//! ([`rewind`](World::rewind)) and SyncTest restore a snapshot. A snapshot taken into a kept copy
//! reuses that copy's memory. It allocates as [`World`] describes.

use std::sync::atomic::AtomicU64;
use std::sync::{Arc, PoisonError, RwLock};

use super::query_cache::{DenseCursor, TableBits};
use super::table::{SlotChanges, Table, copy_stale_tables, copy_tables};
use super::{Deferred, Resources, World, hash_cache, next_serial};
use crate::jobs;

/// How many change ticks drawing a copy may move on ([`World::copy_to_draw`]). A frame's drawing
/// moves on a few, far fewer than this.
const DRAWN_TICKS: u64 = 1 << 24;

impl Clone for World {
    /// Takes a snapshot of the whole world ([`World`]).
    ///
    /// The snapshot is another world, with its own serial.
    fn clone(&self) -> Self {
        let _zone = gg_core::zone!();
        self.copy_entities(next_serial(), self.resources.clone())
    }

    /// Makes the world a copy of `source` in its own memory.
    ///
    /// This is a restore, or a snapshot into a kept one. Afterwards the world is another world.
    fn clone_from(&mut self, source: &Self) {
        let _zone = gg_core::zone!();
        self.copy_from(source, None, false);
        self.serial = next_serial();
    }
}

impl World {
    /// Stages the entities and script hooks a structural edit may change. Its inverses belong
    /// to this world. No simulation runs on the staged copy.
    pub(super) fn stage_edit(&self) -> Self {
        let _zone = gg_core::zone!();
        self.copy_entities(self.serial, self.resources.for_edit())
    }

    /// Publishes a successful edit, keeping queued work and the simulation's resources in place.
    pub(super) fn publish_edit(&mut self, mut staged: Self) {
        debug_assert_eq!(self.serial, staged.serial);
        self.resources.publish_edit(staged.resources);
        staged.resources = std::mem::take(&mut self.resources);
        staged.deferred = std::mem::take(&mut self.deferred);
        staged.lists = std::mem::take(&mut self.lists);
        if self.tables_shape == staged.tables_shape {
            staged.query_cache = std::mem::take(&mut self.query_cache);
        }
        *self = staged;
    }

    fn copy_entities(&self, serial: u64, resources: Resources) -> Self {
        let World {
            meta,
            free,
            entity_ids,
            resets,
            reset_count,
            tick_resets,
            by_id,
            id_room,
            kept,
            stream,
            serial: _,
            version,
            change_tick,
            lives,
            slot_lived,
            life_runs,
            life_tick,
            meta_tick,
            hashes,
            ticks_begun,
            tables,
            by_signature,
            by_component,
            non_empty,
            total_table_columns,
            tables_shape,
            room_tables: _,
            table_room_bytes: _,
            hashed_room_bytes: _,
            rows_per_component,
            component_writes,
            author_releases,
            query_cache: _,
            components,
            scratch: _,
            lists: _,
            deferred: _,
            resources: _,
            assets,
            templates,
        } = self;
        let mut cloned_tables = tables.clone();
        let mut room_tables = TableBits::default();
        if !cloned_tables.is_empty() {
            room_tables.push_empty(cloned_tables.len() - 1);
        }
        let mut table_room_bytes = 0u64;
        let mut hashed_room_bytes = 0u64;
        let mut cursor = DenseCursor::default();
        while let Some(at) = cursor.next_one(non_empty) {
            let table = &mut cloned_tables[at];
            let base = table.base_room_bytes(components);
            let hashed = table.hashed_room_bytes();
            table.set_tracked_base_room(base);
            *table.tracked_hashed_room_mut() = hashed;
            table_room_bytes += base as u64;
            hashed_room_bytes += hashed as u64;
            if base != 0 || hashed != 0 {
                room_tables.set(at);
            }
        }
        Self {
            meta: meta.clone(),
            free: free.clone(),
            entity_ids: entity_ids.clone(),
            resets: resets.clone(),
            reset_count: *reset_count,
            tick_resets: *tick_resets,
            // Cloned with its buckets, so it keeps its room.
            by_id: by_id.clone(),
            id_room: *id_room,
            kept: kept.clone(),
            stream: *stream,
            serial,
            version: *version,
            change_tick: change_tick.clone(),
            lives: *lives,
            slot_lived: slot_lived.clone(),
            life_runs: life_runs.clone(),
            life_tick: *life_tick,
            meta_tick: *meta_tick,
            hashes: hash_cache(
                hashes
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .clone(),
            ),
            ticks_begun: *ticks_begun,
            tables: cloned_tables,
            by_signature: by_signature.clone(),
            by_component: by_component.clone(),
            non_empty: non_empty.clone(),
            total_table_columns: *total_table_columns,
            tables_shape: *tables_shape,
            room_tables,
            table_room_bytes,
            hashed_room_bytes: AtomicU64::new(hashed_room_bytes),
            rows_per_component: rows_per_component.clone(),
            component_writes: component_writes.clone(),
            author_releases: *author_releases,
            query_cache: RwLock::default(),
            components: components.clone(),
            scratch: Vec::new(),
            lists: Vec::new(),
            // Queued edits aren't the world's yet: each tick applies its own.
            deferred: Deferred::default(),
            resources,
            assets: assets.clone(),
            templates: Arc::clone(templates),
        }
    }

    /// Makes the world a copy of `source` in its own memory, keeping its serial.
    ///
    /// With `since`, the world was a copy of `source` as of that change tick, and only what
    /// differs is copied again: tables' stale rows ([`Stale`](super::table::Stale)), and resources
    /// changed since. When `rewinding` is true, `component_writes` advances past both worlds'
    /// counts in place so `(serial, id, writes)` never repeats.
    fn copy_from(&mut self, source: &Self, since: Option<u64>, rewinding: bool) {
        let World {
            meta,
            free,
            entity_ids,
            resets,
            reset_count,
            tick_resets,
            by_id,
            id_room,
            kept,
            stream,
            serial: _,
            version,
            change_tick,
            lives,
            slot_lived,
            life_runs,
            life_tick,
            meta_tick,
            hashes,
            ticks_begun,
            tables,
            by_signature,
            by_component,
            non_empty,
            total_table_columns,
            tables_shape,
            room_tables: _,
            table_room_bytes: _,
            hashed_room_bytes: _,
            rows_per_component,
            component_writes,
            author_releases,
            query_cache: _,
            components,
            scratch: _,
            lists: _,
            deferred: _,
            resources,
            assets,
            templates,
        } = source;
        // Keeps the queue's memory, like the other copies into the world's own.
        self.deferred.clear();
        if !self.components.same(components) {
            // Its tables' ids would name other types than `source`'s.
            self.components.clone_from(components);
            self.tables.clear();
            self.by_signature.clear();
            self.by_component.clear();
            self.non_empty.clear_all();
            self.total_table_columns = 0;
            self.tables_shape = 0;
            self.room_tables.clear_all();
            self.table_room_bytes = 0;
            *self.hashed_room_bytes.get_mut() = 0;
            self.query_cache
                .get_mut()
                .unwrap_or_else(PoisonError::into_inner)
                .clear();
        } else if !self.components.same_hooks(components) {
            // The same types, with other modules' hooks, such as a resource's that a script's
            // first run added: the tables stay.
            self.components.clone_from(components);
        }
        self.components.mods_loaded = components.mods_loaded;
        // If the tables' types match in order, the map of tables by types already equals
        // `source`'s. Copying the map would allocate each key.
        let shaped = if self.tables_shape == *tables_shape
            && (*tables_shape != 0 || (self.tables.is_empty() && tables.is_empty()))
        {
            debug_assert!(
                self.tables
                    .iter()
                    .map(Table::components)
                    .eq(tables.iter().map(Table::components))
            );
            true
        } else if self.tables.len() == tables.len()
            && self
                .tables
                .iter()
                .map(Table::components)
                .eq(tables.iter().map(Table::components))
        {
            self.tables_shape = *tables_shape;
            true
        } else {
            false
        };
        let since = since.filter(|_| shaped);
        // Only a spawn, a return or a departure changes the living IDs and their slots.
        // Both worlds can change after a draw, even by the same number of entities.
        let same_ids = since.is_some_and(|tick| {
            self.life_tick <= tick && *life_tick <= tick && self.id_room == *id_room
        });
        let slots = match since {
            Some(tick) => match (
                self.life_tick.max(self.meta_tick) > tick,
                source.life_tick.max(source.meta_tick) > tick,
            ) {
                (false, false) => SlotChanges::Neither,
                (true, true) => SlotChanges::Both,
                _ => SlotChanges::One,
            },
            None => SlotChanges::Both,
        };
        // The tables, the resources and the entities' records copy beside each other on the job
        // system's threads.
        jobs::join(
            || {
                if let Some(since) = since {
                    copy_stale_tables(
                        &mut self.tables,
                        tables,
                        since,
                        slots,
                        0,
                        &self.non_empty,
                        non_empty,
                    );
                } else if shaped {
                    copy_tables(&mut self.tables, tables, 0, &self.non_empty, non_empty);
                } else {
                    // Cuts away tables made since, and copies each table into its place's memory.
                    self.tables.clone_from(tables);
                    self.by_signature.clone_from(by_signature);
                    self.by_component.clone_from(by_component);
                    self.query_cache
                        .get_mut()
                        .unwrap_or_else(PoisonError::into_inner)
                        .clear();
                }
                if shaped {
                    let mut cursor = DenseCursor::default();
                    while let Some(at) = cursor.next_or(&self.non_empty, non_empty) {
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
                } else {
                    self.tables_shape = *tables_shape;
                    self.total_table_columns = *total_table_columns;
                    self.table_room_bytes = 0;
                    *self.hashed_room_bytes.get_mut() = 0;
                    self.room_tables.clear_all();
                    if !self.tables.is_empty() {
                        self.room_tables.push_empty(self.tables.len() - 1);
                    }
                    for (at, table) in self.tables.iter_mut().enumerate() {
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
                self.non_empty.clone_from(non_empty);
                self.rows_per_component.clone_from(rows_per_component);
                if rewinding {
                    let len = self
                        .component_writes
                        .len()
                        .max(component_writes.len())
                        .max(self.components.len());
                    self.component_writes.resize(len, 0);
                    for (slot, &snap) in self.component_writes.iter_mut().zip(component_writes) {
                        *slot = (*slot).max(snap).wrapping_add(1);
                    }
                    for slot in &mut self.component_writes[component_writes.len()..] {
                        *slot = (*slot).wrapping_add(1);
                    }
                } else {
                    self.component_writes.clone_from(component_writes);
                }
            },
            || {
                jobs::join(
                    || match since {
                        Some(since) => self.resources.copy_stale(resources, since),
                        None => self.resources.clone_from(resources),
                    },
                    || {
                        if slots != SlotChanges::Neither {
                            self.meta.clone_from(meta);
                            self.free.clone_from(free);
                            self.kept.clone_from(kept);
                        }
                        self.resets.clone_from(resets);
                        if !same_ids {
                            self.entity_ids.clone_from(entity_ids);
                            // Copied with `source`'s buckets, so it gets `source`'s room.
                            self.by_id.clone_from(by_id);
                            self.slot_lived.clone_from(slot_lived);
                            self.life_runs.clone_from(life_runs);
                        }
                    },
                )
            },
        );
        self.reset_count = *reset_count;
        self.tick_resets = *tick_resets;
        self.id_room = *id_room;
        self.stream = *stream;
        self.version = *version;
        // The change tick only grows, so the world never marks again a tick that drawing saw. The
        // tables' kept hash keeps by `source`'s ticks, which this doesn't pass.
        self.change_tick.reach(change_tick.now());
        self.lives = *lives;
        self.life_tick = *life_tick;
        self.meta_tick = *meta_tick;
        let hashes = hashes.lock().unwrap_or_else(PoisonError::into_inner);
        (self
            .hashes
            .get_mut()
            .unwrap_or_else(PoisonError::into_inner))
        .clone_from(&hashes);
        // Likewise, so no append joins an edit from before the ticks a rewind runs again.
        self.ticks_begun = self.ticks_begun.max(*ticks_begun);
        self.author_releases = *author_releases;
        self.assets.clone_from(assets);
        if !Arc::ptr_eq(&self.templates, templates) {
            self.templates.clone_from(templates);
        }
    }

    /// Makes the world the copy of `source` that frames draw while ticks change `source`.
    /// Returns the change tick the copy is of, which the next copy into it takes as `drawn`.
    ///
    /// It's [`clone_from`](Clone::clone_from), except:
    ///
    /// - The serial stays `source`'s, so drawing keeps what it kept of `source`.
    /// - With `drawn`, the world is the copy of `source` that returned it, as drawn since. Only
    ///   what differs is copied again: tables' stale rows ([`Stale`](super::table::Stale)), and
    ///   resources changed since in either.
    /// - The copy's change tick moves past `source`'s, so what drawing changes in the copy is
    ///   marked past what was copied.
    /// - Then `source`'s change tick moves 2²⁴ past the copy's, past every tick that drawing the
    ///   copy reaches. So what the ticks mark is past what drawing saw. The copy's tick, not
    ///   `source`'s, because a `source` newer than the copy, such as a scene's new world, counts
    ///   from far behind it.
    #[doc(hidden)]
    pub fn copy_to_draw(&mut self, source: &mut World, drawn: Option<u64>) -> u64 {
        let now = source.change_tick.now();
        self.copy_from(
            source,
            drawn.filter(|_| self.serial == source.serial),
            false,
        );
        self.serial = source.serial;
        self.change_tick.reach(now + 1);
        source
            .change_tick
            .reach(self.change_tick.now() + DRAWN_TICKS);
        now
    }

    /// Takes the world back to `snapshot`, rollback's rerun point or a `step_rewind`'s kept tick.
    ///
    /// `snapshot` was taken since a log last changed the world: peers apply edits only at ticks
    /// that never run again, and `step_rewind` drops its copies at a log's step. This works like
    /// [`clone_from`](Clone::clone_from), except:
    ///
    /// - The serial stays, so the world's logs still undo through it. What's kept by the serial
    ///   expects the world to go back: tables made since are cut, and resources' counts fall.
    /// - The version moves past both worlds' versions, so what's kept by version (drawing's order)
    ///   is found again.
    /// - Every row of every column, and every resource, is marked changed at a tick past both
    ///   worlds' ticks, so what's kept by ticks (drawing's copies) refreshes. The hash's terms are the values' already, so
    ///   the next hash computes only what changes after: `snapshot`'s kept hash is brought up to
    ///   date first, and the marks are taken as hashed.
    #[doc(hidden)]
    pub fn rewind(&mut self, snapshot: &World) {
        let (serial, version) = (self.serial, self.version.max(snapshot.version));
        let prev_slots = self.meta.len();
        let keep_hash = self.has_hashed() || snapshot.has_hashed();
        if keep_hash {
            snapshot.hash();
        }
        self.copy_from(snapshot, None, true);
        self.serial = serial;
        self.version = version + 1;
        self.change_tick.advance();
        let tick = self.change_tick.now();
        let slots = prev_slots.max(self.meta.len());
        if self.slot_lived.len() < slots {
            self.slot_lived.resize(slots, 0);
        }
        self.slot_lived.fill(tick);
        let blocks = slots.div_ceil(super::RUN);
        if self.life_runs.len() < blocks {
            self.life_runs.resize(blocks, 0);
        }
        self.life_runs.fill(tick);
        self.life_tick = tick;
        let mut cursor = DenseCursor::default();
        while let Some(at) = cursor.next_one(&self.non_empty) {
            let table = &mut self.tables[at];
            table.mark_all(tick);
            if keep_hash {
                table.hashed_at(tick);
            }
        }
        self.resources.mark_all(tick);
        // So marks after are past what the hash took as hashed.
        self.change_tick.advance();
    }
}

#[cfg(test)]
mod tests {
    use gg_core::Result;
    use gg_diag::Code;

    use super::*;
    use crate::ecs::Log;
    use crate::ecs::hierarchy::tests::check_links;
    use crate::ecs::id::{check_ids, vacated};
    use crate::ecs::log::tests::random;
    use crate::ecs::ops::tests::{Sealed, fixture};
    use crate::ecs::tests::Rng;
    use crate::reflect::fixtures::{Everything, everything, same_snapshots, snapshot};
    use crate::{Entity, Parent, Transform};
    use gg_renderer::Sprite;

    /// A type no entity has until a snapshot is taken, so its table is made after the snapshot.
    #[derive(Clone, Copy, crate::Component)]
    struct Marked;

    /// A type registered only after a snapshot is taken.
    #[derive(Clone, Copy, crate::Component)]
    struct Late;

    /// Panics unless `world` equals `twin` in everything except serial and scratch.
    ///
    /// It compares slots (free ones in order), tables and rows, IDs, values, opaque parts,
    /// hierarchy, interpolation resets, IDs kept for vacant slots, the ID stream, and component
    /// types.
    fn assert_same(world: &World, twin: &World, case: &str) {
        for world in [world, twin] {
            check_ids(world);
            check_links(world);
            #[cfg(debug_assertions)]
            world.assert_query_index_consistent();
        }
        assert_eq!(world.meta, twin.meta, "{case}: the slots");
        assert_eq!(world.free, twin.free, "{case}: the free slots");
        assert_eq!(world.entity_ids, twin.entity_ids, "{case}: the IDs");
        assert_eq!(world.resets, twin.resets, "{case}: the resets");
        assert_eq!(
            world.reset_count, twin.reset_count,
            "{case}: the resets' count"
        );
        for &id in world.entity_ids.iter().flatten() {
            assert_eq!(world.entity(id), twin.entity(id), "{case}: {id}");
        }
        assert_eq!(world.by_id.len(), twin.by_id.len(), "{case}: the IDs found");
        assert_eq!(world.kept, twin.kept, "{case}: the IDs kept");
        assert_eq!(world.stream, twin.stream, "{case}: the stream");
        assert_eq!(world.version, twin.version, "{case}: the version");
        assert_eq!(world.tables.len(), twin.tables.len(), "{case}: the tables");
        for (index, (table, other)) in world.tables.iter().zip(&twin.tables).enumerate() {
            assert_eq!(
                table.components(),
                other.components(),
                "{case}: table {index}'s types"
            );
            assert_eq!(
                table.entities(),
                other.entities(),
                "{case}: table {index}'s rows"
            );
            for world in [world, twin] {
                let found = world.by_signature.get(table.components());
                assert_eq!(
                    found,
                    Some(&(index as u32)),
                    "{case}: table {index} by its types"
                );
            }
        }
        let found = (world.by_signature.len(), twin.by_signature.len());
        assert_eq!(
            found,
            (world.tables.len(), twin.tables.len()),
            "{case}: tables by types"
        );
        assert!(
            same_snapshots(&snapshot(world), &snapshot(twin)),
            "{case}: the values"
        );
        assert_eq!(world.hash(), twin.hash(), "{case}: the hash");
        // What reflection doesn't read.
        for entity in world.entities(None).expect("every entity") {
            let texture = |world: &World| world.get::<Sprite>(entity).map(|sprite| sprite.texture);
            assert_eq!(texture(world), texture(twin), "{case}: {entity}'s texture");
            let handle = |world: &World| {
                world
                    .get::<Everything>(entity)
                    .map(|all| all.handle.clone())
            };
            assert_eq!(handle(world), handle(twin), "{case}: {entity}'s handle");
            let sealed = |world: &World| world.get::<Sealed>(entity).cloned();
            assert_eq!(sealed(world), sealed(twin), "{case}: {entity} sealed");
        }
        let types = world.component_types();
        assert!(
            types.eq(twin.component_types()),
            "{case}: the component types"
        );
        let described = world.types().iter().map(|(_, info)| &info.name);
        let theirs = twin.types().iter().map(|(_, info)| &info.name);
        assert!(described.eq(theirs), "{case}: the types described");
    }

    /// What refused a step, if anything did.
    fn refused<T>(result: Result<T>) -> Option<Code> {
        result.err().map(|error| error.code())
    }

    /// Takes a random step in `world`.
    ///
    /// The step is mostly an operation through `log`. Sometimes it is an undo, a redo, a spawn, a
    /// despawn (frees slots to the free list's top), or a root saved and reloaded or placed as a
    /// prefab. Equal worlds and `rng`s step alike and are refused alike.
    fn wander(world: &mut World, log: &mut Log, rng: &mut Rng, step: usize) -> Option<Code> {
        let living: Vec<Entity> = world.entities(None).expect("every entity").collect();
        match rng.below(16) {
            0 => refused(log.undo(world)),
            1 => refused(log.redo(world)),
            2 => {
                world.spawn((Transform::IDENTITY, Sprite::default()));
                None
            }
            3 if !living.is_empty() => refused(world.despawn(living[rng.below(living.len())])),
            4 => {
                let roots: Vec<Entity> = living
                    .into_iter()
                    .filter(|&entity| world.get::<Parent>(entity).is_none())
                    .collect();
                if roots.is_empty() {
                    return None;
                }
                let root = roots[rng.below(roots.len())];
                let text = match world.save_scene(&[root]) {
                    Ok(text) => text,
                    Err(error) => return Some(error.code()),
                };
                if rng.below(2) == 0 {
                    world.despawn(root).expect("alive");
                    refused(world.load_scene(&text))
                } else {
                    refused(world.place_prefab(&text, None))
                }
            }
            _ => {
                let operation = random(world, rng, step);
                refused(log.apply(world, operation))
            }
        }
    }

    /// A world and its log, and a twin and its log, taking the same steps.
    struct Twins {
        x: World,
        x_log: Log,
        twin: World,
        twin_log: Log,
    }

    impl Twins {
        /// Takes the same random step in both worlds.
        fn step(&mut self, rng: &mut Rng, step: usize) {
            let mut same = Rng(rng.0);
            let ours = wander(&mut self.x, &mut self.x_log, rng, step);
            let theirs = wander(&mut self.twin, &mut self.twin_log, &mut same, step);
            assert_eq!(ours, theirs, "step {step}");
        }

        /// Does `change` to both worlds.
        fn both(&mut self, change: impl Fn(&mut World)) {
            change(&mut self.x);
            change(&mut self.twin);
        }
    }

    /// A drawn copy copies again only what changed since it was taken, in the world or in the
    /// copy, and ends up as a whole copy would.
    #[test]
    fn a_drawn_copy_copies_only_what_changed() {
        use crate::WorldInternal;
        use crate::allocations::counted;

        #[derive(Clone, Debug, PartialEq, crate::Component)]
        struct Named(String);
        #[derive(Clone, Copy, Debug, PartialEq, crate::Component)]
        struct Count(u32);

        let check = |world: &World, copy: &World, case: &str| {
            assert_same(world, copy, case);
            let resource = |world: &World| world.resource::<Vec<u32>>().cloned();
            assert_eq!(resource(world), resource(copy), "{case}: the resource");
            let rows = |world: &World| {
                let rows = world.query::<(Entity, &Named, &Count)>();
                rows.map(|(entity, named, count)| (entity, named.clone(), *count))
                    .collect::<Vec<_>>()
            };
            assert_eq!(rows(world), rows(copy), "{case}: the rows");
        };
        let mut world = World::default();
        let spawned = (0..40).map(|i| world.spawn((Named(format!("entity {i}")), Count(i))));
        let spawned: Vec<Entity> = spawned.collect();
        world.insert_resource(vec![1u32, 2, 3]);
        let mut copy = World::default();
        let mut drawn = copy.copy_to_draw(&mut world, None);
        check(&world, &copy, "the first copy");
        world.advance();
        for &entity in &spawned[..10] {
            world.get_mut::<Count>(entity).expect("alive").0 += 100;
        }
        let allocations;
        (allocations, drawn) = counted(|| copy.copy_to_draw(&mut world, Some(drawn)));
        assert_eq!(allocations, 0, "a copy of counts copies no names");
        check(&world, &copy, "counts changed");
        world.advance();
        (world.get_mut::<Named>(spawned[20]).expect("alive").0).push_str(", renamed");
        world.despawn(spawned[3]).expect("alive");
        world.despawn(spawned[5]).expect("alive");
        world.spawn((Named("new".to_owned()), Count(7)));
        world.resource_mut::<Vec<u32>>().expect("inserted").push(4);
        copy.get_mut::<Named>(spawned[30]).expect("alive").0.clear();
        drawn = copy.copy_to_draw(&mut world, Some(drawn));
        check(
            &world,
            &copy,
            "rows changed, left and joined, and the copy changed",
        );
        copy.resource_mut::<Vec<u32>>().expect("copied").clear();
        drawn = copy.copy_to_draw(&mut world, Some(drawn));
        check(&world, &copy, "the copy's resource changed");
        let snapshot = world.clone();
        world.resource_mut::<Vec<u32>>().expect("inserted").push(5);
        world.get_mut::<Named>(spawned[0]).expect("alive").0.clear();
        drawn = copy.copy_to_draw(&mut world, Some(drawn));
        world.rewind(&snapshot);
        copy.copy_to_draw(&mut world, Some(drawn));
        check(&world, &copy, "a rewind");
    }

    #[test]
    fn matching_removal_counts_can_leave_different_entities_in_a_row() -> Result<()> {
        let mut world = World::seeded(1);
        let [a, b, c] = [1., 2., 3.].map(|x| world.spawn(Transform::from_xy(x, 0.)));
        let mut copy = World::default();
        let drawn = copy.copy_to_draw(&mut world, None);
        let snapshot = world.clone();
        copy.despawn(a)?;
        world.despawn(b)?;
        assert_eq!(world.version(), copy.version());
        let drawn = copy.copy_to_draw(&mut world, Some(drawn));
        assert_eq!(copy.get::<Transform>(a), world.get::<Transform>(a));
        assert_eq!(copy.get::<Transform>(c), world.get::<Transform>(c));
        assert_same(&world, &copy, "different rows removed");
        world.rewind(&snapshot);
        let drawn = copy.copy_to_draw(&mut world, Some(drawn));
        assert_same(&world, &copy, "rewound slots");
        let mut replacement = World::seeded(2);
        replacement.spawn_batch([Transform::IDENTITY; 3]);
        copy.copy_to_draw(&mut replacement, Some(drawn));
        assert_same(&replacement, &copy, "new world with the same tables");
        Ok(())
    }

    #[test]
    fn drawing_refreshes_changed_slots_even_when_nothing_spawns_or_dies() -> Result<()> {
        let mut world = World::default();
        let [a, b, child, gone] = [(); 4].map(|()| world.spawn(()));
        world.set_parent(child, Some(a))?;
        world.insert(a, Marked)?;
        let mut log = Log::default();
        let entity = world.id(gone).expect("alive");
        log.apply(&mut world, crate::ecs::Operation::Delete { entity })?;
        let mut copy = World::default();
        let mut drawn = copy.copy_to_draw(&mut world, None);
        let mut check = |world: &mut World, copy: &mut World, case| {
            drawn = copy.copy_to_draw(world, Some(drawn));
            assert_same(world, copy, case);
        };
        log.clear(&mut world);
        check(&mut world, &mut copy, "vacant slot freed");
        copy.set_parent(child, Some(b))?;
        check(&mut world, &mut copy, "drawing changed links");
        world.insert(b, Marked)?;
        check(&mut world, &mut copy, "moved to another existing table");
        world.reset_interpolation(child)?;
        copy.reset_interpolation(b)?;
        check(&mut world, &mut copy, "equal reset counts, different slots");
        Ok(())
    }

    /// A drawn copy may be of a world newer than itself, as a scene's new world is, whose change
    /// ticks count from far behind the copy's. What joins that world after the first copy is still
    /// placed when the copy is next drawn.
    #[test]
    fn a_drawn_copy_of_a_newer_world_places_what_joins_it() {
        use crate::placed::Placements;
        use crate::{Transform, WorldInternal};

        // The copy has drawn a long run, so its ticks are far past a new world's.
        let (mut old, mut copy) = (World::default(), World::default());
        let mut drawn = copy.copy_to_draw(&mut old, None);
        for _ in 0..4 {
            drawn = copy.copy_to_draw(&mut old, Some(drawn));
        }
        let mut world = World::default();
        let pile = world.spawn((Transform::default(),));
        let mut placed = Placements::default();
        let drawn = copy.copy_to_draw(&mut world, None);
        placed.place(&copy, None);
        world.advance();
        let label = world.spawn((Transform::default(),));
        world.set_parent(label, Some(pile)).expect("no cycle");
        copy.copy_to_draw(&mut world, Some(drawn));
        placed.place(&copy, None);
        assert!(placed.kept(&copy, label).is_some(), "what joined is placed");
    }

    /// Two worlds take the same random steps, and one of them snapshots and restores each round.
    ///
    /// Each round, the one world snapshots, goes on alone, then restores. Going on alone means
    /// edits, loads, prefabs, a log cleared, a table made, and every other round a type
    /// registered. After the restore, the world equals the other field by field, refuses its
    /// log's entries, and then steps like the other.
    #[test]
    fn a_restored_snapshot_matches_the_world_it_was_taken_from() {
        let mut worlds = Twins {
            x: fixture().world,
            x_log: Log::default(),
            twin: fixture().world,
            twin_log: Log::default(),
        };
        let mut rng = Rng(5);
        for step in 0..300 {
            worlds.step(&mut rng, step);
        }
        worlds.both(|world| world.register::<Marked>().expect("registered"));
        // Adds interpolation resets, so the snapshots' copies of them show.
        worlds.both(|world| {
            let some: Vec<Entity> = world.query::<Entity>().step_by(3).collect();
            for entity in some {
                world.reset_interpolation(entity).expect("alive");
            }
        });
        assert_same(&worlds.x, &worlds.twin, "in step");
        let mut snap = worlds.x.clone();
        // The rounds must have some slots the snapshots kept and some log entries the restored
        // world refused.
        let (mut kept, mut refused) = (0, 0);
        for round in 0..4 {
            let step = 1000 * (round + 1);
            match round {
                // Taken into a kept snapshot: over one that held a smaller world, then a larger.
                2 => {
                    worlds.both(|world| {
                        for _ in 0..40 {
                            world.spawn((Transform::IDENTITY, Sprite::default()));
                        }
                    });
                    snap.clone_from(&worlds.x);
                }
                3 => {
                    worlds.both(|world| {
                        let living: Vec<Entity> = world.entities(None).expect("all").collect();
                        for entity in living.into_iter().step_by(2) {
                            if world.contains(entity) {
                                world.despawn(entity).expect("alive");
                            }
                        }
                    });
                    snap.clone_from(&worlds.x);
                }
                0 => {}
                _ => snap.clone_from(&worlds.x),
            }
            assert_same(&snap, &worlds.twin, &format!("round {round}'s snapshot"));
            assert_ne!(snap.serial, worlds.x.serial, "round {round}");
            kept += vacated(&snap);
            let x = &mut worlds.x;
            for at in 0..50 {
                wander(x, &mut worlds.x_log, &mut rng, step + at);
                if at == 25 {
                    worlds.x_log.clear(x);
                    x.spawn((Transform::IDENTITY, Marked));
                    if round % 2 == 1 {
                        x.spawn(Late);
                    }
                }
            }
            assert!(
                x.tables.len() > snap.tables.len(),
                "round {round}: a table made since"
            );
            match round {
                1 => worlds.x = snap.clone(),
                2 => {
                    // Restored twice from the one snapshot.
                    x.clone_from(&snap);
                    for at in 50..60 {
                        wander(x, &mut worlds.x_log, &mut rng, step + at);
                    }
                    x.clone_from(&snap);
                }
                _ => x.clone_from(&snap),
            }
            let case = format!("round {round}, restored");
            assert_same(&worlds.x, &worlds.twin, &case);
            let serials = [worlds.twin.serial, snap.serial];
            assert!(!serials.contains(&worlds.x.serial), "{case}");
            assert_eq!(vacated(&worlds.x), vacated(&worlds.twin), "{case}");
            // The restored world's log belongs to another world, so it is refused whole.
            let x = &mut worlds.x;
            while worlds.x_log.undoable().is_some() {
                let error = worlds.x_log.undo(x).expect_err("another world's");
                assert_eq!(error.code(), "ops.other_world", "{case}");
                refused += 1;
            }
            while worlds.x_log.redoable().is_some() {
                let error = worlds.x_log.redo(x).expect_err("another world's");
                assert_eq!(error.code(), "ops.other_world", "{case}");
                refused += 1;
            }
            worlds.x_log.clear(x);
            assert_same(&worlds.x, &worlds.twin, &format!("{case}, its log refused"));
            // The twin's log is dropped uncleared, so the slots it keeps stay vacant. The
            // restored world's kept slots stay vacant for good too.
            worlds.x_log = Log::default();
            worlds.twin_log = Log::default();
            for at in 100..200 {
                worlds.step(&mut rng, step + at);
                assert_same(
                    &worlds.x,
                    &worlds.twin,
                    &format!("{case}, step {}", step + at),
                );
            }
        }
        assert!(
            kept > 0 && refused > 0,
            "{kept} slots kept, {refused} entries refused"
        );
    }

    /// A world rewound to its snapshot holds the snapshot's content and keeps its serial.
    ///
    /// The world takes steps outside any log, like ticks do, before the rewind. After it, the
    /// world's version is past both worlds' versions. Its log undoes and redoes through it like
    /// the twin's log does through the twin. The twin never went on.
    #[test]
    fn a_world_rewound_is_the_same_world_which_its_log_undoes_as_before() {
        let mut worlds = Twins {
            x: fixture().world,
            x_log: Log::default(),
            twin: fixture().world,
            twin_log: Log::default(),
        };
        let mut rng = Rng(9);
        for step in 0..300 {
            worlds.step(&mut rng, step);
        }
        let (serial, snap) = (worlds.x.serial, worlds.x.clone());
        let x = &mut worlds.x;
        for _ in 0..20 {
            x.spawn((Transform::IDENTITY, Sprite::default()));
        }
        let living: Vec<Entity> = x.entities(None).expect("every entity").collect();
        for entity in living.into_iter().step_by(3) {
            if x.contains(entity) {
                x.despawn(entity).expect("alive");
            }
        }
        let version = x.version;
        x.rewind(&snap);
        assert_eq!(x.serial, serial);
        assert!(x.version > version.max(snap.version));
        let same = |x: &World, twin: &World, case: &str| {
            assert_eq!(x.hash(), twin.hash(), "{case}");
            assert!(same_snapshots(&snapshot(x), &snapshot(twin)), "{case}");
            assert_eq!(vacated(x), vacated(twin), "{case}");
        };
        same(&worlds.x, &worlds.twin, "rewound");
        let mut undone = 0;
        for step in 0..300 {
            let undo = step % 3 != 2;
            let go = |world: &mut World, log: &mut Log| {
                refused(if undo {
                    log.undo(world)
                } else {
                    log.redo(world)
                })
            };
            let ours = go(&mut worlds.x, &mut worlds.x_log);
            let theirs = go(&mut worlds.twin, &mut worlds.twin_log);
            assert_eq!(ours, theirs, "step {step}");
            undone += usize::from(undo && ours.is_none());
            same(&worlds.x, &worlds.twin, &format!("step {step}"));
        }
        assert!(undone > 0, "the log held edits to undo");
    }

    /// A world of the same types registered in another order, so its ids name other types.
    ///
    /// It has its own tables and slots.
    fn reversed() -> World {
        let mut world = World::seeded(7);
        let registered = [
            world.register::<Sealed>(),
            world.register::<Everything>(),
            world.register::<Sprite>(),
            world.register::<Transform>(),
        ];
        registered
            .into_iter()
            .for_each(|done| done.expect("registered"));
        // Its first table has the ids of the fixture's first table, but they name other types.
        for count in 0..20 {
            world.spawn(Sealed(count));
        }
        world.spawn((Transform::IDENTITY, Sprite::default()));
        world
    }

    /// A world of the fixture's types in the fixture's order, so ids match.
    ///
    /// Its tables are made in another order, so some tables' types differ from the fixture's in
    /// their places.
    fn reordered() -> World {
        let mut world = World::seeded(9);
        let registered = [
            world.register::<Transform>(),
            world.register::<Sprite>(),
            world.register::<Everything>(),
            world.register::<Sealed>(),
        ];
        registered
            .into_iter()
            .for_each(|done| done.expect("registered"));
        world.spawn(Sealed(1));
        world.spawn((Transform::IDENTITY, Sprite::default()));
        world.spawn(everything());
        world
    }

    /// A snapshot works across worlds of other types.
    ///
    /// Restoring a snapshot over a world of other types yields the source's world. So does
    /// snapshotting such a world into a kept one. The result then steps like the source. The same
    /// holds for a world of the same types with tables made in another order (another branch
    /// from the snapshot).
    #[test]
    fn a_snapshot_restores_into_a_world_of_other_types() {
        let x = fixture().world;
        let mut over = reordered();
        assert!(over.components.same(&x.components), "the fixture's types");
        over.clone_from(&x);
        assert_same(&over, &x, "restored over other tables");
        let mut kept = x.clone();
        let from = reordered();
        kept.clone_from(&from);
        assert_same(&kept, &from, "taken over other tables");
        // Snapshots on two branches from one world, each making other tables in one place.
        let mut x = fixture().world;
        let before = x.clone();
        x.spawn((Sprite::default(), Sealed(1)));
        let mut kept = x.clone();
        x.clone_from(&before);
        x.spawn((Transform::IDENTITY, Sealed(2)));
        kept.clone_from(&x);
        assert_same(&kept, &x, "taken over another branch");
        for world in [&mut kept, &mut x] {
            world.spawn((Sprite::default(), Sealed(3)));
        }
        assert_same(&kept, &x, "a step after the snapshot over another branch");
        let mut x = fixture().world;
        let mut over = reversed();
        over.clone_from(&x);
        assert_same(&over, &x, "restored over other types");
        let mut kept = x.clone();
        let mut from = reversed();
        kept.clone_from(&from);
        assert_same(&kept, &from, "taken over other types");
        for world in [&mut over, &mut x, &mut kept, &mut from] {
            world.spawn((Transform::IDENTITY, Sprite::default()));
            world.spawn(Marked);
        }
        assert_same(&over, &x, "a step after the restore");
        assert_same(&kept, &from, "a step after the snapshot");
        // One without tables over one with them: none found.
        let mut empty = World::seeded(1);
        let mut over = reversed();
        over.clone_from(&empty);
        assert_same(&over, &empty, "restored from a world without tables");
        for world in [&mut over, &mut empty] {
            world.spawn(Transform::IDENTITY);
        }
        assert_same(&over, &empty, "a step after the restore without tables");
    }

    /// Returns `world`'s buffers' addresses and sizes.
    ///
    /// A same-shape snapshot or restore leaves them unchanged.
    fn held(world: &World) -> Vec<(usize, usize)> {
        let mut held = vec![
            (world.meta.as_ptr().addr(), world.meta.capacity()),
            (world.free.as_ptr().addr(), world.free.capacity()),
            (
                world.entity_ids.as_ptr().addr(),
                world.entity_ids.capacity(),
            ),
            (world.resets.as_ptr().addr(), world.resets.capacity()),
            (0, world.by_id.capacity()),
            (0, world.kept.capacity()),
        ];
        let transform = world.component::<Transform>().expect("registered");
        for table in &world.tables {
            held.push((table.entities().as_ptr().addr(), table.capacity()));
            if let Some(column) = table.column::<Transform>(transform) {
                held.push((column.as_ptr().addr(), column.len()));
            }
        }
        // In the map's own order. A copy that keeps the map keeps this order.
        let keys = world.by_signature.keys();
        held.extend(keys.map(|key| (key.as_ptr().addr(), key.len())));
        held
    }

    /// While only values change, snapshotting again and restoring reuse each world's memory.
    #[test]
    fn taking_and_restoring_again_keep_their_memory() {
        let mut x = fixture();
        x.world.despawn(x.g).expect("alive");
        let mut snap = x.world.clone();
        let moved = |world: &mut World| {
            let all = world.query_mut::<&mut Transform>();
            all.for_each(|transform| transform.translation.x += 1.0);
        };
        moved(&mut x.world);
        let before = held(&snap);
        snap.clone_from(&x.world);
        assert_eq!(held(&snap), before, "taken again");
        let before = held(&x.world);
        moved(&mut x.world);
        x.world.clone_from(&snap);
        assert_eq!(held(&x.world), before, "restored");
        let transform = x.world.get::<Transform>(x.r).expect("a transform");
        assert_eq!(transform.translation.x, 1.0);
    }
}
