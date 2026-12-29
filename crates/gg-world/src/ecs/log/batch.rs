//! State kept until all operations of an edit have been accepted.

use gg_core::Result;

use super::{Inverse, Operation, World};
use crate::ecs::table::WriteMarks;
use crate::ecs::{ComponentId, Location};
use crate::{ModelRoot, PrefabRoot};

/// A single operation checks before changing structure. A delete may first clear references
/// with sets. For those sets and ordinary field batches, typed inverses plus the original
/// change marks suffice. A reparent in place counts as several, for the set that follows it.
///
/// A structural batch can also change row order, sibling links, slots, the ID stream and
/// pending script hooks. Stage it until even its implicit sets succeed. An exclusive set can
/// write other rows, so a batch containing one takes the same path.
pub(super) struct Batch<'a> {
    live: &'a mut World,
    staged: Option<Box<World>>,
    inverses: Vec<Inverse>,
    writes: Vec<Write>,
    keep_marks: bool,
}

impl<'a> Batch<'a> {
    pub(super) fn new(live: &'a mut World, operations: &[Operation]) -> Self {
        let multiple =
            operations.len() > 1 || matches!(operations, [Operation::ReparentInPlace { .. }]);
        let stage = multiple && operations.iter().any(|op| !ordinary_set(live, op));
        Self {
            staged: stage.then(|| Box::new(live.stage_edit())),
            live,
            inverses: Vec::with_capacity(operations.len()),
            writes: Vec::new(),
            keep_marks: multiple || matches!(operations, [Operation::Delete { .. }]),
        }
    }

    pub(super) fn world(&self) -> &World {
        self.staged.as_deref().unwrap_or(self.live)
    }

    pub(super) fn apply(&mut self, operation: &mut Operation) -> Result<&Inverse> {
        let inverse = if let Some(staged) = &mut self.staged {
            staged.apply(operation)?
        } else {
            // A field can fail its enclosing type's validation after taking a mutable row.
            let write = Write::before(self.live, operation);
            match self.live.apply(operation) {
                Ok(inverse) => {
                    if self.keep_marks {
                        self.writes.extend(write);
                    }
                    inverse
                }
                Err(error) => {
                    super::roll_back(self.live, std::mem::take(&mut self.inverses));
                    for write in self.writes.drain(..).chain(write).rev() {
                        write.restore(self.live);
                    }
                    return Err(error);
                }
            }
        };
        self.inverses.push(inverse);
        Ok(self.inverses.last().expect("just pushed"))
    }

    pub(super) fn commit(self) -> Vec<Inverse> {
        if let Some(staged) = self.staged {
            self.live.publish_edit(*staged);
        }
        self.inverses
    }
}

/// Whether `op` sets a field that touches nothing else, so that its inverse rolls it back exactly.
pub(super) fn ordinary_set(world: &World, op: &Operation) -> bool {
    let (Operation::Set {
        component, path, ..
    }
    | Operation::Revert {
        component, path, ..
    }) = op
    else {
        return false;
    };
    let Some(id) = world.component_named(component) else {
        // The operation itself reports the unknown type.
        return true;
    };
    Some(id) != world.component::<ModelRoot>()
        && Some(id) != world.component::<PrefabRoot>()
        && !world
            .components
            .exclusive(id)
            .is_some_and(|field| path.is_empty() || path == field)
}

struct Write {
    at: Location,
    id: ComponentId,
    count: u64,
    marks: WriteMarks,
}

impl Write {
    fn before(world: &World, operation: &Operation) -> Option<Self> {
        let (Operation::Set {
            entity, component, ..
        }
        | Operation::Revert {
            entity, component, ..
        }) = operation
        else {
            return None;
        };
        let at = world.location(world.entity(*entity)?)?;
        let id = world.component_named(component)?;
        Some(Self {
            at,
            id,
            count: world.component_writes(id),
            marks: world.tables[at.table as usize].write_marks(id, at.row as usize)?,
        })
    }

    fn restore(self, world: &mut World) {
        world.tables[self.at.table as usize].restore_marks(
            self.id,
            self.at.row as usize,
            self.marks,
        );
        if let Some(count) = world.component_writes.get_mut(self.id.0 as usize) {
            *count = self.count;
        }
    }
}
