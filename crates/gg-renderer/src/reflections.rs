//! Screen-space reflections: what the view shows, seen in the mirror of each opaque point.
//!
//! `shaders/reflections.slang` traces them through the view's depth in compute passes, after the
//! opaque depth and before shading. Where a ray found something, shading takes a reflection in
//! place of the sky's specular light. The reflection is blurred by roughness over the surrounding
//! surfaces that face the same way. Rays trace against the view's colors as the frame before
//! showed them. A pass of their own keeps those colors each frame, once the view is drawn and
//! resolved.
//!
//! Each ray mirrors its point's shading normal, where an earlier pass found it. That normal comes
//! from the visibility buffer ([`MeshPass::find_normals`]), or is drawn by the model shaders
//! beside their depth ([`Way::Normals`]). Elsewhere the ray mirrors the depth's normal.
//!
//! A ray hits where it passes between what the depth shows and the depth of the back faces behind
//! it ([`Way::BackFaces`]). So it finds closed meshes' hidden sides, in their fronts' colors, and
//! goes on past what it passes behind. Where no back face bounds what shows, like for open or
//! double-sided meshes, the surface is taken to be [`Reflections::thickness`] thick.
//!
//! [`MeshPass::find_normals`]: crate::mesh::MeshPass::find_normals
//! [`Way::Normals`]: crate::mesh::Way::Normals
//! [`Way::BackFaces`]: crate::mesh::Way::BackFaces

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec3};
use gg_core::{Result, label};
use gg_gpu::{
    BufferId, ComputePipeline, Device, Frame, Graph, ImageId, PassId, StorageImage, Target,
    mip_sizes,
};

use crate::ao::Unprojection;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/reflections.spv"));

/// Pixels across and down per workgroup: `GROUP` in `shaders/reflections.slang`.
const GROUP: u32 = 8;

/// The depth pyramid's most levels: `MOST_LEVELS` in `shaders/reflections.slang`.
///
/// That is enough to halve a view 2,048 pixels on its longer side to a texel.
const MOST_LEVELS: usize = 12;

/// The reflections' levels, each half the last: `REFLECTED_LEVELS` in `shaders/shading.slang`.
///
/// The last level's texels are 64 pixels a side. They blur a point by about 45 pixels (a standard
/// deviation), as wide as shading blurs a reflection. A wider lobe takes the sky's light, by
/// [`Reflections::max_roughness`].
const LEVELS: u32 = 7;

/// The reflections' images' size at a view of `size`: its sides rounded up to the last level's
/// texel.
///
/// So each level halves the one before exactly, and its texels cover whole squares of pixels, as
/// shading samples them. A side whose halving drops a texel would shift the levels after it.
fn padded(size: [u32; 2]) -> [u32; 2] {
    size.map(|side| side.next_multiple_of(1 << (LEVELS - 1)))
}

/// How the view reflects what it shows, as
/// [`RenderData::reflections`](crate::RenderData::reflections) gives it.
///
/// Each opaque point's ray is traced through the view's depth. Where it finds something, it
/// replaces the sky's specular light, blurred by the point's roughness. Where it finds nothing, it
/// leaves the sky's.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Reflections {
    /// How far a ray reaches, in world units, fading over its last quarter.
    ///
    /// 100 by default. If it isn't positive and finite, nothing reflects, and none of it runs.
    pub distance: f32,
    /// How far behind the depth a ray may pass and still hit, in world units, where no back face
    /// bounds it.
    ///
    /// It is how thick open and double-sided meshes are taken to be, fading with distance.
    /// One-sided meshes are taken to be as thick as their back faces show. 0.25 by default. If it
    /// isn't positive and finite, nothing reflects, and none of it runs.
    pub thickness: f32,
    /// The roughness past which a surface takes only the sky's specular light, fading over the
    /// last quarter.
    ///
    /// 0.6 by default. Past that, a reflection would blur wider than shading blurs it. Model
    /// materials past it trace no rays, so a lower one costs less. If it isn't positive and finite,
    /// nothing reflects, and none of it runs.
    pub max_roughness: f32,
}

impl Default for Reflections {
    fn default() -> Self {
        Self {
            distance: 100.0,
            thickness: 0.25,
            max_roughness: 0.6,
        }
    }
}

impl Reflections {
    /// Whether distance, thickness and the most roughness are all positive and finite.
    pub(crate) fn reflects(&self) -> bool {
        let positive = |value: f32| value.is_finite() && value > 0.0;
        positive(self.distance) && positive(self.thickness) && positive(self.max_roughness)
    }
}

/// The reflections' part of the frame's data: `Reflected` in `shaders/mesh.slang`, field for field.
/// All 0 for none.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct ReflectionData {
    colors: u32,
    surfaces: u32,
    max_roughness: f32,
}

const _: () = {
    assert!(size_of::<ReflectionData>() == 12);
    assert!(offset_of!(ReflectionData, colors) == 0);
    assert!(offset_of!(ReflectionData, surfaces) == 4);
    assert!(offset_of!(ReflectionData, max_roughness) == 8);
};

impl ReflectionData {
    /// What the passes that find normals for the trace read: the roughness past which they mark a
    /// surface as showing no reflection.
    ///
    /// That's `settings`'. They mark none if the view shows the rays themselves (`rays_shown`),
    /// which it does at any roughness.
    pub(crate) fn marking(settings: &Reflections, rays_shown: bool) -> Self {
        Self {
            max_roughness: if rays_shown {
                f32::MAX
            } else {
                settings.max_roughness
            },
            ..Self::default()
        }
    }
}

/// `Trace` in `shaders/reflections.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Trace {
    previous_clip_from_view: Mat4,
    view_from_world: Mat4,
    view_mul: [f32; 2],
    view_add: [f32; 2],
    depth_mul: f32,
    depth_add: f32,
    size: [u32; 2],
    colors: u32,
    target: u32,
    surfaces: u32,
    levels: u32,
    distance: f32,
    thickness: f32,
    starts: [u32; MOST_LEVELS],
    scale: f32,
    normals: [u32; 2],
    rays: u32,
    unused: [u32; 2],
}

const _: () = {
    assert!(size_of::<Trace>() == 256);
    assert!(offset_of!(Trace, previous_clip_from_view) == 0);
    assert!(offset_of!(Trace, view_from_world) == 64);
    assert!(offset_of!(Trace, view_mul) == 128);
    assert!(offset_of!(Trace, size) == 152);
    assert!(offset_of!(Trace, starts) == 184);
    assert!(offset_of!(Trace, scale) == 232);
    assert!(offset_of!(Trace, normals) == 236);
    assert!(offset_of!(Trace, unused) == 248);
};

/// `Push` in `shaders/reflections.slang`, field for field, for every pass.
#[repr(C)]
#[derive(Clone, Copy, Default, NoUninit)]
struct Push {
    pyramid: u64,
    trace: u64,
    depths: [u32; 2],
    size: [u32; 2],
    source_size: [u32; 2],
    source: u32,
    target: u32,
    surfaces: [u32; 2],
    back: u32,
    depth_mul: f32,
    depth_add: f32,
    thickness: f32,
}

const _: () = {
    assert!(size_of::<Push>() <= 128);
    assert!(size_of::<Push>() == 72);
    assert!(offset_of!(Push, pyramid) == 0);
    assert!(offset_of!(Push, trace) == 8);
    assert!(offset_of!(Push, depths) == 16);
    assert!(offset_of!(Push, size) == 24);
    assert!(offset_of!(Push, source_size) == 32);
    assert!(offset_of!(Push, surfaces) == 48);
    assert!(offset_of!(Push, thickness) == 68);
};

/// The size of depth pyramid level `level`: the view's halved that many times, rounded up.
fn level_size(size: [u32; 2], level: usize) -> [u32; 2] {
    size.map(|side| side.div_ceil(1 << level))
}

/// The depth pyramid at `size`: returns its levels' count, where each starts in texels, and their
/// total bytes.
///
/// Each level halves the one before, rounded up, until one is a texel or there are
/// [`MOST_LEVELS`]. A texel is two floats.
fn pyramid(size: [u32; 2]) -> (usize, [u32; MOST_LEVELS], u64) {
    let mut starts = [0; MOST_LEVELS];
    let mut start = 0;
    let mut count = 0;
    for (level, at) in starts.iter_mut().enumerate() {
        let [width, height] = level_size(size, level);
        // Within a texture's largest size squared, plus a third. A u32 holds that.
        *at = start as u32;
        start += u64::from(width) * u64::from(height);
        count = level + 1;
        if width == 1 && height == 1 {
            break;
        }
    }
    (count, starts, start * 8)
}

/// Frame targets an [`Images`] takes, from [`ReflectionPass::plan`]'s `first`.
pub(crate) const TARGETS: usize = 3;

/// The reflections' images, kept from frame to frame.
///
/// - The view's colors, as the last reflecting frame kept them.
/// - The view's reflections and their surfaces, in levels, [`padded`].
///
/// They are remade when the view's size changes, and dropped by a frame without reflections.
/// Either forgets how the last frame drew the kept colors. They are apart from [`ReflectionPass`]
/// because a frame takes them as targets while recording.
#[derive(Default)]
pub(crate) struct Images {
    images: Option<[StorageImage; TARGETS]>,
    last: Option<Kept>,
}

/// The last frame that kept the view's colors.
///
/// It holds the frame's number, the view's size, its world-to-clip matrix without antialiasing's
/// offset (as resolved), and its exposure scale.
#[derive(Clone, Copy)]
struct Kept {
    frame: u64,
    size: [u32; 2],
    clip_from_world: Mat4,
    exposure: f32,
}

impl Images {
    /// Moves what it keeps into the space of a frame whose origin is `by` further along.
    ///
    /// What was at `p` is at `p - by`, as [`RenderData::origin`](crate::RenderData::origin) says.
    pub(crate) fn moved(&mut self, by: Vec3) {
        if let Some(last) = &mut self.last {
            let along = Mat4::from_translation(by);
            last.clip_from_world *= along;
        }
    }

    /// Makes its images at `size` if there are none or they're another size.
    ///
    /// Making them forgets the kept colors.
    pub(crate) fn prepare(&mut self, device: &Arc<Device>, size: [u32; 2]) -> Result<()> {
        if (self.images.as_ref()).is_some_and(|images| images[0].size() == size) {
            return Ok(());
        }
        self.forget();
        let kept = StorageImage::new(device, size, 1, false, "reflections kept")?;
        let in_levels = |name| StorageImage::new(device, padded(size), LEVELS, false, name);
        let surfaces = in_levels("reflections surfaces")?;
        self.images = Some([kept, in_levels("reflections")?, surfaces]);
        Ok(())
    }

    /// Drops its images and the kept colors, like a frame without reflections does.
    ///
    /// Images made again hold no colors until a frame keeps some.
    pub(crate) fn forget(&mut self) {
        // They retire once the GPU is done with them.
        self.images = None;
        self.last = None;
    }

    /// What frame `frame` traces against, if the frame before kept colors at `size`.
    ///
    /// It is the world-to-clip matrix (without antialiasing's offset) and exposure of those colors.
    pub(crate) fn traced_against(&self, frame: u64, size: [u32; 2]) -> Option<(Mat4, f32)> {
        (self.last)
            .filter(|last| last.frame + 1 == frame && last.size == size)
            .map(|last| (last.clip_from_world, last.exposure))
    }

    /// Notes that submitted frame `frame` kept the view's colors at `size`, for the next frame's
    /// reflections.
    ///
    /// The colors were drawn by `clip_from_world` (without antialiasing's offset) at `exposure`.
    pub(crate) fn kept(
        &mut self,
        frame: u64,
        size: [u32; 2],
        clip_from_world: Mat4,
        exposure: f32,
    ) {
        self.last = Some(Kept {
            frame,
            size,
            clip_from_world,
            exposure,
        });
    }

    /// Notes that submitted frame `frame` reflected the kept colors but kept none.
    ///
    /// A frame that shows something in place of the view's light keeps none. The next frame then
    /// takes the same colors, which nothing has overwritten.
    pub(crate) fn carry(&mut self, frame: u64) {
        if let Some(last) = &mut self.last {
            last.frame = frame;
        }
    }

    /// Its images as targets, at the indices [`ReflectionPass::plan`] and
    /// [`ReflectionPass::plan_keep`] give them.
    ///
    /// # Panics
    ///
    /// - [`prepare`](Self::prepare) hasn't made them.
    pub(crate) fn targets(&mut self) -> [Target<'_>; TARGETS] {
        let images = (self.images.as_mut()).expect("a frame binds the reflections once prepared");
        images.each_mut().map(Target::Storage)
    }
}

/// Traces the view's reflections and keeps its colors.
///
/// Its pipelines are the depth pyramid (first level and the rest), trace, blur, and keep.
pub(crate) struct ReflectionPass {
    depth: ComputePipeline,
    reduce: ComputePipeline,
    trace: ComputePipeline,
    blur: ComputePipeline,
    keep: ComputePipeline,
}

/// A frame's reflections in its graph.
pub(crate) struct Plan {
    size: [u32; 2],
    depths: [ImageId; 2],
    back: ImageId,
    normals: [Option<ImageId>; 2],
    pyramid: BufferId,
    levels: [Option<PassId>; MOST_LEVELS],
    kept: ImageId,
    reflected: ImageId,
    surfaces: ImageId,
    trace: PassId,
    blurs: [PassId; LEVELS as usize - 1],
}

impl Plan {
    /// What shading samples: the reflections and their surfaces.
    pub(crate) fn sampled(&self) -> [ImageId; 2] {
        [self.reflected, self.surfaces]
    }

    /// The reflections' part of the frame's data, for `settings`.
    ///
    /// It uses the indices `sampled` gives (a sampling pass's).
    pub(crate) fn data(
        &self,
        sampled: impl Fn(ImageId) -> u32,
        settings: &Reflections,
    ) -> ReflectionData {
        ReflectionData {
            colors: sampled(self.reflected),
            surfaces: sampled(self.surfaces),
            max_roughness: settings.max_roughness,
        }
    }
}

/// A frame's keeping of the view's colors in its graph.
pub(crate) struct Keep {
    pass: PassId,
    shown: ImageId,
    shown_size: [u32; 2],
    kept: ImageId,
    size: [u32; 2],
}

/// How a frame draws the view, for its reflections.
///
/// - `clip_from_view` is a perspective, with antialiasing's offset.
/// - `kept_clip_from_world` is the kept colors' clip space, from [`Images::traced_against`].
/// - `kept_scale` rescales the kept colors to this frame's exposure (its exposure over theirs).
/// - `rays` says whether the trace writes each ray's outcome in place of what it found, for
///   [`crate::Channel::ReflectionRays`].
pub(crate) struct Seen {
    pub(crate) clip_from_view: Mat4,
    pub(crate) world_from_view: Mat4,
    pub(crate) kept_clip_from_world: Mat4,
    pub(crate) kept_scale: f32,
    pub(crate) settings: Reflections,
    pub(crate) rays: bool,
}

impl ReflectionPass {
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(Self {
            depth: pipeline("reflections depth", c"depth_main")?,
            reduce: pipeline("reflections depth levels", c"reduce_main")?,
            trace: pipeline("reflections", c"trace_main")?,
            blur: pipeline("reflections blur", c"blur_main")?,
            keep: pipeline("reflections keep", c"keep_main")?,
        })
    }

    /// Declares the reflections at `size` in `graph`.
    ///
    /// They come from:
    ///
    /// - `depths`: the nearest is what's opaque, and the first is the visibility buffer's where
    ///   there is one;
    /// - `back`: the depth of what's opaque's nearest back faces
    ///   ([`Way::BackFaces`](crate::mesh::Way::BackFaces));
    /// - the shading `normals` an earlier pass found.
    ///
    /// They trace against the colors the frame before kept in the [`Images`]' first, at target
    /// `first`. They trace into its second and third, at `first + 1` and `first + 2`. The passes:
    ///
    /// - the depth pyramid's levels, in a buffer of the graph's;
    /// - the trace, into the first level of the reflections and of their surfaces;
    /// - the blurs of the levels after.
    pub(crate) fn plan(
        graph: &mut Graph,
        first: usize,
        depths: [ImageId; 2],
        back: ImageId,
        normals: [Option<ImageId>; 2],
        size: [u32; 2],
    ) -> Plan {
        // Each depth once; the two may be one image.
        let distinct = &depths[..if depths[0] == depths[1] { 1 } else { 2 }];
        let (count, _, bytes) = pyramid(size);
        let pyramid = graph.buffer("reflections depth pyramid", bytes);
        let mut levels = [None; MOST_LEVELS];
        for (i, level) in levels.iter_mut().take(count).enumerate() {
            let pass = graph.compute(label!("reflections depth"));
            let pass = match i {
                0 => (distinct.iter().chain([&back])).fold(pass, |pass, &depth| pass.sample(depth)),
                _ => pass,
            };
            *level = Some(pass.write_buffer(pyramid).add());
        }
        let kept = graph.target(first);
        let reflected = graph.target(first + 1);
        let surfaces = graph.target(first + 2);
        let trace = (graph.compute(label!("reflections")))
            .read_buffer(pyramid)
            .sample(kept)
            .sample(back);
        let sampled = distinct.iter().chain(normals.iter().flatten());
        let trace = sampled.fold(trace, |trace, &image| trace.sample(image));
        let trace = trace.overwrite(reflected).overwrite(surfaces).add();
        let blurs = std::array::from_fn(|_| {
            (graph.compute(label!("reflections blur")))
                .write(reflected)
                .write(surfaces)
                .add()
        });
        Plan {
            size,
            depths,
            back,
            normals,
            pyramid,
            levels,
            kept,
            reflected,
            surfaces,
            trace,
            blurs,
        }
    }

    /// Declares in `graph` the keeping of `shown` for the next frame's reflections.
    ///
    /// `shown` is the view's drawn and resolved colors at `shown_size`, which TAA may have resolved
    /// above the drawn `size`. They are kept at `size` in the [`Images`]' first, at target `first`.
    pub(crate) fn plan_keep(
        graph: &mut Graph,
        first: usize,
        shown: ImageId,
        shown_size: [u32; 2],
        size: [u32; 2],
    ) -> Keep {
        let kept = graph.target(first);
        let pass = (graph.compute(label!("reflections keep")))
            .sample(shown)
            .overwrite(kept)
            .add();
        Keep {
            pass,
            shown,
            shown_size,
            kept,
            size,
        }
    }

    /// Records `plan`'s passes as the frame's next, for the view as `seen` says the frame draws it.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan, seen: &Seen) -> Result<()> {
        let (count, starts, _) = pyramid(plan.size);
        let dispatch = |size: [u32; 2]| [size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1];
        let Unprojection {
            view_mul,
            view_add,
            depth_mul,
            depth_add,
        } = Unprojection::new(seen.clip_from_view);
        for (level, &pass) in plan.levels.iter().flatten().enumerate() {
            let mut pass = frame.compute(pass);
            let size = level_size(plan.size, level);
            let push = match level {
                0 => Push {
                    pyramid: pass.address(plan.pyramid),
                    depths: plan.depths.map(|depth| pass.sampled(depth)),
                    size,
                    back: pass.sampled(plan.back),
                    depth_mul,
                    depth_add,
                    thickness: seen.settings.thickness,
                    ..Push::default()
                },
                _ => Push {
                    pyramid: pass.address(plan.pyramid),
                    size,
                    source_size: level_size(plan.size, level - 1),
                    source: starts[level - 1],
                    target: starts[level],
                    ..Push::default()
                },
            };
            pass.set_pipeline(if level == 0 {
                &self.depth
            } else {
                &self.reduce
            });
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(dispatch(size));
        }
        // The shader's view space has Z ahead. The world's views look down -Z.
        let ahead = Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        let mut pass = frame.compute(plan.trace);
        let normals =
            (plan.normals).map(|normals| normals.map_or(0, |normals| pass.sampled(normals)));
        let trace = Trace {
            previous_clip_from_view: seen.kept_clip_from_world * seen.world_from_view * ahead,
            view_from_world: ahead * seen.world_from_view.inverse(),
            view_mul: view_mul.to_array(),
            view_add: view_add.to_array(),
            depth_mul,
            depth_add,
            size: plan.size,
            colors: pass.sampled(plan.kept),
            target: pass.storage(plan.reflected, 0),
            surfaces: pass.storage(plan.surfaces, 0),
            levels: count as u32,
            distance: seen.settings.distance,
            thickness: seen.settings.thickness,
            starts,
            scale: seen.kept_scale,
            normals,
            rays: seen.rays.into(),
            unused: [0; 2],
        };
        let push = Push {
            pyramid: pass.address(plan.pyramid),
            trace: pass.upload(bytemuck::bytes_of(&trace))?.address(),
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            size: plan.size,
            back: pass.sampled(plan.back),
            ..Push::default()
        };
        pass.set_pipeline(&self.trace);
        pass.push_constants(bytemuck::bytes_of(&push));
        // Over the padding too, because the trace clears it.
        let [width, height] = padded(plan.size);
        pass.dispatch(dispatch([width, height]));
        drop(pass);
        let mut finer = [width, height];
        for (level, (&blur, size)) in
            (1..).zip(plan.blurs.iter().zip(mip_sizes(width, height).skip(1)))
        {
            let mut pass = frame.compute(blur);
            let push = Push {
                size,
                source_size: finer,
                source: pass.storage(plan.reflected, level - 1),
                target: pass.storage(plan.reflected, level),
                surfaces: [level - 1, level].map(|level| pass.storage(plan.surfaces, level)),
                ..Push::default()
            };
            pass.set_pipeline(&self.blur);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(dispatch(size));
            finer = size;
        }
        Ok(())
    }

    /// Records `keep`'s pass as the frame's next.
    ///
    /// Once submitted, the frame notes it with [`Images::kept`].
    pub(crate) fn keep(&self, frame: &mut Frame<'_>, keep: &Keep) {
        let mut pass = frame.compute(keep.pass);
        let push = Push {
            size: keep.size,
            source_size: keep.shown_size,
            source: pass.sampled(keep.shown),
            target: pass.storage(keep.kept, 0),
            ..Push::default()
        };
        pass.set_pipeline(&self.keep);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = keep.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_kept_view_moves_with_the_origin() {
        let viewpoint = crate::Viewpoint {
            position: gg_core::math::DVec3::new(2.0, -1.0, 5.0),
            rotation: gg_core::math::Quat::from_rotation_y(0.3),
            projection: crate::Projection::Perspective {
                fov: 0.8,
                near: 0.1,
            },
        };
        let clip_from_world = viewpoint.view_projection(1.5);
        let mut images = Images::default();
        images.kept(7, [64, 32], clip_from_world, 0.5);
        let by = Vec3::new(1024.0, 0.0, -2048.0);
        images.moved(by);
        let (moved, exposure) = images.traced_against(8, [64, 32]).expect("kept");
        assert_eq!(exposure, 0.5);
        let p = Vec3::new(0.3, 1.2, -3.0);
        let (was, is) = (
            clip_from_world.project_point3(p),
            moved.project_point3(p - by),
        );
        assert!(is.abs_diff_eq(was, 1e-4), "{is}, not {was}");
    }

    /// Levels lie back to back, as the shader reads them, and are no more than its most.
    #[test]
    fn the_pyramid_halves_the_view_to_a_texel() {
        let (count, starts, bytes) = pyramid([5, 3]);
        // 5 by 3, 3 by 2, 2 by 1, 1 by 1.
        assert_eq!(count, 4);
        assert_eq!(starts[..4], [0, 15, 21, 23]);
        assert_eq!(bytes, 24 * 8);
        assert_eq!(pyramid([1, 1]).0, 1);
        let (count, starts, _) = pyramid([1280, 720]);
        assert_eq!(count, 12);
        assert_eq!(starts[1], 1280 * 720);
        assert_eq!(level_size([1280, 720], 11), [1, 1]);
        assert_eq!(pyramid([4096, 4096]).0, MOST_LEVELS);
        assert_eq!(level_size([1280, 720], 4), [80, 45]);
        assert_eq!(level_size([1281, 721], 4), [81, 46]);
    }

    /// The padding reaches whole texels of the last level. A view a few pixels across still has
    /// one.
    #[test]
    fn the_reflections_pad_the_view_to_their_last_levels_texels() {
        assert_eq!(padded([1280, 720]), [1280, 768]);
        assert_eq!(padded([1281, 64]), [1344, 64]);
        assert_eq!(padded([4, 16]), [64, 64]);
    }

    /// Kept colors are traced against only at the same size, with the exposure they were kept at.
    ///
    /// They aren't once the images go, like for a frame without reflections or a resize, even if
    /// the next frame number comes. Images made again hold nothing.
    #[test]
    fn colors_are_traced_against_by_the_next_frame_alone_until_their_images_go() {
        let mut images = Images::default();
        let drawn = Mat4::from_translation(Vec3::new(1.0, 2.0, 3.0));
        assert_eq!(images.traced_against(1, [8, 4]), None);
        images.kept(5, [8, 4], drawn, 0.25);
        assert_eq!(images.traced_against(6, [8, 4]), Some((drawn, 0.25)));
        assert_eq!(images.traced_against(7, [8, 4]), None);
        assert_eq!(images.traced_against(5, [8, 4]), None);
        assert_eq!(images.traced_against(6, [8, 5]), None);
        images.forget();
        assert_eq!(images.traced_against(6, [8, 4]), None);
    }

    #[test]
    fn only_a_positive_finite_distance_thickness_and_max_roughness_reflect() {
        assert!(Reflections::default().reflects());
        let base = Reflections::default();
        for broken in [
            Reflections {
                distance: 0.0,
                ..base
            },
            Reflections {
                distance: f32::INFINITY,
                ..base
            },
            Reflections {
                thickness: -1.0,
                ..base
            },
            Reflections {
                thickness: f32::NAN,
                ..base
            },
            Reflections {
                max_roughness: 0.0,
                ..base
            },
        ] {
            assert!(!broken.reflects(), "{broken:?}");
        }
    }
}
