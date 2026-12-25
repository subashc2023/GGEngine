//! What the view's nearest glass reflects off the view, by rays.
//!
//! Glass reflects what the view shows, by its own steps through the depth
//! (`shaders/refraction.slang`), and a window facing the camera mirrors what's behind the camera.
//! Where the frame traces its opaque reflections, it traces the nearest layer of smooth glass too:
//! a mirror ray a pixel, by the same shader. The glass pass takes what they found where the view
//! showed nothing. Under antialiasing over time, half the pixels trace each frame, by turns, and the
//! rest take the mean of the four beside them.
//!
//! The nearest glass draws its normals and depth first ([`Way::GlassFront`]), then
//! `shaders/glass_rays.slang` lists the pixels it shows in.
//!
//! [`Way::GlassFront`]: crate::mesh::Way::GlassFront

use std::mem::offset_of;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec3};
use gg_core::{Result, label};
use gg_gpu::{BufferId, ComputePass, Frame, Graph, ImageId, PassId, RenderPass};

use super::{ReflectionPass, RtPlanInputs, RtRecordInputs, RtReflectionData, Seen};
use crate::ao::Unprojection;
use crate::mesh::FrameData;
use crate::trace::{TraceData, TracePush};

pub(super) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/glass_rays.spv"));

/// Pixels across and down per workgroup: `GROUP` in `shaders/glass_rays.slang`.
const GROUP: u32 = 8;

/// How far the rays reach, in world units: as far as there's anything.
///
/// A window mirrors what's across the street, mostly past [`Reflections::distance`]. That spares an
/// opaque surface's rays only the shading of what they hit, since each walks the whole scene to
/// find it. Glass that let such a hit go would show the sky in its place.
///
/// [`Reflections::distance`]: super::Reflections::distance
const REACH: f32 = 1.0e30;

/// `ALL_PIXELS` in `shaders/glass_rays.slang`.
const ALL_PIXELS: u32 = 2;

/// `Push` in `shaders/glass_rays.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Push {
    world_from_ahead: Mat4,
    listed: u64,
    dispatch_args: u64,
    size: [u32; 2],
    opaque: u32,
    front: u32,
    normals: u32,
    reflected: u32,
    turn: u32,
    _pad: u32,
}

const _: () = {
    assert!(offset_of!(Push, listed) == 64);
    assert!(offset_of!(Push, dispatch_args) == 72);
    assert!(offset_of!(Push, size) == 80);
    assert!(offset_of!(Push, opaque) == 88);
    assert!(offset_of!(Push, front) == 92);
    assert!(offset_of!(Push, normals) == 96);
    assert!(offset_of!(Push, reflected) == 100);
    assert!(offset_of!(Push, turn) == 104);
    assert!(size_of::<Push>() == 112);
};

/// The rays of a frame's nearest glass, in its graph.
#[derive(Clone, Copy)]
pub(crate) struct GlassRays {
    size: [u32; 2],
    /// The pass that draws the nearest glass's normals and depth.
    pub(crate) front: PassId,
    /// The depth of what's opaque, and of the nearest glass.
    opaque: ImageId,
    pub(crate) depth: ImageId,
    /// The nearest glass's normals, then the traced surfaces, whose lengths past 1 are the shares
    /// of the rays that found the sky.
    pub(crate) surfaces: ImageId,
    pub(crate) reflected: ImageId,
    listed: BufferId,
    dispatch_args: BufferId,
    reset: PassId,
    list: PassId,
    prepare: PassId,
    trace: PassId,
}

impl GlassRays {
    /// Declares in `graph` the rays of the nearest glass in a view `size` pixels, whose opaque
    /// depth is `opaque`. `draw` has a pass read what drawing the glass takes, and `scene` is what
    /// the rays read.
    pub(crate) fn plan(
        graph: &mut Graph,
        opaque: ImageId,
        size: [u32; 2],
        scene: &RtPlanInputs,
        draw: impl for<'g> FnOnce(RenderPass<'g>) -> RenderPass<'g>,
    ) -> Self {
        let depth = graph.depth("glass front depth", size);
        let surfaces = graph.normals("glass front normals", size);
        let reflected = graph.hdr("glass reflections", size);
        let front = (draw(graph.render(label!("glass front"))))
            .clear(surfaces, [0.0; 4])
            .depth(depth)
            .add();
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        let listed = graph.buffer("glass rays", pixels * 4);
        let dispatch_args = graph.buffer("glass rays dispatch", 16);
        let counted = |pass: ComputePass<'_>| pass.write_buffer(dispatch_args).add();
        let reset = counted(graph.compute(label!("glass rays reset")));
        let list = counted(
            (graph.compute(label!("glass rays")))
                .sample(opaque)
                .sample(depth)
                .write(surfaces)
                .overwrite(reflected)
                .write_buffer(listed),
        );
        let prepare = counted(graph.compute(label!("glass rays dispatch")));
        let trace = scene
            .read(graph.compute(label!("glass reflections")))
            .indirect(dispatch_args)
            .read_buffer(listed)
            .sample(depth)
            .write(reflected)
            .write(surfaces)
            .add();
        Self {
            size,
            front,
            opaque,
            depth,
            surfaces,
            reflected,
            listed,
            dispatch_args,
            reset,
            list,
            prepare,
            trace,
        }
    }

    /// Upper-bounds the frame-arena bytes [`ReflectionPass::record_glass`] uploads.
    pub(crate) fn upload_bytes() -> u64 {
        ReflectionPass::rt_upload_bytes()
    }
}

impl ReflectionPass {
    /// Records `rays`' passes after the nearest glass has drawn, as the frame's next, for the view
    /// as `seen` says the frame draws it. `noise` is the frame's
    /// [`sky_noise`](FrameData::sky_noise), by which the pixels take turns.
    pub(crate) fn record_glass(
        &self,
        frame: &mut Frame<'_>,
        rays: &GlassRays,
        seen: &Seen,
        scene: &RtRecordInputs<'_>,
        noise: u32,
    ) -> Result<()> {
        // The shaders' view space has Z ahead. The world's views look down -Z.
        let world_from_ahead = seen.world_from_view * Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        let pipelines = self.rt.as_ref().expect("made before a frame that traces");
        // The depth pyramid's shader zeroes the count, and over no texels, that's all it does.
        let mut pass = frame.compute(rays.reset);
        let push = super::Push {
            source: 1,
            dispatch_args: pass.address(rays.dispatch_args),
            ..super::Push::default()
        };
        pass.set_pipeline(&self.depth);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([1, 1, 1]);
        drop(pass);
        let mut pass = frame.compute(rays.list);
        let push = Push {
            world_from_ahead,
            listed: pass.address(rays.listed),
            dispatch_args: pass.address(rays.dispatch_args),
            size: rays.size,
            opaque: pass.sampled(rays.opaque),
            front: pass.sampled(rays.depth),
            normals: pass.storage(rays.surfaces, 0),
            reflected: pass.storage(rays.reflected, 0),
            // The second bit: antialiasing moves the view left or right by the first, so by that one,
            // each pixel would trace only one side of itself.
            turn: if noise == 0 {
                ALL_PIXELS
            } else {
                (noise / 2) % 2
            },
            _pad: 0,
        };
        pass.set_pipeline(&pipelines.glass);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [width, height] = rays.size;
        pass.dispatch([width.div_ceil(GROUP), height.div_ceil(GROUP), 1]);
        drop(pass);
        let mut pass = frame.compute(rays.prepare);
        let push = super::Push {
            size: rays.size,
            dispatch_args: pass.address(rays.dispatch_args),
            ..super::Push::default()
        };
        pass.set_pipeline(&self.prepare_dispatch);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch([1, 1, 1]);
        drop(pass);
        let mut pass = frame.compute(rays.trace);
        let traced = scene.traced;
        if traced.traced_address() == 0 || (traced.uses_queries() && traced.tree_address() == 0) {
            return Ok(());
        }
        let Unprojection {
            view_mul,
            view_add,
            depth_mul,
            depth_add,
        } = Unprojection::new(seen.clip_from_view);
        let depth = pass.sampled(rays.depth);
        let rt = RtReflectionData {
            world_from_ahead,
            view_mul: view_mul.to_array(),
            view_add: view_add.to_array(),
            depth_mul,
            depth_add,
            distance: REACH,
            // A mirror's ray a pixel, whatever antialiasing the opaque ones spread under.
            lobes: 0,
            size: rays.size,
            depths: [depth; 2],
            reflected: pass.storage(rays.reflected, 0),
            surfaces: pass.storage(rays.surfaces, 0),
            _pad1: [0; 2],
        };
        let lit: FrameData = (scene.frame_data)(&|image| pass.sampled(image));
        let data = TraceData::scene(traced.data());
        let push = TracePush {
            trace: pass.upload(bytemuck::bytes_of(&data))?.address(),
            frame: pass.upload(bytemuck::bytes_of(&lit))?.address(),
            traced: traced.traced_address(),
            sums: pass.address(rays.listed),
            emitters: 0,
            tree: 0,
            sky: pass.address(rays.dispatch_args),
            coat: scene.coat,
            emitter_count: 0,
            pass_param: 0,
            probes: pass.upload(bytemuck::bytes_of(&rt))?.address(),
        };
        pass.set_pipeline(&pipelines.shade);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch_indirect(rays.dispatch_args, 0);
        Ok(())
    }
}
