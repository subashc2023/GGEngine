//! The log of the edits applied to a world: what undo and redo step through.

mod batch;
#[cfg(feature = "dev")]
mod history;
#[cfg(feature = "dev")]
pub use history::{RestoredLogs, SavedLogs};

use std::cmp::Ordering;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;
use std::{iter, mem};

use gg_core::{Error, Result};
use tracing::field::display;
use tracing::{debug, warn};

use super::World;
use super::authored::{self, Field, Mark, Reach};
use super::ops::{self, Inverse, Operation};
use crate::WorldInternal;
use crate::codes;
use crate::reflect::Value;
use batch::{Batch, ordinary_set};

/// The most entries done a log keeps.
///
/// Past it, the oldest goes with what it kept, as other editors' undo stacks drop theirs. So a long
/// session's log, and the entities its entries keep, don't grow without bound.
pub(crate) const MOST_DONE: usize = 1_000;

/// The most content bytes of done entries a log retains before dropping the oldest done entries
/// (while always keeping the newest done entry).
pub(crate) const MOST_DONE_BYTES: u64 = 64 << 20;

/// Fixed content-only overhead constants for deterministic log byte accounting.
const ENTRY_HEADER_BYTES: u64 = 128;
const FIELD_MARK_BASE_BYTES: u64 = 48;

/// The edits applied to a world, in order, each with its operations and what undoes them.
///
/// An edit's operations undo and redo together. A gesture's sets (a drag's) merge into one edit.
///
/// Some entries' undo or redo puts entities back: a delete done, or a create undone. Such an entry
/// keeps the entities' typed components, slots and IDs, which no draw gives out meanwhile.
/// It gives each entity back under its handle and ID. It does so until the entry is dropped by:
///
/// - the log's next step after an edit applied after an undo (that edit replaces what was undone,
///   and a refused append to it gives that back);
/// - an undo or redo the world refuses, except those [`undo`](Self::undo) says it's kept for;
/// - an edit applied past the last 1,000 done (drops the oldest done);
/// - [`clear`](Self::clear).
///
/// A log dropped without `clear` leaves those slots unused for good, so whoever keeps a log clears
/// it. A world refuses older entries as another world's once it's restored from a snapshot,
/// [cleared](World::clear), or has its entities [replaced](World::replace_scene) by a scene. A
/// restore leaves the slots kept at snapshot time unused for good. So whoever restores, clears or
/// replaces a world clears its log.
///
/// An entry applied before the world's scene changed ([`World::change_scene`]) may find other
/// entities under its IDs. It refuses to undo or redo (`ops.scene_changed`) and stays, keeping
/// what it kept. So it neither changes a scene entity nor frees a slot another peer's log holds.
///
/// The last entry done keeps each component its sets changed, whole, so a refused append rolls
/// its edit back exactly. It lets the components go once another entry is done or it's undone.
/// An append joins only an entry applied or appended to just before, with no log's step and no tick
/// begun since (`ops.late_append`). So its roll back never takes back what later ticks did, nor
/// what a redo found otherwise than its edit had.
///
/// Each log is an author's. The world marks each field an edit sets (a set, revert or reparent, or
/// what gives or takes an instance's link) with the log whose set it holds, and when. It marks each exclusive field the edit makes false
/// on other entities the same way. An undo or redo is refused (`ops.overwrites`) where it would
/// change a field another log set since the entry was applied, undone or redone. It would put its
/// values back over another author's. That includes:
///
/// - a component it takes away, or entities it takes out, with a field another log set;
/// - the parent of an entity that stays as an instance's prefab or a root's model changes back;
/// - an exclusive field it makes false on another entity, like a camera made primary again takes
///   another's `primary`.
///
/// Undoing that author's edit first lets it through. So does forcing it
/// ([`undo_forced`](Self::undo_forced)). What code and ticks change marks nothing, so it refuses
/// nothing. An undo gives its fields back the marks they had, as if its edit had never applied.
/// So the author whose value it puts back can still undo theirs.
pub struct Log {
    /// Applied and not undone, the first applied first.
    done: VecDeque<Entry>,
    /// Deterministic content bytes retained across `done`.
    done_bytes: u64,
    /// Byte ceiling for `done` past which oldest entries are evicted while `done.len() > 1`.
    most_bytes: u64,
    /// Undone, the last undone last.
    undone: Vec<Entry>,
    /// What was undone as the last edit applied, which replaced it, the last undone last.
    ///
    /// They keep their slots and IDs, because a refused append rolls that edit back and gives them
    /// back to `undone`. The log's next step lets them go, as no append joins the edit past it.
    /// So peers that step their logs alike free those slots at the same step. While it holds any,
    /// `undone` is empty.
    replaced: Vec<Entry>,
    /// Whether the last entry done is a gesture still going. [`amend`](Self::amend) merges sets
    /// into such an entry.
    open: bool,
    /// Its identity in the world's marks ([`authored::next_log`]).
    id: u64,
    /// How refusals name it, if it has a name.
    name: Option<Arc<str>>,
    /// How many entries done went for [`MOST_DONE`] or [`MOST_DONE_BYTES`], the oldest first
    /// ([`first`](Self::first)).
    dropped: usize,
    /// What [`changed`](Self::changed) gives.
    changed: Vec<String>,
}

impl Default for Log {
    /// An empty log, which refusals name as another author.
    fn default() -> Self {
        Log {
            done: VecDeque::new(),
            done_bytes: 0,
            most_bytes: MOST_DONE_BYTES,
            undone: Vec::new(),
            replaced: Vec::new(),
            open: false,
            id: authored::next_log(),
            name: None,
            dropped: 0,
            changed: Vec::new(),
        }
    }
}

/// An edit: its operations as applied, and their inverses, in applied order.
///
/// The inverses are of each operation, and of the sets a delete clears with and a reparent in
/// place keeps its place with ([`Log::apply_all`]). `of` maps each inverse to its operation's
/// index, so the Inspector's undo shows the operations the author gave.
struct Entry {
    operations: Vec<Operation>,
    inverses: Vec<Inverse>,
    of: Vec<usize>,
    /// The world's [`scene_changes`](World::scene_changes) when applied.
    scenes: u64,
    /// The world's step ([`World::author_step`]) as it was applied, or last appended to, undone or
    /// redone.
    since: u64,
    /// The world's ticks begun ([`World::ticks_begun`]) at the same time as `since`. `None` once
    /// undone, or kept over a restart.
    ticks: Option<u64>,
    /// Each field it set, in applied order, with the mark the field had before. Its undo puts that
    /// mark back.
    fields: Vec<(Field, Option<Mark>)>,
    /// Deterministic content bytes retained by this entry.
    bytes: u64,
}

impl Entry {
    /// Whether an append may join it, as the last done: no log's step and no tick begun since.
    fn joins(&self, world: &World) -> bool {
        self.since == world.author_steps() && self.ticks == Some(world.ticks_begun())
    }

    /// Takes a gesture's next set `operation`, whose inverse is `later`, into this entry of its sets.
    ///
    /// Where an inverse it has undoes this set too, `later` joins that one, and so does each since
    /// of a part of what it sets back. Otherwise `later` goes last.
    fn join(&mut self, world: &mut World, operation: Operation, later: Inverse) {
        let field = later.field(&operation).expect("a gesture's sets");
        let named = self.list(operation);
        let Some((at, parts)) = self.covering(&field, &later) else {
            self.inverses.push(later);
            self.of.push(named);
            return;
        };
        for (gone, part) in parts.into_iter().enumerate() {
            self.of.remove(part - gone);
            let part = self.inverses.remove(part - gone);
            world.join(&mut self.inverses[at], part);
        }
        world.join(&mut self.inverses[at], later);
        self.of[at] = named;
    }

    /// Puts a gesture's next set `operation` among this entry's operations, and returns its place.
    ///
    /// It takes the place of the last set of its field and of the sets since of parts of that. If
    /// one since set a field around it, it goes last. So the operations, in order, leave the fields
    /// as the gesture did.
    ///
    /// Only the sets decide this. So a playing copy's log and the edited world's list alike,
    /// whatever each set changed.
    fn list(&mut self, operation: Operation) -> usize {
        let field = ops::field_of(&operation).expect("a gesture's sets");
        let fields =
            |set: &Operation| (set.entity() == Some(field.entity)).then(|| ops::field_of(set));
        let mut place = self.operations.len();
        for (at, set) in self.operations.iter().enumerate().rev() {
            match fields(set).flatten() {
                Some(set) if set == field => {
                    place = at;
                    break;
                }
                Some(set) if field.within(&set) => break,
                _ => {}
            }
        }
        if place == self.operations.len() {
            self.operations.push(operation);
            return place;
        }
        self.operations[place] = operation;
        for at in (place + 1..self.operations.len()).rev() {
            let part = fields(&self.operations[at]).flatten();
            if part.is_some_and(|part| part.within(&field)) {
                self.operations.remove(at);
                for of in &mut self.of {
                    match (*of).cmp(&at) {
                        Ordering::Less => {}
                        Ordering::Equal => *of = place,
                        Ordering::Greater => *of -= 1,
                    }
                }
            }
        }
        place
    }

    /// The last inverse that sets `field` back, if undoing it undoes a set of `field` whose
    /// inverse is `later`. With it come those since of parts of `field`, which it undoes too.
    ///
    /// `None` where a set since changed what `later` sets back: a field around `field`, or an
    /// exclusive field that one made false and the other set.
    fn covering(&self, field: &Field, later: &Inverse) -> Option<(usize, Vec<usize>)> {
        let made = later.excluded();
        let mut parts = Vec::new();
        for (at, inverse) in self.inverses.iter().enumerate().rev() {
            let operation = &self.operations[self.of[at]];
            let theirs = inverse.excluded();
            if operation.entity() != Some(field.entity)
                && made.is_empty()
                && theirs.is_empty()
                && !inverse.relinks()
            {
                continue;
            }
            let set = inverse.field(operation)?;
            if set == *field {
                let covers = |later: &Inverse| inverse.covers(later);
                let all = covers(later) && parts.iter().all(|&part| covers(&self.inverses[part]));
                parts.reverse();
                return all.then_some((at, parts));
            }
            if inverse.relinks() {
                return None;
            }
            if set.within(field) && theirs.is_empty() {
                parts.push(at);
                continue;
            }
            let mut ours = iter::once(field).chain(&made);
            if ours.any(|ours| {
                iter::once(&set)
                    .chain(&theirs)
                    .any(|set| set.overlaps(ours))
            }) {
                return None;
            }
        }
        None
    }

    /// Deterministic content-only byte estimate for this entry, reading no capacities or host sizes.
    fn retained_bytes(&self, world: &World) -> u64 {
        let ops = self
            .operations
            .iter()
            .fold(0u64, |acc, op| acc.saturating_add(ops::operation_bytes(op)));
        let inverses = self.inverses.iter().fold(0u64, |acc, inv| {
            acc.saturating_add(ops::inverse_bytes(inv, world))
        });
        let of = (self.of.len() as u64).saturating_mul(8);
        let fields = self.fields.iter().fold(0u64, |acc, (field, _)| {
            acc.saturating_add(FIELD_MARK_BASE_BYTES)
                .saturating_add(field.component.len() as u64)
                .saturating_add(field.path.len() as u64)
        });
        ENTRY_HEADER_BYTES
            .saturating_add(ops)
            .saturating_add(inverses)
            .saturating_add(of)
            .saturating_add(fields)
    }
}

impl Log {
    /// An empty log that refusals name `name`, such as `` `gg` ``.
    pub fn named(name: &str) -> Self {
        Log {
            name: Some(name.into()),
            ..Log::default()
        }
    }

    /// Deterministic content bytes currently retained by the log's done entries.
    #[doc(hidden)]
    pub fn done_bytes(&self) -> u64 {
        self.done_bytes
    }

    /// Sets the byte limit for done entries, for tests.
    #[cfg(test)]
    pub(crate) fn set_byte_limit(&mut self, most_bytes: u64) {
        self.most_bytes = most_bytes;
    }

    /// An empty log of the same author, which marks fields as this one does.
    fn sibling(&self) -> Self {
        Log {
            done: VecDeque::new(),
            done_bytes: 0,
            most_bytes: self.most_bytes,
            undone: Vec::new(),
            replaced: Vec::new(),
            open: false,
            id: self.id,
            name: self.name.clone(),
            dropped: 0,
            changed: Vec::new(),
        }
    }

    /// Applies `operation` and logs it as its own edit, which replaces what was undone.
    ///
    /// A create without an ID is logged with the ID it drew. A refused operation changes and logs
    /// nothing ([`Operation`]).
    pub fn apply(&mut self, world: &mut World, operation: Operation) -> Result<()> {
        self.apply_all(world, vec![operation])
    }

    /// Applies `operations` in order as one edit that undoes and redoes whole, and logs it.
    ///
    /// It's all or none: a refusal rolls back the earlier operations exactly and logs nothing. The
    /// roll back is exact even where code had stored, in a component a set changed, a value a set
    /// refuses. No operations log nothing.
    ///
    /// Each delete first clears fields with sets. They're the fields its components'
    /// [`cleared`](crate::Component::cleared) names, on surviving entities that name an entity it
    /// deletes. The log keeps those sets with the delete, outside the operations it shows. Some
    /// fields name an entity the edit makes again under its ID, like a scene file's relink of an
    /// instance. Such a field is set to that entity after the edit's operations apply, like a
    /// scene file names it.
    ///
    /// A set of its entity's transform follows each reparent in place
    /// ([`ReparentInPlace`](Operation::ReparentInPlace)), kept with it the same way.
    ///
    /// Fails like the first refused operation, naming it if there are others. Such a set that's
    /// refused fails like its delete or reparent.
    pub fn apply_all(&mut self, world: &mut World, mut operations: Vec<Operation>) -> Result<()> {
        if operations.is_empty() {
            return Ok(());
        }
        let count = operations.len();
        let mut batch = Batch::new(world, &operations);
        let mut of = Vec::with_capacity(count);
        let mut fields = Vec::new();
        // Each set a delete cleared with, the delete's index, and the ID of what it named.
        let mut cleared = Vec::new();
        for (i, operation) in operations.iter_mut().enumerate() {
            for (mut set, named) in batch.world().clears(operation) {
                let inverse = batch
                    .apply(&mut set)
                    .map_err(|error| refused(error, count, i, operation, true))?;
                fields.extend(ops::field_of(&set));
                fields.extend(inverse.excluded());
                of.push(i);
                cleared.push((i, set, named));
            }
            let place = batch.world().keeps_place(operation);
            let inverse = batch
                .apply(operation)
                .map_err(|error| refused(error, count, i, operation, false))?;
            fields.extend(inverse.field(operation));
            fields.extend(inverse.excluded());
            of.push(i);
            if let Some(mut set) = place {
                batch
                    .apply(&mut set)
                    .map_err(|error| refused(error, count, i, operation, true))?;
                fields.extend(ops::field_of(&set));
                of.push(i);
            }
        }
        for (i, set, named) in cleared {
            let Operation::Set {
                entity,
                component,
                path,
                ..
            } = set
            else {
                unreachable!("a clear is a set");
            };
            let world = batch.world();
            let (Some(holder), Some(remade)) = (world.entity(entity), world.entity(named)) else {
                continue;
            };
            let now = world.get_field(holder, &component, &path);
            if !matches!(now, Ok(Value::Option(None))) {
                continue;
            }
            let mut set = Operation::Set {
                entity,
                component,
                path,
                value: Value::Option(Some(Box::new(Value::Entity(remade)))),
            };
            let inverse = batch
                .apply(&mut set)
                .map_err(|error| refused(error, count, i, &operations[i], true))?;
            fields.extend(ops::field_of(&set));
            fields.extend(inverse.excluded());
            of.push(i);
        }
        let inverses = batch.commit();
        for operation in &operations {
            debug!(
                code = codes::OPS_APPLIED.as_str(),
                entity = operation.entity().map(display),
                operation = %operation,
                "Applied an operation"
            );
        }
        self.let_go_replaced(world);
        self.replaced = mem::take(&mut self.undone);
        let since = world.author_step();
        let fields = self.mark(world, fields, since);
        self.push_done(
            world,
            Entry {
                operations,
                inverses,
                of,
                scenes: world.scene_changes(),
                since,
                ticks: Some(world.ticks_begun()),
                fields,
                bytes: 0,
            },
        );
        self.open = false;
        Ok(())
    }

    /// Applies `operations` as the rest of the last edit applied, undoing and redoing with it.
    ///
    /// It's for operations whose values hold entities that edit made. Those entities have handles
    /// once the edit is applied. If refused, the operations change nothing, and that edit is
    /// rolled back exactly and dropped. What it replaced can be redone again. So the two are all
    /// or nothing. If the world has moved on since and refuses that roll back, the edit stays
    /// applied and logged. With nothing applied and not undone, the operations apply as an edit
    /// of their own.
    ///
    /// The edit must be the last thing done to the world: applied or appended to, with no log's step
    /// and no tick begun since. Otherwise the append is refused (`ops.late_append`), changing
    /// nothing, because its roll back would take back what came between.
    ///
    /// Fails like [`apply_all`](Self::apply_all).
    #[doc(hidden)]
    pub fn append(&mut self, world: &mut World, operations: Vec<Operation>) -> Result<()> {
        let Some(last) = self.done.back() else {
            return self.apply_all(world, operations);
        };
        if !last.joins(world) {
            let operation = &last.operations[0];
            let message = format!(
                "can't append to the edit of {operation}, because the world has moved on since \
                 it applied: an append comes just after its edit, with no tick or other edit \
                 between"
            );
            self.let_go_replaced(world);
            return Err(Error::new(codes::OPS_LATE_APPEND, message));
        }
        let mut last = self.pop_done().expect("an entry, as above");
        let mut rest = self.sibling();
        match rest.apply_all(world, operations) {
            Ok(()) => {
                if let Some(entry) = rest.done.pop_back() {
                    let before = last.operations.len();
                    last.operations.extend(entry.operations);
                    last.inverses.extend(entry.inverses);
                    last.of.extend(entry.of.into_iter().map(|i| before + i));
                    last.fields.extend(entry.fields);
                    // Another append may follow at once. No other log's set came between.
                    (last.since, last.ticks) = (entry.since, entry.ticks);
                }
                last.bytes = last.retained_bytes(world);
                self.done_bytes = self.done_bytes.saturating_add(last.bytes);
                self.done.push_back(last);
                self.trim_done(world);
                self.open = false;
                Ok(())
            }
            Err(error) => {
                self.roll_back(world, last);
                Err(error)
            }
        }
    }

    /// Rolls back `last`, the last entry done, taken off the log, and gives back what it replaced.
    ///
    /// If the world refuses, `last` stays done. Either way no gesture goes on.
    fn roll_back(&mut self, world: &mut World, mut last: Entry) {
        self.open = false;
        let order: Vec<usize> = (0..last.inverses.len()).rev().collect();
        match turn(
            world,
            &mut last.inverses,
            &order,
            World::roll_back,
            |_, _| None,
        ) {
            Ok(()) => {
                unmark(world, &last.fields);
                release(world, last);
                self.undone.append(&mut self.replaced);
            }
            Err(Refusal::Theirs(..)) => unreachable!("a roll back asks nothing of other logs"),
            Err(Refusal::Inverse(i, refused)) => {
                let operation = &last.operations[last.of[i]];
                warn!(
                    code = codes::OPS_KEPT.as_str(),
                    refused = refused.code().as_str(),
                    entity = operation.entity().map(display),
                    operation = %operation,
                    "can't roll back {operation} as an append to its edit is refused: \
                     {refused:#}; the edit stays applied and logged"
                );
                last.bytes = last.retained_bytes(world);
                self.done_bytes = self.done_bytes.saturating_add(last.bytes);
                self.done.push_back(last);
            }
        }
    }

    /// Takes the last entry done off the log.
    fn pop_done(&mut self) -> Option<Entry> {
        let last = self.done.pop_back()?;
        self.done_bytes = self.done_bytes.saturating_sub(last.bytes);
        Some(last)
    }

    /// Releases what the last edit [`replaced`](Self::replaced), once nothing rolls it back.
    fn let_go_replaced(&mut self, world: &mut World) {
        for dropped in self.replaced.drain(..) {
            release(world, dropped);
        }
    }

    /// Like [`apply`](Self::apply), but during a gesture a set joins the last entry.
    ///
    /// A gesture's entry is all its sets, of any fields and entities, so one undo undoes the
    /// gesture. A set starts a gesture, and [`seal`](Self::seal) ends it.
    ///
    /// A field set again takes the new value and keeps what undoes its first set, plus the
    /// exclusive fields each set made false. The entry keeps what undoes each set of an instance's
    /// link, and of fields that hold one another where the first's doesn't undo the rest.
    ///
    /// A set doesn't join once another author has set what the gesture changes. The gesture goes
    /// on from that set as an entry of its own, so each undo puts back the value before it.
    ///
    /// It is [`amend_all`](Self::amend_all) of one operation.
    pub fn amend(&mut self, world: &mut World, operation: Operation) -> Result<()> {
        self.amend_all(world, vec![operation])
    }

    /// [`amend`](Self::amend) for each of `operations`, all or none.
    ///
    /// A refusal rolls back this call's sets and leaves the entry as it was.
    ///
    /// Operations that aren't all sets apply like [`apply_all`](Self::apply_all), as their own
    /// entry, and end the gesture. Empty `operations` do nothing.
    pub fn amend_all(&mut self, world: &mut World, mut operations: Vec<Operation>) -> Result<()> {
        let mut each = operations.iter();
        let sets = !operations.is_empty() && each.all(|of| matches!(of, Operation::Set { .. }));
        let scenes = world.scene_changes();
        let joins = self.open
            && sets
            && self.done.back().is_some_and(|entry| {
                // Joining would lose another author's later set of what the entry changes to both
                // undos. The gesture's undo would put back what came before it, and theirs what
                // the gesture had set.
                let mut fields = operations.iter().filter_map(ops::field_of);
                entry.scenes == scenes
                    && overwritten(world, self.id, entry).is_none()
                    && !fields.any(|field| {
                        let reach = Reach::Field(&field);
                        world.set_since(self.id, entry.since, &reach).is_some()
                    })
            });
        if !joins {
            self.apply_all(world, operations)?;
            self.open = sets;
            return Ok(());
        }
        let mut batch = Batch::new(world, &operations);
        let count = operations.len();
        for (i, operation) in operations.iter_mut().enumerate() {
            batch
                .apply(operation)
                .map_err(|error| refused(error, count, i, operation, false))?;
        }
        let laters = batch.commit();
        // The mark a field had before the gesture's first set of it serves the later sets.
        let mark = Mark {
            log: self.id,
            step: world.author_step(),
        };
        let entry = self.done.back_mut().expect("an entry joined");
        for (operation, later) in operations.into_iter().zip(laters) {
            let field = later.field(&operation).expect("a gesture's sets");
            for field in iter::once(field).chain(later.excluded()) {
                let before = world.mark(&field, mark);
                if !entry.fields.iter().any(|(set, _)| *set == field) {
                    entry.fields.push((field, before));
                }
            }
            entry.join(world, operation, later);
        }
        let prev = entry.bytes;
        let updated = entry.retained_bytes(world);
        entry.bytes = updated;
        self.done_bytes = self.done_bytes.saturating_sub(prev).saturating_add(updated);
        self.trim_done(world);
        self.let_go_replaced(world);
        Ok(())
    }

    /// Ends the gesture going on: the next set is an entry of its own.
    pub fn seal(&mut self) {
        self.open = false;
    }

    /// Undoes the last edit applied and not undone, and returns whether there was one.
    ///
    /// Each set sets its field back, checked like any set, so later changes to the component's
    /// other fields stay. A set of one of a rotation's angles sets the whole rotation back, or only
    /// that angle where something else has turned the rotation since, as a tick does.
    ///
    /// It's refused when:
    ///
    /// - an entity it changed is gone;
    /// - a created entity has children the create didn't make;
    /// - an instance gives an entity since that it would take out, or give another link. One whose
    ///   prefab doesn't load gives what it was made with;
    /// - a set field holds what a set refuses (code may have stored it).
    ///
    /// A refused undo changes nothing, and its entry is dropped with what it kept. The world has
    /// moved on, and the entry would block earlier entries. The error says why and is logged as
    /// `ops.dropped`.
    ///
    /// It's also refused, but the entry kept:
    ///
    /// - where it would change a field another author set since (`ops.overwrites`, see [`Log`]);
    /// - where it puts back what its edit took out, under or on an entity that a log's entry keeps
    ///   (`ops.entity_out`). Dropped, it would lose that for good, though another author's undo or
    ///   redo may bring the entity back. Whoever holds the logs [gives it up](Self::give_up) where
    ///   none would;
    /// - for an entry from before a scene change (`ops.scene_changed`).
    pub fn undo(&mut self, world: &mut World) -> Result<bool> {
        self.step(world, Step::Undo, false)
    }

    /// Redoes the last edit undone, and returns whether there was one. Refused like
    /// [`undo`](Self::undo).
    pub fn redo(&mut self, world: &mut World) -> Result<bool> {
        self.step(world, Step::Redo, false)
    }

    /// Like [`undo`](Self::undo), but puts its values back over other authors' later sets of its
    /// fields. Those fields then hold its own.
    pub fn undo_forced(&mut self, world: &mut World) -> Result<bool> {
        self.step(world, Step::Undo, true)
    }

    /// Like [`redo`](Self::redo), but over other authors' later sets, like
    /// [`undo_forced`](Self::undo_forced).
    pub fn redo_forced(&mut self, world: &mut World) -> Result<bool> {
        self.step(world, Step::Redo, true)
    }

    /// How what the last undo or redo gave back differs from what was taken out, because a restart
    /// in between matched that to types and assets that had changed.
    #[doc(hidden)]
    pub fn changed(&self) -> &[String] {
        &self.changed
    }

    /// The operations of the edit [`undo`](Self::undo) undoes next.
    pub fn undoable(&self) -> Option<&[Operation]> {
        self.done.back().map(|entry| entry.operations.as_slice())
    }

    /// The writes undo checks, including implicit clears and exclusions.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn undoable_fields(&self) -> impl Iterator<Item = (super::EntityId, &str, &str)> {
        self.done
            .back()
            .into_iter()
            .flat_map(|entry| &entry.fields)
            .map(|(field, _)| (field.entity, field.component.as_ref(), field.path.as_str()))
    }

    /// The operations of the edit [`redo`](Self::redo) redoes next.
    pub fn redoable(&self) -> Option<&[Operation]> {
        self.undone.last().map(|entry| entry.operations.as_slice())
    }

    /// The instances the last step unlinked, by root, with the prefab each had: the edit last
    /// applied or redone, or if `undone`, the one last undone.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn unlinked(&self, undone: bool) -> Vec<(super::EntityId, crate::registry::Prefab)> {
        self.last_inverses(undone)
            .filter_map(Inverse::unlinked)
            .collect()
    }

    /// Like [`unlinked`](Self::unlinked), for the links that the last step took out as it changed
    /// them, with the entities the prefab gave.
    ///
    /// An undo or redo forced past another author's link leaves those that one gave in the world.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn relinked(&self, undone: bool) -> Vec<(super::EntityId, crate::registry::Prefab)> {
        self.last_inverses(undone)
            .filter_map(Inverse::relinked)
            .collect()
    }

    /// The inverses of the last step, as [`unlinked`](Self::unlinked) takes it.
    fn last_inverses(&self, undone: bool) -> impl Iterator<Item = &Inverse> {
        let last = match undone {
            true => self.undone.last(),
            false => self.done.back(),
        };
        last.into_iter().flat_map(|entry| &entry.inverses)
    }

    /// Adds the prefab of each instance of `world` that an undo or a redo may link again or put
    /// back to `linked`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn linked_prefabs(&self, world: &World, linked: &mut HashSet<crate::Prefab>) {
        let entries = self.done.iter().chain(&self.undone);
        for inverse in entries.flat_map(|entry| &entry.inverses) {
            linked.extend(inverse.linked_prefabs(world));
        }
    }

    /// The place of the oldest entry done it keeps, counted from the first it ever did.
    ///
    /// It's 0 until an entry goes past the last 1,000 done. An entry's place, `first` plus its
    /// index in [`edits`](Self::edits), holds as older entries go.
    pub fn first(&self) -> usize {
        self.dropped
    }

    /// The operations of each edit applied and not undone, the first applied first.
    pub fn edits(&self) -> impl ExactSizeIterator<Item = &[Operation]> {
        self.done.iter().map(|entry| entry.operations.as_slice())
    }

    /// How many entries it keeps for a refused [`append`](Self::append) to give back to
    /// [`undone`](Self::undone).
    #[doc(hidden)]
    pub fn replaced(&self) -> usize {
        self.replaced.len()
    }

    /// The operations of each edit undone, the last undone last (redone first).
    pub fn undone(&self) -> impl ExactSizeIterator<Item = &[Operation]> {
        self.undone.iter().map(|entry| entry.operations.as_slice())
    }

    /// A copy for a copy of the world, like a SyncTest rerunning a tick.
    ///
    /// Its entries keep what the log's entries keep, and still belong to the world. So keep the
    /// copy aside as the log was when the tick started, and [rebind](Self::rebind) it to the world
    /// copy taken then. Never use it in the world itself, because it and the log would each give
    /// back what they keep.
    #[cfg(any(feature = "dev", test))]
    #[doc(hidden)]
    pub fn copied(&self) -> Log {
        let copy_entry = |entry: &Entry| Entry {
            operations: entry.operations.clone(),
            inverses: entry.inverses.iter().map(Inverse::copied).collect(),
            of: entry.of.clone(),
            scenes: entry.scenes,
            since: entry.since,
            ticks: entry.ticks,
            fields: entry.fields.clone(),
            bytes: entry.bytes,
        };
        Log {
            done: self.done.iter().map(copy_entry).collect(),
            done_bytes: self.done_bytes,
            most_bytes: self.most_bytes,
            undone: self.undone.iter().map(copy_entry).collect(),
            replaced: self.replaced.iter().map(copy_entry).collect(),
            open: self.open,
            id: self.id,
            name: self.name.clone(),
            dropped: self.dropped,
            changed: self.changed.clone(),
        }
    }

    /// Rebinds entries of the world with serial `from` to `to`, its
    /// [copy](Self::copied). Another world's entries stay its own, refused in both.
    #[cfg(any(feature = "dev", test))]
    #[doc(hidden)]
    pub fn rebind(&mut self, from: u64, to: u64) {
        let undone = self.undone.iter_mut().chain(&mut self.replaced);
        for entry in self.done.iter_mut().chain(undone) {
            for inverse in &mut entry.inverses {
                inverse.rebind(from, to);
            }
        }
    }

    /// Drops every entry, and what they kept, from `world`, which they were applied to.
    pub fn clear(&mut self, world: &mut World) {
        self.done_bytes = 0;
        for dropped in self.done.drain(..).chain(self.undone.drain(..)) {
            release(world, dropped);
        }
        self.let_go_replaced(world);
        self.open = false;
    }

    /// Undoes or redoes the last entry: an undo's inverses last first, a redo's first first.
    ///
    /// Each inverse turns into its own reverse, or none does ([`turn`]). Unless `force`d, it's
    /// refused where another log set what it changes since.
    fn step(&mut self, world: &mut World, step: Step, force: bool) -> Result<bool> {
        self.open = false;
        self.changed.clear();
        let (doing, code, done) = match step {
            Step::Undo => ("undo", codes::OPS_UNDONE, "Undid an operation"),
            Step::Redo => ("redo", codes::OPS_REDONE, "Redid an operation"),
        };
        let scenes = world.scene_changes();
        let peek = match step {
            Step::Undo => self.done.back(),
            Step::Redo => self.undone.last(),
        };
        if let Some(entry) = peek
            && entry.scenes != scenes
        {
            let operation = &entry.operations[0];
            let message = format!(
                "can't {doing} {operation}, applied before the world's scene changed, which may \
                 have put another entity under its ID: the edit stays in the log, refused"
            );
            return Err(Error::new(codes::OPS_SCENE_CHANGED, message));
        }
        let Some(entry) = peek else {
            return Ok(false);
        };
        if !force && let Some((field, mark)) = overwritten(world, self.id, entry) {
            return Err(overwrites(world, doing, &entry.operations[0], &field, mark));
        }
        let mut entry = match step {
            Step::Undo => self.pop_done().expect("an entry, as above"),
            Step::Redo => self.undone.pop().expect("an entry, as above"),
        };
        // Inverses are undone last first and redone first first. So each finds the world as the
        // one after it (or before it) left it.
        let order: Vec<usize> = match step {
            Step::Undo => (0..entry.inverses.len()).rev().collect(),
            Step::Redo => (0..entry.inverses.len()).collect(),
        };
        let (log, since) = (self.id, entry.since);
        let set_since =
            |world: &World, field: &Field| world.set_since(log, since, &Reach::Field(field));
        let theirs = |world: &World, field: &Field| match force {
            true => None,
            false => set_since(world, field),
        };
        match turn(world, &mut entry.inverses, &order, World::undo, theirs) {
            Ok(()) => {}
            Err(Refusal::Theirs(field, mark)) => {
                let error = overwrites(world, doing, &entry.operations[0], &field, mark);
                self.keep(step, entry);
                return Err(error);
            }
            Err(Refusal::Inverse(i, error)) => {
                let operation = &entry.operations[entry.of[i]];
                let message = format!("can't {doing} {operation}: {error}");
                let error = error.with_message(message);
                if error.code() == codes::OPS_ENTITY_OUT {
                    self.keep(step, entry);
                    return Err(error);
                }
                let i = entry.of[i];
                self.drop_refused(world, entry, i, &error);
                return Err(error);
            }
        }
        // Exclusive fields forced over another log's set hold this step's mark, like its own
        // fields do.
        let again = entry.inverses.iter().flat_map(Inverse::excluded_again);
        let forced: Vec<Field> = again
            .filter(|field| force && set_since(world, field).is_some())
            .collect();
        for operation in &entry.operations {
            let entity = operation.entity().map(display);
            debug!(code = code.as_str(), entity, operation = %operation, "{done}");
        }
        for inverse in &entry.inverses {
            self.changed.extend_from_slice(inverse.changed());
        }
        if !self.changed.is_empty() {
            let operation = &entry.operations[0];
            warn!(
                code = codes::OPS_LOST.as_str(),
                entity = operation.entity().map(display),
                operation = %operation,
                "The {doing} of {operation} gave back all but what a restart couldn't keep: {}",
                self.changed.join("; ")
            );
        }
        self.let_go_replaced(world);
        let at = world.author_step();
        let mark = Mark {
            log: self.id,
            step: at,
        };
        match step {
            // Each field takes back the mark it had, except one forced over another log's later
            // set holds this undo's mark.
            Step::Undo => {
                for (field, before) in entry.fields.iter().rev() {
                    let reach = Reach::Field(field);
                    if force && world.set_since(self.id, entry.since, &reach).is_some() {
                        world.mark(field, mark);
                    } else {
                        world.unmark(field, *before);
                    }
                }
            }
            Step::Redo => {
                for (field, before) in &mut entry.fields {
                    *before = world.mark(field, mark);
                }
            }
        }
        if !forced.is_empty() {
            self.name_in(world);
        }
        for field in &forced {
            world.mark(field, mark);
        }
        entry.since = at;
        entry.ticks = None;
        match step {
            // Nothing rolls back an entry undone: a redo applies it afresh.
            Step::Undo => {
                entry.inverses.iter_mut().for_each(Inverse::settle);
                self.undone.push(entry);
            }
            Step::Redo => self.push_done(world, entry),
        }
        debug_assert_eq!(
            self.done_bytes,
            self.done.iter().map(|e| e.bytes).sum::<u64>()
        );
        Ok(true)
    }

    /// Puts `entry`, whose `step` changed nothing, back where the next one finds it.
    fn keep(&mut self, step: Step, entry: Entry) {
        match step {
            Step::Undo => {
                self.done_bytes = self.done_bytes.saturating_add(entry.bytes);
                self.done.push_back(entry);
            }
            Step::Redo => self.undone.push(entry),
        }
    }

    /// Drops `entry`, whose operation `i` the world refused to undo or redo, with what it kept.
    fn drop_refused(&mut self, world: &mut World, entry: Entry, i: usize, error: &Error) {
        let operation = &entry.operations[i];
        warn!(
            code = codes::OPS_DROPPED.as_str(),
            refused = error.code().as_str(),
            entity = operation.entity().map(display),
            operation = %operation,
            "{error}; dropped its edit from the log"
        );
        release(world, entry);
        self.let_go_replaced(world);
    }

    /// Drops the edit that the last undo, or redo if `undone`, kept as it was `refused` with
    /// `ops.entity_out`, and returns the refusal as `ecs.no_entity`.
    ///
    /// It's for one that no other log's entry [keeps the entity from](Self::keeps_for). Then only
    /// an edit that no step reaches keeps it: one undone that a later edit replaced, or one of this
    /// log's own past the edit refused.
    #[doc(hidden)]
    pub fn give_up(&mut self, world: &mut World, undone: bool, refused: Error) -> Error {
        let entry = match undone {
            false => self.pop_done(),
            true => self.undone.pop(),
        };
        let about = refused.about().cloned().unwrap_or_default();
        let error = Error::new(codes::ECS_NO_ENTITY, refused.to_string()).with_about(about);
        self.drop_refused(world, entry.expect("the edit refused"), 0, &error);
        error
    }

    /// The edit of this log that keeps out of the world what `other`'s next undo needs there, or if
    /// `undone`, its next redo (`ops.entity_out`): its operation, and whether it's undone.
    #[doc(hidden)]
    pub fn keeps_for(&self, other: &Log, undone: bool) -> Option<(&Operation, bool)> {
        let needs = || other.last_inverses(undone);
        let under: HashSet<super::Entity> = needs().flat_map(Inverse::goes_under).collect();
        let on: HashSet<super::EntityId> = needs().filter_map(Inverse::goes_on).collect();
        let keeps = |inverse: &Inverse| {
            let mut out = inverse.kept_out();
            out.any(|(entity, id)| under.contains(&entity) || on.contains(&id))
        };
        let done = self.done.iter().rev().map(|entry| (entry, false));
        let mut entries = done.chain(self.undone.iter().rev().map(|entry| (entry, true)));
        entries.find_map(|(entry, undone)| {
            let at = entry.inverses.iter().position(keeps)?;
            Some((&entry.operations[entry.of[at]], undone))
        })
    }

    /// Marks `fields` as set by this log at step `since`, in order, and pairs each with the mark
    /// it had. Names the log in the world, if it has a name.
    fn mark(
        &self,
        world: &mut World,
        fields: Vec<Field>,
        since: u64,
    ) -> Vec<(Field, Option<Mark>)> {
        if !fields.is_empty() {
            self.name_in(world);
        }
        let mark = Mark {
            log: self.id,
            step: since,
        };
        let marked = fields.into_iter().map(|field| {
            let before = world.mark(&field, mark);
            (field, before)
        });
        marked.collect()
    }

    /// Names the log in `world`'s marks, like refusals name it, if it has a name.
    fn name_in(&self, world: &mut World) {
        if let Some(name) = &self.name {
            world.name_log(self.id, name);
        }
    }

    /// Pushes `entry` as the last done, which keeps its roll-back data. The entry before lets its
    /// own data go, because no append rolls it back.
    ///
    /// Past [`MOST_DONE`] or [`MOST_DONE_BYTES`] (keeping at least the newest entry), the oldest
    /// entries done go, and what they kept is released from `world`.
    fn push_done(&mut self, world: &mut World, mut entry: Entry) {
        if let Some(before) = self.done.back_mut() {
            before.inverses.iter_mut().for_each(Inverse::settle);
            let settled = before.retained_bytes(world);
            self.done_bytes = self
                .done_bytes
                .saturating_sub(before.bytes)
                .saturating_add(settled);
            before.bytes = settled;
        }
        entry.bytes = entry.retained_bytes(world);
        self.done_bytes = self.done_bytes.saturating_add(entry.bytes);
        self.done.push_back(entry);
        self.trim_done(world);
    }

    /// Evicts oldest done entries while exceeding [`MOST_DONE`] or (with more than one entry)
    /// `self.most_bytes`.
    fn trim_done(&mut self, world: &mut World) {
        while self.done.len() > MOST_DONE
            || (self.done.len() > 1 && self.done_bytes > self.most_bytes)
        {
            let oldest = self
                .done
                .pop_front()
                .expect("at least one entry past the limit");
            self.done_bytes = self.done_bytes.saturating_sub(oldest.bytes);
            release(world, oldest);
            self.dropped += 1;
        }
        debug_assert_eq!(
            self.done_bytes,
            self.done.iter().map(|e| e.bytes).sum::<u64>()
        );
    }
}

/// Why [`turn`] changed nothing.
enum Refusal {
    /// The inverse at this index was refused.
    Inverse(usize, Error),
    /// It would make an exclusive field false on another entity, where another log set it since.
    Theirs(Field, Mark),
}

/// Applies `inverses` in `order` through `apply` ([`World::undo`] or [`World::roll_back`]), which
/// leaves each one's reverse in its place.
///
/// `theirs` gives a field's mark where another log set it since. A refusal changes neither the
/// world nor `inverses`.
///
/// - Sets of ordinary fields apply in place, because each is taken back exactly.
/// - So does an inverse alone, because its own refusal comes before it changes anything. Not where
///   `theirs` may refuse it once it has applied.
/// - The rest apply to a staged copy of the world, like an edit's operations ([`Batch`]). Code, other
///   authors and prefabs' files may have changed the world since the edit. So their reverses could
///   be refused, or leave the world otherwise than it was.
fn turn(
    world: &mut World,
    inverses: &mut Vec<Inverse>,
    order: &[usize],
    apply: fn(&mut World, &mut Inverse) -> Result<()>,
    theirs: impl Fn(&World, &Field) -> Option<(Field, Mark)>,
) -> std::result::Result<(), Refusal> {
    let alone =
        || inverses.len() == 1 && !world.true_fields().any(|of| theirs(world, &of).is_some());
    let ordinary = |inverse: &Inverse| inverse.set().is_some_and(|set| ordinary_set(world, set));
    if inverses.iter().all(ordinary) || alone() {
        for (n, &i) in order.iter().enumerate() {
            if let Err(error) = apply(world, &mut inverses[i]) {
                for &back in order[..n].iter().rev() {
                    world
                        .roll_back(&mut inverses[back])
                        .expect("a set just applied rolls back");
                }
                return Err(Refusal::Inverse(i, error));
            }
        }
        return Ok(());
    }
    let mut staged = world.stage_edit();
    let mut turned: Vec<Inverse> = inverses.iter().map(Inverse::copied).collect();
    for &i in order {
        apply(&mut staged, &mut turned[i]).map_err(|error| Refusal::Inverse(i, error))?;
    }
    let mut again = turned.iter().flat_map(Inverse::excluded_again);
    if let Some((field, mark)) = again.find_map(|field| theirs(&staged, &field)) {
        return Err(Refusal::Theirs(field, mark));
    }
    world.publish_edit(staged);
    *inverses = turned;
    Ok(())
}

/// Rolls back the `inverses` of an edit refused partway, in reverse. Each restores the world as
/// the one before it found it.
fn roll_back(world: &mut World, inverses: Vec<Inverse>) {
    for mut inverse in inverses.into_iter().rev() {
        world
            .roll_back(&mut inverse)
            .expect("an operation just applied rolls back");
        world.release(inverse);
    }
}

/// `error` as the refusal of `operation` (the `i`th of `count`, or a set the log applies with it
/// if `with`), naming it if there are others.
fn refused(error: Error, count: usize, i: usize, operation: &Operation, with: bool) -> Error {
    // The set's own refusal says which set: `can't set ... of ...: ...`.
    let error = if with {
        let message = format!("can't {operation}: {error}");
        error.with_message(message)
    } else {
        error
    };
    if count == 1 {
        return error;
    }
    let message = format!("operation {}, {operation}: {error}", i + 1);
    error.with_message(message)
}

/// A field another log than `log` set since `entry` was applied, undone or redone, with that
/// log's mark.
///
/// Undoing or redoing `entry` would change the field. `None` for another world's entry, because
/// that world refuses it.
fn overwritten(world: &World, log: u64, entry: &Entry) -> Option<(Field, Mark)> {
    if !entry.inverses.iter().all(|inverse| inverse.of(world)) {
        return None;
    }
    // Exclusive fields an earlier undo made false, which the redo makes true again.
    let excluded: Vec<Field> = entry.inverses.iter().flat_map(Inverse::excluded).collect();
    let fields = entry.fields.iter().map(|(field, _)| field);
    let fields = fields.chain(&excluded).map(Reach::Field);
    let reaches = entry
        .inverses
        .iter()
        .flat_map(|inverse| world.reach(inverse));
    let mut reaches = fields.chain(reaches);
    reaches.find_map(|reach| world.set_since(log, entry.since, &reach))
}

/// The refusal (`ops.overwrites`) of `doing` (an undo or redo) of the edit of `operation`. It
/// would change `field`, which `mark`'s log set since.
fn overwrites(
    world: &World,
    doing: &str,
    operation: &Operation,
    field: &Field,
    mark: Mark,
) -> Error {
    let who = world.log_name(mark.log);
    let field = field.named();
    let message = format!(
        "can't {doing} {operation}: {who} has set {field} since, which this would change. Undo \
         that first, or force this {doing}: the edit stays in the log"
    );
    Error::new(codes::OPS_OVERWRITES, message)
}

/// Gives `fields` the marks they had, last first. `fields` are an entry's, dropped as rolled back.
fn unmark(world: &mut World, fields: &[(Field, Option<Mark>)]) {
    for (field, before) in fields.iter().rev() {
        world.unmark(field, *before);
    }
}

/// Releases what `entry`'s inverses keep from `world`.
fn release(world: &mut World, entry: Entry) {
    for inverse in entry.inverses {
        world.release(inverse);
    }
}

#[derive(Clone, Copy)]
enum Step {
    Undo,
    Redo,
}

#[cfg(test)]
impl Log {
    /// How many slots its entries keep.
    pub(super) fn kept(&self) -> usize {
        let entries = self.done.iter().chain(&self.undone).chain(&self.replaced);
        let inverses = entries.flat_map(|entry| &entry.inverses);
        inverses.map(Inverse::kept).sum()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use gg_core::math::{DVec3, EulerRot, Quat, Vec2, Vec3, Vec4};

    use super::*;
    use crate::ecs::hierarchy::tests::check_links;
    use crate::ecs::id::{IdStream, splitmix64};
    use crate::ecs::id::{check_ids, vacated};
    use crate::ecs::ops::tests::{Lamp, Sealed, fixture, lamp, lamps, lit, sorted};
    use crate::ecs::tests::Rng;
    use crate::reflect::fixtures::{Everything, Form, Handle, Inner, everything, same_snapshots};
    use crate::reflect::{Ident, Value};
    use crate::{Entity, EntityId, Parent, Reflect, Transform};
    use gg_renderer::Sprite;

    /// A set of `entity`'s `Everything` field at `path`.
    fn set(entity: EntityId, path: &str, value: Value) -> Operation {
        Operation::Set {
            entity,
            component: "Everything".into(),
            path: path.to_owned(),
            value,
        }
    }

    fn count(entity: EntityId, count: u64) -> Operation {
        set(entity, "count", Value::UInt(count))
    }

    /// A create of an entity without components.
    const EMPTY: Operation = Operation::Create {
        entity: None,
        parent: None,
        components: Vec::new(),
    };

    #[test]
    fn undo_and_redo_step_through_the_log_in_order() {
        let mut x = fixture();
        let mut log = Log::default();
        let f = x.id(x.f);
        let operations = [
            count(f, 1),
            // -0.0 over 0.0: `==` calls them equal, the scene doesn't; logged all the same.
            Operation::Set {
                entity: x.id(x.r),
                component: "Transform".into(),
                path: "translation.x".to_owned(),
                value: Value::F64(-0.0),
            },
            Operation::Delete { entity: x.id(x.a) },
            Operation::Create {
                entity: None,
                parent: Some(x.id(x.s)),
                components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
            },
            Operation::Reparent {
                entity: x.id(x.g),
                parent: Some(x.id(x.r)),
            },
        ];
        let mut states = vec![sorted(&x.world)];
        for operation in operations {
            let applied = log.apply(&mut x.world, operation);
            applied.unwrap_or_else(|error| panic!("{error}"));
            states.push(sorted(&x.world));
        }
        // The create is logged with the ID it drew, which its entity has.
        let created = log.edits().nth(3);
        let Some(
            [
                Operation::Create {
                    entity: Some(id), ..
                },
            ],
        ) = created
        else {
            panic!("{created:?}");
        };
        assert!(x.world.entity(*id).is_some(), "{id}");
        assert_eq!(log.edits().len(), 5);
        for state in states.iter().rev().skip(1) {
            assert!(log.undo(&mut x.world).expect("undone"));
            assert!(same_snapshots(&sorted(&x.world), state));
        }
        assert!(!log.undo(&mut x.world).expect("nothing to undo"));
        assert_eq!(log.undoable(), None);
        for state in &states[1..] {
            assert!(log.redo(&mut x.world).expect("redone"));
            assert!(same_snapshots(&sorted(&x.world), state));
        }
        assert!(!log.redo(&mut x.world).expect("nothing to redo"));
        check_ids(&x.world);
        check_links(&x.world);
    }

    #[test]
    fn an_operation_after_an_undo_drops_what_was_undone() {
        let mut x = fixture();
        let mut log = Log::default();
        let f = x.id(x.f);
        log.apply(&mut x.world, EMPTY).expect("created");
        let Some(
            &[
                Operation::Create {
                    entity: Some(id), ..
                },
            ],
        ) = log.undoable()
        else {
            panic!("{:?}", log.undoable());
        };
        let created = x.world.entity(id).expect("alive");
        // An undone create is a delete. The delete keeps the entity's slot, so a redo gives the
        // entity back under its handle.
        log.undo(&mut x.world).expect("undone");
        assert_eq!((log.kept(), vacated(&x.world)), (1, 1));
        assert!(log.redo(&mut x.world).expect("redone"));
        assert_eq!(x.world.entity(id), Some(created));
        log.undo(&mut x.world).expect("undone");
        // A refused operation changes nothing, so what was undone stays to redo.
        let refused = log.apply(&mut x.world, count(f, 200));
        refused.expect_err("above its max");
        assert!(log.redoable().is_some());
        assert_eq!((log.kept(), vacated(&x.world)), (1, 1));
        log.apply(&mut x.world, count(f, 2)).expect("set");
        assert_eq!(log.redoable(), None);
        // The next step frees the slot, once no append can roll that edit back.
        log.apply(&mut x.world, count(f, 3)).expect("set");
        assert_eq!((log.kept(), vacated(&x.world)), (0, 0));
        let next = x.world.spawn(());
        assert_eq!(next.index, created.index, "its slot, freed");
        assert!(!x.world.contains(created));
    }

    /// Undoing a create takes out only its entity. It's refused, and its entry dropped, if the
    /// entity has children the log didn't give it. Redoing a delete takes its subtree as it stands.
    #[test]
    fn undoing_a_create_takes_only_what_it_made() {
        let mut x = fixture();
        let mut log = Log::default();
        let children = |world: &World, entity| -> Vec<Entity> {
            world.children(entity).expect("alive").collect()
        };
        let create = |parent| Operation::Create {
            entity: None,
            parent: Some(parent),
            components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
        };
        // Undone and redone, so the redo's undo is checked like the first undo.
        let under_b = create(x.id(x.b));
        log.apply(&mut x.world, under_b).expect("created");
        let Some(
            &[
                Operation::Create {
                    entity: Some(made), ..
                },
            ],
        ) = log.undoable()
        else {
            panic!("{:?}", log.undoable());
        };
        assert!(log.undo(&mut x.world).expect("undone"));
        assert!(log.redo(&mut x.world).expect("redone"));
        let handle = x.world.entity(made).expect("alive");
        // A child the log gives it is undone before it. A child the game gives it stays.
        log.apply(&mut x.world, create(made))
            .expect("created a child");
        x.world.set_parent(x.g, Some(handle)).expect("no cycle");
        assert!(log.undo(&mut x.world).expect("the child's create undone"));
        let before = sorted(&x.world);
        let error = log.undo(&mut x.world).expect_err("g is its child");
        assert_eq!(error.code(), "ecs.has_children", "{error}");
        let says = format!(
            "can't undo create {made}: entity {} is its child",
            x.id(x.g)
        );
        assert!(error.to_string().starts_with(&says), "{error}");
        assert!(same_snapshots(&sorted(&x.world), &before));
        assert_eq!(children(&x.world, handle), [x.g]);
        assert_eq!(log.undoable(), None, "dropped");
        assert!(log.redo(&mut x.world).expect("the child redone"));
        assert_eq!(children(&x.world, handle).len(), 2);
        // Redoing a delete takes its subtree as it stands.
        let delete = Operation::Delete { entity: x.id(x.a) };
        log.apply(&mut x.world, delete).expect("deleted");
        assert!(log.undo(&mut x.world).expect("undone"));
        x.world.set_parent(x.s, Some(x.a)).expect("no cycle");
        assert!(log.redo(&mut x.world).expect("redone"));
        assert!(!x.world.contains(x.s), "taken with a");
        assert!(log.undo(&mut x.world).expect("undone"));
        assert_eq!(children(&x.world, x.a), [x.b, x.c, x.d, x.s]);
        assert_eq!(x.world.get::<Parent>(x.g), Some(&Parent(handle)));
        check_ids(&x.world);
        check_links(&x.world);
    }

    /// A draw never gives an entity an ID a delete keeps, like a living entity's ID. The stream
    /// reseeds instead, identically every run. The ID stays kept while any vacated slot holds it,
    /// even if a create took it meanwhile.
    #[test]
    fn a_draw_never_gives_an_id_a_delete_keeps() {
        // A scene saved by a world seeded alike. Its entity has the second draw's ID.
        let mut first = World::seeded(21);
        first.spawn(());
        let saved = first.spawn(Transform::IDENTITY);
        let text = first.save_scene(&[saved]).expect("saved");
        let id = first.id(saved).expect("alive");
        let mut world = World::seeded(21);
        let other = world.spawn(Transform::IDENTITY);
        let loaded = world.load_scene(&text).expect("loaded")[0];
        let mut log = Log::default();
        let delete = Operation::Delete { entity: id };
        log.apply(&mut world, delete).expect("deleted");
        // A create gives the ID to another entity, and an undo takes that entity out again. Two
        // slots keep the ID, and the operations after the undo drop the create, freeing one.
        let create = Operation::Create {
            entity: Some(id),
            parent: None,
            components: Vec::new(),
        };
        log.apply(&mut world, create).expect("created");
        assert!(log.undo(&mut world).expect("undone"));
        assert_eq!((log.kept(), vacated(&world)), (2, 2));
        let set = Operation::Set {
            entity: world.id(other).expect("alive"),
            component: "Transform".into(),
            path: "translation.x".to_owned(),
            value: Value::F64(1.0),
        };
        log.apply(&mut world, set.clone()).expect("set");
        log.apply(&mut world, set).expect("set");
        assert_eq!((log.kept(), vacated(&world)), (1, 1));
        // The stream's next draw is the ID kept: the draw reseeds instead.
        let spawned = world.spawn(());
        let mut stream = IdStream::new(21);
        stream.draw();
        assert_eq!(stream.draw(), id);
        stream.reseed();
        assert_eq!(world.id(spawned), Some(stream.draw()));
        // So the undo the log offers isn't refused.
        for _ in 0..2 {
            assert!(log.undo(&mut world).expect("a set undone"));
        }
        assert!(log.undo(&mut world).expect("the delete undone"));
        assert_eq!(world.entity(id), Some(loaded));
        assert_eq!((log.kept(), vacated(&world)), (0, 0));
        check_ids(&world);
        check_links(&world);
    }

    #[test]
    fn a_gestures_sets_are_one_entry() {
        let mut x = fixture();
        let mut log = Log::default();
        let f = x.id(x.f);
        let before = sorted(&x.world);
        for n in [1, 2, 3] {
            log.amend(&mut x.world, count(f, n)).expect("set");
        }
        assert_eq!(log.edits().len(), 1, "one field, one gesture");
        assert_eq!(log.undoable(), Some(&[count(f, 3)][..]));
        let byte = |n| set(f, "byte", Value::UInt(n));
        log.amend(&mut x.world, byte(9)).expect("set");
        assert_eq!(log.edits().len(), 1, "another field");
        log.seal();
        log.amend(&mut x.world, byte(10)).expect("set");
        assert_eq!(log.edits().len(), 2, "another gesture");
        log.apply(&mut x.world, count(f, 5)).expect("set");
        log.amend(&mut x.world, count(f, 6)).expect("set");
        assert_eq!(log.edits().len(), 4, "one applied, and one after it");
        while log.undo(&mut x.world).expect("undone") {}
        assert!(same_snapshots(&sorted(&x.world), &before));
        // A redone gesture sets its last values.
        assert!(log.redo(&mut x.world).expect("redone"));
        let all = x.world.get::<Everything>(x.f).expect("everything");
        assert_eq!((all.count, all.byte), (3, 9));
    }

    /// A set of `entity`'s `scale.x`.
    fn scale_x(entity: EntityId, x: f32) -> Operation {
        Operation::Set {
            entity,
            component: "Transform".into(),
            path: "scale.x".to_owned(),
            value: Value::F32(x),
        }
    }

    /// A drag of several entities round their middle turns each and carries all but one.
    #[test]
    fn a_gestures_sets_of_several_fields_and_entities_are_one_entry() {
        let mut x = fixture();
        let mut log = Log::default();
        let [r, s] = [x.r, x.s].map(|entity| x.id(entity));
        let carry = |entity, to: f64| Operation::Set {
            entity,
            component: "Transform".into(),
            path: "translation".to_owned(),
            value: Value::DVec3(DVec3::splat(to)),
        };
        let turned = |angle| rotate(r, Quat::from_rotation_z(angle));
        let before = sorted(&x.world);
        let mut after = Vec::new();
        for n in [2.0_f32, 3.0] {
            let turns = vec![turned(n), scale_x(s, n + 10.0)];
            log.amend_all(&mut x.world, turns).expect("set");
            log.amend(&mut x.world, carry(s, n.into())).expect("set");
            after = sorted(&x.world);
        }
        assert_eq!(log.edits().len(), 1, "one gesture");
        let last = [turned(3.0), scale_x(s, 13.0), carry(s, 3.0)];
        assert_eq!(log.undoable(), Some(&last[..]));
        assert!(log.undo(&mut x.world).expect("undone"));
        assert!(same_snapshots(&sorted(&x.world), &before), "all back");
        assert!(log.redo(&mut x.world).expect("redone"));
        assert!(same_snapshots(&sorted(&x.world), &after));
    }

    /// A gesture of any sets is one entry. It undoes to the world before it and redoes to the
    /// world after it, whichever of its fields hold one another, and put out one another's lamps.
    ///
    /// The entry's sets, in order, leave the fields as the gesture did, and are fewer than its own.
    /// They are the same in a world where the sets put out other lamps.
    #[test]
    fn a_gesture_of_fields_that_hold_one_another_undoes_and_redoes_whole() {
        const PATHS: [&str; 17] = [
            "",
            "offset",
            "offset.x",
            "offset.y",
            "turn",
            "turn.x",
            "turn.y",
            "inner",
            "inner.level",
            "form",
            "form.Circle.0",
            "form.Box.turn",
            "maybe",
            "maybe.level",
            "list",
            "list[0]",
            "list[2]",
        ];
        let mut rng = Rng(0x9e57);
        let mut joined = 0;
        for round in 0..150 {
            let mut x = fixture();
            x.world.register::<Lamp>().expect("described");
            // What sets give: the fields of these, which none of them changes.
            let given = [
                everything(),
                Everything {
                    offset: Vec3::splat(4.0),
                    turn: Quat::from_rotation_y(2.0),
                    form: Form::Circle(2.0),
                    maybe: Some(Inner {
                        level: 1,
                        name: "some".to_owned(),
                    }),
                    list: vec![5, 6, 7],
                    ..everything()
                },
                Everything {
                    turn: Quat::from_rotation_z(-3.0),
                    form: Form::Box {
                        size: Vec2::ONE,
                        turn: 0.5,
                    },
                    inner: Inner {
                        level: 0,
                        name: "third".to_owned(),
                    },
                    list: Vec::new(),
                    ..everything()
                },
            ];
            let given = given.map(|all| x.world.spawn(all));
            let start = [Form::Held(Handle(9)), Form::Point][rng.below(2)].clone();
            x.world.get_mut::<Everything>(x.f).expect("its own").form = start;
            let lamps = [true, false, true].map(|lit| x.world.spawn(lamp(lit)));
            let f = x.id(x.f);
            let set_of = |world: &World, rng: &mut Rng| {
                if rng.below(4) == 0 {
                    let (path, value) = match rng.below(2) {
                        0 => ("lit", Value::Bool(rng.below(3) > 0)),
                        _ => ("", lamp(rng.below(2) > 0).to_value()),
                    };
                    let entity = world.id(lamps[rng.below(3)]).expect("alive");
                    return Some(("Lamp", entity, path, value));
                }
                let path = PATHS[rng.below(PATHS.len())];
                let value = match path {
                    "turn.x" | "turn.y" => Value::F32(rng.below(7) as f32 - 3.0),
                    _ => (world.get_field(given[rng.below(3)], "Everything", path)).ok()?,
                };
                Some(("Everything", f, path, value))
            };
            let all = |world: &World| {
                let lit = lamps.map(|lamp| world.get::<Lamp>(lamp).cloned());
                (world.get::<Everything>(x.f).cloned(), lit)
            };
            let mut replayed = x.world.clone();
            // A world where code lit other lamps, as a playing copy's may.
            let mut played = x.world.clone();
            played
                .get_mut::<Lamp>(lamps[1])
                .expect("a lamp")
                .clone_from(&lamp(true));
            let before = all(&x.world);
            let (mut log, mut in_play) = (Log::default(), Log::default());
            let mut sets = 0;
            for _ in 0..30 {
                let Some((component, entity, path, value)) = set_of(&x.world, &mut rng) else {
                    continue;
                };
                let set = Operation::Set {
                    entity,
                    component: component.into(),
                    path: path.to_owned(),
                    value,
                };
                // Refused where the field isn't there now, or for a handle no value makes.
                let took = log.amend(&mut x.world, set.clone()).is_ok();
                assert_eq!(in_play.amend(&mut played, set).is_ok(), took);
                sets += usize::from(took);
            }
            let after = all(&x.world);
            assert_eq!(log.edits().len(), 1, "round {round}");
            assert_eq!(log.undoable(), in_play.undoable(), "round {round}");
            let kept = log.undoable().expect("an edit").to_vec();
            joined += sets - kept.len();
            for _ in 0..2 {
                assert!(log.undo(&mut x.world).expect("undone"), "round {round}");
                assert_eq!(all(&x.world), before, "round {round} undone: {kept:?}");
                assert!(log.redo(&mut x.world).expect("redone"), "round {round}");
                assert_eq!(all(&x.world), after, "round {round} redone: {kept:?}");
            }
            // Angles' sets, each of which changes the rotation's others, may be out of order.
            if kept.iter().all(|set| !set.to_string().contains("turn.")) {
                for mut set in kept {
                    replayed.apply(&mut set).expect("applied as it was");
                }
                assert_eq!(all(&replayed).0, after.0, "round {round} replayed");
            }
            log.clear(&mut x.world);
            check_ids(&x.world);
        }
        assert!(joined > 1_000, "{joined} joined");
    }

    /// A turn by one of a rotation's angles undoes to the very rotation it replaced. Where code has
    /// turned the entity since, only the angle goes back, so what code turned stays.
    ///
    /// The same rotation can read as other angles than those set, so one angle set back could leave
    /// another rotation.
    #[test]
    fn a_turn_by_one_angle_undoes_to_the_rotation_it_replaced() {
        use std::f32::consts::{FRAC_PI_2, PI};
        let mut x = fixture();
        let r = x.id(x.r);
        let turn = |axis: &str, angle| Operation::Set {
            entity: r,
            component: "Transform".into(),
            path: format!("rotation.{axis}"),
            value: Value::F32(angle),
        };
        let now = |world: &World| world.get::<Transform>(x.r).expect("a transform").rotation;
        let tilted = Quat::from_rotation_x(0.4);
        for (start, drag) in [
            (Quat::IDENTITY, &[PI][..]),
            (Quat::IDENTITY, &[2.0]),
            (tilted, &[FRAC_PI_2]),
            (tilted, &[0.5, 1.4, 1.8, 3.0]),
        ] {
            x.world.get_mut::<Transform>(x.r).expect("its own").rotation = start;
            let mut log = Log::default();
            for &angle in drag {
                log.amend(&mut x.world, turn("y", angle)).expect("turned");
            }
            let turned = now(&x.world);
            for _ in 0..2 {
                assert!(log.undo(&mut x.world).expect("undone"));
                assert_eq!(now(&x.world), start, "{drag:?}");
                assert!(log.redo(&mut x.world).expect("redone"));
                assert_eq!(now(&x.world), turned, "{drag:?}");
            }
        }
        // Code spins it about its parent's Z after each step. A set of Z is about that too, so then
        // it rolls about its own X.
        let start = Quat::from_euler(EulerRot::ZYX, 0.4, 0.2, 0.1).normalize();
        for drag in [
            &[("x", 0.0)][..],
            &[("x", 0.5), ("x", 2.0), ("x", PI)],
            &[("y", 2.0)],
            &[("y", 1.0), ("y", PI)],
            &[("y", 2.0), ("y", 2.5)],
            &[("y", FRAC_PI_2)],
            &[("z", 2.0)],
            &[("x", 2.0), ("y", -2.5), ("x", 0.5)],
        ] {
            let spun = |at: Quat| match drag[0].0 {
                "z" => at * Quat::from_rotation_x(0.8),
                _ => Quat::from_rotation_z(0.8) * at,
            };
            let spin = |world: &mut World| {
                let at = world.get_mut::<Transform>(x.r).expect("its own");
                at.rotation = spun(at.rotation).normalize();
            };
            let near = |world: &World, to: Quat, when: &str| {
                let off = now(world).angle_between(to);
                assert!(off < 5e-3, "{when} of {drag:?}: {off} off");
            };
            x.world.get_mut::<Transform>(x.r).expect("its own").rotation = start;
            let (mut log, mut before) = (Log::default(), start);
            for &(axis, angle) in drag {
                let set = turn(axis, angle);
                log.amend(&mut x.world, set).expect("turned");
                spin(&mut x.world);
                before = spun(before);
            }
            assert_eq!(log.edits().len(), 1);
            let mut after = now(&x.world);
            for _ in 0..2 {
                assert!(log.undo(&mut x.world).expect("undone"));
                near(&x.world, before, "the undo");
                spin(&mut x.world);
                (before, after) = (spun(before), spun(after));
                assert!(log.redo(&mut x.world).expect("redone"));
                near(&x.world, after, "the redo");
            }
        }
        // It may put back the whole rotation, so it's refused over another author's other angle.
        x.world.get_mut::<Transform>(x.r).expect("its own").rotation = tilted;
        let (mut ours, mut theirs) = (Log::default(), Log::default());
        ours.apply(&mut x.world, turn("y", 2.0)).expect("turned");
        theirs.apply(&mut x.world, turn("x", 0.1)).expect("turned");
        assert_eq!(code(ours.undo(&mut x.world)), Err(codes::OPS_OVERWRITES));
        assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert_eq!(now(&x.world), tilted);
    }

    #[test]
    fn amend_all_with_one_set_refused_changes_nothing() {
        let mut x = fixture();
        let mut log = Log::default();
        let [r, s] = [x.r, x.s].map(|entity| x.id(entity));
        let gone: EntityId = "0000000000000001".parse().expect("an ID");
        // A new entry: nothing applied, nothing logged, no gesture open.
        let before = sorted(&x.world);
        let refused = log.amend_all(&mut x.world, vec![scale_x(r, 2.0), scale_x(gone, 2.0)]);
        refused.expect_err("an entity that's gone");
        assert!(same_snapshots(&sorted(&x.world), &before));
        assert_eq!(log.edits().len(), 0);
        // Joining: the entry stays as it was; sets before the refused one are put back.
        log.amend_all(&mut x.world, vec![scale_x(r, 2.0), scale_x(s, 2.0)])
            .expect("set");
        let joined = sorted(&x.world);
        let tick = x.world.take_change_tick();
        let writes = x.world.component_writes.clone();
        let refused = log.amend_all(&mut x.world, vec![scale_x(s, 3.0), scale_x(gone, 3.0)]);
        refused.expect_err("an entity that's gone");
        assert!(same_snapshots(&sorted(&x.world), &joined));
        assert_eq!(x.world.component_writes, writes);
        assert!(!x.world.any_changed_since(tick));
        assert_eq!(log.edits().len(), 1);
        assert_eq!(
            log.undoable(),
            Some(&[scale_x(r, 2.0), scale_x(s, 2.0)][..])
        );
        // It still joins, and undoes whole.
        log.amend_all(&mut x.world, vec![scale_x(s, 4.0), scale_x(r, 4.0)])
            .expect("set");
        assert_eq!(log.edits().len(), 1);
        assert!(log.undo(&mut x.world).expect("undone"));
        assert!(same_snapshots(&sorted(&x.world), &before));
    }

    /// Undoing a gesture lights again every lamp its sets put out, though its first put none out.
    #[test]
    fn undoing_a_gesture_sets_back_the_exclusive_fields_its_later_sets_made_false() {
        let (mut world, lamps, _) = lamps();
        let c = world.id(lamps[2]).expect("alive");
        let light = |lit| Operation::Set {
            entity: c,
            component: "Lamp".into(),
            path: "lit".to_owned(),
            value: Value::Bool(lit),
        };
        let mut log = Log::default();
        for on in [false, true, false, true] {
            log.amend(&mut world, light(on)).expect("set");
        }
        assert_eq!(log.edits().len(), 1, "one gesture");
        assert_eq!(lit(&world, lamps), [false, false, true]);
        assert!(log.undo(&mut world).expect("undone"));
        assert_eq!(lit(&world, lamps), [true, true, false]);
        assert!(log.redo(&mut world).expect("redone"));
        assert_eq!(lit(&world, lamps), [false, false, true]);
    }

    #[test]
    fn an_undo_refused_drops_its_entry() {
        let mut x = fixture();
        let mut log = Log::default();
        let f = x.id(x.f);
        log.apply(&mut x.world, count(f, 1)).expect("set");
        let scale = scale_x(x.id(x.s), 2.0);
        log.apply(&mut x.world, scale).expect("set");
        x.world.despawn(x.s).expect("alive");
        let error = log.undo(&mut x.world).expect_err("its entity is gone");
        assert_eq!(error.code(), "ecs.no_entity", "{error}");
        let says = format!("can't undo set `Transform.scale.x` of {}: ", x.id(x.s));
        assert!(error.to_string().starts_with(&says), "{error}");
        assert_eq!(log.undoable(), Some(&[count(f, 1)][..]));
        assert_eq!(log.redoable(), None);
        assert!(log.undo(&mut x.world).expect("undone"));
        let all = x.world.get::<Everything>(x.f).expect("everything");
        assert_eq!(all.count, 42);
        // A delete's entry dropped this way frees the slots it kept.
        let delete = Operation::Delete { entity: x.id(x.c) };
        log.apply(&mut x.world, delete).expect("deleted");
        x.world.despawn(x.a).expect("alive");
        let undone = log.undo(&mut x.world).map_err(|error| error.code());
        assert_eq!(undone, Err(codes::ECS_NO_ENTITY));
        assert_eq!((log.kept(), vacated(&x.world)), (0, 0));
        check_ids(&x.world);
    }

    /// A multi-operation edit applies all or none, and undoes and redoes whole. An undo refused
    /// partway turns back what it undid.
    #[test]
    fn an_edits_operations_go_together() {
        let mut x = fixture();
        let mut log = Log::default();
        let f = x.id(x.f);
        let scale = scale_x(x.id(x.s), 2.0);
        let before = sorted(&x.world);
        let refused = log.apply_all(
            &mut x.world,
            vec![count(f, 5), scale.clone(), count(f, 200)],
        );
        let error = refused.expect_err("above its max");
        assert!(
            error.to_string().starts_with("operation 3, set "),
            "{error}"
        );
        assert!(same_snapshots(&sorted(&x.world), &before), "none applied");
        assert_eq!(log.edits().len(), 0);
        let delete = Operation::Delete { entity: x.id(x.c) };
        let edit = vec![count(f, 5), scale, delete];
        log.apply_all(&mut x.world, edit.clone()).expect("applied");
        assert_eq!(log.undoable(), Some(edit.as_slice()));
        let after = sorted(&x.world);
        assert!(log.undo(&mut x.world).expect("undone"));
        assert!(same_snapshots(&sorted(&x.world), &before));
        assert!(log.redo(&mut x.world).expect("redone"));
        assert!(same_snapshots(&sorted(&x.world), &after));
        // With the scale's entity gone, its undo is refused after the delete's undo. The delete's
        // undo then comes back out.
        x.world.despawn(x.s).expect("alive");
        let error = log.undo(&mut x.world).expect_err("s is gone");
        assert_eq!(error.code(), "ecs.no_entity", "{error}");
        assert!(!x.world.contains(x.c), "deleted again");
        let all = x.world.get::<Everything>(x.f).expect("everything");
        assert_eq!(all.count, 5);
        assert_eq!(log.undoable(), None, "dropped");
        assert_eq!((log.kept(), vacated(&x.world)), (0, 0));
        check_ids(&x.world);
        check_links(&x.world);
    }

    #[test]
    fn a_refused_batch_preserves_order_hooks_and_future_ids() {
        let x = fixture();
        let delete = Operation::Delete { entity: x.id(x.b) };
        let mut world = x.world;
        let script = world.declare("Spin", "", Vec::new()).expect("declared");
        let gone = world.spawn(());
        for entity in [x.b, x.c, gone] {
            world.add_default(entity, "Spin").expect("added");
            assert!(world.start(entity, script));
        }
        // One removal is already pending. Its free slot is the next create's.
        world.despawn(gone).expect("alive");
        let mut control = world.clone();
        let before = control.hash();
        assert_eq!(world.hash(), before);
        let version = world.version();
        let tick = world.take_change_tick();
        let mut log = Log::default();
        let bad = Operation::Create {
            entity: None,
            parent: None,
            components: vec![("Transform".into(), Value::Bool(true))],
        };
        log.apply(&mut world, bad).expect_err("not a transform");
        assert_eq!(world.hash(), before, "the refused create drew no ID");
        for edit in [
            vec![delete.clone(), delete.clone()],
            vec![EMPTY, EMPTY, delete.clone(), delete.clone()],
        ] {
            let error = log
                .apply_all(&mut world, edit)
                .expect_err("already deleted");
            assert_eq!(error.code(), codes::ECS_NO_ENTITY);
            assert_eq!(world.version(), version);
            assert_eq!(world.author_steps(), 0);
            assert!(!world.lived_since(tick));
            assert!(!world.any_changed_since(tick));
            assert_eq!(world.hash(), before);
            assert_eq!(world.hash_afresh(None), before);
            assert_eq!(world.slots(), control.slots());
            assert_eq!(world.table_row(x.b), control.table_row(x.b));
            let children = world.children(x.a).expect("alive");
            assert!(children.eq([x.b, x.c, x.d]));
            assert!(log.undoable().is_none());
            check_links(&world);
            check_ids(&world);
        }

        let mut other = Log::default();
        for (w, edits) in [(&mut world, &mut log), (&mut control, &mut other)] {
            edits.apply(w, EMPTY).expect("created");
            w.begin_tick();
            assert!(!w.start(x.b, script), "still started");
            let mut pending = crate::ecs::Gone::default();
            w.take_gone(script, &mut pending);
            assert!(pending.iter().map(|(e, ..)| e).eq([gone]));
        }
        assert_eq!(log.undoable(), other.undoable(), "same drawn ID");
        let id = log.undoable().expect("create")[0].entity().expect("ID");
        assert_eq!(world.entity(id), control.entity(id), "same handle");
        assert_eq!(world.hash(), control.hash());
    }

    #[test]
    fn a_structural_batch_publishes_hooks_once_and_preserves_queued_work() {
        let x = fixture();
        let delete = Operation::Delete { entity: x.id(x.b) };
        let mut world = x.world;
        let script = world.declare("Spin", "", Vec::new()).expect("declared");
        world.add_default(x.b, "Spin").expect("added");
        assert!(world.start(x.b, script));
        let serial = world.serial();
        world.deferred().despawn(x.g);
        let mut log = Log::default();
        log.apply_all(&mut world, vec![delete, EMPTY])
            .expect("applied");
        assert_eq!(world.serial(), serial);
        let mut pending = crate::ecs::Gone::default();
        world.take_gone(script, &mut pending);
        assert!(pending.iter().map(|(e, ..)| e).eq([x.b]));
        world.apply_deferred();
        assert!(!world.contains(x.g));
        assert!(log.undo(&mut world).expect("undone"));
        assert!(world.start(x.b, script), "the removal cleared its start");
    }

    /// A rotation that isn't a unit. A set refuses it, but code may store it: 2D physics leaves a
    /// body's rotation so when long spun.
    const DRIFTED: Quat = Quat::from_xyzw(0.0, 0.0, 0.6, 0.9);

    /// A set of `entity`'s rotation.
    fn rotate(entity: EntityId, rotation: Quat) -> Operation {
        Operation::Set {
            entity,
            component: "Transform".into(),
            path: "rotation".to_owned(),
            value: Value::Quat(rotation),
        }
    }

    /// Gives `entity` the rotation [`DRIFTED`], like code may.
    fn drift(world: &mut World, entity: Entity) {
        let transform = world.get_mut::<Transform>(entity).expect("a transform");
        transform.rotation = DRIFTED;
    }

    /// Whether `entity`'s rotation is `rotation`, bit for bit.
    fn rotated(world: &World, entity: Entity, rotation: Quat) -> bool {
        let transform = world.get::<Transform>(entity).expect("a transform");
        let bits = |rotation: Quat| rotation.to_array().map(f32::to_bits);
        bits(transform.rotation) == bits(rotation)
    }

    /// An edit refused partway rolls back earlier operations exactly: bit for bit, so the hash is
    /// unchanged.
    ///
    /// That holds even where code stored what a set refuses (a non-unit rotation, a count above
    /// its max).
    #[test]
    fn an_edit_refused_partway_rolls_back_what_code_stored_that_a_set_refuses() {
        let mut x = fixture();
        let mut log = Log::default();
        let [r, f] = [x.r, x.f].map(|entity| x.id(entity));
        drift(&mut x.world, x.r);
        let all = x.world.get_mut::<Everything>(x.f).expect("everything");
        all.count = 200;
        let before = x.world.hash();
        let tick = x.world.take_change_tick();
        let writes = x.world.component_writes.clone();
        let edit = vec![rotate(r, Quat::IDENTITY), count(f, 5), count(f, 101)];
        let refused = log.apply_all(&mut x.world, edit);
        let error = refused.expect_err("above its max");
        assert_eq!(error.code(), "reflect.out_of_range", "{error}");
        assert!(error.to_string().starts_with("operation 3, "), "{error}");
        assert_eq!(x.world.hash(), before);
        assert_eq!(x.world.component_writes, writes);
        assert!(!x.world.any_changed_since(tick));
        assert!(!x.world.entity_changed_since(x.r, tick));
        assert!(rotated(&x.world, x.r, DRIFTED));
        let all = x.world.get::<Everything>(x.f).expect("everything");
        assert_eq!(all.count, 200);
        assert_eq!(log.edits().len(), 0);
    }

    /// A refused append rolls back the edit before it exactly, even where code stored what a set
    /// refuses. If the world has moved on and refuses that roll back, the edit stays applied and
    /// logged.
    #[test]
    fn an_append_refused_rolls_back_the_edit_before_it_exactly() {
        let mut x = fixture();
        let mut log = Log::default();
        let [r, c, f] = [x.r, x.c, x.f].map(|entity| x.id(entity));
        drift(&mut x.world, x.r);
        let before = x.world.hash();
        let edit = vec![rotate(r, Quat::IDENTITY)];
        log.apply_all(&mut x.world, edit).expect("applied");
        let refused = log.append(&mut x.world, vec![count(f, 101)]);
        let error = refused.expect_err("above its max");
        assert_eq!(error.code(), "reflect.out_of_range", "{error}");
        assert_eq!(x.world.hash(), before);
        assert!(rotated(&x.world, x.r, DRIFTED));
        assert_eq!(log.edits().len(), 0, "dropped");
        // Once its taken entity's parent is gone, the edit's delete can't be rolled back. The set
        // rolled back before it is turned back.
        let edit = vec![Operation::Delete { entity: c }, rotate(r, Quat::IDENTITY)];
        log.apply_all(&mut x.world, edit.clone()).expect("applied");
        x.world.despawn(x.a).expect("alive");
        let before = x.world.hash();
        let refused = log.append(&mut x.world, vec![count(f, 101)]);
        let error = refused.expect_err("above its max");
        assert_eq!(error.code(), "reflect.out_of_range", "{error}");
        assert_eq!(x.world.hash(), before);
        assert!(rotated(&x.world, x.r, Quat::IDENTITY));
        assert_eq!(log.undoable(), Some(edit.as_slice()), "kept");
        assert_eq!((log.kept(), vacated(&x.world)), (1, 1));
        check_ids(&x.world);
        check_links(&x.world);
    }

    /// A refused append gives back what the edit it rolls back had replaced: the redos, with their
    /// slots, IDs and handles. Otherwise the log's next step lets those go.
    #[test]
    fn an_append_refused_gives_back_what_its_edit_replaced() {
        let mut x = fixture();
        let mut log = Log::default();
        let f = x.id(x.f);
        let before = sorted(&x.world);
        log.apply(&mut x.world, EMPTY).expect("created");
        let made = log.undoable().expect("a create")[0].entity();
        let made = made.expect("its ID");
        let handle = x.world.entity(made).expect("alive");
        log.apply(&mut x.world, count(f, 1)).expect("set");
        let after = sorted(&x.world);
        let undo_both = |log: &mut Log, world: &mut World| {
            assert!(log.undo(world).expect("undone"));
            assert!(log.undo(world).expect("undone"));
        };
        undo_both(&mut log, &mut x.world);
        // Two rounds, then one refused.
        log.apply(&mut x.world, EMPTY).expect("created");
        assert_eq!(log.redoable(), None);
        assert_eq!((log.kept(), vacated(&x.world)), (1, 1), "held");
        log.append(&mut x.world, vec![count(f, 2)])
            .expect("appended");
        let refused = log.append(&mut x.world, vec![count(f, 101)]);
        refused.expect_err("above its max");
        assert!(same_snapshots(&sorted(&x.world), &before));
        assert_eq!((log.edits().len(), log.undone().len()), (0, 2));
        assert_eq!((log.kept(), vacated(&x.world)), (1, 1));
        assert!(log.redo(&mut x.world).expect("the create redone"));
        assert_eq!(x.world.entity(made), Some(handle));
        assert!(log.redo(&mut x.world).expect("the set redone"));
        assert!(same_snapshots(&sorted(&x.world), &after));
        // A gesture given back goes on no more: a set is an edit of its own, which replaces redos.
        log.amend(&mut x.world, count(f, 5)).expect("set");
        log.seal();
        log.amend(&mut x.world, count(f, 6)).expect("set");
        assert!(log.undo(&mut x.world).expect("undone"));
        log.amend(&mut x.world, count(f, 7)).expect("set");
        let refused = log.append(&mut x.world, vec![count(f, 101)]);
        refused.expect_err("above its max");
        let edits = log.edits().len();
        assert_eq!(log.undone().len(), 1);
        log.amend(&mut x.world, count(f, 8)).expect("set");
        assert_eq!((log.edits().len(), log.undone().len()), (edits + 1, 0));
        // The log's next step lets them go, whichever it is, and so does a late append.
        type Step = fn(&mut Log, &mut World, EntityId);
        let steps: [Step; 5] = [
            |log, world, f| log.apply(world, count(f, 4)).expect("set"),
            |log, world, f| log.amend(world, count(f, 4)).expect("joined"),
            |log, world, _| assert!(log.undo(world).expect("undone")),
            |log, world, f| {
                world.begin_tick();
                let late = log.append(world, vec![count(f, 4)]);
                assert_eq!(late.expect_err("late").code(), codes::OPS_LATE_APPEND);
            },
            |log, world, _| log.clear(world),
        ];
        for step in steps {
            log.apply(&mut x.world, EMPTY).expect("created");
            log.apply(&mut x.world, EMPTY).expect("created");
            undo_both(&mut log, &mut x.world);
            log.amend(&mut x.world, count(f, 3)).expect("set");
            assert_eq!((log.kept(), vacated(&x.world)), (2, 2), "held");
            // A refused edit changes nothing, and an append may still come.
            let refused = log.apply(&mut x.world, count(f, 101));
            refused.expect_err("above its max");
            assert_eq!((log.kept(), vacated(&x.world)), (2, 2), "held");
            step(&mut log, &mut x.world, f);
            assert_eq!((log.kept(), vacated(&x.world)), (0, 0), "let go");
        }
        check_ids(&x.world);
        check_links(&x.world);
    }

    /// An append after a tick began, or after another log's edit, is refused and changes nothing.
    /// Its roll back would take back what the tick or the edit did. The edit stays.
    #[test]
    fn an_append_late_is_refused_and_changes_nothing() {
        let mut x = fixture();
        let mut log = Log::default();
        let mut theirs = Log::default();
        let [r, f] = [x.r, x.f].map(|entity| x.id(entity));
        let edit = vec![rotate(r, Quat::IDENTITY)];
        log.apply_all(&mut x.world, edit.clone()).expect("applied");
        // A tick's code turns the entity on.
        x.world.begin_tick();
        drift(&mut x.world, x.r);
        let before = x.world.hash();
        let refused = log.append(&mut x.world, vec![count(f, 101)]);
        let error = refused.expect_err("a tick began between");
        assert_eq!(error.code(), "ops.late_append", "{error}");
        assert_eq!(x.world.hash(), before);
        assert!(rotated(&x.world, x.r, DRIFTED), "the tick's turn stays");
        assert_eq!(log.undoable(), Some(edit.as_slice()), "kept");
        // Another log's edit between.
        log.apply_all(&mut x.world, edit.clone()).expect("applied");
        theirs.apply(&mut x.world, count(f, 7)).expect("applied");
        let before = x.world.hash();
        let refused = log.append(&mut x.world, vec![count(f, 8)]);
        let error = refused.expect_err("another log's edit between");
        assert_eq!(error.code(), "ops.late_append", "{error}");
        assert_eq!(x.world.hash(), before);
        // Just after, it joins the edit.
        log.apply_all(&mut x.world, edit.clone()).expect("applied");
        log.append(&mut x.world, vec![count(f, 9)])
            .expect("appended");
        let joined = [edit, vec![count(f, 9)]].concat();
        assert_eq!(log.undoable(), Some(joined.as_slice()));
        log.clear(&mut x.world);
        theirs.clear(&mut x.world);
    }

    /// An undo refused partway turns back what it undid exactly, even if code has since stored
    /// what a set refuses. The rotation returns bit for bit.
    #[test]
    fn an_undo_refused_partway_turns_back_what_code_stored_exactly() {
        let mut x = fixture();
        let mut log = Log::default();
        let [r, c] = [x.r, x.c].map(|entity| x.id(entity));
        let edit = vec![
            Operation::Delete { entity: c },
            rotate(r, Quat::from_rotation_z(0.5)),
        ];
        log.apply_all(&mut x.world, edit).expect("applied");
        drift(&mut x.world, x.r);
        // The delete's undo is refused, after the set's.
        x.world.despawn(x.a).expect("alive");
        let before = x.world.hash();
        let error = log.undo(&mut x.world).expect_err("c's parent is gone");
        assert_eq!(error.code(), "ecs.no_entity", "{error}");
        assert_eq!(x.world.hash(), before);
        assert!(rotated(&x.world, x.r, DRIFTED));
        assert_eq!(log.undoable(), None, "dropped");
        assert_eq!((log.kept(), vacated(&x.world)), (0, 0));
        check_ids(&x.world);
    }

    #[test]
    fn clearing_the_log_frees_what_it_kept() {
        let mut x = fixture();
        let mut log = Log::default();
        let delete = Operation::Delete { entity: x.id(x.a) };
        log.apply(&mut x.world, delete).expect("deleted");
        log.apply(&mut x.world, EMPTY).expect("created");
        log.undo(&mut x.world).expect("undone");
        assert_eq!((log.kept(), vacated(&x.world)), (6, 6));
        log.clear(&mut x.world);
        assert_eq!((log.kept(), vacated(&x.world)), (0, 0));
        assert_eq!((log.undoable(), log.redoable()), (None, None));
    }

    /// Past `MOST_DONE` entries done, the oldest goes and frees what it kept. Places count on from
    /// the first ever done.
    #[test]
    fn a_log_keeps_its_last_entries_done_and_frees_the_oldest() {
        let mut world = World::default();
        let mut log = Log::default();
        let deleted = world.spawn(Transform::IDENTITY);
        let delete = Operation::Delete {
            entity: world.id(deleted).expect("alive"),
        };
        log.apply(&mut world, delete).expect("deleted");
        let kept = log.kept();
        assert!(kept > 0, "a delete keeps its entity");
        let entity = world.spawn(Transform::IDENTITY);
        let id = world.id(entity).expect("alive");
        for x in 0..MOST_DONE {
            let set = Operation::Set {
                entity: id,
                component: "Transform".into(),
                path: "translation.x".to_owned(),
                value: Value::F64(x as f64),
            };
            log.apply(&mut world, set).expect("set");
        }
        assert_eq!((log.edits().len(), log.first()), (MOST_DONE, 1));
        assert_eq!(log.kept(), 0, "the delete went, and what it kept with it");
        assert_eq!(vacated(&world), 0);
        // The oldest kept is the first set, and undo still steps back from the last.
        assert!(log.undo(&mut world).expect("undone"));
        assert_eq!(log.edits().len() + log.undone().len(), MOST_DONE);
    }

    /// The scene of every entity of `world`. `None` if one refers to an entity that isn't alive,
    /// like one whose target a delete took, until the delete is undone.
    fn saved(world: &World) -> Option<String> {
        let roots = world.entities(None).expect("every entity");
        let roots = roots.filter(|&entity| world.get::<Parent>(entity).is_none());
        match world.save_scene(&roots.collect::<Vec<Entity>>()) {
            Ok(text) => Some(text),
            Err(error) => {
                assert_eq!(error.code(), "ecs.no_entity", "{error}");
                let mut targets = world.query::<&Everything>().filter_map(|all| all.target);
                assert!(targets.any(|target| !world.contains(target)), "{error}");
                None
            }
        }
    }

    /// What a random operation may be refused with.
    const REFUSED: [&str; 8] = [
        "ecs.id_taken",
        "ecs.parent_cycle",
        "reflect.duplicate_component",
        "reflect.has_component",
        "reflect.missing_component",
        "reflect.opaque",
        "reflect.out_of_range",
        "reflect.read_only",
    ];

    /// The component types a value gives an entity, and those it never does (refused).
    const MADE: [&str; 3] = ["Transform", "Sprite", "Everything"];
    const UNMADE: [&str; 2] = ["Sealed", "Parent"];

    /// A component of type `name` and its value, refused now and then. The refused ones are
    /// `Everything`'s above its count's max, and those of `UNMADE`.
    fn component(
        name: &'static str,
        rng: &mut Rng,
        living: &[Entity],
        step: usize,
    ) -> (Ident, Value) {
        let value = match name {
            "Transform" => Transform {
                translation: DVec3::new(f64::from(step as f32), -0.0, 1.0),
                ..Transform::IDENTITY
            }
            .to_value(),
            "Sprite" => Sprite {
                color: Vec4::new(0.5, 0.25, 1.0, 1.0),
                ..Sprite::default()
            }
            .to_value(),
            "Everything" => {
                let target = rng.below(2) == 0 && !living.is_empty();
                let target = target.then(|| living[rng.below(living.len())]);
                let all = Everything {
                    target,
                    count: rng.below(120) as u8,
                    ..everything()
                };
                all.to_value()
            }
            "Sealed" => Value::Opaque,
            _ => Value::Struct(Vec::new()),
        };
        (name.into(), value)
    }

    /// Mostly one of `likely`, if there are any. Otherwise any type, as likely to be refused.
    fn name(rng: &mut Rng, likely: &[&'static str]) -> &'static str {
        if !likely.is_empty() && rng.below(5) != 0 {
            return likely[rng.below(likely.len())];
        }
        let any = [MADE.as_slice(), &UNMADE].concat();
        any[rng.below(any.len())]
    }

    /// The first entity whose `Everything` targets one `gone` says is, and that one.
    fn referring(world: &World, gone: impl Fn(Entity) -> bool) -> Option<Entity> {
        let mut all = world.query::<(Entity, &Everything)>();
        let found = all.find(|(_, all)| all.target.is_some_and(&gone));
        found.map(|(entity, _)| entity)
    }

    /// A random operation on `world`'s living entities, mostly one that applies.
    ///
    /// A reference a delete leaves dangling keeps the world from saving. Such a reference is
    /// mostly avoided, and set to `None` soon after, so the scene shows most steps.
    pub(in super::super) fn random(world: &World, rng: &mut Rng, step: usize) -> Operation {
        let living: Vec<Entity> = world.entities(None).expect("every entity").collect();
        let id = |entity| world.id(entity).expect("alive");
        let pick = |rng: &mut Rng| living[rng.below(living.len())];
        let unset = |referrer| Operation::Set {
            entity: id(referrer),
            component: "Everything".into(),
            path: "target".to_owned(),
            value: Value::Option(None),
        };
        if let Some(referrer) = referring(world, |target| !world.contains(target))
            && rng.below(2) == 0
        {
            return unset(referrer);
        }
        if living.is_empty() || rng.below(10) < 3 {
            let entity = match rng.below(4) {
                0 => {
                    let fresh = format!("{:016x}", splitmix64(&mut rng.0) | 1);
                    Some(fresh.parse().expect("an ID"))
                }
                // Taken.
                1 if !living.is_empty() && rng.below(3) == 0 => Some(id(pick(rng))),
                _ => None,
            };
            let parent = rng.below(2) == 0 && !living.is_empty();
            let parent = parent.then(|| id(pick(rng)));
            let mut names: Vec<&'static str> =
                MADE.into_iter().filter(|_| rng.below(2) == 0).collect();
            if rng.below(8) == 0 {
                // Refused: a type given twice, or one no value makes.
                names.push(name(rng, &[]));
            }
            let components = names
                .into_iter()
                .map(|name| component(name, rng, &living, step));
            return Operation::Create {
                entity,
                parent,
                components: components.collect(),
            };
        }
        let subject = pick(rng);
        let has: Vec<&str> = world.components_of(subject).expect("alive").collect();
        let entity = id(subject);
        match rng.below(7) {
            0 => {
                let taken = world.subtree(subject);
                let into = |target: Entity| taken.iter().any(|&(entity, _)| entity == target);
                let referrer = referring(world, into).filter(|outside| !into(*outside));
                match referrer {
                    Some(referrer) if rng.below(5) != 0 => unset(referrer),
                    _ => Operation::Delete { entity },
                }
            }
            1 => {
                let lacks: Vec<&'static str> = MADE
                    .into_iter()
                    .filter(|name| !has.contains(name))
                    .collect();
                let (component, value) = component(name(rng, &lacks), rng, &living, step);
                Operation::Add {
                    entity,
                    component,
                    value,
                }
            }
            2 => {
                let own: Vec<&'static str> =
                    MADE.into_iter().filter(|name| has.contains(name)).collect();
                let component = name(rng, &own).into();
                Operation::Remove { entity, component }
            }
            3..=5 => {
                let float = match rng.below(3) {
                    0 => -0.0,
                    1 => f32::NAN,
                    _ => step as f32 * 0.5,
                };
                let target = rng.below(3) != 0;
                let target = target.then(|| Box::new(Value::Entity(pick(rng))));
                let sets = [
                    ("Transform", "translation.x", Value::F64(f64::from(float))),
                    ("Transform", "scale", Value::Vec3(Vec3::splat(float))),
                    ("Everything", "target", Value::Option(target)),
                    // Above its max now and then.
                    ("Everything", "count", Value::UInt(rng.below(120) as u64)),
                    ("Sprite", "color", Value::Vec4(Vec4::splat(0.25))),
                    // Whole, opaque parts given as `Opaque`.
                    (
                        "Transform",
                        "",
                        component("Transform", rng, &living, step).1,
                    ),
                    ("Sprite", "", component("Sprite", rng, &living, step).1),
                    (
                        "Everything",
                        "",
                        component("Everything", rng, &living, step).1,
                    ),
                ];
                let mut sets = Vec::from(sets);
                // Mostly of a component it has.
                if rng.below(5) != 0 && sets.iter().any(|set| has.contains(&set.0)) {
                    sets.retain(|set| has.contains(&set.0));
                }
                let (component, path, value) = sets.swap_remove(rng.below(sets.len()));
                Operation::Set {
                    entity,
                    component: component.into(),
                    path: path.to_owned(),
                    value,
                }
            }
            _ => {
                let parent = rng.below(4) != 0;
                let parent = parent.then(|| id(pick(rng)));
                Operation::Reparent { entity, parent }
            }
        }
    }

    /// Random operations through the log, with some undos and redos, then all undone.
    ///
    /// Going back, the scene (byte for byte) and content hash match their state before each
    /// operation. At the end they match the start, and so does every entity (opaque parts
    /// included) by its handle.
    #[test]
    fn undoing_a_log_of_random_operations_gives_back_the_scene_and_its_content_hash() {
        let mut x = fixture();
        let start = saved(&x.world).expect("the start saves");
        let start_sorted = sorted(&x.world);
        let start_content = x.world.hash().content;
        let world = &mut x.world;
        let mut log = Log::default();
        let mut rng = Rng(11);
        // The scene, where it saved, and the content hash, before each entry done.
        let mut before: Vec<(Option<String>, u64)> = Vec::new();
        let mut applied = 0;
        for step in 0..1000 {
            if rng.below(8) == 0 && !before.is_empty() {
                let now = (saved(world), world.hash().content);
                let mut undone = Vec::new();
                for _ in 0..1 + rng.below(before.len().min(6)) {
                    let stepped = log.undo(world);
                    assert!(stepped.unwrap_or_else(|error| panic!("step {step}: {error}")));
                    let (text, content) = before.pop().expect("an entry");
                    assert_eq!(saved(world), text, "step {step}");
                    assert_eq!(world.hash().content, content, "step {step}: the content");
                    undone.push((text, content));
                }
                while let Some(entry) = undone.pop() {
                    let stepped = log.redo(world);
                    assert!(stepped.unwrap_or_else(|error| panic!("step {step}: {error}")));
                    before.push(entry);
                }
                assert_eq!((saved(world), world.hash().content), now, "step {step}");
            } else {
                let operation = random(world, &mut rng, step);
                let said = operation.to_string();
                let (text, version) = (saved(world), world.version());
                let content = world.hash().content;
                match log.apply(world, operation) {
                    Ok(()) => {
                        before.push((text, content));
                        applied += 1;
                    }
                    Err(error) => {
                        let code = error.code();
                        assert!(
                            REFUSED.contains(&code.as_str()),
                            "step {step}, {said}: {error}"
                        );
                        assert_eq!(saved(world), text, "step {step}, {said}");
                        assert_eq!(world.hash().content, content, "step {step}, {said}");
                        assert_eq!(world.version(), version, "step {step}, {said}");
                    }
                }
            }
            check_ids(world);
            check_links(world);
            assert_eq!(vacated(world), log.kept(), "step {step}");
        }
        // Most steps change the world rather than being refused.
        assert!(applied > 500, "{applied} applied");
        let last = (saved(world), world.hash().content);
        while let Some((text, content)) = before.pop() {
            assert!(log.undo(world).expect("undone"));
            assert_eq!(saved(world), text);
            assert_eq!(world.hash().content, content);
        }
        assert!(!log.undo(world).expect("nothing to undo"));
        assert_eq!(saved(world).as_deref(), Some(start.as_str()));
        assert_eq!(world.hash().content, start_content);
        assert!(same_snapshots(&sorted(world), &start_sorted));
        let sprite = world.get::<Sprite>(x.a).expect("a sprite");
        assert_eq!(sprite.texture, Some(x.texture));
        let all = world.get::<Everything>(x.f).expect("everything");
        assert_eq!(all.handle, Handle(99));
        assert_eq!(world.get::<Sealed>(x.g), Some(&Sealed(5)));
        for _ in 0..applied {
            assert!(log.redo(world).expect("redone"));
        }
        assert!(!log.redo(world).expect("nothing to redo"));
        assert_eq!((saved(world), world.hash().content), last);
        log.clear(world);
        assert_eq!(vacated(world), 0);
        check_ids(world);
        check_links(world);
    }

    /// A log copy rebound to a world copy steps there like the log does in the world.
    ///
    /// The log is of random operations, some undone, and the world copy is taken at the same
    /// state. After each step the worlds hash alike, and each keeps its log's slots, which
    /// clearing frees. An unbound copy is refused there as another world's and changes nothing.
    #[test]
    fn a_log_copied_for_a_copy_of_its_world_steps_there_as_the_log_does_in_the_world() {
        let mut x = fixture();
        let world = &mut x.world;
        let mut log = Log::default();
        let mut rng = Rng(13);
        for step in 0..400 {
            let operation = random(world, &mut rng, step);
            let _ = log.apply(world, operation);
            if rng.below(4) == 0 {
                let _ = log.undo(world);
            }
        }
        let mut copy = world.clone();
        let mut unbound = log.copied();
        let mut copied = log.copied();
        copied.rebind(world.serial(), copy.serial());
        let (mut stepped, mut given_back) = (0, 0);
        for step in 0..400 {
            let (ours, theirs) = match rng.below(4) {
                0 => (log.undo(world), copied.undo(&mut copy)),
                1 => (log.redo(world), copied.redo(&mut copy)),
                2 => {
                    let operation = vec![random(world, &mut rng, 1000 + step)];
                    let replaced = log.replaced();
                    let theirs = copied.append(&mut copy, operation.clone());
                    let ours = log.append(world, operation);
                    if ours.is_err() && replaced > 0 && log.undone().len() == replaced {
                        given_back += 1;
                    }
                    (ours.map(|()| true), theirs.map(|()| true))
                }
                _ => {
                    let operation = random(world, &mut rng, 1000 + step);
                    let theirs = copied.apply(&mut copy, operation.clone());
                    (
                        log.apply(world, operation).map(|()| true),
                        theirs.map(|()| true),
                    )
                }
            };
            let code = |done: Result<bool>| done.map_err(|error| error.code().to_string());
            let (ours, theirs) = (code(ours), code(theirs));
            assert_eq!(ours, theirs, "step {step}");
            stepped += usize::from(ours == Ok(true));
            assert_eq!(world.hash(), copy.hash(), "step {step}");
            assert_eq!(vacated(world), log.kept(), "step {step}");
            assert_eq!(vacated(&copy), copied.kept(), "step {step}");
        }
        assert!(stepped > 100, "{stepped} steps taken");
        assert!(given_back > 0, "a refused append gave back redos");
        assert!(log.kept() > 0, "slots kept, which the copy keeps too");
        let hash = copy.hash();
        let refused = unbound.undo(&mut copy).map_err(|error| error.code());
        assert_eq!(refused, Err(codes::OPS_OTHER_WORLD));
        assert_eq!(copy.hash(), hash);
        log.clear(world);
        copied.clear(&mut copy);
        assert_eq!((vacated(world), vacated(&copy)), (0, 0));
        check_ids(&copy);
        check_links(&copy);
    }

    /// `entity`'s `Everything.count`.
    fn count_of(world: &World, entity: Entity) -> Value {
        world
            .get_field(entity, "Everything", "count")
            .expect("a count")
    }

    #[test]
    fn undo_protects_added_components_and_equivalent_index_paths() {
        let mut x = fixture();
        let (mut a, mut b) = (Log::default(), Log::default());
        a.apply(&mut x.world, EMPTY).unwrap();
        let id = a.undoable().unwrap()[0].entity().unwrap();
        let add = Operation::Add {
            entity: id,
            component: "Everything".into(),
            value: everything().to_value(),
        };
        b.apply(&mut x.world, add).unwrap();
        assert_eq!(code(a.undo(&mut x.world)), Err(codes::OPS_OVERWRITES));
        b.undo(&mut x.world).unwrap();
        a.undo(&mut x.world).unwrap();

        let f = x.id(x.f);
        a.apply(&mut x.world, set(f, "rect[1].y", Value::F32(2.0)))
            .unwrap();
        b.apply(&mut x.world, set(f, "rect[01].y", Value::F32(3.0)))
            .unwrap();
        assert_eq!(code(a.undo(&mut x.world)), Err(codes::OPS_OVERWRITES));
        b.undo(&mut x.world).unwrap();
        a.undo(&mut x.world).unwrap();
    }

    /// What `stepped` did, or its refusal's code.
    fn code(stepped: Result<bool>) -> std::result::Result<bool, gg_diag::Code> {
        stepped.map_err(|error| error.code())
    }

    /// An author's undo that would put its value back over another's later set is refused and
    /// kept, naming them. Their undo first lets it through.
    #[test]
    fn an_undo_over_another_authors_later_set_is_refused_and_kept() {
        let mut x = fixture();
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let f = x.id(x.f);
        let start = count_of(&x.world, x.f);
        ours.apply(&mut x.world, count(f, 1)).expect("applied");
        theirs.apply(&mut x.world, count(f, 2)).expect("applied");
        let refused = ours.undo(&mut x.world).expect_err("over theirs");
        let message = refused.to_string();
        assert_eq!(refused.code(), "ops.overwrites", "{message}");
        let named = format!("`editor` has set `Everything.count` of {f} since");
        assert!(message.contains(&named), "{message}");
        assert_eq!(count_of(&x.world, x.f), Value::UInt(2));
        assert_eq!(ours.undoable(), Some(&[count(f, 1)][..]), "kept");
        assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), Value::UInt(1));
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), start);
        // A log of no name is another author.
        let mut unnamed = Log::default();
        ours.apply(&mut x.world, count(f, 3)).expect("applied");
        unnamed.apply(&mut x.world, count(f, 4)).expect("applied");
        let refused = ours
            .undo(&mut x.world)
            .expect_err("over theirs")
            .to_string();
        assert!(refused.contains("another author has set"), "{refused}");
    }

    /// What code changes, like a game's ticks, refuses no undo. Another author's set of another
    /// field refuses none either. A set of a field within the one set, or around it, refuses.
    #[test]
    fn only_another_authors_set_of_the_field_or_within_it_refuses() {
        let mut x = fixture();
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let f = x.id(x.f);
        let start = count_of(&x.world, x.f);
        ours.apply(&mut x.world, count(f, 1)).expect("applied");
        let changed = x
            .world
            .set_field(x.f, "Everything", "count", &Value::UInt(7));
        changed.expect("code's set");
        theirs
            .apply(&mut x.world, set(f, "weight", Value::F64(2.0)))
            .expect("applied");
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), start);
        assert_eq!(
            x.world.get::<Everything>(x.f).expect("everything").weight,
            2.0
        );
        let before = sorted(&x.world);
        let (whole, part) = (Vec3::ONE.to_value(), Value::F32(5.0));
        for (ours_at, ours_value, theirs_at, theirs_value) in [
            ("offset", whole.clone(), "offset.x", part.clone()),
            ("offset.x", part, "offset", whole),
        ] {
            ours.apply(&mut x.world, set(f, ours_at, ours_value))
                .expect("applied");
            theirs
                .apply(&mut x.world, set(f, theirs_at, theirs_value))
                .expect("applied");
            let changed = sorted(&x.world);
            let refused = code(ours.undo(&mut x.world));
            assert_eq!(
                refused,
                Err(codes::OPS_OVERWRITES),
                "{ours_at} under {theirs_at}"
            );
            assert!(same_snapshots(&sorted(&x.world), &changed));
            assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
            assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
            assert!(same_snapshots(&sorted(&x.world), &before));
        }
    }

    /// A forced undo puts its value back over another author's later set, and the field then holds
    /// its own. Their undo is refused, and its redo goes through, putting back what it replaced.
    #[test]
    fn a_forced_undo_goes_over_another_authors_set_and_holds_the_field() {
        let mut x = fixture();
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let f = x.id(x.f);
        let start = count_of(&x.world, x.f);
        ours.apply(&mut x.world, count(f, 1)).expect("applied");
        theirs.apply(&mut x.world, count(f, 2)).expect("applied");
        assert_eq!(code(ours.undo_forced(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), start);
        let refused = theirs
            .undo(&mut x.world)
            .expect_err("over ours")
            .to_string();
        assert!(refused.contains("`gg` has set"), "{refused}");
        assert_eq!(code(ours.redo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), Value::UInt(2));
    }

    /// A redo over another author's set made since its undo is refused and kept, until they undo
    /// theirs.
    #[test]
    fn a_redo_over_another_authors_later_set_is_refused_and_kept() {
        let mut x = fixture();
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let f = x.id(x.f);
        ours.apply(&mut x.world, count(f, 1)).expect("applied");
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        theirs.apply(&mut x.world, count(f, 2)).expect("applied");
        assert_eq!(code(ours.redo(&mut x.world)), Err(codes::OPS_OVERWRITES));
        assert_eq!(ours.redoable(), Some(&[count(f, 1)][..]), "kept");
        assert_eq!(count_of(&x.world, x.f), Value::UInt(2));
        assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
        assert_eq!(code(ours.redo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), Value::UInt(1));
    }

    /// An undo that takes away a component, or entities, with a field another author set since
    /// is refused. So is another author's undo under a gesture that went on after it.
    #[test]
    fn taking_out_what_another_author_set_is_refused() {
        let mut x = fixture();
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let r = x.id(x.r);
        let add = Operation::Add {
            entity: r,
            component: "Everything".into(),
            value: everything().to_value(),
        };
        ours.apply(&mut x.world, add).expect("applied");
        theirs.apply(&mut x.world, count(r, 3)).expect("applied");
        assert_eq!(code(ours.undo(&mut x.world)), Err(codes::OPS_OVERWRITES));
        assert_eq!(count_of(&x.world, x.r), Value::UInt(3));
        assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert!(x.world.get::<Everything>(x.r).is_none());
        let create = Operation::Create {
            entity: None,
            parent: Some(r),
            components: vec![("Transform".into(), Transform::IDENTITY.to_value())],
        };
        ours.apply(&mut x.world, create).expect("applied");
        let made = ours
            .undoable()
            .and_then(|edit| edit[0].entity())
            .expect("an ID");
        let scale = scale_x(made, 2.0);
        theirs.apply(&mut x.world, scale).expect("applied");
        assert_eq!(code(ours.undo(&mut x.world)), Err(codes::OPS_OVERWRITES));
        let child = x.world.entity(made).expect("still alive");
        assert_eq!(
            x.world.get::<Transform>(child).expect("transform").scale.x,
            2.0
        );
        assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert_eq!(x.world.entity(made), None);
    }

    /// A gesture's set after another author's set of its field is an edit of its own. Its undo
    /// puts back their value, and their undo puts back what the gesture had set before it.
    #[test]
    fn a_gesture_stops_at_another_authors_set() {
        let mut x = fixture();
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let f = x.id(x.f);
        let start = count_of(&x.world, x.f);
        ours.amend(&mut x.world, count(f, 1)).expect("applied");
        theirs.apply(&mut x.world, count(f, 2)).expect("applied");
        ours.amend(&mut x.world, count(f, 3)).expect("applied");
        ours.amend(&mut x.world, count(f, 4)).expect("joined");
        assert_eq!(ours.edits().len(), 2, "two edits");
        let refused = theirs
            .undo(&mut x.world)
            .expect_err("under ours")
            .to_string();
        assert!(
            refused.contains("`gg` has set `Everything.count`"),
            "{refused}"
        );
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), Value::UInt(2));
        assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), Value::UInt(1));
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), start);
    }

    /// An undo gives its fields back the marks they had, as if its edit had never applied. So the
    /// author whose value it puts back can still undo theirs. A redo then goes through, and it
    /// refuses their redo.
    #[test]
    fn an_undo_gives_its_fields_back_the_marks_they_had() {
        let mut x = fixture();
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let f = x.id(x.f);
        let start = count_of(&x.world, x.f);
        theirs.apply(&mut x.world, count(f, 1)).expect("applied");
        ours.apply(&mut x.world, count(f, 2)).expect("applied");
        assert_eq!(code(ours.undo(&mut x.world)), Ok(true));
        assert_eq!(code(theirs.undo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), start);
        assert_eq!(code(ours.redo(&mut x.world)), Ok(true));
        assert_eq!(count_of(&x.world, x.f), Value::UInt(2));
        assert_eq!(code(theirs.redo(&mut x.world)), Err(codes::OPS_OVERWRITES));
    }

    /// A set of lamp `entity`'s `lit`, an exclusive field.
    fn light(entity: EntityId, lit: bool) -> Operation {
        Operation::Set {
            entity,
            component: "Lamp".into(),
            path: "lit".to_owned(),
            value: Value::Bool(lit),
        }
    }

    /// The exclusive fields an edit makes false on other entities are its own. Its undo makes them
    /// true again, so it's refused over another author's set of one since.
    #[test]
    fn the_exclusive_fields_an_edit_makes_false_are_its_own() {
        let (mut world, lamps, _) = lamps();
        let [a, _, c] = lamps.map(|lamp| world.id(lamp).expect("alive"));
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        ours.apply(&mut world, light(c, true)).expect("lit");
        theirs.apply(&mut world, light(a, true)).expect("lit");
        assert_eq!(lit(&world, lamps), [true, false, false]);
        let refused = ours.undo(&mut world).expect_err("over theirs").to_string();
        let named = format!("`editor` has set `Lamp.lit` of {c} since");
        assert!(refused.contains(&named), "{refused}");
        assert_eq!(lit(&world, lamps), [true, false, false]);
        assert_eq!(code(theirs.undo(&mut world)), Ok(true));
        assert_eq!(lit(&world, lamps), [false, false, true]);
        assert_eq!(code(ours.undo(&mut world)), Ok(true));
        assert_eq!(lit(&world, lamps), [true, true, false]);
    }

    /// An undo that lights a lamp again puts out the others, except one another author lit since.
    /// Then the undo is refused, and the world is as before, the edit's inverse too, until they
    /// undo theirs.
    #[test]
    fn an_undo_that_puts_out_another_authors_lamp_is_refused() {
        let (mut world, lamps, _) = lamps();
        let [a, _, c] = lamps.map(|lamp| world.id(lamp).expect("alive"));
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        ours.apply(&mut world, light(a, false)).expect("put out");
        theirs.apply(&mut world, light(c, true)).expect("lit");
        assert_eq!(lit(&world, lamps), [false, false, true]);
        let refused = ours.undo(&mut world).expect_err("puts theirs out");
        let message = refused.to_string();
        assert_eq!(refused.code(), "ops.overwrites", "{message}");
        let named = format!("`editor` has set `Lamp.lit` of {c} since");
        assert!(message.contains(&named), "{message}");
        assert_eq!(lit(&world, lamps), [false, false, true]);
        assert_eq!(ours.undoable(), Some(&[light(a, false)][..]), "kept");
        assert_eq!(code(theirs.undo(&mut world)), Ok(true));
        assert_eq!(lit(&world, lamps), [false, true, false]);
        // As it was: the second lamp, lit when the edit applied, stays lit, and a redo puts out
        // only the first.
        assert_eq!(code(ours.undo(&mut world)), Ok(true));
        assert_eq!(lit(&world, lamps), [true, true, false]);
        assert_eq!(code(ours.redo(&mut world)), Ok(true));
        assert_eq!(lit(&world, lamps), [false, true, false]);
    }

    /// An undo refused partway leaves a lamp lit that its edit put out and code lit again.
    #[test]
    fn an_undo_refused_partway_leaves_a_lamp_lit_that_code_lit_again() {
        let (mut world, lamps, bare) = lamps();
        let [_, b, c] = lamps.map(|lamp| world.id(lamp).expect("alive"));
        world.set_parent(lamps[1], Some(bare)).expect("no cycle");
        let mut log = Log::default();
        let edit = vec![Operation::Delete { entity: b }, light(c, true)];
        log.apply_all(&mut world, edit).expect("lit");
        world.insert(lamps[0], lamp(true)).expect("alive");
        world.despawn(bare).expect("alive");
        let before = world.dump();
        assert_eq!(code(log.undo(&mut world)), Err(codes::ECS_NO_ENTITY));
        assert_eq!(world.dump(), before);
    }

    /// A delete undone that brings back a lit lamp is refused where it would put out one another
    /// author lit since. Forced, it puts that lamp out, and their undo is refused.
    #[test]
    fn a_delete_undone_that_puts_out_another_authors_lamp_is_refused() {
        let (mut world, lamps, _) = lamps();
        let [a, _, c] = lamps.map(|lamp| world.id(lamp).expect("alive"));
        let (mut ours, mut theirs) = (Log::named("`gg`"), Log::named("`editor`"));
        let delete = Operation::Delete { entity: a };
        ours.apply(&mut world, delete).expect("deleted");
        theirs.apply(&mut world, light(c, true)).expect("lit");
        assert_eq!(code(ours.undo(&mut world)), Err(codes::OPS_OVERWRITES));
        assert!(!world.contains(lamps[0]), "still deleted");
        assert_eq!(code(ours.undo_forced(&mut world)), Ok(true));
        assert_eq!(lit(&world, lamps), [true, false, false]);
        let refused = theirs.undo(&mut world).expect_err("over ours").to_string();
        let named = format!("`gg` has set `Lamp.lit` of {c} since");
        assert!(refused.contains(&named), "{refused}");
    }

    /// The world drops an entity's marks when the entity goes for good: despawned, deleted and let
    /// go by its log, or cleared. Marks of an entity kept for an undo stay.
    #[test]
    fn marks_go_with_their_entities() {
        let mut x = fixture();
        let mut log = Log::named("`gg`");
        let (f, s) = (x.id(x.f), x.id(x.s));
        log.apply(&mut x.world, count(f, 1)).expect("applied");
        let scale = scale_x(s, 2.0);
        log.apply(&mut x.world, scale).expect("applied");
        assert!(x.world.marked(f) && x.world.marked(s));
        x.world.despawn(x.s).expect("alive");
        assert!(!x.world.marked(s), "despawned");
        log.apply(&mut x.world, Operation::Delete { entity: f })
            .expect("deleted");
        assert!(x.world.marked(f), "kept for an undo");
        log.clear(&mut x.world);
        assert!(!x.world.marked(f), "let go");
        let c = x.id(x.c);
        let parent = Operation::Reparent {
            entity: c,
            parent: None,
        };
        log.apply(&mut x.world, parent).expect("reparented");
        assert!(x.world.marked(c));
        log.clear(&mut x.world);
        x.world.clear();
        assert!(!x.world.marked(c), "cleared");
    }

    #[test]
    fn log_evicts_oldest_entries_past_byte_limit_while_keeping_newest_and_bumping_author_releases()
    {
        use crate::Name;

        let run = || {
            let mut world = World::seeded(41);
            world.register::<Name>().expect("Name");
            world.register::<Transform>().expect("Transform");
            let mut log = Log::named("`editor`");
            // Small byte cap: big enough for ~2 entries with 4 KiB names, too small for 3.
            log.set_byte_limit(10_000);
            assert_eq!(log.done_bytes(), 0);

            let mut spawned_ids = Vec::new();
            for i in 0..4usize {
                let e = world.spawn((
                    Name(format!("{i}:{}", "x".repeat(4096))),
                    Transform::IDENTITY,
                ));
                spawned_ids.push(world.id(e).expect("id"));
            }

            // Delete #0 and #1: both fit within 10_000 bytes (no eviction yet).
            log.apply(
                &mut world,
                Operation::Delete {
                    entity: spawned_ids[0],
                },
            )
            .expect("delete 0");
            let one_entry_bytes = log.done_bytes();
            assert!(one_entry_bytes >= 4096);
            assert_eq!(log.first(), 0);
            assert_eq!(world.author_releases(), 0);
            assert_eq!(vacated(&world), 1);

            log.apply(
                &mut world,
                Operation::Delete {
                    entity: spawned_ids[1],
                },
            )
            .expect("delete 1");
            assert_eq!(log.edits().len(), 2);
            assert_eq!(log.first(), 0);
            assert!(log.done_bytes() <= 10_000);
            assert_eq!(world.author_releases(), 0);
            assert_eq!(vacated(&world), 2);

            // Delete #2 pushes `done_bytes > 10_000`: oldest entry (#0) is evicted and released,
            // bumping `author_releases` WITHOUT extra `author_steps` beyond the apply itself.
            let steps_before = world.author_steps();
            let releases_before = world.author_releases();
            log.apply(
                &mut world,
                Operation::Delete {
                    entity: spawned_ids[2],
                },
            )
            .expect("delete 2");
            assert_eq!(log.first(), 1, "oldest entry evicted");
            assert_eq!(log.edits().len(), 2);
            assert!(log.done_bytes() <= 10_000);
            assert_eq!(vacated(&world), 2, "evicted delete released its slot");
            assert!(world.author_releases() > releases_before);
            assert_eq!(
                world.author_steps(),
                steps_before + 1,
                "release did not bump author_steps"
            );

            // A single entry larger than `most_bytes` is still kept (newest entry never evicted).
            let huge = world.spawn((Name("y".repeat(20_000)), Transform::IDENTITY));
            let huge_id = world.id(huge).expect("id");
            let releases_before = world.author_releases();
            log.apply(&mut world, Operation::Delete { entity: huge_id })
                .expect("delete huge");
            assert_eq!(log.edits().len(), 1, "newest oversized entry stays");
            assert!(log.done_bytes() > 10_000);
            assert_eq!(log.first(), 3);
            assert!(world.author_releases() > releases_before);
            assert_eq!(vacated(&world), 1);

            // Undo moves the entry to `undone`, dropping `done_bytes` to 0; redo brings it back
            // with the exact same byte accounting.
            let before_undo_bytes = log.done_bytes();
            assert!(log.undo(&mut world).expect("undone"));
            assert_eq!(log.done_bytes(), 0);
            assert!(log.redo(&mut world).expect("redone"));
            assert_eq!(log.done_bytes(), before_undo_bytes);

            // `append` and `amend` update `done_bytes` accurately and trigger eviction when
            // exceeding the cap across multiple entries.
            let a = world.spawn((Name("short".into()), Transform::IDENTITY));
            let a_id = world.id(a).expect("id");
            log.apply(
                &mut world,
                Operation::Set {
                    entity: a_id,
                    component: "Name".into(),
                    path: "0".into(),
                    value: Value::String("small".into()),
                },
            )
            .expect("set small");
            // The oversized previous entry was evicted once a second entry was pushed.
            assert_eq!(log.edits().len(), 1);
            assert!(log.done_bytes() < 10_000);
            let after_small = log.done_bytes();
            log.amend(
                &mut world,
                Operation::Set {
                    entity: a_id,
                    component: "Name".into(),
                    path: "0".into(),
                    value: Value::String("z".repeat(12_000)),
                },
            )
            .expect("amend big");
            assert!(log.done_bytes() > after_small);
            assert_eq!(log.edits().len(), 1);

            log.append(
                &mut world,
                vec![Operation::Set {
                    entity: a_id,
                    component: "Name".into(),
                    path: "0".into(),
                    value: Value::String("w".repeat(100)),
                }],
            )
            .expect("append");
            assert_eq!(log.edits().len(), 1);
            assert!(log.done_bytes() > 12_000);

            // `copied` preserves `done_bytes` and `most_bytes`.
            let copy = log.copied();
            assert_eq!(copy.done_bytes(), log.done_bytes());
            assert_eq!(copy.most_bytes, log.most_bytes);

            // Deleting #3 then calling `clear` drops `done_bytes` to 0 and bumps `author_releases`.
            let releases_before = world.author_releases();
            log.apply(
                &mut world,
                Operation::Delete {
                    entity: spawned_ids[3],
                },
            )
            .expect("delete 3");
            let summary = (
                log.done_bytes(),
                log.first(),
                log.edits().len(),
                world.author_releases(),
                world.hash(),
            );
            log.clear(&mut world);
            assert_eq!(log.done_bytes(), 0);
            assert!(world.author_releases() > releases_before);
            check_ids(&world);
            check_links(&world);
            summary
        };

        assert_eq!(run(), run(), "byte-bounded eviction is 100% deterministic");
    }
}
