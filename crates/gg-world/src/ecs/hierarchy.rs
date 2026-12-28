//! The hierarchy: entities with parents, which carry their children along.
//!
//! A child has its parent as a [`Parent`] component. The world links each entity to its children,
//! so despawning an entity takes its descendants. Both change only through:
//!
//! - [`World::set_parent`] and [`World::despawn`];
//! - [`World::load_scene`] and [`World::place_prefab`];
//! - operations: a create spawns an entity with its parent, a delete takes a subtree out, and
//!   their undos reverse them.
//!
//! An entity's global transform is where its ancestors carry it.

use std::iter;

use gg_core::math::{DAffine3, Quat};
use gg_core::{Error, Result};

use super::{Component, Entity, EntityId, Operation, World, hash};
use crate::Transform;
use crate::codes;
use crate::reflect::Reflect;

/// The entity this one is a child of; its [`Transform`] is relative to its parent's.
///
/// The world keeps the hierarchy whole: only scenes and [`World::set_parent`] change it. Code reads
/// it but can't change it, and tools can't change it by name.
///
/// ```
/// # extern crate gg_world as gg_engine;
/// use gg_engine::{Parent, Transform, World};
///
/// let mut world = World::default();
/// let parent = world.spawn(Transform::IDENTITY);
/// let child = world.spawn(Transform::IDENTITY);
/// world.set_parent(child, Some(parent))?;
/// assert_eq!(world.get::<Parent>(child), Some(&Parent(parent)));
/// # Ok::<(), gg_core::Error>(())
/// ```
///
/// It isn't [`Writable`](crate::ecs::Writable), so code that would change it doesn't compile:
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # let mut world = gg_engine::World::default();
/// # let entity = world.spawn(());
/// world.get_mut::<gg_engine::Parent>(entity);
/// ```
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # let mut world = gg_engine::World::default();
/// # let entity = world.spawn(());
/// world.insert(entity, gg_engine::Parent(entity));
/// ```
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # let mut world = gg_engine::World::default();
/// # let entity = world.spawn(());
/// world.remove::<gg_engine::Parent>(entity);
/// ```
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # let mut world = gg_engine::World::default();
/// world.query_mut::<&mut gg_engine::Parent>();
/// ```
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # let mut world = gg_engine::World::default();
/// world.query_mut::<(gg_engine::Entity, &mut gg_engine::Parent)>();
/// ```
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # use gg_engine::{Parent, Transform, World};
/// # let mut world = World::default();
/// # let entity = world.spawn(());
/// world.spawn((Transform::IDENTITY, Parent(entity)));
/// ```
///
/// ```compile_fail,E0277
/// # extern crate gg_world as gg_engine;
/// # let mut world = gg_engine::World::default();
/// # let entity = world.spawn(());
/// world.spawn(gg_engine::Parent(entity));
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, Reflect)]
pub struct Parent(pub Entity);

// Not `Writable`, so that only the world changes it.
impl Component for Parent {}

/// Where an entity is in the world, as [`World::global_transform`] gives it.
///
/// It is where the latest tick left the entity. Frames draw it there once they've drawn up to that
/// tick.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GlobalTransform {
    /// The `f64` matrix from the entity's space to the world's.
    ///
    /// It is its root's [`Transform`] times each descendant's down to its own, bit for bit as
    /// drawing places it. A missing transform is the identity: at the parent's origin, unturned and
    /// unscaled. The last column is the origin.
    pub matrix: DAffine3,
    /// Which way the entity faces: its rotation turned by each ancestor's, scales aside.
    ///
    /// Facing is found this way for the world's camera too, so a mirrored ancestor mirrors
    /// position but not facing. It is multiplied from the root down. A child's is normalized, because products of
    /// unit quaternions drift.
    pub rotation: Quat,
}

impl GlobalTransform {
    /// The world's origin, unturned, at its own size. A root's parent would be there.
    pub const IDENTITY: Self = Self {
        matrix: DAffine3::IDENTITY,
        rotation: Quat::IDENTITY,
    };
}

/// Maximum parent edges from a root entity (`0`) down to any descendant (`256`).
pub const MAX_HIERARCHY_DEPTH: u32 = 256;

/// No slot.
const NONE: u32 = u32::MAX;

/// A slot's place in the hierarchy, by slots, not handles.
///
/// A linked slot's entity is alive. The links are:
///
/// - its parent, as [`Parent`] has it, so walks up read only slots;
/// - its first child;
/// - its siblings before and after, who ring round: the first's `prev` is the last.
///
/// Each is [`NONE`] where there's none.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Links {
    parent: u32,
    first: u32,
    prev: u32,
    next: u32,
}

impl Links {
    /// The links of a root without children.
    pub(super) const NONE: Self = Self {
        parent: NONE,
        first: NONE,
        prev: NONE,
        next: NONE,
    };
}

/// `slot`, unless it's [`NONE`].
fn some(slot: u32) -> Option<u32> {
    (slot != NONE).then_some(slot)
}

impl World {
    /// Makes `child` the last child of `parent`, or a root if `None`, and returns its old parent.
    ///
    /// - Setting the old parent back makes `child` that parent's last child.
    /// - `child` keeps its [`Transform`], so it moves in the world with its new parent.
    /// - Setting its current parent changes nothing, not even its sibling order.
    /// - Spawning a child from code is spawning, then setting its parent. Setting the parent moves
    ///   the child to another table.
    ///
    /// Fails, changing nothing, with:
    ///
    /// - `ecs.no_entity` if `child` or `parent` isn't alive;
    /// - `ecs.parent_cycle` if `parent` is `child` or a descendant;
    /// - `ecs.parent_too_deep` if the resulting hierarchy would exceed [`MAX_HIERARCHY_DEPTH`].
    pub fn set_parent(&mut self, child: Entity, parent: Option<Entity>) -> Result<Option<Entity>> {
        let name = self.name_of(child);
        let refused = |error: Error| {
            let message = format!("can't set entity {name}'s parent: {error}");
            crate::about_too(error.with_message(message), name.about())
        };
        self.locate(child).map_err(refused)?;
        if let Some(parent) = parent {
            self.locate(parent).map_err(refused)?;
        }
        let old = self.parent_of(child.index);
        if old == parent {
            return Ok(old);
        }
        if let Some(parent) = parent {
            let mut at = parent.index;
            let mut parent_depth = 0u32;
            while let Some(up) = some(at) {
                if up == child.index {
                    let what = if parent == child {
                        "itself"
                    } else {
                        "one of its descendants"
                    };
                    let parent = self.name_of(parent);
                    let error = Error::new(
                        codes::ECS_PARENT_CYCLE,
                        format!(
                            "can't make entity {name} a child of {parent}, which is {what}: \
                             an entity is never its own ancestor"
                        ),
                    );
                    return Err(error.with_about(name.about()));
                }
                at = self.meta[up as usize].links.parent;
                if some(at).is_some() {
                    parent_depth = parent_depth.saturating_add(1);
                }
            }
            let limit = MAX_HIERARCHY_DEPTH.checked_sub(parent_depth.saturating_add(1));
            if limit.is_none_or(|limit| self.subtree_height_within(child.index, limit).is_none()) {
                let parent = self.name_of(parent);
                let error = Error::new(
                    codes::ECS_PARENT_TOO_DEEP,
                    format!(
                        "can't make entity {name} a child of {parent}: the hierarchy would be \
                         deeper than {MAX_HIERARCHY_DEPTH} levels"
                    ),
                );
                return Err(error.with_about(name.about()));
            }
        }
        // Changing parents in place changes links without moving a row.
        self.meta_tick = self.change_tick.now();
        self.unlink(child.index);
        match parent {
            Some(parent) => {
                // In place if the child had a parent, or onto another table if it was a root.
                self.put(child, Parent(parent)).expect("the child is alive");
                self.append(parent.index, child.index);
            }
            None => {
                self.take::<Parent>(child).expect("the child is alive");
            }
        }
        Ok(old)
    }

    /// `entity`'s children, in the order they became its children. Like query order, this order
    /// follows from changes made, so games shouldn't depend on it.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive.
    pub fn children(&self, entity: Entity) -> Result<impl Iterator<Item = Entity> + '_> {
        self.locate(entity)?;
        let first = some(self.meta[entity.index as usize].links.first);
        let next = move |&at: &u32| {
            some(self.meta[at as usize].links.next).filter(|&next| Some(next) != first)
        };
        Ok(iter::successors(first, next).map(|slot| self.entity_at(slot)))
    }

    /// Replaces `ids` with the sorted, unique IDs of the entities `roots` name and everything
    /// under them.
    ///
    /// An ID no entity has gives none. `pending` is the walk's scratch, left empty. Neither `ids`
    /// nor `pending` allocates once it has held as many entities.
    #[doc(hidden)]
    pub fn fill_subtree_ids(
        &self,
        roots: &[EntityId],
        pending: &mut Vec<Entity>,
        ids: &mut Vec<u64>,
    ) {
        ids.clear();
        pending.clear();
        pending.extend(roots.iter().filter_map(|&root| self.entity(root)));
        while let Some(entity) = pending.pop() {
            ids.push(self.id(entity).expect("alive").get());
            pending.extend(self.children(entity).expect("alive"));
        }
        // A root under another is walked twice.
        ids.sort_unstable();
        ids.dedup();
    }

    /// `entity`'s parent; `None` for a root.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive.
    pub fn parent(&self, entity: Entity) -> Result<Option<Entity>> {
        self.locate(entity)?;
        Ok(self.parent_of(entity.index))
    }

    /// Where `entity` is in the world, as [`GlobalTransform`] says. It serves a tool's handles, for
    /// example.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive.
    pub fn global_transform(&self, entity: Entity) -> Result<GlobalTransform> {
        self.locate(entity)?;
        let own = self.get::<Transform>(entity).copied();
        let own = own.unwrap_or(Transform::IDENTITY);
        let own = (own.matrix(), own.rotation);
        let Some(parent) = self.parent_of(entity.index) else {
            return Ok(GlobalTransform {
                matrix: own.0,
                rotation: own.1,
            });
        };
        let (matrix, rotation) = match self.placed(parent) {
            Some((matrix, rotation)) => (matrix * own.0, rotation * own.1),
            None => own,
        };
        Ok(GlobalTransform {
            matrix,
            rotation: rotation.normalize(),
        })
    }

    /// The operations that make `entity` the last child of `parent` (a root for `None`), keeping
    /// its place in the world.
    ///
    /// An editor's reparent works like this. The operations are:
    ///
    /// - the reparent, which keeps its [`Transform`], so it moves with its new parent;
    /// - a set of its transform to its place in the new parent's space, decomposed from the two
    ///   world matrices. The decomposition loses any shear and rounds a little.
    ///
    /// Applied as one edit, they undo as one. The operations are only the reparent where there's
    /// nothing to keep, or nothing can be kept:
    ///
    /// - no transform: the entity goes to the new parent's origin;
    /// - the parent stays, or is flattened to no size;
    /// - the entity or parent isn't alive, or the parent is the entity or a descendant. The
    ///   reparent refuses these when applied.
    pub fn reparent_in_place(&self, entity: EntityId, parent: Option<EntityId>) -> Vec<Operation> {
        let reparent = Operation::Reparent { entity, parent };
        let Some(child) = self.entity(entity) else {
            return vec![reparent];
        };
        let to = match parent.map(|parent| self.entity(parent)) {
            Some(None) => return vec![reparent],
            Some(Some(to)) => Some(to),
            None => None,
        };
        let stays = self.parent(child).ok() == Some(to);
        let (Some(_), false, Ok(placed)) = (
            self.get::<Transform>(child),
            stays,
            self.global_transform(child),
        ) else {
            return vec![reparent];
        };
        let space = match to.map(|to| self.global_transform(to)) {
            Some(Ok(global)) => global.matrix,
            Some(Err(_)) => return vec![reparent],
            None => DAffine3::IDENTITY,
        };
        let (scale, rotation, translation) =
            (space.inverse() * placed.matrix).to_scale_rotation_translation();
        let finite = scale.is_finite() && rotation.is_finite() && translation.is_finite();
        if space.matrix3.determinant() == 0.0 || !finite {
            return vec![reparent];
        }
        let local = Transform {
            translation,
            rotation: rotation.as_quat().normalize(),
            scale: scale.as_vec3(),
        };
        let set = Operation::Set {
            entity,
            component: "Transform".into(),
            path: String::new(),
            value: local.to_value(),
        };
        vec![reparent, set]
    }

    /// Where live `entity` is, as drawing places it.
    ///
    /// It is its parent's matrix and rotation times its transform's, from the root down. `None` is
    /// the identity. The lineage is walked, not recursed, because a chain some thousands deep
    /// would overflow the stack. Up to the depth games nest to, the walk stays on the stack and
    /// allocates nothing, because a sound following an entity reads it each frame. Deeper slots go
    /// in a list.
    pub(super) fn placed(&self, entity: Entity) -> Option<(DAffine3, Quat)> {
        const NEAR: usize = 32;
        let (mut near, mut far) = ([NONE; NEAR], Vec::new());
        let lineage = iter::successors(Some(entity.index), |&at| {
            some(self.meta[at as usize].links.parent)
        });
        let mut depth = 0;
        for slot in lineage {
            match near.get_mut(depth) {
                Some(kept) => *kept = slot,
                None => far.push(slot),
            }
            depth += 1;
        }
        let down = far.iter().rev().chain(near[..depth.min(NEAR)].iter().rev());
        down.fold(None, |parent, &slot| {
            let own = self.get::<Transform>(self.entity_at(slot));
            let own = own.map(|own| (own.matrix(), own.rotation));
            match (parent, own) {
                (Some(parent), Some(own)) => Some((parent.0 * own.0, parent.1 * own.1)),
                (parent, own) => own.or(parent),
            }
        })
    }

    /// Removes `entity`, its components and its descendants, children before their parents.
    ///
    /// Fails with `ecs.no_entity` if it isn't alive, removing nothing.
    pub fn despawn(&mut self, entity: Entity) -> Result<()> {
        self.locate(entity)?;
        self.take_apart(entity, |world, taken, parent| {
            world.going(taken, None, parent);
            world.remove_slot(taken.index);
        });
        Ok(())
    }

    /// Unlinks live `entity` and its descendants, children before parents, each parent's first to
    /// last.
    ///
    /// Each entity, now a root without children, goes to `out` with its old parent, if any. `out`
    /// takes it out of the world.
    pub(super) fn take_apart(
        &mut self,
        entity: Entity,
        mut out: impl FnMut(&mut Self, Entity, Option<Entity>),
    ) {
        // Leaves first, with no stack: go down first children to one without any, remove it, then
        // go again from its parent. A removal moves a table's last row, and that row may be the
        // subtree's. So each entity is found where it is as it's removed.
        let mut at = entity.index;
        loop {
            while let Some(first) = some(self.meta[at as usize].links.first) {
                at = first;
            }
            let up = self.meta[at as usize].links.parent;
            let (taken, parent) = (self.entity_at(at), self.parent_of(at));
            self.unlink(at);
            out(self, taken, parent);
            if at == entity.index {
                return;
            }
            at = up;
        }
    }

    /// Live `root` and its descendants, breadth first, each with its parent's index in this list.
    ///
    /// A [`Duplicate`](super::Operation::Duplicate)'s copies take their IDs in this order. Logs
    /// keep this order.
    pub(super) fn subtree(&self, root: Entity) -> Vec<(Entity, Option<usize>)> {
        let mut subtree = vec![(root, None)];
        let mut at = 0;
        while let Some(&(parent, _)) = subtree.get(at) {
            let children = self.children(parent).expect("alive");
            subtree.extend(children.map(|child| (child, Some(at))));
            at += 1;
        }
        subtree
    }

    /// Puts the children under `root`, at any depth, in `other`'s order, by ID. Those `other` lacks
    /// there go first.
    ///
    /// Then a [`Duplicate`](super::Operation::Duplicate) with IDs gives both worlds the same
    /// copies. A world made of a scene's text has its children by ID, not as they were added.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn order_children_like(&mut self, other: &World, root: EntityId) {
        let Some(root) = other.entity(root) else {
            return;
        };
        let id = |entity| other.id(entity).expect("alive");
        for (parent, _) in other.subtree(root) {
            let Some(own) = self.entity(id(parent)) else {
                continue;
            };
            let theirs = other.children(parent).expect("alive");
            let theirs = theirs.filter_map(|child| self.entity(id(child)));
            let theirs: Vec<Entity> = theirs
                .filter(|child| self.parent_of(child.index) == Some(own))
                .collect();
            if self
                .children(own)
                .expect("alive")
                .eq(theirs.iter().copied())
            {
                continue;
            }
            self.meta_tick = self.change_tick.now();
            for child in theirs {
                self.unlink(child.index);
                self.append(own.index, child.index);
            }
        }
    }

    /// The hash's term of the entity in slot `slot` as a parent ([`hash::parent_term`]). 0 for a
    /// slot with no living entity, or one without children.
    pub(super) fn parent_term(&self, slot: u32) -> u64 {
        let meta = &self.meta[slot as usize];
        if meta.location.is_none() || some(meta.links.first).is_none() {
            return 0;
        }
        let parent = self.entity_at(slot);
        let id = |entity| self.id(entity).expect("a parent's children are alive");
        let children = self.children(parent).expect("alive");
        hash::parent_term(id(parent), children.map(id))
    }

    /// The live entity in slot `index`.
    fn entity_at(&self, index: u32) -> Entity {
        Entity {
            index,
            generation: self.meta[index as usize].generation,
        }
    }

    pub(super) fn parent_of(&self, index: u32) -> Option<Entity> {
        some(self.meta[index as usize].links.parent).map(|parent| self.entity_at(parent))
    }

    /// Makes slot `index` a root without siblings; its children stay.
    fn unlink(&mut self, index: u32) {
        let Links {
            parent, prev, next, ..
        } = self.meta[index as usize].links;
        let Some(parent) = some(parent) else {
            return;
        };
        self.reparented(parent);
        if next == index {
            self.meta[parent as usize].links.first = NONE;
        } else {
            self.meta[prev as usize].links.next = next;
            self.meta[next as usize].links.prev = prev;
            let up = &mut self.meta[parent as usize].links;
            if up.first == index {
                up.first = next;
            }
        }
        let links = &mut self.meta[index as usize].links;
        links.parent = NONE;
        links.prev = NONE;
        links.next = NONE;
    }

    /// Number of parent edges from slot `slot` up to its root (`0` for a root).
    pub(super) fn ancestor_depth(&self, mut slot: u32) -> u32 {
        let mut depth = 0u32;
        while let Some(up) = some(self.meta[slot as usize].links.parent) {
            depth = depth.saturating_add(1);
            slot = up;
        }
        depth
    }

    /// Maximum edge height of slot `root`'s subtree if it does not exceed `limit`, or `None` if a
    /// descendant lies deeper than `limit`. Walks intrusive links iteratively without allocating.
    pub(super) fn subtree_height_within(&self, root: u32, limit: u32) -> Option<u32> {
        let mut cur = root;
        let mut depth = 0u32;
        let mut max_depth = 0u32;
        loop {
            if let Some(first) = some(self.meta[cur as usize].links.first) {
                depth += 1;
                if depth > limit {
                    return None;
                }
                max_depth = max_depth.max(depth);
                cur = first;
                continue;
            }
            loop {
                if cur == root {
                    return Some(max_depth);
                }
                let links = self.meta[cur as usize].links;
                let parent = links.parent;
                let first = self.meta[parent as usize].links.first;
                if links.next != first {
                    cur = links.next;
                    break;
                }
                cur = parent;
                depth -= 1;
            }
        }
    }

    /// Makes slot `child`, a root, the last of slot `parent`'s children.
    pub(super) fn append(&mut self, parent: u32, child: u32) {
        self.reparented(parent);
        let first = self.meta[parent as usize].links.first;
        let (prev, next) = match some(first) {
            None => {
                self.meta[parent as usize].links.first = child;
                (child, child)
            }
            Some(first) => {
                let last = self.meta[first as usize].links.prev;
                self.meta[last as usize].links.next = child;
                self.meta[first as usize].links.prev = child;
                (last, first)
            }
        };
        let links = &mut self.meta[child as usize].links;
        links.parent = parent;
        links.prev = prev;
        links.next = next;
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::num::NonZeroU32;

    use gg_core::math::DVec3;

    use super::*;
    use crate::reflect::Value;
    use crate::reflect::fixtures::{same_snapshots, snapshot};
    use crate::{EntityId, Transform};

    #[derive(Clone, Copy, Debug, PartialEq, crate::Component)]
    struct Mark(u32);

    /// Panics unless links match `Parent`s:
    ///
    /// - a living entity's parent is the one its `Parent` names. That parent is alive, and lists
    ///   the entity once among its children, between siblings who list it as theirs;
    /// - a root has no siblings;
    /// - no entity is its own ancestor;
    /// - a free, vacant or retired slot has no links.
    pub(in super::super) fn check_links(world: &World) {
        let slots = world.meta.len();
        for (index, meta) in world.meta.iter().enumerate() {
            let index = index as u32;
            let links = meta.links;
            if meta.location.is_none() {
                assert_eq!(links, Links::NONE, "free slot {index}");
                continue;
            }
            let entity = world.entity_at(index);
            let parent = world.get::<Parent>(entity).map(|parent| parent.0);
            assert_eq!(world.parent_of(index), parent, "{entity}'s parent");
            match parent {
                Some(parent) => {
                    assert!(world.contains(parent), "{entity}'s parent {parent}");
                    let siblings = world.children(parent).expect("alive").take(slots + 1);
                    let listed = siblings.filter(|&sibling| sibling == entity).count();
                    assert_eq!(listed, 1, "{entity} among {parent}'s children");
                    let prev = world.meta[links.prev as usize].links;
                    let next = world.meta[links.next as usize].links;
                    assert_eq!(
                        (prev.next, next.prev),
                        (index, index),
                        "{entity}'s siblings"
                    );
                    let parents = (prev.parent, next.parent);
                    assert_eq!(parents, (links.parent, links.parent), "{entity}'s siblings");
                }
                None => assert_eq!((links.prev, links.next), (NONE, NONE), "root {entity}"),
            }
            for child in world.children(entity).expect("alive").take(slots + 1) {
                let parent = world.get::<Parent>(child);
                assert_eq!(parent, Some(&Parent(entity)), "{entity}'s child {child}");
            }
            let up = iter::successors(Some(index), |&at| {
                some(world.meta[at as usize].links.parent)
            });
            assert!(
                up.take(slots + 1).count() <= slots,
                "{entity} is its own ancestor"
            );
        }
    }

    fn kids(world: &World, entity: Entity) -> Vec<Entity> {
        world.children(entity).expect("alive").collect()
    }

    /// Every component of every entity, across tables.
    fn state(world: &World) -> Vec<(Entity, EntityId, String, Value)> {
        let mut state = snapshot(world);
        state.sort_by(|a, b| (a.0, &a.2).cmp(&(b.0, &b.2)));
        state
    }

    #[test]
    fn a_parent_is_given_changed_taken_away_and_set_back() {
        let mut world = World::default();
        let [a, b, child] = [0, 1, 2].map(|i| world.spawn((Transform::IDENTITY, Mark(i))));
        let before = state(&world);
        assert_eq!(world.set_parent(child, Some(a)).expect("no cycle"), None);
        assert_eq!(world.get::<Parent>(child), Some(&Parent(a)));
        // From one parent to another in place, its row where it was.
        let order: Vec<Entity> = world.query::<Entity>().collect();
        assert_eq!(world.set_parent(child, Some(b)).expect("no cycle"), Some(a));
        assert_eq!(world.query::<Entity>().collect::<Vec<_>>(), order);
        assert_eq!(world.get::<Parent>(child), Some(&Parent(b)));
        assert_eq!((kids(&world, a), kids(&world, b)), (vec![], vec![child]));
        check_links(&world);
        // Each old parent sets it back.
        assert_eq!(world.set_parent(child, Some(a)).expect("no cycle"), Some(b));
        assert_eq!(world.set_parent(child, None).expect("a root"), Some(a));
        assert_eq!(world.get::<Parent>(child), None);
        let names: Vec<&str> = world.components_of(child).expect("alive").collect();
        assert_eq!(names, ["Transform", "Mark"]);
        assert!(kids(&world, a).is_empty());
        assert!(same_snapshots(&state(&world), &before));
        check_links(&world);
    }

    #[test]
    fn the_parent_an_entity_has_changes_nothing() {
        let mut world = World::default();
        let parent = world.spawn(Mark(0));
        let children: Vec<Entity> = (1..4).map(|i| world.spawn(Mark(i))).collect();
        for &child in &children {
            world.set_parent(child, Some(parent)).expect("no cycle");
        }
        let before = state(&world);
        let first = children[0];
        assert_eq!(
            world.set_parent(first, Some(parent)).expect("no cycle"),
            Some(parent)
        );
        assert_eq!(kids(&world, parent), children, "the first stays first");
        assert_eq!(world.set_parent(parent, None).expect("a root"), None);
        assert!(same_snapshots(&state(&world), &before));
        check_links(&world);
    }

    #[test]
    fn cycles_and_dead_entities_are_refused_changing_nothing() {
        let mut world = World::default();
        let chain: Vec<Entity> = (0..4).map(|i| world.spawn(Mark(i))).collect();
        for pair in chain.windows(2) {
            world.set_parent(pair[1], Some(pair[0])).expect("no cycle");
        }
        let dead = world.spawn(Mark(9));
        world.despawn(dead).expect("alive");
        let seen = |world: &World| {
            let children: Vec<Vec<Entity>> = chain.iter().map(|&e| kids(world, e)).collect();
            (state(world), children)
        };
        let before = seen(&world);
        let (root, last) = (chain[0], chain[3]);
        // Each refusal and the entities its message names: the living only by ID, the dead by
        // handle.
        let refusals = [
            (
                root,
                Some(last),
                "ecs.parent_cycle",
                "one of its descendants",
                vec![root, last],
            ),
            (
                chain[1],
                Some(chain[2]),
                "ecs.parent_cycle",
                "descendants",
                vec![chain[1], chain[2]],
            ),
            (
                chain[1],
                Some(chain[1]),
                "ecs.parent_cycle",
                "itself",
                vec![chain[1]],
            ),
            (dead, Some(root), "ecs.no_entity", "", vec![dead]),
            (root, Some(dead), "ecs.no_entity", "", vec![root, dead]),
            (dead, None, "ecs.no_entity", "", vec![dead]),
        ];
        for (child, parent, code, says, named) in refusals {
            let error = world.set_parent(child, parent).expect_err("refused");
            assert_eq!(error.code(), code, "{error}");
            let message = error.to_string();
            assert!(message.contains(says), "{message}");
            for entity in named {
                match world.id(entity) {
                    Some(id) => {
                        assert!(message.contains(&id.to_string()), "{message}");
                        assert!(!message.contains(&entity.to_string()), "{message}");
                    }
                    None => assert!(message.contains(&entity.to_string()), "{message}"),
                }
            }
            let after = seen(&world);
            assert!(same_snapshots(&after.0, &before.0), "{error}");
            assert_eq!(after.1, before.1, "{error}");
            check_links(&world);
        }
    }

    #[test]
    fn children_keep_the_order_they_became_children_in() {
        let mut world = World::default();
        let parent = world.spawn(Mark(0));
        let [a, b, c, d] = [1, 2, 3, 4].map(|i| world.spawn(Mark(i)));
        for child in [a, b, c, d] {
            world.set_parent(child, Some(parent)).expect("no cycle");
        }
        assert_eq!(kids(&world, parent), [a, b, c, d]);
        // The first, one in the middle, the last and the only one leave in turn.
        for (leaving, left) in [
            (a, vec![b, c, d]),
            (c, vec![b, d]),
            (d, vec![b]),
            (b, vec![]),
        ] {
            world.set_parent(leaving, None).expect("a root");
            assert_eq!(kids(&world, parent), left, "after {leaving} left");
            check_links(&world);
        }
        for child in [d, a] {
            world.set_parent(child, Some(parent)).expect("no cycle");
        }
        assert_eq!(kids(&world, parent), [d, a]);
        check_links(&world);
    }

    /// The subtree goes with its root, leaves first.
    ///
    /// The root, itself a child, shares a table with the subtree's entities after them. So each
    /// removal moves another row, and a stale location would remove the wrong entity.
    #[test]
    fn despawning_takes_the_subtree_with_it() {
        let mut world = World::default();
        let [top, other] = [0, 1].map(|i| world.spawn(Mark(i)));
        // First into the table of children, and stays.
        let bystander = world.spawn(Mark(2));
        world.set_parent(bystander, Some(other)).expect("no cycle");
        let [root, middle, first, second] = [3, 4, 5, 6].map(|i| world.spawn(Mark(i)));
        for (child, parent) in [
            (first, middle),
            (second, middle),
            (middle, root),
            (root, top),
        ] {
            world.set_parent(child, Some(parent)).expect("no cycle");
        }
        let after = world.spawn(Mark(7));
        let id = |entity: Entity| world.id(entity).expect("alive");
        let subtree = [root, middle, first, second].map(|gone| (gone, id(gone)));
        let kept = [(top, 0), (other, 1), (bystander, 2), (after, 7)];
        let kept = kept.map(|(kept, mark)| (kept, id(kept), mark));
        world.despawn(root).expect("alive");
        for (gone, id) in subtree {
            assert!(!world.contains(gone), "{gone}");
            assert_eq!(world.entity(id), None, "{gone}'s ID");
        }
        for (kept, id, mark) in kept {
            assert_eq!(world.get::<Mark>(kept), Some(&Mark(mark)), "{kept}");
            assert_eq!(world.id(kept), Some(id), "{kept}");
            assert_eq!(world.entity(id), Some(kept), "{kept}");
        }
        assert!(kids(&world, top).is_empty());
        assert_eq!(kids(&world, other), [bystander]);
        check_links(&world);
        // A lone child leaves its parent without children.
        world.despawn(bystander).expect("alive");
        assert!(kids(&world, other).is_empty());
        check_links(&world);
        let error = world.despawn(root).expect_err("despawned");
        assert_eq!(error.code(), "ecs.no_entity");
    }

    #[test]
    fn a_slot_taken_again_or_retired_has_no_links() {
        let mut world = World::default();
        let parent = world.spawn(Mark(0));
        let child = world.spawn(Mark(1));
        world.set_parent(child, Some(parent)).expect("no cycle");
        world.despawn(parent).expect("alive");
        // The child's slot was freed first, so the parent's is taken first.
        let [first, second] = [2, 3].map(|i| world.spawn(Mark(i)));
        assert_eq!([first.index, second.index], [parent.index, child.index]);
        for entity in [first, second] {
            assert!(kids(&world, entity).is_empty(), "{entity}");
            assert_eq!(world.get::<Parent>(entity), None, "{entity}");
        }
        check_links(&world);
        // As though its slot had held 4 billion entities.
        let retiring = world.spawn(Mark(4));
        world.set_parent(retiring, Some(first)).expect("no cycle");
        world.meta[retiring.index as usize].generation = NonZeroU32::MAX;
        world.despawn(first).expect("alive");
        // Two, since its parent's slot, freed last, is taken first.
        let taken = [5, 6].map(|i| world.spawn(Mark(i)));
        assert!(
            taken.iter().all(|entity| entity.index != retiring.index),
            "a retired slot takes no entity"
        );
        check_links(&world);
    }

    #[test]
    fn entities_keep_their_parents_and_children_as_they_change_tables() {
        let mut world = World::default();
        let parent = world.spawn(Mark(0));
        let [a, b] = [1, 2].map(|i| world.spawn(Mark(i)));
        for child in [a, b] {
            world.set_parent(child, Some(parent)).expect("no cycle");
        }
        world.insert(parent, Transform::IDENTITY).expect("alive");
        world.insert(a, Transform::IDENTITY).expect("alive");
        assert_eq!(kids(&world, parent), [a, b]);
        world.remove::<Mark>(parent).expect("alive");
        world.remove::<Mark>(b).expect("alive");
        assert_eq!(kids(&world, parent), [a, b]);
        for child in [a, b] {
            assert_eq!(world.get::<Parent>(child), Some(&Parent(parent)), "{child}");
        }
        check_links(&world);
    }

    /// Global transforms and despawns work up to [`MAX_HIERARCHY_DEPTH`] (past `NEAR = 32`), and
    /// deeper parenting is refused with `ecs.parent_too_deep`.
    #[test]
    fn a_global_transform_is_found_however_deep_its_entity_is() {
        let mut world = World::default();
        let step = Transform {
            translation: DVec3::X,
            ..Transform::IDENTITY
        };
        // Build a chain of `MAX_HIERARCHY_DEPTH` edges (`MAX_HIERARCHY_DEPTH + 1` entities).
        let deepest = world.spawn(step);
        let mut root = deepest;
        for _ in 0..MAX_HIERARCHY_DEPTH {
            let parent = world.spawn(step);
            world.set_parent(root, Some(parent)).expect("within limit");
            root = parent;
        }
        let extra = world.spawn(step);
        let err = world
            .set_parent(root, Some(extra))
            .expect_err("past MAX_HIERARCHY_DEPTH");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);
        let global = world.global_transform(deepest).expect("alive");
        assert_eq!(
            global.matrix.translation,
            DVec3::new((MAX_HIERARCHY_DEPTH + 1) as f64, 0.0, 0.0)
        );
        world.despawn(root).expect("alive");
        assert!(!world.contains(deepest));
    }

    /// A reparent in place keeps the entity's global transform, under another moved, turned and
    /// scaled parent and at the roots.
    ///
    /// A set of its transform joins the reparent in one edit, and an undo takes the edit back
    /// exactly. It's only the reparent where there's nothing to keep: no transform, the parent
    /// stays, or a parent flattened to no size.
    #[test]
    fn a_reparent_in_place_keeps_where_its_entity_is_in_the_world() {
        use gg_core::math::Vec3;

        let mut world = World::default();
        let placed = |translation, turn, scale| Transform {
            translation,
            rotation: Quat::from_rotation_y(turn),
            scale,
        };
        let from = world.spawn(placed(DVec3::new(1.0, 2.0, 3.0), 0.7, Vec3::splat(2.0)));
        let to = world.spawn(placed(DVec3::new(-4.0, 0.5, 2.0), -1.2, Vec3::splat(0.5)));
        let flat = world.spawn(placed(DVec3::ZERO, 0.0, Vec3::new(1.0, 0.0, 1.0)));
        let child = placed(DVec3::new(0.5, -1.0, 0.25), 0.3, Vec3::new(1.0, 2.0, 1.0));
        let child = world.spawn(child);
        world.set_parent(child, Some(from)).expect("no cycle");
        let bare = world.spawn(Mark(0));
        let id = |world: &World, entity| world.id(entity).expect("alive");
        let before = state(&world);
        let seen = world.global_transform(child).expect("alive").matrix;
        let mut log = crate::ecs::Log::default();
        for parent in [Some(to), None] {
            let operations =
                world.reparent_in_place(id(&world, child), parent.map(|p| id(&world, p)));
            assert_eq!(operations.len(), 2, "{operations:?}");
            log.apply_all(&mut world, operations).expect("applied");
            assert_eq!(world.parent(child).expect("alive"), parent);
            let now = world.global_transform(child).expect("alive").matrix;
            assert!(now.abs_diff_eq(seen, 1e-4), "{now} from {seen}");
        }
        for _ in 0..2 {
            assert!(log.undo(&mut world).expect("undone"));
        }
        assert!(same_snapshots(&state(&world), &before));
        for (entity, parent) in [(bare, from), (child, from), (child, flat)] {
            let (entity, parent) = (id(&world, entity), Some(id(&world, parent)));
            let alone = vec![Operation::Reparent { entity, parent }];
            assert_eq!(world.reparent_in_place(entity, parent), alone);
        }
    }

    /// Builds a chain of `depth` edges (`depth + 1` entities) and returns `(root, deepest)`.
    fn build_chain(world: &mut World, depth: u32) -> (Entity, Entity) {
        let root = world.spawn(Transform::IDENTITY);
        let mut tip = root;
        for _ in 0..depth {
            let child = world.spawn(Transform::IDENTITY);
            world.set_parent(child, Some(tip)).expect("within depth");
            tip = child;
        }
        (root, tip)
    }

    /// Builds a scene text with a single chain of `depth` edges (`depth + 1` entities).
    fn chain_scene(depth: u32) -> String {
        use std::fmt::Write as _;
        let mut out = String::from("(entities: {\n");
        for i in 1..=(depth + 1) {
            if i == 1 {
                writeln!(out, "  \"{i:016x}\": (Transform: ()),").expect("string");
            } else {
                let p = i - 1;
                writeln!(
                    out,
                    "  \"{i:016x}\": (Parent: (\"{p:016x}\"), Transform: ()),"
                )
                .expect("string");
            }
        }
        out.push_str("})\n");
        out
    }

    #[test]
    fn hierarchy_depth_bound_is_enforced_across_entry_points() {
        use std::sync::Arc;

        use crate::WorldInternal;
        use crate::ecs::Log;
        use crate::models::{Nodes, Part};
        use crate::{ModelRoot, PrefabRoot};

        // 1. `set_parent`: leaf past MAX_HIERARCHY_DEPTH and multi-level subtree height overflow.
        let mut world = World::seeded(31);
        let (_root, at_255) = build_chain(&mut world, MAX_HIERARCHY_DEPTH - 1);
        let at_256 = world.spawn(Transform::IDENTITY);
        world
            .set_parent(at_256, Some(at_255))
            .expect("depth 256 allowed");
        let leaf = world.spawn(Transform::IDENTITY);
        let err = world
            .set_parent(leaf, Some(at_256))
            .expect_err("depth 257 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);

        // Multi-level subtree (height 1) under depth 255 -> max depth 257 (refused).
        let sub_root = world.spawn(Transform::IDENTITY);
        let sub_child = world.spawn(Transform::IDENTITY);
        world
            .set_parent(sub_child, Some(sub_root))
            .expect("sub child");
        let err = world
            .set_parent(sub_root, Some(at_255))
            .expect_err("255 + 1 + 1 = 257 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);
        // Same subtree under depth 254 -> max depth 256 (allowed).
        let at_254 = world.parent(at_255).expect("alive").expect("depth 254");
        world
            .set_parent(sub_root, Some(at_254))
            .expect("254 + 1 + 1 = 256 allowed");
        check_links(&world);

        // 2. `load_scene`: chain of 256 passes, chain of 257 fails with `ecs.parent_too_deep`.
        let mut scene_world = World::seeded(32);
        scene_world.register::<Transform>().expect("Transform");
        assert_eq!(
            scene_world
                .load_scene(&chain_scene(MAX_HIERARCHY_DEPTH))
                .expect("256 allowed")
                .len(),
            1
        );
        scene_world.clear();
        let err = scene_world
            .load_scene(&chain_scene(MAX_HIERARCHY_DEPTH + 1))
            .expect_err("257 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);

        // 3. `place_prefab`: 2-level prefab (height 1) refused at depth 255, allowed at 254.
        let two_level_prefab = concat!(
            "(entities: {\n",
            "  \"0000000000000001\": (Transform: ()),\n",
            "  \"0000000000000002\": (Parent: (\"0000000000000001\"), Transform: ()),\n",
            "})\n",
        );
        let err = world
            .place_prefab(two_level_prefab, Some(at_255))
            .expect_err("prefab height 1 under 255 -> 257 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);
        world
            .place_prefab(two_level_prefab, Some(at_254))
            .expect("prefab height 1 under 254 -> 256 allowed");

        // 4. `Operation::Create`: plain child under 256 refused, prefab child under 255 refused.
        world.register::<PrefabRoot>().expect("PrefabRoot");
        let prefab = world.assets_mut().add_prefab(
            "prefabs/two.scene".into(),
            "prefabs/two.scene".into(),
            Some(two_level_prefab.into()),
        );
        let mut log = Log::default();
        let id_256 = world.id(at_256).expect("id");
        let id_255 = world.id(at_255).expect("id");
        let err = log
            .apply(
                &mut world,
                Operation::Create {
                    entity: None,
                    parent: Some(id_256),
                    components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
                },
            )
            .expect_err("create under 256 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);
        let err = log
            .apply(
                &mut world,
                Operation::Create {
                    entity: None,
                    parent: Some(id_255),
                    components: vec![("PrefabRoot".into(), PrefabRoot(prefab).to_value())],
                },
            )
            .expect_err("prefab create height 1 under 255 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);

        // 5. `Operation::Add` (`PrefabRoot`) / `relink`: relinking 2-level prefab onto depth-256
        // entity refused, onto depth-255 entity allowed.
        let err = log
            .apply(
                &mut world,
                Operation::Add {
                    entity: id_256,
                    component: "PrefabRoot".into(),
                    value: PrefabRoot(prefab).to_value(),
                },
            )
            .expect_err("relink height 1 onto depth 256 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);
        let link_target = world.spawn(Transform::IDENTITY);
        world
            .set_parent(link_target, Some(at_254))
            .expect("depth 255");
        let link_target_id = world.id(link_target).expect("id");
        log.apply(
            &mut world,
            Operation::Add {
                entity: link_target_id,
                component: "PrefabRoot".into(),
                value: PrefabRoot(prefab).to_value(),
            },
        )
        .expect("relink height 1 onto depth 255 -> child at 256 allowed");

        // 6. `spawn_nodes`: 2-level `Nodes` on depth-256 warns & skips without panicking, and on
        // depth-255 spawns only part 0 (depth 256) and skips part 1 (depth 257).
        let nodes = Nodes {
            parts: vec![
                Part {
                    name: Some("p0".into()),
                    transform: Transform::IDENTITY,
                    parent: None,
                    primitive: None,
                    light: None,
                    skin: None,
                },
                Part {
                    name: Some("p1".into()),
                    transform: Transform::IDENTITY,
                    parent: Some(0),
                    primitive: None,
                    light: None,
                    skin: None,
                },
            ],
            draws: Vec::new(),
            surfaces: Arc::new(Vec::new()),
            skins: Arc::new(Vec::new()),
            clips: Arc::new(Vec::new()),
        };
        let model =
            world
                .assets_mut()
                .add_model("models/deep.glb".into(), "models/deep.glb".into(), nodes);
        let model_at_256 = world.spawn(Transform::IDENTITY);
        world
            .set_parent(model_at_256, Some(at_255))
            .expect("depth 256");
        world.put(model_at_256, ModelRoot(model)).expect("alive");
        world.fit_nodes(model_at_256, None);
        assert_eq!(world.children(model_at_256).expect("alive").count(), 0);

        let model_at_255 = world.spawn(Transform::IDENTITY);
        world
            .set_parent(model_at_255, Some(at_254))
            .expect("depth 255");
        world.put(model_at_255, ModelRoot(model)).expect("alive");
        world.fit_nodes(model_at_255, None);
        let direct_nodes: Vec<Entity> = world.children(model_at_255).expect("alive").collect();
        assert_eq!(direct_nodes.len(), 1);
        assert_eq!(world.children(direct_nodes[0]).expect("alive").count(), 0);
        check_links(&world);

        // 7. `load_whole` / `build_world`: crafted 257-deep snapshot fails with `snapshot.bad`.
        let mut snap_world = World::seeded(33);
        let (_sroot, sat_256) = build_chain(&mut snap_world, MAX_HIERARCHY_DEPTH);
        let extra = snap_world.spawn(Transform::IDENTITY);
        let sat_256_id = snap_world.id(sat_256).expect("id");
        let extra_id = snap_world.id(extra).expect("id");
        // Snapshot the valid depth-256 world, then edit `extra`'s row in the snapshot to have
        // `Parent(sat_256)` — or construct a depth-256 chain where one extra entity has Parent.
        let mut whole = String::new();
        snap_world.save_whole(&mut whole).expect("saved");
        // Put `extra` in the same `(Parent, Transform)` table as the other children by starting
        // with `extra` parented to `_sroot`, then replacing `_sroot`'s ID in `extra`'s Parent slot
        // with `sat_256`'s ID.
        snap_world.set_parent(extra, Some(_sroot)).expect("depth 1");
        whole.clear();
        snap_world.save_whole(&mut whole).expect("saved");
        let root_id_str = snap_world.id(_sroot).expect("id").to_string();
        let leaf_id_str = sat_256_id.to_string();
        let extra_id_str = extra_id.to_string();
        // Find the line for `extra` and rewrite its `Parent` reference from root to leaf (depth 257).
        let patched: String = whole
            .lines()
            .map(|line| {
                if line.contains(&extra_id_str) && line.contains(&root_id_str) {
                    line.replacen(&root_id_str, &leaf_id_str, 1)
                } else {
                    line.to_owned()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + "\n";
        assert_ne!(patched, whole, "patched extra entity's parent to depth 257");
        let mut loader = World::seeded(34);
        loader.register::<Transform>().expect("Transform");
        let err = loader
            .load_whole(patched.lines().enumerate().map(|(i, l)| (i + 1, l)), false)
            .expect_err("depth 257 snapshot refused");
        assert_eq!(err.code(), codes::SNAPSHOT_BAD);

        // 8. `refit_prefab` (`dev`): growing a prefab at depth 255 to add a grandchild (depth 257)
        // warns & skips the deep part instead of panicking.
        #[cfg(feature = "dev")]
        {
            let v1 = two_level_prefab;
            let v2: Arc<str> = concat!(
                "(entities: {\n",
                "  \"0000000000000001\": (Transform: ()),\n",
                "  \"0000000000000002\": (Parent: (\"0000000000000001\"), Transform: ()),\n",
                "  \"0000000000000003\": (Parent: (\"0000000000000002\"), Transform: ()),\n",
                "})\n",
            )
            .into();
            let refit_pf = world.assets_mut().add_prefab(
                "prefabs/grow.scene".into(),
                "prefabs/grow.scene".into(),
                Some(v1.into()),
            );
            let inst_root = world.spawn(Transform::IDENTITY);
            world
                .set_parent(inst_root, Some(at_254))
                .expect("depth 255");
            let inst_id = world.id(inst_root).expect("id");
            log.apply(
                &mut world,
                Operation::Add {
                    entity: inst_id,
                    component: "PrefabRoot".into(),
                    value: PrefabRoot(refit_pf).to_value(),
                },
            )
            .expect("linked at depth 255");
            let refits = world.refits(refit_pf, &v2).expect("refits");
            world
                .assets_mut()
                .set_prefab_text(refit_pf, Arc::clone(&v2));
            world.refit_prefab(refits);
            let children: Vec<Entity> = world.children(inst_root).expect("alive").collect();
            assert_eq!(children.len(), 1, "part 2 stays at depth 256");
            assert_eq!(
                world.children(children[0]).expect("alive").count(),
                0,
                "grandchild at depth 257 was skipped"
            );
            check_links(&world);
        }

        // 9. `Log::undo` (`can_restore`): delete a 2-level subtree under `A`, move `A` to depth
        // 255, then undo is refused with `ecs.parent_too_deep`.
        let mut undo_world = World::seeded(35);
        let (_uroot, u_254) = build_chain(&mut undo_world, MAX_HIERARCHY_DEPTH - 2);
        let holder = undo_world.spawn(Transform::IDENTITY);
        let del_root = undo_world.spawn(Transform::IDENTITY);
        let del_child = undo_world.spawn(Transform::IDENTITY);
        undo_world
            .set_parent(del_root, Some(holder))
            .expect("under holder");
        undo_world
            .set_parent(del_child, Some(del_root))
            .expect("subtree height 1");
        let del_root_id = undo_world.id(del_root).expect("id");
        let mut undo_log = Log::default();
        undo_log
            .apply(
                &mut undo_world,
                Operation::Delete {
                    entity: del_root_id,
                },
            )
            .expect("deleted");
        // Move `holder` to depth 255 -> restoring `del_root` (256) + `del_child` (257) overflows!
        undo_world
            .set_parent(holder, Some(u_254))
            .expect("holder at depth 255");
        let err = undo_log
            .undo(&mut undo_world)
            .expect_err("undo past depth 256 refused");
        assert_eq!(err.code(), codes::ECS_PARENT_TOO_DEEP);
        check_links(&undo_world);
    }
}
