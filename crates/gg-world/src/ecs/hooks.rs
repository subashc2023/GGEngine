//! What the simulation's modules add to the ECS, which their types bring as they register:
//!
//! - [`Hooks`], what a module does as a world saves a scene, loads another run's world, refits a
//!   prefab's instance or clears;
//! - [`Spawns`], what a component spawns, which the world's measure counts by its prefab;
//! - [`ReadOnly`], why the engine keeps a component type's values.
//!
//! So the ECS names none of those modules.

use gg_core::Result;

use super::{Budget, ComponentId, Entity, World};
#[cfg(doc)]
use super::{Component, Saved};
use crate::Prefab;
use crate::reflect::Value;

/// What a module of the simulation does beside the ECS as a world saves a scene, loads another
/// run's world, refits a prefab's instance, or clears.
///
/// - Its component types bring it as they register ([`Component::hooks`]), and so do its saved
///   resources ([`Saved::hooks`]). A world's copies and the worlds it loads keep it.
/// - A world keeps each module's hooks once, by `name`, and runs them in name order. So worlds
///   whose types registered in other orders run them alike.
pub struct Hooks {
    /// The module's name, which no other module's hooks have.
    #[doc(hidden)]
    pub name: &'static str,
    /// `value`, the value of `entity`'s component of type `component`, as a scene saves it.
    ///
    /// It leaves out what the module makes again as the scene loads. So a scene saves alike before
    /// and after the module makes it. It changes only its own module's types' values, so the order
    /// hooks run in never shows in a scene.
    #[doc(hidden)]
    pub saved: Option<SavedForm>,
    /// The field that a field of its module's types only tells of, as a digest of a map's tiles
    /// tells of the tiles. It's 0 where it tells nothing.
    ///
    /// An instance's field that tells of one as its prefab gives it isn't an override where the
    /// prefab's is 0 (`World::overrides_field`).
    #[doc(hidden)]
    pub tells_of: Option<TellsOf>,
    /// Makes again what the world holds beside its entities, after a load of another run's world:
    /// what nothing could check, such as physics' state. It's given the world the load replaces.
    ///
    /// Fails with `snapshot.too_large` past the load's budget, and the load fails.
    #[doc(hidden)]
    pub rebuild: Option<Rebuild>,
    /// Makes what the module's types make of an entity's components, before the entity's prefab,
    /// whose file changed, sets or takes away what it's made of. A world that neither ticks nor
    /// draws, such as the scene as edited while a copy plays, may not have made it yet.
    #[doc(hidden)]
    pub refits: Option<Refitted>,
    /// Forgets what the module keeps of the world's entities beside them, as a clear despawns them
    /// all ([`World::clear`]).
    #[doc(hidden)]
    pub cleared: Option<fn(&mut World)>,
}

/// [`Hooks::saved`]: a world, an entity, its component's type and value, and the value saved.
pub(crate) type SavedForm = fn(&World, Entity, ComponentId, Value) -> Value;

/// [`Hooks::tells_of`]: a world, a component's type and its field, and the type and field it tells
/// of, if any.
pub(crate) type TellsOf = fn(&World, ComponentId, &str) -> Option<(ComponentId, &'static str)>;

/// [`Hooks::refits`]: a world, an entity, and the types of its components that change and that go.
pub(crate) type Refitted = fn(&mut World, Entity, &[ComponentId], &[ComponentId]);

/// [`Hooks::rebuild`]: the world loaded, the load's budget, and the world it replaces.
pub type Rebuild = fn(&mut World, &Budget, Option<&World>) -> Result<()>;

/// What a component spawns of a prefab as the world steps ([`Component::spawns`]).
///
/// The world's measure counts it by what the prefab's instances reach through their own spawns,
/// each prefab once (`World::spawned_bytes`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Spawns {
    /// Nothing the measure counts by a prefab.
    #[default]
    Nothing,
    /// Instances of `prefab`, while the world holds fewer than `most` of what such spawners count,
    /// as a horde's spawner counts swarmers. Each instance is one of those.
    Kept {
        /// What it spawns.
        prefab: Prefab,
        /// The most the world holds for it to spawn. 0 spawns nothing.
        most: u32,
    },
    /// An instance of the prefab as its entity dies, as a swarmer drops a pickup.
    Dropped(Prefab),
}

/// Why the engine keeps a component type's values ([`Component::read_only`]).
///
/// No set writes them, and no script gives one or takes one away (`reflect.read_only`).
#[derive(Clone, Copy, Debug)]
pub struct ReadOnly {
    /// Why a set is refused.
    pub set: &'static str,
    /// Why a script's add or remove is refused.
    pub given: &'static str,
}

impl World {
    /// Adds `hooks` to the world's, unless it has a module's of their name already.
    ///
    /// It's for hooks no type brings, such as those of a resource a script's first run inserts.
    /// The world's copies, and the worlds it loads, keep them.
    #[doc(hidden)]
    pub fn add_hooks(&mut self, hooks: &'static Hooks) {
        self.components.add_hooks(hooks);
    }

    /// `value`, the value of `entity`'s component of type `component`, as a scene saves it: as each
    /// hook's [`saved`](Hooks::saved) leaves it, in the hooks' order.
    pub(super) fn saved_value(
        &self,
        entity: Entity,
        component: ComponentId,
        value: Value,
    ) -> Value {
        let hooks = self.components.hooks().iter();
        let saved = hooks.filter_map(|hooks| hooks.saved);
        saved.fold(value, |value, saved| saved(self, entity, component, value))
    }

    /// Whether `field` of `entity`'s `component`, which differs from `was`, its prefab's, is an
    /// override: not one that only tells of a field as the prefab gives it, where the prefab's
    /// tells nothing ([`Hooks::tells_of`]).
    ///
    /// `given` is what the prefab gives the entity of a component.
    pub(super) fn overrides_field(
        &self,
        entity: Entity,
        component: ComponentId,
        field: &str,
        was: &Value,
        given: impl Fn(ComponentId) -> Option<Value>,
    ) -> bool {
        let hooks = self.components.hooks().iter();
        let mut told = hooks.filter_map(|hooks| hooks.tells_of?(self, component, field));
        let Some((of, field)) = told.next().filter(|_| *was == Value::UInt(0)) else {
            return true;
        };
        let now = self.get_field(entity, self.components.name(of), "").ok();
        let now = now.map(|now| self.saved_value(entity, of, now));
        let part = |value: Option<Value>| match value? {
            Value::Struct(fields) => fields.into_iter().find(|(name, _)| name == field),
            _ => None,
        };
        match (part(now), part(given(of))) {
            (Some((_, now)), Some((_, was))) => !super::diff::same(&now, self, &was, self),
            _ => true,
        }
    }

    /// Runs each hook's [`rebuild`](Hooks::rebuild), in the hooks' order, after a load of another
    /// run's world that replaces `before`.
    ///
    /// Fails like the first hook that fails, and runs no hook after it.
    pub(super) fn rebuild_loaded(&mut self, budget: &Budget, before: &World) -> Result<()> {
        // By place, so no list of them is copied out while each hook changes the world.
        for at in 0..self.components.hooks().len() {
            if let Some(rebuild) = self.components.hooks()[at].rebuild {
                rebuild(self, budget, Some(before))?;
            }
        }
        Ok(())
    }

    /// Runs each hook's [`refits`](Hooks::refits), in the hooks' order, before `entity`'s components
    /// of the types `changed` and `gone` do so with its prefab.
    #[cfg(feature = "dev")]
    pub(super) fn make_before_refit(
        &mut self,
        entity: Entity,
        changed: &[ComponentId],
        gone: &[ComponentId],
    ) {
        for at in 0..self.components.hooks().len() {
            if let Some(refits) = self.components.hooks()[at].refits {
                refits(self, entity, changed, gone);
            }
        }
    }

    /// Runs each hook's [`cleared`](Hooks::cleared), in the hooks' order, as a clear despawns
    /// every entity.
    pub(super) fn forget_by_hooks(&mut self) {
        for at in 0..self.components.hooks().len() {
            if let Some(cleared) = self.components.hooks()[at].cleared {
                cleared(self);
            }
        }
    }
}
