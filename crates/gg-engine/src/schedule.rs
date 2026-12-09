//! Schedules: entities that walk to places at times of day, by weekday and season, as the folk of
//! farming and village games do.

use std::cmp::Ordering;
use std::mem;

use gg_core::math::{Quat, Vec2, Vec3};
use tracing::warn;

use crate::codes;
use crate::{
    Clock, Component, Entity, EntityId, Flipbook, Name, NavAgent, Reflect, Transform, World,
    WorldClock,
};

#[cfg(test)]
mod tests;

/// Where its entity goes at times of the world's [`Clock`]: a list of entries, each a time of day
/// and a place, which the entity's [`NavAgent`] walks to.
///
/// - **Picking.** Today's entries are those whose `weekdays` and `seasons` hold today. Of them,
///   only the most specific kind counts, so a Saturday's entries replace the everyday ones for the
///   whole day. An entry kept to both weekdays and seasons outranks one kept to weekdays, which
///   outranks one kept to seasons, which outranks one for any day. The entry followed is the
///   latest of those that has begun, the first listed of equal times. Before today's first, it's
///   the last of yesterday's.
/// - **Walking.** As the entry followed changes, [`step_navigation`](crate::step_navigation) sets
///   the agent's destination to its place, so the entity walks there on paths round walls. An
///   entry that changes while it walks turns it to the new place. So does a jump of the clock. An
///   entity loaded mid-day picks the entry that holds then, and walks to it.
/// - **Arriving.** The tick its agent arrives, the entity turns and plays as the entry says, and
///   its scripts receive the event `Arrived` ([`ScheduleArrived`]'s fields) at the next tick.
/// - **Failing.** A place no path reaches from where the entity stands, or a name no entity has,
///   warns once (`schedule.unreachable`, `schedule.no_place`). The entity then stays put until the
///   next entry.
/// - **Order.** Schedules step by entity ID, so events and warnings come alike in every run.
///
/// It needs a [`NavAgent`] on its entity and a [`Clock`] in the world; without either it does
/// nothing. The agent's
/// destination is the schedule's to set while an entry holds. `entry`, `arrived` and `unreachable`
/// are the steps' state, kept by snapshots, rewinds and peers.
#[derive(Clone, Debug, Default, PartialEq, Component)]
pub struct Schedule {
    /// The entries, in any order.
    pub entries: Vec<ScheduleEntry>,
    /// The index in `entries` of the entry followed since the last step, or `None` before the
    /// first step or while none holds.
    pub entry: Option<u32>,
    /// Whether the entity arrived at the entry's place.
    pub arrived: bool,
    /// Whether the entry's place wasn't found or reached, so the entity stays put.
    pub unreachable: bool,
}

/// One of a [`Schedule`]'s entries: a time of day, a place, which days it holds on, and what the
/// entity does on arriving.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct ScheduleEntry {
    /// The hour it begins, from midnight: 8.5 is half past eight.
    #[reflect(min = 0.0)]
    pub at: f32,
    /// Where the entity goes.
    pub place: Spot,
    /// The weekdays it holds on, by the clock's names. Empty holds on any.
    pub weekdays: Vec<String>,
    /// The seasons it holds in, by the clock's names. Empty holds in any.
    pub seasons: Vec<String>,
    /// The way the entity faces on arriving, in radians counterclockwise from +X about Z. `None`
    /// keeps its rotation.
    pub face: Option<f32>,
    /// The cells its [`Flipbook`] plays from the start on arriving. `None` keeps them.
    pub clip: Option<ScheduleClip>,
}

/// A place a [`ScheduleEntry`] sends its entity to.
#[derive(Clone, Debug, PartialEq, Reflect)]
pub enum Spot {
    /// A point in the XY plane.
    Point(Vec2),
    /// Where the entity of this [`Name`] stands as the entry begins, of several the least ID's.
    Named(String),
}

impl Default for Spot {
    fn default() -> Self {
        Self::Point(Vec2::ZERO)
    }
}

/// The cells a [`Flipbook`] plays: `frames` from `first`, as its fields of those names say.
#[derive(Clone, Copy, Debug, PartialEq, Reflect)]
pub struct ScheduleClip {
    /// The first cell, counted row by row from the top left.
    pub first: u32,
    /// Cells played from `first` on.
    #[reflect(min = 1, default = 1)]
    pub frames: u32,
}

impl Default for ScheduleClip {
    fn default() -> Self {
        Self {
            first: 0,
            frames: 1,
        }
    }
}

/// The event a [`Schedule`]'s entity receives on arriving at an entry's place, named `Arrived`.
#[derive(Clone, Debug, Default, PartialEq, Reflect)]
pub struct ScheduleArrived {
    /// The entry's hour, its [`ScheduleEntry::at`].
    pub hour: f32,
    /// The name of the entity it went to, or "" for a point.
    pub place: String,
    /// The point it went to, z 0.
    pub at: Vec3,
}

impl ScheduleEntry {
    /// An entry sending its entity to `place` at `at` hours, on any day.
    pub fn new(at: f32, place: Spot) -> Self {
        Self {
            at,
            place,
            ..Self::default()
        }
    }

    /// This entry, held only on `weekdays`.
    #[must_use]
    pub fn on(self, weekdays: &[&str]) -> Self {
        let weekdays = weekdays.iter().map(|&day| day.to_owned()).collect();
        Self { weekdays, ..self }
    }

    /// This entry, held only in `seasons`.
    #[must_use]
    pub fn in_seasons(self, seasons: &[&str]) -> Self {
        let seasons = seasons.iter().map(|&season| season.to_owned()).collect();
        Self { seasons, ..self }
    }

    /// How specific it is on a day of `weekday` and `season`, or `None` if it doesn't hold then.
    fn rank(&self, weekday: &str, season: &str) -> Option<u8> {
        let holds =
            |kept: &[String], today: &str| kept.is_empty() || kept.iter().any(|it| it == today);
        if !(holds(&self.weekdays, weekday) && holds(&self.seasons, season)) {
            return None;
        }
        Some(2 * u8::from(!self.weekdays.is_empty()) + u8::from(!self.seasons.is_empty()))
    }
}

impl Spot {
    /// The name of the entity it names, or "" for a point.
    fn name(&self) -> &str {
        match self {
            Self::Point(_) => "",
            Self::Named(name) => name,
        }
    }
}

impl Schedule {
    /// The index of the entry that holds at `clock`'s time, as [`Schedule`]'s picking says.
    pub fn current(&self, clock: &Clock) -> Option<usize> {
        let today = latest(
            &self.entries,
            (clock.weekday(), clock.season()),
            Some(clock.minute),
        );
        today.or_else(|| latest(&self.entries, clock.yesterday(), None))
    }
}

/// The latest of `entries` begun by minute `until` (all, for `None`) on a day of `weekday` and
/// `season`, of the most specific kind that holds then. The first listed of equal times.
fn latest(
    entries: &[ScheduleEntry],
    (weekday, season): (&str, &str),
    until: Option<f64>,
) -> Option<usize> {
    let top = entries
        .iter()
        .filter_map(|entry| entry.rank(weekday, season))
        .max()?;
    let mut best: Option<(usize, f64)> = None;
    for (index, entry) in entries.iter().enumerate() {
        if entry.rank(weekday, season) != Some(top) {
            continue;
        }
        let minute = f64::from(entry.at) * 60.0;
        // Compared this way, an hour that isn't a number never begins.
        let begun = until.map_or(minute.is_finite(), |until| {
            matches!(
                minute.partial_cmp(&until),
                Some(Ordering::Less | Ordering::Equal)
            )
        });
        if begun && best.is_none_or(|(_, was)| minute > was) {
            best = Some((index, minute));
        }
    }
    best.map(|(index, _)| index)
}

/// Where a changed entry sends its entity.
#[derive(Clone, Copy)]
enum To {
    /// No entry holds: it stays where it is.
    Stay,
    /// A point in the XY plane, z 0.
    At(Vec3),
    /// A name no entity has.
    Missing,
}

/// What [`plan`] and [`arrive`] work in. Nothing carries over, so a copy makes it anew, and it
/// allocates nothing once grown.
#[derive(Default)]
struct Scheduling {
    /// The scheduled entities with agents, by ID.
    order: Vec<(EntityId, Entity)>,
    /// The entities whose entries changed this tick, the entry, and where it sends them.
    changes: Vec<(Entity, Option<u32>, To)>,
}

impl Clone for Scheduling {
    fn clone(&self) -> Self {
        Self::default()
    }
}

/// Picks each [`Schedule`]'s entry at the world's clock, and sends its agent to the place of an
/// entry that changed. Runs before agents step.
pub(crate) fn plan(world: &mut World) {
    if world.query::<&Schedule>().next().is_none() {
        if let Some(kept) = world.resource_mut::<Scheduling>() {
            kept.order.clear();
        }
        return;
    }
    let _zone = gg_core::zone!();
    let mut scheduling = world
        .resource_mut::<Scheduling>()
        .map_or_else(Scheduling::default, mem::take);
    let Scheduling { order, changes } = &mut scheduling;
    order.clear();
    changes.clear();
    for (entity, _, _) in world.query::<(Entity, &Schedule, &NavAgent)>() {
        order.push((
            world.id(entity).expect("a query's entities are alive"),
            entity,
        ));
    }
    order.sort_unstable_by_key(|&(id, _)| id);
    if let Some(clock) = world.clock() {
        for &(_, entity) in order.iter() {
            let schedule = world.get::<Schedule>(entity).expect("found with one");
            let entry = schedule
                .current(clock)
                .and_then(|at| u32::try_from(at).ok());
            if entry == schedule.entry {
                continue;
            }
            let to = match entry.map(|at| &schedule.entries[at as usize].place) {
                None => To::Stay,
                Some(Spot::Point(at)) => To::At(at.extend(0.0)),
                Some(Spot::Named(name)) => named(world, name).map_or(To::Missing, To::At),
            };
            changes.push((entity, entry, to));
        }
    }
    for &(entity, entry, to) in changes.iter() {
        let schedule = world.get_mut::<Schedule>(entity).expect("found with one");
        schedule.entry = entry;
        schedule.arrived = false;
        schedule.unreachable = matches!(to, To::Missing);
        if let (To::Missing, Some(at)) = (to, entry) {
            let place = schedule.entries[at as usize].place.name().to_owned();
            let id = world.id(entity).expect("alive");
            warn!(
                code = codes::SCHEDULE_NO_PLACE.as_str(),
                entity = %id,
                place,
                "Entity {id}'s Schedule sends it to `{place}`, but no entity has that name: it \
                 stays put until its next entry"
            );
        }
        let agent = world.get_mut::<NavAgent>(entity).expect("found with one");
        agent.destination = match to {
            To::At(at) => Some(at),
            To::Stay | To::Missing => None,
        };
    }
    put(world, scheduling);
}

/// Where the entity named `name` stands, in the XY plane, of several the least ID's.
fn named(world: &World, name: &str) -> Option<Vec3> {
    let mut found: Option<(EntityId, Entity)> = None;
    for (entity, named) in world.query::<(Entity, &Name)>() {
        if named.0 != name {
            continue;
        }
        let id = world.id(entity).expect("a query's entities are alive");
        if found.is_none_or(|(was, _)| id < was) {
            found = Some((id, entity));
        }
    }
    let placed = world.global_transform(found?.1).ok()?;
    Some(placed.matrix.translation.as_vec3().truncate().extend(0.0))
}

/// Gives `world` back the workspace [`plan`] took.
fn put(world: &mut World, scheduling: Scheduling) {
    match world.resource_mut::<Scheduling>() {
        Some(kept) => *kept = scheduling,
        None => drop(world.insert_resource(scheduling)),
    }
}

/// Marks each [`Schedule`] whose agent arrived this tick, turning and playing it as its entry says
/// and sending it `Arrived`, and stops each whose agent found no path. Runs after agents step,
/// over the entities [`plan`] found.
pub(crate) fn arrive(world: &mut World) {
    let Some(scheduling) = world.resource_mut::<Scheduling>().map(mem::take) else {
        return;
    };
    for &(id, entity) in &scheduling.order {
        let (Some(schedule), Some(agent)) =
            (world.get::<Schedule>(entity), world.get::<NavAgent>(entity))
        else {
            continue;
        };
        let Some(index) = schedule
            .entry
            .filter(|_| !schedule.arrived && !schedule.unreachable)
        else {
            continue;
        };
        let Some(to) = agent.destination else {
            continue;
        };
        // Past the entries only where they changed without a clock to pick by.
        let Some(entry) = schedule.entries.get(index as usize) else {
            continue;
        };
        if agent.arrived {
            let (face, clip) = (entry.face, entry.clip);
            let arrived = ScheduleArrived {
                hour: entry.at,
                place: entry.place.name().to_owned(),
                at: to,
            };
            world.get_mut::<Schedule>(entity).expect("found").arrived = true;
            if let (Some(face), Some(transform)) = (face, world.get_mut::<Transform>(entity)) {
                transform.rotation = Quat::from_rotation_z(face);
            }
            if let (Some(clip), Some(flipbook)) = (clip, world.get_mut::<Flipbook>(entity)) {
                flipbook.first = clip.first;
                flipbook.frames = clip.frames;
                flipbook.time = 0.0;
                flipbook.delay = 0.0;
            }
            world.send(entity, "Arrived", &arrived).expect("alive");
        } else if agent.corners.is_empty() && !agent.flow {
            // Planned this tick, and no path joins where it stands to the place.
            let place = entry.place.name().to_owned();
            warn!(
                code = codes::SCHEDULE_UNREACHABLE.as_str(),
                entity = %id,
                place,
                "Entity {id}'s Schedule sends it to {to}, which no path reaches from where it \
                 stands: it stays put until its next entry"
            );
            world
                .get_mut::<Schedule>(entity)
                .expect("found")
                .unreachable = true;
            world
                .get_mut::<NavAgent>(entity)
                .expect("found")
                .destination = None;
        }
    }
    put(world, scheduling);
}
