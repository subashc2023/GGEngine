//! Prefabs: `.prefab` files under the asset root, each a scene of one subtree. The handle and its
//! root's component are the world's ([`crate::registry`]).
//!
//! A context adds each prefab once. A world spawns a prefab's entities under each entity whose
//! [`PrefabRoot`](crate::PrefabRoot) names it, any number of times. Each such entity is an instance
//! that keeps what differs from the prefab. Development builds read prefabs again as their files
//! change, and every instance takes the change.

#[cfg(feature = "dev")]
use std::ffi::OsStr;
use std::path::Path;
#[cfg(feature = "dev")]
use std::sync::Arc;

use gg_core::{Error, Result};
#[cfg(feature = "dev")]
use gg_diag::About;

use crate::World;
use crate::codes;
use crate::package::Files;
#[cfg(feature = "dev")]
pub(crate) use crate::registry::Prefab;
#[cfg(feature = "dev")]
use crate::{Entity, EntityId};

/// The most bytes a prefab's file may have: a load reads it whole.
const MOST: u64 = 16 << 20;

/// The folder under the asset root for a prefab saved without a path.
#[cfg(feature = "dev")]
const FOLDER: &str = "prefabs";

/// The most characters in a prefab file's stem. With a number, the ID file's name, and the
/// files written through first (this process's ID and a count), a name stays well within the 255
/// every OS takes.
#[cfg(feature = "dev")]
const STEM: usize = 64;

/// What [`Context::save_prefab`](crate::Context::save_prefab) saved: the file's `/`-separated
/// path from the asset root, and the prefab added, named by asset ID.
#[cfg(feature = "dev")]
pub(crate) struct Saved {
    pub(crate) path: String,
    pub(crate) prefab: Prefab,
}

#[cfg(feature = "dev")]
impl crate::Context {
    /// Saves the entity `id` and its descendants as a new prefab, like [`World::save_prefab`]
    /// writes it.
    ///
    /// Linking the entity to it with [`Operation::Link`](crate::ecs::Operation::Link) makes the
    /// entity an instance under its subtree's IDs. While a copy plays, it saves them as the world
    /// as edited has them, where that world has `id`, like a scene save would. The file is new,
    /// written whole or not at all, over nothing.
    ///
    /// - With `path`, the file goes there: absolute or from the asset root, in a folder the asset
    ///   scan reaches, made if missing, ending in `.prefab`.
    /// - Else it goes in `prefabs/` under the root (made if missing). It's named after the
    ///   entity's [`Name`](crate::Name) in at most [`STEM`] lowercase letters, digits and `_`, or
    ///   `prefab` without one. It gets `-2`, `-3`… while that file or its ID file exists.
    ///
    /// Writes the ID file beside it, takes it into the asset database, and adds the prefab by its
    /// ID. The prefab is always a new one, whatever a file there gave before. If the ID file can't
    /// be written, warns `asset.unwritten` and names the prefab by its path.
    ///
    /// Fails, writing nothing, with:
    ///
    /// - `engine.no_root` in a game that names no asset root.
    /// - `ecs.no_entity` for an ID no living entity has.
    /// - what `World::save_prefab` fails with, such as for a subtree that wouldn't link to the
    ///   text. A playing copy's subtree must link to it too: play may have taken an entity or a
    ///   component from it.
    /// - `asset.bad_prefab` for a text of more than 16 MiB, which no load reads.
    /// - `asset.outside_root` for a path outside the root, through a missing folder named `..`, or
    ///   in a folder the asset scan doesn't reach ([`reached`](gg_api::asset::reached)): one
    ///   starting with `.`, a `target` or a top-level `tests`.
    /// - `asset.exists` for a path where a file is, or the ID file a deleted asset left, whose ID
    ///   scenes may name.
    /// - `asset.unwritten` if the file can't be written.
    pub(crate) fn save_prefab(&mut self, id: EntityId, path: Option<&Path>) -> Result<Saved> {
        use gg_api::asset::{AssetId, AssetKind, Meta};

        let _zone = gg_core::zone!();
        let Some(root) = self.project.root.clone() else {
            let message = "the game names no asset root, which App::root or App::project gives it, \
                           to save a prefab under";
            return Err(Error::new(codes::ENGINE_NO_ROOT, message));
        };
        // While a copy plays, this uses its scene as edited, like a scene save writes it, where
        // that world has the entity. Else it uses the copy, whose ticks made the entity.
        let edited = (self.keeper().ok()).map(|keeper| self.kept_world(keeper));
        let world = edited.filter(|world| world.entity(id).is_some());
        let world = world.unwrap_or(self.world());
        let entity = world.entity(id).ok_or_else(|| {
            Error::new(
                gg_world::codes::ECS_NO_ENTITY,
                format!("no living entity has ID {id}"),
            )
            .with_about(About::default().entity(id.get()))
        })?;
        let text = world.save_prefab(entity)?;
        // The link goes to the playing copy before the scene as edited, so it must apply there too.
        if !std::ptr::eq(world, self.world()) {
            let playing = self.world().entity(id).unwrap_or(Entity::DEAD);
            self.world().links_text(playing, &text).map_err(|error| {
                let message = format!(
                    "play has changed what a prefab of entity {id} would hold, so stop the game \
                     to save it: {error}"
                );
                error.with_message(message)
            })?;
        }
        if text.len() as u64 > MOST {
            let message = format!(
                "entity {id} and its descendants make a prefab's text of {} bytes, and a prefab's \
                 file is at most 16 MiB, as a load reads it whole",
                text.len()
            );
            return Err(Error::new(codes::ASSET_BAD_PREFAB, message));
        }
        let stem = match world.get::<crate::Name>(entity) {
            Some(name) => file_stem(&name.0),
            None => "prefab".to_owned(),
        };
        let outside = |given: &Path, why: &str| {
            let message = format!(
                "can't save a prefab at {}, {why}: a prefab goes in a folder under the asset root, \
                 {}",
                given.display(),
                root.display()
            );
            Error::new(codes::ASSET_OUTSIDE_ROOT, message)
        };
        let unwritten = |file: &Path, error: std::io::Error| {
            let message = format!("can't write the prefab {}", file.display());
            Error::new(codes::ASSET_UNWRITTEN, message).with_source(error)
        };
        let base = std::fs::canonicalize(&root).map_err(|e| unwritten(&root, e))?;
        // The folder it goes in, under the root. That's the nearest folder there as the disk
        // resolves it, then the folders a save makes, which no `..` names.
        let folder = |given: &Path| -> Result<std::path::PathBuf> {
            let (mut there, mut missing) = (given.parent().unwrap_or(&root), Vec::new());
            let found = loop {
                if let Ok(found) = std::fs::canonicalize(there) {
                    break found;
                }
                match (there.parent(), there.file_name()) {
                    (Some(parent), Some(name)) => {
                        missing.push(name);
                        there = parent;
                    }
                    _ => return Err(outside(given, "whose folders can't be made")),
                }
            };
            if !found.starts_with(&base) {
                return Err(outside(given, "which is outside it"));
            }
            Ok(missing
                .into_iter()
                .rev()
                .fold(found, |dir, name| dir.join(name)))
        };
        // The path from the root of file `name` in `dir` (from `folder`, for `given`). The asset
        // scan must reach it, so the next run finds the prefab by ID and a package holds it.
        let scanned = |dir: &Path, name: &OsStr, given: &Path| -> Result<Arc<str>> {
            let within = dir.strip_prefix(&base).expect("checked under the root");
            let path = crate::assets::name_of(None, &within.join(name));
            if !gg_api::asset::reached(&base, &path) {
                let why = "which the asset scan skips, as hidden or built, so that no run would \
                           find it nor a package hold it";
                return Err(outside(given, why));
            }
            Ok(path)
        };
        // Whether `file`'s ID file is there, perhaps left by a deleted asset. Scenes may name it.
        let id_file = |file: &Path| std::fs::symlink_metadata(Meta::path(file)).is_ok();
        let (file, path) = match path {
            Some(given) => {
                let given = root.join(given);
                let name = given
                    .file_name()
                    .ok_or_else(|| outside(&given, "naming no file"))?;
                let dir = folder(&given)?;
                let path = scanned(&dir, name, &given)?;
                let file = dir.join(name);
                if id_file(&file) {
                    let message = format!(
                        "{}.meta, the ID file an asset deleted from there left, is there, and \
                         scenes may name its ID: delete it first, or save the prefab elsewhere",
                        given.display()
                    );
                    return Err(Error::new(codes::ASSET_EXISTS, message));
                }
                std::fs::create_dir_all(&dir).map_err(|e| unwritten(&dir, e))?;
                // Named as given, because the folder's canonical path may be one Windows spells
                // `\\?\`.
                match crate::dirs::create(&file, text.as_bytes()) {
                    Ok(()) => (file, path),
                    Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                        let message = format!(
                            "{} is there already, and a prefab is saved as a new file, writing \
                             over none",
                            given.display()
                        );
                        return Err(Error::new(codes::ASSET_EXISTS, message));
                    }
                    Err(error) => return Err(unwritten(&given, error)),
                }
            }
            None => {
                let dir = root.join(FOLDER);
                std::fs::create_dir_all(&dir).map_err(|e| unwritten(&dir, e))?;
                let dir = folder(&dir.join(&stem))?;
                let mut count = 1;
                loop {
                    let name = match count {
                        1 => format!("{stem}.prefab"),
                        n => format!("{stem}-{n}.prefab"),
                    };
                    let given = root.join(FOLDER).join(&name);
                    let path = scanned(&dir, OsStr::new(&name), &given)?;
                    let file = dir.join(&name);
                    if id_file(&file) {
                        count += 1;
                        continue;
                    }
                    match crate::dirs::create(&file, text.as_bytes()) {
                        Ok(()) => break (file, path),
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            count += 1;
                        }
                        Err(error) => return Err(unwritten(&given, error)),
                    }
                }
            }
        };
        let catalog = self.catalog();
        let drawn = loop {
            let drawn = AssetId::draw();
            if catalog.path(drawn).is_none() {
                break drawn;
            }
        };
        let meta = Meta::path(&file);
        let written = match crate::dirs::create(&meta, Meta::new(drawn).text().as_bytes()) {
            Ok(()) => {
                tracing::info!(
                    code = codes::ASSET_ID_WRITTEN.as_str(),
                    path = &*path,
                    id = %drawn,
                    "Gave {path} the ID {drawn}, in its ID file {path}.meta, to commit with it"
                );
                Ok(drawn)
            }
            // Written first by the scan, which took the file for an asset without one.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => Meta::read(&meta)
                .map(|meta| meta.id)
                .map_err(|f| f.to_string()),
            Err(error) => Err(error.to_string()),
        };
        let name = match written {
            Ok(id) => {
                self.bind_asset(Arc::clone(&path), AssetKind::Prefab, id);
                id.to_string()
            }
            Err(error) => {
                tracing::warn!(
                    code = codes::ASSET_UNWRITTEN.as_str(),
                    path = &*path,
                    error,
                    "Can't write {path}.meta: {error}; the prefab is named by its path"
                );
                path.to_string()
            }
        };
        let prefab = self.add_saved_prefab(&path, &name, text);
        tracing::info!(path = &*path, entity = %id, "Saved {path} as a prefab");
        Ok(Saved {
            path: path.to_string(),
            prefab,
        })
    }
}

/// A file stem from an entity's `name` that every OS takes.
///
/// It keeps the name's ASCII letters, lowered, and digits. Each run of anything else becomes one
/// `_`, with none at either end. It's cut to [`STEM`] characters. It's `prefab` for none. A name
/// Windows keeps for a device, such as `con`, gets `_` after it.
#[cfg(feature = "dev")]
fn file_stem(name: &str) -> String {
    let mut stem = String::new();
    for c in name.chars() {
        // ASCII only: a byte a character.
        if stem.len() == STEM {
            break;
        }
        if c.is_ascii_alphanumeric() {
            stem.push(c.to_ascii_lowercase());
        } else if !stem.is_empty() && !stem.ends_with('_') {
            stem.push('_');
        }
    }
    let stem = stem.trim_end_matches('_');
    let device = |stem: &str| {
        let numbered = |prefix: &str| {
            let digit = stem.strip_prefix(prefix);
            digit.is_some_and(|d| d.len() == 1 && d.as_bytes()[0].is_ascii_digit())
        };
        ["con", "prn", "aux", "nul"].contains(&stem) || numbered("com") || numbered("lpt")
    };
    match stem {
        "" => "prefab".to_owned(),
        _ if device(stem) => format!("{stem}_"),
        _ => stem.to_owned(),
    }
}

/// The whole text of prefab `name`'s file at `path`, from `files` (the disk or the package).
///
/// Fails with `asset.bad_prefab` if it can't be read, isn't a regular file, is more than 16 MiB,
/// isn't UTF-8, or isn't a scene's RON, as far as syntax and entity IDs go.
pub(crate) fn read(name: &str, path: &Path, files: &Files) -> Result<String> {
    let _zone = gg_core::zone!();
    let error = |why: String| {
        let message = format!("can't read prefab {name:?} from {}: {why}", path.display());
        Error::new(codes::ASSET_BAD_PREFAB, message)
    };
    let bytes = files
        .read(path, MOST + 1)
        .map_err(|e| error(e.to_string()))?;
    if bytes.len() as u64 > MOST {
        return Err(error("it's more than 16 MiB".to_owned()));
    }
    let text = String::from_utf8(bytes).map_err(|e| error(e.to_string()))?;
    World::scene_ids(&text).map_err(|e| error(format!("{e:#}")))?;
    Ok(text)
}

#[cfg(all(test, feature = "dev"))]
mod tests {
    use std::fs;

    use gg_api::asset::Meta;

    use super::*;
    use crate::dirs::tests::Scratch;
    use crate::ecs::{Log, Operation};
    use crate::scene_files::tests as scenes;
    use crate::{Context, Name};

    /// A prefab saved without a path is named after its entity, in characters and a length every
    /// OS takes.
    #[test]
    fn a_saved_prefabs_file_is_named_after_its_entity() {
        for (name, stem) in [
            ("Big Lamp", "big_lamp"),
            ("  ..Lamp--Post 2!", "lamp_post_2"),
            ("Ünï", "n"),
            ("", "prefab"),
            ("***", "prefab"),
            ("CON", "con_"),
            ("com1", "com1_"),
            ("com10", "com10"),
        ] {
            assert_eq!(file_stem(name), stem, "{name:?}");
        }
        let cut = format!("{}lamp", "lamp_".repeat(12));
        assert_eq!(file_stem(&"Lamp ".repeat(60)), cut);
        let long = format!("{} b", "a".repeat(STEM - 1));
        assert_eq!(file_stem(&long), "a".repeat(STEM - 1), "no `_` at its end");
    }

    fn id(n: u64) -> EntityId {
        EntityId::new(n).expect("not zero")
    }

    /// The game of a project in `dir`, its asset root, whose start scene is `Lamp` (ID a01) with
    /// its bulb (a02) under it.
    fn lamp(dir: &Path) -> Context {
        scenes::project(dir, 0);
        let main = "(entities: {\"0000000000000a01\": (Name: (\"Lamp\")), \"0000000000000a02\": \
                    (Name: (\"bulb\"), Parent: (\"0000000000000a01\"))})\n";
        scenes::save(&dir.join("scenes").join("main.ron"), main, 0);
        scenes::started(dir)
    }

    fn refused(saved: Result<Saved>) -> String {
        saved.err().expect("refused").code().to_string()
    }

    /// A prefab saved where an earlier one was (file and ID file since deleted) is a new prefab
    /// with a new ID and the text written. Its path names it from then on, and its entity links
    /// to it.
    #[test]
    fn a_prefab_saved_where_one_was_deleted_is_a_new_one() {
        let dir = Scratch::new("prefab-saved-again");
        let mut cx = lamp(&dir.0);
        let root = id(0xa01);
        let first = cx.save_prefab(root, None).expect("saved");
        let file = dir.0.join("prefabs").join("lamp.prefab");
        let meta = Meta::path(&file);
        let was = Meta::read(&meta).expect("its ID").id;
        fs::remove_file(&file).expect("deleted");
        fs::remove_file(&meta).expect("deleted");
        let world = cx.world_mut();
        let bulb = world.entity(id(0xa02)).expect("alive");
        world.despawn(bulb).expect("code may");
        let again = cx.save_prefab(root, None).expect("saved again");
        assert_eq!(again.path, "prefabs/lamp.prefab");
        assert_ne!(again.prefab, first.prefab, "a new prefab");
        let now = Meta::read(&meta).expect("its ID").id;
        assert_ne!(now, was);
        assert_eq!(cx.catalog().path(was), None);
        assert_eq!(cx.catalog().path(now), Some(again.path.as_str()));
        let assets = cx.world().assets();
        assert_eq!(assets.prefab_name(again.prefab), now.to_string());
        let text = fs::read_to_string(&file).expect("written");
        let held = assets.prefab_text(again.prefab).map(|text| &**text);
        assert_eq!(held, Some(&*text), "as written");
        assert_eq!(assets.prefab(&again.path), Some(again.prefab));
        let link = Operation::Link {
            entity: root,
            prefab: again.prefab,
        };
        Log::default().apply(cx.world_mut(), link).expect("linked");
        let world = cx.world();
        let saved = world.save_scene(&[world.entity(root).expect("alive")]);
        let saved = saved.expect("saved");
        assert!(
            saved.contains(&format!("PrefabRoot: (\"{now}\")")),
            "{saved}"
        );
    }

    /// A save makes missing folders only where the next run can find the prefab by ID.
    #[test]
    fn a_prefab_is_saved_only_where_the_asset_scan_reaches() {
        let dir = Scratch::new("prefab-unscanned");
        let mut cx = lamp(&dir.0);
        let root = id(0xa01);
        for folder in ["tests", ".hidden", "sub/target"] {
            fs::create_dir_all(dir.0.join(folder)).expect("a folder");
        }
        for path in [
            "new/../../x.prefab",
            "made/.hidden/x.prefab",
            "tests/x0.prefab",
            ".hidden/x1.prefab",
            "sub/target/x2.prefab",
            ".x3.prefab",
        ] {
            let saved = cx.save_prefab(root, Some(Path::new(path)));
            assert_eq!(refused(saved), "asset.outside_root", "{path}");
            let file = dir.0.join(path);
            assert!(!file.exists() && !Meta::path(&file).exists(), "{path}");
        }
        for folder in ["new", "made"] {
            assert!(!dir.0.join(folder).exists(), "{folder} made");
        }
        // Only the top-level tests folder is skipped.
        let paths = ["deep/tests/x.prefab", "sub/x.prefab"];
        for path in paths {
            let saved = cx.save_prefab(root, Some(Path::new(path))).expect("saved");
            assert_eq!(saved.path, path);
        }
        let scan = gg_api::asset::scan(&dir.0);
        scan.assert_committed();
        assert_eq!(scan.assets.len(), paths.len());
        for (asset, path) in scan.assets.into_iter().zip(paths) {
            assert_eq!(asset.path, path);
            let id = asset.meta.expect("ID file").expect("valid").id;
            assert_eq!(cx.catalog().path(id), Some(path));
        }
    }

    /// A prefab whose text no load would read is refused before writing.
    #[test]
    fn a_prefab_too_big_to_load_is_refused() {
        let dir = Scratch::new("prefab-too-big");
        let mut cx = lamp(&dir.0);
        let world = cx.world_mut();
        let bulb = world.entity(id(0xa02)).expect("alive");
        let name = Name("b".repeat(MOST as usize));
        world.insert(bulb, name).expect("code may");
        let saved = cx.save_prefab(id(0xa01), None);
        assert_eq!(refused(saved), "asset.bad_prefab");
        assert!(!dir.0.join("prefabs").exists(), "nothing written");
    }

    /// Either the prefab or its ID file keeps the name taken.
    ///
    /// A save without a path is numbered past it. A save at its path is refused.
    #[test]
    fn a_left_id_file_keeps_its_name_taken() {
        let dir = Scratch::new("prefab-left-id");
        let mut cx = lamp(&dir.0);
        let root = id(0xa01);
        cx.save_prefab(root, None).expect("saved");
        let file = dir.0.join("prefabs").join("lamp.prefab");
        let meta = Meta::path(&file);
        let was = Meta::read(&meta).expect("its ID").id;
        fs::remove_file(&file).expect("deleted, its ID file left");
        let at = Some(Path::new("prefabs/lamp.prefab"));
        assert_eq!(refused(cx.save_prefab(root, at)), "asset.exists");
        assert!(!file.exists(), "nothing written");
        let again = cx.save_prefab(root, None).expect("saved");
        assert_eq!(again.path, "prefabs/lamp-2.prefab");
        let busy = dir.0.join(again.path);
        fs::remove_file(Meta::path(&busy)).expect("only the prefab left");
        fs::write(&busy, "kept").expect("edited");
        assert_eq!(refused(cx.save_prefab(root, Some(&busy))), "asset.exists");
        let third = cx.save_prefab(root, None).expect("saved");
        assert_eq!(third.path, "prefabs/lamp-3.prefab");
        assert_eq!(fs::read_to_string(&busy).expect("left"), "kept");
        assert!(!Meta::path(&busy).exists());
        assert_eq!(Meta::read(&meta).expect("left").id, was);
    }
}
