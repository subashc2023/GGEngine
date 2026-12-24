//! Shading the game's view from its visibility buffer, a pixel at a time
//! (`shaders/visibility.slang`).
//!
//! The opaque and masked model shaders' kept meshlets draw into the visibility buffer. This module
//! also first finds the view's normals there, for reflections. What has layers over its material
//! (`shaders/layers.slang`) shades in a pass of its own, after the rest.

use std::mem::offset_of;
use std::sync::Arc;

use bytemuck::NoUninit;
use gg_core::Result;
use gg_core::math::Mat4;
use gg_gpu::{Compute, ComputePipeline, Device, ImageId};

use super::MeshPass;
use super::cull::CullPlan;
use crate::shader;

pub(crate) static SPIRV: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/visibility.spv"));
/// The same, for frames that show materials with layers.
pub(crate) static LAYERED_SPIRV: &[u8] =
    include_bytes!(concat!(env!("OUT_DIR"), "/visibility_layered.spv"));

/// The view's shading and normals for frames that show materials with layers over them.
pub(crate) struct Layered {
    /// Shades the pixels that show them, which the plain shading leaves.
    shading: ComputePipeline,
    /// Finds every pixel's normals.
    normals: ComputePipeline,
}

/// Pixels across and down per workgroup: `GROUP` in `shaders/visibility.slang`.
const GROUP: u32 = 8;

/// Sentinel for `ShadePush::motion` when the pass writes no motion: `NO_MOTION` in
/// `shaders/visibility.slang`. Storage slots start at 0, so 0 cannot mean none.
const NO_MOTION: u32 = u32::MAX;

/// Sentinel for `ShadePush::lit` when the pass writes no lit-pixel mask: `NO_LIT` in
/// `shaders/visibility.slang`. Storage slots start at 0, so 0 cannot mean none.
const NO_LIT: u32 = u32::MAX;

/// What the shading reads of the view and its culling: `Shading` in `shaders/visibility.slang`,
/// field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct Shading {
    clip_from_world: Mat4,
    clear: [f32; 4],
    size: [u32; 2],
    instances: u32,
    params_words: u32,
    slots: [u32; 2],
    meshlets: [u32; 2],
    previous: [u32; 2],
    mip_scale: f32,
    /// Whether [`CullPlan::layered`].
    layers: u32,
}

const _: () = {
    assert!(offset_of!(Shading, clip_from_world) == 0);
    assert!(offset_of!(Shading, clear) == 64);
    assert!(offset_of!(Shading, size) == 80);
    assert!(offset_of!(Shading, instances) == 88);
    assert!(offset_of!(Shading, params_words) == 92);
    assert!(offset_of!(Shading, slots) == 96);
    assert!(offset_of!(Shading, meshlets) == 104);
    assert!(offset_of!(Shading, previous) == 112);
    assert!(offset_of!(Shading, mip_scale) == 120);
    assert!(offset_of!(Shading, layers) == 124);
    assert!(size_of::<Shading>() == 128);
};

/// What the shading pushes: `ShadePush` in `shaders/visibility.slang`, field for field.
#[repr(C)]
#[derive(Clone, Copy, NoUninit)]
struct ShadePush {
    shading: u64,
    frame: u64,
    runs: u64,
    commands: u64,
    transforms: u64,
    params: u64,
    visibility: u32,
    target: u32,
    motion: u32,
    lit: u32,
}

const _: () = {
    assert!(offset_of!(ShadePush, shading) == 0);
    assert!(offset_of!(ShadePush, frame) == 8);
    assert!(offset_of!(ShadePush, runs) == 16);
    assert!(offset_of!(ShadePush, commands) == 24);
    assert!(offset_of!(ShadePush, transforms) == 32);
    assert!(offset_of!(ShadePush, params) == 40);
    assert!(offset_of!(ShadePush, visibility) == 48);
    assert!(offset_of!(ShadePush, target) == 52);
    assert!(offset_of!(ShadePush, motion) == 56);
    assert!(offset_of!(ShadePush, lit) == 60);
    assert!(size_of::<ShadePush>() == 64);
    assert!(size_of::<ShadePush>() <= 128);
};

/// The game's view, for shading from its visibility buffer.
pub(crate) struct Shaded {
    /// From the world to its clip space, as its passes drew.
    pub(crate) clip_from_world: Mat4,
    /// Linear RGBA where nothing drew.
    pub(crate) clear: [f32; 4],
    /// In pixels.
    pub(crate) size: [u32; 2],
    /// What its textures' derivatives are scaled by ([`mip_scale`](crate::upscale::mip_scale)).
    pub(crate) mip_scale: f32,
    /// Its visibility buffer, which the pass samples. The next fields are its HDR colors, its
    /// motion (overwritten unless an earlier pass already wrote it), and its lit-pixel mask, which
    /// the pass overwrites.
    pub(crate) visibility: ImageId,
    pub(crate) colors: ImageId,
    pub(crate) motion: Option<ImageId>,
    pub(crate) lit: ImageId,
    /// The address of the frame's [`FrameData`](super::FrameData), as the view's draws read it.
    pub(crate) frame: u64,
}

/// What a pass over the game's view's visibility buffer takes of the view.
struct Seen {
    clip_from_world: Mat4,
    clear: [f32; 4],
    size: [u32; 2],
    mip_scale: f32,
    visibility: ImageId,
    frame: u64,
}

/// The game's view, for finding its normals and world motion from its visibility buffer before
/// reflections and ambient occlusion run.
pub(crate) struct Normals {
    /// From the world to its clip space, as its passes drew.
    pub(crate) clip_from_world: Mat4,
    /// In pixels.
    pub(crate) size: [u32; 2],
    /// What its textures' derivatives are scaled by ([`mip_scale`](crate::upscale::mip_scale)).
    pub(crate) mip_scale: f32,
    /// Its visibility buffer, which the pass samples. The next fields are its normals and motion,
    /// which the pass overwrites.
    pub(crate) visibility: ImageId,
    pub(crate) normals: ImageId,
    pub(crate) motion: ImageId,
    /// The address of the frame's data, materials among it. What's drawn into the visibility buffer
    /// reads it too.
    pub(crate) frame: u64,
}

/// The game's view, for finding its world motion from its visibility buffer before ambient
/// occlusion runs without reflections.
pub(crate) struct Motion {
    /// From the world to its clip space, as its passes drew.
    pub(crate) clip_from_world: Mat4,
    /// In pixels.
    pub(crate) size: [u32; 2],
    /// Its visibility buffer, which the pass samples. The next field is its motion, which the pass
    /// overwrites.
    pub(crate) visibility: ImageId,
    pub(crate) motion: ImageId,
    /// The address of the frame's data, matching [`Normals`]'s push layout.
    pub(crate) frame: u64,
}

impl MeshPass {
    /// Builds the visibility-buffer shading compute pipeline on a worker thread.
    pub(crate) fn make_shading(device: &Arc<Device>) -> Result<ComputePipeline> {
        let spirv = shader::non_uniform(SPIRV);
        ComputePipeline::new(device, "view shading", &spirv, c"shade_main")
    }

    /// Builds the visibility-buffer normals/motion compute pipeline on a worker thread.
    pub(crate) fn make_normals(device: &Arc<Device>) -> Result<ComputePipeline> {
        let spirv = shader::non_uniform(SPIRV);
        ComputePipeline::new(device, "view normals", &spirv, c"normal_main")
    }

    /// Builds the visibility-buffer shading and normals of what has layers on a worker thread.
    pub(crate) fn make_layered(device: &Arc<Device>) -> Result<Layered> {
        let spirv = shader::non_uniform(LAYERED_SPIRV);
        let make = |name, entry| ComputePipeline::new(device, name, &spirv, entry);
        Ok(Layered {
            shading: make("view layers", c"shade_main")?,
            normals: make("view normals layered", c"normal_main")?,
        })
    }

    /// Builds the visibility-buffer motion compute pipeline on a worker thread.
    pub(crate) fn make_motion(device: &Arc<Device>) -> Result<ComputePipeline> {
        let spirv = shader::non_uniform(SPIRV);
        ComputePipeline::new(device, "view motion", &spirv, c"motion_main")
    }

    /// Records into `pass` the shading of `view` from its visibility buffer, reading what `plan`
    /// kept ([`CullPlan::shaded`]).
    ///
    /// Where a run's meshlets drew, each pixel's color (and motion when `view.motion` is `Some`)
    /// is what the model shader's fragment would write. Elsewhere, each pixel gets the clear color
    /// and no motion.
    ///
    /// Where the plan [has layers](CullPlan::layered), it leaves the pixels of runs that do as they
    /// were. A pass after it, with `layers`, shades those alone.
    pub(crate) fn shade(
        &self,
        pass: &mut Compute<'_, '_>,
        plan: &CullPlan,
        view: &Shaded,
        layers: bool,
    ) -> Result<()> {
        let seen = Seen {
            clip_from_world: view.clip_from_world,
            clear: view.clear,
            size: view.size,
            mip_scale: view.mip_scale,
            visibility: view.visibility,
            frame: view.frame,
        };
        let motion = view
            .motion
            .map_or(NO_MOTION, |motion| pass.storage(motion, 0));
        let targets = [
            pass.storage(view.colors, 0),
            motion,
            pass.storage(view.lit, 0),
        ];
        let pipeline = if layers {
            self.layered.as_ref().map(|layered| &layered.shading)
        } else {
            self.shading.as_ref()
        };
        let pipeline = pipeline.expect("view shading pipeline prepared before frame");
        self.over_visibility(pass, plan, pipeline, &seen, targets)
    }

    /// Records into `pass` the finding of `view`'s normals and motion from its visibility buffer,
    /// reading what `plan` kept ([`CullPlan::shaded`]).
    ///
    /// Where a run's meshlets drew, each pixel gets its world normal as shading turns it, and its
    /// world motion since the frame before. Its normal alpha is `1 + roughness`, or a half where
    /// the surface shows no reflection. Elsewhere both get 0.
    pub(crate) fn find_normals(
        &self,
        pass: &mut Compute<'_, '_>,
        plan: &CullPlan,
        view: &Normals,
    ) -> Result<()> {
        let seen = Seen {
            clip_from_world: view.clip_from_world,
            clear: [0.0; 4],
            size: view.size,
            mip_scale: view.mip_scale,
            visibility: view.visibility,
            frame: view.frame,
        };
        let targets = [
            pass.storage(view.normals, 0),
            pass.storage(view.motion, 0),
            NO_LIT,
        ];
        let pipeline = if plan.layered() {
            self.layered.as_ref().map(|layered| &layered.normals)
        } else {
            self.normals.as_ref()
        };
        let pipeline = pipeline.expect("view normals pipeline prepared before frame");
        self.over_visibility(pass, plan, pipeline, &seen, targets)
    }

    /// Records into `pass` the finding of `view`'s world motion from its visibility buffer,
    /// reading what `plan` kept ([`CullPlan::shaded`]).
    ///
    /// Where a run's meshlets drew, each pixel gets its motion in the world since the frame before.
    /// Elsewhere it gets 0.
    pub(crate) fn find_motion(
        &self,
        pass: &mut Compute<'_, '_>,
        plan: &CullPlan,
        view: &Motion,
    ) -> Result<()> {
        let seen = Seen {
            clip_from_world: view.clip_from_world,
            clear: [0.0; 4],
            size: view.size,
            mip_scale: 1.0,
            visibility: view.visibility,
            frame: view.frame,
        };
        let targets = [0, pass.storage(view.motion, 0), NO_LIT];
        let pipeline = self
            .motion
            .as_ref()
            .expect("view motion pipeline prepared before frame");
        self.over_visibility(pass, plan, pipeline, &seen, targets)
    }

    /// Records `pipeline` over `seen`, a pixel per thread, into `pass`.
    ///
    /// It reads what `plan` kept, and writes the storage images at `targets`: target, motion and
    /// lit mask, as `ShadePush` names them.
    fn over_visibility(
        &self,
        pass: &mut Compute<'_, '_>,
        plan: &CullPlan,
        pipeline: &ComputePipeline,
        seen: &Seen,
        [target, motion, lit]: [u32; 3],
    ) -> Result<()> {
        let kept = self.kept(plan, pass);
        let shading = Shading {
            clip_from_world: seen.clip_from_world,
            clear: seen.clear,
            size: seen.size,
            instances: kept.instances,
            params_words: kept.params_words,
            slots: kept.slots,
            meshlets: kept.meshlets,
            previous: kept.previous,
            mip_scale: seen.mip_scale,
            layers: u32::from(plan.layered()),
        };
        let push = ShadePush {
            shading: pass.upload(bytemuck::bytes_of(&shading))?.address(),
            frame: seen.frame,
            runs: kept.runs,
            commands: kept.commands,
            transforms: kept.transforms,
            params: kept.params,
            visibility: pass.sampled(seen.visibility),
            target,
            motion,
            lit,
        };
        pass.set_pipeline(pipeline);
        pass.push_constants(bytemuck::bytes_of(&push));
        let [across, down] = seen.size.map(|side| side.div_ceil(GROUP));
        pass.dispatch([across, down, 1]);
        Ok(())
    }
}
