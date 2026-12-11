//! Streaming the world's cells in and out, and preparing them off the main thread.

use std::collections::BTreeMap;
use std::mem;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use gg_core::{Error, Result};
use gg_diag::About;
use tracing::{debug, warn};

use super::Context;
use super::world::no_root;
#[cfg(feature = "dev")]
use crate::World;
use crate::assets::Asset;
use crate::cells::{
    self, Cell, CellSource, CellState, Entering, Finished, Kept, MadeCells, Prep, Prepared, Stage,
    Texts, WorldCellsInternal,
};
#[cfg(doc)]
use crate::cells::{CellRun, Preparing};
use crate::codes;
use crate::ecs::text_digest;
use crate::package;
use crate::perf;
use crate::scene_files::{self, SceneFile};
use crate::{Entity, Shape};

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
        (run.preparing.cells).retain(|cell, _| plan.nearby.binary_search(cell).is_ok());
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
            match self.world.keep_cell(cell, &roots, true) {
                Ok(roots) => debug!(
                    code = codes::CELLS_LEFT.as_str(),
                    cell = %cell,
                    roots,
                    ms = perf::millis(started.elapsed()),
                    "A cell went out"
                ),
                Err(error) => self.held(cell, &error),
            }
        }
        let mut strays = plan.strays.iter().map(|&(cell, _)| cell).peekable();
        while let Some(cell) = strays.next() {
            while strays.next_if_eq(&cell).is_some() {}
            let roots = of(&plan.strays, cell);
            match self.world.keep_cell(cell, &roots, false) {
                // What was prepared stands for what the cell kept before, so it's dropped.
                Ok(_) => drop(self.scene.cells.preparing.cells.remove(&cell)),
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
        let (preparing, world) = (&mut self.scene.cells.preparing.cells, &self.world);
        preparing.retain(|cell, _| plan.nearby.binary_search(cell).is_ok() || coming(cell, world));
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
        let mut all: Vec<Cell> = (listed.iter())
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
            let file = listed.binary_search(&cell).is_ok();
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
        self.world.empty_cells();
        self.scene.cells.preparing.cells.clear();
        self.scene.cells.held = Default::default();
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
        let prepared = match self.scene.cells.preparing.cells.remove(&cell) {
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
            && self.stands_for(&prepared, &path, source.as_ref(), &kept)
        {
            let file = prepared.file;
            let roots = self
                .world
                .enter_cell(cell, prepared.entering)
                .map_err(named)?;
            return Ok((roots, file, true));
        }
        let file = match source {
            Some(source) => Some(self.source_text(folder, cell, Some(source))?),
            None => None,
        };
        let texts = file.iter().map(String::as_str);
        for text in texts.chain(kept.texts.iter().map(|kept| &*kept.text)) {
            self.load_assets_of(&path, text)?;
        }
        let parse = |text: &str| self.world.parse_scene(text).map_err(named);
        let came_as = match &file {
            Some(text) if kept.texts.is_empty() => cells::came_as(&self.world, text),
            _ => None,
        };
        let file = file
            .as_deref()
            .map(|text| Ok((text_digest(text), parse(text)?)));
        let entering = Entering {
            file: file.transpose()?,
            kept: kept
                .texts
                .iter()
                .map(|kept| parse(&kept.text))
                .collect::<Result<_>>()?,
            came_as,
        };
        let file = entering.file.as_ref().map(|&(digest, _)| digest);
        let roots = self.world.enter_cell(cell, entering).map_err(named)?;
        Ok((roots, file, false))
    }

    /// Whether `prepared`, cell `path`'s, was parsed from the texts the cell would bring in now.
    ///
    /// Those texts are `source`'s, if the cell is yet to come in, and `kept`. Any of these since
    /// the preparing makes it stale: a save of the file, a file made for a made cell, or a root
    /// left in the cell.
    fn stands_for(
        &mut self,
        prepared: &Prepared,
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
                (self.scene_text(path)).is_ok_and(|text| text_digest(&text) == digest)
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
    ) -> Result<String> {
        let path = format!("{folder}/{cell}.ron");
        let cached = (self.scene.scenes.cached.iter()).find(|file| file.author == path);
        match source {
            Some(CellSource::File) => self.scene_text(&path),
            Some(CellSource::Made(_)) if let Some(file) = cached => Ok(file.text.to_string()),
            Some(CellSource::Made(made)) => Ok((made.text)(cell)),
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
                Self::read_scene_text(&files, &root, &scene, &at, true).map(Arc::from)
            }
        });
        let world = self.world.scratch();
        let number = self.scene.cells.preparing.begin(cell);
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
                    if self.scene.cells.preparing.prep(cell, number).is_none() {
                        continue;
                    }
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
                        let file = SceneFile::new(at, path.clone(), text.to_string());
                        self.scene.scenes.cache(file);
                    }
                    let stage = match (texts, parsed) {
                        (Err(error), _) => Stage::Ready(Err(error)),
                        (Ok(_), Some(parsed)) => Stage::Ready(parsed),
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
                } => vec![(cell, number, Stage::Ready(parsed))],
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
        for text in texts.each() {
            if let Err(error) = self.load_assets_of(&texts.path, text) {
                return Stage::Ready(Err(error));
            }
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
