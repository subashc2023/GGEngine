//! What a world keeps for its scripts' `added` and `removed`: which entities each script has
//! started ([`Started`]), and the started script components that left entities ([`Gone`]).
//!
//! Both are saved resources, so rollback, snapshots and lockstep joiners keep them. The hash reads
//! neither.

use std::collections::HashSet;
use std::sync::Arc;

use gg_core::math::{DVec3, Vec3};
use gg_core::{Error, Result};

use super::declared::{Declared, Slot};
use super::{ComponentId, Entity, EntityId, Saved, World};
use crate::Transform;
use crate::codes;
use crate::reflect::Reflect;
use crate::reflect::text::{self, Text};

/// The entities whose script component its script has started, running `added` if it has one.
///
/// Each script starts the entities with its component as its pass comes to them. An entry goes as
/// its component leaves ([`Gone`]). Saving sorts the set and prediction sums its entries.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct Started(HashSet<(Entity, ComponentId)>);

/// The started script components that left entities, in the order they went, until their scripts'
/// passes take them.
///
/// A component leaves as its entity is despawned or deleted, or as it's removed. Each keeps its
/// fields as they last were, and where its entity was in the world. Only components in [`Started`]
/// count, so the world as edited, whose scripts never run, gathers none.
///
/// The fields are kept flat and cleared in place, so steady-state ticks allocate nothing for them.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct Gone {
    went: Vec<Went>,
    slots: Vec<Slot>,
}

/// Bytes each component that went measures in [`Gone::bytes`] beside its fields: its entity, its
/// type, its place among the fields and its entity's.
const WENT_BYTES: u64 = 64;

#[derive(Clone)]
struct Went {
    entity: Entity,
    component: ComponentId,
    /// The type's fields as it went, because a reload may change them before its script's pass.
    declared: Arc<Declared>,
    /// Where its fields start in `slots`.
    at: usize,
    position: DVec3,
}

impl Gone {
    fn push(
        &mut self,
        entity: Entity,
        component: ComponentId,
        declared: &Arc<Declared>,
        slots: &[Slot],
        position: DVec3,
    ) {
        self.went.push(Went {
            entity,
            component,
            declared: Arc::clone(declared),
            at: self.slots.len(),
            position,
        });
        self.slots.extend_from_slice(slots);
    }

    /// Moves what left of `component` into `out`, in the order it went. `out` is cleared first.
    ///
    /// The rest keep their order. Allocates only as `out` outgrows its past.
    pub(crate) fn take(&mut self, component: ComponentId, out: &mut Self) {
        out.went.clear();
        out.slots.clear();
        if !self.went.iter().any(|went| went.component == component) {
            return;
        }
        let (mut kept, mut slots) = (0, 0);
        for i in 0..self.went.len() {
            let went = &self.went[i];
            let (from, width) = (went.at, went.declared.fields.len());
            if went.component == component {
                let fields = &self.slots[from..from + width];
                out.push(
                    went.entity,
                    component,
                    &went.declared,
                    fields,
                    went.position,
                );
                continue;
            }
            // Swapped down, not copied, because a string slot holds memory. What it swaps with
            // was taken or moved down already.
            for k in 0..width {
                self.slots.swap(slots + k, from + k);
            }
            self.went[i].at = slots;
            self.went.swap(kept, i);
            kept += 1;
            slots += width;
        }
        self.went.truncate(kept);
        self.slots.truncate(slots);
    }

    /// What it measures in the world's measure: `WENT_BYTES` for each component that went, and
    /// its fields as a row of their type counts them, a slot each and each text's bytes.
    ///
    /// It reads only what went, in order, so it's alike on every peer.
    pub fn bytes(&self) -> u64 {
        let texts = self.slots.iter().map(|slot| match slot {
            Slot::Text(text) => text.len() as u64,
            Slot::Bool(_) | Slot::Number(_) | Slot::Vector(_) | Slot::Entity(_) => 0,
        });
        let slots = (self.slots.len() as u64).saturating_mul(super::measure::SLOT_BYTES);
        let went = (self.went.len() as u64).saturating_mul(WENT_BYTES);
        texts.fold(slots.saturating_add(went), u64::saturating_add)
    }

    /// Each component that went: its entity, its fields as its type declared them then, and where
    /// its entity was in the world.
    pub fn iter(&self) -> impl Iterator<Item = (Entity, &Declared, &[Slot], DVec3)> {
        self.went.iter().map(|went| {
            let fields = &self.slots[went.at..went.at + went.declared.fields.len()];
            (went.entity, &*went.declared, fields, went.position)
        })
    }
}

impl World {
    /// Keeps what of live `entity` leaves for its scripts' `removed` ([`Gone`]): each of its
    /// script components its script started, or only `only`, which leaves [`Started`].
    ///
    /// `parent` is its parent, which a despawn has already unlinked it from.
    pub(super) fn going(
        &mut self,
        entity: Entity,
        only: Option<ComponentId>,
        parent: Option<Entity>,
    ) {
        let Some(started) = self.resource::<Started>() else {
            return;
        };
        let at = self.meta[entity.index as usize].location;
        let at = at.expect("the entity is alive");
        let going = |id: ComponentId| {
            only.is_none_or(|only| only == id) && started.0.contains(&(entity, id))
        };
        if !self.tables[at.table as usize]
            .components()
            .iter()
            .any(|&id| going(id))
        {
            return;
        }
        let own = self.get::<Transform>(entity).copied();
        let own = own.unwrap_or(Transform::IDENTITY).matrix();
        let placed = parent.and_then(|parent| self.placed(parent));
        let position = placed.map_or(own, |(matrix, _)| matrix * own).translation;
        if self.resource::<Gone>().is_none() {
            self.insert_resource(Gone::default());
        }
        let tick = self.change_tick.now();
        let Self {
            tables, resources, ..
        } = self;
        let table = &tables[at.table as usize];
        for (place, &id) in table.components().iter().enumerate() {
            let started = resources.get_mut::<Started>(tick).expect("there");
            if only.is_some_and(|only| only != id) || !started.0.remove(&(entity, id)) {
                continue;
            }
            let (declared, fields) = table.column_at(place).declared_row(at.row as usize);
            let gone = resources.get_mut::<Gone>(tick).expect("inserted");
            gone.push(entity, id, declared, fields, position);
        }
    }

    /// Marks `entity`'s component `id` started by its script. Returns whether it wasn't already.
    #[doc(hidden)]
    pub fn start(&mut self, entity: Entity, id: ComponentId) -> bool {
        if self.resource::<Started>().is_none() {
            self.insert_resource(Started::default());
        }
        let started = self.resource_mut::<Started>().expect("inserted");
        started.0.insert((entity, id))
    }

    /// Forgets which entities scripts started and what left, as a clear despawns everything.
    pub(super) fn forget_hooked(&mut self) {
        if let Some(started) = self.resource_mut::<Started>() {
            started.0.clear();
        }
        if let Some(gone) = self.resource_mut::<Gone>() {
            gone.went.clear();
            gone.slots.clear();
        }
    }

    /// Moves what left of component `id` into `out` (`Gone::take`).
    #[doc(hidden)]
    pub fn take_gone(&mut self, id: ComponentId, out: &mut Gone) {
        match self.resource_mut::<Gone>() {
            Some(gone) => gone.take(id, out),
            None => {
                out.went.clear();
                out.slots.clear();
            }
        }
    }
}

/// [`Started`] as its text holds it.
#[derive(Clone, Reflect)]
struct StartedText {
    started: Vec<StartedOne>,
}

#[derive(Clone, Reflect)]
struct StartedOne {
    entity: Entity,
    component: String,
}

impl Saved for Started {
    const NAME: &'static str = "started";

    fn prediction_digest(&self, world: &World) -> Option<u64> {
        // The set has no order. Like save, omit dead entities and removed components.
        let terms = self.0.iter().filter_map(|&(entity, id)| {
            if !world.has(entity, id) {
                return None;
            }
            let name = super::text_digest(world.components.name(id));
            Some(super::hash::absorb(world.id(entity)?.get(), name))
        });
        Some(terms.fold(0, u64::wrapping_add))
    }

    /// Leaves out entries for dead entities and for components their entities no longer have.
    fn save(&self, world: &World) -> Result<String> {
        let mut started: Vec<(EntityId, StartedOne)> = (self.0.iter())
            .filter(|&&(entity, id)| world.has(entity, id))
            .filter_map(|&(entity, id)| {
                let name = world.components.name(id).to_owned();
                let one = StartedOne {
                    entity,
                    component: name,
                };
                Some((world.id(entity)?, one))
            })
            .collect();
        started.sort_by(|a, b| (a.0, &a.1.component).cmp(&(b.0, &b.1.component)));
        let started = started.into_iter().map(|(_, one)| one).collect();
        let mut out = String::new();
        text::write(&mut out, &StartedText { started }.to_value(), world);
        Ok(out)
    }

    /// Leaves out entries for entities and component types `world` lacks.
    fn load(line: &str, world: &World) -> Result<Self> {
        let read =
            Text::parse(line, 1).and_then(|text| StartedText::from_value(&text.value(world)));
        let read = read.map_err(|error| bad(line, "the entities scripts started", &error))?;
        let started = read.started.into_iter().filter_map(|one| {
            let id = world.component_named(&one.component)?;
            world.contains(one.entity).then_some((one.entity, id))
        });
        Ok(Self(started.collect()))
    }
}

/// [`Gone`] as its text holds it.
#[derive(Clone, Reflect)]
struct GoneText {
    gone: Vec<WentText>,
}

#[derive(Clone, Reflect)]
struct WentText {
    /// `Dead` once the entity is despawned, like any reference to it.
    entity: Entity,
    component: String,
    fields: Vec<FieldText>,
    position: DVec3,
}

#[derive(Clone, Reflect)]
struct FieldText {
    name: String,
    value: SlotText,
}

#[derive(Clone, Reflect)]
enum SlotText {
    Bool(bool),
    Number(f64),
    Vector(Vec3),
    Entity(Option<Entity>),
    Text(String),
}

impl Saved for Gone {
    const NAME: &'static str = "gone";

    fn prediction_digest(&self, _: &World) -> Option<u64> {
        self.went.is_empty().then_some(0)
    }

    fn save(&self, world: &World) -> Result<String> {
        let gone =
            self.iter()
                .zip(&self.went)
                .map(|((entity, declared, slots, position), went)| {
                    let fields = declared.fields.iter().zip(slots);
                    let fields = fields.map(|((name, _), slot)| FieldText {
                        name: name.to_string(),
                        value: match slot {
                            &Slot::Bool(b) => SlotText::Bool(b),
                            &Slot::Number(x) => SlotText::Number(x),
                            &Slot::Vector(v) => SlotText::Vector(v),
                            &Slot::Entity(entity) => SlotText::Entity(entity),
                            Slot::Text(text) => SlotText::Text(text.clone()),
                        },
                    });
                    WentText {
                        entity,
                        component: world.components.name(went.component).to_owned(),
                        fields: fields.collect(),
                        position,
                    }
                });
        let gone = GoneText {
            gone: gone.collect(),
        };
        let mut out = String::new();
        text::write(&mut out, &gone.to_value(), world);
        Ok(out)
    }

    /// Fits each one's fields to its type in `world` by name and kind, like a reload does; the
    /// rest take their defaults. Leaves out those of types `world` hasn't declared.
    fn load(line: &str, world: &World) -> Result<Self> {
        let read = Text::parse(line, 1).and_then(|text| GoneText::from_value(&text.value(world)));
        let read = read.map_err(|error| bad(line, "what left scripts' components", &error))?;
        let mut gone = Self::default();
        let mut fitted = Vec::new();
        for went in read.gone {
            let Some(id) = world.component_named(&went.component) else {
                continue;
            };
            let Some(declared) = world.components.declared(id) else {
                continue;
            };
            fitted.clear();
            for ((name, _), default) in declared.fields.iter().zip(&declared.defaults) {
                let given = went.fields.iter().find(|field| *field.name == **name);
                let slot = given.and_then(|field| match (&field.value, default) {
                    (&SlotText::Bool(b), Slot::Bool(_)) => Some(Slot::Bool(b)),
                    (&SlotText::Number(x), Slot::Number(_)) => Some(Slot::Number(x)),
                    (&SlotText::Vector(v), Slot::Vector(_)) => Some(Slot::Vector(v)),
                    (&SlotText::Entity(e), Slot::Entity(_)) => Some(Slot::Entity(e)),
                    (SlotText::Text(text), Slot::Text(_)) => Some(Slot::Text(text.clone())),
                    _ => None,
                });
                fitted.push(slot.unwrap_or_else(|| default.clone()));
            }
            gone.push(went.entity, id, declared, &fitted, went.position);
        }
        Ok(gone)
    }
}

/// The `snapshot.bad` error of `line`, which isn't `what`.
fn bad(line: &str, what: &str, error: &Error) -> Error {
    Error::new(
        codes::SNAPSHOT_BAD,
        format!("`{line}` isn't {what}: {error}"),
    )
}
