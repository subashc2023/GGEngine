//! Records which log last set each field.
//!
//! An undo or redo uses the record to refuse to put its values back over another author's later
//! ones ([`Log`](super::Log)).

use std::collections::HashMap;
use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{EntityId, World};
use crate::reflect::{self, Ident};

/// Returns a new log's identity, unique in the process.
///
/// The identity marks the fields the log's edits set. A log's copy (a SyncTest's) keeps the
/// identity, so the copy marks fields like the log.
pub(super) fn next_log() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Which log set a field, and at which of the world's steps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Mark {
    pub(super) log: u64,
    pub(super) step: u64,
}

/// A field an edit sets: the field at `path` of `entity`'s `component`.
///
/// An empty path means all of the component. A reparent sets its entity's `Parent`.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Field {
    pub(super) entity: EntityId,
    pub(super) component: Ident,
    pub(super) path: String,
}

/// What an undo or redo changes that another author may have set since.
pub(super) enum Reach<'a> {
    /// A field it sets, and the fields within it or around it.
    Field(&'a Field),
    /// All of a component it takes away.
    Component(EntityId, &'a str),
    /// All of the entities it takes out.
    Entities(Vec<EntityId>),
    /// All of the entities that go with an instance's root, whenever they were set: a redo may have
    /// had the instance take in one that another author set before it (`ecs.prefab_took`).
    Given(Vec<EntityId>),
    /// The parents of the entities it moves.
    Parents(Vec<EntityId>),
}

/// The fields logs' edits set, and the steps the logs took.
///
/// - Each field carries the mark of the log that last set it.
/// - Each edit, amend, undo and redo is one step.
/// - An entity's marks go once the entity is gone for good ([`World::forget_marks`]).
/// - Copies and rollback take it with the world. Local restarts keep marks beside authors' logs.
///   No hash, recording or snapshot sent to another run holds it.
/// - Copies share it until one writes, so a copy each tick (rollback's, a SyncTest's) allocates
///   nothing.
#[derive(Clone, Default)]
pub(super) struct Authored(Arc<Record>);

#[derive(Clone, Default)]
struct Record {
    steps: u64,
    /// Each entity's marked fields: component, path and mark. Looked up, never iterated.
    fields: HashMap<EntityId, Vec<(Ident, String, Mark)>>,
    /// The names logs gave themselves. Refusals use these names.
    names: HashMap<u64, Arc<str>>,
}

impl World {
    /// Returns the logs' next step. Steps order the logs' edits, amends, undos and redos.
    pub(super) fn author_step(&mut self) -> u64 {
        let record = self.record();
        record.steps += 1;
        record.steps
    }

    /// The logs' last step, which `author_step` returned last. 0 before any.
    #[doc(hidden)]
    pub fn author_steps(&self) -> u64 {
        self.resource::<Authored>()
            .map_or(0, |authored| authored.0.steps)
    }

    /// Gives log `log` the name refusals use, if it has no name yet.
    pub(super) fn name_log(&mut self, log: u64, name: &Arc<str>) {
        let known = self.resource::<Authored>();
        if known.is_some_and(|authored| authored.0.names.contains_key(&log)) {
            return;
        }
        self.record().names.insert(log, name.clone());
    }

    /// Marks `field` as set by `mark`'s log.
    ///
    /// Returns the mark the field had. An undo puts that mark back.
    pub(super) fn mark(&mut self, field: &Field, mark: Mark) -> Option<Mark> {
        let fields = self.record().fields.entry(field.entity).or_default();
        let had = fields
            .iter_mut()
            .find(|(component, path, _)| *component == field.component && *path == field.path);
        match had {
            Some((_, _, had)) => Some(mem::replace(had, mark)),
            None => {
                fields.push((field.component.clone(), field.path.clone(), mark));
                None
            }
        }
    }

    /// Gives `field` back the mark it had, `before`, or none.
    pub(super) fn unmark(&mut self, field: &Field, before: Option<Mark>) {
        if let Some(before) = before {
            self.mark(field, before);
            return;
        }
        if self.resource::<Authored>().is_none() {
            return;
        }
        let record = self.record();
        let Some(fields) = record.fields.get_mut(&field.entity) else {
            return;
        };
        fields.retain(|(component, path, _)| *component != field.component || *path != field.path);
        if fields.is_empty() {
            record.fields.remove(&field.entity);
        }
    }

    /// Drops the marks of entity `id`'s fields once the entity is gone for good.
    ///
    /// Gone for good means no entity has the ID and no log keeps the entity for an undo. Allocates
    /// only where the entity had marks.
    pub(super) fn forget_marks(&mut self, id: EntityId) {
        if self.by_id.contains_key(&id) || self.kept.contains_key(&id) {
            return;
        }
        let authored = self.resource::<Authored>();
        if authored.is_some_and(|authored| authored.0.fields.contains_key(&id)) {
            self.record().fields.remove(&id);
        }
    }

    /// Drops every field's marks, because no log's entries apply to the world any more.
    pub(super) fn forget_all_marks(&mut self) {
        let authored = self.resource::<Authored>();
        if authored.is_some_and(|authored| !authored.0.fields.is_empty()) {
            self.record().fields.clear();
        }
    }

    /// Finds a field that `reach` overlaps and a log other than `log` set after step `since`, or at
    /// any for [`Reach::Given`]. Returns the field and its mark, if any.
    pub(super) fn set_since(&self, log: u64, since: u64, reach: &Reach) -> Option<(Field, Mark)> {
        let record = &self.resource::<Authored>()?.0;
        let since = match reach {
            Reach::Given(_) => 0,
            _ => since,
        };
        let find = |entity: EntityId, overlaps: &dyn Fn(&str, &str) -> bool| {
            let fields = record.fields.get(&entity)?;
            let mut later = fields
                .iter()
                .filter(|(_, _, mark)| mark.log != log && mark.step > since);
            let (component, path, mark) =
                later.find(|(component, path, _)| overlaps(component, path))?;
            let field = Field {
                entity,
                component: component.clone(),
                path: path.clone(),
            };
            Some((field, *mark))
        };
        let any = |entities: &[EntityId], overlaps: &dyn Fn(&str, &str) -> bool| {
            let mut entities = entities.iter();
            entities.find_map(|&entity| find(entity, overlaps))
        };
        match reach {
            Reach::Field(field) => find(field.entity, &|component, path| {
                *component == *field.component && overlaps(path, &field.path)
            }),
            Reach::Component(entity, taken) => find(*entity, &|component, _| component == *taken),
            Reach::Entities(entities) | Reach::Given(entities) => any(entities, &|_, _| true),
            Reach::Parents(entities) => any(entities, &|component, _| component == "Parent"),
        }
    }

    /// The name a refusal gives log `log`: the log's own name, else "another author".
    pub(super) fn log_name(&self, log: u64) -> &str {
        let authored = self.resource::<Authored>();
        let name = authored.and_then(|authored| authored.0.names.get(&log));
        name.map_or("another author", |name| name)
    }

    /// The marks on the entities that live or that a log keeps for an undo.
    #[cfg(feature = "dev")]
    pub(super) fn marks(&self) -> impl Iterator<Item = (EntityId, &str, &str, Mark)> {
        self.resource::<Authored>()
            .into_iter()
            .flat_map(|marks| &marks.0.fields)
            .filter(|(id, _)| self.entity(**id).is_some() || self.keeps_id(**id))
            .flat_map(|(&entity, fields)| {
                fields.iter().map(move |(component, path, mark)| {
                    (entity, component.as_ref(), path.as_str(), *mark)
                })
            })
    }

    #[cfg(feature = "dev")]
    pub(super) fn start_log_steps(&mut self, steps: u64) {
        self.insert_resource(Authored(Arc::new(Record {
            steps,
            ..Record::default()
        })));
    }

    fn record(&mut self) -> &mut Record {
        if self.resource::<Authored>().is_none() {
            self.insert_resource(Authored::default());
        }
        let authored = self.resource_mut::<Authored>().expect("inserted");
        Arc::make_mut(&mut authored.0)
    }
}

impl Field {
    /// Whether one of the two holds the other, as [`overlaps`] says.
    pub(super) fn overlaps(&self, other: &Field) -> bool {
        self.beside(other) && overlaps(&self.path, &other.path)
    }

    /// Whether `outer` is it or holds it.
    pub(super) fn within(&self, outer: &Field) -> bool {
        self.beside(outer) && within(&self.path, &outer.path)
    }

    fn beside(&self, other: &Field) -> bool {
        self.entity == other.entity && self.component == other.component
    }

    /// Reflection reads array indices as numbers. Give all spellings of each one the same mark.
    pub(super) fn path(path: &str) -> String {
        let mut parts = path.split('[');
        let mut normalized = String::with_capacity(path.len());
        normalized.push_str(parts.next().unwrap_or_default());
        for part in parts {
            normalized.push('[');
            let rest = part.trim_start_matches('0');
            if rest.starts_with(']') && rest.len() < part.len() {
                normalized.push('0');
            }
            normalized.push_str(rest);
        }
        normalized
    }

    /// The field's name in diagnostics: `` `Transform.translation` of 2b7e151628aed2a6 ``.
    pub(super) fn named(&self) -> String {
        let field = reflect::join(&self.component, &self.path);
        format!("`{field}` of {}", self.entity)
    }
}

/// Whether one of paths `a` and `b` equals or contains the other.
///
/// `translation` contains `translation.x`. An empty path (all of a component) contains any path.
fn overlaps(a: &str, b: &str) -> bool {
    within(a, b) || within(b, a)
}

/// Whether path `outer` equals or contains `inner`.
fn within(inner: &str, outer: &str) -> bool {
    inner
        .strip_prefix(outer)
        .is_some_and(|rest| outer.is_empty() || rest.is_empty() || rest.starts_with(['.', '[']))
}

#[cfg(test)]
impl World {
    /// Whether a field of entity `id` is marked.
    pub(super) fn marked(&self, id: EntityId) -> bool {
        let authored = self.resource::<Authored>();
        authored.is_some_and(|authored| authored.0.fields.contains_key(&id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_overlap_where_one_holds_the_other() {
        assert!(overlaps("translation", "translation"));
        assert!(overlaps("translation", "translation.x"));
        assert!(overlaps("items[2].name", "items"));
        assert!(overlaps("", "scale"));
        assert!(!overlaps("translation.x", "translation.y"));
        assert!(!overlaps("scale", "scales"));
        assert!(!overlaps("items[2]", "items[20]"));
    }
}
