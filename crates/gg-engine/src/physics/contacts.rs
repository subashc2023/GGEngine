//! Contacts: which entities' colliders touch after each step, and which contacts started and
//! stopped.
//!
//! Colliders overlap instead of touching where either is a sensor. Contacts are ordered by entity
//! IDs, so every platform, peer and replay has them alike.
//!
//! They come from rapier's contact and intersection pairs, not its events. An event names
//! colliders, and some of those colliders are gone by the time the event is read.

use std::mem;

use serde::{Deserialize, Serialize};

use super::{Physics2D, Physics3D};
use crate::{Entity, EntityId, World};

/// Two entities whose colliders touch as the last step left them: pushing, or overlapping where
/// either collider is a sensor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contact {
    /// The two entities, the lower ID first. Either may have gone since. An entity that went is
    /// in the event of its contacts stopping.
    pub entities: [Entity; 2],
    /// Whether either collider is a sensor, so they overlap rather than push.
    ///
    /// Two entities can have colliders that both touch and overlap, like a body's box and its
    /// sensor's circle. Those entities are in a contact of each kind.
    pub sensor: bool,
}

impl Contact {
    /// The other of the two, if `entity` is one.
    pub fn other(&self, entity: Entity) -> Option<Entity> {
        match self.entities {
            [a, b] if a == entity => Some(b),
            [a, b] if b == entity => Some(a),
            _ => None,
        }
    }
}

/// A contact that started or stopped at the last step of physics.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ContactEvent {
    pub contact: Contact,
    /// Whether the contact started. Otherwise it stopped, because its colliders came apart, or one
    /// of the colliders or its entity went.
    pub started: bool,
}

/// A contact as physics keeps it. Its entities' IDs order it and name it in a snapshot file.
#[derive(Clone, Copy, Debug)]
struct Pair {
    ids: [u64; 2],
    entities: [Entity; 2],
    sensor: bool,
}

impl Pair {
    /// The key that orders the pair and tells it from every other pair.
    fn key(&self) -> ([u64; 2], bool) {
        (self.ids, self.sensor)
    }

    fn contact(&self) -> Contact {
        Contact {
            entities: self.entities,
            sensor: self.sensor,
        }
    }
}

/// One entity's side of a pair, so its contacts are found without a look at every pair.
///
/// It is the entity's bits, the other's ID, whether either collider is a sensor, and the pair's
/// place in its list. Sorted, an entity's sides are together, in the order its pairs have in the
/// list: by the other's ID, then the sensor flag. That order holds because an entity's ID is
/// above each lower first ID and below each higher second one.
type Side = (u64, u64, bool, u32);

/// A physics resource's contacts and the last step's events. Snapshots copy both, so a restored
/// world steps on to the events its original had.
#[derive(Default)]
pub(super) struct Contacts {
    /// Sorted by key, each once.
    touching: Vec<Pair>,
    /// Each pair, sorted by key, and whether it started.
    events: Vec<(Pair, bool)>,
    /// Both sides of each pair of `touching`, and of `events`, sorted.
    touching_sides: Vec<Side>,
    event_sides: Vec<Side>,
    /// The pairs a step finds. Its memory is kept between steps.
    found: Vec<Pair>,
}

impl Clone for Contacts {
    /// Leaves out `found`, because no step carries over anything in it.
    fn clone(&self) -> Self {
        Self {
            touching: self.touching.clone(),
            events: self.events.clone(),
            touching_sides: self.touching_sides.clone(),
            event_sides: self.event_sides.clone(),
            found: Vec::new(),
        }
    }

    /// Keeps this one's own `found`.
    fn clone_from(&mut self, source: &Self) {
        self.touching.clone_from(&source.touching);
        self.events.clone_from(&source.events);
        self.touching_sides.clone_from(&source.touching_sides);
        self.event_sides.clone_from(&source.event_sides);
    }
}

/// Fills `sides` with both sides of each of `pairs`, sorted.
fn sides<'p>(pairs: impl Iterator<Item = &'p Pair>, sides: &mut Vec<Side>) {
    sides.clear();
    for (at, pair) in (0..).zip(pairs) {
        let [a, b] = pair.entities;
        let [id_a, id_b] = pair.ids;
        sides.push((a.to_bits(), id_b, pair.sensor, at));
        sides.push((b.to_bits(), id_a, pair.sensor, at));
    }
    sides.sort_unstable();
}

/// The places in their list of `entity`'s pairs, in the list's order.
fn places(sides: &[Side], entity: Entity) -> impl Iterator<Item = usize> + '_ {
    let bits = entity.to_bits();
    let from = sides.partition_point(|side| side.0 < bits);
    let to = from + sides[from..].partition_point(|side| side.0 == bits);
    sides[from..to].iter().map(|side| side.3 as usize)
}

impl Contacts {
    /// Takes the pairs `found` gives, as entities and a sensor flag, in rapier's order.
    ///
    /// It keeps them sorted by entity IDs, once per kind. It drops pairs with an entity gone and
    /// pairs of an entity with itself. It makes the events of what started and stopped since the
    /// last step, in the same order. It allocates only for more contacts than it held.
    pub(super) fn take(
        &mut self,
        world: &World,
        found: impl Iterator<Item = (Entity, Entity, bool)>,
    ) {
        let _zone = gg_core::zone!();
        let mut now = mem::take(&mut self.found);
        now.clear();
        for (a, b, sensor) in found {
            let (Some(id_a), Some(id_b)) = (world.id(a), world.id(b)) else {
                continue;
            };
            let (id_a, id_b) = (id_a.get(), id_b.get());
            let pair = match id_a.cmp(&id_b) {
                std::cmp::Ordering::Less => Pair {
                    ids: [id_a, id_b],
                    entities: [a, b],
                    sensor,
                },
                std::cmp::Ordering::Greater => Pair {
                    ids: [id_b, id_a],
                    entities: [b, a],
                    sensor,
                },
                std::cmp::Ordering::Equal => continue,
            };
            now.push(pair);
        }
        // Equal keys mean the same entities, so their order makes no difference.
        now.sort_unstable_by_key(Pair::key);
        now.dedup_by_key(|pair| pair.key());
        self.events.clear();
        let (mut was, mut is) = (self.touching.iter().peekable(), now.iter().peekable());
        loop {
            let event = match (was.peek(), is.peek()) {
                (None, None) => break,
                (Some(a), Some(b)) if a.key() == b.key() => {
                    was.next();
                    is.next();
                    continue;
                }
                (Some(a), Some(b)) if a.key() > b.key() => (**b, true),
                (Some(a), _) => (**a, false),
                (None, Some(b)) => (**b, true),
            };
            if event.1 {
                is.next();
            } else {
                was.next();
            }
            self.events.push(event);
        }
        self.found = mem::replace(&mut self.touching, now);
        self.sort_sides();
    }

    /// Makes the sides of the contacts and events again.
    fn sort_sides(&mut self) {
        sides(self.touching.iter(), &mut self.touching_sides);
        sides(
            self.events.iter().map(|(pair, _)| pair),
            &mut self.event_sides,
        );
    }

    pub(super) fn touching(&self) -> impl Iterator<Item = Contact> + '_ {
        self.touching.iter().map(Pair::contact)
    }

    pub(super) fn events(&self) -> impl Iterator<Item = ContactEvent> + '_ {
        (self.events.iter()).map(|(pair, started)| ContactEvent {
            contact: pair.contact(),
            started: *started,
        })
    }

    /// `entity`'s contacts, in [`touching`](Self::touching)'s order.
    fn touching_of(&self, entity: Entity) -> impl Iterator<Item = Contact> + '_ {
        places(&self.touching_sides, entity).map(|at| self.touching[at].contact())
    }

    /// `entity`'s events, in [`events`](Self::events)' order.
    fn events_of(&self, entity: Entity) -> impl Iterator<Item = ContactEvent> + '_ {
        places(&self.event_sides, entity).map(|at| {
            let (pair, started) = &self.events[at];
            ContactEvent {
                contact: pair.contact(),
                started: *started,
            }
        })
    }

    pub(super) fn save(&self) -> SavedContacts {
        let saved = |pair: &Pair| (pair.ids, pair.sensor);
        SavedContacts {
            touching: self.touching.iter().map(saved).collect(),
            events: (self.events.iter())
                .map(|(pair, started)| (pair.ids, pair.sensor, *started))
                .collect(),
        }
    }

    /// Loads contacts from a snapshot file, in `world`.
    ///
    /// An entity gone becomes [`Entity::DEAD`]. The order is made again, because the text may come
    /// from elsewhere.
    pub(super) fn load(saved: SavedContacts, world: &World) -> Self {
        let pair = |ids: [u64; 2], sensor| {
            let entity = |id| {
                let id = EntityId::new(id);
                id.and_then(|id| world.entity(id)).unwrap_or(Entity::DEAD)
            };
            let [a, b] = ids;
            let ids = if a < b { [a, b] } else { [b, a] };
            Pair {
                ids,
                entities: ids.map(entity),
                sensor,
            }
        };
        let mut touching: Vec<_> = (saved.touching.into_iter())
            .map(|(ids, sensor)| pair(ids, sensor))
            .collect();
        touching.sort_unstable_by_key(Pair::key);
        touching.dedup_by_key(|pair| pair.key());
        let events = (saved.events.into_iter())
            .map(|(ids, sensor, started)| (pair(ids, sensor), started))
            .collect();
        let mut contacts = Self {
            touching,
            events,
            touching_sides: Vec::new(),
            event_sides: Vec::new(),
            found: Vec::new(),
        };
        contacts.sort_sides();
        contacts
    }
}

/// [`Contacts`] in a snapshot file.
///
/// Each contact is saved as its entities' IDs and sensor flag. Each event also saves whether it
/// started. Text without them reads as none. Text with another field is refused at its name, as
/// physics' sent form is ([`Sent`](super::Sent)).
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SavedContacts {
    touching: Vec<([u64; 2], bool)>,
    events: Vec<([u64; 2], bool, bool)>,
}

impl World {
    /// The contacts the last step of physics left.
    ///
    /// Each is two entities whose colliders touch, or overlap where either is a sensor. 2D's
    /// contacts come first, then 3D's, each sorted by entity IDs. Contacts are rapier's, between a
    /// dynamic body and another. A sensor finds kinematic bodies and characters too. A sensor
    /// finds static bodies only when it is a static body's sensor. A world that never stepped
    /// physics has none.
    pub fn contacts(&self) -> impl Iterator<Item = Contact> + '_ {
        self.physics_contacts().flat_map(Contacts::touching)
    }

    /// The contacts that started and stopped at the last step of physics.
    ///
    /// They are ordered like [`contacts`](Self::contacts). They are for a system after
    /// [`step_physics`](crate::step_physics) or a script at the next tick. A restored world, for
    /// example by rollback, has the events of the step its snapshot was taken after. A changed
    /// collider is made again, but its contacts go on.
    pub fn contact_events(&self) -> impl Iterator<Item = ContactEvent> + '_ {
        self.physics_contacts().flat_map(Contacts::events)
    }

    /// The [`contacts`](Self::contacts) of `entity`, in their order.
    ///
    /// It finds them by binary search, without a look at every contact. So a system or script
    /// asking for each of many entities costs each entity's contacts, not the world's.
    pub fn contacts_of(&self, entity: Entity) -> impl Iterator<Item = Contact> + '_ {
        (self.physics_contacts()).flat_map(move |contacts| contacts.touching_of(entity))
    }

    /// The [`contact_events`](Self::contact_events) of `entity`, in their order, found like
    /// [`contacts_of`](Self::contacts_of) finds its contacts.
    ///
    /// An entity gone since the step is in the events of its contacts stopping.
    pub fn contact_events_of(&self, entity: Entity) -> impl Iterator<Item = ContactEvent> + '_ {
        (self.physics_contacts()).flat_map(move |contacts| contacts.events_of(entity))
    }

    /// 2D's contacts, then 3D's, for the physics resources the world has.
    fn physics_contacts(&self) -> impl Iterator<Item = &Contacts> {
        let two = self
            .resource::<Physics2D>()
            .map(|physics| &physics.contacts);
        let three = self
            .resource::<Physics3D>()
            .map(|physics| &physics.contacts);
        two.into_iter().chain(three)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A step's pairs are kept once each, sorted by ID, and each started or stopped in that order.
    /// The pairs come in any order, repeated, and with an entity paired with itself or gone.
    #[test]
    fn contacts_are_sorted_and_events_follow_them() {
        let mut world = World::seeded(4);
        let [a, b, c] = [(); 3].map(|()| world.spawn(()));
        let gone = world.spawn(());
        world.despawn(gone).expect("alive");
        let id = |entity| world.id(entity).expect("alive").get();
        let mut contacts = Contacts::default();
        contacts.take(
            &world,
            [
                (b, a, false),
                (a, b, false),
                (c, a, true),
                (a, a, false),
                (gone, a, false),
            ]
            .into_iter(),
        );
        let ordered = |x: Entity, y: Entity| if id(x) < id(y) { [x, y] } else { [y, x] };
        let mut want = vec![
            Contact {
                entities: ordered(a, b),
                sensor: false,
            },
            Contact {
                entities: ordered(a, c),
                sensor: true,
            },
        ];
        want.sort_by_key(|contact| (contact.entities.map(id), contact.sensor));
        assert_eq!(contacts.touching().collect::<Vec<_>>(), want);
        let started: Vec<_> = contacts.events().map(|event| event.started).collect();
        assert_eq!(started, [true, true]);
        // a and c apart, b and c touching.
        contacts.take(&world, [(c, b, false), (a, b, false)].into_iter());
        let events: Vec<_> = contacts.events().collect();
        let mut want = vec![
            ContactEvent {
                contact: Contact {
                    entities: ordered(a, c),
                    sensor: true,
                },
                started: false,
            },
            ContactEvent {
                contact: Contact {
                    entities: ordered(b, c),
                    sensor: false,
                },
                started: true,
            },
        ];
        want.sort_by_key(|event| (event.contact.entities.map(id), event.contact.sensor));
        assert_eq!(events, want);
        assert_eq!(want[0].contact.other(a), Some(c));
        assert_eq!(want[0].contact.other(b), None);
        // Saved and loaded.
        let loaded = Contacts::load(contacts.save(), &world);
        assert!(loaded.touching().eq(contacts.touching()));
        assert!(loaded.events().eq(contacts.events()));
        for contacts in [&contacts, &loaded, &contacts.clone()] {
            for entity in [a, b, c, gone] {
                let touching = contacts
                    .touching()
                    .filter(|contact| contact.other(entity).is_some());
                assert!(contacts.touching_of(entity).eq(touching));
                let events =
                    (contacts.events()).filter(|event| event.contact.other(entity).is_some());
                assert!(contacts.events_of(entity).eq(events));
            }
        }
    }

    /// An entity's contacts and events, found by binary search, are those a look at every pair
    /// finds, in the same order: by the other's ID, then the sensor flag.
    #[test]
    fn an_entity_s_contacts_are_found_in_the_order_of_all_contacts() {
        let mut world = World::seeded(9);
        let entities: Vec<Entity> = (0..12).map(|_| world.spawn(())).collect();
        let mut contacts = Contacts::default();
        for step in 0..4_usize {
            let found = (0..entities.len()).flat_map(|i| {
                let entities = &entities;
                (0..entities.len()).filter_map(move |j| {
                    let touches = (i * 7 + j * 3 + step) % 5 == 0 && i != j;
                    touches.then(|| (entities[i], entities[j], (i + j + step) % 3 == 0))
                })
            });
            contacts.take(&world, found);
            for &entity in &entities {
                let touching = contacts
                    .touching()
                    .filter(|contact| contact.other(entity).is_some());
                let of: Vec<Contact> = contacts.touching_of(entity).collect();
                assert_eq!(of, touching.collect::<Vec<_>>(), "step {step}");
                let events =
                    (contacts.events()).filter(|event| event.contact.other(entity).is_some());
                let of: Vec<ContactEvent> = contacts.events_of(entity).collect();
                assert_eq!(of, events.collect::<Vec<_>>(), "step {step}");
            }
        }
        assert!(contacts.touching().next().is_some(), "some touch");
    }
}
