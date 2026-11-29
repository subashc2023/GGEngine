//! Which log's set each field holds, so an undo or redo refuses to put its values back over
//! another author's later ones ([`Log`](super::Log)).

use std::collections::HashMap;
use std::mem;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::{EntityId, World};
use crate::reflect::{self, Ident};

/// A new log's identity, unique in the process, which marks the fields its edits set. A log's
/// copy (a SyncTest's) keeps it, so it marks as the log does.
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

/// A field an edit sets: the field at `path` of `entity`'s `component`, all of it for an empty
/// path. A reparent sets its entity's `Parent`.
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
}

/// The fields logs' edits set, each with the mark of the log whose set it holds, and the steps
/// the logs took: each edit, amend, undo and redo is one. An entity's marks go once it's gone
/// for good ([`World::forget_marks`]). A world's resource, so copies and rollback take it with
/// the world; no hash, snapshot file or recording holds it. Copies share it until one writes, so
/// a copy each tick (rollback's, a SyncTest's) allocates nothing.
#[derive(Clone, Default)]
pub(super) struct Authored(Arc<Record>);

#[derive(Clone, Default)]
struct Record {
    steps: u64,
    /// Each entity's marked fields: component, path and mark. Looked up, never iterated.
    fields: HashMap<EntityId, Vec<(Ident, String, Mark)>>,
    /// The names logs gave, as refusals name them.
    names: HashMap<u64, Arc<str>>,
}

impl World {
    /// The logs' next step, which orders their edits, amends, undos and redos.
    pub(super) fn author_step(&mut self) -> u64 {
        let record = self.record();
        record.steps += 1;
        record.steps
    }

    /// Names log `log` as refusals name it, if it has no name yet.
    pub(super) fn name_log(&mut self, log: u64, name: &Arc<str>) {
        let known = self.resource::<Authored>();
        if known.is_some_and(|authored| authored.0.names.contains_key(&log)) {
            return;
        }
        self.record().names.insert(log, name.clone());
    }

    /// Marks `field` as set by `mark`'s log; returns the mark it had, which an undo puts back.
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

    /// Drops the marks of entity `id`'s fields once it's gone for good: no entity has its ID and
    /// no log keeps it for an undo. Allocates only where it had some.
    pub(super) fn forget_marks(&mut self, id: EntityId) {
        if self.by_id.contains_key(&id) || self.kept.contains_key(&id) {
            return;
        }
        let authored = self.resource::<Authored>();
        if authored.is_some_and(|authored| authored.0.fields.contains_key(&id)) {
            self.record().fields.remove(&id);
        }
    }

    /// Drops every field's marks, as no log's entries apply to the world any more.
    pub(super) fn forget_all_marks(&mut self) {
        let authored = self.resource::<Authored>();
        if authored.is_some_and(|authored| !authored.0.fields.is_empty()) {
            self.record().fields.clear();
        }
    }

    /// A field `reach` overlaps that a log other than `log` set after step `since`, if any, and
    /// its mark.
    pub(super) fn set_since(&self, log: u64, since: u64, reach: &Reach) -> Option<(Field, Mark)> {
        let record = &self.resource::<Authored>()?.0;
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
        match reach {
            Reach::Field(field) => find(field.entity, &|component, path| {
                *component == *field.component && overlaps(path, &field.path)
            }),
            Reach::Component(entity, taken) => find(*entity, &|component, _| component == *taken),
            Reach::Entities(entities) => entities
                .iter()
                .find_map(|&entity| find(entity, &|_, _| true)),
        }
    }

    /// How a refusal names log `log`: as it named itself, else as another author.
    pub(super) fn log_name(&self, log: u64) -> &str {
        let authored = self.resource::<Authored>();
        let name = authored.and_then(|authored| authored.0.names.get(&log));
        name.map_or("another author", |name| name)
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
    /// The field as diagnostics name it: `` `Transform.translation` of 2b7e151628aed2a6 ``.
    pub(super) fn named(&self) -> String {
        let field = reflect::join(&self.component, &self.path);
        format!("`{field}` of {}", self.entity)
    }
}

/// Whether one of paths `a` and `b` is the other or within it: `translation` and
/// `translation.x`, or an empty path (all of a component) and any.
fn overlaps(a: &str, b: &str) -> bool {
    let within = |inner: &str, outer: &str| {
        inner
            .strip_prefix(outer)
            .is_some_and(|rest| outer.is_empty() || rest.is_empty() || rest.starts_with(['.', '[']))
    };
    within(a, b) || within(b, a)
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
