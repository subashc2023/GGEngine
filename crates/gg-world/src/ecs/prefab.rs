//! Prefabs' instances in a world: the entities spawned under each [`PrefabRoot`].
//!
//! Their IDs mix from the root's, so the root's ID gives them wherever it's loaded, made or
//! restored. This module also says which entities an instance gives and what its prefab gives
//! each. In development builds, it also says what they take as the prefab's file changes.

#[cfg(feature = "dev")]
use std::collections::BTreeMap;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gg_core::{Error, Result};
use gg_diag::About;

use super::scene::{Expanding, Template};
use super::table::{AnyColumn, ComponentId};
use super::{Entity, EntityId, MAX_HIERARCHY_DEPTH, Parent, World};
use crate::codes;
#[cfg(feature = "dev")]
use crate::reflect;
use crate::reflect::{Shape, Type, Value};
use crate::{ModelRoot, Prefab, PrefabRoot, Transform};

/// An instance of a prefab in a world: its template, and its parts' IDs, the root's first.
pub(super) struct Instance {
    pub(super) template: Arc<Template>,
    pub(super) ids: Vec<EntityId>,
}

impl Instance {
    /// Part `part`'s `component` as the prefab gives it, in a one-row column.
    ///
    /// References to the prefab's entities point to the instance's in `world`, or to none if not
    /// alive. `None` if the prefab gives no such component.
    pub(super) fn column(
        &self,
        world: &World,
        part: usize,
        component: ComponentId,
    ) -> Option<Box<dyn AnyColumn>> {
        let handles = self.handles(world);
        self.column_with(&handles, part, component)
    }

    /// Like [`column`](Self::column), reusing `handles` from [`handles`](Self::handles).
    pub(super) fn column_with(
        &self,
        handles: &HashMap<Entity, Entity>,
        part: usize,
        component: ComponentId,
    ) -> Option<Box<dyn AnyColumn>> {
        let row = &self.template.parts[part].row;
        let (_, column) = row.iter().find(|&&(of, _)| of == component)?;
        let mut column = column.cloned();
        column.entities_mut(0, &mut |entity| {
            *entity = handles.get(entity).copied().unwrap_or(Entity::DEAD);
        });
        Some(column)
    }

    /// [`column_with`](Self::column_with)'s value.
    pub(super) fn value_with(
        &self,
        handles: &HashMap<Entity, Entity>,
        part: usize,
        component: ComponentId,
    ) -> Option<Value> {
        let column = self.column_with(handles, part, component)?;
        Some(column.value(0))
    }

    /// The component types the prefab gives part `part`, except the root's `Transform`, which is
    /// the instance's own.
    pub(super) fn components(&self, world: &World, part: usize) -> Vec<ComponentId> {
        let transform = world.component::<Transform>();
        let row = self.template.parts[part].row.iter();
        let row = row.filter(|&&(component, _)| part > 0 || Some(component) != transform);
        row.map(|&(component, _)| component).collect()
    }

    /// Maps each template part handle to its live entity in `world`, or [`Entity::DEAD`].
    pub(super) fn handles(&self, world: &World) -> HashMap<Entity, Entity> {
        let parts = self.template.parts.iter().zip(&self.ids);
        let handles = parts.map(|(part, &id)| (part.handle, world.entity(id)));
        handles
            .map(|(handle, entity)| (handle, entity.unwrap_or(Entity::DEAD)))
            .collect()
    }

    /// Part `part`'s parent as an entity of `world`, if alive; none for the root.
    pub(super) fn parent(&self, world: &World, part: usize) -> Option<Entity> {
        let up = self.template.parts[part].parent?;
        world.entity(self.ids[up])
    }
}

/// The entities instances give in part of a world, by ID, with instance and part.
///
/// Each entity goes by the outermost instance giving it, like the prefabs inside it do.
#[derive(Default)]
pub(super) struct Claims {
    pub(super) instances: Vec<(Entity, Instance)>,
    handles: Vec<HashMap<Entity, Entity>>,
    by_id: HashMap<EntityId, (usize, usize)>,
    by_root: HashMap<Entity, usize>,
}

impl Claims {
    /// The instance giving `id` (its place in `instances`) and the entity's template part.
    pub(super) fn of(&self, id: EntityId) -> Option<(usize, usize)> {
        self.by_id.get(&id).copied()
    }

    /// The instance rooted at `root` (its place in `instances`).
    pub(super) fn of_root(&self, root: Entity) -> Option<usize> {
        self.by_root.get(&root).copied()
    }

    pub(super) fn has(&self, id: EntityId) -> bool {
        self.by_id.contains_key(&id)
    }

    /// Part `part`'s `component` as instance `instance`'s prefab gives it.
    pub(super) fn value(
        &self,
        instance: usize,
        part: usize,
        component: ComponentId,
    ) -> Option<Value> {
        self.instances[instance]
            .1
            .value_with(&self.handles[instance], part, component)
    }

    pub(super) fn claim(&mut self, root: Entity, instance: Instance, world: &World) {
        let at = self.instances.len();
        for (part, &id) in instance.ids.iter().enumerate().skip(1) {
            self.by_id.insert(id, (at, part));
        }
        self.by_root.insert(root, at);
        self.handles.push(instance.handles(world));
        self.instances.push((root, instance));
    }
}

/// What of an instance's entity differs from its prefab, per [`World::overrides`]:
///
/// - the outermost instance whose prefab gives it, by root and prefab. For an instance's root
///   that no instance gives, its own instance;
/// - each differing prefab component in table order. A struct of named fields comes with the
///   differing field names, like a scene saves them; other components come with `""` for the
///   whole component;
/// - each component the prefab doesn't give it, which a scene saves whole. It leaves out the
///   instance's own (a root's `Transform` and `PrefabRoot`, a `Parent`), and wholly opaque ones,
///   which scenes don't save.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)]
pub struct Overrides {
    pub root: EntityId,
    pub prefab: Prefab,
    pub fields: Vec<(String, Vec<String>)>,
    pub added: Vec<String>,
}

/// What instances take as their prefabs' files change, per [`World::refits_all`].
///
/// It holds each outermost instance as its prefab gave it and as it gives it now.
#[cfg(feature = "dev")]
pub struct Refits {
    /// The serial of the only world that takes it.
    world: u64,
    instances: Vec<(Instance, Instance)>,
}

/// One planned change to a surviving entity's component during [`World::refit`].
#[cfg(feature = "dev")]
enum RefitAction {
    Set(Vec<(String, Value)>),
    Add(Value),
    Remove,
}

impl World {
    /// Like [`Prefab::spawn`].
    pub(crate) fn spawn_prefab(&mut self, prefab: Prefab, at: Transform) -> Result<Entity> {
        assert!(
            self.assets.has_prefab(prefab),
            "a prefab spawns into a world that shares the assets of the context that added it"
        );
        let template = Expanding::default().template(self, prefab)?;
        // Drawn until its entities' IDs are free too, like a model's.
        let (id, ids) = loop {
            let id = self.stream.draw();
            let ids = template.ids(id).ok();
            let ids = ids.filter(|ids| ids.iter().all(|&id| !self.reserved(id)));
            if let Some(ids) = ids {
                break (id, ids);
            }
            tracing::debug!(
                code = codes::ECS_RESEED.as_str(),
                id = %id,
                "Drew an ID that's taken, or that an entity of the prefab would take"
            );
            self.stream.reseed();
        };
        let root = self.spawn_as(Some(id), at);
        self.put(root, PrefabRoot(prefab)).expect("spawned");
        self.spawn_instance(root, &Instance { template, ids });
        let spawned: Vec<Entity> = (self.subtree(root).into_iter())
            .map(|(entity, _)| entity)
            .collect();
        self.exclude_others(&spawned);
        Ok(root)
    }

    /// The instance rooted at live `root`, of its [`PrefabRoot`]'s prefab, with the template
    /// `expanding` makes. `None` if `root` has no `PrefabRoot`.
    ///
    /// Fails like [`Expanding::template`], and with `ecs.bad_id` for the one ID an entity of it
    /// mixes to zero.
    pub(super) fn instance(
        &self,
        root: Entity,
        expanding: &mut Expanding,
    ) -> Result<Option<Instance>> {
        let Some(&PrefabRoot(prefab)) = self.get::<PrefabRoot>(root) else {
            return Ok(None);
        };
        let template = expanding.template(self, prefab)?;
        let ids = template.ids(self.id(root).expect("alive"))?;
        Ok(Some(Instance { template, ids }))
    }

    /// [`instance`](Self::instance) as it was made, for the checks of an undo or redo, which loses
    /// its edit for good where they refuse it. `expanding` is [`Expanding::as_made`].
    ///
    /// An instance whose prefab no build could load, such as one that links itself, gives nothing.
    pub(super) fn instance_made(
        &self,
        root: Entity,
        expanding: &mut Expanding,
    ) -> Option<Instance> {
        self.instance(root, expanding).ok().flatten()
    }

    /// What instances in live `tops`' subtrees give, each entity by the outermost instance.
    ///
    /// A parent's instance comes before its children's.
    ///
    /// Fails like [`instance`](Self::instance).
    pub(super) fn claims(&self, tops: &[Entity], expanding: &mut Expanding) -> Result<Claims> {
        self.claims_of(tops, |root| self.instance(root, expanding))
    }

    /// [`claims`](Self::claims) for an undo or redo, whose instances are as they were made
    /// ([`instance_made`](Self::instance_made)).
    pub(super) fn claims_made(&self, tops: &[Entity]) -> Claims {
        let mut expanding = Expanding::as_made();
        self.claims_of(tops, |root| Ok(self.instance_made(root, &mut expanding)))
            .expect("nothing fails")
    }

    fn claims_of(
        &self,
        tops: &[Entity],
        mut instance: impl FnMut(Entity) -> Result<Option<Instance>>,
    ) -> Result<Claims> {
        let mut claims = Claims::default();
        let mut next: Vec<Entity> = tops.iter().rev().copied().collect();
        while let Some(entity) = next.pop() {
            let id = self.id(entity).expect("alive");
            if !claims.has(id)
                && let Some(instance) = instance(entity)?
            {
                claims.claim(entity, instance, self);
            }
            let children: Vec<Entity> = self.children(entity).expect("alive").collect();
            next.extend(children.into_iter().rev());
        }
        Ok(claims)
    }

    /// The outermost instance whose prefab gives live `entity`, with its root and the entity's
    /// template part. `None` if no instance's prefab gives it, as for an instance's root.
    ///
    /// Fails like [`instance`](Self::instance), for an ancestor's instance.
    pub(super) fn claimer(
        &self,
        entity: Entity,
        expanding: &mut Expanding,
    ) -> Result<Option<(Entity, Instance, usize)>> {
        self.claimer_of(entity, |root| self.instance(root, expanding))
    }

    /// [`claimer`](Self::claimer) for an undo or redo, whose instances are as they were made
    /// ([`instance_made`](Self::instance_made)).
    pub(super) fn claimer_made(&self, entity: Entity) -> Option<(Entity, Instance, usize)> {
        let mut expanding = Expanding::as_made();
        self.claimer_of(entity, |root| Ok(self.instance_made(root, &mut expanding)))
            .expect("nothing fails")
    }

    /// [`claimer`](Self::claimer) among the instances that `instance` finds at `entity`'s
    /// ancestors.
    pub(super) fn claimer_of(
        &self,
        entity: Entity,
        mut instance: impl FnMut(Entity) -> Result<Option<Instance>>,
    ) -> Result<Option<(Entity, Instance, usize)>> {
        let id = self.id(entity).expect("alive");
        let mut above = Vec::new();
        let mut at = entity;
        while let Some(up) = self.parent(at).expect("alive") {
            above.push(up);
            at = up;
        }
        let mut claimed = HashSet::new();
        for &root in above.iter().rev() {
            if claimed.contains(&self.id(root).expect("alive")) {
                continue;
            }
            let Some(instance) = instance(root)? else {
                continue;
            };
            if let Some(part) = instance.ids.iter().position(|&of| of == id) {
                return Ok(Some((root, instance, part)));
            }
            claimed.extend(instance.ids[1..].iter().copied());
        }
        Ok(None)
    }

    /// The entity tools change in place of live `entity`.
    ///
    /// That is the root of its model or of its outermost instance, in turn, or `entity` itself if
    /// it has neither. An instance whose template doesn't load gives none.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn owner(&self, entity: Entity) -> Entity {
        let mut at = self.node_root(entity);
        let mut expanding = Expanding::default();
        while let Ok(Some((root, _, _))) = self.claimer(at, &mut expanding) {
            at = self.node_root(root);
        }
        at
    }

    /// Fails with `ecs.prefab_entity` if an instance's prefab gives live `entity` (per
    /// [`claimer`](Self::claimer)), because tools can't delete or move it out of its instance.
    #[cfg(feature = "dev")]
    pub(super) fn not_a_prefabs(&self, entity: Entity) -> Result<()> {
        let Some((root, _, _)) = self.claimer(entity, &mut Expanding::default())? else {
            return Ok(());
        };
        Err(self.prefabs_own(entity, root, "it"))
    }

    /// Fails with `ecs.prefab_entity` if an instance gives live `entity` (per
    /// [`claimer_made`](Self::claimer_made)), so that an undo can't take it away or change its link.
    pub(super) fn not_a_made_prefabs(&self, entity: Entity) -> Result<()> {
        match self.claimer_made(entity) {
            Some((root, _, _)) => Err(self.prefabs_own(entity, root, "it")),
            None => Ok(()),
        }
    }

    /// The `ecs.prefab_entity` error: `what` of `entity` is its prefab's, given by the instance
    /// rooted at `root`.
    pub(super) fn prefabs_own(&self, entity: Entity, root: Entity, what: &str) -> Error {
        let prefab = self
            .get::<PrefabRoot>(root)
            .map(|&PrefabRoot(prefab)| prefab);
        let prefab = prefab.filter(|&prefab| self.assets.has_prefab(prefab));
        let path = prefab.map_or("", |prefab| self.assets.prefab_path(prefab));
        let error = Error::new(
            codes::ECS_PREFAB_ENTITY,
            format!(
                "{what} is prefab `{path}`'s, of entity {}, which the instance whose root is \
                 entity {} gives: change it, or the prefab's file, or unlink the instance first",
                self.name_of(entity),
                self.name_of(root)
            ),
        );
        let about = self.name_of(entity).about();
        error.with_about(if path.is_empty() {
            about
        } else {
            about.path(path)
        })
    }

    /// `entity`'s `component` at `path` as its prefab has it.
    ///
    /// - For an instance's root, it is the prefab root's, except its `Transform`.
    /// - For a given entity, it is what the outermost instance's prefab gives it, with the prefabs
    ///   inside.
    ///
    /// References to the prefab's entities point to the instance's.
    ///
    /// Fails:
    ///
    /// - with `ecs.no_prefab` for an entity no instance gives that's no instance's root, or a
    ///   component its prefab doesn't give it;
    /// - like [`claimer`](Self::claimer);
    /// - like [`get_field`](Self::get_field), for a path the component hasn't.
    pub(super) fn prefab_value(
        &self,
        entity: Entity,
        component: &str,
        path: &str,
    ) -> Result<Value> {
        let mut expanding = Expanding::default();
        let (instance, part) = match self.claimer(entity, &mut expanding)? {
            Some((_, instance, part)) => (instance, part),
            None => match self.instance(entity, &mut expanding)? {
                Some(instance) => (instance, 0),
                None => {
                    let error = Error::new(
                        codes::ECS_NO_PREFAB,
                        format!(
                            "entity {} is neither an instance's root nor an entity an instance's \
                             prefab gives",
                            self.name_of(entity)
                        ),
                    );
                    return Err(error.with_about(self.name_of(entity).about()));
                }
            },
        };
        let id = self.named(component)?;
        let given = instance.components(self, part).contains(&id);
        let column = given.then(|| instance.column(self, part, id)).flatten();
        let Some(column) = column else {
            let error = Error::new(
                codes::ECS_NO_PREFAB,
                format!(
                    "entity {}'s prefab gives it no `{component}`, which is its own",
                    self.name_of(entity)
                ),
            );
            let about = self.name_of(entity).about().component(component);
            return Err(error.with_about(about));
        };
        // Read through a world of one entity of it, as a path reads a component.
        let mut scratch = self.scratch();
        let held = scratch.take_slot();
        scratch.find_by_id(EntityId::new(1).expect("not zero"), held);
        scratch.place(
            held,
            EntityId::new(1).expect("not zero"),
            vec![(id, column)],
        );
        scratch.get_field(held, component, path)
    }

    /// What of live `entity` differs from its prefab, per [`Overrides`] and a scene save's
    /// comparison.
    ///
    /// `None` for an entity that no instance gives and that is no instance's root.
    ///
    /// Fails like `claimer`, as for a prefab whose text no longer loads.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn overrides(&self, entity: Entity) -> Result<Option<Overrides>> {
        let mut expanding = Expanding::default();
        let (root, instance, part) = match self.claimer(entity, &mut expanding)? {
            Some(claimed) => claimed,
            None => match self.instance(entity, &mut expanding)? {
                Some(instance) => (entity, instance, 0),
                None => return Ok(None),
            },
        };
        let &PrefabRoot(prefab) = self.get::<PrefabRoot>(root).expect("an instance's root");
        let given = instance.components(self, part);
        let own = [
            self.component::<Parent>(),
            self.component::<Transform>().filter(|_| part == 0),
            self.component::<PrefabRoot>().filter(|_| part == 0),
        ];
        let at = self.location(entity).expect("alive");
        let table = &self.tables[at.table as usize];
        let handles = instance.handles(self);
        let mut fields = Vec::new();
        let mut added = Vec::new();
        for (column, &component) in table.components().iter().enumerate() {
            if own.contains(&Some(component))
                || self.components.ty(component).is_opaque(self.types())
            {
                continue;
            }
            let name = self.components.name(component).to_owned();
            if !given.contains(&component) {
                added.push(name);
                continue;
            }
            let now = table.column_at(column).value(at.row as usize);
            let now = self.saved_value(entity, component, now);
            let was = instance
                .value_with(&handles, part, component)
                .expect("given");
            if super::diff::same(&now, self, &was, self) {
                continue;
            }
            let differ: Vec<String> = match (&now, &was) {
                (Value::Struct(now), Value::Struct(was))
                    if self.named_fields(component) && now.len() == was.len() =>
                {
                    let given = |of| instance.value_with(&handles, part, of);
                    let differ = now.iter().zip(was);
                    let differ = differ.filter(|((field, now), (_, was))| {
                        !super::diff::same(now, self, was, self)
                            && self.overrides_field(entity, component, field, was, given)
                    });
                    differ.map(|((field, _), _)| field.to_string()).collect()
                }
                _ => vec![String::new()],
            };
            if !differ.is_empty() {
                fields.push((name, differ));
            }
        }
        Ok(Some(Overrides {
            root: self.id(root).expect("alive"),
            prefab,
            fields,
            added,
        }))
    }

    /// Whether `component` is a struct of named fields, saved field by field for an instance's
    /// entity.
    pub(super) fn named_fields(&self, component: ComponentId) -> bool {
        let Type::Named(index) = self.components.ty(component) else {
            return false;
        };
        let shape = &self.types().info(index).shape;
        matches!(shape, Shape::Struct { tuple: false, .. })
    }

    /// Links live `root` to `prefab` ([`Operation::Link`](super::Operation::Link)).
    ///
    /// It gives `root` a [`PrefabRoot`] and spawns nothing. The subtree already holds the prefab's
    /// entities under the IDs the instance mixes, as an unlink or a save as a prefab left them.
    ///
    /// Fails, changing nothing:
    ///
    /// - with `asset.no_prefab` for a prefab another context added;
    /// - like [`Expanding::template`], if the template fails to load;
    /// - like [`linkable`](Self::linkable).
    pub(super) fn link(&mut self, root: Entity, prefab: Prefab) -> Result<()> {
        if !self.assets.has_prefab(prefab) {
            let message = "it names a prefab the world's assets haven't, as another context's";
            return Err(Error::new(codes::ASSET_NO_PREFAB, message));
        }
        let template = Expanding::default().template(self, prefab)?;
        let named = format!("prefab `{}`", self.assets.prefab_path(prefab));
        self.linkable(root, template, &named).map_err(|error| {
            if error.code() != codes::ECS_PREFAB_MISSING {
                return error;
            }
            let message = format!(
                "{error}: a link spawns nothing, so the entity and those under it must hold all \
                 that the prefab gives"
            );
            error.with_message(message)
        })?;
        self.put(root, PrefabRoot(prefab)).expect("alive");
        Ok(())
    }

    /// Fails unless live `root`'s subtree holds what an instance of `template`'s prefab gives.
    ///
    /// Passing means linking spawns nothing. Messages name the prefab `prefab`. Failures:
    ///
    /// - `reflect.has_component` if `root` has a `PrefabRoot`;
    /// - `ecs.bad_id` for the one ID an entity mixes to zero;
    /// - `ecs.prefab_missing` for a given entity that isn't alive, or lacks a component given it
    ///   (the root too);
    /// - `ecs.prefab_parent` for a given entity not under its prefab parent;
    /// - `ecs.prefab_entity` for a given entity with a `PrefabRoot` the prefab doesn't give it. A
    ///   scene saves such an entity and a load refuses it.
    pub(super) fn linkable(
        &self,
        root: Entity,
        template: Arc<Template>,
        prefab: &str,
    ) -> Result<()> {
        if self.get::<PrefabRoot>(root).is_some() {
            return Err(Error::new(
                codes::REFLECT_HAS_COMPONENT,
                "it has a `PrefabRoot` already: it's an instance's root, which an unlink makes an \
                 entity of its own",
            ));
        }
        let ids = template.ids(self.id(root).expect("alive"))?;
        let instance = Instance { template, ids };
        let link = self.component::<PrefabRoot>();
        let mut handles = None;
        for (part, &id) in instance.ids.iter().enumerate() {
            let missing = |what: String| {
                let message = format!("{prefab} gives {what}, which isn't there");
                let about = About::default().entity(id.get());
                Error::new(codes::ECS_PREFAB_MISSING, message).with_about(about)
            };
            let Some(entity) = self.entity(id) else {
                return Err(missing(format!("entity {id}")));
            };
            if part > 0 && self.parent(entity).expect("alive") != instance.parent(self, part) {
                let message = format!(
                    "{prefab} gives entity {id} under another parent than it has: a prefab's \
                     entities are linked under the parents it gives them"
                );
                let about = About::default().entity(id.get());
                return Err(Error::new(codes::ECS_PREFAB_PARENT, message).with_about(about));
            }
            let at = self.location(entity).expect("alive");
            let table = &self.tables[at.table as usize];
            if let Some(&gone) =
                (instance.components(self, part).iter()).find(|&&component| !table.has(component))
            {
                let name = self.components.name(gone);
                return Err(missing(format!("entity {id} a `{name}`")));
            }
            if part > 0
                && let Some(&held) = self.get::<PrefabRoot>(entity)
                && (link.and_then(|link| {
                    let handles = handles.get_or_insert_with(|| instance.handles(self));
                    instance.column_with(handles, part, link)
                }))
                .is_none_or(|given| given.vec::<PrefabRoot>()[0] != held)
            {
                let message = format!(
                    "{prefab} gives entity {id} another `PrefabRoot` than it has, or none: an \
                     instance's entities link the prefabs its prefab links them to, so take its \
                     `PrefabRoot` away or unlink it first"
                );
                let about = About::default().entity(id.get());
                return Err(Error::new(codes::ECS_PREFAB_ENTITY, message).with_about(about));
            }
        }
        Ok(())
    }

    /// Fills in `instance` at live `root`, which has `instance`'s ID and `PrefabRoot`.
    ///
    /// - Gives `root` the prefab root's other components, except its `Transform`.
    /// - Spawns the prefab's other entities under it with `instance`'s IDs, which no living entity
    ///   has. Children spawn in ID order, like a scene's load, with references retargeted to the
    ///   instance's.
    /// - Spawns models' nodes.
    ///
    /// Returns the component types given the root.
    pub(super) fn spawn_instance(&mut self, root: Entity, instance: &Instance) -> Vec<ComponentId> {
        let template = &instance.template;
        debug_assert!(
            self.ancestor_depth(root.index)
                .saturating_add(template.max_depth)
                <= MAX_HIERARCHY_DEPTH
        );
        let mut handles = vec![root];
        for &id in &instance.ids[1..] {
            let entity = self.take_slot();
            self.find_by_id(id, entity);
            handles.push(entity);
        }
        let by_handle: HashMap<Entity, Entity> = (template.parts.iter())
            .map(|part| part.handle)
            .zip(handles.iter().copied())
            .collect();
        let retarget = |column: &mut dyn AnyColumn| {
            column.entities_mut(0, &mut |entity| {
                *entity = by_handle.get(entity).copied().unwrap_or(Entity::DEAD);
            });
        };
        let mut given = Vec::new();
        for component in instance.components(self, 0) {
            let at = self.location(root).expect("alive");
            if self.tables[at.table as usize].has(component) {
                continue;
            }
            let (_, column) = (template.parts[0].row.iter())
                .find(|&&(of, _)| of == component)
                .expect("the root's");
            let mut column = column.cloned();
            retarget(&mut *column);
            self.give(root, at, component, column);
            given.push(component);
        }
        let parent_type = self.component::<Parent>();
        let parent_type = parent_type.expect("every world has registered `Parent`");
        let mut links = Vec::with_capacity(handles.len());
        for (part, of) in template.parts.iter().enumerate().skip(1) {
            let up = handles[of.parent.expect("a part but the root has a parent")];
            let mut row: Vec<(ComponentId, Box<dyn AnyColumn>)> = (of.row.iter())
                .map(|(component, column)| {
                    let mut column = column.cloned();
                    retarget(&mut *column);
                    (*component, column)
                })
                .collect();
            let column: Box<dyn AnyColumn> = Box::new(vec![Parent(up)]);
            row.push((parent_type, column));
            row.sort_unstable_by_key(|&(component, _)| component);
            self.place(handles[part], instance.ids[part], row);
            links.push((instance.ids[part], handles[part], up));
        }
        links.sort_unstable_by_key(|&(id, ..)| id);
        for &(_, child, up) in &links {
            self.append(up.index, child.index);
        }
        let model = self.component::<ModelRoot>();
        if given.iter().any(|&component| Some(component) == model) {
            self.fit_nodes(root, None);
        }
        for &entity in &handles[1..] {
            if self.get::<ModelRoot>(entity).is_some() {
                self.fit_nodes(entity, None);
            }
        }
        given
    }

    /// [`refits_all`](Self::refits_all) of one prefab, whose file holds `text`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn refits(&self, prefab: Prefab, text: &Arc<str>) -> Result<Refits> {
        self.refits_all(&[(prefab, Arc::clone(text))])
    }

    /// What each instance takes when each prefab's file in `texts` holds its text there in place
    /// of what it held, for [`refit_prefab`](Self::refit_prefab).
    ///
    /// It holds each outermost instance as its prefab gave it and as it gives it now. What it held
    /// may be from an earlier build (`Expanding::earlier`). A context checks that every world
    /// takes the texts before any world does.
    ///
    /// An instance of another prefab, whose text doesn't load as it is, takes nothing.
    ///
    /// Fails with `ecs.id_taken` where a text gives an entity that the world has one of its own
    /// for, linked otherwise.
    ///
    /// It also fails like `Expanding::template` for a prefab as it was or as `texts` hold it, with
    /// instances here or without. An example is `scene.prefab_cycle` for a text that links its own
    /// prefab.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn refits_all(&self, texts: &[(Prefab, Arc<str>)]) -> Result<Refits> {
        let _zone = gg_core::zone!();
        let mut roots: Vec<Entity> = self
            .query::<(Entity, &PrefabRoot)>()
            .map(|(e, _)| e)
            .collect();
        roots.sort_unstable_by_key(|&root| (self.depth(root), self.id(root)));
        let mut was = Expanding::earlier();
        let mut now = Expanding::with_texts(texts);
        let mut claimed = HashSet::new();
        let mut broken = HashSet::new();
        let mut instances = Vec::new();
        for root in roots {
            let id = self.id(root).expect("alive");
            let &PrefabRoot(prefab) = self.get(root).expect("a root");
            if claimed.contains(&id) || broken.contains(&prefab) {
                continue;
            }
            let old = self.instance(root, &mut was);
            let refit = old.and_then(|old| Ok((old, self.instance(root, &mut now)?)));
            let (old, new) = match refit {
                Ok((old, new)) => (old.expect("a root"), new.expect("a root")),
                Err(error) => {
                    // Its prefab's text may name what a rebuild took away, which holds up no other.
                    let given = texts.iter().any(|&(of, _)| of == prefab);
                    if given || self.instance(root, &mut Expanding::default()).is_ok() {
                        return Err(error);
                    }
                    broken.insert(prefab);
                    continue;
                }
            };
            self.can_take_in(&old, &new)?;
            claimed.extend(old.ids[1..].iter().copied());
            instances.push((old, new));
        }
        for &(prefab, _) in texts {
            now.template(self, prefab)?;
        }
        Ok(Refits {
            world: self.serial,
            instances,
        })
    }

    /// Checks that an entity which `new` gives and `old` didn't links what `new` has it link, where
    /// the world holds one with its ID. An unlink leaves such entities as the world's own.
    ///
    /// Fails with `ecs.id_taken` otherwise, because a scene saved with both links doesn't load.
    #[cfg(feature = "dev")]
    fn can_take_in(&self, old: &Instance, new: &Instance) -> Result<()> {
        let had: HashSet<EntityId> = old.ids.iter().copied().collect();
        let link = self.component::<PrefabRoot>();
        for (part, &id) in new.ids.iter().enumerate().skip(1) {
            let Some(entity) = self.entity(id).filter(|_| !had.contains(&id)) else {
                continue;
            };
            let mut row = new.template.parts[part].row.iter();
            let gives = row.find(|(component, _)| Some(*component) == link);
            let gives = gives.map(|(_, column)| column.vec::<PrefabRoot>()[0].0);
            let holds = self.get::<PrefabRoot>(entity).map(|link| link.0);
            if gives != holds {
                let first = match gives {
                    None => "unlink or delete",
                    Some(_) => "delete",
                };
                let message = format!(
                    "the prefab's file now gives entity {id} to instance {}, but the scene has an \
                     entity of its own with that ID, which links otherwise: {first} that one first",
                    new.ids[0]
                );
                let about = self.name_of(entity).about();
                return Err(Error::new(codes::ECS_ID_TAKEN, message).with_about(about));
            }
        }
        Ok(())
    }

    /// Has each instance take what its prefabs' files hold now, per `refits` from
    /// [`refits_all`](Self::refits_all) in this world:
    ///
    /// - a field still as the prefab gave it takes the new value. A differing field is kept;
    /// - a newly given component is added. A component no longer given is removed where it's as
    ///   given;
    /// - a newly given entity is spawned under its parent. An entity no longer given is despawned.
    ///   What the prefab didn't give moves out from under it first, to the nearest ancestor that
    ///   stays, warning `ecs.prefab_left`;
    /// - a newly given entity that the world has already, as one of its own, moves under its parent
    ///   and gains the components it lacks. What it has stays as its own, warning
    ///   `ecs.prefab_took`;
    /// - an entity still under its old prefab parent moves under the new one before the old
    ///   parent goes, so it doesn't go with it. One that would go under its own descendant, which
    ///   code moved there, stays, warning `ecs.parent_cycle`;
    /// - models' nodes follow their roots' models.
    ///
    /// Instances inside others' prefabs take it through the outermost instance. So do instances
    /// of other prefabs linking it.
    ///
    /// # Panics
    ///
    /// If `refits` is another world's.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn refit_prefab(&mut self, refits: Refits) {
        let _zone = gg_core::zone!();
        assert_eq!(
            refits.world, self.serial,
            "a world takes the refits found in it"
        );
        let mut spawned = HashSet::new();
        for (old, new) in refits.instances {
            self.refit(&old, &new, &mut spawned);
        }
    }

    /// Adds the prefab that each instance links to `linked`, those inside others' prefabs too, and
    /// those in the texts that cells gone out keep.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn linked_prefabs(&self, linked: &mut HashSet<Prefab>) {
        linked.extend(self.query::<&PrefabRoot>().map(|root| root.0));
        let cells = self.resource::<crate::cell_state::CellState>().into_iter();
        let kept = cells.flat_map(|cells| cells.kept.values().flat_map(|kept| &kept.texts));
        let names = kept.flat_map(|kept| super::scene::links(&kept.text));
        linked.extend(names.filter_map(|name| self.assets().prefab(&name)));
    }

    /// The IDs an instance of `prefab` rooted at entity `root` gives, without the root's.
    ///
    /// None where the prefab's template doesn't load.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn given_by(&self, root: EntityId, prefab: Prefab) -> Vec<EntityId> {
        let template = Expanding::default().template(self, prefab);
        let ids = template.and_then(|template| template.ids(root));
        ids.map_or_else(|_| Vec::new(), |ids| ids[1..].to_vec())
    }

    /// The outermost instances in live `root`'s subtree (per [`claims_made`](Self::claims_made)),
    /// by root ID with template.
    ///
    /// An operation that takes them out keeps these. Then [`refit_kept`](Self::refit_kept) can
    /// apply the prefab's file changes once an undo or redo puts them back.
    #[cfg(feature = "dev")]
    pub(super) fn kept_instances(&self, root: Entity) -> Vec<(EntityId, Arc<Template>)> {
        let instances = self.claims_made(&[root]).instances.into_iter();
        let kept =
            instances.map(|(root, instance)| (self.id(root).expect("alive"), instance.template));
        kept.collect()
    }

    /// Has each instance in `kept` take what its prefab gives now in place of then, like
    /// [`refit_prefab`](Self::refit_prefab).
    ///
    /// `kept` comes from [`kept_instances`](Self::kept_instances), put back by an undo or redo. It
    /// skips an instance gone with one refitted before it. It also skips one whose template
    /// doesn't load now, which a save then refuses.
    #[cfg(feature = "dev")]
    pub(super) fn refit_kept(&mut self, kept: &[(EntityId, Arc<Template>)]) {
        let mut now = Expanding::default();
        let mut spawned = HashSet::new();
        for (id, template) in kept {
            let Some(root) = self.entity(*id) else {
                continue;
            };
            let (Ok(ids), Ok(Some(new))) = (template.ids(*id), self.instance(root, &mut now))
            else {
                continue;
            };
            let template = Arc::clone(template);
            self.refit(&Instance { template, ids }, &new, &mut spawned);
        }
    }

    #[cfg(feature = "dev")]
    fn depth(&self, entity: Entity) -> usize {
        let mut depth = 0;
        let mut at = entity;
        while let Some(up) = self.parent(at).expect("alive") {
            at = up;
            depth += 1;
        }
        depth
    }

    /// Refits one instance with a live root from `old` to `new`; see
    /// [`refit_prefab`](Self::refit_prefab).
    ///
    /// `spawned` holds what the refits before it, of the same change, spawned, and it adds its own.
    /// One instance may take in the root of another, and each of the two is refitted.
    #[cfg(feature = "dev")]
    fn refit(&mut self, old: &Instance, new: &Instance, spawned: &mut HashSet<EntityId>) {
        let old_parts: HashMap<EntityId, usize> = (old.ids.iter().enumerate())
            .map(|(part, &id)| (id, part))
            .collect();
        let new_parts: HashSet<EntityId> = new.ids.iter().copied().collect();
        // Each part comes after its parent, so a parent is placed before it's asked about.
        let downward = new.template.downward();
        // Parts the prefab gives now that no living entity has, under a parent that's alive or
        // comes with them, within `MAX_HIERARCHY_DEPTH`.
        let mut depths: Vec<Option<u32>> = vec![None; new.ids.len()];
        if let Some(root_entity) = self.entity(new.ids[0]) {
            depths[0] = Some(self.ancestor_depth(root_entity.index));
        }
        let mut fresh = vec![false; new.ids.len()];
        // Parts the prefab gives now that the world has as its own, which the instance takes in.
        let mut took: Vec<EntityId> = Vec::new();
        for &part in &downward[1..] {
            let id = new.ids[part];
            if let Some(existing) = self.entity(id) {
                depths[part] = Some(self.ancestor_depth(existing.index));
                if !old_parts.contains_key(&id) && !spawned.contains(&id) {
                    took.push(id);
                }
                continue;
            }
            let up = new.template.parts[part]
                .parent
                .expect("a part but the root has a parent");
            let placed = fresh[up] || self.entity(new.ids[up]).is_some();
            if !old_parts.contains_key(&id) && placed {
                let parent_depth = depths[up].expect("placed parent has depth");
                let child_depth = parent_depth.saturating_add(1);
                if child_depth > MAX_HIERARCHY_DEPTH {
                    tracing::warn!(
                        code = codes::ECS_PARENT_TOO_DEEP.as_str(),
                        entity = %id,
                        max_depth = MAX_HIERARCHY_DEPTH,
                        "Entity {id} from the refitted prefab isn't spawned, nor what's under it: \
                         the hierarchy would be deeper than {MAX_HIERARCHY_DEPTH} levels"
                    );
                    continue;
                }
                fresh[part] = true;
                spawned.insert(id);
                depths[part] = Some(child_depth);
            }
        }
        let mut exclusive: Vec<(ComponentId, Entity)> = Vec::new();
        if fresh.contains(&true) {
            let entities = self.spawn_fresh(new, &fresh);
            let exclusives: Vec<(ComponentId, &'static str)> =
                self.components.exclusives().collect();
            for (component, field) in exclusives {
                let name = self.components.name(component);
                for &entity in &entities {
                    if matches!(self.get_field(entity, name, field), Ok(Value::Bool(true))) {
                        exclusive.push((component, entity));
                    }
                }
            }
        }
        // Entities move under parents alive or just spawned. They move before the entities the
        // prefab no longer gives go, so none goes with them.
        for &part in &downward[1..] {
            let id = new.ids[part];
            let Some(entity) = self.entity(id) else {
                continue;
            };
            let under = self.parent(entity).expect("alive");
            let was = old_parts.get(&id).map(|&was| old.parent(self, was));
            let to = new.parent(self, part);
            if was.unwrap_or(under) == under
                && under != to
                && let Some(to) = to
            {
                // One of the world's own may hold the instance, which then takes its place.
                let root = self.entity(new.ids[0]).expect("a live root");
                let mut up = std::iter::successors(Some(root), |&at| self.parent_of(at.index));
                if was.is_none() && up.any(|up| up == entity) {
                    let up = self.set_parent(root, under);
                    up.expect("an ancestor, so no cycle, and nearer the top");
                }
                // A parent code moved it under keeps it where it is. So does a move the hierarchy
                // refuses: under an entity code moved under it.
                if let Err(error) = self.set_parent(entity, Some(to)) {
                    gg_core::log_warn!(
                        error,
                        entity = %id,
                        "{error:#}; the prefab's file now puts it there, and it stays where it is"
                    );
                }
            }
        }
        // Plan component refits while removed parts are still alive, so references to them compare
        // distinct from dead handles (like an override to `Entity::DEAD`).
        let old_handles = old.handles(self);
        let new_handles = new.handles(self);
        let parent_type = self.component::<Parent>().expect("registered");
        let link = self.component::<PrefabRoot>();
        let mut planned: Vec<(usize, Vec<(ComponentId, RefitAction)>)> = Vec::new();
        let mut unlinked: Vec<EntityId> = Vec::new();
        for (part, &id) in new.ids.iter().enumerate() {
            let (Some(entity), false) = (self.entity(id), fresh[part]) else {
                continue;
            };
            let was = old_parts.get(&id).copied();
            let mut types = was.map_or_else(Vec::new, |was| old.components(self, was));
            types.extend(new.components(self, part));
            if was.is_none() {
                types.extend(link);
            }
            types.retain(|&component| component != parent_type);
            types.sort_unstable();
            types.dedup();
            let mut actions = Vec::new();
            for component in types {
                let given = match was {
                    Some(was) => old.value_with(&old_handles, was, component),
                    // One taken in keeps its values, except for its link: only the prefab gives
                    // those of an instance's entities.
                    None if Some(component) == link => {
                        let link = self.get::<PrefabRoot>(entity);
                        link.map(crate::reflect::Reflect::to_value)
                    }
                    None => None,
                };
                let action = self.plan_refit_component(
                    entity,
                    component,
                    given,
                    new.value_with(&new_handles, part, component),
                );
                if let Some(action) = action {
                    if was.is_none() && Some(component) == link {
                        let gave = self.instance_made(entity, &mut Expanding::as_made());
                        unlinked.extend(gave.iter().flat_map(|gave| &gave.ids[1..]));
                    }
                    actions.push((component, action));
                }
            }
            if !actions.is_empty() {
                planned.push((part, actions));
            }
        }
        let goes = |id: &EntityId| !new_parts.contains(id) && self.entity(*id).is_some();
        let mut listed: HashSet<EntityId> = HashSet::new();
        let mut went: Vec<EntityId> = (old.ids[1..].iter().chain(&unlinked).copied())
            .filter(|id| goes(id) && listed.insert(*id))
            .collect();
        // One that an author gave another prefab takes along what that one gave it.
        for at in 0..went.len() {
            let root = self.entity(went[at]).expect("alive");
            let gave = self.instance(root, &mut Expanding::default());
            let Ok(Some(gave)) = gave else {
                continue;
            };
            went.extend((gave.ids.iter().copied()).filter(|id| goes(id) && listed.insert(*id)));
        }
        self.move_out_of(&went);
        if let Some(first) = took.first() {
            tracing::warn!(
                code = codes::ECS_PREFAB_TOOK.as_str(),
                entity = %first,
                taken = took.len(),
                "The prefab of instance {} gives what the world had as its own, so the instance \
                 took it in, with the values it had: {}",
                new.ids[0],
                super::nodes::listed(&took)
            );
        }
        for id in went {
            if let Some(entity) = self.entity(id) {
                self.despawn(entity).expect("alive");
            }
        }
        for (part, actions) in planned {
            let Some(entity) = self.entity(new.ids[part]) else {
                continue;
            };
            let types = |go: bool| {
                let goes = |action: &RefitAction| matches!(action, RefitAction::Remove);
                let types = actions.iter().filter(|(_, action)| goes(action) == go);
                types.map(|&(component, _)| component).collect::<Vec<_>>()
            };
            self.make_before_refit(entity, &types(false), &types(true));
            let model = self.get::<ModelRoot>(entity).copied();
            for (component, action) in actions {
                let given = || new.column_with(&new_handles, part, component);
                if self.apply_refit_component(entity, component, action, given) {
                    exclusive.push((component, entity));
                }
            }
            if self.get::<ModelRoot>(entity).copied() != model {
                self.fit_nodes(entity, None);
            }
        }
        let mut by_component: BTreeMap<ComponentId, Vec<Entity>> = BTreeMap::new();
        for (component, entity) in exclusive {
            if self.contains(entity) {
                by_component.entry(component).or_default().push(entity);
            }
        }
        for (component, keeping) in by_component {
            self.exclude_others_for(component, &keeping);
        }
    }

    /// Moves what stays out from under the live entities `went`, which an instance's prefab no
    /// longer gives. Each goes to the nearest ancestor that stays.
    ///
    /// Those are what the prefab didn't give, and what it gives under a parent the hierarchy
    /// refused.
    ///
    /// Nothing undoes a prefab's change, so it warns `ecs.prefab_left` of what moved.
    #[cfg(feature = "dev")]
    fn move_out_of(&mut self, went: &[EntityId]) {
        let gone: HashSet<EntityId> = went.iter().copied().collect();
        for &from in went {
            let entity = self.entity(from).expect("alive");
            // A model's nodes go with their root, so what's under them moves out too.
            let mut moved = Vec::new();
            let mut next: Vec<Entity> = self.children(entity).expect("alive").collect();
            while let Some(child) = next.pop() {
                let id = self.id(child).expect("alive");
                if self.get::<crate::ModelNode>(child).is_some() {
                    next.extend(self.children(child).expect("alive"));
                } else if !gone.contains(&id) {
                    moved.push((id, child));
                }
            }
            if moved.is_empty() {
                continue;
            }
            moved.sort_unstable_by_key(|&(id, _)| id);
            let goes = |world: &World, up: Entity| {
                world.get::<crate::ModelNode>(up).is_some()
                    || gone.contains(&world.id(up).expect("alive"))
            };
            let mut stays = self.parent(entity).expect("alive");
            while let Some(up) = stays.filter(|&up| goes(self, up)) {
                stays = self.parent(up).expect("alive");
            }
            for &(_, child) in &moved {
                let up = self.set_parent(child, stays);
                up.expect("an ancestor, so no cycle, and nearer the root");
            }
            let place = stays.map_or_else(
                || "to the top".to_owned(),
                |up| format!("under entity {}", self.id(up).expect("alive")),
            );
            let named: Vec<EntityId> = moved.iter().map(|&(id, _)| id).collect();
            tracing::warn!(
                code = codes::ECS_PREFAB_LEFT.as_str(),
                entity = %from,
                moved = moved.len(),
                "The prefab no longer gives entity {from}, so what stays of what was under it \
                 moved {place}: {}. Save the scene, whose file still names the entity that went",
                super::nodes::listed(&named)
            );
        }
    }

    /// Plans how `entity`'s `component` refits from `old` to `new`, field by field for a struct of
    /// named fields; see [`refit_prefab`](Self::refit_prefab).
    ///
    /// It compares what `entity` holds as a save writes it, as a prefab's text holds it. So a
    /// generated map as its generator made it is as given.
    #[cfg(feature = "dev")]
    fn plan_refit_component(
        &self,
        entity: Entity,
        component: ComponentId,
        old: Option<Value>,
        new: Option<Value>,
    ) -> Option<RefitAction> {
        let name = self.components.name(component);
        let now = self.get_field(entity, name, "").ok();
        let now = now.map(|now| self.saved_value(entity, component, now));
        let same = |a: &Value, b: &Value| super::diff::same(a, self, b, self);
        match (old, new, now) {
            (Some(old), Some(new), Some(now)) => {
                let changed: Vec<(String, Value)> = match (&old, &new, &now) {
                    (Value::Struct(old), Value::Struct(new), Value::Struct(now))
                        if old.len() == new.len() && old.len() == now.len() =>
                    {
                        let fields = old.iter().zip(new).zip(now);
                        let fields = fields.filter(|(((_, old), (_, new)), (_, now))| {
                            same(now, old) && !same(old, new)
                        });
                        let fields = fields.map(|(((name, _), (_, new)), _)| (name, new));
                        fields
                            .map(|(name, new)| (name.to_string(), new.clone()))
                            .collect()
                    }
                    _ if same(&now, &old) && !same(&old, &new) => vec![(String::new(), new)],
                    _ => Vec::new(),
                };
                (!changed.is_empty()).then_some(RefitAction::Set(changed))
            }
            (None, Some(new), None) => Some(RefitAction::Add(new)),
            (Some(old), None, Some(now)) if same(&now, &old) => Some(RefitAction::Remove),
            _ => None,
        }
    }

    /// Applies `action` from [`plan_refit_component`](Self::plan_refit_component) to live `entity`
    /// and returns whether it set or added an exclusive field that is now `true`.
    ///
    /// `given` makes the component as the prefab gives it now. A field that gains what's opaque
    /// comes from that, because no value makes it. A field refused all the same stays, with a
    /// warning.
    #[cfg(feature = "dev")]
    fn apply_refit_component(
        &mut self,
        entity: Entity,
        component: ComponentId,
        action: RefitAction,
        given: impl Fn() -> Option<Box<dyn AnyColumn>>,
    ) -> bool {
        let name = self.components.name(component).to_owned();
        let exclusive = self.components.exclusive(component);
        match action {
            RefitAction::Set(changed) => {
                let mut wrote_exclusive = false;
                for (path, value) in changed {
                    if exclusive.is_some_and(|field| path.is_empty() || path == field) {
                        wrote_exclusive = true;
                    }
                    // Writes a nested instance's link too. The outer instance's refit spawns and
                    // despawns its entities itself.
                    let mut set = self
                        .write_field(entity, &name, &path, &value, true)
                        .map(drop);
                    if set
                        .as_ref()
                        .is_err_and(|error| error.code() == codes::REFLECT_OPAQUE)
                        && let Some(mut given) = given()
                    {
                        let types = self.components.types();
                        let to = reflect::resolve(types, &self.components.ty(component), &path);
                        set = to.and_then(|to| {
                            self.swap_field(entity, component, &to.steps, &mut *given)
                        });
                    }
                    if let Err(error) = set {
                        gg_core::log_warn!(
                            error,
                            entity = %self.id(entity).expect("alive"),
                            "{error:#}; the prefab's file now gives it another value, and it keeps \
                             its own"
                        );
                    }
                }
                wrote_exclusive
                    && exclusive.is_some_and(|field| {
                        matches!(self.get_field(entity, &name, field), Ok(Value::Bool(true)))
                    })
            }
            RefitAction::Add(new) => {
                let column = self.build(component, &name, &new);
                let column = column.expect("a prefab's value, which loaded, builds");
                let at = self.location(entity).expect("alive");
                self.give(entity, at, component, column);
                exclusive.is_some_and(|field| {
                    matches!(self.get_field(entity, &name, field), Ok(Value::Bool(true)))
                })
            }
            RefitAction::Remove => {
                let at = self.location(entity).expect("alive");
                self.take_out(entity, at, component);
                false
            }
        }
    }

    /// Spawns `new`'s parts marked in `fresh` under their parents, like
    /// [`spawn_instance`](Self::spawn_instance), and returns the spawned entities.
    #[cfg(feature = "dev")]
    fn spawn_fresh(&mut self, new: &Instance, fresh: &[bool]) -> Vec<Entity> {
        let mut handles: Vec<Option<Entity>> = new.ids.iter().map(|&id| self.entity(id)).collect();
        for (part, &id) in new.ids.iter().enumerate() {
            if fresh[part] {
                let entity = self.take_slot();
                self.find_by_id(id, entity);
                handles[part] = Some(entity);
            }
        }
        let template = &new.template;
        let by_handle: HashMap<Entity, Entity> = (template.parts.iter())
            .zip(&handles)
            .filter_map(|(part, handle)| Some((part.handle, (*handle)?)))
            .collect();
        let parent_type = self.component::<Parent>().expect("registered");
        let mut links = Vec::new();
        for (part, of) in template.parts.iter().enumerate() {
            if !fresh[part] {
                continue;
            }
            let up = handles[of.parent.expect("a part but the root")].expect("alive or fresh");
            let mut row: Vec<(ComponentId, Box<dyn AnyColumn>)> = (of.row.iter())
                .map(|(component, column)| {
                    let mut column = column.cloned();
                    column.entities_mut(0, &mut |entity| {
                        *entity = by_handle.get(entity).copied().unwrap_or(Entity::DEAD);
                    });
                    (*component, column)
                })
                .collect();
            let column: Box<dyn AnyColumn> = Box::new(vec![Parent(up)]);
            row.push((parent_type, column));
            row.sort_unstable_by_key(|&(component, _)| component);
            let entity = handles[part].expect("fresh");
            self.place(entity, new.ids[part], row);
            links.push((new.ids[part], entity, up));
        }
        links.sort_unstable_by_key(|&(id, ..)| id);
        for &(_, child, up) in &links {
            self.append(up.index, child.index);
        }
        for &(_, entity, _) in &links {
            if self.get::<ModelRoot>(entity).is_some() {
                self.fit_nodes(entity, None);
            }
        }
        links.into_iter().map(|(_, entity, _)| entity).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::WorldInternal;
    #[cfg(feature = "dev")]
    use crate::ecs::{Component, Writable};

    #[derive(Clone, Debug, PartialEq, crate::Component)]
    struct Target {
        to: Option<Entity>,
    }

    #[cfg(feature = "dev")]
    #[derive(Clone, Debug, PartialEq, crate::Reflect)]
    struct Solo {
        primary: bool,
        tag: u32,
    }

    #[cfg(feature = "dev")]
    impl Component for Solo {
        fn exclusive() -> Option<&'static str> {
            Some("primary")
        }
    }

    #[cfg(feature = "dev")]
    impl Writable for Solo {}

    /// `Claims::of_root` and `Claims::value` index roots and remap internal handles in O(1).
    #[test]
    fn claims_indexes_roots_and_remaps_values() {
        let mut world = World::seeded(11);
        world.register::<Transform>().expect("registered");
        world.register::<Target>().expect("registered");
        let text = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (Transform: ()),\n",
            "  \"0000000000000002\": (\n",
            "    Parent: (\"0000000000000001\"),\n",
            "    Target: (to: Some(\"0000000000000003\")),\n",
            "  ),\n",
            "  \"0000000000000003\": (Parent: (\"0000000000000001\")),\n",
            "})\n",
        );
        let prefab = world.assets_mut().add_prefab(
            "prefabs/pair.scene".into(),
            "prefabs/pair.scene".into(),
            Some(text.into()),
        );
        let r1 = prefab.spawn(&mut world, Transform::IDENTITY).expect("r1");
        let r2 = prefab.spawn(&mut world, Transform::IDENTITY).expect("r2");

        let claims = world
            .claims(&[r1, r2], &mut Expanding::default())
            .expect("claims");
        let at1 = claims.of_root(r1).expect("r1 indexed");
        let at2 = claims.of_root(r2).expect("r2 indexed");
        assert_ne!(at1, at2);
        assert_eq!(claims.instances[at1].0, r1);
        assert_eq!(claims.instances[at2].0, r2);

        let target_id = world.component::<Target>().expect("registered");
        for (root, at) in [(r1, at1), (r2, at2)] {
            let children: Vec<Entity> = world.children(root).expect("alive").collect();
            let holder = children
                .iter()
                .copied()
                .find(|&e| world.get::<Target>(e).is_some())
                .expect("holder");
            let peer = children
                .iter()
                .copied()
                .find(|&e| e != holder)
                .expect("peer");
            let holder_id = world.id(holder).expect("alive");
            let (claimed_at, part) = claims.of(holder_id).expect("claimed");
            assert_eq!(claimed_at, at);
            let value = claims.value(at, part, target_id).expect("given");
            assert_eq!(
                value,
                Value::Struct(vec![(
                    "to".into(),
                    Value::Option(Some(Box::new(Value::Entity(peer)))),
                )])
            );
        }

        // Round-trip scene save using `Claims::of_root` and `Claims::value`.
        let saved = world.save_scene(&[r1, r2]).expect("saved");
        let mut reloaded = World::seeded(12);
        reloaded.register::<Transform>().expect("registered");
        reloaded.register::<Target>().expect("registered");
        reloaded.register::<PrefabRoot>().expect("registered");
        reloaded.assets_mut().add_prefab(
            "prefabs/pair.scene".into(),
            "prefabs/pair.scene".into(),
            Some(text.into()),
        );
        let roots = reloaded.load_scene(&saved).expect("reloaded");
        assert_eq!(roots.len(), 2);
        assert_eq!(reloaded.save_scene(&roots).expect("resaved"), saved);
    }

    /// Overriding a reference to `Entity::DEAD` is preserved when refit removes the entity the
    /// prefab previously referenced (both when updating the field and when removing the component).
    #[cfg(feature = "dev")]
    #[test]
    fn refit_preserves_dead_override_when_referenced_part_removed() {
        let mut world = World::seeded(21);
        world.register::<Transform>().expect("registered");
        world.register::<Target>().expect("registered");
        let v1 = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (Transform: ()),\n",
            "  \"0000000000000002\": (\n",
            "    Parent: (\"0000000000000001\"),\n",
            "    Target: (to: Some(\"0000000000000003\")),\n",
            "  ),\n",
            "  \"0000000000000003\": (Parent: (\"0000000000000001\")),\n",
            "})\n",
        );
        let prefab = world.assets_mut().add_prefab(
            "prefabs/ref.scene".into(),
            "prefabs/ref.scene".into(),
            Some(v1.into()),
        );
        let r1 = prefab.spawn(&mut world, Transform::IDENTITY).expect("r1");
        let r2 = prefab.spawn(&mut world, Transform::IDENTITY).expect("r2");

        let holder_of = |world: &World, root: Entity| {
            world
                .children(root)
                .expect("alive")
                .find(|&e| world.get::<Target>(e).is_some())
                .expect("holder")
        };
        let a1 = holder_of(&world, r1);
        let a2 = holder_of(&world, r2);
        // Override `a1`'s target to `Entity::DEAD`; leave `a2` matching the prefab (`Some(B2)`).
        world.get_mut::<Target>(a1).expect("target").to = Some(Entity::DEAD);

        // v2 removes part 3 and retargets part 2 to root (part 1).
        let v2: Arc<str> = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (Transform: ()),\n",
            "  \"0000000000000002\": (\n",
            "    Parent: (\"0000000000000001\"),\n",
            "    Target: (to: Some(\"0000000000000001\")),\n",
            "  ),\n",
            "})\n",
        )
        .into();
        let refits = world.refits(prefab, &v2).expect("refits");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v2));
        world.refit_prefab(refits);

        assert_eq!(
            world.get::<Target>(a1),
            Some(&Target {
                to: Some(Entity::DEAD)
            }),
            "override to Entity::DEAD must not be clobbered when referenced part is despawned"
        );
        assert_eq!(
            world.get::<Target>(a2),
            Some(&Target { to: Some(r2) }),
            "un-overridden instance updates to the new target"
        );

        // Also test removing the component completely while despawning the referenced part.
        let mut world = World::seeded(22);
        world.register::<Transform>().expect("registered");
        world.register::<Target>().expect("registered");
        let prefab = world.assets_mut().add_prefab(
            "prefabs/ref2.scene".into(),
            "prefabs/ref2.scene".into(),
            Some(v1.into()),
        );
        let r1 = prefab.spawn(&mut world, Transform::IDENTITY).expect("r1");
        let r2 = prefab.spawn(&mut world, Transform::IDENTITY).expect("r2");
        let a1 = holder_of(&world, r1);
        let a2 = holder_of(&world, r2);
        world.get_mut::<Target>(a1).expect("target").to = Some(Entity::DEAD);

        let v3: Arc<str> = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (Transform: ()),\n",
            "  \"0000000000000002\": (Parent: (\"0000000000000001\")),\n",
            "})\n",
        )
        .into();
        let refits = world.refits(prefab, &v3).expect("refits");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v3));
        world.refit_prefab(refits);

        assert_eq!(
            world.get::<Target>(a1),
            Some(&Target {
                to: Some(Entity::DEAD)
            }),
            "overridden component must not be removed when referenced part is despawned"
        );
        assert_eq!(
            world.get::<Target>(a2),
            None,
            "un-overridden component is removed"
        );
    }

    /// Refitting an exclusive field to `true` (via field edit, added component, or fresh child)
    /// clears that field on other entities, matching `spawn_instance`.
    #[cfg(feature = "dev")]
    #[test]
    fn refit_excludes_other_entities_when_setting_exclusive_field() {
        let mut world = World::seeded(31);
        world.register::<Transform>().expect("registered");
        world.register::<Solo>().expect("registered");

        let outsider = world.spawn(Solo {
            primary: true,
            tag: 0,
        });
        let v1 = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (Transform: (), Solo: (primary: false, tag: 1)),\n",
            "})\n",
        );
        let prefab = world.assets_mut().add_prefab(
            "prefabs/solo.scene".into(),
            "prefabs/solo.scene".into(),
            Some(v1.into()),
        );
        let inst = prefab.spawn(&mut world, Transform::IDENTITY).expect("inst");
        assert!(world.get::<Solo>(outsider).expect("solo").primary);

        // 1. Existing component field changes `primary: false -> true`.
        let v2: Arc<str> =
            "(entities: {\"0000000000000001\": (Transform: (), Solo: (primary: true, tag: 1))})\n"
                .into();
        let refits = world.refits(prefab, &v2).expect("refits v2");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v2));
        world.refit_prefab(refits);
        assert!(world.get::<Solo>(inst).expect("solo").primary);
        assert!(!world.get::<Solo>(outsider).expect("solo").primary);

        // Changing a non-exclusive sibling field does not clear another entity's exclusive field.
        world.get_mut::<Solo>(outsider).expect("solo").primary = true;
        let v2b: Arc<str> =
            "(entities: {\"0000000000000001\": (Transform: (), Solo: (primary: true, tag: 2))})\n"
                .into();
        let refits = world.refits(prefab, &v2b).expect("refits v2b");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v2b));
        world.refit_prefab(refits);
        assert!(world.get::<Solo>(outsider).expect("solo").primary);

        // 2. Adding a new exclusive component with `primary: true` on an existing part.
        let v3: Arc<str> = "(entities: {\"0000000000000001\": (Transform: ())})\n".into();
        let refits = world.refits(prefab, &v3).expect("refits v3");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v3));
        world.refit_prefab(refits);
        assert!(world.get::<Solo>(inst).is_none());
        world.get_mut::<Solo>(outsider).expect("solo").primary = true;

        let v4: Arc<str> =
            "(entities: {\"0000000000000001\": (Transform: (), Solo: (primary: true, tag: 3))})\n"
                .into();
        let refits = world.refits(prefab, &v4).expect("refits v4");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v4));
        world.refit_prefab(refits);
        assert!(world.get::<Solo>(inst).expect("solo").primary);
        assert!(!world.get::<Solo>(outsider).expect("solo").primary);

        // 3. Spawning a fresh child part with `primary: true`.
        world.get_mut::<Solo>(outsider).expect("solo").primary = true;
        let v5: Arc<str> = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (Transform: (), Solo: (primary: false, tag: 3)),\n",
            "  \"0000000000000002\": (\n",
            "    Parent: (\"0000000000000001\"),\n",
            "    Solo: (primary: true, tag: 4),\n",
            "  ),\n",
            "})\n",
        )
        .into();
        let refits = world.refits(prefab, &v5).expect("refits v5");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v5));
        world.refit_prefab(refits);
        let fresh_child = world.children(inst).expect("alive").next().expect("child");
        assert!(world.get::<Solo>(fresh_child).expect("solo").primary);
        assert!(!world.get::<Solo>(outsider).expect("solo").primary);
    }

    /// Holds state reflection doesn't read or make, which a load takes from the type's base.
    #[cfg(feature = "dev")]
    #[derive(Clone, Debug, PartialEq, crate::Reflect)]
    struct Held {
        at: u32,
        state: crate::ecs::ops::tests::Sealed,
    }

    #[cfg(feature = "dev")]
    #[derive(Clone, Debug, PartialEq, crate::Reflect)]
    struct Holder {
        held: Option<Held>,
        tag: u32,
    }

    #[cfg(feature = "dev")]
    impl Component for Holder {
        fn base() -> Option<Self> {
            Some(holder(Some((0, 2)), 0))
        }
    }

    #[cfg(feature = "dev")]
    impl Writable for Holder {}

    /// A holder of `held`, its number and state.
    #[cfg(feature = "dev")]
    fn holder(held: Option<(u32, u32)>, tag: u32) -> Holder {
        let held = held.map(|(at, state)| Held {
            at,
            state: crate::ecs::ops::tests::Sealed(state),
        });
        Holder { held, tag }
    }

    /// Refitting an option to what holds opaque state gives it the state the prefab's load took
    /// from the type's base, because no value makes it. What code gave an instance stays.
    #[cfg(feature = "dev")]
    #[test]
    fn a_refit_gives_opaque_state_as_the_prefab_loaded_it() {
        let mut world = World::seeded(41);
        world.register::<Holder>().expect("registered");
        let text = |given: &str| -> Arc<str> {
            format!("(entities: {{\"0000000000000001\": (Holder: ({given}))}})\n").into()
        };
        let path = || "prefabs/holder.scene".into();
        let without = text("held: None, tag: 1");
        let prefab = (world.assets_mut()).add_prefab(path(), path(), Some(without));
        let [fits, own] = [(); 2].map(|()| {
            let spawned = prefab.spawn(&mut world, Transform::IDENTITY);
            spawned.expect("spawned")
        });
        *world.get_mut::<Holder>(own).expect("given") = holder(Some((7, 9)), 1);
        let with = text("held: Some((at: 4)), tag: 3");
        let refits = world.refits(prefab, &with).expect("loads");
        world.assets_mut().set_prefab_text(prefab, with);
        world.refit_prefab(refits);
        let given = holder(Some((4, 2)), 3);
        assert_eq!(world.get::<Holder>(fits), Some(&given));
        let kept = holder(Some((7, 9)), 3);
        assert_eq!(world.get::<Holder>(own), Some(&kept));
    }

    #[cfg(feature = "dev")]
    #[derive(Clone, Debug, PartialEq, crate::Reflect)]
    struct ExclA {
        primary: bool,
    }

    #[cfg(feature = "dev")]
    impl Component for ExclA {
        fn exclusive() -> Option<&'static str> {
            Some("primary")
        }
    }

    #[cfg(feature = "dev")]
    impl Writable for ExclA {}

    #[cfg(feature = "dev")]
    #[derive(Clone, Debug, PartialEq, crate::Reflect)]
    struct ExclB {
        active: bool,
    }

    #[cfg(feature = "dev")]
    impl Component for ExclB {
        fn exclusive() -> Option<&'static str> {
            Some("active")
        }
    }

    #[cfg(feature = "dev")]
    impl Writable for ExclB {}

    /// Refitting one exclusive component (`ExclB`) to `true` clears `ExclB` on other entities
    /// without clobbering another exclusive component (`ExclA`) held `true` on surviving entities.
    #[cfg(feature = "dev")]
    #[test]
    fn refit_excludes_only_the_exclusive_component_that_changed() {
        let mut world = World::seeded(32);
        world.register::<Transform>().expect("registered");
        world.register::<ExclA>().expect("registered");
        world.register::<ExclB>().expect("registered");

        let outsider_a = world.spawn(ExclA { primary: true });
        let outsider_b = world.spawn(ExclB { active: true });
        let v1 = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (\n",
            "    Transform: (),\n",
            "    ExclA: (primary: true),\n",
            "    ExclB: (active: false),\n",
            "  ),\n",
            "})\n",
        );
        let prefab = world.assets_mut().add_prefab(
            "prefabs/two_excl.scene".into(),
            "prefabs/two_excl.scene".into(),
            Some(v1.into()),
        );
        let inst = prefab.spawn(&mut world, Transform::IDENTITY).expect("inst");
        // Both `outsider_a` and surviving `inst` hold `ExclA = true` before refit.
        world.get_mut::<ExclA>(outsider_a).expect("excl a").primary = true;
        assert!(world.get::<ExclA>(outsider_a).expect("excl a").primary);
        assert!(world.get::<ExclA>(inst).expect("excl a").primary);
        assert!(world.get::<ExclB>(outsider_b).expect("excl b").active);

        // 1. Refit sets `ExclB = true` on `inst` while leaving `ExclA` untouched.
        let v2: Arc<str> = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (\n",
            "    Transform: (),\n",
            "    ExclA: (primary: true),\n",
            "    ExclB: (active: true),\n",
            "  ),\n",
            "})\n",
        )
        .into();
        let refits = world.refits(prefab, &v2).expect("refits v2");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v2));
        world.refit_prefab(refits);

        assert!(
            world.get::<ExclA>(outsider_a).expect("excl a").primary,
            "untouched ExclA on another entity must not be clobbered"
        );
        assert!(world.get::<ExclA>(inst).expect("excl a").primary);
        assert!(world.get::<ExclB>(inst).expect("excl b").active);
        assert!(
            !world.get::<ExclB>(outsider_b).expect("excl b").active,
            "changed ExclB must be cleared on other entities"
        );

        // 2. Spawning a fresh child with `ExclB = true` likewise leaves `outsider_a.ExclA` intact.
        world.get_mut::<ExclB>(outsider_b).expect("excl b").active = true;
        let v3: Arc<str> = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (\n",
            "    Transform: (),\n",
            "    ExclA: (primary: true),\n",
            "    ExclB: (active: false),\n",
            "  ),\n",
            "  \"0000000000000002\": (\n",
            "    Parent: (\"0000000000000001\"),\n",
            "    ExclB: (active: true),\n",
            "  ),\n",
            "})\n",
        )
        .into();
        let refits = world.refits(prefab, &v3).expect("refits v3");
        world.assets_mut().set_prefab_text(prefab, Arc::clone(&v3));
        world.refit_prefab(refits);

        let fresh_child = world.children(inst).expect("alive").next().expect("child");
        assert!(
            world.get::<ExclA>(outsider_a).expect("excl a").primary,
            "fresh child setting ExclB must not clobber ExclA on other entities"
        );
        assert!(world.get::<ExclB>(fresh_child).expect("excl b").active);
        assert!(!world.get::<ExclB>(outsider_b).expect("excl b").active);
    }
}
