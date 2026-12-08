//! The view's frames, as the game renders them, and the viewport the editor keeps with the game.

use std::ops::ControlFlow;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gg_api::view::Reader;
use gg_engine::api::{api_viewpoint, engine_viewpoint};
use gg_engine::egui::{self, Align2};
use gg_engine::grid::Plane;
use gg_engine::{Context, DevUi, EntityId, Event, Viewpoint, Viewport};
use serde_json::json;
use tracing::info;

use crate::codes;
use crate::handles::Reading;
use crate::overlay::{self, Mode};
use crate::view::{OUTLINE, OUTLINE_WIDTH, ViewTools};
use crate::viewport::{Part, Parts};

use super::zoom::{Placed, Placing, STEP};
use super::{Game, Level, picked};

/// How many of the last frames the measures of the view's frames keep: 68 s at 240 fps.
const MEASURED: usize = 16_384;

/// What the editor's wanted parts of the viewport depend on.
///
/// Between updates, only the user changes these: the camera in charge, the editor's viewpoint, the
/// picks, and the toolbar's grid, plane, colliders, shown image and skipped passes.
#[derive(Clone, PartialEq)]
pub(super) struct Wants {
    pub(super) through: bool,
    pub(super) viewpoint: Viewpoint,
    pub(super) picks: Vec<EntityId>,
    pub(super) grid: bool,
    pub(super) plane: Plane,
    pub(super) colliders: bool,
    pub(super) view_mode: Option<gg_api::ViewMode>,
    pub(super) skip: Vec<gg_api::Pass>,
}

impl Game {
    /// Has the game render its view at `size`, the Viewport's size in pixels, and size what it
    /// draws in points by `scale`, the editor's pixels per point.
    ///
    /// The game renders in the shared memory if the view fits. Otherwise it renders in new memory a
    /// bit larger, so a drag that grows the view makes few new memories. A `view` asks the game to
    /// share the view through the new memory, once the last `view` asked is answered.
    pub(super) fn fit(&mut self, size: [u32; 2], scale: f32) {
        let Some(talker) = &self.talker else {
            return;
        };
        for reader in [&self.reader, &self.asked].into_iter().flatten() {
            reader.set_scale(scale);
        }
        // Past the largest side a frame has, the view shows as much as a frame does.
        let size = size.map(|side| side.min(gg_api::view::MAX_SIDE));
        let fits = self.reader.as_ref().is_some_and(|reader| reader.ask(size));
        if self.asked.is_some() || self.refused || fits {
            return;
        }
        let roomy = size.map(|side| side.next_multiple_of(256).min(gg_api::view::MAX_SIDE));
        match Reader::create(roomy[0], roomy[1]) {
            Ok(reader) => {
                let fits = reader.ask(size);
                reader.set_scale(scale);
                debug_assert!(fits, "the memory is as large as the frames asked");
                talker.ask("view", json!({"memory": reader.name()}));
                self.asked = Some(reader);
            }
            Err(error) => {
                let message = format!("can't make memory for a {size:?} view: {error}");
                self.log(Level::Error, message);
            }
        }
    }

    /// Takes the parts of the viewport `taken` sets, as another client set them.
    ///
    /// - The editor's camera adopts a viewpoint and drives the view. `null` turns the view back to
    ///   the game's camera. Either turn takes the grid with it, like the user's turn, unless
    ///   another client set the grid.
    /// - The Inspector picks an outline's entities. `null` unpicks.
    /// - The grid and the colliders set the toolbar's switches, and the grid sets its plane.
    /// - What the view shows and the passes it leaves out set the toolbar's choices.
    /// - The cap sets the settings' game frame rate limit, as the next update hands it on.
    pub(super) fn take_viewport(&mut self, taken: gg_api::ViewportSettings) {
        let toolbar = &mut self.view.toolbar;
        let through = toolbar.world_camera();
        match taken.viewpoint {
            Some(Some(viewpoint)) => {
                self.view.camera.adopt(&engine_viewpoint(&viewpoint));
                toolbar.set_world_camera(false);
            }
            Some(None) => toolbar.set_world_camera(true),
            None => {}
        }
        if toolbar.world_camera() != through {
            self.viewport_sync.follow(Part::Grid);
        }
        if let Some(outline) = taken.outline {
            let ids = outline.iter().flat_map(|outline| &outline.ids);
            let ids: Vec<EntityId> = ids.filter_map(|id| id.parse().ok()).collect();
            self.view.link.pick_all(&ids);
            self.took_pick = Some(ids);
        }
        if let Some(grid) = taken.grid {
            toolbar.grid = grid.is_some();
            if let Some(plane) = grid {
                toolbar.plane = engine_plane(plane);
            }
        }
        if let Some(colliders) = taken.colliders {
            toolbar.colliders = colliders == Some(true);
        }
        if let Some(view_mode) = taken.view_mode {
            toolbar.view_mode = view_mode;
        }
        if let Some(skip) = taken.skip {
            toolbar.skip = skip.unwrap_or_default();
        }
        if let Some(max_fps) = taken.max_fps {
            self.max_fps = max_fps;
        }
        if let Some(render_scale) = taken.render_scale {
            self.render_scale = render_scale;
        }
    }

    /// Shows the game's latest frame, if one came since.
    ///
    /// - The handles are hit against the viewpoint the frame was drawn from, while it projects.
    /// - The editor's camera adopts that viewpoint while the game's camera drives the view. In
    ///   Edit, the view may have turned to the game's camera only for that. If so, the view turns
    ///   to the editor's camera once a frame drew through the game's.
    /// - The viewport the frame drew with may have changed since the editor last read it.
    /// - The frame says how the game runs, as [`take_run`](Self::take_run) takes it.
    pub(super) fn take_frame(&mut self, cx: &mut Context) {
        let Some(reader) = &mut self.reader else {
            return;
        };
        let Some(frame) = reader.take() else {
            return;
        };
        let copying = Instant::now();
        cx.show_pixels(frame.size, |pixels| reader.read(pixels));
        // The Performance panel shows the game's frames first.
        if let Some(times) = &frame.times {
            cx.show_frame_times(times);
        }
        if let Some(run) = frame.run {
            self.take_run(run, true);
        }
        self.measures
            .add(frame.started, copying.elapsed(), frame.size);
        let seen = engine_viewpoint(&frame.viewpoint);
        self.seen = seen.projection.projects().then_some(seen);
        self.size = Some(frame.size);
        if self.view.toolbar.world_camera()
            && let Some(seen) = self.seen
        {
            self.view.camera.adopt(&seen);
            let edit = self.mode() == Mode::Edit && self.playing == 0;
            if self.view.toolbar.adopting()
                && edit
                && self
                    .viewport_sync
                    .through_games_camera(frame.viewport_revision)
            {
                self.view.toolbar.set_world_camera(false);
            }
        }
        self.viewport_sync.drew(frame.viewport_revision);
    }

    /// Where the view shows the game's last frame, in the main window's pixels, with the view at
    /// `view`.
    ///
    /// The frame shows from the view's top left, as large as the frame. The editor's camera and the
    /// handles read this as the view.
    pub(super) fn screen(&self, view: Option<Viewport>) -> Option<Viewport> {
        let (view, size) = view.zip(self.size)?;
        Some(Viewport {
            origin: view.origin,
            size,
        })
    }

    /// Where the view, `view` pixels in size, frames the play area with the editor at `scale`
    /// pixels a point ([`zoom`](super::zoom)).
    ///
    /// It frames while the view sees through the game's camera and the game has said its window's
    /// size. Otherwise the game renders at the view's size.
    pub(super) fn framed(&self, view: [u32; 2], scale: f32) -> Option<Placed> {
        let window = self.window.filter(|_| self.view.toolbar.world_camera())?;
        self.zoom.placed(view, window, scale)
    }

    /// Converts the main window's pixels to those of the frame the view shows, with the view at
    /// `view`, as this update placed it.
    pub(super) fn placing(&self, view: Option<Viewport>) -> Placing {
        let origin = view.map_or([0, 0], |view| view.origin);
        let placed = self.placed.map(|placed| (placed.at, placed.shown));
        // The frame shown, which may be older than the size asked.
        let size = (self.size).or(self.placed.map(|placed| placed.size));
        Placing::of(origin, placed, size.unwrap_or([1, 1]))
    }

    /// Zooms the framed view for Cmd+scroll (Ctrl+scroll off macOS), with the view at `view`.
    ///
    /// Returns `Break` for a zoom, which then goes to neither the game nor the view's tools.
    pub(super) fn zooms(
        &mut self,
        event: &Event<'_>,
        reading: &Reading,
        view: Option<Viewport>,
    ) -> ControlFlow<()> {
        let Event::Scroll(scroll) = *event else {
            return ControlFlow::Continue(());
        };
        let scale = reading.screen.scale;
        if !reading.command || self.placed.is_none() {
            return ControlFlow::Continue(());
        }
        let lines = scroll.lines(f64::from(scale));
        self.zoom_about(
            gg_engine::math::libm::pow(STEP, f64::from(lines)),
            reading.cursor,
            view,
            scale,
        );
        ControlFlow::Break(())
    }

    /// Zooms the framed view by `factor` about `cursor`, in the main window's pixels, with the view
    /// at `view`. Off the view, it zooms about the view's middle.
    fn zoom_about(
        &mut self,
        factor: f64,
        cursor: Option<[f64; 2]>,
        view: Option<Viewport>,
        scale: f32,
    ) {
        let (Some(view), Some(window)) = (view, self.window) else {
            return;
        };
        let middle = view.size.map(|side| f64::from(side) / 2.0);
        let at = cursor.map_or(middle, |at| {
            [0, 1].map(|axis| at[axis] - f64::from(view.origin[axis]))
        });
        self.zoom.zoom(factor, at, view.size, window, scale);
        self.placed = self.framed(view.size, scale);
    }

    /// Zooms for a touchpad's pinch over the view, and shows the zoom's readout at the view's
    /// bottom right while the view frames the play area. A click on the readout fits the frame.
    ///
    /// `view` is where the view is, and `scale` the editor's pixels a point.
    pub(super) fn show_zoom(&mut self, ui: &mut DevUi<'_>, view: Option<Viewport>, scale: f32) {
        if self.placed.is_none() {
            return;
        }
        let hovered = ui.view().is_some_and(|view| view.hovered());
        if hovered {
            let pinched: f32 = ui.egui().input(|input| {
                (input.events.iter())
                    .filter_map(|event| match *event {
                        egui::Event::Zoom(factor) => Some(factor),
                        _ => None,
                    })
                    .product()
            });
            if pinched != 1.0 {
                let cursor = ui.egui().input(|input| input.pointer.hover_pos());
                let cursor = cursor.map(|at| [f64::from(at.x * scale), f64::from(at.y * scale)]);
                self.zoom_about(f64::from(pinched), cursor, view, scale);
            }
        }
        let shown = (view.zip(self.window))
            .and_then(|(view, window)| self.zoom.shown_scale(view.size, window, scale));
        let Some(shown) = shown else {
            return;
        };
        let label = format!("{:.0}%", shown * 100.0);
        let tip = if cfg!(target_os = "macos") {
            "The play area at its window's size against its window's own pixels. Cmd+scroll or a \
             pinch over the view zooms; a click fits it to the view"
        } else {
            "The play area at its window's size against its window's own pixels. Ctrl+scroll or a \
             pinch over the view zooms; a click fits it to the view"
        };
        let zoom = &mut self.zoom;
        let at = egui::Vec2::new(-8.0, -8.0);
        ui.over_view("zoom", Align2::RIGHT_BOTTOM, at, |ui| {
            overlay::panel(ui.visuals()).show(ui, |ui| {
                let fits = zoom.fits();
                let button = egui::Button::selectable(!fits, label);
                if ui.add(button).on_hover_text(tip).clicked() {
                    zoom.fit();
                }
            });
        });
    }

    /// Tells the viewport sync which of its parts the user changed since the last update.
    ///
    /// `now` is what the wanted parts depend on now.
    ///
    /// - The viewpoint: the editor's camera moved while it drives the view (input, an ease or
    ///   flying), or the view turned to the editor's camera or back to the game's.
    /// - The outline: the picks changed, except to what the Inspector made of the picks the
    ///   viewport's outline asked for. That is the outline's entities, or none for IDs a read of
    ///   the game has found gone.
    /// - The grid: the view turned, or the toolbar's grid or plane changed.
    /// - The colliders, what the view shows and the passes it leaves out: the toolbar's choices
    ///   changed.
    pub(super) fn changes(&mut self, now: Wants) {
        let was = self.wants.clone();
        let turned = now.through != was.through;
        if turned || (!now.through && now.viewpoint != was.viewpoint) {
            self.viewport_sync.change(Part::Viewpoint);
        }
        // In the Inspector's pass that made the outline's pick, a user's pick counts as the
        // user's. A user's unpick there counts as the outline's.
        let took = self.took_pick.take();
        let taken = took.is_some_and(|asked| now.picks == asked || now.picks.is_empty());
        if now.picks != was.picks && !taken {
            self.viewport_sync.change(Part::Outline);
        }
        if turned || now.grid != was.grid || now.plane != was.plane {
            self.viewport_sync.change(Part::Grid);
        }
        if now.colliders != was.colliders {
            self.viewport_sync.change(Part::Colliders);
        }
        if now.view_mode != was.view_mode {
            self.viewport_sync.change(Part::ViewMode);
        }
        if now.skip != was.skip {
            self.viewport_sync.change(Part::Skip);
        }
    }

    /// Frames what the Entities panel asked to frame, like the view's F, once the link places every
    /// pick.
    ///
    /// Drops the ask if the active pick changes.
    pub(super) fn frame_asked(&mut self) {
        let link = &self.view.link;
        if let Some(asked) = link.framed() {
            self.framing = Some(asked);
        }
        let Some(asked) = self.framing else {
            return;
        };
        if link.picked() != Some(asked) {
            self.framing = None;
        } else if let Some(placed) = picked(link).filter(|placed| placed.entity == asked) {
            self.view.frame(&placed);
            self.framing = None;
        }
    }

    /// What the editor wants of the game's viewport, with the window at `scale` pixels a point.
    ///
    /// - The editor's camera's viewpoint, while it drives the view.
    /// - Every entity the Inspector has picked, outlined.
    /// - The toolbar's grid, while it's on and the editor's camera drives.
    /// - The colliders' outlines while their switch is on, or else whatever the game does.
    /// - What the toolbar has the view show, or else its light.
    /// - The passes the toolbar has the view leave out, if any.
    /// - The settings' game frame rate limit, if any.
    pub(super) fn wanted(&self, scale: f32) -> Parts {
        let ViewTools {
            camera,
            toolbar,
            link,
            ..
        } = &self.view;
        let driving = !toolbar.world_camera();
        let picks = link.picks();
        let outline = (!picks.is_empty()).then(|| gg_api::Outline {
            ids: picks.iter().map(EntityId::to_string).collect(),
            color: OUTLINE.to_array(),
            width: OUTLINE_WIDTH * scale,
        });
        Parts {
            viewpoint: driving.then(|| api_viewpoint(&camera.viewpoint())),
            outline,
            grid: (driving && toolbar.grid).then(|| api_plane(toolbar.plane)),
            colliders: toolbar.colliders.then_some(true),
            view_mode: toolbar.view_mode.clone(),
            skip: (!toolbar.skip.is_empty()).then(|| toolbar.skip.clone()),
            max_fps: self.max_fps,
            render_scale: self.render_scale,
        }
    }
}

/// What the wanted parts of the viewport depend on, as `view`'s tools have them.
pub(super) fn wants<T, F>(view: &ViewTools<T, F>) -> Wants {
    Wants {
        through: view.toolbar.world_camera(),
        viewpoint: view.camera.viewpoint(),
        picks: view.link.picks(),
        grid: view.toolbar.grid,
        plane: view.toolbar.plane,
        colliders: view.toolbar.colliders,
        view_mode: view.toolbar.view_mode.clone(),
        skip: view.toolbar.skip.clone(),
    }
}

/// `plane` as the tool API names it.
fn api_plane(plane: Plane) -> gg_api::Plane {
    match plane {
        Plane::XY => gg_api::Plane::Xy,
        Plane::XZ => gg_api::Plane::Xz,
        Plane::YZ => gg_api::Plane::Yz,
    }
}

/// The plane the tool API's `given` names.
fn engine_plane(given: gg_api::Plane) -> Plane {
    match given {
        gg_api::Plane::Xy => Plane::XY,
        gg_api::Plane::Xz => Plane::XZ,
        gg_api::Plane::Yz => Plane::YZ,
    }
}

/// What the editor measures of the last [`MEASURED`] frames it shows.
///
/// - Each frame's age, from when the game's frame that rendered it started to when the editor took
///   it.
/// - How long copying each frame out of the memory took.
/// - The size of the last frame.
#[derive(Default)]
pub(super) struct Measures {
    frames: u64,
    ages: Vec<Duration>,
    copies: Vec<Duration>,
    size: [u32; 2],
}

impl Measures {
    fn add(&mut self, started: u64, copy: Duration, size: [u32; 2]) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let age = now.saturating_sub(Duration::from_nanos(started));
        let at = (self.frames % MEASURED as u64) as usize;
        if self.ages.len() < MEASURED {
            self.ages.reserve_exact(MEASURED - self.ages.len());
            self.copies.reserve_exact(MEASURED - self.copies.len());
            self.ages.push(age);
            self.copies.push(copy);
        } else {
            self.ages[at] = age;
            self.copies[at] = copy;
        }
        self.frames += 1;
        self.size = size;
    }

    /// Logs the measures as `editor.view` as the editor ends.
    ///
    /// It logs, in milliseconds, the median, the 95th and 99th percentiles by nearest rank, and the
    /// maximum.
    pub(super) fn report(&self) {
        if self.frames == 0 {
            return;
        }
        let stats = |times: &[Duration]| {
            let mut sorted = times.to_vec();
            sorted.sort_unstable();
            let at = |percent: usize| {
                let rank = (percent * sorted.len()).div_ceil(100);
                sorted[rank - 1].as_secs_f64() * 1000.0
            };
            let max = sorted.last().copied().unwrap_or_default().as_secs_f64() * 1000.0;
            [at(50), at(95), at(99), max]
        };
        let [age_p50, age_p95, age_p99, age_max] = stats(&self.ages);
        let [copy_p50, copy_p95, copy_p99, copy_max] = stats(&self.copies);
        info!(
            code = codes::EDITOR_VIEW.as_str(),
            frames = self.frames,
            measured = self.ages.len(),
            width = self.size[0],
            height = self.size[1],
            age_ms_p50 = age_p50,
            age_ms_p95 = age_p95,
            age_ms_p99 = age_p99,
            age_ms_max = age_max,
            copy_ms_p50 = copy_p50,
            copy_ms_p95 = copy_p95,
            copy_ms_p99 = copy_p99,
            copy_ms_max = copy_max,
            "The game's view, as the editor showed it"
        );
    }
}
