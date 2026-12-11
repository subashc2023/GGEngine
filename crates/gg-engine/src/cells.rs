//! Worlds of cells, as a run brings them in: the cells' files listed, the cells a game makes, and
//! the cells prepared ahead. What the world holds of its cells is the world's
//! ([`crate::cell_state`]), and kept here by name.

use std::collections::HashSet;
use std::fmt;
use std::path::Path;
use std::sync::Arc;

use gg_core::{Error, Result};
use gg_diag::Code;
use tracing::warn;

use crate::EntityId;
pub(crate) use crate::cell_state::*;
use crate::codes;
use crate::package::{self, Files};

/// What a game makes of a folder's fileless cells
/// ([`Context::make_cells`](crate::Context::make_cells)).
///
/// It holds the first and last cell on each axis, and a thread-safe function that makes each
/// cell's text.
#[derive(Clone)]
pub(crate) struct MadeCells {
    pub(crate) from: Cell,
    pub(crate) to: Cell,
    pub(crate) text: Arc<dyn Fn(Cell) -> String + Send + Sync>,
}

impl MadeCells {
    pub(crate) fn makes(&self, cell: Cell) -> bool {
        cell.0.cmpge(self.from.0).all() && cell.0.cmple(self.to.0).all()
    }
}

/// Where a cell's entities come from before it first comes in: its file, or what the game makes.
#[derive(Clone)]
pub(crate) enum CellSource {
    File,
    Made(MadeCells),
}

/// What a run keeps of its worlds' cells beside the world.
///
/// - Each folder listed ([`Cells`]), with its cells' files in order.
/// - What the game [makes](crate::Context::make_cells) of each folder's cells.
/// - The warnings given, by code and subject, each once a run. So a cell refused every tick, or a
///   tick rerun, doesn't warn again.
/// - The [`Cells`] tie last warned of.
/// - The cells' step's plan.
#[derive(Default)]
pub(crate) struct CellRun {
    pub(crate) listed: Vec<(String, Arc<[Cell]>)>,
    pub(crate) made: Vec<(String, MadeCells)>,
    warned: HashSet<(Code, String)>,
    pub(crate) tie: Option<(EntityId, usize)>,
    pub(crate) plan: Plan,
    pub(crate) preparing: Preparing,
    /// The cells whose files came in as the tick started, with their digests, for a recording.
    pub(crate) came: Vec<(Cell, u64)>,
    /// While the run is stopped, the cells found unlike their files as no streaming source was
    /// near. Those cells stay in. It also holds the scene files' [change
    /// count](crate::scene_files::ScenesDev::changes) when they were found. After that count,
    /// they're looked at again.
    #[cfg(feature = "dev")]
    pub(crate) held: (Vec<Cell>, u64),
}

impl CellRun {
    /// Whether the warning of `code` about `about` is yet to be given. It now counts as given.
    pub(crate) fn first(&mut self, code: Code, about: impl fmt::Display) -> bool {
        self.warned.insert((code, about.to_string()))
    }

    pub(crate) fn made(&self, folder: &str) -> Option<&MadeCells> {
        let mut made = self.made.iter();
        made.find(|(made, _)| made == folder).map(|(_, made)| made)
    }

    /// Where `cell` of `folder` comes from before it first comes in: its file, else what the game
    /// makes of it. `listed` are the cells with files.
    pub(crate) fn source(&self, folder: &str, listed: &[Cell], cell: Cell) -> Option<CellSource> {
        if listed.binary_search(&cell).is_ok() {
            return Some(CellSource::File);
        }
        let made = self.made(folder).filter(|made| made.makes(cell));
        made.map(|made| CellSource::Made(made.clone()))
    }

    /// The cells [`list_cells`] lists in `folder`, listed once a run. For a folder it can't list,
    /// none, warning `cells.listing`.
    pub(crate) fn listed(
        &mut self,
        root: Option<&Path>,
        files: &Files,
        folder: &str,
    ) -> Arc<[Cell]> {
        if let Some((_, listed)) = self.listed.iter().find(|(listed, _)| listed == folder) {
            return Arc::clone(listed);
        }
        // The folder of cells the game makes needn't be there.
        let unfiled = self.made(folder).is_some()
            && files.packaged().is_none()
            && root.is_some_and(|root| !package::under(root, folder).exists());
        let listed = match unfiled {
            true => Ok(Arc::from([])),
            false => list_cells(root, files, folder),
        };
        let listed: Arc<[Cell]> = listed.unwrap_or_else(|error| {
            warn!(
                code = codes::CELLS_LISTING.as_str(),
                folder, "{error:#}, so no cell comes in from a file"
            );
            Arc::new([])
        });
        self.listed.push((folder.to_owned(), Arc::clone(&listed)));
        listed
    }

    /// Replaces `folder`'s cached cell listing with `listed`.
    #[cfg(feature = "dev")]
    pub(crate) fn set_listed(&mut self, folder: &str, listed: Arc<[Cell]>) {
        match self.listed.iter_mut().find(|(kept, _)| kept == folder) {
            Some((_, was)) => *was = listed,
            None => self.listed.push((folder.to_owned(), listed)),
        }
    }

    /// Inserts `added` into `folder`'s cached cell listing if `folder` has already been listed.
    #[cfg(feature = "dev")]
    pub(crate) fn insert_listed(&mut self, folder: &str, added: impl IntoIterator<Item = Cell>) {
        let Some((_, was)) = self.listed.iter_mut().find(|(kept, _)| kept == folder) else {
            return;
        };
        let mut next: Vec<Cell> = was.iter().copied().collect();
        let prev_len = next.len();
        next.extend(added);
        next.sort_unstable();
        next.dedup();
        if next.len() != prev_len {
            *was = next.into();
        }
    }
}

/// The cells whose files `folder` holds, in order.
///
/// `folder` is the folder's path from the asset root `root`, `/` between its parts. The cells are
/// those its file names give ([`Cell::of_file`]). The names come from the game's package (`files`)
/// in a run that reads one, else from the disk.
///
/// Fails with `cells.listing` for a path that isn't inside the asset root, in a run without a
/// root, and for a folder the disk can't list.
pub(crate) fn list_cells(root: Option<&Path>, files: &Files, folder: &str) -> Result<Arc<[Cell]>> {
    if !crate::scene_files::scene_name(folder) {
        let message = format!(
            "`{folder}` isn't a folder's path from the asset root, `/` between its parts, none of \
             them empty, `.` or `..`, nor holding `\\`, `:` or a control character"
        );
        return Err(Error::new(codes::CELLS_LISTING, message));
    }
    let Some(root) = root else {
        let message = format!("there's no asset root to find the cells' folder {folder} under");
        return Err(Error::new(codes::CELLS_LISTING, message));
    };
    let dir = package::under(root, folder);
    let mut cells: Vec<Cell> = match files.packaged() {
        Some(_) => (files.paths().iter())
            .filter(|path| path.parent() == Some(&*dir))
            .filter_map(|path| Cell::of_file(path.file_name()?.to_str()?))
            .collect(),
        None => {
            let entries = std::fs::read_dir(&dir).map_err(|error| {
                let message = format!("can't list the cells' folder {folder}");
                Error::new(codes::CELLS_LISTING, message).with_source(error)
            })?;
            let files = entries.flatten().filter(|entry| {
                let kind = entry.file_type();
                kind.is_ok_and(|kind| kind.is_file())
            });
            let names = files.filter_map(|entry| entry.file_name().into_string().ok());
            names.filter_map(|name| Cell::of_file(&name)).collect()
        }
    };
    cells.sort_unstable();
    cells.dedup();
    Ok(cells.into())
}

mod prepare;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use prepare::{Finished, ModelRead, Prep, Prepared, Preparing, Stage, Texts};
