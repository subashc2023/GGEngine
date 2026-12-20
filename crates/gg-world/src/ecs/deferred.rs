//! Edits to the world queued while its entities are borrowed, such as in a query's loop, and
//! applied later in the order queued.

use std::any::{Any, TypeId, type_name};
use std::collections::VecDeque;
use std::mem;

use gg_core::Result;

use super::query::{self, Query, QueryIterMut};
use super::{Bundle, Entity, World, Writable, bump_write};
use crate::codes;

/// Spawns, despawns, inserts and removes queued for the world, applied in the order queued.
///
/// A loop over a query can't change which entities the world has, because the query borrows the
/// world. The loop queues those edits here instead, and they apply once the borrow ends:
///
/// ```
/// # extern crate gg_world as gg_engine;
/// use gg_engine::{Component, Entity, Transform, World};
///
/// #[derive(Clone, Component)]
/// struct Health(i32);
///
/// let mut world = World::default();
/// world.spawn((Health(0), Transform::IDENTITY));
/// world.spawn((Health(3), Transform::IDENTITY));
/// let (query, later) = world.query_deferred::<(Entity, &Health)>();
/// for (entity, health) in query {
///     if health.0 <= 0 {
///         later.despawn(entity);
///     }
/// }
/// world.apply_deferred();
/// assert_eq!(world.query::<&Health>().count(), 1);
/// ```
///
/// The world holds the queue ([`World::deferred`], [`World::query_deferred`]). It applies when
/// [`World::apply_deferred`] is called, and at a defined point of each tick: as each layer's `tick`
/// returns, before the scene it asked for goes in. So the edits a tick queues apply in the same
/// order on every machine and in every rerun, and the world's hash at the tick's end sees them.
/// Edits queued outside a tick and not applied, such as in a layer's `attach`, are dropped as the
/// next tick starts, warning `ecs.deferred_not_in_tick`, because a replay wouldn't have them.
///
/// An edit whose entity is gone by then (despawned twice, or a component given to one despawned)
/// is skipped, logging `ecs.deferred_gone` at the debug level. A spawn returns no entity: query
/// for it once it applies.
///
/// The queue keeps its memory. Once it has held as many edits of each kind, queuing allocates
/// nothing, so steady ticks don't. A copy of the world ([`Clone`]) holds no queued edits.
#[derive(Default)]
pub struct Deferred {
    /// The edits in the order queued.
    edits: Vec<Edit>,
    /// The values of the spawns and inserts queued, a queue for each bundle or component type,
    /// found by the queue's type. Each value leaves its queue as its edit applies.
    values: Vec<(TypeId, Box<dyn Values>)>,
}

/// An edit queued.
enum Edit {
    /// Spawns the next bundle of `values[queue]`.
    Spawn {
        queue: usize,
    },
    Despawn(Entity),
    /// Gives `entity` the next component of `values[queue]`.
    Insert {
        entity: Entity,
        queue: usize,
    },
    /// Takes a component of a type away from `entity`, through that type's `remove`.
    Remove {
        entity: Entity,
        remove: fn(&mut World, Entity) -> Result<()>,
        name: &'static str,
    },
}

/// A queue of values of one type, for spawns or inserts.
trait Values: Any + Send + Sync {
    /// Applies the first value queued: spawns it, or gives it to `entity`.
    ///
    /// Fails like [`World::insert`] for an entity that's gone.
    fn apply_first(&mut self, world: &mut World, entity: Option<Entity>) -> Result<()>;

    /// Lets go of the values left, keeping the memory.
    fn clear(&mut self);
}

/// Bundles to spawn.
struct Spawns<B>(VecDeque<B>);

/// Components to give.
struct Inserts<T>(VecDeque<T>);

impl<B: Bundle> Values for Spawns<B> {
    fn apply_first(&mut self, world: &mut World, _: Option<Entity>) -> Result<()> {
        let bundle = self.0.pop_front().expect("a spawn queued its bundle");
        world.spawn(bundle);
        Ok(())
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

impl<T: Writable> Values for Inserts<T> {
    fn apply_first(&mut self, world: &mut World, entity: Option<Entity>) -> Result<()> {
        let component = self.0.pop_front().expect("an insert queued its component");
        world.insert(entity.expect("an insert names its entity"), component)
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

impl Deferred {
    /// Queues a spawn of an entity with `components`.
    ///
    /// The spawn panics as it applies like [`World::spawn`] panics.
    pub fn spawn<B: Bundle>(&mut self, components: B) {
        let queue = self.queue(|| Spawns::<B>(VecDeque::new()));
        let values: &mut dyn Any = &mut *self.values[queue].1;
        let spawns = values.downcast_mut::<Spawns<B>>();
        spawns
            .expect("the queue is of its type")
            .0
            .push_back(components);
        self.edits.push(Edit::Spawn { queue });
    }

    /// Queues a despawn of `entity` and its descendants, like [`World::despawn`].
    pub fn despawn(&mut self, entity: Entity) {
        self.edits.push(Edit::Despawn(entity));
    }

    /// Queues giving `entity` `component`, replacing one of its type, like [`World::insert`].
    pub fn insert<T: Writable>(&mut self, entity: Entity, component: T) {
        let queue = self.queue(|| Inserts::<T>(VecDeque::new()));
        let values: &mut dyn Any = &mut *self.values[queue].1;
        let inserts = values.downcast_mut::<Inserts<T>>();
        inserts
            .expect("the queue is of its type")
            .0
            .push_back(component);
        self.edits.push(Edit::Insert { entity, queue });
    }

    /// Queues taking `entity`'s component of type `T` away, like [`World::remove`].
    pub fn remove<T: Writable>(&mut self, entity: Entity) {
        self.remove_by(
            entity,
            |world, entity| world.remove::<T>(entity).map(drop),
            type_name::<T>(),
        );
    }

    /// Queues taking a component named `name` away from `entity` by `remove`.
    #[doc(hidden)]
    pub fn remove_by(
        &mut self,
        entity: Entity,
        remove: fn(&mut World, Entity) -> Result<()>,
        name: &'static str,
    ) {
        self.edits.push(Edit::Remove {
            entity,
            remove,
            name,
        });
    }

    /// How many edits are queued.
    pub fn len(&self) -> usize {
        self.edits.len()
    }

    /// Whether no edit is queued.
    pub fn is_empty(&self) -> bool {
        self.edits.is_empty()
    }

    /// Drops the edits queued, keeping the memory.
    pub(super) fn clear(&mut self) {
        self.edits.clear();
        for (_, values) in &mut self.values {
            values.clear();
        }
    }

    /// The index in `values` of the queue of type `V`, made by `new` if there's none yet.
    fn queue<V: Values>(&mut self, new: impl FnOnce() -> V) -> usize {
        let id = TypeId::of::<V>();
        match self.values.iter().position(|(of, _)| *of == id) {
            Some(at) => at,
            None => {
                self.values.push((id, Box::new(new())));
                self.values.len() - 1
            }
        }
    }

    /// Applies the edits to `world` in the order queued, and empties the queue.
    fn apply(&mut self, world: &mut World) {
        for edit in self.edits.drain(..) {
            let (applied, entity, what) = match edit {
                Edit::Spawn { queue } => {
                    let applied = self.values[queue].1.apply_first(world, None);
                    (applied, None, "spawn")
                }
                Edit::Despawn(entity) => (world.despawn(entity), Some(entity), "despawn"),
                Edit::Insert { entity, queue } => {
                    let applied = self.values[queue].1.apply_first(world, Some(entity));
                    (applied, Some(entity), "insert")
                }
                Edit::Remove {
                    entity,
                    remove,
                    name,
                } => (remove(world, entity), Some(entity), name),
            };
            if let Err(error) = applied {
                tracing::debug!(
                    code = codes::ECS_DEFERRED_GONE.as_str(),
                    entity = entity.map(tracing::field::display),
                    edit = what,
                    "{error:#}; the deferred edit is skipped"
                );
            }
        }
        self.clear();
    }
}

impl World {
    /// The edits queued for the world ([`Deferred`]).
    pub fn deferred(&mut self) -> &mut Deferred {
        &mut self.deferred
    }

    /// Like [`query_mut`](Self::query_mut), with the world's [`Deferred`] edits beside it.
    ///
    /// So a loop over the query queues spawns, despawns, inserts and removes, which apply once
    /// [`apply_deferred`](Self::apply_deferred) is called or the layer's tick returns.
    ///
    /// # Panics
    ///
    /// If `Q` names a component twice.
    pub fn query_deferred<Q: Query>(&mut self) -> (QueryIterMut<'_, Q>, &mut Deferred) {
        let writes = &mut self.component_writes;
        query::for_each_written::<Q>(&self.components, |id| bump_write(writes, id));
        let query = QueryIterMut::new(
            &mut self.tables,
            &self.by_component,
            &self.components,
            &self.non_empty,
            &mut self.query_cache,
            self.change_tick.now(),
        );
        (query, &mut self.deferred)
    }

    /// Applies the edits queued ([`deferred`](Self::deferred)) in the order queued, and empties
    /// the queue.
    ///
    /// The engine calls it as each layer's tick returns. A tick calls it to see its edits sooner.
    pub fn apply_deferred(&mut self) {
        if self.deferred.is_empty() {
            return;
        }
        let mut deferred = mem::take(&mut self.deferred);
        deferred.apply(self);
        // No edit queues another as it applies, so the queue taken out holds them all.
        self.deferred = deferred;
    }
}

/// Drops the edits queued on `world`, and returns how many there were.
pub(super) fn drop_deferred(world: &mut World) -> usize {
    let count = world.deferred.len();
    world.deferred.clear();
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Component, Transform};

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Health(i32);

    #[derive(Clone, Copy, Debug, PartialEq, Component)]
    struct Shot(u32);

    /// Edits queued in a query's loop apply in the order queued: spawns take handles in that
    /// order, and a despawn queued twice applies once.
    #[test]
    fn edits_apply_in_the_order_queued() {
        let mut world = World::default();
        let a = world.spawn(Health(0));
        let b = world.spawn(Health(5));
        let (query, later) = world.query_deferred::<(Entity, &mut Health)>();
        for (entity, health) in query {
            health.0 -= 1;
            if health.0 < 0 {
                later.despawn(entity);
                later.despawn(entity);
            } else {
                later.insert(entity, Shot(1));
                later.spawn((Shot(2), Transform::IDENTITY));
                later.spawn(Shot(3));
            }
        }
        assert_eq!(world.deferred().len(), 5);
        assert!(world.contains(a), "nothing applies until asked");
        world.apply_deferred();
        assert!(world.deferred().is_empty());
        assert!(!world.contains(a));
        assert_eq!(world.get::<Shot>(b), Some(&Shot(1)));
        assert_eq!(world.get::<Health>(b), Some(&Health(4)));
        let mut shots: Vec<_> = world.query::<(Entity, &Shot)>().collect();
        shots.sort_by_key(|&(entity, _)| entity);
        let order: Vec<_> = shots.iter().map(|(_, shot)| shot.0).collect();
        // `a`'s slot, freed first, goes to the first spawn.
        assert_eq!(order, [2, 1, 3], "spawns take handles in the order queued");
        assert_eq!(shots[0].0.slot(), a.slot());

        world.deferred().remove::<Shot>(b);
        world.deferred().insert(a, Shot(9));
        world.apply_deferred();
        assert_eq!(world.get::<Shot>(b), None);
        assert_eq!(
            world.query::<&Shot>().count(),
            2,
            "the insert into `a` is skipped"
        );
    }

    /// The queue keeps its memory and one queue of values for each type, round after round.
    #[test]
    fn the_queue_keeps_its_room() {
        let mut world = World::default();
        for round in 0..3 {
            for at in 0..16 {
                world.deferred().spawn((Shot(at), Health(round)));
                world.deferred().insert(Entity::DEAD, Health(1));
            }
            let room = world.deferred.edits.capacity();
            world.apply_deferred();
            assert_eq!(world.deferred.edits.capacity(), room);
            assert_eq!(world.deferred.values.len(), 2, "a queue for each type");
            let all: Vec<_> = world.query::<Entity>().collect();
            for entity in all {
                world.deferred().despawn(entity);
            }
            world.apply_deferred();
        }
        assert_eq!(world.query::<Entity>().count(), 0);
    }
}
