//! How an instance's entities stand otherwise than their prefab gives them, for an unlink's undo.
//!
//! A game's code may move, change or despawn an instance's entities. So the undo of an unlink
//! compares them with the prefab and with what the unlink found.

use gg_core::{Error, Result};
use gg_diag::About;

use super::{ComponentId, EntityId, Expanding, Instance, Prefab, PrefabRoot, World};
use crate::codes;

/// One way an instance's entity stands otherwise than its prefab gives it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Unlike {
    pub(super) entity: EntityId,
    pub(super) how: How,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum How {
    /// It isn't in the world.
    Gone,
    /// It's under this entity, or a root.
    Under(Option<EntityId>),
    /// It lacks this component.
    Lacks(ComponentId),
    /// It links this prefab, and its own links it to another or none.
    Links(Prefab),
}

impl World {
    /// Each way `instance`'s entities stand otherwise than its prefab gives them, in its parts'
    /// order.
    ///
    /// [`linkable`](Self::linkable) refuses each. Values that differ aren't among them.
    pub(super) fn unlike(&self, instance: &Instance) -> Vec<Unlike> {
        let link = self.component::<PrefabRoot>();
        let mut unlike = Vec::new();
        for (part, (of, &id)) in instance
            .template
            .parts
            .iter()
            .zip(&instance.ids)
            .enumerate()
        {
            let mut add = |how| unlike.push(Unlike { entity: id, how });
            let Some(entity) = self.entity(id) else {
                add(How::Gone);
                continue;
            };
            let up = self.parent(entity).expect("alive");
            let up = up.map(|up| self.id(up).expect("a parent is alive"));
            if part > 0 && up != of.parent.map(|up| instance.ids[up]) {
                add(How::Under(up));
            }
            let at = self.location(entity).expect("alive");
            let table = &self.tables[at.table as usize];
            for component in instance.components(self, part) {
                if !table.has(component) {
                    add(How::Lacks(component));
                }
            }
            if part > 0
                && let Some(&PrefabRoot(held)) = self.get::<PrefabRoot>(entity)
            {
                let given = of.row.iter().find(|&&(of, _)| Some(of) == link);
                if given.is_none_or(|(_, given)| given.vec::<PrefabRoot>()[0].0 != held) {
                    add(How::Links(held));
                }
            }
        }
        unlike
    }

    /// Whether `entity`, unlinked from `prefab`, can link it again. The unlink found its
    /// instance's entities `unlike` the prefab.
    ///
    /// Each must be as the prefab gives it or as the unlink found it. Fails like a link for one
    /// that has changed since, as another author may have changed it.
    pub(super) fn can_link_back(
        &self,
        entity: EntityId,
        prefab: Prefab,
        unlike: &[Unlike],
    ) -> Result<()> {
        let refused = |error: Error| {
            let message = format!("can't link {entity} again: {error}");
            let about = About::default().entity(entity.get());
            crate::about_too(error.with_message(message), about)
        };
        let link = self.component::<PrefabRoot>();
        self.can_put(entity, link.expect("an unlink's"))?;
        let root = self.living(entity).expect("checked alive");
        self.not_a_node(root).map_err(refused)?;
        self.not_a_loaded_prefabs(root).map_err(refused)?;
        let template = Expanding::default().template(self, prefab);
        let template = template.map_err(refused)?;
        let ids = template.ids(entity).map_err(refused)?;
        let now = self.unlike(&Instance { template, ids });
        let Some(since) = now.iter().find(|one| !unlike.contains(one)) else {
            return Ok(());
        };
        let id = since.entity;
        let (code, what) = match since.how {
            How::Gone => (
                codes::ECS_PREFAB_MISSING,
                format!("entity {id}, which isn't there"),
            ),
            How::Under(_) => (
                codes::ECS_PREFAB_PARENT,
                format!("entity {id} under another parent than it has"),
            ),
            How::Lacks(component) => {
                let name = self.components.name(component);
                (
                    codes::ECS_PREFAB_MISSING,
                    format!("entity {id} a `{name}`, which it lacks"),
                )
            }
            How::Links(_) => (
                codes::ECS_PREFAB_ENTITY,
                format!("entity {id} another `PrefabRoot` than it has, or none"),
            ),
        };
        let message = format!(
            "prefab `{}` gives {what}: an unlink undoes where each entity is as the prefab gives \
             it or as the unlink found it",
            self.assets.prefab_path(prefab)
        );
        let about = About::default().entity(id.get());
        Err(refused(Error::new(code, message).with_about(about)))
    }
}
