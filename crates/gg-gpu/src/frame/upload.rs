//! Uploads.
//!
//! A frame copies parts of the meshes and textures being streamed to the GPU by the device's
//! upload path. It copies as many bytes of each as its caller's budget allows. A resource is taken
//! for drawing once its last part is there:
//!
//! - Through the graphics queue or by host image copy: at once.
//! - Through a transfer queue: in the first frame that begins after the copies have finished. The
//!   copies go in a submission no frame waits for.
//!
//! The SAFETY comments here rely on these guarantees of the parent module:
//!
//! - [`Frames::begin`] begins a slot's commands and resets its arena only once the GPU has finished
//!   the slot's last frame. The commands record until the frame is submitted.
//! - `Frame::outside_pass` checks that no pass is open. Only a pass's drop closes one.
//! - `Frame::send` empties staging and submits the copies. Staging's buffers then retire with the
//!   frame and with the copies being recorded. The copies' command buffer is reused only once the
//!   transfer timeline has passed their submission.
//! - Resources retire until both the frames and the copies that may use them have finished.
//!
//! [`Frames::begin`]: crate::Frames::begin

use std::borrow::Cow;
use std::marker::PhantomData;
use std::slice;
use std::sync::Arc;

use ash::vk;
use gg_core::Result;

use super::{Frame, TransferCommands, begin_recording, command_buffer};
use crate::buffer::Buffer;
use crate::texture::{MAX_LEVELS, Part, next_part};
use crate::vma::Memory;
use crate::{
    COLOR_RANGE, Device, GpuBuffer, Texture, TextureFormat, UploadPath, color_layers, copy_region,
};

/// The stages that read textures.
///
/// Fragment shaders sample them. Vertex shaders may read them (the sprite shader queries their
/// sizes). Compute shaders read them too (a sky's are prefiltered).
const TEXTURE_READERS: vk::PipelineStageFlags2 = vk::PipelineStageFlags2::from_raw(
    vk::PipelineStageFlags2::VERTEX_SHADER.as_raw()
        | vk::PipelineStageFlags2::FRAGMENT_SHADER.as_raw()
        | vk::PipelineStageFlags2::COMPUTE_SHADER.as_raw(),
);

/// The stages that read buffers during a frame.
///
/// They are shaders, which read through addresses, and draws' indices. The pre-rasterization
/// stages include mesh shaders.
const BUFFER_READERS: vk::PipelineStageFlags2 = vk::PipelineStageFlags2::from_raw(
    TEXTURE_READERS.as_raw()
        | vk::PipelineStageFlags2::PRE_RASTERIZATION_SHADERS.as_raw()
        | vk::PipelineStageFlags2::INDEX_INPUT.as_raw(),
);

/// The accesses with which [`BUFFER_READERS`] read buffers.
const BUFFER_READS: vk::AccessFlags2 = vk::AccessFlags2::from_raw(
    vk::AccessFlags2::SHADER_STORAGE_READ.as_raw() | vk::AccessFlags2::INDEX_READ.as_raw(),
);

/// The stages that read buffers on `device`, and their accesses.
///
/// These are [`BUFFER_READERS`] and [`BUFFER_READS`]. A device with ray queries adds
/// acceleration-structure builds, which read meshes and instances as shader reads.
fn buffer_readers(device: &Device) -> (vk::PipelineStageFlags2, vk::AccessFlags2) {
    if device.ray_query() {
        (
            BUFFER_READERS | vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR,
            BUFFER_READS | vk::AccessFlags2::SHADER_READ,
        )
    } else {
        (BUFFER_READERS, BUFFER_READS)
    }
}

/// The smallest part of a buffer, and the unit each part except the last is a multiple of.
///
/// Vulkan needs no alignment of a buffer copy's offsets or size, even on a transfer-only queue.
/// There, only a copy into an image needs its buffer offset a multiple of 4
/// (VUID-vkCmdCopyBufferToImage-commandBuffer-07737), and staging's alignment gives that. Parts
/// are whole units of the staging arena's alignment so that they pack without padding.
const BUFFER_PART: u64 = Arena::ALIGNMENT;

impl<'a> Frame<'a> {
    /// Copies `bytes` into the frame's arena, where the GPU reads them during this frame.
    ///
    /// The bytes are geometry, or data shaders read through the upload's address. The upload
    /// borrows the frame's [`Frames`], so that no later frame draws from it. Its address, pushed to
    /// a shader in a later frame, reads whatever has replaced it, or memory freed since, because
    /// the arena merges its buffers into one as it resets. Such a read can fault the device:
    /// shaders are trusted with the addresses they're given, see
    /// [`GraphicsDesc::spirv`](crate::GraphicsDesc::spirv).
    ///
    /// Each upload lies in one of the arena's buffers, and no buffer passes the device's
    /// `maxBufferSize` or `maxMemoryAllocationSize`, each at least 1 GiB. So a frame's uploads may
    /// take more than that together, but not one at a time.
    ///
    /// # Errors
    ///
    /// - `gpu.buffer_too_large` if `bytes` pass that limit. The frame goes on.
    /// - `gpu.out_of_memory` if the arena must grow and memory has no room.
    ///
    /// [`Frames`]: crate::Frames
    pub fn upload(&mut self, bytes: &[u8]) -> Result<Upload<'a>> {
        self.frames.arenas[self.slot].upload(&self.frames.device, bytes)
    }

    /// Writes `pixels` into the `size` pixels of `texture`'s own image at `origin`.
    ///
    /// `pixels` are tightly packed rows in the texture's format, top row first. The image's other
    /// pixels keep what they had, except on its first write, which leaves them undefined. Shaders
    /// see the new pixels from this frame's passes on.
    ///
    /// The pixels go through the frame's arena and the graphics queue. This suits small changes
    /// used at once, such as the UI's. [`Frame::stream_texture`] fills a whole image within a
    /// budget. It is the way for compressed textures, because their 4 by 4 blocks can't be written
    /// a pixel at a time.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or a pass has begun in the frame.
    /// - Another device made the texture, or its slot shows a stand-in.
    /// - The texture is compressed or has mip levels (a write would leave the others undefined).
    /// - The region doesn't fit in the texture, or `pixels` doesn't fill the region.
    pub fn write_texture(
        &mut self,
        texture: &mut Texture,
        origin: [u32; 2],
        size: [u32; 2],
        pixels: &[u8],
    ) -> Result<()> {
        self.write_texture_regions(texture, &[(origin, size)], pixels)
    }

    /// Writes `pixels` into `regions` of `texture`'s own image, each an origin and a size, in one
    /// copy.
    ///
    /// `pixels` are each region's pixels in turn, written like
    /// [`write_texture`](Self::write_texture) writes one region's. This suits regions scattered
    /// through an image, such as the chunks of a grid that changed. Overlapping regions leave the
    /// overlap's pixels undefined, as in Vulkan's copies.
    ///
    /// # Panics
    ///
    /// - Any region meets a condition under which `write_texture` panics.
    /// - `pixels` aren't the regions' pixels, in order.
    pub fn write_texture_regions(
        &mut self,
        texture: &mut Texture,
        regions: &[([u32; 2], [u32; 2])],
        pixels: &[u8],
    ) -> Result<()> {
        let commands = self.before_passes();
        self.frames
            .device
            .check_made("the texture written", texture.device());
        let image = texture.image_shown_mut("a texture written");
        assert!(
            !image.format.compressed(),
            "a compressed texture is streamed, not written, as its blocks of 4x4 pixels can't be \
             written a pixel at a time"
        );
        assert_eq!(
            image.levels, 1,
            "a texture with mip levels is streamed, not written"
        );
        let pixel = image.format.block_bytes();
        let [width, height] = image.size();
        let mut bytes = 0u64;
        for &(origin, size) in regions {
            assert!(
                origin[0].checked_add(size[0]).is_some_and(|x| x <= width)
                    && origin[1].checked_add(size[1]).is_some_and(|y| y <= height),
                "a {}x{} region at {origin:?} overflows a {width}x{height} texture",
                size[0],
                size[1],
            );
            bytes = bytes.saturating_add(u64::from(size[0]) * u64::from(size[1]) * pixel);
        }
        assert_eq!(
            pixels.len() as u64,
            bytes,
            "the pixels don't fill {} regions",
            regions.len()
        );
        // A copy has at least a pixel.
        if pixels.is_empty() {
            return Ok(());
        }
        let staged = self.upload(pixels)?;
        let copies = &mut self.frames.scratch.image_copies;
        copies.clear();
        let mut offset = staged.offset;
        for &(origin, size) in regions {
            let bytes = u64::from(size[0]) * u64::from(size[1]) * pixel;
            // A region of no pixels copies nothing, and Vulkan refuses an empty extent.
            if bytes > 0 {
                copies.push(copy_region(offset, origin, size, 0));
            }
            offset += bytes;
        }
        let device = &self.frames.device;
        // The copy waits for earlier frames on this queue, which may still sample the image.
        let (old_layout, src_stage) = if image.written {
            (vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL, TEXTURE_READERS)
        } else {
            (vk::ImageLayout::UNDEFINED, vk::PipelineStageFlags2::NONE)
        };
        let to_copy = to_copy(image.raw)
            .src_stage_mask(src_stage)
            .old_layout(old_layout);
        // SAFETY: the commands are recording outside a pass, the regions fit the image, and the
        // staged pixels and the image live until the frame has finished: the arena is reset only
        // after that, and the image retires until then.
        unsafe {
            device.begin_label(commands, c"write texture");
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().image_memory_barriers(slice::from_ref(&to_copy)),
            );
            copy_to_image(device, commands, staged.buffer, image.raw, copies);
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default()
                    .image_memory_barriers(slice::from_ref(&to_read(image.raw))),
            );
            device.end_label(commands);
        }
        image.written = true;
        Ok(())
    }

    /// Gives `texture`, whose slot shows a stand-in, an image of its own of `size` pixels in
    /// `format`, one level, cleared to zeros.
    ///
    /// The slot shows the image from this frame's passes on, and frames then write it
    /// ([`write_texture`](Self::write_texture)). It suits a texture placed before its pixels are
    /// wanted, so that its index doesn't depend on when they are, such as a page of glyphs. The
    /// graphics queue clears the image, so nothing is staged. The stand-in's image reaches the
    /// other frames' sets as their next frames begin, as for [`finish_texture`](Self::finish_texture).
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or a pass has begun in the frame.
    /// - Another device made the texture, or it has an image of its own, shown or being streamed.
    /// - A side is 0 or more than [`MAX_TEXTURE_SIZE`](crate::MAX_TEXTURE_SIZE), or `format` is
    ///   compressed, which a clear can't fill.
    pub fn show_cleared(
        &mut self,
        texture: &mut Texture,
        size: [u32; 2],
        format: TextureFormat,
    ) -> Result<()> {
        let commands = self.before_passes();
        let device = &self.frames.device;
        device.check_made("the texture cleared", texture.device());
        assert!(
            texture.shown().is_none() && texture.pending_mut().is_none(),
            "texture {} is given a cleared image, but it has an image of its own",
            texture.index()
        );
        assert!(
            !format.compressed(),
            "a compressed texture is streamed, not cleared"
        );
        let mut image = texture.new_image(size, format)?;
        let to_clear = to_copy(image.raw)
            .src_stage_mask(vk::PipelineStageFlags2::NONE)
            .dst_stage_mask(vk::PipelineStageFlags2::CLEAR);
        let to_read = to_read(image.raw).src_stage_mask(vk::PipelineStageFlags2::CLEAR);
        let zeros = vk::ClearColorValue { float32: [0.0; 4] };
        // SAFETY: the commands are recording outside a pass, and the image lives until the frame
        // has finished: it retires until then. The clear's range is the image's one level.
        unsafe {
            device.begin_label(commands, c"clear texture");
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().image_memory_barriers(slice::from_ref(&to_clear)),
            );
            device.raw().cmd_clear_color_image(
                commands,
                image.raw,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                &zeros,
                slice::from_ref(&COLOR_RANGE),
            );
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().image_memory_barriers(slice::from_ref(&to_read)),
            );
            device.end_label(commands);
        }
        image.written = true;
        // SAFETY: the view is of a live sampled image. The image retires by frames, so it lives
        // until this frame has finished. It is in the shader-read-only layout before any pass of
        // this frame, because the barrier just recorded leaves it there. The slot of the frame
        // being recorded is this one's, and that set's last frame has finished.
        unsafe {
            device
                .bindless()
                .rewrite(device.raw(), image.view, texture.index(), self.slot)
        };
        if let Some(old) = texture.show(image) {
            old.retire();
        }
        Ok(())
    }

    /// Gives `texture` a new image of `size` pixels in `format`, one level, filled with `pixels`,
    /// replacing whatever its slot showed.
    ///
    /// The image reaches the frame's bindless set at once, and each other set as its next frame
    /// begins. Any image previously shown or streaming into `texture` retires safely.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or a pass has begun in the frame.
    /// - Another device made the texture.
    /// - A side is 0 or more than [`MAX_TEXTURE_SIZE`](crate::MAX_TEXTURE_SIZE), `format` is
    ///   compressed, or `pixels` doesn't fill the image.
    pub fn replace_written(
        &mut self,
        texture: &mut Texture,
        size: [u32; 2],
        format: TextureFormat,
        pixels: &[u8],
    ) -> Result<()> {
        let commands = self.before_passes();
        self.frames
            .device
            .check_made("the texture replaced", texture.device());
        assert!(
            !format.compressed(),
            "a compressed texture is streamed, not written, as its blocks of 4x4 pixels can't be \
             written a pixel at a time"
        );
        let [width, height] = size;
        let bytes = u64::from(width) * u64::from(height) * format.block_bytes();
        assert_eq!(
            pixels.len() as u64,
            bytes,
            "the pixels don't fill a {width}x{height} texture"
        );
        let mut image = texture.new_image(size, format)?;
        let staged = self.upload(pixels)?;
        let region = [copy_region(staged.offset, [0, 0], size, 0)];
        let to_copy = to_copy(image.raw)
            .src_stage_mask(vk::PipelineStageFlags2::NONE)
            .old_layout(vk::ImageLayout::UNDEFINED);
        let device = &self.frames.device;
        // SAFETY: the commands are recording outside a pass, the region fills the fresh image, and
        // the staged pixels and image live until this frame has finished.
        unsafe {
            device.begin_label(commands, c"replace written texture");
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().image_memory_barriers(slice::from_ref(&to_copy)),
            );
            copy_to_image(device, commands, staged.buffer, image.raw, &region);
            device.raw().cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default()
                    .image_memory_barriers(slice::from_ref(&to_read(image.raw))),
            );
            device.end_label(commands);
        }
        image.written = true;
        // SAFETY: the view is of a live sampled image in shader-read-only layout before any pass of
        // this frame, retires by frames, and `self.slot` is the recording frame's set.
        unsafe {
            device
                .bindless()
                .rewrite(device.raw(), image.view, texture.index(), self.slot)
        };
        if let Some(pending) = texture.take_pending() {
            pending.image.retire();
        }
        if let Some(old) = texture.show(image) {
            old.retire();
        }
        Ok(())
    }

    /// Binds `buffer` as the texture-slot indirection table (set 0, binding 3) from this frame on.
    ///
    /// Binding 3 updates in this frame's bindless set immediately and in each other set when that
    /// set's next frame begins. Dropping `buffer` retires it until every frame that may read it has
    /// finished and reverts any bindless set still referencing it back to the device's stand-in.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or a pass has begun in the frame.
    /// - Another device made `buffer`.
    pub fn set_texture_slots(&mut self, buffer: &GpuBuffer) {
        let _ = self.before_passes();
        let device = &self.frames.device;
        device.check_made("the texture slots buffer", buffer.device());
        // SAFETY: `buffer` is a live storage buffer of `device` that retires by frames on drop,
        // and `self.slot` is the recording frame's set whose previous frame has finished.
        unsafe {
            device.bindless().rewrite_texture_slots(
                device.raw(),
                buffer.raw(),
                buffer.size(),
                self.slot,
            );
        }
    }

    /// Writes `bytes` into `buffer` from byte `offset` on.
    ///
    /// The bytes go through the frame's arena and the graphics queue, after what earlier frames
    /// read of the buffer. This suits small changes to data the frame's draws read at once, such
    /// as a material's. The buffer's other bytes keep what they had, except on its first write.
    /// The first write leaves them undefined and takes the buffer for drawing, like
    /// [`Frame::finish_buffer`] does for one streamed. Shaders see the new bytes from this frame's
    /// passes on.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or a pass has begun in the frame.
    /// - Another device made the buffer, or frames are streaming it.
    /// - The bytes don't fit in the buffer.
    pub fn write_buffer(
        &mut self,
        buffer: &mut GpuBuffer,
        offset: u64,
        bytes: &[u8],
    ) -> Result<()> {
        let size = bytes.len() as u64;
        self.write_buffer_pieces(buffer, size, &[offset], bytes)
    }

    /// Writes `bytes` into `buffer` in pieces of `piece` bytes each, in one copy.
    ///
    /// The `i`th piece goes from byte `offsets[i]` on, written like
    /// [`write_buffer`](Self::write_buffer) writes. This suits records scattered through a table.
    /// Overlapping pieces leave the overlap's bytes undefined, as in Vulkan's copies.
    ///
    /// # Panics
    ///
    /// - Any piece meets a condition under which `write_buffer` panics.
    /// - `bytes` aren't `offsets` pieces.
    pub fn write_buffer_pieces(
        &mut self,
        buffer: &mut GpuBuffer,
        piece: u64,
        offsets: &[u64],
        bytes: &[u8],
    ) -> Result<()> {
        let commands = self.before_passes();
        self.frames
            .device
            .check_made("the buffer written", buffer.device());
        assert_eq!(
            piece.checked_mul(offsets.len() as u64),
            Some(bytes.len() as u64),
            "a write's bytes are its pieces"
        );
        let size = buffer.size();
        for &offset in offsets {
            assert!(
                offset.checked_add(piece).is_some_and(|end| end <= size),
                "{piece} bytes at {offset} overflow a buffer of {size}"
            );
        }
        let written = buffer.written();
        let (copied, _) = buffer.progress();
        assert!(
            written || *copied == 0,
            "a buffer that frames are streaming isn't written"
        );
        // A copy has at least a byte.
        if bytes.is_empty() {
            return Ok(());
        }
        let staged = self.upload(bytes)?;
        let copies = &mut self.frames.scratch.copies;
        copies.clear();
        copies.extend((0..).zip(offsets).map(|(i, &offset)| vk::BufferCopy {
            src_offset: staged.offset + i * piece,
            dst_offset: offset,
            size: piece,
        }));
        // The copy waits for earlier frames on this queue, which may still read the buffer, and for
        // an earlier write, which may still be copying into it. The frames' reads may come after
        // the compute queue's passes read it, which each frame's last batch here waits for.
        let (readers, reads) = buffer_readers(&self.frames.device);
        let (src_stage, src_access) = if written {
            (
                readers | vk::PipelineStageFlags2::COPY,
                vk::AccessFlags2::TRANSFER_WRITE,
            )
        } else {
            (vk::PipelineStageFlags2::NONE, vk::AccessFlags2::NONE)
        };
        let to_copy = vk::MemoryBarrier2::default()
            .src_stage_mask(src_stage)
            .src_access_mask(src_access)
            .dst_stage_mask(vk::PipelineStageFlags2::COPY)
            .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE);
        let to_read = vk::MemoryBarrier2::default()
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .dst_stage_mask(readers)
            .dst_access_mask(reads);
        // A pass on the compute queue waits for the batch the copy is in.
        self.frames.buffers_written = true;
        let device = &self.frames.device;
        let raw = device.raw();
        // SAFETY: the commands are recording outside a pass, each region fits the buffer and the
        // staged bytes, and the staged bytes and the buffer live until the frame has finished: the
        // arena is reset only after that, and the buffer retires until then.
        unsafe {
            device.begin_label(commands, c"write buffer");
            raw.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&to_copy)),
            );
            raw.cmd_copy_buffer(commands, staged.buffer, buffer.raw(), copies);
            raw.cmd_pipeline_barrier2(
                commands,
                &vk::DependencyInfo::default().memory_barriers(slice::from_ref(&to_read)),
            );
            device.end_label(commands);
        }
        buffer.set_written();
        Ok(())
    }

    /// Copies the next part of `pixels` into the image [`Texture::refill`] made for `texture`.
    ///
    /// The copy goes by the device's upload path. Returns the bytes copied: as many as fit
    /// `budget`, but at least the smallest whole part, so that each frame makes progress.
    ///
    /// `pixels` hold the whole image: each mip level, largest first, tightly packed.
    ///
    /// - An RGBA8 level is rows of pixels.
    /// - A BC7 or BC5 level is rows of 4 by 4 pixel blocks, 16 bytes each. A side that isn't a
    ///   multiple of 4 ends in a whole block ([`crate::TextureFormat::bytes`]).
    ///
    /// Rows go top first. A part is whole rows of one level, or a mip tail's small levels together.
    ///
    /// The frame keeps nothing of `pixels`, so the caller gives them again, whole, until the last
    /// part is copied. What's staged is freed once the GPU is done with it. Through a transfer
    /// queue, the copies go in a submission no frame waits for. Shaders see the image once
    /// [`Frame::finish_texture`] has shown it in the texture's slot.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or a pass has begun in the frame.
    /// - Another device made the texture, or no refill has made an image for it.
    /// - `pixels` doesn't fill the image's levels exactly.
    /// - Every part is copied already.
    pub fn stream_texture(
        &mut self,
        texture: &mut Texture,
        pixels: &[u8],
        budget: u64,
    ) -> Result<u64> {
        let commands = self.before_passes();
        let device = &self.frames.device;
        device.check_made("the texture streamed", texture.device());
        let path = device.upload_path();
        let unit = match path {
            UploadPath::HostImageCopy => 1,
            UploadPath::GraphicsQueue | UploadPath::TransferQueue => {
                device.copy_granularity().height
            }
        };
        let Some(pending) = texture.pending_mut() else {
            panic!("a texture is streamed once `Texture::refill` has made the image for it");
        };
        let total = pending.image.bytes();
        let [width, height] = pending.image.size();
        assert_eq!(
            pixels.len() as u64,
            total,
            "the pixels don't fill a {width}x{height} texture's {} levels in {:?}",
            pending.image.levels,
            pending.image.format,
        );
        assert!(
            pending.copied < total,
            "every part of the texture is copied already"
        );
        let format = pending.image.format;
        let part = next_part(format, pending.image.levels(), unit, pending.copied, budget);
        let first = pending.copied == 0;
        let last = pending.copied + part.bytes == total;
        let image = pending.image.raw;
        match path {
            UploadPath::HostImageCopy => {
                host_copy(&self.frames.device, image, pixels, &part, first)?;
            }
            UploadPath::GraphicsQueue => {
                let (staging, offset) =
                    self.stage(&pixels[part.offset as usize..][..part.bytes as usize])?;
                let regions = buffer_regions(&part, offset);
                let device = &self.frames.device;
                // SAFETY: the commands are recording outside a pass, the regions fit the image's
                // levels, and the staged pixels and the image live until the frame has finished:
                // staging and the image retire until then.
                unsafe {
                    device.begin_label(commands, c"stream texture");
                    if first {
                        device.raw().cmd_pipeline_barrier2(
                            commands,
                            &vk::DependencyInfo::default()
                                .image_memory_barriers(slice::from_ref(&to_copy(image))),
                        );
                    }
                    copy_to_image(device, commands, staging, image, &regions[..part.count]);
                    if last {
                        device.raw().cmd_pipeline_barrier2(
                            commands,
                            &vk::DependencyInfo::default()
                                .image_memory_barriers(slice::from_ref(&to_read(image))),
                        );
                    }
                    device.end_label(commands);
                }
            }
            UploadPath::TransferQueue => {
                let (staging, offset) =
                    self.stage(&pixels[part.offset as usize..][..part.bytes as usize])?;
                let regions = buffer_regions(&part, offset);
                let transfers = self.transfer_commands()?;
                let device = &self.frames.device;
                let [release, _] = texture_handover(handover_families(device), image);
                // SAFETY: the transfer commands are recording, the regions fit the image's levels,
                // and the staged pixels and the image live until the copies have finished: staging
                // and the image retire until then.
                unsafe {
                    device.begin_label(transfers, c"stream texture");
                    if first {
                        // Nothing has used the image, so it needs no ownership transfer.
                        device.raw().cmd_pipeline_barrier2(
                            transfers,
                            &vk::DependencyInfo::default()
                                .image_memory_barriers(slice::from_ref(&to_copy(image))),
                        );
                    }
                    copy_to_image(device, transfers, staging, image, &regions[..part.count]);
                    if last {
                        device.raw().cmd_pipeline_barrier2(
                            transfers,
                            &vk::DependencyInfo::default()
                                .image_memory_barriers(slice::from_ref(&release)),
                        );
                    }
                    device.end_label(transfers);
                }
                if last {
                    let pending = texture.pending_mut().expect("still streaming");
                    pending.released = self.frames.transfers_submitted + 1;
                }
            }
        }
        let pending = texture.pending_mut().expect("still streaming");
        pending.copied += part.bytes;
        Ok(part.bytes)
    }

    /// Shows the image streamed into `texture` in its slot, once its last part is there.
    ///
    /// The image replaces what the slot showed (a stand-in or an image of its own), and that
    /// retires. For the graphics queue or the host, the image shows at once. Through a transfer
    /// queue, it shows once the copies have finished, as of when this frame began. Returns whether
    /// the texture now shows an image of its own with none pending. So it returns `true` also for
    /// a texture that has shown its image already.
    ///
    /// The new image reaches the frame's bindless set at once, and each other set as its next
    /// frame begins. So frames before this one draw what the slot showed.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or another device made the texture.
    /// - A pass has begun in the frame and the image is to be shown. Passes recorded before it
    ///   would sample it unready: finish streaming before the frame's passes.
    pub fn finish_texture(&mut self, texture: &mut Texture) -> Result<bool> {
        self.outside_pass();
        let device = &self.frames.device;
        device.check_made("the texture finished", texture.device());
        let path = device.upload_path();
        let Some(pending) = texture.pending_mut() else {
            return Ok(texture.shown().is_some());
        };
        if pending.copied < pending.image.bytes() {
            return Ok(false);
        }
        let released = pending.released;
        if path == UploadPath::TransferQueue && released > self.frames.transfers_finished {
            return Ok(false);
        }
        assert!(
            !self.pass_begun,
            "a texture comes to show an image before the frame's passes, which would sample it \
             before it's ready"
        );
        let commands = self.before_passes();
        let pending = texture.take_pending().expect("just there");
        let mut image = pending.image;
        if path == UploadPath::TransferQueue {
            let [_, acquire] = texture_handover(handover_families(device), image.raw);
            // SAFETY: the commands are recording outside a pass, and the image lives until the
            // frame has finished: it retires until then.
            unsafe {
                device.begin_label(commands, c"finish texture");
                device.raw().cmd_pipeline_barrier2(
                    commands,
                    &vk::DependencyInfo::default().image_memory_barriers(slice::from_ref(&acquire)),
                );
                device.end_label(commands);
            }
            self.frames.transfer_wait = self.frames.transfer_wait.max(released);
        }
        image.written = true;
        // SAFETY: the view is of a live sampled image. The image retires by frames, so it lives
        // until this frame has finished. It is in the shader-read-only layout before any pass of
        // this frame, because its last copy or the acquire just recorded leaves it there. The slot
        // of the frame being recorded is this one's, and that set's last frame has finished.
        unsafe {
            device
                .bindless()
                .rewrite(device.raw(), image.view, texture.index(), self.slot)
        };
        if let Some(old) = texture.show(image) {
            old.retire();
        }
        Ok(true)
    }

    /// Shows `stand_in`'s image in `texture`'s slot, replacing what the slot showed.
    ///
    /// The texture's own image, if any, retires, and so does any image being streamed into it.
    /// The stand-in reaches the frame's bindless set at once, and each other set as its next frame
    /// begins. So frames before this one draw what the slot showed. The texture is then as
    /// [`Texture::placed`] made it: it holds the stand-in's image while its slot shows it, and can
    /// be refilled.
    ///
    /// # Panics
    ///
    /// If another device made either texture, or `stand_in` has no image of its own.
    pub fn hide_texture(&mut self, texture: &mut Texture, stand_in: &Texture) {
        let device = &self.frames.device;
        device.check_made("the texture hidden", texture.device());
        device.check_made("the stand-in", stand_in.device());
        let stood_in = stand_in.image_shown("a stand-in");
        // SAFETY: the stand-in's view is of a live sampled image. Frames write that image before
        // any shader samples it, as for the texture it's of. The texture holds the image from here
        // on while its slot shows it, and the image retires by frames once nothing holds it. So
        // the image lives until every frame that may sample it through the slot has finished, at
        // any lifetime of the stand-in itself. The slot of the frame being recorded is this one's,
        // and that set's last frame has finished.
        unsafe {
            device
                .bindless()
                .rewrite(device.raw(), stood_in.view, texture.index(), self.slot)
        };
        texture.stand_in(stood_in);
        if let Some(pending) = texture.take_pending() {
            pending.image.retire();
        }
        if let Some(image) = texture.take_shown() {
            image.retire();
        }
    }

    /// Copies the next part of `bytes` into `buffer`, by the device's upload path.
    ///
    /// `bytes` are all of the buffer's bytes. Returns the bytes copied: as many as fit `budget`, in
    /// multiples of 16, but at least 16 or what's left, so that each frame makes progress.
    ///
    /// The frame keeps nothing of `bytes`, so the caller gives them again, whole, until the last
    /// part is copied. What's staged is freed once the GPU is done with it. Through a transfer
    /// queue, the copies go in a submission no frame waits for. A device that copies textures from
    /// the host copies buffers on the graphics queue. Shaders and draws see the buffer once
    /// [`Frame::finish_buffer`] has taken it.
    ///
    /// # Panics
    ///
    /// - A forgotten pass is open, or a pass has begun in the frame.
    /// - Another device made the buffer, or frames have taken it for drawing.
    /// - `bytes` doesn't fill the buffer exactly, or every part is copied already.
    pub fn stream_buffer(
        &mut self,
        buffer: &mut GpuBuffer,
        bytes: &[u8],
        budget: u64,
    ) -> Result<u64> {
        let commands = self.before_passes();
        self.frames
            .device
            .check_made("the buffer streamed", buffer.device());
        assert!(
            !buffer.written(),
            "a buffer is streamed once, before frames take it for drawing"
        );
        let size = buffer.size();
        assert_eq!(
            bytes.len() as u64,
            size,
            "the bytes don't fill a buffer of {size}"
        );
        let target = buffer.raw();
        let (copied, _) = buffer.progress();
        let copied = *copied;
        assert!(copied < size, "every part of the buffer is copied already");
        let part = buffer_part(copied, size, budget);
        let (staging, offset) = self.stage(&bytes[copied as usize..][..part as usize])?;
        let region = vk::BufferCopy {
            src_offset: offset,
            dst_offset: copied,
            size: part,
        };
        let last = copied + part == size;
        match self.frames.device.upload_path() {
            UploadPath::TransferQueue => {
                let transfers = self.transfer_commands()?;
                let device = &self.frames.device;
                // SAFETY: the transfer commands are recording, the region fits the buffer, and the
                // staged bytes and the buffer live until the copies have finished: staging and the
                // buffer retire until then. Every queue shares the buffer, so a frame that takes
                // it needs only to wait on the semaphore.
                unsafe {
                    device.begin_label(transfers, c"stream buffer");
                    device
                        .raw()
                        .cmd_copy_buffer(transfers, staging, target, &[region]);
                    device.end_label(transfers);
                }
                if last {
                    let (_, released) = buffer.progress();
                    *released = self.frames.transfers_submitted + 1;
                }
            }
            UploadPath::HostImageCopy | UploadPath::GraphicsQueue => {
                // A pass on the compute queue waits for the batch the copy is in.
                self.frames.buffers_written = true;
                let device = &self.frames.device;
                let (readers, reads) = buffer_readers(device);
                let to_read = vk::MemoryBarrier2::default()
                    .src_stage_mask(vk::PipelineStageFlags2::COPY)
                    .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
                    .dst_stage_mask(readers)
                    .dst_access_mask(reads);
                let raw = device.raw();
                // SAFETY: the commands are recording outside a pass, the region fits the buffer,
                // and the staged bytes and the buffer live until the frame has finished: staging
                // and the buffer retire until then.
                unsafe {
                    device.begin_label(commands, c"stream buffer");
                    raw.cmd_copy_buffer(commands, staging, target, &[region]);
                    if last {
                        raw.cmd_pipeline_barrier2(
                            commands,
                            &vk::DependencyInfo::default()
                                .memory_barriers(slice::from_ref(&to_read)),
                        );
                    }
                    device.end_label(commands);
                }
            }
        }
        let (copied, _) = buffer.progress();
        *copied += part;
        Ok(part)
    }

    /// Takes `buffer` for drawing once its last part is there.
    ///
    /// Through the graphics queue, it takes the buffer at once. Through a transfer queue, it takes
    /// it once the copies have finished, as of when this frame began. Returns whether draws may
    /// take the buffer from now on, in this frame's passes and later frames'. So it returns `true`
    /// also for a buffer taken already.
    ///
    /// # Panics
    ///
    /// If a forgotten pass is open, or another device made the buffer.
    pub fn finish_buffer(&mut self, buffer: &mut GpuBuffer) -> Result<bool> {
        self.outside_pass();
        let device = &self.frames.device;
        device.check_made("the buffer finished", buffer.device());
        if buffer.written() {
            return Ok(true);
        }
        let size = buffer.size();
        let (copied, released) = buffer.progress();
        if *copied < size {
            return Ok(false);
        }
        if device.upload_path() == UploadPath::TransferQueue {
            let released = *released;
            if released > self.frames.transfers_finished {
                return Ok(false);
            }
            // Every queue shares the buffer, so the frame needs only to wait for the copies. That
            // wait makes what they wrote visible to all the frame's commands.
            self.frames.transfer_wait = self.frames.transfer_wait.max(released);
        }
        buffer.set_written();
        Ok(true)
    }

    /// How many submissions of copies on the transfer queue the GPU hadn't finished as this frame
    /// began.
    ///
    /// It is 0 on the other paths. A stream holds off copying while this is high. That keeps the
    /// copies in flight, their staging and their command buffers bounded when the copy engine
    /// falls behind the frames (a slow link, contention). A copy engine that keeps up leaves at
    /// most the last frame's unfinished.
    pub fn uploads_behind(&self) -> u64 {
        self.frames.transfers_submitted - self.frames.transfers_finished
    }

    /// Copies `bytes` into staging, where they wait for the copy into a resource.
    ///
    /// Returns the buffer and offset they're at.
    fn stage(&mut self, bytes: &[u8]) -> Result<(vk::Buffer, u64)> {
        let staged = self.frames.staging.upload(&self.frames.device, bytes)?;
        Ok((staged.buffer, staged.offset))
    }

    /// The commands the frame's copies on the transfer queue record into, begun with the first.
    ///
    /// They are a command buffer of the ring whose last submission has finished, else a new one,
    /// so that the frame never waits for one. The ring grows only while frames copy with
    /// submissions unfinished. A caller can hold off copying then, by [`Frame::uploads_behind`].
    fn transfer_commands(&mut self) -> Result<vk::CommandBuffer> {
        if let Some(i) = self.transfers {
            return Ok(self.frames.transfers[i].commands);
        }
        let frames = &mut *self.frames;
        let free = (frames.transfers.iter()).position(|t| t.submitted <= frames.transfers_finished);
        let i = match free {
            Some(i) => i,
            None => {
                let family = (frames.device.transfer_family())
                    .expect("a device that uploads through a transfer queue has one");
                let name = format!("transfers {}", frames.transfers.len());
                let (pool, commands, name) = command_buffer(&frames.device, family, name)?;
                frames.transfers.push(TransferCommands {
                    pool,
                    commands,
                    name,
                    submitted: 0,
                });
                frames.transfers.len() - 1
            }
        };
        let transfers = &frames.transfers[i];
        // SAFETY: the transfer timeline has passed the submission the commands were last in, if
        // any, so the GPU is done with them and the pool's commands can be reset and recorded
        // again.
        unsafe {
            begin_recording(
                &frames.device,
                transfers.pool,
                transfers.commands,
                &transfers.name,
            )
        }?;
        frames.device.transfer_begun(frames.transfers_submitted + 1);
        self.transfers = Some(i);
        Ok(transfers.commands)
    }
}

/// How many bytes the next part of a buffer of `size` bytes takes, after the first `copied`.
///
/// The part fits `budget`. It is a multiple of [`BUFFER_PART`], at least one, unless it reaches
/// the end.
fn buffer_part(copied: u64, size: u64, budget: u64) -> u64 {
    let left = size - copied;
    let want = budget / BUFFER_PART * BUFFER_PART;
    left.min(want.max(BUFFER_PART))
}

/// The copies of `part`'s regions (the first `part.count`) into their levels.
///
/// They copy from the staged bytes at `staged`, where the part's first byte is.
fn buffer_regions(part: &Part, staged: u64) -> [vk::BufferImageCopy; MAX_LEVELS] {
    let mut regions = [vk::BufferImageCopy::default(); MAX_LEVELS];
    for (copy, region) in regions.iter_mut().zip(part.regions()) {
        let offset = staged + (region.offset - part.offset);
        *copy = copy_region(offset, [0, region.y], region.size, region.level);
    }
    regions
}

/// Records in `commands` a copy of `regions` of the bytes staged in `buffer` into `image`.
///
/// `image` is in the transfer destination layout.
///
/// # Safety
///
/// - `commands` must be recording, outside a pass.
/// - The regions must fit the image's levels and the staged bytes.
/// - The image and the staged bytes must live until the copy has finished.
unsafe fn copy_to_image(
    device: &Device,
    commands: vk::CommandBuffer,
    buffer: vk::Buffer,
    image: vk::Image,
    regions: &[vk::BufferImageCopy],
) {
    // SAFETY: the caller guarantees it.
    unsafe {
        device.raw().cmd_copy_buffer_to_image(
            commands,
            buffer,
            image,
            vk::ImageLayout::TRANSFER_DST_OPTIMAL,
            regions,
        );
    }
}

/// Writes `part` of `pixels` into `image` from the CPU (host image copy).
///
/// `pixels` hold all of the image's bytes. The write is in the shader-read-only layout. If
/// `first`, the host first transitions the image to that layout. The device's next submission
/// makes the writes visible to the device.
fn host_copy(
    device: &Device,
    image: vk::Image,
    pixels: &[u8],
    part: &Part,
    first: bool,
) -> Result<()> {
    let functions = device
        .host_image_copy_fn()
        .expect("only a device that uploads by host image copy copies from the host");
    let texture = format_args!("image {image:?}");
    if first {
        let transition = vk::HostImageLayoutTransitionInfoEXT::default()
            .image(image)
            .old_layout(vk::ImageLayout::UNDEFINED)
            .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
            .subresource_range(COLOR_RANGE);
        // SAFETY: the image is live and made for host transfers, which the device enabled. The
        // target is the shader-read-only layout, which the device listed as one host copies write.
        // No submission has used the image, since nothing has been copied into it, and `&mut`
        // keeps the engine off it.
        unsafe { functions.transition_image_layout(slice::from_ref(&transition)) }
            .map_err(crate::vk_failed("vkTransitionImageLayoutEXT", texture))?;
    }
    // One region per part region, each from where its bytes start. A row length and image height
    // of 0 pack rows tightly, in whole blocks for BC7. A region's extent is its rows' extent. That
    // extent needn't be a multiple of a block's sides where the region reaches the level's bottom
    // (VUID-VkCopyMemoryToImageInfo-dstImage-00207 and -00208).
    let mut regions = [vk::MemoryToImageCopyEXT::default(); MAX_LEVELS];
    for (copy, region) in regions.iter_mut().zip(part.regions()) {
        *copy = vk::MemoryToImageCopyEXT::default()
            .host_pointer(pixels[region.offset as usize..].as_ptr().cast())
            .image_subresource(color_layers(region.level))
            .image_offset(vk::Offset3D {
                x: 0,
                y: region.y as i32,
                z: 0,
            })
            .image_extent(vk::Extent3D {
                width: region.size[0],
                height: region.size[1],
                depth: 1,
            });
    }
    let info = vk::CopyMemoryToImageInfoEXT::default()
        .dst_image(image)
        .dst_image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .regions(&regions[..part.count]);
    // SAFETY: as above, in the layout the first part changed to. The regions are rows of the
    // image's levels. `pixels` was checked to hold those levels' bytes, tightly packed one level
    // after another.
    unsafe { functions.copy_memory_to_image(&info) }
        .map_err(crate::vk_failed("vkCopyMemoryToImageEXT", texture))
}

/// The barrier that takes `image` into the transfer destination layout for copies, on any queue.
///
/// Nothing has used `image` yet.
fn to_copy(image: vk::Image) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .old_layout(vk::ImageLayout::UNDEFINED)
        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .src_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .dst_queue_family_index(vk::QUEUE_FAMILY_IGNORED)
        .image(image)
        .subresource_range(COLOR_RANGE)
}

/// The barrier that makes the copies into `image` on the graphics queue visible to what reads it,
/// in the shader-read-only layout.
fn to_read(image: vk::Image) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(TEXTURE_READERS)
        .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .image(image)
        .subresource_range(COLOR_RANGE)
}

/// The families of the queues a texture is handed over between: the transfer queue's, then the
/// graphics queue's.
fn handover_families(device: &Device) -> [u32; 2] {
    let transfer = device
        .transfer_family()
        .expect("a device that uploads through a transfer queue has one");
    [transfer, device.graphics_family()]
}

/// The barriers that hand a texture the transfer queue filled over to the graphics queue.
///
/// - The release runs on the transfer queue after the last copy.
/// - The acquire runs on the graphics queue, before the passes of the frame that takes the
///   texture, once the copies have finished.
///
/// Vulkan requires the two to match, except the stages and accesses each ignores of the other's
/// side. Vulkan changes the layout once, between them. Validation checks the layout they leave
/// only against the next use of the texture. Sampling through the bindless sets doesn't count as
/// a use.
fn texture_handover(
    [transfer, graphics]: [u32; 2],
    image: vk::Image,
) -> [vk::ImageMemoryBarrier2<'static>; 2] {
    let barrier = vk::ImageMemoryBarrier2::default()
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
        .src_queue_family_index(transfer)
        .dst_queue_family_index(graphics)
        .image(image)
        .subresource_range(COLOR_RANGE);
    [
        barrier
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE),
        barrier
            .dst_stage_mask(TEXTURE_READERS)
            .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ),
    ]
}

/// Bytes in a frame's arena, valid for the GPU during that frame, whose [`Frames`] it borrows.
///
/// [`Frames`]: crate::Frames
#[derive(Clone, Copy, Debug)]
pub struct Upload<'a> {
    pub(super) buffer: vk::Buffer,
    pub(super) offset: u64,
    pub(super) size: u64,
    address: vk::DeviceAddress,
    /// The handle of the device whose frames hold the bytes.
    pub(super) device: vk::Device,
    frames: PhantomData<&'a ()>,
}

impl Upload<'_> {
    /// Where shaders read the bytes, through a buffer pointer.
    pub fn address(&self) -> u64 {
        self.address
    }
}

/// Memory the CPU writes during a frame for the GPU to read in it, allocated by bumping an
/// offset.
///
/// - A frame's own arena holds geometry, data shaders read, and pixels on their way to textures.
///   It resets when the frame's slot comes round again. It grows by adding buffers, and the reset
///   merges them into one big enough for them all. So frames stop allocating at a steady state.
/// - A reset also makes room for what the frame says it will take ([`Frames::reserve`]), before
///   the frame acquires anything.
/// - Neither grows a buffer past the device's buffer limit ([`Device::buffer_limit`]). A frame
///   that takes more than the limit, unreserved, keeps adding buffers each time its slot comes
///   round.
/// - Staging holds the parts of meshes and textures a frame streams. It is emptied as each frame
///   is submitted, so that it holds nothing once the parts stop coming.
///
/// [`Frames::reserve`]: crate::Frames::reserve
pub(super) struct Arena {
    usage: vk::BufferUsageFlags,
    memory: Memory,
    /// Its buffers' debug name.
    name: Cow<'static, str>,
    /// The least a new buffer holds.
    least: u64,
    /// Uploads fill the buffer at `current`, then those after it, which are empty.
    buffers: Vec<Buffer>,
    current: usize,
    /// How much of the buffer at `current` is used.
    used: u64,
    /// What the uploads since it was last emptied took, each from a multiple of the alignment.
    taken: u64,
    /// Largest single upload since it was last emptied.
    largest: u64,
    /// The most `taken` has been.
    peak: u64,
    /// The most `taken` (or reserved) has been in the current window of [`WINDOW`](Self::WINDOW)
    /// resets, the largest single upload in that window, and the resets in it so far.
    recent: u64,
    recent_largest: u64,
    resets: u32,
}

impl Arena {
    /// Every upload starts at a multiple of this.
    ///
    /// It covers index buffers, texture copies (BC7's 16-byte blocks among them), a transfer
    /// queue's copies and the data types shaders read.
    const ALIGNMENT: u64 = 16;

    /// Resets over which the arena keeps room for the most a use took: 1,024, some 34 s of frames
    /// at 60 fps for a frame's arena. A window that took less than half its room shrinks it.
    const WINDOW: u32 = 1024;

    /// The arena of slot `slot`'s frames, whose first buffer holds 1 MiB.
    pub(super) fn frame(slot: u64) -> Self {
        let usage = vk::BufferUsageFlags::INDEX_BUFFER
            | vk::BufferUsageFlags::STORAGE_BUFFER
            | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS
            | vk::BufferUsageFlags::TRANSFER_SRC;
        let name = match slot {
            0 => Cow::Borrowed("frame 0 arena"),
            1 => Cow::Borrowed("frame 1 arena"),
            _ => Cow::Owned(format!("frame {slot} arena")),
        };
        Self::new(usage, Memory::Upload, name, 1 << 20)
    }

    /// Staging, whose buffers hold at least 16 MiB.
    ///
    /// 16 MiB is a frame's budget of parts, so that a frame streams in one allocation.
    pub(super) fn staging() -> Self {
        let usage = vk::BufferUsageFlags::TRANSFER_SRC;
        Self::new(
            usage,
            Memory::Staging,
            Cow::Borrowed("upload staging"),
            16 << 20,
        )
    }

    fn new(
        usage: vk::BufferUsageFlags,
        memory: Memory,
        name: Cow<'static, str>,
        least: u64,
    ) -> Self {
        Self {
            usage,
            memory,
            name,
            least,
            buffers: Vec::new(),
            current: 0,
            used: 0,
            taken: 0,
            largest: 0,
            peak: 0,
            recent: 0,
            recent_largest: 0,
            resets: 0,
        }
    }

    /// Empties the arena, once the GPU has finished the frame that last used it, and makes room
    /// for the `reserve` bytes its next uses will take, whose largest single upload is `largest`.
    ///
    /// An arena that grew past one buffer merges into one with [`room`](Self::room) for the most
    /// its window's uses took or reserved when `reserve <= limit`. A reserve past the device's
    /// buffer limit takes `full` buffers of `limit` at `0..full` and an optional smaller `spare`
    /// buffer last at index `full`, planned by [`arena_plan`]. At the end of a window, an arena
    /// holding more than twice its target total shrinks to it, ignoring OOM on shrink.
    ///
    /// New buffers are built into a temporary list before committing so an allocation failure rolls
    /// back cleanly without leaking temporary buffers. If existing buffers already [take](Self::takes)
    /// the reserve, it keeps them and goes on. Otherwise it fails, keeping no record of the reserve.
    pub(super) fn reset(&mut self, device: &Arc<Device>, reserve: u64, largest: u64) -> Result<()> {
        self.recent = self.recent.max(self.taken);
        self.recent_largest = self.recent_largest.max(self.largest);
        self.resets += 1;
        (self.current, self.used, self.taken, self.largest) = (0, 0, 0, 0);
        let limit = device.buffer_limit();
        let window = self.resets >= Self::WINDOW;
        let effective_largest = if reserve == 0 {
            0
        } else if largest == 0 {
            reserve.min(limit)
        } else {
            largest.min(limit)
        };
        let remade = if reserve > limit {
            let (need_full, need_spare) = arena_plan(reserve, largest, limit);
            if !self.takes_plan(need_full, need_spare, limit) {
                self.remake_plan(device, need_full, need_spare, limit)
            } else if window {
                let peak = self.recent.max(reserve);
                let peak_largest = self.recent_largest.max(effective_largest);
                let (target_full, target_spare) = arena_plan(peak, peak_largest, limit);
                let target_total = (target_full as u64)
                    .saturating_mul(limit)
                    .saturating_add(target_spare);
                if self.held() > target_total.saturating_mul(2) {
                    #[expect(
                        clippy::let_underscore_must_use,
                        reason = "shrinking is best-effort; on OOM the arena keeps its existing buffers"
                    )]
                    let _ = self.remake_plan(device, target_full, target_spare, limit);
                }
                Ok(())
            } else {
                Ok(())
            }
        } else {
            let room = self.room(self.recent.max(reserve), limit);
            if self.buffers.len() > 1 || self.held() < reserve || (window && self.held() > 2 * room)
            {
                let exact = reserve.max(self.least).min(limit);
                let remake_one = |this: &mut Self, bytes: u64| {
                    let (full, spare) = if bytes == limit { (1, 0) } else { (0, bytes) };
                    this.remake_plan(device, full, spare, limit)
                };
                remake_one(self, room).or_else(|error| {
                    if exact < room && !self.takes(reserve, largest, limit) {
                        remake_one(self, exact)
                    } else {
                        Err(error)
                    }
                })
            } else {
                Ok(())
            }
        };
        if remade.is_err() && !self.takes(reserve, largest, limit) {
            return remade;
        }
        self.recent = self.recent.max(reserve);
        self.recent_largest = self.recent_largest.max(effective_largest);
        if window {
            (self.recent, self.recent_largest, self.resets) = (0, 0, 0);
        }
        Ok(())
    }

    /// Rebuilds the arena to `full` buffers of `limit` bytes at `0..full` followed by an optional
    /// `spare`-byte buffer at index `full`.
    ///
    /// Reuses existing leading `limit`-sized buffers (and an exact-sized trailing spare) where
    /// possible, building any newly allocated buffers into a temporary list before committing so
    /// an allocation failure leaves `self.buffers` untouched and destroys the temporary buffers
    /// immediately.
    fn remake_plan(
        &mut self,
        device: &Arc<Device>,
        full: usize,
        spare: u64,
        limit: u64,
    ) -> Result<()> {
        let held_full = self
            .buffers
            .iter()
            .take_while(|buffer| buffer.size() == limit)
            .count();
        let reuse_full = held_full.min(full);
        let reuse_spare = spare > 0
            && reuse_full == full
            && self
                .buffers
                .get(full)
                .is_some_and(|buffer| buffer.size() == spare);
        let need_full = full - reuse_full;
        let need_spare = spare > 0 && !reuse_spare;
        let mut added = Vec::with_capacity(need_full + usize::from(need_spare));
        let (usage, memory, name) = (self.usage, self.memory, &self.name);
        let make = |added: &mut Vec<Buffer>, bytes: u64| -> Result<()> {
            match Buffer::new(device, bytes, usage, memory, name.clone()) {
                Ok(buffer) => {
                    added.push(buffer);
                    Ok(())
                }
                Err(error) => {
                    for buffer in added.drain(..) {
                        // SAFETY: these buffers were created inside this `remake_plan` call and
                        // have never been referenced by any GPU command.
                        unsafe { buffer.destroy_immediately() };
                    }
                    Err(error)
                }
            }
        };
        for _ in 0..need_full {
            make(&mut added, limit)?;
        }
        if need_spare {
            make(&mut added, spare)?;
        }
        let keep = reuse_full + usize::from(reuse_spare);
        self.buffers.truncate(keep);
        self.buffers.extend(added);
        Ok(())
    }

    /// Whether its buffers take `reserve` bytes of uploads (each at most `largest`) however a
    /// frame splits them, as [`upload`](Self::upload) places them.
    fn takes(&self, reserve: u64, largest: u64, limit: u64) -> bool {
        if reserve > limit {
            let (full, spare) = arena_plan(reserve, largest, limit);
            self.takes_plan(full, spare, limit)
        } else {
            reserve == 0 || self.buffers.iter().any(|buffer| buffer.size() >= reserve)
        }
    }

    /// Whether its buffers satisfy `(full, spare)` with `full` leading `limit`-sized buffers and
    /// an optional trailing buffer of at least `spare` bytes.
    fn takes_plan(&self, full: usize, spare: u64, limit: u64) -> bool {
        if full == 0 {
            return spare == 0 || self.buffers.iter().any(|buffer| buffer.size() >= spare);
        }
        let held_full = self
            .buffers
            .iter()
            .take_while(|buffer| buffer.size() == limit)
            .count();
        if spare == 0 {
            held_full >= full
        } else {
            held_full > full
                || (held_full == full
                    && self
                        .buffers
                        .get(full)
                        .is_some_and(|buffer| buffer.size() >= spare))
        }
    }

    /// The room an arena keeps for uses that took `taken`: a quarter more, in whole 64 KiB, and
    /// at least its least buffer, but no more than `limit`, the device's buffer limit.
    fn room(&self, taken: u64, limit: u64) -> u64 {
        (taken + taken / 4)
            .next_multiple_of(64 << 10)
            .max(self.least)
            .min(limit)
    }

    /// The bytes of the buffer an upload of `size` adds once the newest, of `last` bytes, is
    /// full: twice the newest and at least its least buffer, up to `limit`, the device's buffer
    /// limit, but never less than the upload.
    ///
    /// So only an upload past the limit asks for a buffer past it, which `Buffer::new` refuses.
    fn grown(&self, last: u64, size: u64, limit: u64) -> u64 {
        (last * 2).max(self.least).min(limit).max(size)
    }

    /// Empties the arena and drops its buffers.
    ///
    /// The buffers retire until the GPU has finished the frame being recorded and the copies it
    /// recorded.
    pub(super) fn clear(&mut self) {
        self.buffers.clear();
        self.current = 0;
        self.used = 0;
        self.taken = 0;
        self.largest = 0;
    }

    /// The bytes of its buffers.
    pub(super) fn held(&self) -> u64 {
        self.buffers.iter().map(Buffer::size).sum()
    }

    /// The most the uploads between two resets have taken of the arena.
    ///
    /// Each upload counts from a multiple of [`ALIGNMENT`](Self::ALIGNMENT). For a frame's own
    /// arena, this is a frame's peak.
    pub(super) fn peak(&self) -> u64 {
        self.peak
    }

    fn upload<'a>(&mut self, device: &Arc<Device>, bytes: &[u8]) -> Result<Upload<'a>> {
        let size = bytes.len() as u64;
        let mut offset = self.used.next_multiple_of(Self::ALIGNMENT);
        let fits = |buffer: &Buffer| offset + size <= buffer.size();
        if !self.buffers.get(self.current).is_some_and(fits) {
            // The first empty buffer after it that holds the upload, else a new one.
            let after = self.current + 1..self.buffers.len();
            match after.into_iter().find(|&i| size <= self.buffers[i].size()) {
                Some(i) => self.current = i,
                None => {
                    let last = self.buffers.last().map_or(0, Buffer::size);
                    self.grow(device, self.grown(last, size, device.buffer_limit()))?;
                }
            }
            offset = 0;
        }
        let buffer = &mut self.buffers[self.current];
        buffer.write(offset, bytes);
        self.used = offset + size;
        self.taken += size.next_multiple_of(Self::ALIGNMENT);
        self.largest = self.largest.max(size);
        self.peak = self.peak.max(self.taken);
        Ok(Upload {
            buffer: buffer.raw(),
            offset,
            size,
            address: buffer.address() + offset,
            device: device.handle(),
            frames: PhantomData,
        })
    }

    /// Adds a buffer of `size` bytes, which uploads fill next.
    fn grow(&mut self, device: &Arc<Device>, size: u64) -> Result<()> {
        let buffer = Buffer::new(device, size, self.usage, self.memory, self.name.clone())?;
        self.buffers.push(buffer);
        self.current = self.buffers.len() - 1;
        self.used = 0;
        Ok(())
    }

    /// Makes what the CPU wrote visible to the GPU.
    pub(super) fn flush(&self) -> Result<()> {
        for buffer in &self.buffers {
            buffer.flush()?;
        }
        Ok(())
    }
}

/// Rounds a non-zero arena buffer size up to 64 KiB, capped at `limit`.
fn arena_buffer_size(bytes: u64, limit: u64) -> u64 {
    if bytes == 0 {
        return 0;
    }
    bytes
        .checked_next_multiple_of(64 << 10)
        .unwrap_or(u64::MAX)
        .min(limit)
}

/// Plans `(full, spare)` buffers for an arena reserving `reserve` bytes whose largest single
/// upload is `largest`, under per-buffer limit `limit`.
///
/// Full buffers are `limit` bytes each at `0..full`, followed by an optional smaller `spare`
/// buffer at index `full` (`0` for none). Guarantees worst-case Next-Fit packing never overflows
/// into an unallocated buffer.
pub(super) fn arena_plan(reserve: u64, largest: u64, limit: u64) -> (usize, u64) {
    if reserve == 0 || limit == 0 {
        return (0, 0);
    }
    if reserve <= limit {
        let size = arena_buffer_size(reserve, limit);
        return if size == limit { (1, 0) } else { (0, size) };
    }
    let m = if largest == 0 {
        reserve.min(limit)
    } else {
        largest.clamp(Arena::ALIGNMENT.min(limit), limit)
    };
    let (k, guaranteed) = if m <= limit / 2 {
        let step = limit - m;
        let k = (reserve - limit).div_ceil(step);
        let guaranteed = u128::from(k) * u128::from(step);
        (k, guaranteed)
    } else {
        let guaranteed_at = |k: u64| -> u128 {
            u128::from(k / 2) * u128::from(limit) + u128::from(k % 2) * u128::from(limit - m)
        };
        let target = u128::from(reserve - limit);
        let mut k = 2 * ((reserve - limit) / limit);
        while guaranteed_at(k) < target {
            k += 1;
        }
        (k, guaranteed_at(k))
    };
    let rem = u128::from(reserve).saturating_sub(guaranteed) as u64;
    let spare = if rem == 0 {
        0
    } else {
        arena_buffer_size(rem, limit)
    };
    let k = usize::try_from(k).expect("arena buffer count fits in usize");
    if spare == limit {
        (k + 1, 0)
    } else {
        (k, spare)
    }
}

#[cfg(test)]
mod tests {
    use ash::vk::Handle;

    use super::*;

    #[test]
    fn a_handover_releases_and_acquires_alike_but_for_each_sides_stages() {
        use vk::AccessFlags2 as Access;
        use vk::PipelineStageFlags2 as Stage;
        // The transfer queue's family, then the graphics queue's.
        let families = [1, 0];

        let image = vk::Image::from_raw(7);
        let [release, acquire] = texture_handover(families, image);
        let alike = |barrier: &vk::ImageMemoryBarrier2<'_>| {
            let range = barrier.subresource_range;
            let whole = (range.base_mip_level, range.level_count, range.layer_count);
            let layouts = (barrier.old_layout, barrier.new_layout);
            let queues = (
                barrier.src_queue_family_index,
                barrier.dst_queue_family_index,
            );
            (layouts, queues, barrier.image, range.aspect_mask, whole)
        };
        let expected = (
            (
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
            ),
            (1, 0),
            image,
            vk::ImageAspectFlags::COLOR,
            (0, vk::REMAINING_MIP_LEVELS, 1),
        );
        assert_eq!(alike(&release), expected);
        assert_eq!(alike(&acquire), expected);
        let sides = |barrier: &vk::ImageMemoryBarrier2<'_>| {
            let src = (barrier.src_stage_mask, barrier.src_access_mask);
            (src, (barrier.dst_stage_mask, barrier.dst_access_mask))
        };
        let none = (Stage::NONE, Access::NONE);
        assert_eq!(
            sides(&release),
            ((Stage::COPY, Access::TRANSFER_WRITE), none)
        );
        let sampled = (TEXTURE_READERS, Access::SHADER_SAMPLED_READ);
        assert_eq!(sides(&acquire), (none, sampled));
    }

    /// An arena keeps a quarter more than its uses took, in whole 64 KiB, and no less than its
    /// least buffer.
    #[test]
    fn an_arena_keeps_a_quarter_more_than_its_uses_took() {
        let arena = Arena::frame(0);
        let room = |taken| arena.room(taken, u64::MAX);
        assert_eq!(room(0), 1 << 20);
        assert_eq!(room(12_260_880), 15_335_424);
        assert_eq!(room(8 << 20), 10 << 20);
        assert!(room(12_260_880) >= 12_260_880 * 5 / 4);
    }

    /// An arena grows by doubling, and keeps a quarter more than its uses took, up to the device's
    /// buffer limit and no further.
    ///
    /// Only an upload past the limit asks for more: its own size, which `Buffer::new` refuses.
    #[test]
    fn an_arena_grows_and_keeps_room_up_to_the_buffer_limit() {
        let arena = Arena::frame(0);
        // Vulkan's least `maxBufferSize` and `maxMemoryAllocationSize`.
        let limit = 1 << 30;
        // 900 MiB of uses would keep 1,125 MiB.
        assert_eq!(arena.room(900 << 20, limit), limit);
        assert_eq!(arena.room(8 << 20, limit), 10 << 20);
        // A full buffer of 768 MiB would double to 1.5 GiB for 16 bytes more.
        assert_eq!(arena.grown(768 << 20, 16, limit), limit);
        assert_eq!(arena.grown(1 << 20, 16, limit), 2 << 20);
        assert_eq!(arena.grown(0, 16, limit), 1 << 20, "its least buffer first");
        assert_eq!(
            arena.grown(1 << 20, 5 << 20, limit),
            5 << 20,
            "the upload's size"
        );
        assert_eq!(
            arena.grown(512 << 20, limit + 1, limit),
            limit + 1,
            "past the limit"
        );
        // A limit under the least buffer, as a test lowers it.
        assert_eq!(arena.grown(0, 16, 4096), 4096);
        assert_eq!(arena.room(0, 4096), 4096);
    }

    /// A buffer's parts are at least 16 bytes, in multiples of 16 within the budget.
    ///
    /// The last part is the exception: it reaches the end.
    #[test]
    fn buffer_parts_are_multiples_of_sixteen_bytes_until_the_end() {
        assert_eq!(buffer_part(0, 100, 50), 48);
        assert_eq!(buffer_part(48, 100, 50), 48);
        assert_eq!(buffer_part(96, 100, 50), 4);
        assert_eq!(buffer_part(0, 100, 3), 16);
        assert_eq!(buffer_part(0, 12, 3), 12);
        assert_eq!(buffer_part(0, 100, 1 << 20), 100);
    }

    /// Simulates [`Arena::upload`]'s Next-Fit placement across `(full, spare)` buffers of `limit`,
    /// returning whether every upload fit without growing.
    fn fits_plan(full: usize, spare: u64, limit: u64, uploads: &[u64]) -> bool {
        let mut caps = vec![limit; full];
        if spare > 0 {
            caps.push(spare);
        }
        let (mut current, mut used) = (0usize, 0u64);
        for &size in uploads {
            let offset = used.next_multiple_of(Arena::ALIGNMENT);
            if caps.get(current).is_none_or(|&cap| offset + size > cap) {
                let Some(next) = (current + 1..caps.len()).find(|&i| size <= caps[i]) else {
                    return false;
                };
                current = next;
                used = size;
            } else {
                used = offset + size;
            }
        }
        true
    }

    #[test]
    fn arena_plan_sizes_spare_by_largest_upload_and_satisfies_worst_case_packing() {
        const MIB: u64 = 1 << 20;
        const KIB: u64 = 1 << 10;
        let limit = 3 * MIB;

        // Zero and single-buffer reserves.
        assert_eq!(arena_plan(0, 0, limit), (0, 0));
        assert_eq!(arena_plan(100, 100, limit), (0, 64 * KIB));
        assert_eq!(arena_plan(2 * MIB, 2 * MIB, limit), (0, 2 * MIB));
        assert_eq!(arena_plan(limit, limit, limit), (1, 0));
        assert_eq!(arena_plan(limit - 1, 64 * KIB, limit), (1, 0));

        // m <= limit / 2: spare is strictly smaller than `limit`.
        assert_eq!(arena_plan(4 * MIB, 256 * KIB, limit), (1, 1280 * KIB));
        assert_eq!(arena_plan(4 * MIB, MIB, limit), (1, 2 * MIB));
        // Spare rounding to `limit` normalizes to `(k + 1, 0)`.
        assert_eq!(arena_plan(5 * MIB, MIB, limit), (2, 0));

        // m > limit / 2 and largest == 0 (conservative fallback to limit).
        assert_eq!(arena_plan(4 * MIB, 0, limit), (2, MIB));
        assert_eq!(arena_plan(4 * MIB, 4 * MIB, limit), (2, MIB));
        assert_eq!(arena_plan(6 * MIB, 0, limit), (3, 0));
        assert_eq!(arena_plan(7 * MIB, 0, limit), (4, MIB));
        assert_eq!(arena_plan(7 * MIB, 2 * MIB, limit), (4, 0));
        assert_eq!(arena_plan(3584 * KIB, 2 * MIB, limit), (1, 2560 * KIB));

        // Adversarial worst-case packing check across both regimes.
        for &(reserve, largest) in &[
            (4 * MIB, 64 * KIB),
            (4 * MIB, 256 * KIB),
            (4 * MIB, MIB),
            (4 * MIB, 2 * MIB),
            (4 * MIB, 3 * MIB),
            (7 * MIB, 256 * KIB),
            (7 * MIB, 2 * MIB),
            (7 * MIB, 3 * MIB),
            (10 * MIB, 512 * KIB),
            (10 * MIB, 2 * MIB),
            (10 * MIB, 0),
        ] {
            let (full, spare) = arena_plan(reserve, largest, limit);
            let max_item = if largest == 0 {
                reserve.min(limit)
            } else {
                largest.clamp(Arena::ALIGNMENT, limit)
            };

            // Pattern 1: uniform `max_item` chunks + remainder.
            let mut uniform = Vec::new();
            let mut left = reserve;
            while left > 0 {
                let chunk = left.min(max_item);
                uniform.push(chunk);
                left -= chunk.next_multiple_of(Arena::ALIGNMENT).min(left);
            }
            assert!(
                fits_plan(full, spare, limit, &uniform),
                "uniform failed for reserve={reserve}, largest={largest}, plan=({full}, {spare})"
            );

            // Pattern 2: alternating tiny (16 B) + `max_item` to trigger worst-case Next-Fit spills.
            let mut alternating = Vec::new();
            let mut left = reserve;
            let mut tiny = true;
            while left > 0 {
                let chunk = if tiny {
                    left.min(Arena::ALIGNMENT)
                } else {
                    left.min(max_item)
                };
                alternating.push(chunk);
                left -= chunk.next_multiple_of(Arena::ALIGNMENT).min(left);
                tiny = !tiny;
            }
            assert!(
                fits_plan(full, spare, limit, &alternating),
                "alternating failed for reserve={reserve}, largest={largest}, plan=({full}, {spare})"
            );

            // Pattern 3: fill just past `limit - max_item` then emit `max_item` to waste `max_item - 16`
            // bytes at the tail of every full buffer.
            let mut tail_waste = Vec::new();
            let mut left = reserve;
            let filler = (limit - max_item + Arena::ALIGNMENT).min(max_item);
            let mut in_buf = 0u64;
            while left > 0 {
                let want = if in_buf + max_item <= limit {
                    filler
                } else {
                    max_item
                };
                let chunk = left.min(want);
                tail_waste.push(chunk);
                let step = chunk.next_multiple_of(Arena::ALIGNMENT);
                if in_buf + step > limit {
                    in_buf = step;
                } else {
                    in_buf += step;
                }
                left -= step.min(left);
            }
            assert!(
                fits_plan(full, spare, limit, &tail_waste),
                "tail_waste failed for reserve={reserve}, largest={largest}, plan=({full}, {spare})"
            );
        }
    }
}
