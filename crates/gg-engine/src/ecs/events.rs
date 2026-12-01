//! Events sent to entities, which scripts' `received` hook gets the tick after ([`Events`]).
//!
//! Events are a saved resource, so rollback, snapshots and lockstep joiners keep them. The hash
//! reads them only through what scripts make of them.

use std::mem;

use gg_core::{Error, Result};

use super::{Entity, Saved, World};
use crate::recording::text::{self, Text};
use crate::reflect::{Ident, Reflect, Value};

/// The events sent this tick, and those sent the tick before, which scripts receive in this one.
///
/// A tick's start ([`World::take_player_input`]) turns this tick's into the tick before's, so each
/// is received in one tick: the one after its send. Events sent between ticks are received in the
/// next tick.
#[derive(Clone, Default)]
pub(crate) struct Events {
    sending: Vec<Sent>,
    received: Vec<Sent>,
}

#[derive(Clone, Debug, PartialEq)]
struct Sent {
    to: Entity,
    name: String,
    /// A struct's fields, or else any other value.
    event: Value,
}

impl World {
    /// Sends `entity` the event `name`, with `event`'s values.
    ///
    /// In the next tick, each script whose component the entity has then receives it in its
    /// `received` hook (docs/LUAU.md). Its table holds a struct's fields by name; any other value is
    /// its `value`. Rust code sends events only in a tick, like any change to the simulation.
    ///
    /// # Errors
    ///
    /// - `ecs.no_entity` if `entity` isn't alive.
    pub fn send(&mut self, entity: Entity, name: &str, event: &impl Reflect) -> Result<()> {
        let event = match event.to_value() {
            Value::Struct(fields) => Value::Struct(fields),
            other => Value::Struct(vec![(Ident::Borrowed("value"), other)]),
        };
        self.send_value(entity, name, event)
    }

    /// Sends `entity` the event `name` with `event`, a struct's value. Fails like [`Self::send`].
    pub(crate) fn send_value(&mut self, entity: Entity, name: &str, event: Value) -> Result<()> {
        if !self.contains(entity) {
            let message = format!("can't send `{name}` to an entity that isn't in the world");
            return Err(Error::new("ecs.no_entity", message));
        }
        if self.resource::<Events>().is_none() {
            self.insert_resource(Events::default());
        }
        let events = self.resource_mut::<Events>().expect("inserted");
        events.sending.push(Sent {
            to: entity,
            name: name.to_owned(),
            event,
        });
        Ok(())
    }

    /// Event `at` of those scripts receive in this tick, in the order they were sent: its entity,
    /// name and values. None past the last.
    ///
    /// Events sent in this tick don't change them, so a pass reads them by place.
    pub(crate) fn received_event(&self, at: usize) -> Option<(Entity, &str, &Value)> {
        let sent = self.resource::<Events>()?.received.get(at)?;
        Some((sent.to, &sent.name, &sent.event))
    }

    /// Turns the events sent since the last tick began into the ones scripts receive, as a tick
    /// begins. Allocates nothing once the world has held as many.
    pub(crate) fn turn_events(&mut self) {
        if let Some(events) = self.resource_mut::<Events>() {
            events.received.clear();
            mem::swap(&mut events.received, &mut events.sending);
        }
    }

    /// Forgets every event, as a clear despawns every entity they're sent to.
    pub(super) fn forget_events(&mut self) {
        if let Some(events) = self.resource_mut::<Events>() {
            events.sending.clear();
            events.received.clear();
        }
    }
}

impl Saved for Events {
    const NAME: &'static str = "events";

    /// Writes `(sending: [..], received: [..])`, each event as `(to, name, event)`. An entity is its
    /// ID, or `Dead`, like a recording writes it.
    fn save(&self, world: &World) -> Result<String> {
        let list = |sent: &[Sent]| {
            let sent = sent.iter().map(|sent| {
                Value::Struct(vec![
                    (Ident::Borrowed("to"), Value::Entity(sent.to)),
                    (Ident::Borrowed("name"), Value::String(sent.name.clone())),
                    (Ident::Borrowed("event"), sent.event.clone()),
                ])
            });
            Value::List(sent.collect())
        };
        let value = Value::Struct(vec![
            (Ident::Borrowed("sending"), list(&self.sending)),
            (Ident::Borrowed("received"), list(&self.received)),
        ]);
        let mut out = String::new();
        text::write(&mut out, &value, world);
        Ok(out)
    }

    fn load(line: &str, world: &World) -> Result<Self> {
        let bad = |what: &str| {
            let message = format!("`{line}` isn't the events sent: {what}");
            Error::new("snapshot.bad", message)
        };
        let value = Text::parse(line, 1)
            .map_err(|error| bad(&format!("{error:#}")))?
            .value(world);
        let list = |name: &str| -> Result<Vec<Sent>> {
            let Some(Value::List(sent)) = field(&value, name) else {
                return Err(bad(&format!("no list `{name}`")));
            };
            let sent = sent.iter().map(|sent| {
                let (Some(&Value::Entity(to)), Some(Value::String(name)), Some(event)) =
                    (field(sent, "to"), field(sent, "name"), field(sent, "event"))
                else {
                    return Err(bad("an event without its entity, name and values"));
                };
                let (to, name, event) = (to, name.clone(), event.clone());
                Ok(Sent { to, name, event })
            });
            sent.collect()
        };
        Ok(Self {
            sending: list("sending")?,
            received: list("received")?,
        })
    }
}

/// Field `name` of `value`, a struct's.
fn field<'v>(value: &'v Value, name: &str) -> Option<&'v Value> {
    let Value::Struct(fields) = value else {
        return None;
    };
    let mut fields = fields.iter();
    fields
        .find(|(field, _)| field == name)
        .map(|(_, value)| value)
}
