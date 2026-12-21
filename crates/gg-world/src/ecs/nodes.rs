//! A model's nodes in a world: the entities spawned under each [`ModelRoot`].
//!
//! Each node's ID is mixed from the root's ID. So the root's ID gives the same node IDs wherever
//! the root is loaded, made or restored.

use std::sync::Arc;

use gg_core::{Error, Result};

use super::id::{self, EntityId};
use super::{Entity, MAX_HIERARCHY_DEPTH, World};
use crate::codes;
use crate::models::Nodes;
use crate::{Light, Model, ModelNode, ModelRoot, Name, Transform};
use gg_renderer::MeshDraw;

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
        self.spawn_nodes(root, id, nodes);
        root
    }

    /// Makes `root`'s nodes those of its [`ModelRoot`]'s model, or takes them away without one.
    ///
    /// Called when a root is loaded or made, gains or loses a `ModelRoot`, or its model's nodes
    /// change from `was`.
    ///
    /// Nodes that keep their places in the model's hierarchy stay, with what code gave them. They
    /// take the model's draw and light and, given `was`, its changed transforms. Other nodes are
    /// spawned again.
    pub(crate) fn fit_nodes(&mut self, root: Entity, was: Option<&Nodes>) {
        let model = self.get::<ModelRoot>(root).map(|&ModelRoot(model)| model);
        let assets = Arc::clone(&self.assets);
        let Some(nodes) = model.and_then(|model| assets.nodes(model)) else {
            self.despawn_nodes(root);
            return;
        };
        let had = self.nodes_of(root);
        let kept = had.len() == nodes.parts.len()
            && had
                .iter()
                .zip(&nodes.parts)
                .enumerate()
                .all(|(i, (&(part, node), wanted))| {
                    let parent = wanted.parent.map_or(root, |parent| had[parent].1);
                    part as usize == i && self.parent(node).ok() == Some(Some(parent))
                });
        if !kept {
            self.despawn_nodes(root);
            let id = self.id(root).expect("alive");
            self.spawn_nodes(root, id, nodes);
            return;
        }
        for (i, (&(_, node), part)) in had.iter().zip(&nodes.parts).enumerate() {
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

    /// Gives each model node without a draw its part's draw.
    ///
    /// A world restored from a run with other assets needs this, because a snapshot leaves out
    /// opaque data, draws included.
    #[doc(hidden)]
    pub fn redraw_nodes(&mut self) {
        let roots = self.query::<(Entity, &ModelRoot)>();
        let roots: Vec<(Entity, Model)> = roots
            .map(|(root, &ModelRoot(model))| (root, model))
            .collect();
        let assets = Arc::clone(&self.assets);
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
                }
            }
        }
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

    /// Despawns `root`'s nodes with what's under them.
    pub(crate) fn despawn_nodes(&mut self, root: Entity) {
        for node in self.model_node_children(root) {
            self.despawn(node).expect("a node is alive");
        }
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
    /// A node whose ID a living entity has is skipped with the nodes under it, warning
    /// `ecs.id_taken`. A scene's entity might have such an ID. This allocates nothing once the
    /// world has spawned as many nodes, because a game spawning a model each tick needs that.
    fn spawn_nodes(&mut self, root: Entity, id: EntityId, nodes: &Nodes) {
        // Each part's node, or `Entity::DEAD` for one that goes without.
        let mut spawned = self.take_list();
        for (i, part) in nodes.parts.iter().enumerate() {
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
