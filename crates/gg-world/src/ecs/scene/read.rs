//! The reader: one typed `ron` parse of a scene's text, driven by seeds from reflection's
//! descriptions.
//!
//! It never uses `ron`'s own values, which can't tell a struct from a map or an `f32` from an
//! `f64`. It streams components directly into one typed column per component type in [`Staging`],
//! checking everything a load could refuse before anything in the world changes. To locate a
//! refusal, the parse numbers each key and value it enters. It then parses again and stops as it
//! enters the refused one, with `ron`'s cursor at its first character.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::Arc;

use gg_core::math::{DVec3, Quat, Vec2, Vec3, Vec4};
use gg_core::{Error, Result};
use gg_diag::About;
use ron::Options;
use ron::de::SpannedError;
use ron::extensions::Extensions;
use ron::value::RawValue;
use serde::Deserialize as _;
use serde::de::{
    self, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
};

#[cfg(feature = "dev")]
use super::Cut;
use super::template::{Expanding, Template};
#[cfg(feature = "dev")]
use super::write::push_name;
use super::{MAX_DEPTH, NO_HINTS, SceneName};
use crate::codes;
use crate::ecs::by_name::about;
use crate::ecs::file::whole;
use crate::ecs::hasher::Keyed;
use crate::ecs::id::Named;
use crate::ecs::table::{AnyColumn, ComponentId, Components as WorldComponents, Row, Table};
use crate::ecs::{Entity, EntityId, MAX_HIERARCHY_DEPTH, Parent, World};
use crate::reflect::{self, Field, ListTarget, Meta, Reflect, Shape, Type, Types, Value, Variant};
use crate::registry::{Asset, AssetRefs};
use crate::{Component, Font, Model, ModelNode, Prefab, PrefabRoot, Transform};
use gg_renderer::Texture;

/// A parsed scene before commit: columnar component staging and entities in first-named order.
pub(super) struct ParsedScene {
    pub(super) staging: Staging,
    pub(super) entities: Vec<Loaded>,
    /// For entities spawned by an expanded multi-entity prefab instance: `(spawner_idx, local_id)`.
    pub(super) spawned: HashMap<u32, (usize, EntityId)>,
    /// Maximum parent-edge depth within this parsed scene (`0` for roots only).
    pub(super) max_depth: u32,
}

/// Columnar staging for a scene's components: one typed column per [`ComponentId`], plus a flat
/// arena of entity-component placements.
#[derive(Default)]
pub(super) struct Staging {
    /// Indexed by `ComponentId.0 as usize`.
    columns: Vec<Option<StagingColumn>>,
    /// Every staged `(entity, component)` placement in the scene (`16` bytes each).
    pub(super) entries: Vec<StagedEntry>,
    /// Per-entity contiguous slices (`Loaded.entries_start..entries_start + entries_len`) into
    /// `entries`, sorted by `ComponentId` once `resolve` finishes.
    pub(super) entity_entries: Vec<u32>,
    /// Item index per entry during `parse`/`resolve`; cleared once `resolve` finishes.
    items: Vec<u32>,
    /// Cold side-maps for >64-field structs and deferred opaque errors; cleared after `resolve`.
    wide_masks: HashMap<u32, Box<[u64]>>,
    unmakeable: HashMap<u32, Error>,
}

struct StagingColumn {
    column: Box<dyn AnyColumn>,
    /// Index in `Staging::entries` currently occupying each row of `column`.
    owners: Vec<u32>,
}

/// One component placement in [`Staging`] (`16` bytes).
pub(super) struct StagedEntry {
    given: u64,
    pub(super) component: ComponentId,
    pub(super) row: u32,
}

/// Bitset of fields explicitly given in RON: inline up to 64 fields, heap-allocated above 64.
enum FieldMask {
    Inline(u64),
    Heap(Box<[u64]>),
}

impl FieldMask {
    fn new(len: usize) -> Self {
        if len <= 64 {
            Self::Inline(0)
        } else {
            Self::Heap(vec![0u64; len.div_ceil(64)].into_boxed_slice())
        }
    }

    fn get(&self, index: usize) -> bool {
        match self {
            Self::Inline(bits) => index < 64 && (*bits >> index) & 1 != 0,
            Self::Heap(words) => (words[index / 64] >> (index % 64)) & 1 != 0,
        }
    }

    /// Marks `index` as given and returns whether it was already set.
    fn set(&mut self, index: usize) -> bool {
        match self {
            Self::Inline(bits) => {
                let mask = 1u64 << index;
                let was = (*bits & mask) != 0;
                *bits |= mask;
                was
            }
            Self::Heap(words) => {
                let word = &mut words[index / 64];
                let mask = 1u64 << (index % 64);
                let was = (*word & mask) != 0;
                *word |= mask;
                was
            }
        }
    }
}

impl Staging {
    pub(super) fn entity_slice(&self, entity: &Loaded) -> &[u32] {
        let start = entity.entries_start as usize;
        &self.entity_entries[start..start + entity.entries_len as usize]
    }

    fn ensure_column(
        &mut self,
        component: ComponentId,
        components: &WorldComponents,
    ) -> &mut StagingColumn {
        let idx = component.0 as usize;
        if self.columns.len() <= idx {
            self.columns.resize_with(idx + 1, || None);
        }
        self.columns[idx].get_or_insert_with(|| StagingColumn {
            column: components.new_column(component),
            owners: Vec::new(),
        })
    }

    fn push_placeholder_row(
        &mut self,
        component: ComponentId,
        components: &WorldComponents,
    ) -> (u32, Option<Error>) {
        let sc = self.ensure_column(component, components);
        match sc.column.push_placeholder() {
            Ok(row) => (
                u32::try_from(row).expect("fewer than 2^32 rows per component"),
                None,
            ),
            Err(error) => (u32::MAX, Some(error)),
        }
    }

    fn column(&self, component: ComponentId) -> &dyn AnyColumn {
        &*self.columns[component.0 as usize]
            .as_ref()
            .expect("staged column exists")
            .column
    }

    fn column_mut(&mut self, component: ComponentId) -> &mut dyn AnyColumn {
        &mut *self.columns[component.0 as usize]
            .as_mut()
            .expect("staged column exists")
            .column
    }

    fn push_entry(
        &mut self,
        component: ComponentId,
        row: u32,
        item: u32,
        given: FieldMask,
        unmakeable: Option<Error>,
    ) -> u32 {
        let entry_idx =
            u32::try_from(self.entries.len()).expect("fewer than 2^32 staged components");
        let inline = match given {
            FieldMask::Inline(bits) => bits,
            FieldMask::Heap(words) => {
                self.wide_masks.insert(entry_idx, words);
                0
            }
        };
        if let Some(err) = unmakeable {
            self.unmakeable.insert(entry_idx, err);
        }
        self.entries.push(StagedEntry {
            given: inline,
            component,
            row,
        });
        self.items.push(item);
        entry_idx
    }

    fn field_given(&self, entry_idx: usize, field_index: usize) -> bool {
        if !self.wide_masks.is_empty()
            && let Some(words) = self.wide_masks.get(&(entry_idx as u32))
        {
            (words[field_index / 64] >> (field_index % 64)) & 1 != 0
        } else {
            field_index < 64 && (self.entries[entry_idx].given >> field_index) & 1 != 0
        }
    }

    fn push_copied(
        &mut self,
        components: &WorldComponents,
        component: ComponentId,
        from: &dyn AnyColumn,
        from_row: usize,
        item: u32,
    ) -> u32 {
        let sc = self.ensure_column(component, components);
        let row = u32::try_from(sc.column.len()).expect("fewer than 2^32 rows per component");
        sc.column.push_copy(from, from_row);
        self.push_entry(component, row, item, FieldMask::Inline(0), None)
    }

    fn push_typed<T: Component>(
        &mut self,
        components: &WorldComponents,
        component: ComponentId,
        value: T,
        item: u32,
    ) -> u32 {
        let sc = self.ensure_column(component, components);
        let vec = sc.column.vec_mut::<T>();
        let row = u32::try_from(vec.len()).expect("fewer than 2^32 rows per component");
        vec.push(value);
        self.push_entry(component, row, item, FieldMask::Inline(0), None)
    }

    /// Populates `StagingColumn::owners` lazily only for columns that move individual rows rather
    /// than direct-swapping in `World::commit`.
    fn ensure_owners(&mut self, component: ComponentId) {
        let sc = self.columns[component.0 as usize]
            .as_mut()
            .expect("staged column exists");
        if sc.owners.len() == sc.column.len() {
            return;
        }
        sc.owners.resize(sc.column.len(), 0);
        for (e_idx, entry) in self.entries.iter().enumerate() {
            if entry.component == component && (entry.row as usize) < sc.owners.len() {
                sc.owners[entry.row as usize] = e_idx as u32;
            }
        }
    }

    pub(super) fn column_len(&self, component: ComponentId) -> usize {
        self.columns
            .get(component.0 as usize)
            .and_then(Option::as_ref)
            .map_or(0, |sc| sc.column.len())
    }

    pub(super) fn iter_columns(&self) -> impl Iterator<Item = (ComponentId, &dyn AnyColumn)> {
        self.columns
            .iter()
            .enumerate()
            .filter_map(|(id, sc)| sc.as_ref().map(|sc| (ComponentId(id as u32), &*sc.column)))
    }

    /// Swaps a completed homogeneous column directly into `into` at `position` without copying.
    pub(super) fn swap_column_into_table(
        &mut self,
        component: ComponentId,
        into: &mut Table,
        position: usize,
    ) {
        let sc = self.columns[component.0 as usize]
            .as_mut()
            .expect("staged column exists");
        let len = sc.column.len();
        sc.column.shrink_to(len);
        sc.owners = Vec::new();
        into.replace_column(position, &mut sc.column);
    }

    /// Releases parse-only side tables and excess column capacity once `resolve` completes.
    fn finish_resolve(&mut self) {
        self.items = Vec::new();
        self.wide_masks = HashMap::new();
        self.unmakeable = HashMap::new();
        for sc in self.columns.iter_mut().flatten() {
            let len = sc.column.len();
            sc.column.shrink_to(len);
            sc.owners.shrink_to_fit();
        }
        self.entries.shrink_to_fit();
        self.entity_entries.shrink_to_fit();
    }

    fn retarget_entry(&mut self, entry_idx: u32, each: &mut dyn FnMut(&mut Entity)) {
        let entry = &self.entries[entry_idx as usize];
        let (component, row) = (entry.component, entry.row as usize);
        self.column_mut(component).entities_mut(row, each);
    }

    /// Retargets every entity handle across all staged columns.
    pub(super) fn retarget_all(&mut self, each: &mut dyn FnMut(&mut Entity)) {
        for sc in self.columns.iter_mut().flatten() {
            for row in 0..sc.column.len() {
                sc.column.entities_mut(row, each);
            }
        }
    }

    /// Moves `entry_idx`'s row onto `into` at `position`, updating the swapped owner's row index.
    pub(super) fn move_entry_into_table(
        &mut self,
        entry_idx: u32,
        into: &mut Table,
        position: usize,
    ) {
        let component = self.entries[entry_idx as usize].component;
        self.ensure_owners(component);
        let row = self.entries[entry_idx as usize].row as usize;
        let sc = self.columns[component.0 as usize]
            .as_mut()
            .expect("staged column exists");
        into.push_from_row(position, &mut *sc.column, row);
        sc.owners.swap_remove(row);
        if let Some(&moved) = sc.owners.get(row) {
            self.entries[moved as usize].row = row as u32;
        }
    }

    /// Extracts an entity's components into one-row columns for [`super::Template`], skipping
    /// `skip_component`.
    pub(super) fn take_entity_row(
        &mut self,
        entity: &Loaded,
        skip_component: Option<ComponentId>,
        components: &WorldComponents,
    ) -> Row {
        let start = entity.entries_start as usize;
        let end = start + entity.entries_len as usize;
        let mut out = Vec::with_capacity(end - start);
        for pos in start..end {
            let entry_idx = self.entity_entries[pos];
            let component = self.entries[entry_idx as usize].component;
            if Some(component) == skip_component {
                continue;
            }
            self.ensure_owners(component);
            let row = self.entries[entry_idx as usize].row as usize;
            let mut one = components.new_column(component);
            let sc = self.columns[component.0 as usize]
                .as_mut()
                .expect("staged column exists");
            sc.column.move_row(row, &mut *one);
            sc.owners.swap_remove(row);
            if let Some(&moved) = sc.owners.get(row) {
                self.entries[moved as usize].row = row as u32;
            }
            out.push((component, one));
        }
        out
    }

    /// Inserts `Parent(parent_entity)` into any root entity (`entity.parent_index().is_none()`)
    /// before `World::commit` resolves archetype signatures.
    pub(super) fn add_parent_to_roots(
        &mut self,
        components: &WorldComponents,
        parent_id: ComponentId,
        parent_entity: Entity,
        entities: &mut [Loaded],
    ) {
        if !entities.iter().any(|e| e.parent_index().is_none()) {
            return;
        }
        let mut rebuilt = Vec::with_capacity(self.entity_entries.len() + 1);
        for entity in entities.iter_mut() {
            let old_start = entity.entries_start as usize;
            let old_end = old_start + entity.entries_len as usize;
            let new_start = rebuilt.len() as u32;
            if entity.parent_index().is_none() {
                let mut inserted = false;
                for i in old_start..old_end {
                    let e_idx = self.entity_entries[i];
                    if !inserted && self.entries[e_idx as usize].component > parent_id {
                        let p_idx =
                            self.push_typed(components, parent_id, Parent(parent_entity), 0);
                        rebuilt.push(p_idx);
                        inserted = true;
                    }
                    rebuilt.push(e_idx);
                }
                if !inserted {
                    let p_idx = self.push_typed(components, parent_id, Parent(parent_entity), 0);
                    rebuilt.push(p_idx);
                }
            } else {
                rebuilt.extend_from_slice(&self.entity_entries[old_start..old_end]);
            }
            entity.entries_start = new_start;
            entity.entries_len = rebuilt.len() as u32 - new_start;
        }
        self.entity_entries = rebuilt;
    }
}

/// A scene's entity, as the parse reads it (`32` bytes on 64-bit).
pub(super) struct Loaded {
    pub(super) id: EntityId,
    /// The handle it takes as it's spawned.
    pub(super) handle: Entity,
    /// Start and length of its component entry indices in [`Staging::entity_entries`].
    pub(super) entries_start: u32,
    pub(super) entries_len: u32,
    /// Its parent's index among the scene's entities, or `u32::MAX` for a root.
    parent_idx: u32,
    /// The item its map key is, or `0` before its key is read.
    key_item: u32,
}

impl Loaded {
    pub(super) fn parent_index(&self) -> Option<usize> {
        (self.parent_idx != u32::MAX).then_some(self.parent_idx as usize)
    }
}

/// The scene `text`'s entities in the order it first names them, then the instances' entities it
/// leaves out, alongside their columnar component [`Staging`].
///
/// The entities take handles in that order. With `prefab`, the text is a prefab's: its IDs are its
/// own and it has one root. An instance's entities are its prefab's (`expanding` makes the
/// templates), under IDs mixed from its root's. A field the text leaves out takes the prefab's
/// ([`PrefabRoot`]). A text that doesn't load reads past what the world's types lack where
/// `expanding` is of texts an earlier build read ([`Expanding::earlier`]).
pub(super) fn parse(
    world: &World,
    text: &str,
    prefab: bool,
    expanding: &mut Expanding,
) -> Result<ParsedScene> {
    let mut read = staged(world, text, prefab, None);
    if read.is_err() && expanding.is_earlier() {
        read = staged(world, text, prefab, Some(Unknown::Drop));
    }
    let (load, staging) = read?;
    resolve(world, text, load, staging, expanding)
}

/// [`parse`]'s read of the text itself, `past` saying what it does with what it doesn't know.
fn staged<'w>(
    world: &'w World,
    text: &str,
    prefab: bool,
    past: Option<Unknown>,
) -> Result<(Load<'w>, Staging)> {
    let mut load = Load::new(world, prefab, None, false);
    load.unknown = past.unwrap_or(Unknown::Refuse);
    let mut staging = Staging::default();
    let mut deserializer = deserializer(text)?;
    if let Err(error) = run(&mut load, &mut staging, &mut deserializer) {
        return Err(match load.refused.take() {
            Some((item, refusal)) => locate(world, text, prefab, past, item, refusal),
            None => syntax(&error),
        });
    }
    Ok((load, staging))
}

/// The textures, models, fonts and prefabs scene `text` names that no loaded one has.
///
/// Each comes once, in first-named order. They come from [`parse`] into `world`, reading on past
/// them. Then come those that the loaded prefabs it names name, through the prefabs they name in
/// turn.
///
/// Fails like the parse, except for those. A loaded prefab's text that doesn't parse is for the
/// parse to refuse.
pub(super) fn assets(world: &World, text: &str) -> Result<Vec<Asset<String>>> {
    let mut load = Load::new(world, false, None, true);
    let mut staging = Staging::default();
    let mut reading = deserializer(text)?;
    if let Err(error) = run(&mut load, &mut staging, &mut reading) {
        return Err(match load.refused.take() {
            Some((item, refusal)) => {
                locate(world, text, false, Some(Unknown::Refuse), item, refusal)
            }
            None => syntax(&error),
        });
    }
    drop(staging);
    let mut missing = load.take_missing();
    // Each prefab once, through those that the loaded prefabs name.
    let mut seen = load.prefabs;
    let mut next = seen.clone();
    while let Some(prefab) = next.pop() {
        let Some(text) = world.assets().prefab_text(prefab) else {
            continue;
        };
        let mut load = Load::new(world, true, None, true);
        let mut staging = Staging::default();
        let Ok(mut reading) = deserializer(text) else {
            continue;
        };
        if run(&mut load, &mut staging, &mut reading).is_err() {
            continue;
        }
        for asset in load.take_missing() {
            if !missing.contains(&asset) {
                missing.push(asset);
            }
        }
        for named in load.prefabs {
            if !seen.contains(&named) {
                seen.push(named);
                next.push(named);
            }
        }
    }
    Ok(missing)
}

/// Each name in scene `text` that `refuses` refuses, located like a load's refusal
/// ([`World::refused_names`]).
pub(super) fn refused_names(
    world: &World,
    text: &str,
    prefab: bool,
    refuses: &mut dyn FnMut(SceneName<'_>) -> Option<Error>,
) -> Result<Vec<Error>> {
    let mut load = Load::new(world, prefab, None, false);
    load.unknown = Unknown::PassOver;
    load.collect = Collect::Refused(refuses, Vec::new());
    let mut reading = deserializer(text)?;
    let read = run(&mut load, &mut Staging::default(), &mut reading);
    let over = Some(Unknown::PassOver);
    if let Err(error) = read {
        return Err(match load.refused.take() {
            Some((item, refusal)) => locate(world, text, prefab, over, item, refusal),
            None => syntax(&error),
        });
    }
    let Collect::Refused(_, refused) = std::mem::replace(&mut load.collect, Collect::None) else {
        unreachable!("nothing takes it before");
    };
    // An unknown component's ID may be an entity's, wherever the text gives that entity.
    let refused = (refused.into_iter())
        .filter(|(_, id, _)| id.is_none_or(|id| !load.by_id.contains_key(&id)));
    let located = refused.map(|(item, _, error)| locate(world, text, prefab, over, item, error));
    Ok(located.collect())
}

/// Resolves existing [`Texture`], [`Model`] and nested [`Prefab`] handles referenced transitively
/// by `out.prefabs`, appending them to `out`.
pub(super) fn prefab_assets(world: &World, out: &mut AssetRefs) {
    let mut seen: HashSet<Prefab> = HashSet::with_capacity(out.prefabs.len());
    let mut queue: Vec<Prefab> = Vec::with_capacity(out.prefabs.len());
    for &prefab in &out.prefabs {
        if seen.insert(prefab) {
            queue.push(prefab);
        }
    }
    while let Some(prefab) = queue.pop() {
        let Some(text) = world.assets().prefab_text(prefab) else {
            continue;
        };
        let mut load = Load::new_refs(world);
        let mut staging = Staging::default();
        let Ok(mut reading) = deserializer(text) else {
            continue;
        };
        #[expect(
            clippy::let_underscore_must_use,
            reason = "keep any handles collected even if a later component fails to parse"
        )]
        let _ = run(&mut load, &mut staging, &mut reading);
        let found = load.take_refs();
        out.textures.extend(found.textures);
        out.models.extend(found.models);
        for nested in found.prefabs {
            if seen.insert(nested) {
                out.prefabs.push(nested);
                queue.push(nested);
            }
        }
    }
}

/// Which of `roots`, each with its instance's template and IDs in `instances`, another instance
/// gives with the link they have.
///
/// Such a scene was saved while that instance's prefab lacked them, so they were the scene's own.
/// They're the instance's now, like any other entity it gives.
fn inner_roots(
    roots: &[(usize, Prefab, u32)],
    instances: &[(Arc<Template>, Vec<EntityId>)],
    entities: &[Loaded],
    linked: ComponentId,
) -> Vec<bool> {
    let mut inner = vec![false; roots.len()];
    let at: HashMap<EntityId, usize> = (roots.iter().enumerate())
        .map(|(r, &(i, ..))| (entities[i].id, r))
        .collect();
    for (template, ids) in instances {
        for (part, id) in template.parts.iter().zip(ids).skip(1) {
            let Some(&r) = at.get(id) else {
                continue;
            };
            let mut row = part.row.iter();
            let gives = row.find(|&&(component, _)| component == linked);
            inner[r] |= gives.is_some_and(|(_, link)| link.vec::<PrefabRoot>()[0].0 == roots[r].1);
        }
    }
    inner
}

/// The rest of [`parse`]: finds each instance's entities by its prefab's template, adds those the
/// text leaves out, fills missing fields from prefabs or defaults, and checks the hierarchy.
fn resolve<'w>(
    world: &'w World,
    text: &str,
    load: Load<'w>,
    mut staging: Staging,
    expanding: &mut Expanding,
) -> Result<ParsedScene> {
    let Load {
        prefab,
        mut slots,
        mut entities,
        mut by_id,
        first_items,
        mut parent_items,
        map,
        mut comp_cache,
        unknown,
        ..
    } = load;
    let mut spawned: HashMap<u32, (usize, EntityId)> = HashMap::new();
    let past = (unknown != Unknown::Refuse).then_some(unknown);
    // An earlier build's component that its type can't complete now, such as with a new field that
    // has no default, is left out.
    let drops = expanding.is_earlier();
    let refuse = |item, error| Err(locate(world, text, prefab, past, item, error));
    let linked = world.component::<PrefabRoot>();
    // Each instance's root, by its index, its prefab, and the item its `PrefabRoot` is.
    let mut roots = Vec::new();
    if let Some(linked_id) = linked {
        for (i, entity) in entities.iter().enumerate() {
            let found = staging
                .entity_slice(entity)
                .iter()
                .copied()
                .find(|&e_idx| staging.entries[e_idx as usize].component == linked_id);
            let Some(e_idx) = found else {
                continue;
            };
            let link = &staging.entries[e_idx as usize];
            let link_item = staging.items[e_idx as usize];
            let of = staging.column(linked_id).vec::<PrefabRoot>()[link.row as usize].0;
            if prefab && entity.parent_index().is_none() {
                let error = Error::new(
                    codes::SCENE_PREFAB_VARIANT,
                    "a prefab's root links no prefab: link it from an entity under the root, or place \
                     the other prefab's entities in this one",
                );
                return refuse(link_item, error);
            }
            roots.push((i, of, link_item));
        }
    }
    // Each instance's template and entity IDs.
    let mut instances = Vec::with_capacity(roots.len());
    for &(i, of, item) in &roots {
        let template = match expanding.template(world, of) {
            Ok(template) => template,
            Err(error) => return refuse(item, error),
        };
        match template.ids(entities[i].id) {
            Ok(ids) => instances.push((template, ids)),
            Err(error) => return refuse(item, error),
        }
    }
    if let Some(linked) = linked {
        let inner = inner_roots(&roots, &instances, &entities, linked);
        let outer = (roots.into_iter().zip(instances).zip(inner)).filter(|(_, inner)| !inner);
        (roots, instances) = outer.map(|(outer, _)| outer).unzip();
    }
    // Each entity an instance gives, by ID, with the instance and its place in the template.
    let mut claims: HashMap<EntityId, (usize, usize)> = HashMap::new();
    for (r, (&(_, _, item), (_, ids))) in roots.iter().zip(&instances).enumerate() {
        for (part, &id) in ids.iter().enumerate().skip(1) {
            if claims.insert(id, (r, part)).is_some() {
                let error = Error::new(
                    codes::SCENE_DUPLICATE_ID,
                    format!(
                        "two instances' prefabs give entity {id}, but a scene gives each entity \
                         once"
                    ),
                )
                .with_about(About::default().entity(id.get()));
                return refuse(item, error);
            }
            if !prefab && world.entity(id).is_some() {
                let error = Error::new(
                    codes::ECS_ID_TAKEN,
                    format!(
                        "its prefab gives entity {id}, which is in the world already, but a \
                         scene's entities are new"
                    ),
                )
                .with_about(About::default().entity(id.get()));
                return refuse(item, error);
            }
        }
    }
    for &(i, _, item) in &roots {
        if claims.contains_key(&entities[i].id) {
            let error = Error::new(
                codes::SCENE_PREFAB_ENTITY,
                format!(
                    "entity {} is an entity of another instance's prefab, whose `PrefabRoot` is \
                     the prefab's",
                    entities[i].id
                ),
            )
            .with_about(About::default().entity(entities[i].id.get()));
            return refuse(item, error);
        }
    }
    let unknown = entities
        .iter()
        .enumerate()
        .find(|(_, entity)| entity.key_item == 0 && !claims.contains_key(&entity.id));
    if let Some((u_idx, unknown)) = unknown {
        let error = Error::new(
            codes::SCENE_UNKNOWN_ID,
            format!(
                "the scene has no entity {}: a scene's entities refer only to each other and to \
                 those its instances' prefabs give",
                unknown.id
            ),
        )
        .with_about(About::default().entity(unknown.id.get()));
        return refuse(first_items[u_idx], error);
    }

    if instances.is_empty() {
        drop(by_id);
        // Fast path for scenes without prefab instances: fill missing struct defaults in place and
        // sort each entity's component slice without allocating a new entry list.
        let types = world.types();
        for entity in &mut entities {
            let start = entity.entries_start as usize;
            let mut end = start + entity.entries_len as usize;
            let mut pos = start;
            while pos < end {
                let e_idx = staging.entity_entries[pos] as usize;
                match fill_entry(
                    world,
                    types,
                    &mut comp_cache,
                    &mut staging,
                    e_idx,
                    None,
                    None,
                ) {
                    Ok(()) => pos += 1,
                    Err(_) if drops => {
                        staging.entity_entries[pos..end].rotate_left(1);
                        entity.entries_len -= 1;
                        end -= 1;
                    }
                    Err((item, error)) => return refuse(item, error),
                }
            }
            sort_entity_entries(&mut staging.entity_entries[start..end], &staging.entries);
        }
    } else {
        // The instances' entities the text names nowhere take the handles after its own.
        let mut first_items = first_items;
        for (r, (_, ids)) in instances.iter().enumerate() {
            for &id in &ids[1..] {
                if by_id.contains_key(&id) {
                    continue;
                }
                by_id.insert(id, entities.len());
                entities.push(Loaded {
                    id,
                    handle: slots.next().expect("there's always another slot"),
                    entries_start: 0,
                    entries_len: 0,
                    parent_idx: u32::MAX,
                    key_item: 0,
                });
                first_items.push(roots[r].2);
            }
        }
        // Each template entity's handle in it, mapped to the instance's handle.
        let handles: Vec<HashMap<Entity, Entity>> = (instances.iter())
            .map(|(template, ids)| {
                let parts = template.parts.iter().zip(ids);
                let handle = |id: &EntityId| entities[by_id[id]].handle;
                parts.map(|(part, id)| (part.handle, handle(id))).collect()
            })
            .collect();
        let parent_type = world
            .component::<Parent>()
            .expect("every world has registered `Parent`");
        let transform = world.component::<Transform>();
        let types = world.types();
        let mut rebuilt = Vec::with_capacity(staging.entity_entries.len());
        for i in 0..entities.len() {
            let id = entities[i].id;
            let base = match roots.iter().position(|&(root, ..)| root == i) {
                Some(r) => Some((r, 0)),
                None => claims.get(&id).copied(),
            };
            let (template, ids, handle_map) = match base {
                Some((r, _)) => (
                    Some(&*instances[r].0),
                    &instances[r].1[..],
                    Some(&handles[r]),
                ),
                None => (None, &[][..], None),
            };
            let part = base.and_then(|(_, part)| Some(&template?.parts[part]));
            let rooted =
                |component| base.is_some_and(|(_, at)| at == 0) && Some(component) == transform;

            let old_start = entities[i].entries_start as usize;
            let old_end = old_start + entities[i].entries_len as usize;
            let new_start = rebuilt.len() as u32;
            for pos in old_start..old_end {
                let e_idx = staging.entity_entries[pos];
                rebuilt.push(e_idx);
                let component = staging.entries[e_idx as usize].component;
                let from = part.filter(|_| !rooted(component)).and_then(|part| {
                    part.row
                        .iter()
                        .find(|&&(of, _)| of == component)
                        .map(|(_, column)| &**column)
                });
                if let Err((item, error)) = fill_entry(
                    world,
                    types,
                    &mut comp_cache,
                    &mut staging,
                    e_idx as usize,
                    from,
                    handle_map,
                ) {
                    if drops {
                        rebuilt.pop();
                        continue;
                    }
                    return refuse(item, error);
                }
            }
            if let (Some(part), Some((r, at))) = (part, base) {
                let hmap = handle_map.expect("a template's column is an instance's");
                for (component, column) in &part.row {
                    let own =
                        *component == parent_type || (at == 0 && Some(*component) == transform);
                    let already = rebuilt[new_start as usize..]
                        .iter()
                        .any(|&e_idx| staging.entries[e_idx as usize].component == *component);
                    if own || already {
                        continue;
                    }
                    let e_idx = staging.push_copied(
                        &world.components,
                        *component,
                        &**column,
                        0,
                        roots[r].2,
                    );
                    staging.retarget_entry(e_idx, &mut |entity| {
                        *entity = hmap.get(entity).copied().unwrap_or(Entity::DEAD);
                    });
                    rebuilt.push(e_idx);
                }
                if at > 0 {
                    spawned.insert(
                        i as u32,
                        match part.spawner {
                            None => (roots[r].0, part.id),
                            Some((spawner, local)) => (by_id[&ids[spawner]], local),
                        },
                    );
                }
                if let (true, None, Some(up)) = (at > 0, entities[i].parent_index(), part.parent) {
                    let up = by_id[&ids[up]];
                    let e_idx = staging.push_typed(
                        &world.components,
                        parent_type,
                        Parent(entities[up].handle),
                        roots[r].2,
                    );
                    rebuilt.push(e_idx);
                    entities[i].parent_idx = up as u32;
                    parent_items.insert(i as u32, roots[r].2);
                }
            }
            sort_entity_entries(&mut rebuilt[new_start as usize..], &staging.entries);
            entities[i].entries_start = new_start;
            entities[i].entries_len = rebuilt.len() as u32 - new_start;
        }
        drop(by_id);
        staging.entity_entries = rebuilt;
        let max_depth = match check_hierarchy(&entities, &parent_items) {
            Ok(max_depth) => max_depth,
            Err((item, error)) => return refuse(item, error),
        };
        if prefab {
            check_prefab_roots(&entities, &first_items, map, &refuse)?;
        }
        drop(first_items);
        drop(parent_items);
        staging.finish_resolve();
        entities.shrink_to_fit();
        return Ok(ParsedScene {
            staging,
            entities,
            spawned,
            max_depth,
        });
    }

    let max_depth = match check_hierarchy(&entities, &parent_items) {
        Ok(max_depth) => max_depth,
        Err((item, error)) => return refuse(item, error),
    };
    if prefab {
        check_prefab_roots(&entities, &first_items, map, &refuse)?;
    }
    drop(first_items);
    drop(parent_items);
    staging.finish_resolve();
    entities.shrink_to_fit();
    Ok(ParsedScene {
        staging,
        entities,
        spawned,
        max_depth,
    })
}

fn check_prefab_roots(
    entities: &[Loaded],
    first_items: &[u32],
    map: u32,
    refuse: &dyn Fn(u32, Error) -> Result<ParsedScene>,
) -> Result<()> {
    let mut roots: Vec<(usize, &Loaded)> = entities
        .iter()
        .enumerate()
        .filter(|(_, e)| e.parent_index().is_none())
        .collect();
    roots.sort_unstable_by_key(|(_, root)| (root.key_item == 0, root.key_item));
    match roots[..] {
        [_] => Ok(()),
        [] => {
            let error = Error::new(
                codes::SCENE_PREFAB_ROOTS,
                "a prefab is an entity and its descendants, but this one has no entities",
            );
            refuse(map, error).map(drop)
        }
        [(_, first), (s_idx, second), ..] => {
            let error = Error::new(
                codes::SCENE_PREFAB_ROOTS,
                format!(
                    "a prefab has one root, but entities {} and {} have no parent",
                    first.id, second.id
                ),
            );
            let item = if second.key_item != 0 {
                second.key_item
            } else {
                first_items[s_idx]
            };
            refuse(item, error).map(drop)
        }
    }
}

/// Sorts an entity's staged entry indices by [`ComponentId`], specializing the 0/1/2-component
/// cases that cover most scene entities.
#[inline]
fn sort_entity_entries(slice: &mut [u32], entries: &[StagedEntry]) {
    match slice.len() {
        0 | 1 => {}
        2 => {
            if entries[slice[0] as usize].component > entries[slice[1] as usize].component {
                slice.swap(0, 1);
            }
        }
        _ => slice.sort_unstable_by_key(|&e_idx| entries[e_idx as usize].component),
    }
}

/// Completes a staged top-level component entry: fills ungiven named-struct fields from `from` (a
/// prefab template's one-row column) or `types.set_field_default_in_place`, checks deferred
/// `unmakeable` opaque errors, and validates the whole value.
fn fill_entry<'w>(
    world: &'w World,
    types: &'w Types,
    comp_cache: &mut Vec<Option<CachedComp<'w>>>,
    staging: &mut Staging,
    entry_idx: usize,
    from: Option<&dyn AnyColumn>,
    handles: Option<&HashMap<Entity, Entity>>,
) -> std::result::Result<(), (u32, Error)> {
    let component = staging.entries[entry_idx].component;
    let item = staging.items[entry_idx];
    let row = staging.entries[entry_idx].row as usize;
    let unmakeable = if staging.unmakeable.is_empty() {
        None
    } else {
        staging.unmakeable.remove(&(entry_idx as u32))
    };
    let cached = cached_comp(world, types, comp_cache, component);
    let Some(fields) = cached.struct_fields else {
        if let Some(error) = unmakeable {
            return Err((item, error));
        }
        return Ok(());
    };

    let all_given = cached
        .non_opaque_mask
        .is_some_and(|mask| (staging.entries[entry_idx].given & mask) == mask);
    if !all_given {
        for (f, field) in fields.iter().enumerate() {
            if staging.field_given(entry_idx, f) || field.ty.is_opaque(types) {
                continue;
            }
            if unmakeable.is_some() {
                if from.is_none() {
                    types.field_default(field).map_err(|error| {
                        (
                            item,
                            Error::new(
                                codes::REFLECT_MISSING_FIELD,
                                format!(
                                    "field `{}` isn't given, and has no default to start from: {error}",
                                    field.name
                                ),
                            ),
                        )
                    })?;
                }
                continue;
            }
            let dst = staging
                .column_mut(component)
                .part_mut(row, f as u32)
                .expect("a non-opaque struct field has a part");
            if let Some(from_col) = from
                && let Some(src) = from_col.part(0, f as u32)
            {
                dst.copy_from_reflected(src)
                    .map_err(|error| (item, reflect::within(error, &field.name)))?;
                let hmap = handles.expect("a template's column is an instance's");
                dst.entities_mut(&mut |entity| {
                    *entity = hmap.get(entity).copied().unwrap_or(Entity::DEAD);
                });
            } else {
                types
                    .set_field_default_in_place(dst, field)
                    .map_err(|error| {
                        (
                            item,
                            Error::new(
                                codes::REFLECT_MISSING_FIELD,
                                format!(
                                    "field `{}` isn't given, and has no default to start from: {error}",
                                    field.name
                                ),
                            ),
                        )
                    })?;
            }
        }
    }
    if let Some(error) = unmakeable {
        return Err((item, error));
    }
    if let Some(whole) = staging.column_mut(component).row_mut(row) {
        whole.validate().map_err(|error| (item, error))?;
    }
    Ok(())
}

/// The entity IDs of scene `text`, read from its syntax only, without the world's types.
///
/// So a text naming a component type or field the world no longer has still says which entities
/// it holds.
///
/// Fails with `scene.syntax` for text that isn't a scene's RON or enables RON's extensions, and
/// `ecs.bad_id` for a key that isn't an ID.
pub(super) fn ids(text: &str) -> Result<Vec<EntityId>> {
    use std::collections::BTreeMap;

    use serde::Deserialize;
    use serde::de::IgnoredAny;

    #[derive(Deserialize)]
    struct Keys {
        entities: BTreeMap<String, IgnoredAny>,
    }

    let mut deserializer = deserializer(text)?;
    let keys = Keys::deserialize(&mut deserializer).and_then(|keys| {
        deserializer.end()?;
        Ok(keys)
    });
    let keys = keys.map_err(|error| syntax(&deserializer.span_error(error)))?;
    keys.entities.keys().map(|id| id.parse()).collect()
}

/// What still reads of scene `text`, and what doesn't ([`World::scene_readable`]).
#[cfg(feature = "dev")]
pub(super) fn readable(world: &World, text: &str) -> Result<(String, Vec<Cut>)> {
    use std::collections::BTreeMap;

    use ron::value::RawValue;
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Scene<'t> {
        #[serde(borrow)]
        entities: BTreeMap<String, &'t RawValue>,
    }

    let mut reading = deserializer(text)?;
    let scene = Scene::deserialize(&mut reading);
    let scene = scene.map_err(|error| syntax(&reading.span_error(error)))?;
    // Whether each prefab linked loads, by how the text names it.
    let mut links: HashMap<&str, bool> = HashMap::new();
    let mut entities = Vec::new();
    let mut cut = Vec::new();
    for (id, components) in &scene.entities {
        let entity: EntityId = id.parse()?;
        let mut left = Vec::new();
        for (name, value) in fields(components.get_ron())? {
            let linked = (name == "PrefabRoot").then(|| {
                *links.entry(value).or_insert_with(|| {
                    let text = format!("(entities: {{\"{id}\": ({name}: {value})}})");
                    parse(world, &text, false, &mut Expanding::default()).is_ok()
                })
            });
            let reads = |value: &str| {
                if let Some(linked) = linked {
                    return linked;
                }
                let text = format!("(entities: {{\"{id}\": ({name}: {value})}})");
                let mut load = Load::new(world, false, None, false);
                let read = deserializer(&text)
                    .map(|mut text| run(&mut load, &mut Staging::default(), &mut text));
                read.is_ok_and(|read| read.is_ok())
            };
            let value = readable_component(entity, &name, value, &reads, &mut cut);
            left.extend(value.map(|value| (name, value)));
        }
        entities.push((entity, left));
    }
    // Each round takes out what no value tells by itself.
    loop {
        let mut text = "(entities: {".to_owned();
        for (id, components) in &entities {
            let components = components.iter();
            let components = components.map(|(name, value)| format!("{name}: {value}, "));
            text += &format!("\"{id}\": ({}), ", components.collect::<String>());
        }
        text += "})";
        let Err(error) = parse(world, &text, false, &mut Expanding::default()) else {
            return Ok((text, cut));
        };
        let before = cut.len();
        if error.code() == codes::SCENE_UNKNOWN_ID {
            // All at once: a prefab may have lost many parts, and a round reads the whole text.
            let gone = unknown(world, &text)?;
            let reads = |value: &str| !value.split('"').any(|part| gone.contains(part));
            for (entity, components) in &mut entities {
                components.retain_mut(|(name, value)| {
                    let left = readable_component(*entity, name, value, &reads, &mut cut);
                    left.map(|left| *value = left).is_some()
                });
            }
        } else {
            let about = error.about().cloned().unwrap_or_default();
            let refused = about.component.unwrap_or_default();
            // Those that lost a field of it lack what the rest may still give, so they go first.
            let lost = cut.iter().filter(|cut| cut.component == refused);
            let lost: HashSet<EntityId> = lost.map(|cut| cut.entity).collect();
            let lost_first = entities.iter().any(|(entity, components)| {
                lost.contains(entity) && components.iter().any(|(name, _)| *name == refused)
            });
            for (entity, components) in &mut entities {
                components.retain(|(name, _)| {
                    let goes = *name == refused
                        && match &*refused {
                            "Parent" | "PrefabRoot" => about.entity == Some(entity.get()),
                            _ => !lost_first || lost.contains(entity),
                        };
                    if goes {
                        cut.push(Cut {
                            entity: *entity,
                            component: refused.clone(),
                            path: String::new(),
                        });
                    }
                    !goes
                });
            }
        }
        if cut.len() == before {
            return Err(error);
        }
    }
}

/// The IDs scene `text` names that neither it nor its instances' prefabs give, as it writes them.
///
/// Fails like [`parse`], except for those.
#[cfg(feature = "dev")]
fn unknown(world: &World, text: &str) -> Result<HashSet<String>> {
    let (load, staging) = staged(world, text, false, None)?;
    let linked = world.component::<PrefabRoot>();
    let mut expanding = Expanding::default();
    let mut given = HashSet::new();
    for entity in &load.entities {
        let mut entries =
            (staging.entity_slice(entity).iter()).map(|&at| &staging.entries[at as usize]);
        if let Some(link) = entries.find(|entry| Some(entry.component) == linked) {
            let links = staging.column(link.component).vec::<PrefabRoot>();
            let template = expanding.template(world, links[link.row as usize].0)?;
            given.extend(template.ids(entity.id)?);
        }
    }
    let named = load.entities.iter().filter(|entity| entity.key_item == 0);
    let unknown = named.filter(|entity| !given.contains(&entity.id));
    Ok(unknown.map(|entity| entity.id.to_string()).collect())
}

/// [`readable_part`] of `value`, `entity`'s component `name`, adding what goes to `cut`.
#[cfg(feature = "dev")]
fn readable_component(
    entity: EntityId,
    name: &str,
    value: &str,
    reads: &dyn Fn(&str) -> bool,
    cut: &mut Vec<Cut>,
) -> Option<String> {
    let mut paths = Vec::new();
    let left = readable_part(value, "", reads, &mut paths);
    if left.is_none() {
        paths.push(String::new());
    }
    cut.extend(paths.into_iter().map(|path| Cut {
        entity,
        component: plain(name).to_owned(),
        path,
    }));
    left
}

/// `value`, at `path`, without its fields, at any depth, that `reads` refuses, whose paths it adds
/// to `cut`; `None` where the rest doesn't read either.
#[cfg(feature = "dev")]
fn readable_part(
    value: &str,
    path: &str,
    reads: &dyn Fn(&str) -> bool,
    cut: &mut Vec<String>,
) -> Option<String> {
    if reads(value) {
        return Some(value.to_owned());
    }
    let before = cut.len();
    let mut left = "(".to_owned();
    for (name, value) in fields(value).ok()? {
        let path = reflect::join(path, plain(&name));
        let reads = |value: &str| reads(&format!("({name}: {value})"));
        match readable_part(value, &path, &reads, cut) {
            Some(value) => left.push_str(&format!("{name}: {value}, ")),
            None => cut.push(path),
        }
    }
    left.push(')');
    let read = reads(&left);
    if !read {
        cut.truncate(before);
    }
    read.then_some(left)
}

/// `name` as reflection has it, from how a scene writes it.
#[cfg(feature = "dev")]
fn plain(name: &str) -> &str {
    name.strip_prefix("r#").unwrap_or(name)
}

/// The fields of struct `text` as their text, each with its name as a scene writes it.
///
/// Fails with `scene.syntax` for text that isn't a struct with named fields, and `scene.bad_name`
/// for a name no scene writes.
#[cfg(feature = "dev")]
fn fields(text: &str) -> Result<Vec<(String, &str)>> {
    use ron::value::RawValue;

    struct Raw;

    impl<'de> Visitor<'de> for Raw {
        type Value = Vec<(String, &'de RawValue)>;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("fields by name, `(name: value)`")
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut fields = Vec::new();
            while let Some(name) = map.next_key_seed(AnyKey)? {
                fields.push((name, map.next_value()?));
            }
            Ok(fields)
        }
    }

    let mut deserializer = deserializer(text)?;
    let fields = (&mut deserializer).deserialize_struct("", &[], Raw);
    let fields = fields.map_err(|error| syntax(&deserializer.span_error(error)))?;
    let fields = fields.into_iter().map(|(name, value)| {
        let mut written = String::new();
        push_name(&mut written, &name)?;
        Ok((written, value.get_ron()))
    });
    fields.collect()
}

/// The folders scene `text`'s worlds keep their cells' files in, from the asset root.
///
/// They're in ID order, read from its syntax only. A tool uses them to list those files as a
/// world's cells, not as scenes. A [`Cells`](crate::Cells) a prefab gives, or one without its
/// folder, gives none.
///
/// Fails with `scene.syntax` for text that isn't a scene's RON or enables RON's extensions.
#[cfg(feature = "dev")]
pub fn cells_folders(text: &str) -> Result<Vec<String>> {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer};

    #[derive(Deserialize)]
    struct Scene {
        entities: BTreeMap<String, Components>,
    }
    // The rest go unread.
    #[derive(Deserialize)]
    struct Components {
        #[serde(rename = "Cells", default, deserialize_with = "given")]
        cells: Option<Cells>,
    }
    #[derive(Deserialize)]
    struct Cells {
        #[serde(default, deserialize_with = "given")]
        folder: Option<String>,
    }
    /// A value written bare, like scenes write values. `ron` reads it as an `Option` only in
    /// `Some(...)`.
    fn given<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
        value: D,
    ) -> std::result::Result<Option<T>, D::Error> {
        T::deserialize(value).map(Some)
    }

    let mut deserializer = deserializer(text)?;
    let scene = Scene::deserialize(&mut deserializer).and_then(|scene| {
        deserializer.end()?;
        Ok(scene)
    });
    let scene = scene.map_err(|error| syntax(&deserializer.span_error(error)))?;
    let cells = scene
        .entities
        .into_values()
        .filter_map(|entity| entity.cells);
    Ok(cells.filter_map(|cells| cells.folder).collect())
}

/// The names of the prefabs that instances in scene `text` link, as many times as it links them.
///
/// It looks only for how [`World::save_scene`] writes a link, so it costs far less than a read of
/// the text.
#[cfg(feature = "dev")]
pub(in crate::ecs) fn links(text: &str) -> impl Iterator<Item = String> {
    use serde::Deserialize;

    #[derive(Deserialize)]
    struct Link(String);

    let links = text.split("PrefabRoot: ").skip(1);
    // A string that holds the same words has its quotes escaped, so it doesn't read as a link.
    links.filter_map(|link| Some(Link::deserialize(&mut deserializer(link).ok()?).ok()?.0))
}

/// Checks `entities` for parent cycles and depths past [`MAX_HIERARCHY_DEPTH`], returning the
/// maximum depth on success or the offending `Parent` item and error on failure.
fn check_hierarchy(
    entities: &[Loaded],
    parent_items: &HashMap<u32, u32, Keyed>,
) -> std::result::Result<u32, (u32, Error)> {
    if parent_items.is_empty() {
        return Ok(0);
    }
    const UNSEEN: u32 = u32::MAX;
    const WALKED: u32 = u32::MAX - 1;
    let mut depths = vec![UNSEEN; entities.len()];
    let mut stack = Vec::new();
    let mut max_depth = 0u32;
    for start in 0..entities.len() {
        if depths[start] != UNSEEN {
            continue;
        }
        let mut at = Some(start);
        while let Some(i) = at
            && depths[i] == UNSEEN
        {
            depths[i] = WALKED;
            stack.push(i);
            at = entities[i].parent_index();
        }
        if let Some(i) = at
            && depths[i] == WALKED
        {
            let item = parent_items.get(&(i as u32)).copied().unwrap_or(0);
            let error = Error::new(
                codes::ECS_PARENT_CYCLE,
                "it makes the entity its own ancestor, but an entity is never its own ancestor",
            );
            return Err((item, error));
        }
        let mut depth = match at {
            Some(i) => depths[i].saturating_add(1),
            None => 0,
        };
        for i in stack.drain(..).rev() {
            if depth > MAX_HIERARCHY_DEPTH {
                let item = parent_items.get(&(i as u32)).copied().unwrap_or(0);
                let error = Error::new(
                    codes::ECS_PARENT_TOO_DEEP,
                    format!("the hierarchy is deeper than {MAX_HIERARCHY_DEPTH} levels"),
                );
                return Err((item, error));
            }
            depths[i] = depth;
            max_depth = max_depth.max(depth);
            depth = depth.saturating_add(1);
        }
    }
    Ok(max_depth)
}

/// A deserializer of `text` that refuses `ron`'s extensions, because they change its grammar.
pub(super) fn deserializer(text: &str) -> Result<ron::Deserializer<'_>> {
    // Each level of a value takes `ron` at most 4 levels of its recursion.
    let options = Options::default().with_recursion_limit(4 * MAX_DEPTH as usize + 16);
    let deserializer =
        ron::Deserializer::from_str_with_options(text, &options).map_err(|e| syntax(&e))?;
    if deserializer.extensions() != Extensions::empty() {
        // The enabling attribute begins at the last `#` before the value, up to which `ron` reads
        // the text with none enabled. The text up to a `#` inside the attribute doesn't read. The
        // text up to a `#` after it reads with one enabled.
        let attributes = &text[..text.len() - deserializer.remainder().len()];
        let none_before = |&at: &usize| {
            ron::Deserializer::from_str(&text[..at]).is_ok_and(|d| d.extensions().is_empty())
        };
        let at = attributes
            .rmatch_indices('#')
            .map(|(at, _)| at)
            .find(none_before);
        let before = &text[..at.expect("an attribute begins with `#`")];
        let line = 1 + before.matches('\n').count();
        let col = 1 + before.chars().rev().take_while(|&c| c != '\n').count();
        return Err(Error::new(
            codes::SCENE_SYNTAX,
            format!(
                "{line}:{col}: a scene enables none of RON's extensions, but this one's \
                 `#![enable(..)]` does"
            ),
        ));
    }
    Ok(deserializer)
}

fn run(
    load: &mut Load<'_>,
    staging: &mut Staging,
    deserializer: &mut ron::Deserializer<'_>,
) -> Result<(), SpannedError> {
    let parsed = Scene { load, staging }.deserialize(&mut *deserializer);
    let parsed = parsed.and_then(|()| deserializer.end());
    parsed.map_err(|error| deserializer.span_error(error))
}

/// `ron`'s `error` at the line and column where its parser stopped.
fn syntax(error: &SpannedError) -> Error {
    let at = &error.span.end;
    Error::new(
        codes::SCENE_SYNTAX,
        format!("{}:{}: {}", at.line, at.col, error.code),
    )
    .with_about(placed(at))
}

/// What a scene's diagnostic at `at` is about: its line and column.
fn placed(at: &ron::error::Position) -> About {
    About {
        line: u32::try_from(at.line).ok(),
        column: u32::try_from(at.col).ok(),
        ..About::default()
    }
}

/// `refusal` at item `item`, with its location.
///
/// It parses again to the item, and past missing assets if `past` says what to do with unknown
/// components. It carries the refusal out from there, gathering entity, component and path.
fn locate(
    world: &World,
    text: &str,
    prefab: bool,
    past: Option<Unknown>,
    item: u32,
    refusal: Error,
) -> Error {
    let mut load = Load::new(world, prefab, Some((item, refusal)), past.is_some());
    load.unknown = past.unwrap_or(Unknown::Refuse);
    let mut staging = Staging::default();
    let mut deserializer = deserializer(text).expect("the text parsed this far before");
    let stopped =
        run(&mut load, &mut staging, &mut deserializer).expect_err("the parse stops at the item");
    let refusal = load
        .carried
        .take()
        .expect("the parse reaches the item again");
    let at = stopped.span.end;
    let message = format!("{}:{}: {refusal}", at.line, at.col);
    crate::about_too(refusal.with_message(message), placed(&at))
}

/// What a scene parse does with a component whose type the world doesn't know.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Unknown {
    Refuse,
    /// Reads past it, taking each string it holds as a name ([`SceneName::Text`]).
    PassOver,
    /// Reads past it, past a field its type lacks, and past a value its type doesn't take
    /// ([`Fitting`]), as a load of an earlier build's world leaves those out.
    Drop,
}

/// What a scene parse collects in place of building staged component columns.
enum Collect<'w> {
    /// Normal parse into component columns.
    None,
    /// Collects asset names that no loaded asset has ([`assets`]).
    Missing(Vec<Asset<String>>),
    /// Collects handles of already-loaded assets referenced by a prefab's text ([`prefab_assets`]).
    Refs(AssetRefs),
    /// Asks of each name whether to refuse it, and collects the refusals with their items and the
    /// ID that an unknown component's string reads as ([`refused_names`]).
    Refused(
        &'w mut dyn FnMut(SceneName<'_>) -> Option<Error>,
        Vec<(u32, Option<EntityId>, Error)>,
    ),
}

/// Cached per-component reflection metadata for one scene parse, indexed by `ComponentId.0`.
#[derive(Clone, Copy)]
struct CachedComp<'w> {
    /// Named non-tuple struct fields, if this component is one.
    struct_fields: Option<&'w [Field]>,
    /// Bitmask of non-opaque fields when `struct_fields` has at most 64 fields.
    non_opaque_mask: Option<u64>,
    /// Whether this component has already passed opaque / `ModelNode` / read-only checks.
    opaque_or_ro_checked: bool,
}

fn cached_comp<'w>(
    world: &'w World,
    types: &'w Types,
    cache: &mut Vec<Option<CachedComp<'w>>>,
    component: ComponentId,
) -> CachedComp<'w> {
    let idx = component.0 as usize;
    if idx < cache.len()
        && let Some(cached) = cache[idx]
    {
        return cached;
    }
    if cache.len() <= idx {
        cache.resize(idx + 1, None);
    }
    let struct_fields = match world.components.ty(component) {
        Type::Named(index) => match &types.info(index).shape {
            Shape::Struct {
                fields,
                tuple: false,
            } => Some(&fields[..]),
            _ => None,
        },
        _ => None,
    };
    let non_opaque_mask = struct_fields.and_then(|fields| {
        if fields.len() > 64 {
            return None;
        }
        let mut mask = 0u64;
        for (i, field) in fields.iter().enumerate() {
            if !field.ty.is_opaque(types) {
                mask |= 1u64 << i;
            }
        }
        Some(mask)
    });
    let cached = CachedComp {
        struct_fields,
        non_opaque_mask,
        opaque_or_ro_checked: false,
    };
    cache[idx] = Some(cached);
    cached
}

struct Load<'w> {
    world: &'w World,
    types: &'w Types,
    /// Cached [`Parent`] component id.
    parent_id: ComponentId,
    /// Cached [`ModelNode`] component id, if registered.
    model_node_id: Option<ComponentId>,
    /// Cached per-component reflection metadata, indexed by `ComponentId.0`.
    comp_cache: Vec<Option<CachedComp<'w>>>,
    /// Small linear cache of validated component names checked before `world.named(name)`.
    name_cache: Vec<(&'w str, ComponentId)>,
    /// Whether the IDs are a prefab's own, which the world may have too.
    prefab: bool,
    /// The handles the next spawns take.
    slots: Box<dyn Iterator<Item = Entity> + 'w>,
    entities: Vec<Loaded>,
    /// Each entity's index in `entities`; looked up, never iterated.
    by_id: HashMap<EntityId, usize, Keyed>,
    /// The item each entity was first named at, parallel to `entities`.
    first_items: Vec<u32>,
    /// The `Parent` item of each entity that has a parent, keyed by entity index.
    parent_items: HashMap<u32, u32, Keyed>,
    /// The entity the last reference named: what a `Parent` names.
    referenced: usize,
    /// The count of keys and values entered so far, which numbers each.
    items: u32,
    /// The item of the map of entities.
    map: u32,
    /// The refusal and its item.
    refused: Option<(u32, Error)>,
    /// When locating a refusal: the item to stop at and the refusal, carried out from there as
    /// `carried`.
    stop: Option<(u32, Error)>,
    carried: Option<Error>,
    /// Asset-collection mode, if not parsing into staged columns.
    collect: Collect<'w>,
    unknown: Unknown,
    /// The loaded prefabs named, each once. [`assets`] gathers their names too.
    prefabs: Vec<Prefab>,
}

impl<'w> Load<'w> {
    fn new(world: &'w World, prefab: bool, stop: Option<(u32, Error)>, collect: bool) -> Self {
        Self {
            world,
            types: world.types(),
            parent_id: world
                .component::<Parent>()
                .expect("every world has registered `Parent`"),
            model_node_id: world.component::<ModelNode>(),
            comp_cache: Vec::new(),
            name_cache: Vec::new(),
            prefab,
            slots: Box::new(world.next_slots()),
            entities: Vec::new(),
            by_id: HashMap::default(),
            first_items: Vec::new(),
            parent_items: HashMap::default(),
            referenced: 0,
            items: 0,
            map: 0,
            refused: None,
            stop,
            carried: None,
            collect: if collect {
                Collect::Missing(Vec::new())
            } else {
                Collect::None
            },
            unknown: Unknown::Refuse,
            prefabs: Vec::new(),
        }
    }

    fn new_refs(world: &'w World) -> Self {
        Self {
            world,
            types: world.types(),
            parent_id: world
                .component::<Parent>()
                .expect("every world has registered `Parent`"),
            model_node_id: world.component::<ModelNode>(),
            comp_cache: Vec::new(),
            name_cache: Vec::new(),
            prefab: true,
            slots: Box::new(world.next_slots()),
            entities: Vec::new(),
            by_id: HashMap::default(),
            first_items: Vec::new(),
            parent_items: HashMap::default(),
            referenced: 0,
            items: 0,
            map: 0,
            refused: None,
            stop: None,
            carried: None,
            collect: Collect::Refs(AssetRefs::default()),
            unknown: Unknown::Refuse,
            prefabs: Vec::new(),
        }
    }

    fn cached_comp(&mut self, component: ComponentId) -> CachedComp<'w> {
        cached_comp(self.world, self.types, &mut self.comp_cache, component)
    }

    fn take_missing(&mut self) -> Vec<Asset<String>> {
        match std::mem::replace(&mut self.collect, Collect::None) {
            Collect::Missing(missing) => missing,
            _ => Vec::new(),
        }
    }

    fn take_refs(&mut self) -> AssetRefs {
        match std::mem::replace(&mut self.collect, Collect::None) {
            Collect::Refs(refs) => refs,
            _ => AssetRefs::default(),
        }
    }

    /// Whether component column storage should be skipped (`assets`/`prefab_assets` scan or
    /// `locate` pass).
    fn skip_storage(&self) -> bool {
        !matches!(self.collect, Collect::None) || self.stop.is_some()
    }

    /// Enters the next item and returns its number. When locating, it stops at the refusal's item.
    fn enter<E: de::Error>(&mut self) -> Result<u32, E> {
        self.items += 1;
        if self
            .stop
            .as_ref()
            .is_some_and(|&(item, _)| item == self.items)
        {
            self.carried = self.stop.take().map(|(_, refusal)| refusal);
            return Err(E::custom(""));
        }
        Ok(self.items)
    }

    /// Refuses the scene at `item` with `error`; returns the error that stops the parse.
    fn refuse<E: de::Error>(&mut self, item: u32, error: Error) -> E {
        self.refused = Some((item, error));
        E::custom("")
    }

    /// Adds a part to the location of the refusal being carried out.
    fn wrap(&mut self, with: impl FnOnce(Error) -> Error) {
        if let Some(refusal) = self.carried.take() {
            self.carried = Some(with(refusal));
        }
    }

    /// The index of entity `id`, named at `item`. The first naming adds it with the next handle.
    fn named(&mut self, id: EntityId, item: u32) -> usize {
        if let Some(&index) = self.by_id.get(&id) {
            return index;
        }
        let index = self.entities.len();
        self.entities.push(Loaded {
            id,
            handle: self.slots.next().expect("there's always another slot"),
            entries_start: 0,
            entries_len: 0,
            parent_idx: u32::MAX,
            key_item: 0,
        });
        self.first_items.push(item);
        self.by_id.insert(id, index);
        index
    }

    /// Reads `text`, a value, by `read`, when it reads past what doesn't fit ([`Unknown::Drop`]);
    /// `None` for a value its type doesn't take.
    ///
    /// The items after it are numbered alike however far `read` got. The parse that locates a
    /// refusal stores nothing, so it can get further.
    fn fit<'t, T, E: de::Error>(
        &mut self,
        text: &'t str,
        read: impl FnOnce(&mut Self, &mut ron::Deserializer<'t>) -> Result<T, ron::Error>,
    ) -> Result<Option<T>, E> {
        // No value holds as many items as three to each byte, and three.
        let after = self.items + 3 * (text.len() as u32 + 1);
        let mut deserializer = deserializer(text).map_err(E::custom)?;
        let read = read(self, &mut deserializer)
            .and_then(|value| deserializer.end().map(|()| value))
            .ok();
        if self.carried.is_some() {
            return Err(E::custom(""));
        }
        self.refused = None;
        self.items = after;
        Ok(read)
    }

    fn key(&mut self, id: EntityId, item: u32) -> Result<usize> {
        let index = self.named(id, item);
        if self.entities[index].key_item != 0 {
            return Err(Error::new(
                codes::SCENE_DUPLICATE_ID,
                format!("entity {id} is given twice, but a scene gives each entity once"),
            )
            .with_about(About::default().entity(id.get())));
        }
        if !self.prefab && self.world.entity(id).is_some() {
            return Err(Error::new(
                codes::ECS_ID_TAKEN,
                format!(
                    "entity {id} is in the world already, but a scene's entities are new: a load \
                     keeps the IDs it gives"
                ),
            )
            .with_about(About::default().entity(id.get())));
        }
        self.entities[index].key_item = item;
        Ok(index)
    }

    fn reference(&mut self, id: EntityId, item: u32) -> Entity {
        let index = self.named(id, item);
        self.referenced = index;
        self.entities[index].handle
    }
}

/// A closure for the error a part's refusal stops the parse with.
///
/// It records that the refusal is in part `$step`, such as a field name or `[2]`.
macro_rules! within {
    ($load:expr, $step:expr) => {
        |_| $load.wrap(|refusal| reflect::within(refusal, $step))
    };
}

/// An identifier's or string's text, borrowed where possible, passed to `.0`.
struct Text<F>(F);

impl<T, F: FnOnce(&str) -> T> Visitor<'_> for Text<F> {
    type Value = T;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a name or a string")
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<T, E> {
        Ok((self.0)(text))
    }
}

/// What a tuple is given past its parts. It's refused on entry with the error `.1` makes.
struct Extra<'a, 'w, F>(&'a mut Load<'w>, F);

impl<'de, F: FnOnce() -> Error> DeserializeSeed<'de> for Extra<'_, '_, F> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, _: D) -> Result<(), D::Error> {
        let item = self.0.enter()?;
        Err(self.0.refuse(item, (self.1)()))
    }
}

/// `(entities: {...})`.
struct Scene<'a, 'w> {
    load: &'a mut Load<'w>,
    staging: &'a mut Staging,
}

impl<'de> DeserializeSeed<'de> for Scene<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        let item = self.load.enter()?;
        deserializer.deserialize_struct(
            "",
            &[],
            SceneFields {
                load: self.load,
                staging: self.staging,
                item,
            },
        )
    }
}

struct SceneFields<'a, 'w> {
    load: &'a mut Load<'w>,
    staging: &'a mut Staging,
    item: u32,
}

impl<'de> Visitor<'de> for SceneFields<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a scene, `(entities: {...})`")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut given = false;
        while let Some(key) = map.next_key_seed(SceneKey(&mut *self.load))? {
            if given {
                let error = Error::new(
                    codes::REFLECT_DUPLICATE_FIELD,
                    "field `entities` is given twice, but each field is given once",
                );
                return Err(self.load.refuse(key, error));
            }
            map.next_value_seed(EntityMap {
                load: &mut *self.load,
                staging: &mut *self.staging,
            })?;
            given = true;
        }
        if !given {
            let error = Error::new(
                codes::REFLECT_MISSING_FIELD,
                "field `entities` isn't given, but a scene gives it",
            );
            return Err(self.load.refuse(self.item, error));
        }
        Ok(())
    }
}

/// The scene's one field name, `entities`; returns its item.
struct SceneKey<'a, 'w>(&'a mut Load<'w>);

impl<'de> DeserializeSeed<'de> for SceneKey<'_, '_> {
    type Value = u32;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<u32, D::Error> {
        let item = self.0.enter()?;
        let named = deserializer.deserialize_identifier(Text(|name: &str| {
            if name == "entities" {
                return Ok(());
            }
            Err(Error::new(
                codes::REFLECT_NO_FIELD,
                format!("there's no field `{name}`; a scene's one field is `entities`"),
            ))
        }))?;
        named.map_err(|error| self.0.refuse(item, error))?;
        Ok(item)
    }
}

/// The map of entities, by ID.
struct EntityMap<'a, 'w> {
    load: &'a mut Load<'w>,
    staging: &'a mut Staging,
}

impl<'de> DeserializeSeed<'de> for EntityMap<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        self.load.map = self.load.enter()?;
        deserializer.deserialize_map(self)
    }
}

impl<'de> Visitor<'de> for EntityMap<'_, '_> {
    type Value = ();

    /// It doesn't start with `struct `, because `ron` takes that for a flattened struct's.
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a map of entities by ID")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        while let Some(index) = map.next_key_seed(EntityKey(&mut *self.load))? {
            let components = Components {
                load: &mut *self.load,
                staging: &mut *self.staging,
                index,
            };
            map.next_value_seed(components)?;
        }
        Ok(())
    }
}

/// An entity's ID, as its key; returns its index.
struct EntityKey<'a, 'w>(&'a mut Load<'w>);

impl<'de> DeserializeSeed<'de> for EntityKey<'_, '_> {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<usize, D::Error> {
        let item = self.0.enter()?;
        let id = deserializer.deserialize_str(Text(str::parse::<EntityId>))?;
        let index = id.and_then(|id| self.0.key(id, item));
        index.map_err(|error| self.0.refuse(item, error))
    }
}

/// An entity's components, by name.
struct Components<'a, 'w> {
    load: &'a mut Load<'w>,
    staging: &'a mut Staging,
    index: usize,
}

impl<'de> DeserializeSeed<'de> for Components<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        self.load.enter()?;
        deserializer.deserialize_struct("", &[], self)
    }
}

impl<'de> Visitor<'de> for Components<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an entity's components, by name")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let id = self.load.entities[self.index].id;
        let parent = self.load.parent_id;
        let start = u32::try_from(self.staging.entity_entries.len())
            .expect("fewer than 2^32 staged components");
        loop {
            let key = ComponentKey {
                load: &mut *self.load,
                id,
            };
            let (component, name, item) = match map.next_key_seed(key)? {
                Some(ComponentNamed::Known(component, name, item)) => (component, name, item),
                Some(ComponentNamed::Unknown(name)) => {
                    let about = |error| about(error, "load", Named::Id(id), &name, "");
                    map.next_value_seed(AnyValue(&mut *self.load))
                        .inspect_err(|_| self.load.wrap(about))?;
                    continue;
                }
                None => break,
            };
            let about = |error| about(error, "load", Named::Id(id), name, "");
            let duplicate = self.staging.entity_entries[start as usize..]
                .iter()
                .any(|&e_idx| self.staging.entries[e_idx as usize].component == component);
            if duplicate {
                let error = Error::new(
                    codes::REFLECT_DUPLICATE_COMPONENT,
                    "it's given twice, but an entity has one of each component",
                );
                return Err(self.load.refuse(item, about(error)));
            }
            let read = Top {
                load: &mut *self.load,
                staging: &mut *self.staging,
                component,
            };
            let staged = map
                .next_value_seed(read)
                .inspect_err(|_| self.load.wrap(about))?;
            let Some((entry_idx, value_item)) = staged else {
                continue;
            };
            if component == parent {
                let up = self.load.referenced;
                self.load.entities[self.index].parent_idx = up as u32;
                self.load.parent_items.insert(self.index as u32, value_item);
            }
            self.staging.entity_entries.push(entry_idx);
        }
        let end = u32::try_from(self.staging.entity_entries.len())
            .expect("fewer than 2^32 staged components");
        self.load.entities[self.index].entries_start = start;
        self.load.entities[self.index].entries_len = end - start;
        Ok(())
    }
}

/// A component as its name is read.
enum ComponentNamed<'w> {
    /// Its type id, name and item.
    Known(ComponentId, &'w str, u32),
    /// Its name, whose type the world doesn't know, and which isn't refused ([`Unknown`]).
    Unknown(String),
}

/// The value of a component of a type the world doesn't know, whose strings are names.
struct AnyValue<'a, 'w>(&'a mut Load<'w>);

impl<'de> DeserializeSeed<'de> for AnyValue<'_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// Defines [`AnyValue`]'s visits of values that hold no string.
macro_rules! passed_over {
    ($($visit:ident: $ty:ty),*) => {
        $(fn $visit<E: de::Error>(self, _: $ty) -> Result<(), E> {
            Ok(())
        })*
    };
}

impl<'de> Visitor<'de> for AnyValue<'_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a component's value")
    }

    passed_over! {
        visit_bool: bool, visit_i64: i64, visit_i128: i128, visit_u64: u64, visit_u128: u128,
        visit_f64: f64, visit_char: char, visit_bytes: &[u8]
    }

    fn visit_unit<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_some<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        self.deserialize(deserializer)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        self.deserialize(deserializer)
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<(), E> {
        let item = self.0.enter()?;
        if let Collect::Refused(refuses, refused) = &mut self.0.collect
            && let Some(error) = refuses(SceneName::Text(text))
        {
            refused.push((item, text.parse().ok(), error));
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        for i in 0.. {
            let read = seq.next_element_seed(AnyValue(&mut *self.0));
            let step = format!("[{i}]");
            if read.inspect_err(within!(self.0, &step))?.is_none() {
                break;
            }
        }
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        // A field's name reads as an identifier, and a map's key as any value.
        while let Some(key) = map.next_key_seed(AnyKey)? {
            let read = map.next_value_seed(AnyValue(&mut *self.0));
            read.inspect_err(within!(self.0, &key))?;
        }
        Ok(())
    }
}

/// A field's name or a map's key inside an [`AnyValue`], as text.
struct AnyKey;

impl<'de> DeserializeSeed<'de> for AnyKey {
    type Value = String;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<String, D::Error> {
        deserializer.deserialize_any(self)
    }
}

/// Defines [`AnyKey`]'s visits of keys as they're written.
macro_rules! keys {
    ($($visit:ident: $ty:ty),*) => {
        $(fn $visit<E: de::Error>(self, key: $ty) -> Result<String, E> {
            Ok(key.to_string())
        })*
    };
}

impl Visitor<'_> for AnyKey {
    type Value = String;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a name, a string, a number or a character")
    }

    keys! {
        visit_str: &str, visit_bool: bool, visit_i64: i64, visit_i128: i128, visit_u64: u64,
        visit_u128: u128, visit_f64: f64, visit_char: char
    }
}

/// A component type's name in entity `id`; returns what it names.
struct ComponentKey<'a, 'w> {
    load: &'a mut Load<'w>,
    id: EntityId,
}

impl<'de, 'w> DeserializeSeed<'de> for ComponentKey<'_, 'w> {
    type Value = ComponentNamed<'w>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        let item = self.load.enter()?;
        let id = self.id;
        let load = self.load;
        let found = deserializer.deserialize_identifier(Text(|name: &str| {
            if let Some(&(cached_name, component)) =
                load.name_cache.iter().find(|&&(n, _)| n == name)
            {
                return Ok(ComponentNamed::Known(component, cached_name, item));
            }
            let world = load.world;
            let types = load.types;
            let about = |error| about(error, "load", Named::Id(id), name, "");
            if load.unknown != Unknown::Refuse && world.named(name).is_err() {
                return Ok(ComponentNamed::Unknown(name.to_owned()));
            }
            let component = world.named(name).map_err(|error| {
                let message = format!(
                    "{error}; a game registers its types with `World::register` before it loads \
                     a scene of them"
                );
                about(error.with_message(message))
            })?;
            let entry = load.cached_comp(component);
            let canonical = world.components.name(component);
            if !entry.opaque_or_ro_checked {
                if world.components.ty(component).is_opaque(types) {
                    let error = Error::new(
                        codes::REFLECT_OPAQUE,
                        "it's opaque, so scenes leave it out, and code gives it",
                    );
                    return Err(about(error));
                }
                if Some(component) == load.model_node_id {
                    let error = Error::new(
                        codes::REFLECT_READ_ONLY,
                        "the world keeps it, as it spawns a model's nodes under the model's root, \
                         which a scene names alone",
                    );
                    return Err(about(error));
                }
                if load.prefab
                    && let Some(kept) = world.components.read_only(component)
                {
                    return Err(about(Error::new(codes::REFLECT_READ_ONLY, kept.set)));
                }
                load.comp_cache[component.0 as usize]
                    .as_mut()
                    .expect("populated above")
                    .opaque_or_ro_checked = true;
                if load.name_cache.len() < 32 {
                    load.name_cache.push((canonical, component));
                }
            }
            Ok(ComponentNamed::Known(component, canonical, item))
        }))?;
        found.map_err(|error| load.refuse(item, error))
    }
}

/// A component's value streamed directly into [`Staging`], returning `(entry_index, item)`, or
/// `None` for one left out as its type doesn't take it ([`Unknown::Drop`]).
struct Top<'a, 'w> {
    load: &'a mut Load<'w>,
    staging: &'a mut Staging,
    component: ComponentId,
}

impl<'de> DeserializeSeed<'de> for Top<'_, '_> {
    type Value = Option<(u32, u32)>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        let item = self.load.enter()?;
        let world = self.load.world;
        let entry_idx =
            u32::try_from(self.staging.entries.len()).expect("fewer than 2^32 staged components");
        let skip = self.load.skip_storage();
        let (row, mut unmakeable) = if skip {
            (u32::MAX, None)
        } else {
            self.staging
                .push_placeholder_row(self.component, &world.components)
        };

        let cached = self.load.cached_comp(self.component);
        if let Some(fields) = cached.struct_fields {
            // Entered like `Read` enters it, a level deep.
            self.load.enter()?;
            let mut target = if skip || unmakeable.is_some() {
                PartsTarget::Sink
            } else {
                PartsTarget::Column(self.staging.column_mut(self.component), row as usize)
            };
            let (load, target) = (&mut *self.load, &mut target);
            let depth = 1;
            let given = if load.unknown == Unknown::Drop {
                let text = <&RawValue>::deserialize(deserializer)?.get_ron();
                load.fit(text, |load, value| {
                    let seed = Fields {
                        load,
                        target,
                        fields,
                        depth,
                    };
                    value.deserialize_struct("", &[], seed)
                })?
            } else {
                let seed = Fields {
                    load,
                    target,
                    fields,
                    depth,
                };
                Some(deserializer.deserialize_struct("", &[], seed)?)
            };
            let Some(given) = given else {
                if row != u32::MAX {
                    self.staging.column_mut(self.component).pop();
                }
                return Ok(None);
            };
            let pushed_idx = self
                .staging
                .push_entry(self.component, row, item, given, unmakeable);
            debug_assert_eq!(pushed_idx, entry_idx);
            return Ok(Some((entry_idx, item)));
        }

        let ty = world.components.ty(self.component);
        let target = if skip || unmakeable.is_some() {
            None
        } else {
            self.staging
                .column_mut(self.component)
                .row_mut(row as usize)
        };
        let fits = Fitting(Read {
            load: &mut *self.load,
            target,
            ty: &ty,
            meta: &NO_HINTS,
            depth: 1,
        })
        .deserialize(deserializer)?;
        if !fits {
            if row != u32::MAX {
                self.staging.column_mut(self.component).pop();
            }
            return Ok(None);
        }
        // A whole value takes none of a prefab's fields, so an unmakeable opaque type is refused
        // where it's read.
        if let Some(error) = unmakeable.take() {
            return Err(self.load.refuse(item, error));
        }
        let pushed_idx =
            self.staging
                .push_entry(self.component, row, item, FieldMask::Inline(0), None);
        debug_assert_eq!(pushed_idx, entry_idx);
        Ok(Some((entry_idx, item)))
    }
}

/// Destination for a struct's or enum variant's fields in place.
enum PartsTarget<'a> {
    Column(&'a mut dyn AnyColumn, usize),
    Struct(&'a mut dyn Reflect),
    Variant(&'a mut dyn Reflect),
    Sink,
}

impl PartsTarget<'_> {
    fn part_mut(&mut self, index: u32) -> Option<&mut dyn Reflect> {
        match self {
            Self::Column(column, row) => column.part_mut(*row, index),
            Self::Struct(target) => target.part_mut(index),
            Self::Variant(target) => target.variant_part_mut(index),
            Self::Sink => None,
        }
    }
}

/// Fills any non-opaque fields not marked in `given` with their field defaults at `item`.
fn set_missing_defaults<E: de::Error>(
    load: &mut Load<'_>,
    item: u32,
    fields: &[Field],
    given: &FieldMask,
    mut target: PartsTarget<'_>,
) -> Result<(), E> {
    let types = load.types;
    for (i, field) in fields.iter().enumerate() {
        if given.get(i) || field.ty.is_opaque(types) {
            continue;
        }
        set_default(load, item, field, target.part_mut(i as u32))?;
    }
    Ok(())
}

/// Sets `part`, if there is one, to `field`'s default at `item`.
fn set_default<E: de::Error>(
    load: &mut Load<'_>,
    item: u32,
    field: &Field,
    part: Option<&mut dyn Reflect>,
) -> Result<(), E> {
    let types = load.types;
    let result = match part {
        Some(part) => types.set_field_default_in_place(part, field).map(drop),
        None => types.field_default(field).map(drop),
    };
    result.map_err(|error| {
        let missing = Error::new(
            codes::REFLECT_MISSING_FIELD,
            format!(
                "field `{}` isn't given, and has no default to start from: {error}",
                field.name
            ),
        );
        load.refuse(item, missing)
    })
}

/// A value of type `ty`, `depth` levels deep, with the hints `meta` of its field, written in place
/// into `target`.
struct Read<'m, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: Option<&'t mut dyn Reflect>,
    ty: &'f Type,
    meta: &'f Meta,
    depth: u32,
}

/// A [`Read`] of a part, which says whether it fit.
///
/// It always does, or is refused, unless the parse reads past what doesn't fit
/// ([`Unknown::Drop`]). Then whatever holds the part does what a load of an earlier build's world
/// does: a field or an array's element takes its default, an option is none, and a list's element
/// or a component is left out. Like that load, it takes a whole float as an integer, and a variant
/// by its name, whether it has fields or had them.
struct Fitting<'m, 't, 'f, 'w>(Read<'m, 't, 'f, 'w>);

impl<'de> DeserializeSeed<'de> for Fitting<'_, '_, '_, '_> {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<bool, D::Error> {
        if self.0.load.unknown != Unknown::Drop {
            self.0.deserialize(deserializer)?;
            return Ok(true);
        }
        let Read {
            load,
            mut target,
            ty,
            meta,
            depth,
        } = self.0;
        let text = <&RawValue>::deserialize(deserializer)?.get_ron();
        let mut fits = |load: &mut Load<'_>, text: &str| {
            let read = load.fit::<_, D::Error>(text, |load, value| {
                Read {
                    load,
                    target: target.as_deref_mut(),
                    ty,
                    meta,
                    depth,
                }
                .deserialize(value)
            })?;
            Ok(read.is_some())
        };
        if fits(load, text)? {
            return Ok(true);
        }
        let text = text.trim();
        let now = match ty {
            Type::Int { .. } => text.parse().ok().and_then(whole).map(|n| n.to_string()),
            Type::Named(_) => Some(match text.split_once('(') {
                Some((variant, _)) => variant.to_owned(),
                None => format!("{text}()"),
            }),
            _ => None,
        };
        let Some(now) = now else {
            return Ok(false);
        };
        let after = load.items;
        let fits = fits(load, &now)?;
        load.items = after;
        Ok(fits)
    }
}

/// A vector's components' type.
static F32: Type = Type::F32;
static F64: Type = Type::F64;

impl<'de> DeserializeSeed<'de> for Read<'_, '_, '_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        let Self {
            load,
            mut target,
            ty,
            meta,
            depth,
        } = self;
        let item = load.enter()?;
        if depth > MAX_DEPTH {
            let error = Error::new(
                codes::SCENE_TOO_DEEP,
                format!("it's more than {MAX_DEPTH} levels deep, the most a scene nests"),
            );
            return Err(load.refuse(item, error));
        }
        let types = load.types;
        match ty {
            Type::Bool
            | Type::Int { .. }
            | Type::F32
            | Type::F64
            | Type::String
            | Type::Entity
            | Type::Texture
            | Type::Model
            | Type::Font
            | Type::Prefab => {
                let leaf = Leaf {
                    load,
                    target,
                    item,
                    ty,
                    meta,
                };
                match ty {
                    Type::Bool => deserializer.deserialize_bool(leaf),
                    Type::Int { signed: true, .. } => deserializer.deserialize_i64(leaf),
                    Type::Int { .. } => deserializer.deserialize_u64(leaf),
                    Type::F32 => deserializer.deserialize_f32(leaf),
                    Type::F64 => deserializer.deserialize_f64(leaf),
                    _ => deserializer.deserialize_str(leaf),
                }
            }
            Type::Vec2 | Type::Vec3 | Type::Vec4 | Type::DVec3 | Type::Quat => {
                let vector = Vector {
                    load,
                    target,
                    item,
                    ty,
                    meta,
                };
                deserializer.deserialize_tuple(vector.len(), vector)
            }
            Type::Option(inner) => deserializer.deserialize_option(Optional {
                load,
                target,
                item,
                inner,
                meta,
                depth,
            }),
            Type::List(inner) | Type::Array(inner, _) => {
                let len = match ty {
                    &Type::Array(_, len) => Some(len),
                    _ => None,
                };
                deserializer.deserialize_seq(List {
                    load,
                    target,
                    item,
                    inner,
                    meta,
                    depth,
                    len,
                })
            }
            &Type::Named(index) => match &types.info(index).shape {
                Shape::Struct {
                    fields,
                    tuple: false,
                } => {
                    let mut parts_target = match target.as_deref_mut() {
                        Some(t) => PartsTarget::Struct(t),
                        None => PartsTarget::Sink,
                    };
                    let named = Fields {
                        load: &mut *load,
                        target: &mut parts_target,
                        fields,
                        depth,
                    };
                    let given = deserializer.deserialize_struct("", &[], named)?;
                    set_missing_defaults(load, item, fields, &given, parts_target)?;
                    if let Some(t) = target
                        && let Err(error) = t.validate()
                    {
                        return Err(load.refuse(item, error));
                    }
                    Ok(())
                }
                Shape::Struct {
                    fields,
                    tuple: true,
                } => {
                    let len = saved(types, fields).count();
                    let parts_target = match target.as_deref_mut() {
                        Some(t) => PartsTarget::Struct(t),
                        None => PartsTarget::Sink,
                    };
                    let parts = Parts {
                        load: &mut *load,
                        target: parts_target,
                        item,
                        fields,
                        depth,
                    };
                    deserializer.deserialize_tuple_struct("", len, parts)?;
                    if let Some(t) = target
                        && let Err(error) = t.validate()
                    {
                        return Err(load.refuse(item, error));
                    }
                    Ok(())
                }
                Shape::Enum(variants) => {
                    let choice = Choice {
                        load,
                        target,
                        item,
                        variants,
                        depth,
                    };
                    deserializer.deserialize_enum("", &[], choice)
                }
                Shape::Opaque => Err(load.refuse(item, opaque())),
            },
            Type::Opaque => Err(load.refuse(item, opaque())),
        }
    }
}

fn opaque() -> Error {
    Error::new(
        codes::REFLECT_OPAQUE,
        "it's opaque, so scenes leave it out, and it's made as its type's base has it",
    )
}

/// The saved (not opaque) fields of `fields`, with their indices.
fn saved<'f>(types: &Types, fields: &'f [Field]) -> impl Iterator<Item = (usize, &'f Field)> {
    let saved = fields.iter().enumerate();
    saved.filter(move |(_, field)| !field.ty.is_opaque(types))
}

/// A number, bool, string or reference.
struct Leaf<'m, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: Option<&'t mut dyn Reflect>,
    item: u32,
    ty: &'f Type,
    meta: &'f Meta,
}

impl Leaf<'_, '_, '_, '_> {
    fn write_scalar<E: de::Error>(self, value: Value) -> Result<(), E> {
        if self.load.unknown != Unknown::Drop
            && let Err(error) = reflect::check(self.load.types, self.ty, self.meta, &value)
        {
            return Err(self.load.refuse(self.item, error));
        }
        if let Some(target) = self.target
            && let Err(error) = target.set_value(&value)
        {
            return Err(self.load.refuse(self.item, error));
        }
        Ok(())
    }

    fn integer<E: de::Error>(self, n: i128, value: Value) -> Result<(), E> {
        let &Type::Int { bits, signed } = self.ty else {
            unreachable!("an integer is read for an integer's type");
        };
        let (min, max, sign) = match signed {
            true => (-(1i128 << (bits - 1)), (1i128 << (bits - 1)) - 1, 'i'),
            false => (0, (1i128 << bits) - 1, 'u'),
        };
        if !(min..=max).contains(&n) {
            let error = Error::new(
                codes::REFLECT_OUT_OF_RANGE,
                format!("{n} doesn't fit {sign}{bits}, from {min} to {max}"),
            );
            return Err(self.load.refuse(self.item, error));
        }
        self.write_scalar(value)
    }
}

impl Visitor<'_> for Leaf<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "a value of {:?}", self.ty)
    }

    fn visit_bool<E: de::Error>(self, b: bool) -> Result<(), E> {
        if let Some(target) = self.target
            && let Err(error) = target.set_value(&Value::Bool(b))
        {
            return Err(self.load.refuse(self.item, error));
        }
        Ok(())
    }

    fn visit_i64<E: de::Error>(self, n: i64) -> Result<(), E> {
        self.integer(n.into(), Value::Int(n))
    }

    fn visit_u64<E: de::Error>(self, n: u64) -> Result<(), E> {
        self.integer(n.into(), Value::UInt(n))
    }

    fn visit_f32<E: de::Error>(self, x: f32) -> Result<(), E> {
        self.write_scalar(Value::F32(x))
    }

    fn visit_f64<E: de::Error>(self, x: f64) -> Result<(), E> {
        self.write_scalar(Value::F64(x))
    }

    fn visit_str<E: de::Error>(self, text: &str) -> Result<(), E> {
        match self.ty {
            Type::Entity => {
                let id = text
                    .parse::<EntityId>()
                    .map_err(|error| self.load.refuse(self.item, error))?;
                let handle = self.load.reference(id, self.item);
                if let Some(target) = self.target
                    && let Err(error) = target.set_value(&Value::Entity(handle))
                {
                    return Err(self.load.refuse(self.item, error));
                }
                Ok(())
            }
            Type::Texture | Type::Model | Type::Font | Type::Prefab => {
                let assets = self.load.world.assets();
                if let Collect::Refs(refs) = &mut self.load.collect {
                    match self.ty {
                        Type::Texture => {
                            if let Some(texture) = assets.texture(text) {
                                refs.textures.push(texture);
                            }
                        }
                        Type::Model => {
                            if let Some(model) = assets.model(text) {
                                refs.models.push(model);
                            }
                        }
                        Type::Prefab => {
                            if let Some(prefab) = assets.prefab(text) {
                                refs.prefabs.push(prefab);
                            }
                        }
                        _ => {}
                    }
                    return Ok(());
                }
                if let Collect::Refused(refuses, refused) = &mut self.load.collect {
                    let named = SceneName::Asset(match self.ty {
                        Type::Texture => Asset::Texture(text),
                        Type::Model => Asset::Model(text),
                        Type::Prefab => Asset::Prefab(text),
                        _ => Asset::Font(text),
                    });
                    refused.extend(refuses(named).map(|error| (self.item, None, error)));
                    return Ok(());
                }
                let collecting = matches!(self.load.collect, Collect::Missing(_));
                let (found, asset, code) = match self.ty {
                    Type::Texture => {
                        let found = if collecting {
                            assets.live_texture(text)
                        } else {
                            assets.texture(text)
                        }
                        .map(Value::Texture);
                        (found, Asset::Texture(text), codes::ASSET_NO_TEXTURE)
                    }
                    Type::Model => {
                        let found = if collecting {
                            assets.live_model(text)
                        } else {
                            assets.model(text)
                        }
                        .map(Value::Model);
                        (found, Asset::Model(text), codes::ASSET_NO_MODEL)
                    }
                    Type::Prefab => {
                        let found = assets.prefab(text).map(Value::Prefab);
                        (found, Asset::Prefab(text), codes::ASSET_NO_PREFAB)
                    }
                    _ => {
                        let found = assets.font(text).map(Value::Font);
                        (found, Asset::Font(text), codes::ASSET_NO_FONT)
                    }
                };
                let value = match (found, &mut self.load.collect) {
                    (Some(value), _) => {
                        if let &Value::Prefab(prefab) = &value
                            && !self.load.prefabs.contains(&prefab)
                        {
                            self.load.prefabs.push(prefab);
                        }
                        value
                    }
                    (None, Collect::Missing(missing)) => {
                        if !missing.iter().any(|named| named.as_deref() == asset) {
                            missing.push(asset.owned());
                        }
                        // Placeholders: a read that gathers names builds nothing.
                        match asset {
                            Asset::Texture(_) => Value::Texture(Texture::WHITE),
                            Asset::Model(_) => Value::Model(Model::new(0)),
                            Asset::Font(_) => Value::Font(Font::new(0)),
                            Asset::Prefab(_) => Value::Prefab(Prefab::new(0)),
                        }
                    }
                    (None, Collect::None | Collect::Refs(_) | Collect::Refused(..)) => {
                        let kind = asset.kind();
                        let mut message = assets.not_found(kind, text);
                        if !assets.has_failed(text) {
                            message += &format!(
                                ": a scene that `Context::load_scene_file` or the tool API loads \
                                 has the {kind}s it names loaded first, but one a layer loads \
                                 into a world itself finds only those loaded already"
                            );
                        }
                        let about = crate::registry::about_asset(text);
                        let error = Error::new(code, message).with_about(about);
                        return Err(self.load.refuse(self.item, error));
                    }
                };
                if let Some(target) = self.target
                    && let Err(error) = target.set_value(&value)
                {
                    return Err(self.load.refuse(self.item, error));
                }
                Ok(())
            }
            _ => {
                if let Some(target) = self.target
                    && let Err(error) = target.set_str(text)
                {
                    return Err(self.load.refuse(self.item, error));
                }
                Ok(())
            }
        }
    }

    fn visit_string<E: de::Error>(self, text: String) -> Result<(), E> {
        self.visit_str(&text)
    }
}

/// Concrete `f32` vector-component seed bypassing `Read` / `dyn Reflect` while preserving item
/// numbering and range checks.
struct ScalarF32<'m, 'f, 'w> {
    load: &'m mut Load<'w>,
    meta: &'f Meta,
}

impl<'de> DeserializeSeed<'de> for ScalarF32<'_, '_, '_> {
    type Value = f32;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<f32, D::Error> {
        let item = self.load.enter()?;
        deserializer.deserialize_f32(ScalarF32Visitor {
            load: self.load,
            meta: self.meta,
            item,
        })
    }
}

struct ScalarF32Visitor<'m, 'f, 'w> {
    load: &'m mut Load<'w>,
    meta: &'f Meta,
    item: u32,
}

impl Visitor<'_> for ScalarF32Visitor<'_, '_, '_> {
    type Value = f32;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a value of F32")
    }

    fn visit_f32<E: de::Error>(self, x: f32) -> Result<f32, E> {
        if (self.meta.min.is_some() || self.meta.max.is_some())
            && self.load.unknown != Unknown::Drop
            && let Err(error) = reflect::check(self.load.types, &F32, self.meta, &Value::F32(x))
        {
            return Err(self.load.refuse(self.item, error));
        }
        Ok(x)
    }
}

/// Concrete `f64` vector-component seed bypassing `Read` / `dyn Reflect` while preserving item
/// numbering and range checks.
struct ScalarF64<'m, 'f, 'w> {
    load: &'m mut Load<'w>,
    meta: &'f Meta,
}

impl<'de> DeserializeSeed<'de> for ScalarF64<'_, '_, '_> {
    type Value = f64;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<f64, D::Error> {
        let item = self.load.enter()?;
        deserializer.deserialize_f64(ScalarF64Visitor {
            load: self.load,
            meta: self.meta,
            item,
        })
    }
}

struct ScalarF64Visitor<'m, 'f, 'w> {
    load: &'m mut Load<'w>,
    meta: &'f Meta,
    item: u32,
}

impl Visitor<'_> for ScalarF64Visitor<'_, '_, '_> {
    type Value = f64;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a value of F64")
    }

    fn visit_f64<E: de::Error>(self, x: f64) -> Result<f64, E> {
        if (self.meta.min.is_some() || self.meta.max.is_some())
            && self.load.unknown != Unknown::Drop
            && let Err(error) = reflect::check(self.load.types, &F64, self.meta, &Value::F64(x))
        {
            return Err(self.load.refuse(self.item, error));
        }
        Ok(x)
    }
}

struct Vector<'m, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: Option<&'t mut dyn Reflect>,
    item: u32,
    ty: &'f Type,
    meta: &'f Meta,
}

impl Vector<'_, '_, '_, '_> {
    fn len(&self) -> usize {
        match self.ty {
            Type::Vec2 => 2,
            Type::Vec3 | Type::DVec3 => 3,
            _ => 4,
        }
    }
}

impl<'de> Visitor<'de> for Vector<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} components", self.len())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let len = self.len();
        let what = match self.ty {
            Type::Vec2 => "a Vec2",
            Type::Vec3 => "a Vec3",
            Type::Vec4 => "a Vec4",
            Type::DVec3 => "a DVec3",
            _ => "a quaternion",
        };
        if *self.ty == Type::DVec3 {
            let mut xs = [0.0f64; 3];
            for (i, x) in xs.iter_mut().enumerate() {
                let seed = ScalarF64 {
                    load: &mut *self.load,
                    meta: self.meta,
                };
                let step = reflect::COMPONENTS[i];
                let Some(val) = seq
                    .next_element_seed(seed)
                    .inspect_err(within!(self.load, step))?
                else {
                    let error = Error::new(
                        codes::REFLECT_WRONG_LENGTH,
                        format!("{what} has {len} components, but it's given {i}"),
                    );
                    return Err(self.load.refuse(self.item, error));
                };
                *x = val;
            }
            seq.next_element_seed(Extra(&mut *self.load, || {
                Error::new(
                    codes::REFLECT_WRONG_LENGTH,
                    format!("{what} has {len} components, but it's given more"),
                )
            }))?;
            if let Some(target) = self.target
                && let Err(error) = target.set_value(&Value::DVec3(DVec3::from_array(xs)))
            {
                return Err(self.load.refuse(self.item, error));
            }
            return Ok(());
        }

        // Read directly as f32 so each component's text rounds once.
        let mut xs = [0.0f32; 4];
        for (i, x) in xs[..len].iter_mut().enumerate() {
            let seed = ScalarF32 {
                load: &mut *self.load,
                meta: self.meta,
            };
            let step = reflect::COMPONENTS[i];
            let Some(val) = seq
                .next_element_seed(seed)
                .inspect_err(within!(self.load, step))?
            else {
                let error = Error::new(
                    codes::REFLECT_WRONG_LENGTH,
                    format!("{what} has {len} components, but it's given {i}"),
                );
                return Err(self.load.refuse(self.item, error));
            };
            *x = val;
        }
        seq.next_element_seed(Extra(&mut *self.load, || {
            Error::new(
                codes::REFLECT_WRONG_LENGTH,
                format!("{what} has {len} components, but it's given more"),
            )
        }))?;
        let value = match self.ty {
            Type::Vec2 => Value::Vec2(Vec2::new(xs[0], xs[1])),
            Type::Vec3 => Value::Vec3(Vec3::new(xs[0], xs[1], xs[2])),
            Type::Vec4 => Value::Vec4(Vec4::from_array(xs)),
            _ => Value::Quat(Quat::from_array(xs)),
        };
        if let Value::Quat(_) = value
            && let Err(error) = Quat::from_value(&value)
        {
            return Err(self.load.refuse(self.item, error));
        }
        if let Some(target) = self.target
            && let Err(error) = target.set_value(&value)
        {
            return Err(self.load.refuse(self.item, error));
        }
        Ok(())
    }
}

struct Optional<'m, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: Option<&'t mut dyn Reflect>,
    item: u32,
    inner: &'f Type,
    meta: &'f Meta,
    depth: u32,
}

impl<'de> Visitor<'de> for Optional<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("`None` or `Some(..)`")
    }

    fn visit_none<E: de::Error>(self) -> Result<(), E> {
        if let Some(target) = self.target
            && let Err(error) = target.set_none()
        {
            return Err(self.load.refuse(self.item, error));
        }
        Ok(())
    }

    fn visit_some<D: Deserializer<'de>>(mut self, deserializer: D) -> Result<(), D::Error> {
        let mut unmakeable = None;
        let inner_target = match self.target.as_deref_mut() {
            Some(target) => match target.set_some() {
                Ok(inner) => Some(inner),
                Err(error) => {
                    unmakeable = Some(error);
                    None
                }
            },
            None => None,
        };
        let next_item = self.load.items + 1;
        let fits = Fitting(Read {
            load: &mut *self.load,
            target: inner_target,
            ty: self.inner,
            meta: self.meta,
            depth: self.depth + 1,
        })
        .deserialize(deserializer)?;
        if let Some(error) = unmakeable {
            return Err(self.load.refuse(next_item, error));
        }
        if fits { Ok(()) } else { self.visit_none() }
    }
}

/// A list's elements, or an array's `len`.
struct List<'m, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: Option<&'t mut dyn Reflect>,
    item: u32,
    inner: &'f Type,
    meta: &'f Meta,
    depth: u32,
    len: Option<u32>,
}

impl<'de> Visitor<'de> for List<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a list, `[...]`")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<(), A::Error> {
        if let Some(expected) = self.len {
            let mut count = 0usize;
            loop {
                let elem_target = if count < expected as usize {
                    self.target
                        .as_deref_mut()
                        .and_then(|t| t.part_mut(count as u32))
                } else {
                    None
                };
                let read = Fitting(Read {
                    load: &mut *self.load,
                    target: elem_target,
                    ty: self.inner,
                    meta: self.meta,
                    depth: self.depth + 1,
                });
                let Some(fits) = seq
                    .next_element_seed(read)
                    .inspect_err(within!(self.load, &format!("[{count}]")))?
                else {
                    break;
                };
                if !fits
                    && let Some(element) = self
                        .target
                        .as_deref_mut()
                        .and_then(|t| t.part_mut(count as u32))
                    && let Err(error) =
                        (self.load.types).set_default_in_place(element, self.inner, self.meta)
                {
                    return Err(self.load.refuse(self.item, error));
                }
                count += 1;
            }
            if self.load.unknown == Unknown::Drop {
                for at in count..expected as usize {
                    if let Some(element) = self
                        .target
                        .as_deref_mut()
                        .and_then(|t| t.part_mut(at as u32))
                        && let Err(error) =
                            (self.load.types).set_default_in_place(element, self.inner, self.meta)
                    {
                        return Err(self.load.refuse(self.item, error));
                    }
                }
            } else if count != expected as usize {
                let error = Error::new(
                    codes::REFLECT_WRONG_LENGTH,
                    format!("an array of {expected} is given {count} elements"),
                );
                return Err(self.load.refuse(self.item, error));
            }
            return Ok(());
        }

        let mut list = self.target.and_then(Reflect::as_list_mut);
        if let Some(list) = &mut list {
            list.begin(0);
        }
        let mut i = 0usize;
        loop {
            let seed = ListElement {
                load: &mut *self.load,
                list: list.as_mut(),
                list_item: self.item,
                ty: self.inner,
                meta: self.meta,
                depth: self.depth + 1,
            };
            match seq
                .next_element_seed(seed)
                .inspect_err(within!(self.load, &format!("[{i}]")))?
            {
                Some(()) => i += 1,
                None => break,
            }
        }
        if let Some(mut list) = list {
            list.finish()
                .map_err(|error| self.load.refuse(self.item, error))?;
        }
        Ok(())
    }
}

struct ListElement<'m, 'l, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    list: Option<&'l mut ListTarget<'t>>,
    list_item: u32,
    ty: &'f Type,
    meta: &'f Meta,
    depth: u32,
}

impl<'de> DeserializeSeed<'de> for ListElement<'_, '_, '_, '_, '_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(mut self, deserializer: D) -> Result<(), D::Error> {
        let mut push_err = None;
        let elem_target = match self.list.as_deref_mut() {
            Some(list) => match list.push() {
                Ok(target) => Some(target),
                Err(error) => {
                    push_err = Some(error);
                    None
                }
            },
            None => None,
        };
        let next_item = self.load.items + 1;
        let fits = Fitting(Read {
            load: &mut *self.load,
            target: elem_target,
            ty: self.ty,
            meta: self.meta,
            depth: self.depth,
        })
        .deserialize(deserializer)?;
        if let Some(error) = push_err {
            return Err(self.load.refuse(next_item, error));
        }
        if let Some(list) = self.list {
            if !fits {
                list.pop();
                return Ok(());
            }
            list.end_element()
                .map_err(|error| self.load.refuse(self.list_item, error))?;
        }
        Ok(())
    }
}

/// Named fields written directly into `target`, returning a bitset of which fields were given.
struct Fields<'m, 'b, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: &'b mut PartsTarget<'t>,
    fields: &'f [Field],
    depth: u32,
}

impl<'de> Visitor<'de> for Fields<'_, '_, '_, '_, '_> {
    type Value = FieldMask;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("fields by name, `(name: value)`")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut given = FieldMask::new(self.fields.len());
        let mut next_field = 0usize;
        loop {
            let key = FieldKey {
                load: &mut *self.load,
                fields: self.fields,
                hint: next_field,
            };
            let (i, item) = match map.next_key_seed(key)? {
                Some(Some(named)) => named,
                Some(None) => {
                    map.next_value_seed(AnyValue(&mut *self.load))?;
                    continue;
                }
                None => break,
            };
            next_field = i + 1;
            let field = &self.fields[i];
            if given.set(i) {
                // An alias counts as the field's name.
                let by = match field.aliases {
                    [] => String::new(),
                    aliases => format!(" by its name or an alias, {}", reflect::list(aliases)),
                };
                let error = Error::new(
                    codes::REFLECT_DUPLICATE_FIELD,
                    format!(
                        "field `{}` is given twice{by}, but each field is given once",
                        field.name
                    ),
                );
                return Err(self.load.refuse(item, error));
            }
            let read = Fitting(Read {
                load: &mut *self.load,
                target: self.target.part_mut(i as u32),
                ty: &field.ty,
                meta: &field.meta,
                depth: self.depth + 1,
            });
            let fits = map
                .next_value_seed(read)
                .inspect_err(within!(self.load, &field.name))?;
            if !fits {
                set_default(self.load, item, field, self.target.part_mut(i as u32))?;
            }
        }
        Ok(given)
    }
}

/// A field's name, or one of its [`aliases`](Field::aliases); returns its index and item. `None`
/// for one there isn't, which isn't refused ([`Unknown::Drop`]).
struct FieldKey<'a, 'w> {
    load: &'a mut Load<'w>,
    fields: &'a [Field],
    hint: usize,
}

/// A current name wins over any alias. Canonical files give fields in order.
pub(super) fn field_index(fields: &[Field], name: &str, hint: usize) -> Option<usize> {
    fields
        .get(hint)
        .is_some_and(|field| field.name == name)
        .then_some(hint)
        .or_else(|| fields.iter().position(|field| field.name == name))
        .or_else(|| {
            fields
                .iter()
                .position(|field| field.aliases.contains(&name))
        })
}

impl<'de> DeserializeSeed<'de> for FieldKey<'_, '_> {
    type Value = Option<(usize, u32)>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        let item = self.load.enter()?;
        let (types, fields, hint) = (self.load.types, self.fields, self.hint);
        let drops = self.load.unknown == Unknown::Drop;
        let found = deserializer.deserialize_identifier(Text(|name: &str| {
            let Some(i) = field_index(fields, name, hint) else {
                if drops {
                    return Ok(None);
                }
                let names = reflect::list(saved(types, fields).map(|(_, field)| &field.name));
                return Err(Error::new(
                    codes::REFLECT_NO_FIELD,
                    format!("there's no field `{name}`; the fields are {names}"),
                ));
            };
            if fields[i].ty.is_opaque(types) {
                return Err(Error::new(
                    codes::REFLECT_OPAQUE,
                    format!(
                        "field `{name}` is opaque, so scenes leave it out, and it's made as its \
                         type's base has it"
                    ),
                ));
            }
            Ok(Some(i))
        }))?;
        let i = found.map_err(|error| self.load.refuse(item, error))?;
        Ok(i.map(|i| (i, item)))
    }
}

/// Tuple fields, by position, written directly into `target`.
struct Parts<'m, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: PartsTarget<'t>,
    item: u32,
    fields: &'f [Field],
    depth: u32,
}

impl<'de> Visitor<'de> for Parts<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("fields by position, `(value, value)`")
    }

    fn visit_seq<A: SeqAccess<'de>>(mut self, mut seq: A) -> Result<(), A::Error> {
        let types = self.load.types;
        let mut given = FieldMask::new(self.fields.len());
        for (i, field) in saved(types, self.fields) {
            let read = Fitting(Read {
                load: &mut *self.load,
                target: self.target.part_mut(i as u32),
                ty: &field.ty,
                meta: &field.meta,
                depth: self.depth + 1,
            });
            match seq
                .next_element_seed(read)
                .inspect_err(within!(self.load, &field.name))?
            {
                Some(fits) => {
                    if !fits {
                        let part = self.target.part_mut(i as u32);
                        set_default(self.load, self.item, field, part)?;
                    }
                    given.set(i);
                }
                // Those left out take their defaults, like a struct's fields.
                None => {
                    return set_missing_defaults(
                        self.load,
                        self.item,
                        self.fields,
                        &given,
                        self.target,
                    );
                }
            }
        }
        let fields = self.fields;
        if self.load.unknown == Unknown::Drop {
            while (seq.next_element_seed(AnyValue(&mut *self.load))?).is_some() {}
        }
        seq.next_element_seed(Extra(&mut *self.load, || {
            let names = reflect::list(saved(types, fields).map(|(_, field)| &field.name));
            Error::new(
                codes::REFLECT_NO_FIELD,
                format!("it's given more than its fields, {names}"),
            )
        }))?;
        set_missing_defaults(self.load, self.item, self.fields, &given, self.target)
    }
}

struct Choice<'m, 't, 'f, 'w> {
    load: &'m mut Load<'w>,
    target: Option<&'t mut dyn Reflect>,
    item: u32,
    variants: &'f [Variant],
    depth: u32,
}

impl<'de> Visitor<'de> for Choice<'_, '_, '_, '_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("a variant, by name")
    }

    fn visit_enum<A: EnumAccess<'de>>(mut self, data: A) -> Result<(), A::Error> {
        let key = VariantKey {
            load: &mut *self.load,
            variants: self.variants,
        };
        let (i, access) = data.variant_seed(key)?;
        let mut unmakeable = None;
        if let Some(target) = self.target.as_deref_mut()
            && let Err(error) = target.set_variant(i)
        {
            unmakeable = Some(error);
        }
        let variant = &self.variants[i];
        let len = saved(self.load.types, &variant.fields).count();
        let fields = &variant.fields;
        let parts_target = match (self.target.as_deref_mut(), &unmakeable) {
            (Some(target), None) => PartsTarget::Variant(target),
            _ => PartsTarget::Sink,
        };
        if len == 0 {
            access.unit_variant()?;
            set_missing_defaults(
                self.load,
                self.item,
                fields,
                &FieldMask::new(fields.len()),
                parts_target,
            )?;
        } else if variant.tuple {
            let parts = Parts {
                load: &mut *self.load,
                target: parts_target,
                item: self.item,
                fields,
                depth: self.depth,
            };
            access.tuple_variant(len, parts)?;
        } else {
            let mut target = parts_target;
            let named = Fields {
                load: &mut *self.load,
                target: &mut target,
                fields,
                depth: self.depth,
            };
            let given = access.struct_variant(&[], named)?;
            set_missing_defaults(self.load, self.item, fields, &given, target)?;
        }
        if let Some(error) = unmakeable {
            return Err(self.load.refuse(self.item, error));
        }
        if let Some(target) = self.target
            && let Err(error) = target.validate()
        {
            return Err(self.load.refuse(self.item, error));
        }
        Ok(())
    }
}

/// A variant's name; returns its index.
struct VariantKey<'a, 'w> {
    load: &'a mut Load<'w>,
    variants: &'a [Variant],
}

impl<'de> DeserializeSeed<'de> for VariantKey<'_, '_> {
    type Value = usize;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<usize, D::Error> {
        let item = self.load.enter()?;
        let variants = self.variants;
        let found = deserializer.deserialize_identifier(Text(|name: &str| {
            let found = variants.iter().position(|variant| variant.name == name);
            found.ok_or_else(|| {
                let names: Vec<&str> = variants.iter().map(|variant| &*variant.name).collect();
                reflect::no_variant(name, &names)
            })
        }))?;
        found.map_err(|error| self.load.refuse(item, error))
    }
}

#[cfg(test)]
mod read_only_tests {
    #[cfg(feature = "dev")]
    use std::sync::Arc;

    use crate::ecs::{Component, ReadOnly, Writable};
    use crate::{Reflect, Transform, World, WorldInternal, codes};

    #[derive(Clone, Copy, Debug, Default, PartialEq, Reflect)]
    struct EngineKept(u32);

    impl Component for EngineKept {
        fn read_only() -> Option<ReadOnly> {
            Some(ReadOnly {
                set: "the engine keeps it",
                given: "the engine gives it",
            })
        }
    }

    impl Writable for EngineKept {}

    #[test]
    fn prefab_loading_rejects_read_only_components() {
        let mut source = World::seeded(1);
        let entity = source.spawn((Transform::IDENTITY, EngineKept(7)));
        let text = source.save_scene(&[entity]).expect("scene saves");

        // Regular scenes still load read-only components (e.g., streamed cells holding `Fired`).
        let mut scene_world = World::seeded(2);
        scene_world.register::<Transform>().expect("registered");
        scene_world.register::<EngineKept>().expect("registered");
        let roots = scene_world.load_scene(&text).expect("scene loads");
        assert_eq!(
            scene_world.get::<EngineKept>(roots[0]),
            Some(&EngineKept(7))
        );

        // Prefab placement and template expansion refuse read-only components.
        let mut prefab_world = World::seeded(3);
        prefab_world.register::<Transform>().expect("registered");
        prefab_world.register::<EngineKept>().expect("registered");
        let error = prefab_world
            .place_prefab(&text, None)
            .expect_err("prefab refuses read-only component");
        assert_eq!(error.code(), codes::REFLECT_READ_ONLY, "{error}");

        let bad = prefab_world.assets_mut().add_prefab(
            "bad.prefab".into(),
            "bad.prefab".into(),
            Some(text.as_str().into()),
        );
        let error = bad
            .spawn(&mut prefab_world, Transform::IDENTITY)
            .expect_err("spawning prefab refuses read-only component");
        assert_eq!(error.code(), codes::REFLECT_READ_ONLY, "{error}");

        #[cfg(feature = "dev")]
        {
            let error = source
                .save_prefab(entity)
                .expect_err("saving prefab refuses read-only component");
            assert_eq!(error.code(), codes::REFLECT_READ_ONLY, "{error}");

            let good_text = "(entities: {\"0000000000000001\": (Transform: ())})\n";
            let good = prefab_world.assets_mut().add_prefab(
                "good.prefab".into(),
                "good.prefab".into(),
                Some(good_text.into()),
            );
            good.spawn(&mut prefab_world, Transform::IDENTITY)
                .expect("valid prefab spawns");
            let updated: Arc<str> = text.into();
            let error = prefab_world
                .refits(good, &updated)
                .err()
                .expect("refit refuses read-only component");
            assert_eq!(error.code(), codes::REFLECT_READ_ONLY, "{error}");
        }
    }
}
