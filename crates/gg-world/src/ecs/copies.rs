//! Copies of a prefab's root, spawned without reading the prefab's text: what a horde spawns
//! thousands of a second.

use std::sync::Arc;

use gg_core::Result;
use gg_core::math::DVec3;

use super::scene::Expanding;
use super::table::{AnyColumn, ComponentId};
use super::{Entity, Location, World};
use crate::{Prefab, PrefabRoot, Transform};

/// A prefab's root as [`World::spawn_copy`] copies it.
struct Kept {
    prefab: Prefab,
    /// The prefab's text it was made from; a reload gives another.
    text: Option<Arc<str>>,
    /// The world's component types' revision it was made under.
    revision: u64,
    /// The root's `Transform`, whose rotation and scale a copy keeps.
    transform: Transform,
    /// The root's components, `PrefabRoot` and `Transform` among them, in their table's order.
    /// `None` for a prefab a copy can't stand for, which [`Prefab::spawn`] spawns instead: one of
    /// more than its root, or holding an exclusive field ([`Component::exclusive`]).
    ///
    /// [`Component::exclusive`]: crate::Component::exclusive
    row: Option<Vec<(ComponentId, Box<dyn AnyColumn>)>>,
    /// The table the copies go into, by its components.
    signature: Vec<ComponentId>,
    /// The root's handle in the prefab's world, which its references to itself hold; `None` if it
    /// holds none.
    refers: Option<Entity>,
}

/// The prefabs' roots [`World::spawn_copy`] has made copies of, each kept to copy again.
///
/// A copy of the world makes them anew: they follow from the prefabs' text.
#[derive(Default)]
#[doc(hidden)]
pub struct PrefabCopies {
    kept: Vec<Kept>,
}

impl Clone for PrefabCopies {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl World {
    /// Spawns an instance of `prefab` at `at`, like [`Prefab::spawn`], with the root's rotation
    /// and scale.
    ///
    /// The instance of a prefab of one entity is a copy of its root, which `copies` keeps. That
    /// reads the prefab's text once, while the text and the world's types stay, and allocates
    /// nothing after where the components' `Clone`s don't. A prefab of more, or with an exclusive
    /// field, spawns as [`Prefab::spawn`] spawns it.
    ///
    /// Fails like [`Prefab::spawn`].
    #[doc(hidden)]
    pub fn spawn_copy(
        &mut self,
        copies: &mut PrefabCopies,
        prefab: Prefab,
        at: DVec3,
    ) -> Result<Entity> {
        let text = self.assets.prefab_text(prefab);
        let found = copies.kept.iter().position(|kept| {
            kept.prefab == prefab
                && kept.revision == self.components.revision()
                && match (&kept.text, text) {
                    (Some(kept), Some(text)) => Arc::ptr_eq(kept, text),
                    (kept, text) => kept.is_none() && text.is_none(),
                }
        });
        let at_kept = match found {
            Some(at_kept) => at_kept,
            None => {
                copies.kept.retain(|kept| kept.prefab != prefab);
                copies.kept.push(self.keep(prefab)?);
                copies.kept.len() - 1
            }
        };
        let kept = &copies.kept[at_kept];
        let transform = Transform {
            translation: at,
            ..kept.transform
        };
        let Some(row) = &kept.row else {
            return self.spawn_prefab(prefab, transform);
        };
        let table = self.table(&kept.signature);
        let entity = self.take_slot();
        let id = self.draw_id(entity, &[]);
        self.entity_ids[entity.index as usize] = Some(id);
        let transform_type = self.components.id::<Transform>();
        let tick = self.change_tick.now();
        let into = &mut self.tables[table as usize];
        let at_row = into.entities().len();
        for (position, (component, column)) in row.iter().enumerate() {
            if *component == transform_type {
                into.push(transform_type, transform);
            } else {
                into.push_copy(position, &**column, 0);
            }
        }
        into.push_entity(entity, tick);
        if let Some(handle) = kept.refers {
            for position in 0..row.len() {
                let column = into.row_mut(position, at_row, tick);
                column.entities_mut(at_row, &mut |held| {
                    *held = if *held == handle {
                        entity
                    } else {
                        Entity::DEAD
                    };
                });
            }
        }
        let row = at_row as u32;
        self.meta[entity.index as usize].location = Some(Location { table, row });
        self.version += 1;
        Ok(entity)
    }

    /// `prefab`'s root as copies take it, made from its template.
    fn keep(&mut self, prefab: Prefab) -> Result<Kept> {
        let template = Expanding::default().template(self, prefab)?;
        // Registered first, so the revision kept is the one copies find.
        let root_type = self.components.id::<PrefabRoot>();
        let transform_type = self.components.id::<Transform>();
        let root = &template.parts[0];
        let mut transform = Transform::IDENTITY;
        let mut row: Vec<(ComponentId, Box<dyn AnyColumn>)> = Vec::new();
        for (component, column) in &root.row {
            if *component == transform_type {
                transform = column.vec::<Transform>()[0];
            }
            row.push((*component, column.cloned()));
        }
        if !row
            .iter()
            .any(|&(component, _)| component == transform_type)
        {
            row.push((transform_type, Box::new(vec![Transform::IDENTITY])));
        }
        row.retain(|&(component, _)| component != root_type);
        row.push((root_type, Box::new(vec![PrefabRoot(prefab)])));
        row.sort_unstable_by_key(|&(component, _)| component);
        let mut refers = None;
        for (_, column) in &mut row {
            column.entities_mut(0, &mut |held| {
                if *held == root.handle {
                    refers = Some(root.handle);
                }
            });
        }
        let exclusive =
            (row.iter()).any(|&(component, _)| self.components.exclusive(component).is_some());
        let copied = template.parts.len() == 1 && !exclusive;
        let signature = row.iter().map(|&(component, _)| component).collect();
        Ok(Kept {
            prefab,
            text: self.assets.prefab_text(prefab).cloned(),
            revision: self.components.revision(),
            transform,
            row: copied.then_some(row),
            signature,
            refers,
        })
    }
}
