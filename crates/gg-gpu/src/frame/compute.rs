//! Passes that compute: dispatches of compute shaders.
//!
//! The shaders write the storage images the graph's pass declares, and sample the images the pass
//! samples.
//!
//! The SAFETY comments rely on what the parent module keeps, like pass.rs's comments do:
//!
//! - Commands record until the frame is submitted.
//! - `Frame::outside_pass` checks that no pass is open.
//! - `Frame::open_pass` has placed the barriers that put each image a pass uses in its layout.

use std::ffi::CStr;
use std::ops::Range;

use ash::vk;

use gg_core::Result;

use super::graph::{BufferId, BufferUse, ImageDecl, ImageId, PassId, PassKind, Use};
use super::{Frame, Target, Upload};
use crate::ComputePipeline;

impl<'a> Frame<'a> {
    /// Records `pass`, which must be the graph's next pass to record and must compute.
    ///
    /// The pass's dispatches end when the returned `Compute` is dropped.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is still open.
    /// - `pass` isn't the graph's next, or doesn't compute.
    /// - It samples a target no pass has drawn into or written since it was made.
    pub fn compute(&mut self, pass: PassId) -> Compute<'_, 'a> {
        let decl = self.take_pass(pass, PassKind::Compute);
        self.open_pass(pass);
        // A pass is open until it's dropped, whatever it records.
        self.rendering = true;
        Compute {
            frame: self,
            uses: decl.uses.clone(),
            buffer_uses: decl.buffer_uses.clone(),
            labels: 0,
            pipeline_set: false,
            writes: &[],
        }
    }
}

/// Dispatches of compute shaders in a frame's pass.
///
/// The pass ends when this is dropped. A forgotten pass stays open, and the frame's next call
/// catches it.
///
/// The shaders:
///
/// - Read [`Upload`]s and the buffers the pass uses, through addresses pushed as push constants.
/// - Write storage images through their levels' slots, and buffers through their addresses.
/// - Sample the bindless set's textures, among them the images the pass samples.
pub struct Compute<'p, 'a> {
    frame: &'p mut Frame<'a>,
    /// The pass's range in its graph's uses.
    uses: Range<usize>,
    /// The pass's range in its graph's buffer uses.
    buffer_uses: Range<usize>,
    /// How many labels inside the pass are open. The drop closes them.
    labels: u32,
    /// Whether a pipeline is set. Dispatches need one.
    pipeline_set: bool,
    /// Where the pipeline's kernel has the addresses it writes through, in GPU tests alone.
    writes: &'static [u32],
}

impl<'a> Compute<'_, 'a> {
    /// The bindless index shaders sample `image` through, only during the pass. The pass must
    /// sample `image`, as its graph declared.
    ///
    /// # Panics
    ///
    /// If the pass doesn't sample `image`.
    pub fn sampled(&self, image: ImageId) -> u32 {
        assert!(
            self.declared(image, Use::ComputeSampled),
            "a pass samples only the images it was added sampling, and not image {}",
            image.0
        );
        self.frame.sampled_index(image)
    }

    /// The index of level `level` of `image` among the bindless set's storage images.
    ///
    /// Shaders write and read that level through the index, only during the pass. The pass must
    /// write `image`, as its graph declared.
    ///
    /// The storage image is a `RWTexture2DArray` of the layers, or a `RWTexture3D` for a volume
    /// ([`StorageImage::volume`](crate::StorageImage::volume)). A cube's layers are its six faces
    /// in Vulkan's order (+X, -X, +Y, -Y, +Z, -Z). Its texels are 16-bit floats in RGBA, or a
    /// 32-bit float for an image of scalars ([`Graph::scalar`](crate::Graph::scalar)). A graph's
    /// own image has one layer and one level.
    ///
    /// # Panics
    ///
    /// If the pass doesn't write `image`, or `image` has no such level.
    pub fn storage(&self, image: ImageId, level: u32) -> u32 {
        let written = [true, false].map(|kept| self.declared(image, Use::Storage { kept }));
        assert!(
            written.contains(&true),
            "a pass writes only the images it was added writing, and not image {}",
            image.0
        );
        match self.frame.graph.images[image.0 as usize] {
            ImageDecl::Target(target) => {
                let Target::Storage(storage) = &self.frame.targets[target] else {
                    unreachable!("only storage images are written, as the frame checked");
                };
                storage.storage(level)
            }
            ImageDecl::Transient { name, .. } => {
                assert_eq!(
                    level, 0,
                    "image {name:?} has a level alone, not a level {level}"
                );
                let made = self.frame.frames.transients.image(image);
                let (_, slot) = made
                    .storage
                    .expect("only kinds that shaders write are written, as the graph checked");
                slot
            }
        }
    }

    fn declared(&self, image: ImageId, use_: Use) -> bool {
        self.frame.graph.uses[self.uses.clone()].contains(&(image, use_))
    }

    /// The address shaders read or write `buffer` through, only during the pass.
    ///
    /// The pass must read, write, or take indirect commands from `buffer`, as its graph declared.
    /// It's trusted to write only what it declared writing, which GPU tests check as
    /// [`push_constants`](Self::push_constants) says.
    ///
    /// # Panics
    ///
    /// If the pass doesn't use `buffer`.
    pub fn address(&self, buffer: BufferId) -> u64 {
        assert!(
            self.declared_buffer(buffer, BufferUse::ComputeRead)
                || self.declared_buffer(buffer, BufferUse::ComputeWrite)
                || self.declared_buffer(buffer, BufferUse::ComputeIndirect),
            "a pass reads and writes only the buffers it was added using, and not buffer {}",
            buffer.0
        );
        self.frame.buffer_parts(buffer).0
    }

    fn declared_buffer(&self, buffer: BufferId, use_: BufferUse) -> bool {
        self.frame.graph.buffer_uses[self.buffer_uses.clone()].contains(&(buffer, use_))
    }

    /// Same as [`Frame::upload`].
    pub fn upload(&mut self, bytes: &[u8]) -> Result<Upload<'a>> {
        self.frame.upload(bytes)
    }

    /// Opens a label `name`, and captures show the dispatches after it under that label.
    ///
    /// The label stays open until [`Compute::end_label`] or the pass's end closes it.
    pub fn begin_label(&mut self, name: &CStr) {
        // SAFETY: the commands are recording.
        unsafe { self.frame.frames.device.begin_label(self.commands(), name) };
        self.labels += 1;
    }

    /// Closes the label opened last inside the pass.
    ///
    /// # Panics
    ///
    /// If none is open.
    pub fn end_label(&mut self) {
        assert!(self.labels > 0, "a pass closes only the labels it opened");
        // SAFETY: the commands are recording, and one of the pass's labels is open.
        unsafe { self.frame.frames.device.end_label(self.commands()) };
        self.labels -= 1;
    }

    /// Sets the pipeline the dispatches that follow use.
    ///
    /// # Panics
    ///
    /// If another device made the pipeline.
    pub fn set_pipeline(&mut self, pipeline: &ComputePipeline) {
        let device = &self.frame.frames.device;
        device.check_made("the pipeline", pipeline.device());
        self.pipeline_set = true;
        self.writes = pipeline.writes();
        // SAFETY: the commands are recording, and the pipeline retires until the frame has
        // finished.
        unsafe {
            device.raw().cmd_bind_pipeline(
                self.commands(),
                vk::PipelineBindPoint::COMPUTE,
                pipeline.raw(),
            );
        }
    }

    /// Sets the push constants, from offset 0, for the dispatches that follow.
    ///
    /// # Panics
    ///
    /// - `bytes` is longer than 128 bytes or isn't a whole number of 4-byte words.
    /// - In GPU tests, the kernel of the pipeline set writes through one of the addresses, and the
    ///   pass was added only reading the buffer there. Nothing would then wait for what it writes.
    pub fn push_constants(&mut self, bytes: &[u8]) {
        for &at in self.writes {
            if let Some(address) = bytes.get(at as usize..).and_then(<[u8]>::first_chunk) {
                self.check_written(u64::from_le_bytes(*address));
            }
        }
        self.frame.push_constants(bytes);
    }

    /// Checks that the pass was added writing the buffer that `address` is in, if it uses it.
    fn check_written(&self, address: u64) {
        let uses = &self.frame.graph.buffer_uses[self.buffer_uses.clone()];
        let mut there = uses.iter().filter(|&&(buffer, _)| {
            let (start, size) = self.frame.buffer_parts(buffer);
            (start..start + size).contains(&address)
        });
        let Some(&(buffer, first)) = there.next() else {
            return;
        };
        assert!(
            first == BufferUse::ComputeWrite
                || there.any(|&(_, use_)| use_ == BufferUse::ComputeWrite),
            "the kernel writes buffer {:?}, which its pass was added only reading",
            self.frame.graph.buffers[buffer.0 as usize].name
        );
    }

    /// Dispatches `groups` workgroups across, down and deep with the pipeline set last.
    ///
    /// # Panics
    ///
    /// - No pipeline is set.
    /// - `groups` passes the device's `maxComputeWorkGroupCount`, at least 65,535 each way.
    pub fn dispatch(&mut self, groups: [u32; 3]) {
        assert!(self.pipeline_set, "a dispatch needs a pipeline set first");
        let device = &self.frame.frames.device;
        let most = device.limits().max_compute_work_group_count;
        assert!(
            groups.iter().zip(most).all(|(&count, most)| count <= most),
            "{groups:?} workgroups, but {} dispatches at most {most:?}",
            device.name()
        );
        let [x, y, z] = groups;
        // SAFETY: the commands are recording inside a pass with a pipeline set, and the counts are
        // within the device's limits.
        unsafe { device.raw().cmd_dispatch(self.commands(), x, y, z) };
    }

    /// Dispatches workgroups with the pipeline set last, from the command at `offset` in
    /// `commands`.
    ///
    /// `commands` is a buffer the pass takes commands from
    /// ([`ComputePass::indirect`](crate::ComputePass::indirect)), written by an earlier pass. The
    /// command is a `VkDispatchIndirectCommand`, three 32-bit words: workgroups across, down and
    /// deep. What wrote the command is trusted to keep the workgroups within the device's limits,
    /// the way shaders are trusted with addresses.
    ///
    /// # Panics
    ///
    /// - No pipeline is set.
    /// - The pass doesn't take indirect commands from `commands`.
    /// - `offset` isn't 4-byte aligned, or the 12-byte command runs past the buffer's end.
    pub fn dispatch_indirect(&mut self, commands: BufferId, offset: u64) {
        /// A `VkDispatchIndirectCommand`'s bytes.
        const COMMAND: u64 = 12;
        assert!(self.pipeline_set, "a dispatch needs a pipeline set first");
        assert!(
            self.declared_buffer(commands, BufferUse::ComputeIndirect),
            "a pass takes commands only from the buffers it was added taking them from, and not \
             buffer {}",
            commands.0
        );
        let size = self.frame.buffer_parts(commands).1;
        assert!(
            offset.is_multiple_of(4) && offset.checked_add(COMMAND).is_some_and(|end| end <= size),
            "{COMMAND} bytes of commands at byte {offset} of a buffer of {size}: commands are \
             4-byte aligned, within their buffer"
        );
        let raw = self.frame.frames.transients.buffer(commands).raw();
        let device = &self.frame.frames.device;
        // SAFETY: the commands are recording inside a compute pass with a compute pipeline bound,
        // after the barrier for `BufferUse::ComputeIndirect`. `raw` is a graph transient buffer
        // created with `INDIRECT_BUFFER` usage, and transient buffers retire only after the frame
        // finishes, so `raw` stays alive for the command buffer's lifetime. `offset` is 4-byte
        // aligned and the 12-byte `VkDispatchIndirectCommand` lies within the buffer's size.
        unsafe {
            device
                .raw()
                .cmd_dispatch_indirect(self.commands(), raw, offset);
        }
    }

    fn commands(&self) -> vk::CommandBuffer {
        self.frame.commands()
    }
}

impl Drop for Compute<'_, '_> {
    fn drop(&mut self) {
        let device = &self.frame.frames.device;
        let commands = self.frame.commands();
        // SAFETY: the commands are recording inside the pass this ends, with its labels open.
        unsafe {
            for _ in 0..self.labels {
                device.end_label(commands);
            }
        }
        self.frame.rendering = false;
        self.frame.close_pass();
    }
}
