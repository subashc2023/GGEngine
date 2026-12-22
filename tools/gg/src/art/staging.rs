//! A recipe builds in a hidden folder. Publish only the files the stages accounted for.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use gg_api::{Failure, asset::Meta};
use gg_art::recipe::{self, Place, Recipe, Stamp};

use crate::codes;

/// A build's private asset root and the live files it may replace.
pub(super) struct Draft<'a> {
    place: &'a Place,
    name: &'a str,
    previous: Option<Stamp>,
    /// All possible outputs, including optional maps the cooker may omit.
    before: BTreeMap<PathBuf, Option<String>>,
    /// Only the pixel passes may update a preexisting ID file that isn't in the stamp.
    ids: BTreeSet<PathBuf>,
    /// Only the files this build produced, relative to the asset root.
    written: Vec<PathBuf>,
    dir: PathBuf,
    pub assets: PathBuf,
    keep: bool,
}

fn failed(path: &Path, error: io::Error) -> Failure {
    let message = format!("can't publish {}: {error}", path.display());
    Failure::new(gg_art::codes::RECIPE_WRITE, message)
}

fn edited(path: &Path) -> Failure {
    let message = format!(
        "{} changed during the build. Check it before rebuilding",
        path.display()
    );
    Failure::new(codes::ART_EDITED, message)
}

fn prepare(path: &Path) -> Result<(), Failure> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir).map_err(|error| failed(dir, error))?;
    }
    Ok(())
}

impl<'a> Draft<'a> {
    pub fn new(place: &'a Place, name: &'a str, recipe: &Recipe) -> Result<Self, Failure> {
        let previous = Stamp::read(place, name)?;
        let nonce = gg_api::nonce().map_err(|error| failed(&place.assets, error))?;
        let dir = place.assets.join(format!(".gg-art-{}", &nonce[..16]));
        prepare(&dir)?;
        fs::create_dir(&dir).map_err(|error| failed(&dir, error))?;
        let mut draft = Self {
            place,
            name,
            previous,
            before: BTreeMap::new(),
            ids: BTreeSet::new(),
            written: Vec::new(),
            assets: dir.join("new"),
            dir,
            keep: false,
        };
        for path in recipe.writes() {
            draft.watch(Path::new(path))?;
        }
        let exact = recipe.pixel.as_ref().is_some_and(|pixel| pixel.exact);
        if let Some(bake) = &recipe.bake {
            let base = Path::new(&bake.sheet);
            draft.watch(&base.with_added_extension(gg_api::Sheet::EXTENSION))?;
            if bake.fine > 1 {
                draft.watch(&base.with_added_extension(gg_art::draw::FLAT))?;
            }
            for ext in [
                "png",
                "normal.png",
                "surface.png",
                "shadow.png",
                "glow.png",
                "tint.png",
            ] {
                let path = base.with_added_extension(ext);
                draft.watch(&path)?;
                if exact {
                    draft.ids.insert(Meta::path(&path));
                }
            }
        }
        for drawing in &recipe.draw {
            let base = Path::new(&drawing.sheet);
            draft.watch(&base.with_added_extension(gg_api::Sheet::EXTENSION))?;
            let picture = base.with_added_extension("png");
            draft.watch(&picture)?;
            draft.ids.insert(Meta::path(&picture));
        }
        if let Some(pixel) = &recipe.pixel
            && exact
        {
            for path in &pixel.pictures {
                draft.ids.insert(Meta::path(Path::new(path)));
            }
        }
        for path in &draft.ids {
            if draft.before.contains_key(path) {
                let message = format!(
                    "{} is both a declared output and a pixel pass's ID file",
                    path.display()
                );
                return Err(Failure::new(gg_art::codes::RECIPE_BAD, message));
            }
            let before = recipe::hash_if_present(&place.assets.join(path))?;
            draft.before.insert(path.clone(), before);
        }
        // Keep declared read paths working under {assets} when the recipe folder is itself
        // under the asset root. Other source assets are available through {source_assets}.
        let uses = recipe
            .blender
            .iter()
            .flat_map(|stage| &stage.uses)
            .chain(recipe.craft.iter().flat_map(|stage| &stage.uses));
        for file in uses {
            let source = place.folder().join(file);
            if let Ok(path) = source.strip_prefix(&place.assets)
                && !draft.before.contains_key(path)
            {
                let copy = draft.assets.join(path);
                prepare(&copy)?;
                fs::copy(&source, &copy).map_err(|error| failed(&copy, error))?;
            }
        }
        Ok(draft)
    }

    fn watch(&mut self, path: &Path) -> Result<(), Failure> {
        let live = self.place.assets.join(path);
        let before = recipe::hash_if_present(&live)?;
        self.before.insert(path.to_owned(), before);
        prepare(&self.assets.join(path))
    }

    /// Only ID files carry state from the last bake. Pixel passes keep the ID and other settings.
    pub fn seed_ids(&self) -> Result<(), Failure> {
        for path in &self.ids {
            if self.before[path].is_some() {
                let live = self.place.assets.join(path);
                fs::copy(&live, self.assets.join(path)).map_err(|error| failed(&live, error))?;
            }
        }
        Ok(())
    }

    /// Require a new file at every declared output, even when the project already has one.
    pub fn record(&mut self, file: &Path, stage: &str) -> Result<String, Failure> {
        let relative = file
            .strip_prefix(&self.assets)
            .ok()
            .filter(|path| self.before.contains_key(*path));
        let Some(path) = relative else {
            let message = format!(
                "{}'s {stage} returned an unexpected output {}",
                self.name,
                file.display()
            );
            return Err(Failure::new(codes::ART_UNWRITTEN, message));
        };
        let shown = self.place.shown(&self.place.assets.join(path));
        if !file.symlink_metadata().is_ok_and(|meta| meta.is_file()) {
            let message = format!(
                "{}'s {stage} didn't write {shown}, which it lists",
                self.name
            );
            return Err(Failure::new(codes::ART_UNWRITTEN, message));
        }
        if !self.written.iter().any(|written| written == path) {
            self.written.push(path.to_owned());
        }
        Ok(shown)
    }

    /// Serialize publications only. Agents can build simultaneously, including a watcher and a
    /// manual build of the same recipe. The second must still match the files it started from.
    fn lock() -> Result<File, Failure> {
        let path = gg_art::state_dir()?.join("publish.lock");
        prepare(&path)?;
        let lock = File::options()
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|error| failed(&path, error))?;
        lock.lock().map_err(|error| failed(&path, error))?;
        Ok(lock)
    }

    pub fn publish(
        mut self,
        inputs: BTreeMap<String, String>,
        force: bool,
    ) -> Result<Vec<String>, Failure> {
        let mut stamp = Stamp {
            inputs,
            outputs: BTreeMap::new(),
        };
        let mut outputs = Vec::new();
        let mut changes = Vec::new();
        for path in &self.written {
            let new = self.assets.join(path);
            let live = self.place.assets.join(path);
            let shown = self.place.shown(&live);
            let after = recipe::hash(&new)?;
            let before = &self.before[path];
            if before.as_ref() != Some(&after) {
                let recorded = self
                    .previous
                    .as_ref()
                    .and_then(|stamp| stamp.outputs.get(&shown));
                // A first pixel pass can add 'exact' to an existing asset's ID file.
                let id = self.ids.contains(path) && recorded.is_none();
                if !force && !id && before.is_some() && before.as_ref() != recorded {
                    let message = format!(
                        "{shown} differs from the last build or has no stamp. Check it before using --force"
                    );
                    return Err(Failure::new(codes::ART_EDITED, message));
                }
                changes.push(Change {
                    live,
                    new,
                    backup: before.as_ref().map(|_| self.dir.join("old").join(path)),
                    before: before.as_deref(),
                    after: after.clone(),
                });
            }
            stamp.outputs.insert(shown.clone(), after);
            outputs.push(shown);
        }
        // An asset watcher must see a picture's ID as soon as it sees the picture.
        changes.sort_by_key(|change| {
            !change
                .live
                .extension()
                .is_some_and(|ext| ext == Meta::EXTENSION)
        });
        let _lock = Self::lock()?;
        if self.place.build_inputs(self.name)?.1 != stamp.inputs {
            let message = format!(
                "{}'s inputs changed during the build. Run the build again",
                self.name
            );
            return Err(Failure::new(codes::ART_STALE, message));
        }
        let check_stamp = || {
            if Stamp::read(self.place, self.name)? != self.previous {
                return Err(edited(&self.place.stamp(self.name)?));
            }
            Ok(())
        };
        check_stamp()?;
        for path in &self.written {
            let live = self.place.assets.join(path);
            if recipe::hash_if_present(&live)? != self.before[path] {
                return Err(edited(&live));
            }
        }
        for change in &changes {
            change.prepare()?;
        }
        install(&changes, &self.dir, &mut self.keep, || {
            // Another tool can still edit an earlier output while we install a later one.
            for (shown, hash) in &stamp.outputs {
                let path = self.place.project.join(shown);
                if recipe::hash_if_present(&path)?.as_ref() != Some(hash) {
                    return Err(edited(&path));
                }
            }
            check_stamp()?;
            stamp.write(self.place, self.name)
        })?;
        Ok(outputs)
    }
}

impl Drop for Draft<'_> {
    fn drop(&mut self) {
        if !self.keep {
            #[expect(
                clippy::let_underscore_must_use,
                reason = "a failed cleanup leaves only private build files"
            )]
            let _ = fs::remove_dir_all(&self.dir);
        }
    }
}

/// The existing file stays visible while we back it up. Never roll back over a later edit.
struct Change<'a> {
    live: PathBuf,
    new: PathBuf,
    backup: Option<PathBuf>,
    before: Option<&'a str>,
    after: String,
}

impl Change<'_> {
    fn prepare(&self) -> Result<(), Failure> {
        prepare(&self.live)?;
        if let Some(backup) = &self.backup {
            prepare(backup)?;
            fs::copy(&self.live, backup).map_err(|error| failed(&self.live, error))?;
            if Some(recipe::hash(backup)?.as_str()) != self.before {
                return Err(edited(&self.live));
            }
        }
        Ok(())
    }

    fn install(&self) -> Result<(), Failure> {
        if recipe::hash_if_present(&self.live)?.as_deref() != self.before {
            return Err(edited(&self.live));
        }
        fs::rename(&self.new, &self.live).map_err(|error| failed(&self.live, error))
    }

    fn restore(&self) -> Result<(), Failure> {
        if recipe::hash_if_present(&self.live)?.as_ref() != Some(&self.after) {
            return Err(edited(&self.live));
        }
        match &self.backup {
            Some(backup) => fs::rename(backup, &self.live),
            None => fs::remove_file(&self.live),
        }
        .map_err(|error| failed(&self.live, error))
    }
}

/// Roll back exactly the files we installed if a later rename or the stamp's write fails.
fn install(
    changes: &[Change<'_>],
    dir: &Path,
    keep: &mut bool,
    finish: impl FnOnce() -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut installed = 0;
    let written = changes.iter().try_for_each(|change| {
        change.install()?;
        installed += 1;
        Ok(())
    });
    written
        .and_then(|()| finish())
        .map_err(|mut failure: Failure| {
            for change in changes[..installed].iter().rev() {
                if let Err(error) = change.restore() {
                    *keep = true;
                    failure.message.push_str(&format!(
                        ". {}. Backups in {}",
                        error.message,
                        dir.display()
                    ));
                }
            }
            failure
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A failed stamp must undo both replacements and additions. If another writer intervenes,
    /// preserve that edit and leave the old file available beside the build.
    #[test]
    fn a_failed_stamp_rolls_back_multi_file_publication() {
        let dir = std::env::temp_dir().join(format!("gg-publish-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let old = gg_sha256::sha256(b"old");
        let new = gg_sha256::sha256(b"new");
        let color = dir.join("tile.png");
        let normals = dir.join("tile.normal.png");
        let backup = dir.join("old/tile.png");
        let changes = [
            Change {
                live: color.clone(),
                new: dir.join("new-color"),
                backup: Some(backup.clone()),
                before: Some(&old),
                after: new.clone(),
            },
            Change {
                live: normals.clone(),
                new: dir.join("new-normals"),
                backup: None,
                before: None,
                after: new,
            },
        ];
        for concurrent in [false, true] {
            fs::write(&color, "old").unwrap();
            for change in &changes {
                fs::write(&change.new, "new").unwrap();
                change.prepare().unwrap();
            }
            let mut keep = false;
            let error = install(&changes, &dir, &mut keep, || {
                assert_eq!(fs::read(&color).unwrap(), b"new");
                assert_eq!(fs::read(&normals).unwrap(), b"new");
                if concurrent {
                    fs::write(&color, "painted").unwrap();
                }
                Err(failed(
                    &dir.join("tile.stamp"),
                    io::Error::other("disk full"),
                ))
            })
            .unwrap_err();
            assert_eq!(error.code, gg_art::codes::RECIPE_WRITE.as_str());
            assert_eq!(keep, concurrent);
            assert!(!normals.exists());
            if concurrent {
                assert_eq!(fs::read(&color).unwrap(), b"painted");
                assert_eq!(fs::read(&backup).unwrap(), b"old");
                assert!(error.message.contains(dir.to_str().unwrap()));
            } else {
                assert_eq!(fs::read(&color).unwrap(), b"old");
            }
        }
        let _ = fs::remove_dir_all(dir);
    }
}
