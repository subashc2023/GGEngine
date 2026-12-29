//! Publishes a scene and its changed cells as one recoverable save.

use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use gg_core::files::{create_beside, destination, flush, open_new};
use gg_core::{Error, Result};
use tracing::warn;

use super::{check_scene_save, check_size, recovery_list, write_scene};
use crate::codes;

/// Saves a scene and its changed cells together.
///
/// All new files and copies of the originals reach disk before the first replacement. While
/// replacements are in progress, `<scene>.gg-save` lists how to recover the originals if the
/// process stops. Finishing removes that list first, then the spare copies.
///
/// # Errors
///
/// - `scene.file` for a file that can't be staged or installed, or two writes to the same file.
///   A failed install restores prior files. If restoring fails too, the error names the list.
pub fn write_scenes<'a>(
    path: &'a Path,
    text: &'a str,
    cells: impl ExactSizeIterator<Item = (&'a Path, &'a str)>,
) -> Result<()> {
    if cells.len() == 0 {
        return write_scene(path, text);
    }
    let _zone = gg_core::zone!();
    let mut prepared = Vec::with_capacity(cells.len() + 1);
    let mut targets = BTreeSet::new();
    for (file, contents) in cells.chain(std::iter::once((path, text))) {
        check_scene_save(file)?;
        check_size(file, contents)?;
        let draft = Draft::stage(file, contents).map_err(|e| failed(file, e))?;
        if !targets.insert(draft.target.clone()) {
            let message = format!("can't save {} twice in one save", file.display());
            return Err(Error::new(codes::SCENE_FILE, message));
        }
        prepared.push(draft);
    }
    publish(&mut prepared)
}

fn failed(path: &Path, error: io::Error) -> Error {
    let message = format!("can't save the scene to {}", path.display());
    Error::new(codes::SCENE_FILE, message).with_source(error)
}

/// A file this save created. Forget its name once it has been moved or left for recovery.
struct Temporary(PathBuf);

impl Temporary {
    fn forget(&mut self) {
        self.0.clear();
    }
}

impl Drop for Temporary {
    fn drop(&mut self) {
        if !self.0.as_os_str().is_empty()
            && let Err(error) = fs::remove_file(&self.0)
            && error.kind() != io::ErrorKind::NotFound
        {
            warn!(
                code = codes::SCENE_FILE.as_str(),
                path = %self.0.display(),
                "can't remove the scene save's spare file: {error}"
            );
        }
    }
}

struct Draft {
    target: PathBuf,
    new: Temporary,
    old: Option<Temporary>,
}

impl Draft {
    fn stage(path: &Path, text: &str) -> io::Result<Self> {
        let (target, metadata) = destination(path)?;
        // Replacing by rename would split hard links, and overwriting in place could tear a file
        // while moving an entity between it and another.
        #[cfg(unix)]
        if metadata
            .as_ref()
            .is_some_and(|m| std::os::unix::fs::MetadataExt::nlink(m) > 1)
        {
            return Err(io::Error::other(
                "a multi-file save can't replace a hard-linked file",
            ));
        }
        if metadata.is_none() && target.is_symlink() {
            return Err(io::Error::other("can't replace a dangling link"));
        }
        let (name, file) = create_beside(&target, open_new)?;
        let new = Temporary(name);
        flush(
            file,
            text.as_bytes(),
            metadata.as_ref().map(fs::Metadata::permissions),
        )?;
        let old = if let Some(meta) = metadata {
            let name = new.0.with_extension("old");
            let mut file = open_new(&name)?;
            let old = Temporary(name);
            io::copy(&mut File::open(&target)?, &mut file)?;
            flush(file, &[], Some(meta.permissions()))?;
            Some(old)
        } else {
            None
        };
        Ok(Self { target, new, old })
    }

    fn restore(&mut self) -> io::Result<()> {
        match &mut self.old {
            Some(old) => {
                fs::rename(&old.0, &self.target)?;
                old.forget();
                Ok(())
            }
            None => fs::remove_file(&self.target),
        }
    }
}

fn publish(drafts: &mut [Draft]) -> Result<()> {
    let main = &drafts.last().expect("at least the main file").target;
    let name = recovery_list(main);
    let mut file = open_new(&name).map_err(|e| failed(&name, e))?;
    let mut list = Temporary(name);
    let write_list = || -> io::Result<()> {
        writeln!(
            file,
            "After an interrupted save, restore remaining backups and remove any new files listed below. Then remove this list."
        )?;
        for draft in drafts.iter() {
            let target = &draft.target;
            match &draft.old {
                Some(old) => writeln!(file, "Restore {target:?} from {:?}", old.0)?,
                None => writeln!(file, "Remove {target:?}")?,
            }
        }
        flush(file, &[], None)
    };
    write_list().map_err(|e| failed(&list.0, e))?;
    let mut installed = 0;
    let mut install = || {
        for draft in drafts.iter_mut() {
            fs::rename(&draft.new.0, &draft.target).map_err(|e| failed(&draft.target, e))?;
            draft.new.forget();
            installed += 1;
        }
        fs::remove_file(&list.0).map_err(|e| failed(&list.0, e))?;
        list.forget();
        Ok(())
    };
    if let Err(error) = install() {
        let mut failures = Vec::new();
        for draft in drafts[..installed].iter_mut().rev() {
            if let Err(why) = draft.restore() {
                failures.push(format!("{} ({why})", draft.target.display()));
                if let Some(old) = &mut draft.old {
                    old.forget();
                }
            }
        }
        if !failures.is_empty() {
            let message = format!(
                "{error:#}. Restore {} using {}",
                failures.join(", "),
                list.0.display()
            );
            list.forget();
            return Err(Error::new(codes::SCENE_FILE, message));
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::Scratch;

    #[test]
    fn an_interrupted_publication_blocks_reads_and_further_writes() {
        let dir = Scratch::new("interrupted");
        fs::create_dir_all(&dir.0).expect("directory");
        let main = dir.0.join("main.ron");
        let cell = dir.0.join("cell.ron");
        fs::write(&main, "old").expect("scene");
        let list = recovery_list(&main);
        fs::write(&list, "Recover").expect("list");
        for error in [
            super::super::read_scene(&main).expect_err("load"),
            write_scene(&main, "new").expect_err("save alone"),
            write_scenes(&main, "new", [(cell.as_path(), "cell")].into_iter()).expect_err("save"),
        ] {
            assert_eq!(error.code(), "scene.file");
            assert!(error.to_string().contains("main.ron.gg-save"), "{error}");
        }
        assert_eq!(fs::read_to_string(&main).expect("scene"), "old");
        assert!(!cell.exists());
        assert_eq!(fs::read_to_string(&list).expect("list"), "Recover");
    }

    #[test]
    fn a_failed_install_restores_replaced_files_and_removes_new_ones() {
        let dir = Scratch::new("publish");
        fs::create_dir_all(&dir.0).expect("directory");
        let [a, b, main] = ["a.ron", "b.ron", "main.ron"].map(|file| dir.0.join(file));
        fs::write(&a, "first").expect("cell");
        fs::write(&main, "second").expect("main");
        for at in 0..3 {
            let mut drafts = [&a, &b, &main].map(|file| Draft::stage(file, "new").expect("stage"));
            fs::remove_file(&drafts[at].new.0).expect("interrupt");
            assert_eq!(
                publish(&mut drafts).expect_err("missing draft").code(),
                "scene.file"
            );
            drop(drafts);
            assert_eq!(fs::read_to_string(&a).expect("cell"), "first");
            assert_eq!(fs::read_to_string(&main).expect("main"), "second");
            assert_eq!(fs::read_dir(&dir.0).expect("files").count(), 2);
        }
    }
}
