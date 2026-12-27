//! Resources: what a world holds beside its entities, one of each type.
//!
//! 2D physics' bodies and contacts are resources. Snapshots copy resources and restores bring them
//! back. Snapshot files hold the resources that save themselves. No scene, hash, recording or dump
//! holds any.

use std::any::{Any, TypeId};

use gg_core::{Error, Result};

use super::{Entity, Hooks, World};
use crate::cell_state::{CellState, Seen};
use crate::codes;

/// What a world holds beside its entities, one of each type.
///
/// A resource is the rest of the simulation, such as 2D physics' bodies and contacts. Any
/// `Clone + Send + Sync` type is one.
///
/// No scene, hash, recording or dump holds it. A world loaded from a scene starts without it. The
/// hash reads components and ignores it. So a resource is what can be remade from the entities, or
/// what the simulation carries on from.
pub trait Resource: Clone + Send + Sync + 'static {}

impl<T: Clone + Send + Sync + 'static> Resource for T {}

/// A resource that snapshot files hold, like 2D physics'.
///
/// A run restored in another process gets it back as it was. It has a name and is one line of
/// text. [`save`](Self::save) writes the line and [`load`](Self::load) reads it.
///
/// A file holds the types registered with [`World::register_saved`]. Others are left out and
/// remade from the entities, like after a scene loads.
pub trait Saved: Resource {
    /// Its name in snapshot files, unique among saved resource types.
    const NAME: &'static str;

    /// The most bytes [`load`](Self::load) takes for each byte of its text: what it builds as it
    /// reads, and the resource it makes.
    ///
    /// A load of a world from another run charges its budget that much before it reads the text,
    /// so a resource past the budget is refused unread (`snapshot.too_large`). The world keeps the
    /// resource, so the load keeps the charge, and resources' charges add up.
    ///
    /// The default, 64, covers text read as a recording's values
    /// ([`Reflect::from_value`](crate::Reflect::from_value)), those values, and what they make.
    const GROWTH: usize = 64;

    /// Writes it as one line of text, naming entities by their [`World::id`]s.
    ///
    /// Fails for what it can't write, as the type says.
    fn save(&self, world: &World) -> Result<String>;

    /// Like [`save`](Self::save), as a server's client sees `world`.
    ///
    /// It leaves out the entities `hides` names, because the client's world lacks them. It defaults
    /// to `save`.
    ///
    /// Fails like `save`.
    fn save_seen(&self, world: &World, hides: &dyn Fn(Entity) -> bool) -> Result<String> {
        let _ = hides;
        self.save(world)
    }

    /// Makes it again in `world` from `text`, which [`save`](Self::save) wrote.
    ///
    /// The entities of `world` are back under their IDs. The text may come from another run, such
    /// as a lockstep host's or a server's world: keep what this builds within
    /// [`GROWTH`](Self::GROWTH).
    ///
    /// Fails for text it doesn't take, as the type says.
    fn load(text: &str, world: &World) -> Result<Self>;

    /// Like [`save_seen`](Self::save_seen), for a world sent to another run: a joiner's, a
    /// client's or a parted world. It defaults to `save_seen`.
    ///
    /// Physics writes only what its components can't make again ([`Hooks::rebuild`]).
    #[doc(hidden)]
    fn save_sent(&self, world: &World, hides: &dyn Fn(Entity) -> bool) -> Result<String> {
        self.save_seen(world, hides)
    }

    /// A client's digest of what [`save_sent`](Self::save_sent) would send, with no entities hidden.
    ///
    /// Return `None` to hash the text itself. The client only compares digests within its process.
    #[doc(hidden)]
    fn prediction_digest(&self, _world: &World) -> Option<u64> {
        None
    }

    /// Like [`load`](Self::load), for text from another run, which
    /// [`save_sent`](Self::save_sent) wrote. It defaults to `load`.
    #[doc(hidden)]
    fn load_sent(text: &str, world: &World) -> Result<Self> {
        Self::load(text, world)
    }

    /// The bytes this resource keeps after [`load_sent`](Self::load_sent) finishes, so transient
    /// parse slack in [`GROWTH`](Self::GROWTH) is given back and counted as dropped. `None` keeps
    /// the full `GROWTH` charge.
    #[doc(hidden)]
    fn kept_bytes(&self) -> Option<usize> {
        None
    }

    /// What its module does beside the ECS as a world saves, loads or clears ([`Hooks`]). A world
    /// that registers it ([`World::register_saved`]) keeps them. `None` by default.
    fn hooks() -> Option<&'static Hooks> {
        None
    }
}

/// A world's resources, and the types that save themselves.
///
/// The resources are in the order their types first came. Copies keep that order, so a repeated
/// copy goes resource into resource.
#[derive(Default)]
pub(super) struct Resources {
    slots: Vec<Slot>,
    saved: Vec<SavedType>,
    /// The types whose bytes [`World::memory`] counts.
    measured: Vec<Measured>,
}

/// A resource whose bytes [`World::memory`] counts, such as a `ChunkIndex`.
#[doc(hidden)]
pub trait Measure: Resource {
    /// The bytes it holds, itself and on the heap.
    fn bytes(&self) -> usize;
}

/// A [`Measure`] type: its name, and what counts its bytes without the type.
#[derive(Clone, Copy)]
struct Measured {
    type_id: TypeId,
    name: &'static str,
    bytes: fn(&dyn AnyResource) -> usize,
}

fn measure_as<T: Measure>(resource: &dyn AnyResource) -> usize {
    let resource: &dyn Any = resource;
    resource.downcast_ref::<T>().map_or(0, T::bytes)
}

/// A [`Saved`] resource's type: its name, and what writes and reads it without the type.
#[derive(Clone, Copy)]
pub(super) struct SavedType {
    pub(super) type_id: TypeId,
    pub(super) name: &'static str,
    save: SaveSeen,
    /// [`Saved::save_sent`].
    save_sent: SaveSeen,
    prediction_digest: fn(&dyn AnyResource, &World) -> Option<u64>,
    pub(super) load: Load,
    /// [`Saved::load_sent`].
    pub(super) load_sent: Load,
    /// [`Saved::kept_bytes`].
    pub(super) kept_bytes: fn(&dyn AnyResource) -> Option<usize>,
    /// [`Saved::GROWTH`].
    pub(super) growth: usize,
}

/// [`Saved::save_seen`], without the type.
type SaveSeen = fn(&dyn AnyResource, &World, &dyn Fn(Entity) -> bool) -> Result<String>;

/// [`Saved::load`], without the type.
type Load = fn(&str, &World) -> Result<Box<dyn AnyResource>>;

fn save_as<T: Saved>(
    resource: &dyn AnyResource,
    world: &World,
    hides: &dyn Fn(Entity) -> bool,
) -> Result<String> {
    let resource: &dyn Any = resource;
    let resource = resource.downcast_ref::<T>();
    resource.expect("a type's resource").save_seen(world, hides)
}

fn save_sent_as<T: Saved>(
    resource: &dyn AnyResource,
    world: &World,
    hides: &dyn Fn(Entity) -> bool,
) -> Result<String> {
    let resource: &dyn Any = resource;
    let resource = resource.downcast_ref::<T>();
    resource.expect("a type's resource").save_sent(world, hides)
}

fn load_as<T: Saved>(text: &str, world: &World) -> Result<Box<dyn AnyResource>> {
    Ok(Box::new(T::load(text, world)?))
}

fn prediction_digest_as<T: Saved>(resource: &dyn AnyResource, world: &World) -> Option<u64> {
    let resource: &dyn Any = resource;
    resource.downcast_ref::<T>()?.prediction_digest(world)
}

fn load_sent_as<T: Saved>(text: &str, world: &World) -> Result<Box<dyn AnyResource>> {
    Ok(Box::new(T::load_sent(text, world)?))
}

fn kept_bytes_as<T: Saved>(resource: &dyn AnyResource) -> Option<usize> {
    let resource: &dyn Any = resource;
    resource.downcast_ref::<T>().and_then(T::kept_bytes)
}

/// `None` while [`World::resource_scope`] has the resource out, or after it was removed.
struct Slot {
    type_id: TypeId,
    resource: Option<Box<dyn AnyResource>>,
    /// The world's change tick when the resource was last inserted, removed or given out to
    /// change, or as the copied world's was. A drawn copy copies only resources changed since it
    /// was taken ([`World::copy_to_draw`]).
    changed: u64,
}

impl Slot {
    /// Makes the slot a copy of `from`, of the same type, in the memory it holds.
    fn copy_from(&mut self, from: &Self) {
        match (&mut self.resource, &from.resource) {
            (Some(to), Some(from)) => (**from).copy_to(&mut **to),
            (to, from) => *to = from.as_ref().map(|from| (**from).cloned()),
        }
        self.changed = from.changed;
    }
}

/// A resource without its type: what copies it.
pub(super) trait AnyResource: Any + Send + Sync {
    fn cloned(&self) -> Box<dyn AnyResource>;

    /// Makes `to`, of the same type, a copy of this one, in the memory it holds.
    fn copy_to(&self, to: &mut dyn AnyResource);
}

impl<T: Resource> AnyResource for T {
    fn cloned(&self) -> Box<dyn AnyResource> {
        Box::new(self.clone())
    }

    fn copy_to(&self, to: &mut dyn AnyResource) {
        let to: &mut dyn Any = to;
        let to = to.downcast_mut::<T>();
        to.expect("a slot holds its type's resource")
            .clone_from(self);
    }
}

impl Clone for Slot {
    fn clone(&self) -> Self {
        Self {
            type_id: self.type_id,
            resource: self.resource.as_ref().map(|resource| (**resource).cloned()),
            changed: self.changed,
        }
    }
}

impl Clone for Resources {
    fn clone(&self) -> Self {
        Self {
            slots: self.slots.clone(),
            saved: self.saved.clone(),
            measured: self.measured.clone(),
        }
    }

    /// Copies each resource into the one in its place, in the memory that one holds.
    ///
    /// That needs the slots to be of the same types in the same order. Otherwise it copies the
    /// resources whole.
    fn clone_from(&mut self, source: &Self) {
        self.saved.clone_from(&source.saved);
        self.measured.clone_from(&source.measured);
        let ours = self.slots.iter().map(|slot| slot.type_id);
        if !ours.eq(source.slots.iter().map(|slot| slot.type_id)) {
            *self = source.clone();
            return;
        }
        for (slot, from) in self.slots.iter_mut().zip(&source.slots) {
            slot.copy_from(from);
        }
    }
}

impl Resources {
    /// Only the resources operations can change before the log commits an edit.
    pub(super) fn for_edit(&self) -> Self {
        let edited = [
            TypeId::of::<super::Started>(),
            TypeId::of::<super::Gone>(),
            TypeId::of::<super::authored::Authored>(),
        ];
        let slots = self.slots.iter().filter(|s| edited.contains(&s.type_id));
        Self {
            slots: slots.cloned().collect(),
            ..Self::default()
        }
    }

    pub(super) fn publish_edit(&mut self, staged: Self) {
        for slot in staged.slots {
            match self.slots.iter_mut().find(|s| s.type_id == slot.type_id) {
                Some(live) => *live = slot,
                None => self.slots.push(slot),
            }
        }
    }

    fn slot<T: Resource>(&self) -> Option<&Slot> {
        self.slots
            .iter()
            .find(|slot| slot.type_id == TypeId::of::<T>())
    }

    /// The `T`'s slot, marked changed at change tick `tick`.
    fn slot_mut<T: Resource>(&mut self, tick: u64) -> Option<&mut Slot> {
        let slot = (self.slots.iter_mut()).find(|slot| slot.type_id == TypeId::of::<T>())?;
        slot.changed = tick;
        Some(slot)
    }

    /// Puts `resource`, of type `type_id`, in its slot, marked changed at change tick `tick`.
    fn put(&mut self, type_id: TypeId, resource: Box<dyn AnyResource>, tick: u64) {
        match self.slots.iter_mut().find(|slot| slot.type_id == type_id) {
            Some(slot) => {
                slot.resource = Some(resource);
                slot.changed = tick;
            }
            None => self.slots.push(Slot {
                type_id,
                resource: Some(resource),
                changed: tick,
            }),
        }
    }

    /// The `T`, to change at change tick `tick`, if there's one. It borrows only the resources,
    /// not their world.
    pub(super) fn get_mut<T: Resource>(&mut self, tick: u64) -> Option<&mut T> {
        let resource: &mut dyn Any = &mut **self.slot_mut::<T>(tick)?.resource.as_mut()?;
        resource.downcast_mut()
    }

    /// Makes the resources a copy of `source`'s, copying only the resources changed since change
    /// tick `since` in either, as a drawn copy's tables copy only their stale rows
    /// ([`Stale`](super::table::Stale)).
    ///
    /// The resources were a copy of `source`'s as of `since`. Otherwise it's `clone_from`.
    pub(super) fn copy_stale(&mut self, source: &Self, since: u64) {
        let ours = self.slots.iter().map(|slot| slot.type_id);
        if !ours.eq(source.slots.iter().map(|slot| slot.type_id)) {
            return self.clone_from(source);
        }
        self.saved.clone_from(&source.saved);
        self.measured.clone_from(&source.measured);
        let slots = self.slots.iter_mut().zip(&source.slots);
        for (slot, from) in slots.filter(|(slot, from)| slot.changed.max(from.changed) > since) {
            slot.copy_from(from);
        }
    }

    /// Marks every resource changed at change tick `tick`, as a rewind does.
    pub(super) fn mark_all(&mut self, tick: u64) {
        for slot in &mut self.slots {
            slot.changed = tick;
        }
    }

    /// No resources, but the same saved types.
    pub(super) fn emptied(&self) -> Self {
        Self {
            slots: Vec::new(),
            saved: self.saved.clone(),
            measured: self.measured.clone(),
        }
    }

    /// Has [`World::memory`] count the `T`'s bytes, if it holds one.
    pub(super) fn measure<T: Measure>(&mut self) {
        let type_id = TypeId::of::<T>();
        if !self
            .measured
            .iter()
            .any(|measured| measured.type_id == type_id)
        {
            self.measured.push(Measured {
                type_id,
                name: std::any::type_name::<T>(),
                bytes: measure_as::<T>,
            });
        }
    }

    /// The bytes of each measured resource held, by its type's name, in the order measured.
    pub(super) fn bytes(&self) -> impl Iterator<Item = (&'static str, usize)> + '_ {
        self.measured.iter().filter_map(|measured| {
            let slot = self
                .slots
                .iter()
                .find(|slot| slot.type_id == measured.type_id);
            let resource = slot?.resource.as_deref()?;
            Some((measured.name, (measured.bytes)(resource)))
        })
    }

    pub(super) fn saved(&self, name: &str) -> Option<SavedType> {
        self.saved.iter().find(|saved| saved.name == name).copied()
    }

    /// Each registered saved resource currently present in the world, as `(TypeId, Saved::NAME)`.
    pub(super) fn present_saved(&self) -> impl Iterator<Item = (TypeId, &'static str)> + '_ {
        self.slots.iter().filter_map(|slot| {
            slot.resource.as_ref()?;
            let saved = self
                .saved
                .iter()
                .find(|saved| saved.type_id == slot.type_id)?;
            Some((saved.type_id, saved.name))
        })
    }

    /// Each saved resource's text, by name, in type order.
    ///
    /// With `seen`, the text is as that client sees it: [`Saved::save_seen`], and the client's
    /// cells' state in place of the world's. If `sent`, the text is for another run:
    /// [`Saved::save_sent`].
    ///
    /// Fails like [`Saved::save_seen`], with `snapshot.bad_name` for a name that isn't a word and
    /// `snapshot.line_break` for text with a line break.
    pub(super) fn save(
        &self,
        world: &World,
        seen: Option<&Seen>,
        sent: bool,
    ) -> Result<Vec<(&'static str, String)>> {
        use super::file::{one_line, one_word};

        let hidden = seen.map_or(&[][..], |seen| &seen.hidden[..]);
        let hides = |entity: Entity| super::hash::hidden(hidden, entity);
        let mut texts = Vec::new();
        for slot in &self.slots {
            let saved = self
                .saved
                .iter()
                .find(|saved| saved.type_id == slot.type_id);
            let (Some(saved), Some(resource)) = (saved, &slot.resource) else {
                continue;
            };
            one_word(saved.name)?;
            let cells = seen.map(|seen| &seen.cells);
            let text = match cells.filter(|_| slot.type_id == TypeId::of::<CellState>()) {
                Some(cells) => cells.save(world)?,
                None if sent => (saved.save_sent)(&**resource, world, &hides)?,
                None => (saved.save)(&**resource, world, &hides)?,
            };
            one_line(&text, &format!("resource `{}`", saved.name))?;
            texts.push((saved.name, text));
        }
        Ok(texts)
    }

    /// Puts `resource`, of type `type_id`, in its slot, marked changed at change tick `tick`.
    pub(super) fn restore(&mut self, type_id: TypeId, resource: Box<dyn AnyResource>, tick: u64) {
        self.put(type_id, resource, tick);
    }

    /// Appends each resource `from` holds of a type that `self` holds none of.
    ///
    /// A world loaded from a file keeps the resources its layers made as they loaded.
    pub(super) fn keep(&mut self, from: Self) {
        for slot in from.slots {
            let ours = self.slots.iter().any(|ours| ours.type_id == slot.type_id);
            if slot.resource.is_some() && !ours {
                self.slots.push(slot);
            }
        }
    }
}

impl World {
    /// Has [`World::memory`] count the world's `T`, and its copies'.
    #[doc(hidden)]
    pub fn measure_resource<T: Measure>(&mut self) {
        self.resources.measure::<T>();
    }

    /// Has snapshot files hold the world's `T`, as [`Saved`] says, and keeps `T`'s
    /// [hooks](Saved::hooks).
    ///
    /// The same holds for the world's copies and its loaded worlds. Registering `T` again changes
    /// nothing.
    ///
    /// Fails with `ecs.name_taken` if another type saves under its name.
    pub fn register_saved<T: Saved>(&mut self) -> Result<()> {
        let saved = &mut self.resources.saved;
        if let Some(other) = saved.iter().find(|saved| saved.name == T::NAME) {
            if other.type_id == TypeId::of::<T>() {
                return Ok(());
            }
            return Err(Error::new(
                codes::ECS_NAME_TAKEN,
                format!(
                    "`{}` saves under the name `{}`, which another resource's type has",
                    std::any::type_name::<T>(),
                    T::NAME
                ),
            ));
        }
        saved.push(SavedType {
            type_id: TypeId::of::<T>(),
            name: T::NAME,
            save: save_as::<T>,
            save_sent: save_sent_as::<T>,
            prediction_digest: prediction_digest_as::<T>,
            load: load_as::<T>,
            load_sent: load_sent_as::<T>,
            kept_bytes: kept_bytes_as::<T>,
            growth: T::GROWTH,
        });
        if let Some(hooks) = T::hooks() {
            self.components.add_hooks(hooks);
        }
        Ok(())
    }

    /// What a client compares alongside [`World::hash`], which already reads the cells.
    ///
    /// The client's copy and its prediction register types in the same order.
    ///
    /// Fails like [`Saved::save_sent`].
    #[doc(hidden)]
    pub fn prediction_resources(&self) -> Result<u64> {
        use super::hash::{absorb, text_digest};

        let _zone = gg_core::zone!();
        let mut state = 0;
        for saved in &self.resources.saved {
            if saved.type_id == TypeId::of::<CellState>() {
                continue;
            }
            let mut slots = self.resources.slots.iter();
            let slot = slots.find(|slot| slot.type_id == saved.type_id);
            let Some(resource) = slot.and_then(|slot| slot.resource.as_deref()) else {
                continue;
            };
            let digest = match (saved.prediction_digest)(resource, self) {
                Some(digest) => digest,
                None => text_digest(&(saved.save_sent)(resource, self, &|_| false)?),
            };
            state = absorb(absorb(state, text_digest(saved.name)), digest);
        }
        Ok(state)
    }

    /// The world's `T`, if it has one.
    pub fn resource<T: Resource>(&self) -> Option<&T> {
        let resource: &dyn Any = &**self.resources.slot::<T>()?.resource.as_ref()?;
        resource.downcast_ref()
    }

    /// The world's `T`, to change, if it has one.
    pub fn resource_mut<T: Resource>(&mut self) -> Option<&mut T> {
        self.resources.get_mut(self.change_tick.now())
    }

    /// Gives the world `resource`, and returns the `T` it replaces, if any.
    pub fn insert_resource<T: Resource>(&mut self, resource: T) -> Option<T> {
        let old = self.remove_resource::<T>();
        let tick = self.change_tick.now();
        self.resources
            .put(TypeId::of::<T>(), Box::new(resource), tick);
        old
    }

    /// Takes the world's `T` away, and returns it, if it had one.
    pub fn remove_resource<T: Resource>(&mut self) -> Option<T> {
        let tick = self.change_tick.now();
        let resource: Box<dyn Any> = self.resources.slot_mut::<T>(tick)?.resource.take()?;
        let resource = resource.downcast::<T>();
        Some(*resource.expect("a slot holds its type's resource"))
    }

    /// Runs `f` on the world and its `T` apart, so `f` can change both, and returns `f`'s result.
    ///
    /// Returns `None`, without running `f`, if there's no `T`.
    ///
    /// Meanwhile the world has no `T`: a copy leaves it out. A `T` that `f` inserts is replaced
    /// when the `T` goes back. It allocates nothing.
    pub fn resource_scope<T: Resource, R>(
        &mut self,
        f: impl FnOnce(&mut World, &mut T) -> R,
    ) -> Option<R> {
        let tick = self.change_tick.now();
        let mut resource = self.resources.slot_mut::<T>(tick)?.resource.take()?;
        let any: &mut dyn Any = &mut *resource;
        let done = f(
            self,
            any.downcast_mut()
                .expect("a slot holds its type's resource"),
        );
        let tick = self.change_tick.now();
        self.resources.put(TypeId::of::<T>(), resource, tick);
        Some(done)
    }
}

#[cfg(test)]
mod tests {
    use crate::{Transform, World};

    /// Keeps its own memory across a copy taken into it.
    #[derive(Debug, PartialEq)]
    struct Counted(Vec<u32>);

    impl Clone for Counted {
        fn clone(&self) -> Self {
            Self(self.0.clone())
        }

        fn clone_from(&mut self, source: &Self) {
            self.0.clone_from(&source.0);
        }
    }

    /// Another, so that a world holds two.
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Gravity(f32);

    /// A world holds one resource of each type, which an insert replaces and a removal takes away.
    #[test]
    fn a_world_holds_one_resource_of_each_type() {
        let mut world = World::default();
        assert_eq!(world.resource::<Gravity>(), None);
        assert_eq!(world.insert_resource(Gravity(-9.81)), None);
        assert_eq!(world.insert_resource(Counted(vec![1])), None);
        assert_eq!(world.insert_resource(Gravity(-1.0)), Some(Gravity(-9.81)));
        world.resource_mut::<Counted>().expect("inserted").0.push(2);
        assert_eq!(world.resource::<Counted>(), Some(&Counted(vec![1, 2])));
        assert_eq!(world.resource::<Gravity>(), Some(&Gravity(-1.0)));
        assert_eq!(world.remove_resource::<Gravity>(), Some(Gravity(-1.0)));
        assert_eq!(world.resource::<Gravity>(), None);
        assert_eq!(world.remove_resource::<Gravity>(), None);
        assert_eq!(world.insert_resource(Gravity(2.0)), None);
        assert_eq!(world.resource::<Gravity>(), Some(&Gravity(2.0)));
    }

    /// Restoring a snapshot brings the resources back as they were, into the memory the same type
    /// holds. A resource the snapshot lacked goes, and one the world lacked comes back.
    #[test]
    fn snapshots_copy_the_resources_and_restores_bring_them_back() {
        let mut world = World::default();
        world.insert_resource(Counted(Vec::with_capacity(64)));
        world.insert_resource(Gravity(-9.81));
        let snapshot = world.clone();
        let counted = world.resource_mut::<Counted>().expect("inserted");
        counted.0.push(7);
        let held = counted.0.as_ptr();
        world.insert_resource(Gravity(0.0));
        world.clone_from(&snapshot);
        let counted = world.resource::<Counted>().expect("restored");
        assert_eq!(counted, &Counted(Vec::new()));
        assert_eq!(counted.0.as_ptr(), held, "copied into the memory it held");
        assert_eq!(world.resource::<Gravity>(), Some(&Gravity(-9.81)));
        world.remove_resource::<Gravity>();
        let mut other = World::default();
        other.insert_resource(Gravity(3.0));
        other.insert_resource(Counted(vec![5]));
        other.clone_from(&world);
        assert_eq!(other.resource::<Counted>(), Some(&Counted(Vec::new())));
        assert_eq!(other.resource::<Gravity>(), None, "the copy had none");
        other.clone_from(&snapshot);
        assert_eq!(other.resource::<Gravity>(), Some(&Gravity(-9.81)));
    }

    /// Clearing a world, or replacing its entities with a scene's, keeps its resources.
    ///
    /// It keeps its component types and stream of IDs too. They belong to the world, not its
    /// entities.
    #[test]
    fn clearing_or_replacing_the_entities_keeps_the_resources() {
        let mut world = World::default();
        world.spawn(Transform::IDENTITY);
        world.insert_resource(Gravity(-9.81));
        world.clear();
        assert_eq!(world.resource::<Gravity>(), Some(&Gravity(-9.81)));
        let scene = world.save_scene(&[]).expect("an empty scene saves");
        world.replace_scene(&scene).expect("it loads");
        assert_eq!(world.resource::<Gravity>(), Some(&Gravity(-9.81)));
        let refused = world.replace_scene("(entities: {");
        assert!(refused.is_err());
        assert_eq!(world.resource::<Gravity>(), Some(&Gravity(-9.81)));
    }

    /// A scope has the world without the resource meanwhile, so a copy leaves the resource out.
    ///
    /// The resource goes back at the end, in place of one inserted meanwhile. A world without it
    /// runs nothing.
    #[test]
    fn a_scope_has_the_world_and_its_resource_apart() {
        let mut world = World::default();
        assert_eq!(world.resource_scope(|_, _: &mut Gravity| ()), None);
        world.insert_resource(Gravity(-9.81));
        let entity = world.spawn(Transform::IDENTITY);
        let copied = world.resource_scope(|world, gravity: &mut Gravity| {
            let at = world.get_mut::<Transform>(entity).expect("alive");
            at.translation.y = f64::from(gravity.0);
            gravity.0 = 1.0;
            let copy = world.clone();
            world.insert_resource(Gravity(5.0));
            copy.resource::<Gravity>().copied()
        });
        assert_eq!(copied, Some(None), "a copy leaves it out");
        assert_eq!(world.resource::<Gravity>(), Some(&Gravity(1.0)));
        let at = world.get::<Transform>(entity).expect("alive");
        assert_eq!(at.translation.y, f64::from(-9.81f32));
    }
}
