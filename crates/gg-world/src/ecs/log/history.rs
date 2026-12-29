//! Each author's history as it crosses into another build of the game.
//!
//! Both stacks start at the next edit to step, and each ends where the snapshot's room does. An
//! edit that can't cross keeps its place, and an undo or redo that reaches it says why and drops
//! it, like any the world refuses. Leaving it out would let that undo take an older edit than the
//! author asked for.

use std::cell::{Cell, RefCell};
use std::cmp::Reverse;
use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{Entry, Field, Inverse, Log, MOST_DONE, Mark, Operation, World, authored};
use crate::ecs::ops::{
    Decoded, Handle, Handles, Restoring, SavedInverse, SavedRows, SavedText, Saving, handle,
};
use crate::ecs::table::{AnyColumn, ComponentId};
use crate::ecs::{Entity, EntityId, Opaque, Parent};
use crate::reflect::{Shape, Type, Types};

#[derive(Serialize, Deserialize)]
#[doc(hidden)]
pub struct SavedLogs {
    steps: u64,
    marks: Vec<SavedField>,
    logs: Vec<SavedLog>,
    /// Each entity the entries keep a slot for, by its handle.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    vacated: Vec<(Handle, u64)>,
    /// The texts prefabs' files held before that the entries need ([`Saving::texts`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    texts: Vec<SavedText>,
    /// What names those entities in the world, whose snapshot gives them as dead.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    links: Vec<SavedLinks>,
    /// For a world made of this one's text. `None` for one that a snapshot loads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    moved: Option<Moved>,
}

/// What the logs need besides in a world made of the saved one's text, which holds its entities in
/// other slots.
#[derive(Serialize, Deserialize)]
struct Moved {
    /// The living entities the rest names by handle, and their IDs.
    living: Vec<(Handle, u64)>,
    /// In place of `links`, the living entities' components that name one that's gone. The text
    /// names nothing there, or lacks the component.
    naming: Option<SavedRows>,
}

/// What [`SavedLogs::restore`] gives.
#[doc(hidden)]
pub struct RestoredLogs {
    /// Each author's log, by name.
    pub logs: Vec<(String, Log)>,
    /// How many entries were left out.
    pub omitted: usize,
    /// How many of the rest a restart couldn't keep, which an undo or redo refuses.
    pub lost: usize,
}

/// About what an entity's handle and ID take in the text.
const NAMED_BYTES: usize = 48;

/// The vacated entities a component names, each by its place among the entities it names.
#[derive(Serialize, Deserialize)]
struct SavedLinks {
    component: String,
    /// How many entities it names, dead ones too.
    names: usize,
    vacated: Vec<(usize, Handle)>,
    /// The entities whose component names those so.
    entities: Vec<Handle>,
}

#[derive(Serialize, Deserialize)]
struct SavedLog {
    name: String,
    id: u64,
    first: usize,
    done: Vec<SavedEntry>,
    undone: Vec<SavedEntry>,
    omitted: usize,
}

#[derive(Serialize, Deserialize)]
struct SavedEntry {
    operations: Vec<String>,
    inverses: Vec<(usize, SavedInverse)>,
    since: u64,
    fields: Vec<SavedField>,
}

#[derive(Serialize, Deserialize)]
struct SavedField {
    entity: u64,
    component: String,
    path: String,
    mark: Option<(u64, u64)>,
}

impl SavedField {
    fn new(field: &Field, mark: Option<Mark>) -> Self {
        Self {
            entity: field.entity.get(),
            component: field.component.to_string(),
            path: field.path.clone(),
            mark: mark.map(|mark| (mark.log, mark.step)),
        }
    }

    fn restore(self, ids: &mut HashMap<u64, u64>, steps: u64) -> Option<(Field, Option<Mark>)> {
        let field = Field {
            entity: EntityId::new(self.entity)?,
            component: self.component.into(),
            path: Field::path(&self.path),
        };
        let mark = match self.mark {
            None => None,
            Some((id, step)) if step <= steps => {
                // Another log, outside the authors' logs, can have left marks too.
                let log = *ids.entry(id).or_insert_with(authored::next_log);
                Some(Mark { log, step })
            }
            _ => return None,
        };
        Some((field, mark))
    }
}

impl Entry {
    /// `None` for one from before the scene changed: neither it nor what's before it undoes.
    fn saved(&self, saving: &Saving<'_>) -> Option<SavedEntry> {
        if self.scenes != saving.world.scene_changes() {
            return None;
        }
        // What they were given as, to tell what they did. Only the inverses apply.
        let operations = self.operations.iter().map(|op| (saving.encode)(op).0);
        let inverses = (self.of.iter().zip(&self.inverses))
            .map(|(&index, inverse)| (index, inverse.saved(saving)));
        Some(SavedEntry {
            operations: operations.collect(),
            inverses: inverses.collect(),
            since: self.since,
            fields: self
                .fields
                .iter()
                .map(|(field, mark)| SavedField::new(field, *mark))
                .collect(),
        })
    }
}

impl SavedEntry {
    fn restore(
        self,
        with: &Restoring<'_>,
        ids: &mut HashMap<u64, u64>,
        steps: u64,
    ) -> Option<Entry> {
        let world = with.world;
        if self.operations.is_empty() || self.inverses.is_empty() || self.since > steps {
            return None;
        }
        let operations = self.operations.iter().map(|op| Some((with.decode)(op)?.0));
        let operations = operations.collect::<Option<Vec<_>>>()?;
        let mut inverses = Vec::new();
        let mut of = Vec::new();
        for (index, saved) in self.inverses {
            if index >= operations.len() {
                return None;
            }
            inverses.push(saved.restore(with)?);
            of.push(index);
        }
        let fields = self
            .fields
            .into_iter()
            .map(|field| field.restore(ids, steps));
        let mut entry = Entry {
            operations,
            inverses,
            of,
            scenes: world.scene_changes(),
            since: self.since,
            ticks: None,
            fields: fields.collect::<Option<_>>()?,
            bytes: 0,
        };
        entry.bytes = entry.retained_bytes(world);
        Some(entry)
    }
}

impl Entry {
    /// The entities it keeps slots for.
    fn vacated(&self) -> Vec<(Entity, EntityId)> {
        self.inverses.iter().flat_map(Inverse::vacated).collect()
    }
}

impl Log {
    /// Includes redo entries as they are now, those the last edit replaced too. An undone create
    /// can keep more than it applied.
    #[doc(hidden)]
    pub fn history_bytes(&self, world: &World) -> u64 {
        let undone = self.undone.iter().chain(&self.replaced);
        undone.fold(self.done_bytes, |sum, entry| {
            sum.saturating_add(entry.retained_bytes(world))
        })
    }
}

impl SavedLogs {
    /// Captures the newest entries of all the logs, preserving the marks of all authors.
    ///
    /// The marks and links, then the entries, take about `budget` bytes at most. `moved` says that
    /// the world they're restored to is made of this one's text, so it holds the entities in other
    /// slots. `encode` writes an operation, and says why another run can't read it as it is, if it
    /// can't.
    ///
    /// An entry with no room for its prefabs' texts ([`Saving::texts`]) goes without them.
    ///
    /// What each log's last edit replaced is left out, because no append joins it after a restart.
    #[doc(hidden)]
    pub fn capture<'a>(
        world: &World,
        logs: impl Iterator<Item = (&'a str, &'a Log)>,
        mut budget: usize,
        moved: bool,
        encode: impl Fn(&Operation) -> (String, Option<String>),
    ) -> Option<Self> {
        let logs: Vec<_> = logs.collect();
        let vacated: HashMap<Entity, EntityId> = (logs.iter())
            .flat_map(|(_, log)| log.done.iter().chain(&log.undone))
            .flat_map(Entry::vacated)
            .collect();
        let saving = Saving {
            world,
            vacated: &vacated,
            encode: &encode,
            texts: RefCell::default(),
            full: Cell::new(false),
        };
        // The living entities of `named` that `living` lacks.
        let unknown = |living: &HashMap<Handle, u64>, named: &mut dyn Iterator<Item = Handle>| {
            let named = named.filter(|named| moved && !living.contains_key(named));
            let ids = named.filter_map(|(index, generation)| {
                let id = world.id(Entity { index, generation })?;
                Some(((index, generation), id.get()))
            });
            ids.collect::<HashMap<_, _>>()
        };
        let (links, naming) = match moved {
            true => (Vec::new(), naming(world)),
            false => (links(world, &vacated), None),
        };
        let by = naming.iter();
        let mut living = unknown(&HashMap::new(), &mut by.flat_map(SavedRows::named));
        budget = budget.checked_sub(serde_json::to_string(&(&links, &naming)).ok()?.len())?;
        budget = budget.checked_sub(living.len() * NAMED_BYTES)?;
        // A mark can outlive the entry that set it, and guards other authors' sets, so the marks
        // come before the entries.
        let mut marks = Vec::new();
        for (entity, component, path, mark) in world.marks() {
            budget = budget.checked_sub(size_of::<SavedField>() + component.len() + path.len())?;
            marks.push(SavedField {
                entity: entity.get(),
                component: component.to_owned(),
                path: path.to_owned(),
                mark: Some((mark.log, mark.step)),
            });
        }
        marks.sort_by_key(|field| field.entity);
        let mut kept = Vec::new();
        let mut saved = |entry: &Entry| {
            let had = saving.texts.borrow().len();
            let saved = entry.saved(&saving)?;
            let vacated = entry.vacated();
            let inverses = saved.inverses.iter();
            let named = unknown(
                &living,
                &mut inverses.flat_map(|(_, inverse)| inverse.named()),
            );
            let bytes = serde_json::to_string(&saved).ok()?.len();
            let mut texts = saving.texts.borrow_mut();
            let more = texts[had..].iter().map(|(_, text)| {
                // One past the room by itself isn't written to learn that.
                let written = (text.len() <= budget).then(|| serde_json::to_string(&**text));
                let written = written.and_then(Result::ok);
                NAMED_BYTES + written.map_or(text.len(), |written| written.len())
            });
            let bytes = bytes + more.sum::<usize>();
            let bytes = bytes + (vacated.len() + named.len()) * NAMED_BYTES;
            let Some(left) = budget.checked_sub(bytes) else {
                texts.truncate(had);
                return None;
            };
            budget = left;
            kept.extend(vacated);
            living.extend(named);
            Some(saved)
        };
        // The newest of every author's come first, so one's old edits don't take the room of
        // another's newer ones. Each stack ends at its first edit that isn't saved.
        let mut entries: Vec<(usize, &Entry)> = Vec::new();
        for (at, (_, log)) in logs.iter().enumerate() {
            entries.extend(log.done.iter().rev().map(|entry| (2 * at, entry)));
            entries.extend(log.undone.iter().rev().map(|entry| (2 * at + 1, entry)));
        }
        entries.sort_by_key(|(_, entry)| Reverse(entry.since));
        let mut stacks: Vec<(Vec<SavedEntry>, bool)> = Vec::new();
        stacks.resize_with(2 * logs.len(), Default::default);
        for (stack, entry) in entries {
            let (kept, ended) = &mut stacks[stack];
            if !*ended {
                let entry = saved(entry).or_else(|| {
                    // Prefabs' texts may be what it has no room for.
                    saving.full.set(true);
                    let entry = saved(entry);
                    saving.full.set(false);
                    entry
                });
                *ended = entry.is_none();
                kept.extend(entry);
            }
        }
        let mut stacks = stacks.into_iter().map(|(kept, _)| kept);
        let logs = logs.into_iter().map(|(name, log)| {
            let mut stack = || stacks.next().expect("two for each log");
            let (done, undone) = (stack(), stack());
            let left = log.done.len() - done.len();
            SavedLog {
                name: name.to_owned(),
                id: log.id,
                first: log.dropped + left,
                omitted: left + log.undone.len() - undone.len(),
                done,
                undone,
            }
        });
        let logs = logs.collect();
        let mut living: Vec<_> = living.into_iter().collect();
        living.sort_unstable();
        let texts = saving.texts.take();
        let texts = texts
            .iter()
            .map(|(prefab, text)| SavedText::new(&saving, *prefab, text));
        Some(Self {
            texts: texts.collect(),
            steps: world.author_steps(),
            marks,
            logs,
            links,
            vacated: (kept.into_iter())
                .map(|(entity, id)| (handle(entity), id.get()))
                .collect(),
            moved: moved.then_some(Moved { living, naming }),
        })
    }

    /// Rebinds logs and marks to the restored world. `None` if they don't hold together.
    ///
    /// The world is one the snapshot loaded, or one made of the saved one's text if they were
    /// captured as `moved`.
    ///
    /// `opaque` says how what's opaque comes back, as it did in the world. `decode` reads what
    /// `encode` wrote ([`capture`](Self::capture)), its entities by ID, and says why this run can't
    /// apply it, if it can't.
    ///
    /// No operation is replayed. A new step seals the last entry against late appends.
    #[doc(hidden)]
    pub fn restore(
        self,
        world: &mut World,
        opaque: Opaque<'_>,
        decode: impl Fn(&World, &str) -> Option<Decoded>,
    ) -> Option<RestoredLogs> {
        let steps = self.steps;
        if steps > i64::MAX as u64 {
            return None;
        }
        let mut ids = HashMap::new();
        let mut names = HashSet::new();
        let mut logs = Vec::new();
        let (mut omitted, mut lost) = (0usize, 0usize);
        for saved in &self.logs {
            if !names.insert(&saved.name)
                || ids.insert(saved.id, authored::next_log()).is_some()
                || saved.first > isize::MAX as usize
                || saved.done.len() + saved.undone.len() > MOST_DONE
            {
                return None;
            }
        }
        let vacated = self.vacated.iter().map(|&((index, generation), id)| {
            Some((Entity { index, generation }, EntityId::new(id)?))
        });
        let vacated: Vec<(Entity, EntityId)> = vacated.collect::<Option<_>>()?;
        let mut marks = Vec::new();
        for saved in self.marks {
            let (field, mark) = saved.restore(&mut ids, steps)?;
            marks.push((field, mark?));
        }
        // Nothing past here fails, so no slot stays vacant without its entry.
        let moved = self.moved.is_some();
        let handles = world.keep_vacant(&vacated, moved);
        let mut unused: HashMap<Entity, EntityId> = (handles
            .iter()
            .copied()
            .zip(vacated.iter().map(|&(_, id)| id)))
        .collect();
        let mut now: HashMap<Entity, Entity> =
            vacated.iter().map(|&(was, _)| was).zip(handles).collect();
        let mut naming = None;
        if let Some(moved) = self.moved {
            for ((index, generation), id) in moved.living {
                if let Some(entity) = EntityId::new(id).and_then(|id| world.entity(id)) {
                    now.insert(Entity { index, generation }, entity);
                }
            }
            naming = moved.naming;
        }
        let handles = Handles { now, moved };
        let with = Restoring {
            world,
            handles: &handles,
            opaque,
            decode: &|op| decode(world, op),
            texts: &[],
        };
        let texts: Vec<_> = (self.texts.into_iter())
            .map(|text| text.restore(&with))
            .collect();
        let with = Restoring {
            texts: &texts,
            ..with
        };
        for saved in self.logs {
            let mut log = Log {
                name: Some(format!("`{}`", saved.name).into()),
                id: ids[&saved.id],
                dropped: saved.first,
                ..Log::default()
            };
            let mut restore = |entry: SavedEntry| {
                let entry = entry.restore(&with, &mut ids, steps)?;
                lost += usize::from(entry.inverses.iter().any(|inverse| inverse.lost()));
                for (entity, _) in entry.vacated() {
                    unused.remove(&entity);
                }
                Some(entry)
            };
            let done = saved.done.len();
            let undone = saved.undone.len();
            for entry in saved.done.into_iter().map_while(&mut restore) {
                log.done_bytes = log.done_bytes.saturating_add(entry.bytes);
                log.done.push_front(entry);
            }
            log.undone = saved.undone.into_iter().map_while(restore).collect();
            log.undone.reverse();
            log.dropped += done - log.done.len();
            omitted = omitted
                .saturating_add(saved.omitted)
                .saturating_add(done - log.done.len() + undone - log.undone.len());
            logs.push((saved.name, log));
        }
        // The world's load warned of what has changed about their types.
        let naming = naming.and_then(|naming| naming.restore(&with, &mut Vec::new())?.ok());
        let mut unused: Vec<(Entity, EntityId)> = unused.into_iter().collect();
        unused.sort_unstable();
        for (entity, id) in unused {
            world.free_slot(entity.index);
            world.free_id(id);
        }
        for link in self.links {
            link.restore(world, &handles);
        }
        for (entity, _, row) in naming.into_iter().flatten() {
            for (component, mut column) in row {
                let Ok(at) = world.locate(entity) else {
                    break;
                };
                let table = &world.tables[at.table as usize];
                if table.position(component).is_some() {
                    world.swap_component(entity, component, &mut *column);
                } else {
                    world.give(entity, at, component, column);
                }
            }
        }
        for (_, log) in &mut logs {
            log.trim_done(world);
        }
        marks.retain(|(field, _)| {
            world.entity(field.entity).is_some() || world.keeps_id(field.entity)
        });
        world.start_log_steps(steps + 1);
        for (_, log) in &logs {
            log.name_in(world);
        }
        for (field, mark) in marks {
            world.mark(&field, mark);
        }
        Some(RestoredLogs {
            logs,
            omitted,
            lost,
        })
    }
}

/// What in `world` names an entity of `vacated`.
fn links(world: &World, vacated: &HashMap<Entity, EntityId>) -> Vec<SavedLinks> {
    if vacated.is_empty() {
        return Vec::new();
    }
    // Many may name the same one, like a crowd its target.
    let mut links: BTreeMap<_, Vec<Handle>> = BTreeMap::new();
    let vacant = |entity| vacated.contains_key(&entity);
    each_naming(world, vacant, |entity, component, _, names, named| {
        let by = links.entry((component, names, named)).or_default();
        by.push(handle(entity));
    });
    let links = links.into_iter();
    let links = links.map(|((component, names, vacated), entities)| SavedLinks {
        component: world.components.name(component).to_owned(),
        names,
        vacated,
        entities,
    });
    links.collect()
}

/// The components in `world` that name an entity that's gone, whole. `None` for none, and for any
/// that a snapshot of the world couldn't save either.
fn naming(world: &World) -> Option<SavedRows> {
    let mut rows: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let gone = |entity| world.id(entity).is_none();
    each_naming(world, gone, |entity, component, column, _, _| {
        rows.entry(entity).or_default().push((component, column));
    });
    (!rows.is_empty()).then(|| SavedRows::living(world, &rows).ok())?
}

/// Calls `each` with each living entity's component that names an entity `of` picks, and a copy of
/// it. Then come how many entities it names and the places of the picked among them.
fn each_naming(
    world: &World,
    of: impl Fn(Entity) -> bool,
    mut each: impl FnMut(Entity, ComponentId, Box<dyn AnyColumn>, usize, Vec<(usize, Handle)>),
) {
    let types = world.types();
    // A deletion takes its entity's children too, so none left has a parent that's gone.
    let parent = world.component::<Parent>();
    for table in &world.tables {
        for (&component, column) in table.components().iter().zip(table.columns()) {
            if Some(component) == parent
                || !names_entities(&world.components.ty(component), types, &mut Vec::new())
            {
                continue;
            }
            for (row, &entity) in table.entities().iter().enumerate() {
                let (mut names, mut named) = (0, Vec::new());
                let mut copy = column.clone_row(row);
                copy.entities_mut(0, &mut |entity| {
                    if of(*entity) {
                        named.push((names, handle(*entity)));
                    }
                    names += 1;
                });
                if !named.is_empty() {
                    each(entity, component, copy, names, named);
                }
            }
        }
    }
}

/// Whether a value of type `ty` may name an entity. `within` holds the named types it's in.
fn names_entities(ty: &Type, types: &Types, within: &mut Vec<usize>) -> bool {
    match ty {
        Type::Entity => true,
        Type::Option(of) | Type::List(of) | Type::Array(of, _) => names_entities(of, types, within),
        Type::Named(index) if !within.contains(&index.index()) => {
            within.push(index.index());
            match &types.info(*index).shape {
                Shape::Struct { fields, .. } => fields
                    .iter()
                    .any(|field| names_entities(&field.ty, types, within)),
                Shape::Enum(variants) => (variants.iter().flat_map(|variant| &variant.fields))
                    .any(|field| names_entities(&field.ty, types, within)),
                Shape::Opaque => false,
            }
        }
        _ => false,
    }
}

impl SavedLinks {
    /// Names the entities again, by the handles they come back under. It leaves a component whose
    /// type has changed what it names.
    fn restore(self, world: &mut World, handles: &Handles) {
        let Some(component) = world.components.named(&self.component) else {
            return;
        };
        let vacated = self
            .vacated
            .iter()
            .filter_map(|&(place, (index, generation))| {
                Some((place, *handles.now.get(&Entity { index, generation })?))
            });
        let vacated: HashMap<usize, Entity> = vacated.collect();
        let tick = world.change_tick.now();
        for by in self.entities {
            let Ok(at) = world.locate(handles.of(by)) else {
                continue;
            };
            let (table, row) = (&mut world.tables[at.table as usize], at.row as usize);
            let Some(position) = table.position(component) else {
                continue;
            };
            let column = table.row_mut(position, row, tick);
            let mut names = 0;
            column.entities_mut(row, &mut |_| names += 1);
            if names != self.names {
                continue;
            }
            let mut place = 0;
            column.entities_mut(row, &mut |entity| {
                if let Some(&now) = vacated.get(&place)
                    && *entity == Entity::DEAD
                {
                    *entity = now;
                }
                place += 1;
            });
        }
        world.note_component_write(component);
    }
}
