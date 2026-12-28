//! Temporal antialiasing (`shaders/taa.slang`).
//!
//! The view is drawn off by a cycle of subpixel offsets. Before tonemapping, the view is resolved
//! against the frames before, reprojected by motion and clipped to each pixel's neighborhood.
//!
//! The resolve writes the view at its own size. A view drawn below it, by
//! [`RenderData::render_scale`](crate::RenderData::render_scale), is upscaled as it resolves: each
//! shown pixel gathers the drawn samples that land near it over the offsets. So the passes after
//! the resolve run at the view's size.
//!
//! A [`History`] holds two pairs of images at the view's size (resolved colors and the flicker
//! test's state), the previous frame's depth at the drawn size, and 1, 2, or 4 packed `Rgba32ui`
//! images at the view's size holding what each of the 8, 16, or 32 Halton offsets last drew:
//!
//! - the resolved colors (ping-pong), and in an opaque pixel's alpha, past 1, how much the frames in
//!   it weighed. What shows the view takes no more than 1 of that;
//! - the flicker test's state (ping-pong), which keeps the luminance of a pixel that flickers as
//!   the view moves;
//! - the previous frame's depth, for disocclusion rejection;
//! - what each pixel's offsets drew (8 half-floats per `Rgba32ui` image), which keeps a still
//!   pixel's history unclipped where only the offsets change it.

use std::iter;
use std::mem::offset_of;
use std::sync::Arc;
use std::thread;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec2, Vec3, Vec4};
use gg_core::{Result, label};
use gg_gpu::{
    ComputePipeline, CopyRegion, DepthImage, Device, Frame, Graph, ImageId, PassId, StorageFormat,
    StorageImage, Target,
};

use crate::exposure::rescale;
use crate::parallel;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/taa.spv"));

/// Pixels across and down per workgroup: `GROUP` in `shaders/taa.slang`.
const GROUP: u32 = 16;

/// How the view is antialiased, as [`RenderData::antialiasing`](crate::RenderData::antialiasing)
/// names it. The canvas is drawn after and isn't antialiased.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Antialiasing {
    /// Draws the view off by a cycle of subpixel offsets (8 at full scale, 16 or 32 when upscaling).
    ///
    /// Each pixel blends with its reprojected history, clipped to its neighborhood. Edges average
    /// what's drawn across their pixels. A view drawn below its size resolves at its size, so it
    /// gains detail over the cycle that a single frame's upscale doesn't have.
    ///
    /// - A still pixel goes unclipped, because each offset draws it as it did a cycle before. So
    ///   what's thinner than a pixel averages rather than flickers.
    /// - A pixel whose history the clip keeps rejecting as the view moves keeps its luminance. It
    ///   takes less of each frame.
    /// - What comes and goes faster than every 20 frames shows its mean.
    ///
    /// What's opaque draws its motion since the frame before. A world model draws it by its
    /// instance's last transform, and a game's shader draws it as the shader returns it. The rest
    /// draw only the camera's motion.
    #[default]
    Taa,
    /// Each pixel shows what's drawn at its center.
    None,
    /// SMAA 1x (`shaders/smaa.slang`), from only this frame's colors.
    ///
    /// Each pixel blends with its neighbor across an edge, by how much of the pixel lies past the
    /// edge its line stands for. It is sharper than TAA and has no ghosts, but what's thinner than
    /// a pixel still flickers.
    Smaa,
}

impl Antialiasing {
    /// Each, in the order of their indices.
    pub const ALL: [Self; 3] = [Self::Taa, Self::None, Self::Smaa];
}

/// Maximum Halton offsets the view cycles through: `MAX_OFFSETS` in `shaders/taa.slang`.
pub(crate) const MAX_OFFSETS: usize = 32;

/// How many frames' noise rounds the history, one after the other.
const NOISES: u64 = 64;

/// Maximum number of `seen` storage images (`MAX_OFFSETS / 8`, 8 half-floats each).
const MAX_SEEN_IMAGES: usize = MAX_OFFSETS / 8;

/// Fixed frame targets a [`History`] takes before its scale-tier `seen` images:
/// two resolved-color images, two flicker-test images, and the previous frame's depth.
const FIXED_TARGETS: usize = 5;

/// Halton offset cycle length for a view drawn at `drawn_size` and resolved at `view_size`.
///
/// Uses 8 offsets at native resolution, 16 at moderate upscaling, and 32 when the drawn area is at
/// most 3/8 of the view's area. The area counts as `most` drawn, the size the view is drawn at where
/// its frames keep to their time. A slow view then makes no images for 16 offsets more, 183 MB of a
/// Retina screen's.
pub(crate) fn offsets_for(drawn_size: [u32; 2], most: [u32; 2], view_size: [u32; 2]) -> usize {
    if drawn_size == view_size {
        8
    } else if u64::from(most[0]) * u64::from(most[1]) * 8
        <= u64::from(view_size[0]) * u64::from(view_size[1]) * 3
    {
        32
    } else {
        16
    }
}

/// The `index`th base-`base` Halton number: its digits mirrored about the point.
pub(crate) fn halton(mut index: u64, base: u64) -> f32 {
    let (mut fraction, mut result) = (1.0, 0.0);
    while index > 0 {
        fraction /= base as f32;
        result += fraction * (index % base) as f32;
        index /= base;
    }
    result
}

/// The `resolved`th resolving frame's offset in pixels, -0.5 to 0.5 each way.
///
/// Uses Halton bases 2 and 3 from index 1, cycling through `offsets` (`8`, `16`, or `32`).
fn offset(resolved: u64, offsets: usize) -> Vec2 {
    debug_assert!((1..=MAX_OFFSETS).contains(&offsets));
    let index = resolved % offsets as u64 + 1;
    Vec2::new(halton(index, 2), halton(index, 3)) - 0.5
}

/// Moves clip space by `offset` in normalized coordinates at any depth.
///
/// It moves X and Y by the offset times W.
pub(crate) fn jitter(offset: Vec2) -> Mat4 {
    Mat4::from_cols(
        Vec4::X,
        Vec4::Y,
        Vec4::Z,
        Vec4::new(offset.x, offset.y, 0.0, 1.0),
    )
}

/// Converts `offset`, in pixels of a view `size` pixels, to normalized coordinates, two units each
/// way.
pub(crate) fn normalized(offset: Vec2, size: [u32; 2]) -> Vec2 {
    let [width, height] = size.map(|side| side as f32);
    offset * 2.0 / Vec2::new(width, height)
}

/// From the clip space of `clip_from_world` to that of `previous`, both without their offsets.
///
/// It is worked out in `f64`. Through the world in `f32`, a camera 300 units from the origin moves a
/// still point 2 units ahead by 0.03 pixel, past the resolve's `STILL`.
fn previous_from_clip(previous: Mat4, clip_from_world: Mat4) -> Mat4 {
    (previous.as_dmat4() * clip_from_world.as_dmat4().inverse()).as_mat4()
}

/// `Resolve` in `shaders/taa.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Resolve {
    previous_from_clip: Mat4,
    previous_clip_from_world: Mat4,
    weight_from_clip: Vec4,
    jitter: [f32; 2],
    prev_jitter: [f32; 2],
    size: [u32; 2],
    drawn_size: [u32; 2],
    colors: u32,
    depth: u32,
    prev_depth: u32,
    motion: u32,
    history: u32,
    target: u32,
    resolved: u32,
    writes_resolved: u32,
    history_scale: f32,
    seen: [u32; MAX_SEEN_IMAGES],
    phase: u32,
    offsets: u32,
    flicker: u32,
    flickers: u32,
    stopped: u32,
    noise: u32,
    resized: u32,
    previous_drawn_size: [u32; 2],
    _pad: [u32; 2],
}

const _: () = {
    assert!(size_of::<Resolve>() == 272);
    assert!(offset_of!(Resolve, previous_from_clip) == 0);
    assert!(offset_of!(Resolve, previous_clip_from_world) == 64);
    assert!(offset_of!(Resolve, weight_from_clip) == 128);
    assert!(offset_of!(Resolve, jitter) == 144);
    assert!(offset_of!(Resolve, prev_jitter) == 152);
    assert!(offset_of!(Resolve, size) == 160);
    assert!(offset_of!(Resolve, drawn_size) == 168);
    assert!(offset_of!(Resolve, colors) == 176);
    assert!(offset_of!(Resolve, depth) == 180);
    assert!(offset_of!(Resolve, prev_depth) == 184);
    assert!(offset_of!(Resolve, motion) == 188);
    assert!(offset_of!(Resolve, history) == 192);
    assert!(offset_of!(Resolve, target) == 196);
    assert!(offset_of!(Resolve, resolved) == 200);
    assert!(offset_of!(Resolve, writes_resolved) == 204);
    assert!(offset_of!(Resolve, history_scale) == 208);
    assert!(offset_of!(Resolve, seen) == 212);
    assert!(offset_of!(Resolve, phase) == 228);
    assert!(offset_of!(Resolve, offsets) == 232);
    assert!(offset_of!(Resolve, flicker) == 236);
    assert!(offset_of!(Resolve, flickers) == 240);
    assert!(offset_of!(Resolve, stopped) == 244);
    assert!(offset_of!(Resolve, noise) == 248);
    assert!(offset_of!(Resolve, resized) == 252);
    assert!(offset_of!(Resolve, previous_drawn_size) == 256);
};

/// `Push` in `shaders/taa.slang`.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct ResolvePush {
    resolve: u64,
}

const _: () = {
    assert!(size_of::<ResolvePush>() <= 128);
    assert!(size_of::<ResolvePush>() == 8);
    assert!(offset_of!(ResolvePush, resolve) == 0);
};

/// The last resolving frame.
///
/// It holds the sizes it drew and resolved at, the frame's unjittered world-to-clip matrix, its
/// jitter in normalized coordinates, its exposure, for how many frames in a row, its own included, the
/// camera has stood still, and how many frames have drawn at its size since one didn't.
#[derive(Clone, Copy)]
struct Resolved {
    frame: u64,
    sizes: [[u32; 2]; 2],
    clip_from_world: Mat4,
    jitter: [f32; 2],
    exposure: f32,
    stopped: u32,
    resized: u32,
}

/// The resolve of a view drawn at its size, and of one drawn below it.
pub(crate) struct ResolvePipelines {
    whole: ComputePipeline,
    scaled: ComputePipeline,
}

/// The resolve, the count of resolving frames, and the last resolving frame.
///
/// The offsets follow the count.
pub(crate) struct TaaPass {
    resolve: Option<ResolvePipelines>,
    resolved: u64,
    /// Resolving frames whose unjittered camera moved from the previous resolved frame.
    moving: u64,
    last: Option<Resolved>,
}

struct HistoryImages {
    /// Resolved colors (`0`, `1`) and flicker test state (`2`, `3`) at `view_size`.
    ping_pong: [StorageImage; 4],
    /// Previous frame's drawn depth, from its first texel on, at the most the view is drawn at.
    prev_depth: DepthImage,
    /// Packed IEEE-FP16 luminance per Halton phase (8 phases per `Rgba32ui` image), at `view_size`.
    /// Length is the most of `offsets_for(..) / 8` since the images were made: `1`, `2`, or `4`.
    seen: Vec<StorageImage>,
}

/// Staged replacement for [`History`] kept beside `active` until `Frames::begin` succeeds.
enum StagedHistory {
    /// Full replacement when `view_size` changed or `active` was `None`.
    Full(Box<HistoryImages>),
    /// Partial replacement of `prev_depth` and/or `seen` when `view_size` matched `active`.
    Partial {
        prev_depth: Option<DepthImage>,
        seen: Option<Vec<StorageImage>>,
    },
}

/// The images the view resolves into and against.
///
/// They are made again transactionally into `staged` as the view's size, the most it's drawn at, or
/// offset tier changes, keeping `active` intact until `Frames::begin` succeeds so skipped frames never
/// destroy committed history.
#[derive(Default)]
pub(crate) struct History {
    active: Option<HistoryImages>,
    staged: Option<StagedHistory>,
}

impl History {
    /// Ensures images match `drawn_size`, the most the view is drawn at, and `view_size`, and hold what
    /// `offsets` drew, allocating any replacements into `staged` without disturbing `active`.
    ///
    /// Returns whether any image with history was staged (`fresh = true`), in which case the caller
    /// plans [`TaaPass::plan`] with `fresh = true` so the frame resolves without old history while
    /// keeping `TaaPass::last` intact if the frame skips. More offsets alone stage only `seen`, which
    /// the first frame at another drawn size clears.
    pub(crate) fn prepare(
        &mut self,
        device: &Arc<Device>,
        drawn_size: [u32; 2],
        view_size: [u32; 2],
        offsets: usize,
    ) -> Result<bool> {
        self.staged = None;
        let seen_count = offsets / 8;
        if let Some(images) = &self.active
            && images.ping_pong[0].size() == view_size
        {
            let depth_changed = images.prev_depth.size() != drawn_size;
            let seen_changed =
                images.seen.len() < seen_count || depth_changed && images.seen.len() != seen_count;
            if !depth_changed && !seen_changed {
                return Ok(false);
            }
            let prev_depth = if depth_changed {
                Some(DepthImage::new(device, "taa prev depth", drawn_size)?)
            } else {
                None
            };
            let seen = if seen_changed {
                let mut list = Vec::with_capacity(seen_count);
                for i in 0..seen_count {
                    list.push(StorageImage::with_format(
                        device,
                        view_size,
                        1,
                        StorageFormat::Rgba32ui,
                        &format!("taa seen {i}"),
                    )?);
                }
                Some(list)
            } else {
                None
            };
            self.staged = Some(StagedHistory::Partial { prev_depth, seen });
            return Ok(depth_changed);
        }
        let image = |name| StorageImage::new(device, view_size, 1, false, name);
        let ping_pong = [
            image("taa history 0")?,
            image("taa history 1")?,
            image("taa flicker 0")?,
            image("taa flicker 1")?,
        ];
        let prev_depth = DepthImage::new(device, "taa prev depth", drawn_size)?;
        let mut seen = Vec::with_capacity(seen_count);
        for i in 0..seen_count {
            seen.push(StorageImage::with_format(
                device,
                view_size,
                1,
                StorageFormat::Rgba32ui,
                &format!("taa seen {i}"),
            )?);
        }
        self.staged = Some(StagedHistory::Full(Box::new(HistoryImages {
            ping_pong,
            prev_depth,
            seen,
        })));
        Ok(true)
    }

    /// Promotes any staged images into `active` after `Frames::begin` succeeds. Returns whether
    /// `active` was replaced.
    pub(crate) fn commit(&mut self) -> bool {
        match self.staged.take() {
            Some(StagedHistory::Full(images)) => {
                self.active = Some(*images);
                true
            }
            Some(StagedHistory::Partial { prev_depth, seen }) => {
                let active = self
                    .active
                    .as_mut()
                    .expect("partial staged TAA history requires active images");
                if let Some(prev_depth) = prev_depth {
                    active.prev_depth = prev_depth;
                }
                if let Some(seen) = seen {
                    active.seen = seen;
                }
                true
            }
            None => false,
        }
    }

    /// Drops any staged replacement images without touching `active`.
    pub(crate) fn rollback(&mut self) {
        self.staged = None;
    }

    /// Lets its images go so a view that stopped antialiasing releases its GPU memory.
    ///
    /// They retire until the GPU is done with them. The next resolving frame makes them again, so
    /// it resolves against none.
    pub(crate) fn release(&mut self) {
        self.active = None;
        self.staged = None;
    }

    /// How many frame targets this history currently holds (`0` when unprepared or released).
    pub(crate) fn target_count(&self) -> usize {
        match &self.staged {
            Some(StagedHistory::Full(images)) => FIXED_TARGETS + images.seen.len(),
            Some(StagedHistory::Partial {
                seen: Some(seen), ..
            }) => FIXED_TARGETS + seen.len(),
            Some(StagedHistory::Partial { seen: None, .. }) | None => self
                .active
                .as_ref()
                .map_or(0, |images| FIXED_TARGETS + images.seen.len()),
        }
    }

    /// Its images as a frame's targets, in [`TaaPass::plan`]'s order.
    ///
    /// # Panics
    ///
    /// - [`prepare`](Self::prepare) hasn't made them.
    pub(crate) fn targets(&mut self) -> impl Iterator<Item = Target<'_>> {
        let (ping_pong, prev_depth, seen) = match (&mut self.staged, &mut self.active) {
            (Some(StagedHistory::Full(images)), _) => (
                &mut images.ping_pong,
                &mut images.prev_depth,
                &mut images.seen,
            ),
            (Some(StagedHistory::Partial { prev_depth, seen }), Some(active)) => (
                &mut active.ping_pong,
                prev_depth.as_mut().unwrap_or(&mut active.prev_depth),
                seen.as_mut().unwrap_or(&mut active.seen),
            ),
            (None, Some(active)) => (
                &mut active.ping_pong,
                &mut active.prev_depth,
                &mut active.seen,
            ),
            _ => panic!("a frame binds TAA's history once it's prepared"),
        };
        ping_pong
            .each_mut()
            .map(Target::Storage)
            .into_iter()
            .chain(iter::once(Target::Depth(prev_depth)))
            .chain(seen.iter_mut().map(Target::Storage))
    }
}

/// A frame's resolve in its graph.
///
/// `history`, `flicker`, and `prev_depth` are the frame before's. They are there if that frame's
/// resolve can be taken. `resolved` holds the view's resolved colors when written apart, for the
/// canvas to draw over. `prev_depth_target` receives this frame's drawn depth via
/// [`TaaPass::plan_keep_depth`] after passes that sample `prev_depth` finish.
pub(crate) struct Plan {
    pass: PassId,
    /// The frame's number, as the last resolving frame's is told.
    frame: u64,
    /// What the frame drew at. `size` is the view's, which it resolves at.
    drawn_size: [u32; 2],
    size: [u32; 2],
    /// [`offsets_for`] them.
    offsets: usize,
    drawn: [ImageId; 3],
    target: ImageId,
    history: Option<ImageId>,
    prev_depth: Option<ImageId>,
    prev_depth_target: ImageId,
    seen: [Option<ImageId>; MAX_SEEN_IMAGES],
    flickers: ImageId,
    flicker: Option<ImageId>,
    resolved: Option<ImageId>,
}

impl Plan {
    /// What the view shows: `resolved` if written, else `target`.
    pub(crate) fn shown(&self) -> ImageId {
        self.resolved.unwrap_or(self.target)
    }

    /// The previous frame's drawn depth, if TAA has valid history at the view's size.
    pub(crate) fn prev_depth(&self) -> Option<ImageId> {
        self.prev_depth
    }
}

/// How a frame drew its view.
///
/// It holds world to clip without and with the frame's offset, the offset in normalized
/// coordinates, and the exposure lit shading multiplied light by.
#[derive(Clone, Copy)]
pub(crate) struct Drawn {
    pub(crate) unjittered: Mat4,
    pub(crate) clip_from_world: Mat4,
    pub(crate) jitter: Vec2,
    pub(crate) exposure: f32,
}

impl TaaPass {
    /// Moves what it keeps of the frame before into the space of a frame whose origin is `by`
    /// further on.
    ///
    /// What was at `p` is at `p - by`, as
    /// [`RenderData::origin`](crate::RenderData::origin) says.
    pub(crate) fn moved(&mut self, by: Vec3) {
        if let Some(last) = &mut self.last {
            let along = Mat4::from_translation(by);
            last.clip_from_world *= along;
        }
    }

    /// Forgets the frame before, so the next resolving frame shows only what it draws.
    ///
    /// A cut calls it, because the history holds what the view saw before it. So does a frame
    /// whose [`History`] is made again or let go, because the history then holds nothing.
    pub(crate) fn forget(&mut self) {
        self.last = None;
    }

    pub(crate) fn new() -> Self {
        Self {
            resolve: None,
            resolved: 0,
            moving: 0,
            last: None,
        }
    }

    pub(crate) fn has_pipelines(&self) -> bool {
        self.resolve.is_some()
    }

    pub(crate) fn make_pipelines(device: &Arc<Device>) -> Result<ResolvePipelines> {
        thread::scope(|scope| {
            let scaled = parallel::make(scope, || {
                ComputePipeline::new(device, "taa resolve scaled", SPIRV, c"resolve_scaled_main")
            });
            Ok(ResolvePipelines {
                whole: ComputePipeline::new(device, "taa resolve", SPIRV, c"resolve_main")?,
                scaled: scaled.made()?,
            })
        })
    }

    pub(crate) fn install_pipelines(&mut self, resolve: ResolvePipelines) {
        self.resolve = Some(resolve);
    }

    /// The next resolving frame's offset in pixels, cycling through `offsets`.
    ///
    /// Counts resolving frames, not frame numbers, so offsets follow only from antialiased frames.
    pub(crate) fn offset(&self, offsets: usize) -> Vec2 {
        offset(self.resolved, offsets)
    }

    /// Which of the `offsets` the next resolving frame draws at: [`offset`](Self::offset)'s.
    pub(crate) fn phase(&self, offsets: usize) -> u32 {
        debug_assert!((1..=MAX_OFFSETS).contains(&offsets));
        (self.resolved % offsets as u64) as u32
    }

    /// Whether the unjittered camera moved since the last TAA-resolved frame (or has none yet).
    pub(crate) fn camera_moved(&self, unjittered: Mat4) -> bool {
        self.last
            .is_none_or(|last| last.clip_from_world != unjittered)
    }

    /// The `Frame::sky_noise` frame index (`1..=64`) for the next TAA-resolved frame: locks to the
    /// `offsets` jitter cycle while still so glossy thin edges repeat cleanly, and steps through
    /// all 64 frames of `noise_at` as the view moves, independent of ambient occlusion.
    pub(crate) fn sky_noise(&self, offsets: usize, unjittered: Mat4) -> u32 {
        debug_assert!((1..=MAX_OFFSETS).contains(&offsets));
        let phase = self.phase(offsets);
        let moved = u64::from(self.camera_moved(unjittered));
        let offsets = offsets as u64;
        let cycles = 64 / offsets;
        let cycle = (((self.moving + moved) / offsets) % cycles) as u32;
        1 + phase + offsets as u32 * cycle
    }

    /// Declares in `graph` the resolve of frame `frame`'s `drawn` colors, depth and motion,
    /// `drawn_size` pixels at one of `offsets`, into the view's `size`. Frames that showed a kept view
    /// don't count in `frame`.
    ///
    /// A [`History`]'s targets start at `first`: resolved colors (2), flicker test (2), previous
    /// drawn depth (1), then `offsets / 8` packed `seen` images (`1`, `2`, or `4`).
    ///
    /// - Colors and flicker test: into the one the frame before didn't write. Against the other if
    ///   that frame resolved at this size.
    /// - Previous depth: sampled only when history is taken; the caller later declares
    ///   [`plan_keep_depth`](Self::plan_keep_depth) once all passes sampling it are planned.
    /// - Offsets' draws: in place across the active `seen` images.
    /// - If `apart`, into the view's resolved colors too, made in `graph`.
    #[expect(
        clippy::too_many_arguments,
        reason = "the frame's images and sizes, each apart"
    )]
    pub(crate) fn plan(
        &self,
        graph: &mut Graph,
        first: usize,
        frame: u64,
        drawn_size: [u32; 2],
        size: [u32; 2],
        offsets: usize,
        drawn: [ImageId; 3],
        apart: bool,
        fresh: bool,
    ) -> Plan {
        let images = [graph.target(first), graph.target(first + 1)];
        let states = [graph.target(first + 2), graph.target(first + 3)];
        let prev_depth_target = graph.target(first + 4);
        let seen_count = offsets / 8;
        let mut seen = [None; MAX_SEEN_IMAGES];
        for (i, slot) in seen.iter_mut().take(seen_count).enumerate() {
            *slot = Some(graph.target(first + FIXED_TARGETS + i));
        }
        let (into, against) = ((frame % 2) as usize, ((frame + 1) % 2) as usize);
        let (target, flickers) = (images[into], states[into]);
        let taken = (!fresh)
            .then_some(self.last)
            .flatten()
            .filter(|last| last.frame + 1 == frame && last.sizes[1] == size);
        let history = taken.map(|_| images[against]);
        let flicker = taken.map(|_| states[against]);
        let prev_depth = taken.map(|_| prev_depth_target);
        let resolved = apart.then(|| graph.hdr("view resolved", size));
        let pass = graph.compute(label!("taa resolve"));
        let pass = drawn
            .into_iter()
            .chain(history)
            .chain(flicker)
            .chain(prev_depth)
            .fold(pass, |pass, image| pass.sample(image));
        let pass = [target, flickers]
            .into_iter()
            .chain(resolved)
            .fold(pass, |pass, image| pass.overwrite(image));
        let pass = seen
            .into_iter()
            .flatten()
            .fold(pass, |pass, image| pass.write(image));
        let pass = pass.add();
        Plan {
            pass,
            frame,
            drawn_size,
            size,
            offsets,
            drawn,
            target,
            history,
            prev_depth,
            prev_depth_target,
            seen,
            flickers,
            flicker,
            resolved,
        }
    }

    /// Declares in `graph` the copy of this frame's drawn depth into `plan`'s previous-depth
    /// target, after any passes that sample [`Plan::prev_depth`].
    pub(crate) fn plan_keep_depth(graph: &mut Graph, plan: &Plan) -> PassId {
        graph.copy_depth(
            label!("taa keep depth"),
            plan.drawn[1],
            plan.prev_depth_target,
        )
    }

    /// Records `plan`'s resolve against the frame before's and keeps this frame's view for the
    /// next.
    pub(crate) fn resolve(
        &mut self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        drawn: Drawn,
    ) -> Result<()> {
        let mut pass = frame.compute(plan.pass);
        let last = self.last.filter(|_| plan.history.is_some());
        let previous = last.map_or(drawn.unjittered, |last| last.clip_from_world);
        // The history at this frame's exposure, because an adapting exposure changes it.
        let history_scale = last.map_or(1.0, |last| rescale(drawn.exposure, last.exposure));
        let moved = self.camera_moved(drawn.unjittered);
        let previous_drawn_size = last.map_or(plan.drawn_size, |last| last.sizes[0]);
        let resized = match last {
            Some(_) if previous_drawn_size != plan.drawn_size => 0,
            Some(last) => last.resized.saturating_add(1),
            None => u32::MAX,
        };
        let stopped = last.filter(|_| !moved && resized != 0);
        let stopped = stopped.map_or(0, |last| last.stopped.saturating_add(1));
        let offsets = plan.offsets;
        let [colors, depth, motion] = plan.drawn.map(|image| pass.sampled(image));
        let mut seen = [0u32; MAX_SEEN_IMAGES];
        for (slot, image) in seen.iter_mut().zip(plan.seen.into_iter().flatten()) {
            *slot = pass.storage(image, 0);
        }
        let resolve = Resolve {
            previous_from_clip: previous_from_clip(previous, drawn.unjittered),
            previous_clip_from_world: previous,
            weight_from_clip: drawn.unjittered.inverse().row(3),
            jitter: drawn.jitter.to_array(),
            prev_jitter: last.map_or([0.0; 2], |last| last.jitter),
            size: plan.size,
            drawn_size: plan.drawn_size,
            colors,
            depth,
            prev_depth: plan.prev_depth.map_or(0, |prev| pass.sampled(prev)),
            motion,
            history: plan.history.map_or(0, |history| pass.sampled(history)),
            target: pass.storage(plan.target, 0),
            resolved: plan
                .resolved
                .map_or(0, |resolved| pass.storage(resolved, 0)),
            writes_resolved: u32::from(plan.resolved.is_some()),
            history_scale,
            seen,
            phase: self.phase(offsets),
            offsets: offsets as u32,
            flicker: plan.flicker.map_or(0, |flicker| pass.sampled(flicker)),
            flickers: pass.storage(plan.flickers, 0),
            stopped,
            noise: (self.resolved % NOISES) as u32,
            resized,
            previous_drawn_size,
            _pad: [0; 2],
        };
        let push = ResolvePush {
            resolve: pass.upload(bytemuck::bytes_of(&resolve))?.address(),
        };
        let pipelines = self
            .resolve
            .as_ref()
            .expect("TAA resolve pipelines prepared before frame");
        pass.set_pipeline(if plan.drawn_size == plan.size {
            &pipelines.whole
        } else {
            &pipelines.scaled
        });
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = plan.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
        drop(pass);
        self.moving += u64::from(moved);
        self.resolved += 1;
        self.last = Some(Resolved {
            frame: plan.frame,
            sizes: [plan.drawn_size, plan.size],
            clip_from_world: drawn.unjittered,
            jitter: drawn.jitter.to_array(),
            exposure: drawn.exposure,
            stopped,
            resized,
        });
        Ok(())
    }

    /// Records the depth copy declared by [`plan_keep_depth`](Self::plan_keep_depth).
    pub(crate) fn record_keep_depth(&self, frame: &mut Frame<'_>, keep_depth: PassId, plan: &Plan) {
        frame.copy_depth(
            keep_depth,
            &[CopyRegion {
                from: [0, 0],
                to: [0, 0],
                size: plan.drawn_size,
            }],
        );
    }
}

#[cfg(test)]
mod tests {
    use gg_core::math::{DVec3, DVec4, EulerRot, Quat};

    use super::*;
    use crate::{Projection, Viewpoint};

    /// The offsets are the first eight Halton numbers of bases 2 and 3. They lie within half a
    /// pixel each way and average to the pixel's center.
    #[test]
    fn offsets_cycle_through_eight_across_a_pixel() {
        let offsets: Vec<Vec2> = (0..8).map(|i| offset(i, 8)).collect();
        assert_eq!(offsets[0], Vec2::new(0.0, 1.0 / 3.0 - 0.5));
        assert_eq!(offsets[1], Vec2::new(-0.25, 2.0 / 3.0 - 0.5));
        assert_eq!(offset(8, 8), offsets[0]);
        let mean = offsets.iter().sum::<Vec2>() / 8.0;
        assert!(mean.abs().max_element() < 0.07, "{mean}");
        for offset in &offsets {
            assert!(offset.abs().max_element() <= 0.5, "{offset}");
        }
        let distinct = |i: usize| offsets[..i].iter().all(|before| *before != offsets[i]);
        assert!((0..8).all(distinct));
    }

    /// `offsets_for` picks 8, 16, or 32 by drawn-to-view area ratio, and the 32-entry cycle
    /// extends the 8-entry cycle identically while staying centered and distinct.
    #[test]
    fn offsets_for_scales_and_thirty_two_entry_cycle() {
        let drawn = |size, view| offsets_for(size, size, view);
        assert_eq!(drawn([1920, 1080], [1920, 1080]), 8);
        assert_eq!(drawn([1440, 810], [1920, 1080]), 16);
        assert_eq!(drawn([1200, 675], [1920, 1080]), 16);
        assert_eq!(drawn([3, 1], [8, 1]), 32);
        assert_eq!(drawn([960, 540], [1920, 1080]), 32);
        assert_eq!(drawn([480, 270], [1920, 1080]), 32);
        // A view drawn smaller to keep to its time takes no more offsets than at its most.
        let held = |most| offsets_for([960, 540], most, [1920, 1080]);
        assert_eq!([held([1440, 810]), held([1920, 1080])], [16, 16]);

        let offsets: Vec<Vec2> = (0..MAX_OFFSETS as u64)
            .map(|i| offset(i, MAX_OFFSETS))
            .collect();
        for (i, &actual) in offsets.iter().enumerate().take(8) {
            assert_eq!(actual, offset(i as u64, 8));
        }
        assert_eq!(offset(MAX_OFFSETS as u64, MAX_OFFSETS), offsets[0]);
        let mean = offsets.iter().sum::<Vec2>() / MAX_OFFSETS as f32;
        assert!(mean.abs().max_element() < 0.03, "{mean}");
        for off in &offsets {
            assert!(off.abs().max_element() <= 0.5, "{off}");
        }
        let distinct = |i: usize| offsets[..i].iter().all(|before| *before != offsets[i]);
        assert!((0..MAX_OFFSETS).all(distinct));
    }

    /// The resolve's table of the offsets, which weighs a scaled pixel's offsets by how near each
    /// lands, holds these offsets in their order.
    #[test]
    fn the_resolve_offsets_as_the_frames_do() {
        let source: String = include_str!("../shaders/taa.slang")
            .lines()
            .map(|line| line.split_once("//").map_or(line, |(code, _)| code))
            .collect();
        let (_, table) = source.split_once("OFFSET_TABLE").expect("the table");
        let (_, values) = table.split_once('{').expect("the table's start");
        let (values, _) = values.split_once('}').expect("the table's end");
        let numbers: Vec<f32> = values
            .split(['(', ')', ','])
            .map(str::trim)
            .filter(|s| !s.is_empty() && *s != "float2")
            .map(|s| s.trim_end_matches(['f', 'F']).parse().expect("an offset"))
            .collect();
        assert_eq!(numbers.len(), 2 * MAX_OFFSETS);
        for (k, pair) in numbers.chunks(2).enumerate() {
            let shader = Vec2::new(pair[0], pair[1]);
            let frames = offset(k as u64, MAX_OFFSETS);
            assert!(
                (shader - frames).abs().max_element() < 1.0e-6,
                "{k}: {shader} {frames}"
            );
        }
    }

    /// A still camera 900 units from the origin moves nothing on screen, however near, and a step of
    /// it moves a point as the world's coordinates say.
    #[test]
    fn a_still_view_far_from_the_origin_stays_still() {
        let clip_from_world = |across: f64| {
            let viewpoint = Viewpoint {
                position: DVec3::new(900.3 + across, 31.7, -900.9),
                rotation: Quat::from_euler(EulerRot::YXZ, 0.7, -0.3, 0.0),
                projection: Projection::Perspective {
                    fov: 1.0,
                    near: 0.05,
                },
            };
            viewpoint.view_projection(1.6)
        };
        let now = clip_from_world(0.0);
        for depth in [0.0, 0.001, 0.025, 0.5] {
            let seen = Vec4::new(0.43, -0.71, depth, 1.0);
            let still = previous_from_clip(now, now) * seen;
            let moved = (still / still.w - seen).truncate().truncate();
            // Pixels of a view 3024 wide.
            assert!(
                moved.abs().max_element() * 1512.0 < 0.001,
                "{depth}: {moved}"
            );
        }
        let stepped = clip_from_world(-0.25);
        let point = now.as_dmat4().inverse() * DVec4::new(0.43, -0.71, 0.025, 1.0);
        let truth = stepped.as_dmat4() * point;
        let before = previous_from_clip(stepped, now) * Vec4::new(0.43, -0.71, 0.025, 1.0);
        let off = (before / before.w).as_dvec4() - truth / truth.w;
        assert!(off.truncate().abs().max_element() * 1512.0 < 0.001, "{off}");
    }

    /// A point moves by the offset in normalized coordinates at any depth, with perspective or
    /// without.
    #[test]
    fn jitter_moves_every_depth_alike() {
        let offset = normalized(Vec2::new(0.25, -0.5), [400, 200]);
        assert_eq!(offset, Vec2::new(0.00125, -0.005));
        let moved = jitter(offset);
        for clip in [
            Vec4::new(0.3, -0.2, 0.5, 1.0),
            Vec4::new(-4.0, 2.0, 0.1, 8.0),
        ] {
            let at = moved * clip;
            let ndc = |v: Vec4| Vec2::new(v.x, v.y) / v.w;
            assert!((ndc(at) - ndc(clip) - offset).abs().max_element() < 1.0e-6);
            assert_eq!((at.z, at.w), (clip.z, clip.w));
        }
    }
}
