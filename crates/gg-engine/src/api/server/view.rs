//! The view: clients' viewport and input, what rides with frames, and the published view.
//!
//! What rides with frames is captures, films, picks and images.

use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use gg_api::pixel::{Probe, Sample};
use gg_api::{Button, Failure, Hit, ImageList, InputEvent, Picked, ScreenPoint, ViewportState};
use gg_core::Result;
use gg_core::math::{DVec2, DVec3, Quat, Vec2, Vec3, Vec4};
use gg_diag::About;
use gg_renderer::{MIN_RENDER_SCALE, Projection, Viewpoint};
use tracing::warn;

use super::actions;
use super::connection::Reply;
use super::files::{Png, Writing, pixel_at};
use super::parse::{CastAlong, WorldToScreenTarget, bad_params};
use super::world::Subject;
use super::{Api, Stamp, failure};
use crate::api::ViewMode;
use crate::codes;
use crate::grid::Plane;
use crate::layer::Outlining;
use crate::main_loop::Stepper;
use crate::render_thread::{Extracted, Outcome, Publish, Shot};
use crate::{
    Context, Entity, EntityId, Event, Key, MouseButton, Pad, Ray2D, Scroll, WorldPhysics, bounds,
};

/// The longest a `capture` waits for a frame that shows every texture and mesh added before it,
/// each material by its own shader.
///
/// None of them may still be decoding, streaming or compiling. After this wait, the capture takes
/// the next frame anyway, saying so, unless a shader compiles ([`COMPILE_WAIT`]).
pub(super) const CAPTURE_WAIT: Duration = Duration::from_secs(10);

/// The longest a `capture` waits while a material's shader compiles, which another stands in for.
///
/// The driver of a busy Mac takes up to 14 s over one, and the stand-in's picture looks finished.
/// It is under gg's 30 s for an answer.
pub(super) const COMPILE_WAIT: Duration = Duration::from_secs(25);

/// The longest a `capture` of paths traced waits for every pixel's [`gg_api::PATH_SAMPLES`].
///
/// It is under gg's 30 s for an answer. After this wait, the capture fails, saying how many samples
/// each pixel took. One that says how many paths to wait for fails only once pixels took no more
/// for this long.
pub(super) const TRACE_WAIT: Duration = Duration::from_secs(25);

/// How long a `capture` waits before the game warns what it waits for (`api.capture_waiting`).
///
/// It is past [`CAPTURE_WAIT`] and inside gg's 30 s for an answer, so a client that gives up sees
/// why in the log.
const CAPTURE_STUCK: Duration = Duration::from_secs(15);

/// The last handoff, and what a pixel reading compares across handoffs.
#[derive(Default)]
pub(super) struct Samples {
    frame: u64,
    submitted: Option<Submission>,
    output: Outcome,
    revision: u64,
    // Keep the hash here. A connection granted only `view` may not ask for the world's hash.
    world: Option<(u64, crate::ecs::WorldHash, u64)>,
}

struct Submission {
    stamp: Stamp,
    ticks: u64,
    alpha: f32,
    viewport: u64,
    source: gg_api::FrameCamera,
}

impl Samples {
    /// Only probes pay for a hash. A paused world can still change through edits.
    fn revision(&mut self, cx: &Context) -> u64 {
        let world = cx.world();
        let assets = cx.asset_root().map_or(0, |_| cx.asset_changes());
        let state = (world.serial(), world.hash(), assets);
        if self.world != Some(state) {
            self.revision += 1;
            self.world = Some(state);
        }
        self.revision
    }
}

/// A `pick` awaiting its answer.
///
/// `within` is [`gg_api::Pick::within`]. `ticket` comes once the asking frame gives it. With
/// `named`, the answer gives the entity's name, for a connection granted `read` of `Name`.
pub(super) struct Picking {
    /// The pixel and view awaiting this frame's ID, without holding the rest of the image.
    pub(super) sample: Option<Box<Sample>>,
    pub(super) at: [f64; 2],
    pub(super) within: Option<EntityId>,
    pub(super) ticket: Option<crate::Pick>,
    pub(super) named: bool,
    pub(super) reply: Reply,
}

/// A `capture` awaiting its frame.
///
/// `own` is the game's own view, which a bare frame shows. `view_mode` replaces the view's light.
/// `rect` is the part kept (nonzero area), and `most_side` the most pixels of its longer side.
/// [`CAPTURE_WAIT`] counts from `since`. With `at` and no path, the capture answers the pixel and
/// writes no PNG. With `light`, it writes the view's light as a PFM. With `paths`, it waits only
/// while `connection`, which asked for it, is open.
pub(super) struct Capturing {
    pub(super) connection: u64,
    /// The sample requested, and whether its pick may name the entity.
    pub(super) probe: Option<(Probe, bool)>,
    pub(super) reply: Reply,
    pub(super) path: Option<PathBuf>,
    pub(super) at: Option<[f64; 2]>,
    pub(super) own: bool,
    pub(super) view_mode: Option<ViewMode>,
    pub(super) light: bool,
    pub(super) rect: Option<[u32; 4]>,
    pub(super) most_side: Option<u32>,
    /// The paths a pixel it waits for, else [`gg_api::PATH_SAMPLES`].
    pub(super) paths: Option<u32>,
    /// When it was asked or, for one that gave `paths`, when pixels last took more than the
    /// `most_taken` before.
    pub(super) since: Instant,
    pub(super) most_taken: u32,
}

impl Capturing {
    /// Notes that each pixel took `taken` paths by `now`, and returns whether those are short of
    /// what it waits for.
    fn traced(&mut self, taken: u32, now: Instant) -> bool {
        if self.paths.is_some() && taken > self.most_taken {
            (self.most_taken, self.since) = (taken, now);
        }
        taken < self.paths.unwrap_or(gg_api::PATH_SAMPLES)
    }
}

/// Whether a `capture` to `path` takes the view's light, as a PFM.
pub(super) fn is_light(path: &Path) -> bool {
    (path.extension()).is_some_and(|extension| extension.eq_ignore_ascii_case("pfm"))
}

/// A `frames` request capturing consecutive frames, or waiting to.
///
/// `rect` is the part kept. `view_mode` replaces the view's light. [`CAPTURE_WAIT`] counts from
/// `since`. For `started`, see [`Api::film_hands`]. `handed` holds each handed-off frame's ticks.
/// `back` holds the frames returned, in order.
pub(super) struct Filming {
    pub(super) reply: Reply,
    pub(super) dir: PathBuf,
    pub(super) count: u32,
    pub(super) viewpoints: Vec<Viewpoint>,
    pub(super) rect: Option<[u32; 4]>,
    pub(super) view_mode: Option<ViewMode>,
    pub(super) since: Instant,
    pub(super) started: bool,
    pub(super) handed: Vec<u64>,
    pub(super) back: Vec<FilmShot>,
}

impl Filming {
    /// The next frame's viewpoint, if it's the film's.
    ///
    /// The film takes the first viewpoint until it starts, then each in turn, holding the last.
    /// Returns `None` without viewpoints, or once every frame is handed off.
    pub(super) fn viewpoint(&self) -> Option<Viewpoint> {
        let next = self.handed.len();
        if next >= self.count as usize {
            return None;
        }
        let last = self.viewpoints.len().checked_sub(1)?;
        self.viewpoints.get(next.min(last)).copied()
    }
}

/// What a frame read back for its captures.
enum Read {
    View(Arc<Shot>),
    Light(Arc<gg_api::pfm::Image>),
}

/// A `frames` frame back from the renderer, its view cropped to the film's rect.
///
/// `streaming` is true if anything was still on its way to the GPU.
pub(super) struct FilmShot {
    pub(super) shot: Arc<Shot>,
    pub(super) ticks: u64,
    pub(super) streaming: bool,
    pub(super) viewpoint: Viewpoint,
}

impl Api {
    fn submitting(&mut self, frame: &mut Extracted, cx: &Context, number: u64) {
        let viewport = &cx.dev.viewport;
        let source = if viewport.bare {
            gg_api::FrameCamera::Own
        } else if self.film_viewpoint {
            gg_api::FrameCamera::Film
        } else if viewport.viewpoint.is_some() {
            gg_api::FrameCamera::Viewport
        } else {
            gg_api::FrameCamera::Game
        };
        self.samples.frame = number;
        self.samples.submitted = Some(Submission {
            stamp: self.stamp(cx),
            ticks: cx.drawing.draw.0,
            alpha: cx.drawing.draw.1,
            viewport: viewport.revision,
            source,
        });
        self.samples.output.submit(frame);
    }

    /// Extraction alone writes `seen` and the view area, after `frame_back` and before the
    /// next request. Even a viewport change leaves them with the frame handed off.
    pub(super) fn drawn(&self, cx: &Context) -> Option<gg_api::Drawn> {
        let submitted = self.samples.submitted.as_ref()?;
        let viewpoint = api_viewpoint(cx.dev.viewport.seen.as_ref()?);
        Some(gg_api::Drawn {
            run: submitted.stamp.run,
            generation: submitted.stamp.generation,
            revision: submitted.stamp.to_string(),
            frame: self.samples.frame,
            ticks: submitted.ticks,
            alpha: submitted.alpha,
            viewport: submitted.viewport,
            source: submitted.source,
            viewpoint: viewpoint.is_finite().then_some(viewpoint),
            size: cx.view().map(|view| view.size),
            output: self.samples.output.read(),
        })
    }

    /// Sets `given`'s parts of the viewport as `client`, and hands the viewport to `cx` for frames
    /// to draw with.
    ///
    /// A change of any part's value or setter is a revision.
    pub(super) fn set_viewport(
        &mut self,
        cx: &mut Context,
        given: gg_api::ViewportSettings,
        client: &str,
    ) {
        let ViewportState {
            viewpoint,
            outline,
            grid,
            colliders,
            view_mode,
            skip,
            max_fps,
            render_scale,
            by,
            revision,
            ..
        } = &mut self.viewport;
        let changed = [
            set_part(viewpoint, &mut by.viewpoint, given.viewpoint, client),
            set_part(outline, &mut by.outline, given.outline, client),
            set_part(grid, &mut by.grid, given.grid, client),
            set_part(colliders, &mut by.colliders, given.colliders, client),
            set_part(view_mode, &mut by.view_mode, given.view_mode, client),
            set_part(skip, &mut by.skip, given.skip, client),
            set_part(max_fps, &mut by.max_fps, given.max_fps, client),
            set_part(
                render_scale,
                &mut by.render_scale,
                given.render_scale,
                client,
            ),
        ];
        if changed.contains(&true) {
            *revision += 1;
        }
        self.hand_viewport(cx);
    }

    /// Hands the viewport its clients set to `cx` for frames to draw with.
    ///
    /// A restart in place hands it to the restored run's context, so an embedded run's tool keeps
    /// its camera, outline and grid.
    pub(crate) fn hand_viewport(&self, cx: &mut Context) {
        let ViewportState {
            viewpoint,
            outline,
            grid,
            colliders,
            view_mode,
            skip,
            max_fps,
            render_scale,
            revision,
            ..
        } = &self.viewport;
        let set = &mut cx.dev.viewport;
        set.viewpoint = viewpoint.as_ref().map(engine_viewpoint);
        set.outline = outline.as_ref().map(|outline| Outlining {
            ids: (outline.ids.iter())
                .map(|id| id.parse::<EntityId>().expect("checked as it was read"))
                .collect(),
            color: Vec4::from_array(outline.color),
            width: outline.width,
        });
        set.grid = grid.map(|plane| match plane {
            gg_api::Plane::Xy => Plane::XY,
            gg_api::Plane::Xz => Plane::XZ,
            gg_api::Plane::Yz => Plane::YZ,
        });
        set.colliders = *colliders;
        set.view_mode = view_mode.as_ref().map(ViewMode::of);
        set.skip = skip.clone().unwrap_or_default();
        set.max_fps = *max_fps;
        set.render_scale = *render_scale;
        set.revision = *revision;
    }

    /// Acts on what rides with frames, once the renderer is back from `frame`:
    ///
    /// - Takes the view read back, if the view rode with captures and rendered. A thread writes
    ///   each capture's PNG and answers. This happens only if every texture and mesh added before
    ///   is there, none decoding or streaming, no shader stands in for another, and (except for
    ///   path-traced views) bounce light has settled. Otherwise it happens only for captures that
    ///   waited [`CAPTURE_WAIT`], or [`COMPILE_WAIT`] for a shader, saying so.
    ///   A view showing paths traced is taken only once every pixel has taken the paths the
    ///   capture asks. Captures that waited [`TRACE_WAIT`] fail with `api.path_traced`. The rest
    ///   ride on with the next frame.
    /// - Answers picks whose answers came back into `cx`. It names each entity as `cx`'s world
    ///   does now.
    /// - Has the next frame handed off read its view back. `cx` hands the frame off, showing the
    ///   world after `stepper`'s ticks. The frame reads back for captures of its kind (bare or
    ///   not) asked since, and for those whose frame had nothing to render into or showed what was
    ///   still on its way. Unless bare, the frame is published to the memory a `view` asked for,
    ///   with how `stepper` runs after this frame's requests. An unpublished frame since then
    ///   warns once.
    /// - Likewise answers `images` riding with handed-off frames with the images `frame` listed,
    ///   if `frame` rendered. Has the next frame list images for those asked since or still
    ///   riding.
    pub(crate) fn frame_back(&mut self, frame: &mut Extracted, cx: &Context, stepper: &Stepper) {
        let ticks = stepper.ticks;
        let number = self.shared.frames.load(Ordering::Relaxed);
        if let Some(viewing) = self.viewing.take() {
            frame.dev.publish = viewing.map(|writer| Publish {
                writer,
                skip: false,
                ticks,
                started: cx.dev.started,
                failed: None,
            });
        }
        if let Some(publish) = &mut frame.dev.publish {
            // The client grabs its own cursor for the game, and shows its frame times. It lists
            // the assets again as their database changes. It shows how the game runs, as of this
            // frame's requests, without asking.
            publish.writer.set_cursor_grabbed(cx.cursor_grabbed());
            publish.writer.set_asset_changes(cx.asset_changes());
            publish.writer.set_run(gg_api::view::Run {
                frame: number,
                paused: stepper.paused(),
                stopped: stepper.stopped(),
            });
            if let Some(times) = cx.frame.perf.times() {
                publish.writer.time(times);
            }
            if let Some(error) = publish.failed.take()
                && !mem::replace(&mut self.view_warned, true)
            {
                let consequence = "frames go unpublished while that lasts";
                gg_core::log_warn!(error, "{error:#}; {consequence}");
            }
            publish.skip = self.apart();
            publish.ticks = ticks;
            publish.started = cx.dev.started;
        }
        let back = (frame.dev.captured.take()).map(|shot| shot.map(Arc::new));
        let lit = (frame.dev.lit.take()).map(|light| light.map(Arc::new));
        let came_back = back.is_some() || lit.is_some();
        let streaming = frame.loading > 0 || !frame.streaming.is_empty();
        // A non-path-traced capture waits for bounce light and lamps' shadows to settle too, so it
        // shows the light a still view settles to. Path-traced views trace rays directly and
        // ignore both.
        let path_traced =
            ViewMode::traces(frame.dev.view_mode.as_ref()) || frame.dev.path_traced.is_some();
        let lamps_settling = self.lamps_wait.settle(frame);
        let settling = (frame.bounce_light_settling || lamps_settling) && !path_traced;
        let most = match frame.streaming.pipelines {
            0 => CAPTURE_WAIT,
            _ => COMPILE_WAIT,
        };
        self.film_back(back.as_ref(), streaming, settling, frame.viewpoint);
        // What it read back is the view's light for captures of light, else the view.
        let back = match (back, lit) {
            (_, Some(light)) => Some(light.map(Read::Light)),
            (Some(shot), None) => Some(shot.map(Read::View)),
            (None, None) => None,
        };
        let paths = frame.dev.path_traced;
        // Whether a capture waits for more paths.
        let mut tracing = false;
        match back {
            Some(Ok(read)) => {
                let now = Instant::now();
                if let Some(taken) = paths {
                    let late = (self.riding).extract_if(.., |capturing| {
                        let short = capturing.traced(taken, now);
                        let late = now.duration_since(capturing.since) >= TRACE_WAIT;
                        tracing |= short && !late;
                        short && late
                    });
                    for capturing in late {
                        let asked = capturing.paths.unwrap_or(gg_api::PATH_SAMPLES);
                        let seconds = TRACE_WAIT.as_secs();
                        let message = match capturing.paths {
                            Some(_) => format!(
                                "the view's paths traced took {taken} of {asked} a pixel, and no \
                                 more in {seconds} s, as where what they read keeps changing: \
                                 pause the game"
                            ),
                            None => format!(
                                "the view's paths traced took {taken} of {asked} a pixel in \
                                 {seconds} s; a smaller view or a faster GPU takes them sooner, \
                                 and `paths` waits longer"
                            ),
                        };
                        let error = gg_core::Error::new(codes::API_PATH_TRACED, message);
                        capturing.reply.send(Err(failure(&error)));
                    }
                }
                let taken = (self.riding).extract_if(.., |capturing| {
                    let waits =
                        streaming || (settling && !ViewMode::traces(capturing.view_mode.as_ref()));
                    let short = paths.is_some_and(|taken| capturing.traced(taken, now));
                    !short && (!waits || now.duration_since(capturing.since) >= most)
                });
                for Capturing {
                    reply,
                    probe,
                    path,
                    at,
                    view_mode,
                    rect,
                    most_side,
                    ..
                } in taken
                {
                    let unfinished =
                        streaming || (settling && !ViewMode::traces(view_mode.as_ref()));
                    let shot = match &read {
                        Read::View(shot) => shot,
                        Read::Light(light) => {
                            let path = path.expect("a capture of light names its file");
                            let [width, height] = light.size;
                            let writing = Writing::Light {
                                light: light.clone(),
                                captured: gg_api::Captured {
                                    path: Some(path),
                                    width,
                                    height,
                                    pixel: None,
                                    ticks: self.riding_ticks,
                                    streaming: unfinished,
                                    paths,
                                },
                                reply,
                            };
                            // The thread runs until the API drops.
                            #[expect(
                                clippy::let_underscore_must_use,
                                reason = "the writing thread runs until the API drops"
                            )]
                            let _ = self.pngs.send(writing);
                            continue;
                        }
                    };
                    if probe.is_some() || frame.dev.capture_pixel.is_some() {
                        let at = at.expect("a probe asks for a pixel");
                        let ([width, height], pixel) = match frame.dev.capture_pixel {
                            Some([x, y]) => {
                                let [w, h] = frame.viewport.size;
                                let color = (x < w && y < h).then(|| {
                                    shot.pixels.as_slice().try_into().expect("one RGBA pixel")
                                });
                                ([w, h], color)
                            }
                            None => (shot.size, pixel_at(shot, at)),
                        };
                        let captured = gg_api::Captured {
                            width,
                            height,
                            pixel,
                            ticks: self.riding_ticks,
                            streaming: unfinished,
                            path: None,
                            paths,
                        };
                        let Some((probe, named)) = probe else {
                            reply.result(&captured);
                            continue;
                        };
                        let viewpoint = api_viewpoint(&frame.viewpoint);
                        if !viewpoint.is_finite() {
                            reply.send(Err(Failure::new(
                                codes::API_NO_VIEW,
                                "the viewpoint has a non-finite number",
                            )));
                            continue;
                        }
                        let sample = Sample {
                            captured,
                            view: gg_api::pixel::View {
                                run: self.viewport.run,
                                viewpoint,
                                own: frame.dev.bare,
                                viewport_revision: frame.dev.viewport_revision,
                                world_revision: self.samples.revision,
                            },
                            frame: self.samples.frame,
                            entity: None,
                        };
                        if probe == Probe::Pick {
                            let pick = frame.dev.probe.expect("the sample asked for a pick");
                            self.picks.push(Picking {
                                sample: Some(Box::new(sample)),
                                named,
                                at,
                                within: None,
                                ticket: Some(crate::Pick(pick.tag)),
                                reply,
                            });
                        } else {
                            reply.result(&sample);
                        }
                        continue;
                    }
                    let named = path.is_none() && at.is_none();
                    let path = match path {
                        Some(path) => Some(path),
                        None if at.is_some() => None,
                        None => {
                            self.numbered += 1;
                            let name = format!("{}-{}.png", self.stem, self.numbered);
                            Some(self.captures.join(name))
                        }
                    };
                    let png = Png {
                        shot: shot.clone(),
                        path,
                        at,
                        rect,
                        most_side,
                        named,
                        ticks: self.riding_ticks,
                        streaming: unfinished,
                        paths,
                        reply,
                    };
                    // The thread runs until the API drops.
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "the writing thread runs until the API drops"
                    )]
                    let _ = self.pngs.send(Writing::Capture(png));
                }
            }
            Some(Err(error)) => {
                let failure = failure(&error);
                for capturing in self.riding.drain(..) {
                    capturing.reply.send(Err(failure.clone()));
                }
            }
            None => {}
        }
        let picked = cx.picked();
        let answered = |ticket: Option<crate::Pick>| {
            let ticket = ticket?;
            picked
                .iter()
                .find(|(pick, _)| *pick == ticket)
                .map(|&(_, id)| id)
        };
        let world = cx.world();
        let back = (self.picks).extract_if(.., |picking| answered(picking.ticket).is_some());
        for Picking {
            sample,
            within,
            ticket,
            named,
            reply,
            ..
        } in back
        {
            let shown = answered(ticket).flatten();
            // A model's node is picked as its root: tools change the root in the node's place.
            // Within the model, the node is picked as itself, like an editor going into a picked
            // root or node.
            let drawn = shown.and_then(|id| world.entity(id));
            let root = drawn.map(|entity| world.node_root(entity));
            let within = within.and_then(|id| world.entity(id));
            let within = within.map(|entity| world.node_root(entity));
            let entity = if within.is_some() && within == root {
                drawn
            } else {
                root
            };
            let id = entity.map_or(shown, |entity| world.id(entity));
            let name = |entity: Option<Entity>| {
                let name = entity
                    .filter(|_| named)
                    .and_then(|entity| world.name(entity));
                name.map(str::to_owned)
            };
            let parent = entity.and_then(|entity| world.parent(entity).ok().flatten());
            let entity = Picked {
                id: id.map(|id| id.to_string()),
                name: name(entity),
                parent: (parent.and_then(|parent| world.id(parent))).map(|id| id.to_string()),
                parent_name: name(parent),
            };
            if let Some(mut sample) = sample {
                if sample.captured.ticks != ticks
                    || sample.view.world_revision != self.samples.revision(cx)
                {
                    let message = "the world changed while reading the pixel's entity. Retry with a steady view";
                    reply.send(Err(Failure::new(gg_api::codes::API_VIEW_CHANGED, message)));
                    continue;
                }
                sample.entity = Some(entity);
                reply.result(&sample);
            } else {
                reply.result(&entity);
            }
        }
        let (bare, view_mode, light) = (self.bare, &self.view_mode, self.light);
        // Each frame reads at most one capture's ID. A skipped frame tries again with a new ticket.
        let picks = |c: &Capturing| matches!(c.probe, Some((Probe::Pick, _)));
        let mut picking = self.riding.iter().any(picks);
        let kind = (self.asked).extract_if(.., |capturing| {
            if capturing.own != bare
                || capturing.view_mode != *view_mode
                || capturing.light != light
                || (self.film_viewpoint && capturing.probe.is_some())
            {
                return false;
            }
            !picks(capturing) || !mem::replace(&mut picking, true)
        });
        self.riding.extend(kind);
        self.submitting(frame, cx, number);
        frame.dev.probe = None;
        if self.riding.iter().any(|c| c.probe.is_some()) {
            self.samples.revision(cx);
            if let Some(at) = self.riding.iter().find(|c| picks(c)).and_then(|c| c.at) {
                frame.dev.probe = Some(gg_renderer::PixelPick {
                    pixel: at.map(|axis| axis as u32),
                    tag: 0,
                });
            }
        }
        if !self.riding.is_empty() {
            self.riding_ticks = ticks;
        }
        let settling_riding = settling
            && self
                .riding
                .iter()
                .any(|capturing| !ViewMode::traces(capturing.view_mode.as_ref()));
        self.warn_stuck(came_back, streaming, settling_riding, tracing);
        let filming = self.film_hands(streaming, settling, most, ticks);
        frame.dev.capture = !self.riding.is_empty() || filming;
        frame.dev.light = light;
        let publishing = frame.dev.publish.as_ref().is_some_and(|p| !p.skip);
        frame.dev.capture_pixel = match self.riding.as_slice() {
            [one]
                if !filming
                    && !publishing
                    && one.path.is_none()
                    && one.rect.is_none()
                    && one.most_side.is_none() =>
            {
                one.at.map(|at| at.map(|axis| axis as u32))
            }
            _ => None,
        };
        if let Some(images) = frame.dev.images.take() {
            let listed = ImageList {
                images: images.iter().map(frame_image).collect(),
            };
            for reply in self.images_riding.drain(..) {
                reply.result(&listed);
            }
        }
        self.images_riding.append(&mut self.images_asked);
        frame.dev.list_images = !self.images_riding.is_empty();
    }

    /// Warns once (`api.capture_waiting`) as the oldest `capture` waiting passes [`CAPTURE_STUCK`].
    ///
    /// The warning says what the frame just back showed of why, so a client whose call timed out
    /// finds it in the log. Warns again only after no capture waits.
    fn warn_stuck(&mut self, came_back: bool, streaming: bool, settling: bool, tracing: bool) {
        let waiting = self.riding.iter().chain(&self.asked);
        let Some(since) = waiting.map(|capturing| capturing.since).min() else {
            self.capture_warned = false;
            return;
        };
        let waited = since.elapsed();
        if self.capture_warned || waited < CAPTURE_STUCK {
            return;
        }
        self.capture_warned = true;
        let why = if self.riding.is_empty() {
            "no frame of its kind has been handed off to read its view"
        } else if !came_back {
            "the frame just back didn't render or read its view"
        } else if tracing {
            "the view's paths traced are short of their samples"
        } else if streaming {
            "textures, meshes or shaders are still on their way"
        } else if settling {
            "bounce light is still settling"
        } else {
            "it rides the next frame handed off"
        };
        warn!(
            code = codes::API_CAPTURE_WAITING.as_str(),
            riding = self.riding.len(),
            asked = self.asked.len(),
            "A `capture` has waited {} s for the view: {why}",
            waited.as_secs()
        );
    }

    /// Keeps a frame back as the first film's next frame, if that film has a frame in flight.
    ///
    /// `back` is the frame's view, if read. The view is cropped to the film's rect. Once the film
    /// has all its frames, the PNG thread writes them and answers. A frame without its view, or
    /// with none of the rect, fails the film.
    fn film_back(
        &mut self,
        back: Option<&Result<Arc<Shot>>>,
        streaming: bool,
        settling: bool,
        viewpoint: Viewpoint,
    ) {
        let Some(film) = self.films.first_mut() else {
            return;
        };
        if film.back.len() == film.handed.len() {
            return;
        }
        let unfinished = streaming || (settling && !ViewMode::traces(film.view_mode.as_ref()));
        let shot = match back {
            Some(Ok(shot)) => crop(shot, film.rect).ok_or_else(|| {
                let message = format!(
                    "a frame's view, of {}x{} pixels, has none of the rect {:?}",
                    shot.size[0], shot.size[1], film.rect
                );
                Failure::new(codes::API_NO_VIEW, message)
            }),
            Some(Err(error)) => Err(failure(error)),
            None => {
                let message = "a frame of them didn't render, as while a window resizes, so they \
                               wouldn't be in a row: ask again";
                Err(Failure::new(codes::API_NO_VIEW, message))
            }
        };
        match shot {
            Ok(shot) => film.back.push(FilmShot {
                shot,
                ticks: film.handed[film.back.len()],
                streaming: unfinished,
                viewpoint,
            }),
            Err(failure) => {
                self.film_frame = false;
                self.films.remove(0).reply.send(Err(failure));
                return;
            }
        }
        if film.back.len() == film.count as usize {
            let Filming {
                reply, dir, back, ..
            } = self.films.remove(0);
            // The thread runs until the API drops.
            #[expect(
                clippy::let_underscore_must_use,
                reason = "the writing thread runs until the API drops"
            )]
            let _ = self.pngs.send(Writing::Frames {
                dir,
                shots: back,
                reply,
            });
        }
    }

    /// Whether the next handed-off frame (after `ticks` ticks) reads its view back for the first
    /// film.
    ///
    /// It does only for a frame made as the film's ([`serve`](Self::serve)), once the film starts.
    /// The film starts at the first frame back neither `streaming` nor `settling` (for
    /// non-path-traced views), or after `most`.
    fn film_hands(&mut self, streaming: bool, settling: bool, most: Duration, ticks: u64) -> bool {
        let film = (self.films.first_mut()).filter(|_| self.film_frame);
        let Some(film) = film else {
            return false;
        };
        let waits = streaming || (settling && !ViewMode::traces(film.view_mode.as_ref()));
        film.started |= !waits || film.since.elapsed() >= most;
        if film.started {
            film.handed.push(ticks);
        }
        film.started
    }

    /// The next handed-off frame's number, as the client takes it, while the view is published.
    ///
    /// `None` while the frame is apart, and so unpublished.
    pub(crate) fn handing(&self) -> Option<u64> {
        let pacer = self.pacer.as_ref().filter(|_| !self.apart())?;
        Some(pacer.published().saturating_add(1))
    }

    /// Whether the frame being made is unpublished.
    ///
    /// It is when bare, when showing what a capture asks in place of the view's light, or when it
    /// reads the light back rather than the view.
    fn apart(&self) -> bool {
        self.bare || self.view_mode.is_some() || self.light
    }

    /// While the view is published, waits at most `timeout` for the client to take the frame
    /// before frame `handed` ([`handing`](Self::handing)), as [`crate::api::pace`] says. Returns
    /// how long it waited.
    pub(crate) fn pace(&self, handed: u64, timeout: Duration) -> Duration {
        let Some(pacer) = &self.pacer else {
            return Duration::ZERO;
        };
        pacer.wait_taken(handed.saturating_sub(1), timeout)
    }
}

/// Sets viewport part `part` and its setter `by` as `change` asks, for `client`.
///
/// `null` gives the part back to the game, with no setter. Returns whether the part's value or
/// setter changed.
fn set_part<T: PartialEq>(
    part: &mut Option<T>,
    by: &mut Option<String>,
    change: Option<Option<T>>,
    client: &str,
) -> bool {
    let Some(value) = change else {
        return false;
    };
    let setter = value.is_some().then(|| client.to_owned());
    let changed = *part != value || *by != setter;
    (*part, *by) = (value, setter);
    changed
}

/// `image` as `images` answers it.
fn frame_image(image: &gg_renderer::FrameImage) -> gg_api::FrameImage {
    use gg_api::ImageKind as Api;
    use gg_renderer::ImageKind;

    gg_api::FrameImage {
        name: image.name.to_owned(),
        kind: match image.kind {
            ImageKind::Color | ImageKind::Lit => Api::Color,
            ImageKind::Hdr => Api::Hdr,
            ImageKind::Ids => Api::Ids,
            ImageKind::Motion => Api::Motion,
            ImageKind::Visibility => Api::Visibility,
            ImageKind::Depth => Api::Depth,
            ImageKind::Scalar => Api::Scalar,
            ImageKind::Normals => Api::Normals,
        },
        size: image.size,
    }
}

/// `viewpoint` as the tool API gives one.
pub fn api_viewpoint(viewpoint: &Viewpoint) -> gg_api::Viewpoint {
    let projection = match viewpoint.projection {
        Projection::Orthographic { height, near, far } => {
            gg_api::Projection::Orthographic { height, near, far }
        }
        Projection::Perspective { fov, near } => gg_api::Projection::Perspective { fov, near },
    };
    gg_api::Viewpoint {
        position: viewpoint.position.to_array(),
        rotation: viewpoint.rotation.to_array(),
        projection,
    }
}

/// `given` as the engine's viewpoint.
pub fn engine_viewpoint(given: &gg_api::Viewpoint) -> Viewpoint {
    Viewpoint {
        position: DVec3::from_array(given.position),
        rotation: Quat::from_array(given.rotation),
        projection: engine_projection(given.projection),
    }
}

fn engine_projection(given: gg_api::Projection) -> Projection {
    match given {
        gg_api::Projection::Orthographic { height, near, far } => {
            Projection::Orthographic { height, near, far }
        }
        gg_api::Projection::Perspective { fov, near } => Projection::Perspective { fov, near },
    }
}

/// What a cast along `along` hits first of the colliders, as `cast` answers it.
///
/// It passes `exclude`'s colliders. The hit has its entity's name if `named`.
///
/// - A line is the world's own cast ([`World::cast_ray_2d`](WorldPhysics::cast_ray_2d)). It fails
///   with `api.bad_params` in a world whose bodies are all 3D, where it never hits.
/// - A ray from the view's camera goes through the pixel given, else through the view's middle. It
///   passes the colliders the camera is inside. A 2D collider is hit where the ray meets the plane
///   z = 0 ([`World::collider_at_2d`](WorldPhysics::collider_at_2d)).
///
/// A ray fails with `api.no_view` before a frame has drawn the view, and in replays. Fails as
/// resolving `exclude` fails. An `exclude` of no living entity excludes none.
pub(super) fn cast(
    cx: &Context,
    along: CastAlong,
    exclude: Option<Subject>,
    named: bool,
) -> Result<Hit, Failure> {
    let world = cx.world();
    let exclude = exclude.map(|exclude| exclude.resolve(world));
    let exclude = exclude.transpose().map_err(|error| failure(&error))?;
    let exclude = exclude.and_then(|id| world.entity(id));
    let first = match along {
        CastAlong::Line(from, to) => {
            let [from, to] = [from, to].map(DVec2::from_array);
            let ray = Ray2D {
                exclude,
                ..Ray2D::new(from, (to - from).normalize().as_vec2())
            };
            let hit = world.cast_ray_2d(ray.within(from.distance(to) as f32));
            if hit.is_none() && crate::physics::solid(world) == [false, true] {
                let what = "goes along a line only in 2D, and this world's colliders are 3D: give \
                            a pixel `at`";
                return Err(bad_params("cast", what));
            }
            hit.map(|hit| {
                let normal = hit.normal.extend(0.0);
                (hit.entity, hit.point.extend(0.0), normal, hit.distance)
            })
        }
        CastAlong::View(at) => cast_from_view(cx, at, exclude)?,
    };
    Ok(match first {
        Some((entity, point, normal, distance)) => Hit {
            id: world.id(entity).map(|id| id.to_string()),
            name: (world.name(entity).filter(|_| named)).map(str::to_owned),
            point: Some(point.to_array()),
            normal: Some(normal.to_array()),
            distance: Some(distance),
        },
        None => Hit {
            id: None,
            name: None,
            point: None,
            normal: None,
            distance: None,
        },
    })
}

/// A camera's ray's part of [`cast`]: the entity hit first, the point, the normal and the distance.
fn cast_from_view(
    cx: &Context,
    at: Option<[f64; 2]>,
    exclude: Option<Entity>,
) -> Result<Option<(Entity, DVec3, Vec3, f32)>, Failure> {
    let world = cx.world();
    let view = cx.view().ok_or_else(undrawn)?;
    let middle = view.size.map(|size| f64::from(size) * 0.5);
    let in_window =
        |[x, y]: [f64; 2]| [x + f64::from(view.origin[0]), y + f64::from(view.origin[1])];
    cx.ray(in_window(middle)).ok_or_else(undrawn)?;
    // Outside the view, the ray hits nothing, just as a pick there picks nothing.
    let Some(mut ray) = cx.ray(in_window(at.unwrap_or(middle))) else {
        return Ok(None);
    };
    ray.exclude = exclude;
    let solid = world.cast_ray_from_outside(ray);
    let solid = solid.map(|hit| (hit.entity, hit.point, hit.normal, hit.distance));
    // A 2D collider, where the ray meets the plane 2D physics lies in, facing the camera.
    let flat = ray.meets_plane(DVec3::ZERO, Vec3::Z).and_then(|point| {
        let entity = world.collider_at_2d(point.truncate(), ray.exclude)?;
        let normal = Vec3::new(0.0, 0.0, -ray.direction.z.signum());
        Some((entity, point, normal, ray.origin.distance(point) as f32))
    });
    Ok(match (solid, flat) {
        (Some(solid), Some(flat)) if flat.3 < solid.3 => Some(flat),
        (solid, flat) => solid.or(flat),
    })
}

/// Where the view shows what `target` names, as `world_to_screen` answers it.
///
/// For an entity, that is the middle of its bounds, else its origin.
///
/// Fails with `api.no_view` before a frame has drawn the view, and in replays. Fails as resolving
/// the entity fails, or with `ecs.no_entity` for an ID no living entity has.
pub(super) fn world_to_screen(
    cx: &Context,
    target: WorldToScreenTarget,
) -> Result<ScreenPoint, Failure> {
    let world = cx.world();
    let point = match target {
        WorldToScreenTarget::Point(point) => DVec3::from_array(point),
        WorldToScreenTarget::Entity(subject) => {
            let id = subject.resolve(world).map_err(|error| failure(&error))?;
            let entity = world.entity(id).ok_or_else(|| {
                Failure::new(
                    gg_world::codes::ECS_NO_ENTITY,
                    format!("no living entity has ID {id}"),
                )
                .with_about(About::default().entity(id.get()))
            })?;
            match bounds::of(world, cx.meshes(), entity) {
                Some((center, _)) => center,
                None => {
                    world
                        .global_transform(entity)
                        .map_err(|error| failure(&error))?
                        .matrix
                        .translation
                }
            }
        }
    };
    let sighting = cx.sighting(point).ok_or_else(undrawn)?;
    Ok(ScreenPoint {
        point: point.to_array(),
        at: sighting.at,
        turn: sighting.turn,
        distance: sighting.distance,
    })
}

/// `api.no_view`, for a `cast` or `world_to_screen` before a frame has drawn the view.
fn undrawn() -> Failure {
    let message = "no frame has drawn the view yet, or the run replays one: run a frame, as \
                   `step` does, first";
    Failure::new(codes::API_NO_VIEW, message)
}

/// `shot` cropped to `rect` (`[x, y, width, height]` from its top left).
///
/// Returns the whole shot without a rect, and `None` if the shot and the rect don't overlap.
pub(super) fn crop(shot: &Arc<Shot>, rect: Option<[u32; 4]>) -> Option<Arc<Shot>> {
    let Some([x, y, width, height]) = rect else {
        return Some(shot.clone());
    };
    let [shot_width, shot_height] = shot.size;
    let right = x.saturating_add(width).min(shot_width);
    let bottom = y.saturating_add(height).min(shot_height);
    if x >= right || y >= bottom {
        return None;
    }
    let row = (right - x) as usize * 4;
    let mut pixels = Vec::with_capacity(row * (bottom - y) as usize);
    for line in y..bottom {
        let start = (line as usize * shot_width as usize + x as usize) * 4;
        pixels.extend_from_slice(&shot.pixels[start..start + row]);
    }
    Some(Arc::new(Shot {
        size: [right - x, bottom - y],
        pixels,
    }))
}

/// `shot` scaled down so that its longer side has at most `most` pixels, keeping its shape.
///
/// Each pixel is the mean of the pixels its area covers. A shot that fits is given back. `most`
/// is at least 1.
pub(super) fn scaled(shot: &Arc<Shot>, most: u32) -> Arc<Shot> {
    let [width, height] = shot.size;
    let longer = width.max(height);
    if longer <= most {
        return shot.clone();
    }
    // Each side shrinks by the same factor, to at least a pixel.
    let side = |length: u32| (u64::from(length) * u64::from(most)).div_ceil(u64::from(longer));
    let size = [side(width) as u32, side(height) as u32];
    // The source pixels `at` of `to` pixels covers along a side of `from`: [start, end).
    let span = |at: u32, to: u32, from: u32| {
        let start = u64::from(at) * u64::from(from) / u64::from(to);
        let end = (u64::from(at + 1) * u64::from(from)).div_ceil(u64::from(to));
        start as usize..(end as usize).max(start as usize + 1)
    };
    let mut pixels = Vec::with_capacity(size[0] as usize * size[1] as usize * 4);
    for y in 0..size[1] {
        let rows = span(y, size[1], height);
        for x in 0..size[0] {
            let columns = span(x, size[0], width);
            let mut sum = [0u64; 4];
            for row in rows.clone() {
                let line = row * width as usize;
                for column in columns.clone() {
                    let at = (line + column) * 4;
                    for (sum, &byte) in sum.iter_mut().zip(&shot.pixels[at..at + 4]) {
                        *sum += u64::from(byte);
                    }
                }
            }
            let count = (rows.len() * columns.len()) as u64;
            pixels.extend(sum.map(|sum| ((sum + count / 2) / count) as u8));
        }
    }
    Arc::new(Shot { size, pixels })
}

/// Checks viewport settings `given`, normalizing the viewpoint's rotation.
///
/// Skipped passes are put in [`gg_api::Pass::ALL`]'s order, each once. An empty list becomes
/// `None`.
///
/// Fails with `api.bad_params`, saying why, for:
///
/// - a viewpoint like [`checked_viewpoint`] refuses;
/// - an outline with an invalid entity ID, a non-finite color, or a width not finite and positive;
/// - a `view_mode` that [`checked_view_mode`] refuses;
/// - a `render_scale` outside [`MIN_RENDER_SCALE`] to 1, or not a number.
pub(super) fn checked_viewport(
    method: &str,
    mut given: gg_api::ViewportSettings,
) -> Result<gg_api::ViewportSettings, Failure> {
    if let Some(Some(viewpoint)) = &mut given.viewpoint {
        checked_viewpoint(method, viewpoint)?;
    }
    if let Some(Some(outline)) = &given.outline {
        for id in &outline.ids {
            if let Err(error) = id.parse::<EntityId>() {
                let what = format!("takes an outline of entities' IDs: {error}");
                return Err(bad_params(method, what));
            }
        }
        if !outline.color.iter().all(|channel| channel.is_finite()) {
            return Err(bad_params(method, "takes an outline whose color is finite"));
        }
        if !(outline.width.is_finite() && outline.width > 0.0) {
            let what = format!(
                "takes an outline whose width is finite and positive, not {}",
                outline.width
            );
            return Err(bad_params(method, what));
        }
    }
    if let Some(Some(view_mode)) = &given.view_mode {
        checked_view_mode(method, view_mode)?;
    }
    if let Some(Some(scale)) = given.render_scale
        && !(MIN_RENDER_SCALE..=1.0).contains(&scale)
    {
        let what = format!(
            "takes a `render_scale` from {MIN_RENDER_SCALE} to 1, not {scale}; \
             `null` gives it back to the game"
        );
        return Err(bad_params(method, what));
    }
    // The skipped passes are a set, so the same passes again aren't a change. None left out is the
    // game's own.
    if let Some(skip) = &mut given.skip {
        if let Some(passes) = skip.as_mut() {
            passes.sort_unstable();
            passes.dedup();
        }
        if skip.as_ref().is_some_and(Vec::is_empty) {
            *skip = None;
        }
    }
    Ok(given)
}

/// Checks a viewpoint `method` takes, normalizing its rotation.
///
/// Fails with `api.bad_params`, saying why, if it isn't finite, its rotation has no length, or its
/// projection can't project ([`Projection`]).
pub(super) fn checked_viewpoint(
    method: &str,
    viewpoint: &mut gg_api::Viewpoint,
) -> Result<(), Failure> {
    if !viewpoint.is_finite() {
        let what = "takes a viewpoint whose numbers are finite";
        return Err(bad_params(method, what));
    }
    let Some(rotation) = Vec4::from_array(viewpoint.rotation).try_normalize() else {
        let what = "takes a viewpoint whose rotation is a quaternion with a length, which is \
                    normalized";
        return Err(bad_params(method, what));
    };
    viewpoint.rotation = rotation.to_array();
    let projection = engine_projection(viewpoint.projection);
    if !projection.projects() {
        let what = format!(
            "takes a projection that projects: orthographic, of a positive height, between a near \
             and a far that differ; or perspective, of a field of view more than 0 and less than \
             π, from a positive near; not {projection:?}"
        );
        return Err(bad_params(method, what));
    }
    Ok(())
}

/// Checks a `viewport`'s or `capture`'s `view_mode`: an image name of 1 to
/// [`gg_api::MOST_IMAGE_NAME`] bytes.
pub(super) fn checked_view_mode(method: &str, view_mode: &gg_api::ViewMode) -> Result<(), Failure> {
    match view_mode {
        gg_api::ViewMode::Image(name)
            if name.is_empty() || name.len() > gg_api::MOST_IMAGE_NAME =>
        {
            let what = format!(
                "takes an image's name of 1 to {} bytes, not {} bytes",
                gg_api::MOST_IMAGE_NAME,
                name.len()
            );
            Err(bad_params(method, what))
        }
        _ => Ok(()),
    }
}

/// `given` as the layers get it.
///
/// A cursor position over the view, at `origin` in the main window, becomes the window's. Returns
/// `None` for an unknown key name. Also returns `None` for a wait, an aim or an action: the server
/// first makes these into ticks, a cursor and a binding's events.
pub(super) fn input_event(given: &InputEvent, origin: [u32; 2]) -> Option<Event<'_>> {
    let event = match *given {
        InputEvent::Key {
            ref key,
            pressed,
            repeat,
        } => Event::Key {
            key: Key::from_name(key)?,
            pressed,
            repeat,
        },
        InputEvent::Text(ref text) => Event::Text(text),
        InputEvent::Cursor([x, y]) => Event::CursorMoved {
            x: x + f64::from(origin[0]),
            y: y + f64::from(origin[1]),
        },
        InputEvent::CursorEntered => Event::CursorEntered,
        InputEvent::CursorLeft => Event::CursorLeft,
        InputEvent::Motion([x, y]) => Event::MouseMotion { x, y },
        InputEvent::Button { button, pressed } => Event::MouseButton {
            button: match button {
                Button::Left => MouseButton::Left,
                Button::Right => MouseButton::Right,
                Button::Middle => MouseButton::Middle,
                Button::Back => MouseButton::Back,
                Button::Forward => MouseButton::Forward,
                Button::Other(number) => MouseButton::Other(number),
            },
            pressed,
        },
        InputEvent::Scroll(gg_api::Scroll::Lines([x, y])) => Event::Scroll(Scroll::Lines { x, y }),
        InputEvent::Scroll(gg_api::Scroll::Pixels([x, y])) => {
            Event::Scroll(Scroll::Pixels { x, y })
        }
        InputEvent::Focused(focused) => Event::Focused(focused),
        InputEvent::PadButton {
            pad,
            button,
            pressed,
        } => Event::PadButton {
            pad: Pad(pad as usize),
            button: actions::pad_button(button),
            pressed,
        },
        InputEvent::PadStick { pad, stick, value } => Event::PadStick {
            pad: Pad(pad as usize),
            stick: actions::stick(stick),
            value: Vec2::from(value).clamp_length_max(1.0),
        },
        InputEvent::PadTrigger {
            pad,
            trigger,
            value,
        } => Event::PadTrigger {
            pad: Pad(pad as usize),
            trigger: actions::trigger(trigger),
            value,
        },
        InputEvent::Wait(_) | InputEvent::Aim(_) | InputEvent::Action { .. } => return None,
    };
    Some(event)
}
