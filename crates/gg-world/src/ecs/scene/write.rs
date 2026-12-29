//! The canonical writer: a scene's text as the engine writes it.
//!
//! The text's bytes depend only on the entities, never on a library's formatting, line endings or
//! a Rust release's escapes.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::mem;

use gg_core::{Error, Result};

use super::{Expanding, MAX_DEPTH, NO_HINTS};
use crate::codes;
use crate::ecs::by_name::about;
use crate::ecs::diff::same;
use crate::ecs::id::Named;
use crate::ecs::prefab::Claims;
use crate::ecs::table::{AnyColumn, ComponentId};
use crate::ecs::{Entity, EntityId, Parent, World};
use crate::reflect::{self, Field, Shape, Type, Types, Value};
use crate::{ModelNode, PrefabRoot};

/// RON's words, which a scene writes raw as names (`r#None`), like `ron` does.
///
/// So a reader without the types never takes a name for a value.
const WORDS: [&str; 10] = [
    "true", "false", "Some", "None", "inf", "inff32", "inff64", "NaN", "NaNf32", "NaNf64",
];

/// A reference a save left out: entity `entity`'s component `component` referred to `to`, which
/// isn't alive.
pub struct Gone {
    pub entity: EntityId,
    pub component: String,
    pub to: Entity,
    pub(crate) held: Held,
}

/// What held a reference to an entity not alive. It says what a save did with the reference.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Held {
    /// An `Option`, saved as `None`.
    Option,
    /// A list, saved without the reference.
    List,
    /// A bare field or an array: the component isn't saved.
    Bare,
}

impl Gone {
    /// What the save did with it, for a warning: "holds `None` there".
    pub fn saved_as(&self) -> &'static str {
        match self.held {
            Held::Option => "holds `None` there",
            Held::List => "leaves it out of the list",
            Held::Bare => "leaves the component out",
        }
    }
}

/// `roots`, and their descendants if `descendants`, as [`World::save_scene`] says, with the
/// references it saved as `None`.
pub(super) fn save(
    world: &World,
    roots: &[Entity],
    descendants: bool,
) -> Result<(String, Vec<Gone>)> {
    let mut saved = Vec::new();
    let claims = collect_saved(world, roots, descendants, &mut saved)?;
    let mut writer = Writer {
        world,
        types: world.types(),
        saved: &saved,
        claims: &claims,
        skip_on_roots: None,
        out: String::new(),
        built: HashMap::new(),
        at: None,
        gone: Vec::new(),
        bare: None,
    };
    writer.scene()?;
    Ok((writer.out, writer.gone))
}

fn collect_saved(
    world: &World,
    roots: &[Entity],
    descendants: bool,
    saved: &mut Vec<(EntityId, Entity)>,
) -> Result<Claims> {
    for &root in roots {
        world.locate(root)?;
        world.not_a_node(root)?;
    }
    // Each once.
    saved.clear();
    let mut seen = HashSet::new();
    let mut next = roots.to_vec();
    while let Some(entity) = next.pop() {
        if seen.insert(entity) {
            saved.push((world.id(entity).expect("a saved entity is alive"), entity));
            if descendants {
                for child in world.children(entity).expect("a saved entity is alive") {
                    match world.get::<ModelNode>(child) {
                        Some(_) => only_nodes(world, child)?,
                        None => next.push(child),
                    }
                }
            }
        }
    }
    let claims = instances(world, saved)?;
    // In the order of their IDs.
    saved.sort_unstable_by_key(|&(id, _)| id);
    Ok(claims)
}

/// Saves cell `roots` and their descendants directly without [`crate::Streamed`] on the roots,
/// returning the canonical text and whether any saved entity holds entity references.
#[cfg(feature = "dev")]
pub(crate) fn save_cell_roots(
    world: &World,
    roots: &[Entity],
    members: Option<&mut Vec<Entity>>,
) -> Result<(String, bool)> {
    let mut saved = Vec::new();
    let claims = collect_saved(world, roots, true, &mut saved)?;
    let skip_on_roots = world.component::<crate::Streamed>().map(|id| (id, roots));
    let mut writer = Writer {
        world,
        types: world.types(),
        saved: &saved,
        claims: &claims,
        skip_on_roots,
        out: String::new(),
        built: HashMap::new(),
        at: None,
        gone: Vec::new(),
        bare: None,
    };
    writer.scene()?;
    let mut entity_types = HashMap::new();
    let reads_entities = saved
        .iter()
        .any(|&(_, entity)| entity_reads_entities(world, entity, &mut entity_types));
    if let Some(out_members) = members {
        out_members.clear();
        out_members.extend(saved.iter().map(|&(_, entity)| entity));
    }
    if !writer.gone.is_empty() && !claims.instances.is_empty() {
        let text = crate::cell_state::WorldCellsInternal::cell_canonical(world, &writer.out)?;
        return Ok((text, reads_entities));
    }
    Ok((writer.out, reads_entities))
}

#[cfg(feature = "dev")]
fn type_has_entity(types: &Types, ty: &Type, seen: &mut Vec<reflect::TypeIndex>) -> bool {
    match ty {
        Type::Entity => true,
        Type::Option(inner) | Type::List(inner) | Type::Array(inner, _) => {
            type_has_entity(types, inner, seen)
        }
        &Type::Named(index) => {
            if seen.contains(&index) {
                return false;
            }
            seen.push(index);
            match &types.info(index).shape {
                Shape::Struct { fields, .. } => fields
                    .iter()
                    .any(|f| !f.ty.is_opaque(types) && type_has_entity(types, &f.ty, seen)),
                Shape::Enum(variants) => variants.iter().any(|v| {
                    v.fields
                        .iter()
                        .any(|f| !f.ty.is_opaque(types) && type_has_entity(types, &f.ty, seen))
                }),
                Shape::Opaque => false,
            }
        }
        _ => false,
    }
}

#[cfg(feature = "dev")]
fn entity_reads_entities(
    world: &World,
    entity: Entity,
    cache: &mut HashMap<ComponentId, (u64, bool)>,
) -> bool {
    let at = world.location(entity).expect("a saved entity is alive");
    let table = &world.tables[at.table as usize];
    let parent = world.component::<Parent>();
    let rev = world.components.revision();
    let types = world.types();
    for &component in table.components() {
        if Some(component) == parent {
            continue;
        }
        let ty = world.components.ty(component);
        if ty.is_opaque(types) {
            continue;
        }
        let has = match cache.get(&component) {
            Some(&(at_rev, has)) if at_rev == rev => has,
            _ => {
                let has = type_has_entity(types, &ty, &mut Vec::new());
                cache.insert(component, (rev, has));
                has
            }
        };
        if has {
            return true;
        }
    }
    false
}

/// Per-entity canonical blocks and syntactic IDs of an open scene file's baseline text.
#[cfg(feature = "dev")]
#[doc(hidden)]
pub struct SceneBaseline {
    file_ids: Vec<EntityId>,
    loaded: Option<LoadedBaseline>,
}

#[cfg(feature = "dev")]
struct LoadedBaseline {
    saved_ids: Vec<EntityId>,
    blocks: Vec<Box<str>>,
}

#[cfg(feature = "dev")]
impl SceneBaseline {
    /// Parses `text`'s syntactic IDs and builds per-entity canonical blocks in a scratch world.
    pub fn build(world: &World, text: &str) -> Self {
        let mut file_ids = super::read::ids(text).unwrap_or_default();
        file_ids.sort_unstable();
        file_ids.dedup();
        let loaded = (|| -> Result<LoadedBaseline> {
            let mut scratch = world.scratch();
            let roots = scratch.load_scene(text)?;
            let mut saved = Vec::new();
            let claims = collect_saved(&scratch, &roots, true, &mut saved)?;
            let mut writer = Writer {
                world: &scratch,
                types: scratch.types(),
                saved: &saved,
                claims: &claims,
                skip_on_roots: None,
                out: String::new(),
                built: HashMap::new(),
                at: None,
                gone: Vec::new(),
                bare: None,
            };
            let mut saved_ids = Vec::with_capacity(saved.len());
            let mut blocks = Vec::with_capacity(saved.len());
            for &(id, entity) in &saved {
                writer.out.clear();
                writer.entity(id, entity)?;
                saved_ids.push(id);
                blocks.push(writer.out.as_str().into());
            }
            Ok(LoadedBaseline { saved_ids, blocks })
        })()
        .ok();
        Self { file_ids, loaded }
    }

    /// Sorted, deduplicated syntactic entity IDs from `text`.
    pub fn file_ids(&self) -> &[EntityId] {
        &self.file_ids
    }

    /// Sorted entity IDs of the loaded canonical scene, including instanced prefab entities.
    pub fn saved_ids(&self) -> Option<&[EntityId]> {
        self.loaded
            .as_ref()
            .map(|loaded| loaded.saved_ids.as_slice())
    }

    /// The canonical block written for `id` (`""` for an unmodified instanced prefab child).
    pub fn block_of(&self, id: EntityId) -> Option<&str> {
        let loaded = self.loaded.as_ref()?;
        let at = loaded.saved_ids.binary_search(&id).ok()?;
        Some(&loaded.blocks[at])
    }
}

/// Cached saved-entity membership, prefab claims, slot mask and scratch columns for incremental
/// [`WorldInternal::entity_matches_baseline`](crate::WorldInternal::entity_matches_baseline)
/// checks.
#[cfg(feature = "dev")]
#[derive(Default)]
#[doc(hidden)]
pub struct SavedSet {
    saved: Vec<(EntityId, Entity)>,
    saved_ids: Vec<EntityId>,
    claims: Claims,
    slot_mask: Vec<u64>,
    entity_refs: Vec<(EntityId, Entity)>,
    prefab_roots: Vec<Entity>,
    built: HashMap<ComponentId, Box<dyn AnyColumn>>,
    entity_types: HashMap<ComponentId, (u64, bool)>,
}

#[cfg(feature = "dev")]
impl SavedSet {
    /// Sorted `(id, entity)` pairs in this saved set.
    pub fn saved(&self) -> &[(EntityId, Entity)] {
        &self.saved
    }

    /// Sorted entity IDs in this saved set.
    pub fn saved_ids(&self) -> &[EntityId] {
        &self.saved_ids
    }

    /// 64-slot bitmask of all entities in `saved`.
    pub fn slot_mask(&self) -> &[u64] {
        &self.slot_mask
    }

    /// Whether `entity`'s slot bit is set in `slot_mask`.
    pub fn contains_slot(&self, entity: Entity) -> bool {
        let slot = entity.slot();
        self.slot_mask
            .get(slot / 64)
            .is_some_and(|&mask| mask & (1u64 << (slot % 64)) != 0)
    }

    /// Whether `(id, entity)` is currently in `saved`.
    pub fn contains_entity(&self, id: EntityId, entity: Entity) -> bool {
        self.saved
            .binary_search_by_key(&id, |&(k, _)| k)
            .is_ok_and(|at| self.saved[at].1 == entity)
    }

    /// Entities in `saved` whose components hold `Entity` references (excluding `Parent`).
    pub fn entity_refs(&self) -> &[(EntityId, Entity)] {
        &self.entity_refs
    }

    /// Whether `id` is currently in `entity_refs`.
    pub fn is_entity_ref(&self, id: EntityId) -> bool {
        self.entity_refs
            .binary_search_by_key(&id, |&(k, _)| k)
            .is_ok()
    }

    /// Entities in `saved` that had [`PrefabRoot`] when this set was prepared.
    pub fn prefab_roots(&self) -> &[Entity] {
        &self.prefab_roots
    }

    /// Whether any [`PrefabRoot`] instance was claimed when this set was prepared.
    pub fn has_prefabs(&self) -> bool {
        !self.prefab_roots.is_empty()
    }

    /// Clears cached per-type columns and entity-reference flags after a type revision change.
    pub fn clear_types_cache(&mut self) {
        self.built.clear();
        self.entity_types.clear();
    }
}

#[cfg(feature = "dev")]
pub(crate) fn prepare_saved_set(world: &World, owned: &[Entity], set: &mut SavedSet) -> Result<()> {
    set.saved.clear();
    set.saved_ids.clear();
    set.entity_refs.clear();
    set.prefab_roots.clear();
    set.slot_mask.fill(0);
    set.claims = collect_saved(world, owned, false, &mut set.saved)?;
    let blocks = world.slots().div_ceil(64);
    if set.slot_mask.len() < blocks {
        set.slot_mask.resize(blocks, 0);
    }
    for &(id, entity) in &set.saved {
        let slot = entity.slot();
        set.slot_mask[slot / 64] |= 1u64 << (slot % 64);
        set.saved_ids.push(id);
        if world.get::<PrefabRoot>(entity).is_some() {
            set.prefab_roots.push(entity);
        }
        if entity_reads_entities(world, entity, &mut set.entity_types) {
            set.entity_refs.push((id, entity));
        }
    }
    Ok(())
}

#[cfg(feature = "dev")]
pub(crate) fn entity_matches_baseline(
    world: &World,
    set: &mut SavedSet,
    id: EntityId,
    entity: Entity,
    expected: &str,
    scratch_out: &mut String,
) -> bool {
    let reads = entity_reads_entities(world, entity, &mut set.entity_types);
    match set.entity_refs.binary_search_by_key(&id, |&(k, _)| k) {
        Ok(at) if !reads => {
            set.entity_refs.remove(at);
        }
        Ok(at) => {
            set.entity_refs[at].1 = entity;
        }
        Err(at) if reads => {
            set.entity_refs.insert(at, (id, entity));
        }
        Err(_) => {}
    }
    scratch_out.clear();
    let built = mem::take(&mut set.built);
    let mut writer = Writer {
        world,
        types: world.types(),
        saved: &set.saved,
        claims: &set.claims,
        skip_on_roots: None,
        out: mem::take(scratch_out),
        built,
        at: None,
        gone: Vec::new(),
        bare: None,
    };
    let ok = writer.entity(id, entity).is_ok();
    set.built = writer.built;
    *scratch_out = writer.out;
    ok && scratch_out == expected
}

/// The instances whose roots are among `saved`, each claimed by the outermost instance.
///
/// The entities they give join `saved` with their roots.
///
/// Fails like [`Expanding::template`], saying that the text is the prefab's as last taken, whose
/// file may hold another by now. Fails with `scene.prefab_missing` for an entity the prefab gives
/// that code despawned.
fn instances(world: &World, saved: &mut Vec<(EntityId, Entity)>) -> Result<Claims> {
    let depth = |mut entity: Entity| {
        let mut depth = 0;
        while let Some(up) = world.parent(entity).expect("a saved entity is alive") {
            entity = up;
            depth += 1;
        }
        depth
    };
    let mut linked: Vec<(usize, EntityId, Entity)> = (saved.iter())
        .filter(|&&(_, entity)| world.get::<PrefabRoot>(entity).is_some())
        .map(|&(id, entity)| (depth(entity), id, entity))
        .collect();
    linked.sort_unstable();
    let mut claims = Claims::default();
    let mut expanding = Expanding::default();
    for (_, id, root) in linked {
        if claims.has(id) {
            continue;
        }
        let instance = world.instance(root, &mut expanding).map_err(|error| {
            let message = format!(
                "a scene saves what its instances change of their prefabs, but a prefab's text as \
                 last taken doesn't load: {error}. The prefab's file may hold another text by now: \
                 save the file with one that loads"
            );
            error.with_message(message)
        })?;
        let instance = instance.expect("linked");
        if let Some(gone) = instance.ids[1..]
            .iter()
            .find(|&&id| world.entity(id).is_none())
        {
            let error = Error::new(
                codes::SCENE_PREFAB_MISSING,
                format!(
                    "entity {gone}, which the prefab of the instance whose root is entity {id} \
                     gives, isn't in the world, but a scene saves an instance with every entity \
                     its prefab gives"
                ),
            );
            return Err(error.with_about(Named::Id(id).about()));
        }
        claims.claim(root, instance, world);
    }
    let seen: HashSet<EntityId> = saved.iter().map(|&(id, _)| id).collect();
    for (_, instance) in &claims.instances {
        for &id in &instance.ids[1..] {
            if !seen.contains(&id) {
                saved.push((id, world.entity(id).expect("checked alive")));
            }
        }
    }
    Ok(claims)
}

/// Fails with `scene.model_node` if anything under `node`, a model's node, isn't a node too.
///
/// A scene can't save that entity, because its parent isn't saved.
fn only_nodes(world: &World, node: Entity) -> Result<()> {
    let mut next = vec![node];
    while let Some(entity) = next.pop() {
        for child in world
            .children(entity)
            .expect("a saved entity's descendant is alive")
        {
            if world.get::<ModelNode>(child).is_none() {
                let (child, entity) = (world.name_of(child), world.name_of(entity));
                let error = Error::new(
                    codes::SCENE_MODEL_NODE,
                    format!(
                        "entity {child} is a child of entity {entity}, a node of a model, which \
                         the world spawns under the model's root and scenes don't save: make it a \
                         child of the root, or of another entity"
                    ),
                );
                return Err(error.with_about(child.about()));
            }
            next.push(child);
        }
    }
    Ok(())
}

struct Writer<'w> {
    world: &'w World,
    types: &'w Types,
    /// The entities saved, by ID.
    saved: &'w [(EntityId, Entity)],
    /// The instances whose roots are saved, and the entities they give.
    claims: &'w Claims,
    /// Component omitted on roots without a saved parent, as [`save_cell_roots`] omits `Streamed`.
    skip_on_roots: Option<(ComponentId, &'w [Entity])>,
    out: String,
    /// A column per component type saved. Each component is made again in it like a load makes
    /// it, then taken out.
    built: HashMap<ComponentId, Box<dyn AnyColumn>>,
    /// The entity and component being written.
    at: Option<(EntityId, &'w str)>,
    /// The references to entities not alive that it saved as `None` or left out.
    gone: Vec<Gone>,
    /// The entity not alive that a bare reference named, so its component's write was refused.
    bare: Option<Entity>,
}

impl<'w> Writer<'w> {
    fn scene(&mut self) -> Result<()> {
        if self.saved.is_empty() {
            self.out.push_str("(\n    entities: {},\n)\n");
            return Ok(());
        }
        self.out.push_str("(\n    entities: {\n");
        for &(id, entity) in self.saved {
            self.entity(id, entity)?;
        }
        self.out.push_str("    },\n)\n");
        Ok(())
    }

    /// Writes entity `id` and its components in name order.
    ///
    /// For an instance's root or an entity a saved instance gives, it writes only what differs
    /// from the prefab (a named-field struct as its differing fields). It writes nothing if nothing
    /// differs.
    fn entity(&mut self, id: EntityId, entity: Entity) -> Result<()> {
        let world = self.world;
        let at = world.location(entity).expect("a saved entity is alive");
        let table = &world.tables[at.table as usize];
        let parent = world.component::<Parent>();
        // What its prefab gives it, if a saved instance gives it: the instance, and its part.
        let claims = self.claims;
        let base = claims
            .of(id)
            .or_else(|| claims.of_root(entity).map(|at| (at, 0)));
        let instance = base.map(|(at, part)| (at, &claims.instances[at].1, part));
        // An entity an instance gives needs a saved parent. Without one, a load puts the entity
        // under its prefab's parent.
        if let Some((at, part)) = base
            && part > 0
        {
            let up = world.parent(entity).expect("a saved entity is alive");
            if up.is_none_or(|up| !self.is_saved(up)) {
                let root = world.name_of(claims.instances[at].0);
                let place = match up {
                    None => "has no parent".to_owned(),
                    Some(up) => format!("is under entity {}, which isn't saved", world.name_of(up)),
                };
                let error = Error::new(
                    codes::SCENE_PREFAB_PARENT,
                    format!(
                        "entity {id}, which the prefab of the instance whose root is entity {root} \
                         gives, {place}, but a scene loads it under its prefab's parent where it \
                         saves none: give it a parent the scene saves"
                    ),
                );
                return Err(error.with_about(Named::Id(id).about()));
            }
        }
        let is_skipped_root = self.skip_on_roots.is_some_and(|(_, roots)| {
            roots.contains(&entity)
                && world
                    .parent(entity)
                    .expect("a saved entity is alive")
                    .is_none_or(|up| !self.is_saved(up))
        });
        let given = instance.map_or_else(Vec::new, |(_, of, part)| of.components(world, part));
        if let Some(&gone) = given.iter().find(|&&component| {
            !table.has(component)
                || is_skipped_root
                    && self
                        .skip_on_roots
                        .is_some_and(|(skip, _)| component == skip)
        }) {
            let name = world.components.name(gone);
            let error = Error::new(
                codes::SCENE_PREFAB_MISSING,
                format!(
                    "its prefab gives it a `{name}`, which it hasn't, but a scene saves an \
                     instance's entities with every component their prefab gives them"
                ),
            );
            return Err(about(error, "save", Named::Id(id), name, ""));
        }
        let mut components = Vec::new();
        for (column, &component) in table.components().iter().enumerate() {
            if is_skipped_root
                && self
                    .skip_on_roots
                    .is_some_and(|(skip, _)| component == skip)
            {
                continue;
            }
            if world.components.ty(component).is_opaque(self.types) {
                continue;
            }
            if Some(component) == parent {
                let up = world
                    .get::<Parent>(entity)
                    .expect("the entity has a parent")
                    .0;
                let placed = instance
                    .is_some_and(|(_, of, part)| part > 0 && of.parent(world, part) == Some(up));
                if !self.is_saved(up) || placed {
                    continue;
                }
            }
            let value = table.column_at(column).value(at.row as usize);
            let value = world.saved_value(entity, component, value);
            let base = instance
                .filter(|_| given.contains(&component))
                .and_then(|(at, _, part)| claims.value(at, part, component));
            let written = match &base {
                None => Written::Whole,
                Some(base) if same(&value, world, base, world) => continue,
                Some(base) => match (&value, base) {
                    (Value::Struct(fields), Value::Struct(was))
                        if world.named_fields(component) && fields.len() == was.len() =>
                    {
                        let given = |of| {
                            let (at, _, part) = instance.expect("it has a base");
                            claims.value(at, part, of)
                        };
                        let fields = fields.iter().zip(was);
                        let differ = fields.filter(|((name, now), (_, was))| {
                            !same(now, world, was, world)
                                && world.overrides_field(entity, component, name, was, given)
                        });
                        let differ: Vec<reflect::Ident> =
                            differ.map(|((name, _), _)| name.clone()).collect();
                        if differ.is_empty() {
                            continue;
                        }
                        Written::Fields(differ)
                    }
                    _ => Written::Whole,
                },
            };
            let from_prefab = base.is_some();
            let name = world.components.name(component);
            components.push((name, component, value, written, from_prefab));
        }
        components.sort_unstable_by_key(|&(name, ..)| name);
        // An entity an instance gives saves nothing where nothing differs.
        let instanced = base.is_some_and(|(_, part)| part > 0);
        if components.is_empty() && instanced {
            return Ok(());
        }
        let header = self.out.len();
        write!(self.out, "        \"{id}\": ").expect("a string takes any text");
        let opened = self.out.len();
        self.out.push_str("(\n");
        let mut kept = 0;
        for (name, component, value, written, from_prefab) in components {
            let (out, gone) = (self.out.len(), self.gone.len());
            self.bare = None;
            match self.component(id, name, component, &value, written) {
                Ok(()) => kept += 1,
                // Its prefab's component would load in its place.
                Err(error) if from_prefab => return Err(error),
                Err(error) => {
                    let Some(to) = self.bare.take() else {
                        return Err(error);
                    };
                    self.out.truncate(out);
                    self.gone.truncate(gone);
                    let component = name.to_owned();
                    let held = Held::Bare;
                    (self.gone).push(Gone {
                        entity: id,
                        component,
                        to,
                        held,
                    });
                }
            }
        }
        match kept {
            0 if instanced => self.out.truncate(header),
            0 => {
                self.out.truncate(opened);
                self.out.push_str("(),\n");
            }
            _ => self.out.push_str("        ),\n"),
        }
        Ok(())
    }

    /// Writes entity `id`'s `component`, named `name`, of value `value`, as `written` says.
    fn component(
        &mut self,
        id: EntityId,
        name: &'w str,
        component: ComponentId,
        value: &Value,
        written: Written,
    ) -> Result<()> {
        let world = self.world;
        self.at = Some((id, name));
        let about = |error: Error| about(error, "save", Named::Id(id), name, "");
        let ty = world.components.ty(component);
        reflect::check(self.types, &ty, &NO_HINTS, value).map_err(about)?;
        let built = self
            .built
            .entry(component)
            .or_insert_with(|| world.components.new_column(component));
        built.push_value(value).map_err(about)?;
        built.swap_remove(0);
        pad(&mut self.out, 3);
        push_name(&mut self.out, name).map_err(about)?;
        self.out.push_str(": ");
        match written {
            Written::Whole => self.value(&ty, value, 3, 1).map_err(about)?,
            Written::Fields(differ) => {
                let (Type::Named(index), Value::Struct(given)) = (&ty, value) else {
                    unreachable!("a struct's fields are written of a struct");
                };
                let Shape::Struct { fields, .. } = &self.types.info(*index).shape else {
                    unreachable!("a struct's fields are written of a struct");
                };
                let parts = self.saved_parts(fields, given).map_err(about)?;
                let parts = parts
                    .into_iter()
                    .filter(|(field, _)| differ.contains(&field.name));
                let parts: Vec<(&Field, &Value)> = parts.collect();
                self.block(&parts, false, 3, 1).map_err(about)?;
            }
        }
        self.out.push_str(",\n");
        Ok(())
    }

    /// Whether `entity` is alive and saved.
    fn is_saved(&self, entity: Entity) -> bool {
        let id = self.world.id(entity);
        id.is_some_and(|id| self.saved.binary_search_by_key(&id, |&(id, _)| id).is_ok())
    }

    /// Writes `value` of type `ty`, `depth` levels deep, from a line indented `indent` levels.
    ///
    /// A block (struct or variant with saved fields, list with elements) opens at the line's end,
    /// puts each part on its own line a level deeper, and closes on its own line.
    fn value(&mut self, ty: &Type, value: &Value, indent: usize, depth: u32) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(Error::new(
                codes::SCENE_TOO_DEEP,
                format!("it's more than {MAX_DEPTH} levels deep, the most a scene nests"),
            ));
        }
        let types = self.types;
        let out = &mut self.out;
        let text = "a string takes any text";
        match (ty, value) {
            (_, Value::Bool(b)) => write!(out, "{b}").expect(text),
            (_, Value::Int(n)) => write!(out, "{n}").expect(text),
            (_, Value::UInt(n)) => write!(out, "{n}").expect(text),
            (_, &Value::F32(x)) => float(out, x, x.is_nan(), x.is_sign_negative(), x.is_finite()),
            (_, &Value::F64(x)) => float(out, x, x.is_nan(), x.is_sign_negative(), x.is_finite()),
            (_, Value::String(string)) => quote(out, string),
            (_, Value::Vec2(v)) => floats(out, v.as_ref()),
            (_, Value::Vec3(v)) => floats(out, v.as_ref()),
            (_, Value::Vec4(v)) => floats(out, v.as_ref()),
            (_, Value::DVec3(v)) => floats(out, v.as_ref()),
            (_, Value::Quat(q)) => floats(out, &q.to_array()),
            (_, &Value::Entity(entity)) => self.reference(entity)?,
            (_, &Value::Texture(texture)) => {
                let Some(name) = self.world.assets().name(texture) else {
                    return Err(Error::new(
                        codes::ASSET_UNNAMED,
                        "it's a texture that wasn't loaded from a file, so it has no name to save",
                    ));
                };
                quote(out, name);
            }
            (_, &Value::Model(model)) => quote(out, self.world.assets().model_name(model)),
            (_, &Value::Font(font)) => quote(out, self.world.assets().font_name(font)),
            (_, &Value::Prefab(prefab)) => quote(out, self.world.assets().prefab_name(prefab)),
            (Type::Option(_), Value::Option(None)) => out.push_str("None"),
            // A despawned entity, such as a target that died, is no entity to a load.
            (Type::Option(_), Value::Option(Some(value))) if matches!(**value, Value::Entity(to) if self.world.id(to).is_none()) =>
            {
                let Value::Entity(to) = **value else {
                    unreachable!("the guard matched an entity");
                };
                out.push_str("None");
                self.note_gone(to, Held::Option);
            }
            (Type::Option(inner), Value::Option(Some(value))) => {
                if **value == Value::Opaque {
                    return Err(opaque_part());
                }
                out.push_str("Some(");
                self.value(inner, value, indent, depth + 1)?;
                self.out.push(')');
            }
            (Type::List(_) | Type::Array(..), Value::List(items)) if items.is_empty() => {
                out.push_str("[]");
            }
            (Type::List(inner) | Type::Array(inner, _), Value::List(items)) => {
                // A list leaves out despawned entities, such as targets that died; an array can't.
                let listed = matches!(ty, Type::List(_));
                let mut opened = false;
                for (i, item) in items.iter().enumerate() {
                    if listed
                        && let &Value::Entity(to) = item
                        && self.world.id(to).is_none()
                    {
                        self.note_gone(to, Held::List);
                        continue;
                    }
                    let at = |error| reflect::within(error, &format!("[{i}]"));
                    if *item == Value::Opaque {
                        return Err(at(opaque_part()));
                    }
                    if !mem::replace(&mut opened, true) {
                        self.out.push_str("[\n");
                    }
                    pad(&mut self.out, indent + 1);
                    self.value(inner, item, indent + 1, depth + 1).map_err(at)?;
                    self.out.push_str(",\n");
                }
                if opened {
                    pad(&mut self.out, indent);
                    self.out.push(']');
                } else {
                    self.out.push_str("[]");
                }
            }
            (&Type::Named(index), Value::Struct(given)) => {
                let Shape::Struct { fields, tuple } = &types.info(index).shape else {
                    return Err(mismatch(value));
                };
                let parts = self.saved_parts(fields, given)?;
                if parts.is_empty() {
                    self.out.push_str("()");
                } else {
                    self.block(&parts, *tuple, indent, depth)?;
                }
            }
            (&Type::Named(index), Value::Variant(name, given)) => {
                let Shape::Enum(variants) = &types.info(index).shape else {
                    return Err(mismatch(value));
                };
                let Some(variant) = variants.iter().find(|variant| variant.name == *name) else {
                    let names: Vec<&str> = variants.iter().map(|variant| &*variant.name).collect();
                    return Err(reflect::no_variant(name, &names));
                };
                push_name(&mut self.out, name)?;
                let parts = self.saved_parts(&variant.fields, given)?;
                if !parts.is_empty() {
                    self.block(&parts, variant.tuple, indent, depth)?;
                }
            }
            _ => return Err(mismatch(value)),
        }
        Ok(())
    }

    /// The fields of `given` a scene saves: `fields`' non-opaque ones, in order.
    fn saved_parts<'v>(
        &self,
        fields: &'v [Field],
        given: &'v [(reflect::Ident, Value)],
    ) -> Result<Vec<(&'v Field, &'v Value)>> {
        let saved = fields
            .iter()
            .filter(|field| !field.ty.is_opaque(self.types));
        let parts = saved.map(|field| {
            let found = given.iter().find(|(name, _)| *name == field.name);
            let missing = || {
                Error::new(
                    codes::REFLECT_MISSING_FIELD,
                    format!("field `{}` isn't given, but each field is", field.name),
                )
            };
            found.map(|(_, value)| (field, value)).ok_or_else(missing)
        });
        parts.collect()
    }

    /// Writes `parts` (at least one) of a struct or variant, a tuple's by position.
    ///
    /// A lone tuple part is written as `(v)`, keeping its form. Otherwise the parts are a block.
    fn block(
        &mut self,
        parts: &[(&Field, &Value)],
        tuple: bool,
        indent: usize,
        depth: u32,
    ) -> Result<()> {
        if let [(field, value)] = parts
            && tuple
        {
            self.out.push('(');
            self.value(&field.ty, value, indent, depth + 1)
                .map_err(|error| reflect::within(error, &field.name))?;
            self.out.push(')');
            return Ok(());
        }
        self.out.push_str("(\n");
        for (field, value) in parts {
            let at = |error| reflect::within(error, &field.name);
            pad(&mut self.out, indent + 1);
            if !tuple {
                push_name(&mut self.out, &field.name).map_err(at)?;
                self.out.push_str(": ");
            }
            self.value(&field.ty, value, indent + 1, depth + 1)
                .map_err(at)?;
            self.out.push_str(",\n");
        }
        pad(&mut self.out, indent);
        self.out.push(')');
        Ok(())
    }

    /// Notes that the value being written refers to `to`, which isn't alive, held as `held` says.
    fn note_gone(&mut self, to: Entity, held: Held) {
        let (entity, component) = self.at.expect("values are written in a component");
        self.gone.push(Gone {
            entity,
            component: component.to_owned(),
            to,
            held,
        });
    }

    fn reference(&mut self, entity: Entity) -> Result<()> {
        let Some(id) = self.world.id(entity) else {
            self.bare = Some(entity);
            return Err(Error::new(
                codes::ECS_NO_ENTITY,
                format!(
                    "it refers to entity {entity}, which isn't in the world: it was despawned, or \
                     is another world's"
                ),
            ));
        };
        if !self.is_saved(entity) {
            return Err(Error::new(
                codes::SCENE_OUTSIDE,
                format!(
                    "it refers to entity {id}, which isn't saved with it: a scene's entities refer \
                     only to each other"
                ),
            ));
        }
        write!(self.out, "\"{id}\"").expect("a string takes any text");
        Ok(())
    }
}

/// What a scene writes of a component: all of it, or the names of fields differing from the
/// prefab's.
enum Written {
    Whole,
    Fields(Vec<reflect::Ident>),
}

/// Indents `indent` levels of 4 spaces.
fn pad(out: &mut String, indent: usize) {
    for _ in 0..indent {
        out.push_str("    ");
    }
}

/// Writes a float like Rust's `Display`.
///
/// It writes the shortest text that reads back to the same bits, never an exponent, and `.0` if it
/// has no point. Infinities are `inf` and `-inf`. NaNs are `NaN` and `-NaN`, which keep a NaN's
/// sign but not its payload.
#[doc(hidden)]
pub fn float(out: &mut String, x: impl fmt::Display, nan: bool, negative: bool, finite: bool) {
    if nan {
        out.push_str(if negative { "-NaN" } else { "NaN" });
        return;
    }
    let start = out.len();
    write!(out, "{x}").expect("a string takes any text");
    if finite && !out[start..].contains('.') {
        out.push_str(".0");
    }
}

fn floats<F: Float>(out: &mut String, xs: &[F]) {
    out.push('(');
    for (i, &x) in xs.iter().enumerate() {
        if i > 0 {
            out.push_str(", ");
        }
        float(out, x, x.is_nan(), x.is_sign_negative(), x.is_finite());
    }
    out.push(')');
}

trait Float: Copy + fmt::Display {
    fn is_nan(self) -> bool;
    fn is_sign_negative(self) -> bool;
    fn is_finite(self) -> bool;
}

macro_rules! floats {
    ($($F:ty),*) => {$(
        impl Float for $F {
            fn is_nan(self) -> bool {
                <$F>::is_nan(self)
            }

            fn is_sign_negative(self) -> bool {
                <$F>::is_sign_negative(self)
            }

            fn is_finite(self) -> bool {
                <$F>::is_finite(self)
            }
        }
    )*};
}

floats!(f32, f64);

/// Writes `text` quoted, by the scene's own escapes.
///
/// The escapes are `\\`, `\"`, `\n`, `\r` and `\t`, and `\u{..}` for other `hidden` characters.
/// Everything else is written as it is.
#[doc(hidden)]
pub fn quote(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if hidden(c) => {
                write!(out, "\\u{{{:x}}}", u32::from(c)).expect("a string takes any text")
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

/// Whether `c` draws nothing or changes how the surrounding text reads, so a scene escapes it.
///
/// - A control (Cc).
/// - A format character (Cf), such as a bidirectional control, joiner or tag.
/// - A line or paragraph separator (Zl, Zp).
/// - A default-ignorable code point renderers may drop, such as a variation selector, filler or
///   reserved code point.
///
/// It follows Unicode 18.0's tables, kept here so the bytes depend on no library's Unicode. A
/// character a later Unicode adds stays bare until the arms below are updated. That update changes
/// the bytes of strings holding the character.
fn hidden(c: char) -> bool {
    match c {
        // The C0 and C1 controls, and DEL.
        '\0'..='\u{1f}' | '\u{7f}'..='\u{9f}' => true,
        // The soft hyphen and the combining grapheme joiner.
        '\u{ad}' | '\u{34f}' => true,
        // Arabic's and Syriac's format characters: number signs, the letter mark, ends of ayah
        // and the abbreviation mark.
        '\u{600}'..='\u{605}'
        | '\u{61c}'
        | '\u{6dd}'
        | '\u{70f}'
        | '\u{890}'..='\u{891}'
        | '\u{8e2}' => true,
        // Hangul's fillers.
        '\u{115f}'..='\u{1160}' | '\u{3164}' | '\u{ffa0}' => true,
        // Khmer's inherent vowels, and Mongolian's variation selectors and vowel separator.
        '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}' => true,
        // The zero-width characters, bidirectional controls, line and paragraph separators, word
        // joiner, invisible operators and deprecated format characters.
        '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' => true,
        // Variation selectors, the byte order mark, and the reserved and interlinear annotation
        // characters among the specials.
        '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{fff0}'..='\u{fffb}' => true,
        // Kaithi's number signs, and the Egyptian hieroglyph, shorthand and musical format
        // characters.
        '\u{110bd}'
        | '\u{110cd}'
        | '\u{13430}'..='\u{1343f}'
        | '\u{1bca0}'..='\u{1bca3}'
        | '\u{1d173}'..='\u{1d17a}' => true,
        // Tags, variation selectors 17 to 256, and the reserved code points among them.
        '\u{e0000}'..='\u{e0fff}' => true,
        _ => false,
    }
}

/// Writes `name`, raw if it's one of RON's words. Refuses a name that isn't an ASCII identifier.
pub(super) fn push_name(out: &mut String, name: &str) -> Result<()> {
    let mut bytes = name.bytes();
    let identifier = bytes
        .next()
        .is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_');
    if !identifier {
        return Err(Error::new(
            codes::SCENE_BAD_NAME,
            format!("`{name}` isn't a name a scene writes: those are ASCII identifiers"),
        ));
    }
    if WORDS.contains(&name) {
        out.push_str("r#");
    }
    out.push_str(name);
    Ok(())
}

fn opaque_part() -> Error {
    Error::new(
        codes::REFLECT_OPAQUE,
        "it's opaque, which a scene leaves out, but can't in a list or an option",
    )
}

/// `value` isn't of its type, which can happen with a hand-written description.
fn mismatch(value: &Value) -> Error {
    Error::new(
        codes::REFLECT_WRONG_KIND,
        format!("it's {}, which isn't of its type", reflect::kind(value)),
    )
}
