//! Copies of a prefab's root, spawned without reading the prefab's text: what a horde spawns
//! thousands of a second.

use std::sync::Arc;

use gg_core::Result;
use gg_core::math::DVec3;

use super::scene::Expanding;
use super::table::{AnyColumn, ComponentId};
use super::{Entity, Location, World};
use crate::{ModelRoot, Prefab, PrefabRoot, Transform};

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
    /// more than its root, holding a [`ModelRoot`], or holding an exclusive field
    /// ([`Component::exclusive`]).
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
    /// nothing after where the components' `Clone`s don't. A prefab of more, with a [`ModelRoot`],
    /// or with an exclusive field, spawns as [`Prefab::spawn`] spawns it.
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
        into.push_entity(entity, id, tick);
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
        self.non_empty.set(table as usize);
        self.sync_table_room(table as usize);
        self.note_rows_added(table as usize, 1);
        self.meta[entity.index as usize].location = Some(Location { table, row });
        self.note_slot_life(entity.index);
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
        let model = self
            .component::<ModelRoot>()
            .is_some_and(|model| row.iter().any(|&(component, _)| component == model));
        let copied = template.parts.len() == 1 && !exclusive && !model;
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{Nodes, Part};
    use crate::{ModelNode, WorldInternal};

    #[test]
    fn spawn_copy_notes_slot_life() {
        let mut world = World::seeded(1);
        world.register::<Transform>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        let text = "(entities: {\"0000000000000001\": (Transform: ())})\n";
        let prefab = world.assets_mut().add_prefab(
            "unit.prefab".into(),
            "unit.prefab".into(),
            Some(text.into()),
        );
        let mut copies = PrefabCopies::default();
        for step in 0..2 {
            let before = world.change_tick();
            world.advance();
            let entity = world
                .spawn_copy(&mut copies, prefab, DVec3::new(f64::from(step), 0.0, 0.0))
                .expect("spawned");
            assert!(
                world.lived_since(before),
                "step {step}: lived_since updated"
            );
            assert!(
                world.slot_lived_since(entity.slot(), before),
                "step {step}: slot_lived_since updated"
            );
            let mut mask = vec![0u64; entity.slot() / 64 + 1];
            mask[entity.slot() / 64] |= 1u64 << (entity.slot() % 64);
            assert!(
                world.any_slot_lived_since(&mask, before),
                "step {step}: any_slot_lived_since updated"
            );
        }
    }

    #[test]
    fn spawn_copy_spawns_model_root_nodes() {
        let mut world = World::seeded(2);
        world.register::<Transform>().expect("registered");
        world.register::<PrefabRoot>().expect("registered");
        world.register::<ModelRoot>().expect("registered");
        world.register::<ModelNode>().expect("registered");
        let nodes = Nodes {
            parts: vec![
                Part {
                    name: Some("hull".into()),
                    transform: Transform::IDENTITY,
                    parent: None,
                    primitive: None,
                    light: None,
                    skin: None,
                },
                Part {
                    name: Some("turret".into()),
                    transform: Transform::IDENTITY,
                    parent: Some(0),
                    primitive: None,
                    light: None,
                    skin: None,
                },
            ],
            ..Nodes::default()
        };
        let model = world
            .assets_mut()
            .add_model("ship.gltf".into(), "ship.gltf".into(), nodes);
        let text =
            "(entities: {\"0000000000000001\": (ModelRoot: (\"ship.gltf\"), Transform: ())})\n";
        let prefab = world.assets_mut().add_prefab(
            "ship.prefab".into(),
            "ship.prefab".into(),
            Some(text.into()),
        );
        let mut copies = PrefabCopies::default();
        for at in [DVec3::new(1.0, 0.0, 0.0), DVec3::new(2.0, 3.0, 0.0)] {
            let root = world.spawn_copy(&mut copies, prefab, at).expect("spawned");
            assert_eq!(world.get::<ModelRoot>(root), Some(&ModelRoot(model)));
            assert_eq!(world.get::<Transform>(root).expect("alive").translation, at);
            let kids: Vec<Entity> = world.children(root).expect("alive").collect();
            assert_eq!(kids.len(), 1, "hull node spawned");
            assert_eq!(world.get::<ModelNode>(kids[0]), Some(&ModelNode(0)));
            let grand: Vec<Entity> = world.children(kids[0]).expect("alive").collect();
            assert_eq!(grand.len(), 1, "turret node spawned");
            assert_eq!(world.get::<ModelNode>(grand[0]), Some(&ModelNode(1)));
        }
    }
}
