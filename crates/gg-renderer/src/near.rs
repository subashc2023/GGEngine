//! The light that reaches each point the view shows from all around: the sky's and what surfaces
//! send on, gathered by a ray a pixel.
//!
//! It runs with bounce light, in place of ambient occlusion and of the probes' light on what's
//! opaque. Probes stand too far apart to see what's near a point, so under them a contact doesn't
//! darken and a wall doesn't color the floor beside it. Each pixel of the gather traces a ray over
//! its surface through the scene bounce light's probes trace (`shaders/near_rays.slang`), and takes
//! the probes' light only where the ray ends. `shaders/near_light.slang` averages the rays over
//! frames and neighbors, into an image of the view's size that shading reads.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::math::{Mat4, Vec3};
use gg_core::{Result, label};
use gg_gpu::{
    BufferId, ComputePass, ComputePipeline, Device, Frame, Graph, ImageId, PassId, StorageFormat,
};

use crate::ao::{History, Unprojection};
use crate::reflections::{RtPlanInputs, RtRecordInputs};
use crate::trace::{QUERIED, TraceData, TracePush, WALKED};

static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/near_light.spv"));

/// Pixels across and down a workgroup: `GROUP` in `shaders/near_light.slang`.
const GROUP: u32 = 8;

/// How many times the averaged rays blur over their neighbors, each twice as far apart as the last.
const BLURS: usize = 4;

/// Bytes a pixel of the gather takes: its ray, `NEAR_RAY` words in `shaders/near_rays.slang`, and
/// its average, `HELD` words in `shaders/near_light.slang`.
const RAY: u64 = 20;
const HELD: u64 = 20;

/// The most pixels a view can have and still gather a ray for each: past it, one for 2 by 2.
const HALF_ABOVE: u64 = 1920 * 1080;

/// Of each this many pixels of the gather across and down, one traces a ray a frame.
const EVERY: u32 = 2;

/// The most rays a pixel's light is the mean of.
const MOST_RAYS: u32 = 64;

/// The most while bounce light's probes start over: `CHANGING` in `shaders/near_light.slang`.
const CHANGING_RAYS: u32 = 3;

/// How near something hides a point from the sky's reflection, in world units.
const OPEN_RADIUS: f32 = 0.5;

/// Frame targets the gather's [`History`] takes, from [`NearPass::plan`]'s `first`.
pub(crate) const TARGETS: usize = 10;

/// What it keeps: the light, its ways, how near what its rays found is, the light of its last few rays,
/// and how surely what it holds is gone, each for the frame before and this one.
const KEPT: [(&str, StorageFormat); TARGETS] = [
    ("near light kept 0", StorageFormat::Rgba16f),
    ("near light kept 1", StorageFormat::Rgba16f),
    ("near light ways 0", StorageFormat::Rgba16f),
    ("near light ways 1", StorageFormat::Rgba16f),
    ("near light nearness 0", StorageFormat::R32f),
    ("near light nearness 1", StorageFormat::R32f),
    ("near light lately 0", StorageFormat::Rgba16f),
    ("near light lately 1", StorageFormat::Rgba16f),
    ("near light gone 0", StorageFormat::R32f),
    ("near light gone 1", StorageFormat::R32f),
];

/// The size a view of `size` gathers its light at.
pub(crate) fn gather_size(size: [u32; 2]) -> [u32; 2] {
    if u64::from(size[0]) * u64::from(size[1]) > HALF_ABOVE {
        size.map(|side| side.div_ceil(2))
    } else {
        size
    }
}

/// `NearRays` in `shaders/near_rays.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Rays {
    world_from_ahead: Mat4,
    previous_clip_from_world: Mat4,
    view_mul: [f32; 2],
    view_add: [f32; 2],
    size: [u32; 2],
    view: [u32; 2],
    step: u32,
    noise: u32,
    seed: u32,
    every: u32,
    taken: u32,
    pad: u32,
    found: u64,
    previous: [u32; 2],
    scale: f32,
    unused: u32,
}

const _: () = {
    assert!(offset_of!(Rays, size) == 144);
    assert!(offset_of!(Rays, step) == 160);
    assert!(offset_of!(Rays, found) == 184);
    assert!(offset_of!(Rays, scale) == 200);
};

/// `Near` in `shaders/near_light.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Near {
    world_from_ahead: Mat4,
    previous_clip_from_world: Mat4,
    clip_from_world: Mat4,
    view_mul: [f32; 2],
    view_add: [f32; 2],
    depth_mul: f32,
    depth_add: f32,
    size: [u32; 2],
    view: [u32; 2],
    depths: [u32; 2],
    motions: [u32; 2],
    normals: [u32; 2],
    previous: [u32; 2],
    kept: [u32; 2],
    target: u32,
    taken: u32,
    scale: f32,
    radius: f32,
    step: u32,
    noise: u32,
    most: f32,
    starts: u32,
    previous_nearness: u32,
    kept_nearness: u32,
    previous_lately: u32,
    kept_lately: u32,
    previous_gone: u32,
    kept_gone: u32,
    relit: u32,
    unused: u32,
    frame: u64,
}

const _: () = {
    assert!(offset_of!(Near, view_mul) == 192);
    assert!(offset_of!(Near, size) == 216);
    assert!(offset_of!(Near, target) == 272);
    assert!(offset_of!(Near, previous_nearness) == 304);
    assert!(offset_of!(Near, previous_lately) == 312);
    assert!(offset_of!(Near, frame) == 336);
};

/// `NearPush` in `shaders/near_light.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Push {
    near: u64,
    found: u64,
    from: u64,
    to: u64,
    apart: u32,
    last: u32,
}

/// Gathers the view's light: a pass of rays, one that averages them over frames, [`BLURS`] over
/// neighbors, and one that spreads the gather's pixels over the view's.
pub(crate) struct NearPass {
    rays: ComputePipeline,
    points: ComputePipeline,
    accumulate: ComputePipeline,
    blur: ComputePipeline,
    spread: ComputePipeline,
}

/// A frame's gather in its graph.
pub(crate) struct Plan {
    size: [u32; 2],
    view: [u32; 2],
    depths: [ImageId; 2],
    motions: [Option<ImageId>; 2],
    normals: [Option<ImageId>; 2],
    found: BufferId,
    emitter_tree: BufferId,
    /// The averages, which the blurs read and write by turns.
    held: [BufferId; 2],
    kept: [ImageId; 5],
    previous: [ImageId; 5],
    against: Option<Mat4>,
    image: ImageId,
    points: PassId,
    rays: PassId,
    accumulate: PassId,
    blurs: [PassId; BLURS],
    spread: PassId,
}

impl Plan {
    /// The light each of the view's opaque pixels takes from all around, over π and exposed, and
    /// in alpha how open the point is.
    pub(crate) fn image(&self) -> ImageId {
        self.image
    }
}

/// What a plan reads of the view.
pub(crate) struct Inputs {
    /// Where the nearest is what's opaque, and what drew each: its motion and its normals.
    pub(crate) depths: [ImageId; 2],
    pub(crate) motions: [Option<ImageId>; 2],
    pub(crate) normals: [Option<ImageId>; 2],
    pub(crate) view: [u32; 2],
    /// The first of the history's [`TARGETS`], and the frame's number, whose turns pick them.
    pub(crate) first: usize,
    pub(crate) frame: u64,
    /// The matrix the frame before was drawn by, without antialiasing's offset, if its light still
    /// counts.
    pub(crate) against: Option<Mat4>,
    /// The tree the traced scene's emitters are picked by.
    pub(crate) emitter_tree: BufferId,
}

/// How a frame draws the view, for its gather.
pub(crate) struct Seen {
    pub(crate) clip_from_view: Mat4,
    pub(crate) world_from_view: Mat4,
    /// From the world to clip space, without antialiasing's offset.
    pub(crate) unjittered: Mat4,
    /// The most rays a pixel's light is the mean of.
    pub(crate) most: u32,
    /// Whether bounce light's probes look for light that changed, and warm where it did.
    pub(crate) relit: bool,
    /// Frames gathered before this one.
    pub(crate) gathered: u64,
    /// What light the frame before kept is multiplied by, for this one's exposure.
    pub(crate) scale: f32,
}

impl NearPass {
    pub(crate) fn new(device: &Arc<Device>, uses_queries: bool) -> Result<Self> {
        let traced = if uses_queries { QUERIED } else { WALKED };
        let pipeline = |name, entry| ComputePipeline::new(device, name, SPIRV, entry);
        Ok(Self {
            rays: ComputePipeline::new(device, "near light rays", traced, c"near_main")?,
            points: pipeline("near light points", c"points_main")?,
            accumulate: pipeline("near light accumulate", c"accumulate_main")?,
            blur: pipeline("near light blur", c"blur_main")?,
            spread: pipeline("near light", c"spread_main")?,
        })
    }

    /// Upper-bounds the frame-arena bytes [`record`](Self::record) uploads.
    pub(crate) fn upload_bytes() -> u64 {
        let aligned = |bytes: usize| (bytes as u64).next_multiple_of(16);
        aligned(size_of::<Rays>())
            + 4 * aligned(size_of::<Near>())
            + aligned(size_of::<TraceData>())
            + 2 * aligned(size_of::<crate::mesh::FrameData>())
    }

    /// Declares the gather in `graph`. Its rays read what ray-traced reflections' do, `scene`.
    pub(crate) fn plan(graph: &mut Graph, inputs: &Inputs, scene: &RtPlanInputs) -> Plan {
        let &Inputs {
            depths,
            motions,
            normals,
            view,
            first,
            frame,
            against,
            emitter_tree,
        } = inputs;
        let size = gather_size(view);
        let distinct = |images: [Option<ImageId>; 2]| {
            let [a, b] = images;
            [a, b.filter(|_| a != b)].into_iter().flatten()
        };
        let pixels = u64::from(size[0]) * u64::from(size[1]);
        let found = graph.buffer("near light rays", pixels * RAY);
        let bytes = pixels * HELD;
        let held = [
            graph.buffer("near light held 0", bytes),
            graph.buffer("near light held 1", bytes),
        ];
        let image = graph.hdr("near light", view);
        let (into, from) = ((frame % 2) as usize, ((frame + 1) % 2) as usize);
        let [kept, previous] =
            [into, from].map(|turn| [0, 2, 4, 6, 8].map(|kind| graph.target(first + kind + turn)));
        let depths_read = || distinct(depths.map(Some));
        let points = depths_read()
            .fold(
                graph.compute(label!("near light points")),
                ComputePass::sample,
            )
            .write_buffer(found)
            .add();
        let rays = scene.read(graph.compute(label!("near light rays")));
        let rays = (against.iter().flat_map(|_| [previous[0], previous[1]]))
            .fold(rays, ComputePass::sample)
            .read_buffer(emitter_tree)
            .write_buffer(found)
            .add();
        let pass = scene
            .read(graph.compute(label!("near light accumulate")))
            .read_buffer(found);
        let pass = depths_read()
            .chain(distinct(motions))
            .chain(against.iter().flat_map(|_| previous))
            .fold(pass, ComputePass::sample);
        let accumulate = pass
            .write_buffer(held[0])
            .overwrite(kept[0])
            .overwrite(kept[1])
            .overwrite(kept[2])
            .overwrite(kept[3])
            .add();
        let blurs = std::array::from_fn(|i| {
            let pass = (graph.compute(label!("near light blur")))
                .read_buffer(found)
                .read_buffer(held[i % 2])
                .write_buffer(held[(i + 1) % 2]);
            let last = (i + 1 == BLURS).then_some(kept[4]);
            last.into_iter().fold(pass, ComputePass::overwrite).add()
        });
        let pass = (graph.compute(label!("near light")))
            .read_buffer(found)
            .read_buffer(held[BLURS % 2]);
        let spread = depths_read()
            .chain(distinct(normals))
            .fold(pass, ComputePass::sample)
            .overwrite(image)
            .add();
        Plan {
            size,
            view,
            depths,
            motions,
            normals,
            found,
            emitter_tree,
            held,
            kept,
            previous,
            against,
            image,
            points,
            rays,
            accumulate,
            blurs,
            spread,
        }
    }

    /// Records `plan`'s passes as the frame's next.
    pub(crate) fn record(
        &self,
        frame: &mut Frame<'_>,
        plan: &Plan,
        seen: &Seen,
        scene: &RtRecordInputs<'_>,
    ) -> Result<()> {
        let Unprojection {
            view_mul,
            view_add,
            depth_mul,
            depth_add,
        } = Unprojection::new(seen.clip_from_view);
        let world_from_ahead = seen.world_from_view * Mat4::from_scale(Vec3::new(1.0, 1.0, -1.0));
        let step = if plan.size == plan.view { 1 } else { 2 };
        // Each pixel's rays take 64 frames' noise by turns.
        let noise = (seen.gathered / u64::from(EVERY * EVERY) % 64) as u32;
        let groups = |size: [u32; 2]| {
            let [across, down] = size.map(|side| side.div_ceil(GROUP));
            [across, down, 1]
        };
        let previous = plan.against.unwrap_or(Mat4::IDENTITY);
        let mut pass = frame.compute(plan.points);
        let near = Near {
            world_from_ahead,
            previous_clip_from_world: previous,
            clip_from_world: seen.unjittered,
            view_mul: view_mul.to_array(),
            view_add: view_add.to_array(),
            depth_mul,
            depth_add,
            size: plan.size,
            view: plan.view,
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            motions: [0; 2],
            normals: [0; 2],
            previous: [0; 2],
            kept: [0; 2],
            target: 0,
            taken: u32::from(plan.against.is_some()),
            scale: seen.scale,
            radius: OPEN_RADIUS,
            step,
            noise,
            most: seen.most as f32,
            starts: u32::from(seen.most > CHANGING_RAYS),
            previous_nearness: 0,
            kept_nearness: 0,
            previous_lately: 0,
            kept_lately: 0,
            previous_gone: 0,
            kept_gone: 0,
            relit: u32::from(seen.relit),
            unused: 0,
            frame: 0,
        };
        let push = Push {
            near: pass.upload(bytemuck::bytes_of(&near))?.address(),
            found: pass.address(plan.found),
            from: 0,
            to: 0,
            apart: 0,
            last: 0,
        };
        pass.set_pipeline(&self.points);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.size));
        drop(pass);

        let mut pass = frame.compute(plan.rays);
        let traced = scene.traced;
        if traced.traced_address() != 0 && (!traced.uses_queries() || traced.tree_address() != 0) {
            let shaded = (scene.frame_data)(&|image| pass.sampled(image));
            let rays = Rays {
                world_from_ahead,
                view_mul: view_mul.to_array(),
                view_add: view_add.to_array(),
                size: plan.size,
                view: plan.view,
                step,
                noise,
                seed: seen.gathered as u32,
                every: EVERY,
                pad: 0,
                taken: u32::from(plan.against.is_some()),
                found: pass.address(plan.found),
                previous: [plan.previous[0], plan.previous[1]]
                    .map(|image| plan.against.map_or(0, |_| pass.sampled(image))),
                previous_clip_from_world: plan.against.unwrap_or(Mat4::IDENTITY),
                scale: seen.scale,
                unused: 0,
            };
            let push = TracePush {
                trace: pass
                    .upload(bytemuck::bytes_of(&TraceData::scene(traced.data(&pass))))?
                    .address(),
                frame: pass.upload(bytemuck::bytes_of(&shaded))?.address(),
                traced: traced.traced_address(),
                sums: 0,
                emitters: traced.emitters_address(),
                tree: pass.address(plan.emitter_tree),
                sky: 0,
                coat: scene.coat,
                emitter_count: traced.picked_emitters(),
                pass_param: 0,
                probes: pass.upload(bytemuck::bytes_of(&rays))?.address(),
            };
            pass.set_pipeline(&self.rays);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(plan.size.map(|side| side.div_ceil(EVERY))));
        }
        drop(pass);

        let mut pass = frame.compute(plan.accumulate);
        let pair = |images: [Option<ImageId>; 2], pass: &gg_gpu::Compute<'_, '_>| {
            images.map(|image| image.map_or(0, |image| pass.sampled(image)))
        };
        let [
            light,
            ways,
            previous_nearness,
            previous_lately,
            previous_gone,
        ] = plan
            .previous
            .map(|image| plan.against.map_or(0, |_| pass.sampled(image)));
        let previous = [light, ways];
        let [light, ways, kept_nearness, kept_lately] =
            [0, 1, 2, 3].map(|kind| pass.storage(plan.kept[kind], 0));
        let near = Near {
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            motions: pair(plan.motions, &pass),
            previous,
            kept: [light, ways],
            previous_nearness,
            kept_nearness,
            previous_lately,
            kept_lately,
            previous_gone,
            frame: pass
                .upload(bytemuck::bytes_of(&(scene.frame_data)(&|image| {
                    pass.sampled(image)
                })))?
                .address(),
            ..near
        };
        let push = Push {
            near: pass.upload(bytemuck::bytes_of(&near))?.address(),
            to: pass.address(plan.held[0]),
            ..push
        };
        pass.set_pipeline(&self.accumulate);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.size));
        drop(pass);
        for (i, &blur) in plan.blurs.iter().enumerate() {
            let mut pass = frame.compute(blur);
            let last = i + 1 == BLURS;
            let near = if last {
                let kept_gone = pass.storage(plan.kept[4], 0);
                pass.upload(bytemuck::bytes_of(&Near { kept_gone, ..near }))?
                    .address()
            } else {
                push.near
            };
            let push = Push {
                near,
                last: u32::from(last),
                from: pass.address(plan.held[i % 2]),
                to: pass.address(plan.held[(i + 1) % 2]),
                apart: 1 << i,
                ..push
            };
            pass.set_pipeline(&self.blur);
            pass.push_constants(bytemuck::bytes_of(&push));
            pass.dispatch(groups(plan.size));
        }
        let mut pass = frame.compute(plan.spread);
        let near = Near {
            normals: pair(plan.normals, &pass),
            depths: plan.depths.map(|depth| pass.sampled(depth)),
            target: pass.storage(plan.image, 0),
            ..near
        };
        let push = Push {
            near: pass.upload(bytemuck::bytes_of(&near))?.address(),
            from: pass.address(plan.held[BLURS % 2]),
            ..push
        };
        pass.set_pipeline(&self.spread);
        pass.push_constants(bytemuck::bytes_of(&push));
        pass.dispatch(groups(plan.view));
        Ok(())
    }
}

/// What the gather keeps from frame to frame: its images, and the exposure of the light in them.
pub(crate) struct Kept {
    pub(crate) history: History<TARGETS>,
    pub(crate) exposure: f32,
    /// Frames in a row in which bounce light's probes didn't start over.
    pub(crate) steady: u32,
    /// The frames the history had counted as it last began anew.
    began: u64,
}

impl Kept {
    /// Frames gathered since the light held began `anew`, as after a cut. Rays' noise goes by them, so
    /// a view cut to again looks as it did.
    pub(crate) fn gathered(&mut self, anew: bool) -> u64 {
        let count = self.history.count();
        if anew {
            self.began = count;
        }
        count - self.began
    }

    /// The most rays a pixel's light is the mean of: those since the probes last started over, and
    /// [`CHANGING_RAYS`] more. So its mean forgets the light they showed as they warmed, which would else
    /// go on bouncing between what the view shows. Where only some light changes, the shader tells.
    pub(crate) fn most(&self) -> u32 {
        (CHANGING_RAYS + self.steady / (EVERY * EVERY)).min(MOST_RAYS)
    }
}

impl Default for Kept {
    fn default() -> Self {
        Self {
            history: History::named(KEPT),
            exposure: 1.0,
            steady: 0,
            began: 0,
        }
    }
}

/// How a frame gathers its light, as it's decided.
#[derive(Clone, Copy)]
pub(crate) struct Gathers {
    /// The matrix the frame before was drawn by, without antialiasing's offset, if its light still
    /// counts.
    pub(crate) against: Option<Mat4>,
    /// [`Kept::gathered`].
    pub(crate) gathered: u64,
    /// The exposure of the light the frame before kept.
    pub(crate) exposure: f32,
    /// [`Kept::most`].
    pub(crate) most: u32,
    /// [`Seen::relit`].
    pub(crate) relit: bool,
}
