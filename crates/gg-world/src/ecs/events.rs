//! Events sent to entities, which scripts' `received` hook gets the tick after ([`Events`]).
//!
//! Events are a saved resource, so rollback, snapshots and lockstep joiners keep them, those sent
//! with a delay too. The hash reads them only through what scripts make of them.

use std::mem;
use std::time::Duration;

use gg_core::{Error, Result};

use super::measure::value_bytes;
use super::{Entity, Saved, World};
use crate::Tick;
use crate::codes;
use crate::reflect::text::{self, Text};
use crate::reflect::{Ident, Reflect, Value};

/// The events sent this tick, and those sent the tick before, which scripts receive in this one.
///
/// A tick's start (`World::take_player_input`) turns this tick's into the tick before's, so each is
/// received in one tick: the one after its send. Events sent between ticks are received in the next
/// tick.
///
/// An event sent with a delay waits in `waiting`, with the turns left until it's received. The
/// turn it's due puts it after that tick's other events, in the order the waiting ones were sent.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct Events {
    sending: Vec<Sent>,
    received: Vec<Sent>,
    /// In the order sent. Each count is at least 1.
    waiting: Vec<(u32, Sent)>,
    /// What the events held measure together, for the world's measure.
    bytes: u64,
}

/// Bytes an event measures beside its name's text and its values: where it's sent, and its place
/// in its list.
#[doc(hidden)]
pub const SENT_BYTES: u64 = 96;

#[derive(Clone, Debug, PartialEq)]
struct Sent {
    to: Entity,
    name: String,
    /// A struct's fields, or else any other value.
    event: Value,
    /// What it measures: [`SENT_BYTES`], its name's bytes and its values'.
    bytes: u64,
}

impl Sent {
    fn new(to: Entity, name: String, event: Value) -> Self {
        let bytes = SENT_BYTES + name.len() as u64 + value_bytes(&event);
        Self {
            to,
            name,
            event,
            bytes,
        }
    }
}

impl Events {
    /// What the events held measure together, as the world's measure counts them.
    pub(super) fn bytes(&self) -> u64 {
        self.bytes
    }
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

    /// Sends `entity` the event `name` like [`send`](Self::send), received in the tick `after`
    /// from now.
    ///
    /// `after` is rounded to the nearest tick ([`Tick::DT`]), at least the next one. The tick that
    /// receives it gives it after the events sent to it without a delay. The world keeps it while
    /// it waits, so snapshots, rollback and lockstep joiners keep it. It's received only if the
    /// entity is then alive and has the script's component.
    ///
    /// # Errors
    ///
    /// - `ecs.no_entity` if `entity` isn't alive.
    pub fn send_after(
        &mut self,
        entity: Entity,
        name: &str,
        event: &impl Reflect,
        after: Duration,
    ) -> Result<()> {
        let event = match event.to_value() {
            Value::Struct(fields) => Value::Struct(fields),
            other => Value::Struct(vec![(Ident::Borrowed("value"), other)]),
        };
        self.send_value_after(entity, name, event, after.as_secs_f64())
    }

    /// Sends `entity` the event `name` with `event`, a struct's value. Fails like [`Self::send`].
    #[doc(hidden)]
    pub fn send_value(&mut self, entity: Entity, name: &str, event: Value) -> Result<()> {
        self.send_value_after(entity, name, event, 0.0)
    }

    /// Like [`send_value`](Self::send_value), received `after` seconds from now, rounded like
    /// [`send_after`](Self::send_after) rounds it.
    #[doc(hidden)]
    pub fn send_value_after(
        &mut self,
        entity: Entity,
        name: &str,
        event: Value,
        after: f64,
    ) -> Result<()> {
        if !self.contains(entity) {
            let message = format!(
                "can't send `{}` to an entity that isn't in the world",
                crate::reflect::shown(name)
            );
            return Err(Error::new(codes::ECS_NO_ENTITY, message));
        }
        if self.resource::<Events>().is_none() {
            self.insert_resource(Events::default());
        }
        let events = self.resource_mut::<Events>().expect("inserted");
        let sent = Sent::new(entity, name.to_owned(), event);
        events.bytes = events.bytes.saturating_add(sent.bytes);
        match ticks_in(after) {
            0 | 1 => events.sending.push(sent),
            ticks => events.waiting.push((ticks, sent)),
        }
        Ok(())
    }

    /// Event `at` of those scripts receive in this tick, in the order they were sent: its entity,
    /// name and values. None past the last.
    ///
    /// Events sent in this tick don't change them, so a pass reads them by place.
    #[doc(hidden)]
    pub fn received_event(&self, at: usize) -> Option<(Entity, &str, &Value)> {
        let sent = self.resource::<Events>()?.received.get(at)?;
        Some((sent.to, &sent.name, &sent.event))
    }

    /// How many events scripts receive in this tick ([`received_event`](Self::received_event)).
    #[doc(hidden)]
    pub fn received_events(&self) -> usize {
        self.resource::<Events>()
            .map_or(0, |events| events.received.len())
    }

    /// Forgets every event, as a clear despawns every entity they're sent to.
    pub(super) fn forget_events(&mut self) {
        if let Some(events) = self.resource_mut::<Events>() {
            events.sending.clear();
            events.received.clear();
            events.waiting.clear();
            events.bytes = 0;
        }
    }
}

/// Turns the events sent since the last tick began into the ones scripts receive, as a tick
/// begins. Allocates nothing once the world has held as many.
pub(super) fn turn_events(world: &mut World) {
    if let Some(events) = world.resource_mut::<Events>() {
        let received: u64 = events.received.iter().map(|sent| sent.bytes).sum();
        events.bytes = events.bytes.saturating_sub(received);
        events.received.clear();
        mem::swap(&mut events.received, &mut events.sending);
        // Kept in the order sent, by moving down those still waiting.
        let mut kept = 0;
        for at in 0..events.waiting.len() {
            if events.waiting[at].0 == 1 {
                let (_, sent) = &mut events.waiting[at];
                let sent = Sent {
                    to: sent.to,
                    name: mem::take(&mut sent.name),
                    event: mem::replace(&mut sent.event, Value::Bool(false)),
                    bytes: sent.bytes,
                };
                events.received.push(sent);
            } else {
                events.waiting[at].0 -= 1;
                events.waiting.swap(kept, at);
                kept += 1;
            }
        }
        events.waiting.truncate(kept);
    }
}

/// The turns of [`World::turn_events`](crate::WorldInternal::turn_events) until a delay of
/// `seconds` passes: rounded to the nearest tick, at least 1, at most `u32::MAX`. Not a number is 1.
fn ticks_in(seconds: f64) -> u32 {
    let ticks = (seconds / Tick::DT.as_secs_f64()).round();
    if ticks >= f64::from(u32::MAX) {
        u32::MAX
    } else if ticks >= 1.0 {
        ticks as u32
    } else {
        1
    }
}

impl Saved for Events {
    const NAME: &'static str = "events";

    fn prediction_digest(&self, _: &World) -> Option<u64> {
        (self.sending.is_empty() && self.received.is_empty() && self.waiting.is_empty())
            .then_some(0)
    }

    /// Writes `(sending: [..], received: [..], waiting: [..])`, each event as `(to, name, event)`,
    /// and a waiting one with its `ticks` left. An entity is its ID, or `Dead`, like a recording
    /// writes it. `waiting` is left out when empty, as files from before delays hold it.
    fn save(&self, world: &World) -> Result<String> {
        let one = |sent: &Sent| {
            vec![
                (Ident::Borrowed("to"), Value::Entity(sent.to)),
                (Ident::Borrowed("name"), Value::String(sent.name.clone())),
                (Ident::Borrowed("event"), sent.event.clone()),
            ]
        };
        let list =
            |sent: &[Sent]| Value::List(sent.iter().map(|sent| Value::Struct(one(sent))).collect());
        let mut fields = vec![
            (Ident::Borrowed("sending"), list(&self.sending)),
            (Ident::Borrowed("received"), list(&self.received)),
        ];
        if !self.waiting.is_empty() {
            let waiting = self.waiting.iter().map(|(ticks, sent)| {
                let mut fields = one(sent);
                fields.push((Ident::Borrowed("ticks"), Value::UInt(u64::from(*ticks))));
                Value::Struct(fields)
            });
            fields.push((Ident::Borrowed("waiting"), Value::List(waiting.collect())));
        }
        let value = Value::Struct(fields);
        let mut out = String::new();
        text::write(&mut out, &value, world);
        Ok(out)
    }

    fn load(line: &str, world: &World) -> Result<Self> {
        let bad = |what: &str| {
            let message = format!("`{line}` isn't the events sent: {what}");
            Error::new(codes::SNAPSHOT_BAD, message)
        };
        let value = Text::parse(line, 1)
            .map_err(|error| bad(&format!("{error:#}")))?
            .value(world);
        let one = |sent: &Value| {
            let (Some(&Value::Entity(to)), Some(Value::String(name)), Some(event)) =
                (field(sent, "to"), field(sent, "name"), field(sent, "event"))
            else {
                return Err(bad("an event without its entity, name and values"));
            };
            Ok(Sent::new(to, name.clone(), event.clone()))
        };
        let list = |name: &str| -> Result<Vec<Sent>> {
            let Some(Value::List(sent)) = field(&value, name) else {
                return Err(bad(&format!("no list `{name}`")));
            };
            sent.iter().map(one).collect()
        };
        let waiting = match field(&value, "waiting") {
            None => Vec::new(),
            Some(Value::List(waiting)) => {
                let waiting = waiting.iter().map(|sent| {
                    let ticks = match field(sent, "ticks") {
                        Some(&Value::UInt(ticks)) => u32::try_from(ticks).ok(),
                        Some(&Value::Int(ticks)) => u32::try_from(ticks).ok(),
                        _ => None,
                    };
                    let ticks = ticks.filter(|&ticks| ticks >= 1);
                    let ticks = ticks.ok_or_else(|| bad("a waiting event without its ticks"))?;
                    Ok((ticks, one(sent)?))
                });
                waiting.collect::<Result<_>>()?
            }
            Some(_) => return Err(bad("`waiting` isn't a list")),
        };
        let (sending, received) = (list("sending")?, list("received")?);
        let held = sending.iter().chain(&received);
        let bytes = held
            .chain(waiting.iter().map(|(_, sent)| sent))
            .map(|sent| sent.bytes);
        Ok(Self {
            bytes: bytes.fold(0, u64::saturating_add),
            sending,
            received,
            waiting,
        })
    }
}

/// Field `name` of `value`, a struct's.
#[doc(hidden)]
pub fn field<'v>(value: &'v Value, name: &str) -> Option<&'v Value> {
    let Value::Struct(fields) = value else {
        return None;
    };
    let mut fields = fields.iter();
    fields
        .find(|(field, _)| field == name)
        .map(|(_, value)| value)
}
