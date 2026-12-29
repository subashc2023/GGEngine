//! A model's nodes in a world: the entities spawned under each [`ModelRoot`].
//!
//! Each node's ID is mixed from the root's ID. So the root's ID gives the same node IDs wherever
//! the root is loaded, made or restored.

use std::collections::BTreeMap;
use std::sync::Arc;

use gg_core::{Error, Result};

use super::id::{self, EntityId};
use super::{Entity, MAX_HIERARCHY_DEPTH, World};
use crate::codes;
use crate::models::Nodes;
use crate::{Light, Model, ModelNode, ModelRoot, Name, Transform};
use gg_renderer::MeshDraw;

/// A model whose nodes an edit took out, and the parts and draws its file held then.
#[cfg(feature = "dev")]
pub(super) type Held = (Model, Arc<Nodes>);

/// `entities` as a warning lists them: the first five, and how many more.
pub(super) fn listed(entities: &[EntityId]) -> String {
    let named: Vec<String> = entities.iter().take(5).map(EntityId::to_string).collect();
    match entities.len() - named.len() {
        0 => named.join(", "),
        more => format!("{} and {more} more", named.join(", ")),
    }
}

impl World {
    /// Like [`Model::spawn`].
    pub(crate) fn spawn_model(&mut self, model: Model, at: Transform) -> Entity {
        let assets = Arc::clone(&self.assets);
        let nodes = assets.nodes(model).expect(
            "a model spawns into a world that shares the assets of the context that added it",
        );
        // The root's ID is drawn until its nodes' IDs are free too, like a prefab copy's IDs.
        let id = loop {
            let id = self.stream.draw();
            let free = |id| !self.reserved(id);
            if free(id) && (0..nodes.parts.len()).all(|part| node_id(id, part).is_some_and(free)) {
                break id;
            }
            tracing::debug!(
                code = codes::ECS_RESEED.as_str(),
                id = %id,
                "Drew an ID that's taken, or that a node of the model would take"
            );
            self.stream.reseed();
        };
        let root = self.spawn_as(Some(id), at);
        self.put(root, ModelRoot(model)).expect("spawned");
        self.spawn_nodes(root, id, nodes, &[]);
        root
    }

    /// Makes `root`'s nodes those of its [`ModelRoot`]'s model, or takes them away without one.
    ///
    /// Called when a root is loaded or made, gains, changes or loses its `ModelRoot`, or its
    /// model's nodes change from `was`.
    ///
    /// Given `was`, each node that keeps its place in the model's hierarchy stays, with what code
    /// gave it. It takes the model's draw and light, and its transform if that changed. The other
    /// nodes go, and those the model has now are spawned.
    ///
    /// What code attached to a node that goes stays: under the node spawned for the same part, or
    /// else under the root, warning `ecs.node_left`.
    pub(crate) fn fit_nodes(&mut self, root: Entity, was: Option<&Nodes>) {
        let assets = Arc::clone(&self.assets);
        let nodes = self.model_of(root).and_then(|model| assets.nodes(model));
        let id = self.id(root).expect("alive");
        let had = self.nodes_of(root);
        if had.is_empty() {
            if let Some(nodes) = nodes {
                self.spawn_nodes(root, id, nodes, &[]);
            }
            return;
        }
        let parts = nodes.map_or(&[][..], |nodes| &nodes.parts);
        // Each part's node that stays, or `Entity::DEAD`. A part comes after its parent.
        let mut kept = vec![Entity::DEAD; parts.len()];
        if was.is_some() {
            for &(part, node) in &had {
                let Some(wanted) = parts.get(part as usize) else {
                    continue;
                };
                let parent = wanted.parent.map_or(root, |parent| kept[parent]);
                if self.parent(node).ok() == Some(Some(parent)) {
                    kept[part as usize] = node;
                }
            }
        }
        let goes = |&(part, node): &(u32, Entity)| kept.get(part as usize) != Some(&node);
        let gone: Vec<(u32, Entity)> = had.into_iter().filter(goes).collect();
        let attached = self.detach(root, &gone);
        for (_, node) in gone {
            if self.contains(node) {
                self.despawn(node).expect("alive");
            }
        }
        let Some(nodes) = nodes else {
            self.attach(root, attached);
            return;
        };
        if kept.contains(&Entity::DEAD) {
            self.spawn_nodes(root, id, nodes, &kept);
        }
        self.attach(root, attached);
        for (i, (&node, part)) in kept.iter().zip(parts).enumerate() {
            if node == Entity::DEAD {
                continue;
            }
            let moved = was.is_some_and(|was| {
                was.parts.get(i).map(|was| was.transform) != Some(part.transform)
            });
            if moved {
                self.put(node, part.transform).expect("a node is alive");
            }
            let draw = part.primitive.map(|primitive| nodes.draws[primitive]);
            if self.get::<MeshDraw>(node).copied() != draw {
                let changed = match draw {
                    Some(draw) => self.put(node, draw),
                    None => self.take::<MeshDraw>(node).map(drop),
                };
                changed.expect("a node is alive");
            }
            if self.get::<Light>(node).copied() != part.light {
                let changed = match part.light {
                    Some(light) => self.put(node, light),
                    None => self.take::<Light>(node).map(drop),
                };
                changed.expect("a node is alive");
            }
        }
    }

    /// Moves what isn't a node out from under `gone`, nodes of `root` with their parts, to `root`.
    /// Returns each with the part and the ID of the node it was under.
    fn detach(&mut self, root: Entity, gone: &[(u32, Entity)]) -> Vec<(u32, EntityId, Entity)> {
        let mut attached = Vec::new();
        for &(part, node) in gone {
            let id = self.id(node).expect("alive");
            let children = self.children(node).expect("alive");
            let children = children.filter(|&child| self.get::<ModelNode>(child).is_none());
            attached.extend(children.map(|child| (part, id, child)));
        }
        for &(.., child) in &attached {
            let up = self.set_parent(child, Some(root));
            up.expect("an ancestor, so no cycle, and nearer the top");
        }
        attached
    }

    /// Puts `attached`, from [`detach`](Self::detach), under the nodes `root` has now for the parts
    /// they were under. The rest stay under `root`, warning `ecs.node_left`.
    fn attach(&mut self, root: Entity, attached: Vec<(u32, EntityId, Entity)>) {
        if attached.is_empty() {
            return;
        }
        let nodes = self.nodes_of(root);
        let mut left: BTreeMap<(u32, EntityId), Vec<EntityId>> = BTreeMap::new();
        for (part, from, child) in attached {
            let node = nodes.binary_search_by_key(&part, |&(part, _)| part);
            let node = node.ok().map(|at| nodes[at].1);
            if !node.is_some_and(|node| self.set_parent(child, Some(node)).is_ok()) {
                let id = self.id(child).expect("alive");
                left.entry((part, from)).or_default().push(id);
            }
        }
        let root = self.id(root).expect("alive");
        for ((part, from), entities) in left {
            tracing::warn!(
                code = codes::ECS_NODE_LEFT.as_str(),
                entity = %root,
                moved = entities.len(),
                "Entity {root}'s model no longer has part {part}, so what code attached to its \
                 node, entity {from}, moved under entity {root}: {}",
                listed(&entities)
            );
        }
    }

    /// The model that live `entity` is the root of, if it's one.
    pub(super) fn model_of(&self, entity: Entity) -> Option<Model> {
        self.get::<ModelRoot>(entity).map(|&ModelRoot(model)| model)
    }

    /// `model` and what its file holds, for the undo of an edit that takes out its nodes.
    #[cfg(feature = "dev")]
    pub(super) fn held(&self, model: Option<Model>) -> Option<Held> {
        let nodes = self.assets.kept_nodes(model?)?;
        Some((model?, Arc::clone(nodes)))
    }

    /// Whether what a model's file gives nodes has changed since it was `held`.
    #[cfg(feature = "dev")]
    pub(super) fn has_changed(&self, (model, was): &Held) -> bool {
        self.assets.kept_nodes(*model).is_some_and(|now| {
            !Arc::ptr_eq(was, now) && (was.parts != now.parts || was.draws != now.draws)
        })
    }

    /// Fits the nodes of each root that an undo put back to its model's file as it is now. Each
    /// comes with its model as its nodes were taken out.
    #[cfg(feature = "dev")]
    pub(super) fn refit_models(&mut self, roots: Vec<(Entity, Held)>) {
        for (root, held) in roots {
            if self.model_of(root) == Some(held.0) && self.has_changed(&held) {
                self.fit_nodes(root, Some(&held.1));
            }
        }
    }

    /// Runs `fit_nodes` on each root of `model`. `was` is the model's nodes before its file was
    /// reread.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn fit_model(&mut self, model: Model, was: &Nodes) {
        let roots = self.query::<(Entity, &ModelRoot)>();
        let roots = roots.filter(|&(_, &ModelRoot(of))| of == model);
        let roots: Vec<Entity> = roots.map(|(root, _)| root).collect();
        if !roots.is_empty() {
            // A reread may rename a node in the model's file without moving any row; bump
            // `version` so entity-list caches see it.
            self.version += 1;
        }
        for root in roots {
            self.fit_nodes(root, Some(was));
        }
    }

    /// Gives each model node without a draw its part's draw, and returns how many it gave one.
    ///
    /// A world restored from a run with other assets needs this, because a snapshot leaves out
    /// opaque data, draws included.
    #[doc(hidden)]
    pub fn redraw_nodes(&mut self) -> u64 {
        let roots = self.query::<(Entity, &ModelRoot)>();
        let roots: Vec<(Entity, Model)> = roots
            .map(|(root, &ModelRoot(model))| (root, model))
            .collect();
        let assets = Arc::clone(&self.assets);
        let mut redrawn = 0;
        for (root, model) in roots {
            let Some(nodes) = assets.nodes(model) else {
                continue;
            };
            for (part, node) in self.nodes_of(root) {
                let part = nodes.parts.get(part as usize);
                let draw = part
                    .and_then(|part| part.primitive)
                    .map(|at| nodes.draws[at]);
                if let Some(draw) = draw
                    && self.get::<MeshDraw>(node).is_none()
                {
                    self.put(node, draw).expect("a node is alive");
                    redrawn += 1;
                }
            }
        }
        redrawn
    }

    /// Direct children of `root` that are model nodes, in [`children`](Self::children) order.
    pub(super) fn model_node_children(&self, root: Entity) -> Vec<Entity> {
        let Ok(children) = self.children(root) else {
            return Vec::new();
        };
        children
            .filter(|&child| self.get::<ModelNode>(child).is_some())
            .collect()
    }

    /// Fails with `ecs.model_node` if `entity` is a model's node, because tools can't change a node
    /// or give it a child.
    pub(crate) fn not_a_node(&self, entity: Entity) -> Result<()> {
        let Some(&ModelNode(part)) = self.get::<ModelNode>(entity) else {
            return Ok(());
        };
        let root = self.node_root(entity);
        let name = |entity| self.name_of(entity);
        let model = self.get::<ModelRoot>(root).map(|&ModelRoot(model)| model);
        let path = model.map_or("", |model| self.assets.model_path(model));
        let error = Error::new(
            codes::ECS_MODEL_NODE,
            format!(
                "entity {} is part {part} of model `{path}`, which the world spawns under its root, \
                 entity {}: change the model's file, or the root",
                name(entity),
                name(root)
            ),
        );
        let about = name(entity).about();
        Err(error.with_about(if path.is_empty() {
            about
        } else {
            about.path(path)
        }))
    }

    /// What the Entities panel and tool API call `entity`.
    ///
    /// That is its [`Name`], or for a model node without one, its name in the model's file. The
    /// name in the file follows rereads. `None` if unnamed or dead.
    pub fn name(&self, entity: Entity) -> Option<&str> {
        if let Some(Name(name)) = self.get::<Name>(entity) {
            return Some(name);
        }
        let &ModelNode(part) = self.get::<ModelNode>(entity)?;
        let &ModelRoot(model) = self.get::<ModelRoot>(self.node_root(entity))?;
        let nodes = self.assets.nodes(model)?;
        nodes.parts.get(part as usize)?.name.as_deref()
    }

    /// The root of `entity`'s model, or `entity` if it's no node. Tools change the root in place
    /// of a node.
    #[doc(hidden)]
    pub fn node_root(&self, entity: Entity) -> Entity {
        let mut at = entity;
        while self.get::<ModelNode>(at).is_some() {
            match self.parent(at) {
                Ok(Some(parent)) => at = parent,
                _ => break,
            }
        }
        at
    }

    /// Spawns `nodes` under `root` (ID `id`), each with an ID mixed from the root's and its place.
    ///
    /// `kept` holds the nodes that are there already by part, and `Entity::DEAD` for the rest. It's
    /// empty if none are.
    ///
    /// A node whose ID a living entity has is skipped with the nodes under it, warning
    /// `ecs.id_taken`. A scene's entity might have such an ID. This allocates nothing once the
    /// world has spawned as many nodes, because a game spawning a model each tick needs that.
    fn spawn_nodes(&mut self, root: Entity, id: EntityId, nodes: &Nodes, kept: &[Entity]) {
        // Each part's node, or `Entity::DEAD` for one that goes without.
        let mut spawned = self.take_list();
        for (i, part) in nodes.parts.iter().enumerate() {
            if let Some(&node) = kept.get(i).filter(|&&node| node != Entity::DEAD) {
                spawned.push(node);
                continue;
            }
            let parent = part.parent.map_or(root, |parent| spawned[parent]);
            if parent == Entity::DEAD {
                spawned.push(Entity::DEAD);
                continue;
            }
            if self.ancestor_depth(parent.index) >= MAX_HIERARCHY_DEPTH {
                tracing::warn!(
                    code = codes::ECS_PARENT_TOO_DEEP.as_str(),
                    root = %id,
                    part = i,
                    max_depth = MAX_HIERARCHY_DEPTH,
                    "Part {i} of the model that entity {id} is the root of isn't spawned, nor \
                     what's under it: the hierarchy would be deeper than {MAX_HIERARCHY_DEPTH} \
                     levels"
                );
                spawned.push(Entity::DEAD);
                continue;
            }
            let Some(node_id) = node_id(id, i).filter(|node| !self.by_id.contains_key(node)) else {
                tracing::warn!(
                    code = codes::ECS_ID_TAKEN.as_str(),
                    root = %id,
                    part = i,
                    "Part {i} of the model that entity {id} is the root of isn't spawned, nor \
                     what's under it: another entity has its ID"
                );
                spawned.push(Entity::DEAD);
                continue;
            };
            let node = match part.primitive {
                Some(primitive) => {
                    self.spawn_as(Some(node_id), (part.transform, nodes.draws[primitive]))
                }
                None => self.spawn_as(Some(node_id), part.transform),
            };
            let part_at = u32::try_from(i).expect("fewer than 2^32 parts");
            self.put(node, ModelNode(part_at)).expect("spawned");
            if let Some(light) = part.light {
                self.put(node, light).expect("spawned");
            }
            let set = self.set_parent(node, Some(parent));
            set.expect("a new entity takes an earlier one as its parent");
            spawned.push(node);
        }
        self.keep_list(spawned);
    }

    /// `root`'s nodes with their parts, in part order.
    #[doc(hidden)]
    pub fn nodes_of(&self, root: Entity) -> Vec<(u32, Entity)> {
        let mut found = Vec::new();
        let mut next = vec![root];
        while let Some(entity) = next.pop() {
            for child in self.children(entity).expect("alive") {
                if let Some(&ModelNode(part)) = self.get::<ModelNode>(child) {
                    found.push((part, child));
                    next.push(child);
                }
            }
        }
        found.sort_unstable_by_key(|&(part, _)| part);
        found
    }
}

/// The ID of node `part` under `root`, mixed from `root` like a prefab copy's ID. `None` for the
/// one part that mixes to zero.
#[doc(hidden)]
pub fn node_id(root: EntityId, part: usize) -> Option<EntityId> {
    id::placed(root, EntityId::new(part as u64 + 1)?)
}
