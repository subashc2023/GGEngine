//! A graph's own images and buffers, for a frame.
//!
//! Images are made from the kinds and sizes the passes declare. Each image sits at the start of a
//! block of memory, shared by images whose uses in a frame don't overlap. Images are kept for later
//! frames that declare them alike, while uses within a block still don't overlap. Only what changed
//! is made again:
//!
//! - An image declared anew goes in a block it fits whose images it doesn't overlap, or else in a
//!   new block.
//! - An image declared at another size replaces the one made, at once.
//! - An image no frame begun has declared for [`UNDECLARED_FRAMES`] frames in a row is retired. So
//!   turning a pass off frees its images, and toggling it doesn't remake them each time.
//! - Of two kept images whose uses now overlap in a block, the later declared is made again.
//! - A block left without images is retired.
//!
//! A block remembers what the last use of any image in it left. The first use of another image, in
//! the frame or the next, waits for that. Each image also remembers what its own last use left,
//! and its next use waits for that too.
//!
//! Each buffer has memory of its own. A buffer is kept for later frames that declare one of its
//! name no larger, and is filled with zeros before its first use. Each buffer remembers what its
//! last use on each queue left, and its uses across the two queues. Frames plan their batches by
//! those uses.
//!
//! What a frame leaves undeclared goes only once the frame begins ([`Transients::let_go`]). So a
//! frame that fails to begin, such as for want of memory, keeps every buffer the frames before it
//! had, and every image it leaves undeclared. Only images it replaces or makes again go at once.
//! A frame that holds an image ([`Graph::held`]) lets go of nothing.

use std::sync::Arc;

use ash::vk;
use gg_core::Result;
use tracing::trace;

use super::batches::Crossing;
use super::graph::{
    Access, Barrier, BufferId, Graph, Hazard, ImageDecl, ImageId, ImageKind, Queue,
};
use crate::Device;
use crate::buffer::Buffer;
use crate::device::Retired;
use crate::image::{check_size, image_info, image_view};
use crate::vma::{Allocation, Memory};

/// How many frames in a row a graph's own image can go undeclared before frames free its memory.
///
/// About a second at 60 fps. Fewer would remake every image each time a pass is toggled.
pub const UNDECLARED_FRAMES: u32 = 60;

/// Begun frames over which a graph's own buffer tracks its peak declared size before shrinking.
///
/// When the peak over a window rounds up to at most half the buffer's current size, the next
/// frame attempts to allocate a smaller buffer.
pub const BUFFER_SHRINK_WINDOW: u32 = 128;

/// Consecutive out-of-memory skips of the same graph shape before undeclared transients are
/// evicted so the new graph can fit.
pub const SKIP_EVICT_FRAMES: u32 = 4;

/// The images and buffers made for the graphs' own, and the blocks of memory the images are in.
pub(crate) struct Transients {
    device: Arc<Device>,
    made: Vec<Made>,
    blocks: Vec<Block>,
    /// For each of the graph's images, by index, the one made for it, if it's the graph's own.
    of: Vec<Option<usize>>,
    /// The first and last passes that use each of the graph's images, if any does.
    lifetimes: Vec<Option<(usize, usize)>>,
    /// Which of `made` the graph's images have matched so far, as it's prepared.
    taken: Vec<bool>,
    buffers: Vec<MadeBuffer>,
    /// For each of the graph's buffers, by index, the one made for it, in `buffers`.
    buffer_of: Vec<usize>,
    /// Signature of the last graph skipped for want of memory ([`Graph::skip_signature`]).
    skip_signature: u64,
    /// Consecutive out-of-memory skips matching `skip_signature`.
    consecutive_skips: u32,
}

/// A buffer made for one of a graph's own.
struct MadeBuffer {
    name: &'static str,
    buffer: Buffer,
    /// What the buffer's last use on each queue left, by [`Queue::index`].
    ///
    /// The last use is in the frame or one before. The queue's next use waits for it by a barrier.
    /// A frame's first use waits across to the last use of the frame before. A write on one queue
    /// leaves nothing on the other queue for a barrier to wait for. A semaphore orders what comes
    /// before it there and what comes after.
    hazards: [Hazard; 2],
    /// The buffer's uses on the two queues. A use on one queue waits for the uses on the other by
    /// a semaphore.
    crossing: Crossing,
    /// Whether a frame has recorded the buffer's fill with zeros. [`Transients::fill`] leaves the
    /// fill to the buffer's first use.
    filled: bool,
    /// Whether any begun frame has chosen this buffer. `false` means it was made in
    /// `prepare_buffers` for a frame that has not yet begun, so no GPU command has ever used it.
    begun: bool,
    /// Peak declared size in bytes over the current shrinking window of [`BUFFER_SHRINK_WINDOW`]
    /// begun frames.
    peak_declared: u64,
    /// Begun frames elapsed in the current shrinking window.
    window_frames: u32,
    /// Smaller target size chosen at the end of a shrinking window, applied on the next
    /// `prepare_buffers` call whose declaration still fits.
    shrink_to: Option<u64>,
}

impl MadeBuffer {
    fn new(name: &'static str, buffer: Buffer) -> Self {
        Self {
            name,
            buffer,
            hazards: [Hazard::default(); 2],
            crossing: Crossing::default(),
            filled: false,
            begun: false,
            peak_declared: 0,
            window_frames: 0,
            shrink_to: None,
        }
    }
}

/// What filling a buffer with zeros does: a transfer, as `vkCmdFillBuffer`'s barriers treat it.
const FILL: Access = Access {
    stages: vk::PipelineStageFlags2::ALL_TRANSFER,
    reads: vk::AccessFlags2::NONE,
    writes: vk::AccessFlags2::TRANSFER_WRITE,
    layout: vk::ImageLayout::UNDEFINED,
    discards: false,
};

/// An image made for one of a graph's own.
pub(crate) struct Made {
    name: &'static str,
    pub(crate) kind: ImageKind,
    pub(crate) size: [u32; 2],
    pub(crate) raw: vk::Image,
    pub(crate) view: vk::ImageView,
    /// Its slot in the bindless set, if shaders sample its kind.
    pub(crate) index: Option<u32>,
    /// The image's view as a storage image, and that view's storage slot in the bindless set, if
    /// compute shaders write its kind. The view is a 2D array of the image's one layer, as shaders
    /// declare them.
    pub(crate) storage: Option<(vk::ImageView, u32)>,
    /// The block it's in, in `Transients::blocks`.
    block: usize,
    /// The layout the frame's commands so far leave it in: undefined as each frame begins, unless
    /// the frame holds it.
    pub(crate) layout: vk::ImageLayout,
    /// What the image's own last use left.
    ///
    /// The image's next use waits for this as well as for its block's. A barrier on another image
    /// that used the block since is only that image's barrier. It leaves this image's own writes (a
    /// depth image's at the fragment tests) unwaited for, as synchronization validation finds.
    hazard: Hazard,
    /// How many frames in a row have begun without declaring it: 0 if the last one did.
    undeclared: u32,
}

impl Made {
    /// Whether it's as a frame left it, in its block of `blocks`.
    fn holds(&self, blocks: &[Block]) -> bool {
        self.layout != vk::ImageLayout::UNDEFINED && blocks[self.block].last == self.raw
    }
}

/// Memory that images are made in.
struct Block {
    /// Taken when the block is retired.
    allocation: Option<Allocation>,
    /// What it was allocated for: its bytes, its alignment, and the memory types any of which it
    /// may be in. An image fits it if it needs no more and takes each of those types.
    requirements: vk::MemoryRequirements,
    /// What the last use of any image in it left.
    hazard: Hazard,
    /// The image that use was of, whose contents the memory holds.
    last: vk::Image,
}

impl Block {
    /// Whether an image of `need` can sit at its start.
    fn fits(&self, need: &vk::MemoryRequirements) -> bool {
        let held = &self.requirements;
        held.size >= need.size
            && held.alignment >= need.alignment
            && held.memory_type_bits & need.memory_type_bits == held.memory_type_bits
    }
}

impl Transients {
    pub(crate) fn new(device: &Arc<Device>) -> Self {
        Self {
            device: device.clone(),
            made: Vec::new(),
            blocks: Vec::new(),
            of: Vec::new(),
            lifetimes: Vec::new(),
            taken: Vec::new(),
            buffers: Vec::new(),
            buffer_of: Vec::new(),
            skip_signature: 0,
            consecutive_skips: 0,
        }
    }

    /// Readies the images for `graph`'s own.
    ///
    /// Images made for an earlier frame are kept if each was made by name, kind and size, and the
    /// uses of images sharing a block don't overlap. Otherwise new images are made in new blocks.
    /// The old ones retire until the frames using them have finished. Each image is undefined
    /// until a pass of the frame writes it. What the graph leaves undeclared stays until
    /// [`Transients::let_go`].
    pub(crate) fn prepare(&mut self, graph: &Graph) -> Result<()> {
        let _zone = gg_core::zone!();
        self.lifetimes.clear();
        (self.lifetimes).extend((0..graph.images.len()).map(|i| graph.lifetime(ImageId(i as u32))));
        self.taken.clear();
        self.taken.resize(self.made.len(), false);
        self.of.clear();
        let mut matched = true;
        for decl in &graph.images {
            let ImageDecl::Transient { name, kind, size } = *decl else {
                self.of.push(None);
                continue;
            };
            let found = (self.made.iter().zip(&self.taken)).position(|(made, &taken)| {
                !taken && (made.name, made.kind, made.size) == (name, kind, size)
            });
            if let Some(found) = found {
                self.taken[found] = true;
            }
            matched &= found.is_some();
            self.of.push(found);
        }
        if !matched || self.overlap() {
            self.remake(graph)?;
        }
        let held = graph.held.map(|held| self.made_for(held));
        for (i, made) in self.made.iter_mut().enumerate() {
            if held != Some(i) {
                made.layout = vk::ImageLayout::UNDEFINED;
                continue;
            }
            assert!(
                made.holds(&self.blocks),
                "a graph holds image {:?}, but no frame before left it",
                made.name
            );
        }
        self.prepare_buffers(graph)
    }

    /// Whether the HDR image a graph named `name`, `size` pixels, is as a frame left it.
    ///
    /// It isn't once another image has used its memory, or a frame that didn't hold it was readied.
    pub(crate) fn holds(&self, name: &str, size: [u32; 2]) -> bool {
        (self.made.iter())
            .filter(|made| (made.name, made.kind, made.size) == (name, ImageKind::Hdr, size))
            .any(|made| made.holds(&self.blocks))
    }

    /// Usage flags shared by every transient graph buffer on this device.
    fn buffer_usage(&self) -> vk::BufferUsageFlags {
        let mut usage = vk::BufferUsageFlags::STORAGE_BUFFER
            | vk::BufferUsageFlags::INDIRECT_BUFFER
            | vk::BufferUsageFlags::INDEX_BUFFER
            | vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS
            | vk::BufferUsageFlags::TRANSFER_SRC
            | vk::BufferUsageFlags::TRANSFER_DST;
        // For build passes, which read dynamic vertices or an `Opacity` in place.
        if self.device.ray_query() {
            usage |= vk::BufferUsageFlags::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY_KHR;
        }
        if self.device.micromaps() {
            usage |= vk::BufferUsageFlags::MICROMAP_BUILD_INPUT_READ_ONLY_EXT;
        }
        usage
    }

    /// Readies the buffers for `graph`'s own.
    ///
    /// Each takes the smallest buffer made earlier of its name that holds enough bytes. Otherwise
    /// it gets a new one of [`buffer_size`] bytes. So a buffer declared a little larger than last
    /// frame's isn't remade every frame.
    ///
    /// Across consecutive skipped frames, any unbegun (`begun == false`) buffer of the same name
    /// that doesn't fit or isn't chosen is destroyed immediately before allocating a new one, so at
    /// most `{last_begun, newest}` stay held per name. If a chosen begun buffer was scheduled to
    /// shrink (`shrink_to`) and the declaration fits the smaller target, it attempts to allocate
    /// the smaller buffer and falls back to the existing one on error.
    ///
    /// If a new buffer fails to be made, those created earlier in this call are destroyed
    /// immediately. The buffers made for earlier begun frames stay.
    ///
    /// Fails with `gpu.buffer_too_large` if a buffer is declared past the device's buffer limit.
    fn prepare_buffers(&mut self, graph: &Graph) -> Result<()> {
        let mut created_start = self.buffers.len();
        self.buffer_of.clear();
        let usage = self.buffer_usage();
        let limit = self.device.buffer_limit();
        for decl in &graph.buffers {
            let fitting = (self.buffers.iter().enumerate())
                .filter(|(_, made)| made.name == decl.name && decl.size <= made.buffer.size())
                .min_by_key(|(_, made)| made.buffer.size())
                .map(|(i, _)| i);
            if let Some(mut found) = fitting {
                // Drop and immediately destroy any unbegun buffer of the same name not chosen.
                let mut i = 0;
                while i < created_start {
                    if i != found && !self.buffers[i].begun && self.buffers[i].name == decl.name {
                        let removed = self.buffers.remove(i);
                        // SAFETY: `begun == false` means no begun frame has ever used this buffer.
                        unsafe { removed.buffer.destroy_immediately() };
                        created_start -= 1;
                        if found > i {
                            found -= 1;
                        }
                        for of in &mut self.buffer_of {
                            *of -= usize::from(*of > i);
                        }
                    } else {
                        i += 1;
                    }
                }
                if self.buffers[found].begun
                    && let Some(target) = self.buffers[found].shrink_to.take()
                    && decl.size <= target
                    && let Ok(buffer) =
                        Buffer::new(&self.device, target, usage, Memory::Gpu, decl.name)
                {
                    trace!(
                        name = decl.name,
                        from = self.buffers[found].buffer.size(),
                        bytes = target,
                        "Transient buffer shrunk"
                    );
                    self.buffers.push(MadeBuffer::new(decl.name, buffer));
                    self.buffer_of.push(self.buffers.len() - 1);
                    continue;
                }
                self.buffer_of.push(found);
                continue;
            }
            // Destroy any existing unbegun buffer of the same name before allocating the larger one
            // so a growing skipped run keeps at most `{last_begun, newest}`.
            let mut i = 0;
            while i < created_start {
                if !self.buffers[i].begun && self.buffers[i].name == decl.name {
                    let removed = self.buffers.remove(i);
                    // SAFETY: `begun == false` means no begun frame has ever used this buffer.
                    unsafe { removed.buffer.destroy_immediately() };
                    created_start -= 1;
                    for of in &mut self.buffer_of {
                        *of -= usize::from(*of > i);
                    }
                } else {
                    i += 1;
                }
            }
            let size = buffer_size(decl.size, limit);
            let buffer = match Buffer::new(&self.device, size, usage, Memory::Gpu, decl.name) {
                Ok(buffer) => buffer,
                Err(error) => {
                    for made in self.buffers.drain(created_start..) {
                        // SAFETY: these buffers were created inside this `prepare_buffers` call
                        // and have never been exposed to any GPU command.
                        unsafe { made.buffer.destroy_immediately() };
                    }
                    self.buffer_of.clear();
                    return Err(error);
                }
            };
            trace!(name = decl.name, bytes = size, "Transient buffer made");
            self.buffers.push(MadeBuffer::new(decl.name, buffer));
            self.buffer_of.push(self.buffers.len() - 1);
        }
        Ok(())
    }

    /// Lets go of what `graph`, the last [prepared](Transients::prepare), leaves undeclared, once
    /// its frame has begun. A graph that holds an image lets go of nothing.
    ///
    /// Images left undeclared by [`UNDECLARED_FRAMES`] frames begun in a row retire, with the
    /// blocks they leave empty. So do the buffers that no buffer of the graph's took. Chosen
    /// buffers are marked begun and track their peak declared size over [`BUFFER_SHRINK_WINDOW`]
    /// frames.
    pub(crate) fn let_go(&mut self, graph: &Graph) {
        self.consecutive_skips = 0;
        let limit = self.device.buffer_limit();
        for (&made_idx, decl) in self.buffer_of.iter().zip(&graph.buffers) {
            let made = &mut self.buffers[made_idx];
            let was_begun = made.begun;
            made.begun = true;
            if graph.held.is_none() && was_begun {
                made.peak_declared = made.peak_declared.max(decl.size);
                made.window_frames += 1;
                if made.window_frames >= BUFFER_SHRINK_WINDOW {
                    made.shrink_to = shrink_target(made.peak_declared, made.buffer.size(), limit);
                    made.peak_declared = 0;
                    made.window_frames = 0;
                }
            }
        }
        if graph.held.is_some() {
            return;
        }
        let mut i = 0;
        let mut retired = false;
        while i < self.made.len() {
            let made = &mut self.made[i];
            made.undeclared = if self.taken[i] {
                0
            } else {
                made.undeclared.saturating_add(1)
            };
            if made.undeclared >= UNDECLARED_FRAMES {
                trace!(name = made.name, "Transient image left undeclared retires");
                // The last made image takes its index, and is counted next.
                self.remove_made(i);
                retired = true;
            } else {
                i += 1;
            }
        }
        if retired {
            self.remove_empty_blocks();
        }
        let mut i = 0;
        while i < self.buffers.len() {
            if self.buffer_of.contains(&i) {
                i += 1;
                continue;
            }
            let removed = self.buffers.remove(i);
            if !removed.begun {
                // SAFETY: `begun == false` means no begun frame has ever used this buffer.
                unsafe { removed.buffer.destroy_immediately() };
            }
            // Otherwise `removed` drops here and retires until the frames using it finish.
            for of in &mut self.buffer_of {
                *of -= usize::from(*of > i);
            }
        }
    }

    /// Records an out-of-memory skip for `graph` and evicts undeclared transients once the same
    /// graph shape has been skipped [`SKIP_EVICT_FRAMES`] times in a row.
    ///
    /// Returns `true` if anything was evicted so the caller can settle retired memory.
    pub(crate) fn note_oom_skip(&mut self, graph: &Graph) -> bool {
        let signature = graph.skip_signature();
        if self.consecutive_skips > 0 && self.skip_signature == signature {
            self.consecutive_skips += 1;
        } else {
            self.skip_signature = signature;
            self.consecutive_skips = 1;
        }
        if self.consecutive_skips >= SKIP_EVICT_FRAMES {
            self.consecutive_skips = 0;
            return self.evict_undeclared(graph);
        }
        false
    }

    /// Removes transient buffers and images not usable by `graph`, preserving any image held by
    /// `graph.held`. Returns `true` if anything was evicted.
    fn evict_undeclared(&mut self, graph: &Graph) -> bool {
        match_declared_buffers(
            self.buffers
                .iter()
                .map(|made| (made.name, made.buffer.size(), made.begun)),
            graph.buffers.iter().map(|decl| (decl.name, decl.size)),
            &mut self.buffer_of,
        );
        let mut evicted = false;
        let mut i = 0;
        let mut orig = 0;
        while i < self.buffers.len() {
            let keep = self.buffer_of.contains(&orig);
            orig += 1;
            if keep {
                i += 1;
                continue;
            }
            let removed = self.buffers.remove(i);
            trace!(
                name = removed.name,
                bytes = removed.buffer.size(),
                "Transient buffer evicted after repeated OOM skips"
            );
            if !removed.begun {
                // SAFETY: `begun == false` means no begun frame has ever used this buffer.
                unsafe { removed.buffer.destroy_immediately() };
            }
            evicted = true;
        }
        self.buffer_of.clear();
        let held_decl = graph
            .held
            .and_then(|id| match graph.images.get(id.0 as usize) {
                Some(&ImageDecl::Transient { name, kind, size }) => Some((name, kind, size)),
                _ => None,
            });
        self.taken.resize(self.made.len(), false);
        let mut evicted_images = false;
        let mut i = 0;
        while i < self.made.len() {
            let made = &self.made[i];
            let declared = graph.images.iter().any(|decl| {
                matches!(
                    *decl,
                    ImageDecl::Transient { name, kind, size }
                        if (made.name, made.kind, made.size) == (name, kind, size)
                )
            });
            let is_held = held_decl == Some((made.name, made.kind, made.size));
            if declared || is_held {
                i += 1;
                continue;
            }
            trace!(
                name = made.name,
                "Transient image evicted after repeated OOM skips"
            );
            self.remove_made(i);
            evicted_images = true;
        }
        if evicted_images {
            self.remove_empty_blocks();
            evicted = true;
        }
        evicted
    }

    /// Whether the uses of two of the graph's images overlap in a block they share.
    fn overlap(&self) -> bool {
        let used = (self.of.iter().zip(&self.lifetimes))
            .filter_map(|(&made, &lifetime)| Some((self.made[made?].block, lifetime?)));
        used.clone().enumerate().any(|(i, (block, (first, last)))| {
            used.clone()
                .skip(i + 1)
                .any(|(other, (other_first, other_last))| {
                    other == block && first <= other_last && other_first <= last
                })
        })
    }

    /// Makes what changed of the images for `graph`'s own, as the [module](self) says.
    ///
    /// It retires the images that were replaced, and the later of two kept images whose uses
    /// overlap in a block. Then it places each image not made yet: in the smallest kept block it
    /// fits whose images' uses it doesn't overlap, else with the rest in new blocks. Blocks left
    /// empty retire, including on a partial failure.
    fn remake(&mut self, graph: &Graph) -> Result<()> {
        // Sizes are checked before anything retires, so a refused graph leaves the images made
        // before.
        for (decl, of) in graph.images.iter().zip(&self.of) {
            if let (&ImageDecl::Transient { name, kind, size }, None) = (decl, of) {
                check_size(&self.device, size, kind.usage(), name)?;
            }
        }
        let mut i = 0;
        while i < self.made.len() {
            let made = &self.made[i];
            let replaced = || {
                (graph.images.iter().zip(&self.of)).any(|(decl, of)| {
                    matches!(*decl, ImageDecl::Transient { name, .. } if name == made.name)
                        && of.is_none()
                })
            };
            if !self.taken[i] && replaced() {
                self.remove_made(i);
            } else {
                i += 1;
            }
        }
        while let Some(later) = self.overlapping() {
            self.remove_made(later);
        }
        let raw = self.device.raw();
        let mut wanted = Vec::new();
        for (i, decl) in graph.images.iter().enumerate() {
            if let (&ImageDecl::Transient { kind, size, .. }, None) = (decl, self.of[i]) {
                let info = image_info(size, kind.format(), kind.usage());
                let query = vk::DeviceImageMemoryRequirements::default().create_info(&info);
                let mut requirements = vk::MemoryRequirements2::default();
                // SAFETY: the device is live, and the info describes an image it can make.
                unsafe { raw.get_device_image_memory_requirements(&query, &mut requirements) };
                wanted.push((i, requirements.memory_requirements, self.lifetimes[i]));
            }
        }
        wanted.sort_by_key(|&(_, _, lifetime)| lifetime.map(|(first, _)| first));
        // Each image placed in a kept block, then those placed in new blocks.
        let mut placed: Vec<(usize, usize)> = Vec::new();
        let mut homeless = Vec::new();
        for &(i, need, lifetime) in &wanted {
            let overlaps = |block: usize| {
                let kept = (self.of.iter().zip(&self.lifetimes))
                    .filter_map(|(&made, &life)| Some((self.made[made?].block, life?)));
                let new =
                    (placed.iter()).filter_map(|&(i, block)| Some((block, self.lifetimes[i]?)));
                let (Some((first, last)), mut users) = (lifetime, kept.chain(new)) else {
                    return false;
                };
                users.any(|(of, (other_first, other_last))| {
                    of == block && first <= other_last && other_first <= last
                })
            };
            let block = (self.blocks.iter().enumerate())
                .filter(|&(block, held)| held.fits(&need) && !overlaps(block))
                .min_by_key(|(_, held)| held.requirements.size)
                .map(|(block, _)| block);
            match block {
                Some(block) => placed.push((i, block)),
                None => homeless.push((i, need, lifetime)),
            }
        }
        let shares: Vec<_> = homeless
            .iter()
            .map(|&(_, need, life)| (need, life))
            .collect();
        let (blocks, block_of) = assign(&shares);
        let first = self.blocks.len();
        let homed = (homeless.iter().zip(block_of)).map(|(&(i, ..), block)| (i, first + block));
        placed.extend(homed);
        populate_blocks(
            self,
            &blocks,
            &placed,
            |this, i, requirements| {
                let name = format!("transient block {}", first + i);
                let allocation = this
                    .device
                    .allocator()
                    .allocate_memory(requirements, &name)?;
                this.blocks.push(Block {
                    allocation: Some(allocation),
                    requirements: *requirements,
                    hazard: Hazard::default(),
                    last: vk::Image::null(),
                });
                Ok(())
            },
            |this, i, block| this.make(graph, i, block),
            Self::remove_empty_blocks,
        )?;
        let (images, blocks, bytes) = (self.made.len(), self.blocks.len(), self.bytes());
        trace!(images, blocks, bytes, "Transient images made");
        Ok(())
    }

    /// Retires the blocks that hold no image.
    fn remove_empty_blocks(&mut self) {
        let mut block = 0;
        while block < self.blocks.len() {
            if self.made.iter().any(|made| made.block == block) {
                block += 1;
            } else {
                self.remove_block(block);
            }
        }
    }

    /// The made image of the later declared of two of the graph's images whose uses overlap in a
    /// block they share, if two do.
    fn overlapping(&self) -> Option<usize> {
        let used = (self.of.iter().zip(&self.lifetimes))
            .filter_map(|(&made, &lifetime)| Some((made?, lifetime?)));
        used.clone()
            .enumerate()
            .find_map(|(i, (made, (first, last)))| {
                let block = self.made[made].block;
                let mut earlier = used.clone().take(i);
                earlier
                    .any(|(other, (other_first, other_last))| {
                        self.made[other].block == block
                            && first <= other_last
                            && other_first <= last
                    })
                    .then_some(made)
            })
    }

    /// Makes the image for the graph's image `i`, a transient, at the start of block `block`.
    fn make(&mut self, graph: &Graph, i: usize, block: usize) -> Result<()> {
        let ImageDecl::Transient { name, kind, size } = graph.images[i] else {
            unreachable!("only the graph's own are made");
        };
        let raw = self.device.raw();
        let info = image_info(size, kind.format(), kind.usage());
        let allocation = (self.blocks[block].allocation.as_ref())
            .expect("a block is retired only with its images");
        // SAFETY: the block meets the requirements of every image assigned to it.
        let image =
            unsafe { (self.device.allocator()).create_aliasing_image(allocation, &info, name) }?;
        // SAFETY: the image is live.
        unsafe { self.device.set_name(image, name) };
        let (format, range) = (kind.format(), kind.range());
        let flat = vk::ImageViewType::TYPE_2D;
        let view = match image_view(&self.device, image, flat, format, range, name) {
            Ok(view) => view,
            Err(error) => {
                self.device
                    .retire(Retired::Alias(image, vk::ImageView::null(), None));
                return Err(error);
            }
        };
        let index = if kind.sampled() {
            // SAFETY: the view is of a live sampled image of the device, which shaders sample
            // only through a pass that samples it, once its barrier has put it in the
            // shader-read-only layout.
            match unsafe { self.device.bindless().add(raw, view, None, name) } {
                Ok(index) => Some(index),
                Err(error) => {
                    self.device.retire(Retired::Alias(image, view, None));
                    return Err(error);
                }
            }
        } else {
            None
        };
        let storage = if kind.storage() {
            let layers = vk::ImageViewType::TYPE_2D_ARRAY;
            let made =
                image_view(&self.device, image, layers, format, range, name).and_then(|storage| {
                    // SAFETY: the view is of a live storage image of the device, which shaders
                    // write only through a pass that writes it, once its barrier has put it in
                    // the general layout; the slot is free as it's taken.
                    let slot = unsafe { self.device.bindless().add_storage(raw, storage, name) };
                    slot.map(|slot| (storage, slot)).inspect_err(|_| {
                        // SAFETY: nothing has used the view, which no slot holds.
                        unsafe { raw.destroy_image_view(storage, None) };
                    })
                });
            match made {
                Ok(storage) => Some(storage),
                Err(error) => {
                    self.device.retire(Retired::Alias(image, view, index));
                    return Err(error);
                }
            }
        } else {
            None
        };
        self.made.push(Made {
            name,
            kind,
            size,
            raw: image,
            view,
            index,
            storage,
            block,
            layout: vk::ImageLayout::UNDEFINED,
            hazard: Hazard::default(),
            undeclared: 0,
        });
        self.taken.push(true);
        self.of[i] = Some(self.made.len() - 1);
        Ok(())
    }

    /// Retires made image `i` until the frames using it have finished. The last made image takes
    /// its index.
    fn remove_made(&mut self, i: usize) {
        let made = self.made.swap_remove(i);
        self.taken.swap_remove(i);
        retire_made(&self.device, made);
        let moved = self.made.len();
        for of in &mut self.of {
            if *of == Some(i) {
                *of = None;
            } else if *of == Some(moved) {
                *of = Some(i);
            }
        }
    }

    /// Retires block `block`, which holds no image, until the frames using it have finished. The
    /// last block takes its index.
    fn remove_block(&mut self, block: usize) {
        let gone = self.blocks.swap_remove(block);
        if let Some(allocation) = gone.allocation {
            self.device.retire(Retired::Memory(allocation));
        }
        let moved = self.blocks.len();
        for made in self.made.iter_mut().filter(|made| made.block == moved) {
            made.block = block;
        }
    }

    /// Retires every image and block until the frames using them have finished.
    fn retire(&mut self) {
        for made in self.made.drain(..) {
            retire_made(&self.device, made);
        }
        for block in self.blocks.drain(..) {
            if let Some(allocation) = block.allocation {
                self.device.retire(Retired::Memory(allocation));
            }
        }
        self.of.iter_mut().for_each(|made| *made = None);
    }

    /// The image made for the graph's `image`.
    ///
    /// # Panics
    ///
    /// If `image` isn't one of the graph's own.
    pub(crate) fn image(&self, image: ImageId) -> &Made {
        &self.made[self.made_for(image)]
    }

    /// The barrier, if needed, that lets `access`, a use of the graph's `image`, follow what the
    /// uses so far of the image and its block left. The use then leaves its own for both, and the
    /// layout it leaves the image in.
    ///
    /// # Panics
    ///
    /// If `image` isn't one of the graph's own.
    pub(crate) fn follow(&mut self, image: ImageId, access: Access) -> Option<Barrier> {
        let made = &mut self.made[self.of[image.0 as usize].expect("one of the graph's own")];
        let Block {
            hazard: block,
            last,
            ..
        } = &mut self.blocks[made.block];
        *last = made.raw;
        // Within a frame, the image's hazard and its block's are the same once the image's first
        // use has left them. No other image uses the block between the image's uses.
        let mut hazard = made.hazard.and(*block);
        let barrier = hazard.follow(&mut made.layout, access);
        (made.hazard, *block) = (hazard, hazard);
        barrier
    }

    /// The buffer made for the graph's `buffer`.
    pub(crate) fn buffer(&self, buffer: BufferId) -> &Buffer {
        &self.buffers[self.buffer_of[buffer.0 as usize]].buffer
    }

    /// The buffer made for the graph's `buffer`, if no frame has filled it with zeros yet.
    ///
    /// The caller then fills it on `queue` before using it there. Later uses wait for the fill as
    /// for a write.
    pub(crate) fn fill(&mut self, buffer: BufferId, queue: Queue) -> Option<vk::Buffer> {
        let made = &mut self.buffers[self.buffer_of[buffer.0 as usize]];
        if made.filled {
            return None;
        }
        made.filled = true;
        let raw = made.buffer.raw();
        let waits = self.follow_buffer(buffer, queue, FILL);
        assert!(waits.is_none(), "a buffer is filled before its first use");
        Some(raw)
    }

    /// The barrier, if needed, on `queue` that lets `access` follow the graph's `buffer`'s uses.
    ///
    /// `access` is a use of the buffer on `queue`. It follows what the buffer's uses so far on that
    /// queue left, and then leaves its own. A write needs no barrier if nothing has used the
    /// buffer on the queue since the other queue wrote it.
    pub(crate) fn follow_buffer(
        &mut self,
        buffer: BufferId,
        queue: Queue,
        access: Access,
    ) -> Option<Barrier> {
        let made = &mut self.buffers[self.buffer_of[buffer.0 as usize]];
        // Buffers have no layouts: undefined follows undefined without a transition.
        let mut layout = vk::ImageLayout::UNDEFINED;
        let barrier = made.hazards[queue.index()].follow(&mut layout, access);
        if !access.writes.is_empty() {
            made.hazards[queue.other().index()] = Hazard::default();
        }
        barrier.filter(|barrier| !barrier.src_stages.is_empty())
    }

    /// What the graph's `buffer`'s uses on the two queues left, for planning a frame's batches.
    pub(crate) fn crossing(&self, buffer: BufferId) -> Crossing {
        self.buffers[self.buffer_of[buffer.0 as usize]].crossing
    }

    /// Takes what a frame's uses of the graph's buffers leave on the two queues, by buffer index,
    /// once the frame has begun.
    pub(crate) fn cross(&mut self, crossings: &[Crossing]) {
        for (&made, &crossing) in self.buffer_of.iter().zip(crossings) {
            self.buffers[made].crossing = crossing;
        }
    }

    /// The bytes of the blocks of memory the images are in, and of the buffers.
    pub(crate) fn bytes(&self) -> u64 {
        let buffers = self.buffers.iter().map(|made| made.buffer.size());
        self.blocks
            .iter()
            .map(|block| block.requirements.size)
            .chain(buffers)
            .sum()
    }

    /// The last pass that uses the graph's `image`, if it's one of the graph's own.
    pub(crate) fn last_use(&self, image: ImageId) -> Option<usize> {
        self.of[image.0 as usize]?;
        self.lifetimes[image.0 as usize].map(|(_, last)| last)
    }

    fn made_for(&self, image: ImageId) -> usize {
        self.of[image.0 as usize].expect("one of the graph's own")
    }
}

impl Drop for Transients {
    fn drop(&mut self) {
        self.retire();
    }
}

/// Populates `kept` with indices of existing buffers matching `decls`, assigning at most one
/// smallest fitting buffer (`size >= decl.size`, preferring `begun` buffers on ties) per
/// declaration.
fn match_declared_buffers<'a>(
    buffers: impl Iterator<Item = (&'static str, u64, bool)> + Clone,
    decls: impl IntoIterator<Item = (&'a str, u64)>,
    kept: &mut Vec<usize>,
) {
    kept.clear();
    for (decl_name, decl_size) in decls {
        let best = buffers
            .clone()
            .enumerate()
            .filter(|&(idx, (name, size, _))| {
                !kept.contains(&idx) && name == decl_name && decl_size <= size
            })
            .min_by_key(|&(_, (_, size, begun))| (size, !begun))
            .map(|(idx, _)| idx);
        if let Some(idx) = best {
            kept.push(idx);
        }
    }
}

/// Returns the smaller buffer size to shrink to after a window whose peak declared size was
/// `peak_declared`, or `None` if the buffer should keep its `current` size.
fn shrink_target(peak_declared: u64, current: u64, limit: u64) -> Option<u64> {
    if peak_declared == 0 {
        return None;
    }
    let target = buffer_size(peak_declared, limit);
    (target <= current / 2 && target < current).then_some(target)
}

impl Graph {
    /// Zero-allocation FNV-1a fingerprint of the graph's transient declarations, used to detect
    /// repeated out-of-memory skips of the same graph shape.
    ///
    /// Covers declared transient images `(name, kind, size)`, declared buffer names only (omitting
    /// buffer sizes so a growing world still matches), and the held image name if any.
    pub(super) fn skip_signature(&self) -> u64 {
        const OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
        const PRIME: u64 = 0x0000_0100_0000_01b3;
        fn mix(hash: &mut u64, bytes: &[u8]) {
            for &byte in bytes {
                *hash ^= u64::from(byte);
                *hash = hash.wrapping_mul(PRIME);
            }
        }
        fn mix_str(hash: &mut u64, s: &str) {
            mix(hash, &(s.len() as u64).to_le_bytes());
            mix(hash, s.as_bytes());
        }
        let mut hash = OFFSET_BASIS;
        mix(&mut hash, &[1]);
        for decl in &self.images {
            if let ImageDecl::Transient { name, kind, size } = *decl {
                mix_str(&mut hash, name);
                mix(&mut hash, &[kind as u8]);
                mix(&mut hash, &size[0].to_le_bytes());
                mix(&mut hash, &size[1].to_le_bytes());
            }
        }
        mix(&mut hash, &[2]);
        for decl in &self.buffers {
            mix_str(&mut hash, decl.name);
        }
        mix(&mut hash, &[3]);
        if let Some(held) = self.held
            && let Some(&ImageDecl::Transient { name, .. }) = self.images.get(held.0 as usize)
        {
            mix(&mut hash, &[1]);
            mix_str(&mut hash, name);
        } else {
            mix(&mut hash, &[0]);
        }
        hash
    }
}

/// The bytes of the buffer made for a graph's buffer declared of `declared` bytes, on a device
/// whose buffers hold at most `limit`.
///
/// It's the next power of two, at least 4, because `vkCmdFillBuffer` fills only whole words. It
/// stops at the limit's whole words, but never below `declared`. So a buffer declared within the
/// limit is made within it, and one declared past it is refused as it's made.
fn buffer_size(declared: u64, limit: u64) -> u64 {
    (declared.checked_next_power_of_two())
        .unwrap_or(u64::MAX)
        .max(4)
        .min(limit & !3)
        .max(declared)
}

/// Allocates `new_blocks` in `state`, makes each `(image, block)` in `placed`, and runs
/// `remove_empty` on both success and failure.
///
/// Running `remove_empty` on error ensures newly allocated empty blocks retire rather than leak
/// when a later allocation or image creation fails.
fn populate_blocks<S, B, E>(
    state: &mut S,
    new_blocks: &[B],
    placed: &[(usize, usize)],
    mut allocate: impl FnMut(&mut S, usize, &B) -> std::result::Result<(), E>,
    mut make: impl FnMut(&mut S, usize, usize) -> std::result::Result<(), E>,
    mut remove_empty: impl FnMut(&mut S),
) -> std::result::Result<(), E> {
    let mut result = Ok(());
    for (i, requirements) in new_blocks.iter().enumerate() {
        if let Err(error) = allocate(state, i, requirements) {
            result = Err(error);
            break;
        }
    }
    if result.is_ok() {
        for &(image, block) in placed {
            if let Err(error) = make(state, image, block) {
                result = Err(error);
                break;
            }
        }
    }
    remove_empty(state);
    result
}

/// Retires `made`'s image and views until the frames using them have finished.
fn retire_made(device: &Device, made: Made) {
    // The storage view retires before the image it views.
    if let Some((view, slot)) = made.storage {
        device.retire(Retired::StorageView(view, slot));
    }
    device.retire(Retired::Alias(made.raw, made.view, made.index));
}

/// The blocks of memory that images of these requirements go in, and the block each image goes in.
///
/// Each image is used by the passes from its first to its last, if any. Each image sits at its
/// block's start. It never shares a block with an image whose uses overlap its own, or whose
/// memory types share none with its own.
///
/// Images are placed in the order of their first uses. Each goes in the smallest block free by
/// then that holds it. Failing that, it goes in the largest free block, which grows. Failing that,
/// it gets a block of its own.
fn assign(
    images: &[(vk::MemoryRequirements, Option<(usize, usize)>)],
) -> (Vec<vk::MemoryRequirements>, Vec<usize>) {
    let mut order: Vec<usize> = (0..images.len()).collect();
    order.sort_by_key(|&i| images[i].1.map(|(first, _)| first));
    // Each block's requirements, and the last pass that uses any image in it.
    let mut blocks: Vec<(vk::MemoryRequirements, Option<usize>)> = Vec::new();
    let mut block_of = vec![0; images.len()];
    for i in order {
        let (need, lifetime) = images[i];
        let free = |(block, last): &(vk::MemoryRequirements, Option<usize>)| {
            block.memory_type_bits & need.memory_type_bits != 0
                && match (last, lifetime) {
                    (Some(last), Some((first, _))) => *last < first,
                    _ => true,
                }
        };
        let holding = (blocks.iter().enumerate())
            .filter(|(_, block)| free(block) && block.0.size >= need.size)
            .min_by_key(|(_, (block, _))| block.size);
        let largest = || {
            (blocks.iter().enumerate())
                .filter(|(_, block)| free(block))
                .max_by_key(|(_, (block, _))| block.size)
        };
        let chosen = holding.or_else(largest).map(|(index, _)| index);
        let index = chosen.unwrap_or_else(|| {
            blocks.push((
                vk::MemoryRequirements {
                    size: 0,
                    alignment: 1,
                    memory_type_bits: need.memory_type_bits,
                },
                None,
            ));
            blocks.len() - 1
        });
        let (block, last) = &mut blocks[index];
        block.size = block.size.max(need.size);
        block.alignment = block.alignment.max(need.alignment);
        block.memory_type_bits &= need.memory_type_bits;
        if let Some((_, end)) = lifetime {
            *last = Some(last.map_or(end, |last| last.max(end)));
        }
        block_of[i] = index;
    }
    (
        blocks.into_iter().map(|(block, _)| block).collect(),
        block_of,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn need(size: u64, memory_type_bits: u32) -> vk::MemoryRequirements {
        vk::MemoryRequirements {
            size,
            alignment: 256,
            memory_type_bits,
        }
    }

    #[test]
    fn images_used_apart_share_blocks_and_those_used_together_dont() {
        // A view's colors, IDs and depth are used by the first pass, and the depth only by that
        // pass. So a larger color image drawn from the second pass on takes the depth's block, and
        // the block grows. An image no pass uses is placed first, and the next image takes its
        // block.
        let (blocks, block_of) = assign(&[
            (need(400, 0b11), Some((0, 3))),
            (need(800, 0b11), Some((0, 2))),
            (need(400, 0b01), Some((0, 0))),
            (need(600, 0b11), Some((1, 3))),
            (need(100, 0b11), None),
        ]);
        assert_eq!(block_of, [0, 1, 2, 2, 0]);
        let sizes: Vec<u64> = blocks.iter().map(|block| block.size).collect();
        assert_eq!(sizes, [400, 800, 600]);
        assert_eq!(
            blocks[2].memory_type_bits, 0b01,
            "the types both images take"
        );
    }

    #[test]
    fn images_of_memory_types_apart_never_share_a_block() {
        let (blocks, block_of) = assign(&[
            (need(64, 0b01), Some((0, 0))),
            (need(64, 0b10), Some((1, 1))),
        ]);
        assert_eq!((blocks.len(), block_of), (2, vec![0, 1]));
    }

    /// A graph's buffer takes the next power of two of its bytes, up to the device's limit, which
    /// needn't be a power of two. Declared past the limit, it takes its own bytes, which are
    /// refused.
    #[test]
    fn graph_buffers_round_up_to_the_buffer_limit() {
        let limit = (1 << 30) + (1 << 29);
        assert_eq!(buffer_size(1, limit), 4, "a whole word");
        assert_eq!(buffer_size(5 << 20, limit), 8 << 20);
        assert_eq!(buffer_size((1 << 30) + 4, limit), limit);
        assert_eq!(buffer_size(limit, limit), limit);
        assert_eq!(buffer_size(limit + 1, limit), limit + 1, "past the limit");
        assert_eq!(buffer_size(1 << 30, u64::MAX), 1 << 30);
        assert_eq!(buffer_size(u64::MAX - 1, u64::MAX), u64::MAX - 1);
        // In whole words, below a limit that isn't.
        assert_eq!(buffer_size(3, 7), 4);
    }

    /// A partial allocation or image-creation failure still retires every empty block, including
    /// blocks newly allocated before the failure.
    #[test]
    fn partial_failure_while_populating_blocks_retires_empty_blocks() {
        struct FakeState {
            blocks: Vec<u32>,
            made: Vec<(usize, usize)>,
            retired: Vec<u32>,
            next_id: u32,
        }

        impl FakeState {
            fn remove_empty(&mut self) {
                let mut block = 0;
                while block < self.blocks.len() {
                    if self.made.iter().any(|&(_, of)| of == block) {
                        block += 1;
                    } else {
                        let gone = self.blocks.swap_remove(block);
                        self.retired.push(gone);
                        let moved = self.blocks.len();
                        for (_, of) in self.made.iter_mut().filter(|(_, of)| *of == moved) {
                            *of = block;
                        }
                    }
                }
            }
        }

        // Case 1: OOM on the second new block retires both the first newly allocated block and
        // an earlier empty kept block, leaving the used kept block intact.
        let mut state = FakeState {
            blocks: vec![10, 11],
            made: vec![(0, 0)],
            retired: Vec::new(),
            next_id: 20,
        };
        let new_blocks = [need(64, 1), need(128, 1), need(256, 1)];
        let placed = [(1, 2), (2, 3), (3, 4)];
        let result = populate_blocks(
            &mut state,
            &new_blocks,
            &placed,
            |this, i, _| {
                if i == 1 {
                    return Err("oom");
                }
                let id = this.next_id;
                this.next_id += 1;
                this.blocks.push(id);
                Ok(())
            },
            |this, image, block| {
                this.made.push((image, block));
                Ok(())
            },
            FakeState::remove_empty,
        );
        assert_eq!(result, Err("oom"));
        assert_eq!(state.blocks, [10]);
        assert_eq!(state.made, [(0, 0)]);
        assert_eq!(state.retired, [11, 20]);

        // Case 2: failure while making the second image retires the unused new block while
        // keeping the block already holding the first newly made image.
        let mut state = FakeState {
            blocks: vec![10],
            made: vec![(0, 0)],
            retired: Vec::new(),
            next_id: 30,
        };
        let new_blocks = [need(64, 1), need(128, 1)];
        let placed = [(1, 1), (2, 2)];
        let result = populate_blocks(
            &mut state,
            &new_blocks,
            &placed,
            |this, _, _| {
                let id = this.next_id;
                this.next_id += 1;
                this.blocks.push(id);
                Ok(())
            },
            |this, image, block| {
                if image == 2 {
                    return Err("make failed");
                }
                this.made.push((image, block));
                Ok(())
            },
            FakeState::remove_empty,
        );
        assert_eq!(result, Err("make failed"));
        assert_eq!(state.blocks, [10, 30]);
        assert_eq!(state.made, [(0, 0), (1, 1)]);
        assert_eq!(state.retired, [31]);
    }

    #[test]
    fn shrink_target_shrinks_only_when_peak_fits_in_half_the_buffer() {
        let limit = 1 << 30;
        assert_eq!(shrink_target(0, 4 << 20, limit), None);
        assert_eq!(shrink_target(1 << 20, 4 << 20, limit), Some(1 << 20));
        assert_eq!(shrink_target(2 << 20, 4 << 20, limit), Some(2 << 20));
        // One byte over half rounds up to 4 MiB, so it does not shrink.
        assert_eq!(shrink_target((2 << 20) + 1, 4 << 20, limit), None);
        // Minimum 4-byte buffer never shrinks below 4.
        assert_eq!(shrink_target(1, 4, limit), None);
    }

    #[test]
    fn skip_signature_ignores_buffer_sizes_and_tracks_images_names_and_held() {
        let mut a = Graph::default();
        let _ = a.color("view", [1280, 720]);
        let _ = a.buffer("instances", 1 << 20);

        let mut a_grown = Graph::default();
        let _ = a_grown.color("view", [1280, 720]);
        let _ = a_grown.buffer("instances", 8 << 20);
        assert_eq!(a.skip_signature(), a_grown.skip_signature());

        let mut diff_buf_name = Graph::default();
        let _ = diff_buf_name.color("view", [1280, 720]);
        let _ = diff_buf_name.buffer("other", 1 << 20);
        assert_ne!(a.skip_signature(), diff_buf_name.skip_signature());

        let mut diff_img_size = Graph::default();
        let _ = diff_img_size.color("view", [1920, 1080]);
        let _ = diff_img_size.buffer("instances", 1 << 20);
        assert_ne!(a.skip_signature(), diff_img_size.skip_signature());

        let mut diff_img_kind = Graph::default();
        let _ = diff_img_kind.hdr("view", [1280, 720]);
        let _ = diff_img_kind.buffer("instances", 1 << 20);
        assert_ne!(a.skip_signature(), diff_img_kind.skip_signature());

        let mut unheld = Graph::default();
        let _ = unheld.hdr("kept", [640, 360]);
        let mut held = Graph::default();
        let _ = held.held("kept", [640, 360]);
        assert_ne!(unheld.skip_signature(), held.skip_signature());
    }

    #[test]
    fn match_declared_buffers_evicts_undersized_begun_and_duplicate_buffers() {
        let buffers = [
            ("growing", 1 << 20, true),  // undersized begun buffer -> evict
            ("growing", 8 << 20, false), // larger fitting buffer
            ("growing", 4 << 20, true),  // smallest fitting buffer -> keep
            ("growing", 4 << 20, false), // duplicate fitting unbegun -> evict
            ("stale", 2 << 20, true),    // undeclared -> evict
            ("too_small", 512, true),    // undersized for 1024 -> evict
        ];
        let decls = [("growing", 3 << 20), ("too_small", 1024)];
        let mut kept = Vec::new();
        match_declared_buffers(buffers.iter().copied(), decls, &mut kept);
        assert_eq!(kept, [2]);
    }
}
