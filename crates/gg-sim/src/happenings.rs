//! What a factory and a colony did in a tick, which scripts' hooks hear in the next
//! ([`Happenings`]): crafts finished, items arrived and jobs done.
//!
//! They're a saved resource, as events are, so rollback, snapshots and lockstep joiners keep them.
//! A world records them only once a script with such a hook has run in it, so a world without one
//! pays nothing.

use gg_core::{Error, Result};

use crate::ecs::{Hooks, Saved, field};
use crate::reflect::text::{self, Text};
use crate::reflect::{Ident, Value};
use crate::sealed::Sealed;
use crate::{Entity, World};

/// One thing that happened, which a script hook hears.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Happening {
    /// A [`Machine`](crate::Machine) finished a craft: `crafted(machine)`.
    Crafted { machine: Entity },
    /// An item of `kind` came to rest at a [`Belt`](crate::Belt)'s front: `arrived(line, kind)`.
    Arrived { line: Entity, kind: u32 },
    /// A worker did a [`Job`](crate::Job): `job_done(job, worker)`.
    JobDone { job: Entity, worker: Entity },
}

impl Happening {
    /// The entity whose scripts hear it.
    pub fn entity(self) -> Entity {
        match self {
            Self::Crafted { machine } => machine,
            Self::Arrived { line, .. } => line,
            Self::JobDone { job, .. } => job,
        }
    }
}

/// The happenings of this tick, and those of the tick before, which scripts hear in this one.
///
/// A tick's start
/// ([`World::take_player_input`](crate::player_input::WorldInputInternal::take_player_input)) turns
/// this tick's into the tick before's, as it turns events. Each list is in the order things
/// happened: the order of the systems a tick runs, and within one, the order it says, such as
/// machines by ID. So every peer hears alike.
///
/// Both are one list, the tick before's first, so the list's room serves both: a tick's room grows
/// only past the most two ticks have held.
#[derive(Clone, Default)]
#[doc(hidden)]
pub struct Happenings {
    list: Vec<Happening>,
    /// How many of `list`'s first happenings are the tick before's.
    heard: usize,
}

impl Happenings {
    /// The tick before's, which scripts hear in this one.
    fn now(&self) -> &[Happening] {
        &self.list[..self.heard]
    }

    /// This tick's, which scripts hear in the next.
    fn next(&self) -> &[Happening] {
        &self.list[self.heard..]
    }
}

/// What happenings add to [`World`]: recording them, and reading the tick before's.
///
/// It's implemented only for `World`. It's public because scripts and the start of a tick, above
/// the simulation, read and turn the happenings.
#[doc(hidden)]
pub trait WorldHappenings: Sealed {
    /// Records `happening`, if a script that hears such has run in this world. Allocates nothing
    /// once the world has held as many.
    fn happened(&mut self, happening: Happening);

    /// Records happenings from now on, as a script that hears them runs, and has a clear forget
    /// them (`HOOKS`).
    fn listen(&mut self);

    /// Happening `at` of the tick before, which scripts hear in this one. None past the last.
    fn happening(&self, at: usize) -> Option<Happening>;

    /// How many happenings of the tick before scripts hear in this one, which a type that hears
    /// them walks.
    fn happenings(&self) -> usize;

    /// Turns this tick's happenings into the tick before's, as a tick begins.
    fn turn_happenings(&mut self);
}

impl WorldHappenings for World {
    fn happened(&mut self, happening: Happening) {
        if let Some(happenings) = self.resource_mut::<Happenings>() {
            happenings.list.push(happening);
        }
    }

    fn listen(&mut self) {
        if !hears(self) {
            self.insert_resource(Happenings::default());
            self.add_hooks(&HOOKS);
        }
    }

    fn happening(&self, at: usize) -> Option<Happening> {
        self.resource::<Happenings>()?.now().get(at).copied()
    }

    fn happenings(&self) -> usize {
        self.resource::<Happenings>()
            .map_or(0, |happenings| happenings.now().len())
    }

    fn turn_happenings(&mut self) {
        if let Some(happenings) = self.resource_mut::<Happenings>() {
            happenings.list.drain(..happenings.heard);
            happenings.heard = happenings.list.len();
        }
    }
}

/// Whether `world` records happenings: whether a script that hears them has run in it.
pub(crate) fn hears(world: &World) -> bool {
    world.resource::<Happenings>().is_some()
}

/// Renumbers the kinds of the items that arrived, which scripts haven't heard yet.
pub(crate) fn renumber_arrivals(world: &mut World, renumber: impl Fn(&mut u32)) {
    if let Some(happenings) = world.resource_mut::<Happenings>() {
        for happening in &mut happenings.list {
            if let Happening::Arrived { kind, .. } = happening {
                renumber(kind);
            }
        }
    }
}

/// Forgets every happening, as a clear despawns every entity they name ([`Hooks::cleared`]).
fn forget_happenings(world: &mut World) {
    if let Some(happenings) = world.resource_mut::<Happenings>() {
        happenings.list.clear();
        happenings.heard = 0;
    }
}

/// What happenings do beside the ECS: a clear forgets them. A world that records them keeps these,
/// as does one that saves them.
static HOOKS: Hooks = Hooks {
    name: "happenings",
    saved: None,
    tells_of: None,
    rebuild: None,
    refits: None,
    cleared: Some(forget_happenings),
};

impl Saved for Happenings {
    const NAME: &'static str = "happenings";

    fn prediction_digest(&self, _: &World) -> Option<u64> {
        self.list.is_empty().then_some(0)
    }

    /// Writes `(next: [..], now: [..])`, each happening as `(what, entity, other, kind)`: `what` is
    /// `crafted`, `arrived` or `job_done`, `other` a job's worker or else `entity`, and `kind` an
    /// arrival's item or else 0. An entity is its ID, or `Dead`, as a recording writes it.
    fn save(&self, world: &World) -> Result<String> {
        let one = |happening: &Happening| {
            let (what, entity, other, kind) = match *happening {
                Happening::Crafted { machine } => ("crafted", machine, machine, 0),
                Happening::Arrived { line, kind } => ("arrived", line, line, kind),
                Happening::JobDone { job, worker } => ("job_done", job, worker, 0),
            };
            Value::Struct(vec![
                (Ident::Borrowed("what"), Value::String(what.to_owned())),
                (Ident::Borrowed("entity"), Value::Entity(entity)),
                (Ident::Borrowed("other"), Value::Entity(other)),
                (Ident::Borrowed("kind"), Value::UInt(u64::from(kind))),
            ])
        };
        let list = |happenings: &[Happening]| Value::List(happenings.iter().map(one).collect());
        let value = Value::Struct(vec![
            (Ident::Borrowed("next"), list(self.next())),
            (Ident::Borrowed("now"), list(self.now())),
        ]);
        let mut out = String::new();
        text::write(&mut out, &value, world);
        Ok(out)
    }

    fn load(line: &str, world: &World) -> Result<Self> {
        let bad = |what: &str| {
            let message = format!("`{line}` isn't the happenings: {what}");
            Error::new(gg_world::codes::SNAPSHOT_BAD, message)
        };
        let value = Text::parse(line, 1)
            .map_err(|error| bad(&format!("{error:#}")))?
            .value(world);
        let one = |happening: &Value| {
            let kind = match field(happening, "kind") {
                Some(&Value::UInt(kind)) => u32::try_from(kind).ok(),
                Some(&Value::Int(kind)) => u32::try_from(kind).ok(),
                _ => None,
            };
            let read = (
                field(happening, "what"),
                field(happening, "entity"),
                field(happening, "other"),
                kind,
            );
            let (
                Some(Value::String(what)),
                Some(&Value::Entity(entity)),
                Some(&Value::Entity(other)),
                Some(kind),
            ) = read
            else {
                return Err(bad("a happening without its kind, entities and item"));
            };
            match what.as_str() {
                "crafted" => Ok(Happening::Crafted { machine: entity }),
                "arrived" => Ok(Happening::Arrived { line: entity, kind }),
                "job_done" => Ok(Happening::JobDone {
                    job: entity,
                    worker: other,
                }),
                _ => Err(bad(&format!("`{what}` isn't a happening"))),
            }
        };
        let list_of = |name: &str| -> Result<Vec<Happening>> {
            let Some(Value::List(happenings)) = field(&value, name) else {
                return Err(bad(&format!("no list `{name}`")));
            };
            happenings.iter().map(one).collect()
        };
        let mut list = list_of("now")?;
        let heard = list.len();
        list.extend(list_of("next")?);
        Ok(Self { list, heard })
    }

    fn hooks() -> Option<&'static Hooks> {
        Some(&HOOKS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Happenings are heard in the tick after, and a snapshot's line keeps both ticks' alike.
    #[test]
    fn happenings_turn_with_the_tick_and_save_whole() {
        let mut world = World::default();
        let (a, b) = (world.spawn(()), world.spawn(()));
        world.happened(Happening::Crafted { machine: a });
        assert!(
            !hears(&world),
            "a world records nothing until a script hears"
        );
        world.listen();
        world.happened(Happening::Crafted { machine: a });
        world.happened(Happening::Arrived { line: b, kind: 3 });
        assert_eq!(world.happening(0), None);
        world.turn_happenings();
        world.happened(Happening::JobDone { job: b, worker: a });
        assert_eq!(
            world.happening(1),
            Some(Happening::Arrived { line: b, kind: 3 })
        );
        let happenings = world.resource::<Happenings>().expect("listening");
        let line = happenings.save(&world).expect("saved");
        let loaded = Happenings::load(&line, &world).expect("loaded");
        assert_eq!(
            (loaded.next(), loaded.now()),
            (happenings.next(), happenings.now())
        );
        forget_happenings(&mut world);
        assert_eq!(world.happening(0), None);
    }

    /// A clear forgets the happenings of a world that records them, and of a copy restored from
    /// one, though the copy was taken before the world first heard: the hooks go with the world.
    #[test]
    fn a_clear_forgets_happenings() {
        let mut world = World::default();
        let machine = world.spawn(());
        let mut copy = world.clone();
        world.listen();
        world.happened(Happening::Crafted { machine });
        world.turn_happenings();
        copy.clone_from(&world);
        for world in [&mut world, &mut copy] {
            assert_eq!(world.happenings(), 1);
            world.clear();
            assert_eq!(world.happenings(), 0);
        }
    }
}
