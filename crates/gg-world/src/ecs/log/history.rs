//! The part of each author's history that can cross into another build of the game.
//!
//! Both stacks start at the next edit to step. Each ends at the first incompatible edit.
//! Skipping one would let the next undo or redo take a different edit than the author asked for.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::{Entry, Field, Log, MOST_DONE, MOST_DONE_BYTES, Mark, Operation, World, authored};
use crate::ecs::{EntityId, ops::SavedInverse};

#[derive(Serialize, Deserialize)]
#[doc(hidden)]
pub struct SavedLogs {
    steps: u64,
    marks: Vec<SavedField>,
    logs: Vec<SavedLog>,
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
    fn saved(
        &self,
        world: &World,
        encode: &impl Fn(&Operation) -> Option<String>,
    ) -> Option<SavedEntry> {
        if self.scenes != world.scene_changes() {
            return None;
        }
        let operations = self.operations.iter().map(encode).collect::<Option<_>>()?;
        let inverses = self
            .of
            .iter()
            .zip(&self.inverses)
            .map(|(&index, inverse)| Some((index, inverse.saved(world, encode)?)));
        Some(SavedEntry {
            operations,
            inverses: inverses.collect::<Option<_>>()?,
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
        world: &World,
        ids: &mut HashMap<u64, u64>,
        steps: u64,
        decode: &impl Fn(&str) -> Option<Operation>,
    ) -> Option<Entry> {
        if self.operations.is_empty()
            || self.inverses.len() < self.operations.len()
            || self.since > steps
        {
            return None;
        }
        let operations = self
            .operations
            .iter()
            .map(|op| {
                let mut op = decode(op)?;
                op.identify(world);
                Some(op)
            })
            .collect::<Option<Vec<_>>>()?;
        let mut inverses = Vec::new();
        let mut of = Vec::new();
        for (index, saved) in self.inverses {
            if index >= operations.len() {
                return None;
            }
            inverses.push(saved.restore(world, decode)?);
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
            ticks: world.ticks_begun(),
            fields: fields.collect::<Option<_>>()?,
            bytes: 0,
        };
        entry.bytes = entry.retained_bytes(world);
        Some(entry)
    }
}

impl Log {
    /// Includes redo entries as they are now. An undone create can keep more than it applied.
    #[doc(hidden)]
    pub fn history_bytes(&self, world: &World) -> u64 {
        self.undone.iter().fold(self.done_bytes, |sum, entry| {
            sum.saturating_add(entry.retained_bytes(world))
        })
    }
}

impl SavedLogs {
    /// Captures the newest compatible entries of each log, preserving the marks of all authors.
    #[doc(hidden)]
    pub fn capture<'a>(
        world: &World,
        logs: impl Iterator<Item = (&'a str, &'a Log)>,
        mut budget: usize,
        encode: impl Fn(&Operation) -> Option<String>,
    ) -> Option<Self> {
        let logs = logs.map(|(name, log)| {
            let saved = |entry: &Entry| entry.saved(world, &encode);
            let done: Vec<_> = log.done.iter().rev().map_while(saved).collect();
            let undone: Vec<_> = log.undone.iter().rev().map_while(saved).collect();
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
        // A mark can outlive the entry that set it. Bound the marks separately from the logs.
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
        Some(Self {
            steps: world.author_steps(),
            marks,
            logs: logs.collect(),
        })
    }

    /// Rebinds logs and marks to the restored world and returns how many entries were left out.
    ///
    /// No operation is replayed. A new step seals the last entry against late appends.
    #[doc(hidden)]
    pub fn restore(
        self,
        world: &mut World,
        decode: impl Fn(&World, &str) -> Option<Operation>,
    ) -> Option<(Vec<(String, Log)>, usize)> {
        let steps = self.steps;
        if steps > i64::MAX as u64 {
            return None;
        }
        let mut ids = HashMap::new();
        let mut names = HashSet::new();
        let mut logs = Vec::new();
        let mut omitted = 0usize;
        let decode = |op: &str| decode(world, op);
        for saved in &self.logs {
            if !names.insert(&saved.name)
                || ids.insert(saved.id, authored::next_log()).is_some()
                || saved.first > isize::MAX as usize
                || saved.done.len() + saved.undone.len() > MOST_DONE
            {
                return None;
            }
        }
        for saved in self.logs {
            let mut log = Log {
                name: Some(format!("`{}`", saved.name).into()),
                id: ids[&saved.id],
                dropped: saved.first,
                ..Log::default()
            };
            let mut restore = |entry: SavedEntry| entry.restore(world, &mut ids, steps, &decode);
            let done = saved.done.len();
            let undone = saved.undone.len();
            for entry in saved.done.into_iter().map_while(&mut restore) {
                log.done_bytes = log.done_bytes.saturating_add(entry.bytes);
                if log.done_bytes > MOST_DONE_BYTES {
                    return None;
                }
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
        let mut marks = Vec::new();
        for saved in self.marks {
            let (field, mark) = saved.restore(&mut ids, steps)?;
            if world.entity(field.entity).is_some() {
                marks.push((field, mark?));
            }
        }
        world.start_log_steps(steps + 1);
        for (_, log) in &logs {
            log.name_in(world);
        }
        for (field, mark) in marks {
            world.mark(&field, mark);
        }
        Some((logs, omitted))
    }
}
