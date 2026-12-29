//! Scenes: entities and their components as canonical text.
//!
//! Saving the same entities gives the same bytes, and changing a field changes only its lines. The
//! engine writes the text; `ron` only reads it, through seeds driven by reflection's descriptions.
//! Files are written whole or not at all.
//!
//! A prefab is a scene of one subtree. An entity with a [`PrefabRoot`](crate::PrefabRoot) is a
//! linked instance. A scene saves only what differs from its prefab, and the prefab's
//! [template](Template) gives the rest on load. A placed prefab is a copy, with IDs mixed from its
//! own.
//!
//! The canonical form:
//!
//! - A scene is `(entities: {...})`: each entity under its ID, as a string, in the order of IDs.
//! - An entity's components go by their types' names, in the order of the names. A component's
//!   fields go in its description's order, and every field is written. No type's name is written,
//!   so a rename touches only its keys.
//! - A struct or a variant with fields, and a list with elements, is a block, one part to a line.
//!   A value of one part, `Some(v)` or a one-field tuple's `(v)`, wraps that part and keeps its
//!   form. Leaves are inline: floats as `float` writes them, strings as `quote` escapes them.
//! - A child's `Parent` is its parent's ID. A root's `Parent` isn't saved. Nor is the `Parent` of
//!   an instance's entity where it's the one its prefab gives.
//! - A texture, a model, a font or a prefab is saved by its name: its asset ID, or else its path.
//! - What's opaque isn't saved: a load builds each component on
//!   [`Component::base`](crate::Component::base).
//! - Values nest at most [`MAX_DEPTH`] levels.
//!
//! A load takes more than the canonical form, so a scene written by hand names only what it needs:
//!
//! - A field left out takes its default.
//! - An integer stands for a float: `scale: (2, 1, 1)`.
//! - An asset goes by its path from the asset root, like `ModelRoot("models/rock.gltf")`, with or
//!   without an ID file. A save writes its ID.

#[cfg(feature = "dev")]
mod publish;
#[cfg(feature = "dev")]
pub use publish::write_scenes;
mod read;
#[cfg(feature = "dev")]
pub use read::cells_folders;
#[cfg(feature = "dev")]
pub(super) use read::links;
#[cfg(feature = "dev")]
mod scalar;
mod template;
#[cfg(test)]
pub(super) mod tests;
mod write;

use std::borrow::Cow;
use std::collections::HashMap;
use std::io;
use std::mem;
use std::path::{Path, PathBuf};

use gg_core::{Error, Result};

use super::hasher::Keyed;
use super::id::{self, EntityId};
use super::table::ComponentId;
use super::{Entity, Location, MAX_HIERARCHY_DEPTH, Parent, World};
use crate::ModelRoot;
use crate::codes;
use crate::reflect::{Meta, Show};
use crate::registry::Asset;
use read::{Loaded, ParsedScene};
pub(super) use template::{Expanding, Template, TemplateCache};
pub(crate) use write::Gone;
#[cfg(feature = "dev")]
pub use write::{SavedSet, SceneBaseline};
#[cfg(feature = "dev")]
pub(crate) use write::{entity_matches_baseline, prepare_saved_set, save_cell_roots};
pub use write::{float, quote};

/// The most levels a scene's values nest.
///
/// A component's value is the first level. Each value inside a struct, variant, option, list or
/// array is one level deeper.
#[doc(hidden)]
pub const MAX_DEPTH: u32 = 64;

/// The most bytes of a scene file's text that a snapshot from a host or server may hold: the most
/// a run reads of its own (`Context::read_scene_text`).
#[doc(hidden)]
pub const MOST_SCENE: usize = 16 << 20;

/// The hints of a component's value, because a component's value has no field's hints.
pub(super) static NO_HINTS: Meta = Meta {
    min: None,
    max: None,
    show: Show::Plain,
    doc: Cow::Borrowed(""),
};

/// Writes scene `text` (as [`World::save_scene`] gives) to the file at `path`, whole or not at all.
///
/// It writes and flushes a temporary file beside the file, then renames the temporary file over
/// it. So a crash or power loss leaves the last file whole. Through a link it writes the file the
/// link names, keeping its permissions. It makes no directories.
///
/// Fails with `scene.file`, naming the path, if the text exceeds [`MOST_SCENE`] or the file
/// is read only or can't be written or replaced.
pub fn write_scene(path: &Path, text: &str) -> Result<()> {
    let _zone = gg_core::zone!();
    check_scene_save(path)?;
    check_size(path, text)?;
    gg_core::files::write_whole(path, text.as_bytes()).map_err(|e| {
        let message = format!("can't save the scene to {}", path.display());
        Error::new(codes::SCENE_FILE, message).with_source(e)
    })
}

fn recovery_list(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".gg-save");
    PathBuf::from(name)
}

/// Refuses a scene whose save may have stopped between files.
///
/// # Errors
///
/// - `scene.file` if the recovery list exists or can't be checked.
#[doc(hidden)]
pub fn check_scene_save(path: &Path) -> Result<()> {
    let target = std::fs::canonicalize(path).ok();
    let list = recovery_list(target.as_deref().unwrap_or(path));
    match list.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => {
            let message = format!("can't check the scene recovery list {}", list.display());
            Err(Error::new(codes::SCENE_FILE, message).with_source(e))
        }
        Ok(_) => {
            let message = format!(
                "a save of {} is unfinished. Wait for it to finish. If interrupted, restore the \
                 files listed in {} and remove the list before opening or saving the scene",
                path.display(),
                list.display()
            );
            Err(Error::new(codes::SCENE_FILE, message))
        }
    }
}

fn check_size(path: &Path, text: &str) -> Result<()> {
    if text.len() > MOST_SCENE {
        let message = format!(
            "can't save {} to {} bytes, past the scene limit of {MOST_SCENE} bytes",
            path.display(),
            text.len()
        );
        return Err(Error::new(codes::SCENE_FILE, message));
    }
    Ok(())
}

/// The text of the scene file at `path`, whole, for [`World::load_scene`].
///
/// Fails with `scene.file`, naming the path, if it can't be read, isn't a regular file or isn't
/// UTF-8.
pub fn read_scene(path: &Path) -> Result<String> {
    let _zone = gg_core::zone!();
    check_scene_save(path)?;
    scene_text(path, gg_core::files::read_file(path, u64::MAX))
}

/// The text of the scene file at `path` from what reading its bytes gave, failing like
/// [`read_scene`]. The engine reads a game's package through it.
#[doc(hidden)]
pub fn scene_text(path: &Path, read: io::Result<Vec<u8>>) -> Result<String> {
    let error = || {
        let message = format!("can't read the scene from {}", path.display());
        Error::new(codes::SCENE_FILE, message)
    };
    let bytes = read.map_err(|e| error().with_source(e))?;
    String::from_utf8(bytes).map_err(|e| error().with_source(e))
}

/// A name in a scene's text, for [`World::refused_names`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum SceneName<'a> {
    /// What a field of an asset's type names.
    Asset(Asset<&'a str>),
    /// A string in a component of a type the world doesn't know, which may name anything.
    Text(&'a str),
}

/// What [`World::scene_readable`] leaves out of an entity's component.
#[cfg(feature = "dev")]
#[derive(Clone, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub struct Cut {
    pub entity: EntityId,
    pub component: String,
    /// The field, as [`World::get_field`] takes it; empty for the whole component.
    pub path: String,
}

impl World {
    /// `roots` and their descendants as canonical scene text; one root makes a prefab.
    ///
    /// - Opaque components (such as [`MeshDraw`](gg_renderer::MeshDraw)) and opaque fields aren't
    ///   saved.
    /// - A texture, model, font or prefab is saved by name: its asset ID, else its path as
    ///   `App::root` names it (`Context::add_texture`).
    /// - A root's [`Parent`] isn't saved, since its parent isn't.
    /// - A reference to an entity that isn't alive, such as a despawned target, is saved as `None`
    ///   in an `Option` and left out of a list. Elsewhere, such as in a bare field or an array, its
    ///   component isn't saved, unless an instance's prefab gives that component.
    /// - A model's nodes aren't saved; its root's load respawns them ([`ModelRoot`]).
    /// - An instance whose prefab root is saved is saved as what differs from its prefab
    ///   ([`PrefabRoot`](crate::PrefabRoot)). That is its root's `PrefabRoot`, `Transform` and
    ///   other differences, and each entity the prefab gives where something differs. A
    ///   named-field struct is saved as its differing fields. Its prefab's entities go with it,
    ///   like a model's nodes.
    ///
    /// Each component is checked like [`World::set_field`] checks a value, and rebuilt like a load
    /// builds it, so every saved scene loads.
    ///
    /// Fails with:
    ///
    /// - `ecs.no_entity` for a root that isn't alive. Also for a component an instance's prefab
    ///   gives that refers to an entity that isn't alive, outside an `Option` or a list, because
    ///   the prefab's component would load in its place.
    /// - `ecs.model_node` for a root that's a model's node; `scene.model_node` for an entity under
    ///   a node that isn't one.
    /// - `scene.prefab_missing` for an instance missing an entity or component its prefab gives,
    ///   because code took it away.
    /// - `scene.prefab_parent` for an entity an instance gives that code made a root or put under
    ///   an unsaved one. A load would put it back under its prefab's parent.
    /// - The error of an instance's prefab's template failing to load.
    /// - `scene.outside` for a reference to an unsaved entity.
    /// - `reflect.opaque` for opaque state in a list or option, or in a variant or option a load
    ///   would have to make.
    /// - `asset.unnamed` for a texture not loaded from a file.
    /// - `scene.bad_name` for a name that isn't an ASCII identifier.
    /// - `scene.too_deep` for a value nested more than 64 levels.
    /// - `set_field`'s errors for a value it refuses.
    ///
    /// Every error names the entity, the component and the path.
    pub fn save_scene(&self, roots: &[Entity]) -> Result<String> {
        self.save_scene_noting(roots).map(|(text, _)| text)
    }

    /// Like [`save_scene`](Self::save_scene), with the references to entities not alive that it
    /// saved as `None` or left out.
    ///
    /// Fails like `save_scene`.
    #[doc(hidden)]
    pub fn save_scene_noting(&self, roots: &[Entity]) -> Result<(String, Vec<Gone>)> {
        let _zone = gg_core::zone!();
        write::save(self, roots, true)
    }

    /// Like [`save_scene`](Self::save_scene), but exactly `entities`, without descendants.
    ///
    /// An entity whose parent isn't among them is written as a root. A child the game made under
    /// one of them isn't saved.
    ///
    /// Fails like `save_scene`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn save_entities(&self, entities: &[Entity]) -> Result<String> {
        self.save_entities_noting(entities).map(|(text, _)| text)
    }

    /// Like [`save_entities`](Self::save_entities), with the references to entities not alive
    /// that it saved as `None` or left out.
    ///
    /// Fails like `save_scene`.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn save_entities_noting(&self, entities: &[Entity]) -> Result<(String, Vec<Gone>)> {
        let _zone = gg_core::zone!();
        write::save(self, entities, false)
    }

    /// `root` and its descendants as canonical prefab text.
    ///
    /// Linking `root` to the text ([`Operation::Link`](crate::ecs::Operation::Link)) makes `root`
    /// an instance that keeps its entities as they are, under their IDs.
    ///
    /// - Each of the prefab's own entities, `root` too, gets the local ID that the instance rooted
    ///   at `root` mixes to its ID ([`id::unlinked`]).
    /// - Each inner instance's IDs are mixed again from its root's, like a prefab's text has them.
    /// - Each entity is saved like [`save_scene`](Self::save_scene) saves it, except the root's
    ///   `Transform` (the instance's own) is the identity, so the prefab sits at its root, and the
    ///   root's `Streamed` (its cell's) is left out.
    ///
    /// Fails like `save_scene` (`scene.outside` for a reference outside the subtree), and with:
    ///
    /// - `ecs.prefab_entity` for a root an instance's prefab gives.
    /// - `scene.prefab_variant` for an instance's root, because a prefab whose root links another
    ///   is refused.
    /// - `ecs.bad_id` for the one ID no local ID mixes to. Also for two entities that would get the
    ///   same local ID, which only chance gives.
    /// - The error of linking `root` to the text (`linkable`), so a save that
    ///   couldn't link writes nothing.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn save_prefab(&self, root: Entity) -> Result<String> {
        let _zone = gg_core::zone!();
        self.locate(root)?;
        self.not_a_node(root)?;
        self.not_a_prefabs(root)?;
        if self.get::<crate::PrefabRoot>(root).is_some() {
            return Err(Error::new(
                codes::SCENE_PREFAB_VARIANT,
                format!(
                    "entity {} is an instance's root, and a prefab whose root links another is \
                     refused: unlink it first",
                    self.name_of(root)
                ),
            ));
        }
        let (text, _) = write::save(self, &[root], true)?;
        let mut scratch = self.scratch();
        let parsed = read::parse(&scratch, &text, true, &mut Expanding::default())?;
        let held = self.id(root).expect("alive");
        let unmixable = |id: EntityId| {
            let message = format!(
                "entity {id} has the one ID that no local ID mixes to under entity {held}: give it \
                 another ID first"
            );
            Error::new(codes::ECS_BAD_ID, message)
        };
        let ids = (0..parsed.entities.len()).map(|at| {
            local_id(&parsed.entities, &parsed.spawned, held, at)
                .ok_or_else(|| unmixable(parsed.entities[at].id))
        });
        let ids: Vec<EntityId> = ids.collect::<Result<_>>()?;
        let distinct: std::collections::HashSet<EntityId> = ids.iter().copied().collect();
        if distinct.len() != ids.len() {
            let message = format!(
                "two entities under entity {held} would have the same ID in the prefab, by chance \
                 of about one in 2^64: give one another ID first"
            );
            return Err(Error::new(codes::ECS_BAD_ID, message));
        }
        let roots = scratch.commit(parsed, Some(ids), None);
        if scratch.get::<crate::Transform>(roots[0]).is_some() {
            let identity = crate::reflect::Reflect::to_value(&crate::Transform::IDENTITY);
            scratch.set_field(roots[0], "Transform", "", &identity)?;
        }
        // A cell gives it to its own roots, and its file leaves it out of them.
        if scratch.get::<crate::Streamed>(roots[0]).is_some() {
            scratch.remove::<crate::Streamed>(roots[0])?;
        }
        let (text, _) = write::save(&scratch, &roots, true)?;
        self.links_text(root, &text)?;
        Ok(text)
    }

    /// Checks that `root` links to a prefab of `text`, as a copy of this world that
    /// [saved](Self::save_prefab) it does.
    ///
    /// Fails like [`Operation::Link`](crate::ecs::Operation::Link).
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn links_text(&self, root: Entity, text: &str) -> Result<()> {
        self.locate(root)?;
        let template = Expanding::default().text_template(self, text)?;
        self.linkable(root, template, "the prefab saved")
    }

    /// The entity IDs of scene `text`, read by syntax only.
    ///
    /// It reads a text that no longer loads, such as after a rebuild removed a field the text
    /// holds.
    ///
    /// Fails with `scene.syntax` for text that isn't a scene's RON, and `ecs.bad_id` for a key that
    /// isn't an ID.
    #[doc(hidden)]
    pub fn scene_ids(text: &str) -> Result<Vec<EntityId>> {
        let _zone = gg_core::zone!();
        read::ids(text)
    }

    /// Scene `text` without what no longer reads, and what that is, for a text that loaded before
    /// the types or the prefabs it names changed.
    ///
    /// Each entity stays, and so does every field that reads as it did.
    ///
    /// - A field goes that its type lacks, or whose value isn't of its type or names an asset not
    ///   loaded or an entity that's gone, as one its prefab no longer gives. One inside a list, a
    ///   tuple or a variant takes the whole of that with it.
    /// - A component goes that isn't registered, or that reads with none of its fields, and a link
    ///   to a prefab that doesn't load.
    /// - A `Parent` goes that makes a ring.
    /// - Another component that still doesn't load goes from the entities that lost a field of it.
    ///   Without any, its type goes from every entity, such as with a new field that has no
    ///   default.
    ///
    /// Fails like [`load_scene`](Self::load_scene) into the world without its entities, for text
    /// that doesn't load even so.
    #[cfg(feature = "dev")]
    #[doc(hidden)]
    pub fn scene_readable(&self, text: &str) -> Result<(String, Vec<Cut>)> {
        let _zone = gg_core::zone!();
        read::readable(&self.emptied(), text)
    }

    /// Spawns scene `text`'s entities under the IDs it gives and returns its roots in ID order.
    ///
    /// It spawns all of them, or none if it's refused. Each parent's children are in ID order.
    ///
    /// - Every component type named must be registered.
    /// - What's opaque, which scenes leave out, comes from
    ///   [`Component::base`](crate::Component::base).
    /// - A texture, model, font or prefab is found by name or file path among those loaded. This
    ///   loads none; `Context::load_scene_file` first loads those a scene names.
    /// - A field not given, such as in a scene saved before its type had it, takes its default.
    /// - An entity with a [`PrefabRoot`](crate::PrefabRoot) is an instance. Its prefab's entities
    ///   spawn under it with IDs mixed from its own. A field an instance's entity isn't given takes
    ///   its prefab's.
    /// - An entity with a [`ModelRoot`] gets its model's nodes spawned under it.
    /// - An exclusive field ([`Component::exclusive`](crate::Component::exclusive)) that its
    ///   entities hold true, such as a primary `Camera`'s, is made false on the world's others.
    ///
    /// Fails, changing nothing, with an error that begins with the line and column where the text
    /// is refused:
    ///
    /// - `scene.syntax` for text that isn't a scene's RON, or enables RON's extensions.
    /// - `reflect.unknown_type` for a component type that isn't registered.
    /// - `ecs.bad_id` for an ID that isn't one.
    /// - `scene.duplicate_id` for an entity given twice, and `reflect.duplicate_component` for an
    ///   entity's component given twice.
    /// - `ecs.id_taken` for an ID a living entity has.
    /// - `scene.unknown_id` for a reference to an entity the scene doesn't give.
    /// - `ecs.parent_cycle` for entities that would be their own ancestors.
    /// - `asset.no_texture`, `asset.no_model`, `asset.no_font` or `asset.no_prefab` for a name or
    ///   path no texture, model, font or prefab loaded has.
    /// - `scene.prefab_cycle` for a prefab that links itself. `scene.prefab_variant` for one whose
    ///   root links another. The error of a prefab's text that fails to load, naming the prefab.
    /// - `scene.prefab_entity` for an instance's entity given a `PrefabRoot` of its own.
    /// - `scene.duplicate_id` also for an entity two instances' prefabs give.
    /// - `reflect.read_only` for a `ModelNode`, because the world keeps it.
    /// - `scene.too_deep` for a value nested more than 64 levels.
    /// - [`World::set_field`]'s errors for a value it refuses, such as `reflect.no_field` for a
    ///   field the type hasn't, and `reflect.missing_field` for a missing field with no default.
    ///
    /// Every error except `scene.syntax` names the entity it's about, and the component and the
    /// path if it's about one.
    pub fn load_scene(&mut self, text: &str) -> Result<Vec<Entity>> {
        let _zone = gg_core::zone!();
        let parsed = read::parse(self, text, false, &mut Expanding::default())?;
        Ok(self.commit(parsed, None, None))
    }

    /// Parses scene `text` like [`load_scene`](Self::load_scene), spawning nothing.
    ///
    /// Call it on any thread, on a [scratch](Self::scratch) world with the types and assets of the
    /// world that will `commit_scene`.
    ///
    /// Fails like `load_scene`, except for taken IDs, which `commit_scene` checks.
    #[doc(hidden)]
    pub fn parse_scene(&self, text: &str) -> Result<Parsed> {
        let _zone = gg_core::zone!();
        let parsed = read::parse(self, text, false, &mut Expanding::default())?;
        Ok(Parsed(parsed))
    }

    /// Spawns `parsed` like [`load_scene`](Self::load_scene) would have, and returns its roots.
    ///
    /// `parsed` is [`parse_scene`](Self::parse_scene)'d in a world of this one's types and assets.
    /// Entities get this world's handles and references between them are retargeted, so the world
    /// is as the load would have left it.
    ///
    /// Fails, spawning nothing, with `ecs.id_taken` for an entity whose ID a living entity has.
    pub(crate) fn commit_scene(&mut self, parsed: Parsed) -> Result<Vec<Entity>> {
        let _zone = gg_core::zone!();
        let Parsed(mut parsed) = parsed;
        if let Some(taken) = parsed
            .entities
            .iter()
            .find(|entity| self.entity(entity.id).is_some())
        {
            let message = format!(
                "entity {} is in the world already, but a scene's entities are new: a load keeps \
                 the IDs it gives",
                taken.id
            );
            return Err(Error::new(codes::ECS_ID_TAKEN, message));
        }
        // In the order the parse predicted the handles in. `commit` spawns them in that order.
        let mut handles: HashMap<Entity, Entity, Keyed> =
            HashMap::with_capacity_and_hasher(parsed.entities.len(), Keyed::default());
        {
            let mut slots = self.next_slots();
            let mut next = || slots.next().expect("there's always another slot");
            for entity in &parsed.entities {
                handles.insert(entity.handle, next());
            }
        }
        for entity in &mut parsed.entities {
            entity.handle = handles[&entity.handle];
        }
        parsed.staging.retarget_all(&mut |held| {
            if let Some(&handle) = handles.get(held) {
                *held = handle;
            }
        });
        Ok(self.commit(parsed, None, None))
    }

    /// The textures, models, fonts and prefabs scene `text` names that no loaded one has.
    ///
    /// Each comes once, in first-named order, then those that the prefabs it names name in turn.
    /// They are what [`load_scene`](Self::load_scene) would refuse it for, and what
    /// `Context::load_scene_file` loads first.
    ///
    /// Fails like `load_scene` into the world without its entities, except for those.
    #[doc(hidden)]
    pub fn scene_assets(&self, text: &str) -> Result<Vec<Asset<String>>> {
        let _zone = gg_core::zone!();
        read::assets(&self.emptied(), text)
    }

    /// The refusals of the names in scene `text`, or in a `prefab`'s, that `refuses` refuses, each
    /// saying where the text gives it, as a load's refusal does.
    ///
    /// A cook checks a package's scenes by it. The cook has none of a game's own types, so a
    /// component the world doesn't know is read past, and each string it holds is a
    /// [`SceneName::Text`]. One that reads as the ID of an entity in the text isn't refused.
    ///
    /// Fails like `load_scene` for text that doesn't read, except for unknown components and what
    /// only an instance's prefab tells.
    #[doc(hidden)]
    pub fn refused_names(
        &self,
        text: &str,
        prefab: bool,
        refuses: &mut dyn FnMut(SceneName<'_>) -> Option<Error>,
    ) -> Result<Vec<Error>> {
        read::refused_names(self, text, prefab, refuses)
    }

    /// Appends every [`Texture`](gg_renderer::Texture), [`Model`](crate::Model) and nested
    /// [`Prefab`](crate::Prefab) referenced transitively by `out.prefabs`.
    ///
    /// Resolves existing handles through [`World::assets`] with a cycle guard. Unloaded or
    /// unparseable prefab texts are skipped.
    #[doc(hidden)]
    pub fn expand_prefab_assets(&self, out: &mut crate::registry::AssetRefs) {
        if out.prefabs.is_empty() {
            return;
        }
        let _zone = gg_core::zone!();
        read::prefab_assets(self, out);
    }

    /// Replaces the world's entities with scene `text`'s, and returns its roots.
    ///
    /// It works like [`load_scene`](Self::load_scene) into the [cleared](Self::clear) world. It
    /// loads all of them, or none if it's refused, leaving the world as it was, serial included.
    /// The world's IDs are no bar, because its entities go. The world is then another world
    /// ([`clear`](Self::clear)) that keeps the [`Resource`](crate::Resource)s.
    ///
    /// Fails like `load_scene`, except for taken IDs.
    pub fn replace_scene(&mut self, text: &str) -> Result<Vec<Entity>> {
        let _zone = gg_core::zone!();
        let mut next = self.emptied();
        let roots = next.load_scene(text)?;
        next.resources = mem::take(&mut self.resources);
        *self = next;
        Ok(roots)
    }

    /// Places the prefab `text`, a scene of one subtree, as an unlinked copy, and returns the
    /// copy's root.
    ///
    /// The copy's root is the last of `parent`'s children, or a root itself. Each of the copy's IDs
    /// is mixed from the prefab's and another drawn for the copy, so that each copy's IDs are its
    /// own. An instance in the copy mixes its IDs from its root's copy's. References between the
    /// prefab's entities are to the copy's. Exclusive fields the copy holds true are made false on
    /// the world's others, like a load does.
    ///
    /// Fails like [`load_scene`](Self::load_scene), except for the IDs the world has, because the
    /// copy doesn't keep them. Also fails with `scene.prefab_roots` for a prefab of more than one
    /// root, or of none, and with `ecs.no_entity` if `parent` isn't alive.
    pub fn place_prefab(&mut self, text: &str, parent: Option<Entity>) -> Result<Entity> {
        let _zone = gg_core::zone!();
        if let Some(parent) = parent {
            self.locate(parent)?;
        }
        let parsed = read::parse(self, text, true, &mut Expanding::default())?;
        if let Some(parent) = parent {
            let parent_depth = self.ancestor_depth(parent.index);
            if parent_depth
                .saturating_add(1)
                .saturating_add(parsed.max_depth)
                > MAX_HIERARCHY_DEPTH
            {
                let parent_name = self.name_of(parent);
                let error = Error::new(
                    codes::ECS_PARENT_TOO_DEEP,
                    format!(
                        "can't place the prefab under entity {parent_name}: the hierarchy would \
                         be deeper than {MAX_HIERARCHY_DEPTH} levels"
                    ),
                );
                return Err(error.with_about(parent_name.about()));
            }
        }
        // Drawn once the prefab is known to be placed, so that a refusal draws nothing.
        let ids = loop {
            let instance = self.stream.draw();
            let mixed = copied_ids(&parsed.entities, &parsed.spawned, instance);
            let free = |ids: &Vec<EntityId>| ids.iter().all(|&id| !self.reserved(id));
            match mixed.filter(free) {
                Some(ids) => break ids,
                None => {
                    tracing::debug!(
                        code = codes::ECS_RESEED.as_str(),
                        instance = %instance,
                        "A prefab's copy would have an ID that's taken"
                    );
                    self.stream.reseed();
                }
            }
        };
        let roots = self.commit(parsed, Some(ids), parent);
        Ok(roots[0])
    }

    /// Spawns `parsed`, which a parse checked, with `ids` (or `entity.id` when `None`), and
    /// returns the roots in ID order.
    ///
    /// Columns move or swap out of `parsed.staging` first so staging drops before entity/table
    /// metadata reserves room.
    fn commit(
        &mut self,
        mut parsed: ParsedScene,
        ids: Option<Vec<EntityId>>,
        parent: Option<Entity>,
    ) -> Vec<Entity> {
        let parent_id = self
            .component::<Parent>()
            .expect("every world has registered `Parent`");
        if let Some(parent_entity) = parent {
            parsed.staging.add_parent_to_roots(
                &self.components,
                parent_id,
                parent_entity,
                &mut parsed.entities,
            );
        }
        let n = parsed.entities.len();
        let mut target_tables = Vec::with_capacity(n);
        let mut table_counts: Vec<usize> = vec![0; self.tables.len()];
        let mut signature = mem::take(&mut self.scratch);
        let mut prev_sig: Vec<ComponentId> = Vec::new();
        let mut prev_table: Option<u32> = None;
        for entity in &parsed.entities {
            signature.clear();
            for &entry_idx in parsed.staging.entity_slice(entity) {
                signature.push(parsed.staging.entries[entry_idx as usize].component);
            }
            let table = if let Some(prev) = prev_table
                && signature == prev_sig
            {
                prev
            } else {
                let table = self.table(&signature);
                prev_sig.clone_from(&signature);
                prev_table = Some(table);
                table
            };
            if table as usize >= table_counts.len() {
                table_counts.resize(table as usize + 1, 0);
            }
            table_counts[table as usize] += 1;
            target_tables.push(table);
        }
        self.scratch = signature;
        drop(prev_sig);

        // Check which `(table, pos)` columns already hold rows `0..count` in exact commit order in
        // an empty target table, so they can swap in O(1) without allocating a second column.
        let mut direct_swap: Vec<Vec<bool>> = table_counts
            .iter()
            .enumerate()
            .map(|(t_idx, &count)| {
                let tbl = &self.tables[t_idx];
                if count == 0 || !tbl.entities().is_empty() {
                    return vec![false; tbl.components().len()];
                }
                tbl.components()
                    .iter()
                    .map(|&comp| parsed.staging.column_len(comp) == count)
                    .collect()
            })
            .collect();
        let mut seen_in_table: Vec<usize> = vec![0; table_counts.len()];
        for (entity, &table) in parsed.entities.iter().zip(&target_tables) {
            let t_idx = table as usize;
            let expected_row = seen_in_table[t_idx];
            seen_in_table[t_idx] = expected_row + 1;
            let swaps = &mut direct_swap[t_idx];
            for (pos, &entry_idx) in parsed.staging.entity_slice(entity).iter().enumerate() {
                if swaps[pos]
                    && parsed.staging.entries[entry_idx as usize].row as usize != expected_row
                {
                    swaps[pos] = false;
                }
            }
        }

        for (t_idx, &count) in table_counts.iter().enumerate() {
            if count == 0 {
                continue;
            }
            for (pos, &swap) in direct_swap[t_idx].iter().enumerate() {
                if swap {
                    let comp = self.tables[t_idx].components()[pos];
                    parsed
                        .staging
                        .swap_column_into_table(comp, &mut self.tables[t_idx], pos);
                } else {
                    self.tables[t_idx].column_raw_mut(pos).reserve_exact(count);
                }
            }
        }
        for (entity, &table) in parsed.entities.iter().zip(&target_tables) {
            let t_idx = table as usize;
            let swaps = &direct_swap[t_idx];
            if swaps.iter().all(|&s| s) {
                continue;
            }
            let start = entity.entries_start as usize;
            let len = entity.entries_len as usize;
            for (pos, &swapped) in swaps.iter().enumerate().take(len) {
                if !swapped {
                    let entry_idx = parsed.staging.entity_entries[start + pos];
                    parsed
                        .staging
                        .move_entry_into_table(entry_idx, &mut self.tables[t_idx], pos);
                }
            }
        }
        drop(parsed.staging);
        drop(parsed.spawned);
        drop(direct_swap);
        drop(seen_in_table);

        self.reserve_slots(n);
        let num_tables = table_counts.len();
        for (table_idx, &count) in table_counts.iter().enumerate() {
            if count > 0 {
                self.tables[table_idx].reserve_meta_exact(count);
            }
        }
        drop(table_counts);

        let handles: Vec<Entity> = parsed.entities.iter().map(|entity| entity.handle).collect();
        self.take_slots_matching(&handles);

        struct TableBatch {
            old_len: usize,
            count: usize,
            sorted: bool,
            first_id: u64,
            last_id: u64,
        }
        let mut batches: Vec<TableBatch> = (0..num_tables)
            .map(|t_idx| TableBatch {
                old_len: self.tables[t_idx].entities().len(),
                count: 0,
                sorted: true,
                first_id: 0,
                last_id: 0,
            })
            .collect();

        let mut children = Vec::new();
        let mut roots = Vec::new();
        let mut custom_ids = ids.map(Vec::into_iter);
        let mut max_slot = 0usize;
        for (entity, table) in parsed.entities.into_iter().zip(target_tables) {
            let up = entity.parent_index();
            let handle = entity.handle;
            let id = custom_ids
                .as_mut()
                .and_then(Iterator::next)
                .unwrap_or(entity.id);
            match (up, parent) {
                (Some(up), _) => children.push((id, handle.index, handles[up].index)),
                (None, Some(parent)) => {
                    children.push((id, handle.index, parent.index));
                    roots.push((id, handle));
                }
                (None, None) => roots.push((id, handle)),
            }
            let given = self.by_id.insert(id, handle);
            assert!(
                given.is_none(),
                "a scene gives ID {id}, which a living entity has"
            );
            let slot = handle.index as usize;
            max_slot = max_slot.max(slot);
            self.entity_ids[slot] = Some(id);
            let t_idx = table as usize;
            let batch = &mut batches[t_idx];
            let row_at = (batch.old_len + batch.count) as u32;
            let raw = id.get();
            if batch.count == 0 {
                batch.first_id = raw;
            } else if raw <= batch.last_id {
                batch.sorted = false;
            }
            batch.last_id = raw;
            batch.count += 1;
            self.tables[t_idx].push_entity_raw(handle);
            self.meta[slot].location = Some(Location { table, row: row_at });
        }
        let tick = self.change_tick.now();
        for (t_idx, batch) in batches.into_iter().enumerate() {
            if batch.count > 0 {
                self.tables[t_idx].finish_bulk_push(
                    batch.old_len,
                    batch.count,
                    batch.sorted,
                    batch.first_id,
                    batch.last_id,
                    tick,
                );
                self.non_empty.set(t_idx);
                self.sync_table_room(t_idx);
                self.note_rows_added(t_idx, batch.count as u64);
            }
        }
        self.lives += n as u64;
        self.version += n as u64;
        if n > 0 {
            self.lived_batch(&handles, max_slot);
            self.note_slot_life_batch(&handles, max_slot);
        }
        children.sort_unstable_by_key(|&(id, ..)| id);
        for (_, child, parent) in children {
            self.append(parent, child);
        }
        if let Some(model_root) = self.component::<ModelRoot>()
            && !self.tables_with(model_root).is_empty()
        {
            for &handle in &handles {
                if self.get::<ModelRoot>(handle).is_some() {
                    self.fit_nodes(handle, None);
                }
            }
        }
        self.exclude_others(&handles);
        roots.sort_unstable_by_key(|&(id, _)| id);
        roots.into_iter().map(|(_, root)| root).collect()
    }
}

/// A scene's entities that [`World::parse_scene`] parsed apart from their world, for
/// `World::commit_scene`.
///
/// The entities are under the handles of the world that parsed them.
#[doc(hidden)]
pub struct Parsed(ParsedScene);

impl Parsed {
    /// Appends every [`Texture`](gg_renderer::Texture), [`Model`](crate::Model) and
    /// [`Prefab`](crate::Prefab) referenced by this parsed scene's staged components.
    #[doc(hidden)]
    pub fn referenced_assets(&self, world: &World, out: &mut crate::registry::AssetRefs) {
        for (component, column) in self.0.staging.iter_columns() {
            let rows = column.len();
            if rows > 0 {
                super::hash::collect_column_assets(world, component, column, 0..rows, out);
            }
        }
    }
}

/// The IDs of the copy of a prefab's `entities`, placed as `instance`.
fn copied_ids(
    entities: &[Loaded],
    spawned: &HashMap<u32, (usize, EntityId)>,
    instance: EntityId,
) -> Option<Vec<EntityId>> {
    fn id_of(
        entities: &[Loaded],
        spawned: &HashMap<u32, (usize, EntityId)>,
        instance: EntityId,
        at: usize,
        ids: &mut [Option<EntityId>],
    ) -> Option<EntityId> {
        if let Some(id) = ids[at] {
            return Some(id);
        }
        let id = match spawned.get(&(at as u32)) {
            None => id::placed(instance, entities[at].id)?,
            Some(&(by, local)) => id::linked(id_of(entities, spawned, instance, by, ids)?, local)?,
        };
        ids[at] = Some(id);
        Some(id)
    }
    let mut ids = vec![None; entities.len()];
    (0..entities.len())
        .map(|at| id_of(entities, spawned, instance, at, &mut ids))
        .collect()
}

/// The ID in a prefab of the entity at `at` among `entities`, as [`World::save_prefab`] gives it.
#[cfg(feature = "dev")]
fn local_id(
    entities: &[Loaded],
    spawned: &HashMap<u32, (usize, EntityId)>,
    root: EntityId,
    at: usize,
) -> Option<EntityId> {
    match spawned.get(&(at as u32)) {
        None => id::unlinked(root, entities[at].id),
        Some(&(by, local)) => id::linked(local_id(entities, spawned, root, by)?, local),
    }
}
