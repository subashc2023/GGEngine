//! Inverses that another build can check and apply through the ordinary operations.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};

use super::{EntityId, Excluded, Inverse, Operation, PrefabRoot, Undo, World, holds_opaque};

#[derive(Serialize, Deserialize)]
pub(in crate::ecs) struct SavedInverse {
    action: Action,
    trues: Vec<(String, u64)>,
    exclusive: Vec<SavedExclusive>,
}

#[derive(Serialize, Deserialize)]
struct SavedExclusive {
    to: bool,
    fields: Vec<(u64, String, String)>,
}

#[derive(Serialize, Deserialize)]
enum Action {
    Apply(String),
    Uncreate(Vec<u64>),
}

impl Inverse {
    /// A snapshot ends every gesture and append, so the whole column kept for a set's exact
    /// rollback can go. An opaque edit or a vacated slot needs the old world's typed state.
    pub(in crate::ecs) fn saved(
        &self,
        world: &World,
        encode: &impl Fn(&Operation) -> Option<String>,
    ) -> Option<SavedInverse> {
        if !self.of(world) {
            return None;
        }
        let mut exclusive = Vec::new();
        let mut action = &self.undo;
        while let Undo::Exclusive { undo, excluded, to } = action {
            let fields = excluded.iter().map(|field| {
                (
                    field.entity.get(),
                    field.component.to_string(),
                    field.field.to_owned(),
                )
            });
            exclusive.push(SavedExclusive {
                to: *to,
                fields: fields.collect(),
            });
            action = undo;
        }
        let action = match action {
            Undo::Apply(op)
            | Undo::Set {
                set: op,
                before: None,
                ..
            } => Action::Apply(encode(op)?),
            Undo::Uncreate(ids) => Action::Uncreate(ids.iter().map(|id| id.get()).collect()),
            Undo::Put {
                entity,
                component,
                column,
            } => {
                let value = column.value(0);
                if holds_opaque(&value) {
                    return None;
                }
                Action::Apply(encode(&Operation::Add {
                    entity: *entity,
                    component: world.components.name_of(*component)?.to_owned().into(),
                    value,
                })?)
            }
            Undo::Link { entity, column } => {
                let &PrefabRoot(prefab) = column.vec::<PrefabRoot>().first()?;
                Action::Apply(encode(&Operation::Link {
                    entity: *entity,
                    prefab,
                })?)
            }
            _ => return None,
        };
        let trues = self.trues.iter().map(|&(component, entity)| {
            Some((
                world.components.name_of(component)?.to_owned(),
                entity.get(),
            ))
        });
        Some(SavedInverse {
            action,
            trues: trues.collect::<Option<_>>()?,
            exclusive,
        })
    }
}

impl SavedInverse {
    pub(in crate::ecs) fn restore(
        self,
        world: &World,
        decode: &impl Fn(&str) -> Option<Operation>,
    ) -> Option<Inverse> {
        let mut undo = match self.action {
            Action::Apply(text) => {
                let op = decode(&text)?;
                match op {
                    Operation::Create { .. }
                    | Operation::Duplicate { .. }
                    | Operation::Revert { .. } => return None,
                    Operation::Set { .. } => Undo::Set {
                        set: op,
                        before: None,
                        kept: None,
                    },
                    _ => Undo::Apply(op),
                }
            }
            Action::Uncreate(ids) => {
                let ids = ids
                    .into_iter()
                    .map(EntityId::new)
                    .collect::<Option<Vec<_>>>()?;
                if ids.is_empty() || ids.iter().collect::<HashSet<_>>().len() != ids.len() {
                    return None;
                }
                Undo::Uncreate(ids)
            }
        };
        if self.exclusive.len() > super::super::MAX_DEPTH as usize {
            return None;
        }
        for SavedExclusive { to, fields } in self.exclusive.into_iter().rev() {
            let excluded = fields.into_iter().map(|(id, component, path)| {
                let ty = world.components.named(&component)?;
                let field = world.components.exclusive(ty)?;
                (path == field).then_some(Excluded {
                    entity: EntityId::new(id)?,
                    component: component.into(),
                    field,
                })
            });
            undo = Undo::Exclusive {
                undo: Box::new(undo),
                excluded: excluded.collect::<Option<_>>()?,
                to,
            };
        }
        let trues = self.trues.into_iter().map(|(component, id)| {
            let ty = world.components.named(&component)?;
            world.components.exclusive(ty)?;
            Some((ty, EntityId::new(id)?))
        });
        let mut trues = trues.collect::<Option<Vec<_>>>()?;
        // Registration order may have changed, and exclude_again does a binary search.
        trues.sort_unstable();
        Some(Inverse {
            world: world.serial(),
            undo,
            trues,
            turned: None,
        })
    }
}
