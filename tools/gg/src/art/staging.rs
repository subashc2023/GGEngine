//! A recipe builds in a hidden folder. Publish only the files the stages accounted for.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use gg_api::asset::{AssetId, AssetKind, Meta, reached};
use gg_api::{Failure, Sheet};
use gg_art::pixel::Picture;
use gg_art::recipe::{self, Place, Recipe, Stamp};
use gg_art::trim;

use crate::codes;

/// A build's private asset root and the live files it may replace.
pub(super) struct Draft<'a> {
    place: &'a Place,
    name: &'a str,
    recipe: &'a Recipe,
    previous: Option<Stamp>,
    /// What the stamps of deleted recipes hold: a renamed recipe takes over its files.
    left: BTreeMap<String, String>,
    /// All possible outputs, including optional maps the cooker may omit.
    before: BTreeMap<PathBuf, Option<String>>,
    /// The outputs' ID files. A build may update one that isn't in the stamp, as it keeps what's in it.
    ids: BTreeSet<PathBuf>,
    /// Only the files this build produced, relative to the asset root.
    written: Vec<PathBuf>,
    dir: PathBuf,
    pub assets: PathBuf,
    keep: bool,
}

/// What a publication did.
#[derive(Debug, Default)]
pub(super) struct Published {
    pub outputs: Vec<String>,
    /// Files of the last build that this one doesn't write, removed.
    pub removed: Vec<String>,
    /// Those that were edited since, and so are left.
    pub kept: Vec<String>,
    /// Those whose asset ID went to a file of this build: its name before, then now.
    pub renamed: BTreeMap<String, String>,
    /// Whether another build published the same first, so this one changed nothing.
    pub already: bool,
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
    pub fn new(place: &'a Place, name: &'a str, recipe: &'a Recipe) -> Result<Self, Failure> {
        let previous = Stamp::read(place, name)?;
        let mut left = BTreeMap::new();
        for gone in place.orphans()? {
            left.extend(Stamp::read(place, &gone)?.unwrap_or_default().outputs);
        }
        let nonce = gg_api::nonce().map_err(|error| failed(&place.assets, error))?;
        let dir = place.assets.join(format!(".gg-art-{}", &nonce[..16]));
        prepare(&dir)?;
        fs::create_dir(&dir).map_err(|error| failed(&dir, error))?;
        let mut draft = Self {
            place,
            name,
            recipe,
            previous,
            left,
            before: BTreeMap::new(),
            ids: BTreeSet::new(),
            written: Vec::new(),
            assets: dir.join("new"),
            dir,
            keep: false,
        };
        for path in recipe.outputs() {
            draft.watch(&path)?;
            if AssetKind::of(&path).is_some() {
                draft.ids.insert(Meta::path(&path));
            }
        }
        for path in &draft.ids {
            if draft.before.contains_key(path) {
                let message = format!(
                    "{} is both a declared output and another's ID file",
                    path.display()
                );
                return Err(Failure::new(gg_art::codes::RECIPE_BAD, message));
            }
            let live = place.assets.join(path);
            let before = recipe::hash_if_present(&live)?;
            // Only ID files carry state from the last build: the ID and the other settings.
            if before.is_some() {
                fs::copy(&live, draft.assets.join(path)).map_err(|error| failed(&live, error))?;
            }
            draft.before.insert(path.clone(), before);
        }
        // Keep declared read paths working under {assets} when the recipe folder is itself
        // under the asset root. Other source assets are available through {source_assets}.
        let uses = recipe.craft.iter().flat_map(|stage| &stage.uses);
        for file in uses {
            let source = place.folder().join(file);
            if let Ok(path) = source.strip_prefix(&place.assets)
                && !draft.before.contains_key(path)
            {
                let copy = draft.assets.join(path);
                prepare(&copy)?;
                // A step knows no sheets, so it reads a trimmed one's picture whole.
                match trim::trimmed(&source)?.is_some() {
                    true => Picture::read(&source)?.write(&copy)?,
                    false => _ = fs::copy(&source, &copy).map_err(|error| failed(&copy, error))?,
                }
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

    /// Gives each asset written that has none an ID file with a fresh ID, so that the ID is
    /// committed with the asset rather than drawn by whichever run finds it first.
    fn identify(&mut self) -> Result<(), Failure> {
        for path in self.written.clone() {
            // A bake that only poses a drawing is no asset, in a hidden folder beside its recipe.
            let named = path.to_string_lossy().replace('\\', "/");
            if AssetKind::of(&path).is_none() || !reached(&self.place.assets, &named) {
                continue;
            }
            let id = Meta::path(&self.assets.join(&path));
            if !id.is_file() {
                let text = Meta::new(AssetId::draw()).text();
                fs::write(&id, text).map_err(|error| failed(&id, error))?;
            }
            self.record(&id, "build")?;
        }
        Ok(())
    }

    /// Replaces the live files with the build's, removes those of the last build that this one doesn't
    /// write, and writes `stamp`, which holds the build's inputs and what it found.
    ///
    /// # Errors
    ///
    /// - `art.stale`: an input changed since the build read it.
    /// - `art.edited`: an output differs from the last build and it isn't `force`d, or an output or
    ///   the stamp changed during the build.
    /// - As [`Gone::of`] fails.
    pub fn publish(mut self, mut stamp: Stamp, force: bool) -> Result<Published, Failure> {
        self.identify()?;
        let _lock = Self::lock()?;
        let changed = stamp.changed(self.place, self.name, self.recipe);
        if !changed.is_empty() {
            let message = format!(
                "{}'s inputs changed during the build ({}). Run the build again",
                self.name,
                changed.join(", ")
            );
            return Err(Failure::new(codes::ART_STALE, message));
        }
        if let Some(theirs) = Stamp::read(self.place, self.name)?
            && self.previous.as_ref() != Some(&theirs)
            && theirs.inputs == stamp.inputs
            && self.holds(&theirs)?
        {
            return Ok(Published {
                outputs: theirs.outputs.into_keys().collect(),
                already: true,
                ..Published::default()
            });
        }
        self.check_stamp()?;
        let shown = |path: &Path| self.place.output(path);
        let writes: BTreeSet<String> = self.written.iter().map(|path| shown(path)).collect();
        let outputs = self.previous.as_ref().map(|stamp| &stamp.outputs);
        let gone = match outputs {
            Some(outputs) => Gone::of(self.place, self.name, outputs, &writes)?,
            None => Gone::default(),
        };
        let mut done = Published {
            renamed: self.rename(&gone)?,
            kept: gone.kept,
            ..Published::default()
        };
        let stamps = || {
            let own = self.previous.iter().map(|stamp| &stamp.outputs);
            own.chain([&self.left])
        };
        let held = |shown: &String| stamps().find_map(|its| its.get(shown));
        // Files that this build names anew and a disk that ignores case has by their last name.
        let fresh = writes.iter().filter(|now| held(now).is_none());
        let respelled: BTreeMap<&String, &String> = fresh
            .filter_map(|now| {
                Some((
                    now,
                    self.place.alias(now, stamps().flat_map(|its| its.keys()))?,
                ))
            })
            .collect();
        let id = format!(".{}", Meta::EXTENSION);
        for (now, was) in &respelled {
            if let (Some(now), Some(was)) = (now.strip_suffix(&id), was.strip_suffix(&id)) {
                done.renamed.insert(was.to_owned(), now.to_owned());
            }
        }
        let mut changes = Vec::new();
        for path in &self.written {
            let new = self.assets.join(path);
            let live = self.place.assets.join(path);
            let shown = shown(path);
            let after = recipe::hash(&new)?;
            let before = &self.before[path];
            let now = recipe::hash_if_present(&live)?;
            if now.as_ref() != Some(&after) {
                if now != *before {
                    return Err(edited(&live));
                }
                let recorded = held(&shown).or_else(|| held(respelled.get(&shown)?));
                let id = self.ids.contains(path) && recorded.is_none();
                if !force && !id && before.is_some() && before.as_ref() != recorded {
                    let message = format!(
                        "{shown} differs from the last build or has no stamp. Check it before using --force"
                    );
                    return Err(Failure::new(codes::ART_EDITED, message));
                }
                changes.push(Change {
                    live,
                    new: Some((new, after.clone())),
                    backup: before.as_ref().map(|_| self.dir.join("old").join(path)),
                    before: before.clone(),
                });
            }
            stamp.outputs.insert(shown.clone(), after);
            done.outputs.push(shown);
        }
        // An asset watcher must see a picture's ID and description as soon as it sees the picture.
        changes.sort_by_key(|change| {
            let is = |extension| change.live.extension().is_some_and(|ext| ext == extension);
            !(is(Meta::EXTENSION) || is(gg_api::Sheet::EXTENSION))
        });
        // And never one ID on two files.
        changes.splice(
            0..0,
            removals(self.place, gone.removed, &self.dir, &mut done.removed),
        );
        for change in &changes {
            change.prepare()?;
        }
        let mut keep = false;
        let installed = install(&changes, &self.dir, &mut keep, || {
            // From the last, as a picture's ID file and description come after it by name.
            for shown in writes.iter().rev() {
                let file = self.place.file(shown);
                recipe::respell(&file).map_err(|error| failed(&file, error))?;
            }
            // Another tool can still edit an earlier output while we install a later one.
            for (shown, hash) in &stamp.outputs {
                let path = self.place.project.join(shown);
                if recipe::hash_if_present(&path)?.as_ref() != Some(hash) {
                    return Err(edited(&path));
                }
            }
            self.check_stamp()?;
            stamp.write(self.place, self.name)
        });
        self.keep = keep;
        installed?;
        Ok(done)
    }

    fn check_stamp(&self) -> Result<(), Failure> {
        if Stamp::read(self.place, self.name)? != self.previous {
            return Err(edited(&self.place.stamp(self.name)?));
        }
        Ok(())
    }

    /// Whether the outputs of `stamp` are all there as it holds them.
    fn holds(&self, stamp: &Stamp) -> Result<bool, Failure> {
        for (shown, hash) in &stamp.outputs {
            if self.place.now(shown)?.as_ref() != Some(hash) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Gives the IDs of the files that are `gone` to the new files they were renamed to, so that
    /// scenes still find them. Returns each one's name before, then now.
    ///
    /// A sheet that holds the same picture as one that's gone is that one. So is the one sheet that's
    /// new where one is gone.
    fn rename(&self, gone: &Gone) -> Result<BTreeMap<String, String>, Failure> {
        let shown = |path: &Path| self.place.output(path);
        let mut fresh = Vec::new();
        for path in &self.written {
            let id = Meta::path(path);
            if self.before.get(&id).is_some_and(Option::is_none) && self.before[path].is_none() {
                fresh.push((shown(path), recipe::hash(&self.assets.join(path))?));
            }
        }
        let mut old = sheets(gone.ided.iter());
        let mut new = sheets(fresh.iter().map(|(shown, hash)| (shown, hash)));
        let mut pairs = Vec::new();
        for base in old.keys().cloned().collect::<Vec<_>>() {
            let same = |its: &Files<'_>| {
                its.iter()
                    .any(|(part, hash)| old[&base].get(part) == Some(hash))
            };
            if let Some(to) = new
                .iter()
                .find(|(_, its)| same(its))
                .map(|(to, _)| to.clone())
            {
                pairs.extend(
                    old.remove(&base)
                        .zip(new.remove(&to))
                        .map(|its| (base, to, its)),
                );
            }
        }
        if old.len() == 1 && new.len() == 1 {
            let last = old.pop_first().zip(new.pop_first());
            pairs.extend(last.map(|((from, its), (to, ours))| (from, to, (its, ours))));
        }
        let mut renamed = BTreeMap::new();
        for (from, to, (its, ours)) in pairs {
            for part in its.keys().filter(|part| ours.contains_key(*part)) {
                let [from, to] = [&from, &to].map(|base| format!("{base}{part}"));
                let live = Meta::path(&self.place.file(&to));
                let staged = self
                    .assets
                    .join(live.strip_prefix(&self.place.assets).unwrap_or(&live));
                // One that doesn't read has no ID to keep.
                let Ok(before) = Meta::read(&Meta::path(&self.place.file(&from))) else {
                    continue;
                };
                let exact = before.exact || Meta::read(&staged)?.exact;
                let text = Meta { exact, ..before }.text();
                fs::write(&staged, text).map_err(|error| failed(&staged, error))?;
                renamed.insert(from, to);
            }
        }
        Ok(renamed)
    }
}

/// The files of a sheet or a picture by which each is, as `.normal.png`, with their hashes.
type Files<'a> = BTreeMap<&'a str, &'a String>;

/// `files`, by their names from the project and with their hashes, as the sheets and pictures they're of.
fn sheets<'a>(
    files: impl Iterator<Item = (&'a String, &'a String)>,
) -> BTreeMap<String, Files<'a>> {
    let mut sheets: BTreeMap<String, Files<'a>> = BTreeMap::new();
    for (shown, hash) in files {
        let (base, part) = parted(shown);
        sheets
            .entry(base.to_owned())
            .or_default()
            .insert(part, hash);
    }
    sheets
}

/// An output's sheet or picture, and which file of it this is, as `.normal.png`.
fn parted(shown: &str) -> (&str, &str) {
    let maps = Sheet::MAPS.map(|map| format!(".{map}.png"));
    let flat = format!(".{}", gg_art::draw::FLAT);
    let part = (maps.iter().chain([&flat])).find(|part| shown.ends_with(*part));
    let at = match part {
        Some(part) => shown.len() - part.len(),
        None => shown.rfind('.').unwrap_or(shown.len()),
    };
    shown.split_at(at)
}

/// The files of a last build that a recipe no longer writes.
#[derive(Default)]
struct Gone {
    /// Those to remove as that build left them, with their ID files, and each one's hash.
    removed: BTreeMap<String, String>,
    /// The assets whose ID files are among them, with their hashes as that build left them. A file that
    /// someone deleted still has its ID.
    ided: BTreeMap<String, String>,
    /// Those that were edited since.
    kept: Vec<String>,
}

impl Gone {
    /// Those of `outputs`, which recipe `name` wrote, that are neither in `writes` nor another
    /// recipe's, by whatever name.
    ///
    /// # Errors
    ///
    /// - `recipe.bad`, `recipe.read`: there are some to remove, and a recipe that doesn't read may write
    ///   them. Removing one would lose its asset ID.
    /// - As [`Place::others`] fails.
    fn of(
        place: &Place,
        name: &str,
        outputs: &BTreeMap<String, String>,
        writes: &BTreeSet<String>,
    ) -> Result<Self, Failure> {
        let mut gone = Self::default();
        let id = format!(".{}", Meta::EXTENSION);
        let left = (outputs.iter())
            .filter(|(shown, _)| !writes.contains(*shown) && !shown.ends_with(&id))
            .filter(|(shown, _)| place.alias(shown, writes).is_none())
            .collect::<Vec<_>>();
        if left.is_empty() {
            return Ok(gone);
        }
        let others = place.others(name)?;
        for (shown, was) in left
            .into_iter()
            .filter(|(shown, _)| !others.write(place, shown))
        {
            let now = place.now(shown)?;
            if now.as_ref().is_some_and(|hash| hash != was) {
                gone.kept.push(shown.clone());
                continue;
            }
            // An edit to an asset's ID file protects the asset too, even if the ID is new.
            if AssetKind::of(Path::new(shown)).is_some() {
                let id = format!("{shown}{id}");
                let written = writes.contains(&id)
                    || place.alias(&id, writes).is_some()
                    || others.write(place, &id);
                // With the asset gone, only its ID file tells that it goes on by another case.
                if written && now.is_none() {
                    continue;
                }
                let hash = place.now(&id)?;
                if hash.as_ref() != outputs.get(&id) || written {
                    if now.is_some() {
                        gone.kept.push(shown.clone());
                    }
                    if hash.is_some() {
                        gone.kept.push(id);
                    }
                    continue;
                }
                if let Some(hash) = hash {
                    gone.removed.insert(id, hash);
                    gone.ided.insert(shown.clone(), was.clone());
                }
            }
            if let Some(now) = now {
                gone.removed.insert(shown.clone(), now);
            }
        }
        if let Some(unread) = others.unread.filter(|_| !gone.removed.is_empty()) {
            let files: Vec<_> = gone.removed.into_keys().collect();
            let message = format!(
                "{name} no longer writes {}, which a recipe that doesn't read may write now. Fix that \
                 one, then build {name} again: {}",
                files.join(", "),
                unread.message
            );
            return Err(Failure::new(unread.code, message));
        }
        Ok(gone)
    }
}

/// The changes that remove `files`, listed in `removed`, each backed up under `dir`.
fn removals(
    place: &Place,
    files: BTreeMap<String, String>,
    dir: &Path,
    removed: &mut Vec<String>,
) -> Vec<Change> {
    removed.extend(files.keys().cloned());
    let changes = files
        .into_iter()
        .enumerate()
        .map(|(at, (shown, hash))| Change {
            live: place.file(&shown),
            new: None,
            backup: Some(dir.join("gone").join(at.to_string())),
            before: Some(hash),
        });
    changes.collect()
}

/// Removes what the deleted recipe `name` left: the files its stamp holds that no other recipe writes
/// and nobody edited, then the stamp.
///
/// # Errors
///
/// - `recipe.write`: one can't be removed. Those that were are put back.
/// - As [`Gone::of`] and reading the project's stamps fail.
pub(super) fn clear(place: &Place, name: &str) -> Result<Published, Failure> {
    let _lock = Draft::lock()?;
    let stamp = Stamp::read(place, name)?.unwrap_or_default();
    let gone = Gone::of(place, name, &stamp.outputs, &BTreeSet::new())?;
    let nonce = gg_api::nonce().map_err(|error| failed(&place.assets, error))?;
    let dir = place.assets.join(format!(".gg-art-{}", &nonce[..16]));
    let mut done = Published {
        kept: gone.kept,
        ..Published::default()
    };
    let changes = removals(place, gone.removed, &dir, &mut done.removed);
    for change in &changes {
        change.prepare()?;
    }
    let mut keep = false;
    let file = place.stamp(name)?;
    let cleared = install(&changes, &dir, &mut keep, || {
        fs::remove_file(&file).map_err(|error| failed(&file, error))
    });
    if !keep {
        #[expect(
            clippy::let_underscore_must_use,
            reason = "a failed cleanup leaves only private build files"
        )]
        let _ = fs::remove_dir_all(&dir);
    }
    cleared.map(|()| done)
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
struct Change {
    live: PathBuf,
    /// The file that takes its place and its hash, or `None` to remove it.
    new: Option<(PathBuf, String)>,
    backup: Option<PathBuf>,
    before: Option<String>,
}

impl Change {
    fn prepare(&self) -> Result<(), Failure> {
        prepare(&self.live)?;
        if let Some(backup) = &self.backup {
            prepare(backup)?;
            fs::copy(&self.live, backup).map_err(|error| failed(&self.live, error))?;
            if Some(recipe::hash(backup)?) != self.before {
                return Err(edited(&self.live));
            }
        }
        Ok(())
    }

    fn install(&self) -> Result<(), Failure> {
        if recipe::hash_if_present(&self.live)? != self.before {
            return Err(edited(&self.live));
        }
        match &self.new {
            Some((new, _)) => fs::rename(new, &self.live),
            None => fs::remove_file(&self.live),
        }
        .map_err(|error| failed(&self.live, error))
    }

    fn restore(&self) -> Result<(), Failure> {
        let after = self.new.as_ref().map(|(_, hash)| hash);
        if recipe::hash_if_present(&self.live)?.as_ref() != after {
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
    changes: &[Change],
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
                new: Some((dir.join("new-color"), new.clone())),
                backup: Some(backup.clone()),
                before: Some(old),
            },
            Change {
                live: normals.clone(),
                new: Some((dir.join("new-normals"), new)),
                backup: None,
                before: None,
            },
        ];
        for concurrent in [false, true] {
            fs::write(&color, "old").unwrap();
            for change in &changes {
                fs::write(&change.new.as_ref().unwrap().0, "new").unwrap();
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
