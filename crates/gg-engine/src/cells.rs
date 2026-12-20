//! Worlds of cells, as a run brings them in: the cells' files listed, the cells a game makes, and
//! the cells prepared ahead. What the world holds of its cells is the world's
//! ([`crate::cell_state`]), and kept here by name.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt;
use std::mem;
use std::path::Path;
use std::sync::Arc;

use gg_core::{Error, Result};
use gg_diag::Code;
use gg_renderer::Texture;
use gg_world::registry::AssetRefs;
use tracing::warn;

pub(crate) use crate::cell_state::*;
use crate::codes;
use crate::package::{self, Files};
use crate::{EntityId, Model};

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

/// Normalized texture and model handles held by a single live or preparing cell.
#[derive(Clone, Debug, Default)]
pub(crate) struct CellHold {
    pub(crate) textures: Vec<Texture>,
    pub(crate) models: Vec<Model>,
}

/// World state fingerprint when `deferred_*` assets were last checked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DeferredStamp {
    pub(crate) lives: u64,
    pub(crate) version: (u64, u64),
    pub(crate) change_tick: u64,
    #[cfg(feature = "dev")]
    pub(crate) edited: Option<((u64, u64), u64)>,
    pub(crate) final_world: Option<(u64, u64, u64)>,
}

/// Refcounts, pins, and eviction queues for cell-streamed GPU textures and models.
#[derive(Default)]
pub(crate) struct CellAssets {
    /// Texture indices pinned by non-cell callers, never evicted by cell streaming.
    pub(crate) pinned_textures: HashSet<u32>,
    /// Models pinned by non-cell callers (and built-in shapes), never evicted by cell streaming.
    pub(crate) pinned_models: HashSet<Model>,
    /// True while loading assets exclusively on behalf of a streamed cell.
    pub(crate) loading_cell: bool,
    pub(crate) live: BTreeMap<(String, Cell), CellHold>,
    pub(crate) preparing: BTreeMap<(String, Cell), CellHold>,
    /// Number of live or preparing cells holding each texture index.
    pub(crate) texture_refs: HashMap<u32, u32>,
    /// Number of live or preparing cells holding each model.
    pub(crate) model_refs: HashMap<Model, u32>,
    /// Unpinned zero-refcount textures waiting for `Rewind` history and final-tick eviction.
    pub(crate) pending_textures: Vec<(Texture, u64)>,
    /// Unpinned zero-refcount models waiting for `Rewind` history and final-tick eviction.
    pub(crate) pending_models: Vec<(Model, u64)>,
    /// Zero-refcount textures kept loaded because a stray entity still referenced them.
    pub(crate) deferred_textures: Vec<Texture>,
    /// Zero-refcount models kept loaded because a stray entity or `MeshDraw` still referenced them.
    pub(crate) deferred_models: Vec<Model>,
    /// Last observed world state when `deferred_*` were checked.
    pub(crate) last_deferred: Option<DeferredStamp>,
    /// Reusable scratch buffer for live-world asset reference scans.
    pub(crate) scan: AssetRefs,
}

impl CellAssets {
    pub(crate) fn pin_texture(&mut self, texture: Texture) {
        self.pinned_textures.insert(texture.index());
        self.pending_textures.retain(|&(t, _)| t != texture);
        self.deferred_textures.retain(|&t| t != texture);
    }

    pub(crate) fn pin_model(&mut self, model: Model) {
        self.pinned_models.insert(model);
        self.pending_models.retain(|&(m, _)| m != model);
        self.deferred_models.retain(|&m| m != model);
    }

    pub(crate) fn on_texture_removed(&mut self, texture: Texture) {
        self.pinned_textures.remove(&texture.index());
        self.pending_textures.retain(|&(t, _)| t != texture);
        self.deferred_textures.retain(|&t| t != texture);
    }

    pub(crate) fn on_model_removed(&mut self, model: Model) {
        self.pinned_models.remove(&model);
        self.pending_models.retain(|&(m, _)| m != model);
        self.deferred_models.retain(|&m| m != model);
    }

    pub(crate) fn queue_texture_if_unpinned(&mut self, texture: Texture, evicted_at: u64) {
        let idx = texture.index();
        if self.pinned_textures.contains(&idx) || self.texture_refs.contains_key(&idx) {
            return;
        }
        if let Some((_, at)) = self
            .pending_textures
            .iter_mut()
            .find(|(t, _)| *t == texture)
        {
            *at = (*at).max(evicted_at);
        } else {
            self.pending_textures.push((texture, evicted_at));
        }
    }

    pub(crate) fn queue_model_if_unpinned(&mut self, model: Model, evicted_at: u64) {
        if self.pinned_models.contains(&model) || self.model_refs.contains_key(&model) {
            return;
        }
        if let Some((_, at)) = self.pending_models.iter_mut().find(|(m, _)| *m == model) {
            *at = (*at).max(evicted_at);
        } else {
            self.pending_models.push((model, evicted_at));
        }
    }

    pub(crate) fn inc_hold(&mut self, hold: &CellHold) {
        for &texture in &hold.textures {
            *self.texture_refs.entry(texture.index()).or_insert(0) += 1;
            self.pending_textures.retain(|&(t, _)| t != texture);
            self.deferred_textures.retain(|&t| t != texture);
        }
        for &model in &hold.models {
            *self.model_refs.entry(model).or_insert(0) += 1;
            self.pending_models.retain(|&(m, _)| m != model);
            self.deferred_models.retain(|&m| m != model);
        }
    }

    fn dec_hold(&mut self, hold: CellHold, evicted_at: u64) {
        for texture in hold.textures {
            let idx = texture.index();
            if let Some(count) = self.texture_refs.get_mut(&idx) {
                *count -= 1;
                if *count == 0 {
                    self.texture_refs.remove(&idx);
                    self.queue_texture_if_unpinned(texture, evicted_at);
                }
            }
        }
        for model in hold.models {
            if let Some(count) = self.model_refs.get_mut(&model) {
                *count -= 1;
                if *count == 0 {
                    self.model_refs.remove(&model);
                    self.queue_model_if_unpinned(model, evicted_at);
                }
            }
        }
    }

    pub(crate) fn install_preparing(
        &mut self,
        folder: &str,
        cell: Cell,
        hold: CellHold,
        evicted_at: u64,
    ) {
        self.inc_hold(&hold);
        if let Some(old) = self.preparing.insert((folder.to_owned(), cell), hold) {
            self.dec_hold(old, evicted_at);
        }
    }

    pub(crate) fn install_live(
        &mut self,
        folder: &str,
        cell: Cell,
        hold: CellHold,
        evicted_at: u64,
    ) {
        self.inc_hold(&hold);
        if let Some(old) = self.live.insert((folder.to_owned(), cell), hold) {
            self.dec_hold(old, evicted_at);
        }
    }

    pub(crate) fn release_preparing(&mut self, folder: &str, cell: Cell, evicted_at: u64) {
        if self.preparing.is_empty() {
            return;
        }
        if let Some(old) = self.preparing.remove(&(folder.to_owned(), cell)) {
            self.dec_hold(old, evicted_at);
        }
    }

    pub(crate) fn has_live(&self, folder: &str, cell: Cell) -> bool {
        !self.live.is_empty() && self.live.contains_key(&(folder.to_owned(), cell))
    }

    pub(crate) fn release_live(&mut self, folder: &str, cell: Cell, evicted_at: u64) {
        if self.live.is_empty() {
            return;
        }
        if let Some(old) = self.live.remove(&(folder.to_owned(), cell)) {
            self.dec_hold(old, evicted_at);
        }
    }

    pub(crate) fn release_all(&mut self, evicted_at: u64, evicted_texts: &mut Vec<(String, Cell)>) {
        let live = mem::take(&mut self.live);
        for ((folder, cell), hold) in live {
            evicted_texts.push((folder, cell));
            self.dec_hold(hold, evicted_at);
        }
        let preparing = mem::take(&mut self.preparing);
        for ((folder, cell), hold) in preparing {
            evicted_texts.push((folder, cell));
            self.dec_hold(hold, evicted_at);
        }
    }
}

/// What a run keeps of its worlds' cells beside the world.
///
/// - Each folder listed ([`Cells`]), with its spatial index of cell files.
/// - What the game [makes](crate::Context::make_cells) of each folder's cells.
/// - The warnings given, by code and subject, each once a run. So a cell refused every tick, or a
///   tick rerun, doesn't warn again.
/// - The [`Cells`] tie last warned of.
/// - The cells' step's plan.
#[derive(Default)]
pub(crate) struct CellRun {
    pub(crate) listed: Vec<(String, Arc<CellIndex>)>,
    pub(crate) made: Vec<(String, MadeCells)>,
    warned: HashSet<(Code, String)>,
    pub(crate) tie: Option<(EntityId, usize)>,
    pub(crate) plan: Plan,
    pub(crate) preparing: Preparing,
    /// The cells whose files came in as the tick started, with their digests, for a recording.
    pub(crate) came: Vec<(Cell, u64)>,
    /// Cell `(folder, cell)` pairs whose cached `.ron` text may be evicted once the tick is final.
    pub(crate) evicted_texts: Vec<(String, Cell)>,
    /// Refcounts and eviction queues for GPU textures and models loaded by streamed cells.
    pub(crate) assets: CellAssets,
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

    /// Cached spatial index for `folder`, if already listed.
    pub(crate) fn listed_index(&self, folder: &str) -> Option<&Arc<CellIndex>> {
        self.listed
            .iter()
            .find(|(listed, _)| listed == folder)
            .map(|(_, listed)| listed)
    }

    /// Where `cell` of `folder` comes from before it first comes in: its file, else what the game
    /// makes of it. `listed` is the index of cells with files.
    pub(crate) fn source(
        &self,
        folder: &str,
        listed: &CellIndex,
        cell: Cell,
    ) -> Option<CellSource> {
        if listed.contains(cell) {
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
    ) -> Arc<CellIndex> {
        if let Some((_, listed)) = self.listed.iter().find(|(listed, _)| listed == folder) {
            return Arc::clone(listed);
        }
        // The folder of cells the game makes needn't be there.
        let unfiled = self.made(folder).is_some()
            && files.packaged().is_none()
            && root.is_some_and(|root| !package::under(root, folder).exists());
        let listed = match unfiled {
            true => Ok(Arc::new(CellIndex::default())),
            false => list_cells(root, files, folder),
        };
        let listed: Arc<CellIndex> = listed.unwrap_or_else(|error| {
            warn!(
                code = codes::CELLS_LISTING.as_str(),
                folder, "{error:#}, so no cell comes in from a file"
            );
            Arc::new(CellIndex::default())
        });
        self.listed.push((folder.to_owned(), Arc::clone(&listed)));
        listed
    }

    /// Replaces `folder`'s cached cell listing with `listed`.
    #[cfg(feature = "dev")]
    pub(crate) fn set_listed(&mut self, folder: &str, listed: Arc<CellIndex>) {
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
        let mut next: Vec<Cell> = was.cells().to_vec();
        let prev_len = next.len();
        next.extend(added);
        next.sort_unstable();
        next.dedup();
        if next.len() != prev_len {
            *was = Arc::new(CellIndex::from_sorted(Arc::from(next), was.exact_folder()));
        }
    }
}

/// The cells whose files `folder` holds, indexed spatially.
///
/// `folder` is the folder's path from the asset root `root`, `/` between its parts. The cells are
/// those its file names give ([`Cell::of_file`]). The names come from the game's package (`files`)
/// in a run that reads one, else from the disk.
///
/// Fails with `cells.listing` for a path that isn't inside the asset root, in a run without a
/// root, and for a folder the disk can't list.
pub(crate) fn list_cells(
    root: Option<&Path>,
    files: &Files,
    folder: &str,
) -> Result<Arc<CellIndex>> {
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
    let (cells, exact_folder): (Vec<Cell>, bool) = match files.packaged() {
        Some(_) => {
            let cells = (files.paths().iter())
                .filter(|path| path.parent() == Some(&*dir))
                .filter_map(|path| Cell::of_file(path.file_name()?.to_str()?))
                .collect();
            (cells, true)
        }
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
            let cells = names.filter_map(|name| Cell::of_file(&name)).collect();
            let exact = crate::scene_files::named_exactly(root, folder).is_ok();
            (cells, exact)
        }
    };
    Ok(Arc::new(CellIndex::new(cells, exact_folder)))
}

mod prepare;
#[cfg(test)]
pub(crate) mod tests;

pub(crate) use prepare::{Finished, ModelRead, Prep, Prepared, Preparing, Stage, Texts};
