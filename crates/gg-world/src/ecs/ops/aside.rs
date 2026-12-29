//! What stays as an instance is given another prefab or none, or a root another model or none.
//!
//! The change takes the prefab's entities or the model's nodes out. What the scene or code put under
//! them moves aside to the root first, and then under what comes in their place.

use std::collections::{BTreeMap, HashMap, HashSet};

use super::super::diff;
use super::{ComponentId, Entity, EntityId, Expanding, Taken, Undo, World, nodes};
use crate::codes;
use crate::{ModelNode, ModelRoot};

/// What a root is given another of, or none.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Change {
    Prefab,
    Model,
}

/// What goes with a root's prefab or model, and what stays under the root.
#[derive(Default)]
pub(super) struct Leaving {
    /// The root's children among `ids`, except its model's nodes.
    pub(super) tops: Vec<Entity>,
    /// The entities that the prefab gives, and models' nodes.
    pub(super) ids: HashSet<EntityId>,
    /// The topmost entities under those that aren't among them.
    own: Vec<Entity>,
}

/// An entity that stayed as its root's prefab or model changed, and the parent it had.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Stayed {
    pub(super) entity: EntityId,
    pub(super) parent: Option<EntityId>,
}

/// An entity that stays as its root's prefab or model changes.
pub(super) struct Aside {
    stays: Stayed,
    /// It goes under the first of these there is after the change, or else under the root.
    places: Vec<Option<EntityId>>,
}

impl World {
    /// What goes from under `root` with a prefab that gives the entities `given` and the root's
    /// `components`. The root's model's nodes go with its `ModelRoot`.
    ///
    /// - An entity that code moved under one that stays, stays with it.
    /// - One of `given` that links a prefab of its own since takes along what that one gives.
    pub(super) fn leaving(
        &self,
        root: Entity,
        given: &HashSet<EntityId>,
        components: &[ComponentId],
    ) -> Leaving {
        let model = self.component::<ModelRoot>();
        let nodes = model.is_some_and(|model| components.contains(&model));
        let mut leaving = Leaving::default();
        let mut expanding = Expanding::default();
        let mut linked = HashSet::new();
        let mut next = vec![root];
        while let Some(up) = next.pop() {
            for child in self.children(up).expect("alive") {
                let id = self.id(child).expect("alive");
                let is_node = self.get::<ModelNode>(child).is_some();
                if given.contains(&id) || linked.contains(&id) || is_node && (nodes || up != root) {
                    if let Ok(Some(gave)) = self.instance(child, &mut expanding) {
                        linked.extend(gave.ids);
                    }
                    leaving.ids.insert(id);
                    next.push(child);
                    if up == root && !is_node {
                        leaving.tops.push(child);
                    }
                } else if up != root {
                    leaving.own.push(child);
                }
            }
        }
        leaving
    }

    /// The nodes of `root`'s model, which go as its `ModelRoot` changes.
    pub(super) fn leaving_nodes(&self, root: Entity) -> Leaving {
        self.leaving(
            root,
            &HashSet::new(),
            self.component::<ModelRoot>().as_slice(),
        )
    }

    /// The components and entities that go from live `root` as `undo`, an [`Undo::Relink`], is
    /// applied. They're what the change gave, and what its prefab's file gave the instance since.
    ///
    /// - An entity that stayed in the change stays, though the file may have taken it in since.
    /// - A component the change didn't give goes only if it's as the file gives it, or one put back
    ///   needs its place. Else code or another author gave the root its own, or has changed it.
    /// - If the root links another prefab since, what that one gives stays.
    pub(super) fn leaving_link(&self, root: Entity, undo: &Undo) -> (Vec<ComponentId>, Leaving) {
        let Undo::Relink {
            put,
            to,
            given,
            own,
            spawned,
            stayed,
            ..
        } = undo
        else {
            unreachable!("a relink's");
        };
        let mut given = given.clone();
        let mut entities: HashSet<EntityId> = spawned.iter().copied().collect();
        let now =
            (self.prefab_of(root) == *to).then(|| self.instance(root, &mut Expanding::default()));
        if let Some(now) = now.and_then(|now| now.ok().flatten()) {
            entities.extend(&now.ids[1..]);
            let handles = now.handles(self);
            for component in now.components(self, 0) {
                if own.contains(&component) || given.contains(&component) {
                    continue;
                }
                let as_given = || {
                    let has = self.get_field(root, self.components.name(component), "");
                    let gives = now.value_with(&handles, 0, component);
                    (has.ok().zip(gives))
                        .is_some_and(|(has, gives)| diff::same(&has, self, &gives, self))
                };
                if put.row.iter().any(|&(back, _)| back == component) || as_given() {
                    given.push(component);
                }
            }
        }
        for stayed in stayed {
            entities.remove(&stayed.entity);
        }
        let leaving = self.leaving(root, &entities, &given);
        (given, leaving)
    }

    /// Moves what stays under what goes to `root`, for [`place_aside`](Self::place_aside) to place
    /// after the change.
    ///
    /// `stayed` is what did in the change that this one undoes. Each gets back the parent it had.
    pub(super) fn set_aside(
        &mut self,
        root: Entity,
        leaving: &Leaving,
        stayed: &[Stayed],
        change: Change,
    ) -> Vec<Aside> {
        let had: HashMap<EntityId, Option<EntityId>> =
            stayed.iter().map(|had| (had.entity, had.parent)).collect();
        let mut aside = Vec::with_capacity(leaving.own.len());
        for &child in &leaving.own {
            let mut places = Vec::new();
            let mut at = self.parent(child).expect("alive");
            while let Some(up) = at.filter(|&up| up != root) {
                places.push(self.id(up));
                at = match change {
                    Change::Prefab => self.parent(up).expect("alive"),
                    Change::Model => None,
                };
            }
            let entity = self.id(child).expect("alive");
            let parent = places[0];
            if let Some(&had) = had.get(&entity) {
                places.insert(0, had);
            }
            let stays = Stayed { entity, parent };
            aside.push(Aside { stays, places });
        }
        let own: HashSet<EntityId> = aside.iter().map(|aside| aside.stays.entity).collect();
        for had in stayed.iter().filter(|had| !own.contains(&had.entity)) {
            if let Some(parent) = self.parent_id(had.entity).filter(|&up| up != had.parent) {
                let entity = had.entity;
                aside.push(Aside {
                    stays: Stayed { entity, parent },
                    places: vec![had.parent, parent],
                });
            }
        }
        for &child in &leaving.own {
            let up = self.set_parent(child, Some(root));
            up.expect("an ancestor, so no cycle, and nearer the top");
        }
        aside
    }

    /// Gives each of `aside` a parent after `change` of live `root`. Returns the parent each had,
    /// for the change's undo.
    ///
    /// Warns `ecs.prefab_left` or `ecs.node_left` of each that isn't under the first of its places.
    pub(super) fn place_aside(
        &mut self,
        root: Entity,
        aside: Vec<Aside>,
        change: Change,
    ) -> Vec<Stayed> {
        let root = self.id(root).expect("alive");
        let mut stayed = Vec::with_capacity(aside.len());
        let mut left: BTreeMap<_, Vec<EntityId>> = BTreeMap::new();
        for Aside { stays, places } in aside {
            let child = self.entity(stays.entity).expect("it stays");
            let placed = places.iter().find(|&&up| {
                let up = up.map(|up| self.entity(up));
                up != Some(None) && self.set_parent(child, up.flatten()).is_ok()
            });
            if placed != places.first() {
                let to = placed.copied().unwrap_or(Some(root));
                let left = left.entry((places[0], to)).or_default();
                left.push(stays.entity);
            }
            stayed.push(stays);
        }
        let (code, what) = match change {
            Change::Prefab => (
                codes::ECS_PREFAB_LEFT,
                "prefab changed, what it didn't give under entity",
            ),
            Change::Model => (
                codes::ECS_NODE_LEFT,
                "model changed, what code attached to node",
            ),
        };
        for ((from, to), entities) in left {
            let from = from.expect("nothing refuses the top");
            let place = to.map_or_else(
                || "to the top".to_owned(),
                |to| format!("under entity {to}"),
            );
            tracing::warn!(
                code = code.as_str(),
                entity = %root,
                moved = entities.len(),
                "As entity {root}'s {what} {from} moved {place}: {}",
                nodes::listed(&entities)
            );
        }
        stayed
    }

    /// The entities whose parents the undo of a change of a prefab or a model sets.
    ///
    /// `leaving` goes, `back` comes back, and `stayed` is what stayed in the change.
    pub(super) fn moves<'a>(
        &self,
        leaving: &Leaving,
        back: impl Iterator<Item = &'a Taken>,
        stayed: &[Stayed],
    ) -> Vec<EntityId> {
        let moves = stayed.iter().filter(|had| {
            let now = self.parent_id(had.entity);
            now.is_some_and(|now| now != had.parent)
        });
        let mut moves: Vec<EntityId> = moves.map(|had| had.entity).collect();
        // One that came since keeps its parent if one of the same ID comes back.
        let had: HashSet<EntityId> = stayed.iter().map(|had| had.entity).collect();
        let back: HashSet<EntityId> = back.map(|taken| taken.id).collect();
        for entity in leaving.own.iter().filter_map(|&own| self.id(own)) {
            let up = self.parent_id(entity).flatten().expect("under the root");
            if !had.contains(&entity) && !back.contains(&up) {
                moves.push(entity);
            }
        }
        moves
    }

    /// The ID of `entity`'s parent, if it has one. `None` if no living entity has the ID.
    fn parent_id(&self, entity: EntityId) -> Option<Option<EntityId>> {
        let up = self.parent(self.entity(entity)?).expect("alive");
        Some(up.and_then(|up| self.id(up)))
    }
}
