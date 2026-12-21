//! What the panels show, and what waits to change it.
//!
//! The panels show a world by its entities' IDs: a [`World`], or a game's in another process
//! through the tool API. They draw the world as it will be after what waits to change it.

use std::borrow::Cow;
use std::ops::Range;

use super::Edit;
use crate::reflect::{Types, Value};
use crate::{EntityId, World};

/// A world as the panels read it, by its entities' IDs.
///
/// It is [`World`]'s own, or the remote Inspector's copy of a game's.
pub(super) trait Inspected {
    fn types(&self) -> &Types;

    /// Component types, in the order they registered.
    fn component_types(&self) -> Box<dyn Iterator<Item = &str> + '_>;

    /// `None` while that isn't known, such as for an entity another process has just made.
    fn alive(&self, id: EntityId) -> Option<bool>;

    /// The entity's [`Name`](crate::Name), or a model's node's name in the model's file.
    ///
    /// See [`World::name`].
    fn name(&self, id: EntityId) -> Option<String>;

    fn parent(&self, id: EntityId) -> Option<EntityId>;

    /// In their order.
    fn children(&self, id: EntityId) -> Box<dyn Iterator<Item = EntityId> + '_>;

    /// Whether `id` has at least one child (used by the Entities tree's expand arrow without
    /// requiring all children to be loaded).
    fn has_children(&self, id: EntityId) -> bool {
        self.children(id).next().is_some()
    }

    /// Whether `id`'s full child list is currently loaded in memory.
    #[allow(dead_code)]
    fn children_known(&self, _id: EntityId) -> bool {
        true
    }

    /// Whether Find searches all entities synchronously in memory, vs querying the game over the
    /// tool API.
    fn searches_locally(&self) -> bool {
        true
    }

    /// Component types, in the order they registered.
    fn components(&self, id: EntityId) -> Vec<&str>;

    /// The whole component `name`.
    ///
    /// `None` while it isn't known. `Err` says why it can't be read.
    fn component(&self, id: EntityId, name: &str) -> Option<Result<Cow<'_, Value>, String>>;

    /// What an add of component type `name` gives, or why an add would be refused.
    fn default_of(&self, name: &str) -> Result<Value, String>;

    /// How many entities have component `with`, or how many there are.
    ///
    /// `Err` says why they can't be listed.
    fn count(&self, with: Option<&str>) -> Result<usize, String>;

    /// The entities with component `with`, or all, at places `rows` among them, in query order.
    fn page(&self, with: Option<&str>, rows: Range<usize>) -> Vec<EntityId>;

    /// How many entities have no parent.
    fn roots(&self) -> usize;

    /// The entities without a parent at places `at`, in [`World::roots`]' order.
    ///
    /// `at` is a range so a page of the tree takes them in one go.
    fn roots_page(&self, at: Range<usize>) -> Vec<EntityId>;

    /// The entity's place among those without a parent, if it's one.
    fn root_index(&self, id: EntityId) -> Option<usize>;

    /// What an entity field holding `value` shows.
    fn entity_label(&self, value: &Value) -> String;

    /// What a texture, model or font field holding `value` shows.
    fn asset_label(&self, value: &Value) -> String;

    /// What differs from the entity's prefab, like the tool API's `entity` reports it.
    ///
    /// `None` for a non-instance, or while unknown.
    fn instance(&self, id: EntityId) -> Option<Cow<'_, gg_api::Instanced>>;

    /// Whether the Entities panel saves prefabs, like the tool API's `save_prefab`.
    ///
    /// Only a game's world, through the API, saves them. A save writes files. A replay or lockstep
    /// peer of a game's own Inspector's commands wouldn't have those files.
    fn saves_prefabs(&self) -> bool {
        false
    }

    /// Why the world isn't shown yet, such as while another process is reached.
    fn waiting(&self) -> Option<&str> {
        None
    }
}

impl Inspected for World {
    fn types(&self) -> &Types {
        World::types(self)
    }

    fn component_types(&self) -> Box<dyn Iterator<Item = &str> + '_> {
        Box::new(World::component_types(self))
    }

    fn alive(&self, id: EntityId) -> Option<bool> {
        Some(self.entity(id).is_some())
    }

    fn name(&self, id: EntityId) -> Option<String> {
        World::name(self, self.entity(id)?).map(str::to_owned)
    }

    fn parent(&self, id: EntityId) -> Option<EntityId> {
        let parent = World::parent(self, self.entity(id)?).ok()??;
        Some(self.id(parent).expect("a parent is alive"))
    }

    fn children(&self, id: EntityId) -> Box<dyn Iterator<Item = EntityId> + '_> {
        let children = self
            .entity(id)
            .and_then(|entity| World::children(self, entity).ok());
        let ids = children.into_iter().flatten();
        Box::new(ids.map(|child| self.id(child).expect("a child is alive")))
    }

    fn components(&self, id: EntityId) -> Vec<&str> {
        let components = self
            .entity(id)
            .and_then(|entity| self.components_of(entity).ok());
        components.into_iter().flatten().collect()
    }

    fn component(&self, id: EntityId, name: &str) -> Option<Result<Cow<'_, Value>, String>> {
        let value = self.get_field(self.entity(id)?, name, "");
        Some(value.map(Cow::Owned).map_err(|error| error.to_string()))
    }

    fn default_of(&self, name: &str) -> Result<Value, String> {
        World::default_of(self, name).map_err(|error| error.to_string())
    }

    fn count(&self, with: Option<&str>) -> Result<usize, String> {
        let entities = self.entities(with).map_err(|error| error.to_string())?;
        Ok(entities.len())
    }

    fn page(&self, with: Option<&str>, rows: Range<usize>) -> Vec<EntityId> {
        let Ok(entities) = self.entities(with) else {
            return Vec::new();
        };
        let page = entities.skip(rows.start).take(rows.len());
        page.map(|entity| self.id(entity).expect("the world lists living entities"))
            .collect()
    }

    fn roots(&self) -> usize {
        World::roots(self).len()
    }

    fn roots_page(&self, at: Range<usize>) -> Vec<EntityId> {
        // A skip steps over whole tables, like `nth`.
        let page = World::roots(self).skip(at.start).take(at.len());
        page.map(|root| self.id(root).expect("a root is alive"))
            .collect()
    }

    fn root_index(&self, id: EntityId) -> Option<usize> {
        World::root_index(self, self.entity(id)?)
    }

    fn entity_label(&self, value: &Value) -> String {
        match value {
            // A despawned entity has no ID, only its handle.
            &Value::Entity(entity) => match self.id(entity) {
                Some(id) => id.to_string(),
                None => entity.to_string(),
            },
            _ => "?".to_owned(),
        }
    }

    fn asset_label(&self, value: &Value) -> String {
        match *value {
            // Shown by its path. Picking another comes with the Assets panel's images.
            Value::Texture(texture) => match self.assets().path(texture) {
                Some(path) => path.to_owned(),
                None => format!("texture {}", texture.index()),
            },
            Value::Model(model) => self.assets().model_path(model).to_owned(),
            Value::Font(font) => self.assets().font_path(font).to_owned(),
            Value::Prefab(prefab) => self.assets().prefab_path(prefab).to_owned(),
            _ => "?".to_owned(),
        }
    }

    /// Found again each frame by parsing the prefab's text, only for the picked entity.
    fn instance(&self, id: EntityId) -> Option<Cow<'_, gg_api::Instanced>> {
        crate::api::instanced(self, self.entity(id)?).map(Cow::Owned)
    }
}

/// A pending (or applied awaiting refresh) prefab revert on `id`'s `component` at `path`
/// (empty `path` reverts the whole component).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Reverting {
    pub(super) id: EntityId,
    pub(super) component: String,
    pub(super) path: String,
}

/// What waits to change what the panels show.
///
/// The panels draw what they show as it will be after:
///
/// - the sets of the picked entity's fields, in order;
/// - the adds and removes of components (`true` for an add), in order;
/// - the prefab reverts of components or fields, in order;
/// - the edits Undo and Redo would step through, in words.
#[derive(Default)]
pub(super) struct Pending {
    pub(super) waiting: Vec<Edit>,
    pub(super) changes: Vec<(EntityId, String, bool)>,
    pub(super) reverts: Vec<Reverting>,
    pub(super) undo: Option<String>,
    pub(super) redo: Option<String>,
}

impl Pending {
    /// Whether an add (`Some(true)`) or a remove (`Some(false)`) of component `name` of entity
    /// `id` waits.
    ///
    /// If several wait, it is the last.
    pub(super) fn change(&self, id: EntityId, name: &str) -> Option<bool> {
        let changes = self.changes.iter().rev();
        let mut of = changes.filter(|(entity, component, _)| *entity == id && component == name);
        of.next().map(|&(_, _, adds)| adds)
    }

    /// Whether a whole-component prefab revert of `component` on `id` waits.
    pub(super) fn reverts_component(&self, id: EntityId, component: &str) -> bool {
        self.reverts
            .iter()
            .any(|r| r.id == id && r.component == component && r.path.is_empty())
    }

    /// Whether a prefab revert of `field` (or whole `component`) on `id` waits.
    pub(super) fn reverts_field(&self, id: EntityId, component: &str, field: &str) -> bool {
        self.reverts.iter().any(|r| {
            r.id == id && r.component == component && (r.path.is_empty() || r.path == field)
        })
    }
}
