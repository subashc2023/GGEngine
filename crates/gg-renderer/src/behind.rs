//! What's behind glass: the view as drawn before it, for glass's rays to find
//! (`shaders/refraction.slang`): what it reflects, and what glass that bends light or blurs it lets
//! through.
//!
//! On a frame that draws glass, the view's pass that draws glass splits there ([`Part`]). Before
//! the split, the back faces of solids' glass that bends light draw into a depth and normals of
//! their own ([`Way::GlassBacks`]), from which the rays leave the solids. Between the halves,
//! `shaders/behind.slang` copies the view's colors and depth. The colors come in levels, each half
//! the last, which blur what rough glass reflects and lets through.
//!
//! What blends after the scene's place splits at the nearest glass, by the shaders that split
//! ([`SplitData`]). The nearest glass's depth draws alone first, either face
//! ([`Way::GlassDepth`]). Fragments behind it draw before the copy, so glass covers them as it
//! covers what's opaque, and the rest draw after glass. So each fragment meets one layer of glass
//! in its right order.
//!
//! [`Part`]: crate::mesh::Part
//! [`Way::GlassBacks`]: crate::mesh::Way::GlassBacks
//! [`Way::GlassDepth`]: crate::mesh::Way::GlassDepth

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::Mat4;
use gg_core::{Result, label};
use gg_gpu::{ComputePipeline, Device, Frame, Graph, ImageId, PassId};

use crate::reflections::GlassRays;

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/behind.spv"));

/// The most levels of the colors: `BEHIND_LEVELS` in `shaders/mesh.slang`.
///
/// The last of a view 4,096 pixels on its shorter side has texels of 64 pixels, which blur a point
/// by about 45 pixels (a standard deviation), as the reflections' last level does.
pub(crate) const LEVELS: usize = 7;

/// Texels across and down per workgroup: `GROUP` in `shaders/behind.slang`.
const GROUP: u32 = 8;

/// The debug names of the colors' levels.
const NAMES: [&str; LEVELS] = [
    "behind glass",
    "behind glass 1",
    "behind glass 2",
    "behind glass 3",
    "behind glass 4",
    "behind glass 5",
    "behind glass 6",
];

/// How many levels a view of `size` pixels has: down to a texel on its shorter side, at most
/// [`LEVELS`].
fn levels(size: [u32; 2]) -> usize {
    let shorter = size[0].min(size[1]).max(1);
    (shorter.ilog2() as usize + 1).min(LEVELS)
}

/// The sizes of the levels of a view of `size` pixels: the view's, then each half the one before,
/// rounded up.
fn sizes(size: [u32; 2]) -> impl Iterator<Item = [u32; 2]> {
    std::iter::successors(Some(size), |size| Some(size.map(|side| side.div_ceil(2))))
}

/// `Push` in `shaders/behind.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, Default, NoUninit)]
struct Push {
    size: [u32; 2],
    source_size: [u32; 2],
    source: u32,
    target: u32,
    depth: u32,
    depth_target: u32,
}

const _: () = {
    assert!(offset_of!(Push, size) == 0);
    assert!(offset_of!(Push, source_size) == 8);
    assert!(offset_of!(Push, source) == 16);
    assert!(offset_of!(Push, target) == 20);
    assert!(offset_of!(Push, depth) == 24);
    assert!(offset_of!(Push, depth_target) == 28);
    assert!(size_of::<Push>() == 32);
    assert!(size_of::<Push>() <= 128);
};

/// What glass reads of the view behind it: `Behind` in `shaders/mesh.slang`, field for field. All
/// 0 in every pass but the one drawing glass.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct BehindData {
    /// From clip space to the world: the inverse of the draws' world-to-clip.
    world_from_clip: Mat4,
    /// The colors' levels, bindless, and how many there are.
    colors: [u32; LEVELS],
    levels: u32,
    /// The view's depth as drawn before glass, bindless.
    depth: u32,
    /// The depth and normals of solids' back faces, bindless, or 0 for none.
    backs: u32,
    back_normals: u32,
    /// How far behind what the depth shows a ray may pass and still find it, in world units.
    thickness: f32,
}

const _: () = {
    assert!(offset_of!(BehindData, world_from_clip) == 0);
    assert!(offset_of!(BehindData, colors) == 64);
    assert!(offset_of!(BehindData, levels) == 92);
    assert!(offset_of!(BehindData, depth) == 96);
    assert!(offset_of!(BehindData, backs) == 100);
    assert!(offset_of!(BehindData, back_normals) == 104);
    assert!(offset_of!(BehindData, thickness) == 108);
    assert!(size_of::<BehindData>() == 112);
};

/// What glass finds past what [`BehindData`] holds: `GlassFound` in
/// `shaders/mesh.slang`, field for field. All 0 in every pass but the one drawing glass.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct GlassData {
    /// What the solids' glass past their nearest back faces takes of the light behind it,
    /// bindless, or 0 for none.
    beyond: u32,
    /// What the nearest glass's rays found off the view, their surfaces, and that glass's depth,
    /// bindless, or 0 for none ([`GlassRays`]).
    traced: u32,
    traced_surfaces: u32,
    front: u32,
}

const _: () = {
    assert!(offset_of!(GlassData, beyond) == 0);
    assert!(offset_of!(GlassData, traced) == 4);
    assert!(offset_of!(GlassData, traced_surfaces) == 8);
    assert!(offset_of!(GlassData, front) == 12);
    assert!(size_of::<GlassData>() == 16);
};

/// Where what blends splits at the view's nearest glass: `Split` in `shaders/mesh.slang`, field
/// for field. All 0, drawing it whole, in every pass but the two that draw it apart.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, NoUninit)]
pub(crate) struct SplitData {
    /// The depth of the nearest glass, bindless ([`Way::GlassDepth`](crate::mesh::Way::GlassDepth)).
    depth: u32,
    /// Which side the pass draws: `SPLIT_BEHIND` (1) or `SPLIT_IN_FRONT` (2) in
    /// `shaders/mesh.slang`.
    side: u32,
}

const _: () = {
    assert!(offset_of!(SplitData, depth) == 0);
    assert!(offset_of!(SplitData, side) == 4);
    assert!(size_of::<SplitData>() == 8);
};

impl SplitData {
    /// What's behind the glass whose depth is bindless texture `depth`, for the pass before glass
    /// ([`Part::BehindGlass`](crate::mesh::Part::BehindGlass)).
    pub(crate) fn behind(depth: u32) -> Self {
        Self { depth, side: 1 }
    }

    /// What isn't behind it, for the pass of glass
    /// ([`Part::FromGlass`](crate::mesh::Part::FromGlass)).
    pub(crate) fn in_front(depth: u32) -> Self {
        Self { depth, side: 2 }
    }
}

pub(crate) struct BehindPass {
    copy: ComputePipeline,
    /// Built lazily on the first frame that draws rough glass.
    down: Option<ComputePipeline>,
}

/// The back faces of solids' glass that bends light, drawn alone in a frame's graph
/// ([`Way::GlassBacks`](crate::mesh::Way::GlassBacks)), and what such glass past them takes of the
/// light ([`Way::GlassBeyond`](crate::mesh::Way::GlassBeyond)).
#[derive(Clone, Copy)]
pub(crate) struct Backs {
    pub(crate) pass: PassId,
    pub(crate) depth: ImageId,
    pub(crate) normals: ImageId,
    pub(crate) beyond_pass: PassId,
    pub(crate) beyond: ImageId,
}

/// What's behind a frame's glass, in its graph.
pub(crate) struct Plan {
    size: [u32; 2],
    /// The view's colors and depth, as drawn before glass.
    hdr: ImageId,
    view_depth: ImageId,
    /// The back faces of solids' glass that bends light, where the frame draws such glass.
    pub(crate) backs: Option<Backs>,
    /// The copy, into the first level and the depth.
    copy: PassId,
    /// Active levels: `1` for smooth glass, or `levels(size)` for rough glass.
    levels: usize,
    colors: [Option<ImageId>; LEVELS],
    depth: ImageId,
    /// Each later level, from the one before.
    downs: [Option<PassId>; LEVELS - 1],
}

impl Plan {
    /// Declares in `graph` what's behind glass, in a view `size` pixels drawn into `hdr` and
    /// `view_depth`, after `backs`. Builds only level 0 unless `rough` is true.
    pub(crate) fn new(
        graph: &mut Graph,
        hdr: ImageId,
        view_depth: ImageId,
        size: [u32; 2],
        backs: Option<Backs>,
        rough: bool,
    ) -> Self {
        let count = if rough { levels(size) } else { 1 };
        let mut colors = [None; LEVELS];
        for (i, (level, size)) in colors.iter_mut().zip(sizes(size)).take(count).enumerate() {
            *level = Some(graph.hdr(NAMES[i], size));
        }
        let first = colors[0].expect("a first level");
        let depth = graph.scalar("behind glass depth", size);
        let copy = (graph.compute(label!("behind glass")))
            .sample(hdr)
            .sample(view_depth)
            .overwrite(first)
            .overwrite(depth)
            .add();
        let mut downs = [None; LEVELS - 1];
        for (i, down) in downs.iter_mut().take(count - 1).enumerate() {
            let (finer, coarser) = (colors[i], colors[i + 1]);
            let (finer, coarser) = (finer.expect("a level"), coarser.expect("a level"));
            let pass = graph.compute(label!("behind glass level"));
            *down = Some(pass.sample(finer).overwrite(coarser).add());
        }
        Self {
            size,
            hdr,
            view_depth,
            backs,
            copy,
            levels: count,
            colors,
            depth,
            downs,
        }
    }

    /// What the pass drawing such glass samples.
    pub(crate) fn sampled(&self) -> impl Iterator<Item = ImageId> + '_ {
        let backs = self
            .backs
            .iter()
            .flat_map(|backs| [backs.depth, backs.normals, backs.beyond]);
        (self.colors.iter().flatten().copied())
            .chain([self.depth])
            .chain(backs)
    }

    /// The frame's data of it for the pass drawing such glass, whose draws take the world to clip
    /// space by `clip_from_world`: its images by their bindless indices, which `sampled` gives.
    pub(crate) fn data(
        &self,
        sampled: impl Fn(ImageId) -> u32,
        clip_from_world: Mat4,
        thickness: f32,
    ) -> BehindData {
        let backs = self
            .backs
            .map(|backs| (sampled(backs.depth), sampled(backs.normals)));
        let (backs, back_normals) = backs.unwrap_or_default();
        let first = sampled(self.colors[0].expect("a first level"));
        BehindData {
            world_from_clip: clip_from_world.inverse(),
            colors: self.colors.map(|level| level.map_or(first, &sampled)),
            levels: self.levels as u32,
            depth: sampled(self.depth),
            backs,
            back_normals,
            thickness,
        }
    }

    /// The rest that pass reads, `rays` those of the nearest glass, where the frame traces them.
    pub(crate) fn glass_data(
        &self,
        sampled: impl Fn(ImageId) -> u32,
        rays: Option<GlassRays>,
    ) -> GlassData {
        let rays = rays.map(|rays| [rays.reflected, rays.surfaces, rays.depth].map(&sampled));
        let [traced, traced_surfaces, front] = rays.unwrap_or_default();
        GlassData {
            beyond: self.backs.map_or(0, |backs| sampled(backs.beyond)),
            traced,
            traced_surfaces,
            front,
        }
    }

    /// The frame's data for the pass that draws what's past the solids' back faces
    /// ([`Backs::beyond_pass`]), which samples only `backs`' depth and normals, and the view's
    /// depth.
    pub(crate) fn beyond_data(
        &self,
        backs: Backs,
        sampled: impl Fn(ImageId) -> u32,
        clip_from_world: Mat4,
    ) -> BehindData {
        BehindData {
            world_from_clip: clip_from_world.inverse(),
            depth: sampled(self.view_depth),
            backs: sampled(backs.depth),
            back_normals: sampled(backs.normals),
            ..BehindData::default()
        }
    }
}

impl BehindPass {
    /// Builds the copy pipeline; [`make_down`](Self::make_down) builds the blur pyramid pipeline
    /// lazily when rough glass appears.
    pub(crate) fn new(device: &Arc<Device>) -> Result<Self> {
        Ok(Self {
            copy: ComputePipeline::new(device, "behind glass", SPIRV, c"copy_main")?,
            down: None,
        })
    }

    pub(crate) fn has_down(&self) -> bool {
        self.down.is_some()
    }

    pub(crate) fn make_down(device: &Arc<Device>) -> Result<ComputePipeline> {
        ComputePipeline::new(device, "behind glass level", SPIRV, c"down_main")
    }

    pub(crate) fn install_down(&mut self, down: ComputePipeline) {
        self.down = Some(down);
    }

    /// Records `plan`'s copy and any blur levels as the frame's next passes.
    pub(crate) fn record(&self, frame: &mut Frame<'_>, plan: &Plan) {
        let dispatch = |size: [u32; 2]| [size[0].div_ceil(GROUP), size[1].div_ceil(GROUP), 1];
        let first = plan.colors[0].expect("a first level");
        let mut pass = frame.compute(plan.copy);
        let push = Push {
            size: plan.size,
            source_size: plan.size,
            source: pass.sampled(plan.hdr),
            target: pass.storage(first, 0),
            depth: pass.sampled(plan.view_depth),
            depth_target: pass.storage(plan.depth, 0),
        };
        pass.set_pipeline(&self.copy);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(dispatch(plan.size));
        drop(pass);
        if plan.downs[0].is_none() {
            return;
        }
        let down_pipeline = self
            .down
            .as_ref()
            .expect("behind down pipeline prepared before frame");
        let mut finer_size = plan.size;
        for (i, (down, size)) in plan.downs.iter().zip(sizes(plan.size).skip(1)).enumerate() {
            let Some(down) = *down else {
                break;
            };
            let (finer, coarser) = (plan.colors[i], plan.colors[i + 1]);
            let (finer, coarser) = (finer.expect("a level"), coarser.expect("a level"));
            let mut pass = frame.compute(down);
            let push = Push {
                size,
                source_size: finer_size,
                source: pass.sampled(finer),
                target: pass.storage(coarser, 0),
                ..Push::default()
            };
            pass.set_pipeline(down_pipeline);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(dispatch(size));
            finer_size = size;
        }
    }
}
