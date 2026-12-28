//! Streaming the world's cells in and out, and preparing them off the main thread.

use std::collections::{BTreeMap, HashSet};
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gg_core::{Error, Result};
use gg_diag::About;
use gg_renderer::{MeshDraw, Texture};
use gg_world::WorldInternal;
use gg_world::registry::AssetRefs;
use tracing::{debug, warn};

use super::Context;
use super::world::no_root;
use crate::World;
use crate::assets::Asset;
use crate::cells::{
    self, Cell, CellHold, CellSource, CellState, DeferredStamp, Entering, Finished, Kept,
    MadeCells, Prep, Prepared, Stage, Texts, WorldCellsInternal,
};
#[cfg(doc)]
use crate::cells::{CellRun, Preparing};
use crate::codes;
use crate::ecs::text_digest;
use crate::package;
use crate::perf;
use crate::scene_files::{self, SceneFile};
use crate::{Entity, Model, Prefab, Shape, WorldSleep};

impl Context {
    /// Makes the cells of the world's [`Cells`](crate::Cells) of folder `folder` that have no file.
    ///
    /// It makes them from `from` to `to` on each axis. `text` gives each cell's scene text, as its
    /// file would hold it. A development build's save writes a file for a made cell that changed,
    /// and the file stands for the making.
    ///
    /// A layer calls this in its [`load`](crate::Layer::load), which a restart and a replay run
    /// too. A second call for the same folder replaces the first.
    ///
    /// `text` runs on a preparing thread, and again whenever the cell comes in. It reads only its
    /// cell. It gives the same text each time and on every platform, because ticks must. Its
    /// entities' IDs are used by no other entity. The text's digest is noted in the world. The run
    /// doesn't keep the digest, and a recording doesn't hold it; the world's hash checks it.
    ///
    /// Each tick looks for cells within each streaming source's radius plus a cell and a half. It
    /// looks in a box of at most 32,768 cells round the streaming source. A world one cell deep
    /// reaches some 90 cells either way. The 4,096 nearest cells, a world's most at once, are
    /// always among them.
    pub fn make_cells(
        &mut self,
        folder: &str,
        from: Cell,
        to: Cell,
        text: impl Fn(Cell) -> String + Send + Sync + 'static,
    ) {
        let made = MadeCells {
            from,
            to,
            text: Arc::new(text),
        };
        let run = &mut self.scene.cells.made;
        match run.iter_mut().find(|(was, _)| was == folder) {
            Some((_, was)) => *was = made,
            None => run.push((folder.to_owned(), made)),
        }
    }

    /// Takes the world's cells out and finds those coming in.
    ///
    /// [`Cells`](crate::Cells), [`StreamingSource`](crate::StreamingSource) and
    /// [`Streamed`](crate::Streamed) say which. It runs as each tick ends, after the tick's layers,
    /// in a rollback or a SyncTest too. It plans only from the world
    /// ([`World::plan_cells`](WorldCellsInternal::plan_cells)), so every run of the tick does the
    /// same. Cells go out first, in order, then the roots left in cells that are out. Cells coming
    /// in are noted in the world. The next tick brings them in
    /// ([`enter_coming`](Self::enter_coming)), and waits if they aren't ready.
    ///
    /// Logs `cells.left` at the debug level. A cell whose roots can't be kept as text stays in,
    /// and warns `cells.held`. A server's client takes no cell out, because its cells come and go
    /// with its server's states. [`CellRun`] keeps the plan's room from tick to tick.
    pub(crate) fn stream_cells(&mut self) {
        if self.session.client {
            return;
        }
        let Some((id, cells, count)) = self.world.world_cells() else {
            return;
        };
        let tie = (count > 1).then_some((id, count));
        if tie.is_some() && tie != self.scene.cells.tie {
            warn!(
                code = codes::CELLS_TIE.as_str(),
                seen = %id,
                count,
                "{count} entities have Cells: the world streams by the one of the lowest ID, {id}"
            );
        }
        self.scene.cells.tie = tie;
        let size = cells.size;
        if !(size.is_finite() && size > 0.0) {
            if self.scene.cells.first(codes::CELLS_BAD_SIZE, id) {
                warn!(
                    code = codes::CELLS_BAD_SIZE.as_str(),
                    entity = %id,
                    size,
                    "The Cells of entity {id} are {size} units on a side, which isn't finite and \
                     positive, so no cell comes in or goes out"
                );
            }
            return;
        }
        let run = &mut self.scene.cells;
        let listed = run.listed(
            self.project.root.as_deref(),
            &self.project.files,
            &cells.folder,
        );
        let made = run.made(&cells.folder).map(|made| (made.from, made.to));
        self.world
            .plan_cells(size, &listed, made, None, &mut run.plan);
        let plan = mem::take(&mut run.plan);
        // Drops the prepared cells no streaming source is near any more.
        if !run.preparing.cells.is_empty() {
            let evicted_at = self.world.now();
            let preparing_cells = &mut run.preparing.cells;
            let evicted_texts = &mut run.evicted_texts;
            let cell_assets = &mut run.assets;
            preparing_cells.retain(|&cell, prep| {
                if plan.nearby.binary_search(&cell).is_ok() {
                    true
                } else {
                    evicted_texts.push((prep.folder.clone(), cell));
                    cell_assets.release_preparing(&prep.folder, cell, evicted_at);
                    false
                }
            });
        }
        let size = f64::from(size);
        let unprepared = |prepared: &BTreeMap<Cell, Prep>, &(past, cell): &(f64, Cell)| {
            past <= size && !prepared.contains_key(&cell)
        };
        let prepared = &self.scene.cells.preparing.cells;
        if plan.is_empty() && !plan.ahead.iter().any(|ahead| unprepared(prepared, ahead)) {
            self.scene.cells.plan = plan;
            return;
        }
        let folder = cells.folder.clone();
        let of = roots_of;
        for &cell in &plan.leaving {
            let started = Instant::now();
            let roots = of(&plan.leavers, cell);
            let tracked = self.scene.cells.assets.has_live(&folder, cell);
            let leaving_hold = (!tracked && !roots.is_empty()).then(|| {
                let mut refs = AssetRefs::default();
                self.world.entities_referenced_assets(&roots, &mut refs);
                self.normalize_refs(&mut refs)
            });
            match self.world.keep_cell(cell, &roots, true) {
                Ok(roots) => {
                    let evicted_at = self.world.now();
                    self.scene.cells.evicted_texts.push((folder.clone(), cell));
                    if tracked {
                        self.scene
                            .cells
                            .assets
                            .release_live(&folder, cell, evicted_at);
                    } else if let Some(hold) = leaving_hold {
                        for texture in hold.textures {
                            self.scene
                                .cells
                                .assets
                                .queue_texture_if_unpinned(texture, evicted_at);
                        }
                        for model in hold.models {
                            self.scene
                                .cells
                                .assets
                                .queue_model_if_unpinned(model, evicted_at);
                        }
                    }
                    debug!(
                        code = codes::CELLS_LEFT.as_str(),
                        cell = %cell,
                        roots,
                        ms = perf::millis(started.elapsed()),
                        "A cell went out"
                    );
                }
                Err(error) => self.held(cell, &error),
            }
        }
        let mut strays = plan.strays.iter().map(|&(cell, _)| cell).peekable();
        while let Some(cell) = strays.next() {
            while strays.next_if_eq(&cell).is_some() {}
            let roots = of(&plan.strays, cell);
            match self.world.keep_cell(cell, &roots, false) {
                // What was prepared stands for what the cell kept before, so it's dropped.
                Ok(_) => {
                    if let Some(prep) = self.scene.cells.preparing.cells.remove(&cell) {
                        let evicted_at = self.world.now();
                        self.scene
                            .cells
                            .evicted_texts
                            .push((prep.folder.clone(), cell));
                        self.scene
                            .cells
                            .assets
                            .release_preparing(&prep.folder, cell, evicted_at);
                    }
                }
                Err(error) => self.held(cell, &error),
            }
        }
        self.world.note_coming(&plan.entering);
        self.world.forget_refused(&plan.forgotten);
        if plan.full && self.scene.cells.first(codes::CELLS_FULL, &folder) {
            let most = cells::MOST_CELLS;
            warn!(
                code = codes::CELLS_FULL.as_str(),
                folder = &*folder,
                most,
                "More cells are near the streaming sources than the {most} a world holds at once: \
                 the nearest come in"
            );
        }
        let prepared = &self.scene.cells.preparing.cells;
        let prepare = plan
            .ahead
            .iter()
            .filter(|ahead| unprepared(prepared, ahead));
        let prepare: Vec<Cell> = prepare.map(|&(_, cell)| cell).collect();
        for cell in prepare {
            let source = self.scene.cells.source(&folder, &listed, cell);
            self.start_preparing(&folder, cell, source);
        }
        self.scene.cells.plan = plan;
    }

    /// Streams the cells each frame while the run is stopped.
    ///
    /// It works like [`stream_cells`](Self::stream_cells), except:
    ///
    /// - The viewport's viewpoint is a streaming source too. Its radius is the largest of the
    ///   world's streaming sources' radii and [`VIEWED_RADIUS`].
    /// - Cells coming in come once all are prepared ([`cells_ready`](Self::cells_ready)).
    /// - A cell that a streamed root is in comes in wherever it is, so a root moved into a cell
    ///   brings the cell's file with it.
    /// - A cell no streaming source is near goes out only if its roots, written as a save would
    ///   write them ([`World::cell_written`](WorldCellsInternal::cell_written)), equal the file as
    ///   last applied. It keeps nothing ([`World::forget_cell`](WorldCellsInternal::forget_cell))
    ///   and logs `cells.left` at the debug level.
    ///
    /// So what's edited stays in until saved, and nothing edited is kept as text. A server's client
    /// streams no cell.
    #[cfg(feature = "dev")]
    pub(crate) fn stream_stopped(&mut self) {
        if self.session.client {
            return;
        }
        let Some((_, cells, _)) = self.world.world_cells() else {
            self.reclaim_evicted_cells();
            return;
        };
        let size = cells.size;
        // The tick's step warns of a bad size as the copy plays.
        if !(size.is_finite() && size > 0.0) {
            return;
        }
        let folder = cells.folder.clone();
        // Runs every frame, so what's prepared ahead goes on from stage to stage.
        self.prepare_cells();
        let state = self.world.resource::<CellState>();
        let mut changed = false;
        if state.is_some_and(|state| !state.coming.is_empty()) && self.cells_ready() {
            self.enter_coming();
            changed = true;
        }
        let streaming_sources = self.world.query::<(Entity, &cells::StreamingSource)>();
        let radius = streaming_sources.fold(VIEWED_RADIUS, |most, (_, streaming_source)| {
            most.max(streaming_source.radius)
        });
        let streaming_source = (self.dev.viewport.viewpoint).map(|seen| {
            let at = seen.position.to_array().map(f64::from);
            (at, f64::from(radius))
        });
        let listed =
            (self.scene.cells).listed(self.project.root.as_deref(), &self.project.files, &folder);
        let made = (self.scene.cells.made(&folder)).map(|made| (made.from, made.to));
        let mut plan = mem::take(&mut self.scene.cells.plan);
        self.world
            .plan_cells(size, &listed, made, streaming_source, &mut plan);
        // Cells with streamed roots come in too, if they're out and neither coming nor refused.
        let mut entering = plan.entering.clone();
        let state = self.world.resource::<CellState>();
        let waiting = |cell: &Cell| {
            state.is_some_and(|state| state.coming.contains(cell) || state.refused.contains(cell))
        };
        let strays = plan.strays.iter().map(|&(cell, _)| cell);
        entering.extend(strays.filter(|cell| !waiting(cell)));
        entering.sort_unstable();
        entering.dedup();
        self.world.note_coming(&entering);
        self.world.forget_refused(&plan.forgotten);
        changed |= !entering.is_empty() || !plan.forgotten.is_empty();
        let changes = self.scene.scenes.dev.changes;
        if self.scene.cells.held.1 != changes {
            self.scene.cells.held = (Vec::new(), changes);
        }
        for &cell in &plan.leaving {
            if self.scene.cells.held.0.contains(&cell) {
                continue;
            }
            let started = Instant::now();
            let roots = roots_of(&plan.leavers, cell);
            let state = self.world.resource::<CellState>();
            let came = state.is_some_and(|state| state.files.contains_key(&cell));
            let source = self.scene.cells.source(&folder, &listed, cell);
            let file = came.then(|| self.source_text(&folder, cell, source));
            let same = match file.transpose() {
                Ok(file) => (self.scene.scenes.dev).cell_is_clean(
                    &self.world,
                    &folder,
                    cell,
                    file.as_deref(),
                    &roots,
                ),
                Err(_) => false,
            };
            if !same {
                self.scene.cells.held.0.push(cell);
                continue;
            }
            self.world.forget_cell(cell, &roots);
            let evicted_at = self.world.now();
            self.scene.cells.evicted_texts.push((folder.clone(), cell));
            self.scene
                .cells
                .assets
                .release_live(&folder, cell, evicted_at);
            changed = true;
            debug!(
                code = codes::CELLS_LEFT.as_str(),
                cell = %cell,
                roots = roots.len(),
                ms = perf::millis(started.elapsed()),
                "A cell went out as its file has it"
            );
        }
        let coming = |cell: &Cell, world: &World| {
            let state = world.resource::<CellState>();
            state.is_some_and(|state| state.coming.contains(cell))
        };
        let evicted_at = self.world.now();
        let (cells_run, world) = (&mut self.scene.cells, &self.world);
        if !cells_run.preparing.cells.is_empty() {
            let preparing_cells = &mut cells_run.preparing.cells;
            let evicted_texts = &mut cells_run.evicted_texts;
            let cell_assets = &mut cells_run.assets;
            preparing_cells.retain(|&cell, prep| {
                if plan.nearby.binary_search(&cell).is_ok() || coming(&cell, world) {
                    true
                } else {
                    evicted_texts.push((prep.folder.clone(), cell));
                    cell_assets.release_preparing(&prep.folder, cell, evicted_at);
                    false
                }
            });
        }
        let preparing = &self.scene.cells.preparing.cells;
        let size = f64::from(size);
        let prepare = (plan.ahead.iter())
            .filter(|&&(past, cell)| past <= size && !preparing.contains_key(&cell))
            .map(|&(_, cell)| cell);
        let prepare: Vec<Cell> = prepare.collect();
        for cell in prepare {
            let source = self.scene.cells.source(&folder, &listed, cell);
            self.start_preparing(&folder, cell, source);
        }
        self.scene.cells.plan = plan;
        if changed {
            self.scene.scenes.changed();
        }
        self.reclaim_evicted_cells();
    }

    /// Nothing: a build without `dev` never stops.
    #[cfg(not(feature = "dev"))]
    pub(crate) fn stream_stopped(&mut self) {}

    /// The world's cells for the tool API's `cells`, as edited at `ticks`.
    ///
    /// [`scene_files::unsaved_cells`] finds the cells a save would write. When `stopped`, the
    /// viewport's viewpoint is a streaming source ([`stream_stopped`](Self::stream_stopped)).
    #[cfg(feature = "dev")]
    pub(crate) fn cells_read(&mut self, stopped: bool, ticks: u64) -> gg_api::CellList {
        let Some((id, cells, _)) = self.world.world_cells() else {
            return gg_api::CellList::default();
        };
        let (entity, folder, size) = (id.to_string(), cells.folder.clone(), cells.size);
        let mut streaming_sources = Vec::new();
        let mut radius = VIEWED_RADIUS;
        for (entity, streaming_source) in self.world.query::<(Entity, &cells::StreamingSource)>() {
            radius = radius.max(streaming_source.radius);
            let at = self
                .world
                .global_transform(entity)
                .expect("alive")
                .matrix
                .translation;
            streaming_sources.push(gg_api::StreamingSourceAt {
                entity: self.world.id(entity).map(|id| id.to_string()),
                position: at.to_array(),
                radius: streaming_source.radius,
            });
        }
        if stopped
            && !self.session.client
            && let Some(seen) = self.dev.viewport.viewpoint
        {
            streaming_sources.push(gg_api::StreamingSourceAt {
                entity: None,
                position: seen.position.to_array(),
                radius,
            });
        }
        let unsaved = scene_files::unsaved_cells(self, ticks).to_vec();
        let listed =
            (self.scene.cells).listed(self.project.root.as_deref(), &self.project.files, &folder);
        let mut roots = Vec::new();
        if size.is_finite() && size > 0.0 {
            self.world.streamed_roots(size, &mut roots);
        }
        let empty = CellState::default();
        let state = self.world.resource::<CellState>().unwrap_or(&empty);
        let mut all: Vec<Cell> = (listed.cells().iter())
            .chain(&state.cells_in)
            .chain(&state.coming)
            .chain(state.kept.keys())
            .chain(&state.refused)
            .copied()
            .chain(roots.iter().map(|&(cell, ..)| cell))
            .collect();
        all.sort_unstable();
        all.dedup();
        let made = self.scene.cells.made(&folder);
        let cells = all.into_iter().map(|cell| {
            let from = roots.partition_point(|&(other, ..)| other < cell);
            let to = roots.partition_point(|&(other, ..)| other <= cell);
            let file = listed.contains(cell);
            gg_api::CellAt {
                cell: cell.0.to_array(),
                file,
                made: !file && made.is_some_and(|made| made.makes(cell)),
                is_in: state.cells_in.contains(&cell),
                coming: state.coming.contains(&cell),
                refused: state.refused.contains(&cell),
                kept: state.kept.get(&cell).map_or(0, |kept| kept.texts.len()),
                roots: to - from,
                unsaved: unsaved.binary_search(&cell).is_ok(),
            }
        });
        let world = gg_api::WorldCells {
            entity,
            folder,
            size,
            sources: streaming_sources,
            cells: cells.collect(),
        };
        gg_api::CellList { world: Some(world) }
    }

    /// Lists the cells' folder again, as a development build does while the run can stop.
    ///
    /// A file made since brings its cell in, and a file taken away no longer does. A folder that
    /// can't be listed keeps its cells. Its first listing has warned (`cells.listing`).
    #[cfg(all(feature = "dev", test))]
    pub(crate) fn list_cells_again(&mut self) {
        let Some((_, cells, _)) = self.world.world_cells() else {
            self.reclaim_evicted_cells();
            return;
        };
        let folder = cells.folder.as_str();
        let Ok(listed) =
            cells::list_cells(self.project.root.as_deref(), &self.project.files, folder)
        else {
            return;
        };
        match (self.scene.cells.listed.iter_mut()).find(|(listed, _)| listed == folder) {
            Some((_, was)) => *was = listed,
            None => self.scene.cells.listed.push((folder.to_owned(), listed)),
        }
    }

    /// Calls [`World::note_filed`](WorldCellsInternal::note_filed) for each cell.
    ///
    /// It notes them in the world held aside while a copy plays, else in the context's own world.
    #[cfg(feature = "dev")]
    pub(crate) fn note_filed(&mut self, cells: impl IntoIterator<Item = (Cell, u64)>) {
        let world = match &mut self.dev.edited {
            Some(edited) => &mut edited.world,
            None => &mut self.world,
        };
        for (cell, digest) in cells {
            world.note_filed(cell, digest);
        }
    }

    /// Empties what the world holds of its cells and what the run prepared of them.
    ///
    /// The tool API's `scene new` and `open` do this, so the next world's cells come in from their
    /// files.
    #[cfg(feature = "dev")]
    pub(crate) fn empty_cells(&mut self) {
        let now = self.world.now();
        if let Some((_, cells, _)) = self.world.world_cells() {
            let folder = cells.folder.clone();
            if let Some(state) = self.world.resource::<CellState>() {
                for &cell in state
                    .cells_in
                    .iter()
                    .chain(&state.coming)
                    .chain(state.files.keys())
                {
                    self.scene.cells.evicted_texts.push((folder.clone(), cell));
                }
            }
        }
        for (&cell, prep) in &self.scene.cells.preparing.cells {
            self.scene
                .cells
                .evicted_texts
                .push((prep.folder.clone(), cell));
        }
        self.world.empty_cells();
        self.scene.cells.preparing.cells.clear();
        self.scene.cells.held = Default::default();
        self.scene
            .cells
            .assets
            .release_all(now, &mut self.scene.cells.evicted_texts);
        self.reclaim_evicted_cells();
    }

    /// Brings in the cells the last tick's end found coming ([`stream_cells`](Self::stream_cells)).
    ///
    /// It runs as a tick starts, before the tick's layers. For each cell in order:
    ///
    /// - Its file is read, unless what the cell keeps stands for it
    ///   ([`scene_text`](Self::scene_text)).
    /// - What the file and the kept texts name is loaded ([`load_assets_of`](Self::load_assets_of),
    ///   none in a server's session).
    /// - Each text is parsed and the entities spawned.
    ///
    /// A world whose `Cells` went meanwhile drops the coming cells. A server's client brings no
    /// cell in.
    ///
    /// Logs `cells.entered` at the debug level. For a recording, notes the digest of each cell's
    /// file that came in. A cell that doesn't come in stays out until every streaming source has
    /// gone, and warns `cells.refused` with why. Examples are a cell whose file gives the ID of an
    /// entity that's alive (`ecs.id_taken`), or names a model that doesn't load.
    pub(crate) fn enter_coming(&mut self) {
        self.scene.cells.came.clear();
        if self.session.client {
            return;
        }
        let coming = self.world.take_coming();
        if coming.is_empty() {
            return;
        }
        let Some((_, cells, _)) = self.world.world_cells() else {
            self.reclaim_evicted_cells();
            return;
        };
        let _region = crate::hang::region(crate::hang::Region::Content);
        let folder = cells.folder.clone();
        let listed =
            (self.scene.cells).listed(self.project.root.as_deref(), &self.project.files, &folder);
        for cell in coming {
            let started = Instant::now();
            let source = self.scene.cells.source(&folder, &listed, cell);
            let filed = matches!(source, Some(CellSource::File));
            match self.enter_cell(&folder, cell, source) {
                Ok((roots, file, prepared)) => {
                    // A recording names only a file's digest, and a text the game made isn't a
                    // file's.
                    let file = file.filter(|_| filed);
                    (self.scene.cells.came).extend(file.map(|digest| (cell, digest)));
                    debug!(
                        code = codes::CELLS_ENTERED.as_str(),
                        cell = %cell,
                        roots,
                        prepared,
                        ms = perf::millis(started.elapsed()),
                        "A cell came in"
                    );
                }
                Err(error) => {
                    if self.scene.cells.first(codes::CELLS_REFUSED, cell) {
                        warn!(
                            code = codes::CELLS_REFUSED.as_str(),
                            cell = %cell,
                            refused = error.code().as_str(),
                            "{error:#}; the cell stays out until every streaming source has gone"
                        );
                    }
                    self.world.refuse_cell(cell);
                }
            }
        }
    }

    /// Brings `cell` of `folder` in.
    ///
    /// It uses what was prepared ahead if that still [stands for](Self::stands_for) the texts.
    /// Returns the roots that came, the file's digest if a file came, and whether the cell came as
    /// prepared.
    ///
    /// Fails like [`scene_text`](Self::scene_text), [`load_assets_of`](Self::load_assets_of),
    /// [`World::parse_scene`] and [`World::enter_cell`](WorldCellsInternal::enter_cell), and then
    /// brings nothing in. The cell's path begins the message.
    fn enter_cell(
        &mut self,
        folder: &str,
        cell: Cell,
        source: Option<CellSource>,
    ) -> Result<(usize, Option<u64>, bool)> {
        let path = format!("{folder}/{cell}.ron");
        let now = self.world.now();
        let prepared_entry = self.scene.cells.preparing.cells.remove(&cell);
        let prepared_folder = prepared_entry.as_ref().map(|prep| prep.folder.clone());
        let prepared = match prepared_entry {
            Some(Prep {
                stage: Stage::Ready(Ok(prepared)),
                ..
            }) => Some(*prepared),
            _ => None,
        };
        let state = self.world.resource::<CellState>();
        let came = state.is_some_and(|state| state.files.contains_key(&cell));
        let kept = state.and_then(|state| state.kept.get(&cell)).cloned();
        let kept = kept.unwrap_or_default();
        let named = |error: Error| {
            let message = format!("{path}:{error}");
            error.with_message(message)
        };
        let source = source.filter(|_| !came);
        if let Some(prepared) = prepared
            && self.stands_for(&prepared, folder, cell, &path, source.as_ref(), &kept)
        {
            let hold = self.hold_of_entering(&prepared.entering);
            if self.hold_all_live(&hold) {
                let file = prepared.file;
                match self
                    .world
                    .enter_cell(cell, prepared.entering)
                    .map_err(named)
                {
                    Ok(roots) => {
                        self.scene
                            .cells
                            .assets
                            .install_live(folder, cell, hold, now);
                        if let Some(pf) = prepared_folder {
                            self.scene.cells.assets.release_preparing(&pf, cell, now);
                        }
                        return Ok((roots, file, true));
                    }
                    Err(error) => {
                        if let Some(pf) = prepared_folder {
                            self.scene.cells.assets.release_preparing(&pf, cell, now);
                        }
                        self.scene
                            .cells
                            .evicted_texts
                            .push((folder.to_owned(), cell));
                        return Err(error);
                    }
                }
            }
        }
        let file = match source {
            Some(source) => match self.source_text(folder, cell, Some(source)) {
                Ok(text) => Some(text),
                Err(error) => {
                    if let Some(pf) = prepared_folder {
                        self.scene.cells.assets.release_preparing(&pf, cell, now);
                    }
                    self.scene
                        .cells
                        .evicted_texts
                        .push((folder.to_owned(), cell));
                    return Err(error);
                }
            },
            None => None,
        };
        let (tex_before, model_before, _, _) = self.project.assets.counts();
        let load_res = self.load_cell_assets(
            &path,
            file.iter()
                .map(|text| &**text)
                .chain(kept.texts.iter().map(|kept| &*kept.text)),
        );
        if let Err(error) = load_res {
            self.queue_unreferenced_since(tex_before, model_before, now);
            if let Some(pf) = prepared_folder {
                self.scene.cells.assets.release_preparing(&pf, cell, now);
            }
            self.scene
                .cells
                .evicted_texts
                .push((folder.to_owned(), cell));
            return Err(error);
        }
        let parse = |text: &str| self.world.parse_scene(text).map_err(named);
        let came_as = match &file {
            Some(text) if kept.texts.is_empty() => cells::came_as(&self.world, text),
            _ => None,
        };
        let parsed_file = match file
            .as_deref()
            .map(|text| Ok((text_digest(text), parse(text)?)))
            .transpose()
        {
            Ok(parsed) => parsed,
            Err(error) => {
                self.queue_unreferenced_since(tex_before, model_before, now);
                if let Some(pf) = prepared_folder {
                    self.scene.cells.assets.release_preparing(&pf, cell, now);
                }
                self.scene
                    .cells
                    .evicted_texts
                    .push((folder.to_owned(), cell));
                return Err(error);
            }
        };
        let parsed_kept = match kept
            .texts
            .iter()
            .map(|kept| parse(&kept.text))
            .collect::<Result<Vec<_>>>()
        {
            Ok(parsed) => parsed,
            Err(error) => {
                self.queue_unreferenced_since(tex_before, model_before, now);
                if let Some(pf) = prepared_folder {
                    self.scene.cells.assets.release_preparing(&pf, cell, now);
                }
                self.scene
                    .cells
                    .evicted_texts
                    .push((folder.to_owned(), cell));
                return Err(error);
            }
        };
        let entering = Entering {
            file: parsed_file,
            kept: parsed_kept,
            came_as,
        };
        let hold = self.hold_of_entering(&entering);
        let file = entering.file.as_ref().map(|&(digest, _)| digest);
        match self.world.enter_cell(cell, entering).map_err(named) {
            Ok(roots) => {
                self.scene
                    .cells
                    .assets
                    .install_live(folder, cell, hold, now);
                if let Some(pf) = prepared_folder {
                    self.scene.cells.assets.release_preparing(&pf, cell, now);
                }
                self.queue_unreferenced_since(tex_before, model_before, now);
                Ok((roots, file, false))
            }
            Err(error) => {
                self.queue_unreferenced_since(tex_before, model_before, now);
                if let Some(pf) = prepared_folder {
                    self.scene.cells.assets.release_preparing(&pf, cell, now);
                }
                self.scene
                    .cells
                    .evicted_texts
                    .push((folder.to_owned(), cell));
                Err(error)
            }
        }
    }

    /// Whether `prepared`, cell `path`'s, was parsed from the texts the cell would bring in now.
    ///
    /// Those texts are `source`'s, if the cell is yet to come in, and `kept`. Any of these since
    /// the preparing makes it stale: a save of the file, a file made for a made cell, or a root
    /// left in the cell.
    fn stands_for(
        &mut self,
        prepared: &Prepared,
        folder: &str,
        cell: Cell,
        path: &str,
        source: Option<&CellSource>,
        kept: &Kept,
    ) -> bool {
        let kept = kept.texts.iter().map(|kept| kept.digest);
        if !prepared.kept.iter().copied().eq(kept)
            || prepared.file.is_some() != source.is_some()
            || prepared.made != matches!(source, Some(CellSource::Made(_)))
        {
            return false;
        }
        match (prepared.file, source) {
            (Some(digest), Some(CellSource::File)) => {
                let verified = self
                    .scene
                    .cells
                    .listed_index(folder)
                    .is_some_and(|idx| idx.exact_folder() && idx.contains(cell));
                (self.scene_text_checked(path, !verified))
                    .is_ok_and(|text| text_digest(&text) == digest)
            }
            // The game makes a cell the same each time.
            _ => true,
        }
    }

    /// The text `cell` of `folder` comes in from, per `source`.
    ///
    /// The text is the file's ([`scene_text`](Self::scene_text)), or the game's making. A made
    /// cell's text is the file the run keeps of it, if any. A development build's save of a
    /// changed made cell writes such a file.
    ///
    /// Fails like `scene_text`, and with `scene.not_found` for a cell with neither a file nor a
    /// making.
    pub(crate) fn source_text(
        &mut self,
        folder: &str,
        cell: Cell,
        source: Option<CellSource>,
    ) -> Result<Arc<str>> {
        let path = format!("{folder}/{cell}.ron");
        let cached = (self.scene.scenes.cached.iter()).find(|file| file.author == path);
        match source {
            Some(CellSource::File) => {
                let verified = self
                    .scene
                    .cells
                    .listed_index(folder)
                    .is_some_and(|idx| idx.exact_folder() && idx.contains(cell));
                self.scene_text_checked(&path, !verified)
            }
            Some(CellSource::Made(_)) if let Some(file) = cached => Ok(Arc::clone(&file.text)),
            Some(CellSource::Made(made)) => Ok((made.text)(cell).into()),
            None => {
                let message = format!("there's no scene {path}, nor does the game make the cell");
                let about = About::default().path(&*path);
                Err(Error::new(codes::SCENE_NOT_FOUND, message).with_about(about))
            }
        }
    }

    /// Starts preparing `cell` of `folder` on a thread ([`Preparing`]).
    ///
    /// It prepares `source`'s text, if the cell is yet to come in, with the texts the cell keeps.
    fn start_preparing(&mut self, folder: &str, cell: Cell, source: Option<CellSource>) {
        let path = format!("{folder}/{cell}.ron");
        let verified = self
            .scene
            .cells
            .listed_index(folder)
            .is_some_and(|idx| idx.exact_folder() && idx.contains(cell));
        let named = !verified;
        let state = self.world.resource::<CellState>();
        let came = state.is_some_and(|state| state.files.contains_key(&cell));
        let kept = (state.and_then(|state| state.kept.get(&cell)))
            .map(|kept| {
                let texts = kept.texts.iter();
                texts
                    .map(|kept| (Arc::clone(&kept.text), kept.digest))
                    .collect()
            })
            .unwrap_or_default();
        let source = source.filter(|_| !came);
        let made = matches!(source, Some(CellSource::Made(_)));
        let read = source.map(|source| {
            let cached = (self.scene.scenes.cached.iter()).find(|file| file.author == path);
            let cached: Option<Arc<str>> = cached.map(|file| Arc::clone(&file.text));
            let (root, files, scene) = (
                self.project.root.clone(),
                self.project.files.clone(),
                path.clone(),
            );
            move || {
                if let Some(text) = cached {
                    return Ok(text);
                }
                if let CellSource::Made(made) = source {
                    return Ok((made.text)(cell).into());
                }
                let root = root.ok_or_else(|| no_root(&scene))?;
                let at = package::under(&root, &scene);
                Self::read_scene_text(&files, &root, &scene, &at, named).map(Arc::from)
            }
        });
        let world = self.world.scratch();
        let number = self.scene.cells.preparing.begin(cell, folder.to_owned());
        (self.scene.cells.preparing).read((cell, number), (path, made), read, kept, world);
    }

    /// Takes what the preparing threads have finished, and starts each cell's next stage.
    ///
    /// The stages are:
    ///
    /// - models' files read on threads;
    /// - the rest loaded here ([`load_assets_of`](Self::load_assets_of), none in a server's
    ///   session);
    /// - the texts parsed on a thread.
    ///
    /// A cell that was prepared, or couldn't be, logs `cells.prepared` at the debug level. A file
    /// read is kept like [`scene_text`](Self::scene_text) keeps it, unless the run has it.
    pub(crate) fn prepare_cells(&mut self) {
        while let Some(done) = self.scene.cells.preparing.take() {
            let started = Instant::now();
            let ready = match done {
                Finished::Read {
                    cell,
                    number,
                    texts,
                    missing,
                    parsed,
                } => {
                    let Some(prep_folder) = self
                        .scene
                        .cells
                        .preparing
                        .prep(cell, number)
                        .map(|prep| prep.folder.clone())
                    else {
                        continue;
                    };
                    // Only a file's text is cached: the game makes its own text again.
                    if let Ok(Texts {
                        path,
                        file: Some((text, _)),
                        made: false,
                        ..
                    }) = &texts
                        && let Some(root) = &self.project.root
                        && !(self.scene.scenes.cached.iter()).any(|file| file.author == *path)
                    {
                        let at = package::under(root, path);
                        let file = SceneFile::new(at, path.clone(), Arc::clone(text));
                        self.scene.scenes.cache(file);
                    }
                    let stage = match (texts, parsed) {
                        (Err(error), _) => Stage::Ready(Err(error)),
                        (Ok(_), Some(parsed)) => {
                            if let Ok(prepared) = &parsed {
                                let hold = self.hold_of_entering(&prepared.entering);
                                let now = self.world.now();
                                self.scene.cells.assets.install_preparing(
                                    &prep_folder,
                                    cell,
                                    hold,
                                    now,
                                );
                            }
                            Stage::Ready(parsed)
                        }
                        (Ok(texts), None) => self.load_for((cell, number), texts, &missing),
                    };
                    vec![(cell, number, stage)]
                }
                Finished::Model { path, read } => {
                    self.scene.cells.preparing.model_read(path.clone(), read);
                    let mut loaded = Vec::new();
                    for (&cell, prep) in &mut self.scene.cells.preparing.cells {
                        if let Stage::Loading { models, .. } = &mut prep.stage {
                            models.retain(|model| *model != path);
                            if models.is_empty() {
                                loaded.push(cell);
                            }
                        }
                    }
                    let mut stages = Vec::new();
                    for cell in loaded {
                        let prep =
                            (self.scene.cells.preparing.cells.get_mut(&cell)).expect("loading");
                        let Stage::Loading { texts, .. } =
                            mem::replace(&mut prep.stage, Stage::Parsing)
                        else {
                            unreachable!("loading, as found above");
                        };
                        let number = prep.number();
                        let stage = self.finish_loading((cell, number), texts);
                        stages.push((cell, number, stage));
                    }
                    stages
                }
                Finished::Parsed {
                    cell,
                    number,
                    parsed,
                } => {
                    if let Some(prep_folder) = self
                        .scene
                        .cells
                        .preparing
                        .prep(cell, number)
                        .map(|prep| prep.folder.clone())
                    {
                        let now = self.world.now();
                        match &parsed {
                            Ok(prepared) => {
                                let hold = self.hold_of_entering(&prepared.entering);
                                self.scene.cells.assets.install_preparing(
                                    &prep_folder,
                                    cell,
                                    hold,
                                    now,
                                );
                            }
                            Err(_) => {
                                self.scene
                                    .cells
                                    .assets
                                    .release_preparing(&prep_folder, cell, now);
                            }
                        }
                    }
                    vec![(cell, number, Stage::Ready(parsed))]
                }
            };
            let took = started.elapsed();
            for (cell, number, stage) in ready {
                let Some(prep) = self.scene.cells.preparing.prep(cell, number) else {
                    continue;
                };
                prep.main += took;
                prep.stage = stage;
                if let Stage::Ready(prepared) = &prep.stage {
                    debug!(
                        code = codes::CELLS_PREPARED.as_str(),
                        cell = %cell,
                        refused = prepared.as_ref().err().map(|error| error.code().as_str()),
                        ms = perf::millis(prep.started.elapsed()),
                        main_ms = perf::millis(prep.main),
                        "A cell was prepared to come in"
                    );
                }
            }
        }
        self.scene.cells.preparing.forget_models();
    }

    /// Reads the models among `missing` on threads and waits for them, then
    /// [`finish_loading`](Self::finish_loading).
    ///
    /// It goes straight to `finish_loading` if no model is to read, as in a server's session.
    fn load_for(
        &mut self,
        (cell, number): (Cell, u64),
        texts: Texts,
        missing: &[Asset<String>],
    ) -> Stage {
        let mut models = self.read_models(missing);
        models.retain(|file| self.scene.cells.preparing.reading(file));
        match models.is_empty() {
            true => self.finish_loading((cell, number), texts),
            false => Stage::Loading { texts, models },
        }
    }

    /// Reads the files of the models among `missing` on threads, for their adds to take, and gives
    /// those models' files. A server's session reads none.
    fn read_models(&mut self, missing: &[Asset<String>]) -> Vec<PathBuf> {
        let mut models = Vec::new();
        for asset in missing {
            // A shape has no file to read: `load_assets_of` makes it.
            let Asset::Model(name) = asset else {
                continue;
            };
            if Shape::named(name).is_some() {
                continue;
            }
            // `load_assets_of` reports what fails here, as it loads the assets.
            let Ok(path) = self.asset_path(name, "model", false) else {
                continue;
            };
            let file = match &self.project.root {
                Some(root) => root.join(&*path),
                None => PathBuf::from(&*path),
            };
            if self.session.served
                || self.project.assets.has(&asset.as_deref())
                || self.within_root(&path, &file).is_err()
            {
                continue;
            }
            (self.scene.cells.preparing).read_model(path, file.clone(), self.project.files.clone());
            models.push(file);
        }
        models
    }

    /// Reads on threads the files of the models that scene file `scene` names and the run lacks.
    ///
    /// The change to the scene ([`World::change_scene`](crate::World::change_scene)) then takes
    /// them as read, and holds up no frame to read them. What can't be read is the change's to
    /// refuse. A scene read ahead before and not changed to is let go.
    pub(crate) fn read_ahead(&mut self, scene: &str) {
        let text = match scene_files::scene_name(scene) {
            true => self.scene_text(scene),
            false => return,
        };
        self.share_assets();
        let missing = text.and_then(|text| self.world.scene_assets(&text));
        let ahead = self.read_models(&missing.unwrap_or_default());
        self.scene.cells.preparing.ahead = ahead;
    }

    /// Whether what [`read_ahead`](Self::read_ahead) last asked for is read.
    pub(crate) fn has_read_ahead(&mut self) -> bool {
        // While the world holds, no tick takes what the threads finished.
        self.prepare_cells();
        let preparing = &self.scene.cells.preparing;
        !(preparing.ahead.iter()).any(|path| preparing.reading(path))
    }

    /// Loads what `texts` name ([`load_assets_of`](Self::load_assets_of)), then parses the texts on
    /// a thread in a scratch world.
    ///
    /// If an asset doesn't load, the stage is ready with why.
    fn finish_loading(&mut self, (cell, number): (Cell, u64), texts: Texts) -> Stage {
        let folder = folder_of_path(&texts.path).to_owned();
        let now = self.world.now();
        let (tex_before, model_before, _, _) = self.project.assets.counts();
        if let Err(error) = self.load_cell_assets(&texts.path, texts.each()) {
            self.queue_unreferenced_since(tex_before, model_before, now);
            self.scene
                .cells
                .assets
                .release_preparing(&folder, cell, now);
            return Stage::Ready(Err(error));
        }
        let hold = self.new_handles_since(tex_before, model_before);
        if !hold.textures.is_empty() || !hold.models.is_empty() {
            self.scene
                .cells
                .assets
                .install_preparing(&folder, cell, hold, now);
        }
        self.share_assets();
        let world = self.world.scratch();
        (self.scene.cells.preparing).parse((cell, number), texts, world);
        Stage::Parsing
    }

    /// Whether the cells that [`enter_coming`](Self::enter_coming) brings in as the next tick
    /// starts are prepared.
    ///
    /// It runs [`prepare_cells`](Self::prepare_cells) and starts preparing the coming cells that
    /// aren't. True for a server's client, and when no cell is coming. A wait logs `cells.waited`
    /// at the debug level as it ends. Without threads, as in a test, each cell is prepared then
    /// and there.
    pub(crate) fn cells_ready(&mut self) -> bool {
        if self.session.client {
            return true;
        }
        // Runs every tick, so what's prepared ahead goes on from stage to stage.
        self.prepare_cells();
        let state = self.world.resource::<CellState>();
        let Some(coming) = state.map(|state| &state.coming).filter(|c| !c.is_empty()) else {
            return true;
        };
        let coming: Vec<Cell> = coming.iter().copied().collect();
        let unprepared = |cx: &Self| {
            let cells = &cx.scene.cells.preparing.cells;
            coming
                .iter()
                .copied()
                .filter(|cell| !cells.contains_key(cell))
                .collect::<Vec<_>>()
        };
        let unprepared = unprepared(self);
        if !unprepared.is_empty() {
            let Some((_, cells, _)) = self.world.world_cells() else {
                return true;
            };
            let folder = cells.folder.clone();
            let listed = (self.scene.cells).listed(
                self.project.root.as_deref(),
                &self.project.files,
                &folder,
            );
            for cell in unprepared {
                let source = self.scene.cells.source(&folder, &listed, cell);
                self.start_preparing(&folder, cell, source);
            }
            self.prepare_cells();
        }
        let preparing = &mut self.scene.cells.preparing;
        let ready = (coming.iter()).all(|cell| {
            let prep = preparing.cells.get(cell);
            matches!(prep.map(|prep| &prep.stage), Some(Stage::Ready(_)))
        });
        match (ready, preparing.waiting) {
            (true, Some(since)) => {
                preparing.waiting = None;
                debug!(
                    code = codes::CELLS_WAITED.as_str(),
                    cells = coming.len(),
                    ms = perf::millis(since.elapsed()),
                    "A tick waited for the cells it brings in to be prepared"
                );
            }
            (false, None) => preparing.waiting = Some(Instant::now()),
            _ => {}
        }
        ready
    }

    /// Warns, once a run, that cell `cell`'s roots couldn't be kept as text, with `error`.
    fn held(&mut self, cell: Cell, error: &Error) {
        if self.scene.cells.first(codes::CELLS_HELD, cell) {
            warn!(
                code = codes::CELLS_HELD.as_str(),
                cell = %cell,
                held = error.code().as_str(),
                "{error:#}; the cell's streamed roots stay in the world"
            );
        }
    }

    /// The owning [`Model`] if `texture` is one of a model's embedded `model#i` images.
    pub(crate) fn model_of_image(&self, texture: Texture) -> Option<Model> {
        self.project
            .loaded
            .made
            .iter()
            .enumerate()
            .find_map(|(index, made)| {
                made.images
                    .iter()
                    .any(|&(image, _)| image == texture)
                    .then(|| Model::new(index))
            })
    }

    /// Pins `texture` (and its baked sheet sub-textures, or its owning model for `model#i` images)
    /// so cell eviction never unloads it.
    pub(crate) fn pin_texture(&mut self, texture: Texture) {
        if let Some(model) = self.model_of_image(texture) {
            self.pin_model(model);
            return;
        }
        if self.project.assets.name(texture).is_none() {
            return;
        }
        self.scene.cells.assets.pin_texture(texture);
        let sheet = self
            .project
            .assets
            .sheet(texture)
            .map(|sheet| (sheet.normal, sheet.surface));
        if let Some((normal, surface)) = sheet {
            for sub in [normal, surface].into_iter().flatten() {
                if self.unremovable(sub).is_none() {
                    self.scene.cells.assets.pin_texture(sub);
                }
            }
        }
    }

    /// Pins `texture` unless assets are currently being loaded exclusively for a streamed cell.
    pub(crate) fn pin_texture_if_not_cell(&mut self, texture: Texture) {
        if !self.scene.cells.assets.loading_cell {
            self.pin_texture(texture);
        }
    }

    /// Pins `model` so cell eviction never unloads it.
    pub(crate) fn pin_model(&mut self, model: Model) {
        self.scene.cells.assets.pin_model(model);
    }

    /// Pins `model` unless assets are currently being loaded exclusively for a streamed cell.
    pub(crate) fn pin_model_if_not_cell(&mut self, model: Model) {
        if !self.scene.cells.assets.loading_cell {
            self.pin_model(model);
        }
    }

    /// Pins every texture and model referenced transitively by `prefab`.
    pub(crate) fn pin_prefab(&mut self, prefab: Prefab) {
        let mut refs = AssetRefs::default();
        refs.prefabs.push(prefab);
        self.pin_asset_refs(&mut refs);
    }

    fn pin_asset_refs(&mut self, refs: &mut AssetRefs) {
        self.world.expand_prefab_assets(refs);
        for &texture in &refs.textures {
            if !self.project.assets.removed(texture) {
                self.pin_texture(texture);
            }
        }
        for &model in &refs.models {
            if !self.project.assets.model_removed(model) {
                self.pin_model(model);
            }
        }
    }

    /// Pins every texture and model referenced by `roots` and their descendants, including
    /// transitive prefab references.
    pub(crate) fn pin_roots_assets(&mut self, roots: &[Entity]) {
        if roots.is_empty() {
            return;
        }
        let mut refs = AssetRefs::default();
        self.world.entities_referenced_assets(roots, &mut refs);
        self.pin_asset_refs(&mut refs);
    }

    /// Pins textures and models referenced by non-streamed roots in the context's world.
    pub(crate) fn pin_non_streamed_assets(&mut self) {
        let mut refs = AssetRefs::default();
        let mut mesh_ids = Vec::new();
        collect_non_streamed_assets(&self.world, &mut refs, &mut mesh_ids);
        self.pin_collected_non_streamed(refs, &mesh_ids);
    }

    /// Pins textures and models referenced by non-streamed roots in `world`.
    #[cfg(feature = "dev")]
    pub(crate) fn pin_non_streamed_in(&mut self, world: &World) {
        let mut refs = AssetRefs::default();
        let mut mesh_ids = Vec::new();
        collect_non_streamed_assets(world, &mut refs, &mut mesh_ids);
        self.pin_collected_non_streamed(refs, &mesh_ids);
    }

    fn pin_collected_non_streamed(&mut self, refs: AssetRefs, mesh_ids: &[u32]) {
        for texture in refs.textures {
            if !self.project.assets.removed(texture) {
                self.pin_texture(texture);
            }
        }
        for model in refs.models {
            if !self.project.assets.model_removed(model) {
                self.pin_model(model);
            }
        }
        if !mesh_ids.is_empty() {
            let live_meshes: HashSet<u32> = mesh_ids.iter().copied().collect();
            let models: Vec<Model> = self
                .project
                .loaded
                .made
                .iter()
                .enumerate()
                .filter_map(|(index, made)| {
                    let model = Model::new(index);
                    (!self.project.assets.model_removed(model)
                        && made
                            .meshes
                            .iter()
                            .any(|mesh| live_meshes.contains(&mesh.index())))
                    .then_some(model)
                })
                .collect();
            for model in models {
                self.pin_model(model);
            }
        }
    }

    fn normalize_refs(&self, refs: &mut AssetRefs) -> CellHold {
        self.world.expand_prefab_assets(refs);
        let mut hold = CellHold::default();
        hold.models.extend(refs.models.iter().copied());
        refs.textures.sort_unstable_by_key(|t| t.index());
        refs.textures.dedup();
        for &texture in &refs.textures {
            if let Some(owner) = self.model_of_image(texture) {
                hold.models.push(owner);
                continue;
            }
            if self.project.assets.name(texture).is_none() {
                continue;
            }
            hold.textures.push(texture);
            if let Some(sheet) = self.project.assets.sheet(texture) {
                for sub in [sheet.normal, sheet.surface].into_iter().flatten() {
                    if self.unremovable(sub).is_none() {
                        hold.textures.push(sub);
                    }
                }
            }
        }
        hold.textures.sort_unstable_by_key(|t| t.index());
        hold.textures.dedup();
        hold.models.sort_unstable_by_key(|m| m.index());
        hold.models.dedup();
        hold
    }

    fn hold_of_entering(&self, entering: &Entering) -> CellHold {
        let mut refs = AssetRefs::default();
        if let Some((_, parsed)) = &entering.file {
            parsed.referenced_assets(&self.world, &mut refs);
        }
        for parsed in &entering.kept {
            parsed.referenced_assets(&self.world, &mut refs);
        }
        self.normalize_refs(&mut refs)
    }

    fn hold_all_live(&self, hold: &CellHold) -> bool {
        hold.textures
            .iter()
            .all(|&t| !self.project.assets.removed(t))
            && hold
                .models
                .iter()
                .all(|&m| !self.project.assets.model_removed(m))
    }

    fn new_handles_since(&self, tex_before: usize, model_before: usize) -> CellHold {
        let (tex_after, model_after, _, _) = self.project.assets.counts();
        let mut refs = AssetRefs::default();
        for index in tex_before..tex_after {
            if let Some(texture) = self.project.assets.texture_at(index as u32) {
                refs.textures.push(texture);
            }
        }
        for index in model_before..model_after {
            let model = Model::new(index);
            if !self.project.assets.model_removed(model) {
                refs.models.push(model);
            }
        }
        self.normalize_refs(&mut refs)
    }

    fn queue_unreferenced_since(
        &mut self,
        tex_before: usize,
        model_before: usize,
        evicted_at: u64,
    ) {
        let hold = self.new_handles_since(tex_before, model_before);
        for texture in hold.textures {
            self.scene
                .cells
                .assets
                .queue_texture_if_unpinned(texture, evicted_at);
        }
        for model in hold.models {
            self.scene
                .cells
                .assets
                .queue_model_if_unpinned(model, evicted_at);
        }
    }

    fn load_cell_assets<'a>(
        &mut self,
        path: &str,
        texts: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        let was = self.scene.cells.assets.loading_cell;
        self.scene.cells.assets.loading_cell = true;
        let mut result = Ok(());
        for text in texts {
            if let Err(error) = self.load_assets_of(path, text) {
                result = Err(error);
                break;
            }
        }
        self.scene.cells.assets.loading_cell = was;
        result
    }

    /// Rebuilds live cell asset refcounts to match the current world after a restore, stop, or
    /// rollback rewind.
    pub(crate) fn resync_cell_assets(&mut self) {
        let now = self.world.now();
        for (&cell, prep) in &self.scene.cells.preparing.cells {
            self.scene
                .cells
                .evicted_texts
                .push((prep.folder.clone(), cell));
        }
        self.scene.cells.preparing.cells.clear();

        let mut old_textures: Vec<Texture> = Vec::new();
        let mut old_models: Vec<Model> = Vec::new();
        let live = mem::take(&mut self.scene.cells.assets.live);
        for ((folder, cell), hold) in live {
            self.scene.cells.evicted_texts.push((folder, cell));
            old_textures.extend(hold.textures);
            old_models.extend(hold.models);
        }
        let preparing = mem::take(&mut self.scene.cells.assets.preparing);
        for ((folder, cell), hold) in preparing {
            self.scene.cells.evicted_texts.push((folder, cell));
            old_textures.extend(hold.textures);
            old_models.extend(hold.models);
        }
        let assets = &mut self.scene.cells.assets;
        old_textures.extend(assets.pending_textures.drain(..).map(|(t, _)| t));
        old_textures.append(&mut assets.deferred_textures);
        old_models.extend(assets.pending_models.drain(..).map(|(m, _)| m));
        old_models.append(&mut assets.deferred_models);
        assets.texture_refs.clear();
        assets.model_refs.clear();
        assets.last_deferred = None;

        if let Some((_, cells, _)) = self.world.world_cells()
            && cells.size.is_finite()
            && cells.size > 0.0
        {
            let folder = cells.folder.clone();
            let size = cells.size;
            let cells_in: Vec<Cell> = self
                .world
                .resource::<CellState>()
                .map(|state| state.cells_in.iter().copied().collect())
                .unwrap_or_default();
            if !cells_in.is_empty() {
                let mut roots = Vec::new();
                self.world.streamed_roots(size, &mut roots);
                let mut refs = AssetRefs::default();
                let mut cell_roots = Vec::new();
                for cell in cells_in {
                    let from = roots.partition_point(|&(other, ..)| other < cell);
                    let to = roots.partition_point(|&(other, ..)| other <= cell);
                    cell_roots.clear();
                    cell_roots.extend(roots[from..to].iter().map(|&(.., root)| root));
                    refs.clear();
                    self.world
                        .entities_referenced_assets(&cell_roots, &mut refs);
                    let hold = self.normalize_refs(&mut refs);
                    self.scene.cells.assets.inc_hold(&hold);
                    self.scene
                        .cells
                        .assets
                        .live
                        .insert((folder.clone(), cell), hold);
                }
            }
        }

        old_textures.sort_unstable_by_key(|t| t.index());
        old_textures.dedup();
        old_models.sort_unstable_by_key(|m| m.index());
        old_models.dedup();
        for texture in old_textures {
            if !self.project.assets.removed(texture) {
                self.scene
                    .cells
                    .assets
                    .queue_texture_if_unpinned(texture, now);
            }
        }
        for model in old_models {
            if !self.project.assets.model_removed(model) {
                self.scene.cells.assets.queue_model_if_unpinned(model, now);
            }
        }
    }

    fn current_lives(&self) -> u64 {
        let lives = self.world.lives_count();
        #[cfg(feature = "dev")]
        let lives = match &self.dev.edited {
            Some(edited) => lives.wrapping_add(edited.world.lives_count()),
            None => lives,
        };
        #[cfg(feature = "dev")]
        let lives = (self.dev.kept.iter()).fold(lives, |lives, kept| {
            lives.wrapping_add(kept.world.lives_count())
        });
        lives
    }

    fn deferred_stale(&self, final_world: Option<&World>) -> bool {
        let assets = &self.scene.cells.assets;
        if assets.deferred_textures.is_empty() && assets.deferred_models.is_empty() {
            return false;
        }
        let Some(stamp) = assets.last_deferred else {
            return true;
        };
        if self.current_lives() != stamp.lives
            || self.world.version() != stamp.version
            || self.world.any_changed_since(stamp.change_tick)
        {
            return true;
        }
        #[cfg(feature = "dev")]
        {
            let edited_stale = match (&self.dev.edited, stamp.edited) {
                (Some(edited), Some((ver, tick))) => {
                    edited.world.version() != ver || edited.world.any_changed_since(tick)
                }
                (None, None) => false,
                _ => true,
            };
            if edited_stale {
                return true;
            }
        }
        let final_key = final_world.map(|w| (w.serial(), w.version().1, w.now()));
        final_key != stamp.final_world
    }

    fn update_deferred_stamp(&mut self, final_world: Option<&World>) {
        if self.scene.cells.assets.deferred_textures.is_empty()
            && self.scene.cells.assets.deferred_models.is_empty()
        {
            self.scene.cells.assets.last_deferred = None;
            return;
        }
        let lives = self.current_lives();
        let version = self.world.version();
        let change_tick = self.world.take_change_tick();
        #[cfg(feature = "dev")]
        let edited = self
            .dev
            .edited
            .as_ref()
            .map(|edited| (edited.world.version(), edited.world.take_change_tick()));
        let final_world = final_world.map(|w| (w.serial(), w.version().1, w.now()));
        self.scene.cells.assets.last_deferred = Some(DeferredStamp {
            lives,
            version,
            change_tick,
            #[cfg(feature = "dev")]
            edited,
            final_world,
        });
    }

    /// Evicts cached scene texts and unloads unreferenced cell GPU assets once ticks are final.
    pub(crate) fn reclaim_evicted_cells(&mut self) {
        self.reclaim_evicted_cells_before(None, None);
    }

    /// Evicts cached scene texts and unloads unreferenced cell GPU assets settled before
    /// `settled_tick`, preserving anything still referenced by `final_world` or `Rewind` history.
    pub(crate) fn reclaim_evicted_cells_before(
        &mut self,
        settled_tick: Option<u64>,
        final_world: Option<&World>,
    ) {
        let has_deferred = self.deferred_stale(final_world);
        if self.scene.cells.evicted_texts.is_empty()
            && self.scene.cells.assets.pending_textures.is_empty()
            && self.scene.cells.assets.pending_models.is_empty()
            && !has_deferred
        {
            return;
        }
        let _zone = gg_core::zone!();

        if !self.scene.cells.evicted_texts.is_empty() {
            let mut evicted = mem::take(&mut self.scene.cells.evicted_texts);
            let mut kept_evicted: Vec<(String, Cell)> = Vec::new();
            let active = self
                .world
                .world_cells()
                .map(|(_, cells, _)| (cells.folder.clone(), cells.size));
            let final_active = final_world
                .and_then(|world| world.world_cells())
                .map(|(_, cells, _)| (cells.folder.clone(), cells.size));
            #[cfg(feature = "dev")]
            let mut live_roots = Vec::new();
            #[cfg(feature = "dev")]
            if let Some((_, size)) = &active
                && size.is_finite()
                && *size > 0.0
            {
                self.world.streamed_roots(*size, &mut live_roots);
            }
            #[cfg(feature = "dev")]
            let mut final_roots = Vec::new();
            #[cfg(feature = "dev")]
            if let (Some(fw), Some((_, size))) = (final_world, &final_active)
                && size.is_finite()
                && *size > 0.0
            {
                fw.streamed_roots(*size, &mut final_roots);
            }
            for (folder, cell) in evicted.drain(..) {
                let matches_active = active
                    .as_ref()
                    .is_some_and(|(active_folder, _)| active_folder == &folder);
                let in_world = matches_active
                    && self.world.resource::<CellState>().is_some_and(|state| {
                        state.cells_in.contains(&cell) || state.coming.contains(&cell)
                    });
                let in_preparing = self
                    .scene
                    .cells
                    .preparing
                    .cells
                    .get(&cell)
                    .is_some_and(|prep| prep.folder == folder);
                #[cfg(feature = "dev")]
                let has_live_root = matches_active
                    && live_roots
                        .binary_search_by_key(&cell, |&(root_cell, ..)| root_cell)
                        .is_ok();
                #[cfg(not(feature = "dev"))]
                let has_live_root = false;
                if in_world || in_preparing || has_live_root {
                    continue;
                }
                let matches_final = final_active
                    .as_ref()
                    .is_some_and(|(active_folder, _)| active_folder == &folder);
                let in_final_world = matches_final
                    && final_world
                        .and_then(|world| world.resource::<CellState>())
                        .is_some_and(|state| {
                            state.cells_in.contains(&cell) || state.coming.contains(&cell)
                        });
                #[cfg(feature = "dev")]
                let has_final_root = matches_final
                    && final_roots
                        .binary_search_by_key(&cell, |&(root_cell, ..)| root_cell)
                        .is_ok();
                #[cfg(not(feature = "dev"))]
                let has_final_root = false;
                if in_final_world || has_final_root {
                    if !kept_evicted.iter().any(|(f, c)| *c == cell && f == &folder) {
                        kept_evicted.push((folder, cell));
                    }
                    continue;
                }
                let author = format!("{folder}/{cell}.ron");
                self.scene.scenes.evict_cached(&author);
                #[cfg(feature = "dev")]
                if self.dev.edited.is_none() {
                    self.scene.scenes.dev.evict_cell_baseline(cell);
                }
            }
            self.scene.cells.evicted_texts = kept_evicted;
        }

        let rewind_oldest = match (
            crate::rewind::oldest_tick(&self.world),
            final_world.and_then(crate::rewind::oldest_tick),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let bound = match (rewind_oldest, settled_tick) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        let mut candidate_textures: Vec<(Texture, bool)> = Vec::new();
        let mut candidate_models: Vec<(Model, bool)> = Vec::new();

        {
            let cell_assets = &mut self.scene.cells.assets;
            let proj_assets = &self.project.assets;
            let mut kept_pending = Vec::new();
            for (texture, evicted_at) in cell_assets.pending_textures.drain(..) {
                let idx = texture.index();
                if cell_assets.pinned_textures.contains(&idx)
                    || cell_assets.texture_refs.contains_key(&idx)
                    || proj_assets.removed(texture)
                {
                    continue;
                }
                if bound.is_none_or(|limit| evicted_at < limit) {
                    if !candidate_textures.iter().any(|&(t, _)| t == texture) {
                        candidate_textures.push((texture, false));
                    }
                } else {
                    kept_pending.push((texture, evicted_at));
                }
            }
            cell_assets.pending_textures = kept_pending;

            let mut kept_pending_models = Vec::new();
            for (model, evicted_at) in cell_assets.pending_models.drain(..) {
                if cell_assets.pinned_models.contains(&model)
                    || cell_assets.model_refs.contains_key(&model)
                    || proj_assets.model_removed(model)
                {
                    continue;
                }
                if bound.is_none_or(|limit| evicted_at < limit) {
                    if !candidate_models.iter().any(|&(m, _)| m == model) {
                        candidate_models.push((model, false));
                    }
                } else {
                    kept_pending_models.push((model, evicted_at));
                }
            }
            cell_assets.pending_models = kept_pending_models;

            if has_deferred {
                for texture in cell_assets.deferred_textures.drain(..) {
                    let idx = texture.index();
                    if cell_assets.pinned_textures.contains(&idx)
                        || cell_assets.texture_refs.contains_key(&idx)
                        || proj_assets.removed(texture)
                    {
                        continue;
                    }
                    if !candidate_textures.iter().any(|&(t, _)| t == texture) {
                        candidate_textures.push((texture, true));
                    }
                }
                for model in cell_assets.deferred_models.drain(..) {
                    if cell_assets.pinned_models.contains(&model)
                        || cell_assets.model_refs.contains_key(&model)
                        || proj_assets.model_removed(model)
                    {
                        continue;
                    }
                    if !candidate_models.iter().any(|&(m, _)| m == model) {
                        candidate_models.push((model, true));
                    }
                }
            }
        }

        if candidate_textures.is_empty() && candidate_models.is_empty() {
            if has_deferred {
                self.update_deferred_stamp(final_world);
            }
            return;
        }

        let mut scan = mem::take(&mut self.scene.cells.assets.scan);
        scan.clear();
        self.world.live_referenced_assets(&mut scan);
        #[cfg(feature = "dev")]
        if let Some(edited) = &self.dev.edited {
            edited.world.live_referenced_assets(&mut scan);
        }
        #[cfg(feature = "dev")]
        for kept in &self.dev.kept {
            kept.world.live_referenced_assets(&mut scan);
        }
        if let Some(final_world) = final_world {
            final_world.live_referenced_assets(&mut scan);
        }
        self.world.expand_prefab_assets(&mut scan);
        let mut live_textures: HashSet<u32> = HashSet::new();
        let mut live_models: HashSet<Model> = HashSet::new();
        for &model in &scan.models {
            live_models.insert(model);
        }
        for &texture in &scan.textures {
            if !live_textures.insert(texture.index()) {
                continue;
            }
            if let Some(owner) = self.model_of_image(texture) {
                live_models.insert(owner);
                continue;
            }
            if let Some(sheet) = self.project.assets.sheet(texture) {
                for sub in [sheet.normal, sheet.surface].into_iter().flatten() {
                    live_textures.insert(sub.index());
                }
            }
        }
        self.scene.cells.assets.scan = scan;

        if !candidate_models.is_empty() {
            let mut live_meshes: HashSet<u32> = HashSet::new();
            for draw in self.world.query::<&MeshDraw>() {
                live_meshes.insert(draw.parts().0);
            }
            #[cfg(feature = "dev")]
            if let Some(edited) = &self.dev.edited {
                for draw in edited.world.query::<&MeshDraw>() {
                    live_meshes.insert(draw.parts().0);
                }
            }
            #[cfg(feature = "dev")]
            for kept in &self.dev.kept {
                for draw in kept.world.query::<&MeshDraw>() {
                    live_meshes.insert(draw.parts().0);
                }
            }
            if let Some(final_world) = final_world {
                for draw in final_world.query::<&MeshDraw>() {
                    live_meshes.insert(draw.parts().0);
                }
            }
            if !live_meshes.is_empty() {
                for &(model, _) in &candidate_models {
                    if let Some(made) = self.project.loaded.made.get(model.index())
                        && made
                            .meshes
                            .iter()
                            .any(|mesh| live_meshes.contains(&mesh.index()))
                    {
                        live_models.insert(model);
                    }
                }
            }
        }

        let now = self.world.now();

        candidate_textures.sort_unstable_by_key(|&(t, _)| t.index());
        for (texture, from_deferred) in candidate_textures {
            let idx = texture.index();
            if self.scene.cells.assets.pinned_textures.contains(&idx)
                || self.scene.cells.assets.texture_refs.contains_key(&idx)
                || self.project.assets.removed(texture)
                || self.unremovable(texture).is_some()
            {
                continue;
            }
            if live_textures.contains(&idx) {
                if !self.scene.cells.assets.deferred_textures.contains(&texture) {
                    self.scene.cells.assets.deferred_textures.push(texture);
                }
            } else if from_deferred && rewind_oldest.is_some() {
                self.scene
                    .cells
                    .assets
                    .queue_texture_if_unpinned(texture, now);
            } else {
                self.drop_texture(texture, true);
            }
        }

        candidate_models.sort_unstable_by_key(|&(m, _)| m.index());
        for (model, from_deferred) in candidate_models {
            if self.scene.cells.assets.pinned_models.contains(&model)
                || self.scene.cells.assets.model_refs.contains_key(&model)
                || self.project.assets.model_removed(model)
            {
                continue;
            }
            if live_models.contains(&model) {
                if !self.scene.cells.assets.deferred_models.contains(&model) {
                    self.scene.cells.assets.deferred_models.push(model);
                }
            } else if from_deferred && rewind_oldest.is_some() {
                self.scene.cells.assets.queue_model_if_unpinned(model, now);
            } else {
                self.remove_model(model);
            }
        }

        self.update_deferred_stamp(final_world);
    }
}

fn collect_non_streamed_assets(world: &World, out: &mut AssetRefs, mesh_ids: &mut Vec<u32>) {
    let mut roots = Vec::new();
    if let Ok(entities) = world.entities(None) {
        for entity in entities {
            if world.parent(entity).ok().flatten().is_none()
                && world.get::<cells::Streamed>(entity).is_none()
            {
                roots.push(entity);
            }
        }
    }
    if roots.is_empty() {
        return;
    }
    world.entities_referenced_assets(&roots, out);
    world.expand_prefab_assets(out);
    if world.query::<&MeshDraw>().next().is_some() {
        let mut walk = roots;
        while let Some(entity) = walk.pop() {
            if let Some(draw) = world.get::<MeshDraw>(entity) {
                mesh_ids.push(draw.parts().0);
            }
            if let Ok(children) = world.children(entity) {
                walk.extend(children);
            }
        }
    }
}

fn folder_of_path(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(folder, _)| folder)
}

/// The least radius of the viewport's viewpoint as a streaming source while the run is stopped
/// ([`Context::stream_stopped`]).
///
/// It's a [`StreamingSource`](cells::StreamingSource)'s default radius.
#[cfg(feature = "dev")]
const VIEWED_RADIUS: f32 = 512.0;

/// The roots in `cell`, from `roots` sorted by cell.
fn roots_of(roots: &[(Cell, Entity)], cell: Cell) -> Vec<Entity> {
    let from = roots.partition_point(|&(other, _)| other < cell);
    let to = roots.partition_point(|&(other, _)| other <= cell);
    roots[from..to].iter().map(|&(_, root)| root).collect()
}
